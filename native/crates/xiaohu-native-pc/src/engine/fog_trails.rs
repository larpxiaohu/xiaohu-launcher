//! Where a fog that is carried over would trail: there it is made instead ([`super::fog_rest`]).
//!
//! In a frame at rest each point of the fog's picture is looked up where the surface behind it was (`shaders/fog_rest.hlsl`). That holds while nothing but the
//! camera moves, and the camera little. It does not hold for
//! - **a lamp that moves or turns**, headlights, a torch: its cone of light stands in the world and would stay a frame behind it. So the fog is made where a
//!   lamp near by goes further in a frame than [`STEP`] of its distance, the far end of its cone counted with it. The player's own headlights always do.
//!   Not by day at speed ([`unseen_by_day`]): in the sun no cone is seen in the air, and in traffic the fog would never rest;
//! - **a lamp that comes or goes** near by, a shot or a flash ([`Light`] of the light caches, 40 m);
//! - **something in the air close to the camera**, smoke above all, before something far off: it is carried as far as what lies behind it. Nothing the title has
//!   ready on the processor says whether there is smoke. So it is left to the view: what is [`CLOSE`] to the camera may go no further in a frame than [`SHIFT`] of the picture,
//!   by a turn, a slide to the side or a drive ahead alike;
//! - **another weather** ([`Sky`]), which with lightning, another room and a jump of the clock is another light: two seconds of fog in every frame.
//!
//! What is not seen from here: a lamp that only changes its brightness or its colour (it is a frame late at the most), and smoke that moves by itself while the
//! camera stands (the same).
use std::sync::OnceLock;

use super::gather_rest::Eye;
use super::probe_rest::{CAMERA, CAMERA_IN_USE, CAMERA_PLACE, CAMERAS, Change, LAMP, LAMPS, LAMPS_COUNT, Light, MOST_LAMPS, Place, SAME, Title, light_is_there, within};

/// Of a lamp of the title's, beside its place: where it points, how far it reaches, and its kind.
const AIMS: usize = 0x20;
const REACH: usize = 0x40;
const KIND: usize = 0x84;
const CONE: u32 = 2;
/// The title's own reads of them, where it works out how much a lamp counts (title+0x3281320).
const CODE: [(usize, &[u8]); 3] = [
    // cmp dword ptr [rcx+84h], 2; vmovaps xmm1, xmmword ptr [rsi+20h]; vmovss xmm0, dword ptr [rsi+40h].
    (0x328_13B4, &[0x83, 0xB9, 0x84, 0, 0, 0, 0x02]),
    (0x328_13C5, &[0xC5, 0xF8, 0x28, 0x4E, 0x20]),
    (0x328_14F0, &[0xC5, 0xFA, 0x10, 0x46, 0x40]),
];

/// So much of its distance may a lamp go in a frame: some two of the 360 points the fog's picture is high. A car at 10 m/s counts up to 27 m, at 60 frames a second.
const STEP: f32 = 0.006;
/// Lamps are looked at so near to the camera (metres); nearer than [`NEAREST`] all are as far as that; and one that reaches less lights no fog to speak of.
const LOOKED_AT: f32 = 60.0;
const NEAREST: f32 = 2.0;
const LEAST_REACH: f32 = 2.0;
/// Cone reach (metres) above which a sweeping spotlight (e.g. police helicopter searchlight) still wakes volumetric fog by day.
const SEARCHLIGHT_REACH: f32 = 80.0;
/// How much of the picture what is [`CLOSE`] (metres) may be shifted in a frame, and what is [`FAR`].
pub(super) const SHIFT: f32 = 0.015;
pub(super) const CLOSE: f32 = 5.0;
const FAR: f32 = 5000.0;
/// So far may one weather have gone over into the next in a frame (of 1).
const BLENDS: f32 = 0.05;

/// Why the fog would trail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Why {
    /// A lamp near by came or went.
    Comes,
    /// One moved or turned.
    Moves,
    /// The view went on.
    View,
}
pub(super) const WHYS: usize = Why::View as usize + 1;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Lamp {
    place: Place,
    aims: Place,
    reach: f32,
    cone: bool,
}

fn apart(a: Place, b: Place) -> f32 {
    a.into_iter().zip(b).map(|(a, b)| (a - b) * (a - b)).sum::<f32>().sqrt()
}

/// How far a lamp went since the frame before, and the end of its cone with it, as a share of its distance.
fn goes(now: &Lamp, before: &Lamp, camera: Place) -> f32 {
    let swings = if now.cone { now.reach * apart(now.aims, before.aims) } else { 0.0 };
    (apart(now.place, before.place) + swings) / apart(now.place, camera).max(NEAREST)
}

fn is_searchlight(lamp: &Lamp) -> bool {
    lamp.cone && lamp.reach >= SEARCHLIGHT_REACH
}

/// Whether one of `now` went further than [`STEP`]. Each is held against the nearest one of `before` within [`SAME`]; one that has none there has come, and
/// that is [`Light`]'s to say. When `day_skip` is true, ordinary headlights are ignored while long-reach sweeping searchlights still wake fog.
fn one_moves_filtered(now: &[Lamp], before: &[Lamp], camera: Place, day_skip: bool) -> bool {
    now.iter().enumerate().any(|(n, lamp)| {
        if day_skip && !is_searchlight(lamp) {
            return false;
        }
        // (Most stand still, and in one order.)
        if before.get(n) == Some(lamp) || before.contains(lamp) {
            return false;
        }
        let near = before.iter().filter(|other| within(other.place, lamp.place, SAME));
        near.min_by(|a, b| apart(a.place, lamp.place).total_cmp(&apart(b.place, lamp.place))).is_some_and(|other| goes(lamp, other, camera) > STEP)
    })
}

#[cfg(test)]
fn one_moves(now: &[Lamp], before: &[Lamp], camera: Place) -> bool {
    one_moves_filtered(now, before, camera, false)
}

/// How much of the picture what is `close` or far was shifted between two views at the most.
fn shifts_at(now: &Eye, before: &Eye, close: f32) -> f32 {
    [close, FAR].into_iter().map(|far| now.unseen_by(before, far).max(before.unseen_by(now, far))).fold(0.0, f32::max)
}

/// Whether camera shift exceeds `limit` against either the previous frame or the last kept fog frame.
fn shifts_past_at(now: Option<Eye>, before: Option<Eye>, kept: Option<Eye>, close: f32, limit: f32) -> bool {
    now.zip(before).is_none_or(|(now, before)| shifts_at(&now, &before, close) > limit)
        || now.zip(kept).is_some_and(|(now, kept)| shifts_at(&now, &kept, close) > limit)
}

#[cfg(test)]
fn shifts(now: &Eye, before: &Eye) -> f32 {
    shifts_at(now, before, CLOSE)
}

#[cfg(test)]
fn shifts_past(now: Option<Eye>, before: Option<Eye>, kept: Option<Eye>) -> bool {
    shifts_past_at(now, before, kept, CLOSE, SHIFT)
}

/// From when to when the sun outshines ordinary headlights in the open air (hours of the title's clock; the sun rises at 6 and sets at 18).
const DAY: std::ops::Range<i32> = 8..18;

/// Whether ordinary headlights in the air are not to be seen trailing: by day, outdoors, without rain or heavy fog, and with speed rests wholly on (`speed_t`).
fn unseen_by_day(hour: i32, dense_air: bool, indoors: bool, speed_t: f32) -> bool {
    speed_t >= 1.0 && !dense_air && !indoors && DAY.contains(&hour)
}

/// Whether ordinary headlights in the open air are washed out by bright midday sun even at walking/fighting speeds ([`super::parts::FOG_DAY_REST`]):
/// outdoors (`INDOORS < 0.25`), dry and clear (not raining or foggy), between 08:00 and 18:00. Sweeping searchlights (`>= 80 m`) and new lamps still wake fog.
fn unseen_by_day_walk(hour: i32, dense_air: bool, outdoors: bool) -> bool {
    outdoors && is_day_and_dry_at(hour, dense_air)
}

/// Pure check: whether the clock hour (`08:00..18:00`) and weather (`!dense_air`) allow daytime-only fog pacing ([`super::parts::FOG_DAY_REST`]).
pub(super) fn is_day_and_dry_at(hour: i32, dense_air: bool) -> bool {
    DAY.contains(&hour) && !dense_air
}

/// Whether the title's clock is in daytime (`08:00..18:00`) and the air is dry and clear (not raining or heavily foggy, honoring forced weather).
///
/// # Safety
/// On the thread of the title's update, after [`is_there`] found the clock and weather addresses.
pub(super) unsafe fn is_day_and_dry(title: Title) -> bool {
    CLOCK.get().is_some_and(|at| {
        // SAFETY: by contract, `at + HOUR` is the title's clock hour.
        let hour: i32 = unsafe { title.read(at + HOUR) };
        is_day_and_dry_at(hour, super::rain::is_raining_or_foggy_effective(title.0))
    })
}

/// Pure driving-speed daytime headlight suppression decision (`speed_t >= 1.0`): when `drive_outdoors` is true
/// ([`super::parts::FOG_DRIVE_OUTDOORS`]), uses `outdoors_by_share` (`INDOORS < 0.25`) and forced-weather precedence (`dense_effective`) so non-zero
/// exterior `ROOM` values and stale rainy cycle slots behind forced clear weather do not keep `fog_drive` at 0 %.
fn drive_day_skip(hour: i32, speed_t: f32, drive_outdoors: bool, outdoors_by_share: bool, is_indoors: bool, dense_raw: bool, dense_effective: bool) -> bool {
    if drive_outdoors {
        outdoors_by_share && unseen_by_day(hour, dense_effective, false, speed_t)
    } else {
        !is_indoors && unseen_by_day(hour, dense_raw, false, speed_t)
    }
}

/// Whether any lamp moved further than [`STEP`] since either the previous frame or the last kept fog frame.
fn lamp_moves_since_with(now: &[Lamp], before: &[Lamp], kept: &[Lamp], camera: Place, day_skip: bool) -> bool {
    one_moves_filtered(now, before, camera, day_skip) || (!kept.is_empty() && one_moves_filtered(now, kept, camera, day_skip))
}

#[cfg(test)]
fn lamp_moves_since(now: &[Lamp], before: &[Lamp], kept: &[Lamp], camera: Place) -> bool {
    lamp_moves_since_with(now, before, kept, camera, false)
}

/// Which weathers there are, and how far the one has gone over into the other.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Sky {
    kinds: [i32; 5],
    blended: f32,
}

impl Sky {
    /// Whether it is another one. (From one into the next it goes evenly, over many seconds: that is none.)
    fn is_another(&self, before: &Sky) -> bool {
        self.kinds != before.kinds || (self.blended - before.blended).abs() > BLENDS
    }
}

/// Where the title has it: five numbers of weathers, and the share.
static WEATHER: OnceLock<([usize; 5], usize)> = OnceLock::new();

/// Where the title's clock is (weekday, day, month, year, hour, minute, second).
static CLOCK: OnceLock<usize> = OnceLock::new();
const HOUR: usize = 16;

/// What the last frame leaves for the next.
pub(super) struct Trails {
    light: Light,
    sky: Option<Sky>,
    eye: Option<Eye>,
    kept_eye: Option<Eye>,
    looked: bool,
    before: Vec<Lamp>,
    kept_lamps: Vec<Lamp>,
    now: Vec<Lamp>,
}

impl Trails {
    pub(super) const fn new() -> Trails {
        Trails { light: Light::new(), sky: None, eye: None, kept_eye: None, looked: false, before: Vec::new(), kept_lamps: Vec::new(), now: Vec::new() }
    }

    /// Records this frame's camera and lamps as the kept-fog baseline (`kept = true` on `Keeps`, `false` on `Runs`), so multiple consecutive rested frames at
    /// >60 fps cannot accumulate camera or lamp drift past [`SHIFT`] or [`STEP`].
    pub(super) fn note_made(&mut self, kept: bool) {
        if kept {
            self.kept_eye = self.eye;
            self.kept_lamps.clear();
            self.kept_lamps.extend_from_slice(&self.now);
        } else {
            self.kept_eye = None;
            self.kept_lamps.clear();
        }
    }

    /// What is different from the frame before, why the fog would trail if that is no other light as a whole, and whether daytime moving-headlight
    /// suppression was active in this frame. `look`: whether it could rest at all; else only what costs nothing is looked at.
    ///
    /// # Safety
    /// On the thread of the title's update, and [`is_there`] found everything in its place.
    pub(super) unsafe fn look(&mut self, title: Title, look: bool, speed_t: f32, day_walk: bool, drive_outdoors: bool) -> (Change, Option<Why>, bool) {
        let by_rooms = super::parts::REST_BY_ROOMS.on() || speed_t > 0.0 || day_walk;
        // SAFETY: by contract.
        let (change, eye, sky) = unsafe { (self.light.changes_by(title, look, by_rooms), Eye::of(title), sky(title)) };
        let before = std::mem::replace(&mut self.sky, sky);
        let another = sky.zip(before).is_some_and(|(now, before)| now.is_another(&before));
        let before = std::mem::replace(&mut self.eye, eye);
        let (close, limit) = super::motion_rest::fog_limits(speed_t);
        // (Without a camera to tell by nothing is carried anywhere.)
        let view = shifts_past_at(eye, before, self.kept_eye, close, limit);
        // SAFETY: a number of the title's own clock, in its data, by the table of this build.
        let day_skip = look
            && if day_walk {
                self.light.outdoors_by_share()
                    && CLOCK.get().is_some_and(|at| {
                        let hour: i32 = unsafe { title.read(at + HOUR) };
                        DAY.contains(&hour) && unseen_by_day_walk(hour, super::rain::is_raining_or_foggy_effective(title.0), true)
                    })
            } else {
                speed_t >= 1.0
                    && if drive_outdoors { self.light.outdoors_by_share() } else { !self.light.is_indoors() }
                    && CLOCK.get().is_some_and(|at| {
                        let hour: i32 = unsafe { title.read(at + HOUR) };
                        if !DAY.contains(&hour) {
                            return false;
                        }
                        let dense = if drive_outdoors {
                            super::rain::is_raining_or_foggy_effective(title.0)
                        } else {
                            super::rain::is_raining_or_foggy(title.0)
                        };
                        drive_day_skip(hour, speed_t, drive_outdoors, true, false, dense, dense)
                    })
            };
        // SAFETY: by contract.
        let moves = unsafe { self.one_moves(title, look, day_skip) };
        let (change, why) = said(if another { Change::Whole } else { change }, look && moves, look && view);
        (change, why, day_skip)
    }

    /// # Safety
    /// As [`Trails::look`].
    unsafe fn one_moves(&mut self, title: Title, look: bool, day_skip: bool) -> bool {
        std::mem::swap(&mut self.before, &mut self.now);
        self.now.clear();
        let looked = std::mem::replace(&mut self.looked, look);
        // SAFETY: by contract.
        let (lamps, count) = unsafe { (title.read::<usize>(LAMPS), title.read::<u32>(LAMPS_COUNT) as usize) };
        if !look || lamps == 0 {
            return false;
        }
        // SAFETY: by contract; one of the two cameras.
        let camera: Place = unsafe { title.read(CAMERAS + (title.read::<u32>(CAMERA_IN_USE) & 1) as usize * CAMERA + CAMERA_PLACE) };
        for at in (0..count.min(MOST_LAMPS)).map(|n| lamps + n * LAMP) {
            // SAFETY: a lamp of the title's list, which has room for so many.
            let lamp = unsafe {
                Lamp {
                    place: (at as *const Place).read_volatile(),
                    aims: ((at + AIMS) as *const Place).read_volatile(),
                    reach: ((at + REACH) as *const f32).read_volatile(),
                    cone: ((at + KIND) as *const u32).read_volatile() == CONE,
                }
            };
            if lamp.reach >= LEAST_REACH && within(lamp.place, camera, LOOKED_AT) {
                self.now.push(lamp);
            }
        }
        looked && lamp_moves_since_with(&self.now, &self.before, &self.kept_lamps, camera, day_skip)
    }
}

/// One answer of all of it.
fn said(change: Change, moves: bool, view: bool) -> (Change, Option<Why>) {
    let why = match change {
        Change::Whole => return (Change::Whole, None),
        Change::Lamp => Some(Why::Comes),
        Change::Nothing if moves => Some(Why::Moves),
        Change::Nothing => view.then_some(Why::View),
    };
    (if why.is_some() { Change::Lamp } else { Change::Nothing }, why)
}

/// # Safety
/// As [`Trails::look`].
unsafe fn sky(title: Title) -> Option<Sky> {
    let (kinds, blended) = WEATHER.get()?;
    // SAFETY: numbers of the title's own weather, in its data, by the table of this build.
    unsafe { Some(Sky { kinds: kinds.map(|at| title.read(at)), blended: title.read(*blended) }) }
}

/// Whether all that is read here is where it should be.
///
/// # Safety
/// The program is mapped at `base`.
pub(super) unsafe fn is_there(base: usize) -> Result<(), String> {
    // SAFETY: by contract.
    unsafe { light_is_there(base) }?;
    // SAFETY: code of the program mapped at `base`, by contract.
    let code = |rva: usize, len: usize| unsafe { std::slice::from_raw_parts((base + rva) as *const u8, len) };
    if let Some((rva, _)) = CODE.iter().find(|(rva, bytes)| code(*rva, bytes.len()) != *bytes) {
        return Err(format!("+{rva:#x} is not the code expected"));
    }
    let globals = super::places()?.weather.ok_or("nothing is known of this build's weather")?.globals;
    let kinds = [globals.over_type_idx, globals.force_type_idx, globals.override_type_idx, globals.script_trans_prev, globals.script_trans_next];
    let _ = WEATHER.set((kinds, globals.transition_frac));
    let _ = CLOCK.set(globals.clock);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::gather_rest::looking;
    use super::*;

    const FRAME: f32 = 1.0 / 60.0;
    const CAMERA_AT: Place = [0.0, 0.0, 1.6];

    #[test]
    fn by_day_at_speed_alone_a_lamp_that_moves_does_not_wake_the_fog() {
        assert_eq!([6, 7, 8, 12, 16, 17, 18, 23].map(|hour| unseen_by_day(hour, false, false, 1.0)), [false, false, true, true, true, true, false, false]);
        assert!(!unseen_by_day(12, true, false, 1.0), "rain or heavy fog: cones are seen in it");
        assert!(!unseen_by_day(12, false, true, 1.0), "tunnel or garage: dark inside, cones are seen");
        assert!(!unseen_by_day(12, false, false, 0.9) && !unseen_by_day(12, false, false, 0.0), "standing and slow");
        // Ordinary car headlights are suppressed under day_skip, while a sweeping long-reach searchlight still wakes fog.
        let car = [lamp(10.0, 3.0)];
        assert!(!one_moves_filtered(&later(&car, 15.0 * FRAME), &car, CAMERA_AT, true));
        let heli = [Lamp { place: [10.0, 0.0, 20.0], aims: [0.0, 0.0, -1.0], reach: 100.0, cone: true }];
        let heli_next = [Lamp { aims: [0.05, 0.0, -0.9987], ..heli[0] }];
        assert!(one_moves_filtered(&heli_next, &heli, CAMERA_AT, true));
    }

    fn lamp(x: f32, y: f32) -> Lamp {
        Lamp { place: [x, y, 1.6], aims: [1.0, 0.0, 0.0], reach: 20.0, cone: true }
    }

    /// The same lamps a frame later, each `step` further along x.
    fn later(lamps: &[Lamp], step: f32) -> Vec<Lamp> {
        lamps.iter().map(|lamp| Lamp { place: [lamp.place[0] + step, lamp.place[1], lamp.place[2]], ..*lamp }).collect()
    }

    #[test]
    fn a_street_that_stands_still_does_not_trail_in_whatever_order_it_comes() {
        let street = [lamp(5.0, 3.0), lamp(5.0, 4.2), lamp(30.0, 3.0)];
        assert!(!one_moves(&street, &street, CAMERA_AT));
        assert!(!one_moves(&[street[2], street[0], street[1]], &street, CAMERA_AT));
        assert!(!one_moves(&[street[0], street[2]], &street[..1], CAMERA_AT), "one that comes is not one that moves");
        assert!(!one_moves(&[], &street, CAMERA_AT));
    }

    #[test]
    fn headlights_near_by_trail_and_far_off_they_do_not() {
        let pair = |x: f32| [lamp(x, 3.0), lamp(x, 4.2)];
        let at = |x: f32, speed: f32| one_moves(&later(&pair(x), speed * FRAME), &pair(x), CAMERA_AT);
        assert!(at(10.0, 10.0) && at(25.0, 10.0) && !at(40.0, 10.0), "a car in the town");
        assert!(at(55.0, 30.0), "a fast one further off");
        assert!(!at(10.0, 1.0), "one that rolls out of a gate");
        // The player's own, before the camera that goes with them.
        assert!(at(4.0, 5.0));
        // At twice the frames a step is half as long, and so is what trails.
        assert!(!one_moves(&later(&pair(20.0), 10.0 * FRAME / 2.0), &pair(20.0), CAMERA_AT));
    }

    #[test]
    fn a_lamp_that_only_turns_trails_by_the_end_of_its_cone() {
        let torch = lamp(8.0, 0.0);
        let turned = |angle: f32, cone: bool| (Lamp { aims: [angle.cos(), angle.sin(), 0.0], cone, ..torch }, Lamp { cone, ..torch });
        let trails = |(now, before): (Lamp, Lamp)| one_moves(&[now], &[before], CAMERA_AT);
        assert!(trails(turned(0.02, true)) && !trails(turned(0.001, true)));
        assert!(!trails(turned(0.5, false)), "a bulb has no cone");
    }

    #[test]
    fn what_is_close_may_be_shifted_a_little_by_a_turn_a_slide_or_a_drive() {
        let still = looking(0.0, [0.0; 3]);
        let shift = |yaw: f32, place: Place| shifts(&looking(yaw.to_degrees(), place), &still);
        assert_eq!(shift(0.0, [0.0; 3]), 0.0);
        // A walk ahead, and a slow look around.
        assert!(shift(0.0, [1.5 * FRAME, 0.0, 0.0]) < SHIFT && shift(0.3 * FRAME, [0.0; 3]) < SHIFT);
        // A quick turn, and a drive ahead or sideways.
        assert!(shift(3.0 * FRAME, [0.0; 3]) > SHIFT);
        assert!(shift(0.0, [20.0 * FRAME, 0.0, 0.0]) > SHIFT && shift(0.0, [0.0, 20.0 * FRAME, 0.0]) > SHIFT);
        // Back is as far as ahead.
        assert!(shift(0.0, [-20.0 * FRAME, 0.0, 0.0]) > SHIFT);
    }

    #[test]
    fn another_weather_is_another_light_and_one_that_goes_over_evenly_is_not() {
        let fair = Sky { kinds: [-1, 3, -1, -1, -1], blended: 0.4 };
        assert!(!fair.is_another(&fair) && !Sky { blended: 0.402, ..fair }.is_another(&fair));
        assert!(Sky { kinds: [-1, 7, -1, -1, -1], ..fair }.is_another(&fair));
        assert!(Sky { blended: 0.0, ..fair }.is_another(&fair), "the next pair of weathers begins");
    }

    #[test]
    fn the_whole_light_goes_before_all_and_each_reason_is_said_once() {
        assert_eq!(said(Change::Whole, true, true), (Change::Whole, None));
        assert_eq!(said(Change::Lamp, true, true), (Change::Lamp, Some(Why::Comes)));
        assert_eq!(said(Change::Nothing, true, true), (Change::Lamp, Some(Why::Moves)));
        assert_eq!(said(Change::Nothing, false, true), (Change::Lamp, Some(Why::View)));
        assert_eq!(said(Change::Nothing, false, false), (Change::Nothing, None));
    }

    #[test]
    fn cumulative_drift_across_rested_frames_wakes_fog() {
        // At 120 fps, two half-frame steps of a car at 15 m each stay below STEP (0.006), but together exceed STEP against the kept frame.
        let f0 = [lamp(15.0, 0.0)];
        let f1 = later(&f0, 0.08);
        let f2 = later(&f1, 0.08);
        assert!(!one_moves(&f1, &f0, CAMERA_AT) && !one_moves(&f2, &f1, CAMERA_AT));
        assert!(lamp_moves_since(&f2, &f1, &f0, CAMERA_AT));

        // Same for camera shift: two sub-SHIFT turns (0.5 deg each, ~0.0093 <= 0.015) accumulate past SHIFT (~0.0188 > 0.015) against the kept eye.
        let e0 = looking(0.0, [0.0; 3]);
        let e1 = looking(0.5, [0.0; 3]);
        let e2 = looking(1.0, [0.0; 3]);
        assert!(shifts(&e1, &e0) <= SHIFT && shifts(&e2, &e1) <= SHIFT && shifts(&e2, &e0) > SHIFT);
        assert!(!shifts_past(Some(e1), Some(e0), Some(e0)));
        assert!(shifts_past(Some(e2), Some(e1), Some(e0)));
    }

    #[test]
    fn fog_day_rest_skips_ordinary_headlights_while_walking_and_wakes_on_searchlights_night_rain_or_indoors() {
        assert_eq!([6, 7, 8, 12, 17, 18, 22].map(|h| unseen_by_day_walk(h, false, true)), [false, false, true, true, true, false, false]);
        assert!(!unseen_by_day_walk(12, true, true), "rain or heavy fog wakes fog");
        assert!(!unseen_by_day_walk(12, false, false), "indoors or doorway wakes fog");
        let car = [lamp(10.0, 3.0)];
        assert!(!one_moves_filtered(&later(&car, 12.0 * FRAME), &car, CAMERA_AT, unseen_by_day_walk(12, false, true)));
        assert!(one_moves_filtered(&later(&car, 12.0 * FRAME), &car, CAMERA_AT, unseen_by_day_walk(21, false, true)));
        let heli = [Lamp { place: [10.0, 0.0, 20.0], aims: [0.0, 0.0, -1.0], reach: 100.0, cone: true }];
        let heli_next = [Lamp { aims: [0.05, 0.0, -0.9987], ..heli[0] }];
        assert!(one_moves_filtered(&heli_next, &heli, CAMERA_AT, unseen_by_day_walk(12, false, true)));
    }

    #[test]
    fn fog_drive_outdoors_rescues_non_zero_exterior_room_and_stale_rain_cycle() {
        // Exterior street where ROOM != 0 (`is_indoors == true`) and stale cycle rain (`dense_raw == true`),
        // while `INDOORS < 0.25` (`outdoors_by_share == true`) and forced clear weather (`dense_effective == false`):
        assert!(!drive_day_skip(12, 1.0, false, true, true, true, false), "legacy fog_drive is locked out");
        assert!(drive_day_skip(12, 1.0, true, true, true, true, false), "fog_drive_outdoors rescues daytime driving");
        // Still respects walking/ramping (< 1.0), night, real rain/fog, and genuine interiors (`outdoors_by_share == false`).
        assert!(!drive_day_skip(12, 0.5, true, true, true, false, false), "ramping or walking");
        assert!(!drive_day_skip(21, 1.0, true, true, true, false, false), "night");
        assert!(!drive_day_skip(12, 1.0, true, true, false, true, true), "effective rain or fog");
        assert!(!drive_day_skip(12, 1.0, true, false, true, false, false), "tunnel or garage");
    }
}
