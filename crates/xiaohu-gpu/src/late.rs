//! Diagnostic, `XIAOHU_LATE_FRAMES` (off): names what a late frame waited for,
//! one line each, where [`crate::long_frames`] can only say "unnamed".
//!
//! The title hands a frame on from its update thread to its render thread to
//! its submit thread. Each of the three leaves a mark as it begins its part
//! ([`mark`]). A thread of ours looks at the marks every 2 ms. When one of them
//! stays out (over 1.35 times the usual, and 5 ms), it looks at the threads
//! themselves until the mark comes: the stack of each of the three, whether it
//! used a processor since the look before, what it noted it waits for
//! ([`crate::stall`]), and the threads of the game that work the most meanwhile.
//! If the picture then comes late, a line says
//!
//! - whose part was late first, since when and by how much. What came behind it
//!   is only its echo; a frame held up behind the card shows itself in the same
//!   way, by the render or submit thread that waits for the fence;
//! - in how many looks that thread stood in a call of the system and in which,
//!   ran, or had work and got no processor;
//! - from where, innermost first: `ntdll.dll!NtWaitFor...` and the like by
//!   name, the title and ourselves by offset (the build's symbols give ours a
//!   name);
//! - what the other two did, and who worked meanwhile;
//! - where it had no processor: how many threads of other programs ran. Of
//!   those Windows' own are named, others are not: a log may be sent away.
//!
//! A look that no late picture follows is thrown away. Every [`CONTROL`]th
//! frame is looked at without a cause, at the age at which looks begin less
//! half a frame, and its places are counted apart: a place that is as frequent
//! there is where the thread always stands, no reason.
//!
//! Off: one relaxed load at each mark. On: a thread that wakes 500 times a
//! second; a look stops one thread at a time for as long as its stack takes to
//! copy (some 20 us), and only in a frame that is late already, or one of
//! [`CONTROL`].

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::Duration;

use crate::hitch_more::Role;

const POLL: Duration = Duration::from_millis(2);
const ROLES: usize = 3;
const NAMES: [&str; ROLES] = ["update", "render", "submit"];
/// Frames the usual is taken from, and needed for it.
const KEPT: usize = 32;
const ENOUGH: usize = 16;
/// Looks into one late stretch.
const MOST_LOOKS: usize = 64;
/// So long after the last mark was out, a stretch is over: the frame that was
/// late at the update thread is at the submit thread two or three frames later.
const OVER_US: u64 = 80_000;
/// One frame of so many is looked at without a cause.
const CONTROL: u64 = 199;
/// Lines in a session.
const MOST_LINES: u32 = 600;
/// The sum is said so often.
const SUM_EVERY_US: u64 = 60_000_000;
/// The threads of the process are listed anew so often.
const LIST_EVERY_US: u64 = 10_000_000;
/// Frames of a stack that are kept, and said.
const DEEP: usize = 40;
const SAID: usize = 12;
/// A thread that used less of a processor than this between two looks stood.
const STOOD: f64 = 0.15;
/// Threads whose work is told beside the three.
const BUSY: usize = 3;

/// What the program gives this crate to look with (`xiaohu_loader`): the stack
/// of a thread, innermost first, and the count written; every thread of the
/// process; the name of a place in the code.
#[derive(Clone, Copy)]
pub struct Eyes {
    pub stack_of: fn(u32, &mut [u64]) -> usize,
    pub threads: fn() -> Vec<u32>,
    pub name_at: fn(usize) -> String,
}

static EYES: OnceLock<Eyes> = OnceLock::new();

/// Call it before the title runs.
pub fn look_with(eyes: Eyes) {
    let _ = EYES.set(eyes);
}

/// `crate::host::now_us` of the last mark of each; 0: none.
static MARKS: [AtomicU64; ROLES] = [const { AtomicU64::new(0) }; ROLES];
static FRAME: AtomicU64 = AtomicU64::new(0);
/// A world is on the screen, and the title does not hold the game.
static WORLD: AtomicBool = AtomicBool::new(false);

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let asked = crate::perf_flags::opt_in_with_alias("XIAOHU_LATE_FRAMES", "VICTORY_LATE_FRAMES");
        let on = asked && EYES.get().is_some();
        if asked {
            tracing::info!(on, "late frames: each is looked into (XIAOHU_LATE_FRAMES)");
        }
        on && std::thread::Builder::new()
            .name("xiaohu-late".into())
            .spawn(watch)
            .is_ok()
    })
}

/// The calling thread, the title's for `role`, begins its part of a frame.
#[inline]
pub(crate) fn mark(role: Role) {
    if on() {
        MARKS[role as usize].store(crate::host::now_us().max(1), Relaxed);
    }
}

/// The title presented `frame`.
pub(crate) fn presented(frame: u64, world: bool) {
    if on() {
        crate::hitch_more::title_thread(Role::Submit);
        WORLD.store(world, Relaxed);
        FRAME.store(frame, Relaxed);
        mark(Role::Submit);
    }
}

/// How one of the three goes on.
#[derive(Clone, Copy, Debug)]
struct Pace {
    last: u64,
    times: [u32; KEPT],
    seen: usize,
    usual_us: Option<u64>,
}

impl Pace {
    const NEW: Pace = Pace {
        last: 0,
        times: [0; KEPT],
        seen: 0,
        usual_us: None,
    };

    /// The mark as it is now: the time since the one before, if it is a new one.
    fn step(&mut self, at: u64) -> Option<u64> {
        if at == self.last {
            return None;
        }
        let took = at.saturating_sub(std::mem::replace(&mut self.last, at));
        if took == at {
            return None;
        }
        self.times[self.seen % KEPT] = u32::try_from(took).unwrap_or(u32::MAX);
        self.seen += 1;
        let n = self.seen.min(KEPT);
        if n >= ENOUGH {
            let mut sorted = self.times;
            let (_, middle, _) = sorted[..n].select_nth_unstable(n / 2);
            self.usual_us = Some(u64::from(*middle));
        }
        Some(took)
    }

    /// From when on the next mark is late, and since when it is awaited.
    fn due(&self) -> Option<(u64, u64)> {
        let usual = self.usual_us.filter(|_| self.last != 0)?;
        Some((self.last + late_from(usual), self.last + usual))
    }
}

fn late_from(usual_us: u64) -> u64 {
    (usual_us * 27 / 20).max(usual_us + 5_000)
}

/// One thread in one look.
#[derive(Clone, Copy, Debug)]
struct Seen {
    stack: [u64; DEEP],
    deep: usize,
    /// The part of a processor it had since the look before; `None`: the first.
    ran: Option<f64>,
    noted: Option<(&'static str, u64)>,
}

impl Seen {
    const NONE: Seen = Seen {
        stack: [0; DEEP],
        deep: 0,
        ran: None,
        noted: None,
    };

    fn stack(&self) -> &[u64] {
        &self.stack[..self.deep]
    }
}

#[derive(Clone, Copy, Debug)]
struct Look {
    at: u64,
    roles: [Seen; ROLES],
}

/// A thread beside the three that worked while they were late.
#[derive(Clone, Copy, Debug)]
struct Worker {
    tid: u32,
    /// Of a processor, over all looks, in microseconds.
    ran_us: f64,
    seen: Seen,
}

/// Work and waits that are counted anyway, from the first look to the end.
const COUNTED: [&str; 9] = [
    "work on submissions",
    "storage reads by all readers",
    "heaps made on a frame thread",
    "pipelines waited for",
    "waiting for the card",
    "asleep for Reflex",
    "streamed textures made",
    "heaps that took long on any thread",
    "calls of Present",
];

/// The last two of [`COUNTED`], which nobody else sums up.
#[derive(Clone, Copy)]
pub(crate) enum Count {
    SlowHeaps,
    PresentCalls,
}
static COUNTS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// `us` more of `what`; nothing with the switch off.
pub(crate) fn add(what: Count, us: u64) {
    if on() {
        COUNTS[what as usize].fetch_add(us, Relaxed);
    }
}

/// In microseconds, since the start.
fn counted() -> [u64; COUNTED.len()] {
    let seen = crate::hitch_light::Snap::now();
    [
        crate::host::submissions_worked_us(),
        crate::loadwatch::storage_busy_us(),
        seen.heaps_us,
        seen.pipelines_blocked_us,
        seen.card_wait_us,
        crate::loadwatch::reflex_slept_so_far(),
        crate::mips::streamed_so_far().1,
        COUNTS[Count::SlowHeaps as usize].load(Relaxed),
        COUNTS[Count::PresentCalls as usize].load(Relaxed),
    ]
}

/// From the first mark that stayed out until all went on again.
struct Stretch {
    /// [`counted`] as it began, and as the last mark that was out had come.
    counted: [[u64; COUNTED.len()]; 2],
    looks: Vec<Look>,
    workers: Vec<Worker>,
    /// By role, its longest time between two marks: since when the later one
    /// was awaited, when it came, and how much over the usual.
    out: [Option<(u64, u64, u64)>; ROLES],
    /// The longest picture that was late: its frame, time and the usual.
    late: Option<(u64, u64, u64)>,
    /// The last moment at which any mark was out.
    last_out: u64,
    others: Option<crate::threads_look::Others>,
}

impl Stretch {
    fn new(now: u64) -> Stretch {
        Stretch {
            counted: [[0; COUNTED.len()]; 2],
            looks: Vec::with_capacity(MOST_LOOKS),
            workers: Vec::new(),
            out: [None; ROLES],
            late: None,
            last_out: now,
            others: None,
        }
    }

    /// `role`'s mark came at `at`, `took` behind the one before.
    fn came(&mut self, role: usize, at: u64, took: u64, usual: u64, frame: u64) {
        let over = took.saturating_sub(usual);
        if self.out[role].is_none_or(|(_, _, most)| over > most) {
            self.out[role] = Some((at - over, at, over));
        }
        let picture = role == Role::Submit as usize && took >= late_from(usual);
        if picture && self.late.is_none_or(|(_, most, _)| took > most) {
            self.late = Some((frame, took, usual));
        }
    }

    /// Whose part was late first: of those that lost half of what the picture
    /// lost, the one that was awaited the longest ago.
    fn first(&self) -> usize {
        let lost = self.late.map_or(0, |(_, took, usual)| took - usual);
        (0..ROLES)
            .filter_map(|r| self.out[r].filter(|(_, _, over)| over * 2 >= lost).map(|(since, ..)| (since, r)))
            .min()
            .map_or(Role::Submit as usize, |(_, r)| r)
    }

    /// The looks while `role`'s mark was out.
    fn looks_of(&self, role: usize) -> impl Iterator<Item = &Look> {
        let (from, to) = self.out[role].map_or((0, u64::MAX), |(since, came, _)| (since, came));
        self.looks.iter().filter(move |l| l.at >= from && l.at <= to)
    }
}

/// What a thread did in a look.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Did {
    /// In a call of the system: it waits, or Windows works for it.
    In(String),
    Ran,
    /// Work to do, and no processor.
    Stood,
}

impl std::fmt::Display for Did {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Did::In(call) => write!(f, "in {call}"),
            Did::Ran => write!(f, "running"),
            Did::Stood => write!(f, "ready without a processor"),
        }
    }
}

/// By the innermost place of the stack: the calls into Windows end in one of
/// two modules, in a function that does nothing else.
fn did(innermost: &str, ran: Option<f64>) -> Did {
    let call = innermost.split_once('!').filter(|(module, name)| {
        let module = module.to_ascii_lowercase();
        (module.starts_with("ntdll") || module.starts_with("win32u")) && name.starts_with("Nt")
    });
    match call {
        Some((_, name)) => Did::In(name.split('+').next().unwrap_or(name).to_owned()),
        None if ran.is_some_and(|part| part < STOOD) => Did::Stood,
        None => Did::Ran,
    }
}

/// What `role` did in `looks`, the most frequent first: how often, and the
/// stack of the first time.
fn told(looks: &[(Did, Seen)]) -> Vec<(Did, usize, Seen)> {
    let mut all: Vec<(Did, usize, Seen)> = Vec::new();
    for (did, seen) in looks {
        match all.iter_mut().find(|(d, ..)| d == did) {
            Some((_, n, _)) => *n += 1,
            None => all.push((did.clone(), 1, *seen)),
        }
    }
    all.sort_by_key(|(_, n, _)| std::cmp::Reverse(*n));
    all
}

/// The places by name, each looked up once.
struct Places {
    name_at: fn(usize) -> String,
    known: HashMap<u64, String>,
}

impl Places {
    fn of(&mut self, at: u64) -> &str {
        let name_at = self.name_at;
        self.known.entry(at).or_insert_with(|| name_at(at as usize))
    }

    fn stack(&mut self, seen: &Seen) -> String {
        let mut out = String::new();
        for (i, &at) in seen.stack().iter().take(SAID).enumerate() {
            let _ = write!(out, "{}{}", if i == 0 { "" } else { " < " }, self.of(at));
        }
        if out.is_empty() { "not seen".into() } else { out }
    }

    fn did(&mut self, seen: &Seen) -> Did {
        let innermost = seen.stack().first().map_or(String::new(), |&at| self.of(at).to_owned());
        did(&innermost, seen.ran)
    }

    /// The first place that is not Windows' own: who called.
    fn caller(&mut self, seen: &Seen) -> String {
        for &at in seen.stack() {
            let name = self.of(at);
            if !name.contains('!') {
                return name.to_owned();
            }
        }
        "?".into()
    }
}

/// One line for a late picture, and what it adds to the sum.
fn line(s: &Stretch, places: &mut Places) -> Option<(String, String, u64)> {
    let (frame, took, usual) = s.late?;
    let ms = |us: u64| us as f64 / 1e3;
    let first = s.first();
    let mut out = format!(
        "late frame {frame}: {:.1} ms, {:.1} over the usual; first late: the title's {} thread",
        ms(took),
        ms(took - usual),
        NAMES[first]
    );
    if let Some((since, came, over)) = s.out[first] {
        let echo = s.out[Role::Submit as usize].map_or(0, |(_, at, _)| at.saturating_sub(came));
        let _ = write!(
            out,
            ", {:.1} ms late (awaited from {:.1} ms before the picture came)",
            ms(over),
            ms(came.saturating_sub(since) + echo)
        );
    }
    let mut key = format!("{}: not looked at", NAMES[first]);
    for r in std::iter::once(first).chain((0..ROLES).filter(|&r| r != first)) {
        // (All three over the time the first was out: what the others did meanwhile.)
        let looks: Vec<_> = s.looks_of(first).map(|l| (places.did(&l.roles[r]), l.roles[r])).collect();
        let _ = write!(out, "; the {} thread in {} looks:", NAMES[r], looks.len());
        for (i, (did, n, seen)) in told(&looks).iter().take(if r == first { 3 } else { 1 }).enumerate() {
            let _ = write!(out, "{} {n} {did}", if i == 0 { "" } else { "," });
            if let Some((what, at)) = seen.noted {
                let _ = write!(out, " (noted: {what} at {at:#x})");
            }
            let _ = write!(out, " [{}]", places.stack(seen));
            if r == first && i == 0 {
                key = format!("{}: {did} from {}", NAMES[r], places.caller(seen));
            }
        }
    }
    for w in &s.workers {
        let _ = write!(
            out,
            "; meanwhile thread {} \"{}\" worked {:.1} ms [{}]",
            w.tid,
            crate::stall::name_of(w.tid),
            w.ran_us / 1e3,
            places.stack(&w.seen)
        );
    }
    if let Some(others) = &s.others {
        let _ = write!(out, "; {others}");
    }
    let [from, to] = s.counted;
    for (name, us) in COUNTED.iter().zip(from.iter().zip(to).map(|(a, b)| b.saturating_sub(*a))) {
        if us >= 1_000 {
            let _ = write!(out, "; {:.1} ms {name}", ms(us));
        }
    }
    Some((out, key, took - usual))
}

/// Places by frames and lost time, and the ordinary frames' beside them.
#[derive(Default)]
struct Sum {
    late: HashMap<String, (u32, u64)>,
    control: HashMap<String, u32>,
    controls: u32,
    frames: u32,
    /// Late pictures without a mark that stayed out while someone looked.
    missed: u32,
}

impl Sum {
    fn text(&self) -> String {
        let mut all: Vec<_> = self.late.iter().collect();
        all.sort_by(|(a, (_, lost_a)), (b, (_, lost_b))| lost_b.cmp(lost_a).then_with(|| a.cmp(b)));
        let mut out = format!(
            "late frames since the start: {} ({} not looked into), by what the first late thread did (frames, ms lost, \
             and how often it stands there in {} ordinary looks):",
            self.frames, self.missed, self.controls
        );
        for (name, (n, lost)) in all.iter().take(12) {
            let usual = self.control.get(*name).copied().unwrap_or(0);
            let _ = write!(out, " {n} x {:.0} ms {name} ({usual});", *lost as f64 / 1e3);
        }
        out
    }
}

/// The processor time of the threads of the process.
struct Clocks {
    threads: Vec<(u32, isize, u64)>,
    listed_us: u64,
    /// Of the time-stamp counter: its value and the time at the start.
    start: (u64, u64),
    at: u64,
}

impl Clocks {
    fn new(now: u64) -> Clocks {
        Clocks {
            threads: Vec::new(),
            listed_us: 0,
            start: (crate::hitch_more::tsc(), now),
            at: 0,
        }
    }

    fn list(&mut self, ids: Vec<u32>, now: u64) {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{OpenThread, THREAD_QUERY_LIMITED_INFORMATION};
        for (_, handle, _) in self.threads.drain(..) {
            // SAFETY: opened below, used by this thread alone.
            unsafe { CloseHandle(handle as _) };
        }
        for id in ids {
            // SAFETY: a query-only handle to a thread of our own.
            let handle = unsafe { OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, id) };
            if !handle.is_null() {
                self.threads.push((id, handle as isize, 0));
            }
        }
        self.listed_us = now;
        self.at = 0;
    }

    /// Each thread's part of a processor since the last call and the time that
    /// was; nothing the first time.
    fn step(&mut self, now: u64) -> Option<(HashMap<u32, f64>, u64)> {
        let (tsc, began) = self.start;
        let a_us = (crate::hitch_more::tsc().saturating_sub(tsc)) as f64 / now.saturating_sub(began).max(1) as f64;
        let since = now.saturating_sub(std::mem::replace(&mut self.at, now));
        let mut parts = HashMap::with_capacity(self.threads.len());
        for (id, handle, before) in &mut self.threads {
            let mut cycles = 0u64;
            // SAFETY: a query handle this thread keeps open.
            let ok = unsafe {
                windows_sys::Win32::System::WindowsProgramming::QueryThreadCycleTime(*handle as _, &mut cycles)
            };
            if ok != 0 {
                let ran = cycles.saturating_sub(std::mem::replace(before, cycles));
                parts.insert(*id, ran as f64 / a_us.max(1.0) / since.max(1) as f64);
            }
        }
        // (Over a longer time the parts say nothing of one look.)
        (since <= OVER_US).then_some((parts, since))
    }
}

struct Watcher {
    eyes: Eyes,
    clocks: Clocks,
    places: Places,
    /// Kept, so that nothing is allocated for a look at Windows' list.
    buffer: Vec<u64>,
}

impl Watcher {
    fn seen(&self, tid: u32, parts: Option<&HashMap<u32, f64>>) -> Seen {
        let mut seen = Seen::NONE;
        if tid != 0 {
            seen.deep = (self.eyes.stack_of)(tid, &mut seen.stack).min(DEEP);
            seen.ran = parts.and_then(|p| p.get(&tid).copied());
            seen.noted = crate::stall::noted_by(tid);
        }
        seen
    }

    fn look(&mut self, s: &mut Stretch, now: u64) {
        let roles = crate::hitch_more::role_tids();
        let parts = self.clocks.step(now);
        let of = parts.as_ref().map(|(p, _)| p);
        let look = Look {
            at: now,
            roles: roles.map(|tid| self.seen(tid, of)),
        };
        if let Some((parts, since)) = &parts {
            for (&tid, &part) in parts.iter().filter(|(tid, part)| **part >= STOOD && !roles.contains(*tid)) {
                let ran_us = part * *since as f64;
                match s.workers.iter_mut().find(|w| w.tid == tid) {
                    Some(w) => w.ran_us += ran_us,
                    None => s.workers.push(Worker { tid, ran_us, seen: Seen::NONE }),
                }
            }
            s.workers.sort_by(|a, b| b.ran_us.total_cmp(&a.ran_us));
            for w in s.workers.iter_mut().take(BUSY).filter(|w| w.seen.deep == 0) {
                w.seen = self.seen(w.tid, None);
            }
        }
        let places = &mut self.places;
        if s.others.is_none() && look.roles.iter().any(|seen| seen.deep != 0 && places.did(seen) == Did::Stood) {
            s.others = crate::threads_look::others(&mut self.buffer);
        }
        s.looks.push(look);
    }
}

/// The highest ordinary priority: it has to run while the threads it looks at
/// do not. `false`: as any thread, for work that may wait.
fn hurry(now: bool) {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_NORMAL, THREAD_PRIORITY_TIME_CRITICAL,
    };
    let priority = if now { THREAD_PRIORITY_TIME_CRITICAL } else { THREAD_PRIORITY_NORMAL };
    // SAFETY: the calling thread's own pseudo-handle and a documented priority.
    unsafe { SetThreadPriority(GetCurrentThread(), priority) };
}

fn watch() {
    let Some(&eyes) = EYES.get() else { return };
    let mut w = Watcher {
        eyes,
        clocks: Clocks::new(crate::host::now_us()),
        places: Places { name_at: eyes.name_at, known: HashMap::new() },
        buffer: vec![0; 1 << 17],
    };
    let mut paces = [Pace::NEW; ROLES];
    let mut stretch: Option<Stretch> = None;
    let mut sum = Sum::default();
    let (mut lines, mut said_us, mut controlled) = (0u32, 0u64, 0u64);
    hurry(true);
    while lines < MOST_LINES {
        std::thread::sleep(if WORLD.load(Relaxed) { POLL } else { POLL * 25 });
        let now = crate::host::now_us();
        if !WORLD.load(Relaxed) {
            paces = [Pace::NEW; ROLES];
            stretch = None;
            continue;
        }
        let frame = FRAME.load(Relaxed);
        let mut out = false;
        for (role, pace) in paces.iter_mut().enumerate() {
            let usual = pace.usual_us;
            let came = pace.step(MARKS[role].load(Relaxed));
            if let (Some(took), Some(usual)) = (came, usual) {
                match &mut stretch {
                    Some(s) => s.came(role, pace.last, took, usual, frame),
                    None if role == Role::Submit as usize && took >= late_from(usual) => sum.missed += 1,
                    None => {}
                }
            }
            out |= pace.due().is_some_and(|(from, _)| now >= from);
        }
        if out {
            let s = stretch.get_or_insert_with(|| Stretch { counted: [counted(); 2], ..Stretch::new(now) });
            s.last_out = now;
            s.counted[1] = counted();
            if s.looks.len() < MOST_LOOKS {
                w.look(s, now);
            }
        }
        if let Some(mut s) = stretch.take_if(|s| now.saturating_sub(s.last_out) > OVER_US) {
            hurry(false);
            s.workers.truncate(BUSY);
            if let Some((text, key, lost)) = line(&s, &mut w.places) {
                tracing::info!("{text}");
                lines += 1;
                sum.frames += 1;
                let entry = sum.late.entry(key).or_default();
                entry.0 += 1;
                entry.1 += lost;
            }
            hurry(true);
        }
        if stretch.is_some() {
            continue;
        }
        // An ordinary frame, half a frame before a look would be due.
        if frame >= controlled + CONTROL
            && let Some((from, awaited)) = paces[Role::Submit as usize].due()
            && now + (awaited.saturating_sub(paces[Role::Submit as usize].last)) / 2 >= from
        {
            controlled = frame;
            sum.controls += 1;
            for (role, tid) in crate::hitch_more::role_tids().into_iter().enumerate() {
                let seen = w.seen(tid, None);
                let (did, caller) = (w.places.did(&seen), w.places.caller(&seen));
                *sum.control.entry(format!("{}: {did} from {caller}", NAMES[role])).or_default() += 1;
            }
        }
        if now.saturating_sub(w.clocks.listed_us) > LIST_EVERY_US {
            hurry(false);
            let ids = (w.eyes.threads)();
            w.clocks.list(ids, now);
            hurry(true);
        }
        if sum.frames != 0 && now.saturating_sub(said_us) > SUM_EVERY_US {
            said_us = now;
            hurry(false);
            tracing::info!("{}", sum.text());
            hurry(true);
        }
    }
    tracing::info!("late frames: {MOST_LINES} lines, no more of them; {}", sum.text());
}

#[cfg(test)]
mod tests {
    use super::*;

    const UPDATE: usize = Role::Update as usize;
    const RENDER: usize = Role::Render as usize;
    const SUBMIT: usize = Role::Submit as usize;

    fn seen(at: &[u64], ran: Option<f64>) -> Seen {
        let mut s = Seen { ran, deep: at.len(), ..Seen::NONE };
        s.stack[..at.len()].copy_from_slice(at);
        s
    }

    fn places() -> Places {
        fn name_at(at: usize) -> String {
            match at {
                1 => "ntdll.dll!NtWaitForAlertByThreadId+0x14".into(),
                2 => "KERNELBASE.dll!WaitForSingleObjectEx+0x8e".into(),
                3 => "ntdll.dll!RtlSleepConditionVariableSRW+0x20".into(),
                _ => format!("title+{at:#x}"),
            }
        }
        Places { name_at, known: HashMap::new() }
    }

    #[test]
    fn a_mark_is_out_when_it_is_late_against_the_usual() {
        let mut pace = Pace::NEW;
        assert_eq!(pace.step(0), None);
        for i in 1..=20u64 {
            let took = pace.step(i * 20_000);
            assert_eq!(took, (i > 1).then_some(20_000));
            assert_eq!(pace.step(i * 20_000), None, "no new mark");
        }
        assert_eq!(pace.usual_us, Some(20_000));
        // 1.35 x 20 ms; at 8 ms a frame the 5 ms count.
        assert_eq!(pace.due(), Some((427_000, 420_000)));
        assert_eq!(late_from(8_000), 13_000);
        assert_eq!(Pace::NEW.due(), None);
    }

    #[test]
    fn who_was_late_first_is_the_cause_and_not_its_echo() {
        let mut s = Stretch::new(0);
        // Update 12 ms late at 100 ms, render behind it, the picture behind that.
        s.came(UPDATE, 100_000, 32_000, 20_000, 7);
        s.came(RENDER, 112_000, 31_000, 20_000, 7);
        s.came(SUBMIT, 131_000, 33_000, 20_000, 8);
        assert_eq!(s.late, Some((8, 33_000, 20_000)));
        assert_eq!(s.first(), UPDATE);
        // A tick a little late, as the hold makes them: not the reason.
        let mut s = Stretch::new(0);
        s.came(UPDATE, 90_000, 24_000, 20_000, 7);
        s.came(SUBMIT, 131_000, 33_000, 20_000, 8);
        assert_eq!(s.first(), SUBMIT);
        // An ordinary mark after the late one changes nothing.
        s.came(SUBMIT, 151_000, 20_000, 20_000, 9);
        assert_eq!((s.first(), s.late), (SUBMIT, Some((8, 33_000, 20_000))));
    }

    #[test]
    fn standing_without_a_processor_is_told_from_waiting() {
        let nt = "ntdll.dll!NtWaitForAlertByThreadId+0x14";
        assert_eq!(did(nt, Some(0.0)), Did::In("NtWaitForAlertByThreadId".into()));
        assert_eq!(did("win32u.dll!NtGdiDdDDIMakeResident", None), Did::In("NtGdiDdDDIMakeResident".into()));
        assert_eq!(did("title+0x1234", Some(0.02)), Did::Stood);
        assert_eq!(did("ntdll.dll!RtlpAllocateHeap+0x9", Some(0.9)), Did::Ran);
        assert_eq!(did("title+0x1234", None), Did::Ran, "nothing to compare with");
    }

    #[test]
    fn the_line_says_who_and_where() {
        let mut s = Stretch::new(0);
        s.came(RENDER, 60_000, 35_000, 20_000, 7);
        s.came(SUBMIT, 75_000, 34_000, 20_000, 8);
        let waits = seen(&[1, 3, 0x500, 0x600], Some(0.0));
        let runs = seen(&[0x700], Some(0.9));
        let idle = seen(&[1, 2, 0x900], Some(0.0));
        for (at, render) in [(46_000, runs), (48_000, waits), (50_000, waits), (70_000, runs)] {
            s.looks.push(Look { at, roles: [idle, render, idle] });
        }
        let (text, key, lost) = line(&s, &mut places()).unwrap();
        assert_eq!(lost, 14_000);
        assert_eq!(key, "render: in NtWaitForAlertByThreadId from title+0x500");
        for part in [
            "late frame 8: 34.0 ms, 14.0 over the usual; first late: the title's render thread, 15.0 ms late (awaited \
             from 30.0 ms before the picture came)",
            "; the render thread in 3 looks: 2 in NtWaitForAlertByThreadId [ntdll.dll!NtWaitForAlertByThreadId+0x14 < \
             ntdll.dll!RtlSleepConditionVariableSRW+0x20 < title+0x500 < title+0x600], 1 running [title+0x700]",
            "; the update thread in 3 looks: 3 in NtWaitForAlertByThreadId [",
        ] {
            assert!(text.contains(part), "{text}");
        }
        s.counted[1][1] = 7_400;
        s.counted[1][3] = 200;
        let (text, ..) = line(&s, &mut places()).unwrap();
        assert!(text.ends_with("; 7.4 ms storage reads by all readers"), "{text}");
        // No late picture: nothing to say.
        assert!(line(&Stretch::new(0), &mut places()).is_none());
    }

    #[test]
    fn the_sum_has_the_dearest_place_first_and_the_ordinary_beside_it() {
        let mut sum = Sum { frames: 3, controls: 5, ..Sum::default() };
        sum.late.insert("render: a".into(), (2, 9_000));
        sum.late.insert("submit: b".into(), (1, 40_000));
        sum.control.insert("render: a".into(), 4);
        let text = sum.text();
        assert!(text.contains(": 1 x 40 ms submit: b (0); 2 x 9 ms render: a (4);"), "{text}");
    }
}
