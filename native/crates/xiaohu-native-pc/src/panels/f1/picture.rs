//! Xiaohu Native's F1 Picture and Screen effects rows that the base's menu did not
//! have (the rows themselves are `super::extra::STARTS` entries, placed by
//! `super::look::LAYOUT`): the PRESETS row, the rows that act at once
//! (SHARPENER, TEXTURE LOD BIAS), the names of the PC's cards for the GPU row,
//! and the rows whose feature this build does not have, shown dimmed.
//!
//! PRESETS (Xiaohu Native's `PRESETS`, `host/menu.rs`): a preset sets the rows it
//! names at once. Left and right show a preset, Enter applies it (as in
//! Xiaohu Native: a preset never changes the picture rows unseen); a row changed
//! by hand afterwards makes it CUSTOM again. Xiaohu Native's preset rows map onto
//! the base's own: the console, the resolution (Series X 2560x1440 or
//! 3840x2160, Series S 1920x1080), DLSS's mode as the upscaler's mode
//! (DLAA as native), and texture quality as the base's texture detail. Its
//! ray tracing and light rows are the rows other parts of the menu have for
//! the same switches (`XIAOHU_NATIVE_MENU_RT`, `XIAOHU_NATIVE_AMBIENT`,
//! `XIAOHU_NATIVE_AMBIENT_SPECULAR`, `XIAOHU_NATIVE_AMBIENT_AIR`), each set where there is
//! one with that value; repainted textures is not in this build (below).

use std::sync::Mutex;

use super::State;
use super::base::rig;
use super::extra::{self, STARTS};
use super::menu;

/// The PRESETS row's key, a `STARTS` entry.
pub(super) const PRESET: &str = "picture_preset";

/// The presets in the row's order (after CUSTOM), from the most frames to
/// the best picture, as Xiaohu Native's `PRESETS`: console, Series X resolution,
/// Series S scene height, DLSS mode, ray tracing, light estimate,
/// reflection estimate, fog cap, repainted textures, texture quality.
#[rustfmt::skip]
const PRESETS: &[(&str, Preset)] = &[
    ("ultra", Preset { series_s: true, x_res: "1080to1440", s_res: "540", dlss: "performance", rt: "off", ambient: "", specular: "", air: "", painted: "", textures: "low" }),
    ("low", Preset { series_s: true, x_res: "1080to1440", s_res: "626", dlss: "balanced", rt: "off", ambient: "0.8", specular: "1", air: "1", painted: "", textures: "half" }),
    ("medium", Preset { series_s: true, x_res: "1080to1440", s_res: "720", dlss: "quality", rt: "off", ambient: "0.8", specular: "1", air: "1", painted: "", textures: "half" }),
    ("high", Preset { series_s: false, x_res: "1080to1440", s_res: "720", dlss: "quality", rt: "off", ambient: "0.8", specular: "1", air: "1", painted: "", textures: "medium" }),
    ("veryhigh", Preset { series_s: false, x_res: "1440", s_res: "720", dlss: "dlaa", rt: "hardware", ambient: "0.8", specular: "1", air: "1", painted: "", textures: "" }),
    ("max", Preset { series_s: false, x_res: "4k", s_res: "720", dlss: "dlaa", rt: "hardware", ambient: "0.8", specular: "1", air: "1", painted: "4", textures: "" }),
    // (Its resolution and DLSS mode go by the card and the screen: `like_a_pro`.)
    (PRO, Preset { series_s: false, x_res: "1440", s_res: "720", dlss: "quality", rt: "hardware", ambient: "0.8", specular: "1", air: "1", painted: "", textures: "medium" }),
    // (`Max`'s picture, plus sharper textures, crisp shadows, 16x filtering and finer rays from 10 GB on: `photo_by_memory`.)
    (PHOTO, Preset { series_s: false, x_res: "4k", s_res: "720", dlss: "dlaa", rt: "hardware", ambient: "0.8", specular: "1", air: "1", painted: "", textures: "" }),
];

/// Off by itself (`settings::Opt::unblurred`), and by every preset, as depth of field is.
const MOTION_BLUR: &str = "motion_blur";

/// The preset that aims at the picture of a PS5 Pro: Series X with rays, and as many pixels of the world as that console draws (2560x1440, enlarged to 4K)
/// where the card has the time and the memory for them, fewer where it has not. That console's ray-traced shadows of the sun are left out: the rows for
/// them are the first that go back after a lost card (`render::crash`). The frame rate, generated pictures and Ray Reconstruction stay as they are.
const PRO: &str = "pro";

/// The best picture of the row: `Max`'s picture and, from 10 GB on, 16x filtering, sharper textures, crisp shadows and (where rays stay on) finer ray-traced
/// light, with ultra ray-tracing structures from 20 GB on ([`photo_by_memory`]). Cards under 10 GB get no more than `Max`. Leaves untested engine rows not
/// set by another preset, beta rows, sharpening, LOD bias and ray-traced local/sun shadows untouched.
const PHOTO: &str = "photo";

/// What [`PRO`] raises above Series X's own, where rays are on: that console has its light at medium and its reflections at low. (Not at ultra: nobody has
/// measured that, and light at ultra is said to turn fog outside white.)
const FINER: [(&str, &str); 2] = [("global_illumination_quality", "high"), ("reflection_quality", "high")];
/// The structures for rays, which Series X has at high: 700 MiB of the card's in place of 500, so only where the card has room and time.
const STRUCTURES: (&str, &str) = ("bvh_quality", "ultra");
/// At high by themselves on Series X. They go back to that if they were lowered, and are not named as raised: after a lost card the next start would put the
/// blame on them (`render::crash`).
const SHADOWS: [&str; 3] = ["directional_shadow_quality", "local_shadow_quality", "shadow_soft_shadows"];
/// Live texture streaming at screen resolution while upscaling and without the high-speed holdback (`engine::finer`): turned on from 10 GB on by `Max`,
/// [`PRO`] and [`PHOTO`], and taken back on leaving them.
const SHARPER_TEXTURES: (&str, &str) = ("sharper_textures", "on");

/// The rows of light for [`PRO`], behind all that takes rays away. `most`: as for [`like_a_pro`].
fn finer_than_series_x(sets: &mut Vec<Set>, most: f64) {
    let rays = sets.contains(&Set::Start("XIAOHU_NATIVE_MENU_RT", "hardware"));
    sets.extend(SHADOWS.map(|key| Set::Opt(key, "default")));
    if rays {
        sets.extend(FINER.map(|(key, text)| Set::Opt(key, text)));
    }
    if rays && rig::is_near_a_pro(most) {
        sets.push(Set::Opt(STRUCTURES.0, STRUCTURES.1));
    }
}

fn card_memory() -> u64 {
    let memory = crate::render::card_memory();
    if memory > 0 { memory } else { crate::render::card_memory_to_be() }
}

fn at_least_memory(memory: u64, cut: u64) -> bool {
    memory == 0 || memory >= cut
}

/// What `Max` and [`PRO`] add on top of their picture from 10 GB on (`memory` 0: not known, which counts as the largest): `sharper_textures = on`.
/// Cards under 10 GB stay without it so VRAM stays safe; sharpening, sharpener, LOD bias and 16x filtering stay with the player (or [`PHOTO`]).
fn sharper_by_memory(sets: &mut Vec<Set>, memory: u64) {
    if at_least_memory(memory, CARD_10_GB) {
        sets.push(Set::Opt(SHARPER_TEXTURES.0, SHARPER_TEXTURES.1));
    }
}

/// What [`PHOTO`] adds on top of `Max`, by the card's memory (`memory` 0: not known, which counts as the largest):
/// - under 10 GB: nothing beyond `Max`;
/// - from 10 GB: 16x filtering, sharper textures and "Crisp shadows";
/// - where rays are on (the row kept them: `too_small_for_rays` and a Radeon take them away before this): light and reflections at high (`FINER`),
///   and the structures at ultra (`STRUCTURES`) from 20 GB on.
/// Untested engine rows not set by another preset, beta rows, sharpening, LOD bias and ray-traced local/sun shadows stay as the player has them.
fn photo_by_memory(sets: &mut Vec<Set>, memory: u64) {
    if !at_least_memory(memory, CARD_10_GB) {
        return;
    }
    sets.extend([
        Set::Start("XIAOHU_NATIVE_ANISO", "16"),
        Set::Opt(SHARPER_TEXTURES.0, SHARPER_TEXTURES.1),
        Set::Start("XIAOHU_NATIVE_CRISP_SHADOWS", "1"),
    ]);
    if sets.contains(&Set::Start("XIAOHU_NATIVE_MENU_RT", "hardware")) {
        sets.extend(FINER.map(|(key, text)| Set::Opt(key, text)));
        if at_least_memory(memory, CARD_20_GB) {
            sets.push(Set::Opt(STRUCTURES.0, STRUCTURES.1));
        }
    }
}

/// The picture's size and how much of it is drawn, for [`PRO`]. `most`: `rig::pixels_like_a_pro`.
fn like_a_pro(sets: &mut [Set], screen: Option<(u32, u32)>, small_card: bool, most: f64) {
    const STEPS: [(&str, f64); 5] = [("native", 1.0), ("ultra quality", 0.77), ("quality", 2.0 / 3.0), ("balanced", 0.58), ("performance", 0.5)];
    let four_k = rig::is_near_a_pro(most) && screen.is_some_and(|(_, h)| h >= 2160);
    let base = if four_k { "3840x2160" } else { "2560x1440" };
    let size = screen.map_or(base, |screen| crate::settings::filling(base, screen, small_card));
    let pixels = size.split_once('x').and_then(|(w, h)| Some(w.parse::<f64>().ok()? * h.parse::<f64>().ok()?)).unwrap_or(f64::MAX);
    let mode = STEPS.into_iter().find(|(_, part)| pixels * part * part <= most).map_or("performance", |(mode, _)| mode);
    for set in sets {
        match *set {
            Set::Opt("resolution", _) => *set = Set::Opt("resolution", size),
            Set::Opt("upscaler_mode", _) => *set = Set::Opt("upscaler_mode", mode),
            _ => {}
        }
    }
}

/// Cards below 16 GB (15 GiB accounts for Windows reporting slightly under 16 GB) use DLSS Quality
/// instead of native/DLAA on future clicks of "Very high" and "Max", and step "Max" down from 4K
/// to 2560x1440 (preserving the screen's aspect) so 12 GB cards stay inside VRAM.
const CARD_16_GB: u64 = 15 << 30;

/// Below this no preset turns rays on, as they are not on by themselves there either (`settings::classic::rays`): a card of 8 GB was full with them, and
/// lost the device. The row for them still does, and one who has them on keeps them.
const RAYS_LEAST: u64 = 11 << 30;

fn too_small_for_rays(memory: u64) -> bool {
    memory > 0 && memory < RAYS_LEAST
}

fn below_16gb(memory: u64) -> bool {
    memory > 0 && memory < CARD_16_GB
}

/// (A card of 20 GB shows a little less.)
const CARD_20_GB: u64 = 19 << 30;

/// (A card of 10 GB shows a little less.) The same cut as `engine::crisp_shadows`' ten-gigabyte floor and `whole_textures_by_memory`'s.
const CARD_10_GB: u64 = 19 << 29;

/// All of 4K's pixels are too many for a card of 16 GB, which gets DLSS Quality for them (an RTX 5080 took 43 ms a frame and needed up to 14.5 of its 15 GB).
/// From 20 GB on, where the memory is not known, and in a smaller picture the preset's own mode stays.
fn four_k_by_memory(sets: &mut [Set], memory: u64) {
    let pixels = |size: &str| size.split_once('x').and_then(|(w, h)| Some(w.parse::<u64>().ok()? * h.parse::<u64>().ok()?));
    let four_k = sets.iter().any(|set| matches!(*set, Set::Opt("resolution", size) if pixels(size) >= Some(3840 * 2160)));
    if !four_k || !(1..CARD_20_GB).contains(&memory) {
        return;
    }
    quality_for_native(sets);
}

fn quality_for_native(sets: &mut [Set]) {
    for set in sets {
        if *set == Set::Opt("upscaler_mode", "native") {
            *set = Set::Opt("upscaler_mode", "quality");
        }
    }
}

/// Series X at 2560x1440 with Quality and whole textures needs 7 GB without rays and 8 with them, so from 10 GB on no preset takes a level away there.
fn whole_textures_by_memory(sets: &mut [Set], memory: u64) {
    if memory < CARD_10_GB || !sets.contains(&Set::Console(false)) {
        return;
    }
    for set in sets {
        if matches!(*set, Set::Opt("texture_detail", _)) {
            *set = Set::Opt("texture_detail", "default");
        }
    }
}

/// Series S at 1280x720 with whole textures needs about 5.5 GB of the 7 a card of 8 GB has [reckoned], so from there on "Low" and "Medium" take no level
/// away. A PC with 16 GB keeps the lighter ones.
fn whole_textures_on_series_s(sets: &mut [Set], memory: u64, little_ram: bool) {
    // (A card of 8 GB shows a little less.)
    const CARD_8_GB: u64 = 15 << 29;
    if memory < CARD_8_GB || little_ram || !sets.contains(&Set::Console(true)) {
        return;
    }
    for set in sets {
        if *set == Set::Opt("texture_detail", "1 level down") {
            *set = Set::Opt("texture_detail", "default");
        }
    }
}

/// One of Xiaohu Native's presets, by its own values.
#[derive(Clone, Copy, Debug)]
struct Preset {
    series_s: bool,
    x_res: &'static str,
    s_res: &'static str,
    dlss: &'static str,
    rt: &'static str,
    ambient: &'static str,
    specular: &'static str,
    air: &'static str,
    #[allow(dead_code)]
    painted: &'static str,
    textures: &'static str,
}

/// What a preset sets in this menu.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Set {
    /// The console of the next start (true: Series S).
    Console(bool),
    /// A title or layer option, by its key, to the choice of this text
    /// (`default`: the option's default).
    Opt(&'static str, &'static str),
    /// The start row whose variable this is, to this value.
    Start(&'static str, &'static str),
}

impl Preset {
    /// `name`: its own one in [`PRESETS`].
    fn sets(&self, name: &str) -> Vec<Set> {
        let (screen, small_card) = crate::settings::screen_and_small();
        let memory = card_memory();
        let mut sets = self.sets_for(screen, small_card, below_16gb(memory));
        let most = (name == PRO).then(|| rig::pixels_like_a_pro(&crate::render::card_name().unwrap_or_default(), memory));
        if let Some(most) = most {
            like_a_pro(&mut sets, screen, small_card, most);
        }
        four_k_by_memory(&mut sets, memory);
        whole_textures_by_memory(&mut sets, memory);
        if super::base::rig::small_picks() {
            whole_textures_on_series_s(&mut sets, memory, crate::system::ram::is_small());
        }
        if crate::render::is_a_radeon() {
            // (An RX 9060 XT of 16 GB took 30 ms a frame with all of 2560x1440 drawn.)
            quality_for_native(&mut sets);
        }
        if crate::render::is_a_radeon() || !crate::render::card_traces() || too_small_for_rays(memory) {
            sets.retain(leaves_rays_alone);
        }
        if let Some(most) = most {
            finer_than_series_x(&mut sets, most);
        }
        if matches!(name, "max" | PRO) {
            sharper_by_memory(&mut sets, memory);
        }
        if name == PHOTO {
            photo_by_memory(&mut sets, memory);
        }
        sets
    }

    fn sets_for(&self, screen: Option<(u32, u32)>, small_card: bool, under_16gb: bool) -> Vec<Set> {
        // "Very high" on a 4K screen: 4K with Balanced draws fewer pixels than 2560x1440 in full, needs less memory and has the screen's own size.
        let fills_4k = !self.series_s && self.x_res == "1440" && !under_16gb && screen.is_some_and(|(w, h)| h >= 2160 && w < 2 * h);
        let base = if self.series_s {
            "1920x1080"
        } else if fills_4k || (self.x_res == "4k" && !under_16gb) {
            "3840x2160"
        } else {
            "2560x1440"
        };
        // Keep the preset's vertical tier in the screen's shape (as first-start filling and
        // hardware auto-detect do); 16:9 screens stay on `base` unchanged.
        let resolution = screen.map_or(base, |screen| crate::settings::filling(base, screen, small_card));
        // Series S: the scene's height is DLSS's mode (Xiaohu Native's `S_MODES`).
        let dlss = if self.series_s {
            match self.s_res {
                "540" => "performance",
                "626" => "balanced",
                "360" => "ultraperformance",
                _ => "quality",
            }
        } else if under_16gb && self.dlss == "dlaa" {
            "quality"
        } else if fills_4k {
            "balanced"
        } else {
            self.dlss
        };
        let mode = match dlss {
            "dlaa" => "native",
            "ultraperformance" => "ultra performance",
            other => other,
        };
        // Xiaohu Native's texture quality as the base's texture detail: half and
        // medium a level down, low two, full and high as they come.
        let detail = match self.textures {
            "low" => "2 levels down",
            "half" | "medium" => "1 level down",
            _ => "default",
        };
        vec![
            Set::Console(self.series_s),
            Set::Opt("resolution", resolution),
            Set::Opt("upscaler_mode", mode),
            Set::Opt("texture_detail", detail),
            Set::Start("XIAOHU_NATIVE_MENU_RT", self.rt),
            Set::Start("XIAOHU_NATIVE_AMBIENT", self.ambient),
            Set::Start("XIAOHU_NATIVE_AMBIENT_SPECULAR", self.specular),
            Set::Start("XIAOHU_NATIVE_AMBIENT_AIR", self.air),
            // (What blurs the picture is off in each of them.)
            Set::Opt(MOTION_BLUR, "off"),
            Set::Start("XIAOHU_NATIVE_NO_DOF", "0"),
        ]
    }
}

/// (Nobody has tried rays on a Radeon yet: no preset turns them on there, only the row for them. One that has them off still says so.)
fn leaves_rays_alone(set: &Set) -> bool {
    !matches!(*set, Set::Start("XIAOHU_NATIVE_MENU_RT", value) if value != "off")
}

/// What a preset leaves out of the picture for more detail.
fn is_of_the_blur(set: &Set) -> bool {
    matches!(*set, Set::Opt(MOTION_BLUR, _) | Set::Start("XIAOHU_NATIVE_NO_DOF", _))
}

/// The start row of variable `var` and the index of `value` among its
/// values, if the menu has that row with that value.
fn start_of(var: &str, value: &str) -> Option<(usize, usize)> {
    let i = STARTS.iter().position(|o| o.first == Some(var))?;
    Some((i, STARTS[i].values.iter().position(|(v, _)| *v == value)?))
}

/// Whether `set` holds now; `None` where it cannot be set here (a value
/// the environment or the command line fixes, or no such row).
fn holds(s: &State, set: &Set) -> Option<bool> {
    match *set {
        Set::Console(series_s) => (!menu::console_fixed()).then(|| menu::series_s(s) == series_s),
        Set::Opt(key, text) => {
            let o = s.opts.iter().position(|o| o.def.key == key)?;
            let opt = &s.opts[o];
            if opt.env.is_some() {
                return None;
            }
            if !opt.ready {
                return None;
            }
            // (Where nobody chose it, it is off: a preset from before still holds.)
            if key == MOTION_BLUR && opt.wanted.is_none() {
                // (But not with `own` in the file, which is the engine's: then it is known what that is.)
                return Some(opt.classic.as_deref().map_or(opt.title.is_none_or(|title| title == 0.0), |of_classic| of_classic == text));
            }
            Some(opt.wanted == super::parse(opt.def, text)?)
        }
        Set::Start(var, value) => {
            let (i, at) = start_of(var, value)?;
            (!extra::fixed(i) && super::base::ready::start(STARTS[i].key)).then(|| extra::current(s, i) == at)
        }
    }
}

fn apply(s: &mut State, set: &Set) {
    if holds(s, set) != Some(false) {
        return;
    }
    match *set {
        Set::Console(_) => menu::switch_console(s),
        Set::Opt(key, text) => {
            if let Some(o) = s.opts.iter().position(|o| o.def.key == key)
                && let Some(pick) = super::parse(s.opts[o].def, text)
            {
                menu::change(s, o, pick);
            }
        }
        Set::Start(var, value) => {
            if let Some((i, at)) = start_of(var, value) {
                extra::set(s, i, at);
            }
        }
    }
}

/// What the preset of this name would set, but for what is fixed (nothing for CUSTOM): for the line that says whether it fits the card.
pub(super) fn preview(s: &State, name: &str) -> super::fits::Preview {
    let mut new = super::fits::Preview::default();
    let Some((_, preset)) = PRESETS.iter().find(|(n, _)| *n == name) else { return new };
    for set in preset.sets(name).into_iter().filter(|set| holds(s, set).is_some()) {
        match set {
            Set::Console(series_s) => new.series_s = Some(series_s),
            Set::Opt(key, text) => new.opts.extend(s.opts.iter().find(|o| o.def.key == key).and_then(|o| super::parse(o.def, text)).map(|pick| (key, pick))),
            Set::Start(var, value) => new.starts.extend(start_of(var, value)),
        }
    }
    new
}

/// The preset shown but not applied yet (left and right on the row), by
/// its index in the row's values.
static PENDING: Mutex<Option<usize>> = Mutex::new(None);

pub(super) fn pending() -> Option<usize> {
    *PENDING.lock().unwrap_or_else(|e| e.into_inner())
}

pub(super) fn set_pending(to: Option<usize>) {
    *PENDING.lock().unwrap_or_else(|e| e.into_inner()) = to;
}

/// The row's value (an index into its values) for start row `i`: for
/// PRESETS the preset shown, else the one applied while all of its rows
/// still hold (else CUSTOM); for any other row its kept value.
pub(super) fn current(s: &State, i: usize) -> usize {
    if STARTS[i].key != PRESET {
        return extra::current(s, i);
    }
    if let Some(p) = pending() {
        return p;
    }
    let kept = extra::current(s, i);
    let Some((name, preset)) = STARTS[i].values.get(kept).and_then(|(v, _)| PRESETS.iter().find(|(n, _)| n == v)) else {
        return 0;
    };
    // (Whoever has the picture blurred by choice has the preset all the same: it did not name that before 4.2.2.)
    if preset.sets(name).iter().filter(|set| !is_of_the_blur(set)).all(|set| holds(s, set) != Some(false)) { kept } else { 0 }
}

/// Whether start row `i` is PRESETS.
pub(super) fn is_preset(i: usize) -> bool {
    STARTS[i].key == PRESET
}

/// Left or right on PRESETS: the preset before or after the one shown,
/// not applied yet. Its note asks for Enter.
pub(super) fn step_preset(s: &mut State, i: usize, back: bool) {
    let n = STARTS[i].values.len();
    let now = current(s, i);
    let to = if back { (now + n - 1) % n } else { (now + 1) % n };
    set_pending(Some(to));
    let ask = match STARTS[i].values[to].0 {
        PRO => "look.start.picture_preset.pro_ask",
        PHOTO => "look.start.picture_preset.photo_ask",
        _ => "look.start.picture_preset.ask",
    };
    s.menu.note = Some(crate::panels::f1::base::core::i18n::text(ask).to_owned());
}

/// Takes back a start row `var` if it still holds `value` (one the player changed since stays).
fn clear_start(s: &mut State, var: &'static str, value: &'static str) {
    if holds(s, &Set::Start(var, value)) != Some(true) {
        return;
    }
    if let Some((row, _)) = start_of(var, value)
        && !extra::clear(s, row)
    {
        if STARTS[row].store == extra::Store::Menu {
            menu::set_value(s, STARTS[row].key, None);
        } else {
            extra::set(s, row, 0);
        }
    }
}

/// Takes back what only [`PHOTO`] raises or turns on, leaving any row the player has changed since.
fn undo_photo(s: &mut State) {
    for (key, text) in [SHARPER_TEXTURES].into_iter().chain(FINER).chain([STRUCTURES]) {
        if holds(s, &Set::Opt(key, text)) == Some(true) {
            apply(s, &Set::Opt(key, "default"));
        }
    }
    for (var, value) in [("XIAOHU_NATIVE_ANISO", "16"), ("XIAOHU_NATIVE_CRISP_SHADOWS", "1")] {
        clear_start(s, var, value);
    }
}

/// Enter on PRESETS: the preset shown is applied (CUSTOM takes back extras of Max, Pro and Photo).
pub(super) fn apply_preset(s: &mut State, i: usize, at: usize) {
    set_pending(None);
    let Some(&(name, _)) = STARTS[i].values.get(at) else { return };
    let was = STARTS[i].values.get(extra::current(s, i)).map_or("", |(v, _)| *v);
    extra::set(s, i, at);
    if was == PRO && name != PRO {
        // (No other preset names these. One the player has changed since stays.)
        for (key, text) in FINER.into_iter().chain([STRUCTURES]) {
            if holds(s, &Set::Opt(key, text)) == Some(true) {
                apply(s, &Set::Opt(key, "default"));
            }
        }
    }
    if matches!(was, "max" | PRO)
        && !matches!(name, "max" | PRO | PHOTO)
        && at_least_memory(card_memory(), CARD_10_GB)
        && holds(s, &Set::Opt(SHARPER_TEXTURES.0, SHARPER_TEXTURES.1)) == Some(true)
    {
        apply(s, &Set::Opt(SHARPER_TEXTURES.0, "default"));
    }
    if was == PHOTO && name != PHOTO {
        undo_photo(s);
    }
    let Some((_, preset)) = PRESETS.iter().find(|(n, _)| *n == name) else {
        s.menu.note = None;
        return;
    };
    for set in preset.sets(name) {
        apply(s, &set);
    }
    tracing::info!("settings       menu: preset {name} applied");
    s.menu.note = Some(crate::panels::f1::base::core::i18n::text("look.start.picture_preset.done").to_owned());
    s.menu.look.ask_stay = stays_on(s);
}

/// Whether Ray Reconstruction or frame generation stays on after a preset is applied (and can be turned off here).
pub(super) fn stays_on(s: &State) -> Option<(bool, bool)> {
    let opt_on = |key: &str| {
        s.opts.iter().find(|o| o.def.key == key).is_some_and(|o| {
            if o.env.is_some() {
                return false;
            }
            let pick = o.wanted.or_else(|| o.def.choices.iter().position(|c| Some(c.text) == o.classic.as_deref()));
            pick.and_then(|i| o.def.choices.get(i)).is_some_and(|c| c.value > 0.0)
        })
    };
    let rays = extra::start("ray_tracing")
        .is_none_or(|rt| extra::STARTS[rt].values.get(extra::shown(s, rt)).is_none_or(|(v, _)| *v != "off"));
    let rr_start = extra::start("ray_reconstruction")
        .is_some_and(|r| !extra::fixed(r) && extra::STARTS[r].values.get(extra::shown(s, r)).is_some_and(|(v, _)| *v == "1"));
    let rr = rays && (rr_start || opt_on("ray_reconstruction"));
    let fg = opt_on("frame_generation");
    (rr || fg).then_some((rr, fg))
}

/// Turns off Ray Reconstruction and/or frame generation after the player clicks to do so (nothing changes without that click).
pub(super) fn turn_off_stay(s: &mut State, rr: bool, fg: bool) {
    if rr {
        if let Some(r) = extra::start("ray_reconstruction")
            && !extra::fixed(r)
            && let Some(off) = extra::STARTS[r].values.iter().position(|(v, _)| *v != "1")
        {
            extra::set(s, r, off);
        }
        apply(s, &Set::Opt("ray_reconstruction", "off"));
    }
    if fg {
        apply(s, &Set::Opt("frame_generation", "off"));
    }
    s.menu.note = Some(crate::panels::f1::base::core::i18n::text("look.start.picture_preset.stay_done").to_owned());
}

/// Space on PRESETS: the preset shown goes back to the one in use.
pub(super) fn reset_preset(s: &mut State) {
    set_pending(None);
    s.menu.note = None;
}

/// Start row `key` was set to `value`: the rows that act at once in Xiaohu Native
/// do so here too.
pub(super) fn after_set(key: &str, value: &str) {
    match key {
        "sharpener" => crate::panels::f1::base::gpu::sharpen::set_sharpener(value),
        "mip_bias" => crate::panels::f1::base::gpu::mip_bias::set(value),
        _ => {}
    }
}

/// Whether start row `key` acts at once (no "at the next start" note).
pub(super) fn live(key: &str) -> bool {
    matches!(key, "sharpener" | "dlss_preset" | "picture_preset")
}

/// The name a start row's value is shown by: for the GPU row's cards, the
/// card's name (`crate::panels::f1::base::gpu::adapter::cards`), else the value's own.
pub(super) fn value_name(key: &str, value: &str, name: &'static str) -> String {
    // (It is on though nobody chose, so the row says that it is.)
    if key == super::base::extra_fps::ROW && super::base::begin::by_itself(key) && value == super::base::begin::value_by_itself(key) {
        let name = crate::panels::f1::base::core::i18n::text(name);
        return crate::panels::f1::base::core::i18n::format("look.extra_fps.default", &[&name]);
    }
    if key == "adapter"
        && let Some(n) = value.strip_prefix('#').and_then(|n| n.parse::<usize>().ok())
    {
        return match crate::panels::f1::base::gpu::adapter::cards().get(n.wrapping_sub(1)) {
            Some(card) => card.clone(),
            None => crate::panels::f1::base::core::i18n::format("look.start.adapter.none", &[&n]),
        };
    }
    if key == "monitor"
        && let Some(n) = value.strip_prefix('#').and_then(|n| n.parse::<usize>().ok())
    {
        use crate::panels::f1::base::core::i18n::format;
        return match crate::system::screens::all().get(n.wrapping_sub(1)) {
            Some(screen) => {
                let [w, h] = screen.size();
                format(if screen.main() { "look.start.monitor.main" } else { "look.start.monitor.there" }, &[&n, &w, &h])
            }
            None => format("look.start.monitor.none", &[&n]),
        };
    }
    extra::name(name).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolution_for(name: &str, screen: Option<(u32, u32)>, small_card: bool, under_16gb: bool) -> &'static str {
        let preset = PRESETS.iter().find(|(n, _)| *n == name).unwrap().1;
        preset
            .sets_for(screen, small_card, under_16gb)
            .into_iter()
            .find_map(|set| match set {
                Set::Opt("resolution", text) => Some(text),
                _ => None,
            })
            .unwrap()
    }

    fn resolution_of(name: &str, screen: Option<(u32, u32)>, small_card: bool) -> &'static str {
        resolution_for(name, screen, small_card, false)
    }

    fn upscaler_and_rt(name: &str, under_16gb: bool) -> (&'static str, &'static str) {
        let preset = PRESETS.iter().find(|(n, _)| *n == name).unwrap().1;
        let sets = preset.sets_for(None, false, under_16gb);
        let mode = sets.iter().find_map(|s| match *s { Set::Opt("upscaler_mode", text) => Some(text), _ => None }).unwrap();
        let rt = sets.iter().find_map(|s| match *s { Set::Start("XIAOHU_NATIVE_MENU_RT", text) => Some(text), _ => None }).unwrap();
        (mode, rt)
    }

    #[test]
    fn very_high_fills_a_4k_screen_and_draws_less_there() {
        let veryhigh = PRESETS.iter().find(|(n, _)| *n == "veryhigh").unwrap().1;
        let mode = |screen, under_16gb| {
            let sets = veryhigh.sets_for(Some(screen), false, under_16gb);
            sets.iter().find_map(|s| match *s { Set::Opt("upscaler_mode", text) => Some(text), _ => None }).unwrap()
        };
        assert_eq!([mode((3840, 2160), false), mode((2560, 1440), false), mode((5120, 2160), false)], ["balanced", "native", "native"]);
        assert_eq!(mode((3840, 2160), true), "quality");
    }

    #[test]
    fn veryhigh_and_max_use_quality_below_16gb_and_honest_ray_tracing() {
        assert!(!below_16gb(0));
        assert!(below_16gb(8 << 30));
        assert!(below_16gb(12_282 << 20));
        assert!(!below_16gb(15_900 << 20));
        assert!(!below_16gb(24 << 30));
        for name in ["veryhigh", "max"] {
            assert_eq!(upscaler_and_rt(name, true), ("quality", "hardware"), "{name} <16 GB");
            assert_eq!(upscaler_and_rt(name, false), ("native", "hardware"), "{name} >=16 GB");
        }
        // On cards below 16 GB, "Max" steps down from 4K to 2560x1440 (preserving screen aspect on 21:9).
        for screen in [None, Some((1920, 1080)), Some((2560, 1440)), Some((3840, 2160))] {
            assert_eq!(resolution_for("max", screen, false, true), "2560x1440", "{screen:?} <16 GB");
            assert_eq!(resolution_for("max", screen, false, false), "3840x2160", "{screen:?} >=16 GB");
        }
        assert_eq!(resolution_for("max", Some((3440, 1440)), false, true), "3440x1440");
        assert_eq!(resolution_for("max", Some((3840, 1600)), false, true), "3440x1440");
        // (A small card has fewer pixels on such a screen, in its shape.)
        assert_eq!(resolution_for("max", Some((3440, 1440)), true, true), "2560x1080");
        assert_eq!(upscaler_and_rt("high", true), ("quality", "off"));
        assert_eq!(upscaler_and_rt("high", false), ("quality", "off"));
    }

    #[test]
    fn max_draws_all_of_4k_only_from_20_gb_on() {
        let of = |name: &str, screen: Option<(u32, u32)>, mib: u64| {
            let mut sets = PRESETS.iter().find(|(n, _)| *n == name).unwrap().1.sets_for(screen, false, below_16gb(mib << 20));
            let all = sets.clone();
            four_k_by_memory(&mut sets, mib << 20);
            // Nothing but the upscaler's mode is another one.
            assert!(all.iter().zip(&sets).all(|(was, now)| was == now || matches!(now, Set::Opt("upscaler_mode", _))), "{name}");
            let row = |key: &str| sets.iter().find_map(|set| match *set { Set::Opt(k, text) if k == key => Some(text), _ => None }).unwrap();
            (row("resolution"), row("upscaler_mode"))
        };
        for (mib, mode) in [(16_303, "quality"), (15_900, "quality"), (20_464, "native"), (24_564, "native"), (32_607, "native"), (0, "native")] {
            assert_eq!(of("max", None, mib), ("3840x2160", mode), "{mib}");
        }
        assert_eq!(of("max", None, 12_282), ("2560x1440", "quality"));
        // A smaller picture keeps the preset's own mode, and so do the other presets.
        assert_eq!(of("max", Some((3440, 1440)), 16_303), ("3440x1440", "native"));
        assert_eq!(of("veryhigh", None, 16_303), ("2560x1440", "native"));
        assert_eq!(of("high", None, 16_303), ("2560x1440", "quality"));
    }

    #[test]
    fn textures_are_whole_from_10_gb_on_and_each_small_preset_draws_more_than_the_last() {
        let row = |name: &str, key: &str, mib: u64| {
            let mut sets = PRESETS.iter().find(|(n, _)| *n == name).unwrap().1.sets_for(None, false, below_16gb(mib << 20));
            whole_textures_by_memory(&mut sets, mib << 20);
            sets.iter().find_map(|set| match *set { Set::Opt(k, text) if k == key => Some(text), _ => None }).unwrap()
        };
        for (mib, detail) in [(0, "1 level down"), (8_188, "1 level down"), (10_053, "default"), (24_564, "default")] {
            assert_eq!(row("high", "texture_detail", mib), detail, "{mib}");
        }
        assert_eq!(row("low", "texture_detail", 24_564), "1 level down");
        assert_eq!(["ultra", "low", "medium"].map(|name| row(name, "upscaler_mode", 24_564)), ["performance", "balanced", "quality"]);
    }

    #[test]
    fn small_presets_keep_whole_textures_on_a_card_of_8_gb() {
        let detail = |name: &str, mib: u64, little_ram: bool| {
            let mut sets = PRESETS.iter().find(|(n, _)| *n == name).unwrap().1.sets_for(None, false, below_16gb(mib << 20));
            whole_textures_on_series_s(&mut sets, mib << 20, little_ram);
            sets.iter().find_map(|set| match *set { Set::Opt("texture_detail", text) => Some(text), _ => None }).unwrap()
        };
        for name in ["low", "medium"] {
            assert_eq!([8_151, 8_176, 12_282].map(|mib| detail(name, mib, false)), ["default"; 3], "{name}");
            assert_eq!([0, 6_144].map(|mib| detail(name, mib, false)), ["1 level down"; 2], "{name}, too small or not known");
            assert_eq!(detail(name, 8_151, true), "1 level down", "{name}, 16 GB of memory");
        }
        // The lightest one stays light, and Series X is not this one's to say.
        assert_eq!(detail("ultra", 8_151, false), "2 levels down");
        assert_eq!(detail("high", 8_151, false), "1 level down");
    }

    #[test]
    fn like_a_ps5_pro_by_the_card_and_the_screen() {
        let of = |card: &str, mib: u64, screen: Option<(u32, u32)>| {
            let memory = mib << 20;
            let mut sets = PRESETS.iter().find(|(n, _)| *n == PRO).unwrap().1.sets_for(screen, false, below_16gb(memory));
            like_a_pro(&mut sets, screen, false, rig::pixels_like_a_pro(card, memory));
            let before = sets.clone();
            four_k_by_memory(&mut sets, memory);
            assert_eq!(before, sets, "{card}: it already goes by the memory");
            let row = |key: &str| sets.iter().find_map(|set| match *set { Set::Opt(k, text) if k == key => Some(text), _ => None }).unwrap();
            (row("resolution"), row("upscaler_mode"))
        };
        let (full, wide, four_k) = (Some((2560, 1440)), Some((3440, 1440)), Some((3840, 2160)));
        // As many pixels as a PS5 Pro: 4K with Quality draws 2560x1440.
        for (card, mib) in [("NVIDIA GeForce RTX 4090", 24_564), ("NVIDIA GeForce RTX 5090", 32_607)] {
            assert_eq!([full, None].map(|screen| of(card, mib, screen)), [("2560x1440", "native"); 2], "{card}");
            assert_eq!([wide, four_k].map(|screen| of(card, mib, screen)), [("3440x1440", "ultra quality"), ("3840x2160", "quality")], "{card}");
        }
        for (card, mib) in [("NVIDIA GeForce RTX 5080", 16_303), ("NVIDIA GeForce RTX 4070 Ti SUPER", 16_376), ("NVIDIA GeForce RTX 3090", 24_576), ("NVIDIA GeForce RTX 5090 Laptop GPU", 24_463), ("AMD Radeon RX 9070 XT", 16_304)] {
            let got = [full, wide, four_k].map(|screen| of(card, mib, screen));
            assert_eq!(got, [("2560x1440", "ultra quality"), ("3440x1440", "quality"), ("3840x2160", "balanced")], "{card}");
        }
        // Too slow, too little memory or not known: 2560x1440 with Quality, as "High" has it.
        for (card, mib) in [("NVIDIA GeForce RTX 5060 Ti", 16_311), ("NVIDIA GeForce RTX 4070", 12_282), ("NVIDIA GeForce RTX 3080", 10_240), ("NVIDIA GeForce RTX 4060", 8_188), ("AMD Radeon RX 9060 XT", 16_304), ("", 0)] {
            assert_eq!([full, four_k].map(|screen| of(card, mib, screen)), [("2560x1440", "quality"); 2], "{card}");
        }
        for key in ["look.start.picture_preset.pro", "look.start.picture_preset.pro_ask"] {
            assert!(crate::panels::f1::base::core::i18n::lookup(key).is_some(), "{key}");
        }
    }

    #[test]
    fn like_a_ps5_pro_raises_light_with_rays_alone_and_the_structures_where_there_is_room() {
        let of = |card: &str, mib: u64, radeon: bool| {
            let memory = mib << 20;
            let mut sets = PRESETS.iter().find(|(n, _)| *n == PRO).unwrap().1.sets_for(None, false, below_16gb(memory));
            if radeon || too_small_for_rays(memory) {
                sets.retain(leaves_rays_alone);
            }
            finer_than_series_x(&mut sets, rig::pixels_like_a_pro(card, memory));
            assert!(SHADOWS.into_iter().all(|key| sets.contains(&Set::Opt(key, "default"))), "{card}");
            let raised = |(key, text)| sets.contains(&Set::Opt(key, text));
            (FINER.into_iter().all(raised), FINER.into_iter().any(raised), raised(STRUCTURES))
        };
        for (card, mib) in [("NVIDIA GeForce RTX 4090", 24_564), ("NVIDIA GeForce RTX 5080", 16_303), ("NVIDIA GeForce RTX 4070 Ti SUPER", 16_376)] {
            assert_eq!(of(card, mib, false), (true, true, true), "{card}");
        }
        for (card, mib) in [("NVIDIA GeForce RTX 4070", 12_282), ("NVIDIA GeForce RTX 5070", 12_227), ("NVIDIA GeForce RTX 5060 Ti", 16_311)] {
            assert_eq!(of(card, mib, false), (true, true, false), "{card}");
        }
        for (card, mib, radeon) in [("NVIDIA GeForce RTX 3080", 10_240, false), ("NVIDIA GeForce RTX 4060", 8_188, false), ("AMD Radeon RX 9070 XT", 16_304, true)] {
            assert_eq!(of(card, mib, radeon), (false, false, false), "{card}");
        }
        // The rows and their steps are there. Shadows by rays, sharpening, the frame rate, generated pictures and Ray Reconstruction are the player's.
        let rows = &super::super::base::settings::SETTINGS;
        for (key, text) in FINER.into_iter().chain([STRUCTURES]) {
            assert!(rows.iter().any(|row| row.key == key && row.choices.iter().any(|c| c.text == text)), "{key} = {text}");
        }
        assert!(SHADOWS.into_iter().all(|key| rows.iter().any(|row| row.key == key)));
        let theirs = ["rt_directional_shadows", "rt_local_shadows", "upscaler_sharpening", "frame_rate", "frame_generation"];
        assert!(!FINER.iter().map(|(key, _)| *key).chain(SHADOWS).any(|key| theirs.contains(&key)));
    }

    #[test]
    fn every_preset_leaves_out_what_blurs_the_picture() {
        for (name, preset) in PRESETS {
            let sets = preset.sets_for(None, false, false);
            assert!(sets.contains(&Set::Opt(MOTION_BLUR, "off")) && sets.contains(&Set::Start("XIAOHU_NATIVE_NO_DOF", "0")), "{name}");
        }
        assert_eq!(PRESETS[0].1.sets_for(None, false, false).iter().filter(|set| is_of_the_blur(set)).count(), 2);
        let (row, at) = start_of("XIAOHU_NATIVE_NO_DOF", "0").unwrap();
        assert_eq!((STARTS[row].key, STARTS[row].values[at].1), ("depth_of_field", "menu.choice.off"));
        let blur = super::super::base::settings::SETTINGS.iter().find(|row| row.key == MOTION_BLUR).unwrap();
        assert!(blur.choices.iter().any(|c| c.text == "off" && c.value == 0.0));
    }

    #[test]
    fn no_preset_turns_rays_on_where_nobody_has_tried_them() {
        for (name, preset) in PRESETS {
            let mut sets = preset.sets_for(None, false, true);
            let all = sets.len();
            sets.retain(leaves_rays_alone);
            assert_eq!(all - sets.len(), usize::from(["veryhigh", "max", PRO, PHOTO].contains(name)), "{name}");
        }
    }

    #[test]
    fn no_preset_turns_rays_on_where_they_fill_the_card() {
        // 8 GB, 10 GB (an RTX 3080), 12 GB as cards say it, 16 GB, and one that says nothing.
        assert_eq!([8151u64, 10_240, 12_227, 16_303, 0].map(|mib| too_small_for_rays(mib << 20)), [true, true, false, false, false]);
    }

    #[test]
    fn presets_keep_16_9_unchanged_and_fill_wide_or_tall_screens() {
        // Every 16:9 screen (and an unknown screen) keeps the exact stock 16:9 preset sizes.
        for screen in [None, Some((1366, 768)), Some((1920, 1080)), Some((2560, 1440)), Some((3840, 2160))] {
            assert_eq!(resolution_of("ultra", screen, false), "1920x1080", "{screen:?}");
            assert_eq!(resolution_of("low", screen, false), "1920x1080", "{screen:?}");
            assert_eq!(resolution_of("medium", screen, false), "1920x1080", "{screen:?}");
            assert_eq!(resolution_of("high", screen, false), "2560x1440", "{screen:?}");
            let very_high = if screen == Some((3840, 2160)) { "3840x2160" } else { "2560x1440" };
            assert_eq!(resolution_of("veryhigh", screen, false), very_high, "{screen:?}");
            assert_eq!(resolution_for("veryhigh", screen, false, true), "2560x1440", "{screen:?} <16 GB");
            assert_eq!(resolution_of("max", screen, false), "3840x2160", "{screen:?}");
        }
        // 21:9 screens stay in 21:9 instead of locking 16:9 side bars.
        assert_eq!(resolution_of("medium", Some((3440, 1440)), false), "2560x1080");
        assert_eq!(resolution_of("high", Some((3440, 1440)), false), "3440x1440");
        assert_eq!(resolution_of("max", Some((3440, 1440)), false), "3440x1440");
        assert_eq!(resolution_of("medium", Some((3840, 1600)), false), "2560x1080");
        assert_eq!(resolution_of("high", Some((3840, 1600)), false), "3440x1440");
        assert_eq!(resolution_of("max", Some((3840, 1600)), false), "3840x1600");
        assert_eq!(resolution_of("high", Some((2560, 1080)), false), "2560x1080");
        // 32:9 and 16:10 screens fill in their shape, respecting the small-card cap.
        assert_eq!(resolution_of("medium", Some((5120, 1440)), false), "3840x1080");
        assert_eq!(resolution_of("medium", Some((5120, 1440)), true), "1920x1080");
        assert_eq!(resolution_of("high", Some((5120, 1440)), false), "5120x1440");
        assert_eq!(resolution_of("medium", Some((2560, 1600)), false), "1920x1200");
        assert_eq!(resolution_of("high", Some((2560, 1600)), false), "2560x1600");
        assert_eq!(resolution_of("max", Some((3840, 2400)), false), "3840x2400");
    }

    /// The sets of `name` for a card of `mib` MiB, as [`Preset::sets`] builds them (no screen).
    fn preset_sets(name: &str, mib: u64, radeon: bool) -> Vec<Set> {
        let memory = mib << 20;
        let mut sets = PRESETS.iter().find(|(n, _)| *n == name).unwrap().1.sets_for(None, false, below_16gb(memory));
        four_k_by_memory(&mut sets, memory);
        whole_textures_by_memory(&mut sets, memory);
        if radeon {
            quality_for_native(&mut sets);
        }
        if radeon || too_small_for_rays(memory) {
            sets.retain(leaves_rays_alone);
        }
        if matches!(name, "max" | PRO) {
            sharper_by_memory(&mut sets, memory);
        }
        if name == PHOTO {
            photo_by_memory(&mut sets, memory);
        }
        sets
    }

    #[test]
    fn photo_adds_only_safe_extras_from_10_gb_on_and_matches_max_below() {
        use super::super::base::settings::Page;
        let opt = |sets: &[Set], key: &str| sets.iter().find_map(|set| match *set { Set::Opt(k, text) if k == key => Some(text), _ => None });
        let start = |sets: &[Set], var: &str| sets.iter().find_map(|set| match *set { Set::Start(v, value) if v == var => Some(value), _ => None });
        // Under 10 GB (6 GB and 8 GB, NVIDIA or Radeon): no more than Max.
        for (mib, radeon) in [(6_144, false), (8_188, false), (8_176, true)] {
            assert_eq!(preset_sets(PHOTO, mib, radeon), preset_sets("max", mib, radeon), "{mib} radeon={radeon}");
        }
        // 10 GB: rays still left alone (< 11 GiB), adds 16x filtering, sharper textures and crisp shadows.
        let ten = preset_sets(PHOTO, 10_053, false);
        assert_eq!(start(&ten, "XIAOHU_NATIVE_MENU_RT"), None);
        assert_eq!(start(&ten, "XIAOHU_NATIVE_ANISO"), Some("16"));
        assert_eq!(start(&ten, "XIAOHU_NATIVE_CRISP_SHADOWS"), Some("1"));
        assert_eq!(opt(&ten, "sharper_textures"), Some("on"));
        for key in ["global_illumination_quality", "reflection_quality", "bvh_quality"] {
            assert_eq!(opt(&ten, key), None, "10 GB: {key}");
        }
        // 12 GB: rays stay on -> FINER too; bvh_quality stays at Series X default (high).
        let twelve = preset_sets(PHOTO, 12_282, false);
        assert_eq!(start(&twelve, "XIAOHU_NATIVE_MENU_RT"), Some("hardware"));
        assert_eq!((opt(&twelve, "global_illumination_quality"), opt(&twelve, "reflection_quality")), (Some("high"), Some("high")));
        assert_eq!(opt(&twelve, "bvh_quality"), None);
        assert_eq!((opt(&twelve, "sharper_textures"), start(&twelve, "XIAOHU_NATIVE_CRISP_SHADOWS")), (Some("on"), Some("1")));
        // 16 GB: 4K Quality, FINER, bvh_quality still at default (ultra is the 20 GB cut).
        let sixteen = preset_sets(PHOTO, 16_303, false);
        assert_eq!((opt(&sixteen, "resolution"), opt(&sixteen, "upscaler_mode")), (Some("3840x2160"), Some("quality")));
        assert_eq!((opt(&sixteen, "global_illumination_quality"), opt(&sixteen, "reflection_quality")), (Some("high"), Some("high")));
        assert_eq!(opt(&sixteen, "bvh_quality"), None);
        // 24 GB and unknown (0): 4K native, FINER and ultra ray-tracing structures.
        for mib in [24_564, 0] {
            let big = preset_sets(PHOTO, mib, false);
            assert_eq!((opt(&big, "resolution"), opt(&big, "upscaler_mode")), (Some("3840x2160"), Some("native")), "{mib}");
            assert_eq!(opt(&big, "sharper_textures"), Some("on"), "{mib}");
            assert_eq!(opt(&big, "global_illumination_quality"), Some("high"), "{mib}");
            assert_eq!(opt(&big, "reflection_quality"), Some("high"), "{mib}");
            assert_eq!(opt(&big, "bvh_quality"), Some("ultra"), "{mib}");
            assert_eq!(start(&big, "XIAOHU_NATIVE_ANISO"), Some("16"), "{mib}");
            assert_eq!(start(&big, "XIAOHU_NATIVE_CRISP_SHADOWS"), Some("1"), "{mib}");
            for key in ["rt_local_shadows", "rt_directional_shadows", "upscaler_sharpening", "tree_quality", "water_reflection_ssr"] {
                assert_eq!(opt(&big, key), None, "{mib}: {key}");
            }
            for var in ["XIAOHU_NATIVE_MIP_BIAS", "XIAOHU_NATIVE_SHARPENER", "XIAOHU_NATIVE_FAR_DETAIL"] {
                assert_eq!(start(&big, var), None, "{mib}: {var}");
            }
        }
        // Radeon (16 GB): rays left alone, Quality mode, no ray-traced raises.
        let radeon = preset_sets(PHOTO, 16_304, true);
        assert_eq!(start(&radeon, "XIAOHU_NATIVE_MENU_RT"), None);
        assert_eq!(opt(&radeon, "upscaler_mode"), Some("quality"));
        assert_eq!((opt(&radeon, "sharper_textures"), start(&radeon, "XIAOHU_NATIVE_CRISP_SHADOWS")), (Some("on"), Some("1")));
        for key in ["global_illumination_quality", "reflection_quality", "bvh_quality"] {
            assert_eq!(opt(&radeon, key), None, "Radeon: {key}");
        }
        // Locale keys exist, and every row it sets is valid and never an untested row outside PRO's own FINER / STRUCTURES.
        for key in ["look.start.picture_preset.photo", "look.start.picture_preset.photo_ask"] {
            assert!(crate::panels::f1::base::core::i18n::lookup(key).is_some(), "{key}");
        }
        let rows = &super::super::base::settings::SETTINGS;
        for (mib, is_radeon) in [(24_564, false), (16_303, false), (12_282, false), (10_053, false), (8_188, false), (6_144, false), (16_304, true)] {
            for set in preset_sets(PHOTO, mib, is_radeon) {
                match set {
                    Set::Opt(key, text) => {
                        let def = rows.iter().find(|row| row.key == key).unwrap_or_else(|| panic!("{key} has no row"));
                        assert!(def.page != Page::Untested || FINER.iter().any(|(k, _)| *k == key) || key == STRUCTURES.0, "{mib}: untested {key}");
                        assert!(super::super::parse(def, text).is_some(), "{mib}: {key} = {text}");
                    }
                    Set::Start(var, value) => assert!(start_of(var, value).is_some(), "{mib}: {var} = {value}"),
                    Set::Console(_) => {}
                }
            }
        }
    }

    #[test]
    fn max_and_like_a_ps5_pro_enable_sharper_textures_from_10_gb_on_and_leave_sharpening_bias_and_aniso_alone() {
        use super::super::base::settings::Page;
        let opt = |sets: &[Set], key: &str| sets.iter().find_map(|set| match *set { Set::Opt(k, text) if k == key => Some(text), _ => None });
        let start = |sets: &[Set], var: &str| sets.iter().find_map(|set| match *set { Set::Start(v, value) if v == var => Some(value), _ => None });
        for name in ["max", PRO] {
            for (mib, radeon) in [(6_144, false), (8_188, false), (8_176, true)] {
                let sets = preset_sets(name, mib, radeon);
                assert_eq!(opt(&sets, SHARPER_TEXTURES.0), None, "{name} {mib} radeon={radeon}");
            }
            for (mib, radeon) in [(10_053, false), (12_282, false), (16_303, false), (24_564, false), (0, false), (16_304, true)] {
                let sets = preset_sets(name, mib, radeon);
                assert_eq!(sets.iter().filter(|set| **set == Set::Opt(SHARPER_TEXTURES.0, SHARPER_TEXTURES.1)).count(), 1, "{name} {mib}");
                assert_eq!(opt(&sets, "upscaler_sharpening"), None, "{name} {mib}: upscaler_sharpening");
                for var in ["XIAOHU_NATIVE_MIP_BIAS", "XIAOHU_NATIVE_SHARPENER", "XIAOHU_NATIVE_ANISO"] {
                    assert_eq!(start(&sets, var), None, "{name} {mib}: {var}");
                }
            }
        }
        // Lower presets never touch sharper_textures even on large cards.
        for (name, _) in PRESETS.iter().filter(|(n, _)| !matches!(*n, "max" | PRO | PHOTO)) {
            for mib in [24_564, 0] {
                assert_eq!(opt(&preset_sets(name, mib, false), SHARPER_TEXTURES.0), None, "{name} {mib}");
            }
        }
        let def = super::super::base::settings::SETTINGS.iter().find(|row| row.key == SHARPER_TEXTURES.0).expect("sharper_textures row");
        assert_eq!(def.page, Page::Picture);
        assert!(super::super::parse(def, SHARPER_TEXTURES.1).is_some());
    }
}
