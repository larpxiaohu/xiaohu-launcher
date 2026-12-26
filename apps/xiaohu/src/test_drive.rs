//! A drive through the city for the bench (`XIAOHU_TEST_DRIVE`, tests only): the player is put
//! into a car on a road and the title's own driver takes it along the title's roads, the same way
//! in every run ([`course`], [`route`]). No save of ours sits in a car on a road, and nothing
//! else loads as much of the world as a drive does.
//!
//! `XIAOHU_TEST_SCENE` names a whole scene ([`scenes`]): a way, a car, an hour and a weather
//! ([`sky`]). The log says `test scene: READY` when all of it is there, `VOID` when it is not.
//!
//! It works by calling the title's own natives, as its scripts do: on the thread and at the
//! moment a script is about to run, once a frame. Only in the one build whose bytes are known,
//! and only if each native called still carries its own number in its code.
//!
//! **Nobody can come to it by accident.** The switch is taken from the process environment only,
//! never from the settings file; it is refused without the bench's own data folder and input
//! script; and once it is in force, no game save is written or deleted for the rest of the
//! process. Without the switch nothing is hooked and none of this runs.

mod course;
mod route;
mod scenes;
mod sky;

use std::f32::consts::TAU;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use xiaohu_loader::callhook::Regs;

use course::{Course, Handle, Near, Plan, RECKLESS, Seat, Where, World};
use route::{Link, Node, NodeId, Point, Roads, flat};
use sky::{Heavens, Kind, Sky, SkyPlan, Weather};

const SWITCH: &str = "XIAOHU_TEST_DRIVE";
const SCENE: &str = "XIAOHU_TEST_SCENE";

/// What one of the two switches asks for.
#[derive(Debug)]
struct Asked {
    /// The scene's name; none: a drive alone.
    scene: Option<String>,
    plan: Plan,
    sky: SkyPlan,
}

/// Reads the switch: `city`, `stay` or points `x/y/z+x/y/z+...`, then `,name=value` as often as
/// wanted, a later one before an earlier one: `heading` (degrees, the title's; `city` only),
/// `start` (a point; `city` only), `route` (points instead of the first field), `way` (`car`,
/// `slide`), `seat` (with `slide`: `car`, `must`, `foot`), `speed` (m/s), `flags` (the driver's),
/// `after`, `stand` and `for` (seconds), `time` (`HH:MM`), `clock` (`stop`, `run`), `weather`.
fn parse(text: &str) -> Result<Asked, String> {
    let mut fields = text.trim().split(',').map(str::trim);
    let first = fields.next().unwrap_or_default();
    let to = if first.eq_ignore_ascii_case("city") {
        Where::City(None)
    } else if first.eq_ignore_ascii_case("stay") {
        Where::Stay
    } else {
        parse_way(first)?
    };
    let mut sky = SkyPlan::default();
    let mut plan = Plan {
        to,
        start: None,
        driver: true,
        seat: Seat::Car,
        stand: Duration::ZERO,
        speed: 40.0,
        flags: RECKLESS,
        after: Duration::from_secs(20),
        lasts: Duration::from_secs(180),
    };
    for field in fields {
        let wrong = || format!("'{field}' is not understood");
        let (name, value) = field.split_once('=').ok_or_else(wrong)?;
        let number = |least: f32, most: f32| {
            value
                .parse::<f32>()
                .ok()
                .filter(|v| (least..=most).contains(v))
                .ok_or_else(wrong)
        };
        match name {
            "heading" => match &mut plan.to {
                Where::City(compass) => {
                    *compass = Some(number(0.0, 360.0)?.to_radians().rem_euclid(TAU))
                }
                Where::Points(_) | Where::Stay => return Err(wrong()),
            },
            "start" if matches!(plan.to, Where::City(_)) => {
                plan.start = Some(parse_point(value).ok_or_else(wrong)?);
            }
            "route" => plan.to = parse_way(value)?,
            "seat" => {
                plan.seat = match value {
                    "car" => Seat::Car,
                    "must" => Seat::Must,
                    "foot" => Seat::Foot,
                    _ => return Err(wrong()),
                }
            }
            "time" => sky.time = Some(sky::parse_time(value).ok_or_else(wrong)?),
            "clock" => {
                sky.runs = match value {
                    "stop" => false,
                    "run" => true,
                    _ => return Err(wrong()),
                }
            }
            "weather" => sky.weather = Some(Weather::parse(value).ok_or_else(wrong)?),
            "way" => {
                plan.driver = match value {
                    "car" => true,
                    "slide" => false,
                    _ => return Err(wrong()),
                }
            }
            "speed" => plan.speed = number(5.0, 80.0)?,
            "flags" => {
                let hex = value.strip_prefix("0x").map(|h| u32::from_str_radix(h, 16));
                plan.flags = hex.unwrap_or_else(|| value.parse()).map_err(|_| wrong())?;
            }
            "after" => plan.after = Duration::from_secs_f32(number(1.0, 600.0)?),
            "stand" => plan.stand = Duration::from_secs_f32(number(0.0, 600.0)?),
            "for" => plan.lasts = Duration::from_secs_f32(number(5.0, 3600.0)?),
            _ => return Err(wrong()),
        }
    }
    if sky.runs && sky.time.is_none() {
        return Err("'clock' needs a 'time'".into());
    }
    Ok(Asked {
        scene: None,
        plan,
        sky,
    })
}

/// A scene's name, then fields of [`parse`] that go before the scene's own.
fn parse_scene(text: &str) -> Result<Asked, String> {
    let (name, more) = text
        .trim()
        .split_once(',')
        .map_or((text.trim(), None), |(n, m)| (n.trim(), Some(m)));
    let line = scenes::line(name)
        .ok_or_else(|| format!("no scene '{name}', there are {}", scenes::NAMES.join(", ")))?;
    let line = more.map_or(line.clone(), |more| format!("{line},{more}"));
    Ok(Asked {
        scene: Some(name.to_owned()),
        ..parse(&line)?
    })
}

/// Points `x/y/z+x/y/z+...`, two at least.
fn parse_way(text: &str) -> Result<Where, String> {
    let points: Option<Vec<Point>> = text.split('+').map(parse_point).collect();
    let points = points
        .ok_or_else(|| format!("'{text}' is neither 'city' nor 'stay' nor points x/y/z+x/y/z"))?;
    if points.len() < 2 {
        return Err("a way needs two points".into());
    }
    Ok(Where::Points(points))
}

fn parse_point(text: &str) -> Option<Point> {
    let mut numbers = text.split('/').map(|v| v.trim().parse::<f32>().ok());
    let point = [numbers.next()??, numbers.next()??, numbers.next()??];
    // The title itself moves nothing further out than this.
    (numbers.next().is_none() && point.iter().all(|v| v.abs() < 16_000.0)).then_some(point)
}

/// What the switch asks for; an error where it must not or cannot be obeyed.
fn asked(known: bool, env: impl Fn(&str) -> Option<String>) -> Option<Result<Asked, String>> {
    let set = |name: &str| env(name).filter(|v| !v.trim().is_empty());
    let (drive, scene) = (set(SWITCH), set(SCENE));
    if drive.is_none() && scene.is_none() {
        return None;
    }
    Some(if !known {
        Err("this build of the title is not the known one".into())
    } else if set("XIAOHU_DATA_DIR").is_none() || set("XIAOHU_INPUT_SCRIPT").is_none() {
        Err("only for the bench, with its own XIAOHU_DATA_DIR and XIAOHU_INPUT_SCRIPT".into())
    } else {
        match (drive, scene) {
            (Some(drive), None) => parse(&drive),
            (None, Some(scene)) => parse_scene(&scene),
            _ => Err(format!("{SWITCH} and {SCENE} do not go together")),
        }
    })
}

/// One of the title's natives: where its handler is, and the number the handler carries.
#[derive(Clone, Copy)]
pub(crate) struct Native {
    pub(crate) at: usize,
    number: u64,
}

pub(crate) const fn native(at: usize, number: u64) -> Native {
    Native { at, number }
}

// An entity and a vector take two arguments each, everything else one. Angles are radians.
/// `() -> frames`
pub(crate) const FRAME_COUNT: Native = native(0x3E8_5700, 0x030E_FF3E_8820_56A7);
/// `() -> ped`
pub(crate) const PLAYER_PED: Native = native(0x450_4480, 0x6471_F11F_F69D_8A77);
/// `(entity) -> bool`
pub(crate) const EXISTS: Native = native(0x3C0_7510, 0xD1F0_E988_2BD4_2914);
/// `(entity, bool) -> vector`
pub(crate) const COORDS: Native = native(0x3C0_9D00, 0x6C66_0BB2_5792_A0F9);
/// `(entity, vector, heading, bool, bool, float)`
pub(crate) const SET_COORDS_AND_HEADING: Native = native(0x3C1_35B0, 0xA3DF_0FC3_F6E7_1CA9);
/// `(entity, bool)`
pub(crate) const FREEZE: Native = native(0x3C0_8A00, 0x294E_68AB_8261_0485);
/// `(entity, bool)`
const SET_INVINCIBLE: Native = native(0x3C1_4370, 0x3BD9_0347_5A3C_78C9);
/// `(entity, bool)`
const SET_CAN_BE_DAMAGED: Native = native(0x3C1_3310, 0x46F1_79E0_F2F9_2ADD);
/// `(ped, bool the last one too) -> vehicle`
pub(crate) const VEHICLE_OF: Native = native(0x4BF_5050, 0xE5D1_5782_9F6B_52FE);
/// `(ped, vehicle, seat)`, at once; seat -1 is the driver's
const SET_INTO_VEHICLE: Native = native(0x4BF_8EA0, 0x61E3_F9C2_08A4_F29D);
/// `(vehicle, bool on, bool at once, bool)`
const SET_ENGINE_ON: Native = native(0x4A9_3160, 0x3465_D187_49B3_05EB);
/// `(vector, radius, model or 0, flags) -> vehicle`
const CLOSEST_VEHICLE: Native = native(0x4A8_24C0, 0xC9BA_E7E4_AD0B_A2FC);
/// `(player)`
const CLEAR_WANTED: Native = native(0x44F_D1D0, 0x39D4_C7A1_A4BE_6172);
/// `(ped, vehicle, vector, speed, distance at which it is there, flags, bool)`
const DRIVE_TO: Native = native(0x44C_9390, 0x69A0_F5D6_F760_0D04);
/// `(ped, bool, bool)`
const CLEAR_TASKS: Native = native(0x44B_D630, 0xE950_0D32_1E10_C3ED);
/// `(vector, float *height, vector *normal) -> bool`
pub(crate) const GROUND: Native = native(0x3E8_5910, 0x9CE6_1954_D5D6_3565);

/// `() -> hours`, and minutes: of the title's calendar.
const CLOCK_HOURS: Native = native(0x3CD_0E10, 0x3D4E_6E66_37D3_0DF7);
const CLOCK_MINUTES: Native = native(0x3CD_0E60, 0x47DC_2440_B1E9_DDCE);
/// `(hour, minute, second, bool)`
const SET_CLOCK: Native = native(0x3CD_69A0, 0x04D2_1127_C5AD_3A60);
/// `(bool, unused)`: as long as the calling script lives.
const PAUSE_CLOCK: Native = native(0x3CD_53C0, 0x6D40_C881_B2E5_A6F3);
/// `(name, now, stays, bool over time, seconds, bool, bool)`: with 1, 1, 0 at once and for good.
const SET_WEATHER: Native = native(0x3E9_20D0, 0x01F6_A4A5_A6E8_B0E5);
/// `(u32 *from, u32 *to, float *part)`
const WEATHER_NOW: Native = native(0x3E8_89D0, 0xCBD0_EB0D_F539_864D);
/// `()`: the player's camera straight behind them.
pub(crate) const RESET_CAMERA: Native = native(0x3CD_6210, 0x9594_1094_E5DD_8264);
/// `() -> bool`: the camera that wanders about a player who does nothing.
const IDLE_CAMERA: Native = native(0x3CD_3DC0, 0x7A1B_32DF_74B5_2D9A);
/// `()`: sends it away.
const END_IDLE_CAMERA: Native = native(0x3CD_9730, 0x2C3F_3E76_6539_A5C9);

const ALL: [Native; 25] = [
    FRAME_COUNT,
    PLAYER_PED,
    EXISTS,
    COORDS,
    SET_COORDS_AND_HEADING,
    FREEZE,
    SET_INVINCIBLE,
    SET_CAN_BE_DAMAGED,
    VEHICLE_OF,
    SET_INTO_VEHICLE,
    SET_ENGINE_ON,
    CLOSEST_VEHICLE,
    CLEAR_WANTED,
    DRIVE_TO,
    CLEAR_TASKS,
    GROUND,
    CLOCK_HOURS,
    CLOCK_MINUTES,
    SET_CLOCK,
    PAUSE_CLOCK,
    SET_WEATHER,
    WEATHER_NOW,
    RESET_CAMERA,
    IDLE_CAMERA,
    END_IDLE_CAMERA,
];

/// The longest of these handlers has its number 136 bytes in.
pub(crate) const HANDLER: usize = 0x140;

impl Native {
    /// Whether the handler's code carries this native's number.
    pub(crate) fn is_itself(&self, code: &[u8]) -> bool {
        code.windows(8).any(|w| w == self.number.to_le_bytes())
    }
}

/// `call` of the script interpreter, about to run a script thread (`rcx`).
const SCRIPT_RUN_CALL: usize = 0x3DE_204F;
const SCRIPT_RUN: usize = 0x3DE_2540;
/// `() -> the running script's handler`
const SCRIPT_HANDLER: usize = 0xA5_4D90;
/// The lock against the scripts' garbage collector, which the interpreter holds while a script
/// runs; it may be taken more than once.
const GC_ENTER: usize = 0x67_1590;
const GC_LEAVE: usize = 0x67_1B00;
/// The table of a script's code object.
const PROGRAM_TABLE: usize = 0x654_FD08;
/// Scripts that run every frame all through the game.
const SCRIPTS: [u32; 6] = [
    0x08D1_7348,
    0xB63F_E7D7,
    0xBAB1_B2FB,
    0x0E8E_47D1,
    0x17CA_1D94,
    0xE435_BF6C,
];

/// The title's road map: a pointer to an object with a table of its pieces.
const PATHS: usize = 0xA9E_88C0;
const PIECES: usize = 0xC30;
const PIECE_COUNT: usize = 0x12C0;
const NODE: usize = 0x34;
const LINK: usize = 0x20;

/// The title's kinds of weather: their number, a pointer to them, and before that, names that
/// stand for others: their number and a pointer to pairs of names.
const KIND_COUNT: usize = 0xAB4_5E80;
const KINDS: usize = 0xAB4_5EB8;
/// The places in that table of the two kinds the title mixes now, as [`WEATHER_NOW`] reads them.
const KINDS_NOW: usize = 0xAB4_6190;
const ALIAS_COUNT: usize = 0xAB4_5ED4;
const ALIASES: usize = 0xAB4_5ED8;
/// A kind: its name at 0, a pointer to its preset at 0x28. The preset's rain at 0x18 is what
/// others read there; the log says it, and only the choice among several rains goes by it.
const KIND: usize = 0x38;
const KIND_PRESET: usize = 0x28;
const PRESET_RAIN: usize = 0x18;
/// The title's search in both, from which these four places are: it must be as it was read.
const FIND_KIND: usize = 0x1CD_5210;
const FIND_KIND_CODE: [u8; 88] = [
    0x8B, 0x05, 0xBE, 0x0C, 0xE7, 0x08, 0x48, 0x85, 0xC0, 0x74, 0x1D, 0x48, 0x8B, 0x15, 0xB6,
    0x0C, //
    0xE7, 0x08, 0x45, 0x31, 0xC0, 0x42, 0x39, 0x0C, 0xC2, 0x75, 0x05, 0x42, 0x8B, 0x4C, 0xC2,
    0x04, //
    0x49, 0xFF, 0xC0, 0x4C, 0x39, 0xC0, 0x75, 0xED, 0x8B, 0x15, 0x42, 0x0C, 0xE7, 0x08, 0xB8,
    0xFF, //
    0xFF, 0xFF, 0xFF, 0x48, 0x85, 0xD2, 0x74, 0x1B, 0x4C, 0x8B, 0x0D, 0x69, 0x0C, 0xE7, 0x08,
    0x45, //
    0x31, 0xC0, 0x41, 0x39, 0x09, 0x74, 0x0D, 0x49, 0xFF, 0xC0, 0x49, 0x83, 0xC1, 0x38, 0x4C,
    0x39, //
    0xC2, 0x75, 0xEF, 0xC3, 0x44, 0x89, 0xC0, 0xC3,
];
/// More entries than this no table of the title's has: then it is not read.
const MOST_KINDS: u32 = 4096;

/// The arguments and the answers of a native; the title reads vectors from here as they are.
#[repr(C, align(16))]
pub(crate) struct Words(pub(crate) [u64; 16]);

#[repr(C)]
struct Context {
    args: *const u64,
    ret: *mut u64,
    arg_count: u32,
    ret_count: u32,
}

/// The running title, on its script thread.
pub(crate) struct Title {
    pub(crate) base: usize,
}

pub(crate) fn float(v: f32) -> u64 {
    u64::from(v.to_bits())
}

pub(crate) fn vector(p: Point) -> [u64; 2] {
    [float(p[0]) | float(p[1]) << 32, float(p[2])]
}

pub(crate) fn point_of(words: [u64; 2]) -> Point {
    [
        f32::from_bits(words[0] as u32),
        f32::from_bits((words[0] >> 32) as u32),
        f32::from_bits(words[1] as u32),
    ]
}

/// Reads the title's memory.
///
/// # Safety
/// `at` is readable, with room for a `T`.
unsafe fn read<T: Copy>(at: usize) -> T {
    // SAFETY: the caller's promise.
    unsafe { (at as *const T).read_unaligned() }
}

/// A pointer worth following.
fn pointer(p: usize) -> Option<usize> {
    (p >= 0x1_0000 && p < 0x8000_0000_0000 && p.is_multiple_of(8)).then_some(p)
}

impl Title {
    /// Calls a native as the title's scripts do.
    ///
    /// Only from [`run_script`] (the script thread, no script inside its interpreter) or from a
    /// native's own place in the interpreter (`crate::script_natives`), after the native was
    /// found to be the one meant.
    pub(crate) fn call(&self, native: Native, args: &[u64], answers: u32) -> [u64; 2] {
        let (mut given, mut answer) = (Words([0; 16]), Words([0; 16]));
        given.0[..args.len()].copy_from_slice(args);
        let mut context = Context {
            args: given.0.as_ptr(),
            ret: answer.0.as_mut_ptr(),
            arg_count: args.len() as u32,
            ret_count: answers,
        };
        // SAFETY: a native of this build, checked at the start, with the arguments it takes.
        unsafe {
            let native: unsafe extern "system" fn(*mut Context) =
                std::mem::transmute(self.base + native.at);
            native(&mut context);
        }
        [answer.0[0], answer.0[1]]
    }

    pub(crate) fn entity(&self, native: Native, args: &[u64]) -> Option<Handle> {
        let handle = self.call(native, args, 2);
        (handle != [0, 0] && self.call(EXISTS, &handle, 1)[0] as u8 != 0).then_some(handle)
    }

    /// A piece of the road map, if it is loaded: its nodes, their number, its links.
    fn piece(&self, i: usize) -> Option<(usize, usize, usize)> {
        if i >= PIECE_COUNT {
            return None;
        }
        // SAFETY: the title's own road map, read as its natives read it, on the thread they run
        // on; a piece that is not loaded has no entry or no nodes.
        unsafe {
            let paths = pointer(read(self.base + PATHS))?;
            let piece = pointer(read(paths + PIECES + i * 8))?;
            let nodes = pointer(read(piece))?;
            let count = usize::from(read::<u16>(piece + 8));
            Some((nodes, count, read(piece + 0x10)))
        }
    }

    /// Where the title keeps node `id`, and the links of its piece.
    fn node_at(&self, id: NodeId) -> Option<(usize, usize)> {
        let (nodes, count, links) = self.piece(id as usize & 0xFFFF)?;
        let i = (id >> 16) as usize;
        (i < count).then_some((nodes + i * NODE, links))
    }
}

/// A node as the title has it: the place, flags at 0x0C (3: water), the place of its first link
/// among those of its piece at 0x26, its road's class at 0x2B, the number of its links, its
/// traffic, and whether it leads nowhere.
fn node_of(bytes: &[u8; NODE]) -> Node {
    let word =
        |at: usize| u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
    Node {
        at: [0, 4, 8].map(|at| f32::from_bits(word(at))),
        class: bytes[0x2B],
        density: bytes[0x2D],
        dead_end: bytes[0x2E] != 0,
        water: word(0x0C) & 8 != 0,
    }
}

/// The first link of a node and their number.
fn links_of(bytes: &[u8; NODE]) -> (usize, usize) {
    let first = i16::from_le_bytes([bytes[0x26], bytes[0x27]]);
    usize::try_from(first).map_or((0, 0), |first| (first, usize::from(bytes[0x2C])))
}

/// A link: the other node at 4, flags at 0x14 (2: a shortcut), the lanes to it at 0x1B.
fn link_of(bytes: &[u8; LINK]) -> Link {
    Link {
        to: u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
        lanes: bytes[0x1B],
        shortcut: bytes[0x14] & 4 != 0,
    }
}

impl Roads for Title {
    fn node(&self, id: NodeId) -> Option<Node> {
        // SAFETY: a node of a loaded piece.
        self.node_at(id)
            .map(|(at, _)| node_of(&unsafe { read(at) }))
    }

    fn links(&self, id: NodeId) -> Vec<Link> {
        let Some((at, links)) = self.node_at(id) else {
            return Vec::new();
        };
        // SAFETY: a node of a loaded piece, and its links, which are of the same piece.
        unsafe {
            let (first, count) = links_of(&read(at));
            let Some(links) = pointer(links) else {
                return Vec::new();
            };
            (first..first + count)
                .map(|i| link_of(&read(links + i * LINK)))
                .collect()
        }
    }

    fn nearest(&self, at: Point, within: f32) -> Option<NodeId> {
        let mut best: Option<(f32, NodeId)> = None;
        for piece in 0..PIECE_COUNT {
            let Some((nodes, count, _)) = self.piece(piece) else {
                continue;
            };
            for i in 0..count {
                // SAFETY: a node of a loaded piece.
                let bytes: [u8; NODE] = unsafe { read(nodes + i * NODE) };
                let node = node_of(&bytes);
                let far = flat(node.at, at);
                if node.drivable()
                    && !node.dead_end
                    && links_of(&bytes).1 > 0
                    && far <= best.map_or(within, |b| b.0)
                {
                    best = Some((far, (i as u32) << 16 | piece as u32));
                }
            }
        }
        best.map(|b| b.1)
    }
}

impl World for Title {
    fn player(&self) -> Option<Handle> {
        self.entity(PLAYER_PED, &[])
    }

    fn at(&self, [a, b]: Handle) -> Point {
        point_of(self.call(COORDS, &[a, b, 1], 2))
    }

    fn car_of(&self, [a, b]: Handle) -> Option<Handle> {
        self.entity(VEHICLE_OF, &[a, b, 0])
    }

    fn car_near(&self, at: Point, within: f32) -> Near {
        // 2: also those of scripts, 4: those of the street. Without a class it finds cars only.
        let [x, y] = vector(at);
        // The guard passes over what the title could not be asked about without ending.
        let before = crate::bare_vehicle::passed_over();
        let car = self.entity(CLOSEST_VEHICLE, &[x, y, float(within), 0, 2 | 4]);
        Near {
            car,
            unfinished: crate::bare_vehicle::passed_over() != before,
        }
    }

    fn seat(&self, [a, b]: Handle, [c, d]: Handle) {
        self.call(SET_INTO_VEHICLE, &[a, b, c, d, u64::from(-1i32 as u32)], 0);
    }

    fn start_engine(&self, [a, b]: Handle) {
        self.call(SET_ENGINE_ON, &[a, b, 1, 1, 0], 0);
    }

    fn place(&self, [a, b]: Handle, at: Point, heading: f32) {
        let [x, y] = vector(at);
        self.call(
            SET_COORDS_AND_HEADING,
            &[a, b, x, y, float(heading), 0, 0, 0],
            0,
        );
    }

    fn hold(&self, [a, b]: Handle, held: bool) {
        self.call(FREEZE, &[a, b, u64::from(held)], 0);
    }

    fn protect(&self, [a, b]: Handle) {
        self.call(SET_INVINCIBLE, &[a, b, 1], 0);
        self.call(SET_CAN_BE_DAMAGED, &[a, b, 0], 0);
    }

    fn calm(&self) {
        self.call(CLEAR_WANTED, &[0], 0);
    }

    fn drive(&self, [a, b]: Handle, [c, d]: Handle, to: Point, speed: f32, flags: u32) {
        let [x, y] = vector(to);
        self.call(
            DRIVE_TO,
            &[
                a,
                b,
                c,
                d,
                x,
                y,
                float(speed),
                float(10.0),
                u64::from(flags),
                0,
            ],
            0,
        );
    }

    fn stop_driving(&self, [a, b]: Handle) {
        self.call(CLEAR_TASKS, &[a, b, 1, 0], 0);
    }

    fn look_ahead(&self) {
        self.call(RESET_CAMERA, &[], 0);
    }

    fn ground(&self, at: Point) -> Option<f32> {
        let [x, y] = vector(at);
        let (mut height, mut normal) = (0.0f32, Words([0; 16]));
        let args = [x, y, (&raw mut height) as u64, normal.0.as_mut_ptr() as u64];
        (self.call(GROUND, &args, 1)[0] as u8 != 0).then_some(height)
    }
}

impl Heavens for Title {
    fn clock(&self) -> (u32, u32) {
        (
            self.call(CLOCK_HOURS, &[], 1)[0] as u32,
            self.call(CLOCK_MINUTES, &[], 1)[0] as u32,
        )
    }

    fn set_clock(&self, hour: u32, minute: u32) {
        self.call(SET_CLOCK, &[u64::from(hour), u64::from(minute), 0, 0], 0);
    }

    fn stop_clock(&self) {
        self.call(PAUSE_CLOCK, &[1, 0], 0);
    }

    fn kind(&self, name: u32) -> Option<Kind> {
        // SAFETY: the title's own tables, read as its search reads them ([`FIND_KIND`]), on the
        // thread its natives run on; empty before it has loaded them.
        unsafe {
            let mut name = name;
            let aliases: u32 = read(self.base + ALIAS_COUNT);
            if (1..=MOST_KINDS).contains(&aliases) {
                let pairs = pointer(read(self.base + ALIASES))?;
                for i in 0..aliases as usize {
                    let [from, to]: [u32; 2] = read(pairs + i * 8);
                    if from == name {
                        name = to;
                    }
                }
            }
            let count: u32 = read(self.base + KIND_COUNT);
            if !(1..=MOST_KINDS).contains(&count) {
                return None;
            }
            let kinds = pointer(read(self.base + KINDS))?;
            let kind = (0..count as usize)
                .map(|i| kinds + i * KIND)
                .find(|&kind| read::<u32>(kind) == name)?;
            let rain =
                pointer(read(kind + KIND_PRESET)).map_or(0.0, |preset| read(preset + PRESET_RAIN));
            Some(Kind { name, rain })
        }
    }

    fn weather(&self) -> (u32, u32) {
        // SAFETY: words of the title's image. The native itself takes the two places as they are.
        let (count, places): (u32, [u32; 2]) =
            unsafe { (read(self.base + KIND_COUNT), read(self.base + KINDS_NOW)) };
        if places.iter().any(|&place| place >= count) {
            return (0, 0);
        }
        let (mut from, mut to, mut part) = (0u32, 0u32, 0.0f32);
        self.call(
            WEATHER_NOW,
            &[
                (&raw mut from) as u64,
                (&raw mut to) as u64,
                (&raw mut part) as u64,
            ],
            0,
        );
        (from, to)
    }

    fn set_weather(&self, name: u32) {
        self.call(
            SET_WEATHER,
            &[u64::from(name), 1, 1, 0, float(0.0), 0, 0],
            0,
        );
    }
}

/// A scene is looked after only when the player has been in the world for so long.
const IN_WORLD: Duration = Duration::from_secs(3);

/// What goes on beside the drive: the sky, the camera, and the word whether the scene is there.
struct Scene {
    name: Option<String>,
    sky: Sky,
    /// `READY` or `VOID` was said.
    said: bool,
    /// So often the idle camera was sent away.
    idled: u32,
}

impl Scene {
    /// Whether the scene is there, once that can be said.
    fn verdict(&self, course: &Course, now: Duration) -> Option<String> {
        let name = self.name.as_ref()?;
        if course.ready() {
            Some(match self.sky.state(now) {
                Ok(sky) => format!("test scene: READY {name}: {sky}"),
                Err(why) => format!("test scene: VOID {name}: {why}"),
            })
        } else {
            course
                .over()
                .then(|| format!("test scene: VOID {name}: there is no drive"))
        }
    }

    fn tick(&mut self, now: Duration, title: &Title, course: &Course, say: &mut dyn FnMut(String)) {
        if !course.in_world(now, IN_WORLD) || title.player().is_none() {
            return;
        }
        self.sky.tick(now, title, say);
        // No hand is at the pad: after a while the title would show the player from all sides,
        // in a letterbox, and call that a cinematic camera.
        if title.call(IDLE_CAMERA, &[], 1)[0] as u8 != 0 {
            title.call(END_IDLE_CAMERA, &[], 0);
            self.idled += 1;
            if self.idled.is_power_of_two() {
                say(format!(
                    "test drive: the idle camera was sent away {} times",
                    self.idled
                ));
            }
        }
    }
}

struct Running {
    title: Title,
    course: Course,
    scene: Scene,
    began: Instant,
    /// The handler of the script it goes with, and when that last ran.
    script: Option<(usize, Instant)>,
    frame: u64,
}

static RUNNING: OnceLock<Mutex<Running>> = OnceLock::new();
static OVER: AtomicBool = AtomicBool::new(false);
static SLIDES: AtomicBool = AtomicBool::new(false);

/// Whether the player is moved along a road by us now: the title knows no speed of theirs then.
pub fn slides() -> bool {
    SLIDES.load(Relaxed)
}

/// The script of the thread that is about to run, by its number.
///
/// # Safety
/// `thread` is the title's script thread as its interpreter gets it.
unsafe fn script_of(base: usize, thread: usize) -> Option<u32> {
    // SAFETY: the thread's frame and that frame's code object, as the interpreter reads them.
    unsafe {
        let frame = pointer(read(pointer(thread)? + 0x48))?;
        let program = pointer(read(frame + 8))?;
        (read::<usize>(program) == base + PROGRAM_TABLE).then(|| read(program + 0x10))
    }
}

/// Runs each time the title is about to run a script.
unsafe extern "C" fn run_script(regs: *mut Regs) {
    if OVER.load(Relaxed) {
        return;
    }
    let Some(mut running) = RUNNING.get().and_then(|r| r.try_lock().ok()) else {
        return;
    };
    let running = &mut *running;
    let base = running.title.base;
    // SAFETY: the registers the hook saved: `rcx` is the interpreter's argument, the thread.
    let script = unsafe { script_of(base, (*regs).rcx as usize) };
    if !script.is_some_and(|s| SCRIPTS.contains(&s)) {
        return;
    }
    // SAFETY: the title's own routine, on its script thread.
    let handler = unsafe {
        let handler: unsafe extern "system" fn() -> usize =
            std::mem::transmute(base + SCRIPT_HANDLER);
        handler()
    };
    // One and the same script all through, as long as it runs: what it makes belongs to it.
    let now = Instant::now();
    match &mut running.script {
        Some((own, seen)) if *own == handler => *seen = now,
        Some((_, seen)) if now.duration_since(*seen) < Duration::from_secs(3) => return,
        _ if handler == 0 => return,
        other => *other = Some((handler, now)),
    }
    let frame = running.title.call(FRAME_COUNT, &[], 1)[0];
    if std::mem::replace(&mut running.frame, frame) == frame {
        return;
    }
    // SAFETY: the title's own routines; left again below, nothing in between unwinds past here.
    let [enter, leave] = [GC_ENTER, GC_LEAVE]
        .map(|at| unsafe { std::mem::transmute::<usize, unsafe extern "system" fn()>(base + at) });
    unsafe { enter() };
    let now = now.duration_since(running.began);
    let say = &mut |line: String| tracing::warn!("{line}");
    running
        .scene
        .tick(now, &running.title, &running.course, say);
    running.course.tick(now, &running.title, say);
    // SAFETY: as above.
    unsafe { leave() };
    SLIDES.store(running.course.slides(), Relaxed);
    if !running.scene.said
        && let Some(line) = running.scene.verdict(&running.course, now)
    {
        running.scene.said = true;
        say(line);
    }
    // A scene's sky is looked after to the end.
    if running.course.over() && running.scene.name.is_none() {
        OVER.store(true, Relaxed);
    }
}

/// Puts the drive in if `XIAOHU_TEST_DRIVE` or `XIAOHU_TEST_SCENE` asks for one. Call before the
/// title runs.
///
/// # Safety
/// `base` is the mapped image of the title whose hash is `hash`; no thread of it runs yet.
pub unsafe fn install(hash: &str, base: usize) {
    let known = hash.eq_ignore_ascii_case(crate::hooks::RETAIL_BUILD);
    let Asked { scene, plan, sky } = match asked(known, |name| std::env::var(name).ok()) {
        None => return,
        Some(Err(why)) => return tracing::warn!("test drive: REFUSED ({SWITCH}, {SCENE}): {why}"),
        Some(Ok(asked)) => asked,
    };
    // SAFETY: code of the mapped image.
    let code =
        |n: &Native| unsafe { std::slice::from_raw_parts((base + n.at) as *const u8, HANDLER) };
    if let Some(other) = ALL.iter().find(|n| !n.is_itself(code(n))) {
        return tracing::warn!(
            "test drive: REFUSED: title+{:#x} is not the native it should be",
            other.at
        );
    }
    // SAFETY: as above.
    let search = unsafe {
        std::slice::from_raw_parts((base + FIND_KIND) as *const u8, FIND_KIND_CODE.len())
    };
    if sky.weather.is_some() && search != FIND_KIND_CODE {
        return tracing::warn!(
            "test drive: REFUSED: title+{FIND_KIND:#x} is not the search for a weather it should be"
        );
    }
    tracing::warn!(
        scene,
        "test drive: {plan:?}, {sky:?}; no game save is written in this run"
    );
    if !crate::bare_vehicle::guards() {
        tracing::warn!(
            "test drive: the guard XIAOHU_BARE_VEHICLE_GUARD is not in place: looking for a car while the world still fills may end the title"
        );
    }
    xiaohu_hle::modules::xgamesave::write_no_more();
    let _ = RUNNING.set(Mutex::new(Running {
        title: Title { base },
        course: Course::new(plan),
        scene: Scene {
            name: scene,
            sky: Sky::new(sky),
            said: false,
            idled: 0,
        },
        began: Instant::now(),
        script: None,
        frame: u64::MAX,
    }));
    // SAFETY: the caller's promise; refused unless the bytes there are that call.
    let hook = unsafe {
        xiaohu_loader::callhook::redirect_call(
            base + SCRIPT_RUN_CALL,
            base + SCRIPT_RUN,
            run_script,
        )
    };
    if let Err(e) = hook {
        tracing::warn!("test drive: NONE: title+{SCRIPT_RUN_CALL:#x} left as it is: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_takes_the_city_or_points() {
        let city = parse(" city ").unwrap().plan;
        assert_eq!(
            (city.to, city.driver, city.speed, city.flags),
            (Where::City(None), true, 40.0, RECKLESS)
        );
        let plan = parse("City,heading=90,way=slide,speed=25,flags=0x10,after=5,for=60")
            .unwrap()
            .plan;
        let Where::City(Some(compass)) = plan.to else {
            panic!("{plan:?}")
        };
        assert!((compass - TAU / 4.0).abs() < 1e-5);
        assert_eq!((plan.driver, plan.speed, plan.flags), (false, 25.0, 16));
        assert_eq!((plan.after.as_secs(), plan.lasts.as_secs()), (5, 60));
        // As the END line gives it.
        let way = parse("-2394.8/-5665.1/3.8+0.0/100.0/-1.5,flags=12")
            .unwrap()
            .plan;
        assert_eq!(
            way.to,
            Where::Points(vec![[-2394.8, -5665.1, 3.8], [0.0, 100.0, -1.5]])
        );
        assert_eq!(way.flags, 12);
    }

    #[test]
    fn what_is_not_understood_is_refused() {
        for text in [
            "1",
            "on",
            "1/2/3",
            "1/2+3/4/5",
            "1/2/3/4+1/2/3",
            "1/2/3+NaN/2/3",
            "1/2/3+99999/2/3",
            "city,heading",
            "city,heading=400",
            "1/2/3+4/5/6,heading=10",
            "city,way=fly",
            "city,speed=0",
            "city,speed=NaN",
            "city,flags=x",
            "city,flags=0xZ",
            "city,for=1",
            "city,wat=1",
            "city,",
            "city,seat=2",
            "city,start=1/2",
            "stay,start=1/2/3",
            "stay,heading=1",
            "city,route=1/2/3",
            "city,stand=-1",
            "stay,time=25:00",
            "stay,clock=stop,clock=wat",
            "stay,clock=run",
            "stay,weather=a b",
        ] {
            assert!(parse(text).is_err(), "{text}");
        }
    }

    #[test]
    fn a_scene_is_a_line_of_the_drive_and_takes_changes() {
        for name in scenes::NAMES {
            let Asked { scene, plan, sky } = parse_scene(name).unwrap();
            assert_eq!(scene.as_deref(), Some(name));
            assert!(
                sky.time.is_some() && !sky.runs && sky.weather.is_some(),
                "{name}: the sky is held"
            );
            if name == "parking" {
                assert_eq!(plan.to, Where::Stay);
                continue;
            }
            assert_eq!(
                (plan.driver, plan.seat),
                (false, Seat::Must),
                "{name}: moved, in the car"
            );
            match &plan.to {
                Where::City(_) => assert!(plan.start.is_some(), "{name}"),
                Where::Points(points) => {
                    let steps = || points.windows(2).map(|w| flat(w[0], w[1]));
                    // The way is as long as the drive takes, and no two points are a jump apart.
                    assert!(
                        steps().sum::<f32>() > plan.speed * plan.lasts.as_secs_f32(),
                        "{name}"
                    );
                    assert!(steps().all(|s| s < 200.0), "{name}");
                }
                Where::Stay => panic!("{name}"),
            }
        }
        let night = parse_scene(" rain , time=22:30,for=20,weather=thunderstorm").unwrap();
        assert_eq!(
            (night.sky.time, night.plan.lasts.as_secs()),
            (Some((22, 30)), 20)
        );
        assert_eq!(night.sky.weather.unwrap().names.len(), 1);
        let frozen = parse_scene("city-day,route=1/2/3+4/5/6").unwrap();
        assert_eq!(
            frozen.plan.to,
            Where::Points(vec![[1.0, 2.0, 3.0], [4.0, 5.0, 6.0]])
        );
        for text in ["", "city", "tunnel", "rain,", "rain,wat=1"] {
            assert!(parse_scene(text).is_err(), "{text}");
        }
    }

    #[test]
    fn the_titles_weathers_are_found_as_it_finds_them() {
        let preset = [0.0f32, 0.0, 0.0, 0.0, 0.0, 0.0, 0.75, 0.0].map(f32::to_bits);
        let preset = Box::new([0u64, 1, 2, 3].map(|i| {
            u64::from(preset[2 * i as usize]) | u64::from(preset[2 * i as usize + 1]) << 32
        }));
        let mut kinds = vec![0u64; 3 * KIND / 8];
        for (i, name) in [11u64, 22, 33].into_iter().enumerate() {
            kinds[i * KIND / 8] = name;
        }
        kinds[(KIND + KIND_PRESET) / 8] = preset.as_ptr() as u64;
        let aliases = [44u64 | 22 << 32];
        // The part of the title's data that holds the four words, and nothing before it.
        let mut words = vec![0u64; (ALIASES - KIND_COUNT) / 8 + 1];
        let title = Title {
            base: (words.as_ptr() as usize).wrapping_sub(KIND_COUNT),
        };
        assert_eq!(title.kind(22), None, "nothing loaded yet");
        words[0] = 3;
        words[(KINDS - KIND_COUNT) / 8] = kinds.as_ptr() as u64;
        // The number of aliases is the upper half of its word.
        words[(ALIAS_COUNT - 4 - KIND_COUNT) / 8] = 1 << 32;
        words[(ALIASES - KIND_COUNT) / 8] = aliases.as_ptr() as u64;
        let title = Title {
            base: (words.as_ptr() as usize).wrapping_sub(KIND_COUNT),
        };
        assert_eq!(
            title.kind(22),
            Some(Kind {
                name: 22,
                rain: 0.75
            })
        );
        assert_eq!(
            title.kind(44),
            Some(Kind {
                name: 22,
                rain: 0.75
            }),
            "a name that stands for another"
        );
        assert_eq!(
            title.kind(33),
            Some(Kind {
                name: 33,
                rain: 0.0
            }),
            "a kind without a preset"
        );
        assert_eq!(title.kind(55), None);
    }

    #[test]
    fn it_is_for_the_bench_only() {
        let bench = [
            (SWITCH, "city"),
            ("XIAOHU_DATA_DIR", r"E:\runs"),
            ("XIAOHU_INPUT_SCRIPT", r"E:\in.txt"),
        ];
        let env = |leave_out: &'static str| {
            move |name: &str| {
                bench
                    .iter()
                    .find(|v| v.0 == name && v.0 != leave_out)
                    .map(|v| v.1.to_owned())
            }
        };
        assert!(matches!(asked(true, env("")), Some(Ok(_))));
        assert!(
            asked(true, env(SWITCH)).is_none(),
            "without the switch there is nothing"
        );
        let both = |name: &str| {
            if name == SCENE {
                Some("rain".to_owned())
            } else {
                env("")(name)
            }
        };
        assert!(
            matches!(asked(true, both), Some(Err(_))),
            "one of the two only"
        );
        let scene = |name: &str| if name == SWITCH { None } else { both(name) };
        assert!(matches!(
            asked(true, scene),
            Some(Ok(Asked { scene: Some(_), .. }))
        ));
        assert!(matches!(asked(false, scene), Some(Err(_))));
        assert!(
            matches!(asked(false, env("")), Some(Err(_))),
            "another build"
        );
        assert!(matches!(asked(true, env("XIAOHU_DATA_DIR")), Some(Err(_))));
        assert!(matches!(
            asked(true, env("XIAOHU_INPUT_SCRIPT")),
            Some(Err(_))
        ));
    }

    #[test]
    fn a_native_is_known_by_its_number() {
        let mut code = vec![0x90; HANDLER];
        assert!(!DRIVE_TO.is_itself(&code));
        code[136..144].copy_from_slice(&DRIVE_TO.number.to_le_bytes());
        assert!(DRIVE_TO.is_itself(&code) && !GROUND.is_itself(&code));
        let mut numbers = ALL.map(|n| n.number);
        numbers.sort_unstable();
        assert!(numbers.windows(2).all(|w| w[0] != w[1]));
    }

    #[test]
    fn words_hold_what_the_title_reads() {
        assert_eq!(
            vector([1.0, -2.0, 3.5]),
            [0xC000_0000_3F80_0000, 0x4060_0000]
        );
        assert_eq!(point_of(vector([1.0, -2.0, 3.5])), [1.0, -2.0, 3.5]);
        assert_eq!((size_of::<Context>(), align_of::<Words>()), (24, 16));
    }

    #[test]
    fn nodes_and_links_are_read_as_the_title_keeps_them() {
        let mut node = [0u8; NODE];
        node[..4].copy_from_slice(&(-10.5f32).to_le_bytes());
        node[4..8].copy_from_slice(&20.0f32.to_le_bytes());
        node[8..12].copy_from_slice(&3.0f32.to_le_bytes());
        node[0x26..0x28].copy_from_slice(&300i16.to_le_bytes());
        (node[0x2B], node[0x2C], node[0x2D]) = (1, 4, 9);
        let want = Node {
            at: [-10.5, 20.0, 3.0],
            class: 1,
            density: 9,
            dead_end: false,
            water: false,
        };
        assert_eq!((node_of(&node), links_of(&node)), (want, (300, 4)));
        (node[0x0C], node[0x2E]) = (8, 1);
        assert_eq!(
            node_of(&node),
            Node {
                dead_end: true,
                water: true,
                ..want
            }
        );
        node[0x27] = 0xFF;
        assert_eq!(links_of(&node), (0, 0), "a place before the first is none");
        let mut link = [0u8; LINK];
        link[4..8].copy_from_slice(&0x0003_0012u32.to_le_bytes());
        (link[0x14], link[0x1B]) = (4, 2);
        assert_eq!(
            link_of(&link),
            Link {
                to: 0x0003_0012,
                lanes: 2,
                shortcut: true
            }
        );
    }

    #[test]
    fn a_piece_of_the_road_map_is_found_through_the_titles_table() {
        // The title's road map, as far as it is read.
        let mut paths = vec![0u64; PIECES / 8 + PIECE_COUNT];
        let mut nodes = vec![0u8; 3 * NODE + 8];
        let start = nodes.as_ptr().align_offset(8);
        for (i, x) in [0.0f32, 30.0, 60.0].into_iter().enumerate() {
            let node = &mut nodes[start + i * NODE..][..NODE];
            node[..4].copy_from_slice(&x.to_le_bytes());
            (node[0x26], node[0x2C]) = (i as u8, 1);
        }
        let mut links = vec![0u64; 3 * LINK / 8];
        links[4] = (2u64 << 16 | 7) << 32; // node 1's link, to node 2 of piece 7
        links[7] = 1 << 24;
        let piece = [
            nodes.as_ptr() as u64 + start as u64,
            3,
            links.as_ptr() as u64,
        ];
        paths[PIECES / 8 + 7] = piece.as_ptr() as u64;
        // The one word of the title's image that is read.
        let word = Box::new(paths.as_ptr() as u64);
        let title = Title {
            base: &raw const *word as usize - PATHS,
        };
        assert_eq!(title.nearest([32.0, 0.0, 0.0], 50.0), Some(1 << 16 | 7));
        assert_eq!(title.nearest([32.0, 0.0, 0.0], 1.0), None);
        assert_eq!(
            title.links(1 << 16 | 7),
            [Link {
                to: 2 << 16 | 7,
                lanes: 1,
                shortcut: false
            }]
        );
        assert_eq!(title.node(2 << 16 | 7).unwrap().at, [60.0, 0.0, 0.0]);
        assert_eq!(
            (
                title.node(3 << 16 | 7),
                title.node(8),
                title.node(0xFFFF_FFFF)
            ),
            (None, None, None)
        );
    }
}
