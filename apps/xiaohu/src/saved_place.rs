//! After a save of the player's own, or an autosave they asked for, is loaded, the player stands
//! where they saved (`XIAOHU_SAVED_PLACE`, off by default; `watch` only notes and says, `on` moves, `all` also
//! moves for saves made without this switch).
//!
//! What the title does with a save, from a trace of all native calls of its scripts (23 Dec 2026):
//! its own load first puts the player down at the very place of the save ([`OWN_PLACE`]). Half a
//! second later its scripts move the player to a spawn point near it ([`SPAWN`]), look for the
//! ground there and put the vehicle and the other character down. Then the picture is dark for
//! 2 s ([`DARK`]), and the scene with the tip shows for up to 8 s ([`OVER`]).
//!
//! So the title's own steps are all left to it, waits and vehicle included, and the player is put
//! back at the first moment of the dark ([`Trip`]): with the native the title used itself, held
//! there till the scene is over and let go on firm ground before the picture comes back. Not earlier: the scripts
//! ask for the ground at the spawn point and go on only with it.
//!
//! The place comes from `xiaohu_hle::saved_place`, which has it for exactly the bytes of the save
//! that was read. Whenever anything is not as it was at the save (the ground is not there or at
//! another height, another character, somebody sits in a vehicle, a mission is on, a script moves
//! the player as well) the player goes back to where the title had put them, or stays there.
//! A place under a roof, on a boat or in the water is none at all: only open, firm ground is.
//!
//! No script, no file and no save is touched. The hook is [`crate::script_natives`], in the one
//! build whose bytes are known; the natives are called from a script's own call of the frame
//! count, on the script thread, as a script would call them.

use std::f32::consts::{PI, TAU};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use xiaohu_hle::saved_place::{self as kept, Known, Loaded, Mode, Stand, told};

use crate::script_natives::Place;
use crate::test_drive::{
    COORDS, EXISTS, FRAME_COUNT, FREEZE, GROUND, HANDLER, Native, PLAYER_PED, RESET_CAMERA,
    SET_COORDS_AND_HEADING, Title, VEHICLE_OF, Words, float, native, point_of, vector,
};

type Handle = [u64; 2];
type Point = [f32; 3];

/// `(entity) -> radians`
const HEADING: Native = native(0x3C0_9ED0, 0x91D0_AAF8_3DCF_226A);
/// `(player) -> the number of the name of the character they play`
const CHARACTER: Native = native(0x450_0A90, 0x6BB6_83FC_651C_CE47);
/// `(ped) -> bool`: not in, on or on the way into anything that drives.
const ON_FOOT: Native = native(0x4BD_1280, 0x4C80_A64D_FE01_1982);
/// `(ped) -> bool`
const RAGDOLL: Native = native(0x4BD_1410, 0xA7E3_A4AA_B81B_1688);
/// `(entity) -> bool`
const IN_AIR: Native = native(0x3C0_E2C0, 0x31DA_83C1_E428_3C8E);
/// `() -> bool`: a mission is on.
const MISSION: Native = native(0x3E8_6CF0, 0xDDDB_538E_4C47_4272);
/// `(ped, bool) -> the building they are in`, 0 for none
const BUILDING: Native = native(0x446_9380, 0x9167_68C5_DC55_26AD);
/// `(entity) -> bool`: it hangs on another one.
const ATTACHED: Native = native(0x3C0_DC90, 0x40A6_3F48_1195_29C5);

const USED: [Native; 17] = [
    FRAME_COUNT,
    PLAYER_PED,
    EXISTS,
    COORDS,
    SET_COORDS_AND_HEADING,
    FREEZE,
    VEHICLE_OF,
    GROUND,
    RESET_CAMERA,
    HEADING,
    CHARACTER,
    ON_FOOT,
    RAGDOLL,
    IN_AIR,
    MISSION,
    BUILDING,
    ATTACHED,
];

/// The natives with which a script puts an entity somewhere: the one above and its three sisters.
const MOVERS: [u32; 4] = [0x3C1_35B0, 0x3C1_3640, 0x3C1_36D0, 0x3C1_3760];
/// The game's clock, and the picture's fade.
const CLOCK: u32 = 0x3E8_57D0;
const FADE: u32 = 0x3CD_6350;

/// The script that loads, and the shared one.
const LOADER: u32 = 0x17CA_1D94;
const SHARED: u32 = 0x08D1_7348;
/// The player is put down where the save has them.
const OWN_PLACE: Place = Place { script: LOADER, at: 0x1F_0AE8, native: 0x3C1_35B0 };
/// The player is moved to the spawn point.
const SPAWN: Place = Place { script: SHARED, at: 0x23_4DBB, native: 0x3C1_35B0 };
/// The dark before the scene begins; the scene begins; the scene is over (`crate::load_tip`).
const DARK: Place = Place { script: LOADER, at: 0x1A_6373, native: CLOCK };
const SCENE: Place = Place { script: LOADER, at: 0x1A_6530, native: CLOCK };
const OVER: Place = Place { script: LOADER, at: 0x1A_6170, native: FADE };

/// The player's place is looked at this often in play.
const LOOKS: Duration = Duration::from_millis(200);
/// The middle of a standing character is so far above the ground, give or take.
const HEIGHT: f32 = 1.0;
const HEIGHT_OFF: f32 = 0.35;
/// Nothing of the world may be above the place, up to this height.
const SKY: f32 = 100.0;
const SKY_OFF: f32 = 0.3;
/// A save that was read this long ago is not the one being loaded.
const READ_WITHIN: Duration = Duration::from_secs(300);
/// The dark has to come this soon after the load began.
const DARK_WITHIN: Duration = Duration::from_secs(180);
/// Nearer than this the title's place is as good.
const SAME: f32 = 1.5;
/// The ground has to be at the height it had at the save.
const GROUND_OFF: f32 = 0.15;
/// The same for a place of the title's own, of which only the character's height is known.
const GROUND_OFF_OWN: f32 = 0.5;
/// The same for a place on the way of somebody who walked, between two looks at them.
const GROUND_OFF_WALK: f32 = 0.35;
/// The ground has to be there so many frames in a row.
const GROUND_FRAMES: u32 = 5;
/// The scene has to be over within this time, else something is not as known.
const SCENE_MOST: Duration = Duration::from_secs(60);
/// Right after the scene the title loads the world round its own place once more (0.1 s in the
/// trace), and it lets the picture come 1.9 s after it. In between the player is let go or goes
/// back, as the title's place is loaded just then.
const AFTER_SCENE: Duration = Duration::from_millis(500);
const AFTER_SCENE_MOST: Duration = Duration::from_millis(1_700);
/// On the way back the ground is waited for this long.
const BACK_MOST: Duration = Duration::from_secs(10);
/// So long after they were let go the player has to stand there still.
const STANDS: Duration = Duration::from_millis(1_500);
/// The title moves nobody further out than this.
const EDGE: f32 = 16_000.0;

/// Two reasons of [`World::free`] that are the title's own doing: then it goes on as it likes.
const MISSION_ON: &str = "in a mission";
const IN_VEHICLE: &str = "in a vehicle";

/// What is needed of the title.
trait World {
    fn player(&self) -> Option<Handle>;
    fn at(&self, ped: Handle) -> Point;
    fn heading(&self, ped: Handle) -> f32;
    fn character(&self) -> u32;
    /// No mission, on foot, not falling; else why not. (Water is told by the ground: none of it a
    /// metre below the middle of the body. The natives taken for "in water" ask other things.)
    fn free(&self, ped: Handle) -> Result<(), &'static str>;
    /// In a building, or hanging on something that may move.
    fn bound(&self, ped: Handle) -> bool;
    /// The height of the ground below `at`; none: not loaded.
    fn ground(&self, at: Point) -> Option<f32>;
    fn place(&self, ped: Handle, at: Point, heading: f32);
    /// Nothing moves a held character but [`World::place`].
    fn hold(&self, ped: Handle, held: bool);
    fn look_ahead(&self);
}

impl World for Title {
    fn player(&self) -> Option<Handle> {
        self.entity(PLAYER_PED, &[])
    }

    fn at(&self, [a, b]: Handle) -> Point {
        point_of(self.call(COORDS, &[a, b, 1], 2))
    }

    fn heading(&self, ped: Handle) -> f32 {
        f32::from_bits(self.call(HEADING, &ped, 1)[0] as u32)
    }

    fn character(&self) -> u32 {
        self.call(CHARACTER, &[0], 1)[0] as u32
    }

    fn free(&self, ped: Handle) -> Result<(), &'static str> {
        let says = |native| self.call(native, &ped, 1)[0] as u8 != 0;
        if self.call(MISSION, &[], 1)[0] as u8 != 0 {
            Err(MISSION_ON)
        } else if !says(ON_FOOT) || self.entity(VEHICLE_OF, &[ped[0], ped[1], 0]).is_some() {
            Err(IN_VEHICLE)
        } else if says(IN_AIR) || says(RAGDOLL) {
            Err("in the air or on the way to the ground")
        } else {
            Ok(())
        }
    }

    fn bound(&self, [a, b]: Handle) -> bool {
        self.call(BUILDING, &[a, b, 0], 1)[0] as u32 != 0
            || self.call(ATTACHED, &[a, b], 1)[0] as u8 != 0
    }

    fn ground(&self, at: Point) -> Option<f32> {
        let [x, y] = vector(at);
        let (mut height, mut normal) = (0.0f32, Words([0; 16]));
        let args = [x, y, (&raw mut height) as u64, normal.0.as_mut_ptr() as u64];
        (self.call(GROUND, &args, 1)[0] as u8 != 0 && height.is_finite()).then_some(height)
    }

    fn place(&self, [a, b]: Handle, at: Point, heading: f32) {
        let [x, y] = vector(at);
        self.call(SET_COORDS_AND_HEADING, &[a, b, x, y, float(heading), 0, 0, 0], 0);
    }

    fn hold(&self, [a, b]: Handle, held: bool) {
        self.call(FREEZE, &[a, b, u64::from(held)], 0);
    }

    fn look_ahead(&self) {
        self.call(RESET_CAMERA, &[], 0);
    }
}

/// Where the player stands now, or why nobody could be put back there.
fn stand(world: &impl World, ped: Handle) -> Result<Stand, &'static str> {
    world.free(ped)?;
    if world.bound(ped) {
        return Err("in a building or holding on to something");
    }
    let at = world.at(ped);
    if !at.iter().all(|v| v.is_finite() && v.abs() < EDGE) {
        return Err("the place cannot be read");
    }
    // Only the world's own ground counts: on a boat, a train or a roof of a car it is further down.
    let ground = world.ground(at).filter(|g| (at[2] - g - HEIGHT).abs() <= HEIGHT_OFF);
    let ground = ground.ok_or("not standing on the ground")?;
    if !open(world, at, ground) {
        return Err("under a roof");
    }
    Ok(Stand {
        at,
        heading: world.heading(ped),
        ground,
        character: world.character(),
    })
}

/// Whether the place is under the open sky: from high above, its ground is the first thing below.
fn open(world: &impl World, [x, y, z]: Point, ground: f32) -> bool {
    let first = world.ground([x, y, z + SKY]);
    first.is_some_and(|g| (g - ground).abs() <= SKY_OFF)
}

fn flat(a: Point, b: Point) -> f32 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

fn point([x, y, z]: Point) -> String {
    format!("{x:.2} {y:.2} {z:.2}")
}

/// What a script did just now that matters here.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Heard {
    Own(Point, f32),
    Spawn(Point),
    /// The player was put somewhere from another place in the scripts.
    Moved(Point),
    /// The dark or, at the latest, the scene has begun.
    Dark,
    Over,
}

/// The load the title is at.
#[derive(Clone, Debug)]
struct Load {
    save: Loaded,
    since: Duration,
    own: Option<(Point, f32)>,
    /// Where the title has put them since, last.
    spawned: Option<Point>,
}

/// Somebody held at a place until its ground is there.
#[derive(Clone, Debug)]
struct Arrival {
    ped: Handle,
    to: Stand,
    ground_off: f32,
    /// Where the title had put them.
    home: (Point, f32),
    since: Duration,
    /// The loading scene is over since.
    over: Option<Duration>,
    frames: u32,
}

#[derive(Default)]
enum Trip {
    #[default]
    None,
    Loads(Load),
    Arrives(Arrival),
    /// Let go; is it still all right?
    Stands(Arrival),
    /// Back to where the title had put them.
    Returns(Arrival),
}

type Say<'a> = &'a mut dyn FnMut(String);

impl Trip {
    /// `read` gives the save the title read last.
    fn hear(
        &mut self,
        heard: Heard,
        now: Duration,
        mode: Mode,
        world: &impl World,
        read: impl FnOnce() -> Option<Loaded>,
        say: Say,
    ) {
        match (heard, &mut *self) {
            (Heard::Own(..) | Heard::Spawn(_), Trip::None) => {
                // Without a save just read this is no load (a new game, a script of its own).
                let Some(save) = read().filter(|s| s.at.elapsed() <= READ_WITHIN) else {
                    return;
                };
                kept::forget();
                let mut load = Load { save, since: now, own: None, spawned: None };
                load.note(heard);
                *self = Trip::Loads(load);
            }
            (Heard::Own(..) | Heard::Spawn(_) | Heard::Moved(_), Trip::Loads(load)) => load.note(heard),
            (Heard::Dark, Trip::Loads(load)) if load.spawned.is_some() => {
                let load = load.clone();
                *self = load.leave(now, mode, world, say);
            }
            // The title or a script wants the player somewhere else: that goes before.
            (
                Heard::Own(to, _) | Heard::Spawn(to) | Heard::Moved(to),
                Trip::Arrives(a) | Trip::Stands(a) | Trip::Returns(a),
            ) => {
                world.hold(a.ped, false);
                say(format!("saved place: LEFT to the title: a script moved the player to {}", point(to)));
                *self = Trip::None;
            }
            (Heard::Over, Trip::Arrives(a)) => {
                // The title now loads round its own place: the ground has to show itself anew.
                a.over.get_or_insert(now);
                a.frames = 0;
            }
            _ => {}
        }
    }

    /// Once a frame.
    fn tick(&mut self, now: Duration, world: &impl World, say: Say) {
        let ped = match self {
            Trip::None => return,
            Trip::Loads(load) => {
                if now.saturating_sub(load.since) > DARK_WITHIN {
                    say("saved place: NOT USED: the load did not go as known, no loading scene came".into());
                    *self = Trip::None;
                }
                return;
            }
            Trip::Arrives(a) | Trip::Stands(a) | Trip::Returns(a) => a.ped,
        };
        if world.player() != Some(ped) {
            world.hold(ped, false);
            say("saved place: LEFT to the title: the player is somebody else now".into());
            *self = Trip::None;
            return;
        }
        if let Err(why @ (MISSION_ON | IN_VEHICLE)) = world.free(ped) {
            world.hold(ped, false);
            say(format!("saved place: LEFT to the title: the player is {why} now"));
            *self = Trip::None;
            return;
        }
        *self = match std::mem::take(self) {
            Trip::Arrives(mut a) => {
                let after = a.over.map(|over| now.saturating_sub(over));
                if a.grounded(world) && after.is_some_and(|after| after >= AFTER_SCENE) {
                    let ground = world.ground(a.to.at).unwrap_or(a.to.ground);
                    if open(world, a.to.at, ground) {
                        world.hold(ped, false);
                        world.look_ahead();
                        a.since = now;
                        Trip::Stands(a)
                    } else {
                        a.back("it is under a roof", now, world, say)
                    }
                } else if after.is_some_and(|after| after > AFTER_SCENE_MOST) {
                    a.back("its ground did not come in time", now, world, say)
                } else if after.is_none() && now.saturating_sub(a.since) > SCENE_MOST {
                    a.back("the loading scene did not end", now, world, say)
                } else {
                    Trip::Arrives(a)
                }
            }
            Trip::Stands(a) => {
                if now.saturating_sub(a.since) < STANDS {
                    Trip::Stands(a)
                } else {
                    a.judge(now, world, say)
                }
            }
            Trip::Returns(mut a) => {
                let ground = a.grounded(world);
                if ground || now.saturating_sub(a.since) > BACK_MOST {
                    world.hold(ped, false);
                    say(format!(
                        "saved place: back at the title's place {}{}",
                        point(a.to.at),
                        if ground { "" } else { ", though its ground was not seen" }
                    ));
                    Trip::None
                } else {
                    Trip::Returns(a)
                }
            }
            other => other,
        };
    }
}

impl Load {
    fn note(&mut self, heard: Heard) {
        match heard {
            Heard::Own(at, heading) => self.own = Some((at, heading)),
            Heard::Spawn(to) => self.spawned = Some(to),
            Heard::Moved(to) if self.spawned.is_some() => self.spawned = Some(to),
            _ => {}
        }
    }

    /// The place to go to, and how exactly its ground is known.
    fn aim(&self, mode: Mode, world: &impl World) -> Result<(Stand, f32), String> {
        match (&self.save.known, self.own) {
            (Known::Stand(to), _) => Ok((*to, GROUND_OFF)),
            // The save has the very place, the looks have what is not in it.
            (Known::Trail(places), Some((at, _))) => {
                let off = |s: &Stand| flat(s.at, at).hypot(s.at[2] - at[2]);
                let near = places.iter().min_by(|a, b| off(a).total_cmp(&off(b)));
                let near = near
                    .filter(|s| off(s) <= SAME)
                    .ok_or("they were seen nowhere near the place of the save")?;
                let ground = near.ground + at[2] - near.at[2];
                Ok((Stand { at, ground, ..*near }, GROUND_OFF_WALK))
            }
            (Known::Trail(_), None) => Err("the place in the save was not seen".into()),
            (Known::None(why), _) => Err(format!("at the save: {why}")),
            (Known::NoFile, Some((at, heading))) if mode == Mode::All => {
                let ground = at[2] - HEIGHT;
                Ok((Stand { at, heading, ground, character: world.character() }, GROUND_OFF_OWN))
            }
            (Known::NoFile, _) => Err("no place was kept for this save".into()),
        }
    }

    /// The dark has come: puts the player where they saved, if nothing speaks against it.
    fn leave(self, now: Duration, mode: Mode, world: &impl World, say: Say) -> Trip {
        let own = self.own.map_or("not seen".to_owned(), |(at, _)| point(at));
        let slot = &self.save.slot;
        let mut stay = |why: &str| {
            say(format!("saved place: NOT USED for {slot}: {why} (the title's load began at {own})"));
            Trip::None
        };
        let (to, ground_off) = match self.aim(mode, world) {
            Ok(aim) => aim,
            Err(why) => return stay(&why),
        };
        let numbers = [to.at[0], to.at[1], to.at[2], to.heading, to.ground];
        if !numbers.iter().all(|v| v.is_finite() && v.abs() < EDGE) {
            return stay("the place is out of the world");
        }
        let Some(ped) = world.player() else {
            return stay("there is no player");
        };
        // Only a mission or a vehicle counts here. Whether they swim or fall just now says nothing:
        // the world round the title's place is not there yet, and by the sea (a house on stilts, a
        // jetty) they are in the water until the deck is.
        let free = world.free(ped);
        if let Err(why @ (MISSION_ON | IN_VEHICLE)) = free {
            return stay(&format!("the title has the player {why}"));
        }
        if world.character() != to.character {
            return stay("another character than at the save");
        }
        // The save has the place too, and the title's load begins there: the two must agree.
        let agrees = |(at, _): (Point, f32)| {
            flat(at, to.at) <= SAME && (at[2] - to.at[2]).abs() <= SAME
        };
        if !self.own.is_some_and(agrees) {
            return stay("the title's load did not begin at the place that was kept");
        }
        // Back means where the title put them, not where they sank to.
        let home = match (free, self.spawned) {
            (Err(_), Some(at)) => (at, world.heading(ped)),
            _ => (world.at(ped), world.heading(ped)),
        };
        let away = flat(home.0, to.at);
        if away <= SAME && (home.0[2] - to.at[2]).abs() <= SAME {
            return stay("the title's place is the same");
        }
        let from = format!(
            "{slot}: from the title's place {} by {away:.1} m to {} (the title's load began at {own})",
            point(home.0),
            told(&to)
        );
        if mode == Mode::Watch {
            say(format!("saved place: WOULD MOVE for {from}"));
            return Trip::None;
        }
        say(format!("saved place: MOVES for {from}"));
        world.hold(ped, true);
        world.place(ped, to.at, to.heading);
        world.look_ahead();
        Trip::Arrives(Arrival { ped, to, ground_off, home, since: now, over: None, frames: 0 })
    }
}

impl Arrival {
    /// Whether the ground has been there, at its height, for some frames.
    fn grounded(&mut self, world: &impl World) -> bool {
        let there = world.ground(self.to.at);
        let right = there.is_some_and(|g| (g - self.to.ground).abs() <= self.ground_off);
        self.frames = if right { self.frames + 1 } else { 0 };
        self.frames >= GROUND_FRAMES
    }

    /// The player was let go a moment ago: do they stand there?
    fn judge(self, now: Duration, world: &impl World, say: Say) -> Trip {
        let at = world.at(self.ped);
        // They may have walked a few steps by now, if the scene was short.
        let near = flat(at, self.to.at) <= 6.0 && (at[2] - self.to.at[2]).abs() <= 1.0;
        match world.free(self.ped) {
            Ok(()) if near => {
                let turned = (world.heading(self.ped) - self.to.heading + PI).rem_euclid(TAU) - PI;
                say(format!(
                    "saved place: STANDS where they saved: {}, {turned:.2} rad off the heading",
                    point(at)
                ));
                Trip::None
            }
            // Nobody walks that far in this time: the title has them in a scene of its own.
            Ok(()) if flat(at, self.to.at) > 30.0 => {
                say(format!("saved place: LEFT to the title: the player is at {} now", point(at)));
                Trip::None
            }
            Ok(()) => self.back(&format!("the player did not stay there but is at {}", point(at)), now, world, say),
            Err(why) => self.back(why, now, world, say),
        }
    }

    fn back(self, why: &str, now: Duration, world: &impl World, say: Say) -> Trip {
        let (at, heading) = self.home;
        say(format!("saved place: GOES BACK to the title's place {}: {why}", point(at)));
        world.hold(self.ped, true);
        world.place(self.ped, at, heading);
        world.look_ahead();
        let to = Stand { at, heading, ground: at[2] - HEIGHT, ..self.to };
        Trip::Returns(Arrival { to, ground_off: GROUND_OFF_OWN, since: now, frames: 0, ..self })
    }
}

struct Running {
    title: Title,
    trip: Trip,
    began: Instant,
    frame: u64,
    looked: Duration,
}

/// The hook is in and the switch asks for it.
static ON: AtomicBool = AtomicBool::new(false);
/// A load is on its way, so the clock and the fade matter too.
static BUSY: AtomicBool = AtomicBool::new(false);
static RUNNING: OnceLock<Mutex<Running>> = OnceLock::new();

/// Whether calls of the native at title+`native` are to come to [`called`].
pub(crate) fn wants(native: usize) -> bool {
    if !ON.load(Relaxed) {
        return false;
    }
    native == FRAME_COUNT.at
        || MOVERS.iter().any(|&mover| mover as usize == native)
        || (native == CLOCK as usize || native == FADE as usize) && BUSY.load(Relaxed)
}

/// What the call at `place` means, if it moved the player or is one of the known places.
fn heard(place: Place, args: [u64; 5], is_player: impl FnOnce(Handle) -> bool) -> Option<Heard> {
    match place {
        DARK | SCENE => return Some(Heard::Dark),
        OVER => return Some(Heard::Over),
        _ if !MOVERS.contains(&place.native) => return None,
        _ => {}
    }
    let [a, b, x, y, heading] = args;
    if !is_player([a, b]) {
        return None;
    }
    let to = point_of([x, y]);
    Some(match place {
        OWN_PLACE => Heard::Own(to, f32::from_bits(heading as u32)),
        SPAWN => Heard::Spawn(to),
        _ => Heard::Moved(to),
    })
}

/// A script called one of [`wants`]' natives with `args` and has its `answer`. On the title's
/// script thread, between two steps of that script.
pub(crate) fn called(place: Place, args: [u64; 5], answer: Option<u64>) {
    let Some(mut running) = RUNNING.get().and_then(|r| r.try_lock().ok()) else {
        return;
    };
    let Running { title, trip, began, frame, looked } = &mut *running;
    let title = &*title;
    let now = began.elapsed();
    let say = &mut |line: String| tracing::info!("{line}");
    if place.native as usize == FRAME_COUNT.at {
        let Some(count) = answer.filter(|&count| count != *frame) else {
            return;
        };
        *frame = count;
        trip.tick(now, title, say);
        if matches!(trip, Trip::None) && now.saturating_sub(*looked) >= LOOKS {
            *looked = now;
            kept::stands(match title.player() {
                Some(ped) => stand(title, ped),
                None => Err("there is no player"),
            });
        }
    } else if let Some(heard) = heard(place, args, |ped| title.player() == Some(ped)) {
        trip.hear(heard, now, kept::mode(), title, kept::take_loaded, say);
    }
    BUSY.store(!matches!(trip, Trip::None), Relaxed);
}

/// Whether the switch wants the hook. Call before the title runs.
///
/// # Safety
/// `base` is the mapped title image; it is read only if this is the `known_build`.
pub(crate) unsafe fn asked(base: usize, known_build: bool) -> bool {
    let set = |name| std::env::var(name).ok().filter(|v: &String| !v.trim().is_empty());
    let raw = set("XIAOHU_SAVED_PLACE").or_else(|| set("VICTORY_SAVED_PLACE"));
    let own = || if xiaohu_core::menu_defaults::SAVED_PLACE { "on" } else { "off" }.to_owned();
    let raw = raw.unwrap_or_else(own);
    let mode = Mode::parse(&raw).unwrap_or_else(|| {
        tracing::warn!("saved place: XIAOHU_SAVED_PLACE={raw:?} is not off, watch, on or all: off");
        Mode::Off
    });
    if mode == Mode::Off {
        return false;
    }
    if !known_build {
        tracing::info!("saved place (XIAOHU_SAVED_PLACE): not known for this build, off");
        return false;
    }
    // SAFETY: code of the mapped image of the build whose addresses these are.
    let code = |n: &Native| unsafe {
        std::slice::from_raw_parts((base + n.at) as *const u8, HANDLER)
    };
    if let Some(other) = USED.iter().find(|n| !n.is_itself(code(n))) {
        tracing::warn!("saved place: off: title+{:#x} is not the native it should be", other.at);
        return false;
    }
    let folder = xiaohu_hle::runtime::title().saves().with_file_name("save-places");
    tracing::info!(?mode, folder = %folder.display(), "saved place: asked for (XIAOHU_SAVED_PLACE)");
    kept::start(mode, folder, base);
    RUNNING
        .set(Mutex::new(Running {
            title: Title { base },
            trip: Trip::None,
            began: Instant::now(),
            frame: u64::MAX,
            looked: Duration::ZERO,
        }))
        .is_ok()
}

/// The hook is in its place.
pub(crate) fn ready() {
    ON.store(RUNNING.get().is_some(), Relaxed);
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;

    const PED: Handle = [0x4F26, 0x0002_0003];
    const JASON: u32 = 0x257E_5BAC;
    const SAVED: Stand =
        Stand { at: [-2356.86, -5706.05, 3.27], heading: 1.75, ground: 2.27, character: JASON };
    const SPAWN_AT: Point = [-2394.40, -5664.89, 3.79];

    /// A title with ground at the spawn point, and at the saved place once `loaded`.
    struct Fake {
        at: Cell<Point>,
        heading: Cell<f32>,
        held: Cell<bool>,
        loaded: Cell<bool>,
        ground: Cell<f32>,
        /// Everything is under a roof 5 m up.
        roof: Cell<bool>,
        character: Cell<u32>,
        free: Cell<Result<(), &'static str>>,
        bound: Cell<bool>,
        places: RefCell<Vec<Point>>,
    }

    impl Fake {
        fn new() -> Fake {
            Fake {
                at: Cell::new(SPAWN_AT),
                heading: Cell::new(0.0),
                held: Cell::new(false),
                loaded: Cell::new(false),
                ground: Cell::new(SAVED.ground),
                roof: Cell::new(false),
                character: Cell::new(JASON),
                free: Cell::new(Ok(())),
                bound: Cell::new(false),
                places: RefCell::default(),
            }
        }
    }

    impl World for Fake {
        fn player(&self) -> Option<Handle> {
            Some(PED)
        }
        fn at(&self, _: Handle) -> Point {
            self.at.get()
        }
        fn heading(&self, _: Handle) -> f32 {
            self.heading.get()
        }
        fn character(&self) -> u32 {
            self.character.get()
        }
        fn free(&self, _: Handle) -> Result<(), &'static str> {
            self.free.get()
        }
        fn bound(&self, _: Handle) -> bool {
            self.bound.get()
        }
        fn ground(&self, at: Point) -> Option<f32> {
            if self.roof.get() && at[2] > 20.0 {
                Some(8.0)
            } else if flat(at, SPAWN_AT) < 5.0 {
                Some(SPAWN_AT[2] - HEIGHT)
            } else {
                self.loaded.get().then(|| self.ground.get())
            }
        }
        fn place(&self, _: Handle, at: Point, heading: f32) {
            assert!(self.held.get(), "moved while not held");
            self.at.set(at);
            self.heading.set(heading);
            self.places.borrow_mut().push(at);
        }
        fn hold(&self, _: Handle, held: bool) {
            self.held.set(held);
        }
        fn look_ahead(&self) {}
    }

    struct Run {
        world: Fake,
        trip: Trip,
        ms: u64,
        mode: Mode,
        known: Known,
        said: Vec<String>,
    }

    impl Run {
        fn new(mode: Mode, known: Known) -> Run {
            Run { world: Fake::new(), trip: Trip::None, ms: 0, mode, known, said: Vec::new() }
        }

        fn hear(&mut self, heard: Heard) {
            let save = Loaded { slot: "SARC0003".into(), known: self.known.clone(), at: Instant::now() };
            let now = Duration::from_millis(self.ms);
            let said = &mut self.said;
            self.trip.hear(heard, now, self.mode, &self.world, || Some(save), &mut |l| said.push(l));
        }

        fn frames(&mut self, ms: u64) {
            for _ in 0..ms / 16 {
                self.ms += 16;
                let said = &mut self.said;
                self.trip.tick(Duration::from_millis(self.ms), &self.world, &mut |l| said.push(l));
            }
        }

        /// The title's load, as traced, up to the dark.
        fn load(&mut self) {
            self.hear(Heard::Own(SAVED.at, SAVED.heading));
            self.frames(500);
            self.hear(Heard::Spawn(SPAWN_AT));
            self.hear(Heard::Moved(SPAWN_AT));
            self.frames(800);
            self.hear(Heard::Dark);
        }

        /// The rest of it: the scene, its end, the dark after it and some play.
        fn scene(&mut self) {
            self.frames(8_000);
            self.hear(Heard::Over);
            self.frames(5_000);
        }

        fn last(&self) -> &str {
            self.said.last().map_or("", String::as_str)
        }

        /// Nothing goes on any more and the player can walk.
        fn at_rest(&self) -> bool {
            matches!(self.trip, Trip::None) && !self.world.held.get()
        }
    }

    #[test]
    fn the_player_is_put_where_they_saved_and_let_go_on_firm_ground() {
        let mut run = Run::new(Mode::On, Known::Stand(SAVED));
        run.load();
        assert_eq!((run.world.at.get(), run.world.held.get()), (SAVED.at, true));
        run.world.loaded.set(true);
        run.frames(8_000);
        assert!(run.world.held.get(), "let go before the scene was over");
        run.hear(Heard::Over);
        run.world.loaded.set(false);
        run.frames(1_000);
        assert!(run.world.held.get(), "let go without ground");
        run.world.loaded.set(true);
        run.frames(300);
        assert!(!run.world.held.get(), "still held");
        run.frames(3_000);
        assert!(run.at_rest() && run.last().contains("STANDS"), "{:?}", run.said);
        assert_eq!((run.world.at.get(), run.world.heading.get()), (SAVED.at, SAVED.heading));
        assert_eq!(run.world.places.borrow().len(), 1);
    }

    #[test]
    fn without_the_ground_of_the_save_the_player_is_back_at_the_titles_place() {
        for (loaded, ground) in [(false, SAVED.ground), (true, SAVED.ground - 4.0)] {
            let mut run = Run::new(Mode::On, Known::Stand(SAVED));
            run.world.loaded.set(loaded);
            run.world.ground.set(ground);
            run.load();
            run.scene();
            assert!(run.at_rest(), "{:?}", run.said);
            assert_eq!(run.world.at.get(), SPAWN_AT);
        }
        // Also when no scene ends.
        let mut run = Run::new(Mode::On, Known::Stand(SAVED));
        run.load();
        run.frames(65_000);
        assert!(run.at_rest() && run.world.at.get() == SPAWN_AT, "{:?}", run.said);
    }

    #[test]
    fn nobody_is_left_under_a_roof() {
        let mut run = Run::new(Mode::All, Known::NoFile);
        run.world.loaded.set(true);
        run.world.roof.set(true);
        run.load();
        run.scene();
        assert!(run.at_rest() && run.world.at.get() == SPAWN_AT, "{:?}", run.said);
    }

    #[test]
    fn the_titles_load_has_to_begin_at_the_kept_place() {
        let mut run = Run::new(Mode::On, Known::Stand(SAVED));
        run.world.loaded.set(true);
        run.hear(Heard::Own([-2300.0, -5706.0, 3.3], 0.0));
        run.hear(Heard::Spawn(SPAWN_AT));
        run.hear(Heard::Dark);
        assert!(run.at_rest() && run.last().contains("did not begin"), "{:?}", run.said);
        assert!(run.world.places.borrow().is_empty());
    }

    #[test]
    fn who_falls_or_swims_after_being_let_go_goes_back() {
        for why in ["in the air", "in the water"] {
            let mut run = Run::new(Mode::On, Known::Stand(SAVED));
            run.world.loaded.set(true);
            run.load();
            run.world.free.set(Err(why));
            run.scene();
            assert!(run.at_rest() && run.world.at.get() == SPAWN_AT, "{:?}", run.said);
        }
    }

    /// 26 Dec 2026, a save at the house on stilts: the title had the player in the water when the
    /// dark came, as the deck was not there yet.
    #[test]
    fn who_is_in_the_water_while_the_title_loads_is_moved_all_the_same() {
        for why in ["in the water", "in the air"] {
            for ground in [true, false] {
                let mut run = Run::new(Mode::On, Known::Stand(SAVED));
                run.world.loaded.set(ground);
                run.world.at.set([SPAWN_AT[0], SPAWN_AT[1], SPAWN_AT[2] - 3.0]);
                run.world.free.set(Err(why));
                run.load();
                assert_eq!(run.world.at.get(), SAVED.at, "{:?}", run.said);
                run.world.free.set(Ok(()));
                run.scene();
                // Back is the spawn point, not the depth they had sunk to.
                let at = if ground { SAVED.at } else { SPAWN_AT };
                assert!(run.at_rest() && run.world.at.get() == at, "{:?}", run.said);
            }
        }
    }

    #[test]
    fn an_autosave_of_somebody_who_walks_is_put_at_the_place_in_the_save() {
        // Uphill, some steps from look to look; the save's place lies between the last two.
        let step = |i: f32| Stand {
            at: [SAVED.at[0] + 1.4 * i, SAVED.at[1], SAVED.at[2] + 0.2 * i],
            heading: SAVED.heading + 0.1 * i,
            ground: SAVED.ground + 0.2 * i,
            ..SAVED
        };
        let mut run = Run::new(Mode::On, Known::Trail([-2.6, -1.6, -0.6, 0.4, 1.4].map(step).to_vec()));
        run.world.loaded.set(true);
        run.load();
        run.scene();
        assert!(run.at_rest() && run.last().contains("STANDS"), "{:?}", run.said);
        assert_eq!((run.world.at.get(), run.world.heading.get()), (SAVED.at, step(0.4).heading));

        // Seen only elsewhere: the title's own way.
        let mut run = Run::new(Mode::On, Known::Trail([-4.0, -3.0].map(step).to_vec()));
        run.world.loaded.set(true);
        run.load();
        run.scene();
        assert!(run.at_rest() && run.last().contains("nowhere near"), "{:?}", run.said);
        assert!(run.world.places.borrow().is_empty());
    }

    #[test]
    fn a_script_that_moves_the_player_has_the_last_word() {
        let elsewhere = [100.0, 200.0, 5.0];
        for let_go in [false, true] {
            let mut run = Run::new(Mode::On, Known::Stand(SAVED));
            run.world.loaded.set(true);
            run.load();
            run.frames(1_000);
            if let_go {
                run.hear(Heard::Over);
                run.frames(1_000);
            }
            assert_eq!(run.world.held.get(), !let_go);
            run.world.at.set(elsewhere);
            run.hear(Heard::Moved(elsewhere));
            run.frames(5_000);
            assert!(run.at_rest() && run.world.at.get() == elsewhere, "{:?}", run.said);
        }
    }

    #[test]
    fn a_mission_that_begins_meanwhile_keeps_the_player() {
        for let_go in [false, true] {
            let mut run = Run::new(Mode::On, Known::Stand(SAVED));
            run.world.loaded.set(true);
            run.load();
            run.frames(1_000);
            if let_go {
                run.hear(Heard::Over);
                run.frames(1_000);
            }
            assert_eq!(run.world.held.get(), !let_go);
            run.world.free.set(Err(MISSION_ON));
            run.frames(3_000);
            assert!(run.at_rest() && run.last().contains("LEFT"), "{:?}", run.said);
            assert_eq!(run.world.places.borrow().len(), 1);
        }
    }

    #[test]
    fn in_doubt_nobody_is_moved() {
        let stays = |mode, known, set: &dyn Fn(&Fake)| {
            let mut run = Run::new(mode, known);
            run.world.loaded.set(true);
            set(&run.world);
            run.load();
            run.frames(3_000);
            assert!(run.at_rest() && run.world.places.borrow().is_empty(), "{:?}", run.said);
            run.last().to_owned()
        };
        let saved = Known::Stand(SAVED);
        assert!(stays(Mode::On, Known::NoFile, &|_| ()).contains("no place was kept"));
        assert!(stays(Mode::On, Known::None("in a vehicle".into()), &|_| ()).contains("in a vehicle"));
        assert!(stays(Mode::All, Known::None("an autosave the title made by itself".into()), &|_| ()).contains("autosave"));
        assert!(stays(Mode::On, saved.clone(), &|w| w.character.set(1)).contains("another character"));
        assert!(stays(Mode::On, saved.clone(), &|w| w.free.set(Err("in a vehicle"))).contains("vehicle"));
        assert!(stays(Mode::On, saved.clone(), &|w| w.at.set(SAVED.at)).contains("the same"));
        assert!(stays(Mode::On, saved.clone(), &|w| w.free.set(Err("in a mission"))).contains("mission"));
        assert!(stays(Mode::Watch, saved, &|_| ()).contains("WOULD MOVE"));
        let far = Stand { at: [20_000.0, 0.0, 1.0], ..SAVED };
        assert!(stays(Mode::On, Known::Stand(far), &|_| ()).contains("out of the world"));
    }

    #[test]
    fn a_save_without_a_place_goes_by_the_titles_own_with_all() {
        let mut run = Run::new(Mode::All, Known::NoFile);
        run.world.loaded.set(true);
        run.world.ground.set(SAVED.ground + 0.2);
        run.load();
        run.scene();
        assert!(run.at_rest() && run.last().contains("STANDS"), "{:?}", run.said);
        assert_eq!(run.world.at.get(), SAVED.at);
    }

    #[test]
    fn the_dark_of_a_load_without_a_spawn_does_nothing() {
        let mut run = Run::new(Mode::On, Known::Stand(SAVED));
        run.hear(Heard::Dark);
        run.hear(Heard::Own(SAVED.at, 0.0));
        run.hear(Heard::Dark);
        assert!(run.world.places.borrow().is_empty());
        run.frames(200_000);
        assert!(run.at_rest() && run.last().contains("NOT USED"));
    }

    #[test]
    fn a_place_counts_only_on_the_worlds_own_ground() {
        let world = Fake::new();
        assert_eq!(stand(&world, PED).map(|s| s.at), Ok(SPAWN_AT));
        // Two metres up: a deck, a roof of a car.
        world.at.set([SPAWN_AT[0], SPAWN_AT[1], SPAWN_AT[2] + 2.0]);
        assert_eq!(stand(&world, PED), Err("not standing on the ground"));
        world.at.set(SPAWN_AT);
        world.roof.set(true);
        assert_eq!(stand(&world, PED), Err("under a roof"));
        world.roof.set(false);
        world.bound.set(true);
        assert!(stand(&world, PED).is_err());
        world.bound.set(false);
        world.free.set(Err("in the water"));
        assert_eq!(stand(&world, PED), Err("in the water"));
        world.free.set(Ok(()));
        world.at.set([f32::NAN, 0.0, 0.0]);
        assert!(stand(&world, PED).is_err());
    }

    /// The words of the calls as they stand in the trace.
    #[test]
    fn the_traced_calls_are_understood() {
        let player = |ped: Handle| ped == [0x4F26_A53D_A712_2A0A, 0x2_0003_6B2B_256A];
        let args = |xy, z| [0x4F26_A53D_A712_2A0A, 0x2_0003_6B2B_256A, xy, z, 0];
        let own = heard(OWN_PLACE, args(0xC5B2_5066_C513_4DB8, 0xC513_4DB8_4051_92C5), player);
        let Some(Heard::Own(at, _)) = own else { panic!("{own:?}") };
        assert!(flat(at, SAVED.at) < 0.01 && (at[2] - 3.27).abs() < 0.01);
        let spawn = heard(SPAWN, args(0xC5B1_0724_C515_A665, 0xC515_A665_4032_B3FF), player);
        assert!(matches!(spawn, Some(Heard::Spawn(_))));
        assert_eq!(heard(SPAWN, args(0, 0), |_| false), None);
        let clock = Place { at: 1, ..DARK };
        assert_eq!(heard(clock, [0; 5], |_| true), None);
        assert_eq!(heard(DARK, [0; 5], |_| false), Some(Heard::Dark));
    }
}
