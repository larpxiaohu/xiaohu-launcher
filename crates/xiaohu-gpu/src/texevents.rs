//! Textures driven by the title's events: placed views, and texture
//! objects the title fills. Textures the host writes hold what the host
//! wrote (`crate::texture`), but for a lock of the title's that writes one
//! ([`lock_written`]).
//!
//! A texture the title places in memory and views with device method 0x230
//! changes only at an event of the title's: the view's creation
//! (`tex_init_loaded_q`, `tex_create`), its rewrite with another first
//! level, and the release of its memory (a placed chunk's release, the
//! pager's unmap). Here:
//!
//! - At a 0x230 call with a texture view ([`placed`]) the host texture
//!   holding exactly the levels the view shows is described (a registry
//!   entry by start address), or the entry's own is to be filled again for
//!   the same description and first level, and its upload is queued in
//!   event order. After the call the texture is made by the first that
//!   needs it ([`Hosted`]), and the levels' bytes are read from the address
//!   the view names and detiled into upload memory, by the layer's texture
//!   thread or by the drain that reaches the upload first ([`Late`]): the
//!   title keeps the memory a view names as it is until it releases it.
//! - A submission puts the queued copies on the host queue ahead of its
//!   lists (`Host::texture_send`, [`take`]), then makes the slots the events
//!   wrote. A slot that shows the same texture at other levels keeps
//!   showing it until every list that can read the slot is ordered after
//!   the new texture's copy ([`hold`], on every path that makes a slot).
//! - Every host view of such a record ([`lookup`]) is the entry's texture,
//!   found by address and description; no title memory is read for it.
//! - A release takes the entries starting in the range out, and the slots
//!   showing their textures are made null at the next drain. Releases: a
//!   placed chunk's, the pager's unmap, and a mip handle's release.
//!
//! A view of memory where a texture object lies (one the title created at
//! that address, or one the host writes) is not the registry's ([`takes`]):
//! its texture is the one `crate::resource::texture_at` makes for it, filled
//! at that object's events (below), or brought from the texture the host
//! writes there (`crate::texture::alias`).
//!
//! Streamed mip levels are held under handles (`crate::mips`), not in title
//! memory. A handle's shown texture is an entry of the registry keyed by
//! the handle (no address is a handle): [`lookup`], [`hold`] and [`linger`]
//! serve its views as any entry's; a texture given to a handle
//! before any drain sent its copies waits behind the entry until one does
//! ([`handle_shows`]). Its uploads and card copies
//! are `crate::mips`' own; no title memory is read for it. One host texture
//! may be the entry of several handles at once, or leave the registry and
//! come back under another handle (`crate::mips`, the kept textures): its
//! drain state (`ready`, `sent`) is the texture's and stays true, as nothing
//! writes it once a handle has shown it; `left` is the registry's, true
//! when the last entry holding it has left.
//!
//! Texture objects the title fills (resource objects: created at an
//! address, committed or in a heap, with no target, depth or unordered
//! flag) take their contents from the title's events too
//! (`crate::resource` `evented`), and so do the textures made for views
//! the title places at the memory of its own object there. A host copy of
//! such a texture is filled whole from its memory when it is made
//! ([`object_made`]: at its first use; when it has both a statement and a
//! slot of the view heap waiting for it, whichever comes second, [`feed`]
//! and `crate::descriptor` `WAITING`; the memory holds what the texture's
//! last event left, the initial data its creation tiled in for the first),
//! and again at each event:
//! the last Unmap of the Maps open on it after a lock that may have
//! written ([`object_unmapped`], the lock's mode left by the detour on
//! `tex_unlock`), and the video write-back. Video planes are texture
//! objects the decoder writes through pointers it keeps, with no lock: at
//! the player's write-back of a decoded set ([`video_written`], a detour on
//! `tex_bink_writeback_frame_planes`) each present plane is read whole at
//! its window-B address. Every such upload goes into the host copies of
//! the textures the title fills at the address (the title's own object and
//! the textures placed views of its memory show), ahead of the next
//! submission's lists (`Host::object_send`,
//! [`take_objects`]); from it a host copy is fed ([`serves`]). Until its
//! first event a host copy holds zeros.
//!
//! A texture whose contents are the host's (a target or unordered access
//! flag, or written by a host copy or resolve) is not filled from title
//! memory, with one exception: the title's lock that writes it. The last
//! Unmap of a lock whose mode may write (as `tex_unlock` states it) says the
//! texture's memory holds its contents then, whoever wrote it before; the
//! memory goes up whole into the texture's own host copy as for a texture
//! the title fills, and a host copy made after it is filled from it
//! ([`lock_written`]). The texture stays the host's otherwise.
//!
//! The registry's host textures are made in the copy state and leave each
//! drain in their resting state ([`Hosted::rest`]: shader read; for a
//! loaded handle's, shader read and copy source). No barrier of the title's
//! is passed to them and no list moves them, but for a loaded handle's
//! texture under a resource object of the title's (`crate::resource`
//! `at_handle`): a list moves that one for a use its resting state does
//! not hold, and back before it closes (`HostList::own_use`).
//!
//! The queue's lock protects the queue: upload memory is made with no lock
//! held and installed under the lock afterwards, what was decided before
//! decided again there ([`upload_then`]).

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::atomic::{
    AtomicBool, AtomicU64, AtomicUsize,
    Ordering::{AcqRel, Acquire, Relaxed, Release},
};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;

use crate::descriptor::View;
use crate::descriptor::host::By;

#[path = "texevents_versions.rs"]
mod versions;

pub(crate) use versions::summary_line as refill_dedup_summary_line;

const BUFFER: u32 = 1;
/// The most upload bytes that wait for a submission; past it an event's
/// bytes are read and detiled at the drain instead. Scaled down to 128 MiB on
/// `< 20 GiB` physical RAM ([`upload_bound`]).
const BOUND: u64 = 256 << 20;

/// Total host physical RAM in bytes (queried once via `GlobalMemoryStatusEx`).
fn total_physical_ram() -> u64 {
    static TOTAL: OnceLock<u64> = OnceLock::new();
    *TOTAL.get_or_init(|| {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        // SAFETY: plain data filled by the Win32 call.
        let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        // SAFETY: sized structure.
        if unsafe { GlobalMemoryStatusEx(&mut m) } != 0 {
            xiaohu_core::sim_pc::total_ram(m.ullTotalPhys)
        } else {
            0
        }
    })
}

/// Effective upload-queue byte ceiling for `total_phys` bytes of physical RAM:
/// 128 MiB on `< 20 GiB` RAM, [`BOUND`] (256 MiB) on larger systems.
fn upload_bound_for(total_phys: u64) -> u64 {
    const LOW_RAM: u64 = 20 << 30;
    const LOW_BOUND: u64 = 128 << 20;
    if total_phys != 0 && total_phys < LOW_RAM { LOW_BOUND } else { BOUND }
}

fn upload_bound() -> u64 {
    upload_bound_for(total_physical_ram())
}
/// Upload memory is cut from buffers of this size; a request over
/// [`OWN_UPLOAD`] gets a buffer of its own.
const ARENA: u64 = 32 << 20;
const OWN_UPLOAD: u64 = 8 << 20;
/// `D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT`.
const PLACEMENT: u64 = 512;
/// The host's shader-read state for textures.
const SHADER_READ: D3D12_RESOURCE_STATES =
    D3D12_RESOURCE_STATES(D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0 | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0);

/// The address a placed view's description names (words 10 and 11).
fn address(desc: &[u32; 16]) -> u64 {
    u64::from(desc[10]) | u64::from(desc[11]) << 32
}

/// Whether `view` is the registry's: a shader view of a texture placed in
/// memory where no texture object lies, or of a mip handle
/// (`crate::mips`).
pub(crate) fn takes(view: &View) -> bool {
    matches!(view, View::Placed(false, r, d) if r[0] != BUFFER
        && (crate::mips::is_handle(address(d)) || crate::resource::object_at(address(d)).is_none()))
}

/// How the levels of a texture of one description, from one first level,
/// go from title memory to the host.
pub(crate) struct Shape {
    /// The console layout of the full description, plane 0.
    layout: xiaohu_formats::texture::Layout,
    /// The title level that is the host texture's level 0.
    base: u32,
    /// The first title level uploaded: the view's first level, or 0 where
    /// the layout does not put the levels from it at the start.
    held: u32,
    /// The host texture's levels.
    levels: u32,
    /// The bytes from the address that hold the uploaded levels: what the
    /// detiling is handed (the whole layout where the levels are one run
    /// per slice).
    size: usize,
    /// The pieces of those bytes read from title memory, (offset, length):
    /// one run from 0. The rest of the `size` bytes is not read.
    runs: Vec<(u64, u64)>,
    /// The bytes of the levels shown: the entry's range.
    len: u64,
    /// The host texture's description (the title's from `base` on).
    desc: [u32; 14],
    footprints: OnceLock<Option<Footprints>>,
}

/// The uploaded subresources as the host lays them out for a copy (offsets
/// from the upload memory's start), and their bytes.
struct Footprints {
    parts: Vec<crate::texture::Part>,
    subresources: Vec<u32>,
    total: u64,
}

impl Shape {
    /// The console layout of the full description.
    pub(crate) fn layout(&self) -> &xiaohu_formats::texture::Layout {
        &self.layout
    }

    /// The title level that is the host texture's level 0, and the first
    /// title level it holds.
    pub(crate) fn levels(&self) -> (u32, u32) {
        (self.base, self.held)
    }

    /// The footprints, worked out from the description of its host
    /// textures (`host`, [`Hosted`]'s).
    fn footprints(&self, host: &D3D12_RESOURCE_DESC) -> Option<&Footprints> {
        self.footprints.get_or_init(|| footprints(host, self.held - self.base, self.base)).as_ref()
    }

    /// Whether the levels it shows, at `start`, meet `[from, to)`.
    fn meets(&self, start: u64, from: u64, to: u64) -> bool {
        if self.runs.len() > 1 {
            self.runs.iter().any(|&(at, len)| start + at < to && start + at + len > from)
        } else {
            start < to && start + self.len.max(1) > from
        }
    }
}

/// The footprints of the subresources from `first` on of a texture with
/// the host description `d`, for title levels from `base` on: of one slice
/// (or a 3D texture) every subresource from `first`; of several slices the
/// levels from `first` of each slice.
fn footprints(d: &D3D12_RESOURCE_DESC, first: u32, base: u32) -> Option<Footprints> {
    let host = crate::host::host()?;
    let mips = u32::from(d.MipLevels).max(1);
    let three_d = d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
    let slices = if three_d { 1 } else { u32::from(d.DepthOrArraySize).max(1) };
    let subresources = mips * slices;
    // The ranges of subresources copied, each (first, count).
    let ranges: Vec<(u32, u32)> = if first == 0 || slices == 1 {
        let first = first.min(subresources - 1);
        vec![(first, subresources - first)]
    } else {
        let first = first.min(mips - 1);
        (0..slices).map(|s| (s * mips + first, mips - first)).collect()
    };
    let mut parts = Vec::with_capacity(subresources as usize);
    let mut subs = Vec::with_capacity(subresources as usize);
    let mut total = 0u64;
    for (start, count) in ranges {
        // (A next range starts on the placement alignment; the first at 0.)
        total = total.checked_next_multiple_of(PLACEMENT)?;
        let mut footprints = vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); count as usize];
        let mut rows = vec![0u32; count as usize];
        let mut bytes = 0;
        // SAFETY: outputs for `count` subresources.
        unsafe {
            host.device.GetCopyableFootprints(
                d,
                start,
                count,
                0,
                Some(footprints.as_mut_ptr()),
                Some(rows.as_mut_ptr()),
                None,
                Some(&mut bytes),
            );
        }
        let added = parts.len();
        for (i, (mut footprint, rows)) in footprints.into_iter().zip(rows).enumerate() {
            footprint.Offset = footprint.Offset.checked_add(total)?;
            let sub = start + i as u32;
            let (mip, slice) = if three_d { (sub, 0) } else { (sub % mips, sub / mips) };
            parts.push(crate::texture::Part { mip: base + mip, slice, footprint, rows });
            subs.push(sub);
        }
        // total already includes the padded ends of all previous ranges.
        total = crate::texture::detile_upload_bytes(total.checked_add(bytes)?, &parts[added..])?;
    }
    Some(Footprints { parts, subresources: subs, total })
}

/// The pieces of a texture's memory laid out as `layout` that hold its
/// levels from `first` on, (offset, length), smallest level first in each
/// slice: one run from 0 for one slice (`Layout::bytes_from`), one run per
/// slice for several (slice s at s times the slice's size, its levels from
/// `first` a prefix of it: `tex_mip_commit_levels_q` 0x1443C4850 reads and
/// maps them so per slice). `None` where the layout's slices are not the
/// title's (3D, thick blocks, several samples) and `first` is not 0.
fn runs(layout: &xiaohu_formats::texture::Layout, first: u32) -> Option<Vec<(u64, u64)>> {
    let d = &layout.desc;
    if first == 0 || first >= d.mips {
        return Some(vec![(0, layout.size)]);
    }
    if layout.slices == 1 {
        return Some(vec![(0, layout.bytes_from(first))]);
    }
    if layout.thick || d.dimension == xiaohu_formats::texture::Dimension::Tex3d || d.samples != 1 {
        return None;
    }
    let end = layout.mips[first as usize..]
        .iter()
        .map(|m| match m.tail {
            Some(_) => layout.alignment,
            None => m.offset + u64::from(m.pitch) * u64::from(m.rows) * u64::from(d.element_bytes),
        })
        .max()
        .unwrap_or(layout.slice_size)
        .min(layout.slice_size);
    Some((0..u64::from(layout.slices)).map(|s| (s * layout.slice_size, end)).collect())
}

/// The textures the title placed in `[base, base + len)`, for the line of
/// the allocator whose arena that is (the textures of resources' chunks:
/// a mip texture is at a handle, not an address): how many, the bytes their
/// levels take there, and the bytes of the 4 KiB pages that lie wholly
/// inside them, textures that touch taken as one run.
pub(crate) fn placed_in(base: u64, len: u64) -> (u64, u64, u64) {
    fn pages((start, end): (u64, u64)) -> u64 {
        (end & !0xFFF).saturating_sub((start + 0xFFF) & !0xFFF)
    }
    with_registry(|r| {
        let (mut textures, mut bytes, mut whole) = (0u64, 0u64, 0u64);
        let mut run: Option<(u64, u64)> = None;
        for (&at, e) in r.entries.range(base..base.saturating_add(len)) {
            let end = at + e.shape.size as u64;
            textures += 1;
            bytes += e.shape.size as u64;
            run = match run {
                Some((start, reached)) if at <= reached => Some((start, reached.max(end))),
                Some(closed) => {
                    whole += pages(closed);
                    Some((at, end))
                }
                None => Some((at, end)),
            };
        }
        whole += run.map_or(0, pages);
        (textures, bytes, whole)
    })
}

/// The shape of a mip handle's texture of description `key` that holds the
/// levels from `first` on (`crate::mips`).
pub(crate) fn handle_shape(key: &[u32; 14], first: u32) -> Option<Arc<Shape>> {
    shape(key, first, true)
}

/// Several textures' runs at one address as one list: sorted, joined where
/// they meet.
fn union(mut all: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    all.sort_unstable();
    let mut out: Vec<(u64, u64)> = Vec::with_capacity(all.len());
    for (at, len) in all {
        match out.last_mut() {
            Some((a, l)) if *a + *l >= at => *l = (*l).max(at + len - *a),
            _ => out.push((at, len)),
        }
    }
    out
}

/// The hash of the runs of `bytes`: of all of them as one when they are a
/// single run from 0.
fn hash_runs(bytes: &[u8], runs: &[(u64, u64)]) -> blake3::Hash {
    if let [(0, len)] = runs {
        return blake3::hash(&bytes[..*len as usize]);
    }
    let mut h = blake3::Hasher::new();
    for &(at, len) in runs {
        h.update(&bytes[at as usize..(at + len) as usize]);
    }
    h.finalize()
}

/// Whether the host takes block-compressed textures whose top level is no
/// multiple of the block.
fn unaligned_blocks() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let Some(host) = crate::host::host() else { return false };
        let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS8::default();
        // SAFETY: a plain query into a struct of its size.
        let asked = unsafe {
            host.device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS8, (&raw mut o).cast(), size_of_val(&o) as u32)
        };
        let on = asked.is_ok() && o.UnalignedBlockTexturesSupported.as_bool();
        tracing::debug!(
            unaligned_blocks = on,
            "texture events: block-compressed host textures that start at a level smaller than the block{}",
            if on { " are made with that level on top" } else { " keep the title's top level" }
        );
        on
    })
}

/// Shapes by description key, first level shown and whether the texture is
/// a mip handle's (`crate::mips`); `None`: the layout library does not know
/// the description.
static SHAPES: Mutex<BTreeMap<([u32; 14], u32, bool), Option<Arc<Shape>>>> = Mutex::new(BTreeMap::new());

fn shape(key: &[u32; 14], first: u32, handle: bool) -> Option<Arc<Shape>> {
    if let Some(s) = SHAPES.lock().unwrap_or_else(|e| e.into_inner()).get(&(*key, first, handle)) {
        return s.clone();
    }
    let made = make_shape(key, first, handle).map(Arc::new);
    SHAPES.lock().unwrap_or_else(|e| e.into_inner()).insert((*key, first, handle), made.clone());
    made
}

/// The shape of a texture of description `key` whose view shows the levels
/// from `first` on. A placed texture holds them where the layout puts them
/// at the start of its memory (else all levels); a mip handle's texture
/// (`handle`) holds them always, of every slice: its levels come from the
/// handle's reads and card copies, not from title memory.
fn make_shape(key: &[u32; 14], first: u32, handle: bool) -> Option<Shape> {
    let layout = crate::resource::placed_layout(key)?;
    let mips = layout.desc.mips;
    if layout.desc.swizzle.xor() || mips == 0 {
        return None;
    }
    let shown = first > 0 && first < mips;
    let held = if shown && (layout.bytes_from(first) < layout.size || handle) { first } else { 0 };
    let block = layout.desc.block.max(1);
    let top = |n: u32| (n >> held).max(1);
    let unaligned = block > 1 && (top(layout.desc.width) % block != 0 || top(layout.desc.height) % block != 0);
    let base = if held > 0 && unaligned && !unaligned_blocks() { 0 } else { held };
    let size = layout.bytes_from(held);
    let (size, runs) = (size as usize, vec![(0, size)]);
    let len = crate::resource::placed_bytes_from(key, first).unwrap_or(size as u64);
    Some(Shape {
        base,
        held,
        levels: mips - base,
        size,
        runs,
        len,
        desc: crate::resource::placed_desc_from(key, base, mips),
        footprints: OnceLock::new(),
        layout,
    })
}

/// How an event found the registry: no entry at its address, the same
/// description with another first level, another description, the same
/// description and first level.
const NEW: usize = 0;
const LEVELS: usize = 1;
const OTHER: usize = 2;
const AGAIN: usize = 3;
/// The kind of a host texture made for a mip handle (`crate::mips`), in
/// [`Hosted`]'s counts (no event's kind is [`AGAIN`]).
const MIP_HANDLE: usize = 3;

/// A host texture of the registry.
///
/// The event that makes it only describes it. The texture itself is made
/// by the first that needs it ([`Hosted::texture`]): the texture thread,
/// handed the event's upload at once, before it reads the bytes; or, if
/// they come first, the drain that sends the upload or a bind or copy that
/// makes a slot showing it. With `XIAOHU_MIP_HANDLES_AHEAD`, a mip
/// handle's texture is made ahead too, once a copy into it is queued
/// ([`Hosted::make_ahead`]). Nothing of the title's call needs it: the call
/// writes a record, and the levels' footprints follow from the
/// description. Placing a texture in a heap in the title's call took 3.5
/// ms of a 20 ms stretch of the title's serial thread where many views
/// were written (a kernel trace).
pub(crate) struct Hosted {
    /// Monotonic unique identity for `XIAOHU_TEX_REFILL_DEDUP` snapshots.
    id: u64,
    /// Monotonic upload sequence assigned in queue order (`Late::new`).
    upload_seq: AtomicU64,
    /// The host's description of it.
    desc: D3D12_RESOURCE_DESC,
    /// The title's description it is made from ([`Shape`]'s).
    title: [u32; 14],
    /// The texture and its bytes on the card, once settled; `None` inside:
    /// the host had no memory after the allocator was ready. An unset cell retries.
    made: OnceLock<Option<(ID3D12Resource, u64)>>,
    /// Whose turn it is to make it: one thread at a time.
    making: HostedMaking,
    /// Whether a worker has tried in vain.
    tries: Tries,
    /// What a make ahead of the first need gave ([`Hosted::make_ahead`]),
    /// which [`Hosted::texture_making`] takes from here when
    /// `XIAOHU_MIP_HANDLES_AHEAD` is on; `None` inside: the host had no
    /// memory for it then, the allocator was unavailable, or the texture was
    /// needed first. A later need retries an unsettled make.
    ahead: OnceLock<Option<(ID3D12Resource, u64)>>,
    /// The kind of event that made it (not [`AGAIN`]), or [`MIP_HANDLE`].
    kind: usize,
    /// It has had a drain: it is in the shader-read state.
    ready: AtomicBool,
    /// The submission whose lists its first drain's copy went ahead of (0:
    /// not drained yet): a list of a submission before it may run before
    /// the copy ([`hold`]).
    sent: AtomicU64,
    /// A mip's piece, queried once before publication, outside the store lock.
    placement: OnceLock<crate::texheap::Placement>,
    #[cfg(test)]
    on_drop: Option<Box<dyn FnOnce() + Send + Sync>>,
    /// Copies into it queued and not drained yet.
    queued: std::sync::atomic::AtomicU32,
    /// Its entry left the registry (released, or replaced by a later event
    /// at its address): a slot held for it is decided again ([`due`]). A
    /// mip handle's texture may be the entry of several handles at once, and
    /// leave and enter again (`crate::mips`, the kept textures): it has left
    /// when the last entry that held it has ([`Hosted::enter`],
    /// [`Hosted::leave`], under the registry's lock).
    left: AtomicBool,
    /// The registry's entries that hold it.
    entries: std::sync::atomic::AtomicU32,
    /// The state each drain leaves it in, where every slot showing it reads
    /// it: the shader-read state ([`SHADER_READ`]); with a copy source too
    /// for a loaded handle's texture ([`Hosted::for_loaded`]).
    rest: D3D12_RESOURCE_STATES,
    /// The host views made of it (their words), each with the number of
    /// the last submission started when it was made ([`view_age`]).
    viewed: Mutex<Vec<([u32; 10], ViewNote)>>,
    /// The view words of the event that described it ([`placed`]): the
    /// view made ahead when the texture is made.
    first_view: OnceLock<[u32; 10]>,
    /// The first title level from which every level's bytes were there at
    /// its last read that went into a copy (`NEVER_READ`, `NONE_THERE`): its
    /// views start there (`XIAOHU_FILLED_LEVELS`, [`find`]); for
    /// `crate::texlevels` too.
    present: std::sync::atomic::AtomicU32,
}
// SAFETY: D3D12 resources and D3D12MA allocation references are free-threaded.
// The block vector lock serializes changes to a placement's pending state.
unsafe impl Send for Hosted {}
// SAFETY: as above.
unsafe impl Sync for Hosted {}

/// Host textures of the registry alive, and their bytes; made and retired
/// by event kind (and those of mip handles), since the start.
static NEXT_HOSTED_ID: AtomicU64 = AtomicU64::new(1);
static ALIVE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// The same by what a texture takes of its heap: up to each of
/// [`SIZES`], then more; the count and the bytes.
static ALIVE_BY: [[AtomicU64; 2]; SIZES.len() + 1] = [const { [AtomicU64::new(0), AtomicU64::new(0)] }; SIZES.len() + 1];
/// The bounds of [`ALIVE_BY`]'s classes, in bytes. A texture placed at the
/// default alignment takes 64 KiB at least (`crate::texheap`).
const SIZES: [u64; 7] = [16 << 10, 32 << 10, 64 << 10, 128 << 10, 256 << 10, 1 << 20, 4 << 20];

/// The class of [`ALIVE_BY`] a texture of `bytes` is in.
fn size_class(bytes: u64) -> usize {
    SIZES.iter().position(|&most| bytes <= most).unwrap_or(SIZES.len())
}
static MADE: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static RETIRED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// Host textures of the registry made, by who needed them first
/// ([`Maker`]), and those the host had no memory for; those made with
/// another description than the one their footprints were worked out from
/// (must be 0).
#[cfg(feature = "diagnostics")]
static MADE_BY: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
#[cfg(not(feature = "diagnostics"))]
static MADE_BY: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static NOT_MADE: AtomicU64 = AtomicU64::new(0);
static MADE_UNLIKE: AtomicU64 = AtomicU64::new(0);
/// Makes ahead ([`Hosted::make_ahead`]) the host had no memory for (left
/// to the maker that needs the texture). Written by the one thread that
/// makes ahead.
static AHEAD_FAILED: AtomicU64 = AtomicU64::new(0);

/// Host textures made ahead by the mip-handles worker (`Maker::Ahead`)
/// since the start.
pub(crate) fn made_ahead_count() -> u64 {
    MADE_BY[Maker::Ahead as usize].load(Relaxed)
}

/// Makes ahead (`Hosted::make_ahead`) the host had no memory for since the
/// start (left to the drain to retry after frame trim).
pub(crate) fn ahead_failed() -> u64 {
    AHEAD_FAILED.load(Relaxed)
}

/// Who needed a registry texture first and so made it.
#[derive(Clone, Copy)]
pub(crate) enum Maker {
    /// The texture thread, before it reads the levels' bytes.
    Thread = 0,
    /// A drain: its upload, or the read the texture thread had not
    /// reached.
    Drain = 1,
    /// A bind or a copy that makes a slot showing it.
    Slot = 2,
    /// The mip handles' copies ahead of a submission (`Host::mips_send`).
    #[cfg(feature = "diagnostics")]
    Handles = 3,
    /// The mip handles' thread that makes the textures of queued copies
    /// before the drain that sends them (`crate::mips`,
    /// `XIAOHU_MIP_HANDLES_AHEAD`).
    Ahead,
}

/// One try at making a value ahead of the first that needs it: `make` runs
/// unless a try was made before, or a maker that needs the value has asked
/// already ([`ahead_or_now`]). What the cell holds then, and whether
/// `make` ran.
fn try_ahead<T>(ahead: &OnceLock<Option<T>>, make: impl FnOnce() -> Option<T>) -> (&Option<T>, bool) {
    let mut ran = false;
    let held = ahead.get_or_init(|| {
        ran = true;
        make()
    });
    (held, ran)
}

/// The value for a maker that needs it now: the one a try ahead left in
/// `ahead`, else `make`'s. A try in the air is waited for, and none starts
/// after this, so one value is never made twice; a try that gave nothing
/// is no verdict, `make` runs all the same. With the value, whether it
/// came from ahead.
fn ahead_or_now<T: Clone>(ahead: &OnceLock<Option<T>>, make: impl FnOnce() -> Option<T>) -> (Option<T>, bool) {
    match ahead.get_or_init(|| None) {
        Some(value) => (Some(value.clone()), true),
        None => (make(), false),
    }
}

/// Lets one thread at a time make a hosted texture, while the others that need
/// it wait for what comes of that. The lock covers the flag alone: no thread
/// holds it across a host call.
#[derive(Default)]
struct HostedMaking {
    busy: Mutex<bool>,
    /// Told when a make ends, whatever came of it.
    ended: std::sync::Condvar,
}

/// What [`HostedMaking::turn`] gave.
enum HostedTurn<'a, T> {
    /// The caller makes the texture, until the guard is dropped.
    Make(HostedMakingGuard<'a>),
    /// A maker settled it: what it left.
    Settled(T),
}

impl HostedMaking {
    /// The caller's turn to make the texture, or what `settled` finds once a
    /// maker has settled it. Waits for a make in progress; one that ended with
    /// nothing settled hands the turn to one of those that waited.
    fn turn<T>(&self, settled: impl Fn() -> Option<T>) -> HostedTurn<'_, T> {
        let mut busy = self.busy.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(value) = settled() {
                return HostedTurn::Settled(value);
            }
            if !*busy {
                *busy = true;
                return HostedTurn::Make(HostedMakingGuard(self));
            }
            busy = self.ended.wait(busy).unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// Ends a hosted texture's make and wakes those that wait for it, also if the
/// make unwinds.
struct HostedMakingGuard<'a>(&'a HostedMaking);

impl Drop for HostedMakingGuard<'_> {
    fn drop(&mut self) {
        *self.0.busy.lock().unwrap_or_else(|e| e.into_inner()) = false;
        self.0.ended.notify_all();
    }
}

/// How long no texture is made again ([`Tries`]) once one that was found no
/// memory on the card a second time.
const AGAIN_REST_MS: u64 = 250;

/// Spaces the second tries of all textures: while the card stays full, a
/// thread stands in at most one that fails per [`AGAIN_REST_MS`].
struct RetryPace {
    /// No second try before this ([`crate::host::now_ms`]).
    rest_until: AtomicU64,
    /// Second tries that made the texture, that did not, and those left out.
    came: [AtomicU64; 3],
}

const AGAIN_MADE: usize = 0;
const AGAIN_FAILED: usize = 1;
const AGAIN_LEFT_OUT: usize = 2;
static RETRY_PACE: RetryPace = RetryPace::new();

impl RetryPace {
    const fn new() -> Self {
        Self { rest_until: AtomicU64::new(0), came: [const { AtomicU64::new(0) }; 3] }
    }

    fn due(&self, now: u64) -> bool {
        now >= self.rest_until.load(Relaxed)
    }

    fn failed(&self, now: u64) {
        self.rest_until.fetch_max(now + AGAIN_REST_MS, Relaxed);
    }

    /// Counts what came of one, and says so at the 1st, 2nd, 4th, 8th and so on.
    fn note(&self, what: usize) {
        self.came[what].fetch_add(1, Relaxed);
        let [made, failed, left_out] = self.came.each_ref().map(|n| n.load(Relaxed));
        if (made + failed + left_out).is_power_of_two() {
            tracing::info!(
                made,
                failed,
                left_out,
                "texture events: textures a worker found no card memory for, when they were needed \
                 (XIAOHU_BG_TEX_RETRY): made after all, refused again, not tried again"
            );
        }
    }
}

/// The tries at one texture: at most one ahead of need on a worker
/// ([`Hosted::make_before_need`]) and one by the thread that needs it.
#[derive(Default)]
struct Tries {
    /// A worker found no memory for it. Set and read by the one whose turn it
    /// is to make it ([`HostedMaking::turn`]).
    short: AtomicBool,
    /// Held by the storage reader that waits for the card with this texture's
    /// bytes ([`Hosted::make_at_landing`]), so that another one with more of them
    /// gets what comes of that, and does not give the texture up meanwhile.
    landing: Mutex<()>,
}

/// What came of a try ([`Tries::make`]).
#[derive(Debug, PartialEq, Eq)]
enum Tried<T> {
    Made(T),
    /// Nothing; one that needs it may ask again.
    NotYet,
    /// Nothing, as the card is full; whoever holds the bytes still may ask again
    /// ([`Tries::make_at_landing`] alone says so).
    Short,
    /// Nothing, and that settles it: its bytes are dropped, so a texture made
    /// later would be an empty one.
    Never,
}

impl Tries {
    /// One try with `make`, which gives the value and whether a failure is the
    /// card's (not the allocator missing still). `needed`: by a thread that
    /// needs it now. `retry` ([`crate::perf_flags::bg_tex_retry`]): a worker's
    /// failure leaves it to that thread; else it settles the texture.
    fn make<T>(
        &self,
        needed: bool,
        retry: bool,
        pace: &RetryPace,
        now: impl Fn() -> u64,
        make: impl FnOnce() -> (Option<T>, bool),
    ) -> Tried<T> {
        let again = self.short.load(Relaxed);
        if again && !needed {
            return Tried::NotYet;
        }
        if again && !pace.due(now()) {
            pace.note(AGAIN_LEFT_OUT);
            return Tried::Never;
        }
        match make() {
            (Some(value), _) => {
                if again {
                    pace.note(AGAIN_MADE);
                }
                Tried::Made(value)
            }
            (None, false) => Tried::NotYet,
            (None, true) => {
                if again {
                    // (By the clock after it: a refusal may take long.)
                    pace.failed(now());
                    pace.note(AGAIN_FAILED);
                }
                if needed || !retry {
                    return Tried::Never;
                }
                self.short.store(true, Relaxed);
                Tried::NotYet
            }
        }
    }

    /// One try by a storage reader that holds the bytes, as often as it likes
    /// ([`tries_at_landing`]): one ahead of need is the rule, here each is one,
    /// later. Two readers can land parts of one texture at a time, so each goes by
    /// what its own try came to, not by the mark they share.
    fn make_at_landing<T>(&self, retry: bool, make: impl FnOnce() -> (Option<T>, bool)) -> Tried<T> {
        match make() {
            (Some(value), _) => Tried::Made(value),
            (None, false) => Tried::NotYet,
            (None, true) if retry => {
                self.short.store(true, Relaxed);
                Tried::Short
            }
            (None, true) => Tried::Never,
        }
    }
}

/// Who tries to make a texture, and so what a full card means for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asks {
    /// One that needs it now: that settles it ([`Hosted::unmade`]).
    Need,
    /// A worker ahead of need ([`Tries::make`], not `needed`).
    Ahead,
    /// A storage reader with its bytes ([`Tries::make_at_landing`]).
    Landing,
}

/// The waits of the storage readers for a full card ([`tries_at_landing`]).
struct LandingWait {
    /// Nobody waits before this ([`ask_again`]).
    rest: AtomicU64,
    /// A reader waits now.
    taken: AtomicBool,
}

/// A round that got its memory only after so many ms is followed by a rest too:
/// texture after texture refused for a moment each would else add up.
const LONG_WAIT_MS: u64 = 40;

impl LandingWait {
    const fn new() -> Self {
        Self { rest: AtomicU64::new(0), taken: AtomicBool::new(false) }
    }

    /// The caller's turn to wait, until the guard is dropped; `None`: another
    /// reader waits. All of them at once would hold every read that is under way,
    /// and what the title waits for with them.
    fn turn(&self) -> Option<LandingTurn<'_>> {
        // (Made only for the one that got it: its end gives the turn back.)
        (!self.taken.swap(true, AcqRel)).then(|| LandingTurn(self))
    }
}

struct LandingTurn<'a>(&'a LandingWait);

impl Drop for LandingTurn<'_> {
    fn drop(&mut self) {
        self.0.taken.store(false, Release);
    }
}

/// The tries of a storage reader that still holds a texture's bytes: again after
/// each of [`ask_again`]'s waits, as for upload memory, one reader at a time and
/// not while the title is `held` until its reads are done. `one`: a try, and
/// whether this very call made the texture. The same comes back; None: no memory
/// after all of them, or none and this is no moment to wait.
fn tries_at_landing(
    at: &LandingWait,
    held: impl Fn() -> bool,
    now: impl Fn() -> u64,
    one: impl Fn() -> Tried<bool>,
    mut wait: impl FnMut(u64),
) -> Option<bool> {
    let ask = || match one() {
        Tried::Made(here) => Some(here),
        Tried::Short => None,
        Tried::NotYet | Tried::Never => Some(false),
    };
    let first = ask();
    if first.is_some() || held() {
        return first;
    }
    let _turn = at.turn()?;
    let (mut known, mut stood) = (true, 0);
    let made = ask_again(
        &at.rest,
        false,
        &now,
        held,
        // (Its first try is the one above.)
        || if std::mem::take(&mut known) { None } else { ask() },
        |ms| {
            stood += ms;
            wait(ms);
        },
    );
    if made.is_some() && stood >= LONG_WAIT_MS {
        at.rest.store(now() + 3 * stood, Relaxed);
    }
    made
}

/// Whether a failed make can be settled as a permanent per-texture failure.
fn allocator_failure_is_permanent(ready_before: bool, ready_after: bool) -> bool {
    ready_before && ready_after
}

/// Initializes `cell` at most once (caching `None` failures permanently) and
/// returns `(value, created_now)` where `created_now` is true only for the
/// single caller that initialized `Some(value)`.
#[cfg(test)]
fn make_once<T>(cell: &OnceLock<Option<T>>, init: impl FnOnce() -> Option<T>) -> (Option<&T>, bool) {
    let mut ran_init = false;
    let slot = cell.get_or_init(|| {
        ran_init = true;
        init()
    });
    (slot.as_ref(), ran_init && slot.is_some())
}

impl Hosted {
    /// For the levels of `shape`: described, not made yet. `None`: the
    /// description is no texture's.
    fn make(shape: &Shape, kind: usize) -> Option<Hosted> {
        crate::host::host()?;
        let desc = crate::resource::placed_host_desc(&shape.desc)?;
        Some(Hosted::described(desc, shape.desc, kind))
    }

    /// Of the host description `desc` made from the title's `title`, by
    /// `kind`: not made yet, and no host asked.
    fn described(desc: D3D12_RESOURCE_DESC, title: [u32; 14], kind: usize) -> Hosted {
        Hosted {
            id: NEXT_HOSTED_ID.fetch_add(1, Relaxed),
            upload_seq: AtomicU64::new(0),
            desc,
            title,
            made: OnceLock::new(),
            making: HostedMaking::default(),
            tries: Tries::default(),
            ahead: OnceLock::new(),
            kind,
            ready: AtomicBool::new(false),
            sent: AtomicU64::new(0),
            placement: OnceLock::new(),
            #[cfg(test)]
            on_drop: None,
            queued: Default::default(),
            left: AtomicBool::new(false),
            entries: Default::default(),
            rest: SHADER_READ,
            viewed: Mutex::new(Vec::new()),
            first_view: OnceLock::new(),
            present: std::sync::atomic::AtomicU32::new(NEVER_READ),
        }
    }

    /// A mip handle's texture never made, for tests of what holds one
    /// (`crate::mips`' store): no host is needed, and dropping it retires
    /// nothing.
    #[cfg(test)]
    pub(crate) fn never_made() -> Arc<Hosted> {
        Arc::new(Hosted::described(D3D12_RESOURCE_DESC::default(), [0; 14], MIP_HANDLE))
    }

    /// A mip handle's texture already placed on a test device, for isolated
    /// hardware tests of `crate::mips` and `crate::host::retire`: dropping it
    /// balances the alive counters and retires `texture` through
    /// `crate::host::retire`.
    #[cfg(test)]
    pub(crate) fn with_test_texture(texture: ID3D12Resource, bytes: u64) -> Arc<Hosted> {
        let hosted = Hosted::described(D3D12_RESOURCE_DESC::default(), [0; 14], MIP_HANDLE);
        hosted.count_made(bytes, None);
        let _ = hosted.made.set(Some((texture, bytes)));
        Arc::new(hosted)
    }

    #[cfg(test)]
    pub(crate) fn test_resource(&self) -> Option<ID3D12Resource> {
        self.made.get()?.as_ref().map(|(tex, _)| tex.clone())
    }

    /// A mip made ahead and a probe of its resource and allocation reference counts.
    #[cfg(test)]
    pub(crate) fn counted_mip() -> (Arc<Self>, impl Fn() -> [u32; 2]) {
        use crate::pieces::test_support::counted_resource;

        let (texture, resources) = counted_resource();
        let (piece, allocations) = counted_resource();
        let hosted = Self::with_test_texture(texture.clone(), 1);
        assert!(hosted.ahead.set(Some((texture, 1))).is_ok());
        assert!(hosted.placement.set(crate::texheap::Placement::test_piece(piece.into())).is_ok());
        (hosted, move || [resources.load(Relaxed), allocations.load(Relaxed)])
    }

    /// An unmade mip that reports when its last owner lets go, without a device.
    #[cfg(test)]
    pub(crate) fn with_drop_probe(probe: impl FnOnce() + Send + Sync + 'static) -> Arc<Self> {
        let mut hosted = Self::described(Default::default(), [0; 14], MIP_HANDLE);
        hosted.on_drop = Some(Box::new(probe));
        Arc::new(hosted)
    }

    /// For unit tests without a host device: an unsettled `Hosted` shell of
    /// an ordinary texture (not a mip handle).
    #[cfg(test)]
    fn never_made_shell() -> Arc<Hosted> {
        Arc::new(Hosted::described(D3D12_RESOURCE_DESC::default(), [0; 14], NEW))
    }

    /// For the levels of a mip handle's `shape` (`crate::mips`): described,
    /// not made yet. `None`: the description is no texture's.
    pub(crate) fn for_handle(shape: &Shape) -> Option<Arc<Hosted>> {
        Hosted::make(shape, MIP_HANDLE).map(Arc::new)
    }

    /// For a loaded handle's texture of `shape` (`crate::mips`): as
    /// [`Hosted::for_handle`], resting in the shader-read and copy-source
    /// states together, which a view and a copy out of it both read with
    /// no move (`crate::mips::level_image`).
    pub(crate) fn for_loaded(shape: &Shape) -> Option<Arc<Hosted>> {
        let mut hosted = Hosted::make(shape, MIP_HANDLE)?;
        hosted.rest = D3D12_RESOURCE_STATES(SHADER_READ.0 | D3D12_RESOURCE_STATE_COPY_SOURCE.0);
        Some(Arc::new(hosted))
    }

    /// The state each drain leaves it in ([`Hosted::rest`]).
    pub(crate) fn rest(&self) -> D3D12_RESOURCE_STATES {
        self.rest
    }

    /// True for loaded-handle textures (`Hosted::for_loaded`), whose resting
    /// state includes `COPY_SOURCE` beside shader-read.
    pub(crate) fn is_loaded_rest(&self) -> bool {
        (self.rest.0 & D3D12_RESOURCE_STATE_COPY_SOURCE.0) != 0
    }

    /// The host's description of it.
    pub(crate) fn desc(&self) -> &D3D12_RESOURCE_DESC {
        &self.desc
    }

    /// A drain moved it to the shader-read state, ahead of a submission
    /// that is not yet the one readers may rely on ([`Hosted::set_sent`]
    /// is told that one): a mip handle's texture between its first upload
    /// and the completion of its level set.
    pub(crate) fn drained(&self) {
        self.ready.store(true, Relaxed);
    }

    /// A read of `shape`'s levels at `address` for a copy into it found
    /// `missing` bytes of them not there: the first level from which all
    /// were there is noted ([`complete_from`]). Returns the level noted
    /// before.
    fn read_for_copy(&self, address: u64, shape: &Shape, missing: u64) -> u32 {
        let present = if missing == 0 { shape.held } else { complete_from(address, shape) };
        self.present.swap(present, Relaxed)
    }

    /// The texture, made now if none needed it before (`by`: who asks). A
    /// concurrent need returns without waiting; a make-ahead already in the air
    /// is waited for. A miss while the allocator is unavailable leaves this
    /// Hosted unsettled for a later retry; `unmade()` means the host had no
    /// memory after the allocator was ready.
    pub(crate) fn texture(&self, by: Maker) -> Option<&ID3D12Resource> {
        self.texture_making(by).0
    }

    /// Like [`Self::texture`], also returning whether this call created the
    /// host texture itself (false when already made, when a concurrent
    /// [`Self::make_ahead`] supplied it, or on failure).
    pub(crate) fn texture_making(&self, by: Maker) -> (Option<&ID3D12Resource>, bool) {
        self.texture_making_impl::<true>(by, Asks::Need)
    }

    /// The texture made on a thread of ours before the first that needs it
    /// (`crate::alloc_bg`); whether this call made it. Where the host has no
    /// memory for it now, that is no verdict (`XIAOHU_BG_TEX_RETRY`): the one
    /// that needs it tries once more, after the frame's trims ([`Tries`]).
    pub(crate) fn make_before_need(&self) -> bool {
        self.texture_making_impl::<true>(Maker::Thread, Asks::Ahead).1
    }

    /// The texture made by the storage reader that lands its last bytes, with no
    /// lock held; whether this call made it. Where the card has no memory now it
    /// is asked again for 315 ms at most (`XIAOHU_MIP_TEX_WAIT`): once this
    /// returns the bytes go, and the title, which counts the levels as there,
    /// does not ask for them again.
    pub(crate) fn make_at_landing(&self) -> bool {
        static WAITS: LandingWait = LandingWait::new();
        if crate::perf_flags::mip_tex_wait() {
            let _alone = self.tries.landing.lock().unwrap_or_else(|e| e.into_inner());
            let one = || match self.try_making::<true>(Maker::Thread, Asks::Landing) {
                Tried::Made((_, here)) => Tried::Made(here),
                Tried::NotYet => Tried::NotYet,
                Tried::Short => Tried::Short,
                Tried::Never => Tried::Never,
            };
            let made = tries_at_landing(&WAITS, crate::pager::held_for_streaming, crate::host::now_ms, one, |ms| {
                static SAID: std::sync::Once = std::sync::Once::new();
                SAID.call_once(|| {
                    tracing::warn!(
                        "texture events: no card memory for a streamed texture; asked for again (said once; \
                         XIAOHU_MIP_TEX_WAIT)"
                    );
                });
                std::thread::sleep(std::time::Duration::from_millis(ms));
            });
            let Some(made) = made else {
                self.give_up();
                return false;
            };
            if made || self.settled() {
                return made;
            }
        }
        self.texture_making(Maker::Thread).1
    }

    /// The bytes go and the card had no memory for it to the end: settled as
    /// never made ([`Hosted::unmade`]). Not by one more try as one that needs it:
    /// that asks the card again at once, in vain, and keeps the frame's own second
    /// tries waiting ([`RetryPace`]).
    fn give_up(&self) {
        if let HostedTurn::Make(_making) = self.making.turn(|| self.made.get()) {
            NOT_MADE.fetch_add(1, Relaxed);
            let _ = self.made.set(None);
        }
    }

    #[cfg(not(feature = "diagnostics"))]
    pub(crate) fn texture_making_uncounted(&self) -> (Option<&ID3D12Resource>, bool) {
        self.texture_making_impl::<false>(Maker::Drain, Asks::Need)
    }

    /// The texture, and whether this call made it.
    fn texture_making_impl<const COUNT_MAKER: bool>(&self, by: Maker, asks: Asks) -> (Option<&ID3D12Resource>, bool) {
        match self.try_making::<COUNT_MAKER>(by, asks) {
            Tried::Made((texture, here)) => (Some(texture), here),
            Tried::NotYet | Tried::Short | Tried::Never => (None, false),
        }
    }

    /// The texture and whether this call made it, or what stands in the way.
    fn try_making<const COUNT_MAKER: bool>(&self, by: Maker, asks: Asks) -> Tried<(&ID3D12Resource, bool)> {
        fn left(made: &Option<(ID3D12Resource, u64)>) -> Tried<(&ID3D12Resource, bool)> {
            made.as_ref().map_or(Tried::Never, |(texture, _)| Tried::Made((texture, false)))
        }
        if let Some(made) = self.made.get() {
            return left(made);
        }
        // Until it is made: others may wait for this very texture, and all
        // that make one for the allocator's and the driver's locks.
        let _raised = crate::ceiling::raise();
        let _making = match self.making.turn(|| self.made.get()) {
            HostedTurn::Settled(made) => return left(made),
            HostedTurn::Make(guard) => guard,
        };
        let make = || {
            // Check on both sides: another worker may publish the allocator while
            // this make is in flight, and that miss must not be cached as permanent.
            let allocator_was_ready = crate::texheap::allocator_ready();
            let (made, ahead) = if crate::perf_flags::mip_handles_ahead() {
                ahead_or_now(&self.ahead, || {
                    let _zone = xiaohu_tracy::zone!("texture events: a host texture for the placement");
                    self.make_texture(crate::host::host()?)
                })
            } else {
                let made = {
                    let _zone = xiaohu_tracy::zone!("texture events: a host texture for the placement");
                    crate::host::host().and_then(|host| self.make_texture(host))
                };
                (made, false)
            };
            let permanent = made.is_none()
                && allocator_failure_is_permanent(allocator_was_ready, crate::texheap::allocator_ready());
            (made.map(|made| (made, ahead)), permanent)
        };
        let retry = crate::perf_flags::bg_tex_retry();
        let tried = match asks {
            Asks::Landing => self.tries.make_at_landing(retry, make),
            _ => self.tries.make(asks == Asks::Need, retry, &RETRY_PACE, crate::host::now_ms, make),
        };
        let ((texture, bytes), ahead) = match tried {
            Tried::Made(made) => made,
            Tried::NotYet => return Tried::NotYet,
            Tried::Short => return Tried::Short,
            Tried::Never => {
                NOT_MADE.fetch_add(1, Relaxed);
                let _ = self.made.set(None);
                return Tried::Never;
            }
        };
        // Counted before the cell has it, so a reader that finds it
        // finds it counted.
        let maker = if ahead {
            Some(Maker::Ahead)
        } else if COUNT_MAKER {
            Some(by)
        } else {
            None
        };
        self.count_made(bytes, maker);
        let stored = self.made.set(Some((texture, bytes))).is_ok();
        match self.made.get().and_then(|made| made.as_ref()) {
            Some((texture, _)) => Tried::Made((texture, stored && !ahead)),
            None => Tried::Never,
        }
    }

    /// Makes its texture ahead of the first that needs it, on the mip
    /// handles' thread (`crate::mips`, `XIAOHU_MIP_HANDLES_AHEAD`), which
    /// holds no lock of theirs. One that needs it meanwhile waits for this
    /// make instead of placing a second texture ([`ahead_or_now`]); a failed
    /// ahead is left to the first need. If the allocator is unavailable, that
    /// need leaves this Hosted unsettled so a later ask can retry.
    pub(crate) fn make_ahead(&self) {
        if self.settled() {
            return;
        }
        let Some(host) = crate::host::host() else { return };
        let _raised = crate::ceiling::raise();
        let (made, ran) = try_ahead(&self.ahead, || {
            let _zone = xiaohu_tracy::zone!("texture events: a host texture made ahead");
            self.make_texture(host)
        });
        if made.is_some() {
            // Published at once, so it is counted and retired as any other.
            self.texture(Maker::Ahead);
        } else if ran {
            AHEAD_FAILED.fetch_add(1, Relaxed);
        }
    }

    /// Places its host texture and gives its bytes on the card, counting
    /// nothing but a texture made with another description than its own.
    /// `None`: the host had no memory for it.
    fn make_texture(&self, host: &crate::host::Host) -> Option<(ID3D12Resource, u64)> {
        let texture = crate::resource::placed_host_texture(&self.title)?;
        // SAFETY: plain queries on a live resource and device.
        let (made, bytes) = unsafe {
            let made = texture.GetDesc();
            (made, host.device.GetResourceAllocationInfo(0, &[made]).SizeInBytes)
        };
        // What the footprints go by ([`footprints`]).
        let d = &self.desc;
        let unlike = (made.Dimension, made.Width, made.Height, made.DepthOrArraySize, made.MipLevels)
            != (d.Dimension, d.Width, d.Height, d.DepthOrArraySize, d.MipLevels)
            || (made.Format, made.SampleDesc.Count) != (d.Format, d.SampleDesc.Count);
        if unlike && MADE_UNLIKE.fetch_add(1, Relaxed) == 0 {
            tracing::error!(
                ?made,
                described = ?d,
                "texture events: a host texture was made with another description than the one its levels' \
                 footprints were worked out from (said once; counted)"
            );
        }
        if self.kind == MIP_HANDLE
            && let Some(placement) = crate::texheap::Placement::of(&texture)
        {
            let _ = self.placement.set(placement);
        }
        Some((texture, bytes))
    }

    /// Counts a texture of `bytes` made by `by` as alive and made.
    fn count_made(&self, bytes: u64, by: Option<Maker>) {
        ALIVE[0].fetch_add(1, Relaxed);
        ALIVE[1].fetch_add(bytes, Relaxed);
        let sized = &ALIVE_BY[size_class(bytes)];
        sized[0].fetch_add(1, Relaxed);
        sized[1].fetch_add(bytes, Relaxed);
        MADE[self.kind].fetch_add(1, Relaxed);
        if let Some(by) = by {
            MADE_BY[by as usize].fetch_add(1, Relaxed);
        }
    }

    /// The texture if it was made.
    pub(crate) fn made(&self) -> Option<&ID3D12Resource> {
        self.made.get()?.as_ref().map(|(texture, _)| texture)
    }

    /// The placement of a made mip texture, without a driver query.
    pub(crate) fn placement(&self) -> Option<&crate::texheap::Placement> {
        self.placement.get()
    }

    /// Its bytes on the card, if it was made.
    pub(crate) fn bytes(&self) -> Option<u64> {
        self.made.get()?.as_ref().map(|(_, bytes)| *bytes)
    }

    /// Whether a maker settled it: its texture was made, or the host had
    /// no memory for it.
    pub(crate) fn settled(&self) -> bool {
        self.made.get().is_some()
    }

    /// The host had no memory for it (it never will).
    pub(crate) fn unmade(&self) -> bool {
        matches!(self.made.get(), Some(None))
    }

    /// An entry of the registry holds it from now on.
    fn enter(&self) {
        self.entries.fetch_add(1, Relaxed);
        self.left.store(false, Relaxed);
    }

    /// An entry that held it left the registry: it has left with the last.
    fn leave(&self) {
        if self.entries.fetch_sub(1, Relaxed) <= 1 {
            self.entries.store(0, Relaxed);
            self.left.store(true, Relaxed);
            if crate::perf_flags::tex_refill_dedup() {
                versions::remove(self.id);
            }
        }
    }

    fn next_upload_seq(&self) -> u64 {
        self.upload_seq.fetch_add(1, Relaxed).saturating_add(1)
    }

    /// Whether it has had a drain (it is in the shader-read state).
    pub(crate) fn ready(&self) -> bool {
        self.ready.load(Relaxed)
    }

    /// Its drain is recorded: its copy went ahead of submission `number`'s
    /// lists (the first such number is kept).
    pub(crate) fn set_sent(&self, number: u64) {
        let _ = self.sent.compare_exchange(0, number, Relaxed, Relaxed);
        self.ready.store(true, Relaxed);
    }

    /// Whether every list that runs after a write of a slot now is ordered
    /// after its first copy: the copy is on the queue, and every submission
    /// sent before it has finished (the host's one queue runs them in
    /// order).
    fn copied_before_any_reader(&self) -> bool {
        let sent = self.sent.load(Relaxed);
        sent != 0 && crate::host::finished() + 1 >= sent && (!view_age() || self.views_old())
    }

    /// What is noted of the host view of `words`, if anything.
    pub(crate) fn view_note(&self, words: &[u32; 10]) -> Option<ViewNote> {
        self.viewed.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|(w, _)| w == words).map(|&(_, note)| note)
    }

    /// Notes of the host view of `words` that it was made, or that none is
    /// made of them ([`note_view`]).
    pub(crate) fn view_noted(&self, words: &[u32; 10], note: ViewNote) {
        let mut viewed = self.viewed.lock().unwrap_or_else(|e| e.into_inner());
        note_view(&mut viewed, words, note);
        VIEWS_MOST.fetch_max(viewed.len() as u64, Relaxed);
    }

    /// Every submission started before any of its views was made has
    /// finished: no list on the card is older than a view of it.
    fn views_old(&self) -> bool {
        views_old_at(&self.viewed.lock().unwrap_or_else(|e| e.into_inner()), crate::host::finished())
    }
}

/// What is noted of a texture's host view of some view words
/// ([`Hosted::view_noted`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ViewNote {
    /// Made, with this many submissions started.
    Made(u64),
    /// The slot's write makes no view of these words (a texture the host
    /// had no memory for, a view that does not fit its texture): the slot
    /// reads null, and there is nothing to wait for.
    NoView,
}

/// Notes `note` of the view of `words` among a texture's `viewed`. The
/// first note that a view was made is kept: the view is as old as its
/// first making. A note that none is made gives way to a later note that
/// one was, which counts from then: it is never read as an old view.
fn note_view(viewed: &mut Vec<([u32; 10], ViewNote)>, words: &[u32; 10], note: ViewNote) {
    match viewed.iter_mut().find(|(w, _)| w == words) {
        None => viewed.push((*words, note)),
        Some((_, was @ ViewNote::NoView)) => *was = note,
        Some((_, ViewNote::Made(_))) => {}
    }
}

/// [`Hosted::views_old`] for the views `viewed` with `finished` submissions
/// finished (words no view is made of have none to be young).
fn views_old_at(viewed: &[([u32; 10], ViewNote)], finished: u64) -> bool {
    viewed.iter().all(|&(_, note)| !matches!(note, ViewNote::Made(stamp) if finished < stamp))
}

/// Whether a title slot waits before it is made of a view with `note`
/// (`None`: no view was made ahead, and the slot's write would make it),
/// with `finished` submissions finished. A view with no note waits as a
/// young one does: only a view known to be older than every list on the
/// card is shown.
fn view_young_at(note: Option<ViewNote>, finished: u64) -> bool {
    match note {
        None => true,
        Some(ViewNote::Made(stamp)) => finished < stamp,
        Some(ViewNote::NoView) => false,
    }
}

/// A slot is made of a registry texture only with a host view older than
/// every list on the card: under Wine, or with `XIAOHU_VIEW_AGE=1`
/// ([`view_age_mode`]).
///
/// The host writes a slot from the CPU while lists sent before may still
/// read it (a program that picks its textures by index reads whatever slot
/// its data names). The host's image view is made by the write
/// (`CreateShaderResourceView`), so such a list reads a view made after its
/// submission, which vkd3d-proton's descriptor QA reports ("view made
/// after the submission"). On a driver whose image descriptors are indices
/// into a table of its own (NVIDIA), a list older than the view can read
/// the entry's previous content: a view of memory freed since, a page
/// fault on the card (Xid 31, Xid 109 on Linux).
///
/// So the view is made ahead, in a slot of a heap no list reads
/// (`crate::descriptor::host` `preview`; vkd3d-proton keeps a texture's
/// views by description, so the slot's write finds that one): when the
/// texture is made, of its event's view ([`placed`]), and when a slot's
/// record is first judged ([`hold`]). And a slot waits, held on what it
/// shows, until every submission started before the view was made has
/// finished ([`Hosted::views_old`]).
pub(crate) fn view_age() -> bool {
    view_age_mode() == VIEW_AGE_HELD
}

/// [`view_age_mode`]: nothing is noted or held (native Windows, whose
/// descriptors carry the whole view).
const VIEW_AGE_UNWATCHED: u8 = 0;
/// [`view_age_mode`]: view ages are counted, nothing is held
/// (`XIAOHU_VIEW_AGE=0`, for an A/B).
const VIEW_AGE_COUNTED: u8 = 1;
/// [`view_age_mode`]: views are made ahead and slots wait for them.
const VIEW_AGE_HELD: u8 = 2;

/// What [`view_age`] does in this run ([`view_age_mode_of`]).
pub(crate) fn view_age_mode() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| view_age_mode_of(std::env::var_os("XIAOHU_VIEW_AGE").as_deref(), crate::host::on_wine()))
}

/// The mode for `XIAOHU_VIEW_AGE`'s value and whether we run under Wine:
/// held under Wine, unwatched on Windows. An off word (`xiaohu_core::switch`:
/// `0`, `off`, `false`, `no`) counts only, an on word holds; unset, empty
/// or any other value (warned of) leaves the platform's default.
fn view_age_mode_of(var: Option<&std::ffi::OsStr>, wine: bool) -> u8 {
    const WORDS: [&str; 8] = ["0", "off", "false", "no", "1", "on", "true", "yes"];
    match xiaohu_core::switch::word_in("XIAOHU_VIEW_AGE", var, &WORDS) {
        Some("0" | "off" | "false" | "no") => VIEW_AGE_COUNTED,
        Some(_) => VIEW_AGE_HELD,
        None if wine => VIEW_AGE_HELD,
        None => VIEW_AGE_UNWATCHED,
    }
}

/// Whether view ages are noted at all ([`view_age_mode`]).
pub(crate) fn view_age_watched() -> bool {
    view_age_mode() != VIEW_AGE_UNWATCHED
}

/// Title slots made of a registry texture by its view's age then: older
/// than every running submission; younger than one; with nothing running.
pub(crate) static VIEW_AGES: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Views first made in a list's own slot (`crate::descriptor::stage`,
/// which only lists recorded after the making read).
pub(crate) static VIEWS_BY_LISTS: AtomicU64 = AtomicU64::new(0);

/// Title slots that waited for a view with no note ([`view_young_at`]).
static VIEW_UNNOTED: AtomicU64 = AtomicU64::new(0);

/// The most views noted of one texture.
static VIEWS_MOST: AtomicU64 = AtomicU64::new(0);

/// The view-age counts, said once in 60 calls (a call a second).
pub(crate) fn view_age_line() {
    static CALLS: AtomicU64 = AtomicU64::new(0);
    if !view_age_watched() || CALLS.fetch_add(1, Relaxed) % 60 != 0 {
        return;
    }
    let ages: [u64; 3] = std::array::from_fn(|i| VIEW_AGES[i].load(Relaxed));
    tracing::info!(
        "  view age ({}): {} views made ahead; title slots made of a registry texture: {} of a view older than every \
         running submission, {} of a younger one, {} with nothing running; {} waited for a view not made ahead; {} views \
         first made in a list's own slot; at most {} views of one texture",
        if view_age() { "on" } else { "off" },
        crate::descriptor::host::PREVIEWS.load(Relaxed),
        ages[0],
        ages[1],
        ages[2],
        VIEW_UNNOTED.load(Relaxed),
        VIEWS_BY_LISTS.load(Relaxed),
        VIEWS_MOST.load(Relaxed),
    );
}

// A make ahead leaves two resource references. Release both before the
// allocation reference, even if publication stopped before setting made.
#[derive(Default)]
struct TextureOwners {
    made: Option<ID3D12Resource>,
    ahead: Option<ID3D12Resource>,
    placement: Option<crate::texheap::Placement>,
}

// Retirement may drop inline on an idle card. Conversely, a synchronous
// submission can bury an earlier retirement while it still holds submitted.
// In both cases the last lock on this thread must go before COM Release.
struct Retiring(TextureOwners);

impl Drop for Retiring {
    fn drop(&mut self) {
        if TEXTURE_LOCKS.get() != 0 {
            let owners = std::mem::take(&mut self.0);
            AFTER_UNLOCK.with_borrow_mut(|queue| queue.push(AfterUnlock::Release(owners)));
        }
    }
}

enum AfterUnlock {
    Retire(TextureOwners),
    Release(TextureOwners),
}

thread_local! {
    static TEXTURE_LOCKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static AFTER_UNLOCK: std::cell::RefCell<Vec<AfterUnlock>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Keeps texture retirement outside nested submission, mip and registry locks.
pub(crate) struct TextureLock<'a, T> {
    // Field order unlocks the mutex before draining, including on unwind.
    guard: std::sync::MutexGuard<'a, T>,
    _unlock: TextureUnlock,
}

impl<'a, T> TextureLock<'a, T> {
    /// Tracks a lock already acquired by the caller, preserving its lock order.
    pub(crate) fn new(guard: std::sync::MutexGuard<'a, T>) -> Self {
        TEXTURE_LOCKS.set(TEXTURE_LOCKS.get() + 1);
        Self { guard, _unlock: TextureUnlock }
    }
}

impl<T> std::ops::Deref for TextureLock<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.guard
    }
}

impl<T> std::ops::DerefMut for TextureLock<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.guard
    }
}

struct TextureUnlock;

impl Drop for TextureUnlock {
    fn drop(&mut self) {
        let remaining = TEXTURE_LOCKS.get() - 1;
        TEXTURE_LOCKS.set(remaining);
        if remaining == 0 {
            // Take the batch first: a release may re-enter the registry.
            for action in AFTER_UNLOCK.take() {
                match action {
                    AfterUnlock::Retire(owners) => crate::host::retire(Retiring(owners)),
                    AfterUnlock::Release(owners) => drop(owners),
                }
            }
        }
    }
}

impl Drop for Hosted {
    fn drop(&mut self) {
        #[cfg(test)]
        if let Some(probe) = self.on_drop.take() {
            probe();
        }
        if crate::perf_flags::tex_refill_dedup() {
            versions::remove(self.id);
        }
        let made = self.made.take().flatten().map(|(texture, bytes)| {
            ALIVE[0].fetch_sub(1, Relaxed);
            ALIVE[1].fetch_sub(bytes, Relaxed);
            let by = &ALIVE_BY[size_class(bytes)];
            by[0].fetch_sub(1, Relaxed);
            by[1].fetch_sub(bytes, Relaxed);
            RETIRED[self.kind].fetch_add(1, Relaxed);
            texture
        });
        let ahead = self.ahead.take().flatten().map(|(texture, _)| texture);
        let placement = self.placement.take();
        let owners = TextureOwners { made, ahead, placement };
        if owners.made.is_none() && owners.ahead.is_none() && owners.placement.is_none() {
            return;
        }
        if TEXTURE_LOCKS.get() == 0 {
            crate::host::retire(Retiring(owners));
        } else {
            AFTER_UNLOCK.with_borrow_mut(|queue| queue.push(AfterUnlock::Retire(owners)));
        }
    }
}

/// Events numbered in their order: an entry carries its last event's
/// number, so a doubt about an entry is settled by a later event at its
/// address (a new number there), whatever texture that event made.
static SERIAL: AtomicU64 = AtomicU64::new(1);

/// A texture the title placed, by its start address.
struct Entry {
    key: [u32; 14],
    /// The first level its last event showed.
    first: u32,
    /// Its last event's number ([`SERIAL`]) and kind ([`NEW`] and the others).
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    serial: u64,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    kind: usize,
    shape: Arc<Shape>,
    hosted: Arc<Hosted>,
    /// Drain-only read for writes in this event, reset even on a refill
    /// that reuses the same host texture.
    last_write: std::sync::Weak<Late>,
    /// Exact identity of a streamed mip texture across `Kind::Whole` handle
    /// exchanges (`None` for placed memory and loaded handles).
    mip_id: Option<crate::mips::MipIdentity>,
    /// For the check: the hash of the bytes read for its last upload, and
    /// the frame of its last event.
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    hash: Option<blake3::Hash>,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    frame: u64,
    /// With the check: the title's return chain of its last event.
    #[cfg(feature = "diagnostics")]
    chain: [u64; crate::writers::DEPTH],
}

/// Lock-free atomic counting filter over descriptor handles currently live in
/// the global [`REGISTRY`]'s `by_handle`, `lingering`, or `creation_slots` maps
/// (`XIAOHU_TEXEVENTS_NOT_SHOWN_FAST`). Updated exclusively under `REGISTRY`'s
/// mutex; a zero bucket count proves `not_shown(handle)` has nothing to remove
/// from `REGISTRY` and skips acquiring the global mutex.
const SLOT_FILTER_LEN: usize = 32_768;
const SLOT_FILTER_MASK: usize = SLOT_FILTER_LEN - 1;
static SLOT_FILTER_TOTAL: AtomicUsize = AtomicUsize::new(0);
static SLOT_FILTER_BUCKETS: [std::sync::atomic::AtomicU16; SLOT_FILTER_LEN] =
    [const { std::sync::atomic::AtomicU16::new(0) }; SLOT_FILTER_LEN];

#[inline]
fn slot_filter_bucket(handle: u64) -> usize {
    let mut x = handle;
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^= x >> 31;
    (x as usize) & SLOT_FILTER_MASK
}

#[inline]
fn slot_definitely_absent(handle: u64) -> bool {
    SLOT_FILTER_TOTAL.load(std::sync::atomic::Ordering::Acquire) == 0
        || SLOT_FILTER_BUCKETS[slot_filter_bucket(handle)].load(std::sync::atomic::Ordering::Acquire) == 0
}

/// Hardened 32,768-bucket atomic membership filter (`XIAOHU_TEXEVENTS_FILTER`,
/// default OFF) backed by invariant-preserving [`CountedSlotMap`] maps and
/// pre-lock RAII [`SlotClaim`] guards so concurrent teardowns from overlapping
/// descriptor heaps never observe a transient zero bucket during insertion,
/// replacement, or `by_handle -> lingering` transfer.
mod slot_filter {
    use std::collections::hash_map::Entry;
    use std::sync::atomic::{AtomicU16, Ordering};

    const BUCKET_BITS: u32 = 15;
    const BUCKET_COUNT: usize = 1 << BUCKET_BITS;

    #[inline]
    const fn bucket_of(handle: u64) -> usize {
        (handle.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> (u64::BITS - BUCKET_BITS)) as usize
    }

    #[inline]
    const fn sat_inc(count: u16) -> u16 {
        count.saturating_add(1)
    }

    /// Pin saturated (`u16::MAX`) or unexpectedly zero buckets at `u16::MAX`
    /// so a bucket never underflows or falsely reports empty.
    #[inline]
    const fn sat_dec(count: u16) -> u16 {
        match count {
            0 | u16::MAX => u16::MAX,
            n => n - 1,
        }
    }

    pub(super) struct BucketFilter([AtomicU16; BUCKET_COUNT]);

    impl BucketFilter {
        pub(super) const fn new() -> Self {
            Self([const { AtomicU16::new(0) }; BUCKET_COUNT])
        }

        #[inline]
        pub(super) fn may_contain(&self, handle: u64) -> bool {
            self.0[bucket_of(handle)].load(Ordering::Acquire) != 0
        }

        #[inline]
        pub(super) fn claim(&self, handle: u64) -> SlotClaim<'_> {
            self.update(handle, sat_inc);
            SlotClaim { filter: self, handle }
        }

        #[inline]
        fn update(&self, handle: u64, next: fn(u16) -> u16) {
            let _ = self.0[bucket_of(handle)].fetch_update(Ordering::AcqRel, Ordering::Relaxed, |n| Some(next(n)));
        }

        #[cfg(test)]
        pub(super) fn bucket_count(&self, handle: u64) -> u16 {
            self.0[bucket_of(handle)].load(Ordering::Acquire)
        }
    }

    /// Pre-lock RAII guard keeping `handle`'s bucket non-zero from before
    /// `REGISTRY` is locked until after the lock is released.
    pub(super) struct SlotClaim<'a> {
        filter: &'a BucketFilter,
        handle: u64,
    }

    impl Drop for SlotClaim<'_> {
        fn drop(&mut self) {
            self.filter.update(self.handle, sat_dec);
        }
    }

    /// Map keyed by title descriptor slot handle that automatically maintains
    /// an optional [`BucketFilter`] without transient zero gaps.
    pub(super) struct CountedSlotMap<V> {
        map: crate::host::FastMap<u64, V>,
        filter: Option<&'static BucketFilter>,
    }

    impl<V> Default for CountedSlotMap<V> {
        fn default() -> Self {
            Self { map: Default::default(), filter: None }
        }
    }

    impl<V> std::ops::Deref for CountedSlotMap<V> {
        type Target = crate::host::FastMap<u64, V>;
        fn deref(&self) -> &Self::Target {
            &self.map
        }
    }

    impl<V> CountedSlotMap<V> {
        pub(super) fn with_filter(filter: &'static BucketFilter) -> Self {
            Self { map: Default::default(), filter: Some(filter) }
        }

        pub(super) fn insert(&mut self, handle: u64, value: V) -> Option<V> {
            // Increment before inserting so concurrent probes never see 0.
            if let Some(filter) = self.filter {
                filter.update(handle, sat_inc);
            }
            let old = self.map.insert(handle, value);
            if old.is_some()
                && let Some(filter) = self.filter
            {
                filter.update(handle, sat_dec);
            }
            old
        }

        pub(super) fn remove(&mut self, handle: &u64) -> Option<V> {
            let old = self.map.remove(handle);
            if old.is_some()
                && let Some(filter) = self.filter
            {
                filter.update(*handle, sat_dec);
            }
            old
        }

        /// Moves `handle` into `dst` without letting the shared filter bucket
        /// drop to zero in between.
        pub(super) fn transfer_to<W>(
            &mut self,
            handle: u64,
            dst: &mut CountedSlotMap<W>,
            convert: impl FnOnce(V) -> W,
        ) -> bool {
            let Some(value) = self.map.remove(&handle) else {
                return false;
            };
            match dst.map.entry(handle) {
                Entry::Vacant(slot) => {
                    slot.insert(convert(value));
                }
                Entry::Occupied(mut slot) => {
                    slot.insert(convert(value));
                    if let Some(filter) = self.filter {
                        filter.update(handle, sat_dec);
                    }
                }
            }
            true
        }
    }
}

static HARDENED_FILTER: slot_filter::BucketFilter = slot_filter::BucketFilter::new();
static HARDENED_FILTER_SKIPPED: AtomicU64 = AtomicU64::new(0);
static HARDENED_FILTER_LOCKED: AtomicU64 = AtomicU64::new(0);
static HARDENED_FILTER_LOGGED: AtomicBool = AtomicBool::new(false);

/// Once-per-run INFO line proving `XIAOHU_TEXEVENTS_FILTER=1` ran with counts.
pub(crate) fn filter_summary_line() {
    if !crate::perf_flags::texevents_filter() {
        return;
    }
    let skipped = HARDENED_FILTER_SKIPPED.load(Relaxed);
    let locked = HARDENED_FILTER_LOCKED.load(Relaxed);
    if skipped == 0 && locked == 0 {
        return;
    }
    if !HARDENED_FILTER_LOGGED.swap(true, Relaxed) {
        let total = skipped + locked;
        let skip_pct = (skipped as f64 * 100.0) / total.max(1) as f64;
        tracing::info!(
            skipped,
            locked,
            skip_pct = format_args!("{skip_pct:.1}%"),
            "texevents (XIAOHU_TEXEVENTS_FILTER): hardened 32,768-bucket atomic slot filter active"
        );
    }
}

#[derive(Default)]
struct Registry {
    entries: BTreeMap<u64, Entry>,
    /// Title slots whose host slot shows a texture of the registry: by
    /// handle the view it was made from, and by address the handles and
    /// textures.
    by_handle: slot_filter::CountedSlotMap<Shown>,
    /// Title slots whose record a texture event wrote (device 0x230 through
    /// [`placed`]: the title's own view slot of the texture), with that
    /// record's key (`descriptor::record_key`). A record copied into a slot
    /// is not the slot's own ([`hold`]).
    written: BTreeMap<u64, u64>,
    by_address: BTreeMap<u64, Vec<(u64, Arc<Hosted>)>>,
    /// Live streamed mip handles awaiting their first publication, with the
    /// title slots whose mirrors found no texture for those handles.
    mip_creations: BTreeMap<u64, BTreeSet<u64>>,
    /// The reverse index, by title slot, for forgetting an overwritten view.
    creation_slots: slot_filter::CountedSlotMap<u64>,
    /// Title slots whose host slot still shows a texture whose memory the
    /// title released ([`release`]): the view it was made from and the
    /// texture, until the slot is made again or made null ([`linger`]). The
    /// console's slot names the released memory until the title writes it.
    lingering: slot_filter::CountedSlotMap<(Shown, Arc<Hosted>)>,
    /// By mip handle, in the order exchanged: the entries that wait behind
    /// the handle's entry until a drain has sent their texture's copies
    /// ([`handle_shows`], [`handle_sent`]).
    waiting: BTreeMap<u64, Vec<Entry>>,
    /// Where the check goes on.
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    cursor: u64,
    /// True only on the process-wide [`REGISTRY`] singleton so unit tests with
    /// local `Registry::default()` instances do not perturb global filter counts.
    track_global: bool,
}

impl Registry {
    fn new_global() -> Self {
        if crate::perf_flags::texevents_filter() {
            Self {
                by_handle: slot_filter::CountedSlotMap::with_filter(&HARDENED_FILTER),
                creation_slots: slot_filter::CountedSlotMap::with_filter(&HARDENED_FILTER),
                lingering: slot_filter::CountedSlotMap::with_filter(&HARDENED_FILTER),
                track_global: false,
                ..Self::default()
            }
        } else {
            Self { track_global: true, ..Self::default() }
        }
    }

    #[inline]
    fn filter_inc(&self, handle: u64) {
        Self::filter_inc_if(self.track_global, handle);
    }

    #[inline]
    fn filter_inc_if(track_global: bool, handle: u64) {
        if !track_global {
            return;
        }
        let b = &SLOT_FILTER_BUCKETS[slot_filter_bucket(handle)];
        let cur = b.load(Relaxed);
        if cur != u16::MAX {
            b.store(cur + 1, std::sync::atomic::Ordering::Release);
        }
        SLOT_FILTER_TOTAL.fetch_add(1, std::sync::atomic::Ordering::Release);
    }

    #[inline]
    fn filter_dec(&self, handle: u64) {
        Self::filter_dec_if(self.track_global, handle);
    }

    #[inline]
    fn filter_dec_if(track_global: bool, handle: u64) {
        if !track_global {
            return;
        }
        let b = &SLOT_FILTER_BUCKETS[slot_filter_bucket(handle)];
        let cur = b.load(Relaxed);
        if cur > 0 && cur != u16::MAX {
            b.store(cur - 1, std::sync::atomic::Ordering::Release);
        }
        SLOT_FILTER_TOTAL.fetch_sub(1, std::sync::atomic::Ordering::Release);
    }

    /// The slot at `handle` shows `hosted`, whose memory goes: from
    /// `by_handle` to `lingering`, the maps of a registry whose filter counts
    /// go by `track_global`. The slot is in one of them throughout, and so
    /// its bucket must not read empty in between: a [`not_shown`] that asks
    /// the filter in that moment, with no lock, would leave the slot be, and
    /// the slot, written with another view, would be found lingering after.
    fn lingers(
        by_handle: &mut slot_filter::CountedSlotMap<Shown>,
        lingering: &mut slot_filter::CountedSlotMap<(Shown, Arc<Hosted>)>,
        track_global: bool,
        handle: u64,
        hosted: &Arc<Hosted>,
    ) {
        // (Counted twice only if it lingered already.)
        let twice = track_global && by_handle.contains_key(&handle) && lingering.contains_key(&handle);
        let _ = by_handle.transfer_to(handle, lingering, |shown| (shown, hosted.clone()));
        if twice {
            Self::filter_dec_if(track_global, handle);
        }
    }

    /// The title slot at `handle` is made from `view` of the texture
    /// `found` has, or (none) shows no texture of the registry. (The slot is
    /// in no map for a moment. A [`not_shown`] that finds it so has come
    /// before this making, whose note is the later one.)
    fn show(&mut self, handle: u64, view: &View, found: &Found) {
        self.forget_slot(handle);
        let (Ok((hosted, _)), View::Placed(_, resource, desc)) = (&found.texture, view) else { return };
        let at = address(desc);
        let mut words = [0; 10];
        words.copy_from_slice(&desc[..10]);
        let mip_id = self.entries.get(&at).and_then(|e| e.mip_id);
        if self
            .by_handle
            .insert(
                handle,
                Shown { address: at, key: crate::resource::placed_desc_key(resource), view: words, mip_id },
            )
            .is_none()
        {
            self.filter_inc(handle);
        }
        self.by_address.entry(at).or_default().push((handle, hosted.clone()));
    }

    fn forget_slot(&mut self, handle: u64) {
        self.forget_creation_slot(handle);
        self.forget_shown(handle);
    }

    fn forget_shown(&mut self, handle: u64) {
        if !self.lingering.is_empty() && self.lingering.remove(&handle).is_some() {
            self.filter_dec(handle);
        }
        let Some(Shown { address: at, .. }) = self.by_handle.remove(&handle) else { return };
        self.filter_dec(handle);
        if let Some(slots) = self.by_address.get_mut(&at) {
            slots.retain(|(h, _)| *h != handle);
            if slots.is_empty() {
                self.by_address.remove(&at);
            }
        }
    }

    fn forget_creation_slot(&mut self, slot: u64) {
        if self.creation_slots.is_empty() {
            return;
        }
        if let Some(handle) = self.creation_slots.remove(&slot) {
            self.filter_dec(slot);
            if let Some(slots) = self.mip_creations.get_mut(&handle) {
                slots.remove(&slot);
            }
            CREATION_SLOTS_COUNT.store(self.creation_slots.len(), Relaxed);
        }
    }

    fn wait_for_mip(&mut self, handle: u64, slot: u64) {
        if let Some(slots) = self.mip_creations.get_mut(&handle) {
            slots.insert(slot);
            if self.creation_slots.insert(slot, handle).is_none() {
                self.filter_inc(slot);
            }
            CREATION_SLOTS_COUNT.store(self.creation_slots.len(), Relaxed);
        }
    }

    fn take_creation_slots(&mut self, handle: u64) -> BTreeSet<u64> {
        let slots = self.mip_creations.remove(&handle).unwrap_or_default();
        for slot in &slots {
            if self.creation_slots.remove(slot).is_some() {
                self.filter_dec(*slot);
            }
        }
        CREATION_SLOTS_COUNT.store(self.creation_slots.len(), Relaxed);
        slots
    }

    /// No entry at `address` after an event that makes none; the event is
    /// the address's last view write. The staged views' entries of the
    /// views written there before it end (`crate::descriptor::stage::left`).
    fn unplace(&mut self, address: u64) {
        self.remove_entry(address);
        crate::descriptor::stage::left(address, address + 1);
    }

    /// The entry at `address` leaves the registry, and those waiting
    /// behind it (a mip handle's, [`handle_shows`]).
    fn remove_entry(&mut self, address: u64) {
        self.remove_entry_with(address, |_| {});
    }

    /// The entry at `address` leaves the registry, and those waiting
    /// behind it (a mip handle's, [`handle_shows`]), moving each removed
    /// handle into `removed` without dropping it.
    fn remove_entry_into(&mut self, address: u64, removed: &mut Vec<Arc<Hosted>>) {
        self.remove_entry_with(address, |hosted| removed.push(hosted));
    }

    fn remove_entry_with(&mut self, address: u64, mut take: impl FnMut(Arc<Hosted>)) {
        if let Some(e) = self.entries.remove(&address) {
            e.hosted.leave();
            take(e.hosted);
        }
        self.remove_waiting_with(address, take);
    }

    fn remove_waiting_into(&mut self, address: u64, removed: &mut Vec<Arc<Hosted>>) {
        self.remove_waiting_with(address, |hosted| removed.push(hosted));
    }

    fn remove_waiting_with(&mut self, address: u64, mut take: impl FnMut(Arc<Hosted>)) {
        if !self.waiting.is_empty()
            && let Some(waiting) = self.waiting.remove(&address)
        {
            for e in waiting {
                e.hosted.leave();
                take(e.hosted);
            }
        }
    }

    /// The entry at `address` while it still has the texture `hosted`. None
    /// once its memory went ([`release`], which takes no [`EVENT`]): what is
    /// queued for the texture after that nobody drops any more, and the read
    /// would put what lies there then into a texture slots still show.
    fn entry_of(&mut self, address: u64, hosted: &Arc<Hosted>) -> Option<&mut Entry> {
        self.entries.get_mut(&address).filter(|e| Arc::ptr_eq(&e.hosted, hosted))
    }

    /// The starts of the entries whose range meets `[start, end)`.
    fn meeting(&self, start: u64, end: u64) -> Vec<u64> {
        let before = self.entries.range(..start).next_back().filter(|(a, e)| e.shape.meets(**a, start, end)).map(|(a, _)| *a);
        before.into_iter().chain(self.entries.range(start..end).map(|(a, _)| *a)).collect()
    }
}

static REGISTRY: Mutex<Option<Registry>> = Mutex::new(None);

fn with_registry<R>(f: impl FnOnce(&mut Registry) -> R) -> R {
    let mut g = TextureLock::new(REGISTRY.lock().unwrap_or_else(|e| e.into_inner()));
    f(g.get_or_insert_with(Registry::new_global))
}

/// An upload waiting for a drain.
struct Pending {
    late: Arc<Late>,
    /// The frame its event came in.
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    frame: u64,
}

/// A queued upload's bytes. The title leaves the memory a view names as it
/// is from the view's write to the memory's release (on the console the GPU
/// reads it there at every draw), so the bytes need not be read inside the
/// title's call: the texture thread reads and detiles them ([`read_late`]),
/// or the drain that reaches the upload first. A release of the memory
/// marks the upload ([`release`], before the memory goes): a read that ends
/// after the mark is thrown away, and none starts.
struct Late {
    hosted: Arc<Hosted>,
    shape: Arc<Shape>,
    address: u64,
    /// Strictly increasing upload sequence number on `hosted` in queue order.
    seq: u64,
    state: Mutex<Bytes>,
    /// Told when a read ends or the upload is dropped (a drain waits for a
    /// read the texture thread is in).
    settled: std::sync::Condvar,
    /// The drain sequence that last left it for a later one, its host texture
    /// not to be made yet ([`settle_miss`]); [`NEVER_LEFT`]: none did.
    left_by: AtomicU64,
    /// When `XIAOHU_TEXEVENTS_DEFER_BLOCKED=1`, a blocked head registers a weak
    /// pointer to its owning shard under `self.state` so external settlement
    /// (drain or release) resumes only this address without stalling the shard.
    deferred: OnceLock<std::sync::Weak<DeferShard>>,
    /// Ensures a deferred head enqueues at most one `Resume(address)` wakeup.
    deferred_woken: AtomicBool,
    /// A drain found no upload memory for it and went without its copy
    /// ([`settle_refused`]): its bytes are owed.
    refused: AtomicBool,
    /// It stands for the owed bytes of one that a drain went without, whose
    /// texture is in its resting state by now: refused again, it just waits.
    owed: bool,
    /// With [`tex_lend`]: the texture worker that is reading it, and whether a
    /// drain that waits has lent it its priority. Taken only under `state`.
    reader: Mutex<Option<(crate::ceiling::Lendable, bool)>>,
}

/// `XIAOHU_TEX_LEND` (alias `VICTORY_TEX_LEND`, default off, not measured yet):
/// the texture workers run below normal priority, and a drain that finds an
/// upload one of them is in the middle of waits for it, with the submission.
/// On a full processor such a worker may stand meanwhile. On, it has the
/// waiting thread's priority until that upload is read.
fn tex_lend() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_core::switch::on_either("XIAOHU_TEX_LEND", "VICTORY_TEX_LEND");
        if on {
            tracing::info!("texture events: a texture worker a drain waits for gets its priority (XIAOHU_TEX_LEND)");
        }
        on
    })
}

/// Drains' waits in which a worker was lent a priority.
static LENT: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// A texture worker's own handle, for whoever waits for it ([`tex_lend`]).
    static WORKER: std::cell::Cell<Option<crate::ceiling::Lendable>> = const { std::cell::Cell::new(None) };
}

/// Said by a texture worker at its start, once it has its priority.
fn worker_can_be_lent() {
    if tex_lend() {
        WORKER.set(crate::ceiling::Lendable::this_thread());
    }
}

/// [`Late::left_by`] of an upload no drain left.
const NEVER_LEFT: u64 = u64::MAX;
// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Late {}
// SAFETY: as above.
unsafe impl Sync for Late {}

enum Bytes {
    /// Not read yet.
    Waiting,
    /// One thread is reading them.
    Reading,
    /// In upload memory (the buffer, offset in it, and leading subresource
    /// part count to copy; none: they could not be detiled, no copy), with
    /// the bytes counted against [`BOUND`].
    Read(Option<(ID3D12Resource, u64, usize)>, u64),
    /// Exact byte-identical refill skipped by `XIAOHU_TEX_REFILL_DEDUP`: no
    /// upload memory and no GPU copy.
    Skipped,
    /// Their memory was released first: no copy, only the move to the
    /// shader-read state.
    Dropped,
}

impl Late {
    fn new(hosted: Arc<Hosted>, shape: Arc<Shape>, address: u64) -> Arc<Late> {
        Self::queued(hosted, shape, address, false)
    }

    fn queued(hosted: Arc<Hosted>, shape: Arc<Shape>, address: u64, owed: bool) -> Arc<Late> {
        let seq = hosted.next_upload_seq();
        Arc::new(Late {
            hosted,
            shape,
            address,
            seq,
            state: Mutex::new(Bytes::Waiting),
            settled: std::sync::Condvar::new(),
            left_by: AtomicU64::new(NEVER_LEFT),
            deferred: OnceLock::new(),
            deferred_woken: AtomicBool::new(false),
            refused: AtomicBool::new(false),
            owed,
            reader: Mutex::new(None),
        })
    }

    /// The upload that brings its bytes later, if a drain goes without them
    /// for want of upload memory ([`Queue::take_read`]). It reads title memory
    /// as it is then, which a later event of the texture's wrote at most.
    fn owing(&self) -> Option<Arc<Late>> {
        if !self.refused.load(Relaxed) || !matches!(*self.state(), Bytes::Read(None, _)) {
            return None;
        }
        self.hosted.queued.fetch_add(1, Relaxed);
        Some(Self::queued(self.hosted.clone(), self.shape.clone(), self.address, true))
    }

    #[inline]
    fn is_pending(bytes: &Bytes) -> bool {
        matches!(bytes, Bytes::Waiting | Bytes::Reading)
    }

    /// Registers `shard` under `self.state` iff this event is still pending
    /// (`Waiting` or `Reading`). Returns `true` when registered (the caller
    /// must park this address until external settlement wakes it), or `false`
    /// if the event is already settled (`Read`/`Skipped`/`Dropped`).
    fn try_defer_if_pending(&self, shard: &Arc<DeferShard>) -> bool {
        let state = self.state();
        if !Self::is_pending(&state) {
            return false;
        }
        let _ = self.deferred.get_or_init(|| Arc::downgrade(shard));
        true
    }

    /// Wakes the shard that parked this head, at most once. Fast no-op when
    /// `XIAOHU_TEXEVENTS_DEFER_BLOCKED` is off or this event was never parked.
    #[inline]
    fn wake_deferred_once(&self) {
        if let Some(weak) = self.deferred.get()
            && !self.deferred_woken.swap(true, AcqRel)
            && let Some(shard) = weak.upgrade()
        {
            shard.resume(self.address);
        }
    }

    /// Whether the drain `number` left it for a later one.
    fn left_in(&self, number: u64) -> bool {
        self.left_by.load(Acquire) == number
    }

    /// Whether the drain `number` has still to read it, or to wait for the
    /// read a texture worker is in.
    fn unread(&self, number: u64) -> bool {
        match *self.state() {
            Bytes::Reading => true,
            Bytes::Waiting => !self.left_in(number),
            Bytes::Read(..) | Bytes::Skipped | Bytes::Dropped => false,
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, Bytes> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn reader(&self) -> std::sync::MutexGuard<'_, Option<(crate::ceiling::Lendable, bool)>> {
        self.reader.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Lends the worker that reads it this thread's priority, once. The caller
    /// holds `state` and has seen it `Reading`: the worker, which takes the
    /// loan back under the same lock, has not ended the read yet.
    fn lend_to_reader(&self) {
        if let Some((worker, lent)) = &mut *self.reader()
            && !*lent
            && worker.lend()
        {
            *lent = true;
            let times = LENT.fetch_add(1, Relaxed) + 1;
            if times.is_power_of_two() {
                tracing::info!(times, "texture events: a drain waited for a texture worker and lent it its priority");
            }
        }
    }

    fn begin_read<F: Fn(u64, u64)>(&self, by_drain: bool, unreserve: F) -> Option<Reading<'_, F>> {
        let mut state = self.state();
        while by_drain && matches!(*state, Bytes::Reading) {
            self.lend_to_reader();
            state = self.settled.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        if !matches!(*state, Bytes::Waiting) {
            return None;
        }
        *state = Bytes::Reading;
        if !by_drain && let Some(worker) = WORKER.get() {
            *self.reader() = Some((worker, false));
        }
        Some(Reading { late: self, by_drain, active: true, reserved: 0, epoch: 0, unreserve })
    }
}

/// Owns the turn until it publishes a result. A worker that unwinds leaves
/// the read to the drain, unless a release already dropped it.
struct Reading<'a, F: Fn(u64, u64)> {
    late: &'a Late,
    by_drain: bool,
    active: bool,
    reserved: u64,
    epoch: u64,
    unreserve: F,
}

impl<F: Fn(u64, u64)> Reading<'_, F> {
    fn reserve(&mut self, q: &mut Queue, bytes: u64) {
        if self.by_drain {
            return;
        }
        q.bytes += bytes;
        self.reserved = bytes;
        self.epoch = q.epoch;
    }

    fn settle_in_place(&mut self, to: Bytes) -> bool {
        let kept = self.publish(to);
        if kept {
            // The queue now owns the reservation until release or drain.
            self.reserved = 0;
        }
        kept
    }

    fn settle(mut self, to: Bytes) -> bool {
        self.settle_in_place(to)
    }

    fn publish(&mut self, to: Bytes) -> bool {
        let mut state = self.late.state();
        let kept = matches!(*state, Bytes::Reading);
        if kept {
            *state = to;
        }
        let settled_now = !Late::is_pending(&state);
        self.active = false;
        // Also of a read whose memory was released meanwhile: a loan never outlives its read.
        let reader = self.late.reader().take();
        drop(state);
        self.late.settled.notify_all();
        if let Some((worker, true)) = reader {
            worker.give_back();
        }
        if settled_now {
            self.late.wake_deferred_once();
        }
        kept
    }
}

impl<F: Fn(u64, u64)> Drop for Reading<'_, F> {
    fn drop(&mut self) {
        if self.active {
            self.publish(Bytes::Waiting);
        }
        // Release takes QUEUE before the state lock. Never hold the latter here.
        if self.reserved != 0 {
            (self.unreserve)(self.epoch, self.reserved);
        }
    }
}

fn drop_for_release(
    state: &Mutex<Bytes>,
    settled: &std::sync::Condvar,
) -> Option<(u64, Bytes)> {
    let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
    let old = std::mem::replace(&mut *guard, Bytes::Dropped);
    let freed = match &old {
        Bytes::Dropped => return None,
        Bytes::Read(_, bytes) => *bytes,
        Bytes::Waiting | Bytes::Reading | Bytes::Skipped => 0,
    };
    drop(guard);
    settled.notify_all();
    Some((freed, old))
}

/// Ends a read of `late` whose host texture was not made. One the host had no
/// memory for has no copy, and its entry leaves: its views read null. One that
/// could not be made yet (the allocator is not there) waits again and keeps its
/// entry. Whether it waits again.
fn settle_miss(reading: Reading<'_, impl Fn(u64, u64)>) -> bool {
    let late = reading.late;
    let unmade = late.hosted.unmade();
    let to = if unmade { Bytes::Read(None, 0) } else { Bytes::Waiting };
    if !reading.settle(to) {
        return false;
    }
    if !unmade {
        return true;
    }
    add(REFUSED, 1);
    let gone = with_registry(|r| {
        let its = r.entries.get(&late.address).is_some_and(|e| Arc::ptr_eq(&e.hosted, &late.hosted));
        if its {
            r.unplace(late.address);
        }
        its
    });
    if gone {
        told(late.address);
    }
    false
}

/// Ends a read that got no upload memory. The texture thread's waits for the
/// drain. A drain's goes without the copy, so that its texture comes to the
/// state its slots read it in, and its bytes are owed ([`Late::owing`]). One
/// owed already waits for a later drain: whether it does.
fn settle_refused(reading: &mut Reading<'_, impl Fn(u64, u64)>) -> bool {
    let late = reading.late;
    if !reading.by_drain || late.owed {
        return reading.settle_in_place(Bytes::Waiting) && reading.by_drain;
    }
    late.refused.store(true, Relaxed);
    reading.settle_in_place(Bytes::Read(None, 0));
    false
}

/// Reads and detiles `late`'s bytes unless that is done, being done by the
/// other reader (a drain then waits for it) or of no use any more.
/// `by_drain`: a drain reads what the texture thread has not reached; the
/// texture thread leaves an upload over the upload bound to the drain.
/// Whether it waits again because its host texture could not be made yet
/// ([`settle_miss`]), or its owed bytes still have no upload memory
/// ([`settle_refused`]): asking again at once would find no more.
fn read_late(late: &Late, by_drain: bool) -> bool {
    if by_drain && late.owed && !ASKING.due(crate::host::now_ms()) && matches!(*late.state(), Bytes::Waiting) {
        return true;
    }
    let Some(mut reading) = late.begin_read(by_drain, |epoch, n| with_queue(|q| q.unreserve(epoch, n))) else {
        return false;
    };
    let _zone = xiaohu_tracy::zone!("texture events: detile");
    #[cfg(feature = "diagnostics")]
    let began = std::time::Instant::now();
    // No lock is held over the read: a release marks the upload and goes on.
    // The host texture, if no slot needed it yet: here, on the texture
    // thread, for nearly every one.
    // Its event's view is made with it, long before a slot shows it
    // ([`view_age`]).
    if view_age()
        && let Some(words) = late.hosted.first_view.get()
    {
        crate::descriptor::host::preview(&late.hosted, words, if by_drain { Maker::Drain } else { Maker::Thread });
    }
    if late.hosted.texture(if by_drain { Maker::Drain } else { Maker::Thread }).is_none() {
        return settle_miss(reading);
    }
    let footprints = late.shape.footprints(&late.hosted.desc);
    let bound = upload_bound();
    let reader = if by_drain { Reader::Drain } else { Reader::Thread };
    let dedup_eligible = crate::perf_flags::tex_refill_dedup()
        && late.hosted.kind != MIP_HANDLE
        && late.shape.runs.as_slice() == [(0, late.shape.size as u64)]
        && versions::is_size_eligible(late.shape.size);
    if dedup_eligible {
        let Some(f) = footprints else {
            reading.settle(if by_drain { Bytes::Read(None, 0) } else { Bytes::Waiting });
            if by_drain {
                versions::remove(late.hosted.id);
            }
            return false;
        };
        enum DedupRead {
            Done,
            /// No upload memory: it waits for a later drain ([`settle_refused`]).
            Left,
            Skipped,
            Uploaded(u64),
        }
        let mut hash = None;
        let (outcome, _missing) = with_runs_checked(
            late.address,
            late.shape.size,
            &late.shape.runs,
            reader,
            |tiled, all_readable| {
                if check_on() {
                    hash = Some(hash_runs(tiled, &late.shape.runs));
                }
                let sig = versions::ShapeSig {
                    base: late.shape.base,
                    held: late.shape.held,
                    size: late.shape.size,
                };
                let single_slice_multi_mip = f.parts.len() > 1
                    && late.shape.layout.slices == 1
                    && !late.shape.layout.thick
                    && late.shape.layout.desc.dimension != xiaohu_formats::texture::Dimension::Tex3d
                    && late.shape.layout.desc.samples == 1;
                let (part_mip_ends, part_upload_ends) = if single_slice_multi_mip && late.seq > 1 {
                    let mip_ends: Vec<u64> = f
                        .parts
                        .iter()
                        .map(|p| late.shape.layout.bytes_from(p.mip))
                        .collect();
                    let upload_ends: Vec<u64> = f
                        .parts
                        .iter()
                        .map(|p| {
                            let fp = p.footprint.Footprint;
                            p.footprint.Offset
                                + u64::from(fp.RowPitch)
                                    * u64::from(p.rows)
                                    * u64::from(fp.Depth)
                        })
                        .collect();
                    (mip_ends, upload_ends)
                } else {
                    (Vec::new(), Vec::new())
                };
                let decision = versions::plan(
                    late.hosted.id,
                    late.seq,
                    sig,
                    tiled,
                    all_readable,
                    single_slice_multi_mip,
                    &part_mip_ends,
                    &part_upload_ends,
                    f.total,
                );
                match decision {
                    versions::RefillDecision::SkipAll => {
                        if reading.settle_in_place(Bytes::Skipped) {
                            versions::commit_skip(late.hosted.id, late.seq, f.total, f.parts.len());
                            DedupRead::Skipped
                        } else {
                            add(READ_RELEASED, 1);
                            DedupRead::Done
                        }
                    }
                    versions::RefillDecision::PartialPrefix {
                        dirty_parts,
                        dirty_upload_bytes,
                        first_diff,
                    } => {
                        let memory = upload_then(
                            dirty_upload_bytes,
                            Refused::Later,
                            |q| by_drain || q.bytes == 0 || q.bytes + dirty_upload_bytes <= bound,
                            |q, cut| {
                                reading.reserve(q, dirty_upload_bytes);
                                cut
                            },
                        );
                        let Some((buffer, offset, at)) = memory else {
                            let left = settle_refused(&mut reading);
                            if by_drain {
                                versions::remove(late.hosted.id);
                            }
                            return if left { DedupRead::Left } else { DedupRead::Done };
                        };
                        let detiled = crate::texture::detile_into(
                            &late.shape.layout,
                            tiled,
                            at,
                            &f.parts[..dirty_parts],
                        );
                        let counted = reading.reserved;
                        if !reading.settle_in_place(Bytes::Read(
                            detiled.then_some((buffer, offset, dirty_parts)),
                            counted,
                        )) {
                            add(READ_RELEASED, 1);
                            return DedupRead::Done;
                        }
                        if !detiled {
                            versions::remove(late.hosted.id);
                            add(NOT_DETILED, 1);
                            return DedupRead::Done;
                        }
                        versions::commit_partial(
                            late.hosted.id,
                            late.seq,
                            sig,
                            tiled,
                            first_diff,
                            f.total.saturating_sub(dirty_upload_bytes),
                            f.parts.len().saturating_sub(dirty_parts),
                        );
                        DedupRead::Uploaded(dirty_upload_bytes)
                    }
                    versions::RefillDecision::FullUpload { record_snapshot, .. } => {
                        let memory = upload_then(
                            f.total,
                            Refused::Later,
                            |q| by_drain || q.bytes == 0 || q.bytes + f.total <= bound,
                            |q, cut| {
                                reading.reserve(q, f.total);
                                cut
                            },
                        );
                        let Some((buffer, offset, at)) = memory else {
                            let left = settle_refused(&mut reading);
                            if by_drain {
                                versions::remove(late.hosted.id);
                            }
                            return if left { DedupRead::Left } else { DedupRead::Done };
                        };
                        let detiled =
                            crate::texture::detile_into(&late.shape.layout, tiled, at, &f.parts);
                        let counted = reading.reserved;
                        if !reading.settle_in_place(Bytes::Read(
                            detiled.then_some((buffer, offset, f.parts.len())),
                            counted,
                        )) {
                            add(READ_RELEASED, 1);
                            return DedupRead::Done;
                        }
                        if !detiled {
                            versions::remove(late.hosted.id);
                            add(NOT_DETILED, 1);
                            return DedupRead::Done;
                        }
                        if record_snapshot {
                            versions::commit_full(late.hosted.id, late.seq, sig, tiled);
                        }
                        DedupRead::Uploaded(f.total)
                    }
                }
            },
        );
        let upload_bytes = match outcome {
            DedupRead::Done => return false,
            DedupRead::Left => return true,
            DedupRead::Skipped => {
                if hash.is_some() {
                    with_registry(|r| {
                        if let Some(e) = r.entries.get_mut(&late.address)
                            && Arc::ptr_eq(&e.hosted, &late.hosted)
                        {
                            e.hash = hash;
                        }
                    });
                }
                return false;
            }
            DedupRead::Uploaded(bytes) => bytes,
        };
        #[cfg(feature = "diagnostics")]
        add(if by_drain { DRAIN_READ_US } else { LATE_US }, began.elapsed().as_micros() as u64);
        add(if by_drain { BYTES_AT_DRAIN } else { BYTES_AT_EVENT }, upload_bytes);
        if by_drain {
            add(DEFERRED, 1);
        }
        let before = late.hosted.read_for_copy(late.address, &late.shape, _missing);
        if filled_on() {
            filled_read(late, before);
        }
        if hash.is_some() || _missing > 0 {
            with_registry(|r| {
                if let Some(e) = r.entries.get_mut(&late.address)
                    && Arc::ptr_eq(&e.hosted, &late.hosted)
                {
                    if hash.is_some() {
                        e.hash = hash;
                    }
                    #[cfg(feature = "diagnostics")]
                    {
                        let serial = e.serial;
                        not_there(
                            r,
                            (late.address, serial),
                            &late.shape,
                            _missing,
                            by_drain,
                            crate::frame::current(),
                        );
                    }
                }
            });
        }
        return false;
    }
    let Some(f) = footprints else {
        reading.settle(if by_drain { Bytes::Read(None, 0) } else { Bytes::Waiting });
        return false;
    };
    let memory = upload_then(
        f.total,
        Refused::Later,
        |q| by_drain || q.bytes == 0 || q.bytes + f.total <= bound,
        |q, cut| {
            reading.reserve(q, f.total);
            cut
        },
    );
    let Some((buffer, offset, at)) = memory else {
        return settle_refused(&mut reading);
    };
    let mut hash = None;
    let (detiled, _missing) = with_runs(late.address, late.shape.size, &late.shape.runs, reader, |tiled| {
        if check_on() {
            hash = Some(hash_runs(tiled, &late.shape.runs));
        }
        crate::texture::detile_into(&late.shape.layout, tiled, at, &f.parts)
    });
    let counted = reading.reserved;
    if !reading.settle(Bytes::Read(detiled.then_some((buffer, offset, f.parts.len())), counted)) {
        // Released while it was read: the bytes may be anything; queue accounting was undone above.
        add(READ_RELEASED, 1);
        return false;
    }
    #[cfg(feature = "diagnostics")]
    add(if by_drain { DRAIN_READ_US } else { LATE_US }, began.elapsed().as_micros() as u64);
    if !detiled {
        add(NOT_DETILED, 1);
        return false;
    }
    add(if by_drain { BYTES_AT_DRAIN } else { BYTES_AT_EVENT }, f.total);
    if by_drain {
        add(DEFERRED, 1);
    }
    let before = late.hosted.read_for_copy(late.address, &late.shape, _missing);
    if filled_on() {
        filled_read(late, before);
    }
    // (Bytes not there are counted in diagnostics builds only.)
    if hash.is_some() || _missing > 0 {
        with_registry(|r| {
            if let Some(e) = r.entries.get_mut(&late.address)
                && Arc::ptr_eq(&e.hosted, &late.hosted)
            {
                if hash.is_some() {
                    e.hash = hash;
                }
                #[cfg(feature = "diagnostics")]
                {
                    let serial = e.serial;
                    not_there(r, (late.address, serial), &late.shape, _missing, by_drain, crate::frame::current());
                }
            }
        });
    }
    false
}

/// Maximum workers in the [`late_pool`] texture detiling pool when
/// `XIAOHU_TEX_WORKER_POOLS` is enabled (capped at 3 to keep per-worker TLS
/// read buffers bounded to `<= 3 * 16 MiB = 48 MiB`).
const LATE_MAX_WORKERS: usize = 3;
/// Uploads each of the pool's workers awake is left with before another is
/// woken: none, an upload is long enough to be worth a worker of its own.
const LATE_BACKLOG: usize = 0;
/// Bound speculative work independently of the upload byte budget when
/// `XIAOHU_TEX_DETILE_QUEUE_CAP=1` is opted in. The ordered pending queue owns
/// the jobs and the drain handles overflow.
const LATE_QUEUE_CAP: usize = 1024;

/// `XIAOHU_TEX_DETILE_QUEUE_CAP=1` (or `VICTORY_TEX_DETILE_QUEUE_CAP=1`,
/// default OFF): caps the background texture detile worker pool queue at
/// [`LATE_QUEUE_CAP`] (1024) so excess speculative jobs overflow to the
/// submit-time drain and count under `POOL_SKIPPED`. When off (default),
/// the worker pool stays unbounded.
fn detile_queue_cap_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let is_one = |name: &str| {
            std::env::var(name)
                .ok()
                .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
        };
        is_one("XIAOHU_TEX_DETILE_QUEUE_CAP") || is_one("VICTORY_TEX_DETILE_QUEUE_CAP")
    })
}

/// Ensures the `xiaohu-textures` MPMC detiling pool is initialized outside
/// `REGISTRY` when `XIAOHU_TEX_WORKER_POOLS=1`. Every worker runs at
/// `THREAD_PRIORITY_BELOW_NORMAL` so detiling never starves frame threads on
/// small processors.
fn late_pool() -> Option<&'static Arc<crate::work_queue::WorkQueue<std::sync::Weak<Late>>>> {
    static POOL: OnceLock<Option<Arc<crate::work_queue::WorkQueue<std::sync::Weak<Late>>>>> = OnceLock::new();
    POOL.get_or_init(|| {
        let workers = crate::work_queue::pool_workers(
            crate::work_queue::available_parallelism(),
            LATE_MAX_WORKERS,
        );
        let cap = detile_queue_cap_enabled().then_some(LATE_QUEUE_CAP);
        crate::work_queue::spawn_pool(
            "xiaohu-textures",
            workers,
            cap,
            LATE_BACKLOG,
            |name| {
                xiaohu_tracy::thread_name(name);
                crate::host::texture_thread();
                crate::work_queue::set_below_normal_priority();
                worker_can_be_lent();
                crate::ceiling::joins(crate::ceiling::Work::Lands);
            },
            |late: std::sync::Weak<Late>| {
                if let Some(late) = late.upgrade() {
                    read_late(&late, false);
                }
            },
        )
    })
    .as_ref()
}

/// Hands `late` to `pool` (the `XIAOHU_TEX_WORKER_POOLS=1` `WorkQueue` pool,
/// initialized ahead of `REGISTRY`). Without workers, the drain reads it.
fn send_late_to_pool(
    late: Arc<Late>,
    frame: u64,
    pool: Option<&crate::work_queue::WorkQueue<std::sync::Weak<Late>>>,
) {
    late.hosted.queued.fetch_add(1, Relaxed);
    with_queue(|q| q.uploads.push(Pending { late: late.clone(), frame }));
    let _zone = xiaohu_tracy::zone!("texture events: the placement handed to the reader");
    if pool.is_some_and(|pool| !pool.push(Arc::downgrade(&late))) {
        add(POOL_SKIPPED, 1);
    }
}

/// Hands `late` to the legacy `2..=3` `xiaohu-textures-*` worker pool (when
/// `XIAOHU_TEX_WORKER_POOLS=0`, default). Uses `Weak<Late>` so cancelled jobs
/// do not stay pinned in the worker queue; unbounded unless
/// `XIAOHU_TEX_DETILE_QUEUE_CAP=1` is opted in. Without workers, the drain
/// reads it.
fn send_late_legacy(late: Arc<Late>, frame: u64) {
    late.hosted.queued.fetch_add(1, Relaxed);
    with_queue(|q| q.uploads.push(Pending { late: late.clone(), frame }));
    let _zone = xiaohu_tracy::zone!("texture events: the placement handed to the reader");
    struct LatePool {
        queue: Mutex<std::collections::VecDeque<std::sync::Weak<Late>>>,
        ready: std::sync::Condvar,
    }
    static POOL: OnceLock<Option<Arc<LatePool>>> = OnceLock::new();
    let pool = POOL.get_or_init(|| {
        let workers = (xiaohu_core::sim_pc::logical_processors(8) / 4).clamp(2, 3);
        let pool = Arc::new(LatePool {
            queue: Mutex::new(std::collections::VecDeque::new()),
            ready: std::sync::Condvar::new(),
        });
        let mut started = 0usize;
        for i in 0..workers {
            let pool = pool.clone();
            let name = format!("xiaohu-textures-{i}");
            let work = move || {
                xiaohu_tracy::thread_name(&format!("xiaohu-textures-{i}"));
                crate::host::texture_thread();
                loop {
                    let late = {
                        let mut q = pool.queue.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if let Some(late) = q.pop_front() {
                                break late;
                            }
                            q = pool.ready.wait(q).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    if let Some(late) = late.upgrade() {
                        read_late(&late, false);
                    }
                }
            };
            if std::thread::Builder::new().name(name).spawn(work).is_ok() {
                started += 1;
            }
        }
        if started == 0 {
            tracing::warn!("texture events: no texture threads, the drains read the textures' bytes");
            None
        } else {
            tracing::debug!(workers = started, "texture events: background detile workers started");
            Some(pool)
        }
    });
    if let Some(pool) = pool {
        let pushed = {
            let mut q = pool.queue.lock().unwrap_or_else(|e| e.into_inner());
            if detile_queue_cap_enabled() && q.len() >= LATE_QUEUE_CAP {
                false
            } else {
                q.push_back(Arc::downgrade(&late));
                true
            }
        };
        if pushed {
            pool.ready.notify_one();
        } else {
            add(POOL_SKIPPED, 1);
        }
    }
}

/// Work item for a per-address deferred reader shard
/// (`XIAOHU_TEXEVENTS_DEFER_BLOCKED=1`).
enum DeferWork {
    Read(u64, std::sync::Weak<Late>),
    Resume(u64),
    #[cfg(test)]
    Stop,
}

/// Per-address reader shard for `XIAOHU_TEXEVENTS_DEFER_BLOCKED=1`.
///
/// The shard lock is strictly a leaf lock: producers enqueue under `REGISTRY`
/// and external settlers enqueue `Resume(address)` after releasing `Late.state`.
/// The worker never holds `waiting` while reading or inspecting `Late`.
#[derive(Default)]
struct DeferShard {
    waiting: Mutex<VecDeque<DeferWork>>,
    ready: std::sync::Condvar,
}

mod defer_counters {
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize};

    pub(super) static SHARDS: AtomicUsize = AtomicUsize::new(0);
    pub(super) static READS: AtomicU64 = AtomicU64::new(0);
    pub(super) static BLOCKED_HEADS: AtomicU64 = AtomicU64::new(0);
    pub(super) static FOLLOWERS_QUEUED: AtomicU64 = AtomicU64::new(0);
    pub(super) static RESUMED: AtomicU64 = AtomicU64::new(0);
    pub(super) static OTHER_SERVED_WHILE_BLOCKED: AtomicU64 = AtomicU64::new(0);
    pub(super) static INFO_LOGGED: AtomicBool = AtomicBool::new(false);
}

impl DeferShard {
    fn push(&self, address: u64, late: std::sync::Weak<Late>) -> bool {
        let mut waiting = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
        if detile_queue_cap_enabled() && waiting.len() >= LATE_QUEUE_CAP {
            return false;
        }
        waiting.push_back(DeferWork::Read(address, late));
        drop(waiting);
        self.ready.notify_one();
        true
    }

    fn resume(&self, address: u64) {
        let mut waiting = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
        waiting.push_front(DeferWork::Resume(address));
        drop(waiting);
        self.ready.notify_one();
    }

    fn next(&self) -> DeferWork {
        let mut waiting = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(work) = waiting.pop_front() {
                return work;
            }
            waiting = self.ready.wait(waiting).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Processes incoming reads and external `Resume(address)` wakeups while
    /// keeping per-address FIFO order. If an event cannot settle immediately on
    /// the worker (for example, the drain owns `Reading`, the upload byte bound
    /// is full, or the host allocator is not yet ready), ONLY its address is
    /// parked in `blocked` while unrelated addresses on the shard keep running.
    fn run_with(self: &Arc<Self>, mut attempt: impl FnMut(&Late)) {
        let mut blocked: HashMap<u64, VecDeque<std::sync::Weak<Late>>> = HashMap::new();
        let mut try_read = |late: std::sync::Weak<Late>, had_blocked: bool| -> bool {
            let Some(late) = late.upgrade() else {
                return true;
            };
            defer_counters::READS.fetch_add(1, Relaxed);
            if had_blocked {
                defer_counters::OTHER_SERVED_WHILE_BLOCKED.fetch_add(1, Relaxed);
            }
            attempt(&late);
            if late.try_defer_if_pending(self) {
                defer_counters::BLOCKED_HEADS.fetch_add(1, Relaxed);
                false
            } else {
                true
            }
        };
        'work: loop {
            match self.next() {
                DeferWork::Read(address, late) => {
                    if let Some(followers) = blocked.get_mut(&address) {
                        followers.push_back(late);
                        defer_counters::FOLLOWERS_QUEUED.fetch_add(1, Relaxed);
                    } else if !try_read(late, !blocked.is_empty()) {
                        blocked.insert(address, VecDeque::new());
                    }
                }
                DeferWork::Resume(address) => {
                    defer_counters::RESUMED.fetch_add(1, Relaxed);
                    let Some(followers) = blocked.get_mut(&address) else {
                        continue;
                    };
                    while let Some(next_late) = followers.pop_front() {
                        if !try_read(next_late, false) {
                            continue 'work;
                        }
                    }
                    blocked.remove(&address);
                }
                #[cfg(test)]
                DeferWork::Stop => return,
            }
        }
    }
}

#[inline]
fn defer_shard_index(address: u64, count: usize) -> usize {
    let mixed = (address >> 12).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    ((mixed ^ (mixed >> 32)) as usize) % count
}

/// Initializes the per-address deferred reader shards outside `REGISTRY` when
/// `XIAOHU_TEXEVENTS_DEFER_BLOCKED=1`.
fn defer_shards() -> &'static [Arc<DeferShard>] {
    static SHARDS: OnceLock<Vec<Arc<DeferShard>>> = OnceLock::new();
    SHARDS.get_or_init(|| {
        let count = (xiaohu_core::sim_pc::logical_processors(8) / 4).clamp(2, 3);
        let mut shards = Vec::with_capacity(count);
        for i in 0..count {
            let shard = Arc::new(DeferShard::default());
            let worker_shard = shard.clone();
            let name = format!("xiaohu-textures-defer-{i}");
            let thread_name = name.clone();
            let spawned = std::thread::Builder::new().name(name).spawn(move || {
                xiaohu_tracy::thread_name(&thread_name);
                crate::host::texture_thread();
                crate::work_queue::set_below_normal_priority();
                worker_can_be_lent();
                crate::ceiling::joins(crate::ceiling::Work::Lands);
                worker_shard.run_with(|late| {
                    let _ = read_late(late, false);
                });
            });
            if spawned.is_ok() {
                shards.push(shard);
            }
        }
        defer_counters::SHARDS.store(shards.len(), Relaxed);
        if shards.is_empty() {
            tracing::warn!("texture events: no deferred texture shards started; drains read texture bytes");
        } else {
            tracing::debug!(
                shards = shards.len(),
                "texture events: per-address deferred reader shards started (XIAOHU_TEXEVENTS_DEFER_BLOCKED=1)"
            );
        }
        shards
    })
}

fn send_late_deferred(late: Arc<Late>, frame: u64, shards: &[Arc<DeferShard>]) {
    late.hosted.queued.fetch_add(1, Relaxed);
    let address = late.address;
    with_queue(|q| q.uploads.push(Pending { late: late.clone(), frame }));
    let _zone = xiaohu_tracy::zone!("texture events: the placement handed to deferred shard");
    if shards.is_empty() {
        return;
    }
    let idx = defer_shard_index(address, shards.len());
    if !shards[idx].push(address, Arc::downgrade(&late)) {
        add(POOL_SKIPPED, 1);
    }
}

/// Emits one INFO summary line per run (and on clean exit) when
/// `XIAOHU_TEXEVENTS_DEFER_BLOCKED=1` has processed uploads, proving the
/// per-address deferral path ran with live counts.
pub(crate) fn defer_blocked_summary_line(exit: bool) {
    if !crate::perf_flags::texevents_defer_blocked() {
        return;
    }
    let reads = defer_counters::READS.load(Relaxed);
    if reads == 0 {
        return;
    }
    let shards = defer_counters::SHARDS.load(Relaxed);
    let blocked_heads = defer_counters::BLOCKED_HEADS.load(Relaxed);
    let followers_queued = defer_counters::FOLLOWERS_QUEUED.load(Relaxed);
    let resumed = defer_counters::RESUMED.load(Relaxed);
    let other_served = defer_counters::OTHER_SERVED_WHILE_BLOCKED.load(Relaxed);
    if exit || !defer_counters::INFO_LOGGED.swap(true, Relaxed) {
        tracing::info!(
            phase = if exit { "exit" } else { "active" },
            shards,
            reads,
            blocked_heads,
            followers_queued,
            resumed,
            other_addr_served_while_blocked = other_served,
            "texevents (XIAOHU_TEXEVENTS_DEFER_BLOCKED): per-address deferral active"
        );
    } else {
        tracing::debug!(
            shards,
            reads,
            blocked_heads,
            followers_queued,
            resumed,
            other_addr_served_while_blocked = other_served,
            "texevents (XIAOHU_TEXEVENTS_DEFER_BLOCKED): per-address deferral stats"
        );
    }
}

enum LateTarget<'a> {
    Deferred(&'a [Arc<DeferShard>]),
    Pool(Option<&'a crate::work_queue::WorkQueue<std::sync::Weak<Late>>>),
    Legacy,
}

fn prepare_late_target() -> LateTarget<'static> {
    if crate::perf_flags::texevents_defer_blocked() {
        LateTarget::Deferred(defer_shards())
    } else if crate::perf_flags::tex_worker_pools() {
        LateTarget::Pool(late_pool().map(Arc::as_ref))
    } else {
        LateTarget::Legacy
    }
}

fn dispatch_late(late: Arc<Late>, frame: u64, target: &LateTarget<'_>) {
    match *target {
        LateTarget::Deferred(shards) => send_late_deferred(late, frame, shards),
        LateTarget::Pool(pool) => send_late_to_pool(late, frame, pool),
        LateTarget::Legacy => send_late_legacy(late, frame),
    }
}

struct Arena {
    buffer: ID3D12Resource,
    data: *mut u8,
    used: u64,
    /// Its bytes: [`ARENA`], or [`CARD_ARENA`] on the card.
    len: u64,
}

#[derive(Default)]
struct Queue {
    uploads: Vec<Pending>,
    /// Title slots the events wrote, to make at the drain.
    mirrors: Vec<u64>,
    /// Title slots showing a texture whose levels with bytes changed, made
    /// again at the drain after its copy (`XIAOHU_FILLED_LEVELS`).
    remakes: Vec<u64>,
    /// Title slots to make null at the drain if their host slot still shows
    /// that texture (its memory was released).
    unbind: Vec<(u64, Arc<Hosted>)>,
    /// Upload bytes waiting.
    bytes: u64,
    /// Monotonic drain epoch for `bytes` accounting.
    epoch: u64,
    arena: Option<Arena>,
    /// Uploads into title texture objects' host copies (the video planes),
    /// in event order, their bytes taken at the event ([`take_objects`]);
    /// told of by [`HAS_OBJECTS`].
    objects: Flagged<ObjectUpload>,
}

/// What a drain finds in the queue ([`Queue::take_read`]).
enum Taken {
    /// Uploads whose bytes are still to be read: the queue is as it was.
    Unread,
    /// Nothing for this drain.
    Nothing,
    /// What the drain sends.
    Drain(Ready),
}

/// The queue's uploads that have their bytes, and its slots.
struct Ready {
    pending: Vec<Pending>,
    mirrors: Vec<u64>,
    remakes: Vec<u64>,
    unbind: Vec<(u64, Arc<Hosted>)>,
    /// The addresses of the uploads left in the queue for a later drain.
    later: Vec<u64>,
}
// SAFETY: D3D12 objects are free-threaded; the arena's mapping is written
// only by the thread that cut the piece.
unsafe impl Send for Queue {}

/// Upload memory a cut lacks ([`Queue::cut`]): a buffer of its own of
/// that many bytes, or a new arena.
#[derive(Clone, Copy)]
enum Want {
    Own(u64),
    Arena,
}

/// Upload memory made for a [`Want`], with no lock held ([`make_upload`]).
enum Made {
    Own(ID3D12Resource, *mut u8),
    Arena(Arena),
}

/// A cut of upload memory: the buffer, the offset in it, where the CPU
/// writes the bytes.
type Cut = (ID3D12Resource, u64, *mut u8);

/// The upload memory `want` asks for. Called with no lock held: a creation
/// is a driver call.
fn make_upload(want: Want) -> Option<Made> {
    let host = crate::host::host()?;
    Some(match want {
        Want::Own(len) => {
            let (buffer, data) = host.upload_buffer(crate::hostmem::Pool::Upload, len)?;
            Made::Own(buffer, data)
        }
        Want::Arena => {
            if arena_on_card()
                && let Some(arena) = card_arena(host)
            {
                return Some(Made::Arena(arena));
            }
            let (buffer, data) = host.upload_buffer(crate::hostmem::Pool::Upload, ARENA)?;
            crate::host::name(&buffer, || "texture events' upload memory".into());
            Made::Arena(Arena { buffer, data, used: 0, len: ARENA })
        }
    })
}

/// What a caller of [`upload_then`] does where the system refuses upload
/// memory. Nobody who holds the submission lock, or whom a submission waits
/// for, stands still for it: the memory that comes back is that of flights,
/// and the title's frame would stand with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Refused {
    /// Goes on without: the bytes are title memory's, and are read and sent
    /// with a later submission ([`Late::owed`], [`OwedObject`]). While the
    /// last refusal is fresh ([`Asking`]) the system is not even asked.
    Later,
    /// Goes on without, and the bytes are lost: sent later, they could go
    /// over what the card wrote meanwhile.
    Lost,
    /// Asks again for 315 ms at most ([`ask_again`]): its bytes are gone after
    /// the call. `title`: on a thread of the title's, else a storage reader's.
    Waits { title: bool },
}

/// When the system is asked again for upload memory after a refusal, by those
/// who can wait ([`Refused::Later`]): a refused heap costs a driver call each
/// time, and there may be hundreds of textures at a submission. (Another of these
/// spaces the waits for the bytes other modules owe, `crate::host::waits_for_owed`.)
pub(crate) struct Asking {
    /// By [`crate::host::now_ms`].
    until: AtomicU64,
    pause: AtomicU64,
}

/// The first pause and the longest, in ms; it doubles from refusal to refusal.
const PAUSE_MS: (u64, u64) = (20, 640);
static ASKING: Asking = Asking::new();

impl Asking {
    pub(crate) const fn new() -> Self {
        Self { until: AtomicU64::new(0), pause: AtomicU64::new(0) }
    }

    pub(crate) fn due(&self, now: u64) -> bool {
        now >= self.until.load(Relaxed)
    }

    pub(crate) fn refused(&self, now: u64) {
        let pause = (self.pause.load(Relaxed) * 2).clamp(PAUSE_MS.0, PAUSE_MS.1);
        self.pause.store(pause, Relaxed);
        self.until.store(now + pause, Relaxed);
    }

    /// There is memory again, whoever asked.
    pub(crate) fn given(&self) {
        if self.pause.load(Relaxed) != 0 {
            self.pause.store(0, Relaxed);
            self.until.store(0, Relaxed);
        }
    }
}

/// The upload memory `want` asks for, or none where the system refuses it, as
/// `refused` says. With no lock of the queue held.
fn make_for(want: Want, refused: Refused) -> Option<Made> {
    // (No host: nothing to ask.)
    crate::host::host()?;
    let made = match refused {
        Refused::Later if !ASKING.due(crate::host::now_ms()) => return None,
        Refused::Later if test_refuses() => None,
        Refused::Later | Refused::Lost => make_upload(want),
        Refused::Waits { title } => make_upload_or_wait(want, title),
    };
    if made.is_some() {
        ASKING.given();
        return made;
    }
    ASKING.refused(crate::host::now_ms());
    if refused == Refused::Later {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                "texture events: the system gave no upload memory for a texture's bytes; they go up with a later \
                 submission (said once)"
            );
        });
    }
    None
}

/// `XIAOHU_TEST_UPLOAD_REFUSE` (test only): whether this ask is refused.
fn test_refuses() -> bool {
    static ASKED: AtomicU64 = AtomicU64::new(0);
    crate::perf_flags::test_upload_refuse().is_some_and(|each| !ASKED.fetch_add(1, Relaxed).is_multiple_of(each))
}

/// The waits, in ms, before upload memory the system refused is asked for
/// again: arenas in flight come back as their submissions finish.
const ASK_AGAIN_MS: [u64; 6] = [5, 10, 20, 40, 80, 160];

/// After a round of those waits that gave nothing, nobody of its kind waits
/// for this many ms.
const GIVEN_UP_MS: u64 = 1000;

/// `make`, and where it gives nothing again after each of [`ASK_AGAIN_MS`]
/// (`wait`), unless an earlier round's rest is not over yet (`rest`: until
/// when, by `now`). On the title's threads (`title`) a round that did get
/// memory rests too, three times as long as it stood: texture after texture
/// refused for a moment each would else add up to seconds.
fn ask_again<T>(
    rest: &AtomicU64,
    title: bool,
    now: impl Fn() -> u64,
    stop: impl Fn() -> bool,
    mut make: impl FnMut() -> Option<T>,
    mut wait: impl FnMut(u64),
) -> Option<T> {
    let made = make();
    if made.is_some() {
        return made;
    }
    let mut stood = 0;
    for ms in ASK_AGAIN_MS {
        if now() < rest.load(Relaxed) || stop() {
            return None;
        }
        wait(ms);
        stood += ms;
        let made = make();
        if made.is_some() {
            if title {
                rest.store(now() + 3 * stood, Relaxed);
            }
            return made;
        }
    }
    rest.store(now() + GIVEN_UP_MS, Relaxed);
    None
}

/// [`make_upload`], asked for again where the system refuses it
/// ([`ask_again`]): for loaded levels ([`upload_memory`]).
fn make_upload_or_wait(want: Want, title: bool) -> Option<Made> {
    /// The storage readers', the title's threads'.
    static REST: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    let made = ask_again(
        &REST[usize::from(title)],
        title,
        crate::host::now_ms,
        || false,
        || make_upload(want),
        |ms| {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::warn!("texture events: no upload memory for loaded levels; asked for again (said once)");
            });
            std::thread::sleep(std::time::Duration::from_millis(ms));
        },
    );
    if made.is_none() {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                "texture events: the system gave no upload memory for loaded levels; the texture stays without them \
                 until the title loads them again (said once)"
            );
        });
    }
    made
}

#[cfg(test)]
#[test]
fn refused_upload_memory_for_loaded_levels_is_asked_for_again_and_not_for_ever() {
    let clock = std::cell::Cell::new(100u64);
    let rest = AtomicU64::new(0);
    let run = |title: bool, refusals: usize| {
        let (tries, stood) = (std::cell::Cell::new(0usize), std::cell::Cell::new(0u64));
        let made = ask_again(
            &rest,
            title,
            || clock.get(),
            || false,
            || {
                tries.set(tries.get() + 1);
                (tries.get() > refusals).then_some(7)
            },
            |ms| {
                clock.set(clock.get() + ms);
                stood.set(stood.get() + ms);
            },
        );
        (made, tries.get(), stood.get())
    };
    assert_eq!(run(false, 0), (Some(7), 1, 0), "nothing refused: no wait");
    assert_eq!(run(false, 2), (Some(7), 3, 15), "there after two waits");
    assert_eq!(run(false, usize::MAX), (None, 7, 315), "given up in the end");
    assert_eq!(run(false, usize::MAX), (None, 1, 0), "the next one does not stand still");
    assert_eq!(run(false, 0), (Some(7), 1, 0), "but takes what there is");
    clock.set(clock.get() + GIVEN_UP_MS);
    assert_eq!(run(false, 1), (Some(7), 2, 5), "and later it is waited for again");

    // A hundred textures in one frame of the title's, each refused at first.
    let stood: u64 = (0..100).map(|_| run(true, 1).2).sum();
    assert_eq!(stood, 5, "the frame stands once, not for each");
}

#[cfg(test)]
#[test]
fn the_system_is_asked_less_and_less_often_until_it_gives() {
    let asking = Asking::new();
    assert!(asking.due(0));
    let mut now = 1000;
    for pause in [20, 40, 80, 160, 320, 640, 640] {
        asking.refused(now);
        assert!(!asking.due(now + pause - 1) && asking.due(now + pause), "{pause}");
        now += pause;
    }
    asking.given();
    assert!(asking.due(now));
    asking.refused(now);
    assert!(asking.due(now + PAUSE_MS.0), "from the start again");
}

impl Queue {
    /// The uploads the drain `number` has still to read.
    fn unread(&self, number: u64) -> Vec<Arc<Late>> {
        self.uploads.iter().filter(|p| p.late.unread(number)).map(|p| p.late.clone()).collect()
    }

    fn taken(&mut self) {
        self.bytes = 0;
        self.epoch = self.epoch.wrapping_add(1);
    }

    fn unreserve(&mut self, epoch: u64, bytes: u64) {
        if self.epoch == epoch {
            self.bytes = self.bytes.saturating_sub(bytes);
        }
    }

    /// Takes what waits for the drain `number`, once every upload has its bytes
    /// but those that drain left for a later one ([`Late::left_by`]), which
    /// stay queued.
    fn take_read(&mut self, number: u64) -> Taken {
        let mut left = false;
        for p in &self.uploads {
            if p.late.unread(number) {
                return Taken::Unread;
            }
            left |= p.late.left_in(number);
        }
        let later: Vec<Pending> = if left {
            self.uploads
                .extract_if(.., |p| matches!(*p.late.state(), Bytes::Waiting | Bytes::Reading))
                .collect()
        } else {
            Vec::new()
        };
        let pending = std::mem::replace(&mut self.uploads, later);
        if pending.is_empty()
            && self.mirrors.is_empty()
            && self.unbind.is_empty()
            && self.remakes.is_empty()
        {
            return Taken::Nothing;
        }
        self.taken();
        // (The slots of one owed do not wait: its texture can be shown.)
        let later = self.uploads.iter().filter(|p| !p.late.owed).map(|p| p.late.address).collect();
        // In the queue before the lock goes, where a release of their memory
        // finds them.
        for p in &pending {
            if let Some(late) = p.late.owing() {
                self.uploads.push(Pending { late, frame: p.frame });
            }
        }
        Taken::Drain(Ready {
            pending,
            mirrors: std::mem::take(&mut self.mirrors),
            remakes: std::mem::take(&mut self.remakes),
            unbind: std::mem::take(&mut self.unbind),
            later,
        })
    }

    /// `len` bytes of upload memory on [`PLACEMENT`], cut from the arena, or
    /// what must be made first. `made`, memory made for an earlier `Want` of
    /// the same `len`: a buffer of its own is taken; an arena replaces the
    /// current one only if that still lacks room. What is not used any more
    /// (the made arena, or the one it replaced) is handed back, to be let go
    /// after the lock.
    fn cut(&mut self, len: u64, made: Option<Made>) -> Result<(Cut, Option<Made>), Want> {
        if len > OWN_UPLOAD {
            return match made {
                Some(Made::Own(buffer, data)) => Ok(((buffer, 0, data), None)),
                _ => Err(Want::Own(len)),
            };
        }
        let len = len.next_multiple_of(PLACEMENT);
        let spare = if self.arena.as_ref().is_none_or(|a| a.used + len > a.len) {
            match made {
                Some(Made::Arena(a)) => self.arena.replace(a).map(Made::Arena),
                _ => return Err(Want::Arena),
            }
        } else {
            made
        };
        let a = self.arena.as_mut().ok_or(Want::Arena)?;
        let at = a.used;
        a.used += len;
        // SAFETY: inside the arena's mapping (its `len` bytes).
        Ok(((a.buffer.clone(), at, unsafe { a.data.add(at as usize) }), spare))
    }
}

/// `len` bytes of upload memory cut under `QUEUE`, and `then` run on the
/// queue with the cut in the same lock section. `may` decides under the
/// lock whether to cut at all (`None` if not).
///
/// `QUEUE` protects the queue only: memory to be made (a new arena, or a
/// buffer of its own over [`OWN_UPLOAD`]) is made with the lock let go
/// ([`make_upload`]), so that the drains are not held up by a creation;
/// then the lock is taken again, `may` decided again, and the cut made
/// with the new memory, which replaces the arena only if it still lacks
/// room (another cut may have made one meanwhile; the spare is let go after
/// the lock). `refused`: what is done where the system gives none.
const ARENA_GATE: &str = "texevents upload arenas";

fn upload_then<R>(
    len: u64,
    refused: Refused,
    may: impl Fn(&Queue) -> bool,
    then: impl FnOnce(&mut Queue, Cut) -> R,
) -> Option<R> {
    let want = {
        let mut g = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        let q = g.get_or_insert_with(Queue::default);
        if !may(q) {
            return None;
        }
        match q.cut(len, None) {
            Ok((cut, _)) => return Some(then(q, cut)),
            Err(want) => want,
        }
    };
    // (One that stands still for memory has nobody else wait for it.)
    let (want, ticket) = if matches!(want, Want::Arena)
        && !matches!(refused, Refused::Waits { .. })
        && crate::perf_flags::upload_singleflight()
    {
        // Consult the gate at most once: Turn::Again still rechecks once, then
        // falls back inline without re-entering the gate if the maker failed.
        let ticket = match crate::staging::turn_upload_singleflight(ARENA_GATE) {
            crate::staging::UploadTurn::Again => None,
            crate::staging::UploadTurn::Make(ticket) => ticket,
        };
        let mut g = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        let q = g.get_or_insert_with(Queue::default);
        if !may(q) {
            drop(g);
            drop(ticket);
            return None;
        }
        match q.cut(len, None) {
            Ok((cut, _)) => {
                let r = then(q, cut);
                drop(g);
                drop(ticket);
                return Some(r);
            }
            Err(want) => (want, ticket),
        }
    } else {
        (want, None)
    };
    let made = make_for(want, refused)?;
    let mut g = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let q = g.get_or_insert_with(Queue::default);
    if !may(q) {
        drop(g);
        drop(ticket);
        drop(made);
        return None;
    }
    let res = q.cut(len, Some(made));
    let (cut, spare) = match res {
        Ok(res) => res,
        Err(_) => {
            drop(g);
            drop(ticket);
            return None;
        }
    };
    let r = then(q, cut);
    drop(g);
    drop(ticket);
    drop(spare);
    Some(r)
}

static QUEUE: Mutex<Option<Queue>> = Mutex::new(None);
/// Whether [`Queue`]'s `objects` holds any, for [`take_objects`] to leave
/// `QUEUE` alone when it holds none.
static HAS_OBJECTS: AtomicBool = AtomicBool::new(false);

/// A flag beside a lock that says whether the list under it holds anything.
trait WaitingFlag {
    fn say(&self, waiting: bool);
    fn waiting(&self) -> bool;
}

impl WaitingFlag for AtomicBool {
    fn say(&self, waiting: bool) {
        // Release: pairs with the Acquire load in `waiting`, so a thread that
        // reads the flag set then finds the item under the lock.
        self.store(waiting, Release);
    }

    fn waiting(&self) -> bool {
        // Acquire: pairs with the Release store in `say`.
        self.load(Acquire)
    }
}

/// A list under a lock whose every change also says in a [`WaitingFlag`]
/// whether it holds anything. The flag is written under the lock too, so its
/// last value is the list's: a look at the flag after a push finds it set,
/// unless a take in between had the item.
struct Flagged<T> {
    items: Vec<T>,
}

impl<T> Default for Flagged<T> {
    fn default() -> Self {
        Self { items: Vec::new() }
    }
}

impl<T> Flagged<T> {
    fn push(&mut self, item: T, flag: &impl WaitingFlag) {
        self.items.push(item);
        flag.say(true);
    }

    fn take(&mut self, flag: &impl WaitingFlag) -> Vec<T> {
        flag.say(false);
        std::mem::take(&mut self.items)
    }
}

fn with_queue<R>(f: impl FnOnce(&mut Queue) -> R) -> R {
    let mut g = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(Queue::default))
}

/// One event at a time: its registry decision, host texture and upload.
static EVENT: Mutex<()> = Mutex::new(());

thread_local! {
    static READ: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Who reads title memory through [`with_runs`] (counted apart where pages
/// are not there): an entry's read by the texture thread, by a drain (one
/// it reached first, over the upload bound, or again after a write of
/// ours), a texture object's host copy at its event or making, the check's
/// hash.
#[derive(Clone, Copy)]
enum Reader {
    Thread,
    Drain,
    Object,
    #[cfg(feature = "diagnostics")]
    Check,
}

/// `XIAOHU_VIDEO_READ_IN_PLACE=1` (or `VICTORY_VIDEO_READ_IN_PLACE=1`, default OFF):
/// read decoded video planes in place via `safecopy::copy_known` while holding
/// `watch::title_memory_reading_now`, falling back to `host::read_title` if
/// remapping or a page faults.
fn video_read_in_place() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let is_one = |k: &str| std::env::var_os(k).is_some_and(|v| v == "1");
        is_one("XIAOHU_VIDEO_READ_IN_PLACE") || is_one("VICTORY_VIDEO_READ_IN_PLACE")
    })
}

/// `XIAOHU_TEXEVENTS_FAST` (or `VICTORY_TEXEVENTS_FAST`, default ON): pure
/// waste removal on texture events — fuse `OBJECTS` layout+footprint lookups,
/// skip `runs`/`union` heap allocations for `from == 0` single-job uploads,
/// skip unused `Filled::runs` stores in plain release builds, hoist SIMD/VEH
/// setup across linear rows, and skip buffer-unlock TLS writes.
pub fn texevents_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let val = std::env::var("XIAOHU_TEXEVENTS_FAST")
            .or_else(|_| std::env::var("VICTORY_TEXEVENTS_FAST"))
            .ok();
        !matches!(val.as_deref().map(str::trim), Some("0" | "false" | "off" | "no" | "FALSE" | "OFF" | "NO"))
    })
}

/// `XIAOHU_UNMAP_DIRECT_COPY=1` (or `VICTORY_UNMAP_DIRECT_COPY=1`, default OFF):
/// for single-texture `Swizzle::LINEAR` 2D unmap uploads (`Fill::Unmap`), copy
/// directly from title memory into upload memory via `safecopy::read_rows`
/// instead of double-copying through the thread-local `READ` scratch buffer.
/// Falls back to `with_runs_opt` if not known readable or on any fault.
fn unmap_direct_copy() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let is_one = |k: &str| std::env::var_os(k).is_some_and(|v| v == "1");
        is_one("XIAOHU_UNMAP_DIRECT_COPY") || is_one("VICTORY_UNMAP_DIRECT_COPY")
    })
}

/// `XIAOHU_VIDEO_DIRECT_COPY=1` (or `VICTORY_VIDEO_DIRECT_COPY=1`, default OFF):
/// for single-texture `Swizzle::LINEAR` 2D video planes (`Fill::Video`), copy
/// directly from title memory into upload memory via `safecopy::copy_known`
/// under `watch::title_memory_reading_now` instead of double-copying through
/// the thread-local `READ` scratch buffer. Falls back to `with_runs_opt` on
/// any remapping or page fault.
fn video_direct_copy() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let is_one = |k: &str| std::env::var_os(k).is_some_and(|v| v == "1");
        is_one("XIAOHU_VIDEO_DIRECT_COPY") || is_one("VICTORY_VIDEO_DIRECT_COPY")
    })
}

/// `XIAOHU_TEX_SKIP_SAME=1` (or `VICTORY_TEX_SKIP_SAME=1`, default OFF): texture memory the title states written (an
/// unlock after a write lock, a video player's write-back of its planes) that holds the very bytes that went up last from
/// its address is not sent again. Each such statement went whole into upload memory and from there, on the graphics
/// queue, over the bus: about 16 textures a frame at the parking scene, and in the opening film the whole picture at
/// every frame of the title. The bytes last sent from an address are kept in the PC's memory from its second
/// statement on, at most [`KEPT_MOST`] of them: a texture written once, as streaming does, costs nothing here.
fn skip_same() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_core::switch::on_either("XIAOHU_TEX_SKIP_SAME", "VICTORY_TEX_SKIP_SAME");
        if on {
            tracing::info!("texture events: bytes stated written again unchanged are not sent again (XIAOHU_TEX_SKIP_SAME)");
        }
        on
    })
}

/// The most bytes kept for [`skip_same`]: two sets of a 4K film picture's planes and more.
const KEPT_MOST: usize = 64 << 20;
/// What no event named for this many frames is let go; looked for as often as a tenth of it.
const KEPT_FRAMES: u64 = 600;

/// What went up last from an address.
struct KeptFill {
    bytes: Vec<u8>,
    /// The host copies it went into, in the order found.
    hosts: Vec<std::sync::Weak<crate::resource::HostTexture>>,
    /// The address's count of events with that upload ([`Filled`] `events`): another writer's event moves it.
    events: u64,
    frame: u64,
}

impl KeptFill {
    /// Whether the host copies `hosts` hold `now` already: the same copies, no other event since, the same bytes.
    fn holds(&self, now: &[u8], hosts: &[&Arc<crate::resource::HostTexture>], events: u64) -> bool {
        self.events == events
            && self.hosts.len() == hosts.len()
            && self.hosts.iter().zip(hosts).all(|(kept, host)| std::ptr::eq(kept.as_ptr(), Arc::as_ptr(host)))
            && self.bytes == now
    }
}

#[derive(Default)]
struct KeptFills {
    fills: std::collections::BTreeMap<u64, KeptFill>,
    /// The bytes of `fills`.
    total: usize,
    /// The frame of the last look for old ones.
    swept: u64,
    /// The buffer the next one is read into.
    spare: Vec<u8>,
}

static KEPT_FILLS: Mutex<KeptFills> =
    Mutex::new(KeptFills { fills: std::collections::BTreeMap::new(), total: 0, swept: 0, spare: Vec::new() });
/// Statements looked at with [`skip_same`] on, and their bytes; of them those not sent again, and their bytes.
static SAME_FILLS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

impl KeptFills {
    fn forget(&mut self, address: u64) {
        if let Some(old) = self.fills.remove(&address) {
            self.total -= old.bytes.len();
        }
    }

    /// Keeps `fill` in place of what was kept of `address`; lets go what no event named lately, and all the rest where
    /// they would pass [`KEPT_MOST`].
    fn keep(&mut self, address: u64, fill: KeptFill) {
        let now = fill.frame;
        if let Some(old) = self.fills.remove(&address) {
            self.total -= old.bytes.len();
            self.spare = old.bytes;
        }
        if now.saturating_sub(self.swept) > KEPT_FRAMES / 10 {
            self.swept = now;
            self.fills.retain(|_, f| now.saturating_sub(f.frame) <= KEPT_FRAMES);
            self.total = self.fills.values().map(|f| f.bytes.len()).sum();
        }
        if self.total + fill.bytes.len() > KEPT_MOST {
            (self.fills, self.total, self.spare) = Default::default();
        }
        if fill.bytes.len() <= KEPT_MOST {
            self.total += fill.bytes.len();
            self.fills.insert(address, fill);
        }
    }
}

/// What [`look_again`] found.
enum Again {
    /// The host copies hold these bytes.
    Same,
    /// The bytes, to be sent and then kept, and the address's count of events before that.
    New(Vec<u8>, u64),
    /// The address's first statement, or its memory was not read in place: sent as without the switch.
    Not,
}

/// Whether an event of `fill` from mip `from` (and `host_wrote` from its [`Counts`]) may skip re-uploading unchanged
/// bytes. Textures the card writes (`LOCK_COUNTS`, where `host_wrote` is true) are excluded: a GPU draw, dispatch or
/// copy between two identical CPU lock writes changes the host copy without advancing `Filled::events`.
fn skip_same_eligible(fill: Fill, from: u32, host_wrote: bool) -> bool {
    matches!(fill, Fill::Video { .. } | Fill::Unmap) && from == 0 && !host_wrote
}

/// Reads the `size` bytes at `address` and compares them with what went up last from there.
fn look_again(address: u64, size: usize, hosts: &[&Arc<crate::resource::HostTexture>]) -> Again {
    let (events, stated) = with_objects(|o| {
        o.filled
            .get(&address)
            .map_or((0, false), |p| (p.events, p.told && matches!(p.fill, Fill::Video { .. } | Fill::Unmap)))
    });
    if events == 0 || size > KEPT_MOST {
        return Again::Not;
    }
    let mut now = std::mem::take(&mut KEPT_FILLS.lock().unwrap_or_else(|e| e.into_inner()).spare);
    now.resize(size, 0);
    let read = crate::watch::title_memory_reading_now(address as usize, size)
        .is_some_and(|_held| crate::safecopy::copy_known(address as *const u8, now.as_mut_ptr(), size));
    if !read {
        KEPT_FILLS.lock().unwrap_or_else(|e| e.into_inner()).forget(address);
        return Again::Not;
    }
    // A texture that takes turns with others in the alias pool's memory, or carries render/depth/UAV write flags
    // (0x7), may have lost its uploaded contents since.
    const TARGET_DEPTH_UNORDERED: u32 = 0x7;
    let fed = hosts.iter().all(|h| h.fed() && !h.pooled() && h.flags() & TARGET_DEPTH_UNORDERED == 0);
    SAME_FILLS[0].fetch_add(1, Relaxed);
    SAME_FILLS[1].fetch_add(size as u64, Relaxed);
    let mut kept = KEPT_FILLS.lock().unwrap_or_else(|e| e.into_inner());
    if stated
        && fed
        && let Some(fill) = kept.fills.get_mut(&address)
        && fill.holds(&now, hosts, events)
    {
        fill.frame = crate::frame::current();
        kept.spare = now;
        SAME_FILLS[2].fetch_add(1, Relaxed);
        SAME_FILLS[3].fetch_add(size as u64, Relaxed);
        return Again::Same;
    }
    Again::New(now, events)
}

/// With the frame line, while [`skip_same`] is on.
pub(crate) fn skip_same_line(frames: f64) {
    if !skip_same() {
        return;
    }
    let [looked, bytes, same, saved] = SAME_FILLS.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames.max(1.0));
    if looked > 0.0 {
        tracing::info!(
            "texture memory stated written again per frame (XIAOHU_TEX_SKIP_SAME): {looked:.2} of {:.3} MB, not sent again as \
             unchanged {same:.2} of {:.3} MB",
            bytes / 1e6,
            saved / 1e6
        );
    }
}

/// `XIAOHU_VIDEO_HELD_PICTURE=1` (or `VICTORY_VIDEO_HELD_PICTURE=1`, default OFF): the title states a movie's planes
/// written at every frame of its own, also while the movie waits for its next picture (`tex_bink_decode_frame` passes the
/// decode where Bink says wait, and writes the planes back all the same). With this on such a repeat is left out: the
/// movie's picture number, the set, the textures and their last writer are as at the last upload. No byte is read.
fn held_pictures_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_core::switch::on_either("XIAOHU_VIDEO_HELD_PICTURE", "VICTORY_VIDEO_HELD_PICTURE");
        if on {
            tracing::info!("texture events: a movie's picture still shown is not sent again (XIAOHU_VIDEO_HELD_PICTURE)");
        }
        on
    })
}

/// A picture still shown goes up again after this many statements left out: whatever the rule does not see is on the
/// screen for a moment only, and a movie that stands still costs a sixteenth.
const HELD_STATEMENTS: u32 = 15;

/// A plane of a movie's picture: its address, the host copies there, and the address's count of events ([`Filled`]
/// `events`) with its upload.
struct HeldPlane<T> {
    address: u64,
    hosts: Vec<std::sync::Weak<T>>,
    events: u64,
}

/// The picture of a player that went up last.
struct HeldPicture<T> {
    /// The movie, and the number of its picture.
    movie: (usize, u32),
    set: u32,
    planes: Vec<HeldPlane<T>>,
    /// Statements of it left out since.
    again: u32,
}

impl<T> HeldPicture<T> {
    /// Whether the host copies hold picture `movie` in set `set` already: the same planes in the same copies, and no
    /// other event at their addresses since.
    fn holds(&self, movie: (usize, u32), set: u32, now: &[HeldPlane<T>]) -> bool {
        self.movie == movie
            && self.set == set
            && self.again < HELD_STATEMENTS
            && self.planes.len() == now.len()
            && self.planes.iter().zip(now).all(|(kept, now)| {
                kept.address == now.address
                    && kept.events == now.events
                    && kept.hosts.len() == now.hosts.len()
                    && kept.hosts.iter().zip(&now.hosts).all(|(a, b)| a.ptr_eq(b))
            })
    }
}

/// By player. A leaf lock.
static HELD_PICTURES: Mutex<BTreeMap<usize, HeldPicture<crate::resource::HostTexture>>> = Mutex::new(BTreeMap::new());
/// Statements looked at with [`held_pictures_on`], and of them those left out.
static HELD_COUNTS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The planes at `addresses` as they are now; none where one of them has no texture, a texture with no host copy or one
/// whose contents may have been replaced by something else than an event (as in [`look_again`]).
fn planes_now(addresses: &[u64]) -> Option<Vec<HeldPlane<crate::resource::HostTexture>>> {
    const TARGET_DEPTH_UNORDERED: u32 = 0x7;
    let mut planes = Vec::with_capacity(addresses.len());
    for &address in addresses {
        let found = crate::resource::textures_at(address);
        if found.is_empty() {
            return None;
        }
        let mut hosts = Vec::with_capacity(found.len());
        for t in &found {
            let host = t.host.as_ref()?;
            if !host.fed() || host.pooled() || host.flags() & TARGET_DEPTH_UNORDERED != 0 {
                return None;
            }
            hosts.push(Arc::downgrade(host));
        }
        let events = with_objects(|o| {
            o.filled.get(&address).filter(|p| p.told && matches!(p.fill, Fill::Video { .. })).map(|p| p.events)
        })?;
        planes.push(HeldPlane { address, hosts, events });
    }
    Some(planes)
}

/// Whether this statement of `player` repeats the picture that went up last; else what was kept of it is let go.
fn picture_still_held(player: usize, movie: (usize, u32), set: u32, addresses: &[u64]) -> bool {
    HELD_COUNTS[0].fetch_add(1, Relaxed);
    let now = planes_now(addresses);
    let mut held = HELD_PICTURES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(now) = now
        && let Some(kept) = held.get_mut(&player)
        && kept.holds(movie, set, &now)
    {
        kept.again += 1;
        HELD_COUNTS[1].fetch_add(1, Relaxed);
        return true;
    }
    held.remove(&player);
    false
}

/// The events so far at `addresses`.
fn events_at(addresses: &[u64]) -> Vec<u64> {
    with_objects(|o| addresses.iter().map(|a| o.filled.get(a).map_or(0, |p| p.events)).collect())
}

/// Keeps the picture just sent whole, `before` being [`events_at`] ahead of it: not where another writer's event came
/// beside it.
fn keep_picture(player: usize, movie: (usize, u32), set: u32, addresses: &[u64], before: &[u64]) {
    let Some(planes) = planes_now(addresses) else { return };
    if !planes.iter().zip(before).all(|(p, &before)| p.events == before + 1) {
        return;
    }
    let mut held = HELD_PICTURES.lock().unwrap_or_else(|e| e.into_inner());
    if held.len() >= MAX_VIDEO_SETS {
        held.clear();
    }
    held.insert(player, HeldPicture { movie, set, planes, again: 0 });
}

/// With the frame line, while [`held_pictures_on`].
pub(crate) fn held_pictures_line(frames: f64) {
    if !held_pictures_on() {
        return;
    }
    let [stated, left] = HELD_COUNTS.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames.max(1.0));
    if stated > 0.0 {
        tracing::info!(
            "movie pictures stated written per frame (XIAOHU_VIDEO_HELD_PICTURE): {stated:.2}, not sent again as still \
             shown {left:.2}"
        );
    }
}

/// `XIAOHU_TEX_ARENA_ON_CARD=1` (or `VICTORY_TEX_ARENA_ON_CARD=1`, default OFF): the texture events' upload arenas lie in
/// card memory the CPU maps, in a ring of at most [`CARD_ARENAS_MOST`], where the graphics queue copies out of them
/// without the bus. Only on a card whose budget is 10 GB or more, and only within the budget for what may be placed
/// there; with every arena of the ring in use (a burst of streaming) an arena is made in the PC's memory as before.
/// Live as `tex_arena` in `XIAOHU_AT` ([`ask_arena`]).
pub(crate) fn arena_on_card() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    match ARENA_ASKED.load(Relaxed) {
        ARENA_UNSAID => *ON.get_or_init(|| {
            let on = xiaohu_core::switch::on_either("XIAOHU_TEX_ARENA_ON_CARD", "VICTORY_TEX_ARENA_ON_CARD")
                || crate::roomy_card::on(crate::roomy_card::Item::TexArena);
            if on {
                tracing::info!("texture events: upload arenas in card-mapped memory (XIAOHU_TEX_ARENA_ON_CARD)");
            }
            on
        }),
        asked => asked == 1,
    }
}

const ARENA_UNSAID: u32 = u32::MAX;
/// What [`ask_arena`] said last: 0, 1 or nothing yet.
static ARENA_ASKED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(ARENA_UNSAID);

/// The frame plan's `tex_arena`: from now on arenas on the card (`1`) or in the PC's memory (`0`). The arena in use is
/// let go, so that the next cut is made where it was asked for; what was cut from it holds its memory until its
/// submission has finished, as with one that is used up.
pub(crate) fn ask_arena(value: &str) -> bool {
    let Ok(on @ 0..=1) = value.parse::<u32>() else { return false };
    if ARENA_ASKED.swap(on, Relaxed) != on {
        let old = QUEUE.lock().unwrap_or_else(|e| e.into_inner()).as_mut().and_then(|q| q.arena.take());
        drop(old);
    }
    true
}

/// The size of an arena on the card: the largest cut ([`OWN_UPLOAD`]) twice.
const CARD_ARENA: u64 = 16 << 20;
const CARD_ARENAS_MOST: usize = 4;
const CARD_ARENA_BUDGET: u64 = 10 << 30;

/// The ring's arenas: each buffer and its mapping.
static CARD_ARENAS: Mutex<Vec<(ID3D12Resource, usize)>> = Mutex::new(Vec::new());

/// Whether this is the only count held on `buffer`: every upload cut from it holds one until its submission has
/// finished ([`Upload::buffer`]), by which a used-up arena's memory was let go before.
fn held_by_none_else(buffer: &ID3D12Resource) -> bool {
    crate::host::references(buffer) == 1
}

/// An arena of the ring that nothing uses, or a new one while the ring has room.
fn card_arena(host: &crate::host::Host) -> Option<Arena> {
    let whole = |buffer: &ID3D12Resource, data: usize| Arena { buffer: buffer.clone(), data: data as *mut u8, used: 0, len: CARD_ARENA };
    {
        let ring = CARD_ARENAS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((buffer, data)) = ring.iter().find(|(buffer, _)| held_by_none_else(buffer)) {
            return Some(whole(buffer, *data));
        }
        if ring.len() >= CARD_ARENAS_MOST {
            return None;
        }
    }
    if crate::cardmem::figures().is_none_or(|f| f.budget < CARD_ARENA_BUDGET) {
        return None;
    }
    // Made with no lock held: a driver call.
    let reservation = crate::cardmem::reserve_committed_card(CARD_ARENA)?;
    let (buffer, data) = host.card_mapped_unpooled_with_reservation(crate::hostmem::Pool::Upload, CARD_ARENA, reservation)?;
    crate::host::name(&buffer, || "texture events' upload memory, on the card".into());
    let arena = whole(&buffer, data as usize);
    let mut ring = CARD_ARENAS.lock().unwrap_or_else(|e| e.into_inner());
    if ring.len() < CARD_ARENAS_MOST {
        ring.push((buffer, data as usize));
        tracing::info!(arenas = ring.len(), "texture events: an upload arena of 16 MB made on the card (XIAOHU_TEX_ARENA_ON_CARD)");
    }
    Some(arena)
}

/// Attempts a single-pass in-place copy of a `Swizzle::LINEAR` 2D single-slice
/// layout directly from title memory `address` into upload memory `data`.
/// Returns `true` iff every byte was copied without fault.
fn direct_copy_linear_video(
    address: u64,
    layout: &xiaohu_formats::texture::Layout,
    data: *mut u8,
    parts: &[crate::texture::Part],
) -> bool {
    use xiaohu_formats::texture::{Dimension, Swizzle};
    if layout.desc.swizzle != Swizzle::LINEAR
        || layout.desc.dimension == Dimension::Tex3d
        || layout.slices != 1
        || !layout.addressable()
    {
        return false;
    }
    let Some(_held) = crate::watch::title_memory_reading_now(address as usize, layout.size as usize) else {
        return false;
    };
    let n = layout.desc.element_bytes as usize;
    for p in parts {
        if p.slice != 0 {
            return false;
        }
        let Some(m) = layout.mips.get(p.mip as usize) else {
            return false;
        };
        if m.depth != 1 {
            return false;
        }
        let bytes = m.width as usize * n;
        let src_pitch = m.pitch as usize * n;
        let dst_pitch = p.footprint.Footprint.RowPitch as usize;
        if dst_pitch < bytes || p.rows < m.height {
            return false;
        }
        let src_base = (address + m.offset) as *const u8;
        // SAFETY: `data` holds every part's footprint up to `f.total`.
        let dst_base = unsafe { data.add(p.footprint.Offset as usize) };
        if texevents_fast() {
            if !crate::safecopy::copy_known_rows(src_base, dst_base, bytes, src_pitch, dst_pitch, m.height as usize) {
                return false;
            }
        } else if src_pitch == dst_pitch && src_pitch == bytes {
            let total = m.height as usize * bytes;
            if !crate::safecopy::copy_known(src_base, dst_base, total) {
                return false;
            }
        } else {
            for y in 0..m.height as usize {
                // SAFETY: inside the layout's mip and the footprint's rows.
                let (s, d) = unsafe { (src_base.add(y * src_pitch), dst_base.add(y * dst_pitch)) };
                if !crate::safecopy::copy_known(s, d, bytes) {
                    return false;
                }
            }
        }
    }
    true
}

/// Attempts a single-pass in-place copy of a `Swizzle::LINEAR` 2D single-slice
/// layout directly from title memory `address` into upload memory `data` for
/// `Fill::Unmap`, using `safecopy::read_rows` (full readability check once per
/// mip, zero `READ` scratch double-copy). Returns `true` iff every byte was
/// copied without fault.
fn direct_copy_linear_unmap(
    address: u64,
    layout: &xiaohu_formats::texture::Layout,
    data: *mut u8,
    parts: &[crate::texture::Part],
) -> bool {
    use xiaohu_formats::texture::{Dimension, Swizzle};
    if layout.desc.swizzle != Swizzle::LINEAR
        || layout.desc.dimension == Dimension::Tex3d
        || layout.slices != 1
        || !layout.addressable()
    {
        return false;
    }
    let n = layout.desc.element_bytes as usize;
    for p in parts {
        if p.slice != 0 {
            return false;
        }
        let Some(m) = layout.mips.get(p.mip as usize) else {
            return false;
        };
        if m.depth != 1 {
            return false;
        }
        let bytes = m.width as usize * n;
        let src_pitch = m.pitch as usize * n;
        let dst_pitch = p.footprint.Footprint.RowPitch as usize;
        if dst_pitch < bytes || p.rows < m.height {
            return false;
        }
        let total_src = if m.height == 0 {
            0
        } else {
            (m.height as usize - 1) * src_pitch + bytes
        };
        if m.offset.saturating_add(total_src as u64) > layout.size {
            return false;
        }
        let src_base = (address + m.offset) as *const u8;
        // SAFETY: `data` holds every part's footprint up to `f.total`.
        let dst_base = unsafe { data.add(p.footprint.Offset as usize) };
        if !crate::safecopy::read_rows(src_base, total_src, dst_base, bytes, src_pitch, dst_pitch, m.height as usize) {
            return false;
        }
    }
    true
}

/// Reads `[from, from + piece.len())` in place while holding the mapping lock,
/// falling back to `host::read_title` if the mapping is changing or a page faults.
fn read_video_run(from: usize, piece: &mut [u8]) -> bool {
    #[cfg(feature = "diagnostics")]
    crate::regions::read_any(from, piece.len());
    if let Some(_held) = crate::watch::title_memory_reading_now(from, piece.len())
        && crate::safecopy::copy_known(from as *const u8, piece.as_mut_ptr(), piece.len())
    {
        return true;
    }
    crate::host::read_title(from as *const u8, piece)
}

/// `f` with `size` bytes from `address` of which only the pieces `runs`
/// (offset, length) are read from title memory (pages not there read as
/// zeros; counted by `reader`); the bytes between them are whatever this
/// thread's buffer held, and nothing may look at them. Also returns, in
/// diagnostics builds or with `XIAOHU_FILLED_LEVELS`, the bytes of the runs
/// that were not there (by 64 KiB block, `crate::texture::mapped_bytes`;
/// 0 otherwise).
fn with_runs<R>(address: u64, size: usize, runs: &[(u64, u64)], reader: Reader, f: impl FnOnce(&[u8]) -> R) -> (R, u64) {
    with_runs_opt(address, size, runs, reader, false, f)
}

fn with_runs_checked<R>(
    address: u64,
    size: usize,
    runs: &[(u64, u64)],
    reader: Reader,
    f: impl FnOnce(&[u8], bool) -> R,
) -> (R, u64) {
    with_runs_opt_checked(address, size, runs, reader, false, f)
}

fn with_runs_opt<R>(
    address: u64,
    size: usize,
    runs: &[(u64, u64)],
    reader: Reader,
    try_copy_known: bool,
    f: impl FnOnce(&[u8]) -> R,
) -> (R, u64) {
    with_runs_opt_checked(address, size, runs, reader, try_copy_known, |bytes, _| f(bytes))
}

fn with_runs_opt_checked<R>(
    address: u64,
    size: usize,
    runs: &[(u64, u64)],
    reader: Reader,
    try_copy_known: bool,
    f: impl FnOnce(&[u8], bool) -> R,
) -> (R, u64) {
    const READ_CAP_KEEP: usize = 16 << 20;
    READ.with(|read| {
        let mut read = read.borrow_mut();
        if read.len() < size {
            read.resize(size, 0);
        }
        let bytes = &mut read[..size];
        let mut missing = 0;
        let mut all_readable = true;
        for &(at, len) in runs {
            let (at, len) = (at as usize, len as usize);
            let Some(piece) = bytes.get_mut(at..at + len) else { continue };
            let from = address + at as u64;
            let ok = if try_copy_known {
                read_video_run(from as usize, piece)
            } else {
                crate::host::read_title(from as *const u8, piece)
            };
            if !ok {
                all_readable = false;
                add(UNREADABLE + reader as usize, 1);
                if cfg!(feature = "diagnostics") || filled_on() {
                    missing += (len as u64).saturating_sub(crate::texture::mapped_bytes(from as *const u8, len));
                }
                // The piecewise copy skips what is not there: zeros first,
                // not the bytes of an earlier read of this thread's.
                piece.fill(0);
                crate::host::copy_mapped(piece.as_mut_ptr(), from as *const u8, len, false);
            }
        }
        let out = f(bytes, all_readable && missing == 0);
        if read.capacity() > READ_CAP_KEEP {
            read.truncate(READ_CAP_KEEP);
            read.shrink_to(READ_CAP_KEEP);
        }
        (out, missing)
    })
}

/// Diagnostics: the levels an entry shows were not all there at its read
/// (`missing` bytes of them, read as zeros): counted, and followed until a
/// later event at the address or the entry's release ([`NOT_THERE`]), so
/// the report says how long such zeros were shown. Called with the
/// registry's lock held.
#[cfg(feature = "diagnostics")]
fn not_there(r: &Registry, entry: (u64, u64), shape: &Shape, missing: u64, at_drain: bool, frame: u64) {
    if missing == 0 {
        return;
    }
    add(MISSING_READS, 1);
    add(MISSING_BYTES, missing);
    let shown: u64 = shape.runs.iter().map(|r| r.1).sum();
    let seen = format!(
        "{missing:#x} of the {shown:#x} bytes of its shown levels not there at its {} read",
        if at_drain { "drain's" } else { "event's" },
    );
    static SAID: AtomicU64 = AtomicU64::new(0);
    if SAID.fetch_add(1, Relaxed) < 16 {
        tracing::warn!(
            entry = %described(r, entry.0, frame),
            seen = %seen,
            "texture events: the levels an entry shows were not all there at its read (zeros shown until a later \
             event at its address or its release; followed)"
        );
    }
    follow(NOT_THERE, entry, None, frame, seen);
}

/// The first title level of `shape` from which every level's
/// bytes at `address` are there now (by 64 KiB block,
/// `crate::texture::mapped_bytes`), the levels from `l` on being the pieces
/// [`runs`] gives for `l` (the smaller levels first in each slice). Where
/// the layout's slices are not the title's (3D, thick), all or nothing.
/// `NONE_THERE`: not even the smallest level.
fn complete_from(address: u64, shape: &Shape) -> u32 {
    let there = |pieces: &[(u64, u64)]| {
        pieces.iter().all(|&(at, len)| crate::texture::mapped_bytes((address + at) as *const u8, len as usize) >= len)
    };
    (shape.held..shape.layout.desc.mips.max(shape.held + 1))
        .find(|&level| match runs(&shape.layout, level) {
            Some(pieces) => there(&pieces),
            None => level == shape.held && there(&shape.runs),
        })
        .unwrap_or(NONE_THERE)
}

/// `XIAOHU_FILLED_LEVELS` / `VICTORY_FILLED_LEVELS` (default ON; `=0` off):
/// a placed texture whose read found pages of its finer levels not there
/// (zeros, black) is shown from the first level whose bytes were all there
/// ([`find`], [`shown_from`]); its slots are made again when that level
/// changes ([`filled_read`]), and its memory is looked at again every
/// [`WATCH_FRAMES`] frames until all its levels are there, read again once
/// more of them are ([`filled_watch`]).
fn filled_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("XIAOHU_FILLED_LEVELS")
            .or_else(|_| std::env::var("VICTORY_FILLED_LEVELS"))
            .map_or(true, |v| {
                !matches!(v.trim(), "0" | "false" | "off" | "no" | "FALSE" | "OFF" | "NO")
            });
        tracing::info!(
            on,
            "textures: views start at the first level whose bytes are there (XIAOHU_FILLED_LEVELS)"
        );
        on
    })
}

/// The first title level a view of an entry shows: `held`, or with
/// [`filled_on`] the first level whose bytes were there at its last read
/// (`present`) where that is a later level below `end` (the host
/// texture's last level + 1, in title levels).
fn shown_from(held: u32, present: u32, end: u32) -> u32 {
    if filled_on() { shown_from_levels(held, present, end) } else { held }
}

fn shown_from_levels(held: u32, present: u32, end: u32) -> u32 {
    if present > held && present < end { present } else { held }
}

/// A texture's first level with all bytes there at its last read
/// ([`Hosted`]'s `present`): no read of it went into a copy yet.
pub(crate) const NEVER_READ: u32 = u32::MAX;
/// Its last read found not even the smallest level's bytes all there.
pub(crate) const NONE_THERE: u32 = u32::MAX - 1;

/// Frames between looks at the memory of textures that lack levels.
const WATCH_FRAMES: u64 = 8;
/// Textures looked at in one pass, at most.
const WATCH_MOST: usize = 256;

/// The starts of the entries whose last read lacked levels ([`filled_watch`]).
static LACKING: Mutex<BTreeSet<u64>> = Mutex::new(BTreeSet::new());

/// Takes at most `most` addresses out of `set`, from the first after `after`
/// on and round to its start: every one has its turn, however many there are.
/// (Taken from the start of the set each time, the ones behind the first
/// `most` that never get their levels were never looked at.)
fn take_turns(set: &mut BTreeSet<u64>, after: u64, most: usize) -> Vec<u64> {
    let behind = set.range((std::ops::Bound::Excluded(after), std::ops::Bound::Unbounded));
    let taken: Vec<u64> = behind.chain(set.range(..=after)).copied().take(most).collect();
    for address in &taken {
        set.remove(address);
    }
    taken
}
/// Since the start: reads that lacked levels, slots made again for a change
/// of the first level with bytes, reads again for levels come since.
static FILLED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// Slots drained for a filled-level change that must be remade unconditionally
/// rather than skipped on matching record keys (`crate::descriptor::mirror_now`).
static FILLED_REMAKES: Mutex<BTreeSet<u64>> = Mutex::new(BTreeSet::new());
static FILLED_REMAKES_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Whether `handle` was queued by [`filled_read`] for an unconditional remake
/// at this drain (`crate::descriptor::mirror_now`).
pub(crate) fn take_filled_remake(handle: u64) -> bool {
    if FILLED_REMAKES_COUNT.load(Relaxed) == 0 {
        return false;
    }
    let mut set = FILLED_REMAKES.lock().unwrap_or_else(|e| e.into_inner());
    let hit = set.remove(&handle);
    if hit {
        FILLED_REMAKES_COUNT.store(set.len(), Relaxed);
    }
    hit
}

fn lacking() -> std::sync::MutexGuard<'static, BTreeSet<u64>> {
    LACKING.lock().unwrap_or_else(|e| e.into_inner())
}

/// After `late`'s read ([`read_late`]), whose texture noted `before` as its
/// first level with bytes at the read before: one that lacks levels is
/// watched, and if the level its views start at changed, the slots showing
/// it are made again at the drain that sends this copy (the view's kept
/// copies end, `crate::descriptor::stage::left`).
fn filled_read(late: &Late, before: u32) {
    let (held, end) = (late.shape.held, late.shape.base + late.shape.levels);
    let now = late.hosted.present.load(Relaxed);
    if now != held {
        lacking().insert(late.address);
        let n = FILLED[0].fetch_add(1, Relaxed) + 1;
        if n.is_power_of_two() {
            tracing::info!(
                reads = n,
                remade = FILLED[1].load(Relaxed),
                read_again = FILLED[2].load(Relaxed),
                address = format_args!("{:#x}", late.address),
                held,
                first_with_bytes = now,
                "textures: a read found levels without bytes; its views start at the first level with bytes \
                 (XIAOHU_FILLED_LEVELS; said at powers of two)"
            );
        }
    }
    if shown_from_levels(held, before, end) == shown_from_levels(held, now, end) {
        return;
    }
    let slots = shown_slots(late.address);
    crate::descriptor::stage::left(late.address, late.address + 1);
    FILLED[1].fetch_add(slots.len() as u64, Relaxed);
    with_queue(|q| q.remakes.extend(slots));
}

/// Every [`WATCH_FRAMES`] frames (at a drain): the entries whose last read
/// lacked levels are looked at again, and one with more levels there now
/// is read again, as an event of the same view would ([`placed`]).
fn filled_watch() {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let frame = crate::frame::current();
    let last = LAST.load(Relaxed);
    if frame < last + WATCH_FRAMES || LAST.compare_exchange(last, frame, Relaxed, Relaxed).is_err() {
        return;
    }
    // Taken out while they are looked at, and put back if they still lack
    // levels: a texture the title loads at the same address meanwhile notes
    // itself ([`filled_read`]), and that note must stand.
    static LAST_ADDRESS: AtomicU64 = AtomicU64::new(0);
    let addresses = take_turns(&mut lacking(), LAST_ADDRESS.load(Relaxed), WATCH_MOST);
    if let Some(&last) = addresses.last() {
        LAST_ADDRESS.store(last, Relaxed);
    }
    let mut still = Vec::new();
    for address in addresses {
        let Some((shape, hosted)) =
            with_registry(|r| r.entries.get(&address).map(|e| (e.shape.clone(), e.hosted.clone())))
        else {
            continue;
        };
        let present = hosted.present.load(Relaxed);
        if present == shape.held {
            continue;
        }
        still.push(address);
        // (Not read yet, or a read queued: that read notes the levels.)
        if present == NEVER_READ || hosted.queued.load(Relaxed) > 0 {
            continue;
        }
        if complete_from(address, &shape) >= present {
            continue;
        }
        let _one = EVENT.lock().unwrap_or_else(|e| e.into_inner());
        let target = prepare_late_target();
        with_registry(|r| {
            if !r.entries.get(&address).is_some_and(|e| Arc::ptr_eq(&e.hosted, &hosted)) {
                return;
            }
            FILLED[2].fetch_add(1, Relaxed);
            let late = Late::new(hosted.clone(), shape.clone(), address);
            dispatch_late(late, frame, &target);
        });
    }
    if !still.is_empty() {
        lacking().extend(still);
    }
}

#[cfg(test)]
#[test]
fn every_texture_that_lacks_levels_has_its_turn() {
    let all: BTreeSet<u64> = (1..=10).collect();
    let (mut set, mut after, mut seen) = (all.clone(), 0, BTreeSet::new());
    // None of them ever gets its levels: all go back each time.
    for _ in 0..4 {
        let taken = take_turns(&mut set, after, 3);
        assert_eq!(taken.len(), 3);
        assert!(taken.iter().all(|a| !set.contains(a)), "out while they are looked at");
        after = *taken.last().unwrap();
        seen.extend(taken.iter().copied());
        set.extend(taken);
    }
    assert_eq!(seen, all, "the last ones too");
    assert_eq!(after, 2, "round to the start");
    // One noted again while it was out stays noted, whatever the look found.
    let taken = take_turns(&mut set, 4, 1);
    assert_eq!(taken, [5]);
    set.insert(5);
    assert!(set.contains(&5));
    assert_eq!(take_turns(&mut BTreeSet::new(), 7, 3), Vec::<u64>::new());
}

/// Diagnostics, `crate::draw` `readable`: a stage binds `view` (a placed
/// view of the registry's): its levels against those its host texture has
/// bytes of (`crate::texlevels`).
#[cfg(feature = "diagnostics")]
fn drawn(view: &View, e: &Entry) {
    let View::Placed(_, _, desc) = view else { return };
    let mips = e.shape.layout.desc.mips;
    let first = crate::resource::first_mip(desc);
    let end = if desc[5] == u32::MAX { mips } else { first.saturating_add(desc[5]).min(mips) };
    let held = e.shape.held;
    let shown = first.max(held);
    let present = e.hosted.present.load(Relaxed);
    let kind = if present == NEVER_READ {
        if e.hosted.ready() { crate::texlevels::NEVER } else { crate::texlevels::NOT_DRAINED }
    } else if present > shown {
        crate::texlevels::MISSING
    } else if e.hosted.ready() {
        crate::texlevels::FULL
    } else {
        crate::texlevels::NOT_DRAINED
    };
    let tex = || {
        let (width, height, slices, levels, format) = crate::resource::ResourceDesc::brief_of(&e.key);
        crate::texlevels::Tex {
            address: address(desc),
            bytes: e.shape.len,
            width,
            height,
            slices,
            mips: levels,
            format,
            registry: true,
        }
    };
    crate::texlevels::bound(kind, first < held, tex, (first, end), held, present);
}

/// Diagnostics, `crate::draw` `readable`: a stage binds a view of the
/// texture object `resource`: of a host copy the title's events feed,
/// whether pages were not there at its last fill (`crate::texlevels`). A
/// use of one no statement fed is counted by `crate::texture::used`.
#[cfg(feature = "diagnostics")]
pub(crate) fn drawn_object(resource: crate::object::This) {
    if resource.is_null() || !crate::resource::evented(resource) {
        return;
    }
    let Some((memory, desc)) = crate::resource::texture_memory(resource) else { return };
    let missing = with_objects(|o| o.seen.get(&(resource as usize)).map_or(0, |s| s.missing));
    let kind = match crate::resource::host_copy_fed(resource) {
        Some(true) if missing > 0 => crate::texlevels::OBJ_MISSING,
        Some(true) => crate::texlevels::OBJ_FED,
        _ => return,
    };
    let (width, height, slices, mips, format) = desc.brief();
    let tex = || crate::texlevels::Tex {
        address: memory as u64,
        bytes: crate::resource::texture_layout(&desc).and_then(|t| t.planes.first().map(|p| p.layout.size)).unwrap_or(0),
        width,
        height,
        slices,
        mips,
        format,
        registry: false,
    };
    crate::texlevels::bound(kind, false, tex, (0, mips), 0, 0);
}

/// Device method 0x230 wrote `view` (a texture view the registry takes,
/// [`takes`]): the levels it shows go up, into the host texture made for
/// them or into the entry's own. Called before the record is written, so a
/// copy of the record finds the entry.
pub(crate) fn placed(view: &View) {
    let View::Placed(false, resource, desc) = view else { return };
    // (Thousands a second while the title streams: the profile's long
    // frames are runs of these.)
    let _zone = xiaohu_tracy::zone!("texture events: a view placed");
    let _one = EVENT.lock().unwrap_or_else(|e| e.into_inner());
    #[cfg(feature = "diagnostics")]
    let began = std::time::Instant::now();
    let address = address(desc);
    // A mip slot's texture object before its first levels: no memory
    // (`tex_mip_slot_texture_create_unplaced` 0x14501F1A0 views GPU
    // address 0, with 15 levels and 4095 slices, unclamped). The title
    // reads it only after the swap-in gave it a handle and wrote the view
    // again; until then its slot is null.
    if address == 0 {
        add(NO_MEMORY, 1);
        return;
    }
    // (A handle's views are `crate::mips::view`'s.)
    if crate::mips::is_handle(address) {
        return;
    }
    // A loaded texture of a resource's chunks is at a handle: a view in a
    // resource's chunk is counted (`crate::mips::arena_texture`, must be 0),
    // and served as before.
    if crate::pager::in_arena(address as usize, 1) {
        crate::mips::arena_texture(address, true, resource);
    }
    let key = crate::resource::placed_desc_key(resource);
    let first = crate::resource::first_mip(desc);
    let serial = SERIAL.fetch_add(1, Relaxed);
    let Some(shape) = shape(&key, first, false) else {
        add(NO_LAYOUT, 1);
        with_registry(|r| r.unplace(address));
        told(address);
        return;
    };
    // Initialize any opt-in texture worker pool/shards before taking `REGISTRY`
    // so thread spawning never runs under the registry lock.
    let target = prepare_late_target();
    #[cfg(feature = "diagnostics")]
    let mut others = Vec::new();
    let (kind, refill) = with_registry(|r| {
        let found = match r.entries.get(&address) {
            Some(e) if e.key == key && e.first == first => (AGAIN, Some(e.hosted.clone())),
            Some(e) if e.key == key => (LEVELS, None),
            Some(_) => (OTHER, None),
            None => (NEW, None),
        };
        #[cfg(feature = "diagnostics")]
        {
            // Other entries this event's range meets, with their events.
            others = r
                .meeting(address, address + shape.len.max(1))
                .into_iter()
                .filter(|&a| a != address)
                .filter_map(|a| r.entries.get(&a).map(|e| (a, e.serial)))
                .collect();
            if !others.is_empty() {
                add(OVERLAPS, 1);
            }
        }
        found
    });
    add(EVENTS + kind, 1);
    let refilled = refill.is_some();
    let hosted = match refill {
        Some(h) => h,
        // (Described here; made by the first that needs it, [`Hosted`].)
        None => match Hosted::make(&shape, kind) {
            Some(h) => Arc::new(h),
            None => {
                add(REFUSED, 1);
                with_registry(|r| r.unplace(address));
                told(address);
                return;
            }
        },
    };
    if shape.footprints(&hosted.desc).is_none() {
        add(REFUSED, 1);
        with_registry(|r| r.unplace(address));
        told(address);
        return;
    }
    // (Its bytes are read after this call: `Late`.)
    let hash = None;
    let frame = crate::frame::current();
    #[cfg(feature = "diagnostics")]
    let chain = if check_on() { crate::writers::title_chain() } else { Default::default() };
    with_registry(|r| {
        if !refilled {
            hosted.enter();
            let replaced = r.entries.insert(
                address,
                Entry {
                    key,
                    first,
                    serial,
                    kind,
                    shape: shape.clone(),
                    hosted: hosted.clone(),
                    last_write: Default::default(),
                    mip_id: None,
                    hash,
                    frame,
                    #[cfg(feature = "diagnostics")]
                    chain,
                },
            );
            if let Some(old) = replaced {
                old.hosted.leave();
            }
            told(address);
        } else {
            let Some(e) = r.entry_of(address, &hosted) else {
                return;
            };
            (e.hash, e.frame, e.serial, e.kind) = (hash, frame, serial, kind);
            e.last_write = Default::default();
            #[cfg(feature = "diagnostics")]
            {
                e.chain = chain;
            }
        }
        // Each overlap is followed until one of the two entries has a later
        // event or leaves; so are shown levels not there at the read.
        #[cfg(feature = "diagnostics")]
        {
            for &other in &others {
                follow(OVERLAP, other, Some((address, serial)), frame, String::new());
            }
        }
        // The view this event's record is made of ([`view_age`]).
        if view_age()
            && let Ok((found, words)) = find(r, view).texture
            && Arc::ptr_eq(&found, &hosted)
        {
            let _ = hosted.first_view.set(words);
        }
        // Under the registry's lock: the queue's order is the registry's.
        let late = Late::new(hosted, shape, address);
        dispatch_late(late, frame, &target);
    });
    #[cfg(feature = "diagnostics")]
    add(EVENT_US, began.elapsed().as_micros() as u64);
}

/// The record of an event, of key `key` (as `crate::descriptor::host`
/// `HostHeap::mirror` reads it), is about to be written at `handle`: the
/// title's own slot of the texture ([`hold`]). Noted with the record
/// written under the lock every making holds over its read of the record
/// and its judgement (`crate::descriptor` `event_record`), so a making
/// that reads the record finds it noted, and one that reads the record
/// before finds the note before.
pub(crate) fn slot_writing(handle: u64, key: u64) {
    with_registry(|r| {
        r.forget_creation_slot(handle);
        r.written.insert(handle, key);
    });
}

/// The record of an event was written at `handle` ([`slot_writing`]): its
/// slot is made at the next drain, after the event's copy.
pub(crate) fn slot_written(handle: u64) {
    with_queue(|q| q.mirrors.push(handle));
}

/// A placed texture view the registry leaves at its 0x230 call, because a
/// texture object lies at its address (counted).
#[cfg(feature = "diagnostics")]
pub(crate) fn left(view: &View) {
    if let View::Placed(false, resource, desc) = view
        && resource[0] != BUFFER
    {
        match crate::resource::object_at(address(desc)) {
            Some(crate::resource::ObjectAt::HostWritten) => add(LEFT_HOST_WRITTEN, 1),
            Some(crate::resource::ObjectAt::Created) => add(LEFT_CREATED, 1),
            None => {}
        }
    }
}

/// The entry at `address` is another's, or none, from now on: a staged view
/// of it (`crate::descriptor::stage`) is made again at its next use.
fn told(address: u64) {
    crate::descriptor::stage::placed_texture_changed(address);
}

/// Why [`lookup`] found no host texture for a record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Miss {
    /// No entry at the view's address.
    NoEntry,
    /// An entry of another description (or a view that is not of a
    /// texture's levels).
    Other,
    /// The view names address 0: a mip slot's texture before it has memory
    /// ([`placed`]).
    NoMemory,
    /// The view is of a mip handle with no texture yet: its creation view,
    /// written before its reads (`crate::mips`).
    Creation,
}

/// Diagnostics, since the last line: copies drained by the frames from
/// their event (0, 1, 2, 3-4, 5-8, more), of an entry's first copy and of
/// a later one; the most frames; stage binds' picks of a registry texture
/// with a copy queued and not drained (its first, a later one), and picks
/// in all.
#[cfg(feature = "diagnostics")]
static WAITS: [[AtomicU64; 6]; 2] = [const { [const { AtomicU64::new(0) }; 6] }; 2];
#[cfg(feature = "diagnostics")]
static WAIT_MOST: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "diagnostics")]
static PICKS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Diagnostics: a copy drained `frames` after its event; `later`: the
/// entry had had a drain before (a refill).
#[cfg(feature = "diagnostics")]
fn waited(frames: u64, later: bool) {
    let bucket = match frames {
        0..=2 => frames as usize,
        3..=4 => 3,
        5..=8 => 4,
        _ => 5,
    };
    WAITS[usize::from(later)][bucket].fetch_add(1, Relaxed);
    WAIT_MOST.fetch_max(frames, Relaxed);
}

/// Diagnostics: a stage bind reads `view` (`crate::draw` `readable`): if
/// it is a registry texture with a copy queued and not drained, counted
/// (the copy goes ahead of the submission the bind's list is in, so the
/// draw reads it; what the count shows is how often a draw is recorded
/// between an event and its drain).
#[cfg(feature = "diagnostics")]
pub(crate) fn picked(view: &View) {
    let View::Placed(false, resource, desc) = view else { return };
    if resource[0] == BUFFER {
        return;
    }
    let key = crate::resource::placed_desc_key(resource);
    let Some((ready, queued)) = with_registry(|r| {
        r.entries.get(&address(desc)).filter(|e| e.key == key).map(|e| {
            drawn(view, e);
            (e.hosted.ready(), e.hosted.queued.load(Relaxed))
        })
    }) else {
        return;
    };
    PICKS[2].fetch_add(1, Relaxed);
    if queued > 0 {
        PICKS[usize::from(ready)].fetch_add(1, Relaxed);
    }
}

#[cfg(feature = "diagnostics")]
fn waits_report(frames: f64) {
    let w = WAITS.each_ref().map(|k| k.each_ref().map(|n| n.swap(0, Relaxed) as f64 / frames));
    let most = WAIT_MOST.swap(0, Relaxed);
    let picks = PICKS.each_ref().map(|n| n.swap(0, Relaxed) as f64 / frames);
    let row = |k: &[f64; 6]| format!("{:.1}/{:.1}/{:.1}/{:.1}/{:.1}/{:.1}", k[0], k[1], k[2], k[3], k[4], k[5]);
    tracing::debug!(
        "  texture events' copies per frame by frames from the event to the drain (0/1/2/3-4/5-8/more): an entry's \
         first {}, a later one {}; the most {most} frames; stage binds' picks of a registry texture {:.1}, of them \
         with a copy queued and not drained: its first {:.1}, a later one {:.1}",
        row(&w[0]),
        row(&w[1]),
        picks[2],
        picks[0],
        picks[1],
    );
}

/// Diagnostics: whether the registry's entry for `view` (at its address,
/// of its description) has had its first copy drained; `None`: no such
/// entry. Counts nothing, unlike [`lookup`].
#[cfg(feature = "diagnostics")]
pub(crate) fn peek_ready(view: &View) -> Option<bool> {
    let View::Placed(false, resource, desc) = view else { return None };
    let key = crate::resource::placed_desc_key(resource);
    with_registry(|r| r.entries.get(&address(desc)).filter(|e| e.key == key).map(|e| e.hosted.ready()))
}

/// `XIAOHU_TEX_HOLD_WAITING` / `VICTORY_TEX_HOLD_WAITING` (default OFF; `=1`
/// enables): keeps a live title descriptor slot showing its previous texture
/// when a streamed mip swap points it at a new handle still waiting for its
/// first drain, protects creation-waiting slots from premature linger nulling,
/// and lets staged table lookups use already-queued first-publication mip
/// textures ahead of their upcoming submission drain.
fn hold_waiting_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("XIAOHU_TEX_HOLD_WAITING")
            .or_else(|_| std::env::var("VICTORY_TEX_HOLD_WAITING"))
            .is_ok_and(|v| matches!(v.trim(), "1" | "true" | "on" | "yes" | "TRUE" | "ON" | "YES"));
        if on {
            tracing::info!(
                "textures: preserving live shown mip slots across waiting first-drain swaps \
                 (XIAOHU_TEX_HOLD_WAITING=1)"
            );
        }
        on
    })
}

/// `XIAOHU_TEX_FLICKER_LOG` / `VICTORY_TEX_FLICKER_LOG` (default OFF; `=1`
/// enables): logs a 5-second summary in release builds counting neutral
/// stand-in writes split by reason and slot history (re-shown real within 300
/// frames vs first-time vs freed-reused vs staged), live mip swaps wiped to
/// stand-ins vs held, staged waiting misses/hits, linger nulls, kept-cache
/// evictions, sparse unmaps, and card memory figures.
pub(crate) fn flicker_log_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("XIAOHU_TEX_FLICKER_LOG")
            .or_else(|_| std::env::var("VICTORY_TEX_FLICKER_LOG"))
            .is_ok_and(|v| matches!(v.trim(), "1" | "true" | "on" | "yes" | "TRUE" | "ON" | "YES"));
        if on {
            tracing::info!(
                "textures: 5s release flicker telemetry enabled (XIAOHU_TEX_FLICKER_LOG=1)"
            );
        }
        on
    })
}

/// Slot history at the moment a neutral 0.5-grey stand-in is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StandinSlot {
    /// Live title slot that showed a real texture within the last 300 frames
    /// without being freed (genuine real -> grey -> real flicker).
    ReshownReal,
    /// Title slot that showed a real texture within the last 300 frames, was
    /// freed/returned via `slotfree`, and was then reused.
    FreedReuse,
    /// Title slot never shown a real texture (or > 300 frames ago).
    FirstTime,
    /// Staged / dynamic draw slot (no persistent title slot identity).
    Staged,
}

const FL_NEUTRAL_STANDIN: usize = 0;
const FL_LIVE_WIPED_TO_STANDIN: usize = 1;
const FL_LIVE_HELD_ON_WAITING: usize = 2;
const FL_STAGED_WAITING_MISS: usize = 3;
const FL_STAGED_WAITING_HIT: usize = 4;
const FL_LINGER_NULLED: usize = 5;
const FL_KEPT_EVICTED: usize = 6;
const FL_SPARSE_UNMAPS: usize = 7;
const FL_NS_ADDR0: usize = 8;
const FL_NS_MIP_CREATION: usize = 9;
const FL_NS_NO_ENTRY: usize = 10;
const FL_NS_OTHER: usize = 11;
const FL_NS_RESHOWN_REAL: usize = 12;
const FL_NS_RESHOWN_LE256: usize = 13;
const FL_NS_RESHOWN_LE1024: usize = 14;
const FL_NS_RESHOWN_GT1024: usize = 15;
const FL_NS_FREED_REUSE: usize = 16;
const FL_NS_FIRST_TIME: usize = 17;
const FL_NS_STAGED: usize = 18;
const FL_COUNTS: usize = 19;

static FLICKER: [AtomicU64; FL_COUNTS] = [const { AtomicU64::new(0) }; FL_COUNTS];
static CREATION_SLOTS_COUNT: AtomicUsize = AtomicUsize::new(0);

#[inline]
fn flicker_add(index: usize) {
    if flicker_log_on() {
        FLICKER[index].fetch_add(1, Relaxed);
    }
}

/// Reason classification for a neutral 0.5-grey stand-in write.
fn classify_standin_reason(addr: u64, has_entry: bool) -> usize {
    if addr == 0 {
        FL_NS_ADDR0
    } else if crate::mips::is_handle(addr) {
        if !has_entry { FL_NS_MIP_CREATION } else { FL_NS_OTHER }
    } else if !has_entry {
        FL_NS_NO_ENTRY
    } else {
        FL_NS_OTHER
    }
}

/// Records a neutral 0.5-grey stand-in write with reason, slot history, and
/// size class (no-op when `XIAOHU_TEX_FLICKER_LOG` is off).
pub(crate) fn record_neutral_standin(resource: &[u32; 14], addr: u64, slot: StandinSlot) {
    if !flicker_log_on() {
        return;
    }
    FLICKER[FL_NEUTRAL_STANDIN].fetch_add(1, Relaxed);
    let has_entry = if addr == 0 {
        false
    } else {
        with_registry(|r| r.entries.contains_key(&addr))
    };
    FLICKER[classify_standin_reason(addr, has_entry)].fetch_add(1, Relaxed);
    match slot {
        StandinSlot::ReshownReal => {
            FLICKER[FL_NS_RESHOWN_REAL].fetch_add(1, Relaxed);
            let max_dim = resource[4].max(resource[6]);
            let size_bucket = if max_dim <= 256 {
                FL_NS_RESHOWN_LE256
            } else if max_dim <= 1024 {
                FL_NS_RESHOWN_LE1024
            } else {
                FL_NS_RESHOWN_GT1024
            };
            FLICKER[size_bucket].fetch_add(1, Relaxed);
        }
        StandinSlot::FreedReuse => {
            FLICKER[FL_NS_FREED_REUSE].fetch_add(1, Relaxed);
        }
        StandinSlot::FirstTime => {
            FLICKER[FL_NS_FIRST_TIME].fetch_add(1, Relaxed);
        }
        StandinSlot::Staged => {
            FLICKER[FL_NS_STAGED].fetch_add(1, Relaxed);
        }
    }
}

pub(crate) fn note_kept_evicted() {
    flicker_add(FL_KEPT_EVICTED);
}

pub(crate) fn note_sparse_unmap() {
    flicker_add(FL_SPARSE_UNMAPS);
}

/// Periodic 5-second release telemetry line when `XIAOHU_TEX_FLICKER_LOG=1`.
pub(crate) fn flicker_log_line(frames: f64) {
    if !flicker_log_on() {
        return;
    }
    let c: [u64; FL_COUNTS] = std::array::from_fn(|i| FLICKER[i].swap(0, Relaxed));
    let (vram_used_mb, vram_budget_mb, vram_target_mb) = crate::cardmem::figures().map_or((0, 0, 0), |f| {
        (f.used >> 20, f.budget >> 20, f.target() >> 20)
    });
    let kept_mb = crate::mips::kept_bytes() >> 20;
    tracing::info!(
        frames = frames as u64,
        hold_waiting = hold_waiting_on(),
        neutral_standins = c[FL_NEUTRAL_STANDIN],
        ns_addr0 = c[FL_NS_ADDR0],
        ns_mip_creation = c[FL_NS_MIP_CREATION],
        ns_no_entry = c[FL_NS_NO_ENTRY],
        ns_other = c[FL_NS_OTHER],
        ns_reshown_real = c[FL_NS_RESHOWN_REAL],
        ns_reshown_le256 = c[FL_NS_RESHOWN_LE256],
        ns_reshown_le1024 = c[FL_NS_RESHOWN_LE1024],
        ns_reshown_gt1024 = c[FL_NS_RESHOWN_GT1024],
        ns_freed_reuse = c[FL_NS_FREED_REUSE],
        ns_first_time = c[FL_NS_FIRST_TIME],
        ns_staged = c[FL_NS_STAGED],
        live_wiped_to_standin = c[FL_LIVE_WIPED_TO_STANDIN],
        live_held_on_waiting = c[FL_LIVE_HELD_ON_WAITING],
        staged_waiting_miss = c[FL_STAGED_WAITING_MISS],
        staged_waiting_hit = c[FL_STAGED_WAITING_HIT],
        linger_nulled = c[FL_LINGER_NULLED],
        kept_evicted = c[FL_KEPT_EVICTED],
        sparse_unmaps = c[FL_SPARSE_UNMAPS],
        vram_used_mb,
        vram_budget_mb,
        vram_target_mb,
        kept_mb,
        "textures: flicker telemetry (5s)"
    );
}

/// The host texture and view description for a record of the registry's
/// (`View::Placed`): the entry's at the view's address if it has the
/// view's description, with the view's levels moved to the host texture's
/// and clamped to the levels it holds. Else why not (counted): no entry, one
/// of another description, no memory (address 0, not counted here), a mip
/// handle with no texture yet.
pub(crate) fn lookup(view: &View) -> Result<(Arc<Hosted>, [u32; 10]), Miss> {
    let allow_waiting = hold_waiting_on();
    with_registry(|r| find_with(r, view, allow_waiting, true)).take()
}

/// What the registry has for a record ([`find`]): the texture and the view
/// words, or why none; counted when a slot or a view is made from it
/// ([`Found::take`]), not when it is only judged ([`hold`]).
pub(crate) struct Found {
    texture: Result<(Arc<Hosted>, [u32; 10]), Miss>,
    /// The count a miss adds to.
    miss: Option<usize>,
    /// The view's first level is not the entry's.
    clamped: bool,
}

impl Found {
    fn none(miss: Miss, count: Option<usize>) -> Found {
        Found { texture: Err(miss), miss: count, clamped: false }
    }

    /// The texture and the view words, counted.
    pub(crate) fn take(self) -> Result<(Arc<Hosted>, [u32; 10]), Miss> {
        if self.clamped {
            add(CLAMPED, 1);
        }
        if let Some(count) = self.miss {
            add(count, 1);
        }
        self.texture
    }
}

/// [`lookup`], in the registry as it stands under its lock.
fn find(r: &Registry, view: &View) -> Found {
    find_with(r, view, false, false)
}

fn build_found_from_entry(e: &Entry, desc: &[u32; 16]) -> Found {
    let clamped = e.first != crate::resource::first_mip(desc);
    let Ok(mut words) = <[u32; 10]>::try_from(&desc[..10]) else {
        return Found { texture: Err(Miss::Other), miss: None, clamped };
    };
    let held = shown_from(e.shape.held, e.hosted.present.load(Relaxed), e.shape.base + e.shape.levels);
    // (A view with no levels, multisampled, is left as it was where it held all.)
    if held > 0 && !from_level(&mut words, e.shape.base, held, e.shape.levels) && e.shape.held > 0 {
        return Found { texture: Err(Miss::Other), miss: Some(NO_TEXTURE_OTHER), clamped };
    }
    Found { texture: Ok((e.hosted.clone(), words)), miss: None, clamped }
}

fn find_with(r: &Registry, view: &View, allow_waiting: bool, staged_lookup: bool) -> Found {
    let View::Placed(false, resource, desc) = view else { return Found::none(Miss::Other, None) };
    let address = address(desc);
    if address == 0 {
        return Found::none(Miss::NoMemory, None);
    }
    let key = crate::resource::placed_desc_key(resource);
    let e = match r.entries.get(&address) {
        Some(e) if e.key == key => e,
        Some(_) => return Found::none(Miss::Other, Some(NO_TEXTURE_OTHER)),
        None if crate::mips::is_handle(address) => {
            if let Some(waiting) = r
                .waiting
                .get(&address)
                .and_then(|v| v.last())
                .filter(|e| e.key == key)
            {
                if allow_waiting {
                    if staged_lookup {
                        flicker_add(FL_STAGED_WAITING_HIT);
                    }
                    waiting
                } else {
                    if staged_lookup {
                        flicker_add(FL_STAGED_WAITING_MISS);
                    }
                    return Found::none(Miss::Creation, Some(CREATION_NULL));
                }
            } else {
                return Found::none(Miss::Creation, Some(CREATION_NULL));
            }
        }
        None => return Found::none(Miss::NoEntry, Some(NO_TEXTURE_NONE)),
    };
    build_found_from_entry(e, desc)
}

/// Fused single-lookup helper for [`hold`]: performs one `r.entries.get(&address)`
/// and reuses the already-computed `new_key`, returning both the [`Found`] result
/// and the matched entry's `(hosted, mip_id)` when present.
fn find_for_hold(
    r: &Registry,
    address: u64,
    new_key: &[u32; 14],
    desc: &[u32; 16],
) -> (Found, Option<(Arc<Hosted>, Option<crate::mips::MipIdentity>)>) {
    if address == 0 {
        return (Found::none(Miss::NoMemory, None), None);
    }
    match r.entries.get(&address) {
        Some(e) if e.key == *new_key => {
            let found = build_found_from_entry(e, desc);
            let matched = (e.hosted.clone(), e.mip_id);
            (found, Some(matched))
        }
        Some(_) => (Found::none(Miss::Other, Some(NO_TEXTURE_OTHER)), None),
        None if crate::mips::is_handle(address) => (Found::none(Miss::Creation, Some(CREATION_NULL)), None),
        None => (Found::none(Miss::NoEntry, Some(NO_TEXTURE_NONE)), None),
    }
}

/// Moves a texture view's levels (description words) to a host texture
/// whose level 0 is the title's level `base`, which has `levels` levels and
/// was filled from title level `held` on: the most detailed level and the
/// level count, clamped to the levels filled, and the minimum level clamp.
/// False for a view that is not of a texture.
fn from_level(w: &mut [u32; 10], base: u32, held: u32, levels: u32) -> bool {
    // Where the minimum level clamp is, by view dimension (1D, 1D array,
    // 2D, 2D array, 3D, cube, cube array); the most detailed level and the
    // level count are words 4 and 5 in all of them.
    let clamp_at = match w[1] {
        2 | 8 | 9 => 6,
        3 | 10 => 8,
        4 => 7,
        5 => 9,
        _ => return false,
    };
    let levels = levels.max(1);
    let (first, count) = (w[4], w[5]);
    let host_first = first.max(held).saturating_sub(base).min(levels - 1);
    w[5] = if count == u32::MAX {
        u32::MAX
    } else {
        first.saturating_add(count).saturating_sub(base).saturating_sub(host_first).clamp(1, levels - host_first)
    };
    w[4] = host_first;
    let clamp = f32::from_bits(w[clamp_at]);
    w[clamp_at] = (clamp - base as f32).max(0.0).to_bits();
    true
}

/// The title slot at `handle`, noted by [`hold`] as showing the texture it
/// judged, was not made of it (the host had no memory for it, or the view
/// does not fit it): it reads null and shows no texture of the registry.
pub(crate) fn unshown(handle: u64) {
    if crate::perf_flags::texevents_filter() {
        if !HARDENED_FILTER.may_contain(handle) {
            HARDENED_FILTER_SKIPPED.fetch_add(1, Relaxed);
            return;
        }
        HARDENED_FILTER_LOCKED.fetch_add(1, Relaxed);
    } else if crate::perf_flags::texevents_not_shown_fast() && slot_definitely_absent(handle) {
        return;
    }
    with_registry(|r| r.forget_shown(handle));
}

/// The title slot at `handle` shows no texture of the registry any more.
pub(crate) fn not_shown(handle: u64) {
    if crate::perf_flags::texevents_filter() {
        if !HARDENED_FILTER.may_contain(handle) {
            HARDENED_FILTER_SKIPPED.fetch_add(1, Relaxed);
            not_held(handle);
            return;
        }
        HARDENED_FILTER_LOCKED.fetch_add(1, Relaxed);
    } else if crate::perf_flags::texevents_not_shown_fast() && slot_definitely_absent(handle) {
        not_held(handle);
        return;
    }
    with_registry(|r| r.forget_slot(handle));
    not_held(handle);
}

/// The record at `handle` names a view that is not the registry's, or none:
/// a hold of the slot for a registry texture is over.
pub(crate) fn not_held(handle: u64) {
    if HOLDING.load(Relaxed) > 0
        && let Some(h) = held().remove(&handle)
    {
        HOLDING.fetch_sub(1, Relaxed);
        h.given_up(GAVE_UP_OTHER_VIEW);
    }
}

/// The view a title slot's host slot was made from, when it shows a
/// texture of the registry: the view's address, its resource description
/// key and its view description words.
struct Shown {
    address: u64,
    key: [u32; 14],
    view: [u32; 10],
    mip_id: Option<crate::mips::MipIdentity>,
}

/// Whether `shown` and a new record at mip handle `address` (carrying
/// `new_mip_id`) represent the same streamed mip texture — either the same
/// handle (`Kind::InPlace`) or a different `Kind::Whole` handle with the exact
/// same [`crate::mips::MipIdentity`].
fn is_same_mip_texture(address: u64, new_mip_id: Option<crate::mips::MipIdentity>, shown: &Shown) -> bool {
    crate::mips::is_handle(address)
        && (shown.address == address || (new_mip_id.is_some() && shown.mip_id == new_mip_id))
}

/// What a slot showed when its host slot is to be made from a record of the
/// registry ([`hold`]): the texture it is to show (a refill, or a copy of a
/// record of the same entry); nothing of the registry (never made, made
/// null, a creation view's null, a view that is not the registry's); a
/// texture of the registry, but the record is not the slot's own (copied
/// into it) and does not name the mip handle the slot shows; another texture (another dimension, format, slices or
/// description); the same texture at the same address (at other levels: an
/// in-place swap or drop; at the same levels: dropped and loaded again, or
/// released and placed again, since the slot was made), at another address
/// (a fresh range).
const SHOWED_SAME: usize = 0;
const SHOWED_NOTHING: usize = 1;
const SHOWED_COPIED: usize = 2;
const SHOWED_OTHER: usize = 3;
const SHOWED_IN_PLACE: usize = 4;
const SHOWED_MOVED: usize = 5;
#[cfg(feature = "diagnostics")]
const SHOWED: usize = 6;

/// Why a hold ended without its flip: the slot shows nothing of the
/// registry now (made null since; made from its record at once); its record is copied or of
/// another texture now; its record names a view that is not the registry's,
/// or none; the texture it waited for left the registry; its record names
/// again the view the slot shows (written back); the drain's making of a due
/// slot found it still held (no shader-visible heap at the handle: none of
/// the others, so 0).
const GAVE_UP_NOTHING: usize = 0;
const GAVE_UP_OTHER: usize = 1;
const GAVE_UP_OTHER_VIEW: usize = 2;
const GAVE_UP_NO_TEXTURE: usize = 3;
const GAVE_UP_REVERTED: usize = 4;
const GAVE_UP_NOT_MADE: usize = 5;

/// A title slot whose host slot keeps showing the texture it showed
/// ([`hold`]).
struct Held {
    /// The record it is held from (the key `crate::descriptor::host`'s
    /// `made` has for it) and the texture that record shows.
    key: u64,
    hosted: Arc<Hosted>,
    /// Submissions started and the frame when the hold began.
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    started: u64,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    frame: u64,
    /// The drain is making it now ([`due`]).
    due: bool,
    /// It showed nothing when the hold began: its making once the copy
    /// runs first is its flip, as the others' is.
    nothing: bool,
}

impl Held {
    /// Counted as a flip.
    fn flipped(&self) {
        add(FLIPS, 1);
        #[cfg(feature = "diagnostics")]
        {
            let subs = crate::host::started().saturating_sub(self.started);
            let frames = crate::frame::current().saturating_sub(self.frame);
            add(HELD_SUBMISSIONS, subs);
            add(HELD_FRAMES, frames);
            HELD_MOST[0].fetch_max(subs, Relaxed);
            HELD_MOST[1].fetch_max(frames, Relaxed);
        }
    }

    fn given_up(&self, why: usize) {
        add(GIVEN_UP + why, 1);
    }
}

static HELD: Mutex<BTreeMap<u64, Held>> = Mutex::new(BTreeMap::new());
/// How many [`HELD`] has: with none, a making does not take its lock.
static HOLDING: AtomicU64 = AtomicU64::new(0);
/// Diagnostics, since the last line: the most submissions and frames a
/// slot was held for.
#[cfg(feature = "diagnostics")]
static HELD_MOST: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

fn held() -> std::sync::MutexGuard<'static, BTreeMap<u64, Held>> {
    HELD.lock().unwrap_or_else(|e| e.into_inner())
}

/// What [`hold`] decided for a making of a registry record.
pub(crate) enum Hold {
    /// The slot keeps showing what it shows.
    Keep,
    /// The slot is made from the record now, of what the registry had for
    /// it when that was decided ([`Found`]); with a texture of the registry
    /// to show, counted once it is made ([`slot_made`]).
    Make(Option<Making>, Found),
    /// A making ahead of the drain ([`By::Ahead`]) that may not make the slot
    /// yet ([`ready_ahead`]): the slot, its hold and the registry are as they
    /// were, and the drain decides.
    Leave,
}

/// A making [`hold`] let through: what the slot showed (`SHOWED_SAME` and
/// the others), and whether a list that may run before the new texture's
/// copy was unfinished then (`early`; `Some(true)`: the copy was not sent
/// and nothing was running on the card, so no list could read the slot
/// before it).
#[derive(Clone, Copy)]
pub(crate) struct Making {
    class: usize,
    early: Option<bool>,
    /// Diagnostics (`crate::texlevels::exposed`): the slot's handle; the
    /// first submission whose lists the new texture's copy goes ahead of;
    /// for "another texture", whether the slot's old view is the new one
    /// but for its address, and its old texture still in the registry; for
    /// "nothing", what the slot was made from before; the new view's
    /// address, first level and description, and the address the slot
    /// showed.
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    diag: MakingSeen,
}

#[cfg(not(feature = "diagnostics"))]
type MakingSeen = ();
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy)]
struct MakingSeen {
    handle: u64,
    before_sub: u64,
    moved: Option<bool>,
    before: u8,
    address: u64,
    first: u32,
    key: [u32; 14],
    old_address: Option<u64>,
}

/// Whether a write that shows `new` in a slot now comes before every list
/// that can read the slot is ordered after its copy: `None` if not; else
/// whether nothing runs on the card (the copy not sent yet, every
/// submission started has finished). `young`: its view is not known to be
/// older than every list on the card ([`view_young_at`]), which is no
/// better than a copy not run yet.
fn exposure(new: &Hosted, young: bool) -> Option<bool> {
    (young || !new.copied_before_any_reader()).then(|| crate::host::finished() >= crate::host::started())
}

/// Counts a write that came while a list could run before the copy (a
/// making or a hold begun), apart when nothing ran.
fn exposed(class: usize, early: Option<bool>) {
    match early {
        Some(false) => add(EXPOSED + class, 1),
        Some(true) => add(IDLE + class, 1),
        None => {}
    }
}

/// A making [`hold`] let through made the slot from a texture of the
/// registry (`crate::descriptor::host` `HostHeap::mirror`): counted, once.
pub(crate) fn slot_made(m: Making) {
    add(SLOT_MADE + m.class, 1);
    exposed(m.class, m.early);
    #[cfg(feature = "diagnostics")]
    if m.early == Some(false) && m.class != SHOWED_SAME {
        let d = m.diag;
        let in_flight = crate::texlevels::in_flight(d.handle, d.before_sub);
        let name = || {
            let (width, height, slices, mips, format) = crate::resource::ResourceDesc::brief_of(&d.key);
            format!(
                "{:#x} first level {} of {width}x{height}x{slices} format {format} levels {mips}; the slot showed {}",
                d.address,
                d.first,
                d.old_address.map_or("nothing of the registry".to_owned(), |a| format!("a texture at {a:#x}")),
            )
        };
        crate::texlevels::exposed(m.class, false, d.moved, d.before, in_flight, name);
    }
}

/// Diagnostics: the first submission whose lists `new`'s copy goes ahead
/// of: its drain's, or the next one if it has not been drained.
#[cfg(feature = "diagnostics")]
fn copy_before(new: &Hosted) -> u64 {
    match new.sent.load(Relaxed) {
        0 => crate::host::started() + 1,
        sent => sent,
    }
}

/// Whether a slot's view `old` (its resource description key and view
/// words) is `new` but for its address: the same description and view
/// (dimension, format, slices, first level). A fresh range's swap-in names
/// the texture so: a fresh -> fresh load's swap-in view the previous level
/// count over the new range, a fresh -> in-place load's at the new base, a
/// drop to fresh's the submit view's levels over the new range; the old
/// memory stays mapped until the release view two frames on.
/// At the same address it is the view the slot shows, written again
/// for a host texture made since: a drop and a load back to the levels
/// shown, both before the slot was made from the drop's record (the title
/// swaps one texture twice in a frame), or before the drop's
/// hold ended.
fn same_but_place(old_key: &[u32; 14], old: &[u32; 10], new_key: &[u32; 14], new: &[u32; 16]) -> bool {
    // The dimensions [`same_texture`] takes: 2D, 2D array, 3D, cube, cube
    // array.
    old_key == new_key
        && old[0] == new[0]
        && old[1] == new[1]
        && matches!(new[1], 4 | 5 | 8 | 9 | 10)
        && (!matches!(new[1], 5 | 10) || (old[6], old[7]) == (new[6], new[7]))
        && crate::resource::first_mip(old) == crate::resource::first_mip(new)
}

/// Whether the host slot of the title slot at `handle`, about to be made
/// from the record `key` naming `view` (a record of the registry's,
/// [`takes`]), keeps showing what it shows instead (`crate::descriptor::
/// host` `HostHeap::mirror`, every path that makes a slot: the drain's,
/// a bind's ([`By::Draw`]), a copy's). One made ahead of the drain
/// ([`By::Ahead`]) begins no hold: what is not ready is left
/// ([`ready_ahead`], [`Hold::Leave`]).
///
/// The host writes a slot from the CPU, and the root signatures declare
/// their tables' descriptors volatile: a list reads the slot when it runs.
/// A list of a submission sent before the copy into the new texture can run
/// after the write and before the copy: it would read the new texture
/// unfilled and in the copy state. Such a write waits while the slot shows
/// the same texture at other levels, or at the same levels at another
/// address or in a host texture made since (the title's own slot rewritten
/// by a mip swap-in or drop, a fresh range's swap-in, a drop and a load
/// back, [`same_but_place`]), which every list can read:
/// the slot is held on it
/// until the new texture's copy is on the queue and every submission sent
/// before it has finished ([`Hosted`]'s `sent`); then the drain makes it
/// ([`due`]). A slot that showed nothing is held as it is in the same way:
/// the title's lists sent before the write do not bind it, but a program
/// that picks its textures by index reads whatever slot its data names, and
/// no list's binds show which. The new texture is a piece of a heap that
/// stays (`crate::texheap`) and holds what the texture before it held, so
/// read before its copy it shows that texture's texels: seen by the user as
/// textures flashing garbage where they load in, in a driven run with
/// nothing kept and the heaps not growing (`crate::cardmem`), 1.8 such
/// makings a frame, and not with them held. A slot that showed another
/// texture, or a record copied into it, is made at once, as the console's
/// write is: a slot of another texture is the title's to reuse once no list
/// reads it, and every list sent after the write is ordered after the copy.
///
/// A record at the mip handle the slot shows (`crate::mips`) is not such a
/// write, whoever wrote it: a handle names one texture, so the slot shows
/// that texture at another residency, and it is held as the title's own
/// slot is. The layer makes every slot showing a handle again when the
/// handle's texture is exchanged (`Host::mips_send`), the copied entries of
/// the title's tables among them (`crate::descriptor` `copy_simple`), from
/// records the title did not write then: lists sent before read those slots,
/// and made at once they read the new texture before the copy of the levels
/// it keeps.
///
/// What a slot shows includes a texture whose memory the title released
/// since ([`linger`]): the console's slot names that memory until this
/// write. A record with no texture yet (a creation view's) leaves such a
/// slot as it is. A slot the title freed since shows nothing
/// ([`slot_freed`]): the record written there next is another view's, and
/// is made as from nothing. (Until the title's pool has the slot back its
/// host slot keeps what it showed at the free: [`freed_held`], asked before
/// this.)
///
/// The slot is made of the texture judged here ([`Hold::Make`]'s
/// [`Found`]), read under the same lock: a mip handle's texture is
/// exchanged by a storage worker (`crate::mips` `complete`) or made the
/// entry by a drain ([`handle_sent`]), and a second reading after the
/// decision could find the next one with no hold. A mip handle's texture
/// that no drain has sent waits behind its entry and is not found here
/// ([`handle_shows`]).
///
/// A slot made is noted under that texture in the same step (by handle and
/// by address, [`Registry`]'s `by_handle`), or as showing nothing of the
/// registry when there is none. So a change of the registry comes either
/// before the judgement, which sees it, or after the note, and finds the
/// slot: an exchange of a mip handle's texture ([`handle_shows`],
/// [`handle_sent`]) makes it again ([`slots_showing`]), and a release lets
/// it linger on the texture ([`release`]), both under the lock over the
/// made keys (`crate::descriptor::host` `HostHeap::remake`,
/// `HostHeap::unmake_shown`), which the making holds until the slot is
/// written. A making that finds the texture cannot be shown takes the note
/// back ([`unshown`]).
/// Whether `shown` (the live texture currently displayed by a title slot) is
/// the same streamed mip texture as a newly allocated mip handle `address`
/// awaiting its first publication in `r.mip_creations` / `r.waiting`.
fn same_waiting_mip(
    r: &Registry,
    address: u64,
    new_key: &[u32; 14],
    desc: &[u32; 16],
    shown: &Shown,
) -> bool {
    if !r.mip_creations.contains_key(&address) {
        return false;
    }
    let waiting_match = r
        .waiting
        .get(&address)
        .and_then(|v| v.last())
        .filter(|e| e.key == *new_key)
        .is_some_and(|e| is_same_mip_texture(address, e.mip_id, shown));
    waiting_match
        || same_texture(&shown.key, &shown.view, new_key, desc)
        || same_but_place(&shown.key, &shown.view, new_key, desc)
}

pub(crate) fn hold(handle: u64, key: u64, view: &View, by: By) -> Hold {
    let (for_draw, ahead) = (by == By::Draw, by == By::Ahead);
    let View::Placed(false, resource, desc) = view else {
        return if ahead { Hold::Leave } else { Hold::Make(None, Found::none(Miss::Other, None)) };
    };
    if !ahead
        && HOLDING.load(Relaxed) > 0
        && let Some(h) = held().get(&handle)
        && h.key == key
        && !h.due
    {
        if for_draw {
            add(HELD_BINDS, 1);
        }
        return Hold::Keep;
    }
    let address = address(desc);
    let new_key = crate::resource::placed_desc_key(resource);
    let single_lookup = crate::perf_flags::texevents_hold_single_lookup();
    // The view the slot would be made of exists from here on, and is judged
    // below with its age ([`view_age`]). (Not ahead: a view made now would
    // only have the slot wait, which is the drain's to begin.)
    if !ahead
        && view_age()
        && let Ok((hosted, words)) = with_registry(|r| find(r, view)).texture
    {
        crate::descriptor::host::preview(&hosted, &words, Maker::Slot);
    }
    // Pre-lock RAII slot claim (`XIAOHU_TEXEVENTS_FILTER=1`) keeps `handle`'s
    // bucket non-zero before locking `REGISTRY` until after `show`/`wait_for_mip`
    // finishes so concurrent teardowns on overlapping descriptor heaps cannot
    // observe a transient zero bucket.
    let _slot_claim = crate::perf_flags::texevents_filter().then(|| HARDENED_FILTER.claim(handle));
    let judged = with_registry(|r| {
        // What the slot is made of if it is made: read under the lock the
        // decision is taken under.
        let (texture, matched_entry) = if single_lookup {
            find_for_hold(r, address, &new_key, desc)
        } else {
            let t = find(r, view);
            let m = r
                .entries
                .get(&address)
                .filter(|e| e.key == new_key)
                .map(|e| (e.hosted.clone(), e.mip_id));
            (t, m)
        };
        // Before anything is noted or counted.
        if ahead && !ready_ahead(r, handle, key, address, &texture) {
            return None;
        }
        // What the slot shows: a texture of the registry, or one whose
        // memory the title released since (`released`), which the slot
        // shows until it is made again or its lists have finished.
        let (showing, released) = match r.by_handle.get(&handle) {
            Some(s) => (r.by_address.get(&s.address).and_then(|v| v.iter().find(|(h, _)| *h == handle)).map(|(_, old)| (s, old)), false),
            None => (r.lingering.get(&handle).map(|(s, old)| (s, old)), true),
        };
        let Some((new, new_mip_id)) = matched_entry else {
            let released = released && showing.is_some();
            let live_same_mip = !released
                && matches!(texture.texture, Err(Miss::Creation))
                && showing.is_some_and(|(s, _)| same_waiting_mip(r, address, &new_key, desc, s));
            let keep_shown = if live_same_mip {
                if hold_waiting_on() {
                    flicker_add(FL_LIVE_HELD_ON_WAITING);
                    true
                } else {
                    flicker_add(FL_LIVE_WIPED_TO_STANDIN);
                    false
                }
            } else {
                released
            };
            // (Kept on the released texture or live same-texture mip; else made null.)
            if keep_shown {
                r.forget_creation_slot(handle);
            } else {
                r.show(handle, view, &texture);
            }
            if matches!(texture.texture, Err(Miss::Creation)) {
                r.wait_for_mip(address, handle);
            }
            return Some((texture, Err(keep_shown)));
        };
        let own = r.written.get(&handle) == Some(&key);
        // The record names the mip texture the slot shows: either the same mip
        // handle (`Kind::InPlace`) or a new `Kind::Whole` handle with the exact
        // same [`crate::mips::MipIdentity`], the slot's own record or not.
        let same_mip_texture = |s: &Shown| is_same_mip_texture(address, new_mip_id, s);
        let class = match showing {
            None => SHOWED_NOTHING,
            Some((_, old)) if Arc::ptr_eq(old, &new) => SHOWED_SAME,
            Some((s, _)) if !own && !same_mip_texture(s) => SHOWED_COPIED,
            Some((s, _)) if same_texture(&s.key, &s.view, &new_key, desc) => {
                if s.address == address { SHOWED_IN_PLACE } else { SHOWED_MOVED }
            }
            // (At the same address too: the texture's levels dropped and
            // loaded again, or its memory released and given out again for
            // the same view, since the slot was made. The record names the
            // view the slot shows, of a host texture made since and not
            // filled yet.)
            Some((s, _)) if same_but_place(&s.key, &s.view, &new_key, desc) => {
                if s.address == address { SHOWED_IN_PLACE } else { SHOWED_MOVED }
            }
            Some(_) => SHOWED_OTHER,
        };
        if released && showing.is_some() {
            add(LINGER_MADE + usize::from(matches!(class, SHOWED_IN_PLACE | SHOWED_MOVED)), 1);
        }
        // Judged on the entry's texture while a newer one of the handle
        // waits for the drain that sends it ([`handle_shows`]).
        #[cfg(feature = "diagnostics")]
        if !r.waiting.is_empty() && r.waiting.contains_key(&address) {
            add(HANDLE_MADE_WAITING, 1);
        }
        // The same texture at two residencies, a volume's ([`same_texture`]).
        if desc[1] == 8 && matches!(class, SHOWED_IN_PLACE | SHOWED_MOVED) {
            add(VOLUME_SAME, 1);
        }
        #[cfg(feature = "diagnostics")]
        let diag = {
            let shown = showing.map(|(s, _)| s);
            let moved = matches!(class, SHOWED_OTHER | SHOWED_MOVED).then_some(shown).flatten().and_then(|s| {
                (s.address != address && same_but_place(&s.key, &s.view, &new_key, desc)).then(|| {
                    r.entries.get(&s.address).is_some_and(|e| showing.is_some_and(|(_, o)| Arc::ptr_eq(o, &e.hosted)))
                })
            });
            MakingSeen {
                handle,
                before_sub: copy_before(&new),
                moved,
                before: if own { crate::texlevels::BEFORE_OWN } else { crate::texlevels::BEFORE_COPIED },
                address,
                first: crate::resource::first_mip(desc),
                key: new_key,
                old_address: shown.map(|s| s.address),
            }
        };
        #[cfg(not(feature = "diagnostics"))]
        let diag = ();
        // Held on what it shows (below), or made of `texture` and noted so.
        // A slot of any class waits for a view younger than a running
        // submission ([`view_age`]): a list sent before the view was made
        // must not read it, whatever the slot showed. Judged on the note of
        // the very view the slot would be made of, read under this lock: a
        // view with none (the registry changed since the making ahead
        // above, or that making failed) waits too ([`view_young_at`]), and
        // the drain's making of the due slot makes it ahead again.
        let note = match &texture.texture {
            Ok((hosted, words)) if view_age() => Some(hosted.view_note(words)),
            // (Made null, or not watched: no view to wait for.)
            _ => None,
        };
        let young = note.is_some_and(|n| view_young_at(n, crate::host::finished()));
        if note == Some(None) {
            VIEW_UNNOTED.fetch_add(1, Relaxed);
        }
        let early = if class == SHOWED_SAME && !young { None } else { exposure(&new, young) };
        let keep = !ahead && early.is_some() && (young || matches!(class, SHOWED_IN_PLACE | SHOWED_MOVED | SHOWED_NOTHING));
        if !keep {
            r.show(handle, view, &texture);
        }
        Some((texture, Ok((new, class, early, keep, diag))))
    });
    let Some((texture, found)) = judged else { return Hold::Leave };
    let mut held = if HOLDING.load(Relaxed) > 0 { Some(held()) } else { None };
    let (new, class, early, keep, diag) = match found {
        Ok(found) => found,
        Err(released) => {
            // No texture to show: the making reads null (and counts why),
            // unless the slot shows a released texture: then it keeps it,
            // as the console's slot names memory with nothing loaded yet,
            // until its lists have finished ([`linger`]) or a record with
            // a texture comes.
            if let Some(h) = held.as_mut().and_then(|h| h.remove(&handle)) {
                HOLDING.fetch_sub(1, Relaxed);
                h.given_up(GAVE_UP_NO_TEXTURE);
            }
            if released {
                add(LINGER_KEPT, 1);
                return Hold::Keep;
            }
            return Hold::Make(None, texture);
        }
    };
    if keep {
        let held = held.get_or_insert_with(self::held);
        match held.get_mut(&handle) {
            Some(h) => {
                if !Arc::ptr_eq(&h.hosted, &new) {
                    add(HELD_NEWER, 1);
                }
                (h.key, h.hosted, h.due) = (key, new, false);
                h.nothing &= class == SHOWED_NOTHING;
            }
            None => {
                held.insert(
                    handle,
                    Held {
                        key,
                        hosted: new,
                        started: crate::host::started(),
                        frame: crate::frame::current(),
                        due: false,
                        nothing: class == SHOWED_NOTHING,
                    },
                );
                HOLDING.fetch_add(1, Relaxed);
                exposed(class, early);
                #[cfg(feature = "diagnostics")]
                if early == Some(false) {
                    let in_flight = crate::texlevels::in_flight(handle, diag.before_sub);
                    crate::texlevels::exposed(class, true, diag.moved, 0, in_flight, String::new);
                }
            }
        }
        if for_draw {
            add(HELD_BINDS, 1);
        }
        return Hold::Keep;
    }
    if let Some(h) = held.as_mut().and_then(|h| h.remove(&handle)) {
        HOLDING.fetch_sub(1, Relaxed);
        match class {
            SHOWED_IN_PLACE | SHOWED_MOVED => h.flipped(),
            SHOWED_NOTHING if h.nothing => h.flipped(),
            SHOWED_NOTHING => h.given_up(GAVE_UP_NOTHING),
            // (The same texture: a later record names what it waited for.)
            SHOWED_SAME => h.flipped(),
            _ => h.given_up(GAVE_UP_OTHER),
        }
    }
    Hold::Make(Some(Making { class, early, diag }), texture)
}

/// Whether the slot at `handle` may be made from its record `key` ahead of
/// the drain ([`By::Ahead`]), of the texture `found` the registry `r` has for
/// it at `address`: asked under the registry's lock the slot is then noted
/// under, inside the lock every making holds over its slot.
///
/// The making must need nothing from the title and give no list less than
/// the drain's would:
/// - The record is the slot's own still ([`slot_writing`]), or the one its
///   hold is from. The title may have written the slot again since it was
///   handed over, for a texture of its own that it can release meanwhile, or
///   have freed it ([`slot_freed`] takes the record's note away under this
///   lock).
/// - The texture is made ([`Hosted::made`]): none is placed here, and no make
///   in progress is waited for.
/// - Its copy runs before every list that can read the slot
///   ([`Hosted::copied_before_any_reader`]), so no hold is needed, and the
///   very view the slot gets is as old ([`view_age`]).
/// - No newer texture of the handle waits ([`handle_shows`]): the drain that
///   sends it makes the handle's slots, so one made now would be made twice.
///
/// Lock order: the registry's, then [`HELD`]'s or [`FREED`]'s.
fn ready_ahead(r: &Registry, handle: u64, key: u64, address: u64, found: &Found) -> bool {
    let Ok((hosted, words)) = &found.texture else { return false };
    let held_from_it = || HOLDING.load(Relaxed) > 0 && held().get(&handle).is_some_and(|h| h.key == key);
    let given_back = || FREED_COUNT.load(Relaxed) > 0 && freed().contains_key(&handle);
    !r.waiting.contains_key(&address)
        && hosted.made().is_some()
        && hosted.copied_before_any_reader()
        && !(view_age() && view_young_at(hosted.view_note(words), crate::host::finished()))
        && (r.written.get(&handle) == Some(&key) || held_from_it())
        && !given_back()
}

/// Whether a slot's view `old` (its resource description key and view
/// words) and the view `new` written there are one texture at two
/// residencies: the same view dimension (2D, 2D array, 3D, cube, cube
/// array), format and slices; the same resource description, or one with
/// its levels shifted (a cube's rewrite passes the description shifted right
/// by the first level); other levels shown. Of
/// the title's own slot, such a pair is a mip swap-in or drop: a slot the
/// title frees and gives to another texture of the same description shows
/// nothing from the free on ([`slot_freed`]), and is not compared.
///
/// The dimensions are those the title's level rewrite writes
/// (`desc_rewrite_texture_srv_mip_range`, and the layer's `rewrite_view`
/// in its place: 2D, 2D array, 3D, cube), with the cube array. A volume's
/// depth is in the slices' half-word of the description, which a shifted
/// description halves: a volume is the same texture only with its
/// description unshifted. No rewrite writes a 1D view, and the level a 1D
/// view shows is not read (`crate::resource::first_mip`): 1D views are not
/// compared.
fn same_texture(old_key: &[u32; 14], old: &[u32; 10], new_key: &[u32; 14], new: &[u32; 16]) -> bool {
    let dimension = new[1];
    if old[0] != new[0] || old[1] != dimension || !matches!(dimension, 4 | 5 | 8 | 9 | 10) {
        return false;
    }
    // Arrays: the first slice (face) and the count.
    if matches!(dimension, 5 | 10) && (old[6], old[7]) != (new[6], new[7]) {
        return false;
    }
    // The description's words but size and levels: dimension, alignment,
    // format, samples, layout, flags; slices (the low half of word 7).
    if [0, 2, 3, 8, 9, 10, 11, 12].iter().any(|&i| old_key[i] != new_key[i]) || old_key[7] & 0xFFFF != new_key[7] & 0xFFFF {
        return false;
    }
    if old_key == new_key {
        return crate::resource::first_mip(old) != crate::resource::first_mip(new);
    }
    let (old_levels, new_levels) = (old_key[7] >> 16, new_key[7] >> 16);
    let (big, small, shift) = if old_levels > new_levels {
        (old_key, new_key, old_levels - new_levels)
    } else {
        (new_key, old_key, new_levels.saturating_sub(old_levels))
    };
    // Width (word 4; word 5 its high half) and height (word 6).
    (1..16).contains(&shift)
        && big[5] == 0
        && small[5] == 0
        && (big[4] >> shift).max(1) == small[4]
        && (big[6] >> shift).max(1) == small[6]
}

/// The held slots whose texture's copy now runs before every list that can
/// read them, or whose texture left the registry, marked due: the drain
/// makes each again (`Host::texture_send`, at every submission), and
/// [`hold`] decides it from its record.
///
/// The slot-upkeep worker may have made some of them since the landing that
/// let them go ([`held_copied`]); those are not held any more. One it makes
/// after this, before the drain comes to it, the drain finds made and
/// [`tried`] finds not held. The worker marks nothing due, so the mark is
/// always this drain's own.
pub(crate) fn due() -> Vec<u64> {
    let mut due = Vec::new();
    if HOLDING.load(Relaxed) > 0 {
        let mut held = held();
        due.extend(held.iter_mut().filter(|(_, h)| h.hosted.left.load(Relaxed) || h.hosted.copied_before_any_reader()).map(
            |(&handle, h)| {
                h.due = true;
                handle
            },
        ));
    }
    due
}

/// Whether any slot is held ([`hold`]), with no lock taken: a hint, which may
/// miss a hold begun just now. The next drain asks again ([`due`]).
pub(crate) fn any_held() -> bool {
    HOLDING.load(Relaxed) > 0
}

/// Puts into `slots`, emptied first, the held slots whose texture's copy now
/// runs before every list that can read them, for the slot-upkeep worker to
/// make ahead of the drain (`crate::descriptor` `upkeep`). Marks nothing and
/// ends no hold: each is judged again as it is made ([`ready_ahead`]), and
/// what that leaves, with the slots whose texture left the registry, is the
/// drain's ([`due`]).
pub(crate) fn held_copied(slots: &mut Vec<u64>) {
    slots.clear();
    if any_held() {
        let copied = |h: &Held| !h.hosted.left.load(Relaxed) && h.hosted.copied_before_any_reader();
        slots.extend(held().iter().filter(|(_, h)| copied(h)).map(|(&handle, _)| handle));
    }
}

/// Runs `f` while one slot is held. The caller holds [`HOLDS_TEST_LOCK`].
#[cfg(test)]
pub(crate) fn test_holding(f: impl FnOnce()) {
    let (slot, hosted) = (0x7e57_0000, Hosted::never_made());
    let held_from = Held { key: 1, hosted, started: 0, frame: 0, due: false, nothing: true };
    held().insert(slot, held_from);
    HOLDING.fetch_add(1, Relaxed);
    f();
    not_held(slot);
}

/// Held by every test that begins a hold or asks [`any_held`], [`held_copied`]
/// or [`due`], which read all the run's holds, and by those that have a freed
/// slot wait in `crate::slotfree`.
#[cfg(test)]
pub(crate) static HOLDS_TEST_LOCK: Mutex<()> = Mutex::new(());

/// Forgets the slot at `handle` whole, as a test that is done with it leaves
/// it: nothing of it, and no texture it showed, is left for the next drain.
#[cfg(test)]
pub(crate) fn test_forget(handle: u64) {
    not_shown(handle);
    let left = with_queue(|q| q.unbind.extract_if(.., |(slot, _)| *slot == handle).collect::<Vec<_>>());
    drop(left);
}

/// Whether the slot at `handle` is held, and if so whether a drain has it due.
#[cfg(test)]
pub(crate) fn test_hold(handle: u64) -> Option<bool> {
    held().get(&handle).map(|h| h.due)
}

/// Whether the slot at `handle` is kept as the title freed it ([`freed_held`]).
#[cfg(test)]
pub(crate) fn test_freed(handle: u64) -> bool {
    freed().contains_key(&handle)
}

/// Slots that show a texture whose memory the title released: the
/// submission whose lists were the last sent when the drain heard of it,
/// the frame then, the slot and the texture.
static LINGER: Mutex<Vec<(u64, u64, u64, Arc<Hosted>)>> = Mutex::new(Vec::new());
static LINGERING: AtomicU64 = AtomicU64::new(0);

/// Frames a slot keeps a released texture: the title's own wait between a
/// range's last view and its free (`g_frame_render_counter + 2`).
const LINGER_FRAMES: u64 = 2;

/// The slot at `handle` shows `hosted`, whose memory the title released
/// (the drain ahead of submission `number`, `Host::texture_drain`). The
/// console's slot goes on naming that memory until the title writes the
/// slot again, and a list that picks the slot by index reads the old
/// texture till then. So the host slot keeps the texture (the layer's own
/// copy): until it is made from a record ([`hold`] takes the released
/// texture for what the slot shows, and a record of the same texture is
/// held on it until its copy runs before every reader), or else until
/// submission `number` and every one before it have finished and
/// [`LINGER_FRAMES`] frames have gone by ([`lingered`]).
pub(crate) fn linger(handle: u64, hosted: Arc<Hosted>, number: u64) {
    add(LINGER_BEGUN, 1);
    LINGER.lock().unwrap_or_else(|e| e.into_inner()).push((number, crate::frame::current(), handle, hosted));
    LINGERING.fetch_add(1, Relaxed);
}

/// The slots of [`linger`] whose time is over (`finished`: the last
/// submission finished), with the texture each showed: the drain makes
/// each null if it still shows it and its linger is still over then
/// ([`linger_over`]). One held on its released texture stays
/// until its hold ends (the flip makes it), and so does one the title freed
/// until `crate::slotfree` gives it back ([`slot_returning`] makes it); one
/// made from a record since is not among them.
pub(crate) fn lingered(finished: u64) -> Vec<(u64, Arc<Hosted>)> {
    if LINGERING.load(Relaxed) == 0 {
        return Vec::new();
    }
    let frame = crate::frame::current();
    // Snapshot creation-waiting slots before taking HELD / LINGER / FREED so
    // lock order stays REGISTRY -> (released) -> HELD -> LINGER -> FREED.
    let creation_waiting: Option<BTreeSet<u64>> =
        (hold_waiting_on() && CREATION_SLOTS_COUNT.load(Relaxed) > 0)
            .then(|| with_registry(|r| r.creation_slots.keys().copied().collect()));
    let holding = (HOLDING.load(Relaxed) > 0).then(held);
    let mut over = Vec::new();
    {
        let mut all = LINGER.lock().unwrap_or_else(|e| e.into_inner());
        // A freed slot held on it stays until its hold ends ([`freed_held`]).
        let freed_holding = (FREED_COUNT.load(Relaxed) > 0).then(freed);
        let freed_held = |handle: &u64| freed_holding.as_ref().is_some_and(|f| f.contains_key(handle));
        let mut i = 0;
        while i < all.len() {
            let (number, since, handle, _) = &all[i];
            if *number <= finished
                && since + LINGER_FRAMES <= frame
                && !holding.as_ref().is_some_and(|h| h.contains_key(handle))
                && !freed_held(handle)
                && !creation_waiting.as_ref().is_some_and(|c| c.contains(handle))
            {
                let (_, _, handle, hosted) = all.swap_remove(i);
                over.push((handle, hosted));
            } else {
                i += 1;
            }
        }
    }
    drop(holding);
    if over.is_empty() {
        return over;
    }
    LINGERING.fetch_sub(over.len() as u64, Relaxed);
    with_registry(|r| {
        over.retain(|(handle, hosted)| {
            if r.lingering.get(handle).is_some_and(|(_, h)| Arc::ptr_eq(h, hosted))
                && r.lingering.remove(handle).is_some()
            {
                r.filter_dec(*handle);
            }
            // One made again since shows what the registry records for it:
            // another texture, or this one again (a slot freed and given to
            // another view of a texture still loaded, [`slot_freed`]).
            !r.by_handle.contains_key(handle)
        });
    });
    over
}

/// Whether the linger of the slot at `handle`, over by [`lingered`], is
/// still over: the slot is not held ([`hold`]), not held as freed
/// ([`freed_held`]), and shows no texture of the registry. [`lingered`]
/// decides with no making kept out, and the drain makes the slot null
/// later; asked again by that null under the lock every making holds over
/// its judgement (`crate::descriptor::host` `HostHeap::unmake_shown`), so a
/// hold begun or a making of a registry texture between the two keeps the
/// slot. Lock order: the registry's, then [`HELD`]'s, then [`FREED`]'s.
pub(crate) fn linger_over(handle: u64) -> bool {
    with_registry(|r| {
        !r.by_handle.contains_key(&handle)
            && !(hold_waiting_on() && r.creation_slots.contains_key(&handle))
            && !(HOLDING.load(Relaxed) > 0 && held().contains_key(&handle))
            && !(FREED_COUNT.load(Relaxed) > 0 && freed().contains_key(&handle))
    })
}

/// A making of the slot at `handle` off a bind found its record as the slot
/// was made (`crate::descriptor::host` `HostHeap::mirror`): the title wrote
/// back the view the slot shows, and a hold of the slot for another record
/// is over.
pub(crate) fn record_as_made(handle: u64) {
    if HOLDING.load(Relaxed) > 0
        && let Some(h) = held().remove(&handle)
    {
        HOLDING.fetch_sub(1, Relaxed);
        h.given_up(GAVE_UP_REVERTED);
    }
}

/// Number of title slots currently held by `crate::texevents` (0 means
/// `record_as_made` is a guaranteed no-op).
#[inline]
pub(crate) fn holding_count() -> u64 {
    HOLDING.load(Relaxed)
}

/// After the drain made the due slot at `handle` again: one still due was
/// not made (no shader-visible heap has the handle: every other making
/// ends the hold), and the hold is given up.
pub(crate) fn tried(handle: u64) {
    let mut held = held();
    if held.get(&handle).is_some_and(|h| h.due)
        && let Some(h) = held.remove(&handle)
    {
        HOLDING.fetch_sub(1, Relaxed);
        h.given_up(GAVE_UP_NOT_MADE);
    }
}

/// Diagnostics: the drain's makings of due slots took `us`.
pub(crate) fn flips_took(_us: u64) {
    add(FLIP_US, _us);
}

struct DisplacedUpload {
    _buffer: ID3D12Resource,
}
// SAFETY: D3D12 resources are free-threaded COM interfaces.
unsafe impl Send for DisplacedUpload {}

/// Deferred drops from releasing memory while an external lock (such as
/// `crate::pager`'s) is held. Call [`Self::reap`] after releasing those locks
/// so destructors and `crate::host::reap_now` run outside them.
#[must_use = "call reap() after releasing the caller's locks"]
#[derive(Default)]
pub struct UnmapReap {
    displaced: Vec<DisplacedUpload>,
    owners: Vec<Hosted>,
    upload_bytes: usize,
    owner_bytes: usize,
}

impl UnmapReap {
    /// Appends another deferred batch to this one.
    pub fn extend(&mut self, other: Self) {
        self.upload_bytes = self.upload_bytes.saturating_add(other.upload_bytes);
        self.owner_bytes = self.owner_bytes.saturating_add(other.owner_bytes);
        self.displaced.extend(other.displaced);
        self.owners.extend(other.owners);
    }

    /// Offloads the deferred drops to the bounded reaper (falling back to
    /// inline drops outside any caller lock).
    pub fn reap(self) {
        // These cuts were never submitted. A Hosted still performs normal
        // fence retirement on final drop. Offload both drops when the bounded
        // reaper has room, including on an idle card where retire drops inline.
        crate::host::reap_now(self.upload_bytes, self.displaced);
        crate::host::reap_now(self.owner_bytes, self.owners);
    }
}

/// The title gave the placed chunk `[start, start + len)` (window-B
/// address) back to the pager (`crate::streamed::released`).
pub(crate) fn released(start: usize, len: usize) {
    let (_, reap) = release(start as u64, len as u64, RELEASES);
    reap.reap();
}

/// GPU memory `[at, at + len)` of the streaming allocator's arena went
/// back (`crate::pager`: a release of GPU chunks, or the mip code's unmap).
/// Called with the allocator's lock held: this takes the lock of the
/// staged views' entries, then two locks of its own, and does not drop
/// displaced uploads or sole-owner textures inline. Call
/// [`UnmapReap::reap`] after releasing the allocator's locks.
pub fn unmapped(at: usize, len: usize) -> UnmapReap {
    let (_, reap) = release(at as u64, len as u64, UNMAPS);
    reap
}

/// The title is giving the view slot at `handle` back to its pool of
/// single views (`crate::descriptor` `view_slot_freeing`, before the free):
/// it is no texture's slot from here on. The pool gives out the slot freed
/// last, with no frame count, so
/// the record written there next is as a rule another texture's, and while
/// the title streams often one of the same description: compared with what
/// the slot showed ([`same_texture`], [`same_but_place`]) it would pass for
/// that texture at another residency. So the slot shows nothing of the
/// registry from here on, its record is no longer its own, and a hold of it
/// ([`hold`]) is over.
///
/// The title waits for no GPU work at the free itself: a streamed
/// resource's slots go once the streamer's keep-alive has run out, the
/// frames that drew it finished; a material's parameter change and the mip
/// record3 release free one with frames in flight, whose lists pick the
/// slot by an index in their data, some of them recorded after the free.
/// The console's slot names the old memory
/// for them until it is written again. So a slot that showed a texture of
/// the registry, or a released one, keeps showing it ([`freed_held`]) while
/// `crate::slotfree` keeps the slot from the title's pool, which it does
/// until those lists have run; it ends the hold just before it gives the
/// slot back ([`slot_returning`]). Where `desc_view_pool_free` is not
/// detoured this is never called.
pub(crate) fn slot_freed(handle: u64) {
    let began = crate::host::started();
    let frame = crate::frame::current();
    let showed = with_registry(|r| {
        r.written.remove(&handle);
        let lingering = r.lingering.get(&handle).map(|(_, hosted)| hosted.clone());
        let shows = r.by_handle.get(&handle).and_then(|s| {
            let slots = r.by_address.get(&s.address)?;
            slots.iter().find(|(h, _)| *h == handle).map(|(_, hosted)| hosted.clone())
        });
        r.forget_slot(handle);
        // (One released before is with the drain or lingers already.)
        if let Some(hosted) = &shows {
            with_queue(|q| q.unbind.push((handle, hosted.clone())));
        }
        let showed = shows.or(lingering);
        // Under the registry's lock: a making judges the slot under it too.
        let mut freed = freed();
        if freed.contains_key(&handle) {
            // Freed again while held back from the pool: the title freed
            // it twice (must be 0).
            add(FREED_RENEWED, 1);
        } else if let Some(hosted) = &showed {
            freed.insert(handle, Freed { began, frame, showed: hosted.clone() });
            FREED_COUNT.fetch_add(1, Relaxed);
            add(FREED_BEGUN, 1);
        }
        showed.is_some()
    });
    if showed {
        add(FREED_SHOWING, 1);
    }
    if HOLDING.load(Relaxed) > 0
        && let Some(h) = held().remove(&handle)
    {
        HOLDING.fetch_sub(1, Relaxed);
        h.given_up(GAVE_UP_OTHER_VIEW);
        add(FREED_HELD, 1);
    }
}

/// `crate::slotfree` is about to give the slot at `handle` back to the
/// title's pool: the lists that may pick it by an index from before the
/// free have run. A hold of it ([`slot_freed`]) ends, and its host slot is
/// made from its record, which names no view (null), before the texture it
/// showed is let go. After the push the pool may give the slot to a view on
/// any thread, whose making finds no hold and is made as from nothing.
/// Guard keeping a returning freed slot's held texture alive until the host
/// slot has been nulled ([`take_freed_hold`]).
pub(crate) struct FreedHold(#[allow(dead_code)] Freed);

/// Ends the registry hold on a returning freed slot at `handle` without
/// mirroring yet, returning the dropped texture guard so the caller can null
/// the host slot before dropping it.
pub(crate) fn take_freed_hold(handle: u64) -> Option<FreedHold> {
    if FREED_COUNT.load(Relaxed) == 0 {
        return None;
    }
    let f = freed().remove(&handle)?;
    FREED_COUNT.fetch_sub(1, Relaxed);
    add(FREED_ENDED, 1);
    #[cfg(feature = "diagnostics")]
    {
        let subs = crate::host::started().saturating_sub(f.began);
        let frames = crate::frame::current().saturating_sub(f.frame);
        add(FREED_SUBMISSIONS, subs);
        add(FREED_FRAMES, frames);
        FREED_MOST[0].fetch_max(subs, Relaxed);
        FREED_MOST[1].fetch_max(frames, Relaxed);
    }
    Some(FreedHold(f))
}

pub(crate) fn slot_returning(handle: u64) {
    let Some(f) = take_freed_hold(handle) else { return };
    crate::descriptor::mirror_now(handle);
    drop(f);
}

/// A title slot the title freed ([`slot_freed`]) while it showed a texture
/// of the registry or a released one: its host slot keeps showing that
/// texture ([`freed_held`]) until `crate::slotfree` gives the slot back to
/// the title's pool ([`slot_returning`]).
struct Freed {
    /// Submissions started and the frame at the free.
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    began: u64,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    frame: u64,
    /// The texture the slot shows, kept alive while it does.
    #[allow(dead_code)]
    showed: Arc<Hosted>,
}

/// By title slot. Lock order: the registry's lock, and [`HELD`]'s and
/// [`LINGER`]'s, before this one; none of the layer's is taken under it.
static FREED: Mutex<BTreeMap<u64, Freed>> = Mutex::new(BTreeMap::new());
/// How many [`FREED`] has: with none, a making does not take its lock.
static FREED_COUNT: AtomicU64 = AtomicU64::new(0);
/// Diagnostics, since the last line: the most submissions and frames a
/// freed slot was held for.
#[cfg(feature = "diagnostics")]
static FREED_MOST: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

fn freed() -> std::sync::MutexGuard<'static, BTreeMap<u64, Freed>> {
    FREED.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether the host slot of the title slot at `handle` keeps showing what
/// it showed when the title freed the slot ([`slot_freed`]), instead of
/// being made from the record there now, naming `view` (none: no view, as
/// after the free). Asked by every making that would change the slot,
/// before anything else is judged.
///
/// While the hold stands `crate::slotfree` keeps the slot from the title's
/// pool, so the record names no view and the slot is kept: lists that pick
/// it by an index from before the free may still run, and the console's
/// slot names the old memory for them. A view there would be the title's
/// write into a slot it freed (counted, must be 0): the hold ends and the
/// slot is made from it, as the console's slot shows it from the write on.
pub(crate) fn freed_held(handle: u64, view: Option<&View>, for_draw: bool) -> bool {
    if FREED_COUNT.load(Relaxed) == 0 {
        return false;
    }
    let mut all = freed();
    if !all.contains_key(&handle) {
        return false;
    }
    if view.is_some() {
        all.remove(&handle);
        FREED_COUNT.fetch_sub(1, Relaxed);
        add(FREED_WRITTEN, 1);
        return false;
    }
    if for_draw {
        add(FREED_BINDS, 1);
    }
    true
}

/// The mip handle `handle` was released (`crate::mips::release`): its
/// entry leaves, and the slots showing its texture show a released texture
/// from here on ([`linger`]).
pub(crate) fn handle_released(handle: u64) {
    // Called under `crate::mips`'s handles lock: drop inline instead of taking
    // the reaper lock beneath it; `release` still collects sole owners outside
    // `REGISTRY`.
    let (_, reap) = release(handle, 1, HANDLE_RELEASES);
    drop(reap);
}

/// A live streamed mip handle whose first texture is still being filled.
pub(crate) fn handle_created(handle: u64) {
    with_registry(|r| r.mip_creations.insert(handle, BTreeSet::new()));
}

/// The mip handle `handle` (`crate::mips`) shows `hosted`, of `shape`, of
/// description `key` from title level `first` on, from now on (its
/// exchange, queued behind the texture's copies under the ops queue's
/// lock). `hosted` may be the entry of other handles already, or one that
/// left the registry and is kept (`crate::mips`, the kept textures): it is
/// in the registry again.
///
/// What a making finds at the handle ([`find`], [`hold`]) is the entry's
/// texture. A storage worker exchanges at any time, a drain's among them:
/// after the drain took the queued ops (`Host::mips_send`) the new
/// texture's copies go ahead of the next submission's lists, not this one's,
/// and a slot this drain made of it (a record the events wrote, a slot made
/// again, a due flip) would be read by this submission's lists unfilled and
/// in the copy state, with no hold if it showed nothing or another texture.
/// So a texture no drain has sent ([`Hosted::set_sent`]) does not replace
/// the entry: it waits behind it ([`Registry`]'s `waiting`), and makings go
/// on showing the entry's texture, whose copies are ahead of every list
/// sent from here on, until the drain that sends the new texture's copies
/// makes it the entry ([`handle_sent`]) and then the slots that show the
/// handle again ([`slots_showing`]) under [`hold`], which keeps each on the
/// old texture until the new one's copy runs before every list that can
/// read it. A making on a bind or a copy shows the older texture too: the
/// slot it writes is read by every list that names it, those of a
/// submission in its drain among them.
///
/// A texture already sent (a kept one drained before) replaces the entry
/// at once, and those waiting before it are passed over; so does any
/// texture at a handle with no entry yet (its first: no older texture to
/// show; the records written before it are its creation view, null).
/// Either way a staged view of the handle is made again at its next use.
pub(crate) fn handle_shows(
    handle: u64,
    key: [u32; 14],
    first: u32,
    shape: Arc<Shape>,
    hosted: Arc<Hosted>,
    mip_id: Option<crate::mips::MipIdentity>,
) {
    let serial = SERIAL.fetch_add(1, Relaxed);
    let frame = crate::frame::current();
    let replaced = with_registry(|r| {
        let waits = hosted.sent.load(Relaxed) == 0
            && (r.entries.contains_key(&handle) || r.mip_creations.contains_key(&handle));
        hosted.enter();
        let entry = Entry {
            key,
            first,
            serial,
            kind: LEVELS,
            shape,
            hosted,
            last_write: Default::default(),
            mip_id,
            hash: None,
            frame,
            #[cfg(feature = "diagnostics")]
            chain: Default::default(),
        };
        if waits {
            r.waiting.entry(handle).or_default().push(entry);
            add(HANDLE_WAITED, 1);
            return false;
        }
        if let Some(old) = r.entries.insert(handle, entry) {
            old.hosted.leave();
        }
        if let Some(passed) = r.waiting.remove(&handle) {
            add(HANDLE_PASSED, passed.len() as u64);
            for e in passed {
                e.hosted.leave();
            }
        }
        true
    });
    if replaced {
        told(handle);
    }
}

/// A drain sent `hosted`'s copies ahead of its submission's lists
/// (`Host::mips_send`, after [`Hosted::set_sent`] and before it makes the
/// slots showing `handle` again): if it waits behind the handle's entry
/// ([`handle_shows`]), it is the entry from now on, and those that waited
/// before it, exchanged earlier and never shown, are passed over. One
/// that waits behind it stays, for the drain that sends it.
///
/// For the test of [`handle_sent_batch`], which every drain calls.
#[cfg(test)]
pub(crate) fn handle_sent(handle: u64, hosted: &Arc<Hosted>) {
    if with_registry(|r| sent_is_entry(r, handle, hosted)) {
        told(handle);
    }
}

/// [`handle_sent`] for each of `entries` in their order, under one take of
/// the registry's lock. The staged views of the handles whose entry changed
/// are told after it, with no lock held, as [`handle_sent`] tells one.
pub(crate) fn handle_sent_batch(entries: &[(u64, &Arc<Hosted>)]) {
    if entries.is_empty() {
        return;
    }
    let made: Vec<u64> = with_registry(|r| {
        entries.iter().filter(|(handle, hosted)| sent_is_entry(r, *handle, hosted)).map(|&(handle, _)| handle).collect()
    });
    for handle in made {
        told(handle);
    }
}

/// Creation views waiting on a mip handle's first publication that should
/// follow the current record's mirror path (`crate::descriptor::remake`).
static CREATION_MIRRORS: Mutex<BTreeSet<u64>> = Mutex::new(BTreeSet::new());
static CREATION_MIRRORS_COUNT: AtomicUsize = AtomicUsize::new(0);

/// [`handle_sent`] in the registry `r`: whether `handle`'s entry is another
/// from now on.
fn sent_is_entry(r: &mut Registry, handle: u64, hosted: &Arc<Hosted>) -> bool {
    let Some(waiting) = r.waiting.get_mut(&handle) else { return false };
    let Some(at) = waiting.iter().position(|e| Arc::ptr_eq(&e.hosted, hosted)) else { return false };
    let mut ahead: Vec<Entry> = waiting.drain(..=at).collect();
    if waiting.is_empty() {
        r.waiting.remove(&handle);
    }
    let Some(entry) = ahead.pop() else { return false };
    add(HANDLE_PASSED, ahead.len() as u64);
    for e in ahead {
        e.hosted.leave();
    }
    // A release takes the waiting entries too. With no entry, this
    // matching waiting texture is the handle's first publication.
    if let Some(old) = r.entries.insert(handle, entry) {
        old.hosted.leave();
    }
    add(HANDLE_SENT, 1);
    true
}

/// Whether `handle` is a mip creation view queued by [`slots_showing`] to be
/// mirrored rather than unconditionally remade (`crate::descriptor::remake`).
pub(crate) fn take_mip_creation_mirror(handle: u64) -> bool {
    if CREATION_MIRRORS_COUNT.load(Relaxed) == 0 {
        return false;
    }
    let mut set = CREATION_MIRRORS.lock().unwrap_or_else(|e| e.into_inner());
    let hit = set.remove(&handle);
    if hit {
        CREATION_MIRRORS_COUNT.store(set.len(), Relaxed);
    }
    hit
}

/// The title slots whose host slot currently shows a texture of the entry at
/// `address`.
fn shown_slots(address: u64) -> Vec<u64> {
    with_registry(|r| r.by_address.get(&address).map(|v| v.iter().map(|(h, _)| *h).collect()).unwrap_or_default())
}

/// Title slots showing this handle and creation views that first get a
/// texture at this drain. Creation views use the current record's mirror
/// path in case the title has rewritten the slot since the null mirror.
pub(crate) fn mip_slots_to_remake(handle: u64) -> (Vec<u64>, BTreeSet<u64>) {
    with_registry(|r| {
        let shown = r.by_address.get(&handle).map(|v| v.iter().map(|(h, _)| *h).collect()).unwrap_or_default();
        (shown, r.take_creation_slots(handle))
    })
}

/// The title slots whose host slot shows a texture of the entry at
/// `address` (a mip handle's, `crate::mips`), plus creation views awaiting
/// the handle's first publication (marked in [`CREATION_MIRRORS`] so
/// `crate::descriptor::remake` runs the current record's mirror path for them).
pub(crate) fn slots_showing(address: u64) -> Vec<u64> {
    let (mut shown, creation) = mip_slots_to_remake(address);
    if !creation.is_empty() {
        let mut mirrors = CREATION_MIRRORS.lock().unwrap_or_else(|e| e.into_inner());
        for slot in creation {
            mirrors.insert(slot);
            shown.push(slot);
        }
        CREATION_MIRRORS_COUNT.store(mirrors.len(), Relaxed);
    }
    shown
}

/// `len` bytes of the upload memory the registry's copies are cut from: the
/// buffer, the offset in it, where the CPU writes them (`crate::mips`).
/// Refused by the system it is waited for: the bytes are nowhere else once the
/// caller returns. `title`: on a thread of the title's.
pub(crate) fn upload_memory(len: u64, title: bool) -> Option<(ID3D12Resource, u64, *mut u8)> {
    #[cfg(test)]
    if FAIL_NEXT_UPLOAD.with(std::cell::Cell::take) {
        return None;
    }
    // The drains take the same lock.
    let _raised = crate::ceiling::raise();
    if !title && crate::perf_flags::upload_readers_share() {
        return upload_shared(len);
    }
    upload_then(len, Refused::Waits { title }, |_| true, |_, cut| cut)
}

/// The storage readers' own gate: they run below normal priority, and no
/// thread of the frame is to wait for one of them.
static READERS: crate::staging::UploadGate = crate::staging::UploadGate::new();
const READERS_GATE: &str = "texevents upload arenas, storage readers";

/// The longest a storage reader waits for arenas others make, all its waits
/// together; then it makes one itself. The system makes heaps one after
/// another, so whoever stops waiting for a slow one stands behind it all the
/// same, and all of them would ask at once again. (A heap made alone took 142 ms
/// at most, one in a burst 200.)
const READERS_WAIT_MOST: std::time::Duration = std::time::Duration::from_secs(1);

/// Since the last [`readers_share_line`]: arenas made for all, readers cut from
/// one another made, readers that went on alone, microseconds the second kind
/// took in all, the longest of them.
static READERS_SHARED: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// [`upload_memory`] for the storage readers with
/// `XIAOHU_UPLOAD_READERS_SHARE`: one of those that find the arena used up
/// makes the next, the others wait for it and are cut from it.
///
/// Why: at a load every reader finds the one arena full in the same moment.
/// Each then made an arena of its own and, with no upload heap kept, a heap of
/// 128 MiB under it; the system makes those one after another. Twelve readers:
/// 1.5 GiB, the last after 0.6 to 0.8 s, and eleven of the arenas were let go
/// unused. All they want then is at most twelve times [`OWN_UPLOAD`].
fn upload_shared(len: u64) -> Option<Cut> {
    let cut = || with_queue(|q| q.cut(len, None)).map(|(cut, _)| cut);
    match cut() {
        Ok(cut) => return Some(cut),
        Err(Want::Arena) => {
            let began = std::time::Instant::now();
            let made_here = std::cell::Cell::new(false);
            let got = one_for_all(
                &READERS,
                READERS_WAIT_MOST,
                || cut().ok(),
                || make_upload(Want::Arena),
                |made| {
                    ASKING.given();
                    made_here.set(true);
                    with_queue(|q| q.cut(len, Some(made))).ok()
                },
            );
            let [made, shared, alone, us, longest] = &READERS_SHARED;
            if made_here.get() {
                made.fetch_add(1, Relaxed);
            } else if got.is_some() {
                let took = began.elapsed().as_micros() as u64;
                shared.fetch_add(1, Relaxed);
                us.fetch_add(took, Relaxed);
                longest.fetch_max(took, Relaxed);
            } else {
                alone.fetch_add(1, Relaxed);
            }
            if got.is_some() {
                return got;
            }
        }
        Err(Want::Own(_)) => (),
    }
    // Refused, or waited long enough: asked again as without the switch, and
    // nobody waits behind that.
    upload_then(len, Refused::Waits { title: false }, |_| true, |_, cut| cut)
}

/// The rule of [`upload_shared`], with no lock held while a thread waits or
/// makes. `cut`: a part of what is there. One thread at a time asks the system
/// (`make`, once), puts it where the others find it (`install`: its own cut,
/// and what is let go after the others are woken) and wakes them; refused or
/// unwinding it wakes them too, and the next one asks. None: this thread was
/// refused, or waited for `most` and there is still no room.
/// (More readers than an arena has room for take turns again.)
fn one_for_all<C, M, S>(
    gate: &crate::staging::UploadGate,
    most: std::time::Duration,
    cut: impl Fn() -> Option<C>,
    make: impl FnOnce() -> Option<M>,
    install: impl FnOnce(M) -> Option<(C, S)>,
) -> Option<C> {
    use crate::staging::UploadTurn;
    let began = std::time::Instant::now();
    let ticket = loop {
        let turn = gate.turn_with(READERS_GATE, most.saturating_sub(began.elapsed()));
        // With the turn in hand too: another's may have come between the look
        // and the turn.
        if let Some(cut) = cut() {
            return Some(cut);
        }
        match turn {
            UploadTurn::Make(Some(ticket)) => break ticket,
            UploadTurn::Make(None) => return None,
            UploadTurn::Again => (),
        }
    };
    // Heaps made below normal priority took up to 618 ms, and all wait for
    // this one.
    let _raised = crate::ceiling::raise_to_be_waited_for();
    let (cut, spare) = install(make()?)?;
    drop(ticket);
    drop(spare);
    Some(cut)
}

fn format_readers_share([made, shared, alone, us, longest]: [u64; 5]) -> String {
    format!(
        "  storage readers' upload memory (XIAOHU_UPLOAD_READERS_SHARE): {made} arenas made for all, {shared} readers cut \
         from another's ({:.1} ms in all, the longest {:.1} ms), {alone} went on alone",
        us as f64 / 1000.0,
        longest as f64 / 1000.0
    )
}

/// One line in the 5-second report, only when a reader found the arena used up
/// since the last one with `XIAOHU_UPLOAD_READERS_SHARE` on.
pub(crate) fn readers_share_line() {
    if READERS_SHARED[..3].iter().all(|n| n.load(Relaxed) == 0) {
        return;
    }
    let now: [u64; 5] = std::array::from_fn(|n| READERS_SHARED[n].swap(0, Relaxed));
    tracing::info!("{}", format_readers_share(now));
}

#[cfg(test)]
mod readers_share_tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    const LONG: Duration = Duration::from_secs(60);

    fn part(room: &Mutex<usize>) -> Option<()> {
        let mut left = room.lock().unwrap();
        (*left > 0).then(|| *left -= 1)
    }

    #[test]
    fn twelve_readers_that_find_the_arena_full_make_only_as_many_as_they_fill() {
        // An arena holds four cuts, the maker's own among them.
        let gate = crate::staging::UploadGate::new();
        let (room, makes, served) = (Mutex::new(0usize), AtomicUsize::new(0), AtomicUsize::new(0));
        let together = std::sync::Barrier::new(12);
        std::thread::scope(|s| {
            for _ in 0..12 {
                s.spawn(|| {
                    together.wait();
                    let make = || {
                        makes.fetch_add(1, Relaxed);
                        std::thread::sleep(Duration::from_millis(5));
                        Some(())
                    };
                    let install = |()| {
                        *room.lock().unwrap() = 3;
                        Some(((), ()))
                    };
                    if one_for_all(&gate, LONG, || part(&room), make, install).is_some() {
                        served.fetch_add(1, Relaxed);
                    }
                });
            }
        });
        assert_eq!((makes.load(Relaxed), served.load(Relaxed)), (3, 12));
    }

    /// The maker fails, by a refusal or a panic, with another waiting for it:
    /// that one is woken and makes the arena.
    #[test]
    fn a_reader_behind_one_that_fails_makes_the_arena() {
        for panics in [false, true] {
            let gate = crate::staging::UploadGate::new();
            let room = Mutex::new(0usize);
            let (making, makes_now) = std::sync::mpsc::channel();
            std::thread::scope(|s| {
                let (gate, room) = (&gate, &room);
                let first = s.spawn(move || {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let make = || -> Option<()> {
                            making.send(()).unwrap();
                            assert!(gate.wait_until_waiting(1, LONG));
                            assert!(!panics, "on purpose");
                            None
                        };
                        one_for_all(gate, LONG, || part(room), make, |()| Some(((), ())))
                    }))
                });
                makes_now.recv().unwrap();
                let got = one_for_all(gate, LONG, || part(room), || Some(()), |()| Some(((), ())));
                assert!(got.is_some());
                match first.join().unwrap() {
                    Ok(got) => assert!(!panics && got.is_none(), "refused: it goes on alone"),
                    Err(_) => assert!(panics),
                }
            });
            assert_eq!(gate.timeouts(), 0, "woken, not timed out");
            assert!(gate.try_ticket(READERS_GATE).is_some(), "the turn is free again");
        }
    }

    #[test]
    fn a_reader_that_waited_long_enough_goes_on_alone() {
        let gate = crate::staging::UploadGate::new();
        let held = gate.try_ticket(READERS_GATE);
        assert!(held.is_some());
        let make = || -> Option<()> { panic!("another makes one") };
        let got = one_for_all(&gate, Duration::from_millis(5), || None::<()>, make, |()| Some(((), ())));
        assert!(got.is_none());
        assert_eq!(gate.timeouts(), 1);
    }

    #[test]
    fn the_report_says_who_made_and_who_waited() {
        assert_eq!(
            format_readers_share([1, 11, 0, 715_000, 66_400]),
            "  storage readers' upload memory (XIAOHU_UPLOAD_READERS_SHARE): 1 arenas made for all, 11 readers cut from \
             another's (715.0 ms in all, the longest 66.4 ms), 0 went on alone"
        );
    }
}

#[cfg(test)]
thread_local! {
    static FAIL_NEXT_UPLOAD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn fail_next_upload_for_test(complete_read: impl FnOnce()) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            FAIL_NEXT_UPLOAD.with(std::cell::Cell::take);
        }
    }

    assert!(!FAIL_NEXT_UPLOAD.with(|fail| fail.replace(true)));
    let _reset = Reset;
    complete_read();
    assert!(!FAIL_NEXT_UPLOAD.with(std::cell::Cell::get), "read did not attempt an upload");
}

/// The memory `[start, start + len)` holds no texture any more: the entries
/// starting there leave the registry, their queued uploads are dropped,
/// and the slots showing textures of the range show released textures from
/// here on ([`linger`], from the next drain). Returns the entries removed
/// and the deferred drops to reap outside the caller's locks.
fn release(start: u64, len: u64, why: usize) -> (u64, UnmapReap) {
    if len == 0 {
        return (0, UnmapReap::default());
    }
    add(why, 1);
    let end = start.saturating_add(len);
    // The staged views' entries of every view written of the range end,
    // whether or not the registry has an entry there.
    crate::descriptor::stage::left(start, end);
    let mut displaced = Vec::new();
    let mut removed = Vec::new();
    let mut owners = Vec::new();
    let mut upload_bytes = 0usize;
    let mut owner_bytes = 0usize;
    let gone = with_registry(|r| {
        if why == HANDLE_RELEASES {
            r.take_creation_slots(start);
            r.remove_waiting_into(start, &mut removed);
        }
        let gone: Vec<u64> = r.entries.range(start..end).map(|(a, _)| *a).collect();
        for a in &gone {
            r.remove_entry_into(*a, &mut removed);
            told(*a);
        }
        add(REMOVED, gone.len() as u64);
        if r.entries.range(..start).next_back().is_some_and(|(a, e)| e.shape.meets(*a, start, end)) {
            add(OVERLAP_LEFT, 1);
        }
        let mut unbind = Vec::new();
        let track_global = r.track_global;
        for (_, bindings) in r.by_address.extract_if(start..end, |_, _| true) {
            for (handle, hosted) in bindings {
                Registry::lingers(&mut r.by_handle, &mut r.lingering, track_global, handle, &hosted);
                unbind.push((handle, hosted));
            }
        }
        with_queue(|q| {
            // Before the memory goes: a read of it that has not ended is
            // thrown away (`read_late`), and none starts.
            let mut freed = 0;
            for p in q.uploads.iter().filter(|p| (start..end).contains(&p.late.address)) {
                let Some((bytes, old)) = drop_for_release(&p.late.state, &p.late.settled) else {
                    continue;
                };
                p.late.wake_deferred_once();
                freed += bytes;
                if let Bytes::Read(Some((buffer, _, _)), _) = old {
                    upload_bytes = upload_bytes.saturating_add(bytes as usize);
                    displaced.push(DisplacedUpload { _buffer: buffer });
                }
                add(DROPPED, 1);
            }
            q.bytes = q.bytes.saturating_sub(freed);
            q.unbind.extend(unbind);
        });
        gone.len() as u64
    });
    for arc in removed {
        // Atomically claim sole ownership after REGISTRY is released; shared
        // Arcs stay alive elsewhere and must not be charged to this batch.
        if let Some(hosted) = Arc::into_inner(arc) {
            owner_bytes = owner_bytes.saturating_add(hosted.bytes().unwrap_or(0) as usize);
            owners.push(hosted);
        }
    }
    (gone, UnmapReap { displaced, owners, upload_bytes, owner_bytes })
}

/// 64 KiB physical-page alias block size (`crate::titleviews`).
const ALIAS_BLOCK: usize = 64 << 10;

/// Computes deduplicated, coalesced `(start, len)` spans in title memory
/// affected by a write to `[at, at + len)`: the primary write range, its
/// streamed window-B alias (if any), and exact sub-page `(other + offset,
/// bytes)` spans for every other mapped view of each 64 KiB block touched by
/// `[at, at + len)` so unrelated textures sharing the rest of an aliased page
/// are untouched and window-A writes never double-queue window-B uploads.
fn ours_spans(
    at: usize,
    len: usize,
    streamed_alias: Option<usize>,
    mut aliases_of_block: impl FnMut(usize) -> Vec<usize>,
) -> Vec<(usize, usize)> {
    if len == 0 {
        return Vec::new();
    }
    let end = at.saturating_add(len);
    let primary_b = streamed_alias.filter(|&b| b != at);
    let mut raw: Vec<(usize, usize)> = Vec::with_capacity(2);
    raw.push((at, end));
    if let Some(b) = primary_b {
        raw.push((b, b.saturating_add(len)));
    }
    let covered = |s: usize, e: usize| -> bool {
        (s >= at && e <= end)
            || primary_b.is_some_and(|b| s >= b && e <= b.saturating_add(len))
    };
    let first_block = at / ALIAS_BLOCK;
    let last_block = end.div_ceil(ALIAS_BLOCK);
    for block in first_block..last_block {
        let page = block * ALIAS_BLOCK;
        let offset = at.saturating_sub(page);
        let bytes = end.saturating_sub(page).min(ALIAS_BLOCK).saturating_sub(offset);
        if bytes == 0 {
            continue;
        }
        for other in aliases_of_block(page) {
            if other == page {
                continue;
            }
            let alias_start = other.saturating_add(offset);
            let alias_end = alias_start.saturating_add(bytes);
            if !covered(alias_start, alias_end) {
                raw.push((alias_start, alias_end));
            }
        }
    }
    raw.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(raw.len());
    for (s, e) in raw {
        if s >= e {
            continue;
        }
        match merged.last_mut() {
            Some((prev_s, prev_len)) if s <= prev_s.saturating_add(*prev_len) => {
                let new_end = prev_s.saturating_add(*prev_len).max(e);
                *prev_len = new_end - *prev_s;
            }
            _ => merged.push((s, e - s)),
        }
    }
    merged
}

/// A write of the layer's own into title memory `[at, at + len)`
/// (`crate::watch::writing`): an entry whose range it meets is counted and
/// uploaded again at the next drain. `at` may be the pager's CPU window or
/// another mapped view of the same physical pages (`crate::titleviews`).
pub(crate) fn ours(at: usize, len: usize) {
    if len == 0 {
        return;
    }
    let spans = ours_spans(
        at,
        len,
        crate::streamed::alias(at),
        crate::titleviews::aliases_of_block,
    );
    if spans.is_empty() {
        return;
    }
    with_registry(|r| {
        let mut hits: Vec<(u64, u64, u64)> = Vec::new();
        for &(from, bytes) in &spans {
            let start = from as u64;
            let end = start.saturating_add(bytes as u64);
            for a in r.meeting(start, end) {
                hits.push((a, start, end));
            }
        }
        if hits.is_empty() {
            return;
        }
        // Deduplicate matched entry addresses so a texture spanning multiple
        // aliased views or 64 KiB blocks is queued once per write.
        hits.sort_unstable_by_key(|&(a, _, _)| a);
        hits.dedup_by_key(|h| h.0);
        with_queue(|q| {
            for (a, start, end) in hits {
                let Some(e) = r.entries.get_mut(&a) else { continue };
                add(OWN_WRITES, 1);
                // Followed until the entry has a later event or leaves.
                #[cfg(feature = "diagnostics")]
                follow(
                    OWN_WRITE,
                    (a, e.serial),
                    None,
                    crate::frame::current(),
                    format!("write {start:#x}+{:#x}", end - start),
                );
                #[cfg(not(feature = "diagnostics"))]
                let _ = (start, end);
                // Lock order: registry, queue, read state. A read still
                // waiting will see this write too. A reader that already
                // claimed it may have captured the previous bytes.
                if e.last_write.upgrade().is_some_and(|late| matches!(*late.state(), Bytes::Waiting)) {
                    continue;
                }
                e.hosted.queued.fetch_add(1, Relaxed);
                let late = Late::new(e.hosted.clone(), e.shape.clone(), a);
                e.last_write = Arc::downgrade(&late);
                q.uploads.push(Pending { late, frame: crate::frame::current() });
            }
        });
    });
}

/// Why the video write-back did nothing (`tex_bink_writeback_frame_planes`,
/// read by the front end's detour after the function ran).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoSkip {
    /// The player has no plane textures of its own (byte player+408 is not
    /// 0): it decodes nothing and no texture is drawn.
    NoTextures,
    /// The player is not playing (byte player+452 is not 9): no frame is
    /// decoded.
    NotPlaying,
    /// The set index (player+108) is past the sets a player has.
    SetIndex,
}

/// The write-back did nothing, and why (counted).
pub fn video_skipped(why: VideoSkip) {
    add(
        match why {
            VideoSkip::NoTextures => VIDEO_SKIP_NO_TEXTURES,
            VideoSkip::NotPlaying => VIDEO_SKIP_NOT_PLAYING,
            VideoSkip::SetIndex => VIDEO_SKIP_SET,
        },
        1,
    );
}

/// A full copy uses the unmodified host footprint, origin zero and no source box.
/// A partial copy must neither supersede nor be discarded by another copy.
pub(crate) struct ObjectCopy {
    pub(crate) subresource: u32,
    pub(crate) footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    full: bool,
    #[cfg(feature = "diagnostics")]
    rows: u32,
}

/// An upload into a title texture object's host copy, which the lists'
/// state tracking moves ([`take_objects`]).
pub(crate) struct ObjectUpload {
    pub(crate) host: Arc<crate::resource::HostTexture>,
    /// The upload memory, and per subresource the footprint of its bytes
    /// in it.
    pub(crate) buffer: ID3D12Resource,
    pub(crate) copies: Vec<ObjectCopy>,
}
// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for ObjectUpload {}

/// What last filled the host copies of the textures at an address.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
enum Fill {
    /// A host copy was made, filled from what the memory holds (what the
    /// texture's last event left there).
    #[default]
    Made,
    /// The last Unmap closing locks of which one may have written.
    Unmap,
    /// The video write-back of plane `plane` (Y, cR, cB, A, H) of set `set`.
    Video { plane: u32, set: u32 },
}

/// The texture memory at an address, by its window-B address: what its last
/// event read.
#[derive(Default)]
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
struct Filled {
    fill: Fill,
    /// Whether an event of the title's (an Unmap after a write, a video
    /// write-back) has filled the memory: only then does a host copy made
    /// later take its contents from it and count as fed.
    told: bool,
    /// The first title level the last event showed (0: all), and the pieces
    /// of the memory that hold its levels ([`runs`]; none: all `size`).
    from: u32,
    runs: Vec<(u64, u64)>,
    /// Events at the address so far.
    events: u64,
    /// The bytes the last event's textures take (the runs lie in them),
    /// the hash of the runs read (with the check), its frame, and the frame
    /// of the last check at a use.
    size: usize,
    hash: Option<blake3::Hash>,
    frame: u64,
    checked: u64,
}

/// How a title texture is detiled into its host copy: for the host copy it
/// was worked out for.
struct Fed {
    host: std::sync::Weak<crate::resource::HostTexture>,
    layout: xiaohu_formats::texture::Layout,
    /// By the first level uploaded (0: all).
    footprints: Vec<(u32, Arc<Footprints>)>,
}

/// A title texture's lock pairing: the frames of the Maps open (oldest
/// first; an Unmap closes the newest), and whether a lock among them may
/// have written.
#[derive(Default)]
struct Open {
    maps: Vec<u64>,
    written: bool,
    /// A lock among them stated a mode that may write (an Unmap with no
    /// mode is taken as a write for a texture the title fills only).
    stated: bool,
}

impl Open {
    /// Whether a Map open now is recent: not one kept by its title.
    fn recent(&self, frame: u64) -> bool {
        self.maps.last().is_some_and(|&f| f + KEPT_OPEN >= frame)
    }
}

/// Frames after which a Map still open is taken for one its title keeps
/// (a pointer kept for reading; not read in the title): an Unmap after a
/// write whose remaining open Maps are all older is then the event
/// although they stay open (counted).
const KEPT_OPEN: u64 = 2;

#[derive(Default)]
struct Objects {
    filled: BTreeMap<u64, Filled>,
    /// By resource.
    fed: crate::host::FastMap<usize, Fed>,
    /// By resource: Maps not yet closed by an Unmap.
    open: crate::host::FastMap<usize, Open>,
    /// Monotonic insertion sequence for the diagnostics-only video-set cache.
    last_set_sequence: u64,
    /// Diagnostic-only cache used to avoid counting the same video set repeatedly.
    last_set: crate::host::FastMap<usize, VideoSet>,
    /// With diagnostics: what is known of each title texture, by resource.
    #[cfg(feature = "diagnostics")]
    seen: crate::host::FastMap<usize, Seen>,
}


const MAX_VIDEO_SETS: usize = 64;

struct VideoSet {
    set: Option<u32>,
    sequence: u64,
}

impl Objects {
    /// Tracks the most recent set for the diagnostics-only VIDEO_SAME_SET counter.
    fn record_video_set(&mut self, player: usize, set: u32) -> bool {
        self.last_set_sequence = self.last_set_sequence.wrapping_add(1);
        let sequence = self.last_set_sequence;
        let entry = self
            .last_set
            .entry(player)
            .or_insert(VideoSet { set: None, sequence });
        let same = entry.set == Some(set);
        entry.set = Some(set);
        entry.sequence = sequence;
        if self.last_set.len() > MAX_VIDEO_SETS
            && let Some(oldest) = self
                .last_set
                .iter()
                .min_by_key(|(_, video)| video.sequence)
                .map(|(&key, _)| key)
        {
            self.last_set.remove(&oldest);
        }
        same
    }
}

static OBJECTS: Mutex<Option<Objects>> = Mutex::new(None);

fn with_objects<R>(f: impl FnOnce(&mut Objects) -> R) -> R {
    let mut g = OBJECTS.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(Objects::default))
}

/// Whether a host copy has ever been fed by an event: until then
/// [`serves`] answers without a lock.
static ANY_FED: AtomicBool = AtomicBool::new(false);

/// The lock mode `rage_tex_lock` +60 calls read (`tex_lock` never passes it
/// to Map).
const READ_LOCK: u8 = 1;

thread_local! {
    /// The mode of the lock `tex_unlock` is closing on this thread (0:
    /// none): the detour in `apps/xiaohu` `hooks.rs` leaves it for the
    /// Unmap the function makes.
    static UNLOCKING: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

/// The calling thread enters `tex_unlock` 0x144E8ABE0 with a lock of
/// `mode` (`rage_tex_lock` +60: 1 read, 2 write, 3 read-write, 4 discard,
/// 5 no-overwrite), or (`None`) has left it. The Unmap it makes takes the
/// mode ([`object_unmapped`]).
pub fn unlocking(mode: Option<u8>) {
    UNLOCKING.set(mode.unwrap_or(0));
}

/// What is known of a title texture (diagnostics: `crate::resource::describe_at`,
/// the check's names).
#[cfg(feature = "diagnostics")]
#[derive(Default)]
struct Seen {
    creation: Option<crate::resource::Creation>,
    /// The title's return chain at its creation.
    chain: [u64; crate::writers::DEPTH],
    maps: u64,
    /// Unmaps of a read lock, of a lock that may write, with no mode.
    unmaps: [u64; 3],
    /// Uploads at its events (its making included), and the frame of the
    /// last.
    fills: u64,
    filled: u64,
    /// The bytes of its last fill's read that were not there.
    missing: u64,
}

/// Diagnostics: a title texture as [`Seen`] has it.
#[cfg(feature = "diagnostics")]
pub(crate) fn seen(resource: crate::object::This) -> String {
    let frame = crate::frame::current();
    with_objects(|o| match o.seen.get(&(resource as usize)) {
        None => "nothing seen of it".into(),
        Some(s) => format!(
            "created {} (the title's return chain {}), maps {} ({} open), unmaps of a read lock {}, of a lock that \
             may write {}, with no lock mode {}, uploads at its events {} (the last {} frames ago)",
            s.creation.map_or("before the texture events", |c| c.name()),
            crate::writers::chain_text(&s.chain),
            s.maps,
            o.open.get(&(resource as usize)).map_or(0, |e| e.maps.len()),
            s.unmaps[0],
            s.unmaps[1],
            s.unmaps[2],
            s.fills,
            if s.fills > 0 { frame.saturating_sub(s.filled) } else { 0 },
        ),
    })
}

/// A title texture was created (`kind`); counted if the title fills it.
pub(crate) fn object_created(resource: crate::object::This, kind: crate::resource::Creation) {
    if crate::resource::title_fills(resource) {
        add(OBJECT_CREATED + kind.index(), 1);
    }
    // A new object of the title's at this memory: what an earlier object's
    // events said of the bytes there says nothing of this one's (seen in a run:
    // streamed textures created where another object had been filled by an
    // event were taken as filled at their making).
    if kind != crate::resource::Creation::PlacedView {
        if let Some((memory, _)) = crate::resource::texture_memory(resource) {
            with_objects(|o| {
                o.filled.remove(&(memory as u64));
            });
        }
    }
    #[cfg(feature = "diagnostics")]
    {
        let chain = crate::writers::title_chain();
        with_objects(|o| {
            o.seen.insert(resource as usize, Seen { creation: Some(kind), chain, ..Seen::default() });
        });
    }
}

/// The title released texture `resource`: what was kept for it goes.
pub(crate) fn object_released(resource: crate::object::This) {
    with_objects(|o| {
        let key = resource as usize;
        o.fed.remove(&key);
        o.open.remove(&key);
        #[cfg(feature = "diagnostics")]
        o.seen.remove(&key);
    });
}

/// A Map of texture `resource` gave the title its memory.
pub(crate) fn object_mapped(resource: crate::object::This) {
    let frame = crate::frame::current();
    with_objects(|o| {
        o.open.entry(resource as usize).or_default().maps.push(frame);
        #[cfg(feature = "diagnostics")]
        if let Some(s) = o.seen.get_mut(&(resource as usize)) {
            s.maps += 1;
        }
    });
}

/// The title unmapped texture `resource`. The last Unmap of the Maps open
/// on it, if one of their locks may have written (any mode but read; an
/// Unmap with no mode, one not made by `tex_unlock`, counts as a write for a
/// texture the title fills), is the event: the texture's memory goes up
/// whole into every host copy of a texture the title fills there (its own,
/// and for the title's object at an address those of the textures views
/// placed at its memory show), ahead of the next submission's lists. Neither
/// Map nor Unmap names what was written (the Scaleform path maps every level
/// as subresource 0), so the whole texture goes, never less than was
/// written. One the host writes or wrote goes into its own host copy if a
/// lock among them stated a mode that may write ([`lock_written`]); with no
/// mode stated it is not uploaded (counted).
pub(crate) fn object_unmapped(resource: crate::object::This) {
    let mode = UNLOCKING.get();
    let flagged = !crate::resource::title_fills(resource);
    let wrote = crate::texture::host_wrote(resource as usize);
    let host_side = flagged || wrote;
    add(UNMAPS_SEEN, 1);
    match mode {
        0 => add(UNMAP_NO_MODE + usize::from(host_side), 1),
        READ_LOCK => add(UNMAP_READ, 1),
        _ => {}
    }
    let written = mode != READ_LOCK;
    let stated = mode != 0 && mode != READ_LOCK;
    let frame = crate::frame::current();
    let last = with_objects(|o| {
        #[cfg(feature = "diagnostics")]
        if let Some(s) = o.seen.get_mut(&(resource as usize)) {
            s.unmaps[match mode {
                READ_LOCK => 0,
                0 => 2,
                _ => 1,
            }] += 1;
        }
        let key = resource as usize;
        match o.open.get_mut(&key) {
            // An Unmap with no Map seen: the last.
            None => Some((written, stated)),
            Some(e) => {
                e.maps.pop();
                e.written |= written;
                e.stated |= stated;
                let w = (e.written, e.stated);
                if e.maps.is_empty() {
                    o.open.remove(&key);
                    Some(w)
                } else if w.0 && !e.recent(frame) {
                    // The Maps left open are older than this one's: kept
                    // by their title (counted), not part of this write.
                    add(UNMAP_KEPT_OPEN, 1);
                    e.written = false;
                    e.stated = false;
                    Some(w)
                } else {
                    None
                }
            }
        }
    });
    let Some((written, stated)) = last else {
        add(UNMAP_NOT_LAST, 1);
        return;
    };
    if !written {
        return;
    }
    if host_side {
        add(UNMAP_HOST, 1);
        if stated {
            lock_written(resource, mode, flagged, wrote);
        }
        return;
    }
    if !crate::resource::evented(resource) {
        add(UNMAP_NOT_EVENTED, 1);
        return;
    }
    let Some((memory, desc)) = crate::resource::texture_memory(resource) else { return };
    add(UNMAPS_WRITTEN, 1);
    let address = memory as u64;
    let found = if crate::resource::addressed(resource) {
        crate::resource::textures_at(address)
    } else {
        vec![crate::resource::AtAddress::unpinned(resource, false, desc, crate::resource::host_copy_made(resource))]
    };
    if feed(address, found, Fill::Unmap, &UNMAP_COUNTS, 0) == 0 {
        add(UNMAP_NO_HOST, 1);
    }
}

/// The last Unmap of texture `resource` after a lock whose mode may write
/// (`mode`, the closing one's), of a texture whose contents are the host's
/// by its flags (`flagged`: target or unordered access) or because a host
/// copy or resolve wrote it (`wrote`). The lock is the title's statement
/// that the texture's memory holds its contents now, whoever wrote it
/// before: the memory goes up whole into the texture's own host copy, ahead
/// of the next submission's lists (`Host::object_send` moves the copy from
/// the state the queue leaves it in to the copy state and back), and from
/// now on a host copy made after such an event is filled from the memory
/// at its making (`crate::resource::follow_locks`). The texture stays the
/// host's otherwise: the host wrote it stays said (a copy into it recorded
/// before this Unmap and submitted after it lands after this upload, as on
/// the console).
///
/// What the layer cannot know: which bytes the lock wrote. Where a GPU
/// writer (a draw, dispatch or host copy) wrote bytes the CPU did not write
/// again, title memory does not hold them and the upload replaces them with
/// what the memory held. Counted with diagnostics as a list that recorded
/// the texture in a write state since its last such upload (a barrier into
/// a write state with no writer behind it counts too), the first named.
/// Depth and multisampled textures are left out
/// ([`crate::resource::lock_excluded`]).
fn lock_written(resource: crate::object::This, mode: u8, flagged: bool, wrote: bool) {
    let Some((memory, desc)) = crate::resource::texture_memory(resource) else { return };
    if let Some(why) = crate::resource::lock_excluded(resource) {
        add(LOCK_EXCLUDED, 1);
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Relaxed) < 16 {
            tracing::debug!(
                resource = ?resource,
                shape = %crate::resource::shape(resource),
                mode,
                "texture events: a lock wrote a {why} texture the host writes; not uploaded (left out by design)"
            );
        }
        return;
    }
    let first = crate::resource::follow_locks(resource);
    let address = memory as u64;
    // Recorded before the host copy is looked for: one made from here on is
    // filled from this memory at its making (`object_made`).
    with_objects(|o| {
        let p = o.filled.entry(address).or_default();
        p.fill = Fill::Unmap;
        p.told = true;
    });
    let host = crate::resource::host_copy_made(resource);
    if wrote {
        add(LOCK_OF_HOST_WROTE, 1);
    }
    #[cfg(feature = "diagnostics")]
    let list_wrote = host.as_ref().is_some_and(|h| h.take_list_write());
    #[cfg(not(feature = "diagnostics"))]
    let list_wrote = false;
    if first {
        static NAMED: AtomicU64 = AtomicU64::new(0);
        if NAMED.fetch_add(1, Relaxed) < 64 {
            #[cfg(feature = "diagnostics")]
            let seen = seen(resource);
            #[cfg(not(feature = "diagnostics"))]
            let seen = "(its creation chain: diagnostics builds)";
            tracing::debug!(
                resource = ?resource,
                at = format_args!("{address:#x}"),
                shape = %crate::resource::shape(resource),
                condition = match (flagged, wrote) {
                    (true, true) => "its flags (target or unordered access) and a host copy or resolve into it",
                    (true, false) => "its flags (target or unordered access)",
                    _ => "a host copy or resolve into it (host_wrote)",
                },
                mode,
                host_copy = %host.as_ref().map_or_else(
                    || "none yet (its making fills it)".to_string(),
                    |h| format!("made, in host layouts {:?}", h.layouts())
                ),
                seen = %seen,
                "texture events: the first lock that writes a texture the host writes or wrote: its lock writes go into \
                 its host copy from now on"
            );
        }
    }
    if list_wrote {
        add(LOCK_GPU_WROTE, 1);
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Relaxed) < 16 {
            tracing::warn!(
                resource = ?resource,
                shape = %crate::resource::shape(resource),
                host_wrote = wrote,
                mode,
                "texture events: a lock wrote a texture a list recorded in a write state since its last upload at a \
                 lock (or since its host copy was made): what a GPU writer left where the lock did not write is \
                 replaced by title memory's bytes"
            );
        }
    }
    let Some(host) = host else {
        add(LOCK_NO_HOST, 1);
        return;
    };
    let t = crate::resource::AtAddress::unpinned(resource, false, desc, Some(host));
    feed(address, vec![t], Fill::Unmap, &LOCK_COUNTS, 0);
}

/// The host copy `host` of texture `resource`, whose contents come from the
/// title's events, was just made (`crate::resource` `hosted`, under its
/// lock): it is filled whole from the texture's memory, which holds what
/// its last event left there, ahead of the next submission's lists, and is
/// fed from then on. One the host wrote is left to the host.
pub(crate) fn object_made(resource: crate::object::This, host: &Arc<crate::resource::HostTexture>) {
    if crate::texture::host_wrote(resource as usize) {
        add(MADE_HOST_WROTE, 1);
        return;
    }
    let Some((memory, desc)) = crate::resource::texture_memory(resource) else { return };
    // Until an event of the title's has filled this memory, its making says
    // nothing of when the bytes are complete (seen in a run: streamed textures
    // made for placed views were filled at making and changed some 70 frames
    // later with no event): the copy holds zeros until the first event.
    let Some(from) = with_objects(|o| o.filled.get(&(memory as u64)).filter(|p| p.told).map(|p| p.from)) else {
        return;
    };
    let kind = crate::resource::creation(resource);
    add(OBJECT_MADE + kind.index(), 1);
    let placed = kind == crate::resource::Creation::PlacedView;
    let t = crate::resource::AtAddress::unpinned(resource, placed, desc, Some(host.clone()));
    feed(memory as u64, vec![t], Fill::Made, &MADE_COUNTS, from);
}

/// Where one class of event counts its uploads: textures uploaded, their
/// bytes, and textures not uploaded, each two (by kind: a texture placed
/// views show, the title's own object).
/// `host_wrote`: whether a texture the host wrote is uploaded too (a
/// lock's write, [`lock_written`]) rather than left to the host.
struct Counts {
    textures: usize,
    bytes: usize,
    left: usize,
    host_wrote: bool,
}

const VIDEO_COUNTS: Counts =
    Counts { textures: VIDEO_TEXTURES, bytes: VIDEO_BYTES, left: VIDEO_LEFT, host_wrote: false };
const UNMAP_COUNTS: Counts =
    Counts { textures: UNMAP_TEXTURES, bytes: UNMAP_BYTES, left: UNMAP_LEFT, host_wrote: false };
const MADE_COUNTS: Counts = Counts { textures: MADE_TEXTURES, bytes: MADE_BYTES, left: MADE_LEFT, host_wrote: false };
const LOCK_COUNTS: Counts = Counts { textures: LOCK_TEXTURES, bytes: LOCK_BYTES, left: LOCK_LEFT, host_wrote: true };

/// The texture memory at `address` (window B) goes up whole, read once,
/// into the host copy of every texture of `found` (textures the title fills
/// whose memory starts there, each detiled in its own layout), ahead of the
/// next submission's lists ([`take_objects`]):
/// at the event, never deferred. Each host copy uploaded is fed from then
/// on ([`serves`]). Not uploaded (counted by kind): a texture with
/// no host copy (its making fills it), one the host wrote (unless `counts`
/// takes those: a lock's write), one with no
/// console layout, a texture made for placed views that does not take its
/// contents from this memory's events. No event is skipped as a repeat.
/// With `from` above 0 only the levels from `from` of each slice go, and
/// only their runs of the memory are read ([`runs`]; a texture whose slices
/// are not the title's goes whole). The textures uploaded.
///
/// A texture of `found` with no host copy and slots waiting for one
/// (`crate::descriptor` `WAITING`) gets its copy here, once the statement is
/// recorded and with no lock of the objects' held: its making fills it from
/// the statement ([`object_made`]) and notes it made, so the next submission
/// makes those slots and then sends the fill, both ahead of its lists.
fn feed(address: u64, found: Vec<crate::resource::AtAddress>, fill: Fill, counts: &'static Counts, from: u32) -> usize {
    let mut unmade = Vec::new();
    let uploaded = feed_made(address, found, fill, counts, from, &mut unmade);
    for resource in unmade {
        if crate::resource::host_copy_stated(resource) {
            #[cfg(feature = "diagnostics")]
            crate::descriptor::MAKINGS[crate::descriptor::COPY_AT_STATEMENT].fetch_add(1, Relaxed);
        }
    }
    uploaded
}

/// [`feed`] of the textures that have a host copy; `unmade` takes those that
/// have none.
fn feed_made(
    address: u64,
    found: Vec<crate::resource::AtAddress>,
    fill: Fill,
    counts: &'static Counts,
    from: u32,
    unmade: &mut Vec<crate::object::This>,
) -> usize {
    let fast = texevents_fast();
    let refused = if counts.host_wrote { Refused::Lost } else { Refused::Later };
    let mut jobs = Vec::with_capacity(found.len());
    for t in found {
        let kind = usize::from(!t.placed);
        let Some(host) = t.host else {
            add(counts.left + kind, 1);
            unmade.push(t.resource);
            continue;
        };
        if !counts.host_wrote && crate::texture::host_wrote(t.resource as usize)
            || t.placed && !crate::resource::evented(t.resource)
        {
            add(counts.left + kind, 1);
            continue;
        }
        let key = t.resource as usize;
        // Fast path for `from == 0` (Video, Unmap, full Made): fetch both layout
        // and mip-0 footprints in one `OBJECTS` lock instead of two.
        let (known_layout, mut cached_footprints) = if fast && from == 0 {
            with_objects(|o| {
                match o.fed.get(&key).filter(|f| std::ptr::eq(f.host.as_ptr(), Arc::as_ptr(&host))) {
                    Some(f) => {
                        let fp = f.footprints.iter().find(|(at, _)| *at == 0).map(|(_, fp)| fp.clone());
                        (Some(f.layout.clone()), fp)
                    }
                    None => (None, None),
                }
            })
        } else {
            let known = with_objects(|o| {
                o.fed.get(&key).filter(|f| std::ptr::eq(f.host.as_ptr(), Arc::as_ptr(&host))).map(|f| f.layout.clone())
            });
            (known, None)
        };
        let layout = known_layout.or_else(|| {
            let layout = crate::resource::texture_layout(&t.desc)?.planes.first()?.layout.clone();
            if layout.desc.swizzle.xor() {
                return None;
            }
            with_objects(|o| {
                o.fed.insert(key, Fed { host: Arc::downgrade(&host), layout: layout.clone(), footprints: Vec::new() })
            });
            Some(layout)
        });
        let Some(layout) = layout else {
            add(counts.left + kind, 1);
            continue;
        };
        if from >= layout.desc.mips {
            add(counts.left + kind, 1);
            continue;
        }
        // The levels from `from` of each slice, where its slices are the
        // title's; else all of it.
        let (first, job_runs) = if fast && from == 0 {
            (0, None)
        } else {
            match runs(&layout, from) {
                Some(r) => (from, Some(r)),
                None => (0, Some(vec![(0, layout.size)])),
            }
        };
        if cached_footprints.is_none() && !(fast && from == 0 && first == 0) {
            cached_footprints = with_objects(|o| {
                o.fed.get(&key).and_then(|f| f.footprints.iter().find(|(at, _)| *at == first).map(|(_, f)| f.clone()))
            });
        }
        let footprints = cached_footprints.or_else(|| {
            // SAFETY: a live resource.
            let f = Arc::new(footprints(&unsafe { host.texture.GetDesc() }, first, 0)?);
            with_objects(|o| {
                if let Some(fed) = o.fed.get_mut(&key) {
                    fed.footprints.push((first, f.clone()));
                }
            });
            Some(f)
        });
        let Some(footprints) = footprints else {
            add(counts.left + kind, 1);
            continue;
        };
        jobs.push((t.resource, kind, host, layout, footprints, job_runs));
    }
    if jobs.is_empty() {
        stated(address, fill, from);
        return 0;
    }
    let size = jobs.iter().map(|(_, _, _, layout, _, _)| layout.size as usize).max().unwrap_or(0);
    let single_full_run = [(0u64, size as u64)];
    let multi_runs: Option<Vec<(u64, u64)>> = if fast && jobs.len() == 1 && jobs[0].5.is_none() {
        None
    } else {
        Some(union(
            jobs.iter()
                .flat_map(|(_, _, _, layout, _, r)| {
                    if let Some(r) = r {
                        r.as_slice()
                    } else {
                        // Safe: slice of single full range handled below via fallback
                        let _ = layout;
                        &[]
                    }
                })
                .copied()
                .chain(
                    jobs.iter()
                        .filter(|j| j.5.is_none())
                        .map(|(_, _, _, layout, _, _)| (0u64, layout.size)),
                )
                .collect(),
        ))
    };
    let runs_slice: &[(u64, u64)] = multi_runs.as_deref().unwrap_or(&single_full_run);
    let mut again = None;
    let wanted: Vec<std::sync::Weak<crate::resource::HostTexture>> =
        if skip_same_eligible(fill, from, counts.host_wrote) && skip_same() && !check_on() {
            let hosts: Vec<_> = jobs.iter().map(|(_, _, host, ..)| host).collect();
            match look_again(address, size, &hosts) {
                Again::Same => return jobs.len(),
                Again::New(bytes, events) => again = Some((bytes, events)),
                Again::Not => {}
            }
            hosts.into_iter().map(Arc::downgrade).collect()
        } else {
            Vec::new()
        };
    let mut hash = None;
    let mut fed = Vec::with_capacity(jobs.len());
    let try_in_place = matches!(fill, Fill::Video { .. }) && video_read_in_place();
    let mut direct_done = false;
    let linear_2d_single = !check_on()
        && jobs.len() == 1
        && jobs[0].3.desc.swizzle == xiaohu_formats::texture::Swizzle::LINEAR
        && jobs[0].3.slices == 1
        && jobs[0].3.desc.dimension != xiaohu_formats::texture::Dimension::Tex3d;
    if again.is_none()
        && linear_2d_single
        && ((matches!(fill, Fill::Video { .. }) && video_direct_copy())
            || (matches!(fill, Fill::Unmap) && unmap_direct_copy()))
    {
        let (resource, kind, ref host, ref layout, ref f, _) = jobs[0];
        if let Some((buffer, offset, data)) = upload_then(f.total, refused, |_| true, |_, cut| cut) {
            let ok = if matches!(fill, Fill::Video { .. }) {
                direct_copy_linear_video(address, layout, data, &f.parts)
            } else {
                direct_copy_linear_unmap(address, layout, data, &f.parts)
            };
            if ok {
                let copies = f
                    .parts
                    .iter()
                    .zip(&f.subresources)
                    .map(|(p, &sub)| {
                        let mut footprint = p.footprint;
                        footprint.Offset += offset;
                        ObjectCopy {
                            subresource: sub,
                            footprint,
                            // GetCopyableFootprints for this host subresource, only relocated.
                            full: true,
                            #[cfg(feature = "diagnostics")]
                            rows: p.rows,
                        }
                    })
                    .collect();
                add(counts.textures + kind, 1);
                add(counts.bytes + kind, f.total);
                with_queue(|q| {
                    q.objects.push(ObjectUpload { host: host.clone(), buffer, copies }, &HAS_OBJECTS);
                });
                fed.push((resource, host.clone()));
                direct_done = true;
            }
        }
    }
    let _missing = if direct_done {
        0
    } else {
        let upload = |tiled: &[u8]| {
            if check_on() {
                hash = Some(hash_runs(tiled, runs_slice));
            }
            for (resource, kind, host, layout, f, _) in jobs {
                // A host copy fed already that misses an event keeps the last
                // one's contents: counted apart.
                let Some((buffer, offset, data)) = upload_then(f.total, refused, |_| true, |_, cut| cut) else {
                    add(if host.fed() { EVENT_LOST } else { counts.left + kind }, 1);
                    if refused == Refused::Later {
                        owe_object(OwedObject {
                            resource: resource as usize,
                            host: Arc::downgrade(&host),
                            address,
                            placed: kind == 0,
                            fill,
                            counts,
                            from,
                        });
                    }
                    continue;
                };
                if !crate::texture::detile_into(&layout, &tiled[..layout.size as usize], data, &f.parts) {
                    add(NOT_DETILED, 1);
                    if host.fed() {
                        add(EVENT_LOST, 1);
                    }
                    continue;
                }
                let copies = f
                    .parts
                    .iter()
                    .zip(&f.subresources)
                    .map(|(p, &sub)| {
                        let mut footprint = p.footprint;
                        footprint.Offset += offset;
                        ObjectCopy {
                            subresource: sub,
                            footprint,
                            // GetCopyableFootprints for this host subresource, only relocated.
                            full: true,
                            #[cfg(feature = "diagnostics")]
                            rows: p.rows,
                        }
                    })
                    .collect();
                add(counts.textures + kind, 1);
                add(counts.bytes + kind, f.total);
                // Queued before the host copy is said fed: a list that finds it
                // fed is submitted after this upload's drain.
                with_queue(|q| {
                    q.objects.push(ObjectUpload { host: host.clone(), buffer, copies }, &HAS_OBJECTS);
                });
                fed.push((resource, host));
            }
        };
        // What goes up is what is kept to compare the next statement with.
        if let Some((bytes, _)) = &again {
            upload(bytes);
            0
        } else {
            let ((), missing) = with_runs_opt(address, size, runs_slice, Reader::Object, try_in_place, upload);
            missing
        }
    };
    let uploaded = fed.len();
    if uploaded == 0 {
        if again.is_some() {
            KEPT_FILLS.lock().unwrap_or_else(|e| e.into_inner()).forget(address);
        }
        stated(address, fill, from);
        return 0;
    }
    for (_resource, host) in fed {
        if !host.feed() {
            ANY_FED.store(true, Relaxed);
        }
        #[cfg(feature = "diagnostics")]
        {
            let frame = crate::frame::current();
            with_objects(|o| {
                if let Some(s) = o.seen.get_mut(&(_resource as usize)) {
                    s.fills += 1;
                    s.filled = frame;
                    s.missing = _missing;
                }
            });
        }
    }
    let frame = crate::frame::current();
    let events = with_objects(|o| {
        let p = o.filled.entry(address).or_default();
        p.fill = fill;
        p.told |= !matches!(fill, Fill::Made);
        p.from = from;
        #[cfg(feature = "diagnostics")]
        {
            p.runs = multi_runs.unwrap_or_else(|| single_full_run.to_vec());
        }
        #[cfg(not(feature = "diagnostics"))]
        if !fast {
            p.runs = multi_runs.unwrap_or_else(|| single_full_run.to_vec());
        }
        p.events += 1;
        p.size = size;
        p.hash = hash;
        p.frame = frame;
        p.checked = 0;
        p.events
    });
    if let Some((bytes, before)) = again {
        let mut kept = KEPT_FILLS.lock().unwrap_or_else(|e| e.into_inner());
        // A copy that missed its upload does not hold the bytes, and another writer's event beside this one may have
        // gone up after it: nothing is kept then, and the next statement goes up.
        if uploaded == wanted.len() && events == before + 1 {
            kept.keep(address, KeptFill { bytes, hosts: wanted, events, frame });
        } else {
            kept.forget(address);
        }
    }
    uploaded
}

/// The bytes of an event ([`feed`]) that found no upload memory for the host
/// copy `host` of `resource`: fed again ahead of a later submission's lists
/// ([`feed_owed`]). Not a lock's ([`Counts`] `host_wrote`): the card writes
/// those textures too, and late bytes could go over newer ones.
struct OwedObject {
    resource: usize,
    host: std::sync::Weak<crate::resource::HostTexture>,
    address: u64,
    placed: bool,
    fill: Fill,
    counts: &'static Counts,
    from: u32,
}

/// A leaf lock.
static OWED_OBJECTS: Mutex<Vec<OwedObject>> = Mutex::new(Vec::new());
/// Whether there are any.
static ANY_OWED: AtomicBool = AtomicBool::new(false);

/// Notes `o` in `owed`, once a host copy: the last event's, from the lowest
/// level any of them brought.
fn owe_in(owed: &mut Vec<OwedObject>, mut o: OwedObject) {
    if let Some(same) = owed.iter_mut().find(|x| x.address == o.address && x.host.ptr_eq(&o.host)) {
        o.from = o.from.min(same.from);
        *same = o;
    } else {
        owed.push(o);
    }
}

fn owe_object(o: OwedObject) {
    owe_in(&mut OWED_OBJECTS.lock().unwrap_or_else(|e| e.into_inner()), o);
    // Release: pairs with the Acquire load in `feed_owed`.
    ANY_OWED.store(true, Release);
}

/// Feeds what is owed ([`OwedObject`]) from title memory as it is now, unless
/// the system refused memory a moment ago. Called by a submission, whose lists
/// its uploads go ahead of, with none of this module's locks held.
fn feed_owed() {
    if !ANY_OWED.load(Acquire) || !ASKING.due(crate::host::now_ms()) {
        return;
    }
    let owed = {
        let mut owed = OWED_OBJECTS.lock().unwrap_or_else(|e| e.into_inner());
        ANY_OWED.store(false, Release);
        std::mem::take(&mut *owed)
    };
    for o in owed {
        if !ASKING.due(crate::host::now_ms()) {
            owe_object(o);
            continue;
        }
        // The title may have released it since, and made another there.
        let Some(pin) = crate::resource::held_texture(o.resource) else { continue };
        let this = pin.get();
        let Some(host) = crate::resource::host_copy_made(this).filter(|h| std::ptr::eq(Arc::as_ptr(h), o.host.as_ptr()))
        else {
            continue;
        };
        let Some((memory, desc)) = crate::resource::texture_memory(this) else { continue };
        if memory as u64 != o.address {
            continue;
        }
        let t = crate::resource::AtAddress::unpinned(this, o.placed, desc, Some(host));
        feed_made(o.address, vec![t], o.fill, o.counts, o.from, &mut Vec::new());
    }
}

#[cfg(test)]
#[test]
fn an_objects_bytes_are_owed_once_from_the_lowest_level() {
    let owed_for = |address, from| OwedObject {
        resource: 8,
        host: std::sync::Weak::new(),
        address,
        placed: false,
        fill: Fill::Unmap,
        counts: &UNMAP_COUNTS,
        from,
    };
    let mut owed = Vec::new();
    for (address, from) in [(0x1000, 2), (0x2000, 0), (0x1000, 3), (0x1000, 1)] {
        owe_in(&mut owed, owed_for(address, from));
    }
    assert_eq!(owed.iter().map(|o| (o.address, o.from)).collect::<Vec<_>>(), [(0x1000, 1), (0x2000, 0)]);
}

/// Whether an event of the title's has said the memory of texture object
/// `resource` written ([`Filled`] `told`): a host copy made from here on is
/// filled from it ([`object_made`]).
pub(crate) fn object_told(resource: crate::object::This) -> bool {
    crate::resource::texture_memory(resource)
        .is_some_and(|(memory, _)| with_objects(|o| o.filled.get(&(memory as u64)).is_some_and(|p| p.told)))
}

/// An event of the title's (`fill`, from level `from`) said the memory at
/// `address` written and no texture there was uploaded (none has a host
/// copy yet, or none could take it). The statement stands whoever heard it:
/// a host copy made from here on is filled from this memory at its making
/// ([`object_made`]), as after an event that uploaded. A texture the title
/// makes, locks, fills and unlocks before its first use is such a one.
/// Nothing is read, so the check has no hash of this event.
fn stated(address: u64, fill: Fill, from: u32) {
    if matches!(fill, Fill::Made) {
        return;
    }
    let frame = crate::frame::current();
    with_objects(|o| {
        let p = o.filled.entry(address).or_default();
        p.fill = fill;
        p.told = true;
        p.from = from;
        p.runs.clear();
        p.events += 1;
        p.size = 0;
        p.hash = None;
        p.frame = frame;
        p.checked = 0;
    });
}

/// The video player wrote back the set `set` of `player`
/// (`tex_bink_writeback_frame_planes` 0x14532F140, at the end of
/// `tex_bink_decode_frame` after the decode was waited for): `planes` are
/// its present planes, (index in the set, pointer in window A). Each plane
/// is read whole at its window-B address, where the title created its
/// texture, and detiled into upload memory for every title texture there
/// that has a host copy (the title's own object, and the textures placed
/// views of its memory show); the copies go ahead of the next submission's
/// lists ([`take_objects`]). No event is skipped as a repeat.
///
/// `movie`: the player's movie and the number of its picture, for
/// `XIAOHU_VIDEO_HELD_PICTURE` ([`held_pictures_on`]).
pub fn video_written(
    windows: crate::streamed::Windows,
    player: usize,
    set: u32,
    movie: Option<(usize, u32)>,
    planes: &[(u32, usize)],
) {
    let _zone = xiaohu_tracy::zone!("texture events: video planes written back");
    #[cfg(feature = "diagnostics")]
    let began = std::time::Instant::now();
    add(VIDEO_WRITEBACKS, 1);
    if with_objects(|o| o.record_video_set(player, set)) {
        add(VIDEO_SAME_SET, 1);
    }
    let watched = movie.filter(|_| held_pictures_on() && !planes.is_empty() && !check_on()).map(|movie| {
        let addresses: Vec<u64> = planes.iter().map(|&(_, at)| windows.bound(at) as u64).collect();
        (movie, addresses)
    });
    if let Some((movie, addresses)) = &watched
        && picture_still_held(player, *movie, set, addresses)
    {
        return;
    }
    let before = watched.as_ref().map(|(_, addresses)| events_at(addresses));
    let mut whole = true;
    for &(plane, at) in planes {
        let address = windows.bound(at) as u64;
        whole &= video_plane(address, at, plane, set);
    }
    if let (true, Some((movie, addresses)), Some(before)) = (whole, &watched, &before) {
        keep_picture(player, *movie, set, addresses, before);
    }
    #[cfg(feature = "diagnostics")]
    add(VIDEO_US, began.elapsed().as_micros() as u64);
}

/// One plane of [`video_written`], at window-B `address` (window-A `at`).
/// Whether every texture there took it.
fn video_plane(address: u64, at: usize, plane: u32, set: u32) -> bool {
    let found = crate::resource::textures_at(address);
    if found.is_empty() {
        add(VIDEO_NO_TEXTURE, 1);
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Relaxed) < 16 {
            tracing::warn!(
                window_b = format_args!("{address:#x}"),
                window_a = format_args!("{at:#x}"),
                plane,
                set,
                object_at_window_a = !crate::resource::textures_at(at as u64).is_empty(),
                "texture events: a video plane written back with no texture the title fills at its address"
            );
        }
        return false;
    }
    let textures = found.len();
    let uploaded = feed(address, found, Fill::Video { plane, set }, &VIDEO_COUNTS, 0);
    if uploaded > 0 {
        add(VIDEO_PLANES, 1);
    }
    uploaded == textures
}

/// Whether `resource`'s host copy gets its contents at the title's events
/// (it is fed: [`feed`]), asked at a use (`crate::texture::used`).
/// Counted, and with the check its memory is compared, once a frame, with
/// its hash at the address's last event.
#[cfg(feature = "diagnostics")]
pub(crate) fn serves(resource: crate::object::This) -> bool {
    if !ANY_FED.load(Relaxed) || !crate::resource::host_copy_made(resource).is_some_and(|h| h.fed()) {
        return false;
    }
    add(SERVED, 1);
    if check_on() {
        fed_check(resource);
    }
    true
}

/// Fed textures found changed after their event at a use, since the start:
/// video planes, other texture objects.
#[cfg(feature = "diagnostics")]
static CHANGED_ALL: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The check at a use of a fed texture: its memory now against its hash at
/// the address's last event, at most once a frame per address. A
/// difference is a write after the event with no event after it, as seen
/// by a list recorded now: counted once per change, the first 16 of each
/// kind named. A texture with a Map open is not looked at (counted): its
/// event, the Unmap, is still to come. Of textures other than video planes
/// at most `OBJECT_BYTES` are hashed a frame (the rest counted).
#[cfg(feature = "diagnostics")]
fn fed_check(resource: crate::object::This) {
    const OBJECT_BYTES: u64 = 64 << 20;
    static FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
    static SPENT: AtomicU64 = AtomicU64::new(0);
    let Some((memory, _)) = crate::resource::texture_memory(resource) else { return };
    let address = memory as u64;
    let frame = crate::frame::current();
    if FRAME.swap(frame, Relaxed) != frame {
        SPENT.store(0, Relaxed);
    }
    let Some((size, runs, hash, events, fill)) = with_objects(|o| {
        if o.open.get(&(resource as usize)).is_some_and(|e| e.recent(frame)) {
            add(CHECK_MAPPED, 1);
            return None;
        }
        let p = o.filled.get_mut(&address)?;
        if p.checked == frame {
            return None;
        }
        let video = matches!(p.fill, Fill::Video { .. });
        if !video && SPENT.load(Relaxed) + p.size as u64 > OBJECT_BYTES {
            add(CHECK_OVER, 1);
            return None;
        }
        p.checked = frame;
        let runs = if p.runs.is_empty() { vec![(0, p.size as u64)] } else { p.runs.clone() };
        Some((p.size, runs, p.hash?, p.events, p.fill))
    }) else {
        return;
    };
    let video = matches!(fill, Fill::Video { .. });
    if !video {
        SPENT.fetch_add(size as u64, Relaxed);
    }
    let began = std::time::Instant::now();
    let (now, _) = with_runs(address, size, &runs, Reader::Check, |b| hash_runs(b, &runs));
    add(CHECK_BYTES, runs.iter().map(|r| r.1).sum());
    add(if video { VIDEO_CHECKED } else { OBJECT_CHECKED }, 1);
    if now != hash {
        // Counted once per change: the hash now stands for the event's.
        let since = with_objects(|o| {
            let p = o.filled.get_mut(&address)?;
            (p.events == events).then(|| {
                p.hash = Some(now);
                frame.saturating_sub(p.frame)
            })
        });
        if let Some(since) = since {
            add(if video { VIDEO_CHANGED } else { OBJECT_CHANGED }, 1);
            CHANGED_ALL[usize::from(!video)].fetch_add(1, Relaxed);
            static SAID: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
            if SAID[usize::from(!video)].fetch_add(1, Relaxed) < 16 {
                match fill {
                    Fill::Video { plane, set } => tracing::warn!(
                        address = format_args!("{address:#x}"),
                        size,
                        plane,
                        set,
                        frames_since_event = since,
                        "texture events: a video plane changed after its event (its bytes at a use differ from those \
                         its last write-back uploaded, and no write-back came since)"
                    ),
                    _ => tracing::warn!(
                        address = format_args!("{address:#x}"),
                        size,
                        event = ?fill,
                        frames_since_event = since,
                        texture = %crate::resource::describe_at(address, Some(resource)),
                        "texture events: a texture object changed after its event (its bytes at a use differ from \
                         those its last event uploaded, and no event came since: a writer with no event)"
                    ),
                }
            }
        }
    }
    add(CHECK_US, began.elapsed().as_micros() as u64);
}

// Keep even empty uploads for layout tracking and buffer retirement. Each
// upload lists distinct subresources (one footprint per mip and slice).
fn discard_superseded<'a, T: 'a>(
    uploads: impl DoubleEndedIterator<Item = (&'a Arc<T>, &'a mut Vec<ObjectCopy>)>,
) {
    thread_local! {
        static SEEN: std::cell::RefCell<std::collections::HashSet<(usize, u32)>> = Default::default();
    }
    SEEN.with_borrow_mut(|seen| {
        seen.clear();
        for (host, copies) in uploads.rev() {
            let key = Arc::as_ptr(host) as usize;
            copies.retain(|copy| {
                if !copy.full || seen.insert((key, copy.subresource)) {
                    return true;
                }
                #[cfg(feature = "diagnostics")]
                {
                    add(SUPERSEDED_COPIES, 1);
                    add(
                        SUPERSEDED_BYTES,
                        crate::texture::part_slice_bytes(&copy.footprint, copy.rows).unwrap_or(0),
                    );
                }
                false
            });
        }
    });
}

/// The uploads into title texture objects' host copies that wait (`Host::
/// object_send`, ahead of the submission's lists: their copy takes each
/// texture from the layouts the lists submitted so far left it in and
/// back). With none waiting, as for most submissions, the queue's lock is not taken.
pub(crate) fn take_objects() -> Vec<ObjectUpload> {
    feed_owed();
    if !HAS_OBJECTS.waiting() {
        return Vec::new();
    }
    let mut uploads = with_queue(|q| q.objects.take(&HAS_OBJECTS));
    if uploads.len() > 1 {
        discard_superseded(uploads.iter_mut().map(|u| (&u.host, &mut u.copies)));
    }
    uploads
}

/// An upload a drain records.
pub(crate) struct Upload {
    pub(crate) hosted: Arc<Hosted>,
    /// The upload memory, offset of its bytes, the shape that lays them out,
    /// and the leading subresource part count to copy (`<= parts.len()`);
    /// none: no copy.
    from: Option<(ID3D12Resource, u64, Arc<Shape>, usize)>,
}
// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Upload {}

impl Upload {
    /// The upload memory it copies from, to hold until its submission
    /// finished.
    pub(crate) fn buffer(&self) -> Option<ID3D12Resource> {
        self.from.as_ref().map(|(buffer, _, _, _)| buffer.clone())
    }

    /// Its bytes from `from` on are at `to` of `card` now: the buffer they were
    /// in, to hold until its submission finished. `None`: it copies from there still.
    pub(crate) fn moved(&mut self, card: &ID3D12Resource, from: u64, to: u64) -> Option<ID3D12Resource> {
        let (buffer, offset, _, _) = self.from.as_mut()?;
        *offset = (*offset + to).checked_sub(from)?;
        Some(std::mem::replace(buffer, card.clone()))
    }

    /// The upload buffer, and per subresource of the host texture the
    /// footprint of its bytes in it.
    pub(crate) fn copies(&self) -> Option<(&ID3D12Resource, Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>)> {
        let (buffer, offset, shape, part_count) = self.from.as_ref()?;
        let f = shape.footprints.get()?.as_ref()?;
        let copies = f
            .parts
            .iter()
            .take(*part_count)
            .zip(&f.subresources)
            .map(|(p, &sub)| {
                let mut footprint = p.footprint;
                footprint.Offset += offset;
                (sub, footprint)
            })
            .collect();
        Some((buffer, copies))
    }
}

/// What a submission puts ahead of its lists ([`take`]).
pub(crate) struct Drained {
    /// Slots showing that texture, whose memory the title released: made
    /// null, if they still show it, once the lists sent by then have
    /// finished ([`linger`]).
    pub(crate) unbind: Vec<(u64, Arc<Hosted>)>,
    pub(crate) uploads: Vec<Upload>,
    pub(crate) mirrors: Vec<u64>,
}

/// Takes from `mirrors` the slots whose own record (`written`, [`Registry`]'s)
/// views a texture placed at one of the sorted `addresses`.
fn take_written(written: &BTreeMap<u64, u64>, mirrors: &mut Vec<u64>, addresses: &[u64]) -> Vec<u64> {
    mirrors
        .extract_if(.., |handle| {
            written
                .get(handle)
                .and_then(|&key| crate::descriptor::placed_address(key as u32, (key >> 32) as u32))
                .is_some_and(|address| addresses.binary_search(&address).is_ok())
        })
        .collect()
}

/// Whether a drain has nothing to do for an upload of `hosted` that brings no
/// bytes ([`take`]):
/// - A drain has sent the texture before: it is in the state its slots read
///   it in, and would only be moved out of it and back.
/// - Its memory was released before anything needed the texture: it is not
///   made, and nothing but this upload holds it, so no slot, view or list can
///   show it and none ever will. It would be placed on the card to be let go
///   at once.
///
/// Any other is moved to that state by the drain: an entry's, whose slots are
/// made of it later, and one that is made or held elsewhere, which a slot may
/// show.
fn nothing_to_send(hosted: &Arc<Hosted>) -> bool {
    if hosted.ready() {
        return hosted.sent.load(Relaxed) != 0;
    }
    // (`left` was set under the registry's lock, before the release marked the
    // upload under the lock its state was just read under.)
    hosted.left.load(Relaxed) && !hosted.settled() && Arc::strong_count(hosted) == 1
}

/// Uploads left out for [`nothing_to_send`]: of textures sent before, and of
/// textures never made.
static NOT_SENT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

fn note_not_sent(made: bool) {
    NOT_SENT[usize::from(!made)].fetch_add(1, Relaxed);
    let [sent_before, never_made] = [&NOT_SENT[0], &NOT_SENT[1]].map(|n| n.load(Relaxed));
    if (sent_before + never_made).is_power_of_two() {
        tracing::info!(
            never_made,
            sent_before,
            "texture events: uploads without bytes left out, so far (XIAOHU_TEX_SKIP_IDLE)"
        );
    }
}

/// Early off-thread kick for `XIAOHU_UPLOAD_PREP_OFFTHREAD`: called at the
/// start of `Host::submit` so any `Bytes::Waiting` texture events begin
/// reading and detiling on `xiaohu-upload-prep-*` workers while the submit
/// thread runs `ask_once`, `run_deferred`, `preludes`, and `mips_send`.
pub(crate) fn kick_unread_offthread() {
    if !crate::upload_prep::enabled() {
        return;
    }
    let waiting: Vec<Arc<Late>> = match QUEUE.try_lock() {
        Ok(g) => match g.as_ref() {
            Some(q) if !q.uploads.is_empty() => q
                .uploads
                .iter()
                .filter(|p| matches!(*p.late.state(), Bytes::Waiting))
                .map(|p| p.late.clone())
                .collect(),
            _ => return,
        },
        Err(_) => return,
    };
    if waiting.is_empty() {
        return;
    }
    let jobs: Vec<crate::upload_prep::Job> = waiting
        .into_iter()
        .map(|late| {
            Box::new(move || {
                let _ = read_late(&late, true);
            }) as crate::upload_prep::Job
        })
        .collect();
    crate::upload_prep::kick(crate::upload_prep::Kind::TexEarlyKick, jobs);
}

/// What waits for the submission about to start (`Host::texture_send`):
/// the uploads in event order, those that waited without bytes read and
/// detiled now. None if nothing waits.
pub(crate) fn take() -> Option<Drained> {
    static DRAIN_ID: AtomicU64 = AtomicU64::new(1);
    let number = DRAIN_ID.fetch_add(1, Relaxed);
    let _zone = xiaohu_tracy::zone!("texture events: take for a submission");
    #[cfg(feature = "diagnostics")]
    {
        static FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
        let frame = crate::frame::current();
        if FRAME.swap(frame, Relaxed) != frame {
            settle(frame);
            check(frame);
            mips::frame();
        }
    }
    #[cfg(feature = "diagnostics")]
    let began = std::time::Instant::now();
    // Every upload that waits has its bytes before it leaves the queue,
    // where a release of its memory still finds it: the drain reads those
    // the texture thread has not reached, and waits for the one it is in.
    // One whose host texture cannot be made yet is left for a later drain: to
    // wait for it here would hold the submission for as long as that takes.
    if filled_on() {
        filled_watch();
    }
    let Ready { pending, mut mirrors, mut remakes, unbind, mut later } = loop {
        let unread = with_queue(|q| q.unread(number));
        if !unread.is_empty() {
            let _drain = xiaohu_tracy::zone!("texture events: take drain", "{}", unread.len());
            if crate::upload_prep::enabled() {
                let jobs: Vec<crate::upload_prep::Job> = unread
                    .into_iter()
                    .map(|late| {
                        Box::new(move || {
                            if read_late(&late, true) {
                                late.left_by.store(number, Release);
                            }
                        }) as crate::upload_prep::Job
                    })
                    .collect();
                crate::upload_prep::run_blocking(crate::upload_prep::Kind::TexDrain, jobs);
            } else {
                for late in &unread {
                    if read_late(late, true) {
                        late.left_by.store(number, Release);
                    }
                }
            }
        }
        match with_queue(|q| q.take_read(number)) {
            Taken::Unread => {}
            Taken::Nothing => return None,
            Taken::Drain(ready) => break ready,
        }
    };
    if !later.is_empty() {
        later.sort_unstable();
        later.dedup();
        // Their slots wait with them. Made now, a slot would read null with
        // nothing to make it again, or show the texture, should it be made in
        // this very moment, to lists sent ahead of its copy.
        let (wait_mirrors, wait_remakes) = with_registry(|r| {
            (
                take_written(&r.written, &mut mirrors, &later),
                take_written(&r.written, &mut remakes, &later),
            )
        });
        if !wait_mirrors.is_empty() || !wait_remakes.is_empty() {
            with_queue(|q| {
                q.mirrors.extend(wait_mirrors);
                q.remakes.extend(wait_remakes);
            });
        }
    }
    if !remakes.is_empty() {
        let mut pending_remakes = FILLED_REMAKES.lock().unwrap_or_else(|e| e.into_inner());
        for handle in remakes {
            pending_remakes.insert(handle);
            mirrors.push(handle);
        }
        FILLED_REMAKES_COUNT.store(pending_remakes.len(), Relaxed);
    }
    add(DRAINS, 1);
    let mut uploads = Vec::with_capacity(pending.len());
    #[cfg(feature = "diagnostics")]
    let now = crate::frame::current();
    for p in pending {
        let late = p.late;
        late.hosted.queued.fetch_sub(1, Relaxed);
        #[cfg(feature = "diagnostics")]
        waited(now.saturating_sub(p.frame), late.hosted.ready());
        let from = match std::mem::replace(&mut *late.state(), Bytes::Dropped) {
            Bytes::Skipped => {
                late.wake_deferred_once();
                continue;
            }
            Bytes::Read(Some((buffer, offset, part_count)), _) => {
                add(COPIES, part_count as u64);
                Some((buffer, offset, late.shape.clone(), part_count))
            }
            _ => None,
        };
        late.wake_deferred_once();
        if from.is_none() && crate::perf_flags::tex_skip_idle() && nothing_to_send(&late.hosted) {
            note_not_sent(late.hosted.ready());
            continue;
        }
        uploads.push(Upload { hosted: late.hosted.clone(), from });
    }
    #[cfg(feature = "diagnostics")]
    {
        let drain_ns = elapsed_ns(began);
        add(DRAIN_US, drain_ns / 1_000);
        record_drain_ns(drain_ns);
    }
    if uploads.is_empty() && unbind.is_empty() && mirrors.is_empty() {
        return None;
    }
    Some(Drained { unbind, uploads, mirrors })
}

/// The nanoseconds since `began`, for the drains' totals ([`DrainStats`]):
/// whole microseconds would count a sub-microsecond drain as nothing.
#[cfg(feature = "diagnostics")]
pub(crate) fn elapsed_ns(began: std::time::Instant) -> u64 {
    u64::try_from(began.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

/// Adds `ns` nanoseconds of drain work ahead of a submission
/// (`Host::mips_send`, [`take`], `Host::texture_drain`) to the totals.
#[cfg(feature = "diagnostics")]
pub(crate) fn record_drain_ns(ns: u64) {
    DRAIN.drain_ns.fetch_add(ns, Relaxed);
}

/// Counts one submission that had drain work ahead of its lists
/// (`Host::mips_send`, [`take`] or both), in diagnostics builds.
#[cfg(feature = "diagnostics")]
pub(crate) fn record_drain_submission() {
    DRAIN.drains.fetch_add(1, Relaxed);
}

/// What the drains (`Host::mips_send`, [`take`], `Host::texture_drain`) did
/// ahead of submissions since the start: the thread that submits waits for
/// all of it. A reader keeps the totals it last printed and prints
/// [`DrainStats::since`] them. Drain totals are collected only in diagnostics
/// builds; non-diagnostics builds compile these counters and reports out.
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DrainStats {
    /// Submissions that had drain work ahead of them (diagnostics builds).
    pub(crate) drains: u64,
    /// Nanoseconds in `mips_send`, [`take`] (with the uploads it read and
    /// detiled itself) and `texture_drain` (diagnostics builds).
    pub(crate) drain_ns: u64,
    /// Host textures a texture-event drain ([`take`], `texture_drain`) was
    /// the first to need, and so made ([`Maker::Drain`]).
    pub(crate) made: u64,
    /// Host textures the mip handles' copies were the first to need
    /// ([`Maker::Handles`]): those not made ahead.
    pub(crate) made_handles: u64,
    /// Host textures the mip handles' thread made ahead of the drain that
    /// sends their copies ([`Maker::Ahead`]).
    pub(crate) made_ahead: u64,
    /// Textures left to the drain because the thread's queue had no place
    /// for them (`crate::mips::ahead_no_place`), and because the host had
    /// no memory for the make ahead.
    pub(crate) ahead_no_place: u64,
    pub(crate) ahead_no_memory: u64,
}

#[cfg(feature = "diagnostics")]
impl DrainStats {
    /// What was done after `earlier`, a snapshot of the same totals: a
    /// total read lower than the snapshot (none goes down) counts as 0.
    pub(crate) fn since(self, earlier: DrainStats) -> DrainStats {
        DrainStats {
            drains: self.drains.saturating_sub(earlier.drains),
            drain_ns: self.drain_ns.saturating_sub(earlier.drain_ns),
            made: self.made.saturating_sub(earlier.made),
            made_handles: self.made_handles.saturating_sub(earlier.made_handles),
            made_ahead: self.made_ahead.saturating_sub(earlier.made_ahead),
            ahead_no_place: self.ahead_no_place.saturating_sub(earlier.ahead_no_place),
            ahead_no_memory: self.ahead_no_memory.saturating_sub(earlier.ahead_no_memory),
        }
    }
}

/// [`DrainStats`]' counts, on a cache line of their own: written by the
/// thread that submits, once a drain, in diagnostics builds.
#[repr(align(64))]
#[cfg(feature = "diagnostics")]
struct DrainCounts {
    drains: AtomicU64,
    drain_ns: AtomicU64,
}

#[cfg(feature = "diagnostics")]
static DRAIN: DrainCounts = DrainCounts { drains: AtomicU64::new(0), drain_ns: AtomicU64::new(0) };

/// The drains' totals since the start ([`DrainStats`]).
#[cfg(feature = "diagnostics")]
pub(crate) fn drain_totals() -> DrainStats {
    DrainStats {
        drains: DRAIN.drains.load(Relaxed),
        drain_ns: DRAIN.drain_ns.load(Relaxed),
        made: MADE_BY[Maker::Drain as usize].load(Relaxed),
        made_handles: MADE_BY[Maker::Handles as usize].load(Relaxed),
        made_ahead: made_ahead_count(),
        ahead_no_place: crate::mips::ahead_no_place(),
        ahead_no_memory: ahead_failed(),
    }
}

/// The host state of the registry's textures after a drain.
pub(crate) fn shader_read() -> D3D12_RESOURCE_STATES {
    SHADER_READ
}

/// Diagnostics builds check: the bytes of every entry are hashed at its
/// upload and again, round robin, at the first drain of each frame.
const fn check_on() -> bool {
    cfg!(feature = "diagnostics")
}

/// The check's part of a frame: up to `CHECK_BYTES_A_FRAME` of entries'
/// bytes hashed again, each compared with its hash at its upload. A change
/// is followed ([`follow`]): a later event at the entry's address settles
/// it (a creation view written before its bytes, which the swap-in's view
/// supersedes); one with none is a class with no event.
#[cfg(feature = "diagnostics")]
fn check(frame: u64) {
    let _zone = xiaohu_tracy::zone!("texture events: check");
    const CHECK_BYTES_A_FRAME: usize = 64 << 20;
    if !check_on() {
        return;
    }
    let batch: Vec<(u64, Arc<Shape>, blake3::Hash, u64)> = with_registry(|r| {
        let mut batch = Vec::new();
        let mut sum = 0;
        let cursor = r.cursor;
        let mut last = None;
        for (&a, e) in r.entries.range(cursor..).chain(r.entries.range(..cursor)) {
            if sum >= CHECK_BYTES_A_FRAME {
                break;
            }
            last = Some(a);
            if let Some(hash) = e.hash {
                sum += e.shape.size;
                batch.push((a, e.shape.clone(), hash, e.serial));
            }
        }
        r.cursor = last.map_or(0, |a| a + 1);
        batch
    });
    let began = std::time::Instant::now();
    for (address, shape, hash, serial) in batch {
        let (now, _) = with_runs(address, shape.size, &shape.runs, Reader::Check, |b| hash_runs(b, &shape.runs));
        add(CHECK_BYTES, shape.runs.iter().map(|r| r.1).sum());
        if now == hash {
            continue;
        }
        with_registry(|r| {
            if let Some(e) = r.entries.get_mut(&address)
                && e.serial == serial
            {
                e.hash = Some(now);
                let seen = format!("changed {} frames after its event", frame.saturating_sub(e.frame));
                follow(CHANGED, (address, serial), None, frame, seen);
            }
        });
    }
    add(CHECK_US, began.elapsed().as_micros() as u64);
}

/// What an entry is doubted for: its bytes changed after its event (the
/// check), an event named memory it holds, a write of ours landed in it,
/// the levels it shows were not all there at its read.
#[cfg(feature = "diagnostics")]
const CHANGED: usize = 0;
#[cfg(feature = "diagnostics")]
const OVERLAP: usize = 1;
#[cfg(feature = "diagnostics")]
const OWN_WRITE: usize = 2;
#[cfg(feature = "diagnostics")]
const NOT_THERE: usize = 3;
#[cfg(feature = "diagnostics")]
const DOUBTS: usize = 4;

/// Frames a doubt is followed before it is said to stand: no later event
/// came at the entry's address (or, for an overlap, at either entry's).
#[cfg(feature = "diagnostics")]
const WAIT: u64 = 120;

/// A doubt about an entry (address, the number of its event), and for an
/// overlap the other entry; the frame it was found in and what was seen.
#[cfg(feature = "diagnostics")]
struct Doubt {
    kind: usize,
    entry: (u64, u64),
    other: Option<(u64, u64)>,
    found: u64,
    seen: String,
}

#[cfg(feature = "diagnostics")]
type DoubtKey = (usize, (u64, u64), Option<(u64, u64)>);

#[cfg(feature = "diagnostics")]
#[derive(Default)]
struct Doubts {
    open: Vec<Doubt>,
    /// Open doubts and the most recent standing ones.
    known: std::collections::HashSet<DoubtKey>,
    standing: VecDeque<DoubtKey>,
}

#[cfg(feature = "diagnostics")]
impl Doubts {
    fn stood(&mut self, key: DoubtKey) {
        if self.standing.len() == OPEN_BOUND {
            let oldest = self.standing.pop_front().unwrap();
            self.known.remove(&oldest);
        }
        self.standing.push_back(key);
    }
}

#[cfg(all(test, feature = "diagnostics"))]
#[test]
fn standing_doubts_have_a_bound_separate_from_open_ones() {
    let mut d = Doubts::default();
    let open = (OWN_WRITE, (1, 0), None);
    d.known.insert(open);
    for serial in 1..=OPEN_BOUND as u64 + 1 {
        let key = (OWN_WRITE, (1, serial), None);
        assert!(d.known.insert(key));
        d.stood(key);
        assert!(!d.known.insert(key));
    }
    assert_eq!(d.known.len(), OPEN_BOUND + 1);
    assert!(!d.known.contains(&(OWN_WRITE, (1, 1), None)));
    assert!(!d.known.insert(open));
}

#[cfg(feature = "diagnostics")]
static DOUBTED: Mutex<Option<Doubts>> = Mutex::new(None);

/// Since the start, per kind of doubt: found, settled by a later event at
/// the address, settled by the entry leaving (a release), standing after
/// [`WAIT`] frames, not followed (over the bound); the most frames a
/// settled one took.
#[cfg(feature = "diagnostics")]
static FOLLOWED: [[AtomicU64; 7]; DOUBTS] = [const { [const { AtomicU64::new(0) }; 7] }; DOUBTS];
#[cfg(feature = "diagnostics")]
const FOUND: usize = 0;
#[cfg(feature = "diagnostics")]
const SUPERSEDED: usize = 1;
#[cfg(feature = "diagnostics")]
const LEFT: usize = 2;
#[cfg(feature = "diagnostics")]
const STANDING: usize = 3;
#[cfg(feature = "diagnostics")]
const UNFOLLOWED: usize = 4;
#[cfg(feature = "diagnostics")]
const LONGEST: usize = 5;
/// The frames the settled ones took, summed.
#[cfg(feature = "diagnostics")]
const TOOK: usize = 6;

/// Doubts followed at once, at most.
#[cfg(feature = "diagnostics")]
const OPEN_BOUND: usize = 1 << 16;

/// Follows a doubt about `entry` (and `other`) found in `frame`. Called
/// with the registry's lock held.
#[cfg(feature = "diagnostics")]
fn follow(kind: usize, entry: (u64, u64), other: Option<(u64, u64)>, found: u64, seen: String) {
    let mut d = DOUBTED.lock().unwrap_or_else(|e| e.into_inner());
    let d = d.get_or_insert_with(Doubts::default);
    if !d.known.insert((kind, entry, other)) {
        return;
    }
    FOLLOWED[kind][FOUND].fetch_add(1, Relaxed);
    if d.open.len() >= OPEN_BOUND {
        d.known.remove(&(kind, entry, other));
        FOLLOWED[kind][UNFOLLOWED].fetch_add(1, Relaxed);
        return;
    }
    d.open.push(Doubt { kind, entry, other, found, seen });
}

/// How an entry stands against a doubt about its event `serial`: still
/// that event's (`None`), or settled: by a later event at its address
/// (true), by leaving the registry (false).
#[cfg(feature = "diagnostics")]
fn settled(r: &Registry, (address, serial): (u64, u64)) -> Option<bool> {
    match r.entries.get(&address) {
        Some(e) if e.serial == serial => None,
        Some(_) => Some(true),
        None => Some(false),
    }
}

/// An entry as a log line says it.
#[cfg(feature = "diagnostics")]
fn described(r: &Registry, address: u64, frame: u64) -> String {
    const KINDS: [&str; 4] = ["new address", "same address other levels", "same address another texture", "same texture again"];
    match r.entries.get(&address) {
        Some(e) => format!(
            "{address:#x}+{:#x} (read {:#x}) first level {} of {}, by a {} event {} frames ago (the title's return \
             chain {}), description {:x?}",
            e.shape.len,
            e.shape.size,
            e.first,
            e.shape.layout.desc.mips,
            KINDS[e.kind],
            frame.saturating_sub(e.frame),
            crate::writers::chain_text(&e.chain),
            e.key,
        ),
        None => format!("{address:#x} (no entry)"),
    }
}

/// Settles the doubts a later event or a release answered, and says the
/// first that stood for [`WAIT`] frames.
#[cfg(feature = "diagnostics")]
fn settle(frame: u64) {
    let _zone = xiaohu_tracy::zone!("texture events: settle");
    const SAID_BOUND: u64 = 32;
    static SAID: [AtomicU64; DOUBTS] = [const { AtomicU64::new(0) }; DOUBTS];
    let open = {
        let mut d = DOUBTED.lock().unwrap_or_else(|e| e.into_inner());
        match d.as_mut() {
            Some(d) if !d.open.is_empty() => std::mem::take(&mut d.open),
            _ => return,
        }
    };
    with_registry(|r| {
        let mut kept = Vec::with_capacity(open.len());
        let mut done = Vec::new();
        let mut standing = Vec::new();
        for doubt in open {
            let answer = match doubt.other {
                // An overlap stands while both entries are there and their
                // ranges meet, whatever events came at their addresses (the
                // same view written again leaves it as it was).
                Some(other) if doubt.kind == OVERLAP => {
                    let range = |a: u64| r.entries.get(&a).map(|e| (a, a + e.shape.len.max(1)));
                    match (range(doubt.entry.0), range(other.0)) {
                        (Some(a), Some(b)) => (a.1 <= b.0 || b.1 <= a.0).then_some(true),
                        _ => Some(false),
                    }
                }
                _ => settled(r, doubt.entry),
            };
            let took = frame.saturating_sub(doubt.found);
            let count = &FOLLOWED[doubt.kind];
            match answer {
                Some(superseded) => {
                    count[if superseded { SUPERSEDED } else { LEFT }].fetch_add(1, Relaxed);
                    count[LONGEST].fetch_max(took, Relaxed);
                    count[TOOK].fetch_add(took, Relaxed);
                    done.push((doubt.kind, doubt.entry, doubt.other));
                }
                None if took >= WAIT => {
                    standing.push((doubt.kind, doubt.entry, doubt.other));
                    count[STANDING].fetch_add(1, Relaxed);
                    if SAID[doubt.kind].fetch_add(1, Relaxed) < SAID_BOUND {
                        let what = [
                            "an entry's bytes changed after its event and no later event came at its address (a class \
                             with no event)",
                            "an event named memory an entry of another start holds and neither has had a later event \
                             or left (a release with no event, or shown ranges that overlap)",
                            "a write of ours landed in an entry's range and it has had no later event (a level shown \
                             before its bytes, or a release with no event)",
                            "the levels an entry shows were not all there at its read and it has had no later event \
                             or release (zeros shown where the bytes were missing)",
                        ][doubt.kind];
                        tracing::warn!(
                            entry = %described(r, doubt.entry.0, frame),
                            other = %doubt.other.map_or(String::new(), |(a, _)| described(r, a, frame)),
                            seen = %doubt.seen,
                            frames_since_found = took,
                            "texture events: {what}, {WAIT} frames on"
                        );
                    }
                }
                None => kept.push(doubt),
            }
        }
        let mut d = DOUBTED.lock().unwrap_or_else(|e| e.into_inner());
        let d = d.get_or_insert_with(Doubts::default);
        for key in done {
            d.known.remove(&key);
        }
        for key in standing {
            d.stood(key);
        }
        // (Found during the settling: after the ones kept.)
        kept.append(&mut d.open);
        d.open = kept;
    });
}

// Per-frame counts (diagnostics builds).
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
mod at {
    /// Four, by [`super::NEW`] and the others.
    pub(super) const EVENTS: usize = 0;
    pub(super) const LEFT_HOST_WRITTEN: usize = 4;
    pub(super) const LEFT_CREATED: usize = 5;
    pub(super) const NO_LAYOUT: usize = 6;
    pub(super) const REFUSED: usize = 7;
    pub(super) const BYTES_AT_EVENT: usize = 8;
    pub(super) const BYTES_AT_DRAIN: usize = 9;
    pub(super) const DEFERRED: usize = 10;
    /// Reads of an entry (at its event or the drain) with bytes of its
    /// shown levels not there, and those bytes.
    pub(super) const MISSING_READS: usize = 11;
    pub(super) const NOT_DETILED: usize = 12;
    pub(super) const DRAINS: usize = 13;
    pub(super) const COPIES: usize = 14;
    pub(super) const NO_TEXTURE_OTHER: usize = 15;
    pub(super) const NO_TEXTURE_NONE: usize = 16;
    pub(super) const CLAMPED: usize = 17;
    pub(super) const OVERLAPS: usize = 18;
    pub(super) const OWN_WRITES: usize = 19;
    pub(super) const RELEASES: usize = 20;
    pub(super) const UNMAPS: usize = 21;
    pub(super) const REMOVED: usize = 22;
    pub(super) const OVERLAP_LEFT: usize = 23;
    pub(super) const DROPPED: usize = 24;
    pub(super) const NULLED: usize = 25;
    pub(super) const CHECK_BYTES: usize = 26;
    pub(super) const EVENT_US: usize = 27;
    pub(super) const DRAIN_US: usize = 28;
    pub(super) const CHECK_US: usize = 29;
    pub(super) const NO_MEMORY: usize = 30;
    /// Records of a mip handle with no texture yet (made null); releases of
    /// mip handles.
    pub(super) const CREATION_NULL: usize = 34;
    pub(super) const HANDLE_RELEASES: usize = 35;
    pub(super) const VIDEO_WRITEBACKS: usize = 39;
    pub(super) const VIDEO_SAME_SET: usize = 40;
    pub(super) const VIDEO_PLANES: usize = 41;
    /// Two each: textures placed views show, the title's own objects.
    pub(super) const VIDEO_TEXTURES: usize = 42;
    pub(super) const VIDEO_BYTES: usize = 44;
    pub(super) const VIDEO_LEFT: usize = 46;
    pub(super) const VIDEO_NO_TEXTURE: usize = 48;
    pub(super) const VIDEO_SKIP_NO_TEXTURES: usize = 49;
    pub(super) const VIDEO_SKIP_NOT_PLAYING: usize = 50;
    pub(super) const VIDEO_SKIP_SET: usize = 51;
    /// Uses of any fed host copy.
    pub(super) const SERVED: usize = 52;
    pub(super) const VIDEO_US: usize = 53;
    pub(super) const VIDEO_CHECKED: usize = 54;
    pub(super) const VIDEO_CHANGED: usize = 55;
    /// Four each, by `crate::resource::Creation`: texture objects the title
    /// fills created, host copies made with an upload.
    pub(super) const OBJECT_CREATED: usize = 56;
    pub(super) const OBJECT_MADE: usize = 60;
    /// Two each, as the video ones.
    pub(super) const MADE_TEXTURES: usize = 64;
    pub(super) const MADE_BYTES: usize = 66;
    pub(super) const MADE_LEFT: usize = 68;
    pub(super) const MADE_HOST_WROTE: usize = 70;
    pub(super) const UNMAPS_SEEN: usize = 71;
    pub(super) const UNMAP_READ: usize = 72;
    /// Two: of title-filled textures, of textures the host writes or wrote.
    pub(super) const UNMAP_NO_MODE: usize = 73;
    pub(super) const UNMAP_NOT_LAST: usize = 75;
    pub(super) const UNMAP_HOST: usize = 76;
    pub(super) const UNMAP_NOT_EVENTED: usize = 77;
    pub(super) const UNMAPS_WRITTEN: usize = 78;
    pub(super) const UNMAP_NO_HOST: usize = 79;
    /// Two each, as the video ones.
    pub(super) const UNMAP_TEXTURES: usize = 80;
    pub(super) const UNMAP_BYTES: usize = 82;
    pub(super) const UNMAP_LEFT: usize = 84;
    pub(super) const OBJECT_CHECKED: usize = 86;
    pub(super) const OBJECT_CHANGED: usize = 87;
    pub(super) const CHECK_MAPPED: usize = 88;
    pub(super) const CHECK_OVER: usize = 89;
    pub(super) const UNMAP_KEPT_OPEN: usize = 90;
    /// Events a fed host copy missed (no upload memory, not detiled).
    pub(super) const EVENT_LOST: usize = 91;
    /// Mip handles' textures (`super::handle_shows`): exchanged while no
    /// drain had sent them, so waiting behind the handle's entry; made the
    /// entry by the drain that sent them (`super::handle_sent`); passed
    /// over, never the entry (a later one made it first); makings judged on
    /// the entry's texture while one waited.
    pub(super) const HANDLE_WAITED: usize = 92;
    pub(super) const HANDLE_SENT: usize = 93;
    pub(super) const HANDLE_PASSED: usize = 94;
    pub(super) const HANDLE_MADE_WAITING: usize = 95;
    /// Makings of a volume's view judged the same texture at another
    /// residency (`super::same_texture`, `super::same_but_place`).
    pub(super) const VOLUME_SAME: usize = 96;
    /// Two each, as the video ones (of them only the title's objects): a
    /// lock's write of a texture the host writes or wrote, uploaded into its
    /// own host copy ([`super::lock_written`]).
    pub(super) const LOCK_TEXTURES: usize = 107;
    pub(super) const LOCK_BYTES: usize = 109;
    pub(super) const LOCK_LEFT: usize = 111;
    /// Of those Unmaps: with no host copy yet (its making fills it); of a
    /// depth or multisampled texture (left out); of a texture the host
    /// wrote by a copy or resolve; of a texture a GPU writer also wrote.
    pub(super) const LOCK_NO_HOST: usize = 113;
    pub(super) const LOCK_EXCLUDED: usize = 114;
    pub(super) const LOCK_OF_HOST_WROTE: usize = 115;
    pub(super) const LOCK_GPU_WROTE: usize = 116;
    /// Six each, by what the slot showed (`super::SHOWED_SAME` and the
    /// others): host slots made from a record of the registry (once each);
    /// writes (makings, and holds begun) that came while a list that may run
    /// before the new texture's copy was unfinished; of the same, those that
    /// came with the copy not sent and nothing running on the card.
    pub(super) const SLOT_MADE: usize = 117;
    pub(super) const EXPOSED: usize = 123;
    pub(super) const IDLE: usize = 129;
    /// Holds: renewed for a later texture; flips; their submissions and
    /// frames held, summed; six ways given up (`super::GAVE_UP_NOTHING`
    /// and the others); binds that found their slot held (the old texture
    /// shown, the record naming the new); microseconds of the drain's
    /// makings of due slots.
    pub(super) const HELD_NEWER: usize = 135;
    pub(super) const FLIPS: usize = 136;
    pub(super) const HELD_SUBMISSIONS: usize = 137;
    pub(super) const HELD_FRAMES: usize = 138;
    pub(super) const GIVEN_UP: usize = 139;
    pub(super) const HELD_BINDS: usize = 145;
    pub(super) const FLIP_US: usize = 146;
    /// Slots showing a texture whose memory the title released
    /// (`super::linger`): kept on it at the drain; made from a record with
    /// a texture while they showed it, at once and (the next) held on it;
    /// left on it by a record with no texture yet.
    pub(super) const LINGER_BEGUN: usize = 155;
    pub(super) const LINGER_MADE: usize = 156;
    pub(super) const LINGER_KEPT: usize = 158;
    /// Four, by `super::Reader`: pieces of title memory [`super::with_runs`]
    /// found not all there.
    pub(super) const UNREADABLE: usize = 147;
    pub(super) const MISSING_BYTES: usize = 151;
    /// Reads of an upload's bytes thrown away: their memory was released
    /// while they were read.
    pub(super) const READ_RELEASED: usize = 152;
    /// Microseconds the texture thread, and the drains, read and detiled.
    pub(super) const LATE_US: usize = 153;
    pub(super) const DRAIN_READ_US: usize = 154;
    /// Slots the title freed (`super::slot_freed`) while they showed a
    /// texture of the registry or a released one; of slots freed, those
    /// held then.
    pub(super) const FREED_SHOWING: usize = 159;
    pub(super) const FREED_HELD: usize = 160;
    /// Freed slots held on what they showed (`super::freed_held`): holds
    /// begun; freed again while held (must be 0); ended with the slot made
    /// from its record (null) as `crate::slotfree` gave it back, and their
    /// submissions and frames from the free, summed; ended by a view
    /// written there while the pool did not have the slot (must be 0);
    /// binds that found their slot so held.
    pub(super) const FREED_BEGUN: usize = 161;
    pub(super) const FREED_RENEWED: usize = 162;
    pub(super) const FREED_ENDED: usize = 163;
    pub(super) const FREED_SUBMISSIONS: usize = 164;
    pub(super) const FREED_FRAMES: usize = 165;
    pub(super) const FREED_WRITTEN: usize = 166;
    pub(super) const FREED_BINDS: usize = 168;
    /// Of the slots made null at the end of a linger, those whose record
    /// names a mip handle the registry has a texture for (`super::nulled_naming`).
    pub(super) const NULLED_NAMING: usize = 169;
    pub(super) const POOL_SKIPPED: usize = 170;
    pub(super) const SUPERSEDED_COPIES: usize = 171;
    pub(super) const SUPERSEDED_BYTES: usize = 172;
    pub(super) const COUNTS: usize = 173;
}
use at::*;

static FRAME: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

#[inline]
fn add(i: usize, n: u64) {
    #[cfg(feature = "diagnostics")]
    FRAME[i].fetch_add(n, Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (i, n, &FRAME);
}

/// A slot showing a released texture was made null (`Host::texture_send`).
pub(crate) fn nulled() {
    add(NULLED, 1);
    flicker_add(FL_LINGER_NULLED);
}

/// Diagnostics: a slot showing a released texture is made null at the end
/// of its linger, its record naming `view` (`crate::descriptor::host`
/// `HostHeap::unmake_shown`); counted if that is a view of a mip handle the
/// registry has a texture of its description for. Must be none: a making
/// notes the slot under the handle's texture as it judges it ([`hold`]), so
/// the slot lingers only after the handle's release, and a released
/// handle's index comes back under another generation (`crate::mips`).
#[cfg(feature = "diagnostics")]
pub(crate) fn nulled_naming(view: Option<&View>) {
    if let Some(view) = view
        && let View::Placed(false, _, desc) = view
        && crate::mips::is_handle(address(desc))
        && peek_ready(view).is_some()
    {
        add(NULLED_NAMING, 1);
    }
}

/// The frame lines.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    mips::report(frames);
    waits_report(frames);
    crate::texlevels::report(frames);
    let c: [u64; COUNTS] = std::array::from_fn(|i| FRAME[i].swap(0, Relaxed));
    let per = |i: usize| c[i] as f64 / frames;
    let mb = |i: usize| c[i] as f64 / 1e6 / frames;
    let (entries, slots) = with_registry(|r| (r.entries.len(), r.by_handle.len()));
    let (waiting, mb_waiting) = with_queue(|q| (q.uploads.len(), q.bytes as f64 / 1e6));
    tracing::debug!(
        "  texture events per frame, placed views: new address {:.1}, same address other \
         levels {:.1}, same address another texture {:.1}, same texture again {:.1}; read and detiled {:.2} MB by the \
         texture thread in {:.2} ms, {:.2} MB by a drain in {:.2} ms ({:.1} uploads a drain reached first or over \
         the upload bound, {:.2} jobs not admitted by the pool), {:.2} reads thrown away (their memory released meanwhile); {:.2} ms in events; left to \
         the texture object at their address: {:.1} of a texture the host writes, {:.1} of a resource object's memory; no \
         console layout {:.2}, host texture refused {:.2}, not detiled {:.2}; reads of pieces not all there: an entry's \
         by the texture thread {:.2}, by a drain {:.2}, a texture object's host copy's {:.2}, the check's {:.2}; entries read \
         with bytes of their shown levels not there {:.2}, {:.3} MB of them (zeros shown until a later event: \
         followed, the line \"texture events followed\"); views of no \
         memory (address 0: a mip slot's texture before its first levels), no entry, their slots null {:.2}",
        per(EVENTS + NEW),
        per(EVENTS + LEVELS),
        per(EVENTS + OTHER),
        per(EVENTS + AGAIN),
        mb(BYTES_AT_EVENT),
        c[LATE_US] as f64 / 1e3 / frames,
        mb(BYTES_AT_DRAIN),
        c[DRAIN_READ_US] as f64 / 1e3 / frames,
        per(DEFERRED),
        per(POOL_SKIPPED),
        per(READ_RELEASED),
        c[EVENT_US] as f64 / 1e3 / frames,
        per(LEFT_HOST_WRITTEN),
        per(LEFT_CREATED),
        per(NO_LAYOUT),
        per(REFUSED),
        per(NOT_DETILED),
        per(UNREADABLE),
        per(UNREADABLE + 1),
        per(UNREADABLE + 2),
        per(UNREADABLE + 3),
        per(MISSING_READS),
        mb(MISSING_BYTES),
        per(NO_MEMORY),
    );
    tracing::debug!(
        "  texture events per frame: drains {:.2} ({:.1} subresource copies, {:.2} ms); records made with no host \
         texture: another description {:.1}, no entry {:.1} (expected 0 in a settled frame), a mip handle with no \
         texture yet (its creation view) {:.1} (null by design, not counted with them); views of another first level, clamped to the levels held \
         {:.1}; events naming memory an entry of another start holds {:.2}, writes of ours into an entry's range \
         {:.2} (each followed: the line \"texture events followed\")",
        per(DRAINS),
        per(COPIES),
        c[DRAIN_US] as f64 / 1e3 / frames,
        per(NO_TEXTURE_OTHER),
        per(NO_TEXTURE_NONE),
        per(CREATION_NULL),
        per(CLAMPED),
        per(OVERLAPS),
        per(OWN_WRITES),
    );
    let by = |at: usize, n: usize| (0..n).map(|i| format!("{:.1}", per(at + i))).collect::<Vec<_>>().join("/");
    let flips = c[FLIPS].max(1) as f64;
    let most = HELD_MOST.each_ref().map(|n| n.swap(0, Relaxed));
    tracing::debug!(
        "  texture events per frame, host slots made from a record of the registry (by what the slot showed: the \
         same texture/nothing/a texture, the record copied into the slot/another texture/the same texture in place, \
         at other levels or the same (dropped and loaded again)/at another address, at other levels or the same (a \
         fresh range's swap-in)): {}; of them and of the holds begun, written while a list that may run \
         before the new texture's copy was unfinished (the copy not sent, or sent behind a submission not finished: \
         a list could read the texture unfilled; the exposure without holds; the last two are held): {}; written \
         with the copy not sent and nothing running on the card (no list could read it early; the last two held all \
         the same): {}; holds begun again for a later texture {:.2}; \
         flips {:.1}, held for {:.1} submissions (the most {}) and {:.2} frames (the most {}) on average; binds that \
         found their slot held (the old texture shown, the record naming the new) {:.1}; given up: the slot made \
         null (its old texture released; made from its record then) {:.2}, its record copied or of another texture \
         now {:.2}, of a view not the registry's {:.2}, the texture left the registry {:.2}, its record written back \
         to the view shown {:.2}, nothing made at the drain {:.2} (expected 0); held now {}; {:.3} ms of the drain's \
         makings of due slots",
        by(SLOT_MADE, SHOWED),
        by(EXPOSED, SHOWED),
        by(IDLE, SHOWED),
        per(HELD_NEWER),
        per(FLIPS),
        c[HELD_SUBMISSIONS] as f64 / flips,
        most[0],
        c[HELD_FRAMES] as f64 / flips,
        most[1],
        per(HELD_BINDS),
        per(GIVEN_UP + GAVE_UP_NOTHING),
        per(GIVEN_UP + GAVE_UP_OTHER),
        per(GIVEN_UP + GAVE_UP_OTHER_VIEW),
        per(GIVEN_UP + GAVE_UP_NO_TEXTURE),
        per(GIVEN_UP + GAVE_UP_REVERTED),
        per(GIVEN_UP + GAVE_UP_NOT_MADE),
        HOLDING.load(Relaxed),
        c[FLIP_US] as f64 / 1e3 / frames,
    );
    let handles_waiting = with_registry(|r| r.waiting.values().map(Vec::len).sum::<usize>());
    tracing::debug!(
        "  texture events per frame, mip handles' textures exchanged before any drain sent them (waiting behind the \
         handle's entry, which makings show until the drain that sends them) {:.2}: made the entry by that drain \
         {:.2}, passed over for a later one {:.2}; makings judged on the entry while one waited {:.2}; waiting now \
         {handles_waiting}; makings of a volume's view judged the same texture at another residency {:.2}",
        per(HANDLE_WAITED),
        per(HANDLE_SENT),
        per(HANDLE_PASSED),
        per(HANDLE_MADE_WAITING),
        per(VOLUME_SAME),
    );
    tracing::debug!(
        "  texture events per frame, slots showing a texture whose memory the title released (the console's slot \
         names it until the title writes the slot): kept on it at the drain {:.2}; made from a record with a texture \
         while they showed it: at once (another texture) {:.2}, held on it until the new copy runs first (the same \
         texture) {:.2}; left on it by a record with no texture yet {:.2}; made null once the lists sent by then \
         had finished and two frames gone by {:.2}, of them with a record naming a mip handle the registry has a \
         texture for {:.2} (expected 0); showing one now {}",
        per(LINGER_BEGUN),
        per(LINGER_MADE),
        per(LINGER_MADE + 1),
        per(LINGER_KEPT),
        per(NULLED),
        per(NULLED_NAMING),
        LINGERING.load(Relaxed),
    );
    let ended = c[FREED_ENDED].max(1) as f64;
    let freed_most = FREED_MOST.each_ref().map(|n| n.swap(0, Relaxed));
    let freed_held_now = freed().len();
    tracing::debug!(
        "  texture events per frame, view slots the title freed while they showed a texture of the registry or a \
         released one (shown nothing of it from there on: the next record there is another view's) {:.2}; slots \
         freed while held on their old texture for a record (among the holds given up for a view not the \
         registry's) {:.2}; freed slots kept on what they showed until the title's pool has them back: begun \
         {:.2}, freed again while held {:.2} (expected 0), ended made null as the slot went back to the pool {:.2}, \
         held for {:.1} submissions (the most {}) and {:.2} frames (the most {}) on average; ended by a view \
         written there while held {:.2} (expected 0); binds that found their slot so held (the old texture shown) \
         {:.2}; held now {freed_held_now}",
        per(FREED_SHOWING),
        per(FREED_HELD),
        per(FREED_BEGUN),
        per(FREED_RENEWED),
        per(FREED_ENDED),
        c[FREED_SUBMISSIONS] as f64 / ended,
        freed_most[0],
        c[FREED_FRAMES] as f64 / ended,
        freed_most[1],
        per(FREED_WRITTEN),
        per(FREED_BINDS),
    );
    let kinds = |a: &[AtomicU64]| a.iter().map(|n| n.load(Relaxed).to_string()).collect::<Vec<_>>().join("/");
    let by_size = ALIVE_BY
        .iter()
        .map(|by| format!("{} ({:.0} MB)", by[0].load(Relaxed), by[1].load(Relaxed) as f64 / 1e6))
        .collect::<Vec<_>>()
        .join(", ");
    tracing::debug!(
        "  texture events per frame, releases: chunk releases {:.1}, pager unmaps {:.1}, mip handles released {:.1}; \
         entries removed by all {:.2}, entries meeting a released range from before it left {:.2}, queued uploads \
         dropped {:.2}, slots made null {:.2}; now {entries} entries (mip handles' among them), {slots} slots \
         showing entries, {} host textures alive ({:.1} MB; by what each takes of its heap, up to 16/32/64/128/256 \
         KiB/1/4 MiB/more: {by_size}), {waiting} uploads waiting ({mb_waiting:.1} MB); since \
         the start host textures made by new address/other levels/another texture/a mip handle {}, retired {}; made \
         by who needed them \
         first, the texture thread/a drain/a bind or copy making a slot/a mip handle's copies/the mip handles' thread \
         ahead {}, the host had no memory for {}, made with another description than their footprints' {} \
         (expected 0), makes ahead the host had no memory for (left to the one that needs the texture) {}",
        per(RELEASES),
        per(UNMAPS),
        per(HANDLE_RELEASES),
        per(REMOVED),
        per(OVERLAP_LEFT),
        per(DROPPED),
        per(NULLED),
        ALIVE[0].load(Relaxed),
        ALIVE[1].load(Relaxed) as f64 / 1e6,
        kinds(&MADE),
        kinds(&RETIRED),
        kinds(&MADE_BY),
        NOT_MADE.load(Relaxed),
        MADE_UNLIKE.load(Relaxed),
        AHEAD_FAILED.load(Relaxed),
    );
    tracing::debug!(
        "  texture events per frame, video planes (tex_bink_writeback_frame_planes): write-backs {:.2}, of them of the \
         same set as the player's last {:.2}; planes uploaded {:.2}, into the textures placed views show {:.2} \
         ({:.2} MB) and into the title's own objects {:.2} ({:.2} MB), {:.2} ms in the write-backs; planes with no \
         texture at their address {:.2} (expected 0); textures at a plane not uploaded (no host copy yet, \
         no console layout, or written by the host): placed views' {:.2}, the title's objects' {:.2}; write-backs \
         that did nothing: no plane textures of its own (player+408) {:.2}, not playing (player+452) {:.2}, set \
         index past the sets {:.2}",
        per(VIDEO_WRITEBACKS),
        per(VIDEO_SAME_SET),
        per(VIDEO_PLANES),
        per(VIDEO_TEXTURES),
        mb(VIDEO_BYTES),
        per(VIDEO_TEXTURES + 1),
        mb(VIDEO_BYTES + 1),
        c[VIDEO_US] as f64 / 1e3 / frames,
        per(VIDEO_NO_TEXTURE),
        per(VIDEO_LEFT),
        per(VIDEO_LEFT + 1),
        per(VIDEO_SKIP_NO_TEXTURES),
        per(VIDEO_SKIP_NOT_PLAYING),
        per(VIDEO_SKIP_SET),
    );
    let four = |i: usize| format!("{:.2}/{:.2}/{:.2}/{:.2}", per(i), per(i + 1), per(i + 2), per(i + 3));
    tracing::debug!(
        "  texture events per frame, texture objects the title fills (created at an address/committed/in a \
         heap/for placed views at an object's memory): created {}; host copies made, filled from memory {} \
         ({:.2} into the title's objects, {:.2} MB; {:.2} for placed views, {:.2} MB; not filled: \
         the title's {:.2}, placed views' {:.2}; written by the host {:.2}); unmaps of textures {:.2}: of read \
         locks {:.2}, with no lock mode (not through tex_unlock) of title-filled textures {:.2} (taken as writes) \
         and of textures the host writes or wrote {:.2} (expected 0), not the last open map {:.2}; the last after \
         a lock that may write {:.2} (of them with older maps kept open {:.2}): of a texture the host writes or \
         wrote {:.2} (uploaded into its own host copy at the lock {:.2}, {:.2} MB; no host copy yet, its making \
         fills it {:.2}; not uploaded: no console layout or upload memory {:.2}, depth or multisampled {:.2}, no \
         lock mode stated: the count above; of them of a texture the host wrote by a copy {:.2}, of a texture a \
         list recorded in a write state since its last such upload {:.2}: a GPU writer's bytes the lock did not \
         write again are replaced), of one not \
         following events {:.2}, uploaded {:.2} into the title's objects ({:.2} MB) and {:.2} into the \
         textures placed views show ({:.2} MB), with no host copy (its making fills it) {:.2}; textures at its \
         memory not uploaded (no host copy yet: its making fills it; no console layout, written by the host, or \
         a texture for placed views that does not follow the object's events): the title's {:.2}, placed views' \
         {:.2}; uses of a texture served by its \
         events, video planes included {:.1}; events a fed texture missed \
         (no upload memory, not detiled) {:.2} (expected 0); superseded copies {:.2} ({:.3} MB pitched)",
        four(OBJECT_CREATED),
        four(OBJECT_MADE),
        per(MADE_TEXTURES + 1),
        mb(MADE_BYTES + 1),
        per(MADE_TEXTURES),
        mb(MADE_BYTES),
        per(MADE_LEFT + 1),
        per(MADE_LEFT),
        per(MADE_HOST_WROTE),
        per(UNMAPS_SEEN),
        per(UNMAP_READ),
        per(UNMAP_NO_MODE),
        per(UNMAP_NO_MODE + 1),
        per(UNMAP_NOT_LAST),
        per(UNMAPS_WRITTEN) + per(UNMAP_HOST) + per(UNMAP_NOT_EVENTED),
        per(UNMAP_KEPT_OPEN),
        per(UNMAP_HOST),
        per(LOCK_TEXTURES + 1),
        mb(LOCK_BYTES + 1),
        per(LOCK_NO_HOST),
        per(LOCK_LEFT + 1),
        per(LOCK_EXCLUDED),
        per(LOCK_OF_HOST_WROTE),
        per(LOCK_GPU_WROTE),
        per(UNMAP_NOT_EVENTED),
        per(UNMAP_TEXTURES + 1),
        mb(UNMAP_BYTES + 1),
        per(UNMAP_TEXTURES),
        mb(UNMAP_BYTES),
        per(UNMAP_NO_HOST),
        per(UNMAP_LEFT + 1),
        per(UNMAP_LEFT),
        per(SERVED),
        per(EVENT_LOST),
        per(SUPERSEDED_COPIES),
        mb(SUPERSEDED_BYTES),
    );
    if check_on() {
        tracing::debug!(
            "  texture events checked per frame: {:.1} MB hashed again in {:.2} ms on the \
             submitting thread and at uses of fed textures (the check's own cost); video planes checked at a use \
             {:.2}, changed after their event {:.2} (expected 0; {} since the start, the first 16 named); other \
             texture objects checked at a use {:.2}, changed after their event {:.2} (expected 0: a writer with no \
             event; {} since the start, the first 16 named), not looked at with a map open {:.2}, over the bytes a \
             frame {:.2}",
            mb(CHECK_BYTES),
            c[CHECK_US] as f64 / 1e3 / frames,
            per(VIDEO_CHECKED),
            per(VIDEO_CHANGED),
            CHANGED_ALL[0].load(Relaxed),
            per(OBJECT_CHECKED),
            per(OBJECT_CHANGED),
            CHANGED_ALL[1].load(Relaxed),
            per(CHECK_MAPPED),
            per(CHECK_OVER),
        );
    }
    let f = |k: usize| {
        let n = |i: usize| FOLLOWED[k][i].load(Relaxed);
        let settled = n(SUPERSEDED) + n(LEFT);
        format!(
            "found {}, settled by a later event at the address {} or by a release {} (the longest after {} frames, \
             {:.1} on average), standing {} (expected 0), not followed {}",
            n(FOUND),
            n(SUPERSEDED),
            n(LEFT),
            n(LONGEST),
            if settled > 0 { n(TOOK) as f64 / settled as f64 } else { 0.0 },
            n(STANDING),
            n(UNFOLLOWED)
        )
    };
    let open = DOUBTED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, |d| d.open.len());
    tracing::debug!(
        "  texture events followed since the start (an entry doubted is settled by a later event at its address or \
         by its release, or stands after {WAIT} frames; the first 32 standing of each kind are logged): bytes changed \
         after the event (the check) {}; events naming memory another entry holds (settled when the two ranges no \
         longer meet, or one entry left) {}; writes of ours into an entry \
         {}; shown levels not there at the entry's read (zeros shown until it is settled) {}; {open} followed now",
        f(CHANGED),
        f(OVERLAP),
        f(OWN_WRITE),
        f(NOT_THERE),
    );
}

/// Diagnostics: mip streaming followed per mip slot, and the title's
/// stream-memory state, from the detours in `apps/xiaohu` `hooks.rs`
/// (`mip_counts`). A mip slot is named by the title's index (the u16 at
/// texinfo+6, an index into `g_tex_mip_slots`). Read in the title's code.
/// A level here is a
/// level count, as the title keeps them (more is finer; 0 none).
#[cfg(feature = "diagnostics")]
pub mod mips {
    use std::collections::{HashMap, VecDeque};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    /// A load then a drop of a slot, or the reverse, this many frames apart
    /// or fewer, is a reversal.
    const REVERSAL: u64 = 120;
    /// Events of a slot kept for its history.
    const HISTORY: usize = 12;

    /// The title's addresses (absolute) the counts read.
    #[derive(Clone, Copy, Debug)]
    pub struct Globals {
        /// `g_tex_mip_slots`: a pointer to the 16-byte slots.
        pub slots: usize,
        /// `g_tex_mip_class_table`: 56-byte classes.
        pub classes: usize,
        /// The three job limits (u32, 4 apart).
        pub limits: usize,
        /// `g_mem_stream_starved` (u8), `g_mem_stream_pressure` (u8),
        /// `g_mem_stream_pressure_reserve` (u64 bytes),
        /// `g_mem_stream_pool_used` (u64 bytes), `g_mem_stream_pool_budget`
        /// (u64 bytes), `g_frame_step_ms_q` (u32).
        pub starved: usize,
        pub pressure: usize,
        pub reserve: usize,
        pub used: usize,
        pub budget: usize,
        pub step: usize,
        /// The streaming tick's viewport (f32 field of view, f32 aspect,
        /// u32 width); four f32 (the projected scale at 3840x2160, the
        /// current viewport's, exp2(-mip bias) and its square); the
        /// samplers' global mip bias (f32).
        pub view: usize,
        pub scales: usize,
        pub mip_bias: usize,
        /// The streaming motion state (`tex_stream_motion_state_update_q`):
        /// +0x10 the speed (f32), +0x1D the byte that lets a rising band
        /// be lowered at speed, +0x30 the speed it is lowered from (f32).
        pub motion: usize,
    }

    static AT: std::sync::OnceLock<Globals> = std::sync::OnceLock::new();

    /// The detours are placed; `at` the title's addresses.
    pub fn hooked(at: Globals) {
        let _ = AT.set(at);
    }

    /// # Safety
    /// `at` is a title address of a live `T`.
    unsafe fn read<T: Copy>(at: usize) -> T {
        // SAFETY: as the caller says.
        unsafe { std::ptr::read_volatile(at as *const T) }
    }

    /// A slot's (texture, requested +12, last queued +13, resident +14).
    fn slot(at: &Globals, index: u16) -> Option<(usize, u8, u8, u8)> {
        // SAFETY: the title's slot array pointer and, when set, its slots
        // (the index is the title's own).
        unsafe {
            let base = read::<usize>(at.slots);
            if base == 0 {
                return None;
            }
            let s = base + 16 * usize::from(index);
            Some((read::<usize>(s), read::<u8>(s + 12), read::<u8>(s + 13), read::<u8>(s + 14)))
        }
    }

    #[derive(Default)]
    struct Slot {
        /// (frame, event): `+n` / `-n` a swap-in to n levels (a load, a
        /// drop), `=n` one with no change, `?n` asked for n.
        history: VecDeque<(u64, char, u8)>,
        /// The last swap-in's level, its direction (1 load, -1 drop) and
        /// frame.
        level: Option<u8>,
        direction: i8,
        changed: u64,
        /// Since the last line: swap-ins, reversals; since the start:
        /// reversals.
        swaps: u32,
        reversals: u32,
        reversals_all: u64,
        /// The texture's width, height, format (the title's code) and
        /// levels, from its `rage_tex_desc` at the last swap-in.
        shape: (u16, u16, u8, u8),
    }

    impl Slot {
        fn note(&mut self, frame: u64, what: char, level: u8) {
            if self.history.len() == HISTORY {
                self.history.pop_front();
            }
            self.history.push_back((frame, what, level));
        }
    }

    static SLOTS: Mutex<Option<HashMap<u16, Slot>>> = Mutex::new(None);

    fn with_slot<R>(index: u16, f: impl FnOnce(&mut Slot) -> R) -> R {
        let mut g = SLOTS.lock().unwrap_or_else(|e| e.into_inner());
        f(g.get_or_insert_with(HashMap::new).entry(index).or_default())
    }

    /// Counts since the last line.
    #[derive(Clone, Copy)]
    #[repr(usize)]
    enum N {
        /// `tex_mip_job_add_entry_q`: asked; added, refused for the job's
        /// pages, refused for its ring; asks for more levels than the
        /// slot's last queued, for fewer.
        Asked,
        Added,
        AskPages,
        AskRing,
        AskMore,
        AskFewer,
        /// `tex_mip_request_eligible_q`: calls; refusals unforced by the
        /// fresh-load limit, the entry limit, the page limit, one job per
        /// texture; refusals with force (one job per texture).
        Eligible,
        RefusedFresh,
        RefusedEntries,
        RefusedPages,
        RefusedOneJob,
        RefusedForced,
        /// Swap-ins: loads, drops, no change.
        Loads,
        Drops,
        Same,
        /// Reversals of a slot.
        Reversals,
        /// `tex_stream_budget_lower_caps`: calls with a shortfall, the
        /// shortfall's bytes, the bytes the lowered caps save.
        LowerCalls,
        LowerShortfall,
        LowerSaved,
        /// `tex_stream_handle_release` of a live handle inside
        /// `tex_stream_records_expire_q` (a record timed out); elsewhere;
        /// `tex_stream_record_init_q` calls (records made).
        Expired,
        ReleasedElsewhere,
        RecordsMade,
        /// `tex_stream_owner_set_band` changes: to a finer band, to a
        /// coarser one (band 4, none, the coarsest).
        BandFiner,
        BandCoarser,
        /// Frames sampled; of them with the starved byte set, with
        /// pressure.
        Frames,
        StarvedFrames,
        PressureFrames,
        Count,
    }

    static C: [AtomicU64; N::Count as usize] = [const { AtomicU64::new(0) }; N::Count as usize];
    /// The frame step's least and most over the frames sampled.
    static STEP: [AtomicU64; 2] = [AtomicU64::new(u64::MAX), AtomicU64::new(0)];
    /// Frames sampled in which the title's speed was at or over the one
    /// it lowers rising bands from, with the byte that lets it set; and
    /// the greatest speed sampled, in thousandths.
    static AT_SPEED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

    fn add(n: N, v: u64) {
        C[n as usize].fetch_add(v, Relaxed);
    }

    /// `tex_mip_job_add_entry_q(job, texinfo, target, prio)` returned
    /// `outcome`; `queued` is the slot's +13 byte before the call.
    pub fn asked(texinfo: usize, target: u8, queued: u8, outcome: u32) {
        add(N::Asked, 1);
        add(
            match outcome {
                0 => N::Added,
                1 => N::AskPages,
                _ => N::AskRing,
            },
            1,
        );
        if target > queued {
            add(N::AskMore, 1);
        } else if target < queued {
            add(N::AskFewer, 1);
        }
        // SAFETY: the title's texinfo, alive through its own call.
        let index = unsafe { read::<u16>(texinfo + 6) };
        let frame = crate::frame::current();
        with_slot(index, |s| s.note(frame, '?', target));
    }

    /// The slot's +13 byte (last queued), before `tex_mip_job_add_entry_q`.
    pub fn queued(texinfo: usize) -> u8 {
        let Some(at) = AT.get() else { return 0 };
        // SAFETY: the title's texinfo, alive through its own call.
        let index = unsafe { read::<u16>(texinfo + 6) };
        slot(at, index).map_or(0, |s| s.2)
    }

    /// `tex_mip_request_eligible_q(class, slot, job, target, force)`
    /// returned `passed`.
    pub fn eligible(class: u32, index: u16, job: usize, target: u8, force: bool, passed: bool) {
        add(N::Eligible, 1);
        if passed {
            return;
        }
        if force {
            add(N::RefusedForced, 1);
            return;
        }
        let Some(at) = AT.get() else { return };
        // SAFETY: the title's job, classes and limits, as the function
        // read them (`MipCounts::eligible`).
        let (fresh_n, entries, pages, limits, n) = unsafe {
            let job = |o: usize| read::<u32>(job + o);
            let limits = [read::<u32>(at.limits), read::<u32>(at.limits + 4), read::<u32>(at.limits + 8)];
            let n = (read::<u32>(at.classes + 56 * (class as usize & 0xFFF) + 4) >> 24) & 7;
            (job(0x90), job(0x70), job(0x74), limits, n)
        };
        let requested = slot(at, index).map_or(0, |s| s.1);
        let why = if (requested == 0 || n >= u32::from(target)) && fresh_n >= limits[0] {
            N::RefusedFresh
        } else if entries >= limits[1] {
            N::RefusedEntries
        } else if pages > limits[2] {
            N::RefusedPages
        } else {
            N::RefusedOneJob
        };
        add(why, 1);
    }

    /// `tex_mip_swap_in_levels(texinfo, entry)` returned: the slot's
    /// texture took `wanted` levels.
    pub fn swapped(texinfo: usize, wanted: u8) {
        let Some(at) = AT.get() else { return };
        // SAFETY: the title's texinfo, alive through its own call.
        let index = unsafe { read::<u16>(texinfo + 6) };
        let Some((texture, _, _, _)) = slot(at, index) else { return };
        // SAFETY: the slot's texture object (checked non-null), whose
        // `rage_tex_desc` is at +0x38.
        let shape = (texture != 0).then(|| unsafe {
            let d = texture + 0x38;
            (read::<u16>(d), read::<u16>(d + 2), read::<u8>(d + 7), read::<u8>(d + 10))
        });
        let frame = crate::frame::current();
        let reversed = with_slot(index, |s| {
            if let Some(shape) = shape {
                s.shape = shape;
            }
            s.swaps += 1;
            let direction: i8 = match s.level {
                Some(was) if wanted > was => 1,
                Some(was) if wanted < was => -1,
                _ => 0,
            };
            s.note(frame, ['-', '=', '+'][(direction + 1) as usize], wanted);
            s.level = Some(wanted);
            if direction == 0 {
                add(N::Same, 1);
                return false;
            }
            add(if direction > 0 { N::Loads } else { N::Drops }, 1);
            let reversed = s.direction == -direction && frame.saturating_sub(s.changed) <= REVERSAL;
            if reversed {
                s.reversals += 1;
                s.reversals_all += 1;
            }
            (s.direction, s.changed) = (direction, frame);
            reversed
        });
        if reversed {
            add(N::Reversals, 1);
        }
    }

    /// `tex_stream_budget_lower_caps(&saved, shortfall, lo, hi)`: `saved`
    /// moved by `delta` bytes.
    pub fn lowered(shortfall: i64, delta: i64) {
        if shortfall == 0 {
            return;
        }
        add(N::LowerCalls, 1);
        add(N::LowerShortfall, shortfall.unsigned_abs());
        add(N::LowerSaved, delta.unsigned_abs());
    }

    thread_local! {
        static EXPIRING: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }

    /// The calling thread enters (true) or leaves `tex_stream_records_expire_q`.
    pub fn expiring(entering: bool) {
        EXPIRING.set(if entering { EXPIRING.get() + 1 } else { EXPIRING.get().saturating_sub(1) });
    }

    /// `tex_stream_handle_release(handle)` of a live handle.
    pub fn released() {
        add(if EXPIRING.get() > 0 { N::Expired } else { N::ReleasedElsewhere }, 1);
    }

    /// `tex_stream_record_init_q` was called.
    pub fn record_made() {
        add(N::RecordsMade, 1);
    }

    /// `tex_stream_owner_set_band(owner, band)` from band `old` (bands
    /// 0..3, 3 the finest; 4 none).
    pub fn band_set(old: u8, new: u8) {
        let rank = |b: u8| if b >= 4 { -1 } else { i32::from(b) };
        match rank(new).cmp(&rank(old)) {
            std::cmp::Ordering::Greater => add(N::BandFiner, 1),
            std::cmp::Ordering::Less => add(N::BandCoarser, 1),
            std::cmp::Ordering::Equal => {}
        }
    }

    /// Once a frame (the frame's first drain of the texture events): the
    /// starved and pressure bytes and the frame step, sampled.
    pub(crate) fn frame() {
        let Some(at) = AT.get() else { return };
        // SAFETY: the title's globals.
        let (starved, pressure, step) = unsafe { (read::<u8>(at.starved), read::<u8>(at.pressure), read::<u32>(at.step)) };
        add(N::Frames, 1);
        add(N::StarvedFrames, u64::from(starved != 0));
        add(N::PressureFrames, u64::from(pressure != 0));
        STEP[0].fetch_min(u64::from(step), Relaxed);
        STEP[1].fetch_max(u64::from(step), Relaxed);
        // SAFETY: the title's globals.
        let (speed, lets, from) =
            unsafe { (read::<f32>(at.motion + 0x10), read::<u8>(at.motion + 0x1D), read::<f32>(at.motion + 0x30)) };
        AT_SPEED[0].fetch_add(u64::from(lets == 1 && speed >= from), Relaxed);
        AT_SPEED[1].fetch_max((speed.max(0.0) * 1000.0) as u64, Relaxed);
    }

    /// The lines, at each report.
    pub(crate) fn report(frames: f64) {
        let Some(at) = AT.get() else { return };
        let c: [u64; N::Count as usize] = std::array::from_fn(|i| C[i].swap(0, Relaxed));
        let per = |n: N| c[n as usize] as f64 / frames;
        let step = [STEP[0].swap(u64::MAX, Relaxed), STEP[1].swap(0, Relaxed)];
        // SAFETY: the title's globals.
        let (starved, pressure, reserve, used, budget, step_now) = unsafe {
            (
                read::<u8>(at.starved),
                read::<u8>(at.pressure),
                read::<u64>(at.reserve),
                read::<u64>(at.used),
                read::<u64>(at.budget),
                read::<u32>(at.step),
            )
        };
        let mb = |b: u64| b as f64 / (1 << 20) as f64;
        let (changed, reversing, reversals, mut top) = {
            let mut g = SLOTS.lock().unwrap_or_else(|e| e.into_inner());
            let slots = g.get_or_insert_with(HashMap::new);
            let changed = slots.values().filter(|s| s.swaps > 0).count();
            let reversing = slots.values().filter(|s| s.reversals > 0).count();
            let reversals: u64 = slots.values().map(|s| u64::from(s.reversals)).sum();
            let mut top: Vec<(u16, u32, u64, (u16, u16, u8, u8), String)> = slots
                .iter()
                .filter(|(_, s)| s.reversals > 0)
                .map(|(&i, s)| {
                    let history: Vec<String> = s.history.iter().map(|&(f, w, l)| format!("{w}{l}@{f}")).collect();
                    (i, s.reversals, s.reversals_all, s.shape, history.join(" "))
                })
                .collect();
            for s in slots.values_mut() {
                s.swaps = 0;
                s.reversals = 0;
            }
            (changed, reversing, reversals, std::mem::take(&mut top))
        };
        top.sort_unstable_by(|a, b| b.1.cmp(&a.1).then(b.2.cmp(&a.2)).then(a.0.cmp(&b.0)));
        tracing::debug!(
            "  mip slots: changed {changed} (swap-ins per frame: loads {:.1}, drops {:.1}, no change {:.1}); reversed \
             within {REVERSAL} frames {reversing} slots, {reversals} times; asks per frame {:.1} (added {:.1}, refused \
             for the job's pages {:.2}, its ring {:.2}; for more levels than last queued {:.1}, fewer {:.1}); \
             eligibility per frame {:.1}, refused unforced by the fresh-load limit {:.2}, the entry limit {:.2}, the \
             page limit {:.2}, one job per texture {:.2}, forced {:.2}",
            per(N::Loads),
            per(N::Drops),
            per(N::Same),
            per(N::Asked),
            per(N::Added),
            per(N::AskPages),
            per(N::AskRing),
            per(N::AskMore),
            per(N::AskFewer),
            per(N::Eligible),
            per(N::RefusedFresh),
            per(N::RefusedEntries),
            per(N::RefusedPages),
            per(N::RefusedOneJob),
            per(N::RefusedForced),
        );
        // SAFETY: the title's globals.
        let (view, scales, bias) = unsafe {
            (read::<[f32; 2]>(at.view), read::<[f32; 4]>(at.scales), read::<f32>(at.mip_bias))
        };
        // SAFETY: the same.
        let width = unsafe { read::<u32>(at.view + 8) };
        tracing::debug!(
            "  mip stream scales, as the title holds them now: viewport {width} wide, aspect {:.3}, field of view \
             {:.2}; projected scale {:.4} against {:.4} at 3840x2160 (the scan's distance scale {:.3}); the \
             samplers' global mip bias {bias:.3}, so the bands' scale {:.3}; the title's speed at or over the \
             one it lowers rising bands from ({:.2}) in {} of {} frames, the greatest {:.2}",
            view[1],
            view[0],
            scales[1],
            scales[0],
            if scales[0] != 0.0 { scales[1] / scales[0] } else { 0.0 },
            scales[3],
            // SAFETY: the title's global.
            unsafe { read::<f32>(at.motion + 0x30) },
            AT_SPEED[0].swap(0, Relaxed),
            c[N::Frames as usize],
            AT_SPEED[1].swap(0, Relaxed) as f64 / 1000.0,
        );
        tracing::debug!(
            "  mip stream memory: starved now {starved}, in {} of {} frames; pressure now {pressure}, in {} frames; \
             reserve {:.1} MB; pool used {:.1} MB of a budget of {:.1} MB; frame step {step_now} ms (least {}, most \
             {}); budget lowering per frame {:.2} calls, shortfall {:.2} MB, saved {:.2} MB; records timed out per \
             frame {:.1}, other handle releases {:.1}, records made {:.1}; owner band changes per frame finer {:.1}, \
             coarser {:.1}",
            c[N::StarvedFrames as usize],
            c[N::Frames as usize],
            c[N::PressureFrames as usize],
            mb(reserve),
            mb(used),
            mb(budget),
            if step[0] == u64::MAX { 0 } else { step[0] },
            step[1],
            per(N::LowerCalls),
            mb(c[N::LowerShortfall as usize]) / frames,
            mb(c[N::LowerSaved as usize]) / frames,
            per(N::Expired),
            per(N::ReleasedElsewhere),
            per(N::RecordsMade),
            per(N::BandFiner),
            per(N::BandCoarser),
        );
        for (index, reversals, all, (w, h, format, levels), history) in top.iter().take(16) {
            tracing::debug!(
                "  mip slot {index} reversed {reversals} times ({all} since the start): {w}x{h} format {format} {levels} \
                 levels; last events (+n load to n levels, -n drop, =n no change, ?n asked, @frame) {history}"
            );
        }
    }
}

#[cfg(test)]
pub(crate) struct TestEntryGuard {
    address: u64,
}

#[cfg(test)]
impl TestEntryGuard {
    pub(crate) fn on_drop(&self, probe: impl FnOnce() + Send + Sync + 'static) {
        with_registry(|r| {
            let entry = r.entries.get_mut(&self.address).expect("registered test entry");
            Arc::get_mut(&mut entry.hosted).expect("unique test owner").on_drop = Some(Box::new(probe));
        });
    }
}

#[cfg(test)]
impl Drop for TestEntryGuard {
    fn drop(&mut self) {
        with_registry(|r| {
            if let Some(entry) = r.entries.remove(&self.address) {
                entry.hosted.leave();
            }
        });
        with_queue(|q| {
            q.uploads.retain(|p| p.late.address != self.address);
        });
    }
}

/// Registers a minimal GPU-free placed texture entry covering `[address, address + len)`
/// for unit tests of [`ours`]; removes the entry and any queued uploads on drop.
#[cfg(test)]
pub(crate) fn test_register_entry(address: u64, len: u64) -> TestEntryGuard {
    let layout = xiaohu_formats::texture::Layout::new(&xiaohu_formats::texture::Desc {
        dimension: xiaohu_formats::texture::Dimension::Tex2d,
        width: 16,
        height: 16,
        depth: 1,
        mips: 1,
        element_bytes: 4,
        block: 1,
        samples: 1,
        swizzle: xiaohu_formats::texture::Swizzle::LINEAR,
    })
    .expect("valid linear 2D test layout");
    let shape = Arc::new(Shape {
        layout,
        base: 0,
        held: 0,
        levels: 1,
        size: len as usize,
        runs: vec![(0, len)],
        len,
        desc: [0; 14],
        footprints: OnceLock::new(),
    });
    let hosted = Arc::new(Hosted::described(Default::default(), [0; 14], NEW));
    let serial = SERIAL.fetch_add(1, Relaxed);
    with_registry(|r| {
        hosted.enter();
        r.entries.insert(
            address,
            Entry {
                key: [0; 14],
                first: 0,
                serial,
                kind: NEW,
                shape,
                hosted,
                last_write: Default::default(),
                mip_id: None,
                hash: None,
                frame: 0,
                #[cfg(feature = "diagnostics")]
                chain: Default::default(),
            },
        );
    });
    TestEntryGuard { address }
}

/// Number of queued [`ours`] uploads currently pending for `address`.
#[cfg(test)]
pub(crate) fn test_pending_count(address: u64) -> usize {
    with_queue(|q| q.uploads.iter().filter(|p| p.late.address == address).count())
}

/// Drains queued uploads for `address` from the pending queue, returning the
/// drained count.
#[cfg(test)]
pub(crate) fn test_drain_pending(address: u64) -> usize {
    with_queue(|q| {
        let before = q.uploads.len();
        q.uploads.retain(|p| p.late.address != address);
        before - q.uploads.len()
    })
}

#[cfg(test)]
#[cfg(feature = "diagnostics")]
mod drain_stats_tests {
    use super::DrainStats;

    #[test]
    fn drain_stats_since_an_earlier_snapshot_is_what_came_between() {
        let earlier = DrainStats {
            drains: 10,
            drain_ns: 4_000_000,
            made: 2,
            made_handles: 7,
            made_ahead: 100,
            ahead_no_place: 4,
            ahead_no_memory: 1,
        };
        let later = DrainStats {
            drains: 12,
            drain_ns: 9_500_000,
            made: 5,
            made_handles: 8,
            made_ahead: 160,
            ahead_no_place: 9,
            ahead_no_memory: 3,
        };
        // Each field is its own difference, worked out by hand.
        assert_eq!(
            later.since(earlier),
            DrainStats {
                drains: 2,
                drain_ns: 5_500_000,
                made: 3,
                made_handles: 1,
                made_ahead: 60,
                ahead_no_place: 5,
                ahead_no_memory: 2,
            }
        );
        // Two readers with their own snapshots each see their own interval.
        let first = DrainStats { drains: 11, ..earlier };
        assert_eq!(later.since(first).drains, 1);
        assert_eq!(later.since(earlier).drains, 2);
        // Nothing since: all zero; a snapshot taken "after" (out of order)
        // reads as nothing rather than wrapping to a huge count.
        assert_eq!(later.since(later), DrainStats::default());
        assert_eq!(earlier.since(later), DrainStats::default());
    }
}

/// The handles a drain sends as a batch, and the held slots a landing lets go.
#[cfg(test)]
mod landing_tests {
    use super::*;

    /// A 2D texture, 256x256, one slice, one level, RGBA8.
    const KEY: [u32; 14] = [3, 0, 0, 0, 256, 0, 256, 0x1_0001, 28, 1, 0, 0, 0, 0];

    /// A mip handle of an index and generation no other test uses.
    fn handle(n: u64) -> u64 {
        crate::mips::HANDLE | 0xfff1 << 24 | n
    }

    fn shows(handle: u64, hosted: &Arc<Hosted>) {
        handle_shows(handle, KEY, 0, handle_shape(&KEY, 0).expect("a plain texture has a layout"), hosted.clone(), None);
    }

    /// The whole-level view of the handle's texture.
    fn view(handle: u64) -> View {
        let mut desc = [0; 16];
        desc[..8].copy_from_slice(&[28, 4, 0x1688, 0, 0, 1, 0, 0]);
        (desc[10], desc[11]) = (handle as u32, (handle >> 32) as u32);
        View::Placed(false, KEY, desc)
    }

    /// Five handles from `first` on, whose sent textures `send` is told of, and
    /// what the registry has for each then: which of its textures is the entry,
    /// which wait, and which have left.
    fn sent(first: u64, send: impl Fn(&[(u64, &Arc<Hosted>)])) -> Vec<(Option<usize>, Vec<usize>, Vec<bool>)> {
        let handles: Vec<u64> = (first..first + 5).map(handle).collect();
        // Each its entry, then those that wait behind it.
        let textures: Vec<Vec<Arc<Hosted>>> =
            [4, 2, 2, 1, 2].iter().map(|&n| (0..n).map(|_| Hosted::never_made()).collect()).collect();
        for (&handle, textures) in handles.iter().zip(&textures) {
            textures.iter().for_each(|hosted| shows(handle, hosted));
        }
        // The fifth is released before the drain sends its texture.
        handle_released(handles[4]);
        let stranger = Hosted::never_made();
        send(&[
            // The second that waits (the first is passed over), told twice, and
            // one passed over already; the third goes on waiting.
            (handles[0], &textures[0][2]),
            (handles[0], &textures[0][2]),
            (handles[0], &textures[0][1]),
            // No texture of the handle's, then the one that waits.
            (handles[1], &stranger),
            (handles[1], &textures[1][1]),
            // Another handle's texture; nothing waits; released; not known.
            (handles[2], &textures[1][1]),
            (handles[3], &textures[3][0]),
            (handles[4], &textures[4][1]),
            (handle(first + 5), &stranger),
        ]);
        let found = with_registry(|r| {
            let seen = |handle: &u64, textures: &Vec<Arc<Hosted>>| {
                let which = |e: &Entry| textures.iter().position(|t| Arc::ptr_eq(t, &e.hosted)).expect("one of the handle's");
                (
                    r.entries.get(handle).map(which),
                    r.waiting.get(handle).map_or_else(Vec::new, |waiting| waiting.iter().map(which).collect()),
                    textures.iter().map(|t| t.left.load(Relaxed)).collect(),
                )
            };
            handles.iter().zip(&textures).map(|(handle, textures)| seen(handle, textures)).collect()
        });
        handles.iter().for_each(|&handle| handle_released(handle));
        found
    }

    /// A drain's handles told as one batch leave the registry as told one by
    /// one.
    #[test]
    fn handles_sent_as_a_batch_are_as_sent_one_by_one() {
        let one_by_one = sent(0x10, |entries| entries.iter().for_each(|&(handle, hosted)| handle_sent(handle, hosted)));
        let batch = sent(0x20, handle_sent_batch);
        let in_parts = sent(0x30, |entries| entries.chunks(2).for_each(handle_sent_batch));
        assert_eq!(batch, one_by_one);
        assert_eq!(in_parts, one_by_one);
        // Worked out by hand.
        assert_eq!(
            one_by_one,
            [
                (Some(2), vec![3], vec![true, true, false, false]),
                (Some(1), vec![], vec![true, false]),
                (Some(0), vec![1], vec![false, false]),
                (Some(0), vec![], vec![false]),
                (None, vec![], vec![true, true]),
            ]
        );
        handle_sent_batch(&[]);
    }

    /// Of the held slots the worker gets those whose copy is sent and run
    /// before any reader, whose texture is in the registry still; it marks
    /// none, and the drain's look has those and the ones whose texture left.
    #[test]
    fn a_landing_lists_the_held_slots_whose_texture_is_copied() {
        if view_age() {
            eprintln!("view ages are held here, and these textures have no views; skipped");
            return;
        }
        let _holds = HOLDS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        assert!(!any_held());
        // (Slots of no heap: a hold looks at none.)
        let slots = [0x7e57_1000u64, 0x7e57_1020, 0x7e57_1040];
        let [copied, left, uncopied] = slots;
        let textures: Vec<Arc<Hosted>> = slots.iter().map(|_| Hosted::never_made()).collect();
        for (n, (&slot, hosted)) in slots.iter().zip(&textures).enumerate() {
            let handle = handle(0x40 + n as u64);
            shows(handle, hosted);
            assert!(matches!(hold(slot, 1 + n as u64, &view(handle), By::Drain), Hold::Keep));
        }
        assert!(any_held());
        let mut listed = vec![7];
        held_copied(&mut listed);
        assert!(listed.is_empty(), "none is copied: {listed:x?}");

        textures[0].set_sent(1);
        textures[1].set_sent(1);
        handle_released(handle(0x41));
        held_copied(&mut listed);
        assert_eq!(listed, [copied]);
        assert_eq!(slots.map(test_hold), [Some(false); 3], "the worker marks none");
        assert_eq!(due(), [copied, left]);
        assert_eq!(slots.map(test_hold), [Some(true), Some(true), Some(false)]);

        slots.iter().for_each(|&slot| not_held(slot));
        for n in [0x40, 0x42] {
            handle_released(handle(n));
        }
        assert!(!any_held());
        assert_eq!(test_hold(uncopied), None);
    }
}

#[cfg(test)]
mod view_age_tests {
    use super::ViewNote::{Made, NoView};
    use super::{VIEW_AGE_COUNTED, VIEW_AGE_HELD, VIEW_AGE_UNWATCHED, note_view, view_age_mode_of, view_young_at, views_old_at};
    use std::ffi::OsStr;

    #[test]
    fn a_view_is_old_once_every_submission_started_before_it_has_finished() {
        let (a, b) = ([1u32; 10], [2u32; 10]);
        // No view noted: none of them keeps the texture's holds from
        // being tried again (`due`; a slot's own view is judged apart).
        assert!(views_old_at(&[], 0));
        // Made with 5 submissions started: young until the fifth finishes.
        assert!(!views_old_at(&[(a, Made(5))], 4));
        assert!(views_old_at(&[(a, Made(5))], 5));
        // Every view of the texture counts: the youngest decides.
        assert!(!views_old_at(&[(a, Made(5)), (b, Made(9))], 8));
        assert!(views_old_at(&[(a, Made(5)), (b, Made(9))], 9));
        // Words no view is made of have no view to be young.
        assert!(views_old_at(&[(a, NoView), (b, Made(9))], 9));
        assert!(!views_old_at(&[(a, NoView), (b, Made(9))], 8));
    }

    #[test]
    fn a_slot_waits_for_a_view_that_is_young_or_was_not_made_ahead() {
        // Not made ahead (the making failed, or the registry changed
        // after it): the slot's write would make it, so the slot waits,
        // however many submissions have finished.
        assert!(view_young_at(None, 0));
        assert!(view_young_at(None, u64::MAX));
        // Made with 5 submissions started: waits until the fifth finishes.
        assert!(view_young_at(Some(Made(5)), 4));
        assert!(!view_young_at(Some(Made(5)), 5));
        // Made before any submission: old at once, and not the note of
        // words no view is made of.
        assert!(!view_young_at(Some(Made(0)), 0));
        assert_ne!(Made(0), NoView);
        // Words no view is made of (the slot reads null): nothing to wait for.
        assert!(!view_young_at(Some(NoView), 0));
    }

    #[test]
    fn a_view_made_after_a_note_of_none_counts_from_its_making() {
        let (a, b) = ([1u32; 10], [2u32; 10]);
        let note = |viewed: &Vec<([u32; 10], super::ViewNote)>, w: &[u32; 10]| {
            viewed.iter().find(|(x, _)| x == w).map(|&(_, n)| n)
        };
        let mut viewed = Vec::new();
        // No texture yet for these words: nothing to wait for.
        note_view(&mut viewed, &a, NoView);
        assert_eq!(note(&viewed, &a), Some(NoView));
        assert!(!view_young_at(note(&viewed, &a), 0));
        // Then a view of them is made after all, with 7 submissions
        // started: it is young until the seventh finishes, never old by
        // the earlier note.
        note_view(&mut viewed, &a, Made(7));
        assert_eq!(note(&viewed, &a), Some(Made(7)));
        assert!(view_young_at(note(&viewed, &a), 6));
        assert!(!views_old_at(&viewed, 6));
        assert!(!view_young_at(note(&viewed, &a), 7));
        // The first making is kept: a later one, or a note of none, does
        // not move it.
        note_view(&mut viewed, &a, Made(12));
        note_view(&mut viewed, &a, NoView);
        assert_eq!(note(&viewed, &a), Some(Made(7)));
        // One entry per view words.
        note_view(&mut viewed, &b, NoView);
        note_view(&mut viewed, &b, NoView);
        assert_eq!(viewed.len(), 2);
    }

    #[test]
    fn held_under_wine_unwatched_on_windows_and_the_switch_decides_either_way() {
        let mode = |v: Option<&str>, wine| view_age_mode_of(v.map(OsStr::new), wine);
        assert_eq!(mode(None, true), VIEW_AGE_HELD);
        assert_eq!(mode(None, false), VIEW_AGE_UNWATCHED);
        assert_eq!(mode(Some("0"), true), VIEW_AGE_COUNTED);
        assert_eq!(mode(Some("0"), false), VIEW_AGE_COUNTED);
        assert_eq!(mode(Some("1"), false), VIEW_AGE_HELD);
        // The switch words, as cmd leaves them (`set XIAOHU_VIEW_AGE=0 && ...`).
        assert_eq!(mode(Some("0 "), true), VIEW_AGE_COUNTED);
        assert_eq!(mode(Some("OFF"), true), VIEW_AGE_COUNTED);
        assert_eq!(mode(Some(" on"), false), VIEW_AGE_HELD);
        // Empty or no switch word: the platform's default.
        assert_eq!(mode(Some(""), true), VIEW_AGE_HELD);
        assert_eq!(mode(Some(""), false), VIEW_AGE_UNWATCHED);
        assert_eq!(mode(Some("maybe"), true), VIEW_AGE_HELD);
        assert_eq!(mode(Some("maybe"), false), VIEW_AGE_UNWATCHED);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mips::{HANDLE, MipIdentity};

    fn shown(address: u64, mip_id: Option<MipIdentity>) -> Shown {
        Shown { address, key: [0; 14], view: [0; 10], mip_id }
    }

    #[test]
    fn placement_survives_registry_removal_until_unlock() {
        let _state = crate::host::test_retirement_state(0, 0);
        let handle = HANDLE | (0xfff1 << 24) | 0x50;
        let key = [3, 0, 0, 0, 256, 0, 256, 0x1_0001, 28, 1, 0, 0, 0, 0];
        let shape = handle_shape(&key, 0).expect("a plain texture has a layout");
        let (shown, shown_refs) = Hosted::counted_mip();
        let (waiting, waiting_refs) = Hosted::counted_mip();
        handle_shows(handle, key, 0, shape.clone(), shown.clone(), None);
        handle_shows(handle, key, 0, shape, waiting.clone(), None);
        drop((shown, waiting));
        let locked = with_registry(|r| {
            r.remove_entry(handle);
            (shown_refs(), waiting_refs())
        });
        assert_eq!(locked, ([2, 1], [2, 1]), "made, ahead and placement must survive REGISTRY");
        assert_eq!((shown_refs(), waiting_refs()), ([0, 0], [0, 0]));
    }

    #[test]
    fn placement_survives_replacement_before_publication_of_made() {
        use crate::pieces::test_support::counted_resource;

        let _state = crate::host::test_retirement_state(0, 0);
        let handle = HANDLE | (0xfff1 << 24) | 0x51;
        let key = [3, 0, 0, 0, 256, 0, 256, 0x1_0001, 28, 1, 0, 0, 0, 0];
        let shape = handle_shape(&key, 0).expect("a plain texture has a layout");
        let (ahead, resources) = counted_resource();
        let (piece, allocations) = counted_resource();
        let refs = || [resources.load(Relaxed), allocations.load(Relaxed)];
        let old = Hosted::never_made();
        assert!(old.ahead.set(Some((ahead, 1))).is_ok());
        assert!(old.placement.set(crate::texheap::Placement::test_piece(piece.into())).is_ok());
        handle_shows(handle, key, 0, shape.clone(), old.clone(), None);
        drop(old);
        let next = Hosted::never_made();
        handle_shows(handle, key, 0, shape, next.clone(), None);
        let submitted = Mutex::new([0u64; 2]);
        let guard = TextureLock::new(submitted.lock().unwrap());
        handle_sent(handle, &next);
        let locked = refs();
        drop(guard);
        handle_released(handle);
        assert_eq!(locked, [1, 1], "an unpublished make still owns a resource and its allocation");
        assert_eq!(refs(), [0, 0]);
    }

    #[test]
    fn same_mip_texture_matches_exact_identity_only() {
        let h1 = HANDLE | (1 << 24) | 10;
        let h2 = HANDLE | (2 << 24) | 11;
        let id_a = Some(MipIdentity::Content(0x1111, 5));
        let id_b = Some(MipIdentity::Content(0x1111, 6));
        let tex_a = Some(MipIdentity::Texinfo(0x5000));

        // Same Kind::Whole texture moving from handle h1 -> h2 matches by Content.
        assert!(is_same_mip_texture(h2, id_a, &shown(h1, id_a)));
        // Same texture via Texinfo fallback matches.
        assert!(is_same_mip_texture(h2, tex_a, &shown(h1, tex_a)));
        // Different texture on h2 does NOT match (0% false positives).
        assert!(!is_same_mip_texture(h2, id_b, &shown(h1, id_a)));
        assert!(!is_same_mip_texture(h2, tex_a, &shown(h1, id_a)));
        // None identity never matches across different handles, only same handle.
        assert!(!is_same_mip_texture(h2, None, &shown(h1, None)));
        assert!(is_same_mip_texture(h1, None, &shown(h1, None)));
        // Non-mip address never matches as a mip texture.
        assert!(!is_same_mip_texture(0x1000_0000, id_a, &shown(0x1000_0000, id_a)));
    }

    #[test]
    fn upload_bound_scales_on_16gb_ram() {
        const GIB: u64 = 1 << 30;
        assert_eq!(upload_bound_for(16 * GIB), 128 << 20);
        assert_eq!(upload_bound_for(19 * GIB), 128 << 20);
        assert_eq!(upload_bound_for(20 * GIB), 256 << 20);
        assert_eq!(upload_bound_for(32 * GIB), 256 << 20);
        assert_eq!(upload_bound_for(0), 256 << 20);
    }

    #[test]
    fn views_start_at_the_first_level_with_bytes() {
        // All there, or not read yet: the levels the view holds.
        assert_eq!(shown_from_levels(0, 0, 12), 0);
        assert_eq!(shown_from_levels(2, NEVER_READ, 12), 2);
        // Not even the smallest level: keep `held` (avoid transient 1x1 flat-color mip pop).
        assert_eq!(shown_from_levels(0, NONE_THERE, 12), 0);
        assert_eq!(shown_from_levels(2, NONE_THERE, 12), 2);
        assert_eq!(shown_from_levels(3, NONE_THERE, 10), 3);
        assert_eq!(shown_from_levels(0, NONE_THERE, 1), 0);
        assert_eq!(shown_from_levels(4, NONE_THERE, 4), 4);
        assert_eq!(shown_from_levels(0, NONE_THERE, 0), 0);
        // Finer levels lacking: from the first one with bytes.
        assert_eq!(shown_from_levels(0, 3, 12), 3);
        assert_eq!(shown_from_levels(2, 11, 12), 11);
        // Past the host texture's levels: as before.
        assert_eq!(shown_from_levels(2, 12, 12), 2);
    }

    #[test]
    fn ours_spans_computes_subpage_aliases_and_deduplicates_window_b() {
        // Empty write produces no spans.
        assert!(ours_spans(0x10_1000, 0, None, |_| vec![0x20_0000]).is_empty());

        // Single sub-page write with both a streamed window-B alias and an extra mapped view:
        // window-B returned by both `streamed_alias` and `aliases_of_block` must not duplicate,
        // and the third view gets only the exact sub-page `[other + 0x1000, +0x2000)`.
        let spans = ours_spans(0x10_1000, 0x2000, Some(0x20_1000), |page| {
            assert_eq!(page, 0x10_0000);
            vec![0x10_0000, 0x20_0000, 0x30_0000]
        });
        assert_eq!(
            spans,
            vec![(0x10_1000, 0x2000), (0x20_1000, 0x2000), (0x30_1000, 0x2000)]
        );

        // Multi-block write spanning 3 blocks (tail of block 1, full block 2, head of block 3):
        // contiguous alias blocks merge while discontiguous views preserve exact sub-page offsets.
        let multi = ours_spans(0x10_F000, 0x1_2000, Some(0x20_F000), |page| match page {
            0x10_0000 => vec![0x20_0000, 0x40_0000],
            0x11_0000 => vec![0x21_0000, 0x41_0000],
            0x12_0000 => vec![0x22_0000, 0x90_0000],
            _ => Vec::new(),
        });
        assert_eq!(
            multi,
            vec![
                (0x10_F000, 0x1_2000),
                (0x20_F000, 0x1_2000),
                (0x40_F000, 0x1_1000),
                (0x90_0000, 0x1000),
            ]
        );
    }

    #[test]
    fn waiting_mip_hold_and_staged_lookup_match_same_texture_only() {
        let h_old = HANDLE | (1 << 24) | 10;
        let h_new = HANDLE | (2 << 24) | 11;
        let h_other = HANDLE | (3 << 24) | 12;

        // 512x512 BC1_UNORM 2D texture with 10 mips (packed in key[7] high 16 bits, slices=1 in low 16).
        let mut resource = [0u32; 14];
        resource[0] = 3; // TEXTURE2D
        resource[4] = 512;
        resource[6] = 512;
        resource[7] = (10 << 16) | 1;
        resource[8] = 71; // BC1_UNORM
        resource[9] = 1; // SampleDesc.Count = 1
        let key = crate::resource::placed_desc_key(&resource);

        let mut old_view = [0u32; 10];
        old_view[0] = 71;
        old_view[1] = 4; // SRV TEXTURE2D
        old_view[4] = 2; // MostDetailedMip = 2
        old_view[5] = 8; // MipLevels = 8

        let mut new_desc = [0u32; 16];
        new_desc[0] = 71;
        new_desc[1] = 4;
        new_desc[4] = 0; // MostDetailedMip = 0 (upgraded!)
        new_desc[5] = 10;
        new_desc[10] = h_new as u32;
        new_desc[11] = (h_new >> 32) as u32;

        let id_a = Some(MipIdentity::Content(0xABCD, 42));
        let shown_old = Shown { address: h_old, key, view: old_view, mip_id: id_a };

        let mut reg = Registry::default();
        // Not in mip_creations yet: must not match.
        assert!(!same_waiting_mip(&reg, h_new, &key, &new_desc, &shown_old));

        // Registered in mip_creations (reads still in flight): same_texture matches.
        reg.mip_creations.insert(h_new, BTreeSet::new());
        assert!(same_waiting_mip(&reg, h_new, &key, &new_desc, &shown_old));

        // Completely different texture (1024x1024 BC7) must NOT match.
        let mut other_res = resource;
        other_res[4] = 1024;
        other_res[6] = 1024;
        other_res[8] = 98; // BC7_UNORM
        let other_key = crate::resource::placed_desc_key(&other_res);
        let mut other_desc = new_desc;
        other_desc[0] = 98;
        other_desc[10] = h_other as u32;
        other_desc[11] = (h_other >> 32) as u32;
        reg.mip_creations.insert(h_other, BTreeSet::new());
        assert!(!same_waiting_mip(&reg, h_other, &other_key, &other_desc, &shown_old));

        // Put a waiting entry for h_new and verify `find_with` behavior.
        let shape = handle_shape(&key, 0).expect("valid 512x512 BC1 shape");
        let hosted = Hosted::for_handle(&shape).expect("valid hosted desc");
        reg.waiting.entry(h_new).or_default().push(Entry {
            key,
            first: 0,
            serial: 1,
            kind: LEVELS,
            shape,
            hosted: hosted.clone(),
            last_write: Default::default(),
            mip_id: id_a,
            hash: None,
            frame: 1,
            #[cfg(feature = "diagnostics")]
            chain: Default::default(),
        });

        let view = View::Placed(false, resource, new_desc);
        assert!(matches!(find_with(&reg, &view, false, false).texture, Err(Miss::Creation)));
        let resolved = find_with(&reg, &view, true, false).texture.expect("waiting entry should resolve when allowed");
        assert!(Arc::ptr_eq(&resolved.0, &hosted));

        // wait_for_mip / take_creation_slots keep CREATION_SLOTS_COUNT synchronized.
        let slot = 0x1000_0040u64;
        reg.wait_for_mip(h_new, slot);
        assert!(reg.creation_slots.contains_key(&slot));
        let taken = reg.take_creation_slots(h_new);
        assert!(taken.contains(&slot));
        assert!(!reg.creation_slots.contains_key(&slot));

        // Stand-in reason classification.
        assert_eq!(classify_standin_reason(0, false), FL_NS_ADDR0);
        assert_eq!(classify_standin_reason(h_new, false), FL_NS_MIP_CREATION);
        assert_eq!(classify_standin_reason(h_new, true), FL_NS_OTHER);
        assert_eq!(classify_standin_reason(0x1000_0000, false), FL_NS_NO_ENTRY);
        assert_eq!(classify_standin_reason(0x1000_0000, true), FL_NS_OTHER);
    }

    #[test]
    fn make_once_initializes_strictly_once_and_caches_failure() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let cell: OnceLock<Option<u32>> = OnceLock::new();
        let calls = AtomicUsize::new(0);
        let first = make_once(&cell, || {
            calls.fetch_add(1, Ordering::Relaxed);
            Some(42)
        });
        assert_eq!(first, (Some(&42), true));
        let second = make_once(&cell, || {
            calls.fetch_add(1, Ordering::Relaxed);
            Some(99)
        });
        assert_eq!(second, (Some(&42), false));
        assert_eq!(calls.load(Ordering::Relaxed), 1);

        // Failure (`None`) is also cached and never retried.
        let fail_cell: OnceLock<Option<u32>> = OnceLock::new();
        let fail_calls = AtomicUsize::new(0);
        assert_eq!(
            make_once(&fail_cell, || {
                fail_calls.fetch_add(1, Ordering::Relaxed);
                None
            }),
            (None, false)
        );
        assert_eq!(
            make_once(&fail_cell, || {
                fail_calls.fetch_add(1, Ordering::Relaxed);
                Some(7)
            }),
            (None, false)
        );
        assert_eq!(fail_calls.load(Ordering::Relaxed), 1);

        // Concurrent threads racing see exactly one `created == true` and identical value.
        let shared = Arc::new(OnceLock::<Option<u32>>::new());
        let init_count = Arc::new(AtomicUsize::new(0));
        let winners = Arc::new(AtomicUsize::new(0));
        std::thread::scope(|s| {
            for _ in 0..8 {
                let shared = shared.clone();
                let init_count = init_count.clone();
                let winners = winners.clone();
                s.spawn(move || {
                    let (v, created) = make_once(&shared, || {
                        init_count.fetch_add(1, Ordering::Relaxed);
                        Some(123)
                    });
                    assert_eq!(v, Some(&123));
                    if created {
                        winners.fetch_add(1, Ordering::Relaxed);
                    }
                });
            }
        });
        assert_eq!(init_count.load(Ordering::Relaxed), 1);
        assert_eq!(winners.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn read_video_run_matches_read_title_and_handles_fault() {
        let src: Vec<u8> = (0..(128 * 1024)).map(|i| (i * 31 + 7) as u8).collect();
        let mut dst_kernel = vec![0u8; src.len()];
        let mut dst_in_place = vec![0u8; src.len()];
        assert!(crate::host::read_title(src.as_ptr(), &mut dst_kernel));
        assert!(read_video_run(src.as_ptr() as usize, &mut dst_in_place));
        assert_eq!(dst_in_place, dst_kernel);
        assert_eq!(dst_in_place, src);

        // Unmapped address faults in `copy_known` and cleanly returns false via fallback.
        let mut tiny = [0u8; 64];
        assert!(!read_video_run(0x1000, &mut tiny));
    }

    #[test]
    fn direct_copy_linear_video_matches_detile_and_handles_fault() {
        use windows::Win32::Graphics::Direct3D12::{D3D12_PLACED_SUBRESOURCE_FOOTPRINT, D3D12_SUBRESOURCE_FOOTPRINT};
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8_UNORM;
        use xiaohu_formats::texture::{Desc, Dimension, Layout, Swizzle};

        // Test both matching pitch (single copy) and padded row pitch (row-by-row).
        for (width, height, dst_pitch) in [(1024u32, 512u32, 1024u32), (1000u32, 512u32, 1024u32)] {
            let desc = Desc {
                dimension: Dimension::Tex2d,
                width,
                height,
                depth: 1,
                mips: 1,
                element_bytes: 1,
                block: 1,
                samples: 1,
                swizzle: Swizzle::LINEAR,
            };
            let layout = Layout::new(&desc).expect("linear layout");
            let src: Vec<u8> = (0..layout.size as usize).map(|i| (i.wrapping_mul(37) ^ (i >> 5)) as u8).collect();
            let total = dst_pitch as usize * height as usize;
            let parts = [crate::texture::Part {
                mip: 0,
                slice: 0,
                rows: height,
                footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: DXGI_FORMAT_R8_UNORM,
                        Width: width,
                        Height: height,
                        Depth: 1,
                        RowPitch: dst_pitch,
                    },
                },
            }];
            let mut ref_dst = vec![0xA5u8; total];
            let mut dir_dst = vec![0xA5u8; total];
            assert!(crate::texture::detile_into(&layout, &src, ref_dst.as_mut_ptr(), &parts));
            assert!(direct_copy_linear_video(src.as_ptr() as u64, &layout, dir_dst.as_mut_ptr(), &parts));
            assert_eq!(dir_dst, ref_dst, "mismatch for {width}x{height} dst_pitch={dst_pitch}");

            // Unmapped source address must cleanly return false so caller falls back.
            assert!(!direct_copy_linear_video(0x1000, &layout, dir_dst.as_mut_ptr(), &parts));
        }
    }

    #[test]
    fn bench_hot2b_video_direct_copy_wc() {
        use std::time::Instant;
        use windows::Win32::Graphics::Direct3D12::{D3D12_PLACED_SUBRESOURCE_FOOTPRINT, D3D12_SUBRESOURCE_FOOTPRINT};
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8_UNORM;
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, PAGE_WRITECOMBINE, VirtualAlloc, VirtualFree,
        };
        use xiaohu_formats::texture::{Desc, Dimension, Layout, Swizzle};

        // 3 Bink planes/frame = ~3.34 MB (e.g. 1920x580 = 1,113,600 B each, pitch 2048).
        let desc = Desc {
            dimension: Dimension::Tex2d,
            width: 1920,
            height: 580,
            depth: 1,
            mips: 1,
            element_bytes: 1,
            block: 1,
            samples: 1,
            swizzle: Swizzle::LINEAR,
        };
        let layout = Layout::new(&desc).expect("linear layout");
        let dst_pitch = (layout.mips[0].pitch).next_multiple_of(256);
        let total = dst_pitch as usize * 580;
        let parts = [crate::texture::Part {
            mip: 0,
            slice: 0,
            rows: 580,
            footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: DXGI_FORMAT_R8_UNORM,
                    Width: 1920,
                    Height: 580,
                    Depth: 1,
                    RowPitch: dst_pitch,
                },
            },
        }];
        let planes: Vec<Vec<u8>> = (0..3)
            .map(|p| (0..layout.size as usize).map(|i| (i ^ p) as u8).collect())
            .collect();
        let mut scratch = vec![0u8; layout.size as usize];
        // SAFETY: OS virtual allocation for WC upload buffer simulation.
        let wc = unsafe {
            VirtualAlloc(std::ptr::null(), total, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE | PAGE_WRITECOMBINE)
        } as *mut u8;
        assert!(!wc.is_null());

        const FRAMES: usize = 40;
        let t0 = Instant::now();
        for _ in 0..FRAMES {
            for p in &planes {
                assert!(crate::host::read_title(p.as_ptr(), &mut scratch));
                assert!(crate::texture::detile_into(&layout, &scratch, wc, &parts));
            }
        }
        let rpm_detile_ms = t0.elapsed().as_secs_f64() * 1000.0 / FRAMES as f64;

        let t1 = Instant::now();
        for _ in 0..FRAMES {
            for p in &planes {
                assert!(read_video_run(p.as_ptr() as usize, &mut scratch));
                assert!(crate::texture::detile_into(&layout, &scratch, wc, &parts));
            }
        }
        let inplace_detile_ms = t1.elapsed().as_secs_f64() * 1000.0 / FRAMES as f64;

        let t2 = Instant::now();
        for _ in 0..FRAMES {
            for p in &planes {
                assert!(direct_copy_linear_video(p.as_ptr() as u64, &layout, wc, &parts));
            }
        }
        let direct_ms = t2.elapsed().as_secs_f64() * 1000.0 / FRAMES as f64;

        eprintln!(
            "HOT2B_BENCH video_direct_copy [WC 3 planes]: rpm+detile={rpm_detile_ms:.4} ms/f, copy_known+detile={inplace_detile_ms:.4} ms/f, direct={direct_ms:.4} ms/f ({:.2}x vs rpm)",
            rpm_detile_ms / direct_ms
        );
        // SAFETY: freeing our test allocation.
        unsafe { VirtualFree(wc.cast(), 0, MEM_RELEASE) };
    }

    #[test]
    #[ignore]
    fn bench_video_read_in_place_ms_per_frame() {
        // Real game shape: 3 video planes/frame = 3.34 MB (e.g. ~1.11 MB/plane).
        const PLANE_BYTES: usize = 1_114_112;
        const PLANES_PER_FRAME: usize = 3;
        const FRAMES: usize = 200;
        let planes: Vec<Vec<u8>> = (0..PLANES_PER_FRAME)
            .map(|p| (0..PLANE_BYTES).map(|i| (i.wrapping_mul(17) ^ p) as u8).collect())
            .collect();
        let mut dst = vec![0u8; PLANE_BYTES];

        // Warmup.
        for p in &planes {
            assert!(crate::host::read_title(p.as_ptr(), &mut dst));
            assert!(read_video_run(p.as_ptr() as usize, &mut dst));
        }

        let t0 = std::time::Instant::now();
        for _ in 0..FRAMES {
            for p in &planes {
                assert!(crate::host::read_title(p.as_ptr(), &mut dst));
                std::hint::black_box(&dst[0]);
            }
        }
        let kernel_ms = t0.elapsed().as_secs_f64() * 1000.0 / FRAMES as f64;

        let t1 = std::time::Instant::now();
        for _ in 0..FRAMES {
            for p in &planes {
                assert!(read_video_run(p.as_ptr() as usize, &mut dst));
                std::hint::black_box(&dst[0]);
            }
        }
        let in_place_ms = t1.elapsed().as_secs_f64() * 1000.0 / FRAMES as f64;

        println!(
            "BENCH video_read_in_place (3 planes = {:.2} MB/frame): read_title(RPM)={kernel_ms:.4} ms/frame copy_known={in_place_ms:.4} ms/frame saved={:.4} ms/frame",
            (PLANE_BYTES * PLANES_PER_FRAME) as f64 / 1e6,
            kernel_ms - in_place_ms
        );
    }

    /// A release moves a slot from one map to the other. All the while the
    /// slot is the registry's, and a thread that asks the filter with no lock
    /// must be told so.
    #[test]
    fn a_slot_whose_texture_goes_is_never_read_as_absent() {
        let handle = 0x1000_0000_4a60u64;
        let hosted = Hosted::never_made();
        // The run's filter, maps of the test's own. (Its counts change only
        // under the registry's lock; asking them takes none.)
        let _counts = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
        let mut r = Registry { track_global: true, ..Registry::default() };
        r.by_handle.insert(handle, shown(0x7000, None));
        r.filter_inc(handle);
        let done = AtomicBool::new(false);
        let absent = std::thread::scope(|s| {
            let asked = s.spawn(|| {
                let mut absent = 0u64;
                while !done.load(Relaxed) {
                    absent += u64::from(slot_definitely_absent(handle));
                }
                absent
            });
            for _ in 0..200_000 {
                Registry::lingers(&mut r.by_handle, &mut r.lingering, true, handle, &hosted);
                // Back, with the counts left alone.
                let (shown, _) = r.lingering.remove(&handle).expect("it lingers");
                r.by_handle.insert(handle, shown);
            }
            done.store(true, Relaxed);
            asked.join().unwrap()
        });
        assert_eq!(absent, 0);
        let count = || SLOT_FILTER_BUCKETS[slot_filter_bucket(handle)].load(Relaxed);
        let one = count();
        // One that lingered already was counted twice, and is counted once.
        r.lingering.insert(handle, (shown(0x7000, None), hosted.clone()));
        r.filter_inc(handle);
        assert_eq!(count(), one + 1);
        Registry::lingers(&mut r.by_handle, &mut r.lingering, true, handle, &hosted);
        assert_eq!(count(), one);
        assert!(r.by_handle.is_empty() && r.lingering.contains_key(&handle));
        // A slot of neither map: nothing.
        Registry::lingers(&mut r.by_handle, &mut r.lingering, true, handle, &hosted);
        assert_eq!(count(), one);
        r.forget_slot(handle);
        assert_eq!(count(), one - 1);
    }

    #[test]
    fn cpui_not_shown_filter_correctness_and_microbench() {
        use std::hint::black_box;
        use std::time::Instant;

        // 1. Verify exact filter consistency on the global REGISTRY for creation_slots.
        let mip_handle = 0xDEAD_0000_0001u64;
        let slot_a = 0x1000_0000_0020u64;
        let slot_b = 0x1000_0000_0040u64;
        with_registry(|r| {
            r.mip_creations.insert(mip_handle, BTreeSet::new());
            r.wait_for_mip(mip_handle, slot_a);
            r.wait_for_mip(mip_handle, slot_b);
        });
        assert!(!slot_definitely_absent(slot_a), "present creation_slot must not report absent");
        assert!(!slot_definitely_absent(slot_b), "present creation_slot must not report absent");

        // `not_shown` must remove slot_a even with the fast filter enabled.
        not_shown(slot_a);
        with_registry(|r| {
            assert!(!r.creation_slots.contains_key(&slot_a));
            assert!(r.creation_slots.contains_key(&slot_b));
            let taken = r.take_creation_slots(mip_handle);
            assert!(taken.contains(&slot_b));
            assert!(!r.creation_slots.contains_key(&slot_b));
        });

        // 2. Microbenchmark: simulate 8,000 live registry texture slots + 100k non-registry
        //    `not_shown` calls (CBV / buffer SRV / sampler / null descriptor writes).
        const LIVE_SLOTS: usize = 8_000;
        const PROBES: usize = 100_000;
        let mut legacy_by_handle = BTreeMap::<u64, u64>::new();
        let legacy_lingering = BTreeMap::<u64, u64>::new();
        let legacy_creation = BTreeMap::<u64, u64>::new();
        let mut fast_by_handle = crate::host::FastMap::<u64, u64>::default();
        let fast_lingering = crate::host::FastMap::<u64, u64>::default();
        let fast_creation = crate::host::FastMap::<u64, u64>::default();
        let buckets: Vec<std::sync::atomic::AtomicU16> =
            (0..SLOT_FILTER_LEN).map(|_| std::sync::atomic::AtomicU16::new(0)).collect();
        for i in 0..LIVE_SLOTS as u64 {
            let h = 0x2000_0000_0000u64 + i * 32;
            legacy_by_handle.insert(h, i);
            fast_by_handle.insert(h, i);
            buckets[slot_filter_bucket(h)].fetch_add(1, Relaxed);
        }
        let legacy_mu = Mutex::new((legacy_by_handle, legacy_lingering, legacy_creation));
        let fast_mu = Mutex::new((fast_by_handle, fast_lingering, fast_creation));

        let t0 = Instant::now();
        let mut removed_old = 0usize;
        for i in 0..PROBES as u64 {
            let h = 0x3000_0000_0000u64 + i * 32;
            let mut g = legacy_mu.lock().unwrap();
            removed_old += usize::from(g.2.remove(&h).is_some());
            removed_old += usize::from(g.1.remove(&h).is_some());
            removed_old += usize::from(g.0.remove(&h).is_some());
        }
        let legacy_ns = t0.elapsed().as_nanos() as f64 / PROBES as f64;
        black_box(removed_old);

        let t1 = Instant::now();
        let mut removed_new = 0usize;
        let mut skipped = 0usize;
        for i in 0..PROBES as u64 {
            let h = 0x3000_0000_0000u64 + i * 32;
            if buckets[slot_filter_bucket(h)].load(std::sync::atomic::Ordering::Acquire) == 0 {
                skipped += 1;
                continue;
            }
            let mut g = fast_mu.lock().unwrap();
            if !g.2.is_empty() {
                removed_new += usize::from(g.2.remove(&h).is_some());
            }
            if !g.1.is_empty() {
                removed_new += usize::from(g.1.remove(&h).is_some());
            }
            removed_new += usize::from(g.0.remove(&h).is_some());
        }
        let fast_ns = t1.elapsed().as_nanos() as f64 / PROBES as f64;
        black_box((removed_new, skipped));
        assert_eq!(removed_old, removed_new);
        eprintln!(
            "CPUI_BENCH texevents_not_shown (8k live, 100k misses, {:.1}% lock-skip): legacy={legacy_ns:.1} ns/call fast={fast_ns:.1} ns/call ({:.2}x)",
            100.0 * skipped as f64 / PROBES as f64,
            legacy_ns / fast_ns.max(0.01)
        );
    }

    #[test]
    fn cpuf_texevents_find_for_hold_matches_legacy_and_bench() {
        // Populate a 2,048-entry BTreeMap mimicking in-game placed textures and compare
        // legacy (find + duplicate r.entries.get) vs fused single-lookup find_for_hold.
        let r = Registry::default();
        let make_desc = |addr: u64| -> [u32; 16] {
            let mut d = [0u32; 16];
            d[0] = 28; // RGBA8
            d[1] = 4; // 2D
            d[4] = 0;
            d[5] = 1;
            d[10] = addr as u32;
            d[11] = (addr >> 32) as u32;
            d
        };
        // Test all non-entry miss paths (addr=0, handle miss, plain miss) directly against find().
        let res_words = [1u32, 0, 256, 0, 256, 1, 1, 28, 1, 0, 0, 0, 0, 0];
        let key = crate::resource::placed_desc_key(&res_words);
        for addr in [0u64, 0x1000_0000, crate::mips::HANDLE | 0x100] {
            let desc = make_desc(addr);
            let view = View::Placed(false, res_words, desc);
            let f_old = find(&r, &view);
            let m_old = r.entries.get(&addr).filter(|e| e.key == key).map(|e| e.mip_id);
            let (f_new, m_new) = find_for_hold(&r, addr, &key, &desc);
            assert_eq!(f_old.texture.is_ok(), f_new.texture.is_ok());
            assert_eq!(f_old.miss, f_new.miss);
            assert_eq!(f_old.clamped, f_new.clamped);
            assert_eq!(m_old.is_some(), m_new.is_some());
        }

        // Microbenchmark lookup cost on a 2,048-entry BTreeMap (miss path: 2x lookup vs 1x lookup).
        // Populate waiting/by_handle/entries? Since Entry requires Hosted (ID3D12Resource),
        // measure the BTreeMap<u64, u64> lookup + placed_desc_key delta directly + miss find_for_hold.
        let mut map: BTreeMap<u64, [u32; 14]> = BTreeMap::new();
        for i in 0..2048u64 {
            map.insert(0x4000_0000 + i * 0x10000, key);
        }
        let iters = 300_000usize;
        let t0 = std::time::Instant::now();
        let mut old_hits = 0usize;
        for i in 0..iters {
            let addr = 0x4000_0000 + ((i & 2047) as u64) * 0x10000;
            let k1 = crate::resource::placed_desc_key(std::hint::black_box(&res_words));
            let k2 = crate::resource::placed_desc_key(std::hint::black_box(&res_words));
            let h1 = map.get(std::hint::black_box(&addr)).is_some_and(|k| *k == k1);
            let h2 = map.get(std::hint::black_box(&addr)).is_some_and(|k| *k == k2);
            old_hits += usize::from(h1 && h2);
        }
        let dt_old = t0.elapsed();

        let t1 = std::time::Instant::now();
        let mut new_hits = 0usize;
        for i in 0..iters {
            let addr = 0x4000_0000 + ((i & 2047) as u64) * 0x10000;
            let k1 = crate::resource::placed_desc_key(std::hint::black_box(&res_words));
            let h1 = map.get(std::hint::black_box(&addr)).is_some_and(|k| *k == k1);
            new_hits += usize::from(h1);
        }
        let dt_new = t1.elapsed();
        assert_eq!(old_hits, new_hits);
        eprintln!(
            "BENCH_CPUF texevents::hold BTreeMap lookup (2048 entries, {iters} calls): old_2x={:.2} ns/call new_1x={:.2} ns/call speedup={:.2}x",
            dt_old.as_nanos() as f64 / iters as f64,
            dt_new.as_nanos() as f64 / iters as f64,
            dt_old.as_secs_f64() / dt_new.as_secs_f64().max(1e-9),
        );
    }
}

#[cfg(test)]
mod make_ahead_tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use std::sync::{Arc, OnceLock, mpsc};
    use std::time::Duration;

    use super::{
        AGAIN_REST_MS, RetryPace, Bytes, Entry, GIVEN_UP_MS, HAS_OBJECTS, Hosted, HostedMaking, HostedTurn, LandingWait, Late, NEW, Pending, QUEUE,
        Queue, Ready, Taken, Tried, Tries, WaitingFlag, ahead_or_now, allocator_failure_is_permanent,
        drop_for_release, settle_miss, shape, take_objects, take_written, tries_at_landing, try_ahead,
        with_registry,
    };

    /// How long a test waits for another thread before it fails: far past
    /// any scheduling delay, so a broken wait fails instead of hanging.
    const BOUND: Duration = Duration::from_secs(60);

    #[test]
    fn only_full_object_copies_of_the_same_generation_in_one_drain_are_superseded() {
        let host = Arc::new(0x1000u64);
        let other = Arc::new(*host);
        let copy = |subresource, full| super::ObjectCopy {
            subresource,
            full,
            footprint: Default::default(),
            #[cfg(feature = "diagnostics")]
            rows: 1,
        };
        let mut batch = [
            (host.clone(), vec![copy(0, true)]),
            (host.clone(), vec![copy(3, true), copy(0, true), copy(2, false), copy(1, true)]),
            (other, vec![copy(0, true)]),
            (host.clone(), vec![copy(0, true), copy(2, true), copy(3, false)]),
        ];
        super::discard_superseded(batch.iter_mut().map(|(h, c)| (&*h, c)));
        let kept = batch.each_ref().map(|(_, c)| c.iter().map(|p| p.subresource).collect::<Vec<_>>());
        assert_eq!(kept, [vec![], vec![3, 2, 1], vec![0], vec![0, 2, 3]]);
        let mut next = vec![copy(0, true)];
        super::discard_superseded(std::iter::once((&host, &mut next)));
        assert_eq!(next.len(), 1);
    }

    #[test]
    fn a_need_during_a_try_ahead_takes_its_value_and_makes_none() {
        let cell = OnceLock::<Option<u32>>::new();
        let (started_tx, started) = mpsc::channel();
        let (release, release_rx) = mpsc::channel::<()>();
        let (asking_tx, asking) = mpsc::channel();
        let cell = &cell;
        std::thread::scope(|s| {
            let trying = s.spawn(move || {
                let made = || {
                    started_tx.send(()).expect("the test waits");
                    release_rx.recv_timeout(BOUND).expect("the test releases the try");
                    Some(7)
                };
                try_ahead(cell, made).1
            });
            started.recv_timeout(BOUND).expect("the try ahead starts");
            let needing = s.spawn(move || {
                asking_tx.send(()).expect("the test waits");
                ahead_or_now(cell, || panic!("a second make while the first is in the air"))
            });
            asking.recv_timeout(BOUND).expect("the need asks");
            release.send(()).expect("the try waits");
            assert!(trying.join().expect("the try ends"), "the try ahead ran its make");
            assert_eq!(needing.join().expect("the need made nothing itself"), (Some(7), true));
        });
    }

    #[test]
    fn a_try_ahead_that_gave_nothing_leaves_the_make_to_the_need() {
        let cell = OnceLock::<Option<u32>>::new();
        assert_eq!(try_ahead(&cell, || None), (&None, true));
        // Not tried again ahead: the next make is the need's.
        assert_eq!(try_ahead(&cell, || panic!("tried ahead twice")), (&None, false));
        assert_eq!(ahead_or_now(&cell, || Some(3)), (Some(3), false));
    }

    #[test]
    fn a_need_that_comes_first_makes_it_and_no_try_ahead_follows() {
        let cell = OnceLock::<Option<u32>>::new();
        assert_eq!(ahead_or_now(&cell, || Some(1)), (Some(1), false));
        assert_eq!(try_ahead(&cell, || panic!("made ahead after the need")), (&None, false));
        // The host had no memory at the need: that is the need's to say.
        let none = OnceLock::<Option<u32>>::new();
        assert_eq!(ahead_or_now(&none, || None), (None, false));
    }

    #[test]
    fn a_value_made_ahead_is_the_one_a_later_need_gets() {
        let cell = OnceLock::<Option<u32>>::new();
        assert_eq!(try_ahead(&cell, || Some(9)), (&Some(9), true));
        assert_eq!(ahead_or_now(&cell, || panic!("made again")), (Some(9), true));
    }

    #[test]
    fn allocator_unavailability_does_not_settle_a_hosted_miss() {
        assert!(!allocator_failure_is_permanent(false, false));
        assert!(!allocator_failure_is_permanent(false, true));
        assert!(allocator_failure_is_permanent(true, true));
    }

    /// The card gives nothing.
    fn full() -> (Option<u32>, bool) {
        (None, true)
    }

    fn not_asked() -> (Option<u32>, bool) {
        panic!("the card was asked")
    }

    fn came(pace: &RetryPace) -> [u64; 3] {
        pace.came.each_ref().map(|n| n.load(Relaxed))
    }

    #[test]
    fn a_texture_a_worker_found_no_memory_for_is_tried_once_more_by_the_one_that_needs_it() {
        let pace = RetryPace::new();
        let tries = Tries::default();
        assert_eq!(tries.make(false, true, &pace, || 0, full), Tried::NotYet, "a worker's failure is no verdict");
        assert_eq!(tries.make(false, true, &pace, || 0, not_asked), Tried::NotYet, "no worker tries twice");
        assert_eq!(tries.make(true, true, &pace, || 0, || (Some(7), true)), Tried::Made(7));
        assert_eq!(came(&pace), [1, 0, 0]);

        // Refused again: settled, and no third try.
        let tries = Tries::default();
        assert_eq!(tries.make(false, true, &pace, || 0, full), Tried::NotYet);
        assert_eq!(tries.make(true, true, &pace, || 0, full), Tried::Never);
        assert_eq!(came(&pace), [1, 1, 0]);
    }

    #[test]
    fn a_reader_that_holds_the_bytes_asks_a_full_card_again_and_not_for_ever() {
        use std::cell::Cell;
        let clock = Cell::new(10_000u64);
        let (at, held, busy) = (LandingWait::new(), Cell::new(false), Cell::new(false));
        let pace = RetryPace::new();
        // The card is full for `refusals` tries: what came, how often it was
        // asked, the ms stood, and whether the texture is settled.
        let land = |refusals: u32, retry: bool| {
            let tries = Tries::default();
            // A worker found the card full before the bytes had landed.
            if retry {
                assert_eq!(tries.make(false, retry, &pace, || clock.get(), full), Tried::NotYet);
            }
            let (asked, stood, settled) = (Cell::new(0u32), Cell::new(0u64), Cell::new(false));
            let one = || {
                let tried = tries.make_at_landing(retry, || {
                    asked.set(asked.get() + 1);
                    if asked.get() > refusals { (Some(true), true) } else { (None, true) }
                });
                settled.set(!matches!(tried, Tried::NotYet | Tried::Short));
                tried
            };
            let wait = |ms: u64| {
                clock.set(clock.get() + ms);
                stood.set(stood.get() + ms);
            };
            let made = tries_at_landing(&at, || held.get(), || clock.get(), one, wait);
            assert_eq!(at.taken.load(Relaxed), busy.get(), "only its own turn is over");
            (made, asked.get(), stood.get(), settled.get())
        };
        assert_eq!(land(0, true), (Some(true), 1, 0, true), "room: made at once");
        assert_eq!(land(3, true), (Some(true), 4, 35, true), "room after three waits");
        assert_eq!(land(u32::MAX, true), (None, 7, 315, false), "given up");
        assert_eq!(land(u32::MAX, true), (None, 1, 0, false), "behind a round in vain nobody stands");
        assert_eq!(land(0, true), (Some(true), 1, 0, true), "but each is tried");
        clock.set(clock.get() + GIVEN_UP_MS);
        assert_eq!(land(1, true), (Some(true), 2, 5, true));
        // Room only after a while: the next ones do not stand as long one after the other.
        assert_eq!(land(4, true), (Some(true), 5, 75, true));
        assert_eq!(land(1, true), (None, 1, 0, false));
        clock.set(clock.get() + 3 * 75);
        assert_eq!(land(1, true), (Some(true), 2, 5, true));
        // Another reader waits already, or the title waits for the reads: one try each.
        busy.set(true);
        at.taken.store(true, Relaxed);
        assert_eq!(land(1, true), (None, 1, 0, false));
        assert_eq!(land(0, true), (Some(true), 1, 0, true));
        busy.set(false);
        at.taken.store(false, Relaxed);
        held.set(true);
        assert_eq!(land(1, true), (None, 1, 0, false));
        held.set(false);
        // A pause that starts during a wait cancels the remaining waits
        // without charging the next reader for a full failed round.
        let before = at.rest.load(Relaxed);
        let made = tries_at_landing(&at, || held.get(), || clock.get(), || Tried::Short, |ms| {
            assert_eq!(ms, 5);
            held.set(true);
        });
        assert_eq!(made, None);
        assert!(held.get());
        assert!(!at.taken.load(Relaxed));
        assert_eq!(at.rest.load(Relaxed), before);
        held.set(false);
        assert_eq!(land(1, true), (Some(true), 2, 5, true));
        // Without the second tries (`XIAOHU_BG_TEX_RETRY=0`) the first is the verdict.
        assert_eq!(land(1, false), (Some(false), 1, 0, true));
        assert_eq!(came(&pace), [0, 0, 0], "none of them is a second try by one that needs it");

        // With no allocator yet there is nothing to wait for.
        let tries = Tries::default();
        let one = || tries.make_at_landing(true, || (None, false));
        assert_eq!(tries_at_landing(&at, || false, || u64::MAX, one, |_| panic!("waited")), Some(false));
    }

    /// The reader gave up: nobody makes an empty texture later, and one that was
    /// made meanwhile stays. The frame's own second tries are not held back by it.
    #[test]
    fn a_texture_given_up_is_settled_without_another_try() {
        let hosted = Hosted::never_made_shell();
        let before = came(&super::RETRY_PACE);
        hosted.tries.short.store(true, Relaxed);
        hosted.give_up();
        assert!(hosted.settled() && hosted.unmade());
        hosted.give_up();
        assert_eq!(came(&super::RETRY_PACE), before);

        let (made, _) = Hosted::counted_mip();
        made.give_up();
        assert!(made.settled() && !made.unmade());
    }

    /// Two reads of one texture land at a time. What the one's try comes to, in
    /// between, does not end the other's wait for memory.
    #[test]
    fn two_readers_of_one_texture_each_wait_for_the_card() {
        use std::cell::Cell;
        let (clock, tries) = (Cell::new(10_000u64), Tries::default());
        let at = LandingWait::new();
        let (asked, stood) = (Cell::new(0u32), Cell::new(0u64));
        let one = || {
            asked.set(asked.get() + 1);
            let tried = tries.make_at_landing(true, || if asked.get() > 3 { (Some(true), true) } else { (None, true) });
            // The other reader begins, and the allocator is not there for it.
            let other = || tries.make_at_landing(true, || (None, false));
            assert_eq!(tries_at_landing(&at, || false, || clock.get(), other, |_| panic!("waited")), Some(false));
            tried
        };
        let wait = |ms| {
            clock.set(clock.get() + ms);
            stood.set(stood.get() + ms);
        };
        assert_eq!(tries_at_landing(&at, || false, || clock.get(), one, wait), Some(true));
        assert_eq!((asked.get(), stood.get()), (4, 35));
        // The one that needs it after them all has its own try still, once.
        let pace = RetryPace::new();
        assert_eq!(tries.make(false, true, &pace, || 0, not_asked), Tried::NotYet);
        assert_eq!(tries.make(true, true, &pace, || 0, full), Tried::Never);
    }

    #[test]
    fn without_the_switch_a_workers_failure_settles_the_texture() {
        let pace = RetryPace::new();
        assert_eq!(Tries::default().make(false, false, &pace, || 0, full), Tried::Never);
        assert_eq!(came(&pace), [0, 0, 0]);
        assert!(pace.due(0));
    }

    #[test]
    fn a_first_try_by_the_one_that_needs_it_is_neither_held_back_nor_counted() {
        let pace = RetryPace::new();
        pace.failed(0);
        assert_eq!(Tries::default().make(true, true, &pace, || 1, || (Some(7), true)), Tried::Made(7));
        assert_eq!(Tries::default().make(true, true, &pace, || 1, full), Tried::Never);
        assert_eq!(came(&pace), [0, 0, 0]);
    }

    #[test]
    fn a_missing_allocator_is_no_try() {
        let pace = RetryPace::new();
        let tries = Tries::default();
        for needed in [false, true, false] {
            assert_eq!(tries.make(needed, true, &pace, || 0, || (None::<u32>, false)), Tried::NotYet);
        }
        assert_eq!(tries.make(false, true, &pace, || 0, || (Some(7), true)), Tried::Made(7));
        assert_eq!(came(&pace), [0, 0, 0]);
    }

    #[test]
    fn a_full_card_is_asked_again_a_few_times_a_second_at_most() {
        let pace = RetryPace::new();
        let asked = std::cell::Cell::new(0u64);
        let textures = 10 * 1000;
        // Ten a millisecond for a second, each found wanting by a worker first.
        for i in 0..textures {
            let tries = Tries::default();
            assert_eq!(tries.make(false, true, &pace, || i / 10, full), Tried::NotYet);
            let again = tries.make(true, true, &pace, || i / 10, || {
                asked.set(asked.get() + 1);
                full()
            });
            assert_eq!(again, Tried::Never, "settled, tried or not: its bytes are gone");
        }
        assert_eq!(asked.get(), 1000 / AGAIN_REST_MS);
        assert_eq!(came(&pace), [0, asked.get(), textures - asked.get()]);

        // Memory again: every one is made, with no rest between them.
        for _ in 0..3 {
            let tries = Tries::default();
            assert_eq!(tries.make(false, true, &pace, || 1000, full), Tried::NotYet);
            assert_eq!(tries.make(true, true, &pace, || 1000, || (Some(7), true)), Tried::Made(7));
        }
    }

    #[test]
    fn the_rest_counts_from_the_end_of_a_slow_refusal() {
        let pace = RetryPace::new();
        let clock = std::cell::Cell::new(100);
        let tries = Tries::default();
        assert_eq!(tries.make(false, true, &pace, || clock.get(), full), Tried::NotYet);
        let again = tries.make(true, true, &pace, || clock.get(), || {
            clock.set(900);
            full()
        });
        assert_eq!(again, Tried::Never);
        assert!(!pace.due(900 + AGAIN_REST_MS - 1));
        assert!(pace.due(900 + AGAIN_REST_MS));
    }

    /// A texture to make: whose turn it is, and what a maker settled.
    #[derive(Default)]
    struct Shared {
        making: HostedMaking,
        made: OnceLock<u32>,
    }

    impl Shared {
        fn turn(&self) -> HostedTurn<'_, u32> {
            self.making.turn(|| self.made.get().copied())
        }
    }

    /// Asks for a turn on a thread of its own, told of on the first channel,
    /// and sends what it got on the second: the settled value, or none for a
    /// turn to make.
    fn ask(shared: &Arc<Shared>) -> (mpsc::Receiver<()>, mpsc::Receiver<Option<u32>>) {
        let (asking_tx, asking) = mpsc::channel();
        let (got_tx, got) = mpsc::channel();
        let shared = Arc::clone(shared);
        std::thread::spawn(move || {
            let _ = asking_tx.send(());
            let settled = match shared.turn() {
                HostedTurn::Settled(value) => Some(value),
                HostedTurn::Make(_making) => None,
            };
            let _ = got_tx.send(settled);
        });
        (asking, got)
    }

    #[test]
    fn a_need_during_a_make_waits_for_it_and_gets_its_texture() {
        let shared = Arc::new(Shared::default());
        let HostedTurn::Make(making) = shared.turn() else { panic!("nothing is made yet") };
        let (asking, got) = ask(&shared);
        asking.recv_timeout(BOUND).expect("the second need asks");
        assert_eq!(got.try_recv(), Err(mpsc::TryRecvError::Empty));
        shared.made.set(7).expect("made once");
        drop(making);
        assert_eq!(got.recv_timeout(BOUND), Ok(Some(7)));
        assert!(matches!(shared.turn(), HostedTurn::Settled(7)));
    }

    #[test]
    fn a_make_that_settles_nothing_gives_the_turn_to_a_need_that_waits() {
        let shared = Arc::new(Shared::default());
        let HostedTurn::Make(making) = shared.turn() else { panic!("nothing is made yet") };
        let (asking, got) = ask(&shared);
        asking.recv_timeout(BOUND).expect("the second need asks");
        drop(making);
        assert_eq!(got.recv_timeout(BOUND), Ok(None));
    }

    #[test]
    fn a_make_that_unwinds_releases_every_need_that_waits() {
        let shared = Arc::new(Shared::default());
        let mut waiting = Vec::new();
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let HostedTurn::Make(_making) = shared.turn() else { panic!("nothing is made yet") };
            waiting.extend([ask(&shared), ask(&shared)]);
            for (asking, _) in &waiting {
                asking.recv_timeout(BOUND).expect("a need asks");
            }
            panic!("injected hosted texture make panic");
        }));
        assert!(panic.is_err());
        for (_, got) in &waiting {
            assert_eq!(got.recv_timeout(BOUND), Ok(None));
        }
    }

    /// An upload at `address`, in `state`, of a texture that is not made:
    /// settled as one the host had no memory for if `unmade`.
    fn upload(address: u64, unmade: bool, state: Bytes) -> Arc<Late> {
        let hosted = Hosted::never_made_shell();
        if unmade {
            let _ = hosted.made.set(None);
        }
        // A 2D texture, 256x256, one slice, one level, RGBA8.
        let key = [3, 0, 0, 0, 256, 0, 256, 0x1_0001, 28, 1, 0, 0, 0, 0];
        let shape = shape(&key, 0, false).expect("a plain texture has a layout");
        let late = Late::new(hosted, shape, address);
        *late.state() = state;
        late
    }

    /// A drain leaves out the uploads that bring no bytes to a texture that
    /// needs no move: one never made that nothing holds any more, and one sent
    /// before. The others are moved to the state their slots read them in.
    #[test]
    fn uploads_without_bytes_are_left_out_where_the_texture_needs_no_move() {
        use super::nothing_to_send;
        let _retire = crate::host::test_retirement_lock();
        let gone = || {
            let late = upload(0x4000, false, Bytes::Dropped);
            late.hosted.enter();
            assert!(!nothing_to_send(&late.hosted), "an entry's: its slots are made later");
            late.hosted.leave();
            late
        };
        assert!(nothing_to_send(&gone().hosted));
        // A slot, a view or a maker holds it still.
        let late = gone();
        let slot = late.hosted.clone();
        assert!(!nothing_to_send(&late.hosted));
        drop(slot);
        assert!(nothing_to_send(&late.hosted));
        // Bytes that could not be read, of a texture still loaded.
        assert!(!nothing_to_send(&upload(0x4000, false, Bytes::Read(None, 0)).hosted));

        // Made, and no drain has moved it: it is in the state it was made in.
        let made = Hosted::with_test_texture(crate::pieces::test_support::counted_resource().0, 1);
        made.enter();
        made.leave();
        assert!(!nothing_to_send(&made));
        // Moved, but the submission readers go by is not told yet.
        made.drained();
        assert!(!nothing_to_send(&made));
        made.set_sent(7);
        assert!(nothing_to_send(&made));
    }

    #[test]
    fn full_detile_pool_leaves_upload_for_take() {
        use crate::pieces::test_support::counted_resource;

        // take drains the process-wide queue. Isolate the fake mapped arena
        // and the worker (which lives until process exit) from other tests.
        const CHILD: &str = "TEXEVENTS_FULL_POOL_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "texevents::make_ahead_tests::full_detile_pool_leaves_upload_for_take"])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(
                out.status.success() && String::from_utf8_lossy(&out.stdout).contains("test result: ok. 1 passed"),
                "isolated drain failed: {out:?}"
            );
            return;
        }

        // Hold the worker before its first pop so the one slot stays full.
        let gate = Arc::new(std::sync::Mutex::new(()));
        let held = gate.lock().unwrap();
        let start = gate.clone();
        let pool = crate::work_queue::spawn_pool(
            "test-detile",
            1,
            Some(1),
            super::LATE_BACKLOG,
            move |_name| drop(start.lock().unwrap()),
            |_| {},
        )
        .expect("one detile worker");
        assert!(pool.push(std::sync::Weak::new()));

        let source = vec![0x5au8; 256 * 256 * 4];
        let template = upload(source.as_ptr() as u64, false, Bytes::Waiting);
        let shape = template.shape.clone();
        assert_eq!(shape.size, source.len());
        let mut footprint = super::D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        footprint.Footprint.Width = 256;
        footprint.Footprint.Height = 256;
        footprint.Footprint.Depth = 1;
        footprint.Footprint.RowPitch = 1024;
        let part = crate::texture::Part { mip: 0, slice: 0, footprint, rows: 256 };
        assert!(shape
            .footprints
            .set(Some(super::Footprints {
                parts: vec![part],
                subresources: vec![0],
                total: source.len() as u64,
            }))
            .is_ok());
        let hosted = Hosted::with_test_texture(counted_resource().0, source.len() as u64);
        let late = Late::new(hosted.clone(), shape, template.address);
        let mut memory = vec![0u8; super::ARENA as usize];
        super::with_queue(|q| {
            q.arena = Some(super::Arena {
                buffer: counted_resource().0,
                data: memory.as_mut_ptr(),
                used: 0,
                len: super::ARENA,
            });
        });
        super::send_late_to_pool(late.clone(), 0, Some(&pool));
        #[cfg(feature = "diagnostics")]
        assert_eq!(super::FRAME[super::POOL_SKIPPED].load(Relaxed), 1);
        super::with_queue(|q| {
            assert_eq!(q.uploads.len(), 1);
            assert!(Arc::ptr_eq(&q.uploads[0].late, &late));
        });
        assert!(matches!(*late.state(), Bytes::Waiting));
        drop(held);

        let drained = super::take().expect("the drain reads the refused job");
        assert_eq!(drained.uploads.len(), 1);
        let upload = &drained.uploads[0];
        assert!(Arc::ptr_eq(&upload.hosted, &hosted));
        let (_, copies) = upload.copies().expect("detiled upload");
        assert_eq!(copies.len(), 1);
        let offset = copies[0].1.Offset as usize;
        assert_eq!(&memory[offset..offset + source.len()], source.as_slice());
        assert_eq!(hosted.queued.load(Relaxed), 0);
        assert!(super::take().is_none());
        // Uploads without bytes, in one drain: of a texture never made that
        // left the registry, of one never made that is loaded, of one a drain
        // has sent, and of the one above, which none has.
        // (`upload` is a variable here.)
        let dead = self::upload(0x5000, false, Bytes::Dropped);
        dead.hosted.leave();
        let loaded = self::upload(0x6000, false, Bytes::Read(None, 0));
        let sent = Hosted::with_test_texture(counted_resource().0, 1);
        sent.set_sent(1);
        let idle = [
            dead,
            loaded.clone(),
            Late::new(sent, template.shape.clone(), 0x7000),
            Late::new(hosted.clone(), late.shape.clone(), late.address),
        ];
        let drain = || {
            for late in &idle {
                if matches!(*late.state(), Bytes::Waiting) {
                    *late.state() = Bytes::Dropped;
                }
                late.hosted.queued.fetch_add(1, Relaxed);
                super::with_queue(|q| q.uploads.push(super::Pending { late: late.clone(), frame: 0 }));
            }
            super::take().expect("textures to move")
        };
        // Without `XIAOHU_TEX_SKIP_IDLE` the drain gets them all, in their order.
        let all = drain();
        assert_eq!(all.uploads.len(), 4);
        assert!(all.uploads.iter().zip(&idle).all(|(u, late)| Arc::ptr_eq(&u.hosted, &late.hosted)));
        assert!(all.uploads.iter().all(|u| u.copies().is_none()));
        drop(all);
        // With it, the two that need the move.
        let skips = crate::perf_flags::test_switch::on("XIAOHU_TEX_SKIP_IDLE");
        let drained = drain();
        drop(skips);
        assert_eq!(drained.uploads.len(), 2);
        assert!(Arc::ptr_eq(&drained.uploads[0].hosted, &loaded.hosted));
        assert!(Arc::ptr_eq(&drained.uploads[1].hosted, &hosted));
        assert!(drained.uploads.iter().all(|u| u.copies().is_none()));
        // An absent pool also leaves work to the drain, without a refusal.
        super::send_late_to_pool(Late::new(hosted, late.shape.clone(), late.address), 0, None);
        #[cfg(feature = "diagnostics")]
        assert_eq!(super::FRAME[super::POOL_SKIPPED].load(Relaxed), 1);
        assert!(super::take().unwrap().uploads[0].copies().is_some());
        drop(QUEUE.lock().unwrap().take());
    }

    #[test]
    fn writes_share_only_unstarted_reads_in_the_same_event() {
        const A: u64 = 0x7e57_1100_0000;
        let _entry = super::test_register_entry(A, 4096);
        let write = || super::ours(A as usize, 32);
        write();
        write();
        assert_eq!(super::test_pending_count(A), 1);
        let first = super::with_queue(|q| q.uploads.iter().find(|p| p.late.address == A).unwrap().late.clone());
        *first.state() = Bytes::Reading;
        write();
        assert_eq!(super::test_pending_count(A), 2);
        // A new placement at the same address owns a different generation.
        let _replacement = super::test_register_entry(A, 4096);
        write();
        assert_eq!(super::test_pending_count(A), 3);
    }

    #[test]
    fn unmapped_defers_sole_owner_drop_and_skips_shared_owners() {
        use std::time::Duration;

        const SOLE: u64 = 0x7e57_1400_0000;
        const SHARED: u64 = 0x7e57_1401_0000;
        let _sole = super::test_register_entry(SOLE, 4096);
        let _shared = super::test_register_entry(SHARED, 4096);
        let (sole_tx, sole_rx) = mpsc::channel();
        let (shared_tx, shared_rx) = mpsc::channel();
        let shared_holder = with_registry(|r| {
            let sole = r.entries.get_mut(&SOLE).unwrap();
            Arc::get_mut(&mut sole.hosted).unwrap().on_drop = Some(Box::new(move || {
                let _ = sole_tx.send(());
            }));
            let shared = r.entries.get_mut(&SHARED).unwrap();
            Arc::get_mut(&mut shared.hosted).unwrap().on_drop = Some(Box::new(move || {
                let _ = shared_tx.send(());
            }));
            shared.hosted.clone()
        });

        let reap_sole = super::unmapped(SOLE as usize, 4096);
        assert_eq!(reap_sole.owners.len(), 1);
        assert!(with_registry(|r| !r.entries.contains_key(&SOLE)));
        assert_eq!(sole_rx.try_recv(), Err(mpsc::TryRecvError::Empty), "sole owner must not drop inside unmapped");

        let reap_shared = super::unmapped(SHARED as usize, 4096);
        assert!(reap_shared.owners.is_empty(), "shared Arc must not enter UnmapReap owners");
        assert!(with_registry(|r| !r.entries.contains_key(&SHARED)));
        assert_eq!(shared_rx.try_recv(), Err(mpsc::TryRecvError::Empty));
        reap_shared.reap();
        assert_eq!(shared_rx.try_recv(), Err(mpsc::TryRecvError::Empty));

        reap_sole.reap();
        sole_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("reap() drops the deferred sole owner");
        drop(shared_holder);
        shared_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("shared owner drops when its last holder leaves");
    }

    #[test]
    fn unmapped_concurrent_external_drop_never_drops_hosted_inside_unmapped() {
        use std::cell::Cell;
        use std::sync::{Barrier, atomic::{AtomicBool, AtomicUsize}};

        thread_local! {
            static IN_UNMAPPED: Cell<bool> = const { Cell::new(false) };
            static IN_REAP: Cell<bool> = const { Cell::new(false) };
        }

        const BASE: u64 = 0x7e57_1500_0000;
        const ITERATIONS: usize = 512;

        let barrier = Arc::new(Barrier::new(2));
        let (tx, rx) = mpsc::channel::<Option<Arc<Hosted>>>();
        let worker_barrier = Arc::clone(&barrier);
        let worker = std::thread::spawn(move || {
            while let Ok(Some(external)) = rx.recv() {
                worker_barrier.wait();
                drop(external);
                worker_barrier.wait();
            }
        });

        for i in 0..ITERATIONS {
            let addr = BASE + (i as u64) * 4096;
            let _entry = super::test_register_entry(addr, 4096);
            let dropped_in_unmapped = Arc::new(AtomicBool::new(false));
            let dropped_on_reap = Arc::new(AtomicBool::new(false));
            let drops = Arc::new(AtomicUsize::new(0));
            let flag_unmapped = Arc::clone(&dropped_in_unmapped);
            let flag_reap = Arc::clone(&dropped_on_reap);
            let drop_count = Arc::clone(&drops);
            let external = with_registry(|r| {
                let entry = r.entries.get_mut(&addr).expect("registered test entry");
                Arc::get_mut(&mut entry.hosted).expect("unique test entry").on_drop = Some(Box::new(move || {
                    drop_count.fetch_add(1, Relaxed);
                    if IN_UNMAPPED.get() {
                        flag_unmapped.store(true, Relaxed);
                    } else if IN_REAP.get() {
                        flag_reap.store(true, Relaxed);
                    }
                }));
                entry.hosted.clone()
            });

            tx.send(Some(external)).expect("worker alive");
            barrier.wait();
            IN_UNMAPPED.set(true);
            let reap = super::unmapped(addr as usize, 4096);
            IN_UNMAPPED.set(false);

            assert!(
                !dropped_in_unmapped.load(Relaxed),
                "iteration {i}: Hosted::drop ran inline during unmapped()"
            );
            let expected_owners = reap.owners.len();
            assert!(expected_owners <= 1, "iteration {i}: at most one owner per entry");
            IN_REAP.set(true);
            drop(reap);
            IN_REAP.set(false);
            barrier.wait();

            assert_eq!(
                usize::from(dropped_on_reap.load(Relaxed)),
                expected_owners,
                "iteration {i}: deferred owner count must match drops during drop(reap)"
            );
            assert_eq!(drops.load(Relaxed), 1, "iteration {i}: Hosted must drop exactly once");
        }

        tx.send(None).expect("worker alive");
        worker.join().expect("worker joined cleanly");
    }

    fn panic_during_read(reading: super::Reading<'_, impl Fn(u64, u64)>) {
        let panic = catch_unwind(AssertUnwindSafe(move || {
            let _reading = reading;
            panic!("simulated texture read failure");
        }));
        assert!(panic.is_err());
    }

    #[test]
    fn a_worker_panic_wakes_the_drain_to_retry_the_read() {
        const LIMIT: Duration = Duration::from_secs(10);
        // A cached host miss lets the drain finish without a device.
        let late = upload(0x7E57_0003_0000, true, Bytes::Waiting);
        let q = RefCell::new(Queue { bytes: 4096, ..Queue::default() });
        q.borrow_mut().uploads.push(Pending { late: late.clone(), frame: 0 });
        let mut reading = late.begin_read(false, |epoch, n| q.borrow_mut().unreserve(epoch, n)).unwrap();
        reading.reserve(&mut q.borrow_mut(), 16384);
        assert_eq!(q.borrow().bytes, 20480);
        assert!(matches!(q.borrow_mut().take_read(1), Taken::Unread));
        let (waiting_tx, waiting) = mpsc::channel();
        let (done_tx, done) = mpsc::channel();
        let drain = Arc::clone(&late);
        let thread = std::thread::spawn(move || {
            // Signal under the state lock so the worker cannot notify before the wait.
            let state = drain.state();
            assert!(matches!(*state, Bytes::Reading));
            waiting_tx.send(()).unwrap();
            let state = drain.settled.wait_while(state, |s| matches!(s, Bytes::Reading)).unwrap();
            assert!(matches!(*state, Bytes::Waiting));
            drop(state);
            let _ = done_tx.send(super::read_late(&drain, true));
        });
        waiting.recv_timeout(LIMIT).expect("the drain waits for the worker");
        panic_during_read(reading);
        assert_eq!(done.recv_timeout(LIMIT), Ok(false), "the drain finishes the read");
        thread.join().unwrap();
        assert!(matches!(*late.state(), Bytes::Read(None, 0)));
        assert_eq!(q.borrow().bytes, 4096);
        assert!(matches!(q.borrow_mut().take_read(1), Taken::Drain(_)));
    }

    /// `XIAOHU_TEX_LEND`: the worker a drain waits for runs at the drain's
    /// priority until its read ends, also when the memory was released.
    #[test]
    fn a_worker_a_drain_waits_for_has_its_priority_until_the_read_ends() {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority, SetThreadPriority};
        // SAFETY: the calling thread's own pseudo-handle, a standard priority.
        let set = |at| unsafe { SetThreadPriority(GetCurrentThread(), at) != 0 };
        // SAFETY: as above.
        let get = || unsafe { GetThreadPriority(GetCurrentThread()) };
        for (address, released) in [(0x7E57_0004_0000, false), (0x7E57_0005_0000, true)] {
            let late = upload(address, true, Bytes::Waiting);
            std::thread::scope(|s| {
                let (began_tx, began) = mpsc::channel();
                let (lent_tx, lent) = mpsc::channel();
                let read = &late;
                let worker = s.spawn(move || {
                    assert!(set(-1));
                    super::WORKER.set(crate::ceiling::Lendable::this_thread());
                    let reading = read.begin_read(false, |_, _| {}).unwrap();
                    assert_eq!(get(), -1, "nobody waits yet");
                    began_tx.send(()).unwrap();
                    lent.recv().unwrap();
                    assert_eq!(get(), 0, "the drain's while it waits");
                    if released {
                        drop_for_release(&read.state, &read.settled);
                    }
                    reading.settle(Bytes::Read(None, 0));
                    assert_eq!(get(), -1, "its own again");
                });
                began.recv().unwrap();
                {
                    let state = late.state();
                    assert!(matches!(*state, Bytes::Reading));
                    late.lend_to_reader();
                    late.lend_to_reader();
                }
                assert!(matches!(*late.reader(), Some((_, true))));
                lent_tx.send(()).unwrap();
                assert!(late.begin_read(true, |_, _| {}).is_none(), "read or released: nothing left to read");
                worker.join().unwrap();
            });
            assert!(late.reader().is_none());
        }
    }

    /// A read that finds no host texture: one the host had no memory for goes
    /// without a copy and its entry leaves the registry; one that could not be
    /// made yet waits again and keeps its entry.
    #[test]
    fn a_read_with_no_host_texture_waits_again_unless_the_host_had_no_memory() {
        for (address, unmade) in [(0x7E57_0000_0000, false), (0x7E57_0001_0000, true)] {
            let late = upload(address, unmade, Bytes::Waiting);
            let reading = late.begin_read(false, |_, _| unreachable!()).unwrap();
            late.hosted.enter();
            let entry = Entry {
                key: late.shape.desc,
                first: 0,
                serial: 1,
                kind: NEW,
                shape: late.shape.clone(),
                hosted: late.hosted.clone(),
                last_write: Default::default(),
                mip_id: None,
                hash: None,
                frame: 0,
                #[cfg(feature = "diagnostics")]
                chain: Default::default(),
            };
            let before = with_registry(|r| r.entries.insert(address, entry));
            assert!(before.is_none());

            let again = settle_miss(reading);
            let state = std::mem::replace(&mut *late.state(), Bytes::Dropped);
            let placed = with_registry(|r| {
                let placed = r.entries.contains_key(&address);
                r.remove_entry(address);
                placed
            });
            assert_eq!(again, !unmade);
            assert_eq!(placed, !unmade, "the entry stays only with an upload that waits");
            if unmade {
                assert!(matches!(state, Bytes::Read(None, 0)));
            } else {
                assert!(matches!(state, Bytes::Waiting));
            }
        }
    }

    /// An event of a texture there already looks its entry up twice, and its
    /// memory may go in between: then it finds no entry, nor another's.
    #[test]
    fn an_entry_whose_memory_went_is_not_filled_again() {
        let address = 0x7E57_0003_0000;
        let late = upload(address, false, Bytes::Waiting);
        let entry = |hosted: &Arc<Hosted>| {
            hosted.enter();
            Entry {
                key: late.shape.desc,
                first: 0,
                serial: 1,
                kind: NEW,
                shape: late.shape.clone(),
                hosted: hosted.clone(),
                last_write: Default::default(),
                mip_id: None,
                hash: None,
                frame: 0,
                #[cfg(feature = "diagnostics")]
                chain: Default::default(),
            }
        };
        let mut r = super::Registry::default();
        r.entries.insert(address, entry(&late.hosted));
        assert!(r.entry_of(address, &late.hosted).is_some_and(|e| e.serial == 1));
        r.remove_entry(address);
        assert!(r.entry_of(address, &late.hosted).is_none(), "released");
        let other = Hosted::never_made_shell();
        r.entries.insert(address, entry(&other));
        assert!(r.entry_of(address, &late.hosted).is_none(), "another texture's");
        r.remove_entry(address);
    }

    /// A release during the read wins over a miss: the upload stays dropped.
    #[test]
    fn a_miss_does_not_bring_back_a_released_upload() {
        let late = upload(0x7E57_0002_0000, false, Bytes::Waiting);
        let reading = late.begin_read(false, |_, _| unreachable!()).unwrap();
        drop_for_release(&late.state, &late.settled);
        assert!(!settle_miss(reading));
        assert!(matches!(*late.state(), Bytes::Dropped));
    }

    #[test]
    fn a_release_across_a_drain_does_not_take_a_newer_reservation() {
        for (taken, panics) in [(false, true), (true, false), (true, true)] {
            let late = upload(0x1000, false, Bytes::Waiting);
            let q = RefCell::new(Queue { bytes: 4096, epoch: 7, ..Queue::default() });
            let mut reading = late.begin_read(false, |epoch, n| q.borrow_mut().unreserve(epoch, n)).unwrap();
            reading.reserve(&mut q.borrow_mut(), 16384);
            assert_eq!(drop_for_release(&late.state, &late.settled).map(|(b, _)| b), Some(0));
            if taken {
                q.borrow_mut().taken();
                assert_eq!(q.borrow().bytes, 0);
                q.borrow_mut().bytes = 8192;
            }
            if panics {
                panic_during_read(reading);
            } else {
                assert!(!reading.settle(Bytes::Read(None, 16384)));
            }
            assert!(matches!(*late.state(), Bytes::Dropped));
            assert_eq!(q.borrow().bytes, if taken { 8192 } else { 4096 });
        }
    }

    #[test]
    fn read_late_release_during_read_restores_queue_bytes_without_affecting_unrelated_uploads() {
        for (by_drain, released) in [(false, true), (true, true), (false, false)] {
            let late = upload(0x1000, false, Bytes::Waiting);
            let q = RefCell::new(Queue { bytes: 4096, ..Queue::default() });
            let mut reading = late.begin_read(by_drain, |epoch, n| q.borrow_mut().unreserve(epoch, n)).unwrap();
            reading.reserve(&mut q.borrow_mut(), 16384);
            if released {
                assert_eq!(drop_for_release(&late.state, &late.settled).map(|(b, _)| b), Some(0));
            }
            assert_eq!(q.borrow().bytes, if by_drain { 4096 } else { 20480 });
            let counted = reading.reserved;
            assert_eq!(reading.settle(Bytes::Read(None, counted)), !released);
            if !released {
                assert_eq!(q.borrow().bytes, 20480, "the published read keeps its bytes");
                let (freed, _) = drop_for_release(&late.state, &late.settled).unwrap();
                assert_eq!(freed, 16384);
                q.borrow_mut().bytes -= freed;
            }
            assert!(matches!(*late.state(), Bytes::Dropped));
            assert_eq!(q.borrow().bytes, 4096);
        }
    }

    /// A drain goes without the uploads it left for a later one, and that one
    /// asks for them again; any other unread upload keeps the drain waiting.
    #[test]
    fn a_drain_leaves_what_it_could_not_make_to_the_next() {
        let queued = |late: &Arc<Late>| Pending { late: late.clone(), frame: 0 };
        let addresses = |pending: &[Pending]| pending.iter().map(|p| p.late.address).collect::<Vec<_>>();
        let ready = upload(0x1000, false, Bytes::Read(None, 0));
        let left = upload(0x2000, false, Bytes::Waiting);
        let mut q = Queue::default();
        q.uploads.extend([queued(&left), queued(&ready)]);
        q.mirrors.push(7);
        assert!(matches!(q.take_read(5), Taken::Unread), "nobody has tried it yet");
        assert_eq!(addresses(&q.uploads), [0x2000, 0x1000]);

        left.left_by.store(5, Relaxed);
        assert!(q.unread(5).is_empty());
        let Taken::Drain(Ready { pending, mirrors, unbind, later, .. }) = q.take_read(5) else {
            panic!("the drain has the ready upload to send");
        };
        assert_eq!(addresses(&pending), [0x1000]);
        assert_eq!(mirrors, [7]);
        assert!(unbind.is_empty());
        assert_eq!(later, [0x2000]);
        assert_eq!(addresses(&q.uploads), [0x2000]);
        assert!(matches!(q.take_read(5), Taken::Nothing));

        assert_eq!(q.unread(6).len(), 1);
        assert!(matches!(q.take_read(6), Taken::Unread));
        *left.state() = Bytes::Reading;
        assert!(matches!(q.take_read(5), Taken::Unread), "left by 5, but being read");
        *left.state() = Bytes::Read(None, 0);
        let Taken::Drain(Ready { pending, later, .. }) = q.take_read(6) else {
            panic!("the upload is read");
        };
        assert_eq!(addresses(&pending), [0x2000]);
        assert!(later.is_empty() && q.uploads.is_empty());
    }

    /// An upload a drain goes without for want of upload memory is owed: that
    /// drain sends its texture's move to the state its slots read it in, and
    /// its bytes wait in the queue for a later one, however often they are
    /// refused. A release of their memory ends it.
    #[test]
    fn bytes_refused_upload_memory_go_up_with_a_later_drain() {
        let refuse = |late: &Late| {
            let mut reading = late.begin_read(true, |_, _| unreachable!()).expect("not read yet");
            super::settle_refused(&mut reading)
        };
        let late = upload(0x3000, false, Bytes::Waiting);
        late.hosted.queued.store(1, Relaxed);
        let mut q = Queue::default();
        q.uploads.push(Pending { late: late.clone(), frame: 3 });

        // The texture thread's turn: the drain's, as before.
        let mut reading = late.begin_read(false, |_, _| unreachable!()).unwrap();
        assert!(!super::settle_refused(&mut reading));
        drop(reading);
        assert!(matches!(*late.state(), Bytes::Waiting));

        assert!(!refuse(&late), "the first drain goes without the copy");
        let Taken::Drain(Ready { pending, later, .. }) = q.take_read(5) else {
            panic!("the drain sends the texture's move");
        };
        assert!(Arc::ptr_eq(&pending[0].late, &late) && pending.len() == 1);
        assert!(later.is_empty(), "its slots are made now");
        let owed = q.uploads[0].late.clone();
        assert!(owed.owed && !Arc::ptr_eq(&owed, &late) && q.uploads.len() == 1);
        assert_eq!((owed.address, q.uploads[0].frame), (0x3000, 3));
        assert_eq!(late.hosted.queued.load(Relaxed), 2, "the drain takes its own one off");

        // Refused again: it waits, and the queue has nothing for that drain.
        assert!(matches!(q.take_read(6), Taken::Unread));
        assert!(refuse(&owed), "left for a later drain");
        owed.left_by.store(6, Relaxed);
        assert!(matches!(q.take_read(6), Taken::Nothing));
        assert!(Arc::ptr_eq(&q.uploads[0].late, &owed), "still the same one");

        drop_for_release(&owed.state, &owed.settled);
        let Taken::Drain(Ready { pending, .. }) = q.take_read(7) else {
            panic!("a dropped upload leaves the queue");
        };
        assert!(pending.len() == 1 && q.uploads.is_empty(), "and is not owed again");
    }

    /// The slots that wait with an upload are those whose own record views the
    /// texture at its address.
    #[test]
    fn only_the_slots_of_a_left_upload_wait_with_it() {
        let placed = |address: u64| {
            (1..4u64)
                .map(|kind| kind << 62 | address)
                .find(|&key| crate::descriptor::placed_address(key as u32, (key >> 32) as u32) == Some(address))
                .expect("one kind of record names placed memory")
        };
        let written = BTreeMap::from([(1, placed(0x2000)), (2, placed(0x3000)), (3, 0x2000)]);
        let mut mirrors = vec![1, 2, 3, 4];
        assert_eq!(take_written(&written, &mut mirrors, &[0x2000, 0x9000]), [1]);
        assert_eq!(mirrors, [2, 3, 4]);
    }

    /// With no object upload waiting, a submission's look does not take the
    /// queue's lock: it ends while another thread holds it.
    #[test]
    fn a_kept_fill_holds_only_the_same_bytes_with_no_event_since() {
        let fill = super::KeptFill { bytes: vec![7; 64], hosts: Vec::new(), events: 3, frame: 0 };
        assert!(fill.holds(&[7; 64], &[], 3));
        assert!(!fill.holds(&[7; 64], &[], 4), "another event filled the address since");
        assert!(!fill.holds(&[7; 63], &[], 3));
        let mut other = [7; 64];
        other[63] = 8;
        assert!(!fill.holds(&other, &[], 3));
        let gone = super::KeptFill { hosts: vec![std::sync::Weak::new()], ..fill };
        assert!(!gone.holds(&[7; 64], &[], 3), "it went into a copy that is not there now");
    }

    #[test]
    fn a_movies_picture_is_left_out_only_while_nothing_of_it_moved() {
        let (y, c, other) = (std::sync::Arc::new(1u32), std::sync::Arc::new(2u32), std::sync::Arc::new(1u32));
        let planes = |first: &std::sync::Arc<u32>, events: u64| {
            vec![
                super::HeldPlane { address: 0x1000, hosts: vec![std::sync::Arc::downgrade(first)], events },
                super::HeldPlane { address: 0x9000, hosts: vec![std::sync::Arc::downgrade(&c)], events: 4 },
            ]
        };
        let mut held = super::HeldPicture { movie: (0x50, 7), set: 1, planes: planes(&y, 3), again: 0 };
        assert!(held.holds((0x50, 7), 1, &planes(&y, 3)));
        assert!(!held.holds((0x50, 8), 1, &planes(&y, 3)), "the next picture");
        assert!(!held.holds((0x60, 7), 1, &planes(&y, 3)), "another movie");
        assert!(!held.holds((0x50, 7), 0, &planes(&y, 3)), "decoded again into the other set");
        assert!(!held.holds((0x50, 7), 1, &planes(&y, 4)), "another writer's event since");
        assert!(!held.holds((0x50, 7), 1, &planes(&other, 3)), "a host copy made since");
        assert!(!held.holds((0x50, 7), 1, &planes(&y, 3)[..1]), "a plane fewer");
        held.again = super::HELD_STATEMENTS;
        assert!(!held.holds((0x50, 7), 1, &planes(&y, 3)), "sent again once in a while");
    }

    #[test]
    fn host_written_locks_are_never_skipped_as_unchanged() {
        assert!(super::skip_same_eligible(super::Fill::Unmap, 0, super::UNMAP_COUNTS.host_wrote));
        assert!(super::skip_same_eligible(super::Fill::Video { plane: 0, set: 0 }, 0, super::VIDEO_COUNTS.host_wrote));
        assert!(
            !super::skip_same_eligible(super::Fill::Unmap, 0, super::LOCK_COUNTS.host_wrote),
            "card-written textures (lock_written) may have been modified by the GPU since the last CPU lock"
        );
        assert!(!super::skip_same_eligible(super::Fill::Unmap, 1, false));
        assert!(!super::skip_same_eligible(super::Fill::Made, 0, false));
    }

    #[test]
    fn kept_fills_replace_by_address_and_stay_under_their_bound() {
        let fill = |len, frame| super::KeptFill { bytes: vec![1; len], hosts: Vec::new(), events: 1, frame };
        let mut kept = super::KeptFills::default();
        kept.keep(1, fill(100, 10));
        kept.keep(2, fill(100, 10));
        kept.keep(1, fill(200, 11));
        assert_eq!((kept.fills.len(), kept.total), (2, 300));
        assert_eq!(kept.spare.len(), 100, "the replaced fill's buffer is read into next");
        kept.forget(2);
        kept.forget(2);
        assert_eq!((kept.fills.len(), kept.total), (1, 200));
        // What no event named for long is let go.
        let late = 12 + super::KEPT_FRAMES;
        kept.keep(3, fill(100, late));
        assert_eq!((kept.fills.keys().copied().collect::<Vec<_>>(), kept.total), (vec![3], 100));
        // Past the bound the others go; one larger than it is not kept.
        kept.keep(4, fill(super::KEPT_MOST - 50, late));
        assert_eq!((kept.fills.keys().copied().collect::<Vec<_>>(), kept.total), (vec![4], super::KEPT_MOST - 50));
        kept.keep(5, fill(super::KEPT_MOST + 1, late));
        assert_eq!((kept.fills.len(), kept.total), (0, 0));
    }

    #[test]
    fn an_arena_is_free_only_while_no_upload_holds_it() {
        let (buffer, _count) = crate::pieces::test_support::counted_resource();
        assert!(super::held_by_none_else(&buffer));
        let cut = buffer.clone();
        assert!(!super::held_by_none_else(&buffer), "an upload cut from it is not finished");
        drop(cut);
        assert!(super::held_by_none_else(&buffer));
    }

    #[test]
    fn a_look_for_object_uploads_takes_no_lock_when_none_waits() {
        assert!(!HAS_OBJECTS.waiting());
        let (looked_tx, looked) = mpsc::channel();
        let held = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        std::thread::spawn(move || {
            let _ = looked_tx.send(take_objects().len());
        });
        let found = looked.recv_timeout(BOUND);
        drop(held);
        assert_eq!(found, Ok(0));
    }

    #[test]
    fn hardened_slot_filter_tracks_inserts_claims_transfers_and_saturation() {
        static TEST_FILTER: super::slot_filter::BucketFilter = super::slot_filter::BucketFilter::new();
        let mut shown = super::slot_filter::CountedSlotMap::<u32>::with_filter(&TEST_FILTER);
        let mut lingering = super::slot_filter::CountedSlotMap::<u64>::with_filter(&TEST_FILTER);

        let h1 = 0x1000_0040u64;
        let h2 = 0x1000_0080u64;
        assert!(!TEST_FILTER.may_contain(h1));
        assert!(!TEST_FILTER.may_contain(h2));

        // Pre-lock RAII claim keeps bucket non-zero before insertion.
        {
            let _claim = TEST_FILTER.claim(h1);
            assert!(TEST_FILTER.may_contain(h1));
            assert_eq!(TEST_FILTER.bucket_count(h1), 1);
            assert!(shown.insert(h1, 10).is_none());
            assert_eq!(TEST_FILTER.bucket_count(h1), 2);
            // Replacing existing entry preserves count.
            assert_eq!(shown.insert(h1, 20), Some(10));
            assert_eq!(TEST_FILTER.bucket_count(h1), 2);
        }
        assert_eq!(TEST_FILTER.bucket_count(h1), 1);
        assert!(TEST_FILTER.may_contain(h1));

        // Zero-gap transfer from shown -> lingering preserves bucket count.
        assert!(shown.transfer_to(h1, &mut lingering, |v| u64::from(v) + 1));
        assert!(!shown.contains_key(&h1));
        assert_eq!(lingering.get(&h1), Some(&21));
        assert_eq!(TEST_FILTER.bucket_count(h1), 1);

        // Removing lingering drops bucket back to 0.
        assert_eq!(lingering.remove(&h1), Some(21));
        assert_eq!(TEST_FILTER.bucket_count(h1), 0);
        assert!(!TEST_FILTER.may_contain(h1));

        // Transferring into an already-occupied destination decrements once so two
        // entries becoming one stay exact.
        assert!(shown.insert(h2, 7).is_none());
        assert!(lingering.insert(h2, 99).is_none());
        assert_eq!(TEST_FILTER.bucket_count(h2), 2);
        assert!(shown.transfer_to(h2, &mut lingering, |v| u64::from(v)));
        assert_eq!(TEST_FILTER.bucket_count(h2), 1);
        assert_eq!(lingering.remove(&h2), Some(7));
        assert_eq!(TEST_FILTER.bucket_count(h2), 0);
    }

    #[test]
    fn deferred_shard_parks_only_blocked_address_and_resumes_followers_in_fifo_order() {
        let shard = Arc::new(super::DeferShard::default());
        let a_head = upload(0x1000, false, Bytes::Waiting);
        let a_mid = upload(0x1000, false, Bytes::Waiting);
        let a_tail = upload(0x1000, false, Bytes::Waiting);
        let b_one = upload(0x2000, false, Bytes::Waiting);
        let c_one = upload(0x3000, false, Bytes::Waiting);

        assert!(shard.push(a_head.address, Arc::downgrade(&a_head)));
        assert!(shard.push(a_mid.address, Arc::downgrade(&a_mid)));
        assert!(shard.push(b_one.address, Arc::downgrade(&b_one)));
        assert!(shard.push(a_tail.address, Arc::downgrade(&a_tail)));
        assert!(shard.push(c_one.address, Arc::downgrade(&c_one)));
        shard.waiting.lock().unwrap().push_back(super::DeferWork::Stop);

        let mut order: Vec<usize> = Vec::new();
        let a_head_ptr = Arc::as_ptr(&a_head) as usize;
        shard.run_with(|late| {
            let ptr = late as *const Late as usize;
            order.push(ptr);
            if ptr == a_head_ptr {
                // Leave head in Waiting (simulating over-BOUND or drain-owned read).
                return;
            }
            if let Some(reading) = late.begin_read(false, |_, _| {}) {
                let _ = reading.settle(Bytes::Read(None, 0));
            }
            if late.address == 0x3000 {
                // External drain settles `a_head`, which must wake only 0x1000.
                let drain_reading = a_head.begin_read(true, |_, _| {}).unwrap();
                assert!(drain_reading.settle(Bytes::Read(None, 0)));
            }
        });

        // 0x1000 head blocked -> 0x2000 and 0x3000 ran without stalling -> drain
        // settled 0x1000 head -> 0x1000 followers ran in exact FIFO order.
        assert_eq!(
            order,
            vec![
                Arc::as_ptr(&a_head) as usize,
                Arc::as_ptr(&b_one) as usize,
                Arc::as_ptr(&c_one) as usize,
                Arc::as_ptr(&a_mid) as usize,
                Arc::as_ptr(&a_tail) as usize,
            ]
        );
        assert!(matches!(*a_head.state(), Bytes::Read(..)));
        assert!(matches!(*a_mid.state(), Bytes::Read(..)));
        assert!(matches!(*a_tail.state(), Bytes::Read(..)));
        assert!(matches!(*b_one.state(), Bytes::Read(..)));
        assert!(matches!(*c_one.state(), Bytes::Read(..)));
        assert!(shard.waiting.lock().unwrap().is_empty());
    }

    #[test]
    fn deferred_head_wakes_shard_at_most_once_even_across_release_and_publish() {
        let shard = Arc::new(super::DeferShard::default());
        let head = upload(0x4000, false, Bytes::Waiting);
        let reading = head.begin_read(true, |_, _| {}).unwrap();
        // Worker observes Reading and parks only this address.
        assert!(head.try_defer_if_pending(&shard));
        // Memory release drops it while drain is reading, then drain finishes publish.
        assert_eq!(drop_for_release(&head.state, &head.settled).map(|(b, _)| b), Some(0));
        head.wake_deferred_once();
        assert!(!reading.settle(Bytes::Read(None, 0)));

        let mut q = shard.waiting.lock().unwrap();
        assert!(matches!(q.pop_front(), Some(super::DeferWork::Resume(0x4000))));
        assert!(q.is_empty(), "must enqueue at most one Resume per blocked head");
    }

    #[test]
    fn deferred_chain_stops_at_second_blocker_until_released_and_handles_dropped_shard() {
        let shard = Arc::new(super::DeferShard::default());
        let weak_shard = Arc::downgrade(&shard);
        let first = upload(0x5000, false, Bytes::Waiting);
        let second = upload(0x5000, false, Bytes::Waiting);
        let third = upload(0x5000, false, Bytes::Waiting);
        let other1 = upload(0x6000, false, Bytes::Waiting);
        let other2 = upload(0x7000, false, Bytes::Waiting);

        for item in [&first, &second, &third, &other1, &other2] {
            assert!(shard.push(item.address, Arc::downgrade(item)));
        }
        shard.waiting.lock().unwrap().push_back(super::DeferWork::Stop);

        let mut attempts: Vec<usize> = Vec::new();
        let first_ptr = Arc::as_ptr(&first) as usize;
        let second_ptr = Arc::as_ptr(&second) as usize;
        shard.run_with(|late| {
            let ptr = late as *const Late as usize;
            attempts.push(ptr);
            if ptr == first_ptr || ptr == second_ptr {
                return;
            }
            if let Some(r) = late.begin_read(false, |_, _| {}) {
                let _ = r.settle(Bytes::Read(None, 0));
            }
            if late.address == 0x6000 {
                let _ = drop_for_release(&first.state, &first.settled);
                first.wake_deferred_once();
            } else if late.address == 0x7000 {
                let _ = drop_for_release(&second.state, &second.settled);
                second.wake_deferred_once();
            }
        });

        assert_eq!(
            attempts,
            vec![
                first_ptr,
                Arc::as_ptr(&other1) as usize,
                second_ptr,
                Arc::as_ptr(&other2) as usize,
                Arc::as_ptr(&third) as usize,
            ]
        );
        assert!(matches!(*third.state(), Bytes::Read(..)));

        // Dropping the shard leaves no strong cycle from a deferred head.
        let orphan = upload(0x8000, false, Bytes::Waiting);
        assert!(orphan.try_defer_if_pending(&shard));
        drop(shard);
        assert!(weak_shard.upgrade().is_none());
        let _ = drop_for_release(&orphan.state, &orphan.settled);
        orphan.wake_deferred_once();
    }
}

#[cfg(test)]
mod video_set_cache_tests {
    use super::{MAX_VIDEO_SETS, Objects};

    #[test]
    fn video_set_cache_is_bounded_and_evicts_the_least_recent_player() {
        let mut objects = Objects::default();
        for player in 0..MAX_VIDEO_SETS {
            assert!(!objects.record_video_set(player, 1));
        }
        assert_eq!(objects.last_set.len(), MAX_VIDEO_SETS);
        assert!(objects.record_video_set(0, 1));

        assert!(!objects.record_video_set(MAX_VIDEO_SETS, 1));
        assert_eq!(objects.last_set.len(), MAX_VIDEO_SETS);
        assert!(objects.last_set.contains_key(&0));
        assert!(!objects.last_set.contains_key(&1));
        assert!(objects.last_set.contains_key(&MAX_VIDEO_SETS));
    }
}
