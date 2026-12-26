//! Opt-in per-class skip list and loud-colour poison verification for
//! alias-pool discard zero-fills (`XIAOHU_DISCARD_ZERO`, alias
//! `VICTORY_DISCARD_ZERO`, default OFF).
//!
//! When alias-pool memory sharing is active (`crate::poolheap`), the barrier
//! translator (`crate::barriers::zero_textures`) zeroes pooled textures that
//! the title discards out of `LAYOUT_UNDEFINED` into a shader-accessible layout
//! (`UNORDERED_ACCESS`, `SHADER_RESOURCE`, etc.), because the host's discard
//! leaves previous overlapping pool members' writes in memory whereas console
//! compressed-metadata discards read as zero.
//!
//! Many of those transient render-graph targets are overwritten across every
//! texel before any shader reads them; clearing them splits Enhanced Barrier
//! batches into `-> RENDER_TARGET`, `ClearRenderTargetView` per mip, and
//! `RENDER_TARGET -> final layout` transitions (~150–180 extra clears and
//! barrier splits per frame).
//!
//! Modes (`XIAOHU_DISCARD_ZERO` / `VICTORY_DISCARD_ZERO`):
//! - `0` / `off` (default): disabled; exact existing barrier path unchanged.
//! - `1` / `on` / `skip` / `uav`: skip zero-fill for verified single-mip,
//!   single-layer 2D `UNORDERED_ACCESS` full/half render-resolution transient
//!   classes proven overwritten-before-read. All `SHADER_RESOURCE` / read-only
//!   discards, unlisted classes, typeless formats, multi-mip textures
//!   (including half-res 4-mip `RGBA16F` skin scattering and compositing
//!   chains), 3D/array textures, `R32_UINT` (castable to `R9G9B9E5` radiance),
//!   `R8G8_UNORM`, half-res `R11G11B10_FLOAT` reflection radiance, and
//!   quarter-res `R11G11B10_FLOAT` lens-flare targets stay zeroed. The
//!   `LAYOUT_UNDEFINED -> target` `DISCARD` barrier is always kept so AMD
//!   RDNA 2/3 DCC metadata resets cleanly.
//! - `aggressive`: accepted for compatibility; all `SHADER_RESOURCE` and
//!   hard-protected classes remain zeroed.
//! - `poison` (or `poison:skipped` / `poison:uav`): fill every class that `1`
//!   would skip with a loud HDR magenta colour (`POISON_COLOR`) instead of
//!   skipping or zeroing, while keeping required/unlisted classes zeroed. If
//!   any skipped class is read before being fully overwritten, the loud colour
//!   shows up directly in screenshots.
//! - `poison:aggressive`: poison every class that `aggressive` would skip.
//! - `poison:all`: poison every pooled texture that would be zeroed (verifies
//!   that poison detection visibly flags real read-before-write classes such as
//!   half-res reflection radiance).
//! - `poison:unlisted`: poison only classes not covered by the verified table
//!   (for auditing candidate classes at a new resolution).
//! - `tally`: zero everything normally while recording per-class counts and
//!   logging the top discarded classes once the sample threshold is reached.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_DIMENSION_TEXTURE3D,
};

/// Default loud, finite HDR magenta colour used by `ClearRenderTargetView` in
/// poison modes for 1/3/4-channel float/UNORM formats (`[4095, 0, 4095, 0.5]`).
/// Clamps to `(1.0, 0.0, 1.0, 0.5)` in UNORM formats, stays finite and
/// unmistakable in FP16 (`max 65504`) and R11G11B10F (`max 65024`), and uses
/// `alpha = 0.5` so neither `a` nor `1.0 - a` masks out the magenta RGB.
pub(crate) const POISON_COLOR: [f32; 4] = [4095.0, 0.0, 4095.0, 0.5];

/// Format-aware poison clear colour for `ClearRenderTargetView`.
///
/// A single `[4096, 0, 4096, 1]` constant leaves blind spots on skipped classes:
/// - `R16_UINT` receives `0x1000` (bits `0..11` all zero!).
/// - `R16G16_FLOAT` receives `0.0` in channel `.g`/`.y`.
/// - `A = 1.0` cancels `1.0 - a` blends.
///
/// Choosing per format fills every bit of `R8_UINT`/`R16_UINT`, fills both
/// channels of 2-channel float/UNORM formats, and keeps finite HDR magenta
/// with `A = 0.5` on colour formats.
pub(crate) fn poison_color_for(format: u32) -> [f32; 4] {
    match format {
        // DXGI_FORMAT_*_UINT (R32G32B32A32/R32G32B32/R16G16B16A16/R32G32/
        // R10G10B10A2/R8G8B8A8/R16G16/R32/R8G8/R16/R8_UINT): sets all bits
        // in R8_UINT (0xFF) and R16_UINT (0xFFFF) so low-bit masks/indices
        // cannot read as zero.
        3 | 7 | 12 | 17 | 25 | 30 | 36 | 42 | 50 | 57 | 62 => [65535.0; 4],
        // DXGI_FORMAT_*_SINT: non-zero finite positive integer in every width.
        4 | 8 | 14 | 18 | 32 | 38 | 43 | 52 | 59 | 64 => [127.0; 4],
        // Two-channel float/UNORM/SNORM (R32G32F, R16G16F/UNORM/SNORM,
        // R8G8_UNORM/SNORM): poison both R and G so `.y`/`.g` is never 0.0.
        16 | 34 | 35 | 37 | 49 | 51 => [4095.0, 4095.0, 4095.0, 1.0],
        _ => POISON_COLOR,
    }
}

/// 32-bit repeating word written into the lazily allocated poison copy buffer
/// for non-RT `Taken::Copied` textures in poison mode (`0x4455_4455`: bytes
/// `[0x55, 0x44, 0x55, 0x44]` with no zero bytes, finite `853.07` as FP32,
/// `(4.33, 4.33)` as FP16, and non-zero low bits in UNORM8/16 and UINT8/16).
pub(crate) const POISON_COPY_WORD: u32 = 0x4455_4455;

/// Operating mode selected by `XIAOHU_DISCARD_ZERO` / `VICTORY_DISCARD_ZERO`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DiscardZeroMode {
    /// Default: exact old path, zero overhead.
    Off,
    /// Skip verified `UNORDERED_ACCESS` transient render-graph classes.
    SkipUav,
    /// Skip verified `UNORDERED_ACCESS` and `SHADER_RESOURCE` classes.
    SkipAggressive,
    /// Poison every class skipped by `SkipUav` (keeps required/unlisted zeroed).
    PoisonSkippedUav,
    /// Poison every class skipped by `SkipAggressive`.
    PoisonSkippedAggressive,
    /// Poison every pooled discard that would be zeroed.
    PoisonAll,
    /// Poison only pooled discards not in the verified skip table.
    PoisonUnlisted,
    /// Zero every pooled discard as usual, but tally and log per-class traffic.
    Tally,
}

impl DiscardZeroMode {
    #[inline]
    pub(crate) fn is_off(self) -> bool {
        self == Self::Off
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::SkipUav => "skip",
            Self::SkipAggressive => "aggressive",
            Self::PoisonSkippedUav => "poison",
            Self::PoisonSkippedAggressive => "poison:aggressive",
            Self::PoisonAll => "poison:all",
            Self::PoisonUnlisted => "poison:unlisted",
            Self::Tally => "tally",
        }
    }
}

impl fmt::Display for DiscardZeroMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Action taken for one pooled texture discard.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub(crate) enum Act {
    /// Zero-fill as before (clear or copy).
    Zero,
    /// Skip the zero-fill; the title overwrites every texel before reading.
    Skip,
    /// Fill with loud poison colour/pattern to verify nothing reads unwritten texels.
    Poison,
}

/// Parses `XIAOHU_DISCARD_ZERO` / `VICTORY_DISCARD_ZERO`. Unset, empty, or
/// unrecognized values fall back safely to `DiscardZeroMode::Off`.
pub fn parse_mode(raw: Option<&str>) -> DiscardZeroMode {
    let Some(val) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return DiscardZeroMode::Off;
    };
    match val.to_ascii_lowercase().as_str() {
        "0" | "off" | "false" | "no" => DiscardZeroMode::Off,
        "1" | "on" | "true" | "yes" | "skip" | "uav" => DiscardZeroMode::SkipUav,
        "aggressive" | "srv" | "full" => DiscardZeroMode::SkipAggressive,
        "poison" | "poison:skipped" | "poison:uav" | "poison:skip" => {
            DiscardZeroMode::PoisonSkippedUav
        }
        "poison:aggressive" | "poison:srv" | "poison:full" => {
            DiscardZeroMode::PoisonSkippedAggressive
        }
        "poison:all" => DiscardZeroMode::PoisonAll,
        "poison:unlisted" => DiscardZeroMode::PoisonUnlisted,
        "tally" | "audit" | "log" => DiscardZeroMode::Tally,
        other => {
            tracing::warn!(
                value = other,
                "perf: unrecognized XIAOHU_DISCARD_ZERO value; leaving off \
                 (valid: 0/off, 1/skip/uav, aggressive, poison, poison:aggressive, \
                 poison:all, poison:unlisted, tally)"
            );
            DiscardZeroMode::Off
        }
    }
}

static MODE: OnceLock<DiscardZeroMode> = OnceLock::new();

/// Resolves `XIAOHU_DISCARD_ZERO` (alias `VICTORY_DISCARD_ZERO`) once on the
/// startup thread after `victory-settings.txt` and logging setup. Default OFF.
pub fn init_discard_zero() {
    let mode = *MODE.get_or_init(|| {
        let raw = std::env::var("XIAOHU_DISCARD_ZERO")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                std::env::var("VICTORY_DISCARD_ZERO")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            });
        let parsed = parse_mode(raw.as_deref());
        tracing::info!(
            mode = parsed.as_str(),
            "perf: alias-pool discard-zero class skipping (XIAOHU_DISCARD_ZERO)"
        );
        parsed
    });
    let _ = mode;
}

/// Active mode (`Off` if not initialized or disabled). Single `OnceLock::get()`
/// load on the barrier hot path.
#[inline]
pub(crate) fn mode() -> DiscardZeroMode {
    MODE.get().copied().unwrap_or(DiscardZeroMode::Off)
}

/// Normalized target layout category for discard classification.
/// `XIAOHU_AT="7100 zero_fill=0"`: from here on no pooled texture is given
/// zeros as it is taken into use. FOR MEASURING ONLY: the most that leaving
/// out zero-fills can ever win, clears and the waits behind them together.
/// The picture may be wrong meanwhile and for a while after (what is read
/// before it is written holds another texture's bytes, and histories keep
/// that), so no judgement of the picture in or behind such a stretch.
static FILLS_LEFT_OUT: AtomicBool = AtomicBool::new(false);
/// Fills left out since the word was last set to `0`.
static LEFT_OUT: AtomicU64 = AtomicU64::new(0);
static LEFT_OUT_FROM: AtomicU64 = AtomicU64::new(0);

/// The frame plan's word `zero_fill`: `1` as ever, `0` none.
pub(crate) fn ask_fill(value: &str) -> bool {
    let out = match value {
        "0" | "off" => true,
        "1" | "on" => false,
        _ => return false,
    };
    let frame = crate::frame::current();
    if FILLS_LEFT_OUT.swap(out, Relaxed) == out {
        return true;
    }
    if out {
        LEFT_OUT.store(0, Relaxed);
        LEFT_OUT_FROM.store(frame, Relaxed);
    } else {
        let frames = frame.saturating_sub(LEFT_OUT_FROM.load(Relaxed)).max(1);
        let fills = LEFT_OUT.load(Relaxed);
        tracing::info!(
            fills,
            frames,
            a_frame = fills / frames,
            "alias pool: zero-fills left out for measuring (XIAOHU_AT zero_fill=0), given again from here"
        );
    }
    true
}

/// Whether fills are left out ([`ask_fill`]): asked once for a `Barrier` call,
/// so that all of it goes by one answer.
#[inline]
pub(crate) fn fills_left_out() -> bool {
    FILLS_LEFT_OUT.load(Relaxed)
}

/// A fill the card would have run was left out (not a second look at the same
/// entry).
pub(crate) fn note_fill_left_out() {
    LEFT_OUT.fetch_add(1, Relaxed);
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum AfterLayout {
    /// `LAYOUT_UNORDERED_ACCESS` (`0x3`), `LAYOUT_DIRECT_UNORDERED_ACCESS`
    /// (`0x14`), or `LAYOUT_COMPUTE_UNORDERED_ACCESS` (`0x1a`).
    Uav,
    /// `LAYOUT_SHADER_RESOURCE` (`0x6`), `LAYOUT_DIRECT_SHADER_RESOURCE` (`0x15`),
    /// or `LAYOUT_COMPUTE_SHADER_RESOURCE` (`0x1b`).
    Srv,
    /// Any other layout (`COMMON`, `GENERIC_READ`, `COPY_SOURCE`, etc.) — never skipped.
    Other(u32),
}

impl AfterLayout {
    #[inline]
    pub(crate) fn from_d3d12(layout: u32) -> Self {
        match layout {
            3 | 20 | 26 => Self::Uav,
            6 | 21 | 27 => Self::Srv,
            other => Self::Other(other),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Uav => "UAV",
            Self::Srv => "SRV",
            Self::Other(_) => "OTHER",
        }
    }
}

/// Concrete texture identity across frames (address-independent).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) struct TexClass {
    pub(crate) format: u32,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) depth: u32,
    pub(crate) mips: u32,
    pub(crate) layers: u32,
    pub(crate) layout: AfterLayout,
}

impl TexClass {
    fn from_desc(desc: &D3D12_RESOURCE_DESC, layout_after: u32) -> Option<Self> {
        let (depth, layers) = match desc.Dimension {
            D3D12_RESOURCE_DIMENSION_TEXTURE2D => (1, u32::from(desc.DepthOrArraySize).max(1)),
            D3D12_RESOURCE_DIMENSION_TEXTURE3D => (u32::from(desc.DepthOrArraySize).max(1), 1),
            _ => return None,
        };
        let width = u32::try_from(desc.Width).ok()?;
        let height = desc.Height;
        if width == 0 || height == 0 {
            return None;
        }
        Some(Self {
            format: desc.Format.0 as u32,
            width,
            height,
            depth,
            mips: u32::from(desc.MipLevels).max(1),
            layers,
            layout: AfterLayout::from_d3d12(layout_after),
        })
    }
}

/// Extent rule for one axis (`width` or `height`) in the built-in skip table.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ExtentRule {
    /// Accept both `floor(render / k)` and `ceil(render / k)`.
    RenderDiv(u32),
}

impl ExtentRule {
    fn resolve(self, render: u32) -> [Option<u32>; 2] {
        match self {
            Self::RenderDiv(k) => {
                if render == 0 || k == 0 {
                    return [None, None];
                }
                let fl = render / k;
                let ce = render.div_ceil(k);
                let nz = |v: u32| (v > 0).then_some(v);
                if fl != ce { [nz(fl), nz(ce)] } else { [nz(fl), None] }
            }
        }
    }
}

/// Built-in entry describing one proven overwritten-before-read texture class.
#[derive(Clone, Copy, Debug)]
struct ClassRule {
    format: u32,
    width: ExtentRule,
    height: ExtentRule,
    depth: u32,
    mips: u32,
    layers: u32,
    layout: AfterLayout,
}

/// Convenience constructor for readable `const` rules.
const fn uav(
    format: u32,
    width: ExtentRule,
    height: ExtentRule,
    depth: u32,
    mips: u32,
    layers: u32,
) -> ClassRule {
    ClassRule { format, width, height, depth, mips, layers, layout: AfterLayout::Uav }
}

const R1: ExtentRule = ExtentRule::RenderDiv(1);
const R2: ExtentRule = ExtentRule::RenderDiv(2);

// DXGI format constants used by transient render-graph targets and hard exclusions.
const F_R16G16B16A16_FLOAT: u32 = 10;
const F_R10G10B10A2_UNORM: u32 = 24;
const F_R11G11B10_FLOAT: u32 = 26;
const F_R8G8B8A8_UNORM: u32 = 28;
const F_R16G16_FLOAT: u32 = 34;
const F_R32_FLOAT: u32 = 41;
const F_R32_UINT: u32 = 42;
const F_R8G8_UNORM: u32 = 49;
const F_R16_UINT: u32 = 57;
const F_R8_UNORM: u32 = 61;
const F_R8_UINT: u32 = 62;
const F_B5G5R5A1_UNORM: u32 = 86;

/// Verified single-mip, single-layer 2D `UNORDERED_ACCESS` full-screen and
/// half-screen compute targets proven overwritten across every texel before any
/// read in every frame.
///
/// Explicitly EXCLUDES (and enforced by `hard_must_zero` so no rule can bypass):
/// - Half-resolution `RGBA16F` 4-mip pyramid (`r/2`, including 16-px rounded
///   sizes): skin scattering reads unwritten/weighted texels (`0 * NaN` survives
///   `exp(-alpha)`), causing multicolored skin glitter and 8-px bands.
/// - Quarter-resolution `R11G11B10_FLOAT` 1-mip (`o/4` and `r/4`): lens-flare /
///   glare passes leave unwritten texels, causing single-frame sunset flashes.
/// - Half-resolution `R11G11B10_FLOAT` 1-mip (`r/2`): reflection radiance reads
///   unwritten texels (night water fringes).
/// - All multi-mip pyramids/atlases (`mips > 1`), all 3D volumes/froxels/LUTs
///   (`depth > 1`), all cubemaps/arrays (`layers > 1`), all `SHADER_RESOURCE` /
///   non-UAV discards (cannot prove write-before-read on cuts/menus/loading),
///   all typeless formats, `R32_UINT` (view-cast to `R9G9B9E5` radiance where
///   finite poison `4096` has exponent 0), `R8G8_UNORM` (partial-coverage mask
///   format), output-relative post-process targets (`O2`/`O4`/`O8`/`O16`),
///   quarter/tile/culling buffers, conditional passes, and fixed-size atlases.
const VERIFIED_UAV_RULES: &[ClassRule] = &[
    // --- Full render-resolution (r x r, 2D, 1 mip, 1 layer) UAV targets ---
    uav(F_R16G16B16A16_FLOAT, R1, R1, 1, 1, 1),
    uav(F_R11G11B10_FLOAT, R1, R1, 1, 1, 1),
    uav(F_R32_FLOAT, R1, R1, 1, 1, 1),
    uav(F_R8G8B8A8_UNORM, R1, R1, 1, 1, 1),
    uav(F_R10G10B10A2_UNORM, R1, R1, 1, 1, 1),
    uav(F_R8_UNORM, R1, R1, 1, 1, 1),
    uav(F_B5G5R5A1_UNORM, R1, R1, 1, 1, 1),
    uav(F_R8_UINT, R1, R1, 1, 1, 1),
    uav(F_R16_UINT, R1, R1, 1, 1, 1),
    // --- Half render-resolution (r/2 x r/2, 2D, 1 mip, 1 layer) UAV targets ---
    uav(F_R32_FLOAT, R2, R2, 1, 1, 1),
    uav(F_R16G16_FLOAT, R2, R2, 1, 1, 1),
    uav(F_R16_UINT, R2, R2, 1, 1, 1),
];

/// `SHADER_RESOURCE` (`LAYOUT_UNDEFINED -> LAYOUT_SHADER_RESOURCE`) discards
/// enter a read-only layout directly and are not provably written before read
/// across cuts, menus, loading screens, resizes, or optional passes; kept empty
/// and additionally blocked by [`hard_must_zero`].
const EXTRA_SRV_RULES: &[ClassRule] = &[];

/// Returns `true` if `format` is a `DXGI_FORMAT_*_TYPELESS` format.
#[inline]
fn is_typeless(format: u32) -> bool {
    matches!(
        format,
        1 | 5 | 9 | 15 | 19 | 23 | 27 | 33 | 39 | 44 | 48 | 53 | 60 | 70 | 73 | 76 | 79 | 82 | 90 | 92 | 94 | 97
    )
}

/// Returns `true` if `(w, h)` matches `base / div` under floor, ceil, or
/// 16-pixel tile alignment (`next_multiple_of(16)` of floor or ceil).
fn matches_scaled_extent(w: u32, h: u32, base: (u32, u32), div: u32) -> bool {
    if base.0 == 0 || base.1 == 0 || div == 0 {
        return false;
    }
    let axis = |val: u32, side: u32| -> bool {
        let fl = side / div;
        let ce = side.div_ceil(div);
        let fl16 = fl.next_multiple_of(16);
        let ce16 = ce.next_multiple_of(16);
        val == fl || val == ce || (fl > 0 && val == fl16) || (ce > 0 && val == ce16)
    };
    axis(w, base.0) && axis(h, base.1)
}

/// Hard safety exclusions checked BEFORE any skip-list lookup and enforced
/// during table resolution so no rule can ever override them:
/// 1. All typeless formats (including `R8G8B8A8_TYPELESS` material-compositing
///    albedo targets whose missed clears caused purple/rainbow surfaces).
/// 2. Any layout outside `Uav` (`Srv`, `COMMON`, `GENERIC_READ`, `COPY_SOURCE`):
///    an `UNDEFINED -> SRV` discard enters a read-only layout directly and is
///    not provably written before read across cuts/menus/loading/optional passes.
/// 3. Half-resolution 4-mip `RGBA16F` (`10`, skin scattering pyramid at `r/2`
///    and 16-px rounded extents) and ALL multi-mip textures (`mips > 1`,
///    including compositing chains, bloom/reflection pyramids, and shadow/normal
///    atlases).
/// 4. All 3D volumes (`depth > 1`) and array/cubemap textures (`layers > 1`).
/// 5. `R32_UINT` (`42`, view-cast to `R9G9B9E5_SHAREDEXP` reflection/GI radiance
///    where finite poison `4096` has exponent 0) and `R8G8_UNORM` (`49`, format
///    of known partial-coverage full-res mask targets).
/// 6. Half-resolution `R11G11B10_FLOAT` (`26`, `depth=1, mips=1, layers=1`)
///    reflection radiance at `r/2` (floor, ceil, and 16-px rounded).
/// 7. Quarter-resolution `R11G11B10_FLOAT` (`26`, `depth=1, mips=1, layers=1`)
///    lens-flare / glare targets at both `o/4` and `r/4` (floor, ceil, and
///    16-px rounded; leaving uncleared causes single-frame sunset color flashes).
pub(crate) fn hard_must_zero(class: &TexClass, render: (u32, u32), output: (u32, u32)) -> bool {
    if is_typeless(class.format) {
        return true;
    }
    if !matches!(class.layout, AfterLayout::Uav) {
        return true;
    }
    // Explicit guard for half-resolution 4-mip RGBA16F skin scattering pyramid
    // (including 16-px rounded extents like 1136x640), plus all multi-mip chains.
    if class.format == F_R16G16B16A16_FLOAT
        && class.depth == 1
        && class.mips == 4
        && class.layers == 1
        && (matches_scaled_extent(class.width, class.height, render, 2)
            || matches_scaled_extent(class.width, class.height, output, 2))
    {
        return true;
    }
    if class.mips > 1 {
        return true;
    }
    if class.depth > 1 || class.layers > 1 {
        return true;
    }
    if matches!(class.format, F_R32_UINT | F_R8G8_UNORM) {
        return true;
    }
    if class.format == F_R11G11B10_FLOAT && class.depth == 1 && class.mips == 1 && class.layers == 1 {
        // Half-resolution reflection radiance (`r/2`, including 16-px rounding).
        if matches_scaled_extent(class.width, class.height, render, 2) {
            return true;
        }
        // Quarter-resolution sunset lens-flare / glare buffer (`o/4` and `r/4`).
        if matches_scaled_extent(class.width, class.height, output, 4)
            || matches_scaled_extent(class.width, class.height, render, 4)
        {
            return true;
        }
    }
    false
}

/// Resolved per-resolution skip table: maps each skippable `TexClass` to
/// `true` if it belongs to the standard UAV skip list, or `false` if it is an
/// aggressive-only candidate.
struct ResolvedTable {
    render: (u32, u32),
    output: (u32, u32),
    /// `true` = standard UAV skip class, `false` = aggressive-only class.
    skippable: HashMap<TexClass, bool>,
}

impl ResolvedTable {
    fn build(render: (u32, u32), output: (u32, u32)) -> Self {
        let mut skippable = HashMap::new();
        if render.0 == 0 || render.1 == 0 || output.0 == 0 || output.1 == 0 {
            return Self { render, output, skippable };
        }
        let mut insert_rules = |rules: &[ClassRule], is_standard_uav: bool| {
            for rule in rules {
                for w in rule.width.resolve(render.0).into_iter().flatten() {
                    for h in rule.height.resolve(render.1).into_iter().flatten() {
                        let class = TexClass {
                            format: rule.format,
                            width: w,
                            height: h,
                            depth: rule.depth,
                            mips: rule.mips,
                            layers: rule.layers,
                            layout: rule.layout,
                        };
                        if !hard_must_zero(&class, render, output) {
                            skippable
                                .entry(class)
                                .and_modify(|std| *std |= is_standard_uav)
                                .or_insert(is_standard_uav);
                        }
                    }
                }
            }
        };
        insert_rules(VERIFIED_UAV_RULES, true);
        insert_rules(EXTRA_SRV_RULES, false);
        Self { render, output, skippable }
    }

    fn decide(&self, mode: DiscardZeroMode, class: &TexClass) -> (Act, ClassifyBucket) {
        if hard_must_zero(class, self.render, self.output) {
            let act = if mode == DiscardZeroMode::PoisonAll {
                Act::Poison
            } else {
                Act::Zero
            };
            return (act, ClassifyBucket::MustZero);
        }
        let entry = self.skippable.get(class).copied();
        let in_uav = entry == Some(true);
        let in_aggressive = entry.is_some();
        match mode {
            DiscardZeroMode::Off => (Act::Zero, ClassifyBucket::Unlisted),
            DiscardZeroMode::SkipUav => {
                if in_uav {
                    (Act::Skip, ClassifyBucket::Skipped)
                } else {
                    (Act::Zero, ClassifyBucket::Unlisted)
                }
            }
            DiscardZeroMode::SkipAggressive => {
                if in_aggressive {
                    (Act::Skip, ClassifyBucket::Skipped)
                } else {
                    (Act::Zero, ClassifyBucket::Unlisted)
                }
            }
            DiscardZeroMode::PoisonSkippedUav => {
                if in_uav {
                    (Act::Poison, ClassifyBucket::Poisoned)
                } else {
                    (Act::Zero, ClassifyBucket::Unlisted)
                }
            }
            DiscardZeroMode::PoisonSkippedAggressive => {
                if in_aggressive {
                    (Act::Poison, ClassifyBucket::Poisoned)
                } else {
                    (Act::Zero, ClassifyBucket::Unlisted)
                }
            }
            DiscardZeroMode::PoisonAll => (
                Act::Poison,
                if in_aggressive {
                    ClassifyBucket::Poisoned
                } else {
                    ClassifyBucket::Unlisted
                },
            ),
            DiscardZeroMode::PoisonUnlisted => {
                if in_uav {
                    (Act::Zero, ClassifyBucket::ZeroedListed)
                } else {
                    (Act::Poison, ClassifyBucket::Unlisted)
                }
            }
            DiscardZeroMode::Tally => {
                if in_uav {
                    (Act::Zero, ClassifyBucket::ZeroedListed)
                } else {
                    (Act::Zero, ClassifyBucket::Unlisted)
                }
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ClassifyBucket {
    Skipped,
    Poisoned,
    MustZero,
    GraceZeroed,
    ZeroedListed,
    Unlisted,
}

fn pack_sizes(render: (u32, u32), output: (u32, u32)) -> u64 {
    let sides = [render.0, render.1, output.0, output.1];
    if sides.iter().any(|&v| v == 0 || v > 0xffff) || render.0 > output.0 || render.1 > output.1 {
        return 0;
    }
    (u64::from(render.0) << 48)
        | (u64::from(render.1) << 32)
        | (u64::from(output.0) << 16)
        | u64::from(output.1)
}

fn unpack_sizes(packed: u64) -> ((u32, u32), (u32, u32)) {
    (
        (((packed >> 48) & 0xffff) as u32, ((packed >> 32) & 0xffff) as u32),
        (((packed >> 16) & 0xffff) as u32, (packed & 0xffff) as u32),
    )
}

/// Resolves the effective `(render, output)` pair and whether it came from an
/// explicit upscaler report (`true`) or a verified 1:1 native-scene fallback
/// (`false`).
///
/// Only falls back to `(output, output)` when `allow_native_fallback` is true
/// (the title's temporal scene scale was explicitly patched to `1.0` via
/// `XIAOHU_NATIVE_SCENE=1` or native ultrawide, and no layer upscaler is
/// active). With `XIAOHU_UPSCALER=off` on stock 16:9 the title's own TAA2
/// renders at `2/3` of output, NOT `(output, output)`, so falling back
/// unconditionally would skip output-resolution post targets (`O1`/`O2`).
fn effective_sizes(
    explicit_render: (u32, u32),
    output: (u32, u32),
    allow_native_fallback: bool,
) -> ((u32, u32), (u32, u32), bool) {
    if output.0 == 0 || output.1 == 0 {
        return ((0, 0), (0, 0), false);
    }
    if explicit_render.0 > 0
        && explicit_render.1 > 0
        && explicit_render.0 <= output.0
        && explicit_render.1 <= output.1
    {
        (explicit_render, output, true)
    } else if allow_native_fallback {
        (output, output, false)
    } else {
        ((0, 0), (0, 0), false)
    }
}

/// Number of full subsequent frames after any resolution change or upscaler
/// frame reset during which every pooled discard stays zeroed (guards the
/// transition frames after a resize or live mode switch; `arm_grace` adds `1`
/// so an event at `Host::present` at the end of frame `N` still covers `N+1`
/// and `N+2`).
const POST_RESIZE_ZERO_FRAMES: u64 = 2;

/// Lock-free tracker for active `(render, output)` sizes, native no-upscaler
/// fallback, and the post-resize zeroing grace window.
struct SizeTracker {
    packed_sizes: AtomicU64,
    explicit_render: AtomicU64,
    last_output: AtomicU64,
    from_upscaler: AtomicBool,
    zero_until_frame: AtomicU64,
}

impl SizeTracker {
    const fn new() -> Self {
        Self {
            packed_sizes: AtomicU64::new(0),
            explicit_render: AtomicU64::new(0),
            last_output: AtomicU64::new(0),
            from_upscaler: AtomicBool::new(false),
            zero_until_frame: AtomicU64::new(0),
        }
    }

    fn arm_grace(&self, frame: u64) {
        self.zero_until_frame
            .fetch_max(frame.saturating_add(POST_RESIZE_ZERO_FRAMES + 1), Relaxed);
    }

    fn in_grace(&self, frame: u64) -> bool {
        let until = self.zero_until_frame.load(Relaxed);
        until != 0 && frame < until
    }

    fn publish_sizes(&self, render: (u32, u32), output: (u32, u32), frame: u64) {
        if render.0 == 0 || render.1 == 0 || output.0 == 0 || output.1 == 0 {
            return;
        }
        let packed = pack_sizes(render, output);
        if packed == 0 {
            return;
        }
        if self.packed_sizes.load(Relaxed) == packed && self.from_upscaler.load(Relaxed) {
            return;
        }
        self.explicit_render
            .store((u64::from(render.0) << 32) | u64::from(render.1), Relaxed);
        self.last_output
            .store((u64::from(output.0) << 32) | u64::from(output.1), Relaxed);
        self.from_upscaler.store(true, Relaxed);
        let prev = self.packed_sizes.swap(packed, Relaxed);
        if prev != 0 && prev != packed {
            self.arm_grace(frame);
        }
    }

    fn note_render_size(&self, width: u32, height: u32, fallback_output: Option<(u32, u32)>, frame: u64) {
        if width == 0 || height == 0 {
            return;
        }
        self.explicit_render
            .store((u64::from(width) << 32) | u64::from(height), Relaxed);
        let out = {
            let p = self.last_output.load(Relaxed);
            if p != 0 {
                ((p >> 32) as u32, (p & 0xffff_ffff) as u32)
            } else if let Some(o) = fallback_output {
                o
            } else {
                return;
            }
        };
        let (eff_r, eff_o, from_up) = effective_sizes((width, height), out, false);
        let packed = pack_sizes(eff_r, eff_o);
        if packed != 0 {
            self.from_upscaler.store(from_up, Relaxed);
            let prev = self.packed_sizes.swap(packed, Relaxed);
            if prev != 0 && prev != packed {
                self.arm_grace(frame);
            }
        }
    }

    fn note_output_size(&self, width: u32, height: u32, allow_native_fallback: bool, frame: u64) {
        if width == 0 || height == 0 {
            return;
        }
        let packed_out = (u64::from(width) << 32) | u64::from(height);
        let cur_out = self.last_output.load(Relaxed);
        let cur_packed = self.packed_sizes.load(Relaxed);
        if cur_out == packed_out {
            if cur_packed != 0 {
                return;
            }
            if !allow_native_fallback && self.explicit_render.load(Relaxed) == 0 {
                return;
            }
        }
        let prev_out = self.last_output.swap(packed_out, Relaxed);
        let output_changed = prev_out != 0 && prev_out != packed_out;
        if output_changed {
            // Invalidate any render size published for the old output resolution
            // (whether the output shrank or grew) and arm the post-resize grace window.
            self.explicit_render.store(0, Relaxed);
            self.arm_grace(frame);
        }
        let r = self.explicit_render.load(Relaxed);
        let mut explicit = if r != 0 {
            ((r >> 32) as u32, (r & 0xffff_ffff) as u32)
        } else {
            (0, 0)
        };
        if explicit.0 > width || explicit.1 > height {
            self.explicit_render.store(0, Relaxed);
            explicit = (0, 0);
        }
        let (eff_r, eff_o, from_up) = effective_sizes(explicit, (width, height), allow_native_fallback);
        let packed = pack_sizes(eff_r, eff_o);
        self.from_upscaler.store(from_up, Relaxed);
        let prev = self.packed_sizes.swap(packed, Relaxed);
        if prev != 0 && prev != packed {
            self.arm_grace(frame);
        }
    }

    fn on_frame_reset(&self, frame: u64) {
        self.explicit_render.store(0, Relaxed);
        self.from_upscaler.store(false, Relaxed);
        self.packed_sizes.store(0, Relaxed);
        self.arm_grace(frame);
    }

    fn current_packed(&self) -> u64 {
        self.packed_sizes.load(Relaxed)
    }

    fn source_label(&self) -> &'static str {
        if self.from_upscaler.load(Relaxed) { "upscaler" } else { "native" }
    }
}

static SIZES: SizeTracker = SizeTracker::new();
/// Set only when startup explicitly patched the title's stock `2/3` temporal
/// scale to `1.0` (`XIAOHU_NATIVE_SCENE=1` or native ultrawide), proving that
/// upscaler-off frames actually render at `(output, output)`.
static ALLOW_NATIVE_FALLBACK: AtomicBool = AtomicBool::new(false);
static SHARED_TABLE: Mutex<Option<(u64, Arc<ResolvedTable>)>> = Mutex::new(None);

thread_local! {
    static TLS_TABLE: RefCell<Option<(u64, Arc<ResolvedTable>)>> = const { RefCell::new(None) };
}

/// Signals that the title's stock `2/3` temporal scene scale was patched to
/// `1.0` (`XIAOHU_NATIVE_SCENE=1` or native ultrawide), allowing native
/// `(output, output)` fallback when no layer upscaler is active.
pub fn enable_native_scene_fallback() {
    ALLOW_NATIVE_FALLBACK.store(true, Relaxed);
}

/// Publishes the title's current `(render, output)` resolution pair from an
/// upscaler (`dlss::render_size`, `dlss::dispatch`). No-op when off or unchanged.
pub(crate) fn publish_sizes(render: (u32, u32), output: (u32, u32)) {
    if mode().is_off() {
        return;
    }
    SIZES.publish_sizes(render, output, crate::frame::current());
}

/// Publishes the title's render size (e.g. from TAA2 / own upscaler), pairing
/// it with the last known output size or the host picture/swapchain output size.
pub(crate) fn note_render_size(width: u32, height: u32) {
    if mode().is_off() {
        return;
    }
    let fallback = crate::host::picture_size()
        .or_else(crate::host::output_size)
        .map(|[w, h]| (w, h));
    SIZES.note_render_size(width, height, fallback, crate::frame::current());
}

/// Publishes the title's output (primary-plane) size from presentation or
/// swap-chain creation/resize.
///
/// When an upscaler has published a valid render size for this output size,
/// keeps `(explicit_render, (width, height))`. Falls back to native
/// `((width, height), (width, height))` ONLY when no layer upscaler is active
/// AND the title's temporal scene scale was explicitly patched to `1.0`
/// ([`enable_native_scene_fallback`]); otherwise keeps `packed_sizes == 0` so
/// stock `2/3` TAA2 and pre-dispatch/post-reset upscaled frames never skip
/// output-resolution post-processing targets. No-op when off or unchanged.
pub(crate) fn note_output_size(width: u32, height: u32) {
    if mode().is_off() {
        return;
    }
    let allow_native = ALLOW_NATIVE_FALLBACK.load(Relaxed) && !crate::dlss::answers();
    SIZES.note_output_size(width, height, allow_native, crate::frame::current());
}

/// Clears cached render sizes on a live upscaler/mode/resolution frame reset
/// (`dlss::resetting`) and arms the post-resize zeroing grace window so stale
/// dimensions never misclassify textures across a mode switch.
pub(crate) fn on_frame_reset() {
    if mode().is_off() {
        return;
    }
    SIZES.on_frame_reset(crate::frame::current());
}

fn current_table() -> Arc<ResolvedTable> {
    let key = SIZES.current_packed();
    TLS_TABLE.with(|cell| {
        if let Some((cached_key, table)) = cell.borrow().as_ref()
            && *cached_key == key
        {
            return Arc::clone(table);
        }
        let table = {
            let mut guard = SHARED_TABLE.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((shared_key, table)) = guard.as_ref()
                && *shared_key == key
            {
                Arc::clone(table)
            } else {
                let (render, output) = unpack_sizes(key);
                let built = Arc::new(ResolvedTable::build(render, output));
                if key != 0 && !mode().is_off() {
                    let uav_count = built.skippable.values().filter(|&&is_uav| is_uav).count();
                    let source = SIZES.source_label();
                    tracing::info!(
                        mode = mode().as_str(),
                        source,
                        render = format_args!("{}x{}", render.0, render.1),
                        output = format_args!("{}x{}", output.0, output.1),
                        uav_classes = uav_count,
                        "discard-zero: resolved skip table for title sizes (unlisted and hard-protected classes stay zeroed)"
                    );
                }
                *guard = Some((key, Arc::clone(&built)));
                built
            }
        };
        *cell.borrow_mut() = Some((key, Arc::clone(&table)));
        table
    })
}

/// Approximate element byte size and block dimension for common DXGI formats
/// (for INFO traffic accounting only; never affects correctness).
fn format_layout(format: u32) -> (u32, u32) {
    match format {
        1..=4 => (16, 1),                      // R32G32B32A32
        5..=8 => (12, 1),                      // R32G32B32
        9..=18 => (8, 1),                      // R16G16B16A16 / R32G32
        19..=47 | 67 | 87..=93 => (4, 1),      // 32-bit colour / depth
        48..=59 | 85 | 86 | 115 => (2, 1),     // 16-bit
        60..=66 => (1, 1),                     // 8-bit
        70..=72 | 79..=81 => (8, 4),           // BC1 / BC4
        73..=78 | 82..=84 | 94..=99 => (16, 4), // BC2 / BC3 / BC5 / BC6H / BC7
        _ => (4, 1),
    }
}

/// Estimates texel bytes covered by barrier subresource range `sub` on `class`.
fn subresource_bytes(class: &TexClass, sub: [u32; 6]) -> u64 {
    let (elem_bytes, block_dim) = format_layout(class.format);
    let mips = class.mips.max(1);
    let slices = class.layers.max(1);
    let (mip_range, slice_range) = if sub[0] == u32::MAX {
        (0..mips, 0..slices)
    } else if sub[1] == 0 {
        let mip = sub[0] % mips;
        let slice = (sub[0] / mips) % slices;
        (mip..mip + 1, slice..slice + 1)
    } else {
        (
            sub[0]..sub[0].saturating_add(sub[1]).min(mips),
            sub[2]..sub[2].saturating_add(sub[3].max(1)).min(slices),
        )
    };
    let slice_count = u64::from(slice_range.len() as u32);
    if slice_count == 0 {
        return 0;
    }
    let mut bytes = 0u64;
    for mip in mip_range {
        let w = (class.width >> mip).max(1);
        let h = (class.height >> mip).max(1);
        let d = (class.depth >> mip).max(1);
        let bx = u64::from(w.div_ceil(block_dim));
        let by = u64::from(h.div_ceil(block_dim));
        bytes = bytes.saturating_add(bx * by * u64::from(d) * u64::from(elem_bytes) * slice_count);
    }
    bytes
}

/// Number of pooled discards sampled before emitting the one-shot proof INFO
/// line (about ~90 frames / ~2 seconds of active rendering). Once emitted, the
/// hot path stops writing shared atomic counters (one relaxed load only).
const REPORT_AT: u64 = 16_384;

static TOTAL_SEEN: AtomicU64 = AtomicU64::new(0);
static START_FRAME: AtomicU64 = AtomicU64::new(0);
static SKIPPED_COUNT: AtomicU64 = AtomicU64::new(0);
static SKIPPED_BYTES: AtomicU64 = AtomicU64::new(0);
static ZEROED_COUNT: AtomicU64 = AtomicU64::new(0);
static ZEROED_BYTES: AtomicU64 = AtomicU64::new(0);
static POISONED_COUNT: AtomicU64 = AtomicU64::new(0);
static POISONED_BYTES: AtomicU64 = AtomicU64::new(0);
static MUST_ZERO_COUNT: AtomicU64 = AtomicU64::new(0);
static GRACE_ZEROED_COUNT: AtomicU64 = AtomicU64::new(0);
static UNLISTED_COUNT: AtomicU64 = AtomicU64::new(0);
static REPORTED: AtomicBool = AtomicBool::new(false);

static TALLY_MAP: OnceLock<Mutex<HashMap<(TexClass, Act), (u64, u64)>>> = OnceLock::new();

fn record_sample(
    active_mode: DiscardZeroMode,
    class: TexClass,
    act: Act,
    bucket: ClassifyBucket,
    bytes: u64,
    render: (u32, u32),
    output: (u32, u32),
) {
    if TOTAL_SEEN.load(Relaxed) >= REPORT_AT {
        return;
    }
    let frame = crate::frame::current();
    if START_FRAME.load(Relaxed) == 0 && frame > 0 {
        let _ = START_FRAME.compare_exchange(0, frame, Relaxed, Relaxed);
    }
    match act {
        Act::Skip => {
            SKIPPED_COUNT.fetch_add(1, Relaxed);
            SKIPPED_BYTES.fetch_add(bytes, Relaxed);
        }
        Act::Zero => {
            ZEROED_COUNT.fetch_add(1, Relaxed);
            ZEROED_BYTES.fetch_add(bytes, Relaxed);
        }
        Act::Poison => {
            POISONED_COUNT.fetch_add(1, Relaxed);
            POISONED_BYTES.fetch_add(bytes, Relaxed);
        }
    }
    match bucket {
        ClassifyBucket::MustZero => {
            MUST_ZERO_COUNT.fetch_add(1, Relaxed);
        }
        ClassifyBucket::GraceZeroed => {
            GRACE_ZEROED_COUNT.fetch_add(1, Relaxed);
        }
        ClassifyBucket::Unlisted => {
            UNLISTED_COUNT.fetch_add(1, Relaxed);
        }
        ClassifyBucket::Skipped | ClassifyBucket::Poisoned | ClassifyBucket::ZeroedListed => {}
    }
    if active_mode == DiscardZeroMode::Tally {
        let map = TALLY_MAP.get_or_init(|| Mutex::new(HashMap::new()));
        let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.entry((class, act)).or_default();
        entry.0 += 1;
        entry.1 = entry.1.saturating_add(bytes);
    }
    if TOTAL_SEEN.fetch_add(1, Relaxed) + 1 == REPORT_AT && !REPORTED.swap(true, Relaxed) {
        let start = START_FRAME.load(Relaxed);
        let frames = frame.saturating_sub(start).max(1) as f64;
        let mib = |b: u64| b as f64 / (1u64 << 20) as f64 / frames;
        let per = |n: u64| n as f64 / frames;
        let sc = SKIPPED_COUNT.load(Relaxed);
        let sb = SKIPPED_BYTES.load(Relaxed);
        let zc = ZEROED_COUNT.load(Relaxed);
        let zb = ZEROED_BYTES.load(Relaxed);
        let pc = POISONED_COUNT.load(Relaxed);
        let pb = POISONED_BYTES.load(Relaxed);
        let mz = MUST_ZERO_COUNT.load(Relaxed);
        let gz = GRACE_ZEROED_COUNT.load(Relaxed);
        let ul = UNLISTED_COUNT.load(Relaxed);
        tracing::info!(
            mode = active_mode.as_str(),
            source = SIZES.source_label(),
            render = format_args!("{}x{}", render.0, render.1),
            output = format_args!("{}x{}", output.0, output.1),
            frames = frames as u64,
            skipped = sc,
            skipped_per_frame = format_args!("{:.1}", per(sc)),
            skipped_mib_per_frame = format_args!("{:.1}", mib(sb)),
            zeroed = zc,
            zeroed_per_frame = format_args!("{:.1}", per(zc)),
            zeroed_mib_per_frame = format_args!("{:.1}", mib(zb)),
            poisoned = pc,
            poisoned_per_frame = format_args!("{:.1}", per(pc)),
            poisoned_mib_per_frame = format_args!("{:.1}", mib(pb)),
            must_zero = mz,
            grace_zeroed = gz,
            unlisted = ul,
            "discard-zero: first {REPORT_AT} pooled discards classified (said once)"
        );
        if active_mode == DiscardZeroMode::Tally
            && let Some(map) = TALLY_MAP.get()
        {
            let mut rows: Vec<((TexClass, Act), (u64, u64))> =
                map.lock().unwrap_or_else(|e| e.into_inner()).drain().collect();
            rows.sort_unstable_by_key(|&(_, (_, bytes))| std::cmp::Reverse(bytes));
            for ((c, a), (n, b)) in rows.into_iter().take(40) {
                tracing::info!(
                    act = ?a,
                    layout = c.layout.label(),
                    dxgi = c.format,
                    extent = format_args!("{}x{}x{}", c.width, c.height, c.depth),
                    mips = c.mips,
                    layers = c.layers,
                    per_frame = format_args!("{:.2}", per(n)),
                    mib_per_frame = format_args!("{:.2}", mib(b)),
                    "discard-zero tally class"
                );
            }
        }
    }
}

/// Classifies one pooled texture discard (`Taken::Cleared` or `Taken::Copied`).
///
/// Caller should guard on `!mode().is_off()` so the default-off path never
/// enters this function. Set `record_stats = false` for `SwitchMode::Verify`
/// shadow passes to avoid double-counting.
pub(crate) fn classify(
    desc: &D3D12_RESOURCE_DESC,
    layout_after: u32,
    sub: [u32; 6],
    record_stats: bool,
) -> Act {
    let active_mode = mode();
    if active_mode.is_off() {
        return Act::Zero;
    }
    let Some(class) = TexClass::from_desc(desc, layout_after) else {
        return if active_mode == DiscardZeroMode::PoisonAll {
            Act::Poison
        } else {
            Act::Zero
        };
    };
    let table = current_table();
    let (act, bucket) = if SIZES.in_grace(crate::frame::current()) {
        let act = if active_mode == DiscardZeroMode::PoisonAll {
            Act::Poison
        } else {
            Act::Zero
        };
        (act, ClassifyBucket::GraceZeroed)
    } else {
        table.decide(active_mode, &class)
    };
    if record_stats && TOTAL_SEEN.load(Relaxed) < REPORT_AT {
        let bytes = subresource_bytes(&class, sub);
        record_sample(active_mode, class, act, bucket, bytes, table.render, table.output);
    }
    act
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_PC: ((u32, u32), (u32, u32)) = ((1120, 624), (1920, 1080));
    const BALANCED_4K: ((u32, u32), (u32, u32)) = ((2258, 1270), (3840, 2160));
    const PERF_4K: ((u32, u32), (u32, u32)) = ((1920, 1080), (3840, 2160));
    const NATIVE_1080: ((u32, u32), (u32, u32)) = ((1920, 1080), (1920, 1080));
    const NATIVE_1440: ((u32, u32), (u32, u32)) = ((2560, 1440), (2560, 1440));
    const NATIVE_4K: ((u32, u32), (u32, u32)) = ((3840, 2160), (3840, 2160));

    // Additional DXGI format constants used only by unit tests.
    const F_R32G32B32A32_FLOAT: u32 = 2;
    const F_R32G32_UINT: u32 = 17;
    const F_R16G16_UNORM: u32 = 35;
    const F_R8G8_SNORM: u32 = 51;
    const F_R16_FLOAT: u32 = 54;
    const F_R16_UNORM: u32 = 56;

    fn tex2d(format: u32, w: u32, h: u32, mips: u32, layout: AfterLayout) -> TexClass {
        TexClass { format, width: w, height: h, depth: 1, mips, layers: 1, layout }
    }

    // (The switch is one for the process and other tests read barriers beside
    // this one: it is never turned to `0` here.)
    #[test]
    fn the_frame_plan_word_takes_only_its_values_and_starts_as_ever() {
        assert!(!fills_left_out());
        assert!(ask_fill("1") && ask_fill("on"));
        for bad in ["", "2", "none", "yes "] {
            assert!(!ask_fill(bad), "{bad}");
        }
        assert!(!fills_left_out());
        assert_eq!(LEFT_OUT.load(Relaxed), 0);
    }

    #[test]
    fn parse_mode_defaults_off_and_accepts_all_documented_modes() {
        assert_eq!(parse_mode(None), DiscardZeroMode::Off);
        assert_eq!(parse_mode(Some("")), DiscardZeroMode::Off);
        assert_eq!(parse_mode(Some("0")), DiscardZeroMode::Off);
        assert_eq!(parse_mode(Some("off")), DiscardZeroMode::Off);
        assert_eq!(parse_mode(Some("false")), DiscardZeroMode::Off);
        assert_eq!(parse_mode(Some("1")), DiscardZeroMode::SkipUav);
        assert_eq!(parse_mode(Some("on")), DiscardZeroMode::SkipUav);
        assert_eq!(parse_mode(Some("skip")), DiscardZeroMode::SkipUav);
        assert_eq!(parse_mode(Some("uav")), DiscardZeroMode::SkipUav);
        assert_eq!(parse_mode(Some("aggressive")), DiscardZeroMode::SkipAggressive);
        assert_eq!(parse_mode(Some("poison")), DiscardZeroMode::PoisonSkippedUav);
        assert_eq!(parse_mode(Some("POISON")), DiscardZeroMode::PoisonSkippedUav);
        assert_eq!(parse_mode(Some("poison:skipped")), DiscardZeroMode::PoisonSkippedUav);
        assert_eq!(parse_mode(Some("poison:aggressive")), DiscardZeroMode::PoisonSkippedAggressive);
        assert_eq!(parse_mode(Some("poison:all")), DiscardZeroMode::PoisonAll);
        assert_eq!(parse_mode(Some("poison:unlisted")), DiscardZeroMode::PoisonUnlisted);
        assert_eq!(parse_mode(Some("tally")), DiscardZeroMode::Tally);
        assert_eq!(parse_mode(Some("bogus")), DiscardZeroMode::Off);
    }

    #[test]
    fn half_res_radiance_is_never_skipped_at_any_render_scale() {
        for (render, output) in [
            TEST_PC,
            BALANCED_4K,
            PERF_4K,
            NATIVE_1080,
            NATIVE_1440,
            NATIVE_4K,
            ((960, 540), (1920, 1080)),   // 50% scale where r/2 == o/4!
            ((1280, 720), (1920, 1080)),  // 66.7% scale
            ((1706, 960), (2560, 1440)),
            ((2560, 1440), (3840, 2160)),
            ((3440, 1440), (3440, 1440)),
        ] {
            let table = ResolvedTable::build(render, output);
            for (w, h) in [
                (render.0 / 2, render.1 / 2),
                (render.0.div_ceil(2), render.1.div_ceil(2)),
                ((render.0 / 2).next_multiple_of(16), (render.1 / 2).next_multiple_of(16)),
            ] {
                for layout in [AfterLayout::Uav, AfterLayout::Srv] {
                    let rad = tex2d(F_R11G11B10_FLOAT, w, h, 1, layout);
                    assert!(
                        hard_must_zero(&rad, render, output),
                        "radiance {w}x{h} {layout:?} must be hard_must_zero at {render:?}->{output:?}"
                    );
                    assert_eq!(table.decide(DiscardZeroMode::SkipUav, &rad).0, Act::Zero);
                    assert_eq!(table.decide(DiscardZeroMode::SkipAggressive, &rad).0, Act::Zero);
                    assert_eq!(table.decide(DiscardZeroMode::PoisonSkippedUav, &rad).0, Act::Zero);
                    assert_eq!(table.decide(DiscardZeroMode::PoisonAll, &rad).0, Act::Poison);
                }
            }
        }
    }

    #[test]
    fn half_res_rgba16f_4mip_skin_pyramid_is_always_must_zero() {
        for (render, output) in [
            TEST_PC,
            BALANCED_4K,
            ((2256, 1264), (3840, 2160)),
            PERF_4K,
            NATIVE_1080,
            NATIVE_1440,
            NATIVE_4K,
            ((1280, 720), (3840, 2160)),
            ((3440, 1440), (3440, 1440)),
            ((2288, 960), (3440, 1440)),
            ((5120, 1440), (5120, 1440)),
        ] {
            let table = ResolvedTable::build(render, output);
            for (w, h) in [
                (render.0 / 2, render.1 / 2),
                (render.0.div_ceil(2), render.1.div_ceil(2)),
                ((render.0 / 2).next_multiple_of(16), (render.1 / 2).next_multiple_of(16)),
                (render.0.div_ceil(2).next_multiple_of(16), render.1.div_ceil(2).next_multiple_of(16)),
            ] {
                for layout in [AfterLayout::Uav, AfterLayout::Srv] {
                    let skin = tex2d(F_R16G16B16A16_FLOAT, w, h, 4, layout);
                    assert!(
                        hard_must_zero(&skin, render, output),
                        "RGBA16F 4-mip {w}x{h} must be hard_must_zero at {render:?}->{output:?}"
                    );
                    assert_eq!(table.decide(DiscardZeroMode::SkipUav, &skin).0, Act::Zero);
                    assert_eq!(table.decide(DiscardZeroMode::SkipAggressive, &skin).0, Act::Zero);
                    assert_eq!(table.decide(DiscardZeroMode::PoisonSkippedUav, &skin).0, Act::Zero);
                    assert_eq!(table.decide(DiscardZeroMode::PoisonAll, &skin).0, Act::Poison);
                }
            }
        }
    }

    #[test]
    fn quarter_res_r11g11b10f_1mip_lens_flare_is_always_must_zero_while_full_res_skips() {
        for (render, output) in [
            TEST_PC,
            BALANCED_4K,
            PERF_4K,
            NATIVE_1080,
            NATIVE_1440,
            NATIVE_4K,
            ((640, 360), (1920, 1080)),  // 33% Ultra Performance
            ((1280, 720), (3840, 2160)), // 33% 4K Ultra Performance
            ((3440, 1440), (3440, 1440)),
        ] {
            let table = ResolvedTable::build(render, output);
            for base in [output, render] {
                for (w, h) in [
                    (base.0 / 4, base.1 / 4),
                    (base.0.div_ceil(4), base.1.div_ceil(4)),
                    ((base.0 / 4).next_multiple_of(16), (base.1 / 4).next_multiple_of(16)),
                ] {
                    for layout in [AfterLayout::Uav, AfterLayout::Srv] {
                        let flare = tex2d(F_R11G11B10_FLOAT, w, h, 1, layout);
                        assert!(
                            hard_must_zero(&flare, render, output),
                            "quarter R11G11B10F {w}x{h} must be hard_must_zero at {render:?}->{output:?}"
                        );
                        assert_eq!(table.decide(DiscardZeroMode::SkipUav, &flare).0, Act::Zero);
                        assert_eq!(table.decide(DiscardZeroMode::SkipAggressive, &flare).0, Act::Zero);
                        assert_eq!(table.decide(DiscardZeroMode::PoisonSkippedUav, &flare).0, Act::Zero);
                    }
                }
            }
            // Full render-resolution R11G11B10F 1-mip UAV must STILL skip cleanly.
            let full = tex2d(F_R11G11B10_FLOAT, render.0, render.1, 1, AfterLayout::Uav);
            assert!(
                !hard_must_zero(&full, render, output),
                "full-res R11G11B10F must stay skippable at {render:?}->{output:?}"
            );
            assert_eq!(table.decide(DiscardZeroMode::SkipUav, &full).0, Act::Skip);
        }
    }

    #[test]
    fn audited_unprovable_and_hard_protected_classes_always_keep_their_clear() {
        let table = ResolvedTable::build(TEST_PC.0, TEST_PC.1);
        let must_zero = [
            // Typeless material-compositing sRGB+UAV albedo (15-17 Dec purple/rainbow bug)
            tex2d(27, 2048, 2048, 12, AfterLayout::Uav),
            tex2d(27, 1120, 624, 1, AfterLayout::Uav),
            tex2d(27, 2048, 2048, 1, AfterLayout::Srv),
            // Multi-mip RGBA8/SRGB compositing textures & multi-mip HDR pyramids
            tex2d(28, 2048, 2048, 12, AfterLayout::Uav),
            tex2d(29, 2048, 2048, 12, AfterLayout::Uav),
            tex2d(F_R16G16B16A16_FLOAT, 560, 312, 4, AfterLayout::Uav),
            tex2d(F_R11G11B10_FLOAT, 1120, 624, 6, AfterLayout::Uav),
            tex2d(F_R11G11B10_FLOAT, 560, 312, 5, AfterLayout::Uav),
            tex2d(F_R11G11B10_FLOAT, 480, 270, 8, AfterLayout::Uav),
            tex2d(F_R32_FLOAT, 560, 312, 2, AfterLayout::Uav),
            tex2d(F_R16_UNORM, 1024, 4096, 3, AfterLayout::Uav),
            tex2d(F_R8G8_SNORM, 256, 256, 8, AfterLayout::Uav),
            // Quarter-output lens-flare & output-relative R11G11B10F
            tex2d(F_R11G11B10_FLOAT, 480, 270, 1, AfterLayout::Uav),
            // R32_UINT (castable to R9G9B9E5 packed radiance) and R8G8_UNORM (partial mask)
            tex2d(F_R32_UINT, 1120, 624, 1, AfterLayout::Uav),
            tex2d(F_R32_UINT, 560, 312, 1, AfterLayout::Uav),
            tex2d(F_R8G8_UNORM, 1120, 624, 1, AfterLayout::Uav),
            tex2d(F_R8G8_UNORM, 560, 312, 1, AfterLayout::Uav),
            // 3D volumes/froxels and 6-face cubemaps
            TexClass { format: F_R11G11B10_FLOAT, width: 70, height: 39, depth: 68, mips: 1, layers: 1, layout: AfterLayout::Uav },
            TexClass { format: F_R10G10B10A2_UNORM, width: 128, height: 128, depth: 1, mips: 1, layers: 6, layout: AfterLayout::Uav },
            // All SRV and non-UAV layouts (read-only / cannot prove write-before-read)
            tex2d(F_R16G16_UNORM, 1920, 1080, 1, AfterLayout::Srv),
            tex2d(F_R8_UNORM, 1120, 624, 1, AfterLayout::Srv),
            tex2d(F_R32_FLOAT, 560, 312, 1, AfterLayout::Srv),
            tex2d(F_R11G11B10_FLOAT, 1120, 624, 1, AfterLayout::Other(0)),
            tex2d(F_R11G11B10_FLOAT, 1120, 624, 1, AfterLayout::Other(1)),
            // Other typeless formats
            tex2d(9, 1120, 624, 1, AfterLayout::Uav),
            tex2d(39, 1120, 624, 1, AfterLayout::Uav),
        ];
        for c in must_zero {
            assert!(hard_must_zero(&c, TEST_PC.0, TEST_PC.1), "must be hard-protected: {c:?}");
            assert_eq!(table.decide(DiscardZeroMode::SkipUav, &c).0, Act::Zero, "{c:?}");
            assert_eq!(table.decide(DiscardZeroMode::SkipAggressive, &c).0, Act::Zero, "{c:?}");
            assert_eq!(table.decide(DiscardZeroMode::PoisonSkippedUav, &c).0, Act::Zero, "{c:?}");
        }

        // Removed fixed-size atlases, output-relative post buffers, quarter/tile targets,
        // and conditional passes are unlisted and stay zeroed.
        let unlisted_zero = [
            tex2d(F_R8_UINT, 4096, 2832, 1, AfterLayout::Uav),
            tex2d(F_R8_UINT, 4096, 4608, 1, AfterLayout::Uav),
            tex2d(F_R32G32B32A32_FLOAT, 512, 512, 1, AfterLayout::Uav),
            tex2d(F_R32G32_UINT, 1120, 624, 1, AfterLayout::Uav),
            tex2d(F_R16_FLOAT, 560, 312, 1, AfterLayout::Uav),
            tex2d(F_R11G11B10_FLOAT, 960, 540, 1, AfterLayout::Uav), // O2
            tex2d(F_R11G11B10_FLOAT, 240, 135, 1, AfterLayout::Uav), // O8
            tex2d(F_R11G11B10_FLOAT, 120, 68, 1, AfterLayout::Uav),  // O16
            tex2d(F_R16G16_FLOAT, 140, 78, 1, AfterLayout::Uav),     // R8 tile
        ];
        for c in unlisted_zero {
            assert_eq!(table.decide(DiscardZeroMode::SkipUav, &c).0, Act::Zero, "unlisted {c:?}");
            assert_eq!(table.decide(DiscardZeroMode::SkipAggressive, &c).0, Act::Zero, "unlisted agg {c:?}");
        }
    }

    #[test]
    fn test_pc_1120x624_uav_classes_skip_and_poison_cleanly() {
        let table = ResolvedTable::build(TEST_PC.0, TEST_PC.1);
        let skipped_uav = [
            tex2d(F_R16G16B16A16_FLOAT, 1120, 624, 1, AfterLayout::Uav),
            tex2d(F_R11G11B10_FLOAT, 1120, 624, 1, AfterLayout::Uav),
            tex2d(F_R32_FLOAT, 1120, 624, 1, AfterLayout::Uav),
            tex2d(F_R8G8B8A8_UNORM, 1120, 624, 1, AfterLayout::Uav),
            tex2d(F_R10G10B10A2_UNORM, 1120, 624, 1, AfterLayout::Uav),
            tex2d(F_R8_UNORM, 1120, 624, 1, AfterLayout::Uav),
            tex2d(F_B5G5R5A1_UNORM, 1120, 624, 1, AfterLayout::Uav),
            tex2d(F_R8_UINT, 1120, 624, 1, AfterLayout::Uav),
            tex2d(F_R16_UINT, 1120, 624, 1, AfterLayout::Uav),
            tex2d(F_R32_FLOAT, 560, 312, 1, AfterLayout::Uav),
            tex2d(F_R16G16_FLOAT, 560, 312, 1, AfterLayout::Uav),
            tex2d(F_R16_UINT, 560, 312, 1, AfterLayout::Uav),
        ];
        for c in skipped_uav {
            assert_eq!(table.decide(DiscardZeroMode::SkipUav, &c).0, Act::Skip, "skip {c:?}");
            assert_eq!(table.decide(DiscardZeroMode::PoisonSkippedUav, &c).0, Act::Poison, "poison {c:?}");
            assert_eq!(table.decide(DiscardZeroMode::Tally, &c).0, Act::Zero, "tally {c:?}");
            assert_eq!(table.decide(DiscardZeroMode::Off, &c).0, Act::Zero, "off {c:?}");
        }
        // Unlisted classes always stay zeroed under SkipUav and SkipAggressive.
        let unlisted = tex2d(F_R16G16B16A16_FLOAT, 777, 555, 1, AfterLayout::Uav);
        assert_eq!(table.decide(DiscardZeroMode::SkipUav, &unlisted).0, Act::Zero);
        assert_eq!(table.decide(DiscardZeroMode::SkipAggressive, &unlisted).0, Act::Zero);
        assert_eq!(table.decide(DiscardZeroMode::PoisonSkippedUav, &unlisted).0, Act::Zero);
        assert_eq!(table.decide(DiscardZeroMode::PoisonUnlisted, &unlisted).0, Act::Poison);
    }

    #[test]
    fn native_resolution_without_upscaler_classifies_and_resets_cleanly() {
        let tracker = SizeTracker::new();
        assert_eq!(tracker.current_packed(), 0);

        // 0. Stock upscaler-off (2/3 TAA2, allow_native_fallback = false) MUST NOT
        //    masquerade as native (output, output), which would skip O1/O2 post targets.
        tracker.note_output_size(1920, 1080, false, 1);
        assert_eq!(tracker.current_packed(), 0);

        // 1. Verified 1:1 native scene (XIAOHU_NATIVE_SCENE=1 or native ultrawide):
        //    allow_native_fallback = true resolves (output, output) as "native".
        tracker.note_output_size(1920, 1080, true, 1);
        assert_eq!(tracker.source_label(), "native");
        let (r, o) = unpack_sizes(tracker.current_packed());
        assert_eq!((r, o), NATIVE_1080);
        assert!(!tracker.in_grace(1), "initial startup size does not stall first frame");

        // Resolved table at native 1080p skips safe full/half-res UAVs while protecting
        // half-res radiance, half-res 4-mip RGBA16F, and quarter-res lens-flare.
        let native_table = ResolvedTable::build(r, o);
        assert_eq!(
            native_table.decide(DiscardZeroMode::SkipUav, &tex2d(F_R16G16B16A16_FLOAT, 1920, 1080, 1, AfterLayout::Uav)).0,
            Act::Skip
        );
        assert_eq!(
            native_table.decide(DiscardZeroMode::SkipUav, &tex2d(F_R11G11B10_FLOAT, 1920, 1080, 1, AfterLayout::Uav)).0,
            Act::Skip
        );
        assert_eq!(
            native_table.decide(DiscardZeroMode::SkipUav, &tex2d(F_R32_FLOAT, 960, 540, 1, AfterLayout::Uav)).0,
            Act::Skip
        );
        assert_eq!(
            native_table.decide(DiscardZeroMode::SkipUav, &tex2d(F_R11G11B10_FLOAT, 960, 540, 1, AfterLayout::Uav)).0,
            Act::Zero,
            "native half-res radiance must stay zeroed"
        );
        assert_eq!(
            native_table.decide(DiscardZeroMode::SkipUav, &tex2d(F_R16G16B16A16_FLOAT, 960, 540, 4, AfterLayout::Uav)).0,
            Act::Zero,
            "native half-res 4-mip RGBA16F must stay zeroed"
        );
        assert_eq!(
            native_table.decide(DiscardZeroMode::SkipUav, &tex2d(F_R11G11B10_FLOAT, 480, 270, 1, AfterLayout::Uav)).0,
            Act::Zero,
            "native quarter-res lens-flare must stay zeroed"
        );

        // 2. Upscaler later activates: publish_sizes overrides native fallback and arms
        //    grace covering frame 50 plus 2 full subsequent frames (51, 52).
        tracker.publish_sizes((1120, 624), (1920, 1080), 50);
        assert_eq!(tracker.source_label(), "upscaler");
        assert_eq!(unpack_sizes(tracker.current_packed()), TEST_PC);
        assert!(tracker.in_grace(50));
        assert!(tracker.in_grace(51));
        assert!(tracker.in_grace(52));
        assert!(!tracker.in_grace(53));

        // 3. Steady-state note_output_size at same output preserves the upscaler render size.
        tracker.note_output_size(1920, 1080, false, 60);
        assert_eq!(tracker.source_label(), "upscaler");
        assert_eq!(unpack_sizes(tracker.current_packed()), TEST_PC);

        // 4. Live switch from upscaler -> reset (on_frame_reset): clears stale render size,
        //    zeroes the transition frame plus 2 full subsequent frames; with allow_native_fallback
        //    false (upscaler still active or 2/3 TAA2), present keeps packed_sizes == 0.
        tracker.on_frame_reset(100);
        assert_eq!(tracker.current_packed(), 0);
        assert!(tracker.in_grace(100));
        assert!(tracker.in_grace(101));
        assert!(tracker.in_grace(102));
        assert!(!tracker.in_grace(103));
        tracker.note_output_size(1920, 1080, false, 101);
        assert_eq!(tracker.current_packed(), 0, "must not fall back to native when unverified");
        tracker.note_output_size(1920, 1080, true, 101);
        assert_eq!(tracker.source_label(), "native");
        assert_eq!(unpack_sizes(tracker.current_packed()), NATIVE_1080);
        assert!(tracker.in_grace(101), "still zeroed during post-reset grace frame");
        assert!(tracker.in_grace(102), "second full post-reset frame still zeroed");
        assert!(!tracker.in_grace(103), "resumes skipping after grace window");

        // 5. Output growth clears stale upscaler explicit_render instead of pairing old
        //    1120x624 render with new 2560x1440 output.
        tracker.publish_sizes((1120, 624), (1920, 1080), 150);
        tracker.note_output_size(2560, 1440, false, 160);
        assert_eq!(tracker.current_packed(), 0, "output growth clears stale render size");
        assert!(tracker.in_grace(160));
        assert!(tracker.in_grace(162));
        assert!(!tracker.in_grace(163));

        // 6. Shrinking output below a stale upscaler render size clears it cleanly.
        tracker.publish_sizes((2258, 1270), (3840, 2160), 200);
        tracker.note_output_size(1920, 1080, true, 210);
        assert_eq!(tracker.source_label(), "native");
        assert_eq!(unpack_sizes(tracker.current_packed()), NATIVE_1080);
        assert!(tracker.in_grace(210));
        assert!(tracker.in_grace(212));
        assert!(!tracker.in_grace(213));

        // 7. Frame-0 reset still arms grace.
        let t0 = SizeTracker::new();
        t0.on_frame_reset(0);
        assert!(t0.in_grace(0));
        assert!(t0.in_grace(2));
        assert!(!t0.in_grace(3));
    }

    #[test]
    fn unknown_or_invalid_sizes_resolve_empty_and_zero_everything() {
        for (render, output) in [
            ((0, 0), (0, 0)),
            ((1120, 624), (0, 0)),
            ((0, 624), (1920, 1080)),
        ] {
            let table = ResolvedTable::build(render, output);
            assert!(table.skippable.is_empty());
            let c = tex2d(F_R16G16B16A16_FLOAT, 1120, 624, 1, AfterLayout::Uav);
            assert_eq!(table.decide(DiscardZeroMode::SkipUav, &c).0, Act::Zero);
        }
        assert_eq!(effective_sizes((0, 0), (0, 0), true), ((0, 0), (0, 0), false));
        assert_eq!(effective_sizes((0, 0), (2560, 1440), false), ((0, 0), (0, 0), false));
        assert_eq!(effective_sizes((0, 0), (2560, 1440), true), ((2560, 1440), (2560, 1440), false));
        assert_eq!(effective_sizes((1706, 960), (2560, 1440), false), ((1706, 960), (2560, 1440), true));
        assert_eq!(effective_sizes((2560, 1440), (1920, 1080), false), ((0, 0), (0, 0), false));
        assert_eq!(effective_sizes((2560, 1440), (1920, 1080), true), ((1920, 1080), (1920, 1080), false));
        assert_eq!(pack_sizes((2560, 1440), (1920, 1080)), 0, "render > output rejected");
        assert_eq!(pack_sizes((1120, 624), (1920, 1080)), pack_sizes(TEST_PC.0, TEST_PC.1));
        assert_eq!(unpack_sizes(pack_sizes(TEST_PC.0, TEST_PC.1)), TEST_PC);
    }

    #[test]
    fn layout_normalization_handles_direct_and_compute_variants() {
        assert_eq!(AfterLayout::from_d3d12(3), AfterLayout::Uav);
        assert_eq!(AfterLayout::from_d3d12(20), AfterLayout::Uav);
        assert_eq!(AfterLayout::from_d3d12(26), AfterLayout::Uav);
        assert_eq!(AfterLayout::from_d3d12(6), AfterLayout::Srv);
        assert_eq!(AfterLayout::from_d3d12(21), AfterLayout::Srv);
        assert_eq!(AfterLayout::from_d3d12(27), AfterLayout::Srv);
        assert_eq!(AfterLayout::from_d3d12(0), AfterLayout::Other(0));
        assert_eq!(AfterLayout::from_d3d12(1), AfterLayout::Other(1));
        assert_eq!(AfterLayout::from_d3d12(7), AfterLayout::Other(7));
    }

    #[test]
    fn subresource_bytes_accounts_for_mips_slices_and_3d_depth() {
        let c = tex2d(F_R11G11B10_FLOAT, 1120, 624, 1, AfterLayout::Uav);
        assert_eq!(subresource_bytes(&c, [u32::MAX, 0, 0, 0, 0, 0]), 1120 * 624 * 4);
        let cube = TexClass { format: F_R32_UINT, width: 128, height: 128, depth: 1, mips: 1, layers: 6, layout: AfterLayout::Uav };
        assert_eq!(subresource_bytes(&cube, [u32::MAX, 0, 0, 0, 0, 0]), 128 * 128 * 4 * 6);
        let vol = TexClass { format: F_R11G11B10_FLOAT, width: 70, height: 39, depth: 68, mips: 1, layers: 1, layout: AfterLayout::Uav };
        assert_eq!(subresource_bytes(&vol, [u32::MAX, 0, 0, 0, 0, 0]), 70 * 39 * 68 * 4);
    }

    #[test]
    fn builtin_rules_satisfy_strict_single_mip_2d_uav_and_hard_must_zero_invariants() {
        for rule in VERIFIED_UAV_RULES.iter().chain(EXTRA_SRV_RULES.iter()) {
            assert!(!is_typeless(rule.format), "typeless format {} in built-in rule", rule.format);
            assert_eq!(rule.layout, AfterLayout::Uav, "non-UAV rule forbidden: {rule:?}");
            assert_eq!(rule.depth, 1, "3D rule forbidden: {rule:?}");
            assert_eq!(rule.mips, 1, "multi-mip rule forbidden: {rule:?}");
            assert_eq!(rule.layers, 1, "array/cubemap rule forbidden: {rule:?}");
            assert!(
                !matches!(rule.format, F_R32_UINT | F_R8G8_UNORM),
                "R32_UINT / R8G8_UNORM rule forbidden: {rule:?}"
            );
        }
        // Every resolved entry in ResolvedTable must also satisfy !hard_must_zero.
        for (render, output) in [TEST_PC, BALANCED_4K, PERF_4K, NATIVE_1080, NATIVE_1440, NATIVE_4K] {
            let table = ResolvedTable::build(render, output);
            assert!(!table.skippable.is_empty());
            for class in table.skippable.keys() {
                assert!(
                    !hard_must_zero(class, render, output),
                    "resolved class violates hard_must_zero: {class:?}"
                );
            }
        }
    }

    #[test]
    fn poison_color_is_finite_and_in_range_for_fp16_and_r11g11b10() {
        for ch in POISON_COLOR {
            assert!(ch.is_finite() && ch >= 0.0 && ch <= 65024.0);
        }
        assert!(POISON_COLOR[0] > 1.0 && POISON_COLOR[2] > 1.0 && POISON_COLOR[1] == 0.0);
        assert!(POISON_COLOR[3] > 0.0 && POISON_COLOR[3] < 1.0);
        // R16_UINT / R8_UINT poison sets all low bits (0xFFFF / 0xFF).
        assert_eq!(poison_color_for(F_R16_UINT)[0] as u16, 0xFFFF);
        assert_eq!((poison_color_for(F_R8_UINT)[0].min(255.0)) as u8, 0xFF);
        // R16G16_FLOAT poisons both R and G channels (no zero .g blind spot).
        let rg = poison_color_for(F_R16G16_FLOAT);
        assert!(rg[0] > 1.0 && rg[0] <= 65024.0 && rg[1] > 1.0 && rg[1] <= 65024.0);
        // Copy word has no zero bytes and stays finite as FP32.
        assert!(POISON_COPY_WORD.to_le_bytes().iter().all(|&b| b != 0));
        let as_f32 = f32::from_bits(POISON_COPY_WORD);
        assert!(as_f32.is_finite() && as_f32 > 1.0);
    }
}
