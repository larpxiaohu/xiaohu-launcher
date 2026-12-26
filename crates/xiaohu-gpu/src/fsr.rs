//! AMD FSR in place of the title's FidelityFX upscaler: the second answer
//! of [`crate::dlss`], whose four entry points pass a context made for FSR
//! here. The title's descriptions are FidelityFX's public API, the same
//! structures AMD's PC runtime takes ([`crate::ffx`]), so FSR is the title's
//! own calls passed on with what names the console replaced by the host's:
//! the backend description, the command list and the resources.
//!
//! The runtime picks the newest upscaler the card has (FSR 4 on the AMD
//! cards that have it, else FSR 3.1); [`version`] says which.
//!
//! AMD's documents ask that every input be readable by a compute shader
//! when the dispatch is recorded, and the output writable
//! (`super-resolution-upscaler.md`, "Input resources"). A title texture's
//! host texture is driven by enhanced barriers alone (`crate::barriers`),
//! and is in the layout the title's barriers leave it in: the state the
//! title states in the description. So each resource is stated as the
//! title states it where that holds the read or unordered access the
//! runtime needs; one stated without (the title's reactive and
//! transparency masks, left as its mask pass wrote them,
//! `gctx_ffx_dispatch_pass_q`) is moved for the
//! dispatch and back by a transition of the title's kind
//! ([`crate::barriers::title_transition`]). Not known, the SDK having no
//! backend source: whether the runtime records barriers of its own on what
//! it is handed.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::{Acquire, Relaxed, Release}};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::core::Interface;

use crate::dlss::{History, Moves, Refusal};
use crate::ffx::{self, Header};
use crate::object::This;

/// `ffxCreateContextDescUpscale`.
#[repr(C)]
#[derive(Clone, Copy)]
struct CreateUpscale {
    header: Header,
    flags: u32,
    max_render: [u32; 2],
    max_upscale: [u32; 2],
    message: Option<Message>,
}

/// `ffxCreateContextDescUpscaleVersion`: the version of the headers the
/// descriptions' layout is from.
#[repr(C)]
struct UpscaleVersion {
    header: Header,
    version: u32,
}

/// `ffxApiMessage`.
type Message = unsafe extern "C" fn(kind: u32, text: *const u16);

/// `ffxDispatchDescUpscale` (its booleans as bytes, as the title writes
/// them).
#[repr(C)]
#[derive(Clone, Copy)]
struct DispatchUpscale {
    header: Header,
    command_list: *mut c_void,
    /// Colour, depth, motion vectors, exposure, reactive, transparency and
    /// composition, output.
    resources: [ffx::Resource; RESOURCE_COUNT],
    jitter: [f32; 2],
    vectors_scale: [f32; 2],
    render: [u32; 2],
    upscale: [u32; 2],
    sharpen: u8,
    sharpness: f32,
    frame_ms: f32,
    pre_exposure: f32,
    reset: u8,
    planes: [f32; 2],
    fov: f32,
    meters: f32,
    flags: u32,
}

const _: () = {
    assert!(std::mem::size_of::<ffx::Resource>() == 0x30);
    assert!(std::mem::size_of::<CreateUpscale>() == 0x30);
    assert!(std::mem::offset_of!(DispatchUpscale, jitter) == 0x168);
    assert!(std::mem::offset_of!(DispatchUpscale, sharpness) == 0x18C);
    assert!(std::mem::offset_of!(DispatchUpscale, reset) == 0x198);
    assert!(std::mem::size_of::<DispatchUpscale>() == 0x1B0);
};

fn stack_slots() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let enabled = xiaohu_core::switch::on("XIAOHU_FSR_STACK_SLOTS") || xiaohu_core::switch::on("VICTORY_FSR_STACK_SLOTS");
        tracing::info!(enabled, "XIAOHU_FSR_STACK_SLOTS");
        enabled
    })
}

/// `ffxQueryDescUpscaleGetResourceRequirements`: the inputs a context cannot
/// do without, and the ones it reads where they are named
/// (`FfxApiQueryResourceIdentifiers`).
#[repr(C)]
struct ResourceRequirements {
    header: Header,
    required: u64,
    optional: u64,
}

/// `FFX_API_QUERY_RESOURCE_INPUT_REACTIVEMASK`.
const READS_REACTIVE: u64 = 1 << 4;

const _: () = assert!(std::mem::size_of::<ResourceRequirements>() == 32);

/// Whether `context` reads a reactive mask it is given: FSR 4 may not, and
/// older versions do not answer.
fn reads_reactive(api: &ffx::Api, context: &mut ffx::Context) -> Option<bool> {
    // It says "done" to this question and answers nothing.
    if crate::mfg::radeon_tool() {
        return None;
    }
    let mut asked = ResourceRequirements {
        header: Header::new(ffx::QUERY_UPSCALE_RESOURCE_REQUIREMENTS),
        required: 0,
        optional: 0,
    };
    // SAFETY: the runtime's context, not shared yet, and a description of the
    // type its header names.
    let result = unsafe { (api.query)(context, (&raw mut asked).cast()) };
    (result == ffx::OK).then(|| takes_reactive(asked.required, asked.optional))
}

fn takes_reactive(required: u64, optional: u64) -> bool {
    (required | optional) & READS_REACTIVE != 0
}

const RESOURCE_COUNT: usize = 7;
const REACTIVE: usize = 4;
const OUTPUT: usize = 6;
/// Colour, depth, motion vectors and output must all have host resources.
const REQUIRED: [usize; 4] = [0, 1, 2, OUTPUT];

fn missing_slots<'a, T>(
    host: &[Option<T>; RESOURCE_COUNT],
    slots: &'a mut [usize; REQUIRED.len()],
) -> &'a [usize] {
    let mut count = 0;
    for i in REQUIRED {
        if host[i].is_none() {
            slots[count] = i;
            count += 1;
        }
    }
    &slots[..count]
}

/// `FFX_UPSCALE_ENABLE_*` create flags the frame generation is told.
const DISPLAY_RESOLUTION_MV: u32 = 1 << 1;
const MV_JITTERED: u32 = 1 << 2;
const DEPTH_INVERTED: u32 = 1 << 3;

/// FSR's optional automatic exposure adjustment.
const AUTO_EXPOSURE: u32 = 1 << 5;

static WITHOUT_AUTO_EXPOSURE: OnceLock<bool> = OnceLock::new();
static PRE_EXPOSURE: OnceLock<Option<f32>> = OnceLock::new();

fn env_var(victory: &str, xiaohu: &str) -> Option<String> {
    std::env::var(xiaohu)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| std::env::var(victory).ok().filter(|v| !v.trim().is_empty()))
}

fn parse_without_auto_exposure(value: Option<&str>) -> bool {
    value.is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    })
}

fn without_auto_exposure() -> bool {
    *WITHOUT_AUTO_EXPOSURE.get_or_init(|| {
        parse_without_auto_exposure(env_var("VICTORY_FSR_AUTO_EXPOSURE", "XIAOHU_FSR_AUTO_EXPOSURE").as_deref())
    })
}

fn parse_pre_exposure(value: Option<&str>) -> Option<f32> {
    value?
        .trim()
        .parse::<f32>()
        .ok()
        .filter(|value| value.is_finite() && *value > 0.0)
}

fn pre_exposure_override() -> Option<f32> {
    *PRE_EXPOSURE.get_or_init(|| {
        parse_pre_exposure(env_var("VICTORY_FSR_PRE_EXPOSURE", "XIAOHU_FSR_PRE_EXPOSURE").as_deref())
    })
}

/// The runtime's answer, at the first ask.
static PREPARED: OnceLock<Result<String, String>> = OnceLock::new();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct VictoryFgPlan {
    /// `None` = auto (DLSS if available, else FSR/MVFG), `Some(2)` = FSR, `Some(3)` = MVFG.
    generator: Option<u32>,
    /// Generated frames per title frame (`0` = off, `1` = 2x, `2` = 3x, `3` = 4x, `4` = 5x, `5` = 6x).
    count: u32,
    source: &'static str,
}

fn env_is_truthy(val: Option<&str>) -> bool {
    val.map(str::trim).is_some_and(|v| {
        v == "1" || v.eq_ignore_ascii_case("on") || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("yes")
    })
}

fn parse_fg_multiplier(val: Option<&str>) -> Option<u32> {
    let raw = val?.trim();
    if raw.is_empty() {
        return None;
    }
    match raw.to_ascii_lowercase().as_str() {
        "0" | "off" | "false" | "no" => Some(0),
        "1" | "on" | "true" | "yes" | "2" | "2x" => Some(1),
        "3" | "3x" => Some(2),
        "4" | "4x" => Some(3),
        "5" | "5x" => Some(4),
        "6" | "6x" => Some(5),
        _ => None,
    }
}

fn env_is_fg_enabled(val: Option<&str>) -> bool {
    parse_fg_multiplier(val).is_some_and(|c| c > 0)
}

fn plan_victory_fg_env(
    xiaohu_fg_set: bool,
    victory_mvfg: Option<&str>,
    victory_fsr_fg: Option<&str>,
    victory_vfg_x: Option<&str>,
    victory_fg: Option<&str>,
    victory_fg_x: Option<&str>,
) -> Option<VictoryFgPlan> {
    if xiaohu_fg_set {
        return None;
    }
    if let Some(count) = crate::mvfg::parse_multiplier(victory_mvfg) {
        return Some(VictoryFgPlan {
            generator: (count > 0).then_some(3),
            count,
            source: "VICTORY_MVFG",
        });
    }
    let dlss_fg_on = env_is_fg_enabled(victory_fg);
    match crate::fsrfg::parse_env_mode(victory_fsr_fg) {
        crate::fsrfg::EnvMode::Analytical | crate::fsrfg::EnvMode::Ml => {
            if dlss_fg_on {
                // Xiaohu combo: auto generator (DLSS MFG on RTX 50, MVFG for >2x, else FSR 3/4 on 2x).
                let count = parse_fg_multiplier(victory_fg_x)
                    .or_else(|| parse_fg_multiplier(victory_fg))
                    .unwrap_or(1);
                return Some(VictoryFgPlan { generator: None, count, source: "VICTORY_FRAMEGEN+VICTORY_FSR_FRAMEGEN" });
            }
            return Some(VictoryFgPlan { generator: Some(2), count: 1, source: "VICTORY_FSR_FRAMEGEN" });
        }
        crate::fsrfg::EnvMode::Off | crate::fsrfg::EnvMode::Auto => {}
    }
    if !dlss_fg_on
        && let Some(count) = crate::mvfg::parse_multiplier(victory_vfg_x)
    {
        return Some(VictoryFgPlan {
            generator: (count > 0).then_some(3),
            count,
            source: "VICTORY_VFG_X",
        });
    }
    None
}

/// Applies Xiaohu frame-generation env aliases (`VICTORY_FSR_FRAMEGEN`,
/// `VICTORY_MVFG`, `VICTORY_VFG_X`) once at startup when `XIAOHU_FRAME_GENERATION`
/// and `XIAOHU_FRAME_GENERATOR` are not explicitly set.
fn apply_victory_fg_env() {
    static APPLIED: OnceLock<()> = OnceLock::new();
    APPLIED.get_or_init(|| {
        let non_empty = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        let xiaohu_fg_set = non_empty("XIAOHU_FRAME_GENERATION").is_some() || non_empty("XIAOHU_FRAME_GENERATOR").is_some();
        let plan = plan_victory_fg_env(
            xiaohu_fg_set,
            non_empty("VICTORY_MVFG").as_deref(),
            non_empty("VICTORY_FSR_FRAMEGEN").as_deref(),
            non_empty("VICTORY_VFG_X").as_deref(),
            non_empty("VICTORY_FRAMEGEN").as_deref(),
            non_empty("VICTORY_FRAMEGEN_X").as_deref(),
        );
        if let Some(plan) = plan {
            crate::dlssfg::ask_generator(plan.generator);
            crate::dlssfg::ask(plan.count);
            tracing::info!(
                source = plan.source,
                generator = ?plan.generator,
                generated_each = plan.count,
                "Xiaohu: applied frame generation env alias"
            );
        }
    });
}

/// Makes the runtime ready ([`crate::ffx::prepare`]) and checks that it
/// offers an upscaler on the host device. Ok: the line to print; Err: why
/// FSR is not used.
pub fn prepare() -> Result<String, String> {
    PREPARED
        .get_or_init(|| {
            let _ = ffx::safe_switch();
            apply_victory_fg_env();
            let line = ffx::prepare()?;
            let offered = ffx::versions(ffx::CREATE_UPSCALE);
            if offered.is_empty() {
                return Err(format!("the FidelityFX runtime offers no upscaler on this device ({line})"));
            }
            if attempts(&offered, newest_major(), ffx::keep_to_version()).next().is_none() {
                return Err(format!("no upscaler fits XIAOHU_FSR_VERSION on this device ({line})"));
            }
            let xiaohu_upscaler_set = std::env::var("XIAOHU_UPSCALER").ok().is_some_and(|v| !v.trim().is_empty());
            if !xiaohu_upscaler_set && env_is_truthy(std::env::var("VICTORY_PC_FSR").ok().as_deref()) {
                crate::dlss::ask_upscaler(Some(crate::dlss::FSR));
                tracing::info!("Xiaohu: VICTORY_PC_FSR=1 -> selecting AMD FSR upscaler");
            }
            Ok(line)
        })
        .clone()
}

/// FSR can answer: [`prepare`] found the runtime and an upscaler.
pub fn ready() -> bool {
    PREPARED.get().is_some_and(Result::is_ok)
}

/// The newest major version of FSR to run (`XIAOHU_FSR_VERSION`): 3 for `3` and `3.1`, `None` for
/// the newest AMD's runtime offers this card, which is the default.
fn newest_major() -> Option<u32> {
    static NEWEST: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    *NEWEST.get_or_init(|| {
        let asked = env_var("VICTORY_FSR_VERSION", "XIAOHU_FSR_VERSION")?;
        let newest = newest_major_of(&asked);
        tracing::info!(asked, newest_major = ?newest, "FSR: version asked for (XIAOHU_FSR_VERSION: 3.1, or auto)");
        newest
    })
}

fn newest_major_of(asked: &str) -> Option<u32> {
    matches!(asked.trim(), "3" | "3.1").then_some(3)
}

/// The versions to try, in order: the one picked, and behind an FSR 4 the newest FSR 3 there is.
/// With `keep` ([`ffx::keep_to_version`]) and a version asked for, every one up to it.
fn to_try(offered: &[(u64, String)], newest: Option<u32>, keep: bool) -> Vec<(u64, &str)> {
    if let Some(cap) = newest.filter(|_| keep) {
        return ffx::within(offered, cap);
    }
    let first = ffx::pick_provider(offered, newest);
    let older = ffx::pick_provider(offered, Some(3));
    first.into_iter().chain(older.filter(|&(id, _)| first.is_some_and(|f| f.0 != id))).collect()
}

/// An unpinned create can select a version above the cap, even after a failed query.
fn attempts(offered: &[(u64, String)], newest: Option<u32>, keep: bool) -> impl Iterator<Item = (Option<u64>, &str)> {
    to_try(offered, newest, keep)
        .into_iter()
        .map(|(id, name)| (Some(id), name))
        .chain((newest.is_none() || !keep).then_some((None, "default")))
}

/// The version the last context made runs, as the runtime names it.
static RUNNING: Mutex<Option<String>> = Mutex::new(None);

/// The FSR version that answers: the one the last context made runs, else
/// the newest the runtime offers (the one it picks).
pub fn version() -> Option<String> {
    let running = RUNNING.lock().unwrap_or_else(|e| e.into_inner()).clone();
    running.or_else(|| {
        if ready() {
            let offered = ffx::versions(ffx::CREATE_UPSCALE);
            ffx::pick_provider(&offered, newest_major()).map(|(_, name)| name.to_owned())
        } else {
            None
        }
    })
}

/// Tracks FSR upscaler runtimes whose owning [`Context`] was already destroyed
/// (`ffxDestroyContext`), while an in-flight / landed host list (`xiaohu-land`
/// or `xiaohu-drop`) still holds the last `Arc<Runtime>`.
///
/// Under `XIAOHU_FSR_SAFE_SWITCH`, [`create`] waits on this tracker before
/// calling `ffxCreateContext` so the old context is fully destroyed first
/// (no concurrent `ffxDestroyContext`/`ffxCreateContext` race and no doubled
/// FSR 4 context in VRAM).
struct RetireTracker {
    pending: Mutex<usize>,
    done: Condvar,
}

impl RetireTracker {
    const fn new() -> Self {
        Self { pending: Mutex::new(0), done: Condvar::new() }
    }

    fn pending_count(&self) -> usize {
        *self.pending.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Marks `retired_flag` under the tracker lock BEFORE the owning `Context`
    /// drops its `Arc<Runtime>`. Because the caller still holds an `Arc` clone,
    /// `Runtime::drop` cannot run until after this returns, making sync and
    /// background drops race-free.
    fn mark_owner_dropped(&self, retired_flag: &AtomicBool) {
        let mut n = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        *n += 1;
        retired_flag.store(true, Release);
    }

    /// Called from `Runtime::drop` AFTER `ffxDestroyContext` returns (and after
    /// releasing `ffx::lifecycle_lock()`).
    fn notify_runtime_dropped(&self, retired_flag: &AtomicBool) {
        if !retired_flag.load(Acquire) {
            return;
        }
        let mut n = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        *n = n.saturating_sub(1);
        if *n == 0 {
            self.done.notify_all();
        }
    }

    /// Waits up to `timeout` until every owner-destroyed runtime has finished
    /// `Runtime::drop`. Returns `(drained, elapsed)`.
    fn wait_all_dropped(&self, timeout: Duration) -> (bool, Duration) {
        let start = Instant::now();
        let mut n = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        while *n > 0 {
            let Some(left) = timeout.checked_sub(start.elapsed()) else {
                return (false, start.elapsed());
            };
            if left.is_zero() {
                return (false, start.elapsed());
            }
            let (guard, wait_res) = self.done.wait_timeout(n, left).unwrap_or_else(|e| e.into_inner());
            n = guard;
            if wait_res.timed_out() && *n > 0 {
                return (false, start.elapsed());
            }
        }
        (true, start.elapsed())
    }
}

static RETIRE_TRACKER: RetireTracker = RetireTracker::new();
/// Safe-switch counters: contexts waited for retirement and timed-out waits.
static SAFE_SWITCH_WAITS: AtomicU64 = AtomicU64::new(0);
static SAFE_SWITCH_TIMEOUTS: AtomicU64 = AtomicU64::new(0);

/// Maximum wait for an old FSR runtime held by `xiaohu-land`/`xiaohu-drop` to
/// finish `ffxDestroyContext` before creating the replacement context.
const RETIRE_WAIT_TIMEOUT: Duration = Duration::from_secs(2);

/// Whether at least one owner-destroyed FSR upscaler runtime is still awaiting
/// final `Arc` drop on a background recycling thread.
pub(crate) fn has_retiring() -> bool {
    RETIRE_TRACKER.pending_count() > 0
}

/// Checks that a dispatch's render and upscale dimensions stay within the
/// context's creation bounds (`max_render` / `max_upscale`).
fn dispatch_fits_context(
    render: [u32; 2],
    upscale: [u32; 2],
    max_render: [u32; 2],
    max_upscale: [u32; 2],
) -> bool {
    render[0] > 0
        && render[1] > 0
        && upscale[0] > 0
        && upscale[1] > 0
        && render[0] <= max_render[0]
        && render[1] <= max_render[1]
        && upscale[0] <= max_upscale[0]
        && upscale[1] <= max_upscale[1]
}

/// The runtime's context. Destroyed when the last share goes: the title's
/// context's, and each host list's that recorded a dispatch of it
/// ([`crate::host::HostList::hold`]), let go once it has run: the runtime
/// releases its resources at once.
struct Runtime {
    /// One caller at a time (`crate::ffx::Api`).
    context: Mutex<ffx::Context>,
    /// Set by `Context::drop` under `XIAOHU_FSR_SAFE_SWITCH` before dropping
    /// the owner's `Arc`, so `Runtime::drop` decrements `RETIRE_TRACKER`.
    retired_by_owner: AtomicBool,
}

// SAFETY: the runtime's handle, used under its lock.
unsafe impl Send for Runtime {}
// SAFETY: as above.
unsafe impl Sync for Runtime {}

impl Drop for Runtime {
    fn drop(&mut self) {
        if let Some(api) = ffx::api() {
            let context = self.context.get_mut().unwrap_or_else(|e| e.into_inner());
            let _ffx = ffx::lifecycle_lock();
            // SAFETY: a context the runtime made, used by nothing still to run.
            let result = unsafe { (api.destroy)(context, std::ptr::null()) };
            drop(_ffx);
            if result != ffx::OK {
                tracing::warn!(result, "FSR: a context could not be destroyed");
            }
            DESTROYED.fetch_add(1, Relaxed);
        }
        RETIRE_TRACKER.notify_runtime_dropped(&self.retired_by_owner);
    }
}

/// What the title asked of its context ([`CreateUpscale`]), and the version of
/// its headers: enough to make it again.
#[derive(Clone, Copy)]
struct Asked {
    flags: u32,
    version: Option<u32>,
    max_render: [u32; 2],
    max_upscale: [u32; 2],
}

/// The FSR side of a context the title made: the runtime's, if it made one.
pub(crate) struct Context {
    asked: Asked,
    /// (Its lock comes before those of the runtime's making.)
    runtime: Mutex<Option<Arc<Runtime>>>,
    /// The runtime refused it, how often and when ([`try_again`]).
    refused: Mutex<Option<Refusal>>,
    /// Those that recorded nothing included.
    dispatches: AtomicU64,
    history: History,
}

/// `XIAOHU_FSR_TRY_AGAIN` (on): a context AMD's runtime refused is made at a
/// later dispatch ([`try_again`]).
fn tries_again() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool_alias(
        &ON,
        "XIAOHU_FSR_TRY_AGAIN",
        "VICTORY_FSR_TRY_AGAIN",
        "an FSR upscaler that was refused is made at a later frame",
    )
}

/// Fills an empty `slot` by `make` once the wait after the last refusal is over
/// ([`Refusal::over`]: after a second, then twice as long each time, a few
/// times in all). The title asks once for its context and does not look at the
/// answer: left empty, the picture stands still under a live interface until
/// the player changes the upscaler, for one moment without card memory.
fn try_again<T>(
    slot: &mut Option<T>,
    refused: &mut Option<Refusal>,
    now: impl Fn() -> Instant,
    make: impl FnOnce() -> Option<T>,
) {
    if slot.is_some() || !refused.is_some_and(|r| r.over(now())) {
        return;
    }
    *slot = make();
    *refused = if slot.is_some() { None } else { Some(Refusal::after(*refused, now())) };
}

impl Context {
    fn runtime(&self) -> Option<Arc<Runtime>> {
        self.runtime.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// [`Context::runtime`] for a dispatch, made now if it was refused before.
    fn runtime_or_again(&self) -> Option<Arc<Runtime>> {
        let mut slot = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_none() && tries_again() {
            let mut refused = self.refused.lock().unwrap_or_else(|e| e.into_inner());
            try_again(&mut *slot, &mut *refused, Instant::now, || {
                let made = make(&self.asked).ok()?;
                tracing::info!("FSR: the upscaler context that was refused was made at a later try (XIAOHU_FSR_TRY_AGAIN)");
                Some(made)
            });
        }
        slot.clone()
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.get_mut().unwrap_or_else(|e| e.into_inner()).take() {
            if ffx::safe_switch() {
                RETIRE_TRACKER.mark_owner_dropped(&runtime.retired_by_owner);
            }
            drop(runtime);
        }
    }
}

/// Since the start: contexts made and destroyed, and refused.
static CREATED: AtomicU64 = AtomicU64::new(0);
static DESTROYED: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);
/// Since the last report: dispatches recorded, failed, and with nothing
/// recorded (no host list, resource or context).
static EVALUATED: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static SKIPPED: AtomicU64 = AtomicU64::new(0);

/// The runtime's messages, the first 50.
unsafe extern "C" fn message(kind: u32, text: *const u16) {
    static SAID: AtomicU64 = AtomicU64::new(0);
    if text.is_null() || SAID.fetch_add(1, Relaxed) >= 50 {
        return;
    }
    let mut len = 0;
    // SAFETY: the runtime passes a terminated string, valid for the call.
    while unsafe { text.add(len).read() } != 0 {
        len += 1;
    }
    // SAFETY: `len` characters, read above.
    let text = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, len) });
    let kind = if kind == 0 { "error" } else { "warning" };
    tracing::warn!(kind, "FSR: the runtime says: {}", text.trim_end());
}

/// The version description in the chain of the title's creation, if it has
/// one.
fn title_version(desc: *const u8) -> Option<u32> {
    // SAFETY: the title's description, its header first.
    let mut next = unsafe { desc.cast::<Header>().read_unaligned() }.next;
    // (The title chains two: its console backend's and the version.)
    for _ in 0..8 {
        if next.is_null() {
            return None;
        }
        // SAFETY: a description of the title's chain.
        let header = unsafe { next.read_unaligned() };
        if header.kind == ffx::CREATE_UPSCALE_VERSION {
            // SAFETY: `ffxCreateContextDescUpscaleVersion`.
            return Some(unsafe { next.cast::<UpscaleVersion>().read_unaligned() }.version);
        }
        next = header.next;
    }
    None
}

/// The title's `ffxCreateContextDescUpscale` made on the PC runtime: its
/// flags and sizes, its version description, the host device's backend in
/// place of its console's, and a message callback of ours (the title gives
/// none). Returns the context and the runtime's result; a refused context
/// has no runtime, and its dispatches record nothing until one is made
/// ([`Context::runtime_or_again`]).
pub(crate) fn create(desc: *const u8) -> (Context, u32) {
    // SAFETY: the title's description of this type.
    let title = unsafe { desc.cast::<CreateUpscale>().read_unaligned() };
    let asked = Asked {
        flags: title.flags,
        version: title_version(desc),
        max_render: title.max_render,
        max_upscale: title.max_upscale,
    };
    wait_for_retiring();
    let (runtime, code) = match make(&asked) {
        Ok(runtime) => (Some(runtime), ffx::OK),
        Err(code) => (None, code),
    };
    let refused = runtime.is_none().then(|| Refusal::after(None, Instant::now()));
    let context = Context {
        asked,
        runtime: Mutex::new(runtime),
        refused: Mutex::new(refused),
        dispatches: AtomicU64::new(0),
        history: History::default(),
    };
    (context, code)
}

/// The contexts the title let go are destroyed before another is made
/// ([`RETIRE_TRACKER`]).
fn wait_for_retiring() {
    if !ffx::safe_switch() || RETIRE_TRACKER.pending_count() == 0 {
        return;
    }
    let pending_before = RETIRE_TRACKER.pending_count();
    let _ = crate::host::drain_landed(RETIRE_WAIT_TIMEOUT);
    let (drained, waited) = RETIRE_TRACKER.wait_all_dropped(RETIRE_WAIT_TIMEOUT);
    let waits = SAFE_SWITCH_WAITS.fetch_add(1, Relaxed) + 1;
    if drained {
        tracing::info!(
            waits,
            pending_before,
            waited_ms = waited.as_millis() as u64,
            "FSR: waited for retiring upscaler context to destroy before recreate (XIAOHU_FSR_SAFE_SWITCH)"
        );
    } else {
        let timeouts = SAFE_SWITCH_TIMEOUTS.fetch_add(1, Relaxed) + 1;
        tracing::warn!(
            waits,
            timeouts,
            pending = RETIRE_TRACKER.pending_count(),
            waited_ms = waited.as_millis() as u64,
            "FSR: timed out waiting for retiring upscaler context to destroy; continuing recreate (XIAOHU_FSR_SAFE_SWITCH)"
        );
    }
}

/// The runtime's context for what the title asked; Err: its answer.
fn make(title: &Asked) -> Result<Arc<Runtime>, u32> {
    let _zone = xiaohu_tracy::zone!("upscaler: FSR context");
    let refused = |why: &str, result: u32| {
        REFUSED.fetch_add(1, Relaxed);
        tracing::error!(
            result,
            "FSR: the title's upscaler context was not made: {why}; its dispatches record nothing and the output keeps \
             what it had"
        );
        Err(if result == ffx::OK { ffx::ERROR } else { result })
    };
    let Some(api) = ffx::api() else { return refused("no FidelityFX runtime", ffx::ERROR) };
    if ffx::backend().is_none() {
        return refused("no host device", ffx::ERROR);
    }
    let create_flags = if without_auto_exposure() {
        title.flags & !AUTO_EXPOSURE
    } else {
        title.flags
    };
    let version = title.version;
    let offered = ffx::versions(ffx::CREATE_UPSCALE);
    let mut picked = attempts(&offered, newest_major(), ffx::keep_to_version()).peekable();
    if picked.peek().is_none() {
        return refused("no provider fits XIAOHU_FSR_VERSION", ffx::ERROR);
    }
    let try_create = |override_id: Option<u64>| -> (ffx::Context, u32) {
        let Some(mut backend) = ffx::backend() else {
            return (std::ptr::null_mut(), ffx::ERROR);
        };
        let mut version_desc = UpscaleVersion {
            header: Header::new(ffx::CREATE_UPSCALE_VERSION),
            version: version.unwrap_or(0),
        };
        if version.is_some() {
            backend.header.next = &mut version_desc.header;
        }
        let mut override_desc = ffx::OverrideVersion {
            header: Header { kind: ffx::OVERRIDE_VERSION, next: &mut backend.header },
            version_id: override_id.unwrap_or(0),
        };
        let next = if override_id.is_some() { &mut override_desc.header } else { &mut backend.header };
        let mut create = CreateUpscale {
            header: Header { kind: ffx::CREATE_UPSCALE, next },
            flags: create_flags,
            max_render: title.max_render,
            max_upscale: title.max_upscale,
            message: Some(message as Message),
        };
        let mut context: ffx::Context = std::ptr::null_mut();
        // Serialize FidelityFX context lifecycle across threads under
        // `XIAOHU_FSR_SAFE_SWITCH`, then serialize compute PSO creation with
        // `igc_lock()` on Intel Arc (`igc-default64.dll`).
        let _ffx = ffx::lifecycle_lock();
        let _igc = crate::intelgen::igc_lock();
        // SAFETY: the runtime's call with a chain of our descriptions, alive
        // for the call.
        let result = unsafe { (api.create)(&mut context, &mut create.header, std::ptr::null()) };
        (context, result)
    };
    // (What the context takes of the card is in no pool of the account:
    // the system's figures around its making say it.)
    let memory = |when| {
        if let Some(host) = crate::host::host() {
            host.log_video_memory(when);
        }
    };
    memory("right before the FSR context is made");
    let (mut made, mut selected) = (None, "default");
    let mut last = ffx::ERROR;
    for (id, name) in picked {
        let (ctx, res) = try_create(id);
        if res == ffx::OK && !ctx.is_null() {
            made = Some((ctx, res));
            selected = name;
            break;
        }
        tracing::warn!(
            result = res,
            provider = name,
            "Xiaohu FSR: this version was refused"
        );
        last = res;
    }
    let (mut context, result) = made.unwrap_or((std::ptr::null_mut(), last));
    memory("right after the FSR context is made");
    if result != ffx::OK || context.is_null() {
        return refused("the runtime refused it", result);
    }
    CREATED.fetch_add(1, Relaxed);
    // (With the player's AMDNR the context is a number of its own, which AMD's runtime would take for an address.)
    let running = if crate::mfg::radeon_tool() { None } else { ffx::provider(&mut context) };
    tracing::info!(
        flags = format_args!("{:#x}", create_flags),
        title_flags = format_args!("{:#x}", title.flags),
        auto_exposure = create_flags & AUTO_EXPOSURE != 0,
        pre_exposure = pre_exposure_override(),
        max_render = format_args!("{}x{}", title.max_render[0], title.max_render[1]),
        max_upscale = format_args!("{}x{}", title.max_upscale[0], title.max_upscale[1]),
        headers = version.map_or("none".to_owned(), |v| format!("{}.{}.{}", v >> 22, (v >> 12) & 0x3FF, v & 0xFFF)),
        selected,
        runs = running.as_deref().unwrap_or("?"),
        "Xiaohu FSR: the title's upscaler context made"
    );
    if crate::upscale_mask::for_fsr() {
        tracing::info!(
            reads = match reads_reactive(api, &mut context) {
                Some(true) => "yes",
                Some(false) => "no",
                None => "it does not say",
            },
            runs = running.as_deref().unwrap_or("?"),
            "upscaler mask: whether this FSR version reads a reactive mask (XIAOHU_UPSCALER_MASK)"
        );
    }
    *RUNNING.lock().unwrap_or_else(|e| e.into_inner()) = running;
    Ok(Arc::new(Runtime { context: Mutex::new(context), retired_by_owner: AtomicBool::new(false) }))
}

/// `ffxQuery` on an FSR context: the jitter phase count, jitter offset and
/// memory queries passed to the runtime on its context, with no chain (each
/// is a header, plain values and out pointers into the title's memory).
/// None: not passed (no runtime context, or another query), for
/// [`crate::dlss::query`] to answer.
pub(crate) fn query(ctx: &Context, desc: *mut u8) -> Option<u32> {
    let runtime = ctx.runtime()?;
    let api = ffx::api()?;
    // SAFETY: the title's description, its header first.
    let kind = unsafe { desc.cast::<Header>().read_unaligned() }.kind;
    let size = match kind {
        ffx::QUERY_UPSCALE_JITTER_PHASE_COUNT => 0x20,
        ffx::QUERY_UPSCALE_JITTER_OFFSET => 0x28,
        ffx::QUERY_UPSCALE_GPU_MEMORY => 0x18,
        _ => return None,
    };
    let mut copy = [0u64; 5];
    // SAFETY: the title's description of `size` bytes, into ours of 40.
    unsafe { std::ptr::copy_nonoverlapping(desc.cast_const(), copy.as_mut_ptr().cast::<u8>(), size) };
    copy[1] = 0;
    let mut context = runtime.context.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: the runtime's context and a description of the type it names.
    Some(unsafe { (api.query)(&mut *context, copy.as_mut_ptr().cast()) })
}

fn once_failed(what: &str, result: u32) {
    FAILED.fetch_add(1, Relaxed);
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::error!(
            what,
            result,
            "FSR: a call failed; the title's upscaled picture is not written (said once; counted)"
        );
    }
}

/// Pure parser for `XIAOHU_FSR_RESOLVE_ORDER` (alias `VICTORY_FSR_RESOLVE_ORDER`,
/// default ON for all vendors): resolves all FSR input/output host handles before
/// recording `title_transition` barriers (so mask alias copies read colour in its
/// original title layout), skips transitions when required resources are missing,
/// and restores transitioned resources in reverse order after dispatch/failure.
fn parse_resolve_order_switch(primary: Option<&str>, alias: Option<&str>) -> bool {
    let raw = primary
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| alias.map(str::trim).filter(|s| !s.is_empty()));
    !matches!(
        raw.map(str::to_ascii_lowercase).as_deref(),
        Some("0" | "false" | "off" | "no")
    )
}

fn resolve_order_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        let primary = std::env::var("XIAOHU_FSR_RESOLVE_ORDER").ok();
        let alias = std::env::var("VICTORY_FSR_RESOLVE_ORDER").ok();
        parse_resolve_order_switch(primary.as_deref(), alias.as_deref())
    })
}

static RESOLVE_ORDER_DISPATCHES: AtomicU64 = AtomicU64::new(0);
static RESOLVE_ORDER_TRANSITIONS: AtomicU64 = AtomicU64::new(0);
static RESOLVE_ORDER_SKIPS: AtomicU64 = AtomicU64::new(0);

fn note_resolve_order_once(dispatched: bool, transitions: usize) {
    if dispatched {
        RESOLVE_ORDER_DISPATCHES.fetch_add(1, Relaxed);
        RESOLVE_ORDER_TRANSITIONS.fetch_add(transitions as u64, Relaxed);
    } else {
        RESOLVE_ORDER_SKIPS.fetch_add(1, Relaxed);
    }
    static LOGGED: AtomicBool = AtomicBool::new(false);
    if !LOGGED.swap(true, Relaxed) {
        tracing::info!(
            dispatches = RESOLVE_ORDER_DISPATCHES.load(Relaxed),
            transitions = RESOLVE_ORDER_TRANSITIONS.load(Relaxed),
            skips = RESOLVE_ORDER_SKIPS.load(Relaxed),
            "FSR: resolving resource handles before title transitions with reverse-order restore (XIAOHU_FSR_RESOLVE_ORDER)"
        );
    }
}

/// Pure helper returning the restore transition sequence in reverse (LIFO) order.
#[cfg(test)]
fn reverse_restore_transitions(moved: &[(usize, u32, u32)]) -> Vec<(usize, u32, u32)> {
    moved.iter().rev().map(|&(i, from, to)| (i, to, from)).collect()
}

/// What the card's time in an FSR upscaler dispatch goes under
/// (`crate::cardzones`).
pub(crate) const CARD_UPSCALING: &str = "layer: FSR upscaling";

/// `ffxDispatch` on an FSR context: the title's description recorded by the
/// runtime into the title's host list where the dispatch stands, with the
/// host list and host resources in place of the title's (each described as
/// the host texture is, the runtime's views being made of it), and the
/// layer's sharpening ([`crate::sharpen`]; the title asks none).
pub(crate) fn dispatch(ctx: &Context, ctx_flags: u32, desc: *const u8, title_list: This, force_reset: bool) -> u32 {
    let _zone = xiaohu_tracy::zone!("upscaler: FSR dispatch");
    // SAFETY: the title's description of this type.
    let title = unsafe { desc.cast::<DispatchUpscale>().read_unaligned() };
    let dispatch_id = ctx.dispatches.fetch_add(1, Relaxed).wrapping_add(1);
    let Some(api) = ffx::api() else { return ffx::ERROR };
    let Some(runtime) = ctx.runtime_or_again() else {
        SKIPPED.fetch_add(1, Relaxed);
        return ffx::ERROR;
    };
    if ffx::safe_switch()
        && !dispatch_fits_context(title.render, title.upscale, ctx.asked.max_render, ctx.asked.max_upscale)
    {
        SKIPPED.fetch_add(1, Relaxed);
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(
                render = format_args!("{}x{}", title.render[0], title.render[1]),
                upscale = format_args!("{}x{}", title.upscale[0], title.upscale[1]),
                max_render = format_args!("{}x{}", ctx.asked.max_render[0], ctx.asked.max_render[1]),
                max_upscale = format_args!("{}x{}", ctx.asked.max_upscale[0], ctx.asked.max_upscale[1]),
                "FSR: skipping dispatch whose render/upscale size exceeds context bounds (said once; counted)"
            );
        }
        return ffx::ERROR;
    }
    let mut code = ffx::ERROR;
    let mut ran = false;
    crate::list::with_state_for_upscaler(title_list, |list, state| {
        ran = true;
        // Time the dispatch as its own zone in the `XIAOHU_CARD_TIMES` sums.
        crate::cardzones::own(list, "layer: upscaler (FSR)");
        let named = title.resources.map(|r| r.resource as This);
        let stated = title.resources.map(|r| r.state);
        // Each resource stated as the title states it, where that holds
        // the runtime's use; else moved for the dispatch (module comment).
        let stack = stack_slots();
        let resolve_first = resolve_order_enabled();
        let order = crate::dlss::input_order();
        let move_inputs = || {
            let moves = Moves::of(
                &named,
                &stated,
                order,
                |t| crate::resource::host_side(t).is_some(),
                |t| crate::resource::alias_of(t).is_some(),
            );
            moves.go(list, &named, order);
            moves
        };
        let mut moves = if resolve_first { Moves::default() } else { move_inputs() };
        let resource = |i: usize| match i {
            OUTPUT => crate::dlss::output_resource(list, named[i]),
            _ => crate::dlss::input_resource(list, named[i]),
        };
        let stack_host;
        let heap_host;
        let host: &[_; RESOURCE_COUNT] = if stack {
            stack_host = std::array::from_fn(resource);
            &stack_host
        } else {
            heap_host = (0..RESOURCE_COUNT).map(resource).collect::<Vec<_>>();
            heap_host.as_slice().try_into().unwrap()
        };
        let mut slots = [0; REQUIRED.len()];
        let heap_missing;
        let missing = if stack { missing_slots(host, &mut slots) } else {
            heap_missing = REQUIRED.into_iter().filter(|&i| host[i].is_none()).collect::<Vec<_>>();
            heap_missing.as_slice()
        };
        let mut result = None;
        if missing.is_empty() {
            if resolve_first {
                moves = move_inputs();
                note_resolve_order_once(true, moves.list().len());
            }
            list.leave_mesh();
            crate::barriers::drop_covered::opaque(list);
            crate::barriers::dirty_stages::mark_all(list);
            let mut d = title;
            let title_reset = title.reset != 0 || force_reset;
            let gaps = crate::dlss::history_gap();
            let now_us = crate::host::now_us();
            let anew = gaps && ctx.history.needs_reset_at(dispatch_id, false, now_us);
            if anew && !title_reset && dispatch_id > 1 {
                static SAID: AtomicU64 = AtomicU64::new(0);
                if SAID.fetch_add(1, Relaxed) < 3 {
                    tracing::info!(
                        dispatch = dispatch_id,
                        "FSR: history restarted, this dispatch does not follow the last one (XIAOHU_UPSCALER_HISTORY_GAP; \
                         said 3 times at most)"
                    );
                }
            }
            let reset = title_reset || anew;
            d.reset = u8::from(reset);
            d.jitter = crate::dlss::sanitize_jitter(d.jitter);
            d.header.next = std::ptr::null_mut();
            d.command_list = list.list.as_raw();
            for (i, resource) in d.resources.iter_mut().enumerate() {
                *resource = match host[i] {
                    Some(h) => ffx::resource(h, moves.stated(i, &named, &stated)),
                    None => ffx::Resource::NONE,
                };
            }
            // (Held to the end of this block, past the dispatch.)
            let particles =
                if host[REACTIVE].is_none() { crate::upscale_mask::title_mask(list, title.render) } else { None };
            if let Some(mask) = &particles {
                d.resources[REACTIVE] = ffx::resource(mask.texture(), ffx::STATE_PIXEL_COMPUTE_READ);
            }
            d.vectors_scale = d.vectors_scale.map(|v| if v.is_finite() && v != 0.0 { v } else { 1.0 });
            if !d.frame_ms.is_finite() || d.frame_ms <= 0.0 {
                d.frame_ms = 16.667;
            }
            if !d.pre_exposure.is_finite() || d.pre_exposure <= 0.0 {
                d.pre_exposure = 1.0;
            }
            let sharpness = crate::sharpen::strength();
            d.sharpen = u8::from(sharpness > 0.0);
            d.sharpness = sharpness;
            if let Some(pre_exposure) = pre_exposure_override() {
                d.pre_exposure = pre_exposure;
            }
            let sanitized_color = host[0].and_then(|c| {
                crate::upscale_sanitize::record(list, state, c, title.render, d.pre_exposure, "FSR")
            });
            if let Some(clean) = sanitized_color.as_ref() {
                d.resources[0] = ffx::resource(clean, ffx::STATE_COMPUTE_READ);
            }
            crate::cardzones::own(list, CARD_UPSCALING);
            let mut context = runtime.context.lock().unwrap_or_else(|e| e.into_inner());
            // SAFETY: the runtime's context, an open host list and live
            // host resources (`sanitized_color` stays alive through dispatch).
            let recorded = unsafe { (api.dispatch)(&mut *context, &d.header) };
            ctx.history.ran_at(dispatch_id, recorded == ffx::OK, now_us);
            result = Some((recorded, reset));
            drop(sanitized_color);
            drop(particles);
        } else {
            if resolve_first {
                note_resolve_order_once(false, 0);
            }
            SKIPPED.fetch_add(1, Relaxed);
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    missing = ?missing,
                    "FSR: a dispatch recorded nothing; a resource the title named (by its place: colour 0, depth 1, \
                     motion vectors 2, output 6) has no host copy, and the output keeps what it had (said once; counted)"
                );
            }
        }
        let moved = moves.list();
        let restore_moved = |list: &crate::host::HostList| {
            if resolve_first {
                for &(i, from, to) in moved.iter().rev() {
                    crate::barriers::title_transition(list, named[i] as usize, u32::MAX, to, from);
                }
            } else {
                for &(i, from, to) in moved {
                    crate::barriers::title_transition(list, named[i] as usize, u32::MAX, to, from);
                }
            }
        };
        let Some((result, reset)) = result else {
            restore_moved(list);
            return;
        };
        // The runtime left the list in a state of its own.
        state.after_foreign(list);
        // The list's run needs the context: destroyed only after it.
        list.hold(Box::new(runtime.clone()));
        // Before frame generation copies depth and motion vectors: the layout
        // an input is moved to holds a shader's read, not a copy.
        restore_moved(list);
        if result == ffx::OK {
            EVALUATED.fetch_add(1, Relaxed);
            code = ffx::OK;
            crate::dlssfg::dispatched(
                list,
                title_list,
                &crate::dlssfg::Dispatched {
                    depth: named[1],
                    vectors: named[2],
                    render: title.render,
                    upscale: title.upscale,
                    vectors_scale: title.vectors_scale,
                    jitter: title.jitter,
                    reset,
                    planes: title.planes,
                    fov: title.fov,
                    depth_inverted: ctx_flags & DEPTH_INVERTED != 0,
                    vectors_jittered: ctx_flags & MV_JITTERED != 0,
                    vectors_at_output: ctx_flags & DISPLAY_RESOLUTION_MV != 0,
                },
            );
        } else {
            once_failed("dispatching", result);
        }
        crate::cardzones::own(list, crate::cardzones::AFTER_UPSCALER);
    });
    if !ran {
        SKIPPED.fetch_add(1, Relaxed);
    }
    code
}

/// The FSR part of the upscaler's report line (diagnostics builds).
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) -> String {
    let per = |v: &AtomicU64| v.swap(0, Relaxed) as f64 / frames;
    format!(
        "FSR {:.2} dispatched, {:.2} failed, {:.2} with nothing recorded (no host list, resource or context); since \
         the start {} contexts made, {} destroyed, {} refused",
        per(&EVALUATED),
        per(&FAILED),
        per(&SKIPPED),
        CREATED.load(Relaxed),
        DESTROYED.load(Relaxed),
        REFUSED.load(Relaxed),
    )
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_fsr_4_is_followed_by_fsr_3_and_3_1_can_be_asked_for() {
        assert_eq!(newest_major_of(" 3.1 "), Some(3));
        assert_eq!(newest_major_of("3"), Some(3));
        for other in ["auto", "4", "", "2"] {
            assert_eq!(newest_major_of(other), None, "{other}");
        }
        let offered = [(7, "4.1.2".to_owned()), (4, "3.1.6".to_owned()), (2, "2.3.4".to_owned())];
        for keep in [false, true] {
            assert_eq!(to_try(&offered, None, keep), [(7, "4.1.2"), (4, "3.1.6")]);
            assert_eq!(to_try(&offered[1..], None, keep), [(4, "3.1.6")]);
            assert!(to_try(&[], None, keep).is_empty());
        }
        assert_eq!(to_try(&offered, Some(3), false), [(4, "3.1.6")]);
        // Asked for 3.1: the older ones behind it, and FSR 4 at no place.
        assert_eq!(to_try(&offered, Some(3), true), [(4, "3.1.6"), (2, "2.3.4")]);
        let ids = |list: &[(u64, String)], cap, keep| attempts(list, cap, keep).map(|(id, _)| id).collect::<Vec<_>>();
        assert_eq!(ids(&offered, Some(3), true), [Some(4), Some(2)]);
        let unknown = [(1, "?".to_owned()), (0, "3.1.6".to_owned())];
        for list in [&offered[..1], &unknown[..], &[]] {
            assert!(ids(list, Some(3), true).is_empty());
            assert_eq!(ids(list, Some(3), false), [None]);
            assert_eq!(ids(list, None, true).last(), Some(&None));
        }
    }

    #[test]
    fn a_refused_context_is_made_at_a_later_dispatch_and_not_at_every_one() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut slot = None;
        let mut refused = Some(Refusal::after(None, start));
        let mut ask = |slot: &mut Option<u32>, ms: u64, answer: Option<u32>| {
            let mut asked = false;
            try_again(slot, &mut refused, || at(ms), || {
                asked = true;
                answer
            });
            asked
        };
        // Not in the frames right behind the refusal.
        assert!(!ask(&mut slot, 16, Some(1)));
        // Refused again a second later: then after two.
        assert!(ask(&mut slot, 1000, None));
        assert!(!ask(&mut slot, 2500, Some(1)));
        assert!(ask(&mut slot, 3000, Some(1)));
        assert_eq!(slot, Some(1));
        // Made: never again.
        assert!(!ask(&mut slot, 600_000, Some(2)));
        // A context that was never refused is not made here.
        let mut empty: Option<u32> = None;
        try_again(&mut empty, &mut None, Instant::now, || panic!("not refused"));
        assert_eq!(empty, None);
    }

    #[test]
    fn a_context_refused_every_time_is_given_up() {
        let start = Instant::now();
        let mut slot: Option<u32> = None;
        let mut refused = Some(Refusal::after(None, start));
        let mut asked = 0;
        for second in 0..3600 {
            try_again(&mut slot, &mut refused, || start + Duration::from_secs(second), || {
                asked += 1;
                None
            });
        }
        assert!((2..10).contains(&asked), "{asked} tries in an hour");
    }

    #[test]
    fn victory_fg_env_aliases_respect_xiaohu_precedence_and_combos() {
        // XIAOHU_FRAME_GENERATION / XIAOHU_FRAME_GENERATOR always win.
        assert_eq!(plan_victory_fg_env(true, Some("3x"), Some("4"), Some("2"), Some("1"), Some("3")), None);

        // Explicit VICTORY_MVFG selects MVFG (generator 3), 2x..4x.
        assert_eq!(
            plan_victory_fg_env(false, Some("3x"), Some("1"), None, None, None),
            Some(VictoryFgPlan { generator: Some(3), count: 2, source: "VICTORY_MVFG" })
        );
        assert_eq!(
            plan_victory_fg_env(false, Some("0"), None, None, None, None),
            Some(VictoryFgPlan { generator: None, count: 0, source: "VICTORY_MVFG" })
        );

        // VICTORY_FSR_FRAMEGEN=1 or 4 without VICTORY_FRAMEGEN selects FSR (generator 2, 2x max).
        assert_eq!(
            plan_victory_fg_env(false, None, Some("1"), None, None, None),
            Some(VictoryFgPlan { generator: Some(2), count: 1, source: "VICTORY_FSR_FRAMEGEN" })
        );
        assert_eq!(
            plan_victory_fg_env(false, None, Some("4"), None, None, None),
            Some(VictoryFgPlan { generator: Some(2), count: 1, source: "VICTORY_FSR_FRAMEGEN" })
        );

        // VICTORY_FRAMEGEN=1 + VICTORY_FSR_FRAMEGEN=1 uses auto generator and supports up to 6x (count 5).
        assert_eq!(
            plan_victory_fg_env(false, None, Some("1"), Some("4"), Some("1"), Some("3")),
            Some(VictoryFgPlan {
                generator: None,
                count: 2,
                source: "VICTORY_FRAMEGEN+VICTORY_FSR_FRAMEGEN",
            })
        );
        assert_eq!(
            plan_victory_fg_env(false, None, Some("1"), None, Some("1"), Some("5")),
            Some(VictoryFgPlan {
                generator: None,
                count: 4,
                source: "VICTORY_FRAMEGEN+VICTORY_FSR_FRAMEGEN",
            })
        );
        assert_eq!(
            plan_victory_fg_env(false, None, Some("1"), None, Some("1"), Some("6")),
            Some(VictoryFgPlan {
                generator: None,
                count: 5,
                source: "VICTORY_FRAMEGEN+VICTORY_FSR_FRAMEGEN",
            })
        );
        assert_eq!(
            plan_victory_fg_env(false, None, Some("1"), None, Some("1"), Some("0")),
            Some(VictoryFgPlan {
                generator: None,
                count: 0,
                source: "VICTORY_FRAMEGEN+VICTORY_FSR_FRAMEGEN",
            })
        );
        // Multiplier values in VICTORY_FRAMEGEN ("2".."6" / "2x".."6x") count as enabled.
        assert_eq!(
            plan_victory_fg_env(false, None, Some("1"), None, Some("4x"), None),
            Some(VictoryFgPlan {
                generator: None,
                count: 3,
                source: "VICTORY_FRAMEGEN+VICTORY_FSR_FRAMEGEN",
            })
        );
        assert_eq!(
            plan_victory_fg_env(false, None, Some("1"), None, Some("6"), None),
            Some(VictoryFgPlan {
                generator: None,
                count: 5,
                source: "VICTORY_FRAMEGEN+VICTORY_FSR_FRAMEGEN",
            })
        );

        // VICTORY_VFG_X alias drives MVFG when neither DLSS FG nor FSR FG is requested.
        assert_eq!(
            plan_victory_fg_env(false, None, None, Some("4"), None, None),
            Some(VictoryFgPlan { generator: Some(3), count: 3, source: "VICTORY_VFG_X" })
        );
        // Stale VICTORY_VFG_X does not hijack VICTORY_FRAMEGEN=1 or VICTORY_FRAMEGEN=3.
        assert_eq!(plan_victory_fg_env(false, None, None, Some("4"), Some("1"), None), None);
        assert_eq!(plan_victory_fg_env(false, None, None, Some("4"), Some("3"), None), None);
    }
    #[test]
    fn missing_slots_report_only_absent_required_resources_in_dispatch_order() {
        let mut slots = [0; REQUIRED.len()];
        for mask in 0u8..128 {
            let host: [_; RESOURCE_COUNT] = std::array::from_fn(|i| (mask & (1 << i) != 0).then_some(()));
            let expected: Vec<_> = [0, 1, 2, 6].into_iter().filter(|&i| host[i].is_none()).collect();
            assert_eq!(missing_slots(&host, &mut slots), expected, "presence mask {mask:#09b}");
        }
    }

    #[test]
    fn a_reactive_mask_is_read_where_it_is_required_or_optional() {
        // Colour, depth and vectors required; exposure optional.
        assert!(!takes_reactive(0b0111, 0b1000));
        assert!(takes_reactive(0b0111, 0b1_1000));
        assert!(takes_reactive(0b1_0111, 0));
        // The transparency and composition mask is another one.
        assert!(!takes_reactive(0b0111, 0b10_0000));
        // Its place in the dispatch: colour, depth, vectors, exposure, it.
        assert_eq!(
            std::mem::offset_of!(DispatchUpscale, resources) + REACTIVE * std::mem::size_of::<ffx::Resource>(),
            0xD8
        );
    }

    #[test]
    fn auto_exposure_override_only_disables_explicitly() {
        assert!(!parse_without_auto_exposure(None));
        assert!(!parse_without_auto_exposure(Some("1")));
        assert!(!parse_without_auto_exposure(Some("on")));
        assert!(!parse_without_auto_exposure(Some(" true ")));
        assert!(parse_without_auto_exposure(Some("0")));
        assert!(parse_without_auto_exposure(Some(" off ")));
        assert!(parse_without_auto_exposure(Some("FALSE")));
        assert!(parse_without_auto_exposure(Some("no")));
    }

    #[test]
    fn pre_exposure_override_accepts_only_positive_finite_floats() {
        assert_eq!(parse_pre_exposure(None), None);
        assert_eq!(parse_pre_exposure(Some("0.25")), Some(0.25));
        assert_eq!(parse_pre_exposure(Some(" 1.0 ")), Some(1.0));
        assert_eq!(parse_pre_exposure(Some("0")), None);
        assert_eq!(parse_pre_exposure(Some("-0.25")), None);
        assert_eq!(parse_pre_exposure(Some("NaN")), None);
        assert_eq!(parse_pre_exposure(Some("inf")), None);
        assert_eq!(parse_pre_exposure(Some("invalid")), None);
    }

    #[test]
    fn retire_tracker_waits_for_background_runtime_drop_and_handles_sync_drop() {
        let tracker = Arc::new(RetireTracker::new());

        // Synchronous owner drop: mark -> drop -> pending returns to 0 immediately.
        let sync_flag = AtomicBool::new(false);
        tracker.mark_owner_dropped(&sync_flag);
        assert_eq!(tracker.pending_count(), 1);
        tracker.notify_runtime_dropped(&sync_flag);
        assert_eq!(tracker.pending_count(), 0);
        assert!(tracker.wait_all_dropped(Duration::from_millis(50)).0);

        // Unmarked (still-live sibling context) drop never underflows or blocks.
        let live_flag = AtomicBool::new(false);
        tracker.notify_runtime_dropped(&live_flag);
        assert_eq!(tracker.pending_count(), 0);

        // Background drop (simulating xiaohu-land / xiaohu-drop): waiter unblocks once released.
        let bg_flag = Arc::new(AtomicBool::new(false));
        tracker.mark_owner_dropped(&bg_flag);
        assert_eq!(tracker.pending_count(), 1);
        let t_bg = Arc::clone(&tracker);
        let f_bg = Arc::clone(&bg_flag);
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            t_bg.notify_runtime_dropped(&f_bg);
        });
        let (drained, _) = tracker.wait_all_dropped(Duration::from_secs(1));
        handle.join().unwrap();
        assert!(drained);
        assert_eq!(tracker.pending_count(), 0);

        // Bounded timeout returns false without hanging if a leak ever holds a clone.
        let stuck_flag = AtomicBool::new(false);
        tracker.mark_owner_dropped(&stuck_flag);
        let (drained, _) = tracker.wait_all_dropped(Duration::from_millis(15));
        assert!(!drained);
        tracker.notify_runtime_dropped(&stuck_flag);
        assert_eq!(tracker.pending_count(), 0);
    }

    #[test]
    fn dispatch_fits_context_rejects_zero_and_oversized_dimensions() {
        assert!(dispatch_fits_context([1488, 832], [2560, 1440], [1488, 832], [2560, 1440]));
        assert!(dispatch_fits_context([1280, 720], [2560, 1440], [1488, 832], [2560, 1440]));
        assert!(!dispatch_fits_context([1712, 960], [2560, 1440], [1488, 832], [2560, 1440]));
        assert!(!dispatch_fits_context([1488, 832], [3840, 2160], [1488, 832], [2560, 1440]));
        assert!(!dispatch_fits_context([0, 832], [2560, 1440], [1488, 832], [2560, 1440]));
        assert!(!dispatch_fits_context([1488, 832], [2560, 0], [1488, 832], [2560, 1440]));
    }

    #[test]
    fn resolve_order_switch_defaults_on_and_restores_in_reverse_order() {
        assert!(parse_resolve_order_switch(None, None));
        assert!(parse_resolve_order_switch(Some(""), None));
        assert!(parse_resolve_order_switch(Some("1"), None));
        assert!(parse_resolve_order_switch(Some("on"), None));
        assert!(parse_resolve_order_switch(None, Some("1")));
        assert!(!parse_resolve_order_switch(Some("0"), None));
        assert!(!parse_resolve_order_switch(Some("off"), None));
        assert!(!parse_resolve_order_switch(Some("false"), Some("1")));
        assert!(!parse_resolve_order_switch(None, Some("0")));

        let moved = [(0usize, 0x4u32, 0x40u32), (4, 0x8, 0x40), (6, 0x40, 0x8)];
        assert_eq!(
            reverse_restore_transitions(&moved),
            vec![(6, 0x8, 0x40), (4, 0x40, 0x8), (0, 0x40, 0x4)]
        );
        assert!(reverse_restore_transitions(&[]).is_empty());
    }
}
