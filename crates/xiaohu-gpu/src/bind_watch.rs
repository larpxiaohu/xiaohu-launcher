//! The hitch explainer's line on the host's list calls that may finish work
//! late (`XIAOHU_HITCH_EXPLAIN`): every `SetPipelineState` of a title draw or
//! dispatch, and beside it the root signature, the targets, `DispatchMesh`,
//! `Dispatch`, `ExecuteIndirect` and the plain draws.
//!
//! The first bind of a pipeline is timed elsewhere (`first_mesh_bind_us`,
//! `first_other_bind_us`) and was under 1 ms in frames where a recorder stood
//! in the host's `SetPipelineState` all the same. So this says of the longest
//! bind of a long frame, and of every one of [`LONG`] or more, what was new
//! about it: the pipeline, or only the pair of it with these targets, with
//! this thread, or in this list.
//!
//! A call counts in the frame it ends in; its line has both frames. Nothing
//! is timed or kept with the explainer off.
use std::cell::RefCell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use crate::host::FastSet;

/// A call this long gets a line of its own.
const LONG: Duration = Duration::from_millis(5);
/// How many such lines a second and a run.
const LINES_A_SECOND: u32 = 12;
const LINES_A_RUN: u32 = 400;

/// The timed calls beside `SetPipelineState`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Call {
    Root,
    Targets,
    Mesh,
    Dispatch,
    Indirect,
    Draw,
    /// The bind of a small pipeline of ours between the title's (indirect counts).
    OwnBind,
}

const CALLS: usize = Call::OwnBind as usize + 1;

impl Call {
    const fn name(self) -> &'static str {
        match self {
            Self::Root => "root signature",
            Self::Targets => "targets",
            Self::Mesh => "mesh dispatch",
            Self::Dispatch => "dispatch",
            Self::Indirect => "indirect",
            Self::Draw => "draw",
            Self::OwnBind => "bind of our own",
        }
    }
}

/// What a pipeline carries for the watch.
#[derive(Debug)]
pub(crate) struct Mark {
    made: Instant,
    /// Real binds, with the explainer on.
    binds: AtomicU32,
    /// Whether `bind_scout` knows it.
    pub(crate) scouted: std::sync::atomic::AtomicBool,
}

impl Mark {
    pub(crate) fn new() -> Self {
        Self { made: Instant::now(), binds: AtomicU32::new(0), scouted: std::sync::atomic::AtomicBool::new(false) }
    }
}

/// Count, sum and longest of one kind of call in a frame.
struct Sum {
    n: AtomicU64,
    ns: AtomicU64,
    /// Microseconds of the longest above its thread's id.
    longest: AtomicU64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Took {
    n: u64,
    us: u64,
    longest_us: u64,
    longest_tid: u32,
}

impl Sum {
    const fn new() -> Self {
        Self { n: AtomicU64::new(0), ns: AtomicU64::new(0), longest: AtomicU64::new(0) }
    }

    /// Whether it is the frame's longest so far.
    fn add(&self, took: Duration, tid: u32) -> bool {
        self.n.fetch_add(1, Relaxed);
        self.ns.fetch_add(took.as_nanos() as u64, Relaxed);
        let us = (took.as_micros() as u64).min(u64::from(u32::MAX));
        let packed = (us << 32) | u64::from(tid);
        self.longest.fetch_max(packed, Relaxed) < packed
    }

    fn take(&self) -> Took {
        let longest = self.longest.swap(0, Relaxed);
        Took {
            n: self.n.swap(0, Relaxed),
            us: self.ns.swap(0, Relaxed) / 1000,
            longest_us: longest >> 32,
            longest_tid: longest as u32,
        }
    }
}

static BINDS: Sum = Sum::new();
static OTHERS: [Sum; CALLS] = [const { Sum::new() }; CALLS];

/// What was new about a bind.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct New {
    list: bool,
    thread: bool,
    targets: bool,
}

/// The pairs a thread has bound, by hash.
#[derive(Default)]
struct Seen {
    /// The list last recorded; a thread that comes back to an earlier one
    /// finds its pipelines new again.
    list: u64,
    in_list: FastSet<u64>,
    on_thread: FastSet<u64>,
    /// Pairs of pipeline and targets this thread knows to be in [`TARGETS`].
    with_targets: FastSet<u64>,
}

/// Pairs of pipeline and targets bound on any thread.
static TARGETS: Mutex<Option<FastSet<u64>>> = Mutex::new(None);

/// The sets start again at this many: a run makes a few thousand pipelines,
/// but textures come and go, and with them the targets.
const SEEN_MOST: usize = 1 << 16;

thread_local! {
    static SEEN: RefCell<Seen> = RefCell::new(Seen::default());
}

fn pair(a: u64, b: u64) -> u64 {
    (a ^ b.rotate_left(32).wrapping_mul(0x9E37_79B9_7F4A_7C15)).wrapping_mul(0xD6E8_FEB8_6659_FD93)
}

fn insert(set: &mut FastSet<u64>, key: u64) -> bool {
    if set.len() >= SEEN_MOST {
        set.clear();
    }
    set.insert(key)
}

impl Seen {
    /// `anywhere`: whether the pair of pipeline and targets is new to the run.
    fn bind(&mut self, list: u64, pso: u64, targets: u64, anywhere: impl FnOnce(u64) -> bool) -> New {
        if self.list != list {
            self.list = list;
            self.in_list.clear();
        }
        let with = pair(pso, targets);
        New {
            list: insert(&mut self.in_list, pso),
            thread: insert(&mut self.on_thread, pso),
            targets: insert(&mut self.with_targets, with) && anywhere(with),
        }
    }
}

/// One bind, as the lines tell of it.
#[derive(Clone, Debug)]
struct Bind {
    took: Duration,
    kind: &'static str,
    shaders: std::sync::Arc<str>,
    /// Real binds of the pipeline before this one.
    before: u32,
    age: Duration,
    new: New,
    list_type: &'static str,
    tid: u32,
    from_frame: u64,
}

/// The longest bind of the frame.
static LONGEST: Mutex<Option<Bind>> = Mutex::new(None);

/// At most so many lines a second and a run.
struct Lines {
    second: u64,
    in_second: u32,
    in_run: u32,
    left_out: u32,
}

impl Lines {
    const fn new() -> Self {
        Self { second: 0, in_second: 0, in_run: 0, left_out: 0 }
    }

    /// The number left out before this one, if it gets a line.
    fn says(&mut self, second: u64) -> Option<u32> {
        if self.second != second {
            (self.second, self.in_second) = (second, 0);
        }
        if self.in_second >= LINES_A_SECOND || self.in_run >= LINES_A_RUN {
            self.left_out += 1;
            return None;
        }
        self.in_second += 1;
        self.in_run += 1;
        Some(std::mem::take(&mut self.left_out))
    }
}

fn says() -> Option<u32> {
    static FROM: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    static LINES: Mutex<Lines> = Mutex::new(Lines::new());
    let second = FROM.get_or_init(Instant::now).elapsed().as_secs();
    LINES.lock().unwrap_or_else(|e| e.into_inner()).says(second)
}

fn tid() -> u32 {
    // SAFETY: the calling thread's own id.
    unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }
}

/// Runs `set`, the host's `SetPipelineState`, and times it with the explainer
/// on. `list`: the list's number since its reset; `targets`: a key of the
/// render targets set before it.
#[inline]
pub(crate) fn bind<R>(
    p: &crate::pipeline::host::HostPipeline,
    pso: usize,
    list: u64,
    targets: u64,
    compute_list: bool,
    set: impl FnOnce() -> R,
) -> R {
    if !crate::hitch::enabled() {
        return set();
    }
    let new = SEEN.with_borrow_mut(|seen| {
        seen.bind(list, pso as u64, if p.compute { 0 } else { targets }, |key| {
            let mut all = TARGETS.lock().unwrap_or_else(|e| e.into_inner());
            insert(all.get_or_insert_default(), key)
        })
    });
    let before = p.watch.binds.fetch_add(1, Relaxed);
    let from_frame = crate::frame::current();
    let began = Instant::now();
    let out = set();
    let took = began.elapsed();
    let tid = tid();
    let longest = BINDS.add(took, tid);
    let long = took >= LONG;
    // The many short ones of a frame are not worth a copy of the name.
    if long || (longest && took >= Duration::from_micros(200)) {
        let kind = match (p.compute, p.mesh) {
            (true, _) => "compute",
            (_, true) => "mesh",
            _ => "vertex",
        };
        let bind = Bind {
            took,
            kind,
            shaders: std::sync::Arc::clone(&p.name),
            before,
            age: began.saturating_duration_since(p.watch.made),
            new,
            list_type: if compute_list { "compute" } else { "direct" },
            tid,
            from_frame,
        };
        if long && let Some(left_out) = says() {
            tracing::info!(
                ms = format_args!("{:.1}", bind.took.as_secs_f64() * 1e3),
                kind = bind.kind,
                shaders = %bind.shaders,
                binds_before = bind.before,
                made_s_ago = format_args!("{:.1}", bind.age.as_secs_f64()),
                new_in_list = bind.new.list,
                new_with_targets = bind.new.targets,
                new_on_thread = bind.new.thread,
                list = bind.list_type,
                tid = bind.tid,
                from_frame = bind.from_frame,
                frame = crate::frame::current(),
                left_out,
                "hitch explainer: a pipeline bind took long"
            );
        }
        let mut slot = LONGEST.lock().unwrap_or_else(|e| e.into_inner());
        if slot.as_ref().is_none_or(|b| b.took < took) {
            *slot = Some(bind);
        }
    }
    out
}

/// Runs `run`, one of the host's calls beside the binds, and times it with
/// the explainer on.
#[inline]
pub(crate) fn time<R>(call: Call, run: impl FnOnce() -> R) -> R {
    if !crate::hitch::enabled() {
        return run();
    }
    let from_frame = crate::frame::current();
    let began = Instant::now();
    let out = run();
    let took = began.elapsed();
    let tid = tid();
    OTHERS[call as usize].add(took, tid);
    if took >= LONG && let Some(left_out) = says() {
        tracing::info!(
            what = call.name(),
            ms = format_args!("{:.1}", took.as_secs_f64() * 1e3),
            tid,
            from_frame,
            frame = crate::frame::current(),
            left_out,
            "hitch explainer: a list call took long"
        );
    }
    out
}

/// At the title's present: a line if the frame was a long one.
pub(crate) fn present(frame: u64, hitch: Option<Duration>) {
    if !crate::hitch::enabled() {
        return;
    }
    let binds = BINDS.take();
    let others = OTHERS.each_ref().map(Sum::take);
    let longest = LONGEST.lock().unwrap_or_else(|e| e.into_inner()).take();
    let Some(elapsed) = hitch else {
        return;
    };
    let of = |call: Call| {
        let t = others[call as usize];
        format!("{}/{}us/{}us", t.n, t.us, t.longest_us)
    };
    tracing::info!(
        frame,
        frame_us = elapsed.as_micros() as u64,
        binds = binds.n,
        binds_us = binds.us,
        longest_us = binds.longest_us,
        longest_tid = binds.longest_tid,
        root = %of(Call::Root),
        targets = %of(Call::Targets),
        mesh = %of(Call::Mesh),
        dispatch = %of(Call::Dispatch),
        indirect = %of(Call::Indirect),
        draw = %of(Call::Draw),
        own_bind = %of(Call::OwnBind),
        "hitch explainer binds: the host's list calls, others as count/sum/longest"
    );
    if let Some(b) = longest {
        tracing::info!(
            frame,
            us = b.took.as_micros() as u64,
            kind = b.kind,
            shaders = %b.shaders,
            binds_before = b.before,
            made_s_ago = format_args!("{:.1}", b.age.as_secs_f64()),
            new_in_list = b.new.list,
            new_with_targets = b.new.targets,
            new_on_thread = b.new.thread,
            list = b.list_type,
            tid = b.tid,
            from_frame = b.from_frame,
            "hitch explainer binds: the longest pipeline bind"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bind_watch_says_what_was_new_about_a_bind() {
        let mut all = FastSet::<u64>::default();
        let (mut a, mut b) = (Seen::default(), Seen::default());
        let new = |list, thread, targets| New { list, thread, targets };
        assert_eq!(a.bind(1, 7, 100, |k| all.insert(k)), new(true, true, true));
        assert_eq!(a.bind(1, 7, 100, |k| all.insert(k)), new(false, false, false));
        // Other targets, the same list and thread.
        assert_eq!(a.bind(1, 7, 200, |k| all.insert(k)), new(false, false, true));
        // The next list.
        assert_eq!(a.bind(2, 7, 200, |k| all.insert(k)), new(true, false, false));
        // Another thread with targets the first one had.
        assert_eq!(b.bind(3, 7, 100, |k| all.insert(k)), new(true, true, false));
        assert_eq!(b.bind(3, 8, 100, |k| all.insert(k)), new(true, true, true));
    }

    #[test]
    fn bind_watch_adds_a_frame_up_and_starts_again() {
        let sum = Sum::new();
        assert!(sum.add(Duration::from_micros(300), 4));
        assert!(!sum.add(Duration::from_micros(100), 5));
        assert!(sum.add(Duration::from_micros(700), 6));
        assert_eq!(sum.take(), Took { n: 3, us: 1_100, longest_us: 700, longest_tid: 6 });
        assert_eq!(sum.take(), Took::default());
    }

    #[test]
    fn bind_watch_lines_are_limited_a_second_and_a_run() {
        let mut lines = Lines::new();
        for _ in 0..LINES_A_SECOND {
            assert_eq!(lines.says(1), Some(0));
        }
        assert_eq!(lines.says(1), None);
        assert_eq!(lines.says(1), None);
        assert_eq!(lines.says(2), Some(2));
        let said = (3..2_000).filter(|&s| lines.says(s).is_some()).count() as u32;
        assert_eq!(said, LINES_A_RUN - LINES_A_SECOND - 1);
    }
}
