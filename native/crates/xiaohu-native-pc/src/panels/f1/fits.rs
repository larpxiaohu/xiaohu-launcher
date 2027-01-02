//! Whether what the player chooses fits the card's memory: a line beside the rows it hangs on, before the choice is made ([`for_row`]). It warns, and
//! nothing else: no choice is refused and none is changed.
//!
//! What a choice needs is reckoned ([`Wish::needs`]) and not measured, so the line says "about". It counts what the game cannot do without. The textures it
//! only keeps for later fill any card in time and go as soon as something else needs the room: counting them would warn everybody. The numbers are fitted
//! to the logs of nine runs on RTX 4070, RTX 5070 and RTX 5080 ("used" less "kept", with real `textures`, `space`, `files` and `structures` parts):
//!
//! | | the game drew | needed | reckoned |
//! | --- | --- | --- | --- |
//! | Series S, 1920x1080, rays | 1120x624 | 5.6 to 6.2 GiB | 5.9 |
//! | the same, a picture generated to each | 1120x624 | 5.9 to 6.1 GiB | 6.3 |
//! | Series S, 2560x1440, Quality, rays | 1704x960 | 6.7 to 7.2 GiB | 6.8 |
//! | Series X, 2560x1440, Performance, rays | 1280x720 | 7.0 to 7.6 GiB | 7.2 |
//! | Series X, 2560x1440, Quality, rays off | 1704x960 | 6.7 to 7.0 GiB | 7.0 |
//! | Series X, 2560x1440, Quality, rays | 1704x960 | 7.6 to 8.0 GiB | 7.9 |
//! | Series X, 3440x1440, native, rays (36 min) | 3440x1440 | 10.1 to 11.0 GiB | 11.0 |
//! | Series X, 3840x2160, rays, Ray Reconstruction, sharper textures, generated pictures | 2560x1440 | 10.3 to 10.4 GiB | 10.8 |
//! | the same | 3840x2160 | 13.4 to 15.4 GiB | 15.1 |
//!
//! What was not measured alone is a guess, and marked as one below.
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};

use super::base::core::i18n;
use super::extra::{self, STARTS};
use super::look::Item;
use super::{Pick, State, menu, picture};

#[path = "card_line.rs"]
pub(super) mod card_line;

const MIB: u64 = 1 << 20;
/// With less than this left over it is close: Windows began to move things out at about so much.
const CLOSE: u64 = 512;

/// What the memory hangs on.
#[derive(Clone, Debug, PartialEq)]
struct Wish {
    /// The picture the engine makes for the window, and the part of its width and height that is drawn.
    out: (u32, u32),
    part: f64,
    series_s: bool,
    rays: bool,
    /// Ray Reconstruction makes the pictures.
    reconstruction: bool,
    /// Pictures generated to each.
    generated: u32,
    sharper: bool,
    /// How many levels textures lack.
    coarser: u32,
    /// Per-zone mip-drop override for nearest (`band 3`) textures (`None`: follow `coarser`).
    coarser_nearest: Option<u32>,
    /// Per-zone mip-drop override for near (`band 2`) textures (`None`: follow `coarser`).
    coarser_near: Option<u32>,
    /// How much farther than the game has it textures are fine, all such rows together (0: as the game has it).
    farther: f64,
    /// HDR10 output (16-bit swap chain, post-FX and generated-picture surfaces).
    hdr: bool,
    /// An external upscaler (DLSS or FSR) is active, so Upscaler mode (`DLSS/FSR4`) applies.
    upscaled: bool,
    /// Estimated extra VRAM (MiB) for Crisp shadows on this card and RT configuration.
    crisp_shadows_mb: u64,
}

impl Wish {
    /// MiB of the card's memory, about.
    fn needs(&self) -> u64 {
        let out = f64::from(self.out.0) * f64::from(self.out.1) / 1e6;
        let drawn = out * self.part * self.part;
        // What is there whatever is chosen: `space` heaps (Series X is ~380 MiB larger than Series S), driver/DLSS and fixed targets.
        let mut all = if self.series_s { 3360.0 } else { 3740.0 };
        // Active in-view `files` textures and heap slack (1,166..1,410 MiB on S; 1,236..1,788 MiB on X). (A level less: a guess.)
        let textures = if self.series_s { 1160.0 } else { 1620.0 };
        let scale = [1.0, 0.5, 0.35];
        let base = self.coarser.min(2);
        let texture_share = if self.coarser_nearest.is_none() && self.coarser_near.is_none() {
            scale[base as usize]
        } else {
            // (Guess: nearest band ~35% of active streamed texture bytes, near ~25%, mid/far ~40%; never coarser than Texture quality.)
            let near = self.coarser_near.unwrap_or(base).min(base);
            let nearest = self.coarser_nearest.unwrap_or(near).min(near);
            0.35 * scale[nearest as usize] + 0.25 * scale[near as usize] + 0.40 * scale[base as usize]
        };
        all += textures * texture_share;
        // The pictures the engine draws into (`textures`), and what goes with their size.
        all += 70.0 * out + 930.0 * drawn;
        // Ray-tracing structures (`structures`: ~704 MiB on S, ~900..1,050 MiB on X).
        if self.rays {
            all += if self.series_s { 700.0 } else { 940.0 };
        }
        // (A guess: it was never off in the runs that had it.)
        if self.reconstruction {
            all += 25.0 * drawn;
        }
        // (Guess: 16-bit HDR swap chain and display/post-FX targets.)
        if self.hdr {
            all += 50.0 * out;
        }
        if self.generated > 0 {
            // (Each extra generated picture takes four buffered surfaces of W*H*bpp in `screen_generated::Pictures`.)
            let bpp = if self.hdr { 8.0 } else { 4.0 };
            let extra = 4.0 * out * 1e6 * bpp / (MIB as f64);
            // The first one, as `guard::room_for` reckons it for DLSS: 396 MiB at 1920x1080, 531 at 2560x1440. An RTX 5060 Ti of 8 GB had 550 to 580 MiB more in
            // use with them and as much less without, five times (29 Dec 2026). Beyond 2560x1440 the runs above have the rest in the other parts.
            all += 222.0 + 84.0 * out.min(3.7) + if self.hdr { 42.0 } else { 0.0 } * out + extra * f64::from(self.generated - 1);
        }
        // (Both guesses. They are small: what the engine streams has a budget of its own, which these do not raise.)
        if self.sharper {
            all += 60.0;
        }
        all += 50.0 * self.farther.clamp(0.0, 6.0);
        all += self.crisp_shadows_mb as f64;
        all as u64
    }
}

/// What a row would set that is not chosen yet.
#[derive(Clone, Debug, Default)]
pub(super) struct Preview {
    pub(super) series_s: Option<bool>,
    pub(super) opts: Vec<(&'static str, Pick)>,
    /// Rows of [`STARTS`], and the place of the value.
    pub(super) starts: Vec<(usize, usize)>,
}

impl Preview {
    /// What `item` shows and has not set: a preset that waits for Enter, or the value the list is at.
    fn of(s: &State, item: Item, choosing: Option<usize>) -> Preview {
        let mut new = Preview::default();
        match (item, choosing) {
            (Item::Start(i), _) if picture::is_preset(i) => {
                if let Some(&(name, _)) = choosing.or_else(picture::pending).and_then(|at| STARTS[i].values.get(at)) {
                    new = picture::preview(s, name);
                }
            }
            (Item::Console, Some(at)) => new.series_s = Some(at == 1),
            (Item::Start(i), Some(at)) => new.starts.push((i, at)),
            // (Its list has not every choice, and its bar may be moved.)
            (Item::Opt(o), Some(at)) if super::render_scale::is(s.opts[o].def) => {
                new.opts.push((s.opts[o].def.key, super::look::opt_picks(&s.opts[o], true).get(at).copied().flatten()));
            }
            // (The first of the list is the default.)
            (Item::Opt(o), Some(at)) => new.opts.push((s.opts[o].def.key, at.checked_sub(1))),
            _ => {}
        }
        new
    }

    /// The number an option comes to; none: what it is by itself.
    fn value(&self, s: &State, key: &str) -> Option<f64> {
        let opt = s.opts.iter().find(|o| o.def.key == key)?;
        if let Some((_, fixed)) = &opt.env {
            return Some(*fixed);
        }
        let pick = self.opts.iter().find(|(of, _)| *of == key).map_or(opt.wanted, |(_, pick)| *pick);
        let classics = || opt.def.choices.iter().position(|c| Some(c.text) == opt.classic.as_deref());
        pick.or_else(classics).and_then(|i| opt.def.choices.get(i)).map(|c| c.value)
    }

    /// The value of a row of [`STARTS`].
    fn row(&self, s: &State, key: &str) -> &'static str {
        let Some(i) = extra::start(key) else { return "" };
        let at = self.starts.iter().find(|(row, _)| *row == i).map_or_else(|| extra::shown(s, i), |(_, at)| *at);
        STARTS[i].values.get(at).map_or("", |(value, _)| value)
    }

    fn wish(&self, s: &State) -> Wish {
        let series_s = self.series_s.unwrap_or_else(|| menu::series_s(s));
        let consoles = if series_s { (1920, 1080) } else { (3840, 2160) };
        let chosen = match self.value(s, "resolution") {
            Some(size) => super::base::game::settings::size_of(size),
            None if self.series_s.is_some() => consoles,
            None => crate::settings::output().unwrap_or(consoles),
        };
        // (`settings::shape::RESHAPED` puts 4:3 before 3:2, unlike `extra::STARTS`'s list; map by name.)
        let aspect = match self.row(s, "aspect_ratio") {
            "16:10" => 1,
            "21:9" => 2,
            "32:9" => 3,
            "4:3" => 4,
            "3:2" => 5,
            _ => 0,
        };
        let factor = self.row(s, "supersampling").parse::<f64>().unwrap_or(0.0);
        let out = crate::settings::shape::shape(chosen, aspect, factor, series_s).0.output;
        // (0: the engine's own, 1 DLSS, 2 FSR; by itself DLSS where the card has it.)
        let upscaler = self.value(s, "upscaler");
        let part = if upscaler == Some(0.0) { self.scaled(s) } else { self.value(s, "upscaler_mode").unwrap_or_else(crate::render::upscaler::part_unsaid) };
        let rays = self.row(s, "ray_tracing") != "off" && crate::render::card_traces();
        let farther = |o: &super::Opt| {
            let own = o.title.filter(|own| *own > 0.0)?;
            Some((self.value(s, o.def.key)? / own - 1.0).max(0.0))
        };
        let crisp_shadows_mb = if self.row(s, "crisp_shadows") == "1" {
            let card_mb = crate::render::card_memory_capped() >> 20;
            let card_mb = if card_mb == 0 { crate::render::card_memory_to_be() >> 20 } else { card_mb };
            let eight_gb = self.row(s, "eight_gb") == "1" || xiaohu_native_core::switch::on("XIAOHU_NATIVE_EIGHT_GB_MODE");
            let rt_sun_rays = rays && self.value(s, "rt_directional_shadows").is_some_and(|v| v > 0.0);
            crate::engine::crisp_shadows::extra_vram_mb(card_mb, crate::render::card_shares(), eight_gb, series_s, rt_sun_rays)
        } else {
            0
        };
        Wish {
            out,
            part: part.clamp(0.2, 1.0),
            series_s,
            rays,
            reconstruction: rays && self.row(s, "ray_reconstruction") == "1" && matches!(upscaler, None | Some(1.0)) && crate::render::dlss::there() && crate::render::rr::there().is_ok(),
            generated: if upscaler == Some(0.0) { 0 } else { self.value(s, "frame_generation").map_or(0, |n| n as u32) },
            sharper: self.value(s, "sharper_textures") == Some(1.0),
            coarser: self.value(s, "texture_detail").map_or(0, |less| less.abs() as u32),
            coarser_nearest: crate::engine::parse_texture_zone(self.row(s, "texture_nearest")),
            coarser_near: crate::engine::parse_texture_zone(self.row(s, "texture_near")),
            farther: s.opts.iter().filter(|o| is_distance(o.def.key)).filter_map(farther).sum(),
            hdr: self.row(s, "hdr") == "1",
            upscaled: upscaler != Some(0.0),
            crisp_shadows_mb,
        }
    }

    /// The part the engine's own render scale draws ("2/3").
    fn scaled(&self, s: &State) -> f64 {
        let share = |text: &str| {
            let (a, b) = text.split_once('/')?;
            Some(a.trim().parse::<f64>().ok()? / b.trim().parse::<f64>().ok().filter(|b| *b > 0.0)?)
        };
        let Some(opt) = s.opts.iter().find(|o| o.def.key == "scaling_mode") else { return 1.0 };
        let value = self.value(s, "scaling_mode").or(opt.title);
        value.and_then(|value| opt.def.choices.iter().find(|c| c.value == value)).and_then(|c| share(c.text)).unwrap_or(1.0)
    }
}

fn is_distance(key: &str) -> bool {
    key.starts_with("texture_distance_")
}

/// How it fits, where it does not or hardly does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fit {
    Close,
    Over,
}

/// `room`: what the game may have of the card's memory (0: not known).
fn fit(needs: u64, room: u64) -> Option<Fit> {
    if room == 0 || needs + CLOSE <= room {
        return None;
    }
    Some(if needs > room { Fit::Over } else { Fit::Close })
}

/// What the lightest 6 GB profile reckons (Series S, 1080p, 0.5x, rays off, SDR). On a card where even that does not fit (6 GB), warnings appear only
/// where a choice makes memory use worse than it is now.
fn baseline_small() -> u64 {
    Wish {
        out: (1920, 1080),
        part: 0.5,
        series_s: true,
        rays: false,
        reconstruction: false,
        generated: 0,
        sharper: false,
        coarser: 0,
        coarser_nearest: None,
        coarser_near: None,
        farther: 0.0,
        hdr: false,
        upscaled: true,
        crisp_shadows_mb: 0,
    }
    .needs()
}

fn for_choice(now: u64, needs: u64, room: u64) -> Option<Fit> {
    let f = fit(needs, room)?;
    if fit(baseline_small(), room).is_some() && needs <= now {
        return None;
    }
    Some(f)
}

fn is_over(now: u64, room: u64) -> bool {
    fit(now, room) == Some(Fit::Over) && (fit(baseline_small(), room).is_none() || now > baseline_small())
}

/// The one single change that frees the most video memory for this setup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tip {
    Quality,
    Resolution,
    Rays,
    Textures,
    FrameGen,
    Console,
}

impl Tip {
    const fn key(self) -> &'static str {
        match self {
            Tip::Quality => "look.fits.tip.quality",
            Tip::Resolution => "look.fits.tip.resolution",
            Tip::Rays => "look.fits.tip.rays",
            Tip::Textures => "look.fits.tip.textures",
            Tip::FrameGen => "look.fits.tip.frame_gen",
            Tip::Console => "look.fits.tip.console",
        }
    }

    const fn code(self) -> u8 {
        match self {
            Tip::Quality => 1,
            Tip::Resolution => 2,
            Tip::Rays => 3,
            Tip::Textures => 4,
            Tip::FrameGen => 5,
            Tip::Console => 6,
        }
    }

    const fn from_code(code: u8) -> Option<Tip> {
        match code {
            1 => Some(Tip::Quality),
            2 => Some(Tip::Resolution),
            3 => Some(Tip::Rays),
            4 => Some(Tip::Textures),
            5 => Some(Tip::FrameGen),
            6 => Some(Tip::Console),
            _ => None,
        }
    }
}

/// One step down in vertical height, keeping the screen's shape.
fn lower_out((w, h): (u32, u32)) -> Option<(u32, u32)> {
    let next_h = if h > 1440 { 1440 } else if h > 1080 { 1080 } else { return None };
    let next_w = ((u64::from(w) * u64::from(next_h) + u64::from(h) / 2) / u64::from(h)) as u32;
    Some((next_w, next_h))
}

fn best_tip(wish: &Wish) -> Option<Tip> {
    best_tip_of(wish, true)
}

/// Best single change when frame generation is already resting for memory (never advises turning FG off).
fn best_fg_tip(wish: &Wish) -> Option<Tip> {
    best_tip_of(wish, false)
}

fn best_tip_of(wish: &Wish, include_fg: bool) -> Option<Tip> {
    let now = wish.needs();
    // Dropping native/DLAA to Quality keeps the screen's output size and sharp UI while freeing 1 to 4+ GB.
    if wish.upscaled && wish.part > 0.70 {
        let saved = now.saturating_sub(Wish { part: 2.0 / 3.0, ..wish.clone() }.needs());
        if saved >= 512 {
            return Some(Tip::Quality);
        }
    }
    let mut best: Option<(u64, Tip)> = None;
    let mut try_fix = |tip: Tip, alt: Wish| {
        let saved = now.saturating_sub(alt.needs());
        if saved > 0 && best.is_none_or(|(most, _)| saved > most) {
            best = Some((saved, tip));
        }
    };
    if wish.upscaled && wish.part > 0.70 {
        try_fix(Tip::Quality, Wish { part: 2.0 / 3.0, ..wish.clone() });
    }
    if let Some(out) = lower_out(wish.out) {
        try_fix(Tip::Resolution, Wish { out, ..wish.clone() });
    }
    if wish.rays {
        try_fix(Tip::Rays, Wish { rays: false, reconstruction: false, ..wish.clone() });
    }
    if wish.coarser == 0 {
        try_fix(Tip::Textures, Wish { coarser: 1, coarser_nearest: None, coarser_near: None, ..wish.clone() });
    }
    if include_fg && wish.generated > 0 {
        try_fix(Tip::FrameGen, Wish { generated: 0, ..wish.clone() });
    }
    if !wish.series_s {
        try_fix(Tip::Console, Wish { series_s: true, ..wish.clone() });
    }
    best.map(|(_, tip)| tip)
}

static FG_TIP: AtomicU8 = AtomicU8::new(0);

/// Caches the single best non-FG memory fix for `render::guard` without needing `f1::STATE`.
pub(super) fn refresh_fg_tip(s: &State) {
    FG_TIP.store(best_fg_tip(&Preview::default().wish(s)).map_or(0, Tip::code), Relaxed);
}

/// Locale key of the best single change to free memory while frame generation rests, if one applies.
pub(super) fn fg_tip_key() -> Option<&'static str> {
    Tip::from_code(FG_TIP.load(Relaxed)).map(Tip::key)
}

/// GB as the bar above has them.
fn gb(mib: u64) -> String {
    format!("{:.1}", mib as f64 / 1024.0)
}

/// MiB budget ceiling below which a card is 12 GB class or smaller (16 GB cards report ~14.6-15.0 GiB).
const CARD_12_GB_BUDGET: u64 = 14 * 1024;
/// Drawn pixels threshold (~5 million: 3440x1440 Native/DLAA is 4.95M, 3840x1600 is 6.14M).
const HEAVY_PIXELS: f64 = 4_500_000.0;

/// Whether the player is drawing ~5 million pixels or more at Native/DLAA (`part > 0.70`) with ray tracing on a 12 GB or smaller card:
/// both video memory and frame rate suffer heavily there, and DLSS/FSR4 Quality or Balanced fixes both while keeping the screen size.
fn heavy_native_rays(wish: &Wish, room: u64) -> bool {
    let drawn = f64::from(wish.out.0) * f64::from(wish.out.1) * wish.part * wish.part;
    wish.rays && wish.part > 0.70 && drawn >= HEAVY_PIXELS && room > 0 && room < CARD_12_GB_BUDGET
}

fn tip_key_for(wish: &Wish, room: u64, tip: Tip) -> &'static str {
    if heavy_native_rays(wish, room) && (tip == Tip::Quality || !wish.upscaled) {
        "look.fits.tip.native_rays"
    } else {
        tip.key()
    }
}

fn says(fit: Fit, needs: u64, room: u64, tip: Option<Tip>) -> String {
    says_key(fit, needs, room, tip.map(Tip::key))
}

fn says_key(fit: Fit, needs: u64, room: u64, tip: Option<&str>) -> String {
    let line = i18n::format(if fit == Fit::Over { "look.fits.over" } else { "look.fits.close" }, &[&gb(needs), &gb(room)]);
    match tip {
        Some(key) => format!("{line} {}", i18n::text(key)),
        None => line,
    }
}

fn says_for(wish: &Wish, fit: Fit, needs: u64, room: u64) -> String {
    says_key(fit, needs, room, best_tip(wish).map(|tip| tip_key_for(wish, room, tip)))
}

/// MiB of the card's memory the game may have: as Windows says now (live or at start), else about what it leaves of all.
fn room() -> u64 {
    let live = super::base::gpu::overlay::perf::live().2.map(|(_, room)| room / MIB).filter(|&room| room > 0);
    let direct = || crate::render::card_memory_used().map(|[_, room]| room / MIB).filter(|&room| room > 0);
    live.or_else(direct).unwrap_or_else(|| crate::render::card_memory_to_be() / MIB * 90 / 100)
}

/// Whether the memory hangs on this row.
fn counts(s: &State, item: Item) -> bool {
    match item {
        Item::Console => true,
        Item::Start(i) => matches!(STARTS[i].key, picture::PRESET | "ray_tracing" | "ray_reconstruction" | "aspect_ratio" | "supersampling" | "hdr" | "crisp_shadows" | "texture_nearest" | "texture_near"),
        Item::Opt(o) => matches!(s.opts[o].def.key, "resolution" | "upscaler" | "upscaler_mode" | "scaling_mode" | "frame_generation" | "sharper_textures" | "texture_detail")
            || is_distance(s.opts[o].def.key),
        _ => false,
    }
}

/// The line for the row that is picked, by the value it shows (`choosing`: the place the open list is at). None: it fits, or the row has no part in it.
pub(super) fn for_row(s: &State, item: Item, choosing: Option<usize>) -> Option<String> {
    if !counts(s, item) {
        return None;
    }
    let now = Preview::default().wish(s).needs();
    let wish = Preview::of(s, item, choosing).wish(s);
    let needs = wish.needs();
    let room = room();
    for_choice(now, needs, room).map(|fit| says_for(&wish, fit, needs, room))
}

/// Start-time notice when the active settings exceed the card's budget (or sit near full at ~5M+ pixels Native/DLAA with rays on <= 12 GB):
/// one plain line with the single best change.
fn notice_fit(wish: &Wish, room: u64) -> Option<Fit> {
    let now = wish.needs();
    if is_over(now, room) {
        Some(Fit::Over)
    } else if heavy_native_rays(wish, room) {
        fit(now, room)
    } else {
        None
    }
}

pub(super) fn start_notice(s: &State) -> Option<(String, String)> {
    let wish = Preview::default().wish(s);
    FG_TIP.store(best_fg_tip(&wish).map_or(0, Tip::code), Relaxed);
    let now = wish.needs();
    let room = room();
    notice_fit(&wish, room).map(|fit| (i18n::text("advice.memory.head").to_owned(), says_for(&wish, fit, now, room)))
}

/// For the marks beside the rows: all that is chosen together does not fit.
pub(super) fn over(s: &State) -> bool {
    is_over(Preview::default().wish(s).needs(), room())
}

/// Whether the row gets the mark: one the player can do something about it with. (Else twenty rows had it at once.)
pub(super) fn helps(s: &State, item: Item) -> bool {
    let now = Preview::default();
    match item {
        Item::Start(i) => match STARTS[i].key {
            "ray_tracing" => now.row(s, "ray_tracing") != "off" && crate::render::card_traces(),
            "ray_reconstruction" => now.row(s, "ray_reconstruction") == "1" && now.row(s, "ray_tracing") != "off" && crate::render::card_traces() && crate::render::dlss::there() && crate::render::rr::there().is_ok(),
            "supersampling" => now.row(s, "supersampling") != "0",
            "hdr" => now.row(s, "hdr") == "1",
            "crisp_shadows" => now.row(s, "crisp_shadows") == "1",
            "texture_nearest" | "texture_near" => {
                let base = now.value(s, "texture_detail").map_or(0, |less| less.abs() as u32);
                crate::engine::parse_texture_zone(now.row(s, STARTS[i].key)).is_some_and(|drop| drop < base)
            }
            _ => false,
        },
        Item::Opt(o) => match s.opts[o].def.key {
            "resolution" | "upscaler_mode" => true,
            "frame_generation" => now.value(s, "frame_generation").is_some_and(|n| n > 0.0),
            "texture_detail" => now.value(s, "texture_detail").is_none_or(|n| n < 2.0),
            _ => false,
        },
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runs() -> [Wish; 4] {
        let small = Wish { out: (1920, 1080), part: 0.5813, series_s: true, rays: true, reconstruction: false, generated: 0, sharper: false, coarser: 0, coarser_nearest: None, coarser_near: None, farther: 0.0, hdr: false, upscaled: true, crisp_shadows_mb: 0 };
        let large = Wish { out: (3840, 2160), part: 2.0 / 3.0, series_s: false, rays: true, reconstruction: true, generated: 1, sharper: true, coarser: 0, coarser_nearest: None, coarser_near: None, farther: 1.0, hdr: false, upscaled: true, crisp_shadows_mb: 0 };
        [small.clone(), Wish { generated: 1, ..small }, large.clone(), Wish { part: 1.0, ..large }]
    }

    /// (Used less kept, from the logs of 28 December 2026: the middle of each run and its highest.)
    #[test]
    fn it_reckons_what_the_logs_say_was_needed() {
        for (wish, [middle, highest]) in runs().into_iter().zip([[5751, 6342], [6005, 6216], [10532, 10646], [13731, 15740]]) {
            let needs = wish.needs();
            assert!((middle..=highest + highest / 25).contains(&needs), "{wish:?}: {needs}, {middle} to {highest}");
        }
    }

    #[test]
    fn it_warns_whom_it_happened_to_and_nobody_else() {
        let [small, _, quality, most] = runs().map(|wish| wish.needs());
        // An RTX 5080 with 14,992 MiB for the game: Quality ran for hours, Max stood still.
        assert_eq!([fit(quality, 14_992), fit(most, 14_992)], [None, Some(Fit::Over)]);
        // An RTX 4070 at 1080p, with a screen recorder beside it.
        assert_eq!([fit(small, 11_242), fit(small, 10_136)], [None; 2]);
        // An 8 GB card with the same, and one of 6 GB.
        assert_eq!([fit(small, 7_300), fit(small, 5_200)], [None, Some(Fit::Over)]);
        // A 12 GB card at 4K.
        assert_eq!([fit(quality, 11_242), fit(quality, 10_500)], [Some(Fit::Close), Some(Fit::Over)]);
        // Nobody knows how much there is.
        assert_eq!(fit(most, 0), None);
    }

    #[test]
    fn every_choice_that_costs_memory_counts() {
        let of = runs()[2].clone();
        let less = [
            Wish { out: (2560, 1440), ..of.clone() },
            Wish { part: 0.5, ..of.clone() },
            Wish { series_s: true, ..of.clone() },
            Wish { rays: false, ..of.clone() },
            Wish { reconstruction: false, ..of.clone() },
            Wish { generated: 0, ..of.clone() },
            Wish { sharper: false, ..of.clone() },
            Wish { coarser: 1, ..of.clone() },
            Wish { farther: 0.0, ..of.clone() },
        ];
        for wish in less {
            assert!(wish.needs() < of.needs(), "{wish:?}");
        }
        assert!(Wish { generated: 3, ..of.clone() }.needs() > of.needs());
        assert!(Wish { hdr: true, ..of.clone() }.needs() > of.needs());
        assert_eq!(Wish { crisp_shadows_mb: 160, ..of.clone() }.needs(), of.needs() + 160);
        // 4K HDR 6x needs well over 1 GiB more than 4K SDR 6x, and 4K SDR 6x scales with output pixels (~506 MiB over 2x).
        let sdr_6x = Wish { generated: 5, ..of.clone() }.needs();
        let hdr_6x = Wish { generated: 5, hdr: true, ..of.clone() }.needs();
        assert!(sdr_6x >= of.needs() + 500 && hdr_6x >= sdr_6x + 1_024, "2x={} 6x={sdr_6x} hdr6x={hdr_6x}", of.needs());
        // However far a row goes: the engine's own budget holds what is streamed.
        assert_eq!(Wish { farther: 99.0, ..of.clone() }.needs(), Wish { farther: 6.0, ..of }.needs());
    }

    #[test]
    fn a_six_gb_card_warns_only_when_a_choice_makes_it_worse() {
        let base = baseline_small();
        let room_6gb = 5_200;
        let room_8gb = 7_300;
        // Browsing rows or picking the same / a lighter option on 6 GB gives no warning.
        assert_eq!(for_choice(base, base, room_6gb), None);
        assert_eq!(for_choice(base + 400, base, room_6gb), None);
        // Raising memory use above now on 6 GB warns.
        assert_eq!(for_choice(base, base + 400, room_6gb), Some(Fit::Over));
        // Row tags stay off on 6 GB defaults, and appear once settings rise above baseline.
        assert!(!is_over(base, room_6gb) && is_over(base + 400, room_6gb));
        // 8 GB and larger cards keep ordinary fit behavior (no suppression when already over).
        assert_eq!(for_choice(8_000, 8_000, room_8gb), Some(Fit::Over));
        assert!(is_over(8_000, room_8gb));
        // Supersampling respects shape() limits (4K + 2x stays 4K, 1440p + 32:9 widens to 5120x1440).
        assert_eq!(crate::settings::shape::shape((3840, 2160), 0, 2.0, false).0.output, (3840, 2160));
        assert_eq!(crate::settings::shape::shape((2560, 1440), 3, 0.0, false).0.output, (5120, 1440));
    }

    #[test]
    fn it_reckons_nat70_and_ultrawide_overflow_logs() {
        let base = Wish { out: (2560, 1440), part: 2.0 / 3.0, series_s: false, rays: true, reconstruction: false, generated: 0, sharper: false, coarser: 0, coarser_nearest: None, coarser_near: None, farther: 0.0, hdr: false, upscaled: true, crisp_shadows_mb: 0 };
        let sq = Wish { series_s: true, ..base.clone() };
        let xp = Wish { part: 0.5, ..base.clone() };
        let xq_nort = Wish { rays: false, ..base.clone() };
        let xq = base.clone();
        let uw_dlaa = Wish { out: (3440, 1440), part: 1.0, ..base.clone() };
        let uw_qual = Wish { out: (3440, 1440), part: 2.0 / 3.0, ..base };
        for (wish, [middle, highest]) in [
            (sq, [6864, 7340]),
            (xp, [7190, 7746]),
            (xq_nort, [6858, 7126]),
            (xq.clone(), [7827, 8188]),
            (uw_dlaa.clone(), [10363, 11294]),
        ] {
            let needs = wish.needs();
            assert!((middle..=highest + highest / 25).contains(&needs), "{wish:?}: {needs}, {middle} to {highest}");
        }
        // RTX 4070 12 GB (10,698 MiB): 1440p Quality X+RT and 3440x1440 Quality X+RT stay completely clean.
        assert_eq!([fit(xq.needs(), 10_698), fit(uw_qual.needs(), 10_698)], [None; 2]);
        // 12 GB cards (10,600..11,242 MiB): 3440x1440 DLAA X+RT overflowed in 36 min and now warns Over across 12 GB budgets.
        assert_eq!([fit(uw_dlaa.needs(), 10_600), fit(uw_dlaa.needs(), 10_936), fit(uw_dlaa.needs(), 11_242)], [Some(Fit::Over); 3]);
        assert_eq!(best_tip(&uw_dlaa), Some(Tip::Quality));
        // With the external upscaler off, best_tip does not advise changing the disabled DLSS/FSR4 mode row.
        assert_eq!(best_tip(&Wish { upscaled: false, ..uw_dlaa.clone() }), Some(Tip::Resolution));
        // Turning rays off at 3440x1440 DLAA fits 10,936 MiB cleanly.
        assert_eq!(fit(Wish { rays: false, ..uw_dlaa }.needs(), 10_936), None);
    }

    /// An RTX 5060 Ti of 8 GB, 7,075 MiB for the game: 6,637 to 6,770 MiB in use for minutes without generated pictures (now and then 7,000 and more), and 7,300
    /// to 7,750 with them, when Windows moved 250 to 600 MiB out.
    #[test]
    fn generated_pictures_do_not_fit_an_8_gb_card_at_1440p_with_rays() {
        let of = Wish { out: (2560, 1440), part: 0.5813, series_s: true, rays: true, reconstruction: true, generated: 0, sharper: true, coarser: 0, coarser_nearest: None, coarser_near: None, farther: 0.0, hdr: false, upscaled: true, crisp_shadows_mb: 0 };
        let with = Wish { generated: 1, ..of.clone() };
        assert!((6_637..=7_000).contains(&of.needs()) && (7_200..=7_750).contains(&with.needs()), "{} {}", of.needs(), with.needs());
        assert_eq!([fit(of.needs(), 7_075), fit(with.needs(), 7_075)], [Some(Fit::Close), Some(Fit::Over)]);
        // Without rays they do.
        assert_ne!(fit(Wish { rays: false, reconstruction: false, ..with }.needs(), 7_075), Some(Fit::Over));
    }

    #[test]
    fn best_tip_picks_the_single_biggest_saving() {
        let [small, _, quality_4k, dlaa_4k] = runs();
        assert_eq!(best_tip(&dlaa_4k), Some(Tip::Quality));
        assert_eq!(best_tip(&quality_4k), Some(Tip::Resolution));
        assert_eq!(best_tip(&small), Some(Tip::Rays));
        assert_eq!(best_tip(&Wish { rays: false, ..small }), Some(Tip::Textures));
    }

    #[test]
    fn best_fg_tip_handles_native_quality_low_textures_and_series_s() {
        let [small, _, quality_4k, dlaa_4k] = runs();
        // Native/DLAA and Ultra Quality at 4K both point to Quality; already-Quality at 4K points to Resolution.
        assert_eq!(best_fg_tip(&dlaa_4k), Some(Tip::Quality));
        assert_eq!(best_fg_tip(&Wish { part: 0.77, ..dlaa_4k.clone() }), Some(Tip::Quality));
        assert_eq!(best_fg_tip(&quality_4k), Some(Tip::Resolution));
        // Already low textures at 1080p without rays suggests Series S on Series X, and omits bogus tips when already on Series S.
        let low_1080_x = Wish { out: (1920, 1080), part: 2.0 / 3.0, series_s: false, rays: false, reconstruction: false, generated: 1, coarser: 1, ..small.clone() };
        assert_eq!(best_fg_tip(&low_1080_x), Some(Tip::Console));
        let low_1080_s = Wish { series_s: true, ..low_1080_x };
        assert_eq!(best_fg_tip(&low_1080_s), None);
        // Never recommends turning Frame Generation off while FG is already resting.
        assert_ne!(best_fg_tip(&Wish { generated: 5, hdr: true, ..low_1080_s }), Some(Tip::FrameGen));
    }

    #[test]
    fn the_line_says_about_and_has_both_numbers() {
        i18n::initialize(Some("en"));
        for fit in [Fit::Over, Fit::Close] {
            let line = says(fit, 15_227, 14_992, Some(Tip::Quality));
            assert!(line.contains("about 14.9 GB") && line.contains("14.6") && line.contains("Quality"), "{line}");
        }
        assert!(i18n::lookup("advice.memory.head").is_some());
        for tip in [Tip::Quality, Tip::Resolution, Tip::Rays, Tip::Textures, Tip::FrameGen, Tip::Console] {
            assert!(i18n::lookup(tip.key()).is_some(), "{tip:?}");
        }
        assert!(i18n::lookup("look.fits.tip.native_rays").is_some());
    }

    #[test]
    fn native_dlaa_with_rays_at_five_million_pixels_warns_on_12gb_cards() {
        i18n::initialize(Some("en"));
        let uw_dlaa = Wish {
            out: (3440, 1440),
            part: 1.0,
            series_s: false,
            rays: true,
            reconstruction: false,
            generated: 0,
            sharper: false,
            coarser: 0,
            coarser_nearest: None,
            coarser_near: None,
            farther: 0.0,
            hdr: false,
            upscaled: true,
            crisp_shadows_mb: 0,
        };
        // RTX 5070 12 GB (10,996 MiB Over, 11,300 MiB Close): both fire start_notice and name DLSS/FSR4 Quality/Balanced and Ray tracing.
        for (room, expected) in [(10_996, Fit::Over), (11_300, Fit::Close)] {
            assert!(heavy_native_rays(&uw_dlaa, room), "room={room}");
            assert_eq!(notice_fit(&uw_dlaa, room), Some(expected), "room={room}");
            let line = says_for(&uw_dlaa, expected, uw_dlaa.needs(), room);
            assert!(line.contains("Quality or Balanced") && line.contains("Ray tracing"), "{line}");
        }
        // Native scale 1.0 without external upscaler still gives the Native/DLAA + rays guidance.
        let uw_no_upscaler = Wish { upscaled: false, ..uw_dlaa.clone() };
        assert_eq!(tip_key_for(&uw_no_upscaler, 10_996, Tip::Resolution), "look.fits.tip.native_rays");
        // Does not fire when already using Quality, without rays, below 4.5M drawn pixels, or on 16 GB+ cards.
        let cases = [
            (Wish { part: 2.0 / 3.0, ..uw_dlaa.clone() }, 10_996, "quality"),
            (Wish { rays: false, ..uw_dlaa.clone() }, 10_996, "no rays"),
            (Wish { out: (2560, 1440), ..uw_dlaa.clone() }, 10_996, "1440p native (3.69M px)"),
            (uw_dlaa.clone(), 14_992, "16 GB card"),
            (uw_dlaa, 0, "unknown budget"),
        ];
        for (wish, room, label) in cases {
            assert!(!heavy_native_rays(&wish, room), "{label}");
        }
    }

    #[test]
    fn texture_zone_overrides_raise_vram_only_when_finer_than_texture_quality() {
        let base_full = runs()[0].clone();
        let base_2 = Wish { coarser: 2, ..base_full.clone() };
        // Default (None, None) matches plain Texture quality, and overrides coarser than Texture quality clamp to it.
        assert_eq!(Wish { coarser_nearest: Some(2), coarser_near: Some(2), ..base_full.clone() }.needs(), base_full.needs());
        assert_eq!(Wish { coarser_nearest: Some(2), coarser_near: Some(2), ..base_2.clone() }.needs(), base_2.needs());
        // Keeping Nearest full (or Near 1 down) on Base=2 down sits strictly between Base=2 down and Full.
        let nearest_full = Wish { coarser_nearest: Some(0), ..base_2.clone() }.needs();
        let nearest_full_near_1 = Wish { coarser_nearest: Some(0), coarser_near: Some(1), ..base_2.clone() }.needs();
        assert!(base_2.needs() < nearest_full && nearest_full < nearest_full_near_1 && nearest_full_near_1 < base_full.needs());
    }
}
