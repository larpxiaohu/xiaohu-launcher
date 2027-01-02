//! The running title as the scenes ask it: its own natives, called as its scripts do, and its road map and kinds of weather, read as it reads them.
//!
//! The places, numbers and layouts are those of Classic's `apps/xiaohu/src/test_drive.rs`, for the same build of the title; the texts there say how
//! each was found. What a scene of Native does not do is left out: cars, weapons, slow motion.
use std::f32::consts::{PI, TAU};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

use super::course::{Handle, Near, World};
use super::route::{Link, Node, NodeId, Point, Roads, flat};
use super::sky::{Heavens, Kind};
use crate::title::get;

/// One of the title's natives: where its handler is, and the number the handler carries.
#[derive(Clone, Copy)]
pub(super) struct Native {
    pub(super) at: usize,
    number: u64,
}

const fn native(at: usize, number: u64) -> Native {
    Native { at, number }
}

// An entity and a vector take two arguments each, everything else one. Angles are radians.
/// `() -> frames`
pub(super) const FRAME_COUNT: Native = native(0x3E8_5700, 0x030E_FF3E_8820_56A7);
/// `() -> ped`
const PLAYER_PED: Native = native(0x450_4480, 0x6471_F11F_F69D_8A77);
/// `(entity) -> bool`
const EXISTS: Native = native(0x3C0_7510, 0xD1F0_E988_2BD4_2914);
/// `(entity, bool) -> vector`
const COORDS: Native = native(0x3C0_9D00, 0x6C66_0BB2_5792_A0F9);
/// `(entity, vector, heading, bool, bool, float)`
const SET_COORDS_AND_HEADING: Native = native(0x3C1_35B0, 0xA3DF_0FC3_F6E7_1CA9);
/// `(entity, bool)`
const FREEZE: Native = native(0x3C0_8A00, 0x294E_68AB_8261_0485);
/// `(entity, bool)`
const SET_INVINCIBLE: Native = native(0x3C1_4370, 0x3BD9_0347_5A3C_78C9);
/// `(entity, bool)`
const SET_CAN_BE_DAMAGED: Native = native(0x3C1_3310, 0x46F1_79E0_F2F9_2ADD);
/// `(player)`
const CLEAR_WANTED: Native = native(0x44F_D1D0, 0x39D4_C7A1_A4BE_6172);
/// `(player, level, 0, bool, bool)`: by how scripts call it, not proven. Only looked at when a scene asks for the police ([`has_police`]).
pub(super) const SET_WANTED: Native = native(0x450_7EF0, 0x9204_68BD_6B92_B932);
/// `(vector, float *height, vector *normal) -> bool`
const GROUND: Native = native(0x3E8_5910, 0x9CE6_1954_D5D6_3565);
/// `() -> hours`, and minutes: of the title's calendar.
const CLOCK_HOURS: Native = native(0x3CD_0E10, 0x3D4E_6E66_37D3_0DF7);
const CLOCK_MINUTES: Native = native(0x3CD_0E60, 0x47DC_2440_B1E9_DDCE);
/// `(hour, minute, second, bool)`
const SET_CLOCK: Native = native(0x3CD_69A0, 0x04D2_1127_C5AD_3A60);
/// `(bool, unused)`: as long as the calling script lives. (Called from any script but one that stays it hangs the title: [`super::run_script`].)
const PAUSE_CLOCK: Native = native(0x3CD_53C0, 0x6D40_C881_B2E5_A6F3);
/// `(name, now, stays, bool over time, seconds, bool, bool)`: with 1, 1, 0 at once and for good.
const SET_WEATHER: Native = native(0x3E9_20D0, 0x01F6_A4A5_A6E8_B0E5);
/// `(u32 *from, u32 *to, float *part)`
const WEATHER_NOW: Native = native(0x3E8_89D0, 0xCBD0_EB0D_F539_864D);
/// `()`: the player's camera straight behind them.
const RESET_CAMERA: Native = native(0x3CD_6210, 0x9594_1094_E5DD_8264);
/// `() -> bool`: the camera that wanders about a player who does nothing.
pub(super) const IDLE_CAMERA: Native = native(0x3CD_3DC0, 0x7A1B_32DF_74B5_2D9A);
/// `()`: sends it away.
pub(super) const END_IDLE_CAMERA: Native = native(0x3CD_9730, 0x2C3F_3E76_6539_A5C9);

const ALL: [Native; 19] = [
    FRAME_COUNT,
    PLAYER_PED,
    EXISTS,
    COORDS,
    SET_COORDS_AND_HEADING,
    FREEZE,
    SET_INVINCIBLE,
    SET_CAN_BE_DAMAGED,
    CLEAR_WANTED,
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
const HANDLER: usize = 0x140;

impl Native {
    /// Whether the handler's code carries this native's number.
    fn is_itself(&self, code: &[u8]) -> bool {
        code.windows(8).any(|w| w == self.number.to_le_bytes())
    }
}

/// The title's road map: a pointer to an object with a table of its pieces.
const PATHS: usize = 0xA9E_88C0;
const PIECES: usize = 0xC30;
const PIECE_COUNT: usize = 0x12C0;
const NODE: usize = 0x34;
const LINK: usize = 0x20;

/// The title's kinds of weather: their number, a pointer to them, and before that, names that stand for others: their number and a pointer to pairs
/// of names.
const KIND_COUNT: usize = 0xAB4_5E80;
const KINDS: usize = 0xAB4_5EB8;
/// The places in that table of the two kinds the title mixes now.
const KINDS_NOW: usize = 0xAB4_6190;
const ALIAS_COUNT: usize = 0xAB4_5ED4;
const ALIASES: usize = 0xAB4_5ED8;
/// A kind: its name at 0, a pointer to its preset at 0x28, whose rain is at 0x18.
const KIND: usize = 0x38;
const KIND_PRESET: usize = 0x28;
const PRESET_RAIN: usize = 0x18;
const MOST_KINDS: u32 = 4096;
/// The title's search in both, from which these places are: it must be as it was read.
const FIND_KIND: usize = 0x1CD_5210;
const FIND_KIND_CODE: [u8; 88] = [
    0x8B, 0x05, 0xBE, 0x0C, 0xE7, 0x08, 0x48, 0x85, 0xC0, 0x74, 0x1D, 0x48, 0x8B, 0x15, 0xB6,
    0x0C,
    0xE7, 0x08, 0x45, 0x31, 0xC0, 0x42, 0x39, 0x0C, 0xC2, 0x75, 0x05, 0x42, 0x8B, 0x4C, 0xC2,
    0x04,
    0x49, 0xFF, 0xC0, 0x4C, 0x39, 0xC0, 0x75, 0xED, 0x8B, 0x15, 0x42, 0x0C, 0xE7, 0x08, 0xB8,
    0xFF,
    0xFF, 0xFF, 0xFF, 0x48, 0x85, 0xD2, 0x74, 0x1B, 0x4C, 0x8B, 0x0D, 0x69, 0x0C, 0xE7, 0x08,
    0x45,
    0x31, 0xC0, 0x41, 0x39, 0x09, 0x74, 0x0D, 0x49, 0xFF, 0xC0, 0x49, 0x83, 0xC1, 0x38, 0x4C,
    0x39,
    0xC2, 0x75, 0xEF, 0xC3, 0x44, 0x89, 0xC0, 0xC3,
];

/// The arguments and the answers of a native; the title reads vectors from here as they are.
#[repr(C, align(16))]
struct Words([u64; 16]);

/// What a handler reads.
#[repr(C)]
struct Context {
    args: *const u64,
    ret: *mut u64,
    arg_count: u32,
    ret_count: u32,
}

/// The running title, on its script thread.
pub(super) struct Title {
    pub(super) base: usize,
    /// The loaded game has a small map.
    pub(super) map: bool,
    /// `look=ahead`: the camera is put behind the player again behind every bend.
    pub(super) ahead: Option<Ahead>,
}

/// The camera of a player who is moved along the way (`look=ahead`; without it as before).
///
/// The title's camera goes behind a player who walks, not behind one who is put somewhere: it is put behind them once, while they stand, and keeps that
/// heading for the whole way. So where the way goes another way than at its start, the camera looks across it, and at 12 m/s every frame brings 3 to 5 % of
/// the picture in at one edge (run `opus-pair430-1-2B-150`, 1 Jan 2027: 0.00 % wherever the way goes east, as at its start, and 142 to 149 of 300 frames at
/// rest; 2.6 to 5.1 % and none of 300 where it goes south or north, which is most of it). Whatever rests while the view does not turn
/// (`engine/gather_rest.rs`, `engine/mirror_rest.rs`) hardly ever rested on such a way.
///
/// Putting the camera behind the player is a cut to the title (in that run nothing rested for two seconds behind the one at the start), so it is not done
/// in every frame of a bend: once for a bend, when the way has turned the player more than [`Ahead::OFF`] from where the camera looks and has all but done
/// turning them. Less than that is left: it brings less in at the edge than the strictest rest allows.
pub(super) struct Ahead {
    /// The headings the camera was last put behind and the player had in the frame before, as bits; [`Ahead::NONE`]: none yet.
    behind: AtomicU32,
    before: AtomicU32,
    /// How often the camera was put behind the player.
    cuts: AtomicU32,
    /// A frame that turns the player less than this is the end of a bend (radians).
    still: f32,
}

impl Ahead {
    const NONE: u32 = u32::MAX;
    /// So far the player may be turned from where the camera looks (radians; 3 degrees: at 12 m/s that moves the camera 1 cm a frame across its view, a
    /// fifth of a hundredth of the picture at 5 m, where the strictest rest allows a quarter).
    const OFF: f32 = 0.052;
    /// What a frame turns the player by at the end of a bend, for each metre a second of the way (radians; 0.05 degrees at 12 m/s). The way turns them by
    /// what is left, times the frame's step over 8 m (`BEND` of the course): at 60 frames a second 2 degrees are still to come then, at fewer frames less,
    /// at a walk as at a run. That is less than [`Ahead::OFF`], so a bend is one cut.
    const STILL: f32 = 0.000_072_7;

    /// `speed`: of the way, metres a second.
    pub(super) fn new(speed: f32) -> Ahead {
        Ahead { behind: AtomicU32::new(Ahead::NONE), before: AtomicU32::new(Ahead::NONE), cuts: AtomicU32::new(0), still: Ahead::STILL * speed }
    }

    /// The player is placed with this heading: whether the camera has to be put behind them now. (Not the first time: the way itself does that once they
    /// stand.)
    pub(super) fn turned(&self, heading: f32) -> bool {
        let apart = |bits: u32| ((heading - f32::from_bits(bits) + PI).rem_euclid(TAU) - PI).abs();
        let (behind, before) = (self.behind.load(Relaxed), self.before.swap(heading.to_bits(), Relaxed));
        if behind == Ahead::NONE {
            self.behind.store(heading.to_bits(), Relaxed);
            return false;
        }
        let turned = apart(behind) > Ahead::OFF && apart(before) < self.still;
        if turned {
            self.behind.store(heading.to_bits(), Relaxed);
            self.cuts.fetch_add(1, Relaxed);
        }
        turned
    }

    /// How often the camera was put behind the player so far.
    pub(super) fn cuts(&self) -> u32 {
        self.cuts.load(Relaxed)
    }
}

fn float(v: f32) -> u64 {
    u64::from(v.to_bits())
}

fn vector(p: Point) -> [u64; 2] {
    [float(p[0]) | float(p[1]) << 32, float(p[2])]
}

fn point_of(words: [u64; 2]) -> Point {
    [f32::from_bits(words[0] as u32), f32::from_bits((words[0] >> 32) as u32), f32::from_bits(words[1] as u32)]
}

/// A pointer worth following.
pub(super) fn pointer(p: usize) -> Option<usize> {
    (p >= 0x1_0000 && p < 0x8000_0000_0000 && p.is_multiple_of(8)).then_some(p)
}

/// Which of these places is not what it should be in the program at `base`. (A jump of ours at a handler's beginning is not in the way: the number
/// stands further in.)
///
/// # Safety
/// The program of this build is mapped at `base`.
pub(super) unsafe fn missing(base: usize) -> Option<String> {
    // SAFETY: code of the mapped program.
    let code = |at: usize, len: usize| unsafe { std::slice::from_raw_parts((base + at) as *const u8, len) };
    if let Some(other) = ALL.iter().find(|n| !n.is_itself(code(n.at, HANDLER))) {
        return Some(format!("title+{:#x} is not the native it should be", other.at));
    }
    (code(FIND_KIND, FIND_KIND_CODE.len()) != FIND_KIND_CODE).then(|| format!("title+{FIND_KIND:#x} is not the search for a weather it should be"))
}

/// Whether the native that sends the police is the one it should be.
///
/// # Safety
/// As for [`missing`].
pub(super) unsafe fn has_police(base: usize) -> bool {
    // SAFETY: code of the mapped program.
    SET_WANTED.is_itself(unsafe { std::slice::from_raw_parts((base + SET_WANTED.at) as *const u8, HANDLER) })
}

impl Title {
    /// Calls a native as the title's scripts do. Only from [`super::run_script`]: the script thread, no script inside its interpreter.
    pub(super) fn call(&self, native: Native, args: &[u64], answers: u32) -> [u64; 2] {
        let (mut given, mut answer) = (Words([0; 16]), Words([0; 16]));
        given.0[..args.len()].copy_from_slice(args);
        let mut context = Context { args: given.0.as_ptr(), ret: answer.0.as_mut_ptr(), arg_count: args.len() as u32, ret_count: answers };
        // SAFETY: a native of this build, looked at in [`missing`], with the arguments it takes.
        unsafe {
            let native: unsafe extern "system" fn(*mut Context) = std::mem::transmute(self.base + native.at);
            native(&mut context);
        }
        [answer.0[0], answer.0[1]]
    }

    /// Yes or no.
    pub(super) fn is(&self, native: Native, args: &[u64]) -> bool {
        self.call(native, args, 1)[0] as u8 != 0
    }

    fn entity(&self, native: Native, args: &[u64]) -> Option<Handle> {
        let handle = self.call(native, args, 2);
        (handle != [0, 0] && self.is(EXISTS, &handle)).then_some(handle)
    }

    /// A piece of the road map, if it is loaded: its nodes, their number, its links.
    fn piece(&self, i: usize) -> Option<(usize, usize, usize)> {
        if i >= PIECE_COUNT {
            return None;
        }
        // SAFETY: the title's own road map, read as its natives read it, on the thread they run on; a piece that is not loaded has no entry or no
        // nodes.
        unsafe {
            let paths = pointer(get(self.base + PATHS))?;
            let piece = pointer(get(paths + PIECES + i * 8))?;
            let nodes = pointer(get(piece))?;
            Some((nodes, usize::from(get::<u16>(piece + 8)), get(piece + 0x10)))
        }
    }

    /// Where the title keeps node `id`, and the links of its piece.
    fn node_at(&self, id: NodeId) -> Option<(usize, usize)> {
        let (nodes, count, links) = self.piece(id as usize & 0xFFFF)?;
        let i = (id >> 16) as usize;
        (i < count).then_some((nodes + i * NODE, links))
    }
}

/// A node as the title has it: the place, flags at 0x0C (3: water), the place of its first link among those of its piece at 0x26, its road's class at
/// 0x2B, the number of its links, its traffic, and whether it leads nowhere.
fn node_of(bytes: &[u8; NODE]) -> Node {
    let word = |at: usize| u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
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
    Link { to: u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]), lanes: bytes[0x1B], shortcut: bytes[0x14] & 4 != 0 }
}

impl Roads for Title {
    fn node(&self, id: NodeId) -> Option<Node> {
        // SAFETY: a node of a loaded piece.
        self.node_at(id).map(|(at, _)| node_of(&unsafe { get(at) }))
    }

    fn links(&self, id: NodeId) -> Vec<Link> {
        let Some((at, links)) = self.node_at(id) else { return Vec::new() };
        let Some(links) = pointer(links) else { return Vec::new() };
        // SAFETY: a node of a loaded piece, and its links, which are of the same piece.
        unsafe {
            let (first, count) = links_of(&get(at));
            (first..first + count).map(|i| link_of(&get(links + i * LINK))).collect()
        }
    }

    fn nearest(&self, at: Point, within: f32) -> Option<NodeId> {
        let mut best: Option<(f32, NodeId)> = None;
        for piece in 0..PIECE_COUNT {
            let Some((nodes, count, _)) = self.piece(piece) else { continue };
            for i in 0..count {
                // SAFETY: a node of a loaded piece.
                let bytes: [u8; NODE] = unsafe { get(nodes + i * NODE) };
                let node = node_of(&bytes);
                let far = flat(node.at, at);
                if node.drivable() && !node.dead_end && links_of(&bytes).1 > 0 && far <= best.map_or(within, |b| b.0) {
                    best = Some((far, (i as u32) << 16 | piece as u32));
                }
            }
        }
        best.map(|b| b.1)
    }
}

/// What has to do with cars is never asked: [`super::asked`] takes no scene with one.
impl World for Title {
    fn small_map(&self) -> Option<bool> {
        self.map.then(crate::render::laid::draws_radar)
    }

    fn player(&self) -> Option<Handle> {
        self.entity(PLAYER_PED, &[])
    }

    fn at(&self, [a, b]: Handle) -> Point {
        point_of(self.call(COORDS, &[a, b, 1], 2))
    }

    fn car_of(&self, _: Handle) -> Option<Handle> {
        None
    }

    fn car_near(&self, _: Point, _: f32) -> Near {
        Near { car: None, unfinished: false }
    }

    fn seat(&self, _: Handle, _: Handle) {}

    fn start_engine(&self, _: Handle) {}

    fn drive(&self, _: Handle, _: Handle, _: Point, _: f32, _: u32) {}

    fn stop_driving(&self, _: Handle) {}

    fn place(&self, [a, b]: Handle, at: Point, heading: f32) {
        let [x, y] = vector(at);
        self.call(SET_COORDS_AND_HEADING, &[a, b, x, y, float(heading), 0, 0, 0], 0);
        if let Some(ahead) = self.ahead.as_ref().filter(|ahead| ahead.turned(heading)) {
            self.call(RESET_CAMERA, &[], 0);
            // (The log's lines of what rests count the two seconds behind each as "a cut".)
            tracing::info!("test drive: the camera is put behind the player, who was turned (look=ahead): {} times so far", ahead.cuts());
        }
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

    fn look_ahead(&self) {
        self.call(RESET_CAMERA, &[], 0);
    }

    fn ground(&self, at: Point) -> Option<f32> {
        let [x, y] = vector(at);
        let (mut height, mut normal) = (0.0f32, Words([0; 16]));
        let args = [x, y, (&raw mut height) as u64, normal.0.as_mut_ptr() as u64];
        self.is(GROUND, &args).then_some(height)
    }
}

impl Heavens for Title {
    fn clock(&self) -> (u32, u32) {
        (self.call(CLOCK_HOURS, &[], 1)[0] as u32, self.call(CLOCK_MINUTES, &[], 1)[0] as u32)
    }

    fn set_clock(&self, hour: u32, minute: u32) {
        self.call(SET_CLOCK, &[u64::from(hour), u64::from(minute), 0, 0], 0);
    }

    fn stop_clock(&self) {
        self.call(PAUSE_CLOCK, &[1, 0], 0);
    }

    fn kind(&self, name: u32) -> Option<Kind> {
        // SAFETY: the title's own tables, read as its search reads them ([`FIND_KIND`]), on the thread its natives run on; empty before it has loaded
        // them.
        unsafe {
            let mut name = name;
            let aliases: u32 = get(self.base + ALIAS_COUNT);
            if (1..=MOST_KINDS).contains(&aliases) {
                let pairs = pointer(get(self.base + ALIASES))?;
                for i in 0..aliases as usize {
                    let [from, to]: [u32; 2] = get(pairs + i * 8);
                    if from == name {
                        name = to;
                    }
                }
            }
            let count: u32 = get(self.base + KIND_COUNT);
            if !(1..=MOST_KINDS).contains(&count) {
                return None;
            }
            let kinds = pointer(get(self.base + KINDS))?;
            let kind = (0..count as usize).map(|i| kinds + i * KIND).find(|&kind| get::<u32>(kind) == name)?;
            let rain = pointer(get(kind + KIND_PRESET)).map_or(0.0, |preset| get(preset + PRESET_RAIN));
            Some(Kind { name, rain })
        }
    }

    fn weather(&self) -> (u32, u32) {
        // SAFETY: words of the title's image. The native itself takes the two places as they are.
        let (count, places): (u32, [u32; 2]) = unsafe { (get(self.base + KIND_COUNT), get(self.base + KINDS_NOW)) };
        if places.iter().any(|&place| place >= count) {
            return (0, 0);
        }
        let (mut from, mut to, mut part) = (0u32, 0u32, 0.0f32);
        self.call(WEATHER_NOW, &[(&raw mut from) as u64, (&raw mut to) as u64, (&raw mut part) as u64], 0);
        (from, to)
    }

    fn set_weather(&self, name: u32) {
        crate::engine::weather::set_by_us();
        self.call(SET_WEATHER, &[u64::from(name), 1, 1, 0, float(0.0), 0, 0], 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nodes_and_links_are_read_as_the_title_keeps_them() {
        let mut node = [0u8; NODE];
        for (at, v) in [(0, 1.5f32), (4, -2.0), (8, 3.0)] {
            node[at..at + 4].copy_from_slice(&v.to_le_bytes());
        }
        (node[0x0C], node[0x26], node[0x2B], node[0x2C], node[0x2D], node[0x2E]) = (8, 7, 2, 3, 9, 1);
        assert_eq!(node_of(&node), Node { at: [1.5, -2.0, 3.0], class: 2, density: 9, dead_end: true, water: true });
        assert_eq!(links_of(&node), (7, 3));
        node[0x26..0x28].copy_from_slice(&(-1i16).to_le_bytes());
        assert_eq!(links_of(&node), (0, 0));
        let mut link = [0u8; LINK];
        link[4..8].copy_from_slice(&0x0002_0011u32.to_le_bytes());
        (link[0x14], link[0x1B]) = (4, 2);
        assert_eq!(link_of(&link), Link { to: 0x0002_0011, lanes: 2, shortcut: true });
    }

    #[test]
    fn a_handler_is_known_by_the_number_in_its_code() {
        let mut code = vec![0x90; HANDLER];
        assert!(!GROUND.is_itself(&code));
        code[136..144].copy_from_slice(&GROUND.number.to_le_bytes());
        assert!(GROUND.is_itself(&code) && !FREEZE.is_itself(&code));
    }

    /// The headings of a way that turns the player by `by` from `from`, a fortieth of what is left in every frame (12 m/s, 60 frames a second), for `frames`.
    fn bend(from: f32, by: f32, frames: usize) -> Vec<f32> {
        slow_bend(from, by, frames, 0.975)
    }

    /// The same where every frame leaves so much of what was left.
    fn slow_bend(from: f32, by: f32, frames: usize, left: f32) -> Vec<f32> {
        (1..=frames).map(|n| (from + by * (1.0 - left.powi(n as i32))).rem_euclid(TAU)).collect()
    }

    #[test]
    fn the_camera_is_put_behind_the_player_once_for_a_bend_and_left_alone_on_a_straight_stretch() {
        let ahead = Ahead::new(12.0);
        // Standing, and a straight stretch: the way itself put the camera behind them.
        assert!((0..600).all(|_| !ahead.turned(1.0)) && ahead.cuts() == 0);
        // A corner of 90 degrees: once, when the player has all but been turned, and not more than 3 degrees before the end.
        let corner = bend(1.0, 0.5 * PI, 600);
        let cuts: Vec<usize> = (0..corner.len()).filter(|&n| ahead.turned(corner[n])).collect();
        assert_eq!((cuts.len(), ahead.cuts()), (1, 1), "{cuts:?}");
        assert!((100..240).contains(&cuts[0]) && (1.0 + 0.5 * PI - corner[cuts[0]]).abs() < Ahead::OFF, "{cuts:?}");
        // A road that wanders 2 degrees to one side and back: never.
        let road = Ahead::new(12.0);
        let wanders = [2.0].into_iter().chain(bend(2.0, 0.035, 300)).chain(bend(2.035, -0.035, 300));
        assert_eq!(wanders.filter(|&heading| road.turned(heading)).count(), 0);
        // A bend of 5 degrees: once.
        let road = Ahead::new(12.0);
        let slight = [2.0].into_iter().chain(bend(2.0, 0.087, 600));
        assert_eq!(slight.filter(|&heading| road.turned(heading)).count(), 1);
        // At a walk of 2 m/s a frame turns them by a sixth of that: one cut all the same, near the end.
        let walk = Ahead::new(2.0);
        let corner: Vec<f32> = [1.0].into_iter().chain(slow_bend(1.0, 0.5 * PI, 6000, 1.0 - 0.025 / 6.0)).collect();
        let cuts: Vec<usize> = (0..corner.len()).filter(|&n| walk.turned(corner[n])).collect();
        assert!(cuts.len() == 1 && (1.0 + 0.5 * PI - corner[cuts[0]]).abs() < Ahead::OFF, "{cuts:?}");
        // North is one heading, from whichever side.
        let north = Ahead::new(12.0);
        assert!(!north.turned(TAU - 0.03) && !north.turned(0.02) && !north.turned(0.0201) && north.cuts() == 0);
        assert!(!north.turned(0.03) && north.turned(0.0301) && north.cuts() == 1);
    }

    #[test]
    fn a_vector_goes_into_two_words_and_back() {
        let p = [1.5, -2.0, 30.25];
        assert_eq!(point_of(vector(p)), p);
        assert_eq!((pointer(0x1_0008), pointer(0x1_0001), pointer(8), pointer(usize::MAX - 7)), (Some(0x1_0008), None, None, None));
    }
}
