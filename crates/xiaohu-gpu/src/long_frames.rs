//! What the long frames of the world waited for, in every build: one line at
//! most every 5 s, only when there were any (`crate::loadwatch` calls it at
//! each present).
//!
//! A frame is long over [`LONG_US`] and over the usual by half. The usual is
//! the median of the last [`KEPT`] frames, so that a PC on which every frame
//! takes 45 ms does not have each of them told. What is over the usual is
//! *lost*, and goes to one of seven:
//!
//! - **made**: frame threads stood for memory (`crate::heaps`) or a pipeline
//!   being made, for half of what was lost or more. Threads' time: made by
//!   several threads at once, it can be more than the frame.
//! - **card**: the frame's path waited for the card, for half or more.
//! - **others**: hardly a processor was free ([`FULL`]), and all that is not
//!   the game (Windows, drivers and services among it: work done for the game
//!   too) held half of them or more, a quarter in a frame over [`TICKS_US`],
//!   and over its usual by half. What it holds in every frame does not make
//!   one of them long by itself (but see *full*).
//! - **ours**: our work on submissions took longer than it does on average, by
//!   half of what was lost or more. A heap made on another thread meanwhile
//!   holds it up too.
//! - **present**: the time behind the last submission until the present was
//!   done, likewise: Windows' present call stood.
//! - **full**: as *others*, but they hold no more than in every other frame. No
//!   cause by itself; on such a PC any wait gets longer, and the frame says
//!   little of the port.
//! - **unnamed**: none of these. The title's own work, or a wait nothing here
//!   sees (`XIAOHU_HITCH_EXPLAIN` with `XIAOHU_HITCH_WAITS` names those).
//!
//! The processors' figures come from the system's clock ticks, one every
//! 15.6 ms whatever the timers are set to: a frame of 40 to 60 ms is looked at
//! two to four times, and the figure for the game was off by more than 2 of 16
//! processors in one such frame of ten. So the line does not give one frame's,
//! but the means over all long frames beside those over all frames.
//!
//! Behind the causes the line says where the time of a long frame went, beside
//! the mean of all frames ([`LINKS`]): the title's threads hand a frame on from
//! update to render to submit, and a stretch without a submission is one in
//! which they had nothing to send yet. Why they had not is seen from outside
//! only (`crate::threads_look`, `XIAOHU_LONG_FRAME_THREADS`).
//!
//! Four stands that no figure of the seven has (`crate::freeze::Stand`: a
//! buffer made with memory of its own, a heap made on another thread, the pass
//! over the heap's buffer views, a pipeline bind the driver sits in) are told
//! behind that, and how many of the *unnamed* frames one of them explains: it
//! took half of what was lost or more. The seven stay as they were, so that old
//! logs can be compared.
//!
//! Cost: with a world on the screen two system calls and a few relaxed loads a
//! present, no clock of its own (`crate::frame_links`); a median of [`KEPT`]
//! numbers for a frame over [`LONG_US`]. Nothing while the screen is dark or
//! the title holds the game for its streaming.

use std::fmt::Write as _;
use std::sync::Mutex;

use crate::freeze::{STAGE_NAMES, STAGES, STAND_NAMES, STANDS};
use crate::hitch_subphase::CpuTimesSample;

/// No shorter frame is told of.
const LONG_US: u64 = 40_000;
/// Between two lines.
const EVERY_US: u64 = 5_000_000;
/// Lines in a session.
const MOST_LINES: u32 = 1_000;
/// Frames the usual is taken from.
const KEPT: usize = 64;
/// Frames needed to call anything usual (the first after a loading screen are
/// not judged).
const ENOUGH: usize = 16;
/// Of all processors, busy: from here on a thread that wants one may not get it.
const FULL: f64 = 0.85;
/// Eight clock ticks: below it a frame's figures for the processors are rough.
const TICKS_US: u64 = 125_000;

/// Running totals at a present.
#[derive(Clone, Copy, Debug, Default)]
struct Totals {
    heaps_us: u64,
    pipelines_us: u64,
    card_us: u64,
    /// Work done under the submission lock.
    submissions_us: u64,
    streamed: Streamed,
    cpu: Option<CpuTimesSample>,
    reflex_us: u64,
    helpers_us: u64,
    /// `crate::freeze::Stand`.
    stood_us: [u64; STANDS],
    /// Of the frame that ends here, not a total, but for `ahead_us`.
    submitted: Submitted,
    /// Likewise: the longest of each `crate::freeze::Stage`.
    stages_us: [u64; STAGES],
}

/// Where a frame's submissions lay (`crate::frame_links`).
#[derive(Clone, Copy, Debug, Default)]
struct Submitted {
    before_us: u64,
    between_us: u64,
    most_us: u64,
    behind_us: u64,
    /// Since the start.
    ahead_us: u64,
}

impl Submitted {
    fn of(taken: crate::frame_links::Taken, at_us: u64, took_us: u64) -> Submitted {
        let (before_us, behind_us) = taken.ends_us(at_us, took_us);
        Submitted {
            before_us,
            between_us: taken.between_us,
            most_us: taken.most_us,
            behind_us,
            ahead_us: taken.ahead_us,
        }
    }
}

/// What a frame's time can go to that is no cause by itself. The first three
/// and the work on submissions are the whole frame, save waits for the card.
const LINKS: [&str; 6] = [
    "before its first submission began",
    "between two submissions",
    "behind the last one until the present was done",
    "asleep for Reflex before a game tick",
    "ahead of the submission lock",
    "a submission's wait for helper threads of ours",
];

type Links = [u64; LINKS.len()];

/// The place in [`LINKS`] of the time until the present was done.
const PRESENT: usize = 2;

/// The means of [`LINKS`] over some frames, and of the work on submissions.
#[derive(Clone, Copy, Debug)]
struct LinkSum {
    frames: u64,
    us: Links,
    submissions_us: u64,
}

impl LinkSum {
    const NONE: LinkSum = LinkSum { frames: 0, us: [0; LINKS.len()], submissions_us: 0 };

    fn add(&mut self, links: Links, submissions_us: u64) {
        self.frames += 1;
        self.submissions_us += submissions_us;
        for (sum, us) in self.us.iter_mut().zip(links) {
            *sum += us;
        }
    }

    fn mean_us(&self, sum_us: u64) -> u64 {
        sum_us / self.frames.max(1)
    }

    fn mean_ms(&self, link: usize) -> f64 {
        self.us[link] as f64 / 1e3 / self.frames.max(1) as f64
    }
}

/// Streamed textures the storage readers made, the readers' time for it, and
/// the submissions' time to send what had landed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Streamed {
    landed: u64,
    made_us: u64,
    sent_us: u64,
}

impl Streamed {
    fn now() -> Streamed {
        let (landed, made_us, sent_us) = crate::mips::streamed_so_far();
        Streamed { landed, made_us, sent_us }
    }

    fn since(self, before: Streamed) -> Streamed {
        Streamed {
            landed: self.landed.saturating_sub(before.landed),
            made_us: self.made_us.saturating_sub(before.made_us),
            sent_us: self.sent_us.saturating_sub(before.sent_us),
        }
    }
}

/// Frames, their time, and the streamed textures that landed in them.
#[derive(Clone, Copy, Debug)]
struct Landed {
    frames: u64,
    time_us: u64,
    textures: u64,
}

impl Landed {
    const NONE: Landed = Landed { frames: 0, time_us: 0, textures: 0 };

    fn add(&mut self, textures: u64, took_us: u64) {
        self.frames += 1;
        self.time_us += took_us;
        self.textures += textures;
    }

    fn a_frame(&self) -> f64 {
        self.textures as f64 / self.frames.max(1) as f64
    }

    /// In 10 ms of them. The readers work on while a frame is held up by
    /// anything, so a long frame has more landings than a short one also where
    /// they come evenly: only this can be compared between the two.
    fn in_10_ms(&self) -> f64 {
        self.textures as f64 * 1e4 / self.time_us.max(1) as f64
    }
}

impl Totals {
    /// From `before` to here, one frame.
    fn links_since(&self, before: &Totals) -> Links {
        [
            self.submitted.before_us,
            self.submitted.between_us,
            self.submitted.behind_us,
            self.reflex_us.saturating_sub(before.reflex_us),
            self.submitted.ahead_us.saturating_sub(before.submitted.ahead_us),
            self.helpers_us.saturating_sub(before.helpers_us),
        ]
    }

    fn now(submitted: Submitted, stages_us: [u64; STAGES]) -> Totals {
        Totals {
            heaps_us: crate::heaps::waited_creates_us_total(),
            pipelines_us: crate::pipeline::waited_so_far().1,
            card_us: crate::host::card_waits_so_far().1,
            submissions_us: crate::host::submissions_worked_us(),
            streamed: Streamed::now(),
            cpu: crate::hitch_subphase::sample_cpu_times(),
            reflex_us: crate::loadwatch::reflex_slept_so_far(),
            helpers_us: crate::shadow::helpers_waited_us(),
            stood_us: crate::freeze::stood_us(),
            submitted,
            stages_us,
        }
    }
}

/// Requests the storage module ran in the frame, and its readers' time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Storage {
    pub(crate) reads: u64,
    pub(crate) busy_us: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cause {
    Made,
    Card,
    Others,
    Ours,
    Present,
    Full,
    Unnamed,
}

const CAUSES: usize = Cause::Unnamed as usize + 1;

/// The processors' time over one or more frames, in 100 ns: all there was,
/// what of it was used, what of that by the game.
#[derive(Clone, Copy, Debug, Default)]
struct Load {
    there: u64,
    used: u64,
    ours: u64,
}

impl Load {
    /// Nothing if the system gave no figures.
    fn between(before: &Totals, now: &Totals) -> Load {
        let Some((a, b)) = before.cpu.zip(now.cpu) else { return Load::default() };
        // The system counts idle time as kernel time too.
        let there = b.sys_kernel_100ns.saturating_sub(a.sys_kernel_100ns)
            + b.sys_user_100ns.saturating_sub(a.sys_user_100ns);
        let idle = b.sys_idle_100ns.saturating_sub(a.sys_idle_100ns);
        let ours = b.proc_total_100ns.saturating_sub(a.proc_total_100ns).min(there);
        Load { there, used: there.saturating_sub(idle).max(ours), ours }
    }

    fn add(&mut self, more: Load) {
        self.there += more.there;
        self.used += more.used;
        self.ours += more.ours;
    }

    /// Of `processors`, how many the game held, and how many all else did.
    fn held(&self, processors: u32) -> Option<(f64, f64)> {
        let one = self.there as f64 / f64::from(processors.max(1));
        (self.there > 0).then(|| (self.ours as f64 / one, (self.used - self.ours) as f64 / one))
    }
}

/// One long frame.
#[derive(Clone, Copy, Debug)]
struct Long {
    frame: u64,
    took_us: u64,
    lost_us: u64,
    heaps_us: u64,
    pipelines_us: u64,
    card_us: u64,
    submissions_us: u64,
    storage: Storage,
    streamed: Streamed,
    load: Load,
    links: Links,
    /// `crate::freeze::Stand`, threads' time.
    stood_us: [u64; STANDS],
    /// The longest of each `crate::freeze::Stage`.
    stages_us: [u64; STAGES],
    /// The longest stand between two of its submissions.
    stand_us: u64,
    /// Since a world, or the scene shown while loading, came on the screen.
    shown_us: u64,
}

impl Long {
    /// `usual`, `means`: every frame of the world before it.
    fn cause(&self, processors: u32, usual: &Load, means: &LinkSum) -> Cause {
        let half = self.lost_us / 2;
        if self.heaps_us + self.pipelines_us >= half {
            return Cause::Made;
        }
        if self.card_us >= half {
            return Cause::Card;
        }
        let of = f64::from(processors.max(1));
        let least = if self.took_us < TICKS_US { of / 2.0 } else { of / 4.0 };
        let usual = usual.held(processors).map_or(0.0, |(_, others)| others);
        let full = self
            .load
            .held(processors)
            .and_then(|(ours, others)| (ours + others >= of * FULL && others >= least).then_some(others));
        if full.is_some_and(|others| others * 2.0 >= usual * 3.0) {
            return Cause::Others;
        }
        if self.submissions_us >= means.mean_us(means.submissions_us) + half {
            return Cause::Ours;
        }
        if self.links[PRESENT] >= means.mean_us(means.us[PRESENT]) + half {
            return Cause::Present;
        }
        if full.is_some() { Cause::Full } else { Cause::Unnamed }
    }

    /// The stand that took half of what was lost or more, the longest if several did.
    fn stood_at(&self) -> Option<usize> {
        let (at, &us) = self.stood_us.iter().enumerate().max_by_key(|&(_, us)| us)?;
        (us != 0 && us >= self.lost_us / 2).then_some(at)
    }
}

/// Of the unnamed frames: how many each stand explains, and what they lost.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Named {
    frames: [u32; STANDS],
    lost_us: [u64; STANDS],
}

impl Named {
    fn add(&mut self, at: usize, lost_us: u64) {
        self.frames[at] += 1;
        self.lost_us[at] += lost_us;
    }

    fn text(&self) -> String {
        let mut out = String::new();
        for (i, name) in STAND_NAMES.iter().enumerate().filter(|&(i, _)| self.frames[i] != 0) {
            let _ = write!(
                out,
                "{}{name} {} ({:.0} ms)",
                if out.is_empty() { "" } else { ", " },
                self.frames[i],
                self.lost_us[i] as f64 / 1e3
            );
        }
        if out.is_empty() { "none".into() } else { out }
    }
}

/// Frames and lost time, by cause.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Sum {
    frames: [u32; CAUSES],
    lost_us: [u64; CAUSES],
}

impl Sum {
    fn add(&mut self, cause: Cause, lost_us: u64) {
        self.frames[cause as usize] += 1;
        self.lost_us[cause as usize] += lost_us;
    }

    fn all(&self) -> (u32, u64) {
        (self.frames.iter().sum(), self.lost_us.iter().sum())
    }

    fn text(&self) -> String {
        let one = |c: Cause| {
            format!("{} ({:.0} ms)", self.frames[c as usize], self.lost_us[c as usize] as f64 / 1e3)
        };
        format!(
            "memory or pipelines made on a frame thread {}, the card {}, the rest of the PC on the processors {}, unnamed \
             {}, our work on submissions {}, the present call {}, a PC as full as ever {}",
            one(Cause::Made),
            one(Cause::Card),
            one(Cause::Others),
            one(Cause::Unnamed),
            one(Cause::Ours),
            one(Cause::Present),
            one(Cause::Full),
        )
    }
}

/// The frames since the last line.
#[derive(Clone, Copy, Debug)]
struct Window {
    since_us: u64,
    usual_us: u64,
    sum: Sum,
    named: Named,
    longest: Long,
}

struct LongFrames {
    processors: u32,
    /// The last present with a world: none after a dark one.
    before: Option<Totals>,
    /// The last present without a world, or the first with one.
    shown_at_us: u64,
    /// The last frames' times, in a ring, and how many there were.
    times: [u32; KEPT],
    seen: usize,
    /// The processors over every frame of the world, and over the long ones,
    /// since the start.
    all: Load,
    long: Load,
    /// Streamed textures, over the same frames.
    all_landed: Landed,
    long_landed: Landed,
    /// And [`LINKS`].
    all_links: LinkSum,
    long_links: LinkSum,
    window: Option<Window>,
    total: Sum,
    named: Named,
    lines: u32,
}

impl LongFrames {
    const fn new(processors: u32) -> LongFrames {
        LongFrames {
            processors,
            before: None,
            shown_at_us: 0,
            times: [0; KEPT],
            seen: 0,
            all: Load { there: 0, used: 0, ours: 0 },
            long: Load { there: 0, used: 0, ours: 0 },
            all_landed: Landed::NONE,
            long_landed: Landed::NONE,
            all_links: LinkSum::NONE,
            long_links: LinkSum::NONE,
            window: None,
            total: Sum { frames: [0; CAUSES], lost_us: [0; CAUSES] },
            named: Named { frames: [0; STANDS], lost_us: [0; STANDS] },
            lines: 0,
        }
    }

    /// The median of the frames kept.
    fn usual_us(&self) -> Option<u64> {
        let n = self.seen.min(KEPT);
        if n < ENOUGH {
            return None;
        }
        let mut sorted = self.times;
        let (_, middle, _) = sorted[..n].select_nth_unstable(n / 2);
        Some(u64::from(*middle))
    }

    /// A frame of `took_us` was presented at `now_us`; `now` holds the totals
    /// if the world was shown. Returns the line that is due.
    fn step(
        &mut self,
        frame: u64,
        now_us: u64,
        took_us: u64,
        now: Option<Totals>,
        storage: Storage,
    ) -> Option<String> {
        match (std::mem::replace(&mut self.before, now), now) {
            (Some(before), Some(now)) => {
                self.judge(frame, now_us, took_us, &before, &now, storage);
                self.times[self.seen % KEPT] = u32::try_from(took_us).unwrap_or(u32::MAX);
                self.seen += 1;
                self.all.add(Load::between(&before, &now));
                self.all_landed.add(now.streamed.since(before.streamed).landed, took_us);
                self.all_links.add(now.links_since(&before), now.submissions_us.saturating_sub(before.submissions_us));
            }
            // What is usual is learnt again after a loading screen.
            _ => (self.seen, self.shown_at_us) = (0, now_us),
        }
        let w = self.window.filter(|w| now_us.saturating_sub(w.since_us) >= EVERY_US)?;
        self.window = None;
        self.lines += 1;
        Some(self.text(&w))
    }

    fn judge(&mut self, frame: u64, now_us: u64, took_us: u64, before: &Totals, now: &Totals, storage: Storage) {
        if took_us <= LONG_US {
            return;
        }
        let Some(usual_us) = self.usual_us().filter(|&usual| took_us * 2 >= usual * 3) else { return };
        let long = Long {
            frame,
            took_us,
            lost_us: took_us - usual_us,
            heaps_us: now.heaps_us.saturating_sub(before.heaps_us),
            pipelines_us: now.pipelines_us.saturating_sub(before.pipelines_us),
            card_us: now.card_us.saturating_sub(before.card_us),
            submissions_us: now.submissions_us.saturating_sub(before.submissions_us),
            storage,
            streamed: now.streamed.since(before.streamed),
            load: Load::between(before, now),
            links: now.links_since(before),
            stood_us: std::array::from_fn(|i| now.stood_us[i].saturating_sub(before.stood_us[i])),
            stages_us: now.stages_us,
            stand_us: now.submitted.most_us,
            shown_us: now_us.saturating_sub(self.shown_at_us),
        };
        let cause = long.cause(self.processors, &self.all, &self.all_links);
        self.long.add(long.load);
        self.long_landed.add(long.streamed.landed, took_us);
        self.long_links.add(long.links, long.submissions_us);
        self.total.add(cause, long.lost_us);
        let w = self.window.get_or_insert(Window {
            since_us: now_us,
            usual_us,
            sum: Sum::default(),
            named: Named::default(),
            longest: long,
        });
        w.sum.add(cause, long.lost_us);
        if let Some(at) = long.stood_at().filter(|_| cause == Cause::Unnamed) {
            w.named.add(at, long.lost_us);
            self.named.add(at, long.lost_us);
        }
        if long.took_us > w.longest.took_us {
            w.longest = long;
        }
    }

    fn text(&self, w: &Window) -> String {
        let ms = |us: u64| us as f64 / 1e3;
        let (frames, lost) = w.sum.all();
        let l = &w.longest;
        let mut out = format!(
            "long frames: {frames} over {} ms, {:.0} ms lost over the usual {:.1}; {}; the longest, frame {}, took {:.1} \
             ms: {:.1} ms heaps made, {:.1} ms pipelines waited for, {:.1} ms waiting for the card, {:.1} ms work on \
             submissions, {} storage reads ({:.1} ms)",
            LONG_US / 1000,
            ms(lost),
            ms(w.usual_us),
            w.sum.text(),
            l.frame,
            ms(l.took_us),
            ms(l.heaps_us),
            ms(l.pipelines_us),
            ms(l.card_us),
            ms(l.submissions_us),
            l.storage.reads,
            ms(l.storage.busy_us),
        );
        let (frames, lost) = self.total.all();
        let _ = write!(out, "; since the start {frames}, {:.0} ms: {}", ms(lost), self.total.text());
        if let Some(((ours, others), (all_ours, all_others))) =
            self.long.held(self.processors).zip(self.all.held(self.processors))
        {
            let _ = write!(
                out,
                "; of {} processors the game held {ours:.1} in them and the rest of the PC (Windows, drivers, other \
                 programs) {others:.1}, in all frames {all_ours:.1} and {all_others:.1}",
                self.processors
            );
        }
        // A drive through the city lands some ten times what a walk does. Whether the long frames
        // are those in which more lands than in others is seen here only: by the last two figures.
        let _ = write!(
            out,
            "; streamed textures in the longest: {} made in {:.1} ms of the readers' time, {:.1} ms sending; made a \
             frame {:.1} in the long ones, {:.1} in all; made in 10 ms {:.1} in the long ones, {:.1} in all",
            l.streamed.landed,
            ms(l.streamed.made_us),
            ms(l.streamed.sent_us),
            self.long_landed.a_frame(),
            self.all_landed.a_frame(),
            self.long_landed.in_10_ms(),
            self.all_landed.in_10_ms(),
        );
        out.push_str("; where the time went, in ms (the longest / the mean long one / the mean of all)");
        for (i, name) in LINKS.iter().enumerate() {
            let _ = write!(
                out,
                "{} {name} {:.1} / {:.1} / {:.1}",
                if i == 0 { ":" } else { "," },
                ms(l.links[i]),
                self.long_links.mean_ms(i),
                self.all_links.mean_ms(i),
            );
        }
        let _ = write!(
            out,
            "; of the unnamed, half or more was: {}; since the start: {}; in the longest, in threads' time",
            w.named.text(),
            self.named.text()
        );
        for (i, name) in STAND_NAMES.iter().enumerate() {
            let _ = write!(out, "{} {name} {:.1} ms", if i == 0 { ":" } else { "," }, ms(l.stood_us[i]));
        }
        out.push_str("; the longest stages of its submissions");
        for (i, name) in STAGE_NAMES.iter().enumerate() {
            let _ = write!(out, "{} {name} {:.1} ms", if i == 0 { ":" } else { "," }, ms(l.stages_us[i]));
        }
        let _ = write!(out, "; the longest stand between two submissions of the longest {:.1} ms", ms(l.stand_us));
        // The scene shown while loading is drawn as a world is: its frames are not frames of play.
        let _ = write!(out, "; the longest came {:.1} s after the last loading or streaming pause", ms(l.shown_us) / 1e3);
        out
    }
}

/// The title presented `frame` at `now_us` (`host_us` on the clock of
/// `crate::host::now_us`), `took_us` behind the one before; `world`: it shows
/// the world, and the title does not hold the game.
pub(crate) fn presented(frame: u64, now_us: u64, host_us: u64, took_us: u64, world: bool, storage: Storage) {
    static STATE: Mutex<Option<LongFrames>> = Mutex::new(None);
    crate::hitch_more::counter_starts();
    let submitted = Submitted::of(crate::frame_links::take(), host_us, took_us);
    let stages = crate::freeze::take_stages();
    let line = {
        let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
        let state = state.get_or_insert_with(|| LongFrames::new(crate::hitch_subphase::logical_cpus()));
        if state.lines >= MOST_LINES {
            return;
        }
        let line = state.step(frame, now_us, took_us, world.then(|| Totals::now(submitted, stages)), storage);
        if crate::threads_look::on() {
            crate::threads_look::presented(host_us, world, state.usual_us());
        }
        line
    };
    if let Some(line) = line {
        let looks = if crate::threads_look::on() { crate::threads_look::text() } else { None };
        tracing::info!("{line}{}", looks.unwrap_or_default());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000;

    struct Run {
        long: LongFrames,
        at: u64,
        frame: u64,
        totals: Totals,
        lines: Vec<String>,
    }

    impl Run {
        fn new() -> Run {
            let totals = Totals { cpu: Some(CpuTimesSample::default()), ..Totals::default() };
            Run { long: LongFrames::new(16), at: 0, frame: 0, totals, lines: Vec::new() }
        }

        /// A frame of `ms` in which the game kept `ours` processors busy and
        /// other programs `others`.
        fn frame(&mut self, ms: u64, ours: u64, others: u64, world: bool) {
            self.at += ms * MS;
            self.frame += 1;
            let ticks = ms * 10_000;
            let cpu = self.totals.cpu.as_mut().unwrap();
            // The system counts idle time as kernel time too.
            cpu.sys_idle_100ns += ticks * (16 - ours - others);
            cpu.sys_kernel_100ns += ticks * (16 - ours - others);
            cpu.sys_user_100ns += ticks * (ours + others);
            cpu.proc_total_100ns += ticks * ours;
            let totals = world.then_some(self.totals);
            let line = self.long.step(self.frame, self.at, ms * MS, totals, Storage { reads: 3, busy_us: 7 * MS });
            self.lines.extend(line);
        }

        fn play(&mut self, frames: u64, ms: u64) {
            for _ in 0..frames {
                self.frame(ms, 9, 1, true);
            }
        }
    }

    fn sum(of: &[(Cause, u32, u64)]) -> Sum {
        let mut sum = Sum::default();
        for &(cause, frames, ms) in of {
            sum.frames[cause as usize] = frames;
            sum.lost_us[cause as usize] = ms * MS;
        }
        sum
    }

    #[test]
    fn each_long_frame_goes_to_what_it_waited_for() {
        let mut r = Run::new();
        r.play(40, 25);
        // Nothing of ours, and processors free.
        r.frame(65, 4, 2, true);
        // The processors are full, and others hold most of them.
        r.frame(150, 4, 12, true);
        // Full with the game alone: not the others' fault.
        r.frame(155, 14, 2, true);
        // Too close for so short a frame, enough for a longer one.
        r.frame(75, 10, 5, true);
        r.frame(150, 10, 5, true);
        // A heap made on a frame thread, whatever others do.
        r.totals.heaps_us += 60 * MS;
        r.frame(100, 4, 12, true);
        // A wait for the card.
        r.totals.card_us += 30 * MS;
        r.frame(60, 4, 2, true);
        assert_eq!(
            r.long.total,
            sum(&[(Cause::Made, 1, 75), (Cause::Card, 1, 35), (Cause::Others, 2, 250), (Cause::Unnamed, 3, 220)])
        );
    }

    #[test]
    fn our_submissions_and_the_present_call_have_names() {
        let mut r = Run::new();
        let usual = Submitted { before_us: 2 * MS, between_us: 12 * MS, most_us: 3 * MS, behind_us: MS, ahead_us: 0 };
        r.totals.submitted = usual;
        // 10 ms of work on submissions are nothing special here.
        for _ in 0..40 {
            r.totals.submissions_us += 10 * MS;
            r.frame(25, 9, 1, true);
        }
        r.totals.submissions_us += 29 * MS;
        r.frame(65, 9, 1, true);
        assert_eq!(r.long.total, sum(&[(Cause::Unnamed, 1, 40)]), "less than half of the 40 ms");
        r.totals.submissions_us += 31 * MS;
        r.frame(65, 9, 1, true);
        r.totals.submissions_us += 10 * MS;
        r.totals.submitted = Submitted { behind_us: 23 * MS, ..usual };
        r.frame(65, 7, 1, true);
        assert_eq!(r.long.total, sum(&[(Cause::Unnamed, 1, 40), (Cause::Ours, 1, 40), (Cause::Present, 1, 40)]));
        r.play(210, 25);
        let line = r.lines.last().unwrap();
        assert!(line.contains(", our work on submissions 1 (40 ms), the present call 1 (40 ms), a PC as full as ever 0 (0 ms); the longest"), "{line}");
    }

    /// A PC on which something always runs beside the game: its long frames
    /// are not that program's, until it takes more than it always does; but
    /// they are not told as nameless ones either.
    #[test]
    fn what_others_hold_in_every_frame_is_not_the_cause() {
        let mut r = Run::new();
        for _ in 0..80 {
            r.frame(25, 7, 8, true);
        }
        r.frame(75, 6, 8, true);
        assert_eq!(r.long.total, sum(&[(Cause::Full, 1, 50)]));
        r.frame(75, 2, 13, true);
        assert_eq!(r.long.total, sum(&[(Cause::Others, 1, 50), (Cause::Full, 1, 50)]));
        // Processors free, whatever is usual here.
        r.frame(75, 3, 8, true);
        assert_eq!(r.long.total, sum(&[(Cause::Others, 1, 50), (Cause::Full, 1, 50), (Cause::Unnamed, 1, 50)]));
    }

    #[test]
    fn a_heap_that_took_little_of_the_loss_is_not_the_cause() {
        let mut r = Run::new();
        r.play(40, 25);
        r.totals.heaps_us += 5 * MS;
        r.frame(75, 4, 2, true);
        assert_eq!(r.long.total, sum(&[(Cause::Unnamed, 1, 50)]));
    }

    #[test]
    fn slow_but_even_frames_are_not_long() {
        let mut r = Run::new();
        r.play(400, 48);
        assert!(r.lines.is_empty() && r.long.total == Sum::default());
        r.frame(71, 9, 1, true);
        assert_eq!(r.long.total, Sum::default(), "less than half over the usual");
        r.frame(72, 9, 1, true);
        assert_eq!(r.long.total, sum(&[(Cause::Unnamed, 1, 24)]));
    }

    #[test]
    fn frames_beside_a_dark_screen_are_not_judged() {
        let mut r = Run::new();
        r.play(40, 25);
        r.frame(900, 4, 2, false);
        r.frame(300, 4, 2, true);
        // The usual is learnt anew.
        r.play(15, 25);
        r.frame(200, 4, 2, true);
        assert_eq!(r.long.total, Sum::default());
        r.frame(200, 4, 2, true);
        assert_eq!(r.long.total, sum(&[(Cause::Unnamed, 1, 175)]));
    }

    #[test]
    fn one_line_for_five_seconds_with_the_longest_and_the_total() {
        let mut r = Run::new();
        r.play(40, 25);
        r.frame(65, 4, 12, true);
        r.frame(105, 4, 12, true);
        r.play(190, 25);
        assert!(r.lines.is_empty());
        r.play(20, 25);
        assert_eq!(r.lines.len(), 1);
        let line = &r.lines[0];
        assert!(line.starts_with("long frames: 2 over 40 ms, 120 ms lost over the usual 25.0; "), "{line}");
        assert!(line.contains("the rest of the PC on the processors 2 (120 ms), unnamed 0 (0 ms), our work on submissions 0 (0 ms), the present call 0 (0 ms), a PC as full as ever 0 (0 ms); the longest, frame 42, took 105.0 ms"), "{line}");
        assert!(line.contains("3 storage reads (7.0 ms); since the start 2, 120 ms: "), "{line}");
        assert!(line.contains("; of 16 processors the game held 4.0 in them and the rest of the PC (Windows, "), "{line}");
        assert!(line.contains(" programs) 12.0, in all frames 8."), "{line}");
        r.play(1_000, 25);
        assert_eq!(r.lines.len(), 1, "no line without a long frame");
        r.frame(65, 4, 2, true);
        r.play(210, 25);
        assert_eq!(r.lines.len(), 2);
        assert!(r.lines[1].starts_with("long frames: 1 over"), "{}", r.lines[1]);
        assert!(r.lines[1].contains("; since the start 3, 160 ms: "), "{}", r.lines[1]);
    }

    /// The scene shown while loading is drawn as a world is: which of the two
    /// a frame belongs to is told by the time since the last dark screen.
    #[test]
    fn the_longest_frame_is_told_with_the_time_since_the_last_dark_screen() {
        let mut r = Run::new();
        r.play(100, 25);
        r.frame(2_000, 4, 2, false);
        r.play(1, 25);
        r.play(56, 25);
        r.frame(75, 4, 2, true);
        r.play(210, 25);
        assert_eq!(r.lines.len(), 1);
        assert!(r.lines[0].ends_with("; the longest came 1.5 s after the last loading or streaming pause"), "{}", r.lines[0]);
    }

    #[test]
    fn what_streamed_in_is_told_for_the_longest_and_as_a_mean() {
        let mut r = Run::new();
        // Nothing lands in the usual frames, 30 textures in one long one and 90 in a longer one.
        r.play(40, 25);
        for (ms, landed) in [(65, 30), (105, 90)] {
            r.totals.streamed.landed += landed;
            r.totals.streamed.made_us += landed * 500;
            r.totals.streamed.sent_us += landed * 20;
            r.frame(ms, 9, 1, true);
        }
        r.play(210, 25);
        assert_eq!(r.lines.len(), 1);
        let line = &r.lines[0];
        assert!(line.contains("in the longest: 90 made in 45.0 ms of the readers' time, 1.8 ms sending; "), "{line}");
        assert!(line.contains("made a frame 60.0 in the long ones, 0."), "{line}");
        assert!(line.contains("made in 10 ms 7.1 in the long ones, 0.2 in all"), "{line}");
    }

    /// Textures that come evenly say nothing of a long frame, though it has
    /// more of them than a short one.
    #[test]
    fn an_even_stream_is_not_taken_for_the_cause_of_a_long_frame() {
        let mut r = Run::new();
        for ms in [25; 40].into_iter().chain([100]).chain([25; 200]) {
            r.totals.streamed.landed += ms / 5;
            r.frame(ms, 9, 1, true);
        }
        assert_eq!(r.lines.len(), 1);
        let line = &r.lines[0];
        assert!(line.contains("made a frame 20.0 in the long ones, 5.1 in all; "), "{line}");
        assert!(line.contains("made in 10 ms 2.0 in the long ones, 2.0 in all"), "{line}");
    }

    #[test]
    fn the_line_says_where_the_time_went() {
        let mut r = Run::new();
        let usual = Submitted { before_us: 2 * MS, between_us: 6 * MS, most_us: 3 * MS, behind_us: MS, ahead_us: 0 };
        r.totals.submitted = usual;
        r.play(99, 25);
        // One long frame: the driver slept, and render had nothing to send for long.
        r.totals.submitted =
            Submitted { before_us: 30 * MS, between_us: 16 * MS, most_us: 12 * MS, behind_us: MS, ahead_us: 500 };
        r.totals.reflex_us += 10 * MS;
        r.frame(62, 3, 12, true);
        r.totals.submitted = Submitted { ahead_us: 500, ..usual };
        r.play(1, 25);
        r.play(209, 25);
        assert_eq!(r.lines.len(), 1);
        let line = &r.lines[0];
        for part in [
            "(the longest / the mean long one / the mean of all): before its first submission began 30.0 / 30.0 / 2.",
            ", between two submissions 16.0 / 16.0 / 6.",
            ", behind the last one until the present was done 1.0 / 1.0 / 1.0, asleep for Reflex before a game tick 10.0 / 10.0 / 0.",
            ", ahead of the submission lock 0.5 / 0.5 / 0.0, a submission's wait for helper threads of ours 0.0 / 0.0 / 0.0; ",
            "; the longest stand between two submissions of the longest 12.0 ms; the longest came ",
        ] {
            assert!(line.contains(part), "{part} in {line}");
        }
    }

    /// Heaps made elsewhere, buffers, the heap's pass and binds were in no figure:
    /// their frames stay with the unnamed, and the line says which they are.
    #[test]
    fn an_unnamed_frame_is_told_with_the_stand_that_explains_it() {
        let mut r = Run::new();
        r.play(40, 25);
        // 131 ms in one buffer's making, a bind beside it.
        r.totals.stood_us[0] += 131 * MS;
        r.totals.stood_us[3] += 6 * MS;
        r.totals.stages_us = [MS / 2, 4 * MS, 9 * MS];
        r.frame(159, 4, 2, true);
        r.totals.stages_us = [0; STAGES];
        // Two recorders in the driver's binds.
        r.totals.stood_us[3] += 30 * MS;
        r.frame(65, 4, 2, true);
        // Less than half of what was lost.
        r.totals.stood_us[2] += 19 * MS;
        r.frame(65, 4, 2, true);
        // One with a cause of its own keeps it.
        r.totals.stood_us[1] += 60 * MS;
        r.totals.card_us += 40 * MS;
        r.frame(75, 4, 2, true);
        assert_eq!(r.long.total, sum(&[(Cause::Unnamed, 3, 214), (Cause::Card, 1, 50)]));
        r.play(210, 25);
        assert_eq!(r.lines.len(), 1);
        for part in [
            "; of the unnamed, half or more was: buffers made with memory of their own 1 (134 ms), slow pipeline binds in the driver 1 (40 ms); since the start: buffers ",
            "in the longest, in threads' time: buffers made with memory of their own 131.0 ms, heaps made on another thread 0.0 ms, the pass over the heap's buffer views 0.0 ms, slow pipeline binds in the driver 6.0 ms; ",
            "; the longest stages of its submissions: waiting for the submission lock 0.5 ms, preparing a submission 4.0 ms, handing a submission to the driver 9.0 ms; the longest stand ",
        ] {
            assert!(r.lines[0].contains(part), "{part} in {}", r.lines[0]);
        }
        r.frame(65, 4, 2, true);
        r.play(210, 25);
        assert!(r.lines[1].contains("; of the unnamed, half or more was: none; since the start: buffers "), "{}", r.lines[1]);
    }

    #[test]
    fn without_the_systems_figures_a_frame_is_still_told() {
        let mut r = Run::new();
        r.totals.cpu = None;
        for ms in [25u64; 20].into_iter().chain([80]) {
            r.at += ms * MS;
            r.frame += 1;
            r.long.step(r.frame, r.at, ms * MS, Some(r.totals), Storage::default());
        }
        assert_eq!(r.long.total, sum(&[(Cause::Unnamed, 1, 55)]));
        assert!(!r.long.text(&r.long.window.unwrap()).contains(" processors the game held"));
    }
}
