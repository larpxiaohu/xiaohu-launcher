//! The title's barrier groups and the layer's own waits on host lists.
//!
//! The title records its orderings as barrier groups only (`BarrierX`,
//! `crate::list` `barrier_groups`): PC `D3D12_BARRIER_GROUP`s of buffer and
//! texture barriers, the values PC sync, access and layout constants.
//! Buffer entries become global barriers, except for NONE syncs and
//! read pairs already covered by an adjacent full barrier. Texture
//! entries become barriers on host textures ([`Read::texture`]).
//! Empty batches record nothing. A buffer barrier's
//! resource has no host counterpart: a title buffer's bytes are served by
//! whichever host buffer holds their address (its host copy,
//! `crate::shadow`; the graphics heap's one buffer, `crate::heapfeed`; a
//! piece's buffer, `crate::pieces`), so no one host
//! resource stands for it. The layer's own waits become global barriers
//! that name what follows them ([`Wait`]).
//!
//! # Textures
//!
//! A title texture's host texture is in the layout the title's records
//! state, subresource by subresource, at every point of the order in which
//! the lists are submitted. The title makes that true by itself: it creates
//! the texture with its initial layout (the host texture is made in it,
//! `crate::resource` `hosted`, at its first use or at the first barrier
//! that names it, so that none is recorded without it), records a barrier
//! wherever a use needs another layout, and states a list's first use of a
//! texture in a list of its own that it submits ahead.
//! The layer changes no title texture's
//! layout for a use that mirrors a title command (a draw's targets, a
//! table's views, a copy, a clear, a resolve): the title recorded the
//! layout each needs. A host texture named by enhanced barriers is named by
//! no legacy `ResourceBarrier` (the specification allows the two on one
//! texture only through the common state): a legacy transition of the
//! title's is recorded as the texture barrier it stands for
//! ([`title_transition`]), its other legacy barriers of a texture name no
//! resource (`crate::list` `host_barrier`). The layer's own textures (a
//! depth texture's twins, an object at a loaded handle,
//! `crate::resource::HostTexture::rest`) keep legacy states, and an entry
//! of the title's that names one is not passed.
//!
//! An entry is translated by itself, so the layout before one entry is the
//! layout after the entry before it without the layer keeping any
//! ([`side`]):
//! - SHADER_RESOURCE becomes GENERIC_READ, and an access SHADER_RESOURCE
//!   in a read layout also has COPY_SOURCE, its sync COPY: a texture the
//!   title's shaders read is one the layer's copies read too (frame
//!   generation's copies of the upscaler's inputs, a cast view's copy),
//!   with no barrier of the layer's. A list cannot bracket such a read: it
//!   does not know the layout a texture has at its start.
//! - Layout 31, the back buffer handed to the display (state 22), becomes
//!   the common layout with any access: the layer reads the frame from it
//!   there (`crate::host` `present`).
//! - UNORDERED_ACCESS on a depth texture becomes the common layout with
//!   any access. The host gives a depth texture no unordered access: the
//!   shaders write its colour twin (`crate::resource::Twin`), and the
//!   common layout holds the reads and writes of the copies between the
//!   two, which stand at these entries: behind one that enters the layout
//!   the depth texture is copied to the twin, ahead of one that leaves it
//!   the twin to the depth texture ([`Read::twins`]). The entry's sync
//!   and access are also passed as a global barrier, which orders the
//!   twin's writes and reads: the texture barrier does not name the twin.
//! - A texture in the alias pool's heap (`crate::poolheap`) that an entry
//!   takes out of the undefined layout with the discard flag, for shaders,
//!   is given zeros at that entry ([`taken`]): the host's discard leaves in
//!   it what the last member to use that memory wrote.
//! - Everything else, the subresource range and the flags, is the title's.
//!
//! What the layer records of its own on a title texture outside these: at
//! a submission, ahead of or behind its lists (uploads, the copy back of
//! written textures, the capture, the present), bracketed from and to the
//! layout each subresource has there ([`bracket`]), which each list's
//! entries are applied to when the list is submitted
//! (`crate::host::HostList::layouts_submitted`).
//!
//! An indirect record is ordered before its fetch by the title's barriers
//! alone, passed through, wherever they stand on the one host queue, and by
//! its waits for memory values, which need no barrier: the write a queue
//! waits for ends its `ExecuteCommandLists` call
//! (`crate::host::Host::send_groups`), the waiter's list is sent after it,
//! and D3D12 finishes and flushes a call's work at its completion
//! (DirectX-Specs `D3D12EnhancedBarriers.md`). The layer orders only what it
//! writes itself, the clamp's scratch ([`Wait::ClampAfter`]).
//!
//! With diagnostics each call and each wait of the layer's own is a line of
//! the frame dump's ops file, and the diagnostics report counts them.

use windows::Win32::Graphics::Direct3D12::{
    D3D12_BARRIER_GROUP, D3D12_BARRIER_GROUP_0, D3D12_BARRIER_TYPE_BUFFER, D3D12_BARRIER_TYPE_GLOBAL,
    D3D12_BARRIER_TYPE_TEXTURE, D3D12_BUFFER_BARRIER, D3D12_COMMAND_LIST_TYPE_COMPUTE, D3D12_GLOBAL_BARRIER,
    D3D12_RENDER_TARGET_VIEW_DESC, D3D12_RESOURCE_BARRIER, D3D12_RESOURCE_BARRIER_0,
    D3D12_RESOURCE_BARRIER_FLAG_NONE, D3D12_RESOURCE_BARRIER_TYPE_UAV, D3D12_RESOURCE_DESC,
    D3D12_RESOURCE_DIMENSION, D3D12_RESOURCE_UAV_BARRIER, D3D12_TEXTURE_BARRIER, ID3D12DescriptorHeap,
    ID3D12GraphicsCommandList, ID3D12GraphicsCommandList7, ID3D12Resource,
};
use windows::core::Interface;

use crate::host::HostList;

pub(crate) mod dirty_stages;
pub(crate) mod drop_covered;
pub(crate) mod let_go;

// D3D12_BARRIER_SYNC bits.
pub(crate) const SYNC_NONE: u32 = 0;
pub(crate) const SYNC_ALL: u32 = 0x1;
const SYNC_DRAW: u32 = 0x2;
const SYNC_INDEX_INPUT: u32 = 0x4;
const SYNC_VERTEX_SHADING: u32 = 0x8;
const SYNC_PIXEL_SHADING: u32 = 0x10;
const SYNC_DEPTH_STENCIL: u32 = 0x20;
const SYNC_RENDER_TARGET: u32 = 0x40;
pub(crate) const SYNC_COMPUTE_SHADING: u32 = 0x80;
pub(crate) const SYNC_COPY: u32 = 0x200;
const SYNC_RESOLVE: u32 = 0x400;
pub(crate) const SYNC_EXECUTE_INDIRECT: u32 = 0x800;
pub(crate) const SYNC_ALL_SHADING: u32 = 0x1000;
const SYNC_EMIT_RTAS_POSTBUILD: u32 = 0x4000;
pub(crate) const SYNC_CLEAR_UNORDERED_ACCESS_VIEW: u32 = 0x8000;
const SYNC_BUILD_RTAS: u32 = 0x80_0000;
const SYNC_COPY_RTAS: u32 = 0x100_0000;
// D3D12_BARRIER_ACCESS bits.
pub(crate) const ACCESS_COMMON: u32 = 0;
const ACCESS_VERTEX_BUFFER: u32 = 0x1;
const ACCESS_CONSTANT_BUFFER: u32 = 0x2;
const ACCESS_INDEX_BUFFER: u32 = 0x4;
const ACCESS_RENDER_TARGET: u32 = 0x8;
pub(crate) const ACCESS_UNORDERED_ACCESS: u32 = 0x10;
const ACCESS_DEPTH_STENCIL_WRITE: u32 = 0x20;
const ACCESS_DEPTH_STENCIL_READ: u32 = 0x40;
pub(crate) const ACCESS_SHADER_RESOURCE: u32 = 0x80;
const ACCESS_STREAM_OUTPUT: u32 = 0x100;
pub(crate) const ACCESS_INDIRECT_ARGUMENT: u32 = 0x200;
pub(crate) const ACCESS_COPY_DEST: u32 = 0x400;
pub(crate) const ACCESS_COPY_SOURCE: u32 = 0x800;
const ACCESS_RESOLVE_DEST: u32 = 0x1000;
const ACCESS_RESOLVE_SOURCE: u32 = 0x2000;
const ACCESS_RTAS_READ: u32 = 0x4000;
const ACCESS_RTAS_WRITE: u32 = 0x8000;
const ACCESS_SHADING_RATE_SOURCE: u32 = 0x1_0000;
const ACCESS_NO_ACCESS: u32 = 0x8000_0000;

// Buffer reads in the title mapping: vertex, constant, index, shader,
// indirect, copy and resolve source. Texture-only bits are not evidence
// of a buffer read. COMMON is zero and must be excluded on each side.
const PURE_READ_ACCESSES: u32 =
    0x1 | 0x2 | ACCESS_INDEX_BUFFER | ACCESS_SHADER_RESOURCE | ACCESS_INDIRECT_ARGUMENT | ACCESS_COPY_SOURCE | ACCESS_RESOLVE_SOURCE;

/// Target sync stages that feed the command processor, input-assembler index
/// fetch, or copy engine rather than L2-coherent shader caches.
const CP_READ_SYNC: u32 = SYNC_EXECUTE_INDIRECT | SYNC_INDEX_INPUT | SYNC_COPY | SYNC_DRAW;

/// Target access bits for buffers read by the command processor or copy engine:
/// indirect argument buffers, index buffers, and copy sources.
const CP_READ_ACCESS: u32 = ACCESS_INDIRECT_ARGUMENT | ACCESS_INDEX_BUFFER | ACCESS_COPY_SOURCE;
// D3D12_BARRIER_LAYOUT values; 31 is the console's for a back buffer handed
// to the display.
pub(crate) const LAYOUT_UNDEFINED: u32 = u32::MAX;
pub(crate) const LAYOUT_COMMON: u32 = 0;
pub(crate) const LAYOUT_GENERIC_READ: u32 = 1;
pub(crate) const LAYOUT_RENDER_TARGET: u32 = 2;
pub(crate) const LAYOUT_UNORDERED_ACCESS: u32 = 3;
pub(crate) const LAYOUT_DEPTH_STENCIL_WRITE: u32 = 4;
const LAYOUT_DEPTH_STENCIL_READ: u32 = 5;
pub(crate) const LAYOUT_SHADER_RESOURCE: u32 = 6;
pub(crate) const LAYOUT_COPY_SOURCE: u32 = 7;
pub(crate) const LAYOUT_COPY_DEST: u32 = 8;
const LAYOUT_RESOLVE_SOURCE: u32 = 9;
const LAYOUT_RESOLVE_DEST: u32 = 10;
const LAYOUT_SHADING_RATE_SOURCE: u32 = 11;
pub(crate) const LAYOUT_DIRECT_COMMON: u32 = 18;
pub(crate) const LAYOUT_DIRECT_GENERIC_READ: u32 = 19;
pub(crate) const LAYOUT_DIRECT_UNORDERED_ACCESS: u32 = 20;
pub(crate) const LAYOUT_DIRECT_SHADER_RESOURCE: u32 = 21;
pub(crate) const LAYOUT_DIRECT_COPY_SOURCE: u32 = 22;
pub(crate) const LAYOUT_DIRECT_COPY_DEST: u32 = 23;
pub(crate) const LAYOUT_COMPUTE_COMMON: u32 = 24;
pub(crate) const LAYOUT_COMPUTE_GENERIC_READ: u32 = 25;
pub(crate) const LAYOUT_COMPUTE_UNORDERED_ACCESS: u32 = 26;
pub(crate) const LAYOUT_COMPUTE_SHADER_RESOURCE: u32 = 27;
pub(crate) const LAYOUT_COMPUTE_COPY_SOURCE: u32 = 28;
pub(crate) const LAYOUT_COMPUTE_COPY_DEST: u32 = 29;
const LAYOUT_DISPLAYED: u32 = 31;

/// The sync bits the title's sync mapping gives (`gctx_state_code_to_barrier_sync`
/// 0x144E3A780; the title's global barrier ORs pending ones): ALL, DRAW,
/// INDEX_INPUT, VERTEX_SHADING, PIXEL_SHADING, DEPTH_STENCIL, RENDER_TARGET,
/// COMPUTE_SHADING, COPY, RESOLVE, EXECUTE_INDIRECT, ALL_SHADING.
const SYNC_IMAGE: u32 = 0x1 | 0x2 | 0x4 | 0x8 | 0x10 | 0x20 | 0x40 | 0x80 | 0x200 | 0x400 | 0x800 | 0x1000;
/// The access bits its access mapping gives (`gctx_state_code_to_barrier_access`
/// 0x144E3A820); NO_ACCESS only alone.
const ACCESS_IMAGE: u32 =
    0x1 | 0x2 | 0x4 | 0x8 | 0x10 | 0x20 | 0x40 | 0x80 | ACCESS_STREAM_OUTPUT | 0x200 | 0x400 | 0x800 | 0x1000 | ACCESS_RESOLVE_SOURCE | 0x10000;

/// The accesses each texture layout allows, for the layouts no other
/// contains (the specification's "Layout Access Compatibility", a direct
/// queue's): COMMON (SHADER_RESOURCE, COPY_DEST, COPY_SOURCE,
/// UNORDERED_ACCESS), GENERIC_READ (SHADER_RESOURCE, COPY_SOURCE,
/// DEPTH_STENCIL_READ, RESOLVE_SOURCE, SHADING_RATE_SOURCE), RENDER_TARGET,
/// DEPTH_STENCIL_WRITE (with DEPTH_STENCIL_READ), RESOLVE_DEST. The other
/// access bits are a buffer's, which has no layout.
const LAYOUTS: [u32; 5] = [
    0x80 | 0x400 | 0x800 | 0x10,
    0x80 | 0x800 | 0x40 | ACCESS_RESOLVE_SOURCE | 0x10000,
    0x8,
    0x20 | 0x40,
    0x1000,
];

/// The most groups a title call has (its batch holds 256), and records of
/// one kind (1,024).
const MOST_GROUPS: u32 = 256;
const MOST_RECORDS: u32 = 1024;

const GROUP_TEXTURE: u32 = 1;
const GROUP_BUFFER: u32 = 2;

/// How many barriers the title's call `(count, groups)` holds, for the work units of a list
/// that is cut (`crate::list`). What cannot be read becomes one full barrier.
pub(crate) fn records_in(count: u32, groups: *const u8) -> u32 {
    if groups.is_null() || count > MOST_GROUPS {
        return count.min(1);
    }
    // SAFETY: the title passes `count` groups.
    let groups = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
    groups
        .iter()
        .map(|g| if g.records.is_null() || g.count == 0 || g.count > MOST_RECORDS { 1 } else { g.count })
        .sum()
}

#[cfg(test)]
#[test]
fn the_barriers_of_a_call_are_counted_over_its_groups() {
    let record = [0u8; 8];
    let of = |kind, count, records| Group { kind, count, records };
    let groups = [of(GROUP_BUFFER, 3, record.as_ptr()), of(GROUP_TEXTURE, 9, record.as_ptr())];
    assert_eq!(records_in(2, groups.as_ptr().cast()), 12);
    let broken = [of(GROUP_BUFFER, 3, std::ptr::null()), of(GROUP_TEXTURE, MOST_RECORDS + 1, record.as_ptr())];
    assert_eq!(records_in(2, broken.as_ptr().cast()), 2);
    assert_eq!(records_in(0, std::ptr::null()), 0);
    assert_eq!(records_in(5, std::ptr::null()), 1);
}

/// `D3D12_BARRIER_GROUP` as the title builds it.
#[derive(Clone, Copy)]
#[repr(C)]
struct Group {
    kind: u32,
    count: u32,
    records: *const u8,
}

/// `D3D12_BUFFER_BARRIER`.
#[derive(Clone, Copy)]
#[repr(C)]
struct BufferRecord {
    sync: [u32; 2],
    access: [u32; 2],
    resource: usize,
    offset: u64,
    size: u64,
}

/// `D3D12_TEXTURE_BARRIER`, with its `D3D12_BARRIER_SUBRESOURCE_RANGE`
/// (first mip, mips, first slice, slices, first plane, planes).
#[repr(C)]
#[derive(Clone, Copy)]
struct TextureRecord {
    sync: [u32; 2],
    access: [u32; 2],
    layout: [u32; 2],
    resource: usize,
    sub: [u32; 6],
    flags: u32,
    _pad: u32,
}
/// A texture barrier's first mip level when it names every subresource.
const ALL_SUBRESOURCES: u32 = u32::MAX;
const _: () = assert!(size_of::<Group>() == 16);
const _: () = assert!(size_of::<BufferRecord>() == 40);
const _: () = assert!(size_of::<TextureRecord>() == 64);
const _: () = assert!(size_of::<Global>() == size_of::<D3D12_GLOBAL_BARRIER>());
const _: () = assert!(size_of::<Buffer>() == size_of::<D3D12_BUFFER_BARRIER>());
const _: () = assert!(size_of::<Texture>() == size_of::<D3D12_TEXTURE_BARRIER>());
const _: () = assert!(size_of::<Texture>() == size_of::<TextureRecord>());

/// A buffer barrier on a host buffer (`D3D12_BUFFER_BARRIER`'s layout):
/// sync and access before and after, the buffer (borrowed: whoever records
/// the barrier holds it), offset `0` and size `u64::MAX` (whole buffer, as
/// D3D12 Enhanced Barriers require).
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Buffer {
    pub(crate) sync: [u32; 2],
    pub(crate) access: [u32; 2],
    pub(crate) resource: *mut core::ffi::c_void,
    pub(crate) offset: u64,
    pub(crate) size: u64,
}

impl Buffer {
    /// Targeted barrier after the light batch clamp's dispatch: orders the
    /// compute UAV write into `dst` before `ExecuteIndirect` reads `dst`,
    /// without draining or flushing unrelated buffers globally.
    pub(crate) fn clamp_after(dst: &ID3D12Resource) -> Self {
        Self {
            sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
            resource: dst.as_raw(),
            offset: 0,
            size: u64::MAX,
        }
    }
}

/// A texture barrier on a host texture (`D3D12_TEXTURE_BARRIER`'s layout):
/// sync, access and layout before and after, the texture (borrowed: whoever
/// records the barrier holds it), the subresource range (an index with no
/// mip count, all of them for `u32::MAX`; or first mip, mips, first slice,
/// slices, first plane, planes) and the flags (1: discard).
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Texture {
    pub(crate) sync: [u32; 2],
    pub(crate) access: [u32; 2],
    pub(crate) layout: [u32; 2],
    resource: *mut core::ffi::c_void,
    pub(crate) sub: [u32; 6],
    pub(crate) flags: u32,
}

impl Texture {
    pub(crate) fn resource(&self) -> *mut core::ffi::c_void {
        self.resource
    }

    /// An entry between two reads of a resource that is only a number.
    #[cfg(test)]
    pub(crate) fn between_reads_for_test(resource: usize) -> Texture {
        Texture {
            sync: [SYNC_ALL; 2],
            access: [ACCESS_COMMON; 2],
            layout: [LAYOUT_COMMON; 2],
            resource: resource as *mut core::ffi::c_void,
            sub: [u32::MAX, 0, 0, 0, 0, 0],
            flags: 0,
        }
    }

    /// The same entry between all work before it and all work behind it, whatever
    /// the list held where it was recorded.
    pub(crate) fn between_all(mut self) -> Texture {
        if !self.changes_hands() {
            self.sync = [SYNC_ALL; 2];
        }
        self
    }

    /// Whether memory comes into use, is given up or thrown away by it, or it is
    /// one half of a split barrier: what must stay where it was recorded.
    pub(crate) fn changes_hands(&self) -> bool {
        changes_hands(self.sync, self.access, self.layout, self.flags)
    }
}

fn changes_hands(sync: [u32; 2], access: [u32; 2], layout: [u32; 2], flags: u32) -> bool {
    const SPLIT: u32 = 0x8000_0000;
    flags != 0
        || layout.contains(&LAYOUT_UNDEFINED)
        || access.contains(&ACCESS_NO_ACCESS)
        || sync.iter().any(|s| s & SPLIT != 0)
}

/// The resources a title call `(count, groups)` names, to `see`, each with
/// whether its entry [`changes_hands`]. False: not every entry was understood.
pub(crate) fn named_in(count: u32, groups: *const u8, mut see: impl FnMut(usize, bool)) -> bool {
    if groups.is_null() || count > MOST_GROUPS {
        return count == 0;
    }
    // SAFETY: the title passes `count` groups, each with its records.
    let groups = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
    for group in groups {
        if group.count == 0 {
            continue;
        }
        if group.records.is_null() || group.count > MOST_RECORDS {
            return false;
        }
        match group.kind {
            GROUP_BUFFER => {
                // SAFETY: as above.
                let records =
                    unsafe { std::slice::from_raw_parts(group.records.cast::<BufferRecord>(), group.count as usize) };
                for r in records {
                    see(r.resource, changes_hands(r.sync, r.access, [0, 0], 0));
                }
            }
            GROUP_TEXTURE => {
                // SAFETY: as above.
                let records =
                    unsafe { std::slice::from_raw_parts(group.records.cast::<TextureRecord>(), group.count as usize) };
                for r in records {
                    see(r.resource, changes_hands(r.sync, r.access, r.layout, r.flags));
                }
            }
            _ => return false,
        }
    }
    true
}

/// One `Barrier` call on the host list `list`, as given ([`crate::fill_waits`]).
///
/// # Safety
/// `list` is an open host list, and lives.
pub(crate) unsafe fn record_raw(
    list: *mut core::ffi::c_void,
    globals: &[Global],
    buffers: &[Buffer],
    textures: &[Texture],
) {
    // SAFETY: the caller's word.
    if let Some(list) = unsafe { ID3D12GraphicsCommandList7::from_raw_borrowed(&list) } {
        record_as_given(list, globals, buffers, textures);
    }
}

/// Both layouts allow shader reads, but only the direct one allows depth reads.
/// They are distinct even when the title mentions only the shared access.
pub(crate) fn generic_read(layout: u32) -> bool {
    matches!(layout, LAYOUT_GENERIC_READ | LAYOUT_DIRECT_GENERIC_READ)
}

/// Move one plane/mip/slice to the incoming layout named by a title barrier.
/// `(sync, access)` is the consumer barrier's before-side so sequential
/// barriers stay compatible (`SYNC_NONE` is widened to `SYNC_ALL`/`ACCESS_COMMON`).
/// The recording list holds the texture through submission.
pub(crate) fn read_bridge(
    texture: &ID3D12Resource,
    index: u32,
    actual: u32,
    expected: u32,
    (sync, access): (u32, u32),
) -> Option<Texture> {
    // NONE starts a new execution scope, or is widened on the consumer too.
    let (sync, access) = if sync == SYNC_NONE { (SYNC_ALL, ACCESS_COMMON) } else { (sync, access) };
    (actual != expected && generic_read(actual) && generic_read(expected)).then(|| Texture {
        sync: [SYNC_ALL, sync],
        access: [ACCESS_COMMON, access],
        layout: [actual, expected],
        resource: texture.as_raw(),
        sub: [index, 0, 0, 0, 0, 0],
        flags: 0,
    })
}

/// Every subresource of a texture, as a barrier's range.
pub(crate) const WHOLE: [u32; 6] = [ALL_SUBRESOURCES, 0, 0, 0, 0, 0];

impl Texture {
    /// Synthetic descriptor for recording a host-initiated texture write and
    /// final layout in [`HostList::stated`]. Sets `SYNC_NONE` on the before
    /// side when transitioning from `LAYOUT_UNDEFINED` so submission scope-cut
    /// tracking (`n.none[0]`) stays accurate.
    pub(crate) fn stated_written(
        resource: *mut core::ffi::c_void,
        from_undefined: bool,
        layout_before: u32,
        layout_after: u32,
    ) -> Self {
        Self {
            sync: [if from_undefined { SYNC_NONE } else { SYNC_COMPUTE_SHADING }, SYNC_ALL],
            access: [
                if from_undefined { ACCESS_NO_ACCESS } else { ACCESS_UNORDERED_ACCESS },
                ACCESS_COMMON,
            ],
            layout: [layout_before, layout_after],
            resource,
            sub: WHOLE,
            flags: 0,
        }
    }
}

/// The title layouts in which the title writes a texture (target,
/// unordered access, depth write, copy and resolve destination, the direct
/// queue's of these): a list whose entry takes a texture to one names it
/// as written for the order between the host queues
/// (`crate::host::HostList::stated`).
fn written_layout(layout: u32) -> bool {
    matches!(layout, 2 | 3 | 4 | 8 | 10 | 20 | 23 | 26 | 29)
}

/// One side of a title texture entry on the host: the layout, access and
/// sync of the title's `(layout, access, sync)` (the module's notes say why
/// each). `depth_unordered`: the texture is a depth texture the title also
/// asks unordered access for.
fn side(layout: u32, access: u32, sync: u32, depth_unordered: bool) -> (u32, u32, u32) {
    // (ALL names every stage: no other bit goes with it. NONE goes with no
    // access.)
    let with_copy = |sync: u32| if sync & SYNC_ALL != 0 || sync == SYNC_NONE { sync } else { sync | SYNC_COPY };
    let (layout, access, sync) = match layout {
        LAYOUT_DISPLAYED => (LAYOUT_COMMON, ACCESS_COMMON, SYNC_ALL),
        LAYOUT_COMPUTE_COMMON => (LAYOUT_DIRECT_COMMON, access, sync),
        LAYOUT_UNORDERED_ACCESS | LAYOUT_DIRECT_UNORDERED_ACCESS | LAYOUT_COMPUTE_UNORDERED_ACCESS if depth_unordered => {
            if access == ACCESS_NO_ACCESS {
                (LAYOUT_COMMON, access, sync)
            } else {
                (LAYOUT_COMMON, ACCESS_COMMON, with_copy(sync))
            }
        }
        LAYOUT_COMPUTE_UNORDERED_ACCESS => (LAYOUT_UNORDERED_ACCESS, access, sync),
        LAYOUT_COMPUTE_COPY_SOURCE => (LAYOUT_COPY_SOURCE, access, sync),
        LAYOUT_COMPUTE_COPY_DEST => (LAYOUT_COPY_DEST, access, sync),
        LAYOUT_SHADER_RESOURCE
        | LAYOUT_DIRECT_SHADER_RESOURCE
        | LAYOUT_GENERIC_READ
        | LAYOUT_DIRECT_GENERIC_READ
        | LAYOUT_COMPUTE_SHADER_RESOURCE
        | LAYOUT_COMPUTE_GENERIC_READ => {
            let layout = match layout {
                LAYOUT_SHADER_RESOURCE | LAYOUT_COMPUTE_SHADER_RESOURCE | LAYOUT_COMPUTE_GENERIC_READ => {
                    LAYOUT_GENERIC_READ
                }
                LAYOUT_DIRECT_SHADER_RESOURCE => LAYOUT_DIRECT_GENERIC_READ,
                _ => layout,
            };
            if sync != SYNC_NONE && access != ACCESS_NO_ACCESS && access & ACCESS_SHADER_RESOURCE != 0 {
                (layout, access | ACCESS_COPY_SOURCE, with_copy(sync))
            } else {
                (layout, access, sync)
            }
        }
        _ => (layout, access, sync),
    };
    // The enhanced-barrier spec requires NONE to pair with NO_ACCESS and
    // ALL to stand alone. Widen malformed title scopes conservatively.
    let sync = if sync & SYNC_ALL != 0 || (sync == SYNC_NONE && access != ACCESS_NO_ACCESS) {
        SYNC_ALL
    } else {
        sync
    };
    (layout, access, sync)
}

/// A side ([`side`], [`after_side_for`]) of an entry on a texture that
/// `crate::poolsrv` takes: the title's layout for shader reads is the direct
/// queue's own, not the general one, which holds no copy's read. A function
/// of `title`, the title's layout, alone, so that entries that agree with one
/// another in the title's layouts do in the host's.
fn exact_read(title: u32, (layout, access, sync): (u32, u32, u32)) -> (u32, u32, u32) {
    if !matches!(title, LAYOUT_SHADER_RESOURCE | LAYOUT_DIRECT_SHADER_RESOURCE | LAYOUT_COMPUTE_SHADER_RESOURCE) {
        return (layout, access, sync);
    }
    let sync = match sync & !SYNC_COPY {
        // (No sync goes with no access alone.)
        SYNC_NONE if sync != SYNC_NONE => SYNC_ALL,
        sync => sync,
    };
    (LAYOUT_DIRECT_SHADER_RESOURCE, access & !ACCESS_COPY_SOURCE, sync)
}

/// The after-side of a title texture entry on the host.
///
/// `SyncAfter = NONE` forbids even a copy of the subresource later in the
/// same `ExecuteCommandLists` call (Debug Layer ID 1417). Submission cuts can
/// separate lists, not commands already recorded in one list: for example,
/// [`title_groups`] records a depth-to-UAV twin copy *after* the title's
/// barrier, reading the original depth texture. Keep a defined destination
/// accessible to such work. Do not turn an UNDEFINED discard into an access.
/// Return the terminal bit separately: allowing an in-list copy must not
/// allow a later list to reuse this texture in the same execution scope.
#[cfg(test)]
fn after_side(layout: u32, access: u32, sync: u32, depth_unordered: bool) -> ((u32, u32, u32), bool) {
    let (native, terminal, _) = after_side_for(layout, access, sync, depth_unordered, false, true);
    (native, terminal)
}

/// Like `after_side`, parameterized by `narrow_terminal` (`XIAOHU_BARRIER_NARROW_BUFFERS`)
/// and `direct` (whether the host list is DIRECT vs COMPUTE).
///
/// When `narrow_terminal` is enabled and a terminal `SYNC_NONE` texture barrier
/// targets a single-purpose defined layout (such as `RENDER_TARGET`,
/// `UNORDERED_ACCESS`, `DEPTH_STENCIL_WRITE/READ`, `COPY_SOURCE/DEST`,
/// `RESOLVE_SOURCE/DEST`, or `SHADING_RATE_SOURCE`), replaces the fallback
/// `(SYNC_ALL, ACCESS_COMMON)` with [`layout_sync_access`] so the transition
/// stays valid for in-list access without stalling unrelated stages. Multi-access
/// layouts (`COMMON` for depth twins, `GENERIC_READ` for SRV+COPY_SOURCE) stay
/// `(SYNC_ALL, ACCESS_COMMON)`.
fn after_side_for(
    layout: u32,
    access: u32,
    sync: u32,
    depth_unordered: bool,
    narrow_terminal: bool,
    direct: bool,
) -> ((u32, u32, u32), bool, bool) {
    let (layout, access, sync) = side(layout, access, sync, depth_unordered);
    let terminal = sync == SYNC_NONE;
    let (native, narrowed) = if layout != LAYOUT_UNDEFINED && terminal {
        if narrow_terminal {
            let (ns, na) = layout_sync_access(layout);
            let ns = if !direct && ns == (SYNC_ALL_SHADING | SYNC_CLEAR_UNORDERED_ACCESS_VIEW) {
                SYNC_COMPUTE_SHADING | SYNC_CLEAR_UNORDERED_ACCESS_VIEW
            } else if !direct && ns == SYNC_ALL_SHADING {
                SYNC_COMPUTE_SHADING
            } else {
                ns
            };
            let narrowed = ns != SYNC_ALL || na != ACCESS_COMMON;
            ((layout, na, ns), narrowed)
        } else {
            ((layout, ACCESS_COMMON, SYNC_ALL), false)
        }
    } else {
        ((layout, access, sync), false)
    };
    (native, terminal, narrowed)
}

#[cfg(test)]
mod exact_read_tests {
    use super::*;

    #[test]
    fn a_shader_read_is_the_direct_queues_own_with_no_copy_and_all_else_is_as_it_was() {
        for title in [LAYOUT_SHADER_RESOURCE, LAYOUT_DIRECT_SHADER_RESOURCE, LAYOUT_COMPUTE_SHADER_RESOURCE] {
            assert_eq!(
                exact_read(title, side(title, ACCESS_SHADER_RESOURCE, SYNC_PIXEL_SHADING, false)),
                (LAYOUT_DIRECT_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE, SYNC_PIXEL_SHADING)
            );
            assert_eq!(
                exact_read(title, side(title, ACCESS_NO_ACCESS, SYNC_NONE, false)),
                (LAYOUT_DIRECT_SHADER_RESOURCE, ACCESS_NO_ACCESS, SYNC_NONE)
            );
            // Its last barrier in a list: any later work of the layer's.
            let (after, terminal) = after_side(title, ACCESS_NO_ACCESS, SYNC_NONE, false);
            assert!(terminal);
            assert_eq!(exact_read(title, after), (LAYOUT_DIRECT_SHADER_RESOURCE, ACCESS_COMMON, SYNC_ALL));
        }
        for title in [LAYOUT_UNDEFINED, LAYOUT_COMMON, LAYOUT_GENERIC_READ, LAYOUT_RENDER_TARGET, LAYOUT_UNORDERED_ACCESS] {
            let general = side(title, ACCESS_COMMON, SYNC_ALL, false);
            assert_eq!(exact_read(title, general), general);
        }
        assert!(!holds(LAYOUT_DIRECT_SHADER_RESOURCE, ACCESS_COPY_SOURCE), "a copy at a submission is bracketed");
    }
}

/// Whether the next list must start a new `ExecuteCommandLists` call (Debug
/// Layer ID 1417). Each entry names a host copy and its before/after NONE
/// sides; an ordinary access has neither. Compare the whole list against
/// the *previous* lists before adding any of its own accesses. Texture uses
/// need not specify a subresource, so the cut is conservative per host copy.
/// The new scope remembers every access, including a read with no barrier.
///
/// `named` names each host copy once (a list's uses are keyed by it, the
/// copy back's sources are listed once each): an entry found in the scope is
/// then a previous list's, so one pass can look and add together. One named
/// twice could only end a scope early, never miss an end.
#[cfg(test)]
pub(crate) fn scope_cut(
    scope: &mut std::collections::HashMap<usize, bool, impl std::hash::BuildHasher>,
    named: impl IntoIterator<Item = (usize, bool, bool), IntoIter: Clone>,
) -> bool {
    use std::collections::hash_map::Entry;
    let named = named.into_iter();
    debug_assert!(
        {
            let mut seen = std::collections::HashSet::new();
            named.clone().all(|(t, ..)| seen.insert(t))
        },
        "a list names a host copy twice"
    );
    for (t, before_none, after_none) in named.clone() {
        let ends = match scope.entry(t) {
            Entry::Occupied(mut previous) => {
                let ends = *previous.get() || before_none;
                *previous.get_mut() |= after_none;
                ends
            }
            Entry::Vacant(new) => {
                new.insert(after_none);
                false
            }
        };
        if ends {
            // The new scope holds this list's accesses alone: what this
            // pass added so far goes with the old one.
            scope.clear();
            for (t, _, after_none) in named {
                *scope.entry(t).or_insert(false) |= after_none;
            }
            return true;
        }
    }
    false
}

/// Like [`scope_cut`], and additionally cuts the `ExecuteCommandLists` scope
/// when two different alias-pool textures occupy overlapping heap bytes
/// (`PoolSpan::overlaps`) and either the earlier list ended with
/// `SyncAfter = SYNC_NONE` or the incoming list begins with
/// `SyncBefore = SYNC_NONE`. Without this cross-resource span check, split
/// barriers releasing texture A (`-> UNDEFINED, SyncAfter = NONE`) and taking
/// overlapping texture B (`UNDEFINED -> ..., SyncBefore = NONE`) in adjacent
/// lists execute concurrently inside the same `ExecuteCommandLists` call.
pub(crate) fn scope_cut_with_spans(
    scope: &mut std::collections::HashMap<usize, bool, impl std::hash::BuildHasher>,
    spans: &mut Vec<(crate::poolheap::PoolSpan, bool)>,
    named: impl IntoIterator<Item = (usize, bool, bool, Option<crate::poolheap::PoolSpan>), IntoIter: Clone>,
) -> bool {
    let named = named.into_iter();
    let cut = named.clone().any(|(t, before_none, _, span)| {
        if scope
            .get(&t)
            .is_some_and(|after_none| *after_none || before_none)
        {
            return true;
        }
        if let Some(span) = span
            && span.has_overlap
        {
            return spans
                .iter()
                .any(|&(prev_span, prev_after_none)| prev_span.overlaps(span) && (prev_after_none || before_none));
        }
        false
    });
    if cut {
        scope.clear();
        spans.clear();
    }
    for (t, _, after_none, span) in named {
        *scope.entry(t).or_insert(false) |= after_none;
        if let Some(span) = span
            && span.has_overlap
        {
            if let Some(entry) = spans.iter_mut().find(|(s, _)| *s == span) {
                entry.1 |= after_none;
            } else {
                spans.push((span, after_none));
            }
        }
    }
    cut
}

/// The layout a title texture's host texture is made in for the layout the
/// title creates it with ([`side`]'s; a texture the title creates in no
/// layout, a member of its alias pool, in the common one: the first
/// barrier that names it leaves UNDEFINED, which any layout may be left
/// as).
pub(crate) fn made_in(layout: u32, depth_unordered: bool) -> u32 {
    match side(layout, ACCESS_COMMON, SYNC_ALL, depth_unordered).0 {
        LAYOUT_UNDEFINED => LAYOUT_COMMON,
        layout => layout,
    }
}

/// A legacy resource state the title creates a texture in, as the layout
/// the enhanced barriers specification gives a texture created in it.
pub(crate) fn state_layout(state: u32) -> u32 {
    match crate::host::texture_state(state) {
        0 => LAYOUT_COMMON,
        0x4 => LAYOUT_RENDER_TARGET,
        0x8 => LAYOUT_UNORDERED_ACCESS,
        0x10 => LAYOUT_DEPTH_STENCIL_WRITE,
        0x20 => LAYOUT_DEPTH_STENCIL_READ,
        0x40 | 0x80 | 0xc0 => LAYOUT_SHADER_RESOURCE,
        0x400 => LAYOUT_COPY_DEST,
        0x800 => LAYOUT_COPY_SOURCE,
        0x1000 => LAYOUT_RESOLVE_DEST,
        0x2000 => LAYOUT_RESOLVE_SOURCE,
        0x100_0000 => LAYOUT_SHADING_RATE_SOURCE,
        // Several read states together: with the depth read, the direct
        // queue's (every host queue is one), which holds it.
        state if state & 0x20 != 0 => LAYOUT_DIRECT_GENERIC_READ,
        _ => LAYOUT_GENERIC_READ,
    }
}

/// Whether a texture in host layout `layout` may be used with `access`
/// (one of COPY_SOURCE, COPY_DEST, SHADER_RESOURCE) with no change of
/// layout, by the specification's table of the accesses each layout is
/// compatible with.
pub(crate) fn holds(layout: u32, access: u32) -> bool {
    match access {
        ACCESS_SHADER_RESOURCE => matches!(layout, 0 | 1 | 6 | 18 | 19 | 21 | 24 | 25 | 27),
        ACCESS_COPY_SOURCE => matches!(layout, 0 | 1 | 7 | 18 | 19 | 22 | 24 | 25 | 28),
        ACCESS_COPY_DEST => matches!(layout, 0 | 8 | 18 | 23 | 24 | 29),
        _ => false,
    }
}

/// Visit just the flattened indices covered by a host barrier in plane order.
pub(crate) fn for_subresources(shape: [u32; 3], sub: [u32; 6], mut visit: impl FnMut(u32)) {
    let [mips, slices, planes] = shape;
    let Some(total) = mips.checked_mul(slices).and_then(|n| n.checked_mul(planes)) else {
        return;
    };
    if sub[1] == 0 {
        if sub[0] == u32::MAX {
            (0..total).for_each(visit);
        } else if sub[0] < total {
            visit(sub[0]);
        }
        return;
    }
    let range = |at: usize, limit| sub[at]..sub[at].saturating_add(sub[at + 1]).min(limit);
    for plane in range(4, planes) {
        for slice in range(2, slices) {
            for mip in range(0, mips) {
                visit((plane * slices + slice) * mips + mip);
            }
        }
    }
}

/// Whether `D3D12_BARRIER_SUBRESOURCE_RANGE` `sub` covers flattened
/// `subresource` on a texture of `shape = [mips, slices, planes]`.
pub(crate) fn subresource_in_range(shape: [u32; 3], sub: [u32; 6], subresource: u32) -> bool {
    let [mips, slices, planes] = shape;
    let Some(total) = mips.checked_mul(slices).and_then(|n| n.checked_mul(planes)) else {
        return false;
    };
    if subresource >= total {
        return false;
    }
    if sub[1] == 0 {
        return sub[0] == u32::MAX || sub[0] == subresource;
    }
    let mip = subresource % mips;
    let slice = (subresource / mips) % slices;
    let plane = subresource / (mips * slices);
    mip >= sub[0]
        && mip < sub[0].saturating_add(sub[1])
        && slice >= sub[2]
        && slice < sub[2].saturating_add(sub[3])
        && plane >= sub[4]
        && plane < sub[4].saturating_add(sub[5])
}

/// Resolves the current host layout of flattened `subresource` starting from
/// `initial` and applying barrier `(sub, layout)` entries in recording order.
pub(crate) fn resolve_subresource_layout(
    shape: [u32; 3],
    initial: u32,
    entries: impl IntoIterator<Item = ([u32; 6], u32)>,
    subresource: u32,
) -> Option<u32> {
    let [mips, slices, planes] = shape;
    let total = mips.checked_mul(slices)?.checked_mul(planes)?;
    if subresource >= total {
        return None;
    }
    let mut layout = initial;
    for (sub, stated) in entries {
        if subresource_in_range(shape, sub, subresource) {
            layout = stated;
        }
    }
    Some(layout)
}

/// The texture barriers that take host texture `texture` of a title
/// texture, at a submission (ahead of or behind its lists: the layouts it
/// has are those of the lists submitted, `HostTexture::layouts`), to a
/// layout in which a list of the layer's may use it with `access`
/// ([`ACCESS_COPY_SOURCE`], [`ACCESS_COPY_DEST`] or, for a shader of the
/// layer's that reads it, [`ACCESS_SHADER_RESOURCE`]), and those that take
/// it back: none for a subresource whose layout holds the access. One in
/// no layout (the title's last barrier left it UNDEFINED) is taken from
/// and back to UNDEFINED with no access, as the specification asks.
pub(crate) fn bracket(texture: &crate::resource::HostTexture, access: u32) -> (Vec<Texture>, Vec<Texture>) {
    let (there, back, _) = bracket_for_queue(texture, access);
    (there, back)
}

/// Include queue compatibility even for subresources that need no transition.
pub(crate) fn bracket_for_queue(texture: &crate::resource::HostTexture, access: u32) -> (Vec<Texture>, Vec<Texture>, bool) {
    let mut layouts = texture.layouts();
    let mut compute = true;
    // Readable ranges still constrain the queue. Filter the snapshot in
    // place so both outputs have an exact size without repeating holds.
    layouts.retain(|&(_, layout)| {
        compute &= is_native_compute_layout(layout);
        !holds(layout, access)
    });
    let mut there = Vec::with_capacity(layouts.len());
    let mut back = Vec::with_capacity(layouts.len());
    for (sub, layout) in layouts {
        let [to, from] = around(&texture.texture, sub, layout, access);
        there.push(to);
        back.push(from);
    }
    if crate::perf_flags::scoped_barriers() && there.len() > 1 {
        let shape = texture.shape();
        merge_texture_runs(&mut there, |_| Some(shape));
        merge_texture_runs(&mut back, |_| Some(shape));
    }
    #[cfg(feature = "diagnostics")]
    stats::add(stats::BRACKETS, there.len() as u64);
    (there, back, compute)
}

/// Tightest layout-compatible `(sync, access)` pair for a texture resting in
/// host layout `layout` (DirectX-Specs `D3D12EnhancedBarriers.md`).
///
/// Single-purpose layouts narrow both sync and access to the only stage/access
/// legal in that layout; `LAYOUT_UNDEFINED` uses `(SYNC_NONE, ACCESS_NO_ACCESS)`;
/// multi-access layouts (`COMMON`, `GENERIC_READ`, and any unknown layout)
/// stay conservative `(SYNC_ALL, ACCESS_COMMON)` so no barrier names an access
/// bit incompatible with a texture's format or resource flags.
pub(crate) fn layout_sync_access(layout: u32) -> (u32, u32) {
    match layout {
        LAYOUT_UNDEFINED => (SYNC_NONE, ACCESS_NO_ACCESS),
        LAYOUT_RENDER_TARGET => (SYNC_RENDER_TARGET, ACCESS_RENDER_TARGET),
        LAYOUT_UNORDERED_ACCESS | LAYOUT_DIRECT_UNORDERED_ACCESS => {
            (SYNC_ALL_SHADING | SYNC_CLEAR_UNORDERED_ACCESS_VIEW, ACCESS_UNORDERED_ACCESS)
        }
        LAYOUT_COMPUTE_UNORDERED_ACCESS => {
            (SYNC_COMPUTE_SHADING | SYNC_CLEAR_UNORDERED_ACCESS_VIEW, ACCESS_UNORDERED_ACCESS)
        }
        LAYOUT_DEPTH_STENCIL_WRITE => (SYNC_DEPTH_STENCIL, ACCESS_DEPTH_STENCIL_WRITE | ACCESS_DEPTH_STENCIL_READ),
        LAYOUT_DEPTH_STENCIL_READ => (SYNC_DEPTH_STENCIL, ACCESS_DEPTH_STENCIL_READ),
        LAYOUT_SHADER_RESOURCE | LAYOUT_DIRECT_SHADER_RESOURCE => (SYNC_ALL_SHADING, ACCESS_SHADER_RESOURCE),
        LAYOUT_COMPUTE_SHADER_RESOURCE => (SYNC_COMPUTE_SHADING, ACCESS_SHADER_RESOURCE),
        LAYOUT_COPY_SOURCE | LAYOUT_DIRECT_COPY_SOURCE | LAYOUT_COMPUTE_COPY_SOURCE => {
            (SYNC_COPY, ACCESS_COPY_SOURCE)
        }
        LAYOUT_COPY_DEST | LAYOUT_DIRECT_COPY_DEST | LAYOUT_COMPUTE_COPY_DEST => (SYNC_COPY, ACCESS_COPY_DEST),
        LAYOUT_RESOLVE_SOURCE => (SYNC_RESOLVE, ACCESS_RESOLVE_SOURCE),
        LAYOUT_RESOLVE_DEST => (SYNC_RESOLVE, ACCESS_RESOLVE_DEST),
        LAYOUT_SHADING_RATE_SOURCE => (SYNC_PIXEL_SHADING, ACCESS_SHADING_RATE_SOURCE),
        _ => (SYNC_ALL, ACCESS_COMMON),
    }
}

/// Whether `textures` contains at least one adjacent pair of entries targeting
/// the same resource with identical `(sync, access, layout, flags)` that
/// [`merge_texture_runs`] may be able to coalesce.
fn has_adjacent_same_resource(textures: &[Texture]) -> bool {
    textures.windows(2).any(|w| {
        w[0].resource == w[1].resource
            && w[0].sync == w[1].sync
            && w[0].access == w[1].access
            && w[0].layout == w[1].layout
            && w[0].flags == w[1].flags
    })
}

/// Converts a single-subresource barrier range `[idx, 0, ..]` into an explicit
/// `[mip, 1, slice, 1, plane, 1]` box using `shape = [mips, slices, planes]`,
/// leaving explicit ranges (`NumMipLevels > 0`) as they are.
fn sub_range_to_box(sub: [u32; 6], shape: [u32; 3]) -> Option<[u32; 6]> {
    let [mips, slices, planes] = shape;
    if mips == 0 || slices == 0 || planes == 0 {
        return None;
    }
    if sub[1] > 0 {
        return (sub[3] > 0 && sub[5] > 0).then_some(sub);
    }
    if sub[0] == ALL_SUBRESOURCES {
        return None;
    }
    let total = mips.checked_mul(slices)?.checked_mul(planes)?;
    if sub[0] >= total {
        return None;
    }
    let mip = sub[0] % mips;
    let slice = (sub[0] / mips) % slices;
    let plane = sub[0] / (mips * slices);
    Some([mip, 1, slice, 1, plane, 1])
}

/// Merges two explicit subresource boxes (`NumMipLevels > 0`) when they are
/// exact duplicates or contiguous along exactly one axis (mip, array slice,
/// or plane) with identical spans on the other two axes.
fn merge_explicit_boxes(a: [u32; 6], b: [u32; 6]) -> Option<[u32; 6]> {
    if a == b {
        return Some(a);
    }
    if a[1] == 0 || b[1] == 0 || a[3] == 0 || b[3] == 0 || a[5] == 0 || b[5] == 0 {
        return None;
    }
    // Contiguous mips (same slice and plane spans).
    if a[2..6] == b[2..6] {
        if a[0].checked_add(a[1]) == Some(b[0]) {
            return Some([a[0], a[1].checked_add(b[1])?, a[2], a[3], a[4], a[5]]);
        }
        if b[0].checked_add(b[1]) == Some(a[0]) {
            return Some([b[0], a[1].checked_add(b[1])?, a[2], a[3], a[4], a[5]]);
        }
    }
    // Contiguous array slices (same mip and plane spans).
    if a[0..2] == b[0..2] && a[4..6] == b[4..6] {
        if a[2].checked_add(a[3]) == Some(b[2]) {
            return Some([a[0], a[1], a[2], a[3].checked_add(b[3])?, a[4], a[5]]);
        }
        if b[2].checked_add(b[3]) == Some(a[2]) {
            return Some([a[0], a[1], b[2], a[3].checked_add(b[3])?, a[4], a[5]]);
        }
    }
    // Contiguous planes (same mip and slice spans).
    if a[0..4] == b[0..4] {
        if a[4].checked_add(a[5]) == Some(b[4]) {
            return Some([a[0], a[1], a[2], a[3], a[4], a[5].checked_add(b[5])?]);
        }
        if b[4].checked_add(b[5]) == Some(a[4]) {
            return Some([a[0], a[1], a[2], a[3], b[4], a[5].checked_add(b[5])?]);
        }
    }
    None
}

/// Merges two adjacent `D3D12_BARRIER_SUBRESOURCE_RANGE`s of the same resource
/// with identical `(sync, access, layout, flags)` when provably equivalent.
fn merge_adjacent_sub_ranges(
    a: [u32; 6],
    b: [u32; 6],
    shape: impl FnOnce() -> Option<[u32; 3]>,
) -> Option<[u32; 6]> {
    if a == b {
        return Some(a);
    }
    if (a[1] == 0 && a[0] == ALL_SUBRESOURCES) || (b[1] == 0 && b[0] == ALL_SUBRESOURCES) {
        return Some(WHOLE);
    }
    if a[1] > 0 && b[1] > 0 {
        let merged = merge_explicit_boxes(a, b)?;
        if let Some([mips, slices, planes]) = shape()
            && merged == [0, mips, 0, slices, 0, planes]
        {
            return Some(WHOLE);
        }
        return Some(merged);
    }
    let dims = shape()?;
    let ba = sub_range_to_box(a, dims)?;
    let bb = sub_range_to_box(b, dims)?;
    let merged = merge_explicit_boxes(ba, bb)?;
    let [mips, slices, planes] = dims;
    if merged == [0, mips, 0, slices, 0, planes] {
        Some(WHOLE)
    } else {
        Some(merged)
    }
}

/// Merges adjacent same-resource texture barriers within one `Barrier` call
/// when they share `(sync, access, layout, flags)` and cover duplicate or
/// contiguous subresource spans (folding multi-axis spans such as all mips of
/// consecutive slices into one box or [`WHOLE`]).
fn merge_texture_runs(
    textures: &mut Vec<Texture>,
    mut shape_of: impl FnMut(*mut core::ffi::c_void) -> Option<[u32; 3]>,
) {
    if textures.len() <= 1 {
        return;
    }
    let mut write = 0usize;
    for read in 0..textures.len() {
        let next = textures[read];
        textures[write] = next;
        write += 1;
        while write >= 2 {
            let b = textures[write - 1];
            let a = textures[write - 2];
            if a.resource == b.resource
                && a.sync == b.sync
                && a.access == b.access
                && a.layout == b.layout
                && a.flags == b.flags
                && let Some(merged_sub) = merge_adjacent_sub_ranges(a.sub, b.sub, || shape_of(a.resource))
            {
                textures[write - 2].sub = merged_sub;
                write -= 1;
            } else {
                break;
            }
        }
    }
    textures.truncate(write);
}

/// Whether `layout` is legal as a target texture layout on a
/// `D3D12_COMMAND_LIST_TYPE_COMPUTE` command list under Enhanced Barriers.
pub(crate) fn is_compute_layout(layout: u32) -> bool {
    matches!(
        layout,
        LAYOUT_UNDEFINED
            | LAYOUT_COMMON
            | LAYOUT_GENERIC_READ
            | LAYOUT_UNORDERED_ACCESS
            | LAYOUT_SHADER_RESOURCE
            | LAYOUT_COPY_SOURCE
            | LAYOUT_COPY_DEST
            | LAYOUT_COMPUTE_COMMON
            | LAYOUT_COMPUTE_GENERIC_READ
            | LAYOUT_COMPUTE_UNORDERED_ACCESS
            | LAYOUT_COMPUTE_SHADER_RESOURCE
            | LAYOUT_COMPUTE_COPY_SOURCE
            | LAYOUT_COMPUTE_COPY_DEST
    )
}

/// The barrier that initialises every subresource of `texture`, a
/// texture placed in a heap and not used yet, in host layout `layout`, the
/// one it was made in: from the undefined layout with the discard flag
/// (`XIAOHU_ALIAS_INIT`).
pub(crate) fn discard_whole(texture: &ID3D12Resource, layout: u32) -> Texture {
    discard_whole_raw(texture.as_raw(), layout)
}

fn discard_whole_raw(resource: *mut std::ffi::c_void, layout: u32) -> Texture {
    // D3D12_TEXTURE_BARRIER_FLAG_DISCARD (d3d12.h).
    const DISCARD: u32 = 0x1;
    let target_layout = if layout == LAYOUT_UNDEFINED { LAYOUT_COMMON } else { layout };
    Texture {
        sync: [SYNC_NONE, SYNC_ALL],
        access: [ACCESS_NO_ACCESS, ACCESS_COMMON],
        layout: [LAYOUT_UNDEFINED, target_layout],
        resource,
        sub: WHOLE,
        flags: DISCARD,
    }
}

/// Records a full global drain (`SYNC_ALL`/`ACCESS_COMMON`) followed by
/// `discard_whole` texture barriers into `list`.
///
/// The leading global drain guarantees that any prior GPU reads/writes to
/// overlapping alias-pool members on this queue finish before the `SYNC_NONE`
/// `UNDEFINED -> initial_layout` discards execute.
pub(crate) fn record_discard_init(list: &ID3D12GraphicsCommandList, barriers: &[Texture]) {
    if barriers.is_empty() {
        return;
    }
    match list.cast::<ID3D12GraphicsCommandList7>() {
        Ok(list7) => {
            record(&list7, &[FULL], &[]);
            record(&list7, &[], barriers);
        }
        Err(e) => crate::host::fail(format_args!("a host list is no ID3D12GraphicsCommandList7 ({e})")),
    }
}

/// The two barriers that take the subresources `sub` of `texture` from
/// `layout` to the layout of `access` ([`ACCESS_COPY_SOURCE`],
/// [`ACCESS_COPY_DEST`], [`ACCESS_SHADER_RESOURCE`] or
/// [`ACCESS_UNORDERED_ACCESS`]) and back.
pub(crate) fn around(texture: &ID3D12Resource, sub: [u32; 6], layout: u32, access: u32) -> [Texture; 2] {
    use windows::core::Interface;
    around_raw(texture.as_raw(), sub, layout, access, crate::perf_flags::scoped_barriers())
}

fn around_raw(
    resource: *mut core::ffi::c_void,
    sub: [u32; 6],
    layout: u32,
    access: u32,
    scoped: bool,
) -> [Texture; 2] {
    let (to, used) = match access {
        ACCESS_COPY_DEST => (LAYOUT_COPY_DEST, SYNC_COPY),
        ACCESS_SHADER_RESOURCE => (LAYOUT_SHADER_RESOURCE, SYNC_ALL_SHADING),
        ACCESS_UNORDERED_ACCESS => (LAYOUT_UNORDERED_ACCESS, SYNC_COMPUTE_SHADING),
        _ => (LAYOUT_COPY_SOURCE, SYNC_COPY),
    };
    // (UNDEFINED holds no access, and is left and entered with no sync.)
    let (sync, held) = if scoped {
        layout_sync_access(layout)
    } else if layout == LAYOUT_UNDEFINED {
        (SYNC_NONE, ACCESS_NO_ACCESS)
    } else {
        (SYNC_ALL, ACCESS_COMMON)
    };
    [
        Texture { sync: [sync, used], access: [held, access], layout: [layout, to], resource, sub, flags: 0 },
        Texture { sync: [used, sync], access: [access, held], layout: [to, layout], resource, sub, flags: 0 },
    ]
}

/// Diagnostics (the pass recorder's and the capture's copies inside a
/// title list): the two barriers around a copy out of the first
/// subresource of title texture `texture` where a command of the title's
/// in the list just used it with legacy state `last`
/// (`crate::host::HostList::last_use`), by the layout that use needs: a
/// target's, an unordered access view's, a written depth plane's. None
/// where the layout holds the copy's read: any use that reads the texture
/// through a shader's view ([`side`]), and unordered access to a depth
/// texture, which is its twin's. (Not told apart: a depth view that
/// writes the stencil plane alone, which has the depth plane in a read
/// layout; a depth view that writes no plane and is not sampled, whose
/// layout, DEPTH_STENCIL_READ, does not hold the copy's read.)
pub(crate) fn read_first(texture: &ID3D12Resource, last: u32, depth: bool) -> Option<[Texture; 2]> {
    let layout = match last {
        0x4 => LAYOUT_RENDER_TARGET,
        0x8 if !depth => LAYOUT_UNORDERED_ACCESS,
        0x10 => LAYOUT_DEPTH_STENCIL_WRITE,
        _ => return None,
    };
    Some(around(texture, [0, 0, 0, 0, 0, 0], layout, ACCESS_COPY_SOURCE))
}

/// For a texture `crate::poolsrv` takes: the layout the use `last`
/// ([`read_first`]) needs, where the list itself has no barrier of the
/// texture. None where no list submitted has taken it out of the layout it
/// was made in: a placed view, which rests there.
pub(crate) fn used_in(copy: &crate::resource::HostTexture, last: u32) -> Option<u32> {
    if copy.layout_of(0) == Some(LAYOUT_COMMON) {
        return None;
    }
    match last {
        0x4 => Some(LAYOUT_RENDER_TARGET),
        0x8 => Some(LAYOUT_UNORDERED_ACCESS),
        // (The shaders' read states, alone or with others.)
        last if last & 0xc0 != 0 => Some(LAYOUT_DIRECT_SHADER_RESOURCE),
        _ => None,
    }
}

/// The read is named by its sync alone in the first: D3D12 takes no access
/// but any after any.
pub(crate) fn global_compute_read() -> [Global; 2] {
    [
        Global { sync: [SYNC_ALL, SYNC_COMPUTE_SHADING], access: [ACCESS_COMMON, ACCESS_COMMON] },
        Global { sync: [SYNC_COMPUTE_SHADING, SYNC_ALL], access: [ACCESS_SHADER_RESOURCE, ACCESS_COMMON] },
    ]
}

/// Post-dispatch global barrier for a compute pass that both reads title SRVs
/// and writes a title UAV: flushes both reads and UAV writes to later work.
pub(crate) fn global_compute_rw_behind() -> Global {
    Global { sync: [SYNC_COMPUTE_SHADING, SYNC_ALL], access: [ACCESS_COMMON, ACCESS_COMMON] }
}

/// One `Barrier` call of the global barrier `global` (none for a pass that
/// reads no texture of the title's) and the texture barriers `textures` (none
/// is fine) into `list`.
pub(crate) fn record_global(list: &HostList, global: Option<&Global>, textures: &[Texture]) {
    list.noted_barrier();
    #[cfg(feature = "diagnostics")]
    other_barrier(list);
    record(&list.list7, global.map_or(&[], std::slice::from_ref), textures);
}

/// One `Barrier` call of the texture barriers `barriers` into `list`, a
/// list of the layer's own (nothing for none).
pub(crate) fn record_textures(list: &ID3D12GraphicsCommandList, barriers: &[Texture]) {
    if barriers.is_empty() {
        return;
    }
    match list.cast::<ID3D12GraphicsCommandList7>() {
        Ok(list7) => record(&list7, &[], barriers),
        Err(e) => crate::host::fail(format_args!("a host list is no ID3D12GraphicsCommandList7 ({e})")),
    }
}

/// The barriers that take the whole of a depth texture from the common
/// layout to DEPTH_STENCIL_WRITE and back: around the pass that draws a
/// depth plane's twin into the plane (`crate::host::HostList::twin_out`),
/// where an entry takes the whole texture out of UNORDERED_ACCESS.
pub(crate) fn depth_written(texture: &crate::resource::HostTexture) -> [Texture; 2] {
    use windows::core::Interface;
    let resource = texture.texture.as_raw();
    let (common, write) = (LAYOUT_COMMON, LAYOUT_DEPTH_STENCIL_WRITE);
    [
        Texture {
            sync: [SYNC_ALL, SYNC_DEPTH_STENCIL],
            access: [ACCESS_COMMON, ACCESS_DEPTH_STENCIL_WRITE],
            layout: [common, write],
            resource,
            sub: WHOLE,
            flags: 0,
        },
        Texture {
            sync: [SYNC_DEPTH_STENCIL, SYNC_ALL],
            access: [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_COMMON],
            layout: [write, common],
            resource,
            sub: WHOLE,
            flags: 0,
        },
    ]
}

/// The barrier between a copy into the whole of a depth texture in the
/// common layout and a copy out of it (`crate::host::HostList::fill_twin`).
pub(crate) fn depth_copied(texture: &crate::resource::HostTexture) -> Texture {
    use windows::core::Interface;
    Texture {
        sync: [SYNC_COPY, SYNC_COPY],
        access: [ACCESS_COPY_DEST, ACCESS_COPY_SOURCE],
        layout: [LAYOUT_COMMON, LAYOUT_COMMON],
        resource: texture.texture.as_raw(),
        sub: WHOLE,
        flags: 0,
    }
}

/// The barriers around a copy into (`into`) or out of the whole of a depth
/// texture between a list's commands or ahead of them (`crate::twin_late`): it
/// stands in the common layout, or (`target`) in that of depth targets, and is
/// taken to the common one for the copy.
pub(crate) fn around_depth_copy(texture: &crate::resource::HostTexture, target: bool, into: bool) -> [Texture; 2] {
    use windows::core::Interface;
    around_depth_copy_raw(texture.texture.as_raw(), target, into)
}

fn around_depth_copy_raw(resource: *mut core::ffi::c_void, target: bool, into: bool) -> [Texture; 2] {
    let copy = if into { ACCESS_COPY_DEST } else { ACCESS_COPY_SOURCE };
    let (layout, sync, access) = if target {
        // (Draws may only test against it, and read it then.)
        (LAYOUT_DEPTH_STENCIL_WRITE, SYNC_ALL, ACCESS_DEPTH_STENCIL_WRITE | ACCESS_DEPTH_STENCIL_READ)
    } else {
        (LAYOUT_COMMON, SYNC_ALL, ACCESS_COMMON)
    };
    let barrier = |sync, access, layout| Texture { sync, access, layout, resource, sub: WHOLE, flags: 0 };
    [
        barrier([sync, SYNC_COPY], [access, copy], [layout, LAYOUT_COMMON]),
        barrier([SYNC_COPY, sync], [copy, access], [LAYOUT_COMMON, layout]),
    ]
}

#[cfg(test)]
#[test]
fn a_late_twin_copy_puts_the_depth_texture_back() {
    for target in [false, true] {
        for into in [false, true] {
            let [there, back] = around_depth_copy_raw(std::ptr::null_mut(), target, into);
            assert_eq!(there.layout, [back.layout[1], back.layout[0]]);
            assert_eq!(there.sync, [back.sync[1], back.sync[0]]);
            assert_eq!(there.access, [back.access[1], back.access[0]]);
            assert_eq!(there.layout, [if target { LAYOUT_DEPTH_STENCIL_WRITE } else { LAYOUT_COMMON }, LAYOUT_COMMON]);
            // Any draw behind it waits for the copy, one that only tests the depth too.
            let seen_by = if target { ACCESS_DEPTH_STENCIL_WRITE | ACCESS_DEPTH_STENCIL_READ } else { ACCESS_COMMON };
            assert_eq!((back.sync[1], back.access[1]), (SYNC_ALL, seen_by));
        }
    }
}

/// Copyback brackets are generated by `around_raw`. A layout belonging to
/// graphics must be transitioned there, even for a compute writer.
pub(crate) fn compute_copy(b: &Texture) -> bool {
    compute_layouts(b.layout)
        && b.sync.iter().all(|&s| matches!(s, SYNC_NONE | SYNC_ALL | SYNC_COPY))
        && b.access.iter().all(|&a| matches!(a, ACCESS_NO_ACCESS | ACCESS_COMMON | ACCESS_COPY_SOURCE | ACCESS_COPY_DEST))
}

/// Both endpoints must be legal on the compute queue.
pub(crate) fn compute_layouts(layout: [u32; 2]) -> bool {
    layout.into_iter().all(is_native_compute_layout)
}

fn is_native_compute_layout(layout: u32) -> bool {
    matches!(
        layout,
        LAYOUT_UNDEFINED
            | LAYOUT_COMMON
            | LAYOUT_GENERIC_READ
            | LAYOUT_UNORDERED_ACCESS
            | LAYOUT_SHADER_RESOURCE
            | LAYOUT_COPY_SOURCE
            | LAYOUT_COPY_DEST
    )
}

/// Check one retained record from the deferred stream before creating its
/// native list. Discards may need a pooled texture cleared on graphics, and
/// depth twins can insert a draw even for an otherwise legal UAV scope.
pub(crate) fn compute_record(kind: u32, words: &[u64]) -> bool {
    let pair = |v: u64| [v as u32, (v >> 32) as u32];
    let [sync, access, tail @ ..] = words else { return false };
    if !is_native_compute_global(Global { sync: pair(*sync), access: pair(*access) }) {
        return false;
    }
    match (kind, tail) {
        (0 | GROUP_BUFFER, _) => true,
        (GROUP_TEXTURE, [layout, resource, ..]) => {
            let layout = pair(*layout);
            !layout.contains(&LAYOUT_UNDEFINED)
                && compute_layouts(layout)
                && !crate::resource::depth_and_unordered(*resource as crate::object::This)
        }
        _ => false,
    }
}

/// [`compute_record`] of every barrier of the title's call `(count, groups)`.
pub(crate) fn compute_groups(count: u32, groups: *const u8) -> bool {
    if groups.is_null() || count > MOST_GROUPS {
        return false;
    }
    // SAFETY: the title passes `count` groups.
    let groups = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
    groups.iter().filter(|g| g.count != 0).all(|g| {
        let bytes = match g.kind {
            0 => size_of::<Global>(),
            GROUP_BUFFER => size_of::<BufferRecord>(),
            GROUP_TEXTURE => size_of::<TextureRecord>(),
            _ => return false,
        };
        if g.records.is_null() || g.count > MOST_RECORDS {
            return false;
        }
        // SAFETY: the group holds `count` records of whole, aligned words.
        let words = unsafe { std::slice::from_raw_parts(g.records.cast::<u64>(), bytes / 8 * g.count as usize) };
        words.chunks_exact(bytes / 8).all(|record| compute_record(g.kind, record))
    })
}

#[test]
fn a_call_goes_on_a_compute_list_only_as_a_whole() {
    let texture = |layout: [u32; 2]| TextureRecord {
        sync: [SYNC_COMPUTE_SHADING; 2],
        access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        layout,
        resource: 0,
        sub: [u32::MAX, 0, 0, 0, 0, 0],
        flags: 0,
        _pad: 0,
    };
    let good = [texture([LAYOUT_UNORDERED_ACCESS, LAYOUT_SHADER_RESOURCE]); 2];
    let mixed = [good[0], texture([LAYOUT_RENDER_TARGET, LAYOUT_SHADER_RESOURCE])];
    let group = |records: &[TextureRecord]| Group { kind: GROUP_TEXTURE, count: 2, records: records.as_ptr().cast() };
    let asks = |groups: &[Group]| compute_groups(groups.len() as u32, groups.as_ptr().cast());
    assert!(asks(&[group(&good)]));
    assert!(!asks(&[group(&good), group(&mixed)]));
    assert!(!asks(&[Group { records: std::ptr::null(), ..group(&good) }]));
    assert!(!compute_groups(1, std::ptr::null()));
}

/// A piece of a lane begins (`crate::lanes`): behind what the pieces before it
/// wrote on its queue. The title's barrier between them may stand in a list that
/// went to the graphics queue.
pub(crate) fn piece_begins(list: &HostList) {
    let g = Global {
        sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING | SYNC_EXECUTE_INDIRECT],
        access: [
            ACCESS_UNORDERED_ACCESS,
            ACCESS_UNORDERED_ACCESS | ACCESS_SHADER_RESOURCE | ACCESS_INDIRECT_ARGUMENT,
        ],
    };
    list.noted_barrier();
    record(&list.list7, &[g], &[]);
    dirty_stages::observe_global(list, g);
}

/// A piece of a lane that may outlast its submission ends: the title's own compute
/// may be next on the queue, and has no barrier for it, since on the title's side
/// the piece ran on another queue. For whatever that begins with: a copy, a clear
/// or a structure build too.
pub(crate) fn piece_ends(list: &HostList) {
    let g = Global { sync: [SYNC_COMPUTE_SHADING, SYNC_ALL], access: [ACCESS_UNORDERED_ACCESS, ACCESS_COMMON] };
    list.noted_barrier();
    record(&list.list7, &[g], &[]);
    dirty_stages::observe_global(list, g);
}

/// For a layout of the graphics queue's own in which programs may use a texture,
/// the one that both queues know and that holds the same use by programs.
pub(crate) fn both_queues(layout: u32) -> Option<u32> {
    match layout {
        LAYOUT_DIRECT_COMMON => Some(LAYOUT_COMMON),
        LAYOUT_DIRECT_GENERIC_READ => Some(LAYOUT_GENERIC_READ),
        LAYOUT_DIRECT_UNORDERED_ACCESS => Some(LAYOUT_UNORDERED_ACCESS),
        LAYOUT_DIRECT_SHADER_RESOURCE => Some(LAYOUT_SHADER_RESOURCE),
        _ => None,
    }
}

/// For a texture with its subresources in `layouts`: the barriers of the graphics
/// queue that take them ahead of a piece of a lane to layouts of both queues, and
/// those behind it back ([`both_queues`]). None for what stands in another layout.
pub(crate) fn around_piece(texture: *mut core::ffi::c_void, layouts: &[u32]) -> Vec<[Texture; 2]> {
    let pair = |sub: [u32; 6], layout: u32| {
        let both = both_queues(layout)?;
        let to = |layout| Texture {
            sync: [SYNC_ALL, SYNC_ALL],
            access: [ACCESS_COMMON, ACCESS_COMMON],
            layout,
            resource: texture,
            sub,
            flags: 0,
        };
        Some([to([layout, both]), to([both, layout])])
    };
    match layouts {
        [first, rest @ ..] if rest.iter().all(|l| l == first) => pair(WHOLE, *first).into_iter().collect(),
        _ => layouts.iter().zip(0..).filter_map(|(&layout, index)| pair([index, 0, 0, 0, 0, 0], layout)).collect(),
    }
}

#[test]
fn a_texture_goes_to_a_layout_of_both_queues_and_back_as_it_was() {
    let around = |layouts: &[u32]| around_piece(std::ptr::null_mut(), layouts);
    for own in 0..=30 {
        let Some(both) = both_queues(own) else {
            assert!(around(&[own]).is_empty());
            continue;
        };
        assert!(!is_native_compute_layout(own) && is_native_compute_layout(both), "{own}");
        // (As one barrier of the whole texture where all of it stands alike.)
        let [[there, back]] = around(&[own, own])[..] else { panic!("{own}") };
        assert_eq!((there.layout, back.layout), ([own, both], [both, own]));
        assert_eq!((there.sub, back.sub), (WHOLE, WHOLE));
    }
    // The depth plane read, the stencil plane a target; three levels, one of them.
    let depth = around(&[LAYOUT_DIRECT_GENERIC_READ, LAYOUT_DEPTH_STENCIL_WRITE]);
    assert_eq!(depth.iter().map(|b| b[0].sub[..2].to_vec()).collect::<Vec<_>>(), [[0, 0]]);
    let levels = around(&[LAYOUT_GENERIC_READ, LAYOUT_GENERIC_READ, LAYOUT_DIRECT_SHADER_RESOURCE]);
    assert_eq!(levels.iter().map(|b| b[1].sub[0]).collect::<Vec<_>>(), [2]);
    assert!(around(&[]).is_empty());
}

/// Only accept global scopes expressible on the compute engine. Do not erase a
/// graphics dependency to make a barrier appear legal.
fn is_native_compute_global(g: Global) -> bool {
    const SYNC: u32 = SYNC_ALL | SYNC_COMPUTE_SHADING | SYNC_ALL_SHADING | SYNC_COPY | SYNC_EXECUTE_INDIRECT;
    const ACCESS: u32 =
        ACCESS_UNORDERED_ACCESS | ACCESS_SHADER_RESOURCE | ACCESS_INDIRECT_ARGUMENT | ACCESS_COPY_DEST | ACCESS_COPY_SOURCE;
    g.sync.iter().all(|s| s & !SYNC == 0) && g.access.iter().all(|&a| a == ACCESS_NO_ACCESS || a & !ACCESS == 0)
}

fn compute_scope(sync: &mut [u32; 2]) {
    for s in sync {
        if (*s & SYNC_ALL_SHADING) != 0 {
            *s = (*s & !SYNC_ALL_SHADING) | SYNC_COMPUTE_SHADING;
        }
    }
}

#[test]
fn compute_scopes_keep_copy_and_reject_graphics_dependencies() {
    let mut g = Global {
        sync: [SYNC_ALL_SHADING | SYNC_COPY, SYNC_EXECUTE_INDIRECT],
        access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
    };
    assert!(is_native_compute_global(g));
    let clamp = Wait::ClampAfter.global();
    assert!(is_native_compute_global(clamp));
    assert_eq!(clamp.sync, [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT]);
    assert_eq!(clamp.access, [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT]);
    let undefined_after = u64::from(LAYOUT_UNDEFINED) << 32;
    assert!(!compute_record(GROUP_TEXTURE, &[0, 0, undefined_after, 0]));
    compute_scope(&mut g.sync);
    assert_eq!(g.sync, [SYNC_COMPUTE_SHADING | SYNC_COPY, SYNC_EXECUTE_INDIRECT]);
    assert!(!is_native_compute_global(Global { sync: [SYNC_RENDER_TARGET, SYNC_ALL], ..g }));
    assert!(!is_native_compute_global(Global { access: [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_COMMON], ..g }));
    let bracket = |layout| around_raw(std::ptr::null_mut(), WHOLE, layout, ACCESS_COPY_SOURCE, false);
    assert!(bracket(LAYOUT_SHADER_RESOURCE).iter().all(compute_copy));
    for layout in [LAYOUT_RENDER_TARGET, LAYOUT_DEPTH_STENCIL_READ, LAYOUT_DIRECT_COPY_SOURCE] {
        assert!(!bracket(layout).iter().any(compute_copy));
    }
}

/// A global barrier: sync before and after, access before and after
/// (`D3D12_GLOBAL_BARRIER`'s layout).
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) struct Global {
    pub(crate) sync: [u32; 2],
    pub(crate) access: [u32; 2],
}

/// What a group of an unknown type or an entry with a value outside the
/// title's mappings becomes: everything before, everything after.
pub(crate) const FULL: Global = Global { sync: [SYNC_ALL, SYNC_ALL], access: [ACCESS_COMMON, ACCESS_COMMON] };

static KEEP_CP_READS_AFTER_FULL: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
static KEEP_CP_READS_COALESCE: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
static KEEP_CP_READS_DROP_COVERED: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
static KEEP_CP_READS_LOGGED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub(crate) fn note_kept_drop_covered() {
    KEEP_CP_READS_DROP_COVERED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Logs once per run (with counts) when `XIAOHU_BARRIER_KEEP_INDIRECT_READS`
/// has prevented elision of at least one command-processor / index / copy-source
/// read barrier.
pub(crate) fn report_keep_indirect_reads_once() {
    use std::sync::atomic::Ordering;
    if !crate::perf_flags::barrier_keep_indirect_reads()
        || KEEP_CP_READS_LOGGED.load(Ordering::Relaxed)
    {
        return;
    }
    let after_full = KEEP_CP_READS_AFTER_FULL.load(Ordering::Relaxed);
    let coalesce = KEEP_CP_READS_COALESCE.load(Ordering::Relaxed);
    let drop_cov = KEEP_CP_READS_DROP_COVERED.load(Ordering::Relaxed);
    if after_full == 0 && coalesce == 0 && drop_cov == 0 {
        return;
    }
    if !KEEP_CP_READS_LOGGED.swap(true, Ordering::AcqRel) {
        tracing::info!(
            kept_after_full = after_full,
            kept_coalesce = coalesce,
            kept_drop_covered = drop_cov,
            "barriers: preserved command-processor/index/copy-source read transitions (XIAOHU_BARRIER_KEEP_INDIRECT_READS)"
        );
    }
}

static INDIRECT_CLAMP_NARROW_BEFORE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static INDIRECT_CLAMP_NARROW_AFTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static INDIRECT_CLAMP_NARROW_LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Buffer-writing stages allowed on a direct command list before an indirect
/// argument / clamp compute read (excludes color/depth attachments, resolve,
/// and ray-tracing acceleration-structure builds/copies).
const RECORD_SRC_SYNC_DIRECT: u32 =
    SYNC_ALL_SHADING | SYNC_COPY | SYNC_CLEAR_UNORDERED_ACCESS_VIEW;

/// Buffer-writing stages allowed on a compute command list before an indirect
/// argument / clamp compute read.
const RECORD_SRC_SYNC_COMPUTE: u32 =
    SYNC_COMPUTE_SHADING | SYNC_COPY | SYNC_CLEAR_UNORDERED_ACCESS_VIEW;

/// Stages that never write indirect argument buffers (textures / RTAS only).
const NON_BUFFER_WRITER_SYNC: u32 =
    SYNC_RENDER_TARGET | SYNC_DEPTH_STENCIL | SYNC_RESOLVE | SYNC_BUILD_RTAS | SYNC_COPY_RTAS;

/// Narrows a title `GROUP_BUFFER` barrier that solely feeds `EXECUTE_INDIRECT`
/// (and our indirect-argument clamp compute reads after [`Read::widen`]) so
/// color/depth attachment, resolve, and RTAS stages are not drained/flushed.
///
/// Safety invariants:
/// - Caller guarantees `g` came from a title `GROUP_BUFFER` barrier (`from_buffer`).
/// - Only applies when `g.sync[1] == SYNC_EXECUTE_INDIRECT` and `g.access[1]`
///   is strictly `ACCESS_INDIRECT_ARGUMENT` or `ACCESS_COMMON`.
/// - Never widens a narrower `g.sync[0]` (only replaces `SYNC_ALL` with the
///   valid buffer-writer set or strips non-buffer-writer stages).
/// - Validates D3D12 Enhanced Barrier sync/access compatibility and
///   [`Global::global_takes`] before returning `Some`.
fn narrow_indirect_record_before(g: Global, direct: bool) -> Option<Global> {
    if g.sync[1] != SYNC_EXECUTE_INDIRECT {
        return None;
    }
    if g.access[1] != ACCESS_INDIRECT_ARGUMENT && g.access[1] != ACCESS_COMMON {
        return None;
    }
    let src_cap = if direct { RECORD_SRC_SYNC_DIRECT } else { RECORD_SRC_SYNC_COMPUTE };
    let narrow_sb = if g.sync[0] == SYNC_ALL {
        src_cap
    } else if g.sync[0] & NON_BUFFER_WRITER_SYNC != 0 {
        let stripped = g.sync[0] & !NON_BUFFER_WRITER_SYNC;
        if stripped == SYNC_NONE {
            return None;
        }
        stripped
    } else {
        g.sync[0]
    };
    let supported = dirty_stages::sync_supported_accesses(narrow_sb);
    let (narrow_ab, narrow_aa) = if g.access[0] == ACCESS_COMMON {
        let base_writes = ACCESS_UNORDERED_ACCESS
            | ACCESS_COPY_DEST
            | if direct && (narrow_sb & (SYNC_ALL_SHADING | SYNC_VERTEX_SHADING) != 0) {
                ACCESS_STREAM_OUTPUT
            } else {
                0
            };
        let ab = base_writes & supported;
        if ab == 0 {
            return None;
        }
        (ab, ACCESS_INDIRECT_ARGUMENT)
    } else if g.access[0] == ACCESS_NO_ACCESS {
        return None;
    } else {
        let ab = g.access[0] & supported;
        if ab == 0 {
            return None;
        }
        let aa = if g.access[1] == ACCESS_COMMON {
            ACCESS_INDIRECT_ARGUMENT
        } else {
            g.access[1]
        };
        (ab, aa)
    };
    let candidate = Global {
        sync: [narrow_sb, SYNC_EXECUTE_INDIRECT],
        access: [narrow_ab, narrow_aa],
    };
    if candidate == g
        || !candidate.orders_indirect()
        || !candidate.global_takes()
        || !dirty_stages::valid_sync_access(narrow_sb, narrow_ab)
    {
        return None;
    }
    Some(candidate)
}

/// Logs once per run (with counts) when `XIAOHU_INDIRECT_CLAMP_NARROW` has
/// narrowed at least one barrier around indirect-argument clamp records.
pub(crate) fn report_indirect_clamp_narrow_once() {
    use std::sync::atomic::Ordering;
    if !crate::perf_flags::indirect_clamp_narrow()
        || INDIRECT_CLAMP_NARROW_LOGGED.load(Ordering::Relaxed)
    {
        return;
    }
    let before = INDIRECT_CLAMP_NARROW_BEFORE.load(Ordering::Relaxed);
    let after = INDIRECT_CLAMP_NARROW_AFTER.load(Ordering::Relaxed);
    if before == 0 && after == 0 {
        return;
    }
    if !INDIRECT_CLAMP_NARROW_LOGGED.swap(true, Ordering::AcqRel) {
        tracing::info!(
            before_narrowed = before,
            after_scoped = after,
            "barriers: narrowed indirect-argument clamp barriers active (XIAOHU_INDIRECT_CLAMP_NARROW=1; said once)"
        );
    }
}

/// Every D3D12 access bit legal for a title `GROUP_BUFFER` barrier.
const BUF_ALL_ACCESS: u32 = ACCESS_VERTEX_BUFFER
    | ACCESS_CONSTANT_BUFFER
    | ACCESS_INDEX_BUFFER
    | ACCESS_UNORDERED_ACCESS
    | ACCESS_SHADER_RESOURCE
    | ACCESS_STREAM_OUTPUT
    | ACCESS_INDIRECT_ARGUMENT
    | ACCESS_COPY_DEST
    | ACCESS_COPY_SOURCE;

/// Read-only buffer access bits (never dirty write caches; releasing a pure
/// read only requires WAR ordering before subsequent buffer writes).
const BUF_PURE_READ_ACCESS: u32 = ACCESS_VERTEX_BUFFER
    | ACCESS_CONSTANT_BUFFER
    | ACCESS_INDEX_BUFFER
    | ACCESS_SHADER_RESOURCE
    | ACCESS_INDIRECT_ARGUMENT
    | ACCESS_COPY_SOURCE;

/// Every D3D12 sync stage that can read or write a title `GROUP_BUFFER` on a
/// direct command list (excludes color/depth attachments, resolve, and RTAS).
const BUF_ALL_SYNC_DIRECT: u32 = SYNC_ALL_SHADING
    | SYNC_COPY
    | SYNC_CLEAR_UNORDERED_ACCESS_VIEW
    | SYNC_INDEX_INPUT
    | SYNC_EXECUTE_INDIRECT;

/// Every D3D12 sync stage that can read or write a title `GROUP_BUFFER` on a
/// compute command list.
const BUF_ALL_SYNC_COMPUTE: u32 =
    SYNC_COMPUTE_SHADING | SYNC_COPY | SYNC_CLEAR_UNORDERED_ACCESS_VIEW | SYNC_EXECUTE_INDIRECT;

/// Buffer write access bits on direct vs compute command lists.
const BUF_WRITE_ACCESS_DIRECT: u32 =
    ACCESS_UNORDERED_ACCESS | ACCESS_COPY_DEST | ACCESS_STREAM_OUTPUT;
const BUF_WRITE_ACCESS_COMPUTE: u32 = ACCESS_UNORDERED_ACCESS | ACCESS_COPY_DEST;

static NARROW_BUF_SYNC_NONE_ACQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static NARROW_BUF_SYNC_NONE_REL_READ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static NARROW_BUF_SYNC_NONE_REL_WRITE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static NARROW_BUF_SYNC_ALL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static NARROW_BUF_TEX_TERMINAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static NARROW_BUF_COALESCED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static NARROW_BUF_LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NarrowBufferKind {
    SyncNoneAcq,
    SyncNoneRelRead,
    SyncNoneRelWrite,
}

/// Minimal D3D12 sync mask for a `GROUP_BUFFER` barrier carrying `access`
/// (returns `0` if `access` contains non-buffer bits or is incompatible with
/// `direct`).
fn buffer_sync_for_access(access: u32, direct: bool) -> u32 {
    if access == ACCESS_COMMON {
        return if direct { BUF_ALL_SYNC_DIRECT } else { BUF_ALL_SYNC_COMPUTE };
    }
    if access == ACCESS_NO_ACCESS || (access & !BUF_ALL_ACCESS) != 0 {
        return 0;
    }
    let mut s = 0u32;
    if access & ACCESS_INDEX_BUFFER != 0 {
        if !direct {
            return 0;
        }
        s |= SYNC_INDEX_INPUT;
    }
    if access & (ACCESS_VERTEX_BUFFER | ACCESS_STREAM_OUTPUT) != 0 {
        if !direct {
            return 0;
        }
        s |= SYNC_VERTEX_SHADING;
    }
    if access & (ACCESS_CONSTANT_BUFFER | ACCESS_SHADER_RESOURCE) != 0 {
        s |= if direct { SYNC_ALL_SHADING } else { SYNC_COMPUTE_SHADING };
    }
    if access & ACCESS_UNORDERED_ACCESS != 0 {
        s |= (if direct { SYNC_ALL_SHADING } else { SYNC_COMPUTE_SHADING })
            | SYNC_CLEAR_UNORDERED_ACCESS_VIEW;
    }
    if access & ACCESS_INDIRECT_ARGUMENT != 0 {
        s |= SYNC_EXECUTE_INDIRECT;
    }
    if access & (ACCESS_COPY_DEST | ACCESS_COPY_SOURCE) != 0 {
        s |= SYNC_COPY;
    }
    // `SYNC_ALL_SHADING` already subsumes `SYNC_VERTEX_SHADING`.
    if direct && (s & SYNC_ALL_SHADING != 0) {
        s &= !SYNC_VERTEX_SHADING;
    }
    s
}

/// Narrows one side's `sync` on a title `GROUP_BUFFER` barrier without ever
/// widening a narrower title sync mask.
fn narrow_buffer_side_sync(sync: u32, access: u32, direct: bool) -> u32 {
    let norm = if sync & SYNC_ALL != 0 { SYNC_ALL } else { sync };
    if norm == SYNC_ALL {
        let narrowed = buffer_sync_for_access(access, direct);
        if narrowed != 0 {
            return narrowed;
        }
        return norm;
    }
    if norm & NON_BUFFER_WRITER_SYNC != 0 {
        let stripped = norm & !NON_BUFFER_WRITER_SYNC;
        if stripped != SYNC_NONE
            && (access == ACCESS_COMMON
                || access == ACCESS_NO_ACCESS
                || dirty_stages::valid_sync_access(stripped, access))
        {
            return stripped;
        }
    }
    norm
}

/// Narrows a single-sided `SYNC_NONE` title `GROUP_BUFFER` barrier under
/// `XIAOHU_BARRIER_NARROW_BUFFERS`:
/// - Acquire (`SYNC_NONE -> X`): waits only for buffer-writing stages/accesses
///   (`ALL_SHADING|COPY|CLEAR_UAV` / `UAV|COPY_DEST[|SO]`) and preserves the
///   title's known `X` sync/access instead of widening to `SYNC_ALL / COMMON`.
/// - Pure-read release (`X (read) -> SYNC_NONE`): emits a buffer WAR barrier
///   blocking only buffer-writing stages/accesses.
/// - Write/common release (`X (write) -> SYNC_NONE`): blocks all buffer-capable
///   stages (`ALL_SHADING|COPY|CLEAR_UAV|INDEX_INPUT|EXECUTE_INDIRECT`, keeping
///   `orders_indirect()` and `targets_cp_read()` true) without stalling RTV,
///   DSV, Resolve, or RTAS stages.
fn narrow_buffer_single_none(g: Global, direct: bool) -> Option<(Global, NarrowBufferKind)> {
    let writer_sync = if direct { RECORD_SRC_SYNC_DIRECT } else { RECORD_SRC_SYNC_COMPUTE };
    let write_access = if direct { BUF_WRITE_ACCESS_DIRECT } else { BUF_WRITE_ACCESS_COMPUTE };

    if g.sync[0] == SYNC_NONE && g.sync[1] != SYNC_NONE {
        let sa = narrow_buffer_side_sync(g.sync[1], g.access[1], direct);
        let aa = if g.access[1] != ACCESS_NO_ACCESS
            && g.access[1] != ACCESS_COMMON
            && (g.access[1] & !BUF_ALL_ACCESS) == 0
            && dirty_stages::valid_sync_access(sa, g.access[1])
        {
            g.access[1]
        } else {
            BUF_ALL_ACCESS & dirty_stages::sync_supported_accesses(sa)
        };
        if aa == 0
            || !dirty_stages::valid_sync_access(writer_sync, write_access)
            || !dirty_stages::valid_sync_access(sa, aa)
        {
            return None;
        }
        let candidate = Global { sync: [writer_sync, sa], access: [write_access, aa] };
        if !candidate.global_takes() {
            return None;
        }
        let orig_indirect = g.sync[1] & (SYNC_ALL | SYNC_EXECUTE_INDIRECT) != 0
            && (g.access[1] == ACCESS_COMMON || g.access[1] & ACCESS_INDIRECT_ARGUMENT != 0);
        if orig_indirect && !candidate.orders_indirect() {
            return None;
        }
        return Some((candidate, NarrowBufferKind::SyncNoneAcq));
    }

    if g.sync[1] == SYNC_NONE && g.sync[0] != SYNC_NONE {
        let is_pure_read = g.access[0] != ACCESS_NO_ACCESS
            && g.access[0] != ACCESS_COMMON
            && (g.access[0] & !BUF_PURE_READ_ACCESS) == 0;
        if is_pure_read {
            let sb = narrow_buffer_side_sync(g.sync[0], g.access[0], direct);
            if dirty_stages::valid_sync_access(sb, g.access[0])
                && dirty_stages::valid_sync_access(writer_sync, write_access)
            {
                let candidate = Global {
                    sync: [sb, writer_sync],
                    access: [g.access[0], write_access],
                };
                if candidate.global_takes() {
                    return Some((candidate, NarrowBufferKind::SyncNoneRelRead));
                }
            }
        }
        let sb = if g.sync[0] & SYNC_ALL != 0 && g.access[0] == ACCESS_COMMON {
            writer_sync
        } else {
            narrow_buffer_side_sync(g.sync[0], g.access[0], direct)
        };
        let ab = if g.access[0] != ACCESS_NO_ACCESS
            && g.access[0] != ACCESS_COMMON
            && (g.access[0] & !BUF_ALL_ACCESS) == 0
            && dirty_stages::valid_sync_access(sb, g.access[0])
        {
            g.access[0]
        } else {
            write_access & dirty_stages::sync_supported_accesses(sb)
        };
        let sa = if direct { BUF_ALL_SYNC_DIRECT } else { BUF_ALL_SYNC_COMPUTE };
        let aa = BUF_ALL_ACCESS & dirty_stages::sync_supported_accesses(sa);
        if ab == 0
            || aa == 0
            || !dirty_stages::valid_sync_access(sb, ab)
            || !dirty_stages::valid_sync_access(sa, aa)
        {
            return None;
        }
        let candidate = Global { sync: [sb, sa], access: [ab, aa] };
        if !candidate.global_takes() || !candidate.orders_indirect() || !candidate.targets_cp_read() {
            return None;
        }
        return Some((candidate, NarrowBufferKind::SyncNoneRelWrite));
    }

    None
}

/// Narrows explicit `SYNC_ALL` or non-buffer stage bits on a two-sided title
/// `GROUP_BUFFER` barrier under `XIAOHU_BARRIER_NARROW_BUFFERS`.
fn narrow_buffer_two_sided(g: Global, direct: bool) -> Option<Global> {
    if g.sync[0] == SYNC_NONE || g.sync[1] == SYNC_NONE {
        return None;
    }
    let norm_s0 = if g.sync[0] & SYNC_ALL != 0 { SYNC_ALL } else { g.sync[0] };
    let norm_s1 = if g.sync[1] & SYNC_ALL != 0 { SYNC_ALL } else { g.sync[1] };
    if ((norm_s0 | norm_s1) & (SYNC_ALL | NON_BUFFER_WRITER_SYNC)) == 0 {
        return None;
    }
    let sb = narrow_buffer_side_sync(norm_s0, g.access[0], direct);
    let sa = narrow_buffer_side_sync(norm_s1, g.access[1], direct);
    if sb == norm_s0 && sa == norm_s1 {
        return None;
    }
    let [ab, aa] = g.access;
    if ab != ACCESS_COMMON && ab != ACCESS_NO_ACCESS && !dirty_stages::valid_sync_access(sb, ab) {
        return None;
    }
    if aa != ACCESS_COMMON && aa != ACCESS_NO_ACCESS && !dirty_stages::valid_sync_access(sa, aa) {
        return None;
    }
    let candidate = Global { sync: [sb, sa], access: [ab, aa] };
    if g.global_takes() && !candidate.global_takes() {
        return None;
    }
    let orig = Global { sync: [norm_s0, norm_s1], access: g.access };
    if orig.orders_indirect() && !candidate.orders_indirect() {
        return None;
    }
    if orig.targets_cp_read() && !candidate.targets_cp_read() {
        return None;
    }
    Some(candidate)
}

/// Logs once per run (with counts) when `XIAOHU_BARRIER_NARROW_BUFFERS` has
/// narrowed at least one buffer/terminal barrier or coalesced a global entry.
pub(crate) fn report_narrow_buffers_once() {
    use std::sync::atomic::Ordering;
    if !crate::perf_flags::barrier_narrow_buffers() || NARROW_BUF_LOGGED.load(Ordering::Relaxed) {
        return;
    }
    let acq = NARROW_BUF_SYNC_NONE_ACQ.load(Ordering::Relaxed);
    let rel_read = NARROW_BUF_SYNC_NONE_REL_READ.load(Ordering::Relaxed);
    let rel_write = NARROW_BUF_SYNC_NONE_REL_WRITE.load(Ordering::Relaxed);
    let sync_all = NARROW_BUF_SYNC_ALL.load(Ordering::Relaxed);
    let tex_term = NARROW_BUF_TEX_TERMINAL.load(Ordering::Relaxed);
    let coalesced = NARROW_BUF_COALESCED.load(Ordering::Relaxed);
    if acq == 0 && rel_read == 0 && rel_write == 0 && sync_all == 0 && tex_term == 0 && coalesced == 0 {
        return;
    }
    if !NARROW_BUF_LOGGED.swap(true, Ordering::AcqRel) {
        tracing::info!(
            sync_none_acq_narrowed = acq,
            sync_none_rel_read_narrowed = rel_read,
            sync_none_rel_write_narrowed = rel_write,
            sync_all_narrowed = sync_all,
            tex_terminal_narrowed = tex_term,
            globals_coalesced = coalesced,
            "barriers: narrowed buffer/terminal barriers active (XIAOHU_BARRIER_NARROW_BUFFERS=1; said once)"
        );
    }
}

impl Global {
    /// Whether this barrier's target state (`SyncAfter` / `AccessAfter`) feeds
    /// the command processor or copy engine (indirect argument buffers, index
    /// buffers, or copy sources) and therefore must never be elided when
    /// `XIAOHU_BARRIER_KEEP_INDIRECT_READS` is on.
    pub(crate) const fn targets_cp_read(self) -> bool {
        (self.sync[1] & CP_READ_SYNC != 0) || (self.access[1] & CP_READ_ACCESS != 0)
    }

    /// DirectX-Specs, Enhanced Barriers, "Single-Queue Simultaneous Access":
    /// buffers have no layout and concurrent reads need no ordering. But
    /// "Access Transitions" and "Sequential Barriers" permit a read pair
    /// to extend a previous write's visibility or execution dependency.
    /// An adjacent ALL/COMMON -> ALL/COMMON already covers both.
    fn buffer_reads(self) -> bool {
        self.buffer_reads_for(false)
    }

    /// Same as [`Self::buffer_reads`], optionally refusing to elide any
    /// transition whose target state feeds the command processor or copy engine
    /// (`keep_cp_reads`: `XIAOHU_BARRIER_KEEP_INDIRECT_READS`).
    pub(crate) fn buffer_reads_for(self, keep_cp_reads: bool) -> bool {
        self.known()
            && !self.sync.contains(&SYNC_NONE)
            && !self.orders_indirect()
            && !(keep_cp_reads && self.targets_cp_read())
            && self.access.iter().all(|&a| a != ACCESS_COMMON && a & !PURE_READ_ACCESSES == 0)
    }

    /// Whether what follows it reads indirect arguments behind it: SyncAfter
    /// covers execute-indirect and AccessAfter names indirect arguments or
    /// any access (the test vkd3d-proton makes,
    /// `d3d12_barrier_invalidates_indirect_arguments`).
    pub(crate) fn orders_indirect(&self) -> bool {
        self.sync[1] & (SYNC_ALL | SYNC_EXECUTE_INDIRECT) != 0
            && (self.access[1] == ACCESS_COMMON || self.access[1] & ACCESS_INDIRECT_ARGUMENT != 0)
    }

    /// Whether AccessBefore covers writes that can produce indirect argument
    /// records in a buffer (unordered access, copy destination, or any access).
    pub(crate) fn from_buffer_write(&self) -> bool {
        self.access[0] == ACCESS_COMMON
            || (self.access[0] & (ACCESS_UNORDERED_ACCESS | ACCESS_COPY_DEST)) != 0
    }

    /// Whether D3D12 takes its access pair in a global barrier. A global
    /// barrier changes no texture's layout, so it "may not be used in
    /// transitions that otherwise would require a layout change"
    /// (Microsoft's D3D12EnhancedBarriers.md, "Global Barriers"; the debug
    /// layer's id 1331, and the list does not close): the accesses a
    /// texture can be given, before and after together, must be ones a
    /// single layout allows ([`LAYOUTS`]; that this is the runtime's test
    /// is read from its two refusals, DEPTH_STENCIL_WRITE to
    /// SHADER_RESOURCE and the rule for COMMON, not from the
    /// specification). Any access before (COMMON) goes with any after
    /// alone, and NO_ACCESS is no global barrier's.
    fn global_takes(&self) -> bool {
        let [before, after] = self.access;
        if before == ACCESS_NO_ACCESS || after == ACCESS_NO_ACCESS {
            return false;
        }
        if before == ACCESS_COMMON {
            return after == ACCESS_COMMON;
        }
        let all_textures = LAYOUTS.iter().fold(0, |all, l| all | l);
        if after == ACCESS_COMMON {
            return (before & all_textures) & !LAYOUTS[0] == 0;
        }
        let textures = (before | after) & all_textures;
        LAYOUTS.iter().any(|layout| textures & !layout == 0)
    }

    /// Whether its values are in the image of the title's mappings.
    fn known(&self) -> bool {
        let access = |a: u32| a == ACCESS_NO_ACCESS || a & !ACCESS_IMAGE == 0;
        self.sync.iter().all(|&s| s & !SYNC_IMAGE == 0) && self.access.iter().all(|&a| access(a))
    }

    /// Whether `self` enforces every synchronization and cache-visibility edge
    /// that `other` enforces when both appear in the same `Barrier` call (after
    /// [`Read::normalize_globals`] has normalized access pairs).
    fn subsumes(self, other: Global) -> bool {
        let sync_covers = |a: u32, b: u32| (a & SYNC_ALL != 0) || (b & !a) == 0;
        let access_covers = |a: u32, b: u32| a == ACCESS_COMMON || (b != ACCESS_COMMON && (b & !a) == 0);
        sync_covers(self.sync[0], other.sync[0])
            && sync_covers(self.sync[1], other.sync[1])
            && access_covers(self.access[0], other.access[0])
            && access_covers(self.access[1], other.access[1])
    }

    /// Like [`Self::subsumes`], except when `keep_cp_reads` is true a distinct
    /// barrier whose target state feeds the command processor or copy engine is
    /// never elided under a wider barrier (only exact duplicates collapse).
    fn subsumes_for(self, other: Global, keep_cp_reads: bool) -> bool {
        if keep_cp_reads && other.targets_cp_read() {
            return self == other;
        }
        self.subsumes(other)
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn text(&self) -> String {
        format!(
            "sync {}>{} access {}>{}",
            sync_name(self.sync[0]),
            sync_name(self.sync[1]),
            access_name(self.access[0]),
            access_name(self.access[1])
        )
    }
}

#[cfg(feature = "diagnostics")]
const SYNC_NAMES: [(u32, &str); 19] = [
    (0x1, "ALL"),
    (0x2, "DRAW"),
    (0x4, "INDEX_INPUT"),
    (0x8, "VERTEX_SHADING"),
    (0x10, "PIXEL_SHADING"),
    (0x20, "DEPTH_STENCIL"),
    (0x40, "RENDER_TARGET"),
    (0x80, "COMPUTE_SHADING"),
    (0x100, "RAYTRACING"),
    (0x200, "COPY"),
    (0x400, "RESOLVE"),
    (0x800, "EXECUTE_INDIRECT"),
    (0x1000, "ALL_SHADING"),
    (0x2000, "NON_PIXEL_SHADING"),
    (0x4000, "EMIT_RTAS_POSTBUILD_INFO"),
    (0x8000, "CLEAR_UAV"),
    (0x80_0000, "BUILD_RTAS"),
    (0x100_0000, "COPY_RTAS"),
    (0x8000_0000, "SPLIT"),
];

#[cfg(feature = "diagnostics")]
const ACCESS_NAMES: [(u32, &str); 18] = [
    (0x1, "VERTEX_BUFFER"),
    (0x2, "CONSTANT_BUFFER"),
    (0x4, "INDEX_BUFFER"),
    (0x8, "RENDER_TARGET"),
    (0x10, "UNORDERED_ACCESS"),
    (0x20, "DEPTH_STENCIL_WRITE"),
    (0x40, "DEPTH_STENCIL_READ"),
    (0x80, "SHADER_RESOURCE"),
    (0x100, "STREAM_OUTPUT"),
    (0x200, "INDIRECT_ARGUMENT"),
    (0x400, "COPY_DEST"),
    (0x800, "COPY_SOURCE"),
    (0x1000, "RESOLVE_DEST"),
    (ACCESS_RESOLVE_SOURCE, "RESOLVE_SOURCE"),
    (0x4000, "RTAS_READ"),
    (0x8000, "RTAS_WRITE"),
    (0x1_0000, "SHADING_RATE_SOURCE"),
    (0x8000_0000, "NO_ACCESS"),
];

/// The names of the bits of `value`, joined by `|`; bits without a name in
/// hex; `zero` for none.
#[cfg(feature = "diagnostics")]
fn bit_names(value: u32, names: &[(u32, &str)], zero: &str) -> String {
    if value == 0 {
        return zero.to_owned();
    }
    let mut text = String::new();
    let mut left = value;
    for &(bit, name) in names {
        if value & bit != 0 {
            if !text.is_empty() {
                text.push('|');
            }
            text.push_str(name);
            left &= !bit;
        }
    }
    if left != 0 {
        if !text.is_empty() {
            text.push('|');
        }
        text.push_str(&format!("{left:#x}"));
    }
    text
}

#[cfg(feature = "diagnostics")]
fn sync_name(sync: u32) -> String {
    bit_names(sync, &SYNC_NAMES, "NONE")
}

#[cfg(feature = "diagnostics")]
fn access_name(access: u32) -> String {
    bit_names(access, &ACCESS_NAMES, "COMMON")
}

#[cfg(feature = "diagnostics")]
fn layout_name(layout: u32) -> String {
    if layout == u32::MAX { "UNDEFINED".to_owned() } else { layout.to_string() }
}

/// Whether a title barrier call orders execute-indirect after it: `any` is the
/// legacy check (every global entry, depth-twin entries included); `from_write`
/// is narrowed to buffer/unknown groups whose `AccessBefore` can publish buffer
/// writes (`XIAOHU_INDIRECT_BATCH_CLAMP_LIGHT`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct IndirectOrder {
    pub(crate) any: bool,
    pub(crate) from_write: bool,
    /// Any entry of a buffer or unknown group, reads before it included: the
    /// second half of a write published in two steps (write -> shader read,
    /// shader read -> indirect argument).
    pub(crate) from_buffer: bool,
}

/// The number of distinct copies to scan before indexing a wide title call.
const TEXTURE_COPY_LINEAR_LIMIT: usize = 64;

/// What a title call states, read.
#[derive(Default)]
pub(crate) struct Read {
    /// Candidate buffer entries resolved into per-resource `Buffer` barriers
    /// after releasing diagnostic map locks (`XIAOHU_NARROW_BUFFERS`, default OFF).
    candidates: Vec<(usize, BufferRecord)>,
    targets: crate::host::FastMap<usize, usize>,
    buffers: Vec<Buffer>,
    /// Entries kept, as global barriers, in the title's order.
    pub(crate) kept: Vec<Global>,
    /// Entries dropped: SyncBefore NONE; SyncAfter NONE (SyncBefore not).
    pub(crate) dropped: [u32; 2],
    #[cfg(feature = "diagnostics")]
    rar: u32,
    #[cfg(feature = "diagnostics")]
    split_begins: u32,
    /// Whether a kept entry orders execute-indirect after it
    /// ([`Global::orders_indirect`]).
    pub(crate) orders_indirect: bool,
    /// Whether a kept entry from a buffer or unknown group orders buffer writes
    /// before execute-indirect ([`Global::orders_indirect`] and
    /// [`Global::from_buffer_write`]).
    pub(crate) orders_indirect_write: bool,
    /// Whether a kept entry from a buffer or unknown group orders
    /// execute-indirect after it, whatever its `AccessBefore`.
    pub(crate) orders_indirect_buffer: bool,
    /// Kept entries given the clamp's read ([`Read::normalize_globals`]).
    #[cfg(feature = "diagnostics")]
    widened: u32,
    /// Kept entries given any access ([`Read::normalize_globals`]).
    #[cfg(feature = "diagnostics")]
    any_access: u32,
    /// The call's texture entries as barriers on the host textures, in the
    /// title's order ([`Read::texture`]), and the host textures they
    /// borrow.
    textures: Vec<Texture>,
    repairs: Vec<(usize, Texture)>,
    copies: Vec<std::sync::Arc<crate::resource::HostTexture>>,
    // Only populated for a wide call. The keys are identities of Arcs in
    // copies, which owns them and determines their first-occurrence order.
    copy_indices: crate::host::FastMap<usize, usize>,
    /// Per texture barrier: its copy, whether the title may write it in
    /// the new layout (or the layer gives it zeros there), and whether a
    /// later list must start a new scope before naming it again
    /// ([`crate::host::HostList::stated`]).
    says: Vec<(usize, bool, bool)>,
    /// The entries that take a depth texture with a colour twin into
    /// UNORDERED_ACCESS (true) or out of it: the texture's place in
    /// `copies`, its twin and the entry's subresource range. The twin is
    /// given what the depth texture holds behind the first kind, the depth
    /// texture what the twin holds ahead of the second (not where the
    /// other layout is UNDEFINED: nothing is held).
    twins: Vec<(bool, usize, std::sync::Arc<crate::resource::Twin>, [u32; 6])>,
    /// With `XIAOHU_SCOPED_BARRIERS`: depth-texture twins requiring scoped
    /// legacy UAV barriers instead of promoting the title barrier into `kept`.
    /// Tuple `(twin, include_colour)`: `true` synchronizes `twin.colour` and
    /// optional `twin.plane`; `false` synchronizes `twin.plane` only.
    twin_uavs: Vec<(std::sync::Arc<crate::resource::Twin>, bool)>,
    /// Texture entries whose texture has no host texture (the host refused
    /// it): not passed.
    refused: u32,
    /// The places in `textures` of the entries whose texture is
    /// [`Taken::Cleared`]: each is recorded first as a barrier to
    /// RENDER_TARGET, its subresources cleared to zero, then taken on to the
    /// layout the title named ([`title_groups`]).
    zeroed: Vec<usize>,
    /// As `zeroed`, of those that are [`Taken::Copied`]: recorded as the
    /// title states them, the zeros copied in behind ([`copied_batch`]).
    copied: Vec<usize>,
    /// Indices in `textures` whose zero-fill uses loud poison colour/pattern
    /// instead of zero (`XIAOHU_DISCARD_ZERO=poison*`; empty when off or skip).
    poisoned: Vec<usize>,
    /// True on the shadow `Read` used by `XIAOHU_FAST_BARRIERS=verify` so
    /// discard-zero tally counters are not double-counted.
    verify_shadow: bool,
    /// The call is on a direct list, the only kind a target can be cleared
    /// on.
    direct: bool,
    /// `XIAOHU_INDIRECT_CLAMP_NARROW`: narrow title `GROUP_BUFFER` barriers
    /// solely feeding `EXECUTE_INDIRECT` (and clamp compute reads).
    narrow_indirect_clamp: bool,
    /// `XIAOHU_BARRIER_NARROW_BUFFERS`: narrow single-sided `SYNC_NONE` and
    /// `SYNC_ALL` title `GROUP_BUFFER` barriers, narrow terminal `SYNC_NONE`
    /// texture barriers via `layout_sync_access`, and coalesce globals within
    /// each `Barrier` call.
    narrow_buffers: bool,
    /// `XIAOHU_LET_GO_JOINED`, read once a call ([`let_go`]).
    let_go_joined: bool,
    /// `zero_fill=0` of `XIAOHU_AT`, read once a call (`crate::discard_zero::ask_fill`).
    fills_left_out: bool,
    /// Diagnostics: what the call's texture entries that name a whole
    /// texture state of its layout, one entry a texture in the title's
    /// order: the resource and the layout its last entry goes to; and the
    /// textures of the entries that name a range ([`stated`]).
    #[cfg(feature = "diagnostics")]
    told: Vec<(usize, u32)>,
    #[cfg(feature = "diagnostics")]
    ranged_named: Vec<usize>,
}

/// The groups of a title call `(count, groups)`, read into `read` (emptied
/// first). A group of an unknown type or with a record count outside
/// 1..=1024, a call of more than 256 groups, and an entry with a value
/// outside the title's mappings, become [`FULL`] (counted).
#[cfg(test)]
fn read(count: u32, groups: *const u8, read: &mut Read, after_full: bool) {
    read_with(count, groups, read, after_full, false);
}

fn read_with(count: u32, groups: *const u8, read: &mut Read, after_full: bool, keep_cp_reads: bool) {
    read.candidates.clear();
    read.targets.clear();
    read.buffers.clear();
    read.kept.clear();
    read.dropped = [0; 2];
    read.orders_indirect = false;
    read.orders_indirect_write = false;
    read.orders_indirect_buffer = false;
    read.textures.clear();
    read.clear_copies();
    read.repairs.clear();
    read.says.clear();
    read.twins.clear();
    read.twin_uavs.clear();
    read.refused = 0;
    read.zeroed.clear();
    read.copied.clear();
    read.poisoned.clear();
    #[cfg(feature = "diagnostics")]
    {
        read.widened = 0;
        read.any_access = 0;
        read.told.clear();
        read.ranged_named.clear();
        read.rar = 0;
        read.split_begins = 0;
    }
    if groups.is_null() || count > MOST_GROUPS {
        #[cfg(feature = "diagnostics")]
        stats::add(stats::UNKNOWN_GROUPS, 1);
        read.keep(FULL);
    } else {
        // SAFETY: the title passes `count` groups.
        let groups = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
        // A texture group can insert twin copies ahead of this batch.
        let covered = after_full && groups.iter().all(|group| group.kind == GROUP_BUFFER);
        #[cfg(feature = "diagnostics")]
        let track_layouts = crate::copystat::deep_checks();
        #[cfg(feature = "diagnostics")]
        let mut details = track_layouts.then(|| {
            // Lock order: pairs before objects.
            let pairs = stats::PAIRS.lock().unwrap_or_else(|e| e.into_inner());
            let objects = stats::OBJECTS.lock().unwrap_or_else(|e| e.into_inner());
            (pairs, objects)
        });
        #[cfg(feature = "diagnostics")]
        let mut details = details.as_mut().map(|(pairs, objects)| {
            (pairs.get_or_insert_with(Default::default), objects.get_or_insert_with(Default::default))
        });
        for group in groups {
            if group.records.is_null() || group.count == 0 || group.count > MOST_RECORDS {
                #[cfg(feature = "diagnostics")]
                stats::add(stats::UNKNOWN_GROUPS, 1);
                read.keep(FULL);
                continue;
            }
            match group.kind {
                GROUP_BUFFER => {
                    // SAFETY: the group holds `count` buffer barriers.
                    let records = unsafe {
                        std::slice::from_raw_parts(group.records.cast::<BufferRecord>(), group.count as usize)
                    };
                    #[cfg(feature = "diagnostics")]
                    stats::add(stats::BUFFER_ENTRIES, u64::from(group.count));
                    let collect = narrow_buffers();
                    for r in records {
                        let g = Global { sync: r.sync, access: r.access };
                        #[cfg(feature = "diagnostics")]
                        if let Some((pairs, objects)) = &mut details {
                            *pairs.entry(g).or_insert(0) += 1;
                            *objects.entry(r.resource).or_insert(0) += 1;
                        }
                        let before = read.kept.len();
                        read.take_buffer(g, covered, keep_cp_reads);
                        if collect && read.kept.len() != before {
                            read.candidates.push((before, *r));
                        }
                    }
                }
                GROUP_TEXTURE => {
                    // SAFETY: the group holds `count` texture barriers.
                    let records = unsafe {
                        std::slice::from_raw_parts(group.records.cast::<TextureRecord>(), group.count as usize)
                    };
                    #[cfg(feature = "diagnostics")]
                    stats::add(stats::TEXTURE_ENTRIES, u64::from(group.count));
                    for r in records {
                        #[cfg(feature = "diagnostics")]
                        if let Some((pairs, _)) = &mut details {
                            *pairs.entry(Global { sync: r.sync, access: r.access }).or_insert(0) += 1;
                            if r.sub[1] != 0 || r.sub[0] != ALL_SUBRESOURCES {
                                read.ranged_named.push(r.resource);
                            } else if let Some(t) = read.told.iter_mut().find(|t| t.0 == r.resource) {
                                t.1 = r.layout[1];
                            } else {
                                read.told.push((r.resource, r.layout[1]));
                            }
                        }
                        read.texture(r);
                    }
                }
                _ => {
                    #[cfg(feature = "diagnostics")]
                    stats::add(stats::UNKNOWN_GROUPS, 1);
                    read.keep(FULL);
                }
            }
        }
    }
    #[cfg(feature = "diagnostics")]
    {
        stats::add(stats::PASSED, (read.kept.len() - read.candidates.len()) as u64);
        stats::add(stats::DROPPED_BEFORE, u64::from(read.dropped[0]));
        stats::add(stats::DROPPED_AFTER, u64::from(read.dropped[1]));
        stats::add(stats::CALLS, 1);
        stats::add(stats::TEXTURES_PASSED, read.textures.len() as u64);
        stats::add(stats::TEXTURES_REFUSED, u64::from(read.refused));
        if read.orders_indirect {
            stats::add(stats::CALLS_ORDERING_INDIRECT, 1);
        }
    }
}

/// The index used by both layout entries and depth-twin copies. In linear
/// mode each barrier can transfer its own reference to the list's entries.
#[cfg(test)]
fn hold_texture<T>(copies: &mut Vec<std::sync::Arc<T>>, copy: &std::sync::Arc<T>, linear: bool) -> usize {
    if !linear && let Some(at) = copies.iter().position(|held| std::sync::Arc::ptr_eq(held, copy)) {
        return at;
    }
    let at = copies.len();
    copies.push(copy.clone());
    at
}

/// Whether a title barrier layout is one of the unordered-access layouts.
#[inline]
fn is_unordered_layout(layout: u32) -> bool {
    matches!(
        layout,
        LAYOUT_UNORDERED_ACCESS | LAYOUT_DIRECT_UNORDERED_ACCESS | LAYOUT_COMPUTE_UNORDERED_ACCESS
    )
}

/// Direction of the depth <-> colour-twin copy implied by a title texture
/// barrier layout pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TwinBarrierCopy {
    /// Neither entering from a defined non-UAV layout nor leaving to one.
    None,
    /// Entering unordered access from a defined non-UAV layout: copy depth -> twin.
    In,
    /// Leaving unordered access to a defined non-UAV layout: copy twin -> depth.
    Out,
}

/// Classifies a title barrier's `[from, to]` layout pair for a depth+UAV
/// texture's colour twin.
#[inline]
fn classify_twin_barrier([from, to]: [u32; 2]) -> TwinBarrierCopy {
    if is_unordered_layout(to) && !is_unordered_layout(from) && from != LAYOUT_UNDEFINED {
        TwinBarrierCopy::In
    } else if is_unordered_layout(from) && !is_unordered_layout(to) && to != LAYOUT_UNDEFINED {
        TwinBarrierCopy::Out
    } else {
        TwinBarrierCopy::None
    }
}

/// What orders the colour twin's accesses at a title barrier on its depth
/// texture: the texture barrier made of the entry does not name the twin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TwinOrder {
    /// No twin, and none can come.
    None,
    /// Barriers on the twin's own resources (`Read::note_twin_uav`).
    Scoped,
    /// A global barrier of the entry's accesses.
    Global,
}

/// `made`: the twin is there. `later`: it is made at its first use
/// (`XIAOHU_LAZY_DEPTH_TWINS`), and the texture may have one. A list recorded
/// after this one can then make and write the twin and still run before it, so
/// the barrier orders a twin that is not there yet too; with nothing to name,
/// by a global one.
#[inline]
fn twin_order(made: bool, later: bool, scoped: bool) -> TwinOrder {
    match (made, later) {
        (true, _) if scoped => TwinOrder::Scoped,
        (true, _) | (false, true) => TwinOrder::Global,
        (false, false) => TwinOrder::None,
    }
}

/// How a title texture barrier on a depth+UAV texture synchronizes its legacy
/// UAV twin resources when `XIAOHU_SCOPED_BARRIERS` is enabled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TwinSyncAction {
    /// No extra twin barrier needed: either neither side uses the twin
    /// (non-UAV -> non-UAV), or `twin_in`/`twin_out` already emits legacy
    /// transitions on every twin resource involved, or both sync sides are NONE.
    None,
    /// `twin_in` transitions `twin.colour` via `UAV -> COPY_DEST -> UAV`, so
    /// only `twin.plane` (if present) needs a scoped UAV barrier.
    PlaneOnly,
    /// Emit per-resource legacy UAV barriers on `twin.colour` (and `twin.plane`
    /// if present): covers `UAV -> UAV`, `UNDEFINED <-> UAV`, or the rare
    /// ranged-stencil case where `twin_copy` skips the copy.
    ColourAndPlane,
}

#[inline]
fn classify_twin_sync(layout: [u32; 2], sync: [u32; 2], has_through: bool, sub: [u32; 6]) -> TwinSyncAction {
    if sync[0] == SYNC_NONE && sync[1] == SYNC_NONE {
        return TwinSyncAction::None;
    }
    match classify_twin_barrier(layout) {
        TwinBarrierCopy::In => {
            if has_through && sub != WHOLE {
                TwinSyncAction::ColourAndPlane
            } else {
                TwinSyncAction::PlaneOnly
            }
        }
        TwinBarrierCopy::Out => {
            if has_through && sub != WHOLE {
                TwinSyncAction::ColourAndPlane
            } else {
                TwinSyncAction::None
            }
        }
        TwinBarrierCopy::None => {
            if is_unordered_layout(layout[0]) || is_unordered_layout(layout[1]) {
                TwinSyncAction::ColourAndPlane
            } else {
                TwinSyncAction::None
            }
        }
    }
}

/// Builds a legacy `D3D12_RESOURCE_BARRIER_TYPE_UAV` scoped strictly to
/// `resource` (borrowed pointer, matching `host::transition` and `rt.rs`).
pub(crate) fn legacy_uav_barrier_for(resource: &ID3D12Resource) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                // SAFETY: borrowed COM pointer; D3D12 does not release it.
                pResource: unsafe { std::mem::transmute_copy(resource) },
            }),
        },
    }
}

/// Deduplicates raw COM resource pointers in encounter order while filtering
/// nulls, for scoped legacy UAV barrier batches.
pub(crate) fn unique_uav_ptrs<'a>(resources: &[&'a ID3D12Resource]) -> Vec<&'a ID3D12Resource> {
    let mut out: Vec<&'a ID3D12Resource> = Vec::with_capacity(resources.len());
    for &res in resources {
        let raw = res.as_raw();
        if !raw.is_null() && !out.iter().any(|existing| existing.as_raw() == raw) {
            out.push(res);
        }
    }
    out
}

/// Builds a deduplicated batch of per-resource legacy UAV barriers for
/// `resources`.
pub(crate) fn legacy_uav_barriers_for(resources: &[&ID3D12Resource]) -> Vec<D3D12_RESOURCE_BARRIER> {
    unique_uav_ptrs(resources).into_iter().map(legacy_uav_barrier_for).collect()
}

impl Read {
    /// The kept entries that order execute-indirect after them also order
    /// the clamp's read of the record, a compute shader's (`crate::indirect`)
    /// that stands between them and the fetch: SyncAfter EXECUTE_INDIRECT gets
    /// COMPUTE_SHADING, AccessAfter INDIRECT_ARGUMENT gets SHADER_RESOURCE.
    /// (vkd3d-proton's mapping of the two has both already; D3D12 does not
    /// promise it.)
    fn normalize_globals(&mut self) {
        for g in &mut self.kept {
            #[cfg(feature = "diagnostics")]
            let before = *g;
            normalize_indirect_reads(g, crate::indirect::may_read_arguments());
            #[cfg(feature = "diagnostics")]
            {
                self.widened += u32::from(*g != before);
            }
            // Widen first: the new SRV access participates in the host's
            // layout check. Unsupported pairs keep their sync ordering.
            if !g.global_takes() {
                g.access = [ACCESS_COMMON; 2];
                #[cfg(feature = "diagnostics")]
                {
                    self.any_access += 1;
                }
            }
        }
        #[cfg(feature = "diagnostics")]
        stats::add(stats::ANY_ACCESS, u64::from(self.any_access));
    }

    /// Removes duplicate and strictly subsumed global barriers within a single
    /// `Barrier` call in place.
    ///
    /// Title `GROUP_BUFFER` batches commonly carry many per-buffer barriers with
    /// identical `(sync, access)` masks, all of which map to global barriers on
    /// the host. Coalescing them after [`Self::normalize_globals`]
    /// sends only the minimal incomparable set to `ID3D12GraphicsCommandList7::Barrier`.
    #[cfg(test)]
    fn coalesce_globals(&mut self) {
        self.coalesce_globals_for(false);
    }

    fn coalesce_globals_for(&mut self, keep_cp_reads: bool) {
        if self.kept.len() <= 1 {
            return;
        }
        if self.kept.contains(&FULL)
            && (!keep_cp_reads || !self.kept.iter().any(|g| g.targets_cp_read()))
        {
            self.kept.clear();
            self.kept.push(FULL);
            return;
        }
        let mut write = 0usize;
        for read in 0..self.kept.len() {
            let g = self.kept[read];
            if self.kept[..write].iter().any(|prev| prev.subsumes_for(g, keep_cp_reads)) {
                continue;
            }
            if keep_cp_reads
                && g.targets_cp_read()
                && self.kept[..write].iter().any(|prev| *prev != g && prev.subsumes(g))
            {
                KEEP_CP_READS_COALESCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            let mut keep = 0usize;
            for i in 0..write {
                let prev = self.kept[i];
                if !g.subsumes_for(prev, keep_cp_reads) {
                    if keep_cp_reads && prev.targets_cp_read() && prev != g && g.subsumes(prev) {
                        KEEP_CP_READS_COALESCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    self.kept[keep] = prev;
                    keep += 1;
                }
            }
            self.kept[keep] = g;
            write = keep + 1;
        }
        self.kept.truncate(write);
    }

    #[inline]
    fn copy_index(&mut self, copy: &std::sync::Arc<crate::resource::HostTexture>) -> usize {
        let next = self.copies.len();
        if next >= TEXTURE_COPY_LINEAR_LIMIT {
            return self.indexed_copy(copy, next);
        }
        if let Some(at) = self.copies.iter().position(|held| std::sync::Arc::ptr_eq(held, copy)) {
            return at;
        }
        self.copies.push(copy.clone());
        next
    }

    #[inline(never)]
    fn indexed_copy(&mut self, copy: &std::sync::Arc<crate::resource::HostTexture>, next: usize) -> usize {
        use std::{collections::hash_map::Entry, sync::Arc};

        if self.copy_indices.is_empty() {
            self.copy_indices.extend(
                self.copies.iter().enumerate().map(|(at, held)| (Arc::as_ptr(held) as usize, at)),
            );
        }
        match self.copy_indices.entry(Arc::as_ptr(copy) as usize) {
            Entry::Occupied(at) => *at.get(),
            Entry::Vacant(at) => {
                at.insert(next);
                self.copies.push(copy.clone());
                next
            }
        }
    }

    fn clear_copies(&mut self) {
        use crate::host::Reuse;

        // A single call can contain many groups. Release oversized tables
        // and avoid clearing an already empty table on small calls.
        if !self.copy_indices.is_empty() {
            self.copy_indices.reuse();
        }
        self.copies.clear();
    }

    /// One texture entry of a group, as a barrier on the texture's host
    /// texture (made now if it is not: the module's notes), with what it
    /// says to the list and to the texture's twin.
    fn texture(&mut self, r: &TextureRecord) {
        use windows::core::Interface;
        let resource = r.resource as crate::object::This;
        let Some((copy, twin)) = (!resource.is_null()).then(|| crate::resource::host_side(resource)).flatten() else {
            self.refused += 1;
            return;
        };
        copy.note_drawn();
        // A texture of the layer's own (an object at a loaded handle,
        // `crate::resource::HostTexture::rest`): its uses move it.
        if copy.rest().is_some() {
            return;
        }
        let depth_unordered = crate::resource::depth_and_unordered(resource);
        let mut before = side(r.layout[0], r.access[0], r.sync[0], depth_unordered);
        let (mut after, mut terminal, tex_narrowed) =
            after_side_for(r.layout[1], r.access[1], r.sync[1], depth_unordered, self.narrow_buffers, self.direct);
        if copy.srv_exact() {
            before = exact_read(r.layout[0], before);
            after = exact_read(r.layout[1], after);
        }
        if self.let_go_joined {
            (after.2, terminal) = let_go::after(after.0, copy.pool_span(), after.2, terminal);
        }
        if tex_narrowed && !self.verify_shadow {
            NARROW_BUF_TEX_TERMINAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        // Title resources each own their host copy; layer-owned textures returned
        // above. Distinct resources cannot alias a copy on this path.
        let at = self.copy_index(&copy);
        let copy_dir = classify_twin_barrier(r.layout);
        let lazy = crate::perf_flags::lazy_depth_twins();
        let twin = if lazy {
            if depth_unordered {
                if copy_dir == TwinBarrierCopy::In {
                    crate::resource::ensure_twin(resource)
                } else {
                    crate::resource::twin_if_made(resource).cloned()
                }
            } else {
                None
            }
        } else {
            twin
        };
        let order = twin_order(twin.is_some(), lazy && depth_unordered, crate::perf_flags::scoped_barriers());
        if order == TwinOrder::Global {
            // The twin has its own transitions around the generated copy. A
            // global barrier cannot express a depth-to-colour layout change.
            self.take_from(Global { sync: r.sync, access: r.access }, false);
        }
        if let Some(twin) = twin {
            if is_unordered_layout(r.layout[1]) {
                twin.usage.note_written();
            }
            if order == TwinOrder::Scoped {
                self.note_twin_uav(&twin, r.layout, r.sync, r.sub);
            }
            match copy_dir {
                TwinBarrierCopy::In => self.twins.push((true, at, twin, r.sub)),
                TwinBarrierCopy::Out => self.twins.push((false, at, twin, r.sub)),
                TwinBarrierCopy::None => {}
            }
        }
        let mut sync_before = before.2;
        let mut flags = r.flags;
        let pool_touched = self.handle_pooled_take(&copy, r, &mut sync_before, &mut flags);
        self.textures.push(Texture {
            sync: [sync_before, after.2],
            access: [before.1, after.1],
            layout: [before.0, after.0],
            resource: copy.texture.as_raw(),
            sub: r.sub,
            flags,
        });
        self.says.push((at, pool_touched || written_layout(r.layout[1]), terminal));
    }

    /// Shared alias-pool transition handling for both [`Read::texture`] and
    /// [`Read::texture_fast`] (keeps `SwitchMode::Verify` identical).
    ///
    /// Returns `true` whenever the alias-pool entry touches host memory or
    /// compression metadata (either via a zero/poison fill or via a kept
    /// `LAYOUT_UNDEFINED -> target` `DISCARD` transition whose zero-fill was
    /// skipped).
    fn handle_pooled_take(
        &mut self,
        copy: &crate::resource::HostTexture,
        r: &TextureRecord,
        sync_before: &mut u32,
        flags: &mut u32,
    ) -> bool {
        if r.layout[0] != LAYOUT_UNDEFINED || r.layout[1] == LAYOUT_UNDEFINED || !copy.pooled() {
            return false;
        }
        pooled_entry_fixup(r.layout, copy.promoted_rt(), sync_before, flags);
        // SAFETY: a plain query on a live resource.
        let desc = unsafe { copy.texture.GetDesc() };
        let Some(taken) = taken(r.layout, r.flags, desc.Flags, desc.Format.0 as u32, desc.SampleDesc.Count) else {
            return false;
        };
        let taken = if crate::perf_flags::alias_zero_targets() {
            zeroed_target(taken, r.layout[1], desc.Flags, desc.Format.0 as u32, desc.SampleDesc.Count)
        } else {
            taken
        };
        // (A compute list clears nothing: only its copies are fills.)
        let fills = taken == Taken::Copied || (self.direct && taken == Taken::Cleared);
        if fills && self.fills_left_out {
            if !self.verify_shadow {
                crate::discard_zero::note_fill_left_out();
            }
            // The title's own barrier stands, with its wait and its discard.
            preserve_skipped_discard_transition(r.layout, sync_before, flags);
            return true;
        }
        if self.direct {
            if matches!(taken, Taken::Cleared | Taken::Copied) && !crate::discard_zero::mode().is_off() {
                match crate::discard_zero::classify(&desc, r.layout[1], r.sub, !self.verify_shadow) {
                    crate::discard_zero::Act::Skip => {
                        preserve_skipped_discard_transition(r.layout, sync_before, flags);
                        return true;
                    }
                    crate::discard_zero::Act::Poison => self.poisoned.push(self.textures.len()),
                    crate::discard_zero::Act::Zero => {}
                }
            }
            note_taken(taken);
            let list = match taken {
                Taken::Cleared => Some(&mut self.zeroed),
                Taken::Copied => Some(&mut self.copied),
                _ => None,
            };
            let zeros = list.is_some();
            if let Some(list) = list {
                list.push(self.textures.len());
            }
            zeros
        } else if taken == Taken::Copied {
            if !crate::discard_zero::mode().is_off() {
                match crate::discard_zero::classify(&desc, r.layout[1], r.sub, !self.verify_shadow) {
                    crate::discard_zero::Act::Skip => {
                        preserve_skipped_discard_transition(r.layout, sync_before, flags);
                        return true;
                    }
                    crate::discard_zero::Act::Poison => self.poisoned.push(self.textures.len()),
                    crate::discard_zero::Act::Zero => {}
                }
            }
            // Compute lists cannot call ClearRenderTargetView, but CopyTextureRegion
            // for non-RT UAV textures (`Taken::Copied`) is valid on compute lists.
            note_taken(taken);
            self.copied.push(self.textures.len());
            true
        } else {
            false
        }
    }

    /// Records a scoped legacy UAV sync requirement on `twin` under
    /// `XIAOHU_SCOPED_BARRIERS` instead of promoting the title texture barrier
    /// into a global barrier.
    fn note_twin_uav(
        &mut self,
        twin: &std::sync::Arc<crate::resource::Twin>,
        layout: [u32; 2],
        sync: [u32; 2],
        sub: [u32; 6],
    ) {
        let include_colour = match classify_twin_sync(layout, sync, twin.through.is_some(), sub) {
            TwinSyncAction::None => return,
            TwinSyncAction::PlaneOnly => {
                if twin.plane.is_none() {
                    return;
                }
                false
            }
            TwinSyncAction::ColourAndPlane => true,
        };
        if let Some((_, existing_colour)) =
            self.twin_uavs.iter_mut().find(|(t, _)| std::sync::Arc::ptr_eq(t, twin))
        {
            *existing_colour |= include_colour;
        } else {
            self.twin_uavs.push((twin.clone(), include_colour));
        }
    }

    fn keep(&mut self, g: Global) {
        self.keep_from(g, true);
    }

    fn keep_from(&mut self, mut g: Global, from_buffer: bool) {
        if self.narrow_indirect_clamp
            && from_buffer
            && let Some(narrowed) = narrow_indirect_record_before(g, self.direct)
        {
            g = narrowed;
            if !self.verify_shadow {
                INDIRECT_CLAMP_NARROW_BEFORE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        }
        let orders = g.orders_indirect();
        self.orders_indirect |= orders;
        self.orders_indirect_buffer |= from_buffer && orders;
        if from_buffer && orders && g.from_buffer_write() {
            self.orders_indirect_write = true;
        }
        self.kept.push(g);
    }

    /// Enhanced Barriers, "Split Barriers": a begin and its end must
    /// match. At record time we cannot rule out an end in this execution
    /// scope. A global cannot carry SYNC_SPLIT (no resource for the driver
    /// to track). Both halves are outside SYNC_IMAGE and go through
    /// `take`'s FULL fallback, even for read pairs.
    fn take_buffer(&mut self, g: Global, covered: bool, keep_cp_reads: bool) {
        if covered && g.buffer_reads() {
            if keep_cp_reads && g.targets_cp_read() {
                KEEP_CP_READS_AFTER_FULL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            } else {
                #[cfg(feature = "diagnostics")]
                {
                    self.rar += 1;
                }
                return;
            }
        }
        #[cfg(feature = "diagnostics")]
        if g.sync[1] == windows::Win32::Graphics::Direct3D12::D3D12_BARRIER_SYNC_SPLIT.0 as u32 {
            self.split_begins += 1;
        }
        self.take(g);
    }

    /// Fused `take_buffer` for `XIAOHU_FAST_BARRIERS`.
    fn take_buffer_fused(&mut self, g: Global, covered: bool, keep_cp_reads: bool) {
        if covered && g.buffer_reads() {
            if keep_cp_reads && g.targets_cp_read() {
                KEEP_CP_READS_AFTER_FULL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            } else {
                #[cfg(feature = "diagnostics")]
                {
                    self.rar += 1;
                }
                return;
            }
        }
        #[cfg(feature = "diagnostics")]
        if g.sync[1] == windows::Win32::Graphics::Direct3D12::D3D12_BARRIER_SYNC_SPLIT.0 as u32 {
            self.split_begins += 1;
        }
        self.take_fused(g);
    }

    /// Fused `keep` + `widen` + `host_access` for `XIAOHU_FAST_BARRIERS`.
    fn keep_fused(&mut self, g: Global) {
        self.keep_fused_from(g, true);
    }

    fn keep_fused_from(&mut self, mut g: Global, from_buffer: bool) {
        if self.narrow_indirect_clamp
            && from_buffer
            && let Some(narrowed) = narrow_indirect_record_before(g, self.direct)
        {
            g = narrowed;
            if !self.verify_shadow {
                INDIRECT_CLAMP_NARROW_BEFORE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        }
        let orders = g.orders_indirect();
        self.orders_indirect |= orders;
        self.orders_indirect_buffer |= from_buffer && orders;
        if from_buffer && orders && g.from_buffer_write() {
            self.orders_indirect_write = true;
        }
        #[cfg(feature = "diagnostics")]
        let before = g;
        normalize_indirect_reads(&mut g, crate::indirect::may_read_arguments());
        #[cfg(feature = "diagnostics")]
        {
            self.widened += u32::from(g != before);
        }
        if !g.global_takes() {
            g.access = [ACCESS_COMMON, ACCESS_COMMON];
            #[cfg(feature = "diagnostics")]
            {
                self.any_access += 1;
            }
        }
        self.kept.push(g);
    }

    /// Fused `take` + `widen` + `host_access` for `XIAOHU_FAST_BARRIERS`.
    fn take_fused(&mut self, g: Global) {
        self.take_fused_from(g, true);
    }

    fn take_fused_from(&mut self, g: Global, from_buffer: bool) {
        let norm_sync = |s: u32| if s & SYNC_ALL != 0 { SYNC_ALL } else { s };
        if !g.known() {
            #[cfg(feature = "diagnostics")]
            stats::add(stats::UNKNOWN_VALUES, 1);
            self.keep_fused_from(FULL, from_buffer);
        } else if g.sync[0] == SYNC_NONE && g.sync[1] == SYNC_NONE {
            self.dropped[0] += 1;
        } else if g.sync[0] == SYNC_NONE || g.sync[1] == SYNC_NONE {
            if self.narrow_buffers
                && from_buffer
                && let Some((narrowed, kind)) = narrow_buffer_single_none(g, self.direct)
            {
                if !self.verify_shadow {
                    let ctr = match kind {
                        NarrowBufferKind::SyncNoneAcq => &NARROW_BUF_SYNC_NONE_ACQ,
                        NarrowBufferKind::SyncNoneRelRead => &NARROW_BUF_SYNC_NONE_REL_READ,
                        NarrowBufferKind::SyncNoneRelWrite => &NARROW_BUF_SYNC_NONE_REL_WRITE,
                    };
                    ctr.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                self.keep_fused_from(narrowed, from_buffer);
            } else if g.sync[0] == SYNC_NONE {
                self.keep_fused_from(
                    Global { sync: [SYNC_ALL, norm_sync(g.sync[1])], access: [ACCESS_COMMON, ACCESS_COMMON] },
                    from_buffer,
                );
            } else {
                self.keep_fused_from(
                    Global { sync: [norm_sync(g.sync[0]), SYNC_ALL], access: [ACCESS_COMMON, ACCESS_COMMON] },
                    from_buffer,
                );
            }
        } else if self.narrow_buffers
            && from_buffer
            && let Some(narrowed) = narrow_buffer_two_sided(g, self.direct)
        {
            if !self.verify_shadow {
                NARROW_BUF_SYNC_ALL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            self.keep_fused_from(narrowed, from_buffer);
        } else {
            self.keep_fused_from(
                Global { sync: [norm_sync(g.sync[0]), norm_sync(g.sync[1])], access: g.access },
                from_buffer,
            );
        }
    }

    /// Fast texture entry decode using lock-free `host_side_ref` and fused global take.
    fn texture_fast(&mut self, r: &TextureRecord, linear: bool) {
        use windows::core::Interface;
        let resource = r.resource as crate::object::This;
        let Some((copy, twin)) = (!resource.is_null()).then(|| crate::resource::host_side_ref(resource)).flatten() else {
            self.refused += 1;
            return;
        };
        copy.note_drawn();
        if copy.rest().is_some() {
            return;
        }
        let depth_unordered = crate::resource::depth_and_unordered(resource);
        let mut before = side(r.layout[0], r.access[0], r.sync[0], depth_unordered);
        let (mut after, mut terminal, tex_narrowed) =
            after_side_for(r.layout[1], r.access[1], r.sync[1], depth_unordered, self.narrow_buffers, self.direct);
        if copy.srv_exact() {
            before = exact_read(r.layout[0], before);
            after = exact_read(r.layout[1], after);
        }
        if self.let_go_joined {
            (after.2, terminal) = let_go::after(after.0, copy.pool_span(), after.2, terminal);
        }
        if tex_narrowed && !self.verify_shadow {
            NARROW_BUF_TEX_TERMINAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        let at = if linear {
            let at = self.copies.len();
            self.copies.push(copy.clone());
            at
        } else {
            self.copy_index(copy)
        };
        let copy_dir = classify_twin_barrier(r.layout);
        let lazy = crate::perf_flags::lazy_depth_twins();
        let twin = if lazy {
            if depth_unordered {
                if copy_dir == TwinBarrierCopy::In {
                    crate::resource::ensure_twin_ref(resource)
                } else {
                    crate::resource::twin_if_made(resource)
                }
            } else {
                None
            }
        } else {
            twin.as_ref()
        };
        let order = twin_order(twin.is_some(), lazy && depth_unordered, crate::perf_flags::scoped_barriers());
        if order == TwinOrder::Global {
            self.take_fused_from(Global { sync: r.sync, access: r.access }, false);
        }
        if let Some(twin) = twin {
            if is_unordered_layout(r.layout[1]) {
                twin.usage.note_written();
            }
            if order == TwinOrder::Scoped {
                self.note_twin_uav(twin, r.layout, r.sync, r.sub);
            }
            match copy_dir {
                TwinBarrierCopy::In => self.twins.push((true, at, twin.clone(), r.sub)),
                TwinBarrierCopy::Out => self.twins.push((false, at, twin.clone(), r.sub)),
                TwinBarrierCopy::None => {}
            }
        }
        let mut sync_before = before.2;
        let mut flags = r.flags;
        let pool_touched = self.handle_pooled_take(&copy, r, &mut sync_before, &mut flags);
        self.textures.push(Texture {
            sync: [sync_before, after.2],
            access: [before.1, after.1],
            layout: [before.0, after.0],
            resource: copy.texture.as_raw(),
            sub: r.sub,
            flags,
        });
        self.says.push((at, pool_touched || written_layout(r.layout[1]), terminal));
    }

    /// One entry of a group: kept, dropped, or made [`FULL`].
    fn take(&mut self, g: Global) {
        self.take_from(g, true);
    }

    fn take_from(&mut self, g: Global, from_buffer: bool) {
        let norm_sync = |s: u32| if s & SYNC_ALL != 0 { SYNC_ALL } else { s };
        if !g.known() {
            #[cfg(feature = "diagnostics")]
            stats::add(stats::UNKNOWN_VALUES, 1);
            self.keep_from(FULL, from_buffer);
        } else if g.sync[0] == SYNC_NONE && g.sync[1] == SYNC_NONE {
            self.dropped[0] += 1;
        } else if g.sync[0] == SYNC_NONE || g.sync[1] == SYNC_NONE {
            if self.narrow_buffers
                && from_buffer
                && let Some((narrowed, kind)) = narrow_buffer_single_none(g, self.direct)
            {
                if !self.verify_shadow {
                    let ctr = match kind {
                        NarrowBufferKind::SyncNoneAcq => &NARROW_BUF_SYNC_NONE_ACQ,
                        NarrowBufferKind::SyncNoneRelRead => &NARROW_BUF_SYNC_NONE_REL_READ,
                        NarrowBufferKind::SyncNoneRelWrite => &NARROW_BUF_SYNC_NONE_REL_WRITE,
                    };
                    ctr.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                self.keep_from(narrowed, from_buffer);
            } else if g.sync[0] == SYNC_NONE {
                self.keep_from(
                    Global { sync: [SYNC_ALL, norm_sync(g.sync[1])], access: [ACCESS_COMMON, ACCESS_COMMON] },
                    from_buffer,
                );
            } else {
                self.keep_from(
                    Global { sync: [norm_sync(g.sync[0]), SYNC_ALL], access: [ACCESS_COMMON, ACCESS_COMMON] },
                    from_buffer,
                );
            }
        } else if self.narrow_buffers
            && from_buffer
            && let Some(narrowed) = narrow_buffer_two_sided(g, self.direct)
        {
            if !self.verify_shadow {
                NARROW_BUF_SYNC_ALL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            self.keep_from(narrowed, from_buffer);
        } else {
            self.keep_from(
                Global { sync: [norm_sync(g.sync[0]), norm_sync(g.sync[1])], access: g.access },
                from_buffer,
            );
        }
    }
}

/// The ops line of a title call `(count, groups)` that [`read`] read into
/// `read`: each entry in the title's order, then what was kept, and what the
/// host was given (`recorded`).
#[cfg(feature = "diagnostics")]
pub(crate) fn describe(count: u32, groups: *const u8, read: &Read, recorded: &str) -> String {
    let mut text = String::from("title barriers:");
    if groups.is_null() || count > MOST_GROUPS {
        text.push_str(&format!(" {count} groups at {groups:?}: not read"));
    } else {
        // SAFETY: as in `read`.
        let groups = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
        let mut first = true;
        for group in groups {
            let mut entry = |s: String| {
                text.push_str(if first { " " } else { "; " });
                text.push_str(&s);
                first = false;
            };
            match group.kind {
                _ if group.records.is_null() || group.count == 0 || group.count > MOST_RECORDS => {
                    entry(format!("group of type {} with {} records: not read", group.kind, group.count))
                }
                GROUP_BUFFER => {
                    // SAFETY: as in `read`.
                    let records = unsafe {
                        std::slice::from_raw_parts(group.records.cast::<BufferRecord>(), group.count as usize)
                    };
                    for r in records {
                        let range = if (r.offset, r.size) == (0, u64::MAX) {
                            String::new()
                        } else {
                            format!(" range {:#x}+{:#x}", r.offset, r.size)
                        };
                        entry(format!(
                            "buffer {:#x}{range} {}",
                            r.resource,
                            Global { sync: r.sync, access: r.access }.text()
                        ));
                    }
                }
                GROUP_TEXTURE => {
                    // SAFETY: as in `read`.
                    let records = unsafe {
                        std::slice::from_raw_parts(group.records.cast::<TextureRecord>(), group.count as usize)
                    };
                    for r in records {
                        let s = r.sub;
                        entry(format!(
                            "texture {:#x} sub {}+{} {}+{} plane {}+{} {} layout {}>{} flags {:#x}",
                            r.resource,
                            s[0],
                            s[1],
                            s[2],
                            s[3],
                            s[4],
                            s[5],
                            Global { sync: r.sync, access: r.access }.text(),
                            layout_name(r.layout[0]),
                            layout_name(r.layout[1]),
                            r.flags
                        ));
                    }
                }
                kind => entry(format!("group of unknown type {kind} with {} records", group.count)),
            }
        }
    }
    let widened = if read.widened > 0 {
        format!(" ({} given COMPUTE_SHADING / SHADER_RESOURCE for the clamp's read)", read.widened)
    } else {
        String::new()
    };
    let widened = if read.any_access > 0 {
        format!("{widened} ({} given any access: pairs no global barrier takes)", read.any_access)
    } else {
        widened
    };
    text.push_str(&format!(
        " -> {} global{widened}, {} dropped (SyncBefore NONE {}, SyncAfter NONE {}, covered reads {}){}; {recorded}",
        read.kept.len(),
        read.dropped[0] + read.dropped[1] + read.rar,
        read.dropped[0],
        read.dropped[1],
        read.rar,
        if read.orders_indirect { ", orders execute-indirect" } else { "" },
    ));
    text
}

const RT_STAGES: u32 = SYNC_BUILD_RTAS | SYNC_COPY_RTAS | SYNC_COMPUTE_SHADING;
const RT_WRITES: u32 = ACCESS_RTAS_WRITE | ACCESS_UNORDERED_ACCESS;

/// Bound the linear hazard scans between RT barriers to 1 KiB of address pairs.
pub(crate) const MAX_RT_RANGES: usize = 64;

fn rt_post_global(is_compute_list: bool) -> Global {
    let shading = if is_compute_list { SYNC_COMPUTE_SHADING } else { SYNC_ALL_SHADING };
    Global {
        sync: [RT_STAGES, shading | SYNC_BUILD_RTAS | SYNC_COPY_RTAS | SYNC_COPY],
        // BUILD_RTAS and COPY_RTAS both require RTAS_WRITE on their side of the barrier.
        access: [RT_WRITES, RT_WRITES | ACCESS_RTAS_READ | ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE],
    }
}

// One recording thread owns the command stream. With batching enabled, the
// relaxed flag avoids taking the mutex on empty draws, dispatches and copies.
// The default-off path returns before reading it. The mutex protects storage,
// never a D3D12 call.
#[derive(Default)]
pub(crate) struct Pending {
    enabled: bool,
    active: std::sync::atomic::AtomicBool,
    batch: std::sync::Mutex<RtBatch>,
    work: Option<Box<Work>>,
}

// One recording thread, as for RT above. The relaxed flags only skip empty
// drains. Never hold a storage lock across a driver call.
#[derive(Default)]
struct Work {
    copying: std::sync::atomic::AtomicBool,
    copies: std::sync::Mutex<Vec<CopySide>>,
}

/// A live resource of known independent storage. A texture or committed
/// readback block is tracked whole. Buffers also carry both address ranges.
#[derive(Clone)]
pub(crate) struct CopySide {
    // Runs store source/destination pairs in recording order.
    target: Option<ID3D12Resource>,
    texture: Option<(u32, u32)>,
    #[cfg(feature = "diagnostics")]
    site: CopySite,
    resource: usize,
    ranges: Option<[(u64, u64); 2]>,
}

impl CopySide {
    /// The caller has ruled out aliased placements.
    pub(crate) fn whole(resource: usize) -> Self {
        Self {
            target: None,
            texture: None,
            #[cfg(feature = "diagnostics")]
            site: CopySite::Owned,
            resource,
            ranges: None,
        }
    }

    /// Reject null, empty and wrapping spans rather than guessing disjointness.
    pub(crate) fn buffer(resource: usize, title: u64, gpu: u64, len: u64) -> Option<Self> {
        if resource == 0 || title == 0 || gpu == 0 || len == 0 {
            return None;
        }
        let ranges = [(title, title.checked_add(len)?), (gpu, gpu.checked_add(len)?)];
        Some(Self { ranges: Some(ranges), ..Self::whole(resource) })
    }

    fn meets(&self, other: &Self) -> bool {
        self.resource == other.resource
            || self.ranges.zip(other.ranges).is_some_and(|(a, b)| {
                crate::rt::ranges_overlap(a[0], b[0]) || crate::rt::ranges_overlap(a[1], b[1])
            })
    }
}

#[derive(Default)]
struct RtBatch {
    ranges: Vec<(u64, u64)>,
    top: bool,
}

impl Pending {
    /// Use the process-wide opt-in once, then keep the answer on each host list.
    /// The default path must not read an atomic in draw/dispatch/copy/wait hot paths.
    pub(crate) fn from_switch() -> Self {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        static COPIES: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let rt = *ENABLED.get_or_init(|| {
            xiaohu_core::switch::on_either(
                "XIAOHU_D3D12_DEFERRED_RT_BARRIERS",
                "VICTORY_D3D12_DEFERRED_RT_BARRIERS",
            )
        });
        let copies = *COPIES.get_or_init(|| {
            xiaohu_core::switch::on_either(
                "XIAOHU_BATCH_COPY_BARRIERS",
                "VICTORY_BATCH_COPY_BARRIERS",
            )
        });
        Self::with_copies(rt, copies)
    }

    fn with_copies(enabled: bool, copies: bool) -> Self {
        Self { work: copies.then(Box::default), ..Self::with_deferred(enabled) }
    }

    /// Whether to resolve copy storage for hazard checks (`XIAOHU_BATCH_COPY_BARRIERS`, default OFF).
    #[inline]
    pub(crate) fn batch_copies(&self) -> bool {
        self.work.is_some()
    }

    pub(crate) fn with_deferred(enabled: bool) -> Self {
        Self { enabled, ..Self::default() }
    }

    #[inline]
    pub(crate) fn is_enabled(&self) -> bool {
        self.enabled
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, RtBatch> {
        self.batch.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Discard pending work when the recording itself is discarded.
    pub(crate) fn clear(&self) {
        if let Some(w) = &self.work {
            w.take_copies();
        }
        if !self.enabled {
            return;
        }
        if self.active.load(std::sync::atomic::Ordering::Relaxed) {
            let mut batch = self.lock();
            self.active.store(false, std::sync::atomic::Ordering::Relaxed);
            batch.ranges.clear();
        }
    }
}

/// Order a build or copy when deferred RT batching is enabled: reserve its
/// post barrier so adjacent same-level operations with disjoint scratch, AS
/// and pool ranges can share it. When disabled, this is a no-op and callers
/// record legacy UAV barriers directly.
pub(crate) fn begin_rt(list: &HostList, top: bool, ranges: impl Iterator<Item = (u64, u64)> + Clone) {
    flush_work(list);
    let pending = &list.pending_barriers;
    if !pending.enabled {
        return;
    }
    if pending.active.load(std::sync::atomic::Ordering::Relaxed) {
        let mut batch = pending.lock();
        let room = MAX_RT_RANGES - batch.ranges.len();
        if pending.active.load(std::sync::atomic::Ordering::Relaxed)
            && batch.top == top
            && room != 0
            && ranges.clone().enumerate().all(|(i, r)| {
                i < room && !batch.ranges.iter().any(|&old| crate::rt::ranges_overlap(r, old))
            })
        {
            batch.ranges.extend(ranges);
            return;
        }
    }
    flush(list);
    rt_before(list);
    let mut batch = pending.lock();
    batch.top = top;
    batch.ranges.clear();
    // A single large build run can exceed the limit. A full batch always
    // flushes before the next run, so no later check relies on the omitted tail.
    batch.ranges.extend(ranges.take(MAX_RT_RANGES));
    pending.active.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Also used between overlapping scratch or destination writes in a build run.
pub(crate) fn rt_before(list: &HostList) {
    crate::indirect_coalesce::flush(list);
    let shading = if list.compute_list { SYNC_COMPUTE_SHADING } else { SYNC_ALL_SHADING };
    let g = Global {
        // Earlier shaders may still read the positions being overwritten.
        sync: [SYNC_BUILD_RTAS | SYNC_COPY_RTAS | shading | SYNC_COPY, RT_STAGES],
        access: [
            RT_WRITES | ACCESS_RTAS_READ | ACCESS_SHADER_RESOURCE | ACCESS_COPY_DEST,
            RT_WRITES | ACCESS_RTAS_READ | ACCESS_SHADER_RESOURCE,
        ],
    };
    list.noted_barrier();
    record(&list.list7, &[g], &[]);
    dirty_stages::observe_global(list, g);
    #[cfg(feature = "diagnostics")]
    recorded(list, stats::SITE_RT_BEFORE);
}

/// Narrow `SYNC_BUILD_RTAS -> SYNC_BUILD_RTAS` barrier for overlapping
/// scratch/destination builds or BLAS-to-TLAS handoff under
/// `XIAOHU_RT_FAST_BARRIERS=1`, without stalling compute position copies or
/// graphics draws.
pub(crate) const fn rt_build_overlap_global() -> Global {
    Global {
        sync: [SYNC_BUILD_RTAS, SYNC_BUILD_RTAS],
        access: [RT_WRITES, RT_WRITES | ACCESS_RTAS_READ],
    }
}

/// Emits [`rt_build_overlap_global`] on `list`.
pub(crate) fn rt_build_overlap(list: &HostList) {
    crate::indirect_coalesce::flush(list);
    let g = rt_build_overlap_global();
    list.noted_barrier();
    record(&list.list7, &[g], &[]);
    dirty_stages::observe_global(list, g);
    #[cfg(feature = "diagnostics")]
    recorded(list, stats::SITE_RT_BEFORE);
}

/// Compute- and RT-scoped post-build barrier for `XIAOHU_RT_FAST_BARRIERS=1`:
/// all ray-query shaders (both shipped replacements and translated `HwStage::Cs`
/// ray-query loops) run exclusively on compute stages, so `SyncAfter` omits
/// vertex/mesh/pixel/ROP stages and allows subsequent graphics draws to overlap
/// with RT builds.
pub(crate) const fn rt_post_compute_global(has_compute_writes: bool) -> Global {
    let sync_before = if has_compute_writes {
        SYNC_BUILD_RTAS | SYNC_COMPUTE_SHADING
    } else {
        SYNC_BUILD_RTAS
    };
    Global {
        sync: [
            sync_before,
            SYNC_COMPUTE_SHADING
                | SYNC_BUILD_RTAS
                | SYNC_COPY_RTAS
                | SYNC_COPY
                | SYNC_EMIT_RTAS_POSTBUILD,
        ],
        access: [
            RT_WRITES,
            RT_WRITES | ACCESS_RTAS_READ | ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE,
        ],
    }
}

/// Emits [`rt_post_compute_global`] on `list`.
pub(crate) fn rt_post_compute(list: &HostList, has_compute_writes: bool) {
    crate::indirect_coalesce::flush(list);
    let g = rt_post_compute_global(has_compute_writes);
    list.noted_barrier();
    #[cfg(feature = "diagnostics")]
    recorded(list, stats::SITE_RT_AFTER);
    record(&list.list7, &[g], &[]);
    dirty_stages::observe_global(list, g);
}

/// Order prior writes to the instance array and atomic counters before reuse.
pub(crate) fn instance_wait(list: &HostList) {
    crate::indirect_coalesce::flush(list);
    let g = Global {
        sync: [SYNC_COMPUTE_SHADING; 2],
        access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE | ACCESS_UNORDERED_ACCESS],
    };
    list.noted_barrier();
    record(&list.list7, &[g], &[]);
    dirty_stages::observe_global(list, g);
}

const MAX_SIDES: usize = 64;
type CopyRun = smallvec::SmallVec<[CopySide; MAX_SIDES]>;

impl Work {
    fn take_copies(&self) -> Option<CopyRun> {
        use std::sync::atomic::Ordering::Relaxed;
        if !self.copying.load(Relaxed) {
            return None;
        }
        self.copying.store(false, Relaxed);
        Some(self.copies.lock().unwrap_or_else(|e| e.into_inner()).drain(..).collect())
    }
}

/// Attach both directional targets or neither. The list pins the handles
/// through execution when recording the first barrier for this pair.
pub(crate) fn owned_pair(
    mut sides: [CopySide; 2],
    src: &crate::shadow::Shadow,
    dst: &crate::shadow::Shadow,
) -> [CopySide; 2] {
    if narrow_buffers()
        && src.buffer != dst.buffer
        && let Some((a, Some(b))) = copy_scopes(Wait::CopyBefore, false)
        && copy_allows(src, a)
        && copy_allows(dst, b)
    {
        sides[0].target = Some(src.buffer.clone());
        sides[1].target = Some(dst.buffer.clone());
    }
    sides
}

/// Origin of an owned copy wait for diagnostic attribution.
#[derive(Clone, Copy)]
pub(crate) enum CopySite {
    #[cfg(feature = "diagnostics")]
    Owned,
    FootprintUpload,
    ReadBack,
    IntoBlock,
}

/// Immediate completion for copies outside a deferred run.
pub(crate) enum CopyEnd {
    Deferred,
    Global(CopySite),
    Mixed([CopySide; 2]),
}

impl CopyEnd {
    /// Finish immediately unless the run owns the trailing wait.
    pub(crate) fn finish(self, list: &HostList) {
        match self {
            Self::Deferred => {}
            Self::Global(_site) => {
                #[cfg(feature = "diagnostics")]
                stats::copy_wait(false, _site);
                wait(list, Wait::CopyAfter);
            }
            Self::Mixed(pair) => finish_run(list, &pair),
        }
    }
}

/// Unaligned uploads pass through a temporary resource with its own transition.
pub(crate) fn footprint_before(list: &HostList) {
    #[cfg(feature = "diagnostics")]
    stats::copy_wait(false, CopySite::FootprintUpload);
    wait(list, Wait::CopyBefore);
}

/// Both resources must be independent. A missing layout still permits global batching.
pub(crate) fn mixed_copy(
    list: &HostList,
    site: CopySite,
    sides: Option<[CopySide; 2]>,
    buffer: &ID3D12Resource,
    shadow: Option<&crate::shadow::Shadow>,
    texture: Option<(&ID3D12Resource, u32, u32)>,
) -> CopyEnd {
    let upload = matches!(site, CopySite::FootprintUpload);
    let mut sides = sides.filter(|[a, b]| !a.meets(b));
    if let Some(pair) = &mut sides {
        #[cfg(feature = "diagnostics")]
        for side in &mut *pair {
            side.site = site;
        }
        let i = usize::from(!upload);
        let access = if upload { ACCESS_COPY_DEST } else { ACCESS_COPY_SOURCE };
        if narrow_buffers()
            && let Some((tex, sub, layout)) = texture
            && holds(layout, access)
            && let Some((src, Some(dst))) = copy_scopes(Wait::CopyBefore, false)
            && shadow.map_or_else(
                // (A read-back block takes no barrier of its own.)
                || matches!(site, CopySite::IntoBlock) && host_buffer_allows(buffer, dst),
                |copy| copy_allows(copy, if upload { src } else { dst }),
            )
        {
            pair[i].target = Some(buffer.clone());
            pair[1 - i].target = Some(tex.clone());
            pair[1 - i].texture = Some((sub, layout));
        }
    }
    if list.pending_barriers.batch_copies() && sides.is_some() {
        if before_copy(list, sides) {
            return CopyEnd::Deferred;
        }
    } else if let Some(pair) = sides.filter(|p| p[0].target.is_some()) {
        flush(list);
        emit_run(list, Wait::CopyBefore, &pair);
        return CopyEnd::Mixed(pair);
    } else {
        wait(list, Wait::CopyBefore);
    }
    #[cfg(feature = "diagnostics")]
    stats::copy_wait(false, site);
    CopyEnd::Global(site)
}

fn finish_run(list: &HostList, sides: &[CopySide]) {
    emit_run(list, Wait::CopyAfter, sides);
}

fn emit_run(list: &HostList, wait: Wait, sides: &[CopySide]) {
    let narrow = sides.iter().all(|s| s.target.is_some());
    #[cfg(feature = "diagnostics")]
    {
        // Charge shared waits exactly once, to the copy at that edge of the run.
        let edge = if wait == Wait::CopyBefore { 0 } else { sides.len() - 1 };
        stats::copy_wait(narrow, sides[edge].site);
    }
    if !narrow {
        emit_wait(list, wait);
        return;
    }
    let Some((src, Some(dst))) = copy_scopes(wait, false) else {
        return;
    };
    let mut buffers = smallvec::SmallVec::<[Buffer; MAX_SIDES]>::new();
    let mut textures = smallvec::SmallVec::<[Texture; MAX_SIDES]>::new();
    for (i, side) in sides.iter().enumerate() {
        let resource = side.target.as_ref().expect("checked every target above");
        if wait == Wait::CopyBefore {
            list.keep(resource);
        }
        let g = if i % 2 == 0 { src } else { dst };
        if let Some((sub, layout)) = side.texture {
            textures.push(Texture {
                sync: g.sync,
                access: g.access,
                layout: [layout; 2],
                resource: resource.as_raw(),
                sub: [sub, 0, 0, 0, 0, 0],
                flags: 0,
            });
        } else {
            buffers.push(buffer_barrier(resource, g));
        }
    }
    list.after_full_barrier.store(false, std::sync::atomic::Ordering::Relaxed);
    list.noted_barrier();
    list.leave_mesh();
    record_groups(&list.list7, &[], &buffers, &textures);
    drop_covered::opaque(list);
    if wait == Wait::CopyAfter {
        if crate::indirect_batch::light_on() {
            crate::indirect_batch::ordered_write(list);
        } else {
            crate::indirect_batch::ordered(list);
        }
    }
    #[cfg(feature = "diagnostics")]
    {
        list.note_op(|| format!("wait (ours, {}): {} buffers, {} textures", wait.name(), buffers.len(), textures.len()));
        recorded(list, wait.site());
        crate::passes::by(wait.site());
    }
}

/// Reserve a copy in the current run. False means the caller must emit
/// CopyAfter immediately. No transition or other GPU work may intervene.
pub(crate) fn before_copy(list: &HostList, sides: Option<[CopySide; 2]>) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    let Some((w, sides)) = list
        .pending_barriers
        .work
        .as_ref()
        .zip(sides.filter(|[a, b]| !a.meets(b)))
    else {
        wait(list, Wait::CopyBefore);
        return false;
    };
    before_buffer_copy(list);
    // Compare both sides with every earlier side, including read/read.
    // Bound the scan and retain the allocation across runs and resets.
    let narrow = sides.iter().all(|s| s.target.is_some());
    let mut run = w.copies.lock().unwrap_or_else(|e| e.into_inner());
    let split = run.len() == MAX_SIDES
        || run.first().is_some_and(|old| old.target.is_some() != narrow)
        || run.iter().any(|old| sides.iter().any(|s| s.meets(old)));
    let previous = split.then(|| run.drain(..).collect::<CopyRun>());
    let first = run.is_empty();
    let before = (first || narrow).then(|| sides.clone());
    run.extend(sides);
    drop(run);
    list.after_full_barrier.store(false, Relaxed);
    if let Some(previous) = previous {
        finish_run(list, &previous);
    }
    // A targeted wait cannot cover a future pair. Order each new pair
    // before its copy, then drain all independent sides together.
    if let Some(before) = before {
        emit_run(list, Wait::CopyBefore, &before);
    }
    w.copying.store(true, Relaxed);
    true
}

/// A potential copy can extend only a copy run.
#[inline]
pub(crate) fn before_buffer_copy(list: &HostList) {
    flush_rt(list);
}

/// Drain non-RT work before exposing the list to arbitrary recording hooks.
#[inline]
pub(crate) fn flush_work(list: &HostList) {
    if let Some(w) = &list.pending_barriers.work {
        if let Some(run) = w.take_copies() {
            finish_run(list, &run);
        }
    }
}

/// Drain pending ordering before graphics, compute, copies, another barrier or Close.
#[inline]
pub(crate) fn flush(list: &HostList) {
    flush_work(list);
    flush_rt(list);
}

#[inline]
fn flush_rt(list: &HostList) {
    if !list.pending_barriers.enabled {
        return;
    }
    if list.pending_barriers.active.load(std::sync::atomic::Ordering::Relaxed) {
        emit_pending_rt(list);
    }
}

fn emit_pending_rt(list: &HostList) {
    let pending = &list.pending_barriers;
    {
        let mut batch = pending.lock();
        if !pending.active.swap(false, std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        batch.ranges.clear();
    }
    record_rt_after(list);
}

fn record_rt_after(list: &HostList) {
    crate::indirect_coalesce::flush(list);
    list.noted_barrier();
    #[cfg(feature = "diagnostics")]
    recorded(list, stats::SITE_RT_AFTER);
    let g = rt_post_global(list.compute_list);
    record(&list.list7, &[g], &[]);
    dirty_stages::observe_global(list, g);
}

/// A wait of the layer's own: what follows it, and why.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Wait {
    /// After the clamp's dispatch, before the executions read its scratch
    /// (`crate::indirect`).
    ClampAfter,
    /// The window visibility list and draw arguments must be visible to later work on this queue.
    WindowVisibility,
    /// Opt-in (`XIAOHU_WINDOW_FENCE=1`): before an indirect draw of
    /// `PS_DistantWindowEmissivesDeferred` (`a09dcf112c9345a7`), ordering
    /// compute UAV writes before indirect argument fetch and all shader reads.
    WindowMask,
    /// Opt-in (`XIAOHU_MESH_ORDER=1`): before each draw of the plants of the fields
    /// (`crate::pipeline::host` `FIELD_PLANTS`), which write memory the next draw may write.
    MeshOrder,
    /// Before a copy on the card (`crate::list` `copy_owned`, the texture
    /// and buffer copies of memory the GPU owns).
    CopyBefore,
    /// Between the two copies through a list buffer of `copy_owned`.
    CopyBetween,
    /// After a copy on the card.
    CopyAfter,
    /// Before a ray-tracing structure copy (Wine-only legacy wait).
    StructureCopyBefore,
    /// After a ray-tracing structure copy (Wine-only legacy wait).
    StructureCopyAfter,
    /// Before the byte dump's copies (`XIAOHU_DUMP_DRAW_BYTES`).
    #[cfg(feature = "diagnostics")]
    Dump,
}

impl Wait {
    /// After `CS_DistanceWindowEmissivesCulling` (`a1f6cdf8874960a9`): orders
    /// its compute UAV writes before later work on this queue (refs #3622).
    pub(crate) fn after_compute(hash: &str) -> Option<Self> {
        (hash == "a1f6cdf8874960a9").then_some(Self::WindowVisibility)
    }

    /// The global barrier it is: from the accesses that may have written
    /// what follows reads, to the access that follows.
    /// - After the clamp: its compute writes before; the fetch after.
    /// - Before a copy: earlier accesses, including copies and uploads
    ///   recorded outside this helper; the copy after, named by its sync.
    /// - Between the two copies through a list buffer: the first copy's
    ///   read of a range the second writes.
    /// - After a copy: its reads and writes before; anything after.
    /// - Before the dump's copies: anything before; the copies after.
    ///
    /// A global barrier whose access before is any (COMMON) has any after:
    /// D3D12 refuses another (the list does not close; vkd3d-proton takes
    /// it), so such a wait names what follows by its sync.
    fn global(self) -> Global {
        match self {
            Wait::ClampAfter => Global {
                sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
            },
            Wait::WindowVisibility => Global {
                sync: [SYNC_COMPUTE_SHADING, SYNC_ALL],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_COMMON],
            },
            Wait::WindowMask => Global {
                sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT | SYNC_ALL_SHADING],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT | ACCESS_SHADER_RESOURCE],
            },
            Wait::MeshOrder => Global {
                sync: [SYNC_VERTEX_SHADING | SYNC_PIXEL_SHADING; 2],
                access: [ACCESS_UNORDERED_ACCESS; 2],
            },
            Wait::CopyBefore => Global { sync: [SYNC_ALL, SYNC_COPY], access: [ACCESS_COMMON, ACCESS_COMMON] },
            Wait::CopyBetween => Global { sync: [SYNC_COPY, SYNC_COPY], access: [ACCESS_COPY_SOURCE, ACCESS_COPY_DEST] },
            Wait::CopyAfter => Global { sync: [SYNC_COPY, SYNC_ALL], access: [ACCESS_COPY_SOURCE | ACCESS_COPY_DEST, ACCESS_COMMON] },
            Wait::StructureCopyBefore => Global {
                sync: [SYNC_BUILD_RTAS | SYNC_COPY_RTAS, SYNC_COPY_RTAS],
                access: [ACCESS_RTAS_WRITE, ACCESS_RTAS_READ],
            },
            Wait::StructureCopyAfter => Global {
                sync: [SYNC_COPY_RTAS | SYNC_BUILD_RTAS, SYNC_ALL],
                access: [ACCESS_RTAS_WRITE, ACCESS_COMMON],
            },
            #[cfg(feature = "diagnostics")]
            Wait::Dump => Global { sync: [SYNC_ALL, SYNC_COPY], access: [ACCESS_COMMON, ACCESS_COMMON] },
        }
    }

    #[cfg(feature = "diagnostics")]
    fn name(self) -> &'static str {
        match self {
            Wait::ClampAfter => "after a clamp",
            Wait::WindowVisibility => "after the window visibility dispatch",
            Wait::WindowMask => "before a distant window draw",
            Wait::MeshOrder => "before a draw of the plants of the fields",
            Wait::CopyBefore => "before a copy on the card",
            Wait::CopyBetween => "between the copies through a list buffer",
            Wait::CopyAfter => "after a copy on the card",
            Wait::StructureCopyBefore => "before a copy of a ray-tracing structure",
            Wait::StructureCopyAfter => "after a copy of a ray-tracing structure",
            Wait::Dump => "before the dump's copies of the draw above",
        }
    }

    #[cfg(feature = "diagnostics")]
    fn site(self) -> usize {
        match self {
            Wait::ClampAfter => stats::SITE_CLAMP_AFTER,
            Wait::WindowVisibility => stats::SITE_WINDOW_VISIBILITY,
            Wait::WindowMask => stats::SITE_WINDOW_MASK,
            Wait::MeshOrder => stats::SITE_SYNC,
            Wait::CopyBefore => stats::SITE_COPY_BEFORE,
            Wait::CopyBetween => stats::SITE_COPY_BETWEEN,
            Wait::CopyAfter => stats::SITE_COPY_AFTER,
            Wait::StructureCopyBefore => stats::SITE_STRUCTURE_COPY_BEFORE,
            Wait::StructureCopyAfter => stats::SITE_STRUCTURE_COPY_AFTER,
            Wait::Dump => stats::SITE_DUMP,
        }
    }
}

/// Records the wait `wait` of the layer's own into `list`: its global
/// barrier ([`Wait::global`]).
pub(crate) fn wait(list: &HostList, wait: Wait) {
    crate::indirect_coalesce::flush(list);
    // The clamp already consumed the dispatch barrier before binding.
    // Its indirect read has no need for the deferred graphics scope.
    if wait != Wait::ClampAfter {
        flush(list);
    }
    emit_wait(list, wait);
}

fn emit_wait(list: &HostList, wait: Wait) {
    list.noted_barrier();
    #[cfg(feature = "diagnostics")]
    {
        let line = || format!("wait (ours, {}): global {}", wait.name(), wait.global().text());
        if wait == Wait::Dump {
            // (Not the dump's draw's number for what follows.)
            crate::capture::keep_last_op(|| list.note_op(line));
        } else {
            list.note_op(line);
        }
        recorded(list, wait.site());
    }
    #[cfg(feature = "diagnostics")]
    crate::passes::by(wait.site());
    list.leave_mesh();
    let global = wait.global();
    if let Some(emitted) = dirty_stages::prune_and_update_global(list, global) {
        record(&list.list7, &[emitted], &[]);
        drop_covered::barrier(list, &[emitted], &[]);
    }
    // A wait of ours that orders execute-indirect after it (after a copy
    // on the card: anything) ends the batch clamp's open stretch; the
    // clamp's own wait does not (`crate::indirect_batch`).
    if wait != Wait::ClampAfter && wait.global().orders_indirect() {
        if crate::indirect_batch::light_on() {
            if crate::indirect_batch::ends_stretch(wait.global().from_buffer_write(), true, list.is_fed_dirty()) {
                crate::indirect_batch::ordered_write(list);
            }
        } else {
            crate::indirect_batch::ordered(list);
        }
    }
}

/// Builds deduplicated resource-scoped `D3D12_BUFFER_BARRIER`s for a layer
/// copy reading `sources` and writing `dests`.
///
/// If the same buffer appears in both `sources` and `dests`, uses
/// `ACCESS_COMMON` on the copy side instead of combining
/// `COPY_SOURCE | COPY_DEST` (Enhanced Barriers forbid combining a write access
/// bit with another access bit in `AccessAfter`).
fn plan_copy_buffer_barriers(
    sources: &[*mut core::ffi::c_void],
    dests: &[*mut core::ffi::c_void],
    before: bool,
) -> Vec<Buffer> {
    let mut roles: Vec<(*mut core::ffi::c_void, u8)> = Vec::with_capacity(sources.len() + dests.len());
    for &res in sources {
        if res.is_null() {
            continue;
        }
        if let Some((_, mask)) = roles.iter_mut().find(|(r, _)| *r == res) {
            *mask |= 1;
        } else {
            roles.push((res, 1));
        }
    }
    for &res in dests {
        if res.is_null() {
            continue;
        }
        if let Some((_, mask)) = roles.iter_mut().find(|(r, _)| *r == res) {
            *mask |= 2;
        } else {
            roles.push((res, 2));
        }
    }
    let mut out = Vec::with_capacity(roles.len());
    for (resource, mask) in roles {
        let copy_access = match mask {
            1 => ACCESS_COPY_SOURCE,
            2 => ACCESS_COPY_DEST,
            _ => ACCESS_COMMON,
        };
        let (sync, access) = if before {
            ([SYNC_ALL, SYNC_COPY], [ACCESS_COMMON, copy_access])
        } else {
            ([SYNC_COPY, SYNC_ALL], [copy_access, ACCESS_COMMON])
        };
        out.push(Buffer { sync, access, resource, offset: 0, size: u64::MAX });
    }
    out
}

fn plan_copy_buffer_between(resource: *mut core::ffi::c_void) -> Buffer {
    Buffer {
        sync: [SYNC_COPY, SYNC_COPY],
        access: [ACCESS_COPY_SOURCE, ACCESS_COPY_DEST],
        resource,
        offset: 0,
        size: u64::MAX,
    }
}

fn plan_clamp_after_buffer(resource: *mut core::ffi::c_void) -> Buffer {
    Buffer {
        sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT],
        access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
        resource,
        offset: 0,
        size: u64::MAX,
    }
}

fn plan_uav_buffer_barriers(buffers: &[*mut core::ffi::c_void], sync: [u32; 2]) -> Vec<Buffer> {
    let mut out: Vec<Buffer> = Vec::with_capacity(buffers.len());
    for &resource in buffers {
        if resource.is_null() || out.iter().any(|b| b.resource == resource) {
            continue;
        }
        out.push(Buffer {
            sync,
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS],
            resource,
            offset: 0,
            size: u64::MAX,
        });
    }
    out
}

fn plan_copy_texture_same_layout(
    resource: *mut core::ffi::c_void,
    sub: [u32; 6],
    layout: u32,
    copy_access: u32,
    before: bool,
) -> Texture {
    let (outer_sync, outer_access) = layout_sync_access(layout);
    let (sync, access) = if before {
        ([outer_sync, SYNC_COPY], [outer_access, copy_access])
    } else {
        ([SYNC_COPY, outer_sync], [copy_access, outer_access])
    };
    Texture { sync, access, layout: [layout, layout], resource, sub, flags: 0 }
}

fn plan_copy_texture_between(resource: *mut core::ffi::c_void, sub: [u32; 6], layout: u32) -> Texture {
    Texture {
        sync: [SYNC_COPY, SYNC_COPY],
        access: [ACCESS_COPY_SOURCE, ACCESS_COPY_DEST],
        layout: [layout, layout],
        resource,
        sub,
        flags: 0,
    }
}

/// Orders earlier accesses to `sources` and `dests` ahead of a layer buffer
/// copy. Emits resource-scoped `D3D12_BUFFER_BARRIER`s when
/// `XIAOHU_SCOPED_BARRIERS` is on, or legacy global [`Wait::CopyBefore`] when
/// off.
pub(crate) fn copy_buffers_before(list: &HostList, sources: &[&ID3D12Resource], dests: &[&ID3D12Resource]) {
    if !crate::perf_flags::scoped_barriers() {
        wait(list, Wait::CopyBefore);
        return;
    }
    let src_ptrs: Vec<*mut core::ffi::c_void> = sources.iter().map(|r| r.as_raw()).collect();
    let dst_ptrs: Vec<*mut core::ffi::c_void> = dests.iter().map(|r| r.as_raw()).collect();
    let buffers = plan_copy_buffer_barriers(&src_ptrs, &dst_ptrs, true);
    if buffers.is_empty() {
        return;
    }
    list.noted_barrier();
    #[cfg(feature = "diagnostics")]
    {
        list.note_op(|| format!("wait (ours, before a copy on the card): {} scoped buffer barrier(s)", buffers.len()));
        recorded(list, stats::SITE_COPY_BEFORE);
        crate::passes::by(stats::SITE_COPY_BEFORE);
    }
    list.leave_mesh();
    record_groups(&list.list7, &[], &buffers, &[]);
    drop_covered::opaque(list);
}

/// Orders a same-buffer bounce copy's read from `buffer` ahead of its write
/// back into `buffer`. Emits a resource-scoped `D3D12_BUFFER_BARRIER` when
/// `XIAOHU_SCOPED_BARRIERS` is on, or legacy global [`Wait::CopyBetween`] when
/// off.
pub(crate) fn copy_buffer_between(list: &HostList, buffer: &ID3D12Resource) {
    if !crate::perf_flags::scoped_barriers() {
        wait(list, Wait::CopyBetween);
        return;
    }
    list.noted_barrier();
    #[cfg(feature = "diagnostics")]
    {
        list.note_op(|| {
            format!(
                "wait (ours, between the copies through a list buffer): scoped buffer {:#x}",
                buffer.as_raw() as usize
            )
        });
        recorded(list, stats::SITE_COPY_BETWEEN);
        crate::passes::by(stats::SITE_COPY_BETWEEN);
    }
    list.leave_mesh();
    let barrier = plan_copy_buffer_between(buffer.as_raw());
    record_groups(&list.list7, &[], &[barrier], &[]);
    drop_covered::opaque(list);
}

/// Orders a layer buffer copy's reads of `sources` and writes to `dests` ahead
/// of subsequent GPU work. Emits resource-scoped `D3D12_BUFFER_BARRIER`s when
/// `XIAOHU_SCOPED_BARRIERS` is on, or legacy global [`Wait::CopyAfter`] when
/// off. Always closes an open indirect-batch clamp stretch because a copied
/// destination buffer may be the fed graphics heap.
pub(crate) fn copy_buffers_after(list: &HostList, sources: &[&ID3D12Resource], dests: &[&ID3D12Resource]) {
    if !crate::perf_flags::scoped_barriers() {
        wait(list, Wait::CopyAfter);
        return;
    }
    let src_ptrs: Vec<*mut core::ffi::c_void> = sources.iter().map(|r| r.as_raw()).collect();
    let dst_ptrs: Vec<*mut core::ffi::c_void> = dests.iter().map(|r| r.as_raw()).collect();
    let buffers = plan_copy_buffer_barriers(&src_ptrs, &dst_ptrs, false);
    if buffers.is_empty() {
        return;
    }
    list.noted_barrier();
    #[cfg(feature = "diagnostics")]
    {
        list.note_op(|| format!("wait (ours, after a copy on the card): {} scoped buffer barrier(s)", buffers.len()));
        recorded(list, stats::SITE_COPY_AFTER);
        crate::passes::by(stats::SITE_COPY_AFTER);
    }
    list.leave_mesh();
    record_groups(&list.list7, &[], &buffers, &[]);
    drop_covered::opaque(list);
    if crate::indirect_batch::light_on() {
        crate::indirect_batch::ordered_write(list);
    } else {
        crate::indirect_batch::ordered(list);
    }
}

/// Orders a layer copy on title-managed texture `texture` (subresource range
/// `sub`) whose current host layout `layout` already holds `copy_access`.
/// Emits a same-layout `D3D12_TEXTURE_BARRIER` when `XIAOHU_SCOPED_BARRIERS`
/// is on, or legacy global [`Wait::CopyBefore`] / [`Wait::CopyAfter`] when off.
pub(crate) fn copy_texture_same_layout(
    list: &HostList,
    texture: &ID3D12Resource,
    sub: [u32; 6],
    layout: u32,
    copy_access: u32,
    before: bool,
) {
    let fallback = if before { Wait::CopyBefore } else { Wait::CopyAfter };
    if !crate::perf_flags::scoped_barriers() || !holds(layout, copy_access) {
        wait(list, fallback);
        return;
    }
    list.noted_barrier();
    #[cfg(feature = "diagnostics")]
    {
        let site = if before { stats::SITE_COPY_BEFORE } else { stats::SITE_COPY_AFTER };
        list.note_op(|| {
            format!(
                "wait (ours, {}): scoped texture {:#x} layout {layout}",
                fallback.name(),
                texture.as_raw() as usize
            )
        });
        recorded(list, site);
        crate::passes::by(site);
    }
    list.leave_mesh();
    let barrier = plan_copy_texture_same_layout(texture.as_raw(), sub, layout, copy_access, before);
    record_groups(&list.list7, &[], &[], &[barrier]);
    drop_covered::opaque(list);
}

/// Orders the two halves of a same-subresource texture copy when the texture's
/// current host layout `layout` holds both `COPY_SOURCE` and `COPY_DEST`.
/// Falls back to global [`Wait::CopyBetween`] when off or layout is unknown.
pub(crate) fn copy_texture_between(
    list: &HostList,
    texture: &ID3D12Resource,
    sub: [u32; 6],
    layout: Option<u32>,
) {
    let Some(layout) = layout.filter(|&l| {
        crate::perf_flags::scoped_barriers()
            && holds(l, ACCESS_COPY_SOURCE)
            && holds(l, ACCESS_COPY_DEST)
    }) else {
        wait(list, Wait::CopyBetween);
        return;
    };
    list.noted_barrier();
    #[cfg(feature = "diagnostics")]
    {
        list.note_op(|| {
            format!(
                "wait (ours, between the copies through a list buffer): scoped texture {:#x} layout {layout}",
                texture.as_raw() as usize
            )
        });
        recorded(list, stats::SITE_COPY_BETWEEN);
        crate::passes::by(stats::SITE_COPY_BETWEEN);
    }
    list.leave_mesh();
    let barrier = plan_copy_texture_between(texture.as_raw(), sub, layout);
    record_groups(&list.list7, &[], &[], &[barrier]);
    drop_covered::opaque(list);
}

/// Orders a clamp compute pass's writes to its scratch buffer `dst` ahead of
/// subsequent `ExecuteIndirect` fetches. Emits a resource-scoped
/// `D3D12_BUFFER_BARRIER` on `dst` alone when `XIAOHU_SCOPED_BARRIERS` or
/// `XIAOHU_INDIRECT_CLAMP_NARROW` is on, or legacy global [`Wait::ClampAfter`]
/// when both are off.
pub(crate) fn clamp_after_scoped(list: &HostList, dst: &ID3D12Resource) {
    let narrow_clamp = crate::perf_flags::indirect_clamp_narrow();
    if !crate::perf_flags::scoped_barriers() && !narrow_clamp && !narrow_buffers() {
        wait(list, Wait::ClampAfter);
        return;
    }
    if narrow_clamp {
        INDIRECT_CLAMP_NARROW_AFTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    list.keep(dst);
    list.noted_barrier();
    #[cfg(feature = "diagnostics")]
    {
        list.note_op(|| {
            format!(
                "wait (ours, after a clamp): scoped buffer {:#x} {}",
                dst.as_raw() as usize,
                Wait::ClampAfter.global().text()
            )
        });
        recorded(list, stats::SITE_CLAMP_AFTER);
        crate::passes::by(stats::SITE_CLAMP_AFTER);
    }
    list.leave_mesh();
    let barrier = plan_clamp_after_buffer(dst.as_raw());
    record_groups(&list.list7, &[], &[barrier], &[]);
    drop_covered::opaque(list);
}

/// Records a targeted `D3D12_BUFFER_BARRIER` on `dst` alone after a light batch
/// clamp dispatch (`XIAOHU_INDIRECT_BATCH_CLAMP_LIGHT`): orders the compute UAV
/// write into `dst` before `ExecuteIndirect` reads `dst` without a global UAV
/// flush. Does not close the open stretch.
pub(crate) fn clamp_after_buffer(list: &HostList, dst: &ID3D12Resource) {
    list.noted_barrier();
    #[cfg(feature = "diagnostics")]
    {
        list.note_op(|| "wait (ours, after a light clamp): buffer COMPUTE_SHADING/UAV -> EXECUTE_INDIRECT/INDIRECT_ARGUMENT".to_owned());
        recorded(list, stats::SITE_CLAMP_AFTER);
    }
    #[cfg(feature = "diagnostics")]
    crate::passes::by(stats::SITE_CLAMP_AFTER);
    list.leave_mesh();
    clamp_after_buffers_on(&list.list7, &[dst]);
    drop_covered::opaque(list);
}

/// Records one `Barrier` call containing one `D3D12_BUFFER_BARRIER` per unique
/// scratch buffer in `dsts` (`COMPUTE_SHADING/UAV -> EXECUTE_INDIRECT/INDIRECT_ARGUMENT`),
/// valid on both direct and compute command lists.
pub(crate) fn clamp_after_buffers_on(list7: &ID3D12GraphicsCommandList7, dsts: &[&ID3D12Resource]) {
    if dsts.is_empty() {
        return;
    }
    let mut buffers: Vec<Buffer> = Vec::with_capacity(dsts.len());
    for &dst in dsts {
        let b = Buffer::clamp_after(dst);
        if !buffers.iter().any(|seen| seen.resource == b.resource) {
            buffers.push(b);
        }
    }
    let group = D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_BUFFER,
        NumBarriers: buffers.len() as u32,
        Anonymous: D3D12_BARRIER_GROUP_0 { pBufferBarriers: buffers.as_ptr().cast() },
    };
    // SAFETY: an open enhanced-barrier list; `Buffer` has `D3D12_BUFFER_BARRIER`'s
    // layout (checked by compile-time assert), `buffers` outlives the call, and
    // every buffer resource is held live by the caller's host list(s).
    unsafe { list7.Barrier(&[group]) };
}

/// Scoped compute UAV barrier on `buffers` alone when `XIAOHU_SCOPED_BARRIERS`
/// is on; falls back to global [`uav_wait`] when off.
pub(crate) fn uav_wait_buffers(list: &HostList, buffers: &[&ID3D12Resource]) {
    if !crate::perf_flags::scoped_barriers() {
        uav_wait(list);
        return;
    }
    let ptrs: Vec<*mut core::ffi::c_void> = buffers.iter().map(|b| b.as_raw()).collect();
    let planned = plan_uav_buffer_barriers(&ptrs, [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING]);
    if planned.is_empty() {
        return;
    }
    list.noted_barrier();
    list.leave_mesh();
    record_groups(&list.list7, &[], &planned, &[]);
    drop_covered::opaque(list);
}

/// Whether host layout `layout` is legal for UAV access on an enhanced-barrier
/// ordinary texture without a layout transition.
///
/// Under the D3D12 Enhanced Barriers specification, `D3D12_BARRIER_LAYOUT_COMMON`
/// allows shader reads, copies, and present, NOT unordered access on textures
/// without `D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS`.
pub(crate) fn holds_uav(layout: u32) -> bool {
    matches!(
        layout,
        LAYOUT_DIRECT_COMMON
            | LAYOUT_COMPUTE_COMMON
            | LAYOUT_UNORDERED_ACCESS
            | LAYOUT_DIRECT_UNORDERED_ACCESS
            | LAYOUT_COMPUTE_UNORDERED_ACCESS
    )
}

/// Scoped UAV barrier on a title-managed texture (whose current host layout
/// `layout` holds UAV access) and optional UAV buffers when
/// `XIAOHU_SCOPED_BARRIERS` is on; falls back to global [`uav_wait`] when off
/// or when `layout` is unknown/incompatible.
pub(crate) fn uav_wait_texture_and_buffers(
    list: &HostList,
    texture: &ID3D12Resource,
    sub: [u32; 6],
    layout: Option<u32>,
    tex_sync: [u32; 2],
    buffers: &[&ID3D12Resource],
) {
    let Some(layout) = layout.filter(|&l| crate::perf_flags::scoped_barriers() && holds_uav(l)) else {
        uav_wait(list);
        return;
    };
    let tex = Texture {
        sync: tex_sync,
        access: [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS],
        layout: [layout, layout],
        resource: texture.as_raw(),
        sub,
        flags: 0,
    };
    let ptrs: Vec<*mut core::ffi::c_void> = buffers.iter().map(|b| b.as_raw()).collect();
    let bufs = plan_uav_buffer_barriers(&ptrs, [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING]);
    list.noted_barrier();
    list.leave_mesh();
    record_groups(&list.list7, &[], &bufs, &[tex]);
    drop_covered::opaque(list);
}

/// The title's compute program that sums the auto-exposure histograms: 15 groups adding
/// with atomics into two 1024-byte buffers (256 bins each).
pub(crate) const EXPOSURE_SUMS: &str = "214cae4f6e1ef745";

/// The program dispatched right before [`EXPOSURE_SUMS`] (one group), which writes the same
/// two buffers: by its size and views, the one that clears the bins the other adds into.
/// Named for the record; the wait is by [`EXPOSURE_SUMS`] alone, so it also holds where the
/// two are recorded into different lists.
#[allow(dead_code)]
pub(crate) const EXPOSURE_CLEARS: &str = "d511f57ab09c0a90";

/// The wait ahead of a dispatch of [`EXPOSURE_SUMS`]: compute work that stores through
/// unordered access is done before compute work that reads or stores through it starts.
/// What a UAV barrier of no one resource says, for the compute stage only: nothing of
/// draws, copies or indirect arguments waits (the title's barriers order those), and no
/// texture's layout is named.
pub(crate) const EXPOSURE_WAIT: Global = Global {
    sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
    access: [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS],
};

/// `XIAOHU_EXPOSURE_WAIT` (alias `VICTORY_EXPOSURE_WAIT`) as asked: `1` on, `0` off, unset by
/// the host ([`exposure_waits`]).
fn exposure_wait_asked() -> Option<bool> {
    static ASKED: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    *ASKED.get_or_init(|| {
        xiaohu_core::switch::word("XIAOHU_EXPOSURE_WAIT", &["0", "1"])
            .or_else(|| xiaohu_core::switch::word("VICTORY_EXPOSURE_WAIT", &["0", "1"]))
            .map(|w| w == "1")
    })
}

/// Whether a dispatch of the compute program `hash` gets [`EXPOSURE_WAIT`] ahead of it:
/// [`EXPOSURE_SUMS`] only, on an Intel adapter (`intel`: `crate::host::is_intel_vendor`,
/// under Windows and under Wine alike) unless `XIAOHU_EXPOSURE_WAIT` (`asked`) says
/// otherwise. On any other host with the variable unset: never.
fn exposure_waits(asked: Option<bool>, intel: bool, hash: &str) -> bool {
    asked.unwrap_or(intel) && hash.eq_ignore_ascii_case(EXPOSURE_SUMS)
}

/// The title's compute program that meters the exposure from the histograms' sums.
pub(crate) const EXPOSURE_METERS: &str = "e622b718b6d9b057";

/// The wait ahead of a dispatch of [`EXPOSURE_SUMS`] or [`EXPOSURE_METERS`] on an Intel card
/// under Windows: everything recorded before is done, and what it stored is seen, before
/// compute work starts. The title's own barrier there names shader-resource access before
/// it, which does not wait for the stores through unordered access just made.
pub(crate) const EXPOSURE_FLUSH: Global =
    Global { sync: [SYNC_ALL, SYNC_COMPUTE_SHADING], access: [ACCESS_COMMON, ACCESS_COMMON] };

/// Whether a dispatch of the compute program `hash` gets [`EXPOSURE_FLUSH`] ahead of it:
/// the two exposure programs, on an Intel card under Windows (`intel_windows`:
/// `crate::host::is_intel`) unless `XIAOHU_EXPOSURE_WAIT` (`asked`) says otherwise. Under
/// Wine (ANV) [`EXPOSURE_WAIT`] alone is used.
fn exposure_flushes(asked: Option<bool>, intel_windows: bool, hash: &str) -> bool {
    asked.unwrap_or(intel_windows)
        && (hash.eq_ignore_ascii_case(EXPOSURE_SUMS) || hash.eq_ignore_ascii_case(EXPOSURE_METERS))
}

/// The barriers ahead of a dispatch of the compute program `hash`: [`EXPOSURE_FLUSH`] where
/// [`exposure_flushes`] says so, [`EXPOSURE_WAIT`] where [`exposure_waits`] does. Both go in one
/// call, one stop of the card: recorded one behind the other they were two.
fn exposure_barriers(asked: Option<bool>, flushes: bool, waits: bool, hash: &str) -> &'static [Global] {
    match (exposure_flushes(asked, flushes, hash), exposure_waits(asked, waits, hash)) {
        (true, true) => &[EXPOSURE_FLUSH, EXPOSURE_WAIT],
        (true, false) => &[EXPOSURE_FLUSH],
        (false, true) => &[EXPOSURE_WAIT],
        (false, false) => &[],
    }
}

/// Records `barriers`, which begin with [`EXPOSURE_FLUSH`], ahead of an exposure dispatch.
fn exposure_flush(list: &HostList, barriers: &[Global]) {
    list.noted_barrier();
    #[cfg(feature = "diagnostics")]
    {
        list.note_op(|| format!("wait (ours, before an exposure dispatch): global {}", EXPOSURE_FLUSH.text()));
        other_barrier(list);
    }
    #[cfg(not(feature = "diagnostics"))]
    list.note_own("layer: wait before an exposure dispatch (XIAOHU_EXPOSURE_WAIT)");
    record(&list.list7, barriers, &[]);
    for &barrier in barriers {
        dirty_stages::observe_global(list, barrier);
    }
    drop_covered::barrier(list, barriers, &[]);
}

/// Ahead of a dispatch of the compute program `hash` on `list`: its [`exposure_barriers`].
///
/// The title dispatches [`EXPOSURE_CLEARS`] and then [`EXPOSURE_SUMS`] on the same two
/// histogram buffers with no barrier and no pipeline sync between them, so the layer
/// records none either, and on an Intel Arc card the two can run side by side: the
/// exposure runs away and everything but the HUD turns white, usually from a scene cut on
/// (observed on Arc B580 under both Windows and Linux/ANV). A compute-stage unordered-access
/// barrier ahead of [`EXPOSURE_SUMS`] prevents the overlap (about one barrier per frame).
pub(crate) fn exposure_wait(list: &HostList, hash: &str) {
    let barriers = exposure_barriers(
        exposure_wait_asked(),
        crate::host::is_intel() && !crate::host::is_intel_xe_hpg(),
        crate::host::is_intel_vendor(),
        hash,
    );
    match barriers {
        [] => return,
        [EXPOSURE_WAIT] => {}
        _ => return exposure_flush(list, barriers),
    }
    list.noted_barrier();
    #[cfg(feature = "diagnostics")]
    {
        list.note_op(|| format!("wait (ours, before the exposure histograms' sums): global {}", EXPOSURE_WAIT.text()));
        other_barrier(list);
    }
    // (With device-removed data on: the report names this barrier as the layer's.)
    #[cfg(not(feature = "diagnostics"))]
    list.note_own("layer: wait before the exposure histograms' sums (XIAOHU_EXPOSURE_WAIT)");
    record(&list.list7, &[EXPOSURE_WAIT], &[]);
    dirty_stages::observe_global(list, EXPOSURE_WAIT);
    drop_covered::barrier(list, &[EXPOSURE_WAIT], &[]);
}

/// One `Barrier` call of the global barriers `globals` and the texture
/// barriers `textures`, a group of each kind there is. No call for none.
fn record(list7: &ID3D12GraphicsCommandList7, globals: &[Global], textures: &[Texture]) {
    record_groups(list7, globals, &[], textures);
}

/// One `Barrier` call of the global, buffer, and texture barriers (no-op if
/// all three are empty), a group of each non-empty kind.
fn record_groups(
    list7: &ID3D12GraphicsCommandList7,
    globals: &[Global],
    buffers: &[Buffer],
    textures: &[Texture],
) {
    if globals.is_empty() && buffers.is_empty() && textures.is_empty() {
        return;
    }
    // On a list of the compute type (`crate::queues::compute_typed`): the
    // layouts, syncs and accesses a compute queue takes ([`compute_global`],
    // [`compute_buffer`], [`compute_texture`]).
    // SAFETY: a plain query of a live list.
    if crate::queues::compute_typed() && unsafe { list7.GetType() } == D3D12_COMMAND_LIST_TYPE_COMPUTE {
        let globals: Vec<Global> = globals.iter().map(|&g| compute_global(g)).collect();
        let buffers: Vec<Buffer> = buffers.iter().map(|&b| compute_buffer(b)).collect();
        let textures: Vec<Texture> = textures.iter().map(|&t| compute_texture(t)).collect();
        record_as_given(list7, &globals, &buffers, &textures);
        return;
    }
    record_as_given(list7, globals, buffers, textures);
}

/// The D3D12_BARRIER_SYNC bits a compute queue takes: ALL, compute and ray
/// tracing shading, copies, execute-indirect, the ray tracing structures'
/// builds, copies and postbuild info, unordered access clears, and the
/// split flag.
const SYNC_ON_COMPUTE: u32 =
    SYNC_ALL | SYNC_COMPUTE_SHADING | 0x100 | SYNC_COPY | SYNC_EXECUTE_INDIRECT | 0x4000 | 0x8000 | 0x80_0000 | 0x100_0000 | 0x8000_0000;

/// The D3D12_BARRIER_ACCESS bits of the graphics stages alone: vertex and
/// index buffers, render target, depth write and read, stream output,
/// resolve destination and source, shading rate source.
const ACCESS_GRAPHICS: u32 = 0x1 | 0x4 | 0x8 | 0x20 | 0x40 | 0x100 | 0x1000 | 0x2000 | 0x1_0000;

/// A barrier's sync on a list of the compute type: as it is if a compute
/// queue takes every bit of it, else ALL (on a compute queue every stage
/// of it: the same work waits, or more), with the split flag kept. NONE
/// stays NONE.
pub(crate) fn compute_sync(sync: u32) -> u32 {
    if sync & !SYNC_ON_COMPUTE == 0 { sync } else { SYNC_ALL | (sync & 0x8000_0000) }
}

/// A barrier's access on a list of the compute type: the bits of the
/// graphics stages left out (none of them is on that queue), COMMON (any
/// access) where nothing is left; NO_ACCESS and COMMON as they are.
fn compute_access(access: u32) -> u32 {
    if access == ACCESS_NO_ACCESS || access == ACCESS_COMMON {
        return access;
    }
    match access & !ACCESS_GRAPHICS {
        0 => ACCESS_COMMON,
        kept => kept,
    }
}

/// A texture layout on a list of the compute type: the direct queue's own
/// layouts (COMMON, GENERIC_READ, UNORDERED_ACCESS, SHADER_RESOURCE,
/// COPY_SOURCE, COPY_DEST: 18 to 23) as the compute queue's (24 to 29),
/// which [`side`] makes of the compute queue's for the lists of a direct
/// host queue. Every other layout as it is.
fn compute_layout(layout: u32) -> u32 {
    match layout {
        LAYOUT_DIRECT_COMMON..=23 => layout + (LAYOUT_COMPUTE_COMMON - LAYOUT_DIRECT_COMMON),
        _ => layout,
    }
}

/// Whether a compute queue takes no barrier into or out of `layout`: the
/// layouts of the graphics stages (render target, depth write and read,
/// resolve source and destination, shading rate source). Counted where a
/// list of the compute type names one ([`compute_texture`]).
fn graphics_layout(layout: u32) -> bool {
    matches!(
        layout,
        LAYOUT_RENDER_TARGET
            | LAYOUT_DEPTH_STENCIL_WRITE
            | LAYOUT_DEPTH_STENCIL_READ
            | LAYOUT_RESOLVE_SOURCE
            | LAYOUT_RESOLVE_DEST
            | LAYOUT_SHADING_RATE_SOURCE
    )
}

/// A global barrier on a list of the compute type ([`compute_sync`]); an
/// access pair with a bit of the graphics stages becomes COMMON to COMMON
/// (any access before and after: a global barrier with COMMON on one side
/// has it on both, [`Global::global_takes`]).
pub(crate) fn compute_global(g: Global) -> Global {
    let sync = [compute_sync(g.sync[0]), compute_sync(g.sync[1])];
    let access = if (g.access[0] | g.access[1]) & ACCESS_GRAPHICS != 0
        && g.access[0] != ACCESS_NO_ACCESS
        && g.access[1] != ACCESS_NO_ACCESS
    {
        [ACCESS_COMMON, ACCESS_COMMON]
    } else {
        [compute_access(g.access[0]), compute_access(g.access[1])]
    };
    Global { sync, access }
}

/// Texture barriers on lists of the compute type that name a layout of the
/// graphics stages ([`graphics_layout`]): passed as they are (the title
/// records none there; said once).
static GRAPHICS_ON_COMPUTE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A texture barrier on a list of the compute type: its syncs
/// ([`compute_sync`]), accesses ([`compute_access`]) and layouts
/// ([`compute_layout`]).
fn compute_texture(mut t: Texture) -> Texture {
    if graphics_layout(t.layout[0]) || graphics_layout(t.layout[1]) {
        if GRAPHICS_ON_COMPUTE.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0 {
            tracing::warn!(
                before = t.layout[0],
                after = t.layout[1],
                "host queues: a texture barrier of a graphics layout on a compute-type list (XIAOHU_COMPUTE_QUEUE; said once)"
            );
        }
    }
    t.sync = t.sync.map(compute_sync);
    t.access = t.access.map(compute_access);
    t.layout = t.layout.map(compute_layout);
    t
}

/// A buffer barrier on a list of the compute type: its syncs
/// ([`compute_sync`]) and accesses ([`compute_access`]).
fn compute_buffer(mut b: Buffer) -> Buffer {
    b.sync = b.sync.map(compute_sync);
    b.access = b.access.map(compute_access);
    b
}

/// [`record_groups`], the barriers as they are.
fn record_as_given(
    list7: &ID3D12GraphicsCommandList7,
    globals: &[Global],
    buffers: &[Buffer],
    textures: &[Texture],
) {
    let mut groups = [
        D3D12_BARRIER_GROUP::default(),
        D3D12_BARRIER_GROUP::default(),
        D3D12_BARRIER_GROUP::default(),
    ];
    let mut count = 0;
    if !globals.is_empty() {
        groups[count] = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_GLOBAL,
            NumBarriers: globals.len() as u32,
            Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: globals.as_ptr().cast() },
        };
        count += 1;
    }
    if !buffers.is_empty() {
        groups[count] = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_BUFFER,
            NumBarriers: buffers.len() as u32,
            Anonymous: D3D12_BARRIER_GROUP_0 { pBufferBarriers: buffers.as_ptr().cast() },
        };
        count += 1;
    }
    if !textures.is_empty() {
        groups[count] = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_TEXTURE,
            NumBarriers: textures.len() as u32,
            Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: textures.as_ptr().cast() },
        };
        count += 1;
    }
    if count == 0 {
        return;
    }
    // SAFETY: an open list; `Global` has `D3D12_GLOBAL_BARRIER`'s layout,
    // `Buffer` `D3D12_BUFFER_BARRIER`'s, and `Texture` `D3D12_TEXTURE_BARRIER`'s;
    // the barriers outlive the call, and the resources they borrow are held by the caller.
    unsafe { list7.Barrier(&groups[..count]) };
}

/// Whether the host command list ends [`title_groups`] immediately after a
/// full global barrier.
///
/// Only a truly command-empty batch (no barriers, no `twin_out` before, and
/// no `twin_in` after) preserves a prior `after_full`. A non-empty batch
/// leaves the list after a full barrier only when it records solely `[FULL]`
/// with no texture barriers and no trailing `twin_in` pass (a preceding
/// `twin_out` runs before the barrier and is covered by it).
fn after_full_state(
    after_full: bool,
    kept: &[Global],
    has_textures: bool,
    twins: impl IntoIterator<Item = bool>,
) -> bool {
    let (mut has_twin_out, mut has_twin_in) = (false, false);
    for is_in in twins {
        if is_in {
            has_twin_in = true;
        } else {
            has_twin_out = true;
        }
    }
    if kept.is_empty() && !has_textures {
        after_full && !has_twin_out && !has_twin_in
    } else {
        !has_textures && kept == [FULL] && !has_twin_in
    }
}

/// A title call `(count, groups)` on `list`: read, and recorded as one
/// `Barrier` call of its buffer entries as global barriers (those
/// ordering execute-indirect widened for the clamp's read,
/// [`Read::normalize_globals`]) and its texture entries as texture barriers (nothing
/// when no entry is left), with the copies of depth textures' twins ahead
/// of and behind it ([`Read::twins`]). The list is told what the entries
/// say of each texture (`HostList::stated`). Whether an entry orders
/// execute-indirect after it.
/// Fast fused read (single pass over buffer barriers, lock-free `host_side_ref`).
#[cfg(test)]
fn read_fused(count: u32, groups: *const u8, read: &mut Read, linear: bool, after_full: bool) {
    read_fused_with(count, groups, read, linear, after_full, false);
}

/// D3D12 requires the whole buffer even for a subrange of title memory.
fn buffer_barrier(resource: &ID3D12Resource, g: Global) -> Buffer {
    Buffer {
        sync: g.sync,
        access: g.access,
        resource: resource.as_raw(),
        offset: 0,
        size: u64::MAX,
    }
}

/// The barrier ahead of the layer's own copy out of `resource`, for [`before_copy_reads`].
pub(crate) fn before_copy_read(resource: &ID3D12Resource) -> Buffer {
    buffer_barrier(resource, Global { sync: [SYNC_ALL, SYNC_COPY], access: [ACCESS_COMMON, ACCESS_COPY_SOURCE] })
}

/// The global barrier ahead of a copy out of memory that shaders and copies may have written. It
/// names those accesses, not any access to any ([`Wait::CopyBefore`]).
static BEFORE_COPY_READS: Global = Global {
    sync: [SYNC_ALL, SYNC_COPY],
    access: [ACCESS_UNORDERED_ACCESS | ACCESS_COPY_DEST, ACCESS_COPY_SOURCE],
};

/// Records on `list`, one of the layer's own lists, what the copies out of buffers behind it wait
/// for: whatever wrote the buffers of `before` ([`before_copy_read`]) and, with `all`, whatever
/// wrote any memory, for buffers that may share theirs. It takes more than a UAV barrier: that
/// orders accesses through unordered access views alone, and a copy's read is none. Both come in
/// one call, in the place of that one. Nothing follows the copies: what writes the buffers next
/// is in a later call to the queue.
pub(crate) fn before_copy_reads(list: &ID3D12GraphicsCommandList, before: &[Buffer], all: bool) {
    let list7 = match list.cast::<ID3D12GraphicsCommandList7>() {
        Ok(list7) => list7,
        Err(e) => crate::host::fail(format_args!("a host list is no ID3D12GraphicsCommandList7 ({e})")),
    };
    record_groups(&list7, if all { std::slice::from_ref(&BEFORE_COPY_READS) } else { &[] }, before, &[]);
}

/// Opt-in (`XIAOHU_NARROW_BUFFERS` / `VICTORY_NARROW_BUFFERS`, default OFF):
/// narrow eligible exclusive title buffer barriers, owned copy waits, clamp
/// waits, and card constants UAV barriers to per-resource barriers.
#[inline]
pub(crate) fn narrow_buffers() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        xiaohu_core::switch::on_either("XIAOHU_NARROW_BUFFERS", "VICTORY_NARROW_BUFFERS")
    })
}

/// Opt-out (`XIAOHU_NARROW_OWNEDSLAB` / `VICTORY_NARROW_OWNEDSLAB`, default ON
/// when `XIAOHU_NARROW_BUFFERS` is enabled): exclude slab-backed shadow buffers
/// from narrowing.
fn narrow_ownedslab() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_NARROW_OWNEDSLAB", "VICTORY_NARROW_OWNEDSLAB")
            .unwrap_or(true)
    })
}

fn slab_policy(slab: bool, enabled: bool) -> Result<(), Fallback> {
    if slab && !enabled {
        Err(Fallback::Disabled)
    } else {
        Ok(())
    }
}

// A self-copy reads first, changes direction after the intermediate
// buffer's own transition, and ends with only a write to the original.
fn copy_scopes(wait: Wait, same: bool) -> Option<(Global, Option<Global>)> {
    let mut src = wait.global();
    let mut dst = src;
    match wait {
        Wait::CopyBefore => {
            src.access[1] = ACCESS_COPY_SOURCE;
            dst.access[1] = ACCESS_COPY_DEST;
        }
        Wait::CopyBetween if same => return Some((src, None)),
        Wait::CopyAfter => {
            src.access[0] = ACCESS_COPY_SOURCE;
            dst.access[0] = ACCESS_COPY_DEST;
            if same {
                return Some((dst, None));
            }
        }
        _ => return None,
    }
    Some((src, (!same).then_some(dst)))
}

fn copy_allows(copy: &crate::shadow::Shadow, g: Global) -> bool {
    !copy.aliased_pool()
        && !copy.has_grids()
        && !copy.fed()
        && !copy.pieces_buffer()
        && !copy.window()
        && !copy.carded()
        && slab_policy(copy.in_slab(), narrow_ownedslab()).is_ok()
        && host_buffer_allows(&copy.buffer, g)
}

/// Order an owned copy with directional per-resource barriers when
/// `XIAOHU_NARROW_BUFFERS` is enabled, retaining global ordering for alternate
/// views of the same memory.
pub(crate) fn copy_buffers(
    list: &HostList,
    wait: Wait,
    src: &crate::shadow::Shadow,
    dst: &crate::shadow::Shadow,
) {
    list.after_full_barrier.store(false, std::sync::atomic::Ordering::Relaxed);
    let scopes = copy_scopes(wait, src.buffer == dst.buffer)
        .filter(|&(a, b)| narrow_buffers() && copy_allows(src, a) && b.is_none_or(|g| copy_allows(dst, g)));
    #[cfg(feature = "diagnostics")]
    stats::copy_wait(scopes.is_some(), CopySite::Owned);
    let Some((a, b)) = scopes else {
        self::wait(list, wait);
        return;
    };
    flush(list);
    list.noted_barrier();
    list.leave_mesh();
    list.keep(&src.buffer);
    let first = buffer_barrier(&src.buffer, a);
    if let Some(b) = b {
        list.keep(&dst.buffer);
        record_groups(&list.list7, &[], &[first, buffer_barrier(&dst.buffer, b)], &[]);
    } else {
        record_groups(&list.list7, &[], &[first], &[]);
    }
    drop_covered::opaque(list);
    if wait == Wait::CopyAfter {
        if crate::indirect_batch::light_on() {
            crate::indirect_batch::ordered_write(list);
        } else {
            crate::indirect_batch::ordered(list);
        }
    }
    #[cfg(feature = "diagnostics")]
    {
        list.note_op(|| format!("wait (ours, {}): copy buffers", wait.name()));
        recorded(list, wait.site());
        crate::passes::by(wait.site());
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fallback {
    Unknown,
    Split,
    Range,
    Heapfeed,
    Poolheap,
    Pieces,
    RebindCreation,
    RebindTaken,
    RebindBufobj,
    RebindWindow,
    RebindUploaded,
    RebindSpan,
    Carded,
    MergeConflict,
    Scope,
    Disabled,
}

fn normalize_indirect_reads(g: &mut Global, possible: bool) {
    if !possible {
        return;
    }
    if g.sync[1] & SYNC_EXECUTE_INDIRECT != 0 && g.sync[1] & (SYNC_ALL | SYNC_ALL_SHADING) == 0 {
        g.sync[1] |= SYNC_COMPUTE_SHADING;
    }
    if g.access[1] != ACCESS_COMMON
        && g.access[1] != ACCESS_NO_ACCESS
        && g.access[1] & ACCESS_INDIRECT_ARGUMENT != 0
    {
        g.access[1] |= ACCESS_SHADER_RESOURCE;
    }
}

fn buffer_scope(r: BufferRecord) -> Result<Global, Fallback> {
    use windows::Win32::Graphics::Direct3D12::D3D12_BARRIER_SYNC_SPLIT;
    let mut g = Global { sync: r.sync, access: r.access };
    if g.sync.contains(&(D3D12_BARRIER_SYNC_SPLIT.0 as u32)) {
        return Err(Fallback::Split);
    }
    if !g.known() || crate::shadow::in_null_page(r.resource as u64) {
        return Err(Fallback::Unknown);
    }
    for sync in &mut g.sync {
        if *sync & SYNC_ALL != 0 {
            *sync = SYNC_ALL;
        }
    }
    if !buffer_access(g) {
        return Err(Fallback::Scope);
    }
    Ok(g)
}

const BUFFER_WRITES: u32 = ACCESS_UNORDERED_ACCESS | ACCESS_COPY_DEST | ACCESS_STREAM_OUTPUT;

fn buffer_access(g: Global) -> bool {
    const BUFFER: u32 = (PURE_READ_ACCESSES & !ACCESS_RESOLVE_SOURCE) | BUFFER_WRITES;
    // NONE requires an execution-scope boundary. Keep the title reader's
    // existing elision rather than introducing that promise on a host alias.
    g.sync.into_iter().zip(g.access).all(|(sync, access)| {
        if sync == SYNC_NONE || (sync & SYNC_ALL != 0 && sync != SYNC_ALL) {
            return false;
        }
        if access == ACCESS_NO_ACCESS {
            return true;
        }
        // DirectX-Specs, Enhanced Barriers: each access needs a matching sync.
        const DRAW: u32 = 0x2;
        const VERTEX: u32 = SYNC_ALL | DRAW | 0x8 | SYNC_ALL_SHADING;
        const SHADING: u32 = VERTEX | 0x10 | SYNC_COMPUTE_SHADING;
        let supports = |bits, stages| access & bits == 0 || sync & stages != 0;
        access & !BUFFER == 0
            && (access & BUFFER_WRITES == 0 || access.is_power_of_two())
            && supports(0x1 | ACCESS_STREAM_OUTPUT, VERTEX)
            && supports(0x2 | ACCESS_SHADER_RESOURCE | ACCESS_UNORDERED_ACCESS, SHADING)
            && supports(0x4, SYNC_ALL | DRAW | 0x4)
            && supports(ACCESS_COPY_SOURCE | ACCESS_COPY_DEST, SYNC_ALL | SYNC_COPY)
            && supports(ACCESS_INDIRECT_ARGUMENT, SYNC_ALL | SYNC_EXECUTE_INDIRECT)
    })
}

fn host_buffer_allows(resource: &ID3D12Resource, g: Global) -> bool {
    use windows::Win32::Graphics::Direct3D12::*;
    let mut heap = D3D12_HEAP_PROPERTIES::default();
    // SAFETY: both queries borrow a live resource and write only the supplied result.
    let desc = unsafe {
        if resource.GetHeapProperties(Some(&mut heap), None).is_err() {
            return false;
        }
        resource.GetDesc()
    };
    let access = g.access[0] | g.access[1];
    desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER
        && matches!(heap.Type, D3D12_HEAP_TYPE_DEFAULT | D3D12_HEAP_TYPE_CUSTOM)
        && (access & ACCESS_UNORDERED_ACCESS == 0
            || desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS))
        && (access & ACCESS_SHADER_RESOURCE == 0
            || !desc.Flags.contains(D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE))
}

fn merge_scope(mut a: Global, b: Global) -> Option<Global> {
    for i in 0..2 {
        if (a.access[i] == ACCESS_NO_ACCESS) != (b.access[i] == ACCESS_NO_ACCESS) {
            return None;
        }
        a.sync[i] |= b.sync[i];
        if a.sync[i] & SYNC_ALL != 0 {
            a.sync[i] = SYNC_ALL;
        }
        // Buffers have no layout. COMMON covers all buffer accesses,
        // including incompatible writes, but cannot express deactivation.
        let union = a.access[i] | b.access[i];
        if a.access[i] == ACCESS_COMMON
            || b.access[i] == ACCESS_COMMON
            || (union & BUFFER_WRITES != 0 && !union.is_power_of_two())
        {
            a.sync[i] = SYNC_ALL;
            a.access[i] = ACCESS_COMMON;
        } else {
            a.access[i] = union;
        }
    }
    buffer_access(a).then_some(a)
}

fn valid_buffer_range(r: BufferRecord, len: u64) -> bool {
    r.offset < len
        && r.size != 0
        && if r.size == u64::MAX { r.offset == 0 } else { r.size <= len - r.offset }
}

fn exclusive_buffer(r: BufferRecord) -> Result<std::sync::Arc<crate::shadow::Shadow>, Fallback> {
    let object = r.resource as crate::object::This;
    if !r.resource.is_multiple_of(align_of::<usize>()) || !crate::resource::is_resource(object) {
        return Err(Fallback::Unknown);
    }
    let (ptr, len) = crate::resource::buffer_bytes(object).ok_or(Fallback::Unknown)?;
    let start = ptr as u64;
    let end = start.checked_add(len).ok_or(Fallback::Range)?;
    if !valid_buffer_range(r, len) {
        return Err(Fallback::Range);
    }
    use crate::resource::Creation;
    if !matches!(
        crate::resource::creation(object),
        Creation::Committed | Creation::Address | Creation::Heap
    ) {
        return Err(Fallback::RebindCreation);
    }
    use crate::shadow::ExclusiveMiss;
    let copy = crate::shadow::existing_exclusive(start, end).map_err(|why| match why {
        ExclusiveMiss::Pieces => Fallback::Pieces,
        ExclusiveMiss::Missing => Fallback::Unknown,
        ExclusiveMiss::Overlapping => Fallback::RebindSpan,
    })?;
    // A mirror or window overlapping a take can miss the GPU's writes.
    // The taken copy itself still has to pass the backing checks below.
    if !copy.taken() && crate::regions::touches_taken(start as usize, len as usize) {
        return Err(Fallback::RebindTaken);
    }
    if crate::bufobj::meets(start as usize, len as usize) {
        return Err(Fallback::RebindBufobj);
    }
    let (base, bytes) = copy.span();
    if base > start || base.checked_add(bytes).is_none_or(|limit| end > limit) {
        return Err(Fallback::RebindSpan);
    }
    // NO_ACCESS deactivates the entire host resource, including any neighbours.
    if r.access.contains(&ACCESS_NO_ACCESS)
        && (r.offset != 0 || bytes != len || (r.size != u64::MAX && r.size != len))
    {
        return Err(Fallback::Scope);
    }
    shadow_backing(&copy, start, len)?;
    Ok(copy)
}

fn shadow_backing(copy: &crate::shadow::Shadow, start: u64, len: u64) -> Result<(), Fallback> {
    check_backing(
        copy.has_grids(),
        copy.pieces_buffer(),
        copy.window(),
        copy.carded() && copy.span() != (start, len),
        copy.aliased_pool(),
    )?;
    slab_policy(copy.in_slab(), narrow_ownedslab())
}

/// A constants copy may order just its source if `XIAOHU_NARROW_BUFFERS` is on
/// and the registry still names that same exclusive backing.
pub(crate) fn narrow_shadow_uav(shadow: &crate::shadow::Shadow, address: u64, end: u64) -> bool {
    narrow_buffers() && eligible_shadow_uav(shadow, address, end)
}

fn eligible_shadow_uav(shadow: &crate::shadow::Shadow, address: u64, end: u64) -> bool {
    end > address
        && uav_backing(shadow_backing(shadow, address, end - address), shadow.uploaded())
        && crate::shadow::existing_exclusive(address, end)
            .is_ok_and(|c| std::ptr::eq(c.as_ref(), shadow))
}

fn uav_backing(backing: Result<(), Fallback>, uploaded: bool) -> bool {
    backing.is_ok() && !uploaded
}

fn check_backing(
    grids: bool,
    pieces: bool,
    window: bool,
    carded: bool,
    pooled: bool,
) -> Result<(), Fallback> {
    if grids {
        Err(Fallback::Heapfeed)
    } else if pieces {
        Err(Fallback::Pieces)
    } else if window {
        Err(Fallback::RebindWindow)
    } else if carded {
        Err(Fallback::Carded)
    } else if pooled {
        Err(Fallback::Poolheap)
    } else {
        Ok(())
    }
}

fn narrow_entry(
    list: &HostList,
    r: BufferRecord,
    targets: &mut crate::host::FastMap<usize, usize>,
    buffers: &mut Vec<Buffer>,
) -> Result<(), Fallback> {
    if !narrow_buffers() {
        return Err(Fallback::Disabled);
    }
    let mut g = buffer_scope(r)?;
    let copy = exclusive_buffer(r)?;
    normalize_indirect_reads(
        &mut g,
        copy.span().1 >= crate::indirect::PART_BYTES && crate::indirect::may_read_arguments(),
    );
    if list.compute_list {
        compute_scope(&mut g.sync);
    }
    if !buffer_access(g) {
        return Err(Fallback::Scope);
    }
    if !host_buffer_allows(&copy.buffer, g) {
        return Err(if copy.uploaded() {
            Fallback::RebindUploaded
        } else {
            Fallback::Scope
        });
    }
    match targets.entry(copy.buffer.as_raw() as usize) {
        std::collections::hash_map::Entry::Occupied(slot) => {
            let prior = &mut buffers[*slot.get()];
            let original = Global { sync: prior.sync, access: prior.access };
            *prior = buffer_barrier(
                &copy.buffer,
                merge_scope(original, g).ok_or(Fallback::MergeConflict)?,
            );
        }
        std::collections::hash_map::Entry::Vacant(slot) => {
            list.keep(&copy.buffer);
            slot.insert(buffers.len());
            buffers.push(buffer_barrier(&copy.buffer, g));
        }
    }
    Ok(())
}

// The candidate indices refer to the original globals, including intervening
// explicit globals and depth twins. Compact in order after the map locks drop.
fn prepare_buffers(list: &HostList, read: &mut Read) {
    if read.candidates.is_empty() {
        return;
    }
    let mut candidates = read.candidates.iter().peekable();
    let mut index = 0;
    read.kept.retain(|_| {
        let at = index;
        index += 1;
        let Some(&(_, r)) = candidates.next_if(|(i, _)| *i == at) else {
            return true;
        };
        let result = narrow_entry(list, r, &mut read.targets, &mut read.buffers);
        #[cfg(feature = "diagnostics")]
        {
            stats::buffer(result.err(), 1);
            stats::add(stats::PASSED, u64::from(result.is_err()));
        }
        result.is_err()
    });
}

fn read_fused_with(
    count: u32,
    groups: *const u8,
    read: &mut Read,
    linear: bool,
    after_full: bool,
    keep_cp_reads: bool,
) {
    read.candidates.clear();
    read.targets.clear();
    read.buffers.clear();
    read.kept.clear();
    read.dropped = [0; 2];
    #[cfg(feature = "diagnostics")]
    {
        read.rar = 0;
        read.split_begins = 0;
    }
    read.orders_indirect = false;
    read.orders_indirect_write = false;
    read.orders_indirect_buffer = false;
    read.textures.clear();
    read.clear_copies();
    read.repairs.clear();
    read.says.clear();
    read.twins.clear();
    read.twin_uavs.clear();
    read.refused = 0;
    read.zeroed.clear();
    read.copied.clear();
    read.poisoned.clear();
    #[cfg(feature = "diagnostics")]
    {
        read.widened = 0;
        read.any_access = 0;
        read.told.clear();
        read.ranged_named.clear();
    }
    if groups.is_null() || count > MOST_GROUPS {
        #[cfg(feature = "diagnostics")]
        stats::add(stats::UNKNOWN_GROUPS, 1);
        read.keep_fused(FULL);
    } else {
        // SAFETY: the title passes `count` groups.
        let groups = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
        // A texture group can insert twin copies ahead of this batch.
        let covered = after_full && groups.iter().all(|group| group.kind == GROUP_BUFFER);
        #[cfg(feature = "diagnostics")]
        let mut pairs = stats::PAIRS.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(feature = "diagnostics")]
        let pairs = pairs.get_or_insert_with(Default::default);
        #[cfg(feature = "diagnostics")]
        let mut objects = stats::OBJECTS.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(feature = "diagnostics")]
        let objects = objects.get_or_insert_with(Default::default);
        for group in groups {
            if group.records.is_null() || group.count == 0 || group.count > MOST_RECORDS {
                #[cfg(feature = "diagnostics")]
                stats::add(stats::UNKNOWN_GROUPS, 1);
                read.keep_fused(FULL);
                continue;
            }
            match group.kind {
                GROUP_BUFFER => {
                    // SAFETY: the group holds `count` buffer barriers.
                    let records = unsafe {
                        std::slice::from_raw_parts(group.records.cast::<BufferRecord>(), group.count as usize)
                    };
                    #[cfg(feature = "diagnostics")]
                    stats::add(stats::BUFFER_ENTRIES, u64::from(group.count));
                    let collect = narrow_buffers();
                    for r in records {
                        let g = Global { sync: r.sync, access: r.access };
                        #[cfg(feature = "diagnostics")]
                        {
                            *pairs.entry(g).or_insert(0) += 1;
                            *objects.entry(r.resource).or_insert(0) += 1;
                        }
                        let before = read.kept.len();
                        read.take_buffer_fused(g, covered, keep_cp_reads);
                        if collect && read.kept.len() != before {
                            read.candidates.push((before, *r));
                        }
                    }
                }
                GROUP_TEXTURE => {
                    // SAFETY: the group holds `count` texture barriers.
                    let records = unsafe {
                        std::slice::from_raw_parts(group.records.cast::<TextureRecord>(), group.count as usize)
                    };
                    #[cfg(feature = "diagnostics")]
                    stats::add(stats::TEXTURE_ENTRIES, u64::from(group.count));
                    for r in records {
                        #[cfg(feature = "diagnostics")]
                        {
                            *pairs.entry(Global { sync: r.sync, access: r.access }).or_insert(0) += 1;
                            if r.sub[1] != 0 || r.sub[0] != ALL_SUBRESOURCES {
                                read.ranged_named.push(r.resource);
                            } else if let Some(t) = read.told.iter_mut().find(|t| t.0 == r.resource) {
                                t.1 = r.layout[1];
                            } else {
                                read.told.push((r.resource, r.layout[1]));
                            }
                        }
                        read.texture_fast(r, linear);
                    }
                }
                _ => {
                    #[cfg(feature = "diagnostics")]
                    stats::add(stats::UNKNOWN_GROUPS, 1);
                    read.keep_fused(FULL);
                }
            }
        }
    }
    #[cfg(feature = "diagnostics")]
    {
        stats::add(stats::ANY_ACCESS, u64::from(read.any_access));
        stats::add(stats::PASSED, (read.kept.len() - read.candidates.len()) as u64);
        stats::add(stats::DROPPED_BEFORE, u64::from(read.dropped[0]));
        stats::add(stats::DROPPED_AFTER, u64::from(read.dropped[1]));
        stats::add(stats::CALLS, 1);
        stats::add(stats::TEXTURES_PASSED, read.textures.len() as u64);
        stats::add(stats::TEXTURES_REFUSED, u64::from(read.refused));
        if read.kept.is_empty() && read.textures.is_empty() {
            stats::add(stats::EMPTY_CALLS, 1);
        }
        if read.orders_indirect {
            stats::add(stats::CALLS_ORDERING_INDIRECT, 1);
        }
    }
}

fn verify_reads_equal(old: &Read, fast: &Read) {
    use crate::indirect_prof::{VerifySwitch, note_diff, note_ok};
    let tex_eq = old.textures.len() == fast.textures.len()
        && old.textures.iter().zip(&fast.textures).all(|(a, b)| {
            a.sync == b.sync
                && a.access == b.access
                && a.layout == b.layout
                && a.resource == b.resource
                && a.sub == b.sub
                && a.flags == b.flags
        });
    let twins_eq = old.twins.len() == fast.twins.len()
        && old.twins.iter().zip(&fast.twins).all(|(a, b)| {
            a.0 == b.0
                && std::sync::Arc::ptr_eq(&old.copies[a.1], &fast.copies[b.1])
                && std::sync::Arc::ptr_eq(&a.2, &b.2)
                && a.3 == b.3
        });
    let twin_uavs_eq = old.twin_uavs.len() == fast.twin_uavs.len()
        && old
            .twin_uavs
            .iter()
            .zip(&fast.twin_uavs)
            .all(|((ot, oc), (ft, fc))| oc == fc && std::sync::Arc::ptr_eq(ot, ft));
    let says_eq = old.says.len() == fast.says.len()
        && old.says.iter().zip(&fast.says).all(|(&(oa, ow, ot), &(fa, fw, ft))| {
            ow == fw && ot == ft && std::sync::Arc::ptr_eq(&old.copies[oa], &fast.copies[fa])
        });
    if old.kept == fast.kept
        && tex_eq
        && twins_eq
        && twin_uavs_eq
        && says_eq
        && old.orders_indirect == fast.orders_indirect
        && old.orders_indirect_write == fast.orders_indirect_write
        && old.orders_indirect_buffer == fast.orders_indirect_buffer
        && old.dropped == fast.dropped
        && old.refused == fast.refused
        && old.zeroed == fast.zeroed
        && old.copied == fast.copied
        && old.poisoned == fast.poisoned
    {
        note_ok(VerifySwitch::FastBarriers);
    } else {
        note_diff(
            VerifySwitch::FastBarriers,
            format_args!(
                "kept_eq={} (old={} fast={}) tex_eq={} (old={} fast={}) twins_eq={} says_eq={} indirect=({},{})",
                old.kept == fast.kept,
                old.kept.len(),
                fast.kept.len(),
                tex_eq,
                old.textures.len(),
                fast.textures.len(),
                twins_eq,
                says_eq,
                old.orders_indirect,
                fast.orders_indirect,
            ),
        );
    }
}

static GLOBAL_BARRIER_SUBSUME: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
    std::env::var("XIAOHU_GLOBAL_BARRIER_SUBSUME")
        .or_else(|_| std::env::var("VICTORY_GLOBAL_BARRIER_SUBSUME"))
        .as_deref() == Ok("1")
});

/// [`title_groups`] for a call of more barriers than a list that is cut (`XIAOHU_LIST_CUT`) should
/// take at once, recorded in parts of `most` barriers. `next` gives the host list to record a part
/// of so many barriers on: a fresh one where the last is full.
///
/// First one full barrier. It orders and flushes at least what every global and buffer entry of
/// the call does, so these need no barrier of their own. Then the texture entries
/// ([`textures_in`]), whose layouts it does not change. What one call gives and calls one after
/// another would not is that all work before it is over before any of its textures is taken into
/// use, also in memory another of its entries lets go: the full barrier keeps that for every part.
pub(crate) fn title_groups_in_parts<'a>(
    count: u32,
    groups: *const u8,
    most: u32,
    mut next: impl FnMut(u32) -> Option<&'a HostList>,
) {
    let Some(list) = next(1) else { return };
    sync_wait(list);
    for part in textures_in(count, groups).chunks(most.clamp(1, MOST_RECORDS) as usize) {
        let Some(list) = next(part.len() as u32) else { return };
        let group = Group { kind: GROUP_TEXTURE, count: part.len() as u32, records: part.as_ptr().cast() };
        title_groups(list, 1, std::ptr::from_ref(&group).cast());
    }
}

/// The texture entries of a title call, in its order, but first those that let a texture go (into
/// the undefined layout) that no entry before them names: its memory may be taken into use by
/// another entry, which must then not be recorded, and its zeros written, ahead of them.
fn textures_in(count: u32, groups: *const u8) -> Vec<TextureRecord> {
    if groups.is_null() || count > MOST_GROUPS {
        return Vec::new();
    }
    // SAFETY: as in `read`: the title passes `count` groups.
    let groups = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
    let mut named = std::collections::HashSet::<usize>::new();
    let (mut first, mut rest) = (Vec::new(), Vec::new());
    for group in groups {
        if group.kind != GROUP_TEXTURE || group.records.is_null() || group.count == 0 || group.count > MOST_RECORDS {
            continue;
        }
        // SAFETY: as in `read`: the group holds `count` texture barriers.
        let records = unsafe { std::slice::from_raw_parts(group.records.cast::<TextureRecord>(), group.count as usize) };
        for r in records {
            let new = named.insert(r.resource);
            let to = if new && r.layout[1] == LAYOUT_UNDEFINED { &mut first } else { &mut rest };
            to.push(*r);
        }
    }
    first.append(&mut rest);
    first
}

pub(crate) fn title_groups(list: &HostList, count: u32, groups: *const u8) -> IndirectOrder {
    crate::indirect_coalesce::flush(list);
    flush(list);
    use crate::perf_flags::SwitchMode;
    thread_local! {
        static READ: std::cell::RefCell<Read> = Default::default();
        static READ_VERIFY: std::cell::RefCell<Read> = Default::default();
    }
    let mode = crate::perf_flags::fast_barriers();
    static LINEAR: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let linear = mode != SwitchMode::Off && crate::perf_flags::env_bool_default_off(
        &LINEAR, "XIAOHU_LINEAR_BARRIER_COPIES", "store texture barrier references in entry order",
    );
    READ.with_borrow_mut(|read| {
        // SAFETY: a plain query on a live list.
        read.direct = unsafe { list.list7.GetType() } == windows::Win32::Graphics::Direct3D12::D3D12_COMMAND_LIST_TYPE_DIRECT;
        read.narrow_indirect_clamp = crate::perf_flags::indirect_clamp_narrow();
        read.narrow_buffers = crate::perf_flags::barrier_narrow_buffers();
        read.let_go_joined = let_go::on();
        read.fills_left_out = crate::discard_zero::fills_left_out();
        let after_full = list.after_full_barrier.load(std::sync::atomic::Ordering::Relaxed);
        let keep_cp_reads = crate::perf_flags::barrier_keep_indirect_reads();
        match mode {
            SwitchMode::Off => {
                self::read_with(count, groups, read, after_full, keep_cp_reads);
                read.normalize_globals();
            }
            SwitchMode::On => {
                read_fused_with(count, groups, read, linear, after_full, keep_cp_reads);
            }
            SwitchMode::Verify => {
                self::read_with(count, groups, read, after_full, keep_cp_reads);
                read.normalize_globals();
                READ_VERIFY.with_borrow_mut(|fast| {
                    fast.direct = read.direct;
                    fast.narrow_indirect_clamp = read.narrow_indirect_clamp;
                    fast.narrow_buffers = read.narrow_buffers;
                    fast.let_go_joined = read.let_go_joined;
                    fast.fills_left_out = read.fills_left_out;
                    fast.verify_shadow = true;
                    read_fused_with(count, groups, fast, linear, after_full, keep_cp_reads);
                    verify_reads_equal(read, fast);
                    fast.candidates.clear();
                    fast.targets.clear();
                    fast.buffers.clear();
                    fast.textures.clear();
                    fast.clear_copies();
                    fast.twins.clear();
                    fast.twin_uavs.clear();
                    fast.zeroed.clear();
                    fast.copied.clear();
                    fast.poisoned.clear();
                });
            }
        }
        prepare_buffers(list, read);
        if crate::perf_flags::rt_shadow_product() && !read.textures.is_empty() {
            crate::rt_shadow_composite::reconcile_title_barriers(
                &read.copies,
                &read.says,
                &mut read.textures,
            );
        }
        if list.compute_list {
            for g in &mut read.kept {
                compute_scope(&mut g.sync);
            }
            for texture in &mut read.textures {
                compute_scope(&mut texture.sync);
            }
        }
        let scoped = crate::perf_flags::scoped_barriers();
        if read.kept.len() > 1 && (*GLOBAL_BARRIER_SUBSUME || scoped || read.narrow_buffers) {
            let before = read.kept.len();
            read.coalesce_globals_for(keep_cp_reads);
            if read.narrow_buffers && read.kept.len() < before {
                NARROW_BUF_COALESCED
                    .fetch_add((before - read.kept.len()) as u64, std::sync::atomic::Ordering::Relaxed);
            }
        }
        #[cfg(feature = "diagnostics")]
        let empty = read.kept.is_empty() && read.buffers.is_empty() && read.textures.is_empty();
        #[cfg(feature = "diagnostics")]
        stats::elisions(read.rar, read.split_begins, empty && read.twin_uavs.is_empty());
        #[cfg(feature = "diagnostics")]
        list.note_op(|| {
            let recorded = if empty && read.twin_uavs.is_empty() {
                "nothing recorded".to_owned()
            } else {
                format!(
                    "one Barrier call of {} global, {} buffer and {} texture barriers ({} twins given their depth textures, {} depth textures their twins)",
                    read.kept.len(),
                    read.buffers.len(),
                    read.textures.len(),
                    read.twins.iter().filter(|t| t.0).count(),
                    read.twins.iter().filter(|t| !t.0).count(),
                )
            };
            describe(count, groups, read, &recorded)
        });
        #[cfg(feature = "diagnostics")]
        stated(list, read);
        let merge_shapes: Vec<(*mut core::ffi::c_void, [u32; 3])> = if scoped
            && read.zeroed.is_empty()
            && read.copied.is_empty()
            && has_adjacent_same_resource(&read.textures)
        {
            read.copies.iter().map(|c| (c.texture.as_raw(), c.shape())).collect()
        } else {
            Vec::new()
        };
        // (Before the list has these barriers noted: `crate::twin_late`.)
        if list.watches_owed() {
            for (texture, &(at, _, _)) in read.textures.iter().zip(&read.says) {
                list.owed_barrier(&read.copies[at], texture);
            }
        }
        if mode == SwitchMode::On {
            if !read.textures.is_empty() {
                if read.twins.is_empty()
                    && (linear || (crate::perf_flags::bind_tls_hoist()
                        && read.copies.len() == read.textures.len()
                        && read.says.iter().enumerate().all(|(i, &(at, _, _))| at == i)))
                {
                    list.stated_batch_owned(&mut read.copies, &mut read.textures, &read.says, &mut read.repairs);
                } else {
                    list.stated_batch(&read.copies, &mut read.textures, &read.says, &mut read.repairs);
                }
            }
        } else {
            for (i, (texture, &(at, written, terminal))) in read.textures.iter_mut().zip(&read.says).enumerate() {
                list.stated_mut(&read.copies[at], texture, written, terminal, i, &mut read.repairs);
            }
        }
        let had_repairs = !read.repairs.is_empty();
        // Insert backwards so the original batch indices remain valid.
        for (at, bridge) in read.repairs.drain(..).rev() {
            read.textures.insert(at, bridge);
            for index in read.zeroed.iter_mut().chain(&mut read.copied).chain(&mut read.poisoned) {
                if *index >= at {
                    *index += 1;
                }
            }
        }
        if !merge_shapes.is_empty() {
            merge_texture_runs(&mut read.textures, |res| {
                merge_shapes.iter().find(|(r, _)| *r == res).map(|&(_, shape)| shape)
            });
        }
        for (_, at, twin, sub) in read.twins.iter().filter(|t| !t.0) {
            list.twin_out(&read.copies[*at], twin, *sub);
        }
        if had_repairs {
            dirty_stages::prune_batch(list, &mut read.kept, &mut []);
        } else {
            dirty_stages::prune_batch(list, &mut read.kept, &mut read.textures);
        }
        let empty = read.kept.is_empty() && read.buffers.is_empty() && read.textures.is_empty();
        if !empty {
            if !read.kept.is_empty() || !read.buffers.is_empty() {
                list.noted_barrier();
            }
            #[cfg(feature = "diagnostics")]
            crate::passes::by(stats::SITE_TITLE);
            list.leave_mesh();
            if read.zeroed.is_empty() && read.copied.is_empty() {
                record_groups(&list.list7, &read.kept, &read.buffers, &read.textures);
                if read.buffers.is_empty() {
                    drop_covered::barrier(list, &read.kept, &read.textures);
                } else {
                    drop_covered::opaque(list);
                }
            } else {
                drop_covered::work(list);
                zero_textures(list, read);
                if !read.zeroed.is_empty() {
                    dirty_stages::mark_clear_rtv(list);
                }
                if !read.copied.is_empty() {
                    dirty_stages::mark_copy(list);
                }
            }
            #[cfg(feature = "diagnostics")]
            recorded(list, stats::SITE_TITLE);
        }
        if !read.twin_uavs.is_empty() {
            let mut uav_resources: Vec<&ID3D12Resource> = Vec::with_capacity(read.twin_uavs.len() * 2);
            for (twin, include_colour) in &read.twin_uavs {
                list.holds_twin(twin);
                if *include_colour {
                    uav_resources.push(&twin.colour.texture);
                }
                if let Some(plane) = &twin.plane {
                    uav_resources.push(&plane.texture);
                }
            }
            let uav_barriers = legacy_uav_barriers_for(&uav_resources);
            if !uav_barriers.is_empty() {
                list.noted_barrier();
                list.leave_mesh();
                // SAFETY: open list; all twin textures are held on `list` via
                // `holds_twin` and rest in legacy `UNORDERED_ACCESS` state.
                unsafe { list.list.ResourceBarrier(&uav_barriers) };
                drop_covered::opaque(list);
            }
        }
        for (_, at, twin, sub) in read.twins.iter().filter(|t| t.0) {
            list.twin_in(&read.copies[*at], twin, *sub);
        }
        let full = after_full_state(
            after_full,
            &read.kept,
            !read.textures.is_empty() || !read.buffers.is_empty() || !read.twin_uavs.is_empty(),
            read.twins.iter().map(|t| t.0),
        );
        list.after_full_barrier.store(full, std::sync::atomic::Ordering::Relaxed);
        // (The list holds the textures from here: `HostList::stated`.)
        read.candidates.clear();
        read.targets.clear();
        read.buffers.clear();
        read.textures.clear();
        read.clear_copies();
        read.twins.clear();
        read.twin_uavs.clear();
        IndirectOrder {
            any: read.orders_indirect,
            from_write: read.orders_indirect_write,
            from_buffer: read.orders_indirect_buffer,
        }
    })
}

/// What becomes of a texture in the alias pool's heap
/// (`crate::poolheap::pooled`) at a title entry that takes it into use out
/// of the undefined layout ([`taken`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Taken {
    /// Given zeros, by a clear of it as a render target.
    Cleared,
    /// Given zeros, by a copy: one that shaders write and that is no render
    /// target.
    Copied,
    // Left as it is, holding what shares its memory, and counted
    // ([`note_taken`]).
    /// Discarded into a layout only draws, clears, copies or resolves
    /// write it in.
    Written,
    /// With no discard flag.
    Kept,
    /// Of several samples.
    Samples,
    /// A depth texture, a render target of a typeless format (no view of it
    /// clears it, and D3D12 takes only a copy of a whole subresource as a
    /// target's initialisation, not [`copy_texels`]' parts), or one that
    /// neither draws nor shaders write.
    Other,
}

/// What becomes of a pooled texture of resource flags `made`, `format` and
/// `samples` at a title entry of `layout` (before and after) and `flags`;
/// `None` where the entry does not take it into use.
///
/// The title discards textures straight into a layout its shaders read,
/// or read and write, and then reads texels it has not written (the Series
/// S profile's focus view samples two 1920x1080 targets so every frame; its
/// water reads a target a compute shader wrote part of): the console's
/// discard of a compressed target leaves its metadata saying cleared, and
/// the reads give zero. The host's discard leaves the memory as it is, here
/// other members' last writes: the focus view drew them as green and yellow
/// blocks, the water as fringes. A texture of memory of its own came out
/// right only because nothing else wrote that memory. So such a texture is
/// given zeros on the host instead.
fn taken(
    layout: [u32; 2],
    flags: u32,
    made: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAGS,
    format: u32,
    samples: u32,
) -> Option<Taken> {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    };
    if layout[0] != LAYOUT_UNDEFINED || layout[1] == LAYOUT_UNDEFINED {
        return None;
    }
    // (The compute queue's is what a list of the title's compute queues names.)
    let unordered = matches!(
        layout[1],
        LAYOUT_UNORDERED_ACCESS | LAYOUT_DIRECT_UNORDERED_ACCESS | LAYOUT_COMPUTE_UNORDERED_ACCESS
    );
    let target = made.contains(D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET);
    let depth = made.contains(D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL);
    let can_clear = target && !depth && (!typeless(format) || clear_format(format).is_some());
    Some(if flags & 1 == 0 {
        Taken::Kept
    } else if written_layout(layout[1]) && !unordered {
        Taken::Written
    } else if samples > 1 {
        Taken::Samples
    } else if zeroed_by_clear(target, format, samples) || can_clear {
        Taken::Cleared
    } else if !target && made.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS) {
        Taken::Copied
    } else {
        Taken::Other
    })
}

/// [`taken`]'s answer with `XIAOHU_ALIAS_ZERO_TARGETS` on: a texture
/// discarded to be drawn into (`to` is the render target layout) is given
/// zeros too, where a clear can give them. The console's discard reads as
/// zero wherever the draws that follow leave a texel out; on the host such a
/// texel shows what the last texture in the same memory held there.
fn zeroed_target(
    taken: Taken,
    to: u32,
    made: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAGS,
    format: u32,
    samples: u32,
) -> Taken {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
    };
    let clears = made.contains(D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET)
        && !made.contains(D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)
        && samples == 1
        && (!typeless(format) || clear_format(format).is_some());
    if taken == Taken::Written && to == LAYOUT_RENDER_TARGET && clears { Taken::Cleared } else { taken }
}

/// Applies host-side barrier safety fixes for a pooled alias-heap texture
/// transitioning out of `LAYOUT_UNDEFINED`:
/// 1. Upgrades `SYNC_NONE` on `sync_before` to `SYNC_ALL` for every pooled take
///    (including `Taken::Written`, `Taken::Kept`, `Taken::Other`, and compute
///    lists), so the GPU waits for any overlapping alias-pool member to finish
///    before accessing the shared heap memory.
/// 2. For `#6604`-promoted UAV-only textures (`promoted_rt == true`, where
///    `clearable_desc` added `ALLOW_RENDER_TARGET`), adds
///    `D3D12_TEXTURE_BARRIER_FLAG_DISCARD` (`1`) when the title passed
///    `flags == 0`, resetting synthetic RT compression metadata and preventing
///    D3D12 Debug Layer Error ID 1422 / stale ROP color-compression tags.
fn pooled_entry_fixup(layout: [u32; 2], promoted_rt: bool, sync_before: &mut u32, flags: &mut u32) {
    if layout[0] != LAYOUT_UNDEFINED || layout[1] == LAYOUT_UNDEFINED {
        return;
    }
    if *sync_before == SYNC_NONE {
        *sync_before = SYNC_ALL;
    }
    if promoted_rt && (*flags & 1) == 0 {
        *flags |= 1;
    }
}

/// Enforces the RDNA 2/3 DCC metadata reset invariant when `XIAOHU_DISCARD_ZERO`
/// skips a pooled texture's zero-fill: the caller MUST still emit the
/// `LAYOUT_UNDEFINED -> target` texture barrier with `DISCARD` (`flags |= 1`)
/// and a non-`SYNC_NONE` wait (`SYNC_ALL`) so AMD RDNA 2/3 drivers reset
/// compression metadata cleanly after any overlapping alias-pool member finishes.
fn preserve_skipped_discard_transition(layout: [u32; 2], sync_before: &mut u32, flags: &mut u32) {
    if layout[0] != LAYOUT_UNDEFINED || layout[1] == LAYOUT_UNDEFINED {
        return;
    }
    if *sync_before == SYNC_NONE {
        *sync_before = SYNC_ALL;
    }
    *flags |= 1;
}

/// Concrete zero-bit-preserving RTV format for a typeless colour texture
/// (`DXGI_FORMAT_*_TYPELESS`), so `ClearRenderTargetView(&[0.0; 4])` can zero
/// pooled typeless render targets (such as `R8G8B8A8_UNORM_SRGB + UAV`, which
/// `resource::host_desc` creates as `R8G8B8A8_TYPELESS`). Returns `None` for
/// depth-stencil, 3-channel, and BC-compressed typeless formats.
fn clear_format(format: u32) -> Option<u32> {
    use windows::Win32::Graphics::Dxgi::Common::*;
    let concrete = match DXGI_FORMAT(format as i32) {
        DXGI_FORMAT_R32G32B32A32_TYPELESS => DXGI_FORMAT_R32G32B32A32_FLOAT,
        DXGI_FORMAT_R16G16B16A16_TYPELESS => DXGI_FORMAT_R16G16B16A16_FLOAT,
        DXGI_FORMAT_R32G32_TYPELESS => DXGI_FORMAT_R32G32_FLOAT,
        DXGI_FORMAT_R10G10B10A2_TYPELESS => DXGI_FORMAT_R10G10B10A2_UNORM,
        DXGI_FORMAT_R8G8B8A8_TYPELESS => DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_R16G16_TYPELESS => DXGI_FORMAT_R16G16_FLOAT,
        DXGI_FORMAT_R32_TYPELESS => DXGI_FORMAT_R32_FLOAT,
        DXGI_FORMAT_R8G8_TYPELESS => DXGI_FORMAT_R8G8_UNORM,
        DXGI_FORMAT_R16_TYPELESS => DXGI_FORMAT_R16_FLOAT,
        DXGI_FORMAT_R8_TYPELESS => DXGI_FORMAT_R8_UNORM,
        DXGI_FORMAT_B8G8R8A8_TYPELESS => DXGI_FORMAT_B8G8R8A8_UNORM,
        DXGI_FORMAT_B8G8R8X8_TYPELESS => DXGI_FORMAT_B8G8R8X8_UNORM,
        _ => return None,
    };
    Some(concrete.0 as u32)
}

/// Counts what became of pooled textures taken into use, and says the
/// counts once, some way into play: what is left as it is then names what a
/// picture still wrong with the pool shared may come from. Once the line is
/// said nothing is counted: a load, and no write to the shared counters.
fn note_taken(taken: Taken) {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    /// A few hundred a frame: about half a minute.
    const SAID_AT: u64 = 1 << 17;
    static SEEN: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
    static ALL: AtomicU64 = AtomicU64::new(0);
    if ALL.load(Relaxed) >= SAID_AT {
        return;
    }
    SEEN[taken as usize].fetch_add(1, Relaxed);
    if ALL.fetch_add(1, Relaxed) + 1 == SAID_AT {
        let n = |taken: Taken| SEEN[taken as usize].load(Relaxed);
        tracing::info!(
            "alias pool: of the first {SAID_AT} times the title took a texture that shares memory into use, {} were given \
             zeros by a clear and {} by a copy; left holding what shares their memory: {} discarded to be drawn, cleared or \
             copied into, {} with no discard, {} of several samples, {} depth textures, typeless targets and others (said once)",
            n(Taken::Cleared),
            n(Taken::Copied),
            n(Taken::Written),
            n(Taken::Kept),
            n(Taken::Samples),
            n(Taken::Other),
        );
    }
}

/// A typeless format (`DXGI_FORMAT_*_TYPELESS`), which a render target view
/// cannot be made in.
fn typeless(format: u32) -> bool {
    matches!(format, 1 | 5 | 9 | 15 | 19 | 23 | 27 | 33 | 39 | 44 | 48 | 53 | 60 | 70 | 73 | 76 | 79 | 82 | 90 | 92 | 94 | 97)
}

/// Whether a pooled texture of host `format` and `samples`, made as a render
/// target or not (`target`), is given its zeros by a clear in its own format
/// ([`Taken::Cleared`], [`clear_range`]): the one rule for the route
/// ([`taken`]), for the textures made to take it ([`clearable_with`]) and for
/// the clear value they are made with (`crate::resource::pool_clear_value`).
pub(crate) fn zeroed_by_clear(target: bool, format: u32, samples: u32) -> bool {
    target && samples == 1 && !typeless(format)
}

/// Whether a pooled texture of host resource `flags` (the title's `0x1`
/// render target, `0x2` depth, `0x4` unordered access), host `format` and
/// `samples` is made with the render target flag added, so that
/// [`taken`] gives it zeros by a clear ([`Taken::Cleared`]) and not by a copy
/// of zeros ([`Taken::Copied`]): it has unordered access and no render
/// target or depth flag, one sample, a format that is not typeless (a view
/// of it as a render target needs its own format), and `renders` says the
/// host can render to the format.
///
/// A 3D texture qualifies: [`clear_range`] clears it through a view of all
/// its depth slices, one mip at a time.
fn clearable_with(flags: u32, format: u32, samples: u32, renders: impl Fn(u32) -> bool) -> bool {
    const TARGET: u32 = 1;
    const DEPTH: u32 = 2;
    const UNORDERED: u32 = 4;
    flags & UNORDERED != 0 && flags & (TARGET | DEPTH) == 0 && zeroed_by_clear(true, format, samples) && renders(format)
}

/// [`clearable_with`] for the host in use: false while there is none.
pub(crate) fn clearable(flags: u32, format: u32, samples: u32) -> bool {
    clearable_with(flags, format, samples, renders_to)
}

/// Whether the host can render to `format` (`D3D12_FORMAT_SUPPORT1_RENDER_TARGET`),
/// asked once a format. False while there is no host device, and for a
/// format number the table does not hold.
fn renders_to(format: u32) -> bool {
    use windows::Win32::Graphics::Direct3D12::D3D12_FORMAT_SUPPORT1_RENDER_TARGET;
    format < 256
        && crate::host::host()
            .and_then(|host| host.format_support(format))
            .is_some_and(|flags| flags.0 & D3D12_FORMAT_SUPPORT1_RENDER_TARGET.0 != 0)
}

/// The batches [`zero_textures`] records: the call's entries with each
/// picked entry (one per resource and subresource range) sent to
/// RENDER_TARGET in place, the clears' entries, and the transitions back.
///
/// A picked entry's own later entries in the same call naming the same
/// resource and range are dropped from the first batch: the resource is
/// in RENDER_TARGET then, not in the layout the picked entry named, so
/// recording them there would transition it out of RENDER_TARGET before
/// the clear (and from a layout it is not in). They collapse into the
/// picked entry: cleared once in RENDER_TARGET, then restored straight
/// to the last such entry's layout â€” the layout the title's chain ends
/// in.
///
/// An entry of the same resource, earlier or later, whose range overlaps
/// the picked entry's without being equal to it leaves the batch as the
/// title stated, with no clear ([`ranges_overlap`]): recording it against
/// the resource the clear has put in RENDER_TARGET would name a state it
/// is no longer in, and its own after layout could move the overlapping
/// part out of RENDER_TARGET before the clear. The check is symmetric, so
/// when both overlapping entries are picked neither is injected and the
/// whole conflicting set stands as the title stated it.
fn zeroed_batch(textures: &[Texture], zeroed: &[usize], scratch: &mut BatchScratch) {
    scratch.split(textures.len(), zeroed.len());
    for &i in zeroed {
        let t = textures[i];
        if scratch.cleared.iter().any(|&c| textures[c].resource == t.resource && textures[c].sub == t.sub) {
            continue;
        }
        // Where the chain ends is where the restore lands.
        let Some(last) = chain_end(textures, i) else { continue };
        scratch.cleared.push(i);
        let fin = textures[last];
        scratch.then.push(Texture {
            sync: [SYNC_RENDER_TARGET, fin.sync[1]],
            access: [ACCESS_RENDER_TARGET, fin.access[1]],
            layout: [LAYOUT_RENDER_TARGET, fin.layout[1]],
            resource: t.resource,
            sub: t.sub,
            flags: 0,
        });
        for j in i + 1..=last {
            if textures[j].resource == t.resource && textures[j].sub == t.sub {
                scratch.dropped[j] = true;
            }
        }
    }
    for (idx, t) in textures.iter().enumerate() {
        if scratch.dropped[idx] {
            continue;
        }
        let mut e = *t;
        if scratch.cleared.contains(&idx) {
            e.layout[1] = LAYOUT_RENDER_TARGET;
            e.access[1] = ACCESS_RENDER_TARGET;
            e.sync[1] = SYNC_RENDER_TARGET;
        }
        scratch.first.push(e);
    }
}

/// [`zeroed_batch`]'s working storage, kept per thread across calls
/// ([`BatchScratch`]): each call clears what the last left and reuses the
/// capacity, so no call allocates.
struct BatchScratch {
    cleared: Vec<usize>,
    dropped: Vec<bool>,
    then: Vec<Texture>,
    first: Vec<Texture>,
}

impl BatchScratch {
    fn new() -> Self {
        BatchScratch { cleared: Vec::new(), dropped: Vec::new(), then: Vec::new(), first: Vec::new() }
    }

    /// Clears the buffers and sizes them for this call: `dropped` one flag
    /// per entry, `then` room for the `zeroed` picks, `cleared` and `first`
    /// empty. [`zeroed_batch`] fills them through `scratch`.
    fn split(&mut self, textures: usize, zeroed: usize) {
        self.cleared.clear();
        self.dropped.clear();
        self.dropped.resize(textures, false);
        self.then.clear();
        self.then.reserve(zeroed);
        self.first.clear();
        self.first.reserve(textures);
    }
}

/// The last of the call's entries of picked entry `i`'s resource and range:
/// its layout is the one the title's chain ends in, so the one zeros given
/// at `i` must leave the texture in. `None` where the texture is given none
/// and the entries stand as the title stated them: another entry's range
/// overlaps the picked one without being equal to it ([`zeroed_batch`]), or
/// the chain ends in the undefined layout. There the call has let the
/// texture go, and may have taken another that shares its memory into use:
/// zeros written behind the call would land in that one.
fn chain_end(textures: &[Texture], i: usize) -> Option<usize> {
    let t = textures[i];
    let of = |e: &Texture| e.resource == t.resource;
    if textures.iter().any(|e| of(e) && e.sub != t.sub && ranges_overlap(t.sub, e.sub)) {
        return None;
    }
    let last = textures.iter().rposition(|e| of(e) && e.sub == t.sub)?;
    (textures[last].layout[1] != LAYOUT_UNDEFINED).then_some(last)
}

/// The barriers around the copies of zeros into the entries `copied`,
/// recorded behind the title's own batch: out of the layout that batch
/// leaves each texture in ([`chain_end`]) to where a copy writes it, and
/// back, one pair per resource and range. The title's entry stands as it
/// is, so its discard has made the texture's metadata valid before copies
/// that each write a part of it ([`zero_boxes`]). The first waits for
/// everything: what used the memory last may be any member of the pool.
/// The before-copy vector is cleared and the restore vector is appended to, so
/// the caller can reuse its per-thread scratch buffers.
fn copied_batch(
    textures: &[Texture],
    copied: &[usize],
    there: &mut Vec<Texture>,
    back: &mut Vec<Texture>,
) {
    there.clear();
    for &i in copied {
        let Some(last) = chain_end(textures, i) else { continue };
        let t = textures[last];
        if there.iter().any(|e| e.resource == t.resource && e.sub == t.sub) {
            continue;
        }
        there.push(Texture {
            sync: [SYNC_ALL, SYNC_COPY],
            access: [t.access[1], ACCESS_COPY_DEST],
            layout: [t.layout[1], LAYOUT_COPY_DEST],
            flags: 0,
            ..t
        });
        back.push(Texture {
            sync: [SYNC_COPY, t.sync[1]],
            access: [ACCESS_COPY_DEST, t.access[1]],
            layout: [LAYOUT_COPY_DEST, t.layout[1]],
            flags: 0,
            ..t
        });
    }
}

/// A picked entry that waits for nothing (the title waits for the memory's
/// last use elsewhere, or not at all) waits for everything ahead of it:
/// the zeros are a write the title does not know of, and must not run
/// before the member that had the memory is done with it.
fn wait_for_the_memory(entry: &mut Texture) {
    if entry.sync[0] == SYNC_NONE {
        entry.sync[0] = SYNC_ALL;
    }
}

/// Whether two entries' subresource ranges of one resource can name a
/// subresource in common: the whole range meets every range; the single
/// form names one index and ignores the rest of its array
/// ([`subresource_in_range`]), so two singles meet when their indices are
/// equal; a single index cannot be placed against a range of mips and
/// slices without the texture's mip count, so it is always taken to meet
/// it; two ranges meet where their mip spans and slice spans cross.
/// Planes are not told apart (a clear takes plane 0 of each mip and slice
/// it names), so ranges differing only in planes are taken to meet.
fn ranges_overlap(a: [u32; 6], b: [u32; 6]) -> bool {
    if a == b {
        return true;
    }
    if (a[1] == 0 && a[0] == ALL_SUBRESOURCES) || (b[1] == 0 && b[0] == ALL_SUBRESOURCES) {
        return true;
    }
    let a_single = a[1] == 0;
    let b_single = b[1] == 0;
    if a_single && b_single {
        return a[0] == b[0];
    }
    if a_single || b_single {
        return true;
    }
    a[0] < b[0].saturating_add(b[1])
        && b[0] < a[0].saturating_add(a[1])
        && a[2] < b[2].saturating_add(b[3].max(1))
        && b[2] < a[2].saturating_add(a[3].max(1))
}

/// Records the call's barriers with the entries to clear ([`taken`]) sent to
/// RENDER_TARGET, clears what those name to zero, and takes them on to the
/// layout the title named (see [`zeroed_batch`] for a resource the call
/// names again after a picked entry); and behind them copies zeros into the
/// textures that cannot be cleared so ([`copied_batch`]). The clears' view slots are reserved
/// before any barrier is recorded: when they cannot be, the title's own
/// batch is recorded with nothing cleared and nothing restored, never a
/// transition through RENDER_TARGET as though the clear had happened
/// ([`zero_plan`]).
fn zero_textures(list: &HostList, read: &mut Read) {
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    // One-time notices. Each flag is read before it is taken, so once set the
    // steady path only reads the flag â€” no shared cache-line write per call â€”
    // and the first event takes it, so each line is said exactly once.
    static SAID: AtomicBool = AtomicBool::new(false);
    static SKIPPED: AtomicBool = AtomicBool::new(false);
    for &i in read.zeroed.iter().chain(&read.copied) {
        wait_for_the_memory(&mut read.textures[i]);
    }
    // The most one clear of the picked entries takes, from each one's
    // texture: one reservation of this thread's view heap covers every
    // clear of the call ([`reserve_views`], [`clear_range`]).
    let needed = cleared_slots(read.zeroed.iter().filter_map(|&i| {
        let t = &read.textures[i];
        // SAFETY: the texture is borrowed from `read.copies`, live for the call.
        let texture = unsafe { ID3D12Resource::from_raw_borrowed(&t.resource) }?;
        // SAFETY: a plain query on a live resource.
        let desc = unsafe { texture.GetDesc() };
        Some(clear_view_ranges(&desc, t.sub))
    }));
    // The batches live in this thread's scratch across calls. After the
    // largest call has warmed it, clears and copied-zero barriers reuse
    // their capacity.
    SCRATCH.with(|scratch| {
        let mut scratch = scratch.borrow_mut();
        let scratch = scratch.get_or_insert_with(BatchScratch::new);
        let planned = zero_plan(&read.textures, &read.zeroed, needed, reserve_views, scratch);
        // Said once, and the flag is only read on the steady path: once it
        // is set, no write touches the shared cache line per call.
        if planned.is_none() && !SKIPPED.load(Relaxed) {
            SKIPPED.store(true, Relaxed);
            tracing::warn!("alias pool: render target clears skipped, the view heap could not be grown (said once)");
        }
        // A failed plan leaves the title's own batch standing (nothing
        // cleared, nothing restored): `read.textures` is recorded as it is,
        // no clone. A planned one records the scratch's rewritten entries.
        let first: &[Texture] = if planned.is_some() { &scratch.first } else { &read.textures };
        record_groups(&list.list7, &read.kept, &read.buffers, first);
        for &i in &scratch.cleared {
            let t = &read.textures[i];
            // SAFETY: the texture is borrowed from `read.copies`, live for the call.
            let Some(texture) = (unsafe { ID3D12Resource::from_raw_borrowed(&t.resource) }) else { continue };
            let poison = !read.poisoned.is_empty() && read.poisoned.contains(&i);
            clear_range(&list.list7, texture, t.sub, poison);
        }
        // (Behind the title's batch and the clears, whose textures are others.)
        if !read.copied.is_empty() {
            let any_poison = !read.poisoned.is_empty();
            let zeros = zero_texels();
            let poison = any_poison.then(poison_texels).flatten();
            if zeros.is_some() || poison.is_some() {
                copied_batch(&read.textures, &read.copied, &mut scratch.first, &mut scratch.then);
                if !scratch.first.is_empty() {
                    record(&list.list7, &[], &scratch.first);
                    for t in &scratch.first {
                        // SAFETY: as above.
                        let Some(texture) = (unsafe { ID3D12Resource::from_raw_borrowed(&t.resource) }) else { continue };
                        let use_poison = any_poison
                            && read.poisoned.iter().any(|&p| {
                                read.textures[p].resource == t.resource && read.textures[p].sub == t.sub
                            });
                        if use_poison
                            && let Some(src) = poison
                        {
                            copy_texels(&list.list7, texture, t.sub, src, POISON_TEXELS);
                        } else if let Some(src) = zeros {
                            copy_texels(&list.list7, texture, t.sub, src, ZERO_TEXELS);
                        }
                    }
                }
            }
        }
        if !scratch.then.is_empty() {
            record(&list.list7, &[], &scratch.then);
        }
        // Said once, and only when a clear was really recorded: a plan
        // with nothing picked (every candidate rejected) clears nothing.
        // The flag is only read on the steady path: once set, no write
        // touches the shared cache line per call.
        if !scratch.cleared.is_empty() && !SAID.load(Relaxed) {
            SAID.store(true, Relaxed);
            tracing::info!(
                "alias pool: a render target the title takes into use for its shaders with discard is cleared to zero, as the \
                 console's discard leaves it (said once)"
            );
        }
    });
}

// This thread's scratch for zeroed and copied barrier batches, kept across
// calls and grown to the largest call; after warm-up, the recording path
// reuses those capacities.
thread_local! {
    static SCRATCH: std::cell::RefCell<Option<BatchScratch>> = const { std::cell::RefCell::new(None) };
}

/// The bytes of [`zero_texels`].
const ZERO_TEXELS: u64 = 8 << 20;

/// [`ZERO_TEXELS`] bytes of zeros in the card's memory, the source of
/// [`copy_texels`]: a committed buffer as the system made it, which nothing
/// writes. Kept for the run after the first successful allocation. A
/// failed allocation can be retried in a later frame.
fn zero_texels() -> Option<&'static ID3D12Resource> {
    static ZEROS: std::sync::OnceLock<ID3D12Resource> = std::sync::OnceLock::new();
    static FAILED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    zero_texels_with(&ZEROS, &FAILED, crate::frame::current, || {
        let zeros = crate::host::host()?.uav_buffer(crate::hostmem::Pool::Copies, ZERO_TEXELS)?;
        crate::host::name(&zeros, || "zeros for the alias pool's textures".to_owned());
        Some(zeros)
    })
}

fn zero_texels_with<'a, T>(
    zeros: &'a std::sync::OnceLock<T>,
    failed: &std::sync::atomic::AtomicU64,
    frame: impl FnMut() -> u64,
    make: impl FnOnce() -> Option<T>,
) -> Option<&'a T> {
    crate::shadow::kept_once(zeros, failed, frame, make)
}

/// The bytes of [`poison_texels`], lazily allocated ONLY in
/// `XIAOHU_DISCARD_ZERO=poison*` when a non-RT `Taken::Copied` texture is
/// poisoned.
const POISON_TEXELS: u64 = 2 << 20;

/// [`POISON_TEXELS`] bytes of a repeating loud finite bit pattern in an upload
/// buffer for `XIAOHU_DISCARD_ZERO=poison*` copies. Never allocated when off or
/// in skip mode.
fn poison_texels() -> Option<&'static ID3D12Resource> {
    static POISON: std::sync::OnceLock<ID3D12Resource> = std::sync::OnceLock::new();
    static FAILED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    zero_texels_with(&POISON, &FAILED, crate::frame::current, || {
        let (buf, ptr) = crate::host::host()?.upload_buffer(crate::hostmem::Pool::Copies, POISON_TEXELS)?;
        let words = (POISON_TEXELS as usize) / std::mem::size_of::<u32>();
        // SAFETY: `upload_buffer` returns a live persistently mapped pointer of `POISON_TEXELS` bytes, 4-byte aligned.
        unsafe {
            let slice = std::slice::from_raw_parts_mut(ptr.cast::<u32>(), words);
            slice.fill(crate::discard_zero::POISON_COPY_WORD);
        }
        crate::host::name(&buf, || "poison pattern for alias pool verification".to_owned());
        Some(buf)
    })
}

/// The boxes `[y, z, height, depth]` in which a subresource of `height`
/// rows of `pitch` bytes and `depth` slices is filled from a buffer of
/// `limit` bytes: whole slices, as many as it holds, or rows of one slice.
fn copy_boxes(height: u32, depth: u32, pitch: u32, limit: u64) -> impl Iterator<Item = [u32; 4]> {
    let slice = u64::from(height) * u64::from(pitch);
    let (rows, slices) = if slice <= limit {
        (height, (limit / slice.max(1)).max(1))
    } else {
        (((limit / u64::from(pitch).max(1)).max(1)) as u32, 1)
    };
    (0..depth)
        .step_by(slices as usize)
        .flat_map(move |z| (0..height).step_by(rows as usize).map(move |y| [y, z, rows.min(height - y), depth.min(z + slices as u32) - z]))
}

/// The boxes `[y, z, height, depth]` in which a subresource of `height`
/// rows of `pitch` bytes and `depth` slices is filled from a buffer of
/// [`ZERO_TEXELS`] bytes: whole slices, as many as it holds, or rows of one
/// slice. (A 3840x2160 texture of 8 bytes a texel is 63 MB: a buffer as
/// large would take memory from the card the pool is shared to save.)
#[cfg(test)]
fn zero_boxes(height: u32, depth: u32, pitch: u32) -> impl Iterator<Item = [u32; 4]> {
    copy_boxes(height, depth, pitch, ZERO_TEXELS)
}

/// Copies texels from `source` (`limit` bytes: [`zero_texels`] or
/// [`poison_texels`]) into subresource range `sub` (a [`Texture::sub`]) of
/// colour texture `texture`, in COPY_DEST.
fn copy_texels(
    list: &ID3D12GraphicsCommandList7,
    texture: &ID3D12Resource,
    sub: [u32; 6],
    source: &ID3D12Resource,
    limit: u64,
) {
    use windows::Win32::Graphics::Direct3D12::*;
    let Some(host) = crate::host::host() else { return };
    // SAFETY: a plain query on a live resource.
    let desc = unsafe { texture.GetDesc() };
    let mips = u32::from(desc.MipLevels).max(1);
    let slices = if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { u32::from(desc.DepthOrArraySize).max(1) };
    let (mip_range, slice_range) = clear_ranges(mips, slices, sub);
    for index in slice_range.flat_map(|slice| mip_range.clone().map(move |mip| mip + slice * mips)) {
        let mut whole = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        // SAFETY: a plain query of the device for one subresource.
        unsafe { host.device.GetCopyableFootprints(&desc, index, 1, 0, Some(&mut whole), None, None, None) };
        let to = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: a borrowed pointer the location never releases.
            pResource: unsafe { std::mem::transmute_copy(texture) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: index },
        };
        for [y, z, height, depth] in copy_boxes(whole.Footprint.Height, whole.Footprint.Depth, whole.Footprint.RowPitch, limit) {
            let from = D3D12_TEXTURE_COPY_LOCATION {
                // SAFETY: as above.
                pResource: unsafe { std::mem::transmute_copy(source) },
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Height: height, Depth: depth, ..whole.Footprint },
                    },
                },
            };
            // SAFETY: an open list, a live texture the list holds
            // (`HostList::stated`) and a buffer that is never let go.
            unsafe { list.CopyTextureRegion(&to, 0, y, z, &from, None) };
        }
    }
}

/// The batches [`zero_textures`] records: [`zeroed_batch`] of the call's
/// entries when the clears' `needed` view slots can be reserved, or `None`
/// when they cannot â€” then the title's own batch is recorded with nothing
/// cleared and nothing restored, never a transition through RENDER_TARGET
/// as though the clear had happened. Nothing to reserve (`needed` zero):
/// the injection stands without a reservation. The batches live in
/// `scratch`, reused across calls.
fn zero_plan(
    textures: &[Texture],
    zeroed: &[usize],
    needed: usize,
    reserve: impl FnOnce(usize) -> Result<(), ()>,
    scratch: &mut BatchScratch,
) -> Option<()> {
    if needed > 0 && reserve(needed).is_err() {
        // The caller records the title's own batch; the scratch's buffers
        // must not carry the last call's clears or restores into it.
        scratch.cleared.clear();
        scratch.then.clear();
        scratch.first.clear();
        return None;
    }
    zeroed_batch(textures, zeroed, scratch);
    Some(())
}

/// Count depth slices as part of a 3D mip, never as array slices.
fn clear_view_ranges(desc: &D3D12_RESOURCE_DESC, sub: [u32; 6]) -> (std::ops::Range<u32>, std::ops::Range<u32>) {
    use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DIMENSION_TEXTURE3D;
    let mips = u32::from(desc.MipLevels).max(1);
    let slices = if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { u32::from(desc.DepthOrArraySize).max(1) };
    clear_ranges(mips, slices, sub)
}

/// Each view covers the whole selected slice range of one mip. Slots can
/// be reused between clears, so reserve for the largest range in the batch.
fn cleared_slots(ranges: impl IntoIterator<Item = (std::ops::Range<u32>, std::ops::Range<u32>)>) -> usize {
    let mut needed = 0;
    for (mip_range, slice_range) in ranges {
        needed = needed.max(if slice_range.is_empty() { 0 } else { mip_range.len() });
    }
    needed
}

struct RtvViews {
    // Keeps every handle based on `start` live until this heap is replaced.
    _heap: ID3D12DescriptorHeap,
    capacity: u32,
    start: usize,
    step: usize,
}

/// Grows this thread's render target view heap to `capacity` slots, as the
/// clears of a call take them ([`RTV_VIEWS`], [`clear_range`]). Fails when
/// the host has no device or the heap cannot be made.
fn reserve_views(capacity: usize) -> Result<(), ()> {
    use windows::Win32::Graphics::Direct3D12::*;
    let Some(host) = crate::host::host() else { return Err(()) };
    RTV_VIEWS.with(|views| {
        let mut views = views.borrow_mut();
        let capacity = u32::try_from(capacity).map_err(|_| ())?.max(16);
        if views.as_ref().is_none_or(|held| held.capacity < capacity) {
            // SAFETY: a plain creation on our device.
            let made = unsafe {
                host.device.CreateDescriptorHeap::<ID3D12DescriptorHeap>(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    NumDescriptors: capacity,
                    ..Default::default()
                })
            };
            let Ok(made) = made else { return Err(()) };
            // SAFETY: the new RTV heap and its creating device are live.
            let (start, step) = unsafe {
                (
                    made.GetCPUDescriptorHandleForHeapStart().ptr,
                    host.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV),
                )
            };
            *views = Some(RtvViews { _heap: made, capacity, start, step: step as usize });
        }
        Ok(())
    })
}

// This thread's render target view heap for the clears of a call
// ([`clear_range`]), grown to the most a call has needed
// ([`reserve_views`]). (A clear's view is read when the clear is
// recorded, as for every non-shader-visible view, so the slots are free
// again once the call returns.)
thread_local! {
    static RTV_VIEWS: std::cell::RefCell<Option<RtvViews>> = const { std::cell::RefCell::new(None) };
}

/// The kind of render target view a clear's view of a texture takes:
/// every texture dimension the allocator places a render target in (its
/// `d3d12ma` resource classes) has one, so no pooled target's clear is
/// silently skipped. `array`: more than one array slice.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RtvKind {
    Texture1D,
    Texture1DArray,
    Texture2D,
    Texture2DArray,
    Texture3D,
}

/// The [`RtvKind`] of a texture of `dimension`, which has more than one
/// array slice: none for a buffer, which is no render target.
fn rtv_kind(dimension: D3D12_RESOURCE_DIMENSION, array: bool) -> Option<RtvKind> {
    use windows::Win32::Graphics::Direct3D12::*;
    match dimension {
        D3D12_RESOURCE_DIMENSION_TEXTURE1D => Some(if array { RtvKind::Texture1DArray } else { RtvKind::Texture1D }),
        D3D12_RESOURCE_DIMENSION_TEXTURE2D => Some(if array { RtvKind::Texture2DArray } else { RtvKind::Texture2D }),
        D3D12_RESOURCE_DIMENSION_TEXTURE3D => Some(RtvKind::Texture3D),
        _ => None,
    }
}

/// One clear spans the selected array slices of a mip, or all its depth for 3D.
fn clear_view(
    desc: &D3D12_RESOURCE_DESC,
    kind: RtvKind,
    mip: u32,
    slice_range: &std::ops::Range<u32>,
) -> D3D12_RENDER_TARGET_VIEW_DESC {
    use windows::Win32::Graphics::Direct3D12::*;
    let mut view = D3D12_RENDER_TARGET_VIEW_DESC { Format: desc.Format, ..Default::default() };
    match kind {
        RtvKind::Texture3D => {
            view.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE3D;
            view.Anonymous.Texture3D = D3D12_TEX3D_RTV { MipSlice: mip, FirstWSlice: 0, WSize: u32::MAX };
        }
        RtvKind::Texture2DArray => {
            view.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE2DARRAY;
            view.Anonymous.Texture2DArray = D3D12_TEX2D_ARRAY_RTV {
                MipSlice: mip,
                FirstArraySlice: slice_range.start,
                ArraySize: slice_range.len() as u32,
                PlaneSlice: 0,
            };
        }
        RtvKind::Texture2D => {
            view.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE2D;
            view.Anonymous.Texture2D = D3D12_TEX2D_RTV { MipSlice: mip, PlaneSlice: 0 };
        }
        RtvKind::Texture1DArray => {
            view.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE1DARRAY;
            view.Anonymous.Texture1DArray = D3D12_TEX1D_ARRAY_RTV {
                MipSlice: mip,
                FirstArraySlice: slice_range.start,
                ArraySize: slice_range.len() as u32,
            };
        }
        RtvKind::Texture1D => {
            view.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE1D;
            view.Anonymous.Texture1D = D3D12_TEX1D_RTV { MipSlice: mip };
        }
    }
    view
}

/// Clears subresource range `sub` (a [`Texture::sub`]) of render target
/// `texture`, in RENDER_TARGET, to zeros (or a format-appropriate loud poison
/// colour from [`crate::discard_zero::poison_color_for`] under
/// `XIAOHU_DISCARD_ZERO=poison*`).
fn clear_range(list: &ID3D12GraphicsCommandList7, texture: &ID3D12Resource, sub: [u32; 6], poison: bool) {
    use windows::Win32::Graphics::Direct3D12::*;
    // SAFETY: a plain query on a live resource.
    let desc = unsafe { texture.GetDesc() };
    let (mip_range, slice_range) = clear_view_ranges(&desc, sub);
    if mip_range.is_empty() || slice_range.is_empty() {
        return;
    }
    let Some(kind) = rtv_kind(desc.Dimension, desc.DepthOrArraySize > 1) else { return };
    let Some(host) = crate::host::host() else { return };
    RTV_VIEWS.with(|views| {
        let held = views.borrow();
        let Some(views) = held.as_ref() else { return };
        let view_format = if typeless(desc.Format.0 as u32) {
            let Some(concrete) = clear_format(desc.Format.0 as u32) else { return };
            windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(concrete as i32)
        } else {
            desc.Format
        };
        let color = if poison {
            crate::discard_zero::poison_color_for(view_format.0 as u32)
        } else {
            [0.0; 4]
        };
        for (slot, mip) in mip_range.enumerate() {
            let handle = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: views.start + slot * views.step };
            let mut view = clear_view(&desc, kind, mip, &slice_range);
            view.Format = view_format;
            // SAFETY: cleared_slots reserved a slot per mip on this thread;
            // clear_view_ranges bounds the view to the live texture.
            unsafe {
                host.device.CreateRenderTargetView(texture, Some(&view), handle);
                list.ClearRenderTargetView(handle, &color, None);
            }
        }
    });
}

/// The mips and slices [`clear_range`] clears for a barrier's subresource
/// range `sub` of a texture of `mips` levels and `slices` slices: all, one
/// subresource by index (`sub[1] == 0`), or a range of each, cut to the
/// texture's.
fn clear_ranges(mips: u32, slices: u32, sub: [u32; 6]) -> (std::ops::Range<u32>, std::ops::Range<u32>) {
    if sub[1] == 0 {
        if sub[0] == ALL_SUBRESOURCES {
            (0..mips, 0..slices)
        } else if sub[0] >= mips.saturating_mul(slices) {
            (0..0, 0..0)
        } else {
            let (mip, slice) = (sub[0] % mips, sub[0] / mips);
            (mip..mip + 1, slice..slice + 1)
        }
    } else {
        // (A count may be `u32::MAX`, all that remain: as `twin_copy_indices`.)
        (sub[0]..sub[0].saturating_add(sub[1]).min(mips), sub[2]..sub[2].saturating_add(sub[3].max(1)).min(slices))
    }
}

/// A legacy transition of the title's (`ResourceBarrier`) of title texture
/// `resource` from state `before` to `after`, of one subresource or all
/// (`u32::MAX`): the texture barrier between the layouts the specification
/// gives the two states, with every access either holds, recorded as a
/// title entry is ([`title_groups`]). A title texture is driven by
/// enhanced barriers alone.
pub(crate) fn title_transition(list: &HostList, resource: usize, subresource: u32, before: u32, after: u32) {
    title_transitions(
        list,
        &[Transition {
            resource,
            subresource,
            before,
            after,
        }],
    );
}

/// Records a legacy texture transition from `before` to `after`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Transition {
    pub(crate) resource: usize,
    pub(crate) subresource: u32,
    pub(crate) before: u32,
    pub(crate) after: u32,
}

/// Records title texture transitions in input order, batching only
/// transitions that can safely share an enhanced-barrier call. Each run
/// contains at most one transition per resource and respects the API record
/// limit.
pub(crate) fn title_transitions(list: &HostList, transitions: &[Transition]) {
    if transitions.is_empty() {
        return;
    }
    thread_local! {
        static SCRATCH: std::cell::RefCell<(Vec<TextureRecord>, crate::host::FastSet<usize>)> =
            Default::default();
    }
    SCRATCH.with_borrow_mut(|(records, seen)| {
        for run in transition_runs(transitions, seen) {
            records.clear();
            records.extend(run.iter().map(|t| TextureRecord {
                sync: [SYNC_ALL, SYNC_ALL],
                access: [ACCESS_COMMON, ACCESS_COMMON],
                layout: [state_layout(t.before), state_layout(t.after)],
                resource: t.resource,
                sub: [t.subresource, 0, 0, 0, 0, 0],
                flags: 0,
                _pad: 0,
            }));
            let group = Group {
                kind: GROUP_TEXTURE,
                count: records.len() as u32,
                records: records.as_ptr().cast(),
            };
            title_groups(list, 1, std::ptr::from_ref(&group).cast());
        }
    });
}

/// Splits before a repeated resource or the enhanced-barrier record limit.
/// Entries in one enhanced-barrier call are unordered, so a resource can
/// occur only once in each run.
/// Host-copy lookup promotes to an Arc-identity map after 64 distinct copies,
/// so the full API record limit does not cause a quadratic lookup.
fn transition_runs<'a>(
    transitions: &'a [Transition],
    seen: &'a mut crate::host::FastSet<usize>,
) -> impl Iterator<Item = &'a [Transition]> + 'a {
    let mut start = 0;
    std::iter::from_fn(move || {
        if start == transitions.len() {
            return None;
        }
        seen.clear();
        let limit = (start + MOST_RECORDS as usize).min(transitions.len());
        let mut end = start;
        while end < limit && seen.insert(transitions[end].resource) {
            end += 1;
        }
        let run = &transitions[start..end];
        start = end;
        Some(run)
    })
}

/// The title's wait for earlier work (pipeline sync 0x420) on `list`: a
/// global barrier ALL / COMMON to ALL / COMMON.
pub(crate) fn sync_wait(list: &HostList) {
    crate::indirect_coalesce::flush(list);
    flush(list);
    list.noted_barrier();
    #[cfg(feature = "diagnostics")]
    crate::passes::by(stats::SITE_SYNC);
    list.leave_mesh();
    let kept_full = if let Some(g) = dirty_stages::prune_and_update_global(list, FULL) {
        record(&list.list7, &[g], &[]);
        drop_covered::barrier(list, &[g], &[]);
        g == FULL
    } else {
        false
    };
    if crate::indirect_batch::light_on() {
        crate::indirect_batch::ordered_write(list);
    }
    list.after_full_barrier.store(kept_full, std::sync::atomic::Ordering::Relaxed);
    #[cfg(feature = "diagnostics")]
    recorded(list, stats::SITE_SYNC);
}

/// Global UAV ordering barrier on `list` for the layer's own RT-off compute
/// stand-in and reflection clear/clamp passes (`crate::ambient`,
/// `crate::reflect_fast`): orders unordered access writes before subsequent
/// reads or writes without emitting legacy `ResourceBarrier` calls on
/// enhanced-barrier title textures.
pub(crate) fn uav_wait(list: &HostList) {
    crate::indirect_coalesce::flush(list);
    list.noted_barrier();
    list.leave_mesh();
    if let Some(g) = dirty_stages::prune_and_update_global(list, UAV_WAIT) {
        record(&list.list7, &[g], &[]);
        drop_covered::barrier(list, &[g], &[]);
    }
}

const UAV_WAIT: Global = Global {
    sync: [SYNC_ALL, SYNC_ALL],
    access: [ACCESS_UNORDERED_ACCESS, ACCESS_COMMON],
};

/// The title's wait for earlier work as [`sync_wait`] records it, into
/// `list`, a list of ours; the error of its cast to
/// `ID3D12GraphicsCommandList7` if that fails (the host device's lists
/// have the interface, `crate::host` `enhanced_barriers`).
pub(crate) fn sync_on(list: &ID3D12GraphicsCommandList) -> windows::core::Result<()> {
    record(&list.cast()?, &[FULL], &[]);
    Ok(())
}

/// What `crate::barriers` keeps of a host list's draws and barrier calls
/// (`crate::host::HostList::barrier_marks`), for the list numbered `id`
/// ([`HostList::id`]): taken anew when the number is not the list's now.
#[cfg(feature = "diagnostics")]
#[derive(Default)]
pub(crate) struct Marks {
    id: u64,
    /// A key of the target set of the list's last draw, and the barrier
    /// calls recorded since ([`drawn`]).
    targets: u64,
    since_draw: u32,
    /// Barrier calls of any kind recorded into the list ([`recorded`],
    /// [`other_barrier`]).
    calls: u64,
    /// The title's barrier calls ordering execute-indirect after them, and
    /// its syncs 0x420 ([`title_ordered_indirect`]).
    ordering: u64,
    /// The layout the title's barriers in this list last stated of each
    /// texture they named ([`stated`]): of the whole texture, or none where
    /// its last entry named a range of subresources.
    stated: std::collections::HashMap<usize, Option<u32>>,
    /// The uses in this list of textures no barrier of the list had named,
    /// each its texture, the host state the use needs and the use's place
    /// in the code: counted when the list is submitted ([`submitted`]).
    pending: Vec<(usize, u32, (&'static str, u32))>,
}

#[cfg(feature = "diagnostics")]
fn marks(list: &HostList) -> Option<std::sync::MutexGuard<'_, Marks>> {
    // Gate both sides here so no list queues uses that submission won't drain.
    if !crate::copystat::deep_checks() {
        return None;
    }
    let mut marks = list.barrier_marks();
    let id = list.id();
    if marks.id != id {
        *marks = Marks { id, ..Default::default() };
    }
    Some(marks)
}

/// Diagnostics: the layouts a title call states of its textures are kept
/// for the list ([`Marks::stated`]), for [`used`] and
/// [`submitted`]. (A texture a call names both whole and by a range counts
/// as named by the range: the call's order between the two is not kept.)
#[cfg(feature = "diagnostics")]
fn stated(list: &HostList, read: &Read) {
    if read.told.is_empty() && read.ranged_named.is_empty() {
        return;
    }
    let Some(mut marks) = marks(list) else { return };
    for &(resource, after) in &read.told {
        marks.stated.insert(resource, Some(after));
    }
    for &resource in &read.ranged_named {
        marks.stated.insert(resource, None);
    }
}

/// The host states a texture in layout `layout` (a `D3D12_BARRIER_LAYOUT`)
/// may be used in, by the enhanced barriers specification's table of the
/// accesses each layout is compatible with: shader reads 0x40 | 0x80, depth
/// read 0x20 and write 0x10, render target 0x4, unordered access 0x8, copy
/// destination 0x400 and source 0x800, resolve destination 0x1000 and
/// source 0x2000; as the host has the title's layout ([`side`]). A layout
/// not in the table holds none.
#[cfg(feature = "diagnostics")]
fn layout_holds(layout: u32) -> u32 {
    const SHADER: u32 = 0x40 | 0x80;
    match layout {
        // COMMON; GENERIC_READ.
        0 => SHADER | 0x400 | 0x800,
        1 => SHADER | 0x800,
        // RENDER_TARGET, UNORDERED_ACCESS, DEPTH_STENCIL_WRITE and _READ,
        // SHADER_RESOURCE, COPY_SOURCE, COPY_DEST, RESOLVE_SOURCE and _DEST.
        2 => 0x4,
        3 => 0x8,
        4 => 0x10 | 0x20,
        5 => 0x20,
        // (GENERIC_READ on the host, [`side`].)
        6 => SHADER | 0x800,
        7 => 0x800,
        8 => 0x400,
        9 => 0x2000,
        10 => 0x1000,
        // The back buffer handed to the display: the common layout on the
        // host ([`side`]).
        31 => SHADER | 0x400 | 0x800,
        // The direct and compute queues' COMMON, GENERIC_READ, UNORDERED_ACCESS,
        // SHADER_RESOURCE, COPY_SOURCE, COPY_DEST.
        18 | 24 => SHADER | 0x400 | 0x800 | 0x8,
        19 | 25 => SHADER | 0x800 | 0x20 | 0x2000,
        20 | 26 => 0x8,
        21 | 27 => SHADER,
        22 | 28 => 0x800,
        23 | 29 => 0x400,
        _ => 0,
    }
}

/// Diagnostics: a command of the title's in `list` uses title texture
/// `resource` in a way that needs host state `wanted` (the legacy state of
/// the use: a target, a depth target read or written, a shader's read or
/// unordered access, a copy's or resolve's side), at `at` in the code.
/// Counted by what the title's own barriers said of the texture
/// ([`stats::Moved`]): the layer records no layout change for the use, so
/// the layout the title states must hold it. With a barrier of the texture
/// in the list already, by that; else when the list is submitted
/// ([`submitted`]), by the barriers of the lists submitted before it: the
/// title states a list's first use of a texture in a list of its own,
/// recorded when the lists are submitted and submitted ahead of them
/// (`gctx_barrier_record_transition`'s first uses).
#[cfg(feature = "diagnostics")]
pub(crate) fn used(list: &HostList, resource: usize, wanted: u32, at: &'static std::panic::Location<'static>) {
    use stats::Moved;
    let site = (at.file(), at.line());
    let said = {
        let Some(mut marks) = marks(list) else { return };
        let Some(&said) = marks.stated.get(&resource) else {
            marks.pending.push((resource, wanted, site));
            return;
        };
        said
    };
    count_move(said, wanted, site, [Moved::Stated, Moved::Other, Moved::Ranged]);
}

/// Diagnostics: `list` is submitted, in the title's order. Its uses of
/// textures no barrier of its own had named ([`used`]) are counted
/// by what the lists submitted before it said, and what its own barriers
/// say is kept for the lists after it ([`stats::NAMED`]).
#[cfg(feature = "diagnostics")]
pub(crate) fn submitted(list: &HostList) {
    use stats::Moved;
    let (pending, stated) = {
        let Some(mut marks) = marks(list) else { return };
        let stated: Vec<(usize, Option<u32>)> = marks.stated.iter().map(|(&r, &s)| (r, s)).collect();
        (std::mem::take(&mut marks.pending), stated)
    };
    if pending.is_empty() && stated.is_empty() {
        return;
    }
    let said: Vec<Option<Option<u32>>> = {
        let mut named = stats::NAMED.lock().unwrap_or_else(|e| e.into_inner());
        let named = named.get_or_insert_with(Default::default);
        let said = pending.iter().map(|p| named.get(&p.0).copied()).collect();
        named.extend(stated);
        said
    };
    for (&(_, wanted, site), said) in pending.iter().zip(said) {
        match said {
            Some(said) => count_move(said, wanted, site, [Moved::EarlierStated, Moved::EarlierOther, Moved::EarlierRanged]),
            None => count_move(None, wanted, site, [Moved::Never; 3]),
        }
    }
}

/// One use counted ([`stats::MOVED`]): `said`, the layout
/// the title's last barrier left the whole texture in (none: it named a
/// range), holds host state `wanted`, does not, or is none, as `classes`.
#[cfg(feature = "diagnostics")]
fn count_move(said: Option<u32>, wanted: u32, site: (&'static str, u32), classes: [stats::Moved; 3]) {
    // (The common state, no bit: held by the common layouts alone.)
    let holds = |layout: u32| {
        if wanted == 0 { matches!(layout, 0 | 18) } else { layout_holds(layout) & wanted == wanted }
    };
    let class = match said {
        Some(layout) if holds(layout) => classes[0],
        Some(layout) => {
            let mut other = stats::MOVED_OTHER.lock().unwrap_or_else(|e| e.into_inner());
            *other.get_or_insert_with(Default::default).entry((layout, wanted)).or_insert(0) += 1;
            classes[1]
        }
        None => classes[2],
    };
    let mut moved = stats::MOVED.lock().unwrap_or_else(|e| e.into_inner());
    moved.get_or_insert_with(Default::default).entry(site).or_insert([0; 7])[class as usize] += 1;
}

/// A host barrier call of site `site` was recorded into `list`.
#[cfg(feature = "diagnostics")]
pub(crate) fn recorded(list: &HostList, site: usize) {
    stats::add(site, 1);
    let Some(mut marks) = marks(list) else { return };
    marks.since_draw += 1;
    marks.calls += 1;
}

/// A barrier call of no site above was recorded into `list` (the title's
/// legacy barriers): for [`epochs`] only.
#[cfg(feature = "diagnostics")]
pub(crate) fn other_barrier(list: &HostList) {
    if let Some(mut marks) = marks(list) {
        marks.calls += 1;
    }
}

/// A title barrier call with an entry ordering execute-indirect after it,
/// or a sync 0x420, was recorded into `list`: for [`epochs`].
#[cfg(feature = "diagnostics")]
pub(crate) fn title_ordered_indirect(list: &HostList) {
    if let Some(mut marks) = marks(list) {
        marks.ordering += 1;
    }
}

/// The barrier calls of any kind recorded into `list` so far, and the
/// title's calls ordering execute-indirect ([`Marks`]): what
/// `crate::draw::State`'s count of unordered views compares. Absent when
/// the checks are disabled.
#[cfg(feature = "diagnostics")]
pub(crate) fn epochs(list: &HostList) -> Option<(u64, u64)> {
    let marks = marks(list)?;
    Some((marks.calls, marks.ordering))
}

/// A draw into the target set `targets` (a key of its handles) is
/// recorded into `list`: the barrier calls recorded since the list's last
/// draw into the same set are counted (each may end a render pass that
/// the draws could have shared).
#[cfg(feature = "diagnostics")]
pub(crate) fn drawn(list: &HostList, targets: u64) {
    let Some(mut marks) = marks(list) else { return };
    if marks.targets == targets {
        stats::add(stats::BETWEEN_DRAWS, u64::from(marks.since_draw));
    }
    marks.targets = targets;
    marks.since_draw = 0;
}

/// What orders the record of an indirect execution of the title's own
/// record on the host (counted).
#[cfg(feature = "diagnostics")]
pub(crate) enum Execution {
    /// Unclamped, the record in an unordered access range bound earlier in
    /// its host list; whether a title barrier ordering execute-indirect
    /// stands after the last such bind.
    Bound(bool),
    /// Unclamped, the record bound as a UAV nowhere earlier in its host
    /// list (written in another list, or not by a shader).
    Elsewhere,
    /// Clamped (the clamp reads the record in a shader).
    Clamped,
}

/// An indirect execution of the title's record, `first` of its host list.
#[cfg(feature = "diagnostics")]
pub(crate) fn execution(e: Execution, first: bool) {
    stats::add(
        match e {
            Execution::Bound(true) => stats::INDIRECT_BOUND_ORDERED,
            Execution::Bound(false) => stats::INDIRECT_BOUND_OPEN,
            Execution::Elsewhere => stats::INDIRECT_ELSEWHERE,
            Execution::Clamped => stats::INDIRECT_CLAMPED,
        },
        1,
    );
    if first {
        stats::add(stats::INDIRECT_FIRST, 1);
    }
}

/// A command binding an unordered access view that a command which may
/// store bound earlier in its host list, with no barrier call between
/// (`indirect`: an indirect execution), counted.
#[cfg(feature = "diagnostics")]
pub(crate) fn unordered(indirect: bool) {
    stats::add(if indirect { stats::UNORDERED_INDIRECT } else { stats::UNORDERED_OTHER }, 1);
}

/// A pipeline sync of the title's: vt+0x418 (`cache`, a cache write-back
/// or invalidate) or vt+0x420 (a wait for earlier work), counted and noted.
#[cfg(feature = "diagnostics")]
pub(crate) fn sync_seen(list: &HostList, cache: bool, flags: u32, control: u32, recorded: &str) {
    stats::add(if cache { stats::SYNC_418 } else { stats::SYNC_420 }, 1);
    list.note_op(|| {
        format!(
            "pipeline sync {} flags {flags:#x} control {control:#x}: {recorded}",
            if cache { "0x418 (caches)" } else { "0x420 (wait for earlier work)" }
        )
    });
}

#[cfg(test)]
mod coalesce_tests {
    use super::{
        ACCESS_COMMON, ACCESS_COPY_DEST, ACCESS_COPY_SOURCE, ACCESS_INDIRECT_ARGUMENT,
        ACCESS_SHADER_RESOURCE, ACCESS_UNORDERED_ACCESS, FULL, Global, Read, SYNC_ALL,
        SYNC_ALL_SHADING, SYNC_COMPUTE_SHADING, SYNC_COPY, SYNC_EXECUTE_INDIRECT,
    };

    #[test]
    fn duplicate_global_barriers_collapse_to_one() {
        let g = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        };
        let mut read = Read { kept: vec![g; 32], ..Default::default() };
        read.coalesce_globals();
        assert_eq!(read.kept, vec![g]);
    }

    #[test]
    fn full_barrier_subsumes_all_others() {
        let narrow = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_COPY],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_COPY_SOURCE],
        };
        let mut read = Read { kept: vec![narrow, FULL, narrow], ..Default::default() };
        read.coalesce_globals();
        assert_eq!(read.kept, vec![FULL]);
    }

    #[test]
    fn broader_barrier_subsumes_narrower_in_either_order() {
        let narrow = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        };
        let broad = Global {
            sync: [SYNC_COMPUTE_SHADING | SYNC_COPY, SYNC_ALL],
            access: [ACCESS_COMMON, ACCESS_COMMON],
        };

        let mut forward = Read { kept: vec![broad, narrow], ..Default::default() };
        forward.coalesce_globals();
        assert_eq!(forward.kept, vec![broad]);

        let mut reverse = Read { kept: vec![narrow, broad], ..Default::default() };
        reverse.coalesce_globals();
        assert_eq!(reverse.kept, vec![broad]);
    }

    #[test]
    fn incomparable_barriers_are_both_preserved() {
        let a = Global {
            sync: [SYNC_COPY, SYNC_COMPUTE_SHADING],
            access: [ACCESS_COPY_DEST, ACCESS_SHADER_RESOURCE],
        };
        let b = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_COPY],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_COPY_SOURCE],
        };
        let mut read = Read { kept: vec![a, b, a, b], ..Default::default() };
        read.coalesce_globals();
        assert_eq!(read.kept, vec![a, b]);
    }

    #[test]
    fn specific_access_never_subsumes_access_common_and_widen_coalesces() {
        let specific = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING | SYNC_EXECUTE_INDIRECT],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
        };
        let common = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING | SYNC_EXECUTE_INDIRECT],
            access: [ACCESS_COMMON, ACCESS_COMMON],
        };
        assert!(!specific.subsumes(common));
        assert!(common.subsumes(specific));

        // After widen(), an execute-indirect barrier and an already-widened one match and merge.
        let raw_indirect = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
        };
        let pre_widened = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT | SYNC_COMPUTE_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT | ACCESS_SHADER_RESOURCE],
        };
        let mut read = Read { kept: vec![raw_indirect, pre_widened], ..Default::default() };
        read.normalize_globals();
        read.coalesce_globals();
        assert_eq!(read.kept, vec![pre_widened]);
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) mod stats {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use super::Global;

    pub(crate) const CALLS: usize = 0;
    pub(crate) const BUFFER_ENTRIES: usize = 1;
    pub(crate) const TEXTURE_ENTRIES: usize = 2;
    pub(crate) const PASSED: usize = 3;
    pub(crate) const DROPPED_BEFORE: usize = 4;
    pub(crate) const DROPPED_AFTER: usize = 5;
    pub(crate) const EMPTY_CALLS: usize = 6;
    pub(crate) const UNKNOWN_GROUPS: usize = 7;
    pub(crate) const UNKNOWN_VALUES: usize = 8;
    pub(crate) const CALLS_ORDERING_INDIRECT: usize = 9;
    pub(crate) const INDIRECT_FIRST: usize = 10;
    pub(crate) const INDIRECT_BOUND_ORDERED: usize = 11;
    pub(crate) const INDIRECT_BOUND_OPEN: usize = 12;
    pub(crate) const INDIRECT_ELSEWHERE: usize = 13;
    pub(crate) const INDIRECT_CLAMPED: usize = 14;
    pub(crate) const SITE_TITLE: usize = 15;
    pub(crate) const SITE_COPY_BEFORE: usize = 16;
    pub(crate) const SITE_COPY_BETWEEN: usize = 17;
    pub(crate) const SITE_COPY_AFTER: usize = 18;
    pub(crate) const SITE_DUMP: usize = 19;
    pub(crate) const SITE_SYNC: usize = 20;
    pub(crate) const BETWEEN_DRAWS: usize = 21;
    pub(crate) const SYNC_418: usize = 22;
    pub(crate) const SYNC_420: usize = 23;
    pub(crate) const SITE_CLAMP_AFTER: usize = 24;
    pub(crate) const UNORDERED_INDIRECT: usize = 25;
    pub(crate) const UNORDERED_OTHER: usize = 26;
    pub(crate) const ANY_ACCESS: usize = 27;
    pub(crate) const TEXTURES_PASSED: usize = 28;
    pub(crate) const TEXTURES_REFUSED: usize = 29;
    pub(crate) const BRACKETS: usize = 30;
    pub(crate) const TWINS_IN: usize = 31;
    pub(crate) const TWINS_OUT: usize = 32;
    pub(crate) const TWINS_NOT: usize = 33;
    pub(crate) const SITE_WINDOW_VISIBILITY: usize = 34;
    pub(crate) const SITE_STRUCTURE_COPY_BEFORE: usize = 35;
    pub(crate) const SITE_STRUCTURE_COPY_AFTER: usize = 36;
    pub(crate) const SITE_RT_BEFORE: usize = 37;
    pub(crate) const SITE_RT_AFTER: usize = 38;
    const READS_ELIDED: usize = 39;
    const SPLIT_BEGINS_KEPT: usize = 40;
    pub(crate) const SITE_WINDOW_MASK: usize = 41;
    const BUFFER_NARROWED: usize = 42;
    const FALLBACK: usize = BUFFER_NARROWED + 1;
    const COPY_GLOBAL: usize = FALLBACK + super::Fallback::Disabled as usize + 1;
    const COPY_NARROWED: usize = COPY_GLOBAL + 1;
    const COPY_SITES: usize = COPY_NARROWED + 1;
    const COUNTERS: usize = COPY_SITES + 8;

    pub(super) fn copy_wait(narrowed: bool, site: super::CopySite) {
        let slot = COPY_SITES + 2 * site as usize + usize::from(narrowed);
        BATCH.with_borrow_mut(|b| b.buffers[slot - BUFFER_NARROWED] += 1);
        let index = if narrowed { COPY_NARROWED } else { COPY_GLOBAL };
        BATCH.with_borrow_mut(|b| b.buffers[index - BUFFER_NARROWED] += 1);
    }

    /// Count title buffer decisions on the recording thread.
    pub(super) fn buffer(reason: Option<super::Fallback>, count: u64) {
        let index = reason.map_or(0, |r| 1 + r as usize);
        BATCH.with_borrow_mut(|b| b.buffers[index] += count);
    }

    static COUNT: [AtomicU64; COUNTERS] = [const { AtomicU64::new(0) }; COUNTERS];
    /// Entries by their four values (all read, kept or not).
    pub(crate) static PAIRS: Mutex<Option<HashMap<Global, u64>>> = Mutex::new(None);
    /// Buffer entries by the object they name.
    pub(crate) static OBJECTS: Mutex<Option<HashMap<usize, u64>>> = Mutex::new(None);

    #[cfg(all(test, feature = "diagnostics"))]
    pub(crate) fn count(c: usize) -> u64 {
        COUNT[c].load(Relaxed)
    }

    pub(crate) fn add(c: usize, n: u64) {
        COUNT[c].fetch_add(n, Relaxed);
    }

    // Publish once per 64 title calls and on thread exit. A reporting
    // interval may lag by at most 63 calls per other recording thread.
    #[derive(Default)]
    struct Batch {
        calls: u32,
        reads: u64,
        split_kept: u64,
        empty: u64,
        buffers: [u64; COUNTERS - BUFFER_NARROWED],
    }

    impl Batch {
        fn flush(&mut self) {
            for (counter, value) in [
                (READS_ELIDED, self.reads),
                (SPLIT_BEGINS_KEPT, self.split_kept),
                (EMPTY_CALLS, self.empty),
            ] {
                if value != 0 {
                    add(counter, value);
                }
            }
            self.calls = 0;
            self.reads = 0;
            for (i, counter) in self.buffers.iter_mut().enumerate() {
                if *counter != 0 {
                    add(BUFFER_NARROWED + i, std::mem::take(counter));
                }
            }
            self.split_kept = 0;
            self.empty = 0;
        }
    }

    impl Drop for Batch {
        fn drop(&mut self) {
            self.flush();
        }
    }

    thread_local! {
        static BATCH: std::cell::RefCell<Batch> = Default::default();
    }

    /// Count skipped reads and calls, and split begins sent through FULL.
    pub(super) fn elisions(reads: u32, split_kept: u32, empty: bool) {
        BATCH.with_borrow_mut(|batch| {
            batch.reads += u64::from(reads);
            batch.split_kept += u64::from(split_kept);
            batch.empty += u64::from(empty);
            batch.calls += 1;
            if batch.calls == 64 {
                batch.flush();
            }
        });
    }

    #[test]
    fn elision_counts_publish_in_batches() {
        BATCH.with_borrow_mut(Batch::flush);
        for _ in 0..63 {
            elisions(2, 1, true);
        }
        BATCH.with_borrow(|b| assert_eq!((b.calls, b.reads, b.split_kept, b.empty), (63, 126, 63, 63)));
        elisions(0, 0, false);
        BATCH.with_borrow(|b| assert_eq!((b.calls, b.reads, b.split_kept, b.empty), (0, 0, 0, 0)));
    }

    /// What the title's barriers said of a texture a command of the
    /// title's uses (`super::used`). The last one in the same list: left the
    /// whole texture in a layout that holds the use; in one that does not;
    /// named a range of its subresources. With none in the list yet, the
    /// last one of the lists submitted before it (`super::submitted`), the
    /// same three. Or no barrier of the title's in a list submitted before
    /// named the texture.
    #[derive(Clone, Copy)]
    pub(crate) enum Moved {
        Stated = 0,
        Other = 1,
        Ranged = 2,
        EarlierStated = 3,
        EarlierOther = 4,
        EarlierRanged = 5,
        Never = 6,
    }
    /// The uses by their place in the code and [`Moved`].
    pub(crate) static MOVED: Mutex<Option<HashMap<(&'static str, u32), [u64; 7]>>> = Mutex::new(None);
    /// Those of [`Moved::Other`] and [`Moved::EarlierOther`] by the
    /// title's layout and the host state the use needs.
    pub(crate) static MOVED_OTHER: Mutex<Option<HashMap<(u32, u32), u64>>> = Mutex::new(None);
    /// The textures a title barrier named in a list submitted so far, each
    /// with the layout the last one left the whole of it in (none: it named
    /// a range), in the order of submission. By the resource object's
    /// address: one made again at an address has what was said of the one
    /// before.
    pub(crate) static NAMED: Mutex<Option<HashMap<usize, Option<u32>>>> = Mutex::new(None);

    /// The barrier lines of the diagnostics report, per frame.
    pub(crate) fn report(frames: f64) {
        BATCH.with_borrow_mut(Batch::flush);
        let c: Vec<f64> = COUNT.iter().map(|a| a.swap(0, Relaxed) as f64 / frames).collect();
        use super::Fallback::*;
        for (i, name) in ["copy_owned", "footprint_upload", "read_back", "copy_into_block"].iter().enumerate() {
            let at = COPY_SITES + 2 * i;
            tracing::debug!("  owned copy waits {name} per frame: targeted {:.2}, global {:.2}", c[at + 1], c[at]);
        }
        tracing::debug!("  owned copy waits per frame: buffer {:.2}, global {:.2}", c[COPY_NARROWED], c[COPY_GLOBAL]);
        let fallback = |r: super::Fallback| c[FALLBACK + r as usize];
        tracing::debug!(
            "  title buffers per frame: buffer_narrowed {:.2}, global_fallback_by_reason unknown {:.2}, split {:.2}, \
             range {:.2}, heapfeed {:.2}, poolheap {:.2}, pieces {:.2}, rebind_creation {:.2}, rebind_taken {:.2}, \
             rebind_bufobj {:.2}, rebind_window {:.2}, rebind_uploaded {:.2}, rebind_span {:.2}, carded {:.2}, merge_conflict {:.2}, scope {:.2}, disabled {:.2}",
            c[BUFFER_NARROWED], fallback(Unknown), fallback(Split), fallback(Range), fallback(Heapfeed),
            fallback(Poolheap), fallback(Pieces), fallback(RebindCreation), fallback(RebindTaken), fallback(RebindBufobj),
            fallback(RebindWindow), fallback(RebindUploaded), fallback(RebindSpan), fallback(Carded), fallback(MergeConflict), fallback(Scope), fallback(Disabled),
        );
        let pairs = PAIRS.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
        let objects = OBJECTS.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
        let mut objects: Vec<(usize, u64)> = objects.into_iter().collect();
        objects.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
        let most = objects.first().map_or_else(
            || "none".to_owned(),
            |&(object, n)| {
                let size = crate::resource::buffer_bytes(object as crate::object::This)
                    .map_or_else(|| "not a title buffer now".to_owned(), |(_, size)| format!("{size:#x} bytes"));
                format!("{:.1} name the most-named object {object:#x} ({size})", n as f64 / frames)
            },
        );
        let others: u64 = objects.iter().skip(1).map(|&(_, n)| n).sum();
        tracing::debug!(
            "  title barriers per frame: {:.1} calls ({:.1} with nothing passed to the host, {:.1} with an entry \
             ordering execute-indirect after it); entries {:.1} buffer, {:.1} texture; of the buffer entries {:.1} \
             kept as global barriers ({:.1} of them given any access, their pair being none a global barrier takes), \
             dropped {:.1} with SyncBefore NONE, {:.1} with SyncAfter NONE and {:.1} covered reads, \
             kept {:.1} split begins as full barriers; of the texture entries {:.1} passed as \
             texture barriers on their host textures and {:.1} not (the host refused the texture; must be 0); {:.1} \
             groups of an unknown type or count and {:.1} entries with a value outside the title's mappings, each \
             made a full barrier; of the buffer entries {most}, {:.1} name {} other objects",
            c[CALLS],
            c[EMPTY_CALLS],
            c[CALLS_ORDERING_INDIRECT],
            c[BUFFER_ENTRIES],
            c[TEXTURE_ENTRIES],
            c[PASSED],
            c[ANY_ACCESS],
            c[DROPPED_BEFORE],
            c[DROPPED_AFTER],
            c[READS_ELIDED],
            c[SPLIT_BEGINS_KEPT],
            c[TEXTURES_PASSED],
            c[TEXTURES_REFUSED],
            c[UNKNOWN_GROUPS],
            c[UNKNOWN_VALUES],
            others as f64 / frames,
            objects.len().saturating_sub(1),
        );
        tracing::debug!(
            "  the layer's own on title textures per frame: {:.1} subresource ranges taken to a copy layout and back at \
             a submission (uploads, the copy back, the capture, the present); at the title's barriers of depth \
             textures with a colour twin, {:.1} twins given what the depth texture holds (entering UNORDERED_ACCESS) \
             and {:.1} depth textures what the twin holds (leaving it), {:.1} not given (a range of a depth texture \
             with a stencil plane; must be 0)",
            c[BRACKETS],
            c[TWINS_IN],
            c[TWINS_OUT],
            c[TWINS_NOT],
        );
        {
            let moved = MOVED.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
            let other = MOVED_OTHER.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
            let mut sites: Vec<((&'static str, u32), [u64; 7])> = moved.into_iter().collect();
            sites.sort_by_key(|(_, n)| std::cmp::Reverse(n.iter().sum::<u64>()));
            let mut all = [0u64; 7];
            for (_, n) in &sites {
                for (a, n) in all.iter_mut().zip(n) {
                    *a += n;
                }
            }
            let per = |n: u64| n as f64 / frames;
            let row = |n: &[u64; 7]| {
                let n: Vec<String> = n.iter().map(|&n| format!("{:.1}", per(n))).collect();
                n.join(" / ")
            };
            let by_site: Vec<String> = sites
                .iter()
                .take(16)
                .map(|((file, line), n)| format!("{}:{line} {}", file.rsplit(['/', '\\']).next().unwrap_or(file), row(n)))
                .collect();
            let mut other: Vec<((u32, u32), u64)> = other.into_iter().collect();
            other.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
            let other: Vec<String> = other
                .iter()
                .take(8)
                .map(|((layout, wanted), n)| {
                    format!("layout {} for state {wanted:#x} {:.1}", super::layout_name(*layout), per(*n))
                })
                .collect();
            tracing::debug!(
                "  uses of title textures by the title's commands per frame (once a list and texture and kind of use), by \
                 what the title's barriers said of the texture (its last one in the same list left the whole texture \
                 in a layout that holds the use / in one that does not / named a range of it / none in the list yet, \
                 and the last one of the lists submitted before it left it in a layout that holds the use / in one \
                 that does not / named a range of it / no title barrier submitted before named it: a texture the \
                 title does not track, in the common layout): {} in all; by the use's place in the code: {}; those \
                 in a layout that does not hold the use (must be none): {}",
                row(&all),
                by_site.join("; "),
                if other.is_empty() { "none".to_owned() } else { other.join(", ") },
            );
        }
        let mut pairs: Vec<(Global, u64)> = pairs.into_iter().collect();
        pairs.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
        let all = pairs.len();
        let top: Vec<String> =
            pairs.iter().take(10).map(|(g, n)| format!("{} {:.1}", g.text(), *n as f64 / frames)).collect();
        tracing::debug!(
            "  title barrier entries per frame by their values, the ten most frequent of {all}: {}",
            top.join(", ")
        );
        tracing::debug!(
            "  indirect executions of the title's own record per frame, by what orders the record: {:.1} unclamped \
             with the record in a UAV range bound earlier in its host list, {:.1} of them with a title barrier \
             ordering execute-indirect after the last such bind and {:.1} with none; {:.1} unclamped with the record \
             bound as a UAV nowhere earlier in its host list (written in another list or not by a shader: the dump's \
             scan places them); {:.1} clamped; {:.1} the first of their host list",
            c[INDIRECT_BOUND_ORDERED] + c[INDIRECT_BOUND_OPEN],
            c[INDIRECT_BOUND_ORDERED],
            c[INDIRECT_BOUND_OPEN],
            c[INDIRECT_ELSEWHERE],
            c[INDIRECT_CLAMPED],
            c[INDIRECT_FIRST],
        );
        tracing::debug!(
            "  commands per frame binding an unordered access view that a command which may store bound earlier in \
             the same host list, with no barrier call between: {:.1} indirect executions, {:.1} draws and dispatches \
             (views: textures by resource, buffers by title range, root views by address and set size, a table \
             entry's first view; views a program picks from the heap by index are not seen)",
            c[UNORDERED_INDIRECT],
            c[UNORDERED_OTHER],
        );
        tracing::debug!(
            "  host barrier calls per frame by site: {:.1} for the title's groups, {:.1} before, {:.1} between and \
             {:.1} after copies on the card, {:.1} before and {:.1} after copies of ray-tracing structures, {:.1} \
             before and {:.1} after ray-tracing batches, {:.1} before the dump's copies, {:.1} for pipeline syncs, \
             {:.1} after a clamp, {:.1} after window visibility, {:.1} before distant window draws; {:.1} of these between \
             two draws of one target set in a host list (an upper bound on the render passes they end); pipeline \
             syncs seen: {:.1} 0x420, {:.1} 0x418",
            c[SITE_TITLE],
            c[SITE_COPY_BEFORE],
            c[SITE_COPY_BETWEEN],
            c[SITE_COPY_AFTER],
            c[SITE_STRUCTURE_COPY_BEFORE],
            c[SITE_STRUCTURE_COPY_AFTER],
            c[SITE_RT_BEFORE],
            c[SITE_RT_AFTER],
            c[SITE_DUMP],
            c[SITE_SYNC],
            c[SITE_CLAMP_AFTER],
            c[SITE_WINDOW_VISIBILITY],
            c[SITE_WINDOW_MASK],
            c[BETWEEN_DRAWS],
            c[SYNC_420],
            c[SYNC_418],
        );
    }
}

#[cfg(test)]
pub(crate) mod scope_hardware_test;

#[cfg(test)]
mod tests {
    use super::*;

    macro_rules! mock_deferred_host_list {
        () => {{
            let (mut list, log) = crate::host::pix_test_support::mock_host_list();
            list.pending_barriers = Pending::with_deferred(true);
            (list, log)
        }};
    }

    fn copy_side(id: usize) -> CopySide {
        CopySide::buffer(id, id as u64 * 16, id as u64 * 32, 16).unwrap()
    }

    #[test]
    fn narrow_buffers_and_copy_batching_default_off() {
        assert!(!narrow_buffers());
        let (list, log) = crate::host::pix_test_support::mock_host_list();
        assert!(!list.pending_barriers.batch_copies());
        for i in [1, 3] {
            assert!(!before_copy(&list, Some([copy_side(i), copy_side(i + 1)])));
            wait(&list, Wait::CopyAfter);
        }
        wait(&list, Wait::WindowVisibility);
        wait(&list, Wait::WindowVisibility);
        let before = || crate::host::pix_test_support::MockListPixOp::Global(Wait::CopyBefore.global());
        let after = || crate::host::pix_test_support::MockListPixOp::Global(Wait::CopyAfter.global());
        let visible = || crate::host::pix_test_support::MockListPixOp::Global(Wait::WindowVisibility.global());
        assert_eq!(*log.ops.lock().unwrap(), [before(), after(), before(), after(), visible(), visible()]);
        list.close();
        log.assert_no_failures();
    }

    #[test]
    fn copy_runs_split_on_raw_war_waw_and_aliases_of_any_earlier_copy() {
        use crate::host::pix_test_support::MockListPixOp::*;
        for hazard in [
            [copy_side(2), copy_side(5)], // RAW
            [copy_side(5), copy_side(1)], // WAR
            [copy_side(5), copy_side(2)], // WAW
            [copy_side(1), copy_side(5)], // repeated source
            [CopySide::buffer(2, 1024, 2048, 8).unwrap(), copy_side(5)], // same resource
            [CopySide::buffer(6, 47, 2048, 8).unwrap(), copy_side(5)], // title overlap
            [copy_side(5), CopySide::buffer(6, 1024, 79, 8).unwrap()], // GPU overlap
        ] {
            let (mut list, log) = crate::host::pix_test_support::mock_host_list();
            list.pending_barriers = Pending::with_copies(false, true);
            assert!(before_copy(&list, Some([copy_side(1), copy_side(2)])));
            assert!(before_copy(&list, Some([copy_side(3), copy_side(4)])));
            assert_eq!(log.ops.lock().unwrap().len(), 1);
            assert!(before_copy(&list, Some(hazard)));
            list.close();
            log.assert_no_failures();
            assert_eq!(*log.ops.lock().unwrap(), [
                Global(Wait::CopyBefore.global()), Global(Wait::CopyAfter.global()),
                Global(Wait::CopyBefore.global()), Global(Wait::CopyAfter.global()), Close,
            ]);
        }
    }

    #[test]
    fn unknown_copy_storage_and_staging_break_the_run_immediately() {
        use crate::host::pix_test_support::MockListPixOp::*;
        assert!(CopySide::buffer(1, 1, 0, 4).is_none());
        assert!(CopySide::buffer(1, u64::MAX, 1, 4).is_none());
        assert!(CopySide::buffer(1, 1, u64::MAX, 4).is_none());
        for sides in [None, Some([copy_side(4), copy_side(4)])] {
            let (mut list, log) = crate::host::pix_test_support::mock_host_list();
            list.pending_barriers = Pending::with_copies(false, true);
            assert!(before_copy(&list, Some([copy_side(1), copy_side(2)])));
            assert!(!before_copy(&list, sides));
            assert_eq!(*log.ops.lock().unwrap(), [
                Global(Wait::CopyBefore.global()), Global(Wait::CopyAfter.global()), Global(Wait::CopyBefore.global()),
            ]);
            wait(&list, Wait::CopyAfter);
            list.close();
            log.assert_no_failures();
            assert_eq!(log.ops.lock().unwrap().len(), 5);
        }
    }

    #[test]
    fn card_constants_uav_requires_the_same_exclusive_shadow() {
        use crate::shadow::{existing_exclusive, install_test_mirror, register, unregister};
        let storage = vec![0u8; 4096];
        let key = storage.as_ptr() as usize;
        let start = key as u64;
        let end = start + storage.len() as u64;
        register(key, start, end - start);
        install_test_mirror(start, key);
        let old = existing_exclusive(start, end).unwrap();
        assert!(eligible_shadow_uav(&old, start, end));
        assert_eq!(narrow_shadow_uav(&old, start, end), narrow_buffers());
        assert!(!eligible_shadow_uav(&old, start, start));
        assert!(!eligible_shadow_uav(&old, end, start));
        install_test_mirror(start, key);
        let current = existing_exclusive(start, end).unwrap();
        assert!(!eligible_shadow_uav(&old, start, end));
        assert!(eligible_shadow_uav(&current, start, end));
        register(key + 256, start + 256, 256);
        assert!(!eligible_shadow_uav(&current, start, end));
        unregister(key + 256, start + 256);
        unregister(key, start);
    }

    #[test]
    fn exclusive_buffer_scope_and_backing_checks() {
        let mut r = BufferRecord {
            sync: [SYNC_COPY, SYNC_COMPUTE_SHADING],
            access: [ACCESS_COPY_DEST, ACCESS_SHADER_RESOURCE],
            resource: 0,
            offset: 0,
            size: u64::MAX,
        };
        assert_eq!(buffer_scope(r), Err(Fallback::Unknown));
        r.resource = 0x10000;
        assert_eq!(buffer_scope(r), Ok(Global { sync: r.sync, access: r.access }));
        assert!(valid_buffer_range(r, 64));
        assert!(valid_buffer_range(BufferRecord { offset: 4, size: 60, ..r }, 64));
        for (offset, size) in [(0, 0), (1, u64::MAX), (4, 61), (u64::MAX, 1)] {
            assert!(!valid_buffer_range(BufferRecord { offset, size, ..r }, 64));
        }
        let committed = check_backing(false, false, false, false, false);
        assert_eq!(committed, Ok(()));
        assert!(uav_backing(committed, false));
        assert!(!uav_backing(committed, true));
        for (index, reason) in [
            Fallback::Heapfeed,
            Fallback::Pieces,
            Fallback::RebindWindow,
            Fallback::Carded,
            Fallback::Poolheap,
        ]
        .into_iter()
        .enumerate()
        {
            let mut cases = [false; 5];
            cases[index] = true;
            let [fed, pieces, dynamic, carded, pooled] = cases;
            let backing = check_backing(fed, pieces, dynamic, carded, pooled);
            assert_eq!(backing, Err(reason));
            assert!(!uav_backing(backing, false));
        }
        let split = windows::Win32::Graphics::Direct3D12::D3D12_BARRIER_SYNC_SPLIT.0 as u32;
        for side in 0..2 {
            let mut half = r;
            half.sync[side] = split;
            assert_eq!(buffer_scope(half), Err(Fallback::Split));
        }
        let all = BufferRecord { sync: [SYNC_ALL | SYNC_COPY; 2], access: [ACCESS_COMMON; 2], ..r };
        assert_eq!(buffer_scope(all).unwrap().sync, [SYNC_ALL; 2]);
        r.access[0] = ACCESS_DEPTH_STENCIL_WRITE;
        assert_eq!(buffer_scope(r), Err(Fallback::Scope));
        r.access[0] = 0x4000_0000;
        assert_eq!(buffer_scope(r), Err(Fallback::Unknown));
    }

    #[test]
    fn buffer_scopes_merge_reads_but_preserve_exclusive_access() {
        let a = Global { sync: [SYNC_ALL, SYNC_COPY], access: [ACCESS_COPY_DEST, ACCESS_COPY_SOURCE] };
        let b = Global { sync: [SYNC_COPY, SYNC_COMPUTE_SHADING], access: [ACCESS_COPY_DEST, ACCESS_SHADER_RESOURCE] };
        assert_eq!(
            merge_scope(a, b),
            Some(Global {
                sync: [SYNC_ALL, SYNC_COPY | SYNC_COMPUTE_SHADING],
                access: [ACCESS_COPY_DEST, ACCESS_COPY_SOURCE | ACCESS_SHADER_RESOURCE],
            })
        );
        for access in [
            1, 2, 4, ACCESS_SHADER_RESOURCE, ACCESS_INDIRECT_ARGUMENT, ACCESS_COPY_SOURCE,
            ACCESS_COPY_DEST, ACCESS_STREAM_OUTPUT, ACCESS_UNORDERED_ACCESS, ACCESS_NO_ACCESS,
        ] {
            assert!(buffer_access(Global { sync: [SYNC_ALL; 2], access: [access; 2] }));
        }
        assert!(!buffer_access(Global { sync: [SYNC_COPY; 2], access: [ACCESS_STREAM_OUTPUT; 2] }));
        for access in [ACCESS_NO_ACCESS, ACCESS_COMMON, ACCESS_STREAM_OUTPUT, ACCESS_UNORDERED_ACCESS] {
            let other = Global { sync: [SYNC_ALL; 2], access: [access, ACCESS_COPY_SOURCE] };
            assert!(buffer_access(other));
            if access == ACCESS_NO_ACCESS {
                assert_eq!(merge_scope(a, other), None);
            } else {
                assert_eq!(merge_scope(a, other).unwrap().access, [ACCESS_COMMON, ACCESS_COPY_SOURCE]);
            }
        }
        assert!(!buffer_access(Global { sync: [SYNC_NONE, SYNC_ALL], access: [ACCESS_NO_ACCESS, ACCESS_COPY_DEST] }));
    }

    #[test]
    fn copy_directions_are_separate_and_self_copy_changes_direction_once() {
        let (src, dst) = copy_scopes(Wait::CopyBefore, false).unwrap();
        assert_eq!(src.access, [ACCESS_COMMON, ACCESS_COPY_SOURCE]);
        assert_eq!(dst.unwrap().access, [ACCESS_COMMON, ACCESS_COPY_DEST]);
        assert_eq!(copy_scopes(Wait::CopyBefore, true), Some((src, None)));
        assert_eq!(copy_scopes(Wait::CopyBetween, true), Some((Wait::CopyBetween.global(), None)));
        let (src, dst) = copy_scopes(Wait::CopyAfter, false).unwrap();
        assert_eq!(src.access, [ACCESS_COPY_SOURCE, ACCESS_COMMON]);
        assert_eq!(dst.unwrap().access, [ACCESS_COPY_DEST, ACCESS_COMMON]);
        assert_eq!(copy_scopes(Wait::CopyAfter, true), Some((dst.unwrap(), None)));
        assert_eq!(slab_policy(true, false), Err(Fallback::Disabled));
        assert_eq!(slab_policy(false, false), Ok(()));
        assert_eq!(slab_policy(true, true), Ok(()));
    }

    #[test]
    fn rt_post_scopes_match_the_queue() {
        for (compute, shading) in [(true, SYNC_COMPUTE_SHADING), (false, SYNC_ALL_SHADING)] {
            let g = rt_post_global(compute);
            assert_eq!(g.sync[0], SYNC_BUILD_RTAS | SYNC_COPY_RTAS | SYNC_COMPUTE_SHADING);
            assert_eq!(g.sync[1], shading | SYNC_BUILD_RTAS | SYNC_COPY_RTAS | SYNC_COPY);
            assert_eq!(g.access[0], ACCESS_RTAS_WRITE | ACCESS_UNORDERED_ACCESS);
            assert_eq!(
                g.access[1],
                ACCESS_RTAS_READ | ACCESS_RTAS_WRITE | ACCESS_SHADER_RESOURCE | ACCESS_UNORDERED_ACCESS | ACCESS_COPY_SOURCE
            );
        }
    }

    #[cfg(feature = "diagnostics")]
    #[test]
    fn only_deep_checks_collect_marks_and_submission_drains_uses() {
        let enabled = xiaohu_core::switch::on("XIAOHU_DIAG_CHECKS");
        let (list, _log) = crate::host::pix_test_support::mock_host_list();
        let mut batch = Read::default();
        batch.told.push((11, 0));
        batch.ranged_named.push(12);
        stated(&list, &batch);
        used(&list, 13, 0, std::panic::Location::caller());
        recorded(&list, stats::SITE_TITLE);
        other_barrier(&list);
        title_ordered_indirect(&list);
        drawn(&list, 42);
        assert_eq!(epochs(&list), enabled.then_some((2, 1)));
        {
            let marks = list.barrier_marks();
            assert_eq!(marks.stated.len(), if enabled { 2 } else { 0 });
            assert_eq!(marks.pending.len(), usize::from(enabled));
            assert_eq!(marks.targets, if enabled { 42 } else { 0 });
        }
        submitted(&list);
        assert!(list.barrier_marks().pending.is_empty());
    }

    #[test]
    fn rt_fast_barrier_globals_are_spec_valid_and_omit_graphics_stages() {
        use crate::host::pix_test_support::MockListPixOp::*;

        let overlap = rt_build_overlap_global();
        assert_eq!(overlap.sync, [SYNC_BUILD_RTAS, SYNC_BUILD_RTAS]);
        assert!(dirty_stages::valid_sync_access(overlap.sync[0], overlap.access[0]));
        assert!(dirty_stages::valid_sync_access(overlap.sync[1], overlap.access[1]));
        assert!(overlap.global_takes());
        assert_eq!(overlap.sync[0] & (SYNC_ALL_SHADING | SYNC_COMPUTE_SHADING | SYNC_RENDER_TARGET), 0);
        assert_eq!(overlap.sync[1] & (SYNC_ALL_SHADING | SYNC_COMPUTE_SHADING | SYNC_RENDER_TARGET), 0);

        for has_compute in [false, true] {
            let post = rt_post_compute_global(has_compute);
            assert!(dirty_stages::valid_sync_access(post.sync[0], post.access[0]));
            assert!(dirty_stages::valid_sync_access(post.sync[1], post.access[1]));
            assert!(post.global_takes());
            assert_eq!(post.sync[0] & SYNC_COMPUTE_SHADING != 0, has_compute);
            assert_ne!(post.sync[0] & SYNC_BUILD_RTAS, 0);
            // Must not stall pixel/vertex/ROP stages while covering compute/RTAS/copy/postbuild.
            assert_eq!(post.sync[1] & (SYNC_ALL_SHADING | SYNC_PIXEL_SHADING | SYNC_RENDER_TARGET | SYNC_DEPTH_STENCIL), 0);
            assert_ne!(post.sync[1] & SYNC_COMPUTE_SHADING, 0);
            assert_ne!(post.sync[1] & SYNC_BUILD_RTAS, 0);
            assert_ne!(post.sync[1] & SYNC_COPY_RTAS, 0);
            assert_ne!(post.sync[1] & SYNC_COPY, 0);
            assert_ne!(post.sync[1] & SYNC_EMIT_RTAS_POSTBUILD, 0);
        }

        let (list, log) = crate::host::pix_test_support::mock_host_list();
        rt_build_overlap(&list);
        rt_post_compute(&list, false);
        rt_post_compute(&list, true);
        log.assert_no_failures();
        assert_eq!(
            log.ops.lock().unwrap().as_slice(),
            &[
                Global(rt_build_overlap_global()),
                Global(rt_post_compute_global(false)),
                Global(rt_post_compute_global(true)),
            ]
        );
    }

    #[test]
    fn default_off_deferred_rt_hooks_are_no_ops() {
        use crate::host::pix_test_support::MockListPixOp::*;
        let (list, log) = crate::host::pix_test_support::mock_host_list();
        assert!(!list.pending_barriers.is_enabled());

        begin_rt(&list, false, [(10, 20)].into_iter());
        flush(&list);
        begin_rt(&list, true, [(30, 40)].into_iter());
        list.pending_barriers.clear();
        list.close();
        log.assert_no_failures();

        let ops = log.ops.lock().unwrap();
        assert_eq!(ops.as_slice(), &[Close]);
        assert!(!list.pending_barriers.active.load(std::sync::atomic::Ordering::Relaxed));
    }

    #[test]
    fn deferred_rt_orders_ranges_levels_and_close() {
        use crate::host::pix_test_support::MockListPixOp::*;
        let (list, log) = mock_deferred_host_list!();
        let post = Global(rt_post_global(false));
        begin_rt(&list, false, [(10, 20), (100, 110)].into_iter());
        begin_rt(&list, false, [(20, 30)].into_iter());
        assert_eq!(log.ops.lock().unwrap().len(), 1);
        begin_rt(&list, false, [(105, 106)].into_iter());
        assert_eq!(log.ops.lock().unwrap()[1], post);
        begin_rt(&list, true, [(40, 50)].into_iter());
        assert_eq!(log.ops.lock().unwrap()[3], post);
        list.close();
        log.assert_no_failures();
        assert_eq!(&log.ops.lock().unwrap()[5..], &[post, Close]);
    }

    #[test]
    fn deferred_rt_flushes_before_exceeding_the_range_limit() {
        use crate::host::pix_test_support::MockListPixOp::*;
        let limit = MAX_RT_RANGES as u64;
        // A two-range copy must not straddle the limit either.
        for used in [limit, limit - 1] {
            let (list, log) = mock_deferred_host_list!();
            for i in 0..used {
                begin_rt(&list, false, [(i, i + 1)].into_iter());
            }
            assert_eq!(log.ops.lock().unwrap().len(), 1);
            let incoming: Vec<_> = (used..=limit).map(|i| (i, i + 1)).collect();
            begin_rt(&list, false, incoming.iter().copied());
            assert_eq!(list.pending_barriers.lock().ranges, incoming);
            list.close();
            log.assert_no_failures();
            let ops = log.ops.lock().unwrap();
            let post = Global(rt_post_global(false));
            assert_eq!(ops.len(), 5);
            assert_eq!(ops[1], post);
            assert_eq!(ops[2], ops[0]);
            assert_eq!(ops[3], post);
            assert_eq!(ops[4], Close);
        }
    }

    #[test]
    fn oversized_rt_run_cannot_share_even_if_only_its_tail_overlaps() {
        use crate::host::pix_test_support::MockListPixOp::*;
        let (list, log) = mock_deferred_host_list!();
        let limit = MAX_RT_RANGES as u64;
        let tail = [(limit, limit + 1)];
        begin_rt(&list, false, tail.into_iter());
        begin_rt(&list, false, (0..=limit).map(|i| (i, i + 1)));
        assert!(list.pending_barriers.lock().ranges.len() <= MAX_RT_RANGES);
        begin_rt(&list, false, tail.into_iter());
        list.close();
        log.assert_no_failures();
        let ops = log.ops.lock().unwrap();
        let post = Global(rt_post_global(false));
        assert_eq!(ops.len(), 7);
        assert_eq!(ops[1], post);
        assert_eq!(ops[3], post);
        assert_eq!(ops[5], post);
        assert_eq!(ops[6], Close);
    }

    #[test]
    fn copy_source_tail_and_positions_pool_each_force_rt_ordering() {
        use crate::host::pix_test_support::MockListPixOp;
        // The compacted destination is smaller than the source. Both
        // positions ranges must remain tracked across a disjoint copy.
        for incoming in [(190, 210), (300, 310), (410, 420), (510, 520)] {
            let (mut list, log) = mock_deferred_host_list!();
            list.compute_list = true;
            begin_rt(&list, false, [(100, 200), (300, 320), (400, 420), (500, 520)].into_iter());
            begin_rt(&list, false, [(1, 10)].into_iter());
            begin_rt(&list, false, [incoming].into_iter());
            list.close();
            let ops = log.ops.lock().unwrap();
            assert_eq!(ops.len(), 5);
            assert_eq!(ops[1], MockListPixOp::Global(rt_post_global(true)));
            assert_eq!(ops[3], ops[1]);
            assert_eq!(ops[4], MockListPixOp::Close);
        }
    }

    #[test]
    fn deferred_rt_precedes_draw_dispatch_and_intervening_barriers_once() {
        use crate::host::pix_test_support::MockListPixOp;
        for consumer in [flush, sync_wait] {
            let (list, log) = mock_deferred_host_list!();
            begin_rt(&list, true, [(10, 20)].into_iter());
            consumer(&list);
            assert_eq!(log.ops.lock().unwrap()[1], MockListPixOp::Global(rt_post_global(false)));
            let n = log.ops.lock().unwrap().len();
            flush(&list);
            assert_eq!(log.ops.lock().unwrap().len(), n);
            log.assert_no_failures();
        }
    }

    fn texture_record_for_parts(resource: usize, layout: [u32; 2]) -> TextureRecord {
        TextureRecord {
            sync: [SYNC_ALL; 2],
            access: [ACCESS_COMMON; 2],
            layout,
            resource,
            sub: WHOLE,
            flags: 0,
            _pad: 0,
        }
    }

    /// Groups of the most barriers each is read for, up to the most groups.
    #[test]
    fn a_call_of_the_most_barriers_is_recorded_in_parts_that_each_fit_a_list() {
        use crate::host::pix_test_support::MockListPixOp;
        let (limit, most, _) = crate::list::TEST_LIMITS;
        let buffer_records = vec![
            BufferRecord {
                sync: [SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
                resource: 0, offset: 0, size: u64::MAX,
            };
            MOST_RECORDS as usize
        ];
        // (No resource: read and refused, so that no device is needed.)
        let texture_records = vec![texture_record_for_parts(0, [LAYOUT_COMMON; 2]); MOST_RECORDS as usize];
        let buffers = Group { kind: GROUP_BUFFER, count: MOST_RECORDS, records: buffer_records.as_ptr().cast() };
        let textures = Group { kind: GROUP_TEXTURE, count: MOST_RECORDS, records: texture_records.as_ptr().cast() };
        for (groups, texture_groups) in [
            (vec![buffers], 0),
            (vec![textures], 1),
            (vec![buffers, textures], 1),
            (vec![textures; MOST_GROUPS as usize], MOST_GROUPS),
        ] {
            let count = groups.len() as u32;
            let groups = groups.as_ptr().cast();
            assert_eq!(records_in(count, groups), count * MOST_RECORDS);
            let (list, log) = crate::host::pix_test_support::mock_host_list();
            let mut parts = Vec::new();
            title_groups_in_parts(count, groups, most, |units| {
                parts.push(units);
                Some(&list)
            });
            assert_eq!(parts[0], 1, "the full barrier");
            assert_eq!(parts[1..].iter().sum::<u32>(), texture_groups * MOST_RECORDS, "each texture charged");
            assert!(parts.iter().all(|&units| units <= most));
            // Also behind a list that has room for no more.
            let lists = crate::list::lists_of(limit - 1, parts);
            assert!(lists.iter().all(|&units| units < limit), "{lists:?}");
            list.close();
            log.assert_no_failures();
            assert_eq!(*log.ops.lock().unwrap(), [MockListPixOp::Global(FULL), MockListPixOp::Close]);
        }
    }

    #[test]
    fn a_call_in_parts_lets_textures_go_first_and_keeps_each_ones_order() {
        const READ: u32 = LAYOUT_SHADER_RESOURCE;
        let one = [
            texture_record_for_parts(1, [LAYOUT_UNDEFINED, READ]),
            texture_record_for_parts(2, [READ, LAYOUT_UNDEFINED]),
            // Taken into use by the call and let go again: stays behind its first entry.
            texture_record_for_parts(1, [READ, LAYOUT_UNDEFINED]),
        ];
        // Let go and taken into use again.
        let two = [
            texture_record_for_parts(3, [READ, LAYOUT_UNDEFINED]),
            texture_record_for_parts(3, [LAYOUT_UNDEFINED, READ]),
        ];
        let group = |records: &[TextureRecord]| Group {
            kind: GROUP_TEXTURE,
            count: records.len() as u32,
            records: records.as_ptr().cast(),
        };
        let unread = Group { kind: GROUP_TEXTURE, count: MOST_RECORDS + 1, records: one.as_ptr().cast() };
        let groups = [group(&one), unread, group(&two)];
        let order: Vec<_> = textures_in(3, groups.as_ptr().cast())
            .iter()
            .map(|r| (r.resource, r.layout[1] == LAYOUT_UNDEFINED))
            .collect();
        assert_eq!(order, [(2, true), (3, true), (1, false), (1, true), (3, false)]);
        assert!(textures_in(1, std::ptr::null()).is_empty());
        assert!(textures_in(MOST_GROUPS + 1, groups.as_ptr().cast()).is_empty());
    }

    #[test]
    fn title_groups_flushes_pending_rt_and_emits_immediately() {
        use crate::host::pix_test_support::MockListPixOp;
        let (list, log) = mock_deferred_host_list!();
        let buffer = BufferRecord {
            sync: [SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING | SYNC_COPY],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE],
            resource: 0, offset: 0, size: u64::MAX,
        };
        let group = Group { kind: GROUP_BUFFER, count: 1, records: std::ptr::from_ref(&buffer).cast() };
        begin_rt(&list, false, [(10, 20)].into_iter());
        assert_eq!(log.ops.lock().unwrap().len(), 1);
        title_groups(&list, 1, std::ptr::from_ref(&group).cast());
        list.close();
        log.assert_no_failures();
        let ops = log.ops.lock().unwrap();
        assert_eq!(ops.len(), 4);
        assert_eq!(ops[1], MockListPixOp::Global(rt_post_global(false)));
        assert_eq!(ops[2], MockListPixOp::Global(Global { sync: buffer.sync, access: buffer.access }));
        assert_eq!(ops[3], MockListPixOp::Close);
    }

    #[test]
    fn pending_clear_discards_unemitted_rt_batch() {
        use crate::host::pix_test_support::MockListPixOp;
        let (list, log) = mock_deferred_host_list!();
        begin_rt(&list, false, [(10, 20)].into_iter());
        assert_eq!(log.ops.lock().unwrap().len(), 1);
        list.pending_barriers.clear();
        flush(&list);
        list.close();
        log.assert_no_failures();
        assert_eq!(log.ops.lock().unwrap().last(), Some(&MockListPixOp::Close));
        assert_eq!(log.ops.lock().unwrap().len(), 2);
    }

    #[test]
    fn depth_ranges_visit_only_covered_mips_slices_and_planes() {
        let indices = |sub| {
            let mut out = Vec::new();
            for_subresources([3, 2, 2], sub, |i| out.push(i));
            out
        };
        assert_eq!(indices(WHOLE), (0..12).collect::<Vec<_>>());
        assert_eq!(indices([8, 0, 0, 0, 0, 0]), [8]);
        assert_eq!(indices([1, u32::MAX, 1, 1, 0, 2]), [4, 5, 10, 11]);
        assert_eq!(indices([0, 1, 0, 2, 1, 1]), [6, 9]);
        assert!(indices([12, 0, 0, 0, 0, 0]).is_empty());
    }

    #[test]
    fn depth_shader_reads_bridge_only_distinct_generic_layouts_per_plane() {
        let copy = crate::resource::copyback_tests::host_texture();
        let direct = made_in(state_layout(0x20 | 0x80), false);
        let shader = made_in(state_layout(0x80), false);
        assert_eq!((direct, shader), (LAYOUT_DIRECT_GENERIC_READ, LAYOUT_GENERIC_READ));
        for (index, (from, to)) in [(0, (direct, shader)), (1, (shader, direct))] {
            let b = read_bridge(&copy.texture, index, from, to, (SYNC_NONE, ACCESS_NO_ACCESS)).expect("distinct read layouts");
            assert_eq!(b.layout, [from, to]);
            assert_eq!(b.sub, [index, 0, 0, 0, 0, 0]);
            assert_eq!(b.sync, [SYNC_ALL; 2]);
            assert_eq!(b.access, [ACCESS_COMMON; 2]);
            let narrow = (SYNC_COMPUTE_SHADING | SYNC_COPY, ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE);
            let b = read_bridge(&copy.texture, index, from, to, narrow).unwrap();
            assert_eq!((b.sync[1], b.access[1]), narrow);
            assert!(read_bridge(&copy.texture, index, from, from, (SYNC_NONE, ACCESS_NO_ACCESS)).is_none());
            assert!(read_bridge(&copy.texture, index, LAYOUT_UNDEFINED, to, (SYNC_NONE, ACCESS_NO_ACCESS)).is_none());
        }
    }

    #[test]
    fn stated_batch_keeps_copy_indices_and_last_layout_in_recorded_order() {
        let (list, _) = crate::host::pix_test_support::mock_host_list();
        let copies = [crate::resource::copyback_tests::host_texture(), crate::resource::copyback_tests::host_texture()];
        let mut textures = [ranged(2, WHOLE, 0, 8, 0), ranged(1, WHOLE, 0, 3, 0), tex(2, 0, 8, 7, 0)];
        let says = [(1, true, false), (0, true, true), (1, false, true)];
        list.stated_batch(&copies, &mut textures, &says, &mut Vec::new());
        assert_eq!(list.layout_now(&copies[0]), Some(3));
        assert_eq!(list.layout_now(&copies[1]), Some(7));
        assert_eq!(copies[1].layout_of(0), Some(0), "submission has not run yet");
        assert_eq!(list.alias_write_epoch(&copies[0], &copies[1]).1, 1);
    }

    fn buffer(sync: [u32; 2], access: [u32; 2]) -> BufferRecord {
        BufferRecord { sync, access, resource: 0x1000, offset: 0, size: u64::MAX }
    }

    fn buffers(entries: &[BufferRecord]) -> Group {
        Group { kind: GROUP_BUFFER, count: entries.len() as u32, records: entries.as_ptr().cast() }
    }

    #[test]
    fn pure_reads_after_full_skip_the_entire_barrier_call() {
        use crate::host::pix_test_support::{MockListPixOp::Global as MockGlobal, mock_host_list};
        let (list, log) = mock_host_list();
        let reads = [
            buffer([SYNC_COMPUTE_SHADING, 0x8], [ACCESS_SHADER_RESOURCE, 0x2]),
            buffer([0x8, SYNC_COPY], [0x1, ACCESS_COPY_SOURCE]),
            buffer([0x4, 0x10], [0x4, ACCESS_SHADER_RESOURCE]),
            buffer([0x8, 0x8], [0x1 | 0x2, 0x2 | ACCESS_SHADER_RESOURCE]),
        ];
        let groups = [buffers(&reads[..2]), buffers(&reads[2..])];
        let submit = || title_groups(&list, 2, groups.as_ptr().cast());
        // An earlier list could have made a write visible to only the first reader.
        assert!(!submit().any);
        sync_wait(&list);
        assert!(!submit().any);
        assert!(!submit().any);
        log.assert_no_failures();
        let ops = log.ops.lock().unwrap();
        assert_eq!(ops.len(), 5, "{ops:?}");
        assert!(ops[..4].iter().all(|op| matches!(op, MockGlobal(g) if *g != FULL)), "{ops:?}");
        assert_eq!(ops[4], MockGlobal(FULL));
    }

    #[test]
    fn buffer_writes_unknowns_and_split_halves_still_order_after_full() {
        use crate::host::pix_test_support::{MockListPixOp::Global as MockGlobal, mock_host_list};
        let (list, log) = mock_host_list();
        let check = |entry| {
            let entries = [entry];
            let group = buffers(&entries);
            sync_wait(&list);
            title_groups(&list, 1, std::ptr::from_ref(&group).cast());
            let ops = std::mem::take(&mut *log.ops.lock().unwrap());
            assert!(matches!(ops.as_slice(), [MockGlobal(full), MockGlobal(_)] if *full == FULL), "{:?}: {ops:?}", entries[0].access);
        };
        let access_rtas_write =
            windows::Win32::Graphics::Direct3D12::D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE.0 as u32;
        for access in [
            ACCESS_COMMON, ACCESS_NO_ACCESS, ACCESS_UNORDERED_ACCESS, ACCESS_COPY_DEST,
            ACCESS_RENDER_TARGET, ACCESS_DEPTH_STENCIL_WRITE, access_rtas_write, 0x100, 0x1000,
            ACCESS_SHADER_RESOURCE | ACCESS_UNORDERED_ACCESS, 0x4000_0000,
        ] {
            for pair in [[access, ACCESS_SHADER_RESOURCE], [ACCESS_SHADER_RESOURCE, access], [access, access]] {
                check(buffer([SYNC_ALL; 2], pair));
            }
        }
        let split = windows::Win32::Graphics::Direct3D12::D3D12_BARRIER_SYNC_SPLIT.0 as u32;
        for sync in [[SYNC_COPY, split], [split, SYNC_COMPUTE_SHADING], [0x4000, 0x100000]] {
            check(buffer(sync, [ACCESS_COPY_SOURCE, ACCESS_SHADER_RESOURCE]));
        }
        check(buffer([SYNC_COPY, SYNC_EXECUTE_INDIRECT], [ACCESS_COPY_SOURCE, ACCESS_INDIRECT_ARGUMENT]));
        log.assert_no_failures();
    }

    #[test]
    fn a_write_between_reads_and_full_ends_coverage() {
        let mut batch = Read::default();
        let entries = [
            buffer([0x8, SYNC_COPY], [0x1, ACCESS_COPY_SOURCE]),
            buffer([SYNC_COPY, SYNC_COMPUTE_SHADING], [ACCESS_COPY_DEST, ACCESS_SHADER_RESOURCE]),
        ];
        let group = buffers(&entries);
        read(1, std::ptr::from_ref(&group).cast(), &mut batch, true);
        assert_eq!(batch.kept, [Global { sync: entries[1].sync, access: entries[1].access }]);
        let (list, log) = crate::host::pix_test_support::mock_host_list();
        sync_wait(&list);
        title_groups(&list, 1, std::ptr::from_ref(&group).cast());
        let next = [buffer([SYNC_COMPUTE_SHADING, 0x8], [ACCESS_SHADER_RESOURCE, 0x2])];
        title_groups(&list, 1, std::ptr::from_ref(&buffers(&next)).cast());
        log.assert_no_failures();
        assert_eq!(log.ops.lock().unwrap().len(), 3);
    }

    #[test]
    fn keep_indirect_reads_preserves_cp_read_barriers_after_full_on_both_paths() {
        let cp_targets = [
            // Indirect argument targets (even without SYNC_EXECUTE_INDIRECT, or sync-only).
            buffer([SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT], [ACCESS_SHADER_RESOURCE, ACCESS_INDIRECT_ARGUMENT]),
            buffer([SYNC_COMPUTE_SHADING, SYNC_ALL], [ACCESS_SHADER_RESOURCE, ACCESS_INDIRECT_ARGUMENT]),
            buffer([SYNC_COMPUTE_SHADING, 0x8], [ACCESS_SHADER_RESOURCE, ACCESS_INDIRECT_ARGUMENT]),
            buffer([SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT], [ACCESS_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE]),
            // Index buffer targets.
            buffer([SYNC_COMPUTE_SHADING, SYNC_INDEX_INPUT], [ACCESS_SHADER_RESOURCE, ACCESS_INDEX_BUFFER]),
            buffer([SYNC_COMPUTE_SHADING, SYNC_ALL], [ACCESS_SHADER_RESOURCE, ACCESS_INDEX_BUFFER]),
            buffer([SYNC_COMPUTE_SHADING, SYNC_INDEX_INPUT], [ACCESS_SHADER_RESOURCE, 0x1]),
            // Copy source targets.
            buffer([0x8, SYNC_COPY], [0x1, ACCESS_COPY_SOURCE]),
            buffer([SYNC_COMPUTE_SHADING, SYNC_ALL], [ACCESS_SHADER_RESOURCE, ACCESS_COPY_SOURCE]),
            buffer([SYNC_COMPUTE_SHADING, SYNC_COPY], [ACCESS_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE]),
        ];
        for entry in cp_targets {
            let g = Global { sync: entry.sync, access: entry.access };
            assert!(g.targets_cp_read(), "expected targets_cp_read for {g:?}");
            assert!(!g.buffer_reads_for(true), "keep_cp_reads=true must not elide {g:?}");

            let entries = [entry];
            let group = buffers(&entries);
            let mut old = Read::default();
            let mut fast = Read::default();
            read_with(1, std::ptr::from_ref(&group).cast(), &mut old, true, true);
            old.normalize_globals();
            read_fused_with(1, std::ptr::from_ref(&group).cast(), &mut fast, false, true, true);
            assert_eq!(old.kept.len(), 1, "read_with(keep=true) dropped {g:?}");
            assert_eq!(fast.kept, old.kept, "read_fused_with diverged from read_with for {g:?}");
        }

        // Pure shader-to-shader reads (and reverse CP -> shader reads) are still elided after FULL.
        let shader_targets = [
            buffer([SYNC_COMPUTE_SHADING, 0x8], [ACCESS_SHADER_RESOURCE, 0x2]),
            buffer([SYNC_INDEX_INPUT, SYNC_PIXEL_SHADING], [ACCESS_INDEX_BUFFER, ACCESS_SHADER_RESOURCE]),
            buffer([SYNC_COPY, SYNC_COMPUTE_SHADING], [ACCESS_COPY_SOURCE, ACCESS_SHADER_RESOURCE]),
            buffer([0x8, 0x8], [0x1 | 0x2, 0x2 | ACCESS_SHADER_RESOURCE]),
        ];
        for entry in shader_targets {
            let g = Global { sync: entry.sync, access: entry.access };
            assert!(!g.targets_cp_read(), "shader read should not be flagged as CP read: {g:?}");
            assert!(g.buffer_reads_for(true), "shader read should still elide after FULL: {g:?}");

            let entries = [entry];
            let group = buffers(&entries);
            let mut old = Read::default();
            let mut fast = Read::default();
            read_with(1, std::ptr::from_ref(&group).cast(), &mut old, true, true);
            read_fused_with(1, std::ptr::from_ref(&group).cast(), &mut fast, false, true, true);
            assert!(old.kept.is_empty(), "shader read should elide: {g:?}");
            assert!(fast.kept.is_empty(), "fused shader read should elide: {g:?}");
        }

        // With keep_cp_reads=false (NVIDIA default), index/copy-source pure reads remain elided.
        for entry in [
            buffer([0x8, SYNC_COPY], [0x1, ACCESS_COPY_SOURCE]),
            buffer([SYNC_COMPUTE_SHADING, SYNC_INDEX_INPUT], [ACCESS_SHADER_RESOURCE, ACCESS_INDEX_BUFFER]),
        ] {
            let entries = [entry];
            let group = buffers(&entries);
            let mut old = Read::default();
            let mut fast = Read::default();
            read_with(1, std::ptr::from_ref(&group).cast(), &mut old, true, false);
            read_fused_with(1, std::ptr::from_ref(&group).cast(), &mut fast, false, true, false);
            assert!(old.kept.is_empty());
            assert!(fast.kept.is_empty());
        }
    }

    #[test]
    fn read_fused_matches_read_on_mixed_buffer_and_texture_group_after_full() {
        let buf = [buffer([SYNC_COMPUTE_SHADING, 0x8], [ACCESS_SHADER_RESOURCE, 0x2])];
        let tex_rec = [TextureRecord {
            sync: [SYNC_ALL, SYNC_ALL],
            access: [ACCESS_COMMON, ACCESS_COMMON],
            layout: [LAYOUT_COMMON, LAYOUT_SHADER_RESOURCE],
            resource: 0,
            sub: WHOLE,
            flags: 0,
            _pad: 0,
        }];
        let groups = [
            buffers(&buf),
            Group { kind: GROUP_TEXTURE, count: 1, records: tex_rec.as_ptr().cast() },
        ];
        let mut old = Read::default();
        let mut fast = Read::default();
        read_with(2, groups.as_ptr().cast(), &mut old, true, false);
        old.normalize_globals();
        read_fused_with(2, groups.as_ptr().cast(), &mut fast, false, true, false);
        assert_eq!(old.kept.len(), 1, "mixed batch must not elide buffer reads after FULL");
        assert_eq!(fast.kept, old.kept, "read_fused must match read on mixed batches");
    }

    #[test]
    fn keep_indirect_reads_prevents_coalesce_subsumption_of_cp_reads() {
        let indirect = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT | SYNC_COMPUTE_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT | ACCESS_SHADER_RESOURCE],
        };
        let index = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_INDEX_INPUT],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDEX_BUFFER],
        };
        let copy_src = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_COPY],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_COPY_SOURCE],
        };
        let shader_only = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        };

        for cp in [indirect, index, copy_src] {
            // Forward [FULL, cp, shader_only] and reverse [cp, shader_only, FULL].
            let mut off = Read { kept: vec![FULL, cp, shader_only], ..Default::default() };
            off.coalesce_globals_for(false);
            assert_eq!(off.kept, vec![FULL], "keep=false should let FULL subsume {cp:?}");

            let mut on_fwd = Read { kept: vec![FULL, cp, shader_only], ..Default::default() };
            on_fwd.coalesce_globals_for(true);
            assert_eq!(on_fwd.kept, vec![FULL, cp], "keep=true must keep {cp:?} alongside FULL (fwd)");

            let mut on_rev = Read { kept: vec![cp, shader_only, FULL], ..Default::default() };
            on_rev.coalesce_globals_for(true);
            assert_eq!(on_rev.kept, vec![cp, FULL], "keep=true must keep {cp:?} alongside FULL (rev)");

            // Exact duplicates of the same CP barrier still deduplicate cleanly.
            let mut dup = Read { kept: vec![cp, cp], ..Default::default() };
            dup.coalesce_globals_for(true);
            assert_eq!(dup.kept, vec![cp], "exact duplicate CP barrier should still deduplicate");
        }
    }

    #[test]
    fn texture_layout_changes_and_discards_reach_the_list_but_empty_groups_do_not() {
        use crate::host::pix_test_support::{MockListPixOp::{Barrier, Global as MockGlobal}, mock_host_list};
        let (list, log) = mock_host_list();
        let mut change = tex(0x1000, 0, LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0);
        change.sync = [SYNC_COMPUTE_SHADING, SYNC_COPY];
        change.access = [ACCESS_SHADER_RESOURCE, ACCESS_COPY_SOURCE];
        let discard = tex(0x2000, 0, LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET, 1);
        // The mock counts groups without dereferencing their resource pointers.
        record(&list.list7, &[], &[]);
        record(&list.list7, &[], &[change]);
        record(&list.list7, &[FULL], &[discard]);
        log.assert_no_failures();
        assert_eq!(*log.ops.lock().unwrap(), [Barrier(1), MockGlobal(FULL), Barrier(1)]);
    }

    #[test]
    fn empty_barrier_batch_with_twin_pass_clears_full_adjacency() {
        assert!(after_full_state(true, &[], false, []));
        assert!(!after_full_state(false, &[], false, []));
        assert!(!after_full_state(true, &[], false, [false]));
        assert!(!after_full_state(true, &[], false, [true]));
        assert!(!after_full_state(true, &[], false, [false, true]));
    }

    #[test]
    fn full_barrier_with_trailing_twin_in_clears_adjacency_while_preceding_twin_out_keeps_it() {
        assert!(after_full_state(false, &[FULL], false, []));
        assert!(after_full_state(false, &[FULL], false, [false]));
        assert!(!after_full_state(false, &[FULL], false, [true]));
        assert!(!after_full_state(true, &[FULL], false, [false, true]));
        assert!(!after_full_state(true, &[FULL], true, []));
        let non_full = Global { sync: [SYNC_COPY, SYNC_COMPUTE_SHADING], access: [ACCESS_COPY_DEST, ACCESS_SHADER_RESOURCE] };
        assert!(!after_full_state(true, &[non_full], false, [false]));
    }

    /// A barrier covers each named subresource once, whether it selects
    /// all, one by index, or a range of mips and slices of an array.
    #[test]
    fn each_subresource_of_a_range_is_cleared_once() {
        let pairs = |(m, s): (std::ops::Range<u32>, std::ops::Range<u32>)| {
            m.flat_map(move |mip| s.clone().map(move |slice| (mip, slice))).collect::<Vec<_>>()
        };
        let all = pairs(clear_ranges(4, 3, [ALL_SUBRESOURCES, 0, 0, 0, 0, 0]));
        assert_eq!(all.len(), 12);
        let mut unique = all.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), 12, "a subresource cleared twice: {all:?}");
        // Subresource 5 of 4 mips: mip 1 of slice 1.
        assert_eq!(pairs(clear_ranges(4, 3, [5, 0, 0, 0, 0, 0])), [(1, 1)]);
        // Mips 1-2 of slices 0-2, and a range cut to the texture's.
        assert_eq!(pairs(clear_ranges(4, 3, [1, 2, 0, 3, 0, 0])), [(1, 0), (1, 1), (1, 2), (2, 0), (2, 1), (2, 2)]);
        assert_eq!(pairs(clear_ranges(4, 3, [3, 5, 2, 9, 0, 0])), [(3, 2)]);
    }

    #[test]
    fn array_clear_views_cover_the_selected_slices_of_one_mip() {
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;
        for dimension in [D3D12_RESOURCE_DIMENSION_TEXTURE1D, D3D12_RESOURCE_DIMENSION_TEXTURE2D] {
            let desc = D3D12_RESOURCE_DESC {
                Dimension: dimension,
                DepthOrArraySize: 8,
                MipLevels: 4,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                ..Default::default()
            };
            let kind = rtv_kind(dimension, true).expect("an array has an RTV kind");
            let (mips, slices) = clear_view_ranges(&desc, [1, 2, 3, 4, 0, 1]);
            assert_eq!(mips, 1..3);
            for mip in mips {
                let view = clear_view(&desc, kind, mip, &slices);
                assert_eq!(view.Format, DXGI_FORMAT_R8G8B8A8_UNORM);
                if dimension == D3D12_RESOURCE_DIMENSION_TEXTURE1D {
                    assert_eq!(view.ViewDimension, D3D12_RTV_DIMENSION_TEXTURE1DARRAY);
                    // SAFETY: clear_view initialized the 1D array member for this dimension.
                    let a = unsafe { view.Anonymous.Texture1DArray };
                    assert_eq!((a.MipSlice, a.FirstArraySlice, a.ArraySize), (mip, 3, 4));
                } else {
                    assert_eq!(view.ViewDimension, D3D12_RTV_DIMENSION_TEXTURE2DARRAY);
                    // SAFETY: clear_view initialized the 2D array member for this dimension.
                    let a = unsafe { view.Anonymous.Texture2DArray };
                    assert_eq!((a.MipSlice, a.FirstArraySlice, a.ArraySize, a.PlaneSlice), (mip, 3, 4, 0));
                }
            }
        }
    }

    #[test]
    fn cleared_slots_reserves_one_view_per_nonempty_mip_of_the_largest_clear() {
        use windows::Win32::Graphics::Direct3D12::*;
        for (dimension, depth, slices) in [
            (D3D12_RESOURCE_DIMENSION_TEXTURE2D, 8, 8),
            (D3D12_RESOURCE_DIMENSION_TEXTURE1D, 8, 8),
            (D3D12_RESOURCE_DIMENSION_TEXTURE3D, 8, 1),
            (D3D12_RESOURCE_DIMENSION_TEXTURE2D, 1, 1),
            (D3D12_RESOURCE_DIMENSION_TEXTURE1D, 1, 1),
        ] {
            let desc = D3D12_RESOURCE_DESC {
                Dimension: dimension,
                DepthOrArraySize: depth,
                MipLevels: 4,
                ..Default::default()
            };
            let ranges = |sub| clear_view_ranges(&desc, sub);
            let all = ranges([ALL_SUBRESOURCES, 0, 0, 0, 0, 0]);
            assert_eq!(all, (0..4, 0..slices));
            let part = ranges([1, 2, 0, u32::MAX, 0, 1]);
            assert_eq!(cleared_slots([part.clone()]), 2);
            assert_eq!(cleared_slots([all, part]), 4);
            assert_eq!(cleared_slots([ranges([1, 2, slices, 1, 0, 1])]), 0);
            assert_eq!(cleared_slots([ranges([4, 1, 0, 1, 0, 1])]), 0);
        }
    }

    /// A range's counts may name all that remain: neither runs past its
    /// type nor names nothing.
    #[test]
    fn a_range_of_all_that_remains_is_cut_to_the_texture() {
        assert_eq!(clear_ranges(4, 3, [1, u32::MAX, 2, u32::MAX, 0, 1]), (1..4, 2..3));
    }

    #[test]
    fn a_three_dimensional_clear_visits_each_mip_once() {
        // A 3D resource has one array slice; clear_range uses WSize=u32::MAX
        // for its Texture3D view so that each mip clears the full volume.
        assert_eq!(
            clear_ranges(4, 1, [ALL_SUBRESOURCES, 0, 0, 0, 0, 0]),
            (0..4, 0..1)
        );
    }

    /// Which entries give a pooled texture zeros, and how: those that
    /// discard it into a layout its shaders read it in, or read and write
    /// it in. The others are told apart for the count.
    #[test]
    fn a_pooled_texture_discarded_for_shaders_is_given_zeros() {
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL as DEPTH, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET as TARGET,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS as UNORDERED, D3D12_RESOURCE_FLAG_NONE as NONE,
        };
        const R11G11B10: u32 = 26;
        const RGBA8_TYPELESS: u32 = 27;
        const BC7_TYPELESS: u32 = 97;
        let u = LAYOUT_UNDEFINED;
        for to in [
            LAYOUT_UNORDERED_ACCESS,
            LAYOUT_DIRECT_UNORDERED_ACCESS,
            LAYOUT_COMPUTE_UNORDERED_ACCESS,
            LAYOUT_SHADER_RESOURCE,
            LAYOUT_COPY_SOURCE,
            LAYOUT_DIRECT_GENERIC_READ,
        ] {
            let taken = |flags, made, format, samples| taken([u, to], flags, made, format, samples);
            assert_eq!(taken(1, TARGET | UNORDERED, R11G11B10, 1), Some(Taken::Cleared), "layout {to}");
            assert_eq!(taken(1, UNORDERED, R11G11B10, 1), Some(Taken::Copied), "layout {to}");
            assert_eq!(taken(1, UNORDERED, RGBA8_TYPELESS, 1), Some(Taken::Copied), "layout {to}");
            // Colour typeless render targets (e.g. R8G8B8A8_UNORM_SRGB + UAV -> R8G8B8A8_TYPELESS)
            // are cleared through a concrete RTV format (`clear_format`).
            assert_eq!(taken(1, TARGET | UNORDERED, RGBA8_TYPELESS, 1), Some(Taken::Cleared), "layout {to}");
            assert_eq!(taken(1, TARGET | UNORDERED, BC7_TYPELESS, 1), Some(Taken::Other), "layout {to}");
            assert_eq!(taken(0, TARGET | UNORDERED, R11G11B10, 1), Some(Taken::Kept), "layout {to}");
            assert_eq!(taken(1, TARGET, R11G11B10, 4), Some(Taken::Samples), "layout {to}");
            assert_eq!(taken(1, DEPTH, 40, 1), Some(Taken::Other), "layout {to}");
            assert_eq!(taken(1, DEPTH, 39, 1), Some(Taken::Other), "layout {to}");
            assert_eq!(taken(1, NONE, R11G11B10, 1), Some(Taken::Other), "layout {to}");
        }
        for to in [LAYOUT_RENDER_TARGET, LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_COPY_DEST, LAYOUT_RESOLVE_DEST] {
            assert_eq!(taken([u, to], 1, TARGET | UNORDERED, R11G11B10, 1), Some(Taken::Written), "layout {to}");
        }
        // Not taken into use: it was before, or is let go.
        assert_eq!(taken([LAYOUT_RENDER_TARGET, LAYOUT_UNORDERED_ACCESS], 1, TARGET, R11G11B10, 1), None);
        assert_eq!(taken([LAYOUT_SHADER_RESOURCE, u], 1, TARGET, R11G11B10, 1), None);
        // The host's own constants for the clear's barriers (D3D12's).
        assert_eq!((SYNC_RENDER_TARGET, ACCESS_RENDER_TARGET), (0x40, 0x8));
    }

    /// `XIAOHU_ALIAS_ZERO_TARGETS`: only a texture discarded into the render
    /// target layout that a clear can zero changes its answer.
    #[test]
    fn a_target_discarded_to_be_drawn_is_zeroed_only_where_a_clear_can() {
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL as DEPTH, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET as TARGET,
        };
        const RGBA8_TYPELESS: u32 = 27;
        const BC7_TYPELESS: u32 = 97;
        let rt = LAYOUT_RENDER_TARGET;
        assert_eq!(zeroed_target(Taken::Written, rt, TARGET, 26, 1), Taken::Cleared);
        assert_eq!(zeroed_target(Taken::Written, rt, TARGET, RGBA8_TYPELESS, 1), Taken::Cleared);
        assert_eq!(zeroed_target(Taken::Written, rt, TARGET, BC7_TYPELESS, 1), Taken::Written);
        assert_eq!(zeroed_target(Taken::Written, rt, TARGET, 26, 4), Taken::Written);
        assert_eq!(zeroed_target(Taken::Written, LAYOUT_COPY_DEST, TARGET, 26, 1), Taken::Written);
        assert_eq!(zeroed_target(Taken::Written, LAYOUT_DEPTH_STENCIL_WRITE, DEPTH, 40, 1), Taken::Written);
        assert_eq!(zeroed_target(Taken::Kept, rt, TARGET, 26, 1), Taken::Kept);
    }

    /// Which pooled textures are made with the render target flag added:
    /// those with unordered access and nothing else the flag would change
    /// the clear route for ([`clearable_with`]).
    #[test]
    fn a_pooled_texture_with_unordered_access_alone_is_made_clearable() {
        const TARGET: u32 = 1;
        const DEPTH: u32 = 2;
        const UNORDERED: u32 = 4;
        const DENY_SHADER_RESOURCE: u32 = 8;
        const R11G11B10: u32 = 26;
        const RGBA8_TYPELESS: u32 = 27;
        let any = |_: u32| true;
        assert!(clearable_with(UNORDERED, R11G11B10, 1, any));
        assert!(clearable_with(UNORDERED | DENY_SHADER_RESOURCE, R11G11B10, 1, any));
        // Already a target, or a depth texture: nothing to add.
        assert!(!clearable_with(TARGET | UNORDERED, R11G11B10, 1, any));
        assert!(!clearable_with(DEPTH | UNORDERED, 40, 1, any));
        // No unordered access: it is not copied into either.
        assert!(!clearable_with(0, R11G11B10, 1, any));
        assert!(!clearable_with(TARGET, R11G11B10, 1, any));
        // Several samples, a typeless format, and a format the host does not render to.
        assert!(!clearable_with(UNORDERED, R11G11B10, 4, any));
        assert!(!clearable_with(UNORDERED, RGBA8_TYPELESS, 1, any));
        assert!(!clearable_with(UNORDERED, R11G11B10, 1, |_| false));
        // The host is asked about the texture's own format.
        assert!(clearable_with(UNORDERED, R11G11B10, 1, |format| format == R11G11B10));
        assert!(!clearable_with(UNORDERED, 28, 1, |format| format == R11G11B10));
    }

    /// With the flag a texture the rule takes is given zeros by a clear; a
    /// texture the rule leaves stays on the route it had.
    #[test]
    fn the_flag_the_rule_adds_moves_a_texture_from_the_copy_to_the_clear() {
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET as TARGET, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS as UNORDERED,
        };
        const R11G11B10: u32 = 26;
        const RGBA8_TYPELESS: u32 = 27;
        let layout = [LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS];
        assert!(clearable_with(4, R11G11B10, 1, |_| true));
        assert_eq!(taken(layout, 1, UNORDERED, R11G11B10, 1), Some(Taken::Copied));
        assert_eq!(taken(layout, 1, TARGET | UNORDERED, R11G11B10, 1), Some(Taken::Cleared));
        assert!(!clearable_with(4, RGBA8_TYPELESS, 1, |_| true));
        assert_eq!(taken(layout, 1, UNORDERED, RGBA8_TYPELESS, 1), Some(Taken::Copied));
    }

    #[test]
    fn texture_copy_indices_release_oversized_storage() {
        let mut read = Read::default();
        let entries = crate::host::KEEP_BYTES / std::mem::size_of::<(usize, usize)>() + 1;
        read.copy_indices.reserve(entries);
        read.copy_indices.insert(1, 0);
        read.clear_copies();
        assert_eq!(read.copy_indices.capacity(), 0);
    }

    #[test]
    fn texture_copy_indices_keep_first_occurrence_across_promotion_and_clear() {
        use crate::resource::copyback_tests::host_texture;
        use std::sync::Arc;

        let copies: Vec<_> = (0..TEXTURE_COPY_LINEAR_LIMIT + 1).map(|_| host_texture()).collect();
        let mut read = Read::default();
        let (small, extra) = copies.split_at(TEXTURE_COPY_LINEAR_LIMIT);
        for (at, copy) in small.iter().enumerate() {
            assert_eq!(read.copy_index(copy), at);
        }
        assert!(read.copy_indices.is_empty());
        let same_texture = small[3].clone();
        assert_eq!(read.copy_index(&same_texture), 3);
        assert_eq!(read.copy_index(&extra[0]), small.len());
        for (at, copy) in copies.iter().enumerate().rev() {
            assert_eq!(read.copy_index(copy), at);
            assert!(Arc::ptr_eq(&read.copies[at], copy));
        }
        assert_eq!(read.copies.len(), copies.len());
        assert_eq!(read.copy_indices.len(), copies.len());
        let capacity = read.copy_indices.capacity();

        read.clear_copies();
        assert!(read.copy_indices.is_empty());
        assert!(read.copies.is_empty());
        assert_eq!(read.copy_indices.capacity(), capacity);
        assert_eq!(read.copy_index(&extra[0]), 0);
        assert_eq!(read.copy_index(&small[3]), 1);
        assert!(read.copy_indices.is_empty());
        read.clear_copies();

        for (at, copy) in copies.iter().rev().enumerate() {
            assert_eq!(read.copy_index(copy), at);
        }
        assert_eq!(read.copy_index(&extra[0]), 0);
        assert_eq!(read.copy_index(&small[0]), copies.len() - 1);
        assert_eq!(read.copy_indices.capacity(), capacity);
    }

    #[test]
    fn barrier_copy_indices_preserve_repeated_resources() {
        use std::sync::Arc;
        let first = Arc::new(7);
        let second = Arc::new(7);
        let records = [&first, &second, &first, &second];
        for (linear, expected) in [(false, [0, 1, 0, 1]), (true, [0, 1, 2, 3])] {
            let mut copies = Vec::new();
            let indices = records.map(|copy| hold_texture(&mut copies, copy, linear));
            assert_eq!(indices, expected);
            for (at, resource) in indices.into_iter().zip(records) {
                assert!(Arc::ptr_eq(&copies[at], resource));
            }
        }
    }

    #[test]
    fn compute_sync_keeps_compute_bits_and_widens_graphics_stages_to_all() {
        // A compute queue takes these as they are.
        for s in [SYNC_NONE, SYNC_ALL, SYNC_COMPUTE_SHADING, SYNC_COPY, SYNC_EXECUTE_INDIRECT, SYNC_COMPUTE_SHADING | SYNC_COPY]
        {
            assert_eq!(compute_sync(s), s, "{s:#x}");
        }
        // Graphics stages (and ALL_SHADING, NON_PIXEL_SHADING, RESOLVE): every stage.
        for s in [SYNC_ALL_SHADING, SYNC_DEPTH_STENCIL, 0x2, 0x4, 0x8, 0x10, 0x40, 0x400, 0x2000, SYNC_ALL_SHADING | SYNC_COPY] {
            assert_eq!(compute_sync(s), SYNC_ALL, "{s:#x}");
        }
        // The split flag stays.
        assert_eq!(compute_sync(SYNC_ALL_SHADING | 0x8000_0000), SYNC_ALL | 0x8000_0000);
    }

    #[test]
    fn compute_access_drops_graphics_bits() {
        assert_eq!(compute_access(ACCESS_NO_ACCESS), ACCESS_NO_ACCESS);
        assert_eq!(compute_access(ACCESS_COMMON), ACCESS_COMMON);
        assert_eq!(compute_access(ACCESS_UNORDERED_ACCESS), ACCESS_UNORDERED_ACCESS);
        assert_eq!(compute_access(ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE), ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE);
        // Render target alone: any access.
        assert_eq!(compute_access(0x8), ACCESS_COMMON);
        // Depth read with a shader read: the shader read.
        assert_eq!(compute_access(0x40 | ACCESS_SHADER_RESOURCE), ACCESS_SHADER_RESOURCE);
    }

    #[test]
    fn compute_layout_maps_direct_queue_layouts_to_compute_queue_ones() {
        let pairs = [
            (LAYOUT_DIRECT_COMMON, LAYOUT_COMPUTE_COMMON),
            (LAYOUT_DIRECT_GENERIC_READ, LAYOUT_COMPUTE_GENERIC_READ),
            (LAYOUT_DIRECT_UNORDERED_ACCESS, LAYOUT_COMPUTE_UNORDERED_ACCESS),
            (LAYOUT_DIRECT_SHADER_RESOURCE, LAYOUT_COMPUTE_SHADER_RESOURCE),
            (22, LAYOUT_COMPUTE_COPY_SOURCE),
            (23, LAYOUT_COMPUTE_COPY_DEST),
        ];
        for (direct, compute) in pairs {
            assert_eq!(compute_layout(direct), compute);
        }
        for same in [LAYOUT_UNDEFINED, LAYOUT_COMMON, LAYOUT_GENERIC_READ, LAYOUT_UNORDERED_ACCESS, LAYOUT_SHADER_RESOURCE,
            LAYOUT_COPY_SOURCE, LAYOUT_COPY_DEST, LAYOUT_COMPUTE_COMMON, LAYOUT_COMPUTE_UNORDERED_ACCESS]
        {
            assert_eq!(compute_layout(same), same, "{same}");
        }
        // What side() makes of the compute queue's COMMON goes back to it.
        let (layout, ..) = side(LAYOUT_COMPUTE_COMMON, ACCESS_UNORDERED_ACCESS, SYNC_COMPUTE_SHADING, false);
        assert_eq!(compute_layout(layout), LAYOUT_COMPUTE_COMMON);
    }

    #[test]
    fn compute_global_is_unchanged_for_compute_barriers_and_valid_for_graphics_ones() {
        // The title's common buffer barriers between dispatches: ALL_SHADING widened to ALL, accesses kept.
        let uav = Global { sync: [SYNC_ALL_SHADING, SYNC_ALL_SHADING], access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE] };
        assert_eq!(compute_global(uav), Global { sync: [SYNC_ALL, SYNC_ALL], access: uav.access });
        // Already a compute queue's: as it is.
        for g in [FULL, UAV_WAIT, Wait::ClampAfter.global(), Wait::CopyBefore.global(), Wait::CopyAfter.global()] {
            assert_eq!(compute_global(g), g);
        }
        // Depth stages before (the ambient stand-in's wait): ALL, any access.
        let depth = Global { sync: [SYNC_DEPTH_STENCIL | SYNC_COMPUTE_SHADING | SYNC_COPY, SYNC_COMPUTE_SHADING], access: [ACCESS_COMMON, ACCESS_COMMON] };
        assert_eq!(compute_global(depth), Global { sync: [SYNC_ALL, SYNC_COMPUTE_SHADING], access: [ACCESS_COMMON, ACCESS_COMMON] });
        // A graphics access on one side: COMMON on both, as a global barrier takes it.
        let rt = Global { sync: [SYNC_ALL_SHADING, SYNC_COMPUTE_SHADING], access: [0x8, ACCESS_SHADER_RESOURCE] };
        let made = compute_global(rt);
        assert_eq!(made.access, [ACCESS_COMMON, ACCESS_COMMON]);
        assert!(made.global_takes());
        // Single-sided NONE halves keep NONE and NO_ACCESS.
        let end = Global { sync: [SYNC_COMPUTE_SHADING, SYNC_NONE], access: [ACCESS_SHADER_RESOURCE, ACCESS_NO_ACCESS] };
        assert_eq!(compute_global(end), end);
    }

    #[test]
    fn compute_texture_maps_each_side() {
        let t = Texture {
            sync: [SYNC_ALL_SHADING, SYNC_COMPUTE_SHADING | SYNC_COPY],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE],
            layout: [LAYOUT_DIRECT_COMMON, LAYOUT_GENERIC_READ],
            resource: std::ptr::null_mut(),
            sub: WHOLE,
            flags: 0,
        };
        let m = compute_texture(t);
        assert_eq!(m.sync, [SYNC_ALL, SYNC_COMPUTE_SHADING | SYNC_COPY]);
        assert_eq!(m.access, t.access);
        assert_eq!(m.layout, [LAYOUT_COMPUTE_COMMON, LAYOUT_GENERIC_READ]);
        assert_eq!(m.sub, WHOLE);
    }

    #[test]
    fn structure_copy_barriers_cover_legacy_and_deferred_paths() {
        let legacy_before = Wait::StructureCopyBefore.global();
        assert_eq!(legacy_before.sync[0] & (SYNC_BUILD_RTAS | SYNC_COPY_RTAS), SYNC_BUILD_RTAS | SYNC_COPY_RTAS);
        assert_eq!(legacy_before.sync[1], SYNC_COPY_RTAS);
        assert_eq!(legacy_before.access, [ACCESS_RTAS_WRITE, ACCESS_RTAS_READ]);

        let legacy_after = Wait::StructureCopyAfter.global();
        assert_eq!(legacy_after.sync[0] & SYNC_COPY_RTAS, SYNC_COPY_RTAS);
        assert_eq!(legacy_after.sync[1], SYNC_ALL);
        assert_eq!(legacy_after.access, [ACCESS_RTAS_WRITE, ACCESS_COMMON]);

        // Opt-in deferred path: vkd3d-proton also needs the copy stage explicitly on both sides.
        let (list, log) = mock_deferred_host_list!();
        begin_rt(&list, false, [(1, 2)].into_iter());
        flush(&list);
        let ops = log.ops.lock().unwrap();
        let [crate::host::pix_test_support::MockListPixOp::Global(before),
             crate::host::pix_test_support::MockListPixOp::Global(after)] = ops.as_slice() else {
            panic!("expected both RT copy barriers, got {ops:?}");
        };
        assert_ne!(before.sync[0] & SYNC_COPY, 0);
        assert_ne!(before.access[0] & ACCESS_COPY_DEST, 0);
        assert_ne!(before.sync[1] & SYNC_COPY_RTAS, 0);
        assert_ne!(before.access[1] & ACCESS_RTAS_READ, 0);
        assert_ne!(before.access[1] & ACCESS_RTAS_WRITE, 0);
        assert_ne!(after.sync[0] & SYNC_COPY_RTAS, 0);
        assert_ne!(after.access[0] & ACCESS_RTAS_WRITE, 0);
    }

    /// The wait is ahead of the one program, on an Intel adapter, unless asked otherwise.
    #[test]
    fn exposure_wait_is_for_one_program_on_intel_adapters() {
        // Unset: by the adapter's vendor.
        assert!(exposure_waits(None, true, EXPOSURE_SUMS));
        assert!(exposure_waits(None, true, "214CAE4F6E1EF745"));
        assert!(!exposure_waits(None, false, EXPOSURE_SUMS));
        // Asked: whatever the adapter.
        assert!(exposure_waits(Some(true), false, EXPOSURE_SUMS));
        assert!(!exposure_waits(Some(false), true, EXPOSURE_SUMS));
        // No other program, however asked: the one before it, the tonemap, none.
        for hash in [EXPOSURE_CLEARS, "6318f669e4f17d65", "", "214cae4f6e1ef74", "214cae4f6e1ef7450"] {
            for asked in [None, Some(true), Some(false)] {
                for intel in [false, true] {
                    assert!(!exposure_waits(asked, intel, hash), "{hash:?} {asked:?} intel={intel}");
                }
            }
        }
    }

    /// The wait is one D3D12 takes as a global barrier, names the compute stage and
    /// unordered access alone, and orders no indirect arguments (it widens nothing).
    #[test]
    fn exposure_wait_is_a_compute_unordered_access_barrier() {
        assert_eq!(EXPOSURE_WAIT.sync, [SYNC_COMPUTE_SHADING; 2]);
        assert_eq!(EXPOSURE_WAIT.access, [ACCESS_UNORDERED_ACCESS; 2]);
        assert!(EXPOSURE_WAIT.global_takes());
        assert!(EXPOSURE_WAIT.known());
        assert!(!EXPOSURE_WAIT.orders_indirect());
        assert_ne!(EXPOSURE_WAIT, FULL);
    }

    #[test]
    fn compute_layouts_match_direct_counterparts() {
        assert!(written_layout(LAYOUT_COMPUTE_UNORDERED_ACCESS));
        assert!(written_layout(LAYOUT_COMPUTE_COPY_DEST));
        assert!(!written_layout(LAYOUT_COMPUTE_COMMON));
        assert!(!written_layout(LAYOUT_COMPUTE_SHADER_RESOURCE));

        assert!(holds(LAYOUT_COMPUTE_COMMON, ACCESS_COPY_SOURCE));
        assert!(holds(LAYOUT_COMPUTE_COMMON, ACCESS_COPY_DEST));
        assert!(holds(LAYOUT_COMPUTE_COMMON, ACCESS_SHADER_RESOURCE));
        assert!(holds(LAYOUT_COMPUTE_GENERIC_READ, ACCESS_COPY_SOURCE));
        assert!(holds(LAYOUT_COMPUTE_COPY_SOURCE, ACCESS_COPY_SOURCE));
        assert!(holds(LAYOUT_COMPUTE_COPY_DEST, ACCESS_COPY_DEST));
        assert!(!holds(LAYOUT_COMPUTE_UNORDERED_ACCESS, ACCESS_COPY_SOURCE));

        assert_eq!(
            side(LAYOUT_COMPUTE_COMMON, ACCESS_UNORDERED_ACCESS, SYNC_COMPUTE_SHADING, false),
            (LAYOUT_DIRECT_COMMON, ACCESS_UNORDERED_ACCESS, SYNC_COMPUTE_SHADING)
        );
        assert_eq!(
            side(LAYOUT_COMPUTE_COMMON, ACCESS_COMMON, SYNC_ALL, false),
            (LAYOUT_DIRECT_COMMON, ACCESS_COMMON, SYNC_ALL)
        );
        assert_eq!(
            side(LAYOUT_COMPUTE_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS, SYNC_COMPUTE_SHADING, false),
            (LAYOUT_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS, SYNC_COMPUTE_SHADING)
        );
        assert_eq!(
            side(LAYOUT_COMPUTE_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE, SYNC_COMPUTE_SHADING, false),
            (LAYOUT_GENERIC_READ, ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE, SYNC_COMPUTE_SHADING | SYNC_COPY)
        );
    }

    #[test]
    fn read_take_keeps_single_sided_sync_none_barriers() {
        let mut r = Read::default();
        r.take(Global { sync: [SYNC_NONE, SYNC_NONE], access: [ACCESS_NO_ACCESS, ACCESS_NO_ACCESS] });
        assert!(r.kept.is_empty());
        assert_eq!(r.dropped, [1, 0]);

        r.take(Global { sync: [SYNC_NONE, SYNC_COMPUTE_SHADING], access: [ACCESS_NO_ACCESS, ACCESS_UNORDERED_ACCESS] });
        assert_eq!(r.kept.len(), 1);
        assert_eq!(r.kept[0].sync, [SYNC_ALL, SYNC_COMPUTE_SHADING]);
        assert_eq!(r.kept[0].access, [ACCESS_COMMON, ACCESS_COMMON]);
        assert_eq!(r.dropped, [1, 0]);

        r.take(Global { sync: [SYNC_COMPUTE_SHADING, SYNC_NONE], access: [ACCESS_UNORDERED_ACCESS, ACCESS_NO_ACCESS] });
        assert_eq!(r.kept.len(), 2);
        assert_eq!(r.kept[1].sync, [SYNC_COMPUTE_SHADING, SYNC_ALL]);
        assert_eq!(r.kept[1].access, [ACCESS_COMMON, ACCESS_COMMON]);
        assert_eq!(r.dropped, [1, 0]);
    }

    #[test]
    fn global_takes_rejects_non_common_texture_access_to_common_and_sanitizes_in_host_access() {
        const ACCESS_RENDER_TARGET: u32 = 0x8;
        const ACCESS_DEPTH_STENCIL_READ: u32 = 0x40;
        const ACCESS_RESOLVE_DEST: u32 = 0x1000;
        const ACCESS_RESOLVE_SOURCE: u32 = 0x2000;
        const ACCESS_SHADING_RATE_SOURCE: u32 = 0x1_0000;

        for bad_before in [
            ACCESS_DEPTH_STENCIL_WRITE,
            ACCESS_DEPTH_STENCIL_READ,
            ACCESS_RENDER_TARGET,
            ACCESS_RESOLVE_DEST,
            ACCESS_RESOLVE_SOURCE,
            ACCESS_SHADING_RATE_SOURCE,
        ] {
            let g = Global { sync: [SYNC_ALL, SYNC_ALL], access: [bad_before, ACCESS_COMMON] };
            assert!(!g.global_takes(), "expected global_takes() == false for {bad_before:#x} -> COMMON");

            let mut r = Read::default();
            r.take(g);
            r.normalize_globals();
            assert_eq!(r.kept.len(), 1);
            assert_eq!(r.kept[0].access, [ACCESS_COMMON, ACCESS_COMMON]);
        }

        for w in [Wait::CopyBefore, Wait::CopyBetween, Wait::CopyAfter, Wait::ClampAfter] {
            assert!(w.global().global_takes());
        }
        assert!(FULL.global_takes());
        assert!(UAV_WAIT.global_takes());

        let mut r = Read::default();
        r.take(Global {
            sync: [SYNC_DEPTH_STENCIL | SYNC_ALL, SYNC_NONE],
            access: [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_NO_ACCESS],
        });
        r.normalize_globals();
        assert_eq!(r.kept.len(), 1);
        assert_eq!(r.kept[0].sync, [SYNC_ALL, SYNC_ALL]);
        assert_eq!(r.kept[0].access, [ACCESS_COMMON, ACCESS_COMMON]);
        assert!(r.kept[0].global_takes());
    }

    #[test]
    fn sync_none_is_kept_only_with_no_access() {
        let cases = [
            (LAYOUT_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE, false),
            (LAYOUT_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS, true),
            (LAYOUT_COPY_DEST, ACCESS_COPY_DEST, false),
            (LAYOUT_RENDER_TARGET, ACCESS_COMMON, false),
        ];
        for (layout, access, depth_unordered) in cases {
            let (_, actual_access, sync) = side(layout, access, SYNC_NONE, depth_unordered);
            assert_ne!(actual_access, ACCESS_NO_ACCESS);
            assert_eq!(sync, SYNC_ALL);
        }

        assert_eq!(
            side(LAYOUT_SHADER_RESOURCE, ACCESS_NO_ACCESS, SYNC_NONE, false),
            (LAYOUT_GENERIC_READ, ACCESS_NO_ACCESS, SYNC_NONE),
        );
        assert_eq!(
            side(LAYOUT_UNDEFINED, ACCESS_NO_ACCESS, SYNC_NONE, false),
            (LAYOUT_UNDEFINED, ACCESS_NO_ACCESS, SYNC_NONE),
        );
    }

    #[test]
    fn the_exposure_flush_is_for_the_two_programs_on_intel_under_windows() {
        assert_eq!(EXPOSURE_FLUSH.sync, [SYNC_ALL, SYNC_COMPUTE_SHADING]);
        assert_eq!(EXPOSURE_FLUSH.access, [ACCESS_COMMON, ACCESS_COMMON]);
        assert!(EXPOSURE_FLUSH.global_takes());
        assert!(EXPOSURE_FLUSH.known());
        // One call for each dispatch, whatever is in it.
        let ahead = |flushes, waits, hash| exposure_barriers(None, flushes, waits, hash);
        assert_eq!(ahead(true, true, EXPOSURE_SUMS), [EXPOSURE_FLUSH, EXPOSURE_WAIT], "Arc B");
        assert_eq!(ahead(true, true, EXPOSURE_METERS), [EXPOSURE_FLUSH], "Arc B");
        assert_eq!(ahead(false, true, EXPOSURE_SUMS), [EXPOSURE_WAIT], "Arc A, and Wine");
        assert!(ahead(false, true, EXPOSURE_METERS).is_empty());
        for hash in [EXPOSURE_SUMS, EXPOSURE_METERS] {
            assert!(ahead(false, false, hash).is_empty(), "other makers' cards");
        }
        for hash in [EXPOSURE_SUMS, EXPOSURE_METERS, "E622B718B6D9B057"] {
            assert!(exposure_flushes(None, true, hash), "{hash}");
            assert!(!exposure_flushes(None, false, hash), "{hash}: no other host");
            assert!(exposure_flushes(Some(true), false, hash), "{hash}: asked for");
            assert!(!exposure_flushes(Some(false), true, hash), "{hash}: asked off");
        }
        for asked in [None, Some(true)] {
            assert!(!exposure_flushes(asked, true, EXPOSURE_CLEARS));
            assert!(!exposure_flushes(asked, true, "0000000000000000"));
        }
    }

    #[test]
    fn sync_all_is_never_combined_with_other_scopes() {
        let (_, _, sync) = side(
            LAYOUT_SHADER_RESOURCE,
            ACCESS_SHADER_RESOURCE,
            SYNC_ALL | SYNC_COPY,
            false,
        );
        assert_eq!(sync, SYNC_ALL);
    }
    #[test]
    fn take_fused_matches_take_widen_host_access() {
        let syncs = [
            SYNC_NONE,
            SYNC_ALL,
            SYNC_COMPUTE_SHADING,
            SYNC_EXECUTE_INDIRECT,
            SYNC_COPY,
            SYNC_ALL | SYNC_EXECUTE_INDIRECT,
            0x8000_0000, // unknown bit
        ];
        let accesses = [
            ACCESS_COMMON,
            ACCESS_NO_ACCESS,
            ACCESS_UNORDERED_ACCESS,
            ACCESS_SHADER_RESOURCE,
            ACCESS_INDIRECT_ARGUMENT,
            ACCESS_COPY_DEST,
            0x4,  // RENDER_TARGET (not global_takes)
            0x10, // DEPTH_STENCIL_WRITE (not global_takes)
            0x8000_0000, // unknown bit
        ];
        for &s0 in &syncs {
            for &s1 in &syncs {
                for &a0 in &accesses {
                    for &a1 in &accesses {
                        let g = Global { sync: [s0, s1], access: [a0, a1] };
                        let mut old = Read::default();
                        old.take(g);
                        old.normalize_globals();

                        let mut fast = Read::default();
                        fast.take_fused(g);

                        assert_eq!(old.kept, fast.kept, "mismatch for {g:?}");
                        assert_eq!(old.orders_indirect, fast.orders_indirect, "indirect mismatch for {g:?}");
                        assert_eq!(old.dropped, fast.dropped, "dropped mismatch for {g:?}");
                        #[cfg(feature = "diagnostics")]
                        {
                            assert_eq!(old.widened, fast.widened, "widened mismatch for {g:?}");
                            assert_eq!(old.any_access, fast.any_access, "any_access mismatch for {g:?}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn global_takes_rejects_non_common_layout_transitions_to_common() {
        const ACCESS_RENDER_TARGET: u32 = 0x8;
        const ACCESS_DEPTH_STENCIL_READ: u32 = 0x40;
        const ACCESS_RESOLVE_DEST: u32 = 0x1000;
        let g = |access| Global { sync: [SYNC_ALL, SYNC_ALL], access };

        assert!(!g([ACCESS_DEPTH_STENCIL_WRITE, ACCESS_COMMON]).global_takes());
        assert!(!g([ACCESS_DEPTH_STENCIL_READ, ACCESS_COMMON]).global_takes());
        assert!(!g([ACCESS_RENDER_TARGET, ACCESS_COMMON]).global_takes());
        assert!(!g([ACCESS_RESOLVE_DEST, ACCESS_COMMON]).global_takes());
        assert!(!g([ACCESS_COMMON, ACCESS_COPY_SOURCE]).global_takes());

        assert!(g([ACCESS_COMMON, ACCESS_COMMON]).global_takes());
        assert!(g([ACCESS_UNORDERED_ACCESS, ACCESS_COMMON]).global_takes());
        assert!(g([ACCESS_COPY_SOURCE | ACCESS_COPY_DEST, ACCESS_COMMON]).global_takes());
        assert!(g([0x2, ACCESS_COMMON]).global_takes());
    }

    #[test]
    fn normalize_globals_checks_the_widened_access_pair() {
        let mut read = Read::default();
        for access in [ACCESS_SHADER_RESOURCE, ACCESS_DEPTH_STENCIL_WRITE] {
            read.kept.push(Global {
                sync: [SYNC_ALL, SYNC_EXECUTE_INDIRECT],
                access: [access, ACCESS_INDIRECT_ARGUMENT],
            });
        }
        read.normalize_globals();
        assert!(read.kept.iter().all(|g| g.sync == [SYNC_ALL, SYNC_EXECUTE_INDIRECT | SYNC_COMPUTE_SHADING]));
        assert_eq!(read.kept[0].access, [ACCESS_SHADER_RESOURCE, ACCESS_INDIRECT_ARGUMENT | ACCESS_SHADER_RESOURCE]);
        assert_eq!(read.kept[1].access, [ACCESS_COMMON; 2]);
        #[cfg(feature = "diagnostics")]
        assert_eq!((read.widened, read.any_access), (2, 1));
    }

    #[test]
    fn host_access_rewrites_depth_stencil_write_to_common_global_barrier() {
        let mut r = Read::default();
        r.take(Global {
            sync: [SYNC_DEPTH_STENCIL, SYNC_ALL],
            access: [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_COMMON],
        });
        r.normalize_globals();
        assert_eq!(r.kept.len(), 1);
        assert_eq!(r.kept[0].sync, [SYNC_DEPTH_STENCIL, SYNC_ALL]);
        assert_eq!(r.kept[0].access, [ACCESS_COMMON, ACCESS_COMMON]);
        #[cfg(feature = "diagnostics")]
        assert_eq!(r.any_access, 1);
    }

    #[test]
    fn copy_source_holds_only_compatible_layouts() {
        for layout in [LAYOUT_COMMON, LAYOUT_GENERIC_READ, LAYOUT_COPY_SOURCE, LAYOUT_DIRECT_GENERIC_READ] {
            assert!(holds(layout, ACCESS_COPY_SOURCE), "layout {layout} should allow COPY_SOURCE");
        }
        for layout in [
            LAYOUT_RENDER_TARGET,
            LAYOUT_UNORDERED_ACCESS,
            LAYOUT_COPY_DEST,
            LAYOUT_SHADER_RESOURCE,
            LAYOUT_UNDEFINED,
        ] {
            assert!(!holds(layout, ACCESS_COPY_SOURCE), "layout {layout} must be bracketed before COPY_SOURCE");
        }
    }

    #[test]
    fn multi_subresource_nonzero_mip_and_slice_layouts_require_copy_source_bracket() {
        // 4 mips x 3 array slices x 1 plane (12 subresources total)
        let shape = [4, 3, 1];
        let mip2_slice0 = 2; // mip 2, slice 0
        let mip1_slice2 = 1 + 2 * 4; // mip 1, slice 2 => flattened index 9

        let entries = [
            // Whole texture starts in shader resource
            (WHOLE, LAYOUT_SHADER_RESOURCE),
            // Transition mip 2, slice 0 (single-subresource index) to render target
            ([mip2_slice0, 0, 0, 0, 0, 0], LAYOUT_RENDER_TARGET),
            // Transition mips 1..3 of slices 1..3 (range) to UAV
            ([1, 2, 1, 2, 0, 1], LAYOUT_UNORDERED_ACCESS),
            // Unrelated transition on slice 0 mip 0 must not overwrite mip 2 or slice 2
            ([0, 0, 0, 0, 0, 0], LAYOUT_COPY_SOURCE),
        ];

        let rt_layout = resolve_subresource_layout(shape, LAYOUT_COMMON, entries, mip2_slice0).unwrap();
        assert_eq!(rt_layout, LAYOUT_RENDER_TARGET);
        assert!(!holds(rt_layout, ACCESS_COPY_SOURCE));

        let uav_layout = resolve_subresource_layout(shape, LAYOUT_COMMON, entries, mip1_slice2).unwrap();
        assert_eq!(uav_layout, LAYOUT_UNORDERED_ACCESS);
        assert!(!holds(uav_layout, ACCESS_COPY_SOURCE));

        // Mip 0, slice 0 was moved to COPY_SOURCE and needs no layout bracket
        let copy_layout = resolve_subresource_layout(shape, LAYOUT_COMMON, entries, 0).unwrap();
        assert_eq!(copy_layout, LAYOUT_COPY_SOURCE);
        assert!(holds(copy_layout, ACCESS_COPY_SOURCE));

        // Out-of-bounds subresource returns None
        assert_eq!(resolve_subresource_layout(shape, LAYOUT_COMMON, entries, 12), None);
    }

    #[test]
    fn defined_terminal_after_side_still_cuts_the_next_list() {
        let cases = [
            (LAYOUT_DEPTH_STENCIL_WRITE, false, LAYOUT_DEPTH_STENCIL_WRITE),
            (LAYOUT_DEPTH_STENCIL_READ, false, LAYOUT_DEPTH_STENCIL_READ),
            (LAYOUT_COMMON, false, LAYOUT_COMMON),
            (LAYOUT_SHADER_RESOURCE, false, LAYOUT_GENERIC_READ),
            (LAYOUT_UNORDERED_ACCESS, true, LAYOUT_COMMON),
            (LAYOUT_RENDER_TARGET, false, LAYOUT_RENDER_TARGET),
        ];
        for (layout, depth_unordered, expected_layout) in cases {
            let (native, terminal) = after_side(layout, ACCESS_NO_ACCESS, SYNC_NONE, depth_unordered);
            assert_eq!(native, (expected_layout, ACCESS_COMMON, SYNC_ALL));
            let mut scope = std::collections::HashMap::new();
            assert!(!scope_cut(&mut scope, [(1, false, terminal)]));
            assert!(!scope_cut(&mut scope, [(2, false, false)]));
            assert!(scope_cut(&mut scope, [(1, false, false)]), "in-list work must not erase the title's scope end");
        }
    }

    #[test]
    fn undefined_discard_and_nonterminal_after_sides_stay_intact() {
        assert_eq!(
            after_side(LAYOUT_UNDEFINED, ACCESS_NO_ACCESS, SYNC_NONE, false),
            ((LAYOUT_UNDEFINED, ACCESS_NO_ACCESS, SYNC_NONE), true),
        );
        assert_eq!(
            after_side(LAYOUT_DEPTH_STENCIL_WRITE, ACCESS_DEPTH_STENCIL_WRITE, SYNC_DEPTH_STENCIL, false),
            ((LAYOUT_DEPTH_STENCIL_WRITE, ACCESS_DEPTH_STENCIL_WRITE, SYNC_DEPTH_STENCIL), false),
        );
        // A malformed NONE with a real access was already normalized by `side`.
        assert_eq!(
            after_side(LAYOUT_COMMON, ACCESS_UNORDERED_ACCESS, SYNC_NONE, false),
            ((LAYOUT_COMMON, ACCESS_UNORDERED_ACCESS, SYNC_ALL), false),
        );
    }

    #[test]
    fn scope_ends_between_a_discard_and_the_next_use_of_the_texture() {
        use std::collections::HashMap;
        let mut scope = HashMap::new();
        // A list that takes texture 1 out of UNDEFINED and leaves it
        // UNDEFINED again (before and after SyncNONE) opens the scope.
        assert!(!scope_cut(&mut scope, [(1, true, true)]));
        // Another texture shares the scope.
        assert!(!scope_cut(&mut scope, [(2, false, false)]));
        // Texture 1 again: left with SyncAfter NONE, so a new scope.
        assert!(scope_cut(&mut scope, [(1, true, true)]));
        // The new scope holds only that list's textures.
        assert_eq!(scope.len(), 1);
        assert!(!scope_cut(&mut scope, [(3, true, false)]));
    }

    #[test]
    fn scope_ends_before_sync_before_none_on_a_named_texture() {
        use std::collections::HashMap;
        let mut scope = HashMap::new();
        assert!(!scope_cut(&mut scope, [(1, false, false)]));
        // A barrier from UNDEFINED (SyncBefore NONE) on a texture the scope
        // already named.
        assert!(scope_cut(&mut scope, [(1, true, false)]));
        // Plain uses of a named texture never end the scope.
        assert!(!scope_cut(&mut scope, [(1, false, false)]));
        assert!(!scope_cut(&mut scope, [(1, false, false), (2, false, false)]));
        // But a use after a SyncAfter NONE does.
        assert!(!scope_cut(&mut scope, [(2, false, true)]));
        assert!(scope_cut(&mut scope, [(2, false, false)]));
    }

    #[test]
    fn discard_whole_builds_valid_undefined_to_layout_discard_barrier() {
        let sentinel = std::ptr::without_provenance_mut(0x1234);
        let b = discard_whole_raw(sentinel, LAYOUT_RENDER_TARGET);
        assert_eq!(b.sync, [SYNC_NONE, SYNC_ALL]);
        assert_eq!(b.access, [ACCESS_NO_ACCESS, ACCESS_COMMON]);
        assert_eq!(b.layout, [LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET]);
        assert_eq!(b.resource, sentinel);
        assert_eq!(b.sub, WHOLE);
        assert_eq!(b.flags, 0x1);

        // Guard against LAYOUT_UNDEFINED as target layout (falls back to LAYOUT_COMMON).
        let b_undef = discard_whole_raw(sentinel, LAYOUT_UNDEFINED);
        assert_eq!(b_undef.layout, [LAYOUT_UNDEFINED, LAYOUT_COMMON]);
    }

    #[test]
    fn compute_layout_filter_rejects_graphics_only_layouts() {
        assert!(is_compute_layout(LAYOUT_COMMON));
        assert!(is_compute_layout(LAYOUT_UNORDERED_ACCESS));
        assert!(is_compute_layout(LAYOUT_SHADER_RESOURCE));
        assert!(is_compute_layout(LAYOUT_COPY_DEST));
        assert!(is_compute_layout(LAYOUT_COMPUTE_UNORDERED_ACCESS));
        assert!(!is_compute_layout(LAYOUT_RENDER_TARGET));
        assert!(!is_compute_layout(LAYOUT_DEPTH_STENCIL_WRITE));
        assert!(!is_compute_layout(LAYOUT_DEPTH_STENCIL_READ));
        assert!(!is_compute_layout(LAYOUT_RESOLVE_DEST));
    }

    /// The rule of [`scope_cut`] in two passes: the whole list against the
    /// previous lists, then its own accesses added.
    fn scope_cut_in_two_passes(scope: &mut std::collections::HashMap<usize, bool>, named: &[(usize, bool, bool)]) -> bool {
        let cut = named.iter().any(|(t, before_none, _)| scope.get(t).is_some_and(|after_none| *after_none || *before_none));
        if cut {
            scope.clear();
        }
        for &(t, _, after_none) in named {
            *scope.entry(t).or_insert(false) |= after_none;
        }
        cut
    }

    #[test]
    fn scope_cut_matches_the_two_pass_rule_over_random_lists() {
        // xorshift64: the same lists on every run.
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move |below: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 16) % below
        };
        let (mut cuts, mut kept) = (0, 0);
        for _ in 0..200 {
            let mut one = std::collections::HashMap::new();
            let mut two = std::collections::HashMap::new();
            for _ in 0..40 {
                // Up to 12 of 48 textures, each once, in a random order.
                let mut textures: Vec<usize> = (0..48).collect();
                let named: Vec<(usize, bool, bool)> = (0..next(13))
                    .map(|_| {
                        let t = textures.swap_remove(next(textures.len() as u64) as usize);
                        (t, next(12) == 0, next(12) == 0)
                    })
                    .collect();
                let cut = scope_cut(&mut one, named.iter().copied());
                assert_eq!(cut, scope_cut_in_two_passes(&mut two, &named), "{named:?}");
                assert_eq!(one, two, "{named:?}");
                if cut { cuts += 1 } else { kept += 1 }
            }
        }
        assert!(cuts > 100 && kept > 100, "both outcomes must be tried: {cuts} cuts, {kept} without");
    }

    #[test]
    fn a_cut_found_at_the_last_texture_keeps_only_this_lists_accesses() {
        let mut scope = std::collections::HashMap::new();
        assert!(!scope_cut(&mut scope, [(1, false, false), (2, false, true)]));
        // 1 and 3 are added before 2 shows the cut; 1's entry of the old
        // scope must not leak its state, nor 2's its SyncAfter NONE.
        assert!(scope_cut(&mut scope, [(1, false, true), (3, false, false), (2, false, false)]));
        assert_eq!(scope, std::collections::HashMap::from([(1, true), (3, false), (2, false)]));
    }
    fn tex(resource: usize, sub: u32, from: u32, to: u32, flags: u32) -> Texture {
        Texture {
            sync: [from, to],
            access: [from, to],
            layout: [from, to],
            resource: resource as *mut core::ffi::c_void,
            sub: [sub, 0, 0, 0, 0, 0],
            flags,
        }
    }

    /// [`tex`] with a whole subresource range of its own.
    fn ranged(resource: usize, sub: [u32; 6], from: u32, to: u32, flags: u32) -> Texture {
        Texture {
            sync: [from, to],
            access: [from, to],
            layout: [from, to],
            resource: resource as *mut core::ffi::c_void,
            sub,
            flags,
        }
    }

    /// Runs [`zeroed_batch`] on a fresh scratch and hands out copies of its
    /// three outputs, so the assertions read typed values.
    fn batch(textures: &[Texture], zeroed: &[usize]) -> (Vec<Texture>, Vec<Texture>, Vec<usize>) {
        let mut scratch = BatchScratch::new();
        zeroed_batch(textures, zeroed, &mut scratch);
        (scratch.first.clone(), scratch.then.clone(), scratch.cleared.clone())
    }

    /// A resource named again after its discard-into-read entry: cleared
    /// once in RENDER_TARGET, the intermediate entries dropped (they would
    /// transition it out of RENDER_TARGET, from a layout it is not in),
    /// and restored straight to the layout its last entry names.
    /// Unrelated entries pass through untouched; a different subresource
    /// range of the same resource never collapses.
    #[test]
    fn a_resource_named_twice_is_cleared_once_and_restored_to_its_final_layout() {
        let textures = [
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            tex(0x1000, 0, LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0),
            tex(0x2000, 0, LAYOUT_UNDEFINED, 4, 0),
            tex(0x1000, 0, LAYOUT_COPY_SOURCE, LAYOUT_GENERIC_READ, 0),
            tex(0x1000, 1, LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0),
        ];
        let (first, then, cleared) = batch(&textures, &[0]);
        assert_eq!(cleared, [0], "one clear, at the picked entry");
        assert_eq!(first.len(), 3, "both later same-range entries dropped, the rest kept");
        assert_eq!(first[0].layout, [LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET]);
        assert_eq!(first[0].access[1], ACCESS_RENDER_TARGET);
        assert_eq!(first[0].sync[1], SYNC_RENDER_TARGET);
        assert_eq!(first[1].resource as usize, 0x2000, "the unrelated entry passes through");
        assert_eq!(first[1].layout, textures[2].layout);
        assert_eq!(first[2].sub, textures[4].sub, "another subresource range is not collapsed");
        assert_eq!(first[2].layout, textures[4].layout);
        assert_eq!(then.len(), 1);
        assert_eq!(then[0].layout, [LAYOUT_RENDER_TARGET, LAYOUT_GENERIC_READ], "restored to the final layout");
        assert_eq!(then[0].sync[1], textures[3].sync[1]);
        assert_eq!(then[0].access[1], textures[3].access[1]);
    }

    /// The common case is unchanged: a picked entry named nowhere else is
    /// retargeted, cleared, and restored to its own layout.
    #[test]
    fn a_resource_named_once_keeps_its_whole_batch() {
        let textures = [
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            tex(0x2000, 0, LAYOUT_UNDEFINED, LAYOUT_COPY_SOURCE, 0),
        ];
        let (first, then, cleared) = batch(&textures, &[0]);
        assert_eq!(cleared, [0]);
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].layout, [LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET]);
        assert_eq!(first[1].layout, textures[1].layout);
        assert_eq!(then.len(), 1);
        assert_eq!(then[0].layout, [LAYOUT_RENDER_TARGET, LAYOUT_SHADER_RESOURCE]);
    }

    /// The overlap predicate: the whole meets every range; two singles meet
    /// only at the same index; a single meets a range without the mip count;
    /// two ranges meet where their mip and slice spans cross.
    #[test]
    fn ranges_overlap_is_whole_and_index_and_span() {
        let whole = WHOLE;
        let s0 = [0, 0, 0, 0, 0, 0];
        let s1 = [1, 0, 0, 0, 0, 0];
        let r12 = [1, 2, 0, 2, 0, 1];
        assert!(ranges_overlap(whole, s1));
        assert!(ranges_overlap(s1, whole));
        assert!(!ranges_overlap(s0, s1), "two different singles are different subresources");
        assert!(ranges_overlap([0, 0, 0, 1, 0, 1], s0), "singles of one index meet whatever the rest of their arrays carry");
        assert!(!ranges_overlap(s0, [1, 0, 0, 1, 0, 1]), "singles of distinct indices do not meet");
        assert!(ranges_overlap(s1, s1));
        assert!(ranges_overlap(s1, r12), "a single cannot be placed against a range without the mip count");
        assert!(ranges_overlap(r12, [2, 2, 1, 2, 0, 1]), "mips 1-2 slices 0-1 meet mips 2-3 slices 1-2");
        assert!(!ranges_overlap(r12, [3, 1, 2, 1, 0, 1]), "mips 1-2 slices 0-1 meet neither mip 3 slice 2");
        assert!(ranges_overlap(r12, r12));
    }

    /// A whole range picked, named again later by a single subresource: the
    /// ranges overlap without being equal, so the batch stays as the title
    /// stated it â€” no clear, no rewrite, no restore ([`zeroed_batch`]).
    #[test]
    fn an_overlapping_later_range_leaves_the_batch_as_the_title_stated() {
        let textures = [
            ranged(0x1000, WHOLE, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            tex(0x1000, 0, LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0),
            tex(0x2000, 0, LAYOUT_UNDEFINED, LAYOUT_COPY_SOURCE, 0),
        ];
        let (first, then, cleared) = batch(&textures, &[0]);
        assert!(cleared.is_empty(), "the overlap leaves no clear");
        assert!(then.is_empty(), "the overlap leaves no restore");
        assert_eq!(first.len(), 3);
        for (kept, stated) in first.iter().zip(&textures) {
            assert_eq!(kept.layout, stated.layout, "the batch is as the title stated it");
            assert_eq!(kept.access, stated.access);
            assert_eq!(kept.sync, stated.sync);
            assert_eq!(kept.resource, stated.resource);
            assert_eq!(kept.sub, stated.sub);
        }
    }

    /// Two ranges of one resource that cross â€” mips 1-2 of slices 0-1 and
    /// mips 2-3 of slices 1-2 meet at mip 2, slice 1 â€” leave the batch as
    /// the title stated it; ranges that do not cross still collapse into
    /// the picked entry.
    #[test]
    fn crossing_ranges_leave_the_batch_and_disjoint_ones_collapse() {
        let crossing = [2, 2, 1, 2, 0, 1];
        let apart = [3, 1, 2, 1, 0, 1];
        let picked = [1, 2, 0, 2, 0, 1];
        let textures = [
            ranged(0x1000, picked, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            ranged(0x1000, crossing, LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0),
        ];
        let (first, then, cleared) = batch(&textures, &[0]);
        assert!(cleared.is_empty(), "the crossing leaves no clear");
        assert!(then.is_empty(), "the crossing leaves no restore");
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].layout, textures[0].layout);
        assert_eq!(first[1].layout, textures[1].layout);
        let textures = [
            ranged(0x1000, picked, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            ranged(0x1000, apart, LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0),
            ranged(0x1000, picked, LAYOUT_COPY_SOURCE, LAYOUT_GENERIC_READ, 0),
        ];
        let (first, then, cleared) = batch(&textures, &[0]);
        assert_eq!(cleared, vec![0], "the disjoint range does not leave the batch");
        assert_eq!(first.len(), 2, "the equal later entry dropped, the disjoint one kept");
        assert_eq!(first[0].layout, [LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET]);
        assert_eq!(first[1].sub, apart, "the disjoint range passes through");
        assert_eq!(then.len(), 1);
        assert_eq!(then[0].layout, [LAYOUT_RENDER_TARGET, LAYOUT_GENERIC_READ]);
    }

    /// A single subresource against a later range of mips and slices: the
    /// index cannot be placed against the range without the texture's mip
    /// count, so it is taken to meet it and the batch stays as stated.
    #[test]
    fn a_single_subresource_against_a_later_range_is_taken_to_meet_it() {
        let textures = [
            tex(0x1000, 5, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            ranged(0x1000, [1, 2, 0, 2, 0, 1], LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0),
        ];
        let (first, then, cleared) = batch(&textures, &[0]);
        assert!(cleared.is_empty());
        assert!(then.is_empty());
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].layout, textures[0].layout);
        assert_eq!(first[1].layout, textures[1].layout);
    }

    /// The single form names one index and ignores the rest of its array
    /// ([`subresource_in_range`]), so two singles of one resource with
    /// different arrays but the same index meet: the pick is not injected,
    /// the batch stands as the title stated it â€” no clear, no restore, and
    /// the later entry's shader-read-to-copy-source stands against the
    /// layout the resource is actually in ([`zeroed_batch`]).
    #[test]
    fn two_singles_of_one_index_leave_the_batch_as_the_title_stated() {
        let textures = [
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            ranged(0x1000, [0, 0, 0, 1, 0, 1], LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0),
        ];
        let (first, then, cleared) = batch(&textures, &[0]);
        assert!(cleared.is_empty(), "the same-index single leaves no clear");
        assert!(then.is_empty(), "the same-index single leaves no restore");
        assert_eq!(first.len(), 2);
        for (kept, stated) in first.iter().zip(&textures) {
            assert_eq!(kept.layout, stated.layout, "the batch is as the title stated it");
            assert_eq!(kept.access, stated.access);
            assert_eq!(kept.sync, stated.sync);
            assert_eq!(kept.resource, stated.resource);
            assert_eq!(kept.sub, stated.sub);
        }
    }

    /// The boundary: singles of distinct indices are different
    /// subresources, so the pick still collapses â€” index 0 cleared in
    /// RENDER_TARGET and restored to its own layout, index 1's entry
    /// passing through as stated ([`zeroed_batch`]).
    #[test]
    fn singles_of_distinct_indices_still_collapse() {
        let textures = [
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            ranged(0x1000, [1, 0, 0, 1, 0, 1], LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0),
        ];
        let (first, then, cleared) = batch(&textures, &[0]);
        assert_eq!(cleared, [0], "distinct indices do not meet: the pick stands");
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].layout, [LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET]);
        assert_eq!(first[1].layout, textures[1].layout);
        assert_eq!(then.len(), 1);
        assert_eq!(then[0].layout, [LAYOUT_RENDER_TARGET, LAYOUT_SHADER_RESOURCE]);
    }

    /// Both overlapping entries picked: a whole range and a single
    /// subresource of one resource, both discarded into a read layout.
    /// The first sees the later overlap and the second sees the earlier
    /// one, so neither is injected â€” no clear, no restore, and every
    /// barrier stands as the title stated it ([`zeroed_batch`]).
    #[test]
    fn both_overlapping_entries_in_the_set_leave_the_batch_as_the_title_stated() {
        let textures = [
            ranged(0x1000, WHOLE, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
        ];
        let (first, then, cleared) = batch(&textures, &[0, 1]);
        assert!(cleared.is_empty(), "the overlap leaves no clear");
        assert!(then.is_empty(), "the overlap leaves no restore");
        assert_eq!(first.len(), 2);
        for (kept, stated) in first.iter().zip(&textures) {
            assert_eq!(kept.layout, stated.layout, "the batch is as the title stated it");
            assert_eq!(kept.access, stated.access);
            assert_eq!(kept.sync, stated.sync);
            assert_eq!(kept.resource, stated.resource);
            assert_eq!(kept.sub, stated.sub);
        }
    }

    /// A picked entry whose overlapping range comes first and is no
    /// candidate itself: the symmetric check still sees it, so the batch
    /// stays as the title stated it.
    #[test]
    fn an_overlapping_earlier_range_leaves_the_batch_as_the_title_stated() {
        let textures = [
            ranged(0x1000, WHOLE, LAYOUT_UNDEFINED, LAYOUT_COPY_SOURCE, 0),
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
        ];
        let (first, then, cleared) = batch(&textures, &[1]);
        assert!(cleared.is_empty(), "the earlier overlap leaves no clear");
        assert!(then.is_empty(), "the earlier overlap leaves no restore");
        assert_eq!(first.len(), 2);
        for (kept, stated) in first.iter().zip(&textures) {
            assert_eq!(kept.layout, stated.layout, "the batch is as the title stated it");
            assert_eq!(kept.access, stated.access);
            assert_eq!(kept.sync, stated.sync);
            assert_eq!(kept.resource, stated.resource);
            assert_eq!(kept.sub, stated.sub);
        }
    }

    /// When the clears' view slots cannot be reserved, the injection drops:
    /// the title's own batch stands with nothing cleared and nothing
    /// restored, never a transition through RENDER_TARGET as though the
    /// clear had happened ([`zero_plan`]). Nothing to reserve: the
    /// injection stands without a reservation.
    #[test]
    fn a_failed_view_reserve_leaves_the_batch_as_the_title_stated() {
        let textures = [
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            tex(0x2000, 0, LAYOUT_UNDEFINED, LAYOUT_COPY_SOURCE, 0),
        ];
        let mut scratch = BatchScratch::new();
        assert!(
            zero_plan(&textures, &[0], 16, |_| Err(()), &mut scratch).is_none(),
            "the reserve failure drops the injection"
        );
        assert!(zero_plan(&textures, &[0], 16, |_| Ok(()), &mut scratch).is_some());
        assert_eq!(scratch.cleared, vec![0]);
        assert_eq!(scratch.then.len(), 1);
        assert_eq!(scratch.first[0].layout, [LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET]);
        let calls = std::cell::Cell::new(0);
        zero_plan(&textures, &[0], 0, |_| {
            calls.set(calls.get() + 1);
            Ok(())
        }, &mut scratch)
        .unwrap();
        assert_eq!(calls.get(), 0, "nothing to reserve: no reservation is made");
    }

    /// A failed plan after a planned one carries no stale state: the failure
    /// empties the scratch's clears and restores, so the caller's "nothing
    /// cleared, nothing restored" does not pick up the last call's
    /// ([`zero_plan`]). Without that emptying the next call would clear the
    /// last call's picks a second time and record its restores.
    #[test]
    fn a_failed_plan_after_a_planned_one_carries_no_stale_state() {
        let planned = [tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1)];
        let failed = [tex(0x2000, 0, LAYOUT_UNDEFINED, LAYOUT_COPY_SOURCE, 0)];
        let mut scratch = BatchScratch::new();
        assert!(zero_plan(&planned, &[0], 0, |_| Ok(()), &mut scratch).is_some());
        assert_eq!(scratch.cleared, vec![0], "the planned call clears its pick");
        assert!(zero_plan(&failed, &[0], 16, |_| Err(()), &mut scratch).is_none());
        assert!(scratch.cleared.is_empty(), "the failure leaves no clear behind");
        assert!(scratch.then.is_empty(), "the failure leaves no restore behind");
        assert!(scratch.first.is_empty(), "the failure leaves no rewritten entries behind");
    }

    /// A call that takes a texture into use and lets it go again may take
    /// another of the same memory into use behind it: the first is given no
    /// zeros, which would land in the second.
    #[test]
    fn a_texture_the_call_lets_go_again_is_given_no_zeros() {
        let textures = [
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            tex(0x1000, 0, LAYOUT_SHADER_RESOURCE, LAYOUT_UNDEFINED, 0),
            tex(0x2000, 0, LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS, 1),
        ];
        let (first, then, cleared) = batch(&textures, &[0, 2]);
        assert_eq!(cleared, [2]);
        assert_eq!(first.iter().map(|t| t.layout).collect::<Vec<_>>(), [
            [LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE],
            [LAYOUT_SHADER_RESOURCE, LAYOUT_UNDEFINED],
            [LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET],
        ]);
        assert_eq!(then.iter().map(|t| t.resource as usize).collect::<Vec<_>>(), [0x2000]);
        let (mut there, mut back) = (Vec::new(), Vec::new());
        copied_batch(&textures, &[0, 2], &mut there, &mut back);
        assert_eq!(there.iter().map(|t| t.resource as usize).collect::<Vec<_>>(), [0x2000]);
        assert_eq!(back.len(), 1);
    }

    /// The copies' barriers leave from and return to where the title's
    /// chain of the texture ends, once for a texture named twice, and wait
    /// for all work ahead; a range that overlaps another gets none.
    #[test]
    fn zeros_are_copied_in_behind_the_titles_batch() {
        let textures = [
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS, 1),
            tex(0x1000, 0, LAYOUT_UNORDERED_ACCESS, LAYOUT_GENERIC_READ, 0),
            tex(0x2000, 0, LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS, 1),
            ranged(0x2000, WHOLE, LAYOUT_UNORDERED_ACCESS, LAYOUT_GENERIC_READ, 0),
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_GENERIC_READ, 1),
        ];
        let (mut there, mut back) = (Vec::new(), Vec::new());
        copied_batch(&textures, &[0, 2, 4], &mut there, &mut back);
        assert_eq!((there.len(), back.len()), (1, 1));
        let (there, back) = (there[0], back[0]);
        assert_eq!((there.resource as usize, back.resource as usize), (0x1000, 0x1000));
        assert_eq!((there.layout, back.layout), ([LAYOUT_GENERIC_READ, LAYOUT_COPY_DEST], [LAYOUT_COPY_DEST, LAYOUT_GENERIC_READ]));
        assert_eq!((there.sync, back.sync), ([SYNC_ALL, SYNC_COPY], [SYNC_COPY, textures[4].sync[1]]));
        assert_eq!((there.access[1], back.access), (ACCESS_COPY_DEST, [ACCESS_COPY_DEST, textures[4].access[1]]));
        assert_eq!((there.flags, back.flags), (0, 0), "the zeros are not discarded");
    }

    /// The copied barriers use the per-thread buffers already warmed by the
    /// zeroed batch: the before-copy vector is cleared, while restore barriers
    /// append after the zeroed entries already in the second batch.
    #[test]
    fn copied_batches_reuse_scratch_after_warmup() {
        let textures = [
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS, 1),
            tex(0x2000, 0, LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS, 1),
        ];
        let restore = tex(0x3000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 0);
        let mut scratch = BatchScratch::new();

        scratch.split(textures.len(), 1);
        scratch.then.push(restore);
        scratch.first.push(restore);
        copied_batch(&textures, &[0, 1], &mut scratch.first, &mut scratch.then);
        assert_eq!(scratch.first.len(), 2);
        assert_ne!(scratch.first[0].resource as usize, 0x3000);
        assert_eq!(scratch.then.len(), 3);
        assert_eq!(scratch.then[0].resource as usize, 0x3000);
        let first_ptr = scratch.first.as_ptr();
        let then_ptr = scratch.then.as_ptr();
        let first_capacity = scratch.first.capacity();
        let then_capacity = scratch.then.capacity();

        scratch.split(textures.len(), 1);
        scratch.then.push(restore);
        scratch.first.push(restore);
        copied_batch(&textures, &[0, 1], &mut scratch.first, &mut scratch.then);
        assert_eq!(scratch.then.len(), 3);
        assert_eq!(scratch.then[0].resource as usize, 0x3000);
        assert_eq!(scratch.first.as_ptr(), first_ptr);
        assert_eq!(scratch.then.as_ptr(), then_ptr);
        assert_eq!(scratch.first.capacity(), first_capacity);
        assert_eq!(scratch.then.capacity(), then_capacity);
    }

    /// Zeros wait for the memory's last use where the title's entry waits
    /// for nothing; a wait the title states stays as it is.
    #[test]
    fn zeros_wait_for_what_used_the_memory_before() {
        let mut entry = tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS, 1);
        for (stated, waits) in [(SYNC_NONE, SYNC_ALL), (SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING)] {
            entry.sync = [stated, SYNC_COMPUTE_SHADING];
            entry.access[0] = ACCESS_NO_ACCESS;
            wait_for_the_memory(&mut entry);
            assert_eq!((entry.sync, entry.access[0]), ([waits, SYNC_COMPUTE_SHADING], ACCESS_NO_ACCESS));
        }
    }

    #[test]
    fn zero_texels_retries_a_failed_allocation_next_frame() {
        let zeros = std::sync::OnceLock::new();
        let failed = std::sync::atomic::AtomicU64::new(0);
        assert_eq!(zero_texels_with(&zeros, &failed, || 0, || None), None);
        let retry = || panic!("retried in the same frame");
        assert_eq!(zero_texels_with(&zeros, &failed, || 0, retry), None);
        assert_eq!(zero_texels_with(&zeros, &failed, || 1, || Some(7)), Some(&7));
    }

    #[test]
    fn zero_texels_reuses_the_buffer_without_reading_the_frame() {
        let zeros = std::sync::OnceLock::new();
        let failed = std::sync::atomic::AtomicU64::new(0);
        let first = zero_texels_with(&zeros, &failed, || 5, || Some(7)).unwrap();
        let frame = || panic!("read the frame");
        let next = zero_texels_with(&zeros, &failed, frame, || panic!("allocated again")).unwrap();
        assert!(std::ptr::eq(first, next));
    }

    #[test]
    fn zero_texels_keeps_newer_failed_frame_across_overlapping_and_spanning_failures() {
        const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
        let zeros = std::sync::OnceLock::new();
        let failed = std::sync::atomic::AtomicU64::new(0);
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();

        let (zeros_ref, failed_ref) = (&zeros, &failed);
        std::thread::scope(|s| {
            let worker = s.spawn(move || {
                let res = zero_texels_with(zeros_ref, failed_ref, || 10, || {
                    entered_tx.send(()).expect("signal frame 10 entry");
                    release_rx.recv_timeout(TIMEOUT).expect("wait for frame 11 failure");
                    None
                });
                assert_eq!(res, None);
            });
            entered_rx.recv_timeout(TIMEOUT).expect("frame 10 worker entered make");
            assert_eq!(zero_texels_with(&zeros, &failed, || 11, || None), None);
            release_tx.send(()).expect("release frame 10 worker");
            worker.join().expect("frame 10 worker completed");
        });

        assert_eq!(zero_texels_with(&zeros, &failed, || 11, || panic!("retried in frame 11")), None);
        assert_eq!(zero_texels_with(&zeros, &failed, || 12, || Some(7)), Some(&7));

        let zeros_span = std::sync::OnceLock::new();
        let failed_span = std::sync::atomic::AtomicU64::new(0);
        let frame = std::sync::atomic::AtomicU64::new(20);
        let clock = || frame.load(std::sync::atomic::Ordering::Relaxed);
        assert_eq!(
            zero_texels_with(&zeros_span, &failed_span, clock, || {
                frame.store(21, std::sync::atomic::Ordering::Relaxed);
                None
            }),
            None
        );
        assert_eq!(
            zero_texels_with(&zeros_span, &failed_span, clock, || panic!("retried in finish frame 21")),
            None
        );
        frame.store(22, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(zero_texels_with(&zeros_span, &failed_span, clock, || Some(9)), Some(&9));
    }

    /// The boxes of a subresource cover each row of each slice once, none
    /// taking more than the buffer of zeros holds.
    #[test]
    fn boxes_of_zeros_cover_a_subresource_once() {
        // 3840x2160 and 160x90x128 of 8 bytes a texel, one row past a
        // buffer, slices larger than it, and a single texel.
        for (height, depth, pitch) in [(2160, 1, 30720), (90, 128, 1280), (1025, 1, 8192), (1100, 3, 8192), (1, 1, 256)] {
            let mut seen = vec![0u8; (height * depth) as usize];
            for [y, z, rows, slices] in zero_boxes(height, depth, pitch) {
                assert!(u64::from(rows) * u64::from(slices) * u64::from(pitch) <= ZERO_TEXELS);
                for z in z..z + slices {
                    for y in y..y + rows {
                        seen[(z * height + y) as usize] += 1;
                    }
                }
            }
            assert!(seen.iter().all(|&n| n == 1), "{height} rows, {depth} slices of {pitch} bytes a row");
        }
        assert_eq!(zero_boxes(2160, 1, 30720).count(), 8);
        assert_eq!(zero_boxes(90, 128, 1280).count(), 2);
    }

    /// Every texture dimension the allocator places a render target in has
    /// a view kind, so no pooled target's clear is silently skipped; a
    /// buffer is no render target.
    #[test]
    fn every_texture_dimension_has_a_render_target_view_kind() {
        use windows::Win32::Graphics::Direct3D12::*;
        assert_eq!(rtv_kind(D3D12_RESOURCE_DIMENSION_TEXTURE1D, false), Some(RtvKind::Texture1D));
        assert_eq!(rtv_kind(D3D12_RESOURCE_DIMENSION_TEXTURE1D, true), Some(RtvKind::Texture1DArray));
        assert_eq!(rtv_kind(D3D12_RESOURCE_DIMENSION_TEXTURE2D, false), Some(RtvKind::Texture2D));
        assert_eq!(rtv_kind(D3D12_RESOURCE_DIMENSION_TEXTURE2D, true), Some(RtvKind::Texture2DArray));
        assert_eq!(rtv_kind(D3D12_RESOURCE_DIMENSION_TEXTURE3D, true), Some(RtvKind::Texture3D));
        assert_eq!(rtv_kind(D3D12_RESOURCE_DIMENSION_BUFFER, false), None);
    }

    /// A barrier recorded before the twin is made still orders it: the list that
    /// makes and writes it may be recorded later and run first.
    #[test]
    fn a_twin_that_is_not_made_yet_is_ordered_too() {
        for scoped in [false, true] {
            assert_eq!(twin_order(false, true, scoped), TwinOrder::Global, "made at its first use, not there yet");
            assert_eq!(twin_order(false, false, scoped), TwinOrder::None, "a texture that never has one");
        }
        for later in [false, true] {
            assert_eq!(twin_order(true, later, false), TwinOrder::Global);
            assert_eq!(twin_order(true, later, true), TwinOrder::Scoped);
        }
    }

    /// Lazy depth-twin barrier classification triggers `In` only when entering
    /// an unordered-access layout from a defined non-UAV layout, `Out` when
    /// leaving unordered access to a defined non-UAV layout, and `None` for
    /// non-UAV barriers, `UNDEFINED` transitions, and UAV-to-UAV barriers.
    #[test]
    fn classify_twin_barrier_matches_depth_uav_rules() {
        let uav_layouts = [
            LAYOUT_UNORDERED_ACCESS,
            LAYOUT_DIRECT_UNORDERED_ACCESS,
            LAYOUT_COMPUTE_UNORDERED_ACCESS,
        ];
        let defined_non_uav = [
            LAYOUT_COMMON,
            LAYOUT_DEPTH_STENCIL_WRITE,
            LAYOUT_DEPTH_STENCIL_READ,
            LAYOUT_SHADER_RESOURCE,
            LAYOUT_GENERIC_READ,
            LAYOUT_COPY_SOURCE,
            LAYOUT_COPY_DEST,
        ];
        for uav in uav_layouts {
            // UNDEFINED -> UAV never copies depth into twin and need not materialise early.
            assert_eq!(classify_twin_barrier([LAYOUT_UNDEFINED, uav]), TwinBarrierCopy::None);
            // UAV -> UNDEFINED never copies twin back to depth.
            assert_eq!(classify_twin_barrier([uav, LAYOUT_UNDEFINED]), TwinBarrierCopy::None);
            // UAV -> UAV stays in UAV (ordered by global barrier once twin exists, no copy).
            for other_uav in uav_layouts {
                assert_eq!(classify_twin_barrier([uav, other_uav]), TwinBarrierCopy::None);
            }
            // Defined non-UAV <-> UAV triggers In / Out respectively.
            for other in defined_non_uav {
                assert_eq!(classify_twin_barrier([other, uav]), TwinBarrierCopy::In);
                assert_eq!(classify_twin_barrier([uav, other]), TwinBarrierCopy::Out);
            }
        }
        // Pure depth/SRV/copy transitions never trigger twin copies or lazy materialisation.
        for &a in &defined_non_uav {
            assert_eq!(classify_twin_barrier([LAYOUT_UNDEFINED, a]), TwinBarrierCopy::None);
            assert_eq!(classify_twin_barrier([a, LAYOUT_UNDEFINED]), TwinBarrierCopy::None);
            for &b in &defined_non_uav {
                assert_eq!(classify_twin_barrier([a, b]), TwinBarrierCopy::None);
            }
        }
    }

    #[test]
    fn orders_indirect_write_filters_non_writing_barriers_and_matches_fused() {
        let g = |sync: [u32; 2], access: [u32; 2]| Global { sync, access };
        // Buffer writes (UAV, COPY_DEST, COMMON) -> indirect/ALL trigger orders_indirect_write.
        assert!(g([SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT], [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT]).from_buffer_write());
        assert!(g([SYNC_COPY, SYNC_ALL], [ACCESS_COPY_DEST, ACCESS_COMMON]).from_buffer_write());
        assert!(g([SYNC_ALL, SYNC_ALL], [ACCESS_COMMON, ACCESS_COMMON]).from_buffer_write());
        // Read-only / RT / DSV / NO_ACCESS do not write buffers.
        assert!(!g([SYNC_ALL, SYNC_ALL], [ACCESS_SHADER_RESOURCE, ACCESS_COMMON]).from_buffer_write());
        assert!(!g([SYNC_ALL, SYNC_ALL], [ACCESS_RENDER_TARGET, ACCESS_COMMON]).from_buffer_write());
        assert!(!g([SYNC_ALL, SYNC_ALL], [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_COMMON]).from_buffer_write());
        assert!(!g([SYNC_ALL, SYNC_ALL], [ACCESS_COPY_SOURCE, ACCESS_COMMON]).from_buffer_write());
        assert!(!g([SYNC_ALL, SYNC_ALL], [ACCESS_NO_ACCESS, ACCESS_COMMON]).from_buffer_write());

        let run_both = |records: &[BufferRecord]| -> (bool, bool) {
            let group = Group { kind: GROUP_BUFFER, count: records.len() as u32, records: records.as_ptr().cast() };
            let mut old = Read::default();
            let mut fast = Read::default();
            read(1, std::ptr::from_ref(&group).cast(), &mut old, false);
            old.normalize_globals();
            read_fused(1, std::ptr::from_ref(&group).cast(), &mut fast, false, false);
            assert_eq!(old.orders_indirect, fast.orders_indirect);
            assert_eq!(old.orders_indirect_write, fast.orders_indirect_write);
            assert_eq!(old.orders_indirect_buffer, fast.orders_indirect_buffer);
            assert_eq!(old.orders_indirect_buffer, old.orders_indirect, "only buffer groups here");
            (old.orders_indirect, old.orders_indirect_write)
        };
        let buf = |sync: [u32; 2], access: [u32; 2]| BufferRecord { sync, access, resource: 0x1000, offset: 0, size: u64::MAX };

        // Culling compute UAV -> ExecuteIndirect closes light stretches.
        assert_eq!(
            run_both(&[buf([SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT], [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT])]),
            (true, true)
        );
        // Copy dest -> ALL closes light stretches.
        assert_eq!(
            run_both(&[buf([SYNC_COPY, SYNC_ALL], [ACCESS_COPY_DEST, ACCESS_COMMON])]),
            (true, true)
        );
        // Read-only SRV -> ALL orders indirect in legacy mode, but cannot publish new writes in light mode.
        assert_eq!(
            run_both(&[buf([SYNC_ALL_SHADING, SYNC_ALL], [ACCESS_SHADER_RESOURCE, ACCESS_COMMON])]),
            (true, false)
        );
        // Non-indirect compute UAV -> compute SRV does neither.
        assert_eq!(
            run_both(&[buf([SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING], [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE])]),
            (false, false)
        );
        // Depth-twin synthetic global barrier (from_buffer = false) never sets orders_indirect_write.
        let mut r_old = Read::default();
        let mut r_fast = Read::default();
        r_old.take_from(FULL, false);
        r_fast.take_fused_from(FULL, false);
        assert!(r_old.orders_indirect && !r_old.orders_indirect_write && !r_old.orders_indirect_buffer);
        assert!(r_fast.orders_indirect && !r_fast.orders_indirect_write);
    }
}

#[cfg(test)]
mod scoped_barrier_tests {
    use super::*;

    fn ptr(addr: usize) -> *mut core::ffi::c_void {
        addr as *mut core::ffi::c_void
    }

    fn tex_entry(
        resource: usize,
        sub: [u32; 6],
        layout: [u32; 2],
        sync: [u32; 2],
        access: [u32; 2],
        flags: u32,
    ) -> Texture {
        Texture { sync, access, layout, resource: ptr(resource), sub, flags }
    }

    #[test]
    fn copy_buffer_barriers_scope_distinct_and_shared_buffers() {
        let a = ptr(0x1000);
        let b = ptr(0x2000);
        let null = core::ptr::null_mut();

        // Distinct source and destination: two scoped buffer barriers before & after.
        let before = plan_copy_buffer_barriers(&[a, a, null], &[b, null], true);
        assert_eq!(
            before,
            vec![
                Buffer {
                    sync: [SYNC_ALL, SYNC_COPY],
                    access: [ACCESS_COMMON, ACCESS_COPY_SOURCE],
                    resource: a,
                    offset: 0,
                    size: u64::MAX,
                },
                Buffer {
                    sync: [SYNC_ALL, SYNC_COPY],
                    access: [ACCESS_COMMON, ACCESS_COPY_DEST],
                    resource: b,
                    offset: 0,
                    size: u64::MAX,
                },
            ]
        );

        let after = plan_copy_buffer_barriers(&[a], &[b, b], false);
        assert_eq!(
            after,
            vec![
                Buffer {
                    sync: [SYNC_COPY, SYNC_ALL],
                    access: [ACCESS_COPY_SOURCE, ACCESS_COMMON],
                    resource: a,
                    offset: 0,
                    size: u64::MAX,
                },
                Buffer {
                    sync: [SYNC_COPY, SYNC_ALL],
                    access: [ACCESS_COPY_DEST, ACCESS_COMMON],
                    resource: b,
                    offset: 0,
                    size: u64::MAX,
                },
            ]
        );

        // Same buffer in both sources and dests must never combine COPY_SOURCE | COPY_DEST
        // on AccessAfter (Enhanced Barriers forbid combining write access with another bit).
        let both_before = plan_copy_buffer_barriers(&[a], &[a], true);
        assert_eq!(
            both_before,
            vec![Buffer {
                sync: [SYNC_ALL, SYNC_COPY],
                access: [ACCESS_COMMON, ACCESS_COMMON],
                resource: a,
                offset: 0,
                size: u64::MAX,
            }]
        );
        let both_after = plan_copy_buffer_barriers(&[a], &[a], false);
        assert_eq!(
            both_after,
            vec![Buffer {
                sync: [SYNC_COPY, SYNC_ALL],
                access: [ACCESS_COMMON, ACCESS_COMMON],
                resource: a,
                offset: 0,
                size: u64::MAX,
            }]
        );

        // Same-buffer bounce sequence used by `copy_owned` when `Arc::ptr_eq(&from, &to)`.
        let bounce_before = plan_copy_buffer_barriers(&[a], &[], true);
        let bounce_mid = plan_copy_buffer_between(a);
        let bounce_after = plan_copy_buffer_barriers(&[], &[a], false);
        assert_eq!(bounce_before.len(), 1);
        assert_eq!(bounce_before[0].access, [ACCESS_COMMON, ACCESS_COPY_SOURCE]);
        assert_eq!(
            bounce_mid,
            Buffer {
                sync: [SYNC_COPY, SYNC_COPY],
                access: [ACCESS_COPY_SOURCE, ACCESS_COPY_DEST],
                resource: a,
                offset: 0,
                size: u64::MAX,
            }
        );
        assert_eq!(bounce_after.len(), 1);
        assert_eq!(bounce_after[0].access, [ACCESS_COPY_DEST, ACCESS_COMMON]);
    }

    #[test]
    fn clamp_after_and_uav_buffer_barriers_and_compute_mapping() {
        let a = ptr(0x3000);
        let b = ptr(0x4000);

        let clamp = plan_clamp_after_buffer(a);
        assert_eq!(
            clamp,
            Buffer {
                sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
                resource: a,
                offset: 0,
                size: u64::MAX,
            }
        );
        assert_eq!(compute_buffer(clamp), clamp);

        let uavs = plan_uav_buffer_barriers(
            &[a, b, a, core::ptr::null_mut()],
            [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
        );
        assert_eq!(
            uavs,
            vec![
                Buffer {
                    sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
                    access: [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS],
                    resource: a,
                    offset: 0,
                    size: u64::MAX,
                },
                Buffer {
                    sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
                    access: [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS],
                    resource: b,
                    offset: 0,
                    size: u64::MAX,
                },
            ]
        );

        // Compute-queue mapping strips graphics-only bits cleanly.
        let gfx_buf = Buffer {
            sync: [SYNC_ALL_SHADING, SYNC_COPY],
            access: [0x1 /* VERTEX_BUFFER */, ACCESS_COPY_SOURCE],
            resource: a,
            offset: 0,
            size: u64::MAX,
        };
        assert_eq!(
            compute_buffer(gfx_buf),
            Buffer {
                sync: [SYNC_ALL, SYNC_COPY],
                access: [ACCESS_COMMON, ACCESS_COPY_SOURCE],
                resource: a,
                offset: 0,
                size: u64::MAX,
            }
        );
    }

    #[test]
    fn layout_sync_access_narrows_single_purpose_layouts_and_preserves_legacy_when_off() {
        assert_eq!(layout_sync_access(LAYOUT_UNDEFINED), (SYNC_NONE, ACCESS_NO_ACCESS));
        assert_eq!(layout_sync_access(LAYOUT_RENDER_TARGET), (SYNC_RENDER_TARGET, ACCESS_RENDER_TARGET));
        assert_eq!(
            layout_sync_access(LAYOUT_UNORDERED_ACCESS),
            (SYNC_ALL_SHADING | SYNC_CLEAR_UNORDERED_ACCESS_VIEW, ACCESS_UNORDERED_ACCESS)
        );
        assert_eq!(
            layout_sync_access(LAYOUT_DIRECT_UNORDERED_ACCESS),
            (SYNC_ALL_SHADING | SYNC_CLEAR_UNORDERED_ACCESS_VIEW, ACCESS_UNORDERED_ACCESS)
        );
        assert_eq!(
            layout_sync_access(LAYOUT_COMPUTE_UNORDERED_ACCESS),
            (SYNC_COMPUTE_SHADING | SYNC_CLEAR_UNORDERED_ACCESS_VIEW, ACCESS_UNORDERED_ACCESS)
        );
        assert_eq!(
            layout_sync_access(LAYOUT_DEPTH_STENCIL_WRITE),
            (SYNC_DEPTH_STENCIL, ACCESS_DEPTH_STENCIL_WRITE | ACCESS_DEPTH_STENCIL_READ)
        );
        assert_eq!(
            layout_sync_access(LAYOUT_DEPTH_STENCIL_READ),
            (SYNC_DEPTH_STENCIL, ACCESS_DEPTH_STENCIL_READ)
        );
        assert_eq!(layout_sync_access(LAYOUT_SHADER_RESOURCE), (SYNC_ALL_SHADING, ACCESS_SHADER_RESOURCE));
        assert_eq!(layout_sync_access(LAYOUT_COMPUTE_SHADER_RESOURCE), (SYNC_COMPUTE_SHADING, ACCESS_SHADER_RESOURCE));
        assert_eq!(layout_sync_access(LAYOUT_COPY_SOURCE), (SYNC_COPY, ACCESS_COPY_SOURCE));
        assert_eq!(layout_sync_access(LAYOUT_DIRECT_COPY_SOURCE), (SYNC_COPY, ACCESS_COPY_SOURCE));
        assert_eq!(layout_sync_access(LAYOUT_COMPUTE_COPY_SOURCE), (SYNC_COPY, ACCESS_COPY_SOURCE));
        assert_eq!(layout_sync_access(LAYOUT_COPY_DEST), (SYNC_COPY, ACCESS_COPY_DEST));
        assert_eq!(layout_sync_access(LAYOUT_DIRECT_COPY_DEST), (SYNC_COPY, ACCESS_COPY_DEST));
        assert_eq!(layout_sync_access(LAYOUT_COMPUTE_COPY_DEST), (SYNC_COPY, ACCESS_COPY_DEST));
        assert_eq!(layout_sync_access(LAYOUT_RESOLVE_SOURCE), (SYNC_RESOLVE, ACCESS_RESOLVE_SOURCE));
        assert_eq!(layout_sync_access(LAYOUT_RESOLVE_DEST), (SYNC_RESOLVE, ACCESS_RESOLVE_DEST));
        assert_eq!(layout_sync_access(LAYOUT_SHADING_RATE_SOURCE), (SYNC_PIXEL_SHADING, ACCESS_SHADING_RATE_SOURCE));

        // Multi-access and unknown layouts stay conservative `(SYNC_ALL, ACCESS_COMMON)`.
        for multi in [
            LAYOUT_COMMON,
            LAYOUT_DIRECT_COMMON,
            LAYOUT_COMPUTE_COMMON,
            LAYOUT_GENERIC_READ,
            LAYOUT_DIRECT_GENERIC_READ,
            LAYOUT_COMPUTE_GENERIC_READ,
            99,
        ] {
            assert_eq!(layout_sync_access(multi), (SYNC_ALL, ACCESS_COMMON), "layout {multi}");
        }

        // `around_raw` with `scoped = false` keeps exact legacy `(SYNC_ALL, ACCESS_COMMON)`.
        let [legacy_to, legacy_back] = around_raw(ptr(0x5000), WHOLE, LAYOUT_RENDER_TARGET, ACCESS_COPY_SOURCE, false);
        assert_eq!(legacy_to.sync, [SYNC_ALL, SYNC_COPY]);
        assert_eq!(legacy_to.access, [ACCESS_COMMON, ACCESS_COPY_SOURCE]);
        assert_eq!(legacy_back.sync, [SYNC_COPY, SYNC_ALL]);
        assert_eq!(legacy_back.access, [ACCESS_COPY_SOURCE, ACCESS_COMMON]);

        // `around_raw` with `scoped = true` narrows RENDER_TARGET outer sides.
        let [scoped_to, scoped_back] = around_raw(ptr(0x5000), WHOLE, LAYOUT_RENDER_TARGET, ACCESS_COPY_SOURCE, true);
        assert_eq!(scoped_to.sync, [SYNC_RENDER_TARGET, SYNC_COPY]);
        assert_eq!(scoped_to.access, [ACCESS_RENDER_TARGET, ACCESS_COPY_SOURCE]);
        assert_eq!(scoped_to.layout, [LAYOUT_RENDER_TARGET, LAYOUT_COPY_SOURCE]);
        assert_eq!(scoped_back.sync, [SYNC_COPY, SYNC_RENDER_TARGET]);
        assert_eq!(scoped_back.access, [ACCESS_COPY_SOURCE, ACCESS_RENDER_TARGET]);
        assert_eq!(scoped_back.layout, [LAYOUT_COPY_SOURCE, LAYOUT_RENDER_TARGET]);
    }

    #[test]
    fn around_unordered_access_goes_through_common() {
        let [to, back] = around_raw(std::ptr::null_mut(), WHOLE, LAYOUT_COMMON, ACCESS_UNORDERED_ACCESS, false);
        assert_eq!(to.layout, [0, 3], "COMMON to UNORDERED_ACCESS");
        assert_eq!(to.sync, [0x1, 0x80], "ALL, then COMPUTE_SHADING");
        assert_eq!(to.access, [0, 0x10], "COMMON, then UNORDERED_ACCESS");
        assert_eq!(back.layout, [3, 0], "UNORDERED_ACCESS back to COMMON");
        assert_eq!(back.sync, [0x80, 0x1], "COMPUTE_SHADING, then ALL");
        assert_eq!(back.access, [0x10, 0], "UNORDERED_ACCESS, then COMMON");
        assert_eq!((to.sub, back.sub), (WHOLE, WHOLE));
        let [copy, _] = around_raw(std::ptr::null_mut(), WHOLE, LAYOUT_COMMON, ACCESS_COPY_SOURCE, false);
        assert_eq!((copy.layout, copy.sync), ([0, 7], [0x1, 0x200]));
    }

    #[test]
    fn copy_texture_same_layout_between_and_holds_uav_rules() {
        let tex = ptr(0x6000);
        let sub = [2, 0, 0, 0, 0, 0];

        let before_src = plan_copy_texture_same_layout(tex, sub, LAYOUT_COPY_SOURCE, ACCESS_COPY_SOURCE, true);
        assert_eq!(before_src.layout, [LAYOUT_COPY_SOURCE, LAYOUT_COPY_SOURCE]);
        assert_eq!(before_src.sync, [SYNC_COPY, SYNC_COPY]);
        assert_eq!(before_src.access, [ACCESS_COPY_SOURCE, ACCESS_COPY_SOURCE]);

        let before_common = plan_copy_texture_same_layout(tex, WHOLE, LAYOUT_COMMON, ACCESS_COPY_DEST, true);
        assert_eq!(before_common.sync, [SYNC_ALL, SYNC_COPY]);
        assert_eq!(before_common.access, [ACCESS_COMMON, ACCESS_COPY_DEST]);
        let after_common = plan_copy_texture_same_layout(tex, WHOLE, LAYOUT_COMMON, ACCESS_COPY_DEST, false);
        assert_eq!(after_common.sync, [SYNC_COPY, SYNC_ALL]);
        assert_eq!(after_common.access, [ACCESS_COPY_DEST, ACCESS_COMMON]);

        let mid = plan_copy_texture_between(tex, sub, LAYOUT_COMMON);
        assert_eq!(mid.sync, [SYNC_COPY, SYNC_COPY]);
        assert_eq!(mid.access, [ACCESS_COPY_SOURCE, ACCESS_COPY_DEST]);
        assert_eq!(mid.layout, [LAYOUT_COMMON, LAYOUT_COMMON]);

        for ok in [
            LAYOUT_DIRECT_COMMON,
            LAYOUT_COMPUTE_COMMON,
            LAYOUT_UNORDERED_ACCESS,
            LAYOUT_DIRECT_UNORDERED_ACCESS,
            LAYOUT_COMPUTE_UNORDERED_ACCESS,
        ] {
            assert!(holds_uav(ok), "layout {ok} should hold UAV");
        }
        for bad in [
            LAYOUT_UNDEFINED,
            LAYOUT_COMMON,
            LAYOUT_GENERIC_READ,
            LAYOUT_RENDER_TARGET,
            LAYOUT_DEPTH_STENCIL_WRITE,
            LAYOUT_SHADER_RESOURCE,
            LAYOUT_COPY_SOURCE,
            LAYOUT_COPY_DEST,
        ] {
            assert!(!holds_uav(bad), "layout {bad} must not hold UAV");
        }
    }

    #[test]
    fn classify_twin_sync_avoids_global_drains_and_scopes_every_case() {
        let sync = [SYNC_ALL_SHADING, SYNC_ALL_SHADING];
        let sub_partial = [0, 1, 0, 1, 0, 1];

        // Non-UAV -> Non-UAV: neither side touches twins -> no twin barrier.
        assert_eq!(
            classify_twin_sync([LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_SHADER_RESOURCE], sync, false, WHOLE),
            TwinSyncAction::None
        );
        assert_eq!(
            classify_twin_sync([LAYOUT_SHADER_RESOURCE, LAYOUT_DEPTH_STENCIL_WRITE], sync, true, WHOLE),
            TwinSyncAction::None
        );
        assert_eq!(
            classify_twin_sync([LAYOUT_UNDEFINED, LAYOUT_DEPTH_STENCIL_WRITE], [SYNC_NONE, SYNC_DEPTH_STENCIL], false, WHOLE),
            TwinSyncAction::None
        );

        // Out (UAV -> non-UAV): `twin_out` already transitions colour + plane.
        assert_eq!(
            classify_twin_sync([LAYOUT_UNORDERED_ACCESS, LAYOUT_SHADER_RESOURCE], sync, false, WHOLE),
            TwinSyncAction::None
        );
        assert_eq!(
            classify_twin_sync([LAYOUT_UNORDERED_ACCESS, LAYOUT_DEPTH_STENCIL_WRITE], sync, true, WHOLE),
            TwinSyncAction::None
        );

        // In (non-UAV -> UAV): `twin_in` transitions colour, so only optional plane needs UAV sync.
        assert_eq!(
            classify_twin_sync([LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_UNORDERED_ACCESS], sync, false, WHOLE),
            TwinSyncAction::PlaneOnly
        );
        assert_eq!(
            classify_twin_sync([LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_UNORDERED_ACCESS], sync, true, WHOLE),
            TwinSyncAction::PlaneOnly
        );

        // Ranged stencil In/Out (`twin_copy` skips the copy): keep colour+plane UAV sync conservative.
        assert_eq!(
            classify_twin_sync([LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_UNORDERED_ACCESS], sync, true, sub_partial),
            TwinSyncAction::ColourAndPlane
        );
        assert_eq!(
            classify_twin_sync([LAYOUT_UNORDERED_ACCESS, LAYOUT_SHADER_RESOURCE], sync, true, sub_partial),
            TwinSyncAction::ColourAndPlane
        );

        // UAV -> UAV and UNDEFINED <-> UAV require per-twin UAV sync.
        assert_eq!(
            classify_twin_sync([LAYOUT_UNORDERED_ACCESS, LAYOUT_UNORDERED_ACCESS], sync, false, WHOLE),
            TwinSyncAction::ColourAndPlane
        );
        assert_eq!(
            classify_twin_sync([LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS], [SYNC_NONE, SYNC_COMPUTE_SHADING], false, WHOLE),
            TwinSyncAction::ColourAndPlane
        );
        assert_eq!(
            classify_twin_sync([LAYOUT_UNORDERED_ACCESS, LAYOUT_UNDEFINED], [SYNC_COMPUTE_SHADING, SYNC_NONE], false, WHOLE),
            TwinSyncAction::ColourAndPlane
        );

        // No-op sync (`NONE -> NONE`) emits no twin barrier.
        assert_eq!(
            classify_twin_sync([LAYOUT_UNORDERED_ACCESS, LAYOUT_UNORDERED_ACCESS], [SYNC_NONE, SYNC_NONE], true, WHOLE),
            TwinSyncAction::None
        );
    }

    #[test]
    fn merge_texture_runs_coalesces_duplicates_mips_slices_and_whole() {
        let sync = [SYNC_ALL_SHADING, SYNC_ALL_SHADING];
        let access = [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE];
        let layout = [LAYOUT_UNORDERED_ACCESS, LAYOUT_GENERIC_READ];

        // 1. Exact duplicates and WHOLE absorption.
        let mut dups = vec![
            tex_entry(0x1000, [0, 1, 0, 1, 0, 1], layout, sync, access, 0),
            tex_entry(0x1000, [0, 1, 0, 1, 0, 1], layout, sync, access, 0),
            tex_entry(0x1000, WHOLE, layout, sync, access, 0),
            tex_entry(0x1000, [2, 0, 0, 0, 0, 0], layout, sync, access, 0),
        ];
        merge_texture_runs(&mut dups, |_| Some([4, 2, 1]));
        assert_eq!(dups.len(), 1);
        assert_eq!(dups[0].sub, WHOLE);

        // 2. Contiguous explicit mip ranges (forward and reverse) and slice ranges.
        let mut ranges = vec![
            tex_entry(0x1000, [0, 2, 1, 1, 0, 1], layout, sync, access, 0),
            tex_entry(0x1000, [2, 2, 1, 1, 0, 1], layout, sync, access, 0),
            tex_entry(0x1000, [0, 4, 0, 1, 0, 1], layout, sync, access, 0),
        ];
        merge_texture_runs(&mut ranges, |_| Some([4, 3, 1]));
        assert_eq!(ranges.len(), 1);
        assert_eq!(ranges[0].sub, [0, 4, 0, 2, 0, 1]);

        // 3. All 8 single-subresource indices of a 4-mip x 2-slice x 1-plane texture fold to WHOLE.
        let mut singles: Vec<Texture> = (0..8)
            .map(|i| tex_entry(0x2000, [i, 0, 0, 0, 0, 0], layout, sync, access, 0))
            .collect();
        merge_texture_runs(&mut singles, |_| Some([4, 2, 1]));
        assert_eq!(singles.len(), 1);
        assert_eq!(singles[0].sub, WHOLE);

        // 4. Non-mergeable cases stay separate: non-adjacent mips, differing layouts,
        // differing flags, differing resources, interleaved resource, unknown shape.
        let mut keep = vec![
            tex_entry(0x3000, [0, 1, 0, 1, 0, 1], layout, sync, access, 0),
            tex_entry(0x3000, [2, 1, 0, 1, 0, 1], layout, sync, access, 0), // gap at mip 1
            tex_entry(0x3000, [2, 1, 0, 1, 0, 1], [LAYOUT_GENERIC_READ, LAYOUT_COPY_DEST], sync, access, 0),
            tex_entry(0x3000, [2, 1, 0, 1, 0, 1], [LAYOUT_GENERIC_READ, LAYOUT_COPY_DEST], sync, access, 1), // DISCARD
            tex_entry(0x4000, [0, 1, 0, 1, 0, 1], layout, sync, access, 0),
            tex_entry(0x3000, [0, 1, 0, 1, 0, 1], layout, sync, access, 0), // interleaved
        ];
        let expected_len = keep.len();
        merge_texture_runs(&mut keep, |_| Some([4, 1, 1]));
        assert_eq!(keep.len(), expected_len);

        // Unknown shape keeps single-subresource indices intact rather than guessing.
        let mut unknown = vec![
            tex_entry(0x5000, [0, 0, 0, 0, 0, 0], layout, sync, access, 0),
            tex_entry(0x5000, [1, 0, 0, 0, 0, 0], layout, sync, access, 0),
        ];
        merge_texture_runs(&mut unknown, |_| None);
        assert_eq!(unknown.len(), 2);

        // Explicit box with IndexOrFirstMipLevel == u32::MAX (NumMipLevels > 0) is NOT WHOLE.
        assert_eq!(
            merge_adjacent_sub_ranges([ALL_SUBRESOURCES, 1, 0, 1, 0, 1], [0, 1, 0, 1, 0, 1], || Some([4, 1, 1])),
            None
        );
        assert!(!ranges_overlap([ALL_SUBRESOURCES, 1, 0, 1, 0, 1], [0, 1, 0, 1, 0, 1]));
        let (mr, sr) = clear_ranges(4, 2, [ALL_SUBRESOURCES, 1, 0, 1, 0, 1]);
        assert!(mr.is_empty(), "NumMipLevels > 0 at u32::MAX must not clear all mips: {mr:?} {sr:?}");
        // Single-subresource index past mips*slices must not wrap into slice 0.
        let (mr_oob, sr_oob) = clear_ranges(4, 2, [8, 0, 0, 0, 0, 0]);
        assert!(mr_oob.is_empty() && sr_oob.is_empty());
        // Single-subresource mip 0 ([0,0,..]) on a multi-mip texture covers only mip 0, not the chain.
        assert_eq!(clear_ranges(4, 1, [0, 0, 0, 0, 0, 0]), (0..1, 0..1));
        assert!(subresource_in_range([4, 1, 1], [0, 0, 0, 0, 0, 0], 0));
        assert!(!subresource_in_range([4, 1, 1], [0, 0, 0, 0, 0, 0], 1));
    }

    #[test]
    fn typeless_colour_render_targets_resolve_concrete_clear_format_and_are_cleared() {
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL as DEPTH, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET as TARGET,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS as UNORDERED,
        };
        use windows::Win32::Graphics::Dxgi::Common::*;

        // Concrete RTV clear format for typeless colour textures (zero-bit preserving).
        assert_eq!(clear_format(DXGI_FORMAT_R8G8B8A8_TYPELESS.0 as u32), Some(DXGI_FORMAT_R8G8B8A8_UNORM.0 as u32));
        assert_eq!(clear_format(DXGI_FORMAT_B8G8R8A8_TYPELESS.0 as u32), Some(DXGI_FORMAT_B8G8R8A8_UNORM.0 as u32));
        assert_eq!(clear_format(DXGI_FORMAT_R16G16B16A16_TYPELESS.0 as u32), Some(DXGI_FORMAT_R16G16B16A16_FLOAT.0 as u32));
        assert_eq!(clear_format(DXGI_FORMAT_R32_TYPELESS.0 as u32), Some(DXGI_FORMAT_R32_FLOAT.0 as u32));

        // Depth-stencil, 3-channel, and BC typeless formats are never RTV-cleared.
        for unsupported in [
            DXGI_FORMAT_R32G8X24_TYPELESS,
            DXGI_FORMAT_R24G8_TYPELESS,
            DXGI_FORMAT_R32G32B32_TYPELESS,
            DXGI_FORMAT_BC7_TYPELESS,
            DXGI_FORMAT_R8G8B8A8_UNORM,
        ] {
            assert_eq!(clear_format(unsupported.0 as u32), None, "format {unsupported:?}");
        }

        // Pool #1 sRGB+UAV targets (R8G8B8A8_TYPELESS, RT|UAV) are cleared on DISCARD,
        // while depth textures (R32_TYPELESS, DEPTH) remain Taken::Other.
        assert_eq!(
            taken(
                [LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS],
                1,
                TARGET | UNORDERED,
                DXGI_FORMAT_R8G8B8A8_TYPELESS.0 as u32,
                1
            ),
            Some(Taken::Cleared)
        );
        assert_eq!(
            taken(
                [LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE],
                1,
                DEPTH,
                DXGI_FORMAT_R32_TYPELESS.0 as u32,
                1
            ),
            Some(Taken::Other)
        );
    }

    #[test]
    fn pooled_entry_fixup_syncs_all_undefined_takes_and_discards_promoted_rt() {
        // 1. Taken::Written (`UNDEFINED -> RT`, flags=1) with SYNC_NONE gets SYNC_ALL.
        let (mut sync, mut flags) = (SYNC_NONE, 1u32);
        pooled_entry_fixup([LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET], false, &mut sync, &mut flags);
        assert_eq!((sync, flags), (SYNC_ALL, 1));

        // 2. Non-promoted `Taken::Kept` (`UNDEFINED -> UAV`, flags=0) gets SYNC_ALL, keeps flags=0.
        let (mut sync, mut flags) = (SYNC_NONE, 0u32);
        pooled_entry_fixup([LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS], false, &mut sync, &mut flags);
        assert_eq!((sync, flags), (SYNC_ALL, 0));

        // 3. `#6604`-promoted UAV-only texture (`promoted_rt=true`, flags=0) gets BOTH
        // SYNC_ALL and DISCARD (`flags |= 1`) to reset synthetic RT compression metadata.
        let (mut sync, mut flags) = (SYNC_NONE, 0u32);
        pooled_entry_fixup([LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS], true, &mut sync, &mut flags);
        assert_eq!((sync, flags), (SYNC_ALL, 1));

        // 4. Already-synced promoted RT with flags=0 keeps its existing sync and adds DISCARD.
        let (mut sync, mut flags) = (SYNC_COMPUTE_SHADING, 0u32);
        pooled_entry_fixup([LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS], true, &mut sync, &mut flags);
        assert_eq!((sync, flags), (SYNC_COMPUTE_SHADING, 1));

        // 5. Release (`-> UNDEFINED`) or defined-to-defined transitions are untouched.
        let (mut sync, mut flags) = (SYNC_NONE, 0u32);
        pooled_entry_fixup([LAYOUT_RENDER_TARGET, LAYOUT_UNDEFINED], true, &mut sync, &mut flags);
        assert_eq!((sync, flags), (SYNC_NONE, 0));
        pooled_entry_fixup([LAYOUT_RENDER_TARGET, LAYOUT_SHADER_RESOURCE], true, &mut sync, &mut flags);
        assert_eq!((sync, flags), (SYNC_NONE, 0));
    }

    #[test]
    fn skipped_discard_preserves_undefined_to_uav_and_srv_transition_for_rdna2_rdna3() {
        // Every optimization pass (dirty_stages, drop_covered, merge_texture_runs,
        // zeroed_batch, compute_texture) must preserve the UNDEFINED -> UAV/SRV
        // DISCARD layout transition when XIAOHU_DISCARD_ZERO skips the clear, so
        // AMD RDNA 2/3 DCC metadata resets cleanly.
        for (after_layout, after_access, after_sync) in [
            (LAYOUT_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS, SYNC_COMPUTE_SHADING),
            (LAYOUT_DIRECT_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS, SYNC_COMPUTE_SHADING),
            (LAYOUT_GENERIC_READ, ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE, SYNC_PIXEL_SHADING | SYNC_COPY),
            (LAYOUT_DIRECT_GENERIC_READ, ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE, SYNC_PIXEL_SHADING | SYNC_COPY),
        ] {
            let mut sync_before = SYNC_NONE;
            let mut flags = 0u32;
            preserve_skipped_discard_transition([LAYOUT_UNDEFINED, after_layout], &mut sync_before, &mut flags);
            assert_eq!(sync_before, SYNC_ALL, "must wait for overlapping alias-pool members");
            assert_eq!(flags & 1, 1, "must keep D3D12_TEXTURE_BARRIER_FLAG_DISCARD for DCC reset");

            let skipped = Texture {
                sync: [sync_before, after_sync],
                access: [ACCESS_NO_ACCESS, after_access],
                layout: [LAYOUT_UNDEFINED, after_layout],
                resource: 0x3000 as *mut core::ffi::c_void,
                sub: WHOLE,
                flags,
            };

            // 1. DirtyStages::NONE must NEVER prune or strip LAYOUT_UNDEFINED transitions.
            let pruned = dirty_stages::DirtyStages::NONE.prune_texture(skipped);
            assert_eq!(pruned, skipped, "dirty_stages must not alter UNDEFINED -> {after_layout}");

            // 2. drop_covered must classify a list with a skipped texture barrier as has_textures=true
            //    so plan_execute_group never drops it.
            let edges = drop_covered::OnList::default();
            edges.note_barrier(&[], &[skipped]);
            let snap = edges.snapshot();
            assert!(snap.has_textures, "drop_covered must keep lists carrying skipped UNDEFINED transitions");

            // 3. zeroed_batch must keep a skipped sibling UNDEFINED transition intact in scratch.first
            //    when another texture in the same Barrier() call is zeroed.
            let cleared_sibling = Texture {
                sync: [SYNC_ALL, SYNC_COMPUTE_SHADING],
                access: [ACCESS_NO_ACCESS, ACCESS_UNORDERED_ACCESS],
                layout: [LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS],
                resource: 0x4000 as *mut core::ffi::c_void,
                sub: WHOLE,
                flags: 1,
            };
            let mut scratch = BatchScratch::new();
            zeroed_batch(&[skipped, cleared_sibling], &[1], &mut scratch);
            assert_eq!(scratch.first.len(), 2);
            assert_eq!(scratch.first[0], skipped, "skipped sibling must survive zeroed_batch untouched");
            assert_eq!(scratch.first[1].layout, [LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET]);

            // 4. merge_texture_runs must keep the UNDEFINED -> target transition and DISCARD flag.
            let mut run = vec![
                Texture { sub: [0, 1, 0, 1, 0, 1], ..skipped },
                Texture { sub: [1, 1, 0, 1, 0, 1], ..skipped },
            ];
            merge_texture_runs(&mut run, |_| Some([2, 1, 1]));
            assert_eq!(run.len(), 1);
            assert_eq!(run[0].layout, [LAYOUT_UNDEFINED, after_layout]);
            assert_eq!(run[0].flags & 1, 1);
            assert_eq!(run[0].sync[0], SYNC_ALL);

            // 5. compute_texture must preserve LAYOUT_UNDEFINED and DISCARD flag on compute lists.
            let on_compute = compute_texture(skipped);
            assert_eq!(on_compute.layout[0], LAYOUT_UNDEFINED);
            assert_eq!(on_compute.flags & 1, 1);
            assert_eq!(on_compute.sync[0], SYNC_ALL);
        }
    }

    #[test]
    fn window_visibility_orders_its_writes_for_later_consumers() {
        let order = Wait::after_compute("a1f6cdf8874960a9").unwrap().global();
        assert!(order.global_takes() && order.orders_indirect());
        assert_eq!(order.sync, [SYNC_COMPUTE_SHADING, SYNC_ALL]);
        assert_eq!(order.access, [ACCESS_UNORDERED_ACCESS, ACCESS_COMMON]);
        assert!(Wait::after_compute("577248728544d74b").is_none());
    }

    fn transition_for_batch_test(resource: usize) -> Transition {
        Transition {
            resource,
            subresource: u32::MAX,
            before: 0,
            after: 0x80,
        }
    }

    #[test]
    fn transition_runs_split_before_repeated_resources() {
        let all = [
            transition_for_batch_test(1),
            transition_for_batch_test(2),
            transition_for_batch_test(1),
            transition_for_batch_test(3),
            transition_for_batch_test(2),
        ];
        let mut seen = crate::host::FastSet::default();
        let runs: Vec<&[Transition]> = transition_runs(&all, &mut seen).collect();
        assert_eq!(runs, vec![&all[..2], &all[2..]]);
    }

    #[test]
    fn transition_runs_split_only_at_record_limit() {
        let all: Vec<Transition> = (0..MOST_RECORDS as usize + 5)
            .map(transition_for_batch_test)
            .collect();
        let mut seen = crate::host::FastSet::default();
        let runs: Vec<usize> = transition_runs(&all, &mut seen).map(<[Transition]>::len).collect();
        assert_eq!(runs, vec![MOST_RECORDS as usize, 5]);
    }

    #[test]
    fn transition_runs_are_empty_without_transitions() {
        let mut seen = crate::host::FastSet::default();
        assert_eq!(transition_runs(&[], &mut seen).count(), 0);
    }

    #[test]
    fn narrow_indirect_record_before_strips_attachments_and_preserves_invariants() {
        // Direct list: SYNC_ALL / COMMON -> EXECUTE_INDIRECT / COMMON narrows to buffer writers only.
        let all_common = Global {
            sync: [SYNC_ALL, SYNC_EXECUTE_INDIRECT],
            access: [ACCESS_COMMON, ACCESS_COMMON],
        };
        let d = narrow_indirect_record_before(all_common, true).expect("direct narrows");
        assert_eq!(d.sync, [RECORD_SRC_SYNC_DIRECT, SYNC_EXECUTE_INDIRECT]);
        assert_eq!(
            d.access,
            [ACCESS_UNORDERED_ACCESS | ACCESS_COPY_DEST | ACCESS_STREAM_OUTPUT, ACCESS_INDIRECT_ARGUMENT]
        );
        assert!(d.orders_indirect() && d.from_buffer_write() && d.global_takes() && d.targets_cp_read());
        assert!(dirty_stages::valid_sync_access(d.sync[0], d.access[0]));

        // Compute list: only COMPUTE_SHADING | COPY | CLEAR_UAV (no VERTEX/PIXEL/STREAM_OUTPUT).
        let c = narrow_indirect_record_before(all_common, false).expect("compute narrows");
        assert_eq!(c.sync, [RECORD_SRC_SYNC_COMPUTE, SYNC_EXECUTE_INDIRECT]);
        assert_eq!(c.access, [ACCESS_UNORDERED_ACCESS | ACCESS_COPY_DEST, ACCESS_INDIRECT_ARGUMENT]);
        assert!(c.orders_indirect() && c.from_buffer_write() && c.global_takes() && c.targets_cp_read());
        assert!(dirty_stages::valid_sync_access(c.sync[0], c.access[0]));

        // DirtyStages: narrowed barrier leaves COLOR_ATT, DEPTH_ATT, RESOLVE, RT_AS dirty.
        let mut dirty = dirty_stages::DirtyStages::ALL;
        let widened = Global {
            sync: [d.sync[0], SYNC_EXECUTE_INDIRECT | SYNC_COMPUTE_SHADING],
            access: [d.access[0], ACCESS_INDIRECT_ARGUMENT | ACCESS_SHADER_RESOURCE],
        };
        dirty.update_after_global(widened);
        assert!(dirty.contains(dirty_stages::DirtyStages::COLOR_ATT));
        assert!(dirty.contains(dirty_stages::DirtyStages::DEPTH_ATT));
        assert!(dirty.contains(dirty_stages::DirtyStages::RESOLVE));
        assert!(dirty.contains(dirty_stages::DirtyStages::RT_AS));
        assert!(!dirty.contains(dirty_stages::DirtyStages::CS_EXEC));
        assert!(!dirty.contains(dirty_stages::DirtyStages::COPY));

        // Already-narrow compute UAV -> indirect barrier is untouched (never widened).
        let narrow = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
        };
        assert!(narrow_indirect_record_before(narrow, true).is_none());

        // Mixed source stages with attachments strip only the attachment/RTAS bits.
        let mixed_src = Global {
            sync: [SYNC_COMPUTE_SHADING | SYNC_RENDER_TARGET | SYNC_DEPTH_STENCIL, SYNC_EXECUTE_INDIRECT],
            access: [ACCESS_UNORDERED_ACCESS | ACCESS_RENDER_TARGET | ACCESS_DEPTH_STENCIL_WRITE, ACCESS_INDIRECT_ARGUMENT],
        };
        let stripped = narrow_indirect_record_before(mixed_src, true).expect("strips attachments");
        assert_eq!(stripped.sync, [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT]);
        assert_eq!(stripped.access, [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT]);

        // Consumer targets other than strictly EXECUTE_INDIRECT are untouched.
        let also_pixel = Global {
            sync: [SYNC_ALL, SYNC_EXECUTE_INDIRECT | SYNC_PIXEL_SHADING],
            access: [ACCESS_COMMON, ACCESS_COMMON],
        };
        assert!(narrow_indirect_record_before(also_pixel, true).is_none());
        let all_dst = Global {
            sync: [SYNC_ALL, SYNC_ALL],
            access: [ACCESS_COMMON, ACCESS_COMMON],
        };
        assert!(narrow_indirect_record_before(all_dst, true).is_none());
    }

    #[test]
    fn narrow_indirect_record_read_and_fused_match_and_skip_non_buffer() {
        let mut rec = BufferRecord {
            sync: [SYNC_NONE, SYNC_EXECUTE_INDIRECT],
            access: [ACCESS_NO_ACCESS, ACCESS_INDIRECT_ARGUMENT],
            resource: 0x1000,
            offset: 0,
            size: u64::MAX,
        };
        let group = Group {
            kind: GROUP_BUFFER,
            count: 1,
            records: std::ptr::from_ref(&rec).cast(),
        };

        // Default OFF: unchanged SYNC_ALL / ACCESS_COMMON.
        let mut off_old = Read { direct: true, narrow_indirect_clamp: false, ..Default::default() };
        read(1, std::ptr::from_ref(&group).cast(), &mut off_old, false);
        off_old.normalize_globals();
        let mut off_fast = Read { direct: true, narrow_indirect_clamp: false, verify_shadow: true, ..Default::default() };
        read_fused(1, std::ptr::from_ref(&group).cast(), &mut off_fast, false, false);
        assert_eq!(off_old.kept, off_fast.kept);
        assert_eq!(off_old.kept[0].sync, [SYNC_ALL, SYNC_EXECUTE_INDIRECT | SYNC_COMPUTE_SHADING]);
        assert_eq!(off_old.kept[0].access, [ACCESS_COMMON, ACCESS_COMMON]);

        // Enabled ON: narrowed identically across both unfused and fused paths.
        let mut on_old = Read { direct: true, narrow_indirect_clamp: true, ..Default::default() };
        read(1, std::ptr::from_ref(&group).cast(), &mut on_old, false);
        on_old.normalize_globals();
        let mut on_fast = Read { direct: true, narrow_indirect_clamp: true, verify_shadow: true, ..Default::default() };
        read_fused(1, std::ptr::from_ref(&group).cast(), &mut on_fast, false, false);
        assert_eq!(on_old.kept, on_fast.kept);
        assert_eq!(on_old.orders_indirect, on_fast.orders_indirect);
        assert_eq!(on_old.orders_indirect_write, on_fast.orders_indirect_write);
        assert!(on_old.orders_indirect && on_old.orders_indirect_write);
        assert_eq!(on_old.kept[0].sync, [RECORD_SRC_SYNC_DIRECT, SYNC_EXECUTE_INDIRECT | SYNC_COMPUTE_SHADING]);
        assert_eq!(
            on_old.kept[0].access,
            [
                ACCESS_UNORDERED_ACCESS | ACCESS_COPY_DEST | ACCESS_STREAM_OUTPUT,
                ACCESS_INDIRECT_ARGUMENT | ACCESS_SHADER_RESOURCE,
            ]
        );

        // Non-buffer barrier (from_buffer = false, e.g. depth twin) is never narrowed.
        rec.sync = [SYNC_ALL, SYNC_EXECUTE_INDIRECT];
        rec.access = [ACCESS_COMMON, ACCESS_COMMON];
        let mut twin_r = Read { direct: true, narrow_indirect_clamp: true, verify_shadow: true, ..Default::default() };
        twin_r.keep_from(Global { sync: rec.sync, access: rec.access }, false);
        twin_r.normalize_globals();
        assert_eq!(twin_r.kept[0].sync, [SYNC_ALL, SYNC_EXECUTE_INDIRECT | SYNC_COMPUTE_SHADING]);
        assert_eq!(twin_r.kept[0].access, [ACCESS_COMMON, ACCESS_COMMON]);
    }

    #[test]
    fn narrow_buffer_single_none_acquires_and_releases_are_exact_and_valid() {
        // 1. Acquire: SYNC_NONE -> ALL_SHADING / SRV (direct + compute).
        let acq_srv = Global {
            sync: [SYNC_NONE, SYNC_ALL_SHADING],
            access: [ACCESS_NO_ACCESS, ACCESS_SHADER_RESOURCE],
        };
        let (n_dir, k_dir) = narrow_buffer_single_none(acq_srv, true).unwrap();
        assert_eq!(k_dir, NarrowBufferKind::SyncNoneAcq);
        assert_eq!(n_dir.sync, [RECORD_SRC_SYNC_DIRECT, SYNC_ALL_SHADING]);
        assert_eq!(n_dir.access, [BUF_WRITE_ACCESS_DIRECT, ACCESS_SHADER_RESOURCE]);
        assert_eq!(n_dir.sync[0] & NON_BUFFER_WRITER_SYNC, 0);
        assert!(n_dir.global_takes());
        assert!(dirty_stages::valid_sync_access(n_dir.sync[0], n_dir.access[0]));
        assert!(dirty_stages::valid_sync_access(n_dir.sync[1], n_dir.access[1]));

        // 2. Acquire feeding EXECUTE_INDIRECT preserves orders_indirect & targets_cp_read.
        let acq_ind = Global {
            sync: [SYNC_NONE, SYNC_EXECUTE_INDIRECT],
            access: [ACCESS_NO_ACCESS, ACCESS_INDIRECT_ARGUMENT],
        };
        let (n_ind, k_ind) = narrow_buffer_single_none(acq_ind, true).unwrap();
        assert_eq!(k_ind, NarrowBufferKind::SyncNoneAcq);
        assert_eq!(n_ind.sync, [RECORD_SRC_SYNC_DIRECT, SYNC_EXECUTE_INDIRECT]);
        assert_eq!(n_ind.access, [BUF_WRITE_ACCESS_DIRECT, ACCESS_INDIRECT_ARGUMENT]);
        assert!(n_ind.orders_indirect());
        assert!(n_ind.targets_cp_read());

        // 3. Pure-read release: ALL_SHADING / SRV -> SYNC_NONE becomes WAR to buffer writers only.
        let rel_read = Global {
            sync: [SYNC_ALL_SHADING, SYNC_NONE],
            access: [ACCESS_SHADER_RESOURCE, ACCESS_NO_ACCESS],
        };
        let (n_rr, k_rr) = narrow_buffer_single_none(rel_read, true).unwrap();
        assert_eq!(k_rr, NarrowBufferKind::SyncNoneRelRead);
        assert_eq!(n_rr.sync, [SYNC_ALL_SHADING, RECORD_SRC_SYNC_DIRECT]);
        assert_eq!(n_rr.access, [ACCESS_SHADER_RESOURCE, BUF_WRITE_ACCESS_DIRECT]);
        assert_eq!(n_rr.sync[1] & NON_BUFFER_WRITER_SYNC, 0);
        assert!(n_rr.global_takes());

        // 4. Write release: ALL_SHADING / UAV -> SYNC_NONE covers all buffer stages incl. CP reads,
        //    never stalling RTV/DSV/Resolve/RTAS.
        let rel_write = Global {
            sync: [SYNC_ALL_SHADING, SYNC_NONE],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_NO_ACCESS],
        };
        let (n_rw, k_rw) = narrow_buffer_single_none(rel_write, true).unwrap();
        assert_eq!(k_rw, NarrowBufferKind::SyncNoneRelWrite);
        assert_eq!(n_rw.sync, [SYNC_ALL_SHADING, BUF_ALL_SYNC_DIRECT]);
        assert_eq!(n_rw.access[0], ACCESS_UNORDERED_ACCESS);
        assert_eq!(n_rw.sync[1] & NON_BUFFER_WRITER_SYNC, 0);
        assert!(n_rw.orders_indirect());
        assert!(n_rw.targets_cp_read());
        assert!(n_rw.global_takes());
        assert!(dirty_stages::valid_sync_access(n_rw.sync[1], n_rw.access[1]));

        // 5. Compute-list write release omits graphics-only stages/accesses.
        let rel_cs = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_NONE],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_NO_ACCESS],
        };
        let (n_cs, k_cs) = narrow_buffer_single_none(rel_cs, false).unwrap();
        assert_eq!(k_cs, NarrowBufferKind::SyncNoneRelWrite);
        assert_eq!(n_cs.sync, [SYNC_COMPUTE_SHADING, BUF_ALL_SYNC_COMPUTE]);
        assert_eq!(n_cs.access[1] & (ACCESS_VERTEX_BUFFER | ACCESS_INDEX_BUFFER | ACCESS_STREAM_OUTPUT), 0);
        assert!(n_cs.orders_indirect());
        assert!(n_cs.targets_cp_read());
        assert!(dirty_stages::valid_sync_access(n_cs.sync[1], n_cs.access[1]));
    }

    #[test]
    fn narrow_buffer_two_sided_removes_non_buffer_stages_and_preserves_invariants() {
        // Explicit SYNC_ALL with specific buffer accesses narrows to minimal exact buffer stages.
        let cases = [
            (
                Global { sync: [SYNC_ALL, SYNC_ALL], access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE] },
                true,
                Global {
                    sync: [SYNC_ALL_SHADING | SYNC_CLEAR_UNORDERED_ACCESS_VIEW, SYNC_ALL_SHADING],
                    access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
                },
            ),
            (
                Global { sync: [SYNC_ALL, SYNC_ALL], access: [ACCESS_COPY_DEST, ACCESS_INDEX_BUFFER] },
                true,
                Global {
                    sync: [SYNC_COPY, SYNC_INDEX_INPUT],
                    access: [ACCESS_COPY_DEST, ACCESS_INDEX_BUFFER],
                },
            ),
            (
                Global { sync: [SYNC_ALL, SYNC_ALL], access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT] },
                false,
                Global {
                    sync: [SYNC_COMPUTE_SHADING | SYNC_CLEAR_UNORDERED_ACCESS_VIEW, SYNC_EXECUTE_INDIRECT],
                    access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
                },
            ),
            (
                Global { sync: [SYNC_ALL, SYNC_ALL], access: [ACCESS_COMMON, ACCESS_COMMON] },
                true,
                Global {
                    sync: [BUF_ALL_SYNC_DIRECT, BUF_ALL_SYNC_DIRECT],
                    access: [ACCESS_COMMON, ACCESS_COMMON],
                },
            ),
            (
                Global {
                    sync: [SYNC_ALL_SHADING | SYNC_RENDER_TARGET | SYNC_DEPTH_STENCIL, SYNC_COMPUTE_SHADING],
                    access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
                },
                true,
                Global {
                    sync: [SYNC_ALL_SHADING, SYNC_COMPUTE_SHADING],
                    access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
                },
            ),
        ];
        for (input, direct, expected) in cases {
            let narrowed = narrow_buffer_two_sided(input, direct).expect("expected narrowing");
            assert_eq!(narrowed, expected);
            assert!(narrowed.global_takes());
            assert!(dirty_stages::valid_sync_access(narrowed.sync[0], narrowed.access[0]));
            assert!(dirty_stages::valid_sync_access(narrowed.sync[1], narrowed.access[1]));
            assert_eq!(narrowed.sync[0] & NON_BUFFER_WRITER_SYNC, 0);
            assert_eq!(narrowed.sync[1] & NON_BUFFER_WRITER_SYNC, 0);
            if input.orders_indirect() {
                assert!(narrowed.orders_indirect());
            }
            if input.targets_cp_read() {
                assert!(narrowed.targets_cp_read());
            }
        }

        // Already-narrow buffer barrier is untouched (fast path returns None).
        let narrow_already = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        };
        assert!(narrow_buffer_two_sided(narrow_already, true).is_none());
    }

    #[test]
    fn narrow_buffers_read_and_fused_match_skip_non_buffer_and_compose_with_dirty_stages() {
        let recs = [
            BufferRecord {
                sync: [SYNC_NONE, SYNC_ALL_SHADING],
                access: [ACCESS_NO_ACCESS, ACCESS_SHADER_RESOURCE],
                resource: 0x1000,
                offset: 0,
                size: u64::MAX,
            },
            BufferRecord {
                sync: [SYNC_NONE, SYNC_ALL_SHADING],
                access: [ACCESS_NO_ACCESS, ACCESS_SHADER_RESOURCE],
                resource: 0x2000,
                offset: 0,
                size: u64::MAX,
            },
            BufferRecord {
                sync: [SYNC_ALL_SHADING, SYNC_NONE],
                access: [ACCESS_SHADER_RESOURCE, ACCESS_NO_ACCESS],
                resource: 0x3000,
                offset: 0,
                size: u64::MAX,
            },
            BufferRecord {
                sync: [SYNC_ALL_SHADING, SYNC_NONE],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_NO_ACCESS],
                resource: 0x4000,
                offset: 0,
                size: u64::MAX,
            },
            BufferRecord {
                sync: [SYNC_ALL, SYNC_EXECUTE_INDIRECT],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
                resource: 0x5000,
                offset: 0,
                size: u64::MAX,
            },
        ];
        let group = Group {
            kind: GROUP_BUFFER,
            count: recs.len() as u32,
            records: recs.as_ptr().cast(),
        };

        // Default OFF: unchanged legacy promotions.
        let mut off_old = Read { direct: true, narrow_buffers: false, ..Default::default() };
        read(1, std::ptr::from_ref(&group).cast(), &mut off_old, false);
        off_old.normalize_globals();
        let mut off_fast = Read { direct: true, narrow_buffers: false, verify_shadow: true, ..Default::default() };
        read_fused(1, std::ptr::from_ref(&group).cast(), &mut off_fast, false, false);
        assert_eq!(off_old.kept, off_fast.kept);
        assert_eq!(off_old.kept[0], Global { sync: [SYNC_ALL, SYNC_ALL_SHADING], access: [ACCESS_COMMON, ACCESS_COMMON] });
        assert_eq!(off_old.kept[2], Global { sync: [SYNC_ALL_SHADING, SYNC_ALL], access: [ACCESS_COMMON, ACCESS_COMMON] });

        // Enabled ON: exact match across unfused and fused paths, including combined with narrow_indirect_clamp.
        for clamp_narrow in [false, true] {
            let mut on_old = Read {
                direct: true,
                narrow_indirect_clamp: clamp_narrow,
                narrow_buffers: true,
                verify_shadow: true,
                ..Default::default()
            };
            read(1, std::ptr::from_ref(&group).cast(), &mut on_old, false);
            on_old.normalize_globals();
            let mut on_fast = Read {
                direct: true,
                narrow_indirect_clamp: clamp_narrow,
                narrow_buffers: true,
                verify_shadow: true,
                ..Default::default()
            };
            read_fused(1, std::ptr::from_ref(&group).cast(), &mut on_fast, false, false);
            assert_eq!(on_old.kept, on_fast.kept);
            assert_eq!(on_old.orders_indirect, on_fast.orders_indirect);
            assert_eq!(on_old.orders_indirect_write, on_fast.orders_indirect_write);
            assert!(on_old.orders_indirect && on_old.orders_indirect_write);
            assert_eq!(on_old.kept[0], on_old.kept[1]);
            // Coalescing collapses the duplicate narrowed acquire while keeping CP-read barriers.
            on_old.coalesce_globals_for(true);
            assert!(on_old.kept.len() < recs.len());
            assert!(on_old.kept.iter().any(|g| g.orders_indirect() && g.targets_cp_read()));
        }

        // Non-buffer (from_buffer = false, e.g. depth twin) is never narrowed.
        let mut twin_r = Read { direct: true, narrow_buffers: true, verify_shadow: true, ..Default::default() };
        twin_r.take_from(
            Global { sync: [SYNC_NONE, SYNC_ALL_SHADING], access: [ACCESS_NO_ACCESS, ACCESS_SHADER_RESOURCE] },
            false,
        );
        twin_r.normalize_globals();
        assert_eq!(
            twin_r.kept[0],
            Global { sync: [SYNC_ALL, SYNC_ALL_SHADING], access: [ACCESS_COMMON, ACCESS_COMMON] }
        );

        // Composition with DirtyStages: narrowed acquire lets DirtyStages prune to COMPUTE_SHADING
        // while keeping specific AccessAfter (SHADER_RESOURCE) instead of ACCESS_COMMON.
        let mut dirty = dirty_stages::DirtyStages::NONE;
        dirty.mark(dirty_stages::DirtyStages::COMPUTE);
        let (narrowed_acq, _) = narrow_buffer_single_none(
            Global { sync: [SYNC_NONE, SYNC_ALL_SHADING], access: [ACCESS_NO_ACCESS, ACCESS_SHADER_RESOURCE] },
            true,
        )
        .unwrap();
        let pruned = dirty.prune_global_for(narrowed_acq, true).unwrap();
        assert_eq!(pruned.sync, [SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING]);
        assert_eq!(pruned.access, [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE]);
    }

    #[test]
    fn after_side_narrow_terminal_uses_layout_sync_access_for_single_purpose_layouts() {
        let single_purpose = [
            (LAYOUT_RENDER_TARGET, true, (LAYOUT_RENDER_TARGET, ACCESS_RENDER_TARGET, SYNC_RENDER_TARGET)),
            (
                LAYOUT_UNORDERED_ACCESS,
                true,
                (LAYOUT_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS, SYNC_ALL_SHADING | SYNC_CLEAR_UNORDERED_ACCESS_VIEW),
            ),
            (
                LAYOUT_UNORDERED_ACCESS,
                false,
                (
                    LAYOUT_UNORDERED_ACCESS,
                    ACCESS_UNORDERED_ACCESS,
                    SYNC_COMPUTE_SHADING | SYNC_CLEAR_UNORDERED_ACCESS_VIEW,
                ),
            ),
            (
                LAYOUT_DEPTH_STENCIL_WRITE,
                true,
                (LAYOUT_DEPTH_STENCIL_WRITE, ACCESS_DEPTH_STENCIL_WRITE | ACCESS_DEPTH_STENCIL_READ, SYNC_DEPTH_STENCIL),
            ),
            (LAYOUT_DEPTH_STENCIL_READ, true, (LAYOUT_DEPTH_STENCIL_READ, ACCESS_DEPTH_STENCIL_READ, SYNC_DEPTH_STENCIL)),
            (LAYOUT_COPY_SOURCE, true, (LAYOUT_COPY_SOURCE, ACCESS_COPY_SOURCE, SYNC_COPY)),
            (LAYOUT_COPY_DEST, true, (LAYOUT_COPY_DEST, ACCESS_COPY_DEST, SYNC_COPY)),
            (LAYOUT_RESOLVE_SOURCE, true, (LAYOUT_RESOLVE_SOURCE, ACCESS_RESOLVE_SOURCE, SYNC_RESOLVE)),
            (LAYOUT_RESOLVE_DEST, true, (LAYOUT_RESOLVE_DEST, ACCESS_RESOLVE_DEST, SYNC_RESOLVE)),
        ];
        for (layout, direct, expect) in single_purpose {
            let (native, terminal, narrowed) =
                after_side_for(layout, ACCESS_NO_ACCESS, SYNC_NONE, false, true, direct);
            assert!(terminal);
            assert!(narrowed);
            assert_eq!(native, expect);
        }

        // Multi-access layouts (COMMON, SHADER_RESOURCE->GENERIC_READ, depth+UAV->COMMON) stay SYNC_ALL/COMMON.
        for (layout, depth_uav, expect_layout) in [
            (LAYOUT_COMMON, false, LAYOUT_COMMON),
            (LAYOUT_SHADER_RESOURCE, false, LAYOUT_GENERIC_READ),
            (LAYOUT_UNORDERED_ACCESS, true, LAYOUT_COMMON),
        ] {
            let (native, terminal, narrowed) =
                after_side_for(layout, ACCESS_NO_ACCESS, SYNC_NONE, depth_uav, true, true);
            assert!(terminal);
            assert!(!narrowed);
            assert_eq!(native, (expect_layout, ACCESS_COMMON, SYNC_ALL));
        }

        // UNDEFINED stays (UNDEFINED, NO_ACCESS, SYNC_NONE).
        let (native, terminal, narrowed) =
            after_side_for(LAYOUT_UNDEFINED, ACCESS_NO_ACCESS, SYNC_NONE, false, true, true);
        assert!(terminal);
        assert!(!narrowed);
        assert_eq!(native, (LAYOUT_UNDEFINED, ACCESS_NO_ACCESS, SYNC_NONE));
    }

    #[test]
    fn draws_in_turn_wait_for_the_mesh_and_pixel_writes_of_the_one_before() {
        let g = Wait::MeshOrder.global();
        assert_eq!(g.sync, [SYNC_VERTEX_SHADING | SYNC_PIXEL_SHADING; 2]);
        assert_eq!(g.access, [ACCESS_UNORDERED_ACCESS; 2]);
        assert!(!g.orders_indirect());
        assert!(g.global_takes());
        assert!(dirty_stages::valid_sync_access(g.sync[0], g.access[0]));
    }

    #[test]
    fn the_global_barrier_ahead_of_a_copys_read_is_taken_by_the_host() {
        let g = BEFORE_COPY_READS;
        assert!(g.global_takes() && g.known(), "{g:?}");
        assert_eq!(g.access[0], ACCESS_UNORDERED_ACCESS | ACCESS_COPY_DEST, "not any access");
    }

    #[test]
    fn window_mask_barrier_orders_compute_uav_to_indirect_and_shading() {
        let g = Wait::WindowMask.global();
        assert_eq!(
            g.sync,
            [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT | SYNC_ALL_SHADING]
        );
        assert_eq!(
            g.access,
            [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT | ACCESS_SHADER_RESOURCE]
        );
        assert!(g.orders_indirect());
        assert!(g.global_takes());
        assert!(dirty_stages::valid_sync_access(g.sync[0], g.access[0]));
        assert!(dirty_stages::valid_sync_access(g.sync[1], g.access[1]));
    }
}
