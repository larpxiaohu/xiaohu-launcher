//! Samplers as the host describes them, from the console's sampler
//! description (`CreateSamplerX`), which names the hardware's sampler
//! fields. (Immediate samplers in shader code come decoded with the
//! translation.)

use std::borrow::Cow;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Graphics::Direct3D12::*;
use xiaohu_shader::emit::StaticSampler;

/// Console secondary LOD bias range (signed 1.4 fixed-point: `[-2.0, 31/16]`).
const SEC_BIAS_MIN: f32 = -2.0;
const SEC_BIAS_MAX: f32 = 31.0 / 16.0;

/// D3D12 sampler `MipLODBias` limits (`D3D12_MIP_LOD_BIAS_MIN` / `_MAX`).
const TOTAL_BIAS_MIN: f32 = -16.0;
const TOTAL_BIAS_MAX: f32 = 15.99;

/// How the console's secondary sampler LOD bias (descriptor-heap word 12 and
/// immediate sampler word 2 bits 14-19, s1.4) is applied.
///
/// Controlled by `XIAOHU_SAMPLER_SEC_BIAS` (alias `VICTORY_SAMPLER_SEC_BIAS`):
/// - `off` (default): a heap sampler takes its whole secondary bias, an
///   immediate sampler none.
/// - `floor`: as `off`, but while DLSS answers, a filtered heap sampler's
///   negative secondary bias is limited to `log2(render_w / output_w)`. The
///   title writes one mip less than that, which a view's own scale tempers on
///   the console and nothing does here. No shader depends on it.
/// - `title`: adds `clamp(secondary, -2.0, 31/16)` to the primary LOD bias,
///   clamping the total to `[-16.0, 15.99]`.
/// - `upscaler`: as `title`, except a negative secondary bias is limited to
///   `log2(render_w / output_w)` (`<= 0.0`: `-1.0` at 0.5x Performance,
///   `-0.585` at 0.667x Quality, `0.0` at 1.0x DLAA).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecBiasMode {
    Off,
    Floor,
    Title,
    Upscaler,
}

impl SecBiasMode {
    /// Whether immediate samplers, which are part of the pipelines, take their secondary bias.
    const fn on_immediate(self) -> bool {
        matches!(self, Self::Title | Self::Upscaler)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Floor => "floor",
            Self::Title => "title",
            Self::Upscaler => "upscaler",
        }
    }

    /// Canonical disk shader-cache / readiness-key token (`None` when off, so
    /// the default keeps existing cache keys unchanged, and for `floor`, which
    /// no shader depends on).
    pub const fn cache_key(self) -> Option<&'static str> {
        match self {
            Self::Off | Self::Floor => None,
            Self::Title => Some("title"),
            Self::Upscaler => Some("upscaler"),
        }
    }
}

fn unquote_trimmed(value: &str) -> &str {
    let trimmed = value.trim();
    trimmed
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .map_or(trimmed, str::trim)
}

fn parse_sec_bias_mode_checked<'a>(
    primary: Option<&'a str>,
    alias: Option<&'a str>,
) -> (SecBiasMode, Option<(&'static str, &'a str)>) {
    let non_empty = |v: &&str| !v.trim().is_empty();
    let (var, raw) = if let Some(v) = primary.filter(non_empty) {
        ("XIAOHU_SAMPLER_SEC_BIAS", v)
    } else if let Some(v) = alias.filter(non_empty) {
        ("VICTORY_SAMPLER_SEC_BIAS", v)
    } else {
        return (SecBiasMode::Off, None);
    };
    let word = unquote_trimmed(raw);
    if word.is_empty()
        || word.eq_ignore_ascii_case("off")
        || word == "0"
        || word.eq_ignore_ascii_case("false")
        || word.eq_ignore_ascii_case("no")
    {
        (SecBiasMode::Off, None)
    } else if word.eq_ignore_ascii_case("floor") {
        (SecBiasMode::Floor, None)
    } else if word.eq_ignore_ascii_case("title") {
        (SecBiasMode::Title, None)
    } else if word.eq_ignore_ascii_case("upscaler") {
        (SecBiasMode::Upscaler, None)
    } else {
        (SecBiasMode::Off, Some((var, raw)))
    }
}

/// Pure parser for `XIAOHU_SAMPLER_SEC_BIAS` (alias `VICTORY_SAMPLER_SEC_BIAS`),
/// shared with `apps/xiaohu/src/preload.rs` so readiness and runtime keys agree.
pub fn parse_sec_bias_mode_str(primary: Option<&str>, alias: Option<&str>) -> SecBiasMode {
    parse_sec_bias_mode_checked(primary, alias).0
}

static SEC_BIAS_MODE: OnceLock<SecBiasMode> = OnceLock::new();

/// Effective `XIAOHU_SAMPLER_SEC_BIAS` mode for this process (resolved and
/// logged once; default `Off`).
#[inline]
pub fn sec_bias_mode() -> SecBiasMode {
    *SEC_BIAS_MODE.get_or_init(|| {
        let primary = std::env::var("XIAOHU_SAMPLER_SEC_BIAS").ok();
        let alias = std::env::var("VICTORY_SAMPLER_SEC_BIAS").ok();
        let (mode, bad) = parse_sec_bias_mode_checked(primary.as_deref(), alias.as_deref());
        if let Some((var, raw)) = bad {
            tracing::warn!(
                var,
                value = raw,
                "unrecognized secondary sampler bias mode; expected off, floor, title, or upscaler; leaving off"
            );
        }
        tracing::info!(
            mode = mode.as_str(),
            "sampler secondary LOD bias (XIAOHU_SAMPLER_SEC_BIAS)"
        );
        mode
    })
}

/// Resolves and logs `XIAOHU_SAMPLER_SEC_BIAS` once at device startup.
pub(crate) fn resolve_sec_bias_mode() -> SecBiasMode {
    sec_bias_mode()
}

/// Whether `aniso_16 = on` was requested via `settings.ini` / F1 before device startup.
static ANISO_16_ASKED: AtomicBool = AtomicBool::new(false);
static ANISO_16: OnceLock<bool> = OnceLock::new();

/// Parses `XIAOHU_ANISO_16` / `VICTORY_ANISO_16` without reading the process environment.
/// Returns `Some(bool)` when explicitly set to a recognized on/off token, else `None`.
pub fn parse_aniso_16_opt(primary: Option<&str>, alias: Option<&str>) -> Option<bool> {
    let parse_one = |raw: &str| -> Option<bool> {
        let word = unquote_trimmed(raw);
        if word.is_empty() {
            return None;
        }
        if word == "1"
            || word.eq_ignore_ascii_case("on")
            || word.eq_ignore_ascii_case("true")
            || word.eq_ignore_ascii_case("yes")
        {
            Some(true)
        } else if word == "0"
            || word.eq_ignore_ascii_case("off")
            || word.eq_ignore_ascii_case("false")
            || word.eq_ignore_ascii_case("no")
        {
            Some(false)
        } else {
            None
        }
    };
    let non_empty = |v: &&str| !v.trim().is_empty();
    if let Some(v) = primary.filter(non_empty) {
        parse_one(v)
    } else if let Some(v) = alias.filter(non_empty) {
        parse_one(v)
    } else {
        None
    }
}

/// Pure parser for `XIAOHU_ANISO_16` (alias `VICTORY_ANISO_16`, default OFF),
/// shared with `apps/xiaohu/src/preload.rs` so readiness and runtime keys agree.
pub fn parse_aniso_16_str(primary: Option<&str>, alias: Option<&str>) -> bool {
    parse_aniso_16_opt(primary, alias).unwrap_or(false)
}

/// Records the `aniso_16` choice from `settings.ini` / F1 before device startup.
pub fn ask_aniso_16(on: bool) {
    ANISO_16_ASKED.store(on, Ordering::Release);
}

/// Effective `XIAOHU_ANISO_16` switch for this process (latched once; default OFF).
/// Explicit environment variables (`XIAOHU_ANISO_16` / `VICTORY_ANISO_16`) take
/// precedence over `settings.ini` (`aniso_16 = on`).
#[inline]
pub fn aniso_16() -> bool {
    *ANISO_16.get_or_init(|| {
        let primary = std::env::var("XIAOHU_ANISO_16").ok();
        let alias = std::env::var("VICTORY_ANISO_16").ok();
        let enabled = parse_aniso_16_opt(primary.as_deref(), alias.as_deref())
            .unwrap_or_else(|| ANISO_16_ASKED.load(Ordering::Acquire));
        if enabled {
            tracing::info!("sampler 16x anisotropic override enabled (XIAOHU_ANISO_16=1)");
        }
        enabled
    })
}

/// Resolves and logs `XIAOHU_ANISO_16` once at device startup.
pub(crate) fn resolve_aniso_16() -> bool {
    aniso_16()
}

/// Whether this run filters at 16x, without fixing it ([`aniso_16`] does): what the menu's file
/// asks for ([`ask_aniso_16`]) until the first pipeline.
pub fn aniso_16_known() -> bool {
    ANISO_16.get().copied().unwrap_or_else(|| ANISO_16_ASKED.load(Ordering::Acquire))
}

/// Status string for the F1 settings menu.
pub fn aniso_16_status() -> String {
    if aniso_16_known() {
        "16x active".to_owned()
    } else {
        "off (title default)".to_owned()
    }
}

/// Whether D3D12 filter value `filter` is a standard (non-comparison, non-min/max)
/// anisotropic filter (`0x54` = aniso point-mip, `0x55` = aniso linear-mip).
/// Point, linear, comparison (`0x80..=0xDF`), and min/max reduction samplers return `false`.
#[inline]
pub(crate) const fn is_aniso_upgrade_filter(filter: u32) -> bool {
    matches!(filter, 0x54 | 0x55)
}

/// When `enabled` is true and `desc` uses a standard anisotropic filter,
/// forces `MaxAnisotropy` to `16`. Point, linear, comparison, and min/max
/// samplers are left untouched.
#[inline]
pub(crate) fn apply_aniso_16_desc_with(desc: &mut D3D12_SAMPLER_DESC, enabled: bool) {
    if enabled && is_aniso_upgrade_filter(desc.Filter.0 as u32) {
        desc.MaxAnisotropy = 16;
    }
}

/// Applies [`aniso_16`] to a host [`D3D12_SAMPLER_DESC`] (dynamic heap sampler).
#[inline]
pub(crate) fn apply_aniso_16_desc(desc: &mut D3D12_SAMPLER_DESC) {
    apply_aniso_16_desc_with(desc, aniso_16());
}

/// Recommended negative LOD bias floor `log2(render_w / output_w)` (`<= 0.0`).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn upscaler_bias_floor(render_w: u32, output_w: u32) -> f32 {
    if render_w == 0 || output_w == 0 {
        return 0.0;
    }
    upscaler_bias_floor_from_ratio(render_w as f32 / output_w as f32)
}

/// Recommended negative LOD bias floor from a `render_w / output_w` ratio (`<= 0.0`).
pub(crate) fn upscaler_bias_floor_from_ratio(ratio: f32) -> f32 {
    if !ratio.is_finite() || ratio <= 0.0 {
        return 0.0;
    }
    ratio.clamp(1.0 / 16.0, 1.0).log2().min(0.0)
}

/// Combines primary and secondary sampler LOD bias according to `mode`.
///
/// Where the mode leaves immediate samplers alone, returns `primary` untouched.
pub(crate) fn combine_bias(
    primary: f32,
    secondary: f32,
    mode: SecBiasMode,
    upscaler_floor: f32,
) -> f32 {
    if !mode.on_immediate() {
        return primary;
    }
    let sec = if secondary.is_finite() {
        secondary.clamp(SEC_BIAS_MIN, SEC_BIAS_MAX)
    } else {
        0.0
    };
    let sec = match mode {
        SecBiasMode::Upscaler if sec < 0.0 => {
            let floor = if upscaler_floor.is_finite() {
                upscaler_floor.min(0.0)
            } else {
                0.0
            };
            sec.max(floor)
        }
        _ => sec,
    };
    let base = if primary.is_finite() { primary } else { 0.0 };
    (base + sec).clamp(TOTAL_BIAS_MIN, TOTAL_BIAS_MAX)
}

/// `words[12]` of a console sampler description, a negative one limited to
/// `floor` where the sampler filters between mips: not one that compares, takes
/// a minimum or maximum, reads points only, or stays on one mip.
fn floored_secondary(words: &[u32; 27], floor: f32) -> f32 {
    let f = |i: usize| f32::from_bits(words[i]);
    let secondary = f(12);
    const LESS: u32 = 2;
    const GREATER_EQUAL: u32 = 7;
    let plain = !matches!(words[5], 1 | 2) && !(LESS..=GREATER_EQUAL).contains(&words[16]);
    let filtered = words[1] != 0 || words[2] != 0;
    let min_lod = finite_lod(f(9), 0.0);
    let mipped = words[3] != 0 && min_lod < finite_lod(f(10), min_lod);
    if plain && filtered && mipped && secondary.is_finite() && secondary < 0.0 && !floor.is_nan() {
        secondary.max(floor.min(0.0))
    } else {
        secondary
    }
}

/// Whether the title's one-tap point samplers read one texel here too
/// (`XIAOHU_POINT_SAMPLERS`, alias `VICTORY_POINT_SAMPLERS`, default off).
pub(crate) fn exact_points() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_core::switch::on_either("XIAOHU_POINT_SAMPLERS", "VICTORY_POINT_SAMPLERS");
        if on {
            tracing::info!("samplers: the title's one-tap point samplers read one texel (XIAOHU_POINT_SAMPLERS=1)");
        }
        on
    })
}

/// Whether a console sampler description asks for the hardware's anisotropic
/// point filter (code 2) with a single tap: it reads the nearest texel, as
/// code 0 does. The title writes its plain point samplers this way (its filter
/// 0 becomes the codes 2 and 2 with an anisotropy of 1; only a filter with the
/// anisotropic bit gets code 3). The host's anisotropic filters (`0x54`,
/// `0x55`) are linear in both directions whatever their anisotropy.
fn one_tap(words: &[u32; 27]) -> bool {
    let codes = [words[1], words[2]];
    codes.contains(&2) && !codes.contains(&3) && words[13] <= 1
}

/// `words` with the point filter's own code where [`one_tap`] holds.
fn with_exact_points(words: &[u32; 27]) -> [u32; 27] {
    let mut exact = *words;
    if one_tap(words) {
        for code in &mut exact[1..=2] {
            if *code == 2 {
                *code = 0;
            }
        }
    }
    exact
}

/// Names each slot of the title's sampler heap that gets a [`one_tap`] sampler
/// once; whether it was told now. Its shaders name the samplers of its
/// materials by slot (64 to 84), so the line says which of their reads
/// `XIAOHU_POINT_SAMPLERS` changes. Called where the host's slot is made: the
/// title describes its samplers in a heap no shader sees and copies them.
pub(crate) fn note_point_slot(words: &[u32; 27], slot: u32) -> bool {
    use std::sync::atomic::AtomicU64;
    // A bit for each of the 2,048 samplers a heap can have. A slot past them
    // cannot be; it would be told each time rather than not at all.
    static TOLD: [AtomicU64; 32] = [const { AtomicU64::new(0) }; 32];
    if !one_tap(words) {
        return false;
    }
    let bit = 1u64 << (slot % 64);
    let told = TOLD
        .get(slot as usize / 64)
        .is_some_and(|slots| slots.fetch_or(bit, Ordering::Relaxed) & bit != 0);
    if told {
        return false;
    }
    tracing::info!(
        slot,
        mip = words[3],
        address = ?&words[6..=8],
        compare = words[16],
        one_texel = exact_points() && crate::perf_flags::sampler_sanitize(),
        "sampler: the title reads one texel through this slot (one_texel=false: smoothed here; XIAOHU_POINT_SAMPLERS)"
    );
    true
}

/// The limit [`SecBiasMode::Floor`] sets now: none unless DLSS answers.
fn dlss_bias_floor() -> f32 {
    if crate::dlss::on() && crate::dlss::upscaler() == crate::dlss::DLSS {
        upscaler_bias_floor_from_ratio(crate::dlss::active_render_ratio())
    } else {
        f32::NEG_INFINITY
    }
}

/// The fields both forms share.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Fields {
    /// Point 0, bilinear 1, anisotropic point 2, anisotropic bilinear 3.
    mag: u32,
    min: u32,
    /// None 0, point 1, linear 2.
    mip: u32,
    /// Plain 0, minimum 1, maximum 2.
    mode: u32,
    /// Host address modes.
    address: [u32; 3],
    anisotropy: u32,
    /// Host comparison function.
    compare: u32,
    min_lod: f32,
    max_lod: f32,
    /// LOD bias, then secondary bias.
    bias: [f32; 2],
    border: [f32; 4],
}

impl Fields {
    /// Converts console sampler fields into a sanitized D3D12 descriptor.
    ///
    /// `aniso_point_mip`: whether the host supports anisotropic filtering
    /// with point mips ([`aniso_point_mip`]).
    fn host(&self, aniso_point_mip: bool) -> D3D12_SAMPLER_DESC {
        let linear = |f: u32| u32::from(f == 1 || f == 3);
        let aniso = self.mag >= 2 || self.min >= 2;
        // The console compares when the instruction says so, with the
        // sampler's function; the host needs a comparison sampler for that.
        // A sampler given a real test (less ... greater-or-equal) is one;
        // never, always and none are plain samplers.
        const LESS: u32 = 2;
        const GREATER_EQUAL: u32 = 7;
        let compares = (LESS..=GREATER_EQUAL).contains(&self.compare);
        let reduction = match self.mode {
            1 => 2,
            2 => 3,
            _ => u32::from(compares),
        };
        let filter = if aniso {
            // Anisotropic with point mips where the host supports it
            // (`D3D12_OPTIONS19::AnisoFilterWithPointMipSupported`); else
            // with linear mips (`0x55`), the nearest legal filter.
            0x54 | u32::from(self.mip == 2 || !aniso_point_mip)
        } else {
            linear(self.min) << 4 | linear(self.mag) << 2 | u32::from(self.mip == 2)
        };
        let min_lod = finite_lod(self.min_lod, 0.0);
        // Without a mip filter the console clamps sampling to `min_lod`.
        let max_lod = if self.mip == 0 {
            min_lod
        } else {
            finite_lod(self.max_lod, min_lod).max(min_lod)
        };
        D3D12_SAMPLER_DESC {
            Filter: D3D12_FILTER((reduction << 7 | filter) as i32),
            AddressU: address_mode(self.address[0]),
            AddressV: address_mode(self.address[1]),
            AddressW: address_mode(self.address[2]),
            // Both bias words add, as an immediate sampler's two fields do.
            // A title may set either alone: an upscaler's bias can sit in
            // the secondary word with the first at zero. The secondary word
            // is not first clamped to the range of the hardware's 6-bit
            // signed 1.4 field ([-2.0, 1.9375]), so aggressive upscaling
            // modes such as Ultra Performance (`log2(1/3) - 1`) keep their
            // full bias within D3D12's range.
            MipLODBias: xiaohu_shader::emit::lod_bias(self.bias[0], self.bias[1]),
            MaxAnisotropy: if aniso {
                self.anisotropy.clamp(1, 16)
            } else {
                1
            },
            ComparisonFunc: if reduction == 1 {
                comparison_func(self.compare)
            } else {
                D3D12_COMPARISON_FUNC_NEVER
            },
            BorderColor: self.border.map(border_component),
            MinLOD: min_lod,
            MaxLOD: max_lod,
        }
    }

    /// Exact 3.3.0 console-to-D3D12 sampler mapping (rollback path for
    /// `XIAOHU_SAMPLER_SANITIZE=0`): always emits `0x55` for anisotropic
    /// filters and forwards address, bias, comparison (`compare.max(1)`),
    /// border color, and LOD fields without clamping or NaN substitution.
    fn host_legacy(&self) -> D3D12_SAMPLER_DESC {
        let linear = |f: u32| u32::from(f == 1 || f == 3);
        let aniso = self.mag >= 2 || self.min >= 2;
        // The console compares when the instruction says so, with the
        // sampler's function; the host needs a comparison sampler for that.
        // A sampler given a real test (less ... greater-or-equal) is one;
        // never, always and none are plain samplers.
        const LESS: u32 = 2;
        const GREATER_EQUAL: u32 = 7;
        let compares = (LESS..=GREATER_EQUAL).contains(&self.compare);
        let reduction = match self.mode {
            1 => 2,
            2 => 3,
            _ => u32::from(compares),
        };
        let filter = if aniso {
            0x55
        } else {
            linear(self.min) << 4 | linear(self.mag) << 2 | u32::from(self.mip == 2)
        };
        D3D12_SAMPLER_DESC {
            Filter: D3D12_FILTER((reduction << 7 | filter) as i32),
            AddressU: D3D12_TEXTURE_ADDRESS_MODE(self.address[0] as i32),
            AddressV: D3D12_TEXTURE_ADDRESS_MODE(self.address[1] as i32),
            AddressW: D3D12_TEXTURE_ADDRESS_MODE(self.address[2] as i32),
            MipLODBias: self.bias[0],
            MaxAnisotropy: if aniso {
                self.anisotropy.clamp(1, 16)
            } else {
                1
            },
            ComparisonFunc: D3D12_COMPARISON_FUNC(self.compare.max(1) as i32),
            BorderColor: self.border,
            MinLOD: self.min_lod,
            // Without a mip filter the console samples mip 0 only.
            MaxLOD: if self.mip == 0 {
                self.min_lod
            } else {
                self.max_lod
            },
        }
    }
}

/// Queries `device` directly for `D3D12_OPTIONS19::AnisoFilterWithPointMipSupported`.
/// Older runtimes may reject `D3D12_FEATURE_D3D12_OPTIONS19`, which means no.
fn query_aniso_point_mip(device: &ID3D12Device) -> bool {
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS19::default();
    // SAFETY: `device` is a live shared `ID3D12Device` COM reference upheld by
    // the caller, `options` is an initialized stack-local
    // `D3D12_FEATURE_DATA_D3D12_OPTIONS19` exclusively owned here, and the
    // `D3D12_FEATURE_D3D12_OPTIONS19` query matches its exact type and byte
    // size. Older runtimes may fail the query, which maps to unsupported.
    unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS19,
            (&raw mut options).cast(),
            size_of_val(&options) as u32,
        )
    }
    .is_ok()
        && options.AnisoFilterWithPointMipSupported.as_bool()
}

/// Whether `device` filters anisotropically with point mips
/// (`D3D12_OPTIONS19`, optional): queried once for the host device. Older
/// runtimes do not know the query, which means no.
pub(crate) fn aniso_point_mip(device: &ID3D12Device) -> bool {
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    *SUPPORTED.get_or_init(|| query_aniso_point_mip(device))
}

/// Maps a console address mode (`1..=5`) to host D3D12, falling back to `CLAMP`.
fn address_mode(mode: u32) -> D3D12_TEXTURE_ADDRESS_MODE {
    match mode {
        1..=5 => D3D12_TEXTURE_ADDRESS_MODE(mode as i32),
        _ => D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
    }
}

/// Maps a console comparison function (`1..=8`) to host D3D12, falling back to `NEVER`.
fn comparison_func(func: u32) -> D3D12_COMPARISON_FUNC {
    match func {
        1..=8 => D3D12_COMPARISON_FUNC(func as i32),
        _ => D3D12_COMPARISON_FUNC_NEVER,
    }
}

/// Sanitizes an LOD bound for D3D12, substituting `fallback` for `NaN` and clamping infinities.
fn finite_lod(value: f32, fallback: f32) -> f32 {
    if value.is_nan() {
        fallback
    } else {
        value.clamp(-D3D12_FLOAT32_MAX, D3D12_FLOAT32_MAX)
    }
}

/// Sanitizes a border color component for D3D12, replacing `NaN` with `0.0` and clamping to `[0.0, 1.0]`.
fn border_component(value: f32) -> f32 {
    if value.is_nan() {
        0.0
    } else {
        value.clamp(
            D3D12_MIN_BORDER_COLOR_COMPONENT,
            D3D12_MAX_BORDER_COLOR_COMPONENT,
        )
    }
}

/// The console's sampler description (27 words): flags, magnification,
/// minification, mip and depth filters, filter mode, three address modes,
/// minimum and maximum LOD, LOD bias, secondary bias, anisotropy, its bias
/// and threshold, comparison, border color, then tuning words.
///
/// `aniso_point_mip`: as [`aniso_point_mip`] reports. Ignored when
/// `XIAOHU_SAMPLER_SANITIZE=0`, which reproduces the exact 3.3.0 description.
pub(crate) fn console(words: &[u32; 27], aniso_point_mip: bool) -> D3D12_SAMPLER_DESC {
    note_console(words);
    let mode = sec_bias_mode();
    let upscaler_floor = match mode {
        SecBiasMode::Upscaler => upscaler_bias_floor_from_ratio(crate::dlss::active_render_ratio()),
        SecBiasMode::Floor => dlss_bias_floor(),
        SecBiasMode::Off | SecBiasMode::Title => 0.0,
    };
    let sanitize = crate::perf_flags::sampler_sanitize();
    let asked = Asked {
        points: exact_points(),
        aniso_16: aniso_16(),
    };
    console_asked(
        words,
        mode,
        upscaler_floor,
        aniso_point_mip,
        sanitize,
        asked,
    )
}

/// What a player's switches ask of the heap's samplers beside the bias.
#[derive(Debug, Clone, Copy)]
struct Asked {
    /// [`exact_points`].
    points: bool,
    /// [`aniso_16`].
    aniso_16: bool,
}

/// Pure core of [`console`]. `XIAOHU_SAMPLER_SANITIZE=0` keeps the exact 3.3.0
/// description, so the points stay smoothed there. 16x never reaches a
/// [`one_tap`] sampler, smoothed or not: it is none of the title's
/// anisotropic ones.
fn console_asked(
    words: &[u32; 27],
    mode: SecBiasMode,
    upscaler_floor: f32,
    aniso_point_mip: bool,
    sanitize: bool,
    asked: Asked,
) -> D3D12_SAMPLER_DESC {
    let exact;
    let read = if asked.points && sanitize {
        exact = with_exact_points(words);
        &exact
    } else {
        words
    };
    let mut desc =
        console_with_mode_and_sanitize(read, mode, upscaler_floor, aniso_point_mip, sanitize);
    apply_aniso_16_desc_with(&mut desc, asked.aniso_16 && !one_tap(words));
    desc
}

/// Pure core of [`console`] with sanitization enabled (default): applies
/// `words[12]` (secondary LOD bias) under `mode` and `upscaler_floor`
/// (untouched when `mode == SecBiasMode::Off`).
#[cfg(test)]
pub(crate) fn console_with_mode(
    words: &[u32; 27],
    mode: SecBiasMode,
    upscaler_floor: f32,
    aniso_point_mip: bool,
) -> D3D12_SAMPLER_DESC {
    console_with_mode_and_sanitize(words, mode, upscaler_floor, aniso_point_mip, true)
}

/// Pure core of [`console`] parameterized over both secondary-bias mode and
/// `sanitize` (`true` = post/next-331 sanitized + aniso point-mip; `false` =
/// exact 3.3.0 description).
pub(crate) fn console_with_mode_and_sanitize(
    words: &[u32; 27],
    mode: SecBiasMode,
    upscaler_floor: f32,
    aniso_point_mip: bool,
    sanitize: bool,
) -> D3D12_SAMPLER_DESC {
    let f = |i: usize| f32::from_bits(words[i]);
    let secondary_bias = match mode {
        SecBiasMode::Upscaler => {
            let raw_sec = f(12);
            if raw_sec.is_finite() && raw_sec < 0.0 {
                let floor = if upscaler_floor.is_finite() {
                    upscaler_floor.min(0.0)
                } else {
                    0.0
                };
                raw_sec.max(floor)
            } else {
                raw_sec
            }
        }
        SecBiasMode::Floor => floored_secondary(words, upscaler_floor),
        SecBiasMode::Off | SecBiasMode::Title => f(12),
    };
    let fields = Fields {
        mag: words[1],
        min: words[2],
        mip: words[3],
        mode: words[5],
        address: [words[6], words[7], words[8]],
        min_lod: f(9),
        max_lod: f(10),
        bias: [f(11), secondary_bias],
        anisotropy: words[13],
        compare: words[16],
        border: [f(17), f(18), f(19), f(20)],
    };
    if sanitize {
        fields.host(aniso_point_mip)
    } else {
        fields.host_legacy()
    }
}

/// Applies the active [`sec_bias_mode`] and `XIAOHU_SAMPLER_SANITIZE` policy
/// to a stage's decoded immediate [`StaticSampler`] list using the raw console
/// sampler words (`raw_words`: word 2 bits 0-13 = signed 5.8 primary bias,
/// bits 14-19 = signed 1.4 secondary bias).
///
/// `StaticSampler::from_words` decodes only the primary LOD bias so default
/// `XIAOHU_SAMPLER_SEC_BIAS=off` preserves the exact existing picture without
/// applying secondary bias on immediate samplers.
///
/// Returns `(effective_samplers, used_secondary_bias)`:
/// - When `XIAOHU_SAMPLER_SANITIZE=0` or `mode == SecBiasMode::Off`: borrows
///   `static_samplers` with zero allocation and `false`.
/// - When `mode == SecBiasMode::Title` and any sampler has non-zero secondary
///   bias bits (or primary bias outside D3D12's `[-16.0, 15.99]`): sums primary
///   and `s1.4` secondary bias via [`xiaohu_shader::emit::lod_bias`] and returns `true`.
/// - When `mode == SecBiasMode::Upscaler` and any sampler has non-zero
///   secondary bias bits: recomputes `mip_lod_bias` from the raw primary and
///   upscaler-floored secondary bias and returns `true`.
pub(crate) fn effective_static_samplers<'a>(
    static_samplers: &'a [StaticSampler],
    raw_words: &[[u32; 4]],
) -> (Cow<'a, [StaticSampler]>, bool) {
    let sanitize = crate::perf_flags::sampler_sanitize();
    let mode = sec_bias_mode();
    let force_aniso_16 = aniso_16();
    if static_samplers.is_empty()
        || (!force_aniso_16 && (!sanitize || !mode.on_immediate() || raw_words.is_empty()))
    {
        return (Cow::Borrowed(static_samplers), false);
    }
    let upscaler_floor = if mode == SecBiasMode::Upscaler {
        upscaler_bias_floor_from_ratio(crate::dlss::active_render_ratio())
    } else {
        0.0
    };
    apply_static_samplers_with_options(
        static_samplers,
        raw_words,
        mode,
        upscaler_floor,
        sanitize,
        force_aniso_16,
    )
}

/// Pure core of [`effective_static_samplers`] with sanitization enabled.
#[cfg(test)]
pub(crate) fn apply_static_samplers_sec_bias<'a>(
    static_samplers: &'a [StaticSampler],
    raw_words: &[[u32; 4]],
    mode: SecBiasMode,
    upscaler_floor: f32,
) -> (Cow<'a, [StaticSampler]>, bool) {
    apply_static_samplers_with_options(
        static_samplers,
        raw_words,
        mode,
        upscaler_floor,
        true,
        false,
    )
}

/// Pure core of [`effective_static_samplers`] parameterized over both
/// secondary-bias mode and `sanitize` (`XIAOHU_SAMPLER_SANITIZE`).
#[cfg(test)]
pub(crate) fn apply_static_samplers_sec_bias_with_sanitize<'a>(
    static_samplers: &'a [StaticSampler],
    raw_words: &[[u32; 4]],
    mode: SecBiasMode,
    upscaler_floor: f32,
    sanitize: bool,
) -> (Cow<'a, [StaticSampler]>, bool) {
    apply_static_samplers_with_options(
        static_samplers,
        raw_words,
        mode,
        upscaler_floor,
        sanitize,
        false,
    )
}

/// Pure core of [`effective_static_samplers`] parameterized over secondary-bias
/// mode, sanitization (`XIAOHU_SAMPLER_SANITIZE`), and 16x anisotropic override
/// (`XIAOHU_ANISO_16`).
pub(crate) fn apply_static_samplers_with_options<'a>(
    static_samplers: &'a [StaticSampler],
    raw_words: &[[u32; 4]],
    mode: SecBiasMode,
    upscaler_floor: f32,
    sanitize: bool,
    force_aniso_16: bool,
) -> (Cow<'a, [StaticSampler]>, bool) {
    if static_samplers.is_empty() {
        return (Cow::Borrowed(static_samplers), false);
    }
    let any_sec = sanitize
        && mode.on_immediate()
        && !raw_words.is_empty()
        && static_samplers
            .iter()
            .zip(raw_words.iter())
            .any(|(_, w)| (w[2] >> 14) & 0x3F != 0);
    let any_aniso_16 = force_aniso_16
        && static_samplers
            .iter()
            .any(|s| is_aniso_upgrade_filter(s.filter) && s.max_anisotropy != 16);
    if !any_sec && !any_aniso_16 {
        return (Cow::Borrowed(static_samplers), false);
    }
    let mut out = static_samplers.to_vec();
    if any_sec {
        for (s, w) in out.iter_mut().zip(raw_words.iter()) {
            let sec = immediate_secondary_bias(w[2]);
            if sec != 0.0 {
                s.mip_lod_bias = match mode {
                    SecBiasMode::Title => {
                        xiaohu_shader::emit::lod_bias(immediate_primary_bias(w[2]), sec)
                    }
                    SecBiasMode::Upscaler => {
                        combine_bias(immediate_primary_bias(w[2]), sec, mode, upscaler_floor)
                    }
                    SecBiasMode::Off | SecBiasMode::Floor => unreachable!(),
                };
            }
        }
    }
    if any_aniso_16 {
        for s in &mut out {
            if is_aniso_upgrade_filter(s.filter) {
                s.max_anisotropy = 16;
            }
        }
    }
    (Cow::Owned(out), any_sec)
}

/// Distinct sampler bias words logged per path (log only, 13 Dec 2026: the
/// secondary bias is dropped from both paths; what the title writes there
/// is to be seen before anything uses it).
const BIAS_SEEN: usize = 16;

/// Up to [`BIAS_SEEN`] distinct keys, lock free; [`EMPTY`] marks a free
/// place. Plain relaxed loads avoid locked `compare_exchange` on hits and
/// occupied slots; once all [`BIAS_SEEN`] places are filled, `full` lets
/// callers return after one relaxed load.
struct Seen {
    slots: [std::sync::atomic::AtomicU64; BIAS_SEEN],
    full: std::sync::atomic::AtomicBool,
}

const EMPTY: u64 = u64::MAX;

impl Seen {
    const fn new() -> Self {
        Self {
            slots: [const { std::sync::atomic::AtomicU64::new(EMPTY) }; BIAS_SEEN],
            full: std::sync::atomic::AtomicBool::new(false),
        }
    }

    #[inline]
    fn is_full(&self) -> bool {
        self.full.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Whether `key` is new here (and now kept); false once full.
    fn first(&self, key: u64) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        if self.full.load(Relaxed) {
            return false;
        }
        for (i, place) in self.slots.iter().enumerate() {
            let cur = place.load(Relaxed);
            if cur == key {
                return false;
            }
            if cur != EMPTY {
                continue;
            }
            match place.compare_exchange(EMPTY, key, Relaxed, Relaxed) {
                Ok(_) => {
                    if i + 1 == BIAS_SEEN {
                        self.full.store(true, Relaxed);
                    }
                    return true;
                }
                Err(k) if k == key => return false,
                Err(_) => {}
            }
        }
        self.full.store(true, Relaxed);
        false
    }
}

/// The primary LOD bias of an immediate sampler's word 2 (bits 0-13,
/// signed 5.8: -32 to 31.99609375).
pub(crate) fn immediate_primary_bias(word2: u32) -> f32 {
    (((word2 & 0x3FFF) << 18) as i32 >> 18) as f32 / 256.0
}

/// The secondary LOD bias of an immediate sampler's word 2 (bits 14-19,
/// signed 1.4: -2 to 1.9375).
pub(crate) fn immediate_secondary_bias(word2: u32) -> f32 {
    (((word2 >> 14 & 0x3F) << 26) as i32 >> 26) as f32 / 16.0
}

/// Logs a descriptor-heap sampler's LOD bias (word 11) and secondary bias
/// (word 12) the first time each pair is seen, up to [`BIAS_SEEN`] pairs.
pub(crate) fn note_console(words: &[u32; 27]) {
    static SEEN: Seen = Seen::new();
    if SEEN.is_full() {
        return;
    }
    let key = u64::from(words[11]) << 32 | u64::from(words[12]);
    if SEEN.first(key) {
        tracing::info!(
            mode = sec_bias_mode().as_str(),
            bias = f32::from_bits(words[11]),
            secondary = f32::from_bits(words[12]),
            raw11 = format_args!("{:#010x}", words[11]),
            raw12 = format_args!("{:#010x}", words[12]),
            aniso_bias = f32::from_bits(words[14]),
            aniso_threshold = f32::from_bits(words[15]),
            "sampler bias words (descriptor heap): new pair (up to 16)"
        );
    }
}

/// Logs an immediate sampler's word 2 the first time each LOD bias and
/// non-zero secondary bias (bits 14-19) is seen, up to [`BIAS_SEEN`] values.
pub(crate) fn note_immediate(words: &[[u32; 4]]) {
    static SEEN: Seen = Seen::new();
    if SEEN.is_full() {
        return;
    }
    for w in words {
        if w[2] >> 14 & 0x3F == 0 {
            continue;
        }
        if SEEN.first(u64::from(w[2] & 0xF_FFFF)) {
            tracing::info!(
                mode = sec_bias_mode().as_str(),
                bias_f = (((w[2] & 0x3FFF) << 18) as i32 >> 18) as f32 / 256.0,
                secondary = immediate_secondary_bias(w[2]),
                word2 = format_args!("{:#010x}", w[2]),
                "sampler bias words (immediate): new value (up to 16)"
            );
        }
    }
}

#[cfg(test)]
mod bias_note_tests {
    use std::borrow::Cow;

    use xiaohu_shader::emit::StaticSampler;

    use super::{
        BIAS_SEEN, SecBiasMode, Seen, apply_static_samplers_sec_bias, combine_bias,
        console_with_mode, immediate_secondary_bias, note_console, note_immediate,
        parse_sec_bias_mode_checked, parse_sec_bias_mode_str, sec_bias_mode, upscaler_bias_floor,
        upscaler_bias_floor_from_ratio,
    };

    #[test]
    fn secondary_bias_is_signed_one_point_four_in_bits_14_to_19() {
        assert_eq!(immediate_secondary_bias(0x20 << 14), -2.0);
        assert_eq!(immediate_secondary_bias(0x1F << 14), 1.9375);
        assert_eq!(immediate_secondary_bias(0x3F << 14), -0.0625);
        assert_eq!(immediate_secondary_bias(0x10 << 14), 1.0);
        // Neighbouring fields do not leak in.
        assert_eq!(immediate_secondary_bias(0x3FFF | 0x3 << 20), 0.0);
    }

    #[test]
    fn seen_keeps_distinct_keys_once_until_full() {
        let s = Seen::new();
        assert!(!s.is_full());
        assert!(s.first(0));
        assert!(!s.first(0));
        assert!(!s.is_full());
        assert!(s.first(7));
        assert!(!s.first(7));
        assert!(!s.is_full());
        for k in 100..100 + BIAS_SEEN as u64 - 3 {
            assert!(s.first(k));
            assert!(!s.is_full());
        }
        // Claiming the final slot marks the table full.
        assert!(s.first(100 + BIAS_SEEN as u64 - 3));
        assert!(s.is_full());
        // Full: nothing new is kept; kept keys stay seen; fast path stays active.
        assert!(!s.first(9999));
        assert!(!s.first(7));
        assert!(s.is_full());
    }

    #[test]
    fn notes_do_not_panic_and_leave_the_descriptor_alone() {
        let mut words = [0u32; 27];
        words[10] = 13.0f32.to_bits();
        words[11] = 0.5f32.to_bits();
        words[12] = (-2.0f32).to_bits();
        let before = super::console(&words, true);
        note_console(&words);
        note_console(&words);
        assert_eq!(before.MipLODBias, -1.5);
        note_immediate(&[[0, 0, 0x20 << 14 | 0x80, 0], [0, 0, 0, 0]]);
    }

    #[test]
    fn parse_sec_bias_mode_words_aliases_and_cache_keys() {
        assert_eq!(parse_sec_bias_mode_checked(None, None), (SecBiasMode::Off, None));
        assert_eq!(parse_sec_bias_mode_checked(Some(""), Some("  ")), (SecBiasMode::Off, None));
        for off in ["off", " OFF ", "0", "false", "no", "\"off\""] {
            assert_eq!(parse_sec_bias_mode_checked(Some(off), None), (SecBiasMode::Off, None), "{off:?}");
            assert_eq!(parse_sec_bias_mode_checked(None, Some(off)), (SecBiasMode::Off, None), "alias {off:?}");
        }
        for title in ["title", " TITLE ", "\"title\""] {
            assert_eq!(parse_sec_bias_mode_checked(Some(title), None), (SecBiasMode::Title, None), "{title:?}");
            assert_eq!(parse_sec_bias_mode_checked(None, Some(title)), (SecBiasMode::Title, None), "alias {title:?}");
        }
        for up in ["upscaler", " Upscaler ", "\"upscaler\""] {
            assert_eq!(parse_sec_bias_mode_checked(Some(up), None), (SecBiasMode::Upscaler, None), "{up:?}");
            assert_eq!(parse_sec_bias_mode_checked(None, Some(up)), (SecBiasMode::Upscaler, None), "alias {up:?}");
        }
        // XIAOHU_ takes precedence over VICTORY_ when non-empty.
        assert_eq!(parse_sec_bias_mode_str(Some("off"), Some("title")), SecBiasMode::Off);
        assert_eq!(parse_sec_bias_mode_str(Some("title"), Some("upscaler")), SecBiasMode::Title);
        assert_eq!(parse_sec_bias_mode_str(Some("   "), Some("upscaler")), SecBiasMode::Upscaler);
        // Unrecognized non-empty primary warns and stays off without falling back to alias.
        let (mode, bad) = parse_sec_bias_mode_checked(Some("1"), Some("title"));
        assert_eq!(mode, SecBiasMode::Off);
        assert_eq!(bad, Some(("XIAOHU_SAMPLER_SEC_BIAS", "1")));
        let (mode, bad) = parse_sec_bias_mode_checked(None, Some("bogus"));
        assert_eq!(mode, SecBiasMode::Off);
        assert_eq!(bad, Some(("VICTORY_SAMPLER_SEC_BIAS", "bogus")));
        // Cache key tokens.
        assert_eq!(SecBiasMode::Off.cache_key(), None);
        assert_eq!(parse_sec_bias_mode_str(Some(" Floor "), None), SecBiasMode::Floor);
        assert_eq!(SecBiasMode::Floor.cache_key(), None, "no shader depends on it");
        assert_eq!(SecBiasMode::Title.cache_key(), Some("title"));
        assert_eq!(SecBiasMode::Upscaler.cache_key(), Some("upscaler"));
    }

    #[test]
    fn upscaler_bias_floor_matches_log2_render_over_output() {
        assert_eq!(upscaler_bias_floor(1920, 3840), -1.0);
        assert_eq!(upscaler_bias_floor(3840, 3840), 0.0);
        assert_eq!(upscaler_bias_floor(4096, 3840), 0.0);
        assert_eq!(upscaler_bias_floor(0, 3840), 0.0);
        assert_eq!(upscaler_bias_floor(1920, 0), 0.0);
        assert!((upscaler_bias_floor(2560, 3840) - (2560.0f32 / 3840.0).log2()).abs() < 1e-6);
        assert!((upscaler_bias_floor(2224, 3840) - (2224.0f32 / 3840.0).log2()).abs() < 1e-6);
        assert_eq!(upscaler_bias_floor_from_ratio(f32::NAN), 0.0);
        assert_eq!(upscaler_bias_floor_from_ratio(-0.5), 0.0);
    }

    #[test]
    fn console_applies_secondary_bias_under_each_mode() {
        let mut words = [0u32; 27];
        words[10] = 13.0f32.to_bits();
        words[11] = 0.0f32.to_bits();
        words[12] = (-2.0f32).to_bits();

        let perf_floor = upscaler_bias_floor(1920, 3840);
        let quality_floor = upscaler_bias_floor(2560, 3840);
        let dlaa_floor = upscaler_bias_floor(3840, 3840);

        // Dynamic console samplers always include words[12] by default (Off and Title);
        // Upscaler limits negative secondary bias to upscaler_floor.
        assert_eq!(console_with_mode(&words, SecBiasMode::Off, perf_floor, true).MipLODBias, -2.0);
        assert_eq!(console_with_mode(&words, SecBiasMode::Title, perf_floor, true).MipLODBias, -2.0);
        assert_eq!(console_with_mode(&words, SecBiasMode::Upscaler, perf_floor, true).MipLODBias, -1.0);
        assert!(
            (console_with_mode(&words, SecBiasMode::Upscaler, quality_floor, true).MipLODBias
                - quality_floor)
                .abs()
                < 1e-6
        );
        assert_eq!(console_with_mode(&words, SecBiasMode::Upscaler, dlaa_floor, true).MipLODBias, 0.0);

        // Non-zero primary bias combines additively.
        words[11] = 0.5f32.to_bits();
        assert_eq!(console_with_mode(&words, SecBiasMode::Off, perf_floor, true).MipLODBias, -1.5);
        assert_eq!(console_with_mode(&words, SecBiasMode::Title, perf_floor, true).MipLODBias, -1.5);
        assert_eq!(console_with_mode(&words, SecBiasMode::Upscaler, perf_floor, true).MipLODBias, -0.5);
        assert_eq!(console_with_mode(&words, SecBiasMode::Upscaler, dlaa_floor, true).MipLODBias, 0.5);

        // Dynamic secondary bias is not pre-clamped to s1.4 so aggressive upscaler bias survives
        // up to D3D12's [-16.0, 15.99] clamp; positive secondary is not clipped by upscaler floor.
        words[11] = 0.0f32.to_bits();
        words[12] = (-5.0f32).to_bits();
        assert_eq!(console_with_mode(&words, SecBiasMode::Title, perf_floor, true).MipLODBias, -5.0);
        words[12] = 5.0f32.to_bits();
        assert_eq!(console_with_mode(&words, SecBiasMode::Title, perf_floor, true).MipLODBias, 5.0);
        assert_eq!(console_with_mode(&words, SecBiasMode::Upscaler, perf_floor, true).MipLODBias, 5.0);

        // Mild negative secondary (-0.5) stays -0.5 when upscaler floor is -1.0.
        words[12] = (-0.5f32).to_bits();
        assert_eq!(console_with_mode(&words, SecBiasMode::Upscaler, perf_floor, true).MipLODBias, -0.5);

        // Total is clamped to D3D12's [-16.0, 15.99] and NaN secondary never poisons MipLODBias.
        assert_eq!(combine_bias(-15.5, -2.0, SecBiasMode::Title, 0.0), -16.0);
        assert_eq!(combine_bias(15.0, 1.9375, SecBiasMode::Title, 0.0), 15.99);
        assert_eq!(combine_bias(0.25, f32::NAN, SecBiasMode::Title, 0.0), 0.25);
        assert_eq!(combine_bias(0.25, -2.0, SecBiasMode::Upscaler, f32::NAN), 0.25);
    }

    #[test]
    fn floor_limits_only_filtered_mipped_heap_samplers() {
        // The title's own words at 1120 of 1920 pixels: log2(1120 / 1920) - 1.
        let mut words = [0u32; 27];
        (words[1], words[2], words[3]) = (3, 3, 2);
        words[10] = 13.0f32.to_bits();
        words[12] = 0xbfe3_88a6;
        words[13] = 8;
        let whole = f32::from_bits(words[12]);
        let floor = upscaler_bias_floor(1120, 1920);
        assert!((floor - 1.0 - whole).abs() < 1e-5, "one mip apart: {floor} {whole}");
        let bias = |words: &[u32; 27], floor| {
            console_with_mode(words, SecBiasMode::Floor, floor, true).MipLODBias
        };

        assert_eq!(console_with_mode(&words, SecBiasMode::Off, floor, true).MipLODBias, whole);
        assert_eq!(bias(&words, floor), floor);
        assert_eq!(bias(&words, 0.0), 0.0, "DLAA");
        // Without DLSS nothing is limited.
        assert_eq!(bias(&words, f32::NEG_INFINITY), whole);
        assert_eq!(bias(&words, f32::NAN), whole);
        // The material's own bias stays, and so does a milder or a positive one.
        let mut own = words;
        own[11] = (-0.25f32).to_bits();
        assert_eq!(bias(&own, floor), floor - 0.25);
        for mild in [-0.5f32, 0.75] {
            let mut other = words;
            other[12] = mild.to_bits();
            assert_eq!(bias(&other, floor), mild);
        }
        // Points only, no mips, a comparison, a minimum, one mip: as they were.
        let points = [(1, 0), (2, 0)];
        for change in [&points[..], &[(3, 0)], &[(16, 4)], &[(5, 1)], &[(5, 2)], &[(10, 0)]] {
            let mut other = words;
            for &(at, word) in change {
                other[at] = word;
            }
            assert_eq!(bias(&other, floor), whole, "{change:?}");
        }
        // Immediate samplers, which are part of the pipelines, are left alone.
        let raw = [[0, 0, (0x20 << 14) | 0x80, 0]];
        let base = [StaticSampler::from_words(raw[0])];
        let (same, used) = apply_static_samplers_sec_bias(&base, &raw, SecBiasMode::Floor, floor);
        assert!(matches!(same, Cow::Borrowed(_)) && !used);
        assert_eq!(combine_bias(0.5, -2.0, SecBiasMode::Floor, floor), 0.5);
    }

    #[test]
    fn immediate_static_samplers_apply_secondary_bias_per_mode() {
        // Primary bias = +0.5 (0x80 / 256), secondary = -2.0 (0x20), +1.9375 (0x1F), -0.5 (0x38).
        let raw = [
            [0, 0, (0x20 << 14) | 0x80, 0],
            [0, 0, (0x1F << 14) | 0x80, 0],
            [0, 0, (0x38 << 14) | 0x80, 0],
        ];
        let base: Vec<StaticSampler> = raw.iter().copied().map(StaticSampler::from_words).collect();
        // Default immediate sampler decode keeps primary bias only (no default picture change).
        for s in &base {
            assert_eq!(s.mip_lod_bias, 0.5);
        }

        // Off: borrows untouched with zero allocation (primary bias only).
        let (off, used_off) = apply_static_samplers_sec_bias(&base, &raw, SecBiasMode::Off, -1.0);
        assert!(matches!(off, Cow::Borrowed(_)));
        assert!(!used_off);
        for s in off.iter() {
            assert_eq!(s.mip_lod_bias, 0.5);
        }

        // Title (opt-in): sums primary + full s1.4 secondary bias via shared lod_bias.
        let (title, used_title) =
            apply_static_samplers_sec_bias(&base, &raw, SecBiasMode::Title, -1.0);
        assert!(matches!(title, Cow::Owned(_)));
        assert!(used_title);
        assert_eq!(title[0].mip_lod_bias, -1.5);
        assert_eq!(title[1].mip_lod_bias, 2.4375);
        assert_eq!(title[2].mip_lod_bias, 0.0);

        // Upscaler at Performance (-1.0): recomputes from raw primary + capped secondary (-1.0).
        let (perf, used_perf) =
            apply_static_samplers_sec_bias(&base, &raw, SecBiasMode::Upscaler, -1.0);
        assert!(used_perf);
        assert_eq!(perf[0].mip_lod_bias, -0.5);
        assert_eq!(perf[1].mip_lod_bias, 2.4375);
        assert_eq!(perf[2].mip_lod_bias, 0.0);

        // Upscaler at DLAA (0.0): negative secondary biases clamp to 0.0; used=true so warm-map skips.
        let (dlaa, used_dlaa) =
            apply_static_samplers_sec_bias(&base, &raw, SecBiasMode::Upscaler, 0.0);
        assert!(used_dlaa);
        assert_eq!(dlaa[0].mip_lod_bias, 0.5);
        assert_eq!(dlaa[1].mip_lod_bias, 2.4375);
        assert_eq!(dlaa[2].mip_lod_bias, 0.5);

        // XIAOHU_SAMPLER_SANITIZE=0 rollback keeps raw primary bias even if mode is Title.
        let (legacy, used_legacy) = super::apply_static_samplers_sec_bias_with_sanitize(
            &base,
            &raw,
            SecBiasMode::Title,
            -1.0,
            false,
        );
        assert!(matches!(legacy, Cow::Borrowed(_)));
        assert!(!used_legacy);
        for s in legacy.iter() {
            assert_eq!(s.mip_lod_bias, 0.5);
        }

        // Zero secondary bits in every sampler: borrows untouched with zero allocation.
        let zero_raw = [[0, 0, 0x80, 0]];
        let zero_base = [StaticSampler::from_words(zero_raw[0])];
        let (unchanged, used_zero) =
            apply_static_samplers_sec_bias(&zero_base, &zero_raw, SecBiasMode::Title, -1.0);
        assert!(matches!(unchanged, Cow::Borrowed(_)));
        assert!(!used_zero);

        // Empty raw_words (hand-written replacement shader): borrows untouched.
        let (repl, used_repl) =
            apply_static_samplers_sec_bias(&base, &[], SecBiasMode::Title, -1.0);
        assert!(matches!(repl, Cow::Borrowed(_)));
        assert!(!used_repl);
    }

    #[test]
    fn sec_bias_mode_resolves_once_and_logs_once() {
        use std::process::Command;
        use std::sync::{Arc, Mutex};

        const CHILD: &str = "XIAOHU_TEST_SEC_BIAS_CHILD";
        const EXPECT: &str = "XIAOHU_TEST_SEC_BIAS_EXPECT";

        if std::env::var(CHILD).as_deref() != Ok("1") {
            let current = std::thread::current();
            let test = current.name().unwrap();
            let cases: &[(Option<&str>, Option<&str>, &str)] = &[
                (None, None, "off"),
                (Some("title"), None, "title"),
                (None, Some("upscaler"), "upscaler"),
                (Some("off"), Some("title"), "off"),
            ];
            for &(primary, alias, expect) in cases {
                let mut child = Command::new(std::env::current_exe().unwrap());
                child
                    .args(["--exact", test])
                    .env(CHILD, "1")
                    .env(EXPECT, expect)
                    .env_remove("XIAOHU_SAMPLER_SEC_BIAS")
                    .env_remove("VICTORY_SAMPLER_SEC_BIAS");
                if let Some(v) = primary {
                    child.env("XIAOHU_SAMPLER_SEC_BIAS", v);
                }
                if let Some(v) = alias {
                    child.env("VICTORY_SAMPLER_SEC_BIAS", v);
                }
                assert!(
                    child.status().unwrap().success(),
                    "child failed for primary={primary:?} alias={alias:?} expect={expect}"
                );
            }
            return;
        }

        let expect = std::env::var(EXPECT).unwrap();

        #[derive(Clone)]
        struct Capture(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for Capture {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let bytes = Arc::new(Mutex::new(Vec::<u8>::new()));
        let writes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let cap_bytes = bytes.clone();
        let cap_writes = writes.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_ansi(false)
            .with_writer(move || {
                cap_writes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Capture(cap_bytes.clone())
            })
            .finish();
        tracing::subscriber::set_global_default(subscriber).unwrap();

        assert_eq!(sec_bias_mode().as_str(), expect);
        assert_eq!(sec_bias_mode().as_str(), expect);
        assert_eq!(writes.load(std::sync::atomic::Ordering::Relaxed), 1);
        let logged = String::from_utf8(bytes.lock().unwrap().clone()).unwrap();
        assert!(logged.contains("XIAOHU_SAMPLER_SEC_BIAS"), "missing switch name: {logged}");
        assert!(logged.contains(&format!("mode=\"{expect}\"")), "missing mode: {logged}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct BareDevice {
        device: ID3D12Device,
        // Drop last so the WARP device is released before another test enters WARP.
        _warp_lock: Option<std::sync::MutexGuard<'static, ()>>,
    }

    impl std::ops::Deref for BareDevice {
        type Target = ID3D12Device;
        fn deref(&self) -> &Self::Target {
            &self.device
        }
    }

    /// Creates an isolated D3D12 device (default adapter, then WARP) without
    /// touching `crate::host` or `aniso_point_mip`'s `OnceLock`, returning
    /// `None` when no D3D12 device is available.
    fn bare_d3d12_device() -> Option<BareDevice> {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Dxgi::{
            CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1, IDXGIFactory4,
        };

        let mut device: Option<ID3D12Device> = None;
        // SAFETY: `None` selects the default adapter and `&mut device` is a
        // valid stack out-pointer for the newly created COM interface.
        if unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }.is_ok()
            && let Some(device) = device
        {
            return Some(BareDevice { device, _warp_lock: None });
        }
        let warp_lock = crate::warp_test_lock();
        let mut warp: Option<ID3D12Device> = None;
        // SAFETY: valid DXGI flags and stack out-pointers; `adapter` stays
        // live through `D3D12CreateDevice`.
        unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
            let adapter: IDXGIAdapter1 = factory.EnumWarpAdapter().ok()?;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut warp).ok()?;
        }
        warp.map(|device| BareDevice { device, _warp_lock: Some(warp_lock) })
    }

    #[test]
    fn console_descriptions_decode() {
        let mut w = [0u32; 27];
        w[1] = 1; // bilinear magnification
        w[2] = 0; // point minification
        w[3] = 2; // linear mips
        w[6..9].copy_from_slice(&[3, 3, 3]);
        w[10] = 1000.0f32.to_bits();
        let d = console(&w, true);
        assert_eq!(d.Filter.0, 0x5, "min point, mag and mip linear");
        assert_eq!(d.AddressW, D3D12_TEXTURE_ADDRESS_MODE_CLAMP);
        assert_eq!(d.MaxLOD, 1000.0);
        // A less-or-equal test makes a comparison sampler; never and always do not.
        w[16] = 4;
        assert_eq!(console(&w, true).Filter.0, 0x85);
        assert_eq!(
            console(&w, true).ComparisonFunc,
            D3D12_COMPARISON_FUNC_LESS_EQUAL
        );
        w[16] = 1;
        assert_eq!(console(&w, true).Filter.0, 0x5);
        w[16] = 8;
        assert_eq!(console(&w, true).Filter.0, 0x5);
        assert_eq!(console(&w, true).ComparisonFunc, D3D12_COMPARISON_FUNC_NEVER);
    }

    #[test]
    fn anisotropy_is_clamped_to_d3d12_limits() {
        let mut w = [0u32; 27];
        w[1] = 2; // anisotropic magnification
        for (requested, expected) in [(0, 1), (1, 1), (16, 16), (17, 16)] {
            w[13] = requested;
            assert_eq!(console(&w, true).MaxAnisotropy, expected);
        }

        w[1] = 1; // non-anisotropic filters always use the D3D12 minimum
        w[13] = 17;
        assert_eq!(console(&w, true).MaxAnisotropy, 1);
    }

    /// The words the title's builder makes of its filter 0 (point), as read in
    /// its code: codes 2 and 2, mip code 1, anisotropy 1, levels 0 to 12.
    fn title_point() -> [u32; 27] {
        let mut w = [0u32; 27];
        (w[1], w[2], w[3], w[13], w[16]) = (2, 2, 1, 1, 1);
        w[6..9].copy_from_slice(&[1, 1, 1]);
        w[10] = 12.0f32.to_bits();
        w
    }

    fn asked(w: &[u32; 27], points: bool, aniso_16: bool, sanitize: bool) -> D3D12_SAMPLER_DESC {
        let switches = Asked { points, aniso_16 };
        console_asked(w, SecBiasMode::Off, 0.0, true, sanitize, switches)
    }

    #[test]
    fn the_titles_point_sampler_reads_one_texel_when_asked() {
        let w = title_point();
        let points = asked(&w, true, false, true);
        assert_eq!(points.Filter, D3D12_FILTER_MIN_MAG_MIP_POINT);
        assert_eq!((points.MaxAnisotropy, points.MaxLOD), (1, 12.0));
        // Off, and in the exact 3.3.0 form, it is what it was: linear.
        assert_eq!(asked(&w, false, false, true).Filter.0, 0x54);
        assert_eq!(asked(&w, true, false, false).Filter.0, 0x55);

        let filter = |mag, min, mip, anisotropy, mode, compare| {
            let mut w = title_point();
            (w[1], w[2], w[3], w[13], w[5], w[16]) = (mag, min, mip, anisotropy, mode, compare);
            asked(&w, true, false, true).Filter.0
        };
        assert_eq!(filter(2, 2, 2, 1, 0, 1), 0x01, "linear between mips");
        assert_eq!(filter(2, 1, 1, 1, 0, 1), 0x10, "linear minification alone");
        assert_eq!(filter(2, 2, 1, 1, 0, 4), 0x80, "comparing");
        assert_eq!(filter(2, 2, 1, 1, 2, 1), 0x180, "maximum");
        // More taps, or the linear codes, are no point samplers.
        assert_eq!(filter(2, 2, 1, 4, 0, 1), 0x54);
        assert_eq!(filter(3, 3, 2, 1, 0, 1), 0x55);
        assert_eq!(filter(2, 3, 2, 1, 0, 1), 0x55);
        assert_eq!(filter(1, 1, 2, 1, 0, 1), 0x15);
        assert_eq!(filter(0, 0, 1, 1, 0, 1), 0x00);
    }

    #[test]
    fn every_slot_with_a_point_sampler_is_told_once() {
        // Slots no other test uses (the table of what was told is the process's).
        for slot in [66, 126, 127, 128, 191, 1024, 2047] {
            assert!(!note_point_slot(&[0; 27], slot), "slot {slot}: no such sampler");
            assert!(note_point_slot(&title_point(), slot), "slot {slot}");
            assert!(!note_point_slot(&title_point(), slot), "slot {slot} again");
        }
    }

    #[test]
    fn sixteen_times_anisotropic_leaves_the_titles_point_samplers_alone() {
        let w = title_point();
        for points in [false, true] {
            assert_eq!(
                asked(&w, points, true, true).MaxAnisotropy,
                1,
                "points {points}"
            );
        }
        let mut w = title_point();
        (w[1], w[2], w[13]) = (3, 3, 4);
        assert_eq!(asked(&w, true, true, true).MaxAnisotropy, 16);
        assert_eq!(asked(&w, true, false, true).MaxAnisotropy, 4);
    }

    #[test]
    fn the_bias_limit_takes_an_exact_point_sampler_for_one() {
        let mut w = title_point();
        w[3] = 2;
        w[12] = (-2.0f32).to_bits();
        let bias = |points| {
            let switches = Asked { points, aniso_16: false };
            console_asked(&w, SecBiasMode::Floor, -1.0, true, true, switches).MipLODBias
        };
        assert_eq!((bias(true), bias(false)), (-2.0, -1.0));
    }

    #[test]
    fn anisotropic_samplers_keep_point_mips_where_the_host_can() {
        let mut w = [0u32; 27];
        w[1] = 3; // anisotropic bilinear magnification
        w[2] = 3; // and minification
        w[13] = 8;
        for (mip, supported, filter) in [
            (1, true, 0x54),
            (1, false, 0x55),
            (2, true, 0x55),
            (2, false, 0x55),
            (0, true, 0x54),
            (0, false, 0x55),
        ] {
            w[3] = mip;
            let d = console(&w, supported);
            assert_eq!(
                d.Filter.0, filter,
                "mip filter {mip}, point-mip support {supported}"
            );
            assert_eq!(d.MaxAnisotropy, 8);
        }
        w[3] = 1;
        w[16] = 4; // less or equal: a comparison sampler
        assert_eq!(console(&w, true).Filter.0, 0xd4);
        assert_eq!(console(&w, false).Filter.0, 0xd5);
        w[16] = 0;
        w[5] = 2; // maximum reduction
        assert_eq!(console(&w, true).Filter.0, 0x1d4);
        assert_eq!(console(&w, false).Filter.0, 0x1d5);
        w[5] = 1; // minimum reduction
        assert_eq!(console(&w, true).Filter.0, 0x154);
        assert_eq!(console(&w, false).Filter.0, 0x155);
    }

    #[test]
    fn the_host_takes_its_anisotropic_samplers() {
        let Some(device) = bare_d3d12_device() else {
            eprintln!("skipped: no D3D12 device available");
            return;
        };
        let supported = query_aniso_point_mip(&device);
        let mut w = [0u32; 27];
        (w[1], w[2], w[3], w[13]) = (3, 3, 1, 16);
        let point_mip = console(&w, supported);
        assert_eq!(point_mip.Filter.0, if supported { 0x54 } else { 0x55 });

        w[3] = 2;
        let linear_mip = console(&w, supported);
        assert_eq!(linear_mip.Filter.0, 0x55);

        let mut bad = [0u32; 27];
        bad[6..9].copy_from_slice(&[0, 6, 99]);
        bad[9] = f32::NAN.to_bits();
        bad[10] = f32::INFINITY.to_bits();
        bad[11] = f32::NAN.to_bits();
        bad[16] = u32::MAX;
        let sanitized = console(&bad, supported);

        let heap_desc = D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER,
            NumDescriptors: 1,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
            NodeMask: 0,
        };
        // SAFETY: `device` is a live `ID3D12Device` created above, and `heap`
        // owns a 1-slot sampler heap whose start handle is valid for
        // `CreateSampler`.
        unsafe {
            let heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&heap_desc)
                .expect("create sampler descriptor heap");
            let slot = heap.GetCPUDescriptorHandleForHeapStart();
            device.CreateSampler(&point_mip, slot);
            device.CreateSampler(&linear_mip, slot);
            device.CreateSampler(&sanitized, slot);
            let reason = device.GetDeviceRemovedReason();
            assert!(
                reason.is_ok(),
                "point-mip support {supported}: {reason:?}"
            );
        }
    }

    #[test]
    fn mip_none_clamps_to_min_lod_and_inverted_lod_range_clamps() {
        let mut w = [0u32; 27];
        w[3] = 0; // mip none
        w[9] = 3.0f32.to_bits();
        w[10] = 8.0f32.to_bits();
        let d = console(&w, true);
        assert_eq!((d.MinLOD, d.MaxLOD), (3.0, 3.0));

        w[9] = f32::NAN.to_bits();
        w[10] = 8.0f32.to_bits();
        let d = console(&w, true);
        assert_eq!((d.MinLOD, d.MaxLOD), (0.0, 0.0));

        w[9] = f32::INFINITY.to_bits();
        w[10] = 8.0f32.to_bits();
        let d = console(&w, true);
        assert_eq!((d.MinLOD, d.MaxLOD), (D3D12_FLOAT32_MAX, D3D12_FLOAT32_MAX));

        w[3] = 2; // linear mips
        w[9] = 4.0f32.to_bits();
        w[10] = 1.0f32.to_bits();
        let d = console(&w, true);
        assert_eq!((d.MinLOD, d.MaxLOD), (4.0, 4.0));

        w[9] = f32::NAN.to_bits();
        w[10] = f32::INFINITY.to_bits();
        let d = console(&w, true);
        assert_eq!((d.MinLOD, d.MaxLOD), (0.0, D3D12_FLOAT32_MAX));

        w[9] = 2.5f32.to_bits();
        w[10] = f32::NAN.to_bits();
        let d = console(&w, true);
        assert_eq!((d.MinLOD, d.MaxLOD), (2.5, 2.5));

        w[9] = f32::NEG_INFINITY.to_bits();
        w[10] = f32::NEG_INFINITY.to_bits();
        let d = console(&w, true);
        assert_eq!(
            (d.MinLOD, d.MaxLOD),
            (-D3D12_FLOAT32_MAX, -D3D12_FLOAT32_MAX)
        );
    }

    #[test]
    fn bias_address_and_comparison_stay_in_host_bounds() {
        let mut w = [0u32; 27];
        w[6..9].copy_from_slice(&[0, 6, 3]);
        w[11] = 24.0f32.to_bits();
        w[16] = 99;
        let d = console(&w, true);
        assert_eq!(d.MipLODBias, D3D12_MIP_LOD_BIAS_MAX);
        assert_eq!(
            [d.AddressU, d.AddressV, d.AddressW],
            [D3D12_TEXTURE_ADDRESS_MODE_CLAMP; 3]
        );
        assert_eq!(d.ComparisonFunc, D3D12_COMPARISON_FUNC_NEVER);

        w[11] = (-24.0f32).to_bits();
        w[5] = 1; // minimum reduction
        w[16] = 4; // less-or-equal, ignored when reduction != 1
        let d = console(&w, true);
        assert_eq!(d.MipLODBias, D3D12_MIP_LOD_BIAS_MIN);
        assert_eq!(d.ComparisonFunc, D3D12_COMPARISON_FUNC_NEVER);

        w[11] = f32::NAN.to_bits();
        w[5] = 0; // plain mode, reduction == 1 from compare == 4
        w[6..9].copy_from_slice(&[1, 4, 5]);
        w[16] = 4;
        let d = console(&w, true);
        assert_eq!(d.MipLODBias, 0.0);
        assert_eq!(
            [d.AddressU, d.AddressV, d.AddressW],
            [
                D3D12_TEXTURE_ADDRESS_MODE_WRAP,
                D3D12_TEXTURE_ADDRESS_MODE_BORDER,
                D3D12_TEXTURE_ADDRESS_MODE_MIRROR_ONCE,
            ]
        );
        assert_eq!(d.ComparisonFunc, D3D12_COMPARISON_FUNC_LESS_EQUAL);
    }

    /// The host bias for a description whose LOD bias word is `primary` and
    /// secondary bias word is `secondary`, every other word left at zero.
    fn summed_bias(primary: f32, secondary: f32) -> f32 {
        let mut w = [0u32; 27];
        w[11] = primary.to_bits();
        w[12] = secondary.to_bits();
        console(&w, true).MipLODBias
    }

    #[test]
    fn both_lod_bias_words_add_into_the_host_bias() {
        // An upscaler at half the output size per axis asks for
        // log2(1/2) - 1 = -2 in the secondary word alone.
        assert_eq!(summed_bias(0.0, -2.0), -2.0);
        // The primary word alone keeps its meaning.
        assert_eq!(summed_bias(0.75, 0.0), 0.75);
        // Both words set: 0.5 + -1.5.
        assert_eq!(summed_bias(0.5, -1.5), -1.0);
        // A sum past the host range clamps to its D3D12 limits (-16, 15.99),
        // even when each word alone is inside it.
        assert_eq!(summed_bias(-10.0, -10.0), D3D12_MIP_LOD_BIAS_MIN);
        assert_eq!(summed_bias(10.0, 10.0), D3D12_MIP_LOD_BIAS_MAX);
        assert_eq!(summed_bias(f32::INFINITY, 1.0), D3D12_MIP_LOD_BIAS_MAX);
        assert_eq!(summed_bias(-1.0, f32::NEG_INFINITY), D3D12_MIP_LOD_BIAS_MIN);
        assert_eq!(summed_bias(f32::MAX, f32::MAX), D3D12_MIP_LOD_BIAS_MAX);
    }

    #[test]
    fn a_nan_lod_bias_word_drops_out_of_the_sum() {
        // A NaN word counts as no bias; the other word still applies.
        assert_eq!(summed_bias(f32::NAN, -1.5), -1.5);
        assert_eq!(summed_bias(0.25, f32::NAN), 0.25);
        assert_eq!(summed_bias(f32::NAN, f32::NAN), 0.0);
        // Opposite infinities have no sum (NaN): no bias.
        assert_eq!(summed_bias(f32::INFINITY, f32::NEG_INFINITY), 0.0);
        assert_eq!(summed_bias(f32::NEG_INFINITY, f32::INFINITY), 0.0);
    }

    /// An immediate sampler's two bias fields reach the host as the same one
    /// bias as a heap sampler given those values. This checks the immediate
    /// decode of both fields, and that the heap path still takes its bias
    /// from the function the decode uses; the sum and clamp themselves are
    /// checked with plain values elsewhere. Word 2's bias fields are signed
    /// fixed point (primary bits 0-13 with 8 fraction bits, secondary bits
    /// 14-19 with 4).
    #[test]
    fn immediate_and_heap_samplers_bias_alike() {
        for (primary, secondary, raw_primary, raw_secondary) in [
            (0.0f32, -2.0f32, 0u32, 0x20u32),
            (0.75, -1.0, 0xc0, 0x30),
            (-1.5, 0.5, 0x3e80, 0x08),
            (15.5, 1.9375, 0xf80, 0x1f),
            (-16.0, -2.0, 0x3000, 0x20),
            (31.99609375, 0.0, 0x1fff, 0),
        ] {
            let immediate = xiaohu_shader::emit::StaticSampler::from_words_with_secondary([
                0,
                0,
                raw_primary | raw_secondary << 14,
                0,
            ]);
            assert_eq!(
                immediate.mip_lod_bias,
                summed_bias(primary, secondary),
                "primary {primary}, secondary {secondary}"
            );
        }
    }

    /// The shared clamp's limits are D3D12's.
    #[test]
    fn the_shared_bias_limits_are_d3d12s() {
        assert_eq!(xiaohu_shader::emit::MIP_LOD_BIAS_MIN, D3D12_MIP_LOD_BIAS_MIN);
        assert_eq!(xiaohu_shader::emit::MIP_LOD_BIAS_MAX, D3D12_MIP_LOD_BIAS_MAX);
    }

    #[test]
    fn comparison_func_rejects_out_of_range_values() {
        assert_eq!(comparison_func(0), D3D12_COMPARISON_FUNC_NEVER);
        for valid in 1..=8 {
            assert_eq!(comparison_func(valid), D3D12_COMPARISON_FUNC(valid as i32));
        }
        assert_eq!(comparison_func(9), D3D12_COMPARISON_FUNC_NEVER);
        assert_eq!(comparison_func(u32::MAX), D3D12_COMPARISON_FUNC_NEVER);

        let mut w = [0u32; 27];
        for valid_compare in 2..=7 {
            w[16] = valid_compare;
            let d = console(&w, true);
            assert_eq!(
                d.ComparisonFunc,
                D3D12_COMPARISON_FUNC(valid_compare as i32)
            );
            assert_eq!(
                (d.Filter.0 >> 7) & 3,
                1,
                "compare={valid_compare} must select comparison reduction"
            );
        }
        for invalid in [0u32, 1, 8, 9, 10, u32::MAX] {
            w[16] = invalid;
            let d = console(&w, true);
            assert_eq!(d.ComparisonFunc, D3D12_COMPARISON_FUNC_NEVER);
            assert_eq!(
                (d.Filter.0 >> 7) & 3,
                0,
                "compare={invalid} must not set comparison reduction"
            );
        }
    }

    #[test]
    fn border_color_components_sanitize_nan_inf_and_out_of_range() {
        let mut w = [0u32; 27];
        w[6..9].copy_from_slice(&[4, 4, 4]); // BORDER
        for (i, value) in [f32::NAN, f32::NEG_INFINITY, f32::INFINITY, 2.5]
            .into_iter()
            .enumerate()
        {
            w[17 + i] = value.to_bits();
        }
        let d = console(&w, true);
        assert_eq!(
            [d.AddressU, d.AddressV, d.AddressW],
            [D3D12_TEXTURE_ADDRESS_MODE_BORDER; 3]
        );
        assert_eq!(d.BorderColor, [0.0, 0.0, 1.0, 1.0]);

        for (i, value) in [-0.25f32, 0.0, 0.5, 1.0].into_iter().enumerate() {
            w[17 + i] = value.to_bits();
        }
        let d = console(&w, true);
        assert_eq!(d.BorderColor, [0.0, 0.0, 0.5, 1.0]);
    }

    #[test]
    fn max_anisotropy_clamps_boundary_values() {
        let mut w = [0u32; 27];
        w[1] = 3; // anisotropic bilinear magnification
        w[2] = 3; // and minification
        for (raw, expected) in [(0, 1), (1, 1), (16, 16), (17, 16)] {
            w[13] = raw;
            assert_eq!(
                console(&w, true).MaxAnisotropy,
                expected,
                "anisotropic raw anisotropy {raw}"
            );
        }

        // Non-anisotropic samplers ignore console anisotropy and clamp to 1.
        w[1] = 1; // bilinear
        w[2] = 1;
        w[13] = 16;
        assert_eq!(console(&w, true).MaxAnisotropy, 1);
    }

    /// Proves that every already-valid dynamic sampler keeps the exact same
    /// D3D12 descriptor as the pre-sanitization mapping (apart from aniso
    /// point-mip selecting 0x54 when the device advertises OPTIONS19, and
    /// non-comparison samplers normalizing ignored ComparisonFunc to NEVER).
    #[test]
    fn valid_samplers_stay_identical_to_legacy_mapping() {
        for mag in 0..=3u32 {
            for min in 0..=3u32 {
                for mip in 0..=2u32 {
                    for mode in 0..=2u32 {
                        for compare in [1u32, 4] {
                            let mut w = [0u32; 27];
                            w[1] = mag;
                            w[2] = min;
                            w[3] = mip;
                            w[5] = mode;
                            w[6..9].copy_from_slice(&[1, 3, 4]);
                            w[9] = 0.5f32.to_bits();
                            w[10] = 12.0f32.to_bits();
                            w[11] = (-0.5f32).to_bits();
                            w[13] = 8;
                            w[16] = compare;
                            w[17..21].copy_from_slice(&[
                                0.0f32.to_bits(),
                                0.25f32.to_bits(),
                                0.5f32.to_bits(),
                                1.0f32.to_bits(),
                            ]);

                            let aniso = mag >= 2 || min >= 2;
                            let linear = |f: u32| u32::from(f == 1 || f == 3);
                            let compares = (2..=7).contains(&compare);
                            let reduction = match mode {
                                1 => 2,
                                2 => 3,
                                _ => u32::from(compares),
                            };
                            let legacy_filter = if aniso {
                                0x55
                            } else {
                                linear(min) << 4 | linear(mag) << 2 | u32::from(mip == 2)
                            };

                            let d_legacy_aniso = console_with_mode(&w, SecBiasMode::Off, 0.0, false);
                            assert_eq!(d_legacy_aniso.Filter.0, (reduction << 7 | legacy_filter) as i32);
                            assert_eq!(
                                [d_legacy_aniso.AddressU, d_legacy_aniso.AddressV, d_legacy_aniso.AddressW],
                                [
                                    D3D12_TEXTURE_ADDRESS_MODE_WRAP,
                                    D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
                                    D3D12_TEXTURE_ADDRESS_MODE_BORDER,
                                ]
                            );
                            assert_eq!(d_legacy_aniso.MipLODBias, -0.5);
                            assert_eq!(d_legacy_aniso.MaxAnisotropy, if aniso { 8 } else { 1 });
                            assert_eq!(d_legacy_aniso.BorderColor, [0.0, 0.25, 0.5, 1.0]);
                            assert_eq!(d_legacy_aniso.MinLOD, 0.5);
                            assert_eq!(d_legacy_aniso.MaxLOD, if mip == 0 { 0.5 } else { 12.0 });
                            if reduction == 1 {
                                assert_eq!(d_legacy_aniso.ComparisonFunc, D3D12_COMPARISON_FUNC(compare as i32));
                            } else {
                                assert_eq!(d_legacy_aniso.ComparisonFunc, D3D12_COMPARISON_FUNC_NEVER);
                            }

                            let d_opt19 = console_with_mode(&w, SecBiasMode::Off, 0.0, true);
                            let expected_opt19_filter = if aniso && mip != 2 {
                                0x54
                            } else {
                                legacy_filter
                            };
                            assert_eq!(d_opt19.Filter.0, (reduction << 7 | expected_opt19_filter) as i32);
                        }
                    }
                }
            }
        }
    }

    fn assert_sampler_desc_bitwise_eq(actual: &D3D12_SAMPLER_DESC, expected: &D3D12_SAMPLER_DESC, label: &str) {
        assert_eq!(actual.Filter, expected.Filter, "{label}: Filter");
        assert_eq!(actual.AddressU, expected.AddressU, "{label}: AddressU");
        assert_eq!(actual.AddressV, expected.AddressV, "{label}: AddressV");
        assert_eq!(actual.AddressW, expected.AddressW, "{label}: AddressW");
        assert_eq!(
            actual.MipLODBias.to_bits(),
            expected.MipLODBias.to_bits(),
            "{label}: MipLODBias"
        );
        assert_eq!(actual.MaxAnisotropy, expected.MaxAnisotropy, "{label}: MaxAnisotropy");
        assert_eq!(actual.ComparisonFunc, expected.ComparisonFunc, "{label}: ComparisonFunc");
        for i in 0..4 {
            assert_eq!(
                actual.BorderColor[i].to_bits(),
                expected.BorderColor[i].to_bits(),
                "{label}: BorderColor[{i}]"
            );
        }
        assert_eq!(actual.MinLOD.to_bits(), expected.MinLOD.to_bits(), "{label}: MinLOD");
        assert_eq!(actual.MaxLOD.to_bits(), expected.MaxLOD.to_bits(), "{label}: MaxLOD");
    }

    /// Compares a comprehensive set of console sampler word blocks against the
    /// exact 3.3.0 (`post/rel-330`) `D3D12_SAMPLER_DESC` descriptions when
    /// `sanitize = false` (`XIAOHU_SAMPLER_SANITIZE=0`), and confirms the
    /// contrasting sanitized descriptions when `sanitize = true` (default).
    #[test]
    fn sanitize_off_reproduces_exact_330_sampler_descriptions() {
        // 1. Anisotropic bilinear + point mips (`mip = 1`): 3.3.0 always emits 0x55
        //    even when the device reports OPTIONS19 (`aniso_point_mip = true`).
        let mut aniso_point = [0u32; 27];
        (aniso_point[1], aniso_point[2], aniso_point[3], aniso_point[13]) = (3, 3, 1, 8);
        aniso_point[6..9].copy_from_slice(&[1, 1, 3]);
        aniso_point[9] = 0.0f32.to_bits();
        aniso_point[10] = 12.0f32.to_bits();
        aniso_point[11] = (-0.5f32).to_bits();
        aniso_point[16] = 8; // ALWAYS (non-comparison in console; 3.3.0 kept raw ALWAYS)
        let expected_330_aniso_point = D3D12_SAMPLER_DESC {
            Filter: D3D12_FILTER(0x55),
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            MipLODBias: -0.5,
            MaxAnisotropy: 8,
            ComparisonFunc: D3D12_COMPARISON_FUNC_ALWAYS,
            BorderColor: [0.0; 4],
            MinLOD: 0.0,
            MaxLOD: 12.0,
        };
        let legacy = console_with_mode_and_sanitize(&aniso_point, SecBiasMode::Off, 0.0, true, false);
        assert_sampler_desc_bitwise_eq(&legacy, &expected_330_aniso_point, "aniso point mip 3.3.0");
        let sanitized = console_with_mode_and_sanitize(&aniso_point, SecBiasMode::Off, 0.0, true, true);
        assert_eq!(sanitized.Filter.0, 0x54);
        assert_eq!(sanitized.ComparisonFunc, D3D12_COMPARISON_FUNC_NEVER);

        // 2. Anisotropic comparison / min / max reduction with mip=0 or mip=1 -> 0xd5 / 0x155 / 0x1d5 in 3.3.0.
        for (mip, mode, compare, expected_330_filter, expected_sanitized_filter, expected_330_cmp, expected_sanitized_cmp) in [
            (1u32, 0u32, 4u32, 0xd5, 0xd4, D3D12_COMPARISON_FUNC_LESS_EQUAL, D3D12_COMPARISON_FUNC_LESS_EQUAL),
            (0, 1, 4, 0x155, 0x154, D3D12_COMPARISON_FUNC_LESS_EQUAL, D3D12_COMPARISON_FUNC_NEVER),
            (1, 2, 0, 0x1d5, 0x1d4, D3D12_COMPARISON_FUNC_NEVER, D3D12_COMPARISON_FUNC_NEVER),
        ] {
            let mut w = [0u32; 27];
            (w[1], w[2], w[3], w[5], w[13], w[16]) = (2, 3, mip, mode, 16, compare);
            w[6..9].copy_from_slice(&[3, 3, 3]);
            w[9] = 1.5f32.to_bits();
            w[10] = 6.0f32.to_bits();
            let leg = console_with_mode_and_sanitize(&w, SecBiasMode::Off, 0.0, true, false);
            let exp = D3D12_SAMPLER_DESC {
                Filter: D3D12_FILTER(expected_330_filter),
                AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
                AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
                AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
                MipLODBias: 0.0,
                MaxAnisotropy: 16,
                ComparisonFunc: expected_330_cmp,
                BorderColor: [0.0; 4],
                MinLOD: 1.5,
                MaxLOD: if mip == 0 { 1.5 } else { 6.0 },
            };
            assert_sampler_desc_bitwise_eq(&leg, &exp, "aniso reduction 3.3.0");
            let san = console_with_mode_and_sanitize(&w, SecBiasMode::Off, 0.0, true, true);
            assert_eq!(san.Filter.0, expected_sanitized_filter);
            assert_eq!(san.ComparisonFunc, expected_sanitized_cmp);
        }

        // 3. Out-of-range fields, unclamped HDR border colors, inverted LODs,
        //    and NaN/Inf values: 3.3.0 forwards raw values (with compare.max(1)),
        //    whereas sanitized mode clamps and replaces NaN/Inf.
        let mut raw = [0u32; 27];
        raw[1] = 1; // bilinear mag
        raw[2] = 0; // point min
        raw[3] = 2; // linear mips
        raw[6..9].copy_from_slice(&[0, 6, 99]); // out-of-range address modes
        raw[9] = 5.0f32.to_bits(); // MinLOD > MaxLOD
        raw[10] = 2.0f32.to_bits();
        raw[11] = 24.0f32.to_bits(); // > D3D12_MIP_LOD_BIAS_MAX
        raw[13] = 17; // non-aniso still clamps MaxAnisotropy to 1 in both modes
        raw[16] = 99; // out-of-range comparison
        let hdr_border = [-0.25f32, 2.5, f32::NAN, f32::INFINITY];
        for (i, v) in hdr_border.into_iter().enumerate() {
            raw[17 + i] = v.to_bits();
        }
        let expected_330_raw = D3D12_SAMPLER_DESC {
            Filter: D3D12_FILTER(0x5),
            AddressU: D3D12_TEXTURE_ADDRESS_MODE(0),
            AddressV: D3D12_TEXTURE_ADDRESS_MODE(6),
            AddressW: D3D12_TEXTURE_ADDRESS_MODE(99),
            MipLODBias: 24.0,
            MaxAnisotropy: 1,
            ComparisonFunc: D3D12_COMPARISON_FUNC(99),
            BorderColor: hdr_border,
            MinLOD: 5.0,
            MaxLOD: 2.0,
        };
        let leg = console_with_mode_and_sanitize(&raw, SecBiasMode::Off, 0.0, true, false);
        assert_sampler_desc_bitwise_eq(&leg, &expected_330_raw, "unclamped fields 3.3.0");

        let san = console_with_mode_and_sanitize(&raw, SecBiasMode::Off, 0.0, true, true);
        assert_eq!(san.Filter.0, 0x5);
        assert_eq!(
            [san.AddressU, san.AddressV, san.AddressW],
            [D3D12_TEXTURE_ADDRESS_MODE_CLAMP; 3]
        );
        assert_eq!(san.MipLODBias, D3D12_MIP_LOD_BIAS_MAX);
        assert_eq!(san.MaxAnisotropy, 1);
        assert_eq!(san.ComparisonFunc, D3D12_COMPARISON_FUNC_NEVER);
        assert_eq!(san.BorderColor, [0.0, 1.0, 0.0, 1.0]);
        assert_eq!((san.MinLOD, san.MaxLOD), (5.0, 5.0));

        // 4. NaN / Inf LODs and NaN bias with mip == 0: 3.3.0 propagates raw NaN/Inf.
        let mut nan_lod = [0u32; 27];
        nan_lod[3] = 0; // mip none -> MaxLOD = MinLOD
        nan_lod[9] = f32::NAN.to_bits();
        nan_lod[10] = f32::INFINITY.to_bits();
        nan_lod[11] = f32::NAN.to_bits();
        nan_lod[16] = 0; // compare 0 -> compare.max(1) == NEVER in 3.3.0
        let expected_330_nan = D3D12_SAMPLER_DESC {
            Filter: D3D12_FILTER(0),
            AddressU: D3D12_TEXTURE_ADDRESS_MODE(0),
            AddressV: D3D12_TEXTURE_ADDRESS_MODE(0),
            AddressW: D3D12_TEXTURE_ADDRESS_MODE(0),
            MipLODBias: f32::NAN,
            MaxAnisotropy: 1,
            ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
            BorderColor: [0.0; 4],
            MinLOD: f32::NAN,
            MaxLOD: f32::NAN,
        };
        let leg = console_with_mode_and_sanitize(&nan_lod, SecBiasMode::Off, 0.0, true, false);
        assert_sampler_desc_bitwise_eq(&leg, &expected_330_nan, "nan lod mip-none 3.3.0");
        let san = console_with_mode_and_sanitize(&nan_lod, SecBiasMode::Off, 0.0, true, true);
        assert_eq!(san.MipLODBias, 0.0);
        assert_eq!((san.MinLOD, san.MaxLOD), (0.0, 0.0));
    }

    /// End-to-end subprocess check that `console(&words, true)` honours
    /// `XIAOHU_SAMPLER_SANITIZE` (and `VICTORY_SAMPLER_SANITIZE`) after
    /// `init_sampler_sanitize()`.
    #[test]
    fn console_honors_sampler_sanitize_switch_both_values() {
        const CHILD: &str = "XIAOHU_TEST_CONSOLE_SANITIZE_CHILD";
        const EXPECT_SANITIZED: &str = "XIAOHU_TEST_CONSOLE_SANITIZE_EXPECT";
        if std::env::var(CHILD).as_deref() != Ok("1") {
            let test = std::thread::current().name().unwrap().to_owned();
            for (primary, alias, expect_sanitized) in [
                (None, None, true),
                (Some("1"), None, true),
                (Some("0"), None, false),
                (None, Some("0"), false),
                (Some("off"), Some("1"), false),
            ] {
                let mut child = std::process::Command::new(std::env::current_exe().unwrap());
                child
                    .args(["--exact", &test])
                    .env(CHILD, "1")
                    .env(EXPECT_SANITIZED, if expect_sanitized { "1" } else { "0" })
                    .env_remove("XIAOHU_SAMPLER_SANITIZE")
                    .env_remove("VICTORY_SAMPLER_SANITIZE");
                if let Some(v) = primary {
                    child.env("XIAOHU_SAMPLER_SANITIZE", v);
                }
                if let Some(v) = alias {
                    child.env("VICTORY_SAMPLER_SANITIZE", v);
                }
                assert!(
                    child.status().unwrap().success(),
                    "child failed for primary={primary:?} alias={alias:?} expect={expect_sanitized}"
                );
            }
            return;
        }

        let expect_sanitized = std::env::var(EXPECT_SANITIZED).as_deref() == Ok("1");
        crate::perf_flags::init_sampler_sanitize();

        let mut w = [0u32; 27];
        (w[1], w[2], w[3], w[13]) = (3, 3, 1, 8);
        w[6..9].copy_from_slice(&[0, 3, 4]);
        w[9] = 4.0f32.to_bits();
        w[10] = 1.0f32.to_bits();
        w[11] = 20.0f32.to_bits();
        w[16] = 8;
        w[17] = 2.5f32.to_bits();

        let d = console(&w, true);
        if expect_sanitized {
            assert_eq!(d.Filter.0, 0x54);
            assert_eq!(d.AddressU, D3D12_TEXTURE_ADDRESS_MODE_CLAMP);
            assert_eq!(d.MipLODBias, D3D12_MIP_LOD_BIAS_MAX);
            assert_eq!(d.ComparisonFunc, D3D12_COMPARISON_FUNC_NEVER);
            assert_eq!(d.BorderColor[0], 1.0);
            assert_eq!((d.MinLOD, d.MaxLOD), (4.0, 4.0));
        } else {
            assert_eq!(d.Filter.0, 0x55);
            assert_eq!(d.AddressU, D3D12_TEXTURE_ADDRESS_MODE(0));
            assert_eq!(d.MipLODBias, 20.0);
            assert_eq!(d.ComparisonFunc, D3D12_COMPARISON_FUNC_ALWAYS);
            assert_eq!(d.BorderColor[0], 2.5);
            assert_eq!((d.MinLOD, d.MaxLOD), (4.0, 1.0));
        }
    }

    #[test]
    fn aniso_16_parser_and_defaults() {
        assert!(!parse_aniso_16_str(None, None));
        assert!(parse_aniso_16_str(Some("1"), None));
        assert!(parse_aniso_16_str(Some("on"), None));
        assert!(parse_aniso_16_str(Some("true"), None));
        assert!(parse_aniso_16_str(None, Some("1")));
        assert!(!parse_aniso_16_str(Some("0"), Some("1")));
        assert!(!parse_aniso_16_str(Some("off"), Some("1")));
        assert_eq!(parse_aniso_16_opt(Some("bogus"), None), None);
    }

    #[test]
    fn aniso_16_upgrades_only_non_comparison_aniso_heap_and_static_samplers() {
        let make_desc = |filter: i32, aniso: u32| D3D12_SAMPLER_DESC {
            Filter: D3D12_FILTER(filter),
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            MipLODBias: 0.0,
            MaxAnisotropy: aniso,
            ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
            BorderColor: [0.0; 4],
            MinLOD: 0.0,
            MaxLOD: f32::MAX,
        };

        // Standard anisotropic (0x54 point-mip, 0x55 linear-mip): upgraded when ON, untouched when OFF.
        for filter in [0x54, 0x55] {
            let mut off = make_desc(filter, 4);
            apply_aniso_16_desc_with(&mut off, false);
            assert_eq!(off.MaxAnisotropy, 4);

            let mut on = make_desc(filter, 4);
            apply_aniso_16_desc_with(&mut on, true);
            assert_eq!(on.MaxAnisotropy, 16);
        }

        // Point, linear, comparison (including comparison-aniso 0xD4/0xD5), and min/max reduction: untouched.
        for filter in [0x00, 0x01, 0x14, 0x15, 0x80, 0x95, 0xD4, 0xD5, 0x154, 0x155, 0x1D5] {
            let mut d = make_desc(filter, 4);
            apply_aniso_16_desc_with(&mut d, true);
            assert_eq!(d.MaxAnisotropy, 4, "filter {filter:#x} must remain untouched");
        }

        // Console heap sampler (CreateSamplerX): aniso upgraded, comparison aniso untouched.
        let mut w_aniso = [0u32; 27];
        (w_aniso[1], w_aniso[2], w_aniso[3], w_aniso[13]) = (3, 3, 2, 4);
        let mut d_aniso = console_with_mode_and_sanitize(&w_aniso, SecBiasMode::Off, 0.0, true, true);
        assert_eq!(d_aniso.MaxAnisotropy, 4);
        apply_aniso_16_desc_with(&mut d_aniso, true);
        assert_eq!(d_aniso.MaxAnisotropy, 16);

        let mut w_cmp = w_aniso;
        w_cmp[16] = 4; // LESS_EQUAL -> comparison anisotropic (0xD5)
        let mut d_cmp = console_with_mode_and_sanitize(&w_cmp, SecBiasMode::Off, 0.0, true, true);
        assert_eq!(d_cmp.Filter.0, 0xD5);
        assert_eq!(d_cmp.MaxAnisotropy, 4);
        apply_aniso_16_desc_with(&mut d_cmp, true);
        assert_eq!(d_cmp.MaxAnisotropy, 4);

        // Static samplers: OFF borrows without cloning; ON upgrades only 0x54/0x55 even with empty raw_words.
        let base_sampler = |filter: u32, max_anisotropy: u32| StaticSampler {
            filter,
            address: [1, 1, 1],
            mip_lod_bias: 0.0,
            max_anisotropy,
            comparison: 1,
            border: 0,
            min_lod: 0.0,
            max_lod: 12.0,
        };
        let list = [
            base_sampler(0x15, 1),  // linear
            base_sampler(0x00, 1),  // point
            base_sampler(0x95, 1),  // comparison linear
            base_sampler(0xD5, 4),  // comparison aniso
            base_sampler(0x55, 4),  // standard aniso linear-mip
            base_sampler(0x54, 2),  // standard aniso point-mip
        ];
        let (off_out, off_sec) =
            apply_static_samplers_with_options(&list, &[], SecBiasMode::Off, 0.0, true, false);
        assert!(matches!(off_out, Cow::Borrowed(_)));
        assert!(!off_sec);
        assert_eq!(off_out[4].max_anisotropy, 4);
        assert_eq!(off_out[5].max_anisotropy, 2);

        let (on_out, on_sec) =
            apply_static_samplers_with_options(&list, &[], SecBiasMode::Off, 0.0, true, true);
        assert!(matches!(on_out, Cow::Owned(_)));
        assert!(!on_sec);
        assert_eq!(on_out[0].max_anisotropy, 1);
        assert_eq!(on_out[1].max_anisotropy, 1);
        assert_eq!(on_out[2].max_anisotropy, 1);
        assert_eq!(on_out[3].max_anisotropy, 4);
        assert_eq!(on_out[4].max_anisotropy, 16);
        assert_eq!(on_out[5].max_anisotropy, 16);
    }
}
