//! The pipelines of the engine's pipeline objects ([`super::pipelines`] has them by description).
//!
//! The engine draws with an object of its device's; what it described when it created the object was written down then
//! ([`super::device::described`]). An object's address is used again when it is gone, so the description decides: another one at the same address
//! is another pipeline.
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Condvar, LazyLock, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use super::ahead::{Drawn, Wanted};
use super::compiled::Name;
use super::created;
use super::defer::{self, Defer, Draw, Goes};
use super::desc::Pipeline;
use super::fast::Map;
use super::light;
use super::pipelines::{Made, Missing, Pipelines};
use super::relative::{self, StandsIn};
use super::slow::{self, On};

/// After so many turns what was drawn with in them is written down ([`Drawn::lately`]).
const LATELY: u32 = 120;
/// With `drawn_warm`: incremental recency flush interval in turns (~30 s, matching `by_place.rs`), so long drives record every district.
const WARM_LATELY: u32 = 30;

/// Whether `drawn_warm` (`XIAOHU_NATIVE_PC_DRAWN_WARM=1`, off by default) is active right now.
#[inline]
fn drawn_warm() -> bool {
    crate::engine::parts::DRAWN_WARM.on()
}

/// Also flush recent pipeline recency at 60 s and on clean exit (`XIAOHU_NATIVE_DRAWN_FLUSH=1`, off by default),
/// so pipelines drawn near the player's last save/exit move to the front of `drawn.bin` on the next start.
fn flush_drawn_lately() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| {
        let on = xiaohu_native_core::switch::on("XIAOHU_NATIVE_DRAWN_FLUSH");
        if on {
            tracing::info!("PC renderer: recently drawn pipelines are also noted at 60 s and on clean exit (XIAOHU_NATIVE_DRAWN_FLUSH=1)");
        }
        on
    });
    *ON
}

fn lately_window(now: u32, last_noted: u32, flush_on: bool) -> Option<u32> {
    const FIRST: u32 = LATELY / 2;
    if now.is_multiple_of(LATELY) {
        Some(now.saturating_sub(LATELY))
    } else if flush_on && now == FIRST && last_noted < FIRST {
        Some(1)
    } else {
        None
    }
}

/// Active recency window for [`Programs::turn`]: returns `(since_turn, is_warm_flush)`.
/// When `warm_on` and `world_drawn`, flushes incrementally every [`WARM_LATELY`] turns so drives under 240 turns record late districts too.
fn lately_window_for(now: u32, last_noted: u32, flush_on: bool, warm_on: bool, world_drawn: bool) -> Option<(u32, bool)> {
    if warm_on && world_drawn {
        (now.saturating_sub(last_noted) >= WARM_LATELY).then(|| (last_noted.saturating_add(1).max(1), true))
    } else {
        lately_window(now, last_noted, flush_on).map(|since| (since, false))
    }
}

/// Returns whether `names` introduces any pipeline not already at the head of the previous `USED` list, updating `prev` when so.
/// Prevents standing still or pausing in menus from appending redundant 30 s `USED` records to `drawn.bin`.
fn lately_changed(prev: &mut HashSet<Name>, names: &[Name]) -> bool {
    if names.is_empty() || names.iter().all(|n| prev.contains(n)) {
        return false;
    }
    prev.clear();
    prev.extend(names.iter().copied());
    true
}

#[cfg(test)]
mod drawn_flush_tests {
    use super::{LATELY, flush_drawn_lately, lately_window};

    #[test]
    fn drawn_flush_is_off_by_default_and_adds_first_minute_tick() {
        if std::env::var_os("XIAOHU_NATIVE_DRAWN_FLUSH").is_none() {
            assert!(!flush_drawn_lately());
        }
        // OFF matches stock: only multiples of LATELY (120).
        assert_eq!(lately_window(60, 0, false), None);
        assert_eq!(lately_window(120, 0, false), Some(0));
        assert_eq!(lately_window(240, 120, false), Some(120));
        // ON also notes once at 60 s so short runs record recency, without repeating if already noted.
        assert_eq!(lately_window(59, 0, true), None);
        assert_eq!(lately_window(60, 0, true), Some(1));
        assert_eq!(lately_window(60, 60, true), None);
        assert_eq!(lately_window(LATELY, 60, true), Some(0));
    }
}

/// How many of the pipelines this PC drew with a start makes, where so many may stay ([`super::pipelines::kept_with`]): three quarters. The rest of the room
/// is for what is new. `XIAOHU_NATIVE_PC_RENDER_START_MOST=1`: a PC with 32 GB or more leaves only a sixteenth, by another project's word: one that had drawn with 6,661 left 517 of them out, and in play each came from disk while a frame waited
/// for it, up to 17 of them behind each other. One with less memory leaves a quarter: each takes 0.3 to 0.5 MB of it.
/// `nearly_all`: it has that much, and [`nearly_all`].
fn at_start(most: usize, nearly_all: bool) -> usize {
    if !nearly_all { most * 3 / 4 } else { most * 15 / 16 }
}

fn at_start_of(most: usize, full: bool, nearly_all: impl FnOnce() -> bool) -> usize {
    if full { most } else { at_start(most, nearly_all()) }
}

/// Off by itself: what it costs at the start, and in memory, nobody has measured here.
fn nearly_all() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| {
        let on = xiaohu_native_core::switch::on("XIAOHU_NATIVE_PC_RENDER_START_MOST") && super::pipelines::much_memory();
        if on {
            tracing::info!("PC renderer: a start makes 15 of 16 of the pipelines that may stay (XIAOHU_NATIVE_PC_RENDER_START_MOST=1)");
        }
        on
    });
    *ON
}

/// Whether the engine draws mirrors with a program of this name.
fn of_a_mirror(name: &str) -> bool {
    name.contains("Mirror") || name.contains("MIRROR")
}

/// Preload up to all kept pipelines this PC drew with (`XIAOHU_NATIVE_PC_RENDER_AHEAD_FULL=1`, off by default), including on 16 GB PCs:
/// eviction removes newest unused pipelines first (`Pipelines::goes`), and the generic `usual` list stays at `at_start` to avoid speculative RAM bloat.
fn full_at_start() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| {
        let on = xiaohu_native_core::switch::on("XIAOHU_NATIVE_PC_RENDER_AHEAD_FULL");
        if on {
            tracing::info!("PC renderer: a start makes up to all drawn pipelines that may stay (XIAOHU_NATIVE_PC_RENDER_AHEAD_FULL=1)");
        }
        on
    });
    *ON
}

/// Slots kept free for [`Programs::mirrors`] when [`complete_at_start`] fills the preload cap (266 to 272 mirror pipelines in `usual` + `before`).
const MIRROR_RESERVE: usize = 288;
/// Speculative `usual` ceiling under [`complete_at_start`]: fills a 4,096 cap up to 3,808 without bloating 8,192+ caps past stock's 6,144.
const USUAL_COMPLETE_MOST: usize = 6_144;

/// Fill the preload cap while keeping [`MIRROR_RESERVE`] slots for mirrors, apply it to `usual` for first runs too, and fall back to
/// `usual`'s neighbour table when a draw misses (`XIAOHU_NATIVE_PC_RENDER_AHEAD_COMPLETE=1`; F1's row "Load more shaders at the start (beta)", which is on where
/// nobody chose with an NVIDIA card and more than 16 GB: `panels/f1/base/begin.rs`, `by_itself`).
pub(super) fn complete_at_start() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| {
        let asked = xiaohu_native_core::switch::on("XIAOHU_NATIVE_PC_RENDER_AHEAD_COMPLETE");
        // (Each takes 0.3 to 0.5 MB of the PC's memory. With 16 GB or less the game has none to spare.)
        let on = asked && !crate::system::ram::is_careful();
        if asked && !on {
            tracing::info!(
                "PC renderer: a PC with 16 GB of memory or less: a start makes no more pipelines than ever (XIAOHU_NATIVE_PC_RENDER_AHEAD_COMPLETE=1 rests, but for XIAOHU_NATIVE_SMALL_PC=0)"
            );
        }
        if on {
            tracing::info!(
                "PC renderer: a start fills the pipeline room (keeping {} for mirrors) and fetches usual neighbours on a miss (XIAOHU_NATIVE_PC_RENDER_AHEAD_COMPLETE=1)",
                MIRROR_RESERVE
            );
        }
        on
    });
    *ON
}

/// `XIAOHU_NATIVE_PC_RENDER_AHEAD_OWN=1` (off by itself): a PC with 16 GB of memory or less, where 4,096 pipelines may stay, makes at the start all of its
/// own list that may stay, but for [`MIRROR_RESERVE`], and not three quarters. Nothing more of the carried list, and no more stay than before: what it makes
/// earlier it had within the first minutes of play anyway, one by one, while draws stood for them. (A player's RTX 5060 with 15.9 GB, 31 Dec 2026: 3,105
/// pipelines there after 42 s, 90 s more in the menu with room for 991, and then 1,651 from disk in play, for which draws stood 41 s in all; at most 736 of those had been in its list.) Not with less
/// than [`OWN_FREE`] free.
fn own_at_start() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| {
        let asked = xiaohu_native_core::switch::on("XIAOHU_NATIVE_PC_RENDER_AHEAD_OWN");
        let free = crate::system::ram::now().map_or(0, |ram| ram.free.min(ram.promise));
        let on = asked && crate::system::ram::is_careful() && free >= OWN_FREE;
        if asked {
            tracing::info!(
                "PC renderer: a start makes {} ({} MiB of memory free; XIAOHU_NATIVE_PC_RENDER_AHEAD_OWN=1)",
                if on { "all of this PC's own pipelines that may stay, but for the mirrors' room" } else { "no more pipelines than ever: that is for a PC with 16 GB or less, 6 of them free" },
                free >> 20
            );
        }
        on
    });
    *ON
}

/// The seven hundred pipelines more take 0.2 to 0.4 GB.
const OWN_FREE: u64 = 6 << 30;

/// `limit`, or with `own` ([`own_at_start`]) the whole room less the mirrors', where as few may stay as on a PC with little memory.
fn with_own(limit: usize, most: usize, own: impl FnOnce() -> bool) -> usize {
    if most == super::pipelines::KEPT && own() { limit.max(most - MIRROR_RESERVE) } else { limit }
}

/// Whether a compute program of this name traces the sun's shadows. There are 20: by quality, by rays a point (whole, a half, a quarter, an eighth), in
/// tiles or not, and for far things alone.
fn of_ray_shadows(name: &str) -> bool {
    name.contains("RTShadowTrace")
}

/// `XIAOHU_NATIVE_PC_RENDER_RAY_SHADOWS_AHEAD=1` ([`Programs::ray_shadows`]), off by itself.
fn ray_shadows_ahead_on() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| xiaohu_native_core::switch::on("XIAOHU_NATIVE_PC_RENDER_RAY_SHADOWS_AHEAD"));
    *ON
}

fn mirrors_ahead_on() -> bool {
    crate::system::ram::on("XIAOHU_NATIVE_PC_RENDER_MIRRORS_AHEAD")
}

fn ahead_limit(
    most: usize,
    complete: bool,
    full: bool,
    mirrors_on: bool,
    much_memory: impl FnOnce() -> bool,
    nearly_all: impl FnOnce() -> bool,
) -> usize {
    if complete {
        let reserve = if mirrors_on && most > MIRROR_RESERVE { MIRROR_RESERVE } else { 0 };
        if most <= super::pipelines::KEPT || much_memory() {
            most - reserve
        } else {
            at_start(most, false)
        }
    } else {
        at_start_of(most, full, nearly_all)
    }
}

fn ahead_limit_with_room(
    most: usize,
    complete: bool,
    full: bool,
    mirrors_on: bool,
    room_on: bool,
    much_memory: impl FnOnce() -> bool,
    nearly_all: impl FnOnce() -> bool,
) -> usize {
    let limit = ahead_limit(most, complete, full, mirrors_on, much_memory, nearly_all);
    if room_on && most == super::pipelines::KEPT_ROOM {
        let reserve = if mirrors_on && most > MIRROR_RESERVE { MIRROR_RESERVE } else { 0 };
        let cap = (super::pipelines::KEPT + super::pipelines::ROOM_START_EXTRA).saturating_sub(reserve);
        limit.min(cap)
    } else {
        limit
    }
}

fn usual_limit(most: usize, complete: bool, mirrors_on: bool, nearly_all: impl FnOnce() -> bool) -> usize {
    if complete {
        let reserve = if mirrors_on && most > MIRROR_RESERVE { MIRROR_RESERVE } else { 0 };
        // (Where more may stay than that is made for, it is never fewer than without the switch.)
        (most - reserve).min(USUAL_COMPLETE_MOST).max(at_start(most, false))
    } else {
        at_start(most, nearly_all())
    }
}

/// Selects up to `limit` pipelines to preload from `before`. When `defer_on` is set, pipelines that can never be deferred (compute dispatches and
/// no-depth graphics pipelines) come first so they are not pushed past the preload cap by deferrable world-pass graphics pipelines.
fn ahead_order(before: &[Wanted], limit: usize, defer_on: bool) -> Vec<&Wanted> {
    if !defer_on {
        return before.iter().take(limit).collect();
    }
    before
        .iter()
        .filter(|(of, _)| defer::must_stand_pipeline(of))
        .chain(before.iter().filter(|(of, _)| !defer::must_stand_pipeline(of)))
        .take(limit)
        .collect()
}

/// Selects up to `limit` pipelines to preload from `before`, returning `(ordered, kept_warm)`.
///
/// With `defer_on`, missing graphics can be skipped while `must_stand` cannot, so `must_stand` is promoted from all of `before`.
/// Without `defer_on`, every missing graphics pipeline stalls the frame identically; when `calm_on`, `must_stand` is ordered
/// first only within `&before[..limit]` so cold tail `must_stand` entries never displace warm graphics pipelines past `limit`.
fn ahead_order_for(before: &[Wanted], limit: usize, defer_on: bool, calm_on: bool, warm_on: bool) -> (Vec<&Wanted>, usize) {
    if defer_on {
        return (ahead_order(before, limit, true), 0);
    }
    if !calm_on {
        return (ahead_order(before, limit, false), 0);
    }
    let head = &before[..before.len().min(limit)];
    let kept_warm = if warm_on {
        let tail_must_stand = before[head.len()..].iter().filter(|(of, _)| defer::must_stand_pipeline(of)).count();
        let head_graphics = head.iter().filter(|(of, _)| !defer::must_stand_pipeline(of)).count();
        tail_must_stand.min(head_graphics)
    } else {
        0
    };
    let ordered = head
        .iter()
        .filter(|(of, _)| defer::must_stand_pipeline(of))
        .chain(head.iter().filter(|(of, _)| !defer::must_stand_pipeline(of)))
        .collect();
    (ordered, kept_warm)
}

/// Per-side `Beside` radius under `calm_pipelines`: widens from `CALM_REACH` (8 -> 16 max) to `WARM_REACH` (24 -> 48 max)
/// when `drawn_warm` is on and background workers are already serialised to 1 yielding thread (`beside_yields` or `defer`).
fn beside_reach(warm_on: bool, workers_in_play: usize) -> usize {
    if warm_on && workers_in_play == 1 { super::ahead::WARM_REACH } else { super::ahead::CALM_REACH }
}

/// Applies `pipelines_room` narrowing to [`beside_reach`], returning `(reach, was_narrowed)` so mid-play misses do not burst 48 speculative
/// neighbours into Windows' `D3DSCache` lock and evict upcoming preloads.
fn beside_reach_for(warm_on: bool, workers_in_play: usize, room_on: bool) -> (usize, bool) {
    let base = beside_reach(warm_on, workers_in_play);
    if room_on && base > super::ahead::CALM_REACH {
        (super::ahead::CALM_REACH, true)
    } else {
        (base, false)
    }
}

fn usual_beside() -> &'static super::ahead::Beside {
    static ALL: LazyLock<super::ahead::Beside> = LazyLock::new(|| super::ahead::Beside::of(super::usual::all().to_vec()));
    &ALL
}

/// What the engine's object stands for.
pub(crate) struct Program {
    of: Pipeline,
    /// The engine's words for it.
    words: Arc<[u8]>,
    /// As drawn as a rule, and the form that leaves out pixels of each four ([`super::engine::quad_pixels`]).
    whole: Arc<Made>,
    quad: OnceLock<Arc<Made>>,
    /// The last turn in which a draw had the other form in the place of the usual one, and of the one that leaves pixels out ([`relative`]). 0: none did.
    stood_in: [AtomicU32; 2],
    /// Since when draws go without the usual form, and without the one that leaves pixels out ([`defer`]).
    out: [defer::Out; 2],
    /// The raw form of a dispatch behind the reflections ([`super::rr::raw`]).
    raw: Option<Arc<Made>>,
    pub(crate) samples: u32,
    pub(crate) sample_mask: u32,
    /// Which of the passes a player can leave out it is of ([`light::part_of`]).
    light: u8,
    /// What the engine calls it, and what it is for ([`super::purpose`]).
    pub(super) title: &'static str,
    pub(super) purpose: &'static str,
    /// What of ours follows it while rays find nothing.
    pub(crate) role: Option<super::recorder::estimate::Role>,
}

/// The words the engine described an object with.
pub(crate) type Describe = Box<dyn Fn(usize) -> Option<Arc<[u8]>> + Send + Sync>;

/// The pipeline of a dispatch's raw form ([`super::pack::Pack::with_raw`]).
fn raw_form(of: &Pipeline) -> Pipeline {
    Pipeline { compute: of.compute.map(super::pack::raw_of), ..of.clone() }
}

type Known = (Arc<[u8]>, Option<Arc<Program>>);

pub(crate) struct Programs {
    pub(crate) pipelines: Pipelines,
    /// Whether a compute program has a raw form.
    has_raw: Box<dyn Fn(u64) -> bool + Send + Sync>,
    describe: Describe,
    by_object: RwLock<Map<usize, Known>>,
    /// Draws wait this long for a pipeline that is not made yet; then they are left out.
    wait: Duration,
    /// Which draws go without a pipeline that is not there yet (none: without the switch).
    defer: Option<Defer>,
    /// The list of what is drawn with, for the next start.
    drawn: Option<Drawn>,
    /// Newly met pipelines sent to the sibling preloader (`kin.rs`).
    news: OnceLock<Sender<Pipeline>>,
    /// Last turn whose recency list was written to `drawn`.
    last_lately: AtomicU32,
    /// Names written in the most recent `USED` recency flush (only touched by `pc-pipelines` and clean exit).
    last_lately_set: Mutex<HashSet<Name>>,
    /// Those a draw waited for, whose neighbours nobody has looked up yet ([`Self::work_beside`]).
    lone: (Mutex<VecDeque<Wanted>>, Condvar),
    pub(crate) counts: Counts,
    failed: Mutex<Vec<String>>,
    /// How often each compute program was passed over ([`Programs::passed_over`]).
    over: Mutex<HashMap<u64, u64>>,
}

#[derive(Default)]
pub(crate) struct Counts {
    objects: AtomicU64,
    /// Objects nobody described, or whose description says something new.
    unknown: AtomicU64,
    /// Draws and dispatches left out because their pipeline was not there yet, and because there never will be one.
    pub(crate) late: AtomicU64,
    pub(crate) without: AtomicU64,
    waited_us: AtomicU64,
    /// Draws and dispatches that found theirs not there and waited for it.
    waited: AtomicU64,
    /// Made because a draw waited for one that earlier runs met beside them.
    beside: AtomicU64,
    /// Preloaded from disk cache as creation-order siblings of newly drawn pipelines (`kin.rs`).
    guesses: AtomicU64,
    /// Threads whose draw waits now.
    standing: AtomicU64,
    /// Draws that had the other form of their pipeline because their own was not there: things that fade, drawn whole, and those that look the same; and for
    /// how many pipelines ([`relative`]).
    drawn_whole: AtomicU64,
    drawn_alike: AtomicU64,
    relatives: AtomicU64,
    /// Warm graphics pipelines kept inside the preload cap by `drawn_warm` instead of displaced by cold tail `must_stand`.
    warm_kept: AtomicU64,
    /// Rolling recency flushes and pipeline names written to `drawn.bin` by `drawn_warm`.
    warm_flushes: AtomicU64,
    warm_noted: AtomicU64,
    /// Neighbour prefetches queued with the widened yield-aware `Beside` reach (`WARM_REACH`).
    warm_beside: AtomicU64,
    /// Mid-play neighbour bursts kept narrow (`CALM_REACH`) by `pipelines_room` instead of widening to `WARM_REACH`.
    room_narrowed: AtomicU64,
}

impl Program {
    /// Its programs' hashes: compute, vertex, pixel.
    pub(super) fn hashes(&self) -> [Option<u64>; 3] {
        [self.of.compute, self.of.vertex, self.of.pixel]
    }

    /// Those that draw: vertex, mesh, pixel.
    pub(super) fn drawing(&self) -> [Option<u64>; 3] {
        [self.of.vertex, self.of.mesh, self.of.pixel]
    }

    pub(super) fn mesh(&self) -> Option<u64> {
        self.of.mesh
    }

    /// What a recorder reads of it before a draw or dispatch, in about that order ([`super::book`]).
    pub(super) fn lies(&self, lines: &mut super::book::Lines) {
        use std::slice::from_ref;
        let made = self.whole.instead().unwrap_or(&self.whole);
        lines.of(from_ref(&self.whole));
        lines.of(from_ref(&self.of.compute));
        lines.of(from_ref(&self.title));
        lines.of(from_ref(&made.plan));
        lines.of(from_ref(&made.signature));
        if let Some(state) = made.state() {
            lines.of(from_ref(state));
            // (And where the driver's object begins.)
            lines.at(windows::core::Interface::as_raw(state) as usize);
        }
        let plan = &*made.plan;
        lines.of(from_ref(plan));
        for stage in &plan.stages {
            lines.of(from_ref(stage));
            lines.of(&stage.cbvs);
            lines.of(&stage.raw_srvs);
            lines.of(&stage.srvs);
            lines.of(&stage.uavs);
            for run in stage.srvs.iter().chain(&stage.uavs) {
                lines.of(&run.views);
                lines.of(&run.is_half);
            }
            if let Some(words) = &stage.words {
                lines.of(&words.from);
            }
        }
        lines.of(&plan.slot_ranges);
        lines.of(&plan.slot_entries);
    }

    /// Its programs' hashes, for people.
    pub(crate) fn names(&self) -> String {
        let of = &self.of;
        let mut names: Vec<String> = Vec::new();
        for (stage, hash) in [("cs", of.compute), ("ms", of.mesh), ("vs", of.vertex), ("ps", of.pixel)] {
            names.extend(hash.map(|h| format!("{stage}={h:016x}")));
        }
        names.join(" ")
    }
}

impl Programs {
    pub(crate) fn new(pipelines: Pipelines, describe: Describe, wait: Duration) -> Programs {
        Programs { pipelines, has_raw: Box::new(|_| false), describe, by_object: RwLock::default(), wait, defer: None, drawn: None, news: OnceLock::new(), last_lately: AtomicU32::new(0), last_lately_set: Mutex::default(), lone: Default::default(), counts: Counts::default(), failed: Mutex::default(), over: Mutex::default() }
    }

    /// With the raw forms of `pack`.
    pub(crate) fn with_raw_of(self, pack: Arc<super::pack::Pack>) -> Programs {
        Programs { has_raw: Box::new(move |hash| pack.has_raw(hash, super::desc::Stage::Compute)), ..self }
    }

    /// Draws that may be missing go without what is not there yet ([`defer`]).
    pub(super) fn deferring(self, defer: Option<Defer>) -> Programs {
        Programs { defer, ..self }
    }

    /// Writes down from now on what is drawn with.
    pub(crate) fn noted_in(self, drawn: Option<Drawn>) -> Programs {
        Programs { drawn, ..self }
    }

    /// Makes what was drawn with in earlier runs, the first of `before` first, and leaves room for what is new. (Behind what a draw waits for.)
    pub(crate) fn ahead(&self, before: &[Wanted]) {
        let limit = ahead_limit_with_room(
            self.pipelines.most(),
            complete_at_start(),
            full_at_start(),
            mirrors_ahead_on(),
            super::pipelines::pipelines_room(),
            super::pipelines::much_memory,
            nearly_all,
        );
        let limit = with_own(limit, self.pipelines.most(), own_at_start);
        let (ordered, kept_warm) = ahead_order_for(before, limit, self.defer.is_some(), super::pipelines::calm_pipelines(), drawn_warm());
        if kept_warm > 0 {
            self.counts.warm_kept.fetch_add(kept_warm as u64, Relaxed);
        }
        for (of, quad) in ordered {
            drop(self.pipelines.prepare(of, *quad));
        }
    }

    /// Makes what runs usually draw with ([`super::usual`]), as far as the room of [`Self::ahead`] goes, behind the `before` of this PC's own runs.
    /// How many that are, and how many of the list had none on disk or no room any more (where there is no room at all nobody looks on disk, and all of
    /// them count as the latter). `ram`: what the PC has.
    pub(crate) fn usual(&self, before: &[Wanted], ram: Option<crate::system::ram::Ram>) -> [usize; 3] {
        let limit = usual_limit(self.pipelines.most(), complete_at_start(), mirrors_ahead_on(), nearly_all);
        let room = limit.saturating_sub(before.len()).min(super::usual::room(ram));
        let mut all = super::usual::wanted(before);
        let listed = all.len();
        // (No room at all: not one of them comes in, and to look each up is to put its recipe together for nothing. A player's log of 31 Dec 2026, by the
        // author of pull request 24: 136 ms of a start for 2,856 of them, with 6,197 drawn with and 6,144 that may come in.)
        if room == 0 {
            return [0, 0, listed];
        }
        // (One that is not on disk would be compiled beside the game. That is for the step before play.)
        all.retain(|(of, quad)| self.pipelines.missing(of, *quad).is_ok_and(|(what, _)| what == super::pipelines::Missing::Nothing));
        let there = all.len();
        let defer_on = self.defer.is_some();
        let calm_on = super::pipelines::calm_pipelines();
        let warm_on = drawn_warm();
        if !defer_on && calm_on {
            if warm_on {
                let head_len = all.len().min(room);
                let tail_ms = all[head_len..].iter().filter(|(of, _)| defer::must_stand_pipeline(of)).count();
                let head_gr = all[..head_len].iter().filter(|(of, _)| !defer::must_stand_pipeline(of)).count();
                self.counts.warm_kept.fetch_add(tail_ms.min(head_gr) as u64, Relaxed);
            }
            all.truncate(room);
        }
        if defer_on || calm_on {
            let mut ordered = Vec::with_capacity(all.len());
            ordered.extend(all.iter().filter(|(of, _)| defer::must_stand_pipeline(of)).cloned());
            ordered.extend(all.iter().filter(|(of, _)| !defer::must_stand_pipeline(of)).cloned());
            all = ordered;
        }
        all.truncate(room);
        all.iter().for_each(|(of, quad)| drop(self.pipelines.prepare(of, *quad)));
        [all.len(), listed - there, there - all.len()]
    }

    /// Under `XIAOHU_NATIVE_PC_RENDER_DEFER=1`, preloads remaining kept compute pipelines from `before` and `usual` into free room after the world
    /// has drawn: compute dispatches can never be left out, so having them resident avoids 50–150 ms stalls on Windows' shader cache lock mid-play.
    pub(crate) fn compute_ahead(&self, before: &[Wanted], ram: Option<crate::system::ram::Ram>) -> usize {
        if self.defer.is_none() {
            return 0;
        }
        let s = self.pipelines.stats();
        let room = self.pipelines.most().saturating_sub(s.made.saturating_sub(s.gone) as usize).min(super::usual::room(ram));
        let all = before.iter().chain(super::usual::all()).filter(|(of, _)| of.compute.is_some());
        all.filter(|(of, quad)| self.pipelines.prepare_kept(of, *quad)).take(room).count()
    }

    /// Makes what mirrors are drawn with, as far as it is kept on disk and there is room (`XIAOHU_NATIVE_PC_RENDER_MIRRORS_AHEAD=0`: not). How many that are.
    ///
    /// The first mirror of a run wants all of it at once, and one thread records it, one pipeline after the other: 168 of them were 953 ms of one frame, each
    /// 6 to 29 ms from disk (29 Dec 2026). The list of [`super::usual`] has them far behind what every run draws with, where a start has no room any more. They
    /// are known by the names of their programs, which are there once the engine has made its pipelines ([`super::purpose::met`]).
    pub(crate) fn mirrors(&self, before: &[Wanted], ram: Option<crate::system::ram::Ram>) -> usize {
        if !mirrors_ahead_on() {
            return 0;
        }
        let s = self.pipelines.stats();
        let room = self.pipelines.most().saturating_sub(s.made.saturating_sub(s.gone) as usize).min(super::usual::room(ram));
        let is_one = |of: &Pipeline| [of.compute, of.pixel, of.mesh, of.vertex].into_iter().any(|hash| of_a_mirror(super::purpose::title([hash])));
        let all = before.iter().chain(super::usual::all()).filter(|(of, _)| is_one(of));
        let count = all.clone().filter(|(of, quad)| self.pipelines.prepare_kept(of, *quad)).take(room).count();
        // (Those of this PC's own list that a start had asked for already as well.)
        if super::pipelines::ahead_stays() {
            all.for_each(|(of, quad)| _ = self.pipelines.goes_late(of, *quad));
        }
        count
    }

    /// Makes the programs for the sun's traced shadows, as far as they are kept on disk and there is room
    /// (`XIAOHU_NATIVE_PC_RENDER_RAY_SHADOWS_AHEAD=1`; `None` without it). How many that are.
    ///
    /// Each takes the driver 100 to 150 ms even from disk, and one thread records them behind each other: after 21 minutes of play a player's first frame with
    /// the three for far things alone stood 368 ms for them (150, 97 and 121; 29 Dec 2026), though 8,661 pipelines had been made ahead. They are in no list
    /// before they are first drawn with, but their names are known once the engine has made its pipelines ([`super::purpose::met`]).
    pub(crate) fn ray_shadows(&self) -> Option<usize> {
        if !ray_shadows_ahead_on() {
            return None;
        }
        let s = self.pipelines.stats();
        let room = self.pipelines.most().saturating_sub(s.made.saturating_sub(s.gone) as usize);
        let all: Vec<Pipeline> = super::purpose::known(of_ray_shadows)
            .into_iter()
            .map(|hash| Pipeline { compute: Some(hash), mesh: None, vertex: None, pixel: None, graphics: None })
            .collect();
        let count = all.iter().filter(|of| self.pipelines.prepare_kept(of, false)).take(room).count();
        // (Made last and drawn with by nobody yet, they would be the first to go.)
        if super::pipelines::ahead_stays() {
            all.iter().for_each(|of| _ = self.pipelines.goes_late(of, false));
        }
        Some(count)
    }

    /// Has the driver compile what is in this PC's own list ([`super::met`]) and not kept yet: some pipelines more after each run. How many that were.
    /// (AMD's compiler gets them from the threads for pipelines, when nothing else is to do: a crash of its there does not end the game, and here it would.)
    pub(crate) fn keep(&self, list: &Path) -> usize {
        let all = created::pipelines(list).unwrap_or_default();
        if super::filling::amds_compiler() {
            let new: Vec<_> = all.iter().filter(|of| matches!(self.pipelines.missing(of, false), Ok((Missing::Whole, _)))).collect();
            new.iter().for_each(|of| drop(self.pipelines.prepare(of, false)));
            return new.len();
        }
        all.iter().filter(|of| self.pipelines.keep(of, false) == Ok(true)).count()
    }

    /// A turn of the pipelines is over ([`Pipelines::turn`]). Now and then it is written down what was drawn with lately.
    ///
    /// # Safety
    /// As there.
    pub(crate) unsafe fn turn(&self, through: &dyn Fn(Instant) -> bool) {
        // SAFETY: the caller's.
        let now = unsafe { self.pipelines.turn(through) };
        if let Some(line) = self.defer.as_ref().and_then(|d| d.minute(self.pipelines.left_out(), Instant::now())) {
            tracing::info!("PC renderer: {line}");
        }
        let warm = drawn_warm();
        if let Some((since, is_warm)) = lately_window_for(now, self.last_lately.load(Relaxed), flush_drawn_lately(), warm, super::frames::world_drawn())
            && let Some(d) = &self.drawn
        {
            let names = self.pipelines.wanted_since(since);
            let write = if is_warm {
                let mut prev = self.last_lately_set.lock().unwrap_or_else(|e| e.into_inner());
                lately_changed(&mut prev, &names)
            } else {
                if !names.is_empty() {
                    let mut prev = self.last_lately_set.lock().unwrap_or_else(|e| e.into_inner());
                    prev.clear();
                    prev.extend(names.iter().copied());
                }
                true
            };
            if write {
                if is_warm {
                    self.counts.warm_flushes.fetch_add(1, Relaxed);
                    self.counts.warm_noted.fetch_add(names.len() as u64, Relaxed);
                }
                d.lately(&names);
            }
            self.last_lately.store(now, Relaxed);
        }
    }

    /// Writes pipelines drawn since the last `lately` tick without blocking (for clean exit before `drawn_is_written`).
    pub(crate) fn note_lately_now(&self) {
        let warm = drawn_warm();
        if !flush_drawn_lately() && !warm {
            return;
        }
        let Some(d) = &self.drawn else { return };
        let now = self.pipelines.turn_now();
        let last = self.last_lately.load(Relaxed);
        if now <= last {
            return;
        }
        let since = last.saturating_add(1).max(1);
        if let Some(names) = self.pipelines.try_wanted_since(since)
            && !names.is_empty()
        {
            let write = match self.last_lately_set.try_lock() {
                Ok(mut prev) => lately_changed(&mut prev, &names),
                Err(_) => true,
            };
            if write {
                if warm {
                    self.counts.warm_flushes.fetch_add(1, Relaxed);
                    self.counts.warm_noted.fetch_add(names.len() as u64, Relaxed);
                }
                d.lately(&names);
            }
            self.last_lately.store(now, Relaxed);
        }
    }

    /// A pipeline somebody is about to draw with. Whether a draw will stand for it is not known yet: with [`defer`] that is said by the draw, so this one does not
    /// go before those others do stand for (except compute and no-depth pipelines, which always stand).
    fn first_asked(&self, of: &Pipeline, quad: bool) -> Arc<Made> {
        if self.defer.is_some() && !defer::must_stand_pipeline(of) { self.pipelines.get_for_left_out(of, quad) } else { self.pipelines.get(of, quad) }
    }

    fn note(&self, of: &Pipeline, quad: bool, words: &[u8]) {
        if let Some(d) = &self.drawn
            && d.note(of, quad, words)
            && !quad
            && super::frames::world_drawn()
            && crate::engine::parts::SHADER_KIN.works()
            && let Some(news) = self.news.get()
        {
            let _ = news.send(of.clone());
        }
    }

    /// Preloads creation-order sibling pipelines from disk whenever play draws with a new pipeline ([`super::kin`]).
    pub(super) fn follow(&self, kin: impl FnOnce() -> super::kin::Listed) {
        let (tell, hears) = channel();
        let mut kin = kin();
        if self.news.set(tell).is_err() {
            return;
        }
        for of in hears {
            if !crate::engine::parts::SHADER_KIN.works() {
                continue;
            }
            for likely in kin.met(&of) {
                if !crate::engine::parts::SHADER_KIN.works() {
                    break;
                }
                if self.counts.guesses.load(Relaxed) < super::kin::MOST && self.guess(&likely) {
                    self.counts.guesses.fetch_add(1, Relaxed);
                }
            }
        }
    }

    /// Preloads one guessed pipeline from disk cache only (never compiling speculatively, and only with free RAM headroom).
    fn guess(&self, of: &Pipeline) -> bool {
        let kept = super::kin::has_headroom(crate::system::ram::now()) && self.pipelines.missing(of, false).is_ok_and(|(m, _)| matches!(m, Missing::Nothing));
        if kept {
            return self.pipelines.prepare_kept(of, false);
        }
        false
    }

    /// What an API object of the engine's draws with. `None`: nobody knows it.
    pub(crate) fn of(&self, object: usize) -> Option<Arc<Program>> {
        let words = (self.describe)(object)?;
        if let Some((w, p)) = self.by_object.read().unwrap_or_else(|e| e.into_inner()).get(&object)
            && Arc::ptr_eq(w, &words)
        {
            return p.clone();
        }
        let program = match created::pipeline(&words) {
            Ok(of) => {
                let whole = self.first_asked(&of, false);
                self.note(&of, false, &words);
                // (Not noted: the list is of what the engine described.)
                let raw = of.compute.filter(|&hash| (self.has_raw)(hash)).map(|_| self.pipelines.get(&raw_form(&of), false));
                let (samples, sample_mask) = of.graphics.as_ref().map_or((1, 1), |g| (g.samples.Count.max(1), g.sample_mask));
                self.counts.objects.fetch_add(1, Relaxed);
                let title = super::purpose::title([of.compute, of.pixel, of.mesh, of.vertex]);
                let light = light::part_of(&of, title);
                let purpose = super::purpose::of_program(title);
                Some(Arc::new(Program { light, title, purpose, role: super::recorder::estimate::role_of(&of), of, words: words.clone(), whole, quad: OnceLock::new(), stood_in: Default::default(), out: Default::default(), raw, samples, sample_mask }))
            }
            Err(why) => {
                self.counts.unknown.fetch_add(1, Relaxed);
                self.say(&format!("a pipeline's description: {why}"));
                None
            }
        };
        program.iter().for_each(|p| super::record::uses(|| p.names()));
        self.by_object.write().unwrap_or_else(|e| e.into_inner()).insert(object, (words, program.clone()));
        program
    }

    /// The pipeline to draw with now. `None`: not yet, or never (counted), or the player wants none of it. What is not there yet is waited for.
    pub(crate) fn ready<'a>(&self, p: &'a Program, quad: bool) -> Option<&'a Arc<Made>> {
        self.ready_for(p, quad, |_| None)
    }

    /// The same for a draw, which may go without what is not there yet ([`defer`]). `draw` says what it is like, and is asked only then.
    pub(super) fn ready_for<'a>(&self, p: &'a Program, quad: bool, draw: impl FnOnce(&super::plan::Plan) -> Option<Draw>) -> Option<&'a Arc<Made>> {
        if light::left_out(p.light) {
            light::counts(p.light);
            return None;
        }
        // (Until it is made, and if it never is, the usual one goes on.)
        if let Some(raw) = p.raw.as_ref().filter(|_| super::rr::takes_raw(p.of.compute)) {
            if self.pipelines.want(raw) {
                static SAID: std::sync::Once = std::sync::Once::new();
                SAID.call_once(|| tracing::info!("Ray Reconstruction: the programs behind the reflections run in their raw forms"));
                return Some(raw);
            }
            if raw.failed().is_none() {
                // (Its state may have gone while nobody wanted it.)
                let _ = self.pipelines.get(&raw_form(&p.of), false);
            }
        }
        let with_mask = || {
            self.note(&p.of, true, &p.words);
            if super::pipelines::calm_pipelines()
                && relative::on()
                && relative::of(&p.of, true).is_some()
                && p.whole.instead().unwrap_or(&p.whole).state().is_some()
            {
                self.pipelines.prepare_stand_in(&p.of, true)
            } else {
                self.first_asked(&p.of, true)
            }
        };
        // (Where the driver did not take the form for this card, it is the usual one that was made instead.)
        let made = if quad { p.quad.get_or_init(with_mask) } else { &p.whole };
        let made = made.instead().unwrap_or(made);
        if self.pipelines.want(made) {
            return Some(made);
        }
        if let Some(why) = made.failed() {
            self.counts.without.fetch_add(1, Relaxed);
            self.say(why);
            return None;
        }
        if relative::on()
            && let Some(other) = self.relative(p, quad)
        {
            return Some(other);
        }
        if let Some(defer) = &self.defer
            && !self.wait.is_zero()
            && let Some(draw) = draw(&made.plan)
            && defer::may_be_missing(draw, &p.of, &made.plan)
            && let Some(answer) = self.goes_without(defer, p, quad, made, draw.phase)
        {
            return answer;
        }
        // (It may only have been asked for ahead of its time, or its state went because nobody wanted it for long: now it is wanted.)
        let _ = self.pipelines.get(&p.of, quad);
        if let Some(of) = made.stuck() {
            self.counts.late.fetch_add(1, Relaxed);
            self.say(&format!("{of}: the driver has been compiling it for more than half a minute; what it draws is left out until it is there"));
            return None;
        }
        let began = Instant::now();
        self.counts.standing.fetch_add(1, Relaxed);
        self.counts.waited.fetch_add(u64::from(!self.wait.is_zero()), Relaxed);
        self.wants_neighbours(&p.of, quad);
        let there = !self.wait.is_zero() && made.wait(self.wait).is_some();
        self.counts.standing.fetch_sub(1, Relaxed);
        self.counts.waited_us.fetch_add(began.elapsed().as_micros() as u64, Relaxed);
        slow::spent(On::Programs, began.elapsed());
        if let Some(defer) = self.defer.as_ref().filter(|_| !self.wait.is_zero()) {
            defer.stood(began.elapsed());
        }
        if let Some(usual) = made.instead().filter(|usual| !there && self.pipelines.want(usual)) {
            return Some(usual);
        }
        if !there {
            // (Whoever asks only once would else never hear why.)
            made.failed().inspect(|why| self.say(why));
            self.counts.late.fetch_add(1, Relaxed);
            /// So many are named.
            const TOLD: u64 = 32;
            static SAID: AtomicU64 = AtomicU64::new(0);
            if !self.wait.is_zero() && made.failed().is_none() && SAID.fetch_add(1, Relaxed) < TOLD {
                tracing::warn!(
                    "PC renderer: {} {}: its pipeline was not there after {} s, and what it was to draw or work out just now is missing (for good, if the engine does that only once)",
                    p.names(),
                    p.title,
                    self.wait.as_secs()
                );
            }
        }
        there.then_some(made)
    }

    /// A draw that may be missing finds its pipeline not there. `None`: it stands all the same. Else what it draws with, if that came in the moment a frame's draws
    /// have for what lies on disk; or nothing, and it is left out.
    fn goes_without<'a>(&self, defer: &Defer, p: &'a Program, quad: bool, made: &'a Arc<Made>, phase: Option<u32>) -> Option<Option<&'a Arc<Made>>> {
        /// Of so many the log tells one by one.
        const TOLD: u32 = 64;
        static SAID: AtomicU32 = AtomicU32::new(0);
        let own = if quad { p.quad.get()? } else { &p.whole };
        // (What was made in the place of another is not asked for by the same description.)
        if !Arc::ptr_eq(own, made) {
            return None;
        }
        let (out, now) = (&p.out[usize::from(quad)], Instant::now());
        let Goes::Without { first, shortly } = defer.goes(out, self.pipelines.left_out(), now) else { return None };
        if first {
            // (Asked for once, not with each draw.)
            let _ = self.pipelines.get_for_left_out(&p.of, quad);
            self.wants_neighbours(&p.of, quad);
        }
        if shortly
            && !self.pipelines.is_known_not_kept(made)
            && defer.shortly(|most| {
                let began = Instant::now();
                self.pipelines.is_kept(made) && made.wait(most.saturating_sub(began.elapsed())).is_some()
            })
        {
            return Some(Some(made));
        }
        if first && SAID.fetch_add(1, Relaxed) < TOLD {
            let phase = phase.map_or_else(String::new, crate::engine::order::phase_name);
            tracing::info!("PC renderer: {} {}: left out in \"{phase}\" until its pipeline is there", p.names(), p.title);
        }
        defer.left_out(out, phase, now);
        self.counts.late.fetch_add(1, Relaxed);
        Some(None)
    }

    /// A dispatch goes without its pipeline. What it should have written stays as it was, and a draw that takes its numbers from there takes old ones, or
    /// some nobody wrote: so the log names the program and the frame, at the first time and whenever there were twice as many. (Not what the player
    /// leaves out.)
    pub(crate) fn passed_over(&self, p: &Program, frame: u64) {
        let Some(hash) = p.of.compute.filter(|_| !light::left_out(p.light)) else { return };
        let times = {
            let mut over = self.over.lock().unwrap_or_else(|e| e.into_inner());
            let times = over.entry(hash).or_default();
            *times += 1;
            *times
        };
        if times.is_power_of_two() {
            tracing::warn!("PC renderer: compute pass cs={hash:016x} left out in frame {frame}, for want of its pipeline ({times} times so far)");
        }
    }

    /// The other form of a pipeline whose own is not there (`quad`: the one that leaves pixels out), if that is there and may draw in its place. (To be drawn with
    /// the mask of all four pixels where there was none: that is what the recorder has then.) Its own is made meanwhile.
    fn relative<'a>(&self, p: &'a Program, quad: bool) -> Option<&'a Arc<Made>> {
        /// Of so many cases the log tells one by one.
        const TOLD: u64 = 64;
        let how = relative::of(&p.of, quad)?;
        let other = if quad { &p.whole } else { p.quad.get()? };
        let other = other.instead().unwrap_or(other);
        if !self.pipelines.want(other) {
            return None;
        }
        let now = self.pipelines.turn_now();
        let last = p.stood_in[usize::from(quad)].swap(now, Relaxed);
        if last == 0 || now.saturating_sub(last) > relative::APART {
            // (Asked for once, not with each draw. While it is wanted like this its state does not go.)
            if super::pipelines::calm_pipelines() {
                let _ = self.pipelines.prepare_stand_in(&p.of, quad);
            } else {
                let _ = self.first_asked(&p.of, quad);
                self.wants_neighbours(&p.of, quad);
            }
            if self.counts.relatives.fetch_add(1, Relaxed) < TOLD {
                let as_what = if how == StandsIn::Whole { "it should fade and is drawn whole" } else { "it looks the same" };
                tracing::info!("PC renderer: {}: drawn with the other form until its own is there: {as_what}", p.names());
            }
        }
        if how == StandsIn::Whole { &self.counts.drawn_whole } else { &self.counts.drawn_alike }.fetch_add(1, Relaxed);
        Some(other)
    }

    /// Whether a draw that waits brings the pipelines beside its own ([`Drawn::knows_neighbours`]): then somebody is to be at [`Self::work_beside`].
    pub(crate) fn brings_neighbours(&self) -> bool {
        !self.wait.is_zero()
            && (self.drawn.as_ref().is_some_and(Drawn::knows_neighbours) || (complete_at_start() && !super::usual::all().is_empty()))
    }

    /// A draw waits for a pipeline. Its thread only says so: to look 128 of them up takes longer than one from disk.
    fn wants_neighbours(&self, of: &Pipeline, quad: bool) {
        /// More than ever wait; what comes after that is only made when it is drawn with.
        const MOST: usize = 64;
        if self.brings_neighbours() {
            let mut lone = self.lone.0.lock().unwrap_or_else(|e| e.into_inner());
            if lone.len() < MOST {
                lone.push_back((of.clone(), quad));
                self.lone.1.notify_one();
            }
        }
    }

    /// Has those made that earlier runs met beside what draws wait for, until the process ends.
    pub(crate) fn work_beside(&self) {
        loop {
            drop(self.lone.1.wait_while(self.lone.0.lock().unwrap_or_else(|e| e.into_inner()), |lone| lone.is_empty()));
            self.bring_neighbours();
        }
    }

    /// The same for those that wait now. Only of one that is kept on disk, and only what is kept there: whoever has no more than the one to compile gets the
    /// processor for that.
    pub(super) fn bring_neighbours(&self) {
        let next = || self.lone.0.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
        let complete = complete_at_start();
        while let Some((of, quad)) = next() {
            let kept = self.pipelines.missing(&of, quad).is_ok_and(|(what, _)| what == super::pipelines::Missing::Nothing);
            // (Not asked for the others otherwise: what is given out once is not given out again for a while.)
            if !kept {
                continue;
            }
            let turn = self.pipelines.turn_now();
            let calm = super::pipelines::calm_pipelines();
            let (reach, narrowed) = beside_reach_for(drawn_warm(), self.pipelines.ahead_workers_in_play(), super::pipelines::pipelines_room());
            if calm && narrowed {
                self.counts.room_narrowed.fetch_add(1, Relaxed);
            }
            let wide = reach > super::ahead::CALM_REACH;
            let queue = |of: &Pipeline, quad: bool| if complete || super::pipelines::beside_first() { self.pipelines.prepare_beside(of, quad) } else { self.pipelines.prepare_kept(of, quad) };
            let mut added = 0u64;
            let drawn_knows = complete && self.drawn.as_ref().is_some_and(|d| d.knows_neighbour(&of, quad));
            if let Some(drawn) = self.drawn.as_ref() {
                added += if calm {
                    let list = if wide {
                        drawn.beside_near_within(&of, quad, turn, super::pipelines::STAYS, reach)
                    } else {
                        drawn.beside_near(&of, quad, turn, super::pipelines::STAYS)
                    };
                    list.into_iter().filter(|(of, quad)| queue(of, *quad)).count() as u64
                } else {
                    drawn.beside(&of, quad, turn, super::pipelines::STAYS).filter(|(of, quad)| queue(of, *quad)).count() as u64
                };
            }
            if !drawn_knows && complete {
                let name = super::ahead::name_of(&of, quad);
                added += if calm {
                    let list = if wide {
                        usual_beside().beside_near_within(name, turn, super::pipelines::STAYS, reach)
                    } else {
                        usual_beside().beside_near(name, turn, super::pipelines::STAYS)
                    };
                    list.into_iter().filter(|(of, quad)| queue(of, *quad)).count() as u64
                } else {
                    usual_beside().beside(name, turn, super::pipelines::STAYS).filter(|(of, quad)| queue(of, *quad)).count() as u64
                };
            }
            self.counts.beside.fetch_add(added, Relaxed);
            if calm && wide && added > 0 {
                self.counts.warm_beside.fetch_add(added, Relaxed);
            }
        }
    }

    fn say(&self, why: &str) {
        let mut f = self.failed.lock().unwrap_or_else(|e| e.into_inner());
        if f.len() < 40 && !f.iter().any(|w| w == why) {
            tracing::warn!(why, "PC renderer: a pipeline that will not draw");
            f.push(why.to_owned());
        }
    }

    pub(crate) fn waiting(&self) -> u64 {
        self.pipelines.stats().waiting
    }

    /// How draws wait, for the player ([`crate::panels::building`]).
    pub(super) fn waits(&self) -> crate::panels::building::Counts {
        let s = self.pipelines.stats();
        let [standing, waited] = [&self.counts.standing, &self.counts.waited_us].map(|n| n.load(Relaxed));
        crate::panels::building::Counts { standing, waited, compiled: s.made.saturating_sub(s.from_disk), loaded: s.from_disk }
    }

    /// Draws left out until their pipeline was there, and pipelines made.
    pub(super) fn late(&self) -> u64 {
        self.counts.late.load(Relaxed)
    }

    pub(super) fn made(&self) -> u64 {
        self.pipelines.stats().made
    }

    pub(crate) fn line(&self) -> String {
        let (c, s) = (&self.counts, self.pipelines.stats());
        let n = |v: &AtomicU64| v.load(Relaxed);
        format!(
            "pipelines: {} objects of the engine's ({} not understood), {} made in {:.0} ms of threads (longest {:.0} ms), {} of them from disk in {:.0} ms, {} gone again ({} \
             may stay), {} waiting, {} failed; \
             {} draws left out until theirs is there, {} for good; waited {} ms; {} root signatures; {}; {} drawn with so far, in all runs; {} times a draw stood \
             before one that was not there yet; {} asked for beside one a draw waited for; {} guessed from creation-order siblings",
            n(&c.objects),
            n(&c.unknown),
            s.made,
            s.milliseconds,
            s.longest_milliseconds,
            s.from_disk,
            s.from_disk_milliseconds,
            s.gone,
            self.pipelines.most(),
            s.waiting,
            s.failed,
            n(&c.late),
            n(&c.without),
            n(&c.waited_us) / 1000,
            s.signatures,
            self.pipelines.kept(),
            self.drawn.as_ref().map_or(0, Drawn::len),
            n(&c.waited),
            n(&c.beside),
            n(&c.guesses)
        ) + &if relative::on() {
            let [whole, alike, of] = [&c.drawn_whole, &c.drawn_alike, &c.relatives].map(n);
            format!("; for {of} that were not there yet the other form drew: {whole} draws of what should fade, whole, and {alike} that look the same")
        } else {
            String::new()
        } + &{
            let [kept, flushes, noted, wide] = [&c.warm_kept, &c.warm_flushes, &c.warm_noted, &c.warm_beside].map(n);
            if kept > 0 || flushes > 0 || wide > 0 || crate::engine::parts::DRAWN_WARM.is_in_place() {
                format!("; drawn_warm: kept {kept} warm at start, flushed {noted} names in {flushes} turns, {wide} wide beside")
            } else {
                String::new()
            }
        } + &{
            let pauses = self.pipelines.room_pauses();
            let narrowed = n(&c.room_narrowed);
            if pauses > 0 || narrowed > 0 || crate::engine::parts::PIPELINES_ROOM.is_in_place() {
                format!("; pipelines_room: cap {}, {pauses} beside cooldown pauses, {narrowed} wide beside capped", self.pipelines.most())
            } else {
                String::new()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use super::{
        MIRROR_RESERVE, WARM_LATELY, ahead_limit, ahead_limit_with_room, ahead_order, ahead_order_for, at_start, at_start_of, beside_reach, beside_reach_for, lately_changed, lately_window_for, of_a_mirror, of_ray_shadows,
        usual_limit, with_own,
    };
    use crate::render::ahead::{
        Beside, CALM_REACH, WARM_REACH, name_of,
        tests::{compute, of},
    };
    use crate::render::pipelines::{KEPT, KEPT_ROOM, ROOM_START_EXTRA, STAYS, kept_with};

    #[test]
    fn mirrors_are_known_by_name() {
        assert!(["PS_MirrorReflectionDeferredTextured", "VS_MirrorReflectionPedTransformSkinD", "PS_MIRROR_PBR_MATERIAL_SKIN", "CS_ResolveToMirrorGBuffer"].iter().all(|n| of_a_mirror(n)));
        assert!(!["", "PS_DeferredTextured", "CS_RaytracingResolve"].iter().any(|n| of_a_mirror(n)));
    }

    #[test]
    fn the_suns_traced_shadows_are_known_by_name() {
        assert!(["CS_RTShadowTrace32HQ", "CS_RTShadowTrace32TemporalHQ_OneOver8RPP_TiledFarOnly"].iter().all(|n| of_ray_shadows(n)));
        assert!(!["", "CS_IrradianceCache_GenerateShadowTraceArgs", "CS_ShadowRenderTiledCascades"].iter().any(|n| of_ray_shadows(n)));
    }

    #[test]
    fn a_start_makes_three_quarters_or_nearly_all() {
        let of = |nearly_all| [32, 64].map(|gb: u64| at_start(kept_with(gb << 30, 0, None), nearly_all));
        assert_eq!((of(true), of(false)), ([7_680, 15_360], [6_144, 12_288]));
        // 16 GB, most of it free: as many stay, three quarters of them come at the start.
        assert_eq!(at_start(kept_with(16 << 30, 12 << 30, Some(2048)), false), 6_144);
    }

    #[test]
    fn full_at_start_preloads_all_kept_pipelines_on_sixteen_gb() {
        let small = kept_with(16 << 30, 6 << 30, None);
        assert_eq!(at_start_of(small, false, || false), 3_072);
        assert_eq!(at_start_of(small, true, || panic!("short-circuited when full")), 4_096);
        let roomy = kept_with(16 << 30, 12 << 30, Some(2048));
        assert_eq!(at_start_of(roomy, true, || false), 8_192);
    }

    #[test]
    fn a_small_pc_can_make_all_of_its_own_list_but_the_mirrors_room() {
        let small = kept_with(16 << 30, 6 << 30, None);
        let stock = at_start(small, false);
        assert_eq!([false, true].map(|own| with_own(stock, small, || own)), [3_072, 4_096 - MIRROR_RESERVE]);
        // It never takes any away, and where more or fewer may stay it is not even asked.
        assert_eq!(with_own(4_096, small, || true), 4_096);
        assert_eq!([(6_144, 8_192), (75, 100)].map(|(limit, most)| with_own(limit, most, || panic!("not asked"))), [6_144, 75]);
    }

    #[test]
    fn complete_at_start_reserves_mirror_room_and_fills_usual_safely() {
        let small = kept_with(16 << 30, 6 << 30, None);
        let roomy = kept_with(16 << 30, 12 << 30, Some(2048));
        // OFF matches stock (and existing AHEAD_FULL).
        assert_eq!(ahead_limit(small, false, false, true, || panic!("unused when off"), || false), 3_072);
        assert_eq!(usual_limit(small, false, true, || false), 3_072);
        // ON: leaves MIRROR_RESERVE slots for mirrors on 4,096 caps and on 8,192+ with >=20 GiB RAM,
        // while keeping 16 GB PCs at 6,144 on 8,192 caps so preload never adds +1,760 PSOs on 16 GB.
        assert_eq!(ahead_limit(small, true, false, true, || false, || panic!("short-circuited")), 4_096 - MIRROR_RESERVE);
        assert_eq!(usual_limit(small, true, true, || panic!("short-circuited")), 4_096 - MIRROR_RESERVE);
        assert_eq!(ahead_limit(roomy, true, false, true, || false, || false), 6_144);
        assert_eq!(ahead_limit(roomy, true, false, true, || true, || false), 8_192 - MIRROR_RESERVE);
        assert_eq!(usual_limit(roomy, true, true, || false), 6_144);
        // A PC with so much memory that 16,384 may stay has as many with it as without.
        assert_eq!([true, false].map(|on| usual_limit(16_384, on, true, || false)), [12_288; 2]);
        // Without MIRRORS_AHEAD, all 4,096 slots go to ahead/usual.
        assert_eq!(ahead_limit(small, true, false, false, || false, || false), 4_096);
        assert_eq!(usual_limit(small, true, false, || false), 4_096);
    }

    /// (After pull request 24. Without a card that has D3D12 it says nothing, as the other tests with a device.)
    #[test]
    fn the_usual_list_is_not_looked_up_where_no_room_is_left() {
        use std::sync::Arc;
        use std::time::Duration;

        use super::Programs;
        use crate::render::desc::Pipeline;
        use crate::render::pack::tests::pack;
        use crate::render::pipelines::Pipelines;

        let Some(device) = crate::d3d::tests::device() else { return };
        let pipelines = Pipelines::new(&device, Arc::new(pack("usual-room", &[])), 1).unwrap();
        let programs = Programs::new(pipelines, Box::new(|_| None), Duration::from_secs(5));
        // (A list as long as what may stay leaves no room for the one of `usual.bin`.)
        let most = programs.pipelines.most();
        let before: Vec<(Pipeline, bool)> =
            (0..most as u64).map(|h| (Pipeline { compute: Some(h + 1), mesh: None, vertex: None, pixel: None, graphics: None }, false)).collect();
        // (None where `XIAOHU_NATIVE_USUAL_LIST=0` holds for this PC: then there is nothing to look up either way.)
        let listed = crate::render::usual::wanted(&before).len();
        // Not one of them is looked up: with a pack that has nothing each would count as "not on disk", the second number.
        assert_eq!(programs.usual(&before, None), [0, 0, listed]);
        let s = programs.pipelines.stats();
        assert_eq!((s.made, s.waiting), (0, 0));
        // With room they are looked up as ever, and this pack has none of them.
        assert_eq!(programs.usual(&[], None), [0, crate::render::usual::wanted(&[]).len(), 0]);
    }

    #[test]
    fn usual_beside_returns_neighbours_with_cooldown() {
        let list: Vec<_> = (1..=140u64).map(|h| (of(&compute(h)), false)).collect();
        let beside = Beside::of(list.clone());
        let known = name_of(&list[70].0, false);
        let unknown = name_of(&of(&compute(999)), false);
        assert!(beside.contains(known) && !beside.contains(unknown));
        let first: Vec<_> = beside.beside(known, 1, STAYS).collect();
        assert_eq!(first.len(), 64);
        // Repeated misses within STAYS turns do not re-queue the same chunk (and `contains` stays true).
        assert_eq!(beside.beside(known, 10, STAYS).count(), 0);
        assert!(beside.contains(known));
        // Past STAYS turns, the chunk can be prefetched again.
        assert_eq!(beside.beside(known, 1 + STAYS + 1, STAYS).count(), 64);
    }

    #[test]
    fn defer_ahead_order_puts_compute_and_no_depth_pipelines_first() {
        use windows::Win32::Graphics::Direct3D12::D3D12_DEPTH_STENCIL_DESC1;
        use crate::render::created::plain;
        use crate::render::desc::{Graphics, Pipeline};
        let gfx = |id: u64, depth_enable: bool| {
            let depth = D3D12_DEPTH_STENCIL_DESC1 { DepthEnable: depth_enable.into(), ..plain().depth };
            (Pipeline { compute: None, mesh: Some(id), vertex: None, pixel: Some(id), graphics: Some(Graphics { depth, ..plain() }) }, false)
        };
        let cs = |id: u64| (Pipeline { compute: Some(id), mesh: None, vertex: None, pixel: None, graphics: None }, false);
        let before = vec![gfx(1, true), gfx(2, true), gfx(3, true), cs(10), gfx(4, false), cs(11)];
        let id = |(p, _): &crate::render::ahead::Wanted| p.compute.or(p.mesh).unwrap();
        // Stock order: simply takes the first 4.
        assert_eq!(ahead_order(&before, 4, false).into_iter().map(id).collect::<Vec<_>>(), [1, 2, 3, 10]);
        // With DEFER: compute (10, 11) and no-depth graphics (4) come first, then deferrable graphics (1) in recency order.
        assert_eq!(ahead_order(&before, 4, true).into_iter().map(id).collect::<Vec<_>>(), [10, 4, 11, 1]);
    }

    #[test]
    fn drawn_warm_keeps_warm_graphics_inside_preload_cap() {
        use windows::Win32::Graphics::Direct3D12::D3D12_DEPTH_STENCIL_DESC1;
        use crate::render::created::plain;
        use crate::render::desc::{Graphics, Pipeline};
        let gfx = |id: u64, depth_enable: bool| {
            let depth = D3D12_DEPTH_STENCIL_DESC1 { DepthEnable: depth_enable.into(), ..plain().depth };
            (Pipeline { compute: None, mesh: Some(id), vertex: None, pixel: Some(id), graphics: Some(Graphics { depth, ..plain() }) }, false)
        };
        let cs = |id: u64| (Pipeline { compute: Some(id), mesh: None, vertex: None, pixel: None, graphics: None }, false);
        let before = vec![gfx(1, true), gfx(2, true), gfx(3, true), cs(10), gfx(4, false), cs(11)];
        let id = |(p, _): &crate::render::ahead::Wanted| p.compute.or(p.mesh).unwrap();
        // calm without warm (defer off): still keeps warm graphics (2, 3) inside limit=4 without displacing them for cold tail (4, 11).
        let (off, kept_off) = ahead_order_for(&before, 4, false, true, false);
        assert_eq!((off.into_iter().map(id).collect::<Vec<_>>(), kept_off), (vec![10, 1, 2, 3], 0));
        // ON (calm + warm, defer off): same bounded order and counts rescued warm graphics (2, 3).
        let (on, kept_on) = ahead_order_for(&before, 4, false, true, true);
        assert_eq!((on.into_iter().map(id).collect::<Vec<_>>(), kept_on), (vec![10, 1, 2, 3], 2));
        // With DEFER on: keeps full-list must_stand promotion since deferrable graphics can be skipped.
        let (defer, kept_defer) = ahead_order_for(&before, 4, true, true, true);
        assert_eq!((defer.into_iter().map(id).collect::<Vec<_>>(), kept_defer), (vec![10, 4, 11, 1], 0));
    }

    #[test]
    fn drawn_warm_flushes_recency_incrementally_and_widens_yielding_beside() {
        // OFF matches stock 120-turn cadence.
        assert_eq!(lately_window_for(90, 0, false, false, true), None);
        assert_eq!(lately_window_for(120, 0, false, false, true), Some((0, false)));
        // ON before world_drawn waits (falls back to stock); in play flushes incrementally every WARM_LATELY turns.
        assert_eq!(lately_window_for(72, 0, false, true, false), None);
        assert_eq!(lately_window_for(72, 0, false, true, true), Some((1, true)));
        assert_eq!(lately_window_for(72 + WARM_LATELY - 1, 72, false, true, true), None);
        assert_eq!(lately_window_for(72 + WARM_LATELY, 72, false, true, true), Some((73, true)));
        // Live toggle OFF after warm flush resumes stock 120-turn cadence cleanly.
        assert_eq!(lately_window_for(120, 102, false, false, true), Some((0, false)));
        // Beside reach widens only when warm is on AND background workers are serialised to 1 yielding thread.
        assert_eq!(beside_reach(false, 1), CALM_REACH);
        assert_eq!(beside_reach(true, 6), CALM_REACH);
        assert_eq!(beside_reach(true, 1), WARM_REACH);
    }

    #[test]
    fn warm_lately_skips_unchanged_standing_set() {
        let mut prev = HashSet::new();
        assert!(!lately_changed(&mut prev, &[]));
        assert!(lately_changed(&mut prev, &[1, 2, 3]));
        // Standing still / paused draws the same or a subset: skip redundant USED write.
        assert!(!lately_changed(&mut prev, &[3, 1]));
        assert!(!lately_changed(&mut prev, &[2, 3, 1]));
        // Moving to a new district introduces a new name: flush and replace set.
        assert!(lately_changed(&mut prev, &[2, 4]));
        // Returning to earlier district introduces name 1 not in [2, 4]: flush again.
        assert!(lately_changed(&mut prev, &[1, 2]));
    }

    #[test]
    fn pipelines_room_bounds_startup_preload_and_keeps_beside_narrow() {
        // With pipelines_room active on KEPT_ROOM (5,632) and complete_at_start, startup preload adds only +512 over stock (4,320 vs 3,808),
        // keeping extra startup under ~1 s and leaving 1,024 free slots below 5,632 after 288 mirrors load.
        let bounded = ahead_limit_with_room(KEPT_ROOM, true, false, true, true, || true, || false);
        assert_eq!(bounded, KEPT + ROOM_START_EXTRA - MIRROR_RESERVE);
        assert_eq!(KEPT_ROOM - bounded - MIRROR_RESERVE, 1_024);
        // Without pipelines_room, or on 8,192+ caps, behaviour matches ahead_limit unchanged.
        assert_eq!(
            ahead_limit_with_room(KEPT_ROOM, true, false, true, false, || true, || false),
            KEPT_ROOM - MIRROR_RESERVE
        );
        assert_eq!(
            ahead_limit_with_room(2 * KEPT, true, false, true, true, || true, || false),
            2 * KEPT - MIRROR_RESERVE
        );
        // Beside reach stays narrow (CALM_REACH) when pipelines_room is on, even with drawn_warm + 1 yielding worker.
        assert_eq!(beside_reach_for(true, 1, false), (WARM_REACH, false));
        assert_eq!(beside_reach_for(true, 1, true), (CALM_REACH, true));
        assert_eq!(beside_reach_for(false, 1, true), (CALM_REACH, false));
    }
}
