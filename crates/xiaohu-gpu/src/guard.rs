//! When the title must be left to its own way, whatever a switch of ours would
//! like to leave out, make coarser or show more often.
//!
//! Licensed under GPL-3.0-or-later.
//!
//! Twice a frame someone looks at the title: its game tick (`note_tick`, from
//! `xiaohu_hle::moment_feed`) and its render thread as it begins a frame
//! ([`frame_begins`]), before any work of that frame is recorded. The second
//! settles ONE [`Verdict`] for the frame, out of what it sees itself and of all
//! that the ticks since the last one saw, and everybody reads that ([`now`]):
//! the same answer on every thread until the next frame. Nothing runs until
//! somebody wants the moment (`crate::moment::want`).
//!
//! Both have to go on. A verdict older than [`DEAD_US`], or with
//! [`DEAD_PRESENTS`] presents behind it, is none ([`now`], [`mask`]); a tick
//! that stays out for [`LATE_FRAMES`] frames is [`sign::UNKNOWN`]
//! ([`TickWatch`]). Closed in both cases: an old answer says nothing.
//!
//! What is seen is a set of signs ([`sign`]). Two guards answer to them:
//!
//! - **RestGuard**: whether work may rest. Any trip gives at least
//!   [`LEAST_FULL`] full frames: two make both buffers of a pair anew that
//!   swaps by odd and even frames, three are a whole beat of `crate::turns`.
//!   Cutscenes, cuts, loads, hitches, Photo Mode and resets give [`HOLD_US`],
//!   counted from the last frame that showed the sign.
//! - **FgGuard**: what frame generation and the hold of the game tick may do.
//!   In a cutscene, a menu, Photo Mode or a load both are what the player set
//!   ([`Generation::Asked`]). Around a cut, a hitch, a fast swing or while the
//!   player aims the factor stays as it is ([`Generation::Keep`]): each switch
//!   of it shows some six uneven frames. Whether a picture may be made BETWEEN
//!   two frames is not said here: `crate::dlssfg` compares the two cameras it
//!   really has, and that is exact.
//!
//! [`mask`] is the whole of it in one number, for `crate::moment::guard`: 0 is
//! open, anything else and `None` closed.
//!
//! A frame that is not settled, a build we cannot read: the title's own way.
//!
//! The camera. The title keeps two records and swaps them. Which of the two
//! the frame that begins will draw with is not proven, so both are looked at:
//! a cut is then seen in time in either case, at worst a frame early. The
//! probe ([`probe`]) counts which one it was.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use crate::dlssfg::Camera;

/// What was seen, a bit each.
pub mod sign {
    /// The title cannot be read: a build we do not know, a part of it that is
    /// not there now, or a game tick that says nothing any more.
    pub const UNKNOWN: u32 = 1 << 0;
    /// Our own menu is open.
    pub const OVERLAY: u32 = 1 << 1;
    /// A screenshot is asked for and not taken yet.
    pub const SCREENSHOT: u32 = 1 << 2;
    /// A load, or no player.
    pub const LOADING: u32 = 1 << 3;
    pub const PAUSED: u32 = 1 << 4;
    pub const MENU: u32 = 1 << 5;
    pub const MAP: u32 = 1 << 6;
    pub const PHOTO: u32 = 1 << 7;
    /// A cutscene or another camera than the one of play.
    pub const CUTSCENE: u32 = 1 << 8;
    /// The camera stands somewhere else than in the last frame.
    pub const CUT: u32 = 1 << 9;
    /// The same between the title's two camera records.
    pub const CUT_AHEAD: u32 = 1 << 10;
    /// The player's place was set anew.
    pub const TELEPORT: u32 = 1 << 11;
    /// The title or the upscaler started the picture's history anew.
    pub const RESET: u32 = 1 << 12;
    /// A frame that took far too long.
    pub const HITCH: u32 = 1 << 13;
    /// The camera turned very fast, on the spot.
    pub const SWING: u32 = 1 << 14;
    /// The player aims.
    pub const AIM: u32 = 1 << 15;
    /// The player looks at somebody (the title's lock-on).
    pub const LOCK_ON: u32 = 1 << 16;
    /// The title covers the picture or uncovers it: a fade.
    pub const FADE: u32 = 1 << 17;
    /// The player got into a vehicle or out of it.
    pub const RIDE: u32 = 1 << 18;
    /// Only in [`super::mask`]: no sign now, but one shortly before.
    pub const HELD: u32 = 1 << 19;

    pub(crate) const NAMES: [&str; 20] = [
        "unknown",
        "our menu",
        "screenshot",
        "loading",
        "paused",
        "menu",
        "map",
        "photo mode",
        "cutscene",
        "cut",
        "cut ahead",
        "teleport",
        "reset",
        "hitch",
        "swing",
        "aim",
        "lock-on",
        "fade",
        "ride",
        "held",
    ];

    /// The names of the bits in `signs`.
    pub fn text(signs: u32) -> String {
        named(&NAMES, signs)
    }

    /// The names of the bits set, with a comma between; "none" for none.
    pub fn named(names: &[&str], bits: u32) -> String {
        let on: Vec<&str> = names
            .iter()
            .enumerate()
            .filter(|(i, _)| bits & (1 << i) != 0)
            .map(|(_, name)| *name)
            .collect();
        if on.is_empty() {
            "none".to_owned()
        } else {
            on.join(", ")
        }
    }
}

/// In these moments the title does everything its own way.
pub const OWN_WAY: u32 = sign::UNKNOWN
    | sign::OVERLAY
    | sign::SCREENSHOT
    | sign::LOADING
    | sign::PAUSED
    | sign::MENU
    | sign::MAP
    | sign::PHOTO
    | sign::CUTSCENE
    | sign::FADE;
/// Behind these nothing old is worth anything: [`HOLD_US`] at the full rate.
const LONG: u32 = sign::LOADING
    | sign::PHOTO
    | sign::CUTSCENE
    | sign::CUT
    | sign::CUT_AHEAD
    | sign::TELEPORT
    | sign::RESET
    | sign::HITCH
    | sign::FADE
    | sign::RIDE;
/// All that sends work back to the full rate.
const TRIPS: u32 = OWN_WAY | LONG | sign::SWING;

/// Full frames of a trip, with the last one that shows it.
pub const LEAST_FULL: u32 = 3;
/// The full rate behind a sign of `LONG`.
pub const HOLD_US: u64 = 500_000;
/// A frame this long is a hitch; the longer one a load.
const HITCH_US: u64 = 60_000;
const LOAD_US: u64 = 250_000;
/// An answer this old is none, nor is one behind which the title has presented
/// so often: whoever gave it has stopped. (A frame as long as this is a load;
/// the presents run at most three frames behind the one that begins.)
const DEAD_US: u64 = LOAD_US;
const DEAD_PRESENTS: u32 = 6;
/// So many frames begun with no game tick between them: the title does not play.
/// Two may be, as the two threads do not go in step.
const LATE_FRAMES: u32 = 3;
/// From one frame to the next: metres, and metres a second for a frame that
/// took longer, and the change of the field of view that no play makes.
const CUT_METRES: f32 = 3.0;
const CUT_SPEED: f32 = 90.0;
const CUT_FOV: f32 = 1.15;
/// Degrees a hand on the mouse can make in one frame, on the spot: from the
/// first on a swing, from the second on a cut.
const SWING_DEGREES: f32 = 12.0;
const CUT_DEGREES: f32 = 60.0;

/// What frame generation may do with its factor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Generation {
    /// What the player set, nothing of ours.
    #[default]
    Asked,
    /// The factor stays what it is; no switch now.
    Keep,
    /// The factor may be chosen.
    Free,
}

/// What is settled for one frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Verdict {
    /// The render thread's frames since the first, 0 for none.
    pub frame: u32,
    /// [`sign`]s seen as it began.
    pub signs: u32,
    /// RestGuard: whether work may be left out of this frame.
    pub may_rest: bool,
    /// FgGuard: what generation may do.
    pub generation: Generation,
    /// FgGuard: whether the game tick may be held back to shorten the delay.
    pub hold: bool,
    /// The title's own way in everything: in and shortly behind [`OWN_WAY`].
    pub own_way: bool,
}

const SETTLED: u64 = 1 << 63;

impl Verdict {
    fn pack(self) -> u64 {
        let generation = match self.generation {
            Generation::Asked => 0u64,
            Generation::Keep => 1,
            Generation::Free => 2,
        };
        u64::from(self.frame)
            | (u64::from(self.signs & 0x1f_ffff) << 32)
            | (u64::from(self.may_rest) << 56)
            | (u64::from(self.hold) << 57)
            | (u64::from(self.own_way) << 58)
            | (generation << 59)
            | SETTLED
    }

    /// `None`: no frame has been settled.
    fn unpack(v: u64) -> Option<Self> {
        (v & SETTLED != 0).then(|| Verdict {
            frame: v as u32,
            signs: (v >> 32) as u32 & 0x1f_ffff,
            may_rest: v & (1 << 56) != 0,
            hold: v & (1 << 57) != 0,
            own_way: v & (1 << 58) != 0,
            generation: match (v >> 59) & 3 {
                2 => Generation::Free,
                1 => Generation::Keep,
                _ => Generation::Asked,
            },
        })
    }
}

/// Whether work may rest ([module comment](self)).
#[derive(Clone, Copy, Debug, Default)]
struct RestGuard {
    /// Full frames still to come, with the one that is settled now.
    full: u32,
    until_us: u64,
}

impl RestGuard {
    /// One frame; whether it is a full one.
    fn step(&mut self, signs: u32, now_us: u64) -> bool {
        if signs & TRIPS != 0 {
            self.full = LEAST_FULL;
        }
        if signs & LONG != 0 {
            self.until_us = now_us + HOLD_US;
        }
        let full = self.full > 0 || now_us < self.until_us;
        self.full = self.full.saturating_sub(1);
        full
    }
}

/// What generation and the hold may do ([module comment](self)).
#[derive(Clone, Copy, Debug, Default)]
struct FgGuard {
    /// Since a sign of [`OWN_WAY`], until work may rest again.
    own: bool,
    /// Since a frame whose length says nothing, as long.
    odd_time: bool,
}

impl FgGuard {
    fn step(&mut self, signs: u32, full: bool) -> (Generation, bool) {
        self.own = signs & OWN_WAY != 0 || (self.own && full);
        self.odd_time =
            signs & (sign::HITCH | sign::LOADING | sign::RESET) != 0 || (self.odd_time && full);
        let generation = if self.own {
            Generation::Asked
        } else if full || signs & (sign::AIM | sign::LOCK_ON) != 0 {
            Generation::Keep
        } else {
            Generation::Free
        };
        (generation, !self.own && !self.odd_time)
    }
}

/// Both guards and the count of frames.
#[derive(Clone, Copy, Debug, Default)]
struct Guard {
    frame: u32,
    rest: RestGuard,
    generation: FgGuard,
}

impl Guard {
    fn step(&mut self, signs: u32, now_us: u64) -> Verdict {
        self.frame = self.frame.wrapping_add(1).max(1);
        let full = self.rest.step(signs, now_us);
        let (generation, hold) = self.generation.step(signs, full);
        Verdict {
            frame: self.frame,
            signs,
            may_rest: !full,
            generation,
            hold,
            own_way: self.generation.own,
        }
    }
}

/// Whether the title's game tick still comes, as its render thread sees it.
#[derive(Clone, Copy, Debug, Default)]
struct TickWatch {
    seen: u32,
    /// Frames begun since a tick was new.
    without: u32,
}

impl TickWatch {
    /// A frame begins: `ticks` so far, the last `age_us` ago. Whether what the
    /// last one said still counts.
    fn step(&mut self, ticks: u32, age_us: u64) -> bool {
        self.without = if ticks == self.seen {
            self.without.saturating_add(1)
        } else {
            0
        };
        self.seen = ticks;
        ticks != 0 && self.without < LATE_FRAMES && age_us < DEAD_US
    }
}

/// The way of a camera from one record to another.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Way {
    metres: f32,
    degrees: f32,
    /// The wider field of view over the narrower.
    fov: f32,
}

/// `None` where one of the two is no camera (a record not written yet).
fn way(from: &Camera, to: &Camera) -> Option<Way> {
    let length = |r: [f32; 4]| (r[0] * r[0] + r[1] * r[1] + r[2] * r[2]).sqrt();
    let a_camera = |c: &Camera| {
        (length(c.matrix[2]) - 1.0).abs() < 0.05
            && c.matrix[3][..3].iter().all(|v| v.is_finite())
            && c.fov_degrees.is_finite()
            && c.fov_degrees > 1.0
    };
    if !a_camera(from) || !a_camera(to) {
        return None;
    }
    let off = |row: usize| {
        let (a, b) = (from.matrix[row], to.matrix[row]);
        length([a[0] - b[0], a[1] - b[1], a[2] - b[2], 0.0])
    };
    Some(Way {
        metres: off(3),
        // By the length of the difference: exact for small angles too.
        degrees: 2.0 * (off(2) / 2.0).min(1.0).asin().to_degrees(),
        fov: (from.fov_degrees / to.fov_degrees).max(to.fov_degrees / from.fov_degrees),
    })
}

/// A cut, a swing or neither, for a frame of `seconds`.
fn sign_of_way(way: Way, seconds: f32) -> u32 {
    if way.metres > CUT_METRES.max(CUT_SPEED * seconds)
        || way.fov > CUT_FOV
        || way.degrees > CUT_DEGREES
    {
        sign::CUT
    } else if way.degrees > SWING_DEGREES {
        sign::SWING
    } else {
        0
    }
}

/// The verdict of the frame being recorded ([`Verdict::pack`]); 0 before the
/// first.
static SETTLED_NOW: AtomicU64 = AtomicU64::new(0);
/// When it was settled ([`now_us`]), and the title's presents until then.
/// Written behind it and read before it: at worst a new verdict counts as old.
static SETTLED_AT_US: AtomicU64 = AtomicU64::new(0);
static SETTLED_AT_PRESENT: AtomicU32 = AtomicU32::new(0);
/// The title's presents so far.
static PRESENTS: AtomicU32 = AtomicU32::new(0);
/// The signs of the title's last game tick, those of all since a frame began,
/// how many there were (0: none ever) and when the last was.
static TICK: AtomicU32 = AtomicU32::new(0);
static TICKS_SINCE: AtomicU32 = AtomicU32::new(0);
static TICKS: AtomicU32 = AtomicU32::new(0);
static TICK_AT_US: AtomicU64 = AtomicU64::new(0);
/// [`TICKS`] as the last frame began.
static TICKS_TAKEN: AtomicU32 = AtomicU32::new(0);
/// What the last game tick read, for the log alone ([`note_read`]).
static READ: AtomicU32 = AtomicU32::new(0);
static READ_NAMES: OnceLock<&'static [&'static str]> = OnceLock::new();
/// Signs from elsewhere, for the next frame that begins.
static LATER: AtomicU32 = AtomicU32::new(0);

fn now_us() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_micros() as u64
}

/// `XIAOHU_MOMENT_GUARD` (on): the switches that rest work or lower detail give
/// everything back in the first frame of a cutscene, a menu and Photo Mode.
/// Off, they do what each of them did before. What is new asks [`now`] and is
/// guarded either way.
pub fn corrects() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool_alias(
        &ON,
        "XIAOHU_MOMENT_GUARD",
        "VICTORY_MOMENT_GUARD",
        "cutscenes, menus and Photo Mode are the game's own way from their first frame",
    )
}

/// `XIAOHU_MOMENT_PROBE=1` (off): every change of a sign goes to the log with
/// its frame. Changes nothing by itself.
pub fn probe() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_MOMENT_PROBE",
        "VICTORY_MOMENT_PROBE",
        "log each change of what is known of the moment",
    )
}

/// Whether anybody needs the signs: if not, nobody looks.
pub fn wanted() -> bool {
    crate::moment::wanted() || probe()
}

/// The verdict in `packed`, unless it is `age_us` or `presents` too old.
fn alive(packed: u64, age_us: u64, presents: u32) -> Option<Verdict> {
    (age_us < DEAD_US && presents < DEAD_PRESENTS)
        .then(|| Verdict::unpack(packed))
        .flatten()
}

fn settled() -> Option<Verdict> {
    let at_us = SETTLED_AT_US.load(Ordering::Acquire);
    let at_present = SETTLED_AT_PRESENT.load(Ordering::Acquire);
    alive(
        SETTLED_NOW.load(Ordering::Acquire),
        now_us().saturating_sub(at_us),
        PRESENTS.load(Ordering::Relaxed).wrapping_sub(at_present),
    )
}

/// Whether somebody settles the frames, and still does.
pub(crate) fn is_settled() -> bool {
    settled().is_some()
}

/// The title presented a frame. (Whatever thread it is; no frame of ours.)
pub(crate) fn note_present() {
    PRESENTS.fetch_add(1, Ordering::Relaxed);
}

/// What is settled for the frame being recorded. Before the first, on a build
/// without the hook at the frame's begin, and once that comes no more, the
/// title's own way.
pub fn now() -> Verdict {
    now_of(settled())
}

fn now_of(settled: Option<Verdict>) -> Verdict {
    settled.unwrap_or(Verdict {
        own_way: true,
        ..Verdict::default()
    })
}

fn mask_of(settled: Option<Verdict>) -> Option<u32> {
    let v = settled?;
    let trips = v.signs & TRIPS;
    Some(if trips == 0 && !v.may_rest {
        sign::HELD
    } else {
        trips
    })
}

/// Why nothing may rest in the frame being recorded: [`sign`]s, or
/// [`sign::HELD`] shortly behind one; 0: it may. `None`: nobody feeds the
/// guard, or not any more, and it is closed then. Aiming and the lock-on are
/// not in it ([`now`] has them): they stop no rest.
pub fn mask() -> Option<u32> {
    mask_of(settled())
}

/// Whether nothing may rest now, for a switch that has no rule of its own for
/// it: closed ([`mask`]) while somebody feeds the guard or should. False with
/// the correction off, and while nobody wants the moment.
pub(crate) fn closed() -> bool {
    wanted() && corrects() && mask() != Some(0)
}

/// For work of the render thread and its helpers: the title's own way in this
/// frame, and wherever nothing is settled. False with the correction off.
pub(crate) fn own_way() -> bool {
    corrects() && now().own_way
}

/// The same for work of the title's game tick, which runs ahead of the render
/// thread: also from the first tick that shows a sign, and while there is none.
pub fn own_way_in_tick() -> bool {
    corrects() && own_way_before_tick()
}

/// The same whether or not the correction is on, for what is new and always
/// guarded: the hold of the next tick (`crate::reflex::hold`), which begins
/// before the render thread has settled the frame of the last one.
pub(crate) fn own_way_before_tick() -> bool {
    own_way_with(settled(), last_tick())
}

/// The signs of the last game tick; `None`: there was none lately.
fn last_tick() -> Option<u32> {
    (TICKS.load(Ordering::Acquire) != 0
        && now_us().saturating_sub(TICK_AT_US.load(Ordering::Relaxed)) < DEAD_US)
        .then(|| TICK.load(Ordering::Relaxed))
}

/// What a game tick read of the title that makes it the title's own, a bit for
/// each thing with its name: four of them are one [`sign::CUTSCENE`], and which
/// it was the signs do not say. Nothing goes by it but the log.
pub fn note_read(bits: u32, names: &'static [&'static str]) {
    READ_NAMES.get_or_init(|| names);
    READ.store(bits, Ordering::Relaxed);
}

/// The name of bit `i` of [`note_read`].
pub(crate) fn read_name(i: usize) -> &'static str {
    READ_NAMES
        .get()
        .and_then(|names| names.get(i))
        .copied()
        .unwrap_or("not named")
}

/// Why the coming tick is the title's own ([`own_way_before_tick`]), for the
/// log: what the last one read, and the signs of [`OWN_WAY`] with those the
/// render thread saw itself. Neither: one of them was there shortly before.
pub(crate) fn why_own() -> (u32, u32) {
    let tick = last_tick();
    let signs = tick.unwrap_or(sign::UNKNOWN) | settled().map_or(sign::UNKNOWN, |v| v.signs);
    (
        tick.map_or(0, |_| READ.load(Ordering::Relaxed)),
        signs & OWN_WAY,
    )
}

/// `tick`: the signs of the last one, `None` if there was none lately.
fn own_way_with(settled: Option<Verdict>, tick: Option<u32>) -> bool {
    tick.is_none_or(|signs| signs & OWN_WAY != 0) || now_of(settled).own_way
}

/// The signs of a game tick of the title.
pub fn note_tick(signs: u32) {
    TICK.store(signs, Ordering::Relaxed);
    TICKS_SINCE.fetch_or(signs, Ordering::Relaxed);
    TICK_AT_US.store(now_us(), Ordering::Relaxed);
    // (Never 0 again: that is "none ever".)
    if TICKS.fetch_add(1, Ordering::Release) == u32::MAX {
        TICKS.store(1, Ordering::Release);
    }
    if signs & (LONG | OWN_WAY) != 0 && corrects() {
        // Everything in `crate::turns` runs in full, until half a second
        // behind the last of these ticks.
        crate::turns::cut();
    }
}

/// Whether a game tick came since the last frame began. What it saw is taken
/// by the one that begins now ([`frame_begins`]); without one, the render
/// thread has to look for itself.
pub fn ticked() -> bool {
    TICKS.load(Ordering::Acquire) != TICKS_TAKEN.load(Ordering::Relaxed)
}

/// A sign that is noticed elsewhere, late: the next frame that begins takes it.
pub(crate) fn note(signs: u32) {
    LATER.fetch_or(signs, Ordering::AcqRel);
}

/// What the layer itself knows, without the title.
fn own_signs() -> u32 {
    let mut signs = 0;
    // (Not a frame that a test's capture saves: a run that takes pictures
    // would then never show what it is to judge.)
    if crate::capture::screenshot_pending() {
        signs |= sign::SCREENSHOT;
    }
    if crate::pager::held_for_streaming()
        || crate::loadwatch::title_stands_for_files()
        || crate::loadwatch::is_dark()
    {
        signs |= sign::LOADING;
    }
    signs
}

struct State {
    guard: Guard,
    ticks: TickWatch,
    last_us: Option<u64>,
    /// The camera record in use as the last frame began.
    camera: Option<Camera>,
    /// Both as this one began, for the probe.
    seen: [Option<Camera>; 2],
}

static STATE: Mutex<State> = Mutex::new(State {
    guard: Guard {
        frame: 0,
        rest: RestGuard {
            full: 0,
            until_us: 0,
        },
        generation: FgGuard {
            own: false,
            odd_time: false,
        },
    },
    ticks: TickWatch {
        seen: 0,
        without: 0,
    },
    last_us: None,
    camera: None,
    seen: [None; 2],
});

/// The signs of time and camera for a frame that begins `took_us` after the
/// last one (`None`: the first), and the way to the camera now.
fn signs_between(
    took_us: Option<u64>,
    last: Option<&Camera>,
    now: &[Option<Camera>; 2],
) -> (u32, Option<Way>) {
    let took = took_us.unwrap_or(0);
    let mut signs = 0;
    if took >= LOAD_US {
        signs |= sign::LOADING;
    }
    if took >= HITCH_US {
        signs |= sign::HITCH;
    }
    let seconds = took as f32 / 1e6;
    let between = |a: Option<&Camera>, b: Option<&Camera>| way(a?, b?);
    let to_now = between(last, now[0].as_ref());
    signs |= to_now.map_or(0, |w| sign_of_way(w, seconds));
    let ahead = between(now[0].as_ref(), now[1].as_ref()).map_or(0, |w| sign_of_way(w, seconds));
    if ahead & sign::CUT != 0 {
        signs |= sign::CUT_AHEAD;
    }
    (signs | (ahead & sign::SWING), to_now)
}

/// What the game ticks since the last frame saw, with the last one in any
/// case; `goes_on`: whether it still counts ([`TickWatch`]).
fn signs_of_ticks(since: u32, last: u32, goes_on: bool) -> u32 {
    since | if goes_on { last } else { sign::UNKNOWN }
}

/// The title's render thread begins a frame: `signs` is what it shows of
/// itself, `cameras` the record its render threads use now and the other one.
/// What its game ticks saw since the last one is added here.
/// Call it once a frame while [`wanted`], before anything of the frame is
/// recorded.
pub fn frame_begins(signs: u32, cameras: [Option<Camera>; 2]) -> Verdict {
    if let Some(camera) = &cameras[0] {
        crate::moment::note_view(camera);
    }
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let at = now_us();
    let took = state
        .last_us
        .replace(at)
        .map(|last| at.saturating_sub(last));
    let (between, way) = signs_between(took, state.camera.as_ref(), &cameras);
    let ticks = TICKS.load(Ordering::Acquire);
    TICKS_TAKEN.store(ticks, Ordering::Relaxed);
    let tick_age = at.saturating_sub(TICK_AT_US.load(Ordering::Relaxed));
    let ticked = signs_of_ticks(
        TICKS_SINCE.swap(0, Ordering::Relaxed),
        TICK.load(Ordering::Relaxed),
        state.ticks.step(ticks, tick_age),
    );
    let signs = signs | ticked | own_signs() | between | LATER.swap(0, Ordering::AcqRel);
    let before = Verdict::unpack(SETTLED_NOW.load(Ordering::Relaxed)).map_or(0, |v| v.signs);
    let verdict = state.guard.step(signs, at);
    if cameras[0].is_some() {
        state.camera = cameras[0];
    }
    let probe = probe();
    if probe {
        state.seen = cameras;
    }
    drop(state);
    SETTLED_NOW.store(verdict.pack(), Ordering::Release);
    SETTLED_AT_PRESENT.store(PRESENTS.load(Ordering::Relaxed), Ordering::Release);
    SETTLED_AT_US.store(at, Ordering::Release);
    if signs & (LONG | OWN_WAY) != 0 && corrects() {
        crate::turns::cut();
    }
    if probe {
        say(verdict, before, took.unwrap_or(0), way.unwrap_or_default());
    }
    verdict
}

/// A line of the probe may still be written.
pub fn may_say() -> bool {
    const LINES: u32 = 6_000;
    static SAID: AtomicU32 = AtomicU32::new(0);
    SAID.load(Ordering::Relaxed) < LINES && SAID.fetch_add(1, Ordering::Relaxed) < LINES
}

/// Frames whose camera at the upscaler's dispatch was the record in use as the
/// frame began, the other one, or neither.
static DRAWN_WITH: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];

fn say(verdict: Verdict, before: u32, took_us: u64, way: Way) {
    if verdict.signs != before && may_say() {
        tracing::info!(
            frame = verdict.frame,
            presented = crate::frame::current(),
            on = sign::text(verdict.signs & !before).as_str(),
            off = sign::text(before & !verdict.signs).as_str(),
            may_rest = verdict.may_rest,
            generation = ?verdict.generation,
            hold = verdict.hold,
            detail = format_args!("{:.2}", crate::load_governor::detail()),
            ms = format_args!("{:.1}", took_us as f64 / 1e3),
            metres = format_args!("{:.2}", way.metres),
            degrees = format_args!("{:.1}", way.degrees),
            "moment probe: signs"
        );
    }
    if verdict.frame.is_multiple_of(600) {
        let [in_use, other, neither] =
            [0, 1, 2].map(|i: usize| DRAWN_WITH[i].load(Ordering::Relaxed));
        tracing::info!(
            frame = verdict.frame,
            in_use,
            other,
            neither,
            "moment probe: frames drawn with the camera record in use at their begin, with the other one, with neither"
        );
    }
}

/// Which of the two cameras `drawn` is: 0 the one in use, 1 the other, 2
/// neither. `None` while the two are alike and tell nothing.
fn which(drawn: &Camera, seen: &[Option<Camera>; 2]) -> Option<usize> {
    let same = |c: &Option<Camera>| c.as_ref().is_some_and(|c| c.matrix == drawn.matrix);
    match (same(&seen[0]), same(&seen[1])) {
        (true, true) => None,
        (true, false) => Some(0),
        (false, true) => Some(1),
        (false, false) => Some(2),
    }
}

/// The camera the title draws the frame with, at its upscaler's dispatch.
pub(crate) fn note_drawn(camera: &Camera) {
    if !probe() {
        return;
    }
    let seen = STATE.lock().unwrap_or_else(|e| e.into_inner()).seen;
    if let Some(i) = which(camera, &seen) {
        DRAWN_WITH[i].fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME_US: u64 = 22_000;

    /// The verdicts of `frames` frames, the first `trip` of them (behind ten
    /// quiet ones, not returned) with `signs`.
    fn run(signs: u32, trip: usize, frames: usize) -> Vec<Verdict> {
        let mut guard = Guard::default();
        for i in 0..10 {
            guard.step(0, i * FRAME_US);
        }
        (0..frames)
            .map(|i| guard.step(if i < trip { signs } else { 0 }, (10 + i as u64) * FRAME_US))
            .collect()
    }

    fn camera(place: [f32; 3], degrees: f32, fov_degrees: f32) -> Camera {
        let (sin, cos) = degrees.to_radians().sin_cos();
        Camera {
            matrix: [
                [-sin, cos, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
                [cos, sin, 0.0, 0.0],
                [place[0], place[1], place[2], 1.0],
            ],
            near: 0.1,
            far: 5_000.0,
            fov_degrees,
            aspect: 1.78,
        }
    }

    fn all_signs() -> impl Iterator<Item = u32> {
        (0..sign::NAMES.len() - 1).map(|i| 1u32 << i)
    }

    #[test]
    fn every_trip_of_one_and_of_three_frames_is_full_from_its_first_frame() {
        for signs in all_signs() {
            for trip in [1usize, 3] {
                let said = run(signs, trip, 60);
                let full = said.iter().take_while(|v| !v.may_rest).count();
                assert!(
                    said[full..].iter().all(|v| v.may_rest),
                    "{}: it rests twice",
                    sign::text(signs)
                );
                if signs & TRIPS == 0 {
                    assert_eq!(full, 0, "{}", sign::text(signs));
                } else if signs & LONG != 0 {
                    let hold = (HOLD_US / FRAME_US) as usize;
                    // Half a second from the LAST frame with the sign.
                    assert!(
                        (trip + hold..=trip + hold + 1).contains(&full),
                        "{}: {full}",
                        sign::text(signs)
                    );
                } else {
                    assert_eq!(
                        full,
                        trip + LEAST_FULL as usize - 1,
                        "{}",
                        sign::text(signs)
                    );
                }
            }
        }
    }

    /// Two buffers that swap by odd and even frames, whichever frame the trip
    /// falls in: both are written once the sign is gone or in its last frame.
    #[test]
    fn a_trip_refreshes_both_of_a_pair_of_buffers() {
        for signs in all_signs().filter(|s| s & TRIPS != 0) {
            for trip in [1usize, 3] {
                for parity in 0..2 {
                    let said = run(signs, trip, 60);
                    let mut fresh = [false; 2];
                    for (i, v) in said.iter().enumerate().skip(trip - 1) {
                        if !v.may_rest {
                            fresh[(i + parity) % 2] = true;
                        }
                    }
                    assert_eq!(fresh, [true; 2], "{} of {trip}", sign::text(signs));
                }
            }
        }
    }

    /// At a very low frame rate half a second is less than a beat.
    #[test]
    fn a_whole_beat_even_if_half_a_second_is_one_frame() {
        let mut guard = Guard::default();
        let said: Vec<bool> = (0..5u64)
            .map(|i| {
                guard
                    .step(if i == 1 { sign::CUT } else { 0 }, i * 600_000)
                    .may_rest
            })
            .collect();
        assert_eq!(said, [true, false, false, false, true]);
    }

    #[test]
    fn a_trip_in_the_hold_of_another_starts_the_hold_anew() {
        let mut guard = Guard::default();
        let mut full = 0;
        for i in 0..100u64 {
            let signs = if i == 0 || i == 15 { sign::CUT } else { 0 };
            full += u32::from(!guard.step(signs, i * FRAME_US).may_rest);
        }
        assert_eq!(full, 15 + 23);
    }

    #[test]
    fn generation_is_the_players_in_and_behind_a_cutscene() {
        for signs in all_signs() {
            for trip in [1usize, 3] {
                let said = run(signs, trip, 60);
                let name = sign::text(signs);
                for (i, v) in said.iter().enumerate() {
                    let own = signs & OWN_WAY != 0 && !v.may_rest;
                    assert_eq!(v.generation == Generation::Asked, own, "{name} {i}");
                    assert_eq!(v.own_way, own, "{name} {i}");
                    assert!(!own || !v.hold, "{name} {i}: held");
                    if i < trip {
                        assert_ne!(v.generation, Generation::Free, "{name} {i}");
                    }
                }
                let last = said[59];
                assert!(
                    last.generation == Generation::Free && last.hold && last.may_rest,
                    "{name}: not given back"
                );
            }
        }
    }

    /// The hold of the tick by signs as in the logs of 26 Dec 2026: a cutscene
    /// (a cut every four seconds, each seen in both camera records), a fade and
    /// a menu let go from their first frame to their last; play never does.
    #[test]
    fn scenes_and_menus_let_the_tick_go_from_their_first_frame_and_play_does_not() {
        let cut = |i: usize| match i % 180 {
            90 => sign::CUT_AHEAD,
            91 => sign::CUT,
            _ => 0,
        };
        let said = |signs: &dyn Fn(usize) -> u32| -> Vec<Verdict> {
            let mut guard = Guard::default();
            (0..400)
                .map(|i| guard.step(signs(i), i as u64 * FRAME_US))
                .collect()
        };
        for state in [sign::CUTSCENE, sign::FADE, sign::MENU] {
            let name = sign::text(state);
            let over = 300;
            let v = said(&|i| if i < over { state | cut(i) } else { 0 });
            assert!(v[..over].iter().all(|v| v.own_way && !v.hold), "{name}");
            assert!(v[399].hold && !v[399].own_way, "{name}: not given back");
        }
        let play: [(&str, &[u32]); 4] = [
            ("a fast turn", &[sign::SWING; 12]),
            ("a cut in play", &[sign::CUT_AHEAD, sign::CUT]),
            ("a hitch", &[sign::HITCH]),
            ("into a car and off", &[sign::RIDE]),
        ];
        for (name, signs) in play {
            let v = said(&|i| signs.get(i).copied().unwrap_or(0));
            assert!(v.iter().all(|v| !v.own_way), "{name}");
            // (Only the time of a hitch says nothing, for half a second.)
            assert_eq!(v[0].hold, name != "a hitch", "{name}");
            assert!(v[30..].iter().all(|v| v.hold), "{name}");
        }
    }

    #[test]
    fn aiming_keeps_the_factor_and_the_hold_and_lets_work_rest() {
        for signs in [sign::AIM, sign::LOCK_ON] {
            let v = run(signs, 1, 2)[0];
            assert!(v.may_rest && v.hold && v.generation == Generation::Keep && !v.own_way);
        }
        // A cut lets the hold go on: its time is as good as any. A hitch not.
        assert!(run(sign::CUT, 1, 1)[0].hold);
        let hitch = run(sign::HITCH, 1, 60);
        assert_eq!(
            [hitch[0].hold, hitch[1].hold, hitch[59].hold],
            [false, false, true]
        );
        assert_eq!(
            hitch[1].generation,
            Generation::Keep,
            "a hitch is no reason to switch"
        );
    }

    #[test]
    fn a_verdict_comes_back_as_it_was_and_none_is_the_titles_own_way() {
        for generation in [Generation::Asked, Generation::Keep, Generation::Free] {
            for bits in 0..8u32 {
                let v = Verdict {
                    frame: u32::MAX - bits,
                    signs: 0x1_ffff >> bits,
                    may_rest: bits & 1 != 0,
                    hold: bits & 2 != 0,
                    own_way: bits & 4 != 0,
                    generation,
                };
                assert_eq!(Verdict::unpack(v.pack()), Some(v));
            }
        }
        assert_eq!(Verdict::unpack(0), None);
        let none = now_of(None);
        assert!(!none.may_rest && !none.hold && none.generation == Generation::Asked);
        assert!(none.own_way);
        let quiet = Some(Verdict {
            frame: 1,
            ..Verdict::default()
        });
        assert!(!now_of(quiet).own_way);
        // In the game tick: by its own signs too, and none is the title's own
        // way, whatever is settled.
        assert!(!own_way_with(quiet, Some(sign::AIM)));
        assert!(own_way_with(quiet, Some(sign::PHOTO)));
        assert!(own_way_with(quiet, None) && own_way_with(None, Some(0)));
    }

    /// Whoever settles the frames stops while the guard is open: it is closed
    /// by time, and by the title's presents where these go on.
    #[test]
    fn an_open_verdict_that_nobody_renews_closes() {
        let open = run(0, 0, 1)[0];
        assert!(open.may_rest && !open.own_way);
        let after = |age_us: u64, presents: u32| alive(open.pack(), age_us, presents);
        for (age_us, presents) in [(0, 0), (22_000, 1), (DEAD_US - 1, DEAD_PRESENTS - 1)] {
            assert_eq!(mask_of(after(age_us, presents)), Some(0));
        }
        for (age_us, presents) in [(DEAD_US, 0), (22_000, DEAD_PRESENTS), (u64::MAX, u32::MAX)] {
            let dead = after(age_us, presents);
            assert_eq!(mask_of(dead), None);
            let now = now_of(dead);
            assert!(now.own_way && !now.may_rest && !now.hold);
            assert_eq!(now.generation, Generation::Asked);
        }
        assert_eq!(alive(0, 0, 0), None, "nothing settled yet");
    }

    #[test]
    fn a_game_tick_that_stays_out_closes_and_one_that_is_late_does_not() {
        let mut watch = TickWatch::default();
        assert!(!watch.step(0, 0), "none ever");
        let mut ticks = 1;
        // In step; two frames to a tick and none to the next; two ticks to one.
        for ahead in [1, 1, 0, 2, 0, 1, 1, 2] {
            ticks += ahead;
            assert!(watch.step(ticks, FRAME_US), "at {ticks}");
        }
        // It stops: the third frame without one is closed, and so is all behind.
        let said: Vec<bool> = (0..6).map(|_| watch.step(ticks, FRAME_US)).collect();
        assert_eq!(said, [true, true, false, false, false, false]);
        assert!(watch.step(ticks + 1, FRAME_US), "it goes on");
        assert!(!watch.step(ticks + 2, DEAD_US), "new, but long ago");
    }

    /// A sign of one tick is never lost, however many come between two frames.
    #[test]
    fn a_frame_takes_the_signs_of_all_ticks_since_the_last() {
        assert_eq!(signs_of_ticks(sign::MENU, 0, true), sign::MENU);
        assert_eq!(
            signs_of_ticks(0, sign::PHOTO, true),
            sign::PHOTO,
            "no new tick"
        );
        assert_eq!(signs_of_ticks(0, 0, true), 0);
        assert_eq!(signs_of_ticks(0, 0, false) & OWN_WAY, sign::UNKNOWN);
    }

    /// The statics end to end: the one test that goes by them, as every other
    /// takes its state with it.
    #[test]
    fn a_quiet_tick_and_a_frame_open_the_guard_and_a_sign_closes_it() {
        let begins = |ticks: &[u32]| {
            for signs in ticks {
                note_tick(*signs);
            }
            assert_eq!(ticked(), !ticks.is_empty());
            let verdict = frame_begins(0, [None; 2]);
            assert!(!ticked());
            verdict
        };
        assert!(begins(&[]).signs & sign::UNKNOWN != 0, "no tick yet");
        // (Other tests may leave a sign for the next frame: half a second.)
        assert_eq!(begins(&[0]).signs & (sign::UNKNOWN | sign::MENU), 0);
        let menu = begins(&[sign::MENU, 0]);
        assert!(menu.signs & sign::MENU != 0 && !menu.may_rest && menu.own_way);
        assert!(mask().is_none_or(|m| m != 0));
        for _ in 0..LATE_FRAMES - 1 {
            assert_eq!(begins(&[]).signs & sign::UNKNOWN, 0);
        }
        assert!(begins(&[]).signs & sign::UNKNOWN != 0);
    }

    /// What `crate::moment::guard` gives out: closed by a sign, closed behind
    /// it, open, and `None` without a feed.
    #[test]
    fn the_mask_is_nothing_only_when_work_may_rest() {
        assert_eq!(mask_of(None), None);
        for signs in all_signs() {
            for trip in [1usize, 3] {
                for (i, v) in run(signs, trip, 60).into_iter().enumerate() {
                    let mask = mask_of(Verdict::unpack(v.pack())).unwrap();
                    assert_eq!(mask == 0, v.may_rest, "{} {i}", sign::text(signs));
                    let now = if i < trip { signs & TRIPS } else { 0 };
                    assert!(mask == now || (now == 0 && mask == sign::HELD));
                }
            }
        }
    }

    #[test]
    fn a_cut_is_no_walk_no_drive_and_no_turn() {
        let at = camera([1_000.0, -2_000.0, 30.0], 40.0, 50.0);
        let to = |place: [f32; 3], degrees: f32, fov: f32, seconds: f32| {
            sign_of_way(way(&at, &camera(place, degrees, fov)).unwrap(), seconds)
        };
        let here = [1_000.0, -2_000.0, 30.0];
        assert_eq!(to(here, 40.0, 50.0, 0.022), 0);
        // 250 km/h and a turn of 300 degrees a second.
        assert_eq!(to([1_001.5, -2_000.0, 30.0], 46.6, 51.0, 0.022), 0);
        // The same drive in a frame of 50 ms.
        assert_eq!(to([1_003.5, -2_000.0, 30.0], 50.0, 50.0, 0.050), 0);
        assert_eq!(to([1_003.5, -2_000.0, 30.0], 40.0, 50.0, 0.022), sign::CUT);
        assert_eq!(to(here, 60.0, 50.0, 0.022), sign::SWING);
        assert_eq!(to(here, 130.0, 50.0, 0.022), sign::CUT);
        assert_eq!(to(here, 40.0, 30.0, 0.022), sign::CUT);
        // A record that was never written is no camera.
        let empty = Camera {
            matrix: [[0.0; 4]; 4],
            ..at
        };
        assert_eq!(way(&at, &empty), None);
        assert_eq!(way(&empty, &at), None);
        assert!((way(&at, &camera(here, 41.0, 50.0)).unwrap().degrees - 1.0).abs() < 0.01);
    }

    /// Whichever of the two records the frame draws with, the cut is seen as
    /// it begins, or a frame before.
    #[test]
    fn a_cut_in_either_record_is_seen_in_time() {
        let before = camera([0.0; 3], 0.0, 50.0);
        let behind = camera([40.0, 0.0, 0.0], 90.0, 50.0);
        let signs = |last: Camera, now: [Option<Camera>; 2]| {
            signs_between(Some(FRAME_US), Some(&last), &now).0
        };
        assert_eq!(signs(before, [Some(before), Some(before)]), 0);
        assert_eq!(signs(before, [Some(before), Some(behind)]), sign::CUT_AHEAD);
        assert_eq!(
            signs(before, [Some(behind), Some(before)]),
            sign::CUT | sign::CUT_AHEAD
        );
        assert_eq!(signs(before, [Some(behind), Some(behind)]), sign::CUT);
        assert_eq!(signs(before, [None, None]), 0);
        assert_eq!(signs(before, [Some(before), None]), 0);
        assert_eq!(
            signs_between(None, None, &[Some(before), None]).0,
            0,
            "the first frame"
        );
    }

    #[test]
    fn a_long_frame_is_a_hitch_and_a_longer_one_a_load() {
        let of = |ms: u64| signs_between(Some(ms * 1_000), None, &[None, None]).0;
        assert_eq!(of(45), 0);
        assert_eq!(of(60), sign::HITCH);
        assert_eq!(of(300), sign::HITCH | sign::LOADING);
    }

    #[test]
    fn the_probe_tells_the_two_records_apart() {
        let (a, b) = (
            camera([0.0; 3], 0.0, 50.0),
            camera([0.1, 0.0, 0.0], 0.0, 50.0),
        );
        assert_eq!(which(&a, &[Some(a), Some(b)]), Some(0));
        assert_eq!(which(&b, &[Some(a), Some(b)]), Some(1));
        assert_eq!(which(&a, &[Some(a), Some(a)]), None);
        assert_eq!(which(&a, &[Some(b), None]), Some(2));
    }

    #[test]
    fn each_sign_has_a_name() {
        assert_eq!(sign::HELD, 1 << (sign::NAMES.len() - 1));
        assert_eq!(sign::text(sign::PHOTO | sign::CUT), "photo mode, cut");
        assert_eq!(sign::text(0), "none");
    }
}
