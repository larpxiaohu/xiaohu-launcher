//! More per-hitch attribution for `XIAOHU_HITCH_EXPLAIN` (log only): what the
//! host-kind sums in [`crate::hitch`] cannot see.
//!
//! For each title present interval over the cutoff:
//! - the card: how long nothing of ours was queued on either host queue in
//!   the interval (the card's clock, `host.rs` `CARD_CLOCK_US`), so the card's
//!   busy share of that very frame;
//! - the title's threads: processor time in the interval of its update
//!   thread (the in-game tick), its render thread (the frame-token post), its
//!   submit/present thread, and of the whole process (`QueryThreadCycleTime`,
//!   `QueryProcessCycleTime`, cycles turned to microseconds at the measured
//!   time-stamp counter rate);
//! - the display: presents the swap chain showed, refreshes that passed, and
//!   the longest gap between two shown presents, by DXGI's frame statistics;
//! - the card's memory against its budget at the hitch;
//! - flags, written once the frame is 100 ms old: an audio endpoint opened or
//!   a title thread waited for (or made) a pipeline within 100 ms of the frame.
//!
//! Off (the default) every entry point is one relaxed atomic load.
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::slowtrace::Total;

/// How far around a hitch frame a nearby event counts.
const NEAR: Duration = Duration::from_millis(100);
/// Events this close together are kept as one stretch.
const MERGE: Duration = Duration::from_millis(5);
/// Stretches kept per event kind.
const RING: usize = 32;
/// Hitch frames waiting for their flags line.
const PENDING: usize = 32;

/// The title threads whose processor time a hitch line gives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    /// The in-game tick (`reflex::tick_begin`).
    Update,
    /// The frame-token post (`reflex::frame_posted`).
    Render,
    /// The title's present (`queue.rs` `present`).
    Submit,
}

const ROLES: usize = Role::Submit as usize + 1;

/// Events whose nearness to a hitch frame is flagged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Event {
    /// A WASAPI endpoint opened (`wasapi.rs`), the title re-creating its stream.
    AudioOpen,
    /// A title thread waited for a pipeline or made one itself.
    PipelineWait,
}

const EVENTS: usize = Event::PipelineWait as usize + 1;

static TID: [AtomicU32; ROLES] = [const { AtomicU32::new(0) }; ROLES];
static HANDLE: [AtomicUsize; ROLES] = [const { AtomicUsize::new(0) }; ROLES];
/// Bumped whenever [`register`] updates a title thread role so per-thread
/// caches in [`crate::hitch_waits`] stay exact with one relaxed/acquire load.
static ROLE_EPOCH: AtomicU32 = AtomicU32::new(1);
/// Time-stamp counter and clock at start, for the counter's rate.
static TSC0: OnceLock<(Instant, u64)> = OnceLock::new();

#[inline]
fn on() -> bool {
    crate::hitch::enabled()
}

/// [`tsc_rate_at`] measures from here on (the first call counts).
pub(crate) fn counter_starts() {
    let _ = TSC0.get_or_init(|| (Instant::now(), tsc()));
}

/// Called once from [`crate::hitch::init`] when the explainer is on.
pub(crate) fn init() {
    counter_starts();
    tracing::info!(
        "hitch explainer: also logs per hitch frame the card's idle time, title thread processor time, DXGI frame \
         statistics and memory budget (\"hitch explainer: card, title threads, display\"), and nearby audio endpoint \
         opens and pipeline waits (\"hitch explainer flags\")"
    );
}

#[cfg(target_arch = "x86_64")]
#[inline]
pub(crate) fn tsc() -> u64 {
    // SAFETY: rdtsc has no preconditions on x86_64.
    #[allow(unused_unsafe)]
    unsafe {
        core::arch::x86_64::_rdtsc()
    }
}

#[cfg(not(target_arch = "x86_64"))]
#[inline]
pub(crate) fn tsc() -> u64 {
    0
}

/// The calling thread's processor time so far, in the ticks of [`tsc`].
pub(crate) fn own_cycles() -> Option<u64> {
    let mut cycles = 0u64;
    // SAFETY: the calling thread's own pseudo-handle.
    let ok = unsafe {
        windows_sys::Win32::System::WindowsProgramming::QueryThreadCycleTime(
            windows_sys::Win32::System::Threading::GetCurrentThread(),
            &mut cycles,
        )
    };
    (ok != 0).then_some(cycles)
}

/// Counter ticks per microsecond from `start` to `now`; `None` until a second
/// has passed or without a counter.
fn tsc_rate(start: (Instant, u64), now: (Instant, u64)) -> Option<f64> {
    let us = now.0.saturating_duration_since(start.0).as_micros() as f64;
    let ticks = now.1.checked_sub(start.1)? as f64;
    (us >= 1_000_000.0 && ticks > 0.0).then_some(ticks / us)
}

fn cycles_to_us(cycles: u64, rate: Option<f64>) -> Option<u64> {
    rate.map(|r| (cycles as f64 / r).round() as u64)
}

/// Measured time-stamp counter ticks per microsecond at `now`, if calibrated.
pub(crate) fn tsc_rate_at(now: Instant) -> Option<f64> {
    TSC0.get().and_then(|&t0| tsc_rate(t0, (now, tsc())))
}

/// Returns the current title-role registration epoch (bumped when [`register`]
/// updates a role).
#[inline]
pub(crate) fn role_epoch() -> u32 {
    ROLE_EPOCH.load(Ordering::Acquire)
}

/// Returns the known title [`Role`] for `tid`, if any.
pub(crate) fn role_of_tid(tid: u32) -> Option<Role> {
    if tid == 0 {
        return None;
    }
    if TID[Role::Update as usize].load(Ordering::Relaxed) == tid {
        Some(Role::Update)
    } else if TID[Role::Render as usize].load(Ordering::Relaxed) == tid {
        Some(Role::Render)
    } else if TID[Role::Submit as usize].load(Ordering::Relaxed) == tid {
        Some(Role::Submit)
    } else {
        None
    }
}

/// The calling thread is the title's thread for `role`. One atomic load
/// when off or already known.
#[inline]
pub(crate) fn title_thread(role: Role) {
    if !on() && !crate::threads_look::on() && !crate::late::on() {
        return;
    }
    // SAFETY: no preconditions.
    let tid = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    if TID[role as usize].load(Ordering::Relaxed) != tid {
        register(role, tid);
    }
}

/// The threads noted so far, by [`Role`]; 0: none.
pub(crate) fn role_tids() -> [u32; ROLES] {
    std::array::from_fn(|i| TID[i].load(Ordering::Relaxed))
}

#[cold]
fn register(role: Role, tid: u32) {
    use windows_sys::Win32::System::Threading::{OpenThread, THREAD_QUERY_LIMITED_INFORMATION};
    // SAFETY: our own thread's id; a query-only handle.
    let handle = unsafe { OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, tid) };
    if handle.is_null() {
        return;
    }
    // The old handle is kept open (a reader may hold it); the roles change
    // threads only at the title's start, so a handle or two at most.
    HANDLE[role as usize].store(handle as usize, Ordering::Relaxed);
    let old = TID[role as usize].swap(tid, Ordering::Relaxed);
    ROLE_EPOCH.fetch_add(1, Ordering::Release);
    tracing::info!(role = ?role, tid, was = old, "hitch explainer: title thread noted");
}

/// Of `role`'s thread: its id and cycles so far.
fn thread_cycles(role: Role) -> Option<(u32, u64)> {
    let handle = HANDLE[role as usize].load(Ordering::Relaxed);
    let tid = TID[role as usize].load(Ordering::Relaxed);
    if handle == 0 {
        return None;
    }
    let mut cycles = 0u64;
    // SAFETY: a query handle we opened and keep open.
    let ok = unsafe {
        windows_sys::Win32::System::WindowsProgramming::QueryThreadCycleTime(
            handle as _,
            &mut cycles,
        )
    };
    (ok != 0).then_some((tid, cycles))
}

fn process_cycles() -> Option<u64> {
    let mut cycles = 0u64;
    // SAFETY: our own process's pseudo-handle.
    let ok = unsafe {
        windows_sys::Win32::System::WindowsProgramming::QueryProcessCycleTime(
            windows_sys::Win32::System::Threading::GetCurrentProcess(),
            &mut cycles,
        )
    };
    (ok != 0).then_some(cycles)
}

/// Stretches of one event kind, newest last.
#[derive(Default)]
struct Ring(VecDeque<(Instant, Instant)>);

impl Ring {
    fn note(&mut self, start: Instant, end: Instant) {
        let end = end.max(start);
        if let Some(last) = self.0.back_mut()
            && start <= last.1 + MERGE
            && end >= last.0
        {
            last.0 = last.0.min(start);
            last.1 = last.1.max(end);
            return;
        }
        if self.0.len() == RING {
            self.0.pop_front();
        }
        self.0.push_back((start, end));
    }

    /// Whether a stretch overlaps `from..=to`.
    fn any(&self, from: Instant, to: Instant) -> bool {
        self.0.iter().any(|&(s, e)| s <= to && e >= from)
    }
}

/// A hitch frame waiting until it is [`NEAR`] old for its flags line.
struct Pending {
    frame: u64,
    start: Instant,
    end: Instant,
}

/// DXGI frame statistics as last read.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
struct Stats {
    present_count: u32,
    sync_refresh: u32,
    sync_qpc: i64,
}

struct State {
    card_idle: Total,
    /// The last statistics read, and those at the window's start.
    stats: Option<Stats>,
    stats_start: Option<Stats>,
    /// Longest gap between two shown presents in the window, QPC ticks.
    gap_qpc: i64,
    stats_read: u32,
    stats_failed: u32,
    /// Per role (and the process last): thread id and cycles at the window's start.
    cycles: [Option<(u32, u64)>; ROLES + 1],
    /// The processors' time, all programs' and ours, at the window's start. It
    /// moves in clock ticks of 15.6 ms: `processors_busy` and `of_them_ours`
    /// of one frame are two to four looks at them; read the mean over many
    /// frames (`process_cpu_us` is exact).
    cpu: Option<crate::hitch_subphase::CpuTimesSample>,
    events: [Ring; EVENTS],
    pending: VecDeque<Pending>,
}

impl State {
    fn new() -> Self {
        Self {
            card_idle: Total::new(),
            stats: None,
            stats_start: None,
            gap_qpc: 0,
            stats_read: 0,
            stats_failed: 0,
            cycles: [None; ROLES + 1],
            cpu: None,
            events: Default::default(),
            pending: VecDeque::new(),
        }
    }

    fn card_idle(&mut self, idle: bool, now: Instant) {
        self.card_idle.advance(now);
        self.card_idle.active = u32::from(idle);
    }

    fn stats(&mut self, s: Stats) {
        self.stats_read += 1;
        if let Some(last) = self.stats
            && s.present_count != last.present_count
            && s.sync_qpc > last.sync_qpc
        {
            self.gap_qpc = self.gap_qpc.max(s.sync_qpc - last.sync_qpc);
        }
        self.stats = Some(s);
    }

    /// Closes the window at `now`; `cycles_now` per role (and process last).
    fn finish(&mut self, now: Instant, cycles_now: [Option<(u32, u64)>; ROLES + 1]) -> Window {
        self.card_idle.advance(now);
        let card_idle_us = std::mem::take(&mut self.card_idle.ns) / 1000;
        let (shown, refreshes) = match (self.stats_start, self.stats) {
            (Some(a), Some(b)) => (
                Some(b.present_count.wrapping_sub(a.present_count)),
                Some(b.sync_refresh.wrapping_sub(a.sync_refresh)),
            ),
            _ => (None, None),
        };
        let cycles = std::array::from_fn(|i| match (self.cycles[i], cycles_now[i]) {
            (Some((t0, c0)), Some((t1, c1))) if t0 == t1 => c1.checked_sub(c0),
            _ => None,
        });
        self.cycles = cycles_now;
        self.stats_start = self.stats;
        Window {
            card_idle_us,
            cycles,
            shown,
            refreshes,
            gap_qpc: std::mem::take(&mut self.gap_qpc),
            stats_read: std::mem::take(&mut self.stats_read),
            stats_failed: std::mem::take(&mut self.stats_failed),
        }
    }

    /// Hitch frames at least [`NEAR`] old at `now`, with their flags.
    fn due(&mut self, now: Instant) -> Vec<(u64, [bool; EVENTS])> {
        let mut out = Vec::new();
        while let Some(p) = self.pending.front() {
            if now < p.end + NEAR {
                break;
            }
            let from = p.start.checked_sub(NEAR).unwrap_or(p.start);
            let to = p.end + NEAR;
            out.push((
                p.frame,
                std::array::from_fn(|k| self.events[k].any(from, to)),
            ));
            self.pending.pop_front();
        }
        out
    }

    fn hitch(&mut self, frame: u64, start: Instant, end: Instant) {
        if self.pending.len() == PENDING {
            self.pending.pop_front();
        }
        self.pending.push_back(Pending { frame, start, end });
    }
}

/// One present interval's figures.
struct Window {
    card_idle_us: u64,
    /// Cycles in the window per role, the process last.
    cycles: [Option<u64>; ROLES + 1],
    shown: Option<u32>,
    refreshes: Option<u32>,
    gap_qpc: i64,
    stats_read: u32,
    stats_failed: u32,
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE
        .get_or_init(|| Mutex::new(State::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// The card had nothing of ours queued on either host queue from now
/// (`idle`) or has work again. Called under the card clock's lock.
#[inline]
pub(crate) fn card_idle(idle: bool) {
    if !on() {
        return;
    }
    state().card_idle(idle, Instant::now());
}

/// An event of `kind` ran from `start` until now.
#[inline]
pub(crate) fn event_since(kind: Event, start: Instant) {
    if !on() {
        return;
    }
    let now = Instant::now();
    state().events[kind as usize].note(start, now);
}

/// Keep the returned guard across an audio endpoint open.
#[inline]
#[must_use]
pub fn audio_open() -> impl Sized {
    struct Open(Instant);
    impl Drop for Open {
        fn drop(&mut self) {
            event_since(Event::AudioOpen, self.0);
        }
    }
    on().then(|| Open(Instant::now()))
}

/// After a swap chain `Present`: DXGI's frame statistics for the display gap.
#[inline]
pub(crate) fn present_stats(swap_chain: &windows::Win32::Graphics::Dxgi::IDXGISwapChain3) {
    if !on() {
        return;
    }
    let mut s = windows::Win32::Graphics::Dxgi::DXGI_FRAME_STATISTICS::default();
    // SAFETY: a live swap chain; the statistics are written to our structure.
    let ok = unsafe { swap_chain.GetFrameStatistics(&mut s) }.is_ok();
    let mut st = state();
    if ok {
        st.stats(Stats {
            present_count: s.PresentCount,
            sync_refresh: s.SyncRefreshCount,
            sync_qpc: s.SyncQPCTime,
        });
    } else {
        st.stats_failed += 1;
    }
}

fn qpc_per_us() -> f64 {
    static F: OnceLock<f64> = OnceLock::new();
    *F.get_or_init(|| {
        let mut f = 0i64;
        // SAFETY: an out pointer.
        unsafe { windows_sys::Win32::System::Performance::QueryPerformanceFrequency(&mut f) };
        (f.max(1) as f64) / 1_000_000.0
    })
}

/// At each title present with the explainer on, from [`crate::hitch::present`]:
/// closes the interval; `hitch` is the interval's start when it is over the
/// cutoff (its lines are written), with its length.
pub(crate) fn present(frame: u64, now: Instant, hitch: Option<Duration>) {
    title_thread(Role::Submit);
    let cycles_now = [
        thread_cycles(Role::Update),
        thread_cycles(Role::Render),
        thread_cycles(Role::Submit),
        process_cycles().map(|c| (0, c)),
    ];
    let cpu_now = crate::hitch_subphase::sample_cpu_times();
    let (window, cpu_before, due) = {
        let mut st = state();
        let window = st.finish(now, cycles_now);
        let cpu_before = std::mem::replace(&mut st.cpu, cpu_now);
        if let Some(elapsed) = hitch {
            st.hitch(frame, now.checked_sub(elapsed).unwrap_or(now), now);
        }
        (window, cpu_before, st.due(now))
    };
    for (f, [audio_open, pipeline_wait]) in due {
        tracing::info!(
            frame = f,
            audio_open,
            pipeline_wait,
            "hitch explainer flags: within 100 ms of the frame"
        );
    }
    let Some(elapsed) = hitch else { return };
    let frame_us = elapsed.as_micros() as u64;
    let watched = crate::host::card_clock_watched();
    let card_busy_us = if watched {
        frame_us.saturating_sub(window.card_idle_us)
    } else {
        0
    };
    let rate = TSC0.get().and_then(|&t0| tsc_rate(t0, (now, tsc())));
    let processors = crate::hitch_subphase::logical_cpus();
    let busy = cpu_before.zip(cpu_now).map(|(before, now)| {
        crate::hitch_subphase::compute_cpu_busy_delta(before, now, frame_us, processors)
    });
    let us = |i: usize| window.cycles[i].and_then(|c| cycles_to_us(c, rate));
    let mem = crate::host::host_if_initialized().and_then(|h| h.video_memory_groups());
    let (vram_used_mb, vram_budget_mb) =
        mem.map_or((0, 0), |[own, _]| (own[1] >> 20, own[0] >> 20));
    tracing::info!(
        frame,
        frame_us,
        card_clock = watched,
        card_idle_us = window.card_idle_us,
        card_busy_us,
        update_cpu_us = us(0),
        render_cpu_us = us(1),
        submit_cpu_us = us(2),
        process_cpu_us = us(3),
        processors,
        processors_busy = busy.map(|b| (b.sys_cores * 10.0).round() / 10.0),
        of_them_ours = busy.map(|b| (b.proc_cores * 10.0).round() / 10.0),
        tsc_mhz = rate.map(|r| r.round() as u64),
        shown = window.shown,
        refreshes = window.refreshes,
        display_gap_us = (window.gap_qpc as f64 / qpc_per_us()).round() as u64,
        stats_read = window.stats_read,
        stats_failed = window.stats_failed,
        vram_used_mb,
        vram_budget_mb,
        vram_over = vram_budget_mb > 0 && vram_used_mb > vram_budget_mb,
        "hitch explainer: card, title threads, display"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(t0: Instant, ms: u64) -> Instant {
        t0 + Duration::from_millis(ms)
    }

    #[test]
    fn card_idle_is_split_at_the_present_and_open_stretches_carry_over() {
        let mut st = State::new();
        let t0 = Instant::now();
        let none = [None; ROLES + 1];
        st.finish(t0, none);
        st.card_idle(true, ms(t0, 10));
        st.card_idle(false, ms(t0, 25));
        st.card_idle(true, ms(t0, 40));
        let w = st.finish(ms(t0, 50), none);
        assert_eq!(w.card_idle_us, 25_000);
        st.card_idle(false, ms(t0, 58));
        let w = st.finish(ms(t0, 100), none);
        assert_eq!(w.card_idle_us, 8_000);
        let w = st.finish(ms(t0, 150), none);
        assert_eq!(w.card_idle_us, 0);
    }

    #[test]
    fn thread_cycles_are_deltas_only_for_the_same_thread() {
        let mut st = State::new();
        let t0 = Instant::now();
        st.finish(t0, [Some((7, 1_000)), Some((8, 50)), None, Some((0, 10))]);
        let w = st.finish(
            ms(t0, 40),
            [
                Some((7, 4_000)),
                Some((9, 60)),
                Some((3, 5)),
                Some((0, 110)),
            ],
        );
        assert_eq!(w.cycles, [Some(3_000), None, None, Some(100)]);
        let w = st.finish(
            ms(t0, 80),
            [
                Some((7, 4_500)),
                Some((9, 90)),
                Some((3, 25)),
                Some((0, 130)),
            ],
        );
        assert_eq!(w.cycles, [Some(500), Some(30), Some(20), Some(20)]);
    }

    #[test]
    fn cycles_turn_to_microseconds_at_the_measured_rate() {
        let t0 = Instant::now();
        assert_eq!(
            tsc_rate((t0, 0), (ms(t0, 500), 1_000)),
            None,
            "under a second"
        );
        let rate = tsc_rate((t0, 1_000), (ms(t0, 2_000), 1_000 + 6_000_000_000));
        assert_eq!(rate, Some(3_000.0));
        assert_eq!(cycles_to_us(90_000_000, rate), Some(30_000));
        assert_eq!(cycles_to_us(1, None), None);
        assert_eq!(
            tsc_rate((t0, 5), (ms(t0, 2_000), 4)),
            None,
            "counter went back"
        );
    }

    #[test]
    fn display_stats_give_shown_refreshes_and_the_longest_gap() {
        let mut st = State::new();
        let t0 = Instant::now();
        let none = [None; ROLES + 1];
        st.stats(Stats {
            present_count: 10,
            sync_refresh: 100,
            sync_qpc: 1_000,
        });
        st.finish(t0, none);
        st.stats(Stats {
            present_count: 11,
            sync_refresh: 101,
            sync_qpc: 1_166,
        });
        // Same present read twice: no gap.
        st.stats(Stats {
            present_count: 11,
            sync_refresh: 101,
            sync_qpc: 1_166,
        });
        st.stats(Stats {
            present_count: 12,
            sync_refresh: 106,
            sync_qpc: 2_000,
        });
        st.stats_failed += 1;
        let w = st.finish(ms(t0, 60), none);
        assert_eq!((w.shown, w.refreshes), (Some(2), Some(6)));
        assert_eq!(w.gap_qpc, 834);
        assert_eq!((w.stats_read, w.stats_failed), (3, 1));
        let w = st.finish(ms(t0, 70), none);
        assert_eq!((w.shown, w.refreshes, w.gap_qpc), (Some(0), Some(0), 0));
        assert_eq!((w.stats_read, w.stats_failed), (0, 0));
    }

    #[test]
    fn display_stats_wrap_and_start_unknown() {
        let mut st = State::new();
        let t0 = Instant::now();
        let none = [None; ROLES + 1];
        let w = st.finish(t0, none);
        assert_eq!((w.shown, w.refreshes), (None, None));
        st.stats(Stats {
            present_count: u32::MAX,
            sync_refresh: u32::MAX - 1,
            sync_qpc: 5,
        });
        st.finish(ms(t0, 10), none);
        st.stats(Stats {
            present_count: 1,
            sync_refresh: 2,
            sync_qpc: 9,
        });
        let w = st.finish(ms(t0, 20), none);
        assert_eq!((w.shown, w.refreshes), (Some(2), Some(4)));
    }

    #[test]
    fn events_merge_and_flag_within_100_ms_once_the_frame_is_old_enough() {
        let mut st = State::new();
        let t0 = ms(Instant::now(), 1_000);
        // Pipeline waits 10..12 and 14..15 merge; an audio open at 300.
        st.events[Event::PipelineWait as usize].note(ms(t0, 10), ms(t0, 12));
        st.events[Event::PipelineWait as usize].note(ms(t0, 14), ms(t0, 15));
        assert_eq!(st.events[Event::PipelineWait as usize].0.len(), 1);
        st.events[Event::AudioOpen as usize].note(ms(t0, 300), ms(t0, 301));
        // Hitch frame 150..200: the pipeline wait ended 135 ms before it, the audio
        // open is 100 ms after its end, within reach.
        st.hitch(5, ms(t0, 150), ms(t0, 200));
        assert!(st.due(ms(t0, 299)).is_empty(), "not 100 ms old yet");
        assert_eq!(st.due(ms(t0, 300)), vec![(5, [true, false])]);
        assert!(st.due(ms(t0, 400)).is_empty(), "written once");
        // Hitch frame 60..110: the pipeline wait (10..15) is 45 ms before.
        st.hitch(6, ms(t0, 60), ms(t0, 110));
        assert_eq!(st.due(ms(t0, 210)), vec![(6, [false, true])]);
    }

    #[test]
    fn rings_and_pending_stay_bounded() {
        let mut st = State::new();
        let t0 = Instant::now();
        for i in 0..100u64 {
            st.events[0].note(ms(t0, i * 10), ms(t0, i * 10 + 1));
            st.hitch(i, ms(t0, i * 10), ms(t0, i * 10 + 1));
        }
        assert_eq!(st.events[0].0.len(), RING);
        assert_eq!(st.pending.len(), PENDING);
        assert_eq!(
            st.pending.front().map(|p| p.frame),
            Some(100 - PENDING as u64)
        );
    }
}
