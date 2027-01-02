//! What happens when the card's memory is full (`docs/PC_RENDER.md`, "A full card").
//!
//! Once there is more on the card than Windows gives us, Windows moves some of it into ordinary memory, and a frame that needs that takes many times as
//! long. So whoever can do with less gives some back before that, in this order: what is only kept for later ([`super::files`]); textures of less detail
//! ([`crate::system`], `streamed`); and at last the generated pictures, which take 270 to 530 MiB. They come back by themselves when there is room.
//!
//! None of this does anything on a card with room. `XIAOHU_NATIVE_CARD_GUARD=0`: only what cards of less than 10 GiB have besides.
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Instant;

const MIB: u64 = 1 << 20;

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::system::ram::on("XIAOHU_NATIVE_CARD_GUARD"))
}

/// `XIAOHU_NATIVE_VRAM_HEADROOM=1` (off by default): proactive soft reserve (`max(1 GiB, budget/6)` capped at `budget/4`, paced by 64 MiB),
/// active-demotion-aware streamed-texture trimming, and a `3/8` deep overflow floor once active + demoted memory exceeds the card budget by 256 MiB.
pub(super) fn soft_headroom() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_native_core::switch::on("XIAOHU_NATIVE_VRAM_HEADROOM");
        if on {
            tracing::info!("PC renderer: proactive VRAM headroom on (XIAOHU_NATIVE_VRAM_HEADROOM=1)");
        }
        on
    })
}

/// Proactive reserve kept free before Windows evicts when [`soft_headroom`] is on: a sixth of the card budget (at least 1 GiB, at most a quarter).
pub(super) fn soft_reserve(room: u64) -> u64 {
    (room / 6).max(1024 * MIB).min(room / 4)
}

/// Maximum cold-cache reduction per trim tick (250 ms) toward [`soft_reserve`].
const SOFT_STEP: u64 = 64 * MIB;

/// Paced cold-texture cap including `heaps / 8` compaction slack so `files` trims before WDDM evicts, while staying consistent with `unseen` (`eased`)
/// and never exceeding `hard`.
pub(super) fn soft_most([budget, used]: [u64; 2], [heaps, spare]: [u64; 2], kept: u64, eased: u64, reserve: u64, beside: u64, hard: u64) -> u64 {
    if budget == 0 {
        return hard;
    }
    let others = used.saturating_sub(spare.saturating_add(kept));
    let base = soft_reserve(budget).max(reserve);
    if eased > 0 {
        let need = base.saturating_add(eased);
        return budget.saturating_sub(need).saturating_sub(others).saturating_sub(beside).min(hard);
    }
    let slack = (heaps / 8).max(64 * MIB).min(heaps);
    let need = base.saturating_add(slack);
    let target = budget.saturating_sub(need).saturating_sub(others).saturating_sub(beside);
    target.max(kept.saturating_sub(SOFT_STEP)).min(hard)
}

// ---- What Windows gives us -----------------------------------------------------------------------------------------------------------------

/// What Windows gives goes up and down by some 50 MiB all the time: the mean of the last frames' answers counts.
struct Steady {
    last: [u64; Steady::MANY],
    n: usize,
    at: usize,
}

impl Steady {
    const MANY: usize = 32;

    const fn new() -> Steady {
        Steady { last: [0; Self::MANY], n: 0, at: 0 }
    }

    fn mean(&self) -> u64 {
        self.last[..self.n].iter().sum::<u64>() / (self.n as u64).max(1)
    }

    /// (Another program that takes or leaves much of the card counts at once.)
    fn is(&mut self, now: u64) -> u64 {
        if now == 0 {
            return self.mean();
        }
        if self.n > 0 && self.mean().abs_diff(now) > self.mean() / 16 {
            *self = Self::new();
        }
        self.last[self.at] = now;
        self.at = (self.at + 1) % Self::MANY;
        self.n = (self.n + 1).min(Self::MANY);
        self.mean()
    }
}

static STEADY: Mutex<Steady> = Mutex::new(Steady::new());
/// Its last answer. 0: nobody asked yet.
static GIVEN: AtomicU64 = AtomicU64::new(0);

/// What we may have of the card, where Windows says `now`.
pub(super) fn given(now: u64) -> u64 {
    match GIVEN.load(Relaxed) {
        0 => now,
        steady => steady,
    }
}

/// How much more has to be free than what makes the card short of memory before it is no longer so. (Else it would be short in every other frame, and
/// heaps go back and come anew. But textures that are only kept fill the card up to its last gigabyte, less what is free in their heaps
/// ([`super::files`]): it has to be over well before that.)
pub(super) const BETWEEN: u64 = 64 * MIB;

/// Whether the card is short of memory with `free` bytes left, when that begins below `line`; `was`: whether it was.
pub(super) fn is_short(free: u64, line: u64, was: bool) -> bool {
    free < line + if was && on() { BETWEEN } else { 0 }
}

// ---- The generated pictures ----------------------------------------------------------------------------------------------------------------

/// So far beyond what Windows gives us, and for so long, before they go. (A player's 8 GB card ran on without harm at 105 MiB beyond.)
const OVER: u64 = 128 * MIB;
const OVER_FOR: u64 = 10_000;
/// Window within which turning frame generation off while resting and back on in F1 keeps it on for this run.
const INSIST_WINDOW: u64 = 60_000;
/// Grace window after `!generates` clears an active rest, so the `off` pick from F1 still counts as turning off while resting.
const CLEAR_GRACE: u64 = 2_000;
/// Minimum time between in-game memory-rest notices so oscillating memory cannot spam the player.
const NOTICE_APART: u64 = 300_000;

/// Last-resort over-budget ceiling that even `fg_keep_full` / `Insist` cannot bypass, to guard against severe overcommit and device loss.
/// (`6 GB`: 512 MiB, `8 GB`: ~590 MiB, `12 GB`: ~911 MiB, `16 GB+`: 1,024 MiB.)
fn hard_limit(room: u64) -> u64 {
    (room / 12).max(512 * MIB).min(1024 * MIB)
}
/// The rest after that, in milliseconds, doubled up to so many times when they had been back for less than so long: making them anew takes the driver a
/// third of a second.
const REST: u64 = 30_000;
const DOUBLED: u32 = 4;
const SOON: u64 = 120_000;
/// How long there has to have been room.
const ROOMY: u64 = 5_000;
/// The same while Windows still has more than a little of ours outside: that comes back first.
const ROOMY_OUTSIDE: u64 = 60_000;
/// When what they left behind is read off the card, and what is believed of it (or a quarter more than by their size, if that is more).
const FREED: std::ops::Range<u64> = 3_000..10_000;
const MOST: u64 = 768 * MIB;
/// What they take at the least where nobody knows better.
const TAKE: u64 = 384 * MIB;

/// What the generated pictures are like that were made last.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Like {
    /// Pixels of one, and bytes of a pixel.
    pub(super) pixels: u64,
    pub(super) texel: u64,
    /// Bytes of the interface beside each frame's.
    pub(super) over: u64,
    /// Bytes of one pre-laid window picture, when those are made beforehand (`XIAOHU_NATIVE_FG_READY`).
    pub(super) ready: u64,
    /// DLSS makes them, which has much memory of its own.
    pub(super) dlss: bool,
}

static LIKE: Mutex<Like> = Mutex::new(Like { pixels: 0, texel: 0, over: 0, ready: 0, dlss: false });

pub(super) fn they_are(like: Like) {
    *LIKE.lock().unwrap_or_else(PoisonError::into_inner) = like;
}

impl Like {
    /// What `each` to a frame take: four frames' own pictures, their generated ones and their interface; and what DLSS has besides, by what an RTX 5080 gave back at
    /// 3840x2160 and an RTX 4070 at less.
    fn takes(&self, each: u32) -> u64 {
        let own = if self.dlss && self.pixels > 0 { 96 * MIB + 48 * self.pixels } else { 0 };
        let n = 1 + u64::from(each);
        let sets = if self.ready > 0 {
            (self.pixels * self.texel + 4 * self.ready) * n
        } else {
            4 * (self.pixels * self.texel * n + self.over)
        };
        sets + own
    }
}

/// What one look finds, in bytes.
#[derive(Clone, Copy, Debug, Default)]
struct Seen {
    used: u64,
    room: u64,
    /// Of what is used: textures nobody shows, which give way when they are asked to ([`Aside::wants`]).
    kept: u64,
    /// Ours that Windows has moved out.
    outside: u64,
    /// What the pictures take by their size.
    by_size: u64,
    /// Player chose to keep frame generation on even when memory is full; only the last-resort limit applies.
    keep_full: bool,
    /// Windows or the driver lately refused memory to somebody who asked for it again and again ([`super::promise::is_out`]). (One refusal that passes is none.)
    in_doubt: bool,
}

/// Whether generated pictures stand aside for want of memory. (The times are milliseconds.)
#[derive(Debug, Default)]
struct Aside {
    away: bool,
    over: Option<u64>,
    until: u64,
    roomy: Option<u64>,
    back: Option<u64>,
    times: u32,
    /// When they went and what was in use then, and what that freed.
    gave: Option<(u64, u64)>,
    freed: u64,
    /// What they took by their size when they went.
    was: u64,
    /// So much is to be free for them, if others make room.
    wants: Option<u64>,
}

impl Aside {
    /// So much has to be free before they come back: what they left behind, more or less by what is asked for now, and as much more as they may be over
    /// before they go. (With less they would be back in the same want of room, and making them anew takes a quarter of a second each time.)
    fn takes(&self, by_size: u64) -> u64 {
        let est = by_size.max(TAKE);
        OVER + if self.freed == 0 { est } else { (self.freed + est).saturating_sub(self.was).max(by_size).max(TAKE * 3 / 4) }
    }

    /// One look. Whether they are away.
    fn look(&mut self, now: u64, Seen { used, room, kept, outside, by_size, keep_full, in_doubt }: Seen) -> bool {
        self.wants = None;
        if room == 0 {
            return self.away;
        }
        if !self.away {
            let active = used.saturating_sub(kept);
            let limit = if keep_full { hard_limit(room) } else { OVER };
            let oom_now = in_doubt && active > room;
            let over = active > room.saturating_add(limit) || oom_now;
            let wait = if oom_now { 0 } else { OVER_FOR };
            if !over {
                self.over = None;
            } else if now - *self.over.get_or_insert(now) >= wait {
                if self.back.is_none_or(|back| now - back >= SOON) {
                    self.times = 0;
                }
                (self.away, self.over, self.roomy) = (true, None, None);
                self.until = now + (REST << self.times);
                self.times = (self.times + 1).min(DOUBLED);
                self.gave = Some((now, used));
                self.was = by_size.max(TAKE);
            }
            return self.away;
        }
        if let Some((at, had)) = self.gave
            && now - at >= FREED.start
        {
            self.gave = None;
            if FREED.contains(&(now - at)) {
                self.freed = had.saturating_sub(used).min(MOST.max(self.was / 4 * 5));
            }
        }
        let (free, takes) = (room.saturating_sub(used), self.takes(by_size));
        let roomy = if outside < super::strayed::WORTH_A_WORD { ROOMY } else { ROOMY_OUTSIDE };
        if now >= self.until && free + kept >= takes {
            self.wants = Some(takes);
        }
        if now < self.until || free < takes {
            self.roomy = None;
        } else if now - *self.roomy.get_or_insert(now) >= roomy {
            (self.away, self.back, self.wants) = (false, Some(now), None);
        }
        self.away
    }
}

/// Tracks whether the player switched frame generation off while resting for memory and back on within [`INSIST_WINDOW`].
#[derive(Debug, Default)]
struct Insist {
    /// When `!generates` cleared an active rest (handles the race between `settings::choose` turning FG off and notifying `Insist`).
    cleared_away: Option<u64>,
    /// When the player explicitly chose `frame_generation = off` while resting for memory.
    turned_off: Option<u64>,
    insisted: bool,
}

impl Insist {
    const fn new() -> Insist {
        Insist { cleared_away: None, turned_off: None, insisted: false }
    }

    fn reset(&mut self) {
        *self = Self::new();
    }

    fn saw_cleared_away(&mut self, now: u64) {
        self.cleared_away = Some(now);
    }

    /// A confirmed `frame_generation` pick in F1 (`count == 0`: off, `> 0`: 2x..6x).
    /// Returns `true` only when the player turns frame generation off while it is resting for memory and turns it back on within [`INSIST_WINDOW`].
    fn chose(&mut self, now: u64, count: u32, away: bool) -> bool {
        if self.insisted {
            return false;
        }
        if count == 0 {
            let was_resting = away || self.cleared_away.is_some_and(|at| now.saturating_sub(at) <= CLEAR_GRACE);
            self.cleared_away = None;
            self.turned_off = was_resting.then_some(now);
            return false;
        }
        self.cleared_away = None;
        if self.turned_off.take().is_some_and(|at| now.saturating_sub(at) <= INSIST_WINDOW) {
            self.insisted = true;
            return true;
        }
        false
    }
}

/// `XIAOHU_NATIVE_FG_WORTH=1` (off until a run has shown it).
fn asks_for_worth() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_native_core::switch::on("XIAOHU_NATIVE_FG_WORTH"))
}

/// `XIAOHU_NATIVE_FG_TRY=1` (off until a run has shown it): what a player did by hand on a card of 8 GB (29 Dec 2026). When the generated pictures went to
/// rest, 60 shown a second became 36 to 40; turned off and on again they brought 50 to 69 most of the time for three minutes, with up to 416 MiB outside. So once
/// in a run they come back after their rest though there is not the room for them, up to [`hard_limit`], and [`Worth`] sends them away where that brings nothing.
fn asks_to_try() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_native_core::switch::on("XIAOHU_NATIVE_FG_TRY"))
}

static TRIED: AtomicBool = AtomicBool::new(false);

/// Whether pictures that rest and take `takes` are worth a try: there is not the room they wait for, they would stay below the last limit, and little of ours
/// is outside without them.
fn worth_a_try([used, room]: [u64; 2], takes: u64, outside: u64) -> bool {
    room > 0
        && room.saturating_sub(used) < takes
        && used.saturating_add(takes) <= room.saturating_add(hard_limit(room))
        && outside < Worth::OUTSIDE
}

/// Whether generated pictures that stay on a full card because the player turned them off and on again bring anything there. A player's card of 8 GB showed 38
/// frames a second without them; with them it drew 24, then 19, then 15, and showed no more pictures than before (29 Dec 2026).
#[derive(Debug, Default)]
struct Worth {
    /// The part under way: when it began and how many frames there were then.
    since: u64,
    had: u64,
    /// When there were none last, and the frames a second then.
    without: Option<(u64, u64)>,
    /// When they came.
    began: Option<u64>,
    low: u32,
    told: bool,
}

impl Worth {
    /// So long is one part. The first seconds with them do not count: making them takes a third of one, and Windows moves things about.
    const PART: u64 = 3_000;
    const SETTLE: u64 = 3_000;
    /// Only just after they came is the place still the same; so many parts in a row have to be bad.
    const JUDGED: u64 = 20_000;
    const PARTS: u32 = 2;
    /// So much of ours is outside at the least.
    const OUTSIDE: u64 = 256 * MIB;

    /// The part under way begins anew: what was in it says nothing (a menu, a film or a load runs far faster than the world, or stands still).
    fn anew(&mut self, now: u64, frames: u64) {
        (self.since, self.had) = (now, frames);
    }

    /// Whether it is known how it is here without them: only then can be said what they bring. (And it is said once in a run.)
    fn knows(&self, now: u64) -> bool {
        !self.told && self.without.is_some_and(|(at, _)| now.saturating_sub(at) <= 2 * Self::PART)
    }

    /// `frames`: drawn since the start; `each`: pictures made to one now. `true`, once in a run: they show less than a quarter more than there was without them.
    fn look(&mut self, now: u64, frames: u64, each: u64, outside: u64) -> bool {
        if (each > 0) != self.began.is_some() {
            (self.began, self.low) = ((each > 0).then_some(now), 0);
            (self.since, self.had) = (now, frames);
            return false;
        }
        if self.began.is_some_and(|began| now < began + Self::SETTLE) {
            (self.since, self.had) = (now, frames);
            return false;
        }
        let took = now.saturating_sub(self.since);
        if took < Self::PART {
            return false;
        }
        let a_second = frames.saturating_sub(self.had) * 1_000 / took;
        (self.since, self.had) = (now, frames);
        let Some(began) = self.began else {
            self.without = Some((now, a_second));
            return false;
        };
        let known = self.without.filter(|&(at, _)| began.saturating_sub(at) <= Self::JUDGED && now - began <= Self::JUDGED);
        let bad = outside >= Self::OUTSIDE && known.is_some_and(|(_, without)| a_second * (1 + each) * 4 < without * 5);
        self.low = if bad { self.low + 1 } else { 0 };
        if self.low < Self::PARTS || self.told {
            return false;
        }
        self.told = true;
        true
    }
}

static WORTH: Mutex<Worth> = Mutex::new(Worth { since: 0, had: 0, without: None, began: None, low: 0, told: false });
static DRAWN: AtomicU64 = AtomicU64::new(0);

/// The player's word by turning them off and on ([`Insist`]) no longer holds where that brings nothing: they rest as on any full card, and the notice says why.
/// The setting that says it in words ([`KEEP_FULL`]) goes before this, and whoever insists once more has his way.
fn look_at_worth(now: u64, making: bool) {
    let frames = DRAWN.load(Relaxed);
    if !INSISTED.load(Relaxed) && making || !super::frames::of_the_world() {
        return WORTH.lock().unwrap_or_else(PoisonError::into_inner).anew(now, frames);
    }
    let each = if making { u64::from(super::generate::times_to_be().saturating_sub(1)) } else { 0 };
    let bad = WORTH.lock().unwrap_or_else(PoisonError::into_inner).look(now, frames, each, super::strayed::bytes());
    if bad && !KEEP_FULL.load(Relaxed) {
        INSIST.lock().unwrap_or_else(PoisonError::into_inner).reset();
        INSISTED.store(false, Relaxed);
        tracing::info!("PC renderer: frame generation shows hardly more pictures here than there were without it: it rests again when memory is full (XIAOHU_NATIVE_FG_WORTH)");
    }
}

/// Defers the in-game memory-rest notice while films, menus, cutscenes, or Photo Mode have the screen,
/// drops it if frame generation returns before the screen clears, and rate-limits repeats.
#[derive(Debug, Default)]
struct NoticeGate {
    pending: bool,
    last_shown: Option<u64>,
}

impl NoticeGate {
    const fn new() -> NoticeGate {
        NoticeGate { pending: false, last_shown: None }
    }

    fn queue(&mut self) {
        self.pending = true;
    }

    fn clear(&mut self) {
        self.pending = false;
    }

    /// Returns `true` at most once per rest event (and no oftener than [`NOTICE_APART`]) once `blocked` is false.
    fn take_if_ready(&mut self, now: u64, away: bool, blocked: bool) -> bool {
        if !away {
            self.pending = false;
            return false;
        }
        if !self.pending || blocked {
            return false;
        }
        if self.last_shown.is_some_and(|at| now.saturating_sub(at) < NOTICE_APART) {
            self.pending = false;
            return false;
        }
        self.pending = false;
        self.last_shown = Some(now);
        true
    }
}

/// None: nobody makes any.
static ASIDE: Mutex<Option<Aside>> = Mutex::new(None);
/// When that was looked at last.
static LOOKED: AtomicU64 = AtomicU64::new(0);
static AWAY: AtomicBool = AtomicBool::new(false);
/// F1 setting (`fg_keep_full`, off by default): keep frame generation running when memory is full (up to [`hard_limit`]).
static KEEP_FULL: AtomicBool = AtomicBool::new(false);
/// F1 / launcher setting (`fg_room`, off by default): hold card memory free for frame generation from the start.
static FG_ROOM: AtomicBool = AtomicBool::new(false);
/// Whether frame generation currently holds its GPU allocations (false before creation and after teardown).
static FG_LIVE: AtomicBool = AtomicBool::new(false);
/// Planned output `(width, height, hdr)` recorded before the first frame so [`fg_room_reserved`] works from the start.
static PLANNED_OUT: Mutex<(u32, u32, bool)> = Mutex::new((0, 0, false));
/// Session override set when the player turns frame generation off while resting and back on within a minute.
static INSISTED: AtomicBool = AtomicBool::new(false);
static INSIST: Mutex<Insist> = Mutex::new(Insist::new());
static NOTICE: Mutex<NoticeGate> = Mutex::new(NoticeGate::new());

/// Whether generated pictures give their memory to the rest of the game now.
pub(super) fn stands_aside() -> bool {
    AWAY.load(Relaxed)
}

/// Whether frame generation stays on past [`OVER`] (F1 choice or off-then-on within a minute); [`hard_limit`] and OOM still guard against loss.
pub(super) fn keeps_generated() -> bool {
    KEEP_FULL.load(Relaxed) || INSISTED.load(Relaxed)
}

fn release_aside() {
    AWAY.store(false, Relaxed);
    NOTICE.lock().unwrap_or_else(PoisonError::into_inner).clear();
    if ASIDE.lock().unwrap_or_else(PoisonError::into_inner).take().is_some()
        && let Some(files) = super::handles::files()
    {
        files.want_free(0);
    }
}

/// Sets the F1 choice to keep frame generation running even when the card's memory is full (off by default).
pub(super) fn keep_generated(on: bool) {
    let was = KEEP_FULL.swap(on, Relaxed);
    if on {
        release_aside();
    } else {
        INSIST.lock().unwrap_or_else(PoisonError::into_inner).reset();
        INSISTED.store(false, Relaxed);
    }
    if was != on {
        tracing::info!("PC renderer: frame generation {} when the card's memory is full", if on { "stays on" } else { "rests" });
    }
}

/// Sets the F1 / launcher choice to reserve card memory for frame generation from the start (off by default).
pub(super) fn keep_room(on: bool) {
    let was = FG_ROOM.swap(on, Relaxed);
    if was != on {
        tracing::info!(
            "PC renderer: {} for frame generation (fg_room)",
            if on { "keeping card memory free from the start" } else { "sharing the usual card reserve" }
        );
    }
}

/// Whether `fg_room` is enabled.
#[cfg(test)]
pub(super) fn keeps_room() -> bool {
    FG_ROOM.load(Relaxed)
}

/// Notes whether frame generation currently holds its GPU allocations.
pub(super) fn set_fg_live(live: bool) {
    FG_LIVE.store(live, Relaxed);
}

/// Records the planned output resolution and HDR flag before the first frame.
pub(super) fn plan_output(width: u32, height: u32, hdr: bool) {
    *PLANNED_OUT.lock().unwrap_or_else(PoisonError::into_inner) = (width, height, hdr);
}

/// Estimated VRAM bytes needed for frame generation by `who` at `pixels` (`texel` bytes/pixel, separate UI plane `over`,
/// `each` generated frames per engine frame, `streamline` swap chain).
pub(super) fn room_for(who: super::generate::Generator, pixels: u64, texel: u64, over: u64, each: u32, streamline: bool) -> u64 {
    use super::generate::Generator;
    if each == 0 {
        return 0;
    }
    let extra = u64::from(each.saturating_sub(1));
    if pixels == 0 {
        return match who {
            Generator::Mvfg => 256 * MIB + extra * 32 * MIB,
            _ => TAKE + extra * 64 * MIB,
        };
    }
    let frame_set = pixels * texel * (1 + u64::from(each));
    let pics = 4 * (frame_set + over);
    match who {
        Generator::Dlss if streamline => 3 * frame_set + pixels * texel + 96 * MIB + 56 * pixels,
        Generator::Dlss => pics + 96 * MIB + 56 * pixels,
        Generator::Fsr => pics + 64 * MIB + 40 * pixels,
        Generator::Mvfg => pics + 16 * MIB + 28 * pixels,
        Generator::Xess => 96 * MIB + 48 * pixels + (4 + 2 * u64::from(each)) * pixels * texel,
    }
}

/// Bytes held free for frame generation (`0` when `fg_room` is off or frame generation is not planned).
pub(super) fn fg_room_reserved() -> u64 {
    if !FG_ROOM.load(Relaxed) {
        return 0;
    }
    let Some((who, each, streamline)) = super::generate::planned() else {
        return 0;
    };
    let like = *LIKE.lock().unwrap_or_else(PoisonError::into_inner);
    let (pixels, texel, over) = if like.pixels > 0 {
        (like.pixels, like.texel, like.over)
    } else {
        let (w, h, hdr) = *PLANNED_OUT.lock().unwrap_or_else(PoisonError::into_inner);
        let pixels = u64::from(w) * u64::from(h);
        let texel = if hdr { 8 } else { 4 };
        let over = if w == 0 || h == 0 || ((w, h) == (3840, 2160) && !crate::engine::budget::apart()) {
            0
        } else {
            let (uw, uh) = crate::engine::budget::interface_size(w, h);
            u64::from(uw) * u64::from(uh) * 4
        };
        (pixels, texel, over)
    };
    room_for(who, pixels, texel, over, each, streamline)
}

/// Reserved FG bytes that are not yet reflected in DXGI `used` (0 once FG holds its GPU allocations or when `fg_room` is off).
pub(super) fn fg_room_unallocated() -> u64 {
    if FG_LIVE.load(Relaxed) { 0 } else { fg_room_reserved() }
}

/// Free bytes below which the card is short of memory. `line` is the usual one ([`super::card::SHORT`], or the smaller one of a 4 GB or 6 GB card). With
/// `fg_room` on it is that and what frame generation has yet to take of the budget `room`, so that what is only kept goes back before it takes it: never
/// more than half the budget, never less than `line`. Without `fg_room`, and once frame generation holds its memory, it is `line`. (The card's own look
/// and the file textures' go by the same line. After pull request 25 by JuanFrancisco-Mateo.)
pub(super) fn short_line(line: u64, room: u64) -> u64 {
    short_line_with(line, room, fg_room_unallocated())
}

fn short_line_with(line: u64, room: u64, unallocated: u64) -> u64 {
    line.max(line.saturating_add(unallocated).min(room / 2))
}

/// Called when the player confirms `frame_generation` in F1 (`count == 0`: off, `> 0`: 2x..6x).
pub(super) fn player_chose_fg(count: u32) {
    if KEEP_FULL.load(Relaxed) {
        return;
    }
    let unlocked = INSIST.lock().unwrap_or_else(PoisonError::into_inner).chose(clock(), count, AWAY.load(Relaxed));
    if unlocked {
        INSISTED.store(true, Relaxed);
        release_aside();
        tracing::info!("PC renderer: frame generation was turned off and back on within a minute: keeping it on when memory is full");
    }
}

fn notice_blocked() -> bool {
    crate::panels::open()
        || !super::frames::world_drawn()
        || !super::frames::of_the_world()
        || crate::script_watch::cutscene_plays()
        || xiaohu_native_input::paused()
        || xiaohu_native_input::in_the_way().is_some()
}

/// Heading and plain-words reason with the best single step for the in-game notice, in the player's language.
pub(super) fn rest_notice() -> (String, String) {
    crate::panels::refresh_fg_memory_tip();
    (xiaohu_native_core::i18n::text("advice.fg_memory.head").to_owned(), rest_message())
}

/// Plain-words reason with the best single step for the F1 row and notice, in the player's language.
pub(super) fn rest_message() -> String {
    rest_message_with(crate::panels::fg_memory_tip())
}

fn rest_message_with(tip_key: Option<&str>) -> String {
    let base = xiaohu_native_core::i18n::text("advice.fg_memory.rests");
    match tip_key {
        Some(key) => format!("{base} {}", xiaohu_native_core::i18n::text(key)),
        None => base.to_owned(),
    }
}

/// Why there are none meanwhile (for the English log).
pub(super) const WHY: &str = "the card's memory is full; they come back by themselves when there is room (less detail of textures, or a lower resolution, makes some)";

fn clock() -> u64 {
    static BEGAN: OnceLock<Instant> = OnceLock::new();
    BEGAN.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// A frame ended. `raw`: what is in use of the card and what Windows gives us of it; `generates`: whether there are generated pictures, or would be if the
/// card had room; `kept`: `[kept_for_later, spare]` bytes of textures nobody shows, and who has them leave so much free.
pub(super) fn frame(raw: Option<[u64; 2]>, generates: fn() -> bool, (kept, leave): (fn() -> [u64; 2], fn(u64))) {
    const OFTEN: u64 = 250;
    if !on() {
        return;
    }
    let Some([used, room]) = raw else { return };
    DRAWN.fetch_add(1, Relaxed);
    GIVEN.store(STEADY.lock().unwrap_or_else(PoisonError::into_inner).is(room), Relaxed);
    let now = clock();
    let last = LOOKED.load(Relaxed);
    if now < last + OFTEN || LOOKED.compare_exchange(last, now, Relaxed, Relaxed).is_err() {
        return;
    }
    let generates = generates();
    if asks_for_worth() || asks_to_try() {
        look_at_worth(now, generates && !AWAY.load(Relaxed));
    }
    if !generates {
        let was_away = {
            let mut aside = ASIDE.lock().unwrap_or_else(PoisonError::into_inner);
            let was = aside.as_ref().is_some_and(|a| a.away);
            if aside.take().is_some() {
                AWAY.store(false, Relaxed);
                leave(0);
                NOTICE.lock().unwrap_or_else(PoisonError::into_inner).clear();
            }
            was
        };
        if was_away && !keeps_generated() {
            INSIST.lock().unwrap_or_else(PoisonError::into_inner).saw_cleared_away(now);
        }
        return;
    }
    let keep_full = keeps_generated();
    let in_doubt = super::promise::is_out();
    let room = super::limit::of(given(room));
    let limit = if keep_full { hard_limit(room) } else { OVER };
    let need_kept = AWAY.load(Relaxed) || used > room.saturating_add(limit) || (in_doubt && used > room);
    let [later, spare] = if need_kept { kept() } else { [0, 0] };
    let by_size = LIKE.lock().unwrap_or_else(PoisonError::into_inner).takes(super::generate::times_to_be() - 1);
    let outside = super::strayed::bytes();
    let (away, went_away, may_try) = {
        let mut aside = ASIDE.lock().unwrap_or_else(PoisonError::into_inner);
        let is = aside.get_or_insert_with(Aside::default);
        let was = is.away;
        let away = is.look(
            now,
            Seen {
                used,
                room,
                kept: if was { later.saturating_add(spare) } else { later },
                outside,
                by_size,
                keep_full,
                in_doubt,
            },
        );
        leave(is.wants.unwrap_or(0));
        if away != was {
            AWAY.store(away, Relaxed);
            let [used, room, takes] = [used, room, is.takes(by_size)].map(|bytes| bytes >> 20);
            if away {
                tracing::warn!(
                    "PC renderer: the card is full ({used} of {room} MiB{}): frame generation gives its memory back for now, and comes back with {takes} MiB free",
                    if keep_full { "; hard safety limit" } else { "" },
                );
            } else {
                tracing::info!("PC renderer: {used} of {room} MiB of the card are in use: there is room for frame generation again ({takes} MiB)");
            }
        }
        let may_try = away && was && !keep_full && !in_doubt && now >= is.until && worth_a_try([used, room], is.takes(by_size), outside);
        (away, away && !was, may_try)
    };
    if may_try
        && asks_to_try()
        && super::frames::world_drawn()
        && super::frames::of_the_world()
        && WORTH.lock().unwrap_or_else(PoisonError::into_inner).knows(now)
        && !TRIED.swap(true, Relaxed)
    {
        INSISTED.store(true, Relaxed);
        release_aside();
        tracing::info!("PC renderer: frame generation is tried once on the full card ({} of {} MiB): it stays if it shows more pictures (XIAOHU_NATIVE_FG_TRY)", used >> 20, room >> 20);
        return;
    }
    let fire_notice = {
        let mut gate = NOTICE.lock().unwrap_or_else(PoisonError::into_inner);
        if went_away {
            gate.queue();
        }
        if !away {
            gate.clear();
            false
        } else if gate.pending {
            gate.take_if_ready(now, true, notice_blocked())
        } else {
            false
        }
    };
    if fire_notice {
        let (head, text) = rest_notice();
        crate::panels::notice(head, text);
    }
}

// ---- Textures on a card with 10 GiB and more ------------------------------------------------------------------------------------------------

/// So much is free at the least on a full card before textures lose detail.
const FREE: u64 = 256 * MIB;
/// Higher headroom margin before streamed textures trim when [`soft_headroom`] is on.
const FREE_HEADROOM: u64 = 512 * MIB;
/// Small active-demotion noise ignored before subtracting demoted memory from texture headroom.
const DEMOTED_SLACK: u64 = 64 * MIB;

/// What is left of the card until they do; below nought: what is over.
pub(super) fn left([used, room]: [u64; 2]) -> i64 {
    room as i64 - FREE as i64 - used as i64
}

fn left_for_fg_room([used, room]: [u64; 2], unallocated: u64) -> i64 {
    if unallocated == 0 {
        return left([used, room]);
    }
    let margin = FREE.saturating_add(unallocated).min(room / 2).max(FREE);
    let diff = i128::from(room) - i128::from(margin) - i128::from(used);
    diff.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}

/// Like [`left`], holding unallocated frame-generation room out of `Aim` when `fg_room` is on.
pub(super) fn left_for_large(card: [u64; 2]) -> i64 {
    left_for_fg_room(card, fg_room_unallocated())
}

fn left_for_headroom([active, room]: [u64; 2], demoted_active: u64) -> i64 {
    let moved = demoted_active.saturating_sub(DEMOTED_SLACK);
    let diff = i128::from(room) - i128::from(FREE_HEADROOM) - i128::from(active) - i128::from(moved);
    diff.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}

/// Like [`left`], plus subtracts Windows-demoted active card memory when [`soft_headroom`] is on.
pub(super) fn left_with_demoted(card: [u64; 2], demoted_active: u64) -> i64 {
    if !soft_headroom() {
        return left(card);
    }
    left_for_headroom(card, demoted_active)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_waves_of_what_windows_gives_do_not_count_and_a_step_does() {
        let mut steady = Steady::new();
        assert_eq!((steady.is(0), steady.is(7_000 * MIB)), (0, 7_000 * MIB));
        for i in 0..100 {
            let is = steady.is((7_000 + if i % 2 == 0 { 40 } else { 0 }) * MIB);
            assert!(is.abs_diff(7_020 * MIB) <= 20 * MIB, "{}", is >> 20);
        }
        assert_eq!(steady.is(5_000 * MIB), 5_000 * MIB, "another program took much");
        assert_eq!(steady.is(0), 5_000 * MIB, "no answer");
    }

    #[test]
    fn a_card_is_short_until_there_is_some_more() {
        let line = 768 * MIB;
        assert!(is_short(700 * MIB, line, false) && is_short(800 * MIB, line, true));
        assert!(!is_short(800 * MIB, line, false) && !is_short(832 * MIB, line, true));
    }

    /// The title's use without generated pictures by the second, in MiB; they take `takes`. How often they went, and the seconds they were there.
    fn play(aside: &mut Aside, from: u64, takes: u64, seconds: u64, title: impl Fn(u64) -> u64) -> (u32, u64) {
        const ROOM: u64 = 7_083;
        let (mut went, mut there) = (0, 0);
        for quarter in 0..seconds * 4 {
            let was = aside.away;
            let used = title(quarter / 4) + if was { 0 } else { takes };
            let away = aside.look(from + quarter * 250, Seen { used: used * MIB, room: ROOM * MIB, ..Seen::default() });
            went += u32::from(away && !was);
            there += u64::from(!away);
        }
        (went, there / 4)
    }

    #[test]
    fn they_go_only_when_the_card_is_too_full_for_long() {
        assert_eq!(play(&mut Aside::default(), 1_000, 300, 600, |_| 6_700), (0, 600));
        // Up to 128 MiB beyond, or for less than ten seconds.
        assert_eq!(play(&mut Aside::default(), 1_000, 300, 600, |_| 6_900), (0, 600));
        assert_eq!(play(&mut Aside::default(), 1_000, 300, 600, |s| if s % 60 < 8 { 7_100 } else { 6_700 }), (0, 600));
        assert_eq!(play(&mut Aside::default(), 1_000, 300, 60, |_| 6_950), (1, 10));
    }

    #[test]
    fn they_come_back_when_there_is_room_and_not_again_and_again() {
        let mut aside = Aside::default();
        assert_eq!(play(&mut aside, 1_000, 300, 60, |_| 6_950).0, 1);
        assert_eq!(aside.freed, 300 * MIB);
        // A quieter place: back after five seconds.
        let (went, there) = play(&mut aside, 61_000, 300, 60, |_| 6_600);
        assert!(went == 0 && (54..=55).contains(&there), "{there}");
        // Full for twenty seconds of each minute, for an hour.
        let (went, _) = play(&mut Aside::default(), 1_000, 300, 3_600, |s| if s % 60 < 40 { 6_600 } else { 7_000 });
        assert!((1..=12).contains(&went), "{went}");
        // They take more than is free without them: once, and not for ever.
        assert_eq!(play(&mut Aside::default(), 1_000, 530, 3_600, |_| 6_693).0, 1);
    }

    /// As an RTX 5080 had it at 3840x2160: with 882 MiB free they came back to 857 MiB of their own, and Windows moved things out at once.
    #[test]
    fn they_come_back_only_with_room_to_spare_and_little_outside() {
        let like = Like { pixels: 3840 * 2160, texel: 4, over: 3840 * 2160 * 4, ready: 0, dlss: true };
        let by_size = like.takes(1);
        assert!((840..=870).contains(&(by_size >> 20)) && (1_340..=1_400).contains(&(like.takes(5) >> 20)), "{} {}", by_size >> 20, like.takes(5) >> 20);
        assert_eq!(Like::default().takes(3), 0);
        let ready_like = Like { pixels: 2560 * 1440, texel: 4, over: 0, ready: 2560 * 1440 * 4, dlss: false };
        assert_eq!(ready_like.takes(1), (2560 * 1440 * 4 + 4 * 2560 * 1440 * 4) * 2);
        let mut aside = Aside::default();
        let mut now = 0;
        // So many seconds with so much used, kept and outside of 15,005 MiB. Whether they are away then, and how much they want free.
        let mut on = |aside: &mut Aside, seconds: u64, [used, kept, outside]: [u64; 3], by_size: u64| {
            for _ in 0..seconds * 4 {
                now += 250;
                aside.look(now, Seen { used: used * MIB, room: 15_005 * MIB, kept: kept * MIB, outside: outside * MIB, by_size, ..Seen::default() });
            }
            (aside.away, aside.wants.map(|bytes| bytes >> 20))
        };
        assert_eq!(on(&mut aside, 11, [15_200, 0, 0], by_size), (true, None));
        assert_eq!(on(&mut aside, 40, [14_343, 0, 0], by_size), (true, None));
        assert_eq!((aside.freed >> 20, aside.takes(by_size) >> 20), (857, 985));
        assert_eq!(on(&mut aside, 60, [14_123, 0, 0], by_size), (true, None), "882 MiB are too few");
        // Textures nobody shows are asked to make room, and only what is free then counts.
        assert_eq!(on(&mut aside, 60, [14_123, 200, 0], by_size), (true, Some(985)));
        assert_eq!(on(&mut aside, 6, [14_000, 77, 0], by_size), (false, None));
        // Again, and Windows still has some of ours: a minute, not for ever.
        assert!(on(&mut aside, 11, [15_200, 0, 0], by_size).0 && on(&mut aside, 100, [14_343, 0, 0], by_size).0);
        assert!(on(&mut aside, 30, [13_900, 0, 167], by_size).0);
        assert!(!on(&mut aside, 31, [13_900, 0, 167], by_size).0);
        // More of them are asked for meanwhile: they want so much more.
        assert!(on(&mut aside, 11, [15_200, 0, 0], by_size).0);
        assert!(aside.takes(like.takes(5)) >= aside.takes(by_size) + 500 * MIB);
        // Concurrent streaming during the FREED window hides what they left: takes never drops below OVER + by_size.
        let six = like.takes(5);
        let mut streamed = Aside::default();
        let mut t = 0;
        for _ in 0..44 {
            t += 250;
            streamed.look(t, Seen { used: 15_200 * MIB, room: 15_005 * MIB, by_size: six, ..Seen::default() });
        }
        streamed.look(t + 4_000, Seen { used: 15_190 * MIB, room: 15_005 * MIB, by_size: six, ..Seen::default() });
        assert!(streamed.freed == 10 * MIB && streamed.takes(six) >= OVER + six, "{}", streamed.takes(six) >> 20);
    }

    #[test]
    fn cold_kept_textures_do_not_pause_and_keep_full_still_obeys_hard_limit() {
        // Cold `kept` textures covering a 600 MiB excess do not pause frame generation before `files` trims them.
        let mut aside = Aside::default();
        for q in 0..120 {
            assert!(!aside.look(q * 250, Seen { used: 11_536 * MIB, room: 10_936 * MIB, kept: 600 * MIB, ..Seen::default() }));
        }
        // `keep_full` tolerates moderate over-budget use (+400 MiB on 12 GB), up to `hard_limit` (~911 MiB).
        let mut kept_on = Aside::default();
        for q in 0..120 {
            assert!(!kept_on.look(q * 250, Seen { used: 11_336 * MIB, room: 10_936 * MIB, keep_full: true, ..Seen::default() }));
        }
        // Exceeding `hard_limit` for 10 s still rests frame generation even with `keep_full`.
        let mut paused = false;
        for q in 120..165 {
            paused = kept_on.look(q * 250, Seen { used: 11_900 * MIB, room: 10_936 * MIB, keep_full: true, ..Seen::default() });
        }
        assert!(paused);
        // Active OOM refusal (`in_doubt`) over budget pauses immediately even with `keep_full`.
        let mut oom = Aside::default();
        assert!(oom.look(1_000, Seen { used: 11_000 * MIB, room: 10_936 * MIB, keep_full: true, in_doubt: true, ..Seen::default() }));
    }

    #[test]
    fn off_then_on_while_resting_unlocks_but_switching_multipliers_does_not() {
        let mut insist = Insist::new();
        // Without a prior rest, toggling off and on does not disable the guard.
        assert!(!insist.chose(10_000, 0, false));
        assert!(!insist.chose(15_000, 1, false));
        assert!(!insist.insisted);
        // Trying 2x -> 3x -> 4x or lowering 4x -> 3x -> 2x while resting never unlocks by accident.
        for (t, count) in [(20_000, 2), (22_000, 3), (24_000, 2), (26_000, 1)] {
            assert!(!insist.chose(t, count, true));
        }
        assert!(!insist.insisted);
        // Switching off while resting, then back on within 60 s, unlocks for this run.
        assert!(!insist.chose(30_000, 0, true));
        assert!(insist.chose(35_000, 1, false));
        assert!(insist.insisted);
        // Resetting restores normal guard behaviour; race with `!generates` clearing `away` within CLEAR_GRACE also counts.
        insist.reset();
        assert!(!insist.insisted);
        insist.saw_cleared_away(100_000);
        assert!(!insist.chose(100_250, 0, false));
        assert!(insist.chose(110_000, 2, false));
        // Waiting more than 60 s between off and on does not unlock.
        insist.reset();
        assert!(!insist.chose(200_000, 0, true));
        assert!(!insist.chose(265_000, 1, false));
        assert!(!insist.insisted);
    }

    #[test]
    fn notice_gate_defers_while_blocked_drops_on_return_and_rate_limits() {
        let mut gate = NoticeGate::new();
        gate.queue();
        // Held during films/menus/Photo Mode, fired once as soon as gameplay resumes.
        assert!(!gate.take_if_ready(10_000, true, true));
        assert!(gate.take_if_ready(15_000, true, false));
        assert!(!gate.take_if_ready(16_000, true, false));
        // Oscillating back into rest within NOTICE_APART does not spam.
        gate.queue();
        assert!(!gate.take_if_ready(90_000, true, false));
        // Returning to normal before screen clears drops the pending notice.
        gate.queue();
        assert!(!gate.take_if_ready(400_000, true, true));
        assert!(!gate.take_if_ready(401_000, false, true));
        assert!(!gate.take_if_ready(402_000, true, false));
        // After NOTICE_APART elapses, a fresh rest notifies once again.
        gate.queue();
        assert!(gate.take_if_ready(405_000, true, false));
    }

    #[test]
    fn rest_notice_uses_localized_plain_words() {
        let _words = crate::panels::WORDS.read().unwrap_or_else(|e| e.into_inner());
        for key in ["advice.fg_memory.head", "advice.fg_memory.rests", "look.fits.tip.quality", "look.fits.tip.textures"] {
            assert!(xiaohu_native_core::i18n::lookup(key).is_some(), "{key}");
        }
        let plain = rest_message_with(None);
        let quality = rest_message_with(Some("look.fits.tip.quality"));
        let textures = rest_message_with(Some("look.fits.tip.textures"));
        assert!(!plain.is_empty() && quality.starts_with(&plain) && quality != plain && quality != textures);
        assert!(!quality.contains("advice.") && !textures.contains("look.fits."));
    }

    /// `parts`: frames a second drawn, for so many seconds, with so many pictures made to each and MiB outside. After how many seconds it was told.
    fn worth(parts: &[[u64; 4]]) -> Option<u64> {
        const BEGIN: u64 = 4_000;
        let (mut worth, mut quarters, mut frames) = (Worth::default(), BEGIN, 0);
        for &[a_second, seconds, each, outside] in parts {
            for _ in 0..seconds * 4 {
                quarters += 1;
                frames += a_second;
                if worth.look(quarters * 250, frames / 4, each, outside * MIB) {
                    return Some((quarters - BEGIN) / 4);
                }
            }
        }
        None
    }

    /// The numbers of the log of an RTX 5060 Ti of 8 GB, 29 Dec 2026.
    #[test]
    fn generated_pictures_that_bring_nothing_are_told_of() {
        // 19:57: 38 without; 24, 19 and 15 with them, 379 to 539 MiB outside. Within ten seconds or so.
        let at = worth(&[[38, 30, 0, 32], [24, 3, 1, 379], [18, 3, 1, 443], [15, 9, 1, 539]]);
        assert!(at.is_some_and(|at| (38..=41).contains(&at)), "{at:?}");
        // 19:52: 39 without, 30 with them: 60 shown. 20:07: 32 without, 22 with them: 44 shown.
        assert_eq!(worth(&[[39, 30, 0, 95], [30, 60, 1, 255]]), None);
        assert_eq!(worth(&[[32, 30, 0, 320], [22, 60, 1, 613]]), None);
        // With nothing outside it is a slow place; and long after they came it is another one.
        assert_eq!(worth(&[[60, 30, 0, 0], [25, 60, 1, 0]]), None);
        assert_eq!(worth(&[[60, 30, 0, 0], [50, 30, 1, 400], [20, 60, 1, 400]]), None);
        // Nobody knows how it was without them.
        assert_eq!(worth(&[[15, 60, 1, 600]]), None);
        // Ten seconds in a menu at 118 are not what there was without them: the 38 before it still are.
        let (mut menu, mut now, mut frames) = (Worth::default(), 0, 0);
        for (a_second, quarters, world) in [(38, 40, true), (118, 40, false), (38, 8, true)] {
            for _ in 0..quarters {
                (now, frames) = (now + 250, frames + a_second);
                if world {
                    menu.look(now, frames / 4, 0, 0);
                } else {
                    menu.anew(now, frames / 4);
                }
            }
        }
        assert!(menu.without.is_some_and(|(_, a_second)| (37..=39).contains(&a_second)), "{menu:?}");
        if std::env::var_os("XIAOHU_NATIVE_FG_WORTH").is_none() {
            assert!(!asks_for_worth());
        }
    }

    /// The numbers of the same log: 6,554 of 7,075 MiB in use without them, and 631 to be free.
    #[test]
    fn they_are_tried_once_where_the_room_is_nearly_there() {
        let is = |used: u64, room: u64, outside: u64| worth_a_try([used * MIB, room * MIB], 631 * MIB, outside * MIB);
        assert!(is(6_554, 7_075, 0));
        assert!(!is(6_400, 7_075, 0), "there is room: they come back by themselves");
        assert!(!is(7_392, 7_075, 0), "they would be beyond the last limit at once");
        assert!(!is(6_554, 7_075, 256), "it is too full without them");
        assert!(!is(0, 0, 0), "nobody knows");
        // Only with a fresh number of how it was without them.
        let worth = Worth { without: Some((10_000, 38)), ..Worth::default() };
        assert!(worth.knows(16_000) && !worth.knows(16_001) && !Worth::default().knows(0) && !Worth { told: true, ..worth }.knows(16_000));
        if std::env::var_os("XIAOHU_NATIVE_FG_TRY").is_none() {
            assert!(!asks_to_try());
        }
    }

    #[test]
    fn textures_lose_detail_only_on_a_full_card() {
        assert!(left([10_000 * MIB, 11_000 * MIB]) > 0 && left([10_800 * MIB, 11_000 * MIB]) < 0);
    }

    #[test]
    fn soft_headroom_paces_trim_and_counts_demoted_memory() {
        if std::env::var_os("XIAOHU_NATIVE_VRAM_HEADROOM").is_none() {
            assert!(!soft_headroom());
        }
        // Missing/zero budget leaves the hard cap untouched.
        assert_eq!(soft_most([0, 0], [0, 0], 1_000 * MIB, 0, 1_024 * MIB, 0, 1_024 * MIB), 1_024 * MIB);
        // Roomy 16 GB card keeps its full cold cache untouched.
        assert_eq!(soft_most([15_000 * MIB, 10_000 * MIB], [3_000 * MIB, 200 * MIB], 2_000 * MIB, 0, 1_024 * MIB, 0, u64::MAX), 4_325 * MIB);
        // Tight 16 GB card (966 MiB free, 3,661 MiB kept) paces down 64 MiB/tick instead of waiting for WDDM eviction.
        let first = soft_most([14_913 * MIB, 13_947 * MIB], [4_576 * MIB, 290 * MIB], 3_661 * MIB, 0, 1_024 * MIB, 0, 3_700 * MIB);
        assert_eq!(first, 3_597 * MIB);
        // Once `unseen` fires (`eased > 0`, already including `heaps/8`), trim responds promptly without pacing or double-counting slack.
        let eased = soft_most([14_913 * MIB, 13_947 * MIB], [4_576 * MIB, 290 * MIB], 3_661 * MIB, 1_468 * MIB, 1_024 * MIB, 0, 3_700 * MIB);
        assert!(eased < 3_597 * MIB);
        // Active overflow with 576 MiB demoted stays negative even when DXGI free briefly hits 776 MiB, without hitting deep floor (`-768 MiB`).
        assert!(left([10_160 * MIB, 10_936 * MIB]) > 0);
        let mild = left_for_headroom([10_160 * MIB, 10_936 * MIB], 576 * MIB);
        assert!(mild < 0 && mild > -(768 * MIB as i64));
        // Still free with 0 demoted stays above `-768 MiB` (cannot enter the 3/8 floor without real overcommit or active demotion).
        assert!(left_for_headroom([10_700 * MIB, 10_936 * MIB], 0) > -(768 * MIB as i64));
        // Active + demoted well past budget crosses `-768 MiB` into the 3/8 floor.
        assert!(left_for_headroom([11_166 * MIB, 10_936 * MIB], 960 * MIB) < -(768 * MIB as i64));
        // Reserve scales cleanly across 0/4/6/8/12/16/24 GB budgets.
        assert_eq!(soft_reserve(0), 0);
        assert_eq!(soft_reserve(4_096 * MIB), 1_024 * MIB);
        assert_eq!(soft_reserve(7_083 * MIB), 7_083 * MIB / 6);
        assert_eq!(soft_reserve(14_913 * MIB), 14_913 * MIB / 6);
    }

    #[test]
    fn a_short_card_counts_the_room_frame_generation_has_not_taken_yet() {
        let short = super::super::card::SHORT;
        // Nothing held (`fg_room` off, or frame generation has its memory): the line as it was.
        assert_eq!(short_line_with(short, 11_132 * MIB, 0), short);
        // 2560x1440, DLSS 2x: 531 MiB are held free and count as gone already.
        assert_eq!(short_line_with(short, 11_132 * MIB, 531 * MIB), short + 531 * MIB);
        // 800 MiB free of a 12 GB card: short with the room held, not short without.
        assert!(is_short(800 * MIB, short_line_with(short, 11_132 * MIB, 531 * MIB), false) && !is_short(800 * MIB, short, false));
        // Never more than half the budget, and never less than the usual line.
        assert_eq!(short_line_with(short, 2_000 * MIB, 918 * MIB), 1_000 * MIB);
        assert_eq!(short_line_with(short, 1_024 * MIB, 918 * MIB), short);
        // The smaller line of a 4 GB card is raised in the same way.
        assert_eq!(short_line_with(384 * MIB, 3_600 * MIB, 262 * MIB), 646 * MIB);
    }

    #[test]
    fn fg_room_sizes_generators_and_holds_unallocated_headroom_without_double_counting() {
        use super::super::generate::Generator;
        let ui4k = 3840 * 2160 * 4;
        let p1080 = 1920 * 1080;
        let p1440 = 2560 * 1440;
        let p4k = 3840 * 2160;
        // 0 when no generated frames are asked for.
        assert_eq!(room_for(Generator::Dlss, p1080, 4, ui4k, 0, false), 0);
        // 1080p / 1440p / 4K 2x..4x DLSS (direct & Streamline), FSR, MVFG, XeSS (SDR & HDR).
        assert_eq!(room_for(Generator::Dlss, p1080, 4, ui4k, 1, false) / MIB, 396);
        assert_eq!(room_for(Generator::Dlss, p1440, 4, ui4k, 1, false) / MIB, 531);
        assert_eq!(room_for(Generator::Dlss, p4k, 4, ui4k, 1, false) / MIB, 918);
        assert_eq!(room_for(Generator::Dlss, p4k, 4, ui4k, 3, false) / MIB, 1171);
        assert_eq!(room_for(Generator::Dlss, p1080, 4, ui4k, 1, true) / MIB, 262);
        assert_eq!(room_for(Generator::Dlss, p1440, 4, 0, 1, true) / MIB, 391);
        assert_eq!(room_for(Generator::Dlss, p4k, 4, 0, 1, true) / MIB, 760);
        assert_eq!(room_for(Generator::Fsr, p1080, 4, ui4k, 1, false) / MIB, 332);
        assert_eq!(room_for(Generator::Fsr, p1440, 4, ui4k, 1, false) / MIB, 443);
        assert_eq!(room_for(Generator::Fsr, p4k, 4, ui4k, 1, false) / MIB, 760);
        assert_eq!(room_for(Generator::Mvfg, p1080, 4, ui4k, 1, false) / MIB, 261);
        assert_eq!(room_for(Generator::Mvfg, p1440, 4, ui4k, 1, false) / MIB, 353);
        assert_eq!(room_for(Generator::Mvfg, p4k, 4, ui4k, 1, false) / MIB, 617);
        assert_eq!(room_for(Generator::Xess, p1080, 4, 0, 1, false) / MIB, 238);
        assert_eq!(room_for(Generator::Xess, p1440, 4, 0, 1, false) / MIB, 349);
        assert_eq!(room_for(Generator::Xess, p4k, 4, 0, 1, false) / MIB, 665);
        assert_eq!(room_for(Generator::Xess, p4k, 8, 0, 1, false) / MIB, 855);
        // When off or once FG is live (unallocated == 0), large-card headroom is bit-for-bit identical to `left`.
        assert_eq!(left_for_fg_room([10_000 * MIB, 10_788 * MIB], 0), left([10_000 * MIB, 10_788 * MIB]));
        // Before FG allocates, unallocated room is added to `FREE` so `Aim` stays continuous across FG allocation.
        let before = left_for_fg_room([9_500 * MIB, 10_788 * MIB], 531 * MIB);
        let after = left_for_fg_room([(9_500 + 531) * MIB, 10_788 * MIB], 0);
        assert_eq!(before, after);
        assert_eq!(before, (10_788 - 256 - 531 - 9_500) as i64 * MIB as i64);
        // Roomy card stays strongly positive (no texture softening).
        assert!(left_for_fg_room([9_000 * MIB, 15_200 * MIB], 918 * MIB) > 4_000 * MIB as i64);
    }
}
