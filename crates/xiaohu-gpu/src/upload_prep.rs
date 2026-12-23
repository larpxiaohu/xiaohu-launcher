//! Off-submit-thread upload preparation worker pool
//! (`XIAOHU_UPLOAD_PREP_OFFTHREAD` / `VICTORY_UPLOAD_PREP_OFFTHREAD`,
//! default OFF).
//!
//! Moves CPU-side texture read/detile drains (`texevents`), host buffer
//! refreshes (`Batch::flush` / `Batch::flush_one`), open-lock buffer-object
//! staging copies (`shadow::object_written`), and overlapped shadow-snapshot
//! copies (`shadow::take_snapshots`) off the submitting thread onto a
//! dedicated, lazily spawned pool of persistent worker threads
//! (`xiaohu-upload-prep-*`).
//!
//! Unlike `shadow::wide` (which runs jobs on the calling submit thread and
//! only fans out at `>= 4` refreshes), this pool never executes copy or
//! detile jobs on the submitting thread:
//! - Early texture kicks (`kick`) start detiling pending `texevents` at the
//!   beginning of `Host::submit`, overlapping with `ask_once`, `run_deferred`,
//!   `preludes`, and `mips_send`.
//! - Overlapped batches (`spawn_batch` -> [`PrepHandle`]) run shadow snapshot
//!   copies and open-lock buffer-object staging copies concurrently with
//!   `texture_send`, `small_and_heap_send`, `sparse::send`, and `card_before`,
//!   joining strictly before the GPU consumes them.
//! - Synchronous barrier batches (`run_blocking`) fan out remaining unread
//!   textures and buffer refreshes across workers while keeping the submit
//!   thread's L1/L2 cache free of staging/detile churn.
//!
//! When `XIAOHU_UPLOAD_PREP_OFFTHREAD` is off (the default), zero worker
//! threads are spawned and every entry point is a single relaxed atomic check.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, Once, OnceLock};
use std::time::Instant;

pub(crate) type Job = Box<dyn FnOnce() + Send>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    TexEarlyKick,
    TexDrain,
    BufferRefresh,
    ShadowSnapshot,
    OpenObject,
}

#[inline(always)]
pub(crate) fn enabled() -> bool {
    crate::perf_flags::upload_prep_offthread()
}

/// Computes the persistent `xiaohu-upload-prep-*` worker count:
/// `(logical / 4).clamp(2, 4)`, capped to `(fast_cores - 1).max(1)` on hybrid
/// CPUs so P-cores are never oversubscribed.
pub(crate) fn worker_count_for(logical: usize, hybrid_fast_cores: Option<usize>) -> usize {
    let base = (logical / 4).clamp(2, 4);
    match hybrid_fast_cores {
        Some(fast) => base.min(fast.saturating_sub(1).max(1)),
        None => base,
    }
}

struct BatchSync {
    remaining: AtomicUsize,
    done: Mutex<bool>,
    cv: Condvar,
}

impl BatchSync {
    fn new(count: usize) -> Arc<Self> {
        Arc::new(Self {
            remaining: AtomicUsize::new(count),
            done: Mutex::new(count == 0),
            cv: Condvar::new(),
        })
    }

    fn finish_one(&self) {
        if self.remaining.fetch_sub(1, Ordering::AcqRel) == 1 {
            let mut done = self.done.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            *done = true;
            drop(done);
            self.cv.notify_all();
        }
    }

    fn wait(&self) -> (bool, u64) {
        if self.remaining.load(Ordering::Acquire) == 0 {
            return (true, 0);
        }
        let began = Instant::now();
        let mut done = self.done.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        while !*done {
            done = self.cv.wait(done).unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        (false, began.elapsed().as_micros() as u64)
    }
}

struct FinishGuard(Option<Arc<BatchSync>>);

impl Drop for FinishGuard {
    fn drop(&mut self) {
        if let Some(sync) = self.0.take() {
            sync.finish_one();
        }
    }
}

struct QueuedItem {
    job: Job,
    sync: Option<Arc<BatchSync>>,
}

struct Pool {
    queue: Mutex<VecDeque<QueuedItem>>,
    wake: Condvar,
    workers: AtomicUsize,
}

impl Pool {
    fn try_new_with<F>(workers: usize, mut spawn: F) -> Option<&'static Self>
    where
        F: FnMut(usize, &'static Pool) -> std::io::Result<()>,
    {
        let pool: &'static Pool = Box::leak(Box::new(Pool {
            queue: Mutex::new(VecDeque::with_capacity(64)),
            wake: Condvar::new(),
            workers: AtomicUsize::new(0),
        }));
        let mut started = 0usize;
        for i in 0..workers {
            match spawn(i, pool) {
                Ok(()) => started += 1,
                Err(e) => {
                    tracing::warn!(
                        worker = i,
                        error = %e,
                        "upload_prep: failed to spawn worker thread"
                    );
                }
            }
        }
        pool.workers.store(started, Ordering::Release);
        if started == 0 {
            tracing::warn!("upload_prep: no worker threads started; falling back to inline execution");
            None
        } else {
            Some(pool)
        }
    }

    fn new(workers: usize) -> Option<&'static Self> {
        Self::try_new_with(workers, |i, pool| {
            let name = format!("xiaohu-upload-prep-{i}");
            std::thread::Builder::new()
                .name(name.clone())
                .spawn(move || {
                    xiaohu_tracy::thread_name(&name);
                    crate::host::frame_thread();
                    pool.worker_loop();
                })
                .map(|_| ())
        })
    }

    fn worker_loop(&self) {
        loop {
            let item = {
                let mut q = self.queue.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                loop {
                    if let Some(item) = q.pop_front() {
                        break item;
                    }
                    q = self.wake.wait(q).unwrap_or_else(std::sync::PoisonError::into_inner);
                }
            };
            let _zone = xiaohu_tracy::zone!("upload_prep: worker job");
            let _guard = FinishGuard(item.sync);
            let began = Instant::now();
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(item.job));
            WORKER_WORK_US.fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
        }
    }

    fn enqueue(&self, jobs: Vec<Job>, sync: Option<Arc<BatchSync>>) {
        let count = jobs.len();
        if count == 0 {
            return;
        }
        {
            let mut q = self.queue.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            for job in jobs {
                q.push_back(QueuedItem {
                    job,
                    sync: sync.clone(),
                });
            }
        }
        if count >= self.workers.load(Ordering::Acquire) {
            self.wake.notify_all();
        } else {
            for _ in 0..count {
                self.wake.notify_one();
            }
        }
    }
}

fn pool() -> Option<&'static Pool> {
    static POOL: OnceLock<Option<&'static Pool>> = OnceLock::new();
    *POOL.get_or_init(|| {
        let logical = xiaohu_core::sim_pc::logical_processors(8);
        let count = worker_count_for(logical, xiaohu_core::threads::hybrid_fast_cores());
        Pool::new(count)
    })
}

fn run_inline(jobs: Vec<Job>) {
    for job in jobs {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
    }
}

/// Handle to an in-flight off-thread upload-prep batch. Calling [`wait`] joins
/// the batch without executing any job on the submitting thread; dropping the
/// handle also waits so background jobs never outlive their caller's scope.
#[must_use]
pub(crate) struct PrepHandle {
    sync: Option<Arc<BatchSync>>,
}

impl PrepHandle {
    pub(crate) fn wait(mut self) {
        self.wait_inner();
    }

    fn wait_inner(&mut self) {
        let Some(sync) = self.sync.take() else {
            return;
        };
        let (zero_wait, wait_us) = sync.wait();
        TOTAL_JOINS.fetch_add(1, Ordering::Relaxed);
        if zero_wait {
            ZERO_WAIT_JOINS.fetch_add(1, Ordering::Relaxed);
        } else if wait_us > 0 {
            SUBMIT_WAIT_US.fetch_add(wait_us, Ordering::Relaxed);
        }
    }
}

impl Drop for PrepHandle {
    fn drop(&mut self) {
        self.wait_inner();
    }
}

static TEX_EARLY_KICKED: AtomicU64 = AtomicU64::new(0);
static TEX_DRAIN_OFFLOADED: AtomicU64 = AtomicU64::new(0);
static REFRESH_BATCHES: AtomicU64 = AtomicU64::new(0);
static REFRESH_JOBS: AtomicU64 = AtomicU64::new(0);
static SNAPSHOT_BATCHES: AtomicU64 = AtomicU64::new(0);
static SNAPSHOT_JOBS: AtomicU64 = AtomicU64::new(0);
static OPEN_OBJ_JOBS: AtomicU64 = AtomicU64::new(0);
static WORKER_WORK_US: AtomicU64 = AtomicU64::new(0);
static SUBMIT_WAIT_US: AtomicU64 = AtomicU64::new(0);
static ZERO_WAIT_JOINS: AtomicU64 = AtomicU64::new(0);
static TOTAL_JOINS: AtomicU64 = AtomicU64::new(0);

fn count_dispatch(kind: Kind, jobs: usize) {
    let n = jobs as u64;
    match kind {
        Kind::TexEarlyKick => {
            TEX_EARLY_KICKED.fetch_add(n, Ordering::Relaxed);
        }
        Kind::TexDrain => {
            TEX_DRAIN_OFFLOADED.fetch_add(n, Ordering::Relaxed);
        }
        Kind::BufferRefresh => {
            REFRESH_BATCHES.fetch_add(1, Ordering::Relaxed);
            REFRESH_JOBS.fetch_add(n, Ordering::Relaxed);
        }
        Kind::ShadowSnapshot => {
            SNAPSHOT_BATCHES.fetch_add(1, Ordering::Relaxed);
            SNAPSHOT_JOBS.fetch_add(n, Ordering::Relaxed);
        }
        Kind::OpenObject => {
            OPEN_OBJ_JOBS.fetch_add(n, Ordering::Relaxed);
        }
    }
}

/// Dispatches `jobs` fire-and-forget onto `xiaohu-upload-prep-*` workers (for
/// early texture read/detile kicks ahead of `texture_send`).
pub(crate) fn kick(kind: Kind, jobs: Vec<Job>) {
    if jobs.is_empty() {
        return;
    }
    count_dispatch(kind, jobs.len());
    if let Some(pool) = pool() {
        pool.enqueue(jobs, None);
    } else {
        run_inline(jobs);
    }
}

/// Dispatches `jobs` asynchronously onto `xiaohu-upload-prep-*` workers and
/// returns a [`PrepHandle`] to join after overlapped submit-thread work.
pub(crate) fn spawn_batch(kind: Kind, jobs: Vec<Job>) -> Option<PrepHandle> {
    if jobs.is_empty() {
        return None;
    }
    count_dispatch(kind, jobs.len());
    let Some(pool) = pool() else {
        run_inline(jobs);
        return None;
    };
    let sync = BatchSync::new(jobs.len());
    pool.enqueue(jobs, Some(sync.clone()));
    Some(PrepHandle { sync: Some(sync) })
}

/// Dispatches `jobs` onto `xiaohu-upload-prep-*` workers and waits cleanly on
/// the calling thread without running any job on the submitting thread.
pub(crate) fn run_blocking(kind: Kind, jobs: Vec<Job>) {
    if let Some(handle) = spawn_batch(kind, jobs) {
        handle.wait();
    }
}

/// Emits the once-per-run `INFO` proof line (after at least one off-thread
/// upload-prep job has run). No-op when `XIAOHU_UPLOAD_PREP_OFFTHREAD` is off.
pub(crate) fn status_line() {
    if !enabled() {
        return;
    }
    let tex_early = TEX_EARLY_KICKED.load(Ordering::Relaxed);
    let tex_drain = TEX_DRAIN_OFFLOADED.load(Ordering::Relaxed);
    let refresh_batches = REFRESH_BATCHES.load(Ordering::Relaxed);
    let refresh_jobs = REFRESH_JOBS.load(Ordering::Relaxed);
    let snap_batches = SNAPSHOT_BATCHES.load(Ordering::Relaxed);
    let snap_jobs = SNAPSHOT_JOBS.load(Ordering::Relaxed);
    let open_obj = OPEN_OBJ_JOBS.load(Ordering::Relaxed);
    let total_jobs = tex_early + tex_drain + refresh_jobs + snap_jobs + open_obj;
    if total_jobs == 0 {
        return;
    }
    static PROOF_ONCE: Once = Once::new();
    PROOF_ONCE.call_once(|| {
        let worker_us = WORKER_WORK_US.load(Ordering::Relaxed);
        let wait_us = SUBMIT_WAIT_US.load(Ordering::Relaxed);
        let saved_us = worker_us.saturating_sub(wait_us);
        let zero_wait = ZERO_WAIT_JOINS.load(Ordering::Relaxed);
        let joins = TOTAL_JOINS.load(Ordering::Relaxed);
        let workers = pool().map_or(0, |p| p.workers.load(Ordering::Relaxed));
        tracing::info!(
            workers,
            tex_early_kicked = tex_early,
            tex_drain_offloaded = tex_drain,
            refresh_batches,
            refresh_jobs,
            snapshot_batches = snap_batches,
            snapshot_jobs = snap_jobs,
            open_obj_jobs = open_obj,
            worker_work_ms = format_args!("{:.2}", worker_us as f64 / 1_000.0),
            submit_wait_ms = format_args!("{:.2}", wait_us as f64 / 1_000.0),
            submit_saved_ms = format_args!("{:.2}", saved_us as f64 / 1_000.0),
            zero_wait_joins = zero_wait,
            total_joins = joins,
            "upload_prep: off-submit-thread upload preparation active (XIAOHU_UPLOAD_PREP_OFFTHREAD)"
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::thread::ThreadId;

    #[test]
    fn worker_count_scales_and_respects_hybrid_pcores() {
        assert_eq!(worker_count_for(4, None), 2);
        assert_eq!(worker_count_for(8, None), 2);
        assert_eq!(worker_count_for(12, None), 3);
        assert_eq!(worker_count_for(16, None), 4);
        assert_eq!(worker_count_for(32, None), 4);
        assert_eq!(worker_count_for(16, Some(2)), 1);
        assert_eq!(worker_count_for(16, Some(4)), 3);
        assert_eq!(worker_count_for(24, Some(8)), 4);
    }

    #[test]
    fn jobs_run_strictly_off_submitting_thread_and_overlap() {
        let submit_tid: ThreadId = std::thread::current().id();
        let ran_count = Arc::new(AtomicUsize::new(0));
        let ran_on_submit = Arc::new(AtomicBool::new(false));
        let mut jobs: Vec<Job> = Vec::new();
        for _ in 0..8 {
            let ran_count = ran_count.clone();
            let ran_on_submit = ran_on_submit.clone();
            jobs.push(Box::new(move || {
                if std::thread::current().id() == submit_tid {
                    ran_on_submit.store(true, Ordering::Relaxed);
                }
                ran_count.fetch_add(1, Ordering::Relaxed);
            }));
        }
        let handle = spawn_batch(Kind::ShadowSnapshot, jobs).expect("non-empty batch");
        handle.wait();
        assert_eq!(ran_count.load(Ordering::Relaxed), 8);
        assert!(!ran_on_submit.load(Ordering::Relaxed), "upload prep job must never run on submitting thread");
    }

    #[test]
    fn dropping_handle_waits_and_panicking_job_never_deadlocks() {
        let done = Arc::new(AtomicBool::new(false));
        let done_c = done.clone();
        let jobs: Vec<Job> = vec![
            Box::new(|| panic!("simulated upload prep panic")),
            Box::new(move || {
                done_c.store(true, Ordering::Release);
            }),
        ];
        {
            let _handle = spawn_batch(Kind::BufferRefresh, jobs).expect("non-empty batch");
        }
        assert!(done.load(Ordering::Acquire));
    }

    #[test]
    fn zero_worker_pool_returns_none_instead_of_hanging() {
        let none = Pool::try_new_with(2, |_i, _pool| {
            Err(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "simulated thread spawn failure",
            ))
        });
        assert!(none.is_none());

        let ran = Arc::new(AtomicUsize::new(0));
        let ran_c = Arc::clone(&ran);
        run_inline(vec![
            Box::new(|| panic!("simulated inline panic")),
            Box::new(move || {
                ran_c.fetch_add(1, Ordering::Relaxed);
            }),
        ]);
        assert_eq!(ran.load(Ordering::Relaxed), 1);
    }
}
