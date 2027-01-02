//! Rows of the menu's own file that a part of this program reads when it begins, from the variable that is its switch: the menu's file says it unless
//! somebody has said it outside. They count from the next start on.
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use super::card_sets::{self, May, Situation};

/// The rows, the variables, and what the variable gets for a value of the row where that is another text.
const ROWS: &[(&str, &str, &[(&str, &str)])] = &[
    ("hdr_paper_white", "XIAOHU_NATIVE_HDR_PAPER_WHITE", &[]),
    ("hdr_max_nits", "XIAOHU_NATIVE_HDR_MAX_NITS", &[]),
    ("perf_overlay", "XIAOHU_NATIVE_PERF_OVERLAY", &[]),
    ("cutscene_bars", "XIAOHU_NATIVE_CUTSCENE_BARS", &[]),
    ("aniso", "XIAOHU_NATIVE_ANISO", &[]),
    ("tearing", "XIAOHU_NATIVE_NO_TEARING", &[("0", "1"), ("1", "0")]),
    // (The row says whether there is grain, the switch whether there is none: `crate::engine::effects`.)
    ("film_grain", "XIAOHU_NATIVE_NO_FILM_GRAIN", &[("0", "1"), ("1", "0")]),
    ("achievements", "XIAOHU_NATIVE_ACHIEVEMENTS", &[]),
    ("pause_entries", "XIAOHU_NATIVE_PAUSE_ENTRIES", &[]),
    ("phone_photos", "XIAOHU_NATIVE_PHONE_PHOTOS", &[]),
    ("photo_mode", crate::scene::photo::SWITCH, &[]),
    ("record_guard", "XIAOHU_NATIVE_RECORD_GUARD", &[]),
    ("recording_threads", "XIAOHU_NATIVE_SUBRENDER_WORKERS", &[("title", "5")]),
    ("light_halves", crate::engine::light_halves::SWITCH, &[]),
    ("second_queue", "XIAOHU_NATIVE_SECOND_QUEUE", &[]),
    ("rt_faster", "XIAOHU_NATIVE_RT_FASTER", &[]),
    (RAYLESS, crate::engine::parts::RAYLESS_LIGHT, &[]),
    ("eight_gb", "XIAOHU_NATIVE_EIGHT_GB_MODE", &[]),
    ("faster_rays", crate::render::faster_rays::SWITCH, &[]),
    ("leaner_objects", crate::render::leaner_objects::SWITCH, &[]),
    ("sharp_at_speed", "XIAOHU_NATIVE_SHARP_AT_SPEED", &[]),
    ("far_detail", "XIAOHU_NATIVE_FAR_DETAIL", &[]),
    ("shorter_waits", "XIAOHU_NATIVE_PC_RENDER_RELATIVES", &[]),
    ("stream_budget", "XIAOHU_NATIVE_STREAM_BUDGET_MB", &[]),
    ("texture_store", "XIAOHU_NATIVE_DSTORAGE_CACHE_GB", &[]),
    ("more_shaders", "XIAOHU_NATIVE_PC_RENDER_AHEAD_COMPLETE", &[]),
    ("prompts", "XIAOHU_NATIVE_PROMPTS", &[]),
    ("pc_controls", "XIAOHU_NATIVE_PC_CONTROLS", &[]),
    ("dualsense", "XIAOHU_NATIVE_DUALSENSE", &[]),
    ("ds_triggers", "XIAOHU_NATIVE_DS_TRIGGERS", &[]),
    ("ds_haptics", "XIAOHU_NATIVE_DS_HAPTICS", &[]),
    ("map_key_speed", "XIAOHU_NATIVE_KEY_STICK_MENU", &[]),
    ("picture_grade", "XIAOHU_NATIVE_PICTURE_GRADE", &[]),
    ("deband", "XIAOHU_NATIVE_DEBAND", &[]),
    ("far_car_shadows", crate::engine::mends::FAR_CAR_SHADOWS, &[]),
    ("fg_backend", "XIAOHU_NATIVE_FG_BACKEND", &[("auto", ""), ("ngx", ""), ("xiaohu-native", "ngx")]),
];

/// The choice "60 fps" (`XIAOHU_NATIVE_FPS60`, the row `fps60`; off by itself): what it says for one start on an RTX 4070 at 2560x1440; by itself it goes by
/// the card and the picture ([`super::sixty`]). Nothing of it is written into the player's files, so without it every row is again as it was. The window's
/// size, frame generation and Reflex itself stay as they are, and here ray tracing too. What costs less already stays too ([`costs_less`]).
/// Until 4.3.0 our own lead with Reflex (`XIAOHU_NATIVE_REFLEX_OWN_LEAD`) was of it: on 1 Jan 2027 it was slower where the card does not stand (60.0 and 57.8 frames
/// a second, parked), not settled in the city, and the controls answered 3 to 7 ms later. Who holds the ticks is left to the row "Reflex timing" ([`TIMING`]).
pub(super) const SIXTY: &[(&str, &str)] = &[(MODEL, "k"), (SCALE, "balanced"), ("XIAOHU_NATIVE_OPTIMISED", SIXTY_SET)];
pub(super) const MODEL: &str = "XIAOHU_NATIVE_DLSS_PRESET";
pub(super) const SCALE: &str = "XIAOHU_NATIVE_UPSCALER_SCALE";
/// Which set of "Simpler far things" it takes: `1` (trees and fog too) or `2` (those stay, small things go sooner).
pub(super) const SIXTY_SET: &str = "1";

/// `XIAOHU_NATIVE_FPS60_SHARP=1`, off by itself: where a DLSS model makes the pictures, and not Ray Reconstruction, "60 fps" draws them at Quality and takes
/// the set that leaves trees and fog alone. Model K takes about 1.1 ms for either size at 2560x1440, the world 1.4 ms more (RTX 4070); low trees
/// and fog had given 0.03 ms in the city.
static SHARP: AtomicBool = AtomicBool::new(false);
const FAR: &str = "XIAOHU_NATIVE_OPTIMISED";

/// What the variable gets then, in the place of `value`.
fn sharper(variable: &str, value: &'static str) -> &'static str {
    match variable {
        SCALE => "quality",
        FAR => "2",
        _ => value,
    }
}

/// Whether so large a part of the width is no more than that.
fn is_quality_or_less(scale: Option<f64>) -> bool {
    scale.is_some_and(|part| part <= 0.671)
}

/// The most of the width it gives the render scale by itself, in percent. (The bar goes on past that: who moves it has chosen, `sixty_own.rs`.)
pub(in crate::panels::f1) fn sixty_ends_at() -> u32 {
    super::sixty::ends_at().unwrap_or(if SHARP.load(Relaxed) { 67 } else { 58 })
}

/// Where Ray Reconstruction makes the pictures there is no DLSS model beside it, so the K of "60 fps" does nothing: an RTX 5070 took 3.8 ms a frame for it at
/// 2560x1440 (Quality), and 1.1 for K. With `XIAOHU_NATIVE_FPS60_RR_RESTS=1` it rests while "60 fps" is on; off by itself, and the log says what it costs.
pub(super) const RECONSTRUCTION: &str = "XIAOHU_NATIVE_RR";
static RESTS: AtomicBool = AtomicBool::new(false);

/// What becomes of Ray Reconstruction beside "60 fps".
#[derive(Clone, Copy, Debug, PartialEq)]
enum Beside {
    /// The player does not have it on.
    NotThere,
    /// It goes on, and costs what K would have saved.
    GoesOn,
    Rests,
}

/// `outside`: what a variable of the player's or the launcher's says of it, which goes before all of this.
fn beside_sixty(wanted: bool, rests: bool, outside: bool) -> Beside {
    match (wanted, rests && !outside) {
        (false, _) => Beside::NotThere,
        (true, false) => Beside::GoesOn,
        (true, true) => Beside::Rests,
    }
}

/// Whether what the player or the launcher chose costs the card no more than what "60 fps" would put in its place. `scale`: the part of the width that is
/// drawn. `model`: DLSS's, by its number.
pub(super) fn costs_less(variable: &str, scale: Option<f64>, model: Option<f64>) -> bool {
    /// Balanced, and model E: on older cards K takes much longer than that one. The word `faster` too: it is K at the most, and E where the card has K.
    const BALANCED: f64 = 0.58;
    const E: f64 = 5.0;
    match variable {
        SCALE => scale.is_some_and(|part| part <= BALANCED),
        MODEL => model == Some(E) || model == Some(f64::from(crate::render::dlss::FASTER)),
        _ => false,
    }
}

/// Whether "60 fps" is for the card that draws: every RTX and every Radeon RX 6000, 7000 and 9000 has a row in the table of [`super::sixty`]; without that
/// (`clever`) an RTX 40 or 50 alone.
static FITS: OnceLock<bool> = OnceLock::new();

fn fits(card: Option<&str>, clever: bool) -> bool {
    card.is_some_and(if clever { super::sixty::is_for } else { crate::render::is_rtx_40_or_50 })
}

pub(crate) fn sixty_fits() -> bool {
    *FITS.get_or_init(|| fits(crate::render::card_to_be().map(|(_, name, _)| name).as_deref(), super::sixty::is_clever()))
}

/// Whether the row "Shorter shader waits" is for the card that will draw: every one but a Radeon. (AMD's compiler makes nothing more ahead for it, see
/// `crate::render`'s `relative.rs`, and nobody has tried the rest there.)
pub(crate) fn waits_fit() -> bool {
    static HERE: OnceLock<bool> = OnceLock::new();
    *HERE.get_or_init(|| !matches!(crate::render::first_card(), Some((0x1002, _))))
}

/// Rows of the menu's own file whose switch is asked for while the settings are read, so before [`rows`].
const EARLY: &[(&str, &str)] = &[
    ("optimised", "XIAOHU_NATIVE_OPTIMISED"),
    (TIMING, crate::render::reflex::TIMING),
    ("crisp_shadows", crate::engine::crisp_shadows::SWITCH),
];

/// "60 fps" counts in this run.
static SIXTY_ON: AtomicBool = AtomicBool::new(false);

/// Whether "60 fps" says what this variable is in this run: the menu shows its row with a line that says so. No more once the player has changed the row
/// himself ([`super::sixty_own`]): it is his then.
pub(crate) fn of_sixty(variable: &str) -> bool {
    if super::sixty_own::has_let_go(variable) {
        return false;
    }
    if super::sixty::is_clever() {
        return SIXTY_ON.load(Relaxed) && super::sixty::says(variable);
    }
    SIXTY_ON.load(Relaxed) && (SIXTY.iter().any(|(of, _)| *of == variable) || (variable == RECONSTRUCTION && RESTS.load(Relaxed)))
}

/// Whether "60 fps" counts in this run, whatever was clicked since it began.
pub(crate) fn sixty_runs() -> bool {
    SIXTY_ON.load(Relaxed)
}

/// Whether "60 fps" is chosen: the variable goes before the menu's file.
fn is_sixty(outside: Option<&str>, kept: Option<&str>) -> bool {
    let said = outside.filter(|v| !v.trim().is_empty()).or(kept).unwrap_or_default();
    ["1", "on", "true", "yes"].contains(&said.trim().to_ascii_lowercase().as_str())
}

/// The last run lost a Radeon with "60 fps" on, so it is off since this start.
static SIXTY_LEFT_OUT: AtomicBool = AtomicBool::new(false);

/// Of these rows, those whose switch chooses the programs that pipelines are made with: what is compiled before play has to be what play draws with.
const CHOOSE_PROGRAMS: [&str; 8] = [
    crate::render::faster_rays::SWITCH,
    crate::render::faster_rays::SUN,
    "XIAOHU_NATIVE_LIGHT_FORMS",
    "XIAOHU_NATIVE_SKIP_HIDDEN",
    crate::render::leaner_objects::SWITCH,
    "XIAOHU_NATIVE_PAIR_PACK",
    "XIAOHU_NATIVE_MESH_TRIM",
    "XIAOHU_NATIVE_WIDE_PAIRS",
];

/// The betas that are on where nobody chose since 4.2.3, each on the PCs [`is_by_itself`] says. Either choice of the player's is written into the menu's file. (Until
/// 4.2.2 an Off left no line there. So an Off from then cannot be told from a row nobody ever touched, and is an On now, until the player chooses again.)
///
/// "Simpler far things" is one of them since 4.2.4, with "Small things sooner" (54.4 to 58.4 frames a second in a drive through the city on an RTX 4070):
/// [`simpler_by_itself`].
///
/// "Better light without ray tracing" is with them so that either choice of the player's is kept, and is on by itself once
/// `crate::engine::parts::RAYLESS_LIGHT_BY_ITSELF` says so: not yet.
///
/// "Extra fps" since 4.3.1, with "Faster" since 4.3.3 ("Fastest" until 4.3.2), on NVIDIA's cards alone ([`extra_by_itself`]).
///
/// "Reflex timing" since 4.3.1, with "More fps" on NVIDIA's cards.
pub(crate) const BY_THEMSELVES: [&str; 8] = ["more_shaders", "faster_rays", "shorter_waits", "light_halves", SIMPLER, RAYLESS, super::extra_fps::ROW, TIMING];

/// The row "Reflex timing": more frames, or NVIDIA's own sleep with the quickest controls. (Until 4.3.0 it was "Our own lead (Reflex)", Off and On.
/// An Off of then left no line in the file, so it is not known, and is "More fps" now.)
pub(crate) const TIMING: &str = "reflex_own_lead";

/// The row "Better light without ray tracing": four parts of the light estimate together (`crate::engine::parts`, `RAYLESS_LIGHT`). With ray tracing on it
/// does nothing, chosen or not, so it does not change with the row for rays.
pub(crate) const RAYLESS: &str = "rayless_light";

/// The row "Simpler far things".
pub(crate) const SIMPLER: &str = "optimised";

/// What such a row is where it is on by itself.
pub(crate) fn value_by_itself(row: &str) -> &'static str {
    match row {
        SIMPLER => "2",
        super::extra_fps::ROW => super::extra_fps::ITS_STEP,
        _ => "1",
    }
}

/// Whether "Small things sooner" is on in this run where nobody chose: known once [`before_settings`] has read what the player has.
static SIMPLER_HERE: AtomicBool = AtomicBool::new(false);

/// Who chose the best picture, or more of what is far, does not get less of it without a word: `preset` is the menu's "Picture preset", `farther` whether a
/// row or a switch for more detail far away is on.
fn simpler_by_itself(preset: Option<&str>, farther: bool) -> bool {
    !farther && !preset.is_some_and(|name| ["veryhigh", "max", "pro", "photo"].contains(&name.trim()))
}

/// Whether "Extra fps" is on where nobody chose: on NVIDIA's cards alone (on others "Faster" does nothing), and not for who chose the best picture or more of
/// what is far, as [`simpler_by_itself`] has it. Known once [`before_settings`] has read what the player has.
pub(super) fn extra_by_itself() -> bool {
    extra_by_itself_on(nvidia_draws(), SIMPLER_HERE.load(Relaxed))
}

fn extra_by_itself_on(nvidia: bool, simpler: bool) -> bool {
    nvidia && super::extra_fps::BY_ITSELF && simpler
}

/// What [`is_by_itself`] goes by.
#[derive(Clone, Copy, Debug)]
struct Here {
    nvidia: bool,
    radeon: bool,
    /// 16 GB of memory or less.
    little_memory: bool,
    wine: bool,
}

/// Whether the row is on on such a PC where nobody chose.
fn is_by_itself(row: &str, here: Here) -> bool {
    match row {
        "more_shaders" => here.nvidia && !here.little_memory,
        // (Without rays it does nothing, chosen or not: `crate::render`'s `faster_rays.rs` asks. So this row does not change with the one for rays.)
        "faster_rays" => here.nvidia,
        "shorter_waits" => !here.radeon && !here.wine,
        "light_halves" => crate::engine::light_halves::BY_ITSELF,
        RAYLESS => crate::engine::parts::RAYLESS_LIGHT_BY_ITSELF,
        SIMPLER => SIMPLER_HERE.load(Relaxed),
        super::extra_fps::ROW => extra_by_itself_on(here.nvidia, SIMPLER_HERE.load(Relaxed)),
        TIMING => here.nvidia,
        _ => false,
    }
}

/// The same for this PC, once it is known which card the player chose. (`apps/start` has the rule for "Faster ray tracing on NVIDIA" too: `native.rs`,
/// `faster_rays`.)
pub(crate) fn by_itself(row: &str) -> bool {
    static HERE: OnceLock<Here> = OnceLock::new();
    let here = || Here { nvidia: nvidia_draws(), radeon: !waits_fit(), little_memory: crate::system::ram::is_careful(), wine: crate::panels::on_wine() };
    BY_THEMSELVES.contains(&row) && is_by_itself(row, *HERE.get_or_init(here))
}

/// `XIAOHU_NATIVE_ANISO_BY_CARD=1` (off by itself): where nobody chose the row "Anisotropic filtering", a card that reads textures slowly takes 8 samples on
/// slanted surfaces and not 16. (16 against the title's own cost an RTX 4070 0.6 ms on 29 Dec 2026, by one run each. What 8 saves nobody has measured.)
/// What the row is by itself then. The same on every card of NVIDIA's where our own defaults are lean ([`super::own_defaults`]).
pub(crate) fn aniso_by_itself() -> Option<&'static str> {
    static HERE: OnceLock<Option<&'static str>> = OnceLock::new();
    *HERE.get_or_init(|| {
        let (_, name, _) = crate::render::card_to_be()?;
        let slow = xiaohu_native_core::switch::on("XIAOHU_NATIVE_ANISO_BY_CARD") && crate::render::reads_slowly(&name);
        if slow { Some("8") } else { super::own_defaults::samples(&name) }
    })
}

/// The variable of a row.
#[cfg(test)]
pub(crate) fn variable_of(row: &str) -> Option<&'static str> {
    ROWS.iter().find(|r| r.0 == row).map(|r| r.1).or_else(|| EARLY.iter().find(|r| r.0 == row).map(|r| r.1)).or_else(|| (row == super::extra_fps::ROW).then_some(super::extra_fps::SWITCH))
}

/// Whether "60 fps" will take the rays away in the game, as [`before_settings`] finds it there. Writes nothing.
fn sixty_takes_the_rays(settings: &Path) -> bool {
    let outside = std::env::var("XIAOHU_NATIVE_FPS60").ok();
    is_sixty(outside.as_deref(), super::super::menu_value(settings, "fps60").as_deref())
        && super::sixty::is_clever()
        && super::sixty::find(settings).is_some()
        && super::sixty::says(super::sixty::RAYS)
}

/// For the process that only compiles, before it opens the card: [`CHOOSE_PROGRAMS`], and whether the game will have rays. Writes nothing.
pub(crate) fn before_compiling(settings: &Path) {
    let kept = super::super::menu_values(settings);
    for (i, &(row, variable, _)) in ROWS.iter().enumerate().filter(|(_, row)| CHOOSE_PROGRAMS.contains(&row.1)) {
        match kept.get(row) {
            Some(value) => give(variable, &said(i, value), &format!("{row} is kept")),
            None if by_itself(row) => give(variable, "1", &format!("{row} is on by itself")),
            None => {}
        }
    }
    let may = May::here();
    // (With the one rule for full cards too: what it turns on chooses the same programs.)
    if xiaohu_native_core::switch::on(NORMALS_AHEAD) || card_sets::rule() != 0 {
        let there = crate::settings::before_load(settings, |_| false);
        let card = there.card.as_deref();
        let budget = std::env::var("XIAOHU_NATIVE_CARD_BUDGET_MB").ok();
        // (The player's limit as the menu keeps it, the row "card_budget": the game's `limit.rs` goes by it, and nobody says it to this process. A variable
        // goes before the row, as in `at_once.rs`.)
        let kept_budget = super::super::menu_value(settings, "card_budget");
        let start = Start {
            card_set: own_word(CARD_SET),
            sixty: sixty_will_count(settings),
            pack: crate::render::limit::eight_gb_pack_word(),
            card,
            limited: effective_card_memory(there.memory, budget.as_deref()),
            held: effective_card_memory(there.memory, budget.as_deref().filter(|said| !said.is_empty()).or(kept_budget.as_deref())),
            generates: there.generates,
            fills: fills_the_card(card, there.memory, there.output, there.scale, there.rays),
            // (Where the game itself started this process the row's word is in the variable already, and no word of somebody's: it says the same.)
            mode: own_word(MODE).unwrap_or_else(|| super::super::menu_value(settings, "eight_gb").is_some_and(|value| value == "1")),
        };
        if sets_keep_normals(start, may) {
            give(NORMALS, "1", "a set for full cards will be on in the game, and the rays keep normals with it");
        } else {
            tracing::info!("menu: {NORMALS_AHEAD}=1: no set for full cards will be on in the game, so nothing is said of {NORMALS}");
        }
    }
    if may.wider || may.widest {
        let there = crate::settings::before_load(settings, |_| false);
        let limited = effective_card_memory(there.memory, std::env::var("XIAOHU_NATIVE_CARD_BUDGET_MB").ok().as_deref());
        if saves_wider(own_word(CARD_SET), there.card.as_deref(), limited) {
            give(NORMALS, "1", WIDER_WHY);
        }
    }
    if xiaohu_native_core::switch::on(FULL_CARD_1440P)
        && !sixty_will_count(settings)
        && crate::render::limit::eight_gb_pack_word() != Some(false)
        && own_word(CARD_SET) != Some(false)
    {
        let there = crate::settings::before_load(settings, |_| false);
        let limited = effective_card_memory(there.memory, std::env::var("XIAOHU_NATIVE_CARD_BUDGET_MB").ok().as_deref());
        if fills_the_card_1440p(there.card.as_deref(), limited, there.output, there.scale, there.rays) {
            give(NORMALS, "1", FULL_CARD_1440P_WHY);
        }
    }
    if !crate::settings::has_rays(settings) || sixty_takes_the_rays(settings) {
        crate::render::faster_rays::without_rays();
    }
    // (With "60 fps" the game may draw with two programs of other forms without rays too: the same are to be made here.)
    if super::sixty::is_clever()
        && sixty_will_count(settings)
        && let Some(variable) = super::sixty::says_of_programs()
    {
        give(variable, "1", "60 fps, without ray tracing");
    }
}

/// `XIAOHU_NATIVE_SAVINGS_WIDER=1` (off by itself): [`WIDER_ONES`] on every card of NVIDIA's that can run full, so one sold with 12 GB or less or held to as
/// much, also with "60 fps", with generated pictures and without rays, where the sets for full cards are not on or have fewer of them.
pub(super) const WIDER: &str = "XIAOHU_NATIVE_SAVINGS_WIDER";
/// Those of both sets that are chosen once at the start and look at neither the card's size nor how full it is. Nothing goes back to the card while the
/// game runs but heaps for buffers with nothing in them, by the way they always go. (One of them chooses six programs, [`NORMALS`]: the process that only
/// compiles is told of it, [`before_compiling`].)
pub(super) const WIDER_ONES: [&str; 4] = ["XIAOHU_NATIVE_FIXED_ROOM_SMALL", NORMALS, "XIAOHU_NATIVE_RAY_LIST_SHORT", "XIAOHU_NATIVE_LAZY_COPIES"];
pub(super) const WIDER_WHY: &str = "savings on a card of NVIDIA's that can run full";

/// `XIAOHU_NATIVE_SAVINGS_WIDEST=1` (off by itself): on the same cards all that saves memory without a texel less: memory that is set aside and never used,
/// corners of triangles nobody reads, and things that lie there twice. Nothing of it takes a picture or a texture from anybody who may still want it. Each
/// has a switch of its own, which goes first; for one run that says what all of them give together.
/// (Three are left out on purpose. `LAZY_COPIES`: its memory is asked for in the middle of play, if ever, and whoever gets none draws things wrong.
/// `SPACE_TIGHT_HEAPS`: it hands pieces that were used on sooner, and a buffer of the render targets' pool begins with whatever lies in its piece.
/// `RT_SMALL_FILES`: it moves structures for rays while the game runs, and a wrong move is a lost card or a hole in the reflections, for some 40 MiB.)
pub(super) const WIDEST: &str = "XIAOHU_NATIVE_SAVINGS_WIDEST";
/// Three of [`WIDER_ONES`]; the card's copy of the frames' data as far as somebody fills it; heaps for buffers that were made ahead and never used.
const WIDEST_ONES: [&str; 5] = [
    "XIAOHU_NATIVE_FIXED_ROOM_SMALL",
    NORMALS,
    "XIAOHU_NATIVE_RAY_LIST_SHORT",
    "XIAOHU_NATIVE_SPARSE_FRAMES_COPY",
    "XIAOHU_NATIVE_SPACE_AHEAD_GO_BACK",
];
/// The two pictures the engine shows in turn, and the two of its interface, each pair in one. Not with generated pictures: those are made from both.
const IN_ONE: &str = "XIAOHU_NATIVE_SHOWN_IN_ONE";

pub(super) fn widest_ones(generates: bool) -> impl Iterator<Item = &'static str> {
    WIDEST_ONES.into_iter().chain((!generates).then_some(IN_ONE))
}

/// Whether they are for this start. `set`: what somebody says of `XIAOHU_NATIVE_CARD_SET` outside, whose "off" means none of these; `limited`: the card's
/// bytes or those of the player's limit. (Not on larger cards: how small the rooms set aside for good may be was read from logs of an RTX 4070 at up to
/// 3440x1440, and a card of 16 GB or more has no use for 130 MiB.)
pub(super) fn saves_wider(set: Option<bool>, card: Option<&str>, limited: u64) -> bool {
    let nvidias = card.is_some_and(|name| ["NVIDIA", "GeForce"].iter().any(|word| name.contains(word)));
    nvidias && limited != 0 && limited < SETS_BELOW && set != Some(false)
}

/// `XIAOHU_NATIVE_NORMALS_AHEAD=1` (off by itself until a start has shown it): the process that only compiles is told of [`NORMALS`] where the game will have
/// it without a word of anybody's. The sets for full cards turn it on ([`before_settings`], and `crate::render`'s `limit.rs` by itself with generated
/// pictures or the row "8 GB mode"), and it chooses six programs of the reflections: without this they were compiled in their other form before play, and in
/// the right one during it.
const NORMALS_AHEAD: &str = "XIAOHU_NATIVE_NORMALS_AHEAD";
const NORMALS: &str = "XIAOHU_NATIVE_RAY_NORMALS";
pub(super) const CARD_SET: &str = "XIAOHU_NATIVE_CARD_SET";
const MODE: &str = "XIAOHU_NATIVE_EIGHT_GB_MODE";
/// `XIAOHU_NATIVE_PACK_WITH_SIXTY=1` (off by itself until a run on a full card has shown it): the package for cards of 8 GB counts with the choice "60 fps"
/// as without it. That choice was left out because it draws less. It does, and still a player's RTX 3060 Ti with it (3840x2160, DLSS Performance, rays off;
/// 4.2.4, 1 Jan 2027) held 7,374 MiB where Windows gave 6,942, from the first frame of the world to the end of its log, with nothing on that gives memory
/// back, and drew 27 to 41 frames a second in the world where it drew 60 standing still. What a card of 10 to 12 GB gets stays as it is: nobody has a log of one
/// that ran full with "60 fps".
pub(super) const WITH_SIXTY: &str = "XIAOHU_NATIVE_PACK_WITH_SIXTY";

/// Cards sold with 12 GB show less than this: the sets are for those and smaller ones (`limit.rs`, `ALL_BELOW`).
const SETS_BELOW: u64 = 25 << 29;

/// What somebody says of a switch outside, if anything: what the menu gave it is not a word of theirs.
pub(super) fn own_word(switch: &str) -> Option<bool> {
    (std::env::var_os(switch).is_some_and(|v| !v.is_empty()) && !super::super::by_menu(switch)).then(|| xiaohu_native_core::switch::on(switch))
}

/// Whether "60 fps" will count in the game, as far as that is known without writing anything: as [`before_settings`] finds it, but for the one start behind a
/// card lost with it, which has it off.
fn sixty_will_count(settings: &Path) -> bool {
    let outside = std::env::var("XIAOHU_NATIVE_FPS60").ok();
    if !is_sixty(outside.as_deref(), super::super::menu_value(settings, "fps60").as_deref()) {
        return false;
    }
    if super::sixty::is_clever() { super::sixty::find(settings).is_some() } else { fits(crate::settings::before_load(settings, |_| false).card.as_deref(), false) }
}

/// What the process that only compiles knows of the start the game will have.
#[derive(Clone, Copy, Debug)]
struct Start<'a> {
    /// What the variable `XIAOHU_NATIVE_CARD_SET` says here, and `XIAOHU_NATIVE_EIGHT_GB_PACK`: somebody's word outside, or, where the game itself started this
    /// process, what the game's start gave it (a process started by the game has the game's variables, and does not know which of them the menu gave).
    card_set: Option<bool>,
    pack: Option<bool>,
    sixty: bool,
    card: Option<&'a str>,
    /// The card's bytes, or those of the limit a variable says ([`effective_card_memory`]): what [`before_settings`] goes by.
    limited: u64,
    /// The same with the limit the menu keeps, where no variable says one: what `limit.rs` goes by in the game (`there_is`). This process has neither
    /// limit in `limit.rs`, for nobody reads the rows here.
    held: u64,
    generates: bool,
    /// [`fills_the_card`].
    fills: bool,
    /// The row "8 GB mode" is on, or its switch says so.
    mode: bool,
}

/// Whether a set for full cards will be on in the game, on a card small enough for its parts: all of them have the rays keep normals. As `limit.rs` finds
/// it there (`all`): by the set's own word, which the game's start says itself with the package for 8 GB and with what a full card of 10 to 12 GB gets;
/// else by the mode, by the package's word, or by itself with generated pictures. (Said here also where a word outside asks for the set: `limit.rs` hears
/// that word in this process too, but knows no limit of the player's here.)
fn sets_keep_normals(s: Start, may: May) -> bool {
    // (`limit.rs`, `parts_for`: the parts for every size below this have the normals among them.)
    let has_parts = s.held != 0 && s.held < SETS_BELOW;
    // (What a word of `CARD_SET` says comes below; it does not change which package there is.)
    let here = Situation { card: s.card, limited: s.limited, sixty: s.sixty, generates: s.generates, fills: s.fills, pack: s.pack, set: s.card_set };
    let given = matches!(card_sets::sets_for(&here, may).pack, Pack::Eight | Pack::Full);
    match s.card_set.or(given.then_some(true)) {
        Some(on) => on && has_parts,
        None => {
            // (`limit.rs`, `by_itself` and `eight_gb_pack_for`: NVIDIA's with less than 9 GiB, whatever "60 fps" says.)
            let small = eight_gb_pack_fits(s.card, s.held);
            s.mode && has_parts || small && (s.pack == Some(true) || s.generates)
        }
    }
}

/// What the sets for full cards do at a start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Pack {
    None,
    /// The package for cards of 8 GB.
    Eight,
    /// That one is asked for by a word, on a card it is not for: nothing is on, and the log says so.
    EightNotHere,
    /// What a card of 10 to 12 GB gets that is about to be full.
    Full,
}

/// Which of them a start has. `word`: what somebody says of `XIAOHU_NATIVE_EIGHT_GB_PACK`; `fits`: [`eight_gb_pack_fits`]; `fills`: [`fills_the_card`].
pub(super) fn pack_for(word: Option<bool>, generates: bool, fits: bool, fills: bool) -> Pack {
    if eight_gb_pack_on(word, generates) && (fits || word.is_some()) {
        if fits { Pack::Eight } else { Pack::EightNotHere }
    } else if fills {
        Pack::Full
    } else {
        Pack::None
    }
}

/// The rows for NVIDIA's cards alone: "Faster ray tracing on NVIDIA" (with another `crate::render`'s `faster_rays.rs` leaves all as it is), "Leaner drawing
/// of objects on NVIDIA" (whose `leaner_objects.rs` does the same), and "Load more shaders at the start", which nobody has tried with another maker's
/// driver ([`rows`] leaves it out there).
pub(crate) const NVIDIA_ALONE: [&str; 4] = ["faster_rays", "leaner_objects", "more_shaders", TIMING];

/// Whether [`NVIDIA_ALONE`] are for the card that will draw.
pub(crate) fn nvidia_draws() -> bool {
    static HERE: OnceLock<bool> = OnceLock::new();
    *HERE.get_or_init(|| matches!(crate::render::first_card(), Some((0x10de, _))))
}

/// Whether that was at this start: the player is told in the row.
pub(crate) fn sixty_left_out() -> bool {
    SIXTY_LEFT_OUT.load(Relaxed)
}

/// Whether "60 fps" goes off because the last run with it lost a Radeon: whether it was why or not, it is off from here on, in the menu's file too, until the
/// player turns it on again. `chosen`: it would count in this start, by a click and not by a variable from outside, which goes first as ever.
/// `safe`: a safe start has neither it nor the rays, writes nothing, and leaves the note for the start after it. What comes back: whether the last run was such
/// a one, and whether it goes off.
fn sixty_off_after_a_loss(settings: &Path, chosen: bool, safe: bool) -> (bool, bool) {
    let lost = !safe && crate::settings::was_lost_with_sixty(settings);
    if !lost || !chosen {
        return (lost, false);
    }
    tracing::warn!("menu: the last run lost the card with \"60 fps\" on: it is off until somebody turns it on again");
    match super::super::menu_file(settings) {
        Ok(mut file) => {
            file.insert("fps60".into(), "0".into());
            write(settings, &file);
        }
        // (It must not be written over then.)
        Err(why) => tracing::warn!("menu: its file cannot be read, so \"60 fps\" is off for this start alone: {why}"),
    }
    (true, true)
}

/// What gives memory of a full card of 10 to 12 GB back and is meant not to be seen. (`CARD_SET` stands for six more, `crate::render`'s `limit.rs`.)
pub(super) const FULL_CARD: [&str; 4] =
    ["XIAOHU_NATIVE_CARD_SET", "XIAOHU_NATIVE_FIXED_ROOM_SMALL", "XIAOHU_NATIVE_VRAM_HEADROOM", "XIAOHU_NATIVE_KEPT_BY_ROOM"];
// (Not `XIAOHU_NATIVE_VRAM_PRESSURE`, in neither set: a card under 10 GiB counts as nearly full from three quarters on there, and far textures would be
// coarser most of the time. In the runs that were measured it never did anything.)
/// Four small savings that go with both sets: 238 MiB less in the mean on an RTX 4070 at 3440x1440 whole with rays (31 Dec 2026, a run of 110 s each),
/// at the same frame rate and with the same picture.
pub(super) const SMALL_ONES: [&str; 4] =
    ["XIAOHU_NATIVE_FREE_DEAD_PROACTIVE", "XIAOHU_NATIVE_LAZY_UAV_BIRTH", "XIAOHU_NATIVE_SPACE_TIGHT_HEAPS", "XIAOHU_NATIVE_LAZY_COPIES"];
/// `XIAOHU_NATIVE_SAVINGS_WITH_GENERATED=1` (off by itself until a run has shown it): [`SMALL_ONES`] on a card for the package for 8 GB where the start asks for
/// generated pictures, with "60 fps" and without. There `limit.rs` turns `CARD_SET` on by itself and the package stays away, and these four, which came with the
/// package later, were never given to such a start: no run spoke against them. No generator has anything of its own in them: what they free are the engine's
/// targets, its heaps for buffers and a buffer for constants, and whoever makes pictures reads copies of ours, or keeps the engine's texture until its list has
/// run. (The rest of the package stays out: `VRAM_HEADROOM` takes detail of textures sooner, and `KEPT_BY_ROOM` only lets go what goes by itself on a full card.)
pub(super) const WITH_GENERATED: &str = "XIAOHU_NATIVE_SAVINGS_WITH_GENERATED";

/// Whether they are for this start. `pack`, `set`: what somebody says of the package and of `XIAOHU_NATIVE_CARD_SET`, whose "off" means none of these;
/// `fits`: [`eight_gb_pack_fits`].
pub(super) fn saves_with_generated(pack: Option<bool>, set: Option<bool>, generates: bool, fits: bool) -> bool {
    generates && fits && pack != Some(false) && set != Some(false)
}

/// The package for cards of 8 GB (`XIAOHU_NATIVE_EIGHT_GB_PACK`): `FULL_CARD` with `CARD_LINE=0` so non-FG 8 GB cards
/// get the savings that are not seen, without `CARD_LINE`'s coarser textures unless requested.
pub(super) const EIGHT_GB_PACK_VARS: [(&str, &str); 5] = [
    ("XIAOHU_NATIVE_CARD_SET", "1"),
    ("XIAOHU_NATIVE_CARD_LINE", "0"),
    ("XIAOHU_NATIVE_FIXED_ROOM_SMALL", "1"),
    ("XIAOHU_NATIVE_VRAM_HEADROOM", "1"),
    ("XIAOHU_NATIVE_KEPT_BY_ROOM", "1"),
];
/// From so many points a frame on, 3440x1440 whole among them: the same number as the menu's notice for such a card has (`fits.rs`).
const MANY_POINTS: f64 = 4_500_000.0;
/// `XIAOHU_NATIVE_FULL_CARD_1440P=1` (off by default): lowers the 10–12 GB ray-traced full-card threshold from `4.5M` points
/// (`3440x1440` native) to `3.5M` (`2560x1440` native DLAA = `3.69M`, staying above 1440p Quality `1.64M`) and turns on only the
/// zero-visual-loss memory savers (`CARD_SET`, `FIXED_ROOM_SMALL`, `KEPT_BY_ROOM`, `SMALL_ONES`, `SPARSE_FRAMES_COPY`,
/// `SPACE_AHEAD_GO_BACK`, `SHOWN_IN_ONE` without FG) plus `NGX_PRIORITY` so DLAA's ~440 MiB stays resident above cold files.
pub(super) const FULL_CARD_1440P: &str = "XIAOHU_NATIVE_FULL_CARD_1440P";
pub(super) const FULL_CARD_1440P_WHY: &str = "1440p native ray-traced zero-loss memory savings on a 10 to 12 GB card";
/// Covers 2560x1440 native (`3,686,400` points) while staying above 1440p Quality (`1,638,720`) and 1080p native (`2,073,600`).
const MANY_POINTS_1440P: f64 = 3_500_000.0;
/// Zero-visual-loss subset of [`FULL_CARD`] (omits `VRAM_HEADROOM` so shown textures keep full mip detail).
pub(super) const FULL_CARD_LOSSLESS: [&str; 3] = ["XIAOHU_NATIVE_CARD_SET", "XIAOHU_NATIVE_FIXED_ROOM_SMALL", "XIAOHU_NATIVE_KEPT_BY_ROOM"];
pub(super) const NGX_PRIORITY: &str = "XIAOHU_NATIVE_NGX_PRIORITY";

/// Effective card memory taking `XIAOHU_NATIVE_CARD_BUDGET_MB` into account for early startup checks.
pub(super) fn effective_card_memory(memory: u64, budget_mb: Option<&str>) -> u64 {
    match budget_mb.and_then(|s| s.trim().parse::<u64>().ok()).filter(|&mib| mib > 0) {
        Some(mib) if memory > 0 => memory.min(mib << 20),
        Some(mib) => mib << 20,
        None => memory,
    }
}

/// Whether the package for cards of 8 GB is on: by a word of the player's, and without one where no pictures are to be generated (with them such a card has
/// had `CARD_SET` by itself for longer, `limit.rs`). An RTX 4070 held to 8 GB at 2560x1440 Quality with rays (31 Dec 2026, a run of 110 s each) held 7,331 MiB
/// without it and 6,699 with it, at 66 frames a second both times.
fn eight_gb_pack_on(word: Option<bool>, generates: bool) -> bool {
    word.unwrap_or(!generates)
}

/// Whether that package fits this card (NVIDIA with < 9 GiB effective memory).
pub(super) fn eight_gb_pack_fits(card: Option<&str>, effective_memory: u64) -> bool {
    let nvidias = card.is_some_and(|name| ["NVIDIA", "GeForce"].iter().any(|word| name.contains(word)));
    nvidias && effective_memory != 0 && effective_memory < (9 << 30)
}

/// Whether such a card is about to be full: one of NVIDIA's with 9 to 12.5 GiB, rays, and that many points drawn. An RTX 4070 at 3440x1440 with DLAA and rays
/// (31 Dec 2026, a drive of 150 s each) held 10,055 MiB and had up to 2,902 beside the card without [`FULL_CARD`], and 9,044 and 1,627 with it, at 34 frames a
/// second both times and with the textures whole. Nobody has tried it on other makers' cards.
pub(super) fn fills_the_card(card: Option<&str>, memory: u64, output: Option<(u32, u32)>, scale: Option<f64>, rays: bool) -> bool {
    let points = output.map_or(0.0, |(w, h)| f64::from(w) * f64::from(h)) * scale.unwrap_or(0.0).clamp(0.0, 1.0).powi(2);
    let nvidias = card.is_some_and(|name| ["NVIDIA", "GeForce"].iter().any(|word| name.contains(word)));
    nvidias && rays && (9 << 30..25 << 29).contains(&memory) && points >= MANY_POINTS
}

/// As [`fills_the_card`], from [`MANY_POINTS_1440P`] (`2560x1440` native) on.
pub(super) fn fills_the_card_1440p(card: Option<&str>, memory: u64, output: Option<(u32, u32)>, scale: Option<f64>, rays: bool) -> bool {
    let points = output.map_or(0.0, |(w, h)| f64::from(w) * f64::from(h)) * scale.unwrap_or(0.0).clamp(0.0, 1.0).powi(2);
    let nvidias = card.is_some_and(|name| ["NVIDIA", "GeForce"].iter().any(|word| name.contains(word)));
    nvidias && rays && (9 << 30..25 << 29).contains(&memory) && points >= MANY_POINTS_1440P
}

/// `XIAOHU_NATIVE_TEN_GB_SAVES=1` (off by itself): one of NVIDIA's cards sold with 10 or 11 GB (RTX 3080, 2080 Ti) gets [`FULL_CARD`] and [`SMALL_ONES`] at
/// every size of the picture, as one of 8 GB has its package. [`fills_the_card`] was drawn for 12 GB: at 2560x1440 Quality with rays an RTX 4070 holds
/// 10,055 MiB today (4.3.0, 1 Jan 2027), which is all such a card has before Windows takes its part.
pub(super) const TEN: &str = "XIAOHU_NATIVE_TEN_GB_SAVES";

/// `limited`: the card's bytes or those of the limit a variable says. (A card sold with 12 GB shows more than 11.5 GiB, one with 11 GB less.)
pub(super) fn ten_gb(card: Option<&str>, limited: u64) -> bool {
    let nvidias = card.is_some_and(|name| ["NVIDIA", "GeForce"].iter().any(|word| name.contains(word)));
    nvidias && (9 << 30..23 << 29).contains(&limited)
}

/// Before the settings are read: the rows that count from then on, and the choice "60 fps". What somebody has said outside stays.
pub(crate) fn before_settings(settings: &Path) {
    let kept = |row: &str| super::super::menu_value(settings, row);
    // (Not in tests: others in the same process count on this row as it is.)
    if !cfg!(test) {
        let farther = kept("far_detail").as_deref() == Some("1") || ["XIAOHU_NATIVE_FAR_DETAIL", "XIAOHU_NATIVE_FARTHER"].into_iter().any(xiaohu_native_core::switch::on);
        SIMPLER_HERE.store(simpler_by_itself(kept("picture_preset").as_deref(), farther), Relaxed);
    }
    let outside = std::env::var("XIAOHU_NATIVE_FPS60").ok().filter(|v| !v.trim().is_empty());
    let mut sixty = is_sixty(outside.as_deref(), kept("fps60").as_deref());
    let (lost, off) = sixty_off_after_a_loss(settings, sixty && outside.is_none(), crate::safe_start::is_safe());
    if lost {
        // (It held the rays off. Without it a player who chose them would have the heavier start right behind the loss.)
        crate::settings::rays_rest();
    }
    if off {
        SIXTY_LEFT_OUT.store(true, Relaxed);
        sixty = false;
    }
    // (Where "Extra fps" asks for the same thing and gives more frames, its value goes.)
    let extra = super::extra_fps::step(settings);
    if super::sixty::is_clever() {
        let plan = super::sixty::find(settings);
        let _ = FITS.set(plan.is_some());
        if sixty && plan.is_none() {
            tracing::info!("menu: the choice \"60 fps\" is not for the card that draws: everything stays as chosen");
        }
        sixty &= plan.is_some();
        for &(variable, value) in plan.filter(|_| sixty).map_or(&[][..], |plan| plan.rows.as_slice()) {
            give(variable, super::extra_fps::beside_sixty(extra, variable, value), "60 fps");
        }
        for &variable in plan.filter(|_| sixty).map_or(&[][..], |plan| plan.besides.as_slice()) {
            give(variable, "1", "60 fps, without ray tracing");
        }
    } else if sixty {
        let chosen = crate::settings::before_load(settings, |_| false);
        if !*FITS.get_or_init(|| fits(chosen.card.as_deref(), false)) {
            tracing::info!("menu: the choice \"60 fps\" is for an RTX 40 or 50 alone (XIAOHU_NATIVE_FPS60_CLEVER=0), and {} draws: everything stays as chosen", chosen.card.as_deref().unwrap_or("no card known"));
            sixty = false;
        } else {
            tracing::info!("menu: the choice \"60 fps\" is on: DLSS model K, Balanced, simpler far things (set {SIXTY_SET}) (F1 > Picture > 60 fps, or XIAOHU_NATIVE_FPS60=0: off)");
            let outside = std::env::var_os(RECONSTRUCTION).is_some_and(|v| !v.is_empty()) && !super::super::by_menu(RECONSTRUCTION);
            let beside = beside_sixty(chosen.reconstruction, xiaohu_native_core::switch::on("XIAOHU_NATIVE_FPS60_RR_RESTS"), outside);
            let sharp = xiaohu_native_core::switch::on("XIAOHU_NATIVE_FPS60_SHARP") && !(beside == Beside::GoesOn && chosen.rays);
            if sharp {
                tracing::info!("menu: 60 fps: sharper, Quality in the place of Balanced and trees and fog as they are (XIAOHU_NATIVE_FPS60_SHARP=1)");
            }
            SHARP.store(sharp, Relaxed);
            // (The rows the player changed with his own hand while it was on are his.)
            let his = super::sixty_own::at_the_start(settings, chosen.card.as_deref().unwrap_or_default());
            for &(variable, value) in SIXTY.iter().filter(|(variable, _)| !his.contains(variable)) {
                if costs_less(variable, chosen.scale, chosen.model) || (sharp && variable == SCALE && is_quality_or_less(chosen.scale)) {
                    tracing::info!("menu: 60 fps: {variable} stays as chosen, which costs no more");
                } else {
                    give(variable, super::extra_fps::beside_sixty(extra, variable, if sharp { sharper(variable, value) } else { value }), "60 fps");
                }
            }
            match beside {
                Beside::NotThere => {}
                Beside::GoesOn => tracing::info!(
                    "menu: 60 fps: Ray Reconstruction is on. With ray tracing it makes the pictures in place of DLSS model K and takes about 4 ms a frame more at 2560x1440 on an RTX 4070 (51 instead of 64 fps with DLSS Quality, 58 with Balanced), more on smaller cards (F1 > Picture > Ray Reconstruction, or XIAOHU_NATIVE_FPS60_RR_RESTS=1: it rests)"
                ),
                Beside::Rests if his.contains(&RECONSTRUCTION) => {}
                Beside::Rests => give(RECONSTRUCTION, "0", "60 fps, and Ray Reconstruction rests"),
            }
            RESTS.store(beside == Beside::Rests && !his.contains(&RECONSTRUCTION), Relaxed);
        }
    }
    SIXTY_ON.store(sixty, Relaxed);
    // (The one rule for what gives memory of a full card back: `card_sets.rs`. Not in tests, as above.)
    if !cfg!(test) {
        super::card_sets::at_the_start(settings, sixty);
    }
    // (A Radeon's own, with "60 fps" as well, and nothing without its switch: `radeon_saves.rs`. Not in tests, as above.)
    if !cfg!(test) {
        for (variable, value) in super::radeon_saves::at_the_start(settings) {
            give(variable, value, super::radeon_saves::WHY);
        }
    }
    // (The choice "Extra fps": behind "60 fps", which goes before it, and beside it too. Not in tests, as above.)
    if !cfg!(test) {
        for (variable, value) in super::extra_fps::at_the_start(settings) {
            give(variable, value, "Extra fps");
        }
    }
    // (What we do by itself beyond the title, leaner: behind all who chose something. Not in tests, as above.)
    if !cfg!(test) {
        for (variable, value) in super::own_defaults::at_the_start(settings) {
            give(variable, value, super::own_defaults::WHY);
        }
    }
    if let Some(value) = kept("crisp_shadows").as_deref().and_then(|value| early("crisp_shadows", value)) {
        give(crate::engine::crisp_shadows::SWITCH, value, "crisp_shadows is kept");
    }
    for &(row, variable) in EARLY {
        // (Beside "60 fps" only the rows the player changed himself while it was on: the rest it says, or leaves alone.)
        // ("Reflex timing" is not of "60 fps" at all.)
        if row == "crisp_shadows" || (sixty && row != TIMING && !super::sixty_own::is_the_players(variable)) {
            continue;
        }
        match kept(row) {
            Some(value) => {
                if let Some(value) = early(row, &value) {
                    give(variable, value, &format!("{row} is kept"));
                }
            }
            None if row == SIMPLER && SIMPLER_HERE.load(Relaxed) => give(variable, value_by_itself(row), &format!("{row} is on by itself")),
            None => {}
        }
    }
}

/// What the variable of such a row gets; none: the row is off.
fn early(row: &str, value: &str) -> Option<&'static str> {
    match (row, value) {
        (_, "1") => Some("1"),
        ("optimised", "2") => Some("2"),
        // (On by itself, so an Off has to be said.)
        (TIMING, "0") => Some("0"),
        _ => None,
    }
}

/// What the row "Controls" asks of the parts that read pads and keys.
const CONTROLS: &[(&str, &[(&str, &str)])] =
    &[("mnk", &[("XIAOHU_NATIVE_MNK", "1"), ("XIAOHU_NATIVE_NO_PADS", "1")]), ("pad", &[("XIAOHU_NATIVE_MNK", "0")]), ("dualsense", &[("XIAOHU_NATIVE_MNK", "0"), ("XIAOHU_NATIVE_DUALSENSE", "1"), ("XIAOHU_NATIVE_PROMPTS", "playstation")])];

pub(crate) fn has(row: &str) -> bool {
    row == "controls" || row == "fps60" || row == super::extra_fps::ROW || EARLY.iter().any(|r| r.0 == row) || ROWS.iter().any(|r| r.0 == row)
        && (!NVIDIA_ALONE.contains(&row) || nvidia_draws())
}

/// What the row's variable gets.
fn said(row: usize, value: &str) -> String {
    let (.., texts) = ROWS[row];
    texts.iter().find(|(of, _)| *of == value).map_or(value, |(_, text)| text).to_owned()
}

/// Sets a variable that nobody has set outside.
pub(super) fn give(variable: &'static str, value: &str, why: &str) {
    if std::env::var_os(variable).is_some_and(|v| !v.is_empty()) && !super::super::by_menu(variable) {
        return;
    }
    tracing::info!("menu: {why}: {variable}={value}");
    // SAFETY: Windows has a lock of its own for these.
    unsafe { std::env::set_var(variable, value) };
    super::super::set_by_menu(variable);
}

/// The switch for tears has two names: the row reads `XIAOHU_NATIVE_TEARING`, and who shows the picture `XIAOHU_NATIVE_NO_TEARING`. Where only one of them is
/// said, the other one gets the same. What that is: which, and its value.
fn tears(tearing: Option<&str>, none: Option<&str>) -> Option<(&'static str, &'static str)> {
    let is = |text: &str, words: &[&str]| words.contains(&text.trim().to_ascii_lowercase().as_str());
    let [tearing, none] = [tearing, none].map(|text| text.filter(|t| !t.trim().is_empty()));
    match (tearing, none) {
        (Some(text), None) => Some(("XIAOHU_NATIVE_NO_TEARING", if is(text, &["0", "off", "false", "no"]) { "1" } else { "0" })),
        (None, Some(text)) => Some(("XIAOHU_NATIVE_TEARING", if is(text, &["1", "on", "true"]) { "0" } else { "1" })),
        _ => None,
    }
}

/// What the menu's file kept of a DualSense's triggers before they had numbers, and a strength for each trigger in each place, said the way it is said
/// now. The file is written once.
fn with_todays_names(settings: &Path, mut kept: BTreeMap<String, String>) -> BTreeMap<String, String> {
    if today(&mut kept) {
        write(settings, &kept);
    }
    kept
}

/// The menu's file is as `kept` from here on.
fn write(settings: &Path, kept: &BTreeMap<String, String>) {
    let text: String = kept.iter().map(|(k, x)| format!("{k} = {x}\n")).collect();
    if let Err(why) = super::super::save(&super::super::menu_path(settings), &text) {
        tracing::info!("menu: its file could not be written: {why}");
    }
}

/// The last run had the title's compute beside its draws, more detail far away or the lighting on two threads (`crate::engine::threads_async`), and was cut
/// short. Whether that was why or not, its row is off from here on, in the file too, until the player turns it on again. (What somebody says outside goes before the row, as ever.)
fn off_after_a_bad_end(settings: &Path, kept: &mut BTreeMap<String, String>) {
    use crate::engine::threads_async::{FAR_DETAIL, INTEL_TRY, LIGHT_HALVES, are_left_out, ended_badly};
    let rows = ended_badly(settings);
    if rows.is_empty() {
        return;
    }
    if rows.contains(&INTEL_TRY) {
        crate::settings::note_lost_intel_try(settings);
        tracing::warn!(
            "menu: the last run had Intel hybrid thread placement on by itself and did not end well: it stays off for this version (XIAOHU_NATIVE_INTEL_TRY=1: turn it back on)"
        );
    }
    let menu_rows: Vec<&'static str> = rows.iter().copied().filter(|&row| row != INTEL_TRY).collect();
    if !menu_rows.is_empty() {
        let off = || menu_rows.iter().map(|row| ((*row).to_owned(), "0".to_owned()));
        kept.extend(off());
        for &row in &menu_rows {
            let (had, name) = match row {
                FAR_DETAIL => ("more detail far away", "More detail far away"),
                LIGHT_HALVES => ("the lighting on two threads", "Lighting on two threads"),
                _ => ("the game's compute beside its draws", "Light beside drawing"),
            };
            tracing::warn!("menu: the last run had {had} and did not end well: the row \"{name}\" is off until somebody turns it on again");
        }
        match super::super::menu_file(settings) {
            Ok(mut file) => {
                file.extend(off());
                write(settings, &file);
            }
            // (It must not be written over then.)
            Err(why) => tracing::warn!("menu: its file cannot be read, so the row is off for this start alone: {why}"),
        }
    }
    are_left_out(rows);
}

/// Whether something of it was said in the old way.
fn today(kept: &mut BTreeMap<String, String>) -> bool {
    let number = |word: &str| match word {
        "strong" => Some("10"),
        "medium" => Some("7"),
        "weak" => Some("3"),
        "off" => Some("off"),
        _ => None,
    };
    let mut old = false;
    if let Some(level) = kept.get("ds_trigger_strength").filter(|word| *word != "off").and_then(|word| number(word)) {
        kept.insert("ds_trigger_strength".into(), level.into());
        old = true;
    }
    for (was, are) in [("ds_trigger_strength_left", ["ds_aim_trigger", "ds_brake_trigger"]), ("ds_trigger_strength_right", ["ds_shoot_trigger", "ds_gas_trigger"])] {
        let Some(word) = kept.remove(was) else { continue };
        old = true;
        for (row, level) in are.into_iter().filter_map(|row| Some((row, number(&word)?))) {
            kept.entry(row.into()).or_insert_with(|| level.into());
        }
    }
    old
}

/// Before those parts begin: the rows as the menu's file has them.
pub(crate) fn rows(settings: &Path) {
    let mut kept = with_todays_names(settings, super::super::menu_values(settings));
    off_after_a_bad_end(settings, &mut kept);
    if !cfg!(test) && crate::settings::was_lost_intel_try_at(settings) {
        give(
            xiaohu_native_core::processors::INTEL_TRY_SWITCH,
            "0",
            "Intel hybrid thread placement went off after a run of this version did not end well",
        );
    }
    let mods = super::super::mods_of(&kept);
    crate::engine::threads_async::beside_mods(mods.plain || mods.vise);
    // (What the player has in Classic, where this menu's file says nothing. It stays out of that file.)
    for (row, value) in xiaohu_native_core::classic::carried().menu_rows() {
        kept.entry(row.to_owned()).or_insert_with(|| value.to_owned());
    }
    // (The file may be from another card, or from another player.)
    if !nvidia_draws() && kept.remove("more_shaders").is_some_and(|value| value == "1") {
        tracing::info!("menu: the row \"Load more shaders at the start\" is for NVIDIA's cards alone: it does nothing here");
    }
    // (The file may be from another card, or from another player.)
    if !waits_fit() && kept.remove("shorter_waits").is_some_and(|value| value == "1") {
        tracing::info!("menu: the row \"Shorter shader waits\" is not for a Radeon: it does nothing here");
    }
    let said_outside = |name: &str| std::env::var(name).ok();
    if let Some((name, value)) = tears(said_outside("XIAOHU_NATIVE_TEARING").as_deref(), said_outside("XIAOHU_NATIVE_NO_TEARING").as_deref()) {
        // SAFETY: Windows has a lock of its own for these.
        unsafe { std::env::set_var(name, value) };
    }
    for (i, &(row, variable, _)) in ROWS.iter().enumerate() {
        match kept.get(row) {
            Some(value) => give(variable, &said(i, value), &format!("{row} is kept")),
            // (What went off behind a bad end has an Off by now. Not in tests: others in the same process count on these switches as they are.)
            None if by_itself(row) && !cfg!(test) => give(variable, "1", &format!("{row} is on by itself")),
            None => {}
        }
    }
    if let Some(samples) = aniso_by_itself().filter(|_| !kept.contains_key("aniso") && !cfg!(test)) {
        give("XIAOHU_NATIVE_ANISO", samples, "nobody chose aniso, and this card reads textures slowly (XIAOHU_NATIVE_ANISO_BY_CARD=1) or our own defaults are lean (XIAOHU_NATIVE_OWN_DEFAULTS)");
    }
    let controls = kept.get("controls").and_then(|value| CONTROLS.iter().find(|(of, _)| of == value));
    for (variable, value) in controls.map_or(&[][..], |(_, all)| all) {
        give(variable, value, "controls is kept");
    }
    // (Without pads they stay on, or nothing would be left to play with.)
    if controls.is_none_or(|(of, _)| *of != "mnk") && xiaohu_native_input::kept_in_controls_ini("enabled").is_some_and(|on| matches!(on.trim(), "0" | "off" | "false")) {
        give("XIAOHU_NATIVE_MNK", "0", "mouse and keyboard are off");
    }
    crate::engine::budget::configure(kept.get("ultrawide").map(String::as_str), kept.get("ultrawide_scale").map(String::as_str));
    super::at_once::begins(&kept);
    crate::settings::say_the_view(kept.get("view_notice").is_none_or(|v| v != "0"));
    crate::panels::building::tell(kept.get("building_notice").is_none_or(|v| v != "0"));
    crate::settings::let_f7(kept.get("view_key").is_none_or(|v| v != "0"));
    super::super::look::quiet_behind(kept.get("quiet_behind").is_some_and(|v| v == "1"));
    crate::render::generate::rest_in_cutscenes(kept.get("cutscene_gate").is_some_and(|v| v == "1"));
    let keep_fg = match std::env::var("XIAOHU_NATIVE_FG_KEEP_FULL").ok().filter(|v| !v.trim().is_empty()) {
        Some(v) => matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"),
        None => kept.get("fg_keep_full").is_some_and(|v| v == "1"),
    };
    crate::render::generate::keep_when_full(keep_fg);
    let fg_room = match std::env::var("XIAOHU_NATIVE_FG_ROOM").ok().filter(|v| !v.trim().is_empty()) {
        Some(v) => matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"),
        None => kept.get("fg_room").is_some_and(|v| v == "1"),
    };
    crate::render::generate::keep_room(fg_room);
    crate::render::frames::set_few_real_warn(kept.get("fg_few_real_warn").is_some_and(|v| v == "1"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_kept_of_the_triggers_is_said_the_new_way_once() {
        let of = |lines: &[(&str, &str)]| lines.iter().map(|&(k, v)| (k.to_owned(), v.to_owned())).collect::<BTreeMap<_, _>>();
        let mut kept = of(&[("ds_trigger_strength", "medium"), ("ds_trigger_strength_left", "weak"), ("ds_trigger_strength_right", "off"), ("ds_gas_trigger", "4"), ("engine", "native")]);
        assert!(today(&mut kept));
        assert_eq!(kept, of(&[("ds_trigger_strength", "7"), ("ds_aim_trigger", "3"), ("ds_brake_trigger", "3"), ("ds_shoot_trigger", "off"), ("ds_gas_trigger", "4"), ("engine", "native")]));
        assert!(!today(&mut kept) && !today(&mut of(&[("ds_trigger_strength", "off")])) && !today(&mut of(&[])));
    }

    #[test]
    fn both_names_of_the_switch_for_tears_say_the_same() {
        let (shows, row) = ("XIAOHU_NATIVE_NO_TEARING", "XIAOHU_NATIVE_TEARING");
        assert_eq!([Some("0"), Some("off"), Some("1")].map(|t| tears(t, None)), [Some((shows, "1")), Some((shows, "1")), Some((shows, "0"))]);
        assert_eq!([Some("1"), Some("0")].map(|n| tears(None, n)), [Some((row, "0")), Some((row, "1"))]);
        assert_eq!([tears(None, None), tears(Some(" "), None), tears(Some("0"), Some("0"))], [None; 3]);
    }

    /// The row says whether the game's grain is there; the engine's switch says whether it is left out. So the row's Off is the switch's 1, its On
    /// the switch's 0, and a file without the row gives the switch nothing: the grain stays, as the game has it.
    #[test]
    fn the_film_grain_rows_off_is_the_switchs_one() {
        let row = ROWS.iter().position(|r| r.0 == "film_grain").expect("the row");
        assert_eq!(ROWS[row].1, "XIAOHU_NATIVE_NO_FILM_GRAIN");
        assert_eq!([said(row, "0"), said(row, "1")], ["1", "0"]);
        assert!(has("film_grain") && !by_itself("film_grain"));
        assert_eq!(variable_of("film_grain"), Some("XIAOHU_NATIVE_NO_FILM_GRAIN"));
    }

    #[test]
    fn sixty_is_off_by_itself_and_names_what_the_menu_and_the_settings_have() {
        assert!(!is_sixty(None, None) && !is_sixty(Some(" "), None) && !is_sixty(None, Some("0")));
        assert!(is_sixty(None, Some("1")) && is_sixty(Some(" On "), None) && is_sixty(Some(""), Some("1")));
        // What is said outside goes before the menu.
        assert!(!is_sixty(Some("0"), Some("1")) && is_sixty(Some("1"), Some("0")));
        let rows = super::super::super::extra::STARTS;
        for (row, variable) in EARLY.iter().chain(&[("fps60", "XIAOHU_NATIVE_FPS60")]) {
            let of = rows.iter().find(|o| o.key == *row).unwrap_or_else(|| panic!("{row}"));
            assert_eq!((of.first, of.values[0].0, of.values[1].0), (Some(*variable), "0", "1"), "{row}");
            assert!(has(row));
        }
        for (variable, value) in SIXTY {
            let setting = xiaohu_native_game::settings::SETTINGS.iter().find(|s| s.env == Some(*variable));
            let there = setting.map_or_else(|| EARLY.iter().any(|r| r.1 == *variable && early(r.0, value) == Some(*value)), |s| s.choices.iter().any(|c| c.text == *value));
            assert!(there, "{variable}");
        }
        assert_eq!([early("optimised", "1"), early("optimised", "2"), early("optimised", "0"), early(TIMING, "2")], [Some("1"), Some("2"), None, None]);
        // Either choice is said, for the row is on by itself.
        assert_eq!([early(TIMING, "1"), early(TIMING, "0")], [Some("1"), Some("0")]);
    }

    #[test]
    fn sixty_never_raises_the_pictures_size_and_leaves_model_e() {
        // Native, Quality and nothing chosen go down to Balanced. Balanced, Performance and less stay.
        assert!([None, Some(1.0), Some(0.77), Some(2.0 / 3.0), Some(0.6)].iter().all(|&part| !costs_less(SCALE, part, None)));
        assert!([0.58, 0.5, 0.45, 1.0 / 3.0].iter().all(|&part| costs_less(SCALE, Some(part), None)));
        // M (13), L (12), J (10) and nothing chosen become K.
        assert!([None, Some(13.0), Some(12.0), Some(10.0)].iter().all(|&model| !costs_less(MODEL, None, model)));
        assert!(costs_less(MODEL, None, Some(5.0)));
        // The word "faster" (100) is K at the most, so it stays too; "sharper" (101) does not.
        assert!(costs_less(MODEL, None, Some(100.0)) && !costs_less(MODEL, None, Some(101.0)));
        // Each looks at its own alone, and the other two always count.
        assert!(!costs_less(SCALE, None, Some(5.0)) && !costs_less(MODEL, Some(0.5), None));
        assert!(SIXTY[2..].iter().all(|(variable, _)| !costs_less(variable, Some(0.5), Some(5.0))));
        let choices = |env: &str| xiaohu_native_game::settings::SETTINGS.iter().find(|s| s.env == Some(env)).unwrap().choices;
        let value = |env: &str, text: &str| choices(env).iter().find(|c| c.text == text).map(|c| c.value);
        assert_eq!([value(SCALE, "balanced"), value(MODEL, "e")], [Some(0.58), Some(5.0)]);
        assert_eq!([value(MODEL, "faster"), value(MODEL, "sharper")], [Some(f64::from(crate::render::dlss::FASTER)), Some(f64::from(crate::render::dlss::SHARPER))]);
    }

    #[test]
    fn ray_reconstruction_rests_beside_sixty_only_if_asked() {
        // Off by itself: it goes on, and the log says so.
        assert_eq!([(true, false), (false, false)].map(|(wanted, rests)| beside_sixty(wanted, rests, false)), [Beside::GoesOn, Beside::NotThere]);
        assert_eq!([(true, true), (false, true)].map(|(wanted, rests)| beside_sixty(wanted, rests, false)), [Beside::Rests, Beside::NotThere]);
        // What somebody says outside stays.
        assert_eq!(beside_sixty(true, true, true), Beside::GoesOn);
        // The variable is the setting's, and "0" is its "off".
        let setting = xiaohu_native_game::settings::SETTINGS.iter().find(|s| s.env == Some(RECONSTRUCTION)).unwrap();
        assert_eq!((setting.key, setting.choices[0].text, setting.choices[0].value), ("ray_reconstruction", "off", 0.0));
        // The other four stay what they are, whatever it does.
        assert!(SIXTY.iter().all(|(variable, _)| *variable != RECONSTRUCTION));
    }

    #[test]
    fn sixty_can_be_sharper_if_asked() {
        // Off by itself: the slider ends at Balanced.
        assert_eq!(sixty_ends_at(), 58);
        // Two of the four are others then, and both are choices there are.
        assert_eq!(SIXTY.iter().map(|&(variable, value)| sharper(variable, value)).collect::<Vec<_>>(), ["k", "quality", "2"]);
        let quality = xiaohu_native_game::settings::SETTINGS.iter().find(|s| s.env == Some(SCALE)).unwrap().choices.iter().find(|c| c.text == "quality").unwrap().value;
        assert_eq!(early("optimised", sharper(FAR, SIXTY_SET)), Some("2"));
        // What is chosen and no larger stays.
        assert!(is_quality_or_less(Some(quality)) && is_quality_or_less(Some(0.62)) && !is_quality_or_less(Some(0.77)) && !is_quality_or_less(None));
    }

    #[test]
    fn sixty_is_for_every_rtx_and_newer_radeon_and_without_the_table_for_an_rtx_40_or_50_alone() {
        for card in ["NVIDIA GeForce RTX 4070", "NVIDIA GeForce RTX 4060 Laptop GPU", "NVIDIA GeForce RTX 5080"] {
            assert_eq!([true, false].map(|clever| fits(Some(card), clever)), [true, true], "{card}");
        }
        for card in ["NVIDIA GeForce RTX 3080", "NVIDIA GeForce RTX 2060", "Quadro RTX 4000", "Quadro RTX 5000", "AMD Radeon RX 6600", "AMD Radeon RX 7800 XT", "AMD Radeon RX 9070 XT"] {
            assert_eq!([true, false].map(|clever| fits(Some(card), clever)), [true, false], "{card}");
        }
        for card in ["NVIDIA GeForce GTX 1660 Ti", "Intel(R) Arc(TM) B580 Graphics", "AMD Radeon RX 5700 XT", "AMD Radeon(TM) Graphics"] {
            assert_eq!([true, false].map(|clever| fits(Some(card), clever)), [false, false], "{card}");
        }
        assert_eq!([true, false].map(|clever| fits(None, clever)), [false, false]);
    }

    /// Behind a run with the second queue that was cut short its row goes off, and nothing else in the file changes. Who turns it on again has it.
    #[test]
    fn a_bad_end_beside_the_draws_turns_that_row_off_once() {
        use super::super::super::{menu_path, menu_values};
        use crate::engine::threads_async::{BESIDE, FAR_DETAIL, LIGHT_HALVES, notes};
        let at = std::env::temp_dir().join(format!("xiaohu-native-beside-row-{}", std::process::id()));
        std::fs::create_dir_all(&at).unwrap();
        let settings = at.join("settings.ini");
        // What this start has of the row, and what the file says behind it.
        let start = |lines: &str| {
            std::fs::write(menu_path(&settings), lines).unwrap();
            let mut kept = menu_values(&settings);
            off_after_a_bad_end(&settings, &mut kept);
            let there = menu_values(&settings);
            [kept.get(BESIDE), there.get(BESIDE), there.get("language")].map(|value| value.cloned().unwrap_or_default())
        };
        let on = "language = de\nsecond_queue = 1\n";
        assert_eq!(start(on), ["1", "1", "de"], "nothing is noted");
        notes(&at, &[BESIDE]).unwrap();
        assert_eq!(start(on), ["0", "0", "de"]);
        // The note is gone with that: who turns it on again has it, and so has who never chose.
        assert_eq!([start(on), start("language = de\n")], [["1", "1", "de"], ["", "", "de"]]);
        // By itself it was on where nothing was written: then Off is written, too.
        notes(&at, &[BESIDE]).unwrap();
        assert_eq!(start("language = de\n"), ["0", "0", "de"]);
        // More detail far away goes off the same way, and alone if the run had that alone.
        let both = "far_detail = 1\nlanguage = de\nsecond_queue = 1\n";
        for (rows, beside) in [(&[FAR_DETAIL][..], "1"), (&[BESIDE, FAR_DETAIL][..], "0")] {
            notes(&at, rows).unwrap();
            assert_eq!(start(both), [beside, beside, "de"]);
            assert_eq!(menu_values(&settings).get(FAR_DETAIL).map(String::as_str), Some("0"));
        }
        assert_eq!(start(both), ["1", "1", "de"]);
        assert_eq!(menu_values(&settings).get(FAR_DETAIL).map(String::as_str), Some("1"), "once");
        // So does the lighting on two threads. Where nothing is written it may be on by itself, so an Off is.
        for lines in ["language = de\n", "language = de\nlight_halves = 1\n"] {
            notes(&at, &[LIGHT_HALVES]).unwrap();
            assert_eq!(start(lines), ["", "", "de"]);
            assert_eq!(menu_values(&settings).get(LIGHT_HALVES).map(String::as_str), Some("0"));
        }
        assert_eq!(start("language = de\nlight_halves = 1\n"), ["", "", "de"]);
        assert_eq!(menu_values(&settings).get(LIGHT_HALVES).map(String::as_str), Some("1"), "once");
        // Automatic Intel hybrid placement records lost-intel.txt without writing an unknown row into menu_style.ini.
        notes(&at, &[crate::engine::threads_async::INTEL_TRY]).unwrap();
        assert_eq!(start("language = de\n"), ["", "", "de"]);
        assert!(crate::settings::was_lost_intel_try_at(&settings));
        assert!(!menu_values(&settings).contains_key(crate::engine::threads_async::INTEL_TRY));
        std::fs::remove_dir_all(&at).unwrap();
    }

    /// Behind a run that lost a Radeon with it "60 fps" goes off, once, and nothing else in the file changes. Who turns it on again has it.
    #[test]
    fn a_radeon_lost_with_sixty_turns_that_off_once() {
        use super::super::super::{menu_path, menu_values};
        let at = std::env::temp_dir().join(format!("xiaohu-native-lost-sixty-{}", std::process::id()));
        std::fs::create_dir_all(&at).unwrap();
        let settings = at.join("settings.ini");
        let start = |lines: &str, chosen| {
            std::fs::write(menu_path(&settings), lines).unwrap();
            let off = sixty_off_after_a_loss(&settings, chosen, false);
            let there = menu_values(&settings);
            (off, ["fps60", "language"].map(|row| there.get(row).cloned().unwrap_or_default()))
        };
        let says = |fps60: &str| [fps60.to_owned(), "de".to_owned()];
        let (on, by_the_launcher) = ("language = de\nfps60 = 1\n", "language = de\n");
        let (never, noted, goes_off) = ((false, false), (true, false), (true, true));
        assert_eq!(start(on, true), (never, says("1")), "nothing is noted");
        crate::settings::notes_sixty(&settings).unwrap();
        assert_eq!(start(on, true), (goes_off, says("0")));
        // The note is gone with that.
        assert_eq!(start(on, true), (never, says("1")));
        // Chosen in the launcher, whose word this file goes before.
        crate::settings::notes_sixty(&settings).unwrap();
        assert_eq!(start(by_the_launcher, true), (goes_off, says("0")));
        // Off since, or said outside: nothing is written, and the note says no more.
        crate::settings::notes_sixty(&settings).unwrap();
        assert_eq!([start(on, false), start(on, true)], [(noted, says("1")), (never, says("1"))]);
        // A safe start in between, which goes without it by a variable from outside: the note is there for the start behind it.
        crate::settings::notes_sixty(&settings).unwrap();
        std::fs::write(menu_path(&settings), on).unwrap();
        assert_eq!((sixty_off_after_a_loss(&settings, false, true), menu_values(&settings).get("fps60").map(String::as_str)), (never, Some("1")));
        assert_eq!(start(on, true), (goes_off, says("0")));
        std::fs::remove_dir_all(&at).unwrap();
    }

    #[test]
    fn rows_are_there_and_say_what_the_parts_read() {
        assert!(super::super::super::extra::start("controls").is_some());
        for (row, ..) in ROWS {
            assert!(super::super::super::extra::start(row).is_some(), "{row}");
        }
        let of = |row: &str, value| said(ROWS.iter().position(|r| r.0 == row).unwrap(), value);
        // (`ngx` in the file is from builds whose automatic was called so.)
        assert_eq!(["auto", "ngx", "xiaohu-native", "streamline"].map(|v| of("fg_backend", v)), ["", "", "ngx", "streamline"]);
        assert_eq!((of("tearing", "0"), of("recording_threads", "title"), of("stream_budget", "3000")), ("1".into(), "5".into(), "3000".into()));
    }

    /// Each of the betas is on by itself where its row is for the PC, and nowhere else.
    #[test]
    fn the_betas_are_on_by_themselves_where_their_rows_are_open() {
        let nvidia = Here { nvidia: true, radeon: false, little_memory: false, wine: false };
        let (radeon, intel) = (Here { nvidia: false, radeon: true, ..nvidia }, Here { nvidia: false, ..nvidia });
        let of = |here: Here| ["more_shaders", "faster_rays", "shorter_waits"].map(|row| is_by_itself(row, here));
        assert_eq!([of(nvidia), of(radeon), of(intel)], [[true; 3], [false; 3], [false, false, true]]);
        assert_eq!([of(Here { little_memory: true, ..nvidia }), of(Here { wine: true, ..nvidia })], [[false, true, true], [true, true, false]]);
        for here in [nvidia, radeon, intel] {
            assert_eq!(is_by_itself("light_halves", here), crate::engine::light_halves::BY_ITSELF);
            // (With every card: what it brings runs only where ray tracing is off.)
            assert_eq!(is_by_itself(RAYLESS, here), crate::engine::parts::RAYLESS_LIGHT_BY_ITSELF);
            assert_eq!(is_by_itself(TIMING, here), here.nvidia);
            assert_eq!(is_by_itself(super::super::extra_fps::ROW, here), extra_by_itself_on(here.nvidia, SIMPLER_HERE.load(Relaxed)));
            assert!(["second_queue", "far_detail", "leaner_objects", "rt_faster"].iter().all(|row| !is_by_itself(row, here)));
        }
        assert_eq!([extra_by_itself_on(true, true), extra_by_itself_on(false, true), extra_by_itself_on(true, false)], [true, false, false]);
        // Their rows are Off and On, and name what the parts read; each default token exists in its row's values.
        for row in BY_THEMSELVES {
            let of = &super::super::super::extra::STARTS[super::super::super::extra::start(row).unwrap()];
            assert_eq!((of.first, of.values[0].0, of.values[1].0), (variable_of(row), "0", "1"), "{row}");
            assert!(of.values.iter().any(|(value, _)| *value == value_by_itself(row)), "{row}");
        }
        assert_eq!([value_by_itself(super::super::extra_fps::ROW), value_by_itself(SIMPLER)], ["1", "2"]);
    }

    /// "Small things sooner" is on where nobody chose, but not for who wants the best picture or more of what is far.
    #[test]
    fn small_things_go_sooner_by_themselves_but_not_against_a_choice() {
        for preset in [None, Some("custom"), Some("ultra"), Some("low"), Some("medium"), Some("high")] {
            assert!(simpler_by_itself(preset, false), "{preset:?}");
            assert!(!simpler_by_itself(preset, true), "{preset:?}");
        }
        for preset in ["veryhigh", "max", "pro", "photo"] {
            assert!(!simpler_by_itself(Some(preset), false), "{preset}");
        }
        assert_eq!(["optimised", "faster_rays"].map(value_by_itself), ["2", "1"]);
        assert_eq!(early("optimised", value_by_itself("optimised")), Some("2"));
        // An Off is the player's word.
        assert_eq!(early("optimised", "0"), None);
    }

    /// Only a card of NVIDIA's of 10 to 12 GB with rays and some five million points a frame gets the parts that give memory back.
    #[test]
    fn a_card_that_will_be_full_gives_memory_back() {
        const MIB: u64 = 1 << 20;
        let (whole, wide) = (Some(1.0), Some((3440, 1440)));
        let on = |card, mib: u64, output, scale, rays| fills_the_card(card, mib * MIB, output, scale, rays);
        let (rtx, amd) = (Some("NVIDIA GeForce RTX 5070"), Some("AMD Radeon RX 7700 XT"));
        for mib in [10_053, 11_943, 12_010] {
            assert!(on(rtx, mib, wide, whole, true) && on(rtx, mib, Some((3840, 2160)), whole, true), "{mib}");
            assert!(!on(rtx, mib, wide, whole, false) && !on(amd, mib, wide, whole, true) && !on(None, mib, wide, whole, true), "{mib}");
            // Quality at that size, 1440p whole, and a size or a part nobody knows.
            assert!(!on(rtx, mib, wide, Some(0.667), true) && !on(rtx, mib, Some((2560, 1440)), whole, true), "{mib}");
            assert!(!on(rtx, mib, None, whole, true) && !on(rtx, mib, wide, None, true), "{mib}");
        }
        for mib in [0, 8_188, 16_303] {
            assert!(!on(rtx, mib, wide, whole, true), "{mib}");
        }
    }

    #[test]
    fn a_card_of_10_or_11_gb_is_known_by_what_it_shows() {
        const MIB: u64 = 1 << 20;
        let rtx = Some("NVIDIA GeForce RTX 3080");
        // (An RTX 3080 shows 10,053; 10,240 is how a run on a larger card is held to as much.)
        assert!([10_053, 10_240, 11_048, 11_264].iter().all(|&mib| ten_gb(rtx, mib * MIB)));
        assert!(![0, 6_141, 8_192, 11_943, 12_086, 16_303].iter().any(|&mib| ten_gb(rtx, mib * MIB)));
        assert!(!ten_gb(Some("AMD Radeon RX 6700"), 10_053 * MIB) && !ten_gb(None, 10_053 * MIB));
        // Such a card then has what a full one of 10 to 12 GB gets, with generated pictures as well.
        assert_eq!([false, true].map(|generates| pack_for(None, generates, false, true)), [Pack::Full; 2]);
    }

    #[test]
    fn the_wider_savings_are_for_nvidias_cards_that_can_run_full() {
        const MIB: u64 = 1 << 20;
        let (rtx, amd) = (Some("NVIDIA GeForce RTX 4070"), Some("AMD Radeon RX 7700 XT"));
        // Cards of 6, 8, 10 and 12 GB, with or without the set's own word for it.
        assert!([6_141, 7_891, 10_053, 12_010].iter().all(|&mib| saves_wider(None, rtx, mib * MIB) && saves_wider(Some(true), rtx, mib * MIB)));
        assert!(!saves_wider(Some(false), rtx, 7_891 * MIB) && !saves_wider(None, amd, 7_891 * MIB) && !saves_wider(None, None, 7_891 * MIB));
        // Not one of 16 or 24 GB, nor one nobody knows the size of.
        assert!(!saves_wider(None, rtx, 16_303 * MIB) && !saves_wider(None, rtx, 24_564 * MIB) && !saves_wider(None, rtx, 0));
        // Nothing that gives targets back, keeps fewer textures or makes them coarser.
        for other in ["FREE_DEAD_TARGETS", "DEAD_BY_PAGES", "VRAM_HEADROOM", "KEPT_BY_ROOM", "VRAM_PRESSURE", "CARD_LINE", "VRAM_RESERVE"] {
            assert!(WIDER_ONES.into_iter().chain(widest_ones(false)).all(|name| !name.ends_with(other)), "{other}");
        }
        // The one that chooses programs is the one the process that only compiles is told of.
        assert!(WIDER_ONES.contains(&NORMALS) && WIDEST_ONES.contains(&NORMALS));
        // And what asks for memory in the middle of play, hands used pieces on sooner, or moves structures for rays, comes with no word for many.
        assert!(!widest_ones(false).any(|name| ["LAZY_COPIES", "SPACE_TIGHT_HEAPS", "LAZY_UAV_BIRTH", "RT_SMALL_FILES"].iter().any(|other| name.ends_with(other))));
    }

    /// A player's RTX 3060 Ti with "60 fps" had no set at all and ran 432 MiB over what Windows gave it: with the switch it has the package for 8 GB.
    #[test]
    fn the_package_for_eight_counts_with_sixty_only_if_asked() {
        const MIB: u64 = 1 << 20;
        if std::env::var_os(WITH_SIXTY).is_none() {
            assert!(!xiaohu_native_core::switch::on(WITH_SIXTY), "off by itself");
        }
        let may = |with: bool| May { sixty: with, ..May::default() };
        let start = Start {
            card_set: None,
            pack: None,
            sixty: true,
            card: Some("NVIDIA GeForce RTX 3060 Ti"),
            limited: 8_024 * MIB,
            held: 8_024 * MIB,
            generates: false,
            fills: false,
            mode: false,
        };
        // (The process that only compiles goes by the same, so the rays' programs are made in the right form before play.)
        assert!(!sets_keep_normals(start, may(false)) && sets_keep_normals(start, may(true)));
        // A card of 12 GB has the set for a full one without "60 fps" alone, in the game and so here too.
        let twelve = Start { card: Some("NVIDIA GeForce RTX 4070"), limited: 12_010 * MIB, held: 12_010 * MIB, fills: true, ..start };
        assert!(!sets_keep_normals(twelve, may(true)) && sets_keep_normals(Start { sixty: false, ..twelve }, may(true)));
        // A word against the package goes first, with the switch as without it; and another maker's card has none.
        assert!(!sets_keep_normals(Start { pack: Some(false), ..start }, may(true)));
        assert!(!sets_keep_normals(Start { card: Some("AMD Radeon RX 7600"), ..start }, may(true)));
    }

    #[test]
    fn small_cards_have_the_small_savings_with_generated_pictures_too_if_asked() {
        if std::env::var_os(WITH_GENERATED).is_none() {
            assert!(!xiaohu_native_core::switch::on(WITH_GENERATED), "off by itself");
        }
        let fits = |card, mib: u64| eight_gb_pack_fits(Some(card), mib << 20);
        let eight = fits("NVIDIA GeForce RTX 4060", 7_957);
        assert!(saves_with_generated(None, None, true, eight) && saves_with_generated(Some(true), Some(true), true, eight));
        // Without generated pictures the package gives them; a word against it or against the set goes first.
        assert!(!saves_with_generated(None, None, false, eight));
        assert!(!saves_with_generated(Some(false), None, true, eight) && !saves_with_generated(None, Some(false), true, eight));
        // Not a larger card, nor another maker's.
        assert!(!saves_with_generated(None, None, true, fits("NVIDIA GeForce RTX 4070", 12_010)) && !saves_with_generated(None, None, true, fits("AMD Radeon RX 7600", 8_176)));
        // None of them chooses programs (the process that only compiles hears nothing of this) or takes detail of a texture.
        for other in ["RAY_NORMALS", "VRAM_HEADROOM", "CARD_LINE", "VRAM_PRESSURE"] {
            assert!(SMALL_ONES.iter().all(|name| !name.ends_with(other)), "{other}");
        }
    }

    /// The process that only compiles hears of the normals wherever the game's start turns a set for full cards on by itself, and nowhere else.
    #[test]
    fn who_only_compiles_knows_which_sets_the_game_will_have() {
        let keep = |s: Start| sets_keep_normals(s, May::default());
        const MIB: u64 = 1 << 20;
        let (rtx, amd) = (Some("NVIDIA GeForce RTX 4060"), Some("AMD Radeon RX 7600"));
        let eight = Start { card_set: None, pack: None, sixty: false, card: rtx, limited: 7_891 * MIB, held: 7_891 * MIB, generates: false, fills: false, mode: false };
        // The package for 8 GB, by itself since 4.2.4; with generated pictures the older set, also with "60 fps".
        assert!(keep(eight));
        assert!(keep(Start { generates: true, ..eight }) && keep(Start { generates: true, sixty: true, ..eight }));
        // With "60 fps" the package stays away, with a word against it too, and on another maker's card. Asked for by its word it is there with "60 fps" too.
        assert!(!keep(Start { sixty: true, ..eight }) && !keep(Start { pack: Some(false), ..eight }));
        assert!(!keep(Start { card: amd, ..eight }) && !keep(Start { card: None, ..eight }));
        assert!(keep(Start { pack: Some(true), sixty: true, ..eight }));
        // The set's own word, somebody's or the one the game's start gave before it started this process: off is off, on is as the card's size has it.
        assert!(!keep(Start { card_set: Some(false), ..eight }) && keep(Start { card_set: Some(true), ..eight }));
        assert!(keep(Start { card_set: Some(true), sixty: true, card: amd, ..eight }));
        // A card of 12 GB: only where it is about to be full, or with the row "8 GB mode"; one of 16 never.
        let twelve = Start { limited: 12_010 * MIB, held: 12_010 * MIB, ..eight };
        assert!(!keep(twelve) && keep(Start { fills: true, ..twelve }) && keep(Start { mode: true, ..twelve }));
        assert!(!keep(Start { fills: true, sixty: true, ..twelve }) && !keep(Start { generates: true, ..twelve }));
        // (Asked for by a word on a card it is not for, the package is not on, and what a full card of 12 GB gets is not either: as the game has it.)
        assert!(!keep(Start { pack: Some(true), fills: true, ..twelve }));
        let sixteen = Start { limited: 16_303 * MIB, held: 16_303 * MIB, ..eight };
        assert!(!keep(Start { mode: true, generates: true, ..sixteen }) && !keep(Start { mode: true, limited: 0, held: 0, ..eight }));
        assert!(!keep(Start { card_set: Some(true), ..sixteen }));
        // Held to 8 GB by the limit the menu keeps, which only `limit.rs` in the game knows: such a card is one of 8 GB there, with generated pictures, with
        // the mode and with the set's word. (Not for the package, which the game's start decides before it knows that limit.)
        let held = 8_192 * MIB;
        assert!(keep(Start { generates: true, held, ..twelve }) && keep(Start { generates: true, held, ..sixteen }));
        assert!(keep(Start { mode: true, held, ..sixteen }) && keep(Start { card_set: Some(true), held, ..sixteen }));
        assert!(!keep(Start { held, ..twelve }) && !keep(Start { held, ..sixteen }));
        // The game's start goes by the same function.
        assert_eq!([pack_for(None, false, true, false), pack_for(None, true, true, false), pack_for(None, true, false, true)], [Pack::Eight, Pack::None, Pack::Full]);
        assert_eq!([pack_for(Some(true), true, true, true), pack_for(Some(true), false, false, true), pack_for(Some(false), false, true, true)], [Pack::Eight, Pack::EightNotHere, Pack::Full]);
        // All that the sets turn on has the normals among it, on every size they are for.
        assert!(SETS_BELOW == 25 << 29 && [NORMALS, CARD_SET, MODE].iter().all(|name| name.starts_with("XIAOHU_NATIVE_")));
    }

    /// The process that only compiles reads the same row and knows its parts.
    #[test]
    fn leaner_objects_is_read_before_compiling() {
        assert!(ROWS.iter().any(|r| r.0 == "leaner_objects" && r.1 == crate::render::leaner_objects::SWITCH));
        assert!(CHOOSE_PROGRAMS.contains(&crate::render::leaner_objects::SWITCH));
        assert!(crate::render::leaner_objects::PARTS.iter().all(|part| CHOOSE_PROGRAMS.contains(part)));
        assert!(NVIDIA_ALONE.contains(&"leaner_objects"));
    }

    #[test]
    fn eight_gb_pack_respects_budget_cap_and_skips_card_line() {
        const MIB: u64 = 1 << 20;
        let rtx = Some("NVIDIA GeForce RTX 4070");
        let amd = Some("AMD Radeon RX 7700 XT");
        // 12 GB card held to 8192 MiB via CARD_BUDGET_MB matches; uncapped 12 GB does not.
        assert_eq!(effective_card_memory(12_000 * MIB, Some("8192")), 8_192 * MIB);
        assert_eq!(effective_card_memory(12_000 * MIB, None), 12_000 * MIB);
        assert!(eight_gb_pack_fits(rtx, effective_card_memory(12_000 * MIB, Some("8192"))));
        assert!(eight_gb_pack_fits(rtx, 7_891 * MIB));
        assert!(!eight_gb_pack_fits(rtx, 12_000 * MIB));
        assert!(!eight_gb_pack_fits(amd, 8_192 * MIB));
        // Without a word it goes with cards that generate nothing; a word goes before that.
        assert!(eight_gb_pack_on(None, false) && !eight_gb_pack_on(None, true));
        assert!(eight_gb_pack_on(Some(true), true) && !eight_gb_pack_on(Some(false), false));
        // Package disables CARD_LINE by default so zero-loss parts run without mip loss unless requested.
        assert!(EIGHT_GB_PACK_VARS.contains(&("XIAOHU_NATIVE_CARD_LINE", "0")));
        assert!(EIGHT_GB_PACK_VARS.contains(&("XIAOHU_NATIVE_KEPT_BY_ROOM", "1")));
        assert!(EIGHT_GB_PACK_VARS.contains(&("XIAOHU_NATIVE_VRAM_HEADROOM", "1")));
        // What makes textures coarser is in neither set.
        assert!(EIGHT_GB_PACK_VARS.iter().map(|v| v.0).chain(FULL_CARD).all(|name| name != "XIAOHU_NATIVE_VRAM_PRESSURE"));
    }
}
