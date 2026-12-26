//! The card's memory as one budget for the whole layer: what the system
//! allows, what the layer aims to stay under, and what each pool may be
//! asked to give up for it.
//!
//! The system accounts a budget of the card's own memory to the process and
//! does not refuse what goes past it: it moves the excess to the PC's
//! memory, the card then reads it from there, and frames take seconds until
//! the device is removed (two release runs on a card with a budget of
//! 7.1 GB, as a Series S: 11.8 and 13.6 GB in use at the removal). Nothing
//! of the title's sizes itself by the host's card (its budgets are constants
//! by console), so the bound is the layer's to keep. `crate::hostmem` is
//! the account of what each pool holds; this module is what is done with it.
//!
//! **The figures.** The system's budget and use ([`figures`]) are asked once
//! a frame and held: every reader in a frame goes by the same figures, and
//! a copy made on a title thread costs no call into the system. The launch
//! may name a lower budget (`xiaohu run --card-budget`, [`ask`]): for a
//! card other programs share, and for a run on a large card that is to
//! behave as a small one.
//!
//! **The target** is the budget less a margin ([`Figures::target`]): the
//! system's budget moves by hundreds of MB while a title runs, and what no
//! pool names (the runtime's and the driver's own) grows with it. The layer
//! aims to keep the use at or under the target.
//!
//! **The classes.** A pool is of one class ([`Class`]), which says what is
//! done with it when the use nears the target, in this order:
//! - a cache is dropped (the kept mip textures, `crate::mips` `Store::trim`;
//!   free space of the layer's heaps);
//! - what can be placed in the PC's memory instead is placed there
//!   ([`may_place`], asked when a copy is made);
//! - the title's own demand is left to the title, which bounds it by its
//!   stream budget: that budget stepped down while the world ran had the
//!   title retry refused loads tens of thousands of times a frame and shed
//!   slowly, so nothing here moves it; the player can ask for coarser
//!   streamed textures (the texture detail, [`ask_texture_drop`]), and the
//!   streaming pressure ([`Pressure`]) thins far textures first while the
//!   pool refuses or the card is past its target, which the title then
//!   streams by its own level choice;
//! - the rest is required and is never refused.
//!
//! What was given up is counted in every build and said with the account's
//! line ([`line`]).

use std::sync::{Condvar, Mutex, OnceLock};
use std::sync::atomic::{
    AtomicBool, AtomicU64, Ordering,
    Ordering::{AcqRel, Acquire, Relaxed},
};
use std::time::{Duration, Instant};

use crate::hostmem::Pool;

/// What may be done with a pool's memory when the use nears the target
/// (module comment), in the order it is done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Class {
    /// Held to save work, made again from what the title or the layer still
    /// has: dropped first.
    Cache = 0,
    /// On the card for speed, with a variant in the PC's memory.
    Placeable,
    /// What the title streams, bounded by its own stream budget.
    TitleDemand,
    /// What the title's frame cannot do without.
    Required,
}

/// Every class, in [`Class`]'s order, with its name in the line.
pub(crate) const CLASSES: [(Class, &str); 4] = [
    (Class::Cache, "cache"),
    (Class::Placeable, "placeable"),
    (Class::TitleDemand, "the title's streaming"),
    (Class::Required, "required"),
];

/// The class of `pool`'s memory on the card. The streamed textures are two
/// classes in one pool: the kept ones are a cache, counted apart by the
/// caller (`crate::mips::kept_bytes`).
pub(crate) fn class(pool: Pool) -> Class {
    match pool {
        Pool::Streamed | Pool::Geometry => Class::TitleDemand,
        Pool::Copies | Pool::Bind => Class::Placeable,
        Pool::Textures
        | Pool::FedHeap
        | Pool::RayTracing
        | Pool::FrameGen
        | Pool::Sharpen
        | Pool::Stabilise
        | Pool::Upload
        | Pool::ReadBack
        | Pool::Diagnostics
        | Pool::AliasPool => Class::Required,
    }
}

/// The budget the launch asked for, in bytes; 0: the system's.
static ASKED: AtomicU64 = AtomicU64::new(0);

/// The launch names a budget of the card's memory (`xiaohu run
/// --card-budget`), in bytes: it takes the place of the system's where it
/// is lower. Call before the title runs.
pub fn ask(budget: Option<u64>) {
    ASKED.store(budget.unwrap_or(0), Relaxed);
    if let Some(b) = budget {
        tracing::info!("card memory: budget {} MB (--card-budget); the lower of it and the system's holds", b >> 20);
    }
}

/// Explicitly asked card memory budget in MiB (`--card-budget`), if any.
pub fn asked_budget_mb() -> Option<u64> {
    let b = ASKED.load(Relaxed);
    (b > 0).then_some(b >> 20)
}

/// The card's memory as the layer goes by it, in bytes.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Figures {
    /// The budget: the system's, or the launch's where that is lower.
    pub(crate) budget: u64,
    /// The system's own budget.
    pub(crate) system: u64,
    /// The card's own memory in use, by the system's count.
    pub(crate) used: u64,
}

/// One DXGI sample. Keep the local budget used by the pager separate from
/// the shared segment, which can include ordinary uploads as well as evictions.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Snapshot {
    /// The local segment, with the launch budget applied.
    pub(crate) local: Figures,
    /// DXGI's budget for system memory shared with the card, in bytes.
    pub(crate) non_local_budget: u64,
    /// Bytes in use in the same segment at this look.
    pub(crate) non_local_used: u64,
    non_local_tight: bool,
    discrete: bool,
}

impl Snapshot {
    pub(crate) fn from_video_memory(
        [system, used, non_local_budget, non_local_used]: [u64; 4],
        asked: u64,
        uma: Option<bool>,
    ) -> Self {
        let discrete = uma == Some(false);
        Self {
            local: Figures {
                budget: if asked == 0 { system } else { system.min(asked) },
                system,
                used,
            },
            non_local_budget,
            non_local_used,
            non_local_tight: is_non_local_tight(discrete, non_local_budget, non_local_used),
            discrete,
        }
    }

    /// Spill cap when `used` and optional `pending_pc` bytes push a discrete
    /// adapter's shared memory into the last 5%.
    pub(crate) fn spill_cap_with_pending(self, used: u64, pending_pc: u64) -> Option<u64> {
        let threshold = self.local.budget - self.local.budget / 4;
        let non_local_used = self.non_local_used.saturating_add(pending_pc);
        let tight = self.non_local_tight
            || is_non_local_tight(self.discrete, self.non_local_budget, non_local_used);
        (tight && self.local.budget != 0 && used >= threshold).then_some(threshold)
    }

    fn spill_cap(self, used: u64) -> Option<u64> {
        self.spill_cap_with_pending(used, 0)
    }

    fn spill_pressure(self) -> bool {
        self.spill_cap(self.local.used).is_some()
    }

    pub(crate) fn under_pressure(self) -> bool {
        self.local.over_target() || self.spill_pressure()
    }

    /// Card-memory pressure floor for `XIAOHU_CARDMEM_FAST_LOWER`:
    /// - `None` when the system reports no usable local budget (`budget == 0`).
    /// - `Some(MOST_PRESSURE)` when local usage exceeds `budget` so sustained
    ///   hard budget overruns escalate smoothly to relieve WDDM paging even
    ///   without pager refusals.
    /// - `Some(CARD_OVER_MOST)` when local usage is in the `(target, budget]`
    ///   margin or non-local spill pressure is active (thins far/mid bands
    ///   only; nearest band 3 stays untouched).
    /// - `Some(0)` when there is confirmed room under target and no spill
    ///   pressure (zero thinning and fast recovery even if the title keeps its
    ///   streaming pool cache >= 90% full).
    pub(crate) fn pressure_floor(self) -> Option<u32> {
        if self.local.budget == 0 {
            return None;
        }
        if self.local.over_budget() {
            Some(MOST_PRESSURE)
        } else if self.under_pressure() {
            Some(CARD_OVER_MOST)
        } else {
            Some(0)
        }
    }

    // Refusing a copy can send it to the already tight shared segment.
    // Let one request cross 75% within the normal 80% limit.
    pub(crate) fn placement_cap_with_pending(self, used_before_request: u64, pending_pc: u64) -> u64 {
        self.spill_cap_with_pending(used_before_request, pending_pc)
            .unwrap_or_else(|| self.local.budget / 10 * 8)
    }

    #[cfg(test)]
    fn placement_cap(self, used_before_request: u64) -> u64 {
        self.placement_cap_with_pending(used_before_request, 0)
    }
}

fn is_non_local_tight(discrete: bool, non_local_budget: u64, non_local_used: u64) -> bool {
    // UMA may report the same RAM in both segments. Only a known
    // discrete adapter can supply a second pressure signal.
    discrete
        && non_local_budget != 0
        && non_local_used >= non_local_budget - non_local_budget / NON_LOCAL_MARGIN_DIVISOR
}

/// Treat the last 5% of the shared budget as headroom for required uploads.
const NON_LOCAL_MARGIN_DIVISOR: u64 = 20;

impl Figures {
    // A zero budget gives no pressure signal. Placement still honors the limit.
    pub(crate) fn over_target(self) -> bool {
        self.budget != 0 && self.used > self.target()
    }

    /// Whether local VRAM usage strictly exceeds the effective budget (DXGI
    /// budget capped by `--card-budget` / `XIAOHU_SIMULATE_VRAM_MB`). A zero
    /// budget gives no pressure signal.
    pub(crate) fn over_budget(self) -> bool {
        self.budget != 0 && self.used > self.budget
    }

    /// What the layer aims to stay under:
    /// - On 12-24 GB cards (`budget >= 7.5 GiB`): the budget less a thirty-second
    ///   of it, at least [`MARGIN_LEAST`] (or `XIAOHU_CARD_MARGIN_MB` if set).
    /// - On small cards (`budget < 7.5 GiB`, i.e. 6-8 GB GPUs): accounts for
    ///   unaccounted DLSS/driver/swapchain overhead (~420-512 MiB) and active
    ///   frame-generation headroom without double-subtracting the two
    ///   (`min(small_card_target, full_minus_fg)`), and never capping an 8 GB
    ///   card to 50%.
    /// - Under shared-GPU (`>= 85%`) or OS-commit (`< 2 GiB`) pressure
    ///   ([`shared_or_commit_tight`]), trims tighten by [`TIGHT_TRIM_EXTRA`].
    pub(crate) fn target(&self) -> u64 {
        target_for_with_large_fg(
            self.budget,
            margin_least(),
            small_card_overhead(),
            fg_headroom_now(),
            shared_or_commit_tight(),
            fg_in_large(),
        )
    }

    /// The free space the streamed textures' heaps are held at while the
    /// use is near the target (`crate::mips` `Store::trim`): what the
    /// textures of the next frames take with no heap made. A sixteenth of
    /// the budget, between [`RESERVE_LEAST`] and [`RESERVE_MOST`].
    pub(crate) fn reserve(&self) -> u64 {
        (self.budget / 16).clamp(RESERVE_LEAST, RESERVE_MOST)
    }
}

/// DXGI local budget threshold below which small-card VRAM planning applies:
/// `7.5 GiB` (`7,680 MiB`), covering 6 GB (~4.8-5.2 GiB DXGI budget) and 8 GB
/// (~6.8-7.4 GiB DXGI budget) GPUs while leaving 12-24 GB GPUs untouched.
const SMALL_CARD_BUDGET: u64 = 7680 << 20;

/// Default unaccounted local VRAM overhead reserved on small cards (`< 7.5 GiB`)
/// for DLSS, D3D12 driver internals, and swapchain buffers (~420-436 MiB
/// measured), overridable via `VICTORY_SMALL_CARD_HEADROOM_MB` /
/// `XIAOHU_SMALL_CARD_HEADROOM_MB` (`0` disables).
const SMALL_CARD_OVERHEAD_DEFAULT_MB: u64 = 512;

/// Extra target tightening applied while [`shared_or_commit_tight`] is active
/// so trims shed kept textures cleanly on 16 GB RAM PCs before `0x8007000E`.
const TIGHT_TRIM_EXTRA: u64 = 256 << 20;

/// Shared GPU memory utilization threshold (`85%` of DXGI `NON_LOCAL` budget)
/// for [`shared_or_commit_tight`].
const SHARED_TIGHT_NUM: u64 = 85;
const SHARED_TIGHT_DEN: u64 = 100;

/// Available OS commit floor (`ullAvailPageFile < 2 GiB`) for
/// [`shared_or_commit_tight`].
const COMMIT_TIGHT_BYTES: u64 = 2 << 30;

/// Cadence for querying `GlobalMemoryStatusEx` inside [`look`].
const PRESSURE_CHECK_INTERVAL: Duration = Duration::from_millis(500);

/// Number of DXGI budget readings averaged by [`BudgetSmoother`] so 30-50 MiB
/// driver budget wobbles do not thrash texture trims.
const STEADY_WINDOW: usize = 32;

/// Rolling 32-sample mean smoother for DXGI local memory budgets (ignoring 0
/// samples).
struct BudgetSmoother {
    samples: [u64; STEADY_WINDOW],
    len: usize,
    next: usize,
    sum: u128,
}

impl BudgetSmoother {
    const fn new() -> Self {
        Self {
            samples: [0; STEADY_WINDOW],
            len: 0,
            next: 0,
            sum: 0,
        }
    }

    fn push(&mut self, sample: u64) -> u64 {
        if sample == 0 {
            return if self.len == 0 {
                0
            } else {
                (self.sum / self.len as u128) as u64
            };
        }
        if self.len < STEADY_WINDOW {
            self.samples[self.next] = sample;
            self.sum += u128::from(sample);
            self.len += 1;
            self.next = (self.next + 1) % STEADY_WINDOW;
        } else {
            let oldest = self.samples[self.next];
            self.sum = self.sum - u128::from(oldest) + u128::from(sample);
            self.samples[self.next] = sample;
            self.next = (self.next + 1) % STEADY_WINDOW;
        }
        (self.sum / self.len as u128) as u64
    }
}

/// Configured small-card unaccounted overhead (`VICTORY_SMALL_CARD_HEADROOM_MB`
/// / `XIAOHU_SMALL_CARD_HEADROOM_MB`, default `512 MiB`, `0` turns it off).
fn small_card_overhead() -> u64 {
    static OVERHEAD: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *OVERHEAD.get_or_init(|| {
        let raw = std::env::var("XIAOHU_SMALL_CARD_HEADROOM_MB")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                std::env::var("VICTORY_SMALL_CARD_HEADROOM_MB")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            });
        match raw.as_deref().and_then(|v| v.trim().parse::<u64>().ok()) {
            Some(mb) => {
                let bytes = mb.min(2048) << 20;
                tracing::info!(
                    "card memory: small-card headroom {} MB (VICTORY_SMALL_CARD_HEADROOM_MB / XIAOHU_SMALL_CARD_HEADROOM_MB)",
                    bytes >> 20
                );
                bytes
            }
            None => SMALL_CARD_OVERHEAD_DEFAULT_MB << 20,
        }
    })
}

/// Active frame-generation VRAM headroom on small cards: `0` when FG is off,
/// `512 MiB` for 2x FG (`generated_each == 1`), plus `128 MiB` per extra
/// generated frame (capped at `1,024 MiB`).
fn fg_headroom_for(generated_each: u32) -> u64 {
    if generated_each == 0 {
        return 0;
    }
    let extra = u64::from(generated_each.saturating_sub(1)) * (128 << 20);
    ((512 << 20) + extra).min(1024 << 20)
}

/// `XIAOHU_FG_ROOM_ONCE` (alias `VICTORY_FG_ROOM_ONCE`, on by default): on
/// NVIDIA cards of 6 and 8 GB what frame generation is to find free is taken
/// off once, here, by the generator that runs. Off is as in 3.6: the
/// launcher takes 512 MB (DLSS) or 128 MB (FSR) off `--card-budget`, and
/// [`fg_headroom_for`] is taken off what is left. The launcher reads the same
/// switch (`Get-SmallCardBudgetMB` in `scripts/play-foxhound.ps1`).
const FG_ROOM_SWITCH: &str = "XIAOHU_FG_ROOM_ONCE";
const FG_ROOM_SWITCH_ALIAS: &str = "VICTORY_FG_ROOM_ONCE";

/// Cards of 6 and 8 GB, by their own memory in MiB as DXGI gives it: some 256
/// less than the driver names (an RTX 5060 of 8,151 has 7,895).
const CARDS_6_8_GB_MB: std::ops::Range<u64> = 5_632..8_704;

/// What FSR's generator and MVFG are to find free on such a card, for 2x and
/// for each generated frame more. Theirs is less than DLSS's 357 to 706 MB: FSR's
/// context is 118 MB at 1440p, MVFG's 65 at 1080p, and the layer's textures
/// beside either some 105. [`small_card_overhead`] is more than that and stays
/// free in any case, so by this no more is kept than with frame generation off.
const FG_HEADROOM_LIGHT: u64 = 160 << 20;
const FG_HEADROOM_LIGHT_MORE: u64 = 32 << 20;

static FG_ROOM_ONCE: OnceLock<bool> = OnceLock::new();

/// Whether [`FG_ROOM_SWITCH`] holds on this card. Any other card, by maker or
/// by size, keeps what it had.
fn fg_room_once_for(asked: Option<bool>, vendor_id: u32, own_mb: u64) -> bool {
    asked.unwrap_or(true)
        && vendor_id == crate::hwrt_policy::NVIDIA_VENDOR_ID
        && CARDS_6_8_GB_MB.contains(&own_mb)
}

/// Decides and logs [`fg_room_once_for`] once the card is known (honours
/// `XIAOHU_SIMULATE_VRAM_MB`).
pub(crate) fn init_fg_room() {
    FG_ROOM_ONCE.get_or_init(|| {
        let asked = xiaohu_core::switch::asked_either(FG_ROOM_SWITCH, FG_ROOM_SWITCH_ALIAS);
        let (vendor, own_mb) =
            crate::dxgi::selected_adapter().map_or((0, 0), |a| (a.vendor_id, a.dedicated_vram_mb));
        let on = fg_room_once_for(asked, vendor, own_mb);
        tracing::info!(
            on,
            card_vram_mb = own_mb,
            "card memory: frame generation's room is taken off once, by its generator (XIAOHU_FG_ROOM_ONCE)"
        );
        on
    });
}

/// What frame generation is to find free, by the generator.
fn fg_headroom_by(generator: crate::dlssfg::Generator, generated_each: u32) -> u64 {
    use crate::dlssfg::Generator;
    match (generator, generated_each) {
        (_, 0) => 0,
        (Generator::Dlss, each) => fg_headroom_for(each),
        (Generator::Fsr | Generator::Mvfg, each) => {
            FG_HEADROOM_LIGHT + u64::from(each - 1) * FG_HEADROOM_LIGHT_MORE
        }
    }
}

/// What the target and the placement of copies leave free for frame
/// generation now.
fn fg_headroom_now() -> u64 {
    if FG_ROOM_ONCE.get() == Some(&true) {
        let (generator, each) = crate::dlssfg::reserved_each();
        fg_headroom_by(generator, each)
    } else {
        match crate::dlssfg::planned_each() {
            0 => fg_headroom_beside(0, crate::slfg::planned_each(), streamline_counts),
            each => fg_headroom_of_large(crate::dlssfg::reserved_each().0, each, mvfg_by_pictures),
        }
    }
}

/// What is kept free on every other card than [`fg_room_once_for`] names: 512 MiB for
/// any generator at 2x, as ever. MVFG's further frames are pictures alone (`takes` in
/// `crate::fgroom`): they are counted as on the small cards, not as DLSS's 128 MiB
/// each, which kept 768 of an 8 GB card for its 4x.
fn fg_headroom_of_large(generator: crate::dlssfg::Generator, each: u32, by_pictures: impl Fn() -> bool) -> u64 {
    match (generator, each) {
        (crate::dlssfg::Generator::Mvfg, 2..) if by_pictures() => {
            fg_headroom_for(1) + u64::from(each - 1) * FG_HEADROOM_LIGHT_MORE
        }
        _ => fg_headroom_for(each),
    }
}

/// [`fg_headroom_for`] where the layer's own generators make `own` frames to each of
/// the title's and Streamline `streamline`: its DLSS takes the same of the card, and
/// until 3.6 nothing was left free for it (a 12 GB card on the Series X profile;
/// 10 GB and 16 GB cards keep nothing for either).
fn fg_headroom_beside(own: u32, streamline: u32, counts: impl FnOnce() -> bool) -> u64 {
    fg_headroom_for(if own == 0 && streamline != 0 && counts() { streamline } else { own })
}

/// Goes with `XIAOHU_FG_SAVED_X` (alias `VICTORY_FG_SAVED_X`, off by default): what keeps
/// a saved 3x or 4x of MVFG also counts it by what it takes.
pub(crate) fn mvfg_by_pictures() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_core::switch::asked_either("XIAOHU_FG_SAVED_X", "VICTORY_FG_SAVED_X").unwrap_or(false))
}

/// `XIAOHU_SL_FG_ROOM` (alias `VICTORY_SL_FG_ROOM`), off until its run.
pub(crate) fn streamline_counts() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_core::switch::asked_either("XIAOHU_SL_FG_ROOM", "VICTORY_SL_FG_ROOM").unwrap_or(false);
        tracing::info!(on, "card memory: room is kept for Streamline's frame generation too (XIAOHU_SL_FG_ROOM)");
        on
    })
}

/// Lower DXGI local-VRAM budget bound (inclusive, in MiB) for the automatic
/// 12 GB Series X profile: `9,500 MiB` (~9.28 GiB). Covers 12 GB cards even
/// when a browser / second monitor trims Windows' budget down to ~9.5–10.8 GB
/// (e.g. 9,848 MB, 10,017 MB, 10,400 MB, 10,826 MB), while leaving 8 GB
/// (~6.8–7.4 GiB) and 10 GB (~8.5–9.2 GiB) cards to their existing tiers.
pub const CARD12_BUDGET_MIN_MB: u64 = 9_500;

/// Upper DXGI local-VRAM budget bound (inclusive, in MiB) for the automatic
/// 12 GB Series X profile: `13 GiB` (`13,312 MiB`). Covers clean 12 GB cards
/// (~11.0–12.0 GiB DXGI budget) while leaving 16 GB (~14.2–15.4 GiB) and
/// 24 GB (~21–23 GiB) cards completely untouched.
pub const CARD12_BUDGET_MAX_MB: u64 = 13_312;

/// Parses `XIAOHU_CARD12_PROFILE` / `VICTORY_CARD12_PROFILE`:
/// - `0`, `off`, `false`, `no` -> `Some(false)` (force off)
/// - `1`, `on`, `true`, `yes` -> `Some(true)` (force on)
/// - unset / `auto` / other -> `None` (decide automatically by budget & console)
pub fn parse_card12_env(raw: Option<&str>) -> Option<bool> {
    match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("0" | "off" | "false" | "no") => Some(false),
        Some("1" | "on" | "true" | "yes") => Some(true),
        _ => None,
    }
}

/// Pure decision for the 12 GB Series X VRAM profile:
/// - Explicit `env_override` (`XIAOHU_CARD12_PROFILE=0|1` / `--no-card-12gb` /
///   `--card-12gb`) always wins.
/// - Otherwise active iff `console == Console::SeriesX` and `budget_bytes` lies
///   in `CARD12_BUDGET_MIN_MB..=CARD12_BUDGET_MAX_MB` (by budget, never by GPU
///   name). Leaves 8 GB, 10 GB, 16+ GB, and Series S untouched.
pub fn decide_card12_profile(
    env_override: Option<bool>,
    console: crate::console::Console,
    budget_bytes: Option<u64>,
) -> bool {
    if let Some(forced) = env_override {
        return forced;
    }
    if console != crate::console::Console::SeriesX {
        return false;
    }
    let Some(bytes) = budget_bytes else {
        return false;
    };
    let mb = bytes >> 20;
    (CARD12_BUDGET_MIN_MB..=CARD12_BUDGET_MAX_MB).contains(&mb)
}

fn card12_env_override() -> Option<bool> {
    let raw = std::env::var("XIAOHU_CARD12_PROFILE")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            std::env::var("VICTORY_CARD12_PROFILE")
                .ok()
                .filter(|v| !v.trim().is_empty())
        });
    parse_card12_env(raw.as_deref())
}

static CARD12_PROFILE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

fn latch_card12_profile(raw_system_budget: Option<u64>) -> bool {
    if let Some(&on) = CARD12_PROFILE.get() {
        return on;
    }
    let env_override = card12_env_override();
    let console = crate::console::current();
    let asked = ASKED.load(Relaxed);
    let effective_budget = match (raw_system_budget, asked) {
        (Some(sys), 0) => Some(sys),
        (Some(sys), cap) => Some(sys.min(cap)),
        (None, 0) => None,
        (None, cap) => Some(cap),
    };
    // It hangs on the budget, and the system gave none yet: not for the run.
    if env_override.is_none()
        && console == crate::console::Console::SeriesX
        && effective_budget.is_none_or(|b| b == 0)
    {
        return false;
    }
    *CARD12_PROFILE.get_or_init(|| {
        let on = decide_card12_profile(env_override, console, effective_budget);
        let budget_mb = effective_budget.map_or(0, |b| b >> 20);
        let c_name = match console {
            crate::console::Console::SeriesX => "Series X",
            crate::console::Console::SeriesS => "Series S",
        };
        if on {
            if env_override.is_none() && console == crate::console::Console::SeriesX {
                tracing::info!("12 GB profile: on (budget {budget_mb} MB, Series X)");
            } else {
                tracing::info!("12 GB profile: on (budget {budget_mb} MB, {c_name}, forced)");
            }
        } else if env_override == Some(false)
            && decide_card12_profile(None, console, effective_budget)
        {
            tracing::info!(
                "12 GB profile: off (budget {budget_mb} MB, Series X, XIAOHU_CARD12_PROFILE=0)"
            );
        } else if console == crate::console::Console::SeriesS
            && (CARD12_BUDGET_MIN_MB..=CARD12_BUDGET_MAX_MB).contains(&budget_mb)
        {
            tracing::info!("12 GB profile: off (budget {budget_mb} MB, Series S)");
        } else if asked > 0
            && raw_system_budget
                .is_some_and(|sys| (CARD12_BUDGET_MIN_MB..=CARD12_BUDGET_MAX_MB).contains(&(sys >> 20)))
        {
            tracing::info!("12 GB profile: off (budget {budget_mb} MB, {c_name}, --card-budget)");
        }
        on
    })
}

/// Latches the 12 GB Series X profile decision once right after the D3D12 host
/// initializes, using the live DXGI local budget (capped by `--card-budget`).
/// Without one (the query failed, or said 0) [`card12_profile`] decides later.
pub(crate) fn init_card12_profile(raw_system_budget: Option<u64>) -> bool {
    crate::perf_flags::init_async_paging();
    latch_card12_profile(raw_system_budget)
}

/// Whether the 12 GB Series X VRAM profile is active for this run (one latched
/// decision, logged once).
pub(crate) fn card12_profile() -> bool {
    if let Some(&on) = CARD12_PROFILE.get() {
        return on;
    }
    let env_override = card12_env_override();
    if env_override.is_some() || crate::console::current() != crate::console::Console::SeriesX {
        return latch_card12_profile(figures().map(|f| f.system));
    }
    // By the last look, without taking one: this is asked under the locks a look
    // takes ([`reserve_committed_card`]).
    last_used_and_budget().is_some_and(|(_, budget)| latch_card12_profile(Some(budget)))
}

/// Optional override (`XIAOHU_FG_HEADROOM_IN_TARGET=1|0`): whether to subtract
/// active FG headroom in [`Figures::target`] on `>= 7.5 GiB` budgets (defaults
/// to [`card12_profile`] when unset).
fn fg_headroom_in_target_override() -> Option<bool> {
    static ENABLED: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        let raw = std::env::var("XIAOHU_FG_HEADROOM_IN_TARGET")
            .ok()
            .filter(|v| !v.trim().is_empty());
        let parsed = match raw.as_deref().map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("1" | "on" | "true") => Some(true),
            Some("0" | "off" | "false") => Some(false),
            _ => None,
        };
        if let Some(on) = parsed {
            tracing::info!(
                on,
                "card memory: frame-generation headroom in target (XIAOHU_FG_HEADROOM_IN_TARGET)"
            );
        }
        parsed
    })
}

/// Whether budgets of 7.5 GiB and more keep frame generation's headroom free,
/// in the target and in the placement of copies alike.
fn fg_in_large() -> bool {
    fg_headroom_in_target_override().unwrap_or_else(card12_profile)
}

/// Optional override (`XIAOHU_PLACE_LIMIT_PCT`, 0..=100) for the copy-placement
/// ceiling percentage of budget in [`may_place`].
fn place_limit_pct_override() -> Option<u64> {
    static PCT: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *PCT.get_or_init(|| {
        let pct = std::env::var("XIAOHU_PLACE_LIMIT_PCT")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())?;
        let clamped = pct.min(100);
        tracing::info!("card memory: copy-placement ceiling {clamped}% of budget (XIAOHU_PLACE_LIMIT_PCT)");
        Some(clamped)
    })
}

/// Pure target calculation for a smoothed DXGI budget `budget`:
/// - `budget >= 7.5 GiB` (12-24 GB cards): `budget - max(budget/32, margin_floor)`
///   (unless `fg_in_large` is set, which also reserves `fg_headroom`).
/// - `budget < 7.5 GiB` (6-8 GB cards): `min(small_card_target, full_minus_fg)`
///   so unaccounted DLSS/driver/swapchain overhead and FG headroom are never
///   double-subtracted, and an 8 GB card is never capped to 50%.
/// - When `tight` is true (shared GPU `>= 85%` or OS commit `< 2 GiB`), trims
///   tighten by [`TIGHT_TRIM_EXTRA`].
fn target_for_with_large_fg(
    budget: u64,
    margin_floor: u64,
    small_overhead: u64,
    fg_headroom: u64,
    tight: bool,
    fg_in_large: bool,
) -> u64 {
    if budget == 0 {
        return 0;
    }
    let base_margin = (budget / 32).max(margin_floor);
    let full = budget.saturating_sub(base_margin);
    let target = if budget < SMALL_CARD_BUDGET {
        let small_card_target = if small_overhead > 0 {
            budget.saturating_sub(small_overhead).min(full)
        } else {
            full
        };
        let combined = if fg_headroom > 0 {
            let full_minus_fg = full.saturating_sub(fg_headroom);
            small_card_target.min(full_minus_fg)
        } else {
            small_card_target
        };
        let floor = (budget / 2).max(1024 << 20).min(budget);
        combined.max(floor)
    } else if fg_in_large && fg_headroom > 0 {
        let floor = (budget / 2).max(1024 << 20).min(budget);
        full.saturating_sub(fg_headroom).max(floor)
    } else {
        full
    };
    if tight {
        let floor = (budget / 2).min(target);
        target.saturating_sub(TIGHT_TRIM_EXTRA).max(floor)
    } else {
        target
    }
}

#[cfg(test)]
fn target_for(
    budget: u64,
    margin_floor: u64,
    small_overhead: u64,
    fg_headroom: u64,
    tight: bool,
) -> u64 {
    target_for_with_large_fg(budget, margin_floor, small_overhead, fg_headroom, tight, false)
}

/// Pure copy-placement ceiling for [`may_place`]:
/// - On 12-24 GB cards without shared/commit pressure: unchanged `budget * 8 / 10`.
/// - On small cards (`< 7.5 GiB`) or under shared/commit pressure: respects
///   [`target_for`] and active FG headroom minus `reserve()`, preventing host
///   copies from crowding out streamed textures and frame generation.
/// - `fg_in_large` ([`fg_in_large`]): the target keeps the FG headroom free on
///   larger cards too; while frames are generated the ceiling follows it.
fn place_limit_for_with_card12(
    f: Figures,
    margin_floor: u64,
    small_overhead: u64,
    fg_headroom: u64,
    tight: bool,
    card12: bool,
    fg_in_large: bool,
) -> u64 {
    if f.budget < SMALL_CARD_BUDGET || tight || card12 || (fg_in_large && fg_headroom > 0) {
        let target = target_for_with_large_fg(
            f.budget,
            margin_floor,
            small_overhead,
            fg_headroom,
            tight,
            fg_in_large,
        );
        (target / 10 * 8).min(target.saturating_sub(f.reserve()))
    } else {
        f.budget / 10 * 8
    }
}

#[cfg(test)]
fn place_limit_for(
    f: Figures,
    margin_floor: u64,
    small_overhead: u64,
    fg_headroom: u64,
    tight: bool,
) -> u64 {
    place_limit_for_with_card12(f, margin_floor, small_overhead, fg_headroom, tight, false, false)
}

/// Pure pressure predicate: true when DXGI `NON_LOCAL` shared GPU usage is at
/// least 85% of `shared_budget`, OR available OS commit (`ullAvailPageFile`)
/// drops below `2 GiB`.
fn is_shared_or_commit_tight(
    shared_budget: u64,
    shared_used: u64,
    avail_page_file: Option<u64>,
) -> bool {
    let shared_tight = shared_budget > 0
        && u128::from(shared_used) * u128::from(SHARED_TIGHT_DEN)
            >= u128::from(shared_budget) * u128::from(SHARED_TIGHT_NUM);
    let commit_tight = avail_page_file.is_some_and(|avail| avail < COMMIT_TIGHT_BYTES);
    shared_tight || commit_tight
}

fn query_avail_page_file() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: zero-initialized Win32 struct with `dwLength` set.
    let mut ms: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    ms.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: valid sized `MEMORYSTATUSEX` output pointer.
    (unsafe { GlobalMemoryStatusEx(&mut ms) } != 0).then_some(ms.ullAvailPageFile)
}

/// Cached shared-GPU / OS-commit pressure signal updated at low cadence in
/// [`look`], readable lock-free from [`Figures::target`] and trim paths.
static TIGHT: AtomicBool = AtomicBool::new(false);

/// Whether DXGI shared GPU memory (`>= 85%` of budget) or Windows OS commit
/// headroom (`ullAvailPageFile < 2 GiB`) is currently tight.
pub(crate) fn shared_or_commit_tight() -> bool {
    TIGHT.load(Relaxed)
}

/// The least margin between the budget and the target: 160 MiB by default
/// (larger cards scale via `budget / 32` in [`Figures::target`]; a sixteenth
/// with a 256 MiB floor held a 6 GB card at 4.7-4.8 GB of a 5226 MB budget
/// with streamed textures thinned for want of room).
const MARGIN_LEAST: u64 = 160 << 20;

/// Configured margin floor (`XIAOHU_CARD_MARGIN_MB`, default [`MARGIN_LEAST`]).
fn margin_least() -> u64 {
    static MARGIN: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MARGIN.get_or_init(|| {
        match std::env::var("XIAOHU_CARD_MARGIN_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
        {
            Some(mb) => {
                let bytes = mb.min(4096) << 20;
                tracing::info!("card memory: margin floor {} MB (XIAOHU_CARD_MARGIN_MB)", bytes >> 20);
                bytes
            }
            None => MARGIN_LEAST,
        }
    })
}
/// The bounds of [`Figures::reserve`].
const RESERVE_LEAST: u64 = 256 << 20;
const RESERVE_MOST: u64 = 1 << 30;

/// How long figures are held when no frame begins (a load).
const HELD: Duration = Duration::from_millis(50);

/// The last look at the system: the frame and the time of it, what it
/// gave, the rolling budget smoother, low-cadence OS commit cache, and the
/// bytes of the streamed textures' heaps then.
struct Look {
    frame: u64,
    at: Option<Instant>,
    figures: Option<Snapshot>,
    shared_budget: u64,
    shared_used: u64,
    heaps: u64,
    smoother: BudgetSmoother,
    avail_page_file: Option<u64>,
    pressure_checked: Option<Instant>,
    watermarks: Watermarks,
    placed_look: u64,
    room_look: u64,
    sample_gen: u64,
}

impl Look {
    /// The system's figures were asked: ends their `sample`, and the look has
    /// the count of samples from now on. Only here, so only under [`LOOK`]'s
    /// lock: counted before it, the count ran ahead of the look, and of two
    /// looks at once the one with the older count could be kept last. Then
    /// every reservation ([`reserve_committed_card`]) found the look stale and
    /// asked again without a pause until the next one, up to [`HELD`].
    fn end_sample(&mut self, sample: crate::admission::SampleGuard<'_>, succeeded: bool) {
        self.sample_gen = sample.finish(succeeded);
    }
}

static LOOK: Mutex<Look> = Mutex::new(Look {
    frame: 0,
    at: None,
    figures: None,
    shared_budget: 0,
    shared_used: 0,
    heaps: 0,
    smoother: BudgetSmoother::new(),
    avail_page_file: None,
    pressure_checked: None,
    watermarks: Watermarks::new(),
    placed_look: 0,
    room_look: 0,
    sample_gen: 0,
});

/// The card's room under the target at the last look, with the count of
/// looks it is from, in one word ([`room`]): the count in the high 32 bits,
/// the room in the low 32 in [`ROOM_UNIT`]s, [`NO_FIGURES`] where the system
/// reports none. One word, so a reader never pairs one look's count with
/// another look's room: two words, however ordered, let a reader take the
/// count of one look and the room of the next. Before a look: count 0, no
/// figures.
static ROOM_LOOK: AtomicU64 = AtomicU64::new(NO_FIGURES as u64);
/// The room's unit in [`ROOM_LOOK`]: the pager's own (it counts its use in
/// 64 KiB). A room is rounded down to it, never up past what the look gave.
const ROOM_UNIT: u64 = 64 << 10;
const NO_FIGURES: u32 = u32::MAX;

/// A look that gave `room` (`None`: no figures), published in `word` in one
/// store with the next count of looks (wrapping at 32 bits; a count is only
/// compared with another for change). Returns the count just published.
fn publish_room(word: &AtomicU64, room: Option<u64>) -> u64 {
    let units = room.map_or(NO_FIGURES, |r| (r / ROOM_UNIT).min(u64::from(NO_FIGURES - 1)) as u32);
    let mut count = 0;
    let _ = word.try_update(Ordering::Release, Relaxed, |w| {
        count = (w >> 32).wrapping_add(1) & 0xFFFF_FFFF;
        Some(count << 32 | u64::from(units))
    });
    count
}

/// The count of looks and the room (`None`: no figures) in `word`, both of
/// one look ([`publish_room`]).
fn read_room(word: &AtomicU64) -> (u64, Option<u64>) {
    let w = word.load(Ordering::Acquire);
    let units = w as u32;
    (w >> 32, (units != NO_FIGURES).then(|| u64::from(units) * ROOM_UNIT))
}

/// The card's room under the target as of the last look ([`ROOM_LOOK`]),
/// `None` where the system reports no figures, with the count of looks it
/// is from: without a look, for a caller under a lock of the title's, which
/// a look (this module's lock, the system's figures, the heaps' count)
/// must not be taken under (`crate::pager`'s loan). The room is what the
/// title's streamed memory may still grow by ([`pool_room`]).
pub(crate) fn room() -> (u64, Option<u64>) {
    read_room(&ROOM_LOOK)
}

/// [`room`] for the title's streaming pause ([`pause_room_of`]), in a word
/// of its own as [`ROOM_LOOK`] is.
static PAUSE_ROOM_LOOK: AtomicU64 = AtomicU64::new(NO_FIGURES as u64);

/// What the pool may still grow by in the title's streaming pause as of the
/// last look, with the count of looks it is from: read as [`room`], for
/// `crate::pager`'s loan.
pub(crate) fn pause_room() -> (u64, Option<u64>) {
    read_room(&PAUSE_ROOM_LOOK)
}

/// The most the pool may put on the card past its target in the title's
/// streaming pause. A pool refused there ends the run (`crate::pager`),
/// while some hundreds of MB past the target are moved to system memory by
/// the OS.
pub(crate) const PAUSE_SPILL: u64 = 512 << 20;

/// What the pool may grow by in the title's streaming pause: its room
/// ([`pool_room`]) and [`PAUSE_SPILL`], as far as the memory shared with the
/// card has that free under its last 5%. A card past its target already has
/// used that much of it. Nothing is added on UMA, with no figures of the
/// shared memory, or with the system's `commit` nearly out or not known.
pub(crate) fn pause_room_of(
    s: Snapshot,
    pending: u64,
    free: u64,
    commit: Option<crate::commit_pressure::CommitPressure>,
) -> u64 {
    let enough = commit.is_some_and(|c| c != crate::commit_pressure::CommitPressure::Critical);
    let spill = if s.discrete && enough {
        let most = s.non_local_budget - s.non_local_budget / NON_LOCAL_MARGIN_DIVISOR;
        PAUSE_SPILL.min(most.saturating_sub(s.non_local_used))
    } else {
        0
    };
    pool_room(s.local, pending, free.saturating_add(spill))
}

/// What the title's streamed memory may grow by with the card's use kept at
/// or under the target: the card's free memory under it, past everything on
/// the card now (whoever's) and the `pending` bytes admitted and not yet in
/// the system's count, and `free`, the free space of the textures' heaps.
/// Those heaps are in the card's use already, and a texture placed in their
/// free space adds nothing to it. Textures the title gives back leave their
/// space free there (a heap goes back only when it is empty), so without
/// `free` a card at its target had no room for the next textures, with
/// hundreds of MB held for them. Past the target by more than `free` there
/// is no room: the space is then what the use is to come down by. A buffer
/// takes none of that space: what the title streams of those instead can
/// pass the target by up to `free`.
fn pool_room(f: Figures, pending: u64, free: u64) -> u64 {
    f.target().saturating_add(free).saturating_sub(f.used.saturating_add(pending))
}

/// A look at the card that gave `room` (`None`: no figures), for tests.
#[cfg(test)]
pub(crate) fn set_room(room: Option<u64>) {
    publish_room(&ROOM_LOOK, room);
    publish_room(&PAUSE_ROOM_LOOK, room);
}

/// Whether the last published VRAM look was at or over target (lock-free,
/// safe to read from `sparse.rs` without taking `LOOK`).
static OVER_TARGET_CACHED: AtomicBool = AtomicBool::new(false);

fn over_target_from_figures(figures: Option<Figures>) -> bool {
    figures.is_some_and(|f| f.budget != 0 && f.used >= f.target())
}

/// Lock-free check of whether the last published VRAM look was at or over target.
pub(crate) fn is_over_target_cached() -> bool {
    OVER_TARGET_CACHED.load(Ordering::Acquire)
}

/// Hysteresis band (256 MiB) for both VRAM pressure watermarks so minor DXGI
/// wobbles never flap trims on and off.
const WATERMARK_HYSTERESIS: u64 = 256 << 20;
/// Remaining local DXGI headroom below which `LOW_RESERVE` turns on (`1024 MiB`,
/// clamped to `budget / 4` for small synthetic budgets).
const LOW_RESERVE_ENTER_HEADROOM: u64 = 1024 << 20;

/// Two-level VRAM pressure watermark state (`trim_pressure` implies `low_reserve`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WatermarkState {
    pub(crate) trim_pressure: bool,
    pub(crate) low_reserve: bool,
}

/// Pure hysteresis state machine computing [`WatermarkState`] from DXGI local
/// budget/usage/target and shared/OS-commit tightness.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Watermarks {
    state: WatermarkState,
}

impl Watermarks {
    pub(crate) const fn new() -> Self {
        Self {
            state: WatermarkState {
                trim_pressure: false,
                low_reserve: false,
            },
        }
    }

    pub(crate) fn step_values(
        &mut self,
        budget: u64,
        used: u64,
        target: u64,
        shared_or_commit_tight: bool,
    ) -> WatermarkState {
        if budget == 0 {
            self.state = WatermarkState::default();
            return self.state;
        }
        let trim_hyst = WATERMARK_HYSTERESIS.min(target / 4);
        let local_elevated = used >= (budget / 4).saturating_mul(3);
        let shared_pressure = shared_or_commit_tight && local_elevated;
        let trim_pressure = if self.state.trim_pressure {
            used.saturating_add(trim_hyst) > target || shared_pressure
        } else {
            used >= target || shared_pressure
        };

        let headroom = budget.saturating_sub(used);
        let low_enter = LOW_RESERVE_ENTER_HEADROOM.min(budget / 4);
        let low_exit = low_enter.saturating_add(WATERMARK_HYSTERESIS.min(budget / 8));
        let low_reserve = trim_pressure
            || if self.state.low_reserve {
                headroom < low_exit
            } else {
                headroom < low_enter
            };

        self.state = WatermarkState { trim_pressure, low_reserve };
        self.state
    }

    fn step(&mut self, figures: Option<Figures>, shared_or_commit_tight: bool) -> WatermarkState {
        match figures {
            Some(f) => self.step_values(f.budget, f.used, f.target(), shared_or_commit_tight),
            None => {
                self.state = WatermarkState::default();
                self.state
            }
        }
    }
}

/// Lock-free published VRAM pressure watermarks, updated on every `cardmem` look
/// so trimmers never need to take `LOOK`.
static TRIM_PRESSURE: AtomicBool = AtomicBool::new(false);
static LOW_RESERVE: AtomicBool = AtomicBool::new(false);

/// Subsystems that reclaim memory under `XIAOHU_VRAM_WATERMARKS`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum WatermarkConsumer {
    Staging = 0,
    Mips = 1,
    Sparse = 2,
    Heaps = 3,
    FrameGen = 4,
    Other = 5,
}

const WATERMARK_CONSUMERS: usize = 6;
static WATERMARK_SAVED_BYTES: [AtomicU64; WATERMARK_CONSUMERS] =
    [const { AtomicU64::new(0) }; WATERMARK_CONSUMERS];
static WATERMARK_TRIM_ENTRIES: AtomicU64 = AtomicU64::new(0);
static WATERMARK_LOW_ENTRIES: AtomicU64 = AtomicU64::new(0);
static WATERMARK_LAST_LOGGED_MB: AtomicU64 = AtomicU64::new(0);

/// Lock-free high pressure watermark (`true` when `XIAOHU_VRAM_WATERMARKS=1` and
/// local VRAM is at/over `target` with 256 MiB exit hysteresis). Returns `false`
/// immediately when `XIAOHU_VRAM_WATERMARKS` is off.
#[inline(always)]
pub(crate) fn trim_pressure() -> bool {
    crate::perf_flags::vram_watermarks() && TRIM_PRESSURE.load(Relaxed)
}

/// Lock-free early low-reserve watermark (`true` when `XIAOHU_VRAM_WATERMARKS=1`
/// and local headroom is `< 1024 MiB` with `1280 MiB` exit hysteresis, or
/// whenever `trim_pressure` is active). Returns `false` immediately when off.
#[inline(always)]
pub(crate) fn low_reserve() -> bool {
    crate::perf_flags::vram_watermarks() && LOW_RESERVE.load(Relaxed)
}

/// Raw lock-free `trim_pressure` state independent of `XIAOHU_VRAM_WATERMARKS`,
/// for independent opt-in switches such as `XIAOHU_FG_COMPACT` and `XIAOHU_HEAP_GROW_AHEAD`.
#[inline(always)]
pub(crate) fn trim_pressure_raw() -> bool {
    TRIM_PRESSURE.load(Relaxed)
}

/// Raw lock-free `low_reserve` state independent of `XIAOHU_VRAM_WATERMARKS`,
/// for independent opt-in switches such as `XIAOHU_HEAP_GROW_AHEAD`.
#[inline(always)]
pub(crate) fn low_reserve_raw() -> bool {
    LOW_RESERVE.load(Relaxed)
}

/// Records `bytes` reclaimed by `consumer` under `XIAOHU_VRAM_WATERMARKS` and
/// logs a summary line each time cumulative savings cross another 16 MiB step.
pub(crate) fn note_watermark_saved(consumer: WatermarkConsumer, bytes: u64) {
    if bytes == 0 || !crate::perf_flags::vram_watermarks() {
        return;
    }
    WATERMARK_SAVED_BYTES[consumer as usize].fetch_add(bytes, Relaxed);
    let total = watermark_total_saved_bytes();
    let total_mb = total >> 20;
    let prev_mb = WATERMARK_LAST_LOGGED_MB.load(Relaxed);
    if total_mb >= prev_mb.saturating_add(16)
        && WATERMARK_LAST_LOGGED_MB
            .compare_exchange(prev_mb, total_mb, Relaxed, Relaxed)
            .is_ok()
    {
        tracing::info!(
            saved_mb = total_mb,
            staging_mb = WATERMARK_SAVED_BYTES[WatermarkConsumer::Staging as usize].load(Relaxed) >> 20,
            mips_mb = WATERMARK_SAVED_BYTES[WatermarkConsumer::Mips as usize].load(Relaxed) >> 20,
            sparse_mb = WATERMARK_SAVED_BYTES[WatermarkConsumer::Sparse as usize].load(Relaxed) >> 20,
            heaps_mb = WATERMARK_SAVED_BYTES[WatermarkConsumer::Heaps as usize].load(Relaxed) >> 20,
            fg_mb = WATERMARK_SAVED_BYTES[WatermarkConsumer::FrameGen as usize].load(Relaxed) >> 20,
            other_mb = WATERMARK_SAVED_BYTES[WatermarkConsumer::Other as usize].load(Relaxed) >> 20,
            "vram watermarks: reclaimed memory under pressure (XIAOHU_VRAM_WATERMARKS)"
        );
    }
}

fn watermark_total_saved_bytes() -> u64 {
    WATERMARK_SAVED_BYTES
        .iter()
        .map(|a| a.load(Relaxed))
        .fold(0u64, u64::saturating_add)
}

fn publish_watermarks(
    wm: &mut Watermarks,
    figures: Option<Figures>,
    tight: bool,
) -> Option<(WatermarkState, WatermarkState)> {
    let prev = wm.state;
    let next = wm.step(figures, tight);
    TRIM_PRESSURE.store(next.trim_pressure, Ordering::Release);
    LOW_RESERVE.store(next.low_reserve, Ordering::Release);
    if next != prev {
        if next.trim_pressure && !prev.trim_pressure {
            WATERMARK_TRIM_ENTRIES.fetch_add(1, Relaxed);
        }
        if next.low_reserve && !prev.low_reserve {
            WATERMARK_LOW_ENTRIES.fetch_add(1, Relaxed);
        }
        Some((prev, next))
    } else {
        None
    }
}

fn log_watermark_transition(
    figures: Option<Figures>,
    prev: WatermarkState,
    next: WatermarkState,
) {
    if !crate::perf_flags::vram_watermarks() {
        return;
    }
    let (used_mb, budget_mb, target_mb, headroom_mb) = figures.map_or((0, 0, 0, 0), |f| {
        (
            f.used >> 20,
            f.budget >> 20,
            f.target() >> 20,
            f.budget.saturating_sub(f.used) >> 20,
        )
    });
    tracing::info!(
        trim_pressure = next.trim_pressure,
        low_reserve = next.low_reserve,
        prev_trim_pressure = prev.trim_pressure,
        prev_low_reserve = prev.low_reserve,
        used_mb,
        budget_mb,
        target_mb,
        headroom_mb,
        saved_mb = watermark_total_saved_bytes() >> 20,
        "vram watermarks: pressure state changed (XIAOHU_VRAM_WATERMARKS)"
    );
}

fn watermark_status_line() -> String {
    if !crate::perf_flags::vram_watermarks() {
        return String::new();
    }
    let total_mb = watermark_total_saved_bytes() >> 20;
    format!(
        "; vram watermarks: trim={}, low_reserve={}, entries={}/{}, saved {} MB (staging {}, mips {}, sparse {}, heaps {}, fg {}, other {})",
        TRIM_PRESSURE.load(Relaxed),
        LOW_RESERVE.load(Relaxed),
        WATERMARK_TRIM_ENTRIES.load(Relaxed),
        WATERMARK_LOW_ENTRIES.load(Relaxed),
        total_mb,
        WATERMARK_SAVED_BYTES[WatermarkConsumer::Staging as usize].load(Relaxed) >> 20,
        WATERMARK_SAVED_BYTES[WatermarkConsumer::Mips as usize].load(Relaxed) >> 20,
        WATERMARK_SAVED_BYTES[WatermarkConsumer::Sparse as usize].load(Relaxed) >> 20,
        WATERMARK_SAVED_BYTES[WatermarkConsumer::Heaps as usize].load(Relaxed) >> 20,
        WATERMARK_SAVED_BYTES[WatermarkConsumer::FrameGen as usize].load(Relaxed) >> 20,
        WATERMARK_SAVED_BYTES[WatermarkConsumer::Other as usize].load(Relaxed) >> 20,
    )
}

/// Subtracts `before` from `placed` saturating at zero so bytes placed while an
/// async DXGI `QueryVideoMemoryInfo` was in flight are never lost.
#[cfg(test)]
fn subtract_placed_since(placed: &AtomicU64, before: u64) {
    let _ = placed.fetch_update(Relaxed, Relaxed, |cur| Some(cur.saturating_sub(before)));
}

struct BudgetWake {
    dirty: bool,
    frame: u64,
}

struct BudgetWorker {
    state: Mutex<BudgetWake>,
    wake: Condvar,
}

static BUDGET_POKE_PENDING: AtomicBool = AtomicBool::new(false);

fn budget_worker() -> Option<&'static BudgetWorker> {
    static WORKER: OnceLock<Option<&'static BudgetWorker>> = OnceLock::new();
    *WORKER.get_or_init(|| {
        let worker: &'static BudgetWorker = Box::leak(Box::new(BudgetWorker {
            state: Mutex::new(BudgetWake { dirty: false, frame: 0 }),
            wake: Condvar::new(),
        }));
        match std::thread::Builder::new()
            .name("xiaohu-budget".to_owned())
            .spawn(move || budget_worker_loop(worker))
        {
            Ok(_) => Some(worker),
            Err(e) => {
                tracing::warn!(error = %e, "card memory: failed to spawn async budget worker; using sync look");
                None
            }
        }
    })
}

/// Return a fresh look to the caller that had to do the worker's job.
fn poke_budget_worker<T>(
    frame: u64,
    pending: &AtomicBool,
    worker: impl FnOnce() -> Option<&'static BudgetWorker>,
    sync: impl FnOnce() -> T,
) -> Option<T> {
    if pending.swap(true, Ordering::AcqRel) {
        return None;
    }
    let Some(worker) = worker() else {
        let look = sync();
        pending.store(false, Ordering::Release);
        return Some(look);
    };
    let mut s = worker.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    s.frame = frame;
    s.dirty = true;
    worker.wake.notify_one();
    None
}

fn budget_worker_loop(worker: &'static BudgetWorker) {
    loop {
        let frame = {
            let mut s = worker.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            while !s.dirty {
                s = worker.wake.wait(s).unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            s.dirty = false;
            s.frame
        };
        if let Some(host) = crate::host::host_if_initialized() {
            refresh_look_unlocked(host, frame, true);
            crate::vram_governor::tick();
        }
        BUDGET_POKE_PENDING.store(false, Ordering::Release);
    }
}

/// Runs DXGI `QueryVideoMemoryInfo`, low-cadence `GlobalMemoryStatusEx`, and
/// `texheap::bytes()` completely OUTSIDE `LOOK` mutex, then publishes the result
/// under a brief lock.
fn refresh_look_unlocked(host: &crate::host::Host, frame: u64, background: bool) -> (Option<Snapshot>, u64, u64, u64, u64) {
    let _zone = xiaohu_tracy::zone!("cardmem: look");
    let now = Instant::now();
    let placed_before = PLACED_SINCE.load(Acquire);
    let (need_commit_check, cached_avail) = {
        let l = LOOK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let need = l
            .pressure_checked
            .is_none_or(|at| now.saturating_duration_since(at) >= PRESSURE_CHECK_INTERVAL);
        (need, l.avail_page_file)
    };
    let (avail_page_file, sample, raw, heaps, taken) = {
        let _hitch = if background {
            crate::hitch::PagingSub::BudgetBg.enter()
        } else {
            crate::hitch::PagingSub::Budget.enter()
        };
        let avail = if need_commit_check { query_avail_page_file() } else { cached_avail };
        let sample = crate::admission::begin_sample();
        let raw = host.video_memory();
        crate::pager::sample_local_budget(raw);
        let [heaps, taken] = crate::texheap::bytes().unwrap_or_default();
        (avail, sample, raw, heaps, taken)
    };
    let uma = host.uma_classification();
    let asked = ASKED.load(Relaxed);
    let mut l = LOOK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    l.end_sample(sample, raw.is_some());
    if need_commit_check {
        l.avail_page_file = avail_page_file;
        l.pressure_checked = Some(now);
    }
    let (shared_budget, shared_used) = match raw {
        Some([raw_system, used, sb, su]) => {
            let system = l.smoother.push(raw_system);
            l.figures = Some(Snapshot::from_video_memory([system, used, sb, su], asked, uma));
            (sb, su)
        }
        None => {
            l.figures = None;
            (0, 0)
        }
    };
    publish_last_local(l.figures.map(|s| s.local));
    l.shared_budget = shared_budget;
    l.shared_used = shared_used;
    let tight = is_shared_or_commit_tight(shared_budget, shared_used, l.avail_page_file);
    let was_tight = TIGHT.swap(tight, Relaxed);
    let avail_commit_mb = l.avail_page_file.unwrap_or(0) >> 20;
    l.heaps = heaps;
    let figs = l.figures.map(|s| s.local);
    let pending_card = crate::admission::pending_bytes(crate::hostmem::Place::Card);
    l.room_look = publish_room(
        &ROOM_LOOK,
        figs.map(|f| pool_room(f, pending_card, heaps.saturating_sub(taken))),
    );
    let commit = crate::commit_pressure::measured();
    publish_room(
        &PAUSE_ROOM_LOOK,
        l.figures.map(|s| pause_room_of(s, pending_card, heaps.saturating_sub(taken), commit)),
    );
    OVER_TARGET_CACHED.store(over_target_from_figures(figs), Ordering::Release);
    let wm_change = publish_watermarks(&mut l.watermarks, figs, tight);
    l.placed_look = advance_placed_word_carrying_delta(&PLACED_SINCE, placed_before);
    (l.frame, l.at) = (frame, Some(now));
    add(LOOKS, 1);
    if figs.is_some_and(Figures::over_target) {
        add(LOOKS_OVER, 1);
    }
    let out = (l.figures, l.heaps, l.placed_look, l.room_look, l.sample_gen);
    drop(l);
    // Said with the look let go: a warning can wait for the disk, this one comes
    // when Windows is paging, and every thread that asks for the card's figures
    // would stand behind it.
    if tight && !was_tight {
        tracing::warn!(
            shared_used_mb = shared_used >> 20,
            shared_budget_mb = shared_budget >> 20,
            avail_commit_mb,
            "card memory: shared GPU or OS commit tight; tightening VRAM trims before 0x8007000E"
        );
    } else if !tight && was_tight {
        tracing::info!(
            shared_used_mb = shared_used >> 20,
            shared_budget_mb = shared_budget >> 20,
            avail_commit_mb,
            "card memory: shared GPU and OS commit pressure cleared"
        );
    }
    vram_reserve_look(host, figs);
    if crate::vram_stock::enabled() {
        let idle = crate::mips::kept_bytes_atomic().saturating_add(crate::texheap::empty_bytes());
        crate::vram_stock::sample(raw, asked, uma, idle);
    }
    if crate::texheap::keep_empty_enabled() {
        let cap = spare_bytes(out.0, crate::texheap::empty_bytes())
            .min(crate::vram_stock::spare_pool_limit());
        crate::texheap::keep_empty(cap);
    }
    if let Some((prev, next)) = wm_change {
        log_watermark_transition(figs, prev, next);
    }
    out
}

/// The frame's sample, heap bytes and placement generation at that look.
/// The system is asked at the first call of a frame
/// (and after [`HELD`] where none begins). `None`: the system reports none,
/// or no host is made yet (the frame line's telemetry asks too, and must
/// not make one).
fn look_state() -> (Option<Snapshot>, u64, u64, u64, u64) {
    // Before the look is kept: a later caller with a host gets its own.
    let Some(host) = crate::host::host_if_initialized() else {
        return (
            None,
            0,
            (PLACED_SINCE.load_acquire() >> PLACED_UNITS_BITS) & PLACED_LOOK_MASK,
            0,
            crate::admission::sample_gen(),
        );
    };
    let frame = crate::frame::current();
    if crate::perf_flags::async_paging() {
        let cached = {
            let l = LOOK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            l.at.map(|at| (l.figures, l.heaps, l.placed_look, l.room_look, l.sample_gen, at.elapsed() >= HELD))
        };
        if let Some((figures, heaps, placed_look, room_look, sample_gen, stale)) = cached {
            if stale
                && let Some(fresh) = poke_budget_worker(frame, &BUDGET_POKE_PENDING, budget_worker, || {
                    refresh_look_unlocked(host, frame, false)
                })
            {
                return fresh;
            }
            return (figures, heaps, placed_look, room_look, sample_gen);
        }
        // First look at startup: seed synchronously once so startup policies see live budget.
        return refresh_look_unlocked(host, frame, false);
    }
    let mut l = LOOK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if l.at.is_some_and(|at| l.frame == frame && at.elapsed() < HELD) {
        return (l.figures, l.heaps, l.placed_look, l.room_look, l.sample_gen);
    }
    let _zone = xiaohu_tracy::zone!("cardmem: look");
    let _hitch = crate::hitch::PagingSub::Budget.enter();
    let asked = ASKED.load(Relaxed);
    let now = Instant::now();
    if l.pressure_checked
        .is_none_or(|at| now.saturating_duration_since(at) >= PRESSURE_CHECK_INTERVAL)
    {
        l.avail_page_file = query_avail_page_file();
        l.pressure_checked = Some(now);
    }
    let sample = crate::admission::begin_sample();
    let raw = host.video_memory();
    l.end_sample(sample, raw.is_some());
    let uma = host.uma_classification();
    crate::pager::sample_local_budget(raw);
    let (shared_budget, shared_used) = match raw {
        Some([raw_system, used, sb, su]) => {
            let system = l.smoother.push(raw_system);
            l.figures = Some(Snapshot::from_video_memory([system, used, sb, su], asked, uma));
            (sb, su)
        }
        None => {
            l.figures = None;
            (0, 0)
        }
    };
    publish_last_local(l.figures.map(|s| s.local));
    l.shared_budget = shared_budget;
    l.shared_used = shared_used;
    let tight = is_shared_or_commit_tight(shared_budget, shared_used, l.avail_page_file);
    let was_tight = TIGHT.swap(tight, Relaxed);
    if tight && !was_tight {
        tracing::warn!(
            shared_used_mb = shared_used >> 20,
            shared_budget_mb = shared_budget >> 20,
            avail_commit_mb = l.avail_page_file.unwrap_or(0) >> 20,
            "card memory: shared GPU or OS commit tight; tightening VRAM trims before 0x8007000E"
        );
    } else if !tight && was_tight {
        tracing::info!(
            shared_used_mb = shared_used >> 20,
            shared_budget_mb = shared_budget >> 20,
            avail_commit_mb = l.avail_page_file.unwrap_or(0) >> 20,
            "card memory: shared GPU and OS commit pressure cleared"
        );
    }
    let [heaps, taken] = crate::texheap::bytes().unwrap_or_default();
    l.heaps = heaps;
    let figs = l.figures.map(|s| s.local);
    let pending_card = crate::admission::pending_bytes(crate::hostmem::Place::Card);
    l.room_look = publish_room(
        &ROOM_LOOK,
        figs.map(|f| pool_room(f, pending_card, heaps.saturating_sub(taken))),
    );
    let commit = crate::commit_pressure::measured();
    publish_room(
        &PAUSE_ROOM_LOOK,
        l.figures.map(|s| pause_room_of(s, pending_card, heaps.saturating_sub(taken), commit)),
    );
    OVER_TARGET_CACHED.store(over_target_from_figures(figs), Ordering::Release);
    let wm_change = publish_watermarks(&mut l.watermarks, figs, tight);
    l.placed_look = reset_placed_word(&PLACED_SINCE);
    (l.frame, l.at) = (frame, Some(now));
    add(LOOKS, 1);
    if figs.is_some_and(Figures::over_target) {
        add(LOOKS_OVER, 1);
    }
    let out = (l.figures, l.heaps, l.placed_look, l.room_look, l.sample_gen);
    drop(l);
    vram_reserve_look(host, figs);
    if crate::vram_stock::enabled() {
        let idle = crate::mips::kept_bytes_atomic().saturating_add(crate::texheap::empty_bytes());
        crate::vram_stock::sample(raw, asked, uma, idle);
    }
    if crate::texheap::keep_empty_enabled() {
        let cap = spare_bytes(out.0, crate::texheap::empty_bytes())
            .min(crate::vram_stock::spare_pool_limit());
        crate::texheap::keep_empty(cap);
    }
    if let Some((prev, next)) = wm_change {
        log_watermark_transition(figs, prev, next);
    }
    out
}

/// The most bytes of empty heaps the streamed textures' pools keep
/// together, however much room the card has.
pub(crate) const SPARE_MOST: u64 = 1 << 30;
/// The bytes of empty heaps the pools keep together however tight the card
/// is: the two 64 MiB heaps emptied last (128 MiB).
pub(crate) const SPARE_LEAST: u64 = 2 * crate::texheap::BLOCK;

/// The ceiling in bytes for empty heaps across the streamed texture pools:
/// half the room under the target, between [`SPARE_LEAST`] and [`SPARE_MOST`].
/// With no figures, use [`SPARE_LEAST`]. Exclude the `kept` empty heaps
/// from normal use so they do not shrink their own allowance. The other
/// half of the room is for textures to come.
///
/// With shared memory tight, the ceiling drops directly to the minimum
/// at 75% sampled local use (including kept heaps). Below that point the
/// normal allowance still applies. [`crate::texheap::keep_empty`] records
/// the ceiling on every adapter. It always enforces it on Intel and on all
/// vendors when commit pressure is `Tight` or `Critical`.
pub(crate) fn spare_bytes(figures: Option<Snapshot>, kept: u64) -> u64 {
    let room = figures.map_or(0, |s| {
        if s.spill_pressure() {
            return 0;
        }
        let f = s.local;
        f.target().saturating_sub(f.used.saturating_sub(kept))
    });
    (room / 2).clamp(SPARE_LEAST, SPARE_MOST)
}

/// Both DXGI segments from the same look, if the system reported them.
pub(crate) fn snapshot() -> Option<Snapshot> {
    look_state().0
}

/// The card's memory as the layer goes by it this frame; `None`: the
/// system reports no figures.
pub(crate) fn figures() -> Option<Figures> {
    snapshot().map(|s| s.local)
}

/// `figures`, if they tell how large the card is. A budget of 0 (the system's
/// first answers may be that, [`BudgetSmoother`]) does not: what is decided by
/// the budget for the whole run waits for one.
fn sized(figures: Option<Figures>) -> Option<Figures> {
    figures.filter(|f| f.budget != 0)
}

fn figures_with_look() -> (Option<Snapshot>, u64) {
    let (figures, _, placed_look, _, _) = look_state();
    (figures, placed_look)
}

fn figures_with_looks() -> (Option<Snapshot>, u64, u64) {
    let (figures, _, placed_look, _, sample_gen) = look_state();
    (figures, placed_look, sample_gen)
}

/// The figures and the room-look count published by the same look in [`room`],
/// even when the system stopped reporting a budget.
pub(crate) fn figures_with_room_look() -> (Option<Figures>, u64) {
    let (figures, _, _, room_look, _) = look_state();
    (figures.map(|s| s.local), room_look)
}

/// Last published local VRAM usage and budget bytes (`LAST_LOCAL_BUDGET == u64::MAX`
/// before any sample or when DXGI reported no figures). Lock-free snapshot for
/// [`crate::hitch_light`].
static LAST_LOCAL_USED: AtomicU64 = AtomicU64::new(0);
static LAST_LOCAL_BUDGET: AtomicU64 = AtomicU64::new(u64::MAX);

fn publish_last_local(figs: Option<Figures>) {
    match figs {
        Some(f) => {
            LAST_LOCAL_USED.store(f.used, Relaxed);
            LAST_LOCAL_BUDGET.store(f.budget, Relaxed);
        }
        None => {
            LAST_LOCAL_BUDGET.store(u64::MAX, Relaxed);
        }
    }
}

/// Last sampled local card memory `(used_bytes, budget_bytes)` without locking
/// `LOOK` or calling DXGI.
pub fn last_used_and_budget() -> Option<(u64, u64)> {
    let budget = LAST_LOCAL_BUDGET.load(Relaxed);
    if budget == u64::MAX {
        return None;
    }
    Some((LAST_LOCAL_USED.load(Relaxed), budget))
}

/// Last available sample for logging. Calling look here could refresh the
/// budget and reset the allocation counters just to produce a report.
pub(crate) fn last_figures() -> Option<Figures> {
    LOOK.try_lock().ok()?.figures.map(|s| s.local)
}

/// A card under this much memory of its own is a small one: the automatic
/// stream budget (`crate::pager`) and the card's memory reservation
/// ([`vram_reserve_for`]) apply under it. 4, 6 and 8 GB cards, and a 10 GB
/// card that reports a little under 10 GiB; not 12 GB cards and larger.
pub(crate) const SMALL_CARD: u64 = 10 << 30;

/// The card's memory a small card is told by: the card's own (`adapter`,
/// `DedicatedVideoMemory`), or the launch's budget (`asked`, `--card-budget`,
/// 0 for none) where that is lower or the card's is not known (0).
fn card_memory_of(adapter: u64, asked: u64) -> u64 {
    if asked != 0 && (adapter == 0 || asked < adapter) { asked } else { adapter }
}

/// `XIAOHU_VRAM_RESERVE`: whether the process asks the system to keep its
/// card memory, up to the layer's budget, as its own
/// (`IDXGIAdapter3::SetVideoMemoryReservation`, `Host::reserve_video_memory`).
/// Memory under the reservation is the last the system moves to the PC's
/// memory when others want the card. On 8 GB cards one spike past the budget
/// left frames 30-50% slower until the title was started again, with the use
/// back under the budget: the system had moved memory of ours off the card
/// and did not bring it back. Nothing of the picture, the pipelines or the
/// layer's budgets changes. Settled once, at the first look with a host.
///
/// Opt-in ([`vram_reserve_for`]): the reservation is a hint for the process's
/// least working set, so the system demotes other programs (the desktop
/// included) first. Off by default.
fn vram_reserve_on(host: &crate::host::Host) -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let memory = card_memory_of(host.adapter_memory(), ASKED.load(Relaxed));
        let uma = host.uma_classification();
        let asked = xiaohu_core::switch::asked_either("XIAOHU_VRAM_RESERVE", "VICTORY_VRAM_RESERVE");
        let on = vram_reserve_for(asked, uma, memory);
        tracing::debug!(
            on,
            card_mb = memory >> 20,
            integrated = ?uma,
            asked = ?asked,
            "card memory: reservation of the card's memory for this process (XIAOHU_VRAM_RESERVE=1, opt-in, on \
             discrete cards under {} MB of their own or of --card-budget)",
            SMALL_CARD >> 20
        );
        on
    })
}

/// Whether the reservation is made, with `XIAOHU_VRAM_RESERVE` `asked`,
/// on a card whose memory is the PC's or not (`uma`) and with `memory` bytes
/// of its own or of the launch's lower budget ([`card_memory_of`]; 0: not
/// known). Off unless asked (`1`), and then only on a known discrete card
/// (`Some(false)`) under [`SMALL_CARD`]: never on an integrated GPU
/// (`Some(true)`), whose memory is the PC's, nor where that is not known.
/// Unset and `0`: off.
fn vram_reserve_for(asked: Option<bool>, uma: Option<bool>, memory: u64) -> bool {
    asked == Some(true) && uma == Some(false) && memory != 0 && memory < SMALL_CARD
}

/// How often the reservation is looked at ([`vram_reserve_look`]) at most.
const VRAM_RESERVE_EVERY: Duration = Duration::from_secs(1);
/// The change that sets the reservation again ([`vram_reserve_due`]).
const VRAM_RESERVE_STEP: u64 = 32 << 20;
/// Refusals in a row after which the reservation is not asked again.
const VRAM_RESERVE_TRIES: u32 = 5;

/// What to reserve: the layer's `budget` ([`Figures::budget`], the system's
/// or `--card-budget` where lower), at most what the system says can be
/// reserved (`AvailableForReservation` is the maximum total, not additional
/// headroom). `CurrentReservation` is reported separately.
fn vram_reserve_target(available: u64, budget: u64) -> u64 {
    available.min(budget)
}

/// Whether the reservation is set again for `target`: none set yet (`set`),
/// the target moved by [`VRAM_RESERVE_STEP`] since it was set, or what the
/// system holds (`current`) differs from the target by more than that much in
/// either direction. A target of 0 (nothing can be reserved now) gives back a
/// reservation this layer set (`SetVideoMemoryReservation(0)`), and is a
/// no-op when it never set one.
fn vram_reserve_due(target: u64, set: Option<u64>, current: u64) -> bool {
    if target == 0 {
        return set.is_some_and(|s| s != 0) || (set.is_some() && current != 0);
    }
    set.is_none_or(|s| s.abs_diff(target) >= VRAM_RESERVE_STEP)
        || current.abs_diff(target) > VRAM_RESERVE_STEP
}

/// The line of a reservation of `target` bytes set: what the system then
/// holds (`now`), what it could reserve, the layer's and the system's
/// budgets, and what was held before.
fn vram_reserve_line(target: u64, now: u64, available: u64, budget: u64, system: u64, before: u64) -> String {
    format!(
        "card memory: {} MB of the card's own reserved for this process (XIAOHU_VRAM_RESERVE): asked {} MB, the system \
         could reserve {} MB, budget {} MB (the system's {} MB), held before {} MB",
        now >> 20,
        target >> 20,
        available >> 20,
        budget >> 20,
        system >> 20,
        before >> 20
    )
}

/// The reservation's state ([`vram_reserve_look`]).
struct VramReserve {
    /// The last look at it.
    at: Option<Instant>,
    /// What was last set.
    set: Option<u64>,
    /// Refusals in a row.
    refused: u32,
    /// Whether the info line was said.
    said: bool,
    /// Whether a look has claimed the next ask ([`vram_reserve_claim`]) and
    /// not yet settled it, with the lock let go.
    out: bool,
}

static VRAM_RESERVE: Mutex<VramReserve> =
    Mutex::new(VramReserve { at: None, set: None, refused: 0, said: false, out: false });

/// What a claimed look found once the lock was let go
/// ([`vram_reserve_settle`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VramReserveOutcome {
    /// Nothing was asked of the system.
    Untouched,
    /// The system set this reservation.
    Set(u64),
    /// The system refused.
    Refused,
}

/// Claims the next ask under the lock. `None` while another look holds the
/// claim, after [`VRAM_RESERVE_TRIES`] refusals in a row, or within
/// [`VRAM_RESERVE_EVERY`] of the last claim; else the reservation last set,
/// with the claim held until [`vram_reserve_settle`].
fn vram_reserve_claim(r: &mut VramReserve, now: Instant) -> Option<Option<u64>> {
    if r.out
        || r.refused >= VRAM_RESERVE_TRIES
        || r.at.is_some_and(|at| now.saturating_duration_since(at) < VRAM_RESERVE_EVERY)
    {
        return None;
    }
    (r.at, r.out) = (Some(now), true);
    Some(r.set)
}

/// Publishes a claimed look's `outcome` and lets the claim go. Returns
/// whether a set is the first to be said, and the refusals in a row.
fn vram_reserve_settle(r: &mut VramReserve, outcome: VramReserveOutcome) -> (bool, u32) {
    r.out = false;
    let mut first = false;
    match outcome {
        VramReserveOutcome::Untouched => {}
        VramReserveOutcome::Set(target) => {
            first = !r.said;
            (r.set, r.refused, r.said) = (Some(target), 0, true);
        }
        VramReserveOutcome::Refused => r.refused += 1,
    }
    (first, r.refused)
}

/// The reservation ([`vram_reserve_on`]) at a look with these `figures`,
/// after the look's lock is let go; a caller that finds another in it goes
/// on. At most once every [`VRAM_RESERVE_EVERY`]. The first reservation set
/// is said at info, later changes at debug; the first refusal at warn.
fn vram_reserve_look(host: &crate::host::Host, figures: Option<Figures>) {
    let Some(f) = figures else { return };
    if !vram_reserve_on(host) {
        return;
    }
    let set = {
        let mut r = match VRAM_RESERVE.try_lock() {
            Ok(r) => r,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return,
        };
        match vram_reserve_claim(&mut r, Instant::now()) {
            Some(set) => set,
            None => return,
        }
    };
    // The lock is let go before every call into DXGI;
    // the claim keeps another look from asking while this one is out.
    let mut asked = None;
    let outcome = match host.video_memory_groups() {
        Some([[_, _, available, current], _]) => {
            let target = vram_reserve_target(available, f.budget);
            if vram_reserve_due(target, set, current) {
                let result = host
                    .reserve_video_memory(target)
                    .map(|()| host.video_memory_groups().map_or(target, |[own, _]| own[3]));
                let outcome = match result {
                    Ok(_) => VramReserveOutcome::Set(target),
                    Err(_) => VramReserveOutcome::Refused,
                };
                asked = Some((target, available, current, result));
                outcome
            } else {
                VramReserveOutcome::Untouched
            }
        }
        None => VramReserveOutcome::Untouched,
    };
    let (first, refused) = {
        let mut r = VRAM_RESERVE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        vram_reserve_settle(&mut r, outcome)
    };
    let Some((target, available, current, result)) = asked else { return };
    match result {
        Ok(now) => {
            let line = vram_reserve_line(target, now, available, f.budget, f.system, current);
            if first {
                tracing::info!("{line}");
            } else {
                tracing::debug!("{line}");
            }
        }
        Err(e) => {
            let message = format!(
                "card memory: the system refused to reserve {} MB of the card's own ({e}; it could reserve {} MB, {} MB \
                 held), {} of {VRAM_RESERVE_TRIES} tries",
                target >> 20,
                available >> 20,
                current >> 20,
                refused
            );
            if refused == 1 {
                tracing::warn!("{message}");
            } else {
                tracing::debug!("{message}");
            }
        }
    }
}

/// Latest DXGI local + shared memory snapshot for [`crate::vram_governor`],
/// reusing the figures already sampled by [`look_state`] (respecting `--card-budget`
/// and `XIAOHU_SIMULATE_VRAM_MB`).
pub(crate) fn governor_snapshot() -> Option<crate::vram_governor::Sample> {
    let l = LOOK.try_lock().ok()?;
    let f = l.figures?.local;
    Some(crate::vram_governor::Sample {
        budget: f.budget,
        used: f.used,
        shared_budget: l.shared_budget,
        shared_used: l.shared_used,
    })
}

/// The texture detail the player asked for (`xiaohu_game` `settings.rs`
/// `Target::TextureDetail`): how many levels below the title's choice every
/// streamed texture is asked for, 0 to 2. The title's own band choice is
/// replaced whole by one that takes this many bands off its answer
/// (`apps/xiaohu` `hooks.rs` `stream_band`); the title then drops the
/// levels through its own jobs and sets its own views. Textures loaded
/// whole with their resource have no bands and keep every level.
static TEXTURE_DROP: AtomicU64 = AtomicU64::new(0);

/// Whether the title's band choice is the layer's (`stream_band` placed).
static TEXTURE_DROP_PLACED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The player's texture detail: `levels` below the title's choice.
pub fn ask_texture_drop(levels: u32) {
    let levels = levels.min(MOST_TEXTURE_DROP);
    if TEXTURE_DROP.swap(u64::from(levels), Relaxed) != u64::from(levels) {
        tracing::info!("card memory: streamed textures {levels} levels below the title's choice");
    }
}

/// The most levels [`ask_texture_drop`] takes: the bands are four, and the
/// coarsest stays.
const MOST_TEXTURE_DROP: u32 = 2;

/// The levels below the title's choice; read at every band the title
/// chooses.
pub fn texture_drop() -> u32 {
    let asked = TEXTURE_DROP.load(Relaxed) as u32;
    // (Off, the usual case, it asks for no time.)
    texture_swing().map_or(asked, |ms| swung(asked, ms, crate::host::now_ms()))
}

/// `XIAOHU_TEST_TEXTURE_SWING`'s period in ms, read once; none: off.
pub(crate) fn texture_swing() -> Option<u64> {
    static SWING_MS: OnceLock<Option<u64>> = OnceLock::new();
    *SWING_MS.get_or_init(|| {
        let period = swing_ms(std::env::var("XIAOHU_TEST_TEXTURE_SWING").ok().as_deref());
        if let Some(ms) = period {
            tracing::warn!("test: the texture detail goes down and up again every {} s (XIAOHU_TEST_TEXTURE_SWING)", ms / 1000);
        }
        period
    })
}

/// `XIAOHU_TEST_TEXTURE_SWING=<seconds>`, 1 to 600, for the bench: the texture
/// detail goes to the lowest and back to the player's by turns, so that the
/// title streams its textures out and in again, thousands at a time, with the
/// player standing still. No bench route lands a tenth of what a drive through
/// the city does.
fn swing_ms(value: Option<&str>) -> Option<u64> {
    let seconds: u64 = value?.trim().parse().ok()?;
    (1..=600).contains(&seconds).then_some(seconds * 1000)
}

/// The levels to drop at `now_ms`: the player's `asked` in one period, the
/// most in the next.
fn swung(asked: u32, period_ms: u64, now_ms: u64) -> u32 {
    if now_ms / period_ms % 2 == 1 { MOST_TEXTURE_DROP } else { asked }
}

#[cfg(test)]
#[test]
fn the_test_swing_takes_the_detail_down_and_gives_the_players_back() {
    assert_eq!([None, Some(""), Some("0"), Some("601"), Some("x")].map(swing_ms), [None; 5]);
    assert_eq!(swing_ms(Some(" 6 ")), Some(6_000));
    let at = |ms| swung(1, 6_000, ms);
    assert_eq!([at(0), at(5_999)], [1, 1], "the player's own");
    assert_eq!([at(6_000), at(11_999)], [MOST_TEXTURE_DROP; 2]);
    assert_eq!(at(12_000), 1);
}

/// The levels below the title's choice for a texture the title put in
/// `band` (0 the coarsest, 3 the finest and nearest): the player's texture
/// detail, or the streaming pressure's where that asks for more
/// ([`Pressure`]). Called at every band the title chooses; the pressure is
/// stepped by the frame ([`pressure_tick`]), not here: the title chooses
/// bands only when it looks at a texture again, which may be seldom.
pub fn band_drop(band: u32) -> u32 {
    BAND_CALLS.fetch_add(1, Relaxed);
    let level = PRESSURE_LEVEL.load(Relaxed) as u32;
    let drop = if crate::perf_flags::cardmem_fast_lower() {
        adaptive_drop_fast(level, band)
    } else {
        adaptive_drop(level, band)
    };
    texture_drop().max(drop)
}

/// Bands chosen since the start, for the pressure's periodic line.
static BAND_CALLS: AtomicU64 = AtomicU64::new(0);

/// The levels the streaming pressure `level` takes off a texture in `band`:
/// the farthest bands first, the nearest last, so what is in front of the
/// camera keeps its detail longest.
///
/// | level | bands 0-1 (far) | band 2 | band 3 (near) |
/// |-------|-----------------|--------|---------------|
/// | 0     | 0               | 0      | 0             |
/// | 1     | 1               | 0      | 0             |
/// | 2     | 1               | 1      | 0             |
/// | 3     | 2               | 1      | 1             |
/// | 4     | 2               | 2      | 2             |
pub(crate) fn adaptive_drop(level: u32, band: u32) -> u32 {
    let far = band <= 1;
    match level {
        0 => 0,
        1 => u32::from(far),
        2 => u32::from(band <= 2),
        3 => 1 + u32::from(far),
        _ => MOST_TEXTURE_DROP,
    }
}

/// Smoother per-band drop table for `XIAOHU_CARDMEM_FAST_LOWER`: each pressure
/// step changes every band by at most 1 mip, keeping the nearest band (3)
/// untouched through level 2 and reserving a 2-mip near-band drop for
/// emergency level 4. The `stream_band` hook applies saturating subtraction at
/// band 0.
pub(crate) fn adaptive_drop_fast(level: u32, band: u32) -> u32 {
    const TABLE: [[u32; 4]; MOST_PRESSURE as usize + 1] = [
        [0, 0, 0, 0],
        [1, 1, 0, 0],
        [2, 1, 1, 0],
        [3, 2, 1, 1],
        [3, 2, 2, 2],
    ];
    TABLE[level.min(MOST_PRESSURE) as usize][band.min(3) as usize]
}

/// The streaming pressure: how far the streamed textures are thinned below
/// the title's choice, by distance ([`adaptive_drop`]), so the title's
/// streamed pool and the card hold what is near and needed now.
///
/// The title's streaming is sized for a console's memory. On a small card
/// its pool fills, and the title then retries the loads refused at the
/// pool's budget without end: tens of millions of refusals a minute, each
/// under its pager's lock, the CPU spent on them and the refused models
/// (roads, faces) and their lighting left out. Thinning far textures
/// gives that room back to what is near, which the title then streams by its
/// own jobs; its own priorities and prefetch by motion stay its own.
///
/// Stepped once a frame: up one level after [`RAISE_FRAMES`] frames in a row
/// with refusals at the pool's budget or the card's use past its target;
/// down one after a calm of [`LOWER_FRAMES`] frames (no refusals, the card
/// under its target; the title keeps its pool full as a cache, so a full pool
/// that takes what it asks is calm), the calm asked for doubling each time a
/// lowering is undone soon after
/// ([`BOUNCE_FRAMES`]), up to [`MOST_BOUNCES`] doublings. A card with room
/// stays at level 0. A full quiet interval there clears residual backoff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Pressure {
    pub(crate) level: u32,
    /// Frames in a row under pressure, and calm.
    hot: u32,
    calm: u32,
    /// Lowerings undone soon after, which lengthen the calm asked for.
    bounces: u32,
    /// Frames since the last lowering (saturating).
    since_lower: u32,
    /// Frames in a row with nothing refused at this level, while it leaves the
    /// near textures whole ([`CARD_OVER_MOST`] or less).
    rest: u32,
    /// The refusals that run now came after a rest at least as long as the calm
    /// the bounces ask for (`XIAOHU_PRESSURE_NEW_SPELL`).
    rested: bool,
}

/// One frame's figures for [`Pressure::step`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct Sample {
    /// Hand-outs refused at the pool's budget or for room since the last step.
    pub(crate) refused: u64,
    /// The card's use is past the layer's target.
    pub(crate) card_over: bool,
}

/// One frame's figures for [`Pressure::step_fast`] (`XIAOHU_CARDMEM_FAST_LOWER`).
#[derive(Debug, Clone, Copy)]
pub(crate) struct FastSample {
    /// Hand-outs refused at the pool's budget or for room since the last step.
    pub(crate) refused: u64,
    /// Card-driven pressure floor (`None` without a usable DXGI budget;
    /// `Some(0)` under target, `Some(CARD_OVER_MOST)` in `(target, budget]` or
    /// spill pressure, `Some(MOST_PRESSURE)` when over hard budget).
    pub(crate) card_floor: Option<u32>,
}

pub(crate) const MOST_PRESSURE: u32 = 4;
/// The most the card past its target raises the pressure to (far and middle
/// bands thinned, the nearest whole).
const CARD_OVER_MOST: u32 = 2;
const RAISE_FRAMES: u32 = 8;
const LOWER_FRAMES: u32 = 450;
/// Faster calm recovery window under `XIAOHU_CARDMEM_FAST_LOWER` (~2.5 s at
/// 60 fps / ~3.3 s at 45 fps, 3x faster than [`LOWER_FRAMES`]).
const LOWER_FRAMES_FAST: u32 = 150;
const BOUNCE_FRAMES: u32 = 300;
const MOST_BOUNCES: u32 = 3;

/// Stepped frame count at which `XIAOHU_CARDMEM_FAST_LOWER` emits its
/// once-per-run runtime proof INFO log with counters.
const FAST_LOWER_PROOF_TICKS: u64 = 300;
static FAST_LOWER_TICKS: AtomicU64 = AtomicU64::new(0);
static FAST_LOWER_RAISES: AtomicU64 = AtomicU64::new(0);
static FAST_LOWER_LOWERS: AtomicU64 = AtomicU64::new(0);
static FAST_LOWER_OVER_TARGET: AtomicU64 = AtomicU64::new(0);
static FAST_LOWER_OVER_BUDGET: AtomicU64 = AtomicU64::new(0);
static FAST_LOWER_MAX_LEVEL: AtomicU64 = AtomicU64::new(0);
static FAST_LOWER_PROOF_LOGGED: AtomicBool = AtomicBool::new(false);

/// Opt-in streaming pressure bounce decay at any level
/// (`XIAOHU_PRESSURE_BOUNCE_DECAY`, alias `VICTORY_PRESSURE_BOUNCE_DECAY`,
/// default OFF).
static BOUNCE_DECAY_ON: OnceLock<bool> = OnceLock::new();
static BOUNCE_DECAY_COUNT: AtomicU64 = AtomicU64::new(0);
static BOUNCE_DECAY_PROOF_LOGGED: AtomicBool = AtomicBool::new(false);

fn bounce_decay_enabled() -> bool {
    *BOUNCE_DECAY_ON.get_or_init(|| {
        let on = xiaohu_core::switch::on_either(
            "XIAOHU_PRESSURE_BOUNCE_DECAY",
            "VICTORY_PRESSURE_BOUNCE_DECAY",
        );
        if on {
            tracing::info!(
                "cardmem: streaming pressure bounce decay at any level enabled (XIAOHU_PRESSURE_BOUNCE_DECAY=1)"
            );
        }
        on
    })
}

fn record_bounce_decay(level: u32, bounces_left: u32) {
    let count = BOUNCE_DECAY_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
    if !BOUNCE_DECAY_PROOF_LOGGED.swap(true, Ordering::Relaxed) {
        tracing::info!(
            decays = count,
            level,
            bounces_left,
            "cardmem: streaming pressure bounce decayed after holding a lowering"
        );
    }
}

impl Default for Pressure {
    fn default() -> Self {
        Self::NEW
    }
}

impl Pressure {
    /// At level 0, with no lowering behind it.
    const NEW: Pressure =
        Pressure { level: 0, hot: 0, calm: 0, bounces: 0, since_lower: u32::MAX, rest: 0, rested: false };

    /// Steps by one frame's figures; the new level if it changed.
    pub(crate) fn step(&mut self, s: Sample) -> Option<u32> {
        self.step_with(s, bounce_decay_enabled(), crate::perf_flags::pressure_new_spell())
    }

    #[cfg(test)]
    fn step_with_decay(&mut self, s: Sample, decay_any_level: bool) -> Option<u32> {
        self.step_with(s, decay_any_level, true)
    }

    /// `new_spell`: a shortage that comes after a long rest does not pay the
    /// calm an old one asked for. The bounces end only at level 0, and a card
    /// past its target never gets there: it is held at [`CARD_OVER_MOST`]. Three
    /// bounces of a loading screen then made every later handful of refusals
    /// cost the nearest textures two levels for two minutes, for the whole run.
    /// The rest asked for is the bounces' own calm, so the near textures go down
    /// and up no more often than the bounces allow.
    fn step_with(&mut self, s: Sample, decay_any_level: bool, new_spell: bool) -> Option<u32> {
        let level = self.level;
        let changed = self.step_level(s, decay_any_level, new_spell);
        if self.level != level {
            self.rest = 0;
        }
        changed
    }

    fn step_level(&mut self, s: Sample, decay_any_level: bool, new_spell: bool) -> Option<u32> {
        self.since_lower = self.since_lower.saturating_add(1);
        if s.refused > 0 {
            // (Asked at the first frame of a run of refusals.)
            if self.rest > 0 {
                self.rested = self.rest >= LOWER_FRAMES << self.bounces;
                self.rest = 0;
            }
        } else if self.level <= CARD_OVER_MOST {
            self.rest = self.rest.saturating_add(1);
        }
        if decay_any_level
            && self.since_lower != u32::MAX
            && self.since_lower.is_multiple_of(BOUNCE_FRAMES)
            && self.bounces > 0
        {
            self.bounces -= 1;
            record_bounce_decay(self.level, self.bounces);
        }
        // The card past its target raises only to CARD_OVER_MOST and holds
        // there: much of its use is no streamed texture's (the runtime's,
        // the title's targets and geometry), and thinning the near ones for
        // it would leave them blurred for good. Refusals raise to the top.
        let card_pressed = s.card_over && self.level < CARD_OVER_MOST;
        let pressed = s.refused > 0 || card_pressed;
        if pressed {
            self.calm = 0;
            self.hot += 1;
            if self.hot >= RAISE_FRAMES && self.level < MOST_PRESSURE {
                self.hot = 0;
                // From here on the near textures pay.
                if self.level == CARD_OVER_MOST && std::mem::take(&mut self.rested) && new_spell {
                    self.bounces = 0;
                }
                if self.since_lower <= BOUNCE_FRAMES {
                    self.bounces = (self.bounces + 1).min(MOST_BOUNCES);
                }
                if decay_any_level {
                    self.since_lower = u32::MAX;
                }
                self.level += 1;
                return Some(self.level);
            }
            return None;
        }
        self.hot = 0;
        if s.card_over && self.level <= CARD_OVER_MOST {
            // The card past its target holds what it raised to.
            self.calm = 0;
            return None;
        }
        if self.level == 0 {
            // A fully recovered, quiet interval ends the old pressure
            // episode. Never make a later unrelated spike pay its backoff.
            if self.bounces != 0 {
                self.calm += 1;
                if self.calm >= LOWER_FRAMES {
                    self.bounces = 0;
                    self.calm = 0;
                }
            }
            return None;
        }
        self.calm += 1;
        if self.calm >= LOWER_FRAMES << self.bounces {
            self.calm = 0;
            self.level -= 1;
            self.since_lower = 0;
            if !decay_any_level && self.level == 0 {
                self.bounces = self.bounces.saturating_sub(1);
            }
            return Some(self.level);
        }
        None
    }

    /// Steps pressure under `XIAOHU_CARDMEM_FAST_LOWER`:
    /// - Uses a unified floor (`MOST_PRESSURE` on refusals or hard budget
    ///   overrun, `CARD_OVER_MOST` inside the `(target, budget]` margin or
    ///   spill pressure, `0` when under target with room or without DXGI
    ///   figures).
    /// - Lowers one level after `LOWER_FRAMES_FAST << bounces` calm frames
    ///   (150 base, 3x faster than [`LOWER_FRAMES`]) whenever `level > floor`,
    ///   so nearest-band textures always recover from levels 3-4 back to
    ///   `CARD_OVER_MOST` once usage drops below hard budget and refusals stop.
    /// - Decays `bounces` only after `BOUNCE_FRAMES` of sustained calm at
    ///   level 0 so `0 <-> 1` oscillations back off cleanly (`150 -> 300 ->
    ///   600 -> 1200` frames).
    pub(crate) fn step_fast(&mut self, s: FastSample) -> Option<u32> {
        self.step_fast_with_decay(s, bounce_decay_enabled())
    }

    fn step_fast_with_decay(&mut self, s: FastSample, decay_any_level: bool) -> Option<u32> {
        self.since_lower = self.since_lower.saturating_add(1);
        if decay_any_level
            && self.since_lower != u32::MAX
            && self.since_lower.is_multiple_of(BOUNCE_FRAMES)
            && self.bounces > 0
        {
            self.bounces -= 1;
            record_bounce_decay(self.level, self.bounces);
        }
        let floor = if s.refused > 0 {
            MOST_PRESSURE
        } else {
            s.card_floor.unwrap_or(0)
        };
        if self.level < floor {
            self.calm = 0;
            self.hot += 1;
            if self.hot >= RAISE_FRAMES && self.level < MOST_PRESSURE {
                self.hot = 0;
                if self.since_lower <= BOUNCE_FRAMES {
                    self.bounces = (self.bounces + 1).min(MOST_BOUNCES);
                }
                if decay_any_level {
                    self.since_lower = u32::MAX;
                }
                self.level += 1;
                return Some(self.level);
            }
            return None;
        }
        self.hot = 0;
        if self.level == floor {
            if !decay_any_level && self.level == 0 && self.bounces > 0 {
                self.calm += 1;
                if self.calm >= BOUNCE_FRAMES {
                    self.calm = 0;
                    self.bounces -= 1;
                }
            } else {
                self.calm = 0;
            }
            return None;
        }
        self.calm += 1;
        if self.level > 0 && self.calm >= LOWER_FRAMES_FAST << self.bounces {
            self.calm = 0;
            self.level -= 1;
            self.since_lower = 0;
            return Some(self.level);
        }
        None
    }
}

/// [`Pressure::level`], read at every band.
static PRESSURE_LEVEL: AtomicU64 = AtomicU64::new(0);
/// The frame the pressure was last stepped in.
static PRESSURE_FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
/// The pressure and the refusal counts (all, for the budget) at its last step.
static PRESSURE: Mutex<(Pressure, [u64; 2])> = Mutex::new((Pressure::NEW, [0; 2]));

/// With `XIAOHU_PRESSURE_STEP_TIME`, the least time between two steps of the
/// pressure. Its counts are frames of play ([`RAISE_FRAMES`],
/// [`LOWER_FRAMES`]); a loading screen begins 600 to 1,700 frames a second,
/// where a calm of 450 frames is over in a quarter of a second. The level then
/// fell and rose several times in the last second of a load, each time doubling
/// the calm asked for, and the nearest textures stayed two levels coarser for
/// more than a minute of play with nothing refused. Play up to 125 frames a
/// second steps at every frame, as without it.
const PRESSURE_STEP_US: u64 = 8_000;
/// When the pressure may step next, in `crate::host::now_us`'s time.
static PRESSURE_NEXT_US: AtomicU64 = AtomicU64::new(0);

/// Whether a frame that begins at `now` steps the pressure, `next` the time it
/// may at the earliest. A frame a little early does not cost the next one its
/// step: the time moves on by the interval, and from `now` only after a gap.
fn pressure_step_due(next: &AtomicU64, now: u64) -> bool {
    let due = next.load(Relaxed);
    if now < due {
        return false;
    }
    let from = if now - due > PRESSURE_STEP_US { now } else { due };
    next.store(from.saturating_add(PRESSURE_STEP_US), Relaxed);
    true
}

/// The refusals of a frame that are a shortage: all of them (`refused`), less
/// those `for_budget` where the pool's budget rises for them (`grows`,
/// `crate::pager` **The elastic budget**).
fn shortage(refused: u64, for_budget: u64, grows: bool) -> u64 {
    if grows { refused.saturating_sub(for_budget) } else { refused }
}

/// The room under the target the streamed pool could still fill: the card's,
/// and the free space of the textures' heaps, which are on the card already and
/// take the next textures. The allocator's one spare heap is not counted.
fn pool_growth_room(f: Figures, [heaps, taken]: [u64; 2], spare: u64) -> u64 {
    let free = heaps.saturating_sub(taken).saturating_sub(spare);
    f.target().saturating_add(free).saturating_sub(f.used)
}

fn pool_milli_for(used: u64, budget: u64) -> u64 {
    if budget == 0 {
        0
    } else {
        (u128::from(used) * 1000 / u128::from(budget)) as u64
    }
}

fn fast_lower_status_line() -> String {
    if !crate::perf_flags::cardmem_fast_lower() {
        return String::new();
    }
    format!(
        "; streaming pressure (fast-lower): level {}, max {}, raises {}, lowers {}, over_target {}, over_budget {}",
        PRESSURE_LEVEL.load(Relaxed),
        FAST_LOWER_MAX_LEVEL.load(Relaxed),
        FAST_LOWER_RAISES.load(Relaxed),
        FAST_LOWER_LOWERS.load(Relaxed),
        FAST_LOWER_OVER_TARGET.load(Relaxed),
        FAST_LOWER_OVER_BUDGET.load(Relaxed),
    )
}

/// Steps the pressure once for the title's frame `frame`; called as the
/// frame begins (`crate::frame`). A second call for the same frame does
/// nothing.
pub(crate) fn pressure_tick(frame: u64) {
    let last = PRESSURE_FRAME.load(Relaxed);
    if last == frame || PRESSURE_FRAME.compare_exchange(last, frame, Relaxed, Relaxed).is_err() {
        return;
    }
    crate::pager::rescue_tick();
    // A frame left out loses nothing: its refusals are in the next step's.
    if crate::perf_flags::pressure_step_time() && !pressure_step_due(&PRESSURE_NEXT_US, crate::host::now_us()) {
        crate::vram_governor::tick();
        return;
    }
    let Some((refused_total, used, budget)) = crate::pager::pressure_sample() else {
        crate::vram_governor::tick();
        return;
    };
    let elastic_step_args = if let Ok(mut g) = PRESSURE.try_lock() {
        let (p, seen) = &mut *g;
        let [refused, for_budget] = [0, 1].map(|i| refused_total[i].saturating_sub(seen[i]));
        *seen = refused_total;
        let snap = snapshot();
        let elastic_on = crate::pager::elastic_active();
        if crate::perf_flags::cardmem_fast_lower() {
            let card_floor = snap.and_then(Snapshot::pressure_floor);
            let pool_milli = pool_milli_for(used, budget);
            let ticks = FAST_LOWER_TICKS.fetch_add(1, Relaxed) + 1;
            match card_floor {
                Some(MOST_PRESSURE) => {
                    FAST_LOWER_OVER_BUDGET.fetch_add(1, Relaxed);
                }
                Some(CARD_OVER_MOST) => {
                    FAST_LOWER_OVER_TARGET.fetch_add(1, Relaxed);
                }
                _ => {}
            }
            let card_over = card_floor.is_some_and(|floor| floor != 0);
            let card_over_budget = card_floor == Some(MOST_PRESSURE);
            let (short, step_args) = if elastic_on {
                // With no figures nothing says there is room: the budget stays.
                let room = snap.map_or(0, |s| {
                    pool_growth_room(
                        s.local,
                        crate::texheap::bytes().unwrap_or_default(),
                        crate::texheap::block(),
                    )
                });
                let short = shortage(refused, for_budget, !card_over && crate::pager::elastic_grows(room));
                (short, Some((room, card_over)))
            } else {
                (refused, None)
            };
            if frame % 600 == 0 {
                tracing::debug!(
                    level = p.level,
                    pool_mb = used >> 20,
                    budget_mb = budget >> 20,
                    pool_milli,
                    refused,
                    card_over,
                    card_over_budget,
                    bands = BAND_CALLS.load(Relaxed),
                    "streaming pressure"
                );
            }
            let prev_level = p.level;
            if let Some(level) = p.step_fast(FastSample { refused: short, card_floor }) {
                PRESSURE_LEVEL.store(u64::from(level), Relaxed);
                if level > prev_level {
                    FAST_LOWER_RAISES.fetch_add(1, Relaxed);
                    FAST_LOWER_MAX_LEVEL.fetch_max(u64::from(level), Relaxed);
                } else if level < prev_level {
                    FAST_LOWER_LOWERS.fetch_add(1, Relaxed);
                }
                tracing::info!(
                    level,
                    prev_level,
                    pool_mb = used >> 20,
                    budget_mb = budget >> 20,
                    pool_milli,
                    refused,
                    card_over,
                    card_over_budget,
                    lower_frames = LOWER_FRAMES_FAST,
                    "streaming pressure: far streamed textures thinned to level {level} of {MOST_PRESSURE} (0: as the title \
                     chooses); the nearest keep their detail longest"
                );
            }
            if ticks >= FAST_LOWER_PROOF_TICKS && !FAST_LOWER_PROOF_LOGGED.swap(true, Relaxed) {
                tracing::info!(
                    ticks,
                    level = p.level,
                    max_level = FAST_LOWER_MAX_LEVEL.load(Relaxed),
                    raises = FAST_LOWER_RAISES.load(Relaxed),
                    lowers = FAST_LOWER_LOWERS.load(Relaxed),
                    over_target_ticks = FAST_LOWER_OVER_TARGET.load(Relaxed),
                    over_budget_ticks = FAST_LOWER_OVER_BUDGET.load(Relaxed),
                    bands = BAND_CALLS.load(Relaxed),
                    lower_frames = LOWER_FRAMES_FAST,
                    "card memory: fast-lower pressure active (XIAOHU_CARDMEM_FAST_LOWER)"
                );
            }
            step_args
        } else {
            let card_over = snap.is_some_and(Snapshot::under_pressure);
            let (short, step_args) = if elastic_on {
                // With no figures nothing says there is room: the budget stays.
                let room = snap.map_or(0, |s| {
                    pool_growth_room(
                        s.local,
                        crate::texheap::bytes().unwrap_or_default(),
                        crate::texheap::block(),
                    )
                });
                let short = shortage(refused, for_budget, !card_over && crate::pager::elastic_grows(room));
                (short, Some((room, card_over)))
            } else {
                (refused, None)
            };
            if frame % 600 == 0 {
                tracing::debug!(
                    level = p.level,
                    pool_mb = used >> 20,
                    budget_mb = budget >> 20,
                    refused,
                    card_over,
                    bands = BAND_CALLS.load(Relaxed),
                    "streaming pressure"
                );
            }
            if let Some(level) = p.step(Sample { refused: short, card_over }) {
                PRESSURE_LEVEL.store(u64::from(level), Relaxed);
                tracing::info!(
                    level,
                    pool_mb = used >> 20,
                    budget_mb = budget >> 20,
                    refused,
                    card_over,
                    "streaming pressure: far streamed textures thinned to level {level} of {MOST_PRESSURE} (0: as the title \
                     chooses); the nearest keep their detail longest"
                );
            }
            step_args
        }
    } else {
        None
    };
    if let Some((room, card_over)) = elastic_step_args {
        crate::pager::elastic_tick(room, card_over);
    }
    crate::vram_governor::tick();
}

/// The streaming pressure's level now, for the menu and the panel.
pub fn pressure_level() -> u32 {
    PRESSURE_LEVEL.load(Relaxed) as u32
}

/// The title's band choice is the layer's: [`ask_texture_drop`] reaches it.
pub fn texture_drop_placed() {
    TEXTURE_DROP_PLACED.store(true, Relaxed);
}

/// The texture detail's line for the menu: empty when it takes effect.
pub fn texture_drop_status() -> String {
    if TEXTURE_DROP_PLACED.load(Relaxed) {
        String::new()
    } else {
        xiaohu_core::i18n::text("status.texture_drop_inactive").to_owned()
    }
}

/// Margin below target above which [`may_grow`] skips querying live
/// `D3D12MA::GetBudget` heap growth when `XIAOHU_ASYNC_PAGING=1`.
const MAY_GROW_FAST_MARGIN: u64 = 512 << 20;

/// Fast-path decision for [`may_grow`] without invoking `D3D12MA::GetBudget`
/// (which triggers synchronous DXGI `QueryVideoMemoryInfo` every 30 allocations).
/// Returns `None` when within [`MAY_GROW_FAST_MARGIN`] of `target` so exact
/// heap growth is still checked when VRAM is tight.
const fn may_grow_fast(used: u64, target: u64, bytes: u64) -> Option<bool> {
    if used.saturating_add(bytes) > target {
        return Some(false);
    }
    if used.saturating_add(bytes).saturating_add(MAY_GROW_FAST_MARGIN) <= target {
        return Some(true);
    }
    None
}

/// Whether the streamed textures' heaps may grow by `bytes`: the use, with
/// what those heaps grew by and any pre-driver committed card allocations
/// since the frame's look, stays at or under the target. With no figures, they
/// may.
pub(crate) fn may_grow(bytes: u64) -> bool {
    let (Some(snapshot), at_look, _, _, _) = look_state() else { return true };
    let f = snapshot.local;
    let pending_card = crate::admission::pending_bytes(crate::hostmem::Place::Card);
    if crate::perf_flags::async_paging()
        && pending_card == 0
        && let Some(fast) = may_grow_fast(f.used, f.target(), bytes)
    {
        return fast;
    }
    let grown = crate::texheap::bytes().map_or(0, |[heaps, _]| heaps.saturating_sub(at_look));
    may_grow_at(f, grown, pending_card, bytes)
}

fn may_grow_at(f: Figures, grown: u64, pending_card: u64, bytes: u64) -> bool {
    f.used
        .checked_add(grown)
        .and_then(|u| u.checked_add(pending_card))
        .and_then(|u| u.checked_add(bytes))
        .is_some_and(|total| total <= f.target())
}

fn current_placed_bytes(placed: &impl PlacedWord, expected_look: u64) -> Option<u64> {
    let placed_word = placed.load_acquire();
    let live_look = (placed_word >> PLACED_UNITS_BITS) & PLACED_LOOK_MASK;
    (live_look == (expected_look & PLACED_LOOK_MASK))
        .then_some((placed_word & PLACED_UNITS_MASK).saturating_mul(PLACED_UNIT))
}

fn active_place_limit_with_pending(s: Snapshot, used_before_request: u64, pending_pc: u64) -> u64 {
    let normal = match place_limit_pct_override() {
        Some(pct) => (u128::from(s.local.budget) * u128::from(pct) / 100) as u64,
        None => place_limit_for_with_card12(
            s.local,
            margin_least(),
            small_card_overhead(),
            fg_headroom_now(),
            shared_or_commit_tight(),
            card12_profile(),
            fg_in_large(),
        ),
    };
    s.spill_cap_with_pending(used_before_request, pending_pc)
        .map_or(normal, |spill| spill.min(normal))
}

/// Reserves the 64 KiB-aligned committed footprint for `size` bytes on
/// `Place::Card` before driver creation, retrying across concurrent look
/// refreshes (`StaleLook`). Dropping without `commit()` rolls back the bytes.
pub(crate) fn reserve_committed_card(size: u64) -> Option<crate::admission::Reservation<'static>> {
    let bytes = crate::admission::committed_buffer_bytes(size)?;
    let tracker = crate::admission::tracker();
    loop {
        let (figures, placed_look, sample_gen) = figures_with_looks();
        let Some(placed_bytes) = current_placed_bytes(&PLACED_SINCE, placed_look) else {
            continue;
        };
        match tracker.try_reserve_card_with(
            sample_gen,
            figures,
            placed_bytes,
            bytes,
            |s, used_before, pending_pc, req| {
                used_before
                    .checked_add(req)
                    .is_some_and(|total| total <= active_place_limit_with_pending(s, used_before, pending_pc))
            },
        ) {
            crate::admission::ReserveAttempt::Reserved(res) => return Some(res),
            crate::admission::ReserveAttempt::OverBudget => return None,
            crate::admission::ReserveAttempt::StaleLook => continue,
        }
    }
}

/// Active card-memory placement limit for `s`, preserving our small-card,
/// 12 GB Series X profile, frame-generation headroom, shared/commit pressure,
/// discrete non-local spill cap, and optional percentage override policies.
fn active_place_limit(s: Snapshot, used_before_request: u64) -> u64 {
    active_place_limit_with_pending(s, used_before_request, 0)
}

/// Reserves `bytes` against the card-memory placement budget and returns a
/// token to release with [`release_place`] if placing on card memory fails.
///
/// With no figures, returns a zero-unit reservation so placement may proceed.
pub(crate) fn reserve_place(bytes: u64) -> Option<PlaceReservation> {
    reserve_place_with_limit(&PLACED_SINCE, figures_with_look, active_place_limit, bytes)
}

/// Releases an unused placement reservation back into [`PLACED_SINCE`] if the
/// look active when it was reserved is still current.
pub(crate) fn release_place(res: PlaceReservation) {
    release_place_word(&PLACED_SINCE, res);
}

enum ReserveAttempt {
    Reserved(PlaceReservation),
    OverBudget,
    StaleLook,
}

fn try_reserve_for_look(
    placed: &impl PlacedWord,
    expected_look: u64,
    figures: Option<Snapshot>,
    mut limit_for: impl FnMut(Snapshot, u64) -> u64,
    bytes: u64,
) -> ReserveAttempt {
    let expected_look = expected_look & PLACED_LOOK_MASK;
    let Some(f) = figures else {
        let live_look = (placed.load_acquire() >> PLACED_UNITS_BITS) & PLACED_LOOK_MASK;
        return if live_look == expected_look {
            ReserveAttempt::Reserved(PlaceReservation {
                look: expected_look,
                units: 0,
            })
        } else {
            ReserveAttempt::StaleLook
        };
    };
    let units = bytes.div_ceil(PLACED_UNIT);
    if units > PLACED_UNITS_MASK {
        return ReserveAttempt::OverBudget;
    }
    let mut saw_stale = false;
    let updated = placed.update(|cur| {
        let look = (cur >> PLACED_UNITS_BITS) & PLACED_LOOK_MASK;
        if look != expected_look {
            saw_stale = true;
            return None;
        }
        saw_stale = false;
        let cur_units = cur & PLACED_UNITS_MASK;
        let Some(new_units) = cur_units
            .checked_add(units)
            .filter(|&u| u <= PLACED_UNITS_MASK)
        else {
            return None;
        };
        let used_before_request = f.local.used.saturating_add(cur_units.saturating_mul(PLACED_UNIT));
        let total = used_before_request.saturating_add(units.saturating_mul(PLACED_UNIT));
        (total <= limit_for(f, used_before_request)).then_some((look << PLACED_UNITS_BITS) | new_units)
    });
    match updated {
        Ok(_) => ReserveAttempt::Reserved(PlaceReservation {
            look: expected_look,
            units,
        }),
        Err(_) if saw_stale => ReserveAttempt::StaleLook,
        Err(_) => ReserveAttempt::OverBudget,
    }
}

fn reserve_place_with_limit<W: PlacedWord>(
    placed: &W,
    mut snapshot: impl FnMut() -> (Option<Snapshot>, u64),
    mut limit_for: impl FnMut(Snapshot, u64) -> u64,
    bytes: u64,
) -> Option<PlaceReservation> {
    for _ in 0..8 {
        let (figures, expected_look) = snapshot();
        match try_reserve_for_look(placed, expected_look, figures, &mut limit_for, bytes) {
            ReserveAttempt::Reserved(res) => return Some(res),
            ReserveAttempt::OverBudget => return None,
            ReserveAttempt::StaleLook => {}
        }
    }
    None
}

#[cfg(test)]
fn reserve_place_with<W: PlacedWord>(
    placed: &W,
    snapshot: impl FnMut() -> (Option<Snapshot>, u64),
    bytes: u64,
) -> Option<PlaceReservation> {
    reserve_place_with_limit(placed, snapshot, Snapshot::placement_cap, bytes)
}

fn release_place_word(placed: &impl PlacedWord, res: PlaceReservation) {
    if res.units == 0 {
        return;
    }
    let _ = placed.update(|cur| {
        let look = (cur >> PLACED_UNITS_BITS) & PLACED_LOOK_MASK;
        if look != res.look {
            return None;
        }
        let cur_units = cur & PLACED_UNITS_MASK;
        let new_units = cur_units.saturating_sub(res.units);
        Some((look << PLACED_UNITS_BITS) | new_units)
    });
}

/// Whether a copy of title memory of `bytes` may be made in the card's
/// memory instead of the PC's (`crate::shadow`): on 12-24 GB cards stays
/// under four fifths of the budget; on small cards (`< 7.5 GiB`) or under
/// shared-GPU/commit pressure, respects [`Figures::target`] and active FG
/// headroom. With no figures, it may. What was allowed since the frame's look
/// is counted with the use: a load makes many copies between two looks.
pub(crate) fn may_place(bytes: u64) -> bool {
    reserve_place(bytes).is_some()
}

/// Bytes [`may_place`] allowed since the last look.
#[cfg(test)]
pub(crate) fn placed_since_look() -> u64 {
    (PLACED_SINCE.load_acquire() & PLACED_UNITS_MASK) * PLACED_UNIT
}

/// Whether the host copies of the title's alias pool share memory as the
/// title's resources share pages (`crate::poolheap`): on a card whose
/// budget is under [`SHARE_UNDER`], on native Windows when live commit
/// headroom (`limit - used`, excluding growable page files) is under
/// [`SHARE_COMMIT_UNDER`], and, with `XIAOHU_ALIAS_SHARE_BY_NEED=1` or tight
/// live commit headroom, from the first placement of the pool whose members
/// need it ([`share_pool_of`]). Sharing saves memory and nothing else,
/// so a host with room keeps a host copy of its own for each resource.
/// `VICTORY_ALIAS_SHARE` or `XIAOHU_ALIAS_SHARE` (`1`/`true`/`on`/`yes` or
/// `0`/`false`/`off`/`no`) overrides it for the run, whatever the card.
pub(crate) fn share_pool() -> bool {
    share_pool_why().is_some()
}

/// Why [`share_pool`] is true, if it is.
pub(crate) fn share_pool_why() -> Option<&'static str> {
    share_by_card_why().or_else(|| BY_NEED.get().copied())
}

#[cfg(test)]
static TEST_COMMIT_HEADROOM: AtomicU64 = AtomicU64::new(u64::MAX);

/// Scoped live-commit headroom override for isolated hardware tests.
#[cfg(test)]
#[must_use = "the override stays active only while the guard is held"]
pub(crate) struct TestCommitHeadroom(u64);

#[cfg(test)]
pub(crate) fn test_commit_headroom(headroom: u64) -> TestCommitHeadroom {
    debug_assert_ne!(headroom, u64::MAX, "u64::MAX is reserved as the unset sentinel");
    TestCommitHeadroom(TEST_COMMIT_HEADROOM.swap(headroom, Relaxed))
}

#[cfg(test)]
impl Drop for TestCommitHeadroom {
    fn drop(&mut self) {
        TEST_COMMIT_HEADROOM.store(self.0, Relaxed);
    }
}

/// Live Windows commit headroom (`limit - used`), excluding growable page
/// files: WDDM backs D3D12 allocations against system commit, so reclaiming
/// commit before live headroom collapses avoids `pagefile.sys` expansion and
/// working-set trimming.
fn live_commit_headroom() -> Option<u64> {
    #[cfg(test)]
    {
        let sample = TEST_COMMIT_HEADROOM.load(Relaxed);
        if sample != u64::MAX {
            return Some(sample);
        }
    }
    xiaohu_core::commit::system_commit().map(|c| c.limit.saturating_sub(c.used))
}

/// Compare both sides in bytes times percent without rounding or overflowing.
fn over_share_pct(bytes: u64, of: u64, pct: u64) -> bool {
    u128::from(bytes) * 100 > u128::from(of) * u128::from(pct)
}

/// What `VICTORY_ALIAS_SHARE` / `XIAOHU_ALIAS_SHARE` says, if anything.
fn share_asked() -> Option<bool> {
    static ASKED: std::sync::LazyLock<Option<bool>> = std::sync::LazyLock::new(|| {
        let non_empty = |v: &std::ffi::OsString| v.to_str().is_none_or(|s| !s.trim().is_empty());
        if let Some(v) = std::env::var_os("XIAOHU_ALIAS_SHARE").filter(non_empty) {
            parse_alias_share_override(Some(v.as_os_str()))
        } else {
            parse_alias_share_override_named(
                "VICTORY_ALIAS_SHARE",
                std::env::var_os("VICTORY_ALIAS_SHARE").filter(non_empty).as_deref(),
            )
        }
    });
    *ASKED
}

/// [`share_pool`] by the switch, the 12 GB profile, the card's budget, or live
/// Windows commit headroom alone, without what a placement needs.
fn share_by_card_why() -> Option<&'static str> {
    // By the first figures there are, and then for the run: the budget
    // moves while the title runs, and a pool laid out is not taken apart.
    static DECIDED: std::sync::OnceLock<Option<&'static str>> = std::sync::OnceLock::new();
    if let Some(&why) = DECIDED.get() {
        return why;
    }
    if let Some(share) = share_asked() {
        let why = share.then_some("XIAOHU_ALIAS_SHARE");
        return *DECIDED.get_or_init(|| why);
    }
    if card12_profile() {
        return *DECIDED.get_or_init(|| Some("12 GB profile"));
    }
    let f = sized(figures())?;
    let wine = crate::host::on_wine();
    let commit_headroom = (!wine).then(live_commit_headroom).flatten();
    *DECIDED.get_or_init(|| {
        if f.budget < SHARE_UNDER {
            Some("the card's budget is under 12 GB")
        } else if !wine && commit_headroom.is_some_and(|h| h < SHARE_COMMIT_UNDER) {
            tracing::info!(
                "alias pool: host memory sharing on (live commit headroom {} MiB, threshold {} GiB, card budget {} MiB); \
                 XIAOHU_ALIAS_SHARE=0 turns it off",
                commit_headroom.unwrap_or(0) >> 20,
                SHARE_COMMIT_UNDER >> 30,
                f.budget >> 20,
            );
            Some("live system commit headroom is under 3 GiB")
        } else {
            None
        }
    })
}

fn share_by_card() -> bool {
    share_by_card_why().is_some()
}

/// Whether [`share_pool`] may still become true by what a placement of the
/// pool needs ([`share_pool_of`]): only with `XIAOHU_ALIAS_SHARE_BY_NEED=1`,
/// no `XIAOHU_ALIAS_SHARE` given, the card rule not sharing already, and a
/// discrete NVIDIA card on Windows' own driver (no other was measured
/// sharing above the card rule's line). Not before there are figures.
pub(crate) fn may_share_by_need() -> bool {
    // The card is the same one for the run.
    static NVIDIA: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::perf_flags::alias_share_by_need()
        && share_asked().is_none()
        && figures().is_some()
        && !share_by_card()
        && !crate::host::on_wine()
        && crate::host::host().is_some_and(|h| *NVIDIA.get_or_init(|| h.is_discrete_nvidia()))
}

/// Whether [`share_pool`] may still become true at pool layout time based on
/// live Windows commit headroom ([`share_pool_of`]): native Windows with
/// `XIAOHU_ALIAS_SHARE` unset.
pub(crate) fn may_share_by_commit() -> bool {
    share_asked().is_none() && !crate::host::on_wine()
}

/// Whether the members of a placement of the pool share memory, whose host
/// copies come to `own` bytes with memory of their own each: the reason, if
/// they do. Asked once for a placement, before any host copy of it is made.
/// Once one shares by its need, every later one does. `budget`: the card's
/// ([`figures`]), as the caller read it for the line it logs.
pub(crate) fn share_pool_of(own: u64, budget: Option<u64>) -> Option<&'static str> {
    share_pool_why().or_else(|| {
        let by_need = may_share_by_need();
        let by_commit = may_share_by_commit();
        let commit_headroom = by_commit.then(live_commit_headroom).flatten();
        let why = shares_by_need(by_need, budget, own, by_commit, commit_headroom)?;
        Some(*BY_NEED.get_or_init(|| {
            if let Some(headroom) = commit_headroom
                && shares_by_need(false, None, own, by_commit, Some(headroom)).is_some()
            {
                tracing::info!(
                    "alias pool: host memory sharing on by layout need (pool {} MiB, live commit headroom {} MiB, \
                     thresholds {} GiB and {SHARE_COMMIT_OVER}%): {why}",
                    own >> 20,
                    headroom >> 20,
                    SHARE_COMMIT_UNDER >> 30,
                );
            }
            why
        }))
    })
}

/// Whether the pool shares only because a placement needed it
/// ([`share_pool_of`]): its layouts then always keep the strict all-pages
/// rule (`crate::poolheap`), whatever `XIAOHU_ALIAS_SHARE_STRICT` says.
pub(crate) fn shares_by_need_only() -> bool {
    BY_NEED.get().is_some() && !share_by_card()
}

/// Set by the first placement of the pool that shares by its need
/// ([`share_pool_of`]).
static BY_NEED: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();

/// [`share_pool_of`]'s rule past the card's own: why a pool shares whose
/// members come to `own` bytes with memory of their own each, on a card
/// with `budget` and live Windows commit `commit_headroom`.
///
/// - `by_commit`: native Windows with `XIAOHU_ALIAS_SHARE` unset
///   ([`may_share_by_commit`]); shares at any card budget when live commit
///   headroom (`limit - used`, excluding growable page files) is under
///   [`SHARE_COMMIT_UNDER`] or `own` exceeds [`SHARE_COMMIT_OVER`]% of live headroom.
/// - `by_need`: a discrete NVIDIA card on Windows ([`may_share_by_need`]),
///   checked only under [`SHARE_BY_NEED_UNDER`].
fn shares_by_need(
    by_need: bool,
    budget: Option<u64>,
    own: u64,
    by_commit: bool,
    commit_headroom: Option<u64>,
) -> Option<&'static str> {
    if by_commit && let Some(headroom) = commit_headroom {
        if headroom < SHARE_COMMIT_UNDER {
            return Some("live system commit headroom is under 3 GiB");
        }
        if over_share_pct(own, headroom, SHARE_COMMIT_OVER) {
            return Some("separate allocations would take over 50% of live system commit headroom");
        }
    }
    if by_need
        && let Some(budget) = budget
        && budget < SHARE_BY_NEED_UNDER
        && over_share_pct(own, budget, SHARE_OVER)
    {
        return Some("by need: memory of their own each would take too much of the card's budget (strict all-pages rule)");
    }
    None
}

/// The percentage of the budget past which the members of the alias pool
/// share memory on a larger card ([`shares_by_need`]). As a Series X the
/// pool's targets come to about 5.9 GB with memory of their own each at
/// native 4K and 3.5 GB at 1440p; at 1440p with DLSS the pool still takes
/// 2774 MiB of an 11229 MiB budget, just below a quarter. A fifth includes
/// that pool while leaving the smaller Series S pool alone.
const SHARE_OVER: u64 = 20;

/// Live Windows commit headroom (`limit - used`, excluding growable page
/// files) under which native Windows shares the alias pool's host copies
/// ([`share_by_card_why`], [`shares_by_need`]), even on a high-VRAM card whose
/// budget is at or above [`SHARE_BY_NEED_UNDER`].
const SHARE_COMMIT_UNDER: u64 = 3 << 30;

/// Share if separate allocations would consume more than this percentage
/// of remaining system commit, independent of the card's budget.
const SHARE_COMMIT_OVER: u64 = 50;

/// The budget from which the alias pool no longer shares by what it needs
/// ([`shares_by_need`]). A budget is under its card's size, so a card of
/// 16 GB is under this line and one of 20 GB or more is not: on a 24 GB card
/// the pool at native 4K comes to about a quarter of the budget. By
/// [`SHARE_OVER`] alone it would share on a card with room to spare.
const SHARE_BY_NEED_UNDER: u64 = 16 << 30;

/// Parses `XIAOHU_ALIAS_SHARE` (or `VICTORY_ALIAS_SHARE`) using the shared
/// switch words (case-insensitive, surrounding whitespace ignored). Blank or
/// unrecognised values return `None` so the automatic budget rule applies.
fn parse_alias_share_override(value: Option<&std::ffi::OsStr>) -> Option<bool> {
    parse_alias_share_override_named("XIAOHU_ALIAS_SHARE", value)
}

fn parse_alias_share_override_named(name: &str, value: Option<&std::ffi::OsStr>) -> Option<bool> {
    match xiaohu_core::switch::word_in(
        name,
        value,
        &["1", "true", "on", "yes", "0", "false", "off", "no"],
    ) {
        Some("1" | "true" | "on" | "yes") => Some(true),
        Some("0" | "false" | "off" | "no") => Some(false),
        _ => None,
    }
}

/// Budget ceiling under which AMD cards pack small host copies into shared
/// 256 KiB heaps ([`pack_copies`]): strictly AMD cards under 10 GiB (kept
/// separate from [`SHARE_UNDER`] = 12 GiB so 12 GB cards stay untouched).
const PACK_COPIES_UNDER: u64 = 10 << 30;

/// Whether the small host copies are packed into heaps they share
/// (`crate::copyheaps`): on an AMD card whose budget is under
/// [`PACK_COPIES_UNDER`] ([`packs_on`]), where a committed buffer of 64 KiB
/// takes 256 KiB. Packing saves memory and nothing else, so other cards make
/// each copy committed. `XIAOHU_PACK_COPIES=1` or `0` (alias
/// `VICTORY_PACK_COPIES`) says it for the run, whatever the card.
pub(crate) fn pack_copies() -> bool {
    static ASKED: std::sync::LazyLock<Option<bool>> =
        std::sync::LazyLock::new(|| xiaohu_core::switch::asked_either("XIAOHU_PACK_COPIES", "VICTORY_PACK_COPIES"));
    // By the first figures there are, and then for the run, as
    // [`share_pool`].
    static BY_CARD: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    ASKED.unwrap_or_else(|| match BY_CARD.get() {
        Some(&pack) => pack,
        None => sized(figures()).is_some_and(|f| {
            *BY_CARD.get_or_init(|| {
                packs_on(
                    crate::host::host().is_some_and(|h| h.is_amd()),
                    crate::host::on_wine(),
                    f.budget,
                )
            })
        }),
    })
}

/// [`pack_copies`]' rule by the card: a native Windows AMD card with a budget
/// under [`PACK_COPIES_UNDER`]. Under Wine/vkd3d-proton, small committed buffers
/// are the translation layer's own, so copies stay committed unless explicitly
/// opted in via `XIAOHU_PACK_COPIES=1`.
fn packs_on(amd: bool, wine: bool, budget: u64) -> bool {
    amd && !wine && budget < PACK_COPIES_UNDER
}
/// The budget under which the alias pool's host copies share memory
/// ([`share_pool`]): covers 6 / 8 / 10 / 12 GB cards (< 12 GiB DXGI budget,
/// including 12 GB cards in Series S mode where the 12 GB Series X profile is
/// off), while leaving 16 GB (~14.2-15.4 GiB) and 24 GB (~21-23 GiB) cards
/// untouched.
const SHARE_UNDER: u64 = 12 << 30;

const PLACED_UNIT: u64 = 4096;
const PLACED_UNITS_BITS: u32 = 40;
const PLACED_UNITS_MASK: u64 = (1 << PLACED_UNITS_BITS) - 1;
const PLACED_LOOK_BITS: u32 = 64 - PLACED_UNITS_BITS;
const PLACED_LOOK_MASK: u64 = (1 << PLACED_LOOK_BITS) - 1;

trait PlacedWord {
    fn load_acquire(&self) -> u64;
    fn update(&self, f: impl FnMut(u64) -> Option<u64>) -> Result<u64, u64>;
}

impl PlacedWord for AtomicU64 {
    fn load_acquire(&self) -> u64 {
        self.load(Acquire)
    }

    fn update(&self, f: impl FnMut(u64) -> Option<u64>) -> Result<u64, u64> {
        self.fetch_update(AcqRel, Acquire, f)
    }
}

/// An active budget reservation from [`reserve_place`], tied to the look
/// active when it was issued so stale releases after a fresh look are no-ops.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PlaceReservation {
    look: u64,
    units: u64,
}

/// The current look generation (upper 24 bits) and [`PLACED_UNIT`]s reserved
/// since the last look at the system (lower 40 bits).
static PLACED_SINCE: AtomicU64 = AtomicU64::new(0);

fn reset_placed_word(placed: &impl PlacedWord) -> u64 {
    let mut next_look = 0;
    let _ = placed.update(|cur| {
        next_look = ((cur >> PLACED_UNITS_BITS).wrapping_add(1)) & PLACED_LOOK_MASK;
        Some(next_look << PLACED_UNITS_BITS)
    });
    next_look
}

/// Advances the look generation while preserving any [`PLACED_UNIT`]s reserved
/// concurrently during an unlocked async DXGI query (`refresh_look_unlocked`).
fn advance_placed_word_carrying_delta(placed: &impl PlacedWord, before_word: u64) -> u64 {
    let before_look = (before_word >> PLACED_UNITS_BITS) & PLACED_LOOK_MASK;
    let before_units = before_word & PLACED_UNITS_MASK;
    let mut next_look = 0;
    let _ = placed.update(|cur| {
        let cur_look = (cur >> PLACED_UNITS_BITS) & PLACED_LOOK_MASK;
        let cur_units = cur & PLACED_UNITS_MASK;
        let carry = if cur_look == before_look {
            cur_units.saturating_sub(before_units)
        } else {
            // Another startup query published first. Its reservations
            // can all have arrived after this query read usage.
            cur_units
        };
        next_look = cur_look.wrapping_add(1) & PLACED_LOOK_MASK;
        Some((next_look << PLACED_UNITS_BITS) | carry)
    });
    next_look
}

// What was given up and what went past the target, since the last line.
const LOOKS: usize = 0;
const LOOKS_OVER: usize = 1;
/// Kept textures dropped for the target, and their bytes ([`KeptDrop`]).
const KEPT_DROPPED: usize = 2;
const KEPT_DROPPED_BYTES: usize = 3;
/// Textures placed in a heap made past the target (no room in the heaps
/// there were), and textures larger than a heap, given one of their own.
const PAST_TARGET: usize = 4;
pub(crate) const OWN_HEAP: usize = 5;
/// Streamed textures placed; those of them placed on 4 KiB, and the bytes
/// that took less than the default alignment would have
/// (`crate::texheap`).
pub(crate) const PLACED: usize = 6;
pub(crate) const PLACED_SMALL: usize = 7;
pub(crate) const PLACED_SMALL_SAVED: usize = 8;
/// Kept textures dropped because the kept side was over its own ceiling,
/// and their bytes ([`KeptDrop`]).
const KEPT_CEILING: usize = 9;
const KEPT_CEILING_BYTES: usize = 10;
const DRAIN_REJECTED: usize = 11;
const DRIVER_REFUSED: usize = 12;
const COUNTS: usize = 13;

/// A failed attempt, separate from a skipped candidate or a cache hit.
#[derive(Clone, Copy)]
pub(crate) enum Refusal {
    /// A placement needed growth after finding no space in existing heaps.
    NoFit,
    /// The heap no longer matched its snapshot.
    Rejected,
    /// The host refused the texture or its placement metadata.
    Driver,
}

impl Refusal {
    fn index(self) -> usize {
        match self {
            Self::NoFit => PAST_TARGET,
            Self::Rejected => DRAIN_REJECTED,
            Self::Driver => DRIVER_REFUSED,
        }
    }

    /// Records refusals of this kind for the next memory line.
    pub(crate) fn record(self, count: u64) {
        add(self.index(), count);
    }
}

static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

/// Counts `n` of `what` (one of the constants above).
pub(crate) fn add(what: usize, n: u64) {
    COUNT[what].fetch_add(n, Relaxed);
}

fn format_staging_placements(
    [card_mapped, upload_fallback, upload_over_budget, system_l0, upload_l0_refused]: [u64; 5],
) -> String {
    // The L0 counts only with `XIAOHU_STAGING_HOST=1`, so the line is as before without it.
    let l0 = if system_l0 + upload_l0_refused > 0 {
        format!(", {system_l0} system L0, {upload_l0_refused} upload after L0 refused")
    } else {
        String::new()
    };
    format!(
        "; staging placed: {card_mapped} card-mapped, {upload_fallback} upload fallback, {upload_over_budget} upload \
         over-budget{l0}"
    )
}

fn format_no_figures_line(staging: [u64; 5]) -> String {
    format!(
        "; the card's budget: the system reports no figures, so nothing is bounded{}",
        format_staging_placements(staging)
    )
}

/// Why a kept texture (`crate::mips` `Store::trim`) left the store: each
/// reason has its own counts on the line, so drops for the card's target
/// are told apart from the kept side's own trimming.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeptDrop {
    /// The streamed textures' heaps needed the free space the card's target
    /// asks for.
    Target,
    /// The kept side was over its ceiling, whatever the card's use.
    Ceiling,
}

impl KeptDrop {
    /// Its count of textures and its count of their bytes.
    fn counts(self) -> [usize; 2] {
        match self {
            KeptDrop::Target => [KEPT_DROPPED, KEPT_DROPPED_BYTES],
            KeptDrop::Ceiling => [KEPT_CEILING, KEPT_CEILING_BYTES],
        }
    }
}

/// Running total of kept textures evicted (target or ceiling) since the start
/// (never reset by [`line`], read by [`crate::hitch_light`]).
static KEPT_DROPPED_TOTAL: AtomicU64 = AtomicU64::new(0);

/// Kept textures evicted since the start.
pub(crate) fn kept_dropped_so_far() -> u64 {
    KEPT_DROPPED_TOTAL.load(Relaxed)
}

/// Counts a kept texture of `bytes` dropped for `why`.
pub(crate) fn kept_dropped(why: KeptDrop, bytes: u64) {
    KEPT_DROPPED_TOTAL.fetch_add(1, Relaxed);
    count_kept_drop(&COUNT, why, bytes);
}

/// [`kept_dropped`] into the counts `count`.
fn count_kept_drop(count: &[AtomicU64; COUNTS], why: KeptDrop, bytes: u64) {
    let [textures, of_bytes] = why.counts();
    count[textures].fetch_add(1, Relaxed);
    count[of_bytes].fetch_add(bytes, Relaxed);
}

/// The budget's part of the account's line (`crate::hostmem` `line`), with
/// `kept` bytes of kept textures and the account `a`; the counts are since
/// the last call.
pub(crate) fn line(a: &crate::hostmem::Account, kept: u64) -> String {
    let c: [u64; COUNTS] = std::array::from_fn(|i| COUNT[i].swap(0, Relaxed));
    let staging = crate::staging::take_placement_counts();
    let mb = |b: u64| b >> 20;
    let Some(snapshot) = snapshot() else {
        return format_no_figures_line(staging);
    };
    let f = snapshot.local;
    let mut by = [0u64; CLASSES.len()];
    for (pool, bytes) in a.largest(crate::hostmem::Place::Card) {
        by[class(pool) as usize] += bytes;
    }
    // The kept textures are the streamed pool's cache; the heaps' free
    // space is nobody's.
    let kept = kept.min(by[Class::TitleDemand as usize]);
    by[Class::TitleDemand as usize] -= kept;
    by[Class::Cache as usize] += kept + a.free[crate::hostmem::Place::Card as usize];
    let named: u64 = by.iter().sum();
    by[Class::Required as usize] += f.used.saturating_sub(named);
    let classes = CLASSES.iter().map(|&(class, name)| format!("{name} {}", mb(by[class as usize]))).collect::<Vec<_>>().join(", ");
    let heaps = if crate::texheap::keep_empty_enabled() {
        crate::texheap::blocks().zip(crate::texheap::empty_since_line()).map_or(
            String::new(),
            |([blocks, pooled, all, spare], [most, ceiling, oldest])| {
                format!(
                    "; the streamed textures' heaps: {blocks} of {} MB, {spare} of them empty and kept (the oldest for {} s; \
                     at most {} MB of empty heaps at a look since the last line, under a ceiling of {} MB now), {} MB in \
                     heaps of one texture",
                    mb(crate::texheap::block()),
                    oldest / 1000,
                    mb(most),
                    mb(ceiling),
                    mb(all.saturating_sub(pooled))
                )
            },
        )
    } else {
        crate::texheap::blocks().map_or(String::new(), |[blocks, pooled, all, _spare]| {
            format!(
                "; the streamed textures' heaps: {blocks} of {} MB, {} MB in heaps of one texture",
                mb(crate::texheap::block()),
                mb(all.saturating_sub(pooled))
            )
        })
    };
    let gov = crate::vram_governor::status_line();
    let wm = watermark_status_line();
    let fl = fast_lower_status_line();
    let stock = crate::vram_stock::status_line();
    format!("{}{gov}{wm}{fl}{stock}", format_budget_line(snapshot, &classes, &heaps, c, staging))
}

fn format_budget_line(
    snapshot: Snapshot,
    classes: &str,
    heaps: &str,
    c: [u64; COUNTS],
    staging: [u64; 5],
) -> String {
    let f = snapshot.local;
    let mb = |b: u64| b >> 20;
    let staging_text = format_staging_placements(staging);
    format!(
        "; the card's budget: target {} of a budget of {}{}, the use {} it by {}; by class: {classes} (what no pool names \
         is with the required){heaps}; {}{staging_text}; non-local memory: {} MB in use of {} MB",
        mb(f.target()),
        mb(f.budget),
        if f.budget < f.system { " (--card-budget)" } else { "" },
        if f.used > f.target() { "over" } else { "under" },
        mb(f.used.abs_diff(f.target())),
        since_line(&c),
        mb(snapshot.non_local_used),
        mb(snapshot.non_local_budget),
    )
}

/// The counts `c` of [`line`], taken since the last line.
fn since_line(c: &[u64; COUNTS]) -> String {
    let mb = |b: u64| b >> 20;
    format!(
        "since the last line: {} of {} looks over the target, {} kept textures dropped for it ({} MB) and {} for the \
         kept side's ceiling ({} MB), {} textures placed in a heap made past the target, {} given a heap of their own; \
         of {} streamed textures placed {} on 4 KiB, {} MB less than at 64 KiB; {} heap drains rejected, \
         {} host texture requests refused",
        c[LOOKS_OVER],
        c[LOOKS],
        c[KEPT_DROPPED],
        mb(c[KEPT_DROPPED_BYTES]),
        c[KEPT_CEILING],
        mb(c[KEPT_CEILING_BYTES]),
        c[PAST_TARGET],
        c[OWN_HEAP],
        c[PLACED],
        c[PLACED_SMALL],
        mb(c[PLACED_SMALL_SAVED]),
        c[DRAIN_REJECTED],
        c[DRIVER_REFUSED],
    )
}
#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::sync::atomic::AtomicUsize;

    use super::*;

    #[test]
    fn an_unavailable_budget_worker_refreshes_each_stale_look_once() {
        let pending = AtomicBool::new(false);
        let room = AtomicU64::new(0);
        let pause = AtomicU64::new(0);
        for frame in 1..=2 {
            let fresh = poke_budget_worker(frame, &pending, || None, || {
                assert_eq!(poke_budget_worker(frame, &pending, || None, || 0), None);
                let left = (300 - frame * 50) << 20;
                publish_room(&room, Some(left));
                publish_room(&pause, Some(left));
                left
            });
            assert_eq!(fresh, Some((300 - frame * 50) << 20));
            assert_eq!(read_room(&room), (frame, fresh));
            assert_eq!(read_room(&pause), (frame, fresh));
            assert!(!pending.load(Acquire));
        }
    }

    #[test]
    fn a_look_is_read_with_its_own_room() {
        let word = AtomicU64::new(NO_FIGURES as u64);
        assert_eq!(read_room(&word), (0, None));
        publish_room(&word, Some(300 << 20));
        assert_eq!(read_room(&word), (1, Some(300 << 20)));
        // Rounded down to the pager's 64 KiB, never up past what was seen.
        publish_room(&word, Some((1 << 20) + 1));
        assert_eq!(read_room(&word), (2, Some(1 << 20)));
        publish_room(&word, None);
        assert_eq!(read_room(&word), (3, None));
        // More room than the word holds: the most it holds, still a room.
        publish_room(&word, Some(u64::MAX));
        assert_eq!(read_room(&word), (4, Some(u64::from(NO_FIGURES - 1) * ROOM_UNIT)));
        // The count wraps at 32 bits.
        word.store((0xFFFF_FFFF << 32) | u64::from(NO_FIGURES), Relaxed);
        publish_room(&word, Some(ROOM_UNIT));
        assert_eq!(read_room(&word), (0, Some(ROOM_UNIT)));
    }

    #[test]
    fn compaction_refusals_do_not_inflate_no_room() {
        let mut counts = [0; COUNTS];
        for (reason, n) in [(Refusal::Rejected, 2), (Refusal::Driver, 3), (Refusal::NoFit, 1)] {
            counts[reason.index()] += n;
        }
        assert_eq!(counts[PAST_TARGET], 1);
        assert_eq!(counts[DRAIN_REJECTED], 2);
        assert_eq!(counts[DRIVER_REFUSED], 3);
    }

    /// A kept texture dropped for the card's target and those dropped for
    /// the kept side's own ceiling land in counts of their own, of sizes
    /// that differ per reason, so one counted under the other shows.
    #[test]
    fn kept_drops_are_counted_by_their_reason() {
        let count: [AtomicU64; COUNTS] = std::array::from_fn(|_| AtomicU64::new(0));
        count_kept_drop(&count, KeptDrop::Target, 5 << 20);
        count_kept_drop(&count, KeptDrop::Ceiling, 3 << 20);
        count_kept_drop(&count, KeptDrop::Ceiling, 4 << 20);
        let c: [u64; COUNTS] = std::array::from_fn(|i| count[i].load(Relaxed));
        let mut want = [0u64; COUNTS];
        want[KEPT_DROPPED] = 1;
        want[KEPT_DROPPED_BYTES] = 5 << 20;
        want[KEPT_CEILING] = 2;
        want[KEPT_CEILING_BYTES] = 7 << 20;
        assert_eq!(c, want);
    }

    /// The line says the target's drops "for it" and the ceiling's apart,
    /// each with its own MB, among counts that all differ.
    #[test]
    fn the_line_says_the_targets_and_the_ceilings_drops_apart() {
        let mut c: [u64; COUNTS] = std::array::from_fn(|i| 100 + i as u64);
        c[KEPT_DROPPED] = 2;
        c[KEPT_DROPPED_BYTES] = 11 << 20;
        c[KEPT_CEILING] = 7;
        c[KEPT_CEILING_BYTES] = 13 << 20;
        let text = since_line(&c);
        assert!(
            text.contains("2 kept textures dropped for it (11 MB) and 7 for the kept side's ceiling (13 MB), "),
            "{text}"
        );
        assert!(text.starts_with("since the last line: 101 of 100 looks over the target, "), "{text}");
    }

    /// The room of the look with `count`, for the race test: a function of
    /// the count, so a read that pairs one look's count with another's room
    /// shows.
    fn room_of(count: u64) -> u64 {
        (count % 4093 + 1) * ROOM_UNIT
    }

    /// A reader must never take one look's count with another look's room.
    /// A writer publishes looks whose room is a function of their count
    /// while readers on other threads check every read against it; one word
    /// leaves no state between a look's room and its count for a reader to
    /// fall into.
    #[test]
    fn a_reader_never_pairs_one_looks_count_with_anothers_room() {
        static WORD: AtomicU64 = AtomicU64::new(NO_FIGURES as u64);
        static READING: AtomicUsize = AtomicUsize::new(0);
        static DONE: AtomicBool = AtomicBool::new(false);
        let readers: Vec<_> = (0..3)
            .map(|_| {
                std::thread::spawn(|| {
                    let (mut reads, mut last) = (0u64, 0u64);
                    loop {
                        let (count, room) = read_room(&WORD);
                        reads += 1;
                        if reads == 1 {
                            READING.fetch_add(1, Relaxed);
                        }
                        if count == 0 {
                            assert_eq!(room, None, "before the first look");
                        } else {
                            assert_eq!(room, Some(room_of(count)), "look {count} read with another look's room");
                        }
                        assert!(count >= last, "a look read before one already read");
                        last = count;
                        if DONE.load(Relaxed) {
                            break reads;
                        }
                    }
                })
            })
            .collect();
        // The looks start once every reader has read: on a loaded machine the
        // writer could otherwise publish them all before any reader ran.
        while READING.load(Relaxed) < readers.len() {
            std::thread::yield_now();
        }
        for count in 1..=200_000 {
            publish_room(&WORD, Some(room_of(count)));
        }
        DONE.store(true, Relaxed);
        let reads: u64 = readers.into_iter().map(|r| r.join().expect("a reader held")).sum();
        assert!(reads > 0);
        assert_eq!(read_room(&WORD), (200_000, Some(room_of(200_000))));
    }

    #[test]
    fn a_series_x_pool_at_1440p_with_dlss_shares_above_one_fifth_of_the_budget() {
        let mib = |n: u64| n << 20;
        // 639 members on a 12 GB RTX 4070 SUPER, 1968x1104 upscaled to 2560x1440.
        assert!(shares_by_need(true, Some(mib(11229)), mib(2774), false, None).is_some());
        assert!(shares_by_need(true, Some(mib(12000)), mib(2400), false, None).is_none());
        assert!(shares_by_need(true, Some(mib(12000)), mib(2400) + 1, false, None).is_some());
        assert!(shares_by_need(true, Some(mib(15200)), mib(2774), false, None).is_none());
        assert!(shares_by_need(false, Some(mib(11229)), mib(2774), false, None).is_none());
    }

    #[test]
    fn a_larger_card_shares_its_pool_only_where_the_pool_takes_much_of_it() {
        let mb = |n: u64| n << 20;
        // A 16 GB NVIDIA card on Windows (budget about 14.2 to 15.4 GiB): the
        // pool at native 4K as a Series X shares, at 1080p as a Series S not.
        assert!(shares_by_need(true, Some(mb(15200)), mb(5855), false, None).is_some());
        assert!(shares_by_need(true, Some(mb(16383)), mb(5855), false, None).is_some());
        assert!(shares_by_need(true, Some(mb(15200)), mb(1800), false, None).is_none());
        // The measured 12 GB figures of the rule (the card rule shares there
        // already in this tree, so they only show the arithmetic).
        assert!(shares_by_need(true, Some(mb(11323)), mb(5500), false, None).is_some());
        assert!(shares_by_need(true, Some(mb(12200)), mb(3400), false, None).is_some());
        // One of 24 GB has room for the pool at native 4K, on either side of
        // the quarter of its budget that pool comes to (when commit headroom is ample);
        // from the 16 GiB line on, no pool shares by its card budget alone.
        assert!(shares_by_need(true, Some(mb(23400)), mb(5855), true, Some(32 << 30)).is_none());
        assert!(shares_by_need(true, Some(mb(23500)), mb(5855), true, Some(32 << 30)).is_none());
        assert!(shares_by_need(true, Some(mb(16384)), mb(5855), false, None).is_none());
        assert!(shares_by_need(true, Some(mb(16384)), u64::MAX, false, None).is_none());
        // Switch off, another vendor's card or Wine: never by card budget need.
        assert!(shares_by_need(false, Some(mb(15200)), mb(5855), false, None).is_none());
        assert!(shares_by_need(false, Some(mb(15500)), mb(15000), false, None).is_none());
    }

    #[test]
    fn high_vram_native_windows_pool_shares_when_live_commit_headroom_is_tight() {
        for by_need in [false, true] {
            for budget in [None, Some(16 * GIB), Some(24 * GIB)] {
                let reason = |own, left| shares_by_need(by_need, budget, own, true, left);
                assert_eq!(reason(GIB, Some(3 * GIB - 1)), Some("live system commit headroom is under 3 GiB"));
                assert_eq!(reason(GIB, Some(3 * GIB)), None);
                assert_eq!(reason(2 * GIB, Some(4 * GIB)), None);
                assert_eq!(
                    reason(2 * GIB + 1, Some(4 * GIB)),
                    Some("separate allocations would take over 50% of live system commit headroom")
                );
                assert_eq!(reason(5500 * MIB, Some(24 * GIB)), None);
                assert_eq!(reason(5500 * MIB, None), None);
            }
        }
        // Wine or XIAOHU_ALIAS_SHARE=0 never shares via commit headroom.
        assert_eq!(shares_by_need(false, Some(24 * GIB), 5500 * MIB, false, Some(0)), None);
        assert_eq!(shares_by_need(false, Some(24 * GIB), u64::MAX, false, Some(GIB)), None);
        for pct in [SHARE_OVER, SHARE_COMMIT_OVER] {
            assert!(over_share_pct(u64::MAX, u64::MAX, pct));
            assert!(!over_share_pct(0, 0, pct));
        }
    }

    const MIB: u64 = 1 << 20;
    const GIB: u64 = 1 << 30;

    #[test]
    fn share_under_protects_up_to_12gb_and_avoids_16gb_plus() {
        assert_eq!(SHARE_UNDER, 12 * GIB);
        // 6 GB / 8 GB / 10 GB / 12 GB DXGI budgets (< 12 GiB) share the alias pool.
        assert!(5 * GIB < SHARE_UNDER);
        assert!(7 * GIB < SHARE_UNDER);
        assert!(9 * GIB < SHARE_UNDER);
        assert!(11_242 * MIB < SHARE_UNDER);
        assert!(11_349 * MIB < SHARE_UNDER);
        // 16 GB / 24 GB DXGI budgets (>= 12 GiB) skip sharing overhead.
        assert!(!(14_500 * MIB < SHARE_UNDER));
        assert!(!(15 * GIB < SHARE_UNDER));
        assert!(!(22 * GIB < SHARE_UNDER));
    }

    #[test]
    fn budget_smoother_averages_32_samples_and_ignores_zeros() {
        let mut s = BudgetSmoother::new();
        assert_eq!(s.push(0), 0);
        // 40 MiB driver wobble between 5120 and 5080 MiB averages cleanly.
        assert_eq!(s.push(5120 * MIB), 5120 * MIB);
        assert_eq!(s.push(5080 * MIB), 5100 * MIB);
        // Transient 0 reading does not drag down the rolling mean.
        assert_eq!(s.push(0), 5100 * MIB);

        // Fill full 32-sample window with 5000 MiB, then feed 32 samples of 5064 MiB.
        let mut s2 = BudgetSmoother::new();
        for _ in 0..STEADY_WINDOW {
            assert_eq!(s2.push(5000 * MIB), 5000 * MIB);
        }
        // Single 32 MiB drop barely moves the 32-sample mean (by 1 MiB, not 32 MiB).
        assert_eq!(s2.push(4968 * MIB), 4999 * MIB);
        // After 32 samples at 5064 MiB, the old samples have rolled out completely.
        let mut last = 0;
        for _ in 0..STEADY_WINDOW {
            last = s2.push(5064 * MIB);
        }
        assert_eq!(last, 5064 * MIB);
    }

    #[test]
    fn small_card_targets_do_not_double_subtract_fg_and_leave_12gb_24gb_untouched() {
        let margin = MARGIN_LEAST;
        let overhead = SMALL_CARD_OVERHEAD_DEFAULT_MB * MIB;
        let fg_2x = fg_headroom_for(1);
        assert_eq!(fg_headroom_for(0), 0);
        assert_eq!(fg_2x, 512 * MIB);

        // 12 GB (~11,000 MiB budget) and 24 GB (~23,000 MiB budget): 100% untouched, FG off or on.
        let b12 = 11_000 * MIB;
        let expected_12 = b12 - (b12 / 32).max(margin);
        assert_eq!(target_for(b12, margin, overhead, 0, false), expected_12);
        assert_eq!(target_for(b12, margin, overhead, fg_2x, false), expected_12);

        let b24 = 23_000 * MIB;
        let expected_24 = b24 - (b24 / 32).max(margin);
        assert_eq!(target_for(b24, margin, overhead, 0, false), expected_24);
        assert_eq!(target_for(b24, margin, overhead, fg_2x, false), expected_24);

        // 6 GB (~5,116 MiB DXGI budget): accounts for ~420-512 MiB DLSS/driver/swapchain overhead.
        let b6 = 5_116 * MIB;
        let full_6 = b6 - (b6 / 32).max(margin);
        let t6_off = target_for(b6, margin, overhead, 0, false);
        assert_eq!(t6_off, b6 - overhead);
        assert!(b6 - t6_off >= 420 * MIB, "6 GB card must leave >= 420 MiB unaccounted headroom");

        // 6 GB with FG on: min(small_card_target, full - fg), NOT (small_card_target - fg)!
        let t6_fg = target_for(b6, margin, overhead, fg_2x, false);
        assert_eq!(t6_fg, (b6 - overhead).min(full_6 - fg_2x));
        assert!(t6_fg > t6_off - fg_2x, "FG headroom must not double-subtract small-card overhead");

        // Large custom small-card overhead + FG on: still takes min, never double-subtracts.
        let big_oh = 1024 * MIB;
        assert_eq!(target_for(b6, margin, big_oh, fg_2x, false), b6 - big_oh);

        // 8 GB (~7,200 MiB DXGI budget): leaves 512 MiB overhead, NEVER capped to 50% (3,600 MiB).
        let b8 = 7_200 * MIB;
        let full_8 = b8 - (b8 / 32).max(margin);
        let t8_off = target_for(b8, margin, overhead, 0, false);
        assert_eq!(t8_off, b8 - overhead);
        assert!(t8_off > b8 * 85 / 100, "8 GB card must never be capped near 50%");

        let t8_fg = target_for(b8, margin, overhead, fg_2x, false);
        assert_eq!(t8_fg, (b8 - overhead).min(full_8 - fg_2x));
        assert!(t8_fg > b8 * 80 / 100);

        // Tight shared/commit pressure lowers target cleanly by TIGHT_TRIM_EXTRA.
        assert_eq!(target_for(b6, margin, overhead, 0, true), t6_off - TIGHT_TRIM_EXTRA);
    }

    /// The room is taken once on NVIDIA's 6 and 8 GB, and nowhere else.
    #[test]
    fn frame_generations_room_is_taken_once_on_nvidia_cards_of_6_and_8_gb_only() {
        const NVIDIA: u32 = crate::hwrt_policy::NVIDIA_VENDOR_ID;
        for own in [5_920, 6_144, 7_895, 8_192, 8_703] {
            assert!(fg_room_once_for(None, NVIDIA, own), "{own} MiB");
            assert!(fg_room_once_for(Some(true), NVIDIA, own), "{own} MiB");
            assert!(!fg_room_once_for(Some(false), NVIDIA, own), "{own} MiB");
            for other in [0x1002, 0x8086, 0] {
                assert!(!fg_room_once_for(None, other, own), "maker {other:#x}, {own} MiB");
                assert!(!fg_room_once_for(Some(true), other, own), "maker {other:#x}, {own} MiB");
            }
        }
        for own in [0, 4_095, 8_704, 10_053, 12_010, 16_384, 24_576] {
            assert!(!fg_room_once_for(Some(true), NVIDIA, own), "{own} MiB");
        }
    }

    /// The budgets of real cards: what Windows left an RTX 5060 in the world
    /// (7,066 MB) and an RTX 4050 laptop (5,152 MB), and what the launcher of
    /// 3.5.2 made of them.
    #[test]
    fn a_small_cards_target_with_each_generator() {
        use crate::dlssfg::Generator;
        let target = |budget_mb: u64, fg: u64| {
            target_for(budget_mb * MIB, MARGIN_LEAST, SMALL_CARD_OVERHEAD_DEFAULT_MB * MIB, fg, false)
        };
        for (windows, asked_dlss) in [(7_066u64, 6_620u64), (5_152, 4_864)] {
            let off = target(windows, 0);
            assert_eq!(off, (windows - 512) * MIB);
            // Until 3.6: the launcher's 512 MB and the engine's.
            let before = target(windows.min(asked_dlss), fg_headroom_for(1));
            let dlss = target(windows, fg_headroom_by(Generator::Dlss, 1));
            assert!(dlss >= before + 280 * MIB, "{windows}: {} MB more", (dlss - before) / MIB);
            // DLSS takes 357 to 706 MB as it starts: 732 stay free on the 8 GB card,
            // 673 on the 6 GB one.
            let free = windows * MIB - dlss;
            assert_eq!(free, (windows * MIB / 32).max(MARGIN_LEAST) + 512 * MIB);
            // The guard that lets generation go on asks for 384 MB.
            assert!(free >= 384 * MIB);
            for light in [Generator::Fsr, Generator::Mvfg] {
                assert_eq!(target(windows, fg_headroom_by(light, 1)), off, "{windows}, {}", light.name());
            }
        }
        // Frame generation off, whoever would generate: nothing.
        for generator in [Generator::Dlss, Generator::Fsr, Generator::Mvfg] {
            assert_eq!(fg_headroom_by(generator, 0), 0);
        }
        // DLSS keeps what it had, MVFG's further frames count.
        assert_eq!(fg_headroom_by(Generator::Dlss, 2), fg_headroom_for(2));
        assert_eq!(fg_headroom_by(Generator::Mvfg, 2), 192 * MIB);
    }

    #[test]
    fn streamlines_frames_have_room_on_a_12_gb_card() {
        // A 4070 as Windows leaves it, on the Series X profile, where the room counts.
        let budget = 10_826 * MIB;
        let target = |fg: u64| target_for_with_large_fg(budget, MARGIN_LEAST, 0, fg, false, true);
        let ours = fg_headroom_beside(1, 0, || panic!("Streamline is not there"));
        assert_eq!(ours, fg_headroom_for(1));
        assert_eq!(fg_headroom_beside(0, 1, || true), ours);
        assert_eq!(target(fg_headroom_beside(0, 1, || true)), target(0) - 512 * MIB);
        assert_eq!(fg_headroom_beside(0, 1, || false), 0, "as in 3.6");
        assert_eq!(fg_headroom_beside(0, 0, || panic!("frame generation is off")), 0);
    }

    #[test]
    fn mvfgs_further_frames_are_counted_by_their_pictures_on_every_card() {
        use crate::dlssfg::Generator;
        for generator in [Generator::Dlss, Generator::Fsr, Generator::Mvfg] {
            assert_eq!(fg_headroom_of_large(generator, 0, || true), 0);
            assert_eq!(fg_headroom_of_large(generator, 1, || true), 512 * MIB, "{}", generator.name());
        }
        assert_eq!(fg_headroom_of_large(Generator::Mvfg, 3, || true), 576 * MIB);
        assert_eq!(fg_headroom_of_large(Generator::Mvfg, 3, || false), 768 * MIB);
        assert_eq!(fg_headroom_of_large(Generator::Dlss, 3, || true), 768 * MIB);
    }

    #[test]
    fn may_place_and_shared_commit_pressure_signal() {
        let margin = MARGIN_LEAST;
        let overhead = SMALL_CARD_OVERHEAD_DEFAULT_MB * MIB;
        let fg_2x = fg_headroom_for(1);

        // 12 GB & 24 GB stay at classic 80% ceiling when not tight.
        let f12 = Figures { budget: 11_000 * MIB, system: 11_000 * MIB, used: 0 };
        assert_eq!(place_limit_for(f12, margin, overhead, 0, false), f12.budget / 10 * 8);
        assert_eq!(place_limit_for(f12, margin, overhead, fg_2x, false), f12.budget / 10 * 8);

        // 6 GB & 8 GB respect target() and tighten further when FG or shared/commit pressure is active.
        let f6 = Figures { budget: 5_116 * MIB, system: 5_116 * MIB, used: 0 };
        let lim6_off = place_limit_for(f6, margin, overhead, 0, false);
        let lim6_fg = place_limit_for(f6, margin, overhead, fg_2x, false);
        let lim6_tight = place_limit_for(f6, margin, overhead, 0, true);
        assert!(lim6_off < f6.budget / 10 * 8);
        assert!(lim6_fg < lim6_off);
        assert!(lim6_tight < lim6_off);

        // Shared >= 85% or OS commit < 2 GiB triggers pressure signal.
        let shared_budget = 8_000 * MIB;
        assert!(!is_shared_or_commit_tight(shared_budget, shared_budget * 84 / 100, Some(4 * GIB)));
        assert!(is_shared_or_commit_tight(shared_budget, shared_budget * 85 / 100, Some(4 * GIB)));
        assert!(is_shared_or_commit_tight(shared_budget, 0, Some(2 * GIB - 1)));
        assert!(!is_shared_or_commit_tight(shared_budget, 0, Some(2 * GIB)));
        assert!(!is_shared_or_commit_tight(0, 0, None));
    }

    #[test]
    fn card12_profile_decision_respects_budget_console_and_overrides() {
        use crate::console::Console;

        // 8 GB and 10 GB DXGI budgets stay on their own tiers, never triggering 12 GB profile.
        assert!(!decide_card12_profile(None, Console::SeriesX, Some(7_200 * MIB)));
        assert!(!decide_card12_profile(None, Console::SeriesX, Some(9_000 * MIB)));
        assert!(!decide_card12_profile(None, Console::SeriesX, Some(9_499 * MIB)));

        // 12 GB DXGI budgets (browser load 9,500-10,826 MB through clean 11,242-13,312 MB) on Series X turn ON.
        assert!(decide_card12_profile(None, Console::SeriesX, Some(9_500 * MIB)));
        assert!(decide_card12_profile(None, Console::SeriesX, Some(10_017 * MIB)));
        assert!(decide_card12_profile(None, Console::SeriesX, Some(10_400 * MIB)));
        assert!(decide_card12_profile(None, Console::SeriesX, Some(10_826 * MIB)));
        assert!(decide_card12_profile(None, Console::SeriesX, Some(11_242 * MIB)));
        assert!(decide_card12_profile(None, Console::SeriesX, Some(13_312 * MIB)));

        // 16 GB and 24 GB DXGI budgets (> 13 GiB) get nothing.
        assert!(!decide_card12_profile(None, Console::SeriesX, Some(13_313 * MIB)));
        assert!(!decide_card12_profile(None, Console::SeriesX, Some(14_800 * MIB)));
        assert!(!decide_card12_profile(None, Console::SeriesX, Some(22_500 * MIB)));

        // Series S stays untouched even on a 12 GB card.
        assert!(!decide_card12_profile(None, Console::SeriesS, Some(10_826 * MIB)));
        assert!(!decide_card12_profile(None, Console::SeriesS, Some(11_242 * MIB)));

        // Unknown budget stays off.
        assert!(!decide_card12_profile(None, Console::SeriesX, None));

        // Explicit off/on overrides always win.
        assert!(!decide_card12_profile(Some(false), Console::SeriesX, Some(10_400 * MIB)));
        assert!(decide_card12_profile(Some(true), Console::SeriesX, Some(15_000 * MIB)));
        assert!(decide_card12_profile(Some(true), Console::SeriesS, Some(10_400 * MIB)));

        // Env parser handles 0/off/false/no and 1/on/true/yes cleanly.
        for off in ["0", "off", "false", "no", " OFF "] {
            assert_eq!(parse_card12_env(Some(off)), Some(false));
        }
        for on in ["1", "on", "true", "yes", " ON "] {
            assert_eq!(parse_card12_env(Some(on)), Some(true));
        }
        for auto in [None, Some(""), Some("auto"), Some("other")] {
            assert_eq!(parse_card12_env(auto), None);
        }

        // Under 12 GB profile with 2x FG on a 10,400 MiB budget, target reserves FG headroom (~9,563 MiB, < 95%).
        let b10400 = 10_400 * MIB;
        let fg_2x = fg_headroom_for(1);
        let t_off = target_for_with_large_fg(b10400, MARGIN_LEAST, SMALL_CARD_OVERHEAD_DEFAULT_MB * MIB, fg_2x, false, false);
        let t_on = target_for_with_large_fg(b10400, MARGIN_LEAST, SMALL_CARD_OVERHEAD_DEFAULT_MB * MIB, fg_2x, false, true);
        assert_eq!(t_on, t_off - fg_2x);
        assert!(t_on < b10400 * 95 / 100);
        let f10400 = Figures { budget: b10400, system: 11_242 * MIB, used: 0 };
        let place = |fg, card12, fg_in_large| {
            place_limit_for_with_card12(f10400, MARGIN_LEAST, SMALL_CARD_OVERHEAD_DEFAULT_MB * MIB, fg, false, card12, fg_in_large)
        };
        assert!(place(fg_2x, true, true) < place(fg_2x, false, false));

        // `XIAOHU_FG_HEADROOM_IN_TARGET=1` without the profile (a 10 GB card):
        // copies leave the generator its room too, and only while it runs.
        assert!(place(fg_2x, false, true) < place(fg_2x, false, false));
        assert_eq!(place(0, false, true), place(0, false, false));
        // `=0` with the profile: the profile's ceiling without that room.
        assert!(place(fg_2x, true, false) > place(fg_2x, true, true));
        assert_eq!(place(fg_2x, true, false), place(0, true, true));
    }

    /// Two looks at once, as at the start: whichever is kept last, the look
    /// has the tracker's count, and a reservation by it is not turned away.
    #[test]
    fn a_look_kept_out_of_order_has_the_count_of_the_last_sample() {
        let tracker = crate::admission::Tracker::new();
        let mut look = Look {
            frame: 0,
            at: None,
            figures: None,
            shared_budget: 0,
            shared_used: 0,
            heaps: 0,
            smoother: BudgetSmoother::new(),
            avail_page_file: None,
            pressure_checked: None,
            watermarks: Watermarks::new(),
            placed_look: 0,
            room_look: 0,
            sample_gen: 0,
        };
        for swapped in [false, true] {
            let (a, b) = (tracker.begin_sample(), tracker.begin_sample());
            let (first, last) = if swapped { (b, a) } else { (a, b) };
            for sample in [first, last] {
                look.end_sample(sample, true);
                assert_eq!(look.sample_gen, tracker.sample_gen());
                let asked = tracker.try_reserve_card(look.sample_gen, None, 0, 1 << 16);
                assert!(matches!(asked, crate::admission::ReserveAttempt::Reserved(_)), "{asked:?}");
            }
        }
        assert_eq!(look.sample_gen, 2);
    }

    #[test]
    fn alias_share_override_accepts_switch_words_and_whitespace() {
        for on in ["1", "true", "TRUE", "on", " yes ", " 1 "] {
            assert_eq!(parse_alias_share_override(Some(OsStr::new(on))), Some(true), "{on:?}");
        }
        for off in ["0", "false", "FALSE", "off", " no ", " 0 "] {
            assert_eq!(parse_alias_share_override(Some(OsStr::new(off))), Some(false), "{off:?}");
        }
        for auto in [None, Some(""), Some("   "), Some("auto"), Some("maybe")] {
            assert_eq!(parse_alias_share_override(auto.map(OsStr::new)), None, "{auto:?}");
        }
    }

    const PRESSED: Sample = Sample { refused: 1000, card_over: false };
    const CALM: Sample = Sample { refused: 0, card_over: false };

    fn run(p: &mut Pressure, s: Sample, frames: u32) -> Vec<u32> {
        (0..frames).filter_map(|_| p.step(s)).collect()
    }

    #[test]
    fn far_bands_are_thinned_first_and_the_nearest_last() {
        for level in 0..=MOST_PRESSURE {
            for band in 0..3 {
                assert!(adaptive_drop(level, band) >= adaptive_drop(level, band + 1), "level {level} band {band}");
            }
            if level < MOST_PRESSURE {
                for band in 0..=3 {
                    assert!(adaptive_drop(level, band) <= adaptive_drop(level + 1, band));
                }
            }
        }
        assert_eq!((0..=3).map(|b| adaptive_drop(0, b)).collect::<Vec<_>>(), [0, 0, 0, 0]);
        assert_eq!((0..=3).map(|b| adaptive_drop(1, b)).collect::<Vec<_>>(), [1, 1, 0, 0]);
        assert_eq!((0..=3).map(|b| adaptive_drop(MOST_PRESSURE, b)).collect::<Vec<_>>(), [2, 2, 2, 2]);
    }

    #[test]
    fn a_card_with_room_is_never_thinned() {
        let mut p = Pressure::default();
        assert!(run(&mut p, CALM, 10_000).is_empty());
        assert_eq!(p.level, 0);
    }

    #[test]
    fn refusals_raise_fast_and_calm_lowers_slowly() {
        let mut p = Pressure::default();
        assert_eq!(run(&mut p, PRESSED, RAISE_FRAMES * MOST_PRESSURE), [1, 2, 3, 4]);
        // Held at the most.
        assert!(run(&mut p, PRESSED, 1000).is_empty());
        assert_eq!(run(&mut p, CALM, LOWER_FRAMES - 1), Vec::<u32>::new());
        assert_eq!(run(&mut p, CALM, 1), [3]);
        // The card past its target presses as refusals do.
        let mut q = Pressure::default();
        assert_eq!(run(&mut q, Sample { refused: 0, card_over: true }, RAISE_FRAMES), [1]);
    }

    #[test]
    fn calm_lowers_one_level_per_calm_down_to_zero() {
        let mut p = Pressure::default();
        assert_eq!(run(&mut p, PRESSED, RAISE_FRAMES * MOST_PRESSURE), [1, 2, 3, 4]);
        for level in (0..MOST_PRESSURE).rev() {
            assert!(run(&mut p, CALM, LOWER_FRAMES - 1).is_empty(), "lowered early to {}", p.level);
            assert_eq!(run(&mut p, CALM, 1), [level]);
        }
        assert!(run(&mut p, CALM, 10_000).is_empty());
        assert_eq!(p.level, 0);
    }

    #[test]
    fn a_small_cards_target_leaves_a_thirty_second_of_its_budget() {
        let base_target = |budget: u64| target_for(budget, MARGIN_LEAST, 0, 0, false);
        // A 6 GB laptop's budget: 5226 MB, the base target 163 MB under it
        // (when small-card unaccounted headroom is disabled).
        assert_eq!(base_target(5226 << 20) >> 20, 5226 - 5226 / 32 - 1);
        // A small budget keeps the least margin.
        assert_eq!(base_target(4096 << 20), (4096 - 160) << 20);
        // A large one a thirty-second (both directly and through Figures::target).
        assert_eq!(base_target(16 << 30), (16 << 30) - (512 << 20));
        let f = Figures { budget: 16 << 30, system: 16 << 30, used: 0 };
        assert_eq!(f.target(), (16 << 30) - (512 << 20));
    }

    #[test]
    fn the_card_past_its_target_thins_far_bands_only_and_holds() {
        const OVER: Sample = Sample { refused: 0, card_over: true };
        let mut p = Pressure::default();
        // Raised to the card's most and held there, however long.
        assert_eq!(run(&mut p, OVER, 100_000), (1..=CARD_OVER_MOST).collect::<Vec<_>>());
        // Refusals raise past it; the card past its target alone then
        // lowers back to its most, not below.
        let hot = Sample { refused: 5, card_over: true };
        assert_eq!(run(&mut p, hot, RAISE_FRAMES * 2), [3, 4]);
        let levels = run(&mut p, OVER, 1_000_000);
        assert_eq!(levels.last(), Some(&CARD_OVER_MOST));
        assert!(levels.iter().all(|&l| l >= CARD_OVER_MOST));
    }

    #[test]
    fn a_loading_screens_frames_do_not_run_the_pressures_clock() {
        // `seconds` of frames `every` microseconds apart: the steps taken.
        let steps = |every: u64, seconds: u64| {
            let next = AtomicU64::new(0);
            (0..seconds * 1_000_000 / every)
                .filter(|i| pressure_step_due(&next, 5_000_000 + i * every))
                .count() as u64
        };
        // Play: every frame steps.
        assert_eq!(steps(33_333, 10), 300);
        assert_eq!(steps(16_667, 10), 599);
        assert_eq!(steps(8_000, 10), 1_250);
        // A little faster than the interval: about 125 a second, not half.
        assert!((1_240..=1_251).contains(&steps(7_500, 10)));
        // A load at 1,700 frames a second: two seconds are no calm.
        assert!(steps(588, 2) <= 251);
        assert!(steps(588, 2) < u64::from(LOWER_FRAMES));

        // After a 10 s pause, one frame steps and immediate frames do not burst.
        let pause = AtomicU64::new(0);
        assert!(pressure_step_due(&pause, 5_000_000));
        assert!(pressure_step_due(&pause, 15_000_000));
        assert!(!pressure_step_due(&pause, 15_001_000));
        assert!(pressure_step_due(&pause, 15_008_000));

        // The end of a load as measured: calm for half a second (two steps down
        // to level 2), refused for some frames (two bounces back to level 4),
        // then calm for ~1 s (1,800 frames: one step down at bounces=2) and
        // refused again (third bounce). Stepped at every frame the longest calm
        // is asked for from then on.
        let load = |timed: bool| {
            let next = AtomicU64::new(0);
            let mut p = Pressure { level: MOST_PRESSURE, ..Pressure::NEW };
            let (mut at, mut refused) = (5_000_000, 0);
            for (frames, short) in [(910, 0), (20, 1), (1_810, 0), (20, 1)] {
                for _ in 0..frames {
                    at += 588;
                    refused += short;
                    if !timed || pressure_step_due(&next, at) {
                        p.step_with_decay(Sample { refused: std::mem::take(&mut refused), card_over: false }, false);
                    }
                }
            }
            (p.level, p.bounces)
        };
        assert_eq!(load(false), (MOST_PRESSURE, MOST_BOUNCES));
        assert_eq!(load(true), (MOST_PRESSURE, 0));
    }

    #[test]
    fn a_shortage_after_a_long_rest_does_not_pay_an_old_ones_calm() {
        const OVER: Sample = Sample { refused: 0, card_over: true };
        const SHORT: Sample = Sample { refused: 5, card_over: true };
        let old = Pressure { level: CARD_OVER_MOST, bounces: MOST_BOUNCES, since_lower: 10_000, ..Pressure::NEW };
        // The levels after `rest` frames held by the card alone, a burst of
        // refusals and two plain calms.
        let after = |rest: u32, new_spell: bool| {
            let mut p = old;
            let mut levels = Vec::new();
            for (s, frames) in [(OVER, rest), (SHORT, RAISE_FRAMES * 2), (OVER, LOWER_FRAMES * 2)] {
                levels.extend((0..frames).filter_map(|_| p.step_with(s, false, new_spell)));
            }
            levels
        };
        let long = LOWER_FRAMES << MOST_BOUNCES;
        assert_eq!(after(long, true), [3, 4, 3, 2], "the near textures are whole again after two calms");
        assert_eq!(after(long, false), [3, 4], "switched off: eight times as long for each level");
        assert_eq!(after(long - 1, true), [3, 4], "a shorter rest is the same spell");

        // A lowering undone soon after is a bounce as ever, however long the
        // rest a level above it was.
        let mut p = Pressure { level: 1, bounces: 1, ..Pressure::NEW };
        assert_eq!(run(&mut p, CALM, LOWER_FRAMES << 1), [0]);
        assert_eq!(run(&mut p, PRESSED, RAISE_FRAMES * 3), [1, 2, 3]);
        assert_eq!(p.bounces, MOST_BOUNCES);

        // Single refusals raise nothing and end no spell.
        let mut p = old;
        assert!(run(&mut p, OVER, long).is_empty());
        assert_eq!(p.step(SHORT), None);
        assert_eq!(p.step(OVER), None);
        assert_eq!(run(&mut p, SHORT, RAISE_FRAMES), [3]);
        assert_eq!(p.bounces, MOST_BOUNCES);
    }

    #[test]
    fn old_bounces_expire_only_after_a_full_quiet_interval_at_zero() {
        let mut p = Pressure { level: 1, bounces: MOST_BOUNCES, ..Pressure::NEW };
        assert_eq!(run(&mut p, CALM, LOWER_FRAMES << MOST_BOUNCES), [0]);
        assert_eq!(p.bounces, MOST_BOUNCES - 1);
        assert!(run(&mut p, CALM, LOWER_FRAMES - 1).is_empty());
        assert!(p.bounces > 0);
        assert_eq!(p.step(PRESSED), None);
        assert!(run(&mut p, CALM, LOWER_FRAMES - 1).is_empty());
        assert!(p.bounces > 0);
        assert_eq!(p.step(CALM), None);
        assert_eq!(p.bounces, 0);
        assert_eq!(run(&mut p, PRESSED, RAISE_FRAMES), [1]);
        assert_eq!(run(&mut p, CALM, LOWER_FRAMES), [0]);
    }

    #[test]
    fn a_lowering_undone_soon_after_asks_for_a_longer_calm() {
        let mut p = Pressure::default();
        run(&mut p, PRESSED, RAISE_FRAMES * 2);
        assert_eq!(p.level, 2);
        assert_eq!(run(&mut p, CALM, LOWER_FRAMES), [1]);
        // Pressed again at once: a bounce.
        assert_eq!(run(&mut p, PRESSED, RAISE_FRAMES), [2]);
        assert_eq!(p.bounces, 1);
        assert!(run(&mut p, CALM, LOWER_FRAMES * 2 - 1).is_empty());
        assert_eq!(run(&mut p, CALM, 1), [1]);
        // Bounces are bounded.
        for _ in 0..10 {
            run(&mut p, PRESSED, RAISE_FRAMES);
            run(&mut p, CALM, LOWER_FRAMES << MOST_BOUNCES);
        }
        assert!(p.bounces <= MOST_BOUNCES);
    }

    #[test]
    fn the_streaming_pause_has_a_spill_past_a_full_cards_target() {
        use crate::commit_pressure::CommitPressure::{Critical, Normal, Tight};
        const MB: u64 = 1 << 20;
        let budget = 6764 * MB;
        let target = Figures { budget, system: budget, used: 0 }.target();
        let at = |used, shared: [u64; 2], uma| {
            Snapshot::from_video_memory([budget, used, shared[0], shared[1]], 0, Some(uma))
        };
        let shared = [16000 * MB, 1000 * MB];
        let room = |used, free| pause_room_of(at(used, shared, false), 0, free, Some(Normal));
        assert_eq!(room(target, 0), PAUSE_SPILL);
        assert_eq!(room(target - 100 * MB, 0), 100 * MB + PAUSE_SPILL);
        assert_eq!(room(target, 400 * MB), 400 * MB + PAUSE_SPILL);
        // What the card is past its target by is taken from it, to nothing.
        assert_eq!(room(target + 200 * MB, 0), PAUSE_SPILL - 200 * MB);
        assert_eq!(room(target + PAUSE_SPILL + MB, 0), 0);
        // The shared memory's last 5% is not for it.
        assert_eq!(pause_room_of(at(target, [16000 * MB, 15100 * MB], false), 0, 0, Some(Normal)), 100 * MB);
        assert_eq!(pause_room_of(at(target, [16000 * MB, 15900 * MB], false), 0, 0, Some(Normal)), 0);
        // Nor is there any on UMA, with no figures of it, or with commit
        // nearly out; a tight commit still has it.
        assert_eq!(pause_room_of(at(target, shared, true), 0, 0, Some(Normal)), 0);
        assert_eq!(pause_room_of(at(target, [0, 0], false), 0, 0, Some(Normal)), 0);
        assert_eq!(pause_room_of(at(target, shared, false), 0, 0, Some(Critical)), 0);
        assert_eq!(pause_room_of(at(target, shared, false), 0, 0, Some(Tight)), PAUSE_SPILL);
        // A commit nobody reads is not one that is fine: only the card's own room.
        assert_eq!(pause_room_of(at(target, shared, false), 0, 0, None), 0);
        assert_eq!(pause_room_of(at(target - 100 * MB, shared, false), 0, 0, None), 100 * MB);
    }

    #[test]
    fn copies_are_packed_only_on_an_amd_card_short_of_memory() {
        let gb = |n: u64| n << 30;
        // A native Windows 8 GB AMD card (a budget of about 6.5 to 7.4 GB): packed.
        assert!(packs_on(true, false, gb(6) + (512 << 20)));
        assert!(packs_on(true, false, gb(10) - 1));
        // Under Wine/vkd3d-proton: copies stay committed by default even on a small AMD card.
        assert!(!packs_on(true, true, gb(6) + (512 << 20)));
        assert!(!packs_on(true, true, gb(10) - 1));
        // A larger AMD card, and any other vendor's: as before.
        assert!(!packs_on(true, false, gb(10)));
        assert!(!packs_on(true, false, gb(15)));
        assert!(!packs_on(false, false, gb(6)));
        assert!(!packs_on(false, false, gb(23)));
    }
    #[test]
    fn subtract_placed_since_preserves_concurrent_placements_and_saturates() {
        let placed = AtomicU64::new(100 * MIB);
        // Simulate another 30 MiB placed while async QueryVideoMemoryInfo ran.
        placed.fetch_add(30 * MIB, Relaxed);
        subtract_placed_since(&placed, 100 * MIB);
        assert_eq!(placed.load(Relaxed), 30 * MIB);
        // Saturates cleanly if counter was already smaller.
        subtract_placed_since(&placed, 50 * MIB);
        assert_eq!(placed.load(Relaxed), 0);
    }

    #[test]
    fn may_grow_fast_skips_d3d12ma_query_only_when_clearly_over_or_far_under_target() {
        let target = 10_000 * MIB;
        let block = 64 * MIB;
        // Already past target -> fast false.
        assert_eq!(may_grow_fast(target, target, block), Some(false));
        assert_eq!(may_grow_fast(target - 32 * MIB, target, block), Some(false));
        // More than 512 MiB headroom below target -> fast true.
        assert_eq!(may_grow_fast(6_000 * MIB, target, block), Some(true));
        assert_eq!(
            may_grow_fast(target - block - MAY_GROW_FAST_MARGIN, target, block),
            Some(true)
        );
        // Within 512 MiB of target -> None (must check exact texheap::bytes()).
        assert_eq!(
            may_grow_fast(target - block - MAY_GROW_FAST_MARGIN + 1, target, block),
            None
        );
        assert_eq!(may_grow_fast(target - block, target, block), None);
    }

    #[test]
    fn over_target_from_figures_tracks_target_threshold() {
        assert!(!over_target_from_figures(None));
        let budget = 10_000 * MIB;
        let under = Figures { budget, system: budget, used: 5_000 * MIB };
        assert!(!over_target_from_figures(Some(under)));
        let at_target = Figures { budget, system: budget, used: under.target() };
        assert!(over_target_from_figures(Some(at_target)));
        let over = Figures { budget, system: budget, used: under.target() + MIB };
        assert!(over_target_from_figures(Some(over)));
    }

    #[test]
    fn watermarks_6gb_and_8gb_two_level_hysteresis_and_invariant() {
        let mut wm = Watermarks::new();
        // Zero / missing budget always clears both watermarks.
        assert_eq!(wm.step(None, false), WatermarkState::default());
        assert_eq!(wm.step_values(0, 4096 * MIB, 0, true), WatermarkState::default());

        // 6 GB card: DXGI budget = 5160 MiB, target = 4648 MiB (512 MiB overhead).
        let budget = 5_160 * MIB;
        let target = 4_648 * MIB;

        // Comfortable: 3800 MiB used (1360 MiB headroom >= 1024 MiB).
        let s = wm.step_values(budget, 3_800 * MIB, target, false);
        assert_eq!(s, WatermarkState { trim_pressure: false, low_reserve: false });

        // Cross below 1024 MiB headroom: 4200 MiB used (960 MiB headroom < 1024 MiB) -> low_reserve ON, trim_pressure OFF.
        let s = wm.step_values(budget, 4_200 * MIB, target, false);
        assert_eq!(s, WatermarkState { trim_pressure: false, low_reserve: true });

        // Hysteresis holds low_reserve while headroom is between 1024 and 1280 MiB (4000 MiB used -> 1160 MiB headroom).
        let s = wm.step_values(budget, 4_000 * MIB, target, false);
        assert_eq!(s, WatermarkState { trim_pressure: false, low_reserve: true });

        // Drops to 3880 MiB used (1280 MiB headroom >= 1280 MiB) -> low_reserve clears.
        let s = wm.step_values(budget, 3_880 * MIB, target, false);
        assert_eq!(s, WatermarkState { trim_pressure: false, low_reserve: false });

        // Jump straight to target (4648 MiB): BOTH trim_pressure and low_reserve turn ON.
        let s = wm.step_values(budget, target, target, false);
        assert_eq!(s, WatermarkState { trim_pressure: true, low_reserve: true });

        // 100 MiB below target (4548 MiB): 256 MiB hysteresis keeps trim_pressure ON.
        let s = wm.step_values(budget, target - 100 * MIB, target, false);
        assert_eq!(s, WatermarkState { trim_pressure: true, low_reserve: true });

        // Exactly 256 MiB below target (4392 MiB): trim_pressure clears, low_reserve stays ON (headroom 768 MiB < 1280 MiB).
        let s = wm.step_values(budget, target - 256 * MIB, target, false);
        assert_eq!(s, WatermarkState { trim_pressure: false, low_reserve: true });

        // Shared/commit tightness on an 8 GB card only raises trim_pressure when local usage >= 75%.
        let mut wm8 = Watermarks::new();
        let b8 = 7_168 * MIB;
        let t8 = 6_656 * MIB;
        // 50% local usage + shared tight -> no false trigger.
        let s = wm8.step_values(b8, 3_584 * MIB, t8, true);
        assert_eq!(s, WatermarkState { trim_pressure: false, low_reserve: false });
        // 80% local usage (5734 MiB >= 5376 MiB) + shared tight -> triggers trim_pressure (and implies low_reserve).
        let s = wm8.step_values(b8, 5_734 * MIB, t8, true);
        assert_eq!(s, WatermarkState { trim_pressure: true, low_reserve: true });
        // Once shared tight clears, 5734 MiB is well below target - 256 MiB and has 1434 MiB >= 1280 MiB headroom -> both clear.
        let s = wm8.step_values(b8, 5_734 * MIB, t8, false);
        assert_eq!(s, WatermarkState { trim_pressure: false, low_reserve: false });
    }

    const SPARE_GB: u64 = 1 << 30;
    const SPARE_MB: u64 = 1 << 20;

    fn local_sample(budget: u64, used: u64) -> Snapshot {
        Snapshot::from_video_memory([budget, used, 0, 0], 0, Some(false))
    }

    fn spare_figures(budget: u64, used: u64) -> Option<Snapshot> {
        Some(local_sample(budget, used))
    }

    fn spare_target(budget: u64) -> u64 {
        local_sample(budget, 0).local.target()
    }

    #[test]
    fn the_ceiling_is_half_the_room_on_cards_of_4_8_and_16_gib() {
        for (budget, used) in [
            (4 * SPARE_GB, 3 * SPARE_GB),
            (8 * SPARE_GB, 6 * SPARE_GB),
            (16 * SPARE_GB, 14 * SPARE_GB),
        ] {
            let expected = (spare_target(budget).saturating_sub(used) / 2)
                .clamp(SPARE_LEAST, SPARE_MOST);
            assert_eq!(spare_bytes(spare_figures(budget, used), 0), expected);
        }
        assert_eq!(spare_bytes(spare_figures(8 * SPARE_GB, 6 * SPARE_GB), 0), 896 * SPARE_MB);
        assert_eq!(spare_bytes(spare_figures(16 * SPARE_GB, 14 * SPARE_GB), 0), 768 * SPARE_MB);
    }

    #[test]
    fn the_ceiling_never_passes_its_most_in_bytes() {
        assert_eq!(spare_bytes(spare_figures(16 * SPARE_GB, 8 * SPARE_GB), 0), SPARE_MOST);
        assert_eq!(spare_bytes(spare_figures(16 * SPARE_GB, 0), 0), SPARE_MOST);
    }

    #[test]
    fn the_ceiling_drops_to_its_least_at_the_target_and_past_it() {
        for budget in [4 * SPARE_GB, 8 * SPARE_GB, 16 * SPARE_GB] {
            for used in [
                spare_target(budget),
                spare_target(budget) + 1,
                budget,
                2 * budget,
            ] {
                assert_eq!(
                    spare_bytes(spare_figures(budget, used), 0),
                    SPARE_LEAST,
                    "{} GiB card, {} MB in use",
                    budget / SPARE_GB,
                    used / SPARE_MB
                );
            }
        }
    }

    #[test]
    fn the_ceiling_is_its_least_with_no_figures() {
        assert_eq!(spare_bytes(None, 0), SPARE_LEAST);
        assert_eq!(spare_bytes(None, 4 * SPARE_GB), SPARE_LEAST);
    }

    #[test]
    fn the_ceiling_is_bounded_in_bytes_for_every_use() {
        for budget in [4 * SPARE_GB, 8 * SPARE_GB, 16 * SPARE_GB] {
            for used in (0..=budget).step_by(32 << 20) {
                let most = spare_bytes(spare_figures(budget, used), 0);
                let half_room = spare_target(budget).saturating_sub(used) / 2;
                assert!(
                    (SPARE_LEAST..=SPARE_MOST).contains(&most)
                        && most <= half_room.max(SPARE_LEAST),
                    "{} GiB card, {} MB in use: {} MB",
                    budget / SPARE_GB,
                    used / SPARE_MB,
                    most / SPARE_MB
                );
            }
        }
    }

    #[test]
    fn the_heaps_kept_do_not_shrink_their_own_ceiling() {
        let without = spare_bytes(spare_figures(8 * SPARE_GB, 6 * SPARE_GB), 0);
        assert_eq!(
            spare_bytes(spare_figures(8 * SPARE_GB, 6 * SPARE_GB + without), without),
            without
        );
    }

    #[test]
    fn heaps_kept_at_the_ceiling_leave_the_use_under_the_target() {
        for budget in [4 * SPARE_GB, 8 * SPARE_GB, 16 * SPARE_GB] {
            for other in (0..=spare_target(budget)).step_by(32 << 20) {
                let kept = spare_bytes(spare_figures(budget, other), 0);
                if (spare_target(budget) - other) / 2 >= SPARE_LEAST {
                    assert!(
                        other + kept <= spare_target(budget),
                        "{} GiB card, {} MB in use besides the heaps",
                        budget / SPARE_GB,
                        other / SPARE_MB
                    );
                }
            }
        }
    }

    #[test]
    fn non_local_sample_preserves_both_segments_and_only_caps_local_memory() {
        let s = Snapshot::from_video_memory([12 * SPARE_GB, 6 * SPARE_GB, 10 * SPARE_GB, 9 * SPARE_GB], 8 * SPARE_GB, Some(false));
        assert_eq!((s.local.system, s.local.budget, s.local.used), (12 * SPARE_GB, 8 * SPARE_GB, 6 * SPARE_GB));
        assert_eq!((s.non_local_budget, s.non_local_used), (10 * SPARE_GB, 9 * SPARE_GB));
        assert_eq!(s.local.target(), 7936 * SPARE_MB);
        let counts = [17, 4, 5, 6 * SPARE_MB, 7, 8, 19, 10, 11 * SPARE_MB, 12, 13 * SPARE_MB, 14, 15];
        assert_eq!(
            format_budget_line(s, "cache 0", "; heaps", counts, [3, 1, 2, 0, 0]),
            "; the card's budget: target 7936 of a budget of 8192 (--card-budget), the use under it by 1792; \
             by class: cache 0 (what no pool names is with the required); heaps; since the last line: \
             4 of 17 looks over the target, 5 kept textures dropped for it (6 MB) and 12 for the kept side's \
             ceiling (13 MB), 7 textures placed in a heap made past the target, 8 given a heap of their own; \
             of 19 streamed textures placed 10 on 4 KiB, 11 MB less than at 64 KiB; 14 heap drains rejected, \
             15 host texture requests refused; staging placed: 3 card-mapped, \
             1 upload fallback, 2 upload over-budget; non-local memory: 9216 MB in use of 10240 MB"
        );
    }

    #[test]
    fn zero_local_budget_does_not_thin_textures_without_refusals() {
        let s = Snapshot::from_video_memory([0, 4 * SPARE_GB, SPARE_GB, SPARE_GB], 0, Some(false));
        let sample = Sample { card_over: s.under_pressure(), ..CALM };
        let mut p = Pressure::default();
        assert!(run(&mut p, sample, RAISE_FRAMES * 2).is_empty());
        assert_eq!(run(&mut p, PRESSED, RAISE_FRAMES), [1]);
        assert!(local_sample(4 * SPARE_GB, 4 * SPARE_GB).under_pressure());
    }

    #[test]
    fn a_refusal_the_budget_rises_for_is_no_shortage() {
        assert_eq!(shortage(5, 3, false), 5);
        assert_eq!(shortage(5, 3, true), 2, "those for room or at the commit limit stay");
        assert_eq!(shortage(5, 5, true), 0);
    }

    #[test]
    fn free_space_in_the_texture_heaps_is_room_but_for_the_spare_heap() {
        let f = local_sample(8 * SPARE_GB, 7936 * SPARE_MB).local;
        assert_eq!(f.target(), 7936 * SPARE_MB);
        assert_eq!(pool_growth_room(f, [0, 0], 64 * SPARE_MB), 0);
        assert_eq!(pool_growth_room(f, [1000 * SPARE_MB, 700 * SPARE_MB], 64 * SPARE_MB), 236 * SPARE_MB);
        assert_eq!(pool_growth_room(f, [1000 * SPARE_MB, 990 * SPARE_MB], 64 * SPARE_MB), 0);
        let over = local_sample(8 * SPARE_GB, 8000 * SPARE_MB).local;
        assert_eq!(pool_growth_room(over, [1000 * SPARE_MB, 700 * SPARE_MB], 64 * SPARE_MB), 172 * SPARE_MB);
    }

    /// A first budget of 0, or none, says nothing of the card: neither the 12 GB
    /// profile nor what goes by [`sized`] is decided by it for the run.
    #[test]
    fn a_first_budget_of_zero_decides_nothing_for_the_run() {
        let name = "a_first_budget_of_zero_decides_nothing_for_the_run";
        let envs = [("XIAOHU_CARD12_PROFILE", ""), ("VICTORY_CARD12_PROFILE", "")];
        crate::host::alone_in_process::alone(module_path!(), name, &envs, || {
            let look = |budget| publish_last_local(Some(local_sample(budget, 0).local));
            assert!(!init_card12_profile(None));
            assert!(!init_card12_profile(Some(0)));
            assert!(!card12_profile(), "no look yet");
            look(BudgetSmoother::new().push(0));
            assert!(!card12_profile());
            look(11 * SPARE_GB);
            assert!(card12_profile(), "a 12 GB card, and its first budget was 0");
            // Decided now, whatever the budget does.
            look(15 * SPARE_GB);
            assert!(card12_profile());
        });
        assert!(sized(None).is_none());
        assert!(sized(Some(local_sample(0, SPARE_GB).local)).is_none());
        assert!(sized(Some(local_sample(15 * SPARE_GB, 0).local)).is_some_and(|f| f.budget >= SHARE_UNDER));
    }

    #[test]
    fn local_use_past_the_target_alone_applies_pressure() {
        assert!(!local_sample(8 * SPARE_GB, 7936 * SPARE_MB).under_pressure());
        assert!(local_sample(8 * SPARE_GB, 7936 * SPARE_MB + 1).under_pressure());
    }

    #[test]
    fn tight_shared_memory_allows_one_placement_across_three_quarters() {
        let s = Snapshot::from_video_memory([8 * SPARE_GB, 5632 * SPARE_MB, 1000 * SPARE_MB, 950 * SPARE_MB], 0, Some(false));
        let placed = AtomicU64::new(0);
        let reserve = |bytes| reserve_place_with(&placed, || (Some(s), 0), bytes);
        assert!(reserve(SPARE_GB).is_none(), "6.5 GiB exceeds the normal 80% limit");
        assert!(reserve(640 * SPARE_MB).is_some(), "6.125 GiB fits under 80%");
        assert!(reserve(1).is_none(), "the previous reservation already crossed 75%");
    }

    #[test]
    fn one_byte_below_three_quarters_keeps_normal_room_with_tight_shared_memory() {
        // A fractional threshold starts at the first whole byte at or above 75%.
        for (budget, used) in [(8 * SPARE_GB, 6 * SPARE_GB - 1), (8 * SPARE_GB + 1, 6 * SPARE_GB)] {
            let s = Snapshot::from_video_memory([budget, used, SPARE_GB, SPARE_GB], 0, Some(false));
            assert!(!s.spill_pressure());
            assert_eq!(spare_bytes(Some(s), 0), 896 * SPARE_MB);
            let placed = AtomicU64::new(0);
            assert!(reserve_place_with(&placed, || (Some(s), 0), 1).is_some());
            assert!(reserve_place_with(&placed, || (Some(s), 0), 1).is_none());
        }
    }

    #[test]
    fn non_local_pressure_limits_idle_heaps_and_optional_placements() {
        for shared in [950 * SPARE_MB, 1000 * SPARE_MB, u64::MAX] {
            let s = Snapshot::from_video_memory([8 * SPARE_GB, 6 * SPARE_GB, 1000 * SPARE_MB, shared], 0, Some(false));
            let sample = Sample { card_over: s.under_pressure(), ..CALM };
            let mut p = Pressure::default();
            assert_eq!(run(&mut p, sample, RAISE_FRAMES * 3), [1, 2]);
            assert_eq!(run(&mut p, CALM, LOWER_FRAMES), [1]);
            assert_eq!(spare_bytes(Some(s), 512 * SPARE_MB), SPARE_LEAST);
            let placed = AtomicU64::new(0);
            assert!(reserve_place_with(&placed, || (Some(s), 0), 32 * SPARE_MB).is_none());
            assert_eq!(placed.load(Relaxed), 0);
        }
    }

    #[test]
    fn non_local_limit_counts_reservations_between_looks_and_recovers() {
        let placed = AtomicU64::new(0);
        let sample = |shared| Snapshot::from_video_memory([8 * SPARE_GB, 6 * SPARE_GB - 32 * SPARE_MB, SPARE_GB, shared], 0, Some(false));
        let tight = sample(SPARE_GB);
        let held = reserve_place_with(&placed, || (Some(tight), 0), 32 * SPARE_MB).expect("fits up to 75%");
        assert!(reserve_place_with(&placed, || (Some(tight), 0), 1).is_none());
        release_place_word(&placed, held);
        assert!(reserve_place_with(&placed, || (Some(tight), 0), 1).is_some());
        let next = reset_placed_word(&placed);
        assert!(reserve_place_with(&placed, || (Some(sample(0)), next), 64 * SPARE_MB).is_some());
    }

    #[test]
    fn non_local_usage_alone_does_not_constrain_a_card_with_room_or_uma() {
        for (used, budget, shared, uma) in [
            (6 * SPARE_GB, 1000 * SPARE_MB, 950 * SPARE_MB - 1, Some(false)),
            (6 * SPARE_GB, 0, u64::MAX, Some(false)),
            (6 * SPARE_GB, 1000 * SPARE_MB, 1100 * SPARE_MB, Some(true)),
            (6 * SPARE_GB, 1000 * SPARE_MB, 1100 * SPARE_MB, None),
            (4 * SPARE_GB, 1000 * SPARE_MB, 1100 * SPARE_MB, Some(false)),
        ] {
            let s = Snapshot::from_video_memory([8 * SPARE_GB, used, budget, shared], 0, uma);
            assert!(!s.under_pressure(), "{s:?}");
            assert_eq!(spare_bytes(Some(s), 0), spare_bytes(spare_figures(8 * SPARE_GB, used), 0));
            let placed = AtomicU64::new(0);
            assert!(reserve_place_with(&placed, || (Some(s), 0), 32 * SPARE_MB).is_some(), "{s:?}");
        }
    }

    #[test]
    fn failed_place_reservation_refunds_budget_within_same_look() {
        let placed = AtomicU64::new(0);
        let budget = 8u64 << 30;
        let cap = budget / 10 * 8;
        let figures = Some(local_sample(budget, cap - (40 << 20)));

        let res_32 = reserve_place_with(&placed, || (figures, 0), 32 << 20)
            .expect("32 MiB fits under 40 MiB headroom");
        assert!(
            reserve_place_with(&placed, || (figures, 0), 16 << 20).is_none(),
            "held 32 MiB reservation must block another 16 MiB within 40 MiB headroom"
        );

        release_place_word(&placed, res_32);

        let res_16a = reserve_place_with(&placed, || (figures, 0), 16 << 20)
            .expect("releasing failed 32 MiB reservation must unblock 16 MiB");
        let res_16b = reserve_place_with(&placed, || (figures, 0), 16 << 20)
            .expect("second 16 MiB fits under 40 MiB headroom");
        assert!(reserve_place_with(&placed, || (figures, 0), 16 << 20).is_none());
        release_place_word(&placed, res_16a);
        release_place_word(&placed, res_16b);
        assert_eq!(placed.load(Relaxed) & PLACED_UNITS_MASK, 0);
    }

    #[test]
    fn stale_place_reservation_after_reset_does_not_refund_new_look() {
        let placed = AtomicU64::new(0);
        let budget = 8u64 << 30;
        let cap = budget / 10 * 8;
        let figures = Some(local_sample(budget, cap - (40 << 20)));

        let stale = reserve_place_with(&placed, || (figures, 0), 32 << 20)
            .expect("32 MiB fits in look 0");
        let look1 = reset_placed_word(&placed);
        assert_eq!(look1, 1);

        let current = reserve_place_with(&placed, || (figures, look1), 16 << 20)
            .expect("16 MiB fits in look 1");
        release_place_word(&placed, stale);

        assert_eq!(
            placed.load(Relaxed) & PLACED_UNITS_MASK,
            (16 << 20) / PLACED_UNIT,
            "stale release from look 0 must not refund or underflow look 1"
        );
        assert!(
            reserve_place_with(&placed, || (figures, look1), 32 << 20).is_none(),
            "look 1 must retain its 16 MiB reservation after stale release"
        );

        release_place_word(&placed, current);
        assert_eq!(placed.load(Relaxed) & PLACED_UNITS_MASK, 0);
    }

    #[test]
    fn advance_placed_word_carrying_delta_preserves_inflight_and_bumps_look() {
        let placed = AtomicU64::new(0);
        let budget = 12u64 << 30;
        let cap = budget / 10 * 8;
        let figures = Some(local_sample(budget, cap - (80 << 20)));

        let _r0 = reserve_place_with(&placed, || (figures, 0), 32 << 20).unwrap();
        let before_query = placed.load(Acquire);
        // Simulate an allocation that landed while DXGI QueryVideoMemoryInfo was in flight.
        let r_inflight = reserve_place_with(&placed, || (figures, 0), 16 << 20).unwrap();
        let look1 = advance_placed_word_carrying_delta(&placed, before_query);
        assert_eq!(look1, 1);
        assert_eq!(
            placed.load(Acquire) & PLACED_UNITS_MASK,
            (16 << 20) / PLACED_UNIT,
            "only the 16 MiB reserved during the in-flight query should carry into look 1"
        );
        // Stale release from look 0 must not corrupt look 1's carried units.
        release_place_word(&placed, r_inflight);
        assert_eq!(placed.load(Acquire) & PLACED_UNITS_MASK, (16 << 20) / PLACED_UNIT);
    }

    #[test]
    fn a_second_startup_look_keeps_reservations_after_the_first() {
        let placed = AtomicU64::new(0);
        let before = placed.load(Acquire);
        let first = advance_placed_word_carrying_delta(&placed, before);
        let figures = Some(local_sample(12 << 30, 0));
        let _reserved = reserve_place_with(&placed, || (figures, first), 256 << 10).unwrap();
        let second = advance_placed_word_carrying_delta(&placed, before);
        assert_eq!(second, 2);
        assert_eq!(current_placed_bytes(&placed, second), Some(256 << 10));
    }

    #[test]
    fn reserve_place_without_figures_allows_placement_and_ignores_release() {
        let placed = AtomicU64::new(0);
        let res = reserve_place_with(&placed, || (None, 0), 32 << 20)
            .expect("no-figures path permits placement");
        assert_eq!(res, PlaceReservation { look: 0, units: 0 });
        assert_eq!(placed.load(Relaxed), 0);
        release_place_word(&placed, res);
        assert_eq!(placed.load(Relaxed), 0);
    }

    #[test]
    fn staging_line_adds_the_l0_counts_only_when_there_are_any() {
        let line = format_no_figures_line([0, 0, 0, 7, 2]);
        assert!(line.ends_with(", 7 system L0, 2 upload after L0 refused"), "{line}");
        assert!(!format_no_figures_line([3, 1, 2, 0, 0]).contains("L0"));
    }

    #[test]
    fn no_figures_line_reports_staging_placements() {
        let line = format_no_figures_line([3, 1, 2, 0, 0]);
        assert!(
            line.contains(
                "; staging placed: 3 card-mapped, 1 upload fallback, 2 upload over-budget"
            ),
            "{line}"
        );
    }

    #[test]
    fn concurrent_stale_figures_cannot_reserve_against_tighter_new_look() {
        let budget = 8u64 << 30;
        let cap = budget / 10 * 8;
        let loose = local_sample(budget, cap - (40 << 20));
        let tight = local_sample(budget, cap - (8 << 20));
        for _ in 0..200 {
            let placed = std::sync::Arc::new(AtomicU64::new(0));
            let state = std::sync::Arc::new(Mutex::new((Some(loose), 0u64)));
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));

            let (p1, s1, b1) = (placed.clone(), state.clone(), barrier.clone());
            let refresher = std::thread::spawn(move || {
                b1.wait();
                let mut guard = s1.lock().unwrap();
                let new_look = reset_placed_word(&*p1);
                *guard = (Some(tight), new_look);
            });

            let (p2, s2, b2) = (placed.clone(), state.clone(), barrier.clone());
            let reserver = std::thread::spawn(move || {
                b2.wait();
                reserve_place_with(&*p2, || *s2.lock().unwrap(), 32 << 20)
            });

            refresher.join().expect("refresher");
            let got = reserver.join().expect("reserver");
            if let Some(res) = got {
                assert_eq!(
                    res.look, 0,
                    "stale 40 MiB snapshot must never reserve 32 MiB against tighter look 1"
                );
            }
        }
    }

    #[test]
    fn concurrent_stale_release_does_not_corrupt_new_look_reservation() {
        let budget = 8u64 << 30;
        let cap = budget / 10 * 8;
        let loose = local_sample(budget, cap - (40 << 20));
        for _ in 0..200 {
            let placed = std::sync::Arc::new(AtomicU64::new(0));
            let state = std::sync::Arc::new(Mutex::new((Some(loose), 0u64)));
            let look0_res = reserve_place_with(&*placed, || (Some(loose), 0), 32 << 20)
                .expect("look 0 reservation fits");
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));

            let (p1, b1) = (placed.clone(), barrier.clone());
            let releaser = std::thread::spawn(move || {
                b1.wait();
                release_place_word(&*p1, look0_res);
            });

            let (p2, s2, b2) = (placed.clone(), state.clone(), barrier.clone());
            let refresher = std::thread::spawn(move || {
                b2.wait();
                let new_look = {
                    let mut guard = s2.lock().unwrap();
                    let next = reset_placed_word(&*p2);
                    *guard = (Some(loose), next);
                    next
                };
                reserve_place_with(&*p2, || (Some(loose), new_look), 16 << 20)
                    .expect("16 MiB fits in look 1")
            });

            releaser.join().expect("releaser");
            let look1_res = refresher.join().expect("refresher");
            assert_eq!(look1_res.look, 1);
            assert_eq!(
                placed.load_acquire() & PLACED_UNITS_MASK,
                (16 << 20) / PLACED_UNIT,
                "stale look 0 release must never reduce look 1 reserved units"
            );
        }
    }

    fn run_fast(p: &mut Pressure, s: FastSample, frames: u32) -> Vec<u32> {
        (0..frames).filter_map(|_| p.step_fast(s)).collect()
    }

    #[test]
    fn cardmem_fast_lower_switch_defaults_off_and_honors_alias() {
        use std::process::Command;

        const CHILD: &str = "XIAOHU_TEST_FAST_LOWER_CHILD";
        const EXPECT: &str = "XIAOHU_TEST_FAST_LOWER_EXPECT";

        if std::env::var(CHILD).as_deref() != Ok("1") {
            let current = std::thread::current();
            let test = current.name().unwrap();
            let cases: &[(Option<&str>, Option<&str>, bool)] = &[
                (None, None, false),
                (Some("0"), None, false),
                (Some("1"), None, true),
                (None, Some("1"), true),
                (Some("0"), Some("1"), false),
                (Some("1"), Some("0"), true),
            ];
            for &(primary, alias, expect) in cases {
                let mut child = Command::new(std::env::current_exe().unwrap());
                child
                    .args(["--exact", test])
                    .env(CHILD, "1")
                    .env(EXPECT, if expect { "1" } else { "0" })
                    .env_remove("XIAOHU_CARDMEM_FAST_LOWER")
                    .env_remove("VICTORY_CARDMEM_FAST_LOWER");
                if let Some(v) = primary {
                    child.env("XIAOHU_CARDMEM_FAST_LOWER", v);
                }
                if let Some(v) = alias {
                    child.env("VICTORY_CARDMEM_FAST_LOWER", v);
                }
                assert!(
                    child.status().unwrap().success(),
                    "child failed for primary={primary:?} alias={alias:?} expect={expect}"
                );
            }
            return;
        }

        let expect = std::env::var(EXPECT).as_deref() == Ok("1");
        assert!(!crate::perf_flags::cardmem_fast_lower());
        crate::perf_flags::init_cardmem_fast_lower();
        assert_eq!(crate::perf_flags::cardmem_fast_lower(), expect);
        // Second init is a no-op and preserves the latched value.
        crate::perf_flags::init_cardmem_fast_lower();
        assert_eq!(crate::perf_flags::cardmem_fast_lower(), expect);
        // When off, fast_lower_status_line is empty so the default line is unchanged.
        assert_eq!(fast_lower_status_line().is_empty(), !expect);
    }

    #[test]
    fn adaptive_drop_fast_steps_by_at_most_one_mip_and_protects_near_band() {
        let expected_drops: [[u32; 4]; 5] = [
            [0, 0, 0, 0],
            [1, 1, 0, 0],
            [2, 1, 1, 0],
            [3, 2, 1, 1],
            [3, 2, 2, 2],
        ];
        let expected_effective: [[u32; 4]; 5] = [
            [0, 1, 2, 3],
            [0, 0, 2, 3],
            [0, 0, 1, 3],
            [0, 0, 1, 2],
            [0, 0, 0, 1],
        ];
        let bands = [0u32, 1, 2, 3];
        for level in 0..=MOST_PRESSURE {
            let drops = bands.map(|b| adaptive_drop_fast(level, b));
            assert_eq!(drops, expected_drops[level as usize], "level {level}");
            for b in 0..3 {
                assert!(drops[b] >= drops[b + 1], "level {level} band {b}");
            }
            if level > 0 {
                for b in 0..=3 {
                    let prev = adaptive_drop_fast(level - 1, b);
                    assert!(
                        (prev..=prev + 1).contains(&drops[b as usize]),
                        "level {level} band {b} jumped from {prev} to {}",
                        drops[b as usize]
                    );
                }
            }
            // Mirror stream_band's saturating subtraction at band 0.
            assert_eq!(
                bands.map(|b| b.saturating_sub(drops[b as usize])),
                expected_effective[level as usize],
                "effective bands at level {level}"
            );
        }
        // Nearest band 3 stays untouched through level 2.
        assert_eq!(adaptive_drop_fast(2, 3), 0);
        assert_eq!(adaptive_drop_fast(3, 3), 1);
        assert_eq!(adaptive_drop_fast(4, 3), 2);
    }

    #[test]
    fn pressure_floor_separates_room_margin_spill_over_budget_and_zero_budget() {
        let zero = Snapshot::from_video_memory([0, 4 * SPARE_GB, SPARE_GB, SPARE_GB], 0, Some(false));
        assert_eq!(zero.pressure_floor(), None);

        let budget = 8 * SPARE_GB;
        let target = local_sample(budget, 0).local.target();
        assert_eq!(local_sample(budget, target - 1).pressure_floor(), Some(0));
        assert_eq!(local_sample(budget, target).pressure_floor(), Some(0));
        assert_eq!(local_sample(budget, target + 1).pressure_floor(), Some(CARD_OVER_MOST));
        assert_eq!(local_sample(budget, budget).pressure_floor(), Some(CARD_OVER_MOST));
        assert_eq!(local_sample(budget, budget + 1).pressure_floor(), Some(MOST_PRESSURE));

        // Discrete non-local spill pressure while under local budget asks for CARD_OVER_MOST (2).
        let spill = Snapshot::from_video_memory(
            [budget, (budget / 4) * 3, 1000 * SPARE_MB, 950 * SPARE_MB],
            0,
            Some(false),
        );
        assert_eq!(spill.pressure_floor(), Some(CARD_OVER_MOST));
    }

    #[test]
    fn fast_lower_recovers_every_150_calm_frames_and_keeps_room_untouched() {
        const CALM_FAST: FastSample = FastSample { refused: 0, card_floor: Some(0) };
        const MARGIN: FastSample = FastSample { refused: 0, card_floor: Some(CARD_OVER_MOST) };
        const OVER_BUDGET: FastSample = FastSample { refused: 0, card_floor: Some(MOST_PRESSURE) };
        const NO_BUDGET: FastSample = FastSample { refused: 0, card_floor: None };

        // A card with room stays at level 0 forever.
        let mut idle = Pressure::default();
        assert!(run_fast(&mut idle, CALM_FAST, 10_000).is_empty());
        assert_eq!(idle.level, 0);

        // Sustained over-budget escalates 1 -> 2 -> 3 -> 4 even without pager refusals.
        let mut p = Pressure::default();
        assert_eq!(run_fast(&mut p, OVER_BUDGET, RAISE_FRAMES * MOST_PRESSURE), [1, 2, 3, 4]);
        assert_eq!(adaptive_drop_fast(p.level, 3), 2);

        // Returning from over-budget into the (target, budget] margin unwinds 4 -> 3 -> 2
        // so nearest band 3 recovers to full sharpness (drop = 0), then holds at level 2.
        for (level, near_drop) in [(3, 1), (2, 0)] {
            assert!(run_fast(&mut p, MARGIN, LOWER_FRAMES_FAST - 1).is_empty());
            assert_eq!(p.step_fast(MARGIN), Some(level));
            assert_eq!(adaptive_drop_fast(p.level, 3), near_drop);
        }
        assert!(run_fast(&mut p, MARGIN, 10_000).is_empty());
        assert_eq!(p.level, CARD_OVER_MOST);

        // Once card headroom returns at or below target (Some(0)), recovers 2 -> 1 -> 0
        // every LOWER_FRAMES_FAST (150) frames.
        for level in [1, 0] {
            assert!(run_fast(&mut p, CALM_FAST, LOWER_FRAMES_FAST - 1).is_empty());
            assert_eq!(p.step_fast(CALM_FAST), Some(level));
        }

        // Without usable DXGI figures (None) and with no refusals, recovers cleanly to 0
        // instead of stalling indefinitely.
        let mut nb = Pressure::default();
        assert_eq!(run_fast(&mut nb, OVER_BUDGET, RAISE_FRAMES * 2), [1, 2]);
        assert_eq!(run_fast(&mut nb, NO_BUDGET, LOWER_FRAMES_FAST * 2), [1, 0]);
        assert_eq!(nb.level, 0);

        // Brief (< RAISE_FRAMES) budget overruns reset hot without escalating past level 2.
        let mut r = Pressure::default();
        assert_eq!(run_fast(&mut r, MARGIN, RAISE_FRAMES * 2), [1, 2]);
        for _ in 0..10 {
            assert!(run_fast(&mut r, OVER_BUDGET, RAISE_FRAMES - 1).is_empty());
            assert_eq!(r.step_fast(MARGIN), None);
        }
        assert_eq!(r.level, CARD_OVER_MOST);

        // 0 <-> 1 oscillation backs off across all bounce doublings (150 -> 300 -> 600 -> 1200)
        // and only decays bounces after BOUNCE_FRAMES of sustained calm at level 0.
        let mut b = Pressure::default();
        assert_eq!(run_fast(&mut b, MARGIN, RAISE_FRAMES), [1]);
        assert_eq!(run_fast(&mut b, CALM_FAST, LOWER_FRAMES_FAST), [0]);
        for expected_bounces in 1..=MOST_BOUNCES {
            assert_eq!(run_fast(&mut b, MARGIN, RAISE_FRAMES), [1]);
            assert_eq!(b.bounces, expected_bounces);
            let wait = LOWER_FRAMES_FAST << expected_bounces;
            assert!(run_fast(&mut b, CALM_FAST, wait - 1).is_empty());
            assert_eq!(run_fast(&mut b, CALM_FAST, 1), [0]);
            // Immediately after lowering 1 -> 0, bounces is retained until calm holds.
            assert_eq!(b.bounces, expected_bounces);
        }
        assert!(run_fast(&mut b, CALM_FAST, BOUNCE_FRAMES - 1).is_empty());
        assert_eq!(b.bounces, MOST_BOUNCES);
        assert_eq!(b.step_fast(CALM_FAST), None);
        assert_eq!(b.bounces, MOST_BOUNCES - 1);
    }

    #[test]
    fn simulated_8gb_budget_triggers_fast_lower_curve_while_12gb_stays_at_zero() {
        // Real 12 GB RTX 4070 DXGI budget (~11,242 MiB) vs XIAOHU_SIMULATE_VRAM_MB=8192
        // (capped to floor(8192 * 84 / 100) = 6,881 MiB).
        let real_12gb_budget = 11_242 * MIB;
        let sim_8gb_budget = crate::dxgi::cap_dxgi_budget_bytes_with(real_12gb_budget, Some(8_192));
        assert_eq!(sim_8gb_budget, 6_881 * MIB);

        // At 7,000 MiB used (typical 1080p RT drive usage):
        // - 12 GB card has > 4 GiB room -> floor Some(0), never thins.
        // - Simulated 8 GB card is over its 6,881 MiB budget -> floor Some(4), escalates to relieve paging.
        let s12 = Snapshot::from_video_memory([real_12gb_budget, 7_000 * MIB, 0, 0], 0, Some(false));
        let s8_over = Snapshot::from_video_memory([sim_8gb_budget, 7_000 * MIB, 0, 0], 0, Some(false));
        assert_eq!(s12.pressure_floor(), Some(0));
        assert_eq!(s8_over.pressure_floor(), Some(MOST_PRESSURE));

        // On simulated 8 GB, usage in the (target, budget] margin holds at level 2 (near band 3 sharp).
        let target8 = s8_over.local.target();
        assert!(target8 < sim_8gb_budget);
        let s8_margin = Snapshot::from_video_memory([sim_8gb_budget, target8 + 64 * MIB, 0, 0], 0, Some(false));
        let s8_room = Snapshot::from_video_memory([sim_8gb_budget, target8 - 64 * MIB, 0, 0], 0, Some(false));
        assert_eq!(s8_margin.pressure_floor(), Some(CARD_OVER_MOST));
        assert_eq!(s8_room.pressure_floor(), Some(0));

        let mut p12 = Pressure::default();
        assert!(run_fast(
            &mut p12,
            FastSample { refused: 0, card_floor: s12.pressure_floor() },
            1_000
        )
        .is_empty());
        assert_eq!(p12.level, 0);

        let mut p8 = Pressure::default();
        assert_eq!(
            run_fast(
                &mut p8,
                FastSample { refused: 0, card_floor: s8_over.pressure_floor() },
                RAISE_FRAMES * MOST_PRESSURE
            ),
            [1, 2, 3, 4]
        );
        // Recovers 4 -> 3 -> 2 -> 1 -> 0 in 4 * 150 = 600 frames once usage drops below target.
        assert_eq!(
            run_fast(
                &mut p8,
                FastSample { refused: 0, card_floor: s8_room.pressure_floor() },
                LOWER_FRAMES_FAST * MOST_PRESSURE
            ),
            [3, 2, 1, 0]
        );
        assert_eq!(p8.level, 0);
    }

    #[test]
    fn pressure_bounce_decay_reduces_backoff_while_holding_above_zero() {
        let mut p = Pressure { level: 2, bounces: 2, since_lower: 0, ..Pressure::NEW };
        let hold = Sample { refused: 0, card_over: true };
        // Default OFF leaves bounces stuck at 2 while held at level 2.
        let mut p_off = p;
        for _ in 0..BOUNCE_FRAMES * 2 {
            assert_eq!(p_off.step_with_decay(hold, false), None);
        }
        assert_eq!(p_off.bounces, 2);

        // Opt-in ON decays bounces once per BOUNCE_FRAMES while held at level 2.
        for _ in 0..BOUNCE_FRAMES {
            assert_eq!(p.step_with_decay(hold, true), None);
        }
        assert_eq!(p.bounces, 1);
        for _ in 0..BOUNCE_FRAMES {
            assert_eq!(p.step_with_decay(hold, true), None);
        }
        assert_eq!(p.bounces, 0);

        // Undoing a lowering resets `since_lower` so a subsequent hold does not decay prematurely.
        let mut p_undo = Pressure { level: 2, bounces: 1, since_lower: 10, ..Pressure::NEW };
        let press = Sample { refused: 1, card_over: true };
        for _ in 0..RAISE_FRAMES {
            p_undo.step_with_decay(press, true);
        }
        assert_eq!(p_undo.level, 3);
        assert_eq!(p_undo.bounces, 2);
        assert_eq!(p_undo.since_lower, u32::MAX);
    }
}

#[cfg(test)]
mod vram_reserve_tests {
    use super::*;

    const MB: u64 = 1 << 20;
    const GB: u64 = 1 << 30;

    fn fresh() -> VramReserve {
        VramReserve { at: None, set: None, refused: 0, said: false, out: false }
    }

    #[test]
    fn a_claim_holds_off_other_looks_until_settled() {
        let mut r = fresh();
        let t0 = Instant::now();
        assert_eq!(vram_reserve_claim(&mut r, t0), Some(None));
        assert_eq!(vram_reserve_claim(&mut r, t0 + VRAM_RESERVE_EVERY * 3), None);
        assert_eq!(vram_reserve_settle(&mut r, VramReserveOutcome::Set(7 * GB)), (true, 0));
        let t1 = t0 + VRAM_RESERVE_EVERY * 3;
        assert_eq!(vram_reserve_claim(&mut r, t1), Some(Some(7 * GB)));
        assert_eq!(vram_reserve_settle(&mut r, VramReserveOutcome::Untouched), (false, 0));
        let t2 = t1 + VRAM_RESERVE_EVERY;
        assert_eq!(vram_reserve_claim(&mut r, t2), Some(Some(7 * GB)));
        assert_eq!(vram_reserve_settle(&mut r, VramReserveOutcome::Set(6 * GB)), (false, 0));
        assert_eq!(r.set, Some(6 * GB));
    }

    #[test]
    fn claims_wait_out_the_interval_and_stop_after_the_refusals() {
        let mut r = fresh();
        let t0 = Instant::now();
        assert!(vram_reserve_claim(&mut r, t0).is_some());
        assert_eq!(vram_reserve_settle(&mut r, VramReserveOutcome::Refused), (false, 1));
        assert_eq!(vram_reserve_claim(&mut r, t0 + VRAM_RESERVE_EVERY / 2), None);
        for n in 2..=VRAM_RESERVE_TRIES {
            let t = t0 + VRAM_RESERVE_EVERY * n;
            assert!(vram_reserve_claim(&mut r, t).is_some(), "try {n}");
            assert_eq!(vram_reserve_settle(&mut r, VramReserveOutcome::Refused), (false, n));
        }
        let late = t0 + VRAM_RESERVE_EVERY * (VRAM_RESERVE_TRIES + 5);
        assert_eq!(vram_reserve_claim(&mut r, late), None);
        assert!(!r.out);
    }

    /// `XIAOHU_VRAM_RESERVE`'s value as the reader takes it.
    fn asked(value: &str) -> Option<bool> {
        xiaohu_core::switch::asked_in("XIAOHU_VRAM_RESERVE", Some(std::ffi::OsStr::new(value)))
    }

    #[test]
    fn off_by_default_on_every_card() {
        for memory in [4 * GB, 6 * GB, 8176 * MB, 8 * GB, 10_067 * MB, card_memory_of(16 * GB, 7178 * MB), 16 * GB] {
            for uma in [Some(false), Some(true), None] {
                assert!(!vram_reserve_for(None, uma, memory), "{} MB {uma:?}", memory >> 20);
                assert!(!vram_reserve_for(asked(""), uma, memory), "{} MB {uma:?}", memory >> 20);
            }
        }
    }

    #[test]
    fn one_turns_it_on_for_a_small_discrete_card_only() {
        for value in ["1", "on", " true ", "\"1\""] {
            assert_eq!(asked(value), Some(true), "{value:?}");
            for memory in [4 * GB, 6 * GB, 8176 * MB, 8 * GB, 10_067 * MB, card_memory_of(16 * GB, 7178 * MB)] {
                assert!(vram_reserve_for(asked(value), Some(false), memory), "{value:?} {} MB", memory >> 20);
            }
            for memory in [SMALL_CARD, 11 * GB, 12 * GB, 16 * GB, 24 * GB, card_memory_of(16 * GB, 20 * GB)] {
                assert!(!vram_reserve_for(asked(value), Some(false), memory), "{value:?} {} MB", memory >> 20);
            }
            assert!(!vram_reserve_for(asked(value), Some(false), 0));
            assert!(!vram_reserve_for(asked(value), None, 8 * GB));
        }
    }

    #[test]
    fn integrated_gpus_never_reserve_whatever_is_asked() {
        for value in [None, Some(true), Some(false)] {
            assert!(!vram_reserve_for(value, Some(true), 512 * MB));
            assert!(!vram_reserve_for(value, Some(true), 8 * GB));
        }
    }

    #[test]
    fn zero_turns_it_off() {
        for value in ["0", " 0 ", "off", "False", "no", "\"0\""] {
            assert_eq!(asked(value), Some(false), "{value:?}");
            assert!(!vram_reserve_for(asked(value), Some(false), 8 * GB), "{value:?}");
            assert!(!vram_reserve_for(asked(value), Some(false), card_memory_of(16 * GB, 7178 * MB)), "{value:?}");
        }
        assert!(!vram_reserve_for(asked("auto"), Some(false), 8 * GB));
        assert!(!vram_reserve_for(asked("auto"), Some(false), 16 * GB));
    }

    #[test]
    fn the_card_memory_is_the_launchs_budget_where_lower() {
        assert_eq!(card_memory_of(16 * GB, 0), 16 * GB);
        assert_eq!(card_memory_of(16 * GB, 7178 * MB), 7178 * MB);
        assert_eq!(card_memory_of(8 * GB, 12 * GB), 8 * GB);
        assert_eq!(card_memory_of(0, 7178 * MB), 7178 * MB);
        assert_eq!(card_memory_of(0, 0), 0);
    }

    #[test]
    fn the_reservation_is_the_layers_budget_at_most_what_the_system_can_reserve() {
        assert_eq!(vram_reserve_target(7300 * MB, 7300 * MB), 7300 * MB);
        assert_eq!(vram_reserve_target(3900 * MB, 7300 * MB), 3900 * MB);
        let f = Snapshot::from_video_memory([15_800 * MB, 2 * GB, 16 * GB, 0], 7178 * MB, Some(false)).local;
        assert_eq!(vram_reserve_target(15_000 * MB, f.budget), 7178 * MB);
        assert!(f.target() < f.budget);
        assert_eq!(vram_reserve_target(u64::MAX, f.budget), f.budget);
        assert_eq!(vram_reserve_target(100 * MB, 7300 * MB), 100 * MB);
        assert_eq!(vram_reserve_target(100 * MB, 7000 * MB), 100 * MB);
        assert_eq!(vram_reserve_target(0, 7300 * MB), 0);
    }

    #[test]
    fn the_reservation_is_set_again_on_a_change_of_32_mb_or_when_the_system_holds_less() {
        assert!(vram_reserve_due(7178 * MB, None, 0));
        assert!(!vram_reserve_due(0, None, 0));
        assert!(!vram_reserve_due(0, None, 7178 * MB));
        assert!(vram_reserve_due(0, Some(7178 * MB), 7178 * MB));
        assert!(vram_reserve_due(0, Some(7178 * MB), 0));
        assert!(vram_reserve_due(0, Some(0), 7178 * MB));
        assert!(!vram_reserve_due(0, Some(0), 0));
        assert!(!vram_reserve_due(7178 * MB, Some(7178 * MB), 7178 * MB));
        assert!(!vram_reserve_due(7200 * MB, Some(7178 * MB), 7178 * MB));
        assert!(!vram_reserve_due(7150 * MB, Some(7178 * MB), 7178 * MB));
        assert!(vram_reserve_due(7210 * MB, Some(7178 * MB), 7178 * MB));
        assert!(vram_reserve_due(7146 * MB, Some(7178 * MB), 7178 * MB));
        assert!(vram_reserve_due(7178 * MB, Some(7178 * MB), 7146 * MB - 1));
        assert!(!vram_reserve_due(7178 * MB, Some(7178 * MB), 7146 * MB));
        assert!(!vram_reserve_due(7146 * MB, Some(7146 * MB), 7178 * MB));
        assert!(vram_reserve_due(7146 * MB, Some(7146 * MB), 7178 * MB + 1));
        assert!(!vram_reserve_due(7178 * MB, Some(7178 * MB), 7178 * MB));
    }

    #[test]
    fn the_reservations_line_says_what_was_asked_and_what_the_system_holds() {
        assert_eq!(
            vram_reserve_line(7178 * MB, 7178 * MB, 8100 * MB, 7178 * MB, 15_800 * MB, 0),
            "card memory: 7178 MB of the card's own reserved for this process (XIAOHU_VRAM_RESERVE): asked 7178 MB, \
             the system could reserve 8100 MB, budget 7178 MB (the system's 15800 MB), held before 0 MB"
        );
    }

    /// The room of the title's streamed memory counts the free space of the
    /// textures' heaps, which are in the card's use already: with the use at
    /// the target, what the pool gave back is room for the next loads; past
    /// the target, only what the space has over the excess. What is admitted
    /// and not yet on the card takes from it, and with no free space it is
    /// the card's own room.
    #[test]
    fn the_streamed_pools_room_counts_the_free_space_of_the_textures_heaps() {
        const MB: u64 = 1 << 20;
        let budget = 7000 * MB;
        let target = Figures { budget, system: budget, used: 0 }.target();
        let at = |used| Figures { budget, system: budget, used };
        assert_eq!(pool_room(at(target - 300 * MB), 0, 0), 300 * MB);
        assert_eq!(pool_room(at(target), 0, 500 * MB), 500 * MB);
        assert_eq!(pool_room(at(target - 200 * MB), 50 * MB, 500 * MB), 650 * MB);
        assert_eq!(pool_room(at(target + 150 * MB), 0, 500 * MB), 350 * MB);
        assert_eq!(pool_room(at(target + 600 * MB), 0, 500 * MB), 0);
        // A load into that space takes from the room what it adds to the
        // pool's use, and a release gives it back, with the card's use the
        // same: the pause's ceiling (the use and the room) stands.
        let (pool, moved) = (2000 * MB, 120 * MB);
        let ceiling = |pool: u64, free: u64| pool + pool_room(at(target), 0, free);
        assert_eq!(ceiling(pool, 500 * MB), 2500 * MB);
        assert_eq!(ceiling(pool + moved, 500 * MB - moved), 2500 * MB);
        assert_eq!(ceiling(pool - moved, 500 * MB + moved), 2500 * MB);
    }
}
