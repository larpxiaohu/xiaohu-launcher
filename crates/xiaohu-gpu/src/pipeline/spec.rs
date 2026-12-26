//! Runtime compute root-constant shader specialization (`XIAOHU_COMPUTE_SPEC`).
//!
//! Compute uber-shaders frequently branch on 32-bit root constants (mode enums,
//! bitflags, fixed pass dimensions) that remain invariant for long stretches of
//! play. When `XIAOHU_COMPUTE_SPEC=1` (alias `VICTORY_COMPUTE_SPEC=1`, default
//! OFF), each non-replaced compute pipeline that reads between 1 and
//! [`MAX_WATCHED_CONSTANTS`] root-constant dwords observes their live values
//! without blocking recording threads:
//!
//! 1. Each watched dword tracks up to [`MAX_DWORDS_PER_CARDINALITY`] distinct
//!    values; any dword that varies across more values is marked dynamic and
//!    excluded from the specialization mask (so a per-frame counter never
//!    prevents a stable mode flag in an adjacent dword from specializing).
//! 2. Once a masked constant tuple reaches [`PROMOTE_HITS`] identical
//!    dispatches (up to [`MAX_VARIANTS_PER_PIPELINE`] distinct variants per
//!    pipeline), a job is enqueued non-blockingly onto a single background
//!    worker thread (`xiaohu-compute-spec`).
//! 3. The worker translates the console container with
//!    `xiaohu_shader::emit::translate_assuming`, verifies strict binding
//!    interface compatibility against the generic `HostShader`, compiles a
//!    D3D12 compute PSO sharing the generic pipeline's root signature via the
//!    disk pipeline blob cache (`pipeline/blobs.rs`, with a cache key that
//!    includes the folded `(slot, dword, value)` constants), and publishes it
//!    into a lock-free `OnceLock` slot once within global count
//!    ([`MAX_GLOBAL_VARIANTS`]) and memory ([`MAX_GLOBAL_MEMORY_BYTES`])
//!    bounds.
//! 4. On every compute dispatch, [`ComputeSpec::lookup_or_observe`] checks the
//!    published variants lock-free with exact bit-masked comparison: a
//!    specialized PSO is returned if and only if every folded constant matches
//!    bit-for-bit, falling back to the generic PSO otherwise and never waiting
//!    on background compilation.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_CACHED_PIPELINE_STATE, D3D12_COMPUTE_PIPELINE_STATE_DESC, D3D12_SHADER_BYTECODE,
    ID3D12PipelineState, ID3D12RootSignature,
};
use xiaohu_shader::emit::{DirectBindings, EVERY_ENTRY, HostShader, with_direct_bindings};
use xiaohu_shader::{HwStage, RootType};

use super::Shader;
use crate::perf_flags::ComputeSpecMode;

/// Maximum number of distinct `(slot, dword)` root constants watched per
/// compute shader.
pub(crate) const MAX_WATCHED_CONSTANTS: usize = 16;

/// Number of identical dispatches required before promoting a masked root
/// constant tuple for background specialization.
pub(crate) const PROMOTE_HITS: u32 = 240;

/// Maximum distinct values a single watched dword may take before it is
/// classified as dynamic and dropped from the specialization mask.
pub(crate) const MAX_DWORDS_PER_CARDINALITY: usize = 4;

/// Maximum number of distinct masked tuples tracked simultaneously per
/// compute pipeline during observation before marking the pipeline volatile.
pub(crate) const MAX_TRACKED_TUPLES: usize = 8;

/// Maximum number of specialized variants compiled per compute pipeline.
pub(crate) const MAX_VARIANTS_PER_PIPELINE: usize = 4;

/// Global maximum number of specialized compute PSOs created across a run.
pub(crate) const MAX_GLOBAL_VARIANTS: usize = 32;

/// Global memory budget (bytes) across all specialized compute PSOs in a run
/// (DXIL/cached-blob footprint + per-PSO driver overhead estimate).
pub(crate) const MAX_GLOBAL_MEMORY_BYTES: usize = 16 * 1024 * 1024;

/// Maximum pending jobs buffered for the single background compilation thread;
/// additional promotions are dropped non-blockingly if the queue is full.
const MAX_PENDING_JOBS: usize = 64;

/// Fixed per-PSO overhead estimate added to the cached driver blob size when
/// charging [`MAX_GLOBAL_MEMORY_BYTES`].
const PSO_OVERHEAD_BYTES: usize = 64 * 1024;

/// Wrapper for an immutable `ID3D12RootSignature` shared with the background
/// specialization thread.
struct SendRoot(ID3D12RootSignature);
// SAFETY: `ID3D12RootSignature` is immutable after creation with thread-safe COM refcounting.
unsafe impl Send for SendRoot {}
// SAFETY: as above.
unsafe impl Sync for SendRoot {}

/// Wrapper for an immutable `ID3D12PipelineState` published lock-free to
/// recording threads.
struct SendPso(ID3D12PipelineState);
// SAFETY: `ID3D12PipelineState` is immutable after creation with thread-safe COM refcounting.
unsafe impl Send for SendPso {}
// SAFETY: as above.
unsafe impl Sync for SendPso {}

/// Exact bit-masked root-constant matcher for one specialized variant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SpecMatcher {
    /// Bit `k` is set iff watched constant `k` was folded into this variant.
    /// Always non-zero for a valid matcher.
    pub(crate) mask: u16,
    /// Folded value for every index `k` with `(mask >> k) & 1 != 0`.
    pub(crate) values: [u32; MAX_WATCHED_CONSTANTS],
}

impl SpecMatcher {
    pub(crate) fn new(mask: u16, raw_values: [u32; MAX_WATCHED_CONSTANTS]) -> Option<Self> {
        if mask == 0 {
            return None;
        }
        let mut values = [0u32; MAX_WATCHED_CONSTANTS];
        let mut m = mask;
        while m != 0 {
            let k = m.trailing_zeros() as usize;
            values[k] = raw_values[k];
            m &= m - 1;
        }
        Some(Self { mask, values })
    }

    /// Returns `true` iff every folded constant in `mask` matches `live`
    /// bit-for-bit. Never returns `true` for an empty mask or a truncated slice.
    #[inline]
    pub(crate) fn matches(&self, live: &[u32]) -> bool {
        let mut m = self.mask;
        if m == 0 {
            return false;
        }
        while m != 0 {
            let k = m.trailing_zeros() as usize;
            if k >= live.len() || live[k] != self.values[k] {
                return false;
            }
            m &= m - 1;
        }
        true
    }
}

struct ReadyVariant {
    matcher: SpecMatcher,
    pso: SendPso,
}

#[derive(Clone, Copy, Debug, Default)]
struct DwordTrack {
    vals: [u32; MAX_DWORDS_PER_CARDINALITY],
    count: u8,
    dynamic: bool,
}

impl DwordTrack {
    fn observe(&mut self, v: u32) {
        if self.dynamic {
            return;
        }
        let n = usize::from(self.count);
        for &seen in &self.vals[..n] {
            if seen == v {
                return;
            }
        }
        if n < MAX_DWORDS_PER_CARDINALITY {
            self.vals[n] = v;
            self.count += 1;
        } else {
            self.dynamic = true;
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct TupleEntry {
    values: [u32; MAX_WATCHED_CONSTANTS],
    hits: u32,
    submitted: bool,
}

/// Pure, deterministic stability observer for one compute pipeline's watched
/// root constants.
pub(crate) struct Observer {
    len: usize,
    active_mask: u16,
    dwords: [DwordTrack; MAX_WATCHED_CONSTANTS],
    tuples: Vec<TupleEntry>,
    submitted: Vec<SpecMatcher>,
    settled: bool,
    promote_hits: u32,
}

impl Observer {
    pub(crate) fn new(len: usize) -> Self {
        Self::with_threshold(len, PROMOTE_HITS)
    }

    pub(crate) fn with_threshold(len: usize, promote_hits: u32) -> Self {
        debug_assert!(len > 0 && len <= MAX_WATCHED_CONSTANTS);
        let clamped = len.min(MAX_WATCHED_CONSTANTS);
        let active_mask = if clamped == 16 {
            u16::MAX
        } else {
            (1u16 << clamped) - 1
        };
        Self {
            len: clamped,
            active_mask,
            dwords: [DwordTrack::default(); MAX_WATCHED_CONSTANTS],
            tuples: Vec::new(),
            submitted: Vec::new(),
            settled: clamped == 0,
            promote_hits: promote_hits.max(1),
        }
    }

    pub(crate) fn is_settled(&self) -> bool {
        self.settled
    }

    /// Observes one dispatch's live values for the watched root constants.
    /// Returns `Some(matcher)` at most [`MAX_VARIANTS_PER_PIPELINE`] times when
    /// a masked tuple hits the promotion threshold.
    pub(crate) fn observe(&mut self, live: &[u32]) -> Option<SpecMatcher> {
        if self.settled || live.len() < self.len {
            return None;
        }
        let mut stable_mask = 0u16;
        for (k, &v) in live[..self.len].iter().enumerate() {
            self.dwords[k].observe(v);
            if !self.dwords[k].dynamic {
                stable_mask |= 1u16 << k;
            }
        }
        if stable_mask == 0 {
            self.settled = true;
            self.tuples.clear();
            return None;
        }
        if stable_mask != self.active_mask {
            self.active_mask = stable_mask;
            self.tuples.clear();
        }
        let mut masked = [0u32; MAX_WATCHED_CONSTANTS];
        let mut m = stable_mask;
        while m != 0 {
            let k = m.trailing_zeros() as usize;
            masked[k] = live[k];
            m &= m - 1;
        }
        let idx = if let Some(pos) = self.tuples.iter().position(|t| t.values == masked) {
            pos
        } else {
            if self.tuples.len() >= MAX_TRACKED_TUPLES {
                self.settled = true;
                return None;
            }
            self.tuples.push(TupleEntry {
                values: masked,
                hits: 0,
                submitted: false,
            });
            self.tuples.len() - 1
        };
        let entry = &mut self.tuples[idx];
        entry.hits = entry.hits.saturating_add(1);
        if entry.submitted || entry.hits < self.promote_hits {
            return None;
        }
        entry.submitted = true;
        let matcher = SpecMatcher::new(stable_mask, masked)?;
        if self.submitted.contains(&matcher) {
            return None;
        }
        if self.submitted.len() >= MAX_VARIANTS_PER_PIPELINE {
            self.settled = true;
            return None;
        }
        self.submitted.push(matcher);
        if self.submitted.len() >= MAX_VARIANTS_PER_PIPELINE {
            self.settled = true;
        }
        Some(matcher)
    }
}

/// Global atomic count and memory budget for specialized compute PSOs.
pub(crate) struct SpecBudget {
    max_variants: usize,
    max_bytes: usize,
    variants: AtomicUsize,
    bytes: AtomicUsize,
}

impl SpecBudget {
    pub(crate) const fn new(max_variants: usize, max_bytes: usize) -> Self {
        Self {
            max_variants,
            max_bytes,
            variants: AtomicUsize::new(0),
            bytes: AtomicUsize::new(0),
        }
    }

    /// Cheap non-blocking check whether any headroom remains.
    pub(crate) fn has_room(&self) -> bool {
        self.variants.load(Ordering::Relaxed) < self.max_variants
            && self.bytes.load(Ordering::Relaxed) < self.max_bytes
    }

    /// Atomically reserves one variant slot and `mem_bytes` against both caps.
    /// Returns `true` if reserved, `false` if either cap would be exceeded.
    pub(crate) fn try_reserve(&self, mem_bytes: usize) -> bool {
        // Reserve variant count first.
        let mut cur_v = self.variants.load(Ordering::Acquire);
        loop {
            if cur_v >= self.max_variants {
                return false;
            }
            match self.variants.compare_exchange_weak(
                cur_v,
                cur_v + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(next) => cur_v = next,
            }
        }
        // Reserve memory budget; roll back variant count if memory would overflow.
        let mut cur_b = self.bytes.load(Ordering::Acquire);
        loop {
            let Some(next_b) = cur_b.checked_add(mem_bytes) else {
                self.variants.fetch_sub(1, Ordering::AcqRel);
                return false;
            };
            if next_b > self.max_bytes {
                self.variants.fetch_sub(1, Ordering::AcqRel);
                return false;
            }
            match self.bytes.compare_exchange_weak(
                cur_b,
                next_b,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return true,
                Err(next) => cur_b = next,
            }
        }
    }

    /// Releases a previously reserved slot (e.g. if PSO creation failed after
    /// reservation).
    pub(crate) fn release(&self, mem_bytes: usize) {
        self.bytes.fetch_sub(mem_bytes, Ordering::AcqRel);
        self.variants.fetch_sub(1, Ordering::AcqRel);
    }

    pub(crate) fn snapshot(&self) -> (usize, usize) {
        (
            self.variants.load(Ordering::Relaxed),
            self.bytes.load(Ordering::Relaxed),
        )
    }
}

static GLOBAL_BUDGET: SpecBudget = SpecBudget::new(MAX_GLOBAL_VARIANTS, MAX_GLOBAL_MEMORY_BYTES);

/// Extracts the sorted, deduplicated `(root_slot, dword)` list of
/// `RootType::Constants` dwords read by `host`. Returns `None` if the shader is
/// not a compute shader, reads zero root constants, or reads more than
/// [`MAX_WATCHED_CONSTANTS`] dwords.
pub(crate) fn watched_constants(host: &HostShader) -> Option<Vec<(u8, u16)>> {
    if host.stage != HwStage::Cs {
        return None;
    }
    let mut watched: Vec<(u8, u16)> = Vec::new();
    for u in &host.user_data {
        if u.root == RootType::Constants {
            let dword = u16::try_from(u.dword).ok()?;
            watched.push((u.slot, dword));
        }
    }
    watched.sort_unstable();
    watched.dedup();
    if watched.is_empty() || watched.len() > MAX_WATCHED_CONSTANTS {
        return None;
    }
    Some(watched)
}

/// Verifies that a specialized `HostShader` can be bound safely with the exact
/// same `ID3D12RootSignature` and `Stage::plan` built for `generic`.
pub(crate) fn compatible_interface(generic: &HostShader, spec: &HostShader) -> bool {
    if generic.stage != HwStage::Cs || spec.stage != HwStage::Cs {
        return false;
    }
    if spec.user_data_dwords() > generic.user_data_dwords() {
        return false;
    }
    if !spec.user_data.iter().all(|u| generic.user_data.contains(u)) {
        return false;
    }
    if spec.samplers != generic.samplers || spec.static_samplers != generic.static_samplers {
        return false;
    }
    if spec.root_cbvs != generic.root_cbvs
        || spec.root_srvs != generic.root_srvs
        || spec.root_uavs != generic.root_uavs
    {
        return false;
    }
    if spec.half_views != generic.half_views
        || spec.root_indexed_views != generic.root_indexed_views
    {
        return false;
    }
    if spec.packed_shifts != generic.packed_shifts
        || spec.promoted_cbvs != generic.promoted_cbvs
        || spec.promoted_srvs != generic.promoted_srvs
    {
        return false;
    }
    if !spec.slot_views.iter().all(|&(slot, entry)| {
        generic.slot_views.contains(&(slot, entry))
            || generic.slot_views.contains(&(slot, EVERY_ENTRY))
    }) {
        return false;
    }
    true
}

/// Builds the canonical `assumptions` list `(slot, dword, value)` for `matcher`
/// against `watched`, sorted by `(slot, dword)`.
pub(crate) fn assumptions_for(
    watched: &[(u8, u16)],
    matcher: &SpecMatcher,
) -> Vec<(u8, u32, u32)> {
    let mut out = Vec::new();
    let mut m = matcher.mask;
    while m != 0 {
        let k = m.trailing_zeros() as usize;
        if let Some(&(slot, dword)) = watched.get(k) {
            out.push((slot, u32::from(dword), matcher.values[k]));
        }
        m &= m - 1;
    }
    out.sort_unstable_by_key(|&(s, d, _)| (s, d));
    out
}

/// Canonical pipeline-blob state string that uniquely identifies the folded
/// root constants in `pipeline/blobs.rs` (distinct from generic `""`).
pub(crate) fn spec_blob_state(assumptions: &[(u8, u32, u32)]) -> String {
    let mut sorted: Vec<(u8, u32, u32)> = assumptions.to_vec();
    sorted.sort_unstable_by_key(|&(s, d, _)| (s, d));
    let mut out = String::from("spec:");
    for (i, (slot, dword, val)) in sorted.into_iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        use std::fmt::Write;
        let _ = write!(&mut out, "{slot}.{dword}={val:08x}");
    }
    out
}

/// Computes the 16-byte `pipeline/blobs.rs` cache key for a specialized compute
/// PSO, covering `"compute"`, the serialized root signature, the specialized
/// DXIL bytecode, and the folded `(slot, dword, value)` constants.
pub(crate) fn spec_blob_key(
    root_blob: &[u8],
    spec_dxil: &[u8],
    assumptions: &[(u8, u32, u32)],
) -> [u8; 16] {
    let prefix = super::blobs::name_prefix("compute", root_blob, &[spec_dxil]);
    let state = spec_blob_state(assumptions);
    super::blobs::finish_name_key(prefix, &state)
}

/// Per-compute-pipeline runtime specialization state owned by `HostPipeline`.
pub(crate) struct ComputeSpec {
    shader: Arc<Shader>,
    /// Whether the generic compute stage uses the unpromoted ("lean") binding
    /// form (`DirectBindings::Off`), so specialized variants must too.
    lean: bool,
    /// Whether the generic compute stage uses the cached unreplaced fallback
    /// translation (`Stage::fallback`).
    fallback: bool,
    root: SendRoot,
    root_blob: Arc<[u8]>,
    watched: Box<[(u8, u16)]>,
    /// Lock-free published specialized PSOs (`0..ready_count` are initialized).
    variants: [OnceLock<ReadyVariant>; MAX_VARIANTS_PER_PIPELINE],
    ready_count: AtomicUsize,
    /// Set once observation is complete (full, volatile, or global cap hit) so
    /// unmatched dispatches skip the observer lock with one relaxed load.
    settled: AtomicBool,
    observer: Mutex<Observer>,
}

impl ComputeSpec {
    fn generic_translated(&self) -> Option<&super::Translated> {
        if self.lean {
            self.shader.lean_translated(false)
        } else if self.fallback {
            self.shader.translate_unreplaced(false)
        } else {
            self.shader.translated()
        }
    }

    /// Creates specialization state for a non-replaced compute pipeline whose
    /// generic translation reads `1..=MAX_WATCHED_CONSTANTS` root constants.
    /// Returns `None` when `XIAOHU_COMPUTE_SPEC` is off or the pipeline does
    /// not qualify.
    pub(crate) fn for_compute(
        shader: Arc<Shader>,
        lean: bool,
        fallback: bool,
        root: ID3D12RootSignature,
        root_blob: Arc<[u8]>,
    ) -> Option<Arc<Self>> {
        if !crate::perf_flags::compute_spec_active() {
            return None;
        }
        let translated = if lean {
            shader.lean_translated(false)?
        } else if fallback {
            shader.translate_unreplaced(false)?
        } else {
            shader.translated()?
        };
        if translated.replaced {
            return None;
        }
        let watched = watched_constants(&translated.host)?;
        let len = watched.len();
        Some(Arc::new(Self {
            shader,
            lean,
            fallback,
            root: SendRoot(root),
            root_blob,
            watched: watched.into_boxed_slice(),
            variants: std::array::from_fn(|_| OnceLock::new()),
            ready_count: AtomicUsize::new(0),
            settled: AtomicBool::new(false),
            observer: Mutex::new(Observer::new(len)),
        }))
    }

    /// Hot-path per-dispatch lookup: checks ready specialized PSOs lock-free
    /// and returns an exact match if present; otherwise non-blockingly observes
    /// the live root constants and queues background compilation on promotion.
    /// Never blocks waiting for shader translation or PSO creation.
    #[inline]
    pub(crate) fn lookup_or_observe(
        self: &Arc<Self>,
        read_word: impl Fn(u8, u16) -> u32,
    ) -> Option<&ID3D12PipelineState> {
        let len = self.watched.len();
        let mut live = [0u32; MAX_WATCHED_CONSTANTS];
        for (i, &(slot, dword)) in self.watched.iter().enumerate() {
            live[i] = read_word(slot, dword);
        }
        let slice = &live[..len];

        // 1. Lock-free exact match against already-published variants.
        let ready = self.ready_count.load(Ordering::Acquire);
        if ready > 0 {
            for slot in &self.variants[..ready] {
                if let Some(v) = slot.get()
                    && v.matcher.matches(slice)
                {
                    return Some(&v.pso.0);
                }
            }
        }

        // 2. Skip observation once settled or once global cap is exhausted.
        if self.settled.load(Ordering::Relaxed) {
            return None;
        }
        let mode = crate::perf_flags::compute_spec_mode();
        if mode == ComputeSpecMode::On && !GLOBAL_BUDGET.has_room() {
            self.settled.store(true, Ordering::Relaxed);
            return None;
        }

        // 3. Non-blocking observer update (`try_lock` so recording threads never contend).
        let Ok(mut obs) = self.observer.try_lock() else {
            return None;
        };
        let promoted = obs.observe(slice);
        if obs.is_settled() {
            self.settled.store(true, Ordering::Relaxed);
        }
        drop(obs);

        if let Some(matcher) = promoted {
            match mode {
                ComputeSpecMode::Report => {
                    let assumptions = assumptions_for(&self.watched, &matcher);
                    let state = spec_blob_state(&assumptions);
                    tracing::info!(
                        shader = %self.shader.hash,
                        constants = %state,
                        "compute spec report: stable root constants qualified"
                    );
                }
                ComputeSpecMode::On => {
                    enqueue_job(SpecJob {
                        spec: Arc::clone(self),
                        matcher,
                    });
                }
                ComputeSpecMode::Off => {}
            }
        }
        None
    }

    fn publish_variant(&self, matcher: SpecMatcher, pso: ID3D12PipelineState) -> bool {
        let idx = self.ready_count.load(Ordering::Acquire);
        if idx >= MAX_VARIANTS_PER_PIPELINE {
            return false;
        }
        if self.variants[idx]
            .set(ReadyVariant {
                matcher,
                pso: SendPso(pso),
            })
            .is_err()
        {
            return false;
        }
        self.ready_count.store(idx + 1, Ordering::Release);
        true
    }
}

struct SpecJob {
    spec: Arc<ComputeSpec>,
    matcher: SpecMatcher,
}

struct WorkerQueue {
    jobs: Mutex<VecDeque<SpecJob>>,
    wake: Condvar,
}

fn worker_queue() -> &'static Arc<WorkerQueue> {
    static WORKER: OnceLock<Arc<WorkerQueue>> = OnceLock::new();
    WORKER.get_or_init(|| {
        let queue = Arc::new(WorkerQueue {
            jobs: Mutex::new(VecDeque::new()),
            wake: Condvar::new(),
        });
        let bg = Arc::clone(&queue);
        let _ = std::thread::Builder::new()
            .name("xiaohu-compute-spec".into())
            .spawn(move || worker_loop(bg));
        queue
    })
}

fn enqueue_job(job: SpecJob) {
    let q = worker_queue();
    let Ok(mut jobs) = q.jobs.try_lock() else {
        return;
    };
    if jobs.len() >= MAX_PENDING_JOBS {
        return;
    }
    jobs.push_back(job);
    q.wake.notify_one();
}

fn worker_loop(queue: Arc<WorkerQueue>) {
    loop {
        let job = {
            let mut jobs = queue.jobs.lock().unwrap_or_else(|e| e.into_inner());
            while jobs.is_empty() {
                jobs = queue.wake.wait(jobs).unwrap_or_else(|e| e.into_inner());
            }
            jobs.pop_front()
        };
        if let Some(job) = job {
            compile_job(job);
        }
    }
}

fn estimate_pso_memory(pso: &ID3D12PipelineState, dxil_len: usize) -> usize {
    // SAFETY: read-only COM queries on a live `ID3D12PipelineState` and its returned `ID3DBlob`.
    let blob_bytes = unsafe {
        pso.GetCachedBlob()
            .map(|b| b.GetBufferSize())
            .unwrap_or_else(|_| dxil_len.saturating_mul(4))
    };
    blob_bytes.saturating_add(PSO_OVERHEAD_BYTES)
}

fn compile_job(job: SpecJob) {
    let SpecJob { spec, matcher } = job;
    if !GLOBAL_BUDGET.has_room() {
        return;
    }
    let Some(generic_translated) = spec.generic_translated() else {
        return;
    };
    if generic_translated.replaced {
        return;
    }
    let assumptions = assumptions_for(&spec.watched, &matcher);
    if assumptions.is_empty() {
        return;
    }
    let state_label = spec_blob_state(&assumptions);

    let translated = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let translate = || xiaohu_shader::emit::translate_assuming(spec.shader.container(), &assumptions);
        let layout = spec.shader.user_layout(false, !spec.lean && !spec.fallback);
        let run = || layout.with(translate);
        if spec.lean { with_direct_bindings(DirectBindings::Off, run) } else { run() }
    }));
    let spec_host = match translated {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => {
            tracing::debug!(
                shader = %spec.shader.hash,
                constants = %state_label,
                error = %e,
                "compute spec: specialized translation failed"
            );
            return;
        }
        Err(_) => {
            tracing::warn!(
                shader = %spec.shader.hash,
                constants = %state_label,
                "compute spec: specialized translation panicked"
            );
            return;
        }
    };

    if !compatible_interface(&generic_translated.host, &spec_host) {
        tracing::debug!(
            shader = %spec.shader.hash,
            constants = %state_label,
            "compute spec: skipped due to binding interface mismatch"
        );
        return;
    }
    if let Ok(generic_code) = spec.shader.dxil(generic_translated, false, spec.lean)
        && spec_host.dxil == &generic_code[..]
    {
        tracing::debug!(
            shader = %spec.shader.hash,
            constants = %state_label,
            "compute spec: skipped because folded DXIL matched generic"
        );
        return;
    }

    let max_cs_kb = crate::intelgen::intel_max_cs_dxil_kb();
    if max_cs_kb > 0 && spec_host.dxil.len() > max_cs_kb * 1024 {
        return;
    }

    let Some(host) = crate::host::host() else {
        return;
    };
    let blob_key = spec_blob_key(&spec.root_blob, &spec_host.dxil, &assumptions);
    let named = [xiaohu_core::pipeline_in_flight::ShaderRef {
        stage: xiaohu_core::pipeline_in_flight::Stage::Compute,
        hash: spec.shader.hash_u64,
        replaced: false,
    }];
    let pso = match super::blobs::pipeline_key_with_ir(
        &host.device,
        blob_key,
        "compute",
        spec_host.dxil.len(),
        |cached| {
        let cached_pso = cached.map_or(D3D12_CACHED_PIPELINE_STATE::default(), |bytes| {
            D3D12_CACHED_PIPELINE_STATE {
                pCachedBlob: bytes.as_ptr().cast(),
                CachedBlobSizeInBytes: bytes.len(),
            }
        });
        let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            // SAFETY: borrowed COM pointer the description never releases; `spec.root`
            // outlives `desc`.
            pRootSignature: unsafe { std::mem::transmute_copy(&spec.root.0) },
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: spec_host.dxil.as_ptr().cast(),
                BytecodeLength: spec_host.dxil.len(),
            },
            CachedPSO: cached_pso,
            ..Default::default()
        };
        // As every other creation: one at a time in Intel's compiler, named in a crash record.
        super::host::track_pipeline_call("compute", cached.is_some(), &blob_key, &named, || {
            // SAFETY: live device, root signature, DXIL bytecode, and optional cached blob.
            unsafe { host.device.CreateComputePipelineState(&desc) }
        })
    }) {
        Ok(pso) => pso,
        Err(e) => {
            tracing::debug!(
                shader = %spec.shader.hash,
                constants = %state_label,
                error = %e,
                "compute spec: CreateComputePipelineState refused"
            );
            return;
        }
    };

    let mem_bytes = estimate_pso_memory(&pso, spec_host.dxil.len());
    if !GLOBAL_BUDGET.try_reserve(mem_bytes) {
        tracing::debug!(
            shader = %spec.shader.hash,
            constants = %state_label,
            mem_bytes,
            "compute spec: global variant/memory cap reached"
        );
        return;
    }

    crate::host::name(&pso, || format!("compute spec {} {state_label}", spec.shader.hash));
    if !spec.publish_variant(matcher, pso) {
        GLOBAL_BUDGET.release(mem_bytes);
        return;
    }
    let (used_variants, used_bytes) = GLOBAL_BUDGET.snapshot();
    tracing::info!(
        shader = %spec.shader.hash,
        constants = %state_label,
        generic_dxil = generic_translated.code.len(),
        spec_dxil = spec_host.dxil.len(),
        variants = used_variants,
        memory_kb = used_bytes / 1024,
        "compute spec: specialized pipeline active"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use xiaohu_shader::emit::UserData;

    fn sample_host_shader(user_data: Vec<UserData>) -> HostShader {
        HostShader {
            stage: HwStage::Cs,
            dxil: vec![1, 2, 3, 4],
            user_data,
            samplers: vec![[1, 2, 3, 4]],
            static_samplers: Vec::new(),
            root_cbvs: vec![0],
            root_srvs: vec![252],
            root_uavs: vec![],
            root_indexed_views: Vec::new(),
            half_views: vec![(0, 8)],
            half_accesses: 0,
            lds_meetings: [0; 2],
            constant_reads: Vec::new(),
            slot_views: vec![(0, 2)],
            packed_shifts: false,
            promoted_cbvs: Vec::new(),
            promoted_srvs: Vec::new(),
        }
    }

    #[test]
    fn matcher_requires_exact_match_on_every_folded_constant() {
        let mut vals = [0u32; MAX_WATCHED_CONSTANTS];
        vals[0] = 960;
        vals[1] = 1;
        vals[3] = 0xDEAD_BEEF;
        // Fold indices 0 and 1, leave index 2 dynamic, fold index 3.
        let matcher = SpecMatcher::new(0b1011, vals).expect("non-zero mask");

        // Exact match on folded words; un-folded index 2 can vary freely.
        assert!(matcher.matches(&[960, 1, 0, 0xDEAD_BEEF]));
        assert!(matcher.matches(&[960, 1, 123456, 0xDEAD_BEEF]));

        // Single-bit mismatch on any folded constant MUST NOT match.
        assert!(!matcher.matches(&[961, 1, 0, 0xDEAD_BEEF]));
        assert!(!matcher.matches(&[960, 0, 0, 0xDEAD_BEEF]));
        assert!(!matcher.matches(&[960, 2, 0, 0xDEAD_BEEF]));
        assert!(!matcher.matches(&[960, 1, 0, 0xDEAD_BEEE]));

        // Truncated live slice cannot match.
        assert!(!matcher.matches(&[960, 1, 0]));

        // Empty mask is rejected.
        assert!(SpecMatcher::new(0, vals).is_none());
    }

    #[test]
    fn observer_promotes_at_threshold_and_bounds_variants_per_pipeline() {
        let mut obs = Observer::with_threshold(2, 240);
        // 239 dispatches must NOT promote yet.
        for _ in 0..239 {
            assert!(obs.observe(&[960, 1]).is_none());
        }
        // Dispatch #240 promotes (960, 1).
        let m1 = obs.observe(&[960, 1]).expect("promote at 240");
        assert_eq!(m1.mask, 0b11);
        assert!(m1.matches(&[960, 1]));
        assert!(!m1.matches(&[960, 2]));

        // Further dispatches with the same tuple never duplicate-promote.
        for _ in 0..500 {
            assert!(obs.observe(&[960, 1]).is_none());
        }

        // Up to 4 distinct modes (0, 1, 2, 3) can promote per pipeline.
        for mode in [0u32, 2, 3] {
            for _ in 0..239 {
                assert!(obs.observe(&[960, mode]).is_none());
            }
            let m = obs.observe(&[960, mode]).expect("promote mode");
            assert!(m.matches(&[960, mode]));
        }
        // 4 variants promoted => observer settles and never promotes a 5th.
        assert!(obs.is_settled());
        for _ in 0..300 {
            assert!(obs.observe(&[960, 4]).is_none());
        }
    }

    #[test]
    fn observer_masks_out_dynamic_counter_and_specializes_stable_mode() {
        let mut obs = Observer::with_threshold(2, 240);
        // Dword 0 increments every dispatch (frame/pass counter); dword 1 stays at mode 2.
        let mut promoted = None;
        for frame in 0..300u32 {
            if let Some(m) = obs.observe(&[frame, 2]) {
                promoted = Some((frame, m));
                break;
            }
        }
        let (frame, m) = promoted.expect("stable mode dword should still promote");
        // Dword 0 became dynamic on frame 4 (5th distinct value), resetting tuple count,
        // so promotion happens 240 dispatches later (around frame 243).
        assert!(frame >= 240, "promoted too early at frame {frame}");
        assert_eq!(m.mask, 0b10, "only stable dword 1 should be folded");
        assert!(m.matches(&[0, 2]));
        assert!(m.matches(&[999_999, 2]));
        assert!(!m.matches(&[0, 1]));
    }

    #[test]
    fn observer_settles_when_all_dwords_are_dynamic() {
        let mut obs = Observer::with_threshold(2, 240);
        for i in 0..10u32 {
            assert!(obs.observe(&[i, i * 10]).is_none());
        }
        assert!(obs.is_settled(), "fully dynamic shader must settle promptly");
    }

    #[test]
    fn global_budget_enforces_count_and_memory_bounds() {
        // Count cap test.
        let count_cap = SpecBudget::new(MAX_GLOBAL_VARIANTS, 1024 * 1024 * 1024);
        for _ in 0..MAX_GLOBAL_VARIANTS {
            assert!(count_cap.has_room());
            assert!(count_cap.try_reserve(1024));
        }
        assert!(!count_cap.has_room());
        assert!(!count_cap.try_reserve(1024));
        assert_eq!(count_cap.snapshot(), (MAX_GLOBAL_VARIANTS, MAX_GLOBAL_VARIANTS * 1024));

        // Release frees capacity back.
        count_cap.release(1024);
        assert!(count_cap.has_room());
        assert!(count_cap.try_reserve(1024));

        // Memory cap test (16 MiB).
        let mem_cap = SpecBudget::new(MAX_GLOBAL_VARIANTS, MAX_GLOBAL_MEMORY_BYTES);
        let chunk = 4 * 1024 * 1024;
        for _ in 0..4 {
            assert!(mem_cap.try_reserve(chunk));
        }
        assert!(!mem_cap.has_room());
        assert!(!mem_cap.try_reserve(1));
        assert_eq!(mem_cap.snapshot(), (4, MAX_GLOBAL_MEMORY_BYTES));
    }

    #[test]
    fn blob_cache_key_includes_folded_constants_and_canonicalizes_order() {
        let root_blob = b"root-signature-bytes";
        let dxil = b"fake-dxil-bytes";

        let generic_key = super::super::blobs::finish_name_key(
            super::super::blobs::name_prefix("compute", root_blob, &[dxil]),
            "",
        );
        let k_mode1 = spec_blob_key(root_blob, dxil, &[(2, 1, 1), (2, 0, 960)]);
        let k_mode1_reordered = spec_blob_key(root_blob, dxil, &[(2, 0, 960), (2, 1, 1)]);
        let k_mode2 = spec_blob_key(root_blob, dxil, &[(2, 1, 2), (2, 0, 960)]);

        assert_ne!(generic_key, k_mode1, "spec blob key must differ from generic");
        assert_eq!(k_mode1, k_mode1_reordered, "spec blob key must be order-independent");
        assert_ne!(k_mode1, k_mode2, "different folded constants must produce distinct blob keys");
        assert_eq!(spec_blob_state(&[(2, 1, 1), (2, 0, 960)]), "spec:2.0=000003c0,2.1=00000001");
    }

    #[test]
    fn compatible_interface_checks_all_bindings() {
        let generic = sample_host_shader(vec![
            UserData { index: 4, slot: 0, root: RootType::Table, dword: 0 },
            UserData { index: 6, slot: 2, root: RootType::Constants, dword: 0 },
            UserData { index: 7, slot: 2, root: RootType::Constants, dword: 1 },
        ]);

        // Omitting the folded root constant (2, 1) is compatible.
        let ok_spec = sample_host_shader(vec![
            UserData { index: 4, slot: 0, root: RootType::Table, dword: 0 },
            UserData { index: 6, slot: 2, root: RootType::Constants, dword: 0 },
        ]);
        assert!(compatible_interface(&generic, &ok_spec));

        // Shifted user_data index is rejected.
        let shifted = sample_host_shader(vec![
            UserData { index: 5, slot: 0, root: RootType::Table, dword: 0 },
        ]);
        assert!(!compatible_interface(&generic, &shifted));

        // Extra sampler or root SRV is rejected.
        let mut extra_srv = ok_spec.clone();
        extra_srv.root_srvs.push(253);
        assert!(!compatible_interface(&generic, &extra_srv));

        // Differing half_views is rejected.
        let mut diff_half = ok_spec.clone();
        diff_half.half_views.clear();
        assert!(!compatible_interface(&generic, &diff_half));

        // Uncovered slot_view is rejected; EVERY_ENTRY in generic covers any entry.
        let mut extra_slot = ok_spec.clone();
        extra_slot.slot_views.push((0, 9));
        assert!(!compatible_interface(&generic, &extra_slot));
        let mut generic_every = generic.clone();
        generic_every.slot_views = vec![(0, EVERY_ENTRY)];
        assert!(compatible_interface(&generic_every, &extra_slot));

        // Direct-binding promotion form (packed_shifts + promoted_cbvs) must match identically.
        let mut diff_packed = ok_spec.clone();
        diff_packed.packed_shifts = true;
        assert!(!compatible_interface(&generic, &diff_packed));

        let cbv = xiaohu_shader::emit::PromotedCbv {
            reg: 0,
            table_slot: 0,
            table_dword: 0,
        };
        let mut diff_cbvs = ok_spec.clone();
        diff_cbvs.promoted_cbvs.push(cbv);
        assert!(!compatible_interface(&generic, &diff_cbvs));

        let mut promoted_generic = generic.clone();
        promoted_generic.packed_shifts = true;
        promoted_generic.promoted_cbvs.push(cbv);
        let mut promoted_spec = ok_spec.clone();
        promoted_spec.packed_shifts = true;
        promoted_spec.promoted_cbvs.push(cbv);
        assert!(compatible_interface(&promoted_generic, &promoted_spec));

        let srv = xiaohu_shader::emit::PromotedSrv {
            reg: 0,
            table_slot: 0,
            table_dword: 8,
            dxil_kind: 2,
            elem_type: 9,
            shift_slot: u8::MAX,
        };
        let mut diff_srvs = promoted_spec.clone();
        diff_srvs.promoted_srvs.push(srv);
        assert!(!compatible_interface(&promoted_generic, &diff_srvs));

        promoted_generic.promoted_srvs.push(srv);
        promoted_spec.promoted_srvs.push(srv);
        assert!(compatible_interface(&promoted_generic, &promoted_spec));
    }

    #[test]
    fn watched_constants_filters_and_caps() {
        let host = sample_host_shader(vec![
            UserData { index: 4, slot: 0, root: RootType::Table, dword: 0 },
            UserData { index: 7, slot: 2, root: RootType::Constants, dword: 1 },
            UserData { index: 6, slot: 2, root: RootType::Constants, dword: 0 },
            UserData { index: 8, slot: 0, root: RootType::Other(0x100), dword: 0 },
        ]);
        assert_eq!(watched_constants(&host), Some(vec![(2, 0), (2, 1)]));

        let no_rc = sample_host_shader(vec![
            UserData { index: 4, slot: 0, root: RootType::Table, dword: 0 },
        ]);
        assert_eq!(watched_constants(&no_rc), None);

        let too_many = sample_host_shader(
            (0..=MAX_WATCHED_CONSTANTS as u32)
                .map(|d| UserData { index: d, slot: 1, root: RootType::Constants, dword: d })
                .collect(),
        );
        assert_eq!(watched_constants(&too_many), None);
    }
}
