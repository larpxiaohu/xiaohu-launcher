//! Off-frame background allocation workers (`XIAOHU_ALLOC_OFF_FRAME`, default off).
//!
//! Moves four frame-blocking D3D12 allocation paths off the title's submit,
//! recording, and heap-pass threads:
//! 1. Proactive `heaps.rs` 128 MiB `Card`/`Upload` heap refills ahead of exhaustion.
//! 2. Proactive D3D12MA 64 MiB texture-pool block pre-growth (`texheap.rs`).
//! 3. Loaded-texture `ID3D12Resource` creation queued from `mips::hand_out_loaded`
//!    so `Host::mips_send` on the submit thread finds textures already created.
//! 4. `Shadow::uploaded_copy` buffer-object `ID3D12Resource` preparation queued
//!    at registration so `heap_buffers` / `shadow::lookup` finds them ready
//!    while preserving exact first-use upload semantics.
//!
//! Workers are lazily started only when `XIAOHU_ALLOC_OFF_FRAME=1` and never
//! block the caller on enqueue: if queues fill or VRAM/RAM headroom tightens,
//! callers seamlessly fall back to the existing on-demand creation path.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, OnceLock, Weak};

use windows::Win32::Graphics::Direct3D12::ID3D12Device;

/// Minimum DXGI local VRAM headroom required before any speculative
/// pre-allocation (heap spare, texture pool pregrow, or bufobj prep).
pub(crate) const VRAM_PREALLOC_RESERVE: u64 = 512 << 20;

/// Minimum available physical RAM required before speculative upload-heap
/// pre-allocation.
pub(crate) const RAM_PREALLOC_RESERVE: u64 = 4 << 30;

const WORKER_COUNT: usize = 2;
const MAX_TEXTURE_QUEUE: usize = 16_384;
const MAX_BUFOBJ_QUEUE: usize = 8_192;

static TEX_PREPPED: AtomicU64 = AtomicU64::new(0);
static BUFOBJ_PREPPED: AtomicU64 = AtomicU64::new(0);
static HEAP_REFILLED: AtomicU64 = AtomicU64::new(0);
static TEX_POOL_PREGROWN: AtomicU64 = AtomicU64::new(0);

/// Pure VRAM headroom gate: returns `true` iff adding `extra` bytes still
/// leaves at least `reserve` bytes below `budget`.
#[inline]
pub(crate) fn has_vram_headroom(budget: u64, used: u64, extra: u64, reserve: u64) -> bool {
    budget > 0
        && used
            .saturating_add(extra)
            .saturating_add(reserve)
            <= budget
}

/// Pure host RAM headroom gate: returns `true` iff available physical RAM
/// minus `extra` still leaves at least `reserve` bytes free.
#[inline]
pub(crate) fn has_ram_headroom(avail: u64, extra: u64, reserve: u64) -> bool {
    avail >= extra.saturating_add(reserve)
}

/// Checks whether DXGI VRAM headroom allows pre-allocating `extra` bytes.
/// Uses the last cached DXGI sample when present to avoid extra DXGI queries;
/// falls back to `cardmem::figures()` only before the first sample exists.
pub(crate) fn vram_headroom_allows(extra: u64) -> bool {
    let figures = crate::cardmem::last_figures().or_else(crate::cardmem::figures);
    match figures {
        Some(f) => has_vram_headroom(f.budget, f.used, extra, VRAM_PREALLOC_RESERVE),
        None => true,
    }
}

/// Checks whether host physical RAM headroom allows pre-allocating `extra` bytes.
pub(crate) fn ram_headroom_allows(extra: u64) -> bool {
    match crate::host::available_physical_ram() {
        Some(avail) => has_ram_headroom(avail, extra, RAM_PREALLOC_RESERVE),
        None => true,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Job<D, T, B> {
    HeapRefill(D, usize),
    TexPregrow(usize),
    Texture(T),
    BufObj(B),
}

struct Queue<D, T, B> {
    heap_refills: VecDeque<(D, usize)>,
    heap_queued: [bool; 5],
    tex_pregrows: VecDeque<usize>,
    tex_pool_queued: [bool; 3],
    textures: VecDeque<T>,
    bufobjs: VecDeque<B>,
    prefer_tex: bool,
}

impl<D, T, B> Queue<D, T, B> {
    const fn new() -> Self {
        Self {
            heap_refills: VecDeque::new(),
            heap_queued: [false; 5],
            tex_pregrows: VecDeque::new(),
            tex_pool_queued: [false; 3],
            textures: VecDeque::new(),
            bufobjs: VecDeque::new(),
            prefer_tex: true,
        }
    }

    fn is_empty(&self) -> bool {
        self.heap_refills.is_empty()
            && self.tex_pregrows.is_empty()
            && self.textures.is_empty()
            && self.bufobjs.is_empty()
    }

    fn push_heap_refill(&mut self, device: D, kind: usize) -> bool {
        if kind >= self.heap_queued.len() || self.heap_queued[kind] {
            return false;
        }
        self.heap_queued[kind] = true;
        self.heap_refills.push_back((device, kind));
        true
    }

    fn push_tex_pregrow(&mut self, pool_index: usize) -> bool {
        if pool_index >= self.tex_pool_queued.len() || self.tex_pool_queued[pool_index] {
            return false;
        }
        self.tex_pool_queued[pool_index] = true;
        self.tex_pregrows.push_back(pool_index);
        true
    }

    fn push_texture(&mut self, tex: T, max_len: usize) -> bool {
        if self.textures.len() >= max_len {
            return false;
        }
        self.textures.push_back(tex);
        true
    }

    fn push_bufobj(&mut self, obj: B, max_len: usize) -> bool {
        if self.bufobjs.len() >= max_len {
            return false;
        }
        self.bufobjs.push_back(obj);
        true
    }

    /// Pops the next job with strict priority:
    /// 1. Buffer-heap refills (`heaps.rs`)
    /// 2. Texture-pool pregrows (`texheap.rs`)
    /// 3. Interleaved loaded textures and buffer objects so neither starves.
    fn pop(&mut self) -> Option<Job<D, T, B>> {
        if let Some((device, kind)) = self.heap_refills.pop_front() {
            self.heap_queued[kind] = false;
            return Some(Job::HeapRefill(device, kind));
        }
        if let Some(pool) = self.tex_pregrows.pop_front() {
            self.tex_pool_queued[pool] = false;
            return Some(Job::TexPregrow(pool));
        }
        let has_tex = !self.textures.is_empty();
        let has_buf = !self.bufobjs.is_empty();
        match (has_tex, has_buf) {
            (true, true) => {
                let take_tex = self.prefer_tex;
                self.prefer_tex = !self.prefer_tex;
                if take_tex {
                    self.textures.pop_front().map(Job::Texture)
                } else {
                    self.bufobjs.pop_front().map(Job::BufObj)
                }
            }
            (true, false) => self.textures.pop_front().map(Job::Texture),
            (false, true) => self.bufobjs.pop_front().map(Job::BufObj),
            (false, false) => None,
        }
    }
}

type LiveQueue = Queue<
    ID3D12Device,
    Weak<crate::texevents::Hosted>,
    ((u64, usize), Weak<crate::bufobj::Object>),
>;

// SAFETY: `ID3D12Device` is free-threaded; `Weak<Hosted>` and `Weak<Object>` are `Send`.
struct SharedQueue(Mutex<LiveQueue>, Condvar);
unsafe impl Send for SharedQueue {}
unsafe impl Sync for SharedQueue {}

static QUEUE: SharedQueue = SharedQueue(Mutex::new(Queue::new()), Condvar::new());
static WORKERS_STARTED: OnceLock<bool> = OnceLock::new();

fn ensure_workers() -> bool {
    *WORKERS_STARTED.get_or_init(|| {
        let mut spawned = 0usize;
        for i in 0..WORKER_COUNT {
            match std::thread::Builder::new()
                .name(format!("xiaohu-alloc-{i}"))
                .spawn(worker_loop)
            {
                Ok(_) => spawned += 1,
                Err(e) => {
                    tracing::warn!(error = %e, worker = i, "alloc_bg: failed to spawn background allocation worker");
                }
            }
        }
        if spawned > 0 {
            tracing::info!(
                workers = spawned,
                vram_reserve_mb = VRAM_PREALLOC_RESERVE >> 20,
                ram_reserve_mb = RAM_PREALLOC_RESERVE >> 20,
                alloc_off_frame = crate::perf_flags::alloc_off_frame(),
                buf_commit_pool = crate::perf_flags::buf_commit_pool(),
                "alloc_bg: background allocation workers started"
            );
            true
        } else {
            false
        }
    })
}

fn worker_loop() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
        };
        // SAFETY: lowering the current background worker thread's priority prevents
        // off-frame heap/resource creation from preempting title render/submit threads.
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
        }
    }
    let _bg = crate::hitch::bg_alloc_scope();
    let mut bufobj_ops: u64 = 0;
    loop {
        let job = {
            let mut q = QUEUE.0.lock().unwrap_or_else(|e| e.into_inner());
            while q.is_empty() {
                q = QUEUE.1.wait(q).unwrap_or_else(|e| e.into_inner());
            }
            q.pop()
        };
        match job {
            Some(Job::HeapRefill(device, kind)) => {
                if crate::heaps::refill_from_bg(&device, kind) {
                    HEAP_REFILLED.fetch_add(1, Relaxed);
                }
            }
            Some(Job::TexPregrow(pool_index)) => {
                if crate::texheap::pregrow_pool_from_bg(pool_index) {
                    TEX_POOL_PREGROWN.fetch_add(1, Relaxed);
                }
            }
            Some(Job::Texture(weak)) => {
                if let Some(hosted) = weak.upgrade()
                    && hosted.made().is_none()
                {
                    let (_, created) = hosted.texture_making(crate::texevents::Maker::Thread);
                    if created {
                        TEX_PREPPED.fetch_add(1, Relaxed);
                    }
                }
            }
            Some(Job::BufObj((key, weak))) => {
                if let Some(object) = weak.upgrade()
                    && object.in_class()
                {
                    if crate::shadow::prepare_uploaded_copy(key, object) {
                        BUFOBJ_PREPPED.fetch_add(1, Relaxed);
                    }
                }
                bufobj_ops = bufobj_ops.wrapping_add(1);
                if bufobj_ops & 63 == 0 {
                    crate::shadow::sweep_dead_prepared();
                }
            }
            None => {}
        }
    }
}

/// Enqueues a background heap refill for `heaps::Kind` (`0..5`).
/// Returns `true` if queued; `false` if already queued or workers unavailable.
pub(crate) fn enqueue_heap_refill(device: ID3D12Device, kind: usize) -> bool {
    if !crate::heaps::bg_refill_allowed(kind) || !ensure_workers() {
        return false;
    }
    let queued = {
        let mut q = QUEUE.0.lock().unwrap_or_else(|e| e.into_inner());
        q.push_heap_refill(device, kind)
    };
    if queued {
        QUEUE.1.notify_one();
    }
    queued
}

/// Enqueues a background D3D12MA texture-pool pregrow for `pool_index` (`0..3`).
pub(crate) fn enqueue_tex_pregrow(pool_index: usize) -> bool {
    if !crate::perf_flags::alloc_off_frame() || !ensure_workers() {
        return false;
    }
    let queued = {
        let mut q = QUEUE.0.lock().unwrap_or_else(|e| e.into_inner());
        q.push_tex_pregrow(pool_index)
    };
    if queued {
        QUEUE.1.notify_one();
    }
    queued
}

/// Enqueues a loaded texture's `Hosted` for background `ID3D12Resource` creation.
pub(crate) fn enqueue_texture(hosted: Weak<crate::texevents::Hosted>) -> bool {
    if !crate::perf_flags::alloc_off_frame() || !ensure_workers() {
        return false;
    }
    let queued = {
        let mut q = QUEUE.0.lock().unwrap_or_else(|e| e.into_inner());
        q.push_texture(hosted, MAX_TEXTURE_QUEUE)
    };
    if queued {
        QUEUE.1.notify_one();
    }
    queued
}

/// Enqueues a newly registered uploaded buffer object for background
/// `Shadow::uploaded_copy` preparation.
pub(crate) fn enqueue_bufobj(key: (u64, usize), object: Weak<crate::bufobj::Object>) -> bool {
    if !crate::perf_flags::alloc_off_frame() || !ensure_workers() {
        return false;
    }
    let queued = {
        let mut q = QUEUE.0.lock().unwrap_or_else(|e| e.into_inner());
        q.push_bufobj((key, object), MAX_BUFOBJ_QUEUE)
    };
    if queued {
        QUEUE.1.notify_one();
    }
    queued
}

/// Counters for diagnostics/tests: `[tex_prepped, bufobj_prepped, heap_refilled, tex_pool_pregrown]`.
#[allow(dead_code)]
pub(crate) fn counts() -> [u64; 4] {
    [
        TEX_PREPPED.load(Relaxed),
        BUFOBJ_PREPPED.load(Relaxed),
        HEAP_REFILLED.load(Relaxed),
        TEX_POOL_PREGROWN.load(Relaxed),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_prioritizes_heaps_and_tex_pools_before_resources() {
        let mut q: Queue<u32, u32, u32> = Queue::new();
        assert!(q.push_texture(10, 8));
        assert!(q.push_bufobj(20, 8));
        assert!(q.push_tex_pregrow(2));
        assert!(q.push_heap_refill(99, 0));

        assert_eq!(q.pop(), Some(Job::HeapRefill(99, 0)));
        assert_eq!(q.pop(), Some(Job::TexPregrow(2)));
        assert_eq!(q.pop(), Some(Job::Texture(10)));
        assert_eq!(q.pop(), Some(Job::BufObj(20)));
        assert_eq!(q.pop(), None);
    }

    #[test]
    fn queue_deduplicates_heap_refills_and_tex_pregrows_until_popped() {
        let mut q: Queue<u32, u32, u32> = Queue::new();
        assert!(q.push_heap_refill(1, 0));
        assert!(!q.push_heap_refill(2, 0));
        assert!(q.push_heap_refill(3, 1));
        assert!(q.push_heap_refill(6, 4));
        assert!(!q.push_heap_refill(7, 4));
        assert!(!q.push_heap_refill(4, 5));
        assert!(!q.push_heap_refill(4, 99));

        assert!(q.push_tex_pregrow(0));
        assert!(!q.push_tex_pregrow(0));
        assert!(!q.push_tex_pregrow(3));

        assert_eq!(q.pop(), Some(Job::HeapRefill(1, 0)));
        assert!(q.push_heap_refill(5, 0));
        assert_eq!(q.pop(), Some(Job::HeapRefill(3, 1)));
        assert_eq!(q.pop(), Some(Job::HeapRefill(6, 4)));
        assert_eq!(q.pop(), Some(Job::HeapRefill(5, 0)));
        assert_eq!(q.pop(), Some(Job::TexPregrow(0)));
        assert!(q.push_tex_pregrow(0));
        assert_eq!(q.pop(), Some(Job::TexPregrow(0)));
        assert_eq!(q.pop(), None);
    }

    #[test]
    fn queue_interleaves_textures_and_bufobjs_and_enforces_bounds() {
        let mut q: Queue<u32, u32, u32> = Queue::new();
        assert!(q.push_texture(1, 2));
        assert!(q.push_texture(2, 2));
        assert!(!q.push_texture(3, 2));
        assert!(q.push_bufobj(10, 2));
        assert!(q.push_bufobj(20, 2));
        assert!(!q.push_bufobj(30, 2));

        assert_eq!(q.pop(), Some(Job::Texture(1)));
        assert_eq!(q.pop(), Some(Job::BufObj(10)));
        assert_eq!(q.pop(), Some(Job::Texture(2)));
        assert_eq!(q.pop(), Some(Job::BufObj(20)));
        assert_eq!(q.pop(), None);
    }

    #[test]
    fn headroom_gates_respect_reserves_and_avoid_overflow() {
        let gib = 1u64 << 30;
        let mib = 1u64 << 20;
        assert!(has_vram_headroom(11 * gib, 6 * gib, 128 * mib, VRAM_PREALLOC_RESERVE));
        assert!(!has_vram_headroom(8 * gib, 7 * gib + 400 * mib, 128 * mib, VRAM_PREALLOC_RESERVE));
        assert!(!has_vram_headroom(0, 0, 64 * mib, VRAM_PREALLOC_RESERVE));
        assert!(!has_vram_headroom(12 * gib, u64::MAX, 64 * mib, VRAM_PREALLOC_RESERVE));

        assert!(has_ram_headroom(16 * gib, 128 * mib, RAM_PREALLOC_RESERVE));
        assert!(!has_ram_headroom(4 * gib, 128 * mib, RAM_PREALLOC_RESERVE));
        assert!(!has_ram_headroom(2 * gib, 128 * mib, RAM_PREALLOC_RESERVE));
    }
}
