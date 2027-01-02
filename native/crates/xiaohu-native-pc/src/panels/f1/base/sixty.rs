//! "60 fps" by the card and the picture (for every RTX, and as a beta for a Radeon RX 6000, 7000 or 9000; `XIAOHU_NATIVE_FPS60_CLEVER=0`: as before, one set
//! for an RTX 40 or 50 alone, in [`super::begin`]): one table of what it says on which card. It counts only where the player has turned "60 fps" on.
//! The launcher has the same table (`Get-NativeSixtyRow` in `scripts/launcher-native.ps1`), and its test reads the lines of the test below.
//!
//! Only one thing is measured: an RTX 4070 at 2560x1440 with Balanced drew 63 frames a second in the city by day (29 Dec 2026). The rest is reckoned from
//! that, from players' records and from what the cards do in other games, so an RTX 40 or 50 of more than 8 GB has at 2560x1440 what it had before this
//! table. The rows of the Radeons are reckoned from the records of three cards, all without this button: nobody had run it on one when they were written.
use std::path::Path;
use std::sync::OnceLock;

use super::begin::{MODEL, RECONSTRUCTION, SCALE, SIXTY_SET};
use super::rig::{self, Pace};
use xiaohu_native_core::i18n;

const SWITCH: &str = "XIAOHU_NATIVE_FPS60_CLEVER";
pub(super) const RAYS: &str = "XIAOHU_NATIVE_RAY_TRACING";
pub(super) const FAR: &str = "XIAOHU_NATIVE_OPTIMISED";
/// FSR 3.1 in the place of FSR 4 on an RX 6000 or 7000 (`render/fsr.rs`), which have no units for the newer one's network: AMD names 2.0 to 2.5 ms for it on
/// an RX 6600, 7600, 6700 XT and 7800 XT. Where the library refuses 3.1, it chooses itself as ever.
const OLDER_FSR: &str = "XIAOHU_NATIVE_RADEON_FSR31_DEFAULT";
/// `XIAOHU_NATIVE_FPS60_SMALL_SOONER=1` (off by itself): "60 fps" takes both sets of "Simpler far things" together (`XIAOHU_NATIVE_OPTIMISED=3`) in the
/// place of the first alone. Since 4.2.4 a start where nobody chose has the second set by itself (small things sooner; until 4.3.2 all was drawn to 70 % of the distance as well:
/// 54.4 to 58.4 frames a second in the city on an RTX 4070), and "60 fps" put the first in its place (75 %, and small things as the console has them):
/// so with it on more small things were drawn, and further, than without. Nobody has measured the first set against both.
const SMALL_SOONER: &str = "XIAOHU_NATIVE_FPS60_SMALL_SOONER";
/// Both sets together.
pub(super) const BOTH_SETS: &str = "3";

/// Which set of "Simpler far things" it says.
fn far_set(small_sooner: bool) -> &'static str {
    if small_sooner { BOTH_SETS } else { SIXTY_SET }
}

/// What belongs to a picture without rays, and that "60 fps" says wherever the game then has none, whether it takes them itself or the player has none: the
/// variable, whether it is for NVIDIA's cards alone, and whether a run has shown it. Without [`RAYLESS`] only the shown ones are said. None of them is a row of
/// the menu, so they are no part of [`Plan::rows`]; each has a switch of its own, which goes first.
///
/// (Not `XIAOHU_NATIVE_PC_GATHER_REST_RAYLESS`: a trial that nobody has seen a frame of. Of a Radeon's memory nothing is taken away before one has run so.)
const WITHOUT_RAYS: [(&str, bool, bool); 9] = [
    // Rooms the engine takes for outdoors have no white walls: what one gives up with the rays is less.
    ("XIAOHU_NATIVE_ROOM_BY_SIGHT", false, false),
    // The same picture for less.
    ("XIAOHU_NATIVE_PC_HITS_REST", false, false),
    ("XIAOHU_NATIVE_PC_SORTS_REST", false, false),
    ("XIAOHU_NATIVE_SHINE_ONCE", false, false),
    (FASTER_RAYLESS, true, false),
    // 176 MiB of the card's. (Needs the second of these, and that it takes no turns.)
    ("XIAOHU_NATIVE_RAYLESS_SMALL", true, false),
    // Nearly the same picture.
    ("XIAOHU_NATIVE_ESTIMATE_SHARED", false, false),
    ("XIAOHU_NATIVE_ESTIMATE_HALF", false, false),
    ("XIAOHU_NATIVE_GI_HALF_GATHER_RAYLESS", true, false),
];
/// The one of them that chooses other programs: the process that compiles before play has to be told ([`super::begin::before_compiling`]).
const FASTER_RAYLESS: &str = crate::render::faster_rays::RAYLESS;
/// `XIAOHU_NATIVE_FPS60_RAYLESS=1` (off by itself): all of [`WITHOUT_RAYS`], also what no run has shown yet.
const RAYLESS: &str = "XIAOHU_NATIVE_FPS60_RAYLESS";

/// Those of [`WITHOUT_RAYS`] that are said in a start without rays.
fn without_rays(radeon: bool, all: bool) -> Vec<&'static str> {
    WITHOUT_RAYS.into_iter().filter(|&(_, nvidias, shown)| (all || shown) && !(nvidias && radeon)).map(|(variable, ..)| variable).collect()
}

/// All it may say of the rows. What a variable from outside says of one of them goes first.
const ALL: [&str; 6] = [MODEL, SCALE, FAR, RAYS, RECONSTRUCTION, OLDER_FSR];

#[derive(Clone, Copy, Debug, PartialEq)]
enum Said {
    Off,
    /// Nothing is said.
    ByItself,
    /// `1`: the same, and beside `XIAOHU_NATIVE_FPS60_SHARP` too.
    On,
    /// `small`, for a test on a larger card: as if the card had 8 GB.
    Small,
}

fn meant(text: Option<&str>) -> Said {
    match text.unwrap_or_default().trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => Said::On,
        "small" => Said::Small,
        "0" | "off" | "false" | "no" => Said::Off,
        _ => Said::ByItself,
    }
}

fn said() -> Said {
    static SAID: OnceLock<Said> = OnceLock::new();
    *SAID.get_or_init(|| match meant(std::env::var(SWITCH).ok().as_deref()) {
        // (`XIAOHU_NATIVE_FPS60_SHARP=1` is made for the one set, and goes on doing what it did.)
        Said::ByItself if xiaohu_native_core::switch::on("XIAOHU_NATIVE_FPS60_SHARP") => Said::Off,
        said => said,
    })
}

pub(crate) fn is_clever() -> bool {
    said() != Said::Off
}

/// Whether 60 frames a second are to be had in the city by day; the worse one comes later.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Hope {
    Sixty,
    /// Just so, with nothing to spare.
    Near,
    Below,
}
use Hope::{Below, Near, Sixty};

/// What "60 fps" goes by on one kind of card.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Row {
    /// The DLSS model. None: a card without DLSS.
    model: Option<&'static str>,
    /// So many pixels of the world it draws in time, with the rest of "60 fps".
    pixels: f64,
    /// The same where Ray Reconstruction makes the pictures, which takes 1.5 to 3 ms more than model K. 0: it always rests.
    beside: f64,
    /// Rays are turned off.
    no_rays: bool,
    /// Without rays, and with them.
    hope: [Hope; 2],
    /// An RTX 40 or 50 of more than 8 GB: at 2560x1440 it has Balanced, as without the switch.
    as_before: bool,
}

/// RTX 4080, 4090, 5080, 5090. From one player's RTX 5080: 24.3 ms at 3.69 million pixels, 5.2 of them for Ray Reconstruction, with generated pictures.
const LARGE: Row = Row { model: Some("k"), pixels: 2.8e6, beside: 2.1e6, no_rays: false, hope: [Sixty, Sixty], as_before: true };
/// RTX 4070 and 5070: 15.8 ms at 1.24 million, and 3 to 4 ms for each million more.
const MIDDLE: Row = Row { model: Some("k"), pixels: 1.4e6, beside: 0.95e6, no_rays: false, hope: [Sixty, Sixty], as_before: true };
/// The other RTX 40 and 50 of more than 8 GB, laptops' and those for work too. They keep rays, and stay below 60 with them.
const LESSER: Row = Row { model: Some("k"), pixels: 0.8e6, beside: 0.0, no_rays: false, hope: [Below, Below], as_before: true };
/// Those of 8 GB or less: an RTX 5060 Ti took 25.3 ms at 2560x1440 with rays and Ray Reconstruction, and its memory was full.
const SMALL: Row = Row { no_rays: true, as_before: false, ..LESSER };
/// RTX 3080 and 3090: about an RTX 4070, and a little less.
const OLD_LARGE: Row = Row { pixels: 1.35e6, beside: 0.0, hope: [Near, Near], as_before: false, ..MIDDLE };
/// The other RTX 30, and the RTX 20: near 60 at 1920x1080 at the most, and without rays (about 2.5 ms on an RTX 2080 Ti). K for an RTX 3070, E for the rest.
const OLD: Row = SMALL;
/// RX 9070 XT, without rays: 12.7 ms at 1120x624 (one run of 164 s; 10.1 to 14.2 in the ten looks without a limit), and about 4 ms for each million more, as
/// an RX 9060 XT took. Rays go on every Radeon: they stopped both RX 9000 cards that tried, in each of five records, and nobody has sent one of an RX 7000.
const RADEON_LARGE: Row = Row { model: None, pixels: 1.7e6, beside: 0.0, no_rays: true, hope: [Near, Below], as_before: false };
/// RX 9070, 7900 XT and XTX: no record of any. The first is about a tenth slower than the one above, and the others are not taken for faster.
const RADEON_NEXT: Row = Row { pixels: 1.3e6, ..RADEON_LARGE };
/// RX 6800 XT, 6900, 6950, 7800, 7900 GRE: an RX 6950 XT took 17.4 ms at 1280x720 (the middle of 144 looks), so more than 60 frames a second leave there.
const RADEON_MIDDLE: Row = Row { pixels: 0.8e6, ..RADEON_LARGE };
/// The other RX 6000, 7000 and 9000. An RX 9060 XT took 22.4 ms at 1704x960 and 29.9 at 2560x1440, which makes some 20 at 1280x720. A picture smaller than
/// Balanced at 1920x1080 would win it less than a millisecond, so it is not drawn smaller than that there.
const RADEON_SMALL: Row = Row { hope: [Below, Below], ..RADEON_MIDDLE };

/// The row for a card by its name and its bytes. None: "60 fps" is not for it.
fn row_of(card: &str, memory: u64) -> Option<Row> {
    let upper = card.to_ascii_uppercase();
    // (A laptop's card of the same number is slower.)
    let number = if upper.contains("LAPTOP") { 0 } else { rig::rtx_model(card).unwrap_or(0) };
    let ti = upper.contains(" TI");
    if crate::render::is_rtx_40_or_50(card) {
        // (Of those an RTX 5060 Ti alone comes to 60 at 1920x1080 without rays, and an RTX 4070 or 5070, were there one so small.)
        let hope = if matches!(number, 4070..=4099 | 5070..=5099) || (number == 5060 && ti) { [Near, Below] } else { [Below, Below] };
        return Some(match number {
            _ if crate::settings::is_small(memory) => Row { hope, ..SMALL },
            4080..=4099 | 5080..=5099 => LARGE,
            4070..=4079 | 5070..=5079 => MIDDLE,
            _ => Row { hope, ..LESSER },
        });
    }
    if let Some((fast, model)) = crate::render::older_rtx(card) {
        let hope = if number == 3070 || (number == 2080 && ti) { [Near, Below] } else { [Below, Below] };
        return Some(if fast { OLD_LARGE } else { Row { model: Some(model), hope, ..OLD } });
    }
    let letters = rig::letters_and_digits(card);
    let has = |word: &str| letters.split_whitespace().any(|w| w == word);
    rig::radeon_pace(card).map(|pace| match pace {
        Pace::Fast if has("9070") && has("XT") => RADEON_LARGE,
        // (An RX 7900 GRE is hardly faster than an RX 7800 XT.)
        Pace::Fast if has("7900") && has("GRE") => RADEON_MIDDLE,
        Pace::Fast => RADEON_NEXT,
        Pace::Middle => RADEON_MIDDLE,
        Pace::Slow => RADEON_SMALL,
    })
}

/// An RX 6000 or 7000. (An RX 9000 has the units for FSR 4.)
fn takes_the_older_fsr(card: &str) -> bool {
    rig::radeon_pace(card).is_some() && rig::letters_and_digits(card).split_whitespace().skip_while(|w| *w != "RX").nth(1).is_some_and(|model| model.starts_with(['6', '7']))
}

/// Who names a version of FSR (`XIAOHU_NATIVE_FSR_VERSION`), or has put an FSR 4 of their own in the place of AMD's (F1's row `fsr4_int8`), has that one.
fn fsr_is_chosen(version: Option<&std::ffi::OsStr>, own: bool) -> bool {
    own || version.is_some_and(|v| !v.is_empty())
}

/// Whether "60 fps" can be chosen on the card of this name.
fn offers(card: &str) -> bool {
    row_of(card, 0).is_some()
}

/// What is chosen, and where.
#[derive(Clone, Debug)]
struct Here<'a> {
    card: &'a str,
    memory: u64,
    /// The size of the finished picture.
    picture: (u32, u32),
    /// The part of the width that is drawn, and DLSS's model by its number; none: nobody chose.
    scale: Option<f64>,
    model: Option<f64>,
    rays: bool,
    reconstruction: bool,
    /// `XIAOHU_NATIVE_FPS60_RR_RESTS`: Ray Reconstruction is to rest whatever the card can do.
    rests: bool,
    /// Generated pictures come on top (2.5 to 3.9 ms a frame on an RTX 4070).
    generates: bool,
    /// What variables from outside say something of.
    fixed: Vec<&'static str>,
    /// The set of "Simpler far things" it says ([`far_set`]).
    far: &'static str,
    /// [`RAYLESS`]: all that belongs to a picture without rays, not only what a run has shown.
    rayless: bool,
    /// The step of "Extra fps" beside it (0: off).
    extra: usize,
}

/// What stays whatever the table says, besides what is said outside. An RTX 40 or 50 had the button before there was a table, and its text said that ray tracing
/// stays as the player has it; Ray Reconstruction went on, too. (With 8 GB the launcher has no rays by itself: who has them there chose them.)
fn as_promised(card: &str, rays: bool, reconstruction: bool, rests: bool) -> Vec<&'static str> {
    let before = crate::render::is_rtx_40_or_50(card);
    [(RAYS, before && rays), (RECONSTRUCTION, before && reconstruction && !rests)].into_iter().filter(|&(_, stays)| stays).map(|(name, _)| name).collect()
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Plan {
    card: String,
    picture: (u32, u32),
    /// The variables and what they get. What costs no more already stays, and so does what is said outside.
    pub(super) rows: Vec<(&'static str, &'static str)>,
    /// What is turned on besides because the game has no rays then ([`WITHOUT_RAYS`]). The row in the menu says nothing of it.
    pub(super) besides: Vec<&'static str>,
    hope: Hope,
    /// The most of the width that is drawn. What a player chose stays up to there.
    step: f64,
    /// Ray Reconstruction goes on and makes the pictures.
    beside: bool,
    /// The part of the width that is drawn: the player's own where that is no more than `step`, or what a variable outside says.
    drawn: f64,
    /// Where `hope` is [`Below`]: what would bring 60 within reach ([`would_reach`]). [`find`] fills it in.
    would: Option<Would>,
}

/// `XIAOHU_NATIVE_FPS60_WOULD=1` (off by itself): where "60 fps" stays below 60 on this PC and the table has them within reach with less, the row in F1
/// names the nearest such thing. The log names it without the switch. Nothing in the game changes by it, and the player's choices stay as they are.
const WOULD: &str = "XIAOHU_NATIVE_FPS60_WOULD";

/// What would bring 60 within reach, by the table, where "60 fps" stays below them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Would {
    /// Without Ray Reconstruction, which the player chose and which stays on. (The row says that already.)
    NoReconstruction,
    /// With so much of the width drawn, in percent, where more of it stays: the player's, or what 2560x1440 had before the table.
    Part(u32),
    /// With a picture of this size, and the same shape.
    Picture(u32, u32),
    /// With this step of "Extra fps" ([`super::extra_fps`]), at the same size.
    Extra(usize),
    /// Without ray tracing, which the player has and keeps, at the same size.
    NoRays,
    /// Nothing of these does it: the smallest usual picture of the same shape, where the card comes closest to 60. No promise of them.
    Closest(u32, u32),
}

/// The points of the world a step of "Extra fps" leaves time for. Known for an RTX 4070 alone, in the city by day at 2560x1440 (turns of 1 Jan 2027, each in
/// its own passes): model E for K 0.64 ms and the sun's last map 0.06 in the first step, 0.64 and 0.15 in the second, at 4 ms for a million
/// points. What nobody has measured is not counted, and no other card is promised anything. Nothing where the model is another's choice, is E already or
/// makes no picture, nor at Performance, where the lighter one is the K that "60 fps" has anyway.
fn spares(here: &Here, drawn: f64, beside: bool) -> f64 {
    let known = !here.card.to_ascii_uppercase().contains("LAPTOP") && matches!(rig::rtx_model(here.card), Some(4070..=4079));
    let lighter = !here.fixed.contains(&MODEL) && !super::begin::costs_less(MODEL, None, here.model) && !beside && drawn > PERFORMANCE + 0.005;
    if known && lighter { [0.0, 0.175e6, 0.195e6][here.extra.min(2)] } else { 0.0 }
}

/// The usual sizes of a picture, each shape from the largest down.
const PICTURES: [(u32, u32); 13] = [
    (5120, 2880),
    (3840, 2160),
    (2560, 1440),
    (1920, 1080),
    (5120, 2160),
    (3440, 1440),
    (2560, 1080),
    (5120, 1440),
    (3840, 1080),
    (3840, 2400),
    (2560, 1600),
    (1920, 1200),
    (1680, 1050),
];

/// The usual sizes of the shape of `picture` that are smaller, the largest first.
fn smaller_pictures(picture: (u32, u32)) -> impl Iterator<Item = (u32, u32)> {
    let shape = |(w, h): (u32, u32)| f64::from(w) / f64::from(h.max(1));
    let points = |(w, h): (u32, u32)| u64::from(w) * u64::from(h);
    let mut same: Vec<_> = PICTURES.into_iter().filter(|&other| (shape(other) - shape(picture)).abs() < 0.03 && points(other) < points(picture)).collect();
    same.sort_by_key(|&other| std::cmp::Reverse(points(other)));
    same.into_iter()
}

/// The nearest thing that brings 60 within reach where this plan stays below them, by the same table: first what costs the picture least. Ray
/// Reconstruction off where it goes on; then, with that, a step of "Extra fps" more than there is; then fewer pixels of the same picture where more than
/// Performance are drawn; then a smaller picture of the same shape; then rays off at the same size. Where none of that does, the size at which the card comes closest. None: the plan has 60, or there is
/// no smaller usual size.
fn would_reach(here: &Here) -> Option<Would> {
    let now = plan(here)?;
    if now.hope != Below {
        return None;
    }
    let reaches = |other: &Here| plan(other).is_some_and(|plan| plan.hope != Below);
    // (What stays because the player chose it can be chosen otherwise: it is not held against the advice.)
    let without = |variable: &'static str| here.fixed.iter().copied().filter(|fixed| *fixed != variable).collect::<Vec<_>>();
    let base = if now.beside { Here { reconstruction: false, fixed: without(RECONSTRUCTION), ..here.clone() } } else { here.clone() };
    if now.beside && reaches(&base) {
        return Some(Would::NoReconstruction);
    }
    if let Some(extra) = (here.extra + 1..=2).find(|&extra| reaches(&Here { extra, ..base.clone() })) {
        return Some(Would::Extra(extra));
    }
    if now.drawn > PERFORMANCE + 0.005 {
        let less = Here { scale: Some(PERFORMANCE), fixed: base.fixed.iter().copied().filter(|fixed| *fixed != SCALE).collect(), ..base.clone() };
        if reaches(&less) {
            return Some(Would::Part((PERFORMANCE * 100.0).round() as u32));
        }
    }
    if let Some((w, h)) = smaller_pictures(here.picture).find(|&picture| reaches(&Here { picture, ..base.clone() })) {
        return Some(Would::Picture(w, h));
    }
    let dark = Here { rays: false, fixed: base.fixed.iter().copied().filter(|fixed| *fixed != RAYS).collect(), ..base.clone() };
    if here.rays && reaches(&dark) {
        return Some(Would::NoRays);
    }
    // (Nobody is sent below 1080 lines.)
    smaller_pictures(here.picture).filter(|&(_, h)| h >= 1080).last().map(|(w, h)| Would::Closest(w, h))
}

/// How much of the width it may have drawn, the finest first. Less is the player's own choice, and stays.
const STEPS: [(&str, f64); 3] = [("quality", 2.0 / 3.0), ("balanced", BALANCED), ("performance", PERFORMANCE)];
const BALANCED: f64 = 0.58;
const PERFORMANCE: f64 = 0.5;

/// All that "60 fps" says here. None: it is not for this card.
fn plan(here: &Here) -> Option<Plan> {
    /// A picture twice as wide as high or wider shows more of the world, so there is more to draw besides the pixels [reckoned].
    const WIDE: f64 = 1.2;
    /// More of the width than Balanced only where the card has some time left with it: the button aims at 60 and not at the finest picture.
    const TO_SPARE: f64 = 0.9;
    /// Model E: on older cards K takes much longer than that one, so it stays.
    const E: f64 = 5.0;
    let row = row_of(here.card, here.memory)?;
    let free = |variable: &str| !here.fixed.contains(&variable);
    let (w, h) = here.picture;
    let pixels = f64::from(w) * f64::from(h) * if w >= 2 * h { WIDE } else { 1.0 };

    // (There it has all that it had before this table, Ray Reconstruction with it.)
    let before = row.as_before && here.picture == (2560, 1440);
    let rays = here.rays && !(row.no_rays && free(RAYS));
    // (It goes on where the card has time for it at Performance. Where the player has no rays it makes no picture, and stays as it is.)
    let has_time = rays && pixels * PERFORMANCE * PERFORMANCE <= row.beside;
    let goes_on = here.reconstruction && (!free(RECONSTRUCTION) || (!here.rests && (before || has_time || !here.rays)));
    let beside = goes_on && rays;
    // (Where it stays without the time for it there is no telling what is left: the picture is as without it, and 60 are not promised.)
    let room = if beside && has_time { row.beside } else { row.pixels };

    let most = if here.generates || before { BALANCED } else { 1.0 };
    let fits = |part: f64| part <= most && (before || pixels * part * part <= if part > BALANCED { room * TO_SPARE } else { room });
    let (word, step) = STEPS.into_iter().find(|&(_, part)| fits(part)).unwrap_or(STEPS[STEPS.len() - 1]);
    let kept = here.scale.filter(|&part| !free(SCALE) || part <= step);

    let mut rows = Vec::new();
    let mut say = |variable: &'static str, value: &'static str| {
        if free(variable) {
            rows.push((variable, value));
        }
    };
    // (And the word `faster`, which is never more than the model of this table: `render/dlss.rs`.)
    if let Some(model) = row.model.filter(|_| here.model != Some(E) && here.model != Some(f64::from(crate::render::dlss::FASTER))) {
        say(MODEL, model);
    }
    if kept.is_none() {
        say(SCALE, word);
    }
    say(FAR, here.far);
    // (On a Radeon also where they are off already: else F1 could turn them on beside it, and they have stopped RX 9000 cards within a minute.)
    if !rays && (here.rays || row.model.is_none()) {
        say(RAYS, "off");
    }
    if here.reconstruction && !goes_on {
        say(RECONSTRUCTION, "0");
    }
    if takes_the_older_fsr(here.card) {
        say(OLDER_FSR, "1");
    }

    let besides = if rays { Vec::new() } else { without_rays(rig::radeon_pace(here.card).is_some(), here.rayless) };

    // How full the frame is then. (An RTX 4070 at 3440x1440 with Performance is at 1.06 and reckoned at 58 to 61 frames a second.)
    let drawn = kept.unwrap_or(step);
    let full = (pixels * drawn * drawn - spares(here, drawn, beside)) / room;
    let by_size = match full {
        _ if beside && !has_time => Below,
        _ if here.generates => if full <= 0.5 { Near } else { Below },
        _ if full <= 0.9 => Sixty,
        _ if full <= 1.1 => Near,
        _ => Below,
    };
    Some(Plan { card: here.card.to_owned(), picture: here.picture, rows, besides, hope: row.hope[usize::from(rays)].max(by_size), step, beside, drawn, would: None })
}

static PLAN: OnceLock<Option<Plan>> = OnceLock::new();

/// Before the settings are read: what "60 fps" says on this PC, whether it is chosen or not. Changes nothing.
pub(super) fn find(settings: &Path) -> Option<&'static Plan> {
    let found = PLAN.get_or_init(|| {
        let word = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
        let console = |memory| word("XIAOHU_NATIVE_CONSOLE").or_else(|| super::super::console_of(super::super::menu_value(settings, "console"), memory));
        let chosen = crate::settings::before_load(settings, |memory| console(memory).is_some_and(|which| which.trim().eq_ignore_ascii_case("series-s")));
        let card = chosen.card.as_deref().filter(|card| offers(card))?;
        let rests = xiaohu_native_core::switch::on("XIAOHU_NATIVE_FPS60_RR_RESTS");
        let outside = ALL.into_iter().filter(|name| std::env::var_os(name).is_some_and(|v| !v.is_empty()) && !super::super::by_menu(name));
        let here = Here {
            card,
            memory: if said() == Said::Small { 8 << 30 } else { chosen.memory },
            // (Neither a size nor a screen is known: as at the size that was measured.)
            picture: chosen.output.unwrap_or((2560, 1440)),
            scale: chosen.scale,
            model: chosen.model,
            rays: chosen.rays,
            reconstruction: chosen.reconstruction,
            rests,
            generates: chosen.generates,
            // (With the rows the player changed with his own hand while it was on: his from then on, `sixty_own.rs`.)
            fixed: outside
                .chain(super::sixty_own::at_the_start(settings, card))
                .chain(as_promised(card, chosen.rays, chosen.reconstruction, rests))
                .chain(fsr_is_chosen(std::env::var_os("XIAOHU_NATIVE_FSR_VERSION").as_deref(), chosen.own_fsr).then_some(OLDER_FSR))
                .collect(),
            far: far_set(xiaohu_native_core::switch::on(SMALL_SOONER)),
            rayless: xiaohu_native_core::switch::on(RAYLESS),
            extra: super::extra_fps::step(settings),
        };
        let plan = plan(&here).map(|plan| Plan { would: would_reach(&here), ..plan });
        tracing::info!("menu: \"60 fps\" by the card and the picture ({SWITCH}): {here:?}: {plan:?}");
        if let Some(Plan { hope: Below, would, .. }) = &plan {
            match would {
                Some(Would::Closest(w, h)) => tracing::info!("menu: 60 fps: by the table it stays below 60 here at every usual size, and comes closest at {w}x{h} ({WOULD}=1: the row in F1 says so)"),
                Some(would) => tracing::info!("menu: 60 fps: by the table it stays below 60 here, and has them within reach with {would:?} ({WOULD}=1: the row in F1 says so)"),
                None => tracing::info!("menu: 60 fps: by the table it stays below 60 here, and there is no smaller usual size of this shape"),
            }
        }
        plan
    });
    found.as_ref()
}

/// Whether "60 fps" can be chosen on the card of this name.
pub(super) fn is_for(card: &str) -> bool {
    offers(card)
}

/// The most of the width it lets the render scale have, in percent. None: nothing was found for this PC.
pub(super) fn ends_at() -> Option<u32> {
    found().map(|plan| (plan.step * 100.0).round() as u32)
}

fn found() -> Option<&'static Plan> {
    PLAN.get().and_then(Option::as_ref)
}

/// Whether it says what this variable is.
pub(super) fn says(variable: &str) -> bool {
    found().is_some_and(|plan| plan.rows.iter().any(|(of, _)| *of == variable))
}

/// For the process that only compiles, where "60 fps" will count: what it says in the game of a variable that chooses programs.
pub(super) fn says_of_programs() -> Option<&'static str> {
    found().and_then(|plan| plan.besides.iter().copied().find(|variable| *variable == FASTER_RAYLESS))
}

/// Whether the player is told of what this variable gets. FSR 3.1 comes with AMD's files, which not every player has: without them, or where something else
/// makes the pictures, nobody is promised it. `fsr`: AMD's library makes them in this run.
fn is_told(variable: &str, fsr: bool) -> bool {
    variable != OLDER_FSR || fsr
}

/// For the row in the menu: what it does on this PC, what one gives up for it, and whether 60 are to be had. None without the switch.
pub(in crate::panels::f1) fn note() -> Option<String> {
    let plan = found()?;
    let one = |&(variable, value): &(&str, &str)| match variable {
        MODEL => i18n::format("look.sixty.model", &[&value.to_ascii_uppercase()]),
        SCALE => {
            let part = STEPS.iter().find(|(word, _)| *word == value).map_or(1.0, |(_, part)| *part);
            i18n::format("look.sixty.size", &[&(part * 100.0).round()])
        }
        FAR => i18n::text("look.sixty.far").to_owned(),
        RAYS => i18n::text("look.sixty.rays").to_owned(),
        OLDER_FSR => i18n::text("look.sixty.fsr").to_owned(),
        _ => i18n::text("look.sixty.reconstruction").to_owned(),
    };
    let fsr = crate::render::fsr::active_version().is_some();
    // (With "Extra fps" beside it the model is that one's, and so it is named in its place.)
    let extra = super::extra_fps::runs();
    let its_own = |&&(variable, value): &&(&'static str, &'static str)| variable != MODEL || super::extra_fps::beside_sixty(extra, variable, value) == value;
    let mut does: Vec<String> = plan.rows.iter().filter(|(variable, _)| is_told(variable, fsr)).filter(its_own).map(one).collect();
    if extra > 0 {
        does.push(format!("{}: {}", i18n::text("look.start.extra_fps.label"), super::extra_fps::name(extra)));
    }
    let does = does.join("; ");
    let hope = if rig::radeon_pace(&plan.card).is_some() {
        // (Nobody has measured it on one, so it is said more carefully there, and that it is a beta.)
        let reach = if plan.hope == Below { "look.sixty.radeon_below" } else { "look.sixty.radeon_near" };
        format!("{} {}", i18n::text(reach), i18n::text("look.sixty.radeon"))
    } else {
        i18n::text(match plan.hope {
            Sixty => "look.sixty.hope_yes",
            Near => "look.sixty.hope_near",
            Below => "look.sixty.hope_no",
        })
        .to_owned()
    };
    let (w, h) = plan.picture;
    // (Nothing is left for it to say where the player changed every one of its rows himself.)
    let note = if does.is_empty() { hope } else { i18n::format("look.sixty.note", &[&plan.card, &format!("{w}x{h}"), &does, &hope]) };
    // (What the player can do about it: it was chosen, and goes on.)
    let note = if plan.beside && plan.hope != Sixty { format!("{note} {}", i18n::text("look.sixty.reconstruction_costs")) } else { note };
    Some(match would_say(plan.would, xiaohu_native_core::switch::on(WOULD)) {
        Some((key, what)) => format!("{note} {}", i18n::format(key, &[&what])),
        None => note,
    })
}

/// The sentence of the row for what would bring 60 within reach, and what it names. None: nothing is said, or the row says it already.
fn would_say(would: Option<Would>, asked: bool) -> Option<(&'static str, String)> {
    match would.filter(|_| asked)? {
        Would::NoReconstruction => None,
        Would::Part(percent) => Some(("look.sixty.would_part", percent.to_string())),
        Would::Picture(w, h) => Some(("look.sixty.would_picture", format!("{w}x{h}"))),
        Would::Extra(step) => Some(("look.sixty.would_extra", super::extra_fps::name(step).to_owned())),
        // (The text names nothing; the empty word fills no place.)
        Would::NoRays => Some(("look.sixty.would_rays", String::new())),
        Would::Closest(w, h) => Some(("look.sixty.would_closest", format!("{w}x{h}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::super::begin::{SIXTY, costs_less};
    use super::*;

    const GB: u64 = 1 << 30;

    /// With rays and nothing else chosen.
    fn here(card: &str, gb: u64, picture: (u32, u32)) -> Here<'_> {
        Here { card, memory: gb * GB, picture, scale: None, model: None, rays: true, reconstruction: false, rests: false, generates: false, fixed: Vec::new(), far: SIXTY_SET, rayless: false, extra: 0 }
    }

    fn value(plan: &Plan, variable: &str) -> Option<&'static str> {
        plan.rows.iter().find(|(of, _)| *of == variable).map(|(_, value)| *value)
    }

    #[test]
    fn sixty_by_the_card_and_the_picture() {
        const SIZES: [(u32, u32); 4] = [(1920, 1080), (2560, 1440), (3440, 1440), (3840, 2160)];
        let (q, b, p) = ("quality", "balanced", "performance");
        // The card, its GB, the model, whether rays go, and for each size how it is drawn and what comes of it.
        type Line = (&'static str, u64, Option<&'static str>, bool, [(&'static str, Hope); 4]);
        // (The launcher's test reads these lines, as they are written here: `scripts/tests/launcher-native.ps1`.)
        let table: [Line; 21] = [
            ("NVIDIA GeForce RTX 4070", 12, Some("k"), false, [(q, Sixty), (b, Sixty), (p, Near), (p, Below)]),
            ("NVIDIA GeForce RTX 5070 Ti", 16, Some("k"), false, [(q, Sixty), (b, Sixty), (p, Near), (p, Below)]),
            ("NVIDIA GeForce RTX 5080", 16, Some("k"), false, [(q, Sixty), (b, Sixty), (b, Sixty), (b, Near)]),
            ("NVIDIA GeForce RTX 5060 Ti", 16, Some("k"), false, [(b, Below), (b, Below), (p, Below), (p, Below)]),
            ("NVIDIA GeForce RTX 4080 Laptop GPU", 12, Some("k"), false, [(b, Below), (b, Below), (p, Below), (p, Below)]),
            ("NVIDIA GeForce RTX 5060 Ti", 8, Some("k"), true, [(b, Near), (p, Below), (p, Below), (p, Below)]),
            ("NVIDIA GeForce RTX 4060", 8, Some("k"), true, [(b, Below), (p, Below), (p, Below), (p, Below)]),
            ("NVIDIA GeForce RTX 3080", 10, Some("k"), false, [(q, Near), (b, Near), (p, Below), (p, Below)]),
            ("NVIDIA GeForce RTX 3070", 8, Some("k"), true, [(b, Near), (p, Below), (p, Below), (p, Below)]),
            ("NVIDIA GeForce RTX 2080 Ti", 11, Some("e"), true, [(b, Near), (p, Below), (p, Below), (p, Below)]),
            ("NVIDIA GeForce RTX 2060", 6, Some("e"), true, [(b, Below), (p, Below), (p, Below), (p, Below)]),
            ("AMD Radeon RX 9070 XT", 16, None, true, [(q, Near), (b, Near), (p, Near), (p, Below)]),
            ("AMD Radeon RX 9070", 16, None, true, [(q, Near), (b, Near), (p, Below), (p, Below)]),
            ("AMD Radeon RX 7900 XTX", 24, None, true, [(q, Near), (b, Near), (p, Below), (p, Below)]),
            ("AMD Radeon RX 7900 GRE", 16, None, true, [(b, Near), (p, Below), (p, Below), (p, Below)]),
            ("AMD Radeon RX 7800 XT", 16, None, true, [(b, Near), (p, Below), (p, Below), (p, Below)]),
            ("AMD Radeon RX 6950 XT", 16, None, true, [(b, Near), (p, Below), (p, Below), (p, Below)]),
            ("AMD Radeon RX 9060 XT", 16, None, true, [(b, Below), (p, Below), (p, Below), (p, Below)]),
            ("AMD Radeon RX 6700 XT", 12, None, true, [(b, Below), (p, Below), (p, Below), (p, Below)]),
            ("AMD Radeon RX 7600", 8, None, true, [(b, Below), (p, Below), (p, Below), (p, Below)]),
            ("AMD Radeon RX 7900M", 16, None, true, [(b, Below), (p, Below), (p, Below), (p, Below)]),
        ];
        for (card, gb, model, no_rays, of) in table {
            for (size, (drawn, hope)) in SIZES.into_iter().zip(of) {
                let at = format!("{card}, {gb} GB, {size:?}");
                let plan = plan(&here(card, gb, size)).expect(&at);
                assert_eq!((value(&plan, MODEL), value(&plan, SCALE), plan.hope), (model, Some(drawn), hope), "{at}");
                assert_eq!((value(&plan, RAYS), value(&plan, RECONSTRUCTION)), (no_rays.then_some("off"), None), "{at}");
                assert_eq!(value(&plan, FAR), Some(SIXTY_SET), "{at}");
                // Who holds the ticks with Reflex is left to the driver.
                assert_eq!(value(&plan, "XIAOHU_NATIVE_REFLEX_OWN_LEAD"), None, "{at}");
                // Performance and less stay everywhere, and so does everything that is said outside.
                assert_eq!(value(&super::plan(&Here { scale: Some(0.5), ..here(card, gb, size) }).unwrap(), SCALE), None, "{at}");
                assert!(super::plan(&Here { fixed: ALL.to_vec(), reconstruction: true, ..here(card, gb, size) }).unwrap().rows.is_empty(), "{at}");
            }
        }
        for card in ["NVIDIA GeForce GTX 1660 Ti", "NVIDIA GeForce GTX 1080", "AMD Radeon RX 5700 XT", "AMD Radeon(TM) Graphics", "Intel(R) Arc(TM) B580 Graphics", ""] {
            assert!(plan(&here(card, 8, SIZES[0])).is_none() && !offers(card), "{card}");
        }
        for card in ["NVIDIA GeForce RTX 5060", "NVIDIA GeForce RTX 4070", "NVIDIA GeForce RTX 3060", "NVIDIA GeForce RTX 2070 SUPER", "AMD Radeon RX 9070 XT", "AMD Radeon RX 7600M XT", "AMD Radeon RX 6600"] {
            assert!(offers(card), "{card}");
        }

        // A Radeon draws without rays, and it is said where they are off already too, so F1 cannot turn them on beside it. Who says them outside has them.
        for card in ["AMD Radeon RX 9070 XT", "AMD Radeon RX 9060 XT", "AMD Radeon RX 7800 XT", "AMD Radeon RX 6950 XT"] {
            for rays in [true, false] {
                assert_eq!(value(&plan(&Here { rays, ..here(card, 16, SIZES[0]) }).unwrap(), RAYS), Some("off"), "{card}, rays {rays}");
            }
            let outside = plan(&Here { fixed: vec![RAYS], ..here(card, 16, SIZES[0]) }).unwrap();
            assert_eq!((value(&outside, RAYS), outside.hope), (None, Below), "{card}");
        }
        assert_eq!(value(&plan(&Here { rays: false, ..here("NVIDIA GeForce RTX 3070", 8, SIZES[0]) }).unwrap(), RAYS), None);
        // FSR 3.1 on an RX 6000 and 7000 alone, and not where somebody has named a version.
        for (card, older) in [("AMD Radeon RX 6600", Some("1")), ("AMD Radeon RX 7600M XT", Some("1")), ("AMD Radeon RX 9060 XT", None), ("AMD Radeon RX 9070 XT", None), ("NVIDIA GeForce RTX 4070", None)] {
            assert_eq!(value(&plan(&here(card, 16, SIZES[0])).unwrap(), OLDER_FSR), older, "{card}");
            assert_eq!(value(&plan(&Here { fixed: vec![OLDER_FSR], ..here(card, 16, SIZES[0]) }).unwrap(), OLDER_FSR), None, "{card}");
        }
        // Told only where AMD's library is there and makes the pictures; all the rest always.
        assert_eq!([true, false].map(|fsr| is_told(OLDER_FSR, fsr)), [true, false]);
        assert!(ALL.into_iter().filter(|name| *name != OLDER_FSR).all(|name| is_told(name, false)));

        let said = |version: &'static str| Some(std::ffi::OsStr::new(version));
        assert_eq!([(None, false), (said(""), false), (said("4"), false), (said("auto"), false), (None, true)].map(|(version, own)| fsr_is_chosen(version, own)), [false, false, true, true, true]);

        // An RTX 40 or 50 of more than 8 GB at 2560x1440 gets what it gets without the switch, whatever is chosen.
        for card in ["NVIDIA GeForce RTX 4070", "NVIDIA GeForce RTX 4090", "NVIDIA GeForce RTX 5060 Ti", "NVIDIA GeForce RTX 4080 Laptop GPU"] {
            for scale in [None, Some(1.0), Some(0.77), Some(2.0 / 3.0), Some(0.6), Some(0.58), Some(0.5), Some(1.0 / 3.0)] {
                for model in [None, Some(13.0), Some(11.0), Some(5.0)] {
                    for (rays, generates) in [(true, false), (true, true), (false, false), (false, true)] {
                        let plan = plan(&Here { scale, model, rays, generates, ..here(card, 16, SIZES[1]) }).unwrap();
                        let before: Vec<_> = SIXTY.iter().copied().filter(|(variable, _)| !costs_less(variable, scale, model)).collect();
                        assert_eq!(plan.rows, before, "{card}, {scale:?}, {model:?}, rays {rays}, generated {generates}");
                        // So it is with Ray Reconstruction, which goes on as it did.
                        let beside = super::plan(&Here { scale, model, rays, generates, reconstruction: true, ..here(card, 16, SIZES[1]) }).unwrap();
                        assert_eq!((beside.rows, beside.step, beside.beside), (before, BALANCED, rays), "{card}");
                    }
                }
            }
        }

        // Ray Reconstruction goes on where the card has time for it at Performance, and the picture is as much smaller; else it rests.
        let with = |card, gb, size, rests| {
            let plan = plan(&Here { reconstruction: true, rests, ..here(card, gb, size) }).unwrap();
            (value(&plan, SCALE).unwrap(), value(&plan, RECONSTRUCTION), plan.hope)
        };
        assert_eq!(with("NVIDIA GeForce RTX 4070", 12, SIZES[1], false), (b, None, Below));
        assert_eq!(with("NVIDIA GeForce RTX 4070", 12, SIZES[0], false), (b, None, Sixty));
        assert_eq!(with("NVIDIA GeForce RTX 4070", 12, SIZES[1], true), (b, Some("0"), Sixty));
        assert_eq!(with("NVIDIA GeForce RTX 4070", 12, SIZES[2], false), (p, Some("0"), Near));
        assert_eq!(with("NVIDIA GeForce RTX 5080", 16, SIZES[1], false), (b, None, Sixty));
        assert_eq!(with("NVIDIA GeForce RTX 5080", 16, SIZES[3], false), (p, None, Near));
        assert_eq!(with("NVIDIA GeForce RTX 5060 Ti", 8, SIZES[1], false), (p, Some("0"), Below));
        // Without rays it makes no picture, and stays as it is.
        assert_eq!(plan(&Here { reconstruction: true, rays: false, ..here("NVIDIA GeForce RTX 4070", 12, SIZES[1]) }).unwrap().rows, SIXTY);

        // Who had the button before the table keeps the rays and the Ray Reconstruction he chose; an older card's owner never had it.
        assert_eq!(["NVIDIA GeForce RTX 4060", "NVIDIA GeForce RTX 5070", "NVIDIA GeForce RTX 3070"].map(|card| as_promised(card, true, true, false)), [vec![RAYS, RECONSTRUCTION], vec![RAYS, RECONSTRUCTION], vec![]]);
        assert_eq!((as_promised("NVIDIA GeForce RTX 4060", false, true, true), as_promised("NVIDIA GeForce RTX 4060", true, true, true)), (vec![], vec![RAYS]));
        for (card, gb, size) in [("NVIDIA GeForce RTX 5060 Ti", 8, SIZES[1]), ("NVIDIA GeForce RTX 4070", 12, SIZES[2])] {
            let plan = plan(&Here { reconstruction: true, fixed: as_promised(card, true, true, false), ..here(card, gb, size) }).unwrap();
            assert_eq!((value(&plan, RAYS), value(&plan, RECONSTRUCTION), value(&plan, SCALE), plan.beside, plan.hope), (None, None, Some(p), true, Below), "{card}");
        }

        // It never draws more of the width than was chosen, and no more than Balanced beside generated pictures.
        let chosen = |scale, generates| value(&plan(&Here { scale: Some(scale), generates, ..here("NVIDIA GeForce RTX 4070", 12, SIZES[0]) }).unwrap(), SCALE);
        assert_eq!([chosen(0.58, false), chosen(2.0 / 3.0, false), chosen(0.77, false), chosen(1.0, false), chosen(0.77, true)], [None, None, Some(q), Some(q), Some(b)]);
        for (card, gb, model, ..) in table {
            for size in SIZES {
                for part in [1.0, 0.77, 2.0 / 3.0, 0.62, 0.58, 0.55, 0.5, 0.4, 1.0 / 3.0] {
                    let plan = plan(&Here { scale: Some(part), reconstruction: true, ..here(card, gb, size) }).unwrap();
                    let drawn = value(&plan, SCALE).map_or(part, |word| STEPS.iter().find(|s| s.0 == word).unwrap().1);
                    assert!(drawn <= part && drawn <= plan.step, "{card}, {size:?}: {part} is {drawn}");
                    // Model E is never made dearer.
                    let with_e = super::plan(&Here { model: Some(5.0), ..here(card, gb, size) }).unwrap();
                    assert_eq!(value(&with_e, MODEL), None, "{card}, whose own is {model:?}");
                    // Nor is the word "faster", which is that model or a lighter one; "sharper" gives way as a letter does.
                    let with_faster = super::plan(&Here { model: Some(100.0), ..here(card, gb, size) }).unwrap();
                    assert_eq!(value(&with_faster, MODEL), None, "{card}, whose own is {model:?}");
                    let with_sharper = super::plan(&Here { model: Some(101.0), ..here(card, gb, size) }).unwrap();
                    assert_eq!(value(&with_sharper, MODEL), model, "{card}");
                }
            }
        }
        assert_eq!(plan(&Here { generates: true, ..here("NVIDIA GeForce RTX 4070", 12, SIZES[0]) }).unwrap().hope, Near);
        assert_eq!(plan(&Here { rays: false, ..here("NVIDIA GeForce RTX 4070", 12, SIZES[0]) }).unwrap().hope, Sixty);

        // With `XIAOHU_NATIVE_FPS60_SMALL_SOONER=1` it says both sets of "Simpler far things" on every card, and nothing else is another; who says a set
        // outside has that one.
        assert_eq!([far_set(false), far_set(true)], [SIXTY_SET, "3"]);
        for (card, gb, ..) in table {
            for size in SIZES {
                let (one, both) = (plan(&here(card, gb, size)).unwrap(), plan(&Here { far: far_set(true), ..here(card, gb, size) }).unwrap());
                assert_eq!((value(&one, FAR), value(&both, FAR)), (Some(SIXTY_SET), Some("3")), "{card}, {size:?}");
                let but_far = |plan: &Plan| plan.rows.iter().copied().filter(|(variable, _)| *variable != FAR).collect::<Vec<_>>();
                assert_eq!((but_far(&one), one.hope, one.step), (but_far(&both), both.hope, both.step), "{card}, {size:?}");
                assert_eq!(value(&plan(&Here { far: far_set(true), fixed: vec![FAR], ..here(card, gb, size) }).unwrap(), FAR), None, "{card}, {size:?}");
            }
        }

        // Without rays, whether it takes them or the player has none, what belongs to such a picture goes with it, and with rays nothing of it. Not all on a
        // Radeon. Nothing is said before a run has shown it, but where all is asked for.
        let all = |card, gb, rays, fixed| plan(&Here { rays, fixed, rayless: true, ..here(card, gb, SIZES[1]) }).unwrap();
        assert!(all("NVIDIA GeForce RTX 4070", 12, true, vec![]).besides.is_empty());
        for of in [all("NVIDIA GeForce RTX 4070", 12, false, vec![]), all("NVIDIA GeForce RTX 3060 Ti", 8, true, vec![]), all("NVIDIA GeForce RTX 3060 Ti", 8, false, vec![])] {
            assert_eq!(of.besides, WITHOUT_RAYS.map(|one| one.0), "{}", of.card);
        }
        // Who turned the rays on beside it, or outside, has them, and nothing that is for a picture without.
        assert!(all("NVIDIA GeForce RTX 3060 Ti", 8, true, vec![RAYS]).besides.is_empty());
        let radeon = all("AMD Radeon RX 7800 XT", 16, true, vec![]).besides;
        assert!(radeon.contains(&"XIAOHU_NATIVE_ROOM_BY_SIGHT") && !WITHOUT_RAYS.iter().any(|one| one.1 && radeon.contains(&one.0)));
        let shown: Vec<_> = WITHOUT_RAYS.iter().filter(|one| one.2).map(|one| one.0).collect();
        assert_eq!(plan(&Here { rays: false, ..here("NVIDIA GeForce RTX 4070", 12, SIZES[1]) }).unwrap().besides, shown);
        // They are switches the log can name, none of them is a row, and the smaller memory never goes without what it needs.
        assert!(WITHOUT_RAYS.iter().all(|one| !ALL.contains(&one.0) && one.0.starts_with("XIAOHU_NATIVE_")));
        let is_shown = |name: &str| WITHOUT_RAYS.iter().any(|one| one.0 == name && one.2);
        assert!(!is_shown("XIAOHU_NATIVE_RAYLESS_SMALL") || is_shown("XIAOHU_NATIVE_PC_HITS_REST"));
        assert!(!is_shown("XIAOHU_NATIVE_PC_SORTS_REST") || is_shown("XIAOHU_NATIVE_PC_HITS_REST"));

        // Where it stays below 60, what would bring them within reach by the same table: a smaller picture of the same shape, the largest that does.
        let would = |card, gb, size| would_reach(&here(card, gb, size));
        assert_eq!(SIZES.map(|size| would("NVIDIA GeForce RTX 4070", 12, size)), [None, None, None, Some(Would::Picture(2560, 1440))]);
        assert_eq!(SIZES.map(|size| would("NVIDIA GeForce RTX 3080", 10, size)), [None, None, Some(Would::Picture(2560, 1080)), Some(Would::Picture(2560, 1440))]);
        assert_eq!(SIZES.map(|size| would("NVIDIA GeForce RTX 5060 Ti", 8, size)), [None, Some(Would::Picture(1920, 1080)), Some(Would::Picture(2560, 1080)), Some(Would::Picture(1920, 1080))]);
        assert_eq!(SIZES.map(|size| would("AMD Radeon RX 9070 XT", 16, size)), [None, None, None, Some(Would::Picture(2560, 1440))]);
        // A card that the table has below 60 at every size is promised nothing and told where it comes closest; one that has them is told nothing.
        let closest = [None, Some(Would::Closest(1920, 1080)), Some(Would::Closest(2560, 1080)), Some(Would::Closest(1920, 1080))];
        for card in ["NVIDIA GeForce RTX 4060", "NVIDIA GeForce RTX 3060 Ti", "NVIDIA GeForce RTX 2060", "AMD Radeon RX 7600", "NVIDIA GeForce RTX 4080 Laptop GPU"] {
            assert_eq!(SIZES.map(|size| would(card, 8, size)), closest, "{card}");
        }
        assert_eq!(SIZES.map(|size| would("NVIDIA GeForce RTX 5080", 16, size)), [None; 4]);
        // A card that keeps its rays and has 60 only without them is told so, where no smaller picture does it; one that has none is not.
        assert_eq!(SIZES.map(|size| would("NVIDIA GeForce RTX 5060 Ti", 16, size)), [Some(Would::NoRays), closest[1], closest[2], closest[3]]);
        assert_eq!([0, 1].map(|at| would_reach(&Here { rays: false, ..here("NVIDIA GeForce RTX 5060 Ti", 16, SIZES[at]) })), [None, Some(Would::Picture(1920, 1080))]);
        assert_eq!(would_say(Some(Would::NoRays), true), Some(("look.sixty.would_rays", String::new())));
        // Ray Reconstruction that stays on is named first, where the card has 60 without it; else a smaller picture, reckoned without it.
        let beside = |card, gb, size| would_reach(&Here { reconstruction: true, fixed: as_promised(card, true, true, false), ..here(card, gb, size) });
        assert_eq!(beside("NVIDIA GeForce RTX 4070", 12, SIZES[1]), Some(Would::NoReconstruction));
        assert_eq!(beside("NVIDIA GeForce RTX 4070", 12, SIZES[3]), Some(Would::Picture(2560, 1440)));
        // More of the width than Performance, said outside: Performance is named before a smaller picture.
        let whole = Here { scale: Some(1.0), fixed: vec![SCALE], ..here("NVIDIA GeForce RTX 4070", 12, SIZES[2]) };
        assert_eq!((plan(&whole).unwrap().hope, would_reach(&whole)), (Below, Some(Would::Part(50))));
        // A step of "Extra fps" is named first where it does it, by what was measured on that card alone; with it on its time is counted, once.
        let quality = Here { scale: Some(2.0 / 3.0), fixed: vec![SCALE], ..here("NVIDIA GeForce RTX 4070", 12, SIZES[1]) };
        assert_eq!((plan(&quality).unwrap().hope, would_reach(&quality)), (Below, Some(Would::Extra(1))));
        for extra in [1, 2] {
            let with = Here { extra, ..quality.clone() };
            assert_eq!((plan(&with).unwrap().hope, would_reach(&with)), (Near, None), "{extra}");
            assert_eq!(plan(&with).unwrap().rows, plan(&quality).unwrap().rows, "{extra}");
        }
        // Not where the model is the player's own choice, and not on a card nobody has measured it on.
        for other in [Here { fixed: vec![SCALE, MODEL], ..quality.clone() }, Here { card: "NVIDIA GeForce RTX 5070", ..quality.clone() }] {
            assert_eq!(would_reach(&other), Some(Would::Part(50)), "{}", other.card);
        }
        assert_eq!(would_say(Some(Would::Extra(1)), true), Some(("look.sixty.would_extra", super::super::extra_fps::name(1).to_owned())));
        // What is named is smaller, of the same shape, and has 60 within reach by the table; nothing is named where the plan has them.
        for (card, gb, ..) in table {
            for size in SIZES.into_iter().chain([(5120, 1440), (2560, 1600), (5120, 2160), (1280, 720)]) {
                let (now, would) = (plan(&here(card, gb, size)).unwrap(), would(card, gb, size));
                assert!(now.hope == Below || would.is_none(), "{card}, {size:?}");
                if let Some(Would::Picture(w, h)) = would {
                    assert!(w * h < size.0 * size.1 && (f64::from(w) / f64::from(h) - f64::from(size.0) / f64::from(size.1)).abs() < 0.03, "{card}, {size:?}: {w}x{h}");
                    assert_ne!(plan(&here(card, gb, (w, h))).unwrap().hope, Below, "{card}, {size:?}: {w}x{h}");
                }
            }
        }
        assert_eq!(smaller_pictures((3840, 2160)).collect::<Vec<_>>(), [(2560, 1440), (1920, 1080)]);
        assert_eq!(smaller_pictures((3440, 1440)).collect::<Vec<_>>(), [(2560, 1080)]);
        assert_eq!(smaller_pictures((1920, 1080)).count() + smaller_pictures((1234, 999)).count(), 0);
        // The row says it only when asked, and not what it says already.
        assert_eq!(would_say(Some(Would::Picture(2560, 1440)), true), Some(("look.sixty.would_picture", "2560x1440".to_owned())));
        assert_eq!(would_say(Some(Would::Part(50)), true), Some(("look.sixty.would_part", "50".to_owned())));
        assert_eq!(would_say(Some(Would::Closest(1920, 1080)), true), Some(("look.sixty.would_closest", "1920x1080".to_owned())));
        assert_eq!([would_say(Some(Would::Picture(2560, 1440)), false), would_say(Some(Would::NoReconstruction), true), would_say(None, true)], [None, None, None]);

        // It counts by itself, and says words that the settings have.
        assert_eq!([None, Some(""), Some("0"), Some("off"), Some("1"), Some(" Small ")].map(meant), [Said::ByItself, Said::ByItself, Said::Off, Said::Off, Said::On, Said::Small]);
        for (variable, word, number) in [(RAYS, "off", 0.0), (MODEL, "k", 11.0), (MODEL, "e", 5.0), (SCALE, STEPS[0].0, STEPS[0].1), (SCALE, STEPS[1].0, STEPS[1].1), (SCALE, STEPS[2].0, STEPS[2].1)] {
            let setting = xiaohu_native_game::settings::SETTINGS.iter().find(|s| s.env == Some(variable)).unwrap();
            assert_eq!(setting.choices.iter().find(|c| c.text == word).map(|c| c.value), Some(number), "{variable}");
        }
        let texts = ["note", "model", "size", "far", "rays", "reconstruction", "reconstruction_costs", "hope_yes", "hope_near", "hope_no", "radeon", "radeon_near", "radeon_below", "left_out", "fsr", "would_part", "would_extra", "would_picture", "would_rays", "would_closest"].map(|end| format!("look.sixty.{end}"));
        for key in texts.iter().map(String::as_str).chain(["look.start.fps60_clever.about", "advice.fps60.card_clever"]) {
            assert!(i18n::lookup(key).is_some(), "{key}");
        }
    }
}
