//! The two caches of bounced light are made anew at the console's pace (`XIAOHU_NATIVE_PC_PROBE_REST=1`; off until it is measured).
//!
//! With ray tracing the title keeps bounced light in two caches around the camera: one for the surfaces in view, one for what the rays hit. In every frame it
//! looks through both, chooses cells to renew, traces for them and lights them. It does so once a frame, so 30 times a second on the console and twice as
//! often here with 60 frames. `render/gi_pace.rs` leaves out a part of that (the look for changed light, and some of the cells); here a frame between two of
//! the console's leaves out all of it, on the card and in the recording. What is read from the caches stays what the last run wrote.
//!
//! **How.** One function a frame gets the caches ready ([`UPDATE`]) and says in a byte that they are at work ([`AT_WORK`]). The 21 places that record a part
//! of the work ask that byte. Here they ask one of ours ([`Own::at_work`]), which says no in a frame that rests. Two things must go on in such a frame:
//! the constants of the frame ([`tables`]), and the list of small lights the frame hands over: it has two sides that take turns, together with the sides of
//! the caches. As the caches' sides stand still at rest, the places that go by the list ask for a side of ours ([`Own::side`]).
//!
//! **When not.** Under 40 frames a second nothing rests, nor for two seconds after a load, a cut, a jump of the clock, a flash of lightning or a step into or
//! out of a building, nor in cutscenes, nor in a frame in which a lamp near the camera comes or goes (a shot, headlights). (Under 40 frames every second
//! one rests with `XIAOHU_NATIVE_PC_REST_SLOW=1`, and fewer with `.._SLOW_LESS=1`, both off by themselves: [`super::beats`].)
//!
//! **Without ray tracing** the work is there all the same: only the structures for the rays are taken away, so the title makes both caches anew in every
//! frame from rays that find nothing. They rest there as well, and a lamp near by that came or went wakes them there too, as
//! glass and water still read the caches.
//!
//! The places in the engine and the way are taken over from another project (`native/NOTICE.md`), the clock is [`super::water_rest`]'s.
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Mutex, OnceLock, PoisonError};

use xiaohu_native_game::hooks::Function;

use super::beats::{self, Who};
use super::parts::{EXPOSURE_REST, GATHER_DRIVE, GATHER_PACE, GATHER_REST, GI_CACHE_SPREAD, GI_CHECK_REST, MIRROR_DRIVE, MIRROR_DRY_AT_SPEED, MIRROR_REST, MIRROR_TURN, MIRROR_WIDE, MOTION_REST, PROBE_REST, REST_BY_ROOMS, SKY_REST, SKY_SLOW, STILL_REST};
use super::water_rest::{EARLY_US, PERIOD_US, Turn};

/// `update()`: the caches of a frame (push r14; push rsi; push rdi; push rbx; sub rsp, 0E8h), called once a frame.
const UPDATE: Function = Function { rva: 0x22_CBA0, entry: &[0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x81, 0xEC, 0xE8, 0, 0, 0], rip_relative: &[] };
/// `tables()`: records the first part of the work (push rsi; push rdi; push rbx; sub rsp, 40h), and before it the constants, by [`CONSTANTS`].
const TABLES: Function = Function { rva: 0x358_9A40, entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x40], rip_relative: &[] };
const CONSTANTS: usize = 0x357_3AD0;
/// Questions the update itself asks: whether there are rays, whether the camera was cut, whether the clock jumped.
pub(super) const RAYS: usize = 0x22_9B60;
pub(super) const CUT: usize = 0x202_E660;
pub(super) const TIME_JUMPS: usize = 0x356_5E20;

/// What the update leaves: the caches are at work; and of the last run that everything had to be made anew, that there was a cut, that it was in a hurry.
const AT_WORK: usize = 0x876_D283;
const ANEW: [usize; 3] = [0x876_D281, 0x876_D282, 0x876_D284];
/// With one of these at 1 or above, all cells are wanted at once.
const ALL_AT_ONCE: [usize; 2] = [0xAB4_8E98, 0xAB4_8EA0];
/// The side of the caches' tables; that of the smoke's light, which turns in every frame; and the count of the frames (16 bits).
const SIDE: usize = 0x876_AA30;
const SMOKE_SIDE: usize = 0x876_AA0C;
const FRAMES_SEEN: usize = 0x876_AA34;
/// The two sides of the frame's list of small lights: so many of 28 bytes, and behind them how many there are.
const LISTS: usize = 0x876_AA80;
const LIST: usize = 0xE04;
const COUNT: usize = 0xE00;
const LIGHT: usize = 28;
const MOST_LIGHTS: usize = COUNT / LIGHT;
/// The first two have a place of their own (the player's light is one). This word is [`NO_LIGHT`] while there is none.
const FIXED_LIGHTS: usize = 2;
const LIGHT_KIND: usize = 0x18;
const NO_LIGHT: u32 = 1;
/// The list that is drawn into the caches, and how many are in it.
const DRAWN: usize = 0x876_D2E0;
const DRAWN_COUNT: usize = 0x876_E0E0;
/// Where the boxes of the two caches lie (five corners each), and behind each where they lay before.
const BOXES: [usize; 2] = [0x876_D0A0, 0x876_D190];
const BEFORE: usize = 0x50;
type Corners = [[f32; 4]; 5];

/// `cmp byte ptr [AT_WORK], 1`, of whoever records a part of the work. (Five more that ask it light the smoke, and three draw the list of lights: they go on.)
#[rustfmt::skip]
const ASKED_BY: [usize; 21] = [
    0x357_44E7, 0x357_4BFA, 0x357_5943, 0x357_650C, 0x357_97D7, 0x357_A048, 0x357_A8F7, 0x357_ACB7, 0x357_B9A3, 0x357_C1D7, 0x357_C7E7,
    0x357_CCBA, 0x357_DA90, 0x358_05CC, 0x358_3EF4, 0x358_4540, 0x358_50D7, 0x358_55F0, 0x358_8117, 0x358_86F7, 0x358_9E7C,
];
/// A read of [`SIDE`] by whoever writes or draws the list of lights: `mov edx`, `mov eax`, `mov ecx` or `sub eax, dword ptr [SIDE]`.
const SIDE_READ_BY: [(usize, [u8; 2]); 8] = [
    (0x1E_6D06, [0x8B, 0x15]),
    (0x1E_6F72, [0x8B, 0x05]),
    (0x203_00FD, [0x8B, 0x05]),
    (0x203_0147, [0x8B, 0x05]),
    (0x358_41F2, [0x2B, 0x05]),
    (0x358_42E8, [0x8B, 0x0D]),
    (0x358_D0C0, [0x8B, 0x05]),
    (0x358_D0E5, [0x2B, 0x05]),
];

/// What the light of the place goes by: how far indoors the camera is, the building and the room, a flash of lightning, how far the clock went in a frame (s).
pub(super) const INDOORS: usize = 0xAB4_BE0C;
const BUILDING: usize = 0x9F1_48D8;
const ROOM: usize = 0x9E5_813C;
const LIGHTNING: usize = 0x9AA_CAC0;
const CLOCK_STEP: usize = 0x8D7_A990;
/// The frame's lamps, with their number; the camera in use of two.
pub(super) const LAMPS: usize = 0x6B5_2050;
pub(super) const LAMPS_COUNT: usize = 0x88C_D814;
pub(super) const CAMERAS: usize = 0xA94_BBB0;
pub(super) const CAMERA_IN_USE: usize = 0xA21_0D10;
pub(super) const CAMERA: usize = 0x730;
pub(super) const CAMERA_PLACE: usize = 0xF0;
/// Of a lamp, which begins with its place: the building it is a part of, and that it came off it.
pub(super) const LAMP: usize = 0x3D0;
pub(super) const MOST_LAMPS: usize = 0x180;
const LAMP_FIXTURE: usize = 0x288;
const LAMP_CAME_OFF: usize = 0x366;

/// Code that is compared before anything is put in place, beside what the detours and the changes compare themselves.
const CODE: [(usize, &[u8]); 8] = [
    (CONSTANTS, &[0x56, 0x48, 0x81, 0xEC, 0x40, 0x03, 0, 0]),
    (RAYS, &[0x48, 0x83, 0xEC, 0x28, 0xE8, 0x17, 0xC7, 0xD1, 0x04]),
    (CUT, &[0x80, 0x3D, 0x61, 0xBA, 0x73, 0x06, 0, 0x0F, 0x84, 0x03, 0xE7, 0xD7, 0x02, 0xB0, 0x01, 0xC3]),
    (TIME_JUMPS, &[0x8B, 0x05, 0x6A, 0x4B, 0x81, 0x05, 0x89, 0xC1, 0xF7, 0xD9, 0x0F, 0x48, 0xC8]),
    // cmp byte ptr [r12+r15+366h], 0; mov rdi, qword ptr [r12+r15+288h]; add r15, 3D0h.
    (0xDC_492C, &[0x43, 0x80, 0xBC, 0x3C, 0x66, 0x03, 0, 0, 0]),
    (0xDC_4937, &[0x4B, 0x8B, 0xBC, 0x3C, 0x88, 0x02, 0, 0]),
    (0xDC_4AA4, &[0x49, 0x81, 0xC7, 0xD0, 0x03, 0, 0]),
    // imul rax, rax, 730h; vmovaps xmm2, xmmword ptr [rax+rcx+0F0h].
    (0x22_D000, &[0x48, 0x69, 0xC0, 0x30, 0x07, 0, 0, 0xC5, 0xF8, 0x28, 0x94, 0x08, 0xF0, 0, 0, 0]),
];
/// What the engine's own code names: the place, where the displacement stands that leads there, and how many bytes the instruction has behind it.
const NAMED_AT: [(usize, usize, usize); 29] = [
    (UPDATE.rva, 0x22_99E7, 0),
    (RAYS, 0x22_CBE9, 0),
    (CUT, 0x22_CD09, 0),
    (TIME_JUMPS, 0x22_CD2B, 0),
    (TABLES.rva, 0xC4_CE7E, 0),
    (CONSTANTS, 0x358_9A55, 0),
    (AT_WORK, 0x22_CBEF, 0),
    (AT_WORK, 0x358_9A49, 1),
    (ANEW[0], 0x22_CD04, 0),
    (ANEW[1], 0x22_CD0F, 0),
    (ANEW[2], 0x22_CD62, 0),
    (ALL_AT_ONCE[0], 0x22_CD76, 0),
    (ALL_AT_ONCE[1], 0x22_CD6E, 0),
    (SIDE, 0x22_D1F9, 0),
    (SMOKE_SIDE, 0x22_D20A, 0),
    (FRAMES_SEEN, 0x22_D21B, 0),
    (LISTS, 0x22_D15C, 0),
    (DRAWN, 0x22_D163, 0),
    (DRAWN_COUNT, 0x22_D184, 0),
    (BOXES[0], 0x22_CC16, 0),
    (INDOORS, 0x22_CD4F, 0),
    (BUILDING, 0x51A_1127, 0),
    (ROOM, 0x51A_113A, 0),
    (LIGHTNING, 0x49_750F, 0),
    (CLOCK_STEP, 0x356_5E22, 0),
    (LAMPS, 0xDC_4928, 0),
    (LAMPS_COUNT, 0xDC_4A9D, 0),
    (CAMERAS, 0x22_CFFC, 0),
    (CAMERA_IN_USE, 0x22_CFF5, 0),
];

/// Subset of [`CODE`] and [`NAMED_AT`] needed when watching for [`super::sky_rest`] without [`PROBE_REST`].
const SKY_CODE: [usize; 2] = [CUT, TIME_JUMPS];
const SKY_NAMED: [usize; 8] = [UPDATE.rva, CUT, TIME_JUMPS, INDOORS, BUILDING, ROOM, LIGHTNING, CLOCK_STEP];

/// Where the displacement at `at` leads whose instruction has `after` bytes more.
pub(super) fn leads(at: usize, displacement: [u8; 4], after: usize) -> usize {
    (at + 4 + after).wrapping_add_signed(i32::from_le_bytes(displacement) as isize)
}

/// Whether the places [`Light`] reads, the lamps and the camera among them, are where the title's code has them: for whoever looks at the light beside this part.
///
/// # Safety
/// The program is mapped at `base`.
pub(super) unsafe fn light_is_there(base: usize) -> Result<(), String> {
    const READ: [usize; 9] = [INDOORS, BUILDING, ROOM, LIGHTNING, CLOCK_STEP, LAMPS, LAMPS_COUNT, CAMERAS, CAMERA_IN_USE];
    // SAFETY: code of the program mapped at `base`, by contract.
    let code = |rva: usize, len: usize| unsafe { std::slice::from_raw_parts((base + rva) as *const u8, len) };
    // (The first four are the questions, which each part compares itself.)
    if let Some((rva, _)) = CODE[4..].iter().find(|(rva, bytes)| code(*rva, bytes.len()) != *bytes) {
        return Err(format!("+{rva:#x} is not the code expected"));
    }
    let named = |&&(place, at, after): &&(usize, usize, usize)| leads(at, code(at, 4).try_into().unwrap_or_default(), after) != place;
    match NAMED_AT.iter().filter(|(place, ..)| READ.contains(place)).find(named) {
        Some((place, at, _)) => Err(format!("the code at +{at:#x} does not name +{place:#x}")),
        None => Ok(()),
    }
}

// ---------------------------------------------------------------------------
// The engine's data.
// ---------------------------------------------------------------------------

/// The program, mapped at its base.
#[derive(Clone, Copy)]
pub(super) struct Title(pub(super) usize);

impl Title {
    /// # Safety
    /// There is a `T` of the title's at `rva`, and the thread may read it.
    pub(super) unsafe fn read<T: Copy>(self, rva: usize) -> T {
        // SAFETY: by contract.
        unsafe { ((self.0 + rva) as *const T).read_volatile() }
    }

    /// # Safety
    /// As [`Title::read`], and the thread may write it.
    pub(super) unsafe fn write<T>(self, rva: usize, value: T) {
        // SAFETY: by contract.
        unsafe { ((self.0 + rva) as *mut T).write_volatile(value) };
    }

    /// # Safety
    /// `rva` is one of [`RAYS`], [`CUT`] and [`TIME_JUMPS`], and the thread is the update's.
    pub(super) unsafe fn says(self, rva: usize) -> bool {
        // SAFETY: a function of the title's without arguments that answers in al; its code was compared.
        unsafe { std::mem::transmute::<usize, unsafe extern "system" fn() -> u8>(self.0 + rva)() != 0 }
    }
}

/// What the places in [`ASKED_BY`] and [`SIDE_READ_BY`] read instead of the title's own.
#[repr(C, align(8))]
struct Own {
    at_work: AtomicU8,
    side: AtomicU32,
}

#[derive(Clone, Copy)]
struct Caches {
    title: Title,
    own: &'static Own,
}

// (All of it on the thread of the update, which alone writes these: SAFETY of every read and write here.)
impl Caches {
    fn list(self, side: u32) -> usize {
        LISTS + (side & 1) as usize * LIST
    }

    fn count(self, list: usize) -> usize {
        (unsafe { self.title.read::<u32>(list + COUNT) } as usize).min(MOST_LIGHTS)
    }

    /// The last run was one that begins anew, or there was none.
    fn begins_anew(self) -> bool {
        let said = |rva: usize| unsafe { self.title.read::<u8>(rva) } != 0;
        ANEW.into_iter().any(said) || !said(AT_WORK)
    }

    /// Everything is wanted at once, or a light with a place of its own has come.
    fn wanted_now(self) -> bool {
        let all = ALL_AT_ONCE.into_iter().any(|share| unsafe { self.title.read::<f32>(share) } >= 1.0);
        let side = self.own.side.load(Acquire);
        let (now, before) = (self.list(side), self.list(side ^ 1));
        let lit = |list: usize, light: usize| light < self.count(list) && unsafe { self.title.read::<u32>(list + light * LIGHT + LIGHT_KIND) } != NO_LIGHT;
        all || (0..FIXED_LIGHTS).any(|light| lit(now, light) && !lit(before, light))
    }

    /// The title's update, and what it could not know of the frames that rested: where the boxes lay when the caches were last made, and this frame's lights.
    fn runs(self, update: unsafe extern "system" fn()) {
        let count = self.count(self.list(self.own.side.load(Acquire)));
        let corners = BOXES.map(|at| unsafe { self.title.read::<Corners>(at) });
        // SAFETY: the function we stand in for, which has no arguments.
        unsafe { update() };
        let at_work = unsafe { self.title.read::<u8>(AT_WORK) };
        self.own.at_work.store(at_work, Release);
        if at_work != 0 {
            BOXES.into_iter().zip(corners).for_each(|(at, corners)| unsafe { self.title.write(at + BEFORE, corners) });
            self.hands_over(count);
        }
    }

    /// A frame without the update: its lights, and what goes on in every frame.
    fn rests(self) {
        self.own.at_work.store(0, Release);
        self.hands_over(self.count(self.list(self.own.side.load(Acquire))));
        unsafe {
            self.title.write(SMOKE_SIDE, 1u32.wrapping_sub(self.title.read(SMOKE_SIDE)));
            self.title.write(FRAMES_SEEN, self.title.read::<u32>(FRAMES_SEEN).wrapping_add(1) & 0xFFFF);
        }
    }

    /// The frame's `count` lights are the ones that are drawn, and the other side begins empty.
    fn hands_over(self, count: usize) {
        let side = self.own.side.load(Acquire) & 1;
        let (now, next) = (self.list(side), self.list(side ^ 1));
        unsafe {
            self.title.write(now + COUNT, count as u32);
            std::ptr::copy_nonoverlapping((self.title.0 + now) as *const u8, (self.title.0 + DRAWN) as *mut u8, count * LIGHT);
            self.title.write(DRAWN_COUNT, count as u32);
            self.title.write(next + COUNT, 0u32);
        }
        self.own.side.store(side ^ 1, Release);
    }
}

// ---------------------------------------------------------------------------
// The light of the place.
// ---------------------------------------------------------------------------

/// The clock goes so many seconds in a frame: somebody sleeps, or it was set.
const HURRIED: u32 = 5;
/// A lamp that comes or goes counts so near to the camera (metres). They are looked at a little farther, so that none seems new that only came nearer.
const NEAR: f32 = 40.0;
const LOOKED_AT: f32 = 50.0;
/// Two lamps of two frames are one if they are as near as this: headlights at 90 m/s. (For a night it was 5 cm for the light caches: in traffic
/// some headlight near by had always moved, they rested in 2 of 100 frames, and the city was 9 % slower with ray tracing on.)
pub(super) const SAME: f32 = 1.5;

pub(super) type Place = [f32; 3];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Change {
    Nothing,
    Lamp,
    Whole,
}

/// Where the camera is, as the title has it: [`INDOORS`] (its bits), [`BUILDING`] and [`ROOM`].
type Room = (u32, usize, u32);

/// What became of it since the frame before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Moved {
    Nowhere,
    /// The number of how far indoors is another one, by less than [`INDOORS_STEP`] since it last counted.
    Slid,
    /// By that much or more.
    Stepped,
    /// It went over the middle: in, or out again.
    Crossed,
    /// Another building or room; or a number that is no share.
    Elsewhere,
}
const MOVES: usize = Moved::Elsewhere as usize + 1;

/// So much has the number of how far indoors to move before a frame is made for it.
const INDOORS_STEP: f32 = 0.05;
/// Above this the title itself takes the camera for indoors (it draws no puddles then, title+0x122DBCE); and under this it is out again. Apart, so that a place
/// beside a door is not now in and now out.
const INSIDE: f32 = 0.5;
const OUTSIDE: f32 = 0.4;

/// Tells a door from a street with doors (`XIAOHU_NATIVE_PC_REST_BY_ROOMS=1`, the part `rest_by_rooms`).
///
/// The title adds up [`INDOORS`] from the doors and openings in view (title+0x498C0C), each with a share that is an area of it over the picture's (title+0x49A8A3):
/// so, as far as read, how much of the picture it fills. Past houses that goes up and down for seconds on end, outdoors, and never stands. Any other value of it used to count as another room, which is two seconds without a rest, and two more from the last change on.
/// In five drives along one street that was 12 to 18 of 100 frames, at the same three places each time.
/// By this rule another building or room counts as it did, and so does going over the middle. A slide counts once for each [`INDOORS_STEP`], and then
/// for its own frame: a tunnel's mouth at speed still has every frame, a row of doors has one now and then.
struct Rooms {
    last: Room,
    /// The number when it last counted, and on which side of the middle it was.
    counted: f32,
    inside: bool,
}

/// The number of how far indoors, 0 to 1. None: it is none.
fn share(bits: u32) -> Option<f32> {
    let share = f32::from_bits(bits);
    (share.is_finite() && share >= 0.0).then(|| share.min(1.0))
}

impl Rooms {
    const fn new() -> Rooms {
        Rooms { last: (0, 0, 0), counted: 0.0, inside: false }
    }

    fn goes(&mut self, now: Room) -> Moved {
        let before = std::mem::replace(&mut self.last, now);
        if before == now {
            return Moved::Nowhere;
        }
        let Some(share) = share(now.0) else { return Moved::Elsewhere };
        let inside = if self.inside { share >= OUTSIDE } else { share > INSIDE };
        let crossed = std::mem::replace(&mut self.inside, inside) != inside;
        let other = (before.1, before.2) != (now.1, now.2);
        if !other && !crossed && (share - self.counted).abs() < INDOORS_STEP {
            return Moved::Slid;
        }
        self.counted = share;
        match (other, crossed) {
            (true, _) => Moved::Elsewhere,
            (false, true) => Moved::Crossed,
            (false, false) => Moved::Stepped,
        }
    }
}

impl Moved {
    /// What that is for the light. Not `by_rooms`: whatever moved is another light as a whole.
    fn change(self, by_rooms: bool) -> Change {
        match self {
            Moved::Nowhere => Change::Nothing,
            Moved::Crossed | Moved::Elsewhere => Change::Whole,
            _ if !by_rooms => Change::Whole,
            Moved::Stepped => Change::Lamp,
            Moved::Slid => Change::Nothing,
        }
    }
}

/// What the light was in the frame before.
pub(super) struct Light {
    rooms: Rooms,
    moved: Moved,
    flashed: bool,
    looked: bool,
    /// How far a lamp may move between two frames and still count as the same one.
    reach: f32,
    before: Vec<(Place, bool)>,
    now: Vec<(Place, bool)>,
}

pub(super) fn within(a: Place, b: Place, reach: f32) -> bool {
    a.into_iter().zip(b).map(|(a, b)| (a - b) * (a - b)).sum::<f32>() <= reach * reach
}

/// Whether one of `lamps` that is near has no match within `reach` in `known`. (They mostly stand in one order, so the look goes on behind the last one found.)
fn one_is_new(lamps: &[(Place, bool)], known: &[(Place, bool)], reach: f32) -> bool {
    let (mut met, mut next) = ([false; MOST_LAMPS], 0);
    lamps.iter().any(|&(place, near)| {
        let found = (0..known.len()).map(|n| (next + n) % known.len()).find(|&n| !met[n] && within(known[n].0, place, reach));
        if let Some(n) = found {
            met[n] = true;
            next = n + 1;
        }
        near && found.is_none()
    })
}

impl Light {
    pub(super) const fn new() -> Light {
        Light::with_reach(SAME)
    }

    const fn with_reach(reach: f32) -> Light {
        Light { rooms: Rooms::new(), moved: Moved::Nowhere, flashed: false, looked: false, reach, before: Vec::new(), now: Vec::new() }
    }

    /// Whether the camera is currently indoors (tunnel, garage or building), by the title's [`INDOORS`], [`BUILDING`] and [`ROOM`].
    pub(super) fn is_indoors(&self) -> bool {
        self.rooms.inside || self.rooms.last.1 != 0 || self.rooms.last.2 != 0 || share(self.rooms.last.0).is_none()
    }

    /// Whether the camera is outdoors by the title's [`INDOORS`] share alone (`< 0.25`, matching `lamps_hidden::is_outdoors` and the title's own `> 0.5`
    /// indoors rule), without being poisoned by non-zero exterior [`BUILDING`] or [`ROOM`] values.
    pub(super) fn outdoors_by_share(&self) -> bool {
        !self.rooms.inside && share(self.rooms.last.0).is_some_and(|s| s < 0.25)
    }

    /// How the light differs from that of the frame before. Lamps are compared only between two frames that were both looked at.
    ///
    /// # Safety
    /// On the thread of the update.
    pub(super) unsafe fn changes(&mut self, title: Title, look: bool) -> Change {
        // SAFETY: by contract.
        unsafe { self.changes_by(title, look, REST_BY_ROOMS.on() || super::motion_rest::rooms_tolerant()) }
    }

    /// Whether the whole light of the place changed (another room, lightning, or a clock jump), without looking at lamps.
    ///
    /// # Safety
    /// On the thread of the update, with [`INDOORS`], [`BUILDING`], [`ROOM`], [`LIGHTNING`] and [`CLOCK_STEP`] verified.
    unsafe fn whole_changes(&mut self, title: Title) -> bool {
        // SAFETY: by contract.
        unsafe { self.whole_changes_by(title, REST_BY_ROOMS.on() || super::motion_rest::rooms_tolerant()) }
    }

    /// As [`Light::whole_changes`]. `by_rooms`: by the rule of [`Rooms`].
    ///
    /// # Safety
    /// As [`Light::whole_changes`].
    unsafe fn whole_changes_by(&mut self, title: Title, by_rooms: bool) -> bool {
        // SAFETY: by contract; places the title's code reads the same way ([`NAMED_AT`]).
        let (room, lightning, step) = unsafe { ((title.read(INDOORS), title.read(BUILDING), title.read(ROOM)), title.read::<u32>(LIGHTNING), title.read::<i32>(CLOCK_STEP)) };
        self.moved = self.rooms.goes(room);
        self.flashed = lightning != 0;
        self.moved.change(by_rooms) == Change::Whole || lightning != 0 || step.unsigned_abs() >= HURRIED
    }

    /// As [`Light::changes`]. `by_rooms`: by the rule of [`Rooms`].
    ///
    /// # Safety
    /// As [`Light::changes`].
    pub(super) unsafe fn changes_by(&mut self, title: Title, look: bool, by_rooms: bool) -> Change {
        // SAFETY: by contract; places the title's code reads the same way ([`NAMED_AT`]).
        let (room, lightning, step) = unsafe { ((title.read(INDOORS), title.read(BUILDING), title.read(ROOM)), title.read::<u32>(LIGHTNING), title.read::<i32>(CLOCK_STEP)) };
        self.moved = self.rooms.goes(room);
        self.flashed = lightning != 0;
        let change = self.moved.change(by_rooms);
        // SAFETY: by contract.
        let lamp = unsafe { self.lamps_change(title, look) };
        if change == Change::Whole || lightning != 0 || step.unsigned_abs() >= HURRIED {
            Change::Whole
        } else if change == Change::Lamp || lamp {
            Change::Lamp
        } else {
            Change::Nothing
        }
    }

    /// # Safety
    /// As [`Light::changes`].
    unsafe fn lamps_change(&mut self, title: Title, look: bool) -> bool {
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
        for lamp in (0..count.min(MOST_LAMPS)).map(|n| lamps + n * LAMP) {
            // SAFETY: a lamp of the title's list, which has room for so many.
            let (place, came_off, fixture) = unsafe {
                ((lamp as *const Place).read_volatile(), ((lamp + LAMP_CAME_OFF) as *const u8).read_volatile(), ((lamp + LAMP_FIXTURE) as *const usize).read_volatile())
            };
            let of_a_building = came_off == 0 && fixture != 0;
            if !of_a_building && within(place, camera, LOOKED_AT) {
                self.now.push((place, within(place, camera, NEAR)));
            }
        }
        looked && (one_is_new(&self.now, &self.before, self.reach) || one_is_new(&self.before, &self.now, self.reach))
    }
}

// ---------------------------------------------------------------------------
// When it runs.
// ---------------------------------------------------------------------------

/// So long nothing rests after a pause, a cut or a change of the whole light; a frame as long as this is a pause; and after a frame as long as this (under 40
/// a second) nothing rests, for the console's pace is near (microseconds).
pub(super) const CALM_US: u64 = 2_000_000;
pub(super) const PAUSE_US: u64 = 100_000;
pub(super) const SLOW_US: u64 = 25_500;

/// Why it ran in a frame, or that it did not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    Due,
    /// It was held off, or a cutscene played.
    Held,
    Calm,
    /// A lamp near by, or whatever else it is wanted for just now.
    Lamp,
    Rests,
}
pub(super) const STEPS: usize = Step::Rests as usize + 1;

pub(super) struct Beat {
    turn: Turn,
    /// So much later than a period after a frame that had to run is the next one's turn: two with half a period between them take turns.
    behind_us: u64,
    /// Where in the common period its turns lie, when all go by one ([`Beat::choose_in`]).
    place_us: u64,
    last_us: Option<u64>,
    took_us: u64,
    calm_until_us: u64,
    /// Whether the frames are slow on end, where it stands among those who rest in turns then ([`beats::place`]; fog_rest never says so), and whether it
    /// rested in the last one.
    slow: beats::Slow,
    place: Option<beats::Place>,
    rested: bool,
}

impl Beat {
    pub(super) const fn new(behind_us: u64) -> Beat {
        Beat::placed(behind_us, behind_us)
    }

    /// As [`Beat::new`], with another place in the common period than it has behind a frame that had to run.
    pub(super) const fn placed(behind_us: u64, place_us: u64) -> Beat {
        Beat { turn: Turn { due_us: 0 }, behind_us, place_us, last_us: None, took_us: 0, calm_until_us: 0, slow: beats::Slow::new(), place: None, rested: false }
    }

    /// Said before [`Beat::frame`], in every frame: its place among those who rest in turns while the frames are slow, if that is asked for.
    pub(super) fn stands_at(&mut self, place: Option<beats::Place>) {
        self.place = place;
    }

    /// Sets where in the common period its turns lie (for live toggles such as [`beats::even`]).
    pub(super) fn set_place(&mut self, place_us: u64) {
        self.place_us = place_us;
    }

    /// A frame begins; `anew`: with a cut, or behind one.
    pub(super) fn frame(&mut self, now_us: u64, anew: bool) {
        self.took_us = self.last_us.replace(now_us).map_or(u64::MAX, |last| now_us.saturating_sub(last));
        self.slow.frame(self.took_us);
        if anew || self.took_us >= PAUSE_US {
            self.calm_until_us = now_us + CALM_US;
        }
    }

    /// Whether it rests in turns with the others just now, and not by the clock.
    pub(super) fn goes_slowly(&self) -> bool {
        self.slow.is_on(self.place, self.took_us)
    }

    /// Length of the current frame (microseconds), from [`Beat::frame`].
    pub(super) fn took_us(&self) -> u64 {
        self.took_us
    }

    /// As [`Beat::may_rest`], allowing slow frames up to `slow_us` (used by [`super::parts::FOG_DAY_REST`] when `REST_SLOW_EVEN` is off).
    pub(super) fn may_rest_under(&self, now_us: u64, slow_us: u64) -> bool {
        !self.is_calm(now_us) && (self.took_us <= slow_us || self.goes_slowly() || beats::Slow::allows_waver(self.place, self.took_us))
    }

    /// Whether nothing of the pace and of what lies behind speaks against a rest.
    pub(super) fn may_rest(&self, now_us: u64) -> bool {
        self.may_rest_under(now_us, SLOW_US)
    }

    /// Whether it is still so soon behind a pause, a cut or another light that nothing rests.
    pub(super) fn is_calm(&self, now_us: u64) -> bool {
        now_us < self.calm_until_us
    }

    /// As [`Beat::choose_in`], going by its own last run alone.
    #[cfg(test)]
    pub(super) fn choose(&mut self, now_us: u64, works: bool, change: Change, wanted: bool) -> Step {
        self.choose_in(now_us, works, change, wanted, false)
    }

    /// `common`: its turns lie at its own place in a period that is the same for all who go by one ([`super::beats`]), whenever each of them last had to run.
    /// (`now_us` has to be of one clock for all then: [`beats::now_us`].)
    pub(super) fn choose_in(&mut self, now_us: u64, works: bool, change: Change, wanted: bool, common: bool) -> Step {
        self.choose_in_with(now_us, works, change, wanted, common, PERIOD_US)
    }

    /// As [`Beat::choose_in`], with an explicit target `period_us` (used at speed for 1/3-frame cadence).
    pub(super) fn choose_in_with(&mut self, now_us: u64, works: bool, change: Change, wanted: bool, common: bool, period_us: u64) -> Step {
        self.choose_in_with_all(now_us, works, change, wanted, common, period_us, false, SLOW_US, false)
    }

    /// As [`Beat::choose_in_with`], with an explicit slow-frame ceiling `slow_us`.
    pub(super) fn choose_in_with_slow(&mut self, now_us: u64, works: bool, change: Change, wanted: bool, common: bool, period_us: u64, slow_us: u64) -> Step {
        self.choose_in_with_all(now_us, works, change, wanted, common, period_us, false, slow_us, false)
    }

    /// As [`Beat::choose_in_with`], also deferring a scheduled `Step::Due` turn when `defer_busy` says an earlier pass already ran `Step::Due` in this frame
    /// (capped at [`beats::HALF_US`] past due so the average rate stays intact).
    pub(super) fn choose_in_with_busy(&mut self, now_us: u64, works: bool, change: Change, wanted: bool, common: bool, period_us: u64, defer_busy: bool) -> Step {
        self.choose_in_with_all(now_us, works, change, wanted, common, period_us, defer_busy, SLOW_US, false)
    }

    /// As [`Beat::choose_in_with_busy`]; when `no_back_to_back_due` is set (`GI_CACHE_SPREAD`), enforces at least one rested frame between steady
    /// `Step::Due` turns so sub-60 fps cadences (e.g. 44-45 fps at 2560x1440) never fire two cache runs back-to-back or collide with `gather_rest`,
    /// while every `Lamp`, `Calm`, or `Held` wake still runs immediately.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn choose_in_with_spread(
        &mut self,
        now_us: u64,
        works: bool,
        change: Change,
        wanted: bool,
        common: bool,
        period_us: u64,
        defer_busy: bool,
        no_back_to_back_due: bool,
    ) -> Step {
        self.choose_in_with_all(now_us, works, change, wanted, common, period_us, defer_busy, SLOW_US, no_back_to_back_due)
    }

    #[allow(clippy::too_many_arguments)]
    fn choose_in_with_all(
        &mut self,
        now_us: u64,
        works: bool,
        change: Change,
        wanted: bool,
        common: bool,
        period_us: u64,
        defer_busy: bool,
        slow_us: u64,
        no_back_to_back_due: bool,
    ) -> Step {
        if change == Change::Whole {
            self.calm_until_us = now_us + CALM_US;
        }
        let must = if !works {
            Some(Step::Held)
        } else if !self.may_rest_under(now_us, slow_us) {
            Some(Step::Calm)
        } else {
            (wanted || change == Change::Lamp).then_some(Step::Lamp)
        };
        // Align on fixed grids (`PERIOD_US` at rest/slow, `FAST_PERIOD_US` at full speed); skip modulo alignment during the transient 0.5 s ramp.
        let fixed_grid = period_us <= PERIOD_US || period_us == super::motion_rest::FAST_PERIOD_US || period_us == super::motion_rest::STILL_CACHE_PERIOD_US;
        let grid = period_us.max(PERIOD_US);
        if must.is_none() && self.goes_slowly() {
            self.rested = self.slow.rests(self.place, self.rested);
            if !self.rested {
                // Keep common-period phase staggered on exit so returning to fast frames never clusters all passes together.
                self.turn.due_us = if common && fixed_grid {
                    beats::next_place_in(now_us, self.place_us, grid)
                } else {
                    now_us + PERIOD_US
                };
            }
            return if self.rested { Step::Rests } else { Step::Due };
        }
        if must.is_none() && no_back_to_back_due && !self.rested {
            self.rested = true;
            return Step::Rests;
        }
        if must.is_none() && defer_busy {
            // Cap deferral headroom so the next frame still lands inside the period without dropping 30 Hz passes to 15-20 Hz at 40-45 fps or 2:1 V-Sync.
            let eff_us = self.took_us.max(self.slow.mean_us());
            let headroom = beats::HALF_US.min(grid.saturating_sub(eff_us));
            let two_us = beats::scale_threshold_us(beats::TWO_PER_PERIOD_US, grid);
            let allow_streak = !self.rested || eff_us <= two_us;
            if allow_streak && headroom > 0 && now_us < self.turn.due_us.saturating_add(headroom) {
                self.rested = true;
                return Step::Rests;
            }
        }
        let runs = self.turn.runs_with(must.is_some(), now_us, period_us);
        self.rested = !runs;
        if must.is_some() {
            self.turn.due_us += self.behind_us;
        }
        if runs && common && fixed_grid && self.turn.due_us % grid != self.place_us % grid {
            let snapped = beats::next_place_in(now_us, self.place_us, grid);
            // After a slow-frame `Step::Calm` (e.g. 60 Hz 2:1 V-Sync 16.7/16.7/33.3 ms), `next_place_in` can land up to 1.5x `grid` ahead
            // (`> now_us + grid + EARLY_US`), causing both subsequent 16.7 ms frames to rest and starving the pass to 15 Hz. Step back one
            // grid slot so the common-period phase stays aligned while the next turn still falls within one period.
            self.turn.due_us = if must == Some(Step::Calm) && self.took_us > slow_us && snapped > now_us.saturating_add(grid).saturating_add(EARLY_US) {
                snapped - grid
            } else {
                snapped
            };
        }
        if runs { must.unwrap_or(Step::Due) } else { Step::Rests }
    }
}

/// What the place did since the last line of the log, and how long the caches are held for the number of how far indoors alone: counted with the part
/// `rest_by_rooms` and without it, so that any drive says what there is to win, and which of the three it was.
struct Doors {
    frames: u64,
    moves: [u64; MOVES],
    /// Until when nothing would rest for that number alone, and until when for anything else; and the frames of the first that are not of the second.
    number_until_us: u64,
    other_until_us: u64,
    held: u64,
    /// The lowest and the highest it was.
    shares: [f32; 2],
}

impl Doors {
    const fn new() -> Doors {
        Doors { frames: 0, moves: [0; MOVES], number_until_us: 0, other_until_us: 0, held: 0, shares: [f32::INFINITY, f32::NEG_INFINITY] }
    }

    /// A frame, with what [`Light::changes`] said of it. `begins`: it is one behind a pause, a cut or the like.
    fn frame(&mut self, now_us: u64, light: &Light, change: Change, begins: bool) {
        self.goes(now_us, light.moved, share(light.rooms.last.0), change, begins);
    }

    fn goes(&mut self, now_us: u64, moved: Moved, share: Option<f32>, change: Change, begins: bool) {
        self.frames += 1;
        self.moves[moved as usize] += 1;
        if let Some(share) = share {
            self.shares = [self.shares[0].min(share), self.shares[1].max(share)];
        }
        // (A slide is a whole change only by the old rule; with lightning beside it, it is held for that in the frames behind.)
        let slides = matches!(moved, Moved::Slid | Moved::Stepped);
        if slides {
            self.number_until_us = now_us + CALM_US;
        }
        if begins || (change == Change::Whole && !slides) {
            self.other_until_us = now_us + CALM_US;
        }
        self.held += u64::from(now_us < self.number_until_us && now_us >= self.other_until_us);
    }

    fn told(&mut self, by_rooms: bool) -> Option<String> {
        let next = Doors { number_until_us: self.number_until_us, other_until_us: self.other_until_us, ..Doors::new() };
        let now = std::mem::replace(self, next);
        let [_, slid, stepped, crossed, elsewhere] = now.moves;
        (slid + stepped + crossed + elsewhere + now.held > 0).then(|| {
            let lay = if now.shares[0] <= now.shares[1] { format!(" (it lay between {:.2} and {:.2})", now.shares[0], now.shares[1]) } else { String::new() };
            format!(
                "the light of the place: of {} frames {elsewhere} had another building or room, {crossed} went over the middle between indoors and outdoors, {stepped} a step \
                 that way and {slid} less than one{lay}; for steps and slides alone the caches {} in {}",
                now.frames,
                if by_rooms { "would have been held, and were not," } else { "were held" },
                now.held
            )
        })
    }
}

/// For the log: see [`Doors`].
pub(crate) fn place_line() -> Option<String> {
    PLACED.get()?;
    STATE.lock().unwrap_or_else(PoisonError::into_inner).2.told(REST_BY_ROOMS.on() || super::motion_rest::rooms_tolerant())
}

static UPDATE_BODY: AtomicUsize = AtomicUsize::new(0);
static TABLES_BODY: AtomicUsize = AtomicUsize::new(0);
static PLACED: OnceLock<Caches> = OnceLock::new();
/// Set instead of [`PLACED`] when [`SKY_REST`] is wanted without [`PROBE_REST`]: feeds [`super::sky_rest::told`] without altering the light caches.
static SKY_WATCH: OnceLock<Title> = OnceLock::new();
/// Set when [`SKY_WATCH`] is installed to feed tunnel/room and lightning wakeups to [`GATHER_DRIVE`] or [`MIRROR_DRIVE`] without [`PROBE_REST`].
static DRIVE_WATCH: AtomicBool = AtomicBool::new(false);
static STATE: Mutex<(Beat, Light, Doors)> = Mutex::new((Beat::new(0), Light::new(), Doors::new()));
/// Frames since the last line, by [`Step`].
static FRAMES: [AtomicU64; STEPS] = [const { AtomicU64::new(0) }; STEPS];
/// Whether the frame currently being recorded rested the light caches (read by `render/alpha_gi_rest.rs` when `ALPHA_GI_RAYS` is on).
static RESTS: AtomicBool = AtomicBool::new(false);
/// Telemetry for [`GI_CACHE_SPREAD`] gap rests on `probe_rest`: `[gap_rested, steady_due]`.
static SPREAD_GAP: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Drains `(gap_rested, steady_due)` counts for `render/gi_pace.rs::spread_line`.
pub(crate) fn take_spread_gap() -> [u64; 2] {
    [SPREAD_GAP[0].swap(0, Relaxed), SPREAD_GAP[1].swap(0, Relaxed)]
}

/// Feeds [`super::sky_rest::told`] when [`PROBE_REST`] is not in place, without altering the light caches.
///
/// # Safety
/// On the thread of the update, with [`SKY_CODE`] and [`SKY_NAMED`] verified.
unsafe fn tell_sky(title: Title) {
    if !super::sky_rest::watches() && !crate::render::exposure_rest::watches() && !MOTION_REST.is_in_place() && !STILL_REST.is_in_place() && !DRIVE_WATCH.load(Acquire) {
        return;
    }
    let now_us = beats::now_us();
    beats::note_sky_frame(now_us);
    let mut state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    let (_, light, _) = &mut *state;
    // SAFETY: by contract.
    let jumped = unsafe { title.says(CUT) || title.says(TIME_JUMPS) };
    super::motion_rest::update(now_us, jumped);
    // SAFETY: by contract.
    let whole = unsafe { light.whole_changes(title) };
    if matches!(light.moved, Moved::Crossed | Moved::Elsewhere) || light.flashed {
        super::gather_rest::crossed_room();
        super::mirror_rest::crossed_room();
    }
    if jumped || whole {
        beats::note_cache_wake(now_us);
    }
    // SAFETY: by contract.
    unsafe { super::sky_rest::told(title, now_us, jumped || whole) };
    crate::render::exposure_rest::told(now_us, jumped || whole);
}

unsafe extern "system" fn update() {
    // SAFETY: what the detour left of the function this stands in for.
    let original = unsafe { std::mem::transmute::<usize, unsafe extern "system" fn()>(UPDATE_BODY.load(Acquire)) };
    let Some(&caches) = PLACED.get() else {
        if let Some(&title) = SKY_WATCH.get() {
            // SAFETY: we are on the thread of the update, and the places were verified in [`watch_sky`].
            unsafe { tell_sky(title) };
        }
        // SAFETY: as the title calls it.
        return unsafe { original() };
    };
    let now_us = beats::now_us();
    let rays = crate::render::finds_with_rays();
    let step = {
        let mut state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
        let (beat, light, doors) = &mut *state;
        let title = caches.title;
        // SAFETY: we are on the thread of the update, which asks the same.
        let jumped = unsafe { title.says(CUT) || title.says(TIME_JUMPS) };
        super::motion_rest::update(now_us, jumped);
        // SAFETY: the same.
        let anew = jumped || rays && unsafe { !title.says(RAYS) } || caches.begins_anew();
        let works = PROBE_REST.works() && !crate::script_watch::cutscene_plays();
        beat.stands_at(beats::place_for(beats::Three::Caches, works));
        beat.frame(now_us, anew);
        // SAFETY: the same.
        // Keep lamp snapshots current across calm/slow frames so the first rest-eligible frame is not blind.
        let change = unsafe { light.changes(title, works) };
        if matches!(light.moved, Moved::Crossed | Moved::Elsewhere) || light.flashed {
            super::gather_rest::crossed_room();
            super::mirror_rest::crossed_room();
        }
        doors.frame(now_us, light, change, anew || beat.took_us >= PAUSE_US);
        // SAFETY: the same.
        unsafe { super::sky_rest::told(title, now_us, jumped || change == Change::Whole) };
        crate::render::exposure_rest::told(now_us, jumped || change == Change::Whole);
        let still_us = if rays && super::motion_rest::still_active() { super::motion_rest::STILL_CACHE_PERIOD_US } else { PERIOD_US };
        let period_us = super::motion_rest::cache_period_us(super::motion_rest::factor()).max(still_us);
        let busy = beats::busy_for(beats::Stage::Caches, beat.took_us(), period_us);
        // Heavy-pass beat balancing (`beats_balance`) owns pass ordering when active; `no_back_to_back_due` yields to it so the two never fight.
        let spread = rays && GI_CACHE_SPREAD.on() && !beats::balance();
        let was_active = !beat.rested;
        let chosen = beat.choose_in_with_spread(now_us, works, change, caches.wanted_now(), beats::common(), period_us, beats::even() && busy, spread);
        if spread && !beat.goes_slowly() {
            if chosen == Step::Rests && was_active && now_us >= beat.turn.due_us {
                SPREAD_GAP[0].fetch_add(1, Relaxed);
            } else if chosen == Step::Due {
                SPREAD_GAP[1].fetch_add(1, Relaxed);
            }
        }
        chosen
    };
    beats::chose(Who::Caches, step);
    beats::note_due(beats::Stage::Caches, step);
    beats::note_slow_rest(beats::Three::Caches, step == Step::Rests);
    FRAMES[step as usize].fetch_add(1, Relaxed);
    RESTS.store(step == Step::Rests, Release);
    if step == Step::Rests { caches.rests() } else { caches.runs(original) }
}

unsafe extern "system" fn tables() {
    let at_rest = PLACED.get().filter(|caches| {
        // SAFETY: a byte the title reads in the function we stand in for.
        caches.own.at_work.load(Acquire) == 0 && unsafe { caches.title.read::<u8>(AT_WORK) } != 0
    });
    let at = at_rest.map_or_else(|| TABLES_BODY.load(Acquire), |caches| caches.title.0 + CONSTANTS);
    // SAFETY: the function we stand in for, or the one it calls first; neither has arguments.
    unsafe { std::mem::transmute::<usize, unsafe extern "system" fn()>(at)() };
}

/// Whether it sets the caches' pace just now: `render/gi_pace.rs` then leaves them alone, for together they would be slower than the console's.
pub(crate) fn paces() -> bool {
    PROBE_REST.is_in_place() && PROBE_REST.works()
}

/// Whether the light caches are resting in the frame currently being recorded.
pub(crate) fn rests() -> bool {
    PLACED.get().is_some() && RESTS.load(Acquire)
}

/// For the log: in how many frames since the last time the caches were made anew, and why.
pub(crate) fn line() -> Option<String> {
    let [due, held, calm, lamp, rests] = [0, 1, 2, 3, 4].map(|n: usize| FRAMES[n].swap(0, Relaxed));
    let ran = due + held + calm + lamp;
    (PLACED.get().is_some() && ran + rests > 0).then(|| {
        format!(
            "the light caches: made anew in {ran} of {} frames ({due} at their turn, {calm} in a slow frame or within two seconds of a load, a cut or \
             another light, {lamp} for a lamp near by, {held} held off or in a cutscene), and left as they were in {rests}",
            ran + rests
        )
    })
}

// ---------------------------------------------------------------------------
// Putting it in place.
// ---------------------------------------------------------------------------

struct Edit {
    rva: usize,
    old: Vec<u8>,
    new: Vec<u8>,
}

/// An instruction at `rva` of two bytes, a displacement that leads to `target`, and the byte it is compared with, if it is.
fn instruction(base: usize, rva: usize, code: [u8; 2], compared: Option<u8>, target: usize) -> Option<Vec<u8>> {
    let next = base + rva + 6 + usize::from(compared.is_some());
    let displacement = i32::try_from(target as i64 - next as i64).ok()?;
    Some(code.into_iter().chain(displacement.to_le_bytes()).chain(compared).collect())
}

fn edits(base: usize, own: &Own) -> Option<Vec<Edit>> {
    let asked = ASKED_BY.map(|rva| (rva, [0x80, 0x3D], Some(1), AT_WORK, own.at_work.as_ptr() as usize));
    let read = SIDE_READ_BY.map(|(rva, code)| (rva, code, None, SIDE, own.side.as_ptr() as usize));
    let edit = |(rva, code, compared, title, ours)| {
        Some(Edit { rva, old: instruction(base, rva, code, compared, base + title)?, new: instruction(base, rva, code, compared, ours)? })
    };
    asked.into_iter().chain(read).map(edit).collect()
}

/// # Safety
/// As [`super::install`].
unsafe fn place(base: usize) -> Result<(), String> {
    // SAFETY: code of the program mapped at `base`, by contract.
    let code = |rva: usize, len: usize| unsafe { std::slice::from_raw_parts((base + rva) as *const u8, len) };
    if let Some((rva, _)) = CODE.iter().find(|(rva, bytes)| code(*rva, bytes.len()) != *bytes) {
        return Err(format!("+{rva:#x} is not the code expected"));
    }
    if let Some((place, at, _)) = NAMED_AT.iter().find(|&&(place, at, after)| leads(at, code(at, 4).try_into().unwrap_or_default(), after) != place) {
        return Err(format!("the code at +{at:#x} does not name +{place:#x}"));
    }
    let own = xiaohu_native_loader::near_data(base + TABLES.rva, size_of::<Own>()).map_err(|e| e.to_string())? as *mut Own;
    // SAFETY: room of ours for it, page-aligned, that stays and that nobody else knows yet.
    let own: &'static Own = unsafe {
        own.write(Own { at_work: AtomicU8::new(0), side: AtomicU32::new(0) });
        &*own
    };
    let edits = edits(base, own).ok_or("no memory in reach of the engine's code")?;
    if let Some(edit) = edits.iter().find(|edit| code(edit.rva, edit.old.len()) != edit.old) {
        return Err(format!("+{:#x} is not the code expected", edit.rva));
    }
    // (Until `PLACED` is set, both do only what the engine's own do: if a later step fails, the caches are made in every frame as before.)
    // SAFETY: by contract; the bytes are compared, and neither function has arguments.
    unsafe {
        super::before(base, &TABLES, tables as *const () as usize, &TABLES_BODY, "the light caches' tables")?;
        super::before(base, &UPDATE, update as *const () as usize, &UPDATE_BODY, "the light caches")?;
    }
    for (n, edit) in edits.iter().enumerate() {
        // SAFETY: by contract; one instruction for another of the same length that reads a byte or a word of ours.
        if let Err(e) = unsafe { super::change(base, edit.rva, &edit.old, &edit.new, "the light caches") } {
            // (All of them or none: half of the work at rest would be a picture nobody has seen.)
            for done in &edits[..n] {
                // SAFETY: the same.
                unsafe { super::change(base, done.rva, &done.new, &done.old, "the light caches, back") }?;
            }
            return Err(e);
        }
    }
    let _ = PLACED.set(Caches { title: Title(base), own });
    Ok(())
}

/// Installs a watch-only detour on [`UPDATE`] so [`super::sky_rest`] hears of cuts, clock jumps, rooms, lightning and weather even when [`PROBE_REST`] is not
/// in place (for example without ray tracing, or when `sky_rest` is asked for alone). Touches neither [`TABLES`] nor the caches' instruction edits.
///
/// # Safety
/// As [`super::install`].
unsafe fn watch_sky(base: usize) -> Result<(), String> {
    // SAFETY: code of the program mapped at `base`, by contract.
    let code = |rva: usize, len: usize| unsafe { std::slice::from_raw_parts((base + rva) as *const u8, len) };
    if let Some((rva, _)) = CODE.iter().filter(|(rva, _)| SKY_CODE.contains(rva)).find(|(rva, bytes)| code(*rva, bytes.len()) != *bytes) {
        return Err(format!("+{rva:#x} is not the code expected"));
    }
    if let Some((place, at, _)) = NAMED_AT
        .iter()
        .filter(|(place, ..)| SKY_NAMED.contains(place))
        .find(|&&(place, at, after)| leads(at, code(at, 4).try_into().unwrap_or_default(), after) != place)
    {
        return Err(format!("the code at +{at:#x} does not name +{place:#x}"));
    }
    if UPDATE_BODY.load(Acquire) == 0 {
        // SAFETY: by contract; the bytes are compared, and `UPDATE` has no arguments.
        unsafe { super::before(base, &UPDATE, update as *const () as usize, &UPDATE_BODY, "the sky's watch")? };
    }
    let _ = SKY_WATCH.set(Title(base));
    Ok(())
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) {
    if PROBE_REST.wanted() {
        // SAFETY: by contract.
        match unsafe { place(base) } {
            Ok(()) => {
                PROBE_REST.is_there("the two caches of bounced light are made anew 30 times a second, not in every frame");
                if SKY_REST.wanted() {
                    SKY_REST.is_there("the steady programs of the sky hear of cuts, clock jumps, lightning and weather");
                }
                if SKY_SLOW.wanted() {
                    if SKY_REST.is_in_place() {
                        SKY_SLOW.is_there("the steady programs of the sky keep resting on slow frames down to 25 fps");
                    } else {
                        SKY_SLOW.is_not("sky_rest is not in place");
                    }
                }
                if EXPOSURE_REST.wanted() {
                    crate::render::exposure_rest::watching();
                }
                if MOTION_REST.wanted() {
                    super::motion_rest::installed();
                }
                if STILL_REST.wanted() {
                    super::motion_rest::installed_still();
                }
                return;
            }
            Err(e) => PROBE_REST.is_not(&e),
        }
    }
    let gather_drive = GATHER_REST.is_in_place() && crate::render::light::wanted() && (GATHER_DRIVE.is_asked_for() || GATHER_PACE.is_asked_for());
    let mirror_drive = MIRROR_REST.is_in_place() && (MIRROR_DRIVE.is_asked_for() || MIRROR_DRY_AT_SPEED.is_asked_for() || MIRROR_TURN.is_asked_for() || MIRROR_WIDE.is_asked_for());
    let drive_watch = gather_drive || mirror_drive || GI_CHECK_REST.wanted();
    if SKY_REST.wanted() || EXPOSURE_REST.wanted() || MOTION_REST.wanted() || STILL_REST.wanted() || drive_watch {
        // SAFETY: by contract.
        match unsafe { watch_sky(base) } {
            Ok(()) => {
                if drive_watch {
                    DRIVE_WATCH.store(true, Release);
                }
                if SKY_REST.wanted() {
                    SKY_REST.is_there("the steady programs of the sky hear of cuts, clock jumps, lightning and weather without probe_rest");
                }
                if SKY_SLOW.wanted() {
                    if SKY_REST.is_in_place() {
                        SKY_SLOW.is_there("the steady programs of the sky keep resting on slow frames down to 25 fps without probe_rest");
                    } else {
                        SKY_SLOW.is_not("sky_rest is not in place");
                    }
                }
                if EXPOSURE_REST.wanted() {
                    crate::render::exposure_rest::watching();
                }
                if MOTION_REST.wanted() {
                    super::motion_rest::installed();
                }
                if STILL_REST.wanted() {
                    super::motion_rest::installed_still();
                }
            }
            Err(e) => {
                if SKY_REST.wanted() {
                    SKY_REST.is_not(&e);
                }
                if SKY_SLOW.wanted() {
                    SKY_SLOW.is_not(&e);
                }
                if EXPOSURE_REST.wanted() {
                    EXPOSURE_REST.is_not(&e);
                }
                if MOTION_REST.wanted() {
                    MOTION_REST.is_not(&e);
                }
                if STILL_REST.wanted() {
                    STILL_REST.is_not(&e);
                }
            }
        }
    } else if SKY_SLOW.wanted() {
        SKY_SLOW.is_not("sky_rest is not in place");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Settled frames of `fps`, and what happens in `frames` more of them.
    fn settled(fps: u64) -> (Beat, u64) {
        let (mut beat, frame_us) = (Beat::new(0), 1_000_000 / fps);
        let mut now = 0;
        while now < 3 * CALM_US / 2 {
            now += frame_us;
            beat.frame(now, false);
            beat.choose(now, true, Change::Nothing, false);
        }
        (beat, now)
    }

    fn plays(beat: &mut Beat, now: &mut u64, fps: u64, frames: u64) -> Vec<Step> {
        (0..frames)
            .map(|_| {
                *now += 1_000_000 / fps;
                beat.frame(*now, false);
                beat.choose(*now, true, Change::Nothing, false)
            })
            .collect()
    }

    #[test]
    fn a_lamp_that_drives_past_does_not_wake_the_caches_and_a_new_one_does() {
        let lamp = |x: f32, near: bool| ([x, 0.0, 0.0], near);
        let before = [lamp(5.0, true), lamp(20.0, true)];
        assert!(!one_is_new(&[lamp(5.06, true), lamp(20.0, true)], &before, SAME), "it drives");
        assert!(!one_is_new(&[lamp(6.4, true), lamp(20.0, true)], &before, SAME), "it drives fast");
        assert!(one_is_new(&[lamp(6.6, true), lamp(20.0, true)], &before, SAME), "another one");
        assert!(!one_is_new(&[lamp(45.5, false)], &[lamp(45.0, false)], SAME), "far lamp moving does not wake");
        assert!(!one_is_new(&[lamp(39.98, true)], &[lamp(39.98, false)], SAME), "steady lamp entering NEAR does not wake");
        let (mut beat, mut now) = settled(75);
        now += 13_333;
        beat.frame(now, false);
        assert_eq!(beat.choose(now, true, Change::Lamp, false), Step::Lamp);
    }

    #[test]
    fn thirty_runs_a_second_and_nothing_rests_under_forty_frames() {
        for fps in [44, 50, 55, 60, 72, 90, 120, 144, 240] {
            let (mut beat, mut now) = settled(fps);
            let steps = plays(&mut beat, &mut now, fps, 20 * fps);
            let ran = steps.iter().filter(|step| **step != Step::Rests).count();
            assert!((590..=620).contains(&ran), "{fps}: {ran}");
            // No longer without a run than the console's frame and one of ours.
            let longest = steps.split(|step| *step != Step::Rests).map(<[_]>::len).max().unwrap() as u64 + 1;
            assert!((longest - 1) * 1_000_000 / fps <= 33_333, "{fps}: {longest}");
        }
        for fps in [20, 30, 36, 39] {
            let (mut beat, mut now) = settled(fps);
            assert!(plays(&mut beat, &mut now, fps, 300).iter().all(|step| *step == Step::Calm), "{fps}");
        }
    }

    /// At 60 frames a second the one rests in the frames in which the other runs.
    #[test]
    fn two_with_half_a_period_between_them_take_turns() {
        let mut both = [Beat::new(0), Beat::new(16_667)];
        let mut rested = [0; 3];
        for n in 1..1200u64 {
            let now = n * 16_667;
            let steps = both.each_mut().map(|beat| {
                beat.frame(now, false);
                beat.choose(now, true, Change::Nothing, false)
            });
            if n > 200 {
                rested[steps.iter().filter(|step| **step == Step::Rests).count()] += 1;
            }
        }
        assert!(rested[1] > 980, "{rested:?}");
    }

    #[test]
    fn a_load_a_cut_and_another_light_are_followed_by_two_calm_seconds() {
        let first_rest = |beat: &mut Beat, now: &mut u64| plays(beat, now, 100, 400).iter().position(|step| *step == Step::Rests).unwrap();
        let (mut beat, mut now) = settled(100);
        assert!(first_rest(&mut beat, &mut now) < 4);
        now += 400_000;
        beat.frame(now, false);
        assert_eq!(beat.choose(now, true, Change::Nothing, false), Step::Calm, "a load");
        assert!((198..204).contains(&first_rest(&mut beat, &mut now)));
        now += 10_000;
        beat.frame(now, true);
        assert_eq!(beat.choose(now, true, Change::Nothing, false), Step::Calm, "a cut");
        assert!((198..204).contains(&first_rest(&mut beat, &mut now)));
        now += 10_000;
        beat.frame(now, false);
        assert_eq!(beat.choose(now, true, Change::Whole, false), Step::Calm, "a door");
        assert!((198..204).contains(&first_rest(&mut beat, &mut now)));
    }

    #[test]
    fn a_lamp_is_not_waited_for_and_held_off_every_frame_runs() {
        let (mut beat, mut now) = settled(120);
        for n in 0..40 {
            now += 8_333;
            beat.frame(now, false);
            let (change, wanted) = if n % 2 == 0 { (Change::Lamp, false) } else { (Change::Nothing, true) };
            assert_eq!(beat.choose(now, true, change, wanted), Step::Lamp);
        }
        for _ in 0..40 {
            now += 8_333;
            beat.frame(now, false);
            assert_eq!(beat.choose(now, false, Change::Nothing, false), Step::Held);
        }
        assert!(plays(&mut beat, &mut now, 120, 8).contains(&Step::Rests), "and rests again without a calm time");
    }

    /// Room for the title's data at the places it has it; only the pages named are there.
    fn title(pages: &[usize]) -> Title {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        // SAFETY: memory of our own, which stays.
        unsafe {
            let base = VirtualAlloc(std::ptr::null(), 0xAB4_D000, MEM_RESERVE, PAGE_READWRITE) as usize;
            assert_ne!(base, 0);
            for page in pages {
                assert!(!VirtualAlloc((base + page) as *const _, 0x1000, MEM_COMMIT, PAGE_READWRITE).is_null());
            }
            Title(base)
        }
    }

    fn caches() -> Caches {
        let title = title(&[0x876_A000, 0x876_B000, 0x876_C000, 0x876_D000, 0x876_E000, 0xAB4_8000]);
        Caches { title, own: Box::leak(Box::new(Own { at_work: AtomicU8::new(1), side: AtomicU32::new(0) })) }
    }

    /// The frame's lights as the title pushes them: the two with places of their own, and `lights` behind them.
    fn push(caches: Caches, fixed: [u32; FIXED_LIGHTS], lights: &[f32]) {
        let list = caches.list(caches.own.side.load(Relaxed));
        unsafe {
            fixed.iter().enumerate().for_each(|(n, kind)| caches.title.write(list + n * LIGHT + LIGHT_KIND, *kind));
            lights.iter().enumerate().for_each(|(n, x)| caches.title.write(list + (n + FIXED_LIGHTS) * LIGHT, *x));
            caches.title.write(list + COUNT, (lights.len() + FIXED_LIGHTS) as u32);
        }
    }

    fn drawn(caches: Caches) -> Vec<f32> {
        let count = unsafe { caches.title.read::<u32>(DRAWN_COUNT) } as usize;
        (FIXED_LIGHTS..count).map(|n| unsafe { caches.title.read::<f32>(DRAWN + n * LIGHT) }).collect()
    }

    static UPDATED: Mutex<usize> = Mutex::new(0);

    /// The end of the title's update: it hands over the side the tables have, empties the other one, and turns; and the boxes have moved.
    unsafe extern "system" fn as_the_title() {
        let caches = Caches { title: Title(*UPDATED.lock().unwrap()), own: Box::leak(Box::new(Own { at_work: AtomicU8::new(0), side: AtomicU32::new(0) })) };
        unsafe {
            let side = caches.title.read::<u32>(SIDE);
            caches.title.write(DRAWN_COUNT, caches.title.read::<u32>(caches.list(side) + COUNT));
            caches.title.write(caches.list(side ^ 1) + COUNT, 0u32);
            caches.title.write(SIDE, side ^ 1);
            caches.title.write(AT_WORK, 1u8);
            for at in BOXES {
                caches.title.write(at + BEFORE, [[-1.0f32; 4]; 5]);
                caches.title.write(at, caches.title.read::<Corners>(at).map(|corner| corner.map(|x| x + 1.0)));
            }
        }
    }

    #[test]
    fn every_frame_draws_its_own_lights_whether_the_caches_rest_or_not() {
        let caches = caches();
        *UPDATED.lock().unwrap() = caches.title.0;
        unsafe { caches.title.write(FRAMES_SEEN, 0xFFFEu32) };
        for (n, rests) in [false, true, false, false, true, true, true, false].into_iter().enumerate() {
            push(caches, [NO_LIGHT; 2], &[n as f32, 7.0]);
            let (tables, smoke) = unsafe { (caches.title.read::<u32>(SIDE), caches.title.read::<u32>(SMOKE_SIDE)) };
            let boxes = unsafe { caches.title.read::<Corners>(BOXES[0]) };
            if rests { caches.rests() } else { caches.runs(as_the_title) }
            assert_eq!(drawn(caches), [n as f32, 7.0], "frame {n}");
            assert_eq!(caches.own.at_work.load(Relaxed), u8::from(!rests));
            assert_eq!(unsafe { caches.title.read::<u32>(SIDE) } != tables, !rests, "the tables turn only when they are made");
            assert_eq!(caches.count(caches.list(caches.own.side.load(Relaxed))), 0, "the next frame's list begins empty");
            if rests {
                assert_eq!(unsafe { caches.title.read::<u32>(SMOKE_SIDE) }, 1 - smoke);
            } else {
                assert_eq!(unsafe { caches.title.read::<Corners>(BOXES[0] + BEFORE) }, boxes, "where the boxes lay at the last run");
            }
        }
        assert_eq!(unsafe { caches.title.read::<u32>(FRAMES_SEEN) }, 2, "it counts the frames that rested, in 16 bits");
    }

    #[test]
    fn a_light_with_a_place_of_its_own_is_wanted_when_it_comes() {
        let caches = caches();
        let wanted = |fixed: [u32; 2], lights: &[f32]| {
            push(caches, fixed, lights);
            let wanted = caches.wanted_now();
            caches.rests();
            wanted
        };
        assert!(!wanted([NO_LIGHT; 2], &[1.0]) && !wanted([NO_LIGHT; 2], &[1.0, 2.0]));
        assert_eq!([wanted([2, NO_LIGHT], &[]), wanted([2, NO_LIGHT], &[]), wanted([2, 4], &[]), wanted([NO_LIGHT, 4], &[])], [true, false, true, false]);
        unsafe { caches.title.write(ALL_AT_ONCE[1], 1.0f32) };
        assert!(wanted([NO_LIGHT; 2], &[]));
    }

    #[test]
    fn a_shot_near_by_changes_the_light_and_what_lies_far_off_or_only_moves_does_not() {
        let lamp = |x: f32, near: bool| ([x, 0.0, 0.0], near);
        let street = [lamp(5.0, true), lamp(20.0, true)];
        assert!(!one_is_new(&street, &street, SAME));
        assert!(!one_is_new(&[lamp(20.9, true), lamp(5.9, true)], &street, SAME), "moved, and in another order");
        assert!(one_is_new(&[street[0], lamp(12.0, true), street[1]], &street, SAME));
        assert!(!one_is_new(&[street[0], lamp(45.0, false), street[1]], &street, SAME));
        assert!(one_is_new(&[lamp(5.0, true), lamp(5.2, true)], &street[..1], SAME), "two in one place are two");
        assert!(!one_is_new(&[], &street, SAME) && one_is_new(&street, &[], SAME));
    }

    #[test]
    fn a_lamp_gives_change_lamp_when_it_comes_or_goes_and_not_when_it_moves() {
        let title = title(&[0x6B5_2000, 0x88C_D000, 0x8D7_A000, 0x9AA_C000, 0x9E5_8000, 0x9F1_4000, 0xA21_0000, 0xA94_B000, 0xA94_C000, 0xAB4_B000]);
        let lamps: &'static mut [u64] = Box::leak(vec![0u64; LAMP / 8].into_boxed_slice());
        let mut light = Light::new();
        // (Read before the closure has the lamps to itself.)
        let lamps_at = lamps.as_ptr() as usize;
        let mut at = |x: f32| unsafe {
            (lamps.as_mut_ptr() as *mut Place).write([x, 0.0, 0.0]);
            light.changes(title, true)
        };
        unsafe {
            title.write(LAMPS, lamps_at);
            title.write(LAMPS_COUNT, 1u32);
            assert_eq!([at(1.0), at(1.0), at(1.04)], [Change::Nothing; 3]);
            assert_eq!([at(1.10), at(2.0), at(4.0), at(4.0)], [Change::Nothing, Change::Nothing, Change::Lamp, Change::Nothing]);
            title.write(LAMPS_COUNT, 0u32);
            assert_eq!([at(4.0), at(4.0)], [Change::Lamp, Change::Nothing]);
        }
    }

    #[test]
    fn a_room_and_a_flash_are_another_light_and_lamps_are_compared_only_with_what_was_looked_at() {
        let title = title(&[0x6B5_2000, 0x88C_D000, 0x8D7_A000, 0x9AA_C000, 0x9E5_8000, 0x9F1_4000, 0xA21_0000, 0xA94_B000, 0xA94_C000, 0xAB4_B000]);
        let lamps: &'static mut [u64] = Box::leak(vec![0u64; LAMP / 8].into_boxed_slice());
        let mut light = Light::new();
        let mut changes = |look: bool| unsafe { light.changes(title, look) };
        unsafe {
            title.write(LAMPS, lamps.as_ptr() as usize);
            assert_eq!([changes(true), changes(true)], [Change::Nothing; 2]);
            title.write(LAMPS_COUNT, 1u32);
            assert_eq!([changes(true), changes(true)], [Change::Lamp, Change::Nothing]);
            title.write(LAMPS_COUNT, 0u32);
            assert_eq!([changes(false), changes(true), changes(true)], [Change::Nothing; 3]);
            title.write(ROOM, 3u32);
            assert_eq!([changes(true), changes(true)], [Change::Whole, Change::Nothing]);
            title.write(LIGHTNING, 1u32);
            assert_eq!([changes(true), changes(true)], [Change::Whole; 2]);
            title.write(LIGHTNING, 0u32);
            title.write(CLOCK_STEP, -3600i32);
            assert_eq!(changes(true), Change::Whole);
        }
    }

    /// Drives at 60 frames a second behind a calm start, by the one rule or the other: what each frame has for its number of how far indoors and its building,
    /// and which steps the caches took.
    fn drives(course: &[(f32, usize)], by_rooms: bool) -> Vec<Step> {
        let (mut beat, mut now) = settled(60);
        let mut rooms = Rooms::new();
        course
            .iter()
            .map(|(share, building)| {
                now += 16_667;
                beat.frame(now, false);
                beat.choose(now, true, rooms.goes((share.to_bits(), *building, 0)).change(by_rooms), false)
            })
            .collect()
    }

    fn rested(steps: &[Step]) -> usize {
        100 * steps.iter().filter(|step| **step == Step::Rests).count() / steps.len()
    }

    #[test]
    fn a_street_with_doors_is_no_other_room() {
        // Ten seconds past doors: up to 0.35 and back to nothing, one in two seconds.
        let street: Vec<(f32, usize)> = (0..600).map(|n| (0.35 * (1.0 - ((n % 120) as f32 / 60.0 - 1.0).abs()), 0)).collect();
        assert_eq!(rested(&drives(&street, false)), 0, "as it was: held all the way");
        let steps = drives(&street, true);
        assert!(rested(&steps) >= 40 && !steps.contains(&Step::Calm), "{}", rested(&steps));
        // A frame is made for each step of it, so the light goes along.
        assert!(steps.iter().filter(|step| **step == Step::Lamp).count() >= 50);
    }

    #[test]
    fn a_tunnel_and_a_garage_are_another_room() {
        let into = |frames: usize, building: usize| (0..300).map(move |n| ((n as f32 / frames as f32).min(1.0), if n * 2 > frames { building } else { 0 })).collect::<Vec<_>>();
        // At 100 km/h through a tunnel's mouth, with a building of its own; on foot through a garage door, with and without one.
        for (frames, building) in [(20, 7), (150, 7), (150, 0)] {
            let steps = drives(&into(frames, building), true);
            let first = steps.iter().position(|step| *step == Step::Calm).expect("it is seen");
            assert!(first <= frames / 2 + 2, "{frames}: {first}");
            assert!(steps[first..first + 110].iter().all(|step| *step == Step::Calm), "{frames}, {building}: two calm seconds from the door on");
        }
        // At speed no frame rests on the way in either: each is a step.
        assert!(!drives(&into(18, 7), true)[..18].iter().skip(1).any(|step| *step == Step::Rests));
        // Out again is the same.
        let out: Vec<(f32, usize)> = into(150, 0).into_iter().rev().collect();
        let steps = drives(&out, true);
        assert!(steps[150] != Step::Calm && steps[245] == Step::Calm, "{:?}", &steps[230..250]);
    }

    #[test]
    fn beside_a_door_it_is_not_now_in_and_now_out_and_small_slides_add_up() {
        let mut rooms = Rooms::new();
        let mut goes = |share: f32| rooms.goes((share.to_bits(), 0, 0));
        assert_eq!([0.02, 0.04, 0.06, 0.06, 0.08].map(&mut goes), [Moved::Slid, Moved::Slid, Moved::Stepped, Moved::Nowhere, Moved::Slid]);
        assert_eq!([0.51, 0.49, 0.51, 0.45, 0.39, 0.45].map(&mut goes), [Moved::Crossed, Moved::Slid, Moved::Slid, Moved::Stepped, Moved::Crossed, Moved::Stepped]);
        assert_eq!([f32::NAN, 0.45, -1.0].map(&mut goes), [Moved::Elsewhere, Moved::Slid, Moved::Elsewhere]);
        // Another building or room counts whatever the number does, as it did.
        let mut rooms = Rooms::new();
        assert_eq!([(0, 1, 0), (0, 1, 2), (0, 0, 0)].map(|room| rooms.goes(room)), [Moved::Elsewhere; 3]);
        for moved in [Moved::Slid, Moved::Stepped, Moved::Crossed, Moved::Elsewhere] {
            assert_eq!(moved.change(false), Change::Whole, "without the part all is as it was");
        }
    }

    #[test]
    fn the_log_says_what_moved_and_how_long_the_number_alone_held_the_caches() {
        let mut doors = Doors::new();
        assert!(doors.told(false).is_none());
        // A slide: held for it from there on. Then another building: what follows is for that one.
        for n in 0..240u64 {
            let moved = [Moved::Nowhere, Moved::Slid, Moved::Elsewhere][usize::from(n == 10) + 2 * usize::from(n == 70)];
            let change = moved.change(false);
            doors.goes(n * 16_667, moved, Some(0.1), change, false);
        }
        assert_eq!((doors.held, doors.moves[Moved::Slid as usize], doors.moves[Moved::Elsewhere as usize]), (60, 1, 1));
        let line = doors.told(false).unwrap();
        assert!(line.contains("of 240 frames 1 had another building or room") && line.contains("0.10 and 0.10") && line.ends_with("were held in 60"), "{line}");
        assert!(doors.told(true).is_none(), "it begins anew");
    }

    #[test]
    fn the_changed_code_reads_ours_and_nothing_else_of_it_changes() {
        let own = Own { at_work: AtomicU8::new(0), side: AtomicU32::new(0) };
        let base = (&raw const own as usize) - 0x1000_0000;
        let all = edits(base, &own).expect("in reach");
        assert_eq!(all.len(), ASKED_BY.len() + SIDE_READ_BY.len());
        for edit in &all {
            assert_eq!((edit.old.len(), &edit.old[..2], edit.old.get(6)), (edit.new.len(), &edit.new[..2], edit.new.get(6)));
            let to = |code: &[u8]| leads(base + edit.rva + 2, code[2..6].try_into().unwrap(), code.len() - 6);
            let (title, ours) = if edit.new.len() == 7 { (AT_WORK, own.at_work.as_ptr() as usize) } else { (SIDE, own.side.as_ptr() as usize) };
            assert_eq!((to(&edit.old), to(&edit.new)), (base + title, ours));
        }
        assert!(edits(base + (1 << 33), &own).is_none(), "out of reach");
    }

    #[test]
    fn sky_watch_checks_only_whole_light_and_never_reads_lamps() {
        assert_eq!(CODE.iter().filter(|(rva, _)| SKY_CODE.contains(rva)).count(), SKY_CODE.len());
        assert_eq!(NAMED_AT.iter().filter(|(place, ..)| SKY_NAMED.contains(place)).count(), SKY_NAMED.len());
        // Only the five whole-light pages are committed; any read of LAMPS, LAMPS_COUNT or CAMERAS faults here.
        let title = title(&[0x8D7_A000, 0x9AA_C000, 0x9E5_8000, 0x9F1_4000, 0xAB4_B000]);
        let mut light = Light::new();
        unsafe {
            assert!(!light.whole_changes_by(title, false));
            title.write(ROOM, 4u32);
            assert!(light.whole_changes_by(title, false));
            assert!(!light.whole_changes_by(title, false));
            title.write(LIGHTNING, 1u32);
            assert!(light.whole_changes_by(title, true));
            title.write(LIGHTNING, 0u32);
            assert!(!light.whole_changes_by(title, true));
            title.write(CLOCK_STEP, -3600i32);
            assert!(light.whole_changes_by(title, true));
            title.write(CLOCK_STEP, 0i32);
            title.write(INDOORS, 0.10f32.to_bits());
            assert!(light.whole_changes_by(title, false));
            title.write(INDOORS, 0.12f32.to_bits());
            assert!(!light.whole_changes_by(title, true));
            title.write(INDOORS, 0.60f32.to_bits());
            assert!(light.whole_changes_by(title, true));
        }
    }

    #[test]
    fn at_speed_period_runs_caches_in_a_third_of_frames() {
        for (fps, low, high) in [(60u64, 195usize, 208usize), (71u64, 195usize, 210usize)] {
            let (mut beat, mut now) = settled(fps);
            let mut ran = 0usize;
            for _ in 0..(10 * fps) {
                now += 1_000_000 / fps;
                beat.frame(now, false);
                if beat.choose_in_with(now, true, Change::Nothing, false, true, 50_000) != Step::Rests {
                    ran += 1;
                }
            }
            assert!((low..=high).contains(&ran), "{fps} fps: {ran} runs in 10 s");
        }
    }

    #[test]
    fn at_speed_caches_stay_apart_from_30hz_gather_under_beats_even_and_wake_on_lamps_or_tunnels() {
        let fast = super::super::motion_rest::cache_period_us(1.0);
        assert_eq!(fast, super::super::motion_rest::FAST_PERIOD_US);
        for fps in [60u64, 72, 90, 120] {
            let dt = 1_000_000 / fps;
            let (mut caches, mut gather) = (Beat::new(0), Beat::placed(0, beats::HALF_US));
            let mut now = 0u64;
            let (mut c_ran, mut g_ran, mut both) = (0usize, 0usize, 0usize);
            for n in 1..=(12 * fps) {
                now += dt;
                caches.frame(now, false);
                gather.frame(now, false);
                let c = caches.choose_in_with_busy(now, true, Change::Nothing, false, true, fast, false);
                let g = gather.choose_in_with_busy(now, true, Change::Nothing, false, true, PERIOD_US, c == Step::Due);
                if n > 2 * fps + 10 {
                    c_ran += usize::from(c == Step::Due);
                    g_ran += usize::from(g == Step::Due);
                    both += usize::from(c == Step::Due && g == Step::Due);
                }
            }
            assert!((190..=205).contains(&c_ran), "{fps} fps: caches {c_ran}");
            assert!((285..=305).contains(&g_ran), "{fps} fps: gather {g_ran}");
            assert_eq!(both, 0, "{fps} fps: caches and gather collided {both} times");
        }
        let (mut beat, mut now) = settled(72);
        now += 13_889;
        beat.frame(now, false);
        assert_eq!(beat.choose_in_with_busy(now, true, Change::Lamp, false, true, fast, false), Step::Lamp);
        now += 13_889;
        beat.frame(now, false);
        assert_eq!(beat.choose_in_with_busy(now, true, Change::Whole, false, true, fast, false), Step::Calm);
    }

    #[test]
    fn outdoors_by_share_ignores_exterior_room_id_and_blocks_doorways() {
        let mut light = Light::new();
        // Outdoors with non-zero exterior ROOM/BUILDING IDs: `is_indoors` false-positives, `outdoors_by_share` stays true.
        light.rooms.goes((0.07f32.to_bits(), 0x1000, u32::MAX));
        assert!(light.is_indoors());
        assert!(light.outdoors_by_share());
        // Approaching a doorway (`INDOORS >= 0.25`) or inside (`> 0.5`) or non-finite fails closed (not outdoors).
        light.rooms.goes((0.25f32.to_bits(), 0, 0));
        assert!(!light.outdoors_by_share());
        light.rooms.goes((0.60f32.to_bits(), 0, 0));
        assert!(!light.outdoors_by_share());
        light.rooms.goes((f32::NAN.to_bits(), 0, 0));
        assert!(!light.outdoors_by_share());
        // Stepping cleanly back outdoors restores `outdoors_by_share`.
        light.rooms.goes((0.0f32.to_bits(), 0, u32::MAX));
        assert!(light.outdoors_by_share());
    }

    #[test]
    fn beat_slow_limit_override_rests_between_28_and_39_fps() {
        const SLOW_36: u64 = 36_000;
        let (mut beat, mut now) = settled(45);
        // At 33 fps (30.3 ms/frame): default SLOW_US forces Calm every frame, while SLOW_36 rests ~40–50% at 20 Hz.
        let mut rested = 0usize;
        for _ in 0..120 {
            now += 30_303;
            beat.frame(now, false);
            assert!(!beat.may_rest(now));
            assert!(beat.may_rest_under(now, SLOW_36));
            let step = beat.choose_in_with_slow(now, true, Change::Nothing, false, true, 50_000, SLOW_36);
            assert_ne!(step, Step::Calm);
            rested += usize::from(step == Step::Rests);
        }
        assert!((40..=65).contains(&rested), "33 fps 20 Hz rested={rested}/120");
        // Below 28 fps (40 ms/frame > 36 ms): fails closed to Calm.
        now += 40_000;
        beat.frame(now, false);
        assert_eq!(beat.choose_in_with_slow(now, true, Change::Nothing, false, true, 50_000, SLOW_36), Step::Calm);
    }

    #[test]
    fn gi_cache_spread_caps_45fps_to_half_rate_without_back_to_back_runs_or_gather_collisions() {
        // At 45 fps (22.22 ms): stock 30 Hz fires 2 of every 3 frames (~66.7%), while `no_back_to_back_due = true` caps caches to 50% (220/440)
        // with zero back-to-back runs. `defer_busy` headroom is intentionally capped so 30 Hz `gather` never starves down to 22.5 Hz:
        // with `gather` preserved at 30 Hz (2 of 3 frames = 293/440) and caches at 50% (220/440), the pigeonhole minimum overlap is
        // `220 + 293 - 440 = 73` frames (1 in 6), which is half of stock 67% caches without starving `gather`.
        let dt = 22_222u64;
        let (mut caches_stock, mut caches_spread, mut gather) = (Beat::new(0), Beat::new(0), Beat::placed(0, beats::HALF_US));
        let mut now = 0u64;
        let (mut stock_ran, mut spread_ran, mut gather_ran, mut prev_spread, mut back_to_back, mut collisions) = (0usize, 0usize, 0usize, false, 0usize, 0usize);
        for n in 1..=540u64 {
            now += dt;
            caches_stock.frame(now, false);
            caches_spread.frame(now, false);
            gather.frame(now, false);
            let cs = caches_stock.choose_in_with_busy(now, true, Change::Nothing, false, true, PERIOD_US, false);
            let cp = caches_spread.choose_in_with_spread(now, true, Change::Nothing, false, true, PERIOD_US, false, true);
            let g = gather.choose_in_with_busy(now, true, Change::Nothing, false, true, PERIOD_US, cp == Step::Due);
            if n > 100 {
                stock_ran += usize::from(cs == Step::Due);
                let ran = cp == Step::Due;
                spread_ran += usize::from(ran);
                gather_ran += usize::from(g == Step::Due);
                if ran && prev_spread {
                    back_to_back += 1;
                }
                prev_spread = ran;
                if ran && g == Step::Due {
                    collisions += 1;
                }
            }
        }
        assert!(stock_ran >= 285, "stock 45 fps runs ~67%: got {stock_ran}/440");
        assert!((218..=222).contains(&spread_ran), "spread 45 fps runs 50%: got {spread_ran}/440");
        assert!((290..=296).contains(&gather_ran), "gather preserves 30 Hz (~66.7%): got {gather_ran}/440");
        assert_eq!(back_to_back, 0, "no back-to-back steady cache runs");
        assert!(collisions <= 75, "collisions should stay at the 50%+66.7% pigeonhole floor (~73): got {collisions}");
        // Lamp and Calm wakes still fire immediately even right after an active frame.
        let (mut beat, mut t) = settled(45);
        t += dt;
        beat.frame(t, false);
        assert_eq!(beat.choose_in_with_spread(t, true, Change::Lamp, false, true, PERIOD_US, false, true), Step::Lamp);
        t += dt;
        beat.frame(t, false);
        assert_eq!(beat.choose_in_with_spread(t, true, Change::Lamp, false, true, PERIOD_US, false, true), Step::Lamp);
        t += dt;
        beat.frame(t, false);
        assert_eq!(beat.choose_in_with_spread(t, true, Change::Whole, false, true, PERIOD_US, false, true), Step::Calm);
    }
}
