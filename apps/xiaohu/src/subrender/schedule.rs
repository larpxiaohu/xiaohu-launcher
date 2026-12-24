//! Experimental scheduling of the title's parallel recording tasks.
//!
//! Only the worker ring is reordered. The render list establishes command
//! list submission order, so only adjacent split parts are inserted there.

use std::cell::Cell;
use std::ffi::OsStr;
use std::mem::{offset_of, size_of};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, LazyLock, Mutex, MutexGuard, OnceLock};

mod patches;
#[cfg(test)]
mod tests;

pub(super) use patches::{place, run};

const SWITCH: &str = "XIAOHU_REA_SCHED";
const MIRROR_HANDOFF_SWITCH: &str = "XIAOHU_MIRROR_WEIGHT_HANDOFF";
const MIRROR_HANDOFF_ALIAS: &str = "VICTORY_MIRROR_WEIGHT_HANDOFF";
const LIGHTING_A1_SYNC_SWITCH: &str = "XIAOHU_LIGHTING_A1_SYNC";
const LIGHTING_A1_SYNC_ALIAS: &str = "VICTORY_LIGHTING_A1_SYNC";
const LIGHT: usize = 0x015B_4AA0;
const WATER: usize = 0x0125_8AD0;

/// Maximum time Part C waits for a Part A1 that no worker has taken from the ring yet.
const A1_WAIT_CAP: std::time::Duration = std::time::Duration::from_millis(100);
/// Failsafe cap once a worker has taken Part A1 from the ring (`Frame::a1_claimed`),
/// so Part C can never wait forever if Part A1 stalls or faults without exiting.
const A1_CLAIMED_WAIT_CAP: std::time::Duration = std::time::Duration::from_secs(5);
static A1_WAIT_TIMEOUTS: AtomicU64 = AtomicU64::new(0);
static A1_CLAIMED_WAIT_TIMEOUTS: AtomicU64 = AtomicU64::new(0);
static A1_SYNC_WAITS: AtomicU64 = AtomicU64::new(0);

/// Failsafe for every other wait between split parts. A part only waits for
/// one ahead of it in submission order, and the coordinator joins and releases
/// those first, so a wait ends by itself. If a signal is ever lost, this ends
/// one bad frame instead of leaving the game frozen.
const ORDER_WAIT_CAP: std::time::Duration = std::time::Duration::from_secs(5);

/// A waiting part looks up this often although nobody woke it.
const NAP: std::time::Duration = std::time::Duration::from_millis(250);
/// The most one nap counts against a cap, see [`Patience`].
const NAP_COUNTED: std::time::Duration = std::time::Duration::from_millis(500);

/// How long a part has waited, for the caps. Windows' clock goes on while the PC
/// sleeps, and while this process is suspended. A part caught waiting by that
/// would find its cap long gone and record beside the part it waits for, which had
/// no time to go on either. So a nap that took far too long counts as a short one.
#[derive(Default)]
struct Patience {
    started: Option<std::time::Instant>,
    last: Option<std::time::Instant>,
    spent: std::time::Duration,
}

impl Patience {
    /// How long to sleep next, or `None` once `cap` is used up.
    fn nap(
        &mut self,
        now: std::time::Instant,
        cap: std::time::Duration,
    ) -> Option<std::time::Duration> {
        if let Some(last) = self.last.replace(now) {
            self.spent += now.saturating_duration_since(last).min(NAP_COUNTED);
        } else {
            self.started = Some(now);
        }
        let left = cap.saturating_sub(self.spent);
        (!left.is_zero()).then(|| left.min(NAP))
    }
}

/// Where a split part waits for an earlier one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Gate {
    A2Start,
    BStart,
    CStart,
    ShadowMask,
    WaterBStart,
    WaterList,
    ViewTable,
}

impl Gate {
    const COUNT: usize = 7;
    const ALL: [Self; Self::COUNT] = [
        Gate::A2Start,
        Gate::BStart,
        Gate::CStart,
        Gate::ShadowMask,
        Gate::WaterBStart,
        Gate::WaterList,
        Gate::ViewTable,
    ];

    fn name(self) -> &'static str {
        match self {
            Gate::A2Start => "A2 start",
            Gate::BStart => "B start",
            Gate::CStart => "C start",
            Gate::ShadowMask => "C shadow mask",
            Gate::WaterBStart => "water B start",
            Gate::WaterList => "water B list",
            Gate::ViewTable => "view table",
        }
    }
}

/// Time spent at each gate and caps hit since the last summary.
struct Waits {
    total_us: [AtomicU64; Gate::COUNT],
    longest_us: [AtomicU32; Gate::COUNT],
    caps: AtomicU64,
}

impl Waits {
    const fn new() -> Self {
        Self {
            total_us: [const { AtomicU64::new(0) }; Gate::COUNT],
            longest_us: [const { AtomicU32::new(0) }; Gate::COUNT],
            caps: AtomicU64::new(0),
        }
    }

    fn record(&self, gate: Gate, waited: std::time::Duration) {
        let us = waited.as_micros().min(u128::from(u32::MAX)) as u32;
        self.total_us[gate as usize].fetch_add(u64::from(us), Ordering::Relaxed);
        self.longest_us[gate as usize].fetch_max(us, Ordering::Relaxed);
    }

    fn capped(&self, gate: Gate, cap: std::time::Duration) {
        let n = self.caps.fetch_add(1, Ordering::Relaxed) + 1;
        static WARNED: AtomicU32 = AtomicU32::new(0);
        if WARNED.fetch_or(1 << gate as u32, Ordering::Relaxed) & (1 << gate as u32) == 0 {
            tracing::warn!(
                gate = gate.name(),
                cap_ms = cap.as_millis() as u64,
                caps = n,
                "split recording: a part went on without the part it waited for. This frame may show a fault (said once per gate, counted in the summary)"
            );
        }
    }
}

static WAITS: Waits = Waits::new();

const SUMMARY_EVERY: std::time::Duration = std::time::Duration::from_secs(60);

/// Frames since the last summary. Only the render thread counts them.
#[derive(Default)]
struct Minute {
    since: Option<std::time::Instant>,
    frames: u64,
    lighting: u64,
    water: u64,
}

impl Minute {
    /// Counts one finished frame and returns the summary when a minute is full.
    fn count(&mut self, frame: &Frame, now: std::time::Instant, waits: &Waits) -> Option<String> {
        let since = *self.since.get_or_insert(now);
        self.frames += 1;
        self.lighting += u64::from(frame.lighting != 0);
        self.water += u64::from(frame.water != 0);
        let passed = now.saturating_duration_since(since);
        if passed < SUMMARY_EVERY {
            return None;
        }
        let full = std::mem::replace(
            self,
            Self {
                since: Some(now),
                ..Self::default()
            },
        );
        let gates = Gate::ALL.map(|gate| {
            (
                gate.name(),
                waits.total_us[gate as usize].swap(0, Ordering::Relaxed) as f64
                    / 1_000.0
                    / full.frames as f64,
                f64::from(waits.longest_us[gate as usize].swap(0, Ordering::Relaxed)) / 1_000.0,
            )
        });
        let (gate, _, longest) = gates
            .iter()
            .copied()
            .max_by(|a, b| a.2.total_cmp(&b.2))
            .unwrap_or_default();
        let mut line = format!(
            "{} s: {} frames, lighting split in {}, water in {}; longest wait {longest:.1} ms ({gate}); caps hit {}; wait a frame in ms, longest:",
            passed.as_secs(),
            full.frames,
            full.lighting,
            full.water,
            waits.caps.swap(0, Ordering::Relaxed),
        );
        for (name, mean, longest) in gates {
            use std::fmt::Write;
            let _ = write!(line, " {name} {mean:.2}, {longest:.1};");
        }
        line.pop();
        Some(line)
    }
}

#[cfg(test)]
thread_local! {
    static TEST_LIGHTING_A1_SYNC: Cell<Option<bool>> = const { Cell::new(None) };
}

fn parse_lighting_a1_sync(primary: Option<&OsStr>, alias: Option<&OsStr>) -> bool {
    let non_empty = |v: &&OsStr| v.to_str().is_none_or(|s| !s.trim().is_empty());
    let (name, value) = if let Some(v) = primary.filter(non_empty) {
        (LIGHTING_A1_SYNC_SWITCH, Some(v))
    } else if let Some(v) = alias.filter(non_empty) {
        (LIGHTING_A1_SYNC_ALIAS, Some(v))
    } else {
        return true;
    };
    !matches!(
        xiaohu_core::switch::word_in(
            name,
            value,
            &["1", "true", "on", "yes", "0", "false", "off", "no"]
        ),
        Some("0" | "false" | "off" | "no")
    )
}

/// On with the scheduler (`XIAOHU_LIGHTING_A1_SYNC=0`, alias `VICTORY_LIGHTING_A1_SYNC`,
/// turns it off for a comparison): holds lighting Part C until Part A1 has exited its epilog (`a1_done`), preventing
/// Part C's `LockRT(1)` from racing Part A1's depth copy and `UnlockRT`.
fn lighting_a1_sync_enabled() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_LIGHTING_A1_SYNC.get() {
        return on;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        parse_lighting_a1_sync(
            std::env::var_os(LIGHTING_A1_SYNC_SWITCH).as_deref(),
            std::env::var_os(LIGHTING_A1_SYNC_ALIAS).as_deref(),
        )
    })
}

/// Whether [`unsuited`] decides when `XIAOHU_REA_SCHED` is not set. Off until the
/// runs in the game say yes; `XIAOHU_REA_SCHED=auto` asks the rule already.
const BY_ITSELF: bool = false;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Choice {
    On,
    Off,
    /// [`unsuited`] decides.
    Rule,
}

/// What the switch says. `by_itself` stands for a missing or unknown value.
fn choice(value: Option<&OsStr>, by_itself: bool) -> Choice {
    match xiaohu_core::switch::word_in(
        SWITCH,
        value,
        &["1", "on", "true", "yes", "auto", "0", "off", "false", "no"],
    ) {
        Some("1" | "on" | "true" | "yes") => Choice::On,
        Some("auto") => Choice::Rule,
        Some(_) => Choice::Off,
        None if by_itself => Choice::Rule,
        None => Choice::Off,
    }
}

/// What the automatic rule looks at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Machine {
    /// Recording threads the title gets.
    pub workers: usize,
    /// The title's own asynchronous compute lists are recorded too.
    pub async_compute: bool,
    /// Fast physical cores and hardware threads available to this process within
    /// one shared last-level (L3) cache, `None` when Windows did not provide
    /// complete single-group core and L3 cache information.
    pub fast_l3: Option<xiaohu_hle::modules::placement::FastL3Domain>,
    /// Whether hybrid placement remaps recording workers onto efficiency cores.
    pub workers_on_slow_cores: bool,
}

/// Why the scheduler stays off by itself, or `None` to turn it on. The limits are
/// the machine it was measured on: 8 recording threads, async compute off, and at
/// least 8 fast physical cores with 16 hardware threads available to this process
/// within one shared last-level cache. Stays off whenever unsure.
fn unsuited(m: Machine) -> Option<&'static str> {
    if m.workers < 8 {
        Some("fewer than 8 recording threads")
    } else if m.async_compute {
        Some("the title's async compute is on")
    } else if m.workers_on_slow_cores {
        Some("recording threads are placed on efficiency cores")
    } else {
        match m.fast_l3 {
            None => Some("processor core and shared L3 cache topology is incomplete or unknown"),
            Some(d) if d.cores < 8 => {
                Some("fewer than 8 fast processor cores within one shared L3 cache")
            }
            Some(d) if d.threads < 16 => {
                Some("fewer than 16 hardware threads on fast cores within one shared L3 cache")
            }
            Some(_) => None,
        }
    }
}

fn parse_mirror_handoff(primary: Option<&OsStr>, alias: Option<&OsStr>) -> bool {
    let non_empty = |v: &&OsStr| v.to_str().is_none_or(|s| !s.trim().is_empty());
    let (name, value) = if let Some(v) = primary.filter(non_empty) {
        (MIRROR_HANDOFF_SWITCH, Some(v))
    } else if let Some(v) = alias.filter(non_empty) {
        (MIRROR_HANDOFF_ALIAS, Some(v))
    } else {
        return true;
    };
    !matches!(
        xiaohu_core::switch::word_in(name, value, &["1", "true", "on", "yes", "0", "false", "off", "no"]),
        Some("0" | "false" | "off" | "no")
    )
}

fn mirror_weight_handoff_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        parse_mirror_handoff(
            std::env::var_os(MIRROR_HANDOFF_SWITCH).as_deref(),
            std::env::var_os(MIRROR_HANDOFF_ALIAS).as_deref(),
        )
    })
}

fn supported(hash: &str, run: usize) -> bool {
    hash.eq_ignore_ascii_case("b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93")
        && run == 0x043C_38A0
}

pub(super) fn requested(hash: &str, run: usize, base: usize, machine: impl FnOnce() -> Machine) -> bool {
    if !supported(hash, run) {
        return false;
    }
    match choice(std::env::var_os(SWITCH).as_deref(), BY_ITSELF) {
        Choice::Off => return false,
        Choice::On => {}
        Choice::Rule => {
            let machine = machine();
            if let Some(why) = unsuited(machine) {
                tracing::info!(?machine, "recording threads: split recording stays off: {why} (XIAOHU_REA_SCHED=1 turns it on)");
                return false;
            }
        }
    }
    // Check before planning any detours. The scheduler cannot undo a partial install.
    if !patches::free_phase_matches(|rva, len| {
        // SAFETY: recording_threads supplies the mapped retail image selected above,
        // before any hook is installed. The range is in its code section.
        unsafe { std::slice::from_raw_parts((base + rva) as *const u8, len) }
    }) {
        tracing::warn!(
            "recording threads: the phase release was changed by something else, continuing without the scheduler"
        );
        return false;
    }
    if mirror_weight_handoff_enabled()
        && !patches::mirror_matches(|rva, len| {
            // SAFETY: recording_threads supplies the mapped retail image selected above,
            // before any hook is installed. All ranges are in its code section.
            unsafe { std::slice::from_raw_parts((base + rva) as *const u8, len) }
        })
    {
        tracing::warn!(
            "recording threads: mirror upload code differs, continuing without the scheduler"
        );
        return false;
    }
    if let Some(site) = patches::foreign_call(mirror_weight_handoff_enabled(), |site| {
        // SAFETY: as above, a direct call in the code section of the retail image.
        unsafe { ((base + site) as *const [u8; 5]).read_unaligned() }
    }) {
        tracing::warn!(
            "recording threads: the call at title+{site:#x} was changed by something else, continuing without the scheduler"
        );
        return false;
    }
    true
}

// The title starts after installation. The aligned x64 load in the call
// thunks reads IMAGE. Neither value changes once the title starts.
static IMAGE: AtomicUsize = AtomicUsize::new(0);

static WORKERS: AtomicUsize = AtomicUsize::new(super::BUILT);

pub(super) fn activate(base: usize, workers: usize) {
    WORKERS.store(workers, Ordering::Relaxed);
    IMAGE.store(base, Ordering::Relaxed);
    tracing::info!(
        a1_sync = lighting_a1_sync_enabled(),
        "recording threads: dynamic scheduling and lighting/water splits enabled"
    );
}

/// Whether the scheduler was installed. Settled before the title starts.
pub(crate) fn active() -> bool {
    image() != 0
}

fn image() -> usize {
    IMAGE.load(Ordering::Relaxed)
}

fn ema(old: u32, sample: u128) -> u32 {
    let us = sample.min(50_000) as u32;
    if old == 0 { us } else { (7 * old + us) / 8 }
}

/// Per-task transient-pool budget and Bit-25 go-flag read from `task + 0x28`.
///
/// Byte 0 holds the rank allowance (`subrender_rank_budget[rank]`), byte 1 holds
/// pages used, and bit 25 (`0x0200_0000`) is the retail go-flag checked in
/// `0x000049E7` to bypass budget and in flushes via `(word & 0x0E00_0000) == 0x0200_0000`
/// (`0x04E80466`, `0x043C5CB1`). Actual task retirement is byte `task + 0x20`
/// under `0x09C3D7B0`, which passes rank and pages down via `0x050BB3F0 -> 0x04DEB640`.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct TaskBudget {
    reserved_left: u8,
    go_flag: bool,
}

/// Live transient-pool headroom and unreserved-budget counters read from the title.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Headroom {
    page_count: u32,
    unreserved: u32,
}

impl Headroom {
    fn min_unreserved(self, workers: usize) -> u32 {
        if self.page_count < 3 {
            return u32::MAX;
        }
        (workers as u32 / 2).max(4).min(self.page_count / 3)
    }

    fn unreserved(self) -> u32 {
        self.unreserved.min(self.page_count)
    }

    fn lookahead(self, workers: usize) -> usize {
        let min = self.min_unreserved(workers);
        let unreserved = self.unreserved();
        if unreserved <= min {
            return 0;
        }
        let healthy = min.saturating_add((workers as u32 / 2).max(2));
        let limit = if unreserved >= healthy {
            (workers * 12).max(32)
        } else {
            (workers * 3).max(16)
        };
        limit.min(CAP)
    }
}

#[derive(Clone, Copy, Default, Debug)]
struct Job {
    task: usize,
    us: u32,
    part: Part,
    reserved_left: u8,
    go_flag: bool,
    ready: bool,
}

fn split_blocked(ahead: &[Job], part: Part) -> bool {
    match part {
        Part::A2 => ahead.iter().any(|j| j.part == Part::A1),
        Part::B => ahead.iter().any(|j| matches!(j.part, Part::A1 | Part::A2)),
        Part::C => ahead
            .iter()
            .any(|j| matches!(j.part, Part::A1 | Part::A2 | Part::B)),
        Part::WaterB => ahead.iter().any(|j| j.part == Part::WaterA),
        Part::Whole | Part::A1 | Part::WaterA => false,
    }
}

// Rotating the first maximum preserves ties and the order of every job
// left behind. A null task ends the wave even in a wrapped ring.
// Hoisting from behind slot 0 is restricted to tasks with `reserved_left > 0`,
// and never overtakes a task carrying the Bit-25 go-flag.
fn promote(jobs: &mut [Job], min_us: u32, lookahead: usize) -> Option<(usize, Job)> {
    let window = jobs.len().min(lookahead);
    let Some((best, job)) = jobs[..window]
        .iter()
        .copied()
        .enumerate()
        .take_while(|(_, j)| j.task != 0)
        .filter(|(i, j)| {
            j.ready
                && j.us >= min_us
                && !j.go_flag
                && (*i == 0 || j.reserved_left > 0)
                && !split_blocked(&jobs[..*i], j.part)
                && !jobs[..*i].iter().any(|ahead| ahead.go_flag)
        })
        .max_by_key(|(i, j)| (j.us, std::cmp::Reverse(*i)))
    else {
        return None;
    };
    jobs[..=best].rotate_right(1);
    Some((best, job))
}

struct PrioritizeResult {
    added: usize,
    rotated: bool,
}

fn prioritize(
    jobs: &mut [Job],
    max_slots: usize,
    lookahead: usize,
    already_hoisted: &[usize],
    out: &mut [usize],
) -> PrioritizeResult {
    let limit = max_slots.min(out.len());
    let mut count = 0;
    let mut rotated = false;
    let mut start = usize::from(jobs.first().is_some_and(|j| j.go_flag));
    while count < limit && start < jobs.len() {
        let window = lookahead.saturating_sub(start);
        if window == 0 {
            break;
        }
        let Some((best, job)) = promote(&mut jobs[start..], HEAVY_US, window) else {
            break;
        };
        start += 1;
        if best == 0 {
            continue;
        }
        rotated = true;
        if already_hoisted.contains(&job.task) {
            continue;
        }
        out[count] = job.task;
        count += 1;
    }
    PrioritizeResult {
        added: count,
        rotated,
    }
}

fn pick(jobs: &mut [Job], lookahead: usize) -> Option<Job> {
    let head = jobs.first()?;
    if head.go_flag {
        return None;
    }
    let min = if head.ready {
        LATE_US.max(head.us.saturating_add(1))
    } else {
        1
    };
    let (best, job) = promote(jobs, min, lookahead)?;
    (best > 0).then_some(job)
}

#[derive(Clone, Copy, Default)]
#[repr(C)]
struct Phase {
    dep: usize,
    entry: usize,
    object: usize,
    arg: u32,
    id: u32,
}

const _: () = {
    assert!(size_of::<Phase>() == 32);
    assert!(offset_of!(Phase, dep) == 0);
    assert!(offset_of!(Phase, entry) == 8);
    assert!(offset_of!(Phase, object) == 16);
    assert!(offset_of!(Phase, arg) == 24);
    assert!(offset_of!(Phase, id) == 28);
};

#[derive(Default)]
#[repr(C, align(64))]
struct Extra {
    phase: Phase,
    padding: [u64; 4],
}

const _: () = {
    assert!(size_of::<Extra>() == 64);
    assert!(offset_of!(Extra, phase) == 0);
    assert!(offset_of!(Extra, padding) == 32);
};

const CAP: usize = 128;
const MAX_PHASES: usize = 121;
/// The most entries of the title's phase list for which starting the workers may
/// be put off until every job is queued. The worker queue has 128 places, needs
/// one stop mark for each of up to eight workers, and drops what does not fit.
const MAX_DEFERRED: usize = CAP - 8;
const HEAVY_US: u32 = 1_200;
const LATE_US: u32 = 3_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Part {
    #[default]
    Whole,
    A1,
    A2,
    B,
    C,
    WaterA,
    WaterB,
}

#[derive(Default, Debug)]
struct Frame {
    lighting: usize,
    water: usize,
    extra: [usize; 4],
    water_ready: bool,
    past_46: bool,
    // State::generation tags this slot along with the past_46 signal.
    mirror: Option<patches::MirrorWeights>,
    dil: Option<u8>,
    rt1_ready: bool,
    rt4_ready: bool,
    a1_claimed: bool,
    a1_done: bool,
    a2_done: bool,
    b_done: bool,
    // A2 has chosen this frame's ray-traced local lights and their constants.
    shadow_lights_set: bool,
    // Water A has read the frame's list that water B draws and then empties.
    water_list_read: bool,
    water_a_done: bool,
}

impl Frame {
    fn ready_to_hoist(&self, part: Part) -> bool {
        match part {
            Part::A2 => self.a1_done || (self.rt1_ready && self.dil.is_some()),
            Part::C => {
                if lighting_a1_sync_enabled() {
                    self.a1_done
                } else {
                    self.rt1_ready || self.a1_done
                }
            }
            Part::B => (self.rt4_ready && self.past_46) || self.a2_done,
            Part::WaterB => self.water_ready,
            _ => true,
        }
    }

    fn done(&self, part: Part) -> bool {
        match part {
            Part::A1 => self.a1_done,
            Part::A2 => self.a2_done,
            Part::B => self.b_done,
            Part::WaterA => self.water_a_done,
            Part::Whole | Part::C | Part::WaterB => true,
        }
    }

    fn part(&self, addr: usize) -> Part {
        match addr {
            0 => Part::Whole,
            a if a == self.lighting => Part::A1,
            a if a == self.water => Part::WaterA,
            a if a == self.extra[0] => Part::A2,
            a if a == self.extra[1] => Part::B,
            a if a == self.extra[2] => Part::C,
            a if a == self.extra[3] => Part::WaterB,
            _ => Part::Whole,
        }
    }
}

struct Ring<'a> {
    entries: &'a mut [usize; CAP],
    read: usize,
    count: usize,
    write: usize,
}

impl Ring<'_> {
    fn valid(&self) -> bool {
        self.count <= CAP
            && self.read < CAP
            && self.write < CAP
            && (self.read + self.count) % CAP == self.write
    }

    fn slot(&self, index: usize) -> usize {
        (self.read + 1 + index) % CAP
    }

    fn insert(&mut self, after: usize, parts: &[usize]) {
        for j in (after + 1..self.count).rev() {
            self.entries[self.slot(j + parts.len())] = self.entries[self.slot(j)];
        }
        for (i, &part) in parts.iter().enumerate() {
            self.entries[self.slot(after + 1 + i)] = part;
        }
        self.count += parts.len();
        self.write = (self.write + parts.len()) % CAP;
    }

    fn split(
        &mut self,
        base: usize,
        extra: &mut [Extra; 4],
        phase: impl Fn(usize) -> Phase,
        parallel: impl Fn(u32) -> bool,
    ) -> Frame {
        let mut frame = Frame::default();
        if !self.valid() || !(4..MAX_PHASES).contains(&self.count) {
            return frame;
        }
        // Lighting takes priority when the ring can fit only one split.
        for (id, entry, range) in [(1, LIGHT, 0..3), (11, WATER, 3..4)] {
            if self.count + range.len() > MAX_PHASES || !parallel(id) {
                continue;
            }
            for j in 0..self.count {
                let addr = self.entries[self.slot(j)];
                if addr == 0 || frame.extra.contains(&addr) {
                    continue;
                }
                let p = phase(addr);
                if p.id != id || p.entry.checked_sub(base) != Some(entry) {
                    continue;
                }
                if id == 1 {
                    if p.dep != 0 {
                        continue;
                    }
                    frame.lighting = addr;
                } else {
                    frame.water = addr;
                    // Only A consumes the title semaphore. B waits for A's
                    // worker to enter execute after the title cleared it.
                    frame.water_ready = p.dep == 0;
                }
                for i in range.clone() {
                    // Enter the body just past the wrapper so its prologue
                    // runs on this worker. The phase address identifies the part.
                    extra[i].phase = Phase {
                        dep: 0,
                        entry: p.entry + 16,
                        ..p
                    };
                    frame.extra[i] = std::ptr::from_mut(&mut extra[i]) as usize;
                }
                self.insert(j, &frame.extra[range]);
                break;
            }
        }
        frame
    }
}

// Separate slots prevent the short pieces from inheriting whole-phase
// timings. Other entries are hints keyed by phase ID and callback.
const BUCKETS: usize = 499;
struct Estimate {
    slot: usize,
    seed: u32,
}

fn estimate(part: Part, phase: Phase, base: usize) -> Estimate {
    let rva = phase.entry.wrapping_sub(base);
    let (index, seed) = match part {
        Part::A1 => (0, 5_000),
        Part::A2 => (1, 6_000),
        Part::B => (2, 7_500),
        Part::C => (3, 5_500),
        Part::WaterA => (4, 4_800),
        Part::WaterB => (5, 5_200),
        Part::Whole => {
            let hash = (phase.id as usize).wrapping_mul(0x9E37_79B9)
                ^ (rva >> 4).wrapping_mul(0x85EB_CA6B);
            let seed = match (rva, phase.id) {
                (LIGHT, _) => 23_000,
                (WATER, _) => 10_000,
                (0x00F0_8D20, _) => 9_500,
                (0x0111_C540, 25) => 9_200,
                (0x0111_C540, 24) => 6_200,
                (0x0111_C540, _) => 3_700,
                (0x0093_CD10, _) => 7_900,
                (0x00DC_0120, _) => 5_900,
                (0x00FD_2D80, _) => 5_700,
                (0x0047_DF60, 84) => 5_500,
                (0x0047_DF60 | 0x011C_E190, _) => 2_500,
                (0x004A_DB60, _) => 4_100,
                (0x0135_3D40, _) => 3_600,
                (0x00D3_AC60, _) => 3_400,
                (0x00C0_2530, _) => 3_000,
                (0x0130_4DD0, _) => 2_800,
                (0x0107_CBB0, _) => 2_400,
                (0x0115_44B0, _) => 2_200,
                (0x0122_D9C0, _) => 2_000,
                (0x00D0_1B10, _) => 1_900,
                (0x0065_7280, _) => 1_400,
                _ => 0,
            };
            return Estimate {
                slot: (hash >> 4) % BUCKETS,
                seed,
            };
        }
    };
    Estimate {
        slot: BUCKETS + index,
        seed,
    }
}

const MAX_HOISTED: usize = 32;
const STATS_INTERVAL: u64 = 1_500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StatsSnapshot {
    frames: u64,
    min_page_count: u32,
    max_page_count: u32,
    min_unreserved: u32,
    max_unreserved: u32,
    reserved_hoists: u64,
    unreserved_skips: u64,
    headroom_skips: u64,
    lighting_a2_skips: u64,
    max_in_flight_promoted: usize,
}

#[repr(align(64))]
struct Telemetry {
    frames: AtomicU64,
    first_frame_logged: AtomicBool,
    min_page_count: AtomicU32,
    max_page_count: AtomicU32,
    min_unreserved: AtomicU32,
    max_unreserved: AtomicU32,
    reserved_hoists: AtomicU64,
    unreserved_skips: AtomicU64,
    headroom_skips: AtomicU64,
    lighting_a2_skips: AtomicU64,
    max_in_flight_promoted: AtomicUsize,
}

impl Telemetry {
    const fn new() -> Self {
        Self {
            frames: AtomicU64::new(0),
            first_frame_logged: AtomicBool::new(false),
            min_page_count: AtomicU32::new(u32::MAX),
            max_page_count: AtomicU32::new(0),
            min_unreserved: AtomicU32::new(u32::MAX),
            max_unreserved: AtomicU32::new(0),
            reserved_hoists: AtomicU64::new(0),
            unreserved_skips: AtomicU64::new(0),
            headroom_skips: AtomicU64::new(0),
            lighting_a2_skips: AtomicU64::new(0),
            max_in_flight_promoted: AtomicUsize::new(0),
        }
    }

    fn record_headroom(&self, headroom: Headroom) {
        if headroom.page_count == 0 {
            return;
        }
        let unreserved = headroom.unreserved();
        if headroom.page_count < self.min_page_count.load(Ordering::Relaxed) {
            self.min_page_count
                .fetch_min(headroom.page_count, Ordering::Relaxed);
        }
        if headroom.page_count > self.max_page_count.load(Ordering::Relaxed) {
            self.max_page_count
                .fetch_max(headroom.page_count, Ordering::Relaxed);
        }
        if unreserved < self.min_unreserved.load(Ordering::Relaxed) {
            self.min_unreserved.fetch_min(unreserved, Ordering::Relaxed);
        }
        if unreserved > self.max_unreserved.load(Ordering::Relaxed) {
            self.max_unreserved.fetch_max(unreserved, Ordering::Relaxed);
        }
    }

    fn record_reserved_hoists(&self, count: usize) {
        if count > 0 {
            self.reserved_hoists
                .fetch_add(count as u64, Ordering::Relaxed);
        }
    }

    fn record_unreserved_skips(&self, count: usize) {
        if count > 0 {
            self.unreserved_skips
                .fetch_add(count as u64, Ordering::Relaxed);
        }
    }

    fn record_headroom_skip(&self) {
        self.headroom_skips.fetch_add(1, Ordering::Relaxed);
    }

    // At most one A2 per frame, so this never runs per draw.
    fn record_lighting_a2_skip(&self) {
        self.lighting_a2_skips.fetch_add(1, Ordering::Relaxed);
    }

    fn record_promoted(&self, promoted: usize) {
        if promoted > self.max_in_flight_promoted.load(Ordering::Relaxed) {
            self.max_in_flight_promoted
                .fetch_max(promoted, Ordering::Relaxed);
        }
    }

    fn snapshot(&self, frames: u64, reset_window: bool) -> StatsSnapshot {
        let (
            min_page_raw,
            max_page_count,
            min_unres_raw,
            max_unreserved,
            reserved_hoists,
            unreserved_skips,
            headroom_skips,
            lighting_a2_skips,
            max_in_flight_promoted,
        ) = if reset_window {
            (
                self.min_page_count.swap(u32::MAX, Ordering::Relaxed),
                self.max_page_count.swap(0, Ordering::Relaxed),
                self.min_unreserved.swap(u32::MAX, Ordering::Relaxed),
                self.max_unreserved.swap(0, Ordering::Relaxed),
                self.reserved_hoists.swap(0, Ordering::Relaxed),
                self.unreserved_skips.swap(0, Ordering::Relaxed),
                self.headroom_skips.swap(0, Ordering::Relaxed),
                self.lighting_a2_skips.swap(0, Ordering::Relaxed),
                self.max_in_flight_promoted.swap(0, Ordering::Relaxed),
            )
        } else {
            (
                self.min_page_count.load(Ordering::Relaxed),
                self.max_page_count.load(Ordering::Relaxed),
                self.min_unreserved.load(Ordering::Relaxed),
                self.max_unreserved.load(Ordering::Relaxed),
                self.reserved_hoists.load(Ordering::Relaxed),
                self.unreserved_skips.load(Ordering::Relaxed),
                self.headroom_skips.load(Ordering::Relaxed),
                self.lighting_a2_skips.load(Ordering::Relaxed),
                self.max_in_flight_promoted.load(Ordering::Relaxed),
            )
        };
        let (min_page_count, min_unreserved) = if max_page_count == 0 {
            (0, 0)
        } else {
            (
                if min_page_raw == u32::MAX {
                    max_page_count
                } else {
                    min_page_raw
                },
                if min_unres_raw == u32::MAX {
                    max_unreserved
                } else {
                    min_unres_raw
                },
            )
        };
        StatsSnapshot {
            frames,
            min_page_count,
            max_page_count,
            min_unreserved,
            max_unreserved,
            reserved_hoists,
            unreserved_skips,
            headroom_skips,
            lighting_a2_skips,
            max_in_flight_promoted,
        }
    }

    fn poll_report(&self) -> Option<StatsSnapshot> {
        let frames = self.frames.fetch_add(1, Ordering::Relaxed) + 1;
        let periodic = frames % STATS_INTERVAL == 0;
        let has_sample = self.max_page_count.load(Ordering::Relaxed) != 0;
        if periodic {
            if has_sample {
                self.first_frame_logged.store(true, Ordering::Relaxed);
            }
            return Some(self.snapshot(frames, true));
        }
        if has_sample
            && !self.first_frame_logged.load(Ordering::Relaxed)
            && self
                .first_frame_logged
                .compare_exchange(false, true, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            return Some(self.snapshot(frames, false));
        }
        None
    }
}

static TELEMETRY: Telemetry = Telemetry::new();

struct State {
    frame: Frame,
    timings: [u32; BUCKETS + 6],
    pops: usize,
    promoted: usize,
    hoisted: [usize; MAX_HOISTED],
    hoisted_len: usize,
    generation: u64,
    minute: Minute,
}

// Lock order is title queue, then STATE. No call into the title holds STATE.
// The render thread joins the whole batch before the next frame reset.
impl Default for State {
    fn default() -> Self {
        Self {
            frame: Frame::default(),
            timings: [0; BUCKETS + 6],
            pops: 0,
            promoted: 0,
            hoisted: [0; MAX_HOISTED],
            hoisted_len: 0,
            generation: 0,
            minute: Minute::default(),
        }
    }
}
static STATE: LazyLock<Mutex<State>> = LazyLock::new(Default::default);
static READY: Condvar = Condvar::new();
static EXTRA: LazyLock<Mutex<[Extra; 4]>> = LazyLock::new(Default::default);
// The free hook must recognize these records even outside a split frame.
static EXTRA_ADDRESSES: OnceLock<[usize; 4]> = OnceLock::new();

thread_local! {
    static ACTIVE: Cell<Active> = const { Cell::new(Active { part: Part::Whole, generation: 0, dil: None }) };
    static PROMOTED: Cell<(bool, u64)> = const { Cell::new((false, 0)) };
}

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn reset_frame(frame: Frame, report: bool) {
    let summary = {
        let mut s = state();
        let summary = report
            .then(|| {
                let s = &mut *s;
                s.minute.count(&s.frame, std::time::Instant::now(), &WAITS)
            })
            .flatten();
        s.reset_frame(frame);
        READY.notify_all();
        summary
    };
    if let Some(summary) = summary {
        tracing::info!("split recording, last {summary}");
    }
    if report && let Some(stats) = TELEMETRY.poll_report() {
        tracing::info!(
            "subrender schedule stats: frames={} page_count={}..{} unreserved={}..{} reserved_hoists={} unreserved_skips={} headroom_skips={} lighting_a2_skips={} max_promoted={}",
            stats.frames,
            stats.min_page_count,
            stats.max_page_count,
            stats.min_unreserved,
            stats.max_unreserved,
            stats.reserved_hoists,
            stats.unreserved_skips,
            stats.headroom_skips,
            stats.lighting_a2_skips,
            stats.max_in_flight_promoted,
        );
    }
}

fn is_extra(addr: usize) -> bool {
    EXTRA_ADDRESSES
        .get()
        .is_some_and(|records| records.contains(&addr))
}

#[derive(Clone, Copy)]
struct Active {
    part: Part,
    generation: u64,
    dil: Option<u8>,
}

impl Active {
    fn publish(self, update: impl FnOnce(&mut Frame)) {
        let mut s = state();
        if self.generation == s.generation {
            update(&mut s.frame);
            READY.notify_all();
        }
    }

    fn rt_complete(self, index: u32) {
        match (self.part, index) {
            (Part::A1, 1) => self.publish(|f| f.rt1_ready = true),
            (Part::A2, 4) => self.publish(|f| f.rt4_ready = true),
            _ => {}
        }
    }

    fn wait(self, gate: Gate, ready: impl Fn(&Frame) -> bool) -> Option<u8> {
        self.wait_for(gate, ORDER_WAIT_CAP, ready, |f| {
            if f.rt1_ready { f.dil } else { None }
        })
    }

    // Consume a publication under the same generation check as the wait.
    fn wait_for<T>(
        self,
        gate: Gate,
        cap: std::time::Duration,
        ready: impl Fn(&Frame) -> bool,
        consume: impl FnOnce(&mut Frame) -> Option<T>,
    ) -> Option<T> {
        let mut patience = Patience::default();
        let mut capped = false;
        let mut s = state();
        while self.generation == s.generation && !ready(&s.frame) {
            let Some(nap) = patience.nap(std::time::Instant::now(), cap) else {
                capped = true;
                break;
            };
            s = READY
                .wait_timeout(s, nap)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        let out = if self.generation == s.generation {
            consume(&mut s.frame)
        } else {
            None
        };
        drop(s);
        if let Some(started) = patience.started {
            WAITS.record(gate, started.elapsed());
        }
        if capped {
            WAITS.capped(gate, cap);
        }
        out
    }

    /// Holds Part C until Part A1 has exited (`a1_done`), unless `XIAOHU_LIGHTING_A1_SYNC=0`.
    /// While no worker has taken Part A1 from the ring, `unclaimed_cap` bounds the wait so a
    /// skipped A1 cannot hang. Once a worker takes Part A1 (`a1_claimed`), waits up to the
    /// multi-second `claimed_cap` failsafe measured from wait start so Part C never locks
    /// render targets while Part A1 is running or pending entry, yet can never wait beyond
    /// `claimed_cap`.
    fn wait_part_c_a1(
        self,
        unclaimed_cap: std::time::Duration,
        claimed_cap: std::time::Duration,
    ) -> bool {
        let count = A1_SYNC_WAITS.fetch_add(1, Ordering::Relaxed) + 1;
        static LOGGED: std::sync::Once = std::sync::Once::new();
        LOGGED.call_once(|| {
            tracing::info!(
                waits = count,
                "lighting split: holding Part C until Part A1 exits (XIAOHU_LIGHTING_A1_SYNC)"
            );
        });
        let mut timed_out_unclaimed = false;
        let mut timed_out_claimed = false;
        let mut patience = Patience::default();
        let mut s = state();
        while self.generation == s.generation && !s.frame.a1_done {
            let cap = if s.frame.a1_claimed {
                claimed_cap
            } else {
                unclaimed_cap
            };
            let Some(nap) = patience.nap(std::time::Instant::now(), cap) else {
                if s.frame.a1_claimed {
                    timed_out_claimed = true;
                } else {
                    timed_out_unclaimed = true;
                }
                break;
            };
            s = READY
                .wait_timeout(s, nap)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        drop(s);
        if let Some(started) = patience.started {
            WAITS.record(Gate::CStart, started.elapsed());
        }
        if timed_out_claimed || timed_out_unclaimed {
            WAITS.caps.fetch_add(1, Ordering::Relaxed);
        }
        if timed_out_claimed {
            let n = A1_CLAIMED_WAIT_TIMEOUTS.fetch_add(1, Ordering::Relaxed) + 1;
            static CLAIMED_WARNED: std::sync::Once = std::sync::Once::new();
            CLAIMED_WARNED.call_once(|| {
                tracing::warn!(
                    timeouts = n,
                    cap_ms = claimed_cap.as_millis() as u64,
                    "lighting split: Part C continued after failsafe cap because claimed Part A1 did not exit"
                );
            });
        } else if timed_out_unclaimed {
            let n = A1_WAIT_TIMEOUTS.fetch_add(1, Ordering::Relaxed) + 1;
            if n == 1 || (n >= 64 && n.is_power_of_two()) {
                tracing::warn!(
                    timeouts = n,
                    cap_ms = unclaimed_cap.as_millis() as u64,
                    "lighting split: Part C continued after cap because no worker took Part A1"
                );
            }
        }
        !(timed_out_unclaimed || timed_out_claimed)
    }

    // split_blocked keeps each producer ahead of its consumers in the queue.
    // Wait before entering the title so no consumer holds a title resource.
    fn enter(mut self) -> Exit {
        match self.part {
            Part::A2 => {
                self.dil = self.wait(Gate::A2Start, |f| {
                    f.a1_done || (f.rt1_ready && f.dil.is_some())
                });
            }
            Part::C => {
                if lighting_a1_sync_enabled() {
                    self.wait_part_c_a1(A1_WAIT_CAP, A1_CLAIMED_WAIT_CAP);
                } else {
                    self.wait(Gate::CStart, |f| f.rt1_ready || f.a1_done);
                }
            }
            Part::B => {
                self.wait(Gate::BStart, |f| f.ready_to_hoist(Part::B));
            }
            Part::WaterA => self.publish(|f| f.water_ready = true),
            Part::WaterB => {
                self.wait(Gate::WaterBStart, |f| f.water_ready);
            }
            _ => {}
        }
        Exit(ACTIVE.replace(self))
    }
}

/// The part that binds shared view table `block` first in the unsplit phase, if
/// it can still be recording when `part` asks for the table. The first bind of a
/// frame fills the table from the binding worker's own state and records its
/// transitions into that worker's list, so a later part must not get there first.
/// Read from the title's code: each part's binds, less those an earlier part has
/// finished before `part` starts.
fn binds_first(part: Part, block: usize) -> Option<Part> {
    match (part, block) {
        (Part::B, 0x2B | 0x34) => Some(Part::A2),
        (Part::C, 0x13..=0x15) => Some(Part::B),
        (Part::WaterB, 0x00 | 0x01 | 0x0B | 0x34) => Some(Part::WaterA),
        _ => None,
    }
}

/// Shared view tables that a later split part may sleep on at [`Gate::ViewTable`].
fn waited_view_table(block: usize) -> bool {
    matches!(block, 0x00 | 0x01 | 0x0B | 0x13..=0x15 | 0x2B | 0x34)
}

/// Publishes and notifies under [`STATE`] after a path writes shared view table
/// `block`. Acquiring `STATE` serializes against the sleeper's `written(block)`
/// check so a wakeup cannot be lost.
pub(crate) fn view_table_written(block: usize) {
    if !waited_view_table(block) {
        return;
    }
    let _s = state();
    READY.notify_all();
}

/// Runs `bind`, the bind of shared view table `block`, after any earlier part
/// that would have made the frame's first bind of it. A written table needs no
/// order. The caller holds no table lock.
pub(crate) fn bind_in_order(
    block: usize,
    written: impl Fn(usize) -> bool,
    bind: impl FnOnce() -> u64,
) -> u64 {
    if written(block) {
        return bind();
    }
    let active = ACTIVE.get();
    if let Some(first) = binds_first(active.part, block) {
        active.wait(Gate::ViewTable, |f| written(block) || f.done(first));
    }
    let result = bind();
    // Publish and notify under STATE on every path that may have written the
    // block, including a phase recorded whole, so a sleeping part wakes at once.
    view_table_written(block);
    result
}

struct Exit(Active);

impl Drop for Exit {
    fn drop(&mut self) {
        let current = ACTIVE.replace(self.0);
        match current.part {
            Part::A1 => current.publish(|f| f.a1_done = true),
            Part::A2 => current.publish(|f| {
                f.a2_done = true;
                f.past_46 = true;
            }),
            Part::B => current.publish(|f| f.b_done = true),
            Part::WaterA => current.publish(|f| f.water_a_done = true),
            _ => {}
        }
    }
}

fn skipped_unreserved(jobs: &[Job], min_us: u32) -> impl Iterator<Item = u32> + '_ {
    let start = usize::from(jobs.first().is_some_and(|j| j.go_flag));
    let slice = &jobs[start..];
    slice
        .iter()
        .enumerate()
        .take_while(|(_, j)| j.task != 0 && !j.go_flag)
        .filter(move |(i, j)| {
            *i > 0
                && j.ready
                && j.us >= min_us
                && j.reserved_left == 0
                && !split_blocked(&slice[..*i], j.part)
        })
        .map(|(_, j)| j.us)
}

impl State {
    fn reset_frame(&mut self, frame: Frame) {
        self.frame = frame;
        self.pops = 0;
        self.promoted = 0;
        self.hoisted_len = 0;
        self.generation = self.generation.wrapping_add(1);
    }

    fn take_hoisted(&mut self, task: usize) -> bool {
        let Some(idx) = self.hoisted[..self.hoisted_len]
            .iter()
            .position(|&entry| entry == task)
        else {
            return false;
        };
        self.hoisted.copy_within(idx + 1..self.hoisted_len, idx);
        self.hoisted_len -= 1;
        true
    }

    fn retain_hoisted_in_ring(&mut self, ring: &Ring<'_>) {
        let mut kept = 0;
        for i in 0..self.hoisted_len {
            let entry = self.hoisted[i];
            let live = (0..ring.count)
                .map(|idx| ring.entries[ring.slot(idx)])
                .take_while(|&task| task != 0)
                .any(|task| task == entry);
            if live {
                self.hoisted[kept] = entry;
                kept += 1;
            }
        }
        self.hoisted_len = kept;
    }

    fn finish_promoted(&mut self, promoted: bool, generation: u64) {
        if !promoted || generation != self.generation {
            return;
        }
        self.promoted = self.promoted.saturating_sub(1);
    }

    fn job(
        &self,
        task: usize,
        addr: usize,
        phase: Phase,
        base: usize,
        budget: TaskBudget,
        dependency_ready: bool,
    ) -> Job {
        let part = self.frame.part(addr);
        let est = estimate(part, phase, base);
        let us = self.timings[est.slot];
        Job {
            task,
            us: if us == 0 { est.seed } else { us },
            part,
            reserved_left: budget.reserved_left,
            go_flag: budget.go_flag,
            ready: addr != 0 && dependency_ready && self.frame.ready_to_hoist(part),
        }
    }

    fn claim_popped(&mut self, part: Part) {
        if part == Part::A1 && lighting_a1_sync_enabled() && !self.frame.a1_claimed {
            self.frame.a1_claimed = true;
            READY.notify_all();
        }
    }

    fn pop_with(
        &mut self,
        ring: &mut Ring<'_>,
        workers: usize,
        head_task: usize,
        head_job: Job,
        max_promoted: usize,
        lookahead: usize,
        telemetry: &Telemetry,
        job: impl Fn(&Self, usize) -> Job,
    ) -> (Part, bool) {
        self.pops += 1;
        if self.take_hoisted(head_task) {
            self.promoted += 1;
            telemetry.record_promoted(self.promoted);
            return (head_job.part, true);
        }
        if head_job.go_flag
            || !(2..=120).contains(&ring.count)
            || self.pops <= workers
            || self.promoted + self.hoisted_len >= max_promoted
        {
            return (head_job.part, false);
        }
        if lookahead == 0 {
            telemetry.record_headroom_skip();
            return (head_job.part, false);
        }

        let scan = ring.count.min(lookahead);
        let mut jobs = [Job::default(); CAP];
        let mut len = 0;
        for (i, dst) in jobs.iter_mut().take(scan).enumerate() {
            let task = ring.entries[ring.slot(i)];
            if task == 0 {
                break;
            }
            *dst = if i == 0 { head_job } else { job(self, task) };
            len += 1;
        }
        let jobs = &mut jobs[..len];
        let late_min = if head_job.ready {
            LATE_US.max(head_job.us.saturating_add(1))
        } else {
            1
        };
        let skipped_unres_us = skipped_unreserved(jobs, late_min).max();
        let picked = pick(jobs, lookahead);
        if let Some(unres_us) = skipped_unres_us
            && picked.is_none_or(|p| unres_us > p.us)
        {
            telemetry.record_unreserved_skips(1);
        }
        let Some(picked) = picked else {
            return (head_job.part, false);
        };
        for (i, job) in jobs.iter().enumerate() {
            ring.entries[ring.slot(i)] = job.task;
        }
        let was_hoisted = self.take_hoisted(picked.task);
        self.promoted += 1;
        telemetry.record_promoted(self.promoted);
        if !was_hoisted {
            telemetry.record_reserved_hoists(1);
        }
        (picked.part, true)
    }

    fn reorder_with(
        &mut self,
        ring: &mut Ring<'_>,
        workers: usize,
        batch: bool,
        headroom: Headroom,
        telemetry: &Telemetry,
        job: impl Fn(&Self, usize) -> Job,
    ) -> (bool, u64) {
        if batch {
            self.pops = 0;
        }
        if !ring.valid() || ring.count == 0 {
            if batch && ring.valid() {
                self.hoisted_len = 0;
            }
            return (false, self.generation);
        }
        if batch {
            self.retain_hoisted_in_ring(ring);
        }
        let head_task = ring.entries[ring.slot(0)];
        if head_task == 0 {
            return (false, self.generation);
        }
        telemetry.record_headroom(headroom);
        let head_job = job(self, head_task);
        // Keep `promoted + hoisted_len <= workers - 2` across overlapping batches
        // and late pops: `promoted` counts in-flight promoted workers and `hoisted_len`
        // counts batch-hoisted tasks still in the ring, preserving >= 2 strict FIFO
        // workers so earlier tasks always run and pass rank/pages down to later ranks.
        let max_promoted = workers.saturating_sub(2);
        let lookahead = headroom.lookahead(workers);
        if !batch {
            let (popped, promoted) = self.pop_with(
                ring,
                workers,
                head_task,
                head_job,
                max_promoted,
                lookahead,
                telemetry,
                job,
            );
            self.claim_popped(popped);
            return (promoted, self.generation);
        }

        if !(2..=120).contains(&ring.count) {
            return (false, self.generation);
        }
        if lookahead == 0 {
            telemetry.record_headroom_skip();
            return (false, self.generation);
        }
        let scan = ring.count.min(lookahead);
        let mut jobs = [Job::default(); CAP];
        let mut len = 0;
        for (i, dst) in jobs.iter_mut().take(scan).enumerate() {
            let task = ring.entries[ring.slot(i)];
            if task == 0 {
                break;
            }
            *dst = if i == 0 { head_job } else { job(self, task) };
            len += 1;
        }
        let jobs = &mut jobs[..len];
        let available_slots = max_promoted
            .saturating_sub(self.promoted + self.hoisted_len)
            .min(MAX_HOISTED.saturating_sub(self.hoisted_len));
        if available_slots == 0 {
            return (false, self.generation);
        }
        let unreserved_skips = skipped_unreserved(jobs, HEAVY_US).count();
        if unreserved_skips > 0 {
            telemetry.record_unreserved_skips(unreserved_skips);
        }
        let mut added = [0usize; MAX_HOISTED];
        let result = prioritize(
            jobs,
            available_slots,
            lookahead,
            &self.hoisted[..self.hoisted_len],
            &mut added[..MAX_HOISTED - self.hoisted_len],
        );
        if !result.rotated {
            return (false, self.generation);
        }
        let offset = self.hoisted_len;
        self.hoisted[offset..offset + result.added].copy_from_slice(&added[..result.added]);
        self.hoisted_len = offset + result.added;
        telemetry.record_reserved_hoists(result.added);
        for (i, job) in jobs.iter().enumerate() {
            ring.entries[ring.slot(i)] = job.task;
        }
        (false, self.generation)
    }

    fn reorder(
        &mut self,
        ring: &mut Ring<'_>,
        workers: usize,
        batch: bool,
        headroom: Headroom,
        job: impl Fn(&Self, usize) -> Job,
    ) -> (bool, u64) {
        self.reorder_with(ring, workers, batch, headroom, &TELEMETRY, job)
    }
}
