//! Per-command-list dirty-stage barrier pruning (`XIAOHU_BARRIER_DIRTY_STAGES`,
//! alias `VICTORY_BARRIER_DIRTY_STAGES`, default OFF).
//!
//! Tracks which GPU stage classes have actually executed on a [`HostList`]
//! since the last flushing global barrier. Every newly opened or reset host
//! list starts at [`DirtyStages::ALL`] because work from earlier command lists
//! on the same queue may still be in flight.
//!
//! Safety invariants for D3D12 Enhanced Barriers (NVIDIA and AMD RDNA4):
//! - Per-texture and per-buffer barriers never clear dirty stage bits (another
//!   resource may still hold unflushed writes from that stage).
//! - Only global barriers clear dirty stage bits, and `ACCESS_COMMON` never
//!   clears `COLOR_ATT`, `DEPTH_ATT`, `RESOLVE`, or `RT` (D3D12 Enhanced
//!   Barriers restrict `ACCESS_COMMON` to buffers and `COMMON`-layout textures).
//! - `SHADER_WRITE` only clears once all shader execution bits are drained by a
//!   global barrier carrying `ACCESS_UNORDERED_ACCESS` or `ACCESS_COMMON`.
//! - Global barriers are never dropped unless every requested `(SyncAfter,
//!   AccessAfter)` domain — including non-L2-coherent CP/PFP/indirect/index/
//!   copy/RT consumers — was already invalidated by a prior global barrier with
//!   no intervening GPU work.
//! - Texture barriers are never dropped, `LAYOUT_UNDEFINED` (including alias
//!   pool takes) and `SYNC_SPLIT` are never pruned, and every narrowed
//!   `(SyncBefore, AccessBefore)` pair is validated for D3D12 Enhanced Barrier
//!   compatibility before emission.

use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicU64, Ordering};

use super::{
    ACCESS_COMMON, ACCESS_COPY_DEST, ACCESS_COPY_SOURCE, ACCESS_DEPTH_STENCIL_READ,
    ACCESS_DEPTH_STENCIL_WRITE, ACCESS_INDIRECT_ARGUMENT, ACCESS_NO_ACCESS, ACCESS_RENDER_TARGET,
    ACCESS_RESOLVE_DEST, ACCESS_RESOLVE_SOURCE, ACCESS_RTAS_READ, ACCESS_RTAS_WRITE,
    ACCESS_SHADER_RESOURCE, ACCESS_SHADING_RATE_SOURCE, ACCESS_UNORDERED_ACCESS, Global,
    LAYOUT_UNDEFINED, SYNC_ALL, SYNC_ALL_SHADING, SYNC_BUILD_RTAS,
    SYNC_CLEAR_UNORDERED_ACCESS_VIEW, SYNC_COMPUTE_SHADING, SYNC_COPY, SYNC_COPY_RTAS,
    SYNC_DEPTH_STENCIL, SYNC_EXECUTE_INDIRECT, SYNC_NONE, SYNC_PIXEL_SHADING, SYNC_RENDER_TARGET,
    SYNC_RESOLVE, Texture,
};
use crate::host::HostList;

// Composite and graphics/RT sync bits matching D3D12_BARRIER_SYNC.
const SYNC_DRAW: u32 = 0x2;
const SYNC_INDEX_INPUT: u32 = 0x4;
const SYNC_VERTEX_SHADING: u32 = 0x8;
const SYNC_RAYTRACING: u32 = 0x100;
const SYNC_NON_PIXEL_SHADING: u32 = 0x2000;
const SYNC_EMIT_RTAS_POSTBUILD: u32 = 0x4000;
const SYNC_SPLIT: u32 = 0x8000_0000;

// Buffer/IA access bits matching D3D12_BARRIER_ACCESS.
const ACCESS_VERTEX_BUFFER: u32 = 0x1;
const ACCESS_CONSTANT_BUFFER: u32 = 0x2;
const ACCESS_INDEX_BUFFER: u32 = 0x4;
const ACCESS_STREAM_OUTPUT: u32 = 0x100;

/// Access bits covered by `ACCESS_COMMON` in an enhanced global barrier.
const COMMON_COVERED_ACCESSES: u32 = ACCESS_VERTEX_BUFFER
    | ACCESS_CONSTANT_BUFFER
    | ACCESS_INDEX_BUFFER
    | ACCESS_UNORDERED_ACCESS
    | ACCESS_SHADER_RESOURCE
    | ACCESS_STREAM_OUTPUT
    | ACCESS_INDIRECT_ARGUMENT
    | ACCESS_COPY_DEST
    | ACCESS_COPY_SOURCE;

/// Stage classes that may have in-flight work or unflushed caches on a list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DirtyStages {
    pub(crate) bits: u16,
    pub(crate) clean_dst_sync: u32,
    pub(crate) clean_dst_access: u32,
}

impl DirtyStages {
    pub(crate) const GFX_EXEC: u16 = 1 << 0;
    pub(crate) const CS_EXEC: u16 = 1 << 1;
    pub(crate) const SHADER_WRITE: u16 = 1 << 2;
    pub(crate) const COLOR_ATT: u16 = 1 << 3;
    pub(crate) const DEPTH_ATT: u16 = 1 << 4;
    pub(crate) const COPY: u16 = 1 << 5;
    pub(crate) const RESOLVE: u16 = 1 << 6;
    pub(crate) const RT_EXEC: u16 = 1 << 7;
    pub(crate) const CLEAR_UAV: u16 = 1 << 8;
    pub(crate) const OPAQUE: u16 = 1 << 9;
    pub(crate) const RT_AS: u16 = 1 << 10;

    pub(crate) const GFX_SHADERS: u16 = Self::GFX_EXEC | Self::SHADER_WRITE;
    pub(crate) const COMPUTE: u16 = Self::CS_EXEC | Self::SHADER_WRITE;
    pub(crate) const CLEAR_UAV_WORK: u16 = Self::CLEAR_UAV | Self::SHADER_WRITE;

    pub(crate) const ALL_BITS: u16 = Self::GFX_EXEC
        | Self::CS_EXEC
        | Self::SHADER_WRITE
        | Self::COLOR_ATT
        | Self::DEPTH_ATT
        | Self::COPY
        | Self::RESOLVE
        | Self::RT_EXEC
        | Self::CLEAR_UAV
        | Self::OPAQUE
        | Self::RT_AS;

    #[cfg(test)]
    pub(crate) const ALL: Self = Self {
        bits: Self::ALL_BITS,
        clean_dst_sync: 0,
        clean_dst_access: 0,
    };

    #[cfg(test)]
    pub(crate) const NONE: Self = Self {
        bits: 0,
        clean_dst_sync: 0,
        clean_dst_access: 0,
    };

    #[inline]
    pub(crate) const fn contains(self, mask: u16) -> bool {
        (self.bits & mask) != 0
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn mark(&mut self, bits: u16) {
        self.bits |= bits;
        self.clean_dst_sync = 0;
        self.clean_dst_access = 0;
    }

    /// Prunes a normalized `D3D12_GLOBAL_BARRIER` against currently dirty
    /// stages. Returns `None` only when every source stage is already clean and
    /// every requested `(SyncAfter, AccessAfter)` domain was already
    /// invalidated since the last GPU write.
    #[cfg(test)]
    pub(crate) fn prune_global(self, g: Global) -> Option<Global> {
        self.prune_global_for(g, false)
    }

    /// Like `prune_global`, parameterized by `keep_cp_reads`
    /// (`XIAOHU_BARRIER_KEEP_INDIRECT_READS`, default ON on non-NVIDIA GPUs):
    /// when `keep_cp_reads` is true, global barriers whose target state feeds
    /// the command processor, index fetch, or copy engine (`g.targets_cp_read()`)
    /// are never dropped even after a prior `FULL` barrier.
    pub(crate) fn prune_global_for(self, g: Global, keep_cp_reads: bool) -> Option<Global> {
        let [sb, sa] = g.sync;
        let [ab, aa] = g.access;
        if (sb | sa) & SYNC_SPLIT != 0 || sb == SYNC_NONE || sa == SYNC_NONE {
            return Some(g);
        }
        if (sb & SYNC_ALL != 0) && self.contains(Self::OPAQUE) {
            return Some(g);
        }
        let preserve_cp = keep_cp_reads && g.targets_cp_read();

        let pruned_sb = self.prune_sync_before(sb, ab, true);
        if pruned_sb == SYNC_NONE {
            if !preserve_cp && self.dst_already_clean(sa, aa) {
                return None;
            }
            // Global barriers cannot carry SYNC_NONE/ACCESS_NO_ACCESS in D3D12,
            // and this barrier invalidates a consumer cache domain not yet clean
            // (or must be kept under `XIAOHU_BARRIER_KEEP_INDIRECT_READS`).
            return Some(g);
        }

        let pruned_ab = if ab == ACCESS_COMMON {
            ACCESS_COMMON
        } else {
            let masked = ab & sync_supported_accesses(pruned_sb);
            if masked == 0 {
                if !preserve_cp && self.dst_already_clean(sa, aa) {
                    return None;
                }
                return Some(g);
            }
            masked
        };

        let candidate = Global { sync: [pruned_sb, sa], access: [pruned_ab, aa] };
        if !candidate.global_takes() || !valid_sync_access(pruned_sb, pruned_ab) {
            return Some(g);
        }
        Some(candidate)
    }

    /// Prunes `SyncBefore` (and `AccessBefore`) of a `D3D12_TEXTURE_BARRIER`.
    /// Never drops a texture barrier and never touches `LAYOUT_UNDEFINED` or
    /// `SYNC_SPLIT`.
    ///
    /// Where no stage is left the barrier stays as it is: `SYNC_NONE` before
    /// says that nothing in the same `ExecuteCommandLists` touched the texture,
    /// and its layout may then change ahead of the global barrier that cleared
    /// the stages. The submission is cut by what the title stated, noted before
    /// this. (There is nothing left to wait for, so the wait costs little.)
    pub(crate) fn prune_texture(self, t: Texture) -> Texture {
        let [sb, sa] = t.sync;
        let [ab, aa] = t.access;
        if t.layout.contains(&LAYOUT_UNDEFINED)
            || (sb | sa) & SYNC_SPLIT != 0
            || sb == SYNC_NONE
        {
            return t;
        }
        if (sb & SYNC_ALL != 0) && self.contains(Self::OPAQUE) {
            return t;
        }

        let pruned_sb = self.prune_sync_before(sb, ab, false);
        if pruned_sb == SYNC_NONE {
            return t;
        }

        let pruned_ab = if ab == ACCESS_COMMON || ab == ACCESS_NO_ACCESS {
            ab
        } else {
            let masked = ab & sync_supported_accesses(pruned_sb);
            if masked == 0 {
                return t;
            }
            masked
        };

        if !valid_sync_access(pruned_sb, pruned_ab) {
            return t;
        }
        Texture {
            sync: [pruned_sb, sa],
            access: [pruned_ab, aa],
            ..t
        }
    }

    /// Updates dirty stage tracking after a `D3D12_GLOBAL_BARRIER` is emitted.
    ///
    /// Per D3D12 Enhanced Barrier rules, `ACCESS_COMMON` covers buffers and
    /// `COMMON`-layout textures only (never `RENDER_TARGET`, `DEPTH_STENCIL`,
    /// `RESOLVE`, or `RTAS`), so those attachment/RT bits stay dirty until a
    /// global barrier explicitly flushes their write access.
    pub(crate) fn update_after_global(&mut self, g: Global) {
        let [sb, sa] = g.sync;
        let [ab, aa] = g.access;
        if (sb | sa) & SYNC_SPLIT != 0 || sb == SYNC_NONE {
            return;
        }
        let expanded = expand_sync(sb);
        let flushes_common_writes = ab == ACCESS_COMMON;
        let flushes_uav = flushes_common_writes || (ab & ACCESS_UNORDERED_ACCESS) != 0;

        let gfx_drained = (sb & SYNC_ALL != 0)
            || ((expanded & SYNC_VERTEX_SHADING != 0) && (expanded & SYNC_PIXEL_SHADING != 0));
        let cs_drained = (sb & SYNC_ALL != 0) || (expanded & SYNC_COMPUTE_SHADING != 0);
        let rt_exec_drained = (sb & SYNC_ALL != 0) || (expanded & SYNC_RAYTRACING != 0);
        let clear_uav_drained =
            (sb & SYNC_ALL != 0) || (expanded & SYNC_CLEAR_UNORDERED_ACCESS_VIEW != 0);

        if gfx_drained {
            self.bits &= !Self::GFX_EXEC;
        }
        if cs_drained {
            self.bits &= !Self::CS_EXEC;
        }
        if rt_exec_drained {
            self.bits &= !Self::RT_EXEC;
        }
        if clear_uav_drained && flushes_uav {
            self.bits &= !Self::CLEAR_UAV;
        }
        if flushes_uav
            && (gfx_drained || cs_drained || rt_exec_drained || clear_uav_drained)
            && !self.contains(Self::GFX_EXEC | Self::CS_EXEC | Self::RT_EXEC | Self::CLEAR_UAV)
        {
            self.bits &= !Self::SHADER_WRITE;
        }
        if ((sb & SYNC_ALL != 0) || (expanded & SYNC_COPY != 0))
            && (flushes_common_writes || (ab & ACCESS_COPY_DEST) != 0)
        {
            self.bits &= !Self::COPY;
        }
        if ((sb & SYNC_ALL != 0) || (expanded & SYNC_RENDER_TARGET != 0))
            && (ab & ACCESS_RENDER_TARGET) != 0
        {
            self.bits &= !Self::COLOR_ATT;
        }
        if ((sb & SYNC_ALL != 0) || (expanded & SYNC_DEPTH_STENCIL != 0))
            && (ab & ACCESS_DEPTH_STENCIL_WRITE) != 0
        {
            self.bits &= !Self::DEPTH_ATT;
        }
        if ((sb & SYNC_ALL != 0) || (expanded & SYNC_RESOLVE != 0))
            && (ab & ACCESS_RESOLVE_DEST) != 0
        {
            self.bits &= !Self::RESOLVE;
        }
        if ((sb & SYNC_ALL != 0)
            || ((expanded & SYNC_BUILD_RTAS != 0) && (expanded & SYNC_COPY_RTAS != 0)))
            && (ab & ACCESS_RTAS_WRITE) != 0
        {
            self.bits &= !Self::RT_AS;
        }
        if sb & SYNC_ALL != 0 && flushes_common_writes {
            self.bits &= !Self::OPAQUE;
        }

        // Record consumer cache domains now clean once all common/shader
        // producers have been drained and flushed globally.
        if !self.contains(
            Self::GFX_EXEC
                | Self::CS_EXEC
                | Self::RT_EXEC
                | Self::SHADER_WRITE
                | Self::COPY
                | Self::CLEAR_UAV
                | Self::OPAQUE,
        ) {
            if sa & SYNC_ALL != 0 {
                self.clean_dst_sync = SYNC_ALL;
            } else if self.clean_dst_sync != SYNC_ALL {
                self.clean_dst_sync |= expand_sync(sa);
            }
            if aa == ACCESS_COMMON {
                self.clean_dst_access |= COMMON_COVERED_ACCESSES;
            } else if aa != ACCESS_NO_ACCESS {
                self.clean_dst_access |= aa;
            }
        }
    }

    fn prune_sync_before(self, sb: u32, ab: u32, for_global: bool) -> u32 {
        let flushes_uav = ab == ACCESS_COMMON || (ab & ACCESS_UNORDERED_ACCESS) != 0;
        let need_shader_write = self.contains(Self::SHADER_WRITE) && flushes_uav;
        let cs_dirty = self.contains(Self::CS_EXEC);
        let gfx_dirty = self.contains(Self::GFX_EXEC);
        let rt_exec_dirty = self.contains(Self::RT_EXEC);
        let clear_uav_dirty = self.contains(Self::CLEAR_UAV);

        let expanded = if sb & SYNC_ALL != 0 {
            ALL_CONCRETE_SYNC
        } else {
            expand_sync(sb)
        };

        // Keep at least one shader producer stage whenever global/texture UAV
        // writes remain unflushed (preferring COMPUTE over full GFX when both
        // are allowed and GFX did not execute).
        let has_cs = (expanded & SYNC_COMPUTE_SHADING) != 0;
        let has_gfx = (expanded & (SYNC_VERTEX_SHADING | SYNC_PIXEL_SHADING)) != 0;
        let has_rt_exec = (expanded & SYNC_RAYTRACING) != 0;
        let has_clear_uav = (expanded & SYNC_CLEAR_UNORDERED_ACCESS_VIEW) != 0;

        let cs_needed = cs_dirty || (need_shader_write && !gfx_dirty && has_cs);
        let gfx_needed = gfx_dirty || (need_shader_write && !cs_needed && has_gfx);
        let clear_uav_needed =
            clear_uav_dirty || (need_shader_write && !cs_needed && !gfx_needed && has_clear_uav);
        let rt_exec_needed = rt_exec_dirty
            || (need_shader_write && !cs_needed && !gfx_needed && !clear_uav_needed && has_rt_exec);

        let mut out = expanded;
        if !gfx_needed {
            out &= !(SYNC_VERTEX_SHADING | SYNC_PIXEL_SHADING | SYNC_INDEX_INPUT);
        }
        if !cs_needed {
            out &= !SYNC_COMPUTE_SHADING;
        }
        if !gfx_needed && !cs_needed {
            out &= !SYNC_EXECUTE_INDIRECT;
        }
        if !clear_uav_needed {
            out &= !SYNC_CLEAR_UNORDERED_ACCESS_VIEW;
        }
        if !rt_exec_needed {
            out &= !SYNC_RAYTRACING;
        }
        if !self.contains(Self::COLOR_ATT) {
            out &= !SYNC_RENDER_TARGET;
        }
        if !self.contains(Self::DEPTH_ATT) {
            out &= !SYNC_DEPTH_STENCIL;
        }
        if !self.contains(Self::COPY) {
            out &= !SYNC_COPY;
        }
        if !self.contains(Self::RESOLVE) {
            out &= !SYNC_RESOLVE;
        }
        if !self.contains(Self::RT_AS) {
            out &= !(SYNC_BUILD_RTAS
                | SYNC_COPY_RTAS
                | SYNC_EMIT_RTAS_POSTBUILD);
        }

        // For non-global (texture) barriers, if `ab` is a specific write access
        // (e.g., UAV) and `SHADER_WRITE` is dirty, never strip all stages that
        // could carry `ab`.
        if !for_global && out == SYNC_NONE && need_shader_write && (ab & ACCESS_UNORDERED_ACCESS) != 0 {
            if has_cs {
                out |= SYNC_COMPUTE_SHADING;
            } else if has_gfx {
                out |= expanded & (SYNC_VERTEX_SHADING | SYNC_PIXEL_SHADING);
            } else if has_clear_uav {
                out |= SYNC_CLEAR_UNORDERED_ACCESS_VIEW;
            }
        }

        out
    }

    fn dst_already_clean(self, sa: u32, aa: u32) -> bool {
        if self.contains(Self::OPAQUE | Self::SHADER_WRITE) {
            return false;
        }
        let sync_ok = if self.clean_dst_sync == SYNC_ALL {
            true
        } else if sa & SYNC_ALL != 0 {
            false
        } else {
            let need = expand_sync(sa);
            (need & !self.clean_dst_sync) == 0
        };
        if !sync_ok {
            return false;
        }
        if aa == ACCESS_NO_ACCESS {
            return true;
        }
        let need_access = if aa == ACCESS_COMMON {
            COMMON_COVERED_ACCESSES
        } else {
            aa
        };
        (need_access & !self.clean_dst_access) == 0
    }
}

const ALL_CONCRETE_SYNC: u32 = SYNC_INDEX_INPUT
    | SYNC_VERTEX_SHADING
    | SYNC_PIXEL_SHADING
    | SYNC_DEPTH_STENCIL
    | SYNC_RENDER_TARGET
    | SYNC_COMPUTE_SHADING
    | SYNC_RAYTRACING
    | SYNC_COPY
    | SYNC_RESOLVE
    | SYNC_EXECUTE_INDIRECT
    | SYNC_EMIT_RTAS_POSTBUILD
    | SYNC_CLEAR_UNORDERED_ACCESS_VIEW
    | SYNC_BUILD_RTAS
    | SYNC_COPY_RTAS;

#[inline]
const fn expand_sync(sync: u32) -> u32 {
    let mut out = sync;
    if out & SYNC_DRAW != 0 {
        out = (out & !SYNC_DRAW)
            | SYNC_INDEX_INPUT
            | SYNC_VERTEX_SHADING
            | SYNC_PIXEL_SHADING
            | SYNC_DEPTH_STENCIL
            | SYNC_RENDER_TARGET;
    }
    if out & SYNC_ALL_SHADING != 0 {
        out = (out & !SYNC_ALL_SHADING)
            | SYNC_VERTEX_SHADING
            | SYNC_PIXEL_SHADING
            | SYNC_COMPUTE_SHADING
            | SYNC_RAYTRACING;
    }
    if out & SYNC_NON_PIXEL_SHADING != 0 {
        out = (out & !SYNC_NON_PIXEL_SHADING)
            | SYNC_VERTEX_SHADING
            | SYNC_COMPUTE_SHADING
            | SYNC_RAYTRACING;
    }
    out
}

#[inline]
pub(super) const fn sync_supported_accesses(sync: u32) -> u32 {
    if sync & SYNC_ALL != 0 {
        return u32::MAX & !ACCESS_NO_ACCESS;
    }
    let s = expand_sync(sync);
    let mut a = 0u32;
    if s & SYNC_INDEX_INPUT != 0 {
        a |= ACCESS_INDEX_BUFFER;
    }
    if s & SYNC_VERTEX_SHADING != 0 {
        a |= ACCESS_VERTEX_BUFFER
            | ACCESS_CONSTANT_BUFFER
            | ACCESS_SHADER_RESOURCE
            | ACCESS_UNORDERED_ACCESS
            | ACCESS_STREAM_OUTPUT
            | ACCESS_RTAS_READ;
    }
    if s & SYNC_PIXEL_SHADING != 0 {
        a |= ACCESS_CONSTANT_BUFFER
            | ACCESS_SHADER_RESOURCE
            | ACCESS_UNORDERED_ACCESS
            | ACCESS_SHADING_RATE_SOURCE
            | ACCESS_RTAS_READ;
    }
    if s & SYNC_DEPTH_STENCIL != 0 {
        a |= ACCESS_DEPTH_STENCIL_READ | ACCESS_DEPTH_STENCIL_WRITE;
    }
    if s & SYNC_RENDER_TARGET != 0 {
        a |= ACCESS_RENDER_TARGET;
    }
    if s & SYNC_COMPUTE_SHADING != 0 {
        a |= ACCESS_CONSTANT_BUFFER
            | ACCESS_SHADER_RESOURCE
            | ACCESS_UNORDERED_ACCESS
            | ACCESS_RTAS_READ;
    }
    if s & SYNC_RAYTRACING != 0 {
        a |= ACCESS_CONSTANT_BUFFER
            | ACCESS_SHADER_RESOURCE
            | ACCESS_UNORDERED_ACCESS
            | ACCESS_RTAS_READ;
    }
    if s & SYNC_COPY != 0 {
        a |= ACCESS_COPY_DEST | ACCESS_COPY_SOURCE;
    }
    if s & SYNC_RESOLVE != 0 {
        a |= ACCESS_RESOLVE_DEST | ACCESS_RESOLVE_SOURCE;
    }
    if s & SYNC_EXECUTE_INDIRECT != 0 {
        a |= ACCESS_INDIRECT_ARGUMENT;
    }
    if s & SYNC_CLEAR_UNORDERED_ACCESS_VIEW != 0 {
        a |= ACCESS_UNORDERED_ACCESS;
    }
    if s & SYNC_BUILD_RTAS != 0 {
        a |= ACCESS_RTAS_READ
            | ACCESS_RTAS_WRITE
            | ACCESS_UNORDERED_ACCESS
            | ACCESS_SHADER_RESOURCE
            | ACCESS_VERTEX_BUFFER
            | ACCESS_INDEX_BUFFER;
    }
    if s & SYNC_COPY_RTAS != 0 {
        a |= ACCESS_RTAS_READ | ACCESS_RTAS_WRITE;
    }
    if s & SYNC_EMIT_RTAS_POSTBUILD != 0 {
        a |= ACCESS_RTAS_READ | ACCESS_UNORDERED_ACCESS;
    }
    a
}

#[inline]
pub(super) const fn valid_sync_access(sync: u32, access: u32) -> bool {
    if sync == SYNC_NONE {
        return access == ACCESS_NO_ACCESS;
    }
    if access == ACCESS_COMMON || access == ACCESS_NO_ACCESS {
        return true;
    }
    (access & !sync_supported_accesses(sync)) == 0
}

/// Lock-free per-[`HostList`] dirty-stage tracker.
///
/// When `XIAOHU_BARRIER_DIRTY_STAGES` is off (default), `enabled` is `false` so
/// every mark/prune/update returns immediately with zero atomic operations.
pub(crate) struct OnList {
    enabled: bool,
    bits: AtomicU16,
    clean_dst_sync: AtomicU32,
    clean_dst_access: AtomicU32,
}

impl Default for OnList {
    fn default() -> Self {
        Self::with_enabled(false)
    }
}

impl OnList {
    pub(crate) fn from_switch() -> Self {
        Self::with_enabled(crate::perf_flags::barrier_dirty_stages())
    }

    pub(crate) fn with_enabled(enabled: bool) -> Self {
        Self {
            enabled,
            bits: AtomicU16::new(DirtyStages::ALL_BITS),
            clean_dst_sync: AtomicU32::new(0),
            clean_dst_access: AtomicU32::new(0),
        }
    }

    #[inline(always)]
    pub(crate) fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Resets the tracker to [`DirtyStages::ALL`] on list open/reset.
    #[inline]
    pub(crate) fn reset(&self) {
        if !self.enabled {
            return;
        }
        self.bits.store(DirtyStages::ALL_BITS, Ordering::Relaxed);
        self.clean_dst_sync.store(0, Ordering::Relaxed);
        self.clean_dst_access.store(0, Ordering::Relaxed);
    }

    #[inline]
    fn load(&self) -> DirtyStages {
        DirtyStages {
            bits: self.bits.load(Ordering::Relaxed),
            clean_dst_sync: self.clean_dst_sync.load(Ordering::Relaxed),
            clean_dst_access: self.clean_dst_access.load(Ordering::Relaxed),
        }
    }

    #[inline]
    fn store(&self, state: DirtyStages) {
        self.bits.store(state.bits, Ordering::Relaxed);
        self.clean_dst_sync.store(state.clean_dst_sync, Ordering::Relaxed);
        self.clean_dst_access.store(state.clean_dst_access, Ordering::Relaxed);
    }

    #[inline]
    fn mark_bits(&self, bits: u16) {
        if !self.enabled {
            return;
        }
        let prev = self.bits.load(Ordering::Relaxed);
        if (prev & bits) != bits {
            self.bits.store(prev | bits, Ordering::Relaxed);
        }
        if self.clean_dst_sync.load(Ordering::Relaxed) != 0 {
            self.clean_dst_sync.store(0, Ordering::Relaxed);
        }
        if self.clean_dst_access.load(Ordering::Relaxed) != 0 {
            self.clean_dst_access.store(0, Ordering::Relaxed);
        }
    }
}

#[inline]
pub(crate) fn mark_gfx(list: &HostList, has_color: bool, has_depth: bool) {
    if !list.dirty_stages.is_enabled() {
        return;
    }
    let mut bits = DirtyStages::GFX_SHADERS;
    if has_color {
        bits |= DirtyStages::COLOR_ATT;
    }
    if has_depth {
        bits |= DirtyStages::DEPTH_ATT;
    }
    list.dirty_stages.mark_bits(bits);
}

#[inline]
pub(crate) fn mark_compute(list: &HostList) {
    list.dirty_stages.mark_bits(DirtyStages::COMPUTE);
}

#[inline]
pub(crate) fn mark_copy(list: &HostList) {
    list.dirty_stages.mark_bits(DirtyStages::COPY);
}

#[inline]
pub(crate) fn mark_clear_rtv(list: &HostList) {
    list.dirty_stages.mark_bits(DirtyStages::COLOR_ATT);
}

#[inline]
pub(crate) fn mark_clear_dsv(list: &HostList) {
    list.dirty_stages.mark_bits(DirtyStages::DEPTH_ATT);
}

#[inline]
pub(crate) fn mark_clear_uav(list: &HostList) {
    list.dirty_stages.mark_bits(DirtyStages::CLEAR_UAV_WORK);
}

#[inline]
pub(crate) fn mark_resolve(list: &HostList) {
    list.dirty_stages.mark_bits(DirtyStages::RESOLVE | DirtyStages::COLOR_ATT);
}

#[inline]
pub(crate) fn mark_all(list: &HostList) {
    list.dirty_stages.mark_bits(DirtyStages::ALL_BITS);
}

static GLOBALS_SEEN: AtomicU64 = AtomicU64::new(0);
static GLOBALS_NARROWED: AtomicU64 = AtomicU64::new(0);
static GLOBALS_DROPPED: AtomicU64 = AtomicU64::new(0);
static TEXTURES_SEEN: AtomicU64 = AtomicU64::new(0);
static TEXTURES_NARROWED: AtomicU64 = AtomicU64::new(0);
static REPORTED: AtomicBool = AtomicBool::new(false);

/// Prunes a batch of enhanced global and texture barriers for one title
/// `Barrier` call and updates `list.dirty_stages`.
///
/// Texture barriers are pruned against the pre-call dirty state (because all
/// groups in one `Barrier` call run in parallel), then global barriers are
/// pruned and update the post-call dirty state.
pub(crate) fn prune_batch(list: &HostList, globals: &mut Vec<Global>, textures: &mut [Texture]) {
    if !list.dirty_stages.is_enabled() {
        return;
    }
    let pre = list.dirty_stages.load();
    let mut tex_narrowed = 0u64;
    for t in textures.iter_mut() {
        let before = *t;
        let after = pre.prune_texture(before);
        if after != before {
            *t = after;
            tex_narrowed += 1;
        }
    }
    if !textures.is_empty() {
        TEXTURES_SEEN.fetch_add(textures.len() as u64, Ordering::Relaxed);
        if tex_narrowed > 0 {
            TEXTURES_NARROWED.fetch_add(tex_narrowed, Ordering::Relaxed);
        }
    }

    if globals.is_empty() {
        return;
    }
    let keep_cp_reads = crate::perf_flags::barrier_keep_indirect_reads();
    let g_seen = globals.len() as u64;
    let mut g_narrowed = 0u64;
    let mut g_dropped = 0u64;
    let mut cur = pre;
    let mut write = 0usize;
    for read in 0..globals.len() {
        let orig = globals[read];
        match cur.prune_global_for(orig, keep_cp_reads) {
            None => {
                g_dropped += 1;
            }
            Some(pruned) => {
                if pruned != orig {
                    g_narrowed += 1;
                }
                cur.update_after_global(pruned);
                globals[write] = pruned;
                write += 1;
            }
        }
    }
    globals.truncate(write);
    list.dirty_stages.store(cur);

    GLOBALS_SEEN.fetch_add(g_seen, Ordering::Relaxed);
    if g_narrowed > 0 {
        GLOBALS_NARROWED.fetch_add(g_narrowed, Ordering::Relaxed);
    }
    if g_dropped > 0 {
        GLOBALS_DROPPED.fetch_add(g_dropped, Ordering::Relaxed);
    }
}

/// Prunes and records a single layer-emitted global barrier (e.g., `Wait`,
/// `sync_wait`, `uav_wait`, `exposure_wait`, `rt_before`, `rt_after`).
/// Returns `None` if the barrier is already satisfied since the last write.
pub(crate) fn prune_and_update_global(list: &HostList, g: Global) -> Option<Global> {
    if !list.dirty_stages.is_enabled() {
        return Some(g);
    }
    let mut cur = list.dirty_stages.load();
    let keep_cp_reads = crate::perf_flags::barrier_keep_indirect_reads();
    GLOBALS_SEEN.fetch_add(1, Ordering::Relaxed);
    match cur.prune_global_for(g, keep_cp_reads) {
        None => {
            GLOBALS_DROPPED.fetch_add(1, Ordering::Relaxed);
            None
        }
        Some(pruned) => {
            if pruned != g {
                GLOBALS_NARROWED.fetch_add(1, Ordering::Relaxed);
            }
            cur.update_after_global(pruned);
            list.dirty_stages.store(cur);
            Some(pruned)
        }
    }
}

/// Records an already-emitted global barrier without pruning (e.g., externally
/// recorded global barriers that must always emit as-is).
pub(crate) fn observe_global(list: &HostList, g: Global) {
    if !list.dirty_stages.is_enabled() {
        return;
    }
    let mut cur = list.dirty_stages.load();
    cur.update_after_global(g);
    list.dirty_stages.store(cur);
}

/// Emits one INFO line per run once `XIAOHU_BARRIER_DIRTY_STAGES` has
/// processed barriers, proving the feature ran with observed counts.
pub(crate) fn report_once() {
    if !crate::perf_flags::barrier_dirty_stages() {
        return;
    }
    let globals_seen = GLOBALS_SEEN.load(Ordering::Relaxed);
    let textures_seen = TEXTURES_SEEN.load(Ordering::Relaxed);
    if (globals_seen == 0 && textures_seen == 0) || REPORTED.swap(true, Ordering::Relaxed) {
        return;
    }
    tracing::info!(
        globals_seen,
        globals_narrowed = GLOBALS_NARROWED.load(Ordering::Relaxed),
        globals_dropped = GLOBALS_DROPPED.load(Ordering::Relaxed),
        textures_seen,
        textures_narrowed = TEXTURES_NARROWED.load(Ordering::Relaxed),
        "dirty-stages barrier pruning active (XIAOHU_BARRIER_DIRTY_STAGES=1; said once)"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::barriers::{
        FULL, LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_GENERIC_READ, LAYOUT_RENDER_TARGET,
        LAYOUT_UNORDERED_ACCESS, WHOLE,
    };

    fn tex(sync: [u32; 2], access: [u32; 2], layout: [u32; 2]) -> Texture {
        Texture {
            sync,
            access,
            layout,
            resource: std::ptr::null_mut(),
            sub: WHOLE,
            flags: 0,
        }
    }

    #[test]
    fn list_starts_all_dirty_and_does_not_prune_first_full_barrier() {
        let state = DirtyStages::ALL;
        assert_eq!(state.prune_global(FULL), Some(FULL));
        let all_sh = Global {
            sync: [SYNC_ALL_SHADING, SYNC_ALL],
            access: [ACCESS_COMMON, ACCESS_COMMON],
        };
        assert_eq!(state.prune_global(all_sh).unwrap().sync[0], expand_sync(SYNC_ALL_SHADING));
    }

    #[test]
    fn compute_only_work_narrows_all_shading_to_compute_only() {
        let mut s = DirtyStages::ALL;
        // First full barrier drains common/shader stages and clears OPAQUE.
        s.update_after_global(FULL);
        assert!(!s.contains(DirtyStages::GFX_EXEC | DirtyStages::CS_EXEC | DirtyStages::RT_EXEC | DirtyStages::SHADER_WRITE | DirtyStages::COPY | DirtyStages::OPAQUE));
        // D3D12 rule: ACCESS_COMMON does not flush RT/DS/Resolve/RTAS caches.
        assert!(s.contains(DirtyStages::COLOR_ATT | DirtyStages::DEPTH_ATT | DirtyStages::RESOLVE | DirtyStages::RT_AS));

        // Now only a compute shader runs.
        s.mark(DirtyStages::COMPUTE);
        let g = Global {
            sync: [SYNC_ALL_SHADING, SYNC_ALL_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        };
        let pruned = s.prune_global(g).expect("compute write must flush");
        assert_eq!(pruned.sync, [SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING]);
        assert_eq!(pruned.access, [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE]);
    }

    #[test]
    fn depth_only_shadow_pass_does_not_dirty_color_or_compute() {
        let mut s = DirtyStages::NONE;
        s.mark(DirtyStages::GFX_SHADERS | DirtyStages::DEPTH_ATT);
        let g = Global {
            sync: [SYNC_ALL, SYNC_COMPUTE_SHADING],
            access: [ACCESS_COMMON, ACCESS_COMMON],
        };
        let pruned = s.prune_global(g).unwrap();
        assert_eq!(pruned.sync[0] & SYNC_COMPUTE_SHADING, 0);
        assert_eq!(pruned.sync[0] & SYNC_RENDER_TARGET, 0);
        assert_eq!(pruned.sync[0] & SYNC_COPY, 0);
        assert_ne!(pruned.sync[0] & SYNC_VERTEX_SHADING, 0);
        assert_ne!(pruned.sync[0] & SYNC_PIXEL_SHADING, 0);
        assert_ne!(pruned.sync[0] & SYNC_DEPTH_STENCIL, 0);
    }

    #[test]
    fn non_l2_indirect_consumer_is_never_dropped_after_narrow_compute_barrier() {
        let mut s = DirtyStages::NONE;
        s.mark(DirtyStages::COMPUTE);

        // Barrier 1 flushes compute UAV -> compute UAV only.
        let b1 = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS],
        };
        let p1 = s.prune_global(b1).unwrap();
        s.update_after_global(p1);
        assert!(!s.contains(DirtyStages::CS_EXEC | DirtyStages::SHADER_WRITE));

        // Barrier 2 targets ExecuteIndirect / INDIRECT_ARGUMENT (non-L2 CP/PFP).
        // Must NOT be dropped because b1 only invalidated COMPUTE / UAV.
        let b2 = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
        };
        assert_eq!(s.prune_global(b2), Some(b2));
    }

    #[test]
    fn redundant_global_after_full_barrier_with_no_work_is_dropped() {
        let mut s = DirtyStages::ALL;
        s.update_after_global(FULL);

        // With zero intervening work, a compute UAV->SRV barrier is already
        // satisfied by the preceding FULL barrier.
        let uav_to_srv = Global {
            sync: [SYNC_ALL_SHADING, SYNC_PIXEL_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        };
        assert_eq!(s.prune_global(uav_to_srv), None);

        // Even an indirect barrier with zero intervening work after FULL is covered.
        let to_ind = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
        };
        assert_eq!(s.prune_global(to_ind), None);
    }

    #[test]
    fn access_common_does_not_clear_color_or_depth_attachment_dirty_bits() {
        let mut s = DirtyStages::NONE;
        s.mark(DirtyStages::GFX_SHADERS | DirtyStages::COLOR_ATT | DirtyStages::DEPTH_ATT);
        s.update_after_global(FULL);

        // Color and depth attachment transitions must still wait on RT/DS!
        let rt_tex = tex(
            [SYNC_RENDER_TARGET, SYNC_PIXEL_SHADING],
            [ACCESS_RENDER_TARGET, ACCESS_SHADER_RESOURCE],
            [LAYOUT_RENDER_TARGET, LAYOUT_GENERIC_READ],
        );
        assert_eq!(s.prune_texture(rt_tex), rt_tex);

        let ds_tex = tex(
            [SYNC_DEPTH_STENCIL, SYNC_PIXEL_SHADING],
            [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_SHADER_RESOURCE],
            [LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_GENERIC_READ],
        );
        assert_eq!(s.prune_texture(ds_tex), ds_tex);
    }

    #[test]
    fn texture_barrier_narrows_all_shading_without_clearing_sibling_dirty_state() {
        let mut s = DirtyStages::NONE;
        s.mark(DirtyStages::COMPUTE);

        let t1 = tex(
            [SYNC_ALL_SHADING, SYNC_PIXEL_SHADING],
            [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
            [LAYOUT_UNORDERED_ACCESS, LAYOUT_GENERIC_READ],
        );
        let p1 = s.prune_texture(t1);
        assert_eq!(p1.sync, [SYNC_COMPUTE_SHADING, SYNC_PIXEL_SHADING]);
        assert_eq!(p1.access, [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE]);
        assert_eq!(p1.layout, t1.layout);

        // Because prune_texture does not clear dirty bits, a sibling texture
        // barrier in the same or next call also keeps SYNC_COMPUTE_SHADING.
        let p2 = s.prune_texture(t1);
        assert_eq!(p2.sync, [SYNC_COMPUTE_SHADING, SYNC_PIXEL_SHADING]);
    }

    /// `SYNC_NONE` before would say that nothing in the submission touched it.
    #[test]
    fn a_texture_barrier_behind_clean_stages_still_waits() {
        let written = tex(
            [SYNC_COMPUTE_SHADING, SYNC_PIXEL_SHADING],
            [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
            [LAYOUT_UNORDERED_ACCESS, LAYOUT_GENERIC_READ],
        );
        let mut s = DirtyStages::NONE;
        s.mark(DirtyStages::COMPUTE);
        assert_eq!(s.prune_texture(written), written);
        s.update_after_global(FULL);
        assert!(!s.contains(DirtyStages::COMPUTE));
        assert_eq!(s.prune_texture(written), written);
        for bits in 0..=DirtyStages::ALL_BITS {
            let s = DirtyStages { bits, clean_dst_sync: 0, clean_dst_access: 0 };
            for sync in [SYNC_ALL, SYNC_ALL_SHADING, SYNC_COPY, SYNC_RENDER_TARGET] {
                let t = Texture { sync: [sync, SYNC_PIXEL_SHADING], access: [ACCESS_COMMON, ACCESS_SHADER_RESOURCE], ..written };
                assert_ne!(s.prune_texture(t).sync[0], SYNC_NONE, "{bits:#x} {sync:#x}");
            }
        }
    }

    #[test]
    fn undefined_layout_and_split_barriers_are_never_pruned() {
        let s = DirtyStages::NONE;
        let pooled_undef = tex(
            [SYNC_ALL, SYNC_ALL_SHADING],
            [ACCESS_COMMON, ACCESS_SHADER_RESOURCE],
            [LAYOUT_UNDEFINED, LAYOUT_GENERIC_READ],
        );
        assert_eq!(s.prune_texture(pooled_undef), pooled_undef);
        let given_up = tex(
            [SYNC_ALL_SHADING, SYNC_ALL],
            [ACCESS_UNORDERED_ACCESS, ACCESS_NO_ACCESS],
            [LAYOUT_UNORDERED_ACCESS, LAYOUT_UNDEFINED],
        );
        let mut compute = DirtyStages::NONE;
        compute.mark(DirtyStages::COMPUTE);
        assert_eq!(compute.prune_texture(given_up), given_up);

        let split_g = Global {
            sync: [SYNC_COMPUTE_SHADING | SYNC_SPLIT, SYNC_PIXEL_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        };
        assert_eq!(s.prune_global(split_g), Some(split_g));
    }

    #[test]
    fn pruned_globals_always_satisfy_d3d12_global_takes_and_sync_access_rules() {
        let dirty_cases = [
            DirtyStages::ALL,
            DirtyStages::NONE,
            DirtyStages { bits: DirtyStages::COMPUTE, clean_dst_sync: 0, clean_dst_access: 0 },
            DirtyStages { bits: DirtyStages::GFX_SHADERS | DirtyStages::DEPTH_ATT, clean_dst_sync: 0, clean_dst_access: 0 },
            DirtyStages { bits: DirtyStages::COPY, clean_dst_sync: 0, clean_dst_access: 0 },
            DirtyStages { bits: DirtyStages::COLOR_ATT, clean_dst_sync: 0, clean_dst_access: 0 },
        ];
        let globals = [
            FULL,
            Global { sync: [SYNC_ALL, SYNC_ALL_SHADING], access: [ACCESS_COMMON, ACCESS_COMMON] },
            Global { sync: [SYNC_ALL_SHADING, SYNC_ALL], access: [ACCESS_COMMON, ACCESS_COMMON] },
            Global { sync: [SYNC_ALL_SHADING, SYNC_ALL_SHADING], access: [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS] },
            Global { sync: [SYNC_ALL_SHADING, SYNC_PIXEL_SHADING], access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE] },
            Global { sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT], access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT] },
            Global { sync: [SYNC_COPY, SYNC_ALL], access: [ACCESS_COPY_DEST, ACCESS_COMMON] },
        ];
        for s in dirty_cases {
            for g in globals {
                if let Some(p) = s.prune_global(g) {
                    assert!(p.global_takes(), "invalid global_takes for {p:?} from {g:?} under {s:?}");
                    assert!(valid_sync_access(p.sync[0], p.access[0]), "invalid before pair {p:?}");
                    assert_ne!(p.sync[0], SYNC_NONE, "global barrier must not emit SYNC_NONE: {p:?}");
                }
            }
        }
    }

    #[test]
    fn disabled_on_list_is_noop() {
        let on = OnList::with_enabled(false);
        assert!(!on.is_enabled());
        on.reset();
        on.mark_bits(DirtyStages::COMPUTE);
    }

    #[test]
    fn keep_indirect_reads_prevents_dropping_cp_read_globals_after_full() {
        let mut s = DirtyStages::ALL;
        s.update_after_global(FULL);

        let cp_barriers = [
            Global {
                sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
            },
            Global {
                sync: [SYNC_COMPUTE_SHADING, SYNC_INDEX_INPUT],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDEX_BUFFER],
            },
            Global {
                sync: [SYNC_COMPUTE_SHADING, SYNC_COPY],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_COPY_SOURCE],
            },
        ];
        for cp in cp_barriers {
            assert_eq!(s.prune_global_for(cp, false), None, "keep=false may drop {cp:?} after FULL");
            assert_eq!(s.prune_global_for(cp, true), Some(cp), "keep=true must preserve {cp:?} after FULL");
        }

        // Pure shader-read barriers still drop after FULL even with keep_cp_reads=true.
        let shader_only = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_PIXEL_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        };
        assert_eq!(s.prune_global_for(shader_only, true), None);
    }
}
