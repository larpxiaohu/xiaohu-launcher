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
//! - `1` / `on` / `skip` / `uav`: skip zero-fill for verified `UNORDERED_ACCESS`
//!   transient render-graph classes proven overwritten-before-read. All
//!   `SHADER_RESOURCE` / read-only discards, unlisted classes, typeless
//!   formats, multi-mip compositing textures, and half-resolution
//!   `R11G11B10_FLOAT` reflection radiance stay zeroed.
//! - `aggressive`: additionally skip verified `SHADER_RESOURCE` classes (still
//!   enforcing every hard safety exclusion).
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

/// Loud, finite HDR magenta colour used by `ClearRenderTargetView` in poison
/// modes. Clamps to `(1.0, 0.0, 1.0, 1.0)` in UNORM formats, stays finite and
/// unmistakable in FP16 (`max 65504`) and R11G11B10F (`max 65024`), and
/// converts to non-zero finite integers in UINT/SINT formats without triggering
/// NaN guards.
pub(crate) const POISON_COLOR: [f32; 4] = [4096.0, 0.0, 4096.0, 1.0];

/// 32-bit repeating word written into the lazily allocated poison copy buffer
/// for non-RT `Taken::Copied` textures in poison mode (`0x4400_4400`: finite
/// `513.0625` as FP32, `(4.0, 4.0)` as FP16, non-zero in UNORM8/16 & UINT).
pub(crate) const POISON_COPY_WORD: u32 = 0x4400_4400;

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
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum AfterLayout {
    /// `LAYOUT_UNORDERED_ACCESS` (`0x3`) or `LAYOUT_DIRECT_UNORDERED_ACCESS` (`0x14`).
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
            3 | 20 => Self::Uav,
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

/// Rounding rule when dividing render or output dimensions.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Rounding {
    /// Accept both `floor(base / k)` and `ceil(base / k)`.
    Either,
    Floor,
    Ceil,
}

/// Extent rule for one axis (`width` or `height`) in the built-in skip table.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ExtentRule {
    RenderDiv(u32, Rounding),
    OutputDiv(u32, Rounding),
    Fixed(u32),
}

impl ExtentRule {
    fn resolve(self, render: u32, output: u32) -> [Option<u32>; 2] {
        let div = |base: u32, k: u32, rounding: Rounding| -> [Option<u32>; 2] {
            if base == 0 || k == 0 {
                return [None, None];
            }
            let fl = base / k;
            let ce = base.div_ceil(k);
            let nz = |v: u32| (v > 0).then_some(v);
            match rounding {
                Rounding::Either if fl != ce => [nz(fl), nz(ce)],
                Rounding::Either | Rounding::Floor => [nz(fl), None],
                Rounding::Ceil => [nz(ce), None],
            }
        };
        match self {
            Self::RenderDiv(k, r) => div(render, k, r),
            Self::OutputDiv(k, r) => div(output, k, r),
            Self::Fixed(n) => [(n > 0).then_some(n), None],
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

/// Convenience constructors for readable `const` rules.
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

const fn srv(
    format: u32,
    width: ExtentRule,
    height: ExtentRule,
    depth: u32,
    mips: u32,
    layers: u32,
) -> ClassRule {
    ClassRule { format, width, height, depth, mips, layers, layout: AfterLayout::Srv }
}

const R1: ExtentRule = ExtentRule::RenderDiv(1, Rounding::Either);
const R2: ExtentRule = ExtentRule::RenderDiv(2, Rounding::Either);
const R4_FL: ExtentRule = ExtentRule::RenderDiv(4, Rounding::Floor);
const R4_CE: ExtentRule = ExtentRule::RenderDiv(4, Rounding::Ceil);
const R8_CE: ExtentRule = ExtentRule::RenderDiv(8, Rounding::Ceil);
const R16_FL: ExtentRule = ExtentRule::RenderDiv(16, Rounding::Floor);
const R16_CE: ExtentRule = ExtentRule::RenderDiv(16, Rounding::Ceil);
const R32_FL: ExtentRule = ExtentRule::RenderDiv(32, Rounding::Floor);
const R32_CE: ExtentRule = ExtentRule::RenderDiv(32, Rounding::Ceil);
const R64_CE: ExtentRule = ExtentRule::RenderDiv(64, Rounding::Ceil);
const O1: ExtentRule = ExtentRule::OutputDiv(1, Rounding::Either);
const O2: ExtentRule = ExtentRule::OutputDiv(2, Rounding::Either);
const O4: ExtentRule = ExtentRule::OutputDiv(4, Rounding::Either);
const O8: ExtentRule = ExtentRule::OutputDiv(8, Rounding::Either);
const O16: ExtentRule = ExtentRule::OutputDiv(16, Rounding::Either);
const fn fx(n: u32) -> ExtentRule {
    ExtentRule::Fixed(n)
}

// DXGI format constants used by transient render-graph targets.
const F_R32G32B32A32_FLOAT: u32 = 2;
const F_R16G16B16A16_FLOAT: u32 = 10;
const F_R16G16B16A16_SNORM: u32 = 13;
const F_R32G32_FLOAT: u32 = 16;
const F_R32G32_UINT: u32 = 17;
const F_R10G10B10A2_UNORM: u32 = 24;
const F_R11G11B10_FLOAT: u32 = 26;
const F_R8G8B8A8_UNORM: u32 = 28;
const F_R16G16_FLOAT: u32 = 34;
const F_R16G16_UNORM: u32 = 35;
const F_R32_FLOAT: u32 = 41;
const F_R32_UINT: u32 = 42;
const F_R8G8_UNORM: u32 = 49;
const F_R8G8_SNORM: u32 = 51;
const F_R16_FLOAT: u32 = 54;
const F_R16_UNORM: u32 = 56;
const F_R16_UINT: u32 = 57;
const F_R8_UNORM: u32 = 61;
const F_R8_UINT: u32 = 62;
const F_B5G5R5A1_UNORM: u32 = 86;
const F_B4G4R4A4_UNORM: u32 = 115;

/// Verified `UNORDERED_ACCESS` transient render-graph classes proven
/// overwritten-before-read across scene lighting, reflections, GI, shadow/tile
/// classification, and post-processing.
///
/// Explicitly EXCLUDES:
/// - `R11G11B10_FLOAT` at `r/2 x r/2` (`mips=1, layers=1`): half-resolution
///   reflection radiance reads unwritten texels (also blocked by `hard_must_zero`).
/// - All typeless formats (including `R8G8B8A8_TYPELESS` material-compositing
///   albedo targets) and all multi-mip `RGBA8`/square compositing textures
///   (also blocked by `hard_must_zero`).
const VERIFIED_UAV_RULES: &[ClassRule] = &[
    // --- Full render-resolution (r x r) UAV targets ---
    uav(F_R16G16B16A16_FLOAT, R1, R1, 1, 1, 1),
    uav(F_R11G11B10_FLOAT, R1, R1, 1, 1, 1),
    uav(F_R11G11B10_FLOAT, R1, R1, 1, 6, 1),
    uav(F_R32_FLOAT, R1, R1, 1, 1, 1),
    uav(F_R32_UINT, R1, R1, 1, 1, 1),
    uav(F_R8G8B8A8_UNORM, R1, R1, 1, 1, 1),
    uav(F_R10G10B10A2_UNORM, R1, R1, 1, 1, 1),
    uav(F_R8_UNORM, R1, R1, 1, 1, 1),
    uav(F_R8G8_UNORM, R1, R1, 1, 1, 1),
    uav(F_B5G5R5A1_UNORM, R1, R1, 1, 1, 1),
    uav(F_R32G32_UINT, R1, R1, 1, 1, 1),
    uav(F_R8_UINT, R1, R1, 1, 1, 1),
    uav(F_R16_UINT, R1, R1, 1, 1, 1),
    // --- Half render-resolution (r/2 x r/2) UAV targets (NO R11G11B10F mips=1!) ---
    uav(F_R32_UINT, R2, R2, 1, 1, 1),
    uav(F_R32_FLOAT, R2, R2, 1, 1, 1),
    uav(F_R32_FLOAT, R2, R2, 1, 2, 1),
    uav(F_R16G16_FLOAT, R2, R2, 1, 1, 1),
    uav(F_R16G16B16A16_FLOAT, R2, R2, 1, 4, 1),
    uav(F_R16_UINT, R2, R2, 1, 1, 1),
    uav(F_R11G11B10_FLOAT, R2, R2, 1, 5, 1),
    uav(F_R16_FLOAT, R2, R2, 1, 1, 1),
    uav(F_R8G8_UNORM, R2, R2, 1, 1, 1),
    // --- Quarter / tile / froxel render-relative UAV targets ---
    uav(F_R32_UINT, R4_FL, R1, 1, 1, 1),
    uav(F_R32_UINT, R4_CE, R4_CE, 1, 1, 1),
    uav(F_R32_UINT, R8_CE, R8_CE, 13, 1, 1),
    uav(F_R32_UINT, R8_CE, R8_CE, 1, 1, 1),
    uav(F_R16G16_FLOAT, R8_CE, R8_CE, 1, 1, 1),
    uav(F_R16_UINT, R8_CE, R8_CE, 1, 1, 1),
    uav(F_R11G11B10_FLOAT, R16_CE, R16_CE, 68, 1, 1),
    uav(F_R10G10B10A2_UNORM, R16_CE, R16_CE, 68, 1, 1),
    uav(F_R32_UINT, R16_CE, R16_CE, 68, 1, 1),
    uav(F_R32_UINT, R32_CE, R32_CE, 192, 1, 1),
    uav(F_R16_FLOAT, R32_FL, R32_FL, 64, 1, 1),
    uav(F_R8_UNORM, R32_FL, R32_FL, 64, 1, 1),
    uav(F_R32_UINT, R16_CE, R16_CE, 1, 1, 1),
    uav(F_R32_UINT, R32_CE, R32_CE, 1, 1, 1),
    uav(F_R16_FLOAT, R16_CE, R16_CE, 1, 5, 1),
    uav(F_R11G11B10_FLOAT, R16_CE, R16_CE, 1, 1, 1),
    uav(F_R16G16_FLOAT, R16_FL, R16_FL, 1, 1, 1),
    uav(F_R8_UINT, R16_CE, R16_CE, 1, 1, 1),
    uav(F_R32G32_FLOAT, R32_CE, R32_CE, 1, 1, 1),
    uav(F_R16_FLOAT, R32_FL, R32_FL, 1, 1, 1),
    uav(F_R32_UINT, R64_CE, R64_CE, 1, 1, 1),
    uav(F_R8_UINT, R32_CE, R32_CE, 1, 1, 1),
    uav(F_R16_UINT, R64_CE, R64_CE, 1, 1, 1),
    uav(F_R8_UNORM, R16_CE, R16_CE, 1, 1, 1),
    // --- Output-relative UAV targets (hard_must_zero blocks any r/2 radiance overlap) ---
    uav(F_R11G11B10_FLOAT, O2, O2, 1, 1, 1),
    uav(F_R11G11B10_FLOAT, O4, O4, 1, 1, 1),
    uav(F_R11G11B10_FLOAT, O4, O4, 1, 8, 1),
    uav(F_R11G11B10_FLOAT, O8, O8, 1, 1, 1),
    uav(F_R11G11B10_FLOAT, O16, O16, 1, 1, 1),
    // --- Fixed-size UAV targets (shadow/tile/GI/sky/LUT/cubemaps) ---
    uav(F_R8_UINT, fx(4096), fx(2832), 1, 1, 1),
    uav(F_R8_UINT, fx(4096), fx(4608), 1, 1, 1),
    uav(F_R32_UINT, fx(2048), fx(2048), 1, 1, 1),
    uav(F_R32G32B32A32_FLOAT, fx(512), fx(512), 1, 1, 1),
    uav(F_R16_UNORM, fx(1024), fx(4096), 1, 3, 1),
    uav(F_R16G16B16A16_FLOAT, fx(256), fx(256), 1, 1, 1),
    uav(F_R32_UINT, fx(2048), fx(360), 1, 1, 1),
    uav(F_R32_UINT, fx(2048), fx(256), 1, 1, 1),
    uav(F_R8G8_UNORM, fx(2048), fx(2048), 1, 1, 1),
    uav(F_R16G16B16A16_FLOAT, fx(33), fx(33), 33, 1, 1),
    uav(F_R16G16_FLOAT, fx(66), fx(66), 66, 1, 1),
    uav(F_R16G16_FLOAT, fx(256), fx(256), 1, 1, 1),
    uav(F_R32G32_FLOAT, fx(512), fx(512), 1, 1, 1),
    uav(F_R32G32B32A32_FLOAT, fx(256), fx(256), 1, 1, 1),
    uav(F_R16_UNORM, fx(512), fx(2048), 1, 3, 1),
    uav(F_R16_UNORM, fx(768), fx(3072), 1, 3, 1),
    uav(F_R16G16B16A16_SNORM, fx(256), fx(256), 1, 8, 1),
    uav(F_R16G16B16A16_FLOAT, fx(384), fx(384), 1, 1, 1),
    uav(F_R16G16_UNORM, fx(256), fx(1024), 1, 8, 1),
    uav(F_R32_FLOAT, fx(512), fx(512), 1, 1, 1),
    uav(F_R8G8_UNORM, fx(1024), fx(1024), 1, 6, 1),
    uav(F_R16G16_UNORM, fx(128), fx(512), 1, 8, 1),
    uav(F_R32_UINT, fx(128), fx(128), 1, 1, 6),
    uav(F_R10G10B10A2_UNORM, fx(128), fx(128), 1, 1, 6),
    uav(F_R16_FLOAT, fx(256), fx(256), 1, 1, 1),
    uav(F_R8G8_SNORM, fx(256), fx(256), 1, 8, 1),
    uav(F_R32G32_UINT, fx(330), fx(330), 1, 1, 1),
    uav(F_R11G11B10_FLOAT, fx(32), fx(16), 64, 1, 1),
    uav(F_R8G8B8A8_UNORM, fx(32), fx(16), 64, 1, 1),
    uav(F_R16_FLOAT, fx(32), fx(16), 64, 1, 1),
    uav(F_R32_UINT, fx(64), fx(64), 1, 1, 6),
    uav(F_R10G10B10A2_UNORM, fx(64), fx(64), 1, 1, 6),
    uav(F_R16G16B16A16_FLOAT, fx(64), fx(64), 64, 1, 1),
    uav(F_R8G8B8A8_UNORM, fx(256), fx(256), 1, 1, 1),
    uav(F_R8G8B8A8_UNORM, fx(256), fx(256), 16, 1, 1),
    uav(F_R8_UNORM, fx(256), fx(256), 1, 1, 1),
    uav(F_R32_UINT, fx(11520), fx(135), 1, 1, 1),
    uav(F_R8_UINT, fx(11520), fx(135), 1, 1, 1),
    uav(F_R16_UINT, fx(11520), fx(135), 1, 1, 1),
];

/// Optional `SHADER_RESOURCE` (`LAYOUT_SHADER_RESOURCE`) skip candidates,
/// enabled ONLY under `XIAOHU_DISCARD_ZERO=aggressive` (and tested with
/// `XIAOHU_DISCARD_ZERO=poison:aggressive`). Kept out of `=1` / `=skip` so
/// optional SRV read-before-write passes (such as Series S focus view) always
/// stay zeroed under the standard opt-in mode.
const EXTRA_SRV_RULES: &[ClassRule] = &[
    srv(F_R16G16_UNORM, O1, O1, 1, 1, 1),
    srv(F_R8G8B8A8_UNORM, fx(1320), fx(1320), 1, 1, 1),
    srv(F_R16G16B16A16_FLOAT, fx(2048), fx(2048), 1, 1, 1),
    srv(F_R16G16_FLOAT, fx(2048), fx(2048), 1, 1, 1),
    srv(F_R8_UNORM, R1, R1, 1, 1, 1),
    srv(F_R8_UINT, R1, R1, 1, 1, 1),
    srv(F_B4G4R4A4_UNORM, R1, R1, 1, 1, 1),
    srv(F_R32_FLOAT, R2, R2, 1, 1, 1),
    srv(F_R16_FLOAT, fx(1024), fx(1024), 1, 1, 1),
    srv(F_R8G8_UNORM, R1, R1, 1, 1, 1),
    srv(F_R8_UINT, fx(4096), fx(4608), 1, 1, 1),
    srv(F_R32_UINT, fx(11520), fx(135), 1, 1, 1),
];

/// Returns `true` if `format` is a `DXGI_FORMAT_*_TYPELESS` format.
#[inline]
fn is_typeless(format: u32) -> bool {
    matches!(
        format,
        1 | 5 | 9 | 15 | 19 | 23 | 27 | 33 | 39 | 44 | 48 | 53 | 60 | 70 | 73 | 76 | 79 | 82 | 90 | 92 | 94 | 97
    )
}

/// Hard safety exclusions checked BEFORE any skip-list lookup and enforced
/// during table resolution so no rule can ever override them:
/// 1. All typeless formats (including `R8G8B8A8_TYPELESS` material-compositing
///    albedo targets whose missed clears caused purple/rainbow surfaces).
/// 2. Multi-mip `RGBA8`/`BGRA8` textures and large square full-mip-chain
///    compositing textures (`width == height >= 512 && mips >= 9`).
/// 3. Half-resolution `R11G11B10_FLOAT` (`26`, `depth=1, mips=1, layers=1`)
///    reflection radiance, which reads unwritten texels (night water fringes).
/// 4. Any layout outside `Uav` / `Srv` (`COMMON`, `GENERIC_READ`, `COPY_SOURCE`).
pub(crate) fn hard_must_zero(class: &TexClass, render: (u32, u32)) -> bool {
    if is_typeless(class.format) {
        return true;
    }
    if matches!(class.layout, AfterLayout::Other(_)) {
        return true;
    }
    // Material-compositing albedo/tint mip chains must always keep their clear.
    if class.depth == 1 && class.mips > 1 && matches!(class.format, 27 | 28 | 29 | 87 | 91) {
        return true;
    }
    if class.depth == 1
        && class.width >= 512
        && class.width == class.height
        && class.mips >= 9
    {
        return true;
    }
    // Half-resolution reflection radiance: must keep zeroing at both floor and
    // ceil of render/2 regardless of render/output scale ratio.
    if class.format == F_R11G11B10_FLOAT
        && class.depth == 1
        && class.mips == 1
        && class.layers == 1
        && render.0 > 0
        && render.1 > 0
    {
        let hw_fl = render.0 / 2;
        let hw_ce = render.0.div_ceil(2);
        let hh_fl = render.1 / 2;
        let hh_ce = render.1.div_ceil(2);
        if (class.width == hw_fl || class.width == hw_ce)
            && (class.height == hh_fl || class.height == hh_ce)
        {
            return true;
        }
    }
    false
}

/// Resolved per-resolution skip table: maps each skippable `TexClass` to
/// `true` if it belongs to the standard UAV skip list, or `false` if it is an
/// aggressive-only SRV candidate.
struct ResolvedTable {
    render: (u32, u32),
    output: (u32, u32),
    /// `true` = standard UAV skip class, `false` = aggressive SRV class.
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
                for w in rule.width.resolve(render.0, output.0).into_iter().flatten() {
                    for h in rule.height.resolve(render.1, output.1).into_iter().flatten() {
                        let class = TexClass {
                            format: rule.format,
                            width: w,
                            height: h,
                            depth: rule.depth,
                            mips: rule.mips,
                            layers: rule.layers,
                            layout: rule.layout,
                        };
                        if !hard_must_zero(&class, render) {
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
        if hard_must_zero(class, self.render) {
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

static PACKED_SIZES: AtomicU64 = AtomicU64::new(0);
static LAST_RENDER: AtomicU64 = AtomicU64::new(0);
static LAST_OUTPUT: AtomicU64 = AtomicU64::new(0);
static SHARED_TABLE: Mutex<Option<(u64, Arc<ResolvedTable>)>> = Mutex::new(None);

thread_local! {
    static TLS_TABLE: RefCell<Option<(u64, Arc<ResolvedTable>)>> = const { RefCell::new(None) };
}

/// Publishes the title's current `(render, output)` resolution pair.
/// Lock-free no-op when unchanged.
pub(crate) fn publish_sizes(render: (u32, u32), output: (u32, u32)) {
    if render.0 > 0 && render.1 > 0 {
        LAST_RENDER.store((u64::from(render.0) << 32) | u64::from(render.1), Relaxed);
    }
    if output.0 > 0 && output.1 > 0 {
        LAST_OUTPUT.store((u64::from(output.0) << 32) | u64::from(output.1), Relaxed);
    }
    let packed = pack_sizes(render, output);
    if PACKED_SIZES.load(Relaxed) != packed {
        PACKED_SIZES.store(packed, Relaxed);
    }
}

/// Publishes the title's render size (e.g. from TAA2 / own upscaler), pairing
/// it with the last known output size or the swapchain output size.
pub(crate) fn note_render_size(width: u32, height: u32) {
    if width == 0 || height == 0 {
        return;
    }
    LAST_RENDER.store((u64::from(width) << 32) | u64::from(height), Relaxed);
    let out = {
        let p = LAST_OUTPUT.load(Relaxed);
        if p != 0 {
            ((p >> 32) as u32, (p & 0xffff_ffff) as u32)
        } else if let Some([ow, oh]) = crate::host::output_size() {
            (ow, oh)
        } else {
            return;
        }
    };
    let packed = pack_sizes((width, height), out);
    if packed != 0 && PACKED_SIZES.load(Relaxed) != packed {
        PACKED_SIZES.store(packed, Relaxed);
    }
}

/// Publishes a host swapchain output size update; updates the active pair if a
/// render size is already known and fits within the new output size.
pub(crate) fn note_output_size(width: u32, height: u32) {
    if width == 0 || height == 0 {
        return;
    }
    LAST_OUTPUT.store((u64::from(width) << 32) | u64::from(height), Relaxed);
    let r = LAST_RENDER.load(Relaxed);
    if r == 0 {
        return;
    }
    let render = ((r >> 32) as u32, (r & 0xffff_ffff) as u32);
    let packed = pack_sizes(render, (width, height));
    if packed != 0 && PACKED_SIZES.load(Relaxed) != packed {
        PACKED_SIZES.store(packed, Relaxed);
    }
}

fn current_table() -> Arc<ResolvedTable> {
    let key = PACKED_SIZES.load(Relaxed);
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
                    let srv_count = built.skippable.len().saturating_sub(uav_count);
                    tracing::info!(
                        mode = mode().as_str(),
                        render = format_args!("{}x{}", render.0, render.1),
                        output = format_args!("{}x{}", output.0, output.1),
                        uav_classes = uav_count,
                        srv_classes = srv_count,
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
        let ul = UNLISTED_COUNT.load(Relaxed);
        tracing::info!(
            mode = active_mode.as_str(),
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
    let (act, bucket) = table.decide(active_mode, &class);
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

    fn tex2d(format: u32, w: u32, h: u32, mips: u32, layout: AfterLayout) -> TexClass {
        TexClass { format, width: w, height: h, depth: 1, mips, layers: 1, layout }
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
            ((960, 540), (1920, 1080)),   // 50% scale where r/2 == o/4!
            ((1280, 720), (1920, 1080)),  // 66.7% scale
            ((1706, 960), (2560, 1440)),
            ((2560, 1440), (3840, 2160)),
        ] {
            let table = ResolvedTable::build(render, output);
            for (w, h) in [
                (render.0 / 2, render.1 / 2),
                (render.0.div_ceil(2), render.1.div_ceil(2)),
            ] {
                for layout in [AfterLayout::Uav, AfterLayout::Srv] {
                    let rad = tex2d(F_R11G11B10_FLOAT, w, h, 1, layout);
                    assert_eq!(
                        table.decide(DiscardZeroMode::SkipUav, &rad).0,
                        Act::Zero,
                        "radiance {w}x{h} {layout:?} at render {render:?} output {output:?}"
                    );
                    assert_eq!(
                        table.decide(DiscardZeroMode::SkipAggressive, &rad).0,
                        Act::Zero,
                        "aggressive radiance {w}x{h} {layout:?} at render {render:?} output {output:?}"
                    );
                    assert_eq!(
                        table.decide(DiscardZeroMode::PoisonSkippedUav, &rad).0,
                        Act::Zero,
                        "poison:skipped must keep required radiance zeroed"
                    );
                    assert_eq!(
                        table.decide(DiscardZeroMode::PoisonAll, &rad).0,
                        Act::Poison,
                        "poison:all must poison radiance so verification can confirm visibility"
                    );
                }
            }
        }
    }

    #[test]
    fn compositing_and_typeless_textures_always_keep_their_clear() {
        let table = ResolvedTable::build(TEST_PC.0, TEST_PC.1);
        let protected = [
            // Typeless material-compositing sRGB+UAV albedo (15-17 Dec purple/rainbow bug)
            tex2d(27, 2048, 2048, 12, AfterLayout::Uav),
            tex2d(27, 1120, 624, 1, AfterLayout::Uav),
            tex2d(27, 2048, 2048, 1, AfterLayout::Srv),
            // Multi-mip RGBA8/SRGB compositing textures
            tex2d(28, 2048, 2048, 12, AfterLayout::Uav),
            tex2d(29, 2048, 2048, 12, AfterLayout::Uav),
            tex2d(28, 1024, 1024, 10, AfterLayout::Srv),
            tex2d(28, 512, 512, 4, AfterLayout::Uav),
            // Large square full-mip-chain textures of any format
            tex2d(F_R16G16B16A16_FLOAT, 1024, 1024, 10, AfterLayout::Uav),
            tex2d(F_R8G8_SNORM, 512, 512, 9, AfterLayout::Uav),
            // Other typeless formats
            tex2d(9, 1120, 624, 1, AfterLayout::Uav),  // R16G16B16A16_TYPELESS
            tex2d(39, 1120, 624, 1, AfterLayout::Uav), // R32_TYPELESS
            // Non-UAV/SRV layouts
            tex2d(F_R11G11B10_FLOAT, 1120, 624, 1, AfterLayout::Other(0)), // COMMON
            tex2d(F_R11G11B10_FLOAT, 1120, 624, 1, AfterLayout::Other(1)), // GENERIC_READ
        ];
        for c in protected {
            assert!(hard_must_zero(&c, TEST_PC.0), "must be hard-protected: {c:?}");
            assert_eq!(table.decide(DiscardZeroMode::SkipUav, &c).0, Act::Zero, "{c:?}");
            assert_eq!(table.decide(DiscardZeroMode::SkipAggressive, &c).0, Act::Zero, "{c:?}");
            assert_eq!(table.decide(DiscardZeroMode::PoisonSkippedUav, &c).0, Act::Zero, "{c:?}");
        }
    }

    #[test]
    fn test_pc_1120x624_uav_classes_skip_and_poison_cleanly() {
        let table = ResolvedTable::build(TEST_PC.0, TEST_PC.1);
        let skipped_uav = [
            tex2d(F_R16G16B16A16_FLOAT, 1120, 624, 1, AfterLayout::Uav),
            tex2d(F_R11G11B10_FLOAT, 1120, 624, 1, AfterLayout::Uav),
            tex2d(F_R11G11B10_FLOAT, 1120, 624, 6, AfterLayout::Uav),
            tex2d(F_R32_FLOAT, 1120, 624, 1, AfterLayout::Uav),
            tex2d(F_R32_UINT, 560, 312, 1, AfterLayout::Uav),
            tex2d(F_R11G11B10_FLOAT, 560, 312, 5, AfterLayout::Uav), // 5-mip bloom pyramid (not mips=1 radiance)
            tex2d(F_R8_UINT, 4096, 2832, 1, AfterLayout::Uav),
            tex2d(F_R8_UINT, 4096, 4608, 1, AfterLayout::Uav),
            TexClass { format: F_R11G11B10_FLOAT, width: 70, height: 39, depth: 68, mips: 1, layers: 1, layout: AfterLayout::Uav },
            TexClass { format: F_R32_UINT, width: 128, height: 128, depth: 1, mips: 1, layers: 6, layout: AfterLayout::Uav },
        ];
        for c in skipped_uav {
            assert_eq!(table.decide(DiscardZeroMode::SkipUav, &c).0, Act::Skip, "skip {c:?}");
            assert_eq!(table.decide(DiscardZeroMode::PoisonSkippedUav, &c).0, Act::Poison, "poison {c:?}");
            assert_eq!(table.decide(DiscardZeroMode::Tally, &c).0, Act::Zero, "tally {c:?}");
            assert_eq!(table.decide(DiscardZeroMode::Off, &c).0, Act::Zero, "off {c:?}");
        }
        // SRV classes stay zeroed under SkipUav/PoisonSkippedUav, and only skip/poison under Aggressive.
        let srv_target = tex2d(F_R16G16_UNORM, 1920, 1080, 1, AfterLayout::Srv);
        assert_eq!(table.decide(DiscardZeroMode::SkipUav, &srv_target).0, Act::Zero);
        assert_eq!(table.decide(DiscardZeroMode::PoisonSkippedUav, &srv_target).0, Act::Zero);
        assert_eq!(table.decide(DiscardZeroMode::SkipAggressive, &srv_target).0, Act::Skip);
        assert_eq!(table.decide(DiscardZeroMode::PoisonSkippedAggressive, &srv_target).0, Act::Poison);
        // Unlisted classes always stay zeroed under SkipUav and SkipAggressive.
        let unlisted = tex2d(F_R16G16B16A16_FLOAT, 777, 555, 1, AfterLayout::Uav);
        assert_eq!(table.decide(DiscardZeroMode::SkipUav, &unlisted).0, Act::Zero);
        assert_eq!(table.decide(DiscardZeroMode::SkipAggressive, &unlisted).0, Act::Zero);
        assert_eq!(table.decide(DiscardZeroMode::PoisonSkippedUav, &unlisted).0, Act::Zero);
        assert_eq!(table.decide(DiscardZeroMode::PoisonUnlisted, &unlisted).0, Act::Poison);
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
            let c = tex2d(F_R8_UINT, 4096, 2832, 1, AfterLayout::Uav);
            assert_eq!(table.decide(DiscardZeroMode::SkipUav, &c).0, Act::Zero);
        }
        assert_eq!(pack_sizes((2560, 1440), (1920, 1080)), 0, "render > output rejected");
        assert_eq!(pack_sizes((1120, 624), (1920, 1080)), pack_sizes(TEST_PC.0, TEST_PC.1));
        assert_eq!(unpack_sizes(pack_sizes(TEST_PC.0, TEST_PC.1)), TEST_PC);
    }

    #[test]
    fn layout_normalization_handles_direct_and_compute_variants() {
        assert_eq!(AfterLayout::from_d3d12(3), AfterLayout::Uav);
        assert_eq!(AfterLayout::from_d3d12(20), AfterLayout::Uav);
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
    fn builtin_rules_contain_no_typeless_or_compositing_formats() {
        for rule in VERIFIED_UAV_RULES.iter().chain(EXTRA_SRV_RULES.iter()) {
            assert!(!is_typeless(rule.format), "typeless format {} in built-in rule", rule.format);
            if matches!(rule.format, 27 | 28 | 29 | 87 | 91) && rule.depth == 1 {
                assert_eq!(rule.mips, 1, "multi-mip RGBA8/BGRA8 rule forbidden: {rule:?}");
            }
        }
        // Every resolved entry in ResolvedTable must also satisfy !hard_must_zero.
        for (render, output) in [TEST_PC, BALANCED_4K, PERF_4K, NATIVE_1080] {
            let table = ResolvedTable::build(render, output);
            assert!(!table.skippable.is_empty());
            for class in table.skippable.keys() {
                assert!(!hard_must_zero(class, render), "resolved class violates hard_must_zero: {class:?}");
            }
        }
    }

    #[test]
    fn poison_color_is_finite_and_in_range_for_fp16_and_r11g11b10() {
        for ch in POISON_COLOR {
            assert!(ch.is_finite() && ch >= 0.0 && ch <= 65024.0);
        }
        assert!(POISON_COLOR[0] > 1.0 && POISON_COLOR[2] > 1.0 && POISON_COLOR[1] == 0.0);
        let as_f32 = f32::from_bits(POISON_COPY_WORD);
        assert!(as_f32.is_finite() && as_f32 > 1.0);
    }
}
