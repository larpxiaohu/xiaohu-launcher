//! What the moment is like: how long the card needs for a frame, how fast the
//! player moves, how fast the picture turns, and whether the player is in a
//! vehicle. For switches that give up detail while nobody can see it.
//!
//! Nothing runs until something calls [`want`]. Then the title's own frame
//! (`xiaohu_hle::moment_feed`) gives one [`Input`] a frame, and everybody may
//! read [`now`] at any time: one atomic load, no lock.
//!
//! - Speed is that of the player's vehicle, or of the player on foot, smoothed
//!   over [`MOVE_SECONDS`]. A jump of the place (a teleport, a new scene) is
//!   not a speed: [`Moment::jumped`] is set for that frame and it starts at 0.
//! - The card's time is the title's frame time times the card's busy share of
//!   the last second ([`note_card_share`]); without that count it is the whole
//!   frame time.
//! - "Zoomed" is the title's own input context for aiming or for its lock-on
//!   ([`Input::aims`]), or a field of view well below the usual one of the last
//!   seconds: a scope, binoculars, aiming where no context says so.
//!
//! Whether work may rest in the frame being recorded says [`guard`], from
//! `crate::guard`; the same [`want`] starts it.
//!
//! [`Ramp`] is the way a value should follow: slow enough not to be seen.

use std::f32::consts::PI;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// The time constants of the smoothed figures.
const MOVE_SECONDS: f32 = 0.3;
const TURN_SECONDS: f32 = 0.2;
const CARD_SECONDS: f32 = 0.5;
/// No vehicle of the title does this (m/s): the place was set, not driven to.
const JUMP_SPEED: f32 = 150.0;
/// What a place may move in a frame beside that, for a frame that came early.
const JUMP_SLACK: f32 = 3.0;
/// A frame longer than this is a hitch or a loading screen, not the card's.
const LONGEST_FRAME_SECONDS: f32 = 0.15;
/// Under this speed (m/s) the way of travel says nothing.
const HEADING_SPEED: f32 = 2.0;
/// Zoomed: the field of view under this part of the usual one, or under these
/// degrees whatever is usual.
const ZOOM_PART: f32 = 0.82;
const ZOOM_DEGREES: f32 = 32.0;
/// After so long a narrow view is the usual one.
const ZOOM_SECONDS: f32 = 30.0;
/// The usual field of view follows a narrower one over this time.
const USUAL_SECONDS: f32 = 4.0;
/// A snapshot older than this says nothing (menus and loading screens stop the
/// title's frame).
const STALE_MS: u32 = 500;
/// The card's time a frame that [`Moment::hard`] measures against, unless
/// `XIAOHU_MOMENT_TARGET_MS` says another.
const TARGET_MS: f32 = 22.0;

const PLAYING: u8 = 1;
const VEHICLE: u8 = 2;
const DRIVES: u8 = 4;
const AIRCRAFT: u8 = 8;
const CINEMATIC: u8 = 16;
const ZOOMED: u8 = 32;
const JUMPED: u8 = 64;
/// The look angle's byte when it is not known.
const NO_ANGLE: u8 = 255;

/// The moment, as of the title's last frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Moment {
    /// Metres a second.
    pub speed: f32,
    /// Degrees a second the picture turns.
    pub turn: f32,
    /// Degrees (0 to 180) between where the camera looks and where the player
    /// moves, seen from above. `None` when slow or without a camera.
    pub look_off: Option<f32>,
    /// The card's milliseconds a frame, smoothed; 0 when not known.
    pub card_ms: f32,
    /// In play: no menu, map, pause or front end, and there is a player.
    pub playing: bool,
    /// In a vehicle, at the wheel or not.
    pub vehicle: bool,
    /// At the wheel.
    pub drives: bool,
    /// The vehicle is a plane, a helicopter or a blimp.
    pub aircraft: bool,
    /// A cutscene or cinematic camera draws, not the gameplay camera.
    pub cinematic: bool,
    /// The view is zoomed in (aiming).
    pub zoomed: bool,
    /// The player's place was set anew in this frame.
    pub jumped: bool,
}

impl Moment {
    pub fn kmh(&self) -> f32 {
        self.speed * 3.6
    }

    /// The card's time against `target` ms: 1 is just on it, over 1 too much.
    /// 0 when the card's time is not known.
    pub fn hard_against(&self, target: f32) -> f32 {
        if target > 0.0 { self.card_ms / target } else { 0.0 }
    }

    /// [`Self::hard_against`] the shared target ([`target_ms`]).
    pub fn hard(&self) -> f32 {
        self.hard_against(target_ms())
    }

    fn pack(self) -> u64 {
        // A float cast to an integer stays within its range, NaN is 0.
        let speed = (self.speed * 100.0).round() as u16;
        let turn = (self.turn * 10.0).round() as u16;
        let card = (self.card_ms * 100.0).round() as u16;
        let angle = self.look_off.map_or(NO_ANGLE, |a| a.clamp(0.0, 180.0).round() as u8);
        let mut flags = 0u8;
        for (on, bit) in [
            (self.playing, PLAYING),
            (self.vehicle, VEHICLE),
            (self.drives, DRIVES),
            (self.aircraft, AIRCRAFT),
            (self.cinematic, CINEMATIC),
            (self.zoomed, ZOOMED),
            (self.jumped, JUMPED),
        ] {
            if on {
                flags |= bit;
            }
        }
        u64::from(speed)
            | (u64::from(turn) << 16)
            | (u64::from(card) << 32)
            | (u64::from(angle) << 48)
            | (u64::from(flags) << 56)
    }

    fn unpack(v: u64) -> Self {
        let angle = (v >> 48) as u8;
        let flags = (v >> 56) as u8;
        let on = |bit: u8| flags & bit != 0;
        Moment {
            speed: f32::from(v as u16) / 100.0,
            turn: f32::from((v >> 16) as u16) / 10.0,
            card_ms: f32::from((v >> 32) as u16) / 100.0,
            look_off: (angle != NO_ANGLE).then(|| f32::from(angle)),
            playing: on(PLAYING),
            vehicle: on(VEHICLE),
            drives: on(DRIVES),
            aircraft: on(AIRCRAFT),
            cinematic: on(CINEMATIC),
            zoomed: on(ZOOMED),
            jumped: on(JUMPED),
        }
    }
}

/// How the player gets about.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Ride {
    #[default]
    Foot,
    Vehicle {
        drives: bool,
        aircraft: bool,
    },
}

/// What the title's frame says of the player.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Input {
    pub playing: bool,
    pub cinematic: bool,
    pub ride: Ride,
    /// The title's input contexts say that the player aims or has locked on.
    pub aims: bool,
    /// The vehicle's place, or the player's on foot, in metres.
    pub place: Option<[f64; 3]>,
}

/// Where the title's camera looks, and its vertical field of view in degrees.
#[derive(Clone, Copy, Debug, PartialEq)]
struct View {
    forward: [f32; 3],
    fov: f32,
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn unit(v: [f32; 3]) -> Option<[f32; 3]> {
    let long = dot(v, v).sqrt();
    (long.is_finite() && long > 1e-4).then(|| v.map(|x| x / long))
}

/// Degrees between two directions; by the difference's length, which is exact
/// for the small angles of one frame where an arc cosine is not.
fn degrees_between(a: [f32; 3], b: [f32; 3]) -> Option<f32> {
    let (a, b) = (unit(a)?, unit(b)?);
    let d = [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
    let half = (dot(d, d).sqrt() / 2.0).min(1.0);
    Some(2.0 * half.asin() * 180.0 / PI)
}

/// The part of the way to a new value that `dt` seconds go.
fn part(dt: f32, seconds: f32) -> f32 {
    1.0 - (-dt / seconds).exp()
}

/// The frames so far, as much of them as the next needs.
#[derive(Clone, Copy, Debug, Default)]
struct Estimator {
    place: Option<[f64; 3]>,
    ride: Ride,
    velocity: [f32; 3],
    view: Option<View>,
    turn: f32,
    card_ms: f32,
    usual_fov: Option<f32>,
    zoomed_for: f32,
    /// Our wait for a minimized window lies in the frames now: their time is not the card's.
    waits: bool,
}

impl Estimator {
    /// One frame, `dt` seconds after the last; `card_share` 0 to 1.
    fn step(&mut self, input: Input, view: Option<View>, card_share: f32, dt: f32) -> Moment {
        let dt = if dt.is_finite() { dt.max(1e-4) } else { 1e-4 };
        let jumped = self.moved(input, dt);
        let speed = dot(self.velocity, self.velocity).sqrt();
        self.turned(view, input.cinematic, dt);
        let zoomed = self.zoomed(input, view, dt) || (input.playing && !input.cinematic && input.aims);
        self.ride = input.ride;
        self.view = view;
        if dt <= LONGEST_FRAME_SECONDS && !self.waits {
            let ms = dt * 1000.0 * card_share.clamp(0.0, 1.0);
            self.card_ms = if self.card_ms == 0.0 {
                ms
            } else {
                self.card_ms + (ms - self.card_ms) * part(dt, CARD_SECONDS)
            };
        }
        let look_off = view.filter(|_| speed >= HEADING_SPEED).and_then(|v| {
            degrees_between(
                [v.forward[0], v.forward[1], 0.0],
                [self.velocity[0], self.velocity[1], 0.0],
            )
        });
        let (vehicle, drives, aircraft) = match input.ride {
            Ride::Foot => (false, false, false),
            Ride::Vehicle { drives, aircraft } => (true, drives, aircraft),
        };
        Moment {
            speed,
            turn: self.turn,
            look_off,
            card_ms: self.card_ms,
            playing: input.playing,
            vehicle,
            drives,
            aircraft,
            cinematic: input.cinematic,
            zoomed,
            jumped,
        }
    }

    /// Into or out of a vehicle in this frame.
    fn changed_ride(&self, input: Input) -> bool {
        (self.ride == Ride::Foot) != (input.ride == Ride::Foot)
    }

    /// What the guard is to know of the frame with `input`, before its step:
    /// the camera goes from one seat to another then, and the title may place
    /// what is around it anew.
    fn signs_before(&self, input: Input) -> u32 {
        if input.playing && self.changed_ride(input) { crate::guard::sign::RIDE } else { 0 }
    }

    /// Takes the velocity on; whether the place jumped.
    fn moved(&mut self, input: Input, dt: f32) -> bool {
        let place = input.place.filter(|p| input.playing && p.iter().all(|v| v.is_finite()));
        let before = std::mem::replace(&mut self.place, place);
        let mut now = [0.0f32; 3];
        if let (Some(a), Some(b)) = (before, place) {
            let way = [(b[0] - a[0]) as f32, (b[1] - a[1]) as f32, (b[2] - a[2]) as f32];
            if dot(way, way).sqrt() > JUMP_SPEED * dt + JUMP_SLACK {
                self.velocity = [0.0; 3];
                return true;
            }
            // Another entity's place now: the way between the two is no speed.
            if self.changed_ride(input) {
                return false;
            }
            now = way.map(|v| v / dt);
        }
        let k = part(dt, MOVE_SECONDS);
        for (v, n) in self.velocity.iter_mut().zip(now) {
            *v += (n - *v) * k;
        }
        false
    }

    fn turned(&mut self, view: Option<View>, cinematic: bool, dt: f32) {
        let now = match (self.view, view) {
            (Some(a), Some(b)) if !cinematic => {
                degrees_between(a.forward, b.forward).unwrap_or(0.0) / dt
            }
            _ => 0.0,
        };
        self.turn += (now - self.turn) * part(dt, TURN_SECONDS);
    }

    fn zoomed(&mut self, input: Input, view: Option<View>, dt: f32) -> bool {
        let Some(fov) = view.map(|v| v.fov).filter(|f| f.is_finite() && *f > 1.0) else {
            return false;
        };
        if !input.playing || input.cinematic {
            return false;
        }
        let usual = match self.usual_fov {
            Some(usual) if !self.changed_ride(input) && self.zoomed_for < ZOOM_SECONDS => usual,
            _ => fov,
        };
        let narrow = fov < usual * ZOOM_PART;
        self.zoomed_for = if narrow { self.zoomed_for + dt } else { 0.0 };
        self.usual_fov = Some(if fov >= usual {
            fov
        } else if narrow {
            usual
        } else {
            usual + (fov - usual) * part(dt, USUAL_SECONDS)
        });
        narrow || fov < ZOOM_DEGREES
    }
}

/// A value that goes down slowly and comes back more slowly still.
///
/// It starts to move only when what is wanted is further away than the dead
/// band, and then goes all the way; to the top (`high`) it always goes.
#[derive(Clone, Copy, Debug)]
pub struct Ramp {
    now: f32,
    low: f32,
    high: f32,
    down_seconds: f32,
    up_seconds: f32,
    dead: f32,
    moving: bool,
}

impl Ramp {
    /// Starts at `high`. The seconds are for the whole way between the two.
    pub const fn new(low: f32, high: f32, down_seconds: f32, up_seconds: f32, dead: f32) -> Self {
        Ramp { now: high, low, high, down_seconds, up_seconds, dead, moving: false }
    }

    pub fn now(&self) -> f32 {
        self.now
    }

    /// To the top at once: the picture is another one now, or nothing moves.
    pub fn snap_high(&mut self) -> f32 {
        self.now = self.high;
        self.moving = false;
        self.now
    }

    /// `dt` seconds on towards `want`. A frame longer than a tenth of a second
    /// counts as that, so that no hitch becomes a step.
    pub fn step(&mut self, want: f32, dt: f32) -> f32 {
        let want = if want.is_finite() { want.clamp(self.low, self.high) } else { self.high };
        let dt = if dt.is_finite() { dt.clamp(0.0, 0.1) } else { 0.0 };
        let off = want - self.now;
        if off.abs() > self.dead || (want == self.high && off != 0.0) {
            self.moving = true;
        }
        if self.moving {
            let seconds = if off < 0.0 { self.down_seconds } else { self.up_seconds };
            let most = (self.high - self.low) * dt / seconds.max(1e-3);
            if off.abs() <= most {
                self.now = want;
                self.moving = false;
            } else {
                self.now += most * off.signum();
            }
        }
        self.now
    }
}

static WANTED: AtomicBool = AtomicBool::new(false);
/// The last snapshot ([`Moment::pack`]) and when it was made ([`ms`], 0 never).
static SNAPSHOT: AtomicU64 = AtomicU64::new(0);
static MADE: AtomicU32 = AtomicU32::new(0);
/// The card's busy share of the last second, `f32` bits.
static CARD_SHARE: AtomicU32 = AtomicU32::new(0x3f80_0000);
/// The camera: x, y and z of its forward direction as 16-bit parts of one, and
/// the field of view in hundredths of a degree; 0 none.
static VIEW: AtomicU64 = AtomicU64::new(0);
/// When the camera was last given ([`ms`]).
static VIEW_MADE: AtomicU32 = AtomicU32::new(0);

/// Milliseconds since the first call, never 0.
fn ms() -> u32 {
    static START: OnceLock<Instant> = OnceLock::new();
    (START.get_or_init(Instant::now).elapsed().as_millis() as u32).max(1)
}

/// Says that something needs the moment. Call it once, at the start, and only
/// when a switch that needs it is on.
pub fn want() {
    WANTED.store(true, Relaxed);
}

/// Whether anything needs it: when not, nobody samples.
pub fn wanted() -> bool {
    WANTED.load(Relaxed)
}

fn fresh(made: u32) -> bool {
    made != 0 && ms().wrapping_sub(made) <= STALE_MS
}

/// The moment as of the title's last frame; `None` before the first and while
/// the title makes no frames in the world. Then take the full quality.
pub fn now() -> Option<Moment> {
    fresh(MADE.load(Relaxed)).then(|| Moment::unpack(SNAPSHOT.load(Relaxed)))
}

/// Where the title's camera looked when it was last given, and its field of view.
pub(crate) fn view() -> Option<([f32; 3], f32)> {
    let view = unpack_view(VIEW.load(Relaxed)).filter(|_| fresh(VIEW_MADE.load(Relaxed)))?;
    Some((view.forward, view.fov))
}

/// Whether there has been a moment at all: then none [`now`] means that the title makes no
/// frames in the world (a menu, a load), not that nobody can say.
pub(crate) fn known() -> bool {
    MADE.load(Relaxed) != 0
}

fn target_of(value: Option<&str>) -> f32 {
    value
        .and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite())
        .map_or(TARGET_MS, |v| v.clamp(4.0, 100.0))
}

/// The card's time a frame above which a moment is hard, in ms.
pub fn target_ms() -> f32 {
    static TARGET: OnceLock<f32> = OnceLock::new();
    *TARGET.get_or_init(|| target_of(std::env::var("XIAOHU_MOMENT_TARGET_MS").ok().as_deref()))
}

/// The card's busy percent of the last second (`crate::host`'s meter); `None`
/// when it was not counted.
pub(crate) fn note_card_share(percent: Option<f64>) {
    let share = percent.map_or(1.0, |p| (p / 100.0) as f32);
    CARD_SHARE.store(share.to_bits(), Relaxed);
}

/// The card's busy share of the last second, 0 to 1; 1 when it was not counted.
pub(crate) fn card_share() -> f32 {
    f32::from_bits(CARD_SHARE.load(Relaxed)).clamp(0.0, 1.0)
}

fn pack_view(view: View) -> u64 {
    let [x, y, z] = view.forward.map(|v| u64::from((v * 32767.0).round() as i16 as u16));
    let fov = u64::from((view.fov * 100.0).round() as u16);
    x | (y << 16) | (z << 32) | (fov << 48)
}

fn unpack_view(v: u64) -> Option<View> {
    let at = |shift: u32| f32::from((v >> shift) as u16 as i16) / 32767.0;
    let fov = f32::from((v >> 48) as u16) / 100.0;
    (v != 0).then(|| View { forward: [at(0), at(16), at(32)], fov })
}

/// Why nothing may rest in the frame being recorded: bits of
/// `crate::guard::sign`, 0 when it may. `None` when nothing feeds the moment
/// (nobody called [`want`], a build without the hook at the frame's begin):
/// then the guard is closed too. Settled once a frame, before anything of it is
/// recorded; one atomic load.
pub fn guard() -> Option<u32> {
    crate::guard::mask()
}

/// The title's camera of the frame being recorded, from the thread that
/// records its upscaler dispatch.
pub(crate) fn note_camera(camera: impl FnOnce() -> Option<crate::dlssfg::Camera>) {
    if !crate::guard::wanted() {
        return;
    }
    let Some(camera) = camera() else { return };
    crate::guard::note_drawn(&camera);
    note_view(&camera);
}

/// The title's camera as its render thread begins a frame (`crate::guard`) or
/// records its upscaler: with the first of them the moment needs no upscaler.
pub(crate) fn note_view(camera: &crate::dlssfg::Camera) {
    let back = camera.matrix[2];
    let Some(forward) = unit([-back[0], -back[1], -back[2]]) else { return };
    VIEW.store(pack_view(View { forward, fov: camera.fov_degrees }), Relaxed);
    VIEW_MADE.store(ms(), Relaxed);
}

/// One frame of the title. Call it once a frame, from the title's own frame,
/// while [`wanted`]. Never waits: a call beside another is left out.
pub fn sample(input: Input) {
    static STATE: Mutex<Option<(Estimator, Instant)>> = Mutex::new(None);
    let mut state = match STATE.try_lock() {
        Ok(state) => state,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return,
    };
    let at = Instant::now();
    let (estimator, last) = state.get_or_insert((Estimator::default(), at));
    let dt = at.duration_since(std::mem::replace(last, at)).as_secs_f32();
    estimator.waits = crate::minimised::slowed();
    let view = if fresh(VIEW_MADE.load(Relaxed)) { unpack_view(VIEW.load(Relaxed)) } else { None };
    let signs = estimator.signs_before(input);
    let moment = estimator.step(input, view, f32::from_bits(CARD_SHARE.load(Relaxed)), dt);
    crate::tick_trace::note_place(input.place, estimator.velocity);
    let signs = signs | if moment.jumped { crate::guard::sign::TELEPORT } else { 0 };
    if signs != 0 {
        crate::guard::note(signs);
    }
    SNAPSHOT.store(moment.pack(), Relaxed);
    MADE.store(ms(), Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    const DT: f32 = 0.025;
    const CAR: Ride = Ride::Vehicle { drives: true, aircraft: false };

    fn at(x: f64, ride: Ride) -> Input {
        Input { playing: true, cinematic: false, ride, aims: false, place: Some([x, 0.0, 0.0]) }
    }

    fn looking(degrees: f32, fov: f32) -> Option<View> {
        let r = degrees * PI / 180.0;
        Some(View { forward: [r.cos(), r.sin(), 0.0], fov })
    }

    /// Drives along x at `speed` for `frames` frames.
    fn drive(e: &mut Estimator, from: f64, speed: f64, frames: usize, view: Option<View>) -> (f64, Moment) {
        let mut x = from;
        let mut m = Moment::default();
        for _ in 0..frames {
            x += speed * f64::from(DT);
            m = e.step(at(x, CAR), view, 1.0, DT);
        }
        (x, m)
    }

    #[test]
    fn a_snapshot_comes_back_as_it_was() {
        let m = Moment {
            speed: 33.25,
            turn: 120.5,
            look_off: Some(90.0),
            card_ms: 22.75,
            playing: true,
            vehicle: true,
            drives: false,
            aircraft: true,
            cinematic: false,
            zoomed: true,
            jumped: false,
        };
        let back = Moment::unpack(m.pack());
        assert!((back.speed - m.speed).abs() < 0.01 && (back.turn - m.turn).abs() < 0.1);
        assert!((back.card_ms - m.card_ms).abs() < 0.01);
        assert_eq!(back.look_off, Some(90.0));
        assert!(back.playing && back.vehicle && back.aircraft && back.zoomed);
        assert!(!back.drives && !back.cinematic && !back.jumped);
        assert_eq!(Moment::unpack(Moment::default().pack()), Moment::default());
        let wild = Moment::unpack(Moment { speed: f32::NAN, turn: 1e9, ..Moment::default() }.pack());
        assert_eq!(wild.speed, 0.0);
        assert!(wild.turn > 6000.0);
    }

    #[test]
    fn a_camera_comes_back_as_it_was() {
        let v = View { forward: [0.6, -0.8, 0.0], fov: 49.6 };
        let back = unpack_view(pack_view(v)).unwrap();
        assert!(degrees_between(v.forward, back.forward).unwrap() < 0.01);
        assert!((back.fov - v.fov).abs() < 0.01);
        assert_eq!(unpack_view(0), None);
    }

    #[test]
    fn the_speed_is_the_vehicles_and_a_teleport_is_none() {
        let mut e = Estimator::default();
        let (x, m) = drive(&mut e, 0.0, 30.0, 120, looking(0.0, 50.0));
        assert!((m.speed - 30.0).abs() < 0.5, "{}", m.speed);
        assert!((m.kmh() - 108.0).abs() < 2.0);
        assert!(m.vehicle && m.drives && !m.jumped);
        assert!(m.look_off.unwrap() < 1.0);
        let m = e.step(at(x + 500.0, CAR), looking(0.0, 50.0), 1.0, DT);
        assert!(m.jumped);
        assert_eq!(m.speed, 0.0);
        let m = e.step(at(x + 500.0, CAR), looking(0.0, 50.0), 1.0, DT);
        assert!(!m.jumped && m.speed < 0.1);
    }

    #[test]
    fn a_minimized_windows_frames_say_nothing_of_the_cards_time() {
        let mut e = Estimator::default();
        let (x, before) = drive(&mut e, 0.0, 10.0, 200, None);
        assert!((before.card_ms - 25.0).abs() < 0.1, "{}", before.card_ms);
        e.waits = true;
        let mut m = before;
        for i in 1..=100 {
            m = e.step(at(x + 0.33 * f64::from(i), CAR), None, 0.3, 0.033);
        }
        assert_eq!(m.card_ms, before.card_ms);
        assert!((m.speed - 10.0).abs() < 0.5, "the car's speed goes on: {}", m.speed);
    }

    #[test]
    fn stepping_out_of_the_car_is_not_a_speed() {
        let mut e = Estimator::default();
        let (x, _) = drive(&mut e, 0.0, 0.0, 10, None);
        let m = e.step(at(x + 1.5, Ride::Foot), None, 1.0, DT);
        assert!(!m.vehicle && !m.jumped && m.speed < 0.1, "{}", m.speed);
    }

    #[test]
    fn getting_in_and_out_is_a_sign_for_one_frame_and_driving_is_none() {
        let mut e = Estimator::default();
        let mut signs = |ride: Ride| {
            let input = at(0.0, ride);
            let signs = e.signs_before(input);
            e.step(input, None, 1.0, DT);
            signs
        };
        const RIDE: u32 = crate::guard::sign::RIDE;
        let passenger = Ride::Vehicle { drives: false, aircraft: false };
        let said = [Ride::Foot, Ride::Foot, CAR, CAR, passenger, CAR, Ride::Foot, Ride::Foot].map(&mut signs);
        assert_eq!(said, [0, 0, RIDE, 0, 0, 0, RIDE, 0]);
        assert_eq!(Estimator::default().signs_before(Input { playing: false, ..at(0.0, CAR) }), 0);
    }

    #[test]
    fn a_pause_lets_the_speed_go() {
        let mut e = Estimator::default();
        let (x, _) = drive(&mut e, 0.0, 30.0, 120, None);
        let mut m = Moment::default();
        for _ in 0..80 {
            m = e.step(Input { playing: false, ..at(x, CAR) }, None, 1.0, DT);
        }
        assert!(!m.playing && m.speed < 0.2, "{}", m.speed);
    }

    #[test]
    fn looking_aside_and_turning_are_seen() {
        let mut e = Estimator::default();
        let (x, m) = drive(&mut e, 0.0, 20.0, 80, looking(90.0, 50.0));
        assert!((m.look_off.unwrap() - 90.0).abs() < 1.0);
        assert!(m.turn < 0.1);
        let mut m = Moment::default();
        for i in 0..80 {
            m = e.step(at(x, CAR), looking(90.0 + i as f32 * 2.0, 50.0), 1.0, DT);
        }
        assert!((m.turn - 80.0).abs() < 2.0, "{}", m.turn);
        assert_eq!(m.look_off, None, "standing still");
    }

    #[test]
    fn aiming_is_a_view_well_under_the_usual_one() {
        let mut e = Estimator::default();
        let (x, m) = drive(&mut e, 0.0, 20.0, 80, looking(0.0, 50.0));
        assert!(!m.zoomed);
        let (x, m) = drive(&mut e, x, 20.0, 400, looking(0.0, 36.0));
        assert!(m.zoomed, "ten seconds of aiming");
        // The widening of the view with speed, and back, is not aiming.
        let (x, m) = drive(&mut e, x, 40.0, 80, looking(0.0, 56.0));
        assert!(!m.zoomed);
        let (_, m) = drive(&mut e, x, 10.0, 80, looking(0.0, 50.0));
        assert!(!m.zoomed);
    }

    #[test]
    fn the_titles_own_word_for_aiming_counts_at_once() {
        let mut e = Estimator::default();
        let (x, _) = drive(&mut e, 0.0, 20.0, 80, looking(0.0, 50.0));
        let aims = Input { aims: true, ..at(x, CAR) };
        assert!(e.step(aims, looking(0.0, 50.0), 1.0, DT).zoomed);
        assert!(!e.step(at(x, CAR), looking(0.0, 50.0), 1.0, DT).zoomed);
        assert!(e.step(aims, None, 1.0, DT).zoomed, "without a camera too");
        assert!(!e.step(Input { cinematic: true, ..aims }, None, 1.0, DT).zoomed);
    }

    #[test]
    fn a_ramp_can_be_at_the_top_at_once_and_goes_down_from_there() {
        let mut r = Ramp::new(0.7, 1.0, 1.0, 3.0, 0.03);
        for _ in 0..60 {
            r.step(0.7, DT);
        }
        assert_eq!(r.now(), 0.7);
        assert_eq!(r.snap_high(), 1.0);
        assert!((1.0 - r.step(0.7, DT) - 0.3 * DT).abs() < 1e-5);
    }

    #[test]
    fn the_cards_time_is_its_share_of_the_frame_without_hitches() {
        let mut e = Estimator::default();
        let mut m = Moment::default();
        for _ in 0..200 {
            m = e.step(at(0.0, CAR), None, 0.8, DT);
        }
        assert!((m.card_ms - 20.0).abs() < 0.1, "{}", m.card_ms);
        assert!((m.hard_against(20.0) - 1.0).abs() < 0.01);
        assert_eq!(m.hard_against(0.0), 0.0);
        let after = e.step(at(0.0, CAR), None, 0.8, 0.4);
        assert_eq!(after.card_ms, m.card_ms);
    }

    #[test]
    fn a_ramp_is_slow_has_a_dead_band_and_comes_all_the_way_back() {
        let mut r = Ramp::new(0.7, 1.0, 1.0, 3.0, 0.03);
        assert_eq!(r.step(0.98, DT), 1.0, "inside the dead band");
        let first = r.step(0.7, DT);
        assert!((1.0 - first - 0.3 * DT).abs() < 1e-5);
        for _ in 0..41 {
            r.step(0.7, DT);
        }
        assert_eq!(r.now(), 0.7);
        assert_eq!(r.step(0.72, DT), 0.7);
        for _ in 0..60 {
            r.step(1.0, DT);
        }
        assert!(r.now() > 0.8 && r.now() < 0.9, "half way after half the time: {}", r.now());
        for _ in 0..62 {
            r.step(1.0, DT);
        }
        assert_eq!(r.now(), 1.0);
        assert!(r.step(0.7, 5.0) >= 0.97 - 1e-5, "a hitch is not a step");
        assert!(r.step(f32::NAN, DT) <= 1.0);
    }

    #[test]
    fn the_target_is_a_number_in_reason() {
        assert_eq!(target_of(None), TARGET_MS);
        assert_eq!(target_of(Some("x")), TARGET_MS);
        assert_eq!(target_of(Some(" 16.5 ")), 16.5);
        assert_eq!(target_of(Some("1")), 4.0);
    }
}
