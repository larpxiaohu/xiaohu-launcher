//! Intel Arc generation detection by PCI device ID and Intel-only runtime
//! workaround switches (`XIAOHU_INTEL_*` / `VICTORY_INTEL_*`).
//!
//! Every workaround switch here defaults to ON only on Intel adapters
//! (`VendorId == 0x8086`, or when forced via `XIAOHU_TEST_VENDOR=intel`), and
//! OFF on NVIDIA/AMD so non-Intel hosts stay completely unchanged. Setting
//! `XIAOHU_INTEL_<NAME>=0` disables a single fix on Intel; setting `=1` forces
//! it on a non-Intel host for testing.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

/// PCI vendor ID for Intel GPUs.
pub(crate) const PCI_VENDOR_INTEL: u32 = 0x8086;

/// Default maximum compute DXIL size (KiB) allowed into Intel IGC before skipping.
pub(crate) const DEFAULT_MAX_CS_DXIL_KB: usize = 1536;

/// Frames kept in single-list submit mode under `auto`: the first of the run, and the first of
/// each world after a loading screen.
const WORLD_ENTRY_FRAMES: u64 = 10;

/// The screen shows no world after this many presents in a row without one (`loadwatch.rs` goes
/// by the same number, and says why it is not one).
const DARK_PRESENTS: u64 = 4;

/// A world that stood still for longer than this may be another one: a journey, a death and a
/// mission's start need not show a dark screen in between.
const WORLD_GAP_MS: u64 = 500;

/// Cooldown window (ms) after a slow (>800 ms) submission under `auto`.
const SLOW_SUBMIT_COOLDOWN_MS: u64 = 5_000;

/// Intel Arc generation, identified by PCI device ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IntelGen {
    Alchemist,
    Battlemage,
}

impl IntelGen {
    pub(crate) fn label(self) -> &'static str {
        match self {
            IntelGen::Alchemist => "Xe-HPG",
            IntelGen::Battlemage => "Xe2",
        }
    }
}

/// Identifies the Intel Arc generation from the adapter's PCI `DeviceId`: the cards the driver
/// rules of `host.rs` (`is_xe_hpg_device`, `is_battlemage_device`) take for the same.
pub(crate) fn generation(device_id: u32) -> Option<IntelGen> {
    match device_id & 0xff00 {
        // DG2 / Alchemist (Arc A380/A580/A750/A770, Pro A40/A50/A60, A-M), and the Arc
        // graphics built into Meteor Lake and Arrow Lake.
        0x5600 | 0x7d00 => Some(IntelGen::Alchemist),
        // BMG / Battlemage (Arc B580 0xe20b, B570 0xe20c, Pro B50/B60), and Lunar Lake's
        // built-in Arc 130V and 140V.
        0xe200 | 0x6400 => Some(IntelGen::Battlemage),
        _ => None,
    }
}

/// Whether the card's maker is known. Before that a switch that asks for it may still change.
fn card_known() -> bool {
    crate::device::adapter_vendor_id() != 0
}

/// `read()`, and from the time the card is `known` on always the same value: some of these are
/// asked at every submission and copy, and each reading of the environment is up to eight calls
/// into Windows.
fn kept<T: Copy>(cell: &OnceLock<T>, known: bool, read: impl FnOnce() -> T) -> T {
    if let Some(value) = cell.get() {
        return *value;
    }
    let value = read();
    if known {
        let _ = cell.set(value);
    }
    value
}

/// Parses `XIAOHU_TEST_VENDOR` / `VICTORY_TEST_VENDOR` for forcing Intel vendor defaults
/// on a non-Intel GPU during verification (`intel`, `0x8086`, `8086`).
pub(crate) fn parse_test_vendor_intel(raw: Option<&str>) -> bool {
    matches!(
        raw.map(str::trim).map(str::to_ascii_lowercase).as_deref(),
        Some("intel" | "0x8086" | "8086")
    )
}

/// Whether the test switch `XIAOHU_TEST_VENDOR=intel` (alias `VICTORY_TEST_VENDOR=intel`)
/// is forcing Intel defaults on this run.
pub(crate) fn test_vendor_intel() -> bool {
    static POSES: OnceLock<bool> = OnceLock::new();
    kept(&POSES, card_known(), || {
        let raw = std::env::var("XIAOHU_TEST_VENDOR")
            .ok()
            .or_else(|| std::env::var("VICTORY_TEST_VENDOR").ok());
        parse_test_vendor_intel(raw.as_deref())
    })
}

/// The maker whose rules this run goes by: `vendor_id`, or Intel's while
/// `XIAOHU_TEST_VENDOR=intel` poses as an Arc card. For defaults that ask for the maker by its
/// id: with the card's own id a run that poses would keep NVIDIA's. Not for what the card's own
/// driver needs or offers ([`POSE_KEEPS`]).
pub(crate) fn rules_vendor(vendor_id: u32) -> u32 {
    // Asked at every dispatch by some: the switch is read once.
    static POSES: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    rules_vendor_for(vendor_id, *POSES.get_or_init(test_vendor_intel))
}

/// [`rules_vendor`] from whether the test switch is set.
fn rules_vendor_for(vendor_id: u32, test_vendor: bool) -> u32 {
    if test_vendor {
        PCI_VENDOR_INTEL
    } else {
        vendor_id
    }
}

/// What a run that poses as an Arc card still does by the card it is on.
const POSE_KEEPS: &str = "the driver and its shader compiler, the translator's forms for this card's maker \
     (XIAOHU_NVIDIA_USER_ZERO, XIAOHU_HOST_FLOAT), the default upscaler, Reflex, frame generation, XeLL, and the \
     rules by device id (Arc A: XIAOHU_DEPTH_ONLY_PIXELS, no-op blend, list cuts; Arc B: 16-bit depth)";

/// Whether Windows Intel (`igc-default64.dll` / `igd12um64xeh`) runtime
/// workarounds default ON: true on native Windows Intel adapters (`!on_wine`)
/// or when explicitly forced via `XIAOHU_TEST_VENDOR=intel`. Off under
/// Wine/Proton (Mesa ANV).
pub(crate) fn is_intel_host_for(intel_adapter: bool, on_wine: bool, test_vendor: bool) -> bool {
    (intel_adapter && !on_wine) || test_vendor
}

/// Whether Intel runtime workarounds default ON for this host: true on native
/// Windows Intel adapters (`VendorId == 0x8086`, not under Wine/Proton) or
/// when forced via `XIAOHU_TEST_VENDOR=intel`.
pub(crate) fn is_intel_host() -> bool {
    is_intel_host_for(
        crate::device::is_intel_adapter(),
        crate::host::on_wine(),
        test_vendor_intel(),
    )
}

/// Pure parser for an Intel-only boolean switch value.
pub(crate) fn parse_intel_bool_val(raw: Option<&str>, is_intel: bool) -> bool {
    match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("1" | "true" | "on" | "yes") => true,
        Some("0" | "false" | "off" | "no") => false,
        _ => is_intel,
    }
}

/// Parses an Intel-only runtime boolean switch (`XIAOHU_INTEL_*` / `VICTORY_INTEL_*`).
pub(crate) fn parse_intel_bool(xiaohu: &str, victory: &str, is_intel: bool) -> bool {
    let raw = std::env::var(xiaohu)
        .ok()
        .or_else(|| std::env::var(victory).ok());
    parse_intel_bool_val(raw.as_deref(), is_intel)
}

/// Whether D3D12's background shader recompilation threads are disabled via
/// `ID3D12Device6::SetBackgroundProcessingMode(DISABLE_BACKGROUND_WORK)` so
/// they cannot race inside `igc-default64.dll` during live compilation.
/// Default: ON on Intel, OFF on NVIDIA/AMD.
/// Override: `XIAOHU_INTEL_NO_BACKGROUND_WORK=0|1`.
pub(crate) fn intel_no_background_work() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    kept(&ON, card_known(), || {
        parse_intel_bool(
            "XIAOHU_INTEL_NO_BACKGROUND_WORK",
            "VICTORY_INTEL_NO_BACKGROUND_WORK",
            is_intel_host(),
        )
    })
}

/// `XIAOHU_INTEL_WORKER_CAP` (on for Intel; `0`: one at a time): several pipelines are compiled at a time on an
/// Intel card, as many as the PC's memory allows (`pipeline/make.rs`, `intel_ram_worker_cap`).
/// The one switch for it: it also takes the place of `XIAOHU_INTEL_PARALLEL_PSO=1` and leaves
/// [`intel_igc_lock`] off, behind which the workers would wait for each other.
pub(crate) fn intel_worker_cap() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    kept(&ON, card_known(), || {
        parse_intel_bool("XIAOHU_INTEL_WORKER_CAP", "VICTORY_INTEL_WORKER_CAP", is_intel_host())
    })
}

/// `XIAOHU_INTEL_FRAME_COMPILES=1` (off): the game's own threads compile the pipelines they wait
/// for, however many compiles run already, as they do on other makers' cards. Off, the number of
/// compiles at a time that [`intel_worker_cap`] allows by the PC's memory holds for them too
/// (`pipeline/make.rs`, `claim`).
pub(crate) fn intel_frame_compiles() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_intel_bool("XIAOHU_INTEL_FRAME_COMPILES", "VICTORY_INTEL_FRAME_COMPILES", false))
}

/// `XIAOHU_UPLOAD_AHEAD_SHORT` (on for Intel, off elsewhere): on a PC with less than 4 GiB of
/// memory free one upload heap is still made ahead, off the frame threads, down to 1 GiB free
/// (`upload_keep.rs`, `one_ahead`).
pub(crate) fn upload_ahead_short() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| parse_intel_bool("XIAOHU_UPLOAD_AHEAD_SHORT", "VICTORY_UPLOAD_AHEAD_SHORT", is_intel_host()))
}

/// `XIAOHU_INTEL_SHARED_ROOTS=1` (off by default, never on an AMD card): pipelines take one of
/// four root signatures instead of one cut to their own views (`pipeline/host.rs`,
/// `shared_root`), so a change of pipeline seldom changes the root signature and the arguments
/// that stand stay set. Off because the root signature is part of what names a compiled
/// pipeline: turning it on or off compiles all of them again, for processor time alone.
pub(crate) fn intel_shared_roots() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| parse_intel_bool("XIAOHU_INTEL_SHARED_ROOTS", "VICTORY_INTEL_SHARED_ROOTS", false))
}

/// Whether a process-wide re-entrant mutex serializes all cold D3D12
/// `Create*PipelineState` calls across all threads (pipeline workers, recording,
/// submit, present, overlay, upscaler) with priority inheritance for `BELOW_NORMAL`
/// threads, plus a separate lightweight lock for cached-blob loads.
/// Default: ON on Intel unless [`intel_worker_cap`] asks for several compiles at a time,
/// OFF on NVIDIA/AMD.
/// Override: `XIAOHU_INTEL_IGC_LOCK=0|1`.
pub(crate) fn intel_igc_lock() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    kept(&ON, card_known(), || {
        parse_intel_bool(
            "XIAOHU_INTEL_IGC_LOCK",
            "VICTORY_INTEL_IGC_LOCK",
            igc_lock_default(is_intel_host(), intel_worker_cap()),
        )
    })
}

/// [`intel_igc_lock`] where its own switch says nothing.
fn igc_lock_default(is_intel: bool, several_at_a_time: bool) -> bool {
    is_intel && !several_at_a_time
}

/// Pure parser for `XIAOHU_INTEL_MAX_CS_DXIL_KB` (returns `0` when disabled,
/// else the max compute DXIL size in KiB).
pub(crate) fn parse_max_cs_dxil_kb(raw: Option<&str>, is_intel: bool) -> usize {
    match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("0" | "off" | "false" | "no") => 0,
        Some("1" | "on" | "true" | "yes") => DEFAULT_MAX_CS_DXIL_KB,
        Some(other) => other
            .parse::<usize>()
            .unwrap_or(if is_intel { DEFAULT_MAX_CS_DXIL_KB } else { 0 }),
        None => {
            if is_intel {
                DEFAULT_MAX_CS_DXIL_KB
            } else {
                0
            }
        }
    }
}

/// Maximum compute DXIL payload size in KiB before skipping `CreateComputePipelineState`
/// to prevent Intel IGC hangs / ICEs (`0` = disabled).
/// Default: `1536` on Intel, `0` on NVIDIA/AMD.
/// Override: `XIAOHU_INTEL_MAX_CS_DXIL_KB=0|1|<KiB>`.
pub(crate) fn intel_max_cs_dxil_kb() -> usize {
    static KB: OnceLock<usize> = OnceLock::new();
    kept(&KB, card_known(), || {
        let raw = std::env::var("XIAOHU_INTEL_MAX_CS_DXIL_KB")
            .ok()
            .or_else(|| std::env::var("VICTORY_INTEL_MAX_CS_DXIL_KB").ok());
        parse_max_cs_dxil_kb(raw.as_deref(), is_intel_host())
    })
}

/// Mode for anti-TDR single-list submission during world entry (`XIAOHU_INTEL_SINGLE_SUBMIT`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SingleSubmitMode {
    Off,
    Auto,
    /// As `auto` was before 3.5.2: also in play, whenever eight pipelines wait to be made.
    Warm,
    Always,
}

impl SingleSubmitMode {
    pub(crate) fn label(self) -> &'static str {
        match self {
            SingleSubmitMode::Off => "0",
            SingleSubmitMode::Auto => "auto",
            SingleSubmitMode::Warm => "warm",
            SingleSubmitMode::Always => "always",
        }
    }
}

/// Pure parser for `XIAOHU_INTEL_SINGLE_SUBMIT`.
pub(crate) fn parse_single_submit_mode(raw: Option<&str>, is_intel: bool) -> SingleSubmitMode {
    match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("0" | "off" | "false" | "no") => SingleSubmitMode::Off,
        Some("always" | "force") => SingleSubmitMode::Always,
        Some("warm") => SingleSubmitMode::Warm,
        Some("1" | "auto" | "on" | "true" | "yes") => SingleSubmitMode::Auto,
        _ => {
            if is_intel {
                SingleSubmitMode::Auto
            } else {
                SingleSubmitMode::Off
            }
        }
    }
}

/// Active single-submit mode.
/// Default: `auto` on Intel, `0` (`Off`) on NVIDIA/AMD.
/// Override: `XIAOHU_INTEL_SINGLE_SUBMIT=0|auto|1|warm|always`.
pub(crate) fn intel_single_submit_mode() -> SingleSubmitMode {
    static MODE: OnceLock<SingleSubmitMode> = OnceLock::new();
    kept(&MODE, card_known(), || {
        let raw = std::env::var("XIAOHU_INTEL_SINGLE_SUBMIT")
            .ok()
            .or_else(|| std::env::var("VICTORY_INTEL_SINGLE_SUBMIT").ok());
        parse_single_submit_mode(raw.as_deref(), is_intel_host())
    })
}

/// Whether `CopyResource` fast-path enforces strict plane-count, sample-count,
/// and format-family compatibility to prevent Intel UMD (`igd12um64xeh`) crashes.
/// Default: ON on Intel, OFF on NVIDIA/AMD.
/// Override: `XIAOHU_INTEL_COPY_GUARD=0|1`.
pub(crate) fn intel_copy_guard() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    kept(&ON, card_known(), || {
        parse_intel_bool(
            "XIAOHU_INTEL_COPY_GUARD",
            "VICTORY_INTEL_COPY_GUARD",
            is_intel_host(),
        )
    })
}

/// Whether `CreateCommandSignature` is invoked outside the `MADE` mutex so slow
/// Intel driver calls do not stall other command-list recording threads.
/// Default: ON on Intel, OFF on NVIDIA/AMD.
/// Override: `XIAOHU_INTEL_CMD_SIG_UNLOCK=0|1`.
pub(crate) fn intel_cmd_sig_unlock() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    kept(&ON, card_known(), || {
        parse_intel_bool(
            "XIAOHU_INTEL_CMD_SIG_UNLOCK",
            "VICTORY_INTEL_CMD_SIG_UNLOCK",
            is_intel_host(),
        )
    })
}

/// Whether `ExecuteIndirect`'s fast path (`XIAOHU_FAST_INDIRECT`) and GPU-owned
/// `CopyMemoryToMemoryX` charge work units and cut host command lists under
/// `XIAOHU_LIST_CUT` so indirect-mesh lists do not overflow Intel Arc's first
/// 64 KiB command-allocator piece (`0x8000_xxxx_xxxx` GPU page faults).
/// Default: ON on Intel, OFF on NVIDIA/AMD.
/// Override: `XIAOHU_INTEL_INDIRECT_CUT=0|1`.
#[inline]
pub(crate) fn intel_indirect_cut() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        parse_intel_bool(
            "XIAOHU_INTEL_INDIRECT_CUT",
            "VICTORY_INTEL_INDIRECT_CUT",
            is_intel_host(),
        )
    })
}

/// Whether `XIAOHU_LIST_CUT` counts a barrier call by its barriers, and a fresh part by the
/// state recorded into it again, instead of 1 and 0: a call of sixty barriers takes more
/// command memory than a call of one.
/// Default: OFF on every card (a tester's switch).
/// Override: `XIAOHU_INTEL_CUT_BARRIERS=0|1`.
#[inline]
pub(crate) fn intel_cut_barriers() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| parse_intel_bool("XIAOHU_INTEL_CUT_BARRIERS", "VICTORY_INTEL_CUT_BARRIERS", false))
}

/// Whether placed-buffer slices returned in `heaps::put_back` wait for in-flight
/// submissions (`HeapSlots::retire`) before reuse and release empty `ID3D12Heap`s
/// outside `Piece::release` (`host::retire` / `host::drop_later`) instead of
/// synchronously inside `~ID3D12Resource`.
/// Default: ON on Intel, OFF on NVIDIA/AMD.
/// Override: `XIAOHU_INTEL_HEAP_RETIRE=0|1`.
#[inline]
pub(crate) fn intel_heap_retire() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        parse_intel_bool(
            "XIAOHU_INTEL_HEAP_RETIRE",
            "VICTORY_INTEL_HEAP_RETIRE",
            is_intel_host(),
        )
    })
}

/// Whether bottom-level ray tracing structures that are updated in place are built for a quick
/// build instead of a quick trace ([`crate::rt_flags`]): with the title's flags for them
/// (`0x07`, updated with `0x27`) an Arc B580 is said to stop (`0x887A0006`).
/// Default: ON on Intel, OFF on NVIDIA/AMD.
/// Override: `XIAOHU_INTEL_REFIT_FAST_BUILD=0|1`.
#[inline]
pub(crate) fn intel_refit_fast_build() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        parse_intel_bool(
            "XIAOHU_INTEL_REFIT_FAST_BUILD",
            "VICTORY_INTEL_REFIT_FAST_BUILD",
            is_intel_host(),
        )
    })
}

// ============================================================================
// Process-wide Intel IGC compilation mutex + lightweight blob-load mutex
// ============================================================================

static IGC_LOCK: Mutex<()> = Mutex::new(());
static BLOB_LOAD_LOCK: Mutex<()> = Mutex::new(());

thread_local! {
    static HOLDS_IGC: Cell<bool> = const { Cell::new(false) };
    static HOLDS_BLOB_LOAD: Cell<bool> = const { Cell::new(false) };
}

/// Guard holding `IGC_LOCK` with priority elevation so a `BELOW_NORMAL` worker
/// holding the global compiler mutex is not starved while blocking other threads.
pub(crate) struct IgcGuard {
    _guard: std::sync::MutexGuard<'static, ()>,
    prev_priority: Option<i32>,
}

impl Drop for IgcGuard {
    fn drop(&mut self) {
        HOLDS_IGC.with(|c| c.set(false));
        #[cfg(windows)]
        if let Some(prev) = self.prev_priority {
            // SAFETY: restores the priority of our own current thread.
            unsafe {
                use windows::Win32::System::Threading::{
                    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY,
                };
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY(prev));
            }
        }
    }
}

/// Re-entrant lock serializing cold D3D12 PSO compilation across all threads
/// when `XIAOHU_INTEL_IGC_LOCK` is active. Returns `None` immediately on
/// NVIDIA/AMD (or if this thread already holds the lock).
pub(crate) fn igc_lock() -> Option<IgcGuard> {
    if !intel_igc_lock() || HOLDS_IGC.with(Cell::get) {
        return None;
    }
    let guard = IGC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    HOLDS_IGC.with(|c| c.set(true));
    #[cfg(windows)]
    let prev_priority = {
        // SAFETY: queries and elevates only our own current thread while holding `IGC_LOCK`.
        unsafe {
            use windows::Win32::System::Threading::{
                GetCurrentThread, GetThreadPriority, SetThreadPriority, THREAD_PRIORITY_IDLE,
                THREAD_PRIORITY_NORMAL,
            };
            let cur = GetCurrentThread();
            let prev = GetThreadPriority(cur);
            if (THREAD_PRIORITY_IDLE.0..THREAD_PRIORITY_NORMAL.0).contains(&prev)
                && SetThreadPriority(cur, THREAD_PRIORITY_NORMAL).is_ok()
            {
                Some(prev)
            } else {
                None
            }
        }
    };
    #[cfg(not(windows))]
    let prev_priority = None;
    Some(IgcGuard {
        _guard: guard,
        prev_priority,
    })
}

/// Guard holding `BLOB_LOAD_LOCK` (decoupled from cold `IGC_LOCK`).
pub(crate) struct BlobLoadGuard {
    _guard: std::sync::MutexGuard<'static, ()>,
}

impl Drop for BlobLoadGuard {
    fn drop(&mut self) {
        HOLDS_BLOB_LOAD.with(|c| c.set(false));
    }
}

/// Lightweight lock for fast `CachedPSO` blob loads so Intel UMD never runs
/// concurrent blob loads while staying decoupled from slow cold IGC compiles.
pub(crate) fn blob_load_lock() -> Option<BlobLoadGuard> {
    if !intel_igc_lock() || HOLDS_BLOB_LOAD.with(Cell::get) {
        return None;
    }
    let guard = BLOB_LOAD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    HOLDS_BLOB_LOAD.with(|c| c.set(true));
    Some(BlobLoadGuard { _guard: guard })
}

// ============================================================================
// World-entry anti-TDR single-list submission state machine
// ============================================================================

static PRESENTED_FRAMES: AtomicU64 = AtomicU64::new(0);
static LAST_SLOW_SUBMIT_MS: AtomicU64 = AtomicU64::new(0);
/// Whether the last batch went out list by list, and how often that changed.
static SINGLE_NOW: AtomicBool = AtomicBool::new(false);
static SINGLE_CHANGES: AtomicU64 = AtomicU64::new(0);
/// The changes that get a line in the log.
const SINGLE_CHANGES_SAID: u64 = 64;

/// The frames of the world on the screen. A pass over the view heap is the sign of one
/// (`crate::draw::last_heap_pass`): it comes when a world frame's first list is recorded, before
/// anything of the frame is submitted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WorldFrames {
    /// The last pass a present saw.
    pass: u64,
    /// Presents in a row without a new pass.
    quiet: u64,
    /// World frames presented since the screen last showed none, or since the world last stood
    /// still ([`WORLD_GAP_MS`], or the title held the game for its streaming).
    shown: u64,
    /// When the last frame was presented.
    last_ms: u64,
}

impl WorldFrames {
    const NONE: WorldFrames = WorldFrames { pass: 0, quiet: 0, shown: 0, last_ms: 0 };

    fn dark(&self) -> bool {
        self.shown == 0 || self.quiet >= DARK_PRESENTS
    }

    fn stood_still(&self, now_ms: u64, held: bool) -> bool {
        held || now_ms.saturating_sub(self.last_ms) > WORLD_GAP_MS
    }

    /// A frame was presented; `pass` is the last pass so far, `held` whether the title holds the
    /// game for its streaming.
    fn presented(&mut self, pass: u64, now_ms: u64, held: bool) {
        if self.stood_still(now_ms, held) || (pass != self.pass && self.dark()) {
            self.shown = 0;
        }
        self.last_ms = now_ms;
        if pass == self.pass {
            self.quiet = self.quiet.saturating_add(1);
        } else {
            (self.pass, self.quiet) = (pass, 0);
            self.shown = self.shown.saturating_add(1);
        }
    }

    /// World frames shown before the one submitted now, with the last pass at `pass`; `None`
    /// while there is no world: a menu, a movie, a loading screen.
    fn before_this_one(&self, pass: u64, now_ms: u64, held: bool) -> Option<u64> {
        if self.dark() {
            return (pass != self.pass).then_some(0);
        }
        Some(if self.stood_still(now_ms, held) { 0 } else { self.shown })
    }
}

static WORLD_FRAMES: Mutex<WorldFrames> = Mutex::new(WorldFrames::NONE);

/// Records a presented frame (called from `Host::present` after `SwapChain::Present`).
pub(crate) fn note_frame_presented() {
    PRESENTED_FRAMES.fetch_add(1, Ordering::Relaxed);
    if watches_submits() {
        let pass = crate::draw::last_heap_pass();
        let (now_ms, held) = (crate::host::now_us() / 1000, crate::pager::held_for_streaming());
        WORLD_FRAMES.lock().unwrap_or_else(|e| e.into_inner()).presented(pass, now_ms, held);
    }
}

/// Whether a submission's time matters here: only where a slow one is answered by single
/// submits ([`note_submit_elapsed_ms`]).
pub(crate) fn watches_submits() -> bool {
    matches!(intel_single_submit_mode(), SingleSubmitMode::Auto | SingleSubmitMode::Warm)
}

/// Records a slow (>800 ms) submission duration so `auto` single-submit engages
/// a short cooldown to prevent back-to-back WDDM TDRs.
pub(crate) fn note_submit_elapsed_ms(elapsed_ms: u64, now_ms: u64) {
    if elapsed_ms > 800 {
        LAST_SLOW_SUBMIT_MS.store(now_ms.max(1), Ordering::Relaxed);
    }
}

/// Pure evaluator for whether a batch of `list_count` command lists should be
/// submitted one list per `ExecuteCommandLists` call.
///
/// What it is for: Windows resets a card that is over two seconds at one packet, and a large
/// batch of a world's first frames was such a packet. `world` is the world frames shown before
/// this one, `None` without a world ([`WorldFrames::before_this_one`]). Pipelines that wait to
/// be made (`making`) say that a world is being got ready, but only while none is shown: they
/// are the processor's work and make no batch longer. In play eight of them wait for minutes on
/// end, and each frame went out as 150 to 300 submissions.
pub(crate) fn single_submit_eval(
    mode: SingleSubmitMode,
    list_count: usize,
    presented_frames: u64,
    world: Option<u64>,
    making: u64,
    now_ms: u64,
    last_slow_ms: u64,
) -> Option<&'static str> {
    if list_count <= 1 {
        return None;
    }
    match mode {
        SingleSubmitMode::Off => None,
        SingleSubmitMode::Always => Some("always"),
        SingleSubmitMode::Auto | SingleSubmitMode::Warm => {
            if presented_frames == 0 && list_count >= 8 {
                Some("first-world-frame")
            } else if (1..=WORLD_ENTRY_FRAMES).contains(&presented_frames) {
                Some("first-frames")
            } else if world.is_some_and(|shown| shown < WORLD_ENTRY_FRAMES) {
                Some("world-entry-frames")
            } else if making >= 8 && (world.is_none() || mode == SingleSubmitMode::Warm) {
                Some("shader-warm-burst")
            } else if last_slow_ms != 0
                && now_ms.saturating_sub(last_slow_ms) <= SLOW_SUBMIT_COOLDOWN_MS
            {
                Some("slow-submit-cooldown")
            } else {
                None
            }
        }
    }
}

/// Returns `true` when `list_count` command lists should be submitted individually
/// to avoid exceeding the 2-second WDDM TDR window during world entry / warmup.
pub(crate) fn single_submit_active(list_count: usize, now_ms: u64) -> bool {
    let mode = intel_single_submit_mode();
    if mode == SingleSubmitMode::Off || list_count <= 1 {
        return false;
    }
    let (pass, held) = (crate::draw::last_heap_pass(), crate::pager::held_for_streaming());
    let reason = single_submit_eval(
        mode,
        list_count,
        PRESENTED_FRAMES.load(Ordering::Relaxed),
        WORLD_FRAMES.lock().unwrap_or_else(|e| e.into_inner()).before_this_one(pass, now_ms, held),
        crate::pipeline::making(),
        now_ms,
        LAST_SLOW_SUBMIT_MS.load(Ordering::Relaxed),
    );
    if SINGLE_NOW.swap(reason.is_some(), Ordering::Relaxed) != reason.is_some()
        && SINGLE_CHANGES.fetch_add(1, Ordering::Relaxed) < SINGLE_CHANGES_SAID
    {
        tracing::info!(
            mode = mode.label(),
            reason = reason.unwrap_or("over"),
            lists = list_count,
            pipelines_waiting = crate::pipeline::making(),
            "intel single-submit: command lists go out {} from here on (XIAOHU_INTEL_SINGLE_SUBMIT)",
            if reason.is_some() { "one by one" } else { "together" }
        );
    }
    reason.is_some()
}

// ============================================================================
// Strict CopyResource compatibility check (`XIAOHU_INTEL_COPY_GUARD`)
// ============================================================================

/// Pure compatibility check for `CopyResource` fast-path on Intel GPUs:
/// requires identical layout, sample count/quality, plane count, and DXGI
/// format family (prevents `igd12um64xeh` crashes on 2-plane depth-stencil
/// vs 1-plane depth or mismatched format families).
#[allow(clippy::too_many_arguments)]
pub(crate) fn copy_resource_compatible(
    to_sample_count: u32,
    to_sample_quality: u32,
    from_sample_count: u32,
    from_sample_quality: u32,
    to_planes: u32,
    from_planes: u32,
    to_family: u32,
    from_family: u32,
) -> bool {
    to_sample_count == from_sample_count
        && to_sample_quality == from_sample_quality
        && to_planes == from_planes
        && to_family == from_family
}

// ============================================================================
// Startup effective-switches logging & summary (for logs + REPORT.cmd)
// ============================================================================

/// Logs the effective state of every Intel workaround switch on startup so run
/// logs and crash reports always show which fixes were active.
pub(crate) fn log_intel_switches(is_intel: bool, device_id: u32) {
    let test_vendor = test_vendor_intel();
    let effective_intel = is_intel_host_for(is_intel, crate::host::on_wine(), test_vendor);
    let intel_gen = if is_intel {
        generation(device_id).map_or("unknown", IntelGen::label)
    } else if test_vendor {
        "forced-test"
    } else {
        "non-intel"
    };
    tracing::info!(
        is_intel = effective_intel,
        real_intel = is_intel,
        test_vendor,
        device_id = format_args!("{device_id:#06x}"),
        intel_gen,
        no_background_work = u8::from(intel_no_background_work()),
        igc_lock = u8::from(intel_igc_lock()),
        max_cs_dxil_kb = intel_max_cs_dxil_kb(),
        single_submit = intel_single_submit_mode().label(),
        copy_guard = u8::from(intel_copy_guard()),
        cmd_sig_unlock = u8::from(intel_cmd_sig_unlock()),
        indirect_cut = u8::from(intel_indirect_cut()),
        heap_retire = u8::from(intel_heap_retire()),
        mesh_rest = crate::mesh_rest::mode().label(),
        worker_cap = u8::from(intel_worker_cap()),
        frame_compiles = u8::from(intel_frame_compiles()),
        shared_roots = u8::from(intel_shared_roots()),
        upload_ahead_short = u8::from(upload_ahead_short()),
        ray_bins = u8::from(crate::shader_replace::ray_bins_translated()),
        depth_only_pixels = u8::from(crate::depth_pixel::on()),
        every_thread_waits = u8::from(xiaohu_shader::emit::every_thread_waits()),
        mesh_fold = u8::from(xiaohu_shader::emit::intel_mesh_fold()),
        "intel switches: effective settings"
    );
    if test_vendor && !is_intel {
        tracing::info!(
            "intel pose (XIAOHU_TEST_VENDOR=intel): still by this PC's own card: {POSE_KEEPS}"
        );
    }
}

/// Compact summary of every `XIAOHU_INTEL_*` workaround switch currently active
/// (`"none"` when all are off; otherwise comma-separated `name=value` pairs).
pub(crate) fn active_intel_switches_summary() -> String {
    let mut active: Vec<String> = Vec::new();
    if intel_no_background_work() {
        active.push("no_background_work=1".to_owned());
    }
    if intel_igc_lock() {
        active.push("igc_lock=1".to_owned());
    }
    let max_kb = intel_max_cs_dxil_kb();
    if max_kb > 0 {
        active.push(format!("max_cs_dxil_kb={max_kb}"));
    }
    let ss = intel_single_submit_mode();
    if ss != SingleSubmitMode::Off {
        active.push(format!("single_submit={}", ss.label()));
    }
    if intel_copy_guard() {
        active.push("copy_guard=1".to_owned());
    }
    if intel_cmd_sig_unlock() {
        active.push("cmd_sig_unlock=1".to_owned());
    }
    if intel_indirect_cut() {
        active.push("indirect_cut=1".to_owned());
    }
    if intel_heap_retire() {
        active.push("heap_retire=1".to_owned());
    }
    let mr = crate::mesh_rest::mode();
    if mr != crate::mesh_rest::Mode::Off {
        active.push(format!("mesh_rest={}", mr.label()));
    }
    if intel_worker_cap() {
        active.push("worker_cap=1".to_owned());
    }
    if intel_frame_compiles() {
        active.push("frame_compiles=1".to_owned());
    }
    if intel_shared_roots() {
        active.push("shared_roots=1".to_owned());
    }
    if crate::shader_replace::ray_bins_translated() {
        active.push("ray_bins=1".to_owned());
    }
    if crate::depth_pixel::on() {
        active.push("depth_only_pixels=1".to_owned());
    }
    if xiaohu_shader::emit::every_thread_waits() {
        active.push("every_thread_waits=1".to_owned());
    }
    if xiaohu_shader::emit::intel_mesh_fold() {
        active.push("mesh_fold=1".to_owned());
    }
    if active.is_empty() {
        "none".to_owned()
    } else {
        active.join(",")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generation_matches_known_intel_device_ids() {
        assert_eq!(generation(0x56a2), Some(IntelGen::Alchemist)); // Arc A580
        assert_eq!(generation(0x56a0), Some(IntelGen::Alchemist)); // Arc A770
        assert_eq!(generation(0x56a5), Some(IntelGen::Alchemist)); // Arc A380
        assert_eq!(generation(0xe20b), Some(IntelGen::Battlemage)); // Arc B580
        assert_eq!(generation(0xe20c), Some(IntelGen::Battlemage)); // Arc B570
        assert_eq!(generation(0x7d55), Some(IntelGen::Alchemist)); // Meteor Lake, built in
        assert_eq!(generation(0x64a0), Some(IntelGen::Battlemage)); // Arc 140V, built in
        assert_eq!(generation(0x2786), None); // NVIDIA RTX 4070
        assert_eq!(generation(0x7590), None); // AMD RX 9060 XT
        assert_eq!(generation(0), None);
    }

    #[test]
    fn a_switch_is_read_once_from_the_time_the_card_is_known() {
        let cell = OnceLock::new();
        assert!(!kept(&cell, false, || false), "no card yet");
        assert!(kept(&cell, false, || true), "read again");
        assert!(kept(&cell, true, || true));
        assert!(kept(&cell, true, || panic!("read again")));
    }

    #[test]
    fn vendor_gate_defaults_on_for_intel_and_off_for_other_vendors_with_overrides() {
        // Default unset: ON on Intel, OFF on NVIDIA/AMD.
        assert!(parse_intel_bool_val(None, true));
        assert!(!parse_intel_bool_val(None, false));

        // Explicit 0/off disables even on Intel.
        for off in ["0", "off", "false", "no", " OFF "] {
            assert!(!parse_intel_bool_val(Some(off), true), "{off}");
            assert!(!parse_intel_bool_val(Some(off), false), "{off}");
        }

        // Explicit 1/on forces even on NVIDIA/AMD.
        for on in ["1", "on", "true", "yes", " ON "] {
            assert!(parse_intel_bool_val(Some(on), false), "{on}");
            assert!(parse_intel_bool_val(Some(on), true), "{on}");
        }

        // Test vendor parser accepts intel/0x8086/8086 only.
        assert!(parse_test_vendor_intel(Some("intel")));
        assert!(parse_test_vendor_intel(Some(" INTEL ")));
        assert!(parse_test_vendor_intel(Some("0x8086")));
        assert!(parse_test_vendor_intel(Some("8086")));
        assert!(!parse_test_vendor_intel(Some("nvidia")));
        assert!(!parse_test_vendor_intel(Some("amd")));
        assert!(!parse_test_vendor_intel(None));

        // Windows Intel driver workarounds stay off under Wine/ANV unless forced via test vendor.
        assert!(is_intel_host_for(true, false, false));
        assert!(!is_intel_host_for(true, true, false));
        assert!(is_intel_host_for(false, true, true));
        assert!(!is_intel_host_for(false, false, false));
    }

    #[test]
    fn a_run_that_poses_goes_by_intels_rules_on_any_card() {
        for vendor in [0, 0x10de, 0x1002, 0x8086] {
            assert_eq!(rules_vendor_for(vendor, false), vendor, "{vendor:#06x} as it is");
            assert_eq!(rules_vendor_for(vendor, true), PCI_VENDOR_INTEL, "{vendor:#06x} posing");
        }
    }

    #[test]
    fn several_compiles_at_a_time_need_the_compiler_lock_off() {
        assert!(igc_lock_default(true, false), "Intel: one compile at a time");
        assert!(!igc_lock_default(true, true), "the workers would wait for each other");
        assert!(!igc_lock_default(false, false), "other makers: no lock");
        // The lock's own switch still decides.
        assert!(parse_intel_bool_val(Some("1"), igc_lock_default(true, true)));
        assert!(!parse_intel_bool_val(Some("0"), igc_lock_default(true, false)));
    }

    #[test]
    fn max_cs_dxil_kb_gates_by_vendor_and_accepts_overrides() {
        assert_eq!(parse_max_cs_dxil_kb(None, true), 1536);
        assert_eq!(parse_max_cs_dxil_kb(None, false), 0);
        assert_eq!(parse_max_cs_dxil_kb(Some("0"), true), 0);
        assert_eq!(parse_max_cs_dxil_kb(Some("off"), true), 0);
        assert_eq!(parse_max_cs_dxil_kb(Some("1"), false), 1536);
        assert_eq!(parse_max_cs_dxil_kb(Some("2048"), false), 2048);
        assert_eq!(parse_max_cs_dxil_kb(Some("512"), true), 512);
    }

    #[test]
    fn single_submit_mode_and_state_machine_transitions() {
        assert_eq!(parse_single_submit_mode(None, true), SingleSubmitMode::Auto);
        assert_eq!(parse_single_submit_mode(None, false), SingleSubmitMode::Off);
        assert_eq!(parse_single_submit_mode(Some("0"), true), SingleSubmitMode::Off);
        assert_eq!(parse_single_submit_mode(Some("1"), false), SingleSubmitMode::Auto);
        assert_eq!(
            parse_single_submit_mode(Some("always"), false),
            SingleSubmitMode::Always
        );

        assert_eq!(parse_single_submit_mode(Some("warm"), true), SingleSubmitMode::Warm);

        // Off never splits; single list never splits.
        let eval = single_submit_eval;
        assert_eq!(eval(SingleSubmitMode::Off, 16, 0, None, 50, 1000, 900), None);
        assert_eq!(eval(SingleSubmitMode::Always, 1, 0, None, 50, 1000, 900), None);
        assert_eq!(eval(SingleSubmitMode::Always, 4, 100, Some(90), 0, 99_000, 0), Some("always"));

        // Auto: the run's first frames.
        let auto = SingleSubmitMode::Auto;
        assert_eq!(eval(auto, 4, 0, None, 0, 1000, 0), None);
        assert_eq!(eval(auto, 8, 0, None, 0, 1000, 0), Some("first-world-frame"));
        assert_eq!(eval(auto, 3, 5, None, 0, 1000, 0), Some("first-frames"));
        assert_eq!(eval(auto, 16, 20, None, 0, 10_000, 0), None, "a menu with nothing to make");
        // While the world loads, and its first ten frames, however late in the run.
        assert_eq!(eval(auto, 16, 20, None, 8, 10_000, 0), Some("shader-warm-burst"));
        assert_eq!(eval(auto, 16, 9_000, Some(0), 0, 10_000, 0), Some("world-entry-frames"));
        assert_eq!(eval(auto, 16, 9_000, Some(9), 0, 10_000, 0), Some("world-entry-frames"));
        // In play, however many pipelines wait.
        assert_eq!(eval(auto, 16, 9_000, Some(10), 5_000, 10_000, 0), None);
        // Behind a slow submission, there too.
        assert_eq!(eval(auto, 16, 9_000, Some(500), 0, 12_000, 10_000), Some("slow-submit-cooldown"));
        assert_eq!(eval(auto, 16, 9_000, Some(500), 0, 16_000, 10_000), None);
        // The rule before 3.5.2.
        assert_eq!(eval(SingleSubmitMode::Warm, 16, 9_000, Some(500), 8, 10_000, 0), Some("shader-warm-burst"));
    }

    /// Presents and submissions 16 ms apart, unless a test moves the clock itself.
    struct Screen {
        world: WorldFrames,
        now_ms: u64,
        held: bool,
    }

    impl Screen {
        fn new() -> Self {
            Screen { world: WorldFrames::NONE, now_ms: 1_000, held: false }
        }

        fn present(&mut self, pass: u64) {
            self.now_ms += 16;
            self.world.presented(pass, self.now_ms, self.held);
        }

        fn before(&self, pass: u64) -> Option<u64> {
            self.world.before_this_one(pass, self.now_ms + 8, self.held)
        }

        /// `frames` frames of a world, the last one's pass.
        fn play(&mut self, from: u64, frames: u64) -> u64 {
            for pass in from..from + frames {
                self.present(pass);
            }
            from + frames - 1
        }
    }

    #[test]
    fn a_world_begins_with_the_first_pass_after_a_dark_screen() {
        let mut s = Screen::new();
        // The menus: no pass at all.
        for _ in 0..300 {
            s.present(0);
            assert_eq!(s.before(0), None);
        }
        // The first world frame is recorded: known before it is submitted.
        assert_eq!(s.before(301), Some(0));
        for n in 1..=20 {
            s.present(300 + n);
            assert_eq!(s.before(301 + n), Some(n));
        }
        // One present may see two passes and the next ones none: still play.
        for _ in 0..DARK_PRESENTS - 1 {
            s.present(320);
            assert_eq!(s.before(320), Some(20));
        }
        s.present(325);
        assert_eq!(s.before(325), Some(21));
        // A loading screen, and the next world counts from the start.
        for _ in 0..DARK_PRESENTS {
            s.present(325);
        }
        assert_eq!(s.before(325), None);
        assert_eq!(s.before(700), Some(0));
        s.present(700);
        assert_eq!(s.before(701), Some(1));
    }

    #[test]
    fn a_world_that_stood_still_counts_from_the_start_without_a_dark_screen() {
        // A journey: the old world on the screen, one long frame, the new one.
        let mut s = Screen::new();
        let last = s.play(1, 500);
        assert_eq!(s.before(last + 1), Some(500));
        s.now_ms += WORLD_GAP_MS + 1;
        assert_eq!(s.before(last + 1), Some(0), "its first frame, before it is submitted");
        assert_eq!(s.before(last), Some(0), "also where the present before saw its pass");
        s.present(last + 1);
        assert_eq!(s.before(last + 2), Some(1));
        let last = s.play(last + 2, 9);
        assert_eq!(s.before(last + 1), Some(WORLD_ENTRY_FRAMES), "and ten frames later it is over");
        // A short hitch is none.
        s.now_ms += WORLD_GAP_MS / 2;
        assert_eq!(s.before(last + 1), Some(WORLD_ENTRY_FRAMES));

        // The title holds the game for its streaming, with a picture on the screen.
        let last = s.play(last + 1, 300);
        s.held = true;
        assert_eq!(s.before(last + 1), Some(0));
        let last = s.play(last + 1, 60);
        assert_eq!(s.before(last + 1), Some(0), "as long as it holds");
        s.held = false;
        assert_eq!(s.before(last + 1), Some(1), "and the first frames behind it");
        let last = s.play(last + 1, 9);
        assert_eq!(s.before(last + 1), Some(WORLD_ENTRY_FRAMES));
    }

    #[test]
    fn copy_resource_guard_rejects_plane_sample_and_family_mismatches() {
        // Same family, 1 plane, 1x MSAA -> compatible.
        assert!(copy_resource_compatible(1, 0, 1, 0, 1, 1, 27, 27));
        // 2-plane R32G8X24 vs 1-plane D32 -> rejected.
        assert!(!copy_resource_compatible(1, 0, 1, 0, 2, 1, 19, 39));
        // Same plane count, different format family -> rejected.
        assert!(!copy_resource_compatible(1, 0, 1, 0, 1, 1, 10, 67));
        // Sample count mismatch -> rejected.
        assert!(!copy_resource_compatible(4, 0, 1, 0, 1, 1, 27, 27));
    }

    #[test]
    fn igc_lock_reentrancy_does_not_deadlock() {
        // Acquire directly via the underlying static to verify re-entrant thread-local guard.
        let g1 = IGC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        HOLDS_IGC.with(|c| c.set(true));
        // Re-entrant call on same thread must return None immediately without deadlocking.
        assert!(igc_lock().is_none());
        HOLDS_IGC.with(|c| c.set(false));
        drop(g1);
    }
}
