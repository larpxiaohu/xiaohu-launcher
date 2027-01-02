//! What the player set (`docs/PC_SYSTEM.md`, "Settings"): `settings.ini` beside the saves, and what comes of it.
//!
//! An option is one of three kinds. Most are the engine's: fields of its own settings, for which the console's version has no menu. They go into
//! every block of settings the engine is about to make current ([`applying`]), so that already the first one has them. Some are ours, and who hears
//! of those stands in [`tell`]. The rest are options of the program that ran this game before: there is nothing for them here yet. They stay in the
//! file as they are, and the log names those that would change something.
//!
//! The file is the player's: a key is only ever replaced in its line, when the player changes it here. An environment variable that says the same
//! wins over it. Under it lies what the player set in Classic, whose files are read and never written ([`classic`]): `default` is what Classic has, and
//! as the engine has it (or we) where nobody chose anything there. `own` in the file is that whatever Classic has.
pub(crate) mod by_screen;
mod classic;
mod controller;
mod file;
mod flare_floor;
pub(crate) mod fog_cap;
mod handheld;
mod level_bias;
pub(crate) mod optimised;
pub(crate) mod shape;
mod sooner;
pub(crate) mod tries;
mod vram_distance;
pub(crate) mod world_at_speed;

pub use classic::begin as begin_with_classics;
pub(crate) use classic::{Held, console_instead, held, is_small};
pub use controller::{bind_pad, keep_macro};

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use xiaohu_native_core::patience::Patience;
use xiaohu_native_game::hooks::SettingsManager;
use xiaohu_native_game::settings::{BLOCK_SIZE, Kind, Light, Ours, REFLEX_OFF_ONCE, SETTINGS, ScreenEffect, Setting, Target, When, anothers_key, anothers_value, size, size_of, value_today};

use crate::engine;

/// An option, and what the player wants of it.
struct Opt {
    def: &'static Setting,
    /// Which of its choices stands in the file; none: as the engine has it, or we.
    pick: Option<usize>,
    /// What an environment variable says.
    env: Option<f64>,
    /// What the player has in Classic.
    classic: Option<f64>,
    /// Nobody chose that: the launcher's mode has it so.
    by_mode: bool,
    /// The file says [`OWN`]: whatever Classic has does not count.
    alone: bool,
    /// The engine's own value, as its first settings have it.
    own: Option<f64>,
    /// What the engine got at its first settings, for a row that waits for the next start ([`start_rows_wait`]); none: its own stayed.
    begun: Option<f64>,
}

impl Opt {
    fn value(&self) -> Option<f64> {
        self.env.or_else(|| self.pick.map(|i| self.def.choices[i].value)).or_else(|| self.of_classic())
    }

    /// Whether the player chose it, here, in Classic or by a variable.
    fn is_chosen(&self) -> bool {
        self.env.is_some() || self.pick.is_some() || (self.of_classic().is_some() && !self.by_mode)
    }

    /// What Classic says, if that counts here.
    fn of_classic(&self) -> Option<f64> {
        self.classic.filter(|_| !self.alone)
    }

    /// The text of the choice that counts, if it is one of the option's.
    fn chosen_text(&self) -> Option<&'static str> {
        let value = self.value()?;
        self.def.choices.iter().find(|c| (c.value - value).abs() < 1e-4).map(|c| c.text)
    }

    /// The value the engine is to have; none: its own stays. Without its temporal anti-aliasing the engine stops counting its pictures, and the grain it
    /// cuts the edges of leaves with is the same in every one: DLSS and FSR average nothing then, and what moves flickers. So 0 is for the engine's own
    /// upscaler alone (its pass for that does not run under DLSS and FSR anyway).
    /// The most frames a second go by the screen where nobody chose a number ([`by_screen`]), and how many textures get finer in a frame by what was
    /// prepared, if that is asked for ([`sooner`]).
    fn for_engine(&self, upscaled: bool) -> Option<f64> {
        self.value()
            .filter(|&v| !(upscaled && self.def.key == TAA && v == 0.0))
            .or_else(|| self.unblurred())
            .or_else(|| by_screen::in_force(self))
            .or_else(|| sooner::in_force(self))
    }

    /// Motion blur and the blur of what is out of focus are off where nobody chose them, in every mode: the picture has more detail without. (`own` in the
    /// file is the engine's, as ever.)
    fn unblurred(&self) -> Option<f64> {
        let blurs = self.def.key == "motion_blur" || self.def.target == Target::ScreenEffect(ScreenEffect::DepthOfField);
        (blurs && !self.alone).then_some(0.0)
    }

    /// A value as the file would have it.
    fn text(&self, v: f64) -> String {
        match (self.def.choices.iter().find(|c| (c.value - v).abs() < 1e-4), self.def.target) {
            (Some(c), _) => c.text.into(),
            (None, Target::OutputSize { .. }) => {
                let (w, h) = size_of(v);
                format!("{w}x{h}")
            }
            _ => format!("{}", (v * 1000.0).round() / 1000.0),
        }
    }
}

/// The row of the engine's own temporal anti-aliasing ([`Opt::for_engine`]).
const TAA: &str = "taa";

/// Whether DLSS or FSR upscales, as far as the player's choice goes (nothing chosen: one of them does).
fn upscaled(opts: &[Opt]) -> bool {
    opts.iter().find(|o| o.def.target == Target::Upscaler).and_then(Opt::value) != Some(0.0)
}

struct State {
    path: PathBuf,
    /// Why nothing of what stands in the file counts.
    unread: Option<String>,
    /// What was turned off because the card was lost with it, and what to say of that.
    turned_off: Option<(Vec<&'static str>, String)>,
    opts: Vec<Opt>,
    /// The size of the pictures the engine makes, once its first settings are current.
    output: Option<(u32, u32)>,
    /// What of the engine's own the player changed, and the engine has not heard of.
    changed: Vec<&'static str>,
    /// Last `object_detail_distance` written into a settings block, restored if world LOD init resets it to `1.0`.
    applied_lod: Option<f32>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn state() -> MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---- The file and the environment ---------------------------------------------------------------------------------------------------------

/// The choice of `of` with this text, or with this number; `Some(None)`: `default`; none: it has no such choice.
fn choice(of: &Setting, text: &str) -> Option<Option<usize>> {
    if text.eq_ignore_ascii_case("default") {
        return Some(None);
    }
    let by_text = of.choices.iter().position(|c| c.text.eq_ignore_ascii_case(text));
    let by_number = || text.parse::<f64>().ok().and_then(|n| of.choices.iter().position(|c| (c.value - n).abs() < 1e-4));
    by_text.or_else(by_number).map(Some)
}

/// A part of the whole: "75%", "0.75".
fn part(text: &str, from: f64, to: f64) -> Option<f64> {
    let part = match text.strip_suffix('%') {
        Some(percent) => percent.trim().parse::<f64>().ok()? / 100.0,
        None => text.parse().ok()?,
    };
    (from..=to).contains(&part).then_some(part)
}

/// What the text of an option's environment variable means.
fn meant(of: &Setting, text: &str) -> Option<f64> {
    let text = text.trim();
    let word = text.to_ascii_lowercase();
    match of.target {
        // (Any rate, not only those of the menus.)
        Target::Field { .. } => text.parse::<u32>().ok().filter(|n| (1..=1000).contains(n)).map(f64::from),
        Target::DrawScale => part(text, 0.2, 1.5),
        // (Any size between the menu's, as Classic takes them.)
        Target::UpscalerScale if text.trim_end_matches('%').trim().parse::<f64>().is_ok() => part(text, 0.33, 1.0),
        Target::Sharpening if text.parse::<f64>().is_ok() => part(text, 0.0, 1.0),
        Target::CrowdDensity | Target::TrafficDensity => part(text, 0.0, 1.5),
        Target::CarDetailDistance => part(text, f64::from(engine::car_detail::LEAST), f64::from(engine::car_detail::MOST)),
        // (Xiaohu Native's variables take any number of these.)
        Target::Ours(Ours::Adapter | Ours::Monitor) => text.trim_start_matches('#').parse().ok().filter(|n| (1.0..=16.0).contains(n)),
        Target::Ours(Ours::Pace) if text.parse::<u32>().is_ok() => text.parse().ok().filter(|n| (0.0..=64.0).contains(n)),
        Target::Ours(Ours::PreloadWorkers) if text.parse::<u32>().is_ok() => text.parse().ok().filter(|n| (0.0..=64.0).contains(n)),
        Target::Ours(Ours::PauseIdle) if text.parse::<u32>().is_ok() => text.parse().ok(),
        // (Any rate somebody can still see something at; words like "on" must not turn into 1 FPS.)
        Target::Ours(Ours::BackgroundFps) => match word.as_str() {
            "off" | "false" | "no" => Some(0.0),
            _ => text.parse::<u32>().ok().map(f64::from).filter(|&n| n == 0.0 || (5.0..=240.0).contains(&n)),
        },
        Target::Light(Light::Rays) => match (choice(of, text).flatten(), word.as_str()) {
            (Some(i), _) => Some(of.choices[i].value),
            (None, "off" | "false" | "no") => Some(0.0),
            (None, "on" | "true" | "yes") => Some(1.0),
            _ => None,
        },
        Target::Light(Light::Estimate | Light::Neutral | Light::Reflections | Light::Air | Light::Mirror) if text.parse::<f64>().is_ok() => {
            text.parse().ok().filter(|n| (0.0..=16.0).contains(n))
        }
        Target::Ours(Ours::SpeakerVolume) => part(text, 0.0, 8.0),
        Target::Exposure if word != "off" => text.parse().ok().filter(|v| (-2.0..=2.0).contains(v)),
        Target::HudScale => part(text, 0.5, 1.5),
        Target::FrameWarpReach => text.trim_end_matches('°').trim().parse().ok().filter(|v| (0.5..=15.0).contains(v)),
        // (As a number: how many pictures there are then for each the engine makes.)
        Target::FrameGeneration if text.parse::<u32>().is_ok() => match text.parse().unwrap_or(0) {
            0u32 => Some(0.0),
            n @ 1..=6 => Some(f64::from(n.max(2) - 1)),
            _ => None,
        },
        // (The plain words for the model without rays: one lighter or heavier than the card's own, `render/dlss.rs`.)
        Target::DlssPreset if word == "faster" => Some(f64::from(crate::render::dlss::FASTER)),
        Target::DlssPreset if word == "sharper" => Some(f64::from(crate::render::dlss::SHARPER)),
        Target::RrPreset if word == "lighter" => Some(f64::from(crate::render::rr::LIGHTER)),
        // (A letter or its number, also of models the menu does not have; 0: the library's own choice.)
        Target::DlssPreset | Target::RrPreset => match (text.parse::<u32>(), word.as_bytes()) {
            (Ok(n @ 0..=15), _) => Some(f64::from(n)),
            (_, [letter @ b'a'..=b'o']) => Some(f64::from(letter - b'a' + 1)),
            _ => None,
        },
        Target::DisplayMode => match word.as_str() {
            "windowed" | "window" | "0" => Some(0.0),
            "borderless" | "borderless-fullscreen" | "borderless_fullscreen" | "fullscreen" | "exclusive" | "1" => Some(1.0),
            _ => None,
        },
        _ => match (choice(of, text).flatten(), word.as_str()) {
            (Some(i), _) => Some(of.choices[i].value),
            (None, "off" | "false" | "no") => of.choices.iter().any(|c| c.value == 0.0).then_some(0.0),
            (None, "on" | "true" | "yes") => of.choices.iter().find(|c| c.text.eq_ignore_ascii_case("on")).map(|c| c.value),
            _ => None,
        },
    }
}

fn environment(of: &Setting) -> Option<f64> {
    let name = of.env?;
    let text = std::env::var(name).ok()?;
    let mut value = meant(of, &text);
    if value.is_none() && of.target == Target::Ours(Ours::Adapter) && !text.trim().is_empty() {
        // (By a part of its name too, as the parts before the game take it.)
        value = xiaohu_native_core::classic::card_place(&crate::render::card_names(), &text).map(|i| (i + 1) as f64);
    }
    if value.is_none() {
        tracing::warn!("settings: {name}={text} is nothing {} can be; the file counts", of.key);
    }
    value
}

/// In the file: as the game has it (or we), whatever Classic has.
const OWN: &str = "own";

/// The options as `file` has them, and Classic under it. Of a key that stands there twice the last value counts that is one.
fn options(path: &Path, file: &file::File) -> Vec<Opt> {
    let of_classic = xiaohu_native_core::classic::carried();
    let here = classic::Here { cards: &crate::render::card_names, saves: &|| classic::a_save_is_there(path) };
    let chosen = std::env::var(CHOSEN_FOR_NATIVE).ok();
    let counts = |def: &Setting| def.target != Target::Reflex || reflex_chosen_for_native(chosen.as_deref());
    let from_classic = |def: &Setting| of_classic.setting(def.key).filter(|_| counts(def)).and_then(|word| classic::value(def, word, &here));
    let mut opts: Vec<_> = SETTINGS.iter().map(|def| Opt { def, pick: None, env: environment(def), classic: from_classic(def), by_mode: of_classic.is_by_mode(def.key), alone: false, own: None, begun: None }).collect();
    for line in file.strays() {
        tracing::warn!("settings: {} line {line}: no `key = value`", path.display());
    }
    for e in file.entries() {
        let at = format!("{} line {}", path.display(), e.line);
        let Some(o) = opts.iter_mut().find(|o| o.def.key == e.key) else {
            if anothers_key(e.key) {
                tracing::debug!("settings: {at}: {} is another program's, and stays as it is", e.key);
            } else {
                tracing::warn!("settings: {at}: nobody knows `{}`", e.key);
            }
            continue;
        };
        if e.value.eq_ignore_ascii_case(OWN) {
            (o.pick, o.alone) = (None, true);
            continue;
        }
        // (A render scale by hand between two percents is the nearest one.)
        let by_hand = |value: &str| xiaohu_native_game::settings::nearest_render_scale(value).filter(|_| o.def.target == Target::UpscalerScale).map(Some);
        match choice(o.def, value_today(e.key, e.value)).or_else(|| by_hand(e.value)) {
            Some(pick) => (o.pick, o.alone) = (pick, false),
            None if anothers_value(e.key, e.value) => {
                o.pick = None;
                tracing::info!("settings: {at}: {} = {} is another program's; here it is the default", e.key, e.value);
            }
            None => tracing::warn!("settings: {at}: {} is one of {}, not `{}`", e.key, file::values(o.def), e.value),
        }
    }
    let by_card = |o: &Opt| (o.def.key == RAYS && of_classic.setting(RAYS) == Some(xiaohu_native_core::classic::BY_RAYS)) || o.by_mode;
    // (Which card draws may stand in either file, so what goes by the card comes last.)
    // (Every card is let in: that is how the launcher starts Native on a Radeon.)
    let any = xiaohu_native_core::cards::any();
    if any || opts.iter().any(by_card) {
        let chosen = opts.iter().find(|o| o.def.target == Target::Ours(Ours::Adapter)).and_then(Opt::value);
        let cards = crate::render::cards_to_choose();
        let card = classic::drawing(chosen, &cards);
        let radeon = any && card.is_some_and(|(name, _)| is_radeon(name));
        if radeon {
            waits_for_a_choice_here(&mut opts);
        }
        within(&mut opts, |o| by_card(o) || (radeon && o.def.key == RAYS), card);
    }
    // (Behind what goes by the card: its rows are smaller than a small card's.)
    if handheld::asked() != handheld::Asked::No {
        handheld::fill(&mut opts, handheld::asked(), crate::system::ram::is_small());
    }
    // (The launcher's K for a fast RTX 30 is no player's choice: the card has it by itself too, and the lighter model is to take its place.)
    let lighter = xiaohu_native_core::switch::on("XIAOHU_NATIVE_DLSS_LIGHTER");
    clear_by_mode_dlss_preset(&mut opts, lighter || crate::render::dlss::card_defaults_on());
    opts
}

/// When Native chooses the DLSS model by card and mode, drop the launcher's mode-line default
/// (`by_mode`), while keeping any explicit player choice from the environment, F1, or Classic's files.
fn clear_by_mode_dlss_preset(opts: &mut [Opt], by_card: bool) {
    if !by_card {
        return;
    }
    for o in opts.iter_mut().filter(|o| o.def.target == Target::DlssPreset && o.by_mode) {
        (o.classic, o.by_mode) = (None, false);
    }
}

const RAYS: &str = "ray_tracing";

/// Without rays the engine's probes make their light at the least effort, where nobody chose one ([`less_of_what_is_drawn_over`]). Off until a run has shown
/// the same pictures: the shine of rough things and the reflections come from the same passes.
const LESS_PROBES: &str = "XIAOHU_NATIVE_RAYLESS_PROBES";
const PROBES: &str = "global_illumination_quality";

/// Without rays every texel of the light that the engine's probes give walls and floors is written over by the estimate of ours (`shaders/estimate.hlsl`,
/// `raise`), so how good it is shows nowhere. What the player chose, here or in Classic, stays, and so does the engine's own with `own` in the file.
fn less_of_what_is_drawn_over(opts: &mut [Opt]) {
    let of = |found: &dyn Fn(&Opt) -> bool| opts.iter().find(|o| found(o)).and_then(Opt::value);
    // (Nothing chosen: the engine has rays, and the estimate is there.)
    let drawn_over = of(&|o| o.def.key == RAYS) == Some(0.0) && of(&|o| o.def.target == Target::Light(Light::Estimate)) != Some(0.0);
    let Some(o) = opts.iter_mut().find(|o| o.def.key == PROBES).filter(|o| drawn_over && !o.is_chosen() && !o.alone) else { return };
    let Some(low) = choice(o.def, "low").flatten().map(|i| o.def.choices[i].value) else { return };
    (o.classic, o.by_mode) = (Some(low), true);
    tracing::info!("settings: without rays the light of the engine's probes is written over by ours: {PROBES} is low, as nobody chose it ({LESS_PROBES}=0: not)");
}

/// `XIAOHU_NATIVE_LAMPS_NOT_BY_CLASSIC=0` reverts to inheriting Classic's raised `rt_local_shadows` (ON by default: Native cannot show per-lamp ray structures yet).
const LAMPS_NOT_BY_CLASSIC: &str = "XIAOHU_NATIVE_LAMPS_NOT_BY_CLASSIC";
/// `XIAOHU_NATIVE_RADEON_LAMPS_CAP=1` (off by default): cap `rt_local_shadows` to `low` on Radeon cards even when chosen in Native,
/// avoiding multi-wave local-lamp shadow compute hangs on RDNA 2/3.
const RADEON_LAMPS_CAP: &str = "XIAOHU_NATIVE_RADEON_LAMPS_CAP";
const LAMPS: &str = "rt_local_shadows";

fn lamps_not_by_classic_of(raw: Option<&str>) -> bool {
    !matches!(raw.map(str::trim).unwrap_or("").to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
}

/// `XIAOHU_NATIVE_LAMP_STRUCTURES`: `1` shows the lamps' own structures for rays to the programs, `0` never (`render/views.rs`).
const LAMP_STRUCTURES: &str = "XIAOHU_NATIVE_LAMP_STRUCTURES";
/// `XIAOHU_NATIVE_LAMPS_BY_SETTING=1` (off by itself; after pull request 32, where it was so without a word): [`LAMPS`] above `low` is enough to have them
/// shown, on an NVIDIA card, and what was chosen in Classic alone counts here then. Off until a run with lamps behind walls has shown the shadows.
const LAMPS_BY_SETTING: &str = "XIAOHU_NATIVE_LAMPS_BY_SETTING";

/// Whether [`LAMPS_BY_SETTING`] is on, from the switch's raw value already read: unset is off.
fn lamps_by_setting_of(raw: Option<&std::ffi::OsStr>) -> bool {
    raw.is_some_and(|_| xiaohu_native_core::switch::default_on_in(LAMPS_BY_SETTING, raw))
}

/// Whether the settings that count have lamps with structures of their own: [`LAMPS`] above `low`, and rays, without which the engine builds none.
fn lamps_above_low(opts: &[Opt]) -> bool {
    if opts.iter().find(|o| o.def.key == RAYS).and_then(Opt::value) == Some(0.0) {
        return false;
    }
    let Some(o) = opts.iter().find(|o| o.def.key == LAMPS) else { return false };
    let Some(low) = choice(o.def, "low").flatten().map(|i| o.def.choices[i].value) else { return false };
    o.value().is_some_and(|v| v > low)
}

/// Whether the views will show the lamps' structures, as far as that is known before there is a card: what [`LAMP_STRUCTURES`] says itself (`own`) goes
/// first; without a word, where [`LAMPS_BY_SETTING`] is on (`by_setting`), the settings have such lamps (`above_low`) and an NVIDIA card will draw.
/// (`render/views.rs` asks the card itself later, and has the last word.)
fn lamps_will_be_shown(own: Option<bool>, by_setting: bool, above_low: bool, nvidia: bool) -> bool {
    own.unwrap_or(by_setting && above_low && nvidia)
}

fn is_nvidia(name: &str) -> bool {
    let name = name.trim().to_ascii_lowercase();
    name.contains("nvidia") || name.contains("geforce")
}

/// Whether an NVIDIA card will draw, as far as the player chose the card.
fn is_for_an_nvidia(opts: &[Opt]) -> bool {
    let chosen = opts.iter().find(|o| o.def.target == Target::Ours(Ours::Adapter)).and_then(Opt::value);
    classic::drawing(chosen, &crate::render::cards_to_choose()).is_some_and(|(name, _)| is_nvidia(name))
}

fn radeon_lamps_cap_from(raw: Option<&str>) -> bool {
    raw.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

fn radeon_lamps_cap(opts: &mut [Opt], radeon: bool, cap: bool) -> bool {
    if !radeon || !cap || opts.iter().find(|o| o.def.key == RAYS).and_then(Opt::value) == Some(0.0) {
        return false;
    }
    let Some(o) = opts.iter_mut().find(|o| o.def.key == LAMPS) else { return false };
    let Some(low_idx) = choice(o.def, "low").flatten() else { return false };
    let low = o.def.choices[low_idx].value;
    let Some(raised) = o.value().filter(|&v| v > low) else { return false };
    tracing::info!("settings: {LAMPS} = {} capped to low on Radeon ({RADEON_LAMPS_CAP}=1)", o.text(raised));
    o.env = None;
    o.pick = Some(low_idx);
    o.classic = Some(low);
    o.by_mode = true;
    true
}

/// Above `low` the engine builds a structure for rays for each of up to 32 lamps in every frame, and its programs take them out of the heap of views by
/// their numbers. No view of a structure is written there without `XIAOHU_NATIVE_LAMP_STRUCTURES=1` (`render/views.rs` shows nothing in its place), so
/// those rays hit nothing: the player pays for them, and such a lamp shines through walls. Classic shows them. With `not_by_classic` (default ON) what was chosen there alone is `low` here, where lamps have
/// drawn shadows; what is chosen in Native's own settings stays. Whether it is lower now.
fn lamps_nobody_shows(opts: &mut [Opt], not_by_classic: bool) -> bool {
    if opts.iter().find(|o| o.def.key == RAYS).and_then(Opt::value) == Some(0.0) {
        return false;
    }
    let Some(o) = opts.iter_mut().find(|o| o.def.key == LAMPS) else { return false };
    let Some(low) = choice(o.def, "low").flatten().map(|i| o.def.choices[i].value) else { return false };
    let Some(raised) = o.value().filter(|&v| v > low) else { return false };
    let here = o.env.is_some() || o.pick.is_some();
    if here || !not_by_classic {
        tracing::info!(
            "settings: {LAMPS} = {}: structures for rays are built for up to 32 lamps a frame, and Native cannot show them to the programs yet; low is faster and has their drawn shadows{}",
            o.text(raised),
            if here { "" } else { " (kept from Classic because XIAOHU_NATIVE_LAMPS_NOT_BY_CLASSIC=0)" }
        );
        return false;
    }
    tracing::info!("settings: {LAMPS} = {} was chosen in Classic, which can show the lamps' structures for rays; here it is low until it is chosen here ({LAMPS_NOT_BY_CLASSIC}=0: keep Classic's)", o.text(raised));
    (o.classic, o.by_mode) = (Some(low), true);
    true
}

/// `XIAOHU_NATIVE_SUN_RAYS_NOT_BY_CLASSIC=1` (off by itself): [`SUN_RAYS`] above `low` that comes from Classic alone does not count here. Off, because the
/// launcher keeps what is chosen there in Classic's file for either engine: from here nobody can tell who meant Native.
const SUN_RAYS_NOT_BY_CLASSIC: &str = "XIAOHU_NATIVE_SUN_RAYS_NOT_BY_CLASSIC";
const SUN_RAYS: &str = "rt_directional_shadows";

/// Both consoles have `low`: the sun's shadows near by come from its maps, and rays find those of far things alone. Above it rays find them all, a ray for
/// two, four or eight pixels. Where such a ray hits something that moves, the title takes nothing of earlier frames and lets the pattern of its rays stand
/// still: without Ray Reconstruction dots are seen beside cars, and a player who went to Low was rid of them. With `not_by_classic` the engine's own counts
/// again where only Classic's file asks for more. What the environment, Native's own file or the launcher's mode says stays, and so does all of it where the
/// game starts with Ray Reconstruction. Whether it was taken back.
fn sun_rays_by_classic(opts: &mut [Opt], not_by_classic: bool) -> bool {
    let of = |found: &dyn Fn(&Opt) -> bool| opts.iter().find(|o| found(o)).and_then(Opt::value);
    if of(&|o| o.def.key == RAYS) == Some(0.0) || of(&|o| o.def.target == Target::RayReconstruction) == Some(1.0) {
        return false;
    }
    let Some(o) = opts.iter_mut().find(|o| o.def.key == SUN_RAYS) else { return false };
    if o.env.is_some() || o.pick.is_some() || o.by_mode {
        return false;
    }
    let Some(low) = choice(o.def, "low").flatten().map(|i| o.def.choices[i].value) else { return false };
    let Some(raised) = o.value().filter(|&v| v > low) else { return false };
    let said = o.text(raised);
    if !not_by_classic {
        tracing::info!("settings: {SUN_RAYS} = {said} stands in Classic's file, where the launcher writes too; the consoles have low, and above it shadows beside moving cars may show dots ({SUN_RAYS_NOT_BY_CLASSIC}=1: the engine's own until it is chosen here)");
        return false;
    }
    o.classic = None;
    tracing::info!("settings: {SUN_RAYS} = {said} stands in Classic's file, where the launcher writes too; here it is the engine's own until it is chosen in the game's F1 ({SUN_RAYS_NOT_BY_CLASSIC}=0: that file's)");
    true
}

/// Whether ray tracing is active and `rt_directional_shadows` is above Low (opaque near/mid sun shadows are ray-traced).
pub(crate) fn rt_sun_rays_active() -> bool {
    if !crate::render::finds_with_rays() {
        return false;
    }
    state()
        .as_ref()
        .and_then(|s| s.opts.iter().find(|o| o.def.key == SUN_RAYS))
        .and_then(Opt::value)
        .is_some_and(|v| v > 0.0)
}

/// When Crisp shadows is on, holds `shadow_soft_shadows` at `low` (0.0) unless the player chose a value or `= own`.
fn crisp_soft_shadows(key: &str, chosen: Option<f64>, alone: bool, own: f64, crisp_on: bool) -> Option<f64> {
    (crisp_on && key == "shadow_soft_shadows" && chosen.is_none() && !alone && own > 0.0).then_some(0.0)
}

/// Effective drawn scale for the active upscaler (`external`: DLSS/FSR `UpscalerScale`, else engine's `scale::wished`).
fn drawn_scale(opts: &[Opt], external: bool) -> f64 {
    if external {
        opts.iter().find(|o| o.def.target == Target::UpscalerScale).and_then(Opt::value).unwrap_or_else(crate::render::upscaler::part_unsaid)
    } else {
        f64::from(f32::from_bits(crate::scale::wished()))
    }
}

/// Whether the launcher says that [`SUN_RAYS`] was chosen while Native was selected ([`CHOSEN_FOR_NATIVE`]): then it counts, though it stands in Classic's
/// file.
fn sun_rays_chosen_for_native(raw: Option<&str>) -> bool {
    raw.is_some_and(|raw| raw.split(',').any(|key| key.trim().eq_ignore_ascii_case(SUN_RAYS)))
}

fn is_radeon(name: &str) -> bool {
    let name = name.trim().to_ascii_lowercase();
    name.contains("radeon") || name.starts_with("amd ")
}

/// On a Radeon rays and generated pictures are off until somebody chooses them in Native's own settings: next to nobody has tried either there, and what was
/// chosen in Classic was for another engine (nor does the title's own word count, which has the rays on). And DLSS chosen in Classic is FSR here: no
/// Radeon has it, and the engine's own upscaler would draw.
fn waits_for_a_choice_here(opts: &mut [Opt]) {
    for o in opts {
        (o.classic, o.by_mode) = match o.def.target {
            _ if o.def.key == RAYS => (None, false),
            Target::FrameGeneration => (meant(o.def, "off"), false),
            Target::Upscaler if o.classic == meant(o.def, "dlss") => (meant(o.def, "fsr"), o.by_mode),
            _ => continue,
        };
    }
}

/// What nobody chose goes by the card that draws: ray tracing, and on a small card what the launcher's mode asks too much of it. What the player chose, here
/// or in Classic, stays. `by_card`: the options with such a value.
fn within(opts: &mut [Opt], by_card: impl Fn(&Opt) -> bool, card: Option<&(String, u64)>) {
    use classic::Held;
    let small = card.is_some_and(|(_, memory)| classic::is_small(*memory));
    for o in opts.iter_mut().filter(|o| by_card(o)) {
        let held = if o.def.key == RAYS && o.classic.is_none() {
            let (rays, held) = classic::rays(card);
            o.classic = Some(rays);
            held.then_some(Held::Rays)
        } else if let Some(less) = o.classic.filter(|_| small).and_then(|by_mode| classic::instead(o.def.key, by_mode)) {
            o.classic = Some(less);
            Some(if matches!(o.def.target, Target::FrameGeneration) { Held::FrameGeneration } else { Held::Resolution })
        } else {
            None
        };
        // (Only what counts is told.)
        if let Some(held) = held.filter(|_| o.env.is_none() && o.pick.is_none() && !o.alone) {
            classic::holds(held);
        }
    }
}

/// How long somebody else may have the file for himself.
const PATIENCE: Duration = Duration::from_secs(3);

fn read(path: &Path) -> std::io::Result<Option<String>> {
    match Patience::of(PATIENCE).with(|| xiaohu_native_core::text::read(path)) {
        Ok(text) if text.contains('\0') => Err(std::io::Error::other("it has bytes that are no text")),
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Puts `text` in the place of the file, which still has to say `before` (nothing: there is none). Either all of it is there afterwards or nothing
/// has changed.
fn write(path: &Path, before: Option<&str>, text: &str) -> std::io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let new = path.with_extension(format!("ini.{}.{}.new", std::process::id(), NEXT.fetch_add(1, Relaxed)));
    let mut file = std::fs::File::create_new(&new)?;
    let done = (|| {
        std::io::Write::write_all(&mut file, text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        Patience::of(PATIENCE).with(|| {
            if read(path)?.as_deref() != before {
                return Err(std::io::Error::other("somebody else changed it meanwhile"));
            }
            std::fs::rename(&new, path)
        })
    })();
    if done.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    done
}

/// Writes what is chosen for one option into the file. One after the other, and each what is chosen by then: of two changes in quick succession the last
/// one stands there.
fn keep_chosen(path: &Path, of: &'static Setting) -> Result<(), String> {
    let _one = one_writes();
    let pick = state().as_ref().and_then(|s| s.opts.iter().find(|o| o.def.key == of.key)?.pick);
    let kept = keep(path, of, pick.map_or("default", |i| of.choices[i].text));
    kept.map_err(|e| format!("it counts until the game ends; it is not kept: {e}"))
}

/// Changes of the file go one after the other.
fn one_writes() -> MutexGuard<'static, ()> {
    static ONE: Mutex<()> = Mutex::new(());
    ONE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Writes a value for one option into the file, as it is by now.
fn keep(path: &Path, of: &Setting, value: &str) -> std::io::Result<()> {
    if of.target == Target::Reflex {
        return keep_reflex(path, of, value);
    }
    keep_line(path, of.key, value, file::section(of.page))
}

/// With the line that says that it was chosen since 4.3.1: a start that could not write the file has not put it there, and the next one would take the choice for
/// one of before ([`reflex_off_once`]).
fn keep_reflex(path: &Path, of: &Setting, value: &str) -> std::io::Result<()> {
    let before = read(path)?;
    let mut file = file::File::parse(&before.clone().unwrap_or_else(file::default_text));
    file.set(of.key, value, file::section(of.page));
    file.set(REFLEX_OFF_ONCE, "done", file::section(of.page));
    write(path, before.as_deref(), &file.text())
}

fn keep_line(path: &Path, key: &str, value: &str, section: &str) -> std::io::Result<()> {
    let before = read(path)?;
    let mut file = file::File::parse(&before.clone().unwrap_or_else(file::default_text));
    file.set(key, value, section);
    write(path, before.as_deref(), &file.text())
}

/// Comma-separated Native setting keys (`ray_reconstruction`, `frame_generation`, `rt_directional_shadows`) explicitly chosen
/// in the launcher while Native was selected, so Native's first start respects them even when saved
/// through Classic's files.
const CHOSEN_FOR_NATIVE: &str = "XIAOHU_NATIVE_CHOSEN";

fn chosen_for_native(raw: Option<&str>) -> (bool, bool) {
    let mut rr = false;
    let mut fg = false;
    if let Some(raw) = raw {
        for part in raw.split(',') {
            match part.trim().to_ascii_lowercase().as_str() {
                "ray_reconstruction" | "rr" => rr = true,
                "frame_generation" | "fg" => fg = true,
                _ => {}
            }
        }
    }
    (rr, fg)
}

/// Reflex as Classic has it does not count here since 4.3.1 (it is off until the player chooses it in Native), but where the launcher says that it was chosen for
/// Native.
fn reflex_chosen_for_native(raw: Option<&str>) -> bool {
    raw.is_some_and(|raw| raw.split(',').any(|part| part.trim().eq_ignore_ascii_case("reflex")))
}

/// Reflex is off for everybody once, with 4.3.1, and whoever wants it turns it on again. In a file without the line that says it was done: an "on" or a "boost"
/// becomes the default, which is off, and the line is there. Whether it may have been on until now; none: it was done already, and nothing is changed.
fn reflex_off_once(file: &mut file::File) -> Option<bool> {
    if file.entries().any(|e| e.key == REFLEX_OFF_ONCE) {
        return None;
    }
    let def = SETTINGS.iter().find(|def| def.target == Target::Reflex)?;
    // (As [`options`] reads it: the last value that is one. Nothing chosen was "on".)
    let said = file.entries().filter(|e| e.key == def.key).filter_map(|e| if e.value.eq_ignore_ascii_case(OWN) { Some(None) } else { choice(def, e.value) }).last();
    let was = said.flatten().is_none_or(|i| def.choices[i].value > 0.0);
    if was && file.entries().any(|e| e.key == def.key) {
        file.set(def.key, "default", file::section(def.page));
    }
    file.set(REFLEX_OFF_ONCE, "done", file::section(def.page));
    Some(was)
}

/// Does that in the player's file, which says `text`. What the file is from then on, and whether Reflex may have been on; none: it was done before, or the file
/// cannot be written, and then everything is as it was.
fn reflex_goes_off_once(path: &Path, text: &str) -> Option<(file::File, bool)> {
    let mut file = file::File::parse(text);
    let was = reflex_off_once(&mut file)?;
    let _one = one_writes();
    match write(path, Some(text), &file.text()) {
        Ok(()) => {
            tracing::info!("settings: reflex is off by itself since 4.3.1, and was turned off once{}: what is chosen from now on stays ({REFLEX_OFF_ONCE})", if was { "" } else { " (it was off)" });
            Some((file, was))
        }
        Err(e) => {
            tracing::warn!("settings: {} is not written, so Reflex is not turned off and stays as the file has it: {e}", path.display());
            None
        }
    }
}

/// Reflex may have been on until this start, which turned it off.
static REFLEX_WENT_OFF: AtomicBool = AtomicBool::new(false);

/// Whether the player is to be told that: once, and only where the card has Reflex and nothing outside says what it is.
pub(crate) fn reflex_went_off() -> bool {
    REFLEX_WENT_OFF.swap(false, Relaxed) && matches!(crate::render::first_card(), Some((0x10de, _))) && wanted(Target::Reflex).is_none_or(|value| value == 0.0)
}

/// Files and folders beside `settings.ini` that only exist after Native itself has run (never created by setup or Classic save copying).
const NATIVE_RAN_FILES: &[&str] = &["menu_style.ini", "crashes.log", "lost-with.txt", "lost-beside.txt", "lost-intel.txt", "watch-the-card.txt", "profiles.txt", "benchmark.txt"];
const NATIVE_RAN_DIRS: &[&str] = &["GraphicsProfiles", "profiles"];

/// Whether the menu's own file has nothing but the switches of the page Mods. The launcher writes them too, also before the first start: that is no sign
/// that somebody has played. (`Test-NativeMenuOnlyMods` in scripts/launcher-native.ps1 says the same.)
fn only_the_switches_of_mods(path: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(path) else { return false };
    let mut rows = text.lines().map(str::trim).filter(|line| !line.is_empty()).peekable();
    rows.peek().is_some() && rows.all(|line| line.split_once('=').is_some_and(|(key, _)| [crate::mods::PLAIN_ROW, crate::mods::VISE_ROW].contains(&key.trim())))
}

fn norm_rel(rel: &Path) -> String {
    rel.to_string_lossy().replace('\\', "/").to_ascii_lowercase()
}

/// Parses the relative file paths recorded by the launcher's save copy (`<64-hex>  <rel>`) in `seeded-from.txt`.
fn seeded_paths(text: &str) -> std::collections::HashSet<String> {
    text.lines()
        .filter_map(|line| {
            let (sum, rel) = line.split_once("  ")?;
            (sum.len() == 64 && sum.bytes().all(|b| b.is_ascii_hexdigit())).then(|| rel.trim().replace('\\', "/").to_ascii_lowercase())
        })
        .collect()
}

/// Whether `<title>\saves` holds any save file written or updated by Native itself (as opposed to an untouched Classic copy).
fn has_own_native_saves(dir: &Path) -> bool {
    let saves = dir.join("saves");
    if !saves.is_dir() {
        return false;
    }
    let mut files = Vec::new();
    let mut stack = vec![saves];
    while let Some(cur) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&cur) else { return true };
        for entry in rd.flatten() {
            let Ok(ft) = entry.file_type() else { return true };
            if ft.is_dir() {
                stack.push(entry.path());
            } else if ft.is_file() {
                files.push(entry.path());
            }
        }
    }
    if files.is_empty() {
        return false;
    }
    let seed = dir.join("seeded-from.txt");
    if !seed.is_file() {
        return true;
    }
    let Ok(text) = std::fs::read_to_string(&seed) else { return true };
    let seeded = seeded_paths(&text);
    if seeded.is_empty() {
        return true;
    }
    let seed_mtime = std::fs::metadata(&seed).and_then(|m| m.modified()).ok();
    for file in files {
        let Ok(rel) = file.strip_prefix(dir) else { return true };
        if !seeded.contains(&norm_rel(rel)) {
            return true;
        }
        let newer = seed_mtime
            .zip(std::fs::metadata(&file).and_then(|m| m.modified()).ok())
            .is_some_and(|(seed_t, file_t)| file_t.duration_since(seed_t).is_ok_and(|d| d > Duration::from_secs(2)));
        if newer {
            return true;
        }
    }
    false
}

/// True only when `settings.ini` does not exist yet and nothing beside it shows Native has played before
/// (no post-start marker files/folders and no saves written or updated by Native itself).
fn is_first_native_start(path: &Path) -> bool {
    if path.exists() {
        return false;
    }
    let Some(dir) = path.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return true;
    };
    if NATIVE_RAN_FILES.iter().any(|name| dir.join(name).is_file() && !(*name == "menu_style.ini" && only_the_switches_of_mods(&dir.join(name)))) {
        return false;
    }
    if NATIVE_RAN_DIRS.iter().any(|name| dir.join(name).is_dir()) {
        return false;
    }
    !has_own_native_saves(dir)
}

/// On a player's first start of Native, Ray Reconstruction and frame generation are not taken over from
/// Classic's files: they are set to `off` and returned so `load` writes `off` into the new `settings.ini`
/// (keeping them off on later starts too until chosen in Native). Returning Native players (who already have
/// `settings.ini`, a post-start marker, or Native-written saves), explicit Native choices (env, file, or
/// launcher choices made while Native was selected), and launcher Play-mode defaults (`by_mode`) are untouched.
fn first_start_without_classic_rr_fg(opts: &mut [Opt], keep_rr: bool, keep_fg: bool) -> Vec<(&'static str, &'static str)> {
    let mut written = Vec::new();
    for o in opts.iter_mut() {
        match o.def.target {
            Target::RayReconstruction if !keep_rr => {}
            Target::FrameGeneration if !keep_fg => {}
            _ => continue,
        }
        if o.env.is_some() || o.pick.is_some() || o.alone || o.by_mode {
            continue;
        }
        if !o.classic.is_some_and(|v| v > 0.0) {
            continue;
        }
        let Some(off) = choice(o.def, "off").flatten() else { continue };
        let was = o.classic.map(|v| o.text(v)).unwrap_or_default();
        o.pick = Some(off);
        tracing::info!(
            "settings: {} = {was} in Classic stays off on Native's first start until chosen in Native (written as off in settings.ini)",
            o.def.key
        );
        written.push((o.def.key, file::section(o.def.page)));
    }
    written
}

/// Reads the player's settings (a file with every option at its default is written if there is none) and tells everybody of ours. Once, before the
/// engine is changed.
pub fn load(path: PathBuf) {
    let mut unread = None;
    let mut create_file = false;
    let text = match read(&path) {
        Ok(Some(text)) => text,
        Ok(None) => {
            create_file = true;
            file::default_text()
        }
        Err(e) => {
            tracing::warn!("settings: {} is not read, everything is as if nothing were set: {e}", path.display());
            unread = Some(format!("settings.ini was not read, and nothing in it counts until the next start: {e}"));
            String::new()
        }
    };
    let mut file = file::File::parse(&text);
    if !create_file
        && unread.is_none()
        && let Some((off, was)) = reflex_goes_off_once(&path, &text)
    {
        file = off;
        REFLEX_WENT_OFF.store(was, Relaxed);
    }
    // (Of a button that stands there twice the last line counts: Classic's come first.)
    let of_classic = xiaohu_native_core::classic::carried().pads();
    xiaohu_native_input::pad_bindings::load(of_classic.chain(file.entries().map(|e| (e.key, e.value))));
    let mut opts = options(&path, &file);
    handheld::tell(&opts);
    if create_file {
        let (keep_rr, keep_fg) = chosen_for_native(std::env::var(CHOSEN_FOR_NATIVE).ok().as_deref());
        let kept_off = if is_first_native_start(&path) { first_start_without_classic_rr_fg(&mut opts, keep_rr, keep_fg) } else { Vec::new() };
        let written = if kept_off.is_empty() {
            text
        } else {
            for (key, section) in kept_off {
                file.set(key, "off", section);
            }
            file.text()
        };
        if let Err(e) = write(&path, None, &written) {
            tracing::warn!("settings: {} is not written: {e}", path.display());
        }
    }
    let turned_off = after_a_loss(&path, &mut opts, crate::safe_start::is_safe());
    let turned_off = if RAYS_REST.load(Relaxed) && is_for_a_radeon(&opts) { with_rays_at_rest(&mut opts, turned_off) } else { turned_off };
    if xiaohu_native_core::switch::on(LESS_PROBES) {
        less_of_what_is_drawn_over(&mut opts);
    }
    // (Not asked of the views here: there is no card yet, and what they answer first holds for the run.)
    let lamps_own = std::env::var_os(LAMP_STRUCTURES).is_some().then(|| xiaohu_native_core::switch::on(LAMP_STRUCTURES));
    let (lamps_by_setting, lamps_above) = (lamps_by_setting_of(std::env::var_os(LAMPS_BY_SETTING).as_deref()), lamps_above_low(&opts));
    let lamps_asked = lamps_own.is_none() && lamps_by_setting && lamps_above;
    crate::render::views::lamps_by_setting(lamps_asked);
    if lamps_asked {
        tracing::info!("settings: {LAMPS} is above low: on an NVIDIA card the lamps' own structures for rays are shown to the programs ({LAMPS_BY_SETTING}=1; {LAMP_STRUCTURES}=0: not)");
    }
    // (Which cards there are is asked only where it matters.)
    if !lamps_will_be_shown(lamps_own, lamps_by_setting, lamps_above, lamps_asked && is_for_an_nvidia(&opts)) {
        lamps_nobody_shows(&mut opts, lamps_not_by_classic_of(std::env::var(LAMPS_NOT_BY_CLASSIC).ok().as_deref()));
    }
    // (Only with `XIAOHU_NATIVE_TRY_CHOICES`. Before anybody is told of a choice that may end the game.)
    tries::are_read(&opts);
    let radeon = is_for_a_radeon(&opts);
    radeon_lamps_cap(&mut opts, radeon, radeon_lamps_cap_from(std::env::var(RADEON_LAMPS_CAP).ok().as_deref()));
    if !sun_rays_chosen_for_native(std::env::var(CHOSEN_FOR_NATIVE).ok().as_deref()) {
        sun_rays_by_classic(&mut opts, xiaohu_native_core::switch::on(SUN_RAYS_NOT_BY_CLASSIC));
    }
    crate::render::crawl::beside(&path);
    // (Under Wine the record has nothing in it, and each draw takes four times as long.)
    if watched_start(&path) && !crate::panels::on_wine() {
        crate::render::watch_the_card();
        if crate::render::watches_lightly() {
            tracing::info!("the card was lost lately: this start alone keeps the address it could not read and marks of our own in place of every command: for two minutes of the world a mark at every draw, then few; the next one is as fast as ever (XIAOHU_NATIVE_PC_LIGHT_WATCH=1; XIAOHU_NATIVE_D3D12_DRED=0: nothing of it)");
        } else {
            tracing::info!("the card was lost lately: this start alone writes down what it is at, and the card needs about a fifth longer for a frame; the next one is as fast as ever (XIAOHU_NATIVE_D3D12_DRED=0: not)");
        }
    }
    let set = opts.iter().filter(|o| o.value().is_some());
    let (later, now): (Vec<_>, Vec<_>) = set.partition(|o| idle(o.def));
    let [now, later] = [now, later].map(|some| some.into_iter().filter_map(|o| Some((o.def.key, o.text(o.value()?)))).collect::<Vec<_>>());
    crate::session::settings(&path, &now, &later, opts.len());
    opts.iter().for_each(tell);
    if !cfg!(test) {
        engine::budget::keep_hud_custom(has_custom_hud(&opts));
    }
    // (Behind them: they say which screen and which card.)
    let screen = crate::system::screens::first().map(|screen| screen.size().map(|side| side.max(0) as u32));
    let small_card = classic::is_small(crate::render::card_memory_to_be());
    // (Not in the tests: they share one process, and what one of them loads would give the others this PC's screen.)
    if !cfg!(test) {
        let _ = AROUND.set(Around { screen: screen.map(|[w, h]| (w, h)), small_card });
    }
    *state() = Some(State { path, unread, turned_off, opts, output: None, changed: Vec::new(), applied_lod: None });
}

/// What the size of the picture goes by where nobody chose one.
#[derive(Clone, Copy, Debug, Default)]
struct Around {
    /// The screen the window opens on.
    screen: Option<(u32, u32)>,
    small_card: bool,
}

static AROUND: OnceLock<Around> = OnceLock::new();

/// The screen the window opens on and whether the drawing card is small, once [`load`] has run.
pub(crate) fn screen_and_small() -> (Option<(u32, u32)>, bool) {
    let around = AROUND.get().copied().unwrap_or_default();
    (around.screen, around.small_card)
}

/// What counts of the player's settings before [`load`] reads them: the card that will draw, the part of the width that is drawn, and DLSS's model by its
/// number (none: nobody chose), and whether Ray Reconstruction is wanted. And the bytes that card has, the size of the picture, chosen or not (none:
/// neither a size nor a screen is known), whether rays are wanted, and whether generated pictures are. And whether the player has put an FSR 4 of their own in
/// the place of AMD's.
#[derive(Debug, Default)]
pub(crate) struct Before {
    pub(crate) card: Option<String>,
    pub(crate) scale: Option<f64>,
    pub(crate) model: Option<f64>,
    pub(crate) reconstruction: bool,
    pub(crate) memory: u64,
    pub(crate) output: Option<(u32, u32)>,
    pub(crate) rays: bool,
    pub(crate) generates: bool,
    pub(crate) own_fsr: bool,
}

/// Writes nothing and tells nobody. `smaller_console`: whether this start is the smaller console with a card of so many bytes, which nobody has said to
/// the settings by then.
pub(crate) fn before_load(path: &Path, smaller_console: impl Fn(u64) -> bool) -> Before {
    let (text, first_start) = match read(path) {
        Ok(Some(text)) => (text, false),
        Ok(None) => (String::new(), is_first_native_start(path)),
        Err(_) => (String::new(), false),
    };
    let mut opts = options(path, &file::File::parse(&text));
    if first_start {
        let (keep_rr, keep_fg) = chosen_for_native(std::env::var(CHOSEN_FOR_NATIVE).ok().as_deref());
        first_start_without_classic_rr_fg(&mut opts, keep_rr, keep_fg);
    }
    let of = |target: Target| opts.iter().find(|o| o.def.target == target).and_then(Opt::value);
    let cards = crate::render::cards_to_choose();
    let drawing = classic::drawing(of(Target::Ours(Ours::Adapter)), &cards);
    let memory = drawing.map_or(0, |(_, memory)| *memory);
    let screen = crate::system::screens::opens_on(of(Target::Ours(Ours::Monitor)).map(|n| n as usize)).map(|screen| screen.size().map(|side| side.max(0) as u32));
    let around = Around { screen: screen.map(|[w, h]| (w, h)), small_card: classic::is_small(memory) };
    Before {
        card: drawing.map(|(name, _)| name.clone()),
        scale: of(Target::UpscalerScale),
        model: of(Target::DlssPreset),
        reconstruction: of(Target::RayReconstruction) == Some(1.0),
        memory,
        output: chosen_on(&opts, around, smaller_console(memory)).map(|(shape, _)| shape.output),
        // (Nobody chose: the engine has them.)
        rays: of(Target::Light(Light::Rays)) != Some(0.0),
        generates: of(Target::FrameGeneration).is_some_and(|more| more > 0.0),
        own_fsr: of(Target::Fsr4Int8) == Some(1.0),
    }
}

/// For the process that only compiles, before it opens the card: tells of the one option without which the card may not do there though it does in the
/// game. Writes nothing.
pub fn of_the_card(path: &Path) {
    let text = read(path).ok().flatten().unwrap_or_default();
    options(path, &file::File::parse(&text)).iter().filter(|o| matches!(o.def.target, Target::NvapiCvv)).for_each(tell);
}

/// For the same process: whether the game will have rays, by what the player chose. Tells nobody.
pub(crate) fn has_rays(path: &Path) -> bool {
    let text = read(path).ok().flatten().unwrap_or_default();
    let opts = options(path, &file::File::parse(&text));
    opts.iter().find(|o| o.def.target == Target::Light(Light::Rays)).and_then(Opt::value) != Some(0.0)
}

/// Which of these options the player chose, here, in Classic or by a variable, or left to the engine with `own`. Before the settings are read. Tells nobody.
pub(crate) fn chosen_of(path: &Path, keys: &[&'static str]) -> Vec<&'static str> {
    let text = read(path).ok().flatten().unwrap_or_default();
    let opts = options(path, &file::File::parse(&text));
    keys.iter().copied().filter(|key| opts.iter().any(|o| o.def.key == *key && (o.is_chosen() || o.alone))).collect()
}

/// What the player should know of the file: over which head, and the words.
pub(crate) fn trouble() -> Option<(&'static str, String)> {
    let guard = state();
    let s = guard.as_ref()?;
    let unread = s.unread.as_ref().map(|said| ("Settings", said));
    unread.or_else(|| s.turned_off.as_ref().map(|(_, said)| ("Graphics card", said))).map(|(head, said)| (head, in_words(said)))
}

/// What is said, a line for each: one that is the name of a text is that text. (The settings are read before the player's language is known.)
fn in_words(said: &str) -> String {
    said.split('\n').map(|line| xiaohu_native_core::i18n::lookup(line).unwrap_or(line)).collect::<Vec<_>>().join(" ")
}

/// Beside the settings: the option the card was lost with, for the next start.
fn loss(path: &Path) -> PathBuf {
    path.with_file_name("lost-with.txt")
}

/// The card's device is gone, and an option that is on or raised may be why: the next start turns it off, or has it at its default where it has no
/// "off". Each of `rows` names some that go together, and only those of the first row with one that is on or raised count. (The program ends now.)
pub(crate) fn off_after_loss(rows: &[&str]) {
    // (Whoever has the settings now may never give them back.)
    let Some(path) = STATE.try_lock().ok().and_then(|s| s.as_ref().map(|s| loss(&s.path))) else { return };
    match std::fs::write(&path, rows.join("\n")) {
        Ok(()) => tracing::warn!("settings: the card was lost at something that only {} can bring: the next start is without what is on or raised of it", rows.join(", or ")),
        Err(e) => tracing::warn!("settings: the card was lost at something that only {} can bring, which the next start does not know: {e}", rows.join(", or ")),
    }
}

/// Whether there is an option of this name.
#[cfg(test)]
pub(crate) fn is_one(key: &str) -> bool {
    SETTINGS.iter().any(|d| d.key == key)
}

/// Beside the settings: the next start writes down what the card is at.
fn watch(path: &Path) -> PathBuf {
    path.with_file_name("watch-the-card.txt")
}

/// The card's device is gone: the next start writes down what it is at. (The program ends now.)
///
/// One start alone: the card needs about a fifth more for a frame with it (four players' runs with it and without: 8 to 50 % more, 21 in the middle). It
/// was three, and who had lost the card once had a slower game for as long, whatever was tried. A card that is lost again has the next one, too.
pub(crate) fn watch_next_start() {
    let Some(path) = STATE.try_lock().ok().and_then(|s| s.as_ref().map(|s| watch(&s.path))) else { return };
    if let Err(e) = std::fs::write(&path, "1") {
        tracing::warn!("settings: the next start does not know that the card was lost: {e}");
    }
}

/// Whether this start is that one. (Versions before wrote how many were to come: that counts as one, too.)
fn watched_start(path: &Path) -> bool {
    let path = watch(path);
    let Some(left) = std::fs::read_to_string(&path).ok().and_then(|text| text.trim().parse::<u32>().ok()) else { return false };
    // (If it can't go, no start is one: it would never end.)
    std::fs::remove_file(&path).is_ok() && left > 0
}

/// Beside the settings: the version with which the card was lost while the title's compute ran beside its draws (`engine/threads_async.rs`).
fn beside_draws(path: &Path) -> PathBuf {
    path.with_file_name("lost-beside.txt")
}

const VERSION: &str = include_str!("../../../../../VERSION");

/// The card's device is gone, and that compute had queues of its own: it stays off by itself as long as the version is this one. (The program ends now.)
pub(crate) fn lost_beside_draws() {
    let Some(path) = STATE.try_lock().ok().and_then(|s| s.as_ref().map(|s| beside_draws(&s.path))) else { return };
    match std::fs::write(&path, VERSION.trim()) {
        Ok(()) => tracing::warn!("settings: the card was lost while the game's compute ran beside its draws: with this version it does not by itself any more (XIAOHU_NATIVE_SECOND_QUEUE=1: all the same)"),
        Err(e) => tracing::warn!("settings: the next start does not know what the card was lost with: {e}"),
    }
}

/// Whether that was so in an earlier run of this version.
pub(crate) fn was_lost_beside_draws() -> bool {
    state().as_ref().is_some_and(|s| lost_with(&beside_draws(&s.path), VERSION))
}

/// Beside the settings: the version with which a run with automatic Intel hybrid placement did not end well (`lost-intel.txt`).
fn intel_try_lost(path: &Path) -> PathBuf {
    path.with_file_name("lost-intel.txt")
}

/// Records that a run of this version with automatic Intel hybrid placement did not end well.
pub(crate) fn note_lost_intel_try(settings: &Path) {
    let path = intel_try_lost(settings);
    if let Err(e) = std::fs::write(&path, VERSION.trim()) {
        tracing::warn!("settings: the next start does not know that Intel hybrid placement went off: {e}");
    }
}

/// The card's device is gone while automatic Intel hybrid placement was still in its first-minutes probation window: stays off for this version.
pub(crate) fn lost_with_intel_try() {
    let Some(path) = STATE.try_lock().ok().and_then(|s| s.as_ref().map(|s| intel_try_lost(&s.path))) else { return };
    match std::fs::write(&path, VERSION.trim()) {
        Ok(()) => tracing::warn!(
            "settings: the card was lost while Intel hybrid thread placement was on by itself: with this version it stays off from the next start on (XIAOHU_NATIVE_INTEL_TRY=1: all the same)"
        ),
        Err(e) => tracing::warn!("settings: the next start does not know what the card was lost with: {e}"),
    }
}

/// Whether automatic Intel hybrid placement went off after a bad end or device loss in this version (for `panels/f1/base/begin.rs`, before `settings::load`).
pub(crate) fn was_lost_intel_try_at(settings: &Path) -> bool {
    lost_with(&intel_try_lost(settings), VERSION)
}

/// Whether automatic Intel hybrid placement went off after a bad end or device loss in this version.
pub(crate) fn was_lost_intel_try() -> bool {
    state().as_ref().is_some_and(|s| lost_with(&intel_try_lost(&s.path), VERSION))
}

/// Beside the settings: the version with which a Radeon was lost while pieces of the game's memory were out of its reach (`system/pieces.rs`).
fn pieces_away(path: &Path) -> PathBuf {
    path.with_file_name("lost-pieces.txt")
}

/// The card's device is gone, and that may be why: they stay in its reach as long as the version is this one. (The program ends now.)
pub(crate) fn lost_with_pieces_away() {
    let Some(path) = STATE.try_lock().ok().and_then(|s| s.as_ref().map(|s| pieces_away(&s.path))) else { return };
    match std::fs::write(&path, VERSION.trim()) {
        Ok(()) => tracing::warn!("settings: the card was lost while some of the game's memory was out of its reach: with this version all of it stays there from the next start on (XIAOHU_NATIVE_PC_PIECES_STAY=0: not)"),
        Err(e) => tracing::warn!("settings: the next start does not know what the card was lost with: {e}"),
    }
}

/// Whether that was so in an earlier run of this version.
pub(crate) fn was_lost_with_pieces_away() -> bool {
    state().as_ref().is_some_and(|s| lost_with(&pieces_away(&s.path), VERSION))
}

/// Beside the settings: a Radeon was lost while "60 fps" was on (`panels/f1/base/begin.rs`). The launcher looks for it too (`Test-NativeSixtyLost`).
fn with_sixty(settings: &Path) -> PathBuf {
    settings.with_file_name("lost-sixty.txt")
}

pub(crate) fn notes_sixty(settings: &Path) -> std::io::Result<()> {
    std::fs::write(with_sixty(settings), VERSION.trim())
}

/// The card's device is gone, and "60 fps" was on: the next start is without it, whether it was why or not. (The program ends now.)
pub(crate) fn lost_with_sixty() {
    let Some(noted) = STATE.try_lock().ok().and_then(|s| s.as_ref().map(|s| notes_sixty(&s.path))) else { return };
    match noted {
        Ok(()) => tracing::warn!("settings: the card was lost with \"60 fps\" on: it is off from the next start on, until somebody turns it on again"),
        Err(e) => tracing::warn!("settings: the next start does not know what the card was lost with: {e}"),
    }
}

/// Whether that was so in the last run. It is asked once, and the note goes with it.
pub(crate) fn was_lost_with_sixty(settings: &Path) -> bool {
    match std::fs::remove_file(with_sixty(settings)) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => {
            // (Else it would go off at every start, whatever the player chooses.)
            tracing::warn!("settings: {} cannot be taken away, so nobody listens to it: {e}", with_sixty(settings).display());
            false
        }
    }
}

/// The last run lost the card with "60 fps" on, which held the rays off and is off itself now: they rest in this start all the same.
static RAYS_REST: AtomicBool = AtomicBool::new(false);
/// What the player is told of that.
const RESTING: &str = "look.sixty.rays_rest";

/// Before [`load`].
pub(crate) fn rays_rest() {
    RAYS_REST.store(true, Relaxed);
}

/// Whether a Radeon will draw, as far as the player chose the card.
fn is_for_a_radeon(opts: &[Opt]) -> bool {
    let chosen = opts.iter().find(|o| o.def.target == Target::Ours(Ours::Adapter)).and_then(Opt::value);
    classic::drawing(chosen, &crate::render::cards_to_choose()).is_some_and(|(name, _)| is_radeon(name))
}

/// Rays off for this start alone, and told as what [`without_what_lost_the_card`] turned off (`already`). They were not on in the run that lost the card, so
/// the player's file keeps them, and the next start has them again.
fn with_rays_at_rest(opts: &mut [Opt], already: Option<(Vec<&'static str>, String)>) -> Option<(Vec<&'static str>, String)> {
    // (What the environment holds stays, as there. Where nobody chose, the engine has them on.)
    let Some(o) = opts.iter_mut().find(|o| o.def.key == RAYS && o.env.is_none() && o.value() != Some(0.0)) else { return already };
    o.pick = choice(o.def, "off").flatten();
    tracing::warn!("settings: the last run lost the card: {RAYS} is off for this start alone, and stays as chosen in the file");
    let (mut keys, said) = already.unwrap_or_default();
    keys.push(RAYS);
    Some((keys, if said.is_empty() { RESTING.to_owned() } else { format!("{said}\n{RESTING}") }))
}

/// Whether the file names this version. (It stays until another version is lost with it: it counts for its own alone.)
fn lost_with(file: &Path, version: &str) -> bool {
    std::fs::read_to_string(file).is_ok_and(|text| !text.trim().is_empty() && text.trim() == version.trim())
}

/// The same as [`without_what_lost_the_card`], but not in a safe start: its variables hold what the card may have been lost with, so nothing would be turned
/// off and the note would be gone. It waits for the next start as ever.
fn after_a_loss(path: &Path, opts: &mut [Opt], safe: bool) -> Option<(Vec<&'static str>, String)> {
    if safe { None } else { without_what_lost_the_card(path, opts) }
}

/// Turns off what the last run lost the card with, in the file too: which, and what to say of it.
fn without_what_lost_the_card(path: &Path, opts: &mut [Opt]) -> Option<(Vec<&'static str>, String)> {
    let rows = std::fs::read_to_string(loss(path)).ok()?;
    if let Err(e) = std::fs::remove_file(loss(path)) {
        // (Else it would be off at every start, whatever the player chooses.)
        tracing::warn!("settings: {} stays, and what it names stays on: {e}", loss(path).display());
        return None;
    }
    // (What the environment holds stays as it is there: nothing could be turned off.)
    let raised = |o: &Opt, row: &str| o.env.is_none() && row.split_whitespace().any(|key| key == o.def.key) && o.value() != Some(0.0) && o.value().is_some();
    let row = rows.lines().find(|row| opts.iter().any(|o| raised(o, row)))?;
    let (mut keys, mut said) = (Vec::new(), Vec::new());
    for o in opts.iter_mut().filter(|o| raised(o, row)) {
        let off = choice(o.def, "off");
        o.pick = off.flatten();
        // (Else it would come back raised out of Classic's file.)
        let from_classic = o.classic.is_some();
        o.alone = from_classic && off.is_none();
        let (to, what) = match off {
            Some(_) => ("off", format!("{} is off: the graphics card stopped with it on in the last run. You can turn it on again here.", o.def.label)),
            None => {
                ("default", format!("{} is back at its default: the graphics card stopped with it raised in the last run. You can raise it again here.", o.def.label))
            }
        };
        tracing::warn!("settings: {what}");
        let to = if o.alone { OWN } else { to };
        if let Err(e) = keep(path, o.def, to) {
            tracing::warn!("settings: {} = {to} is not kept: {e}", o.def.key);
        }
        keys.push(o.def.key);
        said.push(what);
    }
    Some((keys, said.join(" ")))
}

// ---- What is ours -------------------------------------------------------------------------------------------------------------------------

/// Whether the player changed `hud_scale` or `hud_placement` from its default: Auto then leaves narrow outputs on the 16:9 interface so those two keep working.
fn has_custom_hud(opts: &[Opt]) -> bool {
    opts.iter().any(|o| match o.def.target {
        Target::HudScale => o.value().is_some_and(|v| (v - 1.0).abs() > 1e-4),
        Target::HudPlacement => o.value().is_some_and(|v| v != 0.0),
        _ => false,
    })
}

/// Tells who has to know of an option that is not only a field of the engine's settings.
fn tell(o: &Opt) {
    let value = o.value();
    match o.def.target {
        Target::DisplayMode => crate::system::window::covers(value != Some(0.0)),
        Target::HudPlacement => crate::render::laid::set_radar_at_edge(value == Some(1.0)),
        Target::HudScale => crate::render::laid::set_radar_scale(value.unwrap_or(1.0) as f32),
        Target::Exposure => crate::render::laid::set_exposure(value.unwrap_or(0.0) as f32),
        Target::Warmth => crate::render::laid::set_warmth(value.unwrap_or(0.0) as f32),
        Target::NeuralRendering => crate::render::neural::ask(value == Some(1.0)),
        Target::NeuralRenderingScale => crate::render::neural::ask_part(value.unwrap_or(1.0) as f32),
        Target::FrameGeneration => crate::render::generate::ask(value.unwrap_or(0.0) as u32),
        Target::FrameGenerator => crate::render::generate::ask_generator(value.map(|v| v as u32)),
        Target::UnderScreen => crate::render::frames::keep_under_screen(value == Some(1.0)),
        Target::QuickerControls => crate::render::hold::ask(value == Some(1.0)),
        Target::NeuralForecast => crate::render::hold::ask_neural(value == Some(1.0)),
        Target::SharperTextures => engine::finer::want(value == Some(1.0)),
        Target::TextureDetail => engine::leave_out_levels(value.unwrap_or(0.0) as u32),
        Target::FirstPerson => engine::first_person::set(value == Some(1.0)),
        Target::Fov(view) => engine::view_angle::set(view, engine::view_angle::Asked::from_setting(view, value)),
        Target::CrowdDensity => engine::crowds::set_people(value.map(|v| v as f32)),
        Target::TrafficDensity => engine::crowds::set_cars(value.map(|v| v as f32)),
        Target::CarDetailDistance => engine::car_detail::set(value.map(|v| v as f32), (!o.alone).then(optimised::car_detail).flatten().map(|v| v as f32)),
        Target::Hdr => crate::render::hdr::set(value == Some(1.0)),
        Target::Reflex => crate::render::reflex::set(value),
        Target::FrameWarp => crate::render::warp::ask(value == Some(1.0)),
        Target::FrameWarpReach => crate::render::warp::ask_reach(value),
        Target::NvapiCvv => crate::render::cvv::ask(value == Some(1.0)),
        Target::ScreenEffect(effect) => {
            let effective = value.or_else(|| o.unblurred());
            if effect == ScreenEffect::DepthOfField {
                engine::effects::focus_in_cutscenes_only(effective == Some(2.0));
            }
            engine::effects::keep(effect, effective != Some(0.0));
        }
        Target::Darkening => engine::effects::darken(value.map(|v| v as f32)),
        Target::Light(of) => crate::render::light::set(of, value),
        Target::MipBias => crate::render::samplers::set_bias(value),
        // (Every weather in turn is a change of the engine's code: `engine::weathers`.)
        Target::WeatherLook => engine::rain::set(value.filter(|&v| v > 0.0).map(|_| true)),
        Target::Upscaler => crate::render::upscaler::ask(value.map(|v| v as u32)),
        Target::UpscalerScale => crate::render::upscaler::ask_part(value),
        Target::DlssPreset => crate::render::dlss::ask_model(value.map(|v| v as u32)),
        Target::RrPreset => crate::render::rr::ask_model(value.map_or(0, |v| v as u32)),
        Target::RrRaw => crate::render::rr::ask_raw(value == Some(1.0)),
        Target::Fsr4Int8 => crate::render::fsr::ask_own(value == Some(1.0)),
        Target::RayReconstruction => crate::render::rr::ask(value == Some(1.0)),
        Target::Sharpening => crate::render::sharpen::ask(value),
        Target::Sharpener => crate::render::sharpen::ask_kind(value.map_or(0, |v| v as u32)),
        Target::Field { .. } if o.def.key == "sync_interval" => crate::render::refresh::set_interval(value.map(|v| v as u32)),
        Target::Field { .. } if o.def.key == "scaling_mode" => crate::scale::set(o.chosen_text().and_then(crate::scale::part)),
        Target::Ours(what) => tell_ours(what, value),
        _ => {}
    }
}

/// (What is only asked for, [`wanted`], needs no word: the threads' and the pictures' folder.)
fn tell_ours(what: Ours, value: Option<f64>) {
    match what {
        Ours::Adapter => crate::render::choose_card(value.map(|v| v as usize)),
        Ours::Monitor => crate::system::screens::choose(value.map(|v| v as usize)),
        Ours::Pace => crate::render::refresh::set_pace(value.unwrap_or(0.0) as i32),
        Ours::DarkTitle => crate::system::comfort::dark_title(value.filter(|&v| v < 2.0).map(|v| v != 0.0)),
        Ours::KeepAwake => crate::system::comfort::keep_awake(value != Some(0.0)),
        Ours::PauseIdle => crate::render::idle::set(Duration::from_secs(value.unwrap_or(0.0) as u64)),
        Ours::BackgroundFps => crate::render::frames::limit_behind(value.map_or(0, |v| v as u32)),
        Ours::MenuKey => crate::panels::set_menu_key(value.map_or(0, |v| v as u8)),
        Ours::RecordSide => crate::system::hold_render_threads(value == Some(1.0)),
        Ours::SkipIntro => crate::system::skip_films(value.unwrap_or(0.0) as u8),
        Ours::SkipStart => xiaohu_native_input::answer_start_screen(value == Some(1.0)),
        Ours::SpeakerVolume => xiaohu_native_sound::set_echo(value.unwrap_or(1.0) as f32),
        Ours::PreloadWorkers => crate::render::set_compile_threads(value.unwrap_or(0.0) as u32),
        Ours::Stretch => crate::render::canvas::set_stretch(value == Some(1.0)),
        Ours::PauseBars => crate::render::canvas::set_pause_bars(value != Some(0.0)),
        Ours::CutsceneBars => {
            // (Before the engine is there its code is not known yet: `install` asks again.)
            crate::engine::cutscene_bars::show(value != Some(0.0));
        }
        Ours::ScreenshotFolder | Ours::AspectRatio | Ours::Supersampling => {}
    }
}

/// Which folder pictures of the screen go to, as the file names it: `xiaohu-native`, `pictures` or `captures`. (`XIAOHU_NATIVE_SCREENSHOT_DIR` comes before it, and may
/// name any folder.)
pub fn screenshot_folder() -> &'static str {
    match wanted(Target::Ours(Ours::ScreenshotFolder)) {
        Some(1.0) => "pictures",
        Some(2.0) => "captures",
        _ => "xiaohu-native",
    }
}

pub(crate) fn wanted(target: Target) -> Option<f64> {
    state().as_ref()?.opts.iter().find(|o| o.def.target == target)?.value()
}

/// Whether one of the engine's effects of the screen stays.
pub fn screen_effect_kept(effect: ScreenEffect) -> bool {
    wanted(Target::ScreenEffect(effect)) != Some(0.0)
}

/// The size of the picture the engine is to make, if the player chose one.
pub fn output() -> Option<(u32, u32)> {
    Some(chosen(&state().as_ref()?.opts)?.0.output)
}

/// What `resolution` comes to with `aspect_ratio` and `supersampling`, and what of it cannot be.
fn chosen(opts: &[Opt]) -> Option<(shape::Shape, Option<String>)> {
    chosen_at(opts, AROUND.get().copied().unwrap_or_default())
}

/// The size the player chose, here or in Classic, stays as it is. Where nobody chose one the picture fills the screen: as many lines as the launcher's mode
/// has, or as the screen shows if there is none, and as wide as the screen's shape makes that ([`shape::filling`]). A shape the player chose goes before
/// the screen's; "16:9" is one. Nothing: neither a size nor a screen is known, and the engine's own stays.
fn chosen_at(opts: &[Opt], around: Around) -> Option<(shape::Shape, Option<String>)> {
    let small = std::env::var("XIAOHU_NATIVE_CONSOLE").is_ok_and(|which| which.trim().eq_ignore_ascii_case("series-s"));
    chosen_on(opts, around, small)
}

/// The same. `small`: it is the smaller console.
fn chosen_on(opts: &[Opt], around: Around, small: bool) -> Option<(shape::Shape, Option<String>)> {
    /// What a small card fills a screen with: 2560x1080 and what is no larger.
    const MOST: u64 = 2560 * 1080;
    let of = |target| opts.iter().find(|o| o.def.target == target);
    let size = opts.iter().find(|o| o.def.at_launch())?;
    let aspect = of(Target::Ours(Ours::AspectRatio)).and_then(Opt::value);
    let larger = of(Target::Ours(Ours::Supersampling)).and_then(Opt::value).unwrap_or(0.0);
    let base = match (size.value(), around.screen) {
        (Some(size), _) => size_of(size),
        // (The smaller console's own size, and enough for a small card.)
        (None, Some((w, h))) if small || around.small_card => shape::listed((w.min(1920), h.min(1080))),
        (None, Some(screen)) if aspect.is_none() => shape::offered_non_16_9(screen).unwrap_or_else(|| shape::listed(screen)),
        (None, Some(screen)) => shape::listed(screen),
        (None, None) if aspect.is_some_and(|aspect| aspect > 0.0) => if small { (1920, 1080) } else { (2560, 1440) },
        (None, None) => return None,
    };
    let fills = aspect.is_none() && !size.is_chosen();
    let base = around.screen.filter(|_| fills).map_or(base, |screen| shape::filling(base, screen, around.small_card.then_some(MOST)));
    Some(shape::shape(base, aspect.unwrap_or(0.0) as usize, larger, small))
}

/// A size of the list, by its name, as it fills a screen like this ([`shape::filling`]).
pub(crate) fn filling(name: &'static str, screen: (u32, u32), small_card: bool) -> &'static str {
    let Some(row) = SETTINGS.iter().find(|s| s.at_launch()) else { return name };
    let Some(size) = row.choices.iter().find(|c| c.text == name) else { return name };
    let fills = shape::filling(size_of(size.value), screen, small_card.then_some(2560 * 1080));
    row.choices.iter().find(|c| size_of(c.value) == fills).map_or(name, |c| c.text)
}

pub(crate) use shape::can_be_reshaped;
/// An environment variable says that the engine's own upscaler stays, so no other can be chosen while the game runs either.
pub fn upscaler_kept() -> bool {
    state().as_ref().and_then(|s| s.opts.iter().find(|o| o.def.target == Target::Upscaler)?.env) == Some(0.0)
}

/// Whether the figures of how the game runs are on the left side, and how large they are.
pub(crate) fn panel_left() -> bool {
    wanted(Target::PanelSide) != Some(1.0)
}

pub(crate) fn panel_scale() -> f32 {
    wanted(Target::PanelScale).map_or(1.0, |v| v.clamp(0.25, 4.0) as f32)
}

/// An option as a menu shows it.
pub(crate) struct Shown {
    pub(crate) def: &'static Setting,
    /// What it is if nothing is chosen, if that is known.
    pub(crate) usual: String,
    pub(crate) pick: Option<usize>,
    /// What it is by Classic's file while nothing is chosen here.
    pub(crate) classic: Option<String>,
    /// An environment variable says it: the value, and which.
    pub(crate) fixed: Option<(String, &'static str)>,
}

/// All options that do something here and can be chosen while the game runs.
pub(crate) fn shown() -> Vec<Shown> {
    let guard = state();
    let output = guard.as_ref().and_then(|s| s.output);
    let there = |o: &&Opt| !(o.def.ini_only() || idle(o.def) || output.is_some_and(|size| in_vain(o.def.target, size)));
    // (The size that fills the screen, where nobody chose one: the menu shows it, and its shape.)
    let settled = guard.as_ref().filter(|s| !s.opts.iter().any(|o| o.def.at_launch() && o.is_chosen())).and_then(|s| chosen(&s.opts)).map(|(shape, _)| shape.smaller.unwrap_or(shape.output));
    let external = crate::render::upscaler::external_wished().unwrap_or_else(|| guard.as_ref().is_some_and(|s| upscaled(&s.opts)));
    let of_classic = |o: &Opt| match (o.def.target, settled) {
        (Target::OutputSize { .. }, Some((w, h))) => Some(format!("{w}x{h}")),
        (Target::Ours(Ours::AspectRatio), Some(size)) if o.value().is_none() => shape::name(size).map(str::to_owned),
        _ => o.of_classic().map(|v| o.text(v)),
    };
    let opt_on = optimised::enabled();
    let crisp_on = engine::crisp_shadows::enabled();
    let drawn = guard.as_ref().map_or_else(crate::render::upscaler::part_unsaid, |s| drawn_scale(&s.opts, external));
    let opt_scale = opt_on && guard.as_ref().is_some_and(|s| draw_scale(&s.opts, true).is_some_and(|(_, from_opt)| from_opt));
    let all = guard.iter().flat_map(|s| &s.opts).filter(there).map(|o| Shown {
        def: o.def,
        usual: match o.def.key {
            "draw_distance" if opt_scale && optimised::further() => format!("{:.0}%", optimised::draw_scale_further(optimised::draw_scale_with(true).unwrap_or(1.0)) * 100.0),
            "small_cull_threshold" | "grass_lod" if opt_scale && (optimised::small_sooner() || optimised::farther()) => {
                o.own.map(|own| o.text(optimised::small_things(o.def.key, o.alone, own).unwrap_or(own))).unwrap_or_default()
            }
            "scaling_mode" => crate::scale::unsaid(o.def.choices.iter().map(|c| c.text)).unwrap_or_default().to_owned(),
            "sync_interval" => crate::render::refresh::unsaid().to_string(),
            // (It is held at another one than the title's own where the picture is large.)
            flare_floor::KEY => o.own.map(|own| o.text(flare_floor::expected(None, own, output, external).unwrap_or(own))).unwrap_or_default(),
            "dlss_preset" if crate::render::dlss::card_defaults_on() => "auto".to_owned(),
            by_screen::ROW if by_screen::number().is_some() => by_screen::number().unwrap_or_default().to_string(),
            _ if o.unblurred().is_some() => o.text(0.0),
            "draw_distance" if opt_scale => format!("{:.0}%", optimised::draw_scale_with(true).unwrap_or(1.0) * 100.0),
            "car_detail_distance" if opt_on && !o.alone => o.text(optimised::car_detail_with(true).unwrap_or(1.0)),
            _ => o
                .own
                .and_then(|own| {
                    optimised::held_with(o.def.key, None, o.alone, own, opt_on)
                        .or_else(|| crisp_soft_shadows(o.def.key, None, o.alone, own, crisp_on))
                        .or_else(|| fog_cap::expected(o.def.key, None, o.alone, own, output, drawn))
                })
                .map(|v| o.text(v))
                .or_else(|| o.def.target.layer_default().map(str::to_owned))
                .or_else(|| o.own.map(|v| o.text(v)))
                .unwrap_or_default(),
        },
        pick: o.pick,
        classic: of_classic(o),
        fixed: o.env.map(|v| (o.text(v), o.def.env.unwrap_or_default())),
    });
    all.collect()
}

/// It changes nothing in a picture of this size.
fn in_vain(target: Target, (width, height): (u32, u32)) -> bool {
    match target {
        // (The interface is as wide as such a picture.)
        Target::HudPlacement => u64::from(width) * 9 <= u64::from(height) * 16,
        // (It has no picture of its own then: [`interface`].)
        Target::HudScale => (width, height) == (3840, 2160) && !engine::budget::has_room_apart(),
        // (On a card that has none of it.)
        Target::FrameWarp | Target::FrameWarpReach => !crate::render::warp::offered(),
        _ => false,
    }
}

/// This program has nothing for it to change (yet).
fn idle(_of: &Setting) -> bool {
    // (Every option has something by now.)
    false
}

/// The player chooses for an option: one of its choices, or none. It counts at once where that is possible; the file keeps it. An error says why it
/// does not, or that it only counts until the game ends.
pub(crate) fn choose(key: &str, pick: Option<usize>) -> Result<(), String> {
    let (path, def, value) = take(key, pick)?;
    if def.target == Target::FrameGeneration {
        crate::render::generate::player_chose(value.unwrap_or(0.0) as u32);
    }
    keep_chosen(&path, def)
}

/// "60 fps" lets go of an option whose variable it set at the start, because the player changes the row himself (`panels/f1/base/sixty_own.rs`): the
/// variable says nothing of it any more here, and what it held is what the option is, so that the player's click goes on from the value he sees. Nothing
/// changes for the engine by this, and nothing is written: the choice that follows does both, as for any row. (The variable itself stays as it is: parts
/// that read it when they began go on with what they read.)
pub(crate) fn let_go(key: &str) -> Result<(), String> {
    let mut guard = state();
    let s = guard.as_mut().ok_or("there are no settings")?;
    let o = s.opts.iter_mut().find(|o| o.def.key == key).ok_or("nobody knows it")?;
    let Some(held) = o.env.take() else { return Ok(()) };
    if let Some(at) = o.def.choices.iter().position(|c| (c.value - held).abs() < 1e-4) {
        (o.pick, o.alone) = (Some(at), false);
    }
    tracing::info!("settings: {key}: \"60 fps\" lets go of it at {}", o.text(held));
    Ok(())
}

/// An option gets another value until the game ends, as the file would name it. (For scenes.)
pub(crate) fn try_out(key: &str, value: &str) -> Result<(), String> {
    take(key, named(key, value)?).map(|_| ())
}

/// The choice of an option that the file would name so (none: its default).
pub(crate) fn named(key: &str, value: &str) -> Result<Option<usize>, String> {
    let pick = SETTINGS.iter().find(|def| def.key == key).and_then(|def| choice(def, value));
    pick.ok_or_else(|| format!("no setting is {key} = {value}"))
}

/// The choice counts, as far as that is possible at once. The file, the option it is, and its resolved value.
fn take(key: &str, pick: Option<usize>) -> Result<(PathBuf, &'static Setting, Option<f64>), String> {
    let mut guard = state();
    let s = guard.as_mut().ok_or("there are no settings")?;
    let o = s.opts.iter_mut().find(|o| o.def.key == key).ok_or("nobody knows it")?;
    if let Some(by) = o.def.env.filter(|_| o.env.is_some()) {
        return Err(format!("{by} in the environment says it"));
    }
    if pick.is_some_and(|i| i >= o.def.choices.len()) {
        return Err("it has no such choice".into());
    }
    let had = tries::word(o);
    // (`default` in the menu is Classic's again, as the file says it from now on.)
    (o.pick, o.alone) = (pick, false);
    tries::chosen(o, had);
    let def = o.def;
    let value = o.value();
    s.turned_off.take_if(|(of, _)| of.contains(&key));
    tracing::info!("settings: {key} = {}", pick.map_or("default", |i| def.choices[i].text));
    tell(o);
    if def.target.in_block() && !matches!(def.when, When::Start(_)) {
        s.changed.push(def.key);
        if matches!(def.when, When::Reset) {
            GATHERED.fetch_add(1, Relaxed);
            *PICKED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
        }
        mark_changed(true);
    }
    // (The upscaler and its size go with the same new pictures: who is still at them is not done yet.)
    if matches!(def.target, Target::Upscaler | Target::UpscalerScale)
        && gathers()
        && let Some(at) = PICKED.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
    {
        *at = Instant::now();
    }
    // (What the engine gets of its own anti-aliasing depends on who upscales.)
    if def.target == Target::Upscaler && s.opts.iter().any(|o| o.def.key == TAA && o.value() == Some(0.0)) {
        s.changed.push(TAA);
        *PICKED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
        mark_changed(true);
    }
    if def.target == Target::Upscaler && flare_floor::enabled() {
        s.changed.push(flare_floor::KEY);
        mark_changed(true);
    }
    if def.target == Target::Upscaler && level_bias::enabled() {
        s.changed.push(level_bias::KEY);
        mark_changed(true);
    }
    if (matches!(def.target, Target::Upscaler | Target::UpscalerScale) || def.key == "scaling_mode") && fog_cap::enabled() {
        s.changed.push(fog_cap::KEY);
        mark_changed(true);
    }
    Ok((s.path.clone(), def, value))
}

/// Whether words over the picture name the view when it changes.
static SAYS_THE_VIEW: AtomicBool = AtomicBool::new(true);

pub(crate) fn say_the_view(on: bool) {
    SAYS_THE_VIEW.store(on, Release);
}

/// The words for the view that is on now, if the player wants them.
pub(crate) fn words_for_the_view(first: bool) -> Option<&'static str> {
    SAYS_THE_VIEW.load(Acquire).then_some(if first { "First person" } else { "Third person" })
}

/// Whether F7 changes the view.
static F7: AtomicBool = AtomicBool::new(true);

pub(crate) fn let_f7(on: bool) {
    F7.store(on, Release);
}

pub(crate) fn f7_counts() -> bool {
    F7.load(Acquire)
}

/// The player looks through the eyes of the person played, or does not any more; the file keeps it.
pub fn change_first_person() {
    let on = !engine::first_person::on();
    engine::first_person::set(on);
    if let Some(words) = words_for_the_view(on) {
        crate::panels::brief(words);
    }
    let path = state().as_mut().and_then(|s| {
        let o = s.opts.iter_mut().find(|o| o.def.target == Target::FirstPerson)?;
        o.pick = choice(o.def, if on { "on" } else { "off" }).flatten();
        Some((s.path.clone(), o.def))
    });
    if let Some((path, def)) = path {
        keep_aside(path, def, if on { "on" } else { "off" });
    }
}

/// Alt+Enter: the window covers its screen from now on, or is an ordinary one. The row in F1 says so, and the next start opens it like that.
/// (Where a variable says how it opens, that goes first at the next start anyway.)
pub(crate) fn window_covers(whole: bool) {
    let word = if whole { "borderless" } else { "windowed" };
    let path = state().as_mut().and_then(|s| {
        let o = s.opts.iter_mut().find(|o| o.def.target == Target::DisplayMode).filter(|o| o.env.is_none())?;
        o.pick = choice(o.def, word).flatten();
        Some((s.path.clone(), o.def))
    });
    if let Some((path, def)) = path {
        keep_aside(path, def, word);
    }
}

/// What a key changed goes to the file. (Whoever presses the key is the thread the game or its window runs on, and a disk may take its time.)
fn keep_aside(path: PathBuf, def: &'static Setting, word: &'static str) {
    let written = move || match keep_chosen(&path, def) {
        Ok(()) => tracing::info!("settings: {} = {word}", def.key),
        Err(why) => tracing::warn!("settings: {} = {word}: {why}", def.key),
    };
    if let Err(e) = std::thread::Builder::new().name("pc-settings".into()).spawn(written) {
        tracing::warn!("settings: what was changed is not kept: {e}");
    }
}

/// The title's own 1P/3P prompt switched the view (`engine::first_person`): F1's row follows it, and the words over the picture say it, as
/// for F7. The file is left as it is: the prompt is the game's own control, not a choice of the setting. False while the settings are busy on
/// another thread; the engine asks again at its next update.
pub(crate) fn follow_first_person() -> bool {
    let mut guard = match STATE.try_lock() {
        Ok(guard) => guard,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return false,
    };
    let Some(on) = engine::first_person::take_native_sync() else { return true };
    if let Some(o) = guard.as_mut().and_then(|s| s.opts.iter_mut().find(|o| o.def.target == Target::FirstPerson)) {
        o.pick = choice(o.def, if on { "on" } else { "off" }).flatten();
    }
    drop(guard);
    if let Some(words) = words_for_the_view(on) {
        crate::panels::brief(words);
    }
    crate::panels::changed();
    true
}

// ---- The engine's own ---------------------------------------------------------------------------------------------------------------------

/// A block of the engine's settings.
#[derive(Clone, Copy)]
struct Block(*mut u8);

impl Block {
    /// # Safety
    /// It is a block of the engine's, which nobody else is at, and has a field of `kind` at `at`.
    unsafe fn get(self, at: usize, kind: Kind) -> f64 {
        // SAFETY: by contract.
        unsafe {
            let at = self.0.add(at);
            match kind {
                Kind::Bool => f64::from(at.read()),
                Kind::U32 => f64::from(at.cast::<u32>().read_unaligned()),
                Kind::I32 => f64::from(at.cast::<i32>().read_unaligned()),
                Kind::F32 => f64::from(at.cast::<f32>().read_unaligned()),
            }
        }
    }

    /// # Safety
    /// As for [`Self::get`].
    unsafe fn put(self, at: usize, kind: Kind, v: f64) {
        // SAFETY: by contract.
        unsafe {
            let at = self.0.add(at);
            match kind {
                Kind::Bool => at.write((v != 0.0).into()),
                Kind::U32 => at.cast::<u32>().write_unaligned(v as u32),
                Kind::I32 => at.cast::<i32>().write_unaligned(v as i32),
                Kind::F32 => at.cast::<f32>().write_unaligned(v as f32),
            }
        }
    }

    /// The value of an option; none: it is not one of the engine's.
    ///
    /// # Safety
    /// As for [`Self::get`]: the fields are those of the table.
    unsafe fn has(self, target: Target) -> Option<f64> {
        // SAFETY: by contract.
        unsafe {
            match target {
                Target::Field { at, kind } => Some(self.get(at, kind)),
                Target::OutputSize { width_at, height_at } => Some(size(self.get(width_at, Kind::U32) as u32, self.get(height_at, Kind::U32) as u32)),
                _ => None,
            }
        }
    }

    /// # Safety
    /// As for [`Self::has`].
    unsafe fn takes(self, target: Target, v: f64) {
        // SAFETY: by contract.
        unsafe {
            match target {
                Target::Field { at, kind } => self.put(at, kind, v),
                Target::OutputSize { width_at, height_at } => {
                    let (w, h) = size_of(v);
                    self.put(width_at, Kind::U32, w.into());
                    self.put(height_at, Kind::U32, h.into());
                }
                _ => {}
            }
        }
    }
}

/// What the option for how far things are drawn makes of the engine's own value of a field; none: it does not concern this one.
fn at_distance(key: &str, own: f64, scale: f64) -> Option<f64> {
    Some(match key {
        "object_detail_distance" if own > 0.0 => (own * scale).clamp(0.15, 4.0),
        "grass_lod" if own > 0.0 => (own * scale).clamp(0.1, 4.0),
        // (From which size on something is left out: it goes the other way, and only things closer than usual are.)
        "small_cull_threshold" if scale < 1.0 && own > 0.0 => (own / scale).min(4.0),
        "small_cull_threshold" if scale < 1.0 => ((1.0 - scale) * 2.5).clamp(0.0, 4.0),
        _ => return None,
    })
}

/// The engine is about to make these settings current: the player's go in. What there is to say, the first time.
///
/// # Safety
/// `block` is a block of the engine's settings, and nobody else is at it.
unsafe fn applying(s: &mut State, block: Block) -> Option<String> {
    // SAFETY: by contract.
    unsafe { applying_with(s, block, optimised::enabled()) }
}

/// Active draw-distance scale and whether it came from the optimised profile rather than a player choice.
fn draw_scale(opts: &[Opt], opt_on: bool) -> Option<(f64, bool)> {
    let draw = opts.iter().find(|o| o.def.target == Target::DrawScale);
    if let Some(v) = draw.and_then(Opt::value) {
        return Some((v, false));
    }
    if !opt_on || draw.is_some_and(|o| o.alone) {
        return None;
    }
    if opts.iter().any(|o| o.def.key == "object_detail_distance" && (o.value().is_some() || o.alone)) {
        return None;
    }
    optimised::draw_scale_with(opt_on).map(|v| (optimised::draw_scale_further(v), true))
}

/// Whether the player explicitly chose `draw_distance` (including `= own`), so automatic speed scaling leaves world distance/cull alone.
fn draw_player_chosen(opts: &[Opt]) -> bool {
    opts.iter().any(|o| {
        (o.def.target == Target::DrawScale || o.def.key == world_at_speed::OBJECT_DETAIL)
            && (o.value().is_some() || o.alone)
    })
}

/// `=0`: a row that counts from the next start on goes to the engine with the next change of another row, as it did before.
const START_ROWS_WAIT: &str = "XIAOHU_NATIVE_PC_START_ROWS_WAIT";

/// Whether a row that waits for the next start keeps what it began with. Every block the engine makes current goes through [`applying`], also the one with
/// another row's change, and all that is chosen by then went in: a player chose shadows of lamps by rays (at the next start, the menu said), and they came
/// with the next change of another row (29 Dec 2026). The game ended for players whose reflections changed while it ran.
fn start_rows_wait() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os(START_ROWS_WAIT).is_none_or(|v| v.is_empty()) || xiaohu_native_core::switch::on(START_ROWS_WAIT))
}

/// # Safety
/// As for [`applying`].
unsafe fn applying_with(s: &mut State, block: Block, opt_on: bool) -> Option<String> {
    // SAFETY: by contract.
    unsafe { applying_with_crisp(s, block, opt_on, engine::crisp_shadows::enabled()) }
}

/// # Safety
/// As for [`applying`].
unsafe fn applying_with_crisp(s: &mut State, block: Block, opt_on: bool, crisp_on: bool) -> Option<String> {
    let first = s.output.is_none();
    if first {
        by_screen::begin(&s.opts);
    }
    let upscaled = upscaled(&s.opts);
    let external = crate::render::upscaler::external_wished().unwrap_or(upscaled);
    let drawn = drawn_scale(&s.opts, external);
    let scale = draw_scale(&s.opts, opt_on);
    let speed_blocked = draw_player_chosen(&s.opts) || optimised::farther();
    let mut ours = Vec::new();
    // SAFETY: by contract; the places of the fields are the table's.
    unsafe {
        let output = s.output.or_else(|| chosen(&s.opts).map(|(shape, _)| shape.output)).or_else(|| {
            let o = s.opts.iter().find(|o| o.def.at_launch())?;
            let (w, h) = size_of(block.has(o.def.target)?);
            Some(shape::listed((w, h)))
        });
        for o in &mut s.opts {
            let Some(was) = block.has(o.def.target) else { continue };
            let own = *o.own.get_or_insert(was);
            let now = if o.def.key == flare_floor::KEY {
                flare_floor::for_engine(o.value(), own, output, external)
            } else {
                let base = o
                    .for_engine(upscaled)
                    .or_else(|| level_bias::in_force(o, own, external))
                    .or_else(|| {
                        let (scale, from_opt) = scale?;
                        if from_opt && let Some(v) = optimised::small_things(o.def.key, o.alone, own) {
                            return Some(v);
                        }
                        if from_opt && o.alone {
                            return None;
                        }
                        at_distance(o.def.key, own, scale)
                    })
                    .or_else(|| optimised::held_with(o.def.key, o.value(), o.alone, own, opt_on))
                    .or_else(|| crisp_soft_shadows(o.def.key, o.value(), o.alone, own, crisp_on))
                    .or_else(|| fog_cap::for_engine(o.def.key, o.value(), o.alone, own, output, drawn));
                let base = world_at_speed::adjust(o, own, base, speed_blocked);
                vram_distance::adjust(o, own, base, speed_blocked)
            };
            let now = match o.def.when {
                When::Start(_) if first => {
                    o.begun = now;
                    now
                }
                // (The block is a copy of what is current: what the engine began with is in it, or stands here.)
                When::Start(_) if start_rows_wait() => o.begun,
                _ => now,
            };
            if now.is_none() && o.value().is_some() {
                ours.push(format!("{} stays {} ({} is only for the engine's own upscaler)", o.def.key, o.text(was), o.text(o.value().unwrap_or_default())));
            }
            if let Some(v) = now {
                block.takes(o.def.target, v);
                ours.push(format!("{} = {} (it had {})", o.def.key, o.text(v), o.text(was)));
            }
            if o.def.key == "object_detail_distance" {
                s.applied_lod = Some(now.unwrap_or(was) as f32);
            }
        }
        // The size of the picture is settled once: the engine makes its pictures once.
        if let Some(o) = s.opts.iter().find(|o| o.def.at_launch()) {
            let (w, h) = size_of(block.has(o.def.target).unwrap_or_default());
            let chosen = chosen(&s.opts).map(|(shape, _)| shape.output);
            let (w, h) = *s.output.get_or_insert_with(|| chosen.unwrap_or_else(|| shape::listed((w, h))));
            block.takes(o.def.target, size(w, h));
            interface(block, (w, h));
            let hdr = s.opts.iter().find(|o| o.def.target == Target::Hdr).and_then(Opt::value) == Some(1.0);
            crate::render::plan_fg_output(w, h, hdr);
            ours.push(format!("the picture is {w}x{h}"));
        }
    }
    first.then(|| ours.join(", "))
}

/// What of the engine's current settings is not what the player chose, or the engine had at first where he chose nothing: a mod changed it, or the
/// game did. (Nothing in F1 shows it, and a player's "all at default" is not true then.)
///
/// # Safety
/// As for [`applying`]; it is only read.
unsafe fn otherwise(s: &State, block: Block) -> String {
    // SAFETY: by contract.
    unsafe { otherwise_with(s, block, optimised::enabled()) }
}

/// # Safety
/// As for [`otherwise`].
unsafe fn otherwise_with(s: &State, block: Block, opt_on: bool) -> String {
    // SAFETY: by contract.
    unsafe { otherwise_with_crisp(s, block, opt_on, engine::crisp_shadows::enabled()) }
}

/// # Safety
/// As for [`otherwise`].
unsafe fn otherwise_with_crisp(s: &State, block: Block, opt_on: bool, crisp_on: bool) -> String {
    let upscaled = upscaled(&s.opts);
    let external = crate::render::upscaler::external_wished().unwrap_or(upscaled);
    let drawn = drawn_scale(&s.opts, external);
    let scale = draw_scale(&s.opts, opt_on);
    let speed_blocked = draw_player_chosen(&s.opts) || optimised::farther();
    let mut found = Vec::new();
    // (The size of the picture is ours to settle, and what the engine has not heard of yet is no difference.)
    for o in s.opts.iter().filter(|o| !o.def.at_launch() && !s.changed.contains(&o.def.key)) {
        // SAFETY: by contract; the places of the fields are the table's.
        let (Some(own), Some(is)) = (o.own, unsafe { block.has(o.def.target) }) else { continue };
        let meant = if o.def.key == flare_floor::KEY {
            flare_floor::expected(o.value(), own, s.output, external).unwrap_or(own)
        } else {
            let base = o
                .for_engine(upscaled)
                .or_else(|| level_bias::in_force(o, own, external))
                .or_else(|| {
                    let (scale, from_opt) = scale?;
                    if from_opt && let Some(v) = optimised::small_things(o.def.key, o.alone, own) {
                        return Some(v);
                    }
                    if from_opt && o.alone {
                        return None;
                    }
                    at_distance(o.def.key, own, scale)
                })
                .or_else(|| optimised::held_with(o.def.key, o.value(), o.alone, own, opt_on))
                .or_else(|| crisp_soft_shadows(o.def.key, o.value(), o.alone, own, crisp_on))
                .or_else(|| fog_cap::expected(o.def.key, o.value(), o.alone, own, s.output, drawn));
            let base = world_at_speed::adjust(o, own, base, speed_blocked);
            vram_distance::adjust(o, own, base, speed_blocked).unwrap_or(own)
        };
        if (is - meant).abs() > 1e-3 {
            found.push(format!("{} = {} (F1 has {})", o.def.key, o.text(is), o.text(meant)));
        }
    }
    found.join(", ")
}

/// How often the engine asks between two looks at what it has ([`otherwise`]): some seconds.
const LOOKS: u32 = 256;

/// Looks now and then, and writes down what is not as F1 has it whenever that is something else than before.
///
/// # Safety
/// `manager` is the engine's keeper of its settings, as `m` has it, and nobody else is at it.
unsafe fn look(manager: usize, m: &SettingsManager) {
    static ASKS: AtomicU32 = AtomicU32::new(0);
    static SAID: Mutex<(String, u32)> = Mutex::new((String::new(), 0));
    /// (What changes all the time is not to fill the log.)
    const MOST: u32 = 24;
    // SAFETY: by contract.
    if ASKS.fetch_add(1, Relaxed) % LOOKS != LOOKS - 1 || unsafe { waits(manager, m) } {
        return;
    }
    let found = {
        let guard = state();
        let Some(s) = guard.as_ref().filter(|s| s.output.is_some()) else { return };
        // SAFETY: by contract.
        unsafe { otherwise(s, Block((manager + m.current_at) as *mut u8)) }
    };
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if said.0 != found && said.1 < MOST {
        match found.as_str() {
            "" => tracing::info!("settings: the engine has them as F1 does again"),
            _ => tracing::info!("settings: the engine has some otherwise than F1, by a mod or the game itself: {found}"),
        }
        *said = (found, said.1 + 1);
    }
}

/// The most frames a second in these settings.
///
/// # Safety
/// As for [`applying`].
unsafe fn rate(block: Block) -> Option<u32> {
    let def = SETTINGS.iter().find(|def| def.key == "frame_rate")?;
    // SAFETY: by contract.
    unsafe { block.has(def.target) }.map(|v| v as u32)
}

/// Keep the interface dimensions in agreement with the back buffer allocation. (Of an output as large as the interface's plane it has one only where
/// the memory was measured for both: [`engine::budget::apart`].)
///
/// # Safety
/// As for [`applying`].
unsafe fn interface(block: Block, output: (u32, u32)) {
    const OWN: usize = 0x638;
    const WIDTH: usize = 0x63C;
    const HEIGHT: usize = 0x640;
    // SAFETY: by contract; read in the engine's code.
    unsafe {
        // (A size the engine kept itself is not measured for yet.)
        if output == (3840, 2160)
            && let Some(&base) = BASE.get()
            && let Err(why) = engine::budget::fit(base, output.0, output.1)
        {
            tracing::warn!("{why}");
        }
        if output == (3840, 2160) && !engine::budget::has_room_apart() {
            block.put(OWN, Kind::Bool, 0.0);
        } else {
            block.put(OWN, Kind::Bool, 1.0);
            let (w, h) = engine::budget::interface_size(output.0, output.1);
            block.put(WIDTH, Kind::U32, f64::from(w));
            block.put(HEIGHT, Kind::U32, f64::from(h));
        }
    }
}

static BASE: OnceLock<usize> = OnceLock::new();
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static LOD_INIT: AtomicUsize = AtomicUsize::new(0);
static WORLD_LOD: AtomicUsize = AtomicUsize::new(0);
static CHECK_DRAW: AtomicBool = AtomicBool::new(false);

/// Restores `world` from `1.0` back to the last applied `object_detail_distance` when owned by saved/live settings.
fn restore_world_lod(s: &State, world: &mut f32) -> Option<f32> {
    restore_world_lod_with(s, world, optimised::enabled())
}

fn restore_world_lod_with(s: &State, world: &mut f32, opt_on: bool) -> Option<f32> {
    let owned = draw_scale(&s.opts, opt_on).is_some()
        || s.opts.iter().any(|o| o.def.key == "object_detail_distance" && o.value().is_some())
        || vram_distance::is_active();
    let lod = s.applied_lod?;
    if owned && *world == 1.0 && lod != 1.0 && lod > 0.0 && lod <= 4.0 {
        *world = lod;
        Some(lod)
    } else {
        None
    }
}

/// Hooks the title's world LOD initializer (`0x1DF5040`) so a saved `draw_distance` / `object_detail_distance`
/// is not silently reset to `1.0` when the world finishes initializing.
extern "system" fn lod_init() {
    // SAFETY: the checked initializer takes no arguments.
    let original: extern "system" fn() = unsafe { std::mem::transmute(LOD_INIT.load(Acquire)) };
    original();
    let at = WORLD_LOD.load(Acquire);
    if at != 0 {
        let restored = state().as_ref().and_then(|s| {
            // SAFETY: hash-checked aligned float owned by this initializer on the startup thread.
            unsafe { restore_world_lod(s, &mut *(at as *mut f32)) }
        });
        if let Some(v) = restored {
            tracing::info!("settings: restored object_detail_distance = {v} after world LOD initialization");
        }
        CHECK_DRAW.store(true, Release);
    }
    engine::model_detail::started();
}

extern "system" fn apply(manager: usize, block: *mut u8, flag: u32) -> u64 {
    let told = state().as_mut().map(|s| {
        let given = chosen(&s.opts).is_some();
        // SAFETY: the engine's settings, which it is about to copy.
        let (said, rate) = unsafe { (applying(s, Block(block)), rate(Block(block))) };
        // (How long a frame takes is the renderer's. The engine counts its time by this field from now on, and not from when the player chose: before
        // the world is there that can be long ago, and with more frames than the field says its time would run too fast.)
        crate::render::frames::limit(rate);
        (said, s.output.filter(|_| !given))
    });
    if let Some((Some(said), output)) = told {
        tracing::info!("settings: the engine's first ones: {said}");
        // (A size it kept itself is not known before.)
        if let (Some((w, h)), Some(&base)) = (output, BASE.get()) {
            // SAFETY: the program of this build, which makes its pictures after this.
            if let Err(why) = unsafe { engine::budget::fit(base, w, h) } {
                tracing::error!("{why}");
            }
        }
    }
    // SAFETY: the engine's function, with its own arguments.
    unsafe {
        let original: extern "system" fn(usize, *mut u8, u32) -> u64 = std::mem::transmute(ORIGINAL.load(Relaxed));
        original(manager, block, flag)
    }
}

/// Something waits for the engine to hear of it.
static CHANGED: AtomicBool = AtomicBool::new(false);
/// Whether the pending change came from a player / `by_screen` / `sooner` (logged at `info!`), rather than `world_at_speed` alone (`debug!`).
static LOUD_CHANGE: AtomicBool = AtomicBool::new(false);
static ASKED: AtomicUsize = AtomicUsize::new(0);

fn mark_changed(loud: bool) {
    if loud {
        LOUD_CHANGE.store(true, Release);
    }
    CHANGED.store(true, Release);
}
/// So much memory of the card's may be in pictures the engine gave up for the change before when it hears of the next: a change may have it make
/// all of them anew, and there is not room for many sets of them.
const GIVEN_UP: u64 = 512 << 20;
/// When the player last chose something for which the engine makes its pictures anew ([`When::Reset`]).
static PICKED: Mutex<Option<Instant>> = Mutex::new(None);
/// The frame in which such a choice last went to the engine.
static TAKEN: AtomicU64 = AtomicU64::new(0);
/// Who goes through the values of such an option in a menu means the one he stops at. (A pad's or key's repeat takes a tenth of a second for each.)
const SETTLED: Duration = Duration::from_millis(400);
/// So many frames of the engine's come between two such changes: those with the pictures of the first are through by then, and what it gave up is gone.
const APART: u64 = 12;

/// `XIAOHU_NATIVE_PC_RESET_GATHERS=1`: what is chosen in F1 one after the other goes to the engine together. Each change that has it make its pictures
/// anew stops the game for 1 to 1.6 seconds (two in a player's logs, 29 Dec 2026). A row's value goes there after 0.4 seconds and the upscaler's after 1.2,
/// so that each has a stop of its own.
const GATHERS: &str = "XIAOHU_NATIVE_PC_RESET_GATHERS";
/// With that, and the menu open: so long after the last choice. (Closed, it goes as soon as ever.)
const GATHERED_FOR: Duration = Duration::from_millis(2500);
/// A choice that has not gone to the engine after so long keeps nobody else waiting.
const STUCK: Duration = Duration::from_secs(10);
/// How many such choices were made since the engine last heard of any.
static GATHERED: AtomicU64 = AtomicU64::new(0);

fn gathers() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_native_core::switch::on(GATHERS))
}

/// How long a choice stands before the engine makes its pictures anew for it, where that is `usual` else.
pub(crate) fn stands_for(usual: Duration) -> Duration {
    stands_with(usual, gathers() && crate::panels::menu_open())
}

fn stands_with(usual: Duration, together: bool) -> Duration {
    if together { usual.max(GATHERED_FOR) } else { usual }
}

/// Whether the engine makes its pictures anew soon anyway, for something else that was chosen: the upscaler's own wish goes with that.
pub(crate) fn others_come() -> bool {
    if !gathers() {
        return false;
    }
    let picked = PICKED.lock().unwrap_or_else(|e| e.into_inner()).map(|at| at.elapsed());
    come(picked, crate::render::frames::now().saturating_sub(TAKEN.load(Relaxed)))
}

/// `picked`: how long ago something was chosen that still waits; `frames`: how many ago the engine last heard of such a choice.
fn come(picked: Option<Duration>, frames: u64) -> bool {
    picked.is_some_and(|ago| ago < STUCK) || frames < APART
}

/// Whether the engine may hear of a choice made so long ago, when it heard of the one before so many frames ago. `stands`: how long it has to stand.
fn settled(picked: Option<Duration>, frames: u64, stands: Duration) -> bool {
    picked.is_none_or(|ago| ago >= stands && frames >= APART)
}
/// What the option for how far things are drawn changes ([`at_distance`]).
const BY_DISTANCE: [&str; 3] = ["object_detail_distance", "grass_lod", "small_cull_threshold"];

/// Puts what the player changed into a copy of the engine's settings. What it was, for the log.
///
/// # Safety
/// As for [`applying`].
unsafe fn changing(s: &mut State, block: Block) -> String {
    // SAFETY: by contract.
    unsafe { changing_with(s, block, optimised::enabled()) }
}

/// # Safety
/// As for [`changing`].
unsafe fn changing_with(s: &mut State, block: Block, opt_on: bool) -> String {
    let changed = std::mem::take(&mut s.changed);
    let farther = changed.contains(&"draw_distance") || (opt_on && changed.contains(&"object_detail_distance"));
    let upscaled = upscaled(&s.opts);
    let external = crate::render::upscaler::external_wished().unwrap_or(upscaled);
    let drawn = drawn_scale(&s.opts, external);
    let scale = draw_scale(&s.opts, opt_on);
    let speed_blocked = draw_player_chosen(&s.opts) || optimised::farther();
    let mut given = Vec::new();
    for o in &s.opts {
        let key = o.def.key;
        let Some(own) = o.own.filter(|_| changed.contains(&key) || (farther && BY_DISTANCE.contains(&key))) else { continue };
        let v = if key == flare_floor::KEY {
            flare_floor::for_engine(o.value(), own, s.output, external).unwrap_or(own)
        } else {
            let base = o
                .for_engine(upscaled)
                .or_else(|| level_bias::in_force(o, own, external))
                .or_else(|| {
                    let (scale, from_opt) = scale?;
                    if from_opt && let Some(v) = optimised::small_things(key, o.alone, own) {
                        return Some(v);
                    }
                    if from_opt && o.alone {
                        return None;
                    }
                    at_distance(key, own, scale)
                })
                .or_else(|| optimised::held_with(key, o.value(), o.alone, own, opt_on))
                .or_else(|| crisp_soft_shadows(key, o.value(), o.alone, own, engine::crisp_shadows::enabled()))
                .or_else(|| fog_cap::for_engine(key, o.value(), o.alone, own, s.output, drawn));
            let base = world_at_speed::adjust(o, own, base, speed_blocked);
            vram_distance::adjust(o, own, base, speed_blocked).unwrap_or(own)
        };
        // SAFETY: by contract.
        let was = unsafe { block.has(o.def.target) };
        // SAFETY: by contract.
        unsafe { block.takes(o.def.target, v) };
        let differed = was.is_none_or(|prev| (prev - v).abs() > 1e-6);
        if key == world_at_speed::SMALL_CULL {
            if differed {
                world_at_speed::note_commit(Some(v), None);
            }
        } else if key == world_at_speed::OBJECT_DETAIL {
            s.applied_lod = Some(v as f32);
            if differed {
                world_at_speed::note_commit(None, Some(v));
            }
        }
        given.push(format!("{key} = {}", o.text(v)));
    }
    given.join(", ")
}

/// The engine asks once a frame whether its settings want something done. What the player changed meanwhile goes to it then, the way its own menus
/// would change it: a copy of what is current with the new values in it, given to its function for that. It makes them current when it is time.
extern "system" fn asked(manager: usize) -> u64 {
    engine::finer::frame();
    engine::at_speed::frame();
    crate::system::frame();
    if CHECK_DRAW.swap(false, AcqRel) {
        let at = WORLD_LOD.load(Acquire);
        if at != 0 {
            let restored = state().as_ref().and_then(|s| {
                // SAFETY: hash-checked world LOD float in the loaded title image.
                unsafe { restore_world_lod(s, &mut *(at as *mut f32)) }
            });
            if let Some(v) = restored {
                tracing::info!("settings: restored object_detail_distance = {v} on frame check");
            }
        }
    }
    if by_screen::due()
        && let Some(s) = state().as_mut()
        && by_screen::follow(s)
    {
        s.changed.push(by_screen::ROW);
        mark_changed(true);
    }
    if sooner::due()
        && let Some(s) = state().as_mut()
        && sooner::follow(s)
    {
        s.changed.push(sooner::ROW);
        mark_changed(true);
    }
    let [cull_due, detail_due] = world_at_speed::due();
    if (cull_due || detail_due)
        && let Some(s) = state().as_mut()
        && s.output.is_some()
        && !draw_player_chosen(&s.opts)
        && !optimised::farther()
    {
        let can_move = |key: &str| s.opts.iter().any(|o| o.def.key == key && o.value().is_none() && !o.alone);
        let mut pushed = false;
        if cull_due && can_move(world_at_speed::SMALL_CULL) && !s.changed.contains(&world_at_speed::SMALL_CULL) {
            s.changed.push(world_at_speed::SMALL_CULL);
            pushed = true;
        }
        if detail_due && can_move(world_at_speed::OBJECT_DETAIL) && !s.changed.contains(&world_at_speed::OBJECT_DETAIL) {
            s.changed.push(world_at_speed::OBJECT_DETAIL);
            pushed = true;
        }
        if pushed {
            mark_changed(false);
        }
    }
    if vram_distance::enabled() {
        let eligible = state().as_ref().is_some_and(|s| {
            s.output.is_some()
                && !draw_player_chosen(&s.opts)
                && !optimised::farther()
                && s.opts.iter().any(|o| {
                    o.def.key == world_at_speed::OBJECT_DETAIL
                        && o.value().is_none()
                        && !o.alone
                        && o.own.is_some_and(|own| {
                            let cur = draw_scale(&s.opts, optimised::enabled())
                                .and_then(|(scale, _)| at_distance(o.def.key, own, scale))
                                .unwrap_or(own);
                            cur > vram_distance::STEP_TO + 1e-6
                        })
                })
        });
        if vram_distance::due(eligible)
            && let Some(s) = state().as_mut()
            && s.output.is_some()
            && !draw_player_chosen(&s.opts)
            && !optimised::farther()
            && s.opts.iter().any(|o| o.def.key == world_at_speed::OBJECT_DETAIL && o.value().is_none() && !o.alone)
            && !s.changed.contains(&world_at_speed::OBJECT_DETAIL)
        {
            s.changed.push(world_at_speed::OBJECT_DETAIL);
            mark_changed(false);
        }
    }
    if CHANGED.load(Acquire)
        && crate::render::pictures_given_up() < GIVEN_UP
        && settled(
            PICKED.lock().unwrap_or_else(|e| e.into_inner()).map(|at| at.elapsed()),
            crate::render::frames::now().saturating_sub(TAKEN.load(Relaxed)),
            stands_for(SETTLED),
        )
        && let Some(m) = engine::places().ok().and_then(|places| places.settings.as_ref())
    {
        // SAFETY: the engine's keeper of its settings, on the thread that looks after them.
        unsafe { hand_over(manager, m) };
    }
    if let Some(m) = engine::places().ok().and_then(|places| places.settings.as_ref()) {
        // SAFETY: as above.
        unsafe { look(manager, m) };
    }
    // SAFETY: the engine's function, with its own argument.
    let original: extern "system" fn(usize) -> u64 = unsafe { std::mem::transmute(ASKED.load(Relaxed)) };
    original(manager)
}

/// Whether the engine is still at the change before: what is current is not what it was given yet.
///
/// # Safety
/// As for [`hand_over`].
unsafe fn waits(manager: usize, m: &SettingsManager) -> bool {
    // SAFETY: by contract.
    [m.pending_flag_at, m.restart_flag_at].iter().any(|at| unsafe { ((manager + at) as *const u8).read() } != 0)
}

/// # Safety
/// `manager` is the engine's keeper of its settings, as `m` has it, and nobody else is at it.
unsafe fn hand_over(manager: usize, m: &SettingsManager) {
    // SAFETY: by contract.
    if unsafe { waits(manager, m) } {
        // (It is still at the change before: with the next frame, then.)
        return;
    }
    let mut copy = vec![0u128; BLOCK_SIZE.div_ceil(16)];
    let block = copy.as_mut_ptr().cast::<u8>();
    let (given, loud) = {
        let mut guard = state();
        let Some(s) = guard.as_mut() else { return };
        CHANGED.store(false, Relaxed);
        let loud = LOUD_CHANGE.swap(false, AcqRel);
        if PICKED.lock().unwrap_or_else(|e| e.into_inner()).take().is_some() {
            TAKEN.store(crate::render::frames::now(), Relaxed);
            let together = GATHERED.swap(0, Relaxed);
            if together > 1 && gathers() {
                tracing::info!("settings: {together} choices go to the engine together: its pictures are made anew once for them");
            }
        }
        // SAFETY: as many bytes on both sides; the copy is ours alone.
        let given = unsafe {
            std::ptr::copy_nonoverlapping((manager + m.current_at) as *const u8, block, BLOCK_SIZE);
            changing(s, Block(block))
        };
        (given, loud)
    };
    if given.is_empty() {
        return;
    }
    // SAFETY: the function in the keeper's own table; it copies the block.
    let took = unsafe {
        let table = (manager as *const usize).read();
        let take: extern "system" fn(usize, *const u8) -> u8 = std::mem::transmute(((table + m.set_slot) as *const usize).read());
        take(manager, block) & 1 != 0
    };
    if loud {
        tracing::info!("settings: the engine {}: {given}", if took { "changes" } else { "has already" });
    } else {
        tracing::debug!("settings: the engine {}: {given}", if took { "changes" } else { "has already" });
    }
}

/// Puts [`applying`] before the engine's own function that makes settings current, and [`asked`] before the one that says whether there are new ones.
///
/// # Safety
/// The program of this build is mapped at `base` and nothing of it runs yet; [`load`] was called.
pub unsafe fn install(base: usize) -> Result<(), String> {
    let _ = BASE.set(base);
    let manager = engine::places()?.settings.as_ref().ok_or("the engine: its settings are not in the table for this build")?;
    let f = &manager.apply;
    // SAFETY: by contract; the bytes are compared.
    unsafe {
        let chosen = state().as_ref().and_then(|s| chosen(&s.opts));
        if let Some((shape::Shape { output: (w, h), smaller }, why)) = chosen {
            engine::budget::fit(base, w, h)?;
            engine::shapes::fit(base, w, h)?;
            if engine::budget::wide() {
                engine::wide_interface::install(base)?;
                // (A mod may have its own there. The map works without it.)
                if let Err(why) = engine::map_cursor::install(base, engine::budget::interface_size(w, h)) {
                    tracing::warn!("{why}");
                }
            }
            crate::render::canvas::set_smaller(smaller);
            if let Some((sw, sh)) = smaller {
                tracing::info!("settings: supersampling: the engine makes {w}x{h}, the window is for {sw}x{sh}");
            }
            if let Some(why) = why {
                tracing::warn!("settings: {why}: it is {w}x{h}");
            }
            crate::render::plan_fg_output(w, h, wanted(Target::Hdr) == Some(1.0));
        } else {
            crate::render::plan_fg_output(1920, 1080, wanted(Target::Hdr) == Some(1.0));
        }
        WORLD_LOD.store(base + manager.world_lod, Release);
        if let Err(e) = xiaohu_native_loader::detour(base + manager.lod_init.rva, manager.lod_init.entry, manager.lod_init.rip_relative, lod_init as *const () as usize, &LOD_INIT) {
            tracing::warn!("settings: world LOD initialization hook unavailable at +{:#x}: {e}", manager.lod_init.rva);
        }
        let ours = [(f, apply as *const () as usize, &ORIGINAL), (&manager.needs_update, asked as *const () as usize, &ASKED)];
        for (f, ours, original) in ours {
            xiaohu_native_loader::detour(base + f.rva, f.entry, f.rip_relative, ours, original).map_err(|e| format!("settings: the engine's at +{:#x}: {e}", f.rva))?;
        }
    }
    engine::cutscene_bars::show(wanted(Target::Ours(Ours::CutsceneBars)) != Some(0.0));
    world_at_speed::install();
    fog_cap::install();
    Ok(())
}

#[cfg(test)]
mod tests {
    use xiaohu_native_game::settings::BLOCK_SIZE;

    use super::*;
    use std::os::windows::fs::OpenOptionsExt as _;

    #[test]
    fn a_radeon_has_rays_and_generated_pictures_off_until_they_are_chosen_here() {
        let mut all: Vec<_> = SETTINGS.iter().map(|def| Opt { def, pick: None, env: None, classic: None, by_mode: false, alone: false, own: None, begun: None }).collect();
        let place = |key: &str| SETTINGS.iter().position(|def| def.key == key).unwrap();
        let [rays, pictures, upscaler, mode] = ["ray_tracing", "frame_generation", "upscaler", "upscaler_mode"].map(place);
        for (at, word) in [(rays, "hardware"), (pictures, "2x"), (upscaler, "dlss"), (mode, "native")] {
            all[at].classic = meant(all[at].def, word);
            assert!(all[at].value().is_some(), "{word}");
        }
        waits_for_a_choice_here(&mut all);
        within(&mut all, |o| o.def.key == RAYS, Some(&("AMD Radeon RX 6700 XT".to_owned(), 12 << 30)));
        let value = |all: &[Opt], at: usize| all[at].value();
        let word = |at: usize, word: &str| meant(&SETTINGS[at], word);
        assert_eq!([rays, pictures, upscaler, mode].map(|at| value(&all, at)), [word(rays, "off"), word(pictures, "off"), word(upscaler, "fsr"), word(mode, "native")]);
        // Chosen in Native's own menu they count.
        for (at, chosen) in [(rays, "hardware"), (pictures, "2x")] {
            let wanted = word(at, chosen);
            all[at].pick = SETTINGS[at].choices.iter().position(|c| Some(c.value) == wanted);
            assert_eq!(value(&all, at), wanted, "{chosen}");
        }
        assert_eq!(["AMD Radeon RX 6700 XT", "amd custom gpu 0405", "NVIDIA GeForce RTX 4070", "Intel(R) Arc(TM) B580 Graphics"].map(is_radeon), [true, true, false, false]);
    }

    fn opts(text: &str) -> Vec<Opt> {
        let mut all = options(Path::new("settings.ini"), &file::File::parse(text));
        // (Whoever runs the tests may have some of the variables.)
        all.iter_mut().for_each(|o| o.env = None);
        all
    }

    /// What Reflex is by a file's text, as a start reads it.
    fn reflex_of(text: &str) -> f64 {
        opt(&mut opts(text), "reflex").value().unwrap_or(0.0)
    }

    #[test]
    fn reflex_goes_off_once_and_what_is_chosen_afterwards_stays() {
        let at = std::env::temp_dir().join(format!("xiaohu-native-reflex-once-{}", std::process::id()));
        std::fs::create_dir_all(&at).unwrap();
        let path = at.join("settings.ini");
        // One start: what the file says afterwards, and whether Reflex may have been on.
        let start = |text: &str| {
            std::fs::write(&path, text).unwrap();
            let was = reflex_goes_off_once(&path, text).map(|(_, was)| was);
            (std::fs::read_to_string(&path).unwrap(), was)
        };
        for (text, had) in [
            ("[picture]\nhdr = on\nreflex = on\ntaa = 1\n", true),
            ("[picture]\nreflex = Boost\n", true),
            ("[picture]\nreflex = 1\n", true),
            ("[picture]\nreflex = off\nreflex = on\n", true),
            ("[picture]\nreflex = default\n", true),
            ("[picture]\nhdr = on\n", true),
            ("[picture]\nreflex = off\n", false),
        ] {
            let (first, was) = start(text);
            assert_eq!((was, reflex_of(&first)), (Some(had), 0.0), "{text}{first}");
            assert!(first.contains("reflex_off_once = done\n") && first.contains("hdr = on") == text.contains("hdr = on") && first.contains("taa = 1") == text.contains("taa = 1"), "{first}");
            // The second start changes nothing, and neither does one after the player turned it on again.
            assert_eq!(start(&first), (first.clone(), None));
            for (word, value) in [("on", 1.0), ("boost", 2.0)] {
                std::fs::write(&path, &first).unwrap();
                keep(&path, setting("reflex"), word).unwrap();
                let chosen = std::fs::read_to_string(&path).unwrap();
                assert_eq!((start(&chosen), reflex_of(&chosen)), ((chosen.clone(), None), value), "{chosen}");
            }
        }
        // A fresh PC: off, with the line in the new file, so what is chosen in it stays.
        let mut fresh = file::File::parse(&file::default_text());
        assert_eq!((reflex_off_once(&mut fresh), reflex_of(&fresh.text())), (None, 0.0));
        fresh.set("reflex", "on", "picture");
        assert_eq!((reflex_off_once(&mut fresh), reflex_of(&fresh.text())), (None, 1.0));
        // Where the line cannot be written nothing is changed: here somebody else changed the file meanwhile.
        std::fs::write(&path, "reflex = boost\n").unwrap();
        assert!(reflex_goes_off_once(&path, "reflex = on\n").is_none());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "reflex = boost\n");
        // What the player chooses in such a start is his choice all the same at the next one.
        keep(&path, setting("reflex"), "on").unwrap();
        let chosen = std::fs::read_to_string(&path).unwrap();
        assert_eq!((start(&chosen), reflex_of(&chosen)), ((chosen.clone(), None), 1.0), "{chosen}");
        std::fs::remove_dir_all(&at).unwrap();
        assert!(anothers_key(REFLEX_OFF_ONCE), "nobody is warned of it");
    }

    #[test]
    fn classics_reflex_counts_only_where_it_was_chosen_for_native() {
        assert_eq!([None, Some(""), Some("ray_reconstruction,frame_generation"), Some("reflex_own")].map(reflex_chosen_for_native), [false; 4]);
        assert!(reflex_chosen_for_native(Some("reflex")) && reflex_chosen_for_native(Some("frame_generation, Reflex")));
        // By itself it is off, whatever was before; a choice in the player's own file goes before Classic's.
        assert_eq!((reflex_of(""), reflex_of("reflex = on\n"), reflex_of("reflex = off\n")), (0.0, 1.0, 0.0));
        assert_eq!(setting("reflex").target.layer_default(), Some("off"));
        let mut all = opts("reflex = off\n");
        opt(&mut all, "reflex").classic = Some(2.0);
        assert_eq!(opt(&mut all, "reflex").value(), Some(0.0));
        // The environment goes before both.
        opt(&mut all, "reflex").env = meant(setting("reflex"), "on");
        assert_eq!(opt(&mut all, "reflex").value(), Some(1.0));
    }

    #[test]
    fn what_is_chosen_here_comes_before_classics_and_own_goes_without_it() {
        let mut all = opts("[picture]\nhdr = off\nvignette = default\nreflex = own\nray_tracing = own\nray_tracing = default\ntaa = 1\ntaa = own\n");
        for (key, classic) in [("hdr", 1.0), ("vignette", 0.0), ("reflex", 2.0), ("ray_tracing", 1.0), ("taa", 2.0)] {
            opt(&mut all, key).classic = Some(classic);
        }
        // (The last line of a key counts, whichever of the two it is.)
        assert_eq!((opt(&mut all, "ray_tracing").value(), opt(&mut all, "taa").value(), opt(&mut all, "taa").of_classic()), (Some(1.0), None, None));
        assert_eq!((opt(&mut all, "hdr").value(), opt(&mut all, "vignette").value()), (Some(0.0), Some(0.0)));
        assert_eq!(opt(&mut all, "vignette").chosen_text(), Some("off"));
        opt(&mut all, "hdr").env = Some(1.0);
        assert_eq!((opt(&mut all, "hdr").value(), opt(&mut all, "reflex").value()), (Some(1.0), None));
        // A value between the menu's is one all the same.
        let rate = opt(&mut all, "frame_rate");
        rate.classic = Some(90.0);
        assert_eq!((rate.value(), rate.chosen_text(), rate.text(90.0)), (Some(90.0), None, "90".into()));
    }

    /// Made-up cards of 6, 8 and 12 GB under the launcher's modes.
    #[test]
    fn the_cards_limit_goes_before_the_mode_and_never_before_the_player() {
        let of = |file: &str, card: (&str, u64)| {
            let mut all = opts(file);
            opt(&mut all, "frame_generation").classic = Some(1.0);
            opt(&mut all, "resolution").classic = Some(size(2560, 1440));
            opt(&mut all, "upscaler_mode").classic = Some(0.58);
            opt(&mut all, RAYS).classic = None;
            let by_card = |o: &Opt| [RAYS, "frame_generation", "resolution", "upscaler_mode"].contains(&o.def.key);
            within(&mut all, by_card, Some(&(card.0.to_owned(), card.1 << 20)));
            ["frame_generation", "resolution", RAYS, "upscaler_mode"].map(|key| opt(&mut all, key).value())
        };
        let (large, less) = (Some(size(2560, 1440)), Some(size(1920, 1080)));
        assert_eq!(of("", ("NVIDIA GeForce RTX 4050 Laptop GPU", 6141)), [Some(0.0), less, Some(0.0), Some(0.58)]);
        assert_eq!(of("", ("NVIDIA GeForce RTX 5060", 8151)), [Some(0.0), less, Some(0.0), Some(0.58)]);
        assert_eq!(of("", ("NVIDIA GeForce RTX 4070", 12282)), [Some(1.0), large, Some(0.0), Some(0.58)]);
        assert_eq!(of("", ("NVIDIA GeForce RTX 5070", 12227)), [Some(1.0), large, Some(1.0), Some(0.58)]);
        // What the player chose here stays, however small the card is.
        let chosen = "frame_generation = 2x\nresolution = 3440x1440\nray_tracing = hardware\n";
        assert_eq!(of(chosen, ("NVIDIA GeForce RTX 5060", 8151)), [Some(1.0), Some(size(3440, 1440)), Some(1.0), Some(0.58)]);
    }

    /// The option the card was lost with stays away though Classic has it raised.
    #[test]
    fn what_lost_the_card_does_not_come_back_out_of_classics_file() {
        let folder = std::env::temp_dir().join(format!("xiaohu-native-lost-with-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("settings.ini");
        std::fs::write(&path, "[picture]\nray_tracing = default\n[untested]\nreflection_quality = default\n").unwrap();
        for (key, raised, line) in [("ray_tracing", 1.0, "ray_tracing = off"), ("reflection_quality", 3.0, "reflection_quality = own")] {
            let mut all = opts(&std::fs::read_to_string(&path).unwrap());
            opt(&mut all, key).classic = Some(raised);
            std::fs::write(loss(&path), key).unwrap();
            assert!(without_what_lost_the_card(&path, &mut all).is_some());
            assert_ne!(opt(&mut all, key).value(), Some(raised), "{key}");
            let text = std::fs::read_to_string(&path).unwrap();
            assert!(text.contains(line), "{text}");
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }

    fn opt<'a>(all: &'a mut [Opt], key: &str) -> &'a mut Opt {
        all.iter_mut().find(|o| o.def.key == key).unwrap()
    }

    fn setting(key: &str) -> &'static Setting {
        SETTINGS.iter().find(|s| s.key == key).unwrap()
    }

    /// Shadows of lamps by rays, chosen while the game ran, came with the next change of another row (a player's log, 29 Dec 2026).
    #[test]
    fn what_waits_for_the_next_start_does_not_come_with_another_rows_change() {
        const ROWS: [&str; 3] = ["reflection_quality", "rt_local_shadows", "global_illumination_quality"];
        let mut memory = vec![0u128; BLOCK_SIZE.div_ceil(16)];
        let block = Block(memory.as_mut_ptr().cast());
        let with = |text: &str| State { path: PathBuf::new(), unread: None, turned_off: None, opts: opts(text), output: None, changed: Vec::new(), applied_lod: None };
        // SAFETY: a block of our own, as large as the engine's.
        let has = || ROWS.map(|key| unsafe { block.has(setting(key).target) }.unwrap());
        assert!(ROWS.map(|key| matches!(setting(key).when, When::Start(_))) == [true, true, false]);
        let mut s = with("rt_local_shadows = medium\n");
        // SAFETY: as above.
        unsafe {
            applying_with(&mut s, block, false);
            assert_eq!(has(), [0.0, 1.0, 0.0]);
            for key in ROWS {
                opt(&mut s.opts, key).pick = choice(setting(key), "high").flatten();
            }
            // As the menu does it: the row that may change goes into a copy, and the engine makes that current.
            s.changed.push("global_illumination_quality");
            changing_with(&mut s, block, false);
            applying_with(&mut s, block, false);
            assert_eq!(has(), [0.0, 1.0, 2.0]);
            // The next start has all of it.
            let mut next = with("reflection_quality = high\nrt_local_shadows = high\nglobal_illumination_quality = high\n");
            applying_with(&mut next, block, false);
            assert_eq!(has(), [2.0; 3]);
        }
    }
    #[test]
    fn what_somebody_else_changed_is_named() {
        let mut memory = vec![0u128; BLOCK_SIZE.div_ceil(16)];
        let block = Block(memory.as_mut_ptr().cast());
        let field = |key: &str| match setting(key).target {
            Target::Field { at, kind } => (at, kind),
            _ => panic!("{key} is a field"),
        };
        let (shadows, kind) = field("rt_local_shadows");
        let mut s = State {
            path: PathBuf::new(),
            unread: None,
            turned_off: None,
            opts: opts("[picture]\nshadow_soft_shadows = high\n"),
            output: None,
            changed: Vec::new(),
            applied_lod: None,
        };
        let soft = opt(&mut s.opts, "shadow_soft_shadows").value().unwrap();
        // SAFETY: a block of our own, as large as the engine's.
        unsafe {
            block.put(shadows, kind, 1.0);
            applying(&mut s, block);
            assert_eq!(otherwise(&s, block), "", "as the engine and the player have it");
            block.put(shadows, kind, 3.0);
            let found = otherwise(&s, block);
            assert!(found.starts_with("rt_local_shadows = ") && !found.contains(','), "{found}");
            let (at, kind) = field("shadow_soft_shadows");
            block.put(at, kind, soft + 1.0);
            assert!(otherwise(&s, block).contains("shadow_soft_shadows = "));
            // The player has just chosen it, and the engine has not heard of it.
            s.changed.push("shadow_soft_shadows");
            assert_eq!(otherwise(&s, block), found);
        }
    }

    #[test]
    fn where_nobody_chose_a_rate_it_goes_by_the_screen_and_a_choice_is_never_touched() {
        let mut memory = vec![0u128; BLOCK_SIZE.div_ceil(16)];
        let block = Block(memory.as_mut_ptr().cast());
        let Target::Field { at, kind } = setting("frame_rate").target else { panic!("a field") };
        let with = |text: &str| State { path: PathBuf::new(), unread: None, turned_off: None, opts: opts(text), output: None, changed: Vec::new(), applied_lod: None };
        // SAFETY: a block of our own, as large as the engine's.
        unsafe {
            let (mut free, mut chosen) = (with(""), with("frame_rate = 40\n"));
            by_screen::read_for_test(Some(144), 2);
            for (s, want) in [(&mut free, 60.0), (&mut chosen, 40.0)] {
                block.put(at, kind, 30.0);
                applying(s, block);
                assert_eq!((block.get(at, kind), otherwise(s, block)), (want, String::new()));
            }
            // Frame generation goes to 4x: after two looks that say so. Then 60 Hz without FG (60) and 50 Hz (engine's own 30).
            by_screen::begin_for_test(Some(144), 2);
            for (hertz, times, want) in [(144, 4, 36.0), (60, 1, 60.0), (60, 2, 30.0), (50, 1, 30.0)] {
                by_screen::read_for_test(Some(hertz), times);
                assert_eq!([by_screen::follow(&free), by_screen::follow(&free), by_screen::follow(&free)], [false, true, false]);
                free.changed.push(by_screen::ROW);
                changing(&mut free, block);
                assert_eq!(block.get(at, kind), want);
            }
            by_screen::read_for_test(Some(144), 1);
            assert_eq!([by_screen::follow(&chosen), by_screen::follow(&chosen)], [false; 2]);
            assert_eq!(by_screen::number(), Some(60), "what default would be goes along");
        }
        by_screen::end_for_test();
    }

    #[test]
    fn the_last_good_value_counts_and_the_environment_before_it() {
        let mut all = opts("[picture]\nframe_rate = 30\nframe_rate = 40\nframe_rate = 45\nvignette = OFF\nvignette = typo\nheat_haze = off\nheat_haze = default\nwho = 1\nstray\n");
        assert_eq!(opt(&mut all, "frame_rate").value(), Some(40.0));
        assert_eq!((opt(&mut all, "vignette").value(), opt(&mut all, "heat_haze").value()), (Some(0.0), None));
        let rate = opt(&mut all, "frame_rate");
        rate.env = Some(144.0);
        assert_eq!((rate.value(), rate.text(144.0), rate.text(40.0)), (Some(144.0), "144".into(), "40".into()));
    }

    /// (`#2`, a screen or a card by its number, was read as the beginning of a comment.)
    #[test]
    fn every_choice_is_read_again_as_it_was_kept() {
        for def in SETTINGS {
            for (i, c) in def.choices.iter().enumerate() {
                let mut kept = file::File::parse(&file::default_text());
                kept.set(def.key, c.text, file::section(def.page));
                let kept = kept.text();
                assert_eq!(opt(&mut opts(&kept), def.key).pick, Some(i), "{} = {}", def.key, c.text);
            }
        }
        let monitor = |line: &str| opt(&mut opts(line), "monitor").value();
        assert_eq!(monitor("monitor = #2 # the left one\n"), Some(2.0));
        assert_eq!(monitor("monitor = default # 2\n"), None);
        // (So whoever writes it by hand may leave the sign out.)
        assert_eq!(monitor("monitor = 2\n"), Some(2.0));
    }

    #[test]
    fn a_variable_may_say_it_in_its_own_words() {
        let all = [
            ("frame_rate", "144", Some(144.0)),
            ("frame_rate", "0", None),
            ("frame_rate", "fast", None),
            ("traffic_density", "75%", Some(0.75)),
            ("traffic_density", "0.5", Some(0.5)),
            ("traffic_density", "9", None),
            ("display_mode", " Windowed ", Some(0.0)),
            ("display_mode", "fullscreen", Some(1.0)),
            ("resolution", "2560x1440", Some(size(2560, 1440))),
            ("resolution", "2560x1441", None),
            ("hdr", "true", Some(1.0)),
            ("upscaler", "off", Some(0.0)),
            ("first_person", "1", Some(1.0)),
            ("exposure", "-0.3", Some(-0.3)),
            ("exposure", "+0.5", Some(0.5)),
            ("exposure", "off", Some(0.0)),
            ("exposure", "3", None),
            ("hud_scale", "75%", Some(0.75)),
            ("hud_scale", "2", None),
            ("hud_placement", "Screen Edges", Some(1.0)),
            ("frame_generation", "1", Some(1.0)),
            ("frame_generation", "4", Some(3.0)),
            ("frame_generation", "6x", Some(5.0)),
            ("frame_generation", "7", None),
            ("draw_distance", "50%", Some(0.5)),
            ("adapter", "#2", Some(2.0)),
            ("adapter", "0", None),
            ("monitor", "#2", Some(2.0)),
            ("monitor", "", None),
            ("pace", "auto", Some(-1.0)),
            ("pace", "8", Some(8.0)),
            ("pause_idle", "90", Some(90.0)),
            ("background_fps", "30", Some(30.0)),
            ("background_fps", "24", Some(24.0)),
            ("background_fps", "off", Some(0.0)),
            ("background_fps", "2", None),
            ("background_fps", "on", None),
            ("background_fps", "true", None),
            ("menu_key", "Insert", Some(45.0)),
            ("menu_key", "off", Some(0.0)),
            ("menu_key", "on", None),
            ("menu_key", "yes", None),
            ("menu_key", "F5", None),
            ("pause_idle", "on", None),
            ("ray_tracing", "on", Some(1.0)),
            ("ray_tracing", "off", Some(0.0)),
            ("dsp_gain", "150%", Some(1.5)),
            ("skip_intro", "all", Some(2.0)),
            ("upscaler_mode", "0.75", Some(0.75)),
            ("upscaler_mode", "0.7123", Some(0.7123)),
            ("upscaler_mode", "71%", Some(0.71)),
            ("upscaler_mode", "balanced", Some(0.58)),
            ("upscaler_mode", "0.2", None),
            ("upscaler_sharpening", "0.25", Some(0.25)),
            ("upscaler_sharpening", "off", Some(0.0)),
        ];
        for (key, text, want) in all {
            assert_eq!(meant(setting(key), text), want, "{key}={text}");
        }
    }

    /// Else a card that has such memory by NVIDIA's driver alone is refused where the pipelines are made, and every one is made in the game.
    #[test]
    fn who_only_compiles_hears_of_the_cards_memory_and_writes_nothing() {
        let folder = std::env::temp_dir().join(format!("xiaohu-native-compiles-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("settings.ini");
        for (text, on) in [("[picture]\nnvapi_cvv = on\n", true), ("nvapi_cvv = off\n", false), ("nvapi_cvv = on\n", true), ("frame_rate = 60\n", false)] {
            std::fs::write(&path, text).unwrap();
            of_the_card(&path);
            assert_eq!(crate::render::cvv::asked(), on, "{text}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        }
        std::fs::remove_file(&path).unwrap();
        of_the_card(&path);
        assert!(!path.exists() && !crate::render::cvv::asked());
        std::fs::remove_dir(&folder).unwrap();
    }

    #[test]
    fn the_log_names_what_cannot_be_done_yet() {
        let text = "reflex = on\nhdr = off\ndepth_of_field = off\nvignette = on\naim_vignette = off\nframe_generation = 2x\nframe_generator = dlss\nray_reconstruction = off\nframe_rate = 60\npanel_scale = 100%\n";
        let missing: Vec<_> = opts(text).iter().filter(|o| o.value().is_some() && idle(o.def)).map(|o| o.def.key).collect();
        let mut want: Vec<&str> = vec![];
        want.sort_by_key(|k| SETTINGS.iter().position(|s| s.key == *k));
        assert_eq!(missing, want);
    }

    /// What Xiaohu Native writes: its names of today and of before, its own values, its other sections.
    #[test]
    fn a_file_of_xiaohu_natives_is_read_and_kept() {
        let theirs = "[picture]\nresolution = 2560x1440\ndraw_distance = 70%\nupscaler = dittosr\nframe_generator = mvfg\nframe_generation = 6x\nnvapi_cvv = on\nframe_warp = on\nframe_warp_reach = 2.5°\n\
            [untested]\ntexture_distance_all = 2\n[layer]\npipeline_cache_dir = D:\\a\n[controller]\nbind_a = b\n";
        let mut all = opts(theirs);
        let mut value = |key: &str| opt(&mut all, key).value();
        assert_eq!((value("resolution"), value("draw_distance"), value("texture_distance_all")), (Some(size(2560, 1440)), Some(0.7), Some(2.0)));
        assert_eq!((value("nvapi_cvv"), value("frame_warp"), value("frame_warp_reach")), (Some(1.0), Some(1.0), Some(2.5)));
        assert_eq!((value("upscaler"), value("frame_generator"), value("frame_generation")), (None, Some(3.0), Some(5.0)));
        let mut before = opts("upscaler = XeSS\nframe_generator = xess\nframe_generation = 2x\n");
        assert_eq!(["upscaler", "frame_generator", "frame_generation"].map(|key| opt(&mut before, key).value()), [None, Some(5.0), Some(1.0)]);
        assert_eq!(opt(&mut opts("upscaler = dlss-rr\n"), "upscaler").value(), opt(&mut opts("upscaler = dlss\n"), "upscaler").value());
        assert!(opt(&mut opts("upscaler = DLSS-RR\n"), "upscaler").value().is_some());
        let mut file = file::File::parse(theirs);
        // (Nobody is warned: each key and value is known here, or known to be another's.)
        for e in file.entries() {
            let known = SETTINGS.iter().find(|s| s.key == e.key).map_or(anothers_key(e.key), |s| choice(s, e.value).is_some() || anothers_value(e.key, e.value));
            assert!(known, "{} = {}", e.key, e.value);
        }
        assert_eq!(file.strays().count(), 0);
        file.set("draw_distance", "50%", "picture");
        assert_eq!(file.text(), theirs.replace("70%", "50%"));
        // The names from before.
        let mut all = opts("lod_scale = 2\ndraw_scale = 50%\n");
        assert_eq!((opt(&mut all, "object_detail_distance").value(), opt(&mut all, "draw_distance").value()), (Some(2.0), Some(0.5)));
        assert!(!anothers_key("who") && anothers_key("language"));
    }

    #[test]
    fn a_choice_changes_one_line_of_the_players_file() {
        let folder = std::env::temp_dir().join(format!("xiaohu-native-settings-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("settings.ini");
        // None yet: all of it is written, and reads as nothing set.
        keep(&path, setting("first_person"), "on").unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let set: Vec<_> = opts(&text).iter().filter(|o| o.value().is_some()).map(|o| o.def.key).collect();
        assert_eq!(set, ["first_person"]);
        // The player's own, with notes, other line ends and keys nobody here knows.
        let theirs = "; mine\r\n[picture]\r\nhdr = on ; for the TV\r\nsync_interval_of_mine = 1\r\nfirst_person = on\r\n";
        std::fs::write(&path, theirs).unwrap();
        keep(&path, setting("first_person"), "off").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), theirs.replace("first_person = on", "first_person = off"));
        // Somebody else wrote it meanwhile: theirs stays.
        assert!(write(&path, Some("what it was"), "ours").is_err());
        assert!(write(&path, None, "ours").is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), theirs.replace("first_person = on", "first_person = off"));
        // Written with an editor that takes two bytes for a letter: read all the same, and written the usual way.
        let wide = |text: &str| [vec![0xFF, 0xFE], text.encode_utf16().flat_map(u16::to_le_bytes).collect()].concat();
        std::fs::write(&path, wide(theirs)).unwrap();
        keep(&path, setting("first_person"), "off").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), theirs.replace("first_person = on", "first_person = off"));
        // Somebody has it for himself for a moment.
        let held = std::fs::File::options().read(true).share_mode(0).open(&path).unwrap();
        assert!(std::fs::read(&path).is_err());
        std::thread::scope(|s| {
            s.spawn(move || {
                std::thread::sleep(Duration::from_millis(200));
                drop(held);
            });
            keep(&path, setting("first_person"), "on").unwrap();
        });
        assert_eq!(std::fs::read_to_string(&path).unwrap(), theirs);
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1, "nothing is left over");
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn the_engines_settings_get_the_players_and_keep_the_rest() {
        let mut block = vec![0u8; BLOCK_SIZE];
        let b = Block(block.as_mut_ptr());
        let field = |key: &str| match setting(key).target {
            Target::Field { at, kind } => (at, kind),
            _ => panic!("{key} is no field"),
        };
        let (rate, lod, grass, small) = (field("frame_rate"), field("object_detail_distance"), field("grass_lod"), field("small_cull_threshold"));
        let Target::OutputSize { width_at, height_at } = setting("resolution").target else { panic!() };
        // SAFETY: a block of this test's.
        unsafe {
            let fill = || {
                b.put(rate.0, rate.1, 30.0);
                b.put(lod.0, lod.1, 1.0);
                b.put(grass.0, grass.1, 0.5);
                b.put(small.0, small.1, 0.0);
                b.put(width_at, Kind::U32, 1920.0);
                b.put(height_at, Kind::U32, 1200.0);
                b.put(0x638, Kind::Bool, 0.0);
            };
            fill();
            let mut s = State { path: PathBuf::new(), unread: None, turned_off: None, opts: opts("frame_rate = 60\ngrass_lod = default\n"), output: None, changed: Vec::new(), applied_lod: None };
            opt(&mut s.opts, "draw_distance").env = Some(0.5);
            let said = applying(&mut s, b).unwrap();
            assert!(said.contains("frame_rate = 60 (it had 30)") && said.contains("the picture is 1920x1080"), "{said}");
            let near = |a: f64, b: f64| assert!((a - b).abs() < 1e-5, "{a} {b}");
            near(b.get(rate.0, rate.1), 60.0);
            assert_eq!(super::rate(b), Some(60));
            near(b.get(lod.0, lod.1), 0.5);
            near(b.get(grass.0, grass.1), 0.25);
            near(b.get(small.0, small.1), 1.25);
            // The size the engine does not have, and nobody chose, became one it has, and the interface has its own picture.
            assert_eq!((b.get(width_at, Kind::U32), b.get(height_at, Kind::U32)), (1920.0, 1080.0));
            assert_eq!([0x638, 0x63C, 0x640].map(|at| b.get(at, if at == 0x638 { Kind::Bool } else { Kind::U32 })), [1.0, 3840.0, 2160.0]);
            // Again: the same comes out of it, and nothing is said.
            fill();
            assert_eq!(applying(&mut s, b), None);
            near(b.get(lod.0, lod.1), 0.5);
            assert_eq!(b.get(height_at, Kind::U32), 1080.0);
            super::interface(b, (5120, 1440));
            assert_eq!([0x638, 0x63C, 0x640].map(|at| b.get(at, if at == 0x638 { Kind::Bool } else { Kind::U32 })), [1.0, 7680.0, 2160.0]);
            // As large as the interface's picture, and no memory was measured for both: it has none.
            let mut s = State { path: PathBuf::new(), unread: None, turned_off: None, opts: opts(""), output: None, changed: Vec::new(), applied_lod: None };
            b.put(width_at, Kind::U32, 3840.0);
            b.put(height_at, Kind::U32, 2160.0);
            assert!(applying(&mut s, b).unwrap().ends_with("the picture is 3840x2160"));
            assert_eq!(b.get(0x638, Kind::Bool), 0.0);
        }
        // One the player chose stays; another shape and a larger picture come out of the options together.
        let of = |text: &str| chosen(&opts(text)).map(|(shape, _)| (shape.output, shape.smaller));
        assert_eq!(of("resolution = 3440x1440\n"), Some(((3440, 1440), None)));
        assert_eq!(of(""), None);
        if std::env::var_os("XIAOHU_NATIVE_CONSOLE").is_none() {
            assert_eq!(of("aspect_ratio = 21:9\n"), Some(((3440, 1440), None)));
            assert_eq!(of("resolution = 2560x1440\naspect_ratio = 21:9\n"), Some(((3440, 1440), None)));
            assert_eq!(of("resolution = 2560x1440\nsupersampling = 1.5\n"), Some(((3840, 2160), Some((2560, 1440)))));
        }
    }

    /// The first start on each screen, by the launcher's modes and without any.
    #[test]
    fn the_first_start_fills_the_players_screen() {
        if std::env::var_os("XIAOHU_NATIVE_CONSOLE").is_some() {
            return;
        }
        let of = |text: &str, mode: Option<(u32, u32)>, screen, small_card| {
            let mut all = opts(text);
            let row = opt(&mut all, "resolution");
            (row.classic, row.by_mode) = (mode.map(|(w, h)| size(w, h)), mode.is_some());
            chosen_at(&all, Around { screen: Some(screen), small_card }).unwrap().0.output
        };
        let (less, more) = (Some((1920, 1080)), Some((2560, 1440)));
        for (screen, modes) in [
            ((1920, 1080), [(1920, 1080), (2560, 1440), (1920, 1080)]),
            ((2560, 1440), [(1920, 1080), (2560, 1440), (2560, 1440)]),
            ((3440, 1440), [(2560, 1080), (3440, 1440), (3440, 1440)]),
            ((5120, 1440), [(3840, 1080), (5120, 1440), (5120, 1440)]),
            ((3840, 2160), [(1920, 1080), (2560, 1440), (3840, 2160)]),
            ((3840, 1600), [(2560, 1080), (3440, 1440), (3840, 1600)]),
            ((2880, 1800), [(1920, 1200), (2560, 1600), (2880, 1800)]),
            ((2560, 1600), [(1920, 1200), (2560, 1600), (2560, 1600)]),
            ((1920, 1200), [(1920, 1200), (1920, 1200), (1920, 1200)]),
        ] {
            assert_eq!([less, more, None].map(|mode| of("", mode, screen, false)), modes, "{screen:?}");
            // What the player chose stays on every screen, and so does the shape.
            assert_eq!(of("resolution = 1920x1080\n", more, screen, false), (1920, 1080));
            assert_eq!(of("resolution = 3440x1440\n", None, screen, true), (3440, 1440));
            assert_eq!(of("aspect_ratio = 16:9\n", more, screen, false), (2560, 1440));
            assert_eq!(of("aspect_ratio = 21:9\n", more, screen, false), (3440, 1440));
            assert_eq!(of("aspect_ratio = 21:9\n", less, screen, false), (2560, 1080));
        }
        // Chosen in Classic, it is no mode's.
        let mut all = opts("");
        opt(&mut all, "resolution").classic = Some(size(2560, 1440));
        assert_eq!(chosen_at(&all, Around { screen: Some((3440, 1440)), small_card: false }).unwrap().0.output, (2560, 1440));
        // A small card fills a wide screen at 1080 lines, and not one twice as wide.
        assert_eq!([(3440, 1440), (5120, 1440), (3840, 2160)].map(|screen| of("", None, screen, true)), [(2560, 1080), (1920, 1080), (1920, 1080)]);
        assert_eq!(of("", None, (3840, 1600), true), (2560, 1080));
        assert_eq!(of("aspect_ratio = 16:9\n", None, (3840, 1600), false), (2560, 1440));
        assert_eq!(of("", None, (3840, 1200), false), (3840, 1200));
        // A 16:9 screen outside TITLE_SIZES stays on listed().
        assert_eq!(of("", None, (1600, 900), false), (1280, 720));
        // The names the menu's own picks have.
        assert_eq!(["2560x1440", "1920x1080"].map(|name| filling(name, (3440, 1440), false)), ["3440x1440", "2560x1080"]);
        assert_eq!((filling("1920x1080", (5120, 1440), true), filling("2560x1440", (1920, 1080), false)), ("1920x1080", "2560x1440"));
    }

    #[test]
    fn the_engine_keeps_counting_its_pictures_under_dlss_and_fsr() {
        let Target::Field { at, kind } = setting("taa").target else { panic!() };
        let mut bytes = vec![0u8; BLOCK_SIZE];
        let b = Block(bytes.as_mut_ptr());
        for (text, has) in [
            ("taa = 0\n", 2.0),
            ("taa = 0\nupscaler = dlss\n", 2.0),
            ("taa = 0\nupscaler = fsr\n", 2.0),
            ("taa = 0\nupscaler = off\n", 0.0),
            ("taa = 1\nupscaler = dlss\n", 1.0),
            ("upscaler = off\n", 2.0),
        ] {
            let mut s = State { path: PathBuf::new(), unread: None, turned_off: None, opts: opts(text), output: None, changed: Vec::new(), applied_lod: None };
            opt(&mut s.opts, "upscaler").env = None;
            // SAFETY: a block of this test's.
            unsafe {
                b.put(at, kind, 2.0);
                let said = applying(&mut s, b).unwrap();
                assert_eq!(b.get(at, kind), has, "{text}");
                assert_eq!(said.contains("taa stays 2 (0 is only for the engine's own upscaler)"), text.starts_with("taa = 0") && has == 2.0, "{said}");
                // (And what it kept is not somebody else's doing.)
                assert!(!super::otherwise(&s, b).contains("taa"), "{text}");
                // Another upscaler while the game runs: the same comes out of it.
                let off = has == 0.0;
                let o = opt(&mut s.opts, "upscaler");
                o.pick = choice(o.def, if off { "dlss" } else { "off" }).unwrap();
                s.changed.push("taa");
                changing(&mut s, b);
                let then = if !text.starts_with("taa") { 2.0 } else if text.starts_with("taa = 1") { 1.0 } else if off { 2.0 } else { 0.0 };
                assert_eq!(b.get(at, kind), then, "{text} and the other upscaler");
            }
        }
    }

    #[test]
    fn a_change_goes_into_a_copy_of_what_the_engine_has() {
        let at = |key: &str| match setting(key).target {
            Target::Field { at, kind } => (at, kind),
            _ => unreachable!(),
        };
        let mut bytes = vec![0u8; BLOCK_SIZE];
        let block = Block(bytes.as_mut_ptr());
        // SAFETY: this test's own.
        let get = |key: &str| unsafe { block.get(at(key).0, at(key).1) };
        let put = |key: &str, v| unsafe { block.put(at(key).0, at(key).1, v) };
        put("frame_rate", 30.0);
        put("object_detail_distance", 1.0);
        put("small_cull_threshold", 1.0);
        let mut s = State { path: PathBuf::new(), unread: None, turned_off: None, opts: opts("frame_rate = 60\n"), output: Some((2560, 1440)), changed: Vec::new(), applied_lod: None };
        // SAFETY: as above.
        let turn = |s: &mut State| unsafe { changing(s, block) };
        // (What the engine had by itself is known from its first settings.)
        for o in &mut s.opts {
            // SAFETY: as above.
            o.own = unsafe { block.has(o.def.target) };
        }
        assert_eq!(turn(&mut s), "");
        let pick = |s: &mut State, key: &'static str, text: &str| {
            let o = s.opts.iter_mut().find(|o| o.def.key == key).unwrap();
            o.pick = choice(o.def, text).unwrap();
            s.changed.push(key);
        };
        pick(&mut s, "frame_rate", "default");
        assert_eq!((turn(&mut s).as_str(), get("frame_rate")), ("frame_rate = 30", 30.0));
        // (Nothing chosen is a limit too: the engine's own.)
        // SAFETY: as above.
        assert_eq!(unsafe { rate(block) }, Some(30));
        // How far things are drawn is three fields, except what the player has set by itself.
        pick(&mut s, "draw_distance", "50%");
        pick(&mut s, "small_cull_threshold", "4");
        turn(&mut s);
        assert_eq!((get("object_detail_distance"), get("small_cull_threshold"), get("grass_lod")), (0.5, 4.0, 0.0));
        pick(&mut s, "draw_distance", "default");
        pick(&mut s, "small_cull_threshold", "default");
        turn(&mut s);
        assert_eq!((get("object_detail_distance"), get("small_cull_threshold")), (1.0, 1.0));
        assert!(s.changed.is_empty());
    }

    #[test]
    fn the_engine_makes_its_pictures_anew_for_the_value_the_player_stops_at() {
        let ms = |n| Some(Duration::from_millis(n));
        // What needs no new pictures goes at once, whatever was before.
        let settled = |picked, frames| settled(picked, frames, SETTLED);
        assert!(settled(None, 0));
        // The next value comes soon after; or the frames of the change before are still on their way.
        assert!(!settled(ms(100), 1000) && !settled(ms(5000), 3));
        assert!(settled(ms(400), APART));
        assert!(matches!(setting("global_illumination_quality").when, When::Reset));
    }

    #[test]
    fn what_is_chosen_one_after_the_other_goes_together() {
        let ms = Duration::from_millis;
        // Without the switch, or with the menu closed, all is as it was.
        assert_eq!((stands_with(SETTLED, false), stands_with(ms(1200), false)), (SETTLED, ms(1200)));
        // With both the engine's own rows and the upscaler's stand equally long, and a row 2 s behind the one before is still in time.
        assert_eq!((stands_with(SETTLED, true), stands_with(ms(1200), true)), (GATHERED_FOR, GATHERED_FOR));
        assert!(!settled(Some(ms(2000)), 1000, stands_with(SETTLED, true)) && settled(Some(ms(2500)), 1000, stands_with(SETTLED, true)));
        // The upscaler goes with a choice that waits, or is on its way; one that is stuck does not hold it for ever.
        assert!(come(Some(ms(100)), 1000) && come(None, 3));
        assert!(!come(None, APART) && !come(Some(STUCK), 1000));
    }

    #[test]
    fn a_model_is_a_letter_or_its_number() {
        let of = |key: &str| SETTINGS.iter().find(|d| d.key == key).unwrap();
        for key in ["dlss_preset", "rr_preset"] {
            assert_eq!(["E", " e ", "5", "0", "16", "p", "off"].map(|t| meant(of(key), t)), [Some(5.0), Some(5.0), Some(5.0), Some(0.0), None, None, None]);
        }
        // The plain words are for DLSS's own model alone, and no letters.
        assert_eq!(["faster", " Sharper ", "fast"].map(|t| meant(of("dlss_preset"), t)), [Some(100.0), Some(101.0), None]);
        assert_eq!(["faster", "sharper"].map(|t| meant(of("rr_preset"), t)), [None, None]);
        assert_eq!(["lighter", " Lighter "].map(|t| meant(of("rr_preset"), t)), [Some(100.0), Some(100.0)]);
        // Each choice's word is the letter of its number, or one of those two.
        assert!(["dlss_preset", "rr_preset"].iter().flat_map(|k| of(k).choices.iter().map(move |c| (k, c))).all(|(k, c)| meant(of(k), c.text) == Some(c.value)));
    }

    #[test]
    fn the_probes_are_at_their_least_only_without_rays_and_where_nobody_chose() {
        let low = |file: &str| {
            let mut all = opts(file);
            for key in [RAYS, PROBES, "light_estimate"] {
                (opt(&mut all, key).classic, opt(&mut all, key).by_mode) = (None, false);
            }
            less_of_what_is_drawn_over(&mut all);
            opt(&mut all, PROBES).value()
        };
        assert_eq!(low("ray_tracing = off\n"), Some(0.0));
        assert_eq!(low(""), None, "unset means rays on");
        assert_eq!(low("ray_tracing = hardware\n"), None, "with rays the light is seen");
        assert_eq!(low("ray_tracing = off\nlight_estimate = off\n"), None, "nothing is written over it");
        // What stands in the file comes first.
        assert_eq!(low("ray_tracing = off\nglobal_illumination_quality = high\n"), Some(2.0));
        assert_eq!(low("ray_tracing = off\nglobal_illumination_quality = own\n"), None);
        // Classic's explicit choice stays; launcher mode defaults give way.
        for (by_mode, want) in [(false, Some(2.0)), (true, Some(0.0))] {
            let mut all = opts("ray_tracing = off\n");
            (opt(&mut all, PROBES).classic, opt(&mut all, PROBES).by_mode) = (Some(2.0), by_mode);
            (opt(&mut all, "light_estimate").classic, opt(&mut all, "light_estimate").by_mode) = (None, false);
            less_of_what_is_drawn_over(&mut all);
            assert_eq!(opt(&mut all, PROBES).value(), want, "by_mode={by_mode}");
        }
    }

    #[test]
    fn lamps_by_rays_out_of_classic_are_low_only_where_that_is_asked_for() {
        // The file, what Classic has, the switch: what counts then, and whether something was lowered.
        let of = |file: &str, classic: Option<f64>, not_by_classic: bool| {
            let mut all = opts(file);
            (opt(&mut all, RAYS).classic, opt(&mut all, RAYS).by_mode) = (None, false);
            (opt(&mut all, LAMPS).classic, opt(&mut all, LAMPS).by_mode) = (classic, false);
            let lowered = lamps_nobody_shows(&mut all, not_by_classic);
            (opt(&mut all, LAMPS).value(), lowered)
        };
        let high = Some(2.0);
        assert!(lamps_not_by_classic_of(None) && lamps_not_by_classic_of(Some("")) && lamps_not_by_classic_of(Some("1")));
        assert!(!lamps_not_by_classic_of(Some("0")) && !lamps_not_by_classic_of(Some("off")) && !lamps_not_by_classic_of(Some(" false ")));
        assert_eq!(of("", high, true), (Some(0.0), true));
        assert_eq!(of("", high, false), (high, false), "opt-out (=0): as ever");
        // What is chosen here stays, and the engine's own with `own`.
        assert_eq!(of("rt_local_shadows = high\n", high, true), (high, false));
        assert_eq!(of("rt_local_shadows = medium\n", Some(0.0), true), (Some(1.0), false));
        assert_eq!(of("rt_local_shadows = own\n", high, true), (None, false));
        // Nothing to lower, or no rays at all.
        assert_eq!([None, Some(0.0)].map(|classic| of("", classic, true)), [(None, false), (Some(0.0), false)]);
        assert_eq!(of("ray_tracing = off\n", high, true), (high, false));
        // The sun's are another option.
        let mut all = opts("");
        opt(&mut all, "rt_directional_shadows").classic = high;
        lamps_nobody_shows(&mut all, true);
        assert_eq!(opt(&mut all, "rt_directional_shadows").value(), high);
    }

    /// (After pull request 32, whose test this was; there the lamps were shown without a word, on every card.)
    #[test]
    fn lamps_above_low_are_shown_by_the_settings_only_where_that_is_asked_for_on_an_nvidia_card() {
        let of = |file: &str, classic: Option<f64>| {
            let mut all = opts(file);
            (opt(&mut all, RAYS).classic, opt(&mut all, RAYS).by_mode) = (None, false);
            (opt(&mut all, LAMPS).classic, opt(&mut all, LAMPS).by_mode) = (classic, false);
            lamps_above_low(&all)
        };
        let high = Some(2.0);
        assert!(of("", high), "what Classic raised counts");
        assert_eq!([None, Some(0.0)].map(|classic| of("", classic)), [false, false], "nothing raised, nothing to show");
        assert!(of("rt_local_shadows = medium\n", None) && of("rt_local_shadows = medium\n", Some(0.0)));
        assert!(!of("rt_local_shadows = low\n", high), "chosen low here");
        assert!(!of("ray_tracing = off\n", high), "no rays, nothing built");
        // The sun's are another option.
        let mut all = opts("");
        opt(&mut all, "rt_directional_shadows").classic = high;
        assert!(!lamps_above_low(&all));
        // Off by itself: without a word of either switch nothing is shown, whatever the settings and the card.
        assert!(!lamps_will_be_shown(None, false, true, true));
        // Asked for: only with such lamps, and only where an NVIDIA card draws.
        assert!(lamps_will_be_shown(None, true, true, true));
        assert!(!lamps_will_be_shown(None, true, false, true) && !lamps_will_be_shown(None, true, true, false));
        // The older switch's own word goes first, either way, as before.
        assert!(lamps_will_be_shown(Some(true), false, false, false) && !lamps_will_be_shown(Some(false), true, true, true));
        assert!(is_nvidia("NVIDIA GeForce RTX 4070") && is_nvidia(" geforce gtx 1660 ") && !is_nvidia("AMD Radeon RX 6800 XT") && !is_nvidia("Intel(R) Arc(TM) A770"));
    }

    /// `LAMPS_BY_SETTING` stays off by itself until a live night run verifies shadows behind walls and cost.
    #[test]
    fn lamps_by_setting_stays_off_by_itself_until_asked_for() {
        use std::ffi::OsStr;
        assert!(!lamps_by_setting_of(None), "unset: off");
        for off in ["0", "off", "false", "no", "", " 0 "] {
            assert!(!lamps_by_setting_of(Some(OsStr::new(off))), "{off:?}");
        }
        for on in ["1", "on", "true", "yes", " 1 "] {
            assert!(lamps_by_setting_of(Some(OsStr::new(on))), "{on:?}");
        }
    }

    #[test]
    fn radeon_lamps_cap_defaults_off_and_caps_even_native_choice_on_radeon() {
        for off in [None, Some(""), Some("0"), Some("off"), Some("false"), Some("no")] {
            assert!(!radeon_lamps_cap_from(off), "{off:?}");
        }
        for on in [Some("1"), Some("on"), Some(" ON "), Some("true"), Some("yes")] {
            assert!(radeon_lamps_cap_from(on), "{on:?}");
        }
        let run = |file: &str, radeon: bool, cap: bool| {
            let mut all = opts(file);
            (opt(&mut all, RAYS).classic, opt(&mut all, RAYS).by_mode) = (None, false);
            let capped = radeon_lamps_cap(&mut all, radeon, cap);
            (opt(&mut all, LAMPS).value(), capped)
        };
        assert_eq!(run("rt_local_shadows = high\n", true, false), (Some(2.0), false));
        assert_eq!(run("rt_local_shadows = high\n", false, true), (Some(2.0), false));
        assert_eq!(run("rt_local_shadows = high\n", true, true), (Some(0.0), true));
        assert_eq!(run("rt_local_shadows = low\n", true, true), (Some(0.0), false));
        assert_eq!(run("ray_tracing = off\nrt_local_shadows = high\n", true, true), (Some(2.0), false));
    }

    #[test]
    fn the_suns_rays_out_of_classic_are_the_engines_own_only_where_that_is_asked_for() {
        // The file, what Classic has and whether its mode says so, the switch: what counts then, and whether something was taken back.
        let of = |file: &str, classic: Option<f64>, by_mode: bool, not_by_classic: bool| {
            let mut all = opts(file);
            (opt(&mut all, RAYS).classic, opt(&mut all, RAYS).by_mode) = (None, false);
            if !file.contains("ray_reconstruction") {
                opt(&mut all, "ray_reconstruction").classic = None;
            }
            (opt(&mut all, SUN_RAYS).classic, opt(&mut all, SUN_RAYS).by_mode) = (classic, by_mode);
            let back = sun_rays_by_classic(&mut all, not_by_classic);
            (opt(&mut all, SUN_RAYS).value(), back)
        };
        let [low, medium, high] = [0.0, 1.0, 2.0].map(Some);
        assert_eq!(of("", high, false, true), (None, true));
        assert_eq!(of("", medium, false, true), (None, true));
        assert_eq!(of("", high, false, false), (high, false), "by itself: as ever");
        // What is chosen here stays, whatever Classic has, and so does what a mode asks for.
        assert_eq!(of("rt_directional_shadows = high\n", high, false, true), (high, false));
        assert_eq!(of("rt_directional_shadows = medium\n", low, false, true), (medium, false));
        assert_eq!(of("rt_directional_shadows = own\n", high, false, true), (None, false));
        assert_eq!(of("", high, true, true), (high, false));
        // Nothing to take back, no rays at all, or Ray Reconstruction from the start.
        assert_eq!([None, low].map(|classic| of("", classic, false, true)), [(None, false), (low, false)]);
        assert_eq!(of("ray_tracing = off\n", high, false, true), (high, false));
        assert_eq!(of("ray_reconstruction = on\n", high, false, true), (high, false));
        assert_eq!(of("ray_reconstruction = off\n", high, false, true), (None, true));
        // The lamps' are another option.
        let mut all = opts("");
        opt(&mut all, LAMPS).classic = high;
        opt(&mut all, SUN_RAYS).classic = None;
        sun_rays_by_classic(&mut all, true);
        assert_eq!(opt(&mut all, LAMPS).value(), high);
    }

    #[test]
    fn the_launcher_says_that_the_suns_rays_were_chosen_for_native() {
        assert!(sun_rays_chosen_for_native(Some("rt_directional_shadows")));
        assert!(sun_rays_chosen_for_native(Some("ray_reconstruction,frame_generation, rt_directional_shadows")));
        assert!([None, Some(""), Some("frame_generation"), Some("rt_local_shadows")].into_iter().all(|raw| !sun_rays_chosen_for_native(raw)));
        // The word is nobody else's.
        assert_eq!(chosen_for_native(Some("rt_directional_shadows")), (false, false));
    }

    #[test]
    fn card_defaults_drop_launcher_by_mode_preset_but_keep_every_player_choice() {
        let mut all = opts("");
        {
            let o = opt(&mut all, "dlss_preset");
            (o.classic, o.by_mode) = (Some(13.0), true);
        }
        clear_by_mode_dlss_preset(&mut all, false);
        assert_eq!(opt(&mut all, "dlss_preset").value(), Some(13.0));
        clear_by_mode_dlss_preset(&mut all, true);
        assert_eq!(opt(&mut all, "dlss_preset").value(), None);

        // Classic's own file (by_mode = false) is a player choice and stays.
        let mut classic = opts("");
        {
            let o = opt(&mut classic, "dlss_preset");
            (o.classic, o.by_mode) = (Some(13.0), false);
        }
        clear_by_mode_dlss_preset(&mut classic, true);
        assert_eq!(opt(&mut classic, "dlss_preset").value(), Some(13.0));

        // F1 and environment choices always win over launcher by_mode.
        let mut f1 = opts("[picture]\ndlss_preset = k\n");
        {
            let o = opt(&mut f1, "dlss_preset");
            (o.classic, o.by_mode) = (Some(5.0), true);
        }
        clear_by_mode_dlss_preset(&mut f1, true);
        assert_eq!(opt(&mut f1, "dlss_preset").value(), Some(11.0));
        opt(&mut f1, "dlss_preset").env = Some(10.0);
        assert_eq!(opt(&mut f1, "dlss_preset").value(), Some(10.0));
    }

    #[test]
    fn the_start_after_a_lost_card_is_watched_and_then_no_more() {
        let at = std::env::temp_dir().join(format!("xiaohu-native-watch-{}", std::process::id()));
        std::fs::create_dir_all(&at).unwrap();
        let path = at.join("settings.ini");
        assert!(!watched_start(&path));
        for left in ["1", "3"] {
            std::fs::write(watch(&path), left).unwrap();
            assert_eq!([(); 3].map(|_| watched_start(&path)), [true, false, false]);
            assert!(!watch(&path).exists());
        }
        std::fs::write(watch(&path), "what").unwrap();
        assert!(!watched_start(&path));
        std::fs::remove_dir_all(&at).unwrap();
    }

    #[test]
    fn a_card_lost_beside_the_draws_counts_as_long_as_the_version_is_the_same() {
        let at = std::env::temp_dir().join(format!("xiaohu-native-beside-{}", std::process::id()));
        std::fs::create_dir_all(&at).unwrap();
        let file = beside_draws(&at.join("settings.ini"));
        assert!(!lost_with(&file, "4.1.0"), "nothing was lost");
        std::fs::write(&file, "4.1.0\n").unwrap();
        // (At every start, not at the next one alone.)
        assert_eq!([(); 3].map(|()| lost_with(&file, "4.1.0\n")), [true; 3]);
        assert!(!lost_with(&file, "4.1.1"));
        std::fs::write(&file, " ").unwrap();
        assert!(!lost_with(&file, ""));
        std::fs::remove_dir_all(&at).unwrap();
    }

    #[test]
    fn a_safe_start_leaves_what_the_card_was_lost_with_to_the_next_one() {
        let at = std::env::temp_dir().join(format!("xiaohu-native-lost-safe-{}", std::process::id()));
        std::fs::create_dir_all(&at).unwrap();
        let path = at.join("settings.ini");
        let text = "neural_rendering = on\n";
        std::fs::write(&path, text).unwrap();
        std::fs::write(loss(&path), "neural_rendering").unwrap();
        let start = |safe| after_a_loss(&path, &mut options(&path, &file::File::parse(text)), safe).map(|(keys, _)| keys);
        assert_eq!(start(true), None);
        assert!(loss(&path).exists() && std::fs::read_to_string(&path).unwrap() == text, "nothing is written");
        assert_eq!(start(false), Some(vec!["neural_rendering"]));
        assert!(!loss(&path).exists());
        std::fs::remove_dir_all(&at).unwrap();
    }

    #[test]
    fn what_the_card_was_lost_with_is_off_at_the_next_start_and_only_then() {
        let at = std::env::temp_dir().join(format!("xiaohu-native-lost-{}", std::process::id()));
        std::fs::create_dir_all(&at).unwrap();
        let path = at.join("settings.ini");
        std::fs::write(&path, "neural_rendering = on\nvignette = on\n").unwrap();
        let start = || {
            let text = std::fs::read_to_string(&path).unwrap();
            let mut opts = options(&path, &file::File::parse(&text));
            let off = without_what_lost_the_card(&path, &mut opts);
            (off.map(|(key, _)| key), opts.iter().find(|o| o.def.key == "neural_rendering").unwrap().value())
        };
        assert_eq!(start(), (None, Some(1.0)));
        std::fs::write(loss(&path), "neural_rendering").unwrap();
        assert_eq!(start(), (Some(vec!["neural_rendering"]), Some(0.0)));
        // The file has it, and the player may turn it on again.
        assert_eq!(start(), (None, Some(0.0)));
        keep(&path, SETTINGS.iter().find(|d| d.key == "neural_rendering").unwrap(), "on").unwrap();
        assert_eq!(start(), (None, Some(1.0)));
        assert!(std::fs::read_to_string(&path).unwrap().contains("vignette = on"));
        // One without an "off" goes back to its default; at its default it stays, and nothing is said.
        std::fs::write(&path, "rt_local_shadows = ultra\nvignette = on\n").unwrap();
        let start = || {
            std::fs::write(loss(&path), "rt_local_shadows").unwrap();
            let mut opts = options(&path, &file::File::parse(&std::fs::read_to_string(&path).unwrap()));
            let off = without_what_lost_the_card(&path, &mut opts);
            (off, opts.iter().find(|o| o.def.key == "rt_local_shadows").unwrap().value())
        };
        let (off, value) = start();
        assert!(off.is_some_and(|(keys, said)| keys == ["rt_local_shadows"] && said.contains("back at its default")) && value.is_none());
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("rt_local_shadows = default") && text.contains("vignette = on"), "{text}");
        assert_eq!(start(), (None, None));
        // Several may be why: all of the first row with one that is raised, and those of the rows behind it stay.
        let rows = ["rt_local_shadows rt_directional_shadows", "shadow_soft_shadows shadow_alpha_tinted_shadows"].join("\n");
        let start = |settings: &str| {
            std::fs::write(&path, settings).unwrap();
            std::fs::write(loss(&path), &rows).unwrap();
            let mut opts = options(&path, &file::File::parse(settings));
            let off = without_what_lost_the_card(&path, &mut opts).map(|(keys, _)| keys);
            (off, std::fs::read_to_string(&path).unwrap())
        };
        let (off, text) = start("rt_directional_shadows = medium\nrt_local_shadows = high\nshadow_soft_shadows = high\n");
        assert_eq!(off.map(|mut keys| { keys.sort(); keys }), Some(vec!["rt_directional_shadows", "rt_local_shadows"]));
        assert!(text.contains("rt_directional_shadows = default") && text.contains("rt_local_shadows = default") && text.contains("shadow_soft_shadows = high"), "{text}");
        let (off, text) = start("shadow_soft_shadows = high\nrt_local_shadows = default\nshadow_alpha_tinted_shadows = on\n");
        assert_eq!(off.map(|mut keys| { keys.sort(); keys }), Some(vec!["shadow_alpha_tinted_shadows", "shadow_soft_shadows"]));
        assert!(text.contains("shadow_soft_shadows = default") && text.contains("shadow_alpha_tinted_shadows = off"), "{text}");
        assert_eq!(start("vignette = on\n").0, None);
        // Ray tracing, with a Radeon that was lost while it was on: off, and off it stays, with nothing more to say.
        std::fs::write(&path, "ray_tracing = hardware\nvignette = on\n").unwrap();
        let start = || {
            std::fs::write(loss(&path), "ray_tracing").unwrap();
            let mut opts = options(&path, &file::File::parse(&std::fs::read_to_string(&path).unwrap()));
            let off = without_what_lost_the_card(&path, &mut opts).map(|(keys, _)| keys);
            (off, opts.iter().find(|o| o.def.key == "ray_tracing").unwrap().value())
        };
        assert_eq!(start(), (Some(vec!["ray_tracing"]), Some(0.0)));
        assert_eq!(start(), (None, Some(0.0)));
        // Held by the environment it stays on: nothing is said, and the player's file stays as it is.
        std::fs::write(&path, "ray_tracing = hardware\n").unwrap();
        std::fs::write(loss(&path), "ray_tracing").unwrap();
        let mut opts = options(&path, &file::File::parse("ray_tracing = hardware\n"));
        opts.iter_mut().find(|o| o.def.key == "ray_tracing").unwrap().env = Some(1.0);
        assert!(without_what_lost_the_card(&path, &mut opts).is_none());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "ray_tracing = hardware\n");
        std::fs::remove_dir_all(&at).unwrap();
    }

    /// Behind a card lost with "60 fps" on the rays a player chose rest for one start: they are told of as what a loss turned off, and the file keeps them.
    #[test]
    fn rays_rest_for_one_start_and_the_file_keeps_them() {
        let at = std::env::temp_dir().join(format!("xiaohu-native-rays-rest-{}", std::process::id()));
        std::fs::create_dir_all(&at).unwrap();
        let path = at.join("settings.ini");
        let text = "ray_tracing = hardware\nvignette = on\n";
        let rays = |opts: &[Opt]| opts.iter().find(|o| o.def.key == RAYS).unwrap().value();
        let read = |text: &str| {
            let mut opts = options(&path, &file::File::parse(text));
            // (Whatever this PC's environment says.)
            opts.iter_mut().find(|o| o.def.key == RAYS).unwrap().env = None;
            opts
        };
        std::fs::write(&path, text).unwrap();
        let mut opts = read(text);
        assert_eq!(rays(&opts), Some(1.0));
        assert_eq!(with_rays_at_rest(&mut opts, None), Some((vec![RAYS], RESTING.to_owned())));
        assert_eq!((rays(&opts), std::fs::read_to_string(&path).unwrap()), (Some(0.0), text.to_owned()));
        // The start after it has them.
        assert_eq!(rays(&read(&std::fs::read_to_string(&path).unwrap())), Some(1.0));
        // Off already, by the player or because the loss itself turned them off: nothing more is said.
        let mut opts = read("ray_tracing = off\n");
        assert_eq!(with_rays_at_rest(&mut opts, None), None);
        std::fs::write(loss(&path), RAYS).unwrap();
        let mut opts = read(text);
        let off = after_a_loss(&path, &mut opts, false);
        assert!(off.is_some() && with_rays_at_rest(&mut opts, off.clone()) == off);
        // Said outside: it stays.
        let mut opts = read(text);
        opts.iter_mut().find(|o| o.def.key == RAYS).unwrap().env = Some(1.0);
        assert_eq!((with_rays_at_rest(&mut opts, None), rays(&opts)), (None, Some(1.0)));
        // Beside something else that went off both are said, this one in the player's language.
        let (keys, said) = with_rays_at_rest(&mut read(text), Some((vec!["neural_rendering"], "Another line.".into()))).unwrap();
        assert_eq!((keys, in_words(&said)), (vec!["neural_rendering", RAYS], format!("Another line. {}", xiaohu_native_core::i18n::text(RESTING))));
        assert!(xiaohu_native_core::i18n::lookup(RESTING).is_some());
        std::fs::remove_dir_all(&at).unwrap();
    }

    #[test]
    fn a_menu_has_only_what_does_something() {
        let hidden: Vec<_> = SETTINGS.iter().filter(|d| idle(d)).map(|d| d.key).collect();
        let something = ["dark_edges", "reflex", "hdr", "ray_reconstruction", "neural_rendering", "neural_rendering_scale", "frame_generation", "frame_generator", "sync_interval", "scaling_mode", "pace"];
        assert!(something.iter().all(|key| !hidden.contains(key)), "{hidden:?}");
        assert!(choose("no such thing", None).is_err());
        assert!(in_vain(Target::HudPlacement, (2560, 1440)) && !in_vain(Target::HudPlacement, (3440, 1440)));
        assert!(in_vain(Target::HudScale, (3840, 2160)) != engine::budget::has_room_apart() && !in_vain(Target::HudScale, (2560, 1440)));
    }

    #[test]
    fn custom_hud_options_are_detected() {
        let clean = |text| {
            let mut all = opts(text);
            all.iter_mut().for_each(|o| o.classic = None);
            all
        };
        assert!(!has_custom_hud(&clean("")));
        assert!(!has_custom_hud(&clean("hud_scale = default\nhud_placement = default\n")));
        assert!(!has_custom_hud(&clean("hud_scale = 100%\nhud_placement = centered\n")));
        assert!(has_custom_hud(&clean("hud_scale = 75%\n")));
        assert!(has_custom_hud(&clean("hud_scale = 125%\n")));
        assert!(has_custom_hud(&clean("hud_placement = screen edges\n")));
        let mut from_env = clean("");
        from_env.iter_mut().find(|o| o.def.target == Target::HudScale).unwrap().env = Some(0.8);
        assert!(has_custom_hud(&from_env));
        let mut from_classic = clean("");
        from_classic.iter_mut().find(|o| o.def.target == Target::HudPlacement).unwrap().classic = Some(1.0);
        assert!(has_custom_hud(&from_classic));
    }

    #[test]
    fn world_lod_restores_saved_draw_distance_and_tracks_live_edits() {
        let mut raw = vec![0u128; BLOCK_SIZE.div_ceil(16)];
        let block = Block(raw.as_mut_ptr().cast());
        let lod_target = setting("object_detail_distance").target;
        // SAFETY: `raw` is a full-sized aligned settings block.
        unsafe { block.takes(lod_target, 1.0) };

        // 1. Default draw_distance leaves world_lod untouched.
        let mut s_def = State { path: PathBuf::new(), unread: None, turned_off: None, opts: opts("draw_distance = default\n"), output: None, changed: Vec::new(), applied_lod: None };
        // SAFETY: as above.
        unsafe { applying(&mut s_def, block) };
        let mut world = 1.0f32;
        assert_eq!(restore_world_lod(&s_def, &mut world), None);
        assert_eq!(world, 1.0);

        // 2. Saved draw_distance = 60% restores world_lod when reset to 1.0 by world LOD init.
        // SAFETY: as above.
        unsafe { block.takes(lod_target, 1.0) };
        let mut s = State { path: PathBuf::new(), unread: None, turned_off: None, opts: opts("draw_distance = 60%\n"), output: None, changed: Vec::new(), applied_lod: None };
        // SAFETY: as above.
        unsafe { applying(&mut s, block) };
        assert_eq!(s.applied_lod, Some(0.6));
        world = 1.0;
        assert_eq!(restore_world_lod(&s, &mut world), Some(0.6));
        assert_eq!(world, 0.6);
        // Second call when already restored (not 1.0) is a no-op.
        assert_eq!(restore_world_lod(&s, &mut world), None);

        // 3. Sequence: live F1 edit to 80% updates applied_lod; releasing to default stops overriding.
        let pick_80 = choice(setting("draw_distance"), "80%").unwrap();
        opt(&mut s.opts, "draw_distance").pick = pick_80;
        s.changed.push("draw_distance");
        // SAFETY: as above.
        unsafe { changing(&mut s, block) };
        assert_eq!(s.applied_lod, Some(0.8));
        world = 1.0;
        assert_eq!(restore_world_lod(&s, &mut world), Some(0.8));
        assert_eq!(world, 0.8);

        opt(&mut s.opts, "draw_distance").pick = None;
        s.changed.push("draw_distance");
        // SAFETY: as above.
        unsafe { changing(&mut s, block) };
        world = 1.0;
        assert_eq!(restore_world_lod(&s, &mut world), None);
        assert_eq!(world, 1.0);
    }

    #[test]
    fn lens_flare_setting_is_at_the_proved_offset_and_held_only_where_nobody_chose() {
        assert_eq!(
            setting(flare_floor::KEY).target,
            Target::Field { at: 0x568, kind: Kind::I32 }
        );
        if std::env::var_os("XIAOHU_NATIVE_FLARE_FLOOR").is_none() {
            let mut raw = vec![0u128; BLOCK_SIZE.div_ceil(16)];
            let block = Block(raw.as_mut_ptr().cast());
            let flares = setting(flare_floor::KEY).target;
            let res = setting("resolution").target;
            // SAFETY: `raw` is a full-sized aligned settings block.
            unsafe {
                block.takes(res, size(3840, 2160));
                block.takes(flares, 2.0);
            }
            for (chosen, held) in [("", 3.0), ("lens_flares_screen_res_div_exponent = 2\n", 2.0), ("lens_flares_screen_res_div_exponent = 0\n", 0.0)] {
                let mut s = State { path: PathBuf::new(), unread: None, turned_off: None, opts: opts(&format!("resolution = 3840x2160\n{chosen}")), output: None, changed: Vec::new(), applied_lod: None };
                // SAFETY: as above.
                unsafe {
                    block.takes(flares, 2.0);
                    applying(&mut s, block);
                    assert_eq!(block.has(flares), Some(held), "{chosen}");
                    assert!(!otherwise(&s, block).contains(flare_floor::KEY));
                }
            }
        }
    }

    #[test]
    fn optimised_profile_caps_selected_fields_and_holds_world_lod_when_enabled() {
        let mut raw = vec![0u128; BLOCK_SIZE.div_ceil(16)];
        let block = Block(raw.as_mut_ptr().cast());
        let seed = |b: Block| unsafe {
            b.takes(setting("resolution").target, size(2560, 1440));
            for (k, v) in [
                ("object_detail_distance", 1.0), ("small_cull_threshold", 0.0), ("tree_quality", 1.0),
                ("imposter_quality", 1.0), ("vehicle_hd_count", 4.0), ("volumetrics_lighting_quality", 2.0),
                ("volumetrics_raymarch_quality", 2.0), ("bvh_quality", 2.0), ("global_illumination_quality", 1.0),
                ("directional_shadow_quality", 2.0),
            ] {
                b.takes(setting(k).target, v);
            }
        };
        let get = |b: Block, k: &str| unsafe { b.has(setting(k).target) };
        seed(block);
        let mut s_off = State { path: PathBuf::new(), unread: None, turned_off: None, opts: opts(""), output: None, changed: Vec::new(), applied_lod: None };
        // SAFETY: `raw` is a full-sized aligned settings block.
        unsafe { applying_with(&mut s_off, block, false) };
        assert_eq!((get(block, "object_detail_distance"), get(block, "vehicle_hd_count"), get(block, "bvh_quality")), (Some(1.0), Some(4.0), Some(2.0)));

        seed(block);
        let mut s_on = State { path: PathBuf::new(), unread: None, turned_off: None, opts: opts("tree_quality = high\n"), output: None, changed: Vec::new(), applied_lod: None };
        // SAFETY: as above.
        unsafe {
            applying_with(&mut s_on, block, true);
            assert_eq!(get(block, "object_detail_distance"), Some(0.75));
            assert_eq!(get(block, "small_cull_threshold"), Some(0.625));
            assert_eq!(get(block, "tree_quality"), Some(2.0));
            assert_eq!(get(block, "imposter_quality"), Some(0.0));
            assert_eq!(get(block, "vehicle_hd_count"), Some(1.0));
            assert_eq!(get(block, "volumetrics_lighting_quality"), Some(0.0));
            assert_eq!(get(block, "volumetrics_raymarch_quality"), Some(0.0));
            assert_eq!(get(block, "bvh_quality"), Some(0.0));
            assert_eq!(get(block, "global_illumination_quality"), Some(1.0));
            assert_eq!(get(block, "directional_shadow_quality"), Some(2.0));
            assert_eq!(otherwise_with(&s_on, block, true), "");
        }
        let mut world = 1.0f32;
        assert_eq!(restore_world_lod_with(&s_on, &mut world, true), Some(0.75));
        assert_eq!(world, 0.75);

        // Explicit `= own` opt-outs and direct `object_detail_distance` always win over the optimised profile.
        seed(block);
        let mut s_own = State {
            path: PathBuf::new(),
            unread: None,
            turned_off: None,
            opts: opts("draw_distance = own\nbvh_quality = own\ntree_quality = own\ncar_detail_distance = own\n"),
            output: None,
            changed: Vec::new(),
            applied_lod: None,
        };
        // SAFETY: as above.
        unsafe {
            applying_with(&mut s_own, block, true);
            assert_eq!(get(block, "object_detail_distance"), Some(1.0));
            assert_eq!(get(block, "small_cull_threshold"), Some(0.0));
            assert_eq!(get(block, "bvh_quality"), Some(2.0));
            assert_eq!(get(block, "tree_quality"), Some(1.0));
            assert_eq!(get(block, "vehicle_hd_count"), Some(1.0));
            assert_eq!(otherwise_with(&s_own, block, true), "");
        }
        let mut world = 1.0f32;
        assert_eq!(restore_world_lod_with(&s_own, &mut world, true), None);

        // Choosing `object_detail_distance` directly does not silently inject optimised `small_cull_threshold`.
        seed(block);
        let mut s_detail = State {
            path: PathBuf::new(),
            unread: None,
            turned_off: None,
            opts: opts("object_detail_distance = 1\n"),
            output: None,
            changed: Vec::new(),
            applied_lod: None,
        };
        // SAFETY: as above.
        unsafe {
            applying_with(&mut s_detail, block, true);
            assert_eq!(get(block, "object_detail_distance"), Some(1.0));
            assert_eq!(get(block, "small_cull_threshold"), Some(0.0));
            assert_eq!(otherwise_with(&s_detail, block, true), "");
        }
    }

    #[test]
    fn crisp_shadows_sets_soft_shadows_low_without_overriding_player_choice() {
        let mut raw = [0u8; 0x800];
        let block = Block(raw.as_mut_ptr());
        let get = |block: Block, key: &str| {
            let def = SETTINGS.iter().find(|s| s.key == key).unwrap();
            // SAFETY: within `raw`.
            unsafe { block.has(def.target) }
        };
        let seed = |block: Block| {
            let def = SETTINGS.iter().find(|s| s.key == "shadow_soft_shadows").unwrap();
            // SAFETY: within `raw`; High = 2.0.
            unsafe { block.takes(def.target, 2.0) };
        };

        // Off: shadow_soft_shadows stays at High (2.0).
        seed(block);
        let mut s_off = State { path: PathBuf::new(), unread: None, turned_off: None, opts: opts(""), output: None, changed: Vec::new(), applied_lod: None };
        // SAFETY: as above.
        unsafe {
            applying_with_crisp(&mut s_off, block, false, false);
            assert_eq!(get(block, "shadow_soft_shadows"), Some(2.0));
            assert_eq!(otherwise_with_crisp(&s_off, block, false, false), "");
        }

        // On with no player choice: sets shadow_soft_shadows to Low (0.0).
        seed(block);
        let mut s_on = State { path: PathBuf::new(), unread: None, turned_off: None, opts: opts(""), output: None, changed: Vec::new(), applied_lod: None };
        // SAFETY: as above.
        unsafe {
            applying_with_crisp(&mut s_on, block, false, true);
            assert_eq!(get(block, "shadow_soft_shadows"), Some(0.0));
            assert_eq!(otherwise_with_crisp(&s_on, block, false, true), "");
        }

        // On with explicit player choice (medium = 1.0): player choice wins.
        seed(block);
        let mut s_manual = State { path: PathBuf::new(), unread: None, turned_off: None, opts: opts("shadow_soft_shadows = medium\n"), output: None, changed: Vec::new(), applied_lod: None };
        // SAFETY: as above.
        unsafe {
            applying_with_crisp(&mut s_manual, block, false, true);
            assert_eq!(get(block, "shadow_soft_shadows"), Some(1.0));
            assert_eq!(otherwise_with_crisp(&s_manual, block, false, true), "");
        }

        // On with explicit `= own`: title's High (2.0) stays.
        seed(block);
        let mut s_own = State { path: PathBuf::new(), unread: None, turned_off: None, opts: opts("shadow_soft_shadows = own\n"), output: None, changed: Vec::new(), applied_lod: None };
        // SAFETY: as above.
        unsafe {
            applying_with_crisp(&mut s_own, block, false, true);
            assert_eq!(get(block, "shadow_soft_shadows"), Some(2.0));
            assert_eq!(otherwise_with_crisp(&s_own, block, false, true), "");
        }
    }

    #[test]
    fn first_start_ignores_old_classic_rr_fg_but_respects_launcher_native_choices_and_prior_saves() {
        let mut all = opts("");
        (opt(&mut all, "ray_reconstruction").classic, opt(&mut all, "ray_reconstruction").by_mode) = (Some(1.0), false);
        (opt(&mut all, "frame_generation").classic, opt(&mut all, "frame_generation").by_mode) = (Some(1.0), false);
        let written = first_start_without_classic_rr_fg(&mut all, false, false);
        assert_eq!(written, vec![("ray_reconstruction", "picture"), ("frame_generation", "picture")]);
        assert_eq!(opt(&mut all, "ray_reconstruction").value(), Some(0.0));
        assert_eq!(opt(&mut all, "frame_generation").value(), Some(0.0));

        // Written into a newly created settings.ini, later starts keep both off even while Classic still has them on.
        let mut ini = file::File::parse(&file::default_text());
        for (key, section) in &written {
            ini.set(key, "off", section);
        }
        let mut later = opts(&ini.text());
        (opt(&mut later, "ray_reconstruction").classic, opt(&mut later, "ray_reconstruction").by_mode) = (Some(1.0), false);
        (opt(&mut later, "frame_generation").classic, opt(&mut later, "frame_generation").by_mode) = (Some(1.0), false);
        assert_eq!(opt(&mut later, "ray_reconstruction").value(), Some(0.0));
        assert_eq!(opt(&mut later, "frame_generation").value(), Some(0.0));

        // A choice made in the launcher while Native was selected (XIAOHU_NATIVE_CHOSEN) is respected on first start.
        assert_eq!(chosen_for_native(None), (false, false));
        assert_eq!(chosen_for_native(Some("frame_generation")), (false, true));
        assert_eq!(chosen_for_native(Some("ray_reconstruction, frame_generation")), (true, true));
        let mut keep_fg_only = opts("");
        (opt(&mut keep_fg_only, "ray_reconstruction").classic, opt(&mut keep_fg_only, "ray_reconstruction").by_mode) = (Some(1.0), false);
        (opt(&mut keep_fg_only, "frame_generation").classic, opt(&mut keep_fg_only, "frame_generation").by_mode) = (Some(1.0), false);
        assert_eq!(first_start_without_classic_rr_fg(&mut keep_fg_only, false, true), vec![("ray_reconstruction", "picture")]);
        assert_eq!((opt(&mut keep_fg_only, "ray_reconstruction").value(), opt(&mut keep_fg_only, "frame_generation").value()), (Some(0.0), Some(1.0)));

        // Explicit Native choices (file or env) and launcher Play-mode defaults (`by_mode`) stay untouched.
        let mut native_pick = opts("ray_reconstruction = on\nframe_generation = 2x\n");
        (opt(&mut native_pick, "ray_reconstruction").classic, opt(&mut native_pick, "ray_reconstruction").by_mode) = (Some(1.0), false);
        (opt(&mut native_pick, "frame_generation").classic, opt(&mut native_pick, "frame_generation").by_mode) = (Some(1.0), false);
        assert!(first_start_without_classic_rr_fg(&mut native_pick, false, false).is_empty());
        assert_eq!((opt(&mut native_pick, "ray_reconstruction").value(), opt(&mut native_pick, "frame_generation").value()), (Some(1.0), Some(1.0)));

        let mut by_env = opts("");
        opt(&mut by_env, "ray_reconstruction").env = Some(1.0);
        opt(&mut by_env, "ray_reconstruction").classic = Some(1.0);
        (opt(&mut by_env, "frame_generation").classic, opt(&mut by_env, "frame_generation").by_mode) = (Some(1.0), true);
        assert!(first_start_without_classic_rr_fg(&mut by_env, false, false).is_empty());
        assert_eq!((opt(&mut by_env, "ray_reconstruction").value(), opt(&mut by_env, "frame_generation").value()), (Some(1.0), Some(1.0)));

        // Missing settings.ini: untouched launcher-seeded saves still count as first start,
        // while saves written/updated by Native itself or post-start markers mark a returning player.
        let dir = std::env::temp_dir().join(format!("xiaohu-first-start-12b-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let slot_dir = dir.join("saves").join("00000001").join("scid");
        std::fs::create_dir_all(&slot_dir).unwrap();
        let path = dir.join("settings.ini");
        assert!(is_first_native_start(&path), "empty saves folder is a first start");

        let slot1 = slot_dir.join("slot1");
        let seed = dir.join("seeded-from.txt");
        let sum = "a".repeat(64);
        let past = std::time::SystemTime::now() - Duration::from_secs(30);
        std::fs::write(&slot1, b"classic-save").unwrap();
        std::fs::write(&seed, format!("# seeded\n{sum}  saves\\00000001\\scid\\slot1\n")).unwrap();
        std::fs::OpenOptions::new().write(true).open(&slot1).unwrap().set_modified(past).unwrap();
        std::fs::OpenOptions::new().write(true).open(&seed).unwrap().set_modified(past).unwrap();
        assert!(is_first_native_start(&path), "untouched Classic save copy still counts as first start");

        std::fs::write(&slot1, b"native-updated-save").unwrap();
        assert!(!is_first_native_start(&path), "seeded save overwritten by Native marks a returning player even without settings.ini");

        std::fs::OpenOptions::new().write(true).open(&slot1).unwrap().set_modified(past).unwrap();
        let slot2 = slot_dir.join("slot2");
        std::fs::write(&slot2, b"native-new-slot").unwrap();
        std::fs::OpenOptions::new().write(true).open(&slot2).unwrap().set_modified(past).unwrap();
        assert!(!is_first_native_start(&path), "new save not listed in seeded-from.txt marks a returning player");

        std::fs::remove_file(&slot2).unwrap();
        std::fs::remove_file(&seed).unwrap();
        assert!(!is_first_native_start(&path), "unseeded save in Native folder marks a returning player");

        std::fs::remove_dir_all(dir.join("saves")).unwrap();
        let menu = dir.join("menu_style.ini");
        for (text, first) in [("mods = 1\n", true), ("vise = 0\r\nmods = 1\r\n", true), ("mods = 1\nlanguage = de\n", false), ("", false)] {
            std::fs::write(&menu, text).unwrap();
            assert_eq!(is_first_native_start(&path), first, "the launcher's switches of mods alone are no sign of a player: {text:?}");
        }
        std::fs::remove_file(&menu).unwrap();
        for marker in ["menu_style.ini", "profiles.txt", "benchmark.txt"] {
            let m = dir.join(marker);
            std::fs::write(&m, "x").unwrap();
            assert!(!is_first_native_start(&path), "{marker} marks a returning player");
            std::fs::remove_file(&m).unwrap();
        }
        std::fs::create_dir_all(dir.join("GraphicsProfiles")).unwrap();
        assert!(!is_first_native_start(&path), "GraphicsProfiles folder marks a returning player");
        std::fs::remove_dir_all(dir.join("GraphicsProfiles")).unwrap();
        std::fs::write(&path, file::default_text()).unwrap();
        assert!(!is_first_native_start(&path), "existing settings.ini marks a returning player");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn depth_of_field_reads_its_three_values() {
        let def = SETTINGS.iter().find(|s| s.key == "depth_of_field").unwrap();
        assert_eq!(meant(def, "off"), Some(0.0));
        assert_eq!(meant(def, "0"), Some(0.0));
        assert_eq!(meant(def, "cutscenes"), Some(2.0));
        assert_eq!(meant(def, "2"), Some(2.0));
        assert_eq!(meant(def, "on"), Some(1.0));
        assert_eq!(meant(def, "1"), Some(1.0));
        assert_eq!(meant(def, "bogus"), None);
    }

    #[test]
    fn draw_player_chosen_detects_explicit_draw_distance_and_own() {
        assert!(!draw_player_chosen(&opts("")));
        assert!(!draw_player_chosen(&opts("draw_distance = default\n")));
        assert!(draw_player_chosen(&opts("draw_distance = 100%\n")));
        assert!(draw_player_chosen(&opts("draw_distance = 60%\n")));
        assert!(draw_player_chosen(&opts("draw_distance = own\n")));
    }
}
