//! Generated pictures between the engine's frames: how many are wanted and by whom, what of a frame they are made of, and when each is shown.
//!
//! A generator needs three things of each frame: its depth and how its points moved, which the engine names when it has its picture made as large as
//! the screen and may write again before that is shown, so they are copied there ([`copied`]); its camera, read at the same place ([`camera`]); and
//! the picture itself, at the present (`screen_generated.rs`). The engine records the next frame while this one is still to be shown: what was
//! gathered waits until the list it belongs to goes to the card ([`ran`]), which the thread that shows frames does. From Xiaohu Native's `dlssfg.rs`
//! (GPL-3.0-or-later). There are four generators: NVIDIA's, by way of us ([`super::dlssg`]) or of Streamline ([`super::streamline`]), AMD's
//! ([`super::fsr::generated`]), Intel's ([`super::xess`]) and our own, which needs nobody's library ([`super::mvfg`]). All but Intel's and Streamline's take what is gathered here, whoever made the engine's picture as large as the screen, as long as that was
//! one of ours and not the engine's own.
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::*};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use xiaohu_native_game::hooks::{Hooks, Viewports};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use super::textures::Tex;
use crate::d3d::err;

/// The most there are to each of the engine's frames (6x, the most NVIDIA's library makes on any card; what it says of this one counts).
pub(super) const MOST: u32 = 5;

fn held<T>(lock: &'static Mutex<T>) -> MutexGuard<'static, T> {
    lock.lock().unwrap_or_else(|e| e.into_inner())
}

// ---- What is wanted -----------------------------------------------------------------------------------------------------------------------

/// Who makes the pictures.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Generator {
    Dlss,
    Fsr,
    Xess,
    /// Our own.
    Mvfg,
}

impl Generator {
    /// Its place among those that are here.
    fn place(self) -> usize {
        match self {
            Generator::Dlss => 0,
            Generator::Fsr => 1,
            Generator::Xess => 2,
            Generator::Mvfg => 3,
        }
    }
}

impl Generator {
    fn name(self) -> &'static str {
        match self {
            Generator::Dlss => "DLSS",
            Generator::Fsr => "FSR",
            Generator::Xess => "XeSS",
            Generator::Mvfg => "MVFG",
        }
    }
}

impl std::fmt::Display for Generator {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

static ASKED: AtomicU32 = AtomicU32::new(0);
/// As the settings have it: 1 DLSS, 2 FSR, 3 our own, 5 XeSS, else the card's own maker's or whoever can ([`chosen`]).
static WHO: AtomicU32 = AtomicU32::new(0);
/// How many each makes at the most on this card, or why none.
static OFFERED: [OnceLock<Result<u32, String>>; 4] = [const { OnceLock::new() }; 4];
static GAVE_UP: [OnceLock<String>; 4] = [const { OnceLock::new() }; 4];
/// Why there is none by one that was never heard of.
const UNHEARD: [&str; 4] =
    [
        "DLSS is not to be had here",
        "AMD's library is not to be had here (`Get-AMD-FSR.cmd` fetches it)",
        super::xess::MISSING_FILES,
        "",
    ];
/// The library refuses pictures like the ones there are now.
static REFUSED: AtomicBool = AtomicBool::new(false);

/// So many pictures to each of the engine's frames from its next present on (0: none).
pub fn ask(count: u32) {
    ASKED.store(count.min(MOST), Relaxed);
}

/// Whether the player wants any.
fn is_asked() -> bool {
    ASKED.load(Relaxed) > 0
}

/// Whether frame generation is currently asked for (1+ generated frames per real frame).
pub(super) fn is_on() -> bool {
    is_asked()
}

/// Whether FSR is the currently selected frame generator and enabled.
pub(super) fn fsr_on() -> bool {
    is_asked() && stands().1 == Generator::Fsr
}

/// Whether there are any, or would be but for the card's memory ([`super::guard`]). (Also while they rest for a cutscene.)
pub(super) fn is_made() -> bool {
    is_asked() && (stands_with_room().2.is_ok() || super::streamline::live() && !super::upscaler::is_own())
}

pub fn ask_generator(who: Option<u32>) {
    WHO.store(who.unwrap_or(0), Relaxed);
}

/// How many each of these makes to a frame at the most, for [`chosen`]; none: it does not here.
#[derive(Clone, Copy, Debug, Default)]
struct Can {
    dlss: Option<u32>,
    fsr: Option<u32>,
    xess: Option<u32>,
    /// Our own: on every card, until it is given up.
    mvfg: bool,
    /// The card is AMD's, whose own way FSR is.
    amds: bool,
}

impl Can {
    fn of(answers: &[Result<u32, String>; 4]) -> Can {
        let [dlss, fsr, xess, mvfg] = answers.each_ref().map(|a| a.as_ref().ok().copied());
        let known = OFFERED.iter().any(|o| o.get().is_some());
        // (Before that whoever is named may be there: Streamline, which is loaded before anybody is asked, is not to come in his place.)
        let [fsr, xess] = [fsr, xess].map(|most| if known { most } else { Some(MOST) });
        let xess = if super::present_hook::avoid_proxy_fg() { None } else { xess };
        let dlss = match () {
            () if GAVE_UP[0].get().is_some() => None,
            // (It says what it makes here once it has begun, and need not make what the library alone does.)
            () if super::streamline::has_reflex() => Some(super::streamline::most().unwrap_or(MOST)),
            // (Before anybody knows, nobody takes its place.)
            () if !known => Some(MOST),
            () => dlss,
        };
        Can { dlss, fsr, xess, mvfg: mvfg.is_some(), amds: super::card::is_amds() }
    }
}

/// Whether another makes them where the one that is meant makes none. (`XIAOHU_NATIVE_FG_BY_COUNT=0`: whoever is named does, whether or not he can, and if nobody is,
/// DLSS where it makes any, else FSR.)
fn by_count() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        const NAME: &str = "XIAOHU_NATIVE_FG_BY_COUNT";
        std::env::var_os(NAME).is_none() || xiaohu_native_core::switch::on(NAME)
    })
}

/// Who makes `count` pictures to a frame: whom the settings' number names, if he makes any here. Else the way of the card's own maker, DLSS or on a Radeon
/// AMD's, also where it makes fewer. A card that gets none that way has 2x of AMD's if its library is there, and else our own. (Intel's only by name.)
/// (Our own does not take over from one that makes fewer than are asked for: things that rush past close by may still break up in its pictures.)
fn chosen(count: u32, who: u32, can: Can, by_count: bool) -> Generator {
    let named = match who {
        1 => Some((Generator::Dlss, can.dlss.is_some())),
        2 => Some((Generator::Fsr, can.fsr.is_some())),
        3 => Some((Generator::Mvfg, can.mvfg)),
        5 => Some((Generator::Xess, can.xess.is_some())),
        _ => None,
    };
    match named {
        Some((who, makes)) if makes || !by_count => who,
        _ if !by_count => if can.dlss.is_none() && can.fsr.is_some() { Generator::Fsr } else { Generator::Dlss },
        _ if can.dlss.is_some() => Generator::Dlss,
        _ if can.fsr.is_some() && (can.amds || count <= 1 || !can.mvfg) => Generator::Fsr,
        _ => Generator::Mvfg,
    }
}

/// Why `who` makes them and not the one that was named, or where nobody was, not the card's own maker. None: it is that one.
fn because(count: u32, number: u32, who: Generator, can: Can, answers: &[Result<u32, String>; 4]) -> Option<String> {
    let (first, most) = match number {
        2 => (Generator::Fsr, can.fsr),
        3 => (Generator::Mvfg, can.mvfg.then_some(MOST)),
        5 => (Generator::Xess, can.xess),
        1 => (Generator::Dlss, can.dlss),
        _ if can.amds => (Generator::Fsr, can.fsr),
        _ => (Generator::Dlss, can.dlss),
    };
    if count == 0 || first == who {
        return None;
    }
    Some(match (most, &answers[first.place()]) {
        (Some(most), _) => format!("{first} makes {}x at the most here", most + 1),
        (None, Err(why)) if why.starts_with(first.name()) => why.clone(),
        (None, Err(why)) => format!("{first}: {why}"),
        (None, Ok(_)) => format!("{first} makes none here"),
    })
}

/// The same for who makes them now, for the menu and the log.
pub(super) fn reason() -> Option<String> {
    let (count, number, answers) = (ASKED.load(Relaxed), WHO.load(Relaxed), answers());
    let can = Can::of(&answers);
    because(count, number, chosen(count, number, can, by_count()), can, &answers)
}

/// How many each makes at the most, or why none.
fn answers() -> [Result<u32, String>; 4] {
    std::array::from_fn(|i| match GAVE_UP[i].get() {
        Some(why) => Err(why.clone()),
        // (It needs no library, and no card that has one.)
        None if i == Generator::Mvfg.place() => Ok(MOST),
        None if i == Generator::Xess.place() && super::present_hook::avoid_proxy_fg() => {
            Err("another library hooks Present or CreateSwapChain; frame generation uses Xiaohu Native's own path".into())
        }
        None => {
            let offered = OFFERED[i].get().cloned().unwrap_or_else(|| Err(UNHEARD[i].into()));
            match i {
                2 => offered.map(|most| most.min(super::xess::most())),
                _ => offered,
            }
        }
    })
}

/// What its library says of this card.
pub(super) fn offered(who: Generator, most: Result<u32, String>) {
    match &most {
        // (Streamline asks its own, and may be told another number.)
        Ok(most) if who == Generator::Dlss && super::streamline::has_reflex() => {
            tracing::info!("frame generation: {who} without Streamline makes up to {most} to a frame here; Streamline says how many it makes once it begins");
        }
        // (Intel's says it of this card only once its swap chain is there: `xess::most`. The number here is what any card may get.)
        Ok(_) if who == Generator::Xess => tracing::info!("frame generation: {who} is there; it says how many it makes to a frame here once it begins"),
        Ok(most) => tracing::info!("frame generation: {who} makes up to {most} to a frame here"),
        Err(why) => tracing::info!("frame generation: none by {who} here: {why}"),
    }
    let _ = OFFERED[who.place()].set(most);
}

/// Whether XeSS frame generation is available on this card (Shader Model 6.4+ and files present),
/// or a plain-words explanation why it is not offered.
pub(crate) fn xess_offered() -> Result<(), String> {
    match answers()[Generator::Xess.place()].as_ref() {
        Ok(_) => Ok(()),
        Err(why) => Err(why.clone()),
    }
}

/// It failed too often. (Another goes on where one can: [`chosen`].)
pub(super) fn give_up(who: Generator, why: String) {
    tracing::warn!("frame generation: {who}'s is given up until the next start: {why}");
    let _ = GAVE_UP[who.place()].set(why);
}

/// After Windows or the driver had no memory for generated pictures: none are made for a while, and then it is tried again. (A card is full for a time.
/// Whoever makes them is not given up for that, or there would be none until the next start.)
struct Short {
    until: Option<Instant>,
    times: u32,
}

impl Short {
    const fn new() -> Short {
        Short { until: None, times: 0 }
    }

    /// Something failed at `now`. If it was for want of memory: how long none are made. Two seconds, twice as long each time (each try may be a long frame: the
    /// driver takes up to a third of a second to make DLSS's), five minutes at the most; from the beginning again once it went well for a minute.
    fn one(&mut self, why: &str, now: Instant) -> Option<Duration> {
        if !is_for_memory(why) {
            return None;
        }
        if self.until.is_some_and(|until| now.saturating_duration_since(until) >= Duration::from_secs(60)) {
            self.times = 0;
        }
        let rest = Duration::from_secs((2u64 << self.times.min(8)).min(300));
        (self.until, self.times) = (Some(now + rest), self.times + 1);
        Some(rest)
    }

    fn rests(&self, now: Instant) -> bool {
        self.until.is_some_and(|until| now < until)
    }

    /// It is tried at the next frame.
    fn ends(&mut self, now: Instant) {
        self.until = self.until.map(|until| until.min(now));
    }
}

/// Whether `why` is a want of memory.
pub(super) fn is_for_memory(why: &str) -> bool {
    says_no_memory(why, super::card::short())
}

/// Windows' word for it, or that of NVIDIA's library (`NVSDK_NGX_Result_FAIL_OutOfGPUMemory`). Both libraries also have one for whatever Direct3D refused them
/// (`FAIL_PlatformError`; `FFX_API_RETURN_ERROR_RUNTIME_ERROR`, AMD's only one for a texture that was not to be had): where the card is `short` of memory, that is why.
fn says_no_memory(why: &str, short: bool) -> bool {
    const ALWAYS: [&str; 2] = ["0x8007000E", "0xbad0000d"];
    ALWAYS.iter().any(|word| why.contains(word)) || short && (why.contains("(0xbad00002)") || why.starts_with("FSR refuses") && why.ends_with(" (3)"))
}

static SHORT: Mutex<Short> = Mutex::new(Short::new());
/// There was such a failure in this start: before that nobody asks for the lock.
static WAS_SHORT: AtomicBool = AtomicBool::new(false);

/// Whether what failed for `why` failed for want of memory: then none are made for a while ([`waits_for_memory`]), and nobody is to be given up for it.
pub(super) fn no_memory(why: &str) -> bool {
    let Some(rest) = held(&SHORT).one(why, Instant::now()) else { return false };
    WAS_SHORT.store(true, Release);
    // (What is only kept for later goes.)
    super::promise::refused();
    tracing::warn!("frame generation: no memory for its pictures: none are made for {} s, then it is tried again: {why}", rest.as_secs());
    true
}

/// Whether none are made for now because there was no memory for them.
pub(super) fn waits_for_memory() -> bool {
    WAS_SHORT.load(Acquire) && held(&SHORT).rests(Instant::now())
}

/// The player asked for them anew, or everything is made in another size: that may have made room.
pub(super) fn tries_again() {
    if WAS_SHORT.load(Acquire) {
        held(&SHORT).ends(Instant::now());
    }
}

/// Whether the library refuses to begin with pictures like the ones there are now.
pub(super) fn refused(is: bool) {
    REFUSED.store(is, Relaxed);
}

/// None are made while a cutscene plays, if the player wants that.
static NOT_IN_CUTSCENES: AtomicBool = AtomicBool::new(false);

pub(crate) fn rest_in_cutscenes(on: bool) {
    if NOT_IN_CUTSCENES.swap(on, Relaxed) != on {
        tracing::info!("frame generation: {} while a cutscene plays", if on { "rests" } else { "goes on" });
    }
}

/// Keeps frame generation running even when the card's memory is full (F1 choice, off by default).
pub(crate) fn keep_when_full(on: bool) {
    super::guard::keep_generated(on);
}

#[cfg(test)]
pub(crate) fn is_kept_when_full() -> bool {
    super::guard::keeps_generated()
}

/// Reserves card memory for frame generation from the start (F1 choice, off by default).
pub(crate) fn keep_room(on: bool) {
    super::guard::keep_room(on);
}

#[cfg(test)]
pub(crate) fn keeps_room() -> bool {
    super::guard::keeps_room()
}

/// Notes a confirmed player choice of `frame_generation` in F1 (`0`: off, `> 0`: 2x..6x).
pub(crate) fn player_chose(count: u32) {
    if count > 0 {
        tries_again();
    }
    super::guard::player_chose_fg(count);
}

/// Whether frame generation is asked for but currently resting because the card's memory is full.
pub(crate) fn is_resting_for_memory() -> bool {
    is_asked() && super::guard::stands_aside()
}

#[cfg(test)]
thread_local! {
    /// What [`lacks_memory`] says on this thread (tests).
    pub(super) static TEST_LACKS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether it is asked for and makes none now for want of memory: the card is full, or there was none for its pictures.
pub(super) fn lacks_memory() -> bool {
    #[cfg(test)]
    if TEST_LACKS.get() {
        return true;
    }
    is_resting_for_memory() || is_asked() && waits_for_memory()
}

/// What it does now, for the menu.
pub(crate) fn status() -> String {
    if is_resting_for_memory() || is_asked() && waits_for_memory() {
        return super::guard::rest_message();
    }
    // (Without an upscaler it waits for good, and why is said below.)
    if asked_of_streamline() > 0
        && !super::upscaler::is_own()
        && let Some(does) = super::streamline::does()
    {
        // (It may stand in for one that was named and is not there.)
        return match reason() {
            Some(why) => format!("{does} ({why})"),
            None => does,
        };
    }
    let (stands, refused) = (stands(), REFUSED.load(Relaxed));
    let aside = if stands.1 == Generator::Dlss && missing(&stands, refused) { super::streamline::stood_aside() } else { None };
    let said = told(&stands, refused);
    let said = match reason().filter(|_| matches!(stands.2, Ok(1..)) && !refused) {
        Some(why) => format!("{said} ({why})"),
        None => said,
    };
    with_aside(said, aside)
}

/// `aside`: why Streamline is not there. What Xiaohu Native's own way says of the card is not all there is to know then.
fn with_aside(said: String, aside: Option<String>) -> String {
    match aside {
        Some(why) => format!("{said}. Streamline is not used in this start: {why}"),
        None => said,
    }
}

/// The player asks for pictures and gets none ([`status`] says why).
pub(crate) fn is_missing() -> bool {
    if is_resting_for_memory() || is_asked() && waits_for_memory() {
        return true;
    }
    // (What Streamline waits for passes.)
    let by_streamline = asked_of_streamline() > 0 && !super::upscaler::is_own() && super::streamline::live();
    !by_streamline && missing(&stands(), REFUSED.load(Relaxed))
}

fn missing((asked, _, wanted): &(u32, Generator, Result<u32, String>), refused: bool) -> bool {
    *asked > 0 && wanted.as_ref().map_or(true, |&made| made > 0 && refused)
}

fn told((asked, who, wanted): &(u32, Generator, Result<u32, String>), refused: bool) -> String {
    match wanted {
        _ if *asked == 0 => "Frame generation is off".into(),
        Err(why) => format!("No frame generation: {why}"),
        Ok(0) => "Frame generation rests while a cutscene plays".into(),
        Ok(_) if refused => format!("No frame generation: {who} refuses pictures of this size (the log says how)"),
        // (An RTX 40 has 2x of DLSS's, and every card 2x of FSR's.)
        Ok(made) if made < asked && matches!(who, Generator::Dlss | Generator::Fsr) => {
            format!("Frame generation: {}x by {who}, the most it makes here. With MVFG as the frame generator this card makes {}x", made + 1, asked + 1)
        }
        Ok(made) if made < asked => format!("Frame generation: {}x by {who}, the most it makes here", made + 1),
        Ok(made) => format!("Frame generation: {}x by {who}", made + 1),
    }
}

/// How many the player asks for, who is to make them, and how many are made to each frame, or why none.
pub(super) fn stands() -> (u32, Generator, Result<u32, String>) {
    match stands_with_room() {
        (count, who, Ok(1..)) if super::present_hook::stays_out() => (count, who, Err(super::present_hook::WHY_OUT.into())),
        (count, who, Ok(1..)) if super::guard::stands_aside() => (count, who, Err(super::guard::WHY.into())),
        stands => stands,
    }
}

/// The same if the card had memory for them.
fn stands_with_room() -> (u32, Generator, Result<u32, String>) {
    let (count, number, answers) = (ASKED.load(Relaxed), WHO.load(Relaxed), answers());
    let streamline = super::streamline::live();
    let who = chosen(count, number, Can::of(&answers), by_count());
    let wanted = match allowed(count, who, number, &answers) {
        // (The window is Streamline's until its next frame: [`another_chosen`].)
        Ok(1..) if streamline && who != Generator::Dlss => Err(format!("{who}'s begins with the next frame")),
        Ok(1..) if super::upscaler::is_own() => Err(OWN.into()),
        Ok(1..) if NOT_IN_CUTSCENES.load(Relaxed) && crate::script_watch::cutscene_plays() => Ok(0),
        wanted => wanted,
    };
    (count, who, wanted)
}

/// Who else than DLSS is to make pictures and can: Streamline, which has the window for DLSS's, goes then.
pub(super) fn another_chosen() -> Option<Generator> {
    let answers = answers();
    another(ASKED.load(Relaxed), WHO.load(Relaxed), Can::of(&answers), &answers, by_count())
}

fn another(count: u32, number: u32, can: Can, answers: &[Result<u32, String>; 4], by_count: bool) -> Option<Generator> {
    let who = chosen(count, number, can, by_count);
    (count > 0 && who != Generator::Dlss && answers[who.place()].is_ok()).then_some(who)
}

/// Why there is none while the engine makes its picture as large as the screen itself.
const OWN: &str = "it needs DLSS or FSR as the upscaler: the game's own does not say what is needed of a frame";

/// How many are made to each frame, or why none.
pub(super) fn wanted() -> Result<u32, String> {
    stands().2
}

/// So many are made to each frame by now, whoever makes them.
pub(super) fn to_a_frame() -> u32 {
    match () {
        () if super::streamline::live() => super::streamline::generated(),
        () if waits_for_memory() => 0,
        () => wanted().unwrap_or(0),
    }
}

/// Who makes pictures now, for the figures; none: nobody does.
pub(crate) fn by() -> Option<&'static str> {
    if super::streamline::live() {
        return (super::streamline::generated() > 0).then_some("Streamline");
    }
    let (_, who, wanted) = stands();
    (matches!(wanted, Ok(1..)) && !waits_for_memory()).then(|| who.name())
}

/// How many pictures there are to be to each frame, the engine's own with them, as frame generation is asked for: for a limit that goes by it. A menu,
/// a load, a cutscene or pictures the library refuses change nothing here. (Before anybody knows what this card makes, what was asked for counts.)
pub(crate) fn times_to_be() -> u32 {
    let (asked, number, answers) = (ASKED.load(Relaxed), WHO.load(Relaxed), answers());
    // (This is asked for the first time before the engine has asked for an upscaler.)
    // (Nor are there any in this run where a mod keeps the window's queue: half the screen's rate was the limit then, with nothing in between.)
    if asked == 0 || super::upscaler::will_be_own() || super::present_hook::stays_out() {
        return 1;
    }
    let live = super::streamline::live();
    let who = chosen(asked, number, Can::of(&answers), by_count());
    let known = OFFERED.iter().any(|o| o.get().is_some());
    1 + match () {
        () if live && who == Generator::Dlss => super::streamline::most().map_or(asked, |most| asked.min(most)),
        () if !known => asked,
        () => allowed(asked, who, number, &answers).unwrap_or(0),
    }
}

/// Whether DLSS makes the pictures, or would if any were asked for: the menu has numbers for its memory alone (`panels/f1/card_line.rs`). Never on a card that
/// is not known to make them.
pub(crate) fn is_dlss_to_be() -> bool {
    use super::arch::{DlssTier, dlss_tier};
    let (asked, number) = (ASKED.load(Relaxed), WHO.load(Relaxed));
    matches!(dlss_tier(), DlssTier::Ada | DlssTier::Blackwell)
        && !super::present_hook::stays_out()
        && chosen(asked.max(1), number, Can::of(&answers()), by_count()) == Generator::Dlss
}

/// Who is planned to generate frames, how many to each engine frame (`1` = 2x), and whether Streamline owns the swap chain.
pub(super) fn planned() -> Option<(Generator, u32, bool)> {
    let (asked, number, answers) = (ASKED.load(Relaxed), WHO.load(Relaxed), answers());
    if asked == 0 || super::upscaler::will_be_own() || super::present_hook::stays_out() {
        return None;
    }
    let sl = super::streamline::live() || super::streamline::has_reflex();
    let who = chosen(asked, number, Can::of(&answers), by_count());
    let known = OFFERED.iter().any(|o| o.get().is_some());
    let each = match () {
        () if sl && who == Generator::Dlss => super::streamline::most().map_or(asked, |most| asked.min(most)),
        () if !known => asked,
        () => allowed(asked, who, number, &answers).unwrap_or(0),
    };
    (each > 0).then_some((who, each, sl && who == Generator::Dlss))
}

/// How many Streamline is to make to each frame, where it is the one who does ([`super::streamline`]).
pub(super) fn asked_of_streamline() -> u32 {
    let count = ASKED.load(Relaxed);
    let rests = count > 0 && NOT_IN_CUTSCENES.load(Relaxed) && crate::script_watch::cutscene_plays();
    let who = chosen(count, WHO.load(Relaxed), Can::of(&answers()), by_count());
    // (Without memory it is to let go of what it has too, as on a full card: only rested, it keeps that.)
    if who != Generator::Dlss || rests || super::guard::stands_aside() || waits_for_memory() || GAVE_UP[0].get().is_some() { 0 } else { count }
}

/// `number`: whom the settings name.
fn allowed(count: u32, who: Generator, number: u32, answers: &[Result<u32, String>; 4]) -> Result<u32, String> {
    if count == 0 {
        return Ok(0);
    }
    match (&answers[who.place()], answers) {
        (Ok(most), _) => Ok(count.min(*most)),
        // (Nobody was named, and neither can. What became of our own is said by its own reason.)
        (_, [Err(dlss), Err(fsr), ..]) if who != Generator::Mvfg && !matches!(number, 1 | 2 | 3 | 5) => Err(format!("DLSS: {dlss}; FSR: {fsr}")),
        (Err(why), _) => Err(format!("{who}: {why}")),
    }
}

// ---- The camera ---------------------------------------------------------------------------------------------------------------------------

/// The engine's camera: its matrix (rows right, up, back and place), how near and far it sees, the angle from top to bottom in degrees, and width by
/// height.
#[derive(Clone, Copy, Debug)]
pub(super) struct Camera {
    pub(super) matrix: [[f32; 4]; 4],
    near: f32,
    far: f32,
    pub(super) degrees: f32,
    aspect: f32,
}

static VIEWPORTS: OnceLock<(Viewports, usize)> = OnceLock::new();

/// Where the camera is found in this build, whose program is at `base`.
pub(super) fn camera_is(base: usize, hooks: &Hooks) {
    if let Some(viewports) = hooks.viewports {
        let _ = VIEWPORTS.set((viewports, base));
    }
}

/// The camera of the frame this thread of the engine's records: the one its upscaler's description is made of, picked as the engine picks it.
pub(super) fn camera() -> Option<Camera> {
    let (v, base) = VIEWPORTS.get()?;
    let block = crate::engine::thread_block();
    if block == 0 {
        return None;
    }
    // SAFETY: a thread of the engine's with its block; globals of the program, and a record within their table.
    unsafe {
        let flags = ((block + v.thread_flags) as *const u32).read_unaligned();
        let index = ((base + v.index[usize::from(flags & v.thread_mask != 0)]) as *const i32).read_volatile();
        if !(0..16).contains(&index) {
            return None;
        }
        let record = base + v.table + index as usize * v.record;
        let matrix = ((record + v.camera) as *const [[f32; 4]; 4]).read_volatile();
        let [near, far, degrees, aspect] = ((record + v.perspective) as *const [f32; 4]).read_volatile();
        Some(Camera { matrix, near, far, degrees, aspect })
    }
}

pub(super) type M4 = [[f64; 4]; 4];

fn mul(a: &M4, b: &M4) -> M4 {
    std::array::from_fn(|i| std::array::from_fn(|j| (0..4).map(|k| a[i][k] * b[k][j]).sum()))
}

pub(super) fn single(m: &M4) -> [[f32; 4]; 4] {
    m.map(|row| row.map(|v| v as f32))
}

/// A camera as generators want it. Vectors are rows, and a matrix stands to their right.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct View {
    pub(super) to_world: M4,
    pub(super) from_world: M4,
    /// To where it is on the screen (without the picture's movement by parts of a pixel), and back.
    pub(super) to_clip: M4,
    pub(super) from_clip: M4,
    pub(super) near: f32,
    pub(super) far: f32,
    /// Radians.
    pub(super) fov: f32,
    pub(super) aspect: f32,
}

impl View {
    /// None: that is not the camera the upscaler's description (`planes`, `fov` in radians) was made of.
    fn of(camera: &Camera, planes: [f32; 2], fov: f32, inverted: bool) -> Option<View> {
        let [right, up, back, at] = camera.matrix.map(|row| [0, 1, 2].map(|i| f64::from(row[i])));
        let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let unit = |a| (dot(a, a) - 1.0).abs() < 0.02;
        let square = |a, b| dot(a, b).abs() < 0.02;
        let axes = unit(right) && unit(up) && unit(back) && square(right, up) && square(up, back) && square(back, right);
        if !axes || !at.iter().all(|v| v.is_finite()) {
            return None;
        }
        let ordered = |a: f32, b: f32| (f64::from(a.min(b)), f64::from(a.max(b)));
        let ((near, far), (least, most)) = (ordered(camera.near, camera.far), ordered(planes[0], planes[1]));
        let (angle, aspect) = (f64::from(camera.degrees).to_radians(), f64::from(camera.aspect));
        let sane = near > 0.0 && far > near && far.is_finite() && angle > 0.01 && angle < 3.1 && aspect > 0.1 && aspect < 10.0;
        let close = |a: f64, b: f64| (a - b).abs() <= 1e-3 * a.abs().max(b.abs());
        if !(sane && close(near, least) && close(far, most) && close(angle, f64::from(fov))) {
            return None;
        }
        let row = |a: [f64; 3], w| [a[0], a[1], a[2], w];
        let to_world = [row(right, 0.0), row(up, 0.0), row(back, 0.0), row(at, 1.0)];
        let column = |i: usize| [right[i], up[i], back[i], 0.0];
        let from_world = [column(0), column(1), column(2), [-dot(at, right), -dot(at, up), -dot(at, back), 1.0]];
        // It looks down its third axis the other way.
        let (sx, sy) = (1.0 / ((angle / 2.0).tan() * aspect), 1.0 / (angle / 2.0).tan());
        let (a, b) = if inverted { (near / (far - near), near * far / (far - near)) } else { (far / (near - far), near * far / (near - far)) };
        let to_clip = [[sx, 0.0, 0.0, 0.0], [0.0, sy, 0.0, 0.0], [0.0, 0.0, a, -1.0], [0.0, 0.0, b, 0.0]];
        let from_clip = [[1.0 / sx, 0.0, 0.0, 0.0], [0.0, 1.0 / sy, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0 / b], [0.0, 0.0, -1.0, a / b]];
        Some(View { to_world, from_world, to_clip, from_clip, near: near as f32, far: far as f32, fov: angle as f32, aspect: aspect as f32 })
    }

    /// From this one's screen to `other`'s.
    pub(super) fn to(&self, other: &View) -> M4 {
        mul(&mul(&mul(&self.from_clip, &self.to_world), &other.from_world), &other.to_clip)
    }

    /// Right, up, forward, and where it is.
    pub(super) fn axes(&self) -> [[f32; 3]; 4] {
        let row = |i: usize, sign: f64| [0, 1, 2].map(|j| (self.to_world[i][j] * sign) as f32);
        [row(0, 1.0), row(1, 1.0), row(2, -1.0), row(3, 1.0)]
    }
}

// ---- What a frame gives --------------------------------------------------------------------------------------------------------------------

/// What the engine says to its upscaler of a frame.
#[derive(Clone, Copy)]
pub(super) struct Said {
    pub(super) render: [u32; 2],
    /// The part of the movements' texture that is used.
    pub(super) vectors_size: [u32; 2],
    pub(super) vectors_scale: [f32; 2],
    /// In pixels as drawn.
    pub(super) jitter: [f32; 2],
    pub(super) reset: bool,
    pub(super) planes: [f32; 2],
    /// Radians.
    pub(super) fov: f32,
    pub(super) inverted: bool,
    pub(super) vectors_jittered: bool,
}

/// Ours of a frame's depth and movements. Whoever names them in a list keeps them until it has run.
pub(super) struct Copies {
    pub(super) depth: ID3D12Resource,
    pub(super) vectors: ID3D12Resource,
    pub(super) of: [(u64, u32, i32); 2],
}

#[cfg(test)]
impl Copies {
    pub(super) fn for_tests(depth: ID3D12Resource, vectors: ID3D12Resource) -> Copies {
        Copies { depth, vectors, of: Default::default() }
    }
}

pub(super) struct Inputs {
    pub(super) copies: Arc<Copies>,
    pub(super) said: Said,
    pub(super) view: Option<View>,
    /// What the engine had taken of the mouse and the stick when its camera was read, for [`super::warp`].
    pub(super) consumed: super::warp::ConsumedInput,
}

static COPIES: Mutex<Option<Arc<Copies>>> = Mutex::new(None);
/// Copies nobody makes any more, which lists on their way may still use.
static LEFT: Mutex<Vec<(Instant, Arc<Copies>)>> = Mutex::new(Vec::new());

/// All there are, for [`super::reset`].
pub(super) fn takes() -> Vec<Arc<Copies>> {
    let now = super::reset::at_once(&COPIES, |now| now.take());
    let left = super::reset::at_once(&LEFT, std::mem::take);
    now.flatten().into_iter().chain(left.into_iter().flatten().map(|(_, old)| old)).collect()
}

/// How a texture lies, for a list of ours. All rest [`Lie::Home`].
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Lie {
    Home,
    CopiedInto,
    Read,
    Written,
}

impl Lie {
    fn api(self) -> (D3D12_BARRIER_SYNC, D3D12_BARRIER_ACCESS, D3D12_BARRIER_LAYOUT) {
        match self {
            Lie::Home => (D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_LAYOUT_COMMON),
            Lie::CopiedInto => (D3D12_BARRIER_SYNC_COPY, D3D12_BARRIER_ACCESS_COPY_DEST, D3D12_BARRIER_LAYOUT_COPY_DEST),
            Lie::Read => (D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_ACCESS_SHADER_RESOURCE, D3D12_BARRIER_LAYOUT_SHADER_RESOURCE),
            Lie::Written => (D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_ACCESS_UNORDERED_ACCESS, D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS),
        }
    }
}

/// # Safety
/// An open list; the textures lie as `from` says and live until it has run.
pub(super) unsafe fn turn(list: &ID3D12GraphicsCommandList7, textures: &[&ID3D12Resource], from: Lie, to: Lie) {
    let ((sync, access, layout), (next, wants, then)) = (from.api(), to.api());
    let one = |texture: &&ID3D12Resource| D3D12_TEXTURE_BARRIER {
        SyncBefore: sync,
        SyncAfter: next,
        AccessBefore: access,
        AccessAfter: wants,
        LayoutBefore: layout,
        LayoutAfter: then,
        // SAFETY: a borrowed pointer the barrier never releases.
        pResource: unsafe { std::mem::transmute_copy(*texture) },
        Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
        Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
    };
    let all: Vec<_> = textures.iter().map(one).collect();
    if all.is_empty() {
        return;
    }
    let group = D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_TEXTURE, NumBarriers: all.len() as u32, Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: all.as_ptr() } };
    // SAFETY: the caller's.
    unsafe { list.Barrier(&[group]) };
}

/// A texture of ours, at home.
pub(super) fn texture(device: &ID3D12Device, desc: &D3D12_RESOURCE_DESC1) -> Result<ID3D12Resource, String> {
    let device: ID3D12Device10 = device.cast().map_err(err("a device that knows layouts"))?;
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made = None;
    // SAFETY: a plain creation; the descriptions live for the call.
    unsafe { device.CreateCommittedResource3(&heap, D3D12_HEAP_FLAG_NONE, desc, D3D12_BARRIER_LAYOUT_COMMON, None, None, None, &mut made) }
        .map_err(err("a texture of ours"))?;
    made.ok_or_else(|| "no texture".into())
}

/// What a picture of ours is like.
pub(super) fn plain([width, height]: [u32; 2], format: DXGI_FORMAT, flags: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC1 {
    D3D12_RESOURCE_DESC1 {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: width.into(),
        Height: height,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: flags,
        ..Default::default()
    }
}

fn copies(device: &ID3D12Device, depth: &ID3D12Resource, vectors: &ID3D12Resource) -> Result<Arc<Copies>, String> {
    // SAFETY: plain questions about live textures.
    let descs = [depth, vectors].map(|t| unsafe { t.GetDesc() });
    let of = descs.map(|d| (d.Width, d.Height, d.Format.0));
    let mut now = held(&COPIES);
    if let Some(copies) = now.as_ref().filter(|c| c.of == of) {
        return Ok(copies.clone());
    }
    let like = |d: &D3D12_RESOURCE_DESC| D3D12_RESOURCE_DESC1 {
        DepthOrArraySize: d.DepthOrArraySize,
        MipLevels: d.MipLevels,
        ..plain([d.Width as u32, d.Height], d.Format, d.Flags & D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)
    };
    let made = Arc::new(Copies { depth: texture(device, &like(&descs[0]))?, vectors: texture(device, &like(&descs[1]))?, of });
    tracing::info!("copies of a frame's depth and movement (width, height, format): {of:?}");
    held(&LEFT).extend(now.replace(made.clone()).map(|old| (Instant::now(), old)));
    Ok(made)
}

/// Copies the frame's depth and movements behind what is in `list`, which is open.
pub(super) fn copy(list: &ID3D12GraphicsCommandList7, depth: &Tex, vectors: &Tex) -> Result<Arc<Copies>, String> {
    let mut device: Option<ID3D12Device> = None;
    // SAFETY: a plain question.
    unsafe { depth.resource.GetDevice(&mut device) }.map_err(err("the card of a texture"))?;
    let copies = copies(&device.ok_or("a texture without a card")?, &depth.resource, &vectors.resource)?;
    let ours = [&copies.depth, &copies.vectors];
    // SAFETY: an open list; the engine's two textures are at home, where copies read them, and kept with it; ours are kept long enough ([`LEFT`]).
    unsafe {
        turn(list, &ours, Lie::Home, Lie::CopiedInto);
        list.CopyResource(&copies.depth, &depth.resource);
        list.CopyResource(&copies.vectors, &vectors.resource);
        turn(list, &ours, Lie::CopiedInto, Lie::Home);
    }
    Ok(copies)
}

/// The upscaler's work is in `list`, which is open: the frame's depth and movements are copied behind it. Nothing, if nobody wants them.
/// [`recorded`] has to follow.
pub(super) fn copied(list: &ID3D12GraphicsCommandList7, depth: &Tex, vectors: &Tex, said: Said) -> Option<Inputs> {
    if !matches!(wanted(), Ok(1..)) && super::streamline::wants() == 0 && !super::warp::wanted() && !crate::mod_api::wants_depth() {
        return None;
    }
    if waits_for_memory() {
        return None;
    }
    let copies = match copy(list, depth, vectors) {
        Ok(copies) => copies,
        Err(why) => {
            if !no_memory(&why) {
                give_up(stands().1, why);
            }
            return None;
        }
    };
    let camera = camera();
    let view = camera.as_ref().and_then(|c| View::of(c, said.planes, said.fov, said.inverted));
    static SAID: AtomicBool = AtomicBool::new(false);
    if view.is_none() && !SAID.swap(true, Relaxed) {
        tracing::warn!("frame generation: a frame without: the camera is not the one of the upscaler: {camera:?}, planes {:?}, angle {}", said.planes, said.fov);
    }
    let consumed = super::warp::seen(view.filter(|_| !said.reset));
    Some(Inputs { copies, said, view, consumed })
}

/// What was gathered, on its way to a present.
struct Way {
    /// By the number of the list it was recorded in.
    pending: Vec<(u64, Inputs)>,
    /// Its list went to the card, and no present took it yet.
    ran: Option<Inputs>,
}

static WAY: Mutex<Way> = Mutex::new(Way { pending: Vec::new(), ran: None });
static ANY: AtomicBool = AtomicBool::new(false);

impl Way {
    fn recorded(&mut self, list: u64, inputs: Inputs) {
        // (Lists that never go to the card leave theirs here.)
        if self.pending.len() >= 8 {
            self.pending.remove(0);
        }
        self.pending.push((list, inputs));
    }

    fn ran(&mut self, list: u64) {
        let Some(i) = self.pending.iter().position(|&(of, _)| of == list) else { return };
        let mut inputs = self.pending.remove(i).1;
        // (Nobody showed the one before: that the picture has nothing before it still counts.)
        inputs.said.reset |= self.ran.as_ref().is_some_and(|before| before.said.reset);
        self.ran = Some(inputs);
    }
}

/// They were recorded in the list of this number.
pub(super) fn recorded(list: u64, inputs: Inputs) {
    held(&WAY).recorded(list, inputs);
    ANY.store(true, Release);
}

/// The list of this number goes to the card.
#[inline]
pub(super) fn ran(list: u64) {
    if ANY.load(Acquire) {
        let mut way = held(&WAY);
        way.ran(list);
        ANY.store(!way.pending.is_empty(), Release);
    }
}

/// What the frame that is shown now is made of; none: nothing was made as large as the screen for it (a menu, a film, a load).
pub(super) fn take() -> Option<Inputs> {
    held(&WAY).ran.take()
}

/// Copies left long ago go. (Once a frame.)
pub(super) fn sweep() {
    held(&LEFT).retain(|(since, _)| since.elapsed() < Duration::from_secs(5));
}

/// Nobody wants any more pictures.
pub(super) fn let_go() {
    let mut way = held(&WAY);
    way.pending.clear();
    way.ran = None;
    drop(way);
    copies_go();
}

/// Nobody wants the copies; who still does has them made anew.
pub(super) fn copies_go() {
    let last = held(&COPIES).take();
    held(&LEFT).extend(last.map(|old| (Instant::now(), old)));
}

// ---- Where nothing is made between two frames ------------------------------------------------------------------------------------------------

/// How far the camera went from one frame to the next, in metres and degrees, where that is a cut and no movement: more than 25 m, more than a sixth of a
/// turn, or an angle of view changed by half. From Classic's `dlssfg.rs` (GPL-3.0-or-later), as is [`Cadence`].
fn cut_between(earlier: &View, now: &View) -> Option<(f64, f64)> {
    const METRES: f64 = 25.0;
    const DEGREES: f64 = 60.0;
    const ANGLE: f32 = 1.5;
    let between = |row: usize, f: fn(f64, f64) -> f64| -> f64 { (0..3).map(|i| f(earlier.to_world[row][i], now.to_world[row][i])).sum() };
    let metres = between(3, |a, b| (a - b) * (a - b)).sqrt();
    let degrees = between(2, |a, b| a * b).clamp(-1.0, 1.0).acos().to_degrees();
    let angle = (earlier.fov / now.fov).max(now.fov / earlier.fov);
    (metres > METRES || degrees > DEGREES || angle > ANGLE).then_some((metres, degrees))
}

/// How long there usually is between two frames, against which a gap shows.
#[derive(Clone, Copy, Default)]
struct Cadence {
    last: Option<Instant>,
    usual: Duration,
    /// Gaps of about one length, one after the other: three are no gaps any more, the game is that slow now.
    slow: Option<(Duration, u8)>,
}

impl Cadence {
    /// A frame at `now`: whether it comes after a gap. `anew`: it follows nothing.
    fn gap(&mut self, now: Instant, anew: bool) -> bool {
        const LEAST: Duration = Duration::from_millis(100);
        const MOST: Duration = Duration::from_millis(500);
        let Some(last) = self.last.replace(now).filter(|_| !anew) else {
            (self.usual, self.slow) = (Duration::ZERO, None);
            return false;
        };
        let took = now.saturating_duration_since(last);
        if took > LEAST.max(self.usual * 3).min(MOST) {
            self.slow = match self.slow {
                _ if took > MOST => None,
                Some((first, n)) if took <= first * 2 && first <= took * 2 => Some((first, n + 1)),
                _ => Some((took, 1)),
            };
            if !matches!(self.slow, Some((_, 3..))) {
                return true;
            }
            (self.usual, self.slow) = (took, None);
            return false;
        }
        self.slow = None;
        if !took.is_zero() {
            self.usual = if self.usual.is_zero() { took } else { (self.usual * 7 + took) / 8 };
        }
        false
    }
}

/// Whether generation begins anew at a cut the engine does not name, and after a gap: for our own maker, which has to be told; for the libraries, which look
/// at the pictures themselves, only with `XIAOHU_NATIVE_FG_RESETS=1`. `0`: for nobody.
pub(super) fn resets(by: Generator) -> bool {
    static SAID: OnceLock<Option<bool>> = OnceLock::new();
    const NAME: &str = "XIAOHU_NATIVE_FG_RESETS";
    SAID.get_or_init(|| std::env::var_os(NAME).is_some().then(|| xiaohu_native_core::switch::on(NAME))).unwrap_or(by == Generator::Mvfg)
}

/// The frames nothing is made before, and why. Each time what moves makes a whole step, so they are counted.
#[derive(Default)]
pub(super) struct Resets {
    cadence: Cadence,
    /// The engine said so; nothing came before; a cut it did not name; a gap.
    counts: [u32; 4],
    cuts: u32,
    said: Option<Instant>,
}

impl Resets {
    /// A frame seen by `view` at `now`, with the one before by `earlier`; `named`: the engine says that nothing before it counts. Whether it comes behind a
    /// cut or a gap that nobody named.
    pub(super) fn one(&mut self, now: Instant, named: bool, earlier: Option<&View>, view: &View) -> bool {
        let cut = earlier.filter(|_| !named).and_then(|earlier| cut_between(earlier, view));
        let gap = self.cadence.gap(now, named || earlier.is_none() || cut.is_some());
        if let Some((metres, degrees)) = cut {
            self.cuts += 1;
            if self.cuts <= 8 {
                tracing::info!("frame generation: the camera cut to another place and the game did not say so: {metres:.1} m, {degrees:.0} degrees");
            }
        }
        let why = [named, earlier.is_none(), cut.is_some(), gap];
        if let Some(i) = why.iter().position(|&is| is) {
            self.counts[i] += 1;
        }
        cut.is_some() || gap
    }

    /// Every ten seconds, if there were any; `taken`: cuts and gaps count ([`resets`]).
    pub(super) fn line(&mut self, now: Instant, taken: bool) -> Option<String> {
        if now.saturating_duration_since(*self.said.get_or_insert(now)) < Duration::from_secs(10) {
            return None;
        }
        self.said = Some(now);
        let [named, first, cuts, gaps] = std::mem::take(&mut self.counts);
        (named + first + cuts + gaps > 0).then(|| {
            format!(
                "frame generation: frames with nothing made before them: {named} where the game says so, {first} behind one that was shown alone; {cuts} cuts it did not name and {gaps} gaps{}",
                if taken { "" } else { " were seen and pictures made all the same" }
            )
        })
    }
}

// ---- No more than the screen shows ---------------------------------------------------------------------------------------------------------

/// `XIAOHU_NATIVE_FG_FIT_SCREEN=1`: no more pictures are made to a frame than the screen has refreshes for it. (6x of 60 frames are 360 pictures: of those a screen of
/// 144 Hz shows less than half, and the card makes them all.) Off until a run has shown it.
fn fits_screen() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_native_core::switch::on("XIAOHU_NATIVE_FG_FIT_SCREEN"))
}

#[derive(Default)]
pub(super) struct Fits {
    asked: u32,
    each: u32,
}

impl Fits {
    /// How many are made to the next frame, of `asked`, where a frame takes the card `every`.
    pub(super) fn now(&mut self, asked: u32, every: Duration) -> u32 {
        if !fits_screen() || asked <= 1 { asked } else { self.one(asked, every, super::outputrate::here().unwrap_or(0.0)) }
    }

    /// One at the least. One more once there is all but a whole refresh for it, one less where a quarter of a refresh is missing: between the two it stays.
    fn one(&mut self, asked: u32, every: Duration, hertz: f64) -> u32 {
        if self.asked != asked {
            (self.asked, self.each) = (asked, asked);
        }
        let refreshes = every.as_secs_f64() * hertz;
        let all = f64::from(self.each + 1);
        if refreshes > 0.0 && (refreshes < all - 0.25 || refreshes >= all + 0.95) {
            self.each = ((refreshes + 0.1) as u32).clamp(2, asked + 1) - 1;
        }
        self.each
    }
}

// ---- When each is shown --------------------------------------------------------------------------------------------------------------------

/// One of a frame's pictures.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum One {
    Generated(usize),
    /// The engine's own.
    Real,
}

/// What [`Pace::next`] says.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Next<T> {
    /// No frame waits.
    Nothing,
    /// The card is not through with the next frame.
    Card,
    /// Nothing before this.
    At(Instant),
    /// This one of that frame's, now.
    Show(T, One),
}

/// A frame whose pictures wait for their time.
struct Turn<T> {
    of: T,
    each: u32,
    /// The card's signal behind the list that makes them, and when it was seen.
    made: u64,
    ready: Option<Instant>,
    /// When the first is shown, how far apart they are, and where their steps end.
    from: Option<(Instant, Duration, Instant)>,
    next: u32,
}

/// The frames whose pictures wait for their time. The steps begin when the card has made them, not when the engine shows the frame: with all it can do it is
/// frames behind, and what was sent to it at even steps would come out all at once.
pub(super) struct Pace<T> {
    turns: VecDeque<Turn<T>>,
    /// When the card was through with the last frame, and how long one takes it lately.
    last: Option<Instant>,
    every: Duration,
    /// Where the steps of the last frame end.
    free: Option<Instant>,
    /// Frames that were never shown and generated pictures that were not, since it was last said ([`Pace::left_out`]), and when that was.
    left: [u32; 2],
    said: Option<Instant>,
    /// By how many steps a frame's pictures may begin behind the card, so that they follow the last frame's evenly ([`waits`]).
    waits: f64,
    /// When the engine's own was shown last, and whether an early frame's steps are spread from there ([`spreads`]).
    real: Option<Instant>,
    spreads: bool,
    /// Of the pictures shown: how many, how many of them over a quarter of a step behind their time, and the longest ([`Pace::behind_time`]).
    behind: (u32, u32, Duration),
}

impl<T> Default for Pace<T> {
    fn default() -> Self {
        Pace {
            turns: VecDeque::new(),
            last: None,
            every: Duration::ZERO,
            free: None,
            left: [0; 2],
            said: None,
            waits: waits(),
            real: None,
            spreads: spreads(),
            behind: (0, 0, Duration::ZERO),
        }
    }
}

/// `XIAOHU_NATIVE_FG_EVEN=1`: a whole step in the place of half a one. Frames come unevenly by a few milliseconds even where the card is always busy; what half a
/// step does not take up is seen as an uneven step. One more frame waits then, with pictures of its own in the card's memory. With more the pictures come more evenly, and all of them later. (On the frame times of 29 Dec 2026, RTX 4070,
/// 62 frames a second and 2x: from one step to the next they differ by 0.6 ms in the place of 1.7 at the 90th of a hundred, and the engine's own is shown 2.2 ms
/// later. Reckoned, not seen.) Off until somebody has felt both.
fn waits() -> f64 {
    static ON: OnceLock<f64> = OnceLock::new();
    *ON.get_or_init(|| {
        if !xiaohu_native_core::switch::on("XIAOHU_NATIVE_FG_EVEN") {
            return 0.5;
        }
        tracing::info!("frame generation: pictures wait up to a whole step for an even one (XIAOHU_NATIVE_FG_EVEN)");
        1.0
    })
}

/// `XIAOHU_NATIVE_FG_SPREAD=1`: where the card is through with a frame so early that its pictures can't all follow at whole steps, all its steps are shorter alike.
/// Else the first alone is, and comes right behind the engine's own before it: with 3x wherever a frame is earlier than it should be by a third of its time, for
/// a step is no longer than that (with 2x it takes half of it). The engine's own is shown at the same time either way; only generated ones that came too soon come
/// later. Off until somebody has seen it.
fn spreads() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_native_core::switch::on("XIAOHU_NATIVE_FG_SPREAD");
        if on {
            tracing::info!("frame generation: an early frame's pictures are spread over the time there is (XIAOHU_NATIVE_FG_SPREAD)");
        }
        on
    })
}

impl<T: Clone> Pace<T> {
    /// The most frames that wait. (The engine is two ahead of the card, and one is being shown.)
    pub(super) const MOST: usize = 3;

    /// A frame with `each` pictures and its own; the card has made them at signal `made`. Where too many wait, the oldest is left out.
    pub(super) fn plan(&mut self, of: T, each: u32, made: u64) {
        self.turns.push_back(Turn { of, each, made, ready: None, from: None, next: 0 });
        // (Where a frame's pictures may wait a whole step its own is shown as late as the next is made. Reckoned with frames that come unevenly by 2 ms: with three
        // waiting 25 to 27 of 880 of the engine's own were left out, against 0 to 6 with half a step; with four none.)
        while self.turns.len() > Self::MOST + usize::from(self.waits > 0.5) {
            self.turns.pop_front();
            self.left[0] += 1;
        }
    }

    /// Every ten seconds: how many frames and how many generated pictures were left out for being late, if any were. What moves in the picture jumps there,
    /// and the pictures that are shown come as evenly as ever.
    pub(super) fn left_out(&mut self, now: Instant) -> Option<[u32; 2]> {
        if now.saturating_duration_since(*self.said.get_or_insert(now)) < Duration::from_secs(10) {
            return None;
        }
        self.said = Some(now);
        Some(std::mem::take(&mut self.left)).filter(|left| *left != [0; 2])
    }

    /// For the log: how late whoever shows them was for their times, since this was last asked. (Late by half a step the next is half a step behind it.)
    pub(super) fn behind_time(&mut self) -> Option<String> {
        let (all, late, longest) = std::mem::take(&mut self.behind);
        (all > 0).then(|| {
            format!("frame generation: of {all} pictures {late} were handed over more than a quarter of a step behind their time, the longest by {:.1} ms", longest.as_secs_f64() * 1000.0)
        })
    }

    pub(super) fn waiting(&self) -> impl Iterator<Item = &T> {
        self.turns.iter().map(|turn| &turn.of)
    }

    /// How long a frame takes the card lately. (Nought: nobody knows yet.)
    pub(super) fn every(&self) -> Duration {
        self.every
    }

    /// The signal of the next frame the card is not known to be through with.
    pub(super) fn waits_for(&self) -> Option<u64> {
        self.turns.iter().filter(|turn| turn.ready.is_none()).map(|turn| turn.made).min()
    }

    /// Whether the card still makes something of what waits.
    pub(super) fn makes(&self) -> bool {
        self.turns.iter().any(|turn| turn.ready.is_none())
    }

    /// The card has come to `done`.
    pub(super) fn next(&mut self, done: u64, now: Instant) -> Next<T> {
        for turn in self.turns.iter_mut().filter(|turn| turn.ready.is_none() && turn.made <= done) {
            turn.ready = Some(now);
            if let Some(last) = self.last.replace(now) {
                // (Neither a hitch nor two frames at once say how long the next takes.)
                let took = now.saturating_duration_since(last).clamp(Duration::from_millis(4), Duration::from_millis(160));
                self.every = if self.every.is_zero() { took } else { (self.every * 3 + took) / 4 };
            }
        }
        let (waits, real) = (self.waits, self.real.filter(|_| self.spreads));
        let behind = self.turns.get(1).and_then(|turn| turn.ready);
        let Some(turn) = self.turns.front_mut() else { return Next::Nothing };
        let Some(ready) = turn.ready else { return Next::Card };
        let (from, step, ends) = *turn.from.get_or_insert_with(|| {
            let step = self.every / (turn.each + 1);
            // (Where the last frame's steps end, if that is no more than half a step from now: frames do not come as evenly as they are shown.)
            let from = self.free.map_or(ready, |free| free.clamp(ready, ready + step.mul_f64(waits)));
            let from = from.max(now);
            let ends = from + step * (turn.each + 1);
            // (Early: the last frame's steps are not over yet. The same time for the engine's own, and equal steps from the one before it to there.)
            match real.filter(|_| turn.each > 0 && self.free.is_some_and(|free| free > from)) {
                Some(real) => {
                    let step = (from + step * turn.each).saturating_duration_since(real) / (turn.each + 1);
                    (real + step, step, ends)
                }
                None => (from, step, ends),
            }
        });
        let at = from + step * turn.next;
        // (The frame behind it has waited for a step already: the engine's own is shown, and that one follows.)
        let late = behind.is_some_and(|ready| ready + step < now);
        if at > now && !late {
            return Next::At(at);
        }
        let behind_time = now.saturating_duration_since(at);
        self.behind.0 += 1;
        self.behind.1 += u32::from(behind_time > step / 4);
        self.behind.2 = self.behind.2.max(behind_time);
        // Generated ones that the next has overtaken are left out, the engine's own never.
        while turn.next < turn.each && (late || from + step * (turn.next + 1) <= now) {
            turn.next += 1;
            self.left[1] += 1;
        }
        let (of, one) = (turn.of.clone(), if turn.next < turn.each { One::Generated(turn.next as usize) } else { One::Real });
        turn.next += 1;
        if one == One::Real {
            self.free = Some(ends);
            self.real = Some(now);
            self.turns.pop_front();
        }
        Next::Show(of, one)
    }

    /// What is shown next, if nothing is left out for being late.
    pub(super) fn ahead(&self) -> Option<(T, One)> {
        let turn = self.turns.front()?;
        Some((turn.of.clone(), if turn.next < turn.each { One::Generated(turn.next as usize) } else { One::Real }))
    }

    /// Something else is shown now: the last frame that waits, whose own picture was not shown yet.
    pub(super) fn over(&mut self) -> Option<T> {
        let last = self.turns.pop_back().map(|turn| turn.of);
        (self.last, self.free, self.real) = (None, None, None);
        self.turns.clear();
        last
    }
}

#[cfg(test)]
#[path = "generate_tests.rs"]
pub(super) mod tests;
