//! Streamed mip levels held on the card only, under handles.
//!
//! The title's mip streaming kept the address of a range of its memory in a
//! texture's memory field (+0x18) and in a job entry, read the levels' bytes
//! into that range and made its views at the address. Its functions that did
//! so are replaced whole (`apps/xiaohu` `mips.rs`) and ask this module for a
//! handle where they asked the pager for a range: the levels' bytes pass
//! through a buffer of this module's for the time of their read, are detiled
//! into upload memory and copied into a host texture, and the title's views
//! of the texture are host views of the handle's texture.
//!
//! A mip handle is one range of the title's: a level set the title loads whole
//! into a range of its own ([`Kind::Whole`]: one handle per load), or a
//! texture's in-place memory from its first in-place residency to its
//! release ([`Kind::InPlace`]: the handle stays while the level set changes
//! under it, [`set_levels`]). A piece of a range is named by its offset from
//! the value the title's memory field held for the range; nothing is added
//! to a handle.
//!
//! Every function here may be called on any thread and takes no lock of the
//! title's; none calls into the title. The title's mip functions call them
//! on the stream tick's thread under `g_tex_mip_lock`, the view writers on
//! whatever thread makes or views a texture.
//!
//! **Handles.** Bit 62 ([`HANDLE`]), a generation of 16 bits and an index of
//! 24 bits (bits 24-39 and 0-23); the bits between are 0, as a view's
//! record carries the 40 below them where a placed view has its address
//! (`crate::descriptor` `MIP`). An index goes back to the end of a queue at
//! its handle's release and its generation moves on (never to 0), so a
//! handle used after its release names no record (counted), and generation
//! 0 names none ever: a value of another shape is recorded so.
//!
//! **Changes.** A handle's level set changes only through a change: the
//! hand-out's (the levels from `first`), or one [`set_levels`] opens. Each
//! has a host texture of its own (`crate::texevents::Hosted`, made by the
//! first that needs it) of the levels from its first on, and the new levels
//! (those the handle did not hold before it: all of a hand-out's). A read
//! of the change ([`read_into`]) gets a buffer of the read's size; when all
//! its bytes have landed, the levels of the change whose bytes lie whole in
//! it (by the class layout's offsets, slice after slice) are detiled into
//! upload memory and their uploads into the change's texture queued, on the
//! thread that landed the last bytes. A change is complete when it was
//! [`issued`] and all its buffers are detiled, and the changes of a handle
//! complete in the order they were opened (the first waits for none; a
//! later one for the one before): at completion the levels it keeps are
//! copied on the card from the texture the handle shows (the one before
//! it), its texture becomes the handle's (the registry's entry at the
//! handle, `crate::texevents::handle_shows`), and the slots showing the
//! handle are made again at the next drain, after its copies.
//!
//! A texture per change, where the console mapped pages into one range: a
//! host texture whose levels come and go in place would be a reserved
//! (tiled) one, which Direct3D 12 guarantees at this layer's floor only for
//! a single 2D texture (an array or cube with a full chain needs tier 4, a
//! volume tier 3; vkd3d-proton refuses the same). One path serves every
//! kind. The bytes are detiled on the CPU: detiling on the card would save
//! the CPU's second pass over them, not the buffer.
//!
//! **Completion.** A buffer's bytes land in pieces (a read is cut into
//! requests that finish on several workers in any order): each request
//! that names memory in a buffer says so when it ends ([`landed`], with the
//! bytes of its destination), and the buffer is complete when every byte of
//! it has landed. A byte two requests bring (requests that overlap, or one
//! said twice) counts once, and is said: the sizes said adding up to the
//! buffer's is no completion, as bytes no request has written yet would be
//! detiled. The storage queue writes a request's status entry after that
//! call, so a change is complete, and its copies queued, before the title's
//! poll can see its reads done.
//!
//! **Order.** The uploads, card copies and exchanges are one list in the
//! order they were queued (`Host::texture_send`, ahead of the submission's
//! lists): a change's uploads come before its completion, which comes after
//! the completion of the change before it, so a card copy follows its
//! source's uploads. Until the drain that sends a new texture's copies, a
//! making of a slot showing the handle finds the texture before it
//! (`crate::texevents::handle_shows`), whose copies are ahead of every list
//! sent since; a slot made again is held on its old texture until the
//! new one's copies run before every list that can read it
//! (`crate::texevents::hold`).
//!
//! **Locks.** One lock over the handles and their buffers, taken before the
//! registry's and the upload queue's, never under either. The detiling runs
//! with no lock; what it made is queued under the handles' lock, with the
//! completion that may follow.
//!
//! **Release.** The record goes, and the entry with it
//! (`crate::texevents::handle_released`): the slots showing its texture keep
//! it until their lists have finished (`crate::texevents::linger`), and the
//! texture is retired when no list, slot or queued copy holds it
//! (`crate::host::retire`). Buffers of a released handle are kept until
//! their bytes have landed, and dropped then.
//!
//! A buffer's memory is not dropped with the buffer: what holds it is the
//! buffer (until every byte has landed) and each storage request that names
//! memory in it, from the request's enqueue, where its destination is asked
//! ([`destination`], a [`Hold`]), to its end ([`landed`], or the request
//! dropped unrun). Only then can it be reused, so a request still to
//! start or still writing never writes memory that is gone, whatever the
//! bytes said landed; and while a request holds it no other buffer is made
//! at its address, so a request's end names its own buffer.
//!
//! **Kept textures.** A mip handle's texture is named by its content
//! ([`Name`]): the hash of its mip file's path (the file record's +36), the
//! texinfo's index in that file, and the first title level it holds; what
//! names the bytes of a level set for the whole run.
//! Not the file's index or the texinfo's address (reused
//! after an unregister), not the texture's key alone (two files may hold
//! it). The name has no kind: a level's texels on the card are the same
//! whichever read brought them, whole or in place, shifted or not (the
//! host texture of a description and first level is one shape,
//! `crate::texevents::handle_shape`; the kind and `shifted` change only
//! where the read's bytes lie, which the detiling undoes). That is a
//! premise, checked by `XIAOHU_KEPT_CHECK` ([`kept_check`]).
//!
//! The store ([`Store`], under the handles' lock) indexes every complete
//! such texture on the card by its name, with its users: the handles that
//! show it and the open changes that took it. A texture enters it when a
//! change that made it completes with every piece of its levels in it (its
//! own reads and the card copies of the levels it keeps, from a texture
//! that was whole too); one of a name whose texture a handle shows already
//! is shown, not indexed, and retired as before. A texture whose users are
//! gone is kept (the kept side): where it was retired before, at its
//! handle's release and when a completed change puts another texture in
//! its place. One the host never made is not kept; one the title's CPU
//! reads (`cpu_read`) is never named. Loaded handles have no name.
//!
//! Where a change is opened ([`hand_out`], [`set_levels`]) the store is
//! asked for the name at the change's first level. Found (shown, or kept:
//! the kept one goes back to the shown side), the change takes that
//! texture as a user: no buffer, no read, no detiling, no upload, no card
//! copy, and it is complete when it is [`issued`] (in its turn among the
//! handle's changes, as a drop in place is). The front end asks
//! ([`wants_reads`]) and makes no storage read for such a change; the
//! job's stamp, lists and the pool's count stay the title's. Not found, the
//! change is as before.
//!
//! The order that makes a found texture safe to show: a texture is in the
//! store only once the change that made it completed, and that change
//! queued every op that writes the texture (its uploads, the card copies
//! into it) before its own exchange, under the queue's lock; nothing writes
//! a texture after that. The found change's exchange is queued after them,
//! so the drain sends the texture's copies (if they are still queued: a
//! texture shown, or kept, before its first drain) ahead of the exchange
//! and of the slots it makes again; the texture's `sent` is its first
//! drain's, kept (`crate::texevents::Hosted::set_sent`), so a slot made
//! to show a texture drained long ago is not held, and one drained in the
//! same submission is held until that submission's lists are behind it, as
//! any new texture. A texture shown by two handles is two registry entries
//! of one `Hosted` (`crate::texevents::handle_shows`): the `Arc` is the
//! card resource and its drain state, shared; what is per entry (its
//! slots, their holds and lingers) is the registry's, by handle.
//!
//! **The limit.** The kept textures are a cache of the card's budget
//! (`crate::cardmem`): they may hold what the target leaves. While the
//! card's use is far under the target nothing is dropped, and the host
//! textures' heaps grow as they fill (`crate::texheap`). Near it they stop
//! growing. Above budget the sweep first tries to empty the thinnest heaps
//! held entirely by the cache. The rest goes least recently kept first until
//! the heaps' free space is the budget's reserve and what the use is past
//! the target less the reserve: `free >= use + reserve - target`, so that
//! what is in use and not free space fits under the target with the
//! reserve, which the next textures take. With the use past the target
//! from other pools that asks for more free space than the reserve, down
//! to nothing kept: a heap all of whose textures went is given back to the
//! system by the allocator. The measure is the heaps' free space and not
//! the system's figure alone, because a dropped texture's piece goes back
//! to its heap and the heap stays while a texture is in it: the memory in
//! use does not fall at once, and dropping while it is above a limit
//! emptied the store (in a driven run with a limit of 15 GB, 3.4 GB of kept
//! textures went in six seconds with the use unchanged, and nothing was
//! kept after). Looked
//! at once a frame, where a texture is kept or a submission is sent
//! ([`submission`]); the bytes dropped count as free until their textures
//! can have gone. Nothing a user holds is dropped. The title's pool count never holds a kept texture: the release
//! counts as before.
//!
//! **Loaded handles.** A third kind beside the two above: a loaded
//! texture's (one whose place constructor is `tex_init_loaded_q`, replaced
//! whole in the front end), from its place to its release. Its bytes come
//! with its resource's physical chunk, read into the arena before the place,
//! so the handle is handed out with them ([`hand_out_loaded`]): they are
//! detiled there, on the placing thread, by the full layout of the
//! description, its upload queued with the handle's exchange, and the handle
//! is complete at once and never changes its level set (the mip handles'
//! calls refuse it, counted). Its views are the handle's as for the other
//! kinds. Its texture rests in the shader-read and copy-source states
//! (`crate::texevents::Hosted::for_loaded`): a view and a copy out of it
//! both read it there with no move.
//!
//! The handle lives while the texture's memory field or a resource object
//! of the layer's names it: the field by the front end's word
//! ([`field_names`]: once `tex_create_d3d_resource` returned, and at the
//! replaced `tex_release`), an object from its making at the handle
//! ([`object_asked`], `crate::resource` `at_handle`: its texture is the
//! handle's, which a list moves for a use its resting state does not hold
//! and back before it closes, `HostList::own_use`) to its last Release
//! ([`object_gone`]). One that nothing names when the field is first said
//! is released there, counted.
//!
//! A CPU reader's image of a level ([`level_image`]) is made when it
//! asks, since which textures are read is known only then: from the
//! upload memory while the upload has not gone to the queue, else by a copy
//! on the card into a read-back buffer that the asking thread waits for. A
//! texture with an object is refused there (said): its state between lists
//! is the title's lists' to change.
//!
//! The arena pages that hold nothing but loaded textures' bytes are given
//! up at the end of the place ([`placed_pages`], `crate::streamed::placed`):
//! the ranges handed out on the placing thread are noted until then.
//!
//! **Premises.** What the design takes from the title and could be wrong is
//! counted and said once per kind in every build, with the counts in the
//! periodic line ([`line`]): a handle not known, or used after its release;
//! a view or object of another description than the handle's; bytes
//! landing past a buffer, at a handle, or twice in a buffer (requests that
//! overlap); a buffer never completed (a view naming levels whose
//! reads have not landed, a release with reads still to land, a read that
//! failed); a level's place in the layout disagreeing with a read's or a
//! loaded texture's bytes or size; a read with no change open; a handle of
//! one kind used as the other; an object at a loaded handle in a layout
//! that writes, or mapped; a texture view or object in a resource's chunk
//! of the streaming arena;
//! a CPU reader's texture with an object; a level not read back; pages the
//! system would not take back; of the kept textures: a mip texture with no
//! name; a name found with another description than the change's (the name
//! does not name one texture); a read made for a change answered from the
//! store; levels detiled again that differ from what filled the found
//! texture (`XIAOHU_KEPT_CHECK`); no budget reported for the card.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use windows::Win32::Graphics::Direct3D12::*;

use crate::descriptor::View;
use crate::texevents::{Hosted, Maker, Shape, TextureLock};

/// The bit every handle has set and no address has.
pub const HANDLE: u64 = 1 << 62;

/// Whether `value`, read where the title keeps a texture's memory, is a
/// handle (of this module's making or not: [`view`] and the others count one
/// they do not know).
pub const fn is_handle(value: u64) -> bool {
    value & HANDLE != 0
}

/// Bits of a handle's index, and of its generation above it.
const INDEX_BITS: u32 = 24;
const GENERATION_BITS: u32 = 16;
/// The bits of a handle a view's record carries (`crate::descriptor`).
pub(crate) const RECORD_BITS: u32 = INDEX_BITS + GENERATION_BITS;
const RECORD_MASK: u64 = (1 << RECORD_BITS) - 1;

fn handle_of(index: u32, generation: u16) -> u64 {
    HANDLE | u64::from(generation) << INDEX_BITS | u64::from(index)
}

/// The index and generation of `value`, if it has a handle's shape.
fn parts(value: u64) -> Option<(u32, u16)> {
    if !is_handle(value) || value & !(HANDLE | RECORD_MASK) != 0 {
        return None;
    }
    Some(((value & ((1 << INDEX_BITS) - 1)) as u32, (value >> INDEX_BITS) as u16))
}

/// The bits a view's record carries for `value` (a handle where a view's
/// address was): a value of another shape is recorded with generation 0,
/// which no handle has.
pub(crate) fn to_record(value: u64) -> u64 {
    match parts(value) {
        Some(_) => value & RECORD_MASK,
        None => value & ((1 << INDEX_BITS) - 1),
    }
}

/// The handle a view's record names by [`to_record`]'s bits.
pub(crate) fn from_record(bits: u64) -> u64 {
    HANDLE | bits & RECORD_MASK
}

/// What a handle stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A level set read whole into a range of its own (the title's fresh
    /// range): the levels from `first` on, laid out from offset 0.
    Whole,
    /// A texture's in-place memory: every level at its place in the full
    /// layout, per slice, of which the levels from `first` on are resident.
    InPlace,
}

/// A range the title asks for.
#[derive(Clone, Copy, Debug)]
pub struct Range {
    pub kind: Kind,
    /// The title's texinfo (its address: a name for the diagnostics).
    pub texinfo: usize,
    /// The class's key (the class table entry's first qword).
    pub class: u64,
    /// The console description of the class's full texture, as the title's
    /// `tex_desc_to_d3d_desc_thunk(class + 8, bind 8, allow_swizzle 1)`
    /// writes it and as the title's views of the texture carry it.
    pub desc: [u32; 14],
    /// The first title level (of `desc`'s levels) the range will hold when
    /// its reads have landed.
    pub first: u32,
    /// The bytes the title asked its allocator for.
    pub size: u64,
    /// The title's CPU reads this texture's finest level
    /// ([`cpu_image`]): a plain image of level 0 is kept when it is detiled.
    pub cpu_read: bool,
    /// A whole range whose bytes are the image of the description shifted
    /// to start at `first` (width and height halved `first` times, `first`
    /// levels fewer), not a prefix of the full description's image: the
    /// title's cube view of a whole range (`desc_rewrite_texture_srv_mip_range`
    /// 0x144ECC6C6), whose faces lie one such image apart.
    pub shifted: bool,
    /// What names its content but the first level ([`Name`]); none where
    /// the front end found no file record for the texinfo.
    pub content: Option<Content>,
}

/// A mip texture's content but its first level: the hash of its mip file's
/// path (the file record's +36) and the texinfo's index in that file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Content {
    pub path: u32,
    pub index: u32,
}

/// Exact identity of a streamed mip texture across `Kind::Whole` handle swaps:
/// its `(path, index)` content key when known, or its `texinfo` address as a
/// fallback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MipIdentity {
    Content(u32, u32),
    Texinfo(usize),
}

impl MipIdentity {
    pub(crate) fn of_range(range: &Range) -> Option<Self> {
        range
            .content
            .map(|c| Self::Content(c.path, c.index))
            .or_else(|| (range.texinfo != 0).then_some(Self::Texinfo(range.texinfo)))
    }
}

/// What names a mip handle's texture: its content and the first title level
/// it holds (module comment, "Kept textures").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Name {
    path: u32,
    index: u32,
    first: u32,
}

/// With [`kept_check`]: a hash of the detiled bytes of each (level, slice)
/// piece of a texture, with the kind and `shifted` of the handle whose read
/// brought it.
type Hashes = BTreeMap<(u32, u32), (u64, Kind, bool)>;

/// Per-slice bitmask tracker for streamed mip completions (`XIAOHU_STREAM_FAST=1`).
///
/// Keeps up to four slices inline (zero heap allocation for standard 2D
/// textures and small arrays) and spills to a heap vector only when a valid
/// slice index `>= 4` is marked. Invalid slice indices (`>= max_slices`) are
/// ignored before resizing. Each bit `1u16 << level` tracks one mip level
/// (`0..=15`).
struct SliceMasks {
    max_slices: u32,
    storage: SliceMaskStorage,
}

enum SliceMaskStorage {
    Inline([u16; 4]),
    Heap(Vec<u16>),
}

impl SliceMasks {
    fn new(max_slices: u32) -> Self {
        Self { max_slices, storage: SliceMaskStorage::Inline([0; 4]) }
    }

    #[inline]
    fn mark(&mut self, level: u32, slice: u32) {
        if slice >= self.max_slices {
            return;
        }
        let Some(bit) = 1u16.checked_shl(level) else {
            return;
        };
        let idx = slice as usize;
        match &mut self.storage {
            SliceMaskStorage::Inline(arr) if idx < arr.len() => {
                arr[idx] |= bit;
            }
            SliceMaskStorage::Inline(arr) => {
                let mut vec = Vec::with_capacity(idx + 1);
                vec.extend_from_slice(arr);
                vec.resize(idx + 1, 0);
                vec[idx] |= bit;
                self.storage = SliceMaskStorage::Heap(vec);
            }
            SliceMaskStorage::Heap(vec) => {
                if idx >= vec.len() {
                    vec.resize(idx + 1, 0);
                }
                vec[idx] |= bit;
            }
        }
    }

    fn missing(&self, from: u32, to: u32, slices: u32) -> usize {
        if from >= to || slices == 0 {
            return 0;
        }
        debug_assert!(to <= 16);
        let width = to - from;
        let expected: u16 = if width >= 16 {
            u16::MAX
        } else {
            (((1u32 << width) - 1) << from) as u16
        };
        let per_slice = expected.count_ones() as usize;
        let want = slices as usize;
        let masks: &[u16] = match &self.storage {
            SliceMaskStorage::Inline(arr) => arr,
            SliceMaskStorage::Heap(vec) => vec,
        };
        let present = want.min(masks.len());
        let mut missing = 0usize;
        for &mask in &masks[..present] {
            missing += (expected & !mask).count_ones() as usize;
        }
        missing + (want - present) * per_slice
    }
}

/// Tracks which `(level, slice)` pieces of a [`Change`] have been detiled.
///
/// Small changes (`<= 64` pieces) use a single inline bitword (`Inline`).
/// Larger ordinary arrays (`<= 16` levels) group completed levels by present
/// slice (`SparseSliceMasks`) without allocating for absent slices, or use
/// [`SliceMasks`] when `XIAOHU_STREAM_FAST=1`. Other ranges fall back to
/// `BTreeSet<(u32, u32)>`.
enum DonePieces {
    Inline { first: u32, slices: u32, missing: u64 },
    SparseSliceMasks(BTreeMap<u32, u16>),
    Set(BTreeSet<(u32, u32)>),
    Masks(SliceMasks),
}

impl DonePieces {
    fn for_range(levels: std::ops::Range<u32>, slices: u32) -> Self {
        let count = u64::from(levels.end.saturating_sub(levels.start)) * u64::from(slices);
        if count > 64 {
            return if levels.end <= u16::BITS {
                Self::SparseSliceMasks(BTreeMap::new())
            } else {
                Self::Set(BTreeSet::new())
            };
        }
        let missing = if count == 64 { u64::MAX } else { (1u64 << count) - 1 };
        Self::Inline { first: levels.start, slices, missing }
    }

    fn for_shape(shape: Option<&Arc<Shape>>, new: (u32, u32), use_masks: bool) -> Self {
        if let Some(shape) = shape {
            let layout = shape.layout();
            let slices = if layout.desc.dimension == xiaohu_formats::texture::Dimension::Tex3d {
                1
            } else {
                layout.slices
            };
            if use_masks && layout.desc.mips <= 16 {
                return Self::Masks(SliceMasks::new(slices));
            }
            return Self::for_range(new.0..new.1.min(layout.desc.mips), slices);
        }
        Self::Set(BTreeSet::new())
    }

    fn extend(&mut self, pieces: impl IntoIterator<Item = (u32, u32)>) {
        match self {
            Self::Inline { first, slices, missing } => {
                for (level, slice) in pieces {
                    if slice < *slices
                        && let Some(row) = level.checked_sub(*first)
                        && let Some(bit) = row
                            .checked_mul(*slices)
                            .and_then(|base| base.checked_add(slice))
                            .filter(|&bit| bit < 64)
                    {
                        *missing &= !(1u64 << bit);
                    }
                }
            }
            Self::SparseSliceMasks(done) => {
                for (level, slice) in pieces {
                    if let Some(bit) = 1u16.checked_shl(level) {
                        *done.entry(slice).or_default() |= bit;
                    }
                }
            }
            Self::Set(set) => set.extend(pieces),
            Self::Masks(masks) => {
                for (level, slice) in pieces {
                    masks.mark(level, slice);
                }
            }
        }
    }

    fn missing(&self, from: u32, to: u32, slices: u32) -> usize {
        match self {
            Self::Inline { missing, .. } => missing.count_ones() as usize,
            Self::SparseSliceMasks(done) => {
                if from >= to || slices == 0 {
                    return 0;
                }
                debug_assert!(to <= u16::BITS);
                let shift = |level| u16::MAX.checked_shl(level).unwrap_or(0);
                let mask = shift(from) & !shift(to);
                let expected = (to - from) as usize * slices as usize;
                let present = done
                    .range(..slices)
                    .map(|(_, bits)| (*bits & mask).count_ones() as usize)
                    .sum::<usize>();
                expected - present
            }
            Self::Set(set) => (from..to)
                .flat_map(|level| (0..slices).map(move |slice| (level, slice)))
                .filter(|p| !set.contains(p))
                .count(),
            Self::Masks(masks) => masks.missing(from, to, slices),
        }
    }

    #[inline]
    fn uses_masks(&self) -> bool {
        matches!(self, Self::Masks(_))
    }
}

/// A change of a handle's level set ([`hand_out`], [`set_levels`]).
struct Change {
    /// Its number in the handle's changes.
    id: u64,
    /// The first title level the handle holds once it is complete.
    first: u32,
    /// The title levels it brings, `[from, to)`: those the handle did not
    /// hold before it (none for a drop).
    new: (u32, u32),
    /// The texture of its levels; none where the layout library does not
    /// know the description, or the host makes no such texture.
    shape: Option<Arc<Shape>>,
    hosted: Option<Arc<Hosted>>,
    /// Its buffers not yet landed and detiled.
    open: u32,
    issued: bool,
    /// At least one of its storage reads failed.
    read_failed: bool,
    /// The new levels' pieces detiled from its buffers, (level, slice).
    done: DonePieces,
    /// With `range.cpu_read`: level 0's slices detiled for this change.
    cpu_slices: BTreeMap<u32, Vec<u8>>,
    /// The name of its texture, if the handle's content has one.
    name: Option<Name>,
    /// Its texture was found in the store ([`Store::find`]): the change is
    /// one of its users and reads nothing (but with [`kept_check`]); with
    /// the texture's hashes.
    found: bool,
    found_hashes: Option<Arc<Hashes>>,
    /// With [`kept_check`]: the hashes of the pieces its reads brought.
    hashes: Hashes,
}

/// A handle's record.
struct Record {
    range: Range,
    /// `range.desc` as the views' descriptions are compared
    /// (`crate::resource::placed_desc_key`).
    key: [u32; 14],
    /// The texture the handle shows (the registry's entry at the handle):
    /// its first title level, shape and texture. None before the first
    /// change is complete.
    shown: Option<(u32, Arc<Shape>, Arc<Hosted>)>,
    /// The name under which the store has the texture shown, if it is the
    /// store's (the handle is one of its users); with [`kept_check`], its
    /// pieces' hashes.
    shown_name: Option<Name>,
    shown_hashes: Option<Arc<Hashes>>,
    /// Changes not resolved, oldest first.
    changes: VecDeque<Change>,
    next_change: u64,
    /// With `range.cpu_read`: the first successfully uploaded image of level 0.
    cpu_image: Option<CpuImage>,
    /// A loaded handle's own ([`hand_out_loaded`]); none for a mip handle.
    /// A loaded handle's `range` is its texture as one load: the texture
    /// object for the texinfo, no class, kind [`Kind::Whole`] from level 0,
    /// its bytes' size; it has no changes, and shows its one texture from
    /// its hand-out on.
    loaded: Option<Box<Loading>>,
}

/// A transient buffer: the destination of one read of a handle.
struct Buffer {
    handle: u64,
    /// The change it was asked for; none: its bytes are dropped (a handle
    /// not known, or with no change open).
    change: Option<u64>,
    /// Its place in the range's image (from the value of the memory field).
    offset: u64,
    /// Its bytes: the map's reference, given up when every byte has landed
    /// (module comment, "Release").
    memory: Arc<Memory>,
    /// The pieces said landed ([`landed`]): disjoint ranges from its start,
    /// start to end, those that meet or touch joined; the bytes they cover;
    /// whether a request into it failed.
    landed: BTreeMap<usize, usize>,
    covered: usize,
    failed: bool,
    /// With [`kept_check`], a read of a change answered from the store:
    /// what its bytes are compared with.
    check: Option<Box<Check>>,
}

// The storage workers return allocations to the issuing threads. Keep the
// search bounded even for small reads. Never wait for the pool (Drop can
// run under MIPS), and never acquire MIPS while holding the pool.
#[derive(Default)]
struct ReadPool(Mutex<Vec<Box<[u8]>>>);

static READ_POOL: ReadPool = ReadPool(Mutex::new(Vec::new()));

impl ReadPool {
    const LIMIT: usize = 32 << 20;
    const SLOTS: usize = 16;

    fn zeroed(&self, len: usize) -> Box<[u8]> {
        let reused = self.0.try_lock().ok().and_then(|mut pool| {
            let i = pool.iter().rposition(|b| b.len() == len)?;
            Some(pool.swap_remove(i))
        });
        if let Some(mut bytes) = reused {
            // A plain or stored request may write fewer bytes than its
            // destination size. Those gaps must still read as zero.
            bytes.fill(0);
            bytes
        } else {
            vec![0; len].into_boxed_slice()
        }
    }

    fn recycle(&self, bytes: Box<[u8]>, pressure: crate::commit_pressure::CommitPressure) {
        let Ok(mut pool) = self.0.try_lock() else { return };
        if pressure != crate::commit_pressure::CommitPressure::Normal {
            let idle = std::mem::take(&mut *pool);
            drop(pool);
            drop(idle);
        } else if pool.len() < Self::SLOTS && bytes.len() <= Self::LIMIT - pool.iter().map(|b| b.len()).sum::<usize>() {
            pool.push(bytes);
        } else {
            drop(pool);
            drop(bytes);
        }
    }
}

// Copy ops keep their subresource indices until Host::mips_send records them.
// Recycle only after the Op drops; never wait for this pool because that Drop
// can run under MIPS/OPS, and never acquire MIPS while holding the pool.
#[derive(Default)]
struct CopyPool(Mutex<Vec<Vec<(u32, u32)>>>);

static COPY_POOL: CopyPool = CopyPool(Mutex::new(Vec::new()));

impl CopyPool {
    const LIMIT: usize = 1 << 20;
    const SLOTS: usize = 16;
    const MAX_CAPACITY: usize = 8_192;

    fn take(&self, capacity: usize) -> Vec<(u32, u32)> {
        let reused = self.0.try_lock().ok().and_then(|mut pool| {
            let i = pool
                .iter()
                .enumerate()
                .filter(|(_, values)| values.capacity() >= capacity)
                .min_by_key(|(_, values)| values.capacity())
                .map(|(i, _)| i)?;
            Some(pool.swap_remove(i))
        });
        let mut values = reused.unwrap_or_default();
        values.clear();
        if values.capacity() < capacity {
            values.reserve_exact(capacity);
        }
        values
    }

    fn recycle(
        &self,
        mut values: Vec<(u32, u32)>,
        pressure: crate::commit_pressure::CommitPressure,
    ) {
        values.clear();
        let Ok(mut pool) = self.0.try_lock() else { return };
        if pressure != crate::commit_pressure::CommitPressure::Normal {
            let idle = std::mem::take(&mut *pool);
            drop(pool);
            drop(idle);
            drop(values);
        } else {
            let bytes = values.capacity().saturating_mul(std::mem::size_of::<(u32, u32)>());
            let used = pool.iter().fold(0usize, |total, values| {
                total.saturating_add(
                    values.capacity().saturating_mul(std::mem::size_of::<(u32, u32)>()),
                )
            });
            if values.capacity() != 0
                && values.capacity() <= Self::MAX_CAPACITY
                && pool.len() < Self::SLOTS
                && bytes <= Self::LIMIT.saturating_sub(used)
            {
                pool.push(values);
            } else {
                drop(pool);
                drop(values);
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct CopySubresources(Vec<(u32, u32)>);

impl CopySubresources {
    fn with_capacity(capacity: usize) -> Self {
        Self(COPY_POOL.take(capacity))
    }

    fn push(&mut self, subresource: (u32, u32)) {
        self.0.push(subresource);
    }
}

impl std::ops::Deref for CopySubresources {
    type Target = [(u32, u32)];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<'a> IntoIterator for &'a CopySubresources {
    type Item = &'a (u32, u32);
    type IntoIter = std::slice::Iter<'a, (u32, u32)>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl Drop for CopySubresources {
    fn drop(&mut self) {
        COPY_POOL.recycle(
            std::mem::take(&mut self.0),
            crate::commit_pressure::current(),
        );
    }
}

/// A transient buffer's bytes, reusable only after the last reference: the
/// map's, and one per storage request that names memory in them, from the
/// request's enqueue to its end ([`Hold`]).
struct Memory {
    at: *mut u8,
    len: usize,
}

// SAFETY: plain heap memory, written by the storage workers through their
// requests' destinations (each request its own bytes) and read by the
// detiling once every byte has landed.
unsafe impl Send for Memory {}
unsafe impl Sync for Memory {}

impl Memory {
    /// `len` zeroed bytes.
    fn zeroed(len: usize) -> Arc<Memory> {
        let at = Box::into_raw(READ_POOL.zeroed(len)).cast::<u8>();
        Arc::new(Memory { at, len })
    }

    /// The bytes, to read.
    ///
    /// # Safety
    /// Every byte has landed: no request writes them but one that brings
    /// bytes already landed again (said, [`OUTSIDE`]).
    unsafe fn bytes(&self) -> &[u8] {
        // SAFETY: `zeroed`'s allocation, live while `self` is; the caller's.
        unsafe { std::slice::from_raw_parts(self.at, self.len) }
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        // SAFETY: the box from zeroed, reclaimed only here after the
        // registration and every outstanding storage hold are gone.
        let bytes = unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(self.at, self.len)) };
        READ_POOL.recycle(bytes, crate::commit_pressure::current());
    }
}

/// What a storage request whose destination lies in a transient buffer
/// holds, from its enqueue ([`destination`]) to its end ([`landed`], or the
/// request dropped unrun): the buffer's memory, and the bytes of it the
/// request writes, `[from, from + len)` from its start.
pub struct Hold {
    memory: Arc<Memory>,
    from: usize,
    len: usize,
}

/// A read made only for [`kept_check`]: the found texture and what filled
/// it, and what the read brings had the change not been found.
struct Check {
    name: Name,
    key: [u32; 14],
    kind: Kind,
    shifted: bool,
    first: u32,
    new: (u32, u32),
    shape: Arc<Shape>,
    hosted: Arc<Hosted>,
    expected: Option<Arc<Hashes>>,
}

/// An index of handles: its next handle's generation and its record.
struct Slot {
    generation: u16,
    record: Option<Record>,
}

#[derive(Default)]
struct Mips {
    slots: Vec<Slot>,
    free: VecDeque<u32>,
    /// By the address of their bytes.
    buffers: BTreeMap<usize, Buffer>,
    store: Store,
}

static MIPS: Mutex<Option<Mips>> = Mutex::new(None);

fn with_mips<R>(f: impl FnOnce(&mut Mips) -> R) -> R {
    // Before the lock: when `XIAOHU_MIP_HANDLES_AHEAD` is enabled, the thread
    // that makes textures ahead is started by the run's first call here, not
    // under the locks at its first texture.
    if crate::perf_flags::mip_handles_ahead() {
        ensure_ahead_started();
    }
    // The submission and the title's jobs wait for this lock.
    let _raised = crate::ceiling::raise();
    with_locked_mips(MIPS.lock().unwrap_or_else(|e| e.into_inner()), f)
}

// Both handle changes and submissions can evict the last owner of a texture.
// Hosted::drop can enter host retirement and release COM objects.
fn with_locked_mips<R>(guard: std::sync::MutexGuard<'_, Option<Mips>>, f: impl FnOnce(&mut Mips) -> R) -> R {
    let mut guard = TextureLock::new(guard);
    let mips = guard.get_or_insert_with(Mips::default);
    let result = f(mips);
    let deferred = std::mem::take(&mut mips.store.deferred);
    drop(guard);
    drop(deferred);
    result
}

/// Buffers registered and not landed: with none, a request's destination
/// is title memory, with no look at the map ([`destination`]).
static BUFFERS: AtomicU64 = AtomicU64::new(0);

/// What a drain puts on the queue for the handles (`Host::texture_send`),
/// in the order queued.
pub(crate) enum Op {
    /// Detiled levels into a change's texture: per subresource, the
    /// footprint of its bytes in `buffer`.
    Upload { into: Arc<Hosted>, buffer: ID3D12Resource, copies: Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)> },
    /// Levels a change keeps, from the texture the handle showed into the
    /// change's: (source subresource, destination subresource).
    Copy {
        from: Arc<Hosted>,
        into: Arc<Hosted>,
        subresources: CopySubresources,
    },
    /// `hosted` is the handle's texture from now on: the copies before
    /// this go ahead of the submission whose drain has it, and the slots
    /// showing the handle are made again after them.
    Shows { handle: u64, hosted: Arc<Hosted> },
}
// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Op {}

static OPS: Mutex<Vec<Op>> = Mutex::new(Vec::new());

fn queue(ops: impl IntoIterator<Item = Op>) {
    put(&mut OPS.lock().unwrap_or_else(|e| e.into_inner()), ops);
}

/// Puts `ops` on the queue `queued` (under its lock) and, when
/// `XIAOHU_MIP_HANDLES_AHEAD` is enabled, hands the textures they copy into
/// or show to the thread that makes them ahead of the drain ([`ahead`]).
fn put(queued: &mut Vec<Op>, ops: impl IntoIterator<Item = Op>) {
    let from = queued.len();
    queued.extend(ops);
    if from == queued.len() || !crate::perf_flags::mip_handles_ahead() {
        return;
    }
    let pressure = crate::commit_pressure::current();
    let mut last: Option<&Arc<Hosted>> = None;
    for op in &queued[from..] {
        let hosted = match op {
            Op::Upload { into, .. } | Op::Copy { into, .. } => into,
            Op::Shows { hosted, .. } => hosted,
        };
        // (A change's upload or copies and its showing name one texture.)
        if last.is_none_or(|l| !Arc::ptr_eq(l, hosted)) {
            ahead(hosted, pressure);
        }
        last = Some(hosted);
    }
}

/// Maximum workers in the [`ahead`] mip texture pre-creation pool when
/// `XIAOHU_TEX_WORKER_POOLS` is enabled.
const AHEAD_MAX_WORKERS: usize = 4;
/// Places held in the queue of the workers that make textures ahead.
const AHEAD_PLACES: usize = 16384;
/// Textures each of the pool's workers awake is left with before another is
/// woken: a change queues a handful, which one worker that is still warm makes
/// sooner than several woken for one each.
const AHEAD_BACKLOG: usize = 16;

/// Outcome of handing one texture to the mip-ahead worker(s).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AheadEnqueue {
    Queued,
    Settled,
    CriticalPressure,
    NoPlace,
}

/// Reason a speculative mip-ahead job was skipped by a worker instead of
/// making its texture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AheadSkip {
    CriticalPressure,
    Dropped,
    Settled,
}

/// Counts of speculative mip-ahead jobs skipped instead of making a texture,
/// since the last periodic [`line`].
struct AheadSkipCounters {
    critical_enqueue: AtomicU64,
    critical_worker: AtomicU64,
    dropped: AtomicU64,
    settled: AtomicU64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct AheadSkips {
    critical_enqueue: u64,
    critical_worker: u64,
    dropped: u64,
    settled: u64,
}

impl AheadSkips {
    fn critical_total(self) -> u64 {
        self.critical_enqueue.saturating_add(self.critical_worker)
    }

    fn any(self) -> bool {
        self.critical_enqueue > 0
            || self.critical_worker > 0
            || self.dropped > 0
            || self.settled > 0
    }
}

impl AheadSkipCounters {
    const fn new() -> Self {
        Self {
            critical_enqueue: AtomicU64::new(0),
            critical_worker: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            settled: AtomicU64::new(0),
        }
    }

    fn record_enqueue_critical(&self) {
        self.critical_enqueue.fetch_add(1, Relaxed);
    }

    fn record_worker_skip(&self, skip: AheadSkip) {
        match skip {
            AheadSkip::CriticalPressure => self.critical_worker.fetch_add(1, Relaxed),
            AheadSkip::Dropped => self.dropped.fetch_add(1, Relaxed),
            AheadSkip::Settled => self.settled.fetch_add(1, Relaxed),
        };
    }

    fn take(&self) -> AheadSkips {
        AheadSkips {
            critical_enqueue: self.critical_enqueue.swap(0, Relaxed),
            critical_worker: self.critical_worker.swap(0, Relaxed),
            dropped: self.dropped.swap(0, Relaxed),
            settled: self.settled.swap(0, Relaxed),
        }
    }
}

static AHEAD_SKIPS: AheadSkipCounters = AheadSkipCounters::new();

fn ahead_allowed_under(pressure: crate::commit_pressure::CommitPressure) -> bool {
    pressure != crate::commit_pressure::CommitPressure::Critical
}

fn enqueue_ahead<T>(
    item: &Arc<T>,
    settled: bool,
    pressure: crate::commit_pressure::CommitPressure,
    push: impl FnOnce(Weak<T>) -> bool,
) -> AheadEnqueue {
    if settled {
        return AheadEnqueue::Settled;
    }
    if !ahead_allowed_under(pressure) {
        return AheadEnqueue::CriticalPressure;
    }
    if push(Arc::downgrade(item)) {
        AheadEnqueue::Queued
    } else {
        AheadEnqueue::NoPlace
    }
}

fn record_ahead_enqueue(outcome: AheadEnqueue, skips: &AheadSkipCounters, no_place: Option<&AtomicU64>) {
    match outcome {
        AheadEnqueue::Queued | AheadEnqueue::Settled => {}
        AheadEnqueue::CriticalPressure => skips.record_enqueue_critical(),
        AheadEnqueue::NoPlace => {
            if let Some(counter) = no_place {
                counter.fetch_add(1, Relaxed);
            }
        }
    }
}

/// Has the `xiaohu-mips-ahead` worker(s) make `hosted`'s texture before the
/// drain that sends its copies needs it, unless commit pressure is critical
/// (in which case the drain makes it on demand and the skip is counted).
fn ahead(hosted: &Arc<Hosted>, pressure: crate::commit_pressure::CommitPressure) {
    let outcome = enqueue_ahead(hosted, hosted.settled(), pressure, |weak| {
        if crate::perf_flags::tex_worker_pools() {
            ahead_pool().is_none_or(|queue| queue.push(weak))
        } else {
            ahead_thread().is_none_or(|send| send.try_send(weak).is_ok())
        }
    });
    record_ahead_enqueue(outcome, &AHEAD_SKIPS, Some(&AHEAD_NO_PLACE));
}

type AheadQueue = std::sync::Arc<crate::work_queue::WorkQueue<Weak<Hosted>>>;

/// The hand-over to the `xiaohu-mips-ahead` worker pool when
/// `XIAOHU_TEX_WORKER_POOLS=1` (and `XIAOHU_MIP_HANDLES_AHEAD=1`).
/// Workers run at `THREAD_PRIORITY_BELOW_NORMAL` so pre-creation never
/// starves frame threads on small processors.
fn ahead_pool() -> Option<&'static AheadQueue> {
    static POOL: OnceLock<Option<AheadQueue>> = OnceLock::new();
    POOL.get_or_init(|| {
        let workers = crate::work_queue::pool_workers(
            crate::work_queue::available_parallelism(),
            AHEAD_MAX_WORKERS,
        );
        crate::work_queue::spawn_pool(
            "xiaohu-mips-ahead",
            workers,
            Some(AHEAD_PLACES),
            AHEAD_BACKLOG,
            |name| {
                xiaohu_tracy::thread_name(name);
                crate::host::texture_thread();
                crate::work_queue::set_below_normal_priority();
                crate::ceiling::joins(crate::ceiling::Work::Lands);
            },
            |hosted: Weak<Hosted>| {
                let _bg = crate::hitch::bg_alloc_scope();
                if let Err(skip) = make_ahead_of(
                    hosted,
                    crate::commit_pressure::current(),
                    Hosted::settled,
                    Hosted::make_ahead,
                ) {
                    AHEAD_SKIPS.record_worker_skip(skip);
                }
            },
        )
    })
    .as_ref()
}

/// Ensures the active mip pre-creation worker(s) are started outside `MIPS`.
fn ensure_ahead_started() {
    if crate::perf_flags::tex_worker_pools() {
        let _ = ahead_pool();
    } else {
        let _ = ahead_thread();
    }
}

/// The hand-over to the legacy single thread `xiaohu-mips-ahead` ([`ahead`]),
/// used when `XIAOHU_TEX_WORKER_POOLS` is off.
fn ahead_thread() -> Option<&'static std::sync::mpsc::SyncSender<Weak<Hosted>>> {
    static THREAD: OnceLock<Option<std::sync::mpsc::SyncSender<Weak<Hosted>>>> = OnceLock::new();
    let thread = THREAD.get_or_init(|| {
        let (send, receive) = std::sync::mpsc::sync_channel::<Weak<Hosted>>(AHEAD_PLACES);
        let work = move || {
            crate::host::texture_thread();
            let _bg = crate::hitch::bg_alloc_scope();
            for hosted in receive {
                if let Err(skip) = make_ahead_of(
                    hosted,
                    crate::commit_pressure::current(),
                    Hosted::settled,
                    Hosted::make_ahead,
                ) {
                    AHEAD_SKIPS.record_worker_skip(skip);
                }
            }
        };
        match std::thread::Builder::new().name("xiaohu-mips-ahead".into()).spawn(work) {
            Ok(_) => Some(send),
            Err(e) => {
                tracing::warn!("mip handles: no thread to make textures ahead, the drains make them: {e}");
                None
            }
        }
    });
    thread.as_ref()
}

/// Textures left to the drain because the queue of the thread that makes
/// them ahead had no place ([`ahead`]). Written under the queue's lock
/// ([`OPS`]), so by one thread at a time; in every build.
static AHEAD_NO_PLACE: AtomicU64 = AtomicU64::new(0);

/// [`AHEAD_NO_PLACE`] since the start.
pub(crate) fn ahead_no_place() -> u64 {
    AHEAD_NO_PLACE.load(Relaxed)
}

/// One texture for the worker(s) that make textures ahead: made with `make`
/// if commit pressure is not critical, it still lives, and `settled` says none
/// made it yet.
fn make_ahead_of<T>(
    item: Weak<T>,
    pressure: crate::commit_pressure::CommitPressure,
    settled: impl FnOnce(&T) -> bool,
    make: impl FnOnce(&T),
) -> Result<(), AheadSkip> {
    if !ahead_allowed_under(pressure) {
        return Err(AheadSkip::CriticalPressure);
    }
    let Some(item) = item.upgrade() else {
        return Err(AheadSkip::Dropped);
    };
    if settled(&item) {
        return Err(AheadSkip::Settled);
    }
    make(&item);
    Ok(())
}

/// What waits for the submission about to start, in order.
pub(crate) fn take() -> Vec<Op> {
    let _zone = xiaohu_tracy::zone_fine!("mips: take queued operations");
    let ops = std::mem::take(&mut *OPS.lock().unwrap_or_else(|e| e.into_inner()));
    // Measure the queued copies together, with neither MIPS nor OPS held.
    // A normal build needs no driver queries for these counters.
    #[cfg(feature = "diagnostics")]
    for op in &ops {
        if let Op::Copy { into, subresources, .. } = op {
            let bytes = subresources.iter().fold(0u64, |total, &(_, to)| {
                total.saturating_add(footprint(into.desc(), to).map_or(0, |f| f.3))
            });
            add(CARD_COPIES, subresources.len() as u64);
            add(CARD_BYTES, bytes);
        }
    }
    ops
}

/// The record of `handle`, or the premise its use breaks: not of a
/// handle's shape or never handed out ([`UNKNOWN`]), released ([`STALE`]).
fn record(m: &mut Mips, handle: u64) -> Result<&mut Record, usize> {
    record_in(&mut m.slots, handle)
}

/// [`record`], in the handles' slots alone (beside the store).
fn record_in(slots: &mut [Slot], handle: u64) -> Result<&mut Record, usize> {
    let (index, generation) = parts(handle).ok_or(UNKNOWN)?;
    let slot = slots.get_mut(index as usize).ok_or(UNKNOWN)?;
    if generation == 0 {
        return Err(UNKNOWN);
    }
    if slot.generation != generation {
        return Err(STALE);
    }
    slot.record.as_mut().ok_or(STALE)
}

/// Opens a change of `r` to the levels from `first` on, bringing `new`:
/// with the store's texture of its name if it has one (no read), else a
/// texture of its own.
fn open_change(store: &mut Store, r: &mut Record, first: u32, new: (u32, u32)) {
    let shape = crate::texevents::handle_shape(&r.key, first);
    let name = r.range.content.filter(|_| !r.range.cpu_read).map(|c| Name { path: c.path, index: c.index, first });
    let found = match (&shape, name) {
        (Some(_), Some(name)) if !store.reads_again(name, new, crate::cardmem::texture_swing().is_some()) => {
            store.find(name, &r.key, r.range.texinfo)
        }
        _ => None,
    };
    let (hosted, found, found_hashes) = match found {
        Some((hosted, hashes)) => (Some(hosted), true, hashes),
        None => (shape.as_deref().and_then(Hosted::for_handle), false, None),
    };
    if shape.is_none() {
        premise(PLACE, || {
            format!(
                "the layout library knows no console layout of texinfo {:#x}'s description (class {:#x}): its levels \
                 are not uploaded",
                r.range.texinfo, r.range.class
            )
        });
    }
    let id = r.next_change;
    r.next_change += 1;
    let done = DonePieces::for_shape(shape.as_ref(), new, crate::perf_flags::stream_fast());
    r.changes.push_back(Change {
        id,
        first,
        new,
        shape,
        hosted,
        open: 0,
        issued: false,
        read_failed: false,
        done,
        cpu_slices: BTreeMap::new(),
        name,
        found,
        found_hashes,
        hashes: Hashes::new(),
    });
}

/// The levels of `r`'s description.
fn levels_of(r: &Record) -> u32 {
    crate::texevents::handle_shape(&r.key, 0).map_or(0, |s| s.layout().desc.mips)
}

/// A handle for `range`, with a host texture of its levels being filled: the
/// change is open until [`issued`]. Never 0.
pub fn hand_out(range: &Range) -> u64 {
    add(if range.kind == Kind::Whole { HANDED_WHOLE } else { HANDED_IN_PLACE }, 1);
    let key = crate::resource::placed_desc_key(&range.desc);
    if range.content.is_none() && !range.cpu_read {
        let texinfo = range.texinfo;
        premise(KEPT_UNNAMED, || format!("texinfo {texinfo:#x} handed out with no name: its textures are not kept"));
    }
    let mut record = Record {
        range: *range,
        key,
        shown: None,
        shown_name: None,
        shown_hashes: None,
        changes: VecDeque::new(),
        next_change: 0,
        cpu_image: None,
        loaded: None,
    };
    let mips = levels_of(&record);
    with_mips(|m| {
        open_change(&mut m.store, &mut record, range.first, (range.first, mips.max(range.first)));
        let handle = insert(m, record);
        if handle != HANDLE {
            crate::texevents::handle_created(handle);
        }
        handle
    })
}

/// `record` under a handle of its own: [`HANDLE`] (no record's) when every
/// index is in use.
fn insert(m: &mut Mips, record: Record) -> u64 {
    let index = match m.free.pop_front() {
        Some(i) => i,
        None if m.slots.len() < 1 << INDEX_BITS => {
            m.slots.push(Slot { generation: 1, record: None });
            m.slots.len() as u32 - 1
        }
        None => {
            premise(UNKNOWN, || "every handle index is in use: a handle of no record is handed out".into());
            let _ = let_go(&mut m.store, &record);
            return HANDLE;
        }
    };
    let slot = &mut m.slots[index as usize];
    slot.record = Some(record);
    handle_of(index, slot.generation)
}

/// The record of a mip handle, or the premise its use breaks ([`record`]'s,
/// or [`OTHER_KIND`] for a loaded handle).
fn mip_record(m: &mut Mips, handle: u64) -> Result<&mut Record, usize> {
    record(m, handle).and_then(|r| if r.loaded.is_some() { Err(OTHER_KIND) } else { Ok(r) })
}

/// `handle`'s record goes and its index is free: a handle used from now on
/// names no record. Its registry entry leaves with it
/// (`crate::texevents::handle_released`, under the handles' lock: a change
/// that completes on a worker finds the record gone, and shows nothing at
/// the handle again).
fn free(m: &mut Mips, handle: u64) {
    let Some((index, _)) = parts(handle) else { return };
    let Some(slot) = m.slots.get_mut(index as usize) else { return };
    slot.record = None;
    slot.generation = slot.generation.wrapping_add(1).max(1);
    m.free.push_back(index);
    crate::texevents::handle_released(handle);
}

/// The in-place handle's level set becomes the levels from `first` on
/// (fewer than it holds: a growth, whose new levels' reads follow; more: a
/// drop, with no read). The change is open until [`issued`]; the handle
/// shows its levels as before until the change is complete. A change may be
/// opened while an earlier one of the handle still waits for its reads: they
/// resolve in the order they were opened. Returns the exclusive end of the
/// mip interval to read, or `None` if the handle is invalid.
pub fn set_levels(handle: u64, first: u32) -> Option<u32> {
    with_mips(|m| {
        if let Err(kind) = mip_record(m, handle).map(|_| ()) {
            premise(kind, || format!("set_levels({handle:#x}, {first})"));
            return None;
        }
        let r = record_in(&mut m.slots, handle).ok()?;
        // A queued change can supply the next one's inherited levels only
        // if it succeeds. With no predecessor pending, use the level set
        // actually shown, or request every level if none ever succeeded.
        let before = r
            .changes
            .back()
            .map(|c| c.first)
            .or_else(|| r.shown.as_ref().map(|(first, ..)| *first))
            .unwrap_or_else(|| levels_of(r));
        add(if first < before { GROWN } else { SHRUNK }, 1);
        let end = before.max(first);
        open_change(&mut m.store, r, first, (first, end));
        Some(end)
    })
}

/// Whether the front end makes the storage reads of the handle's open
/// change: not for one whose texture was found in the store (but with
/// [`kept_check`], which reads it to compare). A handle not known reads, as
/// before ([`read_into`] counts it).
pub fn wants_reads(handle: u64) -> bool {
    with_mips(|m| match mip_record(m, handle) {
        Ok(r) => kept_check() || !r.changes.back().is_some_and(|c| !c.issued && c.found),
        Err(_) => true,
    })
}

/// The front end made no read of `len` bytes for a change answered from
/// the store (counted).
pub fn not_read(len: u64) {
    add(READS_SAVED, 1);
    add(READ_BYTES_SAVED, len);
}

/// The destination of one read of the handle's open change: real memory of
/// `len` bytes, for the bytes the title's memory held from `offset` (from
/// the value of the memory field) on. The title's read is issued with this
/// address; the bytes that land in it are this module's. Never null: for a
/// handle not known, or with no open change, the bytes are dropped when they
/// have landed (counted, said once).
pub fn read_into(handle: u64, offset: u64, len: u64) -> *mut u8 {
    if len == 0 {
        return std::ptr::NonNull::<u8>::dangling().as_ptr();
    }
    add(READS, 1);
    add(READ_BYTES, len);
    // Made (and zeroed) before the lock by default: every way through below
    // keeps it, and zeroing megabytes under `MIPS` held up the other threads.
    let prepared = crate::perf_flags::mip_read_alloc_ahead().then(|| Memory::zeroed(len as usize));
    with_mips(|m| {
        let mut check = None;
        let change = match mip_record(m, handle) {
            Err(kind) => {
                premise(kind, || format!("read_into({handle:#x}, {offset:#x}, {len:#x})"));
                None
            }
            Ok(r) => {
                if offset.saturating_add(len) > r.range.size {
                    let size = r.range.size;
                    premise(PLACE, || {
                        format!("a read {offset:#x}+{len:#x} of handle {handle:#x} runs past its range of {size:#x} bytes")
                    });
                }
                let (key, kind, shifted) = (r.key, r.range.kind, r.range.shifted);
                match r.changes.back_mut().filter(|c| !c.issued) {
                    // A change answered from the store: read only for the
                    // check, which the change does not wait for.
                    Some(c) if c.found => {
                        if let (true, Some(name), Some(shape), Some(hosted)) =
                            (kept_check(), c.name, c.shape.clone(), c.hosted.clone())
                        {
                            check = Some(Box::new(Check {
                                name,
                                key,
                                kind,
                                shifted,
                                first: c.first,
                                new: c.new,
                                shape,
                                hosted,
                                expected: c.found_hashes.clone(),
                            }));
                        } else {
                            premise(KEPT_READ, || {
                                format!("read_into({handle:#x}, {offset:#x}, {len:#x}) of a change answered from the store")
                            });
                        }
                        None
                    }
                    Some(c) => {
                        c.open += 1;
                        Some(c.id)
                    }
                    None => {
                        premise(NO_CHANGE, || format!("read_into({handle:#x}, {offset:#x}, {len:#x}) with no change open"));
                        None
                    }
                }
            }
        };
        let memory = prepared.unwrap_or_else(|| Memory::zeroed(len as usize));
        let at = memory.at;
        m.buffers.insert(
            at as usize,
            Buffer { handle, change, offset, memory, landed: BTreeMap::new(), covered: 0, failed: false, check },
        );
        BUFFERS.fetch_add(1, Relaxed);
        at
    })
}

/// Every read of the handle's open change has been asked for
/// ([`read_into`]): the change is complete when they have all landed, at
/// once if there is none.
pub fn issued(handle: u64) {
    let mut early = None;
    let left = with_mips(|m| {
        if let Err(kind) = mip_record(m, handle).map(|_| ()) {
            premise(kind, || format!("issued({handle:#x})"));
            return Advanced::default();
        }
        let Ok(r) = record_in(&mut m.slots, handle) else { return Advanced::default() };
        match r.changes.iter_mut().rev().find(|c| !c.issued) {
            Some(c) => {
                c.issued = true;
                if let Some(hosted) = &c.hosted
                    && makes_early(crate::perf_flags::tex_ahead_early(), c.open, c.found, hosted.settled())
                {
                    early = Some(Arc::downgrade(hosted));
                }
            }
            None => {
                premise(NO_CHANGE, || format!("issued({handle:#x}) with no change open"));
                return Advanced::default();
            }
        }
        advance(&mut m.store, handle, r, None)
    });
    if let Some(hosted) = early {
        crate::alloc_bg::enqueue_early_texture(hosted);
    }
    settle(left);
}

/// Whether the texture of a change just asked for is made while its reads are
/// under way (`XIAOHU_TEX_AHEAD_EARLY`): reads are open, it is no texture of
/// the store's and none has made it.
fn makes_early(on: bool, open: u32, found: bool, settled: bool) -> bool {
    on && open > 0 && !found && !settled
}

/// Whether a read into the handle is still to land (the title's question
/// before it releases or drops: `tex_mip_release_ready_q`,
/// `tex_mip_drop_ready_q` are true when this is false).
pub fn reads_pending(handle: u64) -> bool {
    with_mips(|m| match mip_record(m, handle) {
        Ok(r) => r.changes.iter().any(|c| c.open > 0),
        Err(kind) => {
            premise(kind, || format!("reads_pending({handle:#x})"));
            false
        }
    })
}

/// The handle is the title's no longer. Its texture is freed when no
/// submission in flight can read it and no slot shows it.
pub fn release(handle: u64) {
    release_together(&[handle]);
}

/// [`release`] of each of `handles`, in their order, under one hold of the
/// handles' lock and with one look at the kept side after them.
fn release_together(handles: &[u64]) {
    let trim = with_mips(|m| handles.iter().fold(false, |trim, &handle| release_in(m, handle) | trim));
    if trim {
        trim_store();
    }
}

/// Whether a thread holds the handles' lock now.
fn busy() -> bool {
    matches!(MIPS.try_lock(), Err(std::sync::TryLockError::WouldBlock))
}

fn release_in(m: &mut Mips, handle: u64) -> bool {
    let pending = match mip_record(m, handle) {
        Ok(r) => r.changes.iter().any(|c| c.open > 0),
        Err(kind) => {
            premise(kind, || format!("release({handle:#x})"));
            return false;
        }
    };
    if pending {
        premise(UNLANDED, || format!("handle {handle:#x} released with reads still to land (dropped as they land)"));
    }
    add(RELEASED, 1);
    let trim = if let Ok(r) = record_in(&mut m.slots, handle) {
        let_go(&mut m.store, r)
    } else {
        false
    };
    free(m, handle);
    trim
}

/// The store's textures `r` uses (its found changes', the one it shows) are
/// let go: those no other user holds are kept ([`Store::release`]).
/// Returns whether any texture entered the kept cache and may warrant a trim.
fn let_go(store: &mut Store, r: &Record) -> bool {
    let mut trim = false;
    for c in r.changes.iter().filter(|c| c.found) {
        if let (Some(name), Some(hosted)) = (c.name, &c.hosted) {
            trim |= store.release(name, hosted);
        }
    }
    if let (Some(name), Some((_, _, hosted))) = (r.shown_name, &r.shown) {
        trim |= store.release(name, hosted);
    }
    trim
}

/// The title's view write for a texture whose memory field is a handle: the
/// arguments of the console's device method 0x230 as the title's view writer
/// built them (`resource` the texture's description, `desc` the view's, with
/// the handle where the address was: words 10 and 11), and the slot. The
/// slot is made at the next submission after the texture's copies; a handle
/// with no texture yet, or not known, gets a null slot.
///
/// # Safety
/// `resource` and `desc` are readable for the call; `slot` is a descriptor
/// slot the title owns, or 0.
pub unsafe extern "system" fn view(resource: *const [u32; 14], desc: *const [u32; 16], slot: u64) {
    if resource.is_null() || desc.is_null() {
        premise(UNKNOWN, || "a view of a handle with no description".into());
        return;
    }
    // SAFETY: the caller's descriptions.
    let (resource, desc) = unsafe { (resource.read_unaligned(), desc.read_unaligned()) };
    // As every device method that writes a view does ([`view_of`]'s other caller
    // is one and has).
    crate::list::thin_before_view_write(slot, 32);
    view_of(&resource, &desc, slot, false);
}

/// [`view`], also for device method 0x230 called with a handle
/// (`via_device`: a view writer the front end does not replace; counted).
pub(crate) fn view_of(resource: &[u32; 14], desc: &[u32; 16], slot: u64, via_device: bool) {
    let _zone = xiaohu_tracy::zone_fine!("mips: a view of a handle");
    let handle = u64::from(desc[10]) | u64::from(desc[11]) << 32;
    add(if via_device { VIEWS_DEVICE } else { VIEWS }, 1);
    let first = crate::resource::first_mip(desc);
    with_mips(|m| match record(m, handle) {
        Err(kind) => premise(kind, || format!("a view of {handle:#x} at slot {slot:#x}")),
        Ok(r) => {
            if crate::resource::placed_desc_key(resource) != r.key {
                let (texinfo, class) = (r.range.texinfo, r.range.class);
                premise(OTHER_DESC, || {
                    format!(
                        "a view of handle {handle:#x} (texinfo {texinfo:#x}, class {class:#x}) with description \
                         {resource:x?}, not the handle's {:x?}",
                        r.key
                    )
                });
            }
            // Levels below those shown that a change still on its way
            // brings: the title swapped them in before their reads landed.
            if let Some((shown, ..)) = r.shown
                && first < shown
                && r.changes.iter().any(|c| c.first <= first)
            {
                premise(UNLANDED, || {
                    format!("a view of handle {handle:#x} from level {first}, whose reads have not all landed (shown from {shown})")
                });
            }
        }
    });
    if slot != 0 {
        crate::descriptor::write_mip_view(slot, View::Placed(false, *resource, *desc));
    }
}


/// Where a storage request's destination `[at, at + len)` lies.
pub enum Destination {
    /// In title memory (none of this module's).
    Title,
    /// Inside a transient buffer ([`read_into`]): written there, in the
    /// memory the hold keeps until the request has ended ([`landed`]).
    Buffer(Hold),
    /// At a handle, or partly inside a buffer: no memory to write (counted,
    /// said once).
    Refused,
}

/// Where the storage queue writes a request's bytes, asked when the request
/// is enqueued and kept with it to its end (`xiaohu_hle` dstorage
/// `enqueue_request`, `into_destination`, [`landed`]): from then on the
/// request names the memory, so a buffer's memory is held from then on.
pub fn destination(at: usize, len: usize) -> Destination {
    if is_handle(at as u64) {
        premise(OUTSIDE, || format!("a read names {at:#x}+{len:#x}: a handle, as its destination"));
        return Destination::Refused;
    }
    if BUFFERS.load(Relaxed) == 0 {
        return Destination::Title;
    }
    let end = at.saturating_add(len);
    let found = with_mips(|m| {
        let before = m.buffers.range(..=at).next_back().filter(|&(&a, b)| a + b.memory.len > at);
        let after = m.buffers.range(at..end).next().filter(|&(&a, _)| a > at);
        match (before, after) {
            (Some((&a, b)), None) if end <= a + b.memory.len => {
                Some(Destination::Buffer(Hold { memory: b.memory.clone(), from: at - a, len }))
            }
            (None, None) => Some(Destination::Title),
            _ => None,
        }
    });
    found.unwrap_or_else(|| {
        premise(OUTSIDE, || format!("a read into {at:#x}+{len:#x} runs past a mip handle's buffer"));
        Destination::Refused
    })
}

/// Adds `[from, to)` to `landed` (a buffer's pieces landed: disjoint ranges,
/// start to end), joined with those it meets or touches: the bytes it adds
/// to those covered, and whether it meets bytes already landed.
fn cover(landed: &mut BTreeMap<usize, usize>, from: usize, to: usize) -> (usize, bool) {
    // If even the rightmost candidate ends before the new range,
    // no interval touches it and there is nothing to extract.
    if landed.range(..=to).next_back().is_none_or(|(_, &end)| end < from) {
        landed.insert(from, to);
        return (to - from, false);
    }
    // Only the immediate predecessor can reach the left boundary.
    let first = landed
        .range(..from)
        .next_back()
        .filter(|&(_, &e)| e >= from)
        .map_or(from, |(&s, _)| s);
    let (mut start, mut end, mut before, mut twice) = (from, to, 0, false);
    for (s, e) in landed.extract_if(first..=to, |_, _| true) {
        twice |= s < to && e > from;
        before += e - s;
        start = start.min(s);
        end = end.max(e);
    }
    landed.insert(start, end);
    (end - start - before, twice)
}

#[test]
fn cover_inserts_sparse_ranges_and_merges_exact_touch() {
    let mut landed = BTreeMap::from([(0, 4), (16, 20)]);
    assert_eq!(cover(&mut landed, 8, 12), (4, false));
    assert_eq!(landed, BTreeMap::from([(0, 4), (8, 12), (16, 20)]));
    assert_eq!(cover(&mut landed, 4, 8), (4, false));
    assert_eq!(landed, BTreeMap::from([(0, 12), (16, 20)]));
    assert_eq!(cover(&mut landed, 11, 17), (4, true));
    assert_eq!(landed, BTreeMap::from([(0, 20)]));
    assert_eq!(cover(&mut landed, 20, 24), (4, false));
    assert_eq!(landed, BTreeMap::from([(0, 24)]));
}

/// A storage request into `into` ended, `ok` or failed (`xiaohu_hle`
/// dstorage, on the worker, before the status entry after it is written).
/// If that lies in a transient buffer, the bytes it names are landed; the
/// buffer whose every byte has then landed is detiled here and its uploads
/// queued, and the changes this completes are completed here. The request's
/// hold on the buffer's memory goes at the end.
pub fn landed(into: Destination, ok: bool) {
    let Destination::Buffer(hold) = into else { return };
    if hold.len == 0 {
        return;
    }
    let _trace = crate::slowtrace::Kind::Streaming.enter();
    // The buffer, once all its bytes have landed, with what its change
    // needs for the detiling (or, a read for the check, the found texture).
    enum Work {
        Change { id: u64, shape: Arc<Shape>, hosted: Arc<Hosted>, new: (u32, u32), cpu: bool, image: Image, origin: (Kind, bool) },
        Check(Box<Check>, Image),
    }
    type Image = Option<(Option<xiaohu_formats::texture::Layout>, u32)>;
    let mut left = Advanced::default();
    let complete = with_mips(|m| {
        // The hold keeps the memory, so no other buffer starts at its
        // address: the entry there, if any, is the hold's buffer. None: every
        // byte of it had landed before, all this request's among them.
        let start = hold.memory.at as usize;
        let (from, len) = (hold.from, hold.len);
        let Some(b) = m.buffers.get_mut(&start) else {
            premise(OUTSIDE, || {
                format!("a request of {len:#x} bytes at {from:#x} of a buffer at {start:#x} landed after all its bytes had")
            });
            return None;
        };
        let size = b.memory.len;
        if from + len > size {
            // (Not by `destination`, which refuses it: its bytes are not
            // counted.)
            let handle = b.handle;
            premise(OUTSIDE, || {
                format!("a request of {len:#x} bytes at {from:#x} of handle {handle:#x}'s buffer of {size:#x} runs past it")
            });
            return None;
        }
        let (added, twice) = cover(&mut b.landed, from, from + len);
        b.covered += added;
        b.failed |= !ok;
        if twice {
            let handle = b.handle;
            premise(OUTSIDE, || {
                format!(
                    "a request of {len:#x} bytes at {from:#x} of handle {handle:#x}'s buffer of {size:#x} brings bytes \
                     that had landed (requests that overlap): counted once"
                )
            });
        }
        if b.covered < size {
            return None;
        }
        let mut b = m.buffers.remove(&start)?;
        BUFFERS.fetch_sub(1, Relaxed);
        let handle = b.handle;
        if b.failed {
            premise(UNLANDED, || format!("a read into handle {handle:#x}'s buffer failed: its levels are not uploaded"));
        }
        // A read for the check alone: compared whether the handle lives or
        // not, with no change to wait for it.
        if let Some(check) = b.check.take() {
            if b.failed {
                return None;
            }
            let image = (check.shifted && check.first > 0).then(|| (shifted_layout(&check.key, check.first), check.first));
            return Some((b, Work::Check(check, image)));
        }
        let Ok(r) = record_in(&mut m.slots, handle) else { return None };
        let id = b.change?;
        let cpu = r.range.cpu_read;
        let origin = (r.range.kind, r.range.shifted);
        let c = r.changes.iter_mut().find(|c| c.id == id)?;
        c.read_failed |= b.failed;
        if let (Some(shape), Some(hosted), false) = (c.shape.clone(), c.hosted.clone(), c.read_failed) {
            let image = (r.range.shifted && c.first > 0).then(|| (shifted_layout(&r.key, c.first), c.first));
            return Some((b, Work::Change { id, shape, hosted, new: c.new, cpu, image, origin }));
        }
        // Retire this buffer even when the change cannot publish.
        c.open -= 1;
        left = advance(&mut m.store, handle, r, None);
        None
    });
    settle(left);
    let Some((b, work)) = complete else { return };
    let handle = b.handle;
    let shifted_image = |image: Image| match image {
        Some((Some(layout), first)) => Some((layout, first)),
        Some((None, first)) => {
            premise(PLACE, || {
                format!(
                    "the layout library knows no console layout of handle {handle:#x}'s description shifted to level \
                     {first}: its read is detiled by the full one"
                )
            });
            None
        }
        None => None,
    };
    // SAFETY: every byte of it has landed.
    let bytes = unsafe { b.memory.bytes() };
    let (id, d, shape, new, origin) = match work {
        Work::Check(check, image) => {
            let image = shifted_image(image);
            let d = detile(&check.shape, &check.hosted, check.new, b.offset, bytes, false, image.as_ref(), DETILED_BYTES, true);
            // (Its upload is not queued: the found texture stays as it is.)
            compare(&check, handle, &d.hashes);
            return;
        }
        Work::Change { id, shape, hosted, new, cpu, image, origin } => {
            let image = shifted_image(image);
            let d = detile(&shape, &hosted, new, b.offset, bytes, cpu, image.as_ref(), DETILED_BYTES, kept_check());
            if should_tex_ahead(crate::perf_flags::tex_ahead(), d.upload.is_some()) {
                let _bg = crate::hitch::bg_alloc_scope();
                let t0 = std::time::Instant::now();
                // The bytes are here still: the last moment to wait for memory.
                if hosted.make_at_landing() {
                    note_landing_made(t0.elapsed().as_nanos() as u64);
                }
            }
            (id, d, shape, new, origin)
        }
    };
    if d.misplaced {
        let (offset, size) = (b.offset, b.memory.len);
        premise(PLACE, || {
            format!(
                "a read {offset:#x}+{size:#x} of handle {handle:#x} does not hold whole the levels {}..{} it brings where \
                 the layout puts them (size {:#x}, slice size {:#x}, {} slices, {:?}, thick {}, {} samples): what it \
                 does not hold whole is not uploaded",
                new.0,
                new.1,
                shape.layout().size,
                shape.layout().slice_size,
                shape.layout().slices,
                shape.layout().desc.dimension,
                shape.layout().thick,
                shape.layout().desc.samples,
            )
        });
    }
    // The buffer goes here, its bytes in upload memory: the map's reference
    // to its memory with it, which the memory outlives while a request still
    // holds it.
    drop(b);
    let mut unused_upload = None;
    let left = with_mips(|m| {
        let Ok(r) = record_in(&mut m.slots, handle) else {
            unused_upload = d.upload;
            return Advanced::default();
        };
        let Some(c) = r.changes.iter_mut().find(|c| c.id == id) else {
            unused_upload = d.upload;
            return Advanced::default();
        };
        // Queued under the handles' lock, before a completion it allows.
        if !c.read_failed
            && let Some(upload) = d.upload
        {
            queue([upload]);
            c.cpu_slices.extend(d.cpu);
            c.done.extend(d.done);
            c.hashes.extend(d.hashes.into_iter().map(|(piece, hash)| (piece, (hash, origin.0, origin.1))));
        } else {
            unused_upload = d.upload;
        }
        c.open -= 1;
        advance(&mut m.store, handle, r, None)
    });
    // Drop any unqueued upload (and its `Arc<Hosted>`) outside `MIPS`.
    drop(unused_upload);
    settle(left);
}

/// `D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT`.
const PLACEMENT: u64 = 512;

/// What a buffer's detiling made.
struct Detiled {
    upload: Option<Op>,
    /// The upload memory's mapping, from the start of its buffer (the
    /// footprints' offsets are from there): null with no upload.
    base: *const u8,
    /// The pieces detiled, (level, slice).
    done: Vec<(u32, u32)>,
    /// A level the change brings lies partly in the buffer, or none whole.
    misplaced: bool,
    /// Level 0's slices as plain images, for [`cpu_image`].
    cpu: Vec<(u32, Vec<u8>)>,
    /// Asked for ([`kept_check`]): a hash of each piece detiled, (level,
    /// slice).
    hashes: Vec<((u32, u32), u64)>,
}

type DetilePart = (u32, u32, u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT, u32, u64);

/// Reserve the result vectors from the exact parts that survived layout checks.
fn reserve_detile_outputs(d: &mut Detiled, parts: &[DetilePart], hashes: bool, cpu: bool) {
    d.done.reserve(parts.len());
    if hashes {
        d.hashes.reserve(parts.len());
    }
    if cpu {
        d.cpu
            .reserve(parts.iter().filter(|part| part.0 == 0).count());
    }
}

/// A hash of a piece detiled into upload memory at `data` (its footprint's
/// offset from there): the bytes of its rows, not the rows' padding.
///
/// # Safety
/// `data` holds the footprint.
unsafe fn piece_hash(data: *const u8, f: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT, rows: u32, row_bytes: u64) -> u64 {
    let mut h = blake3::Hasher::new();
    let (rows, pitch) = (rows as usize, f.Footprint.RowPitch as usize);
    for row in 0..f.Footprint.Depth as usize * rows {
        // SAFETY: the caller's.
        h.update(unsafe { std::slice::from_raw_parts(data.add(f.Offset as usize + row * pitch), row_bytes as usize) });
    }
    let bytes = h.finalize();
    u64::from_le_bytes(bytes.as_bytes()[..8].try_into().expect("eight bytes"))
}

/// The console layout of the description `key` shifted to start at level
/// `first`, as the title shifts it (`desc_rewrite_texture_srv_mip_range`
/// 0x144ECC6C6: the width and the height shifted right by `first`, `first`
/// levels fewer).
fn shifted_layout(key: &[u32; 14], first: u32) -> Option<xiaohu_formats::texture::Layout> {
    let mut k = *key;
    let width = ((u64::from(k[5]) << 32) | u64::from(k[4])) >> (first & 0x3F);
    k[4] = width as u32;
    k[5] = (width >> 32) as u32;
    k[6] >>= first & 0x1F;
    let levels = ((k[7] >> 16) as u16).wrapping_sub(first as u16);
    k[7] = (k[7] & 0xFFFF) | (u32::from(levels) << 16);
    crate::resource::placed_layout(&k)
}

/// Where the layout puts level `level` of slice `slice` in the range's
/// image: `[start, end)`.
fn place(layout: &xiaohu_formats::texture::Layout, level: u32, slice: u32) -> (u64, u64) {
    let m = &layout.mips[level as usize];
    let start = u64::from(slice) * layout.slice_size + m.offset;
    let extent = match m.tail {
        Some(_) => layout.alignment,
        None => u64::from(m.pitch) * u64::from(m.rows) * u64::from(layout.desc.element_bytes),
    };
    (start, start + extent)
}

/// The subresource of `hosted` (of `shape`) that holds title level `level`
/// of slice `slice`, if it holds it.
fn subresource(shape: &Shape, hosted: &Hosted, level: u32, slice: u32) -> Option<u32> {
    let (base, held) = shape.levels();
    if level < held.max(base) {
        return None;
    }
    let d = hosted.desc();
    let mips = u32::from(d.MipLevels).max(1);
    let slices = if d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { u32::from(d.DepthOrArraySize).max(1) };
    (level - base < mips && slice < slices).then_some(slice * mips + level - base)
}

/// The footprint of subresource `sub` of a texture of description `d`, its
/// rows, the bytes of a row with no padding, and its bytes.
fn footprint(d: &D3D12_RESOURCE_DESC, sub: u32) -> Option<(D3D12_PLACED_SUBRESOURCE_FOOTPRINT, u32, u64, u64)> {
    let host = crate::host::host()?;
    let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
    let (mut rows, mut row_bytes, mut bytes) = (0u32, 0u64, 0u64);
    // SAFETY: outputs for one subresource.
    unsafe {
        host.device.GetCopyableFootprints(
            d,
            sub,
            1,
            0,
            Some(&mut footprint),
            Some(&mut rows),
            Some(&mut row_bytes),
            Some(&mut bytes),
        );
    }
    (bytes != u64::MAX && bytes > 0).then_some((footprint, rows, row_bytes, bytes))
}

/// The array slices intersecting a partial read. Whole volumes are handled
/// separately because their depth planes form one subresource.
fn read_slices(layout: &xiaohu_formats::texture::Layout, offset: u64, end: u64) -> std::ops::Range<u32> {
    let stride = layout.slice_size;
    if offset >= end || stride == 0 {
        return 0..0;
    }
    let slices = u64::from(layout.slices);
    (offset / stride).min(slices) as u32..end.div_ceil(stride).min(slices) as u32
}

/// `layout` with the complete levels of slice `slice` placed where they
/// lie in a buffer that holds the range's image from `offset`, `len` bytes:
/// one slice of the buffer's size, those levels at their offsets in it (the
/// others at 0, never detiled from it). Its detiling of a level reads the
/// level's bytes where the full layout's would read them in the image.
fn relocated(
    layout: &xiaohu_formats::texture::Layout,
    slice: u32,
    offset: u64,
    len: u64,
) -> xiaohu_formats::texture::Layout {
    let mut r = layout.clone();
    r.slices = 1;
    r.slice_size = len;
    r.size = len;
    for (level, m) in r.mips.iter_mut().enumerate() {
        let (start, end) = place(layout, level as u32, slice);
        m.offset = if start >= offset && end - offset <= len { start - offset } else { 0 };
    }
    r
}

/// `XIAOHU_MIPS_CPU_SINGLE_DETILE` / `VICTORY_MIPS_CPU_SINGLE_DETILE` (default ON;
/// `=0` detiles level 0 twice): when a streamed texture is also read by the title's
/// CPU, detiles level 0 once into WB memory and copies linear rows into upload memory.
fn mips_cpu_single_detile_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let is_off = |k: &str| {
            std::env::var(k).is_ok_and(|v| {
                matches!(
                    v.trim(),
                    "0" | "false" | "off" | "no" | "FALSE" | "OFF" | "NO"
                )
            })
        };
        !(is_off("XIAOHU_MIPS_CPU_SINGLE_DETILE") || is_off("VICTORY_MIPS_CPU_SINGLE_DETILE"))
    })
}

/// Copies a tightly-packed 2D `image` (`rows` rows of `row_bytes`) into upload
/// memory at `dst` with row stride `pitch`.
///
/// # Safety
/// `dst` must be valid for writes of at least `(rows - 1) * pitch + row_bytes`
/// bytes (or `0` when `rows == 0`).
unsafe fn copy_linear_2d_to_upload(dst: *mut u8, pitch: usize, image: &[u8], rows: usize, row_bytes: usize) {
    debug_assert!(pitch >= row_bytes && image.len() >= rows * row_bytes);
    if rows == 0 || row_bytes == 0 {
        return;
    }
    if pitch == row_bytes {
        // SAFETY: caller guarantees `dst` holds `rows * row_bytes` bytes; distinct from `image`.
        unsafe { std::ptr::copy_nonoverlapping(image.as_ptr(), dst, rows * row_bytes) };
    } else {
        for y in 0..rows {
            // SAFETY: caller guarantees each row `y * pitch .. y * pitch + row_bytes` is in bounds.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    image.as_ptr().add(y * row_bytes),
                    dst.add(y * pitch),
                    row_bytes,
                );
            }
        }
    }
}

/// Detiles the levels of `new` whose bytes lie whole in a buffer holding the
/// range's image from `offset` (`bytes`) into upload memory, as uploads into
/// `hosted`, of `shape`. A buffer that holds the whole image is detiled by
/// the layout as it is, whatever its kind (a volume's one level set, read
/// whole). A buffer that holds a part of it is cut by the levels' places,
/// for which the layout's slices must be the title's: one after the other,
/// every level of a slice in it (not 3D, thick or several samples).
///
/// `image`: the layout the range's bytes are in and the title level its
/// level 0 is, where that is not the texture's own ([`Range::shifted`]).
/// The bytes detiled are counted in `count`. With `hashes`, each piece
/// detiled is hashed ([`Detiled::hashes`]).
#[allow(clippy::too_many_arguments)]
/// Places `footprint` at `total` aligned to [`PLACEMENT`] and returns the new
/// upload end covering both `min_bytes` and `part_slice_bytes`.
fn place_detile_part(
    total: u64,
    footprint: &mut D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    rows: u32,
    min_bytes: u64,
) -> Option<u64> {
    let aligned = total.checked_next_multiple_of(PLACEMENT)?;
    let part_bytes = crate::texture::part_slice_bytes(footprint, rows)?.max(min_bytes);
    let end = aligned.checked_add(part_bytes)?;
    footprint.Offset = aligned;
    Some(end)
}

fn detile(
    shape: &Shape,
    hosted: &Arc<Hosted>,
    new: (u32, u32),
    offset: u64,
    bytes: &[u8],
    cpu: bool,
    image: Option<&(xiaohu_formats::texture::Layout, u32)>,
    count: usize,
    hashes: bool,
) -> Detiled {
    let _zone = xiaohu_tracy::zone!("mips: detile a read");
    let mut d = Detiled {
        upload: None,
        base: std::ptr::null(),
        done: Vec::new(),
        misplaced: false,
        cpu: Vec::new(),
        hashes: Vec::new(),
    };
    let (layout, shift) = match image {
        Some((layout, shift)) => (layout, *shift),
        None => (shape.layout(), 0),
    };
    let three_d = layout.desc.dimension == xiaohu_formats::texture::Dimension::Tex3d;
    let len = bytes.len() as u64;
    let Some(end) = offset.checked_add(len) else {
        d.misplaced = true;
        return d;
    };
    let whole = offset == 0 && len >= layout.size;
    if !whole && (layout.thick || three_d || layout.desc.samples != 1) {
        d.misplaced = true;
        return d;
    }
    let slices = if three_d { 0..1 } else if whole { 0..layout.slices } else { read_slices(layout, offset, end) };
    let levels = new.0.max(shift)..new.1.min(layout.desc.mips + shift);
    // Keep each slice contiguous, in the same order as the upload copies.
    // Whole reads visit every slice/mip pair, so size this list once. Partial
    // reads can cover only a small subset and keep the incremental path.
    let mut parts: Vec<DetilePart> = if whole {
        Vec::with_capacity(slices.len().saturating_mul(levels.len()))
    } else {
        Vec::new()
    };
    let mut total = 0u64;
    for slice in slices {
        for level in levels.clone() {
            if !whole {
                let (a, b) = place(layout, level - shift, slice);
                if a < offset || b > end {
                    d.misplaced |= a < end && b > offset;
                    continue;
                }
            }
            let Some(sub) = subresource(shape, hosted, level, slice) else {
                d.misplaced = true;
                continue;
            };
            let Some((mut f, rows, row_bytes, n)) = footprint(hosted.desc(), sub) else {
                d.misplaced = true;
                continue;
            };
            let Some(next_total) = place_detile_part(total, &mut f, rows, n) else {
                d.misplaced = true;
                continue;
            };
            total = next_total;
            parts.push((level, slice, sub, f, rows, row_bytes));
        }
    }
    if parts.is_empty() {
        d.misplaced = true;
        return d;
    }
    let Some((buffer, at, data)) = crate::texevents::upload_memory(total, count == LOADED_BYTES) else {
        add(NO_UPLOAD, 1);
        return d;
    };
    reserve_detile_outputs(&mut d, &parts, hashes, cpu);
    let mut copies = Vec::with_capacity(parts.len());
    let mut detile_parts = Vec::with_capacity(levels.len());
    for these in parts.chunk_by(|a, b| a.1 == b.1) {
        let slice = these[0].1;
        // (The title's slice in the layout as it is; the one slice of a
        // relocated one.)
        // Whole reads already use the full layout. Borrow it instead of
        // cloning its mip metadata once per array/cube slice.
        let relocated_layout;
        let (r, in_layout) = if whole {
            (layout, slice)
        } else {
            relocated_layout = relocated(layout, slice, offset, len);
            (&relocated_layout, 0)
        };
        let mut cpu_mip0_image: Option<Vec<u8>> = None;
        let single_detile_mip0 = cpu
            && mips_cpu_single_detile_enabled()
            && !three_d
            && shift == 0
            && these.iter().find(|p| p.0 == 0).is_some_and(|mip0| {
                let m = &layout.mips[0];
                let row_bytes = m.width as usize * layout.desc.element_bytes as usize;
                mip0.3.Footprint.Depth == 1
                    && mip0.4 == m.height
                    && (mip0.3.Footprint.RowPitch as usize) >= row_bytes
            });
        if single_detile_mip0 {
            let mip0 = these.iter().find(|p| p.0 == 0).expect("checked above");
            let m = &layout.mips[0];
            let row_bytes = m.width as usize * layout.desc.element_bytes as usize;
            let mut image = vec![0u8; row_bytes * m.height as usize];
            let slice_bytes = image.len();
            if r.detile(bytes, 0, in_layout, &mut image, row_bytes, slice_bytes).is_err() {
                add(NOT_DETILED, 1);
                continue;
            }
            // SAFETY: upload memory holds mip 0's footprint starting at `mip0.3.Offset`.
            unsafe {
                copy_linear_2d_to_upload(
                    data.add(mip0.3.Offset as usize),
                    mip0.3.Footprint.RowPitch as usize,
                    &image,
                    m.height as usize,
                    row_bytes,
                );
            }
            detile_parts.clear();
            detile_parts.extend(these.iter().filter(|p| p.0 != 0).map(|&(mip, _, _, footprint, rows, _)| {
                crate::texture::Part { mip: mip - shift, slice: in_layout, footprint, rows }
            }));
            if !detile_parts.is_empty() && !crate::texture::detile_into(r, bytes, data, &detile_parts) {
                add(NOT_DETILED, 1);
                continue;
            }
            cpu_mip0_image = Some(image);
        } else {
            detile_parts.clear();
            detile_parts.extend(these.iter().map(|&(mip, _, _, footprint, rows, _)| {
                crate::texture::Part { mip: mip - shift, slice: in_layout, footprint, rows }
            }));
            if !crate::texture::detile_into(r, bytes, data, &detile_parts) {
                add(NOT_DETILED, 1);
                continue;
            }
        }
        for &(level, slice, sub, f, rows, row_bytes) in these {
            d.done.push((level, slice));
            if hashes {
                // SAFETY: the upload memory holds the footprint, written by
                // the detiling just now.
                d.hashes.push(((level, slice), unsafe { piece_hash(data, &f, rows, row_bytes) }));
            }
            add(count, u64::from(f.Footprint.RowPitch) * u64::from(rows) * u64::from(f.Footprint.Depth));
            if cpu && level == 0 {
                if let Some(image) = cpu_mip0_image.take() {
                    d.cpu.push((slice, image));
                } else {
                    let mip = &layout.mips[0];
                    // Only the single plane that the CPU layout describes.
                    // RowPitch includes upload padding, even for block formats.
                    if mip.depth == 1 && f.Footprint.Depth == 1 && mip.height <= rows
                        && let Some(width) = mip.width.checked_mul(layout.desc.element_bytes)
                        && width <= f.Footprint.RowPitch
                    {
                        // SAFETY: detile_into just wrote these rows in the live
                        // upload buffer. Its footprint is still relative to `data`.
                        let image = unsafe { tight_upload(data, &[(sub, f)], mip.height, width) };
                        d.cpu.push((slice, image));
                    }
                }
            }
            let mut f = f;
            f.Offset += at;
            copies.push((sub, f));
        }
    }
    if !copies.is_empty() {
        d.upload = Some(Op::Upload { into: hosted.clone(), buffer, copies });
        d.base = data.wrapping_sub(at as usize).cast_const();
    }
    d
}

/// Assemble the slices in key order in the final shared allocation.
fn shared_slice_bytes(slices: BTreeMap<u32, Vec<u8>>) -> Option<Arc<[u8]>> {
    let len = slices.values().try_fold(0usize, |sum, bytes| sum.checked_add(bytes.len()))?;
    let mut image = Arc::<[u8]>::new_uninit_slice(len);
    let mut remaining = Arc::get_mut(&mut image)?;
    for bytes in slices.into_values() {
        let (dst, rest) = remaining.split_at_mut(bytes.len());
        // SAFETY: the allocations are distinct and dst has exactly bytes.len() slots.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst.as_mut_ptr().cast::<u8>(), bytes.len()) };
        remaining = rest;
    }
    // SAFETY: len is the sum of the slice lengths, and every slot was written above.
    Some(unsafe { image.assume_init() })
}

/// The plain image of level 0 of `shape`, once each of its slices was detiled.
fn cpu_image_of(slices: BTreeMap<u32, Vec<u8>>, shape: &Shape) -> Option<CpuImage> {
    let layout = shape.layout();
    if (slices.len() as u32) < layout.slices {
        return None;
    }
    let m = layout.mips.first()?;
    static DIRECT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let bytes = if *DIRECT.get_or_init(|| std::env::var("XIAOHU_MIPS_DIRECT_CPU_IMAGE").as_deref() == Ok("1")) {
        shared_slice_bytes(slices)?
    } else {
        let extra: usize = slices.values().skip(1).map(Vec::len).sum();
        let mut images = slices.into_values();
        let mut bytes = images.next()?;
        bytes.reserve(extra);
        for image in images {
            bytes.extend_from_slice(&image);
        }
        bytes.into()
    };
    Some(CpuImage {
        bytes,
        width: layout.desc.width,
        height: layout.desc.height,
        depth: layout.slices,
        row_bytes: m.width * layout.desc.element_bytes,
        rows: m.height,
    })
}

/// What [`advance`] leaves for when `MIPS` is let go ([`settle`]).
#[derive(Default)]
struct Advanced {
    /// A texture entered the kept cache.
    trim: bool,
    /// The handle, and the texture its oldest change still needs made.
    make: Option<(u64, Arc<Hosted>)>,
}

/// Resolves `r`'s changes whose reads have retired, oldest first, up to one
/// whose texture is not made yet: that one stays the oldest, and its texture
/// is asked for (`XIAOHU_MIP_MAKE_APART`). `tried`: the texture the caller has
/// just had made, or refused; it is not asked for again.
fn advance(store: &mut Store, handle: u64, r: &mut Record, tried: Option<&Arc<Hosted>>) -> Advanced {
    let mut trim = false;
    while let Some(c) = r.changes.front().filter(|c| c.issued && c.open == 0) {
        let tried = c.hosted.as_ref().zip(tried).is_some_and(|(own, tried)| Arc::ptr_eq(own, tried));
        if !tried
            && crate::perf_flags::mip_make_apart()
            && let Some(hosted) = needs_making(c, r.shown.as_ref().map(|(first, ..)| *first))
        {
            return Advanced { trim, make: Some((handle, hosted.clone())) };
        }
        let Some(c) = r.changes.pop_front() else { break };
        trim |= complete(store, handle, r, c, tried);
    }
    Advanced { trim, make: None }
}

/// The texture [`complete`] would make for `c`, if it comes to that: not one
/// of the store's, nor one made already, nor of a change that brings nothing
/// or lacks a piece. `shown`: the first level the handle shows now.
fn needs_making(c: &Change, shown: Option<u32>) -> Option<&Arc<Hosted>> {
    let hosted = c.hosted.as_ref().filter(|hosted| !c.read_failed && !c.found && !hosted.settled())?;
    let layout = c.shape.as_ref()?.layout();
    let mips = layout.desc.mips;
    let slices = if layout.desc.dimension == xiaohu_formats::texture::Dimension::Tex3d { 1 } else { layout.slices };
    let nothing_new = c.new.0 == c.new.1 && shown == Some(c.first);
    let inherits = c.new.1 < mips;
    (c.first < mips
        && !nothing_new
        && (!inherits || shown.is_some())
        && c.done.missing(c.new.0, c.new.1.min(mips), slices) == 0)
        .then_some(hosted)
}

/// Finishes what [`advance`] left: makes the texture its oldest change needs
/// with `MIPS` let go, and goes on with the handle's changes.
///
/// The making places a resource and may make a heap of 32 to 64 MiB, or wait
/// for a worker that does; the submission ([`submission`], [`sent`]), every
/// view of a handle and all storage workers wait for `MIPS` meanwhile. The
/// change stays the oldest of its record until it is resolved, so another
/// thread that comes to it waits for the same texture (`Hosted::texture_making`
/// makes it once), and the caller returns with it resolved as before. A handle
/// released meanwhile has no record any more: the texture goes with `hosted`.
fn settle(left: Advanced) {
    settle_with(left, |hosted| {
        if hosted.texture_making(Maker::Thread).1 {
            MIPS_MADE_COMPLETE.fetch_add(1, Relaxed);
        }
    });
}

/// [`settle`] with the making given.
fn settle_with(mut left: Advanced, mut make: impl FnMut(&Hosted)) {
    let mut trim = left.trim;
    while let Some((handle, hosted)) = left.make.take() {
        make(&hosted);
        left = with_mips(|m| match record_in(&mut m.slots, handle) {
            Ok(r) => advance(&mut m.store, handle, r, Some(&hosted)),
            Err(_) => Advanced::default(),
        });
        trim |= left.trim;
    }
    if trim {
        trim_store();
    }
}

/// Upper bound for the old/new subresource pairs copied when replacing a
/// complete mip grid. Partial grids stay incremental to avoid sparse reserves.
fn copy_subresource_capacity(whole: bool, levels: usize, slices: u32) -> usize {
    if whole {
        levels.checked_mul(slices as usize).unwrap_or(0)
    } else {
        0
    }
}

/// Publishes `c` once its own uploads and inherited copies cover every
/// required piece. The drain makes the slots again after those copies.
/// The prior texture loses its handle at the exchange ([`Store::release`]).
/// A change found in the store already has all its pieces (module comment,
/// "Kept textures": the order). `tried`: its texture was made, or refused,
/// before `MIPS` was taken ([`settle`]).
fn complete(store: &mut Store, handle: u64, r: &mut Record, c: Change, tried: bool) -> bool {
    if c.read_failed {
        if !c.found
            && let Some(hosted) = c.hosted
        {
            store.deferred.push(hosted);
        }
        return false;
    }
    let (Some(shape), Some(hosted)) = (c.shape, c.hosted) else { return false };
    if c.found {
        let Some(name) = c.name else { return false };
        // The texture it shows already: the change's hold is let go.
        if r.shown.as_ref().is_some_and(|(_, _, h)| Arc::ptr_eq(h, &hosted)) {
            return store.release(name, &hosted);
        }
        exchange(handle, r, c.first, shape.clone(), hosted.clone(), Vec::new());
        let trim = if let (Some(old_name), Some((_, _, old))) = (r.shown_name, &r.shown) {
            store.release(old_name, old)
        } else {
            false
        };
        r.shown = Some((c.first, shape, hosted));
        (r.shown_name, r.shown_hashes) = (Some(name), c.found_hashes);
        return trim;
    }
    let layout = shape.layout();
    if c.first >= layout.desc.mips {
        premise(PLACE, || format!("handle {handle:#x}: first level {} is outside its texture", c.first));
        store.deferred.push(hosted);
        return false;
    }
    let slices = if layout.desc.dimension == xiaohu_formats::texture::Dimension::Tex3d { 1 } else { layout.slices };
    let to_level = c.new.1.min(layout.desc.mips);
    let missing = c.done.missing(c.new.0, to_level, slices);
    if c.done.uses_masks() {
        let expected_pieces = u64::from(to_level.saturating_sub(c.new.0)) * u64::from(slices);
        crate::perf_flags::note_stream_fast_mask_completion(expected_pieces);
    }
    if missing > 0 {
        premise(PLACE, || {
            format!(
                "handle {handle:#x}: {missing} of the (level, slice) pieces of levels {}..{} it brings were in no read \
                 whole: not uploaded",
                c.new.0, c.new.1
            )
        });
        // The upload queue owns its references. Release our last hold
        // outside MIPS just as the store does for an evicted texture.
        store.deferred.push(hosted);
        return false;
    }
    // The levels it holds already, with nothing brought: no change.
    if c.new.0 == c.new.1 && r.shown.as_ref().is_some_and(|(first, ..)| *first == c.first) {
        store.deferred.push(hosted);
        return false;
    }
    // Validate every inherited piece before queuing any of the copies.
    let mut hashes = c.hashes;
    let mut ops = Vec::new();
    let kept = c.new.1..layout.desc.mips;
    if !kept.is_empty() {
        let Some((_, old_shape, old)) = &r.shown else {
            premise(PLACE, || format!("handle {handle:#x}: no complete texture supplies inherited levels {kept:?}"));
            store.deferred.push(hosted);
            return false;
        };
        let copy_levels = kept.len();
        let copy_slices = slices.min(old_shape.layout().slices);
        let mut subresources = CopySubresources::with_capacity(copy_subresource_capacity(
            true,
            copy_levels,
            copy_slices,
        ));
        for level in kept {
            for slice in 0..slices {
                let (Some(from), Some(to)) =
                    (subresource(old_shape, old, level, slice), subresource(&shape, &hosted, level, slice))
                else {
                    premise(PLACE, || format!("handle {handle:#x}: cannot copy inherited level {level} slice {slice}"));
                    store.deferred.push(hosted);
                    return false;
                };
                subresources.push((from, to));
                if let Some(&h) = r.shown_hashes.as_ref().and_then(|h| h.get(&(level, slice))) {
                    hashes.insert((level, slice), h);
                }
            }
        }
        ops.push(Op::Copy { from: old.clone(), into: hosted.clone(), subresources });
    }
    // The uploads may have drained already. The result of creating this
    // resource, including an allocation failure, is fixed for this change.
    let tex = if tried {
        hosted.made()
    } else {
        let (tex, created) = hosted.texture_making(Maker::Thread);
        if created {
            MIPS_MADE_COMPLETE.fetch_add(1, Relaxed);
        }
        tex
    };
    if tex.is_none() {
        store.deferred.push(hosted);
        return false;
    }
    exchange(handle, r, c.first, shape.clone(), hosted.clone(), ops);
    let hashes = kept_check().then(|| Arc::new(hashes));
    let indexed = match c.name {
        Some(name) => store.enter(name, r.key, &hosted, hashes.clone()).then_some(name),
        _ => None,
    };
    let trim = if let (Some(old_name), Some((_, _, old))) = (r.shown_name, &r.shown) {
        store.release(old_name, old)
    } else {
        false
    };
    if r.range.cpu_read && r.cpu_image.is_none() {
        r.cpu_image = cpu_image_of(c.cpu_slices, &shape);
    }
    r.shown = Some((c.first, shape, hosted));
    (r.shown_name, r.shown_hashes) = (indexed, hashes);
    trim
}

/// `hosted` (of `shape`, from title level `first`) is `handle`'s texture
/// from now on, after `ops`: the registry's entry and the ops under the
/// queue's lock, so a drain takes both or neither (its making of the
/// handle's slots finds the new entry). A texture no drain has sent waits
/// behind the handle's entry until the drain that takes these ops has
/// sent them (`crate::texevents::handle_shows`, `handle_sent`): that drain
/// finds it waiting, as the registry has it before the ops are queued.
fn exchange(handle: u64, r: &Record, first: u32, shape: Arc<Shape>, hosted: Arc<Hosted>, mut ops: Vec<Op>) {
    ops.push(Op::Shows { handle, hosted: hosted.clone() });
    add(EXCHANGED, 1);
    let mip_id = MipIdentity::of_range(&r.range);
    let mut queued = OPS.lock().unwrap_or_else(|e| e.into_inner());
    crate::texevents::handle_shows(handle, r.key, first, shape, hosted, mip_id);
    put(&mut queued, ops);
}

/// A plain image of a texture's level ([`cpu_image`]: level 0;
/// [`level_image`]: the level asked for): tight rows (of blocks for a
/// block-compressed format), slices in order.
#[derive(Clone, Debug)]
pub struct CpuImage {
    pub bytes: std::sync::Arc<[u8]>,
    /// The level's width and height in texels, and its depth (a volume's)
    /// or slices.
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    /// The bytes of one row (of blocks) in `bytes`, and the rows of a slice.
    pub row_bytes: u32,
    pub rows: u32,
}

/// The plain image of level 0 kept for a handle handed out with
/// [`Range::cpu_read`]; none while level 0 has not been detiled for it.
pub fn cpu_image(handle: u64) -> Option<CpuImage> {
    with_mips(|m| match mip_record(m, handle) {
        Ok(r) => r.cpu_image.clone(),
        Err(kind) => {
            premise(kind, || format!("cpu_image({handle:#x})"));
            None
        }
    })
}

// ---------------------------------------------------------------------------
// Kept textures (module comment).

/// Fallback for untracked pieces. Frames until the allocator is assumed
/// to count the drop as free. A slot can keep the texture for up to
/// `crate::texevents`' two frames of linger, and its memory goes when the
/// submissions running at the drop have finished (`crate::host::retire`).
const GOING_FRAMES: u64 = 3;

mod given_back;
mod maintenance;
pub use given_back::given_back;

/// Opt-in (`XIAOHU_MIPS_RETIRE_COARSER=1` / `VICTORY_MIPS_RETIRE_COARSER=1`,
/// default OFF): when the kept mip store is short of room, retire coarser
/// kept mip sets of the same source `(path, index)` and description first
/// whenever a usable finer mip set is present.
fn retire_coarser_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_MIPS_RETIRE_COARSER",
        "VICTORY_MIPS_RETIRE_COARSER",
        "retire coarser kept mip sets first when short of room",
    )
}

/// The operations the mip store needs from a hosted texture. Monomorphized
/// for the production `Arc<Hosted>` and deterministic store tests.
trait StoreTexture: Clone {
    fn same(&self, other: &Self) -> bool;
    fn unmade(&self) -> bool;
    fn bytes(&self) -> Option<u64>;
    fn placement(&self) -> Option<&crate::texheap::Placement>;

    fn leaving(&self) -> bool {
        self.placement().is_some_and(crate::texheap::Placement::leaving)
    }
}

impl StoreTexture for Arc<Hosted> {
    fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(self, other)
    }

    fn unmade(&self) -> bool {
        self.as_ref().unmade()
    }

    fn bytes(&self) -> Option<u64> {
        self.as_ref().bytes()
    }

    fn placement(&self) -> Option<&crate::texheap::Placement> {
        self.as_ref().placement()
    }
}

/// A texture of the store.
struct Stored<T = Arc<Hosted>> {
    hosted: T,
    /// The description it is of: a name found with another is not taken.
    key: [u32; 14],
    /// The handles that show it and the open changes that took it; none:
    /// kept, at `since` in [`Store::kept`], of `bytes`.
    users: u32,
    since: u64,
    bytes: u64,
    /// With [`kept_check`]: its pieces' hashes.
    hashes: Option<Arc<Hashes>>,
}

/// First mip levels present in [`Store`], indexed by source `(path, index)`.
/// Lookups scan only the few mip variants retained for that source texture.
#[derive(Default)]
struct ContentIndex(HashMap<(u32, u32), Vec<u32>>);

impl ContentIndex {
    fn insert(&mut self, name: Name) {
        let levels = self.0.entry((name.path, name.index)).or_default();
        if !levels.contains(&name.first) {
            levels.push(name.first);
        }
    }

    fn remove(&mut self, name: Name) {
        if let Some(levels) = self.0.get_mut(&(name.path, name.index)) {
            levels.retain(|&f| f != name.first);
            if levels.is_empty() {
                self.0.remove(&(name.path, name.index));
            }
        }
    }

    /// The first levels of `name`'s source in the index finer than its own.
    fn finer(&self, name: Name) -> impl Iterator<Item = u32> + '_ {
        self.0
            .get(&(name.path, name.index))
            .into_iter()
            .flatten()
            .copied()
            .filter(move |&f| f < name.first)
    }

    #[cfg(test)]
    fn has_finer(&self, name: Name) -> bool {
        self.finer(name).next().is_some()
    }
}

/// Every complete mip texture on the card by its name (module comment,
/// "Kept textures"). Under the handles' lock.
struct Store<T = Arc<Hosted>> {
    by_name: HashMap<Name, Stored<T>>,
    by_content: ContentIndex,
    /// Keep removed textures alive until `with_locked_mips` releases MIPS.
    deferred: Vec<T>,
    /// The kept side, least recently kept first: by when, the name.
    kept: BTreeMap<u64, maintenance::Kept>,
    tick: u64,
    kept_bytes: u64,
    sweep: maintenance::Sweep,
    /// Fallback for non-pooled drops. Pooled pieces are counted by the
    /// allocator through actual destruction, never in both places.
    going: VecDeque<(u64, u64, u64)>,
    /// `(frame, room_look)` of the last look at the card's memory ([`Store::trim`]).
    looked: Option<(u64, u64)>,
    /// The kept-side ceiling at that look before commit-pressure scaling.
    ceiling: u64,
    /// The effective kept-side limit at that look after commit-pressure scaling (zero without a budget).
    limit: u64,
    /// Card budget deficit recorded at the last look ([`Store::trim`]).
    pressure_need: u64,
    /// Whether the higher automatic kept-mip ceiling is currently active.
    high_tier: bool,
    /// Last host RAM + commit headroom sample from submission.
    headroom: Option<MemoryHeadroom>,
    /// Gradual kept-cache ceiling stepped down under `XIAOHU_VRAM_WATERMARKS`
    /// `low_reserve` (`None` when reserve is comfortable or switch is off).
    watermark_limit: Option<u64>,
}

impl<T> Default for Store<T> {
    fn default() -> Self {
        Self {
            by_name: HashMap::new(),
            by_content: ContentIndex::default(),
            deferred: Vec::new(),
            kept: BTreeMap::new(),
            tick: 0,
            kept_bytes: 0,
            sweep: maintenance::Sweep::default(),
            going: VecDeque::new(),
            looked: None,
            ceiling: 0,
            limit: 0,
            pressure_need: 0,
            high_tier: false,
            headroom: None,
            watermark_limit: None,
        }
    }
}

impl<T: StoreTexture> Store<T> {
    #[cfg(test)]
    fn insert_entry(&mut self, name: Name, stored: Stored<T>) {
        self.insert_entry_indexed(name, stored, true);
    }

    fn insert_entry_indexed(&mut self, name: Name, stored: Stored<T>, index_content: bool) {
        if let Some(replaced) = self.by_name.insert(name, stored) {
            self.deferred.push(replaced.hosted);
        }
        if index_content {
            self.by_content.insert(name);
        }
    }

    fn remove_entry(&mut self, name: Name) -> Option<Stored<T>> {
        let removed = self.by_name.remove(&name)?;
        if !self.by_content.0.is_empty() {
            self.by_content.remove(name);
        }
        Some(removed)
    }

    /// A finer set of `name`'s source in the store that a handle of
    /// description `key` could be given ([`Store::find`]): made, and of that
    /// description. Only such a set lets a coarser one go.
    fn has_usable_finer(&self, name: Name, key: &[u32; 14]) -> bool {
        self.by_content.finer(name).any(|first| {
            self.by_name
                .get(&Name { first, ..name })
                .is_some_and(|s| s.key == *key && !s.hosted.unmade())
        })
    }

    /// Whether the kept side is at its ceiling with `adding` more bytes, or
    /// the card was short of room at the last look ([`drop_reason`]). Only
    /// then does a coarser kept set make way for a finer one of its source:
    /// with room to spare it stays, for a re-stream that starts coarse.
    fn short_of_room(&self, adding: u64) -> bool {
        drop_reason(self.limit, self.kept_bytes.saturating_add(adding), None).is_some() || self.pressure_need > 0
    }

    /// Drops older coarser kept entries (`entry.first > name.first`) for the
    /// same `(path, index)` when a finer level set is inserted or kept, if
    /// the finer one is made, the coarser ones are of its description, and
    /// the store is short of room ([`Store::short_of_room`]).
    /// Retaining the index in place avoids allocating a temporary name list.
    fn drop_coarser_kept(&mut self, name: Name, frame: u64) {
        let Some(finer_key) = self.by_name.get(&name).filter(|s| !s.hosted.unmade()).map(|s| s.key) else {
            return;
        };
        if !self.short_of_room(0) {
            return;
        }
        let key = (name.path, name.index);
        let mut empty = false;
        if let Some(levels) = self.by_content.0.get_mut(&key) {
            levels.retain(|&first| {
                if first <= name.first {
                    return true;
                }
                let candidate = Name { path: name.path, index: name.index, first };
                let stored = self.by_name.get(&candidate);
                // Every change to `by_name` goes through `insert_entry` and
                // `remove_entry`; release builds still drop a stale level.
                debug_assert!(stored.is_some(), "{candidate:?} is in the content index but not in the store");
                let Some(stored) = stored else { return false };
                if stored.users > 0 || stored.key != finer_key {
                    return true;
                }
                if let Some(removed) = self.by_name.remove(&candidate) {
                    self.kept.remove(&removed.since);
                    self.kept_bytes = self.kept_bytes.saturating_sub(removed.bytes);
                    KEPT_BYTES_ATOMIC.store(self.kept_bytes, Relaxed);
                    if !removed.hosted.leaving() {
                        self.going.push_back((crate::host::started(), frame, removed.bytes));
                    }
                    self.deferred.push(removed.hosted);
                    add(COARSER_RETIRED, 1);
                }
                false
            });
            empty = levels.is_empty();
        }
        if empty {
            self.by_content.0.remove(&key);
        }
    }

    /// Whether a change that brings the levels `new` reads them although the
    /// texture of `name` is kept: only while `XIAOHU_TEST_TEXTURE_SWING` takes
    /// the detail down and up (`swinging`). Its way up asks for what it let go
    /// seconds before; answered from the kept side it would land nothing, where
    /// a drive comes to textures the card never had. A texture a handle shows
    /// is shared, as in a drive.
    fn reads_again(&self, name: Name, new: (u32, u32), swinging: bool) -> bool {
        swinging && new.0 < new.1 && self.by_name.get(&name).is_some_and(|s| s.users == 0)
    }

    /// The texture of `name` for a change of a handle of description `key`
    /// (texinfo `texinfo`, for the premise), now one of its users, with its
    /// hashes; none: not on the card (counted).
    fn find(&mut self, name: Name, key: &[u32; 14], texinfo: usize) -> Option<(T, Option<Arc<Hashes>>)> {
        let Some(s) = self.by_name.get_mut(&name) else {
            add(NOT_FOUND, 1);
            return None;
        };
        if s.key != *key {
            let other = s.key;
            premise(KEPT_OTHER_DESC, || {
                format!("{name:?} (texinfo {texinfo:#x}) asked for with description {key:x?}; the store's is of {other:x?}")
            });
            add(NOT_FOUND, 1);
            return None;
        }
        if s.hosted.unmade() {
            add(NOT_FOUND, 1);
            return None;
        }
        if s.users == 0 {
            self.kept.remove(&s.since);
            self.kept_bytes = self.kept_bytes.saturating_sub(s.bytes);
            KEPT_BYTES_ATOMIC.store(self.kept_bytes, Relaxed);
            add(FROM_KEPT, 1);
        } else {
            add(FROM_SHOWN, 1);
        }
        s.users += 1;
        Some((s.hosted.clone(), s.hashes.clone()))
    }

    /// `hosted`, a complete texture of `name` that a handle shows from now
    /// on, made by a change that was not found: the store's, with that
    /// handle its user, unless a texture of the name has users already (it
    /// was read again while another was on its way: shown, not indexed). A
    /// kept one of the name is dropped for it.
    fn enter(&mut self, name: Name, key: [u32; 14], hosted: &T, hashes: Option<Arc<Hashes>>) -> bool {
        self.enter_at(name, key, hosted, hashes, crate::frame::current(), retire_coarser_enabled())
    }

    fn enter_at(
        &mut self,
        name: Name,
        key: [u32; 14],
        hosted: &T,
        hashes: Option<Arc<Hashes>>,
        frame: u64,
        retire_coarser: bool,
    ) -> bool {
        if let Some(s) = self.by_name.get(&name) {
            if s.users > 0 {
                add(NOT_INDEXED, 1);
                return false;
            }
            self.kept.remove(&s.since);
            self.kept_bytes = self.kept_bytes.saturating_sub(s.bytes);
            KEPT_BYTES_ATOMIC.store(self.kept_bytes, Relaxed);
            add(SUPERSEDED, 1);
        }
        self.insert_entry_indexed(
            name,
            Stored { hosted: hosted.clone(), key, users: 1, since: 0, bytes: 0, hashes },
            retire_coarser,
        );
        if retire_coarser {
            self.drop_coarser_kept(name, frame);
        }
        true
    }

    /// One user of `name`'s texture `hosted` lets it go (a handle released,
    /// another texture shown in its place, a found change discarded). With
    /// none left it is kept, if the host made it (and, when
    /// `XIAOHU_MIPS_RETIRE_COARSER=1` and the store is short of room, no
    /// usable finer mip set of the same texture is in it); else it leaves
    /// the store. Returns `true` when a texture enters the kept cache (caller
    /// should invoke [`trim_store`] after releasing `MIPS`).
    fn release(&mut self, name: Name, hosted: &T) -> bool {
        self.release_at(name, hosted, crate::frame::current(), retire_coarser_enabled())
    }

    fn release_at(&mut self, name: Name, hosted: &T, frame: u64, retire_coarser: bool) -> bool {
        let (bytes, key, kept) = {
            let Some(s) = self.by_name.get_mut(&name).filter(|s| s.hosted.same(hosted)) else { return false };
            s.users = s.users.saturating_sub(1);
            if s.users > 0 {
                return false;
            }
            (s.hosted.bytes(), s.key, maintenance::Kept::of(name, &s.hosted))
        };
        let Some(bytes) = bytes else {
            if let Some(removed) = self.remove_entry(name) {
                self.deferred.push(removed.hosted);
            }
            return false;
        };
        if retire_coarser && self.short_of_room(bytes) && self.has_usable_finer(name, &key) {
            if let Some(removed) = self.remove_entry(name) {
                if !removed.hosted.leaving() {
                    self.going.push_back((crate::host::started(), frame, bytes));
                }
                self.deferred.push(removed.hosted);
                add(COARSER_RETIRED, 1);
            }
            return false;
        }
        self.tick += 1;
        if let Some(s) = self.by_name.get_mut(&name) {
            (s.since, s.bytes) = (self.tick, bytes);
        }
        self.kept.insert(self.tick, kept);
        self.kept_bytes += bytes;
        KEPT_BYTES_ATOMIC.store(self.kept_bytes, Relaxed);
        add(KEPT_ENTERED, 1);
        if retire_coarser {
            self.drop_coarser_kept(name, frame);
        }
        true
    }

    fn update_headroom(&mut self, sample: Option<MemoryHeadroom>) {
        self.headroom = sample;
        self.looked = None;
        if self.high_tier && !allows_high_tier(sample, true) {
            self.high_tier = false;
        }
    }

    /// Evicts kept textures, least recently kept first, until the kept store is
    /// within its ceiling and the host textures' heaps have the free space the
    /// card's budget asks for (module comment, "The limit"; pending drops are
    /// credited by the allocator or `going`). Evicted [`Hosted`] handles are
    /// queued in `self.deferred` and dropped OUTSIDE `MIPS` by `with_locked_mips`.
    /// The card is queried once per `(frame, room_look)`; the ceiling is enforced
    /// at every keep because a frame can release tens of textures. Capped at
    /// [`MAX_TRIM_EVICTIONS`] textures per call unless critically close to or
    /// over the card's hard budget.
    fn trim(
        &mut self,
        frame: u64,
        room_look: u64,
        figures: Option<crate::cardmem::Figures>,
        texheap: Option<[u64; 2]>,
        sampled_deficit: Option<u64>,
        finished: u64,
    ) {
        if self.kept.is_empty() {
            return;
        }
        if self.looked == Some((frame, room_look)) {
            self.trim_to_limit(frame, MAX_TRIM_EVICTIONS);
            return;
        }
        self.looked = Some((frame, room_look));
        self.going.retain(|&(started, at, _)| finished < started || frame < at + GOING_FRAMES);
        let Some(f) = usable_card_figures(figures) else {
            premise(KEPT_NO_BUDGET, || {
                "the system reports no budget for the card's memory: nothing is kept, or up to XIAOHU_KEPT_CAP_MB if set"
                    .into()
            });
            let (cap, override_env) = effective_kept_bytes_cap_info();
            self.ceiling = kept_limit_for_budget(false, cap, override_env);
            self.limit = kept_limit_under(self.ceiling, crate::commit_pressure::current());
            self.pressure_need = 0;
            self.high_tier = false;
            self.trim_to_limit(frame, usize::MAX);
            return;
        };
        let (cap, override_env) = effective_kept_bytes_cap_info();
        let base_limit = kept_limit_for_budget(true, cap, override_env);
        let (scaled, next_high_tier) = scaled_kept_limit(
            base_limit,
            Some(f.target()),
            self.headroom,
            self.high_tier,
            override_env || crate::cardmem::card12_profile(),
        );
        self.ceiling = scaled;
        self.high_tier = next_high_tier;
        if let Some(stock_ceiling) = crate::vram_stock::kept_ceiling_for(
            self.ceiling,
            kept_bytes_cap_for(total_physical_ram()),
            override_env,
        ) {
            self.ceiling = stock_ceiling;
        }
        if let Some(small_cap) = small_target_kept_cap(
            f.target(),
            override_env,
            crate::perf_flags::small_card_stream_guard(),
        ) {
            self.ceiling = self.ceiling.min(small_cap);
        }
        if let Some(gov_limit) = crate::vram_governor::kept_limit_override() {
            self.ceiling = self.ceiling.min(gov_limit);
        }
        let wm_trim = crate::cardmem::trim_pressure();
        let wm_low = crate::cardmem::low_reserve();
        let pre_wm_limit = self.ceiling;
        let wm_override = step_watermark_kept_limit(
            &mut self.watermark_limit,
            self.kept_bytes,
            self.ceiling,
            wm_trim,
            wm_low,
        );
        if let Some(wm_limit) = wm_override {
            self.ceiling = self.ceiling.min(wm_limit);
        }
        self.limit = kept_limit_under(self.ceiling, crate::commit_pressure::current());
        let critical = f.used.saturating_add(CRITICAL_BUDGET_HEADROOM) >= f.budget;
        let cap = if critical {
            emergency_trim_cap_for(f.budget)
        } else {
            MAX_TRIM_EVICTIONS
        };
        let kept_before = self.kept_bytes;
        let mut evicted = self.trim_to_limit(frame, cap);
        if wm_override.is_some() && self.limit < pre_wm_limit {
            let dropped = kept_before.saturating_sub(self.kept_bytes);
            if dropped > 0 {
                crate::cardmem::note_watermark_saved(
                    crate::cardmem::WatermarkConsumer::Mips,
                    dropped,
                );
            }
        }
        let asked = sampled_deficit.unwrap_or_else(|| trim_deficit(f));
        self.pressure_need = asked;
        if asked == 0 {
            return;
        }
        let asked = free_space_asked(asked, f.reserve(), crate::perf_flags::kept_trim_bound());
        // Snapshot before the block pass. Each new drop is credited once
        // here, even if its whole heap disappears before the next DXGI look.
        let asked = self.going.iter().fold(asked, |left, g| left.saturating_sub(g.2));
        let dropped = self.compact(frame, f);
        let mut free = match texheap {
            Some([heaps, taken]) => heaps.saturating_sub(taken).saturating_add(dropped),
            None => u64::MAX,
        };
        while evicted < cap
            && let Some(why) = drop_reason(self.limit, self.kept_bytes, Some(Room { free, asked }))
        {
            let Some(bytes) = self.drop_oldest(frame, why) else { break };
            free = free.saturating_add(bytes);
            evicted += 1;
        }
    }

    /// Holds the kept side at once to the last look's ceiling at the commit
    /// `pressure` now ([`kept_limit_under`]), with no new look at the card.
    /// Never raises `limit`; the next look sets it anew. Evicted handles are
    /// queued in `self.deferred` and dropped OUTSIDE `MIPS`.
    fn trim_for_commit_pressure(
        &mut self,
        pressure: crate::commit_pressure::CommitPressure,
        frame: u64,
    ) {
        self.limit = self.limit.min(kept_limit_under(self.ceiling, pressure));
        if self.kept.is_empty() {
            return;
        }
        self.trim_to_limit(frame, usize::MAX);
    }

    fn trim_to_limit(&mut self, frame: u64, cap: usize) -> usize {
        let mut evicted = 0;
        while evicted < cap
            && let Some(why) = drop_reason(self.limit, self.kept_bytes, None)
        {
            if self.drop_oldest(frame, why).is_none() {
                break;
            }
            evicted += 1;
        }
        evicted
    }

    /// The least recently kept texture leaves the store (counted, for `why`):
    /// its bytes, none with nothing kept.
    fn drop_oldest(&mut self, frame: u64, why: crate::cardmem::KeptDrop) -> Option<u64> {
        let (&since, _) = self.kept.first_key_value()?;
        self.drop_kept(frame, since, why)
    }

    fn drop_kept(&mut self, frame: u64, since: u64, why: crate::cardmem::KeptDrop) -> Option<u64> {
        let name = self.kept.remove(&since)?.name;
        let s = self.remove_entry(name)?;
        self.kept_bytes = self.kept_bytes.saturating_sub(s.bytes);
        KEPT_BYTES_ATOMIC.store(self.kept_bytes, Relaxed);
        if !s.hosted.leaving() {
            self.going.push_back((crate::host::started(), frame, s.bytes));
        }
        add(DROPPED, 1);
        add(DROPPED_BYTES, s.bytes);
        crate::texevents::note_kept_evicted();
        crate::cardmem::kept_dropped(why, s.bytes);
        self.deferred.push(s.hosted);
        Some(s.bytes)
    }
}

/// The heaps' room at a look at the card ([`Store::trim`]): their free
/// bytes (with those dropped that may not have gone yet) and the free bytes
/// the card's target asks for.
#[derive(Clone, Copy)]
struct Room {
    free: u64,
    asked: u64,
}

/// Why the least recently kept texture leaves the store now, with the
/// kept side's ceiling `limit` (zero: nothing is kept) and `kept` bytes
/// kept, and the heaps' `room` at a look at the card; none: it stays. The
/// ceiling is checked first, at every keep; the target only at a look.
fn drop_reason(limit: u64, kept: u64, room: Option<Room>) -> Option<crate::cardmem::KeptDrop> {
    use crate::cardmem::KeptDrop;
    if limit == 0 || kept > limit {
        return Some(KeptDrop::Ceiling);
    }
    room.filter(|r| r.free < r.asked).map(|_| KeptDrop::Target)
}

/// The free space of the streamed textures' heaps for which kept textures go
/// one by one, with the card's `deficit` ([`trim_deficit`]). Dropped so, they
/// leave free space in heaps that stay, not less memory in use: `bound`
/// (`XIAOHU_KEPT_TRIM_BOUND`) stops at the `reserve` the next textures take,
/// and a use past the budget is left to the sweep that empties whole heaps
/// ([`Store::compact`]). Without it, a use past the target from other pools
/// asks for more free space than the heaps can have, and nothing is kept.
fn free_space_asked(deficit: u64, reserve: u64, bound: bool) -> u64 {
    if bound { deficit.min(reserve) } else { deficit }
}

/// Maximum kept textures evicted in a single `Store::trim` call while still
/// safely inside the card's hard budget.
const MAX_TRIM_EVICTIONS: usize = 24;
/// Gradual per-frame kept-cache step-down (16 MiB) under `low_reserve`.
const WATERMARK_LOW_STEP_BYTES: u64 = 16 << 20;
/// Floor kept-cache ceiling (64 MiB) under `low_reserve` (before `trim_pressure`
/// drops it to `0`), preserving the most recently released textures against
/// camera-pan re-upload hitches while headroom still exists.
const WATERMARK_LOW_FLOOR_BYTES: u64 = 64 << 20;

/// Pure decision helper updating `Store::watermark_limit` for one frame given
/// the lock-free `trim_pressure` and `low_reserve` watermarks:
/// - `trim_pressure == true`: returns `Some(0)` (shed kept cache down to 0 at
///   the bounded per-frame eviction cap).
/// - `low_reserve == true`: steps the kept-cache limit down by 16 MiB/frame
///   from `kept_bytes.min(base_limit)` down to `64 MiB`.
/// - Neither active: resets state to `None` and returns `None` (exact old cap).
fn step_watermark_kept_limit(
    state: &mut Option<u64>,
    kept_bytes: u64,
    base_limit: u64,
    trim_pressure: bool,
    low_reserve: bool,
) -> Option<u64> {
    if trim_pressure {
        *state = Some(0);
        return Some(0);
    }
    if low_reserve {
        let floor = WATERMARK_LOW_FLOOR_BYTES.min(base_limit);
        let cur = state.unwrap_or_else(|| kept_bytes.min(base_limit));
        let next = cur.saturating_sub(WATERMARK_LOW_STEP_BYTES).max(floor).min(base_limit);
        *state = Some(next);
        return Some(next);
    }
    *state = None;
    None
}
/// Headroom below the hard budget within which `Store::trim` raises
/// [`MAX_TRIM_EVICTIONS`] to the bounded emergency cap to prevent
/// out-of-budget paging/removal without causing an eviction storm.
const CRITICAL_BUDGET_HEADROOM: u64 = 64 << 20;

/// Total host physical RAM in bytes (queried once via `GlobalMemoryStatusEx`).
fn total_physical_ram() -> u64 {
    static TOTAL: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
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

/// Physical-RAM-scaled ceiling on `Store::kept_bytes` so streamed-out mips
/// never hoard multi-gigabyte heaps: 512 MiB on `< 20 GiB` RAM, 1024 MiB on
/// `20-48 GiB` RAM, and 2048 MiB on `>= 48 GiB` RAM.
fn kept_bytes_cap_for(total_phys: u64) -> u64 {
    const GIB: u64 = 1 << 30;
    if total_phys == 0 {
        return 1024 << 20;
    }
    if total_phys < 20 * GIB {
        512 << 20
    } else if total_phys < 48 * GIB {
        1024 << 20
    } else {
        2048 << 20
    }
}

/// Resolves the effective kept-texture cache cap in bytes from an optional
/// `XIAOHU_KEPT_CAP_MB` / `VICTORY_KEPT_CAP_MB` override and total physical
/// RAM: `0` disables the RAM-scaled cap (`u64::MAX`, card DXGI budget trims
/// only); positive `n` sets `n MiB`; unset/invalid falls back to
/// [`kept_bytes_cap_for`]. Returns `(bytes, override_active)`.
fn resolve_kept_bytes_cap(env_val: Option<&str>, total_phys: u64) -> (u64, bool) {
    if let Some(raw) = env_val.map(str::trim).filter(|s| !s.is_empty())
        && let Ok(mb) = raw.parse::<u64>()
    {
        return if mb == 0 {
            (u64::MAX, true)
        } else {
            (mb.saturating_mul(1 << 20), true)
        };
    }
    (kept_bytes_cap_for(total_phys), false)
}

/// Treats a DXGI sample reporting a zero budget as missing, matching
/// `cardmem::pressure_floor` and `cardmem::target_for`.
#[inline]
fn usable_card_figures(figures: Option<crate::cardmem::Figures>) -> Option<crate::cardmem::Figures> {
    figures.filter(|f| f.budget > 0)
}

/// Resolves the kept-texture limit for [`Store::trim`] given whether the host
/// reported a card memory budget. When no budget is reported, nothing is kept
/// unless the user set an explicit finite `XIAOHU_KEPT_CAP_MB` /
/// `VICTORY_KEPT_CAP_MB` limit (preserving the RAM-scaled cap whenever a budget
/// is available).
fn kept_limit_for_budget(has_budget: bool, cap: u64, override_env: bool) -> u64 {
    if has_budget {
        cap
    } else if override_env && cap != u64::MAX {
        cap
    } else {
        0
    }
}

/// Tighter default kept-mip ceiling for cards whose memory target is under
/// `6 GiB` (`XIAOHU_SMALL_CARD_STREAM_GUARD=1`), unless an explicit
/// `XIAOHU_KEPT_CAP_MB` override is active.
fn small_target_kept_cap(target: u64, override_env: bool, guard_on: bool) -> Option<u64> {
    if !guard_on || override_env || target >= (6 << 30) {
        return None;
    }
    Some((target / 48).clamp(64 << 20, 128 << 20))
}

/// Kept-texture cache cap under the 12 GB Series X profile: `256 MiB` of
/// already-streamed-out mips (live streamed textures remain untouched).
const CARD12_KEPT_CAP: u64 = 256 << 20;

fn resolve_kept_bytes_cap_for_profile(env_val: Option<&str>, total_phys: u64, card12: bool) -> (u64, bool) {
    let (base, override_env) = resolve_kept_bytes_cap(env_val, total_phys);
    if !override_env && card12 {
        (base.min(CARD12_KEPT_CAP), false)
    } else {
        (base, override_env)
    }
}

/// Effective kept-texture cache cap in bytes and whether an explicit env
/// override is active, logged once at `INFO`.
fn effective_kept_bytes_cap_info() -> (u64, bool) {
    static CAP: std::sync::OnceLock<(u64, bool)> = std::sync::OnceLock::new();
    *CAP.get_or_init(|| {
        let raw = std::env::var("XIAOHU_KEPT_CAP_MB")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                std::env::var("VICTORY_KEPT_CAP_MB")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            });
        let total_phys = total_physical_ram();
        let card12 = crate::cardmem::card12_profile();
        let (cap, override_env) = resolve_kept_bytes_cap_for_profile(raw.as_deref(), total_phys, card12);
        let unlimited = cap == u64::MAX;
        // `XIAOHU_BUS_BESIDE`'s buffer on the card comes out of it.
        let bus = if unlimited || override_env { 0 } else { crate::host::bus_beside::card_at_start() };
        let cap = cap.saturating_sub(bus);
        tracing::info!(
            cap_mb = if unlimited { 0 } else { cap >> 20 },
            unlimited,
            ram_mb = total_phys >> 20,
            card12,
            override_env,
            "mips: kept texture cache cap configured (XIAOHU_KEPT_CAP_MB / VICTORY_KEPT_CAP_MB)"
        );
        (cap, override_env)
    })
}

/// Bounded emergency eviction cap per frame when VRAM usage is critically
/// close to or over the hard budget (`96` on `<= 10 GiB` VRAM, `128` above).
fn emergency_trim_cap_for(vram_budget: u64) -> usize {
    const LOW_VRAM_BUDGET: u64 = 10 << 30;
    const EMERGENCY_LOW_VRAM: usize = 96;
    const EMERGENCY_DEFAULT: usize = 128;
    if vram_budget <= LOW_VRAM_BUDGET {
        EMERGENCY_LOW_VRAM
    } else {
        EMERGENCY_DEFAULT
    }
}

fn trim_deficit(f: crate::cardmem::Figures) -> u64 {
    f.used.saturating_add(f.reserve()).saturating_sub(f.target())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MemoryHeadroom {
    available_ram_bytes: u64,
    commit_headroom_bytes: u64,
}

const HIGH_TIER_MIN_RAM: u64 = 30 << 30;
const HIGH_TIER_CAP: u64 = 2048 << 20;
const HIGH_TIER_RAM_ENTER: u64 = 8 << 30;
const HIGH_TIER_RAM_EXIT: u64 = 6 << 30;
const HIGH_TIER_COMMIT_ENTER: u64 = 512 << 20;
const HIGH_TIER_COMMIT_EXIT: u64 = 256 << 20;
const HEADROOM_SAMPLE_MS: u64 = 250;

fn allows_high_tier(sample: Option<MemoryHeadroom>, active: bool) -> bool {
    let Some(h) = sample else { return false };
    let (ram_floor, commit_floor) = if active {
        (HIGH_TIER_RAM_EXIT, HIGH_TIER_COMMIT_EXIT)
    } else {
        (HIGH_TIER_RAM_ENTER, HIGH_TIER_COMMIT_ENTER)
    };
    h.available_ram_bytes >= ram_floor && h.commit_headroom_bytes >= commit_floor
}

/// Scales the kept-mip ceiling UP (never below `base_limit`) to 10% of VRAM
/// target (capped at 2048 MiB) on hosts with >= 30 GiB RAM when host RAM and
/// commit headroom hysteresis hold. Explicit overrides and the 12 GB profile
/// keep `base_limit` untouched.
fn scaled_kept_limit(
    base_limit: u64,
    target: Option<u64>,
    headroom: Option<MemoryHeadroom>,
    high_tier: bool,
    locked: bool,
) -> (u64, bool) {
    if locked || base_limit == u64::MAX {
        return (base_limit, false);
    }
    let Some(target) = target else {
        return (base_limit, false);
    };
    if allows_high_tier(headroom, high_tier) {
        let high = (target / 10).min(HIGH_TIER_CAP);
        (base_limit.max(high), true)
    } else {
        (base_limit, false)
    }
}

fn claim_headroom_sample(next_ms: &AtomicU64, now_ms: u64) -> bool {
    let cur = next_ms.load(Relaxed);
    if now_ms < cur {
        return false;
    }
    next_ms
        .compare_exchange(cur, now_ms.saturating_add(HEADROOM_SAMPLE_MS), Relaxed, Relaxed)
        .is_ok()
}

/// Samples host RAM and commit headroom at most once every 250 ms outside `MIPS`.
/// Returns `None` if throttled or ineligible (`< 30 GiB` total RAM or explicit cap),
/// or `Some(sample)` when a fresh reading was taken.
fn sample_headroom() -> Option<Option<MemoryHeadroom>> {
    use std::sync::atomic::AtomicBool;
    static BELOW_MIN_RAM: AtomicBool = AtomicBool::new(false);
    static EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    static NEXT_SAMPLE_MS: AtomicU64 = AtomicU64::new(0);

    let (_, override_env) = effective_kept_bytes_cap_info();
    if override_env || crate::cardmem::card12_profile() || BELOW_MIN_RAM.load(Relaxed) {
        return None;
    }
    if total_physical_ram() < HIGH_TIER_MIN_RAM {
        BELOW_MIN_RAM.store(true, Relaxed);
        return None;
    }
    let now_ms = EPOCH.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64;
    if !claim_headroom_sample(&NEXT_SAMPLE_MS, now_ms) {
        return None;
    }
    let avail_ram = {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        // SAFETY: plain data filled by Win32 call.
        let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        if unsafe { GlobalMemoryStatusEx(&mut m) } != 0 {
            Some(m.ullAvailPhys)
        } else {
            None
        }
    };
    let commit_headroom = xiaohu_core::commit::system_commit()
        .map(|c| c.limit.saturating_sub(c.used));
    Some(match (avail_ram, commit_headroom) {
        (Some(available_ram_bytes), Some(commit_headroom_bytes)) => Some(MemoryHeadroom {
            available_ram_bytes,
            commit_headroom_bytes,
        }),
        _ => None,
    })
}

/// The kept-side ceiling `limit` at the system's commit `pressure`
/// (`crate::commit_pressure`): unchanged when normal, halved when tight,
/// zero when critical.
fn kept_limit_under(limit: u64, pressure: crate::commit_pressure::CommitPressure) -> u64 {
    use crate::commit_pressure::CommitPressure;
    match pressure {
        CommitPressure::Normal => limit,
        CommitPressure::Tight => limit / 2,
        CommitPressure::Critical => 0,
    }
}

/// Holds kept mip textures to their ceiling at the system's commit `pressure`
/// immediately when commit pressure rises (called from `commit_pressure::note`
/// on the progress thread with no lock held). Evicted [`Hosted`] handles are
/// dropped outside `MIPS`.
pub(crate) fn trim_kept(pressure: crate::commit_pressure::CommitPressure) {
    trim_kept_in(&MIPS, pressure, crate::frame::current());
}

fn trim_kept_in(
    mips: &Mutex<Option<Mips>>,
    pressure: crate::commit_pressure::CommitPressure,
    frame: u64,
) {
    let mut guard = TextureLock::new(mips.lock().unwrap_or_else(|e| e.into_inner()));
    let deferred = if let Some(m) = guard.as_mut() {
        let _zone = xiaohu_tracy::zone!("mips: trim kept textures for commit pressure");
        m.store.trim_for_commit_pressure(pressure, frame);
        std::mem::take(&mut m.store.deferred)
    } else {
        Vec::new()
    };
    drop(guard);
    drop(deferred);
}

#[cfg(test)]
pub(crate) fn test_seed_kept(ceiling: u64, textures: Vec<(u32, Arc<Hosted>, u64)>) {
    let mut store: Store = Store {
        limit: ceiling,
        ceiling,
        looked: Some((crate::frame::current(), crate::cardmem::room().0)),
        ..Store::default()
    };
    for (id, hosted, bytes) in textures {
        store.tick += 1;
        let name = Name { path: id, index: id, first: 0 };
        store.insert_entry(
            name,
            Stored { hosted, key: [0; 14], users: 0, since: store.tick, bytes, hashes: None },
        );
        store.kept.insert(store.tick, name.into());
        store.kept_bytes += bytes;
    }
    let mut mips = MIPS.lock().unwrap_or_else(|e| e.into_inner());
    *mips = Some(Mips { store, ..Mips::default() });
}

#[cfg(test)]
pub(crate) fn test_kept_resources() -> Vec<windows::Win32::Graphics::Direct3D12::ID3D12Resource> {
    let mips = MIPS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(m) = mips.as_ref() else { return Vec::new() };
    m.store.kept.values().filter_map(|kept| m.store.by_name.get(&kept.name)?.hosted.test_resource()).collect()
}

/// Runs `f` while this thread holds the handles' lock, for callers that must
/// not wait for it.
#[cfg(test)]
pub(crate) fn test_with_lock_held(f: impl FnOnce()) {
    let _held = MIPS.lock().unwrap_or_else(|e| e.into_inner());
    f();
}

#[cfg(test)]
pub(crate) fn test_clear_kept() {
    let mut mips = MIPS.lock().unwrap_or_else(|e| e.into_inner());
    *mips = None;
}

/// Runs [`Store::trim`] with DXGI memory queries (`crate::cardmem::figures_with_room_look`),
/// heap queries (`crate::texheap::bytes`), and evicted [`Hosted`] drops all
/// performed OUTSIDE the `MIPS` mutex.
fn trim_store() {
    trim_store_inner(None);
}

fn trim_store_inner(submission: Option<&AtomicU64>) {
    let current_room_look = crate::cardmem::room().0;
    let (frame, need_query) = with_mips(|m| {
        let frame = crate::frame::current();
        if submission.is_some_and(|trimmed| !claim_trim_frame(trimmed, frame)) {
            return (frame, false);
        }
        if m.store.kept.is_empty() {
            return (frame, false);
        }
        if m.store.looked == Some((frame, current_room_look)) {
            m.store.trim_to_limit(frame, MAX_TRIM_EVICTIONS);
            return (frame, false);
        }
        (frame, true)
    });
    if !need_query {
        return;
    }
    let _zone = xiaohu_tracy::zone!("mips: Store::trim");
    let (figures, room_look) = crate::cardmem::figures_with_room_look();
    let figures = usable_card_figures(figures);
    // D3D12MA GetBudget may refresh DXGI under allocation churn. The
    // allocator's free bytes only affect evictions when a deficit exists.
    let sampled_deficit = figures.filter(|_| crate::perf_flags::trim_budget_on_demand()).map(trim_deficit);
    let texheap = if figures.is_some() && sampled_deficit != Some(0) {
        crate::texheap::sweep_bytes()
    } else {
        None
    };
    let finished = crate::host::finished();
    with_mips(|m| m.store.trim(frame, room_look, figures, texheap, sampled_deficit, finished));
}
#[cfg(test)]
mod kept_drop_tests {
    use super::{Arc, Hosted, Mips, Mutex, Name, Room, Stored, drop_reason};
    use crate::cardmem::KeptDrop;

    const MB: u64 = 1 << 20;

    #[test]
    fn placement_survives_registry_release_under_mips() {
        let _state = crate::host::test_retirement_state(0, 0);
        let handle = super::HANDLE | 0xfff2 << 24 | 1;
        let key = [3, 0, 0, 0, 256, 0, 256, 0x1_0001, 28, 1, 0, 0, 0, 0];
        let shape = crate::texevents::handle_shape(&key, 0).expect("a plain texture has a layout");
        let (hosted, refs) = Hosted::counted_mip();
        crate::texevents::handle_shows(handle, key, 0, shape, hosted, None);
        let mips = Mutex::new(None);
        let locked = super::with_locked_mips(mips.lock().unwrap(), |_| {
            crate::texevents::handle_released(handle);
            refs()
        });
        assert_eq!(locked, [2, 1], "releasing REGISTRY must not release the owners under MIPS");
        assert_eq!(refs(), [0, 0]);
    }

    #[test]
    fn eviction_releases_the_last_hosted_reference_after_unlocking_mips() {
        let mips = Arc::new(Mutex::new(None));
        let lock = Arc::downgrade(&mips);
        let (send, dropped) = std::sync::mpsc::channel();
        let hosted = Hosted::with_drop_probe(move || {
            let unlocked = lock.upgrade().is_some_and(|mips| mips.try_lock().is_ok());
            let _ = send.send(unlocked);
        });
        super::with_locked_mips(mips.lock().unwrap(), |m| {
            let store = &mut m.store;
            let name = Name { path: 0, index: 1, first: 0 };
            store.kept.insert(1, name.into());
            store.kept_bytes = MB;
            let entry = Stored { hosted, key: [0; 14], users: 0, since: 1, bytes: MB, hashes: None };
            store.insert_entry(name, entry);
            assert_eq!(store.drop_oldest(0, KeptDrop::Target), Some(MB));
        });
        assert_eq!(dropped.try_recv(), Ok(true), "Hosted must drop after unlocking and before returning");
    }

    #[test]
    fn commit_pressure_trim_releases_evicted_hosted_references_after_unlocking_mips() {
        let mips = Arc::new(Mutex::new(Some(Mips::default())));
        let lock = Arc::downgrade(&mips);
        let (send, dropped) = std::sync::mpsc::channel();
        let hosted = Hosted::with_drop_probe(move || {
            let unlocked = lock.upgrade().is_some_and(|mips| mips.try_lock().is_ok());
            let _ = send.send(unlocked);
        });
        {
            let mut guard = mips.lock().unwrap();
            let store = &mut guard.as_mut().unwrap().store;
            store.limit = 16 * MB;
            store.ceiling = 16 * MB;
            let name = Name { path: 0, index: 2, first: 0 };
            store.kept.insert(1, name.into());
            store.kept_bytes = MB;
            let entry = Stored { hosted, key: [0; 14], users: 0, since: 1, bytes: MB, hashes: None };
            store.insert_entry(name, entry);
        }
        super::trim_kept_in(&mips, crate::commit_pressure::CommitPressure::Critical, 1);
        assert_eq!(
            dropped.try_recv(),
            Ok(true),
            "trim_kept_in must drop evicted Hosted references after unlocking MIPS"
        );
    }

    /// A drop over the kept side's own ceiling is the ceiling's, also at a
    /// look at the card where the heaps are short (the ceiling goes first):
    /// only a kept side under its ceiling drops for the card's target.
    #[test]
    fn a_drop_is_the_ceilings_when_over_it_and_the_targets_only_under_it() {
        let short = Some(Room { free: 10 * MB, asked: 50 * MB });
        assert_eq!(drop_reason(320 * MB, 400 * MB, None), Some(KeptDrop::Ceiling));
        assert_eq!(drop_reason(320 * MB, 400 * MB, short), Some(KeptDrop::Ceiling));
        assert_eq!(drop_reason(320 * MB, 200 * MB, short), Some(KeptDrop::Target));
        // No budget: the ceiling is zero and nothing is kept, whatever the
        // heaps' room.
        let roomy = Some(Room { free: 100 * MB, asked: 0 });
        assert_eq!(drop_reason(0, 0, roomy), Some(KeptDrop::Ceiling));
    }

    /// Under the ceiling, with no look or with the room the target asks
    /// for, nothing is dropped; at the ceiling is not over it.
    #[test]
    fn a_kept_side_under_its_ceiling_with_room_stays() {
        assert_eq!(drop_reason(320 * MB, 200 * MB, None), None);
        assert_eq!(drop_reason(320 * MB, 320 * MB, None), None);
        assert_eq!(drop_reason(320 * MB, 200 * MB, Some(Room { free: 50 * MB, asked: 50 * MB })), None);
    }
}

/// Lock-free mirror of `Store::kept_bytes` for `vram_stock` headroom
/// accounting without taking `MIPS`.
static KEPT_BYTES_ATOMIC: AtomicU64 = AtomicU64::new(0);

/// Lock-free latest `Store::kept_bytes` reading.
#[inline]
pub(crate) fn kept_bytes_atomic() -> u64 {
    KEPT_BYTES_ATOMIC.load(Relaxed)
}

/// The bytes of the kept textures (`crate::hostmem`'s line), under the
/// handles' lock.
pub(crate) fn kept_bytes() -> u64 {
    with_mips(|m| m.store.kept_bytes)
}

/// How many kept textures (shown by no handle, taken by no open change) lie
/// in each heap of streamed textures, by the heap's name: for
/// `crate::texheap::review_cold_heaps`. Under the handles' lock the heaps are
/// only written down; they are counted after it, as the title's threads that
/// want a texture wait for it.
pub(crate) fn kept_by_heap() -> HashMap<u64, u64> {
    let places: Vec<u64> = with_mips(|m| m.store.places().map(|place| place.heap).collect());
    let mut heaps: HashMap<u64, u64> = HashMap::new();
    for heap in places {
        *heaps.entry(heap).or_insert(0) += 1;
    }
    heaps
}

/// Proactively evicts cold kept textures (oldest first) until `kept_bytes <= target_bytes`
/// or `max_evict` textures have been evicted (called by `vram_governor` under
/// memory pressure). Drops the evicted [`Hosted`] textures OUTSIDE `MIPS`.
pub(crate) fn evict_cold_kept(target_bytes: u64, max_evict: usize) -> (usize, u64) {
    if max_evict == 0 {
        return (0, 0);
    }
    let frame = crate::frame::current();
    with_mips(|m| {
        let mut count = 0usize;
        let mut bytes = 0u64;
        while m.store.kept_bytes > target_bytes && count < max_evict {
            let Some(b) = m.store.drop_oldest(frame, crate::cardmem::KeptDrop::Target) else { break };
            bytes = bytes.saturating_add(b);
            count += 1;
        }
        (count, bytes)
    })
}

/// The latest title frame checked by a submission, plus one. Zero means
/// no submission has checked the store yet.
static SUBMISSION_TRIMMED: AtomicU64 = AtomicU64::new(0);

/// Check the store at the first submission of each title frame. New kept
/// textures enforce the same limit in `Store::release`. The caller holds
/// the host submission lock, so repeated submissions take the fast path.
pub(crate) fn submission() {
    given_back::submission();
    if let Some(sample) = sample_headroom() {
        with_mips(|m| m.store.update_headroom(sample));
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| {
        let name = if std::env::var_os("XIAOHU_MIP_TRIM_ONCE_PER_FRAME").is_some() {
            "XIAOHU_MIP_TRIM_ONCE_PER_FRAME"
        } else {
            "VICTORY_MIP_TRIM_ONCE_PER_FRAME"
        };
        xiaohu_core::switch::on(name)
    }) {
        trim_store();
        return;
    }
    if SUBMISSION_TRIMMED.load(Relaxed) <= crate::frame::current() {
        trim_store_inner(Some(&SUBMISSION_TRIMMED));
    }
}

// Called with the store locked. A second submit can miss the outer fast path.
fn claim_trim_frame(trimmed: &AtomicU64, frame: u64) -> bool {
    trimmed.fetch_max(frame.saturating_add(1), Relaxed) <= frame
}

#[test]
fn mip_submissions_in_the_same_title_frame_skip_rechecking_the_store() {
    let mips = Mutex::new(());
    let trimmed = AtomicU64::new(0);
    let mut checks = 0;
    for frame in [0, 0, 0, 1, 1, 3, 2, 3] {
        let _guard = mips.lock().unwrap();
        if claim_trim_frame(&trimmed, frame) { checks += 1; }
    }
    assert_eq!(checks, 3);
}

#[test]
fn concurrent_mip_submissions_recheck_under_the_store_lock() {
    let mips = Mutex::new(());
    let trimmed = AtomicU64::new(0);
    let frame = AtomicU64::new(0);
    let checks = AtomicU64::new(0);
    let ready = std::sync::Barrier::new(3);
    let wait = std::sync::Barrier::new(3);

    std::thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                // Both callers miss the fast path in frame zero.
                assert!(trimmed.load(Relaxed) <= frame.load(Relaxed));
                ready.wait();
                wait.wait();
                let _guard = mips.lock().unwrap();
                if claim_trim_frame(&trimmed, frame.load(Relaxed)) {
                    checks.fetch_add(1, Relaxed);
                }
            });
        }
        ready.wait();
        frame.store(1, Relaxed);
        wait.wait();
    });

    assert_eq!(checks.load(Relaxed), 1);
    assert_eq!(trimmed.load(Relaxed), 2);
}

/// Diagnostics builds with `XIAOHU_KEPT_CHECK=1` (read once): a change
/// answered from the store is still read and detiled as before, and the
/// hash of each piece it detiles is compared with the hash of what filled
/// the found texture there ([`Stored::hashes`], made at its fill and
/// carried through the card copies of the levels a change keeps). The
/// found texture is the one shown all the same.
fn kept_check() -> bool {
    #[cfg(feature = "diagnostics")]
    {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("XIAOHU_KEPT_CHECK").is_some_and(|v| v == "1"))
    }
    #[cfg(not(feature = "diagnostics"))]
    false
}

/// How many differences [`compare`] says, each with its piece.
const DIFFERENCES_SAID: u64 = 8;
static DIFFERENCES: AtomicU64 = AtomicU64::new(0);

/// The pieces a read for the check detiled (`hashes`) against what filled
/// the found texture: counted compared and different, the first few said.
fn compare(check: &Check, handle: u64, hashes: &[((u32, u32), u64)]) {
    for &((level, slice), hash) in hashes {
        let Some(&(expected, kind, shifted)) = check.expected.as_ref().and_then(|e| e.get(&(level, slice))) else {
            add(CHECK_UNCOMPARED, 1);
            continue;
        };
        add(CHECK_COMPARED, 1);
        if expected == hash {
            continue;
        }
        add(CHECK_DIFFERENT, 1);
        let what = || {
            format!(
                "{:?}: level {level} slice {slice} read by handle {handle:#x} ({:?}, shifted {}) differs from what filled \
                 the found texture there (read by a handle {kind:?}, shifted {shifted})",
                check.name, check.kind, check.shifted
            )
        };
        if DIFFERENCES.fetch_add(1, Relaxed) < DIFFERENCES_SAID {
            tracing::debug!("kept mip textures: the check: {}", what());
        }
        premise(KEPT_DIFFERENT, what);
    }
}

// ---------------------------------------------------------------------------
// Loaded handles.

/// A loaded texture at its place (`tex_init_loaded_q`, replaced whole in
/// the front end): what [`hand_out_loaded`] takes.
#[derive(Clone, Copy, Debug)]
pub struct Loaded {
    /// The title's texture object (its address: a name for the
    /// diagnostics).
    pub texture: usize,
    /// The console description as it stands when the title creates the
    /// texture's resource (the level count cut to what its bytes hold).
    pub desc: [u32; 14],
    /// The texture's bytes in title memory, whole there (a resource's
    /// chunks are read before its place), and their size.
    pub memory: usize,
    pub size: u64,
    /// Maximum prefix the title's CPU row reader can address for this width.
    pub row_prefix_len: usize,
}

// Keep the last image across promotions: level_image cannot read the
// texture while an object owns it. Rebuild each image independently when idle.
struct Snapshot {
    bytes: Arc<[u8]>,
    stale: bool,
}

/// A loaded handle's own part of its record.
struct Loading {
    /// The texture's memory field names the handle ([`field_names`]), and
    /// whether the front end has said so once (before that the handle lives
    /// whatever names it: the title is creating its resource).
    field: bool,
    told: bool,
    /// The layer's resource objects at the handle that live
    /// (`crate::resource` `at_handle`).
    objects: u32,
    /// Original bytes, including tile padding that no GPU readback can supply.
    /// Eligible only as a stale fallback once an object can change the texture.
    row_prefix: Option<Arc<[u8]>>,
    ramp: Option<Snapshot>,
    rebuilt_rows: Option<Snapshot>,
    /// Detect a promotion and release during an unlocked readback.
    object_epoch: u64,
    /// Its upload while the drain has not sent it ([`sent`]): where
    /// [`level_image`] reads its levels; and whether the drain has sent its
    /// upload and exchange (its texture is in its resting state from then).
    unsent: Option<Unsent>,
    sent: bool,
}

impl Loading {
    fn promoted(&mut self) {
        // Even a read-only initial layout can transition to a write.
        if let Some(prefix) = self.row_prefix.take()
            && self.rebuilt_rows.as_ref().is_none_or(|old| old.bytes.len() < prefix.len())
        {
            self.rebuilt_rows = Some(Snapshot { bytes: prefix, stale: true });
        } else if let Some(s) = &mut self.rebuilt_rows {
            s.stale = true;
        }
        if let Some(s) = &mut self.ramp {
            s.stale = true;
        }
        self.object_epoch = self.object_epoch.wrapping_add(1);
    }

    fn can_cache(&self, epoch: u64) -> bool {
        self.objects == 0 && self.object_epoch == epoch
    }
}

/// A loaded handle's upload memory, kept until its upload is on the queue.
struct Unsent {
    /// Keeps the memory mapped.
    buffer: ID3D12Resource,
    /// The mapping's start: the footprints' offsets are from there.
    base: *const u8,
    copies: Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>,
}
// SAFETY: detiling finishes before publication. The upload allocation is
// dedicated or cut from an append-only arena, and the card only reads it.
unsafe impl Send for Unsent {}

thread_local! {
    /// The loaded textures handed out on this thread since its last place
    /// ended ([`placed_pages`]): handle, memory, bytes.
    static NOTES: std::cell::RefCell<Vec<(u64, usize, usize)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// A handle for loaded texture `l`, its texture complete at once: the bytes
/// at `l.memory` are detiled here, on the calling thread, into upload
/// memory by the full layout of `l.desc` (the levels and places the texture
/// events take for the description, `crate::texevents::handle_shape`), and
/// their upload is queued for the next submission's drain; the handle shows
/// that texture from now on, and its level set never changes. The texture
/// rests in the shader-read and copy-source states
/// (`crate::texevents::Hosted::for_loaded`). Its range is noted for this
/// thread's place ([`placed_pages`]). Never 0.
pub fn hand_out_loaded(l: &Loaded) -> u64 {
    let _zone = xiaohu_tracy::zone!("mips: a loaded texture handed out");
    add(LOADED_HANDED, 1);
    let key = crate::resource::placed_desc_key(&l.desc);
    let shape = crate::texevents::handle_shape(&key, 0);
    let hosted = shape.as_deref().and_then(Hosted::for_loaded);
    let texture = l.texture;
    let bytes: &[u8] = if l.memory == 0 || l.size == 0 {
        &[]
    } else {
        // SAFETY: the title's storage read filled this range before placement.
        unsafe { std::slice::from_raw_parts(l.memory as *const u8, l.size as usize) }
    };
    let prefix_len = l.row_prefix_len.min(bytes.len());
    let row_prefix = (prefix_len != 0).then(|| Arc::from(&bytes[..prefix_len]));
    let range = Range {
        kind: Kind::Whole,
        texinfo: l.texture,
        class: 0,
        desc: l.desc,
        first: 0,
        size: l.size,
        cpu_read: false,
        shifted: false,
        content: None,
    };
    let mut record = Record {
        range,
        key,
        shown: None,
        shown_name: None,
        shown_hashes: None,
        changes: VecDeque::new(),
        next_change: 0,
        cpu_image: None,
        loaded: Some(Box::new(Loading {
            field: false,
            told: false,
            objects: 0,
            row_prefix,
            ramp: None,
            rebuilt_rows: None,
            object_epoch: 0,
            unsent: None,
            sent: false,
        })),
    };
    let mut ops = Vec::new();
    let mut has_upload = false;
    match (&shape, &hosted) {
        (Some(shape), Some(hosted)) if !bytes.is_empty() => {
            let mips = shape.layout().desc.mips;
            let d = detile(shape, hosted, (0, mips), 0, bytes, false, None, LOADED_BYTES, false);
            let layout = shape.layout();
            let slices = if layout.desc.dimension == xiaohu_formats::texture::Dimension::Tex3d { 1 } else { layout.slices };
            let missing = (mips * slices) as usize - d.done.len().min((mips * slices) as usize);
            if d.misplaced || missing > 0 || d.upload.is_none() {
                premise(PLACE, || {
                    format!(
                        "loaded texture {texture:#x}: incomplete upload ({missing} missing pieces, {:#x} bytes, \
                         layout size {:#x}): not shown",
                        l.size, layout.size
                    )
                });
            } else if let Some(Op::Upload { buffer, copies, .. }) = &d.upload
                && let Some(loading) = record.loaded.as_mut()
            {
                has_upload = true;
                loading.unsent = Some(Unsent { buffer: buffer.clone(), base: d.base, copies: copies.clone() });
                // First use can be a descriptor write or a submission drain. Finish
                // creation before either can see this handle, outside both locks.
                if crate::perf_flags::loaded_tex_ahead() {
                    let start = std::time::Instant::now();
                    let (_, created) = hosted.texture_making(Maker::Thread);
                    if created {
                        LOADED_PLACEMENT_STATS.record_ns(start.elapsed().as_nanos() as u64);
                    }
                }
                ops.extend(d.upload);
                ops.push(Op::Shows { handle: 0, hosted: hosted.clone() });
                record.shown = Some((0, shape.clone(), hosted.clone()));
            }
        }
        _ => premise(PLACE, || {
            format!(
                "the layout library knows no console layout of loaded texture {texture:#x}'s description, or it has \
                 no bytes: it is not uploaded"
            )
        }),
    }
    let handle = with_mips(|m| {
        let handle = insert(m, record);
        if handle == HANDLE {
            return handle;
        }
        // The entry and the ops under the queue's lock, as at a change's
        // completion: a drain takes both or neither.
        if let (Some(shape), Some(hosted)) = (&shape, &hosted)
            && let Some(Op::Shows { handle: h, .. }) = ops.last_mut()
        {
            *h = handle;
            let mut queued = OPS.lock().unwrap_or_else(|e| e.into_inner());
            crate::texevents::handle_shows(handle, key, 0, shape.clone(), hosted.clone(), None);
            put(&mut queued, ops);
        }
        handle
    });
    if handle != HANDLE {
        if has_upload
            && !crate::perf_flags::loaded_tex_ahead()
            && !crate::perf_flags::mip_handles_ahead()
            && crate::perf_flags::loaded_tex_bg()
            && let Some(hosted) = &hosted
        {
            crate::alloc_bg::enqueue_texture(Arc::downgrade(hosted));
        }
        NOTES.with(|n| n.borrow_mut().push((handle, l.memory, l.size as usize)));
    }
    handle
}

/// Whether `handle` is a loaded handle that lives.
pub fn is_loaded(handle: u64) -> bool {
    with_mips(|m| record(m, handle).is_ok_and(|r| r.loaded.is_some()))
}

/// Share a loaded texture's plain colour ramp. Build it outside the lock,
/// caching only if no resource object intervened.
pub fn ramp_image(handle: u64, build: impl FnOnce() -> Option<Arc<[u8]>>) -> Option<Arc<[u8]>> {
    let (cached, epoch) = with_mips(|m| {
        let l = record(m, handle).ok()?.loaded.as_ref()?;
        let cached = l.ramp.as_ref().filter(|s| !s.stale || l.objects > 0).map(|s| s.bytes.clone());
        Some((cached, l.object_epoch))
    })?;
    if cached.is_some() {
        return cached;
    }
    let Some(image) = build() else {
        let fallback = with_mips(|m| {
            let l = record(m, handle).ok()?.loaded.as_ref()?;
            l.ramp.as_ref().map(|s| s.bytes.clone())
        })?;
        premise(NOT_READ, || format!("using retained colour ramp for loaded handle {handle:#x} after readback failed"));
        return Some(fallback);
    };
    with_mips(|m| {
        let l = record(m, handle).ok()?.loaded.as_mut()?;
        if !l.can_cache(epoch) {
            return Some(image);
        }
        if let Some(old) = l.ramp.as_ref().filter(|s| !s.stale) {
            return Some(old.bytes.clone());
        }
        l.ramp = Some(Snapshot { bytes: image.clone(), stale: false });
        Some(image)
    })
}

/// Whether the texture's memory field names loaded handle `handle`: true
/// when `tex_create_d3d_resource` has returned and kept it there, false
/// when it has not (it kept 0, or took a committed way) and from the
/// replaced `tex_release`. The handle is released when neither the field
/// nor an object of the layer's names it any more; one that nothing names
/// when the front end first says is counted. Idempotent; a handle of the
/// other kind, or one not known, is left alone.
pub fn field_names(handle: u64, names: bool) {
    set_field(handle, names, None);
}

/// Clear a field lost during promotion only for its original texture.
/// A different texture can refer to the same resource object.
pub fn promoted_released(handle: u64, texture: usize) {
    set_field(handle, false, Some(texture));
}

fn set_field(handle: u64, names: bool, owner: Option<usize>) {
    with_mips(|m| {
        let Ok(r) = record(m, handle) else { return };
        if owner.is_some_and(|texture| texture != r.range.texinfo) {
            return;
        }
        let Some(l) = r.loaded.as_mut() else { return };
        let first = !l.told;
        l.told = true;
        l.field = names;
        if l.field || l.objects > 0 {
            return;
        }
        if first {
            add(UNNAMED, 1);
        }
        add(LOADED_RELEASED, 1);
        free(m, handle);
    });
}

/// The answer to an object asked for at a handle (`crate::resource`
/// `create_at_address`, device method 0x428).
pub(crate) enum AtHandle {
    /// A mip handle, or one not known: success with no object, as before.
    Mip,
    /// A loaded handle: an object whose texture is this one, in this
    /// resting state (a host resource state).
    Loaded(ID3D12Resource, u32),
    /// A loaded handle with no texture to show (said): an object with no host
    /// copy, as any other texture object whose texture the host refuses.
    Bare,
}

/// An object of description `words` in initial layout `layout` (the title's
/// barrier layout) asked for at `handle`. At a loaded handle the object
/// names the handle from here until [`object_gone`], with a texture or
/// without ([`AtHandle::Bare`]).
pub(crate) fn object_asked(handle: u64, words: &[u32; 14], layout: u32) -> AtHandle {
    let named = |r: &mut Record| {
        if let Some(l) = r.loaded.as_mut() {
            l.objects += 1;
            l.object_epoch = l.object_epoch.wrapping_add(1);
        }
    };
    let hosted = with_mips(|m| {
        let r = match record(m, handle) {
            Ok(r) => r,
            Err(kind) => {
                add(OBJECTS_ASKED, 1);
                premise(kind, || format!("a resource object asked for at {handle:#x}"));
                return Err(AtHandle::Mip);
            }
        };
        if r.loaded.is_none() {
            add(OBJECTS_ASKED, 1);
            return Err(AtHandle::Mip);
        }
        let texinfo = r.range.texinfo;
        // The description's layout word (11) names how the memory at the
        // address is tiled. The title leaves it 0 where the place named
        // one, in the place's own tracked path (`tex_create_d3d_resource`,
        // its description made with no swizzle allowed, 0x14193E066) and in
        // the promotion of a placed texture
        // (`tex_ensure_d3d_resource_at_address` 0x1456F7FC0): the object is
        // of the same texels, which the handle's texture holds detiled, so
        // a 0 there is the handle's own.
        let mut asked = crate::resource::placed_desc_key(words);
        if asked[11] == 0 {
            asked[11] = r.key[11];
        }
        if asked != r.key {
            premise(OTHER_DESC, || {
                format!(
                    "a resource object asked for at loaded handle {handle:#x} (texture {texinfo:#x}) with description \
                     {words:x?}, not the handle's {:x?}: given one with no host copy",
                    r.key
                )
            });
            named(r);
            return Err(AtHandle::Bare);
        }
        // The title's barrier layouts that write: render target, unordered access,
        // depth write, copy and resolve destination, and the queue-specific
        // unordered access and copy destination ones.
        const WRITES: [u32; 9] = [2, 3, 4, 8, 10, 20, 23, 26, 29];
        if WRITES.contains(&layout) {
            premise(LAYOUT, || {
                format!(
                    "a resource object asked for at loaded handle {handle:#x} (texture {texinfo:#x}) in layout {layout}, \
                     which writes"
                )
            });
        }
        let Some((_, _, hosted)) = r.shown.clone() else {
            premise(PLACE, || {
                format!(
                    "a resource object asked for at loaded handle {handle:#x}, which has no texture: given one with no host copy"
                )
            });
            named(r);
            return Err(AtHandle::Bare);
        };
        named(r);
        Ok(hosted)
    });
    let hosted = match hosted {
        Ok(hosted) => hosted,
        Err(answer) => return answer,
    };
    // Made outside the handles' lock (the object names the handle already,
    // so it lives meanwhile).
    match hosted.texture(crate::texevents::Maker::Slot) {
        Some(texture) => {
            // The reference acquired above pins the record. Discard the
            // original placement before publishing the object.
            with_mips(|m| {
                if let Ok(r) = record(m, handle)
                    && let Some(l) = r.loaded.as_mut()
                {
                    l.promoted();
                }
            });
            add(OBJECTS_MADE, 1);
            AtHandle::Loaded(texture.clone(), hosted.rest().0 as u32)
        }
        None => {
            premise(PLACE, || {
                format!(
                    "a resource object asked for at loaded handle {handle:#x}, whose texture the host did not make: given \
                     one with no host copy"
                )
            });
            // Keep the object's handle reference: the caller creates a bare
            // object with Backing::Handle(handle) whose Release calls object_gone.
            AtHandle::Bare
        }
    }
}

/// The layer's object at loaded handle `handle` is gone (the title's last
/// Release landed, or the object was refused): it names the handle no
/// more.
pub(crate) fn object_gone(handle: u64) {
    with_mips(|m| {
        let Ok(r) = record(m, handle) else { return };
        let Some(l) = r.loaded.as_mut() else { return };
        l.objects = l.objects.saturating_sub(1);
        if !l.told || l.field || l.objects > 0 {
            return;
        }
        add(LOADED_RELEASED, 1);
        free(m, handle);
    });
}

/// The title mapped the layer's object at loaded handle `handle`: it is
/// given the handle, which faults where it is used as an address.
pub(crate) fn object_mapped(handle: u64) {
    premise(MAPPED, || format!("the resource object at loaded handle {handle:#x} was mapped: given the handle"));
}

/// A texture view (`view`) or object of the title's, of description `desc`,
/// at `address` in the streaming arena. A resource's texture there is a
/// loaded texture, at its handle; the title's kind-3 external allocations
/// are in the arena too and hold textures of their own at their address
/// (the video planes, the composed sets, the render targets made in them),
/// which no place
/// covers. So the premise is broken by a texture in a resource's physical
/// chunk: one already placed (a streamed final range,
/// `crate::streamed::placed`), or one this thread's place is making, which
/// is known only at its end ([`placed_arena_textures`]): the texture is
/// noted for this thread until then.
pub(crate) fn arena_texture(address: u64, view: bool, desc: &[u32; 14]) {
    if crate::finals::in_class(crate::finals::Class::Streamed, address as usize) {
        in_chunk(address, view, desc);
        return;
    }
    ARENA_NOTES.with(|n| {
        let mut n = n.borrow_mut();
        if n.len() == ARENA_NOTED {
            n.pop_front();
        }
        n.push_back((address, view, *desc));
    });
}

/// At the end of a place on this thread (`crate::streamed::placed`, with
/// the place's physical chunks): the arena textures noted on this thread
/// since its last place that lie in one of them break the premise; the
/// notes go, whatever they were.
pub(crate) fn placed_arena_textures(chunks: &[(usize, usize)]) {
    let notes = ARENA_NOTES.with(|n| std::mem::take(&mut *n.borrow_mut()));
    for (address, view, desc) in notes {
        let at = address as usize;
        if chunks.iter().any(|&(c, n)| at >= c && at - c < n) {
            in_chunk(address, view, &desc);
        }
    }
}

/// A texture of the title's in a resource's chunk ([`arena_texture`]).
/// Beside the premise's count, each kind and description is said the first
/// time it is seen, so a run names what the title makes there (the first
/// [`ARENA_SAID`] of them).
fn in_chunk(address: u64, view: bool, desc: &[u32; 14]) {
    let kind = if view { "view" } else { "object" };
    premise(ARENA, || format!("a texture {kind} at {address:#x}, in a resource's chunk, of description {desc:x?}"));
    let mut seen = ARENA_SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if seen.len() < ARENA_SAID && seen.insert((view, *desc)) {
        tracing::debug!(
            "mip handles: a texture {kind} in a resource's chunk of a description not seen there before \
             (number {} of at most {ARENA_SAID} said): at {address:#x}, description {desc:x?}",
            seen.len()
        );
    }
}

/// How many distinct textures in a resource's chunk [`in_chunk`] says.
const ARENA_SAID: usize = 64;
static ARENA_SEEN: Mutex<BTreeSet<(bool, [u32; 14])>> = Mutex::new(BTreeSet::new());

/// The arena textures a thread notes at most until its next place ends:
/// the oldest go first (a thread that never places, a view writer, holds
/// no more).
const ARENA_NOTED: usize = 256;

thread_local! {
    /// The arena textures not in a placed chunk made on this thread since
    /// its last place ended ([`arena_texture`]): address, view, description.
    static ARENA_NOTES: std::cell::RefCell<VecDeque<(u64, bool, [u32; 14])>> =
        const { std::cell::RefCell::new(VecDeque::new()) };
}

/// The drain sent the uploads queued ahead of `handles`' exchanges
/// (`Host::mips_send`, after its list is on the graphics queue): a loaded
/// handle's levels are read on the card from here on ([`level_image`]),
/// and its upload memory goes.
pub(crate) fn sent(handles: &[u64]) {
    if handles.is_empty() {
        return;
    }
    // Submission has already put these uploads on the queue. Mark the
    // batch synchronously under one handle lock, in original order.
    with_mips(|m| mark_sent(m, handles));
}

fn mark_sent(m: &mut Mips, handles: &[u64]) {
    for &handle in handles {
        if let Ok(r) = record(m, handle)
            && let Some(l) = r.loaded.as_mut()
        {
            l.unsent = None;
            l.sent = true;
        }
    }
}

/// A reader's plain image of title level `level` of loaded handle
/// `handle`'s texture: tight rows (of blocks), slices in order. From its
/// upload memory while the drain has not sent its upload; else copied on
/// the card into a read-back buffer by a list of the layer's own on the
/// graphics queue, behind the upload, with a fence of its own, which this
/// thread waits for (`Host::read_now`). The texture is in its resting
/// state, which a copy reads, as no list moves a texture with no object.
/// None, with the premise said: not a live loaded handle, a texture with a
/// resource object (its state is the title's lists'), a level not held.
pub fn level_image(handle: u64, level: u32) -> Option<CpuImage> {
    let _zone = xiaohu_tracy::zone!("mips: a loaded level's image");
    enum Got {
        Image(CpuImage),
        Upload(ID3D12Resource, *const u8, Plan),
        Card(Arc<Hosted>, Plan),
    }
    let unlocked = crate::perf_flags::mip_read_unlocked();
    let got = with_mips(|m| {
        let r = match record(m, handle) {
            Ok(r) => r,
            Err(kind) => {
                premise(kind, || format!("level_image({handle:#x}, {level})"));
                return None;
            }
        };
        let texinfo = r.range.texinfo;
        let Some(l) = r.loaded.as_ref() else {
            premise(OTHER_KIND, || format!("level_image({handle:#x}, {level}) of a mip handle"));
            return None;
        };
        if l.objects > 0 {
            premise(READ_OBJECT, || {
                format!("level {level} of loaded texture {texinfo:#x} (handle {handle:#x}) asked for: it has a resource object")
            });
            return None;
        }
        let Some((_, shape, hosted)) = r.shown.clone() else {
            premise(NOT_READ, || format!("level {level} of loaded handle {handle:#x} asked for: it has no texture"));
            return None;
        };
        let Some(mut plan) = plan(&shape, &hosted, level) else {
            premise(NOT_READ, || format!("level {level} of loaded handle {handle:#x} asked for: it does not hold it"));
            return None;
        };
        match &l.unsent {
            Some(u) => {
                if let Err(sub) = upload_footprints(&mut plan.parts, &u.copies) {
                    premise(NOT_READ, || {
                        format!("level {level} of loaded handle {handle:#x} asked for: subresource {sub} was not detiled")
                    });
                    return None;
                }
                if !unlocked {
                    // SAFETY: the upload memory's mapping holds each footprint
                    // (the buffer is kept under the lock held here).
                    let bytes = if crate::perf_flags::mip_read_upload() {
                        unsafe { tight_upload(u.base, &plan.parts, plan.rows, plan.row_bytes) }
                    } else {
                        unsafe { tight(u.base, &plan.parts, plan.rows, plan.row_bytes) }
                    };
                    add(IMAGES_UPLOAD, 1);
                    return Some(Got::Image(plan.image(bytes)));
                }
                Some(Got::Upload(u.buffer.clone(), u.base, plan))
            }
            None if l.sent => Some(Got::Card(hosted, plan)),
            None => {
                premise(NOT_READ, || format!("level {level} of loaded handle {handle:#x} asked for: it had no upload memory"));
                None
            }
        }
    })?;
    let (hosted, plan) = match got {
        Got::Image(image) => return Some(image),
        Got::Upload(buffer, base, plan) => {
            // SAFETY: the cloned resource keeps the mapping alive even if
            // the handle is sent or released. The footprints name an
            // immutable upload cut; the drain can read it concurrently.
            let bytes = if crate::perf_flags::mip_read_upload() {
                unsafe { tight_upload(base, &plan.parts, plan.rows, plan.row_bytes) }
            } else {
                unsafe { tight(base, &plan.parts, plan.rows, plan.row_bytes) }
            };
            drop(buffer);
            add(IMAGES_UPLOAD, 1);
            return Some(plan.image(bytes));
        }
        Got::Card(hosted, plan) => (hosted, plan),
    };
    let began = std::time::Instant::now();
    let read = crate::host::host().zip(hosted.made()).and_then(|(host, texture)| {
        host.read_now(texture, &plan.parts, plan.total, |bytes| {
            // SAFETY: read_now waited for this plan's copies. Only the
            // initialized row bytes of each footprint are read, never padding.
            unsafe { tight(bytes.as_ptr().cast(), &plan.parts, plan.rows, plan.row_bytes) }
        })
    });
    add(WAIT_US, began.elapsed().as_micros() as u64);
    let Some(bytes) = read else {
        premise(NOT_READ, || format!("level {level} of loaded handle {handle:#x} could not be read back from the card"));
        return None;
    };
    add(IMAGES_CARD, 1);
    Some(plan.image(bytes))
}

fn covering_prefix(bytes: &Option<Arc<[u8]>>, len: usize, size: u64) -> Option<Arc<[u8]>> {
    bytes.as_ref().filter(|bytes| bytes.len() >= len.min(size as usize)).cloned()
}

fn covering_snapshot(snapshot: &Option<Snapshot>, len: usize, size: u64, allow_stale: bool) -> Option<Arc<[u8]>> {
    snapshot
        .as_ref()
        .filter(|s| (!s.stale || allow_stale) && s.bytes.len() >= len.min(size as usize))
        .map(|s| s.bytes.clone())
}

/// Share the original row prefix if it covers the request (or the entire
/// placement, for a short texture). A resource object permanently invalidates
/// this snapshot even after its last Release. Readers keep their own reference.
pub fn placed_row_prefix(handle: u64, len: usize) -> Option<Arc<[u8]>> {
    with_mips(|m| {
        let r = record(m, handle).ok()?;
        covering_prefix(&r.loaded.as_ref()?.row_prefix, len, r.range.size)
    })
}

/// Prefer original placement bytes, then the longest rebuilt prefix
/// available. Use stale bytes while an object owns the texture or if readback fails.
pub fn row_memory(handle: u64, len: usize) -> Option<Arc<[u8]>> {
    row_memory_with(handle, len, || memory_start(handle, len))
}

fn row_memory_with(handle: u64, len: usize, build: impl FnOnce() -> Option<Vec<u8>>) -> Option<Arc<[u8]>> {
    let (cached, epoch) = with_mips(|m| {
        let r = record(m, handle).ok()?;
        let l = r.loaded.as_ref()?;
        let cached = covering_prefix(&l.row_prefix, len, r.range.size)
            .or_else(|| covering_snapshot(&l.rebuilt_rows, len, r.range.size, l.objects > 0));
        Some((cached, l.object_epoch))
    })?;
    if cached.is_some() {
        return cached;
    }
    let Some(bytes) = build() else {
        let fallback = with_mips(|m| {
            let r = record(m, handle).ok()?;
            let l = r.loaded.as_ref()?;
            covering_snapshot(&l.rebuilt_rows, len, r.range.size, true)
        })?;
        premise(NOT_READ, || format!("using retained rows for loaded handle {handle:#x} after readback failed"));
        return Some(fallback);
    };
    let bytes: Arc<[u8]> = bytes.into();
    with_mips(|m| {
        if let Ok(r) = record(m, handle)
            && let Some(l) = r.loaded.as_mut()
            && l.can_cache(epoch)
            && l.rebuilt_rows.as_ref().is_none_or(|old| old.stale || old.bytes.len() < bytes.len())
        {
            l.rebuilt_rows = Some(Snapshot { bytes: bytes.clone(), stale: false });
        }
    });
    Some(bytes)
}

// Layout::tile checks bytes_from even for a short prefix. Slice zero
// starts earliest, and bytes_from includes all subsequent levels.
fn prefix_storage(layout: &xiaohu_formats::texture::Layout, len: usize) -> Vec<u8> {
    let needed = layout.mips.iter().position(|m| m.offset < len as u64)
        .map_or(0, |first| layout.bytes_from(first as u32) as usize);
    vec![0; len.max(needed)]
}

/// The first `len` bytes of loaded handle `handle`'s memory as the title
/// placed them (fewer where the texture is smaller), for title code that
/// reads a texture's memory itself, with no layout object (`apps/xiaohu`
/// `mips.rs` `rows_from_memory`): the plain images ([`level_image`]) of the
/// levels that begin there, each put back by the layout the bytes came in
/// (`xiaohu_formats::texture::Layout::tile`). What the layout leaves
/// between levels is zero. None, with the premise said: not a live loaded
/// handle, a level's image not to be had, a layout with no address for an
/// element.
pub fn memory_start(handle: u64, len: usize) -> Option<Vec<u8>> {
    let _zone = xiaohu_tracy::zone!("mips: a loaded texture's memory rebuilt");
    let layout = with_mips(|m| match record(m, handle) {
        Ok(r) if r.loaded.is_some() => r.shown.as_ref().map(|(_, shape, _)| shape.layout().clone()),
        _ => None,
    });
    let Some(layout) = layout else {
        premise(NOT_READ, || format!("the memory of loaded handle {handle:#x} asked for: it has no texture"));
        return None;
    };
    let len = len.min(layout.size as usize);
    let three_d = layout.desc.dimension == xiaohu_formats::texture::Dimension::Tex3d;
    let slices = if three_d { 1 } else { layout.slices };
    let mut tiled = prefix_storage(&layout, len);
    for level in 0..layout.desc.mips.min(layout.mips.len() as u32) {
        let mut image = None;
        for slice in 0..slices {
            if place(&layout, level, slice).0 >= len as u64 {
                continue;
            }
            if image.is_none() {
                image = Some(level_image(handle, level)?);
            }
            let i = image.as_ref()?;
            let slice_bytes = i.row_bytes as usize * i.rows as usize;
            let rows = if three_d { i.bytes.get(..) } else { i.bytes.get(slice as usize * slice_bytes..) };
            let put = rows.map(|rows| layout.tile(&mut tiled, level, slice, rows, i.row_bytes as usize, slice_bytes));
            if !matches!(put, Some(Ok(()))) {
                premise(NOT_READ, || {
                    format!("the memory of loaded handle {handle:#x} asked for: level {level} of slice {slice} is not put back by its layout ({put:?})")
                });
                return None;
            }
        }
    }
    tiled.truncate(len);
    Some(tiled)
}

/// A level's subresources, one per slice, and their footprints packed in a
/// read-back buffer of `total` bytes; the rows of each depth slice of a
/// subresource and the bytes of a row with no padding; the level's size.
struct Plan {
    parts: Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>,
    total: u64,
    rows: u32,
    row_bytes: u32,
    width: u32,
    height: u32,
    depth: u32,
}

impl Plan {
    fn image(&self, bytes: Vec<u8>) -> CpuImage {
        CpuImage {
            bytes: bytes.into(),
            width: self.width,
            height: self.height,
            depth: self.depth,
            row_bytes: self.row_bytes,
            rows: self.rows,
        }
    }
}

/// The [`Plan`] of title level `level` of `hosted` (of `shape`).
fn plan(shape: &Shape, hosted: &Hosted, level: u32) -> Option<Plan> {
    let host = crate::host::host()?;
    let d = hosted.desc();
    let three_d = d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
    let slices = if three_d { 1 } else { u32::from(d.DepthOrArraySize).max(1) };
    let (base, _) = shape.levels();
    let mut parts = Vec::with_capacity(slices as usize);
    let (mut total, mut rows, mut row_bytes) = (0u64, 0u32, 0u64);
    for slice in 0..slices {
        let sub = subresource(shape, hosted, level, slice)?;
        let mut f = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut bytes = 0u64;
        total = total.next_multiple_of(PLACEMENT);
        // SAFETY: outputs for one subresource.
        unsafe {
            host.device.GetCopyableFootprints(d, sub, 1, total, Some(&mut f), Some(&mut rows), Some(&mut row_bytes), Some(&mut bytes));
        }
        if bytes == u64::MAX || bytes == 0 {
            return None;
        }
        total += bytes;
        parts.push((sub, f));
    }
    let host_level = level.checked_sub(base)?;
    let depth = if three_d { (u32::from(d.DepthOrArraySize) >> host_level).max(1) } else { slices };
    Some(Plan {
        parts,
        total,
        rows,
        row_bytes: u32::try_from(row_bytes).ok()?,
        width: u32::try_from((d.Width >> host_level).max(1)).ok()?,
        height: (d.Height >> host_level).max(1),
        depth,
    })
}

/// Substitute the detiler's offsets and pitches without changing slice order.
fn upload_footprints(
    parts: &mut [(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)],
    copies: &[(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)],
) -> Result<(), u32> {
    for (sub, footprint) in parts {
        *footprint = copies.iter().find(|c| c.0 == *sub).ok_or(*sub)?.1;
    }
    Ok(())
}

/// Packs unsent rows directly from the write-combined upload mapping.
///
/// # Safety
/// `base` holds every footprint in `parts`, the rows are immutable for the
/// duration of the read, and the upload producer's writes are ordered before
/// this call.
unsafe fn tight_upload(
    base: *const u8,
    parts: &[(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)],
    rows: u32,
    row_bytes: u32,
) -> Vec<u8> {
    #[cfg(target_arch = "x86_64")]
    if row_bytes >= 32
        && std::arch::is_x86_feature_detected!("avx2")
        && parts.iter().all(|(_, f)| {
            base.wrapping_add(f.Offset as usize).addr().is_multiple_of(32)
                && f.Footprint.RowPitch.is_multiple_of(32)
        })
    {
        // SAFETY: AVX2 is available and every row starts on a 32-byte boundary.
        return unsafe { tight_upload_avx2(base, parts, rows, row_bytes) };
    }
    // SAFETY: SSE2 is baseline on x86-64. The MIPS mutex hand-off flushes
    // the producer's WC buffers across threads. MFENCE adds local WC
    // ordering on the scalar fallback path.
    #[cfg(target_arch = "x86_64")]
    unsafe {
        std::arch::x86_64::_mm_mfence();
    }
    // SAFETY: the caller keeps every footprint mapped and immutable.
    unsafe { tight(base, parts, rows, row_bytes) }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn tight_upload_avx2(
    base: *const u8,
    parts: &[(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)],
    rows: u32,
    row_bytes: u32,
) -> Vec<u8> {
    use std::arch::x86_64::{_mm_mfence, _mm256_storeu_si256, _mm256_stream_load_si256};

    let (rows, row_bytes) = (rows as usize, row_bytes as usize);
    let capacity = parts
        .iter()
        .map(|(_, f)| f.Footprint.Depth as usize * rows * row_bytes)
        .sum();
    let mut out = Vec::with_capacity(capacity);

    // SAFETY: the MIPS mutex hand-off flushes the producer's WC buffers
    // across threads. The reader pairs MFENCE with MOVNTDQA as Intel
    // recommends for local WC ordering.
    // Each aligned vector stays within its row; the scalar tail completes it.
    unsafe {
        _mm_mfence();
        for (_, f) in parts {
            let pitch = f.Footprint.RowPitch as usize;
            for row in 0..f.Footprint.Depth as usize * rows {
                let src = base.add(f.Offset as usize + row * pitch);
                let end = row_bytes - row_bytes % 32;
                let dst = out.spare_capacity_mut().as_mut_ptr().cast::<u8>();
                for at in (0..end).step_by(32) {
                    _mm256_storeu_si256(
                        dst.add(at).cast(),
                        _mm256_stream_load_si256(src.add(at).cast()),
                    );
                }
                std::ptr::copy_nonoverlapping(src.add(end), dst.add(end), row_bytes - end);
                out.set_len(out.len() + row_bytes);
            }
        }
        _mm_mfence();
    }
    out
}

/// The pieces `parts` (footprints from `base`) as one plain image: per
/// piece, per depth slice, `rows` rows of `row_bytes`.
///
/// # Safety
/// `base` holds every footprint.
unsafe fn tight(base: *const u8, parts: &[(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)], rows: u32, row_bytes: u32) -> Vec<u8> {
    let (rows, row_bytes) = (rows as usize, row_bytes as usize);
    let mut out = Vec::with_capacity(parts.iter().map(|(_, f)| f.Footprint.Depth as usize * rows * row_bytes).sum());
    for (_, f) in parts {
        let pitch = f.Footprint.RowPitch as usize;
        let count = f.Footprint.Depth as usize * rows;
        let (count, bytes) = if pitch == row_bytes && count != 0 { (1, count * row_bytes) } else { (count, row_bytes) };
        for row in 0..count {
            // SAFETY: the caller holds the footprint. With no row padding its rows are contiguous.
            let from = unsafe { std::slice::from_raw_parts(base.add(f.Offset as usize + row * pitch), bytes) };
            out.extend_from_slice(from);
        }
    }
    out
}

#[cfg(test)]
mod upload_row_tests {
    use super::*;

    #[test]
    fn upload_rows_keep_slice_order_and_exclude_padding() {
        #[repr(align(32))]
        struct Mapped([u8; 512]);
        let mapped = Mapped(std::array::from_fn(|i| (i ^ (i >> 4)) as u8));
        for (offset, pitch) in [(32, 96), (33, 96), (32, 97)] {
            let footprint = |at| D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: at as u64,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    RowPitch: pitch as u32,
                    Depth: 2,
                    ..Default::default()
                },
                ..Default::default()
            };
            let parts = [(5, footprint(256 + offset)), (1, footprint(offset))];
            for width in [31, 32, 49, 64, 81] {
                // SAFETY: both footprints hold two rows wholly inside the mapping.
                let got = unsafe { tight_upload(mapped.0.as_ptr(), &parts, 1, width) };
                let expected: Vec<_> = [
                    256 + offset,
                    256 + offset + pitch,
                    offset,
                    offset + pitch,
                ]
                .into_iter()
                .flat_map(|at| {
                    let at = at as usize;
                    mapped.0[at..at + width as usize].iter().copied()
                })
                .collect();
                assert_eq!(
                    got,
                    expected,
                    "offset={offset}, pitch={pitch}, width={width}"
                );

                #[cfg(target_arch = "x86_64")]
                if offset == 32
                    && pitch == 96
                    && width == 81
                    && std::arch::is_x86_feature_detected!("avx2")
                {
                    // SAFETY: the CPU supports AVX2 and the mapped rows are 32-byte aligned.
                    let avx2 = unsafe { tight_upload_avx2(mapped.0.as_ptr(), &parts, 1, width) };
                    assert_eq!(avx2, expected);
                }
            }
        }
    }
}

#[cfg(test)]
mod upload_image_tests {
    use super::*;

    #[test]
    fn incomplete_upgrade_preserves_the_store_hold_and_defers_the_unused_texture() {
        let key = [3, 0, 0, 0, 256, 0, 256, 0x2_0001, 28, 1, 0, 0, 0, 0];
        let old = Hosted::with_drop_probe(|| {});
        let old_shape = crate::texevents::handle_shape(&key, 1).expect("coarse chain");
        let name = Name { path: 1, index: 3, first: 1 };
        let mut store: Store = Store::default();
        assert!(store.enter(name, key, &old, None));
        let mut r = Record {
            range: Range {
                kind: Kind::Whole,
                texinfo: 0,
                class: 0,
                desc: key,
                first: 1,
                size: 0,
                cpu_read: false,
                shifted: false,
                content: None,
            },
            key,
            shown: Some((1, old_shape, old.clone())),
            shown_name: Some(name),
            shown_hashes: None,
            changes: VecDeque::new(),
            next_change: 2,
            cpu_image: None,
            loaded: None,
        };
        let candidate = Hosted::with_drop_probe(|| {});
        let weak = Arc::downgrade(&candidate);
        let full_shape = crate::texevents::handle_shape(&key, 0).expect("full layout");
        let done = DonePieces::for_shape(Some(&full_shape), (0, 1), false);
        r.changes.push_back(Change {
            id: 1,
            first: 0,
            new: (0, 1),
            shape: Some(full_shape),
            hosted: Some(candidate),
            open: 0,
            issued: true,
            read_failed: false,
            done,
            cpu_slices: BTreeMap::new(),
            name: None,
            found: false,
            found_hashes: None,
            hashes: Hashes::new(),
        });
        let left = advance(&mut store, HANDLE | (0xffe9 << 24) | 1, &mut r, None);
        assert!(!left.trim);
        assert!(left.make.is_none(), "a change that lacks a piece needs no texture");
        assert!(r.changes.is_empty());
        assert_eq!(r.shown_name, Some(name));
        assert!(Arc::ptr_eq(&r.shown.as_ref().expect("still shown").2, &old));
        assert_eq!(store.by_name[&name].users, 1);
        assert!(weak.upgrade().is_some());
        store.deferred.clear();
        assert!(weak.upgrade().is_none());
    }

    /// A handle whose changes have all their pieces and wait for no read, with
    /// textures nothing has made: the title dropped levels the store has not.
    fn handle_with_unmade(sets: &[(u32, &Arc<Hosted>)]) -> u64 {
        let key = [3, 0, 0, 0, 256, 0, 256, 0x2_0001, 28, 1, 0, 0, 0, 0];
        let changes = sets.iter().zip(1..).map(|(&(first, hosted), id)| {
            let shape = crate::texevents::handle_shape(&key, first).expect("a layout");
            let (mips, slices) = (shape.layout().desc.mips, shape.layout().slices);
            let mut done = DonePieces::for_shape(Some(&shape), (first, mips), false);
            done.extend((first..mips).flat_map(|level| (0..slices).map(move |slice| (level, slice))));
            Change {
                id,
                first,
                new: (first, mips),
                shape: Some(shape),
                hosted: Some(hosted.clone()),
                open: 0,
                issued: true,
                read_failed: false,
                done,
                cpu_slices: BTreeMap::new(),
                name: None,
                found: false,
                found_hashes: None,
                hashes: Hashes::new(),
            }
        });
        let record = Record {
            range: Range {
                kind: Kind::InPlace,
                texinfo: 0,
                class: 0,
                desc: key,
                first: 0,
                size: 0,
                cpu_read: false,
                shifted: false,
                content: None,
            },
            key,
            shown: None,
            shown_name: None,
            shown_hashes: None,
            changes: changes.collect(),
            next_change: 9,
            cpu_image: None,
            loaded: None,
        };
        with_mips(|m| insert(m, record))
    }

    fn advanced(handle: u64) -> Advanced {
        with_mips(|m| advance(&mut m.store, handle, record_in(&mut m.slots, handle).unwrap(), None))
    }

    /// While Windows makes the memory of a texture, the submission, the title's
    /// views and the storage workers have to come by the handles' lock.
    #[test]
    fn a_texture_a_change_lacks_is_made_with_the_handles_lock_free() {
        let _on = crate::perf_flags::test_switch::on("XIAOHU_MIP_MAKE_APART");
        let (whole, tail) = (Hosted::never_made(), Hosted::never_made());
        let handle = handle_with_unmade(&[(0, &whole), (1, &tail)]);
        let left = advanced(handle);
        assert_eq!(with_mips(|m| record(m, handle).unwrap().changes.len()), 2, "it stays the oldest until it is made");
        let mut made = Vec::new();
        settle_with(left, |hosted| {
            let (told, free) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                drop(MIPS.lock().unwrap_or_else(|e| e.into_inner()));
                let _ = told.send(());
            });
            free.recv_timeout(std::time::Duration::from_secs(30)).expect("the handles' lock is held during the making");
            made.push(std::ptr::from_ref(hosted));
        });
        // Each asked for once, in order, also when the host had nothing for it.
        assert_eq!(made, [Arc::as_ptr(&whole), Arc::as_ptr(&tail)]);
        assert!(with_mips(|m| record(m, handle).unwrap().changes.is_empty()));
        release(handle);
    }

    /// The title releases the handle while its texture is made: nothing is
    /// shown at it again, and the texture goes with the making.
    #[test]
    fn a_handle_released_while_its_texture_is_made_lets_the_texture_go() {
        let _on = crate::perf_flags::test_switch::on("XIAOHU_MIP_MAKE_APART");
        let hosted = Hosted::never_made();
        let handle = handle_with_unmade(&[(0, &hosted)]);
        settle_with(advanced(handle), |_| release(handle));
        assert!(with_mips(|m| record(m, handle).is_err()));
        assert_eq!(Arc::strong_count(&hosted), 1);
    }

    #[test]
    fn no_texture_is_made_for_a_change_that_cannot_show_it() {
        let hosted = Hosted::never_made();
        let handle = handle_with_unmade(&[(0, &hosted)]);
        with_mips(|m| {
            let r = record(m, handle).unwrap();
            let c = &mut r.changes[0];
            assert!(needs_making(c, None).is_some());
            c.read_failed = true;
            assert!(needs_making(c, None).is_none(), "a read of it failed");
            (c.read_failed, c.found) = (false, true);
            assert!(needs_making(c, None).is_none(), "the store has it");
            (c.found, c.new) = (false, (0, 1));
            assert!(needs_making(c, None).is_none(), "no texture to take its other levels from");
            assert!(needs_making(c, Some(1)).is_some());
            c.new = (0, 0);
            assert!(needs_making(c, Some(0)).is_none(), "the levels it shows already");
            c.new = (0, 2);
            c.done = DonePieces::for_range(0..2, 1);
            assert!(needs_making(c, None).is_none(), "a piece never landed");
        });
        release(handle);
    }

    /// Run with `cargo test -p xiaohu-gpu --lib detile_output_vector_growth_benchmark -- --ignored --nocapture`.
    #[test]
    #[ignore = "manual allocation microbenchmark"]
    fn detile_output_vector_growth_benchmark() {
        fn growth<T>(v: &mut Vec<T>, n: usize, mut item: impl FnMut(usize) -> T) -> usize {
            let mut count = 0;
            let mut cap = v.capacity();
            for i in 0..n {
                v.push(item(i));
                if v.capacity() != cap {
                    count += 1;
                    cap = v.capacity();
                }
            }
            count
        }

        fn part(i: usize) -> super::DetilePart {
            (
                if i < 3 { 0 } else { 1 },
                i as u32,
                0,
                super::D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(),
                1,
                0,
            )
        }

        let mut baseline = [0usize; 4];
        let mut reserved_initial = [0usize; 4];
        let mut reserved_followup = [0usize; 4];
        for _ in 0..10_000 {
            let mut parts = Vec::new();
            baseline[0] += growth(&mut parts, 36, part);
            let mut d = super::Detiled {
                upload: None,
                base: std::ptr::null(),
                done: Vec::new(),
                misplaced: false,
                cpu: Vec::new(),
                hashes: Vec::new(),
            };
            baseline[1] += growth(&mut d.done, 36, |i| (i as u32, 0));
            baseline[2] += growth(&mut d.hashes, 36, |i| ((i as u32, 0), 0));
            baseline[3] += growth(&mut d.cpu, 3, |i| (i as u32, Vec::new()));
            std::hint::black_box((parts, d));

            let mut parts = Vec::new();
            let before = parts.capacity();
            parts.reserve(36);
            reserved_initial[0] += usize::from(parts.capacity() != before);
            reserved_followup[0] += growth(&mut parts, 36, part);

            let mut d = super::Detiled {
                upload: None,
                base: std::ptr::null(),
                done: Vec::new(),
                misplaced: false,
                cpu: Vec::new(),
                hashes: Vec::new(),
            };
            let before_done = d.done.capacity();
            let before_hashes = d.hashes.capacity();
            let before_cpu = d.cpu.capacity();
            super::reserve_detile_outputs(&mut d, &parts, true, true);
            reserved_initial[1] += usize::from(d.done.capacity() != before_done);
            reserved_initial[2] += usize::from(d.hashes.capacity() != before_hashes);
            reserved_initial[3] += usize::from(d.cpu.capacity() != before_cpu);

            reserved_followup[1] += growth(&mut d.done, 36, |i| (i as u32, 0));
            reserved_followup[2] += growth(&mut d.hashes, 36, |i| ((i as u32, 0), 0));
            reserved_followup[3] += growth(&mut d.cpu, 3, |i| (i as u32, Vec::new()));
            std::hint::black_box((parts, d));
        }

        assert!(
            baseline
                .iter()
                .zip(reserved_initial)
                .all(|(before, initial)| *before >= initial),
            "initial reservations must not create more capacity changes than incremental growth"
        );
        assert_eq!(
            reserved_followup, [0; 4],
            "no populated vector may grow after reservation"
        );
        eprintln!(
            "36-part whole read, 10,000 iterations: baseline growths {baseline:?}; \
             observed initial capacity changes {reserved_initial:?}; \
             post-reservation growths {reserved_followup:?}"
        );
    }

    #[test]
    fn copy_subresource_capacity_reserves_only_complete_mip_grids() {
        assert_eq!(super::copy_subresource_capacity(true, 6, 6), 36);
        assert_eq!(super::copy_subresource_capacity(false, 6, 6), 0);
        assert_eq!(super::copy_subresource_capacity(true, 0, 6), 0);
        assert_eq!(super::copy_subresource_capacity(true, usize::MAX, 2), 0);
    }

    #[test]
    fn copy_subresource_pool_reuses_and_clears_buffers() {
        let pool = super::CopyPool::default();
        let mut first = pool.take(36);
        first.extend((0..36).map(|i| (i, i)));
        let pointer = first.as_ptr();
        pool.recycle(first, crate::commit_pressure::CommitPressure::Normal);

        let second = pool.take(36);
        assert_eq!(second.as_ptr(), pointer);
        assert!(second.is_empty());
    }

    #[test]
    fn copy_subresource_pool_prefers_smallest_fit() {
        let pool = super::CopyPool::default();
        let small = Vec::with_capacity(36);
        let small_pointer = small.as_ptr();
        pool.recycle(small, crate::commit_pressure::CommitPressure::Normal);

        let large = Vec::with_capacity(72);
        let large_pointer = large.as_ptr();
        pool.recycle(large, crate::commit_pressure::CommitPressure::Normal);

        let reused = pool.take(36);
        assert_eq!(reused.as_ptr(), small_pointer);
        assert_ne!(reused.as_ptr(), large_pointer);
    }

    #[test]
    fn copy_subresource_pool_is_nonblocking_bounded_and_pressure_aware() {
        let pool = super::CopyPool::default();
        let guard = pool.0.lock().unwrap();
        let values = pool.take(36);
        assert!(values.capacity() >= 36);
        pool.recycle(values, crate::commit_pressure::CommitPressure::Normal);
        drop(guard);
        assert!(pool.0.lock().unwrap().is_empty());

        pool.recycle(Vec::new(), crate::commit_pressure::CommitPressure::Normal);
        assert!(pool.0.lock().unwrap().is_empty());

        let oversized = Vec::with_capacity(super::CopyPool::MAX_CAPACITY + 1);
        pool.recycle(oversized, crate::commit_pressure::CommitPressure::Normal);
        assert!(pool.0.lock().unwrap().is_empty());

        let values = pool.take(36);
        pool.recycle(values, crate::commit_pressure::CommitPressure::Normal);
        assert_eq!(pool.0.lock().unwrap().len(), 1);
        let values = Vec::with_capacity(36);
        pool.recycle(values, crate::commit_pressure::CommitPressure::Critical);
        assert!(pool.0.lock().unwrap().is_empty());
    }

    /// cargo test -p xiaohu-gpu --lib mip_copy_subresource_pool_benchmark -- --ignored --nocapture
    #[test]
    #[ignore = "CPU allocation microbenchmark"]
    fn mip_copy_subresource_pool_benchmark() {
        const ITERATIONS: usize = 10_000;
        const LEVELS: usize = 6;
        const SLICES: u32 = 6;
        let count = super::copy_subresource_capacity(true, LEVELS, SLICES);
        let pool = super::CopyPool::default();
        let mut baseline_growths = 0;
        let mut pooled_growths = 0;
        let mut pooled_reuses = 0;
        let mut previous_pointer = None;

        for _ in 0..ITERATIONS {
            let mut baseline = Vec::<(u32, u32)>::new();
            for i in 0..count {
                let before = baseline.capacity();
                baseline.push((i as u32, i as u32));
                baseline_growths += usize::from(baseline.capacity() != before);
            }

            let mut pooled = pool.take(count);
            let pointer = pooled.as_ptr();
            if previous_pointer == Some(pointer) {
                pooled_reuses += 1;
            } else {
                previous_pointer = Some(pointer);
            }
            for i in 0..count {
                let before = pooled.capacity();
                pooled.push((i as u32, i as u32));
                pooled_growths += usize::from(pooled.capacity() != before);
            }
            pool.recycle(pooled, crate::commit_pressure::CommitPressure::Normal);
            std::hint::black_box(baseline);
        }

        let pooled_allocations = ITERATIONS - pooled_reuses;
        assert!(baseline_growths > pooled_allocations);
        assert_eq!(pooled_growths, 0);
        assert_eq!(pooled_reuses, ITERATIONS - 1);
        eprintln!(
            "{count}-subresource copy, {ITERATIONS} iterations: baseline growth allocations \
             {baseline_growths}; pooled buffer allocations {pooled_allocations}; reuses \
             {pooled_reuses}; pooled push growths {pooled_growths}"
        );
    }

    #[test]
    fn detile_output_reservation_skips_disabled_and_absent_outputs() {
        fn part(i: usize) -> super::DetilePart {
            (
                if i < 3 { 0 } else { 1 },
                i as u32,
                0,
                super::D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(),
                1,
                0,
            )
        }

        let parts: Vec<_> = (0..36).map(part).collect();
        let mut disabled = super::Detiled {
            upload: None,
            base: std::ptr::null(),
            done: Vec::new(),
            misplaced: false,
            cpu: Vec::new(),
            hashes: Vec::new(),
        };
        super::reserve_detile_outputs(&mut disabled, &parts, false, false);
        assert!(disabled.done.capacity() >= parts.len());
        assert_eq!(disabled.hashes.capacity(), 0);
        assert_eq!(disabled.cpu.capacity(), 0);

        let shifted: Vec<_> = (0..36)
            .map(|i| {
                let mut part = part(i);
                part.0 += 1;
                part
            })
            .collect();
        let mut no_level_zero = super::Detiled {
            upload: None,
            base: std::ptr::null(),
            done: Vec::new(),
            misplaced: false,
            cpu: Vec::new(),
            hashes: Vec::new(),
        };
        super::reserve_detile_outputs(&mut no_level_zero, &shifted, true, true);
        assert!(no_level_zero.done.capacity() >= shifted.len());
        assert!(no_level_zero.hashes.capacity() >= shifted.len());
        assert_eq!(no_level_zero.cpu.capacity(), 0);
    }


    #[test]
    #[ignore = "requires a D3D12 host"]
    fn detile_keeps_tight_cpu_rows_for_whole_and_partial_arrays() {
        assert!(crate::host::host().is_some());
        let desc = [3, 0, 0, 0, 53, 0, 32, 3 | (2 << 16), 28, 1, 0, 0, 0, 0];
        let shape = crate::texevents::handle_shape(&desc, 0).unwrap();
        let hosted = Hosted::for_handle(&shape).unwrap();
        let layout = shape.layout();
        let mut tiled = vec![0; layout.size as usize];
        let mut expected = Vec::new();
        for slice in 0..3 {
            let pixels: Vec<_> = (0..53 * 32 * 4).map(|i| (i / 53 + slice * 37) as u8).collect();
            layout.tile(&mut tiled, 0, slice, &pixels, 53 * 4, pixels.len()).unwrap();
            expected.push((slice, pixels));
        }
        let full = detile(&shape, &hosted, (0, 2), 0, &tiled, true, None, DETILED_BYTES, true);
        assert!(!full.misplaced);
        assert_eq!(full.done, [(0, 0), (1, 0), (0, 1), (1, 1), (0, 2), (1, 2)]);
        assert!(full.cpu == expected);
        let stride = layout.slice_size as usize;
        let part = detile(&shape, &hosted, (0, 2), layout.slice_size, &tiled[stride..2 * stride],
            true, None, DETILED_BYTES, true);
        assert!(!part.misplaced);
        assert_eq!(part.done, [(0, 1), (1, 1)]);
        assert_eq!(part.hashes, full.hashes[2..4]);
        assert!(part.cpu == expected[1..2]);
    }

    #[test]
    fn late_storage_enqueue_still_pins_the_buffer_after_issue_and_release() {
        let handle = hand_out(&Range {
            kind: Kind::Whole, texinfo: 0, class: 0, desc: [0; 14], first: 0,
            size: 64, cpu_read: true, shifted: false, content: None,
        });
        let at = read_into(handle, 0, 64) as usize;
        issued(handle);
        assert!(reads_pending(handle));
        let first = destination(at, 32);
        let Destination::Buffer(hold) = &first else { panic!("missing first storage hold") };
        let memory = Arc::downgrade(&hold.memory);
        release(handle);
        landed(first, true);
        // A subsequent enqueue is the first point at which the storage
        // queue acquires a reference to the second half.
        let last = destination(at + 32, 32);
        let Destination::Buffer(hold) = &last else { panic!("late enqueue lost the registration") };
        assert!(Arc::ptr_eq(&memory.upgrade().unwrap(), &hold.memory));
        landed(last, false);
        assert!(memory.upgrade().is_none());
    }

    #[test]
    fn read_pool_reuses_exact_sizes_clears_short_write_gaps_and_yields_to_pressure() {
        use crate::commit_pressure::CommitPressure::{Normal, Tight};
        let pool = ReadPool::default();
        let dirty = vec![0xBC; 64].into_boxed_slice();
        let address = dirty.as_ptr();
        pool.recycle(dirty, Normal);
        let other = pool.zeroed(63);
        assert_ne!(other.as_ptr(), address);
        let clean = pool.zeroed(64);
        assert_eq!(clean.as_ptr(), address);
        assert_eq!(&*clean, &[0; 64]);
        for _ in 0..=ReadPool::SLOTS {
            pool.recycle(vec![1; 16].into_boxed_slice(), Normal);
        }
        assert_eq!(pool.0.lock().unwrap().len(), ReadPool::SLOTS);
        pool.recycle(clean, Tight);
        assert!(pool.0.lock().unwrap().is_empty());
        pool.recycle(vec![0; ReadPool::LIMIT].into_boxed_slice(), Normal);
        pool.recycle(other, Normal);
        assert_eq!(pool.0.lock().unwrap().len(), 1);
    }

    #[test]
    fn partial_array_reads_select_only_intersecting_slices_and_rebase_levels() {
        use xiaohu_formats::texture::{Desc, Dimension, Layout, Swizzle};
        let layout = Layout::new(&Desc {
            dimension: Dimension::Tex2d, width: 256, height: 128, depth: 6, mips: 3,
            element_bytes: 4, block: 1, samples: 1, swizzle: Swizzle::SW_4KB_S,
        }).unwrap();
        let stride = layout.slice_size;
        assert_eq!(read_slices(&layout, stride, 2 * stride), 1..2);
        assert_eq!(read_slices(&layout, stride - 1, 2 * stride + 1), 0..3);
        assert_eq!(read_slices(&layout, layout.size, u64::MAX), 6..6);
        let mut tiled = vec![0; layout.size as usize];
        let rows: Vec<_> = (0..256 * 128 * 4).map(|i| (i ^ (i >> 10)) as u8).collect();
        layout.tile(&mut tiled, 0, 3, &rows, 1024, rows.len()).unwrap();
        let start = 3 * stride + layout.mips[0].offset;
        let bytes = &tiled[start as usize..(4 * stride) as usize];
        let part = relocated(&layout, 3, start, bytes.len() as u64);
        let mut got = vec![0; rows.len()];
        part.detile(bytes, 0, 0, &mut got, 1024, rows.len()).unwrap();
        assert!(got == rows);
    }

    #[test]
    fn prefix_rebuild_holds_the_tail_and_stops_before_larger_levels() {
        use xiaohu_formats::texture::{Desc, Dimension, Layout, Swizzle};
        let desc = Desc {
            dimension: Dimension::Tex2d, width: 1024, height: 1024, depth: 1, mips: 11,
            element_bytes: 4, block: 1, samples: 1, swizzle: Swizzle::SW_64KB_S,
        };
        let layout = Layout::new(&desc).unwrap();
        assert!(prefix_storage(&layout, 0).is_empty());
        let mut full = vec![0; layout.size as usize];
        for len in [32, 65536, 65537, layout.size as usize] {
            let mut prefix = prefix_storage(&layout, len);
            if len <= 65536 {
                assert_eq!(prefix.len(), 65536);
                assert!(prefix.len() < full.len());
            }
            for (level, m) in layout.mips.iter().enumerate() {
                let pitch = m.width as usize * 4;
                let rows = vec![level as u8 + 1; pitch * m.height as usize];
                layout.tile(&mut full, level as u32, 0, &rows, pitch, rows.len()).unwrap();
                if m.offset < len as u64 {
                    layout.tile(&mut prefix, level as u32, 0, &rows, pitch, rows.len()).unwrap();
                }
            }
            assert!(prefix[..len] == full[..len]);
        }
    }

    #[test]
    fn packed_rows_keep_depth_planes_and_skip_padding_between_rows() {
        let footprint = |offset, pitch, depth| D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: offset,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT { RowPitch: pitch, Depth: depth, ..Default::default() },
        };
        let parts = [(2, footprint(1, 2, 2)), (6, footprint(10, 3, 1))];
        let mapped = [0, 1, 2, 3, 4, 5, 6, 7, 8, 0, 9, 10, 0, 11, 12];
        // SAFETY: the two footprints occupy bytes 1..9 and 10..15 in mapped.
        let image = unsafe { tight(mapped.as_ptr(), &parts, 2, 2) };
        assert_eq!(image, [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    }

    /// `cargo test --release -p xiaohu-gpu --lib bench_level_readback -- --ignored --nocapture --test-threads=1`
    #[test]
    #[ignore = "D3D12 readback benchmark"]
    fn bench_level_readback() {
        let Some(host) = crate::host::host() else {
            eprintln!("skipping level readback without a supported D3D12 device");
            return;
        };
        // RGBA8, one level. The first width needs padding in the readback buffer.
        for (w, h) in [(253, 256), (1024, 1024), (1920, 1080)] {
            let desc = [3, 0, 0, 0, w, 0, h, 1 | (1 << 16), 28, 1, 0, 0, 0, 0];
            let shape = crate::texevents::handle_shape(&desc, 0).unwrap();
            let layout = shape.layout();
            let pixels: Vec<_> = (0..w * h * 4).map(|i| (i * 7 + i / 61) as u8).collect();
            let mut tiled = vec![0; layout.size as usize];
            layout.tile(&mut tiled, 0, 0, &pixels, w as usize * 4, pixels.len()).unwrap();
            let handle = hand_out_loaded(&Loaded {
                texture: 1,
                desc,
                memory: tiled.as_ptr() as usize,
                size: layout.size,
                row_prefix_len: 0,
            });
            field_names(handle, true);
            let list = host.new_list().unwrap();
            list.close();
            host.execute(&[&list]);
            assert!(with_mips(|m| record(m, handle).unwrap().loaded.as_ref().unwrap().sent));
            assert!(level_image(handle, 0).unwrap().bytes.as_ref() == pixels);
            let start = std::time::Instant::now();
            for _ in 0..16 {
                std::hint::black_box(level_image(handle, 0).unwrap());
            }
            println!("{w} x {h} RGBA8 readback in {:?} per image", start.elapsed() / 16);
            field_names(handle, false);
        }
    }

    #[test]
    fn unsent_image_uses_upload_footprints_in_level_order() {
        let footprint = |offset, pitch| D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: offset,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT { RowPitch: pitch, Depth: 1, ..Default::default() },
        };
        let mut level = [(2, footprint(0, 2)), (6, footprint(4, 2))];
        let copies = [(6, footprint(0, 3)), (2, footprint(8, 4))];
        upload_footprints(&mut level, &copies).unwrap();

        let mapped = [21, 22, 0, 23, 24, 0, 0, 0, 11, 12, 0, 0, 13, 14];
        // SAFETY: both remapped footprints are within `mapped`.
        let image = unsafe { tight(mapped.as_ptr(), &level, 2, 2) };
        assert_eq!(image, [11, 12, 13, 14, 21, 22, 23, 24]);
        assert_eq!(upload_footprints(&mut level, &copies[..1]), Err(2));
    }

    #[test]
    fn detile_part_placement_covers_padded_last_row_and_rejects_overflow() {
        let footprint = |offset, pitch, depth| D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: offset,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                RowPitch: pitch,
                Depth: depth,
                ..Default::default()
            },
        };
        let mut one_by_one = footprint(99, 256, 1);
        assert_eq!(place_detile_part(0, &mut one_by_one, 1, 4), Some(256));
        assert_eq!(one_by_one.Offset, 0);

        let mut tex_32 = footprint(0, 256, 1);
        assert_eq!(place_detile_part(256, &mut tex_32, 32, 8_064), Some(512 + 8_192));
        assert_eq!(tex_32.Offset, 512);

        let mut overflow = footprint(7, u32::MAX, 2);
        assert_eq!(place_detile_part(0, &mut overflow, u32::MAX, 4), None);
        assert_eq!(overflow.Offset, 7);

        let mut align_overflow = tex_32;
        assert_eq!(place_detile_part(u64::MAX - 1, &mut align_overflow, 1, 4), None);
        assert_eq!(place_detile_part(u64::MAX - 10, &mut align_overflow, 32, 8_064), None);
    }

    fn synthetic_loaded_record(prefix: &[u8]) -> Record {
        Record {
            range: Range {
                kind: Kind::Whole,
                texinfo: 0,
                class: 0,
                desc: [0; 14],
                first: 0,
                size: prefix.len() as u64,
                cpu_read: false,
                shifted: false,
                content: None,
            },
            key: [0; 14],
            shown: None,
            shown_name: None,
            shown_hashes: None,
            changes: VecDeque::new(),
            next_change: 0,
            cpu_image: None,
            loaded: Some(Box::new(Loading {
                field: true,
                told: true,
                objects: 0,
                row_prefix: Some(Arc::from(prefix)),
                ramp: None,
                rebuilt_rows: None,
                object_epoch: 0,
                unsent: None,
                sent: false,
            })),
        }
    }

    fn insert_synthetic_loaded(prefix: &[u8]) -> u64 {
        with_mips(|m| insert(m, synthetic_loaded_record(prefix)))
    }

    #[test]
    fn sent_batch_marks_only_live_loaded_generations_and_releases_upload_once() {
        use std::sync::atomic::Ordering::Relaxed;

        let mut m = Mips::default();
        let pending = || {
            let (buffer, refs) = crate::pieces::test_support::counted_resource();
            let mut r = synthetic_loaded_record(&[1, 2, 3, 4]);
            r.loaded.as_mut().unwrap().unsent = Some(Unsent {
                buffer,
                base: std::ptr::null(),
                copies: Vec::new(),
            });
            (r, refs)
        };
        let (first, first_refs) = pending();
        let first = insert(&mut m, first);
        let (second, second_refs) = pending();
        let second = insert(&mut m, second);
        let (reused, reused_refs) = pending();
        let old = insert(&mut m, reused);
        let (at, generation) = parts(old).unwrap();
        m.slots[at as usize].generation = generation + 1;
        let current = handle_of(at, generation + 1);
        let mut ordinary = synthetic_loaded_record(&[]);
        ordinary.loaded = None;
        let ordinary = insert(&mut m, ordinary);

        mark_sent(&mut m, &[]);
        for refs in [first_refs, second_refs, reused_refs] {
            assert_eq!(refs.load(Relaxed), 1);
        }
        mark_sent(&mut m, &[ordinary, 0, first, old, second, first]);
        for handle in [first, second] {
            let loading = record(&mut m, handle).unwrap().loaded.as_ref().unwrap();
            assert!(loading.sent);
            assert!(loading.unsent.is_none());
        }
        assert_eq!(first_refs.load(Relaxed), 0);
        assert_eq!(second_refs.load(Relaxed), 0);
        assert!(record(&mut m, ordinary).unwrap().loaded.is_none());
        assert_eq!(reused_refs.load(Relaxed), 1);
        let loading = record(&mut m, current).unwrap().loaded.as_ref().unwrap();
        assert!(!loading.sent);
        assert!(loading.unsent.is_some());

        mark_sent(&mut m, &[current, current]);
        assert!(record(&mut m, current).unwrap().loaded.as_ref().unwrap().sent);
        assert_eq!(reused_refs.load(Relaxed), 0);
    }

    #[test]
    fn rebuilt_rows_cover_a_request_longer_than_the_texture() {
        let handle = insert_synthetic_loaded(&[1, 2, 3, 4]);
        let rows: Arc<[u8]> = Arc::from([5, 6, 7, 8]);
        with_mips(|m| {
            let l = record(m, handle).unwrap().loaded.as_mut().unwrap();
            l.row_prefix = None;
            l.rebuilt_rows = Some(Snapshot { bytes: rows.clone(), stale: false });
        });
        assert!(Arc::ptr_eq(&row_memory(handle, 8).unwrap(), &rows));
        field_names(handle, false);
    }

    #[test]
    fn readbacks_during_object_creation_are_not_cached() {
        let handle = insert_synthetic_loaded(&[1, 2, 3, 4]);
        with_mips(|m| {
            let l = record(m, handle).unwrap().loaded.as_mut().unwrap();
            l.row_prefix = None;
            l.objects = 1;
        });
        let ramp: Arc<[u8]> = Arc::from([5, 6, 7, 8]);
        assert!(Arc::ptr_eq(&ramp_image(handle, || Some(ramp.clone())).unwrap(), &ramp));
        assert_eq!(&*row_memory_with(handle, 4, || Some(vec![9; 4])).unwrap(), &[9; 4]);
        // A refused object releases its reference without invalidating snapshots.
        object_gone(handle);
        assert!(ramp_image(handle, || None).is_none());
        assert!(row_memory_with(handle, 4, || None).is_none());
        field_names(handle, false);
    }

    #[test]
    fn tight_upload_matches_tight_across_alignments_and_tails() {
        #[repr(align(32))]
        struct Aligned([u8; 3 * 256]);
        let data = Aligned(std::array::from_fn(|i| (i % 251) as u8));
        let base = data.0.as_ptr();
        let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        footprint.Footprint.Depth = 1;
        footprint.Footprint.RowPitch = 256;
        let parts = [(0, footprint)];
        for row_bytes in [64, 212, 12] {
            // SAFETY: the immutable buffer holds three full pitches, each wider than the row.
            unsafe {
                assert_eq!(
                    tight_upload(base, &parts, 3, row_bytes),
                    tight(base, &parts, 3, row_bytes),
                    "row_bytes={row_bytes}",
                );
            }
        }
    }

    fn promote_synthetic(handle: u64) {
        with_mips(|m| {
            let l = record(m, handle).unwrap().loaded.as_mut().unwrap();
            l.objects += 1;
            l.object_epoch += 1;
            l.promoted();
        });
    }

    #[test]
    fn promoted_preserves_row_prefix_as_stale_fallback_until_idle_rebuild() {
        let handle = insert_synthetic_loaded(&[1; 4]);
        let prefix = placed_row_prefix(handle, 4).unwrap();
        assert!(Arc::ptr_eq(&row_memory(handle, 4).unwrap(), &prefix));
        assert!(with_mips(|m| record(m, handle).unwrap().loaded.as_ref().unwrap().rebuilt_rows.is_none()));
        promote_synthetic(handle);
        assert!(placed_row_prefix(handle, 4).is_none());
        assert!(Arc::ptr_eq(&row_memory(handle, 4).unwrap(), &prefix));
        object_gone(handle);
        assert_rows_rebuilt(handle);
        field_names(handle, false);
    }

    fn assert_rows_rebuilt(handle: u64) {
        let mut built = false;
        let fresh = row_memory_with(handle, 4, || {
            built = true;
            Some(vec![8; 4])
        })
        .unwrap();
        assert!(built);
        assert_eq!(&*fresh, &[8; 4]);
        assert!(Arc::ptr_eq(&row_memory_with(handle, 4, || panic!("expected cached rows")).unwrap(), &fresh));
    }

    fn assert_ramp_rebuilt(handle: u64) {
        let fresh: Arc<[u8]> = Arc::from([7; 4]);
        let mut built = false;
        let got = ramp_image(handle, || {
            built = true;
            Some(fresh.clone())
        })
        .unwrap();
        assert!(built);
        assert!(Arc::ptr_eq(&got, &fresh));
    }

    #[test]
    fn failed_readback_retains_snapshots_when_idle_or_after_promotion() {
        let handle = insert_synthetic_loaded(&[1; 8]);
        with_mips(|m| record(m, handle).unwrap().loaded.as_mut().unwrap().row_prefix = None);
        let ramp = ramp_image(handle, || Some(Arc::from([5; 4]))).unwrap();
        let rows = row_memory_with(handle, 4, || Some(vec![6; 4])).unwrap();
        promote_synthetic(handle);
        object_gone(handle);
        for promote in [false, true] {
            let mut attempts = 0;
            let mut fail = || {
                attempts += 1;
                if promote {
                    promote_synthetic(handle);
                    object_gone(handle);
                }
            };
            let image = ramp_image(handle, || {
                fail();
                None
            });
            let prefix = row_memory_with(handle, 4, || {
                fail();
                None
            });
            assert_eq!(attempts, 2);
            assert!(Arc::ptr_eq(&image.unwrap(), &ramp));
            assert!(Arc::ptr_eq(&prefix.unwrap(), &rows));
            assert!(row_memory_with(handle, 8, || None).is_none());
        }
        field_names(handle, false);
    }

    #[test]
    fn failed_readback_cannot_recover_a_released_handle() {
        for ramp in [true, false] {
            let handle = insert_synthetic_loaded(&[1; 4]);
            with_mips(|m| record(m, handle).unwrap().loaded.as_mut().unwrap().row_prefix = None);
            ramp_image(handle, || Some(Arc::from([5; 4]))).unwrap();
            row_memory_with(handle, 4, || Some(vec![6; 4])).unwrap();
            promote_synthetic(handle);
            object_gone(handle);
            let result = if ramp {
                ramp_image(handle, || {
                    field_names(handle, false);
                    None
                })
            } else {
                row_memory_with(handle, 4, || {
                    field_names(handle, false);
                    None
                })
            };
            assert!(result.is_none());
            assert!(!is_loaded(handle));
        }
    }

    #[test]
    fn promoted_snapshot_lifecycle_without_device() {
        let handle = insert_synthetic_loaded(&[1, 2, 3, 4]);
        with_mips(|m| record(m, handle).unwrap().loaded.as_mut().unwrap().row_prefix = None);
        let promote = || promote_synthetic(handle);
        let cached = |ramp: &Arc<[u8]>, rows: &Arc<[u8]>| {
            assert!(Arc::ptr_eq(&ramp_image(handle, || panic!("expected cache hit")).unwrap(), ramp));
            assert!(Arc::ptr_eq(&row_memory_with(handle, 4, || panic!("expected cache hit")).unwrap(), rows));
        };
        let ramp = ramp_image(handle, || Some(Arc::from([5; 4]))).unwrap();
        let rows = row_memory_with(handle, 4, || Some(vec![6; 4])).unwrap();
        // No idle read between the first release and the next promotion.
        promote();
        object_gone(handle);
        promote();
        cached(&ramp, &rows);
        object_gone(handle);
        let fresh_ramp = ramp_image(handle, || Some(Arc::from([7; 4]))).unwrap();
        assert_eq!(&*fresh_ramp, &[7; 4]);
        let fresh_rows = row_memory_with(handle, 4, || Some(vec![8; 4])).unwrap();
        assert_eq!(&*fresh_rows, &[8; 4]);
        cached(&fresh_ramp, &fresh_rows);

        promote();
        promote();
        cached(&fresh_ramp, &fresh_rows);
        object_gone(handle);
        cached(&fresh_ramp, &fresh_rows);
        object_gone(handle);
        assert_ramp_rebuilt(handle);
        assert_rows_rebuilt(handle);

        // Only the epoch distinguishes a completed promotion from an idle handle.
        let cycle = || {
            promote();
            object_gone(handle);
        };
        cycle();
        let stale = ramp_image(handle, || {
            cycle();
            Some(ramp.clone())
        })
        .unwrap();
        assert!(Arc::ptr_eq(&stale, &ramp));
        assert_ramp_rebuilt(handle);
        let stale = row_memory_with(handle, 4, || {
            cycle();
            Some(vec![9; 4])
        })
        .unwrap();
        assert_eq!(&*stale, &[9; 4]);
        assert_rows_rebuilt(handle);
        field_names(handle, false);
    }

    #[test]
    #[ignore = "requires a D3D12 host"]
    fn incomplete_loaded_arrays_keep_their_prefix_and_never_show() {
        const NAME: &str = "incomplete_loaded_arrays_keep_their_prefix_and_never_show";
        crate::host::alone_in_process::alone(module_path!(), NAME, &[], || {
            assert!(crate::host::host().is_some());
            let desc = [3, 0, 0, 0, 53, 0, 32, 3 | (2 << 16), 28, 1, 0, 0, 0, 0];
            let shape = crate::texevents::handle_shape(&desc, 0).unwrap();
            let layout = shape.layout();
            let tiled = vec![7u8; layout.size as usize];
            let check = |size| {
                let handle = hand_out_loaded(&Loaded {
                    texture: 0x1001, desc, memory: tiled.as_ptr() as usize, size, row_prefix_len: 16,
                });
                field_names(handle, true);
                assert_eq!(&*row_memory(handle, 16).unwrap(), &tiled[..16]);
                assert!(level_image(handle, 0).is_none());
                assert!(take().is_empty(), "neither a partial upload nor Shows");
                assert!(level_image(handle, 0).is_none());
                assert!(matches!(object_asked(handle, &desc, 6), AtHandle::Bare));
                field_names(handle, false);
                assert!(is_loaded(handle));
                object_gone(handle);
                assert!(!is_loaded(handle));
            };
            crate::texevents::fail_next_upload_for_test(|| check(layout.size));
            check(2 * layout.slice_size);
        });
    }

    #[test]
    #[ignore = "requires a D3D12 host"]
    fn promoted_objects_keep_snapshots_until_last_release() {
        const LAYOUT_SHADER_RESOURCE: u32 = 6;
        const LAYOUT_COPY_DEST: u32 = 8;
        assert!(crate::host::host().is_some());
        let desc = [3, 0, 0, 0, 4, 0, 4, 1 | (1 << 16), 28, 1, 0, 0, 0, 0];
        let shape = crate::texevents::handle_shape(&desc, 0).unwrap();
        let layout = shape.layout();
        let pixels: Vec<u8> = (0..4 * 4 * 4).map(|i| (i * 5 + 3) as u8).collect();
        let mut tiled = vec![0; layout.size as usize];
        layout.tile(&mut tiled, 0, 0, &pixels, 16, pixels.len()).unwrap();
        let handle = hand_out_loaded(&Loaded {
            texture: 0x1001,
            desc,
            memory: tiled.as_ptr() as usize,
            size: layout.size,
            row_prefix_len: 16,
        });
        field_names(handle, true);

        assert_eq!(&*row_memory(handle, 16).unwrap(), &tiled[..16]);
        // Request more than the placement prefix to populate both sources.
        let mut rows = row_memory(handle, 32).unwrap();
        let mut ramp: Arc<[u8]> = Arc::from([1, 2, 3, 4]);
        ramp_image(handle, || Some(ramp.clone())).unwrap();
        for layout in [LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_DEST] {
            for _ in 0..2 {
                assert!(matches!(object_asked(handle, &desc, layout), AtHandle::Loaded(..)));
            }
            assert!(placed_row_prefix(handle, 16).is_none());
            for _ in 0..2 {
                assert!(Arc::ptr_eq(&ramp_image(handle, || panic!("expected cache hit")).unwrap(), &ramp));
                assert!(Arc::ptr_eq(&row_memory(handle, 32).unwrap(), &rows));
                object_gone(handle);
            }
            let fresh: Arc<[u8]> = Arc::from([layout as u8; 4]);
            ramp = ramp_image(handle, || Some(fresh.clone())).unwrap();
            assert!(Arc::ptr_eq(&ramp, &fresh));
            assert!(Arc::ptr_eq(&ramp_image(handle, || panic!("expected cache hit")).unwrap(), &fresh));
            let rebuilt = row_memory(handle, 32).unwrap();
            assert!(!Arc::ptr_eq(&rows, &rebuilt));
            assert_eq!(&*rebuilt, &tiled[..32]);
            assert!(Arc::ptr_eq(&row_memory(handle, 32).unwrap(), &rebuilt));
            rows = rebuilt;
        }

        // Force a complete promotion between each reader's lookup and
        // publication, with no scheduler or GPU timing dependency.
        let promote = || {
            assert!(matches!(object_asked(handle, &desc, LAYOUT_SHADER_RESOURCE), AtHandle::Loaded(..)));
            object_gone(handle);
        };
        promote();
        let stale = ramp_image(handle, || {
            promote();
            Some(ramp.clone())
        })
        .unwrap();
        assert!(Arc::ptr_eq(&stale, &ramp));
        assert_ramp_rebuilt(handle);
        let stale = row_memory_with(handle, 32, || {
            promote();
            Some(vec![0xff; 32])
        })
        .unwrap();
        assert_eq!(&*stale, &[0xff; 32]);
        assert_eq!(&*row_memory(handle, 32).unwrap(), &tiled[..32]);
        field_names(handle, false);
    }
}

/// At the end of a place on this thread (`crate::streamed::placed`, with
/// the place's chunks, title addresses and bytes): the 4 KiB pages of the
/// streaming arena that lie wholly inside the ranges of the loaded
/// textures handed out on this thread since its last place, ranges that
/// touch taken as one, sorted and apart. A range is taken only while its
/// handle lives and when it lies inside one of the chunks and the arena;
/// the thread's notes go here whatever they were.
pub(crate) fn placed_pages(chunks: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let notes = NOTES.with(|n| std::mem::take(&mut *n.borrow_mut()));
    if notes.is_empty() {
        return Vec::new();
    }
    // Consume each handle into its liveness snapshot in the same-sized
    // note buffer. Keep arena and chunk checks outside the handles lock.
    let checked: Vec<_> = with_mips(|m| {
        notes.into_iter().map(|(h, at, len)| {
            (record(m, h).is_ok_and(|r| r.loaded.is_some()), at, len)
        }).collect()
    });
    let mut ranges = Vec::with_capacity(checked.len());
    for (live, at, len) in checked {
        if !crate::pager::in_arena(at, len.max(1)) {
            add(OUTSIDE_ARENA, 1);
            add(OUTSIDE_BYTES, len as u64);
            continue;
        }
        if !live || !chunks.iter().any(|&(c, n)| at >= c && at + len <= c + n) {
            add(NOTES_UNUSED, 1);
            continue;
        }
        ranges.push((at, at + len));
    }
    add(SHARED_BYTES, whole_placed_pages(&mut ranges) as u64);
    ranges
}

/// Join before rounding so adjacent textures can cover a page together.
/// Return the bytes left on shared pages, counting overlaps only once.
fn whole_placed_pages(ranges: &mut Vec<(usize, usize)>) -> usize {
    const SMALL: usize = 4096;
    ranges.sort_unstable();
    ranges.dedup_by(|next, prev| {
        if next.0 > prev.1 {
            return false;
        }
        prev.1 = prev.1.max(next.1);
        true
    });
    let mut shared = 0;
    ranges.retain_mut(|(a, b)| {
        let noted = *b - *a;
        let Some(start) = a.checked_next_multiple_of(SMALL) else {
            shared += noted;
            return false;
        };
        *a = start;
        *b = *b / SMALL * SMALL;
        shared += noted - b.saturating_sub(*a);
        *a < *b
    });
    shared
}

#[cfg(test)]
mod placed_page_tests {
    use super::whole_placed_pages;

    #[test]
    fn adjacent_textures_cover_whole_pages_but_a_one_byte_gap_keeps_a_page_live() {
        let mut spans = vec![
            (8194, 12288), (3000, 8193), (0, 100), (16384, 20480),
            (100, 3000), (500, 550), (3000, 8193), (20480, 20480),
        ];
        let original = spans.as_ptr();
        assert_eq!(whole_placed_pages(&mut spans), 4095);
        assert_eq!(spans, [(0, 8192), (16384, 20480)]);
        assert_eq!(spans.as_ptr(), original);
    }

    #[test]
    fn partial_tail_cannot_round_past_the_address_space() {
        let mut spans = vec![(usize::MAX - 2, usize::MAX), (1, 4096)];
        assert_eq!(whole_placed_pages(&mut spans), 4097);
        assert!(spans.is_empty());
        assert_eq!(whole_placed_pages(&mut spans), 0);
    }

    /// cargo test -p xiaohu-gpu --lib placed_page_cost -- --ignored --nocapture
    #[test]
    #[ignore = "CPU microbenchmark"]
    fn placed_page_cost() {
        for stride in [2048, 8192] {
            let input: Vec<_> = (0..2048).rev().map(|i| (i * stride, i * stride + 4096)).collect();
            let mut cases = vec![input; 128];
            let start = std::time::Instant::now();
            for spans in &mut cases {
                std::hint::black_box(whole_placed_pages(spans));
            }
            eprintln!("128 batches stride={stride} {:?}", start.elapsed());
            std::hint::black_box(cases);
        }
    }
}

/// Bytes of loaded textures' pages given up since the start ([`given_up`]),
/// in every build.
static GIVEN_UP: AtomicU64 = AtomicU64::new(0);

/// The pages [`placed_pages`] gave were given up to the system: `discarded`
/// bytes by `DiscardVirtualMemory`, `reset` by `MEM_RESET`, `refused` by
/// neither (said once).
pub(crate) fn given_up(discarded: u64, reset: u64, refused: u64) {
    GIVEN_UP.fetch_add(discarded + reset, Relaxed);
    add(DISCARDED_BYTES, discarded);
    add(RESET_BYTES, reset);
    if refused > 0 {
        premise(NOT_GIVEN, || format!("{refused:#x} bytes of loaded textures' pages the system would not take back"));
    }
}

/// [`GIVEN_UP`].
pub(crate) fn given_up_bytes() -> u64 {
    GIVEN_UP.load(Relaxed)
}

/// The premises ([`premise`]): a handle not known (not of a handle's
/// shape, or never handed out); used after its release; a view or object
/// of another description than the handle's; bytes landing past a
/// buffer, at a handle, or twice in a buffer (requests that overlap); a
/// buffer never completed; a level's place in the layout disagreeing with a read
/// or a loaded texture's bytes; a read or issue with no change open; a
/// handle of one kind used as the other; an object at a loaded handle in a
/// layout that writes; a loaded handle's object mapped; a texture view or
/// object in the streaming arena; a CPU reader's texture with an object; a
/// level not read back; pages the system would not take back; of the kept
/// textures (module comment): a mip texture with no name; a name found
/// with another description; a read of a change answered from the store; a
/// piece detiled again that differs from what filled the found texture; no
/// budget reported for the card.
const UNKNOWN: usize = 0;
const STALE: usize = 1;
const OTHER_DESC: usize = 2;
const OUTSIDE: usize = 3;
const UNLANDED: usize = 4;
const PLACE: usize = 5;
const NO_CHANGE: usize = 6;
const OTHER_KIND: usize = 7;
const LAYOUT: usize = 8;
const MAPPED: usize = 9;
const ARENA: usize = 10;
const READ_OBJECT: usize = 11;
const NOT_READ: usize = 12;
const NOT_GIVEN: usize = 13;
const KEPT_UNNAMED: usize = 14;
const KEPT_OTHER_DESC: usize = 15;
const KEPT_READ: usize = 16;
const KEPT_DIFFERENT: usize = 17;
const KEPT_NO_BUDGET: usize = 18;
const PREMISES: usize = 19;
const PREMISE_NAMES: [&str; PREMISES] = [
    "a handle not known",
    "a handle used after its release",
    "a view or an object of another description than the handle's",
    "bytes landing past a transient buffer, at a handle, or twice in a buffer",
    "a buffer never completed (a view of levels whose reads have not landed, a release with reads to land, a failed read)",
    "a level's place in the layout disagreeing with a read's or a loaded texture's bytes or size",
    "a read or an issue with no change open",
    "a handle of one kind used as the other (a mip handle's call with a loaded handle, or the reverse)",
    "a resource object at a loaded handle asked for in a layout that writes",
    "a loaded handle's resource object mapped",
    "a texture view or object in a resource's chunk of the streaming arena (must be none: loaded textures are at their handles)",
    "a CPU reader's loaded texture with a resource object (its state is the title's lists')",
    "a loaded texture's level not read back",
    "loaded textures' pages the system would not take back",
    "a mip texture with no name (no file record for its texinfo, or the texinfo before its file's table): never kept",
    "a name found in the store with another description than the change's (the name does not name one texture)",
    "a read made for a change answered from the store",
    "a piece of a found texture detiled again differs from what filled it (XIAOHU_KEPT_CHECK; expected 0)",
    "no budget reported for the card's memory (nothing is kept)",
];
/// Since the start, in every build.
static WRONG: [AtomicU64; PREMISES] = [const { AtomicU64::new(0) }; PREMISES];

/// A premise of the design found wrong: counted, said once per kind (with
/// `what`), in every build.
fn premise(kind: usize, what: impl FnOnce() -> String) {
    if WRONG[kind].fetch_add(1, Relaxed) == 0 {
        tracing::warn!(
            "mip handles: a premise is wrong: {}: {} (said once; counted in the line \"mip handles: premises\")",
            PREMISE_NAMES[kind],
            what()
        );
    }
}

// Per-frame counts (diagnostics builds).
const HANDED_WHOLE: usize = 0;
const HANDED_IN_PLACE: usize = 1;
const GROWN: usize = 2;
const SHRUNK: usize = 3;
const RELEASED: usize = 4;
const READS: usize = 5;
const READ_BYTES: usize = 6;
const DETILED_BYTES: usize = 7;
#[cfg(feature = "diagnostics")]
const CARD_COPIES: usize = 8;
#[cfg(feature = "diagnostics")]
const CARD_BYTES: usize = 9;
const VIEWS: usize = 10;
const VIEWS_DEVICE: usize = 11;
const EXCHANGED: usize = 12;
const SLOTS_REMADE: usize = 13;
const OBJECTS_ASKED: usize = 14;
const NO_UPLOAD: usize = 15;
const NOT_DETILED: usize = 16;
const LOADED_HANDED: usize = 17;
const LOADED_RELEASED: usize = 18;
const LOADED_BYTES: usize = 19;
const UNNAMED: usize = 20;
const OBJECTS_MADE: usize = 21;
const IMAGES_UPLOAD: usize = 22;
const IMAGES_CARD: usize = 23;
const WAIT_US: usize = 24;
const DISCARDED_BYTES: usize = 25;
const RESET_BYTES: usize = 26;
const SHARED_BYTES: usize = 27;
const OUTSIDE_ARENA: usize = 28;
const OUTSIDE_BYTES: usize = 29;
const NOTES_UNUSED: usize = 30;
const FROM_SHOWN: usize = 31;
const FROM_KEPT: usize = 32;
const NOT_FOUND: usize = 33;
const READS_SAVED: usize = 34;
const READ_BYTES_SAVED: usize = 35;
const KEPT_ENTERED: usize = 36;
const DROPPED: usize = 37;
const DROPPED_BYTES: usize = 38;
const SUPERSEDED: usize = 39;
const NOT_INDEXED: usize = 40;
const CHECK_COMPARED: usize = 41;
const CHECK_DIFFERENT: usize = 42;
const CHECK_UNCOMPARED: usize = 43;
const COARSER_RETIRED: usize = 44;
const COUNTS: usize = 45;

static FRAME: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

#[inline]
fn add(i: usize, n: u64) {
    #[cfg(feature = "diagnostics")]
    FRAME[i].fetch_add(n, Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (i, n, &FRAME);
}

/// Whether `landed` should request the host texture on the storage landing
/// thread right after detiling (`XIAOHU_TEX_AHEAD` / `VICTORY_TEX_AHEAD`,
/// default ON): only when enabled and detiling produced a real upload.
fn should_tex_ahead(switch_on: bool, has_upload: bool) -> bool {
    switch_on && has_upload
}

static MIPS_MADE_LANDING: AtomicU64 = AtomicU64::new(0);
static MIPS_MADE_COMPLETE: AtomicU64 = AtomicU64::new(0);
static MIPS_MADE_SUBMIT_MIP: AtomicU64 = AtomicU64::new(0);
static MIPS_MADE_SUBMIT_LOADED: AtomicU64 = AtomicU64::new(0);
static LOADED_PLACEMENT_STATS: crate::latency::LatencyStats = crate::latency::LatencyStats::new();
static MIPS_LANDING_ALLOC_STATS: crate::latency::LatencyStats = crate::latency::LatencyStats::new();
static MIPS_DRAIN_STATS: crate::latency::LatencyStats = crate::latency::LatencyStats::new();

static MIPS_LANDING_NS: AtomicU64 = AtomicU64::new(0);
/// Longest texture-landing allocation since the last present that saw a landing
/// (`crate::hitch_light`). Updated before [`MIPS_MADE_LANDING`] so any present
/// observing a landing count delta sees its duration.
static MIPS_LANDING_FRAME_MAX_NS: AtomicU64 = AtomicU64::new(0);

/// The textures made for streamed levels since the start, on every side, and
/// the time the storage readers took to make theirs (`crate::loadwatch`).
pub(crate) fn made_so_far() -> (u64, u64) {
    let sides = [&MIPS_MADE_LANDING, &MIPS_MADE_COMPLETE, &MIPS_MADE_SUBMIT_MIP, &MIPS_MADE_SUBMIT_LOADED];
    (sides.iter().map(|n| n.load(Relaxed)).sum(), MIPS_LANDING_NS.load(Relaxed))
}

/// Texture landings made on storage threads since the start (`crate::hitch_light`).
pub(crate) fn landings_so_far() -> u64 {
    MIPS_MADE_LANDING.load(Relaxed)
}

/// Textures made on storage threads since the start, the time those threads
/// took to make them, and the time submissions took to send what landed, both
/// in microseconds (`crate::long_frames`).
pub(crate) fn streamed_so_far() -> (u64, u64, u64) {
    (MIPS_MADE_LANDING.load(Relaxed), MIPS_LANDING_NS.load(Relaxed) / 1_000, MIPS_DRAIN_STATS.sum_ns() / 1_000)
}

/// Takes and clears the longest texture-landing allocation duration in
/// nanoseconds since the last call (called only on frames where
/// [`landings_so_far`] moved).
pub(crate) fn take_landing_frame_max_ns() -> u64 {
    MIPS_LANDING_FRAME_MAX_NS.swap(0, Relaxed)
}

fn note_landing_made(ns: u64) {
    if ns > MIPS_LANDING_FRAME_MAX_NS.load(Relaxed) {
        MIPS_LANDING_FRAME_MAX_NS.fetch_max(ns, Relaxed);
    }
    MIPS_MADE_LANDING.fetch_add(1, Relaxed);
    MIPS_LANDING_NS.fetch_add(ns, Relaxed);
    MIPS_LANDING_ALLOC_STATS.record_ns(ns);
}

/// Counts a host texture created during `Host::mips_send` on the submit thread.
pub(crate) fn note_submit_made(loaded: bool) {
    if loaded {
        MIPS_MADE_SUBMIT_LOADED.fetch_add(1, Relaxed);
    } else {
        MIPS_MADE_SUBMIT_MIP.fetch_add(1, Relaxed);
    }
}

/// Records the duration of a non-empty `Host::mips_send` drain on the submit thread.
pub(crate) fn note_drain_time(ns: u64) {
    MIPS_DRAIN_STATS.record_ns(ns);
}

/// Logs one summary line for `XIAOHU_TEX_AHEAD`: texture creations on each
/// side (landing thread, completion path, submit thread) and `mips_send` drain
/// latency (mean, p99, longest).
pub(crate) fn tex_ahead_summary_line(at_exit: bool) {
    let on = crate::perf_flags::tex_ahead();
    let handles_ahead_on = crate::perf_flags::mip_handles_ahead();
    let landing = MIPS_MADE_LANDING.load(Relaxed);
    let complete = MIPS_MADE_COMPLETE.load(Relaxed);
    let submit_mip = MIPS_MADE_SUBMIT_MIP.load(Relaxed);
    let submit_loaded = MIPS_MADE_SUBMIT_LOADED.load(Relaxed);
    let made_ahead = crate::texevents::made_ahead_count();
    let ahead_no_place_n = ahead_no_place();
    let ahead_no_memory = crate::texevents::ahead_failed();
    let drain_n = MIPS_DRAIN_STATS.count();
    if !at_exit
        && !on
        && !handles_ahead_on
        && landing == 0
        && complete == 0
        && submit_mip == 0
        && submit_loaded == 0
        && made_ahead == 0
        && ahead_no_place_n == 0
        && ahead_no_memory == 0
        && drain_n == 0
    {
        return;
    }
    let drain = MIPS_DRAIN_STATS.snapshot();
    let landing_alloc = MIPS_LANDING_ALLOC_STATS.snapshot();
    let placement = LOADED_PLACEMENT_STATS.snapshot();
    let tag = if at_exit { "exit" } else { "periodic" };
    tracing::info!(
        when = tag,
        enabled = on,
        made_landing = landing,
        made_loaded_placement = placement.count,
        loaded_placement_p99_us = format_args!("{:.1}", placement.p99_us),
        loaded_placement_max_us = format_args!("{:.1}", placement.max_us),
        made_complete = complete,
        made_submit_mip = submit_mip,
        made_submit_loaded = submit_loaded,
        made_submit_total = submit_mip + submit_loaded,
        landing_alloc_mean_us = format_args!("{:.1}", landing_alloc.mean_us),
        landing_alloc_p99_us = format_args!("{:.1}", landing_alloc.p99_us),
        landing_alloc_max_us = format_args!("{:.1}", landing_alloc.max_us),
        drain_calls = drain.count,
        drain_mean_us = format_args!("{:.1}", drain.mean_us),
        drain_p99_us = format_args!("{:.1}", drain.p99_us),
        drain_max_us = format_args!("{:.1}", drain.max_us),
        handles_ahead = handles_ahead_on,
        made_handles_ahead = made_ahead,
        handles_ahead_no_place = ahead_no_place_n,
        handles_ahead_no_memory = ahead_no_memory,
        "mips tex-ahead summary (XIAOHU_TEX_AHEAD)"
    );
}

/// The drain made `n` slots showing a handle again (`Host::texture_send`).
pub(crate) fn remade(n: u64) {
    add(SLOTS_REMADE, n);
}

fn ahead_skips_line(skips: AheadSkips) -> Option<String> {
    if !skips.any() {
        return None;
    }
    Some(format!(
        "mip handles: mip-ahead skipped since the last line: {} jobs for critical commit pressure \
         ({} before enqueue, {} on worker), {} dropped, {} already settled",
        skips.critical_total(),
        skips.critical_enqueue,
        skips.critical_worker,
        skips.dropped,
        skips.settled,
    ))
}

/// The periodic line, beside the allocator's (`crate::host`): in a
/// diagnostics build the handles' counts per frame and worker mip-ahead skips;
/// in every build critical-pressure mip-ahead skips and the premises found
/// wrong since the start, when one of the counts moved since the line last said them.
pub(crate) fn line(frames: f64) {
    crate::perf_flags::maybe_log_stream_fast_summary();
    let ahead_skips = AHEAD_SKIPS.take();
    #[cfg(feature = "diagnostics")]
    {
        let c: [f64; COUNTS] = std::array::from_fn(|i| FRAME[i].swap(0, Relaxed) as f64 / frames);
        let mb = |i: usize| c[i] / 1e6;
        if c.iter().any(|&n| n > 0.0) {
            let (live, buffers) = with_mips(|m| (m.slots.iter().filter(|s| s.record.is_some()).count(), m.buffers.len()));
            tracing::debug!(
                "mip handles per frame: handed out {:.2} whole, {:.2} in place; level sets grown {:.2}, shrunk {:.2}; \
                 released {:.2}; reads into transient buffers {:.2}, {:.2} MB; detiled {:.2} MB (reads with no upload \
                 memory {:.2}, slices not detiled {:.2}); card copies {:.1} subresources, {:.2} MB; views of handles \
                 {:.1}, through device 0x230 {:.2}; textures exchanged {:.2}, slots made again {:.1}; resource \
                 objects asked for at a handle {:.2}; now {live} handles, {buffers} buffers waiting for bytes",
                c[HANDED_WHOLE],
                c[HANDED_IN_PLACE],
                c[GROWN],
                c[SHRUNK],
                c[RELEASED],
                c[READS],
                mb(READ_BYTES),
                mb(DETILED_BYTES),
                c[NO_UPLOAD],
                c[NOT_DETILED],
                c[CARD_COPIES],
                mb(CARD_BYTES),
                c[VIEWS],
                c[VIEWS_DEVICE],
                c[EXCHANGED],
                c[SLOTS_REMADE],
                c[OBJECTS_ASKED],
            );
            let images = c[IMAGES_CARD].max(f64::MIN_POSITIVE);
            tracing::debug!(
                "loaded handles per frame: handed out {:.2}, released {:.2} ({:.2} named by nothing when made); detiled at the place {:.2} MB; resource objects made at a handle {:.2}; level images from upload memory {:.2}, read back from the card {:.2} (waited {:.3} ms each); pages given up {:.3} MB (discarded {:.3}, reset {:.3}); texture bytes on shared pages {:.3} MB; textures outside the arena {:.2} ({:.3} MB); noted textures not taken (released, or outside the place's chunks) {:.2}",
                c[LOADED_HANDED],
                c[LOADED_RELEASED],
                c[UNNAMED],
                mb(LOADED_BYTES),
                c[OBJECTS_MADE],
                c[IMAGES_UPLOAD],
                c[IMAGES_CARD],
                c[WAIT_US] / 1e3 / images,
                mb(DISCARDED_BYTES) + mb(RESET_BYTES),
                mb(DISCARDED_BYTES),
                mb(RESET_BYTES),
                mb(SHARED_BYTES),
                c[OUTSIDE_ARENA],
                mb(OUTSIDE_BYTES),
                c[NOTES_UNUSED],
            );
        }
        let (kept, kept_bytes, stored) = with_mips(|m| (m.store.kept.len(), m.store.kept_bytes, m.store.by_name.len()));
        let found = [FROM_SHOWN, FROM_KEPT, NOT_FOUND, KEPT_ENTERED, DROPPED, CHECK_COMPARED, CHECK_UNCOMPARED];
        if kept > 0 || found.iter().any(|&i| c[i] > 0.0) {
            let card = crate::cardmem::figures().map_or("not reported".to_owned(), |f| {
                let heaps = crate::texheap::bytes().map_or(String::new(), |[heaps, taken]| {
                    format!(
                        "; the host textures' heaps: {} MB, {} MB of them free ({} MB asked free by the budget now)",
                        heaps >> 20,
                        heaps.saturating_sub(taken) >> 20,
                        (f.used + f.reserve()).saturating_sub(f.target()) >> 20
                    )
                });
                format!(
                    "{} MB in use against a target of {} MB (a budget of {} MB, the reserve {} MB){heaps}",
                    f.used >> 20,
                    f.target() >> 20,
                    f.budget >> 20,
                    f.reserve() >> 20
                )
            });
            tracing::debug!(
                "kept mip textures per frame: changes answered from a shown texture {:.2}, from a kept one {:.2}, not \
                 found {:.2}; reads not made {:.2}, {:.2} MB; textures kept {:.2}, dropped for the limit {:.2} ({:.2} \
                 MB), kept ones replaced by a new texture of their name {:.2}, coarser kept ones retired for a finer set of \
                 their source {:.2}, new textures of a name shown elsewhere \
                 (not indexed) {:.2}; the check: pieces compared {:.1}, different {:.2} (expected 0), with nothing to \
                 compare {:.1}; now {kept} kept textures, {:.1} MB, {} shown; the card: {card}",
                c[FROM_SHOWN],
                c[FROM_KEPT],
                c[NOT_FOUND],
                c[READS_SAVED],
                mb(READ_BYTES_SAVED),
                c[KEPT_ENTERED],
                c[DROPPED],
                mb(DROPPED_BYTES),
                c[SUPERSEDED],
                c[COARSER_RETIRED],
                c[NOT_INDEXED],
                c[CHECK_COMPARED],
                c[CHECK_DIFFERENT],
                c[CHECK_UNCOMPARED],
                kept_bytes as f64 / 1e6,
                stored - kept,
            );
        }
        if ahead_skips.critical_total() == 0
            && let Some(skip_line) = ahead_skips_line(ahead_skips)
        {
            tracing::debug!("{skip_line}");
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = frames;
    if ahead_skips.critical_total() > 0
        && let Some(skip_line) = ahead_skips_line(ahead_skips)
    {
        tracing::info!("{skip_line}");
    }
    // Said when a count moved since the line last said them: the counts
    // only rise, so their sum tells.
    static SAID: AtomicU64 = AtomicU64::new(0);
    let wrong: [u64; PREMISES] = std::array::from_fn(|i| WRONG[i].load(Relaxed));
    let sum: u64 = wrong.iter().sum();
    if sum != SAID.swap(sum, Relaxed) {
        let all: Vec<String> =
            wrong.iter().zip(PREMISE_NAMES).filter(|(n, _)| **n > 0).map(|(n, name)| format!("{name} {n}")).collect();
        tracing::warn!("mip handles: premises found wrong since the start (each said once): {}", all.join("; "));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_slice_bytes_matches_flattened_order() {
        for slices in [
            BTreeMap::new(),
            BTreeMap::from([(0, vec![7; 513])]),
            BTreeMap::from([(2, vec![9; 17]), (0, vec![2; 511]), (1, vec![])]),
        ] {
            let expected: Vec<_> = slices.values().flatten().copied().collect();
            assert_eq!(shared_slice_bytes(slices).unwrap().as_ref(), expected.as_slice());
        }
    }

    fn sample_range(content: Option<Content>, texinfo: usize) -> Range {
        Range {
            kind: Kind::Whole,
            texinfo,
            class: 0,
            desc: [0; 14],
            first: 0,
            size: 0,
            cpu_read: false,
            shifted: false,
            content,
        }
    }

    #[test]
    fn mip_identity_prefers_content_then_texinfo() {
        let with_both = sample_range(Some(Content { path: 0x1234, index: 7 }), 0xdead_beef);
        assert_eq!(MipIdentity::of_range(&with_both), Some(MipIdentity::Content(0x1234, 7)));

        let texinfo_only = sample_range(None, 0xdead_beef);
        assert_eq!(MipIdentity::of_range(&texinfo_only), Some(MipIdentity::Texinfo(0xdead_beef)));

        let neither = sample_range(None, 0);
        assert_eq!(MipIdentity::of_range(&neither), None);
    }

    #[test]
    fn kept_bytes_and_emergency_trim_caps_scale() {
        const GIB: u64 = 1 << 30;
        assert_eq!(kept_bytes_cap_for(16 * GIB), 512 << 20);
        assert_eq!(kept_bytes_cap_for(32 * GIB), 1024 << 20);
        assert_eq!(kept_bytes_cap_for(64 * GIB), 2048 << 20);
        assert_eq!(kept_bytes_cap_for(0), 1024 << 20);

        assert_eq!(resolve_kept_bytes_cap(None, 32 * GIB), (1024 << 20, false));
        assert_eq!(resolve_kept_bytes_cap(Some("0"), 32 * GIB), (u64::MAX, true));
        assert_eq!(resolve_kept_bytes_cap(Some("4096"), 32 * GIB), (4096 << 20, true));
        assert_eq!(resolve_kept_bytes_cap(Some("bad"), 16 * GIB), (512 << 20, false));

        assert_eq!(emergency_trim_cap_for(8 * GIB), 96);
        assert_eq!(emergency_trim_cap_for(10 * GIB), 96);
        assert_eq!(emergency_trim_cap_for(12 * GIB), 128);
        assert_eq!(emergency_trim_cap_for(24 * GIB), 128);

        // 12 GB Series X profile caps kept mip cache at 256 MiB unless explicitly overridden.
        assert_eq!(resolve_kept_bytes_cap_for_profile(None, 32 * GIB, false), (1024 << 20, false));
        assert_eq!(resolve_kept_bytes_cap_for_profile(None, 32 * GIB, true), (256 << 20, false));
        assert_eq!(resolve_kept_bytes_cap_for_profile(Some("512"), 32 * GIB, true), (512 << 20, true));
        assert_eq!(resolve_kept_bytes_cap_for_profile(Some("0"), 32 * GIB, true), (u64::MAX, true));
    }

    #[test]
    fn with_no_card_budget_only_an_explicit_limit_keeps_anything() {
        const GIB: u64 = 1 << 30;
        let (default_cap, default_override) = resolve_kept_bytes_cap(None, 32 * GIB);
        assert_eq!(kept_limit_for_budget(true, default_cap, default_override), 1024 << 20);
        assert_eq!(kept_limit_for_budget(false, default_cap, default_override), 0);

        let (explicit_cap, explicit_override) = resolve_kept_bytes_cap(Some("256"), 32 * GIB);
        assert_eq!(kept_limit_for_budget(false, explicit_cap, explicit_override), 256 << 20);
        assert_eq!(kept_limit_for_budget(true, explicit_cap, explicit_override), 256 << 20);

        // `0` disables the cap only when DXGI card budget trimming is available.
        let (unlim_cap, unlim_override) = resolve_kept_bytes_cap(Some("0"), 32 * GIB);
        assert_eq!(kept_limit_for_budget(true, unlim_cap, unlim_override), u64::MAX);
        assert_eq!(kept_limit_for_budget(false, unlim_cap, unlim_override), 0);

        let zero_budget = crate::cardmem::Figures { budget: 0, system: 0, used: 4 * GIB };
        let valid_budget = crate::cardmem::Figures { budget: 8 * GIB, system: 8 * GIB, used: 4 * GIB };
        assert!(usable_card_figures(None).is_none());
        assert!(usable_card_figures(Some(zero_budget)).is_none());
        assert_eq!(usable_card_figures(Some(valid_budget)).map(|f| f.budget), Some(8 * GIB));
    }

    #[test]
    fn only_a_change_with_open_reads_has_its_texture_made_early() {
        assert!(makes_early(true, 1, false, false));
        assert!(!makes_early(false, 1, false, false), "switched off");
        assert!(!makes_early(true, 0, false, false), "nothing to wait for: its completion makes it");
        assert!(!makes_early(true, 1, true, false), "the store's texture");
        assert!(!makes_early(true, 1, false, true), "made already");
    }

    #[test]
    fn should_tex_ahead_requires_switch_and_real_upload() {
        assert!(should_tex_ahead(true, true));
        assert!(!should_tex_ahead(false, true));
        assert!(!should_tex_ahead(true, false));
        assert!(!should_tex_ahead(false, false));
    }

    #[test]
    fn copy_linear_2d_to_upload_matches_detile_padded_and_tight() {
        use xiaohu_formats::texture::{Desc, Dimension, Layout, Swizzle};
        for &(w, h, bpe, block, swizzle) in &[
            (256u32, 256u32, 4u32, 1u32, Swizzle::SW_64KB_S),
            (300, 180, 4, 1, Swizzle::SW_64KB_S),
            (512, 512, 16, 4, Swizzle::SW_64KB_S),
        ] {
            let layout = Layout::new(&Desc {
                dimension: Dimension::Tex2d,
                width: w,
                height: h,
                depth: 1,
                mips: 1,
                element_bytes: bpe,
                block,
                samples: 1,
                swizzle,
            })
            .unwrap();
            let tiled: Vec<u8> = (0..layout.size as usize)
                .map(|i| ((i.wrapping_mul(37) ^ (i >> 3)) & 0xff) as u8)
                .collect();
            let m = &layout.mips[0];
            let row_bytes = m.width as usize * bpe as usize;
            let pitch = row_bytes.next_multiple_of(256);
            let rows = m.height as usize;

            let mut want = vec![0xAAu8; pitch * rows];
            layout.detile(&tiled, 0, 0, &mut want, pitch, pitch * rows).unwrap();

            let mut image = vec![0u8; row_bytes * rows];
            let image_len = image.len();
            layout.detile(&tiled, 0, 0, &mut image, row_bytes, image_len).unwrap();
            let mut got = vec![0xAAu8; pitch * rows];
            // SAFETY: `got` holds `pitch * rows` bytes.
            unsafe { copy_linear_2d_to_upload(got.as_mut_ptr(), pitch, &image, rows, row_bytes) };
            assert_eq!(got, want);
        }
    }
}

#[cfg(test)]
mod make_ahead_tests {
    use std::cell::Cell;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use std::sync::{Arc, Weak};

    use crate::commit_pressure::CommitPressure;

    use super::{
        AheadEnqueue, AheadSkip, AheadSkipCounters, ahead_skips_line, enqueue_ahead, make_ahead_of,
        record_ahead_enqueue,
    };

    #[test]
    fn makes_a_live_unsettled_texture_once() {
        let live = Arc::new(5u32);
        let made = Cell::new(Vec::new());
        let ran = make_ahead_of(Arc::downgrade(&live), CommitPressure::Normal, |_| false, |v| made.set(vec![*v]));
        assert_eq!(ran, Ok(()));
        assert_eq!(made.take(), vec![5]);

        let calls = Cell::new(0);
        assert_eq!(
            make_ahead_of(Arc::downgrade(&live), CommitPressure::Tight, |_| false, |_| calls.set(calls.get() + 1)),
            Ok(())
        );
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn skips_a_texture_let_go_or_already_settled_or_under_critical_pressure() {
        let calls = Cell::new(0);
        let skips = AheadSkipCounters::new();
        let gone = Arc::downgrade(&Arc::new(1u32));
        let err = make_ahead_of(gone, CommitPressure::Normal, |_| false, |_| calls.set(calls.get() + 1))
            .expect_err("dropped");
        assert_eq!(err, AheadSkip::Dropped);
        skips.record_worker_skip(err);

        let never: Weak<u32> = Weak::new();
        let err = make_ahead_of(never, CommitPressure::Normal, |_| false, |_| calls.set(calls.get() + 1))
            .expect_err("empty");
        assert_eq!(err, AheadSkip::Dropped);
        skips.record_worker_skip(err);

        let settled = Arc::new(2u32);
        let err = make_ahead_of(Arc::downgrade(&settled), CommitPressure::Normal, |_| true, |_| calls.set(calls.get() + 1))
            .expect_err("settled");
        assert_eq!(err, AheadSkip::Settled);
        skips.record_worker_skip(err);

        let live = Arc::new(3u32);
        let err = make_ahead_of(Arc::downgrade(&live), CommitPressure::Critical, |_| false, |_| calls.set(calls.get() + 1))
            .expect_err("critical");
        assert_eq!(err, AheadSkip::CriticalPressure);
        skips.record_worker_skip(err);
        assert_eq!(calls.get(), 0);

        let no_place = AtomicU64::new(0);
        let enq = enqueue_ahead(&live, false, CommitPressure::Critical, |_| panic!("must not push"));
        assert_eq!(enq, AheadEnqueue::CriticalPressure);
        record_ahead_enqueue(enq, &skips, Some(&no_place));
        assert_eq!(no_place.load(Relaxed), 0);

        let snap = skips.take();
        assert_eq!((snap.critical_enqueue, snap.critical_worker, snap.dropped, snap.settled), (1, 1, 2, 1));
        assert_eq!(snap.critical_total(), 2);
        assert!(ahead_skips_line(snap).is_some());
        assert_eq!(ahead_skips_line(skips.take()), None);

        assert_eq!(
            make_ahead_of(Arc::downgrade(&live), CommitPressure::Normal, |v| *v != 3, |_| calls.set(calls.get() + 1)),
            Ok(())
        );
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn a_weak_does_not_keep_the_texture_alive() {
        let strong = Arc::new(4u32);
        let weak = Arc::downgrade(&strong);
        drop(strong);
        assert_eq!(weak.strong_count(), 0);
        assert_eq!(
            make_ahead_of(weak, CommitPressure::Normal, |_| false, |_| panic!("a texture let go is never made")),
            Err(AheadSkip::Dropped)
        );
    }

    #[test]
    fn mip_handles_ahead_defaults_off() {
        assert!(!crate::perf_flags::mip_handles_ahead());
    }

    #[test]
    fn watermark_kept_limit_steps_down_gradually_under_low_reserve_and_zeroes_under_trim_pressure() {
        use super::step_watermark_kept_limit;
        const MIB: u64 = 1 << 20;
        let base = 512 * MIB;
        let mut state = None;

        // Calm: no override, exact old cap.
        assert_eq!(step_watermark_kept_limit(&mut state, 200 * MIB, base, false, false), None);
        assert_eq!(state, None);

        // Enter low_reserve with 112 MiB currently kept: steps down by 16 MiB/frame to 64 MiB floor.
        assert_eq!(step_watermark_kept_limit(&mut state, 112 * MIB, base, false, true), Some(96 * MIB));
        assert_eq!(step_watermark_kept_limit(&mut state, 96 * MIB, base, false, true), Some(80 * MIB));
        assert_eq!(step_watermark_kept_limit(&mut state, 80 * MIB, base, false, true), Some(64 * MIB));
        // Floors at 64 MiB while only low_reserve is active.
        assert_eq!(step_watermark_kept_limit(&mut state, 64 * MIB, base, false, true), Some(64 * MIB));

        // Escalate to trim_pressure: drops immediately to 0.
        assert_eq!(step_watermark_kept_limit(&mut state, 64 * MIB, base, true, true), Some(0));

        // Calm returns: clears state cleanly.
        assert_eq!(step_watermark_kept_limit(&mut state, 0, base, false, false), None);
        assert_eq!(state, None);
    }

    #[test]
    fn small_target_kept_cap_tightens_under_6gib_when_enabled() {
        use super::{kept_limit_for_budget, small_target_kept_cap, step_watermark_kept_limit};
        const MIB: u64 = 1 << 20;
        const GIB: u64 = 1 << 30;

        // Off by default or explicit XIAOHU_KEPT_CAP_MB override: no extra cap.
        assert_eq!(small_target_kept_cap(4006 * MIB, false, false), None);
        assert_eq!(small_target_kept_cap(4006 * MIB, true, true), None);

        // Targets at or above 6 GiB stay untouched.
        assert_eq!(small_target_kept_cap(6 * GIB, false, true), None);
        assert_eq!(small_target_kept_cap(7680 * MIB, false, true), None);

        // Targets under 6 GiB clamp (target / 48) into [64 MiB, 128 MiB].
        assert_eq!(small_target_kept_cap(0, false, true), Some(64 * MIB));
        assert_eq!(small_target_kept_cap(2048 * MIB, false, true), Some(64 * MIB));
        assert_eq!(small_target_kept_cap(3072 * MIB, false, true), Some(64 * MIB));
        assert_eq!(small_target_kept_cap(4006 * MIB, false, true), Some((4006 * MIB) / 48));
        assert_eq!(
            small_target_kept_cap((6 * GIB) - 1, false, true),
            Some(((6 * GIB) - 1) / 48)
        );

        // Composes with RAM-scaled cap and XIAOHU_VRAM_WATERMARKS via `.min(...)`:
        // 4800 MiB target -> 100 MiB static ceiling while calm, then low_reserve steps
        // down 16 MiB/frame to the 64 MiB floor, trim_pressure drops to 0, calm restores 100 MiB.
        let base = kept_limit_for_budget(true, 1024 * MIB, false);
        let guarded = base.min(small_target_kept_cap(4800 * MIB, false, true).unwrap());
        assert_eq!(guarded, 100 * MIB);
        let mut wm = None;
        assert_eq!(step_watermark_kept_limit(&mut wm, 100 * MIB, guarded, false, false), None);
        assert_eq!(step_watermark_kept_limit(&mut wm, 100 * MIB, guarded, false, true), Some(84 * MIB));
        assert_eq!(step_watermark_kept_limit(&mut wm, 84 * MIB, guarded, false, true), Some(68 * MIB));
        assert_eq!(step_watermark_kept_limit(&mut wm, 68 * MIB, guarded, false, true), Some(64 * MIB));
        assert_eq!(step_watermark_kept_limit(&mut wm, 64 * MIB, guarded, true, true), Some(0));
        assert_eq!(step_watermark_kept_limit(&mut wm, 0, guarded, false, false), None);
    }

    #[test]
    fn scaled_kept_limit_scales_up_with_headroom_and_never_lowers_base_cap() {
        use super::{
            HIGH_TIER_CAP, MemoryHeadroom, allows_high_tier, claim_headroom_sample, scaled_kept_limit,
        };
        const MIB: u64 = 1 << 20;
        const GIB: u64 = 1 << 30;
        let ample = Some(MemoryHeadroom {
            available_ram_bytes: 12 * GIB,
            commit_headroom_bytes: 4 * GIB,
        });
        let mid = Some(MemoryHeadroom {
            available_ram_bytes: 7 * GIB,
            commit_headroom_bytes: 300 * MIB,
        });
        let tight = Some(MemoryHeadroom {
            available_ram_bytes: 4 * GIB,
            commit_headroom_bytes: 128 * MIB,
        });

        // Hysteresis: mid stays active once entered, but does not enter from cold.
        assert!(!allows_high_tier(mid, false));
        assert!(allows_high_tier(ample, false));
        assert!(allows_high_tier(mid, true));
        assert!(!allows_high_tier(tight, true));

        // 8 GB card with 1024 MiB base cap: never lowered below 1024 MiB even when high_tier is on or off.
        assert_eq!(scaled_kept_limit(1024 * MIB, Some(7800 * MIB), ample, false, false), (1024 * MIB, true));
        assert_eq!(scaled_kept_limit(1024 * MIB, Some(7800 * MIB), tight, true, false), (1024 * MIB, false));

        // 24 GB card with 1024 MiB base cap: scales up to 2048 MiB cap when headroom is ample.
        assert_eq!(scaled_kept_limit(1024 * MIB, Some(23 * GIB), ample, false, false), (HIGH_TIER_CAP, true));
        // 16 GB card with 1024 MiB base cap: scales up to 10% of target (~1536 MiB).
        let target16 = 15 * GIB;
        assert_eq!(scaled_kept_limit(1024 * MIB, Some(target16), ample, false, false), (target16 / 10, true));

        // Explicit override (locked = true) keeps base_limit untouched.
        assert_eq!(scaled_kept_limit(512 * MIB, Some(23 * GIB), ample, false, true), (512 * MIB, false));

        // Sampling throttle claims at most once per 250 ms window.
        let next = std::sync::atomic::AtomicU64::new(0);
        assert!(claim_headroom_sample(&next, 0));
        assert!(!claim_headroom_sample(&next, 100));
        assert!(!claim_headroom_sample(&next, 249));
        assert!(claim_headroom_sample(&next, 250));
    }

    #[test]
    fn commit_pressure_halves_then_empties_kept_side_and_normal_changes_nothing() {
        use std::sync::Mutex;
        use super::{Mips, Name, Store, Stored, kept_limit_under, trim_kept_in};
        use crate::commit_pressure::CommitPressure::{Critical, Normal, Tight};
        use crate::texevents::Hosted;

        const MIB: u64 = 1 << 20;
        const FRAME: u64 = 7;

        for limit in [128 * MIB, 320 * MIB, 512 * MIB, 1024 * MIB, 2048 * MIB, 0, u64::MAX] {
            assert_eq!(kept_limit_under(limit, Normal), limit);
            assert_eq!(kept_limit_under(limit, Tight), limit / 2);
            assert_eq!(kept_limit_under(limit, Critical), 0);
        }

        let name = |n: u32| Name { path: n, index: n, first: 0 };
        let mut s: Store = Store { limit: 320 * MIB, ceiling: 320 * MIB, looked: Some((FRAME, 0)), ..Store::default() };
        for n in 0..4u32 {
            s.tick += 1;
            s.insert_entry(
                name(n),
                Stored { hosted: Hosted::never_made(), key: [0; 14], users: 0, since: s.tick, bytes: 80 * MIB, hashes: None },
            );
            s.kept.insert(s.tick, name(n).into());
            s.kept_bytes += 80 * MIB;
        }
        s.insert_entry(
            name(99),
            Stored { hosted: Hosted::never_made(), key: [0; 14], users: 1, since: 0, bytes: 0, hashes: None },
        );
        let mips = Mutex::new(Some(Mips { store: s, ..Mips::default() }));

        // Normal drops nothing.
        trim_kept_in(&mips, Normal, FRAME);
        assert_eq!(mips.lock().unwrap().as_ref().unwrap().store.kept_bytes, 320 * MIB);

        // Tight halves ceiling to 160 MiB, evicting oldest 2 while keeping shown texture 99.
        trim_kept_in(&mips, Tight, FRAME);
        {
            let guard = mips.lock().unwrap();
            let st = &guard.as_ref().unwrap().store;
            assert_eq!((st.limit, st.kept_bytes, st.kept.len()), (160 * MIB, 160 * MIB, 2));
            assert!(st.by_name.contains_key(&name(99)));
        }

        // Critical empties kept side, still keeping shown texture 99.
        trim_kept_in(&mips, Critical, FRAME);
        {
            let guard = mips.lock().unwrap();
            let st = &guard.as_ref().unwrap().store;
            assert_eq!((st.limit, st.kept_bytes, st.kept.len()), (0, 0, 0));
            assert!(st.by_name.contains_key(&name(99)));
        }
        // Recovery to Normal does not raise limit until next card look.
        trim_kept_in(&mips, Normal, FRAME);
        assert_eq!(mips.lock().unwrap().as_ref().unwrap().store.limit, 0);
    }

    #[test]
    fn piece_coverage_matches_the_level_slice_grid_across_reads() {
        use std::collections::BTreeSet;
        use super::DonePieces;

        for (start, end, slices) in [
            (7, 3, 5), (1, 2, 0), (3, 4, 1), (2, 8, 6), (4, 12, 8),
            (2, 7, 13), (2, 16, 2048), (15, 16, 2048), (16, 18, 40),
        ] {
            let levels = start..end;
            let mut pieces = DonePieces::for_range(levels.clone(), slices);
            let mut seen = BTreeSet::new();
            let mut check = |batch: Vec<(u32, u32)>| {
                seen.extend(batch.iter().copied());
                pieces.extend(batch);
                let expected = (start..end)
                    .flat_map(|level| (0..slices).map(move |slice| (level, slice)))
                    .filter(|p| !seen.contains(p))
                    .count();
                assert_eq!(pieces.missing(start, end, slices), expected);
            };
            check(vec![(0, 0), (start, slices), (end, 0), (u32::MAX, 0), (start, u32::MAX)]);
            for level in levels.clone().rev() {
                check((0..slices).rev().map(|slice| (level, slice)).collect());
                check(vec![(level, 0), (level, 0)]);
            }
        }
    }

    #[test]
    fn large_piece_coverage_stores_one_mask_per_present_slice() {
        use super::DonePieces;

        let mut pieces = DonePieces::for_range(0..16, 2048);
        let DonePieces::SparseSliceMasks(empty) = &pieces else {
            panic!("large array uses sparse masks");
        };
        assert!(empty.is_empty());
        pieces.extend(vec![(0, 2047), (15, 2047), (15, 2047), (16, 2047), (0, u32::MAX)]);
        assert_eq!(pieces.missing(0, 16, 2048), 2048 * 16 - 2);
        let DonePieces::SparseSliceMasks(masks) = &pieces else {
            panic!("mask variant is retained");
        };
        assert_eq!(masks.len(), 2);
        assert_eq!(masks[&2047], 0x8001);
        assert_eq!(masks[&u32::MAX], 1);
        assert!(matches!(DonePieces::for_range(16..18, 40), DonePieces::Set(_)));
        assert!(matches!(DonePieces::for_range(0..8, 8), DonePieces::Inline { .. }));
    }

    #[test]
    fn slice_masks_track_inline_and_2048_slices_with_gaps_duplicates_and_level_15() {
        use std::collections::BTreeSet;
        use super::{DonePieces, SliceMaskStorage, SliceMasks};

        // Inline path (<= 4 slices): stays Inline with zero heap allocation.
        let mut small = SliceMasks::new(4);
        assert!(matches!(small.storage, SliceMaskStorage::Inline(_)));
        assert_eq!(small.missing(0, 16, 4), 64);
        // Out-of-range slice & level must be ignored before resizing.
        small.mark(0, 4);
        small.mark(0, u32::MAX);
        small.mark(16, 0);
        assert!(matches!(small.storage, SliceMaskStorage::Inline(_)));
        assert_eq!(small.missing(0, 16, 4), 64);

        // Duplicate marks and level 15.
        for slice in 0..4u32 {
            for level in 0..16u32 {
                small.mark(level, slice);
                small.mark(level, slice);
            }
        }
        assert!(matches!(small.storage, SliceMaskStorage::Inline(_)));
        assert_eq!(small.missing(0, 16, 4), 0);
        assert_eq!(small.missing(15, 16, 4), 0);
        assert_eq!(small.missing(5, 5, 4), 0);

        // Large array (2048 slices) with gaps, duplicates, and level 15.
        let mut large = SliceMasks::new(2048);
        let mut set = DonePieces::Set(BTreeSet::new());
        let samples = [
            (0u32, 0u32),
            (15, 0),
            (3, 512),
            (15, 512),
            (15, 512), // duplicate
            (0, 2047),
            (15, 2047),
            (7, 1024),
        ];
        for &(level, slice) in &samples {
            large.mark(level, slice);
            set.extend([(level, slice)]);
        }
        // Invalid slice past 2048 ignored without growing.
        large.mark(0, 2048);
        large.mark(0, 1_000_000);
        match &large.storage {
            SliceMaskStorage::Heap(v) => assert_eq!(v.len(), 2048),
            SliceMaskStorage::Inline(_) => panic!("expected heap storage for 2048 slices"),
        }
        for (from, to) in [(0, 1), (0, 16), (15, 16), (3, 8), (0, 4)] {
            assert_eq!(
                large.missing(from, to, 2048),
                set.missing(from, to, 2048),
                "mismatch on range {from}..{to}"
            );
        }

        // Complete all 2048 slices for levels 14..16 (including level 15).
        for slice in 0..2048u32 {
            large.mark(14, slice);
            large.mark(15, slice);
        }
        assert_eq!(large.missing(14, 16, 2048), 0);
        assert_eq!(large.missing(15, 16, 2048), 0);
        assert!(large.missing(0, 16, 2048) > 0);
    }
}

#[cfg(test)]
mod store_content_tests {
    use super::*;
    use std::sync::Arc;

    struct FakeState {
        bytes: Option<u64>,
        leaving: bool,
    }

    #[derive(Clone)]
    struct FakeTexture(Arc<FakeState>);

    impl FakeTexture {
        fn made(bytes: u64) -> Self {
            Self(Arc::new(FakeState { bytes: Some(bytes), leaving: false }))
        }

        fn leaving(bytes: u64) -> Self {
            Self(Arc::new(FakeState { bytes: Some(bytes), leaving: true }))
        }

        fn unmade() -> Self {
            Self(Arc::new(FakeState { bytes: None, leaving: false }))
        }
    }

    impl StoreTexture for FakeTexture {
        fn same(&self, other: &Self) -> bool {
            Arc::ptr_eq(&self.0, &other.0)
        }

        fn unmade(&self) -> bool {
            self.0.bytes.is_none()
        }

        fn bytes(&self) -> Option<u64> {
            self.0.bytes
        }

        fn placement(&self) -> Option<&crate::texheap::Placement> {
            None
        }

        fn leaving(&self) -> bool {
            self.0.leaving
        }
    }

    fn name(path: u32, index: u32, first: u32) -> Name {
        Name { path, index, first }
    }

    fn enter(store: &mut Store<FakeTexture>, name: Name, texture: &FakeTexture, frame: u64) {
        enter_with_key(store, name, [0; 14], texture, frame);
    }

    fn enter_with_key(store: &mut Store<FakeTexture>, name: Name, key: [u32; 14], texture: &FakeTexture, frame: u64) {
        assert!(store.enter_at(name, key, texture, None, frame, true));
        assert_consistent(store);
    }

    fn release(store: &mut Store<FakeTexture>, name: Name, texture: &FakeTexture, frame: u64) {
        let _ = store.release_at(name, texture, frame, true);
        assert_consistent(store);
    }

    /// A store with room to spare: nothing makes a coarser set go.
    fn roomy() -> Store<FakeTexture> {
        Store { limit: u64::MAX, ..Store::default() }
    }

    /// The content index is exactly the one `by_name`'s keys give, and the
    /// kept side agrees with the entries it names.
    fn assert_consistent(store: &Store<FakeTexture>) {
        let sorted = |index: &ContentIndex| {
            let mut sources: Vec<_> = index
                .0
                .iter()
                .map(|(&source, levels)| {
                    let mut levels = levels.clone();
                    levels.sort_unstable();
                    (source, levels)
                })
                .collect();
            sources.sort_unstable();
            sources
        };
        let mut rebuilt = ContentIndex::default();
        for &name in store.by_name.keys() {
            rebuilt.insert(name);
        }
        assert_eq!(sorted(&store.by_content), sorted(&rebuilt));
        let mut bytes = 0;
        for (&since, kept) in &store.kept {
            let stored = &store.by_name[&kept.name];
            assert_eq!((stored.users, stored.since), (0, since), "{kept:?}");
            bytes += stored.bytes;
        }
        assert_eq!(store.kept_bytes, bytes);
    }

    fn keep(store: &mut Store<FakeTexture>, name: Name, texture: &FakeTexture, frame: u64) {
        enter(store, name, texture, frame);
        release(store, name, texture, frame);
    }

    /// The bench's texture swing (`XIAOHU_TEST_TEXTURE_SWING`) reads again what
    /// is only kept, and nothing else goes past the store.
    #[test]
    fn only_the_test_swing_reads_a_kept_texture_again() {
        let (fine, other) = (name(3, 7, 2), name(3, 8, 2));
        let texture = FakeTexture::made(1024);
        let mut store = roomy();
        keep(&mut store, fine, &texture, 10);
        assert!(store.reads_again(fine, (2, 4), true));
        assert!(!store.reads_again(fine, (2, 4), false), "the switch is off");
        assert!(!store.reads_again(fine, (2, 2), true), "a drop of levels reads nothing");
        assert!(!store.reads_again(other, (2, 4), true), "not in the store: read anyway");
        assert!(store.find(fine, &[0; 14], 0).is_some());
        assert!(!store.reads_again(fine, (2, 4), true), "shown by a handle: shared");
        // Read again, the new texture takes the kept one's place.
        release(&mut store, fine, &texture, 11);
        let again = FakeTexture::made(1024);
        enter(&mut store, fine, &again, 12);
        assert!(store.by_name[&fine].hosted.same(&again) && store.kept.is_empty());
    }

    #[test]
    fn retire_coarser_defaults_off_and_leaves_coarser_sets_untouched() {
        assert!(!retire_coarser_enabled());
        let mut store = Store::<FakeTexture>::default();
        let coarse = name(3, 7, 6);
        let fine = name(3, 7, 2);
        let coarse_texture = FakeTexture::made(64);
        let fine_texture = FakeTexture::made(128);

        assert!(store.enter_at(coarse, [0; 14], &coarse_texture, None, 10, false));
        assert!(store.release_at(coarse, &coarse_texture, 10, false));
        assert!(store.enter_at(fine, [0; 14], &fine_texture, None, 11, false));
        assert!(store.by_name.contains_key(&coarse));
        assert_eq!(store.kept_bytes, 64);
        assert!(store.deferred.is_empty());

        // Releasing a coarser set with a finer one present also keeps it when OFF,
        // and the content index stays completely unpopulated (zero OFF-path work).
        assert!(store.release_at(fine, &fine_texture, 12, false));
        let (found, _) = store.find(coarse, &[0; 14], 0).expect("coarse still kept");
        assert!(store.release_at(coarse, &found, 13, false));
        assert_eq!(store.kept.len(), 2);
        assert_eq!(store.kept_bytes, 64 + 128);
        assert!(store.by_content.0.is_empty());
    }

    #[test]
    fn content_index_tracks_variants_and_removes_empty_sources() {
        let mut index = ContentIndex::default();
        let coarse = name(3, 7, 6);
        let fine = name(3, 7, 2);
        index.insert(coarse);
        index.insert(coarse);
        index.insert(fine);

        assert!(index.has_finer(coarse));
        assert!(!index.has_finer(fine));
        assert_eq!(index.0.get(&(3, 7)).unwrap(), &[6, 2]);

        index.remove(fine);
        assert!(!index.has_finer(coarse));
        index.remove(coarse);
        assert!(!index.0.contains_key(&(3, 7)));
    }

    #[test]
    fn entering_finer_drops_only_coarser_kept_variants() {
        let mut store = Store::<FakeTexture>::default();
        let coarse_kept = name(3, 7, 6);
        let coarse_live = name(3, 7, 8);
        let fine = name(3, 7, 2);
        let coarse_kept_texture = FakeTexture::made(64);
        let coarse_live_texture = FakeTexture::made(96);
        let fine_texture = FakeTexture::made(128);

        keep(&mut store, coarse_kept, &coarse_kept_texture, 10);
        enter(&mut store, coarse_live, &coarse_live_texture, 11);
        assert_eq!(store.kept_bytes, 64);

        enter(&mut store, fine, &fine_texture, 12);

        assert!(!store.by_name.contains_key(&coarse_kept));
        assert!(store.by_name.contains_key(&coarse_live));
        assert!(store.by_name.contains_key(&fine));
        assert_eq!(store.kept_bytes, 0);
        assert!(store.kept.is_empty());
        assert_eq!(store.deferred.len(), 1);
        assert!(store.deferred[0].same(&coarse_kept_texture));
        assert_eq!(store.going.back().map(|&(_, frame, bytes)| (frame, bytes)), Some((12, 64)));
        assert!(store.by_content.has_finer(coarse_live));
        assert!(!store.by_content.has_finer(fine));
    }

    #[test]
    fn releasing_coarser_after_finer_exists_never_keeps_it() {
        let mut store = Store::<FakeTexture>::default();
        let fine = name(3, 7, 2);
        let coarse = name(3, 7, 6);
        let fine_texture = FakeTexture::made(128);
        let coarse_texture = FakeTexture::made(64);

        keep(&mut store, fine, &fine_texture, 20);
        enter(&mut store, coarse, &coarse_texture, 21);
        release(&mut store, coarse, &coarse_texture, 22);

        assert!(!store.by_name.contains_key(&coarse));
        assert_eq!(store.kept_bytes, 128);
        assert_eq!(store.kept.len(), 1);
        assert_eq!(store.deferred.len(), 1);
        assert!(store.deferred[0].same(&coarse_texture));
        assert_eq!(store.going.back().map(|&(_, frame, bytes)| (frame, bytes)), Some((22, 64)));
        assert!(store.by_content.has_finer(coarse));
        assert_eq!(store.by_content.0.get(&(3, 7)).unwrap().as_slice(), &[2]);
    }

    #[test]
    fn superseding_leaving_coarser_does_not_double_count_retirement() {
        let mut store = Store::<FakeTexture>::default();
        let coarse = name(3, 7, 6);
        let fine = name(3, 7, 2);
        let coarse_texture = FakeTexture::leaving(64);
        let fine_texture = FakeTexture::made(128);

        keep(&mut store, coarse, &coarse_texture, 30);
        enter(&mut store, fine, &fine_texture, 31);

        assert!(!store.by_name.contains_key(&coarse));
        assert_eq!(store.kept_bytes, 0);
        assert!(store.going.is_empty());
        assert_eq!(store.deferred.len(), 1);
        assert!(store.deferred[0].same(&coarse_texture));
    }

    #[test]
    fn replacing_same_name_defers_old_texture_without_duplicate_index_entry() {
        let mut store = Store::<FakeTexture>::default();
        let texture_name = name(3, 7, 6);
        let old_texture = FakeTexture::made(64);
        let new_texture = FakeTexture::made(96);

        keep(&mut store, texture_name, &old_texture, 40);
        enter(&mut store, texture_name, &new_texture, 41);

        assert_eq!(store.kept_bytes, 0);
        assert_eq!(store.deferred.len(), 1);
        assert!(store.deferred[0].same(&old_texture));
        assert_eq!(store.by_content.0.get(&(3, 7)).unwrap(), &[6]);
        assert!(store.by_name.get(&texture_name).unwrap().hosted.same(&new_texture));
    }

    #[test]
    fn budget_eviction_removes_the_source_from_content_index() {
        let mut store = Store::<FakeTexture>::default();
        let texture_name = name(3, 7, 6);
        let texture = FakeTexture::made(64);
        keep(&mut store, texture_name, &texture, 50);

        assert_eq!(store.drop_oldest(51, crate::cardmem::KeptDrop::Target), Some(64));

        assert!(!store.by_content.0.contains_key(&(3, 7)));
        assert_eq!(store.kept_bytes, 0);
        assert_eq!(store.deferred.len(), 1);
        assert!(store.deferred[0].same(&texture));
    }

    #[test]
    fn release_ignores_a_different_texture_handle() {
        let mut store = Store::<FakeTexture>::default();
        let texture_name = name(3, 7, 6);
        let active = FakeTexture::made(64);
        let other = FakeTexture::made(64);

        enter(&mut store, texture_name, &active, 60);
        release(&mut store, texture_name, &other, 61);

        assert_eq!(store.by_name.get(&texture_name).unwrap().users, 1);
        assert_eq!(store.kept_bytes, 0);
        assert!(store.deferred.is_empty());
    }

    #[test]
    fn unmade_texture_is_not_found_and_release_removes_its_index() {
        let mut store = Store::<FakeTexture>::default();
        let texture_name = name(3, 7, 6);
        let unmade = FakeTexture::unmade();

        enter(&mut store, texture_name, &unmade, 70);
        assert!(store.find(texture_name, &[0; 14], 0).is_none());
        release(&mut store, texture_name, &unmade, 71);

        assert!(!store.by_name.contains_key(&texture_name));
        assert!(!store.by_content.0.contains_key(&(3, 7)));
        assert_eq!(store.deferred.len(), 1);
    }

    #[test]
    fn with_room_to_spare_a_coarse_first_restream_finds_the_kept_coarse_set() {
        let mut store = roomy();
        let coarse = name(3, 7, 6);
        let fine = name(3, 7, 2);
        let coarse_texture = FakeTexture::made(64);
        let fine_texture = FakeTexture::made(1024);

        keep(&mut store, coarse, &coarse_texture, 10);
        keep(&mut store, fine, &fine_texture, 11);

        assert_eq!(store.kept.len(), 2);
        assert_eq!(store.kept_bytes, 64 + 1024);
        assert!(store.deferred.is_empty());
        assert!(store.find(coarse, &[0; 14], 0).is_some_and(|(t, _)| t.same(&coarse_texture)));
        assert_consistent(&store);
        release(&mut store, coarse, &coarse_texture, 12);
        assert_eq!(store.kept.len(), 2);
    }

    #[test]
    fn a_bound_trim_asks_for_the_reserve_and_no_more() {
        const MB: u64 = 1 << 20;
        // At or under the target the deficit is the reserve at most: no change.
        for deficit in [0, 1, 300 * MB, 670 * MB] {
            assert_eq!(free_space_asked(deficit, 670 * MB, true), deficit);
        }
        // 918 MB past the target by other pools, 1082 MB free in the heaps: the
        // unbound rule drops every kept texture, the bound one none.
        let (deficit, reserve, free) = ((918 + 670) * MB, 670 * MB, 1082 * MB);
        let why = |bound| {
            let asked = free_space_asked(deficit, reserve, bound);
            drop_reason(1024 * MB, 100 * MB, Some(Room { free, asked }))
        };
        assert!(why(false).is_some());
        assert!(why(true).is_none());
        // Without the reserve free they go under both, and the ceiling always holds.
        let short = Some(Room { free: 600 * MB, asked: free_space_asked(deficit, reserve, true) });
        assert!(drop_reason(1024 * MB, 100 * MB, short).is_some());
        assert!(drop_reason(1024 * MB, 1025 * MB, None).is_some());
    }

    #[test]
    fn short_of_room_only_when_the_kept_side_is_at_its_ceiling_or_the_card_is_short() {
        let mut store = Store::<FakeTexture> { limit: 100, ..Store::default() };
        assert!(!store.short_of_room(100));
        assert!(store.short_of_room(101));
        store.pressure_need = 1;
        assert!(store.short_of_room(0));
        store.pressure_need = 0;
        store.limit = 0;
        assert!(store.short_of_room(0));
    }

    #[test]
    fn an_unmade_finer_set_retires_no_coarser_one() {
        let coarse = name(3, 7, 6);
        let fine = name(3, 7, 2);
        let coarse_texture = FakeTexture::made(64);
        let fine_texture = FakeTexture::unmade();

        let mut store = Store::<FakeTexture>::default();
        keep(&mut store, coarse, &coarse_texture, 10);
        enter(&mut store, fine, &fine_texture, 11);
        assert!(store.by_name.contains_key(&coarse));
        release(&mut store, fine, &fine_texture, 12);
        assert!(!store.by_name.contains_key(&fine));
        assert!(store.find(coarse, &[0; 14], 0).is_some());

        let mut store = Store::<FakeTexture>::default();
        enter(&mut store, fine, &fine_texture, 20);
        keep(&mut store, coarse, &coarse_texture, 21);
        assert_eq!(store.kept_bytes, 64);
        release(&mut store, fine, &fine_texture, 22);
        assert!(store.find(coarse, &[0; 14], 0).is_some());
    }

    #[test]
    fn a_finer_set_of_another_description_retires_no_coarser_one() {
        let coarse = name(3, 7, 6);
        let fine = name(3, 7, 2);
        let coarse_texture = FakeTexture::made(64);
        let fine_texture = FakeTexture::made(1024);

        let mut store = Store::<FakeTexture>::default();
        keep(&mut store, coarse, &coarse_texture, 10);
        enter_with_key(&mut store, fine, [1; 14], &fine_texture, 11);
        assert!(store.by_name.contains_key(&coarse));
        release(&mut store, fine, &fine_texture, 12);
        assert_eq!(store.kept.len(), 2);

        let mut store = Store::<FakeTexture>::default();
        enter_with_key(&mut store, fine, [1; 14], &fine_texture, 20);
        keep(&mut store, coarse, &coarse_texture, 21);
        assert_eq!(store.kept_bytes, 64);
        assert!(store.find(coarse, &[0; 14], 0).is_some());
    }

    #[test]
    fn a_kept_set_shown_again_and_let_go_is_kept_again_beside_its_siblings() {
        let coarse = name(3, 7, 6);
        let fine = name(3, 7, 2);
        let coarse_texture = FakeTexture::made(64);
        let fine_texture = FakeTexture::made(1024);

        let mut store = roomy();
        keep(&mut store, coarse, &coarse_texture, 10);
        keep(&mut store, fine, &fine_texture, 11);
        let (found, _) = store.find(fine, &[0; 14], 0).expect("kept");
        assert_consistent(&store);
        assert_eq!(store.kept.len(), 1);
        release(&mut store, fine, &found, 12);
        assert_eq!(store.kept.len(), 2);
        assert_eq!(store.by_content.0.get(&(3, 7)).map(Vec::len), Some(2));

        // Short of room: kept again, and the coarser sibling makes way.
        let mut store = roomy();
        keep(&mut store, coarse, &coarse_texture, 20);
        keep(&mut store, fine, &fine_texture, 21);
        let (found, _) = store.find(fine, &[0; 14], 0).expect("kept");
        store.limit = 0;
        release(&mut store, fine, &found, 22);
        assert!(!store.by_name.contains_key(&coarse));
        assert_eq!(store.by_content.0.get(&(3, 7)).unwrap(), &[2]);
    }

    #[test]
    fn random_operations_keep_the_index_in_step_with_the_store() {
        use crate::cardmem::KeptDrop;
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        for retire_coarser in [false, true] {
            for limit in [0, 4096, u64::MAX] {
                let mut store = Store::<FakeTexture> { limit, ..Store::default() };
                let mut shown: Vec<(Name, FakeTexture)> = Vec::new();
                for frame in 0..3000u64 {
                    let n = name(next(3) as u32, 0, next(5) as u32);
                    let key = [next(2) as u32; 14];
                    match next(6) {
                        0 | 1 => {
                            let texture = if next(6) == 0 {
                                FakeTexture::unmade()
                            } else {
                                FakeTexture::made(1 + next(512) as u64)
                            };
                            if store.enter_at(n, key, &texture, None, frame, retire_coarser) {
                                shown.push((n, texture));
                            }
                        }
                        2 if !shown.is_empty() => {
                            let (n, texture) = shown.swap_remove(next(shown.len()));
                            let _ = store.release_at(n, &texture, frame, retire_coarser);
                        }
                        3 => {
                            if let Some((texture, _)) = store.find(n, &key, 0) {
                                shown.push((n, texture));
                            }
                        }
                        4 => {
                            store.drop_oldest(frame, KeptDrop::Target);
                        }
                        _ if !store.kept.is_empty() => {
                            let since = *store.kept.keys().nth(next(store.kept.len())).unwrap();
                            assert!(store.drop_kept(frame, since, KeptDrop::Target).is_some());
                        }
                        _ => {}
                    }
                    if retire_coarser {
                        assert_consistent(&store);
                    } else {
                        assert!(store.by_content.0.is_empty(), "no index is kept while nothing asks it");
                    }
                    store.deferred.clear();
                    store.going.clear();
                }
            }
        }
    }

    fn seed_store(unrelated: u32, variants: u32) -> Store<FakeTexture> {
        let mut store = Store::<FakeTexture>::default();
        let mut since = 0u64;
        for path in 1000..(1000 + unrelated) {
            since += 1;
            let texture_name = name(path, 0, 0);
            store.insert_entry(
                texture_name,
                Stored { hosted: FakeTexture::made(1), key: [0; 14], users: 0, since, bytes: 1, hashes: None },
            );
            store.kept.insert(since, texture_name.into());
            store.kept_bytes += 1;
        }
        for first in 1..=variants {
            since += 1;
            let texture_name = name(1, 0, first);
            store.insert_entry(
                texture_name,
                Stored { hosted: FakeTexture::made(1), key: [0; 14], users: 0, since, bytes: 1, hashes: None },
            );
            store.kept.insert(since, texture_name.into());
            store.kept_bytes += 1;
        }
        store
    }

    fn drop_coarser_scan(store: &mut Store<FakeTexture>, name: Name, frame: u64) {
        let candidates: Vec<_> = store
            .by_name
            .iter()
            .filter_map(|(&candidate, stored)| {
                (candidate.path == name.path
                    && candidate.index == name.index
                    && candidate.first > name.first
                    && stored.users == 0)
                    .then_some(candidate)
            })
            .collect();
        for candidate in candidates {
            if let Some(removed) = store.by_name.remove(&candidate) {
                store.kept.remove(&removed.since);
                store.kept_bytes = store.kept_bytes.saturating_sub(removed.bytes);
                if !removed.hosted.leaving() {
                    store.going.push_back((crate::host::started(), frame, removed.bytes));
                }
                store.deferred.push(removed.hosted);
                add(SUPERSEDED, 1);
            }
        }
        store.by_content.0.remove(&(name.path, name.index));
    }

    /// Microbenchmark only; run with `cargo test --release --locked -p xiaohu-gpu --lib mips::store_content_tests::indexed_drop_scales_with_variant_count_not_total_store_size -- --ignored --nocapture`.
    #[test]
    #[ignore = "microbenchmark; not a timing-sensitive CI test"]
    fn indexed_drop_scales_with_variant_count_not_total_store_size() {
        use std::time::{Duration, Instant};

        fn median(samples: &mut [Duration]) -> Duration {
            samples.sort_unstable();
            samples[samples.len() / 2]
        }

        const UNRELATED: u32 = 10_000;
        const VARIANTS: u32 = 16;
        const RUNS: usize = 7;
        let target = name(1, 0, 0);
        let mut scan_samples = Vec::with_capacity(RUNS);
        let mut indexed_samples = Vec::with_capacity(RUNS);

        for _ in 0..RUNS {
            let mut store = seed_store(UNRELATED, VARIANTS);
            let start = Instant::now();
            drop_coarser_scan(&mut store, target, 100);
            scan_samples.push(start.elapsed());
            assert_eq!(store.kept_bytes, u64::from(UNRELATED));
            assert_eq!(store.by_name.len(), UNRELATED as usize);
            assert_eq!(store.deferred.len(), VARIANTS as usize);
            assert_eq!(store.going.len(), VARIANTS as usize);
            assert!(!store.by_content.0.contains_key(&(1, 0)));

            let mut store = seed_store(UNRELATED, VARIANTS);
            let start = Instant::now();
            store.drop_coarser_kept(target, 100);
            indexed_samples.push(start.elapsed());
            assert_eq!(store.kept_bytes, u64::from(UNRELATED));
            assert_eq!(store.by_name.len(), UNRELATED as usize);
            assert_eq!(store.deferred.len(), VARIANTS as usize);
            assert_eq!(store.going.len(), VARIANTS as usize);
            assert!(!store.by_content.0.contains_key(&(1, 0)));
        }

        let scan = median(&mut scan_samples);
        let indexed = median(&mut indexed_samples);
        eprintln!(
            "coarser mip drop: linear scan {scan:?}, indexed in-place {indexed:?}, speedup {:.2}x ({UNRELATED} unrelated entries, {VARIANTS} variants, {RUNS} runs)",
            scan.as_secs_f64() / indexed.as_secs_f64(),
        );
    }
}
