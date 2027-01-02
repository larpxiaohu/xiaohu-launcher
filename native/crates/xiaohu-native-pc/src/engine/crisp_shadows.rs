//! Player-facing "Crisp shadows" for the sun (`XIAOHU_NATIVE_CRISP_SHADOWS`, F1 > Shadows > Crisp shadows;
//! **on by itself** since 2 Jan 2027, title build 1.0.2.1 only). `=0` or the row Off turns all of it off, and then not
//! one byte of the title changes. The menu row Off is given as `=0` at the start (`panels/f1/base/begin.rs`, `early`),
//! and a safe start leaves it out (`safe_start.rs`).
//!
//! Coordinates the title's directional sun shadow map settings for the card's memory and for whether ray
//! tracing is on or off, without overriding any setting the player chose by hand:
//! - **Shadow map size** ([`SUN_SIZES`], `w` by `4w` depth atlas; High is 2048 stock = 32 MiB):
//!   - 16 GB+ discrete cards with headroom and CSM near sun shadows: High -> **4096** (128 MiB depth, +96 MiB),
//!     Low/Med -> 2048, cascade split lambda **0.70**.
//!   - 10–12 GB discrete cards with headroom and CSM near sun shadows: High -> **3072** (72 MiB depth, +40 MiB),
//!     Low/Med -> 2048, cascade split lambda **0.74**.
//!   - Under 10 GB (e.g. 8 GB), shared memory (UMA/iGPU), 8 GB mode, tight free memory, or when
//!     `rt_directional_shadows` is above Low (so opaque near/mid sun shadows are ray-traced): caps at **2048**
//!     (+0 MiB on Series X High, +19.5 MiB on Series S Med), lambda **0.78**.
//!   - 6 GB or less, or card memory already short: keeps the title's own map sizes (+0 MiB VRAM).
//! - **Always full resolution** ([`HALF_CALL`]): keeps the title from dropping sun maps to half width.
//! - **Every pixel** ([`CHEQUERED`]): stops the title evaluating CSM on every second pixel (checkerboard) on
//!   beaches, coast roads and motorways, which looks grainy under DLSS/FSR.
//! - **No tight cascade-0 bubble** ([`BUBBLE`]): stops shrinking the first cascade to a ~4 m bubble around the player.
//! - **Narrower sun edge** (`engine/shadow_sharpness.rs`): 30% (`100^0.30`, about 2x narrower) at 0 ms / 0 MiB unless set by hand.
//! - **Soft shadow filter** (`settings/mod.rs`): holds `shadow_soft_shadows = low` unless chosen by hand or `= own`.
//! - **Fourth cascade without ray tracing** (`engine/small.rs`): unlocks the 4th cascade (~160 m vs ~40 m) using
//!   the already-allocated 4th atlas slice (0 MiB extra VRAM) when ray tracing is off.
//!
//! Individual switches (`XIAOHU_NATIVE_SUN_SHADOW_DETAIL`, `XIAOHU_NATIVE_SUN_SHADOW_REACH`,
//! `XIAOHU_NATIVE_SUN_SHADOW_CHEQUERED`, `XIAOHU_NATIVE_SUN_SHADOW_BUBBLE`) override their own part;
//! map-size overrides are still capped by card memory so a card is never pushed past its budget.
//! Attribution for the cascade-0 bubble, checkerboard, and High-tier map sizing sites is in `native/NOTICE.md`.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

use xiaohu_native_loader::DetourError;

const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// Master bundle switch (F1 > Shadows > Crisp shadows; on by itself, `=0` or an off word turns all of it off).
pub(crate) const SWITCH: &str = "XIAOHU_NATIVE_CRISP_SHADOWS";
/// Optional override for High-tier sun map width: `2048`, `3072`, `4096`, or `game`/`0`.
pub(crate) const DETAIL_SWITCH: &str = "XIAOHU_NATIVE_SUN_SHADOW_DETAIL";
/// Optional override for cascade split lambda: `far` (0.78), `farther` (0.70), `game`/`0`, or `0.1..=0.99`.
pub(crate) const REACH_SWITCH: &str = "XIAOHU_NATIVE_SUN_SHADOW_REACH";
/// Optional override for checkerboard sun shadows: `0` = every pixel, `1` = title's checkerboard.
pub(crate) const CHEQUERED_SWITCH: &str = "XIAOHU_NATIVE_SUN_SHADOW_CHEQUERED";
/// Optional override for cascade-0 near bubble: `0` = disable bubble, `1` = keep title's bubble.
pub(crate) const BUBBLE_SWITCH: &str = "XIAOHU_NATIVE_SUN_SHADOW_BUBBLE";

/// Card memory thresholds (MiB, accounting for Windows reporting ~10,053 for 10 GB, ~11,943 for 12 GB, ~15,900+ for 16 GB).
const SIX_GB_FLOOR_MB: u64 = 6_800;
const TEN_GB_FLOOR_MB: u64 = 9_728;
const SIXTEEN_GB_FLOOR_MB: u64 = 15_000;

/// Minimum free DXGI budget headroom (MiB) at startup before the world allocates, to step down if other apps fill VRAM.
const HEADROOM_FOR_4096_MB: u64 = 12_288;
const HEADROOM_FOR_3072_MB: u64 = 7_680;
const HEADROOM_FOR_2048_MB: u64 = 4_608;

/// Cascade split lambdas paired with each map tier.
const LAMBDA_4096: f32 = 0.70;
const LAMBDA_3072: f32 = 0.74;
const LAMBDA_2048: f32 = 0.78;

/// Widths by "Sun shadow quality" (`[low, medium, high, ultra]`).
const SUN_SIZES: usize = 0x63D_EFF8;
const SUN_SIZES_STOCK: [u32; 4] = [1536, 1280, 2048, 4096];

/// Sole call to `should_use_half_res(view) -> al`, and `xor eax, eax; nop` in its place.
const HALF_CALL: usize = 0x146_E483;
const HALF_CALL_WAS: [u8; 5] = [0xE8, 0xC8, 0x3F, 0xE1, 0x01];
const HALF_CALL_IS: [u8; 5] = [0x31, 0xC0, 0x0F, 0x1F, 0x00];

/// Per-frame call to [`SPLITS`].
const SPLIT_CALL: usize = 0x146_E065;
const SPLIT_CALL_WAS: [u8; 5] = [0xE8, 0x26, 0x36, 0x85, 0xFF];
/// `splits(mix)`: 0 keeps explicit splits, else blends linear (0) and logarithmic (1) cascade distances.
const SPLITS: usize = 0xCC_1690;

/// Call asking whether the player is close enough to tighten cascade 0 into a ~4 m bubble; `xor eax, eax; nop*3` = no.
const BUBBLE: usize = 0x98_142E;
const BUBBLE_WAS: [u8; 5] = [0xE8, 0xBD, 0xCC, 0x96, 0xFF];
const BUBBLE_IS: [u8; 5] = [0x31, 0xC0, 0x90, 0x90, 0x90];

/// `mov al, [r14+0Ch]` reading the checkerboard-CSM flag; `xor eax, eax; nop*2` = every pixel.
const CHEQUERED: usize = 0x97_EDE9;
const CHEQUERED_WAS: [u8; 4] = [0x41, 0x8A, 0x46, 0x0C];
const CHEQUERED_IS: [u8; 4] = [0x31, 0xC0, 0x90, 0x90];

/// Surrounding retail 1.0.2.1 bytes verified before patching each site.
#[rustfmt::skip]
static ROUND_SUN_SIZES: [(usize, &[u8]); 1] = [(
    0x1CE_8BB0,
    &[
        0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20, 0xBE, 0x00, 0x04, 0x00, 0x00, 0x83, 0xFA, 0x03, 0x77, 0x0D,
        0x89, 0xD0, 0x4C, 0x8D, 0x15, 0x2E, 0x64, 0x6F, 0x04, 0x41, 0x8B, 0x34, 0x82, 0x48, 0x8B, 0x7C, 0x24, 0x60,
        0x45, 0x84, 0xC9, 0x74, 0x15, 0xD1, 0xEE, 0x45, 0x85, 0xC0, 0x74, 0x0E, 0x81, 0xFE, 0x01, 0x04, 0x00, 0x00,
        0xB8, 0x00, 0x04, 0x00, 0x00, 0x0F, 0x42, 0xF0,
    ],
)];

static ROUND_HALF: [(usize, &[u8]); 3] = [
    (0x146_E480, &[0x48, 0x89, 0xF1]),
    (0x146_E488, &[0xC5, 0xA2, 0x2A, 0x05]),
    (0x328_2450, &[0x56, 0x57, 0x48, 0x83, 0xEC, 0x58, 0x48, 0x89, 0xCE]),
];

static ROUND_SPLITS: [(usize, &[u8]); 2] = [
    (0x146_E061, &[0xC5, 0xF8, 0x28, 0xC6]),
    (SPLITS, &[0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x81, 0xEC, 0xC8, 0x01, 0x00, 0x00]),
];

static ROUND_CHEQUERED: [(usize, &[u8]); 3] = [
    // `mov [rdi+109h], al` directly behind `CHEQUERED`; only the low byte of eax is read.
    (0x97_EDED, &[0x88, 0x87, 0x09, 0x01, 0x00, 0x00]),
    // `cmp byte ptr [rsi+109h], 0` and `cmove r10d, edx` reading the flag.
    (0x68_8C9D, &[0x80, 0xBE, 0x09, 0x01, 0x00, 0x00, 0x00]),
    (0x68_8CAC, &[0x44, 0x0F, 0x44, 0xD2]),
];

static PLACED_BASE: OnceLock<usize> = OnceLock::new();
static LAMBDA_BITS: AtomicU32 = AtomicU32::new(0);
static PATCHED_SUN_SIZES: AtomicBool = AtomicBool::new(false);
static PATCHED_HALF: AtomicBool = AtomicBool::new(false);
static PATCHED_SPLITS: AtomicBool = AtomicBool::new(false);

/// Whether the master "Crisp shadows" switch is on in this process (on by itself: off only where the switch says so).
pub(crate) fn enabled() -> bool {
    enabled_of(std::env::var_os(SWITCH).as_deref())
}

/// [`enabled`] from the switch's raw value already read: unset is on ([`xiaohu_native_core::switch::default_on_in`]).
fn enabled_of(value: Option<&std::ffi::OsStr>) -> bool {
    xiaohu_native_core::switch::default_on_in(SWITCH, value)
}

/// Whether Crisp shadows asks `shadow_sharpness.rs` to narrow the sun's near edge (zero GPU/VRAM cost).
pub(crate) fn wants_shadow_sharpness() -> bool {
    enabled()
}

/// Whether Crisp shadows asks `small.rs` to unlock the 4th cascade when ray tracing is off (zero extra VRAM).
pub(crate) fn wants_sun_layers() -> bool {
    enabled()
}

/// Whether Crisp shadows disables the half-res fallback (respecting explicit `XIAOHU_NATIVE_FULL_SUN_SHADOWS=0`
/// and `XIAOHU_NATIVE_HALF_SUN_SHADOWS=1`).
pub(crate) fn wants_full_sun_shadows() -> bool {
    wants_full_sun_shadows_with(
        enabled(),
        std::env::var("XIAOHU_NATIVE_FULL_SUN_SHADOWS").ok().as_deref(),
        xiaohu_native_core::switch::on("XIAOHU_NATIVE_HALF_SUN_SHADOWS"),
    )
}

fn wants_full_sun_shadows_with(crisp: bool, full_env: Option<&str>, force_half: bool) -> bool {
    if force_half {
        return false;
    }
    if let Some(raw) = full_env.filter(|v| !v.trim().is_empty()) {
        return is_truthy(raw);
    }
    crisp
}

/// Which sun-shadow sites `crisp_shadows` already installed, so `sharp_shadows` skips them cleanly.
pub(super) fn installed_sun_sites() -> (bool, bool, bool) {
    (PATCHED_SUN_SIZES.load(Relaxed), PATCHED_HALF.load(Relaxed), PATCHED_SPLITS.load(Relaxed))
}

fn is_truthy(raw: &str) -> bool {
    matches!(raw.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes")
}

fn is_falsy(raw: &str) -> bool {
    matches!(raw.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no" | "game")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DetailOverride {
    Game,
    Size(u32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ReachOverride {
    Game,
    Lambda(f32),
}

fn parse_detail(raw: Option<&str>) -> Option<DetailOverride> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    if is_falsy(raw) {
        return Some(DetailOverride::Game);
    }
    raw.parse::<u32>().ok().filter(|n| matches!(n, 2048 | 3072 | 4096)).map(DetailOverride::Size)
}

fn parse_reach(raw: Option<&str>) -> Option<ReachOverride> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    if is_falsy(raw) {
        return Some(ReachOverride::Game);
    }
    match raw.to_ascii_lowercase().as_str() {
        "far" => Some(ReachOverride::Lambda(LAMBDA_2048)),
        "farther" => Some(ReachOverride::Lambda(LAMBDA_4096)),
        other => other.parse::<f32>().ok().filter(|v| v.is_finite() && (0.1..=0.99).contains(v)).map(ReachOverride::Lambda),
    }
}

fn parse_bool_switch(raw: Option<&str>) -> Option<bool> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    if is_truthy(raw) {
        Some(true)
    } else if is_falsy(raw) {
        Some(false)
    } else {
        None
    }
}

/// Inputs that determine what Crisp shadows configures for one run.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PlanInput {
    pub(crate) crisp: bool,
    /// Capped card memory in MiB (`0` = unknown).
    pub(crate) card_mb: u64,
    /// Free DXGI local video memory headroom under budget in MiB (`None` = unknown).
    pub(crate) headroom_mb: Option<u64>,
    pub(crate) card_short: bool,
    pub(crate) shares: bool,
    pub(crate) eight_gb_mode: bool,
    pub(crate) rays: bool,
    /// True when ray tracing is on AND `rt_directional_shadows` is above Low.
    pub(crate) rt_sun_rays: bool,
    pub(crate) full_sun_env_off: bool,
    pub(crate) detail_override: Option<DetailOverride>,
    pub(crate) reach_override: Option<ReachOverride>,
    /// `Some(true)` keeps checkerboard; `Some(false)` forces every pixel.
    pub(crate) chequered_override: Option<bool>,
    /// `Some(true)` keeps the near bubble; `Some(false)` removes it.
    pub(crate) bubble_override: Option<bool>,
}

/// Resolved sun-shadow configuration for the current run.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Plan {
    /// New `[low, med, high, ultra]` widths, or `None` to leave `SUN_SIZES` untouched.
    pub(crate) sun_sizes: Option<[u32; 4]>,
    /// Cascade split lambda cap, or `None` to leave `SPLITS` untouched.
    pub(crate) lambda: Option<f32>,
    pub(crate) no_half_res: bool,
    pub(crate) no_bubble: bool,
    pub(crate) no_chequered: bool,
    /// Effective High-tier map width (2048 stock, or 3072 / 4096).
    pub(crate) high_size: u32,
    /// Why map sizes were kept smaller than the card's nominal tier, if applicable.
    pub(crate) stepped_down: Option<&'static str>,
}

impl Plan {
    fn is_noop(&self) -> bool {
        self.sun_sizes.is_none() && self.lambda.is_none() && !self.no_half_res && !self.no_bubble && !self.no_chequered
    }
}

/// Highest safe High-tier sun shadow map width for this card and free memory, and why if reduced.
/// Returns `0` when `SUN_SIZES` should stay completely untouched (+0 MiB VRAM).
fn max_safe_high_size(input: &PlanInput) -> (u32, Option<&'static str>) {
    if input.card_short {
        return (0, Some("card memory is already short"));
    }
    if input.headroom_mb.is_some_and(|free| free < HEADROOM_FOR_2048_MB) {
        return (0, Some("free card memory is below 4.5 GiB"));
    }
    if input.card_mb != 0 && input.card_mb < SIX_GB_FLOOR_MB {
        return (0, Some("card has under 7 GB"));
    }
    if input.rt_sun_rays {
        return (2048, Some("ray-traced sun shadows are above Low (opaque near shadows come from rays)"));
    }
    if input.shares {
        return (2048, Some("shared memory (UMA/iGPU)"));
    }
    if input.eight_gb_mode {
        return (2048, Some("8 GB mode is on"));
    }
    if input.card_mb != 0 && input.card_mb < TEN_GB_FLOOR_MB {
        return (2048, Some("card has under 10 GB"));
    }
    if input.headroom_mb.is_some_and(|free| free < HEADROOM_FOR_3072_MB) {
        return (2048, Some("free card memory is below 7.5 GiB"));
    }
    if input.card_mb >= SIXTEEN_GB_FLOOR_MB && input.headroom_mb.is_none_or(|free| free >= HEADROOM_FOR_4096_MB) {
        return (4096, None);
    }
    if input.card_mb >= SIXTEEN_GB_FLOOR_MB {
        return (3072, Some("free card memory is below 12 GiB"));
    }
    if input.card_mb >= TEN_GB_FLOOR_MB {
        return (3072, None);
    }
    // Unknown card size (`card_mb == 0`): stay conservative at 2048.
    (2048, Some("card memory is unknown"))
}

/// Computes the exact sun-shadow plan for `input`.
pub(crate) fn plan(input: PlanInput) -> Plan {
    let any_override = input.detail_override.is_some()
        || input.reach_override.is_some()
        || input.chequered_override.is_some()
        || input.bubble_override.is_some();
    if !input.crisp && !any_override {
        return Plan {
            sun_sizes: None,
            lambda: None,
            no_half_res: false,
            no_bubble: false,
            no_chequered: false,
            high_size: 2048,
            stepped_down: None,
        };
    }

    let (safe_max, mut stepped_down) = max_safe_high_size(&input);
    let wanted_high = match input.detail_override {
        Some(DetailOverride::Game) => 0,
        Some(DetailOverride::Size(size)) => {
            if safe_max == 0 {
                0
            } else if size > safe_max {
                if stepped_down.is_none() {
                    stepped_down = Some("capped for card memory");
                }
                safe_max
            } else {
                stepped_down = None;
                size
            }
        }
        None if input.crisp => safe_max,
        None => 0,
    };

    let sun_sizes = match wanted_high {
        4096 => Some([2048, 2048, 4096, 4096]),
        3072 => Some([2048, 2048, 3072, 4096]),
        2048 => Some([2048, 2048, 2048, 4096]),
        _ => None,
    };
    let high_size = if wanted_high == 0 { 2048 } else { wanted_high };

    let default_lambda = match high_size {
        4096 => LAMBDA_4096,
        3072 => LAMBDA_3072,
        _ => LAMBDA_2048,
    };
    let lambda = match input.reach_override {
        Some(ReachOverride::Game) => None,
        Some(ReachOverride::Lambda(l)) => Some(l),
        None if input.crisp => Some(default_lambda),
        None => None,
    };

    let no_half_res = input.crisp && !input.full_sun_env_off;
    let no_bubble = match input.bubble_override {
        Some(keep_bubble) => !keep_bubble,
        None => input.crisp || lambda.is_some(),
    };
    let no_chequered = match input.chequered_override {
        Some(keep_chequered) => !keep_chequered,
        None => input.crisp,
    };

    Plan { sun_sizes, lambda, no_half_res, no_bubble, no_chequered, high_size, stepped_down }
}

/// Estimated extra video memory (MiB) for F1's VRAM estimator (`panels/f1/fits.rs`) when Crisp shadows is on.
/// Includes the depth atlas delta plus alpha/tinted cascade surfaces; returns 0 on cards <= 6 GB and on
/// Series X when capped at 2048.
pub(crate) fn extra_vram_mb(card_mb: u64, shares: bool, eight_gb_mode: bool, series_s: bool, rt_sun_rays: bool) -> u64 {
    let p = plan(PlanInput {
        crisp: true,
        card_mb,
        headroom_mb: None,
        card_short: false,
        shares,
        eight_gb_mode,
        rays: rt_sun_rays,
        rt_sun_rays,
        full_sun_env_off: false,
        detail_override: None,
        reach_override: None,
        chequered_override: None,
        bubble_override: None,
    });
    match p.sun_sizes {
        None => 0,
        Some([_, _, 4096, _]) => 160,
        Some([_, _, 3072, _]) => 70,
        Some([_, _, 2048, _]) => if series_s { 20 } else { 0 },
        Some(_) => 0,
    }
}

fn sizes_bytes(sizes: [u32; 4]) -> [u8; 16] {
    let mut out = [0u8; 16];
    for (i, w) in sizes.into_iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
    }
    out
}

fn clamp_lambda(asked: f32, cap: f32) -> f32 {
    if asked > 0.0 { asked.min(cap) } else { asked }
}

extern "system" fn splits(asked: f32) {
    let Some(&base) = PLACED_BASE.get() else { return };
    // SAFETY: the title's function, prologue verified before patching, called with its own argument.
    let original: extern "system" fn(f32) = unsafe { std::mem::transmute(base + SPLITS) };
    let cap = f32::from_bits(LAMBDA_BITS.load(Relaxed));
    original(clamp_lambda(asked, cap));
}

#[derive(Clone)]
enum Op {
    Bytes(Vec<u8>),
    Call(usize),
}

struct PatchItem {
    rva: usize,
    was: Vec<u8>,
    op: Op,
    verify: &'static [(usize, &'static [u8])],
}

fn build_patches(p: &Plan, skip_half: bool) -> Vec<PatchItem> {
    let mut out = Vec::new();
    if let Some(sizes) = p.sun_sizes {
        out.push(PatchItem {
            rva: SUN_SIZES,
            was: sizes_bytes(SUN_SIZES_STOCK).to_vec(),
            op: Op::Bytes(sizes_bytes(sizes).to_vec()),
            verify: &ROUND_SUN_SIZES,
        });
    }
    if p.no_half_res && !skip_half {
        out.push(PatchItem {
            rva: HALF_CALL,
            was: HALF_CALL_WAS.to_vec(),
            op: Op::Bytes(HALF_CALL_IS.to_vec()),
            verify: &ROUND_HALF,
        });
    }
    if p.lambda.is_some() {
        out.push(PatchItem {
            rva: SPLIT_CALL,
            was: SPLIT_CALL_WAS.to_vec(),
            op: Op::Call(splits as *const () as usize),
            verify: &ROUND_SPLITS,
        });
    }
    if p.no_bubble {
        out.push(PatchItem {
            rva: BUBBLE,
            was: BUBBLE_WAS.to_vec(),
            op: Op::Bytes(BUBBLE_IS.to_vec()),
            verify: &[],
        });
    }
    if p.no_chequered {
        out.push(PatchItem {
            rva: CHEQUERED,
            was: CHEQUERED_WAS.to_vec(),
            op: Op::Bytes(CHEQUERED_IS.to_vec()),
            verify: &ROUND_CHEQUERED,
        });
    }
    out
}

/// Applies every item in `items` or rolls back every earlier item on error.
///
/// # Safety
/// Every RVA in `items` lies inside mapped memory at `base` not yet executing, with matching signatures.
unsafe fn apply_all(base: usize, items: &[PatchItem]) -> Result<(), DetourError> {
    for (i, item) in items.iter().enumerate() {
        // SAFETY: by contract; the loader compares the expected bytes first.
        let res = unsafe {
            match &item.op {
                Op::Bytes(new) => xiaohu_native_loader::patch(base + item.rva, &item.was, new),
                Op::Call(target) => match item.was.as_slice().try_into() {
                    Ok(call) => xiaohu_native_loader::call_site(base + item.rva, call, *target),
                    Err(_) => Err(DetourError::Length(item.was.len())),
                },
            }
        };
        let Err(e) = res else { continue };
        for prev in items[..i].iter().rev() {
            // SAFETY: restores the exact bytes overwritten moments ago.
            let back = unsafe {
                let cur = std::slice::from_raw_parts((base + prev.rva) as *const u8, prev.was.len()).to_vec();
                xiaohu_native_loader::patch(base + prev.rva, &cur, &prev.was)
            };
            if let Err(kept) = back {
                tracing::warn!("crisp shadows: title+{:#x} could not be put back: {kept}", prev.rva);
            }
        }
        return Err(e);
    }
    Ok(())
}

/// Installs Crisp shadows sun-shadow hooks when requested on retail build 1.0.2.1.
/// On by itself: touches zero bytes of the title where the switch says off.
///
/// # Safety
/// `base` is the mapped title image of [`crate::title::BUILD`], never unmapped; no title thread runs yet.
pub(super) unsafe fn install(base: usize) {
    let crisp = enabled();
    let detail_override = parse_detail(std::env::var(DETAIL_SWITCH).ok().as_deref());
    let reach_override = parse_reach(std::env::var(REACH_SWITCH).ok().as_deref());
    let chequered_override = parse_bool_switch(std::env::var(CHEQUERED_SWITCH).ok().as_deref());
    let bubble_override = parse_bool_switch(std::env::var(BUBBLE_SWITCH).ok().as_deref());
    let full_sun_env_off = !wants_full_sun_shadows();

    let rays = crate::render::finds_with_rays();
    let rt_sun_rays = crate::settings::rt_sun_rays_active();
    let card_mb = crate::render::card_memory_capped() >> 20;
    let headroom_mb = crate::render::card_memory_headroom().map(|b| b >> 20);
    let card_short = crate::render::card_memory_short();
    let shares = crate::render::card_shares();
    let eight_gb_mode = xiaohu_native_core::switch::on("XIAOHU_NATIVE_EIGHT_GB_MODE");

    let p = plan(PlanInput {
        crisp,
        card_mb,
        headroom_mb,
        card_short,
        shares,
        eight_gb_mode,
        rays,
        rt_sun_rays,
        full_sun_env_off,
        detail_override,
        reach_override,
        chequered_override,
        bubble_override,
    });
    if p.is_noop() {
        return;
    }
    if !crate::title::BUILD.eq_ignore_ascii_case(RETAIL_BUILD) {
        tracing::info!("crisp shadows: not for this build (1.0.2.1 only), nothing changed");
        return;
    }

    // Coexist cleanly with `XIAOHU_NATIVE_FULL_SUN_SHADOWS`, which already replaces `HALF_CALL` with `HALF_CALL_IS`.
    // SAFETY: inside the retail image, by its hash.
    let half_already = unsafe { std::slice::from_raw_parts((base + HALF_CALL) as *const u8, HALF_CALL_IS.len()) } == HALF_CALL_IS;
    let items = build_patches(&p, half_already);

    for item in &items {
        // SAFETY: inside the retail image, by its hash.
        if unsafe { std::slice::from_raw_parts((base + item.rva) as *const u8, item.was.len()) } != item.was.as_slice() {
            tracing::warn!("crisp shadows: title+{:#x} is not the code expected, nothing changed", item.rva);
            return;
        }
        for &(at, expected) in item.verify {
            // SAFETY: inside the retail image, by its hash.
            if unsafe { std::slice::from_raw_parts((base + at) as *const u8, expected.len()) } != expected {
                tracing::warn!("crisp shadows: title+{at:#x} is not the code expected, nothing changed");
                return;
            }
        }
    }

    let _ = PLACED_BASE.set(base);
    if let Some(l) = p.lambda {
        LAMBDA_BITS.store(l.to_bits(), Relaxed);
    }

    // SAFETY: every site and surrounding sequence was verified above, and no title thread runs yet.
    match unsafe { apply_all(base, &items) } {
        Ok(()) => {
            PATCHED_SUN_SIZES.store(p.sun_sizes.is_some(), Relaxed);
            PATCHED_HALF.store(p.no_half_res, Relaxed);
            PATCHED_SPLITS.store(p.lambda.is_some(), Relaxed);
            let maps = match p.sun_sizes {
                Some([_, _, high, _]) => format!("High {high} (Low/Med 2048)"),
                None => "title's own sizes".to_owned(),
            };
            let reach = p.lambda.map_or_else(|| "title's own".to_owned(), |l| format!("lambda {l:.2}"));
            let reason = p.stepped_down.map_or_else(String::new, |why| format!(" [{why}]"));
            let free = headroom_mb.map_or_else(String::new, |mb| format!(", {mb} MiB free"));
            tracing::info!(
                "crisp shadows: on ({card_mb} MiB{free}, rays {}): maps {maps}{reason}; reach {reach}; full-res {}; no-bubble {}; every-pixel {}",
                if !rays { "off" } else if rt_sun_rays { "on (rt_directional_shadows > low)" } else { "on (CSM near + distant RT)" },
                p.no_half_res,
                p.no_bubble,
                p.no_chequered,
            );
            if rt_sun_rays {
                tracing::info!(
                    "crisp shadows: ray-traced sun shadows are above Low, so opaque near/mid sun shadows are traced by rays rather than maps (keeping maps at 2048 to save memory; set rt_directional_shadows = low for crisp near maps + distant RT shadows)"
                );
            }
        }
        Err(e) => tracing::warn!("crisp shadows: nothing changed: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_input(card_mb: u64) -> PlanInput {
        PlanInput {
            crisp: true,
            card_mb,
            headroom_mb: None,
            card_short: false,
            shares: false,
            eight_gb_mode: false,
            rays: false,
            rt_sun_rays: false,
            full_sun_env_off: false,
            detail_override: None,
            reach_override: None,
            chequered_override: None,
            bubble_override: None,
        }
    }

    #[test]
    fn turned_off_changes_nothing() {
        let mut input = base_input(16_384);
        input.crisp = false;
        let p = plan(input);
        assert!(p.is_noop());
        assert_eq!(p.sun_sizes, None);
        assert_eq!(p.lambda, None);
        assert!(!p.no_half_res && !p.no_bubble && !p.no_chequered);
    }

    /// The switch is on by itself: nobody has to ask for it, and `=0` (its off word) is what turns it off.
    #[test]
    fn on_by_itself_unless_the_switch_says_off() {
        use std::ffi::OsStr;
        assert!(enabled_of(None), "unset: on");
        for on in ["1", "on", "true", " 1 "] {
            assert!(enabled_of(Some(OsStr::new(on))), "{on:?}");
        }
        for off in ["0", "off", "false", "no", "", " 0 "] {
            assert!(!enabled_of(Some(OsStr::new(off))), "{off:?}");
        }
        // What the switch is on by itself asks: 2048 + lambda 0.78 + full-res, every pixel, no bubble (no override crosses it).
        assert!(plan(base_input(16_384)).no_half_res);
    }

    #[test]
    fn card_memory_tiers_for_6_8_12_16_gb() {
        // 6 GB: title's own map sizes (+0 MiB VRAM), zero-VRAM crispness still active.
        let p6 = plan(base_input(6_141));
        assert_eq!(p6.sun_sizes, None);
        assert_eq!(p6.lambda, Some(LAMBDA_2048));
        assert!(p6.no_half_res && p6.no_bubble && p6.no_chequered);
        assert!(p6.stepped_down.is_some());

        // 8 GB (< 10 GB): capped at 2048, lambda 0.78.
        let p8 = plan(base_input(8_188));
        assert_eq!(p8.sun_sizes, Some([2048, 2048, 2048, 4096]));
        assert_eq!(p8.lambda, Some(LAMBDA_2048));
        assert!(p8.stepped_down.is_some());

        // 12 GB (e.g. RTX 5070 = 11,943 MiB): 3072 High, lambda 0.74.
        let p12 = plan(base_input(11_943));
        assert_eq!(p12.sun_sizes, Some([2048, 2048, 3072, 4096]));
        assert_eq!(p12.lambda, Some(LAMBDA_3072));
        assert_eq!(p12.stepped_down, None);

        // 16 GB+ discrete: 4096 High, lambda 0.70.
        let p16 = plan(base_input(16_303));
        assert_eq!(p16.sun_sizes, Some([2048, 2048, 4096, 4096]));
        assert_eq!(p16.lambda, Some(LAMBDA_4096));
        assert_eq!(p16.stepped_down, None);
    }

    #[test]
    fn tight_memory_eight_gb_mode_uma_and_rt_sun_rays_step_down() {
        // 16 GB card with only 10 GiB free under budget -> steps down from 4096 to 3072.
        let mut p16_tight = base_input(16_303);
        p16_tight.headroom_mb = Some(10_000);
        let r = plan(p16_tight);
        assert_eq!(r.sun_sizes, Some([2048, 2048, 3072, 4096]));
        assert_eq!(r.lambda, Some(LAMBDA_3072));
        assert!(r.stepped_down.is_some());

        // 12 GB card with only 6 GiB free -> steps down to 2048.
        let mut p12_tight = base_input(11_943);
        p12_tight.headroom_mb = Some(6_000);
        let r = plan(p12_tight);
        assert_eq!(r.sun_sizes, Some([2048, 2048, 2048, 4096]));
        assert_eq!(r.lambda, Some(LAMBDA_2048));

        // Already short on VRAM -> title's own map sizes (+0 MiB).
        let mut short = base_input(16_303);
        short.card_short = true;
        assert_eq!(plan(short).sun_sizes, None);

        // UMA/shared memory -> capped at 2048.
        let mut uma = base_input(16_384);
        uma.shares = true;
        assert_eq!(plan(uma).sun_sizes, Some([2048, 2048, 2048, 4096]));

        // 8 GB mode -> capped at 2048.
        let mut mode8 = base_input(16_384);
        mode8.eight_gb_mode = true;
        assert_eq!(plan(mode8).sun_sizes, Some([2048, 2048, 2048, 4096]));

        // RT ON with rt_directional_shadows > low -> keeps CSM at 2048 (opaque near shadows are traced by rays).
        let mut rt_high = base_input(16_303);
        rt_high.rays = true;
        rt_high.rt_sun_rays = true;
        let r = plan(rt_high);
        assert_eq!(r.sun_sizes, Some([2048, 2048, 2048, 4096]));
        assert_eq!(r.lambda, Some(LAMBDA_2048));

        // RT ON with rt_directional_shadows == low -> full tier (CSM drives near/mid shadows!).
        let mut rt_low = base_input(16_303);
        rt_low.rays = true;
        rt_low.rt_sun_rays = false;
        assert_eq!(plan(rt_low).sun_sizes, Some([2048, 2048, 4096, 4096]));
    }

    #[test]
    fn explicit_overrides_respect_user_and_never_exceed_card_memory_cap() {
        // User asks for 4096 on an 8 GB card -> clamped to 2048 so it never pushes the card over budget.
        let mut ask_4k_on_8gb = base_input(8_188);
        ask_4k_on_8gb.detail_override = Some(DetailOverride::Size(4096));
        assert_eq!(plan(ask_4k_on_8gb).sun_sizes, Some([2048, 2048, 2048, 4096]));

        // User asks for game (stock) maps + keeps checkerboard + keeps bubble + keeps half-res while Crisp is on.
        let mut opt_out = base_input(16_303);
        opt_out.detail_override = Some(DetailOverride::Game);
        opt_out.reach_override = Some(ReachOverride::Game);
        opt_out.chequered_override = Some(true);
        opt_out.bubble_override = Some(true);
        opt_out.full_sun_env_off = true;
        let r = plan(opt_out);
        assert_eq!(r.sun_sizes, None);
        assert_eq!(r.lambda, None);
        assert!(!r.no_half_res && !r.no_bubble && !r.no_chequered);

        // User overrides reach to 0.70 alone with crisp off.
        let mut reach_only = base_input(16_303);
        reach_only.crisp = false;
        reach_only.reach_override = Some(ReachOverride::Lambda(0.70));
        let r = plan(reach_only);
        assert_eq!(r.sun_sizes, None);
        assert_eq!(r.lambda, Some(0.70));
        assert!(r.no_bubble);
        assert!(!r.no_half_res && !r.no_chequered);
    }

    #[test]
    fn parsers_and_helpers_behave_cleanly() {
        assert_eq!(parse_detail(Some("4096")), Some(DetailOverride::Size(4096)));
        assert_eq!(parse_detail(Some("3072")), Some(DetailOverride::Size(3072)));
        assert_eq!(parse_detail(Some("2048")), Some(DetailOverride::Size(2048)));
        assert_eq!(parse_detail(Some("game")), Some(DetailOverride::Game));
        assert_eq!(parse_detail(Some("0")), Some(DetailOverride::Game));
        assert_eq!(parse_detail(Some("5000")), None);

        assert_eq!(parse_reach(Some("far")), Some(ReachOverride::Lambda(0.78)));
        assert_eq!(parse_reach(Some("farther")), Some(ReachOverride::Lambda(0.70)));
        assert_eq!(parse_reach(Some("0.75")), Some(ReachOverride::Lambda(0.75)));
        assert_eq!(parse_reach(Some("game")), Some(ReachOverride::Game));
        assert_eq!(parse_reach(Some("2.0")), None);

        assert_eq!(clamp_lambda(0.92, 0.70), 0.70);
        assert_eq!(clamp_lambda(0.60, 0.70), 0.60);
        assert_eq!(clamp_lambda(0.0, 0.70), 0.0);

        assert!(wants_full_sun_shadows_with(true, None, false));
        assert!(!wants_full_sun_shadows_with(true, Some("0"), false));
        assert!(!wants_full_sun_shadows_with(true, None, true));
        assert!(wants_full_sun_shadows_with(false, Some("1"), false));

        assert_eq!(extra_vram_mb(16_303, false, false, false, false), 160);
        assert_eq!(extra_vram_mb(11_943, false, false, false, false), 70);
        assert_eq!(extra_vram_mb(8_188, false, false, false, false), 0);
        assert_eq!(extra_vram_mb(8_188, false, false, true, false), 20);
        assert_eq!(extra_vram_mb(6_141, false, false, true, false), 0);
        assert_eq!(extra_vram_mb(16_303, false, false, false, true), 0);
    }

    #[test]
    fn call_and_patch_sites_are_consistent() {
        assert_eq!(HALF_CALL_WAS.len(), HALF_CALL_IS.len());
        assert_eq!(BUBBLE_WAS.len(), BUBBLE_IS.len());
        assert_eq!(CHEQUERED_WAS.len(), CHEQUERED_IS.len());
        assert!(xiaohu_native_loader::callhook::is_call_to(&HALF_CALL_WAS, HALF_CALL, 0x328_2450));
        assert!(xiaohu_native_loader::callhook::is_call_to(&SPLIT_CALL_WAS, SPLIT_CALL, SPLITS));
        assert_eq!(BUBBLE_WAS[0], 0xE8);
    }

    #[cfg(windows)]
    #[test]
    fn apply_all_patches_or_rolls_back_completely() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        let items = vec![
            PatchItem { rva: 0, was: CHEQUERED_WAS.to_vec(), op: Op::Bytes(CHEQUERED_IS.to_vec()), verify: &[] },
            PatchItem { rva: 16, was: BUBBLE_WAS.to_vec(), op: Op::Bytes(BUBBLE_IS.to_vec()), verify: &[] },
            PatchItem {
                rva: 32,
                was: sizes_bytes(SUN_SIZES_STOCK).to_vec(),
                op: Op::Bytes(sizes_bytes([2048, 2048, 4096, 4096]).to_vec()),
                verify: &[],
            },
        ];
        // SAFETY: private allocation in this test, never executed.
        unsafe {
            let page = VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) as usize;
            assert_ne!(page, 0);
            let snap = |page: usize| std::slice::from_raw_parts(page as *const u8, 64).to_vec();
            std::ptr::copy_nonoverlapping(CHEQUERED_WAS.as_ptr(), page as *mut u8, CHEQUERED_WAS.len());
            std::ptr::copy_nonoverlapping(BUBBLE_WAS.as_ptr(), (page + 16) as *mut u8, BUBBLE_WAS.len());
            let before = snap(page);
            // Third item fails because bytes at +32 do not match -> first two roll back.
            assert!(apply_all(page, &items).is_err());
            assert_eq!(snap(page), before);
            // Populate third item and verify all three apply cleanly.
            let stock = sizes_bytes(SUN_SIZES_STOCK);
            std::ptr::copy_nonoverlapping(stock.as_ptr(), (page + 32) as *mut u8, 16);
            apply_all(page, &items).unwrap();
            let after = snap(page);
            assert_eq!(&after[0..4], &CHEQUERED_IS);
            assert_eq!(&after[16..21], &BUBBLE_IS);
            assert_eq!(&after[32..48], &sizes_bytes([2048, 2048, 4096, 4096]));
            VirtualFree(page as *mut _, 0, MEM_RELEASE);
        }
    }
}
