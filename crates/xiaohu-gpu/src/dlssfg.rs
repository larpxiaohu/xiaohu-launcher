//! Frame generation between the title's presented frames, by one of two
//! generators: NVIDIA's DLSS frame generation, or AMD's FSR frame
//! generation ([`crate::fsrfg`]). How many frames are generated to each of
//! the title's (none, or one to five: 2x to 6x on RTX 50 MFG, automatically
//! capped to 2x on 8 GB GPUs) and by which
//! generator are asked for at any time ([`ask`], [`ask_generator`], from the
//! layer's settings: at the start and from its menu), within what the
//! generator offers ([`offered`]: DLSS up to five, FSR one); off until
//! asked. Unless one is named, DLSS generates where NGX offers frame
//! generation, else FSR where AMD's runtime does. Either generator works
//! with either of the layer's upscalers: both answer the title's upscaler
//! dispatch, which gives frame generation its inputs.
//!
//! DLSS's feature is NGX's frame generation, made and evaluated through the
//! same core the upscaler uses ([`crate::dlss`]); nothing of NVIDIA's is
//! linked. FSR's context is made and driven through AMD's runtime
//! ([`crate::ffx`]). Both write into the same pictures of ours, and need
//! the same three things of each of the title's frames:
//!
//! - its depth and motion vectors, which the title names in its upscaler
//!   dispatch and may write again before its present: [`dispatched`] copies
//!   them, in the title's list where the dispatch stands, into textures of
//!   ours;
//! - its camera, read from the title's viewport record at the same point
//!   (through what `apps/xiaohu` set with [`set_camera_source`]);
//! - its final picture, which is what the title presents: [`present`].
//!
//! The title records a frame's dispatch, submits its lists and presents on
//! different threads, and it records the next frame while this one is still
//! to be presented; so what [`dispatched`] gathers waits by title list until
//! that list is submitted ([`submitted`], on the thread that also presents).
//!
//! At a present the frames between the last picture and this one are
//! generated on a list of ours and the first is shown at once; the others
//! and the title's own picture, kept in a texture of ours, are shown at
//! even steps of the title's frame time by a thread of ours ([`pacer`]).
//! The title's present call never waits for any of it.
//!
//! Where the title presents more planes than its picture (`crate::planes`:
//! its interface, of another size), frames are generated from the picture
//! alone, at its own size. The other planes are copied into textures of
//! ours at the present, since the title draws into its own again before
//! the last of the frame's pictures is shown, and every picture shown is
//! drawn over the window with those copies blended over it: the generated
//! ones carry the interface of the frame they lead up to, and no interface
//! goes through the generation.
//!
//! A count asked for is taken at the title's next present ([`switch`]),
//! the one point where nothing of ours is between two of its frames but
//! what still waits to be shown of the last, which every present catches
//! up with:
//!
//! - on: the presenting side ([`Presenting`]) is made there and the pacer
//!   started; inputs gathered before are let go, so the first frame
//!   generated to is one whose dispatch was copied after; the feature is
//!   made at the first frame with inputs;
//! - off: what waits of the last frame is caught up with, our lists are
//!   waited for, and the title's presents go the plain way. The presenting
//!   side keeps everything named by its lists until the fence catches up;
//! - from one count to another: the feature stays, since the count is
//!   given to it with each evaluation (`DLSSG.MultiFrameCount`), not at its
//!   making; our pictures are made again for the new count and its next
//!   evaluation starts anew;
//! - from one generator to the other: the other's feature is made at the
//!   next frame with inputs, and the one before goes once the lists that
//!   named it have run; the generation starts anew.
//!
//! A generator given up after failures ([`give_up`]) goes off at the next
//! present and stays off: a count asked of it later is not taken, and
//! [`offered`] says why; unless one is named, the other generates if it
//! can. A feature a generator refuses to make is not asked of it again
//! for the same picture, render size and flags; it steps aside meanwhile,
//! and the other does not take over.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering::{AcqRel, Acquire, Relaxed, Release}};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Once, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_FENCE_FLAG_NONE, D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
    D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_FLAG_NONE,
    D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
    D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET,
    D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATES, ID3D12CommandAllocator, ID3D12Fence,
    ID3D12GraphicsCommandList, ID3D12Resource,
};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter3, IDXGIFactory4, IDXGISwapChain3,
};
use windows::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};
use windows::core::Interface;

use crate::dlss::{Map, Params, init_result_text, result_text, succeeded};
use crate::host::{Host, HostList, WaitSlice, transition};
use crate::object::This;
use crate::reflex::Presentation;
use crate::slfg::{Drained, fence_device_removed, fence_reached};

/// `NVSDK_NGX_Feature_FrameGeneration`.
const NGX_FEATURE_FRAME_GENERATION: i32 = 11;

/// `NVSDK_NGX_Result_FAIL_InvalidParameter`.
const NGX_INVALID_PARAMETER: u32 = 0xBAD0_0005;

/// The most frames generated to one of the title's (up to 6x MFG on RTX 50 Blackwell).
const MOST_GENERATED: u32 = 5;

/// Dedicated VRAM threshold at or below which FSR 3 frame generation uses the
/// tighter `160 MiB` VRAM headroom guard (`<= 6.5 GiB` = `6,656 MiB`, covering
/// 6 GB GPUs such as RTX 2060 6 GB without affecting 8 GB cards).
const VRAM_6GB_MAX_MB: u64 = 6_656;

/// Dedicated VRAM threshold below which Multi-Frame Generation is automatically
/// capped to 2x (1 generated frame per rendered frame): `< 8.5 GiB` (`8,704 MiB`)
/// covers 6 GB and 8 GB GPUs (e.g. RTX 5050 / RTX 5060 / RTX 5070 Laptop 8 GB)
/// while leaving 10+ / 12+ / 16+ / 24+ / 32+ GB GPUs uncapped.
const VRAM_8GB_BELOW_MB: u64 = 8_704;

/// Default minimum free local VRAM headroom in MiB on `>= 8.5 GiB` GPUs (`0` = disabled
/// so transient DXGI budget fluctuations do not toggle FG off/on during play;
/// set `VICTORY_FG_VRAM_HEADROOM_MB` or `XIAOHU_FG_VRAM_HEADROOM_MB` explicitly
/// to override).
const DEFAULT_FG_VRAM_HEADROOM_MB: u64 = 0;

/// Default minimum free local VRAM headroom in MiB on `< 8.5 GiB` GPUs (8 GB
/// cards and DLSS-G) so FG steps aside cleanly before spilling into shared RAM or OOM.
const DEFAULT_FG_VRAM_HEADROOM_8GB_MB: u64 = 384;

/// Default minimum free local VRAM headroom in MiB for FSR 3 frame generation
/// on `<= 6.5 GiB` (6 GB) cards so FSR 3 can allocate/resume cleanly within
/// tighter 6 GB budgets while still guarding against OOM.
const DEFAULT_FG_VRAM_HEADROOM_6GB_FSR_MB: u64 = 160;

/// Critical free local VRAM floor (64 MiB) used when the opt-in VRAM guard is
/// enabled: steady-state FG pauses only after [`VRAM_LOW_STREAK_TO_PAUSE`]
/// consecutive samples below this floor (or over budget), and resumes once free
/// VRAM recovers above `fg_vram_headroom_bytes(generator)`.
const CRITICAL_FG_VRAM_FREE_MB: u64 = 64;

/// Consecutive critically-low VRAM samples required before pausing steady-state FG.
const VRAM_LOW_STREAK_TO_PAUSE: u32 = 3;

/// Sample DXGI local VRAM headroom every N steady-state presents.
const VRAM_SAMPLE_INTERVAL: u32 = 30;

/// Spin-tail window before a paced present deadline after waking from the
/// high-resolution waitable timer (~0.3 ms for sub-10 us cadence precision).
const PACER_SPIN_TAIL: Duration = Duration::from_micros(300);

/// Slightly wider spin-tail (0.5 ms, matching Windows `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`
/// tick granularity) used only on the pacer thread when `XIAOHU_FG_EVEN_SHOW=1`.
const EVEN_SHOW_SPIN_TAIL: Duration = Duration::from_micros(500);

/// Identity 4x4 matrix in single precision.
const IDENTITY_F32: [[f32; 4]; 4] = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
    [0.0, 0.0, 0.0, 1.0],
];

/// Reads a `XIAOHU_*` environment variable first, falling back to its `VICTORY_*` alias.
fn env_var(victory: &str, xiaohu: &str) -> Option<String> {
    std::env::var(xiaohu)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| std::env::var(victory).ok().filter(|v| !v.trim().is_empty()))
}

/// Dedicated local VRAM of the host GPU in MiB, queried once via DXGI.
fn dedicated_vram_mb(host: &Host) -> Option<u64> {
    static VRAM_MB: OnceLock<Option<u64>> = OnceLock::new();
    *VRAM_MB.get_or_init(|| {
        // SAFETY: queries DXGI adapter description matching `host.device`'s LUID.
        unsafe {
            let luid = host.device.GetAdapterLuid();
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
            let adapter: IDXGIAdapter3 = factory.EnumAdapterByLuid(luid).ok()?;
            let desc = adapter.GetDesc1().ok()?;
            Some(crate::dxgi::cap_dedicated_mb((desc.DedicatedVideoMemory as u64) >> 20))
        }
    })
}

/// Applies the 6x MFG ceiling and the automatic 8 GB VRAM 2x cap.
/// Returns `(effective_max_generated, was_capped_by_8gb)`.
fn cap_dlssg_count(hardware_max: u32, dedicated_vram_mb: Option<u64>, allow_override: bool) -> (u32, bool) {
    let clamped = hardware_max.clamp(1, MOST_GENERATED);
    if !allow_override
        && clamped > 1
        && dedicated_vram_mb.is_some_and(|mb| mb > 0 && mb < VRAM_8GB_BELOW_MB)
    {
        return (1, true);
    }
    (clamped, false)
}

/// Configured FG VRAM headroom guard in bytes for `generator`: defaults to
/// `160 MiB` for FSR 3 FG on `<= 6.5 GiB` dedicated-VRAM GPUs, `384 MiB` on
/// other `< 8.5 GiB` GPUs (including DLSS-G and 8 GB cards), and `0` on
/// `>= 8.5 GiB` GPUs, respecting explicit `VICTORY_FG_VRAM_HEADROOM_MB` /
/// `XIAOHU_FG_VRAM_HEADROOM_MB` overrides (including `0`).
fn fg_vram_headroom_bytes(generator: Generator) -> u64 {
    static BYTES: [OnceLock<u64>; 3] = [OnceLock::new(), OnceLock::new(), OnceLock::new()];
    *BYTES[generator.index()].get_or_init(|| {
        let env = env_var("VICTORY_FG_VRAM_HEADROOM_MB", "XIAOHU_FG_VRAM_HEADROOM_MB");
        let dedicated_mb = crate::host::host().and_then(dedicated_vram_mb);
        let budget_mb = crate::cardmem::figures()
            .map(|f| f.budget >> 20)
            .filter(|&mb| mb > 0)
            .or_else(|| {
                crate::host::host().and_then(|h| {
                    h.video_memory()
                        .map(|[budget, ..]| budget >> 20)
                        .filter(|&mb| mb > 0)
                })
            })
            .or(dedicated_mb);
        let mb = parse_headroom_mb(env.as_deref(), budget_mb, dedicated_mb, generator);
        if mb > 0 {
            tracing::info!(
                generator = generator.name(),
                headroom_mb = mb,
                vram_budget_mb = budget_mb.unwrap_or(0),
                dedicated_vram_mb = dedicated_mb.unwrap_or(0),
                override_env = env.is_some(),
                "frame generation: local VRAM headroom guard active (VICTORY_FG_VRAM_HEADROOM_MB / XIAOHU_FG_VRAM_HEADROOM_MB)"
            );
        }
        mb << 20
    })
}

fn parse_headroom_mb(
    raw: Option<&str>,
    vram_budget_mb: Option<u64>,
    dedicated_mb: Option<u64>,
    generator: Generator,
) -> u64 {
    match raw.map(str::trim).and_then(|v| v.parse::<u64>().ok()) {
        Some(mb) => mb.min(8_192),
        None => {
            let effective_dedicated = dedicated_mb.filter(|&mb| mb > 0).or(vram_budget_mb);
            if generator == Generator::Fsr
                && effective_dedicated.is_some_and(|mb| mb > 0 && mb <= VRAM_6GB_MAX_MB)
            {
                DEFAULT_FG_VRAM_HEADROOM_6GB_FSR_MB
            } else if effective_dedicated.is_some_and(|mb| mb > 0 && mb < VRAM_8GB_BELOW_MB) {
                DEFAULT_FG_VRAM_HEADROOM_8GB_MB
            } else {
                DEFAULT_FG_VRAM_HEADROOM_MB
            }
        }
    }
}

/// Whether current DXGI local VRAM headroom allows allocating new FG textures /
/// creating an NGX or FSR frame generation feature.
fn vram_allows_fg_alloc(budget: u64, usage: u64, headroom_bytes: u64) -> bool {
    headroom_bytes == 0 || budget == 0 || budget.saturating_sub(usage) >= headroom_bytes
}

/// Steady-state VRAM guard with streak debouncing and hysteresis: pauses
/// generation only after [`VRAM_LOW_STREAK_TO_PAUSE`] consecutive critically
/// low samples (`< 64 MiB` free or over budget), and resumes once free VRAM
/// recovers above `headroom_bytes`.
fn vram_steady_guard_step(
    currently_paused: bool,
    low_streak: &mut u32,
    budget: u64,
    usage: u64,
    headroom_bytes: u64,
) -> bool {
    if headroom_bytes == 0 || budget == 0 {
        *low_streak = 0;
        return false;
    }
    let free = budget.saturating_sub(usage);
    if currently_paused {
        if free < headroom_bytes {
            true
        } else {
            *low_streak = 0;
            false
        }
    } else {
        let critical = (CRITICAL_FG_VRAM_FREE_MB << 20).min(headroom_bytes);
        if usage >= budget || free < critical {
            *low_streak = low_streak.saturating_add(1);
            *low_streak >= VRAM_LOW_STREAK_TO_PAUSE
        } else {
            *low_streak = 0;
            false
        }
    }
}

/// Parses `VICTORY_FRAMEGEN` / `VICTORY_FRAMEGEN_X` startup env vars into a
/// generated-frame count (`1..=5` for `2x..=6x`, `None` if not requested).
fn parse_env_framegen_count(fg_on: Option<&str>, fg_x: Option<&str>) -> Option<u32> {
    if fg_on.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false")) {
        return None;
    }
    if let Some(x) = fg_x.and_then(|v| v.trim().parse::<u32>().ok()) {
        return (2..=MOST_GENERATED + 1).contains(&x).then_some(x - 1);
    }
    if fg_on.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true")) {
        return Some(1);
    }
    None
}

/// Whether real `f64` camera reprojection matrices are fed to DLSS-G
/// (default ON; set `VICTORY_DLSSG_CAMERA=0` only for A/B identity testing).
fn camera_reprojection_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !env_var("VICTORY_DLSSG_CAMERA", "XIAOHU_DLSSG_CAMERA")
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false"))
    })
}

fn parse_pace_made(raw: Option<&str>) -> bool {
    !raw.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false"))
}

/// [`pace_made_enabled`] of values already read; on unless an off word turns it off.
fn pace_from_made_values(
    primary: Option<&std::ffi::OsStr>,
    alias: Option<&std::ffi::OsStr>,
) -> bool {
    xiaohu_core::switch::asked_either_in(
        "XIAOHU_FG_PACE_MADE",
        primary,
        "VICTORY_FG_PACE_MADE",
        alias,
    )
    .unwrap_or(true)
}

#[cfg(test)]
#[test]
fn pacing_from_the_made_picture_is_on_until_an_off_word_turns_it_off() {
    let on = |value: Option<&str>| pace_from_made_values(value.map(std::ffi::OsStr::new), None);
    assert!(on(None), "unset");
    assert!(on(Some("")), "empty keeps the default");
    assert!(on(Some("sometimes")), "no switch word keeps the default");
    assert!(on(Some("1")));
    for off in ["0", "0 ", "off", "False", "no", "\"0\""] {
        assert!(!on(Some(off)), "{off:?} turns it off");
    }
    assert!(
        pace_from_made_values(
            Some(std::ffi::OsStr::new("1")),
            Some(std::ffi::OsStr::new("0")),
        ),
        "XIAOHU_FG_PACE_MADE wins over VICTORY_FG_PACE_MADE"
    );
    assert!(
        !pace_from_made_values(None, Some(std::ffi::OsStr::new("no"))),
        "VICTORY_FG_PACE_MADE alias takes the shared off words"
    );
}

/// Whether generated-frame pacing deadlines anchor to GPU fence completion of
/// the first generated frame (`XIAOHU_FG_PACE_MADE` / `VICTORY_FG_PACE_MADE`,
/// on unless an off word turns it off; default ON).
fn pace_made_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = pace_from_made_values(
            std::env::var_os("XIAOHU_FG_PACE_MADE").as_deref(),
            std::env::var_os("VICTORY_FG_PACE_MADE").as_deref(),
        );
        tracing::info!(
            on,
            "frame generation: fence-anchored pacing (VICTORY_FG_PACE_MADE=0 / XIAOHU_FG_PACE_MADE=0 disables)"
        );
        on
    })
}

fn fence_spacing_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool_default_off(
        &ON, "XIAOHU_FG_FENCE_SPACING", "space app-managed presents from copy fence completion",
    )
}

/// Whether the even-pacing anti-oscillation guard is active (`VICTORY_FG_EVEN_PACE=0` /
/// `XIAOHU_FG_EVEN_PACE=0` disables; default ON).
///
/// Prevents the period-2 alternating short/long frame limit cycle under GPU-bound
/// frame generation by:
/// 1. Routing `swap_chain.Present()` through the `pacer` thread with a 2-slot
///    `Pictures` pool so a VRR/G-SYNC driver wait inside `Present()` never stalls
///    the title's submit thread into a short/long cycle.
/// 2. Applying `PaceAnchor` shifts only when `Shown::Generated(0)` completes on
///    the GPU within half a sub-frame slot (`slot / 2`); when the GPU queue is
///    saturated, `shift` stays zero so `Shown::Kept` lands mid-frame on the
///    graphics queue instead of colliding with the next title present.
/// 3. Bounding the pacer queue to at most one prior batch plus the newest batch
///    so `record_catch_up()` and back-to-back double `Present()` pairs do not
///    occur in steady state while latency stays bounded.
fn even_pace_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_pace_made(env_var("VICTORY_FG_EVEN_PACE", "XIAOHU_FG_EVEN_PACE").as_deref());
        tracing::info!(
            on,
            "frame generation: even pacing guard (VICTORY_FG_EVEN_PACE=0 / XIAOHU_FG_EVEN_PACE=0 disables)"
        );
        on
    })
}

fn even_show_from_values(
    primary: Option<&std::ffi::OsStr>,
    alias: Option<&std::ffi::OsStr>,
) -> bool {
    xiaohu_core::switch::explicit_on(primary.or(alias))
}

/// Whether closed-loop even-show pacing is active (`XIAOHU_FG_EVEN_SHOW=1` /
/// `VICTORY_FG_EVEN_SHOW=1`, default OFF).
///
/// Under single-queue 2x NGX FG (`XIAOHU_FG_EVEN_PACE=1`), CPU `Present()`
/// calls are spaced ~50/50, but GPU completions alternate short/long
/// (`Gen->Kept` ~9.5-10.5 ms vs `Kept->Gen` ~15.0-15.6 ms) because `Gen(N)`
/// sits right behind `DLSS-G eval(N)` and frame `N+1` GPU work is uneven across
/// submission time. When enabled, observes actual GPU copy-fence completion
/// timestamps on the pacer thread and adjusts `Shown::Kept`'s pacer hold delay
/// around half the running median real-frame interval so shown frames finish
/// evenly without blocking the title thread, falling back cleanly on menus and
/// hitches.
fn even_show_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = even_show_from_values(
            std::env::var_os("XIAOHU_FG_EVEN_SHOW").as_deref(),
            std::env::var_os("VICTORY_FG_EVEN_SHOW").as_deref(),
        );
        tracing::info!(
            on,
            "frame generation: even-show pacer (XIAOHU_FG_EVEN_SHOW / VICTORY_FG_EVEN_SHOW; default off)"
        );
        on
    })
}

static EVEN_SHOW_FRAMES: AtomicU64 = AtomicU64::new(0);
static EVEN_SHOW_HELD: AtomicU64 = AtomicU64::new(0);
static EVEN_SHOW_INJECTED: AtomicU64 = AtomicU64::new(0);
static EVEN_SHOW_EARLIER: AtomicU64 = AtomicU64::new(0);
static EVEN_SHOW_FALLBACK: AtomicU64 = AtomicU64::new(0);
static EVEN_SHOW_WAIT_ADDED_US: AtomicU64 = AtomicU64::new(0);
static EVEN_SHOW_PAIRS: AtomicU64 = AtomicU64::new(0);
static EVEN_SHOW_G2R_US: AtomicU64 = AtomicU64::new(0);
static EVEN_SHOW_R2G_US: AtomicU64 = AtomicU64::new(0);
static EVEN_SHOW_PAIR_ABS_DIFF_US: AtomicU64 = AtomicU64::new(0);
static EVEN_SHOW_LAST_BIAS_US: AtomicI64 = AtomicI64::new(0);
static EVEN_SHOW_LAST_MED_US: AtomicU64 = AtomicU64::new(0);
static EVEN_SHOW_LAST_TARGET_LIST: AtomicU32 = AtomicU32::new(0);
static EVEN_SHOW_LAST_MED_LISTS: AtomicU32 = AtomicU32::new(0);
static EVEN_SHOW_LAST_SPLIT_BPS: AtomicU32 = AtomicU32::new(5000);
static EVEN_SHOW_LOCKED: AtomicBool = AtomicBool::new(false);

fn record_even_show_schedule(
    decision: Option<EvenShowDecision>,
    bias_us: i64,
    med_us: u64,
    split_bps: u32,
    med_lists: u32,
    target_list: u32,
    locked: bool,
) {
    EVEN_SHOW_FRAMES.fetch_add(1, Relaxed);
    EVEN_SHOW_LAST_BIAS_US.store(bias_us, Relaxed);
    EVEN_SHOW_LAST_MED_US.store(med_us, Relaxed);
    EVEN_SHOW_LAST_SPLIT_BPS.store(split_bps, Relaxed);
    EVEN_SHOW_LAST_MED_LISTS.store(med_lists, Relaxed);
    EVEN_SHOW_LAST_TARGET_LIST.store(target_list, Relaxed);
    EVEN_SHOW_LOCKED.store(locked, Relaxed);
    match decision {
        Some(dec) => {
            if dec.held {
                EVEN_SHOW_HELD.fetch_add(1, Relaxed);
                EVEN_SHOW_WAIT_ADDED_US.fetch_add(dec.wait_added_us, Relaxed);
            } else if dec.pulled_earlier {
                EVEN_SHOW_EARLIER.fetch_add(1, Relaxed);
            }
        }
        None => {
            EVEN_SHOW_FALLBACK.fetch_add(1, Relaxed);
        }
    }
}

fn record_even_show_injected(wait_added_us: u64, split_bps: u32, med_lists: u32, target_list: u32, locked: bool) {
    EVEN_SHOW_INJECTED.fetch_add(1, Relaxed);
    if wait_added_us > 0 {
        EVEN_SHOW_HELD.fetch_add(1, Relaxed);
        EVEN_SHOW_WAIT_ADDED_US.fetch_add(wait_added_us, Relaxed);
    }
    EVEN_SHOW_LAST_SPLIT_BPS.store(split_bps, Relaxed);
    EVEN_SHOW_LAST_MED_LISTS.store(med_lists, Relaxed);
    EVEN_SHOW_LAST_TARGET_LIST.store(target_list, Relaxed);
    EVEN_SHOW_LOCKED.store(locked, Relaxed);
}

fn record_even_show_pair(
    dt_g2r_us: u64,
    dt_r2g_us: u64,
    bias_us: i64,
    med_us: u64,
    split_bps: u32,
    med_lists: u32,
    target_list: u32,
    locked: bool,
) {
    EVEN_SHOW_PAIRS.fetch_add(1, Relaxed);
    EVEN_SHOW_G2R_US.fetch_add(dt_g2r_us, Relaxed);
    EVEN_SHOW_R2G_US.fetch_add(dt_r2g_us, Relaxed);
    EVEN_SHOW_PAIR_ABS_DIFF_US.fetch_add(dt_g2r_us.abs_diff(dt_r2g_us), Relaxed);
    EVEN_SHOW_LAST_BIAS_US.store(bias_us, Relaxed);
    EVEN_SHOW_LAST_MED_US.store(med_us, Relaxed);
    EVEN_SHOW_LAST_SPLIT_BPS.store(split_bps, Relaxed);
    EVEN_SHOW_LAST_MED_LISTS.store(med_lists, Relaxed);
    EVEN_SHOW_LAST_TARGET_LIST.store(target_list, Relaxed);
    EVEN_SHOW_LOCKED.store(locked, Relaxed);
}

fn maybe_log_even_show_stats() {
    if !even_show_enabled() || generated_each() == 0 {
        return;
    }
    const PERIOD_US: u64 = 10_000_000;
    static LAST_US: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_us();
    let prev = LAST_US.load(Relaxed);
    if prev == 0 {
        let _ = LAST_US.compare_exchange(0, now.max(1), Relaxed, Relaxed);
        return;
    }
    if now.saturating_sub(prev) < PERIOD_US {
        return;
    }
    if LAST_US
        .compare_exchange(prev, now.max(1), Relaxed, Relaxed)
        .is_err()
    {
        return;
    }
    let frames = EVEN_SHOW_FRAMES.swap(0, Relaxed);
    let held = EVEN_SHOW_HELD.swap(0, Relaxed);
    let injected = EVEN_SHOW_INJECTED.swap(0, Relaxed);
    let earlier = EVEN_SHOW_EARLIER.swap(0, Relaxed);
    let fallback = EVEN_SHOW_FALLBACK.swap(0, Relaxed);
    let wait_added_us = EVEN_SHOW_WAIT_ADDED_US.swap(0, Relaxed);
    let pairs = EVEN_SHOW_PAIRS.swap(0, Relaxed);
    let g2r_us = EVEN_SHOW_G2R_US.swap(0, Relaxed);
    let r2g_us = EVEN_SHOW_R2G_US.swap(0, Relaxed);
    let abs_diff_us = EVEN_SHOW_PAIR_ABS_DIFF_US.swap(0, Relaxed);
    if frames == 0 && pairs == 0 {
        return;
    }
    let held_pct = if frames > 0 { 100.0 * held as f64 / frames as f64 } else { 0.0 };
    let inj_pct = if frames > 0 { 100.0 * injected as f64 / frames as f64 } else { 0.0 };
    let mean_wait_ms = if held > 0 {
        wait_added_us as f64 / (held as f64 * 1000.0)
    } else {
        0.0
    };
    let g2r_ms = if pairs > 0 { g2r_us as f64 / (pairs as f64 * 1000.0) } else { 0.0 };
    let r2g_ms = if pairs > 0 { r2g_us as f64 / (pairs as f64 * 1000.0) } else { 0.0 };
    let mean_diff_ms = if pairs > 0 {
        abs_diff_us as f64 / (pairs as f64 * 1000.0)
    } else {
        0.0
    };
    let bias_ms = EVEN_SHOW_LAST_BIAS_US.load(Relaxed) as f64 / 1000.0;
    let real_med_ms = EVEN_SHOW_LAST_MED_US.load(Relaxed) as f64 / 1000.0;
    let target_list = EVEN_SHOW_LAST_TARGET_LIST.load(Relaxed);
    let med_lists = EVEN_SHOW_LAST_MED_LISTS.load(Relaxed);
    let split_pct = EVEN_SHOW_LAST_SPLIT_BPS.load(Relaxed) as f64 / 100.0;
    let locked = EVEN_SHOW_LOCKED.load(Relaxed);
    tracing::info!(
        "frame generation: even-show stats (XIAOHU_FG_EVEN_SHOW): frames={frames} injected={injected} ({inj_pct:.1}%) \
         held={held} ({held_pct:.1}%) earlier={earlier} fallback={fallback} mean_wait_added_ms={mean_wait_ms:.2} \
         target_list={target_list}/{med_lists} split_pct={split_pct:.1}% locked={locked} bias_ms={bias_ms:+.2} \
         real_med_ms={real_med_ms:.2} gpu_g2r_ms={g2r_ms:.2} gpu_r2g_ms={r2g_ms:.2} mean_pair_diff_ms={mean_diff_ms:.2} pairs={pairs}"
    );
}

/// Optional DLSS-G motion-vector scale/sign multiplier (`VICTORY_DLSSG_MV=x,y`).
fn dlssg_mv_multiplier() -> [f32; 2] {
    static MULT: OnceLock<[f32; 2]> = OnceLock::new();
    *MULT.get_or_init(|| parse_pair(env_var("VICTORY_DLSSG_MV", "XIAOHU_DLSSG_MV").as_deref()))
}

fn parse_pair(raw: Option<&str>) -> [f32; 2] {
    let Some(raw) = raw else { return [1.0, 1.0] };
    let mut parts = raw.split(',').map(|p| p.trim().parse::<f32>().ok());
    match (parts.next().flatten(), parts.next().flatten(), parts.next()) {
        (Some(x), Some(y), None) if x.is_finite() && y.is_finite() && x != 0.0 && y != 0.0 => [x, y],
        _ => [1.0, 1.0],
    }
}

/// Records whether DLSS MFG was capped to 2x by the 8 GB VRAM guard (for startup log).
static CAPPED_8GB_NOTE: OnceLock<String> = OnceLock::new();

/// The state our input copies are in between the lists that use them.
const INPUT_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;

/// The state our pictures (the kept frame and the generated ones) are in
/// between the lists that use them: the two they are shown from, a copy
/// where a picture has the window's size and nothing lies over it, a draw
/// where not.
const PICTURE_REST: D3D12_RESOURCE_STATES =
    D3D12_RESOURCE_STATES(D3D12_RESOURCE_STATE_COPY_SOURCE.0 | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0);

/// The state our copies of the planes over the picture are in between the
/// lists that use them: the one they are drawn from.
const OVER_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;

/// Evaluations that fail in a row before a generator is given up for the
/// run.
const FAILURES_TO_GIVE_UP: u32 = 8;

/// The frames FSR generates to one of the title's: the one between two of
/// them (`frame-interpolation.md`).
const FSR_MOST: u32 = 1;

/// What generates the frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Generator {
    /// NVIDIA's, through NGX.
    Dlss,
    /// AMD's, through its FidelityFX runtime ([`crate::fsrfg`]).
    Fsr,
    /// The layer's own, from the title's motion vectors ([`crate::mvfg`]).
    Mvfg,
}

impl Generator {
    const ALL: [Generator; 3] = [Generator::Dlss, Generator::Fsr, Generator::Mvfg];

    // MVFG scatters one key per motion texel. The vendor contexts take the depth grid.
    fn input_size(self, render: [u32; 2], vectors_size: [u32; 2]) -> [u32; 2] {
        match self {
            Generator::Mvfg => vectors_size,
            Generator::Dlss | Generator::Fsr => render,
        }
    }

    fn index(self) -> usize {
        self as usize
    }

    pub fn name(self) -> &'static str {
        match self {
            Generator::Dlss => "DLSS",
            Generator::Fsr => "FSR",
            Generator::Mvfg => "MVFG",
        }
    }

    /// What the card's time in its generation goes under
    /// (`crate::cardzones`).
    fn card_name(self) -> &'static str {
        match self {
            Generator::Dlss => "layer: DLSS frame generation",
            Generator::Fsr => "layer: FSR frame generation",
            Generator::Mvfg => "layer: MVFG frame generation",
        }
    }
}

/// The count last given to [`ask`].
static ASKED: AtomicU32 = AtomicU32::new(0);

/// The generator last given to [`ask_generator`]: 1 DLSS, 2 FSR, 3 MVFG, 0 the
/// default.
static ASKED_GENERATOR: AtomicU32 = AtomicU32::new(0);

/// [`prepare`]'s findings by generator: the raw hardware/driver most frames
/// each generates to one of the title's, or why it is not there.
/// (`crate::mfg::effective_max_generated` is applied dynamically so late
/// `nvngx_dlssg.dll` loads on Ada/Blackwell are never frozen at 2x.)
static OFFERED: [OnceLock<Result<u32, String>>; 3] = [OnceLock::new(), OnceLock::new(), OnceLock::new()];

/// The versions of FSR frame generation AMD's runtime offers on the card,
/// newest first; and the one it runs for the last context made.
static FSR_VERSIONS: OnceLock<Vec<String>> = OnceLock::new();
static FSR_RUNS: Mutex<Option<String>> = Mutex::new(None);

/// Why a generator was given up for the run, once it was.
static GAVE_UP: [OnceLock<String>; 3] = [OnceLock::new(), OnceLock::new(), OnceLock::new()];

/// Frame generation does without [`prepare`] only where the layer does not
/// answer the title's upscaler.
const NO_UPSCALER: &str =
    "the layer does not answer the title's upscaler, and the frame's depth and motion vectors come from its dispatch";

const NO_CAMERA_HOOK: &str = "no hook for this build (the title's viewport records): no camera";

/// Why `generator` has no answer of [`prepare`]'s: the layer does not answer
/// the title's upscaler. Where that is because the generator's own runtime
/// is not there (no `fsr\`/`amd-sdk\` or `dlss\`/`nvidia-sdk\` folder), that
/// is what is said: it is what the user can mend.
fn not_prepared(generator: Generator) -> String {
    let upscaler = match generator {
        Generator::Dlss => Some(crate::dlss::DLSS),
        Generator::Fsr => Some(crate::dlss::FSR),
        Generator::Mvfg => None,
    };
    no_upscaler(upscaler.and_then(crate::dlss::why_missing))
}

/// [`not_prepared`]'s words, by why the generator's runtime is not there.
fn no_upscaler(runtime: Option<&str>) -> String {
    match runtime {
        Some(why) => format!("its runtime is not there ({why}), so the layer does not answer the title's upscaler"),
        None => NO_UPSCALER.to_owned(),
    }
}

/// `generator` can generate in this run.
fn can(generator: Generator) -> bool {
    can_most(generator).is_some()
}

/// Whether `VICTORY_FG_NO_8GB_CAP=1` / `XIAOHU_FG_NO_8GB_CAP=1` disables the
/// automatic 8 GB VRAM 2x safety cap.
fn no_8gb_cap_override() -> bool {
    if crate::perf_flags::env_cache_fast() {
        static OVERRIDE: OnceLock<bool> = OnceLock::new();
        *OVERRIDE.get_or_init(|| {
            env_var("VICTORY_FG_NO_8GB_CAP", "XIAOHU_FG_NO_8GB_CAP")
                .is_some_and(|v| v.trim() == "1")
        })
    } else {
        env_var("VICTORY_FG_NO_8GB_CAP", "XIAOHU_FG_NO_8GB_CAP")
            .is_some_and(|v| v.trim() == "1")
    }
}

/// Applies the built-in MFG unlocker policy and the 8 GB VRAM 2x safety cap
/// dynamically so lazily loaded `nvngx_dlssg.dll` unlocks 3x-6x on >=8.5 GiB
/// Ada cards while 8 GB cards always stay at 2x unless explicitly overridden.
fn effective_dlss_generated(raw: u32) -> (u32, bool) {
    let vram_mb = crate::host::host().and_then(dedicated_vram_mb);
    let no_8gb_cap = no_8gb_cap_override();
    let mfg_max = crate::mfg::effective_max_generated(raw);
    cap_dlssg_count(mfg_max, vram_mb, no_8gb_cap)
}

/// When Ada MFG unlocking is requested and `nvngx_dlssg` has not yet been
/// lazily loaded/checked (`pending_ada_unlock`), keeps `Generator::Dlss`
/// eligible for >2x in `auto` mode (unless the 8 GB VRAM cap keeps the card at
/// 2x) so `make_ngx()` runs and patches the gate instead of auto-switching to
/// MVFG first.
fn dlss_choice_most(
    dlss_most: Option<u32>,
    pending_ada_unlock: bool,
    capped_8gb_at_4x: bool,
) -> Option<u32> {
    match dlss_most {
        Some(m) if m <= 1 && pending_ada_unlock && !capped_8gb_at_4x => Some(3),
        other => other,
    }
}

/// The most frames `generator` can generate right now, or `None` if unavailable / given up.
fn can_most(generator: Generator) -> Option<u32> {
    if GAVE_UP[generator.index()].get().is_some() {
        return None;
    }
    match OFFERED[generator.index()].get() {
        Some(Ok(most)) => Some(match generator {
            Generator::Dlss => effective_dlss_generated(*most).0,
            _ => *most,
        }),
        _ => None,
    }
}

/// The most frames `generator` can generate to one of the title's, or why
/// it cannot in this run.
fn offered_by(generator: Generator) -> Result<u32, String> {
    if let Some(why) = GAVE_UP[generator.index()].get() {
        return Err(format!("given up for the rest of the run: {why}"));
    }
    let raw = OFFERED[generator.index()].get().cloned().unwrap_or_else(|| Err(not_prepared(generator)))?;
    Ok(match generator {
        Generator::Dlss => effective_dlss_generated(raw).0,
        _ => raw,
    })
}

/// Pure generator selection logic used by [`chosen`]:
/// - Explicit `asked_generator` (`1` = DLSS, `2` = FSR, `3` = MVFG) always wins.
/// - In `auto` mode (`0`), prefers DLSS, then FSR, then MVFG.
/// - When `asked_count > 1` (>2x requested) in `auto` mode and the primary backend
///   only offers `<= 1` (2x max, e.g. RTX 40 DLSS-G or FSR 3/4) while MVFG offers
///   `> 1` (up to 4x), auto-selects MVFG so >2x works out of the box while RTX 50
///   stays on native DLSS MFG (`most >= 2`).
/// Returns `(selected_generator, auto_selected_mvfg_for_gt_2x)`.
fn choose_generator(
    asked_generator: u32,
    asked_count: u32,
    dlss_most: Option<u32>,
    fsr_most: Option<u32>,
    mvfg_most: Option<u32>,
) -> (Generator, bool) {
    match asked_generator {
        1 => (Generator::Dlss, false),
        2 => (Generator::Fsr, false),
        3 => (Generator::Mvfg, false),
        _ => {
            let (primary, primary_most) = if let Some(m) = dlss_most {
                (Generator::Dlss, Some(m))
            } else if let Some(m) = fsr_most {
                (Generator::Fsr, Some(m))
            } else if let Some(m) = mvfg_most {
                (Generator::Mvfg, Some(m))
            } else {
                (Generator::Dlss, None)
            };
            if asked_count > 1
                && primary != Generator::Mvfg
                && primary_most.is_some_and(|m| m <= 1)
                && mvfg_most.is_some_and(|m| m > 1)
            {
                (Generator::Mvfg, true)
            } else {
                (primary, false)
            }
        }
    }
}

/// The generator [`ask_generator`] named; unless it named one, DLSS where it
/// can generate, else FSR where it can, else MVFG where it can — and in `auto`
/// mode when `> 2x` is asked, upgrades to MVFG when the primary backend only
/// supports `2x`.
fn chosen() -> Generator {
    let asked_gen = ASKED_GENERATOR.load(Relaxed);
    let asked_count = asked();
    let vram_mb = crate::host::host().and_then(dedicated_vram_mb);
    let capped_8gb_at_4x = cap_dlssg_count(3, vram_mb, no_8gb_cap_override()).1;
    let dlss_most = dlss_choice_most(
        can_most(Generator::Dlss),
        crate::mfg::pending_ada_unlock(),
        capped_8gb_at_4x,
    );
    let fsr_most = can_most(Generator::Fsr);
    let mvfg_most = can_most(Generator::Mvfg);
    let (generator, upgraded) =
        choose_generator(asked_gen, asked_count, dlss_most, fsr_most, mvfg_most);
    static LOGGED_MVFG_UPGRADE: AtomicU32 = AtomicU32::new(0);
    if upgraded {
        let prev = LOGGED_MVFG_UPGRADE.swap(asked_count, Relaxed);
        if prev != asked_count {
            let primary_name = if dlss_most.is_some() { "DLSS" } else { "FSR" };
            let primary_max_x = dlss_most.or(fsr_most).unwrap_or(1) + 1;
            let mvfg_max_x = mvfg_most.unwrap_or(1) + 1;
            tracing::info!(
                requested_x = asked_count + 1,
                primary = primary_name,
                primary_max_x,
                mvfg_max_x,
                "frame generation: auto-selecting MVFG for {}x ({primary_name} max is {primary_max_x}x, MVFG supports up to {mvfg_max_x}x)",
                asked_count + 1
            );
        }
    } else {
        LOGGED_MVFG_UPGRADE.store(0, Relaxed);
    }
    generator
}

/// The generator that generates when frames are asked for, and the most
/// frames it can generate to one of the title's (DLSS 1 to 5, FSR 1, MVFG 1 to 3); or
/// why there is no frame generation in this run (no upscaler of the
/// layer's, no camera hook, an old driver, no AMD runtime, given up after
/// failures, ...).
pub fn offered() -> Result<(Generator, u32), String> {
    let generator = chosen();
    offered_by(generator).map(|most| (generator, most)).map_err(|why| {
        if ASKED_GENERATOR.load(Relaxed) == 0 {
            let fsr = offered_by(Generator::Fsr).err().unwrap_or_default();
            let mvfg = offered_by(Generator::Mvfg).err().unwrap_or_default();
            format!("DLSS: {why}; FSR: {fsr}; MVFG: {mvfg}")
        } else {
            format!("{}: {why}", generator.name())
        }
    })
}

/// Asks for `count` frames generated to each of the title's (0: off), from
/// any thread at any time; taken at the title's next present. What will be
/// generated: `count` within what [`offered`] says, 0 where it offers none.
pub fn ask(count: u32) -> u32 {
    ASKED.store(count.min(MOST_GENERATED), Relaxed);
    wanted().1
}

/// Asks for a generator (1 DLSS, 2 FSR; `None`: the default, DLSS where it
/// can generate, else FSR), from any thread at any time; taken at the
/// title's next present.
pub fn ask_generator(which: Option<u32>) {
    ASKED_GENERATOR.store(
        match which {
            Some(n @ (1..=3)) => n,
            _ => 0,
        },
        Relaxed,
    );
}

/// For the settings menu: how frame generation stands against what was
/// asked for, and which generator generates; empty while none is asked for.
pub fn status() -> String {
    let asked = asked();
    if asked == 0 {
        return String::new();
    }
    if !crate::dlss::wanted() {
        return xiaohu_core::i18n::text("status.fg_needs_upscaler").to_owned();
    }
    if let Some(said) = crate::slfg::status() {
        if !crate::dlss::on() {
            return xiaohu_core::i18n::text("status.fg_needs_upscaler").to_owned();
        }
        return said;
    }
    let (generator, most) = match offered() {
        Ok(found) => found,
        Err(why) => return xiaohu_core::i18n::format("status.not_there", &[&why]),
    };
    // The layer's upscaler, whose dispatch gives the inputs: as the title
    // was last told, without fixing what it is told first.
    if !crate::dlss::on() {
        return xiaohu_core::i18n::text("status.fg_needs_upscaler").to_owned();
    }
    if min_fps_paused()
        && let Some(min_fps) = min_fps_threshold()
    {
        return format!(
            "Frame generation paused: real FPS below {:.0} (resumes above {:.0}; XIAOHU_FG_MIN_FPS).",
            min_fps,
            min_fps + MIN_FPS_RESUME_MARGIN,
        );
    }
    let count = asked.min(most);
    let mut said = if (running(), generated_each()) != (Some(generator), count) {
        xiaohu_core::i18n::format("status.fg_next_present", &[&generator.name()])
    } else {
        match generator {
            Generator::Dlss => xiaohu_core::i18n::format("status.fg_dlss_active", &[&count, &(count + 1)]),
            Generator::Fsr => xiaohu_core::i18n::format("status.fg_fsr_active", &[&count, &(count + 1), &fsr_version()]),
            Generator::Mvfg => xiaohu_core::i18n::format("status.fg_mvfg_active", &[&count, &(count + 1)]),
        }
    };
    if asked > most {
        said.push(' ');
        said.push_str(&xiaohu_core::i18n::format("status.fg_most", &[&(most + 1)]));
    }
    if generator == Generator::Dlss
        && let Some(note) = crate::mfg::status_note()
    {
        said.push(' ');
        said.push_str(&note);
    }
    said
}

/// The version of FSR frame generation that runs: the one AMD's runtime
/// named for the last context made, else the newest it offers, which it
/// makes unless told otherwise.
fn fsr_version() -> String {
    held(&FSR_RUNS).clone().unwrap_or_else(|| {
        FSR_VERSIONS.get().and_then(|v| v.first()).map_or_else(|| "?".to_owned(), |v| format!("{v} (offered)"))
    })
}

/// What was asked for.
pub(crate) fn asked() -> u32 {
    ASKED.load(Relaxed)
}

/// Whether frame generation (any generator: DLSS, FSR, MVFG, or Streamline) is
/// requested and available at startup.
pub(crate) fn on_at_start() -> bool {
    asked() > 0 && crate::dlss::on() && (crate::slfg::ready() || offered().is_ok())
}

/// Whether frame generation is requested (`asked() > 0`) but standing down
/// because no layer upscaler is active (`!crate::dlss::on()`).
pub fn needs_upscaler() -> bool {
    asked() > 0 && !crate::dlss::on()
}

/// Pure helper for [`wanted`]: frame generation requires an active layer
/// upscaler (DLSS, FSR, or XeSS) because depth, motion vectors, jitter, and
/// reset inputs come solely from the intercepted upscaler dispatch. When
/// `upscaler_on` is `false`, returns `(generator, 0)` on every vendor so all
/// frame-generation machinery (pacer thread, `hudless` capture, VRAM headroom
/// reserve, Reflex FPS-cap scaling, and reduced `late_most`) stands down
/// cleanly.
fn resolve_wanted(
    generator: Generator,
    offered_most: Option<u32>,
    asked_count: u32,
    upscaler_on: bool,
) -> (Generator, u32) {
    if !upscaler_on {
        return (generator, 0);
    }
    match offered_most {
        Some(most) => (generator, asked_count.min(most)),
        None => (generator, 0),
    }
}

/// Pure helper for [`asked_count`]: returns `0` whenever no layer upscaler is
/// active so Streamline and Reflex auto-on stand down cleanly alongside the
/// native FG backends.
fn effective_asked_count(asked_count: u32, upscaler_on: bool) -> u32 {
    if upscaler_on { asked_count } else { 0 }
}

/// Logs one clear line per stand-down transition when frame generation is asked
/// for while no layer upscaler is active; resets once the upscaler turns back
/// on or frame generation is turned off.
fn log_stood_down_if_needed(generator: Generator, asked_count: u32, upscaler_on: bool) {
    static STOOD_DOWN_LOGGED: AtomicBool = AtomicBool::new(false);
    if asked_count > 0 && !upscaler_on {
        if !STOOD_DOWN_LOGGED.swap(true, Relaxed) {
            tracing::info!(
                generator = generator.name(),
                asked_x = asked_count + 1,
                "frame generation: standing down (frame generation needs an upscaler: enable DLSS, FSR, or XeSS)"
            );
        }
    } else {
        STOOD_DOWN_LOGGED.store(false, Relaxed);
    }
}

/// The generator asked for, and the count asked for within what it offers.
pub(crate) fn wanted() -> (Generator, u32) {
    let generator = chosen();
    let offered_most = offered_by(generator).ok().filter(|_| can(generator));
    let asked_count = asked();
    let upscaler_on = crate::dlss::on();
    log_stood_down_if_needed(generator, asked_count, upscaler_on);
    let (generator, count) = resolve_wanted(generator, offered_most, asked_count, upscaler_on);
    if min_fps_paused() {
        (generator, 0)
    } else {
        (generator, count)
    }
}

/// The frames generated to each of the title's as of its last present (0:
/// off), and the generator (its index and one; 0: off); changed only by
/// [`switch`] and swap-chain retirement, serialized by the host presenter.
/// A buffer resize temporarily takes the presenting side without changing them.
static GENERATED_EACH: AtomicU32 = AtomicU32::new(0);
static RUNNING: AtomicU32 = AtomicU32::new(0);

/// The frames generated to each of the title's now (0: off).
pub fn generated_each() -> u32 {
    GENERATED_EACH.load(Relaxed)
}

/// The generator that generates now.
pub fn running() -> Option<Generator> {
    Generator::ALL.into_iter().find(|g| g.index() as u32 + 1 == RUNNING.load(Relaxed))
}

/// Whether any frame generator (DLSS NGX, FSR FG, MVFG, or Streamline DLSS-G)
/// is currently live and generating frames.
pub(crate) fn is_live() -> bool {
    generated_each() != 0
        || (crate::slfg::live() && asked_count() != 0 && !min_fps_paused())
}

fn held<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// The title's camera for the frame it is drawing: its camera matrix (rows
/// right, up, back and position in the world; a point of the camera's
/// space times the matrix is the point in the world) and its projection's
/// near and far distance, vertical field of view in degrees and aspect.
#[derive(Clone, Copy, Debug)]
pub struct Camera {
    pub matrix: [[f32; 4]; 4],
    pub near: f32,
    pub far: f32,
    pub fov_degrees: f32,
    pub aspect: f32,
}

static CAMERA_SOURCE: OnceLock<fn() -> Option<Camera>> = OnceLock::new();

/// Sets what reads the title's camera on the thread that records its
/// upscaler dispatch. Without one no frame is generated.
pub fn set_camera_source(source: fn() -> Option<Camera>) {
    let _ = CAMERA_SOURCE.set(source);
}

/// Cross-check a perspective constant buffer against the title viewport on its
/// recording thread. Other passes may have the same layout and field of view.
pub(crate) fn matches_camera_pose(p: &[f32; 13]) -> bool {
    CAMERA_SOURCE.get().and_then(|read| read()).is_some_and(|camera| {
        (camera.fov_degrees - p[12]).abs() < 0.05 &&
            (0..4).all(|row| (0..3).all(|col|
                (camera.matrix[row][col] - p[row * 3 + col]).abs() <
                    if row == 3 { 0.01 } else { 0.0005 }
            ))
    })
}

/// Asks each generator whether it is there, and keeps the answers for
/// [`offered`]: NGX, once [`crate::dlss::prepare`] made it ready, and AMD's
/// runtime, once [`crate::ffx::prepare`] loaded it. The lines to print:
/// each generator's answer, and what frame generation starts with.
pub fn prepare() -> Vec<String> {
    let _ = fence_spacing_enabled();
    let _ = min_fps_threshold();
    if ASKED.load(Relaxed) == 0 {
        let env_fg = env_var("VICTORY_FRAMEGEN", "XIAOHU_FRAMEGEN");
        let env_x = env_var("VICTORY_FRAMEGEN_X", "XIAOHU_FRAMEGEN_X");
        if let Some(count) = parse_env_framegen_count(env_fg.as_deref(), env_x.as_deref()) {
            ASKED.store(count.min(MOST_GENERATED), Relaxed);
        }
    }
    let mut lines = Vec::new();
    for generator in Generator::ALL {
        let _ = OFFERED[generator.index()].get_or_init(|| match generator {
            Generator::Dlss => available_dlss(),
            Generator::Fsr => available_fsr(),
            Generator::Mvfg => available_mvfg(),
        });
        let found = offered_by(generator);
        let name = generator.name();
        lines.push(match found {
            Ok(most) => format!(
                "frame generation by {name} available: at most {most} generated to each frame of the title ({}x){}",
                most + 1,
                match generator {
                    Generator::Dlss => CAPPED_8GB_NOTE.get().map_or(String::new(), |note| format!(" ({note})")),
                    Generator::Mvfg => String::new(),
                    Generator::Fsr => format!("; versions {}", FSR_VERSIONS.get().map_or(String::new(), |v| v.join(", "))),
                }
            ),
            Err(why) => format!("frame generation by {name} not there: {why}"),
        });
    }
    crate::upscaler_prewarm::prepare(offered_by(Generator::Mvfg).is_ok());
    let ((generator, start), asked) = (wanted(), asked());
    let name = generator.name();
    let stood_down = asked > 0 && !crate::dlss::on();
    lines.push(format!(
        "frame generation {}; changed in the layer's menu, made at the first present it is on for",
        match start {
            0 if stood_down => format!(
                "off at the start (asked {}x, but frame generation needs an upscaler)",
                asked + 1
            ),
            0 => "off at the start".to_owned(),
            n if n < asked => format!("by {name} at the start, {n} generated to each frame ({}x; asked {}x)", n + 1, asked + 1),
            n => format!("by {name} at the start, {n} generated to each frame ({}x)", n + 1),
        },
    ));
    lines
}

/// The most frames NGX's feature generates to one of the title's, or why
/// it is not there.
fn available_dlss() -> Result<u32, String> {
    if !crate::device::is_discrete_nvidia() {
        return Err("host adapter is not a discrete NVIDIA GPU".to_owned());
    }
    let ngx = crate::dlss::ngx().ok_or("NGX is not ready (DLSS's line says why)")?;
    if CAMERA_SOURCE.get().is_none() {
        return Err(NO_CAMERA_HOOK.to_owned());
    }
    let _held = crate::dlss::lock();
    let mut caps = std::ptr::null_mut();
    // SAFETY: the core's export; it writes the map's pointer.
    let result = unsafe { (ngx.capability)(&mut caps) };
    if !succeeded(result) || caps.is_null() {
        return Err(format!(
            "NGX gave no capability parameters ({})",
            result_text(result)
        ));
    }
    let map = Map { params: caps, layout: ngx.layout };
    let available = map.get_i32(c"FrameGeneration.Available");
    let old_driver = map.get_i32(c"FrameGeneration.NeedsUpdatedDriver");
    let init_result = map.get_i32(c"FrameGeneration.FeatureInitResult");
    let driver = (map.get_u32(c"FrameGeneration.MinDriverVersionMajor"), map.get_u32(c"FrameGeneration.MinDriverVersionMinor"));
    let most = map.get_u32(c"DLSSG.MultiFrameCountMax");
    // SAFETY: a map from the capability call, which the caller destroys.
    unsafe { (ngx.destroy)(caps) };
    if old_driver.is_some_and(|v| v != 0) {
        return Err(format!("frame generation needs a newer driver (at least {:?}.{:?})", driver.0, driver.1));
    }
    if available != Some(1) {
        return Err(format!(
            "frame generation is not available (FrameGeneration.Available {available:?}, FeatureInitResult \
             {}; place nvngx_dlssg.dll in nvidia-sdk\\ or set VICTORY_STREAMLINE_DIR / XIAOHU_DLSS_PATH)",
            init_result_text(init_result)
        ));
    }
    if let Some(note) = count_note(most, crate::dlss::model_folder().is_some(), dlssg_version) {
        tracing::info!("{note}");
    }
    let raw_most = most.unwrap_or(1);
    crate::mfg::try_unlock_loaded_providers();
    let vram_mb = crate::host::host().and_then(dedicated_vram_mb);
    let no_8gb_cap = no_8gb_cap_override();
    let unlocked_most = crate::mfg::effective_max_generated(raw_most);
    let (effective, capped) = cap_dlssg_count(unlocked_most, vram_mb, no_8gb_cap);
    tracing::info!(
        raw_multi_frame_count_max = ?most,
        unlocked_max_generated = unlocked_most,
        effective_max_generated = effective,
        effective_max_x = effective + 1,
        vram_mb = vram_mb.unwrap_or(0),
        capped_by_8gb = capped,
        no_8gb_cap,
        "DLSS frame generation capabilities"
    );
    if capped {
        let mb = vram_mb.unwrap_or(0);
        let note = format!(
            "8 GB VRAM 2x safety cap active: {mb} MiB < 8.5 GiB, capped from {}x to 2x",
            unlocked_most.clamp(1, MOST_GENERATED) + 1
        );
        tracing::info!(
            vram_mb = mb,
            hardware_max_x = unlocked_most.clamp(1, MOST_GENERATED) + 1,
            headroom_mb = fg_vram_headroom_bytes(Generator::Dlss) >> 20,
            "DLSS frame generation: {note} (set VICTORY_FG_NO_8GB_CAP=1 to override)"
        );
        let _ = CAPPED_8GB_NOTE.set(note);
    }
    // Store NGX's raw native max; `effective_dlss_generated` applies both MFG unlocker
    // policy and the 8 GB VRAM 2x safety cap dynamically so lazily loaded
    // `nvngx_dlssg.dll` (patched in `make_ngx`) unlocks 3x-6x on >=8.5 GiB Ada cards
    // while 8 GB cards always stay at 2x unless explicitly overridden.
    Ok(raw_most.clamp(1, MOST_GENERATED))
}

/// Where NGX looks for the model `nvngx_dlssg.dll`, as a message says it:
/// `folder_named` is whether `XIAOHU_DLSS_PATH` names a model folder
/// (`crate::dlss::model_folder`); without one NGX has the program's own.
fn models_place(folder_named: bool) -> &'static str {
    let named = folder_named;
    if named {
        "the model folder XIAOHU_DLSS_PATH"
    } else {
        "victory.exe's folder, as XIAOHU_DLSS_PATH names no model folder"
    }
}

/// What is said where NGX reports no maximum of generated frames and 1 is
/// taken: `most` is its `DLSSG.MultiFrameCountMax`, none where it has none.
/// Nothing where it reports one. `folder_named` is as for [`models_place`];
/// `dlssg_version` gives what is said of the model's version
/// ([`dlssg_version`]), and is asked only for a note.
fn count_note(
    most: Option<u32>,
    folder_named: bool,
    dlssg_version: impl FnOnce() -> String,
) -> Option<String> {
    most.is_none().then(|| {
        format!(
            "frame generation by DLSS: NGX reports no maximum number of generated frames \
             (DLSSG.MultiFrameCountMax), so at most 1 is generated to each frame of the title (2x)\n  3x and 4x may \
             need a newer nvngx_dlssg.dll in {}; {}",
            models_place(folder_named),
            dlssg_version()
        )
    })
}

/// The file version of a program file (a DLL), as its version resource
/// holds it: major, minor, build and revision. Read from the resource's
/// `VS_FIXEDFILEINFO`, found by its signature with the structure version
/// 1.0 behind it (`verrsrc.h`); the signature alone is also in the code of
/// a file that reads version resources itself.
pub(crate) fn file_version(file: &[u8]) -> Option<[u16; 4]> {
    // The signature, then the structure's version where the whole is sought.
    let start = [0xFEEF_04BD_u32.to_le_bytes(), 0x0001_0000_u32.to_le_bytes()].concat();
    let at = file.windows(start.len()).position(|w| w == start)?;
    let u32_at = |at: usize| Some(u32::from_le_bytes(file.get(at..at + 4)?.try_into().ok()?));
    let (most, least) = (u32_at(at + 8)?, u32_at(at + 12)?);
    Some([
        (most >> 16) as u16,
        most as u16,
        (least >> 16) as u16,
        least as u16,
    ])
}

/// Formats a 4-part DLL file version (`VS_FIXEDFILEINFO`) as
/// `major.minor.build.revision`.
fn format_version(version: [u16; 4]) -> String {
    format!("{}.{}.{}.{}", version[0], version[1], version[2], version[3])
}

/// A DLL loaded in this process: its full path and its `VS_FIXEDFILEINFO` file
/// version.
#[cfg_attr(test, derive(Clone))]
struct LoadedDll {
    path: String,
    version: [u16; 4],
}

/// Queries the loaded module `name` for its on-disk path and `VS_FIXEDFILEINFO`
/// version, pinning the module handle with `GetModuleHandleExW` while reading
/// its path. Returns `None` if the module is not loaded, its path is truncated,
/// or its version resource cannot be read.
fn loaded_dll_path_and_version(name: &str) -> Option<(std::ffi::OsString, [u16; 4])> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::Foundation::FreeLibrary;
    use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleExW};
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let mut module = std::ptr::null_mut();
    // SAFETY: null-terminated module name and valid out-pointer; increments refcount on success.
    if unsafe { GetModuleHandleExW(0, wide.as_ptr(), &mut module) } == 0 || module.is_null() {
        return None;
    }
    let mut path = [0u16; 1024];
    // SAFETY: pinned module handle and buffer of the length given.
    let length =
        unsafe { GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32) } as usize;
    // SAFETY: releases the reference acquired by GetModuleHandleExW above.
    unsafe { FreeLibrary(module) };
    // The whole buffer: a path cut short.
    let path = path
        .get(..length)
        .filter(|p| !p.is_empty() && p.len() < 1024)?;
    let os_path = std::ffi::OsString::from_wide(path);
    let version = file_version(&std::fs::read(&os_path).ok()?)?;
    Some((os_path, version))
}

/// Queries the loaded module `name` for its display path and version (used only
/// on `0xbad00005` failure diagnostics).
fn loaded_dll_info(name: &str) -> Option<LoadedDll> {
    let (os_path, version) = loaded_dll_path_and_version(name)?;
    Some(LoadedDll {
        path: os_path.to_string_lossy().into_owned(),
        version,
    })
}

/// Whether the loaded `nvngx_dlss.dll` and `nvngx_dlssg.dll` 4-part file
/// versions differ.
fn version_mismatch(sr_ver: [u16; 4], fg_ver: [u16; 4]) -> bool {
    sr_ver != fg_ver
}

/// Warning text when loaded `nvngx_dlss.dll` and `nvngx_dlssg.dll` versions
/// disagree after `0xbad00005` (`InvalidParameter`); `None` when all four
/// version components match.
fn version_mismatch_warning(
    sr: &LoadedDll,
    fg: &LoadedDll,
    model_folder: Option<&str>,
    on_wine: bool,
) -> Option<String> {
    if !version_mismatch(sr.version, fg.version) {
        return None;
    }
    let place = match model_folder {
        Some(folder) => format!("the DLSS model folder ({folder}) or victory.exe's folder"),
        None => "victory.exe's folder (or a folder named by XIAOHU_DLSS_PATH)".to_owned(),
    };
    let wine_note = if on_wine {
        "; under Wine/Proton, the host NVIDIA driver's Wine copy of nvngx_dlssg.dll can shadow or mismatch a bundled nvngx_dlss.dll"
    } else {
        ""
    };
    Some(format!(
        "DLSS frame generation: nvngx_dlss.dll ({sr_ver} at {sr_path}) and nvngx_dlssg.dll \
         ({fg_ver} at {fg_path}) have mismatched versions; mismatched DLSS / DLSS-G DLLs can \
         fail evaluation with 0xbad00005 (InvalidParameter); place a matching pair in {place} \
         (NGX searches victory.exe's folder before the model folder; if 0xbad00005 recurs after \
         restarting, re-check the loaded paths reported here{wine_note})",
        sr_ver = format_version(sr.version),
        sr_path = sr.path,
        fg_ver = format_version(fg.version),
        fg_path = fg.path,
    ))
}

/// State for the one-shot `0xbad00005` DLL version mismatch check.
///
/// Retains already-read metadata for either DLL across retries so a loaded DLL
/// is not re-read from disk on repeated `0xbad00005` failures while the
/// companion DLL is absent, and stops all probing once both DLLs have been
/// compared.
struct VersionMismatchCheck {
    done: bool,
    sr: Option<LoadedDll>,
    fg: Option<LoadedDll>,
}

impl VersionMismatchCheck {
    const fn new() -> Self {
        Self {
            done: false,
            sr: None,
            fg: None,
        }
    }

    fn evaluate<F, M>(
        &mut self,
        mut lookup: F,
        model_folder: M,
        on_wine: bool,
    ) -> Option<([u16; 4], [u16; 4], String)>
    where
        F: FnMut(&str) -> Option<LoadedDll>,
        M: FnOnce() -> Option<String>,
    {
        if self.done {
            return None;
        }
        if self.sr.is_none() {
            self.sr = lookup("nvngx_dlss.dll");
        }
        if self.fg.is_none() {
            self.fg = lookup("nvngx_dlssg.dll");
        }
        let (Some(sr), Some(fg)) = (&self.sr, &self.fg) else {
            return None;
        };
        self.done = true;
        let sr_ver = sr.version;
        let fg_ver = fg.version;
        let folder = model_folder();
        let message = version_mismatch_warning(sr, fg, folder.as_deref(), on_wine);
        self.sr = None;
        self.fg = None;
        message.map(|msg| (sr_ver, fg_ver, msg))
    }
}

/// Checks once (only after an `InvalidParameter` / `0xbad00005` evaluation
/// failure) whether loaded `nvngx_dlss.dll` and `nvngx_dlssg.dll` have
/// mismatched versions, emitting at most one warning per run. Caches
/// already-read per-module metadata across retries if only one DLL is loaded,
/// and does zero work on healthy runs.
fn warn_if_dlss_version_mismatch() {
    static CHECKED: AtomicBool = AtomicBool::new(false);
    static STATE: Mutex<VersionMismatchCheck> = Mutex::new(VersionMismatchCheck::new());
    if CHECKED.load(Acquire) {
        return;
    }
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let warning = state.evaluate(loaded_dll_info, crate::dlss::model_folder, crate::host::on_wine());
    if state.done {
        CHECKED.store(true, Release);
    }
    drop(state);
    if let Some((sr_ver, fg_ver, message)) = warning {
        tracing::warn!(
            sr_version = %format_version(sr_ver),
            fg_version = %format_version(fg_ver),
            "{message}"
        );
    }
}

/// What a message says of the version of DLSS frame generation's model,
/// `nvngx_dlssg.dll`: `loaded` is the version of the file the process has
/// loaded by that name, `in_folder` that of the file in the model folder.
/// NGX may load a model from elsewhere (one it downloaded, under a name of
/// its own), so only a loaded file's version is said to be the one in use.
fn dlssg_version_said(loaded: Option<[u16; 4]>, in_folder: Option<[u16; 4]>) -> String {
    match (loaded, in_folder) {
        (Some(version), _) => {
            format!("the nvngx_dlssg.dll loaded is version {}", format_version(version))
        }
        (None, Some(version)) => format!(
            "the nvngx_dlssg.dll in the model folder is version {}; NGX may have loaded another",
            format_version(version)
        ),
        (None, None) => {
            "no nvngx_dlssg.dll is loaded by that name or in the model folder: its version is not known".to_owned()
        }
    }
}

/// [`dlssg_version_said`] of this process and its model folder; the
/// folder's file is read only where none is loaded.
fn dlssg_version() -> String {
    const FILE: &str = "nvngx_dlssg.dll";
    let in_folder = || {
        let folder = crate::dlss::model_folder()?;
        file_version(&std::fs::read(std::path::Path::new(&folder).join(FILE)).ok()?)
    };
    let loaded = loaded_dll_path_and_version(FILE).map(|(_, version)| version);
    let in_folder = if loaded.is_none() { in_folder() } else { None };
    dlssg_version_said(loaded, in_folder)
}

#[cfg(test)]
mod dlssg_version_tests {
    use super::{
        LoadedDll, NO_UPSCALER, VersionMismatchCheck, count_note, dlssg_version,
        dlssg_version_said, file_version, format_version, models_place, no_upscaler,
        version_mismatch, version_mismatch_warning,
    };

    /// A `VS_FIXEDFILEINFO` up to its file version.
    fn fixed(structure: u32, version: [u16; 4]) -> Vec<u8> {
        let [major, minor, build, revision] = version.map(u32::from);
        [
            0xFEEF_04BD,
            structure,
            (major << 16) | minor,
            (build << 16) | revision,
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()
    }

    /// #4191: with no `fsr\` folder the menu said only that the layer does
    /// not answer the title's upscaler, not that the runtime is missing.
    #[test]
    fn a_generator_not_prepared_says_why_its_runtime_is_not_there() {
        let said = no_upscaler(Some("no fsr/amd_fidelityfx_loader_dx12.dll"));
        assert!(said.starts_with("its runtime is not there (no fsr/amd_fidelityfx_loader_dx12.dll)"), "{said}");
        assert_eq!(no_upscaler(None), NO_UPSCALER);
    }

    #[test]
    fn a_file_version_is_read_from_the_version_resource() {
        let mut file = vec![0x4D, 0x5A, 0x90, 0x00, 0x03];
        file.extend(fixed(0x0001_0000, [310, 2, 1, 0]));
        file.extend([0u8; 16]);
        assert_eq!(file_version(&file), Some([310, 2, 1, 0]));
    }

    /// The driver's `nvngx_dlssg.dll` 310.2.1 has the signature three times
    /// in its code before its resource, each with other bytes behind it.
    #[test]
    fn the_signature_in_code_before_the_resource_is_passed_over() {
        let mut file = fixed(0x00D8_850F, [442, 0, 18432, 0]);
        file.extend([0xCC; 3]);
        file.extend(fixed(0x0001_0000, [310, 9, 16, 0]));
        assert_eq!(file_version(&file), Some([310, 9, 16, 0]));
    }

    #[test]
    fn a_file_without_a_version_resource_has_no_version() {
        assert_eq!(file_version(b"MZ, and nothing of a version"), None);
        assert_eq!(file_version(&fixed(0x00D8_850F, [442, 0, 18432, 0])), None);
        // The resource cut short of its version.
        assert_eq!(
            file_version(&fixed(0x0001_0000, [310, 2, 1, 0])[..12]),
            None
        );
        assert_eq!(file_version(&[]), None);
    }

    #[test]
    fn the_loaded_file_is_the_one_whose_version_is_said_to_be_in_use() {
        let said = dlssg_version_said(Some([310, 2, 1, 0]), Some([310, 9, 16, 0]));
        assert_eq!(said, "the nvngx_dlssg.dll loaded is version 310.2.1.0");
    }

    #[test]
    fn the_folders_file_is_not_said_to_be_the_one_in_use() {
        let said = dlssg_version_said(None, Some([310, 9, 16, 0]));
        assert_eq!(
            said,
            "the nvngx_dlssg.dll in the model folder is version 310.9.16.0; NGX may have loaded another"
        );
    }

    #[test]
    fn no_file_found_is_said_so() {
        let said = dlssg_version_said(None, None);
        assert_eq!(
            said,
            "no nvngx_dlssg.dll is loaded by that name or in the model folder: its version is not known"
        );
    }

    /// Whatever this process and its environment have, one of the three is said.
    #[test]
    fn something_is_said_of_this_process() {
        let said = dlssg_version();
        assert!(said.contains("nvngx_dlssg.dll"), "{said}");
    }

    #[test]
    fn a_missing_most_count_is_noted_with_the_models_version() {
        let note = count_note(None, true, || {
            "the nvngx_dlssg.dll loaded is version 310.2.1.0".to_owned()
        })
        .expect("a note");
        assert!(
            note.contains("at most 1 is generated to each frame of the title (2x)"),
            "{note}"
        );
        assert!(note.starts_with("frame generation by DLSS: "), "{note}");
        assert!(note.contains("DLSSG.MultiFrameCountMax"), "{note}");
        assert!(
            note.contains("3x and 4x may need a newer nvngx_dlssg.dll"),
            "{note}"
        );
        assert!(
            note.ends_with(
                "in the model folder XIAOHU_DLSS_PATH; the nvngx_dlssg.dll loaded is version 310.2.1.0"
            ),
            "{note}"
        );
    }

    #[test]
    fn without_a_model_folder_the_note_names_the_programs_own() {
        let note =
            count_note(None, false, || "its version is not known".to_owned()).expect("a note");
        assert!(
            note.ends_with(
                "nvngx_dlssg.dll in victory.exe's folder, as XIAOHU_DLSS_PATH names no model folder; its version is not known"
            ),
            "{note}"
        );
        assert!(!note.contains("the model folder XIAOHU_DLSS_PATH"), "{note}");
    }

    #[test]
    fn the_models_place_is_the_folder_named_or_the_programs_own() {
        assert_eq!(models_place(true), "the model folder XIAOHU_DLSS_PATH");
        assert_eq!(
            models_place(false),
            "victory.exe's folder, as XIAOHU_DLSS_PATH names no model folder"
        );
    }

    #[test]
    fn a_most_count_ngx_reports_is_not_noted_and_no_file_is_read() {
        for most in [1, 3] {
            assert_eq!(
                count_note(Some(most), true, || panic!("the version was asked for")),
                None
            );
            assert_eq!(
                count_note(Some(most), false, || panic!("the version was asked for")),
                None
            );
        }
    }

    #[test]
    fn format_version_joins_all_four_parts() {
        assert_eq!(format_version([310, 9, 16, 0]), "310.9.16.0");
        assert_eq!(format_version([310, 2, 1, 0]), "310.2.1.0");
        assert_eq!(format_version([3, 7, 20, 4]), "3.7.20.4");
    }

    #[test]
    fn matching_dlss_versions_are_not_mismatched() {
        assert!(!version_mismatch([310, 9, 16, 0], [310, 9, 16, 0]));
        assert!(!version_mismatch([3, 7, 20, 4], [3, 7, 20, 4]));
    }

    #[test]
    fn differing_dlss_and_dlssg_versions_are_mismatched() {
        assert!(version_mismatch([310, 9, 16, 0], [310, 2, 1, 0]));
        assert!(version_mismatch([310, 9, 16, 0], [310, 9, 15, 0]));
        assert!(version_mismatch([310, 9, 16, 0], [310, 9, 16, 1]));
        assert!(version_mismatch([3, 7, 20, 0], [310, 2, 1, 0]));
    }

    #[test]
    fn version_mismatch_warning_names_both_paths_versions_and_remediation() {
        let sr = LoadedDll {
            path: r"Z:\xiaohu\dlss\nvngx_dlss.dll".to_owned(),
            version: [310, 9, 16, 0],
        };
        let fg_old = LoadedDll {
            path: r"C:\windows\system32\nvngx_dlssg.dll".to_owned(),
            version: [310, 2, 1, 0],
        };
        let fg_same = LoadedDll {
            path: r"Z:\xiaohu\dlss\nvngx_dlssg.dll".to_owned(),
            version: [310, 9, 16, 0],
        };

        assert_eq!(
            version_mismatch_warning(&sr, &fg_same, Some(r"Z:\xiaohu\dlss"), true),
            None
        );

        let warned_wine = version_mismatch_warning(&sr, &fg_old, Some(r"Z:\xiaohu\dlss"), true)
            .expect("mismatch warning on Wine");
        assert!(warned_wine.contains("310.9.16.0"), "{warned_wine}");
        assert!(warned_wine.contains("310.2.1.0"), "{warned_wine}");
        assert!(warned_wine.contains(&sr.path), "{warned_wine}");
        assert!(warned_wine.contains(&fg_old.path), "{warned_wine}");
        assert!(warned_wine.contains("0xbad00005"), "{warned_wine}");
        assert!(warned_wine.contains(r"Z:\xiaohu\dlss"), "{warned_wine}");
        assert!(warned_wine.contains("Wine/Proton"), "{warned_wine}");

        let warned_win = version_mismatch_warning(&sr, &fg_old, None, false)
            .expect("mismatch warning on native Windows");
        assert!(warned_win.contains("victory.exe's folder"), "{warned_win}");
        assert!(warned_win.contains("XIAOHU_DLSS_PATH"), "{warned_win}");
        assert!(!warned_win.contains("Wine/Proton"), "{warned_win}");
    }

    #[test]
    fn mismatch_check_caches_present_dll_across_retries_until_companion_loads() {
        use std::cell::Cell;

        let sr = LoadedDll {
            path: r"Z:\xiaohu\dlss\nvngx_dlss.dll".to_owned(),
            version: [310, 9, 16, 0],
        };
        let fg = LoadedDll {
            path: r"C:\windows\system32\nvngx_dlssg.dll".to_owned(),
            version: [310, 2, 1, 0],
        };

        let mut check = VersionMismatchCheck::new();
        let sr_lookups = Cell::new(0usize);
        let fg_lookups = Cell::new(0usize);
        let fg_loaded = Cell::new(false);

        let lookup = |name: &str| match name {
            "nvngx_dlss.dll" => {
                sr_lookups.set(sr_lookups.get() + 1);
                Some(sr.clone())
            }
            "nvngx_dlssg.dll" => {
                fg_lookups.set(fg_lookups.get() + 1);
                fg_loaded.get().then(|| fg.clone())
            }
            other => panic!("unexpected module query: {other}"),
        };

        // First two retries: only nvngx_dlss.dll is loaded. It must be read once and cached.
        assert!(check.evaluate(lookup, || panic!("folder queried early"), true).is_none());
        assert!(check.evaluate(lookup, || panic!("folder queried early"), true).is_none());
        assert!(!check.done);
        assert_eq!(sr_lookups.get(), 1);
        assert_eq!(fg_lookups.get(), 2);

        // Third retry: companion DLL loads; cached SR metadata is reused and warning fires once.
        fg_loaded.set(true);
        let (sr_ver, fg_ver, msg) = check
            .evaluate(lookup, || Some(r"Z:\xiaohu\dlss".to_owned()), true)
            .expect("mismatch warning once both DLLs are loaded");
        assert_eq!(sr_ver, [310, 9, 16, 0]);
        assert_eq!(fg_ver, [310, 2, 1, 0]);
        assert!(msg.contains("310.9.16.0") && msg.contains("310.2.1.0"), "{msg}");
        assert!(check.done);
        assert_eq!(sr_lookups.get(), 1);
        assert_eq!(fg_lookups.get(), 3);

        // Subsequent retries after completion must perform zero lookups.
        assert!(check.evaluate(lookup, || panic!("folder queried after done"), true).is_none());
        assert_eq!(sr_lookups.get(), 1);
        assert_eq!(fg_lookups.get(), 3);
    }

    #[test]
    fn mismatch_check_does_not_reread_fg_dll_when_sr_is_never_loaded() {
        let fg = LoadedDll {
            path: r"C:\windows\system32\nvngx_dlssg.dll".to_owned(),
            version: [310, 2, 1, 0],
        };

        let mut check = VersionMismatchCheck::new();
        let mut sr_lookups = 0usize;
        let mut fg_lookups = 0usize;

        for _ in 0..8 {
            let res = check.evaluate(
                |name| match name {
                    "nvngx_dlss.dll" => {
                        sr_lookups += 1;
                        None
                    }
                    "nvngx_dlssg.dll" => {
                        fg_lookups += 1;
                        Some(fg.clone())
                    }
                    other => panic!("unexpected module query: {other}"),
                },
                || panic!("folder queried while SR absent"),
                false,
            );
            assert!(res.is_none());
        }

        // Only nvngx_dlss.dll (not loaded) is probed on retries; loaded nvngx_dlssg.dll is read once.
        assert_eq!(sr_lookups, 8);
        assert_eq!(fg_lookups, 1);
        assert!(!check.done);
    }
}

/// The most frames FSR generates to one of the title's, or why it is not
/// there: AMD's runtime, and a version of its frame generation for the card.
/// The layer's own generator needs only the frame's inputs, which come with the title's upscaler dispatch.
fn available_mvfg() -> Result<u32, String> {
    if CAMERA_SOURCE.get().is_none() {
        return Err(NO_CAMERA_HOOK.to_owned());
    }
    Ok(crate::mvfg::MOST)
}

fn available_fsr() -> Result<u32, String> {
    crate::ffx::prepare().map_err(|why| format!("AMD's FidelityFX runtime is not there: {why}"))?;
    if CAMERA_SOURCE.get().is_none() {
        return Err(NO_CAMERA_HOOK.to_owned());
    }
    let versions: Vec<String> = crate::ffx::versions(crate::ffx::CREATE_FRAMEGENERATION).into_iter().map(|(_, name)| name).collect();
    if versions.is_empty() {
        return Err("AMD's FidelityFX runtime offers no frame generation on this card".to_owned());
    }
    let _ = FSR_VERSIONS.set(versions);
    Ok(FSR_MOST)
}

/// What the layer's answer to the title's upscaler dispatch (DLSS's or
/// FSR's) knows of the frame.
pub(crate) struct Dispatched {
    /// The title's depth and motion vector textures.
    pub depth: This,
    pub vectors: This,
    pub render: [u32; 2],
    pub upscale: [u32; 2],
    pub vectors_scale: [f32; 2],
    /// As passed to the upscaler, in render pixels.
    pub jitter: [f32; 2],
    pub reset: bool,
    /// The two plane distances of the description (the title swaps them
    /// when its depth is inverted) and its vertical field of view, radians.
    pub planes: [f32; 2],
    pub fov: f32,
    pub depth_inverted: bool,
    pub vectors_jittered: bool,
    pub vectors_at_output: bool,
}

/// Our copies of a frame's depth and motion vectors. Whoever names them in
/// a list holds a share until the list has run.
pub(crate) struct InputCopies {
    depth: ID3D12Resource,
    vectors: ID3D12Resource,
    /// Width, height and format of the title's two textures.
    made_for: [(u64, u32, i32); 2],
    /// Combined host GPU allocation size of `depth` and `vectors` in bytes.
    bytes: u64,
}

impl InputCopies {
    pub(crate) fn depth(&self) -> &ID3D12Resource {
        &self.depth
    }
}

fn input_sizes_fit(render: [u32; 2], vectors: [u32; 2], made_for: [(u64, u32, i32); 2]) -> bool {
    [render, vectors].into_iter().zip(made_for).all(|(size, (width, height, _))| {
        !size.contains(&0) && u64::from(size[0]) <= width && size[1] <= height
    })
}

/// A frame's inputs, from its dispatch to its present.
struct Inputs {
    copies: Arc<InputCopies>,
    /// The set of [`COPIES`] they are in.
    slot: usize,
    render: [u32; 2],
    /// The part of the motion vector texture the frame uses.
    vectors_size: [u32; 2],
    vectors_scale: [f32; 2],
    jitter: [f32; 2],
    reset: bool,
    planes: [f32; 2],
    fov: f32,
    depth_inverted: bool,
    vectors_jittered: bool,
    vectors_at_output: bool,
    camera: Option<Camera>,
}

/// The most sets of copies frames take in turn ([`COPIES`]) where the swap
/// chain presents on a queue of its own: frame generation then reads a
/// frame's copies on that queue while the next frames are drawn on ours, so
/// the set given to the present being made, the set of a frame submitted
/// meanwhile and the set the next frame writes are three.
const COPY_SETS_MOST: usize = 3;

/// How many sets of copies frames take in turn: one where the frames' own
/// queue presents (frame generation's reading is then ahead of whatever
/// that queue runs next), else up to [`COPY_SETS_MOST`].
fn copy_sets() -> usize {
    if crate::slfg::present_queue().is_some() { COPY_SETS_MOST } else { 1 }
}

/// A set of copies of [`CopyPool`], and what writing it again waits for.
struct CopySlot<C> {
    copies: Option<C>,
    /// The present queue fence's value at which frame generation is done
    /// with these copies (`crate::slfg::present_fence`, 0: nothing to wait
    /// for), as said after the last present that gave them to it.
    release: u64,
    /// The title list whose recorded, not yet submitted upscaler dispatch
    /// writes this set.
    owner: Option<usize>,
}

impl<C> CopySlot<C> {
    const fn empty() -> Self {
        CopySlot { copies: None, release: 0, owner: None }
    }
}

/// [`CopyPool::pick`]'s choice: the set, and the present queue fence's
/// value the host queue waits for before the list that writes it runs (0:
/// none, it was reached).
#[derive(Debug, PartialEq, Eq)]
struct Picked {
    slot: usize,
    wait: u64,
}

/// Which set of copies an upscaler dispatch writes. With one set, always
/// the first, as with no present queue of its own. With more, never a set
/// frame generation may still read unless the host queue waits for it: not
/// the set given to the present being made, nor the set of the inputs
/// submitted for the next present, nor a set another title list's recorded
/// dispatch writes. The same title list keeps its set until its submission,
/// so a list that records two dispatches, or one discarded and recorded
/// again, writes one set.
struct CopyPool<C> {
    slots: [CopySlot<C>; COPY_SETS_MOST],
    /// The set given to the present being made ([`for_streamline`] to
    /// [`finish_streamline_present`]).
    presenting: Option<usize>,
    /// The set given to the last present made.
    last_tagged: Option<usize>,
}

impl<C> CopyPool<C> {
    const fn new() -> Self {
        CopyPool { slots: [CopySlot::empty(), CopySlot::empty(), CopySlot::empty()], presenting: None, last_tagged: None }
    }

    /// Whether a recorded dispatch holds any set.
    fn owned(&self) -> bool {
        self.slots.iter().any(|slot| slot.owner.is_some())
    }

    /// Title list `key` was submitted or its recording discarded: its set
    /// is not held for it any more (submitted inputs hold theirs through
    /// [`SUBMITTED`]).
    fn let_go(&mut self, key: usize) {
        for slot in &mut self.slots {
            if slot.owner == Some(key) {
                slot.owner = None;
            }
        }
    }

    /// The set `slot` was given to the present being made.
    fn give_to_present(&mut self, slot: usize) {
        self.presenting = Some(slot);
    }

    /// Drops the [`CopyPool::give_to_present`] reservation for a frame that
    /// was rejected before `Present`, without touching `last_tagged` or any
    /// slot's `release`.
    fn cancel_present(&mut self) {
        self.presenting = None;
    }

    /// Evicts idle copy sets (no active owner and not currently presenting)
    /// matching `idle`, returning them to drop outside the pool lock.
    fn evict_idle(&mut self, idle: impl Fn(&C) -> bool) -> Vec<C> {
        let mut evicted = Vec::new();
        for (i, slot) in self.slots.iter_mut().enumerate() {
            if slot.owner.is_some() || self.presenting == Some(i) {
                continue;
            }
            if slot.copies.as_ref().is_some_and(&idle) {
                if let Some(old) = slot.copies.take() {
                    evicted.push(old);
                }
                slot.release = 0;
                if self.last_tagged == Some(i) {
                    self.last_tagged = None;
                }
            }
        }
        evicted
    }

    /// The set title list `key`'s dispatch writes, held for it until its
    /// submission or its discard ([`CopyPool::let_go`]); `None` when every
    /// set is in use. `sets` is [`copy_sets`]; `submitted` is the set of
    /// [`SUBMITTED`]'s inputs; `reached` says whether the present queue's
    /// fence reached a value. Preferred, in order: the set the list holds
    /// already; a set made before whose release was reached, not the last
    /// present's; such a set not reached (the queue waits); a set not made
    /// yet; the last present's set (the queue waits).
    fn pick(&mut self, key: usize, sets: usize, submitted: Option<usize>, reached: impl Fn(u64) -> bool) -> Option<Picked> {
        if sets <= 1 {
            return Some(Picked { slot: 0, wait: 0 });
        }
        let sets = sets.min(COPY_SETS_MOST);
        if let Some(slot) = self.slots[..sets].iter().position(|slot| slot.owner == Some(key)) {
            return Some(self.reserve(slot, key, &reached));
        }
        let last = self.last_tagged;
        let choice = self
            .first_free(sets, submitted, |at, slot| slot.copies.is_some() && Some(at) != last && reached(slot.release))
            .or_else(|| self.first_free(sets, submitted, |at, slot| slot.copies.is_some() && Some(at) != last))
            .or_else(|| self.first_free(sets, submitted, |_, slot| slot.copies.is_none()))
            .or_else(|| self.first_free(sets, submitted, |_, slot| slot.copies.is_some()))?;
        Some(self.reserve(choice, key, &reached))
    }

    /// The first of the first `sets` sets that no one else holds or reads
    /// and that `want` takes.
    fn first_free(&self, sets: usize, submitted: Option<usize>, want: impl Fn(usize, &CopySlot<C>) -> bool) -> Option<usize> {
        self.slots[..sets]
            .iter()
            .enumerate()
            .position(|(at, slot)| slot.owner.is_none() && Some(at) != submitted && Some(at) != self.presenting && want(at, slot))
    }

    fn reserve(&mut self, slot: usize, key: usize, reached: &impl Fn(u64) -> bool) -> Picked {
        let chosen = &mut self.slots[slot];
        chosen.owner = Some(key);
        Picked { slot, wait: if reached(chosen.release) { 0 } else { chosen.release } }
    }

    /// New copies in set `slot`; the ones it held, with when frame
    /// generation is done with them. Nothing reads the new ones yet.
    fn install(&mut self, slot: usize, copies: C) -> Option<(C, u64)> {
        let chosen = &mut self.slots[slot];
        let release = std::mem::take(&mut chosen.release);
        chosen.copies.replace(copies).map(|old| (old, release))
    }

    /// The present the set of [`CopyPool::give_to_present`] was given to is
    /// made, and frame generation is done with it once the present queue's
    /// fence reaches `release` (0: at once): it is written again only after
    /// that. No set given: nothing changes.
    fn presented(&mut self, release: u64) {
        let Some(at) = self.presenting.take() else { return };
        self.last_tagged = Some(at);
        self.slots[at].release = release;
    }

    /// Takes every set's copies with when frame generation is done with
    /// them, and forgets which set is where.
    fn forget(&mut self) -> Vec<(C, u64)> {
        self.presenting = None;
        self.last_tagged = None;
        let mut taken = Vec::new();
        for slot in &mut self.slots {
            let slot = std::mem::replace(slot, CopySlot::empty());
            if let Some(copies) = slot.copies {
                taken.push((copies, slot.release));
            }
        }
        taken
    }
}

/// The sets of copies frames take in turn ([`CopyPool`]). Lock order: before
/// [`SUBMITTED`]; [`PENDING`] is never held when it is taken.
static COPIES: Mutex<CopyPool<Arc<InputCopies>>> = Mutex::new(CopyPool::new());

/// A set of [`COPIES`] is held for a recorded dispatch ([`CopyPool::owned`]).
static COPY_OWNED: AtomicBool = AtomicBool::new(false);

/// Dispatches whose copies were left out since the last report: every set
/// was in use.
static NO_COPY_SET: AtomicU64 = AtomicU64::new(0);

/// Dispatches whose copies were left out since the last report:
/// [`COPY_WAITS_MOST`] host lists waited already.
static WAITS_FULL: AtomicU64 = AtomicU64::new(0);

/// A host list that waits before it runs: an upscaler dispatch recorded
/// into it writes a set of copies frame generation may still read until the
/// present queue's fence reaches `value`.
#[derive(Debug, PartialEq, Eq)]
struct CopyWait {
    /// The host list's command list, as a raw pointer (only compared).
    host: usize,
    /// The title list it was recorded for, until the title submits that
    /// list; `None` after. Its host lists may run later than that (a part
    /// held behind a memory value wait), after the title reset the list.
    title: Option<usize>,
    value: u64,
}

/// The waits of host lists not yet sent to a host queue ([`COPY_WAITS`]).
struct CopyWaits(Vec<CopyWait>);

impl CopyWaits {
    const fn new() -> Self {
        CopyWaits(Vec::new())
    }

    /// Host list `host` of title list `title` waits for `value`; a second
    /// wait of the same pair keeps the later value. `false`, nothing noted,
    /// where [`COPY_WAITS_MOST`] wait already.
    fn register(&mut self, host: usize, title: usize, value: u64) -> bool {
        if let Some(wait) = self.0.iter_mut().find(|wait| wait.host == host && wait.title == Some(title)) {
            wait.value = wait.value.max(value);
            return true;
        }
        if self.0.len() >= COPY_WAITS_MOST {
            return false;
        }
        self.0.push(CopyWait { host, title: Some(title), value });
        true
    }

    /// The title submitted list `title`: the waits of its host lists stay
    /// until those are sent, whatever the title does with its list.
    fn hand_over(&mut self, title: usize) {
        for wait in &mut self.0 {
            if wait.title == Some(title) {
                wait.title = None;
            }
        }
    }

    /// Title list `title`'s recording was discarded before it was submitted:
    /// its host lists never run, nor go their waits.
    fn discard(&mut self, title: usize) {
        self.0.retain(|wait| wait.title != Some(title));
    }

    /// The host lists `sent` says are about to go to a queue: their waits
    /// taken, and the latest value of them back (0: none).
    fn take_max(&mut self, sent: impl Fn(usize) -> bool) -> u64 {
        let mut most = 0;
        self.0.retain(|wait| {
            let taken = sent(wait.host);
            if taken {
                most = most.max(wait.value);
            }
            !taken
        });
        most
    }
}

/// Waits of host lists not yet sent ([`copy_waits`]); and whether there are
/// any, changed only under that lock. Taken with no other lock held.
static COPY_WAITS: Mutex<CopyWaits> = Mutex::new(CopyWaits::new());
static COPY_WAITS_ANY: AtomicBool = AtomicBool::new(false);

/// The most [`COPY_WAITS`] at once. A wait goes when its host list is sent
/// or its recording discarded; this bounds what host lists never sent
/// would leave. A dispatch past it has its copies left out (its frame is
/// presented without inputs) rather than a wait dropped.
const COPY_WAITS_MOST: usize = 64;

/// `XIAOHU_FG_INPUT_RING` (alias `VICTORY_FG_INPUT_RING`), default off: the
/// most input copy pairs kept in a ring, so that a frame's copies are never
/// written while a list, a present of the pacer or Streamline's frame
/// generation still reads the pair of an earlier frame. Off (unset, `0`,
/// `off`): the one pair of before, written every frame. `1` / `on`:
/// [`INPUT_RING_ON`] pairs at most; a number from 2 to [`INPUT_RING_MOST`]:
/// that many. Pairs are made only when every pair there is still read, so
/// the ring holds as many as are read at once (two or three with xiaohu's
/// own generation, up to the swap chain's buffers plus two with Streamline's).
fn input_ring_most() -> usize {
    static MOST: OnceLock<usize> = OnceLock::new();
    *MOST.get_or_init(|| {
        let most = parse_input_ring(env_var("VICTORY_FG_INPUT_RING", "XIAOHU_FG_INPUT_RING").as_deref());
        tracing::info!(
            most,
            "frame generation: input copy ring (XIAOHU_FG_INPUT_RING; 0 = one pair written every frame, as before)"
        );
        most
    })
}

/// Pairs in the ring with `XIAOHU_FG_INPUT_RING=1`.
const INPUT_RING_ON: usize = 6;
/// The most pairs `XIAOHU_FG_INPUT_RING` may ask for.
const INPUT_RING_MOST: usize = 12;

/// `XIAOHU_FG_INPUT_RING`'s value: 0 (off), or the most pairs.
fn parse_input_ring(raw: Option<&str>) -> usize {
    let Some(raw) = raw.map(|v| v.trim().to_ascii_lowercase()) else { return 0 };
    match raw.as_str() {
        "" | "0" | "off" | "false" | "no" => 0,
        "1" | "on" | "true" | "yes" => INPUT_RING_ON,
        n => n.parse::<usize>().map_or(0, |n| n.clamp(2, INPUT_RING_MOST)),
    }
}

/// The ring's pairs, and where the search for a pair to write over
/// starts when every pair is read and the ring is full.
struct InputRing {
    slots: Vec<Arc<InputCopies>>,
    next: usize,
}

static RING: Mutex<InputRing> = Mutex::new(InputRing { slots: Vec::new(), next: 0 });
/// Frames whose copies went into a pair still read (the ring was full).
static RING_FULL: AtomicU64 = AtomicU64::new(0);

/// What the ring does for a frame's copies, given for each pair whether
/// nothing but the ring holds it (no list, present or Streamline tag reads
/// it any more).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RingPick {
    /// Write into this pair, which nothing reads.
    Reuse(usize),
    /// Make a pair: every pair is read and the ring has room.
    Make,
    /// Every pair is read and the ring is full: write into this one (the
    /// oldest written), as the single pair always was.
    Full(usize),
}

static FG_COMPACT_SAVED_BYTES: AtomicU64 = AtomicU64::new(0);
static FG_COMPACT_EVENTS: AtomicU64 = AtomicU64::new(0);

/// Records `bytes` reclaimed or avoided by `XIAOHU_FG_COMPACT` and logs MB saved.
pub(crate) fn note_fg_compact_saved(reason: &'static str, bytes: u64) {
    if bytes == 0 || !crate::perf_flags::fg_compact() {
        return;
    }
    let prev = FG_COMPACT_SAVED_BYTES.fetch_add(bytes, Relaxed);
    let total = prev.saturating_add(bytes);
    let events = FG_COMPACT_EVENTS.fetch_add(1, Relaxed) + 1;
    let reclaimed_mb = bytes >> 20;
    let total_mb = total >> 20;
    if reclaimed_mb > 0 || (total_mb > (prev >> 20)) {
        tracing::info!(
            reclaimed_mb,
            total_saved_mb = total_mb,
            events,
            reason,
            "frame generation: compact memory saved (XIAOHU_FG_COMPACT)"
        );
    }
}

/// Pure compaction decision for the input-copy ring under `XIAOHU_FG_COMPACT`:
/// - Any slot whose key differs from `current_key` is dropped from the ring
///   (freed immediately if idle, or released once its in-flight GPU work lands).
/// - When `!fg_active`, all idle slots are evicted (busy slots stay until done).
/// - When `fg_active && under_pressure`, all busy slots plus at most 1 matching
///   idle spare are kept so the next frame never stalls on allocation.
/// - When `fg_active && !under_pressure`, all matching slots are kept.
fn plan_input_ring_compaction<K: PartialEq>(
    slots: &[(K, bool)],
    current_key: Option<&K>,
    under_pressure: bool,
    fg_active: bool,
) -> Vec<bool> {
    let keep_idle_spares = if !fg_active {
        0
    } else if under_pressure {
        1
    } else {
        usize::MAX
    };
    let mut spares_kept = 0usize;
    slots
        .iter()
        .map(|(k, is_idle)| {
            if current_key.is_some_and(|want| k != want) {
                return false;
            }
            if !*is_idle {
                true
            } else if spares_kept < keep_idle_spares {
                spares_kept += 1;
                true
            } else {
                false
            }
        })
        .collect()
}

/// Pure helper returning the slot indices to keep when trimming idle input-copy
/// ring slots under memory pressure: every busy slot (`!idle[i]`) is kept, plus
/// up to `keep_idle_spares` idle slots (1 under active FG so the next frame has
/// a ready target without allocating).
fn select_ring_keep_mask(idle: &[bool], keep_idle_spares: usize) -> Vec<bool> {
    let mut spares_kept = 0usize;
    idle.iter()
        .map(|&is_idle| {
            if !is_idle {
                true
            } else if spares_kept < keep_idle_spares {
                spares_kept += 1;
                true
            } else {
                false
            }
        })
        .collect()
}

/// GPU allocation size in bytes for a committed texture description.
pub(crate) fn texture_alloc_bytes(desc: &D3D12_RESOURCE_DESC) -> u64 {
    let Some(host) = crate::host::host() else {
        return 0;
    };
    // SAFETY: plain query on a live device.
    unsafe { host.device.GetResourceAllocationInfo(0, &[*desc]).SizeInBytes }
}

/// Trims idle (`Arc::strong_count == 1`) input-copy ring slots down to at most
/// one matching spare under `XIAOHU_VRAM_WATERMARKS` `trim_pressure`, returning
/// `(evicted_slots, evicted_bytes)`. Drops COM resources outside `RING`.
pub(crate) fn trim_input_ring_for_watermarks() -> (usize, u64) {
    if !crate::cardmem::trim_pressure() {
        return (0, 0);
    }
    let (evicted, bytes) = trim_ring_idle_slots(1);
    let count = evicted.len();
    drop(evicted);
    if bytes > 0 {
        crate::cardmem::note_watermark_saved(
            crate::cardmem::WatermarkConsumer::FrameGen,
            bytes,
        );
    }
    (count, bytes)
}

fn trim_ring_idle_slots(keep_idle_spares: usize) -> (Vec<Arc<InputCopies>>, u64) {
    let Ok(mut ring) = RING.try_lock() else {
        return (Vec::new(), 0);
    };
    if ring.slots.len() <= keep_idle_spares {
        return (Vec::new(), 0);
    }
    let idle: Vec<bool> = ring.slots.iter().map(|c| Arc::strong_count(c) == 1).collect();
    let keep = select_ring_keep_mask(&idle, keep_idle_spares);
    if keep.iter().all(|&k| k) {
        return (Vec::new(), 0);
    }
    let mut kept = Vec::with_capacity(ring.slots.len());
    let mut evicted = Vec::new();
    let mut bytes = 0u64;
    for (slot, k) in ring.slots.drain(..).zip(keep) {
        if k {
            kept.push(slot);
        } else {
            bytes = bytes.saturating_add(slot.bytes);
            evicted.push(slot);
        }
    }
    ring.slots = kept;
    ring.next = if ring.slots.is_empty() { 0 } else { ring.next % ring.slots.len() };
    (evicted, bytes)
}

/// Periodic (1 Hz) frame-generation compaction under `XIAOHU_FG_COMPACT`:
/// - While FG is off/paused, drops idle `COPIES` and idle `RING` slots.
/// - While FG is active under VRAM pressure, trims `RING` down to busy + 1 spare.
/// - Also compacts idle title HUD-less textures (`crate::hudless`).
pub(crate) fn compact_under_pressure() {
    if !crate::perf_flags::fg_compact() {
        return;
    }
    let fg_active = generated_each() != 0
        || (crate::slfg::live() && asked_count() != 0 && !min_fps_paused());
    let under_pressure = crate::cardmem::trim_pressure_raw();
    if !fg_active {
        let mut evicted_bytes = 0u64;
        let dropped_pool = if let Ok(mut pool) = COPIES.try_lock() {
            pool.evict_idle(|c| Arc::strong_count(c) == 1)
        } else {
            Vec::new()
        };
        for old in dropped_pool {
            evicted_bytes = evicted_bytes.saturating_add(old.bytes);
            drop(old);
        }
        let (evicted, ring_bytes) = trim_ring_idle_slots(0);
        drop(evicted);
        evicted_bytes = evicted_bytes.saturating_add(ring_bytes);
        if evicted_bytes > 0 {
            note_fg_compact_saved("input_copies_inactive", evicted_bytes);
        }
    } else if under_pressure {
        let (evicted, ring_bytes) = trim_ring_idle_slots(1);
        drop(evicted);
        if ring_bytes > 0 {
            note_fg_compact_saved("input_copies_pressure", ring_bytes);
        }
    }
    crate::hudless::compact_under_pressure(under_pressure);
}

/// Called when Streamline switches DLSS-G off so idle input copies are freed
/// immediately under `XIAOHU_FG_COMPACT` instead of staying pinned.
pub(crate) fn on_streamline_fg_off() {
    if !crate::perf_flags::fg_compact() {
        return;
    }
    if generated_each() != 0 {
        return;
    }
    let mut evicted_bytes = 0u64;
    let dropped_pool = if let Ok(mut pool) = COPIES.try_lock() {
        pool.evict_idle(|c| Arc::strong_count(c) == 1)
    } else {
        Vec::new()
    };
    for old in dropped_pool {
        evicted_bytes = evicted_bytes.saturating_add(old.bytes);
        drop(old);
    }
    let (evicted, ring_bytes) = trim_ring_idle_slots(0);
    drop(evicted);
    evicted_bytes = evicted_bytes.saturating_add(ring_bytes);
    if evicted_bytes > 0 {
        note_fg_compact_saved("streamline_fg_off", evicted_bytes);
    }
}

fn ring_pick(idle: &[bool], most: usize, next: usize) -> RingPick {
    let n = idle.len();
    if n != 0 {
        // From the pair after the last written, so that pairs take turns.
        for k in 0..n {
            let i = (next + k) % n;
            if idle[i] {
                return RingPick::Reuse(i);
            }
        }
    }
    if n < most.max(1) {
        RingPick::Make
    } else {
        RingPick::Full(next % n)
    }
}

/// Inputs by the title list their dispatch was recorded into, until that
/// list is submitted; and whether there are any.
static PENDING: Mutex<Vec<(usize, Inputs)>> = Mutex::new(Vec::new());
static PENDING_ANY: AtomicBool = AtomicBool::new(false);

/// The inputs of the dispatch last submitted, until a present takes them.
static SUBMITTED: Mutex<Option<Inputs>> = Mutex::new(None);

// Since the last report.
/// By generator ([`Generator::index`]).
static GENERATED: [AtomicU64; 3] = [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];
static PRESENTED: AtomicU64 = AtomicU64::new(0);
static TITLE_FRAMES: AtomicU64 = AtomicU64::new(0);
/// By generator.
static FAILED: [AtomicU64; 3] = [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];
static NO_INPUTS: AtomicU64 = AtomicU64::new(0);
static NO_CAMERA: AtomicU64 = AtomicU64::new(0);
static STEPPED_ASIDE: AtomicU64 = AtomicU64::new(0);
static VRAM_GUARDED: AtomicU64 = AtomicU64::new(0);
static RESETS: AtomicU64 = AtomicU64::new(0);
static LATE: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);
static COPIED: AtomicU64 = AtomicU64::new(0);
static UNSUBMITTED: AtomicU64 = AtomicU64::new(0);
/// Since the start; by generator.
static FEATURES: [AtomicU64; 3] = [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];
static COPIES_MADE: AtomicU64 = AtomicU64::new(0);

fn describe(texture: &ID3D12Resource) -> (D3D12_RESOURCE_DESC, (u64, u32, i32)) {
    // SAFETY: a live resource.
    let desc = unsafe { texture.GetDesc() };
    (desc, (desc.Width, desc.Height, desc.Format.0))
}

/// A texture of ours like `desc`, in `state`.
pub(crate) fn texture(desc: &D3D12_RESOURCE_DESC, state: D3D12_RESOURCE_STATES) -> Option<ID3D12Resource> {
    let host = crate::host::host()?;
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a texture.
    match unsafe { host.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut made) } {
        Ok(()) => made.inspect(|t| {
            crate::hostmem::committed(crate::hostmem::Pool::FrameGen, &heap, t);
            crate::residency::set_resource(&host.device, t, crate::residency::Priority::Critical);
        }),
        Err(e) => {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    error = %e,
                    width = desc.Width,
                    height = desc.Height,
                    format = desc.Format.0,
                    "frame generation: a texture of ours could not be made (said once)"
                );
            }
            None
        }
    }
}

/// Our copies for a depth and a motion vector texture of the title, in the
/// set a dispatch of title list `key` writes ([`CopyPool::pick`]): the ones
/// there are if they fit, else new ones; with the release its list waits
/// for first, if any. `None`: a texture could not be made, or every set is
/// in use.
fn input_copies(depth: &ID3D12Resource, vectors: &ID3D12Resource, key: usize) -> Option<(Arc<InputCopies>, Picked)> {
    let sets = copy_sets();
    if sets <= 1 {
        let most = input_ring_most();
        if most != 0 {
            return ring_copies(depth, vectors, most).map(|c| (c, Picked { slot: 0, wait: 0 }));
        }
        let (depth_desc, depth_key) = describe(depth);
        let (vectors_desc, vectors_key) = describe(vectors);
        let made_for = [depth_key, vectors_key];
        let mut pool = held(&COPIES);
        let slot = &mut pool.slots[0].copies;
        if let Some(copies) = slot.as_ref().filter(|c| c.made_for == made_for) {
            return Some((copies.clone(), Picked { slot: 0, wait: 0 }));
        }
        let made = make_copies((depth_desc, depth_key), (vectors_desc, vectors_key))?;
        let prev = slot.replace(made.clone());
        drop(pool);
        if let Some(old) = prev {
            let idle_bytes = if crate::perf_flags::fg_compact() && Arc::strong_count(&old) == 1 {
                old.bytes
            } else {
                0
            };
            drop(old);
            if idle_bytes > 0 {
                note_fg_compact_saved("input_copy_mismatch", idle_bytes);
            }
        }
        return Some((made, Picked { slot: 0, wait: 0 }));
    }
    let (depth_desc, depth_key) = describe(depth);
    let (vectors_desc, vectors_key) = describe(vectors);
    let made_for = [depth_key, vectors_key];
    let reached = crate::slfg::present_reached_by_now();
    let (picked, fits) = {
        let mut pool = held(&COPIES);
        let submitted = held(&SUBMITTED).as_ref().map(|inputs| inputs.slot);
        let Some(picked) = pool.pick(key, sets, submitted, reached) else {
            drop(pool);
            NO_COPY_SET.fetch_add(1, Relaxed);
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    sets,
                    "frame generation: every set of input copies is in use; a frame goes without depth and motion vectors (said once)"
                );
            }
            return None;
        };
        COPY_OWNED.store(true, Relaxed);
        let fits = pool.slots[picked.slot].copies.as_ref().filter(|c| c.made_for == made_for).cloned();
        (picked, fits)
    };
    if let Some(copies) = fits {
        return Some((copies, picked));
    }
    // The set is held for `key`: no other dispatch takes it meanwhile.
    let made = make_copies((depth_desc, depth_key), (vectors_desc, vectors_key))?;
    let old = held(&COPIES).install(picked.slot, made.clone());
    if let Some((old, release)) = old {
        let_go_copies(old, release);
    }
    // New textures: frame generation reads none of them yet.
    Some((made, Picked { slot: picked.slot, wait: 0 }))
}

/// A new pair of copies for textures like these two.
fn make_copies(
    (depth_desc, depth_key): (D3D12_RESOURCE_DESC, (u64, u32, i32)),
    (vectors_desc, vectors_key): (D3D12_RESOURCE_DESC, (u64, u32, i32)),
) -> Option<Arc<InputCopies>> {
    // As the title's, less what only its own use needs: a copy is written
    // by copies and read by the feature.
    let like = |mut desc: D3D12_RESOURCE_DESC| {
        desc.Alignment = 0;
        desc.Flags &= D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
        desc
    };
    let d_desc = like(depth_desc);
    let v_desc = like(vectors_desc);
    let depth = texture(&d_desc, INPUT_REST)?;
    let vectors = texture(&v_desc, INPUT_REST)?;
    let bytes = texture_alloc_bytes(&d_desc).saturating_add(texture_alloc_bytes(&v_desc));
    let made_for = [depth_key, vectors_key];
    let made = Arc::new(InputCopies {
        depth,
        vectors,
        made_for,
        bytes,
    });
    COPIES_MADE.fetch_add(1, Relaxed);
    tracing::debug!(
        depth = format_args!("{}x{} format {}", depth_key.0, depth_key.1, depth_key.2),
        motion_vectors = format_args!("{}x{} format {}", vectors_key.0, vectors_key.1, vectors_key.2),
        "frame generation: copies of the frame's depth and motion vectors made"
    );
    Some(made)
}

/// [`input_copies`] with the ring (`XIAOHU_FG_INPUT_RING`): a pair nothing
/// reads any more, else a new one while the ring has room, else the oldest
/// written. Pairs for other sizes or formats leave the ring (whoever still
/// reads one keeps it until done).
fn ring_copies(depth: &ID3D12Resource, vectors: &ID3D12Resource, most: usize) -> Option<Arc<InputCopies>> {
    let depth_d = describe(depth);
    let vectors_d = describe(vectors);
    let key = [depth_d.1, vectors_d.1];
    let compact = crate::perf_flags::fg_compact();
    let under_pressure = compact && crate::cardmem::trim_pressure_raw();
    let mut evicted_mismatch: Vec<Arc<InputCopies>> = Vec::new();
    let mut evicted_mismatch_idle_bytes = 0u64;
    let mut evicted_pressure: Vec<Arc<InputCopies>> = Vec::new();
    let mut evicted_pressure_bytes = 0u64;
    let picked = {
        let mut ring = held(&RING);
        if ring.slots.iter().any(|c| c.made_for != key) {
            if compact {
                let mut kept = Vec::with_capacity(ring.slots.len());
                for slot in ring.slots.drain(..) {
                    if slot.made_for == key {
                        kept.push(slot);
                    } else {
                        if Arc::strong_count(&slot) == 1 {
                            evicted_mismatch_idle_bytes =
                                evicted_mismatch_idle_bytes.saturating_add(slot.bytes);
                        }
                        evicted_mismatch.push(slot);
                    }
                }
                ring.slots = kept;
            } else {
                ring.slots.retain(|c| c.made_for == key);
            }
            ring.next = 0;
        }
        let idle: Vec<bool> = ring.slots.iter().map(|c| Arc::strong_count(c) == 1).collect();
        let i = match ring_pick(&idle, most, ring.next) {
            RingPick::Reuse(i) => i,
            RingPick::Make => {
                let made = make_copies(depth_d, vectors_d);
                match made {
                    Some(made) => {
                        ring.slots.push(made);
                        let n = ring.slots.len();
                        if n > 1 {
                            tracing::debug!(pairs = n, most, "frame generation: input copy ring grew");
                        }
                        n - 1
                    }
                    // No room on the card: write over the oldest, if any.
                    None if !ring.slots.is_empty() => {
                        RING_FULL.fetch_add(1, Relaxed);
                        ring.next % ring.slots.len()
                    }
                    None => return None,
                }
            }
            RingPick::Full(i) => {
                if RING_FULL.fetch_add(1, Relaxed) == 0 {
                    tracing::info!(most, "frame generation: input copy ring full; a pair still read is written (said once)");
                }
                i
            }
        };
        let picked = ring.slots[i].clone();
        ring.next = (i + 1) % ring.slots.len();
        // Under XIAOHU_FG_COMPACT + VRAM pressure, trim excess idle slots
        // while keeping `picked` (now strong_count >= 2), all other busy slots,
        // and at most 1 matching idle spare.
        if under_pressure && ring.slots.len() > 2 {
            let desc: Vec<([(u64, u32, i32); 2], bool)> = ring
                .slots
                .iter()
                .map(|c| (c.made_for, Arc::strong_count(c) == 1))
                .collect();
            let keep = plan_input_ring_compaction(&desc, Some(&key), true, true);
            if !keep.iter().all(|&k| k) {
                let mut kept = Vec::with_capacity(ring.slots.len());
                for (slot, k) in ring.slots.drain(..).zip(keep) {
                    if k {
                        kept.push(slot);
                    } else {
                        evicted_pressure_bytes = evicted_pressure_bytes.saturating_add(slot.bytes);
                        evicted_pressure.push(slot);
                    }
                }
                ring.slots = kept;
                ring.next = if ring.slots.is_empty() { 0 } else { ring.next % ring.slots.len() };
            }
        }
        picked
    };
    drop(evicted_mismatch);
    drop(evicted_pressure);
    if evicted_mismatch_idle_bytes > 0 {
        note_fg_compact_saved("input_ring_mismatch", evicted_mismatch_idle_bytes);
    }
    if evicted_pressure_bytes > 0 {
        note_fg_compact_saved("input_ring_pressure", evicted_pressure_bytes);
    }
    Some(picked)
}

/// Lets go of copies a set held: at once where no present on a queue of its
/// own gave them to frame generation (`release` 0; a list that names them
/// holds a share of its own until it has run), else once frame generation
/// is done with them.
fn let_go_copies(copies: Arc<InputCopies>, release: u64) {
    if release == 0 {
        drop(copies);
    } else {
        crate::slfg::retire_after_present(release, Box::new(copies));
    }
}

/// Notes that `list`, a host list of title list `key`, waits for the
/// present queue's fence to reach `value` before it runs ([`copy_waits`]).
/// `false`, counted and said once, where [`COPY_WAITS_MOST`] wait already:
/// then its copies are not recorded.
fn wait_before(key: usize, list: &HostList, value: u64) -> bool {
    let mut waits = held(&COPY_WAITS);
    if waits.register(list.list.as_raw() as usize, key, value) {
        COPY_WAITS_ANY.store(true, Relaxed);
        return true;
    }
    drop(waits);
    WAITS_FULL.fetch_add(1, Relaxed);
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::warn!(
            waiting = COPY_WAITS_MOST,
            "frame generation: too many lists not yet submitted wait for frame generation; a frame goes without depth and motion vectors (said once)"
        );
    }
    false
}

/// Before `runs` go to a host queue: the present queue fence's value they
/// wait for first (0: none), their waits taken. Their upscaler dispatches
/// write a set of copies frame generation may still read
/// (`crate::slfg::present_queue`). One relaxed load where no list waits.
pub(crate) fn copy_waits(runs: &[&HostList]) -> u64 {
    if !COPY_WAITS_ANY.load(Relaxed) {
        return 0;
    }
    let mut waits = held(&COPY_WAITS);
    let value = waits.take_max(|host| runs.iter().any(|run| run.list.as_raw() as usize == host));
    COPY_WAITS_ANY.store(!waits.0.is_empty(), Relaxed);
    value
}

/// The present [`for_streamline`] gave inputs to is made, and frame
/// generation is done with them once the present queue's fence reaches
/// `release` (0: at once; `crate::slfg::after_present`): their set is
/// written again only after that. No inputs given: nothing changes.
pub(crate) fn finish_streamline_present(release: u64) {
    held(&COPIES).presented(release);
}

/// What the card's time in [`dispatched`]'s copies goes under
/// (`crate::cardzones`).
pub(crate) const CARD_INPUTS: &str = "layer: frame generation's copies of depth and motion vectors";

/// The title's upscaler dispatch was answered on `list`, the host side of
/// `title_list`: the frame's depth and motion vectors are copied where the
/// dispatch stands, and its camera is read.
pub(crate) fn dispatched(list: &HostList, title_list: This, d: &Dispatched) {
    // Streamline's frame generation (`crate::slfg`) and Frame Warp (`crate::framewarp`)
    // read the same depth/camera copies.
    if generated_each() == 0
        && !(crate::slfg::live() && asked_count() != 0)
        && !crate::framewarp::needs_inputs()
    {
        return;
    }
    let _zone = xiaohu_tracy::zone!("frame generation: copy the frame's inputs");
    let (Some(depth), Some(vectors)) = (crate::resource::host_resource(d.depth), crate::resource::host_resource(d.vectors)) else {
        return;
    };
    let key = title_list as usize;
    let Some((copies, picked)) = input_copies(depth, vectors, key) else { return };
    // Frame generation may still read the set on the present queue: the
    // host queue that runs `list` waits for it first.
    if picked.wait != 0 && !wait_before(key, list, picked.wait) {
        return;
    }
    const COPY_SOURCE: u32 = 0x800;
    crate::list::uses(list, d.depth, COPY_SOURCE);
    crate::list::uses(list, d.vectors, COPY_SOURCE);
    crate::cardzones::own(list, CARD_INPUTS);
    list.leave_mesh();
    crate::barriers::drop_covered::opaque(list);
    crate::barriers::dirty_stages::mark_all(list);
    // SAFETY: an open host list; the title's two textures in the layouts
    // it hands them to its upscaler in, which shaders read and so a copy
    // may (`crate::barriers`); our two, which every list leaves in their
    // state of rest.
    unsafe {
        list.list.ResourceBarrier(&[
            transition(&copies.depth, INPUT_REST, D3D12_RESOURCE_STATE_COPY_DEST),
            transition(&copies.vectors, INPUT_REST, D3D12_RESOURCE_STATE_COPY_DEST),
        ]);
        list.list.CopyResource(&copies.depth, depth);
        list.list.CopyResource(&copies.vectors, vectors);
        list.list.ResourceBarrier(&[
            transition(&copies.depth, D3D12_RESOURCE_STATE_COPY_DEST, INPUT_REST),
            transition(&copies.vectors, D3D12_RESOURCE_STATE_COPY_DEST, INPUT_REST),
        ]);
    }
    list.hold(Box::new(copies.clone()));
    COPIED.fetch_add(1, Relaxed);
    let inputs = Inputs {
        copies,
        slot: picked.slot,
        render: d.render,
        vectors_size: if d.vectors_at_output { d.upscale } else { d.render },
        vectors_scale: d.vectors_scale,
        jitter: d.jitter,
        reset: d.reset,
        planes: d.planes,
        fov: d.fov,
        depth_inverted: d.depth_inverted,
        vectors_jittered: d.vectors_jittered,
        vectors_at_output: d.vectors_at_output,
        camera: CAMERA_SOURCE.get().and_then(|read| read()),
    };
    let mut pending = held(&PENDING);
    // A list may record another upscaler dispatch before it is submitted.
    pending.retain(|(k, _)| *k != key);
    if pending.len() >= 8 {
        pending.remove(0);
        UNSUBMITTED.fetch_add(1, Relaxed);
    }
    pending.push((key, inputs));
    PENDING_ANY.store(true, Relaxed);
}

/// Remove only the dispatch recorded on this list.
pub(super) fn take_pending<T>(pending: &mut Vec<(usize, T)>, list: usize) -> Option<T> {
    let index = pending.iter().position(|(key, _)| *key == list)?;
    Some(pending.remove(index).1)
}

/// The title discards this recording on list reset or destruction. Inputs
/// already moved to SUBMITTED still belong to the upcoming present.
pub(crate) fn discard_recording(list: This) {
    let key = list as usize;
    if PENDING_ANY.load(Relaxed) {
        let mut pending = held(&PENDING);
        let _ = take_pending(&mut pending, key);
        PENDING_ANY.store(!pending.is_empty(), Relaxed);
    }
    // Its copies are never written: neither its set nor the waits of its
    // host lists not submitted stay (those of a submission do, until they
    // are sent: [`CopyWaits::hand_over`]).
    if COPY_OWNED.load(Relaxed) {
        let mut pool = held(&COPIES);
        pool.let_go(key);
        COPY_OWNED.store(pool.owned(), Relaxed);
    }
    if COPY_WAITS_ANY.load(Relaxed) {
        let mut waits = held(&COPY_WAITS);
        waits.discard(key);
        COPY_WAITS_ANY.store(!waits.0.is_empty(), Relaxed);
    }
}

/// The title submits `lists`, in this order, on the thread that presents:
/// on the card's queue now, or held by their queue until its waits are met
/// or that queue presents.
pub(crate) fn submitted(lists: &[This]) {
    if PENDING_ANY.load(Relaxed) {
        let mut pending = held(&PENDING);
        for &list in lists {
            if let Some(mut inputs) = take_pending(&mut pending, list as usize) {
                let mut submitted = held(&SUBMITTED);
                // A dispatch no present took: its reset still counts.
                inputs.reset |= submitted.as_ref().is_some_and(|earlier| earlier.reset);
                *submitted = Some(inputs);
            }
        }
        PENDING_ANY.store(!pending.is_empty(), Relaxed);
    }
    // Their sets are held through SUBMITTED now, or by no one (a dispatch
    // whose inputs were dropped unsubmitted). After PENDING is let go: the
    // lock order puts COPIES first.
    if COPY_OWNED.load(Relaxed) {
        let mut pool = held(&COPIES);
        for &list in lists {
            pool.let_go(list as usize);
        }
        COPY_OWNED.store(pool.owned(), Relaxed);
    }
    // Their host lists' waits stay until those are sent, also where they
    // are held behind a wait and the title resets its list first.
    if COPY_WAITS_ANY.load(Relaxed) {
        let mut waits = held(&COPY_WAITS);
        for &list in lists {
            waits.hand_over(list as usize);
        }
    }
}

#[cfg(test)]
#[test]
fn a_discarded_recording_has_no_inputs_when_its_list_is_reused() {
    let mut pending = vec![(1, "discarded recording"), (2, "another list")];
    assert_eq!(take_pending(&mut pending, 1), Some("discarded recording"));
    assert_eq!(take_pending(&mut pending, 1), None);
    assert_eq!(take_pending(&mut pending, 2), Some("another list"));
}

#[cfg(test)]
mod copy_pool_tests {
    use super::{COPY_SETS_MOST, COPY_WAITS_MOST, CopyPool, CopyWaits, Picked, take_submitted_for_present};

    type Pool = CopyPool<&'static str>;

    const LIST_A: usize = 0xa0;
    const LIST_B: usize = 0xb0;
    const LIST_C: usize = 0xc0;

    /// A pick by `key` with the present queue's fence at `completed`, copies
    /// made where the set has none.
    fn pick(pool: &mut Pool, key: usize, submitted: Option<usize>, completed: u64) -> Option<Picked> {
        let picked = pool.pick(key, COPY_SETS_MOST, submitted, |value| value <= completed)?;
        if pool.slots[picked.slot].copies.is_none() {
            let _ = pool.install(picked.slot, "copies");
        }
        Some(picked)
    }

    /// One frame: `key` dispatches, is submitted, its inputs are presented
    /// and frame generation is done with them at `release`. Its set.
    fn frame(pool: &mut Pool, key: usize, completed: u64, release: u64) -> usize {
        let slot = pick(pool, key, None, completed).expect("a free set").slot;
        pool.let_go(key);
        pool.give_to_present(slot);
        pool.presented(release);
        slot
    }

    #[test]
    fn one_set_is_always_the_first_with_nothing_waited_for() {
        let mut pool = Pool::new();
        let _ = pool.install(0, "copies");
        pool.give_to_present(0);
        pool.presented(10);
        pool.give_to_present(0);
        for key in [LIST_A, LIST_B] {
            assert_eq!(pool.pick(key, 1, Some(0), |_| false), Some(Picked { slot: 0, wait: 0 }));
        }
        assert!(!pool.owned(), "one set is held by no one");
        // Positive control: with more sets, that set is out.
        let picked = pool.pick(LIST_C, COPY_SETS_MOST, Some(0), |_| false).expect("a free set");
        assert_ne!(picked.slot, 0);
    }

    #[test]
    fn frames_take_two_sets_in_turn_and_never_make_a_third() {
        let mut pool = Pool::new();
        let mut slots = Vec::new();
        for n in 1..=6 {
            // Frame generation is done with every frame before the next one.
            slots.push(frame(&mut pool, LIST_A, n, n));
        }
        assert_eq!(slots, [0, 1, 0, 1, 0, 1]);
        assert!(pool.slots[2].copies.is_none(), "no third set made");
        // Frame generation still reading: the next frame takes the other
        // set, made before, and its queue waits for that set's release.
        let mut pool = Pool::new();
        assert_eq!(frame(&mut pool, LIST_A, 0, 10), 0);
        assert_eq!(frame(&mut pool, LIST_A, 0, 11), 1);
        assert_eq!(pick(&mut pool, LIST_A, None, 0), Some(Picked { slot: 0, wait: 10 }));
        assert!(pool.slots[2].copies.is_none(), "a wait, not a third set");
        // Reached by then: no wait.
        let mut pool = Pool::new();
        frame(&mut pool, LIST_A, 0, 10);
        frame(&mut pool, LIST_A, 0, 11);
        assert_eq!(pick(&mut pool, LIST_A, None, 10), Some(Picked { slot: 0, wait: 0 }));
    }

    /// Turning to the other set at every dispatch let a second dispatch
    /// before the present, or one recorded again after a discard, write the
    /// set frame generation was reading.
    #[test]
    fn dispatches_before_the_present_keep_one_set() {
        let mut pool = Pool::new();
        frame(&mut pool, LIST_A, 0, 10);
        frame(&mut pool, LIST_A, 0, 11);
        assert_eq!(pool.last_tagged, Some(1));
        let first = pick(&mut pool, LIST_A, None, 0).expect("a free set").slot;
        assert_ne!(first, 1, "not the set the last present gave frame generation");
        for _ in 0..3 {
            assert_eq!(pick(&mut pool, LIST_A, None, 0).map(|p| p.slot), Some(first), "the same list keeps its set");
        }
        // Another list recording meanwhile writes neither.
        let other = pick(&mut pool, LIST_B, None, 0).expect("a free set").slot;
        assert!(other != first && other != 1, "{other}");
        // A's dispatch submitted: its set is SUBMITTED's now. A list
        // recording before the present takes neither that one nor B's: the
        // last present's set is left, and its queue waits for it.
        pool.let_go(LIST_A);
        assert_eq!(pick(&mut pool, LIST_C, Some(first), 0), Some(Picked { slot: 1, wait: 11 }));
    }

    #[test]
    fn a_discarded_recording_never_moves_onto_the_set_being_read() {
        let mut pool = Pool::new();
        frame(&mut pool, LIST_A, 0, 10);
        frame(&mut pool, LIST_A, 0, 11);
        let tagged = pool.last_tagged.expect("a present made");
        for _ in 0..4 {
            let slot = pick(&mut pool, LIST_A, None, 0).expect("a free set").slot;
            assert_ne!(slot, tagged);
            // The title resets the list without submitting it.
            pool.let_go(LIST_A);
            assert!(!pool.owned());
        }
    }

    #[test]
    fn a_frame_recorded_while_two_others_are_in_flight_takes_a_third_set() {
        let mut pool = Pool::new();
        frame(&mut pool, LIST_A, 0, 10);
        frame(&mut pool, LIST_A, 0, 11);
        // Frame N is being presented from set 0, frame N+1 submitted in set 1.
        pool.give_to_present(0);
        let submitted = Some(1);
        let picked = pick(&mut pool, LIST_C, submitted, 0).expect("a third set");
        assert_eq!(picked, Picked { slot: 2, wait: 0 }, "a new set, nothing to wait for");
        // Nothing else is free: no fourth dispatch writes 0, 1 or 2.
        assert_eq!(pick(&mut pool, LIST_B, submitted, u64::MAX - 1), None);
        // Positive control: once the present is made, its set waits for its
        // release and is the one left.
        pool.presented(12);
        assert_eq!(pick(&mut pool, LIST_B, submitted, 0), Some(Picked { slot: 0, wait: 12 }));
    }

    #[test]
    fn replaced_and_forgotten_copies_carry_their_release() {
        let mut pool = Pool::new();
        frame(&mut pool, LIST_A, 0, 10);
        assert_eq!(pool.install(0, "bigger copies"), Some(("copies", 10)));
        assert_eq!(pool.slots[0].release, 0, "nothing reads the new ones yet");
        frame(&mut pool, LIST_B, 0, 11);
        let mut forgotten = pool.forget();
        forgotten.sort_by_key(|(copies, _)| *copies);
        assert_eq!(forgotten, vec![("bigger copies", 0), ("copies", 11)]);
        assert_eq!((pool.presenting, pool.last_tagged), (None, None));
        assert!(pool.slots.iter().all(|slot| slot.copies.is_none() && slot.release == 0 && slot.owner.is_none()));
    }

    const HOST_A: usize = 0x1a0;
    const HOST_B: usize = 0x1b0;

    /// A list after a memory value wait is held and runs after the title may
    /// have reset or dropped its list: the wait of its host list stays.
    #[test]
    fn a_submitted_lists_wait_outlives_the_titles_reset() {
        let mut waits = CopyWaits::new();
        assert!(waits.register(HOST_A, LIST_A, 5));
        // A decoy of another title list, not submitted, which the title
        // resets too.
        assert!(waits.register(HOST_B, LIST_B, 9));
        waits.hand_over(LIST_A);
        waits.discard(LIST_A);
        waits.discard(LIST_B);
        assert_eq!(waits.take_max(|host| host == HOST_B), 0, "a discarded recording's wait went");
        assert_eq!(waits.take_max(|host| host == HOST_A), 5, "the held part still waits");
        assert!(waits.0.is_empty(), "taken once sent");
    }

    #[test]
    fn a_recording_discarded_before_its_submission_waits_for_nothing() {
        let mut waits = CopyWaits::new();
        assert!(waits.register(HOST_A, LIST_A, 5));
        assert!(waits.register(HOST_B, LIST_B, 9));
        waits.discard(LIST_A);
        assert_eq!(waits.take_max(|host| host == HOST_A), 0);
        // Positive control: the other title list's wait is untouched.
        assert_eq!(waits.take_max(|host| host == HOST_B), 9);
    }

    #[test]
    fn waits_of_one_submission_combine_to_the_latest() {
        let mut waits = CopyWaits::new();
        assert!(waits.register(HOST_A, LIST_A, 5));
        // Recorded again into the same host list: one wait, the later value,
        // whichever order they come in.
        assert!(waits.register(HOST_A, LIST_A, 7));
        assert!(waits.register(HOST_A, LIST_A, 6));
        assert_eq!(waits.0.len(), 1);
        assert!(waits.register(HOST_B, LIST_B, 4));
        // A list not in this submission keeps its wait.
        assert!(waits.register(0x1c0, LIST_C, 12));
        assert_eq!(waits.take_max(|host| host == HOST_A || host == HOST_B), 7);
        assert_eq!(waits.take_max(|host| host == HOST_A || host == HOST_B), 0, "taken once");
        assert_eq!(waits.take_max(|_| true), 12);
    }

    #[test]
    fn waits_past_the_most_are_refused_not_dropped() {
        let mut waits = CopyWaits::new();
        for host in 0..COPY_WAITS_MOST {
            assert!(waits.register(host, LIST_A, host as u64 + 1));
        }
        assert!(!waits.register(COPY_WAITS_MOST, LIST_A, 1000), "refused when full");
        // Positive control: a wait already noted still takes a later value.
        assert!(waits.register(0, LIST_A, 2000));
        assert_eq!(waits.take_max(|_| true), 2000);
    }

    /// Taking `SUBMITTED` for Streamline must mark `presenting` under the same
    /// lock pair so a concurrent recorder cannot pick the slot with its old
    /// reached release while validation runs, and a rejection frees it without
    /// altering `last_tagged` or its release.
    #[test]
    fn submitted_to_presenting_handoff_never_exposes_slot_to_a_concurrent_pick() {
        let mut pool = Pool::new();
        assert_eq!(frame(&mut pool, LIST_A, 1, 1), 0);
        assert_eq!(frame(&mut pool, LIST_A, 2, 2), 1);
        assert_eq!(pool.last_tagged, Some(1));

        let next = pick(&mut pool, LIST_A, None, 2).expect("reuses reached slot 0");
        assert_eq!(next, Picked { slot: 0, wait: 0 });
        let mut submitted = Some(next.slot);
        pool.let_go(LIST_A);

        let handed = take_submitted_for_present(&mut pool, &mut submitted, true, |&slot| slot);
        assert_eq!(handed, Some(0));
        assert_eq!(submitted, None);
        assert_eq!(pool.presenting, Some(0));

        // Concurrent recorder during validation: slot 0 is still protected.
        let concurrent = pick(&mut pool, LIST_B, submitted, 2).expect("another free slot");
        assert_ne!(concurrent.slot, 0, "presenting slot must not be handed out mid-validation");
        pool.let_go(LIST_B);

        // Rejection releases `presenting` without clobbering `last_tagged` or `release`.
        pool.cancel_present();
        assert_eq!(pool.presenting, None);
        assert_eq!(pool.last_tagged, Some(1));
        assert_eq!(pool.slots[0].release, 1);
        assert_eq!(pick(&mut pool, LIST_C, None, 2), Some(Picked { slot: 0, wait: 0 }));
        pool.let_go(LIST_C);

        // Disabled path consumes `SUBMITTED` without reserving `presenting`.
        let mut disabled = Some(1usize);
        assert_eq!(take_submitted_for_present(&mut pool, &mut disabled, false, |&slot| slot), None);
        assert_eq!(disabled, None);
        assert_eq!(pool.presenting, None);
    }
}

type M4 = [[f64; 4]; 4];

fn mul(a: &M4, b: &M4) -> M4 {
    let mut out = [[0.0; 4]; 4];
    for (i, row) in out.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = (0..4).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    out
}

fn single(m: &M4) -> [[f32; 4]; 4] {
    m.map(|row| row.map(|v| v as f32))
}

fn finite_or_identity(m: [[f32; 4]; 4]) -> [[f32; 4]; 4] {
    if m.iter().flatten().all(|v| v.is_finite()) {
        m
    } else {
        IDENTITY_F32
    }
}

/// A camera as the feature wants it. Vectors are rows and a matrix stands
/// to their right, as in the title: translation in the fourth row.
#[derive(Clone, Copy)]
struct View {
    /// Camera space to the world, and back.
    to_world: M4,
    from_world: M4,
    /// Camera space to clip space without jitter, and back.
    to_clip: M4,
    from_clip: M4,
    near: f32,
    far: f32,
    /// Radians.
    fov: f32,
    aspect: f32,
}

impl View {
    /// From the title's camera, if it is one: finite, its axes of length
    /// one and at right angles, and its projection the one the dispatch
    /// names.
    fn of(camera: &Camera, inputs: &Inputs) -> Option<View> {
        View::of_dispatch(camera, inputs.planes, inputs.fov, inputs.depth_inverted)
    }

    /// [`View::of`], from what it reads of the dispatch: its two planes, its
    /// field of view in radians and whether its depth is inverted.
    fn of_dispatch(camera: &Camera, planes: [f32; 2], dispatch_fov: f32, depth_inverted: bool) -> Option<View> {
        let m = camera.matrix;
        let axis = |i: usize| [f64::from(m[i][0]), f64::from(m[i][1]), f64::from(m[i][2])];
        let (right, up, back, at) = (axis(0), axis(1), axis(2), axis(3));
        let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let all = [right, up, back, at];
        if !all.iter().flatten().all(|v| v.is_finite()) {
            return None;
        }
        let unit = |a: [f64; 3]| (dot(a, a) - 1.0).abs() < 0.02;
        let square = |a: [f64; 3], b: [f64; 3]| dot(a, b).abs() < 0.02;
        if !(unit(right) && unit(up) && unit(back) && square(right, up) && square(up, back) && square(back, right)) {
            return None;
        }
        // Whichever way round the record has them (the title swaps the
        // dispatch's two when its depth is inverted).
        let (near, far) = (f64::from(camera.near.min(camera.far)), f64::from(camera.near.max(camera.far)));
        let fov = f64::from(camera.fov_degrees).to_radians();
        let aspect = f64::from(camera.aspect);
        if !(near > 0.0 && far > near && far.is_finite() && fov > 0.01 && fov < 3.1 && aspect > 0.1 && aspect < 10.0) {
            return None;
        }
        // The dispatch's planes and field of view come from this record.
        let (least, most) = (f64::from(planes[0].min(planes[1])), f64::from(planes[0].max(planes[1])));
        let close = |a: f64, b: f64| (a - b).abs() <= 1e-3 * a.abs().max(b.abs());
        if !(close(near, least) && close(far, most) && close(fov, f64::from(dispatch_fov))) {
            return None;
        }
        let to_world = [
            [right[0], right[1], right[2], 0.0],
            [up[0], up[1], up[2], 0.0],
            [back[0], back[1], back[2], 0.0],
            [at[0], at[1], at[2], 1.0],
        ];
        // The inverse of a rotation and a translation.
        let from_world = [
            [right[0], up[0], back[0], 0.0],
            [right[1], up[1], back[1], 0.0],
            [right[2], up[2], back[2], 0.0],
            [-dot(at, right), -dot(at, up), -dot(at, back), 1.0],
        ];
        // The camera looks down its negative third axis; depth runs from 0
        // at the near plane to 1 at the far one, or the other way round.
        let (sx, sy) = (1.0 / ((fov / 2.0).tan() * aspect), 1.0 / (fov / 2.0).tan());
        let (a, b) = if depth_inverted {
            (near / (far - near), near * far / (far - near))
        } else {
            (far / (near - far), near * far / (near - far))
        };
        let to_clip = [[sx, 0.0, 0.0, 0.0], [0.0, sy, 0.0, 0.0], [0.0, 0.0, a, -1.0], [0.0, 0.0, b, 0.0]];
        let from_clip = [[1.0 / sx, 0.0, 0.0, 0.0], [0.0, 1.0 / sy, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0 / b], [0.0, 0.0, -1.0, a / b]];
        Some(View { to_world, from_world, to_clip, from_clip, near: near as f32, far: far as f32, fov: fov as f32, aspect: aspect as f32 })
    }

    /// This camera's clip space to `other`'s.
    fn clip_to_clip_of(&self, other: &View) -> M4 {
        mul(&mul(&mul(&self.from_clip, &self.to_world), &other.from_world), &other.to_clip)
    }

    /// The camera in the world: its right, up and forward axes and its
    /// position.
    fn axes(&self) -> [[f32; 3]; 4] {
        let row = |i: usize, sign: f64| [0, 1, 2].map(|j| (self.to_world[i][j] * sign) as f32);
        [row(0, 1.0), row(1, 1.0), row(2, -1.0), row(3, 1.0)]
    }
}

/// Row-vector camera matrices and projection scales derived from the title's
/// live [`Camera`] for shadows-only DLSS Ray Reconstruction guide conversion
/// and NGX evaluation.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CameraMatrices {
    /// World-to-view matrix (row-vector convention, translation in row 3).
    pub(crate) world_to_view: [[f32; 4]; 4],
    /// Unjittered view-to-clip perspective projection matrix (row-vector convention).
    pub(crate) view_to_clip: [[f32; 4]; 4],
    /// Camera world-space basis rows: `[right, up, back]`.
    pub(crate) basis: [[f32; 3]; 3],
    /// Perspective projection scales `[sx, sy]` (`view_to_clip[0][0]`, `[1][1]`).
    pub(crate) proj_scale: [f32; 2],
}

/// Converts a validated title [`Camera`] and upscaler dispatch projection into
/// [`CameraMatrices`].
pub(crate) fn camera_matrices_of(
    camera: &Camera,
    planes: [f32; 2],
    dispatch_fov: f32,
    depth_inverted: bool,
) -> Option<CameraMatrices> {
    let view = View::of_dispatch(camera, planes, dispatch_fov, depth_inverted)?;
    let world_to_view = single(&view.from_world);
    let view_to_clip = single(&view.to_clip);
    if !world_to_view.iter().flatten().all(|v| v.is_finite())
        || !view_to_clip.iter().flatten().all(|v| v.is_finite())
    {
        return None;
    }
    let basis = [0, 1, 2].map(|r| [0, 1, 2].map(|c| view.to_world[r][c] as f32));
    Some(CameraMatrices {
        world_to_view,
        view_to_clip,
        basis,
        proj_scale: [view_to_clip[0][0], view_to_clip[1][1]],
    })
}

/// Reads the title's live camera on the upscaler dispatch thread and returns
/// its validated [`CameraMatrices`].
pub(crate) fn current_camera_view(
    planes: [f32; 2],
    dispatch_fov: f32,
    depth_inverted: bool,
) -> Option<CameraMatrices> {
    let camera = CAMERA_SOURCE.get().and_then(|read| read())?;
    camera_matrices_of(&camera, planes, dispatch_fov, depth_inverted)
}

/// A list of ours and its allocator, our fence's value behind its last
/// run, and that run's marks for the card's time.
struct OwnList {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    sent: u64,
    zones: crate::cardzones::OwnerLanded,
}

/// What the card's time goes under (`crate::cardzones`) in the list that
/// generates, before the generation; and in a list that shows a picture.
const CARD_KEPT: &str = "layer: frame generation's copies of the title's picture";
const CARD_SHOWN: &str = "layer: frame generation's pictures into the window";

/// Of lists whose last runs our fence was signalled `sent` behind (0: never
/// run), the places of those that have run by the fence's value `finished`,
/// in the order they ran.
fn ran_in_order(sent: impl Iterator<Item = u64>, finished: u64) -> Vec<usize> {
    let mut ran: Vec<(u64, usize)> = sent
        .enumerate()
        .filter(|&(_, sent)| sent != 0 && sent <= finished)
        .map(|(place, sent)| (sent, place))
        .collect();
    ran.sort_unstable();
    ran.into_iter().map(|(_, place)| place).collect()
}

/// The pictures of ours a frame goes through: the title's own, kept until
/// it is shown, and the generated ones; and our copies of the planes the
/// title lays over its picture, each with the format it is read in.
struct Pictures {
    title_frame: AtomicU64,
    kept: ID3D12Resource,
    generated: Vec<ID3D12Resource>,
    over: Vec<(ID3D12Resource, DXGI_FORMAT)>,
    made_for: (u32, u32, i32),
    /// Width, height and format of each of the title's planes over it.
    over_for: Vec<(u64, u32, i32)>,
    /// Depth + camera batch for opt-in Frame Warp (`crate::framewarp`), populated
    /// only when Frame Warp is asked for.
    warp: Mutex<Option<crate::framewarp::FgWarpBatch>>,
    /// Pending asynchronous screenshot/frame capture recorded when `Shown::Kept`
    /// is shown, so frame generation does not step aside or reset history.
    capture: Mutex<Option<crate::capture::PendingFgCapture>>,
}

/// What a generator's feature is made for: one is made again when any of
/// it changes.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Made {
    generator: Generator,
    /// The pictures' width, height and format.
    picture: (u32, u32, i32),
    render: [u32; 2],
    /// FSR's creation flags ([`crate::fsrfg::flags`]); 0 for DLSS.
    flags: u32,
}

#[cfg(test)]
#[test]
fn mvfg_context_matches_the_motion_grid_for_both_vector_resolutions() {
    let render = [1280, 720];
    let display = [1920, 1080];
    assert_eq!(Generator::Mvfg.input_size(render, render), render);
    assert_eq!(Generator::Mvfg.input_size(render, display), display);
    for generator in [Generator::Dlss, Generator::Fsr] {
        assert_eq!(generator.input_size(render, display), render);
    }
    let copies = [(1280, 720, 0), (1920, 1080, 0)];
    assert!(input_sizes_fit(render, display, copies));
    assert!(!input_sizes_fit(display, display, copies));
    assert!(!input_sizes_fit(render, [1920, 1081], copies));
    assert!(!input_sizes_fit(render, [0, 1080], copies));
}

/// A generator's feature: NGX's, or AMD's context.
struct Feature {
    of: Of,
    made_for: Made,
}

enum Of {
    Ngx(NgxFeature),
    Fsr(crate::fsrfg::Context),
    Mvfg(crate::mvfg::Context),
}

/// NGX's feature and the map it is evaluated with.
struct NgxFeature {
    handle: usize,
    params: usize,
}

impl Drop for NgxFeature {
    fn drop(&mut self) {
        let Some(ngx) = crate::dlss::ngx() else { return };
        let _held = crate::dlss::lock();
        // SAFETY: a handle and a map from the core; every list of ours that
        // evaluated the feature has run ([`Presenting::retire`], or waited
        // for when frame generation goes off: [`switch`]).
        unsafe {
            let result = (ngx.release)(self.handle as *mut c_void);
            if !succeeded(result) {
                tracing::warn!(result = %result_text(result), "DLSS frame generation: the feature could not be released");
            }
            (ngx.destroy)(self.params as *mut Params);
        }
    }
}

/// One of our pictures to show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shown {
    Generated(usize),
    Kept,
}

#[derive(Clone, Copy)]
enum PresentFrom {
    Title,
    Midframe,
    Pacer,
}

/// GPU fence completion anchor for the current frame's queued pictures: once
/// `fence_value` (signalled behind `Shown::Generated(0)`) completes on the GPU,
/// the remaining queued deadlines shift forward by up to
/// [`anchor_wait_cap`]`(interval, each)` so alternating short/long frame times
/// caused by GPU eval latency smooth out without pushing `Shown::Kept` into
/// the next title frame across 2x..=6x.
#[derive(Clone, Copy)]
struct PaceAnchor {
    fence_value: u64,
    batch_id: u64,
    /// The title's present: the times of the pictures that wait count from here.
    base: Instant,
    /// When the picture went onto the card's queue, a preparation after `base`.
    /// How deep the queue is counts from here so slow CPU preparation in front
    /// of an idle card does not read as a deep GPU queue.
    sent: Instant,
    interval: Duration,
    each: u32,
}

/// How long the card took to make the anchor's picture, of the `took` since
/// `anchor.base`: what is left after the time it was prepared in.
fn queue_time(took: Duration, anchor: &PaceAnchor) -> Duration {
    took.saturating_sub(anchor.sent.saturating_duration_since(anchor.base))
}

/// After each back-buffer copy, wait for its graphics fence and then one
/// display slot. Observing completion late only moves the next deadline later.
#[derive(Clone, Copy)]
enum CopySpacing {
    Pending { value: u64, slot: Duration, armed: bool },
    Until(Instant),
}

impl CopySpacing {
    fn deadline(self, scheduled: Instant) -> Instant {
        match self {
            Self::Until(at) => scheduled.max(at),
            Self::Pending { .. } => unreachable!("pending copy checked before timer selection"),
        }
    }

    fn pending(value: u64, interval: Duration, each: u32, armed: bool) -> Self {
        Self::Pending { value, slot: interval / (each + 1), armed }
    }

    fn observe(self, completed: u64, now: Instant) -> Option<Self> {
        match self {
            Self::Pending { .. } if completed == u64::MAX => None, // device removed
            Self::Pending { value, slot, .. } if completed >= value => Some(Self::Until(now + slot)),
            Self::Until(at) if now >= at => None,
            other => Some(other),
        }
    }
}

/// One picture queued for [`pacer`] to copy into the swap chain and present.
struct QueuedPicture {
    at: Instant,
    shown: Shown,
    pictures: Arc<Pictures>,
    batch_id: u64,
    batch_base: Instant,
    interval: Duration,
    each: u32,
    /// True only when `XIAOHU_FSR_KEPT_TIMER=1` scheduled this FSR `Shown::Kept` picture.
    fsr_kept: bool,
}

const DEFAULT_FSR_KEPT_SPIN_US: u64 = 750;
const MAX_FSR_KEPT_SPIN_US: u64 = 3000;

fn parse_fsr_kept_spin_us(raw: Option<&str>) -> u64 {
    raw.and_then(|v| v.trim().parse::<u64>().ok())
        .map_or(DEFAULT_FSR_KEPT_SPIN_US, |us| us.min(MAX_FSR_KEPT_SPIN_US))
}

fn fsr_kept_spin_margin() -> Duration {
    static MARGIN: OnceLock<Duration> = OnceLock::new();
    *MARGIN.get_or_init(|| {
        let raw = env_var("VICTORY_FSR_KEPT_SPIN_US", "XIAOHU_FSR_KEPT_SPIN_US");
        let us = parse_fsr_kept_spin_us(raw.as_deref());
        if raw.is_some() {
            tracing::info!(
                spin_us = us,
                "FSR kept-frame pacer: spin tail configured (XIAOHU_FSR_KEPT_SPIN_US)"
            );
        }
        Duration::from_micros(us)
    })
}

/// Computes a bounded phase-locked deadline for FSR's kept picture relative to
/// the previous scheduled kept deadline, recovering lag gradually (`1/8` step)
/// while guaranteeing at least `3/4` step after entry and capping carried debt
/// at `1/2` step. Returns `(deadline, lag_recovered)`.
fn fsr_cadence_due(previous: Option<Instant>, entered: Instant, step: Duration) -> (Instant, bool) {
    let ideal = entered + step;
    let Some(previous) = previous else {
        return (ideal, false);
    };
    let next = previous + step;
    let lagging = next.saturating_duration_since(entered) > step / 2;
    let paced = next + if lagging { step * 7 / 8 } else { step };
    let floor = step * 3 / 4;
    (paced.clamp(entered + floor, ideal + step / 2), lagging)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FsrWaitOutcome {
    TimedOut,
    Interrupted,
    Failed,
}

/// Self-contained interruptible Windows high-resolution waitable timer for FSR
/// kept-frame pacing (`XIAOHU_FSR_KEPT_TIMER=1`). Uses unnamed auto-reset
/// kernel objects so a wake signalled between lock release and wait entry is
/// never lost, and guards waits with a bounded timeout so a stalled kernel
/// timer degrades cleanly to the condition-variable path.
struct FsrKeptTimer {
    timer: std::os::windows::io::OwnedHandle,
    wake: std::os::windows::io::OwnedHandle,
}

impl FsrKeptTimer {
    fn new() -> Option<Self> {
        use std::os::windows::io::FromRawHandle;
        use windows_sys::Win32::System::Threading::{
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateEventW, CreateWaitableTimerExW,
            SYNCHRONIZATION_SYNCHRONIZE, TIMER_MODIFY_STATE,
        };
        // SAFETY: fresh unnamed auto-reset kernel handles, each owned once.
        unsafe {
            let raw_timer = CreateWaitableTimerExW(
                std::ptr::null(),
                std::ptr::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_MODIFY_STATE | SYNCHRONIZATION_SYNCHRONIZE,
            );
            if raw_timer.is_null() {
                return None;
            }
            let timer = std::os::windows::io::OwnedHandle::from_raw_handle(raw_timer);
            let raw_wake = CreateEventW(std::ptr::null(), 0, 0, std::ptr::null());
            if raw_wake.is_null() {
                return None;
            }
            let wake = std::os::windows::io::OwnedHandle::from_raw_handle(raw_wake);
            Some(Self { timer, wake })
        }
    }

    fn wake(&self) {
        use std::os::windows::io::AsRawHandle;
        // SAFETY: owned auto-reset event handle stays live for the call.
        unsafe {
            windows_sys::Win32::System::Threading::SetEvent(self.wake.as_raw_handle());
        }
    }

    fn reset_wake(&self) {
        use std::os::windows::io::AsRawHandle;
        // SAFETY: owned auto-reset event handle stays live for the call.
        unsafe {
            windows_sys::Win32::System::Threading::ResetEvent(self.wake.as_raw_handle());
        }
    }

    fn wait_until(&self, deadline: Instant) -> FsrWaitOutcome {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
        use windows_sys::Win32::System::Threading::{SetWaitableTimer, WaitForMultipleObjects};
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return FsrWaitOutcome::TimedOut;
        }
        let ticks = -(left.as_nanos().div_ceil(100).min(i64::MAX as u128) as i64);
        let timeout_ms = (left.as_millis().min(u128::from(u32::MAX - 50)) as u32) + 50;
        let handles = [self.timer.as_raw_handle(), self.wake.as_raw_handle()];
        // SAFETY: both owned handles outlive this synchronous wait and only
        // the pacer thread arms the timer.
        unsafe {
            if SetWaitableTimer(handles[0], &ticks, 0, None, std::ptr::null(), 0) == 0 {
                return FsrWaitOutcome::Failed;
            }
            let res = WaitForMultipleObjects(2, handles.as_ptr(), 0, timeout_ms);
            if res == WAIT_OBJECT_0 {
                FsrWaitOutcome::TimedOut
            } else if res == WAIT_OBJECT_0 + 1 {
                FsrWaitOutcome::Interrupted
            } else {
                FsrWaitOutcome::Failed
            }
        }
    }
}

static FSR_KEPT_TIMER: OnceLock<Option<FsrKeptTimer>> = OnceLock::new();
static FSR_TIMER_SCHEDULED: AtomicU64 = AtomicU64::new(0);
static FSR_TIMER_LAG_ADJUSTED: AtomicU64 = AtomicU64::new(0);
static FSR_TIMER_WAITS: AtomicU64 = AtomicU64::new(0);
static FSR_TIMER_INTERRUPTS: AtomicU64 = AtomicU64::new(0);
static FSR_TIMER_FALLBACKS: AtomicU64 = AtomicU64::new(0);
static FSR_TIMER_LATE_US_SUM: AtomicU64 = AtomicU64::new(0);
static FSR_TIMER_LATE_US_MAX: AtomicU64 = AtomicU64::new(0);

/// Emits one periodic `INFO` summary line when `XIAOHU_FSR_KEPT_TIMER` is
/// active. Silent when the switch is off.
pub(crate) fn fsr_kept_timer_status_line() {
    if !crate::perf_flags::fsr_kept_timer() {
        return;
    }
    let scheduled = FSR_TIMER_SCHEDULED.load(Relaxed);
    let lag_adjusted = FSR_TIMER_LAG_ADJUSTED.load(Relaxed);
    let waits = FSR_TIMER_WAITS.load(Relaxed);
    let interrupts = FSR_TIMER_INTERRUPTS.load(Relaxed);
    let fallbacks = FSR_TIMER_FALLBACKS.load(Relaxed);
    let late_sum = FSR_TIMER_LATE_US_SUM.load(Relaxed);
    let late_max = FSR_TIMER_LATE_US_MAX.load(Relaxed);
    let avg_late_us = if waits > 0 { late_sum / waits } else { 0 };
    tracing::info!(
        scheduled,
        lag_adjusted,
        waits,
        interrupts,
        fallbacks,
        avg_late_us,
        max_late_us = late_max,
        "FSR kept-frame timer summary (XIAOHU_FSR_KEPT_TIMER)"
    );
}

/// Maximum fence-wait / schedule-shift budget for `pacer()`'s anchor.
///
/// `present()` queues `Shown::Kept` at `interval * each / (each + 1)` after the
/// title's present. With `even_pace` on, the fence probe window is half a
/// sub-frame slot (`slot / 2`, i.e. `interval / 4` at 2x): if `Shown::Generated(0)`
/// finishes on the GPU inside that window, the remaining deadlines shift by the
/// actual completion latency; if the GPU is saturated and the fence does not
/// finish within `slot / 2`, [`smart_anchor_shift`] returns zero so `Shown::Kept`
/// stays mid-frame instead of saturating at `interval - 1 ms`.
fn anchor_wait_cap_with(interval: Duration, each: u32, even_pace: bool) -> Duration {
    let slot = interval / (each.max(1) + 1);
    if even_pace {
        slot / 2
    } else {
        let margin = Duration::from_millis(1).min(slot / 4);
        slot.saturating_sub(margin)
    }
}

/// Computes the bounded pacing shift from CPU queue time (`base`) to GPU fence
/// completion (`made_at`), capped at [`anchor_wait_cap_with`].
fn anchor_shift_with(base: Instant, made_at: Instant, interval: Duration, each: u32, even_pace: bool) -> Duration {
    made_at
        .saturating_duration_since(base)
        .min(anchor_wait_cap_with(interval, each, even_pace))
}

/// Computes the deadline shift to apply after the anchor fence probe finishes.
///
/// In legacy mode (`even_pace == false`), always applies the capped elapsed time
/// even when the fence timed out. In even-pace mode (`even_pace == true`), only
/// shifts when `Gen(0)` actually completed within `slot / 2` (light/CPU-bound
/// GPU); when the GPU queue is saturated (`!fence_done` or `elapsed >= cap`),
/// returns zero so `Shown::Kept` lands halfway through the next frame's GPU work
/// instead of piling up behind the entire next frame.
fn smart_anchor_shift(
    fence_done: bool,
    base: Instant,
    now: Instant,
    interval: Duration,
    each: u32,
    even_pace: bool,
) -> Duration {
    if !even_pace {
        return anchor_shift_with(base, now, interval, each, false);
    }
    if !fence_done {
        return Duration::ZERO;
    }
    let elapsed = now.saturating_duration_since(base);
    let cap = anchor_wait_cap_with(interval, each, true);
    if elapsed < cap { elapsed } else { Duration::ZERO }
}

/// Whole-millisecond timeout for the event-driven pacer anchor wait, capped at
/// 250 ms. Returns `None` for sub-millisecond remainders (`< 1 ms`) so we never
/// force a `>= 1 ms` blocking kernel wait that overshoots the anchor deadline.
fn pacer_wait_ms(remaining: Duration) -> Option<u32> {
    let ms = remaining.as_millis();
    if ms == 0 {
        None
    } else {
        Some(ms.min(250) as u32)
    }
}

/// Shifts queued deadlines belonging to `batch_id` forward by `shift`.
fn shift_waiting_batch(waiting: &mut VecDeque<QueuedPicture>, batch_id: u64, shift: Duration) {
    if shift.is_zero() {
        return;
    }
    for item in waiting.iter_mut() {
        if item.batch_id == batch_id {
            item.at += shift;
        }
    }
}

/// Takes the next due picture from `waiting` at `now`. When waking late with
/// multiple due items, skips superseded intermediate `Shown::Generated(_)`
/// frames while NEVER skipping `Shown::Kept` (the title's own real frame).
/// Returns `(chosen, skipped_generated_count)`.
fn take_due_with<T>(
    waiting: &mut VecDeque<T>,
    now: Instant,
    meta: impl Fn(&T) -> (Instant, Shown),
) -> (Option<T>, u64) {
    let mut skipped = 0u64;
    let mut chosen: Option<(T, Shown)> = None;
    while let Some(front) = waiting.front() {
        let (at, shown) = meta(front);
        if at > now {
            break;
        }
        let item = waiting.pop_front().expect("checked front");
        if matches!(chosen, Some((_, Shown::Generated(_)))) {
            skipped += 1;
        }
        chosen = Some((item, shown));
        if shown == Shown::Kept {
            break;
        }
    }
    (chosen.map(|(item, _)| item), skipped)
}

fn take_due(waiting: &mut VecDeque<QueuedPicture>, now: Instant) -> (Option<QueuedPicture>, u64) {
    take_due_with(waiting, now, |q| (q.at, q.shown))
}

/// Hitch-clamped EWMA filter for the title's frame interval: once warmed up,
/// clamps each incoming sample to `[0.5 * est, 1.5 * est]` and blends
/// `0.25 * clamped + 0.75 * est` so isolated hitches and bimodal `[short, long]`
/// alternating steps cannot snap back and forth in a limit cycle.
struct IntervalFilter {
    est_us: u64,
    warmed: bool,
}

impl IntervalFilter {
    const MIN_US: u64 = 4_000;
    const MAX_US: u64 = 160_000;

    fn new() -> Self {
        Self {
            est_us: 33_333,
            warmed: false,
        }
    }

    fn push(&mut self, raw_step: Duration) -> Duration {
        let step_us = (raw_step.as_micros().min(u128::from(u64::MAX)) as u64)
            .clamp(Self::MIN_US, Self::MAX_US);
        if !self.warmed {
            self.est_us = step_us;
            self.warmed = true;
            return Duration::from_micros(self.est_us);
        }
        let lo = (self.est_us / 2).max(Self::MIN_US);
        let hi = self.est_us.saturating_add(self.est_us / 2).min(Self::MAX_US);
        let clamped = step_us.clamp(lo, hi);
        self.est_us = ((clamped + 3 * self.est_us + 2) / 4).clamp(Self::MIN_US, Self::MAX_US);
        Duration::from_micros(self.est_us)
    }
}

#[derive(Clone, Copy)]
struct FrameReset(bool);

impl FrameReset {
    fn ngx_value(self, index: u32) -> u32 {
        u32::from(self.0 && index == 1)
    }
}

fn frame_reset(generator: Generator, history: &mut DlssHistory, now: Instant, anew: bool) -> FrameReset {
    FrameReset(if generator == Generator::Dlss {
        history.needs_reset(now, anew)
    } else {
        *history = DlssHistory::default();
        anew
    })
}

#[derive(Clone, Copy, Default)]
struct DlssHistory {
    previous: Option<Instant>,
    usual: Duration,
    slow: Option<Duration>,
    slow_streak: u8,
}

impl DlssHistory {
    fn needs_reset(&mut self, now: Instant, anew: bool) -> bool {
        const FLOOR: Duration = Duration::from_millis(100);
        const MAX_CADENCE: Duration = Duration::from_millis(500);
        const GAP_INTERVALS: u32 = 3;
        const EMA_WEIGHT: u32 = 8;
        const SLOW_REBASE_STREAK: u8 = 3;

        let previous = self.previous.replace(now);
        let Some(last) = previous.filter(|_| !anew) else {
            self.usual = Duration::ZERO;
            self.slow = None;
            self.slow_streak = 0;
            return true;
        };
        let elapsed = now.saturating_duration_since(last);
        // A stall advances the reference time without raising the threshold,
        // unless repeated consistent slow intervals establish a new cadence.
        let limit = FLOOR.max(self.usual.saturating_mul(GAP_INTERVALS)).min(MAX_CADENCE);
        if elapsed > limit {
            if elapsed <= MAX_CADENCE {
                let consistent = self.slow.is_some_and(|anchor| {
                    elapsed <= anchor.saturating_mul(2) && anchor <= elapsed.saturating_mul(2)
                });
                if consistent {
                    self.slow_streak = self.slow_streak.saturating_add(1);
                    if self.slow_streak >= SLOW_REBASE_STREAK {
                        self.usual = elapsed;
                        self.slow = None;
                        self.slow_streak = 0;
                        return false;
                    }
                } else {
                    self.slow = Some(elapsed);
                    self.slow_streak = 1;
                }
            } else {
                self.slow = None;
                self.slow_streak = 0;
            }
            return true;
        }
        self.slow = None;
        self.slow_streak = 0;
        if !elapsed.is_zero() {
            self.usual = if self.usual.is_zero() {
                elapsed
            } else {
                self.usual.saturating_mul(EMA_WEIGHT - 1).saturating_add(elapsed) / EMA_WEIGHT
            };
        }
        false
    }
}

/// Everything the presenting side has, under one lock: the thread that
/// presents the title's frames and [`pacer`] take turns. `swap_chain.Present()`
/// itself runs outside [`PRESENTING`], serialized only by [`SWAP_PRESENT`].
struct Presenting {
    swap_chain: IDXGISwapChain3,
    /// The size and format of the swap chain's buffers.
    window: ([u32; 2], DXGI_FORMAT),
    fence: ID3D12Fence,
    /// The value last signalled behind a list of ours.
    sent: u64,
    /// Auto-reset Win32 event signalled when `fence` reaches `sent`.
    event: HANDLE,
    /// Once a drain fails, poll that submission on later presents without
    /// registering another event or spending another two seconds on it.
    deferred: Option<(u64, Drained)>,
    lists: Vec<OwnList>,
    /// Reusable per-frame picture buffers (1 slot in legacy mode, up to 2 slots
    /// when `even_pace_enabled()` routes `Present()` through [`pacer`]).
    pictures_pool: Vec<Arc<Pictures>>,
    feature: Option<Arc<Feature>>,
    /// What a feature that could not be made was asked for, and when it failed;
    /// retried after [`REFUSED_RETRY_AFTER`] (permanent hardware/driver refusals
    /// call [`give_up`] directly in `make_feature`).
    refused: Option<(Made, Instant)>,
    /// Things lists of ours name, each until our fence passes its value.
    retiring: Vec<(u64, Box<dyn std::any::Any + Send>)>,
    /// MVFG's descriptor tables still named by lists of ours not yet run.
    mvfg_tables: crate::mvfg::Ledger,
    /// The pictures still to show of the title's frames, with their times.
    waiting: VecDeque<QueuedPicture>,
    /// Monotonic batch id assigned to each frame queued into `waiting`.
    next_batch_id: u64,
    /// Optional GPU fence anchor pending for the current batch in `waiting`.
    anchor: Option<PaceAnchor>,
    copy_spacing: Option<CopySpacing>,
    /// The title's last present, and the median-filtered time between its presents.
    last: Option<Instant>,
    /// Whether the current long-present interval has been logged.
    #[cfg(feature = "diagnostics")]
    long_interval_reported: bool,
    interval: Duration,
    interval_filter: IntervalFilter,
    /// The last frame's camera, if the frame before this one was generated to.
    earlier: Option<View>,
    /// The next evaluation starts anew: the frame before it was not given
    /// to the feature.
    anew: bool,
    dlss_history: DlssHistory,
    /// The time between the title's last two presents.
    step: Duration,
    failures: u32,
    last_success: Option<(Made, u32)>,
    /// True while the opt-in FG VRAM headroom guard is temporarily pausing FG.
    vram_paused: bool,
    /// Consecutive critically-low VRAM samples seen while unpaused.
    vram_low_streak: u32,
    /// Present counter for periodic steady-state VRAM headroom sampling.
    vram_sample_tick: u32,
    /// Closed-loop GPU-work-midpoint pacer for single-queue 2x FG (`XIAOHU_FG_MIDPOINT_PACER`).
    mid: Midframe,
    /// Closed-loop shown-frame pacer for single-queue 2x FG (`XIAOHU_FG_EVEN_SHOW`, default off).
    even_show: EvenShowPacer,
    /// Previous scheduled FSR kept-frame deadline for phase-locked pacing (`XIAOHU_FSR_KEPT_TIMER`).
    fsr_kept_due: Option<Instant>,
}

/// Packed manual 2x midframe tracking state: `(gen: 32b, state: 16b, lists: 16b)`.
/// Sharing a single atomic word binds every submission's state snapshot and list-count
/// increment to the same frame generation, so a submitter paused across disable and
/// rollover cannot add stale command lists into the next frame's sample or inject late.
static MIDFRAME: AtomicU64 = AtomicU64::new(0);

const MIDFRAME_COUNT_BITS: u32 = 16;
const MIDFRAME_COUNT_MASK: u64 = (1u64 << MIDFRAME_COUNT_BITS) - 1;
const MIDFRAME_MAX_COUNT: u32 = MIDFRAME_COUNT_MASK as u32;
const MIDFRAME_STATE_SHIFT: u32 = MIDFRAME_COUNT_BITS;
const MIDFRAME_GEN_SHIFT: u32 = MIDFRAME_COUNT_BITS * 2;
const MIDFRAME_GEN_MASK: u32 = u32::MAX;

/// Encoded state sentinel when manual 2x midframe tracking is disabled
/// (FG off, Streamline FG, 3x+ FG, stepped-aside frames, resize).
const MIDFRAME_DISABLED: u32 = 0;

/// Encoded state sentinel when manual 2x FG is active and counting command
/// lists, while midframe injection is disarmed for the current frame.
const MIDFRAME_COUNTING: u32 = MIDFRAME_MAX_COUNT;

const fn next_midframe_gen(epoch: u32) -> u32 {
    epoch.wrapping_add(1) & MIDFRAME_GEN_MASK
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MidframeState {
    Disabled,
    Counting,
    Armed(u32),
}

impl MidframeState {
    const fn decode_raw(raw: u32) -> Self {
        let masked = raw & MIDFRAME_MAX_COUNT;
        match masked {
            MIDFRAME_DISABLED => Self::Disabled,
            MIDFRAME_COUNTING => Self::Counting,
            target => Self::Armed(target),
        }
    }

    const fn encode_raw(self) -> u32 {
        match self {
            Self::Disabled => MIDFRAME_DISABLED,
            Self::Counting => MIDFRAME_COUNTING,
            Self::Armed(target) => {
                if target == MIDFRAME_DISABLED {
                    1
                } else if target >= MIDFRAME_COUNTING {
                    MIDFRAME_COUNTING - 1
                } else {
                    target
                }
            }
        }
    }

    const fn for_present(target: usize) -> Self {
        if target == 0 {
            Self::Counting
        } else if target >= MIDFRAME_COUNTING as usize {
            Self::Armed(MIDFRAME_COUNTING - 1)
        } else {
            Self::Armed(target as u32)
        }
    }

    const fn is_armed(self) -> bool {
        matches!(self, Self::Armed(_))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MidframePacked {
    epoch: u32,
    state: MidframeState,
    lists: u32,
}

impl MidframePacked {
    const fn new(epoch: u32, state: MidframeState, lists: u32) -> Self {
        Self {
            epoch: epoch & MIDFRAME_GEN_MASK,
            state,
            lists: if lists > MIDFRAME_MAX_COUNT { MIDFRAME_MAX_COUNT } else { lists },
        }
    }

    const fn decode(raw: u64) -> Self {
        Self {
            epoch: ((raw >> MIDFRAME_GEN_SHIFT) as u32) & MIDFRAME_GEN_MASK,
            state: MidframeState::decode_raw(((raw >> MIDFRAME_STATE_SHIFT) & MIDFRAME_COUNT_MASK) as u32),
            lists: (raw & MIDFRAME_COUNT_MASK) as u32,
        }
    }

    fn encode(self) -> u64 {
        (u64::from(self.epoch & MIDFRAME_GEN_MASK) << MIDFRAME_GEN_SHIFT)
            | (u64::from(self.state.encode_raw()) << MIDFRAME_STATE_SHIFT)
            | u64::from(if self.lists > MIDFRAME_MAX_COUNT {
                MIDFRAME_MAX_COUNT
            } else {
                self.lists
            })
    }
}

/// Atomic word operations for midframe state transitions.
trait MidframeWord {
    fn load_acquire(&self) -> u64;
    fn fetch_update_acqrel_acquire(&self, f: impl FnMut(u64) -> Option<u64>) -> Result<u64, u64>;
    fn compare_exchange_acqrel_acquire(&self, current: u64, new: u64) -> Result<u64, u64>;
}

impl MidframeWord for AtomicU64 {
    #[inline]
    fn load_acquire(&self) -> u64 {
        // Acquire: pairs with AcqRel RMWs in disable_midframe_word,
        // disarm_midframe_injection_word, midframe_record_lists_after_load,
        // and midframe_finish_frame.
        self.load(Acquire)
    }

    #[inline]
    fn fetch_update_acqrel_acquire(&self, f: impl FnMut(u64) -> Option<u64>) -> Result<u64, u64> {
        // AcqRel/Acquire: participates in the single modification-order chain on `MIDFRAME`.
        self.fetch_update(AcqRel, Acquire, f)
    }

    #[inline]
    fn compare_exchange_acqrel_acquire(&self, current: u64, new: u64) -> Result<u64, u64> {
        self.compare_exchange(current, new, AcqRel, Acquire)
    }
}

fn midframe_packed() -> MidframePacked {
    MidframePacked::decode(MIDFRAME.load_acquire())
}

fn midframe_state() -> MidframeState {
    midframe_packed().state
}

/// Atomically bumps the generation, resets the list count to zero, and transitions to `Disabled`.
fn disable_midframe_word<A: MidframeWord>(word: &A) {
    let _ = word.fetch_update_acqrel_acquire(|raw| {
        let cur = MidframePacked::decode(raw);
        Some(MidframePacked::new(next_midframe_gen(cur.epoch), MidframeState::Disabled, 0).encode())
    });
}

fn disable_midframe() {
    disable_midframe_word(&MIDFRAME);
}

/// Transitions `Armed(_)` -> `Counting` within the same frame without overwriting `Disabled`
/// or disarming a newer generation when `expected_epoch` is given. Returns `true` if updated.
fn disarm_midframe_injection_word<A: MidframeWord>(word: &A, expected_epoch: Option<u32>) -> bool {
    word.fetch_update_acqrel_acquire(|raw| {
        let cur = MidframePacked::decode(raw);
        if expected_epoch.is_some_and(|e| cur.epoch != (e & MIDFRAME_GEN_MASK)) {
            return None;
        }
        match cur.state {
            MidframeState::Armed(_) => {
                Some(MidframePacked::new(cur.epoch, MidframeState::Counting, cur.lists).encode())
            }
            MidframeState::Disabled | MidframeState::Counting => None,
        }
    })
    .is_ok()
}

fn disarm_midframe_injection() {
    let _ = disarm_midframe_injection_word(&MIDFRAME, None);
}

/// Adds `n_lists` only if the word is still active in `initial.epoch`, preventing a paused
/// submitter from adding old counts after disable or frame rollover. Returns `(total, epoch)`
/// when an armed threshold is reached.
fn midframe_record_lists_after_load<A: MidframeWord>(
    word: &A,
    initial: MidframePacked,
    n_lists: usize,
) -> Option<(usize, u32)> {
    if n_lists == 0 || initial.state == MidframeState::Disabled {
        return None;
    }
    let add = u32::try_from(n_lists).unwrap_or(MIDFRAME_MAX_COUNT);
    let prev_raw = word
        .fetch_update_acqrel_acquire(|raw| {
            let cur = MidframePacked::decode(raw);
            if cur.epoch != initial.epoch || cur.state == MidframeState::Disabled {
                return None;
            }
            let next = MidframePacked::new(
                cur.epoch,
                cur.state,
                cur.lists.saturating_add(add),
            );
            Some(next.encode())
        })
        .ok()?;
    let prev = MidframePacked::decode(prev_raw);
    let total = prev.lists.saturating_add(add).min(MIDFRAME_MAX_COUNT);
    match prev.state {
        MidframeState::Armed(target) if total >= target => Some((total as usize, prev.epoch)),
        MidframeState::Disabled | MidframeState::Counting | MidframeState::Armed(_) => None,
    }
}

fn midframe_record_lists<A: MidframeWord>(word: &A, n_lists: usize) -> Option<(usize, u32)> {
    if n_lists == 0 {
        return None;
    }
    let initial = MidframePacked::decode(word.load_acquire());
    midframe_record_lists_after_load(word, initial, n_lists)
}

fn midframe_finish_frame<A: MidframeWord>(
    word: &A,
    mid: &mut Midframe,
    each: u32,
    arm: bool,
) -> MidframeState {
    // Atomically harvest the completed frame's count and invalidate any in-flight
    // `initial.epoch` snapshot by advancing `epoch` and clearing to `(closed_epoch, Disabled, 0)`.
    let prev_raw = word
        .fetch_update_acqrel_acquire(|raw| {
            let cur = MidframePacked::decode(raw);
            Some(MidframePacked::new(next_midframe_gen(cur.epoch), MidframeState::Disabled, 0).encode())
        })
        .expect("unconditional harvest update cannot return None");
    let prev_word = MidframePacked::decode(prev_raw);
    let closed_word = MidframePacked::new(next_midframe_gen(prev_word.epoch), MidframeState::Disabled, 0);
    let prev = if prev_word.state == MidframeState::Disabled { 0 } else { prev_word.lists as usize };
    let target = mid.arm_for_next_frame(prev, each);
    let next = if each != 1 {
        MidframeState::Disabled
    } else if arm {
        MidframeState::for_present(mid.target_for_present(target))
    } else {
        // Manual 2x FG stays active even when injection is disarmed (e.g., p.sent <= before),
        // so keep counting the next frame's lists rather than discarding its sample.
        MidframeState::Counting
    };
    if next == MidframeState::Disabled {
        return MidframeState::Disabled;
    }
    // Publish the next frame only if no concurrent `disable_midframe()` bumped `epoch`
    // while `arm_for_next_frame` ran (e.g. a swap-chain resize between harvest and publish).
    let published = MidframePacked::new(next_midframe_gen(closed_word.epoch), next, 0);
    if word
        .compare_exchange_acqrel_acquire(closed_word.encode(), published.encode())
        .is_ok()
    {
        next
    } else {
        MidframeState::Disabled
    }
}

fn parse_midpoint_pacer(raw: Option<&str>) -> Option<bool> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    match raw.to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => Some(true),
        "0" | "off" | "false" | "no" => Some(false),
        _ => {
            tracing::warn!(
                value = raw,
                "XIAOHU_FG_MIDPOINT_PACER: unrecognized switch word; using default (use 1 or 0)"
            );
            None
        }
    }
}

/// Midframe pacing's default: on under vkd3d-proton (Wine/Proton, where
/// `Host::is_vkd3d_proton` is true), whatever the driver's graphics queue
/// count; off on native Windows (not measured there).
fn midframe_default(vkd3d_proton: bool) -> bool {
    vkd3d_proton
}

/// Midframe pacing from an explicit environment override (`asked`: `Some(true)`
/// or `Some(false)` wins) and, when unset, [`midframe_default`] (`vkd3d_proton`).
fn midframe_decide(asked: Option<bool>, vkd3d_proton: bool) -> bool {
    asked.unwrap_or_else(|| midframe_default(vkd3d_proton))
}

/// Whether GPU-work-midpoint pacing is enabled for 2x FG: on by default under
/// vkd3d-proton (Wine/Proton), off by default on native Windows.
/// `XIAOHU_FG_MIDPOINT_PACER` / `VICTORY_FG_MIDPOINT_PACER` (or alias
/// `XIAOHU_FG_MIDFRAME` / `VICTORY_FG_MIDFRAME`) overrides (`1`/`0`).
fn midframe_on(host: &Host) -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let asked = parse_midpoint_pacer(
            env_var("VICTORY_FG_MIDPOINT_PACER", "XIAOHU_FG_MIDPOINT_PACER")
                .or_else(|| env_var("VICTORY_FG_MIDFRAME", "XIAOHU_FG_MIDFRAME"))
                .as_deref(),
        );
        let vkd3d_proton = host.is_vkd3d_proton();
        let on = midframe_decide(asked, vkd3d_proton);
        let state = if on { "on" } else { "off" };
        let why = if asked.is_some() {
            "set by XIAOHU_FG_MIDPOINT_PACER / XIAOHU_FG_MIDFRAME"
        } else if vkd3d_proton {
            "default on under vkd3d-proton"
        } else {
            "default off on native Windows"
        };
        tracing::info!(
            on,
            vkd3d_proton,
            "frame generation: midpoint pacer {state} ({why}; XIAOHU_FG_MIDPOINT_PACER / XIAOHU_FG_MIDFRAME)"
        );
        on
    })
}

/// A sample the card has not completed in this long is not one (a stalled
/// queue, a fence that will not get there): [`Midframe::drain_completed_at`]
/// lets it go, and the pacer stops looking every 500 us for it.
const OBSERVE_STALE: Duration = Duration::from_secs(1);

struct Midframe {
    prev_lists: f64,
    split_frac: f64,
    /// True while recent 2x frames completed in `< step / 2` (shallow GPU queue:
    /// FPS-capped, CPU-bound, or menu). Suppresses arming `MIDFRAME_TARGET` at
    /// `present()` so `graphics_submitted()` cannot hijack `Kept` early before
    /// `pacer()`'s anchor wait finishes.
    shallow_queue: bool,
    /// Pending GPU fence observations: `(fence_value, sent_at, is_generated, was_injected)`,
    /// `sent_at` being when the picture went onto the queue (not the title's present).
    observe: VecDeque<(u64, Instant, bool, bool)>,
    last_gpu_gen: Option<Instant>,
    last_gpu_kept: Option<Instant>,
    last_dt_gen_to_kept: Option<(f64, bool)>,
}

impl Midframe {
    fn new() -> Self {
        Self {
            prev_lists: 0.0,
            split_frac: 0.50,
            shallow_queue: false,
            observe: VecDeque::new(),
            last_gpu_gen: None,
            last_gpu_kept: None,
            last_dt_gen_to_kept: None,
        }
    }

    /// Updates smoothed command-list count from the completed frame and returns
    /// the next frame's injection threshold (0 when midframe pacing should not arm).
    fn arm_for_next_frame(&mut self, prev: usize, each: u32) -> usize {
        if prev > 0 {
            self.prev_lists = if self.prev_lists == 0.0 {
                prev as f64
            } else {
                self.prev_lists * 0.85 + prev as f64 * 0.15
            };
        }
        if each == 1 && self.prev_lists >= 4.0 {
            (self.prev_lists * self.split_frac).round().clamp(1.0, self.prev_lists) as usize
        } else {
            0
        }
    }

    /// Returns `target` only when the GPU queue is not shallow, keeping
    /// `MIDFRAME_TARGET` disarmed while FPS-capped / CPU-bound.
    fn target_for_present(&self, target: usize) -> usize {
        if self.shallow_queue { 0 } else { target }
    }

    fn note_queue_depth(&mut self, took: Duration, step: Duration) {
        self.shallow_queue = took < step / 2;
    }

    fn push_observe(&mut self, fence: u64, sent_at: Instant, is_gen: bool, injected: bool) {
        if self.observe.len() >= 12 {
            self.observe.pop_front();
        }
        self.observe.push_back((fence, sent_at, is_gen, injected));
    }

    /// Records one completed GPU present timestamp and nudges `split_frac` so
    /// `Gen -> Kept` and `Kept -> Gen` converge to an equal 50/50 split.
    fn record_gpu_completion(&mut self, now: Instant, is_gen: bool, injected: bool) {
        if is_gen {
            if let Some(t_kept) = self.last_gpu_kept {
                let dt2 = now.saturating_duration_since(t_kept).as_secs_f64() * 1e3;
                if (0.1..=150.0).contains(&dt2)
                    && let Some((dt1, was_injected)) = self.last_dt_gen_to_kept.take()
                    && was_injected
                {
                    let total = dt1 + dt2;
                    if (4.0..=150.0).contains(&total) {
                        let ratio = dt1 / total;
                        let err = (ratio - 0.50).clamp(-0.20, 0.20);
                        self.split_frac = (self.split_frac - 0.10 * err).clamp(0.10, 0.90);
                    }
                }
            }
            self.last_gpu_gen = Some(now);
        } else {
            if let Some(t_gen) = self.last_gpu_gen {
                let dt1 = now.saturating_duration_since(t_gen).as_secs_f64() * 1e3;
                if (0.1..=150.0).contains(&dt1) {
                    self.last_dt_gen_to_kept = Some((dt1, injected));
                }
            }
            self.last_gpu_kept = Some(now);
        }
    }

    fn drain_completed(&mut self, fence: &ID3D12Fence, step: Duration) {
        // SAFETY: our fence.
        let done = unsafe { fence.GetCompletedValue() };
        self.drain_completed_at(done, Instant::now(), step);
    }

    fn drain_completed_at(&mut self, done: u64, now: Instant, step: Duration) {
        while let Some(&(val, sent_at, is_gen, injected)) = self.observe.front() {
            if !fence_reached(done, val) {
                // Not completed. One that has waited [`OBSERVE_STALE`] is let
                // go unrecorded, and the next looked at; a later completion
                // cannot pair with it (`record_gpu_completion` takes no gap
                // over 150 ms).
                if now.saturating_duration_since(sent_at) >= OBSERVE_STALE {
                    self.observe.pop_front();
                    continue;
                }
                break;
            }
            self.observe.pop_front();
            if is_gen {
                self.note_queue_depth(now.saturating_duration_since(sent_at), step);
            }
            self.record_gpu_completion(now, is_gen, injected);
        }
    }

    fn reset_for_mode_switch(&mut self) {
        self.observe.clear();
        self.shallow_queue = false;
        self.last_gpu_gen = None;
        self.last_gpu_kept = None;
        self.last_dt_gen_to_kept = None;
    }
}

/// Packed atomic state for `XIAOHU_FG_EVEN_SHOW` sub-list boundary injection:
/// reuses [`MidframePacked`] `(epoch: 32b, state: 16b, lists: 16b)`.
/// Remains `0` (`Disabled`) whenever `XIAOHU_FG_EVEN_SHOW` is off so the
/// graphics submission fast path pays only one relaxed load.
static EVEN_SHOW_WORD: AtomicU64 = AtomicU64::new(0);

/// Fast check used on the graphics submission path: `true` only when
/// `XIAOHU_FG_EVEN_SHOW=1` has activated 2x FG host-list tracking (`Counting`
/// or `Armed`). Always `false` when the switch is off.
#[inline]
pub(crate) fn even_show_word_active() -> bool {
    let raw = EVEN_SHOW_WORD.load(Relaxed);
    ((raw >> MIDFRAME_STATE_SHIFT) & MIDFRAME_COUNT_MASK) != u64::from(MIDFRAME_DISABLED)
}

fn disable_even_show_word_at<A: MidframeWord>(word: &A) {
    disable_midframe_word(word);
}

fn disable_even_show_word() {
    disable_even_show_word_at(&EVEN_SHOW_WORD);
}

fn even_show_disarm_word_at<A: MidframeWord>(word: &A, expected_epoch: Option<u32>) -> bool {
    disarm_midframe_injection_word(word, expected_epoch)
}

fn even_show_disarm() {
    let _ = even_show_disarm_word_at(&EVEN_SHOW_WORD, None);
}

/// Atomically harvests the previous frame's executed graphics host-list count
/// and opens a new `Counting` epoch (`lists = 0`) right after `Gen(0)` is
/// recorded onto the graphics queue.
fn even_show_harvest_and_count_word<A: MidframeWord>(word: &A) -> (usize, u32) {
    let mut new_epoch = 1u32;
    let prev_raw = word
        .fetch_update_acqrel_acquire(|raw| {
            let cur = MidframePacked::decode(raw);
            let next_ep = next_midframe_gen(cur.epoch);
            new_epoch = next_ep;
            Some(MidframePacked::new(next_ep, MidframeState::Counting, 0).encode())
        })
        .expect("unconditional harvest cannot return None");
    let prev = MidframePacked::decode(prev_raw);
    let prev_lists = if prev.state == MidframeState::Disabled {
        0
    } else {
        prev.lists as usize
    };
    (prev_lists, new_epoch)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EvenShowArm {
    Armed,
    AlreadyPassed,
    Stale,
}

/// Upgrades `(expected_epoch, Counting, cur_lists)` -> `Armed(target)` after
/// `Gen(0)`'s `Present()` returns and `SWAP_PRESENT` is released. If the title
/// already submitted `>= target` lists in the interim, leaves the epoch in
/// `Counting` and returns `AlreadyPassed` so `pacer` can present `Kept` at once.
fn even_show_arm_for_epoch_word<A: MidframeWord>(
    word: &A,
    expected_epoch: u32,
    target: usize,
) -> EvenShowArm {
    let expected = expected_epoch & MIDFRAME_GEN_MASK;
    let target_state = MidframeState::for_present(target);
    let MidframeState::Armed(target_u32) = target_state else {
        return EvenShowArm::Stale;
    };
    let mut outcome = EvenShowArm::Stale;
    let _ = word.fetch_update_acqrel_acquire(|raw| {
        let cur = MidframePacked::decode(raw);
        if cur.epoch != expected || cur.state != MidframeState::Counting {
            outcome = EvenShowArm::Stale;
            return None;
        }
        if cur.lists >= target_u32 {
            outcome = EvenShowArm::AlreadyPassed;
            return None;
        }
        outcome = EvenShowArm::Armed;
        Some(MidframePacked::new(cur.epoch, target_state, cur.lists).encode())
    });
    outcome
}

/// Atomically accounts `n_lists` graphics host command lists for the current
/// frame and, if `EVEN_SHOW_WORD` is `Armed(target)` with `prev < target <= prev + n_lists`,
/// atomically disarms (`Armed -> Counting`) and returns `Some((split, epoch))`
/// where `1 <= split <= n_lists` is the exact prefix length before `Shown::Kept`.
fn even_show_claim_split_word<A: MidframeWord>(word: &A, n_lists: usize) -> Option<(usize, u32)> {
    if n_lists == 0 {
        return None;
    }
    let add = u32::try_from(n_lists).unwrap_or(MIDFRAME_MAX_COUNT);
    let mut claimed: Option<(usize, u32)> = None;
    let res = word.fetch_update_acqrel_acquire(|raw| {
        let cur = MidframePacked::decode(raw);
        if cur.state == MidframeState::Disabled {
            claimed = None;
            return None;
        }
        let next_lists = cur.lists.saturating_add(add).min(MIDFRAME_MAX_COUNT);
        match cur.state {
            MidframeState::Armed(target) if next_lists >= target => {
                let split = target
                    .saturating_sub(cur.lists)
                    .clamp(1, n_lists.min(u32::MAX as usize) as u32) as usize;
                claimed = Some((split, cur.epoch));
                Some(MidframePacked::new(cur.epoch, MidframeState::Counting, next_lists).encode())
            }
            MidframeState::Armed(_) | MidframeState::Counting => {
                claimed = None;
                Some(MidframePacked::new(cur.epoch, cur.state, next_lists).encode())
            }
            MidframeState::Disabled => unreachable!(),
        }
    });
    if res.is_ok() { claimed } else { None }
}

/// Called from `Host::execute_slice_with_even_show` on `queues[GRAPHICS]` when
/// `even_show_word_active()` is true.
#[inline]
pub(crate) fn even_show_claim_split(n_lists: usize) -> Option<(usize, u32)> {
    even_show_claim_split_word(&EVEN_SHOW_WORD, n_lists)
}

/// Injects the waiting `Shown::Kept` picture onto `queues[GRAPHICS]` directly
/// between the two halves of the split `ExecuteCommandLists` slice.
///
/// Lock order & safety:
/// - Only armed when `host.even_show_host_can_inject()` is true (`present_queue`
///   is `None`, `!fg_retire_order()`, and tearing is enabled), so `run_own_shown`
///   and `present_swap_chain` never acquire `Host::submitted` and `Present(0,
///   ALLOW_TEARING)` is non-blocking.
/// - Uses non-blocking `SWAP_PRESENT.try_lock()` so a concurrent resize or
///   step-aside can never stall the title's submission thread; on contention
///   `pacer`'s safety timer still presents `Kept` cleanly.
pub(crate) fn even_show_inject_kept(host: &Host, claimed_epoch: u32) {
    let Ok(_swap) = SWAP_PRESENT.try_lock() else {
        return;
    };
    let to_present = {
        let mut presenting = match PRESENTING.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(err)) => err.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return,
        };
        let Some(p) = presenting.as_mut() else {
            return;
        };
        if p.even_show.armed_epoch != (claimed_epoch & MIDFRAME_GEN_MASK) {
            return;
        }
        let armed_batch = p.even_show.armed_batch_id;
        if !p
            .waiting
            .front()
            .is_some_and(|w| w.shown == Shown::Kept && w.batch_id == armed_batch)
        {
            p.even_show.armed_epoch = 0;
            p.even_show.armed_batch_id = 0;
            return;
        }
        let item = p.waiting.pop_front().expect("checked front is Kept");
        p.even_show.armed_epoch = 0;
        p.even_show.armed_batch_id = 0;
        p.anchor = None;
        let title_frame = item.pictures.title_frame.load(Relaxed);
        let before = p.sent;
        let sc = if *xiaohu_core::mod_api::ENABLED {
            p.record_show_from::<true>(host, &item.pictures, item.shown, None)
        } else {
            p.record_show_from::<false>(host, &item.pictures, item.shown, None)
        };
        let sent = Instant::now();
        if p.sent > before {
            let actual_delay_us = sent
                .saturating_duration_since(item.batch_base)
                .as_micros()
                .min(u128::from(u64::MAX)) as u64;
            let baseline_half_us =
                (item.interval.as_micros().min(u128::from(u64::MAX)) as u64) / 2;
            let wait_added_us = actual_delay_us.saturating_sub(baseline_half_us);
            let med_lists = p.even_show.median_lists().unwrap_or(0);
            let target_list = p.even_show.plan_inject_target().unwrap_or(0) as u32;
            record_even_show_injected(
                wait_added_us,
                p.even_show.split_bps as u32,
                med_lists,
                target_list,
                p.even_show.is_locked(),
            );
            p.even_show.push_pending(EvenShowPending {
                fence_value: p.sent,
                sent_at: sent,
                batch_id: item.batch_id,
                batch_base: item.batch_base,
                interval: item.interval,
                is_gen: false,
                injected: true,
            });
        }
        sc.map(|sc| (sc, title_frame))
    };
    if let Some((sc, title_frame)) = to_present {
        present_swap_chain(
            host,
            &sc,
            crate::present_trace::PresentMeta::ngx_fg_midframe(title_frame),
            None,
            PresentFrom::Midframe,
        );
    }
    drop(_swap);
    notify_pacer();
}

/// Running window size for `EvenShowPacer`'s median real-frame interval estimate.
const EVEN_SHOW_WINDOW: usize = 15;
/// Running window size for `EvenShowPacer`'s median graphics host-list count per frame.
const EVEN_SHOW_LIST_WINDOW: usize = 15;
/// Minimum host-list count samples before sub-list boundary injection activates.
const EVEN_SHOW_MIN_LIST_SAMPLES: usize = 5;
/// Minimum median graphics host lists per frame to arm sub-list injection.
const EVEN_SHOW_MIN_LISTS: u32 = 8;
/// Median-of-N error filter window rejecting single-frame GPU/CPU jitter before stepping.
const EVEN_SHOW_ERR_WINDOW: usize = 5;
/// Completed pairs to wait after each control step so the 2-frame GPU pipeline settles
/// completely before measuring the next batch (eliminates delay-induced limit cycles).
const EVEN_SHOW_SETTLE_PAIRS: u32 = 3;
/// Minimum valid real-frame pairs before `EvenShowPacer` activates scheduling adjustments.
const EVEN_SHOW_MIN_SAMPLES: usize = 7;
/// Valid real-frame GPU interval bounds (6 ms ..= 100 ms, i.e. 10 ..= 167 real fps).
const EVEN_SHOW_MIN_REAL_US: u64 = 6_000;
const EVEN_SHOW_MAX_REAL_US: u64 = 100_000;
/// Minimum half-interval accepted from GPU completion (filters batched zero-delta pops).
const EVEN_SHOW_MIN_HALF_US: u64 = 500;
/// Timer error deadband (us) around 50/50 split where `bias_us` holds steady (`±0.35 ms`).
const EVEN_SHOW_DEADBAND_US: i64 = 350;
/// Split-fraction error deadband in basis points (`±1.4%`, i.e. `48.6%..51.4%`, min/max >= 0.94).
const EVEN_SHOW_DEADBAND_BPS: i64 = 140;
/// Settled-batch gain for sub-list `split_bps` (`35 / 100 = 0.35` per 5-pair settled batch).
const EVEN_SHOW_SPLIT_GAIN_NUM: i64 = 35;
const EVEN_SHOW_SPLIT_GAIN_DEN: i64 = 100;
/// Maximum single-batch `split_bps` update (`±6.0%` per settled batch).
const EVEN_SHOW_SPLIT_STEP_MAX_BPS: i64 = 600;
/// Clamp bounds on `split_bps` (`10.0% ..= 90.0%` of frame lists).
const EVEN_SHOW_SPLIT_MIN_BPS: i64 = 1_000;
const EVEN_SHOW_SPLIT_MAX_BPS: i64 = 9_000;
/// Settled-batch gain for timer-fallback `bias_us` (`1 / 4 = 0.25` per 5-pair settled batch).
const EVEN_SHOW_TIMER_GAIN_NUM: i64 = 1;
const EVEN_SHOW_TIMER_GAIN_DEN: i64 = 4;
/// Maximum single-batch `bias_us` update (`±500 us` per settled batch).
const EVEN_SHOW_TIMER_STEP_MAX_US: i64 = 500;
/// Maximum bias fraction of the median real-frame interval (`±32%`, keeping `Shown::Kept`
/// inside `[18%, 82%]` of the real frame so it never crowds `Gen(N)` or `present(N+1)`).
const EVEN_SHOW_MAX_BIAS_PCT: u64 = 32;
/// Maximum interquartile range (`q75 - q25`) as a percentage of median real-frame interval
/// considered stable (above this, menus/hitches fall back to baseline `even_pace`).
const EVEN_SHOW_MAX_IQR_PCT: u64 = 20;
/// Consecutive `Gen` queue-depth observations required to flip deep/shallow queue state.
const EVEN_SHOW_DEEP_HYST: u8 = 3;
/// Number of settled 5-pair batches a plateau lock holds before checking for scene drift.
const EVEN_SHOW_LOCK_HOLD_BATCHES: u32 = 8;
/// Error drift (bps / us) from locked baseline that releases a plateau lock on scene change.
const EVEN_SHOW_LOCK_DRIFT_BPS: i64 = 400;
const EVEN_SHOW_LOCK_DRIFT_US: i64 = 1_000;
/// Cap on pending GPU fence entries tracked by `EvenShowPacer`.
const EVEN_SHOW_MAX_PENDING: usize = 16;

fn median_i64(buf: &[i64; EVEN_SHOW_ERR_WINDOW], len: usize) -> i64 {
    debug_assert!(len > 0 && len <= EVEN_SHOW_ERR_WINDOW);
    let mut sorted = [0i64; EVEN_SHOW_ERR_WINDOW];
    sorted[..len].copy_from_slice(&buf[..len]);
    sorted[..len].sort_unstable();
    sorted[len / 2]
}

#[derive(Clone, Copy, Debug)]
struct EvenShowPending {
    fence_value: u64,
    sent_at: Instant,
    batch_id: u64,
    batch_base: Instant,
    interval: Duration,
    is_gen: bool,
    injected: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct EvenShowDecision {
    delay: Duration,
    wait_added_us: u64,
    held: bool,
    pulled_earlier: bool,
}

/// Closed-loop GPU-completion pacer for 2x NGX FG (`XIAOHU_FG_EVEN_SHOW`).
///
/// Deep-queue (GPU-bound, tearing enabled) frames use sub-list boundary injection
/// inside `Host::execute_slice_with_even_show`, placing `Shown::Kept` at individual
/// host command-list granularity (~0.1 ms GPU steps) immune to CPU submit jitter.
/// Shallow-queue / VSync / fallback frames use a non-hunting timer controller with
/// EWMA real-frame GPU time prediction, median-of-5 error filtering, 3-pair
/// pipeline-settling cooldown, and sign-flip plateau lock.
struct EvenShowPacer {
    pending: VecDeque<EvenShowPending>,
    armed_fence: u64,
    armed_epoch: u32,
    armed_batch_id: u64,
    last_gpu_gen: Option<Instant>,
    last_gpu_kept: Option<Instant>,
    pending_g2r: Option<(u64, bool)>,
    real_window: [u64; EVEN_SHOW_WINDOW],
    real_len: usize,
    real_pos: usize,
    last_real_us: u64,
    pred_real_us: u64,
    list_window: [u32; EVEN_SHOW_LIST_WINDOW],
    list_len: usize,
    list_pos: usize,
    deep_queue: bool,
    deep_streak: u8,
    shallow_streak: u8,
    // Sub-list boundary split controller (basis points of `med_lists`, 1000..=9000).
    split_bps: i64,
    split_err_win: [i64; EVEN_SHOW_ERR_WINDOW],
    split_err_len: usize,
    split_settle: u32,
    split_last_from_bps: Option<i64>,
    split_last_prev_err_bps: i64,
    split_locked: bool,
    split_locked_err_bps: i64,
    split_lock_hold: u32,
    // Timer-fallback bias controller (microseconds around predicted half-frame).
    bias_us: i64,
    timer_err_win: [i64; EVEN_SHOW_ERR_WINDOW],
    timer_err_len: usize,
    timer_settle: u32,
    timer_last_from_bias: Option<i64>,
    timer_last_prev_err_us: i64,
    timer_locked: bool,
    timer_locked_err_us: i64,
    timer_lock_hold: u32,
    unstable_streak: u32,
}

impl EvenShowPacer {
    fn new() -> Self {
        Self {
            pending: VecDeque::new(),
            armed_fence: 0,
            armed_epoch: 0,
            armed_batch_id: 0,
            last_gpu_gen: None,
            last_gpu_kept: None,
            pending_g2r: None,
            real_window: [0; EVEN_SHOW_WINDOW],
            real_len: 0,
            real_pos: 0,
            last_real_us: 0,
            pred_real_us: 0,
            list_window: [0; EVEN_SHOW_LIST_WINDOW],
            list_len: 0,
            list_pos: 0,
            deep_queue: false,
            deep_streak: 0,
            shallow_streak: 0,
            split_bps: 5_000,
            split_err_win: [0; EVEN_SHOW_ERR_WINDOW],
            split_err_len: 0,
            split_settle: 0,
            split_last_from_bps: None,
            split_last_prev_err_bps: 0,
            split_locked: false,
            split_locked_err_bps: 0,
            split_lock_hold: 0,
            bias_us: 0,
            timer_err_win: [0; EVEN_SHOW_ERR_WINDOW],
            timer_err_len: 0,
            timer_settle: 0,
            timer_last_from_bias: None,
            timer_last_prev_err_us: 0,
            timer_locked: false,
            timer_locked_err_us: 0,
            timer_lock_hold: 0,
            unstable_streak: 0,
        }
    }

    fn reset(&mut self) {
        disable_even_show_word();
        self.pending.clear();
        self.armed_fence = 0;
        self.armed_epoch = 0;
        self.armed_batch_id = 0;
        self.last_gpu_gen = None;
        self.last_gpu_kept = None;
        self.pending_g2r = None;
        self.reset_controllers();
    }

    fn reset_controllers(&mut self) {
        self.real_len = 0;
        self.real_pos = 0;
        self.last_real_us = 0;
        self.pred_real_us = 0;
        self.list_len = 0;
        self.list_pos = 0;
        self.deep_queue = false;
        self.deep_streak = 0;
        self.shallow_streak = 0;
        self.split_bps = 5_000;
        self.split_err_len = 0;
        self.split_settle = 0;
        self.split_last_from_bps = None;
        self.split_last_prev_err_bps = 0;
        self.split_locked = false;
        self.split_locked_err_bps = 0;
        self.split_lock_hold = 0;
        self.bias_us = 0;
        self.timer_err_len = 0;
        self.timer_settle = 0;
        self.timer_last_from_bias = None;
        self.timer_last_prev_err_us = 0;
        self.timer_locked = false;
        self.timer_locked_err_us = 0;
        self.timer_lock_hold = 0;
        self.unstable_streak = 0;
    }

    fn is_locked(&self) -> bool {
        self.split_locked || self.timer_locked
    }

    fn push_pending(&mut self, entry: EvenShowPending) {
        if self.pending.len() >= EVEN_SHOW_MAX_PENDING
            && let Some(dropped) = self.pending.pop_front()
            && self.armed_fence == dropped.fence_value
        {
            self.armed_fence = 0;
        }
        self.pending.push_back(entry);
    }

    fn next_pending_fence(&self) -> Option<u64> {
        self.pending.front().map(|p| p.fence_value)
    }

    fn push_real_interval(&mut self, us: u64) {
        self.real_window[self.real_pos] = us;
        self.real_pos = (self.real_pos + 1) % EVEN_SHOW_WINDOW;
        if self.real_len < EVEN_SHOW_WINDOW {
            self.real_len += 1;
        }
        self.last_real_us = us;
        // Predict next real-frame GPU duration with an outlier-clamped EWMA (alpha = 0.25)
        // so smooth fps drift (e.g. 23.7 -> 26.5 ms) tracks quickly without reacting to hitches.
        if let Some(med) = self.median_us() {
            let clamped = us.clamp(med.saturating_mul(80) / 100, med.saturating_mul(125) / 100);
            self.pred_real_us = if self.pred_real_us == 0 {
                med
            } else {
                (self.pred_real_us.saturating_mul(3).saturating_add(clamped)) / 4
            };
        } else {
            self.pred_real_us = us;
        }
    }

    fn push_list_count(&mut self, lists: usize) {
        if lists == 0 {
            return;
        }
        let clamped = lists.min(u32::MAX as usize) as u32;
        self.list_window[self.list_pos] = clamped;
        self.list_pos = (self.list_pos + 1) % EVEN_SHOW_LIST_WINDOW;
        if self.list_len < EVEN_SHOW_LIST_WINDOW {
            self.list_len += 1;
        }
    }

    fn median_lists(&self) -> Option<u32> {
        if self.list_len < EVEN_SHOW_MIN_LIST_SAMPLES {
            return None;
        }
        let mut sorted = [0u32; EVEN_SHOW_LIST_WINDOW];
        sorted[..self.list_len].copy_from_slice(&self.list_window[..self.list_len]);
        sorted[..self.list_len].sort_unstable();
        Some(sorted[self.list_len / 2])
    }

    fn note_gen_queue_depth(&mut self, queue_depth_us: u64, fallback_interval_us: u64) {
        let ref_real_us = if self.pred_real_us > 0 {
            self.pred_real_us
        } else {
            fallback_interval_us.clamp(EVEN_SHOW_MIN_REAL_US, EVEN_SHOW_MAX_REAL_US)
        };
        let half_us = ref_real_us / 2;
        let enter_thresh = (half_us.saturating_mul(3) / 5).max(4_000);
        let exit_thresh = half_us.saturating_mul(2) / 5;
        if queue_depth_us >= enter_thresh {
            self.deep_streak = self.deep_streak.saturating_add(1);
            self.shallow_streak = 0;
            if self.deep_streak >= EVEN_SHOW_DEEP_HYST {
                self.deep_queue = true;
            }
        } else if queue_depth_us < exit_thresh {
            self.shallow_streak = self.shallow_streak.saturating_add(1);
            self.deep_streak = 0;
            if self.shallow_streak >= EVEN_SHOW_DEEP_HYST {
                self.deep_queue = false;
            }
        }
    }

    fn target_list_for_bps(med_lists: u32, split_bps: i64) -> usize {
        let clamped_bps = split_bps.clamp(EVEN_SHOW_SPLIT_MIN_BPS, EVEN_SHOW_SPLIT_MAX_BPS) as u64;
        let max_target = med_lists.saturating_sub(1).max(1) as u64;
        (((u64::from(med_lists)).saturating_mul(clamped_bps) + 5_000) / 10_000)
            .clamp(1, max_target) as usize
    }

    /// Returns the host-list target index for sub-list boundary injection when
    /// the GPU queue is deep, real-frame timing is stable, and enough host lists
    /// per frame are observed.
    fn plan_inject_target(&self) -> Option<usize> {
        if !self.deep_queue || !self.is_window_stable() {
            return None;
        }
        let med_lists = self.median_lists()?;
        if med_lists < EVEN_SHOW_MIN_LISTS {
            return None;
        }
        Some(Self::target_list_for_bps(med_lists, self.split_bps))
    }

    fn will_inject(&self, each: u32, current_step: Duration) -> bool {
        if each != 1 || self.plan_inject_target().is_none() {
            return false;
        }
        let Some(med_us) = self.median_us() else {
            return false;
        };
        let step_us = current_step.as_micros().min(u128::from(u64::MAX)) as u64;
        let step_lo = med_us.saturating_mul(60) / 100;
        let step_hi = med_us.saturating_mul(160) / 100;
        (step_lo..=step_hi).contains(&step_us)
    }

    /// Safety timer deadline for `Shown::Kept` while waiting for sub-list boundary
    /// injection: long enough not to fire ahead of the midpoint list target, short
    /// enough to rescue `Kept` immediately if the title pauses or submits fewer lists.
    fn safety_delay(&self, baseline_interval: Duration) -> Duration {
        let base_us = baseline_interval.as_micros().min(u128::from(u64::MAX)) as u64;
        let ref_us = if self.pred_real_us > 0 { self.pred_real_us } else { base_us };
        let safety_us = (ref_us.saturating_mul(85) / 100).clamp(5_100, 85_000);
        Duration::from_micros(safety_us)
    }

    /// Returns `(q25_us, median_us, q75_us)` once at least `EVEN_SHOW_MIN_SAMPLES`
    /// valid real-frame intervals have been collected.
    fn window_stats(&self) -> Option<(u64, u64, u64)> {
        if self.real_len < EVEN_SHOW_MIN_SAMPLES {
            return None;
        }
        let mut sorted = [0u64; EVEN_SHOW_WINDOW];
        sorted[..self.real_len].copy_from_slice(&self.real_window[..self.real_len]);
        sorted[..self.real_len].sort_unstable();
        let n = self.real_len;
        Some((sorted[n / 4], sorted[n / 2], sorted[(3 * n) / 4]))
    }

    fn median_us(&self) -> Option<u64> {
        self.window_stats().map(|(_, med, _)| med)
    }

    fn is_window_stable(&self) -> bool {
        let Some((q25, med, q75)) = self.window_stats() else {
            return false;
        };
        if !(EVEN_SHOW_MIN_REAL_US..=EVEN_SHOW_MAX_REAL_US).contains(&med) {
            return false;
        }
        if q75.saturating_sub(q25).saturating_mul(100) > med.saturating_mul(EVEN_SHOW_MAX_IQR_PCT) {
            return false;
        }
        let lo = med.saturating_mul(65) / 100;
        let hi = med.saturating_mul(150) / 100;
        (lo..=hi).contains(&self.last_real_us)
    }

    /// Computes the pacer hold delay for `Shown::Kept` on a 2x frame in timer mode
    /// (shallow queue, VSync, or non-injecting fallback), or `None` to fall back
    /// to the baseline `even_pace` schedule when warming up or unstable.
    fn schedule_kept(
        &self,
        each: u32,
        baseline_interval: Duration,
        current_step: Duration,
    ) -> Option<EvenShowDecision> {
        if each != 1 || !self.is_window_stable() {
            return None;
        }
        let med_us = self.median_us()?;
        let step_us = current_step.as_micros().min(u128::from(u64::MAX)) as u64;
        let step_lo = med_us.saturating_mul(60) / 100;
        let step_hi = med_us.saturating_mul(160) / 100;
        if !(step_lo..=step_hi).contains(&step_us) {
            return None;
        }
        let pred_us = if self.pred_real_us > 0 { self.pred_real_us } else { med_us };
        let half_us = pred_us / 2;
        let max_bias = med_us.saturating_mul(EVEN_SHOW_MAX_BIAS_PCT) / 100;
        let min_delay = half_us.saturating_sub(max_bias);
        let max_delay = half_us.saturating_add(max_bias);
        let delay_us = (half_us as i64 + self.bias_us).clamp(min_delay as i64, max_delay as i64) as u64;
        let baseline_half_us = (baseline_interval.as_micros().min(u128::from(u64::MAX)) as u64) / 2;
        let wait_added_us = delay_us.saturating_sub(baseline_half_us);
        let held = wait_added_us > 0;
        let pulled_earlier = delay_us < baseline_half_us;
        Some(EvenShowDecision {
            delay: Duration::from_micros(delay_us),
            wait_added_us,
            held,
            pulled_earlier,
        })
    }

    fn update_split_control(&mut self, dt_g2r_us: u64, total_us: u64) {
        if self.split_settle > 0 {
            self.split_settle -= 1;
            return;
        }
        let ratio_bps = (dt_g2r_us.saturating_mul(10_000) / total_us.max(1)) as i64;
        let err_bps = 5_000 - ratio_bps;
        self.split_err_win[self.split_err_len] = err_bps;
        self.split_err_len += 1;
        if self.split_err_len < EVEN_SHOW_ERR_WINDOW {
            return;
        }
        let med_err_bps = median_i64(&self.split_err_win, self.split_err_len);
        self.split_err_len = 0;

        if self.split_locked {
            let drift = (med_err_bps - self.split_locked_err_bps).abs();
            if drift <= EVEN_SHOW_LOCK_DRIFT_BPS && self.split_lock_hold > 0 {
                self.split_lock_hold -= 1;
                if self.split_lock_hold == 0 && drift <= EVEN_SHOW_LOCK_DRIFT_BPS / 2 {
                    self.split_lock_hold = EVEN_SHOW_LOCK_HOLD_BATCHES;
                }
                return;
            }
            self.split_locked = false;
            self.split_last_from_bps = None;
        }

        if med_err_bps.abs() <= EVEN_SHOW_DEADBAND_BPS {
            self.split_last_from_bps = None;
            return;
        }

        let med_lists = self.median_lists().unwrap_or(100);
        let cur_t = Self::target_list_for_bps(med_lists, self.split_bps);

        if let Some(from_bps) = self.split_last_from_bps
            && self.split_last_prev_err_bps != 0
            && (med_err_bps > 0) != (self.split_last_prev_err_bps > 0)
        {
            let from_t = Self::target_list_for_bps(med_lists, from_bps);
            if cur_t.abs_diff(from_t) <= 1 {
                // Adjacent host lists straddle 50% (e.g. a heavy indivisible list):
                // lock onto whichever side is strictly closer to 50% to prevent 2-point bouncing.
                let (best_bps, best_err) = if med_err_bps.abs() <= self.split_last_prev_err_bps.abs() {
                    (self.split_bps, med_err_bps)
                } else {
                    (from_bps, self.split_last_prev_err_bps)
                };
                self.split_bps = best_bps;
                self.split_locked = true;
                self.split_locked_err_bps = best_err;
                self.split_lock_hold = EVEN_SHOW_LOCK_HOLD_BATCHES;
                self.split_last_from_bps = None;
                self.split_settle = EVEN_SHOW_SETTLE_PAIRS;
                return;
            }
            // Multi-list sign flip: bisect the bracket so steep GPU-work density
            // converges in O(log N) without limit cycles.
            let old_bps = self.split_bps;
            let mut mid_bps = ((from_bps + old_bps) / 2)
                .clamp(EVEN_SHOW_SPLIT_MIN_BPS, EVEN_SHOW_SPLIT_MAX_BPS);
            if Self::target_list_for_bps(med_lists, mid_bps) == cur_t {
                let one_list_bps = (10_000i64 / i64::from(med_lists.max(1))).max(1) + 1;
                mid_bps = if from_bps > old_bps {
                    (old_bps + one_list_bps).min(from_bps)
                } else {
                    (old_bps - one_list_bps).max(from_bps)
                };
            }
            self.split_last_from_bps = Some(old_bps);
            self.split_last_prev_err_bps = med_err_bps;
            self.split_bps = mid_bps.clamp(EVEN_SHOW_SPLIT_MIN_BPS, EVEN_SHOW_SPLIT_MAX_BPS);
            self.split_settle = EVEN_SHOW_SETTLE_PAIRS;
            return;
        }

        let mut step_bps = ((med_err_bps * EVEN_SHOW_SPLIT_GAIN_NUM) / EVEN_SHOW_SPLIT_GAIN_DEN)
            .clamp(-EVEN_SHOW_SPLIT_STEP_MAX_BPS, EVEN_SHOW_SPLIT_STEP_MAX_BPS);
        let cand_bps = (self.split_bps + step_bps)
            .clamp(EVEN_SHOW_SPLIT_MIN_BPS, EVEN_SHOW_SPLIT_MAX_BPS);
        if Self::target_list_for_bps(med_lists, cand_bps) == cur_t {
            let one_list_bps = (10_000i64 / i64::from(med_lists.max(1))).max(1) + 1;
            step_bps = if med_err_bps > 0 { one_list_bps } else { -one_list_bps };
        }
        let next_bps = (self.split_bps + step_bps)
            .clamp(EVEN_SHOW_SPLIT_MIN_BPS, EVEN_SHOW_SPLIT_MAX_BPS);
        if next_bps != self.split_bps {
            self.split_last_from_bps = Some(self.split_bps);
            self.split_last_prev_err_bps = med_err_bps;
            self.split_bps = next_bps;
            self.split_settle = EVEN_SHOW_SETTLE_PAIRS;
        }
    }

    fn update_timer_control(&mut self, dt_g2r_us: u64, dt_r2g_us: u64, total_us: u64) {
        if self.timer_settle > 0 {
            self.timer_settle -= 1;
            return;
        }
        let err_us = (dt_r2g_us as i64 - dt_g2r_us as i64) / 2;
        self.timer_err_win[self.timer_err_len] = err_us;
        self.timer_err_len += 1;
        if self.timer_err_len < EVEN_SHOW_ERR_WINDOW {
            return;
        }
        let med_err_us = median_i64(&self.timer_err_win, self.timer_err_len);
        self.timer_err_len = 0;

        if self.timer_locked {
            let drift = (med_err_us - self.timer_locked_err_us).abs();
            if drift <= EVEN_SHOW_LOCK_DRIFT_US && self.timer_lock_hold > 0 {
                self.timer_lock_hold -= 1;
                if self.timer_lock_hold == 0 && drift <= EVEN_SHOW_LOCK_DRIFT_US / 2 {
                    self.timer_lock_hold = EVEN_SHOW_LOCK_HOLD_BATCHES;
                }
                return;
            }
            self.timer_locked = false;
            self.timer_last_from_bias = None;
        }

        if med_err_us.abs() <= EVEN_SHOW_DEADBAND_US {
            self.timer_last_from_bias = None;
            return;
        }

        let ref_us = self.median_us().unwrap_or(total_us);
        let max_bias = (ref_us.saturating_mul(EVEN_SHOW_MAX_BIAS_PCT) / 100) as i64;

        if let Some(from_bias) = self.timer_last_from_bias
            && self.timer_last_prev_err_us != 0
            && (med_err_us > 0) != (self.timer_last_prev_err_us > 0)
        {
            let delta_bias = (self.bias_us - from_bias).abs();
            let delta_err = (med_err_us - self.timer_last_prev_err_us).abs();
            if delta_bias <= 400 || delta_err > delta_bias.saturating_mul(3) {
                // Discontinuous submission cliff or narrow bracket: lock onto the
                // strictly closer side instead of hunting back and forth across it.
                let (best_bias, best_err) = if med_err_us.abs() <= self.timer_last_prev_err_us.abs() {
                    (self.bias_us, med_err_us)
                } else {
                    (from_bias, self.timer_last_prev_err_us)
                };
                self.bias_us = best_bias.clamp(-max_bias, max_bias);
                self.timer_locked = true;
                self.timer_locked_err_us = best_err;
                self.timer_lock_hold = EVEN_SHOW_LOCK_HOLD_BATCHES;
                self.timer_last_from_bias = None;
                self.timer_settle = EVEN_SHOW_SETTLE_PAIRS;
                return;
            }
            let old_bias = self.bias_us;
            let mid_bias = ((from_bias + old_bias) / 2).clamp(-max_bias, max_bias);
            self.timer_last_from_bias = Some(old_bias);
            self.timer_last_prev_err_us = med_err_us;
            self.bias_us = mid_bias;
            self.timer_settle = EVEN_SHOW_SETTLE_PAIRS;
            return;
        }

        let step = ((med_err_us * EVEN_SHOW_TIMER_GAIN_NUM) / EVEN_SHOW_TIMER_GAIN_DEN)
            .clamp(-EVEN_SHOW_TIMER_STEP_MAX_US, EVEN_SHOW_TIMER_STEP_MAX_US);
        let next_bias = (self.bias_us + step).clamp(-max_bias, max_bias);
        if next_bias != self.bias_us {
            self.timer_last_from_bias = Some(self.bias_us);
            self.timer_last_prev_err_us = med_err_us;
            self.bias_us = next_bias;
            self.timer_settle = EVEN_SHOW_SETTLE_PAIRS;
        }
    }

    /// Records one GPU fence completion timestamp. Returns `Some((dt_g2r_us, dt_r2g_us))`
    /// whenever a valid `(Gen -> Kept -> Gen)` pair completes.
    fn record_gpu_completion(
        &mut self,
        now: Instant,
        is_gen: bool,
        injected: bool,
        batched: bool,
    ) -> Option<(u64, u64)> {
        if batched {
            self.pending_g2r = None;
            if is_gen {
                self.last_gpu_gen = Some(now);
            } else {
                self.last_gpu_kept = Some(now);
            }
            return None;
        }
        if !is_gen {
            self.pending_g2r = self.last_gpu_gen.and_then(|t_gen| {
                let dt = now
                    .saturating_duration_since(t_gen)
                    .as_micros()
                    .min(u128::from(u64::MAX)) as u64;
                (EVEN_SHOW_MIN_HALF_US..=EVEN_SHOW_MAX_REAL_US)
                    .contains(&dt)
                    .then_some((dt, injected))
            });
            self.last_gpu_kept = Some(now);
            return None;
        }
        let mut completed_pair = None;
        if let (Some(t_kept), Some((dt_g2r_us, was_injected))) =
            (self.last_gpu_kept, self.pending_g2r.take())
        {
            let dt_r2g_us = now
                .saturating_duration_since(t_kept)
                .as_micros()
                .min(u128::from(u64::MAX)) as u64;
            let total_us = dt_g2r_us.saturating_add(dt_r2g_us);
            if dt_r2g_us >= EVEN_SHOW_MIN_HALF_US
                && (EVEN_SHOW_MIN_REAL_US..=EVEN_SHOW_MAX_REAL_US).contains(&total_us)
            {
                let prior_med = self.median_us();
                let is_outlier = prior_med.is_some_and(|med| {
                    let lo = med.saturating_mul(60) / 100;
                    let hi = med.saturating_mul(160) / 100;
                    !(lo..=hi).contains(&total_us)
                });
                self.push_real_interval(total_us);
                if is_outlier {
                    self.unstable_streak = self.unstable_streak.saturating_add(1);
                    if self.unstable_streak >= 4 {
                        self.bias_us /= 2;
                        self.split_locked = false;
                        self.timer_locked = false;
                    }
                } else {
                    self.unstable_streak = 0;
                    if was_injected {
                        self.update_split_control(dt_g2r_us, total_us);
                    } else {
                        self.update_timer_control(dt_g2r_us, dt_r2g_us, total_us);
                    }
                }
                completed_pair = Some((dt_g2r_us, dt_r2g_us));
            } else {
                // Menu (< 6 ms) or long stall (> 100 ms): reset cleanly so stale state
                // cannot bias the first frames after returning to gameplay.
                disable_even_show_word();
                self.reset_controllers();
            }
        }
        self.last_gpu_gen = Some(now);
        completed_pair
    }

    fn drain_completed(
        &mut self,
        fence: &ID3D12Fence,
        waiting: &mut VecDeque<QueuedPicture>,
        pace_made: bool,
        even_pace: bool,
    ) {
        // SAFETY: our live fence.
        let done = unsafe { fence.GetCompletedValue() };
        self.drain_completed_at(done, Instant::now(), waiting, pace_made, even_pace);
    }

    fn drain_completed_at(
        &mut self,
        done: u64,
        now: Instant,
        waiting: &mut VecDeque<QueuedPicture>,
        pace_made: bool,
        even_pace: bool,
    ) {
        if fence_device_removed(done) {
            self.pending.clear();
            self.armed_fence = 0;
            return;
        }
        let mut popped = 0usize;
        while let Some(&obs) = self.pending.front() {
            if !fence_reached(done, obs.fence_value) {
                if now.saturating_duration_since(obs.sent_at) >= OBSERVE_STALE {
                    self.pending.pop_front();
                    if self.armed_fence == obs.fence_value {
                        self.armed_fence = 0;
                    }
                    self.pending_g2r = None;
                    continue;
                }
                break;
            }
            self.pending.pop_front();
            if self.armed_fence == obs.fence_value {
                self.armed_fence = 0;
            }
            let batched = popped > 0;
            popped += 1;
            if !batched && obs.is_gen {
                let qd_us = now
                    .saturating_duration_since(obs.sent_at)
                    .as_micros()
                    .min(u128::from(u64::MAX)) as u64;
                let iv_us = obs.interval.as_micros().min(u128::from(u64::MAX)) as u64;
                self.note_gen_queue_depth(qd_us, iv_us);
            }
            if let Some((dt_g2r_us, dt_r2g_us)) =
                self.record_gpu_completion(now, obs.is_gen, obs.injected, batched)
            {
                let med_lists = self.median_lists().unwrap_or(0);
                let target_list = self.plan_inject_target().unwrap_or(0) as u32;
                record_even_show_pair(
                    dt_g2r_us,
                    dt_r2g_us,
                    self.bias_us,
                    self.median_us().unwrap_or(0),
                    self.split_bps as u32,
                    med_lists,
                    target_list,
                    self.is_locked(),
                );
            }
            // While warming up or unstable, preserve `PaceAnchor`'s shallow-queue
            // shift for `Gen(0)` without blinding the FIFO fence observer.
            if !batched && obs.is_gen && pace_made && !self.is_window_stable() {
                let shift = smart_anchor_shift(true, obs.batch_base, now, obs.interval, 1, even_pace);
                shift_waiting_batch(waiting, obs.batch_id, shift);
            }
        }
    }
}

/// What the batch that crosses the midframe target does with the title's
/// picture that waits ([`crossing`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Crossing {
    /// A deep queue: the picture goes onto the queue now.
    Inject,
    /// A shallow queue: disarmed, the pacer's timer shows the picture.
    Shallow,
    /// Too early to tell: stays armed for the next batch or the pacer.
    Wait,
}

/// The pacer judges a frame's queue by how long the card took to make the
/// generated picture (under half a step: shallow, the card is idle and a
/// picture put on the queue now would land at once, right behind the
/// generated one). A batch can cross the target before the pacer has looked;
/// `judged` is then `Some((made, since the picture was sent))` (sent, not
/// the title's present: [`PaceAnchor::sent`]), and the same rule is applied
/// here, so that the order of the two threads does not change the outcome.
/// `None`: the pacer has looked and left the target armed, or no wait was
/// started (`XIAOHU_FG_PACE_MADE=0`).
fn crossing(judged: Option<(bool, Duration)>, step: Duration) -> Crossing {
    match judged {
        None => Crossing::Inject,
        // Half a step gone with the picture not made, or only just: deep.
        Some((_, took)) if took >= step / 2 => Crossing::Inject,
        Some((true, _)) => Crossing::Shallow,
        Some((false, _)) => Crossing::Wait,
    }
}

impl Drop for Presenting {
    fn drop(&mut self) {
        disable_midframe();
        disable_even_show_word();
        // Never close a handle the fence may still signal.
        // SAFETY: the presenting side owns the fence until drop.
        if !self.event.is_invalid() && fence_reached(unsafe { self.fence.GetCompletedValue() }, self.sent) {
            // SAFETY: `self.event` is owned by `Presenting` and unused after drop.
            unsafe {
                let _ = CloseHandle(self.event);
            }
        }
    }
}

/// Called on the graphics submission thread right after a batch of `n_lists`
/// command lists has been sent to `GRAPHICS` (with no `Host` lock held).
/// When `XIAOHU_FG_MIDPOINT_PACER` is active and `Kept(N)` is still waiting while
/// Frame N+1 crosses the self-calibrated GPU-work midpoint, injects `Kept(N)`
/// directly onto `GRAPHICS` so `Gen(N) -> Kept(N)` and `Kept(N) -> Gen(N+1)` split
/// the GPU frame evenly on a single graphics queue.
pub(crate) fn graphics_submitted(host: &Host, n_lists: usize) {
    if !midframe_on(host) || n_lists == 0 {
        return;
    }
    let Some((total, trigger_gen)) = midframe_record_lists(&MIDFRAME, n_lists) else {
        return;
    };
    let _swap = held(&SWAP_PRESENT);
    let to_present = {
        let wait = crate::framewaits::present_part(crate::framewaits::PresentPart::MidframeLockWait);
        let mut presenting = held(&PRESENTING);
        drop(wait);
        let Some(p) = presenting.as_mut() else {
            disable_midframe();
            return;
        };
        let packed = midframe_packed();
        if packed.epoch != trigger_gen {
            return;
        }
        let MidframeState::Armed(target) = packed.state else {
            return;
        };
        if total < target as usize {
            return;
        }
        if !p.waiting.front().is_some_and(|w| w.shown == Shown::Kept) {
            return;
        }
        // The pacer may not have judged this frame's queue yet (`Presenting::anchor`
        // still set): the batch must not take the title's picture ahead of that.
        let judged = p.anchor.map(|anchor| {
            // SAFETY: our fence.
            let made = fence_reached(unsafe { p.fence.GetCompletedValue() }, anchor.fence_value);
            (made, anchor.sent.elapsed())
        });
        let each = (p.waiting.len() as u32).max(generated_each()).max(1);
        let step = p.interval / (each + 1);
        match crossing(judged, step) {
            Crossing::Inject => {}
            Crossing::Shallow => {
                // The pacer times it from the CPU clock, as it does unarmed.
                let _ = disarm_midframe_injection_word(&MIDFRAME, Some(trigger_gen));
                if let Some((_, took)) = judged {
                    p.mid.note_queue_depth(took, step);
                }
                drop(presenting);
                drop(_swap);
                notify_pacer();
                return;
            }
            // Still armed: the next batch looks again, and the pacer's own
            // judgement or its safety time shows the picture if none comes.
            Crossing::Wait => return,
        }
        let _ = disarm_midframe_injection_word(&MIDFRAME, Some(trigger_gen));
        let item = p.waiting.pop_front().expect("checked front is Kept");
        let title_frame = item.pictures.title_frame.load(Relaxed);
        p.anchor = None;
        let before = p.sent;
        let sc = if *xiaohu_core::mod_api::ENABLED {
            p.record_show_from::<true>(host, &item.pictures, item.shown, None)
        } else {
            p.record_show_from::<false>(host, &item.pictures, item.shown, None)
        };
        if p.sent > before {
            p.mid.push_observe(p.sent, Instant::now(), false, true);
        }
        sc.map(|sc| (sc, title_frame))
    };
    if let Some((sc, title_frame)) = to_present {
        present_swap_chain(
            host,
            &sc,
            crate::present_trace::PresentMeta::ngx_fg_midframe(title_frame),
            None,
            PresentFrom::Midframe,
        );
    }
    drop(_swap);
    notify_pacer();
}

// SAFETY: host objects that are free-threaded (a swap chain, a fence, lists
// used by whoever holds the lock) and plain values.
unsafe impl Send for Presenting {}
// SAFETY: two integers that name NGX objects, used under `crate::dlss::lock`.
unsafe impl Send for NgxFeature {}
// SAFETY: as above.
unsafe impl Sync for NgxFeature {}

/// Serializes DXGI swap-chain buffer acquisition (`GetCurrentBackBufferIndex`),
/// back-buffer copy recording, `Present()`, and `ResizeBuffers()` (`before_resize`).
///
/// Strict lock hierarchy: ALWAYS acquire `SWAP_PRESENT` before `PRESENTING`,
/// and NEVER acquire `SWAP_PRESENT` while holding `PRESENTING`.
static SWAP_PRESENT: Mutex<()> = Mutex::new(());

static PRESENTING: Mutex<Option<Presenting>> = Mutex::new(None);
/// True while [`PRESENTING`] still holds a previous presenting side after turning
/// frame generation off because its GPU fence did not drain within the 2 s bound.
static RETAINED_OFF: AtomicBool = AtomicBool::new(false);

/// Title presents and resizes are serialized by the host. Leave the slot
/// empty for the pacer while draining, then restore the entire owner on
/// failure so neither a new presenter nor a resize can bypass its fence.
#[cfg_attr(not(test), allow(dead_code))]
fn take_drained<T>(slot: &Mutex<Option<T>>, wait: impl FnOnce(&mut T) -> Drained) -> Result<Option<T>, ()> {
    let Some(mut owner) = held(slot).take() else { return Ok(None) };
    if wait(&mut owner) != Drained::Reached {
        *held(slot) = Some(owner);
        return Err(());
    }
    Ok(Some(owner))
}

/// A wake can belong to a previous registration. Only the fence reading
/// authorizes retirement, including at the timeout boundary.
fn wait_for_lists(
    sent: u64,
    deferred: &mut Option<(u64, Drained)>,
    mut completed: impl FnMut() -> u64,
    wait: impl FnOnce(u32) -> Option<WaitSlice>,
) -> Drained {
    const LIMIT_MS: u32 = 2_000;
    let mut check = || {
        let done = completed();
        if fence_device_removed(done) {
            Some(Drained::DeviceRemoved)
        } else {
            fence_reached(done, sent).then_some(Drained::Reached)
        }
    };
    if let Some(outcome) = check() {
        *deferred = None;
        return outcome;
    }
    if let Some((target, outcome)) = *deferred && target == sent {
        return outcome;
    }
    let until = Instant::now() + Duration::from_millis(u64::from(LIMIT_MS));
    let result = wait(LIMIT_MS);
    let outcome = loop {
        if let Some(outcome) = check() {
            *deferred = None;
            return outcome;
        }
        match result {
            None | Some(WaitSlice::Failed(_)) => break Drained::Failed,
            Some(WaitSlice::Signaled) if Instant::now() < until => std::thread::sleep(Duration::from_micros(200)),
            _ => break Drained::TimedOut,
        }
    };
    *deferred = Some((sent, outcome));
    outcome
}

#[cfg(test)]
mod wait_tests {
    use super::*;

    #[test]
    fn only_a_real_fence_value_releases_the_presenter() {
        for (result, expected) in [
            (Some(WaitSlice::TimedOut), Drained::TimedOut),
            (Some(WaitSlice::Failed(u32::MAX)), Drained::Failed),
            (None, Drained::Failed),
        ] {
            let resource = Arc::new(());
            let live = Arc::downgrade(&resource);
            let slot = Mutex::new(Some((resource, None)));
            let drain = |done| take_drained(&slot, |(_, deferred)| {
                assert!(slot.try_lock().is_ok(), "wait outside the presenter lock");
                wait_for_lists(7, deferred, || done, |_| panic!("do not re-arm the same wait"))
            });
            let first = take_drained(&slot, |(_, deferred)| {
                let outcome = wait_for_lists(7, deferred, || 5, |ms| {
                    assert_eq!(ms, 2_000);
                    result
                });
                assert_eq!(outcome, expected);
                outcome
            });
            assert!(first.is_err());
            assert!(drain(6).is_err());
            assert!(live.upgrade().is_some(), "still in flight after {expected:?}");
            drop(drain(7).expect("fence reached").expect("retained presenter"));
            assert!(live.upgrade().is_none(), "released at completion");
        }
    }

    #[test]
    fn removed_device_never_retires_even_after_a_wake() {
        let slot = Mutex::new(Some(42));
        let result = take_drained(&slot, |_| {
            let mut reads = [4, u64::MAX].into_iter();
            let outcome = wait_for_lists(5, &mut None, || reads.next().unwrap(), |_| Some(WaitSlice::Signaled));
            assert_eq!(outcome, Drained::DeviceRemoved);
            outcome
        });
        assert_eq!(result, Err(()));
        assert_eq!(*held(&slot), Some(42));
        assert_eq!(wait_for_lists(0, &mut None, || u64::MAX, |_| unreachable!()), Drained::DeviceRemoved);
        assert_eq!(wait_for_lists(5, &mut None, || 6, |_| unreachable!()), Drained::Reached);
    }

    #[test]
    fn completion_is_rechecked_after_wait_and_before_retrying() {
        for result in [WaitSlice::Signaled, WaitSlice::TimedOut] {
            let mut reads = [2, 3].into_iter();
            let mut deferred = Some((2, Drained::TimedOut));
            assert_eq!(wait_for_lists(3, &mut deferred, || reads.next().unwrap(), |_| Some(result)), Drained::Reached);
            assert_eq!(deferred, None);
        }
    }
}

/// Told when [`Presenting::waiting`] gains a picture or is drained.
static WAITING: Condvar = Condvar::new();

/// Bumped whenever [`notify_pacer`] signals the pacer so an active spin-tail
/// aborts immediately if a new frame or resize arrives.
static WAITING_EPOCH: AtomicU64 = AtomicU64::new(0);

/// Auto-reset Win32 event waking [`pacer`] out of its high-res waitable timer.
static WAKE_EVENT: OnceLock<usize> = OnceLock::new();

fn wake_event() -> windows_sys::Win32::Foundation::HANDLE {
    let raw = *WAKE_EVENT.get_or_init(|| {
        // SAFETY: unnamed auto-reset Win32 event owned for process lifetime.
        unsafe {
            windows_sys::Win32::System::Threading::CreateEventW(
                std::ptr::null(),
                0,
                0,
                std::ptr::null(),
            ) as usize
        }
    });
    raw as windows_sys::Win32::Foundation::HANDLE
}

fn notify_pacer() {
    WAITING_EPOCH.fetch_add(1, Relaxed);
    if let Some(Some(timer)) = FSR_KEPT_TIMER.get() {
        timer.wake();
    }
    WAITING.notify_one();
    let ev = wake_event();
    if !ev.is_null() {
        // SAFETY: valid process-lifetime event handle.
        unsafe { windows_sys::Win32::System::Threading::SetEvent(ev) };
    }
}

#[cfg(any(test, feature = "diagnostics"))]
struct ShownGapTracker {
    epoch: OnceLock<Instant>,
    /// Elapsed nanoseconds since `epoch` + 1 (`0` = none yet); bit 63 marks
    /// that the current gap has already been logged.
    last_ns: AtomicU64,
}

#[cfg(any(test, feature = "diagnostics"))]
impl ShownGapTracker {
    const REPORTED_BIT: u64 = 1 << 63;
    const MAX_NS: u64 = (Self::REPORTED_BIT - 1) - 1;

    const fn new() -> Self {
        Self { epoch: OnceLock::new(), last_ns: AtomicU64::new(0) }
    }

    fn ns_plus_one(epoch: Instant, at: Instant) -> u64 {
        at.saturating_duration_since(epoch)
            .as_nanos()
            .min(u128::from(Self::MAX_NS)) as u64
            + 1
    }

    fn record_at(&self, at: Instant) {
        let epoch = *self.epoch.get_or_init(|| at);
        self.last_ns.store(Self::ns_plus_one(epoch, at), Relaxed);
    }

    fn reset(&self) {
        self.last_ns.store(0, Relaxed);
    }

    fn take_gap_if_unreported(&self, now: Instant, threshold: Duration) -> Option<Duration> {
        let raw = self.last_ns.load(Relaxed);
        if raw == 0 || (raw & Self::REPORTED_BIT) != 0 {
            return None;
        }
        let epoch = *self.epoch.get()?;
        let now_ns = Self::ns_plus_one(epoch, now);
        let gap = Duration::from_nanos(now_ns.saturating_sub(raw));
        if gap > threshold
            && self
                .last_ns
                .compare_exchange(raw, raw | Self::REPORTED_BIT, Relaxed, Relaxed)
                .is_ok()
        {
            Some(gap)
        } else {
            None
        }
    }
}

#[cfg(feature = "diagnostics")]
static SHOWN_GAP: ShownGapTracker = ShownGapTracker::new();

fn present_swap_chain(
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    meta: crate::present_trace::PresentMeta,
    reflex: Option<&mut Presentation<'_>>,
    from: PresentFrom,
) {
    let interpolated = meta.kind == crate::present_trace::PresentKind::Generated;
    let _zone = xiaohu_tracy::zone!("frame generation: swap chain Present");
    crate::antilag2::set_frame_gen_frame_type(interpolated);
    // SAFETY: our swap chain, serialized by `SWAP_PRESENT`, whose current
    // buffer a list on the queue writes.
    let presented = {
        let _part = match from {
            PresentFrom::Title => None,
            PresentFrom::Midframe => Some(crate::framewaits::present_part(
                crate::framewaits::PresentPart::MidframePresent,
            )),
            PresentFrom::Pacer => Some(crate::framewaits::present_part(
                crate::framewaits::PresentPart::PacerPresent,
            )),
        };
        host.present_swap_chain_shown(swap_chain, reflex, meta)
    };
    if presented {
        PRESENTED.fetch_add(1, Relaxed);
        #[cfg(feature = "diagnostics")]
        if interpolated {
            SHOWN_GAP.record_at(Instant::now());
        }
    }
}

fn new_fg_list(host: &Host) -> windows::core::Result<OwnList> {
    // SAFETY: the new direct list has a fresh allocator and is closed before publication.
    unsafe {
        let allocator: ID3D12CommandAllocator = host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
        let list: ID3D12GraphicsCommandList =
            host.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
        list.Close()?;
        Ok(OwnList { allocator, list, sent: 0, zones: Default::default() })
    }
}

type FirstPresentObjects = (ID3D12Fence, OwnList);
static FIRST_PRESENT: OnceLock<Mutex<Option<FirstPresentObjects>>> = OnceLock::new();

pub(crate) fn prewarm_first_present(host: &Host) -> windows::core::Result<()> {
    crate::upscaler_prewarm::publish(&FIRST_PRESENT, || {
        // SAFETY: a fresh, unsignalled fence on the process-lifetime host device.
        let fence = unsafe { host.device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }?;
        Ok(Mutex::new(Some((fence, new_fg_list(host)?))))
    })
}

impl Presenting {
    fn new(host: &Host, swap_chain: &IDXGISwapChain3, window: ([u32; 2], DXGI_FORMAT)) -> windows::core::Result<Presenting> {
        let prepared = FIRST_PRESENT.get().and_then(|slot| slot.lock().unwrap_or_else(|e| e.into_inner()).take());
        let (fence, lists) = match prepared {
            Some((fence, list)) => (fence, vec![list]),
            None => {
                // SAFETY: plain object creation.
                let fence = unsafe { host.device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }?;
                (fence, Vec::new())
            }
        };
        // SAFETY: plain unnamed auto-reset event owned by `Presenting`.
        let event = unsafe { CreateEventW(None, false, false, None) }?;
        #[cfg(feature = "diagnostics")]
        SHOWN_GAP.reset();
        Ok(Presenting {
            swap_chain: swap_chain.clone(),
            window,
            fence,
            sent: 0,
            event,
            deferred: None,
            lists,
            pictures_pool: Vec::new(),
            feature: None,
            refused: None,
            retiring: Vec::new(),
            mvfg_tables: Default::default(),
            waiting: VecDeque::new(),
            next_batch_id: 1,
            anchor: None,
            copy_spacing: None,
            last: None,
            #[cfg(feature = "diagnostics")]
            long_interval_reported: false,
            interval: Duration::from_micros(33_333),
            interval_filter: IntervalFilter::new(),
            earlier: None,
            anew: true,
            dlss_history: DlssHistory::default(),
            step: Duration::from_micros(33_333),
            failures: 0,
            last_success: None,
            vram_paused: false,
            vram_low_streak: 0,
            vram_sample_tick: 0,
            mid: Midframe::new(),
            even_show: EvenShowPacer::new(),
            fsr_kept_due: None,
        })
    }

    /// With the card's time summed (`crate::cardzones::times`): every list
    /// of ours that has run lands its marks, in the order the lists ran.
    /// (A list landed already lands nothing.)
    fn land(&mut self) {
        if !crate::cardzones::times() {
            return;
        }
        // SAFETY: our fence.
        let finished = unsafe { self.fence.GetCompletedValue() };
        if fence_device_removed(finished) {
            return;
        }
        for place in ran_in_order(self.lists.iter().map(|l| l.sent), finished) {
            self.lists[place].zones.landed();
        }
    }

    /// Records with `record` into a list of ours whose last run has
    /// finished (a new one if none has), runs it on the graphics queue and
    /// signals our fence behind it. False if there was no list or it did
    /// not run. The card's time in the list goes under `name` up to where
    /// `record` marks another (`crate::cardzones::OwnerLanded::mark`).
    /// Only a complete display list returns `Finish` from `record`; manual
    /// generation preparation returns `Start`, and pacer lists return `None`.
    fn run<'a, 'frame: 'a>(
        &mut self,
        host: &Host,
        name: &'static str,
        record: impl FnOnce(&ID3D12GraphicsCommandList, &crate::cardzones::OwnerLanded) -> Option<crate::reflex::FrameWork<'a, 'frame>>,
    ) -> bool {
        self.run_on(host, name, false, record)
    }

    /// [`Presenting::run`]; `shows_only`: the list only shows a picture of
    /// ours (`Host::run_own_shown`: with `XIAOHU_FG_PACE_FIX` it does not
    /// queue behind the title's next frame).
    fn run_on<'a, 'frame: 'a>(
        &mut self,
        host: &Host,
        name: &'static str,
        shows_only: bool,
        record: impl FnOnce(&ID3D12GraphicsCommandList, &crate::cardzones::OwnerLanded) -> Option<crate::reflex::FrameWork<'a, 'frame>>,
    ) -> bool {
        // SAFETY: our fence.
        let finished = unsafe { self.fence.GetCompletedValue() };
        if fence_device_removed(finished) {
            // Neither the retired objects nor an allocator can be reused.
            return false;
        }
        self.retiring.retain(|(value, _)| *value > finished);
        // (Behind the fence's reading: the list taken below has landed.)
        self.land();
        let index = match self.lists.iter().position(|l| l.sent <= finished) {
            Some(i) => i,
            None => {
                match new_fg_list(host) {
                    Ok(list) => {
                        self.lists.push(list);
                        self.lists.len() - 1
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "frame generation: no host list");
                        return false;
                    }
                }
            }
        };
        let own = &mut self.lists[index];
        // SAFETY: the list's last run has finished; `record` records into
        // an open list; the list is closed before it runs.
        let ran = unsafe {
            (|| -> windows::core::Result<()> {
                own.allocator.Reset()?;
                own.list.Reset(&own.allocator, None)?;
                own.zones.begin(&own.list, name);
                let reflex = record(&own.list, &own.zones);
                own.zones.close(host, &own.list);
                own.list.Close()?;
                if shows_only {
                    host.run_own_shown(&own.list, &self.fence, self.sent + 1, reflex)
                } else {
                    host.run_own(&own.list, &self.fence, self.sent + 1, reflex)
                }
            })()
        };
        match ran {
            Ok(()) => {
                self.sent += 1;
                own.sent = self.sent;
                true
            }
            Err(e) => {
                own.zones.not_sent();
                tracing::warn!(error = %e, "frame generation: a list of ours did not run");
                false
            }
        }
    }

    /// Keeps `thing` until the list of ours run last has finished.
    fn retire(&mut self, thing: Box<dyn std::any::Any + Send>) {
        self.retiring.push((self.sent, thing));
    }

    /// Records copying `shown` from `pictures` into the swap chain's current
    /// back buffer (with planes and overlay over it) and returns a handle to
    /// the swap chain so [`present_swap_chain`] can run outside [`PRESENTING`].
    /// Caller MUST hold [`SWAP_PRESENT`] until `Present()` finishes.
    fn record_show_from<const MODS: bool>(
        &mut self,
        host: &Host,
        pictures: &Arc<Pictures>,
        shown: Shown,
        mut reflex: Option<&mut Presentation<'_>>,
    ) -> Option<IDXGISwapChain3> {
        let source = match shown {
            Shown::Kept => &pictures.kept,
            Shown::Generated(i) => &pictures.generated[i],
        };
        // SAFETY: our swap chain (serialized by `SWAP_PRESENT`).
        let index = unsafe { self.swap_chain.GetCurrentBackBufferIndex() };
        let back = unsafe { self.swap_chain.GetBuffer::<ID3D12Resource>(index) };
        let frame = if MODS { pictures.title_frame.load(Relaxed) } else { 0 };
        let Ok(back) = back else { return None };
        let (size, format) = self.window;
        // Copied directly only when both size and DXGI format match the swap-chain
        // back buffer (avoids cross-format `CopyResource` faults on strict UMDs);
        // drawn stretched / format-converted through `planes::record` otherwise.
        let whole = can_copy_whole(
            pictures.made_for,
            size,
            format,
            crate::planes::exposure_active(),
            crate::planes::present_viewport(size).is_some(),
        );
        // The layer's panel over the picture, if one shows: its buffer.
        let mut panel = None;
        let mut warped_keep: Option<Box<dyn std::any::Any + Send>> = None;
        let chain = self.swap_chain.as_raw() as usize;
        let mut notification = None;
        let warp_batch = if crate::framewarp::asked() {
            held(&pictures.warp).clone()
        } else {
            None
        };
        let fg_shown = match shown {
            Shown::Kept => crate::framewarp::FgShown::Kept,
            Shown::Generated(i) => crate::framewarp::FgShown::Generated(i),
        };
        // A mod's present hook may read the buffer from the graphics queue.
        let shows_only = !crate::presentq::list_waits_for_graphics(true, MODS && shown == Shown::Kept);
        let display = reflex.as_deref_mut().map(crate::reflex::FrameWork::Finish);
        let mut pending_capture = if shown == Shown::Kept {
            held(&pictures.capture).take()
        } else {
            None
        };
        let mut async_pre = None;
        let mut async_post = None;
        let ran = self.run_on(host, CARD_SHOWN, shows_only, |list, _| {
            let mut state = D3D12_RESOURCE_STATE_PRESENT;
            let to = |state: &mut D3D12_RESOURCE_STATES, next: D3D12_RESOURCE_STATES| {
                if *state != next {
                    // SAFETY: an open list of ours and the swap chain's
                    // current buffer, in the state the list left it in.
                    unsafe { list.ResourceBarrier(&[transition(&back, *state, next)]) };
                    *state = next;
                }
            };
            let mut warped = warp_batch.as_ref().and_then(|batch| {
                crate::framewarp::record_fg_show(
                    list,
                    source,
                    [pictures.made_for.0, pictures.made_for.1],
                    DXGI_FORMAT(pictures.made_for.2),
                    PICTURE_REST,
                    whole,
                    batch,
                    fg_shown,
                )
            });
            let was_warped = warped.is_some();
            let (show_res, show_fmt) = match &warped {
                Some(w) => (&w.resource, w.format),
                None => (source, DXGI_FORMAT(pictures.made_for.2)),
            };
            // SAFETY: an open list of ours, the swap chain's current buffer
            // and textures of ours in their states of rest.
            unsafe {
                if whole {
                    to(&mut state, D3D12_RESOURCE_STATE_COPY_DEST);
                    list.CopyResource(&back, show_res);
                }
                if !whole || !pictures.over.is_empty() {
                    to(&mut state, D3D12_RESOURCE_STATE_RENDER_TARGET);
                    crate::planes::record(
                        host, list, &back, size, format,
                        (!whole).then_some((show_res, show_fmt)),
                        pictures.over.iter().map(|(plane, viewed)| (plane, *viewed)),
                    );
                }
                if let Some(w) = warped.take() {
                    crate::framewarp::finish_fg_show(list, &w);
                    warped_keep = Some(w.keep);
                }
                if let Some(cap) = pending_capture.as_mut() {
                    let pre_targets = crate::capture::AsyncCaptureTargets {
                        screenshot: cap.shot.take(),
                        frame: (!cap.after_overlay).then(|| cap.frame.take()).flatten(),
                    };
                    if let Some(res) = crate::capture::try_reserve_async(pre_targets) {
                        if !whole || !pictures.over.is_empty() || was_warped {
                            to(&mut state, D3D12_RESOURCE_STATE_COPY_SOURCE);
                            async_pre = res.record(&host.device, list, &back);
                        } else {
                            async_pre = res.record(&host.device, list, source);
                        }
                    }
                }
                if crate::overlay::shown() {
                    to(&mut state, D3D12_RESOURCE_STATE_COPY_DEST);
                    panel = crate::overlay::record(host, list, &back, format, size[0], size[1]);
                }
                if let Some(cap) = pending_capture.as_mut()
                    && cap.after_overlay
                    && let Some(cap_frame) = cap.frame.take()
                    && let Some(res) = crate::capture::try_reserve_async(crate::capture::AsyncCaptureTargets {
                        screenshot: None,
                        frame: Some(cap_frame),
                    })
                {
                    to(&mut state, D3D12_RESOURCE_STATE_COPY_SOURCE);
                    async_post = res.record(&host.device, list, &back);
                }
                to(&mut state, D3D12_RESOURCE_STATE_PRESENT);
                if MODS && shown == Shown::Kept { notification = host.mod_present(frame, &back, list, index, chain); }
            }
            display
        });
        if MODS && let Some(ticket) = notification {
            host.mod_submitted(ticket, frame, &self.fence, self.sent, ran);
        }
        if ran {
            if let Some(rb) = async_pre {
                rb.submit(&self.fence, self.sent);
            }
            if let Some(rb) = async_post {
                rb.submit(&self.fence, self.sent);
            }
            self.retire(Box::new(pictures.clone()));
            if let Some(keep) = warped_keep {
                self.retire(keep);
            }
        }
        if let Some(panel) = panel {
            // Until that list has run (or at once, if it did not).
            self.retire(Box::new(panel));
        }
        ran.then(|| self.swap_chain.clone())
    }

    /// Drops any still-pending generated pictures (without needing
    /// `SWAP_PRESENT`) and reports whether `Shown::Kept` still waits to be shown.
    fn drop_pending_generated(&mut self) -> bool {
        self.anchor = None;
        let mut has_kept = false;
        let mut dropped = 0u64;
        self.waiting.retain(|item| match item.shown {
            Shown::Generated(_) => {
                DROPPED.fetch_add(1, Relaxed);
                dropped += 1;
                false
            }
            Shown::Kept => {
                has_kept = true;
                true
            }
        });
        if dropped > 0 {
            crate::frame::fg_telemetry::record_dropped_gen(
                crate::frame::current(),
                dropped,
                "drop_pending_generated",
            );
        }
        has_kept
    }

    /// In `even_pace` mode, bounds the pacer queue before enqueuing a new title
    /// frame: keeps at most one prior batch in `waiting` (so one of the 2
    /// `Pictures` pool slots is always free and latency stays <= 1 title frame).
    /// Drops any `Generated` frames from batches older than the newest queued
    /// batch, and returns `true` only if `waiting` still holds >= 2 distinct
    /// `Pictures` batches (extreme OS stall) so the caller can drain once.
    fn trim_old_batches_needs_drain(&mut self) -> bool {
        let Some(newest_batch) = self.waiting.back().map(|w| w.batch_id) else {
            return false;
        };
        let mut dropped = 0u64;
        self.waiting.retain(|item| {
            if item.batch_id < newest_batch && matches!(item.shown, Shown::Generated(_)) {
                DROPPED.fetch_add(1, Relaxed);
                dropped += 1;
                false
            } else {
                true
            }
        });
        if dropped > 0 {
            crate::frame::fg_telemetry::record_dropped_gen(
                crate::frame::current(),
                dropped,
                "trim_old_batches",
            );
        }
        let distinct_batches = self
            .waiting
            .iter()
            .fold((0usize, None), |(cnt, last), item| {
                if last == Some(item.batch_id) {
                    (cnt, last)
                } else {
                    (cnt + 1, Some(item.batch_id))
                }
            })
            .0;
        distinct_batches >= 2
    }

    /// The title's next frame is here: of what still waits, the generated
    /// pictures are let go and the latest title picture is recorded for
    /// immediate presentation outside [`PRESENTING`]. Caller MUST hold
    /// [`SWAP_PRESENT`].
    fn record_catch_up<const MODS: bool>(&mut self, host: &Host) -> Option<(IDXGISwapChain3, u64)> {
        disarm_midframe_injection();
        self.anchor = None;
        self.copy_spacing = None;
        self.fsr_kept_due = None;
        let waiting = std::mem::take(&mut self.waiting);
        let mut latest_kept: Option<Arc<Pictures>> = None;
        let mut dropped = 0u64;
        for item in waiting {
            match item.shown {
                Shown::Generated(_) => {
                    DROPPED.fetch_add(1, Relaxed);
                    dropped += 1;
                }
                Shown::Kept => {
                    LATE.fetch_add(1, Relaxed);
                    latest_kept = Some(item.pictures);
                }
            }
        }
        if dropped > 0 {
            crate::frame::fg_telemetry::record_dropped_gen(
                crate::frame::current(),
                dropped,
                "catch_up",
            );
        }
        latest_kept.and_then(|pics| {
            let title_frame = pics.title_frame.load(Relaxed);
            self.record_show_from::<MODS>(host, &pics, Shown::Kept, None)
                .map(|sc| (sc, title_frame))
        })
    }

    /// Only a completed fence permits releasing what our lists name.
    fn wait(&mut self) -> Drained {
        let outcome = wait_for_lists(
            self.sent,
            &mut self.deferred,
            // SAFETY: the caller owns the presenting side throughout the wait.
            || unsafe { self.fence.GetCompletedValue() },
            |ms| {
                // SAFETY: our live auto-reset event stays with the fence even
                // if the registration outlives this bounded wait.
                unsafe {
                    ResetEvent(self.event).ok()?;
                    self.fence.SetEventOnCompletion(self.sent, self.event).ok()?;
                    Some(WaitSlice::from_win32(WaitForSingleObject(self.event, ms)))
                }
            },
        );
        if outcome != Drained::Reached {
            static ONCE: Once = Once::new();
            ONCE.call_once(|| {
                tracing::warn!(
                    ?outcome,
                    target = self.sent,
                    "frame generation: could not drain the GPU within 2 s, keeping its resources for retry (said once)"
                );
            });
        }
        outcome
    }

    fn is_pictures_in_waiting(&self, pic: &Arc<Pictures>) -> bool {
        self.waiting.iter().any(|w| Arc::ptr_eq(&w.pictures, pic))
    }

    fn has_free_pictures(
        &self,
        key: (u32, u32, i32),
        count: usize,
        over_for: &[(u64, u32, i32)],
    ) -> bool {
        self.pictures_pool.iter().any(|p| {
            p.made_for == key
                && p.generated.len() == count
                && p.over_for == over_for
                && !self.is_pictures_in_waiting(p)
        })
    }

    /// Our pictures for a frame of this size and format, with `count`
    /// generated ones, and our copies for the planes `over` it.
    fn pictures_for(
        &mut self,
        size: [u32; 2],
        format: DXGI_FORMAT,
        count: usize,
        over: &[Over],
        even_pace: bool,
    ) -> Option<Arc<Pictures>> {
        let key = (size[0], size[1], format.0);
        // Reuse a free slot directly when the entire pool still matches. Checking
        // every slot preserves retirement of stale layouts on the slow path.
        static POOL_FAST: OnceLock<bool> = OnceLock::new();
        if *POOL_FAST.get_or_init(|| std::env::var("XIAOHU_FG_POOL_FAST").as_deref() == Ok("1"))
            && let Some(first) = self.pictures_pool.first()
            && first.over_for.len() == over.len()
            && self.pictures_pool.iter().all(|p| {
                p.made_for == key && p.generated.len() == count && p.over_for == first.over_for
            })
            && let Some(free) = self.pictures_pool.iter().find(|p| !self.is_pictures_in_waiting(p))
            && over.iter().map(|plane| describe(&plane.0.texture).1).eq(first.over_for.iter().copied())
        {
            return Some(free.clone());
        }
        let (over_descs, over_for): (Vec<_>, Vec<_>) = over.iter().map(|plane| describe(&plane.0.texture)).unzip();
        // Retire any cached slots whose dimensions/format/overlay layout no longer match.
        let mut kept_pool = Vec::with_capacity(self.pictures_pool.len());
        let mut stale = Vec::new();
        for pic in self.pictures_pool.drain(..) {
            if pic.made_for == key && pic.generated.len() == count && pic.over_for == over_for {
                kept_pool.push(pic);
            } else {
                stale.push(pic);
            }
        }
        self.pictures_pool = kept_pool;
        for old in stale {
            self.retire(Box::new(old));
        }
        if let Some(p) = self.pictures_pool.iter().find(|p| !self.is_pictures_in_waiting(p)) {
            return Some(p.clone());
        }
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(size[0]),
            Height: size[1],
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let kept = texture(&desc, PICTURE_REST)?;
        let generated = (0..count).map(|_| texture(&desc, PICTURE_REST)).collect::<Option<Vec<_>>>()?;
        // As the title's, less what only its own use needs: a copy is
        // written by copies and read by the draw.
        let over = over_descs
            .into_iter()
            .zip(over)
            .map(|(mut desc, plane)| {
                desc.Alignment = 0;
                desc.Flags = D3D12_RESOURCE_FLAG_NONE;
                Some((texture(&desc, OVER_REST)?, plane.1))
            })
            .collect::<Option<Vec<_>>>()?;
        let made = Arc::new(Pictures {
            title_frame: AtomicU64::new(0),
            kept,
            generated,
            over,
            made_for: key,
            over_for,
            warp: Mutex::new(None),
            capture: Mutex::new(None),
        });
        let max_slots = if even_pace { 2 } else { 1 };
        while self.pictures_pool.len() >= max_slots {
            if let Some(old) = self.pictures_pool.pop() {
                self.retire(Box::new(old));
            }
        }
        self.pictures_pool.push(made.clone());
        Some(made)
    }
}

/// Whether `source` (described by `made_for = (width, height, dxgi_format)`) can
/// be copied straight into the swap chain's back buffer with `CopyResource`.
fn can_copy_whole(
    made_for: (u32, u32, i32),
    window_size: [u32; 2],
    window_format: DXGI_FORMAT,
    exposure_active: bool,
    has_viewport: bool,
) -> bool {
    [made_for.0, made_for.1] == window_size
        && made_for.2 == window_format.0
        && !exposure_active
        && !has_viewport
}

/// Makes the feature `made` names (NGX's on `list`).
fn make_feature(list: &ID3D12GraphicsCommandList, made: Made) -> Option<Feature> {
    let _zone = xiaohu_tracy::zone!("frame generation: make the feature");
    let (picture, render) = (made.picture, made.render);
    // (What the feature takes of the card is in no pool of the account:
    // the system's figures around its making say it.)
    let memory = |when| {
        if let Some(host) = crate::host::host() {
            host.log_video_memory(when);
        }
    };
    memory("right before the frame generation feature is made");
    let of = match made.generator {
        Generator::Dlss => make_ngx(list, picture, render).map(Of::Ngx),
        Generator::Fsr => match crate::fsrfg::Context::make([picture.0, picture.1], DXGI_FORMAT(picture.2), render, made.flags) {
            Ok(context) => Some(Of::Fsr(context)),
            Err(why) => {
                tracing::error!(
                    picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
                    render = format_args!("{}x{}", render[0], render[1]),
                    flags = format_args!("{:#x}", made.flags),
                    "FSR frame generation: {why}; the title's frames are presented as they are"
                );
                None
            }
        },
        Generator::Mvfg => match crate::mvfg::Context::make([picture.0, picture.1], DXGI_FORMAT(picture.2), render) {
            Ok(context) => Some(Of::Mvfg(context)),
            Err(why) => {
                tracing::error!(
                    picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
                    render = format_args!("{}x{}", render[0], render[1]),
                    "MVFG frame generation: {why}; the title's frames are presented as they are"
                );
                None
            }
        },
    };
    memory("right after the frame generation feature is made");
    let of = of?;
    FEATURES[made.generator.index()].fetch_add(1, Relaxed);
    match &of {
        Of::Ngx(_) => tracing::info!(
            picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
            render = format_args!("{}x{}", render[0], render[1]),
            generated_each = generated_each(),
            "DLSS frame generation: feature made"
        ),
        Of::Fsr(context) => {
            *held(&FSR_RUNS) = Some(context.provider.clone());
            tracing::info!(
                picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
                render = format_args!("{}x{}", render[0], render[1]),
                flags = format_args!("{:#x}", made.flags),
                version = %context.provider,
                card_memory_mb = context.memory / (1 << 20),
                "FSR frame generation: context made"
            );
        }
        // MVFG can allocate depth on its first generation. Report its memory after recording.
        Of::Mvfg(_) => {}
    }
    Some(Feature { of, made_for: made })
}

/// Makes NGX's feature on `list` for pictures of `picture` and inputs of
/// `render`.
fn make_ngx(list: &ID3D12GraphicsCommandList, picture: (u32, u32, i32), render: [u32; 2]) -> Option<NgxFeature> {
    let ngx = crate::dlss::ngx()?;
    let _held = crate::dlss::lock();
    let mut params = std::ptr::null_mut();
    // SAFETY: the export; it writes the map's pointer.
    let result = unsafe { (ngx.allocate)(&mut params) };
    if !succeeded(result) || params.is_null() {
        tracing::error!(result = %result_text(result), "DLSS frame generation: no parameter map");
        return None;
    }
    let map = Map { params, layout: ngx.layout };
    map.set_u32(c"CreationNodeMask", 1);
    map.set_u32(c"VisibilityNodeMask", 1);
    map.set_u32(c"Width", picture.0);
    map.set_u32(c"Height", picture.1);
    map.set_u32(c"DLSSG.BackbufferFormat", picture.2 as u32);
    map.set_u32(c"DLSSG.InternalWidth", render[0]);
    map.set_u32(c"DLSSG.InternalHeight", render[1]);
    map.set_u32(c"DLSSG.DynamicResolution", 0);
    crate::mfg::try_unlock_loaded_providers();
    let mut handle = std::ptr::null_mut();
    // SAFETY: an open list of ours, a map of the core's and its out pointer.
    let result = unsafe { (ngx.create)(list.as_raw(), NGX_FEATURE_FRAME_GENERATION, params, &mut handle) };
    crate::mfg::try_unlock_loaded_providers();
    if !succeeded(result) || handle.is_null() {
        // SAFETY: a map from `allocate`.
        unsafe { (ngx.destroy)(params) };
        tracing::error!(
            result = %result_text(result),
            picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
            render = format_args!("{}x{}", render[0], render[1]),
            "DLSS frame generation: the feature could not be made; the title's frames are presented as they are"
        );
        if refused_at_any_size(result) {
            give_up(
                Generator::Dlss,
                format_args!("NGX would not make the feature ({})", result_text(result)),
                || {
                    to_try(
                        Generator::Dlss,
                        crate::dlss::model_folder().is_some(),
                        dlssg_version,
                    )
                },
            );
        }
        return None;
    }
    Some(NgxFeature { handle: handle as usize, params: params as usize })
}

/// Whether NGX's `result` for making the frame generation feature says this
/// system cannot run it at any size or format (`FeatureNotSupported`,
/// `FeatureNotFound`): then it is given up for the run, where other refusals
/// are kept for the pictures they were for, as other ones may be made.
fn refused_at_any_size(result: u32) -> bool {
    matches!(result, 0xBAD0_0001 | 0xBAD0_0004)
}

/// What one of NGX's evaluations is told, besides its index.
struct Evaluation<'a> {
    feature: &'a NgxFeature,
    pictures: &'a Pictures,
    inputs: &'a Inputs,
    view: &'a View,
    clip_to_earlier: [[f32; 4]; 4],
    earlier_to_clip: [[f32; 4]; 4],
    reset: FrameReset,
    count: u32,
    /// The colour without the interface (`crate::hudless`), read as
    /// `DLSSG.HUDLess`; none: the input stays empty.
    hudless: Option<&'a ID3D12Resource>,
}

/// Evaluates NGX's generated frame `index` (from 1) on `list`; the result
/// code.
fn evaluate(list: &ID3D12GraphicsCommandList, e: &Evaluation, index: u32) -> u32 {
    let Some(ngx) = crate::dlss::ngx() else { return 0xBAD0_0000 };
    let map = Map { params: e.feature.params as *mut Params, layout: ngx.layout };
    let (inputs, view) = (e.inputs, e.view);
    let to_clip = single(&view.to_clip);
    let from_clip = single(&view.from_clip);
    let [right, up, forward, at] = view.axes();
    let (width, height) = (inputs.render[0].max(1) as f32, inputs.render[1].max(1) as f32);
    let mv_mult = dlssg_mv_multiplier();
    let scale = |v: f32, mult: f32| (if !v.is_finite() || v == 0.0 { 1.0 } else { v }) * mult;
    let _held = crate::dlss::lock();
    map.set_resource(c"DLSSG.Backbuffer", e.pictures.kept.as_raw());
    map.set_resource(c"DLSSG.MVecs", inputs.copies.vectors.as_raw());
    map.set_resource(c"DLSSG.Depth", inputs.copies.depth.as_raw());
    map.set_resource(
        c"DLSSG.HUDLess",
        e.hudless.map_or(std::ptr::null_mut(), |t| t.as_raw() as *mut c_void),
    );
    map.set_resource(c"DLSSG.UI", std::ptr::null_mut());
    map.set_resource(c"DLSSG.UIAlpha", std::ptr::null_mut());
    map.set_resource(c"DLSSG.BidirectionalDistortionField", std::ptr::null_mut());
    map.set_resource(c"DLSSG.OutputInterpolated", e.pictures.generated[index as usize - 1].as_raw());
    map.set_resource(c"DLSSG.OutputReal", std::ptr::null_mut());
    map.set_resource(c"DLSSG.OutputDisableInterpolation", std::ptr::null_mut());
    map.set_u32(c"DLSSG.MultiFrameCount", e.count);
    map.set_u32(c"DLSSG.MultiFrameIndex", index);
    map.set_pointer(c"DLSSG.CameraViewToClip", to_clip.as_ptr().cast());
    map.set_pointer(c"DLSSG.ClipToCameraView", from_clip.as_ptr().cast());
    map.set_pointer(c"DLSSG.ClipToLensClip", IDENTITY_F32.as_ptr().cast());
    map.set_pointer(c"DLSSG.ClipToPrevClip", e.clip_to_earlier.as_ptr().cast());
    map.set_pointer(c"DLSSG.PrevClipToClip", e.earlier_to_clip.as_ptr().cast());
    // The upscaler's jitter is in render pixels; in clip space as the title
    // gives it to its shaders: twice it, with y down, over the size.
    map.set_f32(c"DLSSG.JitterOffsetX", 2.0 * inputs.jitter[0] / width);
    map.set_f32(c"DLSSG.JitterOffsetY", -2.0 * inputs.jitter[1] / height);
    map.set_f32(c"DLSSG.MvecScaleX", scale(inputs.vectors_scale[0], mv_mult[0]));
    map.set_f32(c"DLSSG.MvecScaleY", scale(inputs.vectors_scale[1], mv_mult[1]));
    map.set_f32(c"DLSSG.CameraPinholeOffsetX", 0.0);
    map.set_f32(c"DLSSG.CameraPinholeOffsetY", 0.0);
    for (names, v) in [
        ([c"DLSSG.CameraPosX", c"DLSSG.CameraPosY", c"DLSSG.CameraPosZ"], at),
        ([c"DLSSG.CameraUpX", c"DLSSG.CameraUpY", c"DLSSG.CameraUpZ"], up),
        ([c"DLSSG.CameraRightX", c"DLSSG.CameraRightY", c"DLSSG.CameraRightZ"], right),
        ([c"DLSSG.CameraFwdX", c"DLSSG.CameraFwdY", c"DLSSG.CameraFwdZ"], forward),
    ] {
        for (name, value) in names.into_iter().zip(v) {
            map.set_f32(name, value);
        }
    }
    map.set_f32(c"DLSSG.CameraNear", view.near);
    map.set_f32(c"DLSSG.CameraFar", view.far);
    map.set_f32(c"DLSSG.CameraFOV", view.fov);
    map.set_f32(c"DLSSG.CameraAspectRatio", view.aspect);
    map.set_u32(
        c"DLSSG.ColorBuffersHDR",
        u32::from(color_buffers_hdr(DXGI_FORMAT(e.pictures.made_for.2), crate::hdr::hdr_active())),
    );
    map.set_u32(c"DLSSG.DepthInverted", u32::from(inputs.depth_inverted));
    map.set_u32(c"DLSSG.CameraMotionIncluded", 1);
    map.set_u32(c"DLSSG.Reset", e.reset.ngx_value(index));
    map.set_u32(c"DLSSG.NotRenderingGameFrames", 0);
    map.set_u32(c"DLSSG.OrthoProjection", 0);
    map.set_u32(c"DLSSG.MvecDilated", 0);
    map.set_u32(c"DLSSG.MvecJittered", u32::from(inputs.vectors_jittered));
    map.set_u32(c"DLSSG.MenuDetectionEnabled", 0);
    // The title's textures may be larger than the part a frame uses.
    for (base, size, used) in [
        ([c"DLSSG.MVecsSubrectBaseX", c"DLSSG.MVecsSubrectBaseY"], [c"DLSSG.MVecsSubrectWidth", c"DLSSG.MVecsSubrectHeight"], inputs.vectors_size),
        ([c"DLSSG.DepthSubrectBaseX", c"DLSSG.DepthSubrectBaseY"], [c"DLSSG.DepthSubrectWidth", c"DLSSG.DepthSubrectHeight"], inputs.render),
    ] {
        map.set_u32(base[0], 0);
        map.set_u32(base[1], 0);
        map.set_u32(size[0], used[0]);
        map.set_u32(size[1], used[1]);
    }
    // SAFETY: an open list of ours, a live feature and its map; the
    // matrices the map points to live until the call returns.
    unsafe { (ngx.evaluate)(list.as_raw(), e.feature.handle as *const c_void, map.params, std::ptr::null()) }
}

/// Whether NGX's `DLSSG.ColorBuffersHDR` flag should be set for color
/// buffers in `format`.
///
/// Half-float (`R16G16B16A16_FLOAT`) swap-chain pictures are scRGB HDR
/// unconditionally. Ten-bit (`R10G10B10A2_UNORM`) pictures carry HDR10
/// (PQ / BT.2020) only while the swap chain is presenting HDR10
/// (`hdr10_active`); otherwise they are 10-bit SDR.
fn color_buffers_hdr(format: DXGI_FORMAT, hdr10_active: bool) -> bool {
    match format {
        DXGI_FORMAT_R16G16B16A16_FLOAT => true,
        DXGI_FORMAT_R10G10B10A2_UNORM => hdr10_active,
        _ => false,
    }
}

#[cfg(test)]
#[test]
fn color_buffers_hdr_tracks_scrgb_and_active_hdr10() {
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R10G10B10A2_TYPELESS,
        DXGI_FORMAT_R16G16B16A16_TYPELESS, DXGI_FORMAT_UNKNOWN,
    };
    let cases = [
        // scRGB half-float is always HDR regardless of the HDR10 PQ swap-chain flag.
        (DXGI_FORMAT_R16G16B16A16_FLOAT, false, 1u32),
        (DXGI_FORMAT_R16G16B16A16_FLOAT, true, 1),
        // 10-bit UNORM is HDR10 only when the swap chain is actively presenting PQ / BT.2020.
        (DXGI_FORMAT_R10G10B10A2_UNORM, true, 1),
        (DXGI_FORMAT_R10G10B10A2_UNORM, false, 0),
        // 8-bit SDR and non-swapchain/typeless formats are never flagged as HDR, even if hdr10_active is true.
        (DXGI_FORMAT_R8G8B8A8_UNORM, false, 0),
        (DXGI_FORMAT_R8G8B8A8_UNORM, true, 0),
        (DXGI_FORMAT_B8G8R8A8_UNORM, false, 0),
        (DXGI_FORMAT_B8G8R8A8_UNORM, true, 0),
        (DXGI_FORMAT_R10G10B10A2_TYPELESS, false, 0),
        (DXGI_FORMAT_R10G10B10A2_TYPELESS, true, 0),
        (DXGI_FORMAT_R16G16B16A16_TYPELESS, false, 0),
        (DXGI_FORMAT_R16G16B16A16_TYPELESS, true, 0),
        (DXGI_FORMAT_UNKNOWN, false, 0),
        (DXGI_FORMAT_UNKNOWN, true, 0),
    ];
    for (format, hdr10_active, expected) in cases {
        let actual = u32::from(color_buffers_hdr(format, hdr10_active));
        assert_eq!(
            actual, expected,
            "DLSSG.ColorBuffersHDR mismatch for format {:?} with hdr10_active={hdr10_active}",
            format
        );
    }
}

/// Why a generation failed where NGX's evaluation returned the failure
/// `result`.
fn evaluation_failure(result: u32) -> String {
    format!("an evaluation returned {}", result_text(result))
}

#[cfg(test)]
#[test]
fn a_failed_evaluation_names_its_result() {
    assert!(
        evaluation_failure(0xBAD0_0005)
            .starts_with("an evaluation returned 0xbad00005 (InvalidParameter: ")
    );
}

/// A plane the title lays over its picture (a title texture's host copy)
/// and the format it is read in.
pub(crate) type Over<'a> = (&'a crate::resource::HostTexture, DXGI_FORMAT);

/// `generator` goes off at the title's next present ([`switch`]) and stays
/// off: what failed would fail again.
///
/// `to_try` gives what the player can do about it, if anything; it is asked
/// only where this is the call that gives the generator up.
fn give_up(
    generator: Generator,
    why: std::fmt::Arguments,
    to_try: impl FnOnce() -> Option<String>,
) {
    let why = why.to_string();
    if GAVE_UP[generator.index()].set(why.clone()).is_ok() {
        let named = ASKED_GENERATOR.load(Relaxed) != 0;
        tracing::error!(
            "{}",
            give_up_line(generator, &why, named, to_try().as_deref())
        );
    }
}

/// The line that says `generator` is given up for the run: why, what
/// follows (`named`: a generator was asked for by name, so no other takes
/// over) and, on a line of its own, what to try.
fn give_up_line(generator: Generator, why: &str, named: bool, to_try: Option<&str>) -> String {
    let after = if named {
        "the title's frames are presented as they are"
    } else {
        "the other generator takes over where it can"
    };
    let to_try = to_try.map_or(String::new(), |what| format!("\n  to try: {what}"));
    format!(
        "{} frame generation is off for the rest of the run: {why}; {after}{to_try}",
        generator.name()
    )
}

/// Whether a generator is given up for the run, now that `failures` of its
/// generations failed in a row.
fn gives_up(failures: u32) -> bool {
    failures >= FAILURES_TO_GIVE_UP
}

/// Why a generator is given up after failures in a row, the last of them
/// for `why`.
fn failures_in_a_row(why: &str) -> String {
    format!("{FAILURES_TO_GIVE_UP} generations failed in a row, the last: {why}")
}

fn recovery_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = env_var("VICTORY_FG_RECOVERY", "XIAOHU_FG_RECOVERY").as_deref() == Some("1");
        tracing::info!(on, "frame generation: recovery for previously working configurations");
        on
    })
}

/// Retry a proven configuration immediately at the old cutoff. Persistent
/// failures get one probe per cooldown, subject to the usual VRAM guard.
fn terminal_frame_failure(p: &mut Presenting, wanted: Made, each: u32) -> bool {
    p.failures = p.failures.saturating_add(1);
    if !gives_up(p.failures) {
        return false;
    }
    if !recovery_enabled() || p.last_success != Some((wanted, each)) {
        return true;
    }
    if p.failures > FAILURES_TO_GIVE_UP {
        p.refused = Some((wanted, Instant::now()));
    } else {
        tracing::warn!("frame generation: retrying a previously working configuration on the next eligible frame");
    }
    false
}

/// What a player can try once `generator` is given up after failed
/// generations: for DLSS, whose failures are NGX's refusals, another model
/// or another generator. `folder_named` is as for [`models_place`];
/// `dlssg_version` gives what is said of the model's version
/// ([`dlssg_version`]), and is asked only for DLSS.
fn to_try(
    generator: Generator,
    folder_named: bool,
    dlssg_version: impl FnOnce() -> String,
) -> Option<String> {
    (generator == Generator::Dlss).then(|| {
        format!(
            "another version of nvngx_dlssg.dll in {} ({}), or another generator: \
             XIAOHU_FRAME_GENERATOR=fsr or mvfg, or the layer's menu (with none named, FSR takes over where it \
             can)",
            models_place(folder_named),
            dlssg_version()
        )
    })
}

#[cfg(test)]
mod give_up_tests {
    use super::{
        FAILURES_TO_GIVE_UP, Generator, failures_in_a_row, give_up_line, gives_up,
        refused_at_any_size, result_text, to_try,
    };

    #[test]
    fn dlss_is_given_up_only_where_ngx_refuses_the_feature_at_any_size() {
        for (result, name) in [
            (0xBAD0_0001, "FeatureNotSupported"),
            (0xBAD0_0004, "FeatureNotFound"),
        ] {
            assert!(refused_at_any_size(result), "{name}");
            assert!(
                result_text(result).contains(&format!("({name}: ")),
                "{name}"
            );
        }
        // A success, and refusals of a picture's size, format or memory.
        for result in [0x1, 0xBAD0_0000, 0xBAD0_0005, 0xBAD0_000D, 0xBAD0_000E] {
            assert!(!refused_at_any_size(result), "{}", result_text(result));
        }
    }

    #[test]
    fn a_generator_is_given_up_at_the_eighth_failure_in_a_row() {
        assert_eq!(FAILURES_TO_GIVE_UP, 8);
        assert!((0..8).all(|failures| !gives_up(failures)));
        assert!(gives_up(8) && gives_up(9));
    }

    #[test]
    fn the_reason_names_the_count_and_the_last_failure() {
        let why =
            failures_in_a_row("an evaluation returned 0xbad00005 (InvalidParameter: a parameter)");
        assert_eq!(
            why,
            "8 generations failed in a row, the last: an evaluation returned 0xbad00005 (InvalidParameter: a parameter)"
        );
    }

    #[test]
    fn what_to_try_is_said_for_dlss_with_the_models_version_and_the_other_generators() {
        let said = to_try(Generator::Dlss, true, || {
            "the nvngx_dlssg.dll loaded is version 310.2.1.0".to_owned()
        })
        .expect("advice");
        assert!(
            said.starts_with(
                "another version of nvngx_dlssg.dll in the model folder XIAOHU_DLSS_PATH (the nvngx_dlssg.dll loaded \
                 is version 310.2.1.0), or another generator"
            ),
            "{said}"
        );
        assert!(
            said.contains("with none named, FSR takes over where it can"),
            "{said}"
        );
        assert!(
            said.contains("XIAOHU_FRAME_GENERATOR=fsr or mvfg"),
            "{said}"
        );
    }

    #[test]
    fn without_a_model_folder_what_to_try_names_the_programs_own() {
        let said = to_try(Generator::Dlss, false, || {
            "its version is not known".to_owned()
        })
        .expect("advice");
        assert!(
            said.starts_with(
                "another version of nvngx_dlssg.dll in victory.exe's folder, as XIAOHU_DLSS_PATH names no model folder (its \
                 version is not known), or another generator"
            ),
            "{said}"
        );
    }

    #[test]
    fn nothing_to_try_is_said_for_the_other_generators_and_no_file_is_read() {
        for generator in [Generator::Fsr, Generator::Mvfg] {
            assert_eq!(
                to_try(generator, true, || panic!("the version was asked for")),
                None,
                "{generator:?}"
            );
        }
    }

    #[test]
    fn the_line_says_the_generator_why_and_what_follows() {
        assert_eq!(
            give_up_line(Generator::Fsr, "no fence", false, None),
            "FSR frame generation is off for the rest of the run: no fence; the other generator takes over where it can"
        );
        assert_eq!(
            give_up_line(Generator::Dlss, "no fence", true, None),
            "DLSS frame generation is off for the rest of the run: no fence; the title's frames are presented as they are"
        );
    }

    #[test]
    fn what_to_try_is_on_a_second_indented_line() {
        let line = give_up_line(
            Generator::Dlss,
            "8 failed, the last: 0xbad00005",
            true,
            Some("another model"),
        );
        let lines: Vec<&str> = line.lines().collect();
        assert_eq!(lines.len(), 2, "{line}");
        assert!(
            lines[0].contains("0xbad00005") && lines[0].ends_with("presented as they are"),
            "{line}"
        );
        assert_eq!(lines[1], "  to try: another model");
    }
}

/// Inputs gathered so far are let go: no present takes them.
fn forget_inputs() {
    {
        let mut pending = held(&PENDING);
        pending.clear();
        PENDING_ANY.store(false, Relaxed);
    }
    *held(&SUBMITTED) = None;
    let sets = {
        let mut pool = held(&COPIES);
        COPY_OWNED.store(false, Relaxed);
        pool.forget()
    };
    for (copies, release) in sets {
        let_go_copies(copies, release);
    }
    {
        let mut ring = held(&RING);
        ring.slots.clear();
        ring.next = 0;
    }
}

/// Turns frame generation off (or polls a retained presenting side that failed
/// to drain earlier). Holds `SWAP_PRESENT` only while taking the presenter and
/// presenting any catch-up `Shown::Kept`, then waits outside both locks and
/// restores the presenter on incomplete drain so nothing bypasses its fence.
/// Returns `Ok(())` when no previous presenting side remains in flight.
fn drain_off<const MODS: bool>(host: &Host, current: u32) -> Result<(), ()> {
    if current != 0 {
        disable_midframe();
    }
    let taken = {
        let _swap = held(&SWAP_PRESENT);
        let (late, taken) = {
            let mut presenting = held(&PRESENTING);
            let mut late = None;
            let taken = presenting.take().map(|mut p| {
                if current != 0 {
                    late = p.record_catch_up::<MODS>(host);
                }
                p
            });
            (late, taken)
        };
        if let Some((sc, title_frame)) = late {
            present_swap_chain(
                host,
                &sc,
                crate::present_trace::PresentMeta::ngx_fg_catchup(title_frame),
                None,
                PresentFrom::Title,
            );
        }
        taken
    };
    if current != 0 {
        forget_inputs();
        disable_midframe();
        GENERATED_EACH.store(0, Relaxed);
        RUNNING.store(0, Relaxed);
        tracing::info!("frame generation: off; the title's frames are presented as they are");
    }
    let Some(mut p) = taken else {
        RETAINED_OFF.store(false, Release);
        notify_pacer();
        return Ok(());
    };
    if p.wait() != Drained::Reached {
        *held(&PRESENTING) = Some(p);
        RETAINED_OFF.store(true, Release);
        notify_pacer();
        return Err(());
    }
    RETAINED_OFF.store(false, Release);
    p.land();
    drop(p);
    notify_pacer();
    Ok(())
}

/// Cooldown before retrying a transient `make_feature` failure (permanent
/// hardware/driver refusals call [`give_up`] immediately).
const REFUSED_RETRY_AFTER: Duration = Duration::from_secs(5);

fn refused_cooldown_active(refused: Option<(Made, Instant)>, wanted: Made, now: Instant) -> bool {
    refused.is_some_and(|(made, at)| made == wanted && now.saturating_duration_since(at) < REFUSED_RETRY_AFTER)
}

/// Takes up `wanted` (`wanted > 0`), the generator and count asked for, at this
/// present of the title's where they are not the ones in use; returns the count
/// in use after.
fn switch_on<const MODS: bool>(
    presenting: &mut Option<Presenting>,
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    window: ([u32; 2], DXGI_FORMAT),
    (generator, wanted): (Generator, u32),
) -> u32 {
    let _ = recovery_enabled();
    let current = generated_each();
    if wanted == current && running() == Some(generator) {
        return current;
    }
    match presenting {
        Some(p) => {
            p.anchor = None;
            p.copy_spacing = None;
            p.anew = true;
            p.earlier = None;
            p.failures = 0;
            p.refused = None;
            p.vram_paused = false;
            p.vram_low_streak = 0;
            disable_midframe();
            p.mid.reset_for_mode_switch();
            p.even_show.reset();
        }
        None => {
            // Of frames before it was on, and maybe of one long before.
            forget_inputs();
            disable_midframe();
            let made = match Presenting::new(host, swap_chain, window) {
                Ok(made) => made,
                Err(error) => {
                    give_up(generator, format_args!("could not create the picture fence: {error}"), || None);
                    return 0;
                }
            };
            *presenting = Some(made);
            static PACER: Once = Once::new();
            PACER.call_once(|| {
                let _ = std::thread::Builder::new().name("xiaohu-frame-pacer".into()).spawn(pacer::<MODS>);
            });
        }
    }
    GENERATED_EACH.store(wanted, Relaxed);
    RUNNING.store(generator.index() as u32 + 1, Relaxed);
    tracing::info!(
        generated_each = wanted,
        "{} frame generation: on, {wanted} generated to each frame of the title ({}x)",
        generator.name(),
        wanted + 1
    );
    wanted
}

/// Steps aside for the current frame, drops `PRESENTING`, drains any pending
/// `Shown::Kept` under `SWAP_PRESENT` -> `PRESENTING`, and waits on
/// `SWAP_PRESENT` so any in-flight `pacer` `swap_chain.Present()` completes
/// before the caller presents the title's own frame.
fn step_aside<const MODS: bool>(
    mut presenting: MutexGuard<'static, Option<Presenting>>,
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    counter: &AtomicU64,
) -> bool {
    disable_midframe();
    let mut need_drain = false;
    if let Some(p) = presenting.as_mut() {
        counter.fetch_add(1, Relaxed);
        p.anew = true;
        p.earlier = None;
        p.copy_spacing = None;
        p.even_show.reset();
        p.fsr_kept_due = None;
        need_drain = !p.waiting.is_empty();
    }
    drop(presenting);
    let _swap = held(&SWAP_PRESENT);
    if need_drain {
        let late_swap = {
            let mut g = held(&PRESENTING);
            g.as_mut().and_then(|p| {
                if p.swap_chain != *swap_chain {
                    p.swap_chain = swap_chain.clone();
                }
                p.record_catch_up::<MODS>(host)
            })
        };
        if let Some((sc, title_frame)) = late_swap {
            present_swap_chain(
                host,
                &sc,
                crate::present_trace::PresentMeta::ngx_fg_catchup(title_frame),
                None,
                PresentFrom::Title,
            );
        }
        notify_pacer();
    }
    false
}

/// The title presents `shown` (a title texture's host copy of `size`)
/// with the planes `over` it, in a window of `window`; `format` is the
/// swap chain's, which fits `shown`. True: its picture is shown by us,
/// after the frames generated before it. False: the caller presents it as
/// it always did (`plain`: it has to, the frame is read back at once), and
/// nothing of ours waits to be shown.
#[allow(clippy::too_many_arguments)]
pub(crate) fn present<const MODS: bool>(
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    shown: &crate::resource::HostTexture,
    over: &[Over],
    size: [u32; 2],
    window: [u32; 2],
    format: DXGI_FORMAT,
    plain: bool,
    admitted_target: Option<(Generator, u32)>,
    title_frame: u64,
    hudless: Option<ID3D12Resource>,
    reflex: &mut Presentation<'_>,
    pending_capture: &mut Option<crate::capture::PendingFgCapture>,
) -> bool {
    // The frame's colour without the interface: this present's texture joins the
    // ring of textures the title presents, and the first copy submitted for it
    // since its last present, if any, is it (`crate::hudless`). Consumed
    // here whether or not this frame is generated: a copy of an earlier
    // frame's composite is never taken for a later one's.
    let min_fps_changed = observe_min_fps_present(asked() > 0 && crate::dlss::on());
    let mut target = if min_fps_changed { wanted() } else { admitted_target.unwrap_or_else(wanted) };
    if min_fps_paused() {
        target.1 = 0;
    }
    let current = generated_each();
    if target.1 == 0 && current == 0 && !RETAINED_OFF.load(Acquire) {
        // Off, and nothing of ours is left.
        return false;
    }
    #[cfg(not(feature = "diagnostics"))]
    maybe_log_periodic_summary();
    maybe_log_even_show_stats();
    let _zone = xiaohu_tracy::zone!("frame generation: present");
    if target.1 == 0 || current == 0 {
        // While off the slot can still own a previous generation whose drain
        // timed out. Poll it on both stay-off and re-enable presents.
        if drain_off::<MODS>(host, current).is_err() || target.1 == 0 {
            return false;
        }
        // Do not activate frame generation until native Reflex low-latency
        // mode has been restored from any feed/CPU-pause suspension.
        if !crate::reflex::ensure_native_low_latency() {
            return false;
        }
    }
    let wait = crate::framewaits::present_part(crate::framewaits::PresentPart::TitleLockWait);
    let mut presenting = held(&PRESENTING);
    drop(wait);
    let each = switch_on::<MODS>(&mut presenting, host, swap_chain, (window, format), target);
    if each == 0 {
        drop(presenting);
        let _swap = held(&SWAP_PRESENT);
        return false;
    }
    let even_pace = fence_spacing_enabled() || even_pace_enabled();
    let need_late_kept = if even_pace {
        // In even-pace mode, allow up to 1 prior batch to finish on `pacer`
        // without touching `SWAP_PRESENT`; only drain if `pacer` fell >= 2 full
        // title frames behind (e.g. an OS drag/stall).
        presenting
            .as_mut()
            .is_some_and(Presenting::trim_old_batches_needs_drain)
    } else {
        // Legacy mode: drain any stale generated pictures and catch up `Kept`
        // before overwriting the single `Pictures` buffer.
        presenting
            .as_mut()
            .is_some_and(Presenting::drop_pending_generated)
    };
    if need_late_kept {
        drop(presenting);
        let _swap = held(&SWAP_PRESENT);
        let late_swap = {
            let mut g = held(&PRESENTING);
            g.as_mut().and_then(|p| {
                if p.swap_chain != *swap_chain {
                    p.swap_chain = swap_chain.clone();
                }
                p.record_catch_up::<MODS>(host)
            })
        };
        if let Some((sc, title_frame)) = late_swap {
            present_swap_chain(
                host,
                &sc,
                crate::present_trace::PresentMeta::ngx_fg_catchup(title_frame),
                None,
                PresentFrom::Title,
            );
        }
        drop(_swap);
        let wait = crate::framewaits::present_part(crate::framewaits::PresentPart::TitleLockWait);
        presenting = held(&PRESENTING);
        drop(wait);
    }
    let generator = target.0;
    let Some(p) = presenting.as_mut() else {
        drop(presenting);
        let _swap = held(&SWAP_PRESENT);
        return false;
    };
    if p.swap_chain != *swap_chain {
        p.swap_chain = swap_chain.clone();
        p.copy_spacing = None;
        p.even_show.reset();
    }
    // (A frame that steps aside below records no list of ours.)
    p.land();
    p.window = (window, format);
    TITLE_FRAMES.fetch_add(1, Relaxed);
    let now = Instant::now();
    if let Some(last) = p.last.replace(now) {
        p.step = now.duration_since(last);
        #[cfg(feature = "diagnostics")]
        if p.step <= Duration::from_millis(100) {
            p.long_interval_reported = false;
        }
        // Hitch-clamped EWMA keeps `p.interval` smooth across isolated hitches
        // and bimodal alternating frames without snapping in a limit cycle.
        p.interval = p.interval_filter.push(p.step);
    }
    let inputs = held(&SUBMITTED).take();
    if plain {
        return step_aside::<MODS>(presenting, host, swap_chain, &STEPPED_ASIDE);
    }
    let Some(inputs) = inputs else {
        return step_aside::<MODS>(presenting, host, swap_chain, &NO_INPUTS);
    };
    if should_check_input_sizes(generator, crate::ffx::safe_switch())
        && !input_sizes_fit(inputs.render, inputs.vectors_size, inputs.copies.made_for)
    {
        return step_aside::<MODS>(presenting, host, swap_chain, &NO_INPUTS);
    }
    let Some(view) = inputs.camera.as_ref().and_then(|camera| View::of(camera, &inputs)) else {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(
                camera = ?inputs.camera,
                planes = ?inputs.planes,
                fov = inputs.fov,
                "frame generation: the title's viewport record is not the camera of its upscaler dispatch (no \
                 record, axes not of length one and at right angles, or other planes or field of view); such frames \
                 are presented as they are (said once; counted)"
            );
        }
        return step_aside::<MODS>(presenting, host, swap_chain, &NO_CAMERA);
    };
    {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::debug!(
                camera = ?inputs.camera,
                render = format_args!("{}x{}", inputs.render[0], inputs.render[1]),
                motion_vectors = format_args!("{}x{} scale {} {}", inputs.vectors_size[0], inputs.vectors_size[1], inputs.vectors_scale[0], inputs.vectors_scale[1]),
                jitter = format_args!("{} {}", inputs.jitter[0], inputs.jitter[1]),
                depth_inverted = inputs.depth_inverted,
                picture = format_args!("{}x{} format {}", size[0], size[1], format.0),
                window = format_args!("{}x{}", window[0], window[1]),
                planes_over = over.len(),
                "frame generation: the first frame with inputs"
            );
        }
    }
    let failed = &FAILED[generator.index()];
    let picture = (size[0], size[1], format.0);
    let wanted = Made {
        generator,
        picture,
        render: generator.input_size(inputs.render, inputs.vectors_size),
        flags: match generator {
            Generator::Dlss | Generator::Mvfg => 0,
            Generator::Fsr => {
                crate::fsrfg::flags(inputs.depth_inverted, inputs.vectors_jittered, inputs.vectors_at_output, format)
            }
        },
    };
    // With no prior refusal the cooldown predicate is always false.
    // A pending refusal still samples its deadline here, after landing.
    if (p.refused.is_some() || !crate::perf_flags::fg_skip_unused_clock()) && refused_cooldown_active(p.refused, wanted, Instant::now()) {
        return step_aside::<MODS>(presenting, host, swap_chain, failed);
    }
    // Opt-in / <8.5 GiB FG VRAM headroom guard (`VICTORY_FG_VRAM_HEADROOM_MB` > 0):
    // checks DXGI local VRAM before allocating new FG textures / features, and
    // debounces steady-state pressure (3 consecutive samples < 64 MiB free).
    let headroom_bytes = fg_vram_headroom_bytes(generator);
    if headroom_bytes > 0 {
        let needs_feature = p.feature.as_ref().is_none_or(|f| f.made_for != wanted);
        let over_key: Vec<_> = over.iter().map(|plane| describe(&plane.0.texture).1).collect();
        let needs_pictures = !p.has_free_pictures(picture, each as usize, &over_key);
        let needs_alloc = needs_feature || needs_pictures;
        let sample_now = needs_alloc || p.vram_paused || p.vram_sample_tick == 0;
        p.vram_sample_tick = (p.vram_sample_tick + 1) % VRAM_SAMPLE_INTERVAL;
        if sample_now && let Some([budget, usage, _, _]) = host.video_memory() {
            let blocked = if needs_alloc {
                !vram_allows_fg_alloc(budget, usage, headroom_bytes)
            } else {
                vram_steady_guard_step(p.vram_paused, &mut p.vram_low_streak, budget, usage, headroom_bytes)
            };
            if blocked {
                if !needs_alloc {
                    p.vram_paused = true;
                }
                let msg = format!(
                    "frame generation VRAM headroom guard: free {} MiB < {} MiB headroom (usage {} / budget {} MiB); \
                     stepping aside to prevent OOM",
                    budget.saturating_sub(usage) >> 20,
                    headroom_bytes >> 20,
                    usage >> 20,
                    budget >> 20,
                );
                if let Some(times) = crate::dlss::log_repeat("dlssfg: vram headroom guard") {
                    if times == 1 {
                        tracing::warn!("{msg}");
                    } else {
                        tracing::warn!("{msg} (said {times} times so far)");
                    }
                }
                return step_aside::<MODS>(presenting, host, swap_chain, &VRAM_GUARDED);
            } else if p.vram_paused {
                p.vram_paused = false;
                p.vram_low_streak = 0;
                tracing::info!(
                    free_mb = budget.saturating_sub(usage) >> 20,
                    headroom_mb = headroom_bytes >> 20,
                    "frame generation VRAM headroom recovered; resuming"
                );
            }
        }
    }
    let Some(pictures) = p.pictures_for(size, format, each as usize, over, even_pace) else {
        // No card memory for them now, as a new resolution or a save that
        // loads can leave it for a moment: tried again after the cooldown a
        // refused feature has. (Counted as failures of the generator, eight
        // frames of it turned frame generation off for the run.)
        p.refused = Some((wanted, Instant::now()));
        if let Some(times) = crate::dlss::log_repeat("dlssfg: no textures for the generated frames") {
            tracing::warn!(
                times,
                size = format_args!("{}x{}", size[0], size[1]),
                "frame generation: no textures for the generated frames; the title's frames are shown as they are, tried \
                 again in {} s",
                REFUSED_RETRY_AFTER.as_secs()
            );
        }
        return step_aside::<MODS>(presenting, host, swap_chain, failed);
    };
    if MODS {
        pictures.title_frame.store(title_frame, Relaxed);
    }
    let anew = crate::mvfg::starts_anew(p.anew, inputs.reset, p.earlier.is_some());
    let mut dlss_history = p.dlss_history;
    let decision = frame_reset(generator, &mut dlss_history, now, anew);
    let reset = decision.0;
    let earlier = if reset { view } else { p.earlier.unwrap_or(view) };
    {
        let mut warp_slot = held(&pictures.warp);
        *warp_slot = if crate::framewarp::asked() {
            Some(crate::framewarp::FgWarpBatch {
                serial: crate::framewarp::next_serial(),
                copies: inputs.copies.clone(),
                earlier_to_world: earlier.to_world,
                current: crate::framewarp::DrawnCamera {
                    render: inputs.render,
                    depth_inverted: inputs.depth_inverted,
                    reset,
                    to_world: view.to_world,
                    to_clip: view.to_clip,
                },
                each,
                stamped_cum: crate::framewarp::current_present_stamp(),
            })
        } else {
            None
        };
    }
    let existing_is_fsr = p.feature.as_ref().is_some_and(|f| matches!(f.of, Of::Fsr(_)));
    let existing_matches = p.feature.as_ref().is_some_and(|f| f.made_for == wanted);
    if should_release_fsr_feature_before_make(
        crate::ffx::safe_switch(),
        wanted.generator,
        existing_is_fsr,
        existing_matches,
    ) {
        if p.wait() != Drained::Reached {
            tracing::warn!(
                "FSR safe switch: timed out draining GPU before replacing FSR FG context; stepping aside"
            );
            return step_aside::<MODS>(presenting, host, swap_chain, failed);
        }
        p.land();
        p.retiring.clear();
        drop(p.feature.take());
        let releases = FSR_SWITCH_RELEASES.fetch_add(1, Relaxed) + 1;
        tracing::info!(
            releases,
            render = format_args!("{}x{}", wanted.render[0], wanted.render[1]),
            "FSR frame generation: released old context after GPU drain before recreate (XIAOHU_FSR_SAFE_SWITCH)"
        );
    }
    let mut feature = p.feature.clone().filter(|f| f.made_for == wanted);
    let mut made = None;
    // Why the generation failed, if it did.
    let mut failure: Option<String> = None;
    let mut eval_invalid_param = false;
    let swap_chain_raw = p.swap_chain.as_raw();
    let frame_ms = p.step.as_secs_f32() * 1000.0;
    #[cfg(feature = "diagnostics")]
    if let Some(gap) = SHOWN_GAP.take_gap_if_unreported(now, Duration::from_millis(100)) {
        tracing::info!(
            shown_gap_ms = gap.as_secs_f32() * 1000.0,
            frame_ms,
            reset,
            anew = p.anew,
            inputs_reset = inputs.reset,
            has_earlier = p.earlier.is_some(),
            "frame generation: first dispatch after a gap in shown generated pictures"
        );
    }
    #[cfg(feature = "diagnostics")]
    if p.step > Duration::from_millis(100) && !p.long_interval_reported {
        tracing::info!(
            frame_ms,
            reset,
            anew = p.anew,
            inputs_reset = inputs.reset,
            has_earlier = p.earlier.is_some(),
            "frame generation: long present interval before generation"
        );
        p.long_interval_reported = true;
    }
    // The colour without the interface is only wanted where the interface is no
    // plane of the present ([`crate::hudless`]).
    let hudless = if over.is_empty() { hudless } else { None };
    // Title's main rendering lists have been submitted; mark end of frame
    // rendering for Anti-Lag 2 before dispatching frame generation or presents
    // (matches `ffx_antilag2_dx12.h` and AMD's Cauldron2 sample).
    crate::antilag2::mark_end_of_frame_rendering();
    let mut replaced_history = None;
    // MVFG's descriptor tables free beside those lists of ours not yet run
    // still name (`crate::mvfg::Ledger`), and those this list takes.
    // SAFETY: our fence.
    let tables_in_use = p.mvfg_tables.in_use(unsafe { p.fence.GetCompletedValue() });
    let mut tables_taken = 0u32;
    let mut tables_full = false;
    let ran = p.run(host, CARD_KEPT, |list, zones| {
        if feature.is_none() {
            made = Some(make_feature(list, wanted).map(Arc::new));
            feature = made.clone().flatten();
        }
        // SAFETY: an open list of ours; the title's textures, read where
        // the layouts they have hold a copy's read or bracketed to where
        // one does (`crate::barriers::bracket`); our pictures and copies in
        // their states of rest, which they are left in.
        unsafe {
            let (mut read, mut unread) = crate::barriers::bracket(shown, crate::barriers::ACCESS_COPY_SOURCE);
            for plane in over {
                let (there, from) = crate::barriers::bracket(plane.0, crate::barriers::ACCESS_COPY_SOURCE);
                read.extend(there);
                unread.extend(from);
            }
            crate::barriers::record_textures(list, &read);
            list.ResourceBarrier(&[transition(&pictures.kept, PICTURE_REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
            list.CopyResource(&pictures.kept, &shown.texture);
            for ((ours, _), plane) in pictures.over.iter().zip(over) {
                list.ResourceBarrier(&[transition(ours, OVER_REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
                list.CopyResource(ours, &plane.0.texture);
                list.ResourceBarrier(&[transition(ours, D3D12_RESOURCE_STATE_COPY_DEST, OVER_REST)]);
            }
            crate::barriers::record_textures(list, &unread);
            list.ResourceBarrier(&[transition(
                &pictures.kept,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            )]);
            if let Some(feature) = &feature {
                let to_write: Vec<_> = pictures
                    .generated
                    .iter()
                    .map(|g| transition(g, PICTURE_REST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS))
                    .collect();
                list.ResourceBarrier(&to_write);
                // The colour without the interface, read by the evaluation
                // (ours, a copy's destination at rest).
                if let Some(hudless) = &hudless {
                    list.ResourceBarrier(&[transition(
                        hudless,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                    )]);
                }
                zones.mark(list, feature.made_for.generator.card_name());
                match &feature.of {
                    Of::Ngx(ngx) => {
                        let (clip_to_earlier, earlier_to_clip) = if reset || !camera_reprojection_enabled() {
                            (IDENTITY_F32, IDENTITY_F32)
                        } else {
                            (
                                finite_or_identity(single(&view.clip_to_clip_of(&earlier))),
                                finite_or_identity(single(&earlier.clip_to_clip_of(&view))),
                            )
                        };
                        let evaluation = Evaluation {
                            feature: ngx,
                            pictures: &pictures,
                            inputs: &inputs,
                            view: &view,
                            clip_to_earlier,
                            earlier_to_clip,
                            reset: decision,
                            count: each,
                            hudless: hudless.as_ref(),
                        };
                        for index in 1..=each {
                            let result = evaluate(list, &evaluation, index);
                            if !succeeded(result) {
                                eval_invalid_param = result == NGX_INVALID_PARAMETER;
                                failure = Some(evaluation_failure(result));
                                break;
                            }
                        }
                    }
                    Of::Fsr(context) => {
                        let [right, up, forward, position] = view.axes();
                        let frame = crate::fsrfg::Frame {
                            swap_chain: swap_chain_raw,
                            depth: &inputs.copies.depth,
                            vectors: &inputs.copies.vectors,
                            picture: &pictures.kept,
                            output: &pictures.generated[0],
                            size,
                            format,
                            render: inputs.render,
                            jitter: inputs.jitter,
                            vectors_scale: inputs.vectors_scale,
                            planes: inputs.planes,
                            fov: inputs.fov,
                            frame_ms,
                            reset,
                            position,
                            up,
                            right,
                            forward,
                            hudless: hudless.as_ref(),
                        };
                        failure = context.generate(list, &frame).err();
                    }
                    Of::Mvfg(context) => {
                        let pick = crate::mvfg::pick(tables_in_use, pictures.generated.len(), false);
                        if pick == crate::mvfg::Pick::Full {
                            tables_full = true;
                        } else {
                            tables_taken = pick.tables();
                            let frame = crate::mvfg::Frame {
                                depth: &inputs.copies.depth,
                                vectors: &inputs.copies.vectors,
                                picture: &pictures.kept,
                                outputs: &pictures.generated,
                                size,
                                format,
                                render: feature.made_for.render,
                                depth_size: inputs.render,
                                vectors_scale: inputs.vectors_scale,
                                planes: inputs.planes,
                                depth_inverted: inputs.depth_inverted,
                                reset,
                                bare: pick.bare(),
                            };
                            match context.generate(list, &frame) {
                                Ok(old) => replaced_history = old,
                                Err(why) => failure = Some(why),
                            }
                        }
                    }
                }
                let to_show: Vec<_> = pictures
                    .generated
                    .iter()
                    .map(|g| transition(g, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, PICTURE_REST))
                    .collect();
                list.ResourceBarrier(&to_show);
                if let Some(hudless) = &hudless {
                    list.ResourceBarrier(&[transition(
                        hudless,
                        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                    )]);
                }
            }
            list.ResourceBarrier(&[transition(&pictures.kept, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, PICTURE_REST)]);
        }
        Some(crate::reflex::FrameWork::Start(reflex))
    });
    if ran {
        let sent = p.sent;
        p.mvfg_tables.hold(sent, tables_taken);
    }
    // What the list names, until it has run.
    p.retire(Box::new((pictures.clone(), inputs.copies.clone(), feature.clone(), hudless.clone())));
    // Earlier lists can still name these even though the same MVFG context now owns new copies.
    if let Some(old) = replaced_history {
        p.retire(Box::new(old));
    }
    match made {
        Some(Some(new)) => {
            p.refused = None;
            if let Of::Mvfg(context) = &new.of {
                let [w, h] = new.made_for.render;
                tracing::info!(
                    picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
                    render = format_args!("{w}x{h}"),
                    card_memory_mb = context.memory() / (1 << 20),
                    generated_each = generated_each(),
                    "MVFG frame generation: context made"
                );
            }
            if let Some(old) = p.feature.replace(new) {
                p.retire(Box::new(old));
            }
        }
        Some(None) => p.refused = Some((wanted, Instant::now())),
        None => {}
    }
    if !ran {
        // Nothing of ours ran: the caller's copy shows the frame.
        give_up(
            generator,
            format_args!("a list of ours did not run"),
            || None,
        );
        return step_aside::<MODS>(presenting, host, swap_chain, failed);
    }
    *held(&pictures.capture) = pending_capture.take();
    let eval_ok = feature.is_some() && failure.is_none() && !tables_full;
    if tables_full && failure.is_none() {
        // Not a failure: the lists before this one have not run yet, and
        // their descriptor tables are not rewritten. The title's picture
        // is shown, and the next generation starts anew.
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(
                "MVFG frame generation: earlier lists of ours have not run; a frame is shown without generated ones (said once)"
            );
        }
        // Like every other path that shows no generated frame: midframe
        // counting does not run on across the skipped frame.
        disable_midframe();
        crate::mvfg::skipped(&mut p.anew, &mut p.earlier);
    } else if !eval_ok {
        failed.fetch_add(1, Relaxed);
        if let Some(why) = failure {
            if eval_invalid_param {
                warn_if_dlss_version_mismatch();
            }
            static SAID: [AtomicBool; 3] = [AtomicBool::new(false), AtomicBool::new(false), AtomicBool::new(false)];
            if !SAID[generator.index()].swap(true, Relaxed) {
                tracing::error!(
                    "{} frame generation: {why}; the frame is presented as it is (said once; counted)",
                    generator.name()
                );
            }
            if terminal_frame_failure(p, wanted, each) {
                give_up(
                    generator,
                    format_args!("{}", failures_in_a_row(&why)),
                    || {
                        to_try(
                            generator,
                            crate::dlss::model_folder().is_some(),
                            dlssg_version,
                        )
                    },
                );
            }
        }
        // The title's picture is in ours: shown from there, once.
        crate::mvfg::skipped(&mut p.anew, &mut p.earlier);
    } else {
        p.failures = 0;
        p.last_success = Some((wanted, each));
        p.anew = false;
        p.earlier = Some(view);
        p.dlss_history = dlss_history;
        RESETS.fetch_add(u64::from(reset), Relaxed);
        GENERATED[generator.index()].fetch_add(u64::from(each), Relaxed);
    }
    // The warning about generated frames larger than the window looks at every generated frame,
    // in both pacing modes (the even-pace branch below returns early).
    if eval_ok {
        crate::host::frames_generated();
    }
    let interval = p.interval;
    let use_even_show = even_show_enabled() && !fence_spacing_enabled() && !midframe_on(host);
    let use_fsr_kept_timer =
        crate::perf_flags::fsr_kept_timer() && generator == Generator::Fsr && each == 1 && !use_even_show && !midframe_on(host);
    if !eval_ok || !use_fsr_kept_timer {
        p.fsr_kept_due = None;
    }
    if !eval_ok {
        p.even_show.reset();
    }
    if even_pace {
        // Route all swap-chain presents through `pacer` so a VRR/G-SYNC driver
        // wait inside `swap_chain.Present()` never stalls the title's submit
        // thread into a short/long period-2 limit cycle.
        let base = Instant::now();
        let batch_id = p.next_batch_id;
        p.next_batch_id = p.next_batch_id.wrapping_add(1).max(1);
        let step = interval / (each + 1);
        if eval_ok {
            if use_even_show && each == 1 {
                // Disarm any stale list target from the prior frame and flush any
                // un-injected older `Kept` immediately ahead of `Gen(0)`.
                even_show_disarm();
                p.even_show.armed_epoch = 0;
                p.even_show.armed_batch_id = 0;
                for w in &mut p.waiting {
                    if w.shown == Shown::Kept && w.at > base {
                        w.at = base;
                    }
                }
            }
            let kept_delay = if use_even_show && each == 1 {
                let med_lists = p.even_show.median_lists().unwrap_or(0);
                let target_list = p.even_show.plan_inject_target().unwrap_or(0) as u32;
                let locked = p.even_show.is_locked();
                if host.even_show_host_can_inject() && p.even_show.will_inject(each, p.step) {
                    // Sub-list boundary injection will submit `Kept` at `target_list`;
                    // keep a safety deadline on `pacer` so pauses never stall `Kept`.
                    let safety = p.even_show.safety_delay(interval);
                    record_even_show_schedule(
                        Some(EvenShowDecision {
                            delay: safety,
                            wait_added_us: 0,
                            held: false,
                            pulled_earlier: false,
                        }),
                        p.even_show.bias_us,
                        p.even_show.median_us().unwrap_or(0),
                        p.even_show.split_bps as u32,
                        med_lists,
                        target_list,
                        locked,
                    );
                    safety
                } else {
                    match p.even_show.schedule_kept(each, interval, p.step) {
                        Some(dec) => {
                            record_even_show_schedule(
                                Some(dec),
                                p.even_show.bias_us,
                                p.even_show.median_us().unwrap_or(0),
                                p.even_show.split_bps as u32,
                                med_lists,
                                target_list,
                                locked,
                            );
                            dec.delay
                        }
                        None => {
                            record_even_show_schedule(
                                None,
                                p.even_show.bias_us,
                                p.even_show.median_us().unwrap_or(0),
                                p.even_show.split_bps as u32,
                                med_lists,
                                target_list,
                                locked,
                            );
                            step * each
                        }
                    }
                }
            } else {
                step * each
            };
            let kept_at = if use_fsr_kept_timer {
                let (due, lagged) = fsr_cadence_due(p.fsr_kept_due, base, step);
                p.fsr_kept_due = Some(due);
                FSR_TIMER_SCHEDULED.fetch_add(1, Relaxed);
                if lagged {
                    FSR_TIMER_LAG_ADJUSTED.fetch_add(1, Relaxed);
                }
                due
            } else {
                base + kept_delay
            };
            p.waiting.push_back(QueuedPicture {
                at: base,
                shown: Shown::Generated(0),
                pictures: pictures.clone(),
                batch_id,
                batch_base: base,
                interval,
                each,
                fsr_kept: false,
            });
            for k in 1..each {
                p.waiting.push_back(QueuedPicture {
                    at: base + step * k,
                    shown: Shown::Generated(k as usize),
                    pictures: pictures.clone(),
                    batch_id,
                    batch_base: base,
                    interval,
                    each,
                    fsr_kept: false,
                });
            }
            p.waiting.push_back(QueuedPicture {
                at: kept_at,
                shown: Shown::Kept,
                pictures,
                batch_id,
                batch_base: base,
                interval,
                each,
                fsr_kept: use_fsr_kept_timer,
            });
        } else {
            p.waiting.push_back(QueuedPicture {
                at: base,
                shown: Shown::Kept,
                pictures,
                batch_id,
                batch_base: base,
                interval,
                each,
                fsr_kept: false,
            });
        }
        drop(presenting);
        reflex.submitted();
        notify_pacer();
        return true;
    }
    drop(presenting);
    // Legacy mode (`XIAOHU_FG_EVEN_PACE=0`): record the immediate back-buffer
    // copy under `SWAP_PRESENT` -> `PRESENTING`, enqueue the remaining paced
    // frames, drop `PRESENTING`, then call `Present()` holding only
    // `SWAP_PRESENT`.
    let _swap = held(&SWAP_PRESENT);
    let to_present = {
        let wait = crate::framewaits::present_part(crate::framewaits::PresentPart::TitleLockWait);
        let mut presenting = held(&PRESENTING);
        drop(wait);
        presenting.as_mut().and_then(|p| {
            let first = if eval_ok { Shown::Generated(0) } else { Shown::Kept };
            let before = p.sent;
            let sc = p.record_show_from::<MODS>(host, &pictures, first, Some(reflex));
            if eval_ok {
                let sent = Instant::now();
                if midframe_on(host) {
                    let arm = p.sent > before && each == 1;
                    if arm {
                        p.mid.push_observe(p.sent, sent, true, false);
                    }
                    midframe_finish_frame(&MIDFRAME, &mut p.mid, each, arm);
                }
                let base = sent;
                let batch_id = p.next_batch_id;
                p.next_batch_id = p.next_batch_id.wrapping_add(1).max(1);
                let step = interval / (each + 1);
                let kept_delay = if use_even_show && each == 1 {
                    let med_lists = p.even_show.median_lists().unwrap_or(0);
                    let target_list = p.even_show.plan_inject_target().unwrap_or(0) as u32;
                    let locked = p.even_show.is_locked();
                    match p.even_show.schedule_kept(each, interval, p.step) {
                        Some(dec) => {
                            record_even_show_schedule(
                                Some(dec),
                                p.even_show.bias_us,
                                p.even_show.median_us().unwrap_or(0),
                                p.even_show.split_bps as u32,
                                med_lists,
                                target_list,
                                locked,
                            );
                            dec.delay
                        }
                        None => {
                            record_even_show_schedule(
                                None,
                                p.even_show.bias_us,
                                p.even_show.median_us().unwrap_or(0),
                                p.even_show.split_bps as u32,
                                med_lists,
                                target_list,
                                locked,
                            );
                            step * each
                        }
                    }
                } else {
                    step * each
                };
                if use_even_show && p.sent > before && each == 1 {
                    p.even_show.push_pending(EvenShowPending {
                        fence_value: p.sent,
                        sent_at: sent,
                        batch_id,
                        batch_base: base,
                        interval,
                        is_gen: true,
                        injected: false,
                    });
                }
                let kept_at = if use_fsr_kept_timer {
                    let (due, lagged) = fsr_cadence_due(p.fsr_kept_due, base, step);
                    p.fsr_kept_due = Some(due);
                    FSR_TIMER_SCHEDULED.fetch_add(1, Relaxed);
                    if lagged {
                        FSR_TIMER_LAG_ADJUSTED.fetch_add(1, Relaxed);
                    }
                    due
                } else {
                    base + kept_delay
                };
                for k in 1..each {
                    p.waiting.push_back(QueuedPicture {
                        at: base + step * k,
                        shown: Shown::Generated(k as usize),
                        pictures: pictures.clone(),
                        batch_id,
                        batch_base: base,
                        interval,
                        each,
                        fsr_kept: false,
                    });
                }
                p.waiting.push_back(QueuedPicture {
                    at: kept_at,
                    shown: Shown::Kept,
                    pictures: pictures.clone(),
                    batch_id,
                    batch_base: base,
                    interval,
                    each,
                    fsr_kept: use_fsr_kept_timer,
                });
                p.anchor = if !use_even_show && sc.is_some() && pace_made_enabled() {
                    Some(PaceAnchor {
                        fence_value: p.sent,
                        batch_id,
                        base,
                        sent,
                        interval,
                        each,
                    })
                } else {
                    None
                };
            } else {
                disable_midframe();
                p.anchor = None;
                p.even_show.reset();
            }
            sc.map(|sc| {
                (
                    sc,
                    crate::present_trace::PresentMeta::ngx_fg(
                        matches!(first, Shown::Generated(_)),
                        title_frame,
                    ),
                )
            })
        })
    };
    if let Some((sc, meta)) = to_present {
        present_swap_chain(host, &sc, meta, Some(reflex), PresentFrom::Title);
    }
    drop(_swap);
    if eval_ok {
        notify_pacer();
    }
    true
}

/// Count of FSR FG contexts proactively drained and destroyed before
/// recreation under `XIAOHU_FSR_SAFE_SWITCH`.
static FSR_SWITCH_RELEASES: AtomicU64 = AtomicU64::new(0);

/// Whether FSR frame generation is currently the active generator.
pub(crate) fn running_fsr() -> bool {
    running() == Some(Generator::Fsr)
}

/// Whether `present()` should verify that `inputs.copies` dimensions cover
/// `inputs.render` / `inputs.vectors_size` before dispatching frame generation.
#[inline]
fn should_check_input_sizes(generator: Generator, safe_switch: bool) -> bool {
    generator == Generator::Mvfg || (generator == Generator::Fsr && safe_switch)
}

/// Whether `present()` must drain the GPU and destroy the existing FSR FG
/// context before calling `make_feature` for a mismatched `wanted` shape so two
/// 4K FSR 4 ML FG contexts never coexist in VRAM and the old context is never
/// dropped on `xiaohu-frame-pacer`.
#[inline]
fn should_release_fsr_feature_before_make(
    safe_switch: bool,
    generator: Generator,
    existing_is_fsr: bool,
    existing_matches: bool,
) -> bool {
    safe_switch && generator == Generator::Fsr && existing_is_fsr && !existing_matches
}

/// The swap chain's buffers are about to be made again: nothing of ours
/// waits to be shown, and no list of ours that names a buffer still runs.
/// On timeout keep the chain and retry on the next title present.
pub(crate) fn before_resize() -> Option<()> {
    let Ok(mut drained) = take_for_resize() else {
        let _ = for_streamline(false);
        return None;
    };
    if let Some(p) = drained.as_mut() {
        p.fsr_kept_due = None;
    }
    *held(&PRESENTING) = drained;
    Some(())
}

/// Live FSR quality / render-size change teardown (`XIAOHU_FSR_SAFE_SWITCH`):
/// drains all in-flight FG GPU lists via [`take_for_resize`], then releases
/// retired objects, destroys any existing `Of::Fsr` frame-generation context
/// while the GPU is idle (preventing two simultaneous 4K FSR 4 ML FG contexts
/// and preventing `xiaohu-frame-pacer` teardown races), clears stale old-size
/// `InputCopies` (`forget_inputs`), and resets `p.failures`.
pub(crate) fn before_fsr_switch() -> Option<()> {
    let Ok(mut drained) = take_for_resize() else {
        tracing::warn!(
            "FSR safe switch: frame generation GPU drain timed out during quality switch"
        );
        let _ = for_streamline(false);
        return None;
    };
    let mut released_fg = false;
    if let Some(p) = drained.as_mut() {
        p.retiring.clear();
        if p.feature.as_ref().is_some_and(|f| matches!(f.of, Of::Fsr(_))) {
            drop(p.feature.take());
            p.failures = 0;
            released_fg = true;
        }
    }
    if released_fg {
        forget_inputs();
        let releases = FSR_SWITCH_RELEASES.fetch_add(1, Relaxed) + 1;
        tracing::info!(
            releases,
            "FSR frame generation: drained GPU, destroyed old context, and cleared stale input copies on quality switch (XIAOHU_FSR_SAFE_SWITCH)"
        );
    }
    *held(&PRESENTING) = drained;
    Some(())
}

/// Drain the pacer, then let the host disable any proxy while its UI
/// resources are still alive. DXGI needs the last flip-chain reference
/// released before another chain can be created on the same window. On
/// timeout keep the presenter and its proxy intact for another attempt.
pub(crate) fn before_swap_chain_recreate(disable_proxy: impl FnOnce()) -> Option<()> {
    let Ok(old) = take_for_resize() else {
        let _ = for_streamline(false);
        return None;
    };
    // Otherwise switch's unchanged-settings fast path skips reattachment.
    GENERATED_EACH.store(0, Relaxed);
    RUNNING.store(0, Relaxed);
    disable_proxy();
    if old.is_some() {
        forget_inputs();
    }
    drop(old);
    Some(())
}

/// The host serializes title presents with resize and retirement. Taking
/// the slot stops the pacer and midframe submissions while we wait without
/// holding PRESENTING. A timeout restores the old state for either path.
fn take_for_resize() -> Result<Option<Presenting>, ()> {
    disable_midframe();
    let taken = {
        let _swap = held(&SWAP_PRESENT);
        held(&PRESENTING).take()
    };
    let Some(mut p) = taken else {
        RETAINED_OFF.store(false, Release);
        return Ok(None);
    };
    disable_midframe();
    p.mid.observe.clear();
    p.even_show.reset();
    let dropped_gen = p
        .waiting
        .iter()
        .filter(|item| matches!(item.shown, Shown::Generated(_)))
        .count() as u64;
    DROPPED.fetch_add(p.waiting.len() as u64, Relaxed);
    p.waiting.clear();
    p.copy_spacing = None;
    p.anchor = None;
    p.anew = true;
    p.earlier = None;
    p.refused = None;
    let drained = p.wait();
    if dropped_gen > 0 {
        crate::frame::fg_telemetry::record_dropped_gen(
            crate::frame::current(),
            dropped_gen,
            "resize",
        );
    }
    notify_pacer();
    if drained != Drained::Reached {
        *held(&PRESENTING) = Some(p);
        return Err(());
    }
    RETAINED_OFF.store(false, Release);
    p.land();
    Ok(Some(p))
}

#[cfg(test)]
pub(crate) mod recreate_test {
    use super::*;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;

    fn test_inputs(host: &Host, width: u32, height: u32, reset: bool) -> Inputs {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(width),
            Height: height,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_NONE,
            ..Default::default()
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let make = || -> ID3D12Resource {
            let mut out: Option<ID3D12Resource> = None;
            // SAFETY: plain test texture allocation on a live device.
            unsafe {
                host.device
                    .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, INPUT_REST, None, &mut out)
            }
            .expect("test input texture");
            out.expect("test input resource")
        };
        let key = (u64::from(width), height, DXGI_FORMAT_R8G8B8A8_UNORM.0);
        let bytes = texture_alloc_bytes(&desc).saturating_add(texture_alloc_bytes(&desc));
        Inputs {
            copies: Arc::new(InputCopies { depth: make(), vectors: make(), made_for: [key, key], bytes }),
            slot: 0,
            render: [width, height],
            vectors_size: [width, height],
            vectors_scale: [1.0, 1.0],
            jitter: [0.0, 0.0],
            reset,
            planes: [0.1, 1000.0],
            fov: 1.0,
            depth_inverted: true,
            vectors_jittered: false,
            vectors_at_output: false,
            camera: Some(Camera {
                matrix: [
                    [1.0, 0.0, 0.0, 0.0],
                    [0.0, 1.0, 0.0, 0.0],
                    [0.0, 0.0, 1.0, 0.0],
                    [0.0, 0.0, 0.0, 1.0],
                ],
                near: 0.1,
                far: 1000.0,
                fov_degrees: 60.0,
                aspect: 16.0 / 9.0,
            }),
        }
    }

    pub(crate) fn seed_timeout_probe(host: &Host, pending_key: usize) -> ID3D12Fence {
        let fence = {
            let mut slot = held(&PRESENTING);
            let p = slot.as_mut().expect("installed presenting side");
            p.sent = 7;
            p.anew = false;
            p.earlier = View::of_dispatch(
                test_inputs(host, 1280, 720, false).camera.as_ref().unwrap(),
                [1000.0, 0.1],
                60.0f32.to_radians(),
                true,
            );
            // SAFETY: this test owns the only producer of the live fence.
            unsafe { p.fence.Signal(6) }.expect("hold fence at 6/7");
            p.fence.clone()
        };
        *held(&SUBMITTED) = Some(test_inputs(host, 1280, 720, false));
        {
            let mut pending = held(&PENDING);
            pending.clear();
            pending.push((pending_key, test_inputs(host, 1600, 720, false)));
            PENDING_ANY.store(true, Relaxed);
        }
        *held(&SL_EARLIER) = Some(None);
        fence
    }

    pub(crate) fn probe_state(pending_key: usize) -> (bool, bool, bool, bool, bool, bool) {
        let (presenting_alive, anew, earlier_none) = {
            let slot = held(&PRESENTING);
            match slot.as_ref() {
                Some(p) => (true, p.anew, p.earlier.is_none()),
                None => (false, false, false),
            }
        };
        let submitted_none = held(&SUBMITTED).is_none();
        let pending_preserved = held(&PENDING).iter().any(|(k, _)| *k == pending_key);
        let sl_earlier_none = held(&SL_EARLIER).is_none();
        (presenting_alive, anew, earlier_none, submitted_none, pending_preserved, sl_earlier_none)
    }

    pub(crate) fn clear_probe() {
        forget_inputs();
        *held(&SL_EARLIER) = None;
        let old = held(&PRESENTING).take();
        drop(old);
        GENERATED_EACH.store(0, Relaxed);
        RUNNING.store(0, Relaxed);
    }

    /// Install a real presenting side without starting the pacer, so only
    /// the thread dropping it can own PRESENTING when the probe runs.
    pub(crate) fn hold(host: &Host, chain: &IDXGISwapChain3, window: ([u32; 2], DXGI_FORMAT)) {
        struct CheckUnlocked;
        impl Drop for CheckUnlocked {
            fn drop(&mut self) {
                assert!(PRESENTING.try_lock().is_ok_and(|slot| slot.is_none()), "drop outside PRESENTING");
            }
        }
        let mut p = Presenting::new(host, chain, window).expect("frame-generation fence and event");
        p.retire(Box::new(CheckUnlocked));
        let mut slot = held(&PRESENTING);
        assert!(slot.is_none());
        *slot = Some(p);
        GENERATED_EACH.store(1, Relaxed);
        RUNNING.store(Generator::Mvfg.index() as u32 + 1, Relaxed);
    }

    /// Only this test can signal the fence. A timed-out retirement must
    /// keep the old resources and settings until it does so.
    pub(crate) fn check_timeout() {
        let fence = {
            let mut slot = held(&PRESENTING);
            let p = slot.as_mut().expect("installed presenting side");
            p.sent = 1;
            p.fence.clone()
        };
        assert!(before_swap_chain_recreate(|| panic!("proxy disabled before drain")).is_none());
        assert!(held(&PRESENTING).is_some());
        assert_eq!(generated_each(), 1);
        assert_eq!(running(), Some(Generator::Mvfg));
        // SAFETY: this test owns the only producer of the live fence.
        unsafe { fence.Signal(1) }.expect("release simulated submission");
    }

    /// Exercise the same generator and count on the next title present.
    pub(crate) fn reattach(host: &Host, chain: &IDXGISwapChain3, window: ([u32; 2], DXGI_FORMAT)) {
        let mut slot = held(&PRESENTING);
        assert!(slot.is_none());
        assert_eq!(generated_each(), 0);
        assert_eq!(running(), None);
        assert_eq!(switch_on::<false>(&mut slot, host, chain, window, (Generator::Mvfg, 1)), 1);
        let p = slot.as_ref().expect("presenting side rebuilt");
        assert_eq!(&p.swap_chain, chain);
        assert_eq!(p.window, window);
    }
}

/// RAII handle for the pacer thread's Windows high-resolution waitable timer.
struct HighResTimer(windows_sys::Win32::Foundation::HANDLE);

impl HighResTimer {
    fn new() -> Self {
        use windows_sys::Win32::System::Threading::{
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, TIMER_ALL_ACCESS,
        };
        // SAFETY: unnamed high-resolution waitable timer owned by the pacer thread.
        let handle = unsafe {
            CreateWaitableTimerExW(
                std::ptr::null(),
                std::ptr::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS,
            )
        };
        Self(handle)
    }
}

impl Drop for HighResTimer {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: owned waitable timer handle.
            unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
        }
    }
}

/// RAII handle for the pacer thread's auto-reset GPU fence completion event.
struct FenceEvent(windows_sys::Win32::Foundation::HANDLE);

impl FenceEvent {
    fn new() -> Self {
        // SAFETY: unnamed auto-reset Win32 event owned by the pacer thread.
        let handle = unsafe {
            windows_sys::Win32::System::Threading::CreateEventW(
                std::ptr::null(),
                0,
                0,
                std::ptr::null(),
            )
        };
        Self(handle)
    }
}

impl Drop for FenceEvent {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: owned event handle.
            unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
        }
    }
}

/// Safety fallback deadline for midframe-paced `Kept(N)` once `Gen(N)` completes
/// on the GPU at `since + took` (`took >= step / 2`).
///
/// While GPU-bound, `graphics_submitted()` normally injects `Kept(N)` earlier at
/// the 50% command-list mark of frame N+1. If the CPU stalls before reaching that
/// mark, holding `Kept(N)` past `Gen_completed + step` (`since + took + step`)
/// cannot improve pacing and only leaves the GPU idle until the stall clears.
fn midframe_safety_deadline(since: Instant, took: Duration, step: Duration) -> Instant {
    since + took + step
}

/// A deep GPU queue can keep the midframe pacer waiting past the ordinary
/// cap. Give it at least four title frames and 250 ms to observe completion,
/// then let the existing safety timer schedule the kept picture.
fn anchor_wait_limit(interval: Duration, most: Duration, mid_armed: bool) -> Duration {
    if mid_armed {
        interval.saturating_mul(4).max(most).max(Duration::from_millis(250))
    } else {
        most
    }
}

/// With the midframe target armed, where the pictures that wait go once the
/// first generated one is made, `took` after `since` and `queued` after it
/// was sent ([`queue_time`]). True: a shallow queue, and the caller disarms
/// the target.
fn armed_deadlines_on<T>(
    waiting: &mut VecDeque<T>,
    mut deadline: impl FnMut(&mut T) -> Option<&mut Instant>,
    since: Instant,
    took: Duration,
    queued: Duration,
    step: Duration,
) -> bool {
    if queued < step / 2 {
        // Shallow GPU queue (CPU-bound / capped / menu): let the CPU timer pace it.
        for item in waiting.iter_mut() {
            if let Some(at) = deadline(item) {
                *at += took;
            }
        }
        true
    } else {
        // Deep GPU queue (GPU-bound): keep midframe injection armed so
        // `graphics_submitted` inserts `Kept` at the 50% GPU-work mark;
        // bound the fallback timer to `Gen_completed + step` so a CPU
        // hitch before the 50% mark never leaves the GPU sitting idle.
        let safety = midframe_safety_deadline(since, took, step);
        for item in waiting.iter_mut() {
            if let Some(at) = deadline(item) {
                *at = safety;
            }
        }
        false
    }
}

/// The thread that shows the pictures that wait, each at its time, anchoring
/// deadlines to the GPU fence completion of the first generated frame, using a
/// Windows high-resolution waitable timer + short spin-tail, and releasing
/// [`PRESENTING`] before calling `swap_chain.Present()`.
fn pacer<const MODS: bool>() {
    use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{
        INFINITE, ResetEvent, SetWaitableTimerEx, WaitForMultipleObjects, WaitForSingleObject,
    };

    enum Action {
        Anchor(ID3D12Fence, PaceAnchor, bool),
        CopyFence,
        WaitObs,
        Sleep(Instant, u64, bool),
        FsrKeptSleep(Instant, u64),
        PresentNow,
    }

    crate::host::frame_thread();
    xiaohu_core::threads::promote_critical_thread(xiaohu_core::threads::CriticalTier::FrameCore);
    let Some(host) = crate::host::host() else { return };
    let timer = HighResTimer::new();
    let fence_ev = FenceEvent::new();
    let ev = wake_event();
    let spacing = fence_spacing_enabled();
    let even_pace = spacing || even_pace_enabled();
    let use_even_show = even_show_enabled() && !spacing && !midframe_on(host);
    let obs_fence_ev = if use_even_show { Some(FenceEvent::new()) } else { None };
    let mut fsr_timer = if crate::perf_flags::fsr_kept_timer() {
        FSR_KEPT_TIMER.get_or_init(FsrKeptTimer::new).as_ref()
    } else {
        None
    };
    let fsr_spin = if crate::perf_flags::fsr_kept_timer() {
        fsr_kept_spin_margin()
    } else {
        Duration::ZERO
    };
    loop {
        let action = {
            let mut presenting = held(&PRESENTING);
            let mut pacer_hold = crate::framewaits::present_part(crate::framewaits::PresentPart::PacerLockHold);
            loop {
                if let Some(p) = presenting.as_mut() {
                    p.land();
                    if let Some(gate) = p.copy_spacing {
                        if matches!(gate, CopySpacing::Pending { armed: true, .. }) {
                            // SAFETY: process-lifetime wake event. Reset BEFORE reading
                            // the fence: a subsequent GPU completion must wake the pacer.
                            unsafe { ResetEvent(ev) };
                        }
                        // SAFETY: the presenter owns the graphics fence.
                        let completed = unsafe { p.fence.GetCompletedValue() };
                        p.copy_spacing = gate.observe(completed, Instant::now());
                        if let Some(CopySpacing::Pending { armed, .. }) = p.copy_spacing {
                            if armed {
                                break Action::CopyFence;
                            }
                            // Event creation or registration failed. Release PRESENTING
                            // while waiting, just as for the normal timed fallback.
                            drop(pacer_hold);
                            presenting = WAITING.wait_timeout(presenting, Duration::from_millis(1))
                                .unwrap_or_else(|e| e.into_inner()).0;
                            pacer_hold = crate::framewaits::present_part(crate::framewaits::PresentPart::PacerLockHold);
                            continue;
                        }
                    }
                    if midframe_on(host) {
                        let step = p.interval / (generated_each().max(1) + 1);
                        p.mid.drain_completed(&p.fence, step);
                    }
                    if use_even_show {
                        p.even_show.drain_completed(
                            &p.fence,
                            &mut p.waiting,
                            pace_made_enabled(),
                            even_pace,
                        );
                    }
                }
                if let Some(p) = presenting.as_mut()
                    && let Some(anchor) = p.anchor
                {
                    let batch_at_front = p
                        .waiting
                        .front()
                        .is_some_and(|w| w.batch_id == anchor.batch_id);
                    if !batch_at_front {
                        p.anchor = None;
                    } else {
                        let mid_armed = midframe_on(host) && midframe_state().is_armed();
                        let now = Instant::now();
                        let most = anchor_wait_cap_with(anchor.interval, anchor.each, even_pace);
                        let cap_deadline =
                            anchor.base + anchor_wait_limit(anchor.interval, most, mid_armed);
                        // SAFETY: our live D3D12 fence.
                        let done = fence_reached(unsafe { p.fence.GetCompletedValue() }, anchor.fence_value);
                        if done || now >= cap_deadline {
                            let took = now.saturating_duration_since(anchor.base);
                            let queued = queue_time(took, &anchor);
                            let step = anchor.interval / (anchor.each + 1);
                            if midframe_on(host) && anchor.each == 1 {
                                p.mid.note_queue_depth(queued, step);
                            }
                            if mid_armed {
                                if !done {
                                    tracing::warn!(
                                        fence = anchor.fence_value,
                                        waited = ?took,
                                        "frame generation: timed out waiting for the first generated picture",
                                    );
                                }
                                if armed_deadlines_on(
                                    &mut p.waiting,
                                    |item| (item.batch_id == anchor.batch_id).then_some(&mut item.at),
                                    anchor.base,
                                    took,
                                    queued,
                                    step,
                                ) {
                                    disarm_midframe_injection();
                                }
                            } else {
                                let shift = smart_anchor_shift(
                                    done,
                                    anchor.base,
                                    now,
                                    anchor.interval,
                                    anchor.each,
                                    even_pace,
                                );
                                shift_waiting_batch(&mut p.waiting, anchor.batch_id, shift);
                            }
                            p.anchor = None;
                        } else if !fence_ev.0.is_null() && !ev.is_null() {
                            // Clear wake event under `PRESENTING` before waiting on the
                            // fence outside the lock so a concurrent `present()` or
                            // `before_resize()` immediately wakes us.
                            // SAFETY: valid process-lifetime event handle.
                            unsafe { ResetEvent(ev) };
                            break Action::Anchor(p.fence.clone(), anchor, mid_armed);
                        } else {
                            p.anchor = None;
                        }
                    }
                }
                let due = presenting.as_ref().and_then(|p| {
                    p.waiting
                        .front()
                        .map(|w| (p.copy_spacing.map_or(w.at, |gate| gate.deadline(w.at)), w.fsr_kept))
                });
                let observing =
                    midframe_on(host) && presenting.as_ref().is_some_and(|p| !p.mid.observe.is_empty());
                let obs_armed = if use_even_show
                    && let Some(obs_ev) = obs_fence_ev.as_ref()
                    && !obs_ev.0.is_null()
                    && let Some(p) = presenting.as_mut()
                    && let Some(next_val) = p.even_show.next_pending_fence()
                {
                    if p.even_show.armed_fence == next_val {
                        true
                    } else {
                        // SAFETY: live D3D12 fence and valid owned auto-reset event handle.
                        let ok = unsafe {
                            ResetEvent(obs_ev.0);
                            p.fence
                                .SetEventOnCompletion(
                                    next_val,
                                    windows::Win32::Foundation::HANDLE(obs_ev.0),
                                )
                                .is_ok()
                        };
                        if ok {
                            p.even_show.armed_fence = next_val;
                        }
                        ok
                    }
                } else {
                    false
                };
                match due {
                    None if observing => {
                        drop(pacer_hold);
                        presenting = WAITING
                            .wait_timeout(presenting, Duration::from_micros(500))
                            .unwrap_or_else(|e| e.into_inner())
                            .0;
                        pacer_hold = crate::framewaits::present_part(crate::framewaits::PresentPart::PacerLockHold);
                    }
                    None if obs_armed && !ev.is_null() => {
                        // SAFETY: valid process-lifetime event handle.
                        unsafe { ResetEvent(ev) };
                        break Action::WaitObs;
                    }
                    None => {
                        drop(pacer_hold);
                        presenting = WAITING.wait(presenting).unwrap_or_else(|e| e.into_inner());
                        pacer_hold = crate::framewaits::present_part(crate::framewaits::PresentPart::PacerLockHold);
                    }
                    Some((at, fsr_kept)) => {
                        let now = Instant::now();
                        if at > now {
                            if fsr_kept {
                                let epoch = WAITING_EPOCH.load(Relaxed);
                                let sleep_for = (at - now).saturating_sub(fsr_spin);
                                if sleep_for.is_zero() || fsr_timer.is_some() {
                                    if let Some(clock) = fsr_timer {
                                        // Clear any stale wake under `PRESENTING` so only a
                                        // subsequent `notify_pacer()` interrupts this wait.
                                        clock.reset_wake();
                                    }
                                    break Action::FsrKeptSleep(at, epoch);
                                }
                                // Timer unavailable or degraded: fall back cleanly to the
                                // condition variable instead of busy-spinning the full sleep.
                                FSR_TIMER_FALLBACKS.fetch_add(1, Relaxed);
                                drop(pacer_hold);
                                presenting = WAITING
                                    .wait_timeout(presenting, sleep_for)
                                    .unwrap_or_else(|e| e.into_inner())
                                    .0;
                                pacer_hold = crate::framewaits::present_part(crate::framewaits::PresentPart::PacerLockHold);
                            } else if observing {
                                let wait = (at - now).min(Duration::from_micros(500));
                                drop(pacer_hold);
                                presenting = WAITING
                                    .wait_timeout(presenting, wait)
                                    .unwrap_or_else(|e| e.into_inner())
                                    .0;
                                pacer_hold = crate::framewaits::present_part(crate::framewaits::PresentPart::PacerLockHold);
                            } else {
                                let epoch = WAITING_EPOCH.load(Relaxed);
                                if !timer.0.is_null() && !ev.is_null() {
                                    // Clear wake event under `PRESENTING` so any subsequent
                                    // `notify_pacer()` from `present()` / `before_resize()`
                                    // cannot be missed after releasing `PRESENTING`.
                                    // SAFETY: valid process-lifetime event handle.
                                    unsafe { ResetEvent(ev) };
                                    break Action::Sleep(at, epoch, obs_armed);
                                }
                                drop(pacer_hold);
                                presenting = WAITING
                                    .wait_timeout(presenting, at - now)
                                    .unwrap_or_else(|e| e.into_inner())
                                    .0;
                                pacer_hold = crate::framewaits::present_part(crate::framewaits::PresentPart::PacerLockHold);
                            }
                        } else {
                            break Action::PresentNow;
                        }
                    }
                }
            }
        };

        match action {
            Action::CopyFence => {
                // SAFETY: both GPU completion and producer/resize notifications
                // signal this live event. Recheck the predicate after every wake.
                unsafe { WaitForSingleObject(ev, 16) };
                continue;
            }
            Action::WaitObs => {
                if let Some(obs_ev) = obs_fence_ev.as_ref()
                    && !obs_ev.0.is_null()
                {
                    let handles = [ev, obs_ev.0];
                    // SAFETY: two valid synchronization handles alive for the loop.
                    unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, 50) };
                } else {
                    // SAFETY: valid process-lifetime wake event handle.
                    unsafe { WaitForSingleObject(ev, 16) };
                }
                continue;
            }
            Action::Anchor(fence, anchor, mid_armed) => {
                // Wait up to `cap_deadline` (from `anchor.base`) for the first generated
                // frame to finish on the GPU, waking immediately if a new frame, midpoint
                // injection, or resize signals `ev`.
                let most = anchor_wait_cap_with(anchor.interval, anchor.each, even_pace);
                let cap_deadline = anchor.base + anchor_wait_limit(anchor.interval, most, mid_armed);
                let remaining = cap_deadline.saturating_duration_since(Instant::now());
                let mut woken_by_ev = false;
                if !remaining.is_zero() {
                    // SAFETY: our live fence and auto-reset Win32 event handles.
                    let armed = unsafe {
                        ResetEvent(fence_ev.0);
                        fence
                            .SetEventOnCompletion(
                                anchor.fence_value,
                                windows::Win32::Foundation::HANDLE(fence_ev.0),
                            )
                            .is_ok()
                    };
                    if armed {
                        let handles = [fence_ev.0, ev];
                        loop {
                            // SAFETY: our live fence.
                            if fence_reached(unsafe { fence.GetCompletedValue() }, anchor.fence_value) {
                                break;
                            }
                            let rem = cap_deadline.saturating_duration_since(Instant::now());
                            if rem.is_zero() {
                                break;
                            }
                            if let Some(timeout_ms) = pacer_wait_ms(rem) {
                                // SAFETY: two valid Win32 synchronization handles.
                                let res = unsafe {
                                    WaitForMultipleObjects(2, handles.as_ptr(), 0, timeout_ms)
                                };
                                if res == WAIT_OBJECT_0 + 1 {
                                    woken_by_ev = true;
                                    break;
                                }
                                if res == WAIT_OBJECT_0 {
                                    // Guard against a stale completion signal from an earlier
                                    // `SetEventOnCompletion` on the shared `fence_ev` handle.
                                    // SAFETY: our live fence.
                                    if fence_reached(unsafe { fence.GetCompletedValue() }, anchor.fence_value) {
                                        break;
                                    }
                                    continue;
                                }
                                if res == WAIT_TIMEOUT {
                                    continue;
                                }
                                break;
                            }
                            // Sub-millisecond remainder (< 1 ms): avoid forcing a >= 1 ms
                            // blocking kernel wait past `cap_deadline`; poll with a
                            // zero-timeout wake check + bounded cooperative yield.
                            while Instant::now() < cap_deadline {
                                // SAFETY: our live fence and process-lifetime wake event (0 ms never blocks).
                                if fence_reached(unsafe { fence.GetCompletedValue() }, anchor.fence_value) {
                                    break;
                                }
                                if unsafe { WaitForSingleObject(ev, 0) } == WAIT_OBJECT_0 {
                                    woken_by_ev = true;
                                    break;
                                }
                                std::thread::yield_now();
                            }
                            break;
                        }
                    }
                }
                if !woken_by_ev {
                    let now = Instant::now();
                    // SAFETY: our live fence.
                    let fence_done = fence_reached(unsafe { fence.GetCompletedValue() }, anchor.fence_value);
                    let mut presenting = held(&PRESENTING);
                    let _pacer_hold = crate::framewaits::present_part(crate::framewaits::PresentPart::PacerLockHold);
                    if let Some(p) = presenting.as_mut()
                        && p.anchor.is_some_and(|a| a.fence_value == anchor.fence_value)
                    {
                        let still_armed =
                            mid_armed && midframe_on(host) && midframe_state().is_armed();
                        let took = now.saturating_duration_since(anchor.base);
                        let queued = queue_time(took, &anchor);
                        let step = anchor.interval / (anchor.each + 1);
                        if midframe_on(host) && anchor.each == 1 {
                            p.mid.note_queue_depth(queued, step);
                        }
                        if still_armed {
                            if !fence_done {
                                tracing::warn!(
                                    fence = anchor.fence_value,
                                    waited = ?took,
                                    "frame generation: timed out waiting for the first generated picture",
                                );
                            }
                            if armed_deadlines_on(
                                &mut p.waiting,
                                |item| (item.batch_id == anchor.batch_id).then_some(&mut item.at),
                                anchor.base,
                                took,
                                queued,
                                step,
                            ) {
                                disarm_midframe_injection();
                            }
                        } else {
                            let shift = smart_anchor_shift(
                                fence_done,
                                anchor.base,
                                now,
                                anchor.interval,
                                anchor.each,
                                even_pace,
                            );
                            shift_waiting_batch(&mut p.waiting, anchor.batch_id, shift);
                        }
                        p.anchor = None;
                    }
                }
                continue;
            }
            Action::Sleep(at, epoch, obs_armed) => {
                let now = Instant::now();
                let mut woken = false;
                let spin_tail = if use_even_show {
                    EVEN_SHOW_SPIN_TAIL
                } else {
                    PACER_SPIN_TAIL
                };
                if let Some(sleep_for) = at
                    .checked_duration_since(now)
                    .and_then(|rem| rem.checked_sub(spin_tail))
                {
                    let due_100ns = -(((sleep_for.as_nanos() / 100).min(i64::MAX as u128) as i64).max(1));
                    // SAFETY: valid timer handle and stack `due_100ns`; no completion routine.
                    let ok = unsafe {
                        SetWaitableTimerEx(timer.0, &due_100ns, 0, None, std::ptr::null(), std::ptr::null(), 0)
                    };
                    if ok != 0 {
                        if obs_armed
                            && let Some(obs_ev) = obs_fence_ev.as_ref()
                            && !obs_ev.0.is_null()
                        {
                            let handles = [timer.0, ev, obs_ev.0];
                            // SAFETY: three valid Win32 synchronization handles.
                            let res = unsafe {
                                WaitForMultipleObjects(3, handles.as_ptr(), 0, INFINITE)
                            };
                            woken = res == WAIT_OBJECT_0 + 1 || res == WAIT_OBJECT_0 + 2;
                        } else {
                            let handles = [timer.0, ev];
                            // SAFETY: two valid Win32 synchronization handles.
                            let res = unsafe {
                                WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE)
                            };
                            woken = res == WAIT_OBJECT_0 + 1;
                        }
                    }
                }
                if !woken {
                    while Instant::now() < at && WAITING_EPOCH.load(Relaxed) == epoch {
                        std::hint::spin_loop();
                    }
                }
                continue;
            }
            Action::FsrKeptSleep(at, epoch) => {
                let now = Instant::now();
                let sleep_for = at.saturating_duration_since(now).saturating_sub(fsr_spin);
                let mut interrupted = false;
                if !sleep_for.is_zero() {
                    if let Some(clock) = fsr_timer {
                        match clock.wait_until(now + sleep_for) {
                            FsrWaitOutcome::TimedOut => {}
                            FsrWaitOutcome::Interrupted => {
                                FSR_TIMER_INTERRUPTS.fetch_add(1, Relaxed);
                                interrupted = true;
                            }
                            FsrWaitOutcome::Failed => {
                                FSR_TIMER_FALLBACKS.fetch_add(1, Relaxed);
                                fsr_timer = None;
                                interrupted = true;
                            }
                        }
                    } else {
                        interrupted = true;
                    }
                }
                if !interrupted {
                    while Instant::now() < at && WAITING_EPOCH.load(Relaxed) == epoch {
                        std::hint::spin_loop();
                    }
                    if WAITING_EPOCH.load(Relaxed) == epoch {
                        let late_us = Instant::now().saturating_duration_since(at).as_micros() as u64;
                        FSR_TIMER_WAITS.fetch_add(1, Relaxed);
                        FSR_TIMER_LATE_US_SUM.fetch_add(late_us, Relaxed);
                        FSR_TIMER_LATE_US_MAX.fetch_max(late_us, Relaxed);
                    } else {
                        FSR_TIMER_INTERRUPTS.fetch_add(1, Relaxed);
                    }
                }
                continue;
            }
            Action::PresentNow => {}
        }

        // Due now: acquire `SWAP_PRESENT` -> `PRESENTING`, pick the latest due
        // picture (skipping superseded intermediate generated frames while
        // never skipping `Shown::Kept`), record the back-buffer copy under
        // `PRESENTING`, then release `PRESENTING` BEFORE DWM `Present()`.
        let _swap = held(&SWAP_PRESENT);
        let mut skipped_gen = 0u64;
        let mut arm_after_present: Option<(u32, usize, u64)> = None;
        let to_present = {
            let mut presenting = held(&PRESENTING);
            let _pacer_hold = crate::framewaits::present_part(crate::framewaits::PresentPart::PacerLockHold);
            if let Some(p) = presenting.as_mut() {
                let (chosen, skipped) = take_due(&mut p.waiting, Instant::now());
                if skipped > 0 {
                    DROPPED.fetch_add(skipped, Relaxed);
                    skipped_gen = skipped;
                }
                if let Some(item) = chosen {
                    let _zone = xiaohu_tracy::zone!("frame generation: show a waiting picture");
                    let before = p.sent;
                    let sc = p.record_show_from::<MODS>(host, &item.pictures, item.shown, None);
                    let sent = Instant::now();
                    if midframe_on(host) {
                        if item.shown == Shown::Generated(0) {
                            let arm = p.sent > before && item.each == 1;
                            if arm {
                                p.mid.push_observe(p.sent, sent, true, false);
                            }
                            midframe_finish_frame(&MIDFRAME, &mut p.mid, item.each, arm);
                        } else if item.shown == Shown::Kept {
                            disarm_midframe_injection();
                            if p.sent > before && item.each == 1 {
                                p.mid.push_observe(p.sent, sent, false, false);
                            }
                        }
                    }
                    if use_even_show
                        && p.sent > before
                        && item.each == 1
                        && matches!(item.shown, Shown::Generated(0) | Shown::Kept)
                    {
                        p.even_show.push_pending(EvenShowPending {
                            fence_value: p.sent,
                            sent_at: sent,
                            batch_id: item.batch_id,
                            batch_base: item.batch_base,
                            interval: item.interval,
                            is_gen: item.shown == Shown::Generated(0),
                            injected: false,
                        });
                        if item.shown == Shown::Generated(0) {
                            let (prev_lists, new_epoch) =
                                even_show_harvest_and_count_word(&EVEN_SHOW_WORD);
                            p.even_show.push_list_count(prev_lists);
                            if host.even_show_host_can_inject()
                                && p.waiting.front().is_some_and(|w| {
                                    w.batch_id == item.batch_id && w.shown == Shown::Kept
                                })
                                && let Some(target_list) = p.even_show.plan_inject_target()
                            {
                                p.even_show.armed_epoch = new_epoch;
                                p.even_show.armed_batch_id = item.batch_id;
                                let safety_at =
                                    item.batch_base + p.even_show.safety_delay(item.interval);
                                if let Some(front) = p.waiting.front_mut() {
                                    front.at = safety_at;
                                }
                                arm_after_present = Some((new_epoch, target_list, item.batch_id));
                            } else {
                                p.even_show.armed_epoch = 0;
                                p.even_show.armed_batch_id = 0;
                            }
                        } else {
                            even_show_disarm();
                            p.even_show.armed_epoch = 0;
                            p.even_show.armed_batch_id = 0;
                        }
                    }
                    if spacing && sc.is_some() {
                        // SAFETY: record_show_from just signalled p.sent behind
                        // the copy. Register once, on a process-lifetime handle.
                        let armed = !ev.is_null() && unsafe {
                            p.fence.SetEventOnCompletion(
                                p.sent, windows::Win32::Foundation::HANDLE(ev),
                            ).is_ok()
                        };
                        p.copy_spacing = Some(CopySpacing::pending(p.sent, item.interval, item.each, armed));
                    } else if !use_even_show
                        && even_pace
                        && item.shown == Shown::Generated(0)
                        && sc.is_some()
                        && pace_made_enabled()
                        && p.waiting.front().is_some_and(|w| w.batch_id == item.batch_id)
                    {
                        p.anchor = Some(PaceAnchor {
                            fence_value: p.sent,
                            batch_id: item.batch_id,
                            base: item.batch_base,
                            sent,
                            interval: item.interval,
                            each: item.each,
                        });
                    }
                    let title_frame = item.pictures.title_frame.load(Relaxed);
                    sc.map(|sc| {
                        (
                            sc,
                            crate::present_trace::PresentMeta::ngx_fg(
                                matches!(item.shown, Shown::Generated(_)),
                                title_frame,
                            ),
                        )
                    })
                } else {
                    None
                }
            } else {
                None
            }
        };
        if skipped_gen > 0 {
            crate::frame::fg_telemetry::record_dropped_gen(
                crate::frame::current(),
                skipped_gen,
                "take_due",
            );
        }
        if let Some((sc, meta)) = to_present {
            present_swap_chain(host, &sc, meta, None, PresentFrom::Pacer);
        }
        drop(_swap);
        if let Some((epoch, target_list, batch_id)) = arm_after_present
            && even_show_arm_for_epoch_word(&EVEN_SHOW_WORD, epoch, target_list)
                == EvenShowArm::AlreadyPassed
        {
            let mut presenting = held(&PRESENTING);
            let _pacer_hold = crate::framewaits::present_part(crate::framewaits::PresentPart::PacerLockHold);
            if let Some(p) = presenting.as_mut()
                && p.even_show.armed_epoch == epoch
                && p.even_show.armed_batch_id == batch_id
            {
                p.even_show.armed_epoch = 0;
                p.even_show.armed_batch_id = 0;
                if let Some(front) = p.waiting.front_mut()
                    && front.batch_id == batch_id
                    && front.shown == Shown::Kept
                {
                    front.at = Instant::now();
                }
            }
        }
    }
}

/// Lightweight periodic 10-second `INFO` summary in release builds while frame
/// generation is active (`generated_each() > 0`), formatted to match
/// `scripts/report.ps1`'s `$xiaohuFgStatsRe` and surface real `skipped_gen=`
/// drop counts.
#[cfg(not(feature = "diagnostics"))]
fn maybe_log_periodic_summary() {
    const PERIOD_US: u64 = 10_000_000;
    static LAST_US: AtomicU64 = AtomicU64::new(0);
    if generated_each() == 0 {
        return;
    }
    let now = crate::host::now_us();
    let prev = LAST_US.load(Relaxed);
    if prev == 0 {
        let _ = LAST_US.compare_exchange(0, now.max(1), Relaxed, Relaxed);
        return;
    }
    if now.saturating_sub(prev) < PERIOD_US {
        return;
    }
    if LAST_US
        .compare_exchange(prev, now.max(1), Relaxed, Relaxed)
        .is_err()
    {
        return;
    }
    let seconds = now.saturating_sub(prev) as f64 / 1_000_000.0;
    let take = |v: &AtomicU64| v.swap(0, Relaxed) as f64;
    let per_second = |v: f64| if seconds > 0.0 { v / seconds } else { 0.0 };
    let [dlss, fsr, mvfg] = [Generator::Dlss, Generator::Fsr, Generator::Mvfg].map(|g| g.index());
    let (presented, title) = (take(&PRESENTED), take(&TITLE_FRAMES));
    let frames = title.max(1.0);
    let (dlss_gen, fsr_gen, mvfg_gen) = (
        take(&GENERATED[dlss]),
        take(&GENERATED[fsr]),
        take(&GENERATED[mvfg]),
    );
    let mvfg_failed = take(&FAILED[mvfg]);
    let _ = UNSUBMITTED.swap(0, Relaxed);
    if mvfg_gen > 0.0 || running() == Some(Generator::Mvfg) {
        tracing::info!(
            "frame generation by MVFG: per second {:.1} frames generated; per frame of the title {:.2} failed; since \
             the start {} contexts made",
            per_second(mvfg_gen),
            mvfg_failed / frames,
            FEATURES[mvfg].load(Relaxed),
        );
    }
    tracing::info!(
        "frame generation {}: per second {:.1} frames generated by DLSS and {:.1} by FSR, {:.1} presented by it, \
         {:.1} of the title's frames; per frame of the title {:.2} input copies, {:.2} presented as they are for no \
         submitted dispatch, {:.2} for no camera, {:.2} read back at once, {:.2} failed with DLSS and {:.2} with \
         FSR; {:.2} VRAM-headroom guarded, {:.2} resets, {:.2} late, {:.2} dropped, skipped_gen={}",
        match (running(), generated_each()) {
            (Some(generator), n) if n != 0 => format!("{} {}x", generator.name(), n + 1),
            _ => "off".to_owned(),
        },
        per_second(dlss_gen),
        per_second(fsr_gen),
        per_second(presented),
        per_second(title),
        take(&COPIED) / frames,
        take(&NO_INPUTS) / frames,
        take(&NO_CAMERA) / frames,
        take(&STEPPED_ASIDE) / frames,
        take(&FAILED[dlss]) / frames,
        take(&FAILED[fsr]) / frames,
        take(&VRAM_GUARDED) / frames,
        take(&RESETS) / frames,
        take(&LATE) / frames,
        take(&DROPPED) / frames,
        crate::frame::fg_telemetry::skipped_gen_total(),
    );
}

/// The report's line (diagnostics builds): what was counted since the last;
/// none for a stretch it was off all through.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let seconds = held(&LAST).replace(Instant::now()).map_or(0.0, |last| last.elapsed().as_secs_f64());
    if generated_each() == 0 && TITLE_FRAMES.load(Relaxed) == 0 {
        return;
    }
    let take = |v: &AtomicU64| v.swap(0, Relaxed) as f64;
    let per_second = |v: f64| if seconds > 0.0 { v / seconds } else { 0.0 };
    let [dlss, fsr, mvfg] = [Generator::Dlss, Generator::Fsr, Generator::Mvfg].map(|g| g.index());
    tracing::debug!(
        "  frame generation by MVFG: per second {:.1} frames generated; per frame of the title {:.2} failed; since \
         the start {} contexts made",
        per_second(take(&GENERATED[mvfg])),
        take(&FAILED[mvfg]) / frames,
        FEATURES[mvfg].load(Relaxed),
    );
    let (presented, title) = (take(&PRESENTED), take(&TITLE_FRAMES));
    tracing::debug!(
        "  frame generation {}: per second {:.1} frames generated by DLSS and {:.1} by FSR, {:.1} presented by \
         it, {:.1} of the title's frames; per frame of the title {:.2} input copies, {:.2} presented as they are \
         for no submitted dispatch, {:.2} for no camera, {:.2} read back at once, {:.2} failed with DLSS and \
         {:.2} with FSR (generation, feature or list), {:.2} VRAM-headroom guarded, {:.2} resets, {:.2} of its \
         own pictures shown late (the next frame was there), {:.2} generated pictures let go (skipped_gen={}); \
         {} inputs of lists never submitted, {} left without a free set of input copies, {} with too many lists waiting for frame generation; since the start {} DLSS features and {} FSR contexts made, {} input \
         copy pairs",
        match (running(), generated_each()) {
            (Some(generator), n) if n != 0 => format!("{} {}x", generator.name(), n + 1),
            _ => "off".to_owned(),
        },
        per_second(take(&GENERATED[dlss])),
        per_second(take(&GENERATED[fsr])),
        per_second(presented),
        per_second(title),
        take(&COPIED) / frames,
        take(&NO_INPUTS) / frames,
        take(&NO_CAMERA) / frames,
        take(&STEPPED_ASIDE) / frames,
        take(&FAILED[dlss]) / frames,
        take(&FAILED[fsr]) / frames,
        take(&VRAM_GUARDED) / frames,
        take(&RESETS) / frames,
        take(&LATE) / frames,
        take(&DROPPED) / frames,
        crate::frame::fg_telemetry::skipped_gen_total(),
        UNSUBMITTED.swap(0, Relaxed),
        NO_COPY_SET.swap(0, Relaxed),
        WAITS_FULL.swap(0, Relaxed),
        FEATURES[dlss].load(Relaxed),
        FEATURES[fsr].load(Relaxed),
        COPIES_MADE.load(Relaxed),
    );
    if input_ring_most() != 0 {
        tracing::debug!(
            "  frame generation input copy ring: {} pairs, {:.2} frames per frame of the title written into a pair still read",
            held(&RING).slots.len(),
            RING_FULL.swap(0, Relaxed) as f64 / frames,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rtx50_6x_mfg_and_8gb_2x_cap_behave_accurately() {
        // RTX 5090 (32 GB) / RTX 5080 (16 GB) / RTX 5070 (12 GB) / 10 GB: uncapped up to 6x (5 generated).
        assert_eq!(cap_dlssg_count(5, Some(32_768), false), (5, false));
        assert_eq!(cap_dlssg_count(5, Some(16_384), false), (5, false));
        assert_eq!(cap_dlssg_count(5, Some(12_288), false), (5, false));
        assert_eq!(cap_dlssg_count(5, Some(10_240), false), (5, false));
        assert_eq!(cap_dlssg_count(9, Some(32_768), false), (5, false)); // clamped to MOST_GENERATED (5 = 6x)
        // RTX 4070 (12 GB, hardware max 1 = 2x): stays 2x, not marked as 8 GB capped.
        assert_eq!(cap_dlssg_count(1, Some(12_288), false), (1, false));
        // RTX 5060 8 GB / RTX 5050 8 GB / RTX 5070 Laptop 8 GB (8151 MiB < 8704 MiB): capped from 4x/6x to 2x!
        assert_eq!(cap_dlssg_count(5, Some(8_151), false), (1, true));
        assert_eq!(cap_dlssg_count(3, Some(8_192), false), (1, true));
        assert_eq!(cap_dlssg_count(2, Some(6_144), false), (1, true));
        // RTX 4060 8 GB (hardware max 1 = 2x): already 2x, not marked capped.
        assert_eq!(cap_dlssg_count(1, Some(8_192), false), (1, false));
        // Explicit escape hatch VICTORY_FG_NO_8GB_CAP=1 bypasses the 8 GB cap.
        assert_eq!(cap_dlssg_count(5, Some(8_151), true), (5, false));
    }

    #[test]
    fn vram_headroom_guard_debounces_and_defaults_for_6gb_and_8gb() {
        let mb = 1u64 << 20;
        let headroom = 512 * mb;
        let budget = 7_500 * mb;

        // Default headroom is 0 on >= 8.5 GiB GPUs, 384 MiB on 8 GB cards and DLSS-G,
        // 160 MiB for FSR 3 FG on <= 6.5 GiB (6 GB) cards, and explicit env overrides
        // (including "0") always win.
        assert_eq!(DEFAULT_FG_VRAM_HEADROOM_MB, 0);
        assert_eq!(DEFAULT_FG_VRAM_HEADROOM_8GB_MB, 384);
        assert_eq!(DEFAULT_FG_VRAM_HEADROOM_6GB_FSR_MB, 160);
        assert_eq!(parse_headroom_mb(None, None, None, Generator::Dlss), 0);
        assert_eq!(parse_headroom_mb(None, Some(11_200), Some(12_288), Generator::Dlss), 0);
        assert_eq!(parse_headroom_mb(None, Some(11_200), Some(12_288), Generator::Fsr), 0);
        assert_eq!(parse_headroom_mb(None, Some(8_704), Some(10_240), Generator::Dlss), 0);
        // 10 GB / 12 GB GPUs stay at 0 even when live DXGI budget temporarily dips below 8.5 GiB.
        assert_eq!(parse_headroom_mb(None, Some(8_200), Some(10_240), Generator::Dlss), 0);
        assert_eq!(parse_headroom_mb(None, Some(8_400), Some(12_288), Generator::Fsr), 0);
        // 8 GB GPUs stay at 384 MiB for both DLSS-G and FSR 3 FG (even if budget dips temporarily).
        assert_eq!(parse_headroom_mb(None, Some(7_500), Some(8_192), Generator::Dlss), 384);
        assert_eq!(parse_headroom_mb(None, Some(7_500), Some(8_192), Generator::Fsr), 384);
        assert_eq!(parse_headroom_mb(None, Some(6_400), Some(8_192), Generator::Fsr), 384);
        assert_eq!(parse_headroom_mb(None, Some(8_192), None, Generator::Fsr), 384);
        // 6 GB GPUs (<= 6.5 GiB = 6,656 MiB dedicated VRAM): FSR 3 uses 160 MiB, DLSS-G stays 384 MiB.
        assert_eq!(parse_headroom_mb(None, Some(5_300), Some(5_980), Generator::Fsr), 160);
        assert_eq!(parse_headroom_mb(None, Some(5_300), Some(6_144), Generator::Fsr), 160);
        assert_eq!(parse_headroom_mb(None, Some(5_800), Some(6_656), Generator::Fsr), 160);
        assert_eq!(parse_headroom_mb(None, Some(5_300), Some(6_144), Generator::Dlss), 384);
        assert_eq!(parse_headroom_mb(None, Some(5_300), Some(6_144), Generator::Mvfg), 384);
        // Explicit env overrides always take precedence.
        assert_eq!(parse_headroom_mb(Some("0"), Some(7_500), Some(8_192), Generator::Dlss), 0);
        assert_eq!(parse_headroom_mb(Some("0"), Some(5_300), Some(6_144), Generator::Fsr), 0);
        assert_eq!(parse_headroom_mb(Some("256"), Some(5_300), Some(6_144), Generator::Fsr), 256);
        assert_eq!(parse_headroom_mb(Some("512"), Some(16_384), Some(16_384), Generator::Dlss), 512);

        // Allocation guard requires >= headroom free when enabled.
        assert!(vram_allows_fg_alloc(budget, 6_900 * mb, headroom));
        assert!(vram_allows_fg_alloc(budget, budget - headroom, headroom));
        assert!(!vram_allows_fg_alloc(budget, budget - 511 * mb, headroom));
        assert!(!vram_allows_fg_alloc(budget, budget + 100 * mb, headroom));
        assert!(vram_allows_fg_alloc(budget, budget + 100 * mb, 0)); // disabled

        // Steady-state guard: ignores > 64 MiB free, requires 3 consecutive < 64 MiB
        // samples before pausing, resets streak on healthy sample, and resumes >= headroom.
        let mut streak = 0u32;
        assert!(!vram_steady_guard_step(false, &mut streak, budget, budget - 100 * mb, headroom));
        assert_eq!(streak, 0);
        assert!(!vram_steady_guard_step(false, &mut streak, budget, budget - 48 * mb, headroom));
        assert_eq!(streak, 1);
        assert!(!vram_steady_guard_step(false, &mut streak, budget, budget - 48 * mb, headroom));
        assert_eq!(streak, 2);
        // Healthy sample resets streak.
        assert!(!vram_steady_guard_step(false, &mut streak, budget, budget - 128 * mb, headroom));
        assert_eq!(streak, 0);
        // 3 consecutive critically-low samples pause FG.
        assert!(!vram_steady_guard_step(false, &mut streak, budget, budget - 32 * mb, headroom));
        assert!(!vram_steady_guard_step(false, &mut streak, budget, budget - 32 * mb, headroom));
        assert!(vram_steady_guard_step(false, &mut streak, budget, budget, headroom));
        // Stays paused until free recovers >= headroom.
        assert!(vram_steady_guard_step(true, &mut streak, budget, budget - 300 * mb, headroom));
        assert!(!vram_steady_guard_step(true, &mut streak, budget, budget - 512 * mb, headroom));
        assert_eq!(streak, 0);
    }

    #[test]
    fn interval_ewma_filter_clamps_hitches_and_bimodal_sawtooth() {
        let mut f = IntervalFilter::new();
        let ms = Duration::from_millis;
        let us = Duration::from_micros;
        for _ in 0..4 {
            assert_eq!(f.push(ms(33)), ms(33));
        }
        // Single 100 ms hitch is clamped to 1.5 * est (49.5 ms) and blended 25% => 37.125 ms.
        assert_eq!(f.push(ms(100)), us(37_125));
        // Recovery to steady 33 ms decays smoothly back toward 33 ms.
        let after_recover = f.push(ms(33));
        assert!(after_recover < us(37_125) && after_recover > ms(33));
        // Sustained framerate jump to 60 fps (16 ms) converges smoothly.
        let mut cur = after_recover;
        for _ in 0..16 {
            cur = f.push(ms(16));
        }
        assert!(cur >= ms(16) && cur < ms(17));

        // Bimodal alternating [7 ms, 50 ms] must NOT oscillate back and forth in a limit cycle.
        let mut bimodal = IntervalFilter::new();
        let mut prev = bimodal.push(ms(28));
        for _ in 0..10 {
            let hi = bimodal.push(ms(50));
            assert!(hi.abs_diff(prev) <= ms(5), "unexpected jump on 50 ms: {prev:?} -> {hi:?}");
            assert!(hi >= ms(10) && hi <= ms(35));
            prev = hi;
            let lo = bimodal.push(ms(7));
            assert!(lo.abs_diff(prev) <= ms(5), "unexpected jump on 7 ms: {prev:?} -> {lo:?}");
            assert!(lo >= ms(10) && lo <= ms(35));
            prev = lo;
        }

        // Clamps out-of-range steps into [4 ms, 160 ms].
        let mut f2 = IntervalFilter::new();
        assert_eq!(f2.push(us(500)), ms(4));
        // Next 500 ms step clamps to 160 ms, then hitch-clamps to 1.5 * 4 ms = 6 ms, blended 25% => 4.5 ms.
        assert_eq!(f2.push(ms(500)), us(4_500));
        // Low-FPS 120 ms frame is preserved (not clipped at 100 ms), while 250 ms clamps to 160 ms.
        let mut f3 = IntervalFilter::new();
        assert_eq!(f3.push(ms(120)), ms(120));
        let mut f4 = IntervalFilter::new();
        assert_eq!(f4.push(ms(250)), ms(160));
    }

    #[test]
    fn env_framegen_multiplier_supports_2x_through_6x() {
        assert_eq!(parse_env_framegen_count(None, None), None);
        assert_eq!(parse_env_framegen_count(Some("0"), Some("4")), None);
        assert_eq!(parse_env_framegen_count(Some("1"), None), Some(1));
        assert_eq!(parse_env_framegen_count(Some("1"), Some("2")), Some(1));
        assert_eq!(parse_env_framegen_count(Some("1"), Some("3")), Some(2));
        assert_eq!(parse_env_framegen_count(Some("1"), Some("4")), Some(3));
        assert_eq!(parse_env_framegen_count(Some("1"), Some("5")), Some(4));
        assert_eq!(parse_env_framegen_count(Some("1"), Some("6")), Some(5));
        assert_eq!(parse_env_framegen_count(Some("1"), Some("7")), None);
        assert_eq!(parse_env_framegen_count(Some("1"), Some("1")), None);
    }

    #[test]
    fn camera_f64_analytic_inverse_and_finite_guard() {
        let m = [[f32::NAN; 4]; 4];
        assert_eq!(finite_or_identity(m), IDENTITY_F32);
        assert_eq!(parse_pair(None), [1.0, 1.0]);
        assert_eq!(parse_pair(Some("-1, 1")), [-1.0, 1.0]);
        assert_eq!(parse_pair(Some("0, 1")), [1.0, 1.0]);
        assert_eq!(
            parse_headroom_mb(None, None, None, Generator::Dlss),
            DEFAULT_FG_VRAM_HEADROOM_MB
        );
        assert_eq!(
            parse_headroom_mb(None, Some(7_500), Some(8_192), Generator::Dlss),
            DEFAULT_FG_VRAM_HEADROOM_8GB_MB
        );
        assert_eq!(
            parse_headroom_mb(None, Some(5_300), Some(6_144), Generator::Fsr),
            DEFAULT_FG_VRAM_HEADROOM_6GB_FSR_MB
        );
        assert_eq!(parse_headroom_mb(Some("0"), Some(7_500), Some(8_192), Generator::Dlss), 0);
        assert_eq!(parse_headroom_mb(Some("768"), Some(16_384), Some(16_384), Generator::Dlss), 768);
    }

    #[test]
    fn pace_anchor_cap_keeps_kept_before_next_present_and_avoids_sub_ms_overshoot() {
        // Dynamic anchor cap keeps `Shown::Kept` strictly ahead of the next
        // title present across 2x..=6x and 6..60+ FPS in both legacy and
        // even-pace modes.
        for even_pace in [false, true] {
            for interval in [
                Duration::from_millis(4),
                Duration::from_micros(16_667),
                Duration::from_micros(33_333),
                Duration::from_micros(66_667),
                Duration::from_millis(160),
            ] {
                for each in 1..=MOST_GENERATED {
                    let step = interval / (each + 1);
                    let cap = anchor_wait_cap_with(interval, each, even_pace);
                    let kept_at = step * each + cap;
                    assert!(
                        kept_at < interval,
                        "even_pace={even_pace} each={each} interval={interval:?}: kept_at={kept_at:?} must stay < interval"
                    );
                    assert!(
                        cap > Duration::ZERO,
                        "even_pace={even_pace} each={each} interval={interval:?}: cap must be positive"
                    );
                }
            }
        }
        // Concrete cap checks across 2x, 4x, and 6x (legacy vs even-pace).
        assert_eq!(anchor_wait_cap_with(Duration::from_millis(66), 1, false), Duration::from_millis(32));
        assert_eq!(anchor_wait_cap_with(Duration::from_millis(34), 1, false), Duration::from_millis(16));
        assert_eq!(anchor_wait_cap_with(Duration::from_millis(64), 3, false), Duration::from_millis(15));
        assert_eq!(anchor_wait_cap_with(Duration::from_millis(60), 5, false), Duration::from_millis(9));

        assert_eq!(anchor_wait_cap_with(Duration::from_millis(66), 1, true), Duration::from_micros(16_500));
        assert_eq!(anchor_wait_cap_with(Duration::from_millis(34), 1, true), Duration::from_micros(8_500));
        assert_eq!(anchor_wait_cap_with(Duration::from_millis(64), 3, true), Duration::from_millis(8));
        assert_eq!(anchor_wait_cap_with(Duration::from_millis(60), 5, true), Duration::from_millis(5));

        // Legacy `anchor_shift_with(..., false)` always bounds elapsed time by the legacy cap.
        let base = Instant::now();
        let interval = Duration::from_millis(32); // 2x legacy cap = 15 ms, even_pace cap = 8 ms
        assert_eq!(anchor_shift_with(base, base, interval, 1, false), Duration::ZERO);
        assert_eq!(
            anchor_shift_with(base, base + Duration::from_millis(10), interval, 1, false),
            Duration::from_millis(10)
        );
        assert_eq!(
            anchor_shift_with(base, base + Duration::from_millis(25), interval, 1, false),
            Duration::from_millis(15)
        );
        assert_eq!(
            anchor_shift_with(base, base + Duration::from_millis(25), interval, 3, false),
            Duration::from_millis(7)
        );

        // `smart_anchor_shift` in even-pace mode:
        // - Fast GPU completion (< slot/2 = 8 ms): shifts by actual latency (smooths light/CPU-bound frames).
        assert_eq!(
            smart_anchor_shift(true, base, base + Duration::from_millis(3), interval, 1, true),
            Duration::from_millis(3)
        );
        // - Saturated GPU (fence still running at cap deadline, or completed >= cap): zero shift so Kept stays mid-frame.
        assert_eq!(
            smart_anchor_shift(false, base, base + Duration::from_millis(8), interval, 1, true),
            Duration::ZERO
        );
        assert_eq!(
            smart_anchor_shift(true, base, base + Duration::from_millis(8), interval, 1, true),
            Duration::ZERO
        );
        assert_eq!(
            smart_anchor_shift(true, base, base + Duration::from_millis(25), interval, 1, true),
            Duration::ZERO
        );
        // - Legacy mode (`even_pace == false`) preserves old saturation shift even when `!fence_done`.
        assert_eq!(
            smart_anchor_shift(false, base, base + Duration::from_millis(25), interval, 1, false),
            Duration::from_millis(15)
        );

        // Sub-ms remainders (< 1 ms) must return `None` so we never force a >= 1 ms wait overshoot.
        assert_eq!(pacer_wait_ms(Duration::ZERO), None);
        assert_eq!(pacer_wait_ms(Duration::from_micros(1)), None);
        assert_eq!(pacer_wait_ms(Duration::from_micros(999)), None);
        assert_eq!(pacer_wait_ms(Duration::from_millis(1)), Some(1));
        assert_eq!(pacer_wait_ms(Duration::from_micros(15_900)), Some(15));
        assert_eq!(pacer_wait_ms(Duration::from_millis(500)), Some(250));

        assert!(parse_pace_made(None));
        assert!(parse_pace_made(Some("1")));
        assert!(!parse_pace_made(Some("0")));
        assert!(!parse_pace_made(Some("off")));
        assert!(!parse_pace_made(Some("false")));
    }

    #[test]
    fn fence_spacing_starts_only_after_the_copy_completes() {
        let base = Instant::now();
        let ms = Duration::from_millis;
        let gate = CopySpacing::pending(7, ms(24), 1, true);
        let late = base + ms(30);
        assert!(matches!(gate.observe(6, late), Some(CopySpacing::Pending { .. })));
        let observed = gate.observe(7, late).unwrap();
        assert!(matches!(observed.observe(8, late + ms(11)), Some(CopySpacing::Until(at)) if at == late + ms(12)));
        // A new batch may already be due. Its first copy still inherits the
        // previous copy's floor, while a later existing deadline is preserved.
        assert_eq!(observed.deadline(base), late + ms(12));
        assert_eq!(observed.deadline(late + ms(20)), late + ms(20));
        assert!(observed.observe(8, late + ms(12)).is_none());
        assert!(gate.observe(u64::MAX, late).is_none());
    }

    #[test]
    fn fence_spacing_uses_one_slot_at_each_multiplier() {
        let now = Instant::now();
        for each in 1..=5 {
            let pending = CopySpacing::pending(9, Duration::from_millis(60), each, false);
            let expected = now + Duration::from_millis(60 / u64::from(each + 1));
            assert!(matches!(pending.observe(10, now), Some(CopySpacing::Until(at)) if at == expected));
        }
        let fractional = CopySpacing::pending(1, Duration::from_micros(16_667), 1, false);
        assert!(matches!(fractional.observe(1, now), Some(CopySpacing::Until(at))
            if at == now + Duration::from_nanos(8_333_500)));
    }

    #[test]
    fn take_due_skips_superseded_generated_frames_but_never_skips_kept() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        let due = |q: &mut VecDeque<(Instant, Shown)>, now: Instant| {
            let (chosen, skipped) = take_due_with(q, now, |&(at, shown)| (at, shown));
            (chosen.map(|(_, shown)| shown), skipped)
        };

        // Nothing due yet.
        let mut q = VecDeque::from([
            (t0 + ms(10), Shown::Generated(1)),
            (t0 + ms(20), Shown::Kept),
        ]);
        assert_eq!(due(&mut q, t0 + ms(5)), (None, 0));
        assert_eq!(q.len(), 2);

        // Single generated frame due: returns it with 0 skipped.
        assert_eq!(due(&mut q, t0 + ms(12)), (Some(Shown::Generated(1)), 0));
        assert_eq!(q.len(), 1);
        assert_eq!(q[0].1, Shown::Kept);

        // Waking late with multiple generated frames due: skips intermediate Gen(1), shows Gen(2), keeps Kept.
        let mut q2 = VecDeque::from([
            (t0 + ms(10), Shown::Generated(1)),
            (t0 + ms(15), Shown::Generated(2)),
            (t0 + ms(25), Shown::Kept),
        ]);
        assert_eq!(due(&mut q2, t0 + ms(18)), (Some(Shown::Generated(2)), 1));
        assert_eq!(q2.len(), 1);
        assert_eq!(q2[0].1, Shown::Kept);

        // Waking late past all frames including Kept: skips both generated frames, returns Kept.
        let mut q3 = VecDeque::from([
            (t0 + ms(10), Shown::Generated(1)),
            (t0 + ms(15), Shown::Generated(2)),
            (t0 + ms(20), Shown::Kept),
        ]);
        assert_eq!(due(&mut q3, t0 + ms(30)), (Some(Shown::Kept), 2));
        assert!(q3.is_empty());

        // Kept followed by another due item: NEVER skips Kept!
        let mut q4 = VecDeque::from([
            (t0 + ms(10), Shown::Kept),
            (t0 + ms(15), Shown::Generated(1)),
        ]);
        assert_eq!(due(&mut q4, t0 + ms(20)), (Some(Shown::Kept), 0));
        assert_eq!(q4.len(), 1);
        assert_eq!(q4[0].1, Shown::Generated(1));
    }

    #[test]
    fn choose_generator_auto_upgrades_to_mvfg_for_gt_2x_and_preserves_rtx50_dlss_mfg() {
        // Explicit generator selection always wins.
        assert_eq!(choose_generator(1, 3, Some(1), Some(1), Some(3)), (Generator::Dlss, false));
        assert_eq!(choose_generator(2, 3, Some(3), Some(1), Some(3)), (Generator::Fsr, false));
        assert_eq!(choose_generator(3, 1, Some(3), Some(1), Some(3)), (Generator::Mvfg, false));

        // RTX 50 native DLSS MFG (most = 3 for 4x, or 5 for 6x): stays on DLSS for 2x..6x.
        assert_eq!(choose_generator(0, 1, Some(3), Some(1), Some(3)), (Generator::Dlss, false));
        assert_eq!(choose_generator(0, 2, Some(3), Some(1), Some(3)), (Generator::Dlss, false));
        assert_eq!(choose_generator(0, 3, Some(3), Some(1), Some(3)), (Generator::Dlss, false));
        assert_eq!(choose_generator(0, 5, Some(5), Some(1), Some(3)), (Generator::Dlss, false));

        // RTX 40 (DLSS most = 1 -> 2x max): 2x stays on DLSS; 3x/4x auto-selects MVFG.
        assert_eq!(choose_generator(0, 1, Some(1), Some(1), Some(3)), (Generator::Dlss, false));
        assert_eq!(choose_generator(0, 2, Some(1), Some(1), Some(3)), (Generator::Mvfg, true));
        assert_eq!(choose_generator(0, 3, Some(1), Some(1), Some(3)), (Generator::Mvfg, true));

        // RTX 20/30 or AMD (no DLSS, FSR most = 1 -> 2x max): 2x uses FSR; 3x/4x auto-selects MVFG.
        assert_eq!(choose_generator(0, 1, None, Some(1), Some(3)), (Generator::Fsr, false));
        assert_eq!(choose_generator(0, 2, None, Some(1), Some(3)), (Generator::Mvfg, true));
        assert_eq!(choose_generator(0, 3, None, Some(1), Some(3)), (Generator::Mvfg, true));

        // Neither DLSS nor FSR available (e.g. Intel or missing SDK DLLs): falls back to MVFG.
        assert_eq!(choose_generator(0, 1, None, None, Some(3)), (Generator::Mvfg, false));
        assert_eq!(choose_generator(0, 3, None, None, Some(3)), (Generator::Mvfg, false));

        // Nothing available: falls back to DLSS so offered() reports all unavailable backends.
        assert_eq!(choose_generator(0, 3, None, None, None), (Generator::Dlss, false));
    }

    #[test]
    fn rtx40_mfg_unlocker_offers_3x_4x_on_12gb_and_keeps_8gb_at_2x() {
        use crate::mfg::{Arch, effective_max_generated_with};
        use super::{cap_dlssg_count, dlss_choice_most};

        // RTX 40 12 GB with unlocker ON & Ada gate patched (310.1 4x -> 3, 310.7 6x -> 5):
        // offers 3x/4x+ and auto-generator stays on DLSS rather than switching to MVFG.
        let ada_4x = effective_max_generated_with(1, Arch::Ada, true, false, true, false, false, 3);
        let (eff_12gb_4x, cap_12gb_4x) = cap_dlssg_count(ada_4x, Some(12288), false);
        assert_eq!((eff_12gb_4x, cap_12gb_4x), (3, false));
        assert_eq!(choose_generator(0, 2, Some(eff_12gb_4x), Some(1), Some(3)), (Generator::Dlss, false));
        assert_eq!(choose_generator(0, 3, Some(eff_12gb_4x), Some(1), Some(3)), (Generator::Dlss, false));

        // RTX 40 12 GB with unlocker ON before lazy nvngx_dlssg load (pending_ada_unlock = true):
        // dlss_choice_most keeps DLSS selected in auto mode so make_ngx() loads and patches it.
        let pending_12gb = dlss_choice_most(Some(1), true, cap_dlssg_count(3, Some(12288), false).1);
        assert_eq!(pending_12gb, Some(3));
        assert_eq!(choose_generator(0, 3, pending_12gb, Some(1), Some(3)), (Generator::Dlss, false));

        // RTX 40 8 GB (8192 MiB) with unlocker ON & gate patched: stays capped at 2x (1 generated).
        let (eff_8gb, cap_8gb) = cap_dlssg_count(ada_4x, Some(8192), false);
        assert_eq!((eff_8gb, cap_8gb), (1, true));
        let pending_8gb = dlss_choice_most(Some(1), true, cap_dlssg_count(3, Some(8192), false).1);
        assert_eq!(pending_8gb, Some(1));

        // RTX 40 12 GB with unlocker OFF: stays at 2x (1 generated).
        let ada_off = effective_max_generated_with(1, Arch::Ada, false, false, false, false, false, 3);
        assert_eq!(cap_dlssg_count(ada_off, Some(12288), false), (1, false));
    }
}

/// The frames asked to be generated to each of the title's (0 off, up to
/// five), for Streamline's frame generation (`crate::slfg`) and Reflex
/// auto-enable (`crate::reflex`). Returns `0` when no layer upscaler is active
/// so Streamline and Reflex stand down cleanly alongside native FG.
pub(crate) fn asked_count() -> u32 {
    let asked_count = asked();
    let upscaler_on = crate::dlss::on();
    log_stood_down_if_needed(chosen(), asked_count, upscaler_on);
    effective_asked_count(asked_count, upscaler_on)
}

/// The copies and both optional outputs survive together until the
/// present queue has finished reading the frame.
pub(crate) struct StreamlineKeep {
    _copies: Arc<InputCopies>,
    _hudless: Option<ID3D12Resource>,
    _ui: Option<ID3D12Resource>,
}

impl StreamlineKeep {
    #[inline]
    pub(crate) fn set_outputs(
        &mut self,
        hudless: Option<ID3D12Resource>,
        ui: Option<ID3D12Resource>,
    ) {
        self._hudless = hudless;
        self._ui = ui;
    }
}

/// A frame's inputs for Streamline's frame generation: the copies of its
/// depth and motion vectors and what its constants are made of.
pub(crate) struct ForStreamline {
    pub depth: ID3D12Resource,
    pub vectors: ID3D12Resource,
    pub render: [u32; 2],
    pub vectors_size: [u32; 2],
    projection: StreamlineProjection,
    /// The title's camera of the frame and of the frame before it, when the
    /// viewport record is the camera of the dispatch (#3838).
    camera: Option<StreamlineCamera>,
    jitter: [f32; 2],
    vectors_scale: [f32; 2],
    reset: bool,
    depth_inverted: bool,
    vectors_jittered: bool,
    /// Held until a later present (the copies and output textures the tags name).
    pub keep: Box<StreamlineKeep>,
}

/// The title's camera of a frame given to Streamline, and of the frame given
/// before it (`None`: none was, or that one had no camera).
#[derive(Clone, Copy)]
struct StreamlineCamera {
    view: View,
    earlier: Option<View>,
}

/// The camera of the last frame given to Streamline: `None` when the present
/// before had no usable frame, `Some(None)` when its frame had no camera.
static SL_EARLIER: Mutex<Option<Option<View>>> = Mutex::new(None);

/// `XIAOHU_SLFG_NO_CAMERA=1` (or `VICTORY_SLFG_NO_CAMERA=1`): Streamline's
/// frame generation is given identity clip-to-clip transforms and a camera at
/// the origin, whatever the title's camera is.
fn streamline_without_camera() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = if std::env::var_os("XIAOHU_SLFG_NO_CAMERA").is_some_and(|v| !v.to_string_lossy().trim().is_empty()) {
            xiaohu_core::switch::on("XIAOHU_SLFG_NO_CAMERA")
        } else {
            xiaohu_core::switch::on("VICTORY_SLFG_NO_CAMERA")
        };
        if on {
            tracing::info!("Streamline: the title's camera is not given to frame generation (XIAOHU_SLFG_NO_CAMERA)");
        }
        on
    })
}

/// The camera to give Streamline for a frame whose view is `now`, after a
/// frame whose camera was `previous` (see [`SL_EARLIER`]); and whether the
/// history must start anew: the first frame, or a change between the title's
/// camera and none.
fn streamline_camera(previous: Option<Option<View>>, now: Option<View>) -> (Option<StreamlineCamera>, bool) {
    let anew = previous.map(|earlier| earlier.is_some()) != Some(now.is_some());
    (now.map(|view| StreamlineCamera { view, earlier: previous.flatten() }), anew)
}

/// The camera part of Streamline's constants: the projection and its
/// inverse, the two clip-to-clip transforms, the camera in the world, and
/// near, far, field of view and aspect.
struct StreamlineCameraConstants {
    to_clip: [[f32; 4]; 4],
    from_clip: [[f32; 4]; 4],
    clip_to_prev_clip: [[f32; 4]; 4],
    prev_clip_to_clip: [[f32; 4]; 4],
    /// Right, up, forward and position.
    axes: [[f32; 3]; 4],
    near: f32,
    far: f32,
    fov: f32,
    aspect: f32,
}

const IDENTITY: [[f32; 4]; 4] = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];

impl StreamlineCameraConstants {
    /// With the title's camera: its projection and place in the world, and
    /// the transforms between its clip space and the earlier frame's, as
    /// xiaohu's own DLSS frame generation gives NGX (`evaluate`). The title's
    /// vectors include the camera's motion; DLSS-G still reprojects depth
    /// with these, and with identities here every moving camera made what
    /// stands still on screen (a driven car) flicker (#3838). Without a
    /// camera, or without an earlier one: the dispatch's projection and
    /// identities.
    fn of(camera: Option<&StreamlineCamera>, projection: &StreamlineProjection) -> Self {
        let fallback = Self {
            to_clip: projection.to_clip,
            from_clip: projection.from_clip,
            clip_to_prev_clip: IDENTITY,
            prev_clip_to_clip: IDENTITY,
            axes: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0], [0.0, 0.0, 0.0]],
            near: projection.near,
            far: projection.far,
            fov: projection.fov,
            aspect: projection.aspect,
        };
        let Some(camera) = camera else { return fallback };
        let view = &camera.view;
        let earlier = camera.earlier.as_ref().unwrap_or(view);
        let with_camera = Self {
            to_clip: single(&view.to_clip),
            from_clip: single(&view.from_clip),
            clip_to_prev_clip: single(&view.clip_to_clip_of(earlier)),
            prev_clip_to_clip: single(&earlier.clip_to_clip_of(view)),
            axes: view.axes(),
            near: view.near,
            far: view.far,
            fov: view.fov,
            aspect: view.aspect,
        };
        let finite = [with_camera.to_clip, with_camera.from_clip, with_camera.clip_to_prev_clip, with_camera.prev_clip_to_clip]
            .iter()
            .flatten()
            .flatten()
            .chain(with_camera.axes.iter().flatten())
            .all(|v| v.is_finite());
        if finite { with_camera } else { fallback }
    }
}

struct StreamlineProjection {
    to_clip: [[f32; 4]; 4],
    from_clip: [[f32; 4]; 4],
    near: f32,
    far: f32,
    fov: f32,
    aspect: f32,
}

impl StreamlineProjection {
    fn new(planes: [f32; 2], fov: f32, render: [u32; 2], depth_inverted: bool) -> Option<Self> {
        const FAR_LIMIT: f32 = 1e30;
        // The title can list the two planes in reverse order. Keep the
        // far-plane constant finite when the projection extends to infinity.
        let near = planes[0].min(planes[1]);
        let far = planes[0].max(planes[1]);
        if planes.iter().any(|plane| plane.is_nan())
            || !(0.0 < near && near < far.min(FAR_LIMIT) && 0.01 < fov && fov < 3.1)
            || render.contains(&0)
        {
            return None;
        }
        // Left-handed perspective in Streamline's row-vector layout.
        // Keep intermediate calculations in f64 for close or large planes.
        let aspect = f64::from(render[0]) / f64::from(render[1]);
        let y = 1.0 / (f64::from(fov) * 0.5).tan();
        let x = y / aspect;
        let (n, f) = (f64::from(near), f64::from(far));
        let (a, b) = match (far >= FAR_LIMIT, depth_inverted) {
            (false, false) => (f / (f - n), -n * f / (f - n)),
            (false, true) => (-n / (f - n), n * f / (f - n)),
            (true, false) => (1.0, -n),
            (true, true) => (0.0, n),
        };
        let to_clip = single(&[[x, 0.0, 0.0, 0.0], [0.0, y, 0.0, 0.0], [0.0, 0.0, a, 1.0], [0.0, 0.0, b, 0.0]]);
        let from_clip = single(&[[1.0 / x, 0.0, 0.0, 0.0], [0.0, 1.0 / y, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0 / b], [0.0, 0.0, 1.0, -a / b]]);
        if !to_clip.iter().chain(&from_clip).flatten().all(|v| v.is_finite()) {
            return None;
        }
        Some(Self { to_clip, from_clip, near, far: far.min(FAR_LIMIT), fov, aspect: aspect as f32 })
    }
}

#[cfg(test)]
#[test]
fn streamline_projection_maps_depth_and_inverts_clip_space() {
    let near = 0.2;
    for far in [900.0, f32::INFINITY, f32::MAX] {
        for inverted in [false, true] {
            let planes = if inverted { [far, near] } else { [near, far] };
            let projection = StreamlineProjection::new(planes, 1.0, [2560, 1080], inverted).unwrap();
            let m = projection.to_clip;
            let depth = |z: f32| m[2][2] + m[3][2] / z;
            let near_depth = if inverted { 1.0 } else { 0.0 };
            assert!((depth(near) - near_depth).abs() < 1e-6);
            assert!((depth(far) - (1.0 - near_depth)).abs() < 1e-6);
            assert!((m[1][1] / m[0][0] - 2560.0 / 1080.0).abs() < 1e-6);
            assert!(projection.far.is_finite());

            let to_double = |m: [[f32; 4]; 4]| m.map(|row| row.map(f64::from));
            let round_trip = mul(&to_double(m), &to_double(projection.from_clip));
            for (i, row) in round_trip.iter().enumerate() {
                for (j, value) in row.iter().enumerate() {
                    assert!((value - f64::from(i == j)).abs() < 1e-6);
                }
            }
        }
    }
}

#[cfg(test)]
#[test]
fn streamline_projection_rejects_invalid_inputs() {
    for planes in [[f32::NAN, 20.0], [1.0, f32::NAN], [1.0, 1.0], [0.0, 20.0], [f32::INFINITY; 2]] {
        assert!(StreamlineProjection::new(planes, 1.0, [1280, 720], true).is_none());
    }
    assert!(StreamlineProjection::new([1.0, 20.0], f32::INFINITY, [1280, 720], true).is_none());
    assert!(StreamlineProjection::new([1.0, 20.0], 1.0, [0, 720], true).is_none());
}

/// Why a submitted frame is not given to Streamline ([`for_streamline`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StreamlineRejected {
    /// The render or motion-vector size is 0 or beyond our copy of the texture.
    Size = 0,
    /// A jitter or motion-vector scale that is not finite.
    NotFinite = 1,
    /// Planes or a field of view no projection is made of.
    Projection = 2,
}

impl StreamlineRejected {
    fn name(self) -> &'static str {
        match self {
            Self::Size => "the render or motion-vector size is 0 or beyond the depth or motion-vector copy",
            Self::NotFinite => "a jitter or motion-vector scale is not finite",
            Self::Projection => "no projection from the dispatch's planes and field of view",
        }
    }
}

/// The checks of [`for_streamline`], in their original order.
fn streamline_rejection(
    render: [u32; 2],
    vectors_size: [u32; 2],
    made_for: [(u64, u32, i32); 2],
    mut scales: impl Iterator<Item = f32>,
    planes: [f32; 2],
    fov: f32,
    depth_inverted: bool,
) -> Result<StreamlineProjection, StreamlineRejected> {
    if !input_sizes_fit(render, vectors_size, made_for) {
        return Err(StreamlineRejected::Size);
    }
    if !scales.all(f32::is_finite) {
        return Err(StreamlineRejected::NotFinite);
    }
    StreamlineProjection::new(planes, fov, render, depth_inverted)
        .ok_or(StreamlineRejected::Projection)
}

#[cfg(test)]
#[test]
fn streamline_rejections_are_named_in_check_order() {
    let copies = [(1920, 1080, 0), (1920, 1080, 0)];
    let ok = |s: [f32; 4]| s.into_iter();
    let rejection = |render, vectors, scales: [f32; 4], planes| {
        streamline_rejection(render, vectors, copies, ok(scales), planes, 1.0, true).err()
    };
    let fine = [0.25, -0.25, 1.0, 1.0];
    assert_eq!(rejection([1920, 1080], [1920, 1080], fine, [0.1, 1000.0]), None);
    assert_eq!(
        rejection([0, 1080], [1920, 1080], fine, [0.1, 1000.0]),
        Some(StreamlineRejected::Size)
    );
    assert_eq!(
        rejection([1920, 1080], [1920, 1200], fine, [0.1, 1000.0]),
        Some(StreamlineRejected::Size)
    );
    assert_eq!(
        rejection([2560, 1440], [1920, 1080], fine, [0.1, 1000.0]),
        Some(StreamlineRejected::Size)
    );
    assert_eq!(
        rejection([1920, 1080], [1920, 1080], [f32::NAN, 0.0, 1.0, 1.0], [0.1, 1000.0]),
        Some(StreamlineRejected::NotFinite)
    );
    assert_eq!(
        rejection([1920, 1080], [1920, 1080], fine, [0.0, 1000.0]),
        Some(StreamlineRejected::Projection)
    );
    // A size problem is named before a non-finite scale, as in the original checks.
    assert_eq!(
        rejection([0, 0], [1920, 1080], [f32::NAN; 4], [0.1, 1000.0]),
        Some(StreamlineRejected::Size)
    );
}

/// The inputs of the frame last submitted, taken (each frame's once), for
/// Streamline's frame generation. Consume the frame even with generation off.
/// Takes the latest submitted upscaler dispatch inputs (depth + validated
/// camera) for non-FG Frame Warp presents (`crate::host::present`).
pub(crate) fn take_warp_inputs() -> Option<crate::framewarp::PresentInputs> {
    if !crate::framewarp::asked() {
        return None;
    }
    let inputs = held(&SUBMITTED).take()?;
    let view = inputs.camera.as_ref().and_then(|camera| View::of(camera, &inputs))?;
    Some(crate::framewarp::PresentInputs {
        serial: crate::framewarp::next_serial(),
        copies: inputs.copies,
        camera: crate::framewarp::DrawnCamera {
            render: inputs.render,
            depth_inverted: inputs.depth_inverted,
            reset: inputs.reset,
            to_world: view.to_world,
            to_clip: view.to_clip,
        },
    })
}

pub(crate) fn for_streamline(enabled: bool) -> Option<ForStreamline> {
    let inputs = {
        let mut pool = held(&COPIES);
        let mut submitted = held(&SUBMITTED);
        take_submitted_for_present(&mut pool, &mut submitted, enabled, |inputs| inputs.slot)
    };
    finish_streamline_frame(inputs, &SL_EARLIER, streamline_frame)
}

/// Discards the submission queued for a skipped present and resets camera
/// history on both the native presenting side and Streamline, preserving
/// unsubmitted recordings in `PENDING` and any timed-out presenting side.
pub(crate) fn discard_skipped_present() {
    discard_skipped_present_with(
        &PRESENTING,
        |p| {
            p.anew = true;
            p.earlier = None;
        },
        for_streamline,
    );
}

pub(super) fn discard_skipped_present_with<P, F>(
    presenting: &Mutex<Option<P>>,
    reset_presenting: impl FnOnce(&mut P),
    take_streamline: impl FnOnce(bool) -> Option<F>,
) {
    if let Some(p) = held(presenting).as_mut() {
        reset_presenting(p);
    }
    let _ = take_streamline(false);
}

#[cfg(test)]
#[test]
fn skipped_present_discard_resets_histories_preserving_pending_and_presenter() {
    #[derive(Debug, PartialEq, Eq)]
    struct NativeState {
        id: u32,
        anew: bool,
        earlier: Option<u32>,
    }
    let presenting = Mutex::new(Some(NativeState { id: 7, anew: false, earlier: Some(19) }));
    let submitted = Mutex::new(Some([101u32, 102]));
    let earlier = Mutex::new(Some([19u32, 19]));
    let mut pending = vec![(21usize, [201u32, 202])];

    discard_skipped_present_with(
        &presenting,
        |p| {
            p.anew = true;
            p.earlier = None;
        },
        |enabled| {
            take_streamline_frame(enabled, &submitted, &earlier, |ids| {
                *earlier.lock().unwrap() = Some(ids);
                Some(ids)
            })
        },
    );

    // Timed-out/preserved presenter and pending recordings survive; skipped 101/102 and camera history are cleared.
    assert_eq!(*presenting.lock().unwrap(), Some(NativeState { id: 7, anew: true, earlier: None }));
    assert_eq!(*submitted.lock().unwrap(), None);
    assert_eq!(*earlier.lock().unwrap(), None);
    assert_eq!(pending, vec![(21, [201, 202])]);

    // Empty retry / cancellation without a new dispatch never sees 101/102.
    let empty_next = take_streamline_frame(true, &submitted, &earlier, |ids| Some(ids));
    assert_eq!(empty_next, None);

    // Fresh 201/202 control from the preserved pending recording delivers 201/202 cleanly.
    *submitted.lock().unwrap() = take_pending(&mut pending, 21);
    let fresh = take_streamline_frame(true, &submitted, &earlier, |ids| {
        *earlier.lock().unwrap() = Some(ids);
        Some(ids)
    });
    assert_eq!(fresh, Some([201, 202]));
    assert!(pending.is_empty());
}

/// Take this present's submission once, even if it cannot be tagged.
#[cfg(test)]
pub(super) fn take_streamline_frame<I, C, F>(
    enabled: bool,
    submitted: &Mutex<Option<I>>,
    earlier: &Mutex<Option<C>>,
    make_frame: impl FnOnce(I) -> Option<F>,
) -> Option<F> {
    let inputs = held(submitted).take();
    finish_streamline_frame(inputs.filter(|_| enabled), earlier, make_frame)
}

fn finish_streamline_frame<I, C, F>(
    inputs: Option<I>,
    earlier: &Mutex<Option<C>>,
    make_frame: impl FnOnce(I) -> Option<F>,
) -> Option<F> {
    let frame = inputs.and_then(make_frame);
    if frame.is_none() {
        // No frame given: the next one has no earlier camera.
        *held(earlier) = None;
    }
    frame
}

/// Hands `submitted`'s inputs over to `pool.presenting` while both locks are
/// held (`COPIES` before `SUBMITTED`), so a concurrent [`input_copies`] never
/// sees the slot free between taking `SUBMITTED` and marking `presenting`.
/// Consumes `submitted` even when `!enabled`.
fn take_submitted_for_present<C, T>(
    pool: &mut CopyPool<C>,
    submitted: &mut Option<T>,
    enabled: bool,
    slot_of: impl FnOnce(&T) -> usize,
) -> Option<T> {
    let inputs = submitted.take()?;
    if !enabled {
        return None;
    }
    pool.give_to_present(slot_of(&inputs));
    Some(inputs)
}

fn streamline_frame(inputs: Inputs) -> Option<ForStreamline> {
    let projection = match streamline_rejection(
        inputs.render,
        inputs.vectors_size,
        inputs.copies.made_for,
        inputs.jitter.iter().chain(&inputs.vectors_scale).copied(),
        inputs.planes,
        inputs.fov,
        inputs.depth_inverted,
    ) {
        Ok(projection) => projection,
        Err(why) => {
            // A frame not given to Streamline leaves frame generation off, and nothing
            // else in play.log says why.
            // Each reason is counted; log the first and every 1000th occurrence.
            static REJECTED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
            let count = REJECTED[why as usize].fetch_add(1, Relaxed) + 1;
            if count % 1000 == 1 {
                tracing::warn!(
                    count,
                    render = ?inputs.render,
                    motion_vectors = ?inputs.vectors_size,
                    copies = ?inputs.copies.made_for.map(|(w, h, _)| [w, u64::from(h)]),
                    jitter = ?inputs.jitter,
                    vectors_scale = ?inputs.vectors_scale,
                    planes = ?inputs.planes,
                    fov = inputs.fov,
                    "Streamline: a frame not given to frame generation: {}",
                    why.name()
                );
            }
            if why == StreamlineRejected::Projection {
                NO_CAMERA.fetch_add(1, Relaxed);
            }
            held(&COPIES).cancel_present();
            return None;
        }
    };
    let view = if streamline_without_camera() { None } else { inputs.camera.as_ref().and_then(|camera| View::of(camera, &inputs)) };
    let (camera, anew) = streamline_camera(held(&SL_EARLIER).replace(view), view);
    TITLE_FRAMES.fetch_add(1, Relaxed);
    // `inputs.slot` stays reserved in `COPIES.presenting` until after the
    // present (`finish_streamline_present`).
    Some(ForStreamline {
        depth: inputs.copies.depth.clone(),
        vectors: inputs.copies.vectors.clone(),
        render: inputs.render,
        vectors_size: inputs.vectors_size,
        projection,
        camera,
        jitter: inputs.jitter,
        vectors_scale: inputs.vectors_scale,
        reset: inputs.reset || anew,
        depth_inverted: inputs.depth_inverted,
        vectors_jittered: inputs.vectors_jittered,
        keep: Box::new(StreamlineKeep {
            _copies: inputs.copies.clone(),
            _hudless: None,
            _ui: None,
        }),
    })
}

impl ForStreamline {
    /// Whether the frame's constants are of the title's camera (else of the
    /// dispatch's projection alone, with identity clip-to-clip transforms).
    pub(crate) fn has_camera(&self) -> bool {
        self.camera.is_some()
    }

    /// Streamline's common constants of the frame. The title's vectors
    /// include the camera's motion (`camera_motion_included`); the camera
    /// itself is the title's when there is one ([`StreamlineCameraConstants::of`]).
    pub(crate) fn constants(&self, reset_history: bool) -> crate::slfg::abi::Constants {
        streamline_constants(
            self.camera.as_ref(),
            &self.projection,
            self.jitter,
            self.vectors_scale,
            self.vectors_size,
            self.depth_inverted,
            self.reset || reset_history,
            self.vectors_jittered,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn streamline_constants(
    camera_views: Option<&StreamlineCamera>,
    projection: &StreamlineProjection,
    jitter: [f32; 2],
    vectors_scale: [f32; 2],
    vectors_size: [u32; 2],
    depth_inverted: bool,
    reset: bool,
    vectors_jittered: bool,
) -> crate::slfg::abi::Constants {
    use crate::slfg::abi;
    let scale = |v: f32| if v == 0.0 { 1.0 } else { v };
    let camera = StreamlineCameraConstants::of(camera_views, projection);
    let [right, up, forward, at] = camera.axes;
    abi::Constants {
        base: abi::BaseStructure::new(abi::CONSTANTS, 2),
        camera_view_to_clip: camera.to_clip,
        clip_to_camera_view: camera.from_clip,
        clip_to_lens_clip: IDENTITY,
        clip_to_prev_clip: camera.clip_to_prev_clip,
        prev_clip_to_clip: camera.prev_clip_to_clip,
        jitter_offset: jitter,
        mvec_scale: [0, 1].map(|i| scale(vectors_scale[i]) / vectors_size[i] as f32),
        camera_pinhole_offset: [0.0, 0.0],
        camera_pos: at,
        camera_up: up,
        camera_right: right,
        camera_fwd: forward,
        camera_near: camera.near,
        camera_far: camera.far,
        camera_fov: camera.fov,
        camera_aspect_ratio: camera.aspect,
        // Streamline treats pixels whose MV equals `motion_vectors_invalid_value`
        // as invalid; 0.0 wrongly invalidates every static pixel (sky, still camera).
        motion_vectors_invalid_value: abi::INVALID_FLOAT,
        depth_inverted: abi::boolean(depth_inverted),
        camera_motion_included: abi::TRUE,
        motion_vectors_3d: abi::FALSE,
        reset: abi::boolean(reset),
        orthographic_projection: abi::FALSE,
        motion_vectors_dilated: abi::FALSE,
        motion_vectors_jittered: abi::boolean(vectors_jittered),
        min_relative_linear_depth_object_separation: 40.0,
    }
}

#[cfg(test)]
mod streamline_camera_tests {
    use super::{
        Camera, IDENTITY, StreamlineCameraConstants, StreamlineProjection, View, streamline_camera,
        streamline_constants,
    };

    const NEAR: f32 = 0.2;
    const FAR: f32 = 900.0;
    const FOV_DEGREES: f32 = 60.0;

    /// A camera at `at`, turned by `yaw` radians about its up axis; the
    /// dispatch's depth inverted (its two planes swapped), as the title's.
    fn view(at: [f32; 3], yaw: f32) -> View {
        let (s, c) = yaw.sin_cos();
        let camera = Camera {
            matrix: [[c, 0.0, -s, 0.0], [0.0, 1.0, 0.0, 0.0], [s, 0.0, c, 0.0], [at[0], at[1], at[2], 1.0]],
            near: NEAR,
            far: FAR,
            fov_degrees: FOV_DEGREES,
            aspect: 16.0 / 9.0,
        };
        View::of_dispatch(&camera, [FAR, NEAR], FOV_DEGREES.to_radians(), true).expect("a camera")
    }

    fn projection() -> StreamlineProjection {
        StreamlineProjection::new([FAR, NEAR], FOV_DEGREES.to_radians(), [1280, 720], true).unwrap()
    }

    /// A point of the world in a view's clip space, divided.
    fn seen(view: &View, point: [f64; 3]) -> [f64; 3] {
        let p = [point[0], point[1], point[2], 1.0];
        let through = |m: &[[f64; 4]; 4], v: [f64; 4]| [0, 1, 2, 3].map(|j| (0..4).map(|k| v[k] * m[k][j]).sum::<f64>());
        let clip = through(&view.to_clip, through(&view.from_world, p));
        [clip[0] / clip[3], clip[1] / clip[3], clip[2] / clip[3]]
    }

    fn through(m: &[[f32; 4]; 4], v: [f64; 3]) -> [f64; 3] {
        let p = [v[0], v[1], v[2], 1.0];
        let out = [0, 1, 2, 3].map(|j| (0..4).map(|k| p[k] * f64::from(m[k][j])).sum::<f64>());
        [out[0] / out[3], out[1] / out[3], out[2] / out[3]]
    }

    #[test]
    fn a_moving_camera_gives_streamline_the_transform_between_its_two_frames() {
        // A point at rest in the world, seen by a camera that moved
        // and turned between two frames.
        let (earlier, now) = (view([10.0, 2.0, 5.0], 0.10), view([10.6, 2.0, 4.1], 0.14));
        let (camera, anew) = streamline_camera(Some(Some(earlier)), Some(now));
        assert!(!anew);
        let constants = StreamlineCameraConstants::of(camera.as_ref(), &projection());
        assert_ne!(constants.clip_to_prev_clip, IDENTITY);
        let point = [12.0, 3.0, -20.0];
        let (was, is) = (seen(&earlier, point), seen(&now, point));
        assert!(is[0].abs() < 1.0 && is[1].abs() < 1.0 && (0.0..1.0).contains(&is[2]), "the point is in view: {is:?}");
        assert!((was[0] - is[0]).abs() > 0.01, "the point moved on screen");
        for (got, want) in through(&constants.clip_to_prev_clip, is).into_iter().zip(was) {
            assert!((got - want).abs() < 1e-3, "clip to earlier clip: {got} for {want}");
        }
        for (got, want) in through(&constants.prev_clip_to_clip, was).into_iter().zip(is) {
            assert!((got - want).abs() < 1e-3, "earlier clip to clip: {got} for {want}");
        }
        // The camera in the world, looking down its negative third axis.
        let [right, up, forward, at] = constants.axes;
        assert_eq!(at, [10.6, 2.0, 4.1]);
        assert_eq!(up, [0.0, 1.0, 0.0]);
        assert!((right[0] - 0.14f32.cos()).abs() < 1e-6 && (forward[2] + 0.14f32.cos()).abs() < 1e-6);
        assert_eq!(constants.to_clip[2][3], -1.0);
        assert_eq!((constants.near, constants.far), (NEAR, FAR));
    }

    #[test]
    fn a_camera_at_rest_gives_streamline_identities() {
        let now = view([1.0, 2.0, 3.0], 0.5);
        let (camera, anew) = streamline_camera(Some(Some(now)), Some(now));
        assert!(!anew);
        let constants = StreamlineCameraConstants::of(camera.as_ref(), &projection());
        for (row, identity) in constants.clip_to_prev_clip.iter().zip(IDENTITY) {
            for (got, want) in row.iter().zip(identity) {
                assert!((got - want).abs() < 1e-4, "{:?}", constants.clip_to_prev_clip);
            }
        }
    }

    #[test]
    fn streamline_constants_use_invalid_float_for_motion_vectors_invalid_value() {
        let projection = StreamlineProjection {
            to_clip: IDENTITY,
            from_clip: IDENTITY,
            near: 0.1,
            far: 1000.0,
            fov: 1.0,
            aspect: 16.0 / 9.0,
        };
        let c = streamline_constants(
            None,
            &projection,
            [0.0, 0.0],
            [-1920.0, -1080.0],
            [1920, 1080],
            true,
            false,
            false,
        );
        assert_eq!(c.motion_vectors_invalid_value, crate::slfg::abi::INVALID_FLOAT);
        assert_ne!(c.motion_vectors_invalid_value, 0.0);
    }

    #[test]
    fn streamline_history_starts_anew_when_the_camera_comes_or_goes() {
        let now = view([0.0, 0.0, 0.0], 0.0);
        // The first frame after none: no earlier camera, identities, anew.
        let (camera, anew) = streamline_camera(None, Some(now));
        assert!(anew && camera.is_some_and(|c| c.earlier.is_none()));
        let constants = StreamlineCameraConstants::of(camera.as_ref(), &projection());
        assert_eq!(constants.clip_to_prev_clip, IDENTITY);
        assert_eq!(constants.prev_clip_to_clip, IDENTITY);
        // The camera comes, and goes.
        let (camera, anew) = streamline_camera(Some(None), Some(now));
        assert!(anew && camera.is_some_and(|c| c.earlier.is_none()));
        let (camera, anew) = streamline_camera(Some(Some(now)), None);
        assert!(anew && camera.is_none());
        // No camera on either frame: as before, nothing anew.
        let (camera, anew) = streamline_camera(Some(None), None);
        assert!(!anew && camera.is_none());
    }

    #[test]
    fn streamline_without_a_camera_gets_the_dispatch_projection_and_identities() {
        let projection = projection();
        let constants = StreamlineCameraConstants::of(None, &projection);
        assert_eq!(constants.clip_to_prev_clip, IDENTITY);
        assert_eq!(constants.prev_clip_to_clip, IDENTITY);
        assert_eq!(constants.to_clip, projection.to_clip);
        assert_eq!(constants.from_clip, projection.from_clip);
        assert_eq!(constants.axes, [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0], [0.0, 0.0, 0.0]]);
    }
}

#[cfg(test)]
mod card_time_tests {
    use super::{CARD_KEPT, CARD_SHOWN, Generator, ran_in_order};

    /// The card's time is summed by a mark's name: two kinds of work under
    /// one name are one row, and a name changed changes the rows a report
    /// is read by.
    #[test]
    fn each_generator_and_each_list_of_ours_has_a_card_name_of_its_own() {
        let mut names: Vec<&str> = Generator::ALL.iter().map(|g| g.card_name()).collect();
        names.extend([CARD_KEPT, CARD_SHOWN]);
        let wanted = [
            "layer: DLSS frame generation",
            "layer: FSR frame generation",
            "layer: MVFG frame generation",
            "layer: frame generation's copies of the title's picture",
            "layer: frame generation's pictures into the window",
        ];
        assert_eq!(names, wanted);
    }

    /// The profiler's row takes zones in the order the card ran them.
    #[test]
    fn lists_that_have_run_land_in_the_order_they_ran() {
        // By place: run fifth, never run, run third, still to run, run fourth.
        let sent = [5, 0, 3, 7, 4];
        assert_eq!(ran_in_order(sent.into_iter(), 6), [2, 4, 0]);
        assert_eq!(ran_in_order(sent.into_iter(), 7), [2, 4, 0, 3]);
        assert_eq!(ran_in_order(sent.into_iter(), 2), [0usize; 0]);
    }

    #[test]
    fn direct_copy_to_swapchain_requires_matching_size_and_format() {
        use super::can_copy_whole;
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM,
        };
        let rgba = DXGI_FORMAT_R8G8B8A8_UNORM;
        let bgra = DXGI_FORMAT_B8G8R8A8_UNORM;
        assert!(can_copy_whole((1920, 1080, rgba.0), [1920, 1080], rgba, false, false));
        assert!(!can_copy_whole((1920, 1080, rgba.0), [1920, 1080], bgra, false, false));
        assert!(!can_copy_whole((1920, 1080, rgba.0), [2560, 1440], rgba, false, false));
        assert!(!can_copy_whole((1920, 1080, rgba.0), [1920, 1080], rgba, true, false));
        assert!(!can_copy_whole((1920, 1080, rgba.0), [1920, 1080], rgba, false, true));
    }

    #[test]
    fn frame_generation_stands_down_without_upscaler_for_all_generators() {
        use super::{effective_asked_count, resolve_wanted};
        // Every generator stands down to 0 when no layer upscaler is active.
        for generator in Generator::ALL {
            assert_eq!(resolve_wanted(generator, Some(1), 1, false), (generator, 0));
            assert_eq!(resolve_wanted(generator, Some(5), 3, false), (generator, 0));
            assert_eq!(resolve_wanted(generator, None, 1, false), (generator, 0));
        }
        // With an upscaler active, requested counts clamp to offered max.
        assert_eq!(resolve_wanted(Generator::Dlss, Some(3), 2, true), (Generator::Dlss, 2));
        assert_eq!(resolve_wanted(Generator::Dlss, Some(1), 3, true), (Generator::Dlss, 1));
        assert_eq!(resolve_wanted(Generator::Fsr, Some(1), 1, true), (Generator::Fsr, 1));
        assert_eq!(resolve_wanted(Generator::Fsr, Some(1), 3, true), (Generator::Fsr, 1));
        assert_eq!(resolve_wanted(Generator::Mvfg, Some(5), 3, true), (Generator::Mvfg, 3));
        // No generator offered -> 0 even when upscaler is active.
        assert_eq!(resolve_wanted(Generator::Fsr, None, 1, true), (Generator::Fsr, 0));
        // Streamline / Reflex effective asked_count also stands down without upscaler.
        assert_eq!(effective_asked_count(0, false), 0);
        assert_eq!(effective_asked_count(1, false), 0);
        assert_eq!(effective_asked_count(3, false), 0);
        assert_eq!(effective_asked_count(0, true), 0);
        assert_eq!(effective_asked_count(1, true), 1);
        assert_eq!(effective_asked_count(3, true), 3);
    }

    #[test]
    fn refused_cooldown_expires_and_does_not_block_other_configs() {
        use super::{Made, REFUSED_RETRY_AFTER, refused_cooldown_active};
        use std::time::{Duration, Instant};

        let a = Made {
            generator: Generator::Dlss,
            picture: (1920, 1080, 28),
            render: [1280, 720],
            flags: 0,
        };
        let b = Made {
            picture: (2560, 1440, 28),
            ..a
        };
        let t0 = Instant::now();
        assert!(!refused_cooldown_active(None, a, t0));
        assert!(refused_cooldown_active(Some((a, t0)), a, t0));
        assert!(refused_cooldown_active(
            Some((a, t0)),
            a,
            t0 + REFUSED_RETRY_AFTER - Duration::from_millis(1)
        ));
        assert!(!refused_cooldown_active(Some((a, t0)), a, t0 + REFUSED_RETRY_AFTER));
        assert!(!refused_cooldown_active(Some((a, t0)), b, t0));
    }
}

#[cfg(test)]
mod midframe_tests {
    use super::{Duration, Instant, Midframe};

    #[test]
    fn midframe_converges_when_kept_too_late_or_too_early() {
        let mut mid = Midframe::new();
        let mut t = Instant::now();
        mid.record_gpu_completion(t, true, false);
        // Simulate Kept consistently finishing too late (20 ms after Gen, 5 ms before next Gen).
        for _ in 0..10 {
            t += Duration::from_millis(20);
            mid.record_gpu_completion(t, false, true);
            t += Duration::from_millis(5);
            mid.record_gpu_completion(t, true, false);
        }
        assert!(mid.split_frac < 0.35, "split_frac should move earlier when Kept lands late: {}", mid.split_frac);
        assert!(mid.split_frac >= 0.10, "split_frac must stay clamped >= 0.10");

        // Now simulate Kept consistently finishing too early (4 ms after Gen, 21 ms before next Gen).
        let before = mid.split_frac;
        for _ in 0..40 {
            t += Duration::from_millis(4);
            mid.record_gpu_completion(t, false, true);
            t += Duration::from_millis(21);
            mid.record_gpu_completion(t, true, false);
        }
        assert!(mid.split_frac > before + 0.30, "split_frac should move later when Kept lands early: {}", mid.split_frac);
        assert!(mid.split_frac <= 0.90, "split_frac must stay clamped <= 0.90");
    }

    #[test]
    fn midframe_ignores_timer_frames_for_split_adjustment() {
        let mut mid = Midframe::new();
        let mut t = Instant::now();
        mid.record_gpu_completion(t, true, false);
        for _ in 0..10 {
            t += Duration::from_millis(22);
            mid.record_gpu_completion(t, false, false);
            t += Duration::from_millis(3);
            mid.record_gpu_completion(t, true, false);
        }
        assert_eq!(mid.split_frac, 0.50, "non-injected timer frames must not alter split_frac");
    }

    #[test]
    fn midframe_arms_only_for_2x_with_enough_lists() {
        let mut mid = Midframe::new();
        assert_eq!(mid.arm_for_next_frame(2, 1), 0, "tiny frames should not arm midframe");
        assert_eq!(mid.arm_for_next_frame(200, 2), 0, "3x+ should stay on the existing pacer");
        let target = mid.arm_for_next_frame(200, 1);
        assert!(target > 0 && target <= 200, "2x with enough lists should arm within frame bounds: {target}");
    }

    #[test]
    fn midpoint_pacer_switch_and_vkd3d_default() {
        use super::{midframe_decide, midframe_default, parse_midpoint_pacer};
        assert_eq!(parse_midpoint_pacer(None), None);
        assert_eq!(parse_midpoint_pacer(Some("")), None);
        assert_eq!(parse_midpoint_pacer(Some("   ")), None);
        assert_eq!(parse_midpoint_pacer(Some("maybe")), None);
        assert_eq!(parse_midpoint_pacer(Some("0")), Some(false));
        assert_eq!(parse_midpoint_pacer(Some("off")), Some(false));
        assert_eq!(parse_midpoint_pacer(Some("false")), Some(false));
        assert_eq!(parse_midpoint_pacer(Some("no")), Some(false));
        assert_eq!(parse_midpoint_pacer(Some("1")), Some(true));
        assert_eq!(parse_midpoint_pacer(Some("on")), Some(true));
        assert_eq!(parse_midpoint_pacer(Some("true")), Some(true));
        assert_eq!(parse_midpoint_pacer(Some("YES")), Some(true));

        // Default: off on native Windows, on under vkd3d-proton.
        assert!(!midframe_default(false), "native Windows: default off");
        assert!(midframe_default(true), "vkd3d-proton: default on");

        // Unset uses the default; explicit 0/1 overrides on either platform.
        assert!(!midframe_decide(None, false), "unset on native Windows: off");
        assert!(midframe_decide(None, true), "unset under vkd3d-proton: on");
        assert!(midframe_decide(Some(true), false), "explicit 1 on native Windows: on");
        assert!(!midframe_decide(Some(false), true), "explicit 0 under vkd3d-proton: off");
        assert!(!midframe_decide(Some(false), false), "explicit 0 on native Windows: off");
        assert!(midframe_decide(Some(true), true), "explicit 1 under vkd3d-proton: on");
    }

    #[test]
    fn midframe_safety_deadline_matches_gen_completed_plus_step() {
        use super::midframe_safety_deadline;
        let since = Instant::now();
        let interval = Duration::from_millis(30);
        let step = interval / 2; // 15 ms
        // Borderline CPU/GPU case: Gen(N) finishes after 10 ms (took >= step/2).
        // Safety deadline must be Gen_completed + step (25 ms), not 1.5 * interval (45 ms).
        let took = Duration::from_millis(10);
        let deadline = midframe_safety_deadline(since, took, step);
        assert_eq!(deadline.duration_since(since), Duration::from_millis(25));
        assert!(deadline < since + interval.mul_f32(1.5));
    }

    #[test]
    fn midframe_anchor_wait_limit_bounds_midframe_and_preserves_plain_cap() {
        use super::{anchor_wait_cap_with, anchor_wait_limit};
        let interval = Duration::from_millis(33);
        let most = anchor_wait_cap_with(interval, 1, false);
        assert_eq!(anchor_wait_limit(interval, most, false), most);

        let limit = anchor_wait_limit(interval, most, true);
        assert_eq!(limit, Duration::from_millis(250));
        assert!(limit > most);

        assert_eq!(
            anchor_wait_limit(Duration::from_millis(100), Duration::from_millis(45), true),
            Duration::from_millis(400)
        );

        let large_most = Duration::from_millis(500);
        assert_eq!(anchor_wait_limit(interval, large_most, true), large_most);
    }

    // A 32 ms title frame at 2x (16 ms step): the card made the generated
    // picture 1 ms after it was sent, and the batch that crosses the target
    // comes at 2 ms, before the pacer has looked. The title's picture must
    // not follow the generated one by 2 ms.
    #[test]
    fn midframe_crossing_before_the_pacer_looks_leaves_a_shallow_queue_alone() {
        use super::{Crossing, crossing};
        let step = Duration::from_millis(16);
        let ms = Duration::from_millis;
        assert_eq!(crossing(Some((true, ms(2))), step), Crossing::Shallow);
        // Not made yet, 2 ms in: a shallow queue's picture may be made the
        // next moment, a deep one's not for half a step. Nothing is shown.
        assert_eq!(crossing(Some((false, ms(2))), step), Crossing::Wait);
        // Half a step gone: deep, as the pacer has it.
        assert_eq!(crossing(Some((false, ms(8))), step), Crossing::Inject);
        assert_eq!(crossing(Some((true, ms(9))), step), Crossing::Inject);
        // The pacer looked first and left the target armed: deep.
        assert_eq!(crossing(None, step), Crossing::Inject);
    }

    // A 32 ms title frame at 2x (16 ms step) whose generated picture took
    // 6.5 ms to prepare: sent 6.5 ms after the title's present, made by an
    // idle card 1 ms later. More than half a step has passed since the
    // present when either thread looks, but the queue is shallow, and the
    // title's picture must follow the generated one by a step whichever
    // looks first: not by 2 ms.
    #[test]
    fn midframe_preparation_time_is_not_queue_time_whichever_thread_looks_first() {
        use super::{Crossing, PaceAnchor, Shown, VecDeque, anchor_wait_cap_with, armed_deadlines_on, crossing, queue_time};
        let us = Duration::from_micros;
        let step = us(16_000);
        let present = Instant::now();
        let anchor = PaceAnchor {
            fence_value: 7,
            batch_id: 1,
            base: present,
            sent: present + us(6_500),
            interval: step * 2,
            each: 1,
        };
        let made_at = us(7_500);
        let kept = |waiting: &VecDeque<(Instant, Shown)>| waiting.back().unwrap().0.duration_since(present);
        let waits = || VecDeque::from([(present + step, Shown::Kept)]);

        // The batch first: it crosses the target 8.5 ms after the present,
        // 2 ms after the picture was sent. Shallow: it takes nothing.
        let crossed = present + us(8_500);
        let since_sent = crossed.duration_since(anchor.sent);
        assert_eq!(since_sent, us(2_000));
        assert_eq!(crossing(Some((true, since_sent)), step), Crossing::Shallow);
        // The control, the time counted from the present as before: deep,
        // the title's picture 2 ms behind the generated one.
        assert_eq!(crossing(Some((true, crossed.duration_since(present))), step), Crossing::Inject);
        // The pacer then looks at 9.5 ms with the target disarmed.
        let mut waiting = waits();
        let took = us(9_500);
        let shift = took.min(anchor_wait_cap_with(step * 2, 1, false));
        for (at, _) in &mut waiting {
            *at += shift;
        }
        assert_eq!(kept(&waiting), us(25_500));
        assert!(kept(&waiting) >= made_at + step);

        // The pacer first, at 7.5 ms, with the target armed: 1 ms on the
        // queue, shallow, and its own timer shows the title's picture.
        let mut waiting = waits();
        let took = made_at;
        let queued = queue_time(took, &anchor);
        assert_eq!(queued, us(1_000));
        assert!(
            armed_deadlines_on(&mut waiting, |(at, _)| Some(at), present, took, queued, step),
            "shallow: disarmed"
        );
        assert_eq!(kept(&waiting), us(23_500));
        assert!(kept(&waiting) >= made_at + step);
        let mut mid = Midframe::new();
        mid.note_queue_depth(queued, step);
        assert_eq!(mid.target_for_present(100), 0, "and the next frame starts disarmed");

        // The observation the pacer drains carries the same time.
        let mut mid = Midframe::new();
        mid.push_observe(anchor.fence_value, anchor.sent, true, false);
        mid.drain_completed_at(anchor.fence_value, present + made_at, step);
        assert_eq!(mid.target_for_present(100), 0);
    }

    // The same preparation in front of a busy card: the picture is made
    // 10 ms after it was sent. Deep in both orders, as before.
    #[test]
    fn midframe_a_deep_queue_stays_deep_behind_a_preparation() {
        use super::{Crossing, PaceAnchor, Shown, VecDeque, armed_deadlines_on, crossing, queue_time};
        let us = Duration::from_micros;
        let step = us(16_000);
        let present = Instant::now();
        let anchor = PaceAnchor {
            fence_value: 7,
            batch_id: 1,
            base: present,
            sent: present + us(6_500),
            interval: step * 2,
            each: 1,
        };

        // The batch crosses 8 ms after the picture was sent, not made yet.
        assert_eq!(crossing(Some((false, us(8_000))), step), Crossing::Inject);
        // Early in that wait it leaves the picture alone.
        assert_eq!(crossing(Some((false, us(2_000))), step), Crossing::Wait);

        // The pacer sees it made 16.5 ms after the present, 10 ms on the queue.
        let took = us(16_500);
        let queued = queue_time(took, &anchor);
        assert_eq!(queued, us(10_000));
        let mut waiting = VecDeque::from([(present + step, Shown::Kept)]);
        assert!(
            !armed_deadlines_on(&mut waiting, |(at, _)| Some(at), present, took, queued, step),
            "deep: stays armed"
        );
        assert_eq!(waiting.back().unwrap().0.duration_since(present), took + step);
        let mut mid = Midframe::new();
        mid.note_queue_depth(queued, step);
        assert_eq!(mid.target_for_present(100), 100);

        // A picture sent with no preparation: both times are the same.
        let at_once = PaceAnchor { fence_value: 8, batch_id: 1, base: present, sent: present, interval: step * 2, each: 1 };
        assert_eq!(queue_time(us(3_000), &at_once), us(3_000));
        // A clock read out of order never underflows.
        let odd = PaceAnchor { fence_value: 9, batch_id: 1, base: present + us(5), sent: present, interval: step * 2, each: 1 };
        assert_eq!(queue_time(us(3_000), &odd), us(3_000));
        assert_eq!(queue_time(us(1_000), &anchor), Duration::ZERO);
    }

    // A fence that stalls: what the card has not completed in a second is
    // let go unrecorded, so the pacer does not go on looking for it every
    // 500 us, and a completion behind it is still taken.
    #[test]
    fn midframe_lets_go_of_a_sample_the_card_never_completes() {
        use super::OBSERVE_STALE;
        let ms = Duration::from_millis;
        let step = ms(16);
        let t0 = Instant::now();
        let mut mid = Midframe::new();
        mid.push_observe(10, t0, true, false);
        mid.push_observe(11, t0 + ms(8), false, true);

        // Not completed and young: both stay.
        mid.drain_completed_at(9, t0 + OBSERVE_STALE - ms(1), step);
        assert_eq!(mid.observe.len(), 2);
        // The first is a second old: let go. The second is 8 ms younger.
        mid.drain_completed_at(9, t0 + OBSERVE_STALE, step);
        assert_eq!(mid.observe.len(), 1);
        assert!(mid.last_gpu_gen.is_none(), "not recorded as a completion");
        assert!(!mid.shallow_queue, "and no judgement of the queue from it");
        mid.drain_completed_at(9, t0 + OBSERVE_STALE + ms(8), step);
        assert!(mid.observe.is_empty());
        assert!(mid.last_gpu_kept.is_none());

        // A stale one in front of a completed one: the completed is recorded.
        mid.push_observe(12, t0, true, false);
        mid.push_observe(13, t0 + OBSERVE_STALE, false, false);
        let now = t0 + OBSERVE_STALE + ms(5);
        mid.drain_completed_at(11, now, step);
        assert_eq!(mid.observe.len(), 1, "12 let go, 13 not completed yet");
        mid.drain_completed_at(13, now + ms(1), step);
        assert!(mid.observe.is_empty());
        assert_eq!(mid.last_gpu_kept, Some(now + ms(1)));
    }

    #[test]
    fn midframe_disarms_on_shallow_queue_and_rearms_when_deep() {
        let mut mid = Midframe::new();
        let target = mid.arm_for_next_frame(200, 1);
        assert!(target > 0);
        // Initially not marked shallow -> present() arms the target.
        assert_eq!(mid.target_for_present(target), target);

        // Shallow GPU queue (e.g. 30 FPS cap: Gen finishes in 3.5 ms < step/2 = 8.3 ms):
        // suppress MIDFRAME_TARGET so graphics_submitted() cannot hijack Kept early.
        let step = Duration::from_micros(16_667);
        mid.note_queue_depth(Duration::from_micros(3_500), step);
        assert_eq!(mid.target_for_present(target), 0);

        // Deep GPU queue (GPU-bound: Gen takes 12 ms >= step/2): re-arm for next present.
        mid.note_queue_depth(Duration::from_millis(12), step);
        assert_eq!(mid.target_for_present(target), target);

        // `drain_completed_at` also clears `shallow_queue` when GPU depth recovers
        // (e.g. when `XIAOHU_FG_PACE_MADE=0` leaves `p.anchor` unset), and `reset_for_mode_switch`
        // clears stale observations across `2x <-> 3x+` transitions.
        let t0 = Instant::now();
        mid.push_observe(10, t0, true, false);
        mid.drain_completed_at(10, t0 + Duration::from_millis(2), step);
        assert_eq!(mid.target_for_present(target), 0);

        mid.push_observe(11, t0 + Duration::from_millis(20), true, false);
        mid.drain_completed_at(11, t0 + Duration::from_millis(32), step);
        assert_eq!(mid.target_for_present(target), target);

        mid.push_observe(12, t0 + Duration::from_millis(40), true, false);
        mid.note_queue_depth(Duration::from_millis(1), step);
        mid.reset_for_mode_switch();
        assert!(mid.observe.is_empty());
        assert_eq!(mid.target_for_present(target), target);
    }

    #[test]
    fn midframe_disabled_submissions_do_not_accumulate_or_corrupt_initial_ema() {
        use super::{
            AtomicU64, MidframePacked, MidframeState, Relaxed, midframe_finish_frame,
            midframe_record_lists,
        };
        let word = AtomicU64::new(MidframePacked::new(0, MidframeState::Disabled, 0).encode());
        let mut mid = Midframe::new();

        for _ in 0..50 {
            for _ in 0..4 {
                assert_eq!(midframe_record_lists(&word, 50), None);
            }
        }
        assert_eq!(
            MidframePacked::decode(word.load(Relaxed)).lists,
            0,
            "MIDFRAME lists must stay 0 while manual 2x FG splitting is disabled"
        );

        let frame1 = midframe_finish_frame(&word, &mut mid, 1, true);
        assert_eq!(frame1, MidframeState::Counting);
        assert_eq!(
            mid.prev_lists, 0.0,
            "initial EMA on enable must not absorb frames submitted while disabled"
        );
        assert_eq!(MidframePacked::decode(word.load(Relaxed)).lists, 0);

        for _ in 0..4 {
            assert_eq!(midframe_record_lists(&word, 50), None);
        }
        assert_eq!(MidframePacked::decode(word.load(Relaxed)).lists, 200);

        let frame2 = midframe_finish_frame(&word, &mut mid, 1, true);
        assert_eq!(mid.prev_lists, 200.0);
        assert_eq!(frame2, MidframeState::Armed(100));
    }

    #[test]
    fn midframe_counts_full_frame_after_injection_and_on_shallow_queue() {
        use super::{
            Acquire, AtomicU64, MidframePacked, MidframeState, Relaxed,
            disarm_midframe_injection_word, midframe_finish_frame, midframe_record_lists,
        };
        let word = AtomicU64::new(MidframePacked::new(0, MidframeState::Armed(100), 0).encode());
        let mut mid = Midframe::new();
        assert_eq!(mid.arm_for_next_frame(200, 1), 100);

        assert_eq!(midframe_record_lists(&word, 40), None);
        assert_eq!(midframe_record_lists(&word, 40), None);
        let (total, epoch) = midframe_record_lists(&word, 40).expect("should hit armed target at 120");
        assert_eq!(total, 120);

        assert!(disarm_midframe_injection_word(&word, Some(epoch)));
        let after_disarm = MidframePacked::decode(word.load(Acquire));
        assert_eq!(after_disarm.state, MidframeState::Counting);
        assert!(!after_disarm.state.is_armed());

        assert_eq!(midframe_record_lists(&word, 80), None);
        assert_eq!(
            MidframePacked::decode(word.load(Relaxed)).lists,
            200,
            "tail submissions after midframe injection must still count toward the frame total"
        );

        let next = midframe_finish_frame(&word, &mut mid, 1, true);
        assert_eq!(mid.prev_lists, 200.0);
        assert_eq!(next, MidframeState::Armed(100));

        mid.note_queue_depth(Duration::from_millis(1), Duration::from_millis(16));
        let shallow = midframe_finish_frame(&word, &mut mid, 1, true);
        assert_eq!(shallow, MidframeState::Counting);
        assert!(!shallow.is_armed());

        assert_eq!(midframe_record_lists(&word, 160), None);
        assert_eq!(MidframePacked::decode(word.load(Relaxed)).lists, 160);

        mid.note_queue_depth(Duration::from_millis(12), Duration::from_millis(16));
        let rearmed = midframe_finish_frame(&word, &mut mid, 1, true);
        assert!((mid.prev_lists - 194.0).abs() < 1e-9);
        assert_eq!(rearmed, MidframeState::Armed(97));
    }

    #[test]
    fn midframe_disable_and_reenable_cycles_reset_cleanly_without_stale_counts() {
        use super::{
            Acquire, AtomicU64, MidframePacked, MidframeState, Relaxed, disable_midframe_word,
            disarm_midframe_injection_word, midframe_finish_frame, midframe_record_lists,
        };
        let word = AtomicU64::new(MidframePacked::new(0, MidframeState::Disabled, 0).encode());
        let mut mid = Midframe::new();

        // Disabled -> disarm stays Disabled (never turns into Counting).
        assert!(!disarm_midframe_injection_word(&word, None));
        assert_eq!(MidframePacked::decode(word.load(Acquire)).state, MidframeState::Disabled);

        // Enable -> Frame 1 (bootstrap) -> Frame 2 (200 lists -> armed at 100).
        assert_eq!(midframe_finish_frame(&word, &mut mid, 1, true), MidframeState::Counting);
        assert_eq!(midframe_record_lists(&word, 200), None);
        assert_eq!(
            midframe_finish_frame(&word, &mut mid, 1, true),
            MidframeState::Armed(100)
        );

        // 3x FG (each == 2) disables counting and clears residual counts.
        assert_eq!(midframe_finish_frame(&word, &mut mid, 2, true), MidframeState::Disabled);
        assert_eq!(midframe_record_lists(&word, 200), None);
        assert_eq!(MidframePacked::decode(word.load(Relaxed)).lists, 0);

        // Explicit disable + 30 disabled frames + synthetic Disabled residual count.
        disable_midframe_word(&word);
        for _ in 0..30 {
            assert_eq!(midframe_record_lists(&word, 200), None);
        }
        assert_eq!(MidframePacked::decode(word.load(Relaxed)).lists, 0);
        let disabled_epoch = MidframePacked::decode(word.load(Relaxed)).epoch;
        word.store(
            MidframePacked::new(disabled_epoch, MidframeState::Disabled, 37).encode(),
            Relaxed,
        );

        // Re-enable with a fresh Midframe: Frame 1 must discard any residual while Disabled.
        let mut fresh_mid = Midframe::new();
        let reenable_frame1 = midframe_finish_frame(&word, &mut fresh_mid, 1, true);
        assert_eq!(reenable_frame1, MidframeState::Counting);
        assert_eq!(fresh_mid.prev_lists, 0.0);
        assert_eq!(MidframePacked::decode(word.load(Relaxed)).lists, 0);

        // Frame 2 measures 120 lists cleanly.
        assert_eq!(midframe_record_lists(&word, 120), None);
        let reenable_frame2 = midframe_finish_frame(&word, &mut fresh_mid, 1, true);
        assert_eq!(fresh_mid.prev_lists, 120.0);
        assert_eq!(reenable_frame2, MidframeState::Armed(60));
    }

    #[test]
    fn midframe_state_round_trip_and_bounds() {
        use super::{
            MIDFRAME_COUNTING, MIDFRAME_GEN_MASK, MIDFRAME_MAX_COUNT, MidframePacked,
            MidframeState, next_midframe_gen,
        };
        for state in [
            MidframeState::Disabled,
            MidframeState::Counting,
            MidframeState::Armed(1),
            MidframeState::Armed(100),
            MidframeState::Armed(MIDFRAME_COUNTING - 1),
        ] {
            assert_eq!(MidframeState::decode_raw(state.encode_raw()), state);
        }
        for (epoch, lists) in [(0, 0), (1, 17), (MIDFRAME_GEN_MASK, MIDFRAME_MAX_COUNT)] {
            let packed = MidframePacked::new(epoch, MidframeState::Armed(123), lists);
            assert_eq!(MidframePacked::decode(packed.encode()), packed);
        }
        assert_eq!(next_midframe_gen(MIDFRAME_GEN_MASK), 0);
        assert_eq!(MidframeState::for_present(0), MidframeState::Counting);
        assert_eq!(MidframeState::for_present(1), MidframeState::Armed(1));
        assert_eq!(
            MidframeState::for_present(usize::MAX),
            MidframeState::Armed(MIDFRAME_COUNTING - 1)
        );
        assert!(!MidframeState::Disabled.is_armed());
        assert!(!MidframeState::Counting.is_armed());
        assert!(MidframeState::Armed(1).is_armed());
    }

    #[test]
    fn midframe_active_disarmed_frame_keeps_counting_next_frame_sample() {
        use super::{
            Acquire, AtomicU64, MidframePacked, MidframeState, Relaxed, disable_midframe_word,
            disarm_midframe_injection_word, midframe_finish_frame, midframe_record_lists,
        };
        let word = AtomicU64::new(MidframePacked::new(0, MidframeState::Armed(100), 0).encode());
        let mut mid = Midframe::new();
        assert_eq!(mid.arm_for_next_frame(200, 1), 100);

        let (total, epoch) = midframe_record_lists(&word, 120).expect("crosses Armed(100)");
        assert_eq!(total, 120);
        assert!(disarm_midframe_injection_word(&word, Some(epoch)));
        assert_eq!(midframe_record_lists(&word, 80), None);
        assert_eq!(MidframePacked::decode(word.load(Relaxed)).lists, 200);

        // `each == 1 && !arm` (e.g., `p.sent <= before` in `present()`) must keep
        // counting rather than transitioning to Disabled.
        let disarmed = midframe_finish_frame(&word, &mut mid, 1, false);
        assert_eq!(disarmed, MidframeState::Counting);
        assert_eq!(MidframePacked::decode(word.load(Acquire)).state, MidframeState::Counting);
        assert!(!disarmed.is_armed());
        assert_eq!(mid.prev_lists, 200.0);
        assert_eq!(MidframePacked::decode(word.load(Relaxed)).lists, 0);

        // Next frame accumulates cleanly without injecting and feeds the EMA.
        assert_eq!(midframe_record_lists(&word, 80), None);
        assert_eq!(midframe_record_lists(&word, 80), None);
        assert_eq!(MidframePacked::decode(word.load(Relaxed)).lists, 160);

        let rearmed = midframe_finish_frame(&word, &mut mid, 1, true);
        assert!((mid.prev_lists - 194.0).abs() < 1e-9);
        assert_eq!(rearmed, MidframeState::Armed(97));

        // Transitioning from Disabled on an active-but-disarmed frame (`each == 1 && !arm`)
        // must discard any residual count and still leave state in Counting for the next frame.
        disable_midframe_word(&word);
        let disabled_epoch = MidframePacked::decode(word.load(Relaxed)).epoch;
        word.store(
            MidframePacked::new(disabled_epoch, MidframeState::Disabled, 37).encode(),
            Relaxed,
        );
        let mut fresh_mid = Midframe::new();
        let boot_disarmed = midframe_finish_frame(&word, &mut fresh_mid, 1, false);
        assert_eq!(boot_disarmed, MidframeState::Counting);
        assert_eq!(fresh_mid.prev_lists, 0.0);
        assert_eq!(MidframePacked::decode(word.load(Relaxed)).lists, 0);

        assert_eq!(midframe_record_lists(&word, 120), None);
        let boot_next = midframe_finish_frame(&word, &mut fresh_mid, 1, true);
        assert_eq!(fresh_mid.prev_lists, 120.0);
        assert_eq!(boot_next, MidframeState::Armed(60));

        // Negative control: 3x+ FG (`each != 1 && !arm`) still transitions to Disabled.
        let multi_fg = midframe_finish_frame(&word, &mut fresh_mid, 2, false);
        assert_eq!(multi_fg, MidframeState::Disabled);
        assert_eq!(midframe_record_lists(&word, 50), None);
        assert_eq!(MidframePacked::decode(word.load(Relaxed)).lists, 0);
    }

    #[test]
    fn paused_submitter_after_disable_rollover_and_reenable_cannot_contaminate_next_frame() {
        use super::{
            Acquire, AtomicU64, MidframePacked, MidframeState, Relaxed, disable_midframe_word,
            disarm_midframe_injection_word, midframe_finish_frame, midframe_record_lists,
            midframe_record_lists_after_load,
        };
        let word = AtomicU64::new(MidframePacked::new(0, MidframeState::Armed(10), 0).encode());
        let initial_armed = MidframePacked::decode(word.load(Acquire));
        assert_eq!(initial_armed.state, MidframeState::Armed(10));

        // Paused submitter is suspended right after `load_acquire()`. Presenter disables,
        // rolls over, and re-enables into Counting.
        disable_midframe_word(&word);
        let mut mid = Midframe::new();
        let reenabled = midframe_finish_frame(&word, &mut mid, 1, true);
        assert_eq!(reenabled, MidframeState::Counting);
        assert_eq!(mid.prev_lists, 0.0);

        // Resuming the paused old-frame submitter must reject on generation mismatch.
        assert_eq!(midframe_record_lists_after_load(&word, initial_armed, 37), None);
        assert_eq!(MidframePacked::decode(word.load(Relaxed)).lists, 0);

        // Finishing the new frame must observe prev_lists == 0.0 (never 37.0).
        let after_counting = midframe_finish_frame(&word, &mut mid, 1, true);
        assert_eq!(after_counting, MidframeState::Counting);
        assert_eq!(mid.prev_lists, 0.0);

        // Same pause across re-enable into Armed(20): stale snapshot cannot inject or disarm.
        assert_eq!(midframe_record_lists(&word, 40), None);
        let armed_next = midframe_finish_frame(&word, &mut mid, 1, true);
        assert_eq!(armed_next, MidframeState::Armed(20));
        assert!(!disarm_midframe_injection_word(&word, Some(initial_armed.epoch)));
        assert_eq!(
            MidframePacked::decode(word.load(Acquire)).state,
            MidframeState::Armed(20),
            "stale trigger generation must not disarm a newer frame"
        );
        assert_eq!(midframe_record_lists_after_load(&word, initial_armed, 37), None);
        assert_eq!(MidframePacked::decode(word.load(Relaxed)).lists, 0);
    }
}

#[cfg(test)]
mod input_ring_tests {
    use super::{INPUT_RING_MOST, INPUT_RING_ON, RingPick, parse_input_ring, ring_pick};

    #[test]
    fn input_ring_switch_is_off_unless_asked() {
        for off in [None, Some(""), Some("0"), Some("off"), Some("false"), Some(" no "), Some("rubbish")] {
            assert_eq!(parse_input_ring(off), 0, "{off:?}");
        }
        for on in ["1", "on", "TRUE", " yes "] {
            assert_eq!(parse_input_ring(Some(on)), INPUT_RING_ON, "{on}");
        }
        assert_eq!(parse_input_ring(Some("2")), 2);
        assert_eq!(parse_input_ring(Some("8")), 8);
        assert_eq!(parse_input_ring(Some("99")), INPUT_RING_MOST);
    }

    #[test]
    fn a_pair_still_read_is_never_written_while_the_ring_has_room() {
        // Empty ring: make the first pair.
        assert_eq!(ring_pick(&[], 6, 0), RingPick::Make);
        // The only pair is idle: reuse it (the old single pair, without the race).
        assert_eq!(ring_pick(&[true], 6, 0), RingPick::Reuse(0));
        // The only pair is still read (Streamline tag, a pacer present): make another.
        assert_eq!(ring_pick(&[false], 6, 0), RingPick::Make);
        // Turns: the search starts after the pair written last.
        assert_eq!(ring_pick(&[true, true, true], 6, 1), RingPick::Reuse(1));
        assert_eq!(ring_pick(&[true, false, false], 6, 1), RingPick::Reuse(0));
        assert_eq!(ring_pick(&[false, false, true], 6, 0), RingPick::Reuse(2));
        // All read, room left: grow.
        assert_eq!(ring_pick(&[false; 5], 6, 3), RingPick::Make);
    }

    #[test]
    fn a_full_ring_writes_over_the_oldest_pair() {
        assert_eq!(ring_pick(&[false; 6], 6, 0), RingPick::Full(0));
        assert_eq!(ring_pick(&[false; 6], 6, 4), RingPick::Full(4));
        assert_eq!(ring_pick(&[false; 6], 6, 7), RingPick::Full(1));
        // A cap of 0 still allows one pair.
        assert_eq!(ring_pick(&[], 0, 0), RingPick::Make);
        assert_eq!(ring_pick(&[false], 0, 0), RingPick::Full(0));
    }

    #[test]
    fn idle_means_only_the_ring_holds_the_pair() {
        // The ring's test of "nothing reads it": the strong count of the shared pair.
        let pair = std::sync::Arc::new(());
        assert_eq!(std::sync::Arc::strong_count(&pair), 1);
        let held_by_list = pair.clone();
        assert_eq!(std::sync::Arc::strong_count(&pair), 2);
        drop(held_by_list);
        assert_eq!(std::sync::Arc::strong_count(&pair), 1);
    }

    #[test]
    fn select_ring_keep_mask_keeps_all_busy_slots_and_at_most_one_idle_spare() {
        use super::select_ring_keep_mask;
        // 2 busy (false) + 3 idle (true), keep 1 idle spare -> keeps both busy + first idle.
        assert_eq!(
            select_ring_keep_mask(&[false, true, false, true, true], 1),
            vec![true, true, true, false, false]
        );
        // All busy -> keeps all.
        assert_eq!(select_ring_keep_mask(&[false, false, false], 1), vec![true, true, true]);
        // Keep 0 spares (inactive FG) -> drops all idle, keeps busy.
        assert_eq!(
            select_ring_keep_mask(&[true, false, true], 0),
            vec![false, true, false]
        );
    }

    #[test]
    fn plan_input_ring_compaction_evicts_mismatched_and_trims_under_pressure() {
        use super::plan_input_ring_compaction;

        // Mismatched slots (key 2) are dropped whether idle or busy; matching slots (key 1) stay when calm.
        let slots = [(1u32, true), (2, true), (1, false), (2, false), (1, true)];
        assert_eq!(
            plan_input_ring_compaction(&slots, Some(&1), false, true),
            vec![true, false, true, false, true]
        );

        // Under pressure with active FG: drop mismatched, keep busy matching + at most 1 idle matching spare.
        assert_eq!(
            plan_input_ring_compaction(&slots, Some(&1), true, true),
            vec![true, false, true, false, false]
        );

        // Inactive FG: drop all idle slots (keep only busy matching).
        assert_eq!(
            plan_input_ring_compaction(&slots, Some(&1), false, false),
            vec![false, false, true, false, false]
        );
    }
}

/// Lowest accepted `XIAOHU_FG_MIN_FPS` threshold.
const MIN_FPS_FLOOR: f32 = 1.0;
/// Highest accepted `XIAOHU_FG_MIN_FPS` threshold.
const MIN_FPS_CEIL: f32 = 240.0;
/// Hysteresis margin above `XIAOHU_FG_MIN_FPS` required to re-enable frame
/// generation once paused (avoids ping-ponging when turning FG off frees a few
/// percent of GPU time).
pub(crate) const MIN_FPS_RESUME_MARGIN: f32 = 5.0;
/// Continuous time below `XIAOHU_FG_MIN_FPS` before pausing frame generation.
const MIN_FPS_PAUSE_HOLD: Duration = Duration::from_secs(3);
/// Continuous time at or above `XIAOHU_FG_MIN_FPS + MIN_FPS_RESUME_MARGIN`
/// before resuming frame generation.
const MIN_FPS_RESUME_HOLD: Duration = Duration::from_secs(3);
/// Continuous-time EWMA time constant (seconds) for smoothing real frame times.
const MIN_FPS_EMA_TAU_SECS: f64 = 0.4;
/// Present gaps longer than this (e.g. loading pauses or Alt-Tab) reset the
/// smoothing window and pending hold timers without changing the paused state.
const MIN_FPS_MAX_GAP: Duration = Duration::from_secs(2);
/// Ignore near-zero duplicate timestamps.
const MIN_FPS_MIN_DT: Duration = Duration::from_micros(100);
/// Per-sample upper clamp fed into the EWMA so an isolated hitch does not pin
/// the average for seconds.
const MIN_FPS_CLAMP_DT_SECS: f64 = 0.5;

/// `XIAOHU_FG_MIN_FPS` (alias `VICTORY_FG_MIN_FPS`), default off: minimum real
/// frame rate below which frame generation pauses automatically after
/// [`MIN_FPS_PAUSE_HOLD`], resuming once the real rate stays at or above
/// `min_fps + MIN_FPS_RESUME_MARGIN` for [`MIN_FPS_RESUME_HOLD`]. Read once at
/// startup and logged once.
pub(crate) fn min_fps_threshold() -> Option<f32> {
    static THRESHOLD: OnceLock<Option<f32>> = OnceLock::new();
    *THRESHOLD.get_or_init(|| {
        let raw = env_var("XIAOHU_FG_MIN_FPS", "VICTORY_FG_MIN_FPS");
        let parsed = parse_min_fps(raw.as_deref());
        match parsed {
            Some(min_fps) => {
                tracing::info!(
                    min_fps,
                    resume_fps = min_fps + MIN_FPS_RESUME_MARGIN,
                    pause_hold_secs = MIN_FPS_PAUSE_HOLD.as_secs(),
                    resume_hold_secs = MIN_FPS_RESUME_HOLD.as_secs(),
                    "frame generation: minimum real-FPS guard enabled (XIAOHU_FG_MIN_FPS)"
                );
            }
            None => {
                if let Some(bad) = raw.as_deref().filter(|v| !is_min_fps_off_word(v)) {
                    tracing::warn!(
                        value = bad.trim(),
                        "frame generation: ignoring invalid XIAOHU_FG_MIN_FPS value; guard disabled"
                    );
                }
                tracing::info!(
                    enabled = false,
                    "frame generation: minimum real-FPS guard disabled (XIAOHU_FG_MIN_FPS)"
                );
            }
        }
        parsed
    })
}

fn is_min_fps_off_word(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "" | "0" | "off" | "false" | "no"
    )
}

fn parse_min_fps(raw: Option<&str>) -> Option<f32> {
    let raw = raw?;
    if is_min_fps_off_word(raw) {
        return None;
    }
    let value = raw.trim().parse::<f32>().ok()?;
    if !value.is_finite() || value <= 0.0 {
        return None;
    }
    Some(value.clamp(MIN_FPS_FLOOR, MIN_FPS_CEIL))
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum MinFpsTransition {
    Paused { real_fps: f32 },
    Resumed { real_fps: f32 },
}

#[derive(Default)]
struct MinFpsGuard {
    last: Option<Instant>,
    ema_secs: Option<f64>,
    below_since: Option<Instant>,
    above_since: Option<Instant>,
    paused: bool,
}

impl MinFpsGuard {
    /// Updates the guard with one real title present at `now`. Returns
    /// `(state_changed, optional_log_transition)`.
    fn observe(&mut self, now: Instant, min_fps: f32, fg_requested: bool) -> (bool, Option<MinFpsTransition>) {
        if !fg_requested {
            let was_paused = self.paused;
            *self = Self::default();
            return (was_paused, None);
        }
        let Some(prev) = self.last.replace(now) else {
            return (false, None);
        };
        let dt = now.saturating_duration_since(prev);
        if dt < MIN_FPS_MIN_DT {
            return (false, None);
        }
        if dt > MIN_FPS_MAX_GAP {
            // Long pause/loading/Alt-Tab gap: drop the stale window without
            // flipping state on a single huge interval.
            self.ema_secs = None;
            self.below_since = None;
            self.above_since = None;
            return (false, None);
        }
        let dt_s = dt.as_secs_f64().min(MIN_FPS_CLAMP_DT_SECS);
        let ema = match self.ema_secs {
            Some(prev_ema) => {
                let alpha = 1.0 - (-dt_s / MIN_FPS_EMA_TAU_SECS).exp();
                prev_ema + alpha * (dt_s - prev_ema)
            }
            None => dt_s,
        };
        self.ema_secs = Some(ema);
        let real_fps = (1.0 / ema.max(1e-6)) as f32;
        if !self.paused {
            if real_fps < min_fps {
                let since = *self.below_since.get_or_insert(now);
                if now.saturating_duration_since(since) >= MIN_FPS_PAUSE_HOLD {
                    self.paused = true;
                    self.below_since = None;
                    self.above_since = None;
                    return (true, Some(MinFpsTransition::Paused { real_fps }));
                }
            } else {
                self.below_since = None;
            }
        } else {
            let resume_fps = min_fps + MIN_FPS_RESUME_MARGIN;
            if real_fps >= resume_fps {
                let since = *self.above_since.get_or_insert(now);
                if now.saturating_duration_since(since) >= MIN_FPS_RESUME_HOLD {
                    self.paused = false;
                    self.below_since = None;
                    self.above_since = None;
                    return (true, Some(MinFpsTransition::Resumed { real_fps }));
                }
            } else {
                self.above_since = None;
            }
        }
        (false, None)
    }
}

static MIN_FPS_PAUSED: AtomicBool = AtomicBool::new(false);
static MIN_FPS_GUARD: Mutex<MinFpsGuard> = Mutex::new(MinFpsGuard {
    last: None,
    ema_secs: None,
    below_since: None,
    above_since: None,
    paused: false,
});

/// Whether `XIAOHU_FG_MIN_FPS` has temporarily paused frame generation. Always
/// `false` when the switch is off.
#[inline]
pub(crate) fn min_fps_paused() -> bool {
    MIN_FPS_PAUSED.load(Acquire)
}

/// Records one real title present for `XIAOHU_FG_MIN_FPS`. No-op (zero lock,
/// zero clock read) when `XIAOHU_FG_MIN_FPS` is off. Returns `true` on frames
/// where [`min_fps_paused`] changed.
pub(crate) fn observe_min_fps_present(fg_requested: bool) -> bool {
    let Some(min_fps) = min_fps_threshold() else {
        return false;
    };
    let now = Instant::now();
    let (changed, paused_now, transition) = {
        let mut guard = held(&MIN_FPS_GUARD);
        let (changed, transition) = guard.observe(now, min_fps, fg_requested);
        (changed, guard.paused, transition)
    };
    if changed {
        MIN_FPS_PAUSED.store(paused_now, Release);
    }
    match transition {
        Some(MinFpsTransition::Paused { real_fps }) => {
            tracing::info!(
                real_fps = format_args!("{real_fps:.1}"),
                min_fps,
                resume_fps = min_fps + MIN_FPS_RESUME_MARGIN,
                "frame generation: paused (real FPS stayed below XIAOHU_FG_MIN_FPS)"
            );
        }
        Some(MinFpsTransition::Resumed { real_fps }) => {
            tracing::info!(
                real_fps = format_args!("{real_fps:.1}"),
                min_fps,
                resume_fps = min_fps + MIN_FPS_RESUME_MARGIN,
                "frame generation: resumed (real FPS recovered above XIAOHU_FG_MIN_FPS + margin)"
            );
        }
        None => {}
    }
    changed
}

#[cfg(test)]
mod min_fps_tests {
    use super::{
        MIN_FPS_CEIL, MIN_FPS_FLOOR, MIN_FPS_PAUSE_HOLD, MIN_FPS_RESUME_HOLD, MIN_FPS_RESUME_MARGIN,
        MinFpsGuard, MinFpsTransition, parse_min_fps,
    };
    use std::time::{Duration, Instant};

    fn feed(
        guard: &mut MinFpsGuard,
        t: &mut Instant,
        fps: f64,
        total: Duration,
        min_fps: f32,
    ) -> Vec<MinFpsTransition> {
        let step = Duration::from_secs_f64(1.0 / fps);
        let end = *t + total;
        let mut events = Vec::new();
        while *t < end {
            *t += step;
            let (_, tr) = guard.observe(*t, min_fps, true);
            if let Some(ev) = tr {
                events.push(ev);
            }
        }
        events
    }

    #[test]
    fn min_fps_parser_defaults_off_and_clamps_positive_values() {
        for off in [None, Some(""), Some("0"), Some("0.0"), Some("off"), Some("FALSE"), Some(" no "), Some("-10"), Some("nan"), Some("abc")] {
            assert_eq!(parse_min_fps(off), None, "{off:?}");
        }
        assert_eq!(parse_min_fps(Some("30")), Some(30.0));
        assert_eq!(parse_min_fps(Some(" 45.5 ")), Some(45.5));
        assert_eq!(parse_min_fps(Some("0.5")), Some(MIN_FPS_FLOOR));
        assert_eq!(parse_min_fps(Some("500")), Some(MIN_FPS_CEIL));
    }

    #[test]
    fn min_fps_pauses_after_sustained_drop_and_uses_hysteresis_before_resuming() {
        let mut guard = MinFpsGuard::default();
        let mut t = Instant::now();
        let min_fps = 40.0;
        let _ = guard.observe(t, min_fps, true);

        // Steady 60 fps: never pauses.
        assert!(feed(&mut guard, &mut t, 60.0, Duration::from_secs(5), min_fps).is_empty());
        assert!(!guard.paused);

        // Brief dip to 25 fps for 1.5 s (< 3 s hold): does not pause.
        assert!(feed(&mut guard, &mut t, 25.0, Duration::from_millis(1500), min_fps).is_empty());
        assert!(!guard.paused);

        // Recover to 55 fps briefly: resets the below timer.
        assert!(feed(&mut guard, &mut t, 55.0, Duration::from_secs(2), min_fps).is_empty());
        assert!(!guard.paused);

        // Sustained 30 fps for > hold + settling time: pauses once.
        let events = feed(&mut guard, &mut t, 30.0, MIN_FPS_PAUSE_HOLD + Duration::from_secs(2), min_fps);
        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], MinFpsTransition::Paused { .. }));
        assert!(guard.paused);

        // Inside the hysteresis deadband (42 fps: above 40, below 40 + 5): stays paused!
        assert!(MIN_FPS_RESUME_MARGIN >= 5.0);
        assert!(feed(&mut guard, &mut t, 42.0, MIN_FPS_RESUME_HOLD + Duration::from_secs(3), min_fps).is_empty());
        assert!(guard.paused);

        // Sustained 55 fps (above 40 + 5): resumes cleanly after resume hold.
        let events = feed(&mut guard, &mut t, 55.0, MIN_FPS_RESUME_HOLD + Duration::from_secs(2), min_fps);
        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], MinFpsTransition::Resumed { .. }));
        assert!(!guard.paused);
    }

    #[test]
    fn min_fps_ignores_long_pause_gaps_and_resets_when_fg_is_turned_off() {
        let mut guard = MinFpsGuard::default();
        let mut t = Instant::now();
        let min_fps = 40.0;
        let _ = guard.observe(t, min_fps, true);
        let _ = feed(&mut guard, &mut t, 60.0, Duration::from_secs(1), min_fps);

        // A 5-second loading/Alt-Tab gap does not pause FG.
        t += Duration::from_secs(5);
        assert_eq!(guard.observe(t, min_fps, true), (false, None));
        assert!(!guard.paused);

        // Force paused state, then user turns FG off in the menu: guard resets cleanly.
        let _ = feed(&mut guard, &mut t, 25.0, MIN_FPS_PAUSE_HOLD + Duration::from_secs(2), min_fps);
        assert!(guard.paused);
        t += Duration::from_millis(16);
        assert_eq!(guard.observe(t, min_fps, false), (true, None));
        assert!(!guard.paused);
    }
}

#[cfg(test)]
mod shown_gap_tests {
    use super::*;

    #[test]
    fn shown_gap_tracker_reports_once_per_gap_and_resets_after_shown_frame() {
        let tracker = ShownGapTracker::new();
        let threshold = Duration::from_millis(100);
        let t0 = Instant::now();

        // Nothing shown yet: never reports.
        assert!(tracker.take_gap_if_unreported(t0 + Duration::from_millis(500), threshold).is_none());

        // Generated frame shown at t0: gaps <= 100 ms are silent.
        tracker.record_at(t0);
        assert!(tracker.take_gap_if_unreported(t0 + Duration::from_millis(50), threshold).is_none());
        assert!(tracker.take_gap_if_unreported(t0 + Duration::from_millis(100), threshold).is_none());

        // Gap > 100 ms reports once, then suppresses duplicates until another generated frame shows.
        let gap = tracker
            .take_gap_if_unreported(t0 + Duration::from_millis(150), threshold)
            .expect("gap > 100 ms reported");
        assert_eq!(gap, Duration::from_millis(150));
        assert!(tracker.take_gap_if_unreported(t0 + Duration::from_millis(250), threshold).is_none());

        // Another generated frame clears the reported flag so a later gap reports again.
        tracker.record_at(t0 + Duration::from_millis(300));
        assert!(tracker.take_gap_if_unreported(t0 + Duration::from_millis(380), threshold).is_none());
        let second = tracker
            .take_gap_if_unreported(t0 + Duration::from_millis(450), threshold)
            .expect("second gap reported after recovery");
        assert_eq!(second, Duration::from_millis(150));

        // Reset clears prior state.
        tracker.reset();
        assert!(tracker.take_gap_if_unreported(t0 + Duration::from_secs(2), threshold).is_none());
    }
}

#[cfg(test)]
mod even_show_tests {
    use super::*;
    use std::ffi::OsStr;

    fn percentile_us(values: &[u64], pct: f64) -> f64 {
        assert!(!values.is_empty());
        let mut sorted = values.to_vec();
        sorted.sort_unstable();
        let pos = (pct / 100.0) * (sorted.len() - 1) as f64;
        let lo = pos.floor() as usize;
        let hi = pos.ceil() as usize;
        if lo == hi {
            sorted[lo] as f64
        } else {
            sorted[lo] as f64 + (sorted[hi] - sorted[lo]) as f64 * (pos - lo as f64)
        }
    }

    fn pacing_metrics(pairs: &[(u64, u64)]) -> (f64, f64, f64, f64) {
        let mut intervals = Vec::with_capacity(pairs.len() * 2);
        for &(g2r, r2g) in pairs {
            intervals.push(g2r);
            intervals.push(r2g);
        }
        let p5 = percentile_us(&intervals, 5.0) / 1000.0;
        let p95 = percentile_us(&intervals, 95.0) / 1000.0;
        let spread_ms = p95 - p5;
        let mut uneven = 0usize;
        let adj = intervals.len().saturating_sub(1);
        for w in intervals.windows(2) {
            let mn = w[0].min(w[1]) as f64;
            let mx = w[0].max(w[1]) as f64;
            if mx > 0.0 && (mn / mx) < 0.75 {
                uneven += 1;
            }
        }
        let uneven_pct = if adj > 0 {
            100.0 * uneven as f64 / adj as f64
        } else {
            0.0
        };
        let mean_g2r = pairs.iter().map(|p| p.0 as f64).sum::<f64>() / (pairs.len() as f64 * 1000.0);
        let mean_r2g = pairs.iter().map(|p| p.1 as f64).sum::<f64>() / (pairs.len() as f64 * 1000.0);
        (spread_ms, uneven_pct, mean_g2r, mean_r2g)
    }

    /// Simulates a single-queue 2x FG timer-mode pipeline with `pipe_depth` real
    /// frames in flight between CPU submission and GPU completion.
    fn simulate_2x_pipeline(
        pacer: &mut EvenShowPacer,
        t_gpu: &mut Instant,
        frames: usize,
        real_us: u64,
        base_g2r_us: u64,
        slope: f64,
        pipe_depth: usize,
    ) -> (Vec<(u64, u64)>, usize, u64) {
        let half_us = real_us / 2;
        let real_dur = Duration::from_micros(real_us);
        let mut inflight_delays: VecDeque<u64> = VecDeque::new();
        for _ in 0..pipe_depth {
            inflight_delays.push_back(half_us);
        }

        if pacer.last_gpu_gen.is_none() {
            let _ = pacer.record_gpu_completion(*t_gpu, true, false, false);
        }

        let mut pairs = Vec::with_capacity(frames);
        let mut held_count = 0usize;
        let mut total_wait_added_us = 0u64;

        for _ in 0..frames {
            let delay_us = match pacer.schedule_kept(1, real_dur, real_dur) {
                Some(dec) => {
                    if dec.held {
                        held_count += 1;
                        total_wait_added_us += dec.wait_added_us;
                    }
                    dec.delay.as_micros() as u64
                }
                None => half_us,
            };
            inflight_delays.push_back(delay_us);

            let gpu_delay_us = inflight_delays.pop_front().unwrap();
            let delta_us = gpu_delay_us as f64 - half_us as f64;
            let dt_g2r_us = (base_g2r_us as f64 + slope * delta_us)
                .round()
                .clamp(1_000.0, (real_us - 1_000) as f64) as u64;
            let dt_r2g_us = real_us - dt_g2r_us;

            *t_gpu += Duration::from_micros(dt_g2r_us);
            assert!(pacer.record_gpu_completion(*t_gpu, false, false, false).is_none());

            *t_gpu += Duration::from_micros(dt_r2g_us);
            let pair = pacer
                .record_gpu_completion(*t_gpu, true, false, false)
                .expect("valid Gen->Kept->Gen pair");
            pairs.push(pair);
        }

        (pairs, held_count, total_wait_added_us)
    }

    /// Reproduces the measured 19 Dec Fable hunting (`fg-even2.csv` / `fg-even3.csv`)
    /// under v1's wall-clock timer + raw-error `K = 0.15` loop across the quantized
    /// 40% -> 47% -> [6 ms cliff] -> 71% -> 82% submission boundaries with CPU submit
    /// jitter and 2-frame GPU pipeline lag, then proves v2's sub-list boundary pacer
    /// converges cleanly on the same scene without hunting (< 3 ms spread, < 15% uneven).
    #[test]
    fn even_show_reproduces_v1_hunting_and_v2_converges_without_it() {
        // Measured Fable GPU submission-boundary response to CPU `pres_g2r` (in us):
        //   ms 0..16.2: Plateau 1 (~40% GPU)
        //   ms 16.2..17.7: Plateau 2 (~47% GPU)
        //   ms 17.7: 6 ms ExecuteCommandLists batch cliff -> Plateau 3 (~71% GPU)
        //   ms 19.0: Plateau 4 (~82% GPU)
        // Plus ±1.6 ms CPU submit-burst jitter (from Reflex/relay_wait variance) and
        // smooth real-frame GPU drift (24.2 .. 25.4 ms).
        let fable_real_us = |f: usize| -> u64 {
            let wave = ((f as f64 * 0.04).sin() * 600.0).round() as i64;
            let jitter = (((f * 37) % 11) as i64 - 5) * 40;
            (24_800 + wave + jitter) as u64
        };
        let cpu_submit_jitter_us = |f: usize| -> i64 {
            // Deterministic pseudo-random ±1.6 ms jitter in CPU submit phase.
            let x = ((f.wrapping_mul(1_103_515_245).wrapping_add(12_345)) >> 16) % 3201;
            x as i64 - 1_600
        };
        let fable_timer_gpu_frac = |delay_us: u64, f: usize| -> f64 {
            // Slow submit-phase drift (±1.2 ms over a turn) + ±1.6 ms per-frame jitter.
            let slow_drift = ((f as f64 * 0.025).sin() * 1_200.0).round() as i64;
            let eff_us = delay_us as i64 + cpu_submit_jitter_us(f) - slow_drift;
            if eff_us < 16_200 {
                0.40
            } else if eff_us < 17_700 {
                0.47
            } else if eff_us < 19_000 {
                0.71
            } else {
                0.82
            }
        };

        // --- Part 1: Reproduce v1's exact loop (K = 3/20 = 0.15, deadband = 150 us,
        // raw per-pair error, wall-clock timer, 2-frame pipeline lag). ---
        let mut v1_bias_us: i64 = 0;
        let mut v1_inflight: VecDeque<u64> = VecDeque::from([12_400, 12_400]);
        let mut v1_pairs: Vec<(u64, u64)> = Vec::new();
        let mut v1_biases: Vec<i64> = Vec::new();
        for f in 0..320 {
            let real_us = fable_real_us(f);
            let half_us = real_us / 2;
            let max_bias = (real_us * 32 / 100) as i64;
            let delay_us = (half_us as i64 + v1_bias_us)
                .clamp(half_us as i64 - max_bias, half_us as i64 + max_bias) as u64;
            v1_inflight.push_back(delay_us);
            let gpu_delay = v1_inflight.pop_front().unwrap();
            let frac = fable_timer_gpu_frac(gpu_delay, f);
            let g2r = (real_us as f64 * frac).round() as u64;
            let r2g = real_us - g2r;
            v1_pairs.push((g2r, r2g));
            let err_us = (r2g as i64 - g2r as i64) / 2;
            if err_us.abs() > 150 {
                let step = ((err_us * 3) / 20).clamp(-1_500, 1_500);
                v1_bias_us = (v1_bias_us + step).clamp(-max_bias, max_bias);
            }
            if f >= 80 {
                v1_biases.push(v1_bias_us);
            }
        }
        let (v1_spread, v1_uneven, v1_mean_g2r, v1_mean_r2g) = pacing_metrics(&v1_pairs[80..]);
        let v1_bias_swing_ms = (*v1_biases.iter().max().unwrap() - *v1_biases.iter().min().unwrap()) as f64 / 1000.0;
        // Confirms v1 reproduces the measured pathology: balanced means, yet hunting
        // across the cliff with spread > 8 ms, uneven > 40%, and bias swinging > 2.5 ms.
        assert!(
            (v1_mean_g2r - v1_mean_r2g).abs() < 1.5,
            "v1 should balance means while hunting: g2r={v1_mean_g2r:.2} r2g={v1_mean_r2g:.2}"
        );
        assert!(
            v1_spread > 8.0,
            "v1 simulation must reproduce >8 ms hunting spread, got {v1_spread:.2} ms"
        );
        assert!(
            v1_uneven > 40.0,
            "v1 simulation must reproduce >40% uneven pairs, got {v1_uneven:.1}%"
        );
        assert!(
            v1_bias_swing_ms > 2.5,
            "v1 simulation must reproduce >2.5 ms bias swing, got {v1_bias_swing_ms:.2} ms"
        );

        // --- Part 2: v2 sub-list boundary injection on the same 207-list Fable frame ---
        // Cumulative GPU fraction by host command-list index (0..=207):
        //   lists 0..70   -> 0..40%  (early passes, ~0.14 ms/list)
        //   lists 70..85  -> 40..47% (~0.12 ms/list)
        //   lists 85..135 -> 47..71% (the 6.0 ms RT/lighting submission split across 50 host lists!)
        //   lists 135..207-> 71..100% (post + DLSS + DLSS-G eval)
        // Completely immune to CPU submit-burst jitter because injection locks to list index!
        let fable_list_gpu_frac = |list_idx: usize, total_lists: usize| -> f64 {
            let x = (list_idx as f64 / total_lists as f64).clamp(0.0, 1.0);
            if x < 0.34 {
                (x / 0.34) * 0.40
            } else if x < 0.41 {
                0.40 + ((x - 0.34) / 0.07) * 0.07
            } else if x < 0.65 {
                0.47 + ((x - 0.41) / 0.24) * 0.24
            } else {
                0.71 + ((x - 0.65) / 0.35) * 0.29
            }
        };

        let mut pacer = EvenShowPacer::new();
        let mut t_gpu = Instant::now();
        let _ = pacer.record_gpu_completion(t_gpu, true, false, false);
        let mut inflight: VecDeque<(Option<usize>, u64)> = VecDeque::from([(None, 12_400), (None, 12_400)]);
        let mut v2_pairs: Vec<(u64, u64)> = Vec::new();
        let mut v2_splits: Vec<i64> = Vec::new();

        for f in 0..320 {
            let real_us = fable_real_us(f);
            let total_lists = 207usize + (f % 3); // slight list-count variation
            pacer.push_list_count(total_lists);
            pacer.note_gen_queue_depth(25_500, real_us); // deep GPU queue (~25.5 ms)

            let target = pacer.plan_inject_target();
            inflight.push_back((target, real_us / 2));

            let (gpu_target, gpu_delay) = inflight.pop_front().unwrap();
            let (frac, was_injected) = match gpu_target {
                Some(idx) => (fable_list_gpu_frac(idx, total_lists), true),
                None => (fable_timer_gpu_frac(gpu_delay, f), false),
            };
            let g2r = (real_us as f64 * frac).round() as u64;
            let r2g = real_us - g2r;

            t_gpu += Duration::from_micros(g2r);
            assert!(pacer.record_gpu_completion(t_gpu, false, was_injected, false).is_none());
            t_gpu += Duration::from_micros(r2g);
            let pair = pacer
                .record_gpu_completion(t_gpu, true, false, false)
                .expect("valid pair");
            v2_pairs.push(pair);
            if f >= 120 {
                v2_splits.push(pacer.split_bps);
            }
        }

        let (v2_spread, v2_uneven, v2_mean_g2r, v2_mean_r2g) = pacing_metrics(&v2_pairs[120..]);
        let v2_split_swing = *v2_splits.iter().max().unwrap() - *v2_splits.iter().min().unwrap();
        assert!(
            v2_spread < 2.5,
            "v2 must achieve <2.5 ms spread (target <3 ms), got {v2_spread:.2} ms (v1 was {v1_spread:.2} ms)"
        );
        assert!(
            v2_uneven < 2.0,
            "v2 must achieve <2% uneven pairs (target <15%), got {v2_uneven:.1}% (v1 was {v1_uneven:.1}%)"
        );
        assert!(
            (v2_mean_g2r - v2_mean_r2g).abs() < 0.8,
            "v2 means should match within deadband (<0.8 ms): g2r={v2_mean_g2r:.2} r2g={v2_mean_r2g:.2}"
        );
        assert!(
            v2_split_swing <= 150,
            "v2 split_bps must stay steady without hunting, got swing={v2_split_swing} bps"
        );
    }

    /// Even if a single indivisible host command list straddles 50% (jumping directly
    /// from 47% on list K to 71% on list K+1 with nothing in between), v2's sign-flip
    /// plateau lock must pick the closer side (47%) and stay locked with zero bouncing.
    #[test]
    fn even_show_v2_locks_onto_best_side_of_indivisible_6ms_cliff() {
        let mut pacer = EvenShowPacer::new();
        let mut t_gpu = Instant::now();
        let _ = pacer.record_gpu_completion(t_gpu, true, false, false);
        let real_us = 24_800u64;
        let total_lists = 100usize;
        // Indivisible 6 ms cliff between list 52 (47%) and list 53 (71%).
        let cliff_frac = |idx: usize| -> f64 {
            if idx < 45 {
                0.40
            } else if idx <= 52 {
                0.47
            } else {
                0.71
            }
        };

        let mut inflight: VecDeque<Option<usize>> = VecDeque::from([None, None]);
        let mut pairs = Vec::new();
        let mut tail_targets = Vec::new();

        for f in 0..240 {
            pacer.push_list_count(total_lists);
            pacer.note_gen_queue_depth(25_000, real_us);
            let target = pacer.plan_inject_target();
            inflight.push_back(target);

            let gpu_target = inflight.pop_front().unwrap();
            let (frac, was_injected) = match gpu_target {
                Some(idx) => (cliff_frac(idx), true),
                None => (0.40, false),
            };
            let g2r = (real_us as f64 * frac).round() as u64;
            let r2g = real_us - g2r;
            t_gpu += Duration::from_micros(g2r);
            let _ = pacer.record_gpu_completion(t_gpu, false, was_injected, false);
            t_gpu += Duration::from_micros(r2g);
            if let Some(pair) = pacer.record_gpu_completion(t_gpu, true, false, false) {
                pairs.push(pair);
            }
            if f >= 100 {
                tail_targets.push(target.unwrap_or(0));
            }
        }

        assert!(pacer.split_locked, "pacer should engage plateau lock on indivisible cliff");
        let (spread, uneven, _, _) = pacing_metrics(&pairs[100..]);
        assert!(spread < 2.5, "locked 47%/53% plateau spread must be <2.5 ms, got {spread:.2} ms");
        assert!(uneven < 1.0, "locked 47%/53% plateau must have <1% uneven pairs, got {uneven:.1}%");
        assert!(
            tail_targets.iter().all(|&t| t == 52),
            "target must lock cleanly on list 52 (47%) with zero bouncing, got {:?}",
            &tail_targets[..10]
        );
    }

    #[test]
    fn even_show_word_claim_split_and_epoch_races() {
        let word = AtomicU64::new(0);
        // Disabled initially.
        assert_eq!(even_show_claim_split_word(&word, 10), None);
        assert_eq!(even_show_arm_for_epoch_word(&word, 1, 50), EvenShowArm::Stale);

        // Harvest opens epoch 1 in Counting state.
        let (prev, ep1) = even_show_harvest_and_count_word(&word);
        assert_eq!(prev, 0);
        assert_eq!(ep1, 1);
        // Lists submitted while Gen(0) Present runs are counted before arming.
        assert_eq!(even_show_claim_split_word(&word, 12), None);
        assert_eq!(even_show_arm_for_epoch_word(&word, ep1, 100), EvenShowArm::Armed);

        // Slice 1: lists 13..=55 (43 lists) -> still below 100.
        assert_eq!(even_show_claim_split_word(&word, 43), None);
        // Slice 2: lists 56..=115 (60 lists) -> crosses 100 at prefix 45!
        assert_eq!(even_show_claim_split_word(&word, 60), Some((45, ep1)));
        // Atomically disarmed to Counting: subsequent slices keep counting without re-firing.
        assert_eq!(even_show_claim_split_word(&word, 92), None);

        // Next frame harvests exact total (12 + 43 + 60 + 92 = 207) and opens epoch 2.
        let (prev2, ep2) = even_show_harvest_and_count_word(&word);
        assert_eq!(prev2, 207);
        assert_eq!(ep2, 2);

        // If title already passed target before arming, arm returns AlreadyPassed.
        assert_eq!(even_show_claim_split_word(&word, 80), None);
        assert_eq!(even_show_arm_for_epoch_word(&word, ep2, 60), EvenShowArm::AlreadyPassed);
        // Stale epoch is rejected.
        assert_eq!(even_show_arm_for_epoch_word(&word, ep1, 100), EvenShowArm::Stale);

        // Disable resets state to Disabled (non-zero epoch, zero state bits).
        disable_even_show_word_at(&word);
        let decoded = MidframePacked::decode(word.load(Relaxed));
        assert_eq!(decoded.state, MidframeState::Disabled);
        assert_eq!(even_show_claim_split_word(&word, 10), None);
    }

    #[test]
    fn even_show_converges_on_9_5_vs_15_6_asymmetry() {
        let mut pacer = EvenShowPacer::new();
        let mut t = Instant::now();
        // Measured 19 Dec case: 9.5 ms / 15.6 ms alternating (total = 25.1 ms, half = 12.55 ms),
        // with realistic 2-frame GPU pipeline latency (timer-fallback mode).
        let real_us = 25_100;
        let half_us = real_us / 2;
        let (pairs, held_count, total_wait_us) =
            simulate_2x_pipeline(&mut pacer, &mut t, 200, real_us, 9_500, 1.0, 2);

        assert!(held_count > 100, "expected pacer to hold Kept frames, held={held_count}");
        let mean_wait_ms = total_wait_us as f64 / (held_count as f64 * 1000.0);
        assert!(
            (1.5..=4.0).contains(&mean_wait_ms),
            "mean wait added should track ~3.05 ms asymmetry, got {mean_wait_ms:.2} ms"
        );

        for (i, &(g2r, r2g)) in pairs[140..].iter().enumerate() {
            let err_g2r = (g2r as i64 - half_us as i64).abs();
            let err_r2g = (r2g as i64 - half_us as i64).abs();
            assert!(
                err_g2r <= 500 && err_r2g <= 500,
                "frame {}: expected within ±0.5 ms of {half_us} us, got g2r={g2r} us r2g={r2g} us",
                140 + i
            );
        }
    }

    #[test]
    fn even_show_converges_with_steep_nonuniform_gpu_slope() {
        let mut pacer = EvenShowPacer::new();
        let mut t = Instant::now();
        let real_us = 25_100;
        let half_us = real_us / 2;
        let (pairs, _, _) = simulate_2x_pipeline(&mut pacer, &mut t, 200, real_us, 9_500, 1.5, 2);

        for (i, &(g2r, r2g)) in pairs[140..].iter().enumerate() {
            let err_g2r = (g2r as i64 - half_us as i64).abs();
            let err_r2g = (r2g as i64 - half_us as i64).abs();
            assert!(
                err_g2r <= 500 && err_r2g <= 500,
                "frame {}: slope=1.5 should converge without oscillation, got g2r={g2r} r2g={r2g}",
                140 + i
            );
        }
    }

    #[test]
    fn even_show_handles_reverse_asymmetry_without_adding_wait() {
        let mut pacer = EvenShowPacer::new();
        let mut t = Instant::now();
        let real_us = 25_100;
        let half_us = real_us / 2;
        let (pairs, held_count, total_wait_us) =
            simulate_2x_pipeline(&mut pacer, &mut t, 200, real_us, 15_600, 1.0, 2);

        assert_eq!(held_count, 0, "reverse asymmetry should release earlier, never add wait");
        assert_eq!(total_wait_us, 0);
        assert!(pacer.bias_us < -2_000, "bias should be negative, got {}", pacer.bias_us);
        for &(g2r, r2g) in &pairs[140..] {
            assert!((g2r as i64 - half_us as i64).abs() <= 500, "g2r={g2r}");
            assert!((r2g as i64 - half_us as i64).abs() <= 500, "r2g={r2g}");
        }
    }

    #[test]
    fn even_show_already_even_adds_zero_wait() {
        let mut pacer = EvenShowPacer::new();
        let mut t = Instant::now();
        let real_us = 25_000;
        let (_, held_count, total_wait_us) =
            simulate_2x_pipeline(&mut pacer, &mut t, 40, real_us, 12_500, 1.0, 2);
        assert_eq!(pacer.bias_us, 0);
        assert_eq!(held_count, 0);
        assert_eq!(total_wait_us, 0);
    }

    #[test]
    fn even_show_falls_back_on_warmup_menus_hitches_and_chaos() {
        let mut pacer = EvenShowPacer::new();
        let mut t = Instant::now();
        let d25 = Duration::from_micros(25_100);

        // Warmup (< EVEN_SHOW_MIN_SAMPLES): must fall back.
        assert!(pacer.schedule_kept(1, d25, d25).is_none());
        let _ = simulate_2x_pipeline(&mut pacer, &mut t, 4, 25_100, 9_500, 1.0, 1);
        assert!(pacer.schedule_kept(1, d25, d25).is_none());

        // Converge to steady state.
        let _ = simulate_2x_pipeline(&mut pacer, &mut t, 140, 25_100, 9_500, 1.0, 2);
        let steady_bias = pacer.bias_us;
        assert!(steady_bias > 2_000);
        assert!(pacer.schedule_kept(1, d25, d25).is_some());
        // 3x+ FG (`each != 1`) must fall back.
        assert!(pacer.schedule_kept(2, d25, d25).is_none());

        // Single 65 ms hitch on current title step: falls back without corrupting bias.
        assert!(pacer.schedule_kept(1, d25, Duration::from_millis(65)).is_none());
        t += Duration::from_millis(12);
        let _ = pacer.record_gpu_completion(t, false, false, false);
        t += Duration::from_millis(53);
        let _ = pacer.record_gpu_completion(t, true, false, false);
        assert_eq!(pacer.bias_us, steady_bias, "isolated hitch must not corrupt bias");

        // Fast menu frames (1.6 ms total, ~600 fps): resets and falls back cleanly.
        t += Duration::from_micros(800);
        let _ = pacer.record_gpu_completion(t, false, false, false);
        t += Duration::from_micros(800);
        assert!(pacer.record_gpu_completion(t, true, false, false).is_none());
        assert_eq!(pacer.bias_us, 0);
        assert!(pacer.schedule_kept(1, d25, d25).is_none());

        // High-dispersion chaotic intervals (IQR > 20%): must fall back.
        for &us in &[10_000u64, 40_000, 11_000, 39_000, 10_500, 41_000, 12_000, 38_000, 10_000] {
            t += Duration::from_micros(us / 2);
            let _ = pacer.record_gpu_completion(t, false, false, false);
            t += Duration::from_micros(us / 2);
            let _ = pacer.record_gpu_completion(t, true, false, false);
        }
        assert!(!pacer.is_window_stable());
        assert!(pacer.schedule_kept(1, d25, d25).is_none());
    }

    #[test]
    fn even_show_adapts_to_fps_regime_shift() {
        let mut pacer = EvenShowPacer::new();
        let mut t = Instant::now();
        let _ = simulate_2x_pipeline(&mut pacer, &mut t, 140, 25_100, 9_500, 1.0, 2);

        // Shift to 60 real fps (16.6 ms, 6.8 / 9.8 ms baseline split).
        let (pairs, _, _) = simulate_2x_pipeline(&mut pacer, &mut t, 180, 16_600, 6_800, 1.0, 2);
        assert_eq!(pacer.median_us(), Some(16_600));
        for &(g2r, r2g) in &pairs[120..] {
            assert!((g2r as i64 - 8_300).abs() <= 500, "g2r={g2r}");
            assert!((r2g as i64 - 8_300).abs() <= 500, "r2g={r2g}");
        }
    }

    #[test]
    fn even_show_ignores_batched_zero_delta_completion() {
        let mut pacer = EvenShowPacer::new();
        let mut t = Instant::now();
        let _ = simulate_2x_pipeline(&mut pacer, &mut t, 140, 25_100, 9_500, 1.0, 2);
        let bias_before = pacer.bias_us;

        // Two fences popped in the same drain at identical `t` (second has `batched=true`).
        t += Duration::from_micros(12_550);
        assert!(pacer.record_gpu_completion(t, false, false, false).is_none());
        assert!(pacer.record_gpu_completion(t, true, false, true).is_none());
        assert_eq!(pacer.bias_us, bias_before);
    }

    #[test]
    fn even_show_v2_timer_fallback_locks_on_cliff_and_tracks_frame_drift() {
        let mut pacer = EvenShowPacer::new();
        let mut t = Instant::now();
        let _ = pacer.record_gpu_completion(t, true, false, false);

        // Smooth real-frame GPU drift (24.0 -> 26.0 ms) + a hard 6 ms cliff in timer
        // mode (47% below 16.0 ms, 71% at/above 16.0 ms, 2-frame pipeline lag).
        let mut inflight: VecDeque<u64> = VecDeque::from([12_400, 12_400]);
        let mut pairs = Vec::new();
        let mut tail_biases = Vec::new();
        for f in 0..240 {
            let real_us = (25_000.0 + (f as f64 * 0.03).sin() * 1_000.0).round() as u64;
            let real_dur = Duration::from_micros(real_us);
            let delay_us = pacer
                .schedule_kept(1, real_dur, real_dur)
                .map_or(real_us / 2, |d| d.delay.as_micros() as u64);
            inflight.push_back(delay_us);

            let gpu_delay = inflight.pop_front().unwrap();
            let frac = if gpu_delay < 14_500 {
                0.40
            } else if gpu_delay < 16_000 {
                0.47
            } else {
                0.71
            };
            let g2r = (real_us as f64 * frac).round() as u64;
            let r2g = real_us - g2r;
            t += Duration::from_micros(g2r);
            let _ = pacer.record_gpu_completion(t, false, false, false);
            t += Duration::from_micros(r2g);
            if let Some(pair) = pacer.record_gpu_completion(t, true, false, false) {
                pairs.push(pair);
            }
            if f >= 140 {
                tail_biases.push(pacer.bias_us);
            }
        }

        assert!(pacer.timer_locked, "timer fallback must engage cliff lock");
        let bias_swing = *tail_biases.iter().max().unwrap() - *tail_biases.iter().min().unwrap();
        assert!(bias_swing == 0, "locked timer bias must not hunt, got swing={bias_swing} us");
        let (spread, uneven, _, _) = pacing_metrics(&pairs[140..]);
        assert!(spread < 3.0, "timer fallback locked at 47% must keep spread <3 ms, got {spread:.2} ms");
        assert!(uneven < 2.0, "timer fallback locked at 47% must keep uneven <2%, got {uneven:.1}%");
    }

    #[test]
    fn even_show_switch_default_off_and_alias() {
        assert!(!even_show_from_values(None, None));
        assert!(even_show_from_values(Some(OsStr::new("1")), None));
        assert!(even_show_from_values(None, Some(OsStr::new("1"))));
        assert!(!even_show_from_values(Some(OsStr::new("0")), Some(OsStr::new("1"))));
    }

    #[test]
    fn fsr_safe_switch_gates_only_fsr_mismatched_recreate_and_input_size_check() {
        // Input size check: MVFG always on; FSR only when XIAOHU_FSR_SAFE_SWITCH is on; DLSS unchanged.
        assert!(super::should_check_input_sizes(Generator::Mvfg, false));
        assert!(super::should_check_input_sizes(Generator::Mvfg, true));
        assert!(!super::should_check_input_sizes(Generator::Fsr, false));
        assert!(super::should_check_input_sizes(Generator::Fsr, true));
        assert!(!super::should_check_input_sizes(Generator::Dlss, false));
        assert!(!super::should_check_input_sizes(Generator::Dlss, true));

        // Pre-make release: only when safe_switch=true, generator=Fsr, existing=Fsr, and shape mismatched.
        assert!(super::should_release_fsr_feature_before_make(true, Generator::Fsr, true, false));
        assert!(!super::should_release_fsr_feature_before_make(false, Generator::Fsr, true, false));
        assert!(!super::should_release_fsr_feature_before_make(true, Generator::Fsr, true, true));
        assert!(!super::should_release_fsr_feature_before_make(true, Generator::Fsr, false, false));
        assert!(!super::should_release_fsr_feature_before_make(true, Generator::Dlss, true, false));
        assert!(!super::should_release_fsr_feature_before_make(true, Generator::Mvfg, true, false));
    }
}

#[cfg(test)]
mod dlss_history_tests {
    use super::{DlssHistory, Duration, Instant};

    #[test]
    fn steady_rates_reset_only_above_the_larger_limit() {
        let us = Duration::from_micros;
        for (frame, limit) in [(16_667, 100_000), (33_333, 100_000), (50_000, 150_000)] {
            let mut history = DlssHistory::default();
            let mut now = Instant::now();
            assert!(history.needs_reset(now, false));
            for _ in 0..60 {
                now += us(frame);
                assert!(!history.needs_reset(now, false));
            }
            assert_eq!(history.usual, us(frame));
            for _ in 0..2 {
                now += us(limit + 1);
                assert!(history.needs_reset(now, false));
                assert_eq!(history.usual, us(frame));
            }
            assert!(!history.needs_reset(now + us(limit), false));
        }
    }

    #[test]
    fn restart_discards_cadence_and_zero_deltas_do_not_change_it() {
        let ms = Duration::from_millis;
        let start = Instant::now();
        let mut history = DlssHistory::default();
        assert!(history.needs_reset(start, true));
        assert!(!history.needs_reset(start, false));
        assert_eq!(history.usual, Duration::ZERO);
        assert!(!history.needs_reset(start + ms(50), false));
        assert!(!history.needs_reset(start + ms(50), false));
        assert_eq!(history.usual, ms(50));
        assert!(history.needs_reset(start + ms(70), true));
        assert_eq!(history.usual, Duration::ZERO);
        assert!(!history.needs_reset(start + ms(86), false));
        assert_eq!(history.usual, ms(16));
    }

    #[test]
    fn gradual_slowdown_raises_the_gap_limit() {
        let mut history = DlssHistory::default();
        let mut now = Instant::now();
        assert!(history.needs_reset(now, true));
        for ms in 16..=60 {
            now += Duration::from_millis(ms);
            assert!(!history.needs_reset(now, false));
        }
        assert!(!history.needs_reset(now + Duration::from_millis(140), false));
    }

    #[test]
    fn sustained_slow_startup_rebases_after_consistent_intervals() {
        let ms = Duration::from_millis;
        let mut history = DlssHistory::default();
        let mut now = Instant::now();
        assert!(history.needs_reset(now, false));
        assert_eq!(history.usual, Duration::ZERO);

        now += ms(125);
        assert!(history.needs_reset(now, false));
        assert_eq!(history.usual, Duration::ZERO);

        now += ms(125);
        assert!(history.needs_reset(now, false));
        assert_eq!(history.usual, Duration::ZERO);

        now += ms(125);
        assert!(!history.needs_reset(now, false));
        assert_eq!(history.usual, ms(125));

        for _ in 0..2 {
            now += ms(125);
            assert!(!history.needs_reset(now, false));
            assert_eq!(history.usual, ms(125));
        }

        // An isolated hitch above 3 * 125 ms still resets without inflating `usual`.
        now += ms(400);
        assert!(history.needs_reset(now, false));
        assert_eq!(history.usual, ms(125));
        now += ms(125);
        assert!(!history.needs_reset(now, false));
    }

    #[test]
    fn long_pause_still_resets_after_rebasing_to_a_slow_cadence() {
        use super::{Generator, frame_reset};
        let ms = Duration::from_millis;
        let mut history = DlssHistory::default();
        let mut now = Instant::now();
        assert!(frame_reset(Generator::Dlss, &mut history, now, true).0);
        for expected in [1, 1, 0, 0] {
            now += ms(300);
            assert_eq!(frame_reset(Generator::Dlss, &mut history, now, false).ngx_value(1), expected);
        }
        assert_eq!(history.usual, ms(300));

        now += ms(500);
        assert_eq!(frame_reset(Generator::Dlss, &mut history, now, false).ngx_value(1), 0);
        let usual = history.usual;
        now += ms(600);
        let reset = frame_reset(Generator::Dlss, &mut history, now, false);
        assert_eq!(reset.ngx_value(1), 1);
        assert_eq!(reset.ngx_value(2), 0);
        assert_eq!(history.usual, usual);
    }

    #[test]
    fn sustained_step_down_rebases_while_hitches_and_long_pauses_still_reset() {
        let ms = Duration::from_millis;
        let mut history = DlssHistory::default();
        let mut now = Instant::now();
        assert!(history.needs_reset(now, false));
        for _ in 0..60 {
            now += ms(16);
            assert!(!history.needs_reset(now, false));
        }
        assert_eq!(history.usual, ms(16));

        // Isolated hitch resets, and the normal frame clears the slow streak.
        now += ms(125);
        assert!(history.needs_reset(now, false));
        assert_eq!(history.usual, ms(16));
        now += ms(16);
        assert!(!history.needs_reset(now, false));

        // Sustained step-down to 125 ms rebases on the third consistent interval.
        now += ms(125);
        assert!(history.needs_reset(now, false));
        assert_eq!(history.usual, ms(16));
        now += ms(125);
        assert!(history.needs_reset(now, false));
        assert_eq!(history.usual, ms(16));
        now += ms(125);
        assert!(!history.needs_reset(now, false));
        assert_eq!(history.usual, ms(125));
        for _ in 0..2 {
            now += ms(125);
            assert!(!history.needs_reset(now, false));
        }

        // Repeated pauses above MAX_CADENCE (500 ms) never rebase.
        let mut paused = DlssHistory::default();
        let mut pnow = Instant::now();
        assert!(paused.needs_reset(pnow, false));
        for _ in 0..60 {
            pnow += ms(16);
            assert!(!paused.needs_reset(pnow, false));
        }
        for _ in 0..4 {
            pnow += ms(600);
            assert!(paused.needs_reset(pnow, false));
            assert_eq!(paused.usual, ms(16));
        }

        // Erratic stalls (>2x apart) never build a streak and never rebase.
        for gap in [120, 400, 120, 400] {
            pnow += ms(gap);
            assert!(paused.needs_reset(pnow, false));
            assert_eq!(paused.usual, ms(16));
        }
    }

    #[test]
    fn jittery_step_down_resets_at_most_twice_and_hitches_reach_dlss_eval_only() {
        use super::{Generator, frame_reset};
        let ms = Duration::from_millis;
        let mut history = DlssHistory::default();
        let mut now = Instant::now();
        assert!(frame_reset(Generator::Dlss, &mut history, now, true).0);
        for _ in 0..60 {
            now += ms(16);
            assert_eq!(frame_reset(Generator::Dlss, &mut history, now, false).ngx_value(1), 0);
        }

        for (gap, expected) in [(110, 1), (150, 1), (120, 0), (170, 0), (130, 0), (160, 0)] {
            now += ms(gap);
            let reset = frame_reset(Generator::Dlss, &mut history, now, false);
            assert_eq!(reset.ngx_value(1), expected, "gap {gap} ms");
        }

        now += ms(600);
        assert!(!frame_reset(Generator::Fsr, &mut history, now, false).0);
        assert_eq!(history.usual, Duration::ZERO);
        assert!(history.previous.is_none());

        // Only the first generated picture after each hitch drops history.
        assert!(frame_reset(Generator::Dlss, &mut history, now, false).0);
        for gap in [16; 60].into_iter().chain([300]).chain([16; 10]).chain([300, 16]) {
            now += ms(gap);
            let reset = frame_reset(Generator::Dlss, &mut history, now, false);
            assert_eq!(reset.ngx_value(1), u32::from(gap == 300), "gap {gap} ms");
            assert_eq!(reset.ngx_value(2), 0);
        }
    }

    #[test]
    fn fsr_cadence_due_tracks_phase_and_recovers_lag_with_bounds() {
        use super::fsr_cadence_due;
        let t = Instant::now();
        let ms = Duration::from_millis;
        let step = ms(8);
        assert_eq!(fsr_cadence_due(None, t, step), (t + step, false));
        let prev = Some(t + step);
        // Small entry jitter in either direction preserves the locked phase.
        for entry_ms in [15, 16, 17] {
            assert_eq!(fsr_cadence_due(prev, t + ms(entry_ms), step), (t + ms(24), false));
        }
        // A late generated flip still leaves at least 3/4 step for the kept frame.
        assert_eq!(fsr_cadence_due(prev, t + ms(20), step), (t + ms(26), false));
        // Exactly half a step behind keeps a full step; further behind catches up by 1/8 step.
        assert_eq!(fsr_cadence_due(prev, t + ms(12), step), (t + ms(24), false));
        assert_eq!(
            fsr_cadence_due(prev, t + Duration::from_micros(11_500), step),
            (t + ms(23), true)
        );
        // Carried debt is capped at ideal + step / 2.
        assert_eq!(fsr_cadence_due(prev, t + ms(8), step), (t + ms(20), true));
    }

    #[test]
    fn fsr_kept_timer_waits_and_consumes_prior_wake_signal() {
        use super::{FsrKeptTimer, FsrWaitOutcome};
        let Some(timer) = FsrKeptTimer::new() else { return };
        timer.wake();
        let far = Instant::now() + Duration::from_secs(5);
        assert_eq!(timer.wait_until(far), FsrWaitOutcome::Interrupted);
        assert!(Instant::now() < far);
        let due = Instant::now() + Duration::from_millis(5);
        assert_eq!(timer.wait_until(due), FsrWaitOutcome::TimedOut);
        assert!(Instant::now() >= due);
    }

    #[test]
    fn fsr_kept_timer_interrupts_active_wait_from_another_thread() {
        use super::{FsrKeptTimer, FsrWaitOutcome};
        let Some(timer) = FsrKeptTimer::new() else { return };
        std::thread::scope(|scope| {
            let (tx, rx) = std::sync::mpsc::channel();
            let timer = &timer;
            let worker = scope.spawn(move || {
                let far = Instant::now() + Duration::from_secs(5);
                tx.send(()).unwrap();
                assert_eq!(timer.wait_until(far), FsrWaitOutcome::Interrupted);
                assert!(Instant::now() < far);
            });
            rx.recv().unwrap();
            timer.wake();
            worker.join().unwrap();
        });
    }

    #[test]
    fn fsr_kept_spin_us_parses_default_zero_and_clamps() {
        use super::parse_fsr_kept_spin_us;
        assert_eq!(parse_fsr_kept_spin_us(None), 750);
        assert_eq!(parse_fsr_kept_spin_us(Some("bad")), 750);
        assert_eq!(parse_fsr_kept_spin_us(Some("0")), 0);
        assert_eq!(parse_fsr_kept_spin_us(Some(" 1200 ")), 1200);
        assert_eq!(parse_fsr_kept_spin_us(Some("9999")), 3000);
    }
}
