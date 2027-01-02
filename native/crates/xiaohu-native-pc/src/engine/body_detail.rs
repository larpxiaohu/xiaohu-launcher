//! People a few steps away are moved with fewer joints and drawn with a simpler look (`XIAOHU_NATIVE_BODY_DETAIL=1`; off by itself, for nobody has run it).
//!
//! **What the engine does.** Each person has one of five levels for the joints (some 820, 290, 200 or 75 of them) and one for the look. It comes from the
//! distance, by four steps, and from a count: only so many people may have each level, nearest first. One function (`+0x2BC2DC0`) loads the steps and the
//! counts, at the start and between play and a cutscene. (Which of a crowd's dispatches, skinning, strands of hair, nets for faces, go by them: a run has to say.)
//!
//! **What this does.** Behind that function both are multiplied by a share, `XIAOHU_NATIVE_BODY_DETAIL_SHARE` (percent, 40 to 99; 60). No step comes nearer
//! than [`NEAREST_M`], and cutscenes keep the engine's own. It can take turns ([`super::parts`]). From our other engine (`apps/xiaohu/src/body_detail.rs`).
//!
//! **By the screen** (`XIAOHU_NATIVE_BODY_BY_SCREEN=1`; off, for nobody has run it). The engine's steps are the same metres for every screen, and a console's
//! picture is made for 2160 lines. On 1440 somebody has at 10.7 m the height in lines that they have there at 16. So here each distance is multiplied by the
//! screen's lines divided by [`CONSOLE_LINES`]: nobody changes while they are higher on the screen, in lines, than where the engine itself changes them on a
//! console. How many may have each level stays the engine's own, and with 2160 lines or more nothing is changed.
//!
//! **In a crowd** (`XIAOHU_NATIVE_BODY_CROWD=1`; off, for nobody has run it). Only the numbers, and only where there are many people: behind the nearest ones,
//! whose number with the best level stays the engine's own, no more than [`CROWD`] people have the second, third and fourth level, for joints and for looks. Who
//! is over that gets the next one, the farthest first, as the engine does with its own numbers; where it has fewer, or few people are about, nothing changes.
//! (Lists of frames in the city: of 283 to 306 draws of people 45 to 54 % touched no pixel, and all together had 12 to 24 triangles for each pixel
//! of theirs.) Three numbers of one's own: `XIAOHU_NATIVE_BODY_CROWD=24,32,48`.
//!
//! **In a crowd** (`XIAOHU_NATIVE_CROWD_BODIES=1`; off, for nobody has run it). Where many people stand together a frame has twice the dispatches of a street
//! and more (1,900 to 2,800 there; 5,700 to 7,000 in our logs and players'), and what people cost grows with them: skinning, their draws, their structures for
//! rays. So while a frame has [`MANY`] or more ([`frame`]), distances and numbers go down to the share above, by a quarter of the way in half a second, and come
//! back by one in two seconds once there are a quarter fewer. A street with few people stays as the engine has it. Seen: people a few steps away in a crowd.
//!
//! **To find out which of it is worth something**, each third is a part of its own too, with the share above: `XIAOHU_NATIVE_BODY_JOINTS` (the distances for
//! joints), `XIAOHU_NATIVE_BODY_LOOKS` (those for looks) and `XIAOHU_NATIVE_BODY_COUNTS` (how many people).
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Mutex, OnceLock, PoisonError};

use super::parts::{BODY_AT_SPEED, BODY_BY_SCREEN, BODY_COUNTS, BODY_CROWD, BODY_DETAIL, BODY_JOINTS, BODY_LOOKS, CROWD_BODIES, Part};

/// The function: `push rsi; sub rsp, 20h; mov edx, [MODE]; ...`. The first two instructions are what the detour moves.
const LOAD: (usize, &str) = (0x2BC_2DC0, "564883EC20 8B1505EF6806 8A0DFBEE6806 E8EA5CCE02");
const LOAD_ENTRY: usize = 5;
/// In it, twelve times: `mov eax, [rsi + n]; mov [a count], eax`.
const COUNTS: (usize, &str) = (
    0x2BC_2DE9,
    "8B462089059EEE6806 8B4624890599EE6806 8B4628890594EE6806 8B462C89058FEE6806 8B463089058AEE6806 8B4634890599EE6806 \
     8B463889057CEE6806 8B463C890577EE6806 8B4640890572EE6806 8B464489056DEE6806 8B4648890568EE6806 8B464C890567EE6806",
);
/// It calls these two: the steps, as parts of [`METRES`], for joints and for looks.
const JOINTS_SET: (usize, &str) = (
    0x5EC_3ED0,
    "C5FA1001 C4E2791815AF6F2900 C5FA5E05AFDC3803 C5FA1105F7DC3803 C5FA104104 C5FA5E059EDC3803 C5FA1105E6DC3803 C5FA104108 C5FA5E058DDC3803 \
     C5FA1105D5DC3803 C5FA10490C C5FB10057CDC3803 C5F014CA C5F05EC0 C5F81305BCDC3803",
);
const LOOKS_SET: (usize, &str) = (
    0x5EC_3FF0,
    "C5FA104110 C5FA5E0597DB3803 C5FA11052FDC3803 C5FA104114 C5FA5E0586DB3803 C5FA11051EDC3803 C5FA104118 C5FA5E0575DB3803 C5FA11050DDC3803 \
     C5FA10491C C5FB100564DB3803 C4E3710C0DDA242A000E C5F05EC0 C5F81305EEDB3803 C3",
);
const COUNTS_READ: (usize, &str) = (0x10E_4E18, "C5F96F0570CE1608");
/// `fn() -> bool`, once a frame: whether they are to be loaded again. Nobody in the engine asks for it; for turns we do. `mov al, [x]; mov byte [x], 0; ret`.
const AGAIN: (usize, &str) = (0x31B_7F00, "8A05C69D0906 C605BF9D090600 C3");
const AGAIN_ENTRY: usize = 6;
const SITES: [(usize, &str); 6] = [LOAD, COUNTS, JOINTS_SET, LOOKS_SET, COUNTS_READ, AGAIN];

/// Metres (`f32`) the steps are parts of; the four steps of each kind; how many (`i32`, below nought: all) may have the levels 0 to 3, and any of them.
const METRES: usize = 0x925_1B94;
const JOINT_STEPS: usize = 0x925_1BE4;
const LOOK_STEPS: usize = 0x925_1C34;
const JOINT_COUNTS: usize = 0x925_1C90;
const JOINTS_ALL: usize = 0x925_1CB8;
const LOOK_COUNTS: usize = 0x925_1CA4;
const LOOKS_ALL: usize = 0x925_1CBC;
/// 0 and 1 are play, the others cutscenes and the like.
const MODE: usize = 0x925_1CD0;
/// No step comes nearer than this, if the engine's own does not: who is spoken to stays whole.
const NEAREST_M: f32 = 6.0;
/// The lines of the screen a console's picture is made for, and the least share a small screen comes to.
const CONSOLE_LINES: f32 = 2160.0;
const LEAST_BY_SCREEN: f32 = 0.4;
/// In a crowd: at most so many people with the second, third and fourth level.
const CROWD: [i32; 3] = [24, 32, 48];
/// The engine's people: a pointer to a pool that is made once; in it (`u32`) how many places there are, and how many are taken.
const PEOPLE: usize = 0xABB_6918;
/// So often the screen's lines are asked for, and with turns the log is told how many people there are (frames).
const ASK_EVERY: u32 = 64;
const TELL_EVERY: u32 = 1800;

/// Dispatches of a frame with a crowd. (`XIAOHU_NATIVE_CROWD_BODIES_FROM=<1000 to 50000>` for another number: to measure it in a street.)
const MANY: u64 = 3500;
/// The share is reached in so many steps: each has the engine load its numbers once, and only some of the people change with it.
const STEPS: u32 = 4;
/// So many frames more with a crowd than without take the next step, and so many calm ones take one back.
const FULL: u32 = 30;
const CALM: u32 = 120;
/// Camera horizontal speed range (m/s) over which [`BODY_AT_SPEED`] ramps from full detail (level 0) to `share` (level [`STEPS`]).
const SPEED_LOW: f32 = 10.0;
const SPEED_HIGH: f32 = 22.0;
/// Hysteresis (m/s) when stepping back down so minor speed dips do not trigger repeated table reloads.
const SPEED_HYST: f32 = 1.5;

static BASE: AtomicUsize = AtomicUsize::new(0);
static LOAD_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static AGAIN_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static SHARE: AtomicU32 = AtomicU32::new(0);
/// What the screen's lines come to (a float; nought: all of the engine's own).
static BY_SCREEN: AtomicU32 = AtomicU32::new(0);
/// The three numbers for a crowd; written once, before the detour stands.
static MOST: OnceLock<[i32; 3]> = OnceLock::new();
/// How many of [`STEPS`] the crowd has come to.
static LEVEL: AtomicU32 = AtomicU32::new(0);
/// How many of [`STEPS`] [`BODY_AT_SPEED`] has come to, smoothed speed in tenths of m/s, and frame counters for the log.
static SPEED_LEVEL: AtomicU32 = AtomicU32::new(0);
static SPEED_MPS_X10: AtomicU32 = AtomicU32::new(0);
static SPEED_FRAMES: AtomicU64 = AtomicU64::new(0);
static SPEED_ACTIVE: AtomicU64 = AtomicU64::new(0);
/// What was asked for when the engine loaded them last (none: it has not yet).
static LAST: Mutex<Option<Less>> = Mutex::new(None);
static TOLD: AtomicU32 = AtomicU32::new(0);
static FRAMES: AtomicU32 = AtomicU32::new(0);

/// What is made smaller, each by its share, and the most people a crowd may have with the levels behind the best (none: it stays the engine's own).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Less {
    joints: Option<f32>,
    looks: Option<f32>,
    counts: Option<f32>,
    crowd: Option<[i32; 3]>,
}

impl Less {
    /// `all`: the three with the share; `thirds`: each of them alone; `screen`: what the screen's lines come to, for the distances; `crowd`: what a crowd
    /// takes all three to. The smaller one counts.
    fn of(all: bool, thirds: [bool; 3], share: f32, screen: Option<f32>, crowd: Option<f32>) -> Less {
        let one = |third: bool, screen: Option<f32>| (all || third).then_some(share).into_iter().chain(screen).chain(crowd).reduce(f32::min);
        Less { joints: one(thirds[0], screen), looks: one(thirds[1], screen), counts: one(thirds[2], None), crowd: None }
    }

    /// What is asked for just now.
    fn now() -> Less {
        let on = |part: &Part| part.is_in_place() && part.works();
        let screen = Some(f32::from_bits(BY_SCREEN.load(Relaxed))).filter(|&s| s > 0.0 && on(&BODY_BY_SCREEN));
        let share = f32::from_bits(SHARE.load(Relaxed));
        let crowd = in_a_crowd(LEVEL.load(Relaxed), share).filter(|_| on(&CROWD_BODIES));
        let at_speed = in_a_crowd(SPEED_LEVEL.load(Relaxed), share).filter(|_| on(&BODY_AT_SPEED));
        let dynamic = match (crowd, at_speed) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let less = Less::of(on(&BODY_DETAIL), [on(&BODY_JOINTS), on(&BODY_LOOKS), on(&BODY_COUNTS)], share, screen, dynamic);
        Less { crowd: MOST.get().copied().filter(|_| on(&BODY_CROWD)), ..less }
    }

    fn says(&self) -> String {
        let of = |share: Option<f32>| share.map_or("as they are".to_owned(), |s| format!("{:.0} %", s * 100.0));
        let crowd = self.crowd.map_or(String::new(), |most| format!(", at most {most:?} people with the levels behind the best"));
        format!("distances for joints {}, for looks {}, numbers {}{crowd}", of(self.joints), of(self.looks), of(self.counts))
    }
}

/// The share `level` of [`STEPS`] steps on the way to `share` (none: nothing is taken off).
fn in_a_crowd(level: u32, share: f32) -> Option<f32> {
    (level > 0).then(|| 1.0 - (1.0 - share) * level.min(STEPS) as f32 / STEPS as f32)
}

/// Whether there is a crowd, by the frames' dispatches.
struct Crowd {
    level: u32,
    full: u32,
    calm: u32,
}

impl Crowd {
    const fn new() -> Crowd {
        Crowd { level: 0, full: 0, calm: 0 }
    }

    /// A frame of `dispatches` is over, and `many` are a crowd's. (What simpler people save themselves must not end it: hence the quarter.)
    fn frame(&mut self, dispatches: u64, many: u64) {
        if dispatches >= many {
            (self.full, self.calm) = (self.full + 1, 0);
            if self.full >= FULL {
                (self.level, self.full) = ((self.level + 1).min(STEPS), 0);
            }
        } else {
            self.full = self.full.saturating_sub(1);
            if dispatches < many - many / 4 {
                self.calm += 1;
                if self.calm >= CALM {
                    (self.level, self.calm) = (self.level.saturating_sub(1), 0);
                }
            }
        }
    }
}

fn many(said: Option<&str>) -> u64 {
    said.and_then(|s| s.trim().parse().ok()).filter(|n| (1000..=50_000).contains(n)).unwrap_or(MANY)
}

/// Quantizes horizontal camera speed (`mps`) into `0..=STEPS` with downward hysteresis [`SPEED_HYST`].
fn speed_level(mps: f32, cur: u32) -> u32 {
    if !mps.is_finite() || mps <= 0.0 {
        return 0;
    }
    let up = |k: u32| SPEED_LOW + (SPEED_HIGH - SPEED_LOW) * (k - 1) as f32 / (STEPS - 1) as f32;
    let mut level = cur.min(STEPS);
    while level < STEPS && mps >= up(level + 1) {
        level += 1;
    }
    while level > 0 && mps < up(level) - SPEED_HYST {
        level -= 1;
    }
    level
}

/// A frame is over; `all`: the dispatches since the start. (One thread says so. Held off for its turn it goes on counting.)
pub(crate) fn frame(all: u64) {
    static SEEN: Mutex<(Crowd, u64, u32)> = Mutex::new((Crowd::new(), 0, 0));
    static FROM: OnceLock<u64> = OnceLock::new();
    let cutscene = crate::script_watch::cutscene_plays();
    if CROWD_BODIES.is_in_place() {
        let from = *FROM.get_or_init(|| many(std::env::var("XIAOHU_NATIVE_CROWD_BODIES_FROM").ok().as_deref()));
        let mut seen = SEEN.lock().unwrap_or_else(PoisonError::into_inner);
        let (crowd, before, times) = &mut *seen;
        let of_it = all.saturating_sub(std::mem::replace(before, all));
        let was = crowd.level;
        // (The first one has all since the start.)
        if of_it == all || cutscene {
            *crowd = Crowd::new();
        } else {
            crowd.frame(of_it, from);
        }
        LEVEL.store(crowd.level, Relaxed);
        if crowd.level == STEPS && was < STEPS {
            *times += 1;
            if times.is_power_of_two() {
                // SAFETY: the program is mapped there since the part was put in place.
                let there = unsafe { people(BASE.load(Acquire)) }.map_or("?".to_owned(), |n| n.to_string());
                tracing::info!("body detail: {of_it} dispatches a frame are a crowd (from {from} on), with {there} people in the world; {times} times so far");
            }
        }
    }
    if BODY_AT_SPEED.is_in_place() {
        let reset = cutscene || super::is_looked_at_closely() || super::is_aiming();
        let mps = if reset { 0.0 } else { crate::render::samplers::camera_speed_mps() };
        let level = if reset { 0 } else { speed_level(mps, SPEED_LEVEL.load(Relaxed)) };
        SPEED_LEVEL.store(level, Relaxed);
        SPEED_MPS_X10.store((mps * 10.0).round().clamp(0.0, 9999.0) as u32, Relaxed);
        SPEED_FRAMES.fetch_add(1, Relaxed);
        if level > 0 && BODY_AT_SPEED.works() {
            SPEED_ACTIVE.fetch_add(1, Relaxed);
        }
    }
}

/// For the log: how often [`BODY_AT_SPEED`] lowered distant pedestrian joint and look detail while moving fast.
pub(crate) fn speed_line() -> Option<String> {
    if !BODY_AT_SPEED.is_in_place() {
        return None;
    }
    let frames = SPEED_FRAMES.swap(0, Relaxed);
    let active = SPEED_ACTIVE.swap(0, Relaxed);
    let level = SPEED_LEVEL.load(Relaxed);
    let mps = SPEED_MPS_X10.load(Relaxed) as f32 / 10.0;
    let current = in_a_crowd(level, f32::from_bits(SHARE.load(Relaxed))).unwrap_or(1.0);
    Some(format!(
        "body detail at speed: active in {active} of {frames} frames (step {level}/{STEPS}, speed {mps:.1} m/s, share {:.0} %, <{NEAREST_M:.0} m kept; XIAOHU_NATIVE_BODY_AT_SPEED=0: not)",
        current * 100.0
    ))
}

/// The part of the engine's distances at which somebody is as many of so many lines high as on a console (none: all of it).
fn by_screen(lines: Option<u32>) -> Option<f32> {
    lines.filter(|&n| n > 0).map(|n| n as f32 / CONSOLE_LINES).filter(|&s| s < 1.0).map(|s| s.max(LEAST_BY_SCREEN))
}

fn ask_screen() {
    let lines = crate::settings::output().map(|(_, lines)| lines);
    BY_SCREEN.store(by_screen(lines).unwrap_or(0.0).to_bits(), Relaxed);
}

fn bytes(hex: &str) -> Vec<u8> {
    let digits: Vec<u8> = hex.chars().filter_map(|c| c.to_digit(16)).map(|d| d as u8).collect();
    digits.chunks(2).map(|d| d[0] << 4 | d[1]).collect()
}

fn share(asked: Option<&str>) -> f32 {
    let percent = asked.and_then(|text| text.trim().trim_end_matches('%').parse::<f32>().ok()).filter(|p| p.is_finite());
    percent.unwrap_or(60.0).clamp(40.0, 99.0) / 100.0
}

fn nearer(step: f32, metres: f32, share: f32) -> f32 {
    if step.is_finite() && step > 0.0 && metres.is_finite() && metres > 0.0 { (step * share).max(step.min(NEAREST_M / metres)) } else { step }
}

/// A count of the engine's made smaller: never none where there was one, and all stays all.
fn fewer(count: i32, share: f32) -> i32 {
    if count <= 1 { count } else { ((count as f32 * share).ceil() as i32).clamp(1, count) }
}

/// The three numbers for a crowd: the player's own, if they are three from 1 on, else [`CROWD`].
fn most(asked: Option<&str>) -> [i32; 3] {
    let own: Option<Vec<i32>> = asked.and_then(|text| text.split(',').map(|n| n.trim().parse::<i32>().ok().filter(|n| (1..=10_000).contains(n))).collect());
    own.and_then(|own| own.try_into().ok()).unwrap_or(CROWD)
}

/// The engine's count for `level` (0 to 3) in a crowd. The best level's stays (the engine makes room for that many, and the nearest keep what they have); below
/// nought are all; and a level the engine gives to nobody stays nobody's.
fn in_crowd(count: i32, level: usize, most: [i32; 3]) -> i32 {
    match level.checked_sub(1).and_then(|i| most.get(i)) {
        Some(&most) if count < 0 || count > most => most,
        _ => count,
    }
}

/// What the engine's function has just written is made smaller, each where it has a share. Answers what the engine's own is.
///
/// # Safety
/// The places above lie at `base` and can be written; this is the engine's thread that has just loaded them.
unsafe fn lower(base: usize, less: Less) -> String {
    // SAFETY: by contract.
    let place = |at: usize| unsafe { &*(base.wrapping_add(at) as *const AtomicU32) };
    let kind = |share: Option<f32>, steps: usize, counts: usize, all: usize| {
        let metres: [f32; 4] = std::array::from_fn(|i| {
            let [unit, step] = [METRES, steps].map(|at| f32::from_bits(place(at + 4 * i).load(Relaxed)));
            if let Some(share) = share {
                place(steps + 4 * i).store(nearer(step, unit, share).to_bits(), Relaxed);
            }
            unit * step
        });
        let many: [i32; 5] = std::array::from_fn(|level| {
            let at = if level < 4 { counts + 4 * level } else { all };
            let own = place(at).load(Relaxed) as i32;
            let shared = less.counts.map_or(own, |share| fewer(own, share));
            // (The last one, for all together, is no level: a crowd leaves it alone.)
            let new = less.crowd.map_or(shared, |most| in_crowd(shared, level, most));
            if new != own {
                place(at).store(new as u32, Relaxed);
            }
            own
        });
        format!("steps at {metres:.1?} m, {many:?} people (the last: together)")
    };
    let joints = kind(less.joints, JOINT_STEPS, JOINT_COUNTS, JOINTS_ALL);
    format!("joints {joints}; looks {}", kind(less.looks, LOOK_STEPS, LOOK_COUNTS, LOOKS_ALL))
}

/// In place of the engine's function: that, then ours.
extern "system" fn load() {
    // SAFETY: the function as it was; it takes nothing and answers nothing.
    let engines = unsafe { std::mem::transmute::<usize, extern "system" fn()>(LOAD_ORIGINAL.load(Acquire)) };
    engines();
    let base = BASE.load(Acquire);
    // SAFETY (both): the engine's data, on its own thread, behind its function.
    let mode = unsafe { ((base + MODE) as *const i32).read_volatile() };
    let asked = Less::now();
    *LAST.lock().unwrap_or_else(PoisonError::into_inner) = Some(asked);
    let less = if matches!(mode, 0 | 1) { asked } else { Less::default() };
    let own = unsafe { lower(base, less) };
    let bit = 1u32 << (mode & 31);
    if TOLD.fetch_or(bit, Relaxed) & bit == 0 {
        tracing::info!("body detail: in the engine's mode {mode}: {}; its own there: {own}", less.says());
    }
}

/// How many people the engine has just now, near and far (none: that cannot be read).
///
/// # Safety
/// The program is mapped at `base`, and runs.
unsafe fn people(base: usize) -> Option<u32> {
    // SAFETY: a pointer of the engine's data; it makes the pool once and keeps it.
    let pool = unsafe { (base.wrapping_add(PEOPLE) as *const usize).read_volatile() };
    if !(0x1_0000..0x8000_0000_0000).contains(&pool) || pool & 7 != 0 {
        return None;
    }
    // SAFETY: the head of the pool, as above.
    let [places, taken] = [0xC, 0x10].map(|at| unsafe { ((pool + at) as *const u32).read_volatile() });
    (places <= 0x4000 && taken <= places).then_some(taken)
}

/// In place of the engine's question, for turns and for the screen: yes also when something else is asked for than was when it loaded them last.
extern "system" fn again() -> u8 {
    // SAFETY: the function as it was; it takes nothing and answers a byte.
    let engines = unsafe { std::mem::transmute::<usize, extern "system" fn() -> u8>(AGAIN_ORIGINAL.load(Acquire)) };
    let own = engines();
    let frame = FRAMES.fetch_add(1, Relaxed);
    if frame.is_multiple_of(ASK_EVERY) && BODY_BY_SCREEN.is_in_place() {
        ask_screen();
    }
    if frame % TELL_EVERY == TELL_EVERY - 1 && (CROWD_BODIES.is_in_place() || BODY_AT_SPEED.is_in_place() || ALL.iter().any(|(part, _)| part.turns())) {
        // SAFETY: the program is mapped there, and this is a thread of its own.
        if let Some(people) = unsafe { people(BASE.load(Acquire)) } {
            tracing::info!("body detail: {people} people in the world");
        }
    }
    let last = *LAST.lock().unwrap_or_else(PoisonError::into_inner);
    own | u8::from(last.is_some_and(|last| last != Less::now()))
}

/// Those that ask for less, and what each says when it is in place.
static ALL: [(&Part, &str); 8] = [
    (&BODY_DETAIL, "people a few steps away have fewer joints and a simpler look, and fewer have the best ones"),
    (&BODY_BY_SCREEN, "people change to fewer joints and a simpler look where they are as many lines high as on a console"),
    (&BODY_JOINTS, "people have fewer joints from a shorter distance on"),
    (&BODY_LOOKS, "people have a simpler look from a shorter distance on"),
    (&BODY_COUNTS, "fewer people at once have the best joints and looks"),
    (&BODY_CROWD, "in a crowd only so many people behind the nearest have more than the simplest joints and look"),
    (&CROWD_BODIES, "in a crowd people a few steps away have fewer joints and a simpler look, and fewer have the best ones"),
    (&BODY_AT_SPEED, "while moving fast people beyond 6 m have fewer joints and a simpler look, and fewer have the best ones"),
];

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) {
    let wanted: Vec<_> = ALL.iter().filter(|(part, _)| part.wanted()).collect();
    if wanted.is_empty() {
        return;
    }
    let not = |why: &str| wanted.iter().for_each(|(part, _)| part.is_not(why));
    // SAFETY: mapped code of the program.
    let is = |at: usize, code: &[u8]| unsafe { std::slice::from_raw_parts((base + at) as *const u8, code.len()) == code };
    if let Some((at, _)) = SITES.iter().find(|(at, hex)| !is(*at, &bytes(hex))) {
        return not(&format!("the program is another at +{at:#x}"));
    }
    let share = share(std::env::var("XIAOHU_NATIVE_BODY_DETAIL_SHARE").ok().as_deref());
    BASE.store(base, Release);
    SHARE.store(share.to_bits(), Release);
    MOST.get_or_init(|| most(std::env::var("XIAOHU_NATIVE_BODY_CROWD").ok().as_deref()));
    let has = |one: &Part| wanted.iter().any(|(part, _)| std::ptr::eq(*part, one));
    let (screen, crowd, at_speed) = (has(&BODY_BY_SCREEN), has(&CROWD_BODIES), has(&BODY_AT_SPEED));
    if screen {
        ask_screen();
    }
    let (load_code, again_code) = (bytes(LOAD.1), bytes(AGAIN.1));
    // SAFETY: two whole instructions without a displacement, just compared; `load` has the function's signature.
    let placed = unsafe { xiaohu_native_loader::detour(base + LOAD.0, &load_code[..LOAD_ENTRY], &[], load as *const () as usize, &LOAD_ORIGINAL) };
    if let Err(e) = placed {
        return not(&e.to_string());
    }
    wanted.iter().for_each(|(part, what)| part.is_there(what));
    tracing::info!("body detail: asked for: {}", Less::now().says());
    if screen || crowd || at_speed || wanted.iter().any(|(part, _)| part.turns()) {
        // SAFETY: a whole instruction, just compared, that no branch goes to, with its displacement at 2; `again` has the function's signature.
        let placed = unsafe { xiaohu_native_loader::detour(base + AGAIN.0, &again_code[..AGAIN_ENTRY], &[2], again as *const () as usize, &AGAIN_ORIGINAL) };
        if let Err(e) = placed {
            tracing::warn!("body detail: it cannot take turns, what \"parts:\" says of it is nothing, and another size of the picture, or a crowd, counts from the next cutscene on: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_code_compared_names_the_places() {
        // (`behind`: what of the instruction comes after its displacement.)
        let named = |(at, hex): (usize, &str), field: usize, behind: usize| {
            let rel = i32::from_le_bytes(bytes(hex)[field..field + 4].try_into().unwrap());
            (at + field + 4 + behind).wrapping_add_signed(rel as isize)
        };
        let counts: Vec<usize> = (0..12).map(|i| named(COUNTS, 9 * i + 5, 0)).collect();
        for i in 0..4 {
            assert_eq!((counts[i], counts[6 + i]), (JOINT_COUNTS + 4 * i, LOOK_COUNTS + 4 * i));
        }
        assert_eq!((counts[5], counts[11], named(COUNTS_READ, 4, 0)), (JOINTS_ALL, LOOKS_ALL, JOINT_COUNTS));
        assert_eq!((named(JOINTS_SET, 17, 0), named(JOINTS_SET, 25, 0)), (METRES, JOINT_STEPS));
        assert_eq!((named(LOOKS_SET, 9, 0), named(LOOKS_SET, 17, 0)), (METRES, LOOK_STEPS));
        assert_eq!((named(LOAD, 7, 0), named(AGAIN, 2, 0)), (MODE, named(AGAIN, 8, 1)));
    }

    #[test]
    fn what_the_engine_wrote_is_made_smaller_and_only_with_a_share() {
        let places = [const { AtomicU32::new(0) }; 80];
        let base = (places.as_ptr() as usize).wrapping_sub(METRES);
        let at = |rva: usize| &places[(rva - METRES) / 4];
        for i in 0..4 {
            at(METRES + 4 * i).store([10f32, 20.0, 60.0, 60.0][i].to_bits(), Relaxed);
            at(JOINT_STEPS + 4 * i).store([1.6f32, 1.85, 1.0, 1.5][i].to_bits(), Relaxed);
            at(JOINT_COUNTS + 4 * i).store([12i32, 20, 1, -1][i] as u32, Relaxed);
        }
        let now = || [0, 1, 2, 3].map(|i| (f32::from_bits(at(JOINT_STEPS + 4 * i).load(Relaxed)), at(JOINT_COUNTS + 4 * i).load(Relaxed) as i32));
        // SAFETY: all places lie in the array.
        assert!(unsafe { lower(base, Less::default()) }.starts_with("joints steps at [16.0, 37.0, 60.0, 90.0] m, [12, 20, 1, -1, 0] people"));
        assert_eq!(now()[0], (1.6, 12));
        // Only the distances for joints, then only the numbers.
        unsafe { lower(base, Less { joints: Some(0.5), ..Less::default() }) };
        assert_eq!(now(), [(0.8, 12), (0.925, 20), (0.5, 1), (0.75, -1)]);
        unsafe { lower(base, Less { counts: Some(0.5), ..Less::default() }) };
        assert_eq!(now(), [(0.8, 6), (0.925, 10), (0.5, 1), (0.75, -1)]);
        // Six metres stay, and a share has its bounds.
        assert_eq!([nearer(0.8, 10.0, 0.5), nearer(0.5, 10.0, 0.5), nearer(0.0, 10.0, 0.5)], [0.6, 0.5, 0.0]);
        assert_eq!([None, Some(" 75% "), Some("5"), Some("400"), Some("x")].map(share), [0.6, 0.75, 0.4, 0.99, 0.6]);
    }

    #[test]
    fn a_crowd_has_its_most_and_few_people_stay_as_they_are() {
        let all = |counts: [i32; 4]| std::array::from_fn::<i32, 4, _>(|level| in_crowd(counts[level], level, CROWD));
        // More than ours, or all: ours. Fewer, or none: the engine's. The best level: always the engine's.
        assert_eq!(all([40, 60, -1, 49]), [40, 24, 32, 48]);
        assert_eq!(all([-1, 20, 0, 48]), [-1, 20, 0, 48]);
        // In the engine's places: the distances stay, and so does the number of all together.
        let places = [const { AtomicU32::new(0) }; 80];
        let base = (places.as_ptr() as usize).wrapping_sub(METRES);
        let at = |rva: usize| &places[(rva - METRES) / 4];
        let set = || {
            for (i, n) in [12i32, 60, -1, -1].into_iter().enumerate() {
                at(JOINT_COUNTS + 4 * i).store(n as u32, Relaxed);
                at(LOOK_COUNTS + 4 * i).store(n as u32, Relaxed);
                at(JOINT_STEPS + 4 * i).store(1.5f32.to_bits(), Relaxed);
            }
            for all in [JOINTS_ALL, LOOKS_ALL] {
                at(all).store(-1i32 as u32, Relaxed);
            }
        };
        let of = |counts: usize| [0, 1, 2, 3].map(|i| at(counts + 4 * i).load(Relaxed) as i32);
        set();
        // SAFETY: all places lie in the array.
        unsafe { lower(base, Less { crowd: Some(CROWD), ..Less::default() }) };
        assert_eq!((of(JOINT_COUNTS), of(LOOK_COUNTS)), ([12, 24, 32, 48], [12, 24, 32, 48]));
        assert_eq!([JOINTS_ALL, LOOKS_ALL].map(|all| at(all).load(Relaxed) as i32), [-1; 2]);
        assert_eq!(f32::from_bits(at(JOINT_STEPS).load(Relaxed)), 1.5);
        // Beside the share the smaller one counts.
        set();
        // SAFETY: as above.
        unsafe { lower(base, Less { counts: Some(0.5), crowd: Some([40, 32, 48]), ..Less::default() }) };
        assert_eq!(of(LOOK_COUNTS), [6, 30, 32, 48]);
        assert_eq!([None, Some("1"), Some("on"), Some("8,9"), Some("8,0,9"), Some("8,x,9")].map(most), [CROWD; 6]);
        assert_eq!(most(Some(" 16, 24,40 ")), [16, 24, 40]);
        let says = Less { crowd: Some(CROWD), ..Less::default() }.says();
        assert!(says.ends_with("numbers as they are, at most [24, 32, 48] people with the levels behind the best"), "{says}");
    }

    #[test]
    fn on_a_small_screen_people_change_at_the_height_they_change_at_on_a_console() {
        let near = |a: Option<f32>, b: f32| assert!(a.is_some_and(|a| (a - b).abs() < 1e-4), "{a:?} is not {b}");
        near(by_screen(Some(1440)), 0.6667);
        near(by_screen(Some(1080)), 0.5);
        near(by_screen(Some(480)), LEAST_BY_SCREEN);
        assert_eq!([None, Some(0), Some(2160), Some(2880)].map(by_screen), [None; 4]);
        // Lines high, but for what the view's angle does to both alike.
        let high = |metres: f32, lines: f32| 1.8 / metres * lines;
        assert!((high(16.0 * by_screen(Some(1440)).unwrap(), 1440.0) - high(16.0, 2160.0)).abs() < 0.01);
    }

    #[test]
    fn each_part_takes_its_own_and_the_smaller_share_counts() {
        let (none, own) = ([false; 3], Less::default());
        assert_eq!(Less::of(false, none, 0.6, None, None), own);
        assert_eq!(Less::of(true, none, 0.6, None, None), Less { joints: Some(0.6), looks: Some(0.6), counts: Some(0.6), crowd: None });
        // The screen leaves the numbers alone.
        assert_eq!(Less::of(false, none, 0.6, Some(0.5), None), Less { joints: Some(0.5), looks: Some(0.5), counts: None, crowd: None });
        assert_eq!(Less::of(true, none, 0.6, Some(0.75), None), Less { joints: Some(0.6), looks: Some(0.6), counts: Some(0.6), crowd: None });
        assert_eq!(Less::of(false, [true, false, false], 0.6, None, None), Less { joints: Some(0.6), ..own });
        assert_eq!(Less::of(false, [false, true, false], 0.6, None, None), Less { looks: Some(0.6), ..own });
        assert_eq!(Less::of(false, [false, false, true], 0.6, Some(0.5), None), Less { joints: Some(0.5), looks: Some(0.5), counts: Some(0.6), crowd: None });
        // A crowd takes all three down, and nothing that is lower up.
        assert_eq!(Less::of(false, none, 0.6, None, Some(0.9)), Less { joints: Some(0.9), looks: Some(0.9), counts: Some(0.9), crowd: None });
        assert_eq!(Less::of(false, none, 0.6, Some(0.5), Some(0.9)), Less { joints: Some(0.5), looks: Some(0.5), counts: Some(0.9), crowd: None });
        assert_eq!(Less { looks: Some(0.5), ..own }.says(), "distances for joints as they are, for looks 50 %, numbers as they are");
    }

    #[test]
    fn a_crowd_takes_the_detail_down_by_steps_and_gives_it_back() {
        let mut c = Crowd::new();
        let run = |c: &mut Crowd, dispatches, frames| (0..frames).for_each(|_| c.frame(dispatches, MANY));
        let share = |c: &Crowd| in_a_crowd(c.level, 0.6).unwrap_or(1.0);
        run(&mut c, 2800, 5000);
        assert_eq!(in_a_crowd(c.level, 0.6), None, "a street is no crowd");
        run(&mut c, 7000, FULL - 1);
        assert_eq!(c.level, 0, "a few heavy frames are none either");
        run(&mut c, 2800, FULL);
        run(&mut c, 7000, FULL);
        assert!(c.level == 1 && (share(&c) - 0.9).abs() < 1e-6, "{}", share(&c));
        run(&mut c, 7000, 10 * FULL);
        assert!(c.level == STEPS && (share(&c) - 0.6).abs() < 1e-6, "{}", share(&c));
        run(&mut c, 2700, 10 * CALM);
        assert_eq!(c.level, STEPS, "what it saves itself does not end it");
        run(&mut c, 2000, STEPS * CALM - 1);
        assert_eq!(c.level, 1);
        run(&mut c, 2000, 1);
        assert_eq!(c.level, 0);
        assert_eq!([None, Some("2500"), Some(" 9000 "), Some("12"), Some("many")].map(many), [MANY, 2500, 9000, MANY, MANY]);
    }

    #[test]
    fn people_are_counted_only_in_what_can_be_a_pool() {
        // (Eight bytes a row: 300 places at 0xC, 250 taken at 0x10.)
        let head = [0u64, 300 << 32, 250, 0];
        let base = |place: &usize| (std::ptr::from_ref(place) as usize).wrapping_sub(PEOPLE);
        // SAFETY (both): the place lies where the engine's pointer would, and names the numbers above, or nothing.
        assert_eq!(unsafe { people(base(&(head.as_ptr() as usize))) }, Some(250));
        assert_eq!(unsafe { people(base(&0)) }, None);
    }

    #[test]
    fn speed_ramps_with_hysteresis_and_resets_on_teleport_or_close_look() {
        // Monotonic step-up thresholds [10, 14, 18, 22] m/s and 1.5 m/s downward hysteresis.
        assert_eq!([0.0, 5.0, 9.9, 10.0, 14.0, 18.0, 22.0, 30.0].map(|v| speed_level(v, 0)), [0, 0, 0, 1, 2, 3, 4, 4]);
        assert_eq!([21.0, 20.6, 20.4, 16.6, 16.4, 8.6, 8.4].map(|v| speed_level(v, 4)), [4, 4, 3, 3, 2, 1, 0]);
        assert_eq!(speed_level(0.0, 4), 0);
        assert_eq!(speed_level(f32::NAN, 4), 0);
    }
}
