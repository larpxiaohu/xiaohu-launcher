//! Bounded and unbounded MPMC worker pools for off-submit preparation work.
//!
//! A pool has one lead worker and any number of helpers. A push wakes the lead
//! while it sleeps, so small bursts keep landing on one thread whose caches and
//! clock are still warm; helpers join only once more items wait than the workers
//! already awake are meant to take on their own (the queue's `backlog`).

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, OnceLock};

/// Which of a pool's workers a thread is, and so which wake-up it sleeps on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Seat {
    /// The one worker every push wakes first.
    Lead,
    /// Any other worker, woken for a backlog.
    Helper,
}

/// A lock over the queue's state with one wake-up per [`Seat`].
trait Monitor {
    type State;

    /// Runs `act` on the state under the lock.
    fn with<R>(&self, act: impl FnOnce(&mut Self::State) -> R) -> R;

    /// Runs `step` under the lock until it gives a value, sleeping on `seat`'s
    /// wake-up between two runs. A sleep may end with no wake-up sent.
    fn wait_for<R>(&self, seat: Seat, step: impl FnMut(&mut Self::State) -> Option<R>) -> R;

    /// Ends the sleep of one worker of `seat`.
    fn wake_one(&self, seat: Seat);

    /// Ends every worker's sleep.
    #[cfg(test)]
    fn wake_all(&self);
}

/// The [`Monitor`] pools run on.
struct Seats<S> {
    state: Mutex<S>,
    lead: Condvar,
    helpers: Condvar,
}

impl<S> Seats<S> {
    fn new(state: S) -> Self {
        Self {
            state: Mutex::new(state),
            lead: Condvar::new(),
            helpers: Condvar::new(),
        }
    }

    fn wake_up(&self, seat: Seat) -> &Condvar {
        match seat {
            Seat::Lead => &self.lead,
            Seat::Helper => &self.helpers,
        }
    }
}

impl<S> Monitor for Seats<S> {
    type State = S;

    fn with<R>(&self, act: impl FnOnce(&mut S) -> R) -> R {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        act(&mut state)
    }

    fn wait_for<R>(&self, seat: Seat, mut step: impl FnMut(&mut S) -> Option<R>) -> R {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(value) = step(&mut state) {
                return value;
            }
            state = self
                .wake_up(seat)
                .wait(state)
                .unwrap_or_else(|e| e.into_inner());
        }
    }

    fn wake_one(&self, seat: Seat) {
        self.wake_up(seat).notify_one();
    }

    #[cfg(test)]
    fn wake_all(&self) {
        self.lead.notify_all();
        self.helpers.notify_all();
    }
}

/// What a push did.
#[derive(Debug, PartialEq, Eq)]
enum Admitted {
    /// The queue is closed or at capacity: the item is not in it.
    Refused,
    /// The item waits, and the sleeper claimed for it is to be woken (none:
    /// the workers awake take it).
    Queued(Option<Seat>),
}

/// The queue's items and who sleeps, all under one lock.
///
/// A worker counts itself asleep before it lets the lock go. A push that finds
/// it so claims it there (a sleeper less, one more `active`) and only then sends
/// the wake-up, so a second push never counts on the same sleeper, and a sleep
/// that ends on its own takes no claim and goes on.
struct QueueState<T> {
    items: VecDeque<T>,
    closed: bool,
    /// The most items held; none: no limit.
    cap: Option<usize>,
    /// The items each active worker is left with before a helper is woken.
    backlog: usize,
    /// Workers started that do not sleep, those claimed and not up yet included.
    active: usize,
    /// The lead sleeps and no push has claimed it.
    lead_asleep: bool,
    /// Helpers that sleep and are not claimed.
    helpers_asleep: usize,
    /// Helpers claimed that have not got up yet.
    helpers_claimed: usize,
}

impl<T> QueueState<T> {
    fn new(cap: Option<usize>, backlog: usize) -> Self {
        Self {
            items: VecDeque::new(),
            closed: false,
            cap,
            backlog,
            active: 0,
            lead_asleep: false,
            helpers_asleep: 0,
            helpers_claimed: 0,
        }
    }

    /// Queues `item` unless the queue is closed or at capacity.
    fn admit(&mut self, item: T) -> Admitted {
        if self.closed || self.cap.is_some_and(|cap| self.items.len() >= cap) {
            return Admitted::Refused;
        }
        self.items.push_back(item);
        Admitted::Queued(self.claim())
    }

    /// Claims the sleeper the waiting items call for: the lead if it sleeps,
    /// else a helper once they are more than the active workers' backlog.
    fn claim(&mut self) -> Option<Seat> {
        if self.lead_asleep {
            self.lead_asleep = false;
            self.active += 1;
            return Some(Seat::Lead);
        }
        if self.helpers_asleep > 0 && self.items.len() > self.backlog.saturating_mul(self.active) {
            self.helpers_asleep -= 1;
            self.helpers_claimed += 1;
            self.active += 1;
            return Some(Seat::Helper);
        }
        None
    }

    /// The worker in `seat` sleeps from here on.
    fn lie_down(&mut self, seat: Seat) {
        self.active -= 1;
        match seat {
            Seat::Lead => self.lead_asleep = true,
            Seat::Helper => self.helpers_asleep += 1,
        }
    }

    /// Whether the worker in `seat`, whose sleep ended, is up: it takes a claim
    /// made for its seat, or the queue closed. Else it sleeps on, still counted
    /// asleep.
    fn rise(&mut self, seat: Seat) -> bool {
        match seat {
            Seat::Lead => {
                if !self.lead_asleep {
                    return true;
                }
                if self.closed {
                    self.lead_asleep = false;
                    self.active += 1;
                }
            }
            Seat::Helper => {
                if self.helpers_claimed > 0 {
                    self.helpers_claimed -= 1;
                    return true;
                }
                if self.closed {
                    self.helpers_asleep -= 1;
                    self.active += 1;
                }
            }
        }
        self.closed
    }
}

/// Puts `item` on the queue of `monitor` and wakes the sleeper claimed for it,
/// with the lock let go. False if the queue refused it.
fn enqueue<T, M: Monitor<State = QueueState<T>>>(monitor: &M, item: T) -> bool {
    match monitor.with(|queue| queue.admit(item)) {
        Admitted::Refused => false,
        Admitted::Queued(wake) => {
            if let Some(seat) = wake {
                monitor.wake_one(seat);
            }
            true
        }
    }
}

/// The next item for the worker in `seat`, which sleeps while there is none;
/// `None` once the queue is closed and drained.
fn dequeue<T, M: Monitor<State = QueueState<T>>>(monitor: &M, seat: Seat) -> Option<T> {
    let mut slept = false;
    monitor.wait_for(seat, |queue| {
        if slept && !queue.rise(seat) {
            return None;
        }
        if let Some(item) = queue.items.pop_front() {
            return Some(Some(item));
        }
        if queue.closed {
            return Some(None);
        }
        queue.lie_down(seat);
        slept = true;
        None
    })
}

/// Closes the queue of `monitor` and wakes every worker.
#[cfg(test)]
fn close<T, M: Monitor<State = QueueState<T>>>(monitor: &M) {
    monitor.with(|queue| queue.closed = true);
    monitor.wake_all();
}

/// Shared MPMC queue of a worker pool ([`spawn_pool`]).
///
/// The mutex is only held to push or pop a single item and never across worker
/// callbacks or GPU/OS calls.
pub(crate) struct WorkQueue<T> {
    seats: Seats<QueueState<T>>,
}

impl<T> WorkQueue<T> {
    /// Creates an empty queue with an optional capacity ceiling, whose helpers
    /// are woken once more than `backlog` items wait per worker awake (0: for
    /// every item pushed while one sleeps).
    fn new(cap: Option<usize>, backlog: usize) -> Arc<Self> {
        Arc::new(Self {
            seats: Seats::new(QueueState::new(cap, backlog)),
        })
    }

    /// Pushes `item` unless the queue is closed or at capacity.
    pub(crate) fn push(&self, item: T) -> bool {
        enqueue(&self.seats, item)
    }

    /// Takes `seat` for the calling thread until the worker is dropped. One
    /// thread at a time has [`Seat::Lead`].
    fn worker(&self, seat: Seat) -> Worker<'_, T> {
        self.seats.with(|queue| queue.active += 1);
        Worker { queue: self, seat }
    }

    /// Marks the queue closed and wakes all waiting workers so they exit once
    /// remaining items have drained.
    #[cfg(test)]
    fn close(&self) {
        close(&self.seats);
    }
}

/// A thread that serves a [`WorkQueue`]. Dropped, it counts as active no more,
/// also where its work unwinds: the helpers then wake for what it leaves.
struct Worker<'a, T> {
    queue: &'a WorkQueue<T>,
    seat: Seat,
}

impl<T> Worker<'_, T> {
    /// Waits for and pops the next queued item, returning `None` once closed
    /// and drained.
    fn take(&self) -> Option<T> {
        dequeue(&self.queue.seats, self.seat)
    }
}

impl<T> Drop for Worker<'_, T> {
    fn drop(&mut self) {
        let wake = self.queue.seats.with(|queue| {
            queue.active -= 1;
            if !queue.items.is_empty() { queue.claim() } else { None }
        });
        if let Some(seat) = wake {
            self.queue.seats.wake_one(seat);
        }
    }
}

/// Logical CPU threshold at or below which opt-in low-CPU streaming pool capping
/// (`XIAOHU_LOW_CPU_POOL_CAP=1`) applies to avoid oversubscribing `<= 8C/16T` hosts.
const LOW_CPU_THRESHOLD: usize = 16;
/// Maximum workers per streaming pool on `<= LOW_CPU_THRESHOLD` logical CPUs
/// when `XIAOHU_LOW_CPU_POOL_CAP=1` is enabled.
const LOW_CPU_MAX_WORKERS: usize = 2;

fn low_cpu_pool_cap_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::switch::opt_in("XIAOHU_LOW_CPU_POOL_CAP")
            || xiaohu_core::switch::opt_in("VICTORY_LOW_CPU_POOL_CAP")
    })
}

fn pool_workers_with(parallelism: usize, max_workers: usize, low_cpu_cap: bool) -> usize {
    let cap = if low_cpu_cap && parallelism <= LOW_CPU_THRESHOLD {
        max_workers.min(LOW_CPU_MAX_WORKERS)
    } else {
        max_workers
    };
    (parallelism / 4).clamp(1, cap.max(1))
}

/// Scales pool worker count conservatively by logical CPUs (`parallelism / 4`),
/// clamped to `1..=max_workers.max(1)` (`1` for `< 8` CPUs, `2` for `8..11`,
/// `3` for `12..15`, and `4` for `>= 16` when `max_workers >= 4`). When
/// `XIAOHU_LOW_CPU_POOL_CAP=1`, caps streaming pools at `2` on `<= 16` CPUs;
/// so does `XIAOHU_FEW_CORES_READERS=1` where the game may use 12 or fewer.
pub(crate) fn pool_workers(parallelism: usize, max_workers: usize) -> usize {
    let few = xiaohu_core::few_cores::few(xiaohu_core::few_cores::Group::Readers);
    pool_workers_with(parallelism, max_for(few, max_workers), low_cpu_pool_cap_enabled())
}

/// `max_workers`, or [`LOW_CPU_MAX_WORKERS`] where the game may use few
/// processors (`few`), however many the PC has.
fn max_for(few: Option<usize>, max_workers: usize) -> usize {
    if few.is_some() { max_workers.min(LOW_CPU_MAX_WORKERS) } else { max_workers }
}

/// Logical CPU count reported by the runtime (falls back to 1).
pub(crate) fn available_parallelism() -> usize {
    xiaohu_core::sim_pc::logical_processors(1)
}

/// Lowers the calling background worker thread to `THREAD_PRIORITY_BELOW_NORMAL`
/// so texture detiling and mip pre-creation never starve frame/submit threads on
/// small processors (such as 4-thread CPUs).
pub(crate) fn set_below_normal_priority() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
        };
        // SAFETY: `GetCurrentThread()` returns a valid pseudo-handle for the
        // calling thread; lowering priority is non-fatal if refused.
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
        }
    }
}

/// Spawns `count` worker threads draining a shared [`WorkQueue<T>`]: the first
/// is its lead, the others its helpers, woken once more than `backlog` items
/// wait per worker awake (0: for every item pushed while one sleeps).
/// Returns `None` if the lead cannot be spawned. If helpers cannot be, the live
/// workers continue serving the queue.
pub(crate) fn spawn_pool<T: Send + 'static>(
    prefix: &str,
    count: usize,
    cap: Option<usize>,
    backlog: usize,
    on_start: impl Fn(&str) + Send + Sync + 'static,
    work: impl Fn(T) + Send + Sync + 'static,
) -> Option<Arc<WorkQueue<T>>> {
    spawn_pool_with(prefix, count, cap, backlog, on_start, work, |name, body| {
        std::thread::Builder::new()
            .name(name)
            .spawn(body)
            .map(|_| ())
    })
}

fn spawn_pool_with<T: Send + 'static>(
    prefix: &str,
    count: usize,
    cap: Option<usize>,
    backlog: usize,
    on_start: impl Fn(&str) + Send + Sync + 'static,
    work: impl Fn(T) + Send + Sync + 'static,
    mut spawn: impl FnMut(String, Box<dyn FnOnce() + Send>) -> std::io::Result<()>,
) -> Option<Arc<WorkQueue<T>>> {
    let count = count.max(1);
    let queue = WorkQueue::new(cap, backlog);
    let on_start = Arc::new(on_start);
    let work = Arc::new(work);
    let warn_partial = OnceLock::new();
    let mut started = 0usize;
    for i in 0..count {
        let name = if count == 1 {
            prefix.to_owned()
        } else {
            format!("{prefix}-{i}")
        };
        // (With no first worker there is no pool, so a pool has its lead.)
        let seat = if i == 0 { Seat::Lead } else { Seat::Helper };
        let worker_name = name.clone();
        let q = Arc::clone(&queue);
        let on_start = Arc::clone(&on_start);
        let work = Arc::clone(&work);
        let body: Box<dyn FnOnce() + Send> = Box::new(move || {
            on_start(&worker_name);
            let worker = q.worker(seat);
            while let Some(item) = worker.take() {
                work(item);
            }
        });
        match spawn(name, body) {
            Ok(()) => started += 1,
            Err(e) if started > 0 => {
                warn_partial.get_or_init(|| {
                    tracing::warn!(
                        "{prefix}: worker {i} failed to spawn, continuing with {started}: {e}"
                    );
                });
            }
            Err(e) => {
                tracing::warn!("{prefix}: no worker thread spawned, caller handles work: {e}");
                return None;
            }
        }
    }
    Some(queue)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use super::*;

    #[test]
    fn pool_workers_scales_conservatively_across_cpu_counts() {
        for (cpus, cap, want) in [
            (1, 4, 1),
            (4, 4, 1),
            (7, 4, 1),
            (8, 4, 2),
            (11, 4, 2),
            (12, 4, 3),
            (15, 4, 3),
            (16, 4, 4),
            (24, 4, 4),
            (32, 4, 4),
            (32, 3, 3),
            (24, 3, 3),
            (16, 3, 3),
            (12, 3, 3),
            (8, 3, 2),
            (4, 3, 1),
            (0, 3, 1),
            (16, 0, 1),
        ] {
            assert_eq!(pool_workers(cpus, cap), want, "cpus={cpus} cap={cap}");
        }
    }

    /// A queue whose lead and `helpers` helpers have started: the helpers
    /// sleep, and the lead too if `lead_asleep`.
    fn started(backlog: usize, helpers: usize, lead_asleep: bool) -> QueueState<u32> {
        let mut queue = QueueState::new(None, backlog);
        queue.active = 1 + helpers;
        for _ in 0..helpers {
            queue.lie_down(Seat::Helper);
        }
        if lead_asleep {
            queue.lie_down(Seat::Lead);
        }
        queue
    }

    #[test]
    fn small_pushes_wake_the_lead_and_never_a_helper() {
        let mut queue = started(16, 3, true);
        // One item at a time: the lead every time.
        for i in 0..100 {
            assert_eq!(queue.admit(i), Admitted::Queued(Some(Seat::Lead)), "push {i}");
            assert!(queue.rise(Seat::Lead));
            assert_eq!(queue.items.pop_front(), Some(i));
            queue.lie_down(Seat::Lead);
        }
        // A burst of the whole backlog: the lead once, then nobody.
        assert_eq!(queue.admit(0), Admitted::Queued(Some(Seat::Lead)));
        for i in 1..16 {
            assert_eq!(queue.admit(i), Admitted::Queued(None), "item {i} of a burst");
        }
        assert_eq!((queue.helpers_asleep, queue.helpers_claimed), (3, 0));
    }

    #[test]
    fn a_helper_is_woken_past_the_backlog_of_the_workers_awake() {
        let mut queue = started(16, 3, false);
        for i in 1..=16 {
            assert_eq!(queue.admit(i), Admitted::Queued(None), "item {i}");
        }
        assert_eq!(queue.admit(17), Admitted::Queued(Some(Seat::Helper)));
        // Two workers are active now, the claimed helper counted before it is
        // up: the next one waits for twice the backlog.
        for i in 18..=32 {
            assert_eq!(queue.admit(i), Admitted::Queued(None), "item {i}");
        }
        assert_eq!(queue.admit(33), Admitted::Queued(Some(Seat::Helper)));
        assert_eq!((queue.helpers_asleep, queue.helpers_claimed), (1, 2));
    }

    #[test]
    fn with_no_backlog_every_push_wakes_a_worker_that_sleeps() {
        let mut busy = started(0, 2, false);
        assert_eq!(busy.admit(1), Admitted::Queued(Some(Seat::Helper)));
        assert_eq!(busy.admit(2), Admitted::Queued(Some(Seat::Helper)));
        assert_eq!(busy.admit(3), Admitted::Queued(None));

        let mut idle = started(0, 2, true);
        assert_eq!(idle.admit(1), Admitted::Queued(Some(Seat::Lead)));
        assert_eq!(idle.admit(2), Admitted::Queued(Some(Seat::Helper)));
        assert_eq!(idle.admit(3), Admitted::Queued(Some(Seat::Helper)));
        assert_eq!(idle.admit(4), Admitted::Queued(None));
    }

    #[test]
    fn a_sleep_that_ends_unclaimed_goes_on_and_a_claim_lets_one_worker_up() {
        let mut queue = started(0, 2, true);
        assert!(!queue.rise(Seat::Lead));
        assert!(!queue.rise(Seat::Helper));
        assert_eq!((queue.active, queue.helpers_asleep), (0, 2));

        assert_eq!(queue.admit(1), Admitted::Queued(Some(Seat::Lead)));
        assert!(!queue.rise(Seat::Helper), "the lead's claim is not a helper's");
        assert!(queue.rise(Seat::Lead));
        assert_eq!(queue.admit(2), Admitted::Queued(Some(Seat::Helper)));
        assert!(queue.rise(Seat::Helper));
        assert!(!queue.rise(Seat::Helper), "one claim lets one helper up");
        assert_eq!((queue.active, queue.helpers_asleep, queue.helpers_claimed), (2, 1, 0));

        // Closed, the one left gets up with no claim.
        queue.closed = true;
        assert!(queue.rise(Seat::Helper));
        assert_eq!((queue.active, queue.helpers_asleep, queue.helpers_claimed), (3, 0, 0));
    }

    #[test]
    fn a_worker_that_leaves_is_active_no_more() {
        let q = WorkQueue::<u32>::new(None, 16);
        let active = || q.seats.with(|queue| queue.active);
        let lead = q.worker(Seat::Lead);
        let helper = q.worker(Seat::Helper);
        assert_eq!(active(), 2);
        drop(lead);
        assert_eq!(active(), 1);
        drop(helper);
        assert_eq!(active(), 0);
    }

    #[test]
    fn bounded_queue_rejects_past_cap_and_accepts_after_pop() {
        let q = WorkQueue::new(Some(2), 16);
        let worker = q.worker(Seat::Lead);
        assert!(q.push(10));
        assert!(q.push(20));
        assert!(!q.push(30));
        assert_eq!(worker.take(), Some(10));
        assert!(q.push(30));
        assert!(!q.push(40));
        q.close();
        assert!(!q.push(50));
        assert_eq!(worker.take(), Some(20));
        assert_eq!(worker.take(), Some(30));
        assert_eq!(worker.take(), None);
    }

    #[test]
    fn unbounded_pool_processes_all_items_exactly_once_across_workers() {
        let total = 400usize;
        for backlog in [0, 16] {
            let seen = Arc::new((0..total).map(|_| AtomicUsize::new(0)).collect::<Vec<_>>());
            let starts = Arc::new(AtomicUsize::new(0));
            let seen_w = Arc::clone(&seen);
            let starts_w = Arc::clone(&starts);
            let mut handles = Vec::new();
            let q = spawn_pool_with(
                "test-workers",
                4,
                None,
                backlog,
                move |_| {
                    starts_w.fetch_add(1, Ordering::Relaxed);
                },
                move |idx: usize| {
                    seen_w[idx].fetch_add(1, Ordering::Relaxed);
                },
                |name, body| {
                    let h = std::thread::Builder::new().name(name).spawn(body)?;
                    handles.push(h);
                    Ok(())
                },
            )
            .expect("pool starts");

            for i in 0..total {
                assert!(q.push(i));
            }
            q.close();
            for h in handles {
                h.join().expect("worker joined");
            }
            assert_eq!(starts.load(Ordering::Relaxed), 4, "backlog {backlog}");
            for (i, count) in seen.iter().enumerate() {
                assert_eq!(count.load(Ordering::Relaxed), 1, "item {i}, backlog {backlog}");
            }
        }
    }

    #[test]
    fn an_idle_pool_wakes_its_lead_for_an_item_and_every_worker_to_close() {
        // Far past any scheduling delay: a lost wake-up fails, not hangs.
        const BOUND: Duration = Duration::from_secs(60);
        let (worked_tx, worked) = mpsc::channel();
        let (ended_tx, ended) = mpsc::channel();
        let q = spawn_pool_with(
            "idle",
            4,
            None,
            16,
            |_| {},
            move |item: u32| {
                let name = std::thread::current().name().map(str::to_owned);
                worked_tx.send((item, name)).expect("the test waits");
            },
            |name, body| {
                let ended = ended_tx.clone();
                std::thread::Builder::new()
                    .name(name)
                    .spawn(move || {
                        body();
                        let _ = ended.send(());
                    })
                    .map(|_| ())
            },
        )
        .expect("pool starts");
        let all_asleep = || {
            let until = Instant::now() + BOUND;
            while !q.seats.with(|queue| queue.lead_asleep && queue.helpers_asleep == 3) {
                assert!(Instant::now() < until, "the workers never all slept");
                std::thread::yield_now();
            }
        };
        for item in 0..3 {
            all_asleep();
            assert!(q.push(item));
            let by = worked.recv_timeout(BOUND).expect("the item is worked on");
            assert_eq!(by, (item, Some("idle-0".to_owned())));
        }
        all_asleep();
        q.close();
        for left in (1..=4).rev() {
            ended
                .recv_timeout(BOUND)
                .unwrap_or_else(|_| panic!("{left} workers sleep on after the close"));
        }
    }

    #[test]
    fn spawn_pool_handles_partial_and_total_spawn_failures() {
        let mut names = Vec::new();
        let mut handles = Vec::new();
        let q = spawn_pool_with(
            "partial",
            3,
            Some(8),
            16,
            |_| {},
            |_: usize| {},
            |name, body| {
                names.push(name);
                if names.len() == 2 {
                    return Err(std::io::Error::other("simulated limit"));
                }
                let h = std::thread::spawn(body);
                handles.push(h);
                Ok(())
            },
        )
        .expect("first worker succeeded so pool stays active");
        assert_eq!(names, ["partial-0", "partial-1", "partial-2"]);
        q.close();
        for h in handles {
            h.join().expect("worker joined");
        }

        let none = spawn_pool_with(
            "empty",
            3,
            None,
            0,
            |_| {},
            |_: usize| {},
            |_, _| Err(std::io::Error::other("all failed")),
        );
        assert!(none.is_none());
    }

    #[test]
    fn a_game_held_to_few_processors_of_a_large_pc_has_two_pool_workers() {
        for parallelism in [12, 16, 32] {
            assert_eq!(pool_workers_with(parallelism, max_for(Some(12), 4), false), 2, "{parallelism}");
        }
        assert_eq!(pool_workers_with(6, max_for(Some(6), 4), false), 1);
        assert_eq!([max_for(None, 4), max_for(None, 1), max_for(Some(12), 1)], [4, 1, 1]);
    }

    #[test]
    fn pool_workers_opt_in_low_cpu_cap_limits_sixteen_or_fewer_cpus_to_two() {
        for (cpus, cap, default_want, capped_want) in [
            (0, 3, 1, 1),
            (4, 4, 1, 1),
            (8, 4, 2, 2),
            (12, 4, 3, 2),
            (15, 4, 3, 2),
            (16, 4, 4, 2),
            (16, 3, 3, 2),
            (16, 1, 1, 1),
            (16, 0, 1, 1),
            (17, 4, 4, 4),
            (24, 3, 3, 3),
            (32, 4, 4, 4),
        ] {
            assert_eq!(pool_workers_with(cpus, cap, false), default_want, "default cpus={cpus} cap={cap}");
            assert_eq!(pool_workers_with(cpus, cap, true), capped_want, "capped cpus={cpus} cap={cap}");
        }
    }
}
