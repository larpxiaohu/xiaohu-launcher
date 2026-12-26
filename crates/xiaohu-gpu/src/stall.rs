//! What our threads are waiting for when the title stops making frames.
//!
//! Each thread that waits at one of our locks or conditions notes what it
//! waits for in a slot of its own ([`doing`]: a word, an address or number,
//! and since when), and puts back what it noted before when the wait ends.
//! The noting is a few atomic stores, made only where a thread is about to
//! block (a lock found held, a condition waited on), so it costs nothing
//! on the paths that do not wait.
//!
//! A thread of ours ([`start`]) looks at the frame count once a second.
//! When no frame has begun for `XIAOHU_STALL_S` seconds (20 by default; 0
//! turns it off) it says, once per stall, every slot that is not idle: the
//! thread (its id and name), what it waits for, where, and for how long;
//! and the state of the locks it can look at without waiting (the guards'
//! and the journal's: held or free, and the thread that last took each).
//! One run stopped for 4 min 30 s with nothing said; this says who waits for
//! whom.
//!
//! Before that, 3 s into a stand past boot, it says in two lines where the
//! card's queues are ([`crate::queuestand`]), and a second later whether
//! anything moved ([`stand`]): the title ends itself after 30 s, and a card
//! that stands without a driver reset leaves nothing else in the log.
//!
//! While the title starts, a frame may take a minute and nothing is wrong
//! (its pipelines are made), so there the heartbeat of the title's own
//! watchdog is looked at instead ([`watch_boot`]): it stands still only when
//! the watchdog is about to end the title, as it is fed while pipelines are
//! made. The same is said then, with every thread's stack, 10 s before it.

use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};

/// What a thread is doing, as noted in its slot.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
pub(crate) enum Doing {
    /// Nothing noted (running, or never waited).
    Nothing = 0,
    /// A kept thread with nothing to do (`crate::shadow`'s wide refresh).
    Idle,
    /// Waiting for the guards' lock (`crate::watch`).
    GuardsLock,
    /// Waiting for the write-watch journal's lock.
    JournalLock,
    /// Waiting to read title memory in place while the runtime changes its
    /// mapping (argument: the address).
    ReadingWait,
    /// The runtime waiting to change title memory's mapping until reads in
    /// place end (argument: the address).
    ChangeWait,
    /// Our handler of a write to a guarded block (argument: the address).
    Handler,
    /// Waiting for the card (a fence).
    CardWait,
    /// Waiting for the line of submissions sent ahead to move (a flight
    /// landed, joined, or the relay moved).
    LineWait,
    /// Waiting for the other threads' jobs of a wide refresh.
    WideWait,
    /// Waiting for a pipeline another thread makes.
    PipelineWait,
    /// Making a pipeline on this thread (a draw or dispatch waits for it).
    PipelineMake,
}

pub(crate) const DOING_COUNT: usize = 12;

impl Doing {
    pub(crate) fn from(n: u32) -> Doing {
        const ALL: [Doing; DOING_COUNT] = [
            Doing::Nothing,
            Doing::Idle,
            Doing::GuardsLock,
            Doing::JournalLock,
            Doing::ReadingWait,
            Doing::ChangeWait,
            Doing::Handler,
            Doing::CardWait,
            Doing::LineWait,
            Doing::WideWait,
            Doing::PipelineWait,
            Doing::PipelineMake,
        ];
        ALL.get(n as usize).copied().unwrap_or(Doing::Nothing)
    }

    pub(crate) const fn short_name(self) -> &'static str {
        match self {
            Doing::Nothing => "Nothing",
            Doing::Idle => "Idle",
            Doing::GuardsLock => "GuardsLock",
            Doing::JournalLock => "JournalLock",
            Doing::ReadingWait => "ReadingWait",
            Doing::ChangeWait => "ChangeWait",
            Doing::Handler => "Handler",
            Doing::CardWait => "CardWait",
            Doing::LineWait => "LineWait",
            Doing::WideWait => "WideWait",
            Doing::PipelineWait => "PipelineWait",
            Doing::PipelineMake => "PipelineMake",
        }
    }
}

/// Lock-free count of threads currently held in each [`Doing`] wait state
/// (excluding `Nothing` and `Idle`). Used on the cold hitch-log path without
/// opening thread handles or taking any lock.
pub(crate) fn held_counts() -> [u32; DOING_COUNT] {
    let mut counts = [0u32; DOING_COUNT];
    let taken = (TAKEN.load(Relaxed) as usize).min(SLOTS);
    for s in &SLOT[..taken] {
        let what = Doing::from(s.what.load(Relaxed));
        if !matches!(what, Doing::Nothing | Doing::Idle) {
            counts[what as usize] = counts[what as usize].saturating_add(1);
        }
    }
    counts
}

/// Threads with a slot at most; later ones note nothing.
const SLOTS: usize = 256;

/// A cache line of its own: only its thread writes it, and a slot shared
/// a line with two others before (each store of one thread took the line
/// from the others).
#[repr(align(64))]
struct Slot {
    /// The thread's id (0: free).
    thread: AtomicU32,
    what: AtomicU32,
    arg: AtomicU64,
    /// Milliseconds since the process's clock began, as [`COARSE`] had it.
    since: AtomicU64,
    /// Notes made ([`doing`]) and locks taken ([`took`]) by the thread
    /// (diagnostics; only the thread itself counts, with a plain store).
    #[cfg(feature = "diagnostics")]
    counts: [AtomicU64; 2],
}

static SLOT: [Slot; SLOTS] = [const {
    Slot {
        thread: AtomicU32::new(0),
        what: AtomicU32::new(0),
        arg: AtomicU64::new(0),
        since: AtomicU64::new(0),
        #[cfg(feature = "diagnostics")]
        counts: [const { AtomicU64::new(0) }; 2],
    }
}; SLOTS];

/// The process's clock in milliseconds ([`now_ms`]) as the thread that
/// watches for stalls last read it (every 100 ms): what a note stores,
/// with no clock read of its own. One run: 8,346 notes and 26,239 locks
/// taken a frame, each with a read of the clock.
static COARSE: AtomicU64 = AtomicU64::new(0);

/// [`COARSE`], or the clock itself while nothing keeps it (the watching
/// thread not started, or `XIAOHU_STALL_S=0`).
fn coarse() -> u64 {
    match COARSE.load(Relaxed) {
        0 => now_ms(),
        at => at,
    }
}
static TAKEN: AtomicU32 = AtomicU32::new(0);

thread_local! {
    /// This thread's slot (`u32::MAX`: none yet; `SLOTS`: none left).
    static MINE: std::cell::Cell<u32> = const { std::cell::Cell::new(u32::MAX) };
}

fn now_ms() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

fn thread_id() -> u32 {
    // SAFETY: a plain query.
    unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }
}

fn slot() -> Option<&'static Slot> {
    let i = MINE.try_with(|m| {
        if m.get() == u32::MAX {
            let i = TAKEN.fetch_add(1, Relaxed).min(SLOTS as u32);
            if (i as usize) < SLOTS {
                SLOT[i as usize].thread.store(thread_id(), Relaxed);
            }
            m.set(i);
        }
        m.get()
    });
    i.ok().and_then(|i| SLOT.get(i as usize))
}

/// What [`doing`] returns: puts the slot back as it was when dropped.
pub(crate) struct Noted {
    before: Option<(u32, u64, u64)>,
    /// The profiler's zone of it (`xiaohu_tracy`).
    #[allow(dead_code)]
    zone: xiaohu_tracy::Zone,
}

/// The profiler's zone of `what`.
fn zone(what: Doing) -> xiaohu_tracy::Zone {
    use xiaohu_tracy::location as at;
    if !xiaohu_tracy::connected() {
        return xiaohu_tracy::Zone::off();
    }
    xiaohu_tracy::Zone::at(match what {
        Doing::Nothing => return xiaohu_tracy::Zone::off(),
        Doing::Idle => at!("idle"),
        Doing::GuardsLock => at!("wait: the guards' lock"),
        Doing::JournalLock => at!("wait: the write-watch journal's lock"),
        Doing::ReadingWait => at!("wait: reading in place while the mapping changes"),
        Doing::ChangeWait => at!("wait: a mapping change until reads in place end"),
        Doing::Handler => at!("guard fault: a write to a guarded block"),
        Doing::CardWait => at!("wait: the card (a fence)"),
        Doing::LineWait => at!("wait: the line of flights"),
        Doing::WideWait => at!("wait: the other threads' refresh jobs"),
        Doing::PipelineWait => at!("pipeline: wait for another thread's"),
        Doing::PipelineMake => at!("pipeline: make here"),
    })
}

impl Drop for Noted {
    fn drop(&mut self) {
        if let (Some((what, arg, since)), Some(s)) = (self.before, slot()) {
            s.what.store(what, Relaxed);
            s.arg.store(arg, Relaxed);
            s.since.store(since, Relaxed);
        }
    }
}

/// Notes in this thread's slot that it is doing `what` (at `arg`) until
/// what this returns is dropped: plain stores into the thread's own cache
/// line, the time from [`COARSE`].
pub(crate) fn doing(what: Doing, arg: u64) -> Noted {
    let zone = zone(what);
    let Some(s) = slot() else {
        return Noted { before: None, zone };
    };
    #[cfg(feature = "diagnostics")]
    s.counts[0].store(s.counts[0].load(Relaxed) + 1, Relaxed);
    let before = (s.what.load(Relaxed), s.arg.load(Relaxed), s.since.load(Relaxed));
    s.arg.store(arg, Relaxed);
    s.since.store(coarse(), Relaxed);
    s.what.store(what as u32, Relaxed);
    Noted { before: Some(before), zone }
}

/// Diagnostics: notes made ([`doing`]) and locks taken ([`took`]) since
/// the last call, all threads: summed from the slots.
#[cfg(feature = "diagnostics")]
pub(crate) fn notes() -> [u64; 2] {
    static LAST: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    let taken = (TAKEN.load(Relaxed) as usize).min(SLOTS);
    std::array::from_fn(|i| {
        let all: u64 = SLOT[..taken].iter().map(|s| s.counts[i].load(Relaxed)).sum();
        all.saturating_sub(LAST[i].swap(all, Relaxed))
    })
}

/// The thread that last took a lock of [`crate::watch`] (0 the guards', 1
/// the journal's), and when ([`COARSE`]).
pub(crate) static TAKER: [[AtomicU64; 2]; 2] = [const { [const { AtomicU64::new(0) }; 2] }; 2];

/// This thread took lock `which` of [`TAKER`]. Stored only where it
/// changes: a thread that takes the lock again and again within the same
/// tenth of a second reads the line and leaves it shared.
pub(crate) fn took(which: usize) {
    #[cfg(feature = "diagnostics")]
    if let Some(s) = slot() {
        s.counts[1].store(s.counts[1].load(Relaxed) + 1, Relaxed);
    }
    let (thread, at) = (u64::from(thread_id()), coarse());
    if TAKER[which][0].load(Relaxed) != thread {
        TAKER[which][0].store(thread, Relaxed);
    }
    if TAKER[which][1].load(Relaxed) != at {
        TAKER[which][1].store(at, Relaxed);
    }
}

/// The seconds without a new frame after which the stall is said
/// (`XIAOHU_STALL_S`, 20 by default; 0: never).
fn after_s() -> u64 {
    static S: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *S.get_or_init(|| parse_stall_s(std::env::var("XIAOHU_STALL_S").ok().as_deref()))
}

/// The stacks' reason at the `said`-th report of one stall at `frame`: the
/// first report and the second, so a stall that ends before three times
/// `XIAOHU_STALL_S` - a tester's 20.7 s gap on a 20 s threshold, whose
/// submitting thread sat between submissions while a DirectStorage thread
/// held the guards' lock - still dumps every thread's stack, which names the
/// waiter behind the lock and not only the victim. [`stacks`] keeps it once
/// per run either way, so the first report dumps only past the boot's first
/// frames (`BOOT_FRAMES`): a long first start waits 20 s at frame 1 to 4
/// (111 of 1084 bench logs at frame 1), and dumping there would spend the
/// one dump before a stall in play.
fn stack_reason(said: u32, frame: u64) -> Option<&'static str> {
    match said {
        1 if frame > BOOT_FRAMES => Some("no frame for a while"),
        2 => Some("still no frame"),
        _ => None,
    }
}

/// Frames begun while the title boots, before a first-report stall is one
/// worth the run's stack dump (see [`stack_reason`]).
const BOOT_FRAMES: u64 = 4;

/// Seconds without a frame after which the queues are looked at ([`stand`]).
const STAND_S: u64 = 3;

/// Stands said in a run at most: a load on a slow disk may bring several.
const STANDS: u32 = 8;

/// The look due `s` seconds into a stand at `frame` of which `looks` were
/// taken: the first after [`STAND_S`], the second a second later. None while
/// the title boots, nor once [`STANDS`] stands were said.
fn stand_due(s: u64, frame: u64, looks: u32, stands: u32) -> bool {
    frame > BOOT_FRAMES && looks < 2 && s >= STAND_S + u64::from(looks) && (looks == 1 || stands < STANDS)
}

/// Where the title keeps the heartbeat of its watchdog (0: not known).
static HEARTBEAT: AtomicUsize = AtomicUsize::new(0);

/// Seconds the heartbeat stands still, with the title in its first frames,
/// before that is said. The watchdog ends the title at 30.
const BOOT_QUIET_S: u64 = 20;

/// What is due once the heartbeat stood still for `quiet` seconds, `done`
/// steps of it done: two looks at the queues a second apart (0 and 1), then
/// the report with the stacks (2).
fn boot_due(quiet: u64, done: u32) -> bool {
    done < 3 && quiet >= BOOT_QUIET_S - 2 + u64::from(done)
}

/// The start of the title as its watchdog sees it.
struct Boot {
    beat: u64,
    since: std::time::Instant,
    /// Steps done of this standstill ([`boot_due`]); 3 ends it for the run.
    done: u32,
    look: Option<crate::queuestand::Look>,
}

impl Boot {
    fn new() -> Self {
        Self { beat: 0, since: std::time::Instant::now(), done: 0, look: None }
    }

    /// The heartbeat reads `beat` at `now`: how many seconds it has stood
    /// still. 0 (the title has not begun) and any change start anew.
    fn quiet(&mut self, beat: u64, now: std::time::Instant) -> u64 {
        if beat == 0 || beat != self.beat {
            (self.beat, self.since) = (beat, now);
            if self.done < 3 {
                (self.done, self.look) = (0, None);
            }
        }
        now.saturating_duration_since(self.since).as_secs()
    }

    /// One look, ten a second, while the title is in its first frames.
    fn step(&mut self, frame: u64) {
        let at = HEARTBEAT.load(Relaxed);
        if at == 0 || frame > BOOT_FRAMES || self.done >= 3 {
            return;
        }
        // SAFETY: the aligned 8-byte heartbeat in the mapped image of this
        // build ([`watch_boot`]), which the run never unmaps.
        let beat = unsafe { (*(at as *const AtomicU64)).load(Relaxed) };
        let quiet = self.quiet(beat, std::time::Instant::now());
        if !boot_due(quiet, self.done) {
            return;
        }
        self.done += 1;
        let why = format!("the title stands still for {quiet} s while it starts (frame {frame})");
        if self.done < 3 {
            self.look = stand(&why, self.look);
            return;
        }
        say(&format!("{why}; its own watchdog ends it after 30 s"));
        if let Some(dump) = STACKS.get() {
            // Apart from the dump of a stall in play ([`stacks`]), which a
            // start that goes on after all may still need.
            tracing::warn!("stall: every thread's stack follows (said once while the title starts)");
            dump();
        }
    }
}

/// Watches the title from before its first frame: `heartbeat` is where it
/// keeps its watchdog's (`xiaohu_loader::watchdog_heartbeat`), in an image
/// that stays mapped. Off with `XIAOHU_STALL_S=0`.
pub fn watch_boot(heartbeat: usize) {
    HEARTBEAT.store(heartbeat, Relaxed);
    start();
}

/// Says where the queues stand, and `why` that is looked at; with `before`,
/// the look a second earlier, whether they moved since, and if not, the
/// oldest submission in the air.
fn stand(why: &str, before: Option<crate::queuestand::Look>) -> Option<crate::queuestand::Look> {
    let look = crate::host::stand_look()?;
    match before {
        None => {
            tracing::warn!("stand: {why}; {}", look.numbers());
            tracing::warn!("stand: {}; {}", look.verdict(), crate::host::submitting_now());
        }
        Some(before) if before.finished != look.finished => {
            tracing::warn!("stand: a second later the card has moved on; {}", look.numbers());
        }
        Some(_) => {
            tracing::warn!(
                "stand: a second later nothing has moved; {}{}",
                if look.card_busy() { "" } else { "the card has nothing of ours to do; " },
                crate::host::stand_flights()
            );
            for line in crate::queue::held_report() {
                tracing::warn!("  stand: {line}");
            }
        }
    }
    Some(look)
}

/// `XIAOHU_STALL_S`'s value in seconds, 20 when unset or not a number.
/// Trimmed like the other env numbers: `set XIAOHU_STALL_S=0 && ...` in
/// cmd keeps the space, and a padded `0` must still turn the watcher off.
fn parse_stall_s(value: Option<&str>) -> u64 {
    value.and_then(|v| v.trim().parse().ok()).unwrap_or(20)
}

#[cfg(test)]
mod tests {
    use super::{BOOT_FRAMES, Boot, STAND_S, STANDS, boot_due, parse_stall_s, stack_reason, stall_dir, stand_due};

    /// The start's standstill is said in three steps, all of them before the
    /// watchdog's 30 s.
    #[test]
    fn a_standstill_of_the_start_is_said_before_the_watchdog_ends_it() {
        let due: Vec<u64> = (0..4).map(|done| (0..60).find(|&s| boot_due(s, done)).unwrap_or(0)).collect();
        assert_eq!(due, [18, 19, 20, 0]);
    }

    /// A heartbeat that moves (the title's own, or fed while pipelines are
    /// made) or has not begun is no standstill.
    #[test]
    fn only_a_heartbeat_that_stands_still_counts() {
        let mut boot = Boot::new();
        let start = boot.since;
        let at = |boot: &mut Boot, beat, s| boot.quiet(beat, start + std::time::Duration::from_secs(s));
        assert_eq!(at(&mut boot, 0, 100), 0, "not begun");
        assert_eq!(at(&mut boot, 0, 200), 0);
        assert_eq!(at(&mut boot, 7, 201), 0, "begun");
        assert_eq!(at(&mut boot, 7, 219), 18);
        boot.done = 2;
        assert_eq!(at(&mut boot, 8, 220), 0, "moved");
        assert_eq!(boot.done, 0, "the next standstill is said from its first step");
        assert_eq!(at(&mut boot, 8, 240), 20);
        boot.done = 3;
        assert_eq!(at(&mut boot, 9, 241), 0);
        assert_eq!(boot.done, 3, "the report comes once a run");
    }

    /// Two looks a stand, a second apart, none at boot; a run's last stand
    /// still gets its second look.
    #[test]
    fn a_stand_is_looked_at_twice() {
        let frame = BOOT_FRAMES + 1;
        assert!(!stand_due(STAND_S - 1, frame, 0, 0));
        assert!(stand_due(STAND_S, frame, 0, 0));
        assert!(!stand_due(STAND_S, frame, 1, 1));
        assert!(stand_due(STAND_S + 1, frame, 1, 1));
        assert!(!stand_due(STAND_S + 9, frame, 2, 1));
        assert!(!stand_due(STAND_S, BOOT_FRAMES, 0, 0));
        assert!(!stand_due(STAND_S, frame, 0, STANDS));
        assert!(stand_due(STAND_S + 1, frame, 1, STANDS));
    }

    #[test]
    fn a_program_started_without_the_launcher_has_a_stall_log_too() {
        let run = std::path::Path::new("run");
        assert_eq!(stall_dir(Some(run), None), Some(run.to_path_buf()));
        // The run's folder is the variable's one, read as the settings are (quotes, a relative path).
        assert_eq!(stall_dir(Some(run), Some("\"run\"".into())), Some(run.to_path_buf()));
        assert_eq!(stall_dir(None, Some("named".into())), Some("named".into()));
        assert_eq!(stall_dir(None, Some("".into())), None);
        assert_eq!(stall_dir(None, None), None);
    }

    #[test]
    fn parse_stall_s_reads_a_padded_number_and_defaults_to_20() {
        assert_eq!(parse_stall_s(None), 20);
        assert_eq!(parse_stall_s(Some("30")), 30);
        assert_eq!(parse_stall_s(Some(" 30 ")), 30);
        assert_eq!(parse_stall_s(Some("0 ")), 0); // padded 0 still disables: start() checks == 0
        assert_eq!(parse_stall_s(Some("soon")), 20);
        assert_eq!(parse_stall_s(Some("-1")), 20);
    }

    /// The first report dumps the stacks as well as the second, so a stall
    /// that ends between `XIAOHU_STALL_S` and three times it still names what
    /// the threads were waiting on; after the second there is nothing new to
    /// dump (`stacks` is once per run). A first report while the title boots
    /// does not spend the run's one dump; a second one still does.
    #[test]
    fn both_stall_reports_dump_the_stacks_and_later_ones_do_not() {
        assert_eq!(stack_reason(1, 1324), Some("no frame for a while"));
        assert_eq!(stack_reason(2, 1324), Some("still no frame"));
        assert_eq!(stack_reason(3, 1324), None);
        assert_eq!(stack_reason(0, 1324), None);
        assert_eq!(stack_reason(1, 1), None);
        assert_eq!(stack_reason(1, BOOT_FRAMES), None);
        assert_eq!(stack_reason(1, BOOT_FRAMES + 1), Some("no frame for a while"));
        assert_eq!(stack_reason(2, 1), Some("still no frame"));
    }
}

/// Starts the thread that watches for stalls, once.
pub(crate) fn start() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    if after_s() == 0 {
        return;
    }
    ONCE.call_once(|| {
        COARSE.store(now_ms(), Relaxed);
        let _ = std::thread::Builder::new().name("xiaohu-stall".into()).spawn(|| {
            let mut frame = crate::frame::current();
            let mut since = std::time::Instant::now();
            // Said at the time, and once more at three times it (what
            // moved between the two tells a slow wait from a stuck one).
            let mut said = 0u32;
            // This stand's looks at the queues, the last one, and the run's stands.
            let (mut looks, mut look, mut stands) = (0u32, None, 0u32);
            let mut boot = Boot::new();
            loop {
                let slept = std::time::Instant::now();
                std::thread::sleep(std::time::Duration::from_millis(100));
                COARSE.store(now_ms(), Relaxed);
                if slept.elapsed() > std::time::Duration::from_secs(1) {
                    // The PC slept or a debugger held the process: nobody
                    // stood still, the clock starts anew.
                    since = std::time::Instant::now();
                    (looks, look) = (0, None);
                    boot.since = since;
                    if boot.done < 3 {
                        // The look taken before is no longer "a second ago".
                        (boot.done, boot.look) = (0, None);
                    }
                }
                crate::host::tick();
                let now = crate::frame::current();
                boot.step(now);
                if now == 0 {
                    // Nothing is late before the title's first frame.
                    since = std::time::Instant::now();
                    continue;
                }
                if now != frame {
                    (frame, since, said) = (now, std::time::Instant::now(), 0);
                    (looks, look) = (0, None);
                    continue;
                }
                let s = since.elapsed().as_secs();
                if stand_due(s, frame, looks, stands) {
                    stands += u32::from(looks == 0);
                    looks += 1;
                    look = stand(&format!("no frame begun for {s} s (frame {frame})"), look);
                }
                if (said == 0 && s >= after_s()) || (said == 1 && s >= 3 * after_s()) {
                    said += 1;
                    say(&format!("no frame begun for {s} s (frame {frame})"));
                    if let Some(reason) = stack_reason(said, frame) {
                        stacks(reason);
                    }
                }
            }
        });
    });
}

/// What prints every thread's stack (`xiaohu_loader::dump_stacks`,
/// [`stacks_with`]).
static STACKS: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// Keeps `dump` for [`stacks`].
pub(crate) fn stacks_with(dump: fn()) {
    let _ = STACKS.set(dump);
}

/// Every thread's stack, once per run: where each thread waits during a
/// stall (at a lock of ours, the title's, or in the system). At the first
/// report of a stall past boot (`stack_reason`), `XIAOHU_STALL_S` without a
/// frame, and at the second, three times it (a no-op when the first
/// dumped): a
/// title that has stopped for good says nothing else, and no debugger
/// attaches from outside under Proton. `XIAOHU_STACKS` (diagnostics
/// builds) prints them at set times instead.
fn stacks(why: &str) {
    static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let Some(dump) = STACKS.get() else { return };
    if DONE.swap(true, Relaxed) {
        return;
    }
    tracing::warn!("stall: {why}; every thread's stack follows (said once)");
    dump();
}

/// What thread `id` noted that it waits for ([`doing`]), and at what.
pub(crate) fn noted_by(id: u32) -> Option<(&'static str, u64)> {
    let taken = (TAKEN.load(Relaxed) as usize).min(SLOTS);
    let slot = SLOT[..taken].iter().find(|s| s.thread.load(Relaxed) == id)?;
    let what = Doing::from(slot.what.load(Relaxed));
    let waits = !matches!(what, Doing::Nothing | Doing::Idle);
    waits.then(|| (what.short_name(), slot.arg.load(Relaxed)))
}

/// The name a thread was given (`SetThreadDescription`), if any.
pub(crate) fn name_of(thread: u32) -> String {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{GetThreadDescription, OpenThread, THREAD_QUERY_LIMITED_INFORMATION};
    // SAFETY: a handle opened and closed here; the description is the
    // system's string, freed with `LocalFree`.
    unsafe {
        let handle = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, thread);
        if handle.is_null() {
            return String::new();
        }
        let mut text: *mut u16 = std::ptr::null_mut();
        let ok = GetThreadDescription(handle, &mut text) >= 0 && !text.is_null();
        let mut name = String::new();
        if ok {
            let mut n = 0;
            while *text.add(n) != 0 && n < 256 {
                n += 1;
            }
            name = String::from_utf16_lossy(std::slice::from_raw_parts(text, n));
            windows_sys::Win32::Foundation::LocalFree(text.cast());
        }
        CloseHandle(handle);
        name
    }
}

/// The folder `stalls.log` goes to: the run's data folder (`run`), where the
/// marker files of a hang lie too. The launcher names it in `XIAOHU_DATA_DIR`
/// (`named`); a program started directly has it in no variable.
fn stall_dir(
    run: Option<&std::path::Path>,
    named: Option<std::ffi::OsString>,
) -> Option<std::path::PathBuf> {
    run.map(std::path::Path::to_path_buf)
        .or_else(|| named.filter(|dir| !dir.is_empty()).map(std::path::PathBuf::from))
}

/// Says what every thread with a slot is waiting for, and the locks'
/// state, under `why`.
pub(crate) fn say(why: &str) {
    let now = now_ms();
    let taken = (TAKEN.load(Relaxed) as usize).min(SLOTS);
    let mut lines = Vec::new();
    let mut idle = 0;
    for s in &SLOT[..taken] {
        let what = Doing::from(s.what.load(Relaxed));
        match what {
            Doing::Nothing => continue,
            Doing::Idle => {
                idle += 1;
                continue;
            }
            _ => {}
        }
        let thread = s.thread.load(Relaxed);
        let arg = s.arg.load(Relaxed);
        let at = format!("at {arg:#x}");
        lines.push(format!(
            "thread {thread} \"{}\": {what:?} {at} for {} ms",
            name_of(thread),
            now.saturating_sub(s.since.load(Relaxed))
        ));
    }
    // What waiting queues hold: a title thread may wait for a fence whose
    // signal a queue holds behind a wait (`crate::queue::held_report`).
    let queues = crate::queue::held_report();
    let locks = crate::watch::locks_state();
    let taker = |w: usize| {
        let (t, at) = (TAKER[w][0].load(Relaxed), TAKER[w][1].load(Relaxed));
        format!("last taken by thread {t} \"{}\" {} ms ago", name_of(t as u32), now.saturating_sub(at))
    };
    let head = format!(
        "stall: {why}; {}; {} threads of ours noted a wait ({idle} more idle); guards' lock {} ({}), journal's {} ({}); {}",
        crate::host::submitting_now(),
        lines.len(),
        if locks.0 { "held" } else { "free" },
        taker(0),
        if locks.1 { "held" } else { "free" },
        taker(1),
        locks.2
    );
    // Into a file of its own first (`stalls.log` in the data folder):
    // if what stopped the title is the log itself (a writer that no
    // longer reads the output), the lines below never come out.
    #[cfg(test)]
    let dir = xiaohu_core::test_home::current().map(|h| h.join("data"));
    #[cfg(not(test))]
    let dir = stall_dir(crate::dred_after_hang::data_dir(), std::env::var_os("XIAOHU_DATA_DIR"));
    if let Some(dir) = dir {
        use std::io::Write;
        if let Ok(mut file) =
            std::fs::OpenOptions::new().create(true).append(true).open(dir.join("stalls.log"))
        {
            let _ = writeln!(file, "{head}");
            for line in lines.iter().chain(&queues) {
                let _ = writeln!(file, "  {line}");
            }
        }
    }
    tracing::warn!("{head}");
    for line in lines.iter().chain(&queues) {
        tracing::warn!("  stall: {line}");
    }
}
