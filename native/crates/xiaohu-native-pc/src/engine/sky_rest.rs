//! The steady part of the sky's work rests in two of three frames (`XIAOHU_NATIVE_PC_SKY_REST=1`; off until jumps of the clock and the weather have shown no fault).
//!
//! In phases 36 (`sky and environment prepass`) and 18 (`reflection map`) the title makes its sky anew in every frame: where the clouds are and how dense, how
//! much light comes through the air, the sky as it is seen from here, the clouds' shadow made soft. Most of that is worked out from the numbers of the frame
//! alone, always the same programs in the same sizes into the same pictures ([`STEADY`]): left out in a frame, the pictures are as the last run left them.
//!
//! **What never rests** ([`NEVER`]). Some of it is done bit by bit, and the title counts the bits itself: the cache of light between the clouds takes a slice a
//! frame and has two sides, the clouds' shadow every other point, the rain's map two sides; the wind is copied in some frames only; the air in front of the
//! camera goes with the view. Until 1 January 2027 this part left those out too, in two of every four frames by the frame's number. A bit that always fell into a
//! frame at rest was never done: after the clock had gone from 13:00 to 23:00 the sky stayed as by day, in some starts and not in others.
//!
//! **When not.** Nothing rests in a frame in which the sky's work is another than in the one before (a program more or less, or another size), nor for two
//! seconds behind that, a cut, a load, a pause, a jump of the clock, lightning, a step into or out of a building or another weather; nor before the same work
//! came [`SAME_FOR`] times in a row; nor under 40 frames a second or in cutscenes. Whether a frame rests is settled at the first of its programs and holds for all,
//! for some go on from what others left. It counts from the last frame in which all of it ran, not by the frame's number. A program nobody here knows runs.
//!
//! With ray tracing on, the camera's way is guarded too: if it moved, climbed, turned or zoomed past the limits since the steady programs last ran (or no
//! camera is known), all of them run in that frame so glossy reflections of the sky and cloud shadows do not step.
//! Who says that something jumped is the update of the light caches ([`super::probe_rest`]), which asks the title so once a frame (or installs a
//! watch-only detour on that update when `sky_rest` is wanted without `probe_rest`, e.g. without ray tracing). Without it nothing rests.
//! Should it say so behind the sky's work of its frame, that frame may have rested, and the next one makes all of it: no work is lost, it is a frame late.
use std::sync::atomic::{AtomicU64, Ordering::*};
use std::sync::{Mutex, PoisonError};

use super::beats;
use super::parts::{DISCARDS, REST_SLOW_EVEN, SKY_REST, SKY_SLOW};
use super::probe_rest::Title;

/// Programs that work from the numbers of the frame alone, in one size, into the same pictures: in none of 16 frames written down by day and night did that
/// change. By their hashes.
const STEADY: [u64; 12] = [
    0xfd3c_748e_8403_37a9, // CS_DensityMap
    0x1f69_e52b_2cb2_28b9, // CS_CloudMap
    0x0908_c3a8_5098_c08c, // CS_CloudDensityField
    0x53e3_931a_17a1_3ac5, // CS_Transmittance
    0x5451_38fd_b1d9_4e1b, // CS_MultipleScattering
    0x26b8_bbb2_e7ae_4dc6, // CS_SkyView
    0xa5b1_c338_a960_7317, // CS_DirectionalLightTransmittanceLUT
    0xe3d5_f313_df8f_0bd0, // CS_SkyAtmosphereLUT
    0x4cee_f06f_ab7b_49dc, // CS_DensityShadowBlur_V
    0xf42a_5dca_3107_b08e, // CS_DensityShadowBlur_H
    0x5b2c_e592_c3a5_dd09, // CS_DensityShadowMapMips
    0x8910_6710_b9d6_23ca, // CS_DensityShadowUpscale (twice a frame, into the picture it reads)
];

/// Programs that are known and always run: what they do is done once, bit by bit, or goes with the view. They say nothing about the others.
const NEVER: [u64; 8] = [
    0xa64f_464c_720e_baed, // CS_CloudMultiScatteringCache_TimeSliced
    0xef05_293f_6107_fc99, // CS_DensityShadowMapCheckerboard
    0x6336_cb37_69fc_53d7, // CS_RainMap
    0x0016_7d58_cc5a_78d7, // CS_CopyLatestWindFieldForRenderingWithSmooth
    0x5bb2_3d33_6331_db1d, // CS_CopyWindFieldBeforeUpdateWithSmooth
    0xa4b6_503d_3708_7340, // CS_AerialPerspectiveVolumes
    0x7ddd_1b51_1732_d145, // CS_WorldSpaceFogVolumeClusters
    0x9381_f54e_c01b_7adb, // CS_FogVolumeMixer
];

/// The same work has to have come in so many frames in a row.
const SAME_FOR: u32 = 16;
/// So many frames rest behind one in which all ran.
pub(super) const MOST: u32 = 2;
/// Longest time (microseconds) the sky's steady passes may go without running when `motion_rest` widens `most` above [`MOST`] (~13.3 Hz floor at 40–60 fps).
const FAST_MAX_REST_US: u64 = 75_000;
/// Behind something new all of it runs for so long; a frame that took so long is a pause; longer than this, and nothing rests (microseconds: as the light caches).
const CALM_US: u64 = 2_000_000;
const PAUSE_US: u64 = 100_000;
const SLOW_US: u64 = 25_500;
/// Slow-frame ceiling (microseconds, ~25 fps) for [`SKY_SLOW`] so 25–39 fps fights keep resting the steady sky passes.
const SKY_SLOW_US: u64 = 40_000;
/// What was said about jumps is good for so long.
const SAID_US: u64 = 250_000;
/// With ray tracing on, how far the camera may move (metres), climb (metres), turn (cosine of 2.5 degrees) or zoom (degrees) since the steady programs last
/// ran before they run anew so glossy reflections of the sky and cloud shadows do not step. A jump of [`WAY_CUT_M`] metres or more counts as a cut.
const WAY_MOVE_M: f32 = 0.85;
const WAY_CLIMB_M: f32 = 0.25;
const WAY_TURN_COS: f64 = 0.999_048_221_581_857_8;
const WAY_FOV_DEG: f32 = 0.5;
const WAY_CUT_M: f32 = 50.0;

// ---------------------------------------------------------------------------
// What the title says.
// ---------------------------------------------------------------------------

/// The title's weather, in its image (`scene/world.rs` has all of it): the two kinds it lies between, how far it is from the one to the other, the forced kind.
const KINDS: usize = 0xAB4_6140 + 0x50;
const BLEND: usize = 0xAB4_6140 + 0x58;
const FORCED: usize = 0xAB4_6140 + 0x8c;
/// A weather goes over into another in minutes; in a frame by no more than this.
const BLENDS: f32 = 0.02;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Weather {
    kinds: [u32; 2],
    blend: f32,
    forced: i32,
}

/// Whether that is another weather, and not the same one a frame on. (Written so that a number that is none is another one.)
#[allow(clippy::neg_cmp_op_on_partial_ord)]
fn another(was: &Weather, is: &Weather) -> bool {
    was.kinds != is.kinds || was.forced != is.forced || !((was.blend - is.blend).abs() <= BLENDS)
}

static WEATHER: Mutex<Option<Weather>> = Mutex::new(None);
/// When somebody last said whether something had jumped, and when something last had; 0: never.
static SAID: AtomicU64 = AtomicU64::new(0);
static JUMPED: AtomicU64 = AtomicU64::new(0);

/// Whether the sky's work is looked at: also while the part is held off, or it would begin anew with each of its turns.
pub(crate) fn watches() -> bool {
    SKY_REST.is_in_place()
}

/// Once a frame, from the update of the light caches: whether there was a cut, a jump of the clock, lightning or another room.
///
/// # Safety
/// On the thread of that update, in a title it is made for.
pub(super) unsafe fn told(title: Title, now_us: u64, jumped: bool) {
    if !watches() {
        return;
    }
    // SAFETY: by contract; plain numbers in the title's image, which its own natives write.
    let weather = unsafe { Weather { kinds: title.read(KINDS), blend: title.read(BLEND), forced: title.read(FORCED) } };
    let before = WEATHER.lock().unwrap_or_else(PoisonError::into_inner).replace(weather);
    if jumped || before.is_some_and(|before| another(&before, &weather)) {
        JUMPED.store(now_us.max(1), Relaxed);
    }
    SAID.store(now_us.max(1), Release);
}

// ---------------------------------------------------------------------------
// Whose turn it is.
// ---------------------------------------------------------------------------

/// What a frame does with the steady programs, and why it runs them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Why {
    /// It is their turn.
    Due,
    /// Held off, or a cutscene.
    Held,
    /// Nobody says whether something jumped.
    Untold,
    /// The frame before had other work than the one before it, or a program nobody knows.
    Another,
    /// Within two seconds of that, of a jump or of a pause.
    Calm,
    /// A slow frame.
    Slow,
    /// The same work has not come often enough yet.
    Soon,
    /// With ray tracing on, the camera moved, climbed, turned or zoomed past the guard (or no camera was known).
    Moved,
    Rests,
}
const WHYS: usize = Why::Rests as usize + 1;

/// How often a steady program was asked for in a frame, and in what sizes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Asked {
    times: usize,
    sizes: [[u32; 3]; TIMES],
}
const TIMES: usize = 4;
const NOT: Asked = Asked { times: 0, sizes: [[0; 3]; TIMES] };

impl Asked {
    /// Whether the call number `n` of its frame had this size.
    fn had(&self, n: usize, size: [u32; 3]) -> bool {
        n < self.times.min(TIMES) && self.sizes[n] == size
    }

    fn add(&mut self, size: [u32; 3]) {
        if let Some(place) = self.sizes.get_mut(self.times) {
            *place = size;
        }
        self.times += 1;
    }
}

/// What is known about jumps as a frame begins.
#[derive(Clone, Copy, Debug)]
struct Told {
    said_us: u64,
    jumped_us: u64,
}

/// Where the camera stood and looked when the steady programs last ran (`super::camera_place::stance_now`).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Way {
    back: [f32; 3],
    place: [f32; 3],
    fov: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WayMove {
    /// Within the guard: the sky may rest.
    Still,
    /// Moved, climbed, turned or zoomed past the guard (or no camera is known): run this frame so reflections of the sky do not step.
    Moved,
    /// Jumped so far that it is a cut: run and stay calm for [`CALM_US`].
    Cut,
}

/// Whether two view-direction vectors differ by more than [`WAY_TURN_COS`] (or either is degenerate/non-finite).
fn turned(a: [f32; 3], b: [f32; 3]) -> bool {
    let dot = f64::from(a[0]) * f64::from(b[0]) + f64::from(a[1]) * f64::from(b[1]) + f64::from(a[2]) * f64::from(b[2]);
    let la = f64::from(a[0]) * f64::from(a[0]) + f64::from(a[1]) * f64::from(a[1]) + f64::from(a[2]) * f64::from(a[2]);
    let lb = f64::from(b[0]) * f64::from(b[0]) + f64::from(b[1]) * f64::from(b[1]) + f64::from(b[2]) * f64::from(b[2]);
    if !dot.is_finite() || !la.is_finite() || !lb.is_finite() || la <= 1e-8 || lb <= 1e-8 || dot <= 0.0 {
        return true;
    }
    dot * dot < WAY_TURN_COS * WAY_TURN_COS * la * lb
}

impl Way {
    fn from_stance((back, place, fov): ([f32; 3], [f32; 3], f32)) -> Way {
        Way { back, place, fov }
    }

    fn move_to(&self, now: &Way) -> WayMove {
        let dx = f64::from(now.place[0]) - f64::from(self.place[0]);
        let dy = f64::from(now.place[1]) - f64::from(self.place[1]);
        let dz = f64::from(now.place[2]) - f64::from(self.place[2]);
        let dist_sq = dx * dx + dy * dy + dz * dz;
        let climb = dz.abs();
        let dfov = (f64::from(now.fov) - f64::from(self.fov)).abs();
        if !dist_sq.is_finite() || !climb.is_finite() || !dfov.is_finite() {
            return WayMove::Moved;
        }
        let cut = f64::from(WAY_CUT_M);
        if dist_sq >= cut * cut {
            return WayMove::Cut;
        }
        let limit = f64::from(WAY_MOVE_M);
        if dist_sq > limit * limit || climb > f64::from(WAY_CLIMB_M) || dfov > f64::from(WAY_FOV_DEG) || turned(self.back, now.back) {
            return WayMove::Moved;
        }
        WayMove::Still
    }
}

struct Sky {
    /// The frame that is being recorded, and what it does.
    frame: Option<u64>,
    why: Why,
    /// What was asked for in it so far, and in the one before.
    now: [Asked; STEADY.len()],
    before: [Asked; STEADY.len()],
    /// It had a program nobody knows, or one whose size cannot be told.
    strange: bool,
    /// So many frames in a row had the same work; so many rested since all ran; so many ran in a row since the last rest.
    same: u32,
    rested: u32,
    ran: u32,
    last_us: Option<u64>,
    last_took_us: u64,
    last_ran_us: u64,
    calm_until_us: u64,
    /// Camera pose when the steady programs last ran (used when ray tracing is on).
    ran_way: Option<Way>,
}

impl Sky {
    const fn new() -> Sky {
        Sky { frame: None, why: Why::Soon, now: [NOT; STEADY.len()], before: [NOT; STEADY.len()], strange: false, same: 0, rested: 0, ran: 0, last_us: None, last_took_us: 0, last_ran_us: 0, calm_until_us: 0, ran_way: None }
    }

    /// A frame's first program of the sky: what the frame does.
    #[cfg(test)]
    fn begins(&mut self, frame: u64, now_us: u64, told: Told, held: bool) {
        self.begins_with(frame, now_us, told, held, MOST);
    }

    #[cfg(test)]
    fn begins_with(&mut self, frame: u64, now_us: u64, told: Told, held: bool, most: u32) {
        self.begins_in(frame, now_us, told, held, most, false, None);
    }

    #[cfg(test)]
    fn begins_in(&mut self, frame: u64, now_us: u64, told: Told, held: bool, most: u32, rays: bool, way: Option<Way>) {
        let _ = self.begins_in_with_slow(frame, now_us, told, held, most, rays, way, beats::SkySlow::Off);
    }

    #[cfg(test)]
    fn begins_in_with_slow(
        &mut self,
        frame: u64,
        now_us: u64,
        told: Told,
        held: bool,
        most: u32,
        rays: bool,
        way: Option<Way>,
        sky_slow: beats::SkySlow,
    ) -> u64 {
        self.begins_in_with_slow_limit(frame, now_us, told, held, most, rays, way, sky_slow, SLOW_US)
    }

    #[cfg(test)]
    fn begins_in_with_slow_us(&mut self, frame: u64, now_us: u64, told: Told, held: bool, most: u32, rays: bool, way: Option<Way>, slow_us: u64) {
        let _ = self.begins_in_with_slow_limit(frame, now_us, told, held, most, rays, way, beats::SkySlow::Off, slow_us);
    }

    #[allow(clippy::too_many_arguments)]
    fn begins_in_with_slow_limit(
        &mut self,
        frame: u64,
        now_us: u64,
        told: Told,
        held: bool,
        most: u32,
        rays: bool,
        way: Option<Way>,
        sky_slow: beats::SkySlow,
        slow_us: u64,
    ) -> u64 {
        // (A frame without any of the sky's work between the two is another work, too.)
        let same = self.frame.is_some_and(|last| frame == last + 1) && !self.strange && self.now == self.before;
        let took_us = self.last_us.replace(now_us).map_or(u64::MAX, |last| now_us.saturating_sub(last));
        self.last_took_us = took_us;
        self.before = std::mem::replace(&mut self.now, [NOT; STEADY.len()]);
        (self.frame, self.strange) = (Some(frame), false);
        self.same = if same { self.same.saturating_add(1) } else { 0 };
        if !same || took_us >= PAUSE_US {
            self.calm_until_us = now_us + CALM_US;
        }
        if told.jumped_us != 0 {
            self.calm_until_us = self.calm_until_us.max(told.jumped_us + CALM_US);
        }
        let moved = if !rays {
            WayMove::Still
        } else {
            match (self.ran_way, way) {
                (Some(ran), Some(now)) => ran.move_to(&now),
                _ => WayMove::Moved,
            }
        };
        if moved == WayMove::Cut {
            self.calm_until_us = self.calm_until_us.max(now_us + CALM_US);
        }
        let (slow_limit, eff_most, min_run) = match sky_slow {
            beats::SkySlow::Off => (slow_us, most, 1),
            beats::SkySlow::Waver => (beats::EVEN_HITCH_US, most, 1),
            beats::SkySlow::Half => (beats::EVEN_HITCH_US, most.min(1), 1),
            beats::SkySlow::Third => (beats::EVEN_HITCH_US, most.min(1), 2),
        };
        let too_old = eff_most > MOST && self.last_ran_us != 0 && now_us.saturating_sub(self.last_ran_us) >= FAST_MAX_REST_US;
        self.why = if held {
            Why::Held
        } else if told.said_us == 0 || now_us.saturating_sub(told.said_us) > SAID_US {
            Why::Untold
        } else if !same {
            Why::Another
        } else if now_us < self.calm_until_us {
            Why::Calm
        } else if took_us > slow_limit {
            Why::Slow
        } else if self.same < SAME_FOR {
            Why::Soon
        } else if self.rested >= eff_most || (self.rested == 0 && self.ran < min_run) || too_old {
            Why::Due
        } else if moved != WayMove::Still {
            Why::Moved
        } else {
            Why::Rests
        };
        if self.why != Why::Rests {
            self.last_ran_us = now_us;
            self.ran_way = way;
        }
        self.rested = if self.why == Why::Rests { self.rested + 1 } else { 0 };
        self.ran = if self.why == Why::Rests { 0 } else { self.ran.saturating_add(1) };
        took_us
    }

    /// Whether this program of the frame that has begun is left out. `size`: its groups; none: the card says how many.
    fn leaves_out(&mut self, program: u64, size: Option<[u32; 3]>) -> bool {
        let Some(at) = STEADY.iter().position(|steady| *steady == program) else {
            self.strange |= !NEVER.contains(&program);
            return false;
        };
        let Some(size) = size else {
            self.strange = true;
            return false;
        };
        // (One that is new in this frame, or has another size, runs whatever the frame does; the next frame then runs all.)
        let known = self.before[at].had(self.now[at].times, size);
        self.now[at].add(size);
        known && self.why == Why::Rests
    }
}

static SKY: Mutex<Sky> = Mutex::new(Sky::new());
/// Since the last line: frames by [`Why`]; steady programs left out, and run; others that ran because they never rest, and because nobody knows them.
static FRAMES: [AtomicU64; WHYS] = [const { AtomicU64::new(0) }; WHYS];
static PROGRAMS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// The last one nobody knew.
static UNKNOWN: AtomicU64 = AtomicU64::new(0);
/// Slow frames (`> SLOW_US`) that kept resting thanks to [`SKY_SLOW`] since the last line.
static SLOW_SAVED: AtomicU64 = AtomicU64::new(0);

/// A program of the sky's in phase 36 or 18 is to be recorded in the frame of this number: whether it is left out. `size`: its groups, if they are known here.
pub(crate) fn leaves_out(frame: u64, program: u64, size: Option<[u32; 3]>) -> bool {
    let mut sky = SKY.lock().unwrap_or_else(PoisonError::into_inner);
    if sky.frame.is_some_and(|cur| frame < cur) {
        return false;
    }
    if sky.frame != Some(frame) {
        let told = Told { said_us: SAID.load(Acquire), jumped_us: JUMPED.load(Relaxed) };
        let held = !SKY_REST.works()
            || crate::script_watch::cutscene_plays()
            || crate::engine::is_looked_at_closely()
            || DISCARDS.on();
        let rays = crate::render::finds_with_rays();
        let most = if !rays {
            super::motion_rest::sky_most(super::motion_rest::factor())
        } else if super::motion_rest::still_active() {
            super::motion_rest::sky_most(1.0)
        } else {
            MOST
        };
        let way = rays.then(super::camera_place::stance_now).flatten().map(Way::from_stance);
        let sky_slow = beats::sky_slow_rule();
        // Unified slow-frame resting (`REST_SLOW_EVEN`) owns frames from 25.5 ms on (including below 23.3 fps where it stops); `SKY_SLOW` yields whenever it is on.
        let slow_works = SKY_SLOW.is_in_place() && SKY_SLOW.works() && !REST_SLOW_EVEN.on();
        let slow_us = if slow_works { SKY_SLOW_US } else { SLOW_US };
        let took_us = sky.begins_in_with_slow_limit(frame, beats::now_us(), told, held, most, rays, way, sky_slow, slow_us);
        beats::note_sky_slow_rest(sky.why == Why::Rests && took_us > SLOW_US);
        FRAMES[sky.why as usize].fetch_add(1, Relaxed);
        if slow_works && sky.why == Why::Rests && sky.last_took_us > SLOW_US {
            SLOW_SAVED.fetch_add(1, Relaxed);
        }
    }
    let out = sky.leaves_out(program, size);
    let kind = match (STEADY.contains(&program), out) {
        (true, true) => 0,
        (true, false) => 1,
        (false, _) if NEVER.contains(&program) => 2,
        (false, _) => {
            UNKNOWN.store(program, Relaxed);
            3
        }
    };
    PROGRAMS[kind].fetch_add(1, Relaxed);
    out
}

/// For the log: what was left out since the last time, what ran, and why.
pub(crate) fn line() -> Option<String> {
    said(
        FRAMES.each_ref().map(|n| n.swap(0, Relaxed)),
        PROGRAMS.each_ref().map(|n| n.swap(0, Relaxed)),
        UNKNOWN.load(Relaxed),
        SKY_SLOW.is_in_place(),
        SLOW_SAVED.swap(0, Relaxed),
    )
}

fn said(frames: [u64; WHYS], [out, ran, never, unknown]: [u64; 4], which: u64, sky_slow_in_place: bool, slow_saved: u64) -> Option<String> {
    let all: u64 = frames.iter().sum();
    let of = |why: Why| frames[why as usize];
    (all > 0).then(|| {
        let mut line = format!(
            "the sky: its steady programs rested in {} of {all} frames and ran in {} at their turn, {} for the camera's way, {} behind other work than the frame before had, {} within two seconds of \
             that, a cut, a pause or a jump of the clock or the weather, {} that were slow, {} before the same work had come {SAME_FOR} times, {} held off or in cutscenes and {} in which \
             nobody said whether something had jumped; {out} times one was left out and {ran} times not; {never} times one ran that never rests",
            of(Why::Rests),
            of(Why::Due),
            of(Why::Moved),
            of(Why::Another),
            of(Why::Calm),
            of(Why::Slow),
            of(Why::Soon),
            of(Why::Held),
            of(Why::Untold)
        );
        if unknown > 0 {
            line.push_str(&format!(", and {unknown} times one nobody here knows (the last: {which:016x})"));
        }
        if sky_slow_in_place {
            line.push_str(&format!("; sky_slow: {slow_saved} slow frames rested (XIAOHU_NATIVE_PC_SKY_SLOW)"));
        }
        line
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME_US: u64 = 16_667;
    const SIZE: [u32; 3] = [32, 32, 1];
    const QUIET: Told = Told { said_us: u64::MAX, jumped_us: 0 };

    /// What a made-up title has in its pictures: for each program the light of the day it last worked with.
    struct Title {
        sky: Sky,
        frame: u64,
        jumped_us: u64,
        pictures: [u32; STEADY.len()],
        /// The slices of what is done bit by bit, one a frame.
        slices: [u32; 8],
    }

    impl Title {
        /// Long enough at work that it rests.
        fn at_work() -> Title {
            let mut title = Title { sky: Sky::new(), frame: 0, jumped_us: 0, pictures: [0; STEADY.len()], slices: [0; 8] };
            (0..200).for_each(|_| drop(title.frame(0, &[])));
            assert!(matches!(title.sky.why, Why::Rests | Why::Due));
            title
        }

        fn now_us(&self) -> u64 {
            (self.frame + 1) * FRAME_US
        }

        /// A frame with this light, and with other programs behind the title's own. Those of `others` that ran.
        fn frame(&mut self, light: u32, others: &[u64]) -> Vec<u64> {
            let now_us = self.now_us();
            self.sky.begins(self.frame, now_us, Told { said_us: now_us, jumped_us: self.jumped_us }, false);
            for (at, program) in STEADY.iter().enumerate() {
                if !self.sky.leaves_out(*program, Some(SIZE)) {
                    self.pictures[at] = light;
                }
            }
            if !self.sky.leaves_out(NEVER[0], Some(SIZE)) {
                self.slices[self.frame as usize % 8] = light;
            }
            let ran = others.iter().copied().filter(|other| !self.sky.leaves_out(*other, Some(SIZE))).collect();
            self.frame += 1;
            ran
        }
    }

    #[test]
    fn two_of_three_frames_rest_and_all_of_a_frame_does_the_same() {
        let mut title = Title::at_work();
        let whys: Vec<_> = (0..300)
            .map(|_| {
                title.frame(0, &[]);
                title.sky.why
            })
            .collect();
        assert_eq!(whys.iter().filter(|why| **why == Why::Rests).count(), 200);
        // By its own count: never three in a row, whatever the number of the frame.
        assert!(whys.windows(3).all(|three| three.contains(&Why::Due)));
        // In a frame all steady programs are left out or none.
        for light in 1..40 {
            let before = title.pictures;
            title.frame(light, &[]);
            assert!(title.pictures == before || title.pictures == [light; STEADY.len()]);
        }
    }

    /// What the title does once in a while, or nobody here knows, is never left out, in whichever frame it falls.
    #[test]
    fn a_program_that_comes_once_in_sixteen_frames_is_never_left_out() {
        for program in [NEVER[3], 0xdead_beef] {
            for first in 0..16 {
                let mut title = Title::at_work();
                let mut rests = 0;
                for n in 0..320 {
                    let others: &[u64] = if n % 16 == first { &[program] } else { &[] };
                    assert_eq!(title.frame(0, others), others, "{program:x}, frame {n}");
                    rests += u32::from(title.sky.why == Why::Rests);
                }
                // One that is known takes nothing from the others; with one that is not, all of the sky runs.
                assert!(if NEVER.contains(&program) { rests > 200 } else { rests <= first as u32 + 1 }, "{program:x}: {rests}");
            }
        }
        // And a steady one that comes only now and then is none.
        let mut sky = Sky::new();
        for n in 0..400u64 {
            sky.begins(n, (n + 1) * FRAME_US, Told { said_us: (n + 1) * FRAME_US, jumped_us: 0 }, false);
            for program in &STEADY[1..] {
                let _ = sky.leaves_out(*program, Some(SIZE));
            }
            assert!(n % 16 != 5 || !sky.leaves_out(STEADY[0], Some(SIZE)), "{n}");
        }
    }

    /// A jump of the clock in whichever frame loses nothing: with word of it in time all is new in that frame, with word a frame late in the next, and without any
    /// word at the next turn. What is done bit by bit is whole after as many frames as it has bits, always.
    #[test]
    fn a_jump_in_any_frame_loses_nothing() {
        for at in 0..12 {
            for word in [Some(0), Some(1), None] {
                let mut title = Title::at_work();
                (0..at).for_each(|_| drop(title.frame(0, &[])));
                for n in 0..8 {
                    if word == Some(n) {
                        title.jumped_us = title.now_us();
                    }
                    title.frame(23, &[]);
                    if n >= word.unwrap_or(u64::from(MOST)) {
                        assert_eq!(title.pictures, [23; STEADY.len()], "jump behind {at}, word {word:?}, frame {n}");
                    }
                }
                assert_eq!(title.slices, [23; 8], "jump behind {at}, word {word:?}");
                // Behind a jump it was told of, all runs for two seconds.
                if word.is_some() {
                    assert!((0..100).all(|_| {
                        title.frame(23, &[]);
                        title.sky.why == Why::Calm
                    }));
                }
            }
        }
    }

    #[test]
    fn what_cannot_be_told_runs() {
        let begins = |change: &dyn Fn(&mut Sky, u64) -> (u64, u64, Told, bool)| {
            let mut title = Title::at_work();
            // (From a frame in which all ran on, so that the next would rest.)
            while title.sky.why != Why::Due {
                title.frame(0, &[]);
            }
            let (frame, now_us, told, held) = change(&mut title.sky, title.frame);
            title.sky.begins(frame, now_us, told, held);
            title.sky.why
        };
        let now = |frame: u64| (frame + 1) * FRAME_US;
        let told = |frame: u64| Told { said_us: now(frame), jumped_us: 0 };
        assert_eq!(begins(&|_, n| (n, now(n), told(n), false)), Why::Rests);
        assert_eq!(begins(&|_, n| (n, now(n), told(n), true)), Why::Held);
        assert_eq!(begins(&|_, n| (n, now(n), Told { said_us: 0, jumped_us: 0 }, false)), Why::Untold);
        assert_eq!(begins(&|_, n| (n, now(n), Told { said_us: now(n) - SAID_US - 1, jumped_us: 0 }, false)), Why::Untold);
        assert_eq!(begins(&|_, n| (n, now(n), Told { said_us: now(n), jumped_us: now(n) }, false)), Why::Calm);
        // A frame without the sky's work, a pause, a slow frame.
        assert_eq!(begins(&|_, n| (n + 1, now(n), told(n), false)), Why::Another);
        assert_eq!(begins(&|_, n| (n, now(n) + PAUSE_US, QUIET, false)), Why::Calm);
        assert_eq!(begins(&|_, n| (n, now(n) + SLOW_US - FRAME_US + 1, QUIET, false)), Why::Slow);
        // One program less in the frame before; one whose size the card says; one more.
        let less = |sky: &mut Sky, n: u64| {
            sky.now[3] = NOT;
            (n, now(n), told(n), false)
        };
        let unsaid = |sky: &mut Sky, n: u64| {
            assert!(!sky.leaves_out(STEADY[0], None));
            (n, now(n), told(n), false)
        };
        let more = |sky: &mut Sky, n: u64| {
            assert!(!sky.leaves_out(STEADY[0], Some(SIZE)));
            (n, now(n), told(n), false)
        };
        assert_eq!([begins(&less), begins(&unsaid), begins(&more)], [Why::Another; 3]);
        // Another size runs at once, in a frame at rest too.
        let mut title = Title::at_work();
        while title.sky.why != Why::Due {
            title.frame(0, &[]);
        }
        title.sky.begins(title.frame, now(title.frame), told(title.frame), false);
        assert!(title.sky.why == Why::Rests && !title.sky.leaves_out(STEADY[0], Some([64, 64, 1])) && title.sky.leaves_out(STEADY[1], Some(SIZE)));
    }

    #[test]
    fn another_weather_is_a_jump_and_its_own_way_is_none() {
        let sunny = Weather { kinds: [3, 4], blend: 0.5, forced: -1 };
        assert!(!another(&sunny, &sunny) && !another(&sunny, &Weather { blend: 0.5005, ..sunny }));
        for other in [Weather { kinds: [4, 4], ..sunny }, Weather { kinds: [3, 7], ..sunny }, Weather { forced: 7, ..sunny }, Weather { blend: 0.9, ..sunny }, Weather { blend: f32::NAN, ..sunny }] {
            assert!(another(&sunny, &other), "{other:?}");
        }
    }

    #[test]
    fn every_program_stands_in_one_list_and_the_line_says_all() {
        assert!(STEADY.iter().all(|program| !NEVER.contains(program)));
        assert!(STEADY.iter().chain(&NEVER).enumerate().all(|(at, program)| STEADY.iter().chain(&NEVER).skip(at + 1).all(|other| other != program)));
        assert_eq!(said([0; WHYS], [0; 4], 0, false, 0), None);
        let line = said([1, 2, 3, 4, 5, 6, 7, 8, 9], [10, 11, 12, 0], 0, false, 0).unwrap();
        assert!(
            line.contains("rested in 9 of 45 frames and ran in 1 at their turn, 8 for the camera's way")
                && line.contains("10 times one was left out and 11 times not")
                && !line.contains("nobody here knows"),
            "{line}"
        );
        assert!(said([1; WHYS], [0, 0, 0, 2], 0xdead, false, 0).unwrap().ends_with("2 times one nobody here knows (the last: 000000000000dead)"));
    }

    #[test]
    fn at_speed_sky_rests_five_of_six_frames_while_never_passes_still_run() {
        let mut title = Title::at_work();
        while title.sky.why != Why::Due {
            title.frame(0, &[]);
        }
        // At 75 fps (13.33 ms/frame) 5 rested frames stay within FAST_MAX_REST_US (12.5 Hz).
        let mut rested = 0usize;
        let mut due = 0usize;
        let mut now_us = title.frame * FRAME_US;
        for _ in 0..300 {
            now_us += 13_333;
            title.sky.begins_with(title.frame, now_us, Told { said_us: now_us, jumped_us: 0 }, false, 5);
            for (at, program) in STEADY.iter().enumerate() {
                if !title.sky.leaves_out(*program, Some(SIZE)) {
                    title.pictures[at] = 1;
                }
            }
            assert!(!title.sky.leaves_out(NEVER[0], Some(SIZE)), "NEVER passes must always run");
            match title.sky.why {
                Why::Rests => rested += 1,
                Why::Due => due += 1,
                other => panic!("unexpected {other:?}"),
            }
            title.frame += 1;
        }
        assert_eq!((rested, due), (250, 50));

        // At 42 fps (23.8 ms/frame) FAST_MAX_REST_US caps rest streaks so sky/clouds stay above 10 Hz instead of dropping to 7 Hz.
        let mut due_42 = 0usize;
        for _ in 0..240 {
            now_us += 23_809;
            title.sky.begins_with(title.frame, now_us, Told { said_us: now_us, jumped_us: 0 }, false, 5);
            for program in &STEADY {
                let _ = title.sky.leaves_out(*program, Some(SIZE));
            }
            if title.sky.why == Why::Due {
                due_42 += 1;
            }
            title.frame += 1;
        }
        assert_eq!(due_42, 60, "expected 1-in-4 (10.5 Hz) at 42 fps, got {due_42}/240");
    }

    #[test]
    fn rays_on_camera_way_guard_prevents_sky_reflection_stepping() {
        let way = |x: f32, z: f32, deg: f32, fov: f32| {
            let r = deg.to_radians();
            Way { back: [r.sin(), r.cos(), 0.0], place: [x, 0.0, z], fov }
        };
        let step = |title: &mut Title, now_us: &mut u64, dt_us: u64, w: Option<Way>| {
            *now_us += dt_us;
            title.sky.begins_in(title.frame, *now_us, Told { said_us: *now_us, jumped_us: 0 }, false, MOST, true, w);
            for program in &STEADY {
                let _ = title.sky.leaves_out(*program, Some(SIZE));
            }
            title.frame += 1;
            title.sky.why
        };

        let mut title = Title::at_work();
        let mut now_us = title.frame * FRAME_US;
        let base = way(0.0, 2.0, 0.0, 60.0);
        // First rays-on frame has no ran_way yet -> runs and seeds ran_way.
        assert_ne!(step(&mut title, &mut now_us, 14_085, Some(base)), Why::Rests);
        while title.sky.why != Why::Due {
            step(&mut title, &mut now_us, 14_085, Some(base));
        }

        // Missing camera fails closed with rays on; next valid frame seeds ran_way without resting.
        assert_eq!(step(&mut title, &mut now_us, 14_085, None), Why::Moved);
        assert_eq!(step(&mut title, &mut now_us, 14_085, Some(base)), Why::Moved);

        // 12 m/s city cruise at 71 fps (0.17 m -> 0.34 m over 2 rested frames <= WAY_MOVE_M): rests 2 of 3.
        let mut x = 0.0f32;
        let (mut rested, mut due, mut moved) = (0usize, 0usize, 0usize);
        for _ in 0..30 {
            x += 12.0 * 0.014_085;
            match step(&mut title, &mut now_us, 14_085, Some(way(x, 2.0, 0.0, 60.0))) {
                Why::Rests => rested += 1,
                Why::Due => due += 1,
                Why::Moved => moved += 1,
                other => panic!("unexpected {other:?}"),
            }
        }
        assert_eq!((rested, due, moved), (20, 10, 0));

        // 40 m/s highway at 71 fps (0.56 m -> 1.13 m > WAY_MOVE_M): tightens to 1 of 2 via Why::Moved.
        let (mut rested, mut due, mut moved) = (0usize, 0usize, 0usize);
        for _ in 0..20 {
            x += 40.0 * 0.014_085;
            match step(&mut title, &mut now_us, 14_085, Some(way(x, 2.0, 0.0, 60.0))) {
                Why::Rests => rested += 1,
                Why::Due => due += 1,
                Why::Moved => moved += 1,
                other => panic!("unexpected {other:?}"),
            }
        }
        assert_eq!((rested, due, moved), (10, 0, 10));

        // 70 m/s supercar/jet at 71 fps (0.99 m/frame > WAY_MOVE_M): runs every frame.
        for _ in 0..10 {
            x += 70.0 * 0.014_085;
            assert_eq!(step(&mut title, &mut now_us, 14_085, Some(way(x, 2.0, 0.0, 60.0))), Why::Moved);
        }

        // Vertical climb (0.15 m -> 0.30 m > WAY_CLIMB_M) wakes on the second frame even with zero horizontal motion.
        assert_eq!(step(&mut title, &mut now_us, 14_085, Some(way(x, 2.15, 0.0, 60.0))), Why::Rests);
        assert_eq!(step(&mut title, &mut now_us, 14_085, Some(way(x, 2.30, 0.0, 60.0))), Why::Moved);

        // Turning: 1.0 deg/frame (2.0 deg <= 2.5 deg) rests 2 of 3; 1.5 deg/frame (3.0 deg > 2.5 deg) wakes on frame 2; 3.0 deg wakes at once.
        assert_eq!(step(&mut title, &mut now_us, 14_085, Some(way(x, 2.30, 1.0, 60.0))), Why::Rests);
        assert_eq!(step(&mut title, &mut now_us, 14_085, Some(way(x, 2.30, 2.0, 60.0))), Why::Rests);
        assert_eq!(step(&mut title, &mut now_us, 14_085, Some(way(x, 2.30, 3.0, 60.0))), Why::Due);
        assert_eq!(step(&mut title, &mut now_us, 14_085, Some(way(x, 2.30, 4.5, 60.0))), Why::Rests);
        assert_eq!(step(&mut title, &mut now_us, 14_085, Some(way(x, 2.30, 6.0, 60.0))), Why::Moved);
        assert_eq!(step(&mut title, &mut now_us, 14_085, Some(way(x, 2.30, 9.0, 60.0))), Why::Moved);
        // Non-unit valid back vectors do not false-wake; opposite directions and degenerate vectors do.
        assert!(!turned([0.0, 0.9, 0.0], [0.0, 0.9, 0.0]));
        assert!(turned([0.0, 1.0, 0.0], [0.0, -1.0, 0.0]));
        assert!(turned([0.0, 0.0, 0.0], [0.0, 1.0, 0.0]));

        // FOV zoom > WAY_FOV_DEG wakes at once.
        assert_eq!(step(&mut title, &mut now_us, 14_085, Some(way(x, 2.30, 9.0, 60.6))), Why::Moved);

        // Unflagged teleport (>= WAY_CUT_M) triggers the 2-second Calm window.
        assert_eq!(step(&mut title, &mut now_us, 14_085, Some(way(x + 60.0, 2.30, 9.0, 60.6))), Why::Calm);
        assert_eq!(step(&mut title, &mut now_us, 14_085, Some(way(x + 60.0, 2.30, 9.0, 60.6))), Why::Calm);
    }

    #[test]
    fn sky_slow_keeps_resting_down_to_25_fps_while_preserving_all_guards() {
        let mut title = Title::at_work();
        while title.sky.why != Why::Due {
            title.frame(0, &[]);
        }
        let mut now_us = title.frame * FRAME_US;
        // At 33 fps (30.3 ms/frame): default SLOW_US returns Why::Slow, while SKY_SLOW_US rests 2 of 3 frames.
        let (mut rested, mut due) = (0usize, 0usize);
        for _ in 0..30 {
            now_us += 30_303;
            title.sky.begins_in_with_slow_us(title.frame, now_us, Told { said_us: now_us, jumped_us: 0 }, false, MOST, false, None, SKY_SLOW_US);
            for program in &STEADY {
                let _ = title.sky.leaves_out(*program, Some(SIZE));
            }
            assert!(!title.sky.leaves_out(NEVER[0], Some(SIZE)), "NEVER passes must always run");
            match title.sky.why {
                Why::Rests => rested += 1,
                Why::Due => due += 1,
                other => panic!("unexpected {other:?}"),
            }
            title.frame += 1;
        }
        assert_eq!((rested, due), (20, 10));
        // Below 25 fps (45 ms/frame > SKY_SLOW_US): still fails closed to Why::Slow.
        now_us += 45_000;
        title.sky.begins_in_with_slow_us(title.frame, now_us, Told { said_us: now_us, jumped_us: 0 }, false, MOST, false, None, SKY_SLOW_US);
        assert_eq!(title.sky.why, Why::Slow);
        // Log line reports sky_slow telemetry only when in place.
        let line = said([10, 0, 0, 0, 0, 0, 0, 0, 20], [240, 120, 80, 0], 0, true, 15).unwrap();
        assert!(line.ends_with("; sky_slow: 15 slow frames rested (XIAOHU_NATIVE_PC_SKY_SLOW)"), "{line}");
    }

    #[test]
    fn sky_rest_slow_even_paces_at_half_and_third_and_wakes_on_cut_and_way() {
        let base = Way { back: [0.0, 1.0, 0.0], place: [0.0, 0.0, 2.0], fov: 60.0 };
        let run = |dt_us: u64, mode: beats::SkySlow| {
            let mut title = Title::at_work();
            let mut now_us = title.frame * FRAME_US;
            // Seed ran_way on a rays-on run frame.
            now_us += dt_us;
            title.sky.begins_in_with_slow(title.frame, now_us, Told { said_us: now_us, jumped_us: 0 }, false, MOST, true, Some(base), mode);
            for program in &STEADY {
                let _ = title.sky.leaves_out(*program, Some(SIZE));
            }
            title.frame += 1;
            let (mut rested, mut due, mut streak, mut max_streak) = (0u32, 0u32, 0u32, 0u32);
            for _ in 0..120 {
                now_us += dt_us;
                title.sky.begins_in_with_slow(title.frame, now_us, Told { said_us: now_us, jumped_us: 0 }, false, MOST, true, Some(base), mode);
                for program in &STEADY {
                    let _ = title.sky.leaves_out(*program, Some(SIZE));
                }
                match title.sky.why {
                    Why::Rests => {
                        rested += 1;
                        streak += 1;
                        max_streak = max_streak.max(streak);
                    }
                    Why::Due => {
                        due += 1;
                        streak = 0;
                    }
                    other => panic!("dt={dt_us}, mode={mode:?}: unexpected {other:?}"),
                }
                title.frame += 1;
            }
            (rested, due, max_streak)
        };
        // 27, 30, 33 ms with Half: exact 1-in-2 (60 rested, 60 due, max_streak 1 -> 15.2..18.5 Hz).
        for dt_us in [27_000, 30_000, 33_000] {
            assert_eq!(run(dt_us, beats::SkySlow::Half), (60, 60, 1), "{dt_us}");
        }
        // 41.6 ms (24 fps) with Third: exact 1-in-3 (40 rested, 80 due, max_streak 1 -> 16.0 Hz).
        assert_eq!(run(41_600, beats::SkySlow::Third), (40, 80, 1));
        // Waver around 25 ms (24 / 26 ms) never trips Why::Slow; hitch > EVEN_HITCH_US and cut wake at once.
        let mut title = Title::at_work();
        let mut now_us = title.frame * FRAME_US;
        for i in 0..40u64 {
            now_us += if i % 2 == 0 { 24_000 } else { 26_000 };
            title.sky.begins_in_with_slow(title.frame, now_us, Told { said_us: now_us, jumped_us: 0 }, false, MOST, false, None, beats::SkySlow::Waver);
            for program in &STEADY {
                let _ = title.sky.leaves_out(*program, Some(SIZE));
            }
            assert_ne!(title.sky.why, Why::Slow, "waver frame {i}");
            title.frame += 1;
        }
        // Cut wakes immediately into Why::Calm even under Half; camera turn wakes into Why::Moved; pause >= PAUSE_US into Why::Calm; hitch > 55 ms into Why::Slow.
        now_us += 30_000;
        title.sky.begins_in_with_slow(title.frame, now_us, Told { said_us: now_us, jumped_us: now_us }, false, MOST, false, None, beats::SkySlow::Half);
        assert_eq!(title.sky.why, Why::Calm);
        for program in &STEADY {
            let _ = title.sky.leaves_out(*program, Some(SIZE));
        }
        title.frame += 1;
        now_us += CALM_US + 30_000;
        title.sky.begins_in_with_slow(title.frame, now_us, Told { said_us: now_us, jumped_us: 0 }, false, MOST, false, None, beats::SkySlow::Half);
        assert_eq!(title.sky.why, Why::Calm, "pause gap >= PAUSE_US");
        for program in &STEADY {
            let _ = title.sky.leaves_out(*program, Some(SIZE));
        }
        let mut title2 = Title::at_work();
        let now2 = title2.frame * FRAME_US + beats::EVEN_HITCH_US + 1;
        title2.sky.begins_in_with_slow(title2.frame, now2, Told { said_us: now2, jumped_us: 0 }, false, MOST, false, None, beats::SkySlow::Half);
        assert_eq!(title2.sky.why, Why::Slow);
        // Quick camera turn (> WAY_TURN_COS) under Half wakes at once into Why::Moved instead of resting.
        let mut title3 = Title::at_work();
        let mut now3 = title3.frame * FRAME_US + 30_000;
        title3.sky.begins_in_with_slow(title3.frame, now3, Told { said_us: now3, jumped_us: 0 }, false, MOST, true, Some(base), beats::SkySlow::Half);
        for program in &STEADY {
            let _ = title3.sky.leaves_out(*program, Some(SIZE));
        }
        title3.frame += 1;
        now3 += 30_000;
        let turned_way = Way { back: [1.0, 0.0, 0.0], ..base };
        title3.sky.begins_in_with_slow(title3.frame, now3, Told { said_us: now3, jumped_us: 0 }, false, MOST, true, Some(turned_way), beats::SkySlow::Half);
        assert_eq!(title3.sky.why, Why::Moved);
    }
}
