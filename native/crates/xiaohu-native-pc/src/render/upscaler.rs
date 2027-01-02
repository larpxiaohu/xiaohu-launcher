//! Who makes the engine's picture as large as the screen, and how large the engine draws for it: what the player chose, changed while the game runs.
//!
//! The engine asks which upscaler it has and how large to draw at its start and whenever it makes its targets anew (its frame reset). So what is
//! wished ([`ask`], [`ask_part`]) counts from the moment the reset sets its sizes ([`resetting`]): every size it reads is a new one, and none before.
//! A reset is asked for the way the engine's own settings do it, by a byte, and on the thread that begins the engine's frames ([`frame_begins`]): the
//! engine looks at that byte twice at a frame's end, and a reset it only finds the second time runs beside the making of the next frame, which then
//! holds what the reset let go of. The upscaler itself is told anew by every reset, so a change of it is only a context of another kind
//! ([`super::dlss`]). All from Xiaohu Native's `dlss.rs` (GPL-3.0-or-later).
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::*};
use std::time::{Duration, Instant};

use xiaohu_native_game::hooks::Hooks;

/// Who does it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Who {
    /// The engine's own; [`crate::scale`] has it draw as large as is wished.
    Own,
    Dlss,
    Fsr,
}

impl Who {
    /// Whether it is to be had.
    fn there(self) -> bool {
        match self {
            Who::Own => true,
            Who::Dlss => super::dlss::there() && !GIVEN_UP.load(Relaxed),
            Who::Fsr => super::fsr::there(),
        }
    }

    /// For the player.
    fn says(self) -> String {
        match self {
            Who::Own => xiaohu_native_core::i18n::text("advice.dlss.own").to_owned(),
            ours => ours.name().to_owned(),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Who::Own => "the engine's own",
            Who::Dlss => "DLSS",
            Who::Fsr => "FSR",
        }
    }
}

/// DLSS is there, but makes no picture ([`gives_up_dlss`]).
static GIVEN_UP: AtomicBool = AtomicBool::new(false);

/// DLSS has made no picture for a while, whatever model it was asked with. The one that is next takes its place from the engine's next reset on, and
/// the player is told. It is tried again when the player chooses anew.
pub(super) fn gives_up_dlss(why: &str) {
    if GIVEN_UP.swap(true, Relaxed) {
        return;
    }
    let next = asked();
    tracing::warn!("upscaler: DLSS makes no picture ({why}), so it is given up: {next}");
    crate::advice::dlss_is_given_up(next.who.says());
}

pub(super) fn tries_dlss_again() {
    if GIVEN_UP.swap(false, Relaxed) {
        super::dlss::begins_anew();
        tracing::info!("upscaler: DLSS is tried again");
    }
}

/// What keeps the card from the DLSS it could have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Lack {
    File,
    Driver,
}

/// That, if the player wants DLSS, or the best there is; and what works instead.
pub(crate) fn lacks() -> Option<(Lack, String)> {
    let lack = lack(super::dlss::is_file_missing(), super::dlss::is_driver_old())?;
    matches!(ASKED.load(Relaxed), NOTHING | 1).then(|| (lack, asked().who.says()))
}

fn lack(file: bool, driver: bool) -> Option<Lack> {
    if file { Some(Lack::File) } else { driver.then_some(Lack::Driver) }
}

/// Those of ours, the best first.
const OURS: [Who; 2] = [Who::Dlss, Who::Fsr];

/// Those of ours that are to be had, by their numbers in the settings, the best first.
pub(crate) fn to_be_had() -> Vec<u32> {
    OURS.into_iter().filter(|who| who.there()).map(|who| if who == Who::Dlss { 1 } else { 2 }).collect()
}

/// Why a card that could have DLSS has none now, as a word of the texts `look.front.way.<word>`. None: it has it, or it never could.
pub(crate) fn dlss_is_kept_away() -> Option<&'static str> {
    if GIVEN_UP.load(Relaxed) {
        return Some("refused");
    }
    if Who::Dlss.there() {
        return None;
    }
    Some(match lack(super::dlss::is_file_missing(), super::dlss::is_driver_old())? {
        Lack::File => "no_file",
        Lack::Driver => "old_driver",
    })
}

/// Whether there is one of ours at all.
pub(super) fn any() -> bool {
    OURS.into_iter().any(Who::there)
}

/// An upscaler and how much of the output's width and height is drawn for it (bits of a float).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Choice {
    who: Who,
    part: u32,
}

/// How much is drawn if nothing is said. (F1 names it in `Target::layer_default`.)
const PART: f32 = 2.0 / 3.0;

pub(crate) fn part_unsaid() -> f64 {
    f64::from(PART)
}

const NOTHING: u32 = u32::MAX;
/// The number of the choice in the settings.
static ASKED: AtomicU32 = AtomicU32::new(NOTHING);
static ASKED_PART: AtomicU32 = AtomicU32::new(PART.to_bits());
/// What the engine was told; nothing before it asks.
static TAKEN: Mutex<Option<Choice>> = Mutex::new(None);

/// An upscaler by its number in the settings (none: the best there is).
pub(crate) fn ask(which: Option<u32>) {
    let which = which.unwrap_or(NOTHING);
    if ASKED.swap(which, Relaxed) != which {
        tries_dlss_again();
    }
}

pub(crate) fn ask_part(part: Option<f64>) {
    ASKED_PART.store((part.unwrap_or(f64::from(PART)).clamp(0.2, 1.0) as f32).to_bits(), Relaxed);
}

/// Whether the player wants one of ours, as far as is known before there is a card: whether it is to be had shows later.
pub(super) fn may_be_ours() -> bool {
    matches!(ASKED.load(Relaxed), NOTHING | 1 | 2)
}

/// Who that number means: one that is not to be had leaves the engine's own.
fn meant(which: u32, there: impl Fn(Who) -> bool) -> Who {
    let one = match which {
        NOTHING => OURS.into_iter().find(|&w| there(w)),
        1 => Some(Who::Dlss),
        2 => Some(Who::Fsr),
        _ => None,
    };
    one.filter(|&w| there(w)).unwrap_or(Who::Own)
}

fn asked() -> Choice {
    let which = ASKED.load(Relaxed);
    let who = meant(which, Who::there);
    Choice { who, part: drawn_for(which, who, ASKED_PART.load(Relaxed), crate::scale::chosen(), crate::scale::wished()) }
}

/// How much is drawn. `part`: what the player chose for one of ours. If the engine's own only stands in for one of those, it draws as much: a PC that was to
/// draw 58 in 100 of the width would draw three times the pixels otherwise. What was `chosen` for the engine's own by name counts before that.
fn drawn_for(which: u32, who: Who, part: u32, chosen: Option<u32>, own: u32) -> u32 {
    match who {
        Who::Own if matches!(which, NOTHING | 1 | 2) => chosen.unwrap_or(part),
        Who::Own => own,
        _ => part,
    }
}

/// Those of ours were looked for: one that is not there will not come in this start.
static LOOKED: AtomicBool = AtomicBool::new(false);
/// The engine's own stays, whatever is chosen: nobody looked for any of ours.
static KEPT: AtomicBool = AtomicBool::new(false);

/// For the menu: that the one chosen is not to be had. Nothing where it works, or where nothing certain is known.
pub(crate) fn status() -> String {
    if !LOOKED.load(Relaxed) {
        return String::new();
    }
    let which = ASKED.load(Relaxed);
    if GIVEN_UP.load(Relaxed) && matches!(which, NOTHING | 1) {
        let why = super::dlss::makes_none().unwrap_or_default();
        return format!("DLSS is not in use: it made no picture ({why}). A newer driver or fewer things in the card's memory may help. Another model or upscaler chosen here tries it again.");
    }
    let said = not_there(which, Who::there, lack(super::dlss::is_file_missing(), super::dlss::is_driver_old()));
    if said.is_empty()
        && (*held(&TAKEN)).is_some_and(|taken| taken.who == Who::Fsr)
        && let Some((why, by_dlss)) = super::dlss::fsr_makes_none()
    {
        return without_fsr(&why, by_dlss);
    }
    match super::dlss::makes_none().filter(|_| said.is_empty() && is_dlss()) {
        Some(why) => format!("DLSS makes no picture of this size with this model, so it is only stretched: {why}. Another model or size may work."),
        None => said,
    }
}

/// FSR is chosen and to be had, and makes no picture.
fn without_fsr(why: &str, by_dlss: bool) -> String {
    if by_dlss {
        format!("FSR does not begin with a picture of this size, so DLSS makes it: {why}.")
    } else {
        format!("FSR makes no picture now, so it is only stretched: {why}. Another size, or fewer things in the card's memory, may help.")
    }
}

fn not_there(which: u32, there: impl Fn(Who) -> bool, lack: Option<Lack>) -> String {
    let said = match which {
        NOTHING | 1 if there(Who::Dlss) => "",
        // (Nothing chosen is the best there is, and that would be DLSS.)
        NOTHING if there(Who::Fsr) && lack == Some(Lack::File) => "DLSS is not in use: its file is missing (`Get-NVIDIA-DLSS.cmd` fetches it). FSR works instead.",
        NOTHING if there(Who::Fsr) && lack == Some(Lack::Driver) => "DLSS is not in use: this graphics driver is too old for it. FSR works instead.",
        NOTHING | 1 if lack == Some(Lack::File) => "DLSS is not in use: its file is missing (`Get-NVIDIA-DLSS.cmd` fetches it). The game's own upscaler works instead.",
        NOTHING | 1 if lack == Some(Lack::Driver) => "DLSS is not in use: this graphics driver is too old for it. The game's own upscaler works instead.",
        1 if there(Who::Fsr) => "DLSS is not in use: it does not start on this card. The game's own upscaler works instead. FSR works here.",
        1 => "DLSS is not in use: it does not start on this card. The game's own upscaler works instead.",
        2 if !there(Who::Fsr) => "FSR is not in use: its library was not loaded. The game's own upscaler works instead.",
        _ => "",
    };
    said.into()
}

/// How much of the output's width is drawn if it goes as the player wishes; none: the engine's own upscaler has the say.
pub(super) fn part() -> Option<f32> {
    let wish = asked();
    (wish.who != Who::Own).then(|| f32::from_bits(wish.part))
}

/// Whether an external upscaler (DLSS or FSR) will run for the current choice, once [`install`] has probed them.
/// None before libraries have been probed.
pub(crate) fn external_wished() -> Option<bool> {
    if KEPT.load(Relaxed) {
        Some(false)
    } else if LOOKED.load(Relaxed) {
        Some(asked().who != Who::Own)
    } else {
        None
    }
}

impl std::fmt::Display for Choice {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}, the engine draws {:.3} of the output's width and height", self.who.name(), f32::from_bits(self.part))
    }
}

fn held<T>(lock: &'static Mutex<T>) -> std::sync::MutexGuard<'static, T> {
    lock.lock().unwrap_or_else(|e| e.into_inner())
}

fn taken() -> Choice {
    *held(&TAKEN).get_or_insert_with(|| {
        let first = asked();
        super::rr::made_by(first.who == Who::Dlss);
        first
    })
}

/// How much of the output's width and height the engine draws for its own upscaler, as the bits of a number.
pub(crate) fn own_part() -> u32 {
    let taken = taken();
    if taken.who == Who::Own { taken.part } else { crate::scale::wished() }
}

/// How much of the output's width and height is drawn now, whoever makes it as large as that. (All of it before the engine has asked.)
pub(crate) fn drawn_part() -> f32 {
    (*held(&TAKEN)).map_or(1.0, |taken| f32::from_bits(taken.part))
}

/// The same, but nothing before the engine has asked.
pub(super) fn taken_part() -> Option<f32> {
    (*held(&TAKEN)).map(|taken| f32::from_bits(taken.part))
}

/// Who does it now.
pub(crate) fn who() -> Who {
    taken().who
}

/// Whether that is DLSS; before the engine asks: whether it would be.
pub(crate) fn is_dlss() -> bool {
    let taken = *held(&TAKEN);
    taken.unwrap_or_else(asked).who == Who::Dlss
}

/// The engine makes its picture as large as the screen by itself. (Not before it has asked.)
pub(super) fn is_own() -> bool {
    (*held(&TAKEN)).is_some_and(|taken| taken.who == Who::Own)
}

/// The same as far as it can be told before the engine has asked. (Without the settings' lock: whoever makes them ready has it, and wants to know.)
pub(super) fn will_be_own() -> bool {
    let taken = *held(&TAKEN);
    match taken.map(|taken| taken.who) {
        Some(who) => who == Who::Own,
        None => KEPT.load(Relaxed) || LOOKED.load(Relaxed) && meant(ASKED.load(Relaxed), Who::there) == Who::Own,
    }
}

/// Which one in the place of the engine's own it has, and the size it draws in for a picture so large (none: its own, or nobody has asked yet).
pub(super) fn draws_for([width, height]: [u32; 2]) -> Option<(&'static str, [u32; 2])> {
    let Choice { who, part } = (*held(&TAKEN)).filter(|taken| taken.who != Who::Own)?;
    let (w, h) = drawn_size(width as i32, height as i32, f32::from_bits(part));
    Some((who.name(), [w as u32, h as u32]))
}

/// How long a wish stands before a reset is asked for: the card holds all the old targets until it is through with them, and somebody who goes
/// through the menu's list means the last one.
const SETTLES: Duration = Duration::from_millis(1200);
/// With so much given up for want of room the engine does not make everything anew.
const MOST_GIVEN_UP: u64 = 512 << 20;

/// Whether `wish` has stood for `stands`; `since`: what stood, and from when.
fn settled(since: &mut Option<(Choice, Instant)>, wish: Choice, now: Instant, stands: Duration) -> bool {
    match *since {
        Some((was, at)) if was == wish => now.saturating_duration_since(at) >= stands,
        _ => {
            *since = Some((wish, now));
            false
        }
    }
}

/// The byte that asks for a reset, as an address.
static REQUEST: AtomicUsize = AtomicUsize::new(0);

/// The engine's thread for drawing begins a frame. (Called by [`super::reflex`], which takes the place of the function for that.)
pub(crate) fn frame_begins() {
    static SINCE: Mutex<Option<(Choice, Instant)>> = Mutex::new(None);
    super::dlss::sweep_fsr();
    let request = REQUEST.load(Relaxed);
    let Some(taken) = *held(&TAKEN) else { return };
    let (wish, mut since) = (asked(), held(&SINCE));
    if wish == taken || request == 0 {
        *since = None;
        return;
    }
    // (Before the world is there the engine has not made all that a reset calls.)
    let stood = settled(&mut since, wish, Instant::now(), crate::settings::stands_for(SETTLES));
    // (Where the engine makes everything anew soon for another choice, this one goes with it: [`resetting`] takes what is wished then.)
    if stood && !crate::settings::others_come() && super::frames::world_drawn() && super::pictures_given_up() < MOST_GIVEN_UP {
        // SAFETY: a byte of the engine's, which its own code sets to 1 for this.
        unsafe { (request as *mut u8).write_volatile(1) };
    }
}

// The engine's functions this takes the place of.
static PICK: AtomicUsize = AtomicUsize::new(0);
static SIZE: AtomicUsize = AtomicUsize::new(0);
static RESET: AtomicUsize = AtomicUsize::new(0);
/// What the device can do, as an address of the engine's.
static ABLE: AtomicUsize = AtomicUsize::new(0);

/// Which upscaler the engine is told: 7, whose calls come to us, or its own (6). Its program for 7 is only the console's.
fn told(picked: u32, able: u8, ours: bool) -> u32 {
    match picked {
        6 if ours && able & 0x40 != 0 => 7,
        7 if !ours => 6,
        other => other,
    }
}

extern "system" fn pick() -> u32 {
    // SAFETY: the function whose place this took.
    let engine: extern "system" fn() -> u32 = unsafe { std::mem::transmute(PICK.load(Acquire)) };
    let picked = engine();
    // SAFETY: a byte of the engine's, which its function has just filled.
    let able = unsafe { (ABLE.load(Relaxed) as *const u8).read_volatile() };
    told(picked, able, who() != Who::Own)
}

/// The engine draws in multiples of 8 this way.
const GRID: i32 = 8;
/// The title's tiled lighting lists 16-pixel tiles in a byte each side: 256 tiles (4096 pixels) at most.
const MAX_LIT: i32 = 4096;

fn drawn(output: i32, part: f32) -> i32 {
    let steps = (f64::from(output) * f64::from(part) / f64::from(GRID) + 0.5).floor() as i32;
    steps.min(output / GRID).max(1) * GRID
}

fn drawn_size(of_width: i32, of_height: i32, part: f32) -> (i32, i32) {
    let longest = of_width.max(of_height).max(1);
    if longest <= MAX_LIT {
        return (drawn(of_width, part), drawn(of_height, part));
    }
    let scale = f64::from(part).min(f64::from(MAX_LIT) / f64::from(longest));
    let side = |output: i32| {
        let steps = (f64::from(output) * scale / f64::from(GRID) + 0.5).floor() as i32;
        steps.min(output / GRID).min(MAX_LIT / GRID).max(1) * GRID
    };
    (side(of_width), side(of_height))
}

/// The size that is drawn for a picture so large at this part, for the menu.
pub(crate) fn size_of_part([width, height]: [u32; 2], part: f64) -> [u32; 2] {
    let (w, h) = drawn_size(width as i32, height as i32, part as f32);
    [w as u32, h as u32]
}

/// The last percent of so large a picture that is more than the one before it: past [`MAX_LIT`] pixels a side nothing is drawn.
pub(crate) fn last_percent([width, height]: [u32; 2]) -> u32 {
    (100 * MAX_LIT as u32 / width.max(height).max(1)).min(100)
}

extern "system" fn size(fsr: usize, width: *mut i32, height: *mut i32, of_width: i32, of_height: i32) -> i32 {
    // SAFETY: the function whose place this took, called as it was.
    let engine: extern "system" fn(usize, *mut i32, *mut i32, i32, i32) -> i32 = unsafe { std::mem::transmute(SIZE.load(Acquire)) };
    let said = engine(fsr, width, height, of_width, of_height);
    let Choice { who, part } = taken();
    if who == Who::Own {
        return said;
    }
    let part = f32::from_bits(part);
    let (w, h) = drawn_size(of_width, of_height, part);
    if w < drawn(of_width, part) || h < drawn(of_height, part) {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::info!(
                "upscaler: render size for {of_width}x{of_height} is held to {w}x{h} (4096 pixels a side, the limit of the title's tiled lighting)"
            );
        });
    }
    // SAFETY: the two answers the engine's function has just written.
    unsafe {
        width.write(w);
        height.write(h);
    }
    h
}

/// The engine's reset is about to set its sizes: what is wished counts from here on.
extern "system" fn resetting() {
    let wish = asked();
    let was = held(&TAKEN).replace(wish);
    super::rr::made_by(wish.who == Who::Dlss);
    if was != Some(wish) {
        tracing::info!("upscaler: from now on {wish}");
    }
    super::reset::begins();
    // SAFETY: the function whose place this took; it takes nothing and answers nothing.
    let engine: extern "system" fn() = unsafe { std::mem::transmute(RESET.load(Acquire)) };
    engine();
}

/// Gets those of ours ready that are to be had, and has the engine ask us. `kept`: its own stays whatever is chosen, and nothing of others' is loaded.
///
/// # Safety
/// The program of this build is mapped at `base` and nothing of it runs yet.
pub unsafe fn install(base: usize, hooks: &'static Hooks, kept: bool) -> Result<(), String> {
    let mode = hooks.upscaler_mode.as_ref().ok_or("the engine: the choice of the upscaler is not in the table for this build")?;
    KEPT.store(kept, Relaxed);
    if !kept && let Some(card) = super::card::get() {
        // (On a PC with a card of each maker NVIDIA's library is there, and would be handed the other one's device.)
        if super::card::is_amds() && !crate::panels::on_wine() {
            tracing::info!("DLSS: not looked for, the card is not NVIDIA's");
        } else {
            super::dlss::install(&card.device);
        }
        super::fsr::install(&card.device);
        super::xess::install(&card.device);
        LOOKED.store(true, Relaxed);
    }
    super::generate::camera_is(base, hooks);
    ABLE.store(base + mode.caps, Relaxed);
    for (f, ours, original, what) in [
        (&mode.render_size, size as *const () as usize, &SIZE, "the size drawn for an upscaler"),
        (&mode.pick, pick as *const () as usize, &PICK, "the choice of the upscaler"),
    ] {
        // SAFETY: by contract; the bytes are compared.
        unsafe { xiaohu_native_loader::detour(base + f.rva, f.entry, f.rip_relative, ours, original) }.map_err(|e| format!("the engine: {what} at +{:#x}: {e}", f.rva))?;
    }
    tracing::info!("upscaler: {}", asked());
    // (Not without rays: it makes no picture then, and the engine would keep a ray for each pixel for nothing until the game ends.)
    let with_rays = asked().who == Who::Dlss && super::rr::on();
    super::rr::begins(with_rays);
    if with_rays {
        // SAFETY: by contract.
        unsafe { super::rr::filters_off(base) };
    }
    // (Without this a choice counts at the next start.)
    // SAFETY: by contract; the bytes are compared.
    match unsafe { xiaohu_native_loader::detour(base + mode.reset_sizes.rva, mode.reset_sizes.entry, mode.reset_sizes.rip_relative, resetting as *const () as usize, &RESET) } {
        Ok(_) => REQUEST.store(base + mode.reset_request, Relaxed),
        Err(e) => tracing::warn!("upscaler: a change counts at the next start only: the engine's reset at +{:#x}: {e}", mode.reset_sizes.rva),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_are_in_steps_of_eight_and_never_more_than_the_output() {
        assert_eq!((drawn(2560, 1.0), drawn(1440, 1.0)), (2560, 1440));
        assert_eq!((drawn(2560, 2.0 / 3.0), drawn(1440, 2.0 / 3.0)), (1704, 960));
        assert_eq!((drawn(1080, 1.0), drawn(4, 0.5)), (1080, 8));
        // Outputs past 4096 pixels stay within the 256-tile lighting grid uniformly; <= 4096 stays untouched.
        assert_eq!(drawn_size(5120, 1440, 1.0), (4096, 1152));
        assert_eq!(drawn_size(5120, 2160, 1.0), (4096, 1728));
        assert_eq!(drawn_size(5120, 1440, 2.0 / 3.0), (drawn(5120, 2.0 / 3.0), drawn(1440, 2.0 / 3.0)));
        assert_eq!(drawn_size(3840, 2160, 1.0), (3840, 2160));
        assert_eq!(drawn_size(2560, 1440, 1.0), (2560, 1440));
        assert_eq!(drawn_size(1920, 1080, 1.0), (1920, 1080));
    }

    /// Every percent of the menu's bar is a size the engine takes: in steps of 8, never more than the picture or the lighting has, and none smaller than the
    /// percent before it.
    #[test]
    fn every_percent_is_a_size_the_engine_takes() {
        for output in [[1280, 720], [1920, 1080], [1920, 1200], [2560, 1440], [3440, 1440], [3840, 2160], [5120, 1440], [5120, 2160]] {
            let mut before = [0, 0];
            for n in 33..=100 {
                let size = size_of_part(output, f64::from(n) / 100.0);
                for side in 0..2 {
                    assert_eq!(size[side] % GRID as u32, 0, "{output:?} at {n}: {size:?}");
                    assert!(size[side] <= output[side].min(MAX_LIT as u32) && size[side] >= before[side], "{output:?} at {n}: {size:?}");
                }
                before = size;
            }
        }
        assert_eq!([[2560, 1440], [3840, 2160], [5120, 1440], [7680, 2160]].map(last_percent), [100, 100, 80, 53]);
        assert_eq!((size_of_part([2560, 1440], 0.71), size_of_part([2560, 1440], 2.0 / 3.0)), ([1816, 1024], [1704, 960]));
    }

    #[test]
    fn the_menu_says_when_the_one_chosen_is_not_to_be_had() {
        let says = |which, has: &[Who], file: bool| not_there(which, |who| has.contains(&who), lack(file, false));
        let both = [Who::Dlss, Who::Fsr];
        for which in [NOTHING, 0, 1, 2, 3] {
            assert_eq!(says(which, &both, false), "", "{which}");
        }
        assert!(says(1, &[Who::Fsr], false).contains("FSR works here"));
        assert!(!says(1, &[], false).contains("FSR"));
        assert!(says(1, &[Who::Fsr], true).contains("Get-NVIDIA-DLSS"));
        assert!(says(2, &[Who::Dlss], false).starts_with("FSR is not in use"));
        // Nothing chosen is the best there is: a card that could have DLSS is told what it lacks.
        assert!(says(NOTHING, &[], true).contains("Get-NVIDIA-DLSS") && says(NOTHING, &[], true).contains("own upscaler"));
        assert!(says(NOTHING, &[Who::Fsr], true).contains("Get-NVIDIA-DLSS") && says(NOTHING, &[Who::Fsr], true).ends_with("FSR works instead."));
        for which in [NOTHING, 1] {
            assert!(not_there(which, |_| false, lack(false, true)).contains("driver is too old"), "{which}");
        }
        assert_eq!((says(0, &[], true), says(2, &[Who::Fsr], true)), (String::new(), String::new()));
        // Nothing chosen on a card that has none, or off, asks for none of them.
        assert_eq!((says(NOTHING, &[], false), says(0, &[], false)), (String::new(), String::new()));
    }

    #[test]
    fn the_menu_says_who_makes_the_picture_where_fsr_does_not() {
        let [stretched, by_dlss] = [false, true].map(|by_dlss| without_fsr("no room", by_dlss));
        assert!(stretched.contains("only stretched: no room") && !stretched.contains("DLSS"), "{stretched}");
        assert!(by_dlss.contains("DLSS makes it: no room") && !by_dlss.contains("stretched"), "{by_dlss}");
    }

    #[test]
    fn a_program_of_the_consoles_is_never_chosen() {
        assert_eq!([7, 6, 2].map(|picked| told(picked, 0x40, false)), [6, 6, 2]);
        assert_eq!([7, 6, 2].map(|picked| told(picked, 0x40, true)), [7, 7, 2]);
        assert_eq!(told(6, 0, true), 6);
    }

    #[test]
    fn one_that_is_not_to_be_had_leaves_the_engine_s_own() {
        let all = [NOTHING, 0, 1, 2, 3];
        assert_eq!(all.map(|n| meant(n, |_| true)), [Who::Dlss, Who::Own, Who::Dlss, Who::Fsr, Who::Own]);
        assert_eq!(all.map(|n| meant(n, |w| w == Who::Fsr)), [Who::Fsr, Who::Own, Who::Own, Who::Fsr, Who::Own]);
        assert_eq!(all.map(|n| meant(n, |_| false)), [Who::Own; 5]);
    }

    /// Without its file DLSS leaves the engine's own upscaler, and the size drawn stays the one that was chosen.
    #[test]
    fn the_engine_s_own_draws_as_much_as_the_one_it_stands_in_for() {
        let [balanced, own, scaling] = [0.58f32, 1.0, 0.75].map(f32::to_bits);
        for which in [NOTHING, 1, 2] {
            assert_eq!(drawn_for(which, Who::Own, balanced, None, own), balanced, "{which}");
            assert_eq!(drawn_for(which, Who::Own, balanced, Some(scaling), scaling), scaling, "{which}: chosen for the engine's own by name");
            assert_eq!(drawn_for(which, Who::Dlss, balanced, Some(scaling), scaling), balanced, "{which}");
        }
        // The engine's own by choice.
        assert_eq!(drawn_for(0, Who::Own, balanced, None, own), own);
    }

    #[test]
    fn a_wish_has_to_stand_for_a_while() {
        let [one, other] = [1.0f32, 0.5].map(|part| Choice { who: Who::Dlss, part: part.to_bits() });
        let (mut since, start) = (None, Instant::now());
        let at = |ms| start + Duration::from_millis(ms);
        let steps = [(one, 0), (one, 1199), (other, 1200), (other, 2300), (other, 2400), (one, 2500)];
        assert_eq!(steps.map(|(wish, ms)| settled(&mut since, wish, at(ms), SETTLES)), [false, false, false, false, true, false]);
    }
}
