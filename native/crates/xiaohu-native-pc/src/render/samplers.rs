//! The engine's samplers (`docs/PC_RENDER.md`, "The device").
//!
//! It describes one in the console's words, which name the fields of the card there, and has 16 bytes for it, into which a description of the PC's
//! does not fit. So what is written there is a number: which one of those made so far it is.
use std::sync::{Mutex, OnceLock, PoisonError};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use xiaohu_native_game::settings::{MIP_AUTO, MIP_AUTO_SOFT, MIP_NONE};
use windows::Win32::Graphics::Direct3D12::*;

use super::records::Numbers;
use super::textures::as_desc;

const TAG: u32 = u32::from_le_bytes(*b"smPC");
/// Room for as many as differ. (The engine has 128 at a time.)
const ROOM: usize = 4096;

/// A sampler's record: ours, the number of what it is, the number of what it is without what the engine adds for its upscaler plus one when that goes by
/// the size that is drawn ([`follows`]), and the number of its engine-own origin plus one when live parts may rewrite it ([`Self::has_parts`]).
pub(super) type Record = [u32; 4];
/// `D3D12_SAMPLER_DESC` as words.
pub(super) type Desc = [u32; 13];
/// Which live parts work just now, a bit for each ([`Samplers::live`]).
pub(super) const CAP: u8 = 1;
pub(super) const CALM: u8 = 2;
pub(super) const SEEN: u8 = 4;
pub(super) const SPEED: u8 = 8;
pub(super) const NATIVE: u8 = 16;
pub(super) const SPEED_FREE: u8 = 32;
/// The engine's un-sharpened `D3D12_SAMPLER_DESC` words plus the bits of its upscaler bias word (`described[12]`).
type Origin = [u32; 14];

pub(super) struct Samplers {
    numbers: Numbers<Desc>,
    /// Engine-own origins when live parts (`ANISO_CAP`, `CALM_MIP`, `ANISO_SEEN`, `ANISO_AT_SPEED` or `NATIVE_SAMPLERS`) are in place; `None` otherwise so default runs allocate nothing.
    origins: Option<Numbers<Origin>>,
    /// Texels an anisotropic sampler takes at least, and whether those that only mix two levels become such ones.
    finer: (u32, bool),
    /// What the player wants added to the level they read, in place of what the engine adds for its upscaler. `None`: the engine's own.
    bias: fn() -> Option<f32>,
    /// Whether they can be made anew for another size that is drawn ([`Self::again`]).
    follows: bool,
    /// How many levels less fine than the engine wants the textures are read for its upscaler ([`calmer`]).
    calm: fn() -> f32,
    /// Live cap on anisotropic filtering while `ANISO_CAP` works (`None`: part not in place; `Some(0)`: engine's own without forced sharpening).
    aniso_cap: Option<u32>,
    /// Live mip softening while `CALM_MIP` works (`0.0`: part not in place).
    calm_mip: f32,
    /// Only what reads surfaces has the many samples while `ANISO_SEEN` works (`None`: part not in place).
    seen: Option<Seen>,
    /// Live cap on anisotropic filtering while moving at driving speed (`ANISO_AT_SPEED`; `None`: part not in place).
    aniso_speed: Option<u32>,
    /// Live native-size sampler policy (`NATIVE_SAMPLERS`; `None`: part not in place).
    native: Option<NativeConfig>,
    /// Standalone driving-speed sampler policy (`ANISO_SPEED_FREE`; `None`: part not in place).
    speed_free: Option<SpeedFreeConfig>,
}

/// What the part `ANISO_SEEN` goes by.
pub(super) struct Seen {
    /// Whether the engine marks the samplers of its materials in this run: only for an upscaler ([`for_its_upscaler`]).
    marks: bool,
    /// Places whose samplers are the title's own whatever they are (`XIAOHU_NATIVE_ANISO_SEEN_BUT`).
    but: Vec<u32>,
}

impl Samplers {
    pub(super) fn new() -> Samplers {
        let aniso_cap = aniso_cap_wanted();
        let calm_mip = calm_mip_wanted();
        let seen = aniso_seen_wanted();
        let aniso_speed = aniso_speed_wanted();
        let native = native_wanted();
        let speed_free = speed_free_wanted();
        let origins = (aniso_cap.is_some() || calm_mip > 0.0 || seen.is_some() || aniso_speed.is_some() || native.is_some() || speed_free.is_some()).then(|| Numbers::new(ROOM));
        Samplers { numbers: Numbers::new(ROOM), origins, finer: finer(), bias, follows: follows(), calm, aniso_cap, calm_mip, seen, aniso_speed, native, speed_free }
    }

    /// With `ANISO_SEEN` in place, for the tests of the heaps.
    #[cfg(test)]
    pub(super) fn for_a_turn() -> Samplers {
        let seen = Some(Seen { marks: true, but: Vec::new() });
        Samplers { numbers: Numbers::new(8), origins: Some(Numbers::new(8)), finer: (16, true), bias: || None, follows: false, calm: || 0.0, aniso_cap: None, calm_mip: 0.0, seen, aniso_speed: None, native: None, speed_free: None }
    }

    /// What the engine keeps for the sampler it describes. `None`: there is no room for another one.
    pub(super) fn record(&self, described: &[u32; 27]) -> Option<Record> {
        let raw = plain(described);
        let d = sharpened(raw, self.finer);
        let second = f32::from_bits(described[12]);
        let (made, goes) = match (self.bias)() {
            Some(bias) => (moved(d, bias), false),
            None => (for_its_upscaler(d, calmer(second, (self.calm)())), self.follows && second.is_finite() && second != 0.0),
        };
        let made = self.numbers.number(&words(&made))?;
        // (Without room for that one it stays as the engine made it.)
        let without = if goes { self.numbers.number(&words(&d)).map_or(0, |n| u32::from(n) + 1) } else { 0 };
        let origin = if let Some(origins) = &self.origins {
            let mut o = [0u32; 14];
            o[..13].copy_from_slice(&words(&raw));
            o[13] = described[12];
            origins.number(&o).map_or(0, |n| u32::from(n) + 1)
        } else {
            0
        };
        Some([TAG, made.into(), without, origin])
    }

    /// Whether any of them can be another when the size changes.
    pub(super) fn follows(&self) -> bool {
        self.follows
    }

    /// Whether live parts (`ANISO_CAP`, `CALM_MIP`, `ANISO_SEEN`, `ANISO_AT_SPEED`) may rewrite samplers on turn boundaries.
    pub(super) fn has_parts(&self) -> bool {
        self.origins.is_some()
    }

    /// Whether speed-adaptive anisotropy (`ANISO_AT_SPEED`) is in place.
    pub(super) fn has_speed(&self) -> bool {
        self.aniso_speed.is_some()
    }

    /// Whether native-size sampler filtering (`NATIVE_SAMPLERS`) is in place.
    pub(super) fn has_native(&self) -> bool {
        self.native.is_some()
    }

    /// Whether standalone speed-adaptive anisotropy (`ANISO_SPEED_FREE`) is in place.
    pub(super) fn has_speed_free(&self) -> bool {
        self.speed_free.is_some()
    }

    /// How `NATIVE_SAMPLERS` classifies `r` at live `part`: `(reverted_non_surface, capped_surface, calmed_mip)`.
    pub(super) fn native_effect(&self, r: &Record, part: Option<f32>) -> (bool, bool, bool) {
        let Some(cfg) = self.native else {
            return (false, false, false);
        };
        let Some((raw, second)) = (r[0] == TAG).then(|| self.origin(r)).flatten() else {
            return (false, false, false);
        };
        let base = sharpened(raw, self.finer);
        let reverted = !is_surface(&raw, second, cfg.marks) && (base.Filter != raw.Filter || base.MaxAnisotropy != raw.MaxAnisotropy);
        let capped_surf = !reverted && {
            let d = capped(raw, cfg.aniso, self.finer);
            d.Filter != base.Filter || d.MaxAnisotropy < base.MaxAnisotropy
        };
        let eff_second = if self.follows && second.is_finite() && second != 0.0 { part.map_or(second, second_at) } else { second };
        let native_scale = part.or(cfg.start_part).is_some_and(|p| p >= NATIVE_SCALE_MIN);
        let calmed = (self.bias)().is_none() && cfg.calm > 0.0 && native_scale && calmer(eff_second, cfg.calm) > eff_second;
        (reverted, capped_surf, calmed)
    }

    /// Whether samplers need to be tracked by slot for live updates (either size changes or live parts).
    pub(super) fn has_live(&self) -> bool {
        self.follows || self.has_parts()
    }

    /// What a record's sampler is while `part` of the output's width is drawn. `None`: the same at every size.
    pub(super) fn again(&self, r: &Record, part: f32) -> Option<Desc> {
        let without = r[2].checked_sub(1).filter(|_| r[0] == TAG)?;
        let d: D3D12_SAMPLER_DESC = as_desc(self.numbers.at(without as usize)?);
        Some(words(&for_its_upscaler(d, calmer(second_at(part), (self.calm)()))))
    }

    /// What the engine described for a record, and its second number. (Only where live parts are in place.)
    fn origin(&self, r: &Record) -> Option<(D3D12_SAMPLER_DESC, f32)> {
        let o = self.origins.as_ref()?.at(r[3].checked_sub(1).filter(|_| r[0] == TAG)? as usize)?;
        Some((as_desc::<_, 13>(o[..13].try_into().ok()?), f32::from_bits(o[13])))
    }

    /// For the log: what the sampler in place `slot` is, and whether it keeps the many samples. `None`: `ANISO_SEEN` is not in place.
    pub(super) fn says(&self, slot: u32, r: &Record) -> Option<String> {
        let seen = self.seen.as_ref()?;
        let (d, second) = self.origin(r)?;
        let keeps = match (sharpened(d, self.finer).MaxAnisotropy > d.MaxAnisotropy, seen.keeps(slot, &d, second)) {
            (false, _) => "never had more",
            (true, true) => "keeps them",
            (true, false) => "goes back",
        };
        Some(format!(
            "sampler {slot}: filter {:#x}, edges {} {} {}, {} samples, levels {} to {} and {:+.2}, second number {second:.3}: {keeps}",
            d.Filter.0, d.AddressU.0, d.AddressV.0, d.AddressW.0, d.MaxAnisotropy, d.MinLOD, d.MaxLOD, d.MipLODBias
        ))
    }

    /// What a record's sampler is in place `slot` for live `part` (if size changed) while the parts of `on` work ([`CAP`], [`CALM`], [`SEEN`], [`SPEED`], [`NATIVE`]).
    /// `None`: this record has no live rewrite for the given state.
    pub(super) fn live(&self, slot: u32, r: &Record, part: Option<f32>, on: u8) -> Option<Desc> {
        if r[0] != TAG {
            return None;
        }
        if let Some((raw, second)) = self.origin(r) {
            let native = self.native.filter(|_| on & NATIVE != 0);
            let speed_free = self.speed_free.filter(|_| on & SPEED_FREE != 0);
            let back = (on & SEEN != 0 && self.seen.as_ref().is_some_and(|seen| !seen.keeps(slot, &raw, second)))
                || native.is_some_and(|cfg| !is_surface(&raw, second, cfg.marks))
                || speed_free.is_some_and(|cfg| !is_surface(&raw, second, cfg.marks));
            let finer = if back { (0, false) } else { self.finer };
            let cap = [
                self.aniso_cap.filter(|_| on & CAP != 0),
                self.aniso_speed.filter(|_| on & SPEED != 0),
                native.map(|cfg| cfg.aniso),
                speed_free.map(|cfg| cfg.cap),
            ]
            .into_iter()
            .flatten()
            .min();
            let d = match cap {
                Some(cap) => capped(raw, cap, finer),
                None => sharpened(raw, finer),
            };
            let eff_second = if self.follows && second.is_finite() && second != 0.0 { part.map_or(second, second_at) } else { second };
            let base_calm = (self.calm)();
            let native_calm = native
                .filter(|cfg| cfg.calm > 0.0 && part.or(cfg.start_part).is_some_and(|p| p >= NATIVE_SCALE_MIN))
                .map_or(0.0, |cfg| cfg.calm);
            let eff_calm = base_calm
                .max(if on & CALM != 0 && self.calm_mip > 0.0 { self.calm_mip } else { 0.0 })
                .max(native_calm);
            let out = match (self.bias)() {
                Some(bias) => moved(d, bias),
                None => for_its_upscaler(d, calmer(eff_second, eff_calm)),
            };
            return Some(words(&out));
        }
        part.and_then(|p| self.again(r, p))
    }

    /// What a record says.
    pub(super) fn read(&self, r: &Record) -> Option<&Desc> {
        (r[0] == TAG).then(|| self.numbers.at(r[1] as usize)).flatten()
    }
}

fn words(d: &D3D12_SAMPLER_DESC) -> Desc {
    // SAFETY: 52 bytes of numbers.
    unsafe { (&raw const *d).cast::<Desc>().read() }
}

/// `XIAOHU_NATIVE_LIVE_MIP_BIAS=1`: the textures' levels go with the size that is drawn when the player changes it. The engine makes its samplers once, as it
/// starts; without this those for DLSS at two thirds stay at native size too, where they are a level and a half too fine and shimmer.
fn follows() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_native_core::switch::on("XIAOHU_NATIVE_LIVE_MIP_BIAS"))
}

/// The engine's second number ([`for_its_upscaler`]) as it would be after a start with `part` of the output's width drawn.
fn second_at(part: f32) -> f32 {
    if part > 0.0 && part < 0.999 { part.log2() - 1.0 } else { 0.0 }
}

/// `XIAOHU_NATIVE_CALM_TEXTURES=1` (half a level) or `=<0 to 1>`: with an upscaler the textures are read so much less fine than the engine wants it, against
/// waves and glitter on asphalt, cloth, leaves and fences while the camera moves. NVIDIA's guide for DLSS (3.5) allows for it: from `log2(drawn / output) - 1`,
/// which is the engine's, up to `log2(drawn / output)`. Not with rays: what lights that which a ray hits takes glass for solid where the level is too coarse
/// ([`for_its_upscaler`]).
fn calm() -> f32 {
    static SAID: OnceLock<f32> = OnceLock::new();
    *SAID.get_or_init(|| {
        const NAME: &str = "XIAOHU_NATIVE_CALM_TEXTURES";
        let wanted = std::env::var(NAME).map_or(0.0, |v| calm_of(&v));
        if wanted == 0.0 {
            return 0.0;
        }
        if super::light::wanted() {
            tracing::info!("PC renderer: {NAME} is not used with ray tracing: windows would be solid to the rays");
            return 0.0;
        }
        tracing::info!("PC renderer: textures are read {wanted:.2} of a level less fine than the engine wants it for an upscaler ({NAME})");
        wanted
    })
}

fn calm_of(said: &str) -> f32 {
    match said.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => 0.5,
        number => number.parse::<f32>().ok().filter(|n| n.is_finite()).map_or(0.0, |n| n.clamp(0.0, 1.0)),
    }
}

/// The engine's second number, `calm` levels less fine, and never coarser than without an upscaler.
fn calmer(second: f32, calm: f32) -> f32 {
    if calm > 0.0 && second < 0.0 && second.is_finite() { (second + calm).min(0.0) } else { second }
}

/// `XIAOHU_NATIVE_ANISO`: 16 texels unless it says otherwise (0: as the engine wants it, which is one). `XIAOHU_NATIVE_ANISO_ALL=0`: only for the samplers that ask for
/// several themselves. (The engine has the writing on trucks and the like read by others: seen from the side it was a smear with 16 texels, too.)
fn finer() -> (u32, bool) {
    static SAID: OnceLock<(u32, bool)> = OnceLock::new();
    *SAID.get_or_init(|| {
        let var = |name| std::env::var(name).ok();
        let texels = var("XIAOHU_NATIVE_ANISO").and_then(|v| v.trim().parse::<u32>().ok()).map_or(16, |n| n.min(16));
        (texels, var("XIAOHU_NATIVE_ANISO_ALL").is_none_or(|v| v.trim() != "0"))
    })
}

/// What the player wants added to the level of every sampler of surfaces, the bits of it ([`xiaohu_native_game::settings::Target::MipBias`]).
static BIAS: AtomicU32 = AtomicU32::new(0);

/// Counts for the samplers the engine makes from then on, which it does as it starts.
pub(crate) fn set_bias(bias: Option<f64>) {
    BIAS.store((bias.unwrap_or(0.0) as f32).to_bits(), Relaxed);
}

fn bias() -> Option<f32> {
    let wanted = f32::from_bits(BIAS.load(Relaxed));
    if wanted == 0.0 {
        return None;
    }
    let part = super::upscaler::part();
    let added = added(wanted, part);
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| tracing::info!("PC renderer: {added:+.3} is added to the level of textures (part of the output that is drawn: {part:?})"));
    Some(added)
}

/// `part`: how much of the output's width is drawn for an upscaler of ours. The scene has fewer pixels than the screen then, and textures would be read
/// a level too coarse for it; NVIDIA's guide for DLSS wants one level more on top.
fn added(wanted: f32, part: Option<f32>) -> f32 {
    let coarser = part.filter(|&p| p > 0.0).map(f32::log2);
    match f64::from(wanted) {
        MIP_AUTO => coarser.map_or(0.0, |c| c - 1.0),
        MIP_AUTO_SOFT => coarser.unwrap_or(0.0),
        MIP_NONE => 0.0,
        _ => wanted,
    }
}

/// The engine has a second number to add to a sampler's level (`second`, word 12): `log2(drawn / output) - 1` for those of its materials while an
/// upscaler makes the picture larger, 0 for all others. It asks for more than sharpness: the program that lights what a ray hits takes glass for
/// solid where its texture says so, and a level too coarse knows of no clear glass at all, so that no daylight came through a window.
/// The console's card has it in steps from -2 to 31/16.
fn for_its_upscaler(mut d: D3D12_SAMPLER_DESC, second: f32) -> D3D12_SAMPLER_DESC {
    if second.is_finite() && second != 0.0 {
        d.MipLODBias = (d.MipLODBias + second.clamp(-2.0, 31.0 / 16.0)).clamp(D3D12_MIP_LOD_BIAS_MIN, D3D12_MIP_LOD_BIAS_MAX);
    }
    d
}

/// With `bias` added to the level it reads. (Not where a sampler compares, or takes the least or greatest, or reads one level alone, or mixes no texels:
/// those are for calculations. From Xiaohu Native's `mip_bias.rs`, GPL-3.0-or-later.)
fn moved(mut d: D3D12_SAMPLER_DESC, bias: f32) -> D3D12_SAMPLER_DESC {
    let filter = d.Filter.0;
    let looks = filter >> 7 == 0 && d.ComparisonFunc.0 <= 1 && d.MinLOD < d.MaxLOD && filter & 0x54 != 0;
    if bias != 0.0 && looks {
        d.MipLODBias = (d.MipLODBias + bias).clamp(D3D12_MIP_LOD_BIAS_MIN, D3D12_MIP_LOD_BIAS_MAX);
    }
    d
}

/// The engine's description as the PC has it. Its words: flags; how it mixes texels when it magnifies and when it shrinks (0 not, 1 four of them,
/// 2 and 3 the same with several samples), levels (0: there is only the first, 1 not, 2 two of them) and depth; what it makes of the texels (0 their mix,
/// 1 the least, 2 the greatest); how it goes on past the edges, three words; the least and the greatest level and what is added to it (decimals);
/// another such ([`for_its_upscaler`]); samples; two words on those; the comparison; the colour past the edges, four words; the rest is the console's.
fn plain(w: &[u32; 27]) -> D3D12_SAMPLER_DESC {
    const COMPARES: std::ops::RangeInclusive<u32> = 2..=7;
    let number = |i: usize| f32::from_bits(w[i]);
    let mixes = |f: u32| u32::from(f == 1 || f == 3);
    let several = w[1] >= 2 || w[2] >= 2;
    // (There the instruction says that it compares, and the sampler only how. Here a sampler that compares is another one.)
    let makes = match w[5] {
        1 => 2,
        2 => 3,
        _ => u32::from(COMPARES.contains(&w[16])),
    };
    let filter = if several { 0x55 } else { mixes(w[2]) << 4 | mixes(w[1]) << 2 | u32::from(w[3] == 2) };
    let past = |i: usize| D3D12_TEXTURE_ADDRESS_MODE(w[i] as i32);
    D3D12_SAMPLER_DESC {
        Filter: D3D12_FILTER((makes << 7 | filter) as i32),
        AddressU: past(6),
        AddressV: past(7),
        AddressW: past(8),
        MipLODBias: number(11),
        MaxAnisotropy: if several { w[13].clamp(1, 16) } else { 1 },
        ComparisonFunc: D3D12_COMPARISON_FUNC(w[16].max(1) as i32),
        BorderColor: [17, 18, 19, 20].map(number),
        MinLOD: number(9),
        MaxLOD: number(if w[3] == 0 { 9 } else { 10 }),
    }
}

/// `XIAOHU_NATIVE_ANISO_CAP=1` (part `aniso_cap`, off by default): caps anisotropic filtering on dynamic samplers at `XIAOHU_NATIVE_ANISO_CAP_MAX`
/// (default 4; 0 restores the engine's own un-sharpened samplers; 1 drops anisotropic filtering to trilinear). Takes turns live in one run.
fn aniso_cap_wanted() -> Option<u32> {
    if !crate::engine::parts::ANISO_CAP.wanted() {
        return None;
    }
    let cap = aniso_cap_of(std::env::var("XIAOHU_NATIVE_ANISO_CAP_MAX").ok().as_deref());
    let desc = match cap {
        0 => "dynamic samplers keep the engine's own filtering without forced anisotropy".to_owned(),
        1 => "dynamic samplers drop anisotropic filtering to trilinear".to_owned(),
        n => format!("dynamic samplers cap anisotropic filtering at {n}x (XIAOHU_NATIVE_ANISO_CAP_MAX)"),
    };
    crate::engine::parts::ANISO_CAP.is_there(&desc);
    Some(cap)
}

fn aniso_cap_of(said: Option<&str>) -> u32 {
    said.and_then(|s| s.trim().parse::<u32>().ok()).map_or(4, |n| n.min(16))
}

/// Default camera speed (m/s) above which `ANISO_AT_SPEED` caps dynamic samplers, and what is left out at speed begins to be (47 km/h; at 32 it was seen to change).
const SPEED_ON_DEFAULT: f32 = 13.0;
/// Default camera speed (m/s) below which `ANISO_AT_SPEED` restores baseline filtering (29 km/h).
const SPEED_OFF_DEFAULT: f32 = 8.0;
/// Dwell time before engaging or releasing the speed cap, so brief bumps or flicks do not flip heaps.
const SPEED_HOLD: Duration = Duration::from_millis(250);
/// EMA time constants (seconds) for smoothing camera speed: slower rising to ignore bumps, quicker falling so a crash stop clears rests promptly.
const SPEED_TAU: f32 = 0.15;
const SPEED_TAU_DOWN: f32 = 0.04;
/// Longest frame gap (seconds) treated as continuous motion; pauses/loads reset to sharp.
const SPEED_MAX_DT: f32 = 0.5;
/// Single-frame jump (metres) or implausible speed (m/s) treated as a camera cut or teleport; resets to sharp.
const SPEED_CUT_JUMP: f32 = 100.0;
const SPEED_MAX_REAL: f32 = 200.0;
/// Max 3rd-person orbit boom radius (metres) subtracted against angular velocity so spinning the camera while standing never triggers the cap.
const SPEED_ORBIT_ARM: f32 = 4.0;

#[derive(Clone, Copy, Debug, PartialEq)]
struct SpeedConfig {
    cap: u32,
    on: f32,
    off: f32,
}

impl SpeedConfig {
    fn parse(cap: Option<&str>, on: Option<&str>, off: Option<&str>) -> SpeedConfig {
        let cap = aniso_cap_of(cap);
        let on = on.and_then(|s| s.trim().parse::<f32>().ok()).filter(|v| v.is_finite() && *v > 0.0).map_or(SPEED_ON_DEFAULT, |v| v.clamp(1.0, 80.0));
        let max_off = on * 0.75;
        let off = off
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite() && *v >= 0.0)
            .map_or(SPEED_OFF_DEFAULT.min(max_off), |v| v.clamp(0.0, max_off));
        SpeedConfig { cap, on, off }
    }
}

#[derive(Default)]
struct SpeedState {
    prev: Option<([f32; 3], [f32; 3], Instant)>,
    ema: f32,
    fast: bool,
    pending: Option<Instant>,
}

impl SpeedState {
    fn reset(&mut self, prev: Option<([f32; 3], [f32; 3], Instant)>) -> bool {
        self.prev = prev;
        self.ema = 0.0;
        self.pending = None;
        let was = self.fast;
        self.fast = false;
        was
    }

    /// Advances camera speed estimation by one frame. Returns `(fast_now, engaged, restored, ema)`.
    fn step(&mut self, stance: Option<([f32; 3], [f32; 3], f32)>, now: Instant, cfg: SpeedConfig) -> (bool, bool, bool, f32) {
        let Some((back, place, _fov)) = stance else {
            let restored = self.reset(None);
            return (false, false, restored, 0.0);
        };
        let Some((prev_back, prev_place, prev_t)) = self.prev else {
            self.prev = Some((back, place, now));
            return (self.fast, false, false, self.ema);
        };
        let dt = now.saturating_duration_since(prev_t).as_secs_f32();
        if dt < 1e-4 {
            return (self.fast, false, false, self.ema);
        }
        if dt > SPEED_MAX_DT {
            let restored = self.reset(Some((back, place, now)));
            return (false, false, restored, 0.0);
        }
        let dx = place[0] - prev_place[0];
        let dy = place[1] - prev_place[1];
        let dz = place[2] - prev_place[2];
        let dist = (dx * dx + dy * dy + dz * dz).sqrt();
        let raw_speed = dist / dt;
        if !dist.is_finite() || !raw_speed.is_finite() || dist > SPEED_CUT_JUMP || raw_speed > SPEED_MAX_REAL {
            let restored = self.reset(Some((back, place, now)));
            return (false, false, restored, 0.0);
        }
        let len_a = (back[0] * back[0] + back[1] * back[1] + back[2] * back[2]).sqrt();
        let len_b = (prev_back[0] * prev_back[0] + prev_back[1] * prev_back[1] + prev_back[2] * prev_back[2]).sqrt();
        let turn_rate = if len_a > 1e-4 && len_b > 1e-4 {
            let dot = (back[0] * prev_back[0] + back[1] * prev_back[1] + back[2] * prev_back[2]) / (len_a * len_b);
            dot.clamp(-1.0, 1.0).acos() / dt
        } else {
            0.0
        };
        let speed = (raw_speed - SPEED_ORBIT_ARM * turn_rate).max(0.0);
        let tau = if speed < self.ema { SPEED_TAU_DOWN } else { SPEED_TAU };
        let alpha = (dt / (tau + dt)).clamp(0.0, 1.0);
        self.ema += alpha * (speed - self.ema);
        let was = self.fast;
        if !self.fast {
            if self.ema >= cfg.on {
                if now.saturating_duration_since(*self.pending.get_or_insert(now)) >= SPEED_HOLD {
                    self.fast = true;
                    self.pending = None;
                }
            } else {
                self.pending = None;
            }
        } else if self.ema <= cfg.off {
            if now.saturating_duration_since(*self.pending.get_or_insert(now)) >= SPEED_HOLD {
                self.fast = false;
                self.pending = None;
            }
        } else {
            self.pending = None;
        }
        self.prev = Some((back, place, now));
        (self.fast, !was && self.fast, was && !self.fast, self.ema)
    }
}

static SPEED_CFG: OnceLock<SpeedConfig> = OnceLock::new();
static SPEED_STATE: Mutex<SpeedState> = Mutex::new(SpeedState { prev: None, ema: 0.0, fast: false, pending: None });
static SPEED_FAST: AtomicBool = AtomicBool::new(false);
static SPEED_LAST_TENTHS: AtomicU32 = AtomicU32::new(0);
static SPEED_EMA_BITS: AtomicU32 = AtomicU32::new(0);
static SPEED_CAPPED: AtomicU64 = AtomicU64::new(0);
static SPEED_CAPPED_TOTAL: AtomicU64 = AtomicU64::new(0);
static SPEED_FRAMES: AtomicU64 = AtomicU64::new(0);
static SPEED_FRAMES_TOTAL: AtomicU64 = AtomicU64::new(0);
static SPEED_ENGAGED: AtomicU64 = AtomicU64::new(0);
static SPEED_RESTORED: AtomicU64 = AtomicU64::new(0);

/// `XIAOHU_NATIVE_ANISO_AT_SPEED=1` (part `aniso_at_speed`, off by default): keeps full baseline anisotropy while standing or moving slowly,
/// and caps dynamic samplers at `XIAOHU_NATIVE_ANISO_SPEED_MAX` (default 4) while camera speed is at or above `XIAOHU_NATIVE_ANISO_SPEED_ON`
/// (default 13.0 m/s), restoring at or below `XIAOHU_NATIVE_ANISO_SPEED_OFF` (default 8.0 m/s). Takes turns live without stalls or a new pack.
fn aniso_speed_wanted() -> Option<u32> {
    use crate::engine::parts::{ANISO_AT_SPEED, ANISO_CAP};
    if !ANISO_AT_SPEED.wanted() {
        return None;
    }
    // (By itself only where "Extra fps" holds the filtering down already: who chose 16 times, or has that step off, keeps it at any speed.)
    if std::env::var_os("XIAOHU_NATIVE_ANISO_AT_SPEED").is_none() && !ANISO_AT_SPEED.turns() && !ANISO_CAP.wanted() {
        return None;
    }
    let var = |name| std::env::var(name).ok();
    let cfg = SpeedConfig::parse(
        var("XIAOHU_NATIVE_ANISO_SPEED_MAX").as_deref(),
        var("XIAOHU_NATIVE_ANISO_SPEED_ON").as_deref(),
        var("XIAOHU_NATIVE_ANISO_SPEED_OFF").as_deref(),
    );
    let _ = SPEED_CFG.set(cfg);
    crate::engine::parts::ANISO_AT_SPEED.is_there(&format!(
        "dynamic samplers cap anisotropic filtering at {}x at >= {:.1} m/s (back at <= {:.1} m/s; XIAOHU_NATIVE_ANISO_SPEED_MAX, _ON, _OFF)",
        cfg.cap, cfg.on, cfg.off
    ));
    Some(cfg.cap)
}

/// Clears camera stance while Photo Mode, cutscenes or aiming are active.
fn guarded_stance(stance: Option<([f32; 3], [f32; 3], f32)>, guarded: bool) -> Option<([f32; 3], [f32; 3], f32)> {
    (!guarded).then_some(stance).flatten()
}

/// Whether any speed-gated part that shares V04's camera-speed estimate wants it ticked each frame.
pub(super) fn tracks_speed() -> bool {
    static EXTRA: OnceLock<bool> = OnceLock::new();
    let extra = *EXTRA.get_or_init(|| {
        crate::engine::parts::SMALL_PARTS_AT_SPEED.wanted()
            || crate::engine::parts::MIRROR_DECALS_AT_SPEED.wanted()
            || crate::engine::parts::POST_AT_SPEED.wanted()
            || crate::engine::parts::MIRROR_DRY_AT_SPEED.wanted()
            || crate::engine::parts::MIRROR_TURN.wanted()
            || crate::engine::parts::MIRROR_WIDE.wanted()
            || crate::engine::parts::GATHER_PACE.wanted()
            || crate::engine::parts::ANISO_SPEED_FREE.wanted()
    });
    SPEED_CFG.get().is_some()
        || crate::engine::parts::MOTION_REST.is_in_place()
        || crate::engine::parts::BODY_AT_SPEED.is_in_place()
        || crate::engine::parts::CARS_AT_SPEED.is_in_place()
        || crate::engine::parts::DAY_LAMPS_AT_SPEED.is_in_place()
        || crate::engine::parts::FACES_AT_SPEED.is_in_place()
        || crate::engine::parts::GATHER_DRIVE.is_in_place()
        || crate::engine::parts::MIRROR_DRIVE.is_in_place()
        || crate::engine::parts::FOG_DRIVE.is_in_place()
        || crate::engine::parts::CASCADE_SPEED.is_in_place()
        || crate::engine::parts::SMALL_CULL_AT_SPEED.is_in_place()
        || crate::engine::parts::DETAIL_AT_SPEED.is_in_place()
        || crate::engine::parts::TREES_AT_SPEED.is_in_place()
        || extra
}

/// Updates the shared camera-speed estimate once per frame when any speed-gated part is active.
pub(super) fn frame() {
    let cfg = SPEED_CFG.get().copied();
    if !tracks_speed() {
        return;
    }
    let guarded = crate::script_watch::cutscene_plays()
        || crate::engine::is_looked_at_closely()
        || crate::engine::is_aiming();
    let stance = guarded_stance(crate::engine::camera_place::stance_now(), guarded);
    let eff = cfg.unwrap_or(SpeedConfig { cap: 4, on: SPEED_ON_DEFAULT, off: SPEED_OFF_DEFAULT });
    let (fast, engaged, restored, ema) = SPEED_STATE.lock().unwrap_or_else(PoisonError::into_inner).step(stance, Instant::now(), eff);
    SPEED_FAST.store(fast, Relaxed);
    SPEED_EMA_BITS.store(ema.to_bits(), Relaxed);
    if cfg.is_some() {
        SPEED_LAST_TENTHS.store((ema * 10.0).round().clamp(0.0, 9999.0) as u32, Relaxed);
        SPEED_FRAMES.fetch_add(1, Relaxed);
        if fast && crate::engine::parts::ANISO_AT_SPEED.works() {
            SPEED_CAPPED.fetch_add(1, Relaxed);
        }
        if engaged {
            SPEED_ENGAGED.fetch_add(1, Relaxed);
        }
        if restored {
            SPEED_RESTORED.fetch_add(1, Relaxed);
        }
    }
}

/// Whether camera speed is currently in the shared V04 high-speed band (`>= 9 m/s` on, `<= 5 m/s` off, 250 ms dwell).
#[inline]
pub(crate) fn is_fast() -> bool {
    SPEED_FAST.load(Relaxed)
}

/// Shared smoothed camera speed in m/s from V04's speed measure (`0.0` when standing, orbiting on the spot, paused, cut, or guarded).
#[inline]
pub(crate) fn camera_speed_mps() -> f32 {
    f32::from_bits(SPEED_EMA_BITS.load(Relaxed))
}

/// For the periodic log: whether speed-adaptive anisotropy is capping now, current speed, and how many frames it capped.
pub(super) fn speed_line() -> Option<String> {
    let &cfg = SPEED_CFG.get()?;
    let capped = SPEED_CAPPED.swap(0, Relaxed);
    let capped_total = SPEED_CAPPED_TOTAL.fetch_add(capped, Relaxed) + capped;
    let frames = SPEED_FRAMES.swap(0, Relaxed);
    let frames_total = SPEED_FRAMES_TOTAL.fetch_add(frames, Relaxed) + frames;
    let engaged = SPEED_ENGAGED.load(Relaxed);
    let restored = SPEED_RESTORED.load(Relaxed);
    let speed = SPEED_LAST_TENTHS.load(Relaxed) as f32 / 10.0;
    let state = if SPEED_FAST.load(Relaxed) && crate::engine::parts::ANISO_AT_SPEED.works() {
        "capping"
    } else if SPEED_FAST.load(Relaxed) {
        "held"
    } else {
        "idle"
    };
    Some(format!(
        "PC renderer: anisotropy at speed: {state} at {}x ({speed:.1} m/s; on >= {:.1}, off <= {:.1} m/s); {capped}/{frames} frames capped since last line ({capped_total}/{frames_total} in all; {engaged} engaged, {restored} restored)",
        cfg.cap, cfg.on, cfg.off
    ))
}

/// Whether the engine marks material samplers via `described[12]`: only while upscaling (`part < 0.999`), so native-scale `1.0`
/// (DLAA / FSR Native AA, where `second_at(1.0) == 0.0`) never drops unmarked clamped decals or truck writing to 1x trilinear.
fn aniso_seen_marks(part: Option<f32>) -> bool {
    part.is_some_and(|p| p < 0.999)
}

/// `XIAOHU_NATIVE_ANISO_SEEN=1` (part `aniso_seen`, off by default): only samplers that read surfaces get the samples of `XIAOHU_NATIVE_ANISO`
/// ([`Seen::keeps`]), all others are what the title asks for. `XIAOHU_NATIVE_ANISO_SEEN_BUT=<number>[,...]`, for measuring: so are those in these places.
fn aniso_seen_wanted() -> Option<Seen> {
    if !crate::engine::parts::ANISO_SEEN.wanted() {
        return None;
    }
    let marks = aniso_seen_marks(super::upscaler::part());
    let but = places_of(&std::env::var("XIAOHU_NATIVE_ANISO_SEEN_BUT").unwrap_or_default());
    crate::engine::parts::ANISO_SEEN.is_there(&format!(
        "only samplers of surfaces take many samples; the engine {} those of its materials in this run; as the title asks in places {but:?} too (XIAOHU_NATIVE_ANISO_SEEN_BUT)",
        if marks { "marks" } else { "does not mark" }
    ));
    Some(Seen { marks, but })
}

fn places_of(said: &str) -> Vec<u32> {
    said.split(',').filter_map(|n| n.trim().parse().ok()).collect()
}

/// Whether sampler `d` (with engine upscaler bias `second`) reads a surface seen at a slant (`marks`: whether the engine marks material samplers).
fn is_surface(d: &D3D12_SAMPLER_DESC, second: f32, marks: bool) -> bool {
    let edges = [d.AddressU, d.AddressV];
    // The title wants several samples itself, or marks it as one of its materials' (decals and writing past whose edges there is nothing are among those).
    if d.Filter.0 & 0x40 != 0 || second.is_finite() && second != 0.0 {
        return true;
    }
    // A colour past the edges is a map's, and with less than a level to go through there is nothing a slant could blur.
    if edges.contains(&D3D12_TEXTURE_ADDRESS_MODE_BORDER) || d.MaxLOD - d.MinLOD < 1.0 {
        return false;
    }
    // Tables and atlases end at their edges; what repeats in one direction at least is a surface. (Without marks nothing tells a decal from a table.)
    !marks || edges.iter().any(|e| [D3D12_TEXTURE_ADDRESS_MODE_WRAP, D3D12_TEXTURE_ADDRESS_MODE_MIRROR].contains(e))
}

impl Seen {
    /// Whether the sampler in place `slot` reads what a player sees at a slant, as far as it says so itself. (Who uses it cannot be told where it is written: the
    /// title's programs name its samplers by number, the same ones in draws and in what lights the hits of rays. All else in compute names the level it
    /// reads, and that takes one sample whatever the sampler says.) In doubt it does: nobody is to see the difference.
    fn keeps(&self, slot: u32, d: &D3D12_SAMPLER_DESC, second: f32) -> bool {
        !self.but.contains(&slot) && is_surface(d, second, self.marks)
    }
}

/// Default surface anisotropy cap for `NATIVE_SAMPLERS` (8x instead of forced 16x).
const NATIVE_ANISO_DEFAULT: u32 = 8;
/// Default mip bias softening for `NATIVE_SAMPLERS` at native/near-native scale (`>= 95%`, DLAA).
const NATIVE_CALM_DEFAULT: f32 = 0.5;
/// Render scale threshold at or above which `NATIVE_SAMPLERS` softens the engine's `-1.0` upscaler mip bias.
const NATIVE_SCALE_MIN: f32 = 0.95;

#[derive(Clone, Copy, Debug, PartialEq)]
struct NativeConfig {
    aniso: u32,
    calm: f32,
    marks: bool,
    start_part: Option<f32>,
}

impl NativeConfig {
    fn parse(aniso: Option<&str>, calm: Option<&str>, start_part: Option<f32>) -> NativeConfig {
        let aniso = aniso.and_then(|s| s.trim().parse::<u32>().ok()).map_or(NATIVE_ANISO_DEFAULT, |n| n.min(16));
        let calm = calm
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|n| n.is_finite())
            .map_or(NATIVE_CALM_DEFAULT, |n| n.clamp(0.0, 1.0));
        NativeConfig { aniso, calm, marks: start_part.is_some(), start_part }
    }
}

static NATIVE_CFG: OnceLock<NativeConfig> = OnceLock::new();
static NATIVE_FRAMES_ON: AtomicU64 = AtomicU64::new(0);
static NATIVE_FRAMES_ON_TOTAL: AtomicU64 = AtomicU64::new(0);
static NATIVE_FRAMES: AtomicU64 = AtomicU64::new(0);
static NATIVE_FRAMES_TOTAL: AtomicU64 = AtomicU64::new(0);
static NATIVE_SWAPS: AtomicU64 = AtomicU64::new(0);
/// `[total_slots, capped_surface, reverted_non_surface, calmed_mip]`.
static NATIVE_SLOTS: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];

/// `XIAOHU_NATIVE_SAMPLERS=1` (part `native_samplers`, off by default): keeps non-surface dynamic samplers at the title's own filtering
/// (including at DLAA `1.0` scale, where the engine still marks material samplers with `-1.0`), caps surface anisotropy at
/// `XIAOHU_NATIVE_SAMPLERS_ANISO` (default 8), and at native scale (`>= 95%`, DLAA) softens the engine's `-1.0` upscaler mip bias by
/// `XIAOHU_NATIVE_SAMPLERS_CALM` (default 0.5, leaving `-0.5` so ray-traced glass stays clear). Takes turns live without stalls or a new pack.
fn native_wanted() -> Option<NativeConfig> {
    if !crate::engine::parts::NATIVE_SAMPLERS.wanted() {
        return None;
    }
    let var = |name| std::env::var(name).ok();
    let cfg = NativeConfig::parse(
        var("XIAOHU_NATIVE_SAMPLERS_ANISO").as_deref(),
        var("XIAOHU_NATIVE_SAMPLERS_CALM").as_deref(),
        super::upscaler::part(),
    );
    let _ = NATIVE_CFG.set(cfg);
    crate::engine::parts::NATIVE_SAMPLERS.is_there(&format!(
        "native samplers: surface cap {}x, non-surface engine-own (marks={}), calm +{:.2} at scale >= {:.2} (start {:?}; XIAOHU_NATIVE_SAMPLERS_ANISO, _CALM)",
        cfg.aniso, cfg.marks, cfg.calm, NATIVE_SCALE_MIN, cfg.start_part
    ));
    Some(cfg)
}

/// Counts one frame while `NATIVE_SAMPLERS` is in place (`active`: not held off by turns or Photo Mode).
pub(super) fn native_frame(active: bool) {
    NATIVE_FRAMES.fetch_add(1, Relaxed);
    if active {
        NATIVE_FRAMES_ON.fetch_add(1, Relaxed);
    }
}

/// Records the current slot classification counts for `NATIVE_SAMPLERS` (and whether a live heap swap just occurred).
pub(super) fn native_note_slots(total: u32, capped: u32, reverted: u32, calmed: u32, swapped: bool) {
    for (dst, val) in NATIVE_SLOTS.iter().zip([total, capped, reverted, calmed]) {
        dst.store(val, Relaxed);
    }
    if swapped {
        NATIVE_SWAPS.fetch_add(1, Relaxed);
    }
}

fn format_native_line(cfg: NativeConfig, active: bool, slots: [u32; 4], on_now: u64, frames_now: u64, on_total: u64, frames_total: u64, swaps: u64) -> String {
    let state = if active { "active" } else { "held" };
    format!(
        "PC renderer: native samplers: {state} (cap {}x, calm +{:.2} at scale >= {:.2}); {} surface capped, {} non-surface reverted, {} mip calmed of {} slots; {on_now}/{frames_now} frames active ({on_total}/{frames_total} in all, {swaps} heap swaps; XIAOHU_NATIVE_SAMPLERS)",
        cfg.aniso, cfg.calm, NATIVE_SCALE_MIN, slots[1], slots[2], slots[3], slots[0]
    )
}

/// For the periodic log: whether `NATIVE_SAMPLERS` is active, how many sampler slots it touches, and how many frames it worked.
pub(super) fn native_line() -> Option<String> {
    let &cfg = NATIVE_CFG.get()?;
    let on_now = NATIVE_FRAMES_ON.swap(0, Relaxed);
    let on_total = NATIVE_FRAMES_ON_TOTAL.fetch_add(on_now, Relaxed) + on_now;
    let frames_now = NATIVE_FRAMES.swap(0, Relaxed);
    let frames_total = NATIVE_FRAMES_TOTAL.fetch_add(frames_now, Relaxed) + frames_now;
    let swaps = NATIVE_SWAPS.load(Relaxed);
    let slots = [
        NATIVE_SLOTS[0].load(Relaxed),
        NATIVE_SLOTS[1].load(Relaxed),
        NATIVE_SLOTS[2].load(Relaxed),
        NATIVE_SLOTS[3].load(Relaxed),
    ];
    Some(format_native_line(cfg, crate::engine::parts::NATIVE_SAMPLERS.works(), slots, on_now, frames_now, on_total, frames_total, swaps))
}

/// Default driving-speed surface anisotropy cap for `ANISO_SPEED_FREE` (8x instead of 4x so roads stay sharp at Balanced/Quality).
const SPEED_FREE_CAP_DEFAULT: u32 = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SpeedFreeConfig {
    cap: u32,
    marks: bool,
}

impl SpeedFreeConfig {
    fn parse(cap: Option<&str>, start_part: Option<f32>) -> SpeedFreeConfig {
        let cap = cap.and_then(|s| s.trim().parse::<u32>().ok()).map_or(SPEED_FREE_CAP_DEFAULT, |n| n.min(16));
        SpeedFreeConfig { cap, marks: start_part.is_some() }
    }
}

/// Whether `ANISO_SPEED_FREE` may activate: explicit switch or `PC_PARTS` turns always work; otherwise yields if the player explicitly set `XIAOHU_NATIVE_ANISO`.
fn speed_free_allowed(explicit: bool, turns: bool, player_aniso: bool) -> bool {
    explicit || turns || !player_aniso
}

static SPEED_FREE_CFG: OnceLock<SpeedFreeConfig> = OnceLock::new();
static SPEED_FREE_ON: AtomicU64 = AtomicU64::new(0);
static SPEED_FREE_ON_TOTAL: AtomicU64 = AtomicU64::new(0);
static SPEED_FREE_FRAMES: AtomicU64 = AtomicU64::new(0);
static SPEED_FREE_FRAMES_TOTAL: AtomicU64 = AtomicU64::new(0);

/// `XIAOHU_NATIVE_ANISO_SPEED_FREE=1` (part `aniso_speed_free`, off by default): independent of `ANISO_CAP`, keeps full 16x standing/walking and at driving
/// speed (`>= 13 m/s`, back `<= 8 m/s`) caps dynamic surface samplers at `XIAOHU_NATIVE_ANISO_SPEED_FREE_MAX` (default 8) while reverting non-surface samplers
/// to engine-own filtering.
fn speed_free_wanted() -> Option<SpeedFreeConfig> {
    use crate::engine::parts::ANISO_SPEED_FREE;
    if !ANISO_SPEED_FREE.wanted() {
        return None;
    }
    if !speed_free_allowed(
        std::env::var_os("XIAOHU_NATIVE_ANISO_SPEED_FREE").is_some(),
        ANISO_SPEED_FREE.turns(),
        std::env::var_os("XIAOHU_NATIVE_ANISO").is_some(),
    ) {
        return None;
    }
    let cfg = SpeedFreeConfig::parse(std::env::var("XIAOHU_NATIVE_ANISO_SPEED_FREE_MAX").ok().as_deref(), super::upscaler::part());
    let _ = SPEED_FREE_CFG.set(cfg);
    ANISO_SPEED_FREE.is_there(&format!(
        "anisotropy at speed (free): {}x surface cap + engine-own non-surface (marks={}) at >= {:.1} m/s (XIAOHU_NATIVE_ANISO_SPEED_FREE_MAX)",
        cfg.cap, cfg.marks, SPEED_ON_DEFAULT
    ));
    Some(cfg)
}

/// Counts one frame while `ANISO_SPEED_FREE` is in place (`active`: part works and camera is in the fast band).
pub(super) fn speed_free_frame(active: bool) {
    SPEED_FREE_FRAMES.fetch_add(1, Relaxed);
    if active {
        SPEED_FREE_ON.fetch_add(1, Relaxed);
    }
}

fn format_speed_free_line(cfg: SpeedFreeConfig, fast: bool, works: bool, speed: f32, on_now: u64, frames_now: u64, on_total: u64, frames_total: u64) -> String {
    let state = if !works { "held" } else if fast { "capping" } else { "idle" };
    format!(
        "PC renderer: anisotropy at speed (free): {state} at {}x + non-surface own ({speed:.1} m/s); {on_now}/{frames_now} frames capped ({on_total}/{frames_total} in all; XIAOHU_NATIVE_ANISO_SPEED_FREE)",
        cfg.cap
    )
}

/// For the periodic log: whether standalone speed-adaptive anisotropy is active and how many frames it capped.
pub(super) fn speed_free_line() -> Option<String> {
    let &cfg = SPEED_FREE_CFG.get()?;
    let on_now = SPEED_FREE_ON.swap(0, Relaxed);
    let on_total = SPEED_FREE_ON_TOTAL.fetch_add(on_now, Relaxed) + on_now;
    let frames_now = SPEED_FREE_FRAMES.swap(0, Relaxed);
    let frames_total = SPEED_FREE_FRAMES_TOTAL.fetch_add(frames_now, Relaxed) + frames_now;
    Some(format_speed_free_line(
        cfg,
        is_fast(),
        crate::engine::parts::ANISO_SPEED_FREE.works(),
        camera_speed_mps(),
        on_now,
        frames_now,
        on_total,
        frames_total,
    ))
}

/// `XIAOHU_NATIVE_CALM_MIP=1` (part `calm_mip`, off by default): softens the engine's upscaler mip bias by `XIAOHU_NATIVE_CALM_MIP_BY` (default 0.5,
/// clamped to 0.0..=1.0), also when ray tracing is on, so its GPU cost and visual effect can be measured in turns in one run.
fn calm_mip_wanted() -> f32 {
    if !crate::engine::parts::CALM_MIP.wanted() {
        return 0.0;
    }
    let by = calm_mip_of(std::env::var("XIAOHU_NATIVE_CALM_MIP_BY").ok().as_deref());
    if by > 0.0 {
        crate::engine::parts::CALM_MIP.is_there(&format!("material textures are read {by:.2} of a level less fine with an upscaler (XIAOHU_NATIVE_CALM_MIP_BY)"));
    }
    by
}

fn calm_mip_of(said: Option<&str>) -> f32 {
    said.and_then(|s| s.trim().parse::<f32>().ok()).filter(|n| n.is_finite()).map_or(0.5, |n| n.clamp(0.0, 1.0))
}

/// Applies the live anisotropy cap monotonically on top of `sharpened(raw, finer)`: never raises anisotropy above baseline.
/// `cap == 0`: keeps the engine's own un-sharpened `raw`. `cap == 1`: downgrades anisotropic filtering to trilinear. `cap >= 2`: caps `MaxAnisotropy`.
fn capped(raw: D3D12_SAMPLER_DESC, cap: u32, finer: (u32, bool)) -> D3D12_SAMPLER_DESC {
    if cap == 0 {
        return raw;
    }
    let mut d = sharpened(raw, finer);
    let filter = d.Filter.0;
    let looks = filter >> 7 == 0 && d.ComparisonFunc.0 <= 1 && d.MinLOD < d.MaxLOD;
    if looks && filter & 0x40 != 0 {
        if cap == 1 {
            d.Filter = D3D12_FILTER_MIN_MAG_MIP_LINEAR;
            d.MaxAnisotropy = 1;
        } else {
            d.MaxAnisotropy = d.MaxAnisotropy.min(cap.min(16));
        }
    }
    d
}

/// The picture setting of every game on the PC: surfaces seen at a slant are read with up to `texels` samples. (Not where a sampler compares, or takes
/// the least or greatest, or reads one level alone: those are for calculations.)
fn sharpened(mut d: D3D12_SAMPLER_DESC, (texels, all): (u32, bool)) -> D3D12_SAMPLER_DESC {
    let filter = d.Filter.0;
    let looks = filter >> 7 == 0 && d.ComparisonFunc.0 <= 1 && d.MinLOD < d.MaxLOD;
    let (several, two_levels) = (filter & 0x40 != 0, filter & 0x15 == 0x15);
    if texels >= 2 && looks && (several || two_levels && all) {
        d.Filter = D3D12_FILTER_ANISOTROPIC;
        d.MaxAnisotropy = d.MaxAnisotropy.max(texels).min(16);
    }
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    fn described(filters: [u32; 3], makes: u32, compares: u32) -> [u32; 27] {
        let mut w = [0; 27];
        w[1..4].copy_from_slice(&filters);
        (w[5], w[16]) = (makes, compares);
        w[6..9].copy_from_slice(&[1, 2, 3]);
        (w[9], w[10], w[11], w[13]) = (0, 8f32.to_bits(), (-0.5f32).to_bits(), 1);
        w[17..21].copy_from_slice(&[1f32, 0.5, 0.25, 1.0].map(f32::to_bits));
        w
    }

    #[test]
    fn a_sampler_is_the_same_on_the_pc() {
        let filter = |filters, makes, compares| plain(&described(filters, makes, compares)).Filter;
        assert_eq!(filter([0, 0, 1], 0, 0), D3D12_FILTER_MIN_MAG_MIP_POINT);
        assert_eq!(filter([1, 1, 2], 0, 0), D3D12_FILTER_MIN_MAG_MIP_LINEAR);
        assert_eq!(filter([1, 0, 1], 0, 0), D3D12_FILTER_MIN_POINT_MAG_LINEAR_MIP_POINT);
        assert_eq!(filter([1, 1, 1], 0, 4), D3D12_FILTER_COMPARISON_MIN_MAG_LINEAR_MIP_POINT);
        assert_eq!(filter([1, 1, 1], 0, 8), D3D12_FILTER_MIN_MAG_LINEAR_MIP_POINT, "always is no comparison");
        assert_eq!(filter([1, 1, 2], 1, 0), D3D12_FILTER_MINIMUM_MIN_MAG_MIP_LINEAR);
        assert_eq!(filter([0, 0, 1], 2, 0), D3D12_FILTER_MAXIMUM_MIN_MAG_MIP_POINT);
        assert_eq!(filter([3, 3, 2], 0, 0), D3D12_FILTER_ANISOTROPIC);
        let d = plain(&described([3, 3, 2], 0, 0));
        assert_eq!((d.AddressU.0, d.AddressV.0, d.AddressW.0, d.MaxAnisotropy, d.ComparisonFunc.0), (1, 2, 3, 1, 1));
        assert_eq!((d.MipLODBias, d.MinLOD, d.MaxLOD, d.BorderColor), (-0.5, 0.0, 8.0, [1.0, 0.5, 0.25, 1.0]));
        assert_eq!(plain(&described([1, 1, 0], 0, 0)).MaxLOD, 0.0, "only the first level");
    }

    #[test]
    fn slanted_surfaces_are_read_with_more_texels() {
        let of = |filters, makes, compares, finer| {
            let d = sharpened(plain(&described(filters, makes, compares)), finer);
            (d.Filter, d.MaxAnisotropy)
        };
        assert_eq!(of([3, 3, 2], 0, 0, (16, false)), (D3D12_FILTER_ANISOTROPIC, 16));
        assert_eq!(of([3, 3, 2], 0, 0, (0, false)), (D3D12_FILTER_ANISOTROPIC, 1));
        assert_eq!(of([1, 1, 2], 0, 0, (16, false)), (D3D12_FILTER_MIN_MAG_MIP_LINEAR, 1));
        assert_eq!(of([1, 1, 2], 0, 0, (8, true)), (D3D12_FILTER_ANISOTROPIC, 8));
        assert_eq!(of([1, 1, 2], 0, 4, (8, true)), (D3D12_FILTER_COMPARISON_MIN_MAG_MIP_LINEAR, 1));
        assert_eq!(of([3, 3, 2], 2, 0, (8, true)), (D3D12_FILTER_MAXIMUM_ANISOTROPIC, 1));
        assert_eq!(of([3, 3, 0], 0, 0, (8, true)), (D3D12_FILTER_ANISOTROPIC, 1), "one level");
    }

    #[test]
    fn surfaces_are_read_finer_or_coarser() {
        let near = |a: f32, b: f32| assert!((a - b).abs() < 1e-3, "{a} {b}");
        let (auto, soft) = (MIP_AUTO as f32, MIP_AUTO_SOFT as f32);
        near(added(auto, Some(0.5)), -2.0);
        near(added(auto, Some(2.0 / 3.0)), -1.585);
        near(added(soft, Some(0.5)), -1.0);
        assert_eq!([added(auto, None), added(soft, None), added(-1.5, None), added(0.5, Some(0.5))], [0.0, 0.0, -1.5, 0.5]);
        let of = |filters, makes, compares, by| moved(plain(&described(filters, makes, compares)), by).MipLODBias;
        assert_eq!(of([1, 1, 2], 0, 0, -1.0), -1.5, "on top of the engine's own");
        assert_eq!(of([3, 3, 2], 0, 0, -20.0), D3D12_MIP_LOD_BIAS_MIN);
        for kept in [of([1, 1, 2], 0, 4, -1.0), of([1, 1, 2], 1, 0, -1.0), of([1, 1, 0], 0, 0, -1.0), of([0, 0, 2], 0, 0, -1.0), of([1, 1, 2], 0, 0, 0.0)] {
            assert_eq!(kept, -0.5);
        }
    }

    /// Without it the glass of a window was solid to every ray (its texture is 1024 texels wide, of which 128 are loaded).
    #[test]
    fn what_the_engine_adds_for_its_upscaler_is_kept_unless_the_player_chose() {
        let level = |second: f32, bias: fn() -> Option<f32>| {
            let all = Samplers { numbers: Numbers::new(1), origins: None, finer: (16, true), bias, follows: false, calm: || 0.0, aniso_cap: None, calm_mip: 0.0, seen: None, aniso_speed: None, native: None, speed_free: None };
            let mut w = described([1, 1, 2], 0, 0);
            w[12] = second.to_bits();
            let d: D3D12_SAMPLER_DESC = as_desc(all.read(&all.record(&w).unwrap()).unwrap());
            d.MipLODBias
        };
        assert_eq!(level(-1.75, || None), -2.25, "on top of its first number");
        assert_eq!([level(0.0, || None), level(f32::NAN, || None)], [-0.5; 2]);
        assert_eq!(level(-9.0, || None), -2.5, "no more than the console's card can");
        assert_eq!(level(-1.75, || Some(-1.0)), -1.5, "the player's stands in its place, not on top");
        assert_eq!(level(-1.75, || Some(added(MIP_NONE as f32, Some(0.5)))), -0.5, "neither");
    }

    #[test]
    fn samplers_go_with_the_size_that_is_drawn() {
        let near = |a: f32, b: f32| assert!((a - b).abs() < 2e-3, "{a} {b}");
        let all = |follows, bias: fn() -> Option<f32>| Samplers { numbers: Numbers::new(8), origins: None, finer: (16, true), bias, follows, calm: || 0.0, aniso_cap: None, calm_mip: 0.0, seen: None, aniso_speed: None, native: None, speed_free: None };
        let of = |second: f32| {
            let mut w = described([1, 1, 2], 0, 0);
            w[12] = second.to_bits();
            w
        };
        let level = |d: &Desc| as_desc::<D3D12_SAMPLER_DESC, 13>(d).MipLODBias;
        let on = all(true, || None);
        let quality = on.record(&of(-1.585)).unwrap();
        near(level(on.read(&quality).unwrap()), -2.085);
        // To native size, to half and to a third of it, and back: always as after a start in that size.
        for (part, second) in [(1.0, 0.0), (0.5, -2.0), (1.0 / 3.0, -2.0), (0.58, -1.786), (2.0 / 3.0, -1.585), (0.0, 0.0), (f32::NAN, 0.0)] {
            near(level(&on.again(&quality, part).unwrap()), -0.5 + second);
        }
        let d: D3D12_SAMPLER_DESC = as_desc(&on.again(&quality, 0.5).unwrap());
        assert_eq!((d.Filter, d.MaxAnisotropy, d.MaxLOD), (D3D12_FILTER_ANISOTROPIC, 16, 8.0), "nothing else is another");
        // What the engine adds nothing to, what the player chose, and without the switch: the same at every size, and the same record as ever.
        assert!(on.again(&on.record(&of(0.0)).unwrap(), 0.5).is_none() && on.again(&on.record(&of(f32::NAN)).unwrap(), 0.5).is_none());
        let chosen = all(true, || Some(-1.0));
        assert!(chosen.again(&chosen.record(&of(-1.585)).unwrap(), 0.5).is_none());
        let off = all(false, || None);
        let r = off.record(&of(-1.585)).unwrap();
        assert_eq!((r, off.again(&r, 0.5)), ([TAG, 0, 0, 0], None));
        // No room for the second description: it stays as it was made.
        let full = Samplers { numbers: Numbers::new(1), origins: None, finer: (16, true), bias: || None, follows: true, calm: || 0.0, aniso_cap: None, calm_mip: 0.0, seen: None, aniso_speed: None, native: None, speed_free: None };
        assert_eq!(full.record(&of(-1.585)).map(|r| r[2]), Some(0));
        assert!(on.again(&[0, 0, 1, 0], 0.5).is_none(), "none of ours");
    }

    #[test]
    fn textures_are_calmer_within_what_the_makers_allow() {
        assert_eq!(["1", " On ", "0.25", "3", "-1", "0", "off", "", "nan", "much"].map(calm_of), [0.5, 0.5, 0.25, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
        for part in [2.0 / 3.0, 0.58, 0.5, 1.0 / 3.0] {
            let (engine, most) = (second_at(part), part.log2());
            assert_eq!(calmer(engine, 0.0), engine);
            assert!(engine < calmer(engine, 0.5) && calmer(engine, 0.5) < most && calmer(engine, 1.0) <= most + 1e-6, "{part}");
        }
        assert_eq!([calmer(0.0, 1.0), calmer(0.5, 1.0), calmer(-0.25, 1.0), calmer(f32::NEG_INFINITY, 1.0)], [0.0, 0.5, 0.0, f32::NEG_INFINITY]);
        assert!(calmer(f32::NAN, 1.0).is_nan());
        let level = |second: f32, bias: fn() -> Option<f32>| {
            let all = Samplers { numbers: Numbers::new(8), origins: None, finer: (16, true), bias, follows: true, calm: || 0.5, aniso_cap: None, calm_mip: 0.0, seen: None, aniso_speed: None, native: None, speed_free: None };
            let mut w = described([1, 1, 2], 0, 0);
            w[12] = second.to_bits();
            let r = all.record(&w).unwrap();
            let of = |d: &Desc| as_desc::<D3D12_SAMPLER_DESC, 13>(d).MipLODBias;
            (of(all.read(&r).unwrap()), all.again(&r, 0.5).map(|d| of(&d)))
        };
        assert_eq!(level(-1.75, || None), (-1.75, Some(-2.0)), "at half the width it is -2 + 0.5, on top of the first number");
        assert_eq!(level(0.0, || None), (-0.5, None), "what is no material of the scene is left alone");
        assert_eq!(level(-1.75, || Some(-1.0)), (-1.5, None), "the player's own choice counts");
    }

    #[test]
    fn a_record_says_which_sampler_it_is() {
        let all = Samplers { numbers: Numbers::new(2), origins: None, finer: (16, false), bias: || None, follows: false, calm: || 0.0, aniso_cap: None, calm_mip: 0.0, seen: None, aniso_speed: None, native: None, speed_free: None };
        let (a, b) = (described([1, 1, 2], 0, 0), described([0, 0, 1], 0, 0));
        let (first, second) = (all.record(&a).unwrap(), all.record(&b).unwrap());
        assert_ne!(first, second);
        assert_eq!(all.record(&a), Some(first));
        let d: D3D12_SAMPLER_DESC = as_desc(all.read(&second).unwrap());
        assert_eq!((d.Filter, d.MaxLOD), (D3D12_FILTER_MIN_MAG_MIP_POINT, 8.0));
        assert!(all.record(&described([3, 3, 2], 0, 0)).is_none(), "there is no room");
        assert!(all.read(&[0; 4]).is_none() && all.read(&[TAG, 7, 0, 0]).is_none());
    }

    #[test]
    fn live_aniso_cap_and_calm_mip_switch_cleanly_and_compose() {
        assert_eq!([None, Some("0"), Some("1"), Some("4"), Some("8"), Some("99"), Some("bad")].map(aniso_cap_of), [4, 0, 1, 4, 8, 16, 4]);
        assert_eq!([None, Some("0.25"), Some("0.75"), Some("2.0"), Some("-1"), Some("nan"), Some("bad")].map(calm_mip_of), [0.5, 0.25, 0.75, 1.0, 0.0, 0.5, 0.5]);

        let make = |finer, cap, calm_mip, follows, bias: fn() -> Option<f32>| Samplers {
            numbers: Numbers::new(16),
            origins: Some(Numbers::new(16)),
            finer,
            bias,
            follows,
            calm: || 0.0,
            aniso_cap: Some(cap),
            calm_mip,
            seen: None,
            aniso_speed: None,
            native: None,
            speed_free: None,
        };
        let mut tri = described([1, 1, 2], 0, 0);
        tri[12] = (-1.585f32).to_bits();
        let mut aniso8 = described([3, 3, 2], 0, 0);
        aniso8[13] = 8;
        aniso8[12] = (-1.585f32).to_bits();
        let cmp = described([1, 1, 2], 0, 4);

        // With 16x forced aniso, trilinear and aniso8 share the same baseline `made` (r[1]), but get distinct origins (r[3]).
        let s4 = make((16, true), 4, 0.5, true, || None);
        let (r_tri, r_a8, r_cmp) = (s4.record(&tri).unwrap(), s4.record(&aniso8).unwrap(), s4.record(&cmp).unwrap());
        assert_eq!(r_tri[1], r_a8[1], "same baseline descriptor");
        assert_ne!(r_tri[3], r_a8[3], "distinct engine-own origins");

        let of = |s: &Samplers, r: &Record, part, aniso_on, calm_on| -> D3D12_SAMPLER_DESC { as_desc(&s.live(0, r, part, u8::from(aniso_on) * CAP | u8::from(calm_on) * CALM | SEEN).unwrap()) };
        let near = |a: f32, b: f32| assert!((a - b).abs() < 2e-3, "{a} vs {b}");

        // Baseline (both off): 16x aniso and -2.085 bias (-0.5 + -1.585).
        let base = of(&s4, &r_tri, None, false, false);
        assert_eq!((base.Filter, base.MaxAnisotropy), (D3D12_FILTER_ANISOTROPIC, 16));
        near(base.MipLODBias, -2.085);

        // aniso_cap on alone: 4x aniso, bias unchanged.
        let a_only = of(&s4, &r_tri, None, true, false);
        assert_eq!((a_only.Filter, a_only.MaxAnisotropy), (D3D12_FILTER_ANISOTROPIC, 4));
        near(a_only.MipLODBias, -2.085);

        // calm_mip on alone: 16x aniso, bias softened by +0.5 to -1.585 (-0.5 + -1.085).
        let c_only = of(&s4, &r_tri, None, false, true);
        assert_eq!((c_only.Filter, c_only.MaxAnisotropy), (D3D12_FILTER_ANISOTROPIC, 16));
        near(c_only.MipLODBias, -1.585);

        // Both on + live resolution change to 0.5 (second_at(0.5) = -2.0, calmed +0.5 = -1.5, plus -0.5 = -2.0).
        let both = of(&s4, &r_a8, Some(0.5), true, true);
        assert_eq!((both.Filter, both.MaxAnisotropy), (D3D12_FILTER_ANISOTROPIC, 4));
        near(both.MipLODBias, -2.0);

        // Comparison sampler is untouched in all states.
        let cmp_on = of(&s4, &r_cmp, Some(0.5), true, true);
        assert_eq!((cmp_on.Filter, cmp_on.MaxAnisotropy, cmp_on.MipLODBias), (D3D12_FILTER_COMPARISON_MIN_MAG_MIP_LINEAR, 1, -0.5));

        // cap == 0 restores each sampler's distinct engine-own origin (trilinear 1x vs engine aniso 8x).
        let s0 = make((16, true), 0, 0.0, false, || None);
        let (rt0, ra0) = (s0.record(&tri).unwrap(), s0.record(&aniso8).unwrap());
        let (dt0, da0) = (of(&s0, &rt0, None, true, false), of(&s0, &ra0, None, true, false));
        assert_eq!((dt0.Filter, dt0.MaxAnisotropy), (D3D12_FILTER_MIN_MAG_MIP_LINEAR, 1));
        assert_eq!((da0.Filter, da0.MaxAnisotropy), (D3D12_FILTER_ANISOTROPIC, 8));

        // cap == 1 downgrades anisotropic samplers to trilinear 1x.
        let s1 = make((16, true), 1, 0.0, false, || None);
        let ra1 = s1.record(&aniso8).unwrap();
        let da1 = of(&s1, &ra1, None, true, false);
        assert_eq!((da1.Filter, da1.MaxAnisotropy), (D3D12_FILTER_MIN_MAG_MIP_LINEAR, 1));

        // Monotonicity: when forced aniso is off (finer = (0, false)), cap == 4 never upgrades trilinear to 4x, only caps engine 8x -> 4x.
        let sm = make((0, false), 4, 0.0, false, || None);
        let (rtm, ram) = (sm.record(&tri).unwrap(), sm.record(&aniso8).unwrap());
        let (dtm, dam) = (of(&sm, &rtm, None, true, false), of(&sm, &ram, None, true, false));
        assert_eq!((dtm.Filter, dtm.MaxAnisotropy), (D3D12_FILTER_MIN_MAG_MIP_LINEAR, 1));
        assert_eq!((dam.Filter, dam.MaxAnisotropy), (D3D12_FILTER_ANISOTROPIC, 4));

        // Explicit player mip bias overrides calm_mip.
        let sb = make((16, true), 4, 0.5, true, || Some(-1.0));
        let rtb = sb.record(&tri).unwrap();
        let dtb = of(&sb, &rtb, Some(0.5), true, true);
        assert_eq!(dtb.MaxAnisotropy, 4);
        near(dtb.MipLODBias, -1.5);
    }

    #[test]
    fn only_surfaces_keep_the_many_samples() {
        assert_eq!(places_of(" 66, 75,x,"), [66, 75]);
        let make = |marks, but: &[u32], cap| Samplers {
            numbers: Numbers::new(64),
            origins: Some(Numbers::new(64)),
            finer: (16, true),
            bias: || None,
            follows: false,
            calm: || 0.0,
            aniso_cap: cap,
            calm_mip: 0.0,
            seen: Some(Seen { marks, but: but.to_vec() }),
            aniso_speed: None,
            native: None,
            speed_free: None,
        };
        // (1 repeats, 2 mirrors, 3 clamps, 4 has a colour past the edges.)
        let sampler = |filters, edges: [u32; 2], second: f32, last: f32| {
            let mut w = described(filters, 0, 0);
            w[6..8].copy_from_slice(&edges);
            (w[10], w[12]) = (last.to_bits(), second.to_bits());
            w
        };
        let samples = |s: &Samplers, w: &[u32; 27], on| {
            let d: D3D12_SAMPLER_DESC = as_desc(&s.live(5, &s.record(w).unwrap(), None, on).unwrap());
            (d.Filter, d.MaxAnisotropy)
        };
        let (many, own) = ((D3D12_FILTER_ANISOTROPIC, 16), (D3D12_FILTER_MIN_MAG_MIP_LINEAR, 1));
        let s = make(true, &[], None);
        for (edges, second, last, wanted) in [
            ([1, 1], -1.585, 13.0, many),
            ([1, 1], 0.0, 13.0, many),
            ([3, 2], 0.0, 13.0, many),
            ([3, 3], -1.585, 13.0, many),
            ([4, 4], -1.585, 13.0, many),
            ([3, 3], 0.0, 13.0, own),
            ([3, 3], f32::NAN, 13.0, own),
            ([4, 4], 0.0, 13.0, own),
            ([1, 1], 0.0, 0.5, own),
        ] {
            let w = sampler([1, 1, 2], edges, second, last);
            assert_eq!(samples(&s, &w, SEEN), wanted, "{edges:?} {second} {last}");
            assert_eq!(samples(&s, &w, 0), many, "held off: as ever");
        }
        // The title's own wish for several counts, and without an upscaler nothing is marked: only a map's goes back.
        assert_eq!(samples(&s, &sampler([3, 3, 2], [3, 3], 0.0, 13.0), SEEN), many);
        let bare = make(false, &[], None);
        assert_eq!([[3, 3], [4, 4]].map(|edges| samples(&bare, &sampler([1, 1, 2], edges, 0.0, 13.0), SEEN)), [many, own]);
        // A place that is named goes back whatever it is; the level stays the title's; and the cap goes on top of both.
        let (w, but) = (sampler([1, 1, 2], [1, 1], -1.585, 13.0), make(true, &[5], Some(8)));
        assert_eq!([0, SEEN, CAP].map(|on| samples(&but, &w, on)), [many, own, (D3D12_FILTER_ANISOTROPIC, 8)]);
        assert_eq!(samples(&but, &w, SEEN | CAP), own);
        let r = but.record(&w).unwrap();
        let bias = |on| as_desc::<D3D12_SAMPLER_DESC, 13>(&but.live(5, &r, None, on).unwrap()).MipLODBias;
        assert_eq!(bias(0), bias(SEEN));
        assert!(but.says(5, &r).unwrap().ends_with("goes back") && but.says(6, &r).unwrap().ends_with("keeps them"));
        // What compares, or takes the least, was never another.
        for (makes, compares) in [(0, 4), (1, 0)] {
            let w = described([1, 1, 2], makes, compares);
            assert_eq!(samples(&s, &w, SEEN), samples(&s, &w, 0));
        }
        assert_eq!([Some(0.667), Some(1.0), None].map(aniso_seen_marks), [true, false, false]);
    }

    #[test]
    fn speed_state_engages_at_driving_speed_rejects_camera_orbit_and_cuts() {
        assert_eq!(SpeedConfig::parse(None, None, None), SpeedConfig { cap: 4, on: 13.0, off: 8.0 });
        assert_eq!(SpeedConfig::parse(Some("6"), Some("12"), Some("15")), SpeedConfig { cap: 6, on: 12.0, off: 9.0 });
        assert_eq!(SpeedConfig::parse(Some("bad"), Some("nan"), Some("-2")), SpeedConfig { cap: 4, on: 13.0, off: 8.0 });

        let cfg = SpeedConfig::parse(None, None, None);
        let t0 = Instant::now();
        let step_ms = Duration::from_millis(16);
        let mut st = SpeedState::default();
        let mut now = t0;
        let mut x = 0.0f32;
        let back = [0.0, 1.0, 0.0];

        // Walking / sprinting (6.5 m/s) stays sharp.
        for _ in 0..80 {
            let (fast, ..) = st.step(Some((back, [x, 0.0, 2.0], 50.0)), now, cfg);
            assert!(!fast);
            now += step_ms;
            x += 6.5 * 0.016;
        }

        // Accelerating to 16 m/s (city drive) engages after EMA + 250 ms dwell, never on the first frame.
        let mut engaged_at = None;
        for i in 0..80 {
            let (fast, engaged, ..) = st.step(Some((back, [x, 0.0, 2.0], 50.0)), now, cfg);
            if engaged {
                engaged_at = Some(i);
            }
            if i == 0 {
                assert!(!fast);
            }
            now += step_ms;
            x += 16.0 * 0.016;
        }
        assert!(engaged_at.is_some_and(|i| i > 5), "engaged at {engaged_at:?}");
        assert!(st.fast);

        // Hysteresis deadband (10.0 m/s, between 8.0 and 13.0) keeps fast cap engaged.
        for _ in 0..60 {
            let (fast, ..) = st.step(Some((back, [x, 0.0, 2.0], 50.0)), now, cfg);
            assert!(fast);
            now += step_ms;
            x += 10.0 * 0.016;
        }

        // Slowing to 2.0 m/s restores baseline after EMA + 250 ms dwell.
        let mut restored_at = None;
        for i in 0..80 {
            let (_, _, restored, _) = st.step(Some((back, [x, 0.0, 2.0], 50.0)), now, cfg);
            if restored {
                restored_at = Some(i);
            }
            now += step_ms;
            x += 2.0 * 0.016;
        }
        assert!(restored_at.is_some() && !st.fast);

        // Rapid 3rd-person camera orbit (radius 3.5 m, 8 rad/s -> 28 m/s camera speed) while standing never engages.
        let mut orbit = SpeedState::default();
        let mut orbit_now = t0;
        let mut theta = 0.0f32;
        for _ in 0..80 {
            let b = [theta.sin(), theta.cos(), 0.0];
            let p = [3.5 * theta.sin(), 3.5 * theta.cos(), 2.0];
            let (fast, ..) = orbit.step(Some((b, p, 50.0)), orbit_now, cfg);
            assert!(!fast, "orbit must not trigger speed cap");
            orbit_now += step_ms;
            theta += 8.0 * 0.016;
        }

        // Engage at 20 m/s, then camera cut (+50 m jump in 16 ms) immediately restores sharp filtering.
        for _ in 0..60 {
            st.step(Some((back, [x, 0.0, 2.0], 50.0)), now, cfg);
            now += step_ms;
            x += 20.0 * 0.016;
        }
        assert!(st.fast);
        let (fast, _, restored, _) = st.step(Some((back, [x + 50.0, 0.0, 2.0], 50.0)), now, cfg);
        assert!(!fast && restored);
        x += 50.0;
        now += step_ms;

        // Engage again, then pause (> 0.5 s gap) immediately restores sharp filtering.
        for _ in 0..60 {
            st.step(Some((back, [x, 0.0, 2.0], 50.0)), now, cfg);
            now += step_ms;
            x += 20.0 * 0.016;
        }
        assert!(st.fast);
        let (fast, _, restored, _) = st.step(Some((back, [x + 12.0, 0.0, 2.0], 50.0)), now + Duration::from_secs(1), cfg);
        assert!(!fast && restored);
    }

    #[test]
    fn live_aniso_at_speed_composes_monotonically_with_cap_and_seen() {
        let make = |finer, cap, speed| Samplers {
            numbers: Numbers::new(16),
            origins: Some(Numbers::new(16)),
            finer,
            bias: || None,
            follows: false,
            calm: || 0.0,
            aniso_cap: cap,
            calm_mip: 0.0,
            seen: None,
            aniso_speed: speed,
            native: None,
            speed_free: None,
        };
        let tri = described([1, 1, 2], 0, 0);
        let cmp = described([1, 1, 2], 0, 4);
        let of = |s: &Samplers, r: &Record, on| -> D3D12_SAMPLER_DESC { as_desc(&s.live(0, r, None, on).unwrap()) };

        // Extra fps (8x) + aniso_at_speed (4x): 8x while slow, 4x at driving speed, 16x with neither.
        let s8_4 = make((16, true), Some(8), Some(4));
        let r = s8_4.record(&tri).unwrap();
        assert_eq!(of(&s8_4, &r, 0).MaxAnisotropy, 16);
        assert_eq!(of(&s8_4, &r, CAP).MaxAnisotropy, 8);
        assert_eq!(of(&s8_4, &r, CAP | SPEED).MaxAnisotropy, 4);
        assert_eq!(of(&s8_4, &r, SPEED).MaxAnisotropy, 4);

        // Standalone (RTX 50 / Radeon / Intel / <=8T): 16x while slow, 4x at driving speed.
        let s_only = make((16, true), None, Some(4));
        let ro = s_only.record(&tri).unwrap();
        assert_eq!(of(&s_only, &ro, 0).MaxAnisotropy, 16);
        assert_eq!(of(&s_only, &ro, SPEED).MaxAnisotropy, 4);

        // Monotonicity: never raises above aniso_cap (2x) or finer (2x), and never touches comparison samplers.
        let s2_4 = make((16, true), Some(2), Some(4));
        let r2 = s2_4.record(&tri).unwrap();
        assert_eq!(of(&s2_4, &r2, CAP | SPEED).MaxAnisotropy, 2);
        let sf2 = make((2, true), None, Some(4));
        let rf2 = sf2.record(&tri).unwrap();
        assert_eq!(of(&sf2, &rf2, SPEED).MaxAnisotropy, 2);
        let rcmp = s8_4.record(&cmp).unwrap();
        assert_eq!(of(&s8_4, &rcmp, CAP | SPEED).Filter, D3D12_FILTER_COMPARISON_MIN_MAG_MIP_LINEAR);
    }

    #[test]
    fn guarded_stance_drops_photo_cutscene_and_aim() {
        let wide = Some(([0.0, 1.0, 0.0], [10.0, 0.0, 2.0], 50.0));
        // (The chase camera's own angle is under the 35 degrees that were taken for a scope here, 2 January 2027: no speed was ever seen. Who aims says so itself.)
        let narrow = Some(([0.0, 1.0, 0.0], [10.0, 0.0, 2.0], 25.0));
        assert_eq!(guarded_stance(wide, false), wide);
        assert_eq!(guarded_stance(wide, true), None);
        assert_eq!(guarded_stance(narrow, false), narrow);
        assert_eq!(guarded_stance(None, false), None);
    }

    #[test]
    fn native_samplers_config_parsing_and_dlss_dlaa_marks() {
        assert_eq!(
            NativeConfig::parse(None, None, Some(1.0)),
            NativeConfig { aniso: 8, calm: 0.5, marks: true, start_part: Some(1.0) },
            "DLAA 1.0 sets marks=true"
        );
        assert_eq!(
            NativeConfig::parse(Some("6"), Some("0.75"), Some(2.0 / 3.0)),
            NativeConfig { aniso: 6, calm: 0.75, marks: true, start_part: Some(2.0 / 3.0) }
        );
        assert_eq!(
            NativeConfig::parse(Some("99"), Some("2.5"), None),
            NativeConfig { aniso: 16, calm: 1.0, marks: false, start_part: None }
        );
        assert_eq!(
            NativeConfig::parse(Some("bad"), Some("nan"), Some(1.0)),
            NativeConfig { aniso: 8, calm: 0.5, marks: true, start_part: Some(1.0) }
        );
        assert_eq!(
            NativeConfig::parse(Some("0"), Some("-1"), Some(1.0)),
            NativeConfig { aniso: 0, calm: 0.0, marks: true, start_part: Some(1.0) }
        );
    }

    #[test]
    fn native_samplers_caps_surfaces_reverts_non_surfaces_and_calms_native_mip_only() {
        let near = |a: f32, b: f32| assert!((a - b).abs() < 2e-3, "{a} vs {b}");
        let make = |finer, cap, speed, calm_mip, native: NativeConfig, bias: fn() -> Option<f32>| Samplers {
            numbers: Numbers::new(32),
            origins: Some(Numbers::new(32)),
            finer,
            bias,
            follows: false,
            calm: || 0.0,
            aniso_cap: cap,
            calm_mip,
            seen: None,
            aniso_speed: speed,
            native: Some(native),
            speed_free: None,
        };
        let sampler = |filters, edges: [u32; 2], second: f32, last: f32| {
            let mut w = described(filters, 0, 0);
            w[6..8].copy_from_slice(&edges);
            (w[10], w[12]) = (last.to_bits(), second.to_bits());
            w
        };
        let of = |s: &Samplers, r: &Record, part, on| -> D3D12_SAMPLER_DESC { as_desc(&s.live(0, r, part, on).unwrap()) };

        // At native 1.0 (DLAA): title marks 32 material samplers with second=-1.0; non-surface clamped samplers have second=0.0.
        let dlaa = make((16, true), None, None, 0.0, NativeConfig::parse(None, None, Some(1.0)), || None);
        let r_wrap = dlaa.record(&sampler([1, 1, 2], [1, 1], -1.0, 13.0)).unwrap();
        let r_decal = dlaa.record(&sampler([1, 1, 2], [3, 3], -1.0, 13.0)).unwrap();
        let r_table = dlaa.record(&sampler([1, 1, 2], [3, 3], 0.0, 13.0)).unwrap();
        let r_border = dlaa.record(&sampler([1, 1, 2], [4, 4], 0.0, 13.0)).unwrap();
        let r_one_mip = dlaa.record(&sampler([1, 1, 2], [1, 1], 0.0, 0.5)).unwrap();
        let r_cmp = dlaa.record(&described([1, 1, 2], 0, 4)).unwrap();

        // Off: exact 16x + -1.5 bias (-0.5 + -1.0).
        let base_wrap = of(&dlaa, &r_wrap, None, 0);
        assert_eq!((base_wrap.Filter, base_wrap.MaxAnisotropy), (D3D12_FILTER_ANISOTROPIC, 16));
        near(base_wrap.MipLODBias, -1.5);
        assert_eq!(of(&dlaa, &r_table, None, 0).MaxAnisotropy, 16);

        // On at DLAA 1.0: surfaces capped at 8x and mip calmed +0.5 (-1.5 -> -1.0, keeping -0.5 upscaler bias for RT glass).
        let on_wrap = of(&dlaa, &r_wrap, None, NATIVE);
        assert_eq!((on_wrap.Filter, on_wrap.MaxAnisotropy), (D3D12_FILTER_ANISOTROPIC, 8));
        near(on_wrap.MipLODBias, -1.0);
        let on_decal = of(&dlaa, &r_decal, None, NATIVE);
        assert_eq!((on_decal.Filter, on_decal.MaxAnisotropy), (D3D12_FILTER_ANISOTROPIC, 8));
        near(on_decal.MipLODBias, -1.0);
        // Non-surface clamped/bordered/single-mip samplers revert to engine-own 1x trilinear.
        for r in [&r_table, &r_border, &r_one_mip] {
            let d = of(&dlaa, r, None, NATIVE);
            assert_eq!((d.Filter, d.MaxAnisotropy), (D3D12_FILTER_MIN_MAG_MIP_LINEAR, 1));
            near(d.MipLODBias, -0.5);
        }
        // Comparison sampler untouched.
        assert_eq!(of(&dlaa, &r_cmp, None, NATIVE).Filter, D3D12_FILTER_COMPARISON_MIN_MAG_MIP_LINEAR);

        // Slot accounting matches.
        assert_eq!(dlaa.native_effect(&r_wrap, None), (false, true, true));
        assert_eq!(dlaa.native_effect(&r_decal, None), (false, true, true));
        assert_eq!(dlaa.native_effect(&r_table, None), (true, false, false));
        assert_eq!(dlaa.native_effect(&r_border, None), (true, false, false));
        assert_eq!(dlaa.native_effect(&r_cmp, None), (false, false, false));

        // At DLSS Quality (0.667 < 0.95): surfaces cap at 8x, non-surfaces revert to 1x, but mip bias stays UNTOUCHED (-0.5 + -1.585 = -2.085).
        let qual = make((16, true), None, None, 0.0, NativeConfig::parse(None, None, Some(2.0 / 3.0)), || None);
        let rq_wrap = qual.record(&sampler([1, 1, 2], [1, 1], -1.585, 13.0)).unwrap();
        let rq_table = qual.record(&sampler([1, 1, 2], [3, 3], 0.0, 13.0)).unwrap();
        let dq_wrap = of(&qual, &rq_wrap, None, NATIVE);
        assert_eq!((dq_wrap.Filter, dq_wrap.MaxAnisotropy), (D3D12_FILTER_ANISOTROPIC, 8));
        near(dq_wrap.MipLODBias, -2.085);
        assert_eq!(of(&qual, &rq_table, None, NATIVE).Filter, D3D12_FILTER_MIN_MAG_MIP_LINEAR);
        assert_eq!(qual.native_effect(&rq_wrap, None), (false, true, false));

        // Monotonicity with ANISO_CAP=4, ANISO_AT_SPEED=4, finer=(4, true), and explicit player MIP_BIAS.
        let combo = make((16, true), Some(4), Some(4), 0.75, NativeConfig::parse(None, None, Some(1.0)), || None);
        let rc = combo.record(&sampler([1, 1, 2], [1, 1], -1.0, 13.0)).unwrap();
        assert_eq!(of(&combo, &rc, None, NATIVE | CAP).MaxAnisotropy, 4);
        assert_eq!(of(&combo, &rc, None, NATIVE | SPEED).MaxAnisotropy, 4);
        near(of(&combo, &rc, None, NATIVE | CALM).MipLODBias, -0.75);

        let low_finer = make((4, true), None, None, 0.0, NativeConfig::parse(None, None, Some(1.0)), || None);
        let rl = low_finer.record(&sampler([1, 1, 2], [1, 1], -1.0, 13.0)).unwrap();
        assert_eq!(of(&low_finer, &rl, None, NATIVE).MaxAnisotropy, 4);

        let player_bias = make((16, true), None, None, 0.0, NativeConfig::parse(None, None, Some(1.0)), || Some(-1.0));
        let rb = player_bias.record(&sampler([1, 1, 2], [1, 1], -1.0, 13.0)).unwrap();
        near(of(&player_bias, &rb, None, NATIVE).MipLODBias, -1.5);
        assert_eq!(player_bias.native_effect(&rb, None), (false, true, false));
    }

    #[test]
    fn native_samplers_log_line_formats_active_and_held() {
        let cfg = NativeConfig::parse(None, None, Some(1.0));
        let active = format_native_line(cfg, true, [54, 32, 18, 32], 300, 300, 900, 900, 4);
        assert!(active.contains("native samplers: active (cap 8x, calm +0.50 at scale >= 0.95); 32 surface capped, 18 non-surface reverted, 32 mip calmed of 54 slots; 300/300 frames active (900/900 in all, 4 heap swaps; XIAOHU_NATIVE_SAMPLERS)"), "{active}");
        let held = format_native_line(cfg, false, [54, 32, 18, 32], 0, 60, 900, 960, 5);
        assert!(held.contains("native samplers: held (cap 8x"), "{held}");
    }

    #[test]
    fn aniso_speed_free_caps_surfaces_reverts_non_surfaces_and_respects_player_aniso() {
        assert_eq!(SpeedFreeConfig::parse(None, Some(0.58)), SpeedFreeConfig { cap: 8, marks: true });
        assert_eq!(SpeedFreeConfig::parse(Some("4"), Some(1.0)), SpeedFreeConfig { cap: 4, marks: true });
        assert_eq!(SpeedFreeConfig::parse(Some("99"), None), SpeedFreeConfig { cap: 16, marks: false });
        assert!(!speed_free_allowed(false, false, true), "yields to explicit player aniso");
        assert!(speed_free_allowed(false, false, false) && speed_free_allowed(true, false, true) && speed_free_allowed(false, true, true));

        let s = Samplers {
            numbers: Numbers::new(16),
            origins: Some(Numbers::new(16)),
            finer: (16, true),
            bias: || None,
            follows: false,
            calm: || 0.0,
            aniso_cap: None,
            calm_mip: 0.0,
            seen: None,
            aniso_speed: None,
            native: None,
            speed_free: Some(SpeedFreeConfig::parse(None, Some(0.58))),
        };
        let sampler = |edges: [u32; 2], second: f32| {
            let mut w = described([1, 1, 2], 0, 0);
            w[6..8].copy_from_slice(&edges);
            (w[10], w[12]) = (13.0f32.to_bits(), second.to_bits());
            w
        };
        let of = |r: &Record, on| -> D3D12_SAMPLER_DESC { as_desc(&s.live(0, r, None, on).unwrap()) };
        let r_surf = s.record(&sampler([1, 1], -1.786)).unwrap();
        let r_table = s.record(&sampler([3, 3], 0.0)).unwrap();

        // Standing/walking (mask=0): untouched 16x.
        assert_eq!(of(&r_surf, 0).MaxAnisotropy, 16);
        assert_eq!(of(&r_table, 0).MaxAnisotropy, 16);
        // At speed (SPEED_FREE): surface capped at 8x, non-surface reverted to 1x trilinear, mip bias untouched.
        let d_surf = of(&r_surf, SPEED_FREE);
        assert_eq!((d_surf.Filter, d_surf.MaxAnisotropy), (D3D12_FILTER_ANISOTROPIC, 8));
        assert!((d_surf.MipLODBias - (-2.286)).abs() < 2e-3);
        let d_table = of(&r_table, SPEED_FREE);
        assert_eq!((d_table.Filter, d_table.MaxAnisotropy), (D3D12_FILTER_MIN_MAG_MIP_LINEAR, 1));

        let line = format_speed_free_line(SpeedFreeConfig::parse(None, Some(0.58)), true, true, 16.4, 240, 300, 720, 900);
        assert!(line.contains("capping at 8x + non-surface own (16.4 m/s); 240/300 frames capped (720/900 in all; XIAOHU_NATIVE_ANISO_SPEED_FREE)"), "{line}");
    }
}
