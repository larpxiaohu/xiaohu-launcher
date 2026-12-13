//! Samplers as the host describes them, from the console's sampler
//! description (`CreateSamplerX`), which names the hardware's sampler
//! fields. (Immediate samplers in shader code come decoded with the
//! translation.)

use std::borrow::Cow;
use std::sync::OnceLock;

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
/// - `off` (default): secondary bias is dropped (exact previous behaviour).
/// - `title`: adds `clamp(secondary, -2.0, 31/16)` to the primary LOD bias,
///   clamping the total to `[-16.0, 15.99]`.
/// - `upscaler`: as `title`, except a negative secondary bias is limited to
///   `log2(render_w / output_w)` (`<= 0.0`: `-1.0` at 0.5x Performance,
///   `-0.585` at 0.667x Quality, `0.0` at 1.0x DLAA).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecBiasMode {
    Off,
    Title,
    Upscaler,
}

impl SecBiasMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Title => "title",
            Self::Upscaler => "upscaler",
        }
    }

    /// Canonical disk shader-cache / readiness-key token (`None` when off so
    /// the default keeps existing cache keys unchanged).
    pub const fn cache_key(self) -> Option<&'static str> {
        match self {
            Self::Off => None,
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
                "unrecognized secondary sampler bias mode; expected off, title, or upscaler; leaving off"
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
/// Under `SecBiasMode::Off`, returns `primary` untouched (exact legacy value).
pub(crate) fn combine_bias(
    primary: f32,
    secondary: f32,
    mode: SecBiasMode,
    upscaler_floor: f32,
) -> f32 {
    if mode == SecBiasMode::Off {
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
    bias: f32,
    border: [f32; 4],
}

impl Fields {
    fn host(&self) -> D3D12_SAMPLER_DESC {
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
            MipLODBias: self.bias,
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

/// The console's sampler description (27 words): flags, magnification,
/// minification, mip and depth filters, filter mode, three address modes,
/// minimum and maximum LOD, LOD bias, secondary bias, anisotropy, its bias
/// and threshold, comparison, border color, then tuning words.
pub(crate) fn console(words: &[u32; 27]) -> D3D12_SAMPLER_DESC {
    note_console(words);
    let mode = sec_bias_mode();
    let upscaler_floor = if mode == SecBiasMode::Upscaler {
        upscaler_bias_floor_from_ratio(crate::dlss::active_render_ratio())
    } else {
        0.0
    };
    console_with_mode(words, mode, upscaler_floor)
}

/// Pure core of [`console`]: applies `words[12]` (secondary LOD bias) under
/// `mode` and `upscaler_floor` (untouched when `mode == SecBiasMode::Off`).
pub(crate) fn console_with_mode(
    words: &[u32; 27],
    mode: SecBiasMode,
    upscaler_floor: f32,
) -> D3D12_SAMPLER_DESC {
    let f = |i: usize| f32::from_bits(words[i]);
    Fields {
        mag: words[1],
        min: words[2],
        mip: words[3],
        mode: words[5],
        address: [words[6], words[7], words[8]],
        min_lod: f(9),
        max_lod: f(10),
        bias: combine_bias(f(11), f(12), mode, upscaler_floor),
        anisotropy: words[13],
        compare: words[16],
        border: [f(17), f(18), f(19), f(20)],
    }
    .host()
}

/// Applies the active [`sec_bias_mode`] to a stage's decoded immediate
/// [`StaticSampler`] list using the raw console sampler words (`raw_words`,
/// word 2 bits 14-19 = signed 1.4 secondary bias).
///
/// Returns `(effective_samplers, used_secondary_bias)`:
/// - When `mode == SecBiasMode::Off` or no sampler has non-zero secondary bias
///   bits, borrows `static_samplers` with zero allocation and `false`.
/// - Otherwise returns an owned copy with updated `mip_lod_bias` and `true`.
pub(crate) fn effective_static_samplers<'a>(
    static_samplers: &'a [StaticSampler],
    raw_words: &[[u32; 4]],
) -> (Cow<'a, [StaticSampler]>, bool) {
    let mode = sec_bias_mode();
    if mode == SecBiasMode::Off || static_samplers.is_empty() || raw_words.is_empty() {
        return (Cow::Borrowed(static_samplers), false);
    }
    let upscaler_floor = if mode == SecBiasMode::Upscaler {
        upscaler_bias_floor_from_ratio(crate::dlss::active_render_ratio())
    } else {
        0.0
    };
    apply_static_samplers_sec_bias(static_samplers, raw_words, mode, upscaler_floor)
}

/// Pure core of [`effective_static_samplers`] for unit testing.
pub(crate) fn apply_static_samplers_sec_bias<'a>(
    static_samplers: &'a [StaticSampler],
    raw_words: &[[u32; 4]],
    mode: SecBiasMode,
    upscaler_floor: f32,
) -> (Cow<'a, [StaticSampler]>, bool) {
    if mode == SecBiasMode::Off || static_samplers.is_empty() || raw_words.is_empty() {
        return (Cow::Borrowed(static_samplers), false);
    }
    let any_sec = static_samplers
        .iter()
        .zip(raw_words.iter())
        .any(|(_, w)| (w[2] >> 14) & 0x3F != 0);
    if !any_sec {
        return (Cow::Borrowed(static_samplers), false);
    }
    let mut out = static_samplers.to_vec();
    for (s, w) in out.iter_mut().zip(raw_words.iter()) {
        let sec = immediate_secondary_bias(w[2]);
        if sec != 0.0 {
            s.mip_lod_bias = combine_bias(s.mip_lod_bias, sec, mode, upscaler_floor);
        }
    }
    (Cow::Owned(out), true)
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
        let before = super::console(&words);
        note_console(&words);
        note_console(&words);
        assert_eq!(before.MipLODBias, 0.5);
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

        assert_eq!(console_with_mode(&words, SecBiasMode::Off, perf_floor).MipLODBias, 0.0);
        assert_eq!(console_with_mode(&words, SecBiasMode::Title, perf_floor).MipLODBias, -2.0);
        assert_eq!(console_with_mode(&words, SecBiasMode::Upscaler, perf_floor).MipLODBias, -1.0);
        assert!(
            (console_with_mode(&words, SecBiasMode::Upscaler, quality_floor).MipLODBias
                - quality_floor)
                .abs()
                < 1e-6
        );
        assert_eq!(console_with_mode(&words, SecBiasMode::Upscaler, dlaa_floor).MipLODBias, 0.0);

        // Non-zero primary bias combines additively.
        words[11] = 0.5f32.to_bits();
        assert_eq!(console_with_mode(&words, SecBiasMode::Off, perf_floor).MipLODBias, 0.5);
        assert_eq!(console_with_mode(&words, SecBiasMode::Title, perf_floor).MipLODBias, -1.5);
        assert_eq!(console_with_mode(&words, SecBiasMode::Upscaler, perf_floor).MipLODBias, -0.5);
        assert_eq!(console_with_mode(&words, SecBiasMode::Upscaler, dlaa_floor).MipLODBias, 0.5);

        // Secondary bias is clamped to [-2.0, 31/16]; positive secondary is not clipped by upscaler floor.
        words[11] = 0.0f32.to_bits();
        words[12] = (-5.0f32).to_bits();
        assert_eq!(console_with_mode(&words, SecBiasMode::Title, perf_floor).MipLODBias, -2.0);
        words[12] = 5.0f32.to_bits();
        assert_eq!(console_with_mode(&words, SecBiasMode::Title, perf_floor).MipLODBias, 1.9375);
        assert_eq!(console_with_mode(&words, SecBiasMode::Upscaler, perf_floor).MipLODBias, 1.9375);

        // Mild negative secondary (-0.5) stays -0.5 when upscaler floor is -1.0.
        words[12] = (-0.5f32).to_bits();
        assert_eq!(console_with_mode(&words, SecBiasMode::Upscaler, perf_floor).MipLODBias, -0.5);

        // Total is clamped to D3D12's [-16.0, 15.99] and NaN secondary never poisons MipLODBias.
        assert_eq!(combine_bias(-15.5, -2.0, SecBiasMode::Title, 0.0), -16.0);
        assert_eq!(combine_bias(15.0, 1.9375, SecBiasMode::Title, 0.0), 15.99);
        assert_eq!(combine_bias(0.25, f32::NAN, SecBiasMode::Title, 0.0), 0.25);
        assert_eq!(combine_bias(0.25, -2.0, SecBiasMode::Upscaler, f32::NAN), 0.25);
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
        for s in &base {
            assert_eq!(s.mip_lod_bias, 0.5);
        }

        // Off: borrows untouched, used=false.
        let (off, used_off) = apply_static_samplers_sec_bias(&base, &raw, SecBiasMode::Off, -1.0);
        assert!(matches!(off, Cow::Borrowed(_)));
        assert!(!used_off);
        assert_eq!(off[0].mip_lod_bias, 0.5);

        // Title: adds full s1.4 secondary bias.
        let (title, used_title) =
            apply_static_samplers_sec_bias(&base, &raw, SecBiasMode::Title, -1.0);
        assert!(used_title);
        assert_eq!(title[0].mip_lod_bias, -1.5);
        assert_eq!(title[1].mip_lod_bias, 2.4375);
        assert_eq!(title[2].mip_lod_bias, 0.0);

        // Upscaler at Performance (-1.0): caps -2.0 at -1.0, leaves +1.9375 and -0.5 intact.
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
