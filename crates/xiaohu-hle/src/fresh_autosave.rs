//! `XIAOHU_FRESH_AUTOSAVE` ("Fresh autosave before missions" in the menu; off
//! by default): keeps the title's own autosave young while the player is free,
//! so that there is one from shortly before when a mission or an encounter
//! begins.
//!
//! It cannot be made as a mission begins. The title takes many frames from the
//! request to the data (its scripts hand theirs in), and it drops an autosave
//! on the way there once its scripts have set the mission flag. An encounter
//! shows nowhere in its code before it runs.
//!
//! The save is the title's: its own request ([`REQUEST`], the native its
//! scripts call for an autosave), on the thread that runs its scripts
//! ([`look`], from `apps/xiaohu` `script_natives.rs`), into the autosave slot
//! the title picks itself. No byte of a save is ours. It is asked for only
//! - in plain play: no menu, map, scene, fade or loading, no mission flag for a
//!   minute, and by the questions the title's own scripts put before theirs
//!   ([`SAVE_BLOCKS`], [`IN_PROGRESS`]);
//! - when the last save is as old as [`minutes`], or, as most missions begin
//!   where one drives to, right after leaving a vehicle when it is
//!   [`ARRIVED_AFTER`] old;
//! - or, with `XIAOHU_FRESH_AUTOSAVE_AT_START`, when the scripts load another
//!   script ([`SCRIPT_REQUEST`]) and it is as old as that: in the one trace there
//!   is, a script ran a quarter of a second after it was asked for, and none was
//!   in two minutes of free play. That this comes before each mission, and early
//!   enough, no run has shown yet;
//! - when the title would write without a question ([`SLOT_TAKEN`]); else it
//!   asks whether to replace the autosave, and a no switches its autosave off;
//! - and once a copy of the slot as it is lies in `save-backups`
//!   ([`keep_copy`]). Whatever autosave the title writes, ours or its own, is
//!   copied before the next is asked for: the one from after a mission, or the
//!   newest one when an older save was loaded since. No copy, no request.
//!
//! F3 and the menu's row "Autosave Now" ([`press`]), both there while the option
//! is on, go the same way without the wait. Build 1.0.2.1 only, and only where
//! every byte gone by is the known one.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use crate::modules::xgamesave;

/// The native that tells the title's clock: its scripts ask it in every frame,
/// so [`look`] comes with it.
pub const CLOCK: usize = 0x3E8_5810;

/// The native `() -> bool` with which the title's scripts ask for an autosave.
const REQUEST: usize = 0x446_1180;
/// The natives `() -> bool` the scripts ask before it, as seen in a run: whether
/// every script with something to save is ready, and whether an autosave runs.
const SAVE_BLOCKS: usize = 0x44F_BA80;
const IN_PROGRESS: usize = 0x446_00C0;
/// The native `(script's hash, ..)` with which the scripts load another script.
pub const SCRIPT_REQUEST: usize = 0x446_1230;
/// Byte: the scripts say that a mission runs. The save looks at it as well.
const MISSION: usize = 0x98F_84A8;
/// Byte: the title replaces the autosave unasked. It sets it as a game begins or
/// is loaded, from whatever slot (`+0x21b7940`), and never takes it back.
const SLOT_TAKEN: usize = 0x78B_2779;

/// The slot the title's autosave goes to: 15, which it picks for the request.
const SLOT: &str = "SARC0015";

/// What is gone by, and how it begins or reads in the known build.
const CODE: [(usize, &[u8]); 13] = [
    (REQUEST, &[0x56, 0x57, 0x48, 0x83, 0xEC, 0x28, 0x83, 0x79, 0x10, 0x00]),
    // Its call of the request, and that one's tests: the saving switched off,
    // the title's autosave option, a load under way.
    (0x446_119E, &[0xE8, 0x4D, 0x06, 0x02, 0x00]),
    (0x448_17F0, &[0x48, 0x83, 0xEC, 0x28, 0xE8, 0x37, 0x00, 0x00, 0x00, 0x84, 0xC0, 0x75, 0x23]),
    (0x448_180E, &[0x80, 0xB8, 0x10, 0x04, 0x00, 0x00, 0x01, 0x75, 0x09, 0x80, 0x3D, 0xA2, 0x5F, 0x97, 0x05, 0x00]),
    (0x28B_B500, &[0x48, 0x83, 0xEC, 0x28, 0xE8, 0xD7, 0xFF, 0xFF, 0xFF, 0x84, 0xC0]),
    // `mov edx, 15`: the autosave's slot.
    (0x28B_833E, &[0xBA, 0x0F, 0x00, 0x00, 0x00]),
    // The save's test of the mission flag, and the test before the question.
    (0x289_C4F6, &[0x80, 0x3D, 0xAB, 0xBF, 0x05, 0x07, 0x00]),
    (0x289_4FB4, &[0x80, 0x3D, 0xBE, 0xD7, 0x01, 0x05, 0x00]),
    (0x446_125B, &[0xE8, 0xF0, 0x03, 0x02, 0x00]),
    // The two questions, and what each of them calls.
    (SAVE_BLOCKS, &[0x56, 0x57, 0x48, 0x83, 0xEC, 0x28, 0x83, 0x79, 0x10, 0x00]),
    (0x44F_BA9E, &[0xE8, 0x3D, 0x01, 0xE7, 0xFC]),
    (IN_PROGRESS, &[0x56, 0x57, 0x48, 0x83, 0xEC, 0x28, 0x83, 0x79, 0x10, 0x00]),
    (0x446_00DE, &[0xE8, 0x9D, 0x0D, 0x12, 0xFD]),
];

/// In seconds: how often the title is looked at.
const LOOK_EVERY: f64 = 0.5;
/// After a longer time without a look nothing seen before it counts.
const GAP: f64 = 5.0;
/// Plain play for so long, and no mission for so long.
const PLAIN_FOR: f64 = 5.0;
const FREE_FOR: f64 = 60.0;
/// Out of a vehicle after a ride of [`RIDE`]: for [`ARRIVED_FOR`] that counts
/// as having come somewhere, and the last save need only be this old.
const RIDE: f64 = 60.0;
const ARRIVED_FOR: f64 = 120.0;
const ARRIVED_AFTER: f64 = 240.0;
/// So long a script that is asked for counts as one about to begin.
const STARTS_FOR: f64 = 1.0;
/// So long the title may take from the request to the save on the drive, and so
/// long nothing is asked after a no.
const WRITTEN_WITHIN: f64 = 60.0;
const AFTER_A_NO: f64 = 60.0;
/// The menu's row: so old the last save must be, and so long it waits for play.
const PRESS_AFTER: f64 = 60.0;
const PRESS_WAITS: f64 = 60.0;

const COPY_PREFIX: &str = "before-autosave-";
const COPY_WORK: &str = ".tmp-before-autosave";
const COPIES_KEPT: usize = 10;

static ON: AtomicBool = AtomicBool::new(false);
static PRESSED: AtomicBool = AtomicBool::new(false);
/// A press or a request has no answer yet: looks go on for it, the option off or not.
static PENDING: AtomicBool = AtomicBool::new(false);
/// The image, once it is known to be the build above (0: not).
static BASE: AtomicUsize = AtomicUsize::new(0);
/// When the title is looked at next, in ms since [`now`]'s start.
static NEXT_LOOK: AtomicU64 = AtomicU64::new(0);
static WATCH: Mutex<Watch> = Mutex::new(Watch::NEW);
/// The folder with the containers of the title's saves.
static ROOT: Mutex<Option<PathBuf>> = Mutex::new(None);

fn watch() -> MutexGuard<'static, Watch> {
    WATCH.lock().unwrap_or_else(|e| e.into_inner())
}

/// Seconds since the first call.
fn now() -> f64 {
    static BEGAN: OnceLock<Instant> = OnceLock::new();
    BEGAN.get_or_init(Instant::now).elapsed().as_secs_f64()
}

/// How old the last save may get while the player is free
/// (`XIAOHU_FRESH_AUTOSAVE_MINUTES`).
fn minutes() -> f64 {
    static MINUTES: OnceLock<f64> = OnceLock::new();
    *MINUTES.get_or_init(|| {
        let set = |name| std::env::var(name).ok().filter(|v: &String| !v.trim().is_empty());
        minutes_of(set("XIAOHU_FRESH_AUTOSAVE_MINUTES").or_else(|| set("VICTORY_FRESH_AUTOSAVE_MINUTES")).as_deref())
    })
}

/// `XIAOHU_FRESH_AUTOSAVE_AT_START` (off): also when a script is loaded.
fn at_start() -> bool {
    static AT_START: OnceLock<bool> = OnceLock::new();
    *AT_START.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_FRESH_AUTOSAVE_AT_START", "VICTORY_FRESH_AUTOSAVE_AT_START")
            .unwrap_or(false)
    })
}

/// A script calls [`SCRIPT_REQUEST`] for `script`, before the title does.
pub fn script_asked_for(script: u32) {
    /// A line each for so many, for the log of a run.
    const TOLD: u64 = 200;
    static SEEN: AtomicU64 = AtomicU64::new(0);
    if !on() || !possible() {
        return;
    }
    if SEEN.fetch_add(1, Ordering::Relaxed) < TOLD {
        tracing::info!(script = format_args!("{script:#010x}"), "fresh autosave: the title's scripts load a script");
    }
    if at_start() {
        watch().starts = Some(now());
        // The next question for the clock looks: in this frame or the next.
        NEXT_LOOK.store(0, Ordering::Relaxed);
    }
}

fn minutes_of(raw: Option<&str>) -> f64 {
    const DEFAULT: f64 = 10.0;
    let Some(raw) = raw else { return DEFAULT };
    match raw.trim().parse::<f64>() {
        Ok(m) if (5.0..=120.0).contains(&m) => m,
        _ => {
            tracing::warn!("settings: XIAOHU_FRESH_AUTOSAVE_MINUTES={raw:?} is not 5 to 120, using {DEFAULT}");
            DEFAULT
        }
    }
}

/// Hands on the option's value (`crate::settings`).
pub fn ask(on: bool) {
    if ON.swap(on, Ordering::AcqRel) != on {
        tracing::info!(on, "fresh autosave (XIAOHU_FRESH_AUTOSAVE)");
    }
}

/// The option's value.
pub fn on() -> bool {
    ON.load(Ordering::Acquire)
}

/// Whether the title is one this works with.
pub fn possible() -> bool {
    BASE.load(Ordering::Acquire) != 0
}

/// The menu's row, or F3: an autosave once the player plays (the menu closed). A
/// notice says what came of it.
pub fn press() {
    if possible() {
        PRESSED.store(true, Ordering::Release);
    } else {
        tell(Why::Title.text());
    }
}

/// Keeps the image's place if all of [`CODE`] is there. Call before the title
/// runs, for build 1.0.2.1 alone.
///
/// # Safety
/// `base` is the mapped image of that build.
pub unsafe fn install(base: usize) {
    for (at, code) in CODE {
        // SAFETY: within the image's code, which is mapped as a whole.
        let there = unsafe { std::slice::from_raw_parts((base + at) as *const u8, code.len()) };
        if there != code {
            tracing::warn!("fresh autosave: title+{at:#x} is not as known, it stays off");
            return;
        }
    }
    BASE.store(base, Ordering::Release);
}

/// The title has opened its saves in `root`.
pub(crate) fn saves_in(root: &Path) {
    *ROOT.lock().unwrap_or_else(|e| e.into_inner()) = Some(root.to_owned());
}

/// The title has written a save (`modules::xgamesave`).
pub(crate) fn saved(container: &str) {
    // The slots alone: the profile and the settings are no place in the story.
    if container.starts_with("SARC") {
        let ours = watch().saved(now(), container == SLOT);
        if ours {
            tracing::info!(container, "fresh autosave: the title has written it");
        }
    }
}

/// Whether the title is at an autosave that was asked for here (F3, the menu's row or the time).
pub(crate) fn asked() -> bool {
    watch().asked.is_some()
}

/// Whether [`look`] is to be called now. For every native call of [`CLOCK`].
pub fn due() -> bool {
    if !(ON.load(Ordering::Relaxed) || PRESSED.load(Ordering::Relaxed) || PENDING.load(Ordering::Relaxed))
        || !possible()
    {
        return false;
    }
    let ms = (now() * 1000.0) as u64;
    let next = NEXT_LOOK.load(Ordering::Relaxed);
    let after = ms + (LOOK_EVERY * 1000.0) as u64;
    ms >= next && NEXT_LOOK.compare_exchange(next, after, Ordering::Relaxed, Ordering::Relaxed).is_ok()
}

/// What a script's call of a native hands it.
#[repr(C)]
struct Context {
    args: *const u64,
    ret: *mut u64,
    arg_count: u32,
    ret_count: u32,
}

/// Asks the native at title+`at`, which takes nothing and answers yes or no.
///
/// # Safety
/// `at` is [`REQUEST`], [`SAVE_BLOCKS`] or [`IN_PROGRESS`] in the image at `base`, checked by
/// [`install`], and the caller is the thread that runs the title's scripts,
/// where a script calls a native.
unsafe fn native(base: usize, at: usize) -> bool {
    let (args, mut ret) = ([0u64; 2], [0u64; 2]);
    let mut context = Context {
        args: args.as_ptr(),
        ret: ret.as_mut_ptr(),
        arg_count: 0,
        ret_count: 1,
    };
    // SAFETY: the caller's; the native takes the scripts' lock itself.
    unsafe {
        let native: unsafe extern "system" fn(*mut Context) = std::mem::transmute(base + at);
        native(&raw mut context);
    }
    ret[0] != 0
}

/// Looks at the title, and asks it for an autosave when it is time.
///
/// # Safety
/// On the thread that runs the title's scripts, where one of them calls a
/// native, and after [`due`] said so.
pub unsafe fn look() {
    let base = BASE.load(Ordering::Acquire);
    // SAFETY: `BASE` is set for the known build alone; the bytes lie in its data,
    // which the title changes meanwhile.
    let byte = |at: usize| unsafe { ((base + at) as *const u8).read_volatile() } != 0;
    let mission = byte(MISSION);
    // SAFETY: as above.
    let (plain, rides) = unsafe { (crate::moment_feed::plain_play(base), crate::vehicle::rides(base)) };
    // SAFETY: the caller's thread and moment.
    let ready = || unsafe { native(base, SAVE_BLOCKS) && !native(base, IN_PROGRESS) };
    let sight = Sight {
        mission,
        plain: plain && !mission && ready(),
        rides,
        slot_taken: byte(SLOT_TAKEN),
    };
    let pressed = PRESSED.swap(false, Ordering::AcqRel);
    let act = {
        let mut watch = watch();
        let act = watch.step(now(), sight, ON.load(Ordering::Acquire), pressed, minutes() * 60.0);
        PENDING.store(watch.pressed.is_some() || watch.asked.is_some(), Ordering::Relaxed);
        act
    };
    match act {
        Act::Wait => {}
        Act::MissionBegins(age) => tracing::info!(
            save_age_s = format_args!("{age:.0}"),
            "fresh autosave: a mission begins; the last save of this run is that old"
        ),
        Act::Refused(why) => {
            tracing::info!(why = why.word(), "fresh autosave: not now, as the menu's row was pressed");
            tell(why.text());
        }
        Act::Copy => start_copy(),
        Act::Ask { age, pressed } => {
            // SAFETY: the caller's thread and moment.
            let taken = unsafe { native(base, REQUEST) };
            tracing::info!(
                save_age_s = format_args!("{age:.0}"),
                pressed,
                taken,
                "fresh autosave: asked the title for its autosave"
            );
            if !taken {
                watch().refused(now());
            }
            if pressed {
                tell(if taken { "autosave.asked" } else { Why::Title.text() });
            }
        }
        Act::Lost => {
            tracing::info!("fresh autosave: the title took the request and wrote nothing (a mission, or no room)");
        }
    }
}

fn tell(key: &'static str) {
    xiaohu_gpu::overlay::show_notice(xiaohu_core::i18n::text(key), Duration::from_secs(5));
}

/// What [`look`] saw.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Sight {
    mission: bool,
    plain: bool,
    rides: bool,
    slot_taken: bool,
}

/// Why the menu's row does nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Why {
    Mission,
    Young,
    NotYet,
    NoCopy,
    Busy,
    Title,
}

impl Why {
    fn word(self) -> &'static str {
        match self {
            Why::Mission => "a mission runs",
            Why::Young => "saved a moment ago",
            Why::NotYet => "the title has not used its autosave in this run",
            Why::NoCopy => "no copy of the slot",
            Why::Busy => "no plain play",
            Why::Title => "the title says no",
        }
    }

    fn text(self) -> &'static str {
        match self {
            Why::Mission => "autosave.no_mission",
            Why::Young => "autosave.no_young",
            Why::NotYet => "autosave.no_not_yet",
            Why::NoCopy => "autosave.no_copy",
            Why::Busy => "autosave.no_busy",
            Why::Title => "autosave.no_title",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Act {
    Wait,
    MissionBegins(f64),
    Refused(Why),
    /// Keep the slot as it is now, then come again.
    Copy,
    Ask {
        age: f64,
        pressed: bool,
    },
    Lost,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CopyState {
    None,
    Making,
    There,
    Failed,
}

/// What was seen up to now, times in seconds of [`now`].
#[derive(Debug)]
struct Watch {
    looked: Option<f64>,
    /// The last save of a slot, or the first look at the title in play.
    save: Option<f64>,
    plain: Option<f64>,
    free: Option<f64>,
    rides: Option<f64>,
    left: Option<f64>,
    starts: Option<f64>,
    pressed: Option<f64>,
    asked: Option<f64>,
    not_before: f64,
    copy: CopyState,
    /// The slot was written while its copy was made: which of the two the copy
    /// holds is not known.
    again: bool,
}

impl Watch {
    const NEW: Watch = Watch {
        looked: None,
        save: None,
        plain: None,
        free: None,
        rides: None,
        left: None,
        starts: None,
        pressed: None,
        asked: None,
        not_before: 0.0,
        copy: CopyState::None,
        again: false,
    };

    fn step(&mut self, now: f64, s: Sight, on: bool, pressed: bool, every: f64) -> Act {
        if self.looked.is_none_or(|t| now - t > GAP) {
            (self.plain, self.free, self.rides, self.left) = (None, None, None, None);
        }
        self.looked = Some(now);
        if s.plain {
            self.plain.get_or_insert(now);
            self.save.get_or_insert(now);
        } else {
            self.plain = None;
        }
        if s.rides {
            self.rides.get_or_insert(now);
            self.left = None;
        } else if let Some(from) = self.rides.take() {
            self.left = (now - from >= RIDE).then_some(now);
        }
        let age = self.save.map_or(0.0, |t| now - t);
        if pressed {
            self.pressed = Some(now);
        }
        if s.mission {
            let begins = self.free.take().is_some();
            if self.pressed.take().is_some() {
                return Act::Refused(Why::Mission);
            }
            return if begins { Act::MissionBegins(age) } else { Act::Wait };
        }
        let free = now - *self.free.get_or_insert(now);
        if let Some(at) = self.asked {
            if now - at < WRITTEN_WITHIN {
                return Act::Wait;
            }
            self.asked = None;
            self.not_before = now + AFTER_A_NO;
            return Act::Lost;
        }
        let plain = self.plain.map_or(0.0, |t| now - t);
        if let Some(at) = self.pressed {
            if plain < LOOK_EVERY {
                // The menu may still be open.
                if now - at < PRESS_WAITS {
                    return Act::Wait;
                }
                self.pressed = None;
                return Act::Refused(Why::Busy);
            }
            let why = if !s.slot_taken {
                Some(Why::NotYet)
            } else if age < PRESS_AFTER {
                Some(Why::Young)
            } else {
                (self.copy == CopyState::Failed).then_some(Why::NoCopy)
            };
            if let Some(why) = why {
                self.pressed = None;
                return Act::Refused(why);
            }
        }
        let pressed = self.pressed.is_some();
        let since = |t: Option<f64>, most: f64| t.is_some_and(|t| now - t <= most);
        let arrived = since(self.left, ARRIVED_FOR) || since(self.starts, STARTS_FOR);
        let may = on
            && plain >= PLAIN_FOR
            && free >= FREE_FOR
            && s.slot_taken
            && now >= self.not_before;
        if may && self.copy == CopyState::None {
            // Ahead of the first request: a script that starts would not wait for it.
            self.copy = CopyState::Making;
            return Act::Copy;
        }
        let time = may && (age >= every || (age >= ARRIVED_AFTER && arrived));
        if !(pressed || time) {
            return Act::Wait;
        }
        match self.copy {
            CopyState::None => {
                self.copy = CopyState::Making;
                Act::Copy
            }
            CopyState::Making | CopyState::Failed => Act::Wait,
            CopyState::There => {
                self.asked = Some(now);
                self.pressed = None;
                Act::Ask { age, pressed }
            }
        }
    }

    /// The title said no to the request.
    fn refused(&mut self, now: f64) {
        self.asked = None;
        self.not_before = now + AFTER_A_NO;
    }

    /// A slot was written; whether it is the autosave that was asked for.
    fn saved(&mut self, now: f64, autosave: bool) -> bool {
        self.save = Some(now);
        if !autosave {
            return false;
        }
        // Another one is in the slot now, so that is the next to keep.
        match self.copy {
            CopyState::There => self.copy = CopyState::None,
            CopyState::Making => self.again = true,
            CopyState::None | CopyState::Failed => {}
        }
        self.asked.take().is_some()
    }

    /// The copy of the slot is made, or could not be.
    fn copied(&mut self, there: bool) {
        let again = std::mem::take(&mut self.again);
        self.copy = match (there, again) {
            (true, false) => CopyState::There,
            (true, true) => CopyState::None,
            (false, _) => CopyState::Failed,
        };
    }
}

/// Keeps the slot on a thread of its own: the title's must not wait for a drive.
fn start_copy() {
    let made = std::thread::Builder::new().name("xiaohu-slot-copy".to_owned()).spawn(|| {
        let root = ROOT.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let kept = root
            .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))
            .and_then(|root| {
                let keep = || keep_copy(&root, &crate::settings::save_share::stamp().replace(' ', "_"));
                keep().or_else(|e| {
                    if e.kind() != std::io::ErrorKind::AlreadyExists {
                        return Err(e);
                    }
                    // Another copy of this second: the next has a name of its own.
                    std::thread::sleep(Duration::from_millis(1100));
                    keep()
                })
            });
        copied(match kept {
            Ok(Some(name)) => {
                tracing::info!(copy = %name, "fresh autosave: the autosave slot as it was is kept in save-backups");
                true
            }
            Ok(None) => {
                tracing::info!("fresh autosave: no autosave there yet, so none to keep");
                true
            }
            Err(e) => {
                tracing::warn!(error = %e, "fresh autosave: no copy of the autosave slot, so nothing is asked for in this run");
                false
            }
        });
    });
    if let Err(e) = made {
        tracing::warn!(error = %e, "fresh autosave: no thread for the copy of the slot, so nothing is asked for in this run");
        copied(false);
    }
}

fn copied(there: bool) {
    watch().copied(there);
}

/// Copies the autosave slot of the containers in `root` (`<title>/saves/<user>/
/// <configuration>`) to `<title>/save-backups/before-autosave-<stamp>`, laid out
/// as the saves are, so that the import takes it. It is there as a whole, looked
/// at once more, or not at all. Returns its name; none without an autosave.
fn keep_copy(root: &Path, stamp: &str) -> std::io::Result<Option<String>> {
    let odd = || std::io::Error::new(std::io::ErrorKind::InvalidInput, "the saves lie in no title's folder");
    let title = root.ancestors().nth(3).ok_or_else(odd)?;
    let below = root.strip_prefix(title).map_err(|_| odd())?;
    let backups = title.join("save-backups");
    let name = format!("{COPY_PREFIX}{stamp}");
    if backups.join(&name).try_exists()? {
        return Err(std::io::ErrorKind::AlreadyExists.into());
    }
    let work = backups.join(COPY_WORK);
    if work.try_exists()? {
        xiaohu_core::host_files::remove_dir_all(&work)?;
    }
    let kept = xgamesave::copy_container(root, SLOT, &work.join(below)).and_then(|there| {
        if !there {
            return Ok(None);
        }
        std::fs::rename(&work, backups.join(&name))?;
        Ok(Some(name))
    });
    if kept.is_err() {
        let _ = xiaohu_core::host_files::remove_dir_all(&work);
    } else {
        prune(&backups);
    }
    kept
}

/// Whether `name` is of one of our copies: the stamp is `YYYY-MM-DD_HH-MM-SS`.
fn is_copy(name: &str) -> bool {
    name.strip_prefix(COPY_PREFIX).is_some_and(|stamp| {
        stamp.len() == 19
            && stamp.bytes().enumerate().all(|(at, b)| match at {
                4 | 7 | 13 | 16 => b == b'-',
                10 => b == b'_',
                _ => b.is_ascii_digit(),
            })
    })
}

/// Removes all but the newest [`COPIES_KEPT`] of our copies, and nothing else.
fn prune(backups: &Path) {
    let Ok(entries) = std::fs::read_dir(backups) else {
        return;
    };
    let mut copies: Vec<String> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| is_copy(name))
        .collect();
    copies.sort_unstable();
    copies.truncate(copies.len().saturating_sub(COPIES_KEPT));
    for old in copies {
        let _ = xiaohu_core::host_files::remove_dir_all(&backups.join(old));
    }
}

#[cfg(test)]
mod tests;
