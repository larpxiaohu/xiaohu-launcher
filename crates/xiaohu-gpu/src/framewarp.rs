//! Opt-in NVIDIA Reflex 2 Frame Warp (`XIAOHU_FRAME_WARP`, alias
//! `VICTORY_FRAME_WARP`, default off).
//!
//! Just before a finished frame is shown on screen, reprojects it from the
//! camera it was rendered with to the newest camera aim (from mouse or
//! right-stick input arriving after the title sampled the frame's camera)
//! using NVIDIA NGX feature 15 (`nvngx_latewarp.dll`, major version 310).
//!
//! - When off (default): zero DLL probes, zero depth copies, zero allocations,
//!   and the present path is unchanged.
//! - When on: requires a discrete NVIDIA GPU with NGX core (`_nvngx.dll`)
//!   ready and a player-supplied, NVIDIA-signed `nvngx_latewarp.dll` (v310) in
//!   the DLSS model folder (`XIAOHU_DLSS_PATH` / `VICTORY_DLSS_PATH`, or
//!   `<exe>\dlss` / `<exe>\streamline`). Neither bundled nor downloaded.
//! - Non-FG presents (`crate::host::present`): runs into our own UAV output
//!   texture without mutating the title's presented texture in-place, then
//!   copies/draws the warped output to the swap chain before separate UI
//!   planes and our layer overlay.
//! - Our own FG presents (`crate::dlssfg::Presenting::record_show_from`):
//!   warps each real (`Shown::Kept`, `IsRenderedFrame = 1`) and interpolated
//!   (`Shown::Generated`, `IsRenderedFrame = 0`, blended camera) picture right
//!   before putting it into the swap chain, under legacy barriers, before
//!   separate UI planes and our overlay.
//! - Streamline FG (`crate::slfg::live()`): stands aside cleanly because
//!   Streamline owns its proxy swap chain internally.
//! - Menus, map, pause, radial wheel, pool aim, F1 overlay, Alt-Tab, camera
//!   resets, stationary frames (`< 1e-5` rad), and any runtime/capability
//!   refusal leave the original frame untouched (never a black or stuck frame)
//!   and log at most one `INFO` line per refusal reason.
//! - The title's third-person camera orbits the player. A turn is therefore
//!   made about the player's place, not on the spot ([`OrbitTracker`]): turned
//!   on the spot, the character slid across the warped picture (48 pixels for
//!   one 40 fps frame at 90 degrees a second, 1920x1080). The place is used
//!   only once the title's own cameras are seen to orbit it.
//! - The character still goes through NVIDIA's filter, with its outline cut
//!   from depth at render size. So third person also needs
//!   `XIAOHU_FRAME_WARP_THIRD_PERSON=1`; without it only the first-person
//!   view is warped.

use std::collections::VecDeque;
use std::ffi::{CString, OsStr, c_void};
use std::path::{Path, PathBuf};
use std::sync::atomic::{
    AtomicBool, AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE,
    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
    D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATES, ID3D12GraphicsCommandList,
    ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM,
    DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
};
use windows::core::Interface;

use crate::dlss::{Map, Ngx, Params, lock, model_folder, ngx, result_text, succeeded};
use crate::host::transition;
use crate::slfg::abi::{Float4x4, ReflexCameraData};

/// NGX feature id for NVIDIA Reflex Frame Warp (`NVSDK_NGX_Feature_Latewarp`).
pub(crate) const NGX_FEATURE_LATEWARP: i32 = 15;
/// Player-supplied NVIDIA runtime file name.
pub const RUNTIME_DLL: &str = "nvngx_latewarp.dll";
/// Runtime major version whose NGX parameter contract is implemented here.
pub const RUNTIME_MAJOR_VERSION: u16 = 310;
/// Maximum per-axis warp rotation in radians (~4.0 deg) to bound disocclusion
/// borders and third-person foreground parallax.
pub const MAX_TURN_RAD: f32 = 0.07;
/// Below this per-axis rotation (radians), skip the warp pass completely so
/// stationary views incur zero GPU cost and zero filtering loss.
pub const MIN_TURN_RAD: f32 = 1.0e-5;
/// Sanity cap for monotonic cumulative mouse look delta (radians): if a stamp
/// fell further behind due to a stall or camera cut, fall back to pending delta.
pub const MAX_CUMULATIVE_DELTA_RAD: f64 = 0.5;
/// Maximum queued frame look stamps (matches `crate::reflex::POSTED`).
const MAX_QUEUED_STAMPS: usize = 4;
/// Largest turn (radians, 1.9 degrees) while the camera orbits the player: the
/// background uncovered beside the character is made up by the runtime, and it
/// grows with the turn (39 pixels at 1920x1080 here).
const ORBIT_TURN_RAD: f64 = 0.033;
/// The camera's distance from the player's place, seen from above (metres),
/// that counts as an orbit. Nearer, the camera is pushed into the player.
const ORBIT_REACH_M: std::ops::RangeInclusive<f64> = 0.45..=8.0;

/// Live look input sampled by the HLE input hook (`xiaohu_hle::mousehook`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LookSample {
    /// True while the direct mouse camera is actively controlling the view
    /// (captured, recent `look_pull`, no menu/map/wheel/pool-aim/Alt-stick).
    pub mouse_active: bool,
    /// Unconsumed mouse delta in radians `[heading, pitch]` since the last
    /// `look_pull` (fallback when no frame stamp is available).
    pub mouse_pending: [f32; 2],
    /// Monotonic cumulative mouse turn in radians `[heading, pitch]` including
    /// all raw `WM_INPUT` counts received up to this instant.
    pub mouse_cumulative: [f64; 2],
    /// True while a gamepad right stick is actively driving a live camera.
    pub pad_active: bool,
    /// Extrapolated pad right-stick turn in radians `[heading, pitch]` since
    /// the title's last `look_pull`.
    pub pad_turn: [f32; 2],
}

/// What the title's update of one frame used, read as it hands the frame to
/// the render thread (`xiaohu_hle::mousehook`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FrameStamp {
    /// Cumulative mouse turn `[heading, pitch]` the frame's camera has taken in
    /// (radians); `None` where the mouse does not turn the camera directly.
    pub mouse: Option<[f64; 2]>,
    /// Cumulative turn the title itself took from the right stick (radians).
    pub pad: [f64; 2],
    /// The player's place in the world; `None` where nothing may be warped (in
    /// a vehicle, in a cinematic camera, no player).
    pub player: Option<[f64; 3]>,
    /// The first-person view is on.
    pub first_person: bool,
}

impl FrameStamp {
    /// Mouse and stick turn from `earlier`'s frame to this one's.
    fn turn_since(&self, earlier: &Self) -> Option<[f64; 2]> {
        let mouse = match (self.mouse, earlier.mouse) {
            (Some(now), Some(then)) => [now[0] - then[0], now[1] - then[1]],
            (None, None) => [0.0; 2],
            _ => return None,
        };
        let turn = [0, 1].map(|i| mouse[i] + self.pad[i] - earlier.pad[i]);
        turn.iter().all(|v| v.is_finite()).then_some(turn)
    }
}

/// Callback pair registered by `xiaohu_hle::mousehook`.
struct LookCallbacks {
    read_now: fn() -> Option<LookSample>,
    read_stamp: fn() -> FrameStamp,
}

/// Result of checking a `nvngx_latewarp.dll` binary version.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuntimeCheck {
    Accepted([u16; 4]),
    Missing,
    WrongVersion([u16; 4]),
    NoVersion,
}

/// Pure policy outcome for enabling, standing aside, or refusing Frame Warp.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnableDecision {
    Run,
    Disabled,
    NotNvidia,
    NgxNotReady,
    StreamlineFgActive,
    RuntimeMissing,
    RuntimeVersionMismatch([u16; 4]),
    RuntimeVersionUnknown,
    Unfocused,
    NoFrameInputs,
    DuplicateFrame,
    CameraReset,
    NoLookInput,
    Stationary,
    UnsupportedFormat,
}

/// Camera and depth metadata captured for a rendered frame.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DrawnCamera {
    pub render: [u32; 2],
    pub depth_inverted: bool,
    pub reset: bool,
    /// Camera-to-world 4x4 row-major matrix (row vectors, translation in row 3).
    pub to_world: [[f64; 4]; 4],
    /// View-to-clip 4x4 row-major projection matrix (right-handed, looks down -Z).
    pub to_clip: [[f64; 4]; 4],
}

/// Frame inputs handed from `crate::dlssfg` to `host::present` when FG is off.
pub(crate) struct PresentInputs {
    pub serial: u64,
    pub copies: Arc<crate::dlssfg::InputCopies>,
    pub camera: DrawnCamera,
}

/// Batch metadata attached to `dlssfg::Pictures` so the pacer can warp both
/// real (`Shown::Kept`) and interpolated (`Shown::Generated`) frames.
#[derive(Clone)]
pub(crate) struct FgWarpBatch {
    pub serial: u64,
    pub copies: Arc<crate::dlssfg::InputCopies>,
    pub earlier_to_world: [[f64; 4]; 4],
    pub current: DrawnCamera,
    pub each: u32,
    pub stamped_cum: Option<[f64; 2]>,
    /// How the frame's pictures may be turned; `None`: not at all.
    pub aim: Option<Aim>,
}

/// Which picture of a frame-generation batch is being shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FgShown {
    Kept,
    Generated(usize),
}

/// Warped output returned to `host::present` (already in `state`).
pub(crate) struct WarpedPresent {
    pub resource: ID3D12Resource,
    pub format: DXGI_FORMAT,
    pub state: D3D12_RESOURCE_STATES,
}

/// Warped output returned to `dlssfg::Presenting::record_show_from`.
pub(crate) struct WarpedFg {
    pub resource: ID3D12Resource,
    pub format: DXGI_FORMAT,
    pub state: D3D12_RESOURCE_STATES,
    pub keep: Box<dyn std::any::Any + Send>,
}

/// Environment switch state read once at startup.
static ENV_ON: OnceLock<bool> = OnceLock::new();
/// Live requested state (startup env var or F1 menu toggle).
static ASKED: AtomicBool = AtomicBool::new(false);
/// True when the last eligible present ran Frame Warp.
static RUNNING: AtomicBool = AtomicBool::new(false);
/// Latest human-readable status note for the F1 menu and one-shot INFO log.
static STATUS: Mutex<String> = Mutex::new(String::new());
/// Look callbacks wired from `xiaohu_hle::mousehook`.
static LOOK: OnceLock<LookCallbacks> = OnceLock::new();
/// Cached runtime DLL probe (evaluated only once Frame Warp is asked for).
static RUNTIME_PROBE: OnceLock<Result<[u16; 4], String>> = OnceLock::new();
/// Monotonic serial assigned to each submitted frame's inputs.
static INPUT_SERIAL: AtomicU64 = AtomicU64::new(0);

/// Parses `XIAOHU_FRAME_WARP` (alias `VICTORY_FRAME_WARP`, `XIAOHU_` wins),
/// defaulting to `false` (off).
pub(crate) fn parse_env_switch(primary: Option<&OsStr>, alias: Option<&OsStr>) -> bool {
    xiaohu_core::switch::asked_either_in("XIAOHU_FRAME_WARP", primary, "VICTORY_FRAME_WARP", alias)
        .unwrap_or(false)
}

/// Whether Frame Warp can be asked for at all: only with `XIAOHU_FRAME_WARP_TRY=1`.
/// Taken out on 23 Dec 2026: while the camera turned, the player's character
/// came out blurred. Without it a value in a settings file does nothing, and
/// neither the F1 menu nor the launcher shows the row.
pub fn offered() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_core::switch::opt_in("XIAOHU_FRAME_WARP_TRY"))
}

/// Reads and logs `XIAOHU_FRAME_WARP` (alias `VICTORY_FRAME_WARP`) once at
/// startup. Safe to call multiple times; subsequent calls return the cached
/// startup switch value without re-logging.
pub fn init() -> bool {
    *ENV_ON.get_or_init(|| {
        let on = parse_env_switch(
            std::env::var_os("XIAOHU_FRAME_WARP").as_deref(),
            std::env::var_os("VICTORY_FRAME_WARP").as_deref(),
        );
        if on && !offered() {
            tracing::info!("frame warp: asked for, but taken out until it is repaired (XIAOHU_FRAME_WARP_TRY)");
        }
        let on = on && offered();
        if on {
            ASKED.store(true, Release);
        }
        tracing::info!(
            on,
            "frame warp: NVIDIA Reflex Frame Warp (XIAOHU_FRAME_WARP / VICTORY_FRAME_WARP; default off)"
        );
        on
    })
}

/// Whether Frame Warp was enabled at startup by environment switch or earlier
/// settings load (used by `mousehook::install` to enable observe-only pad hook).
pub fn env_requested() -> bool {
    init() || ASKED.load(Acquire)
}

/// Turns Frame Warp on or off live (from F1 settings or startup).
pub fn ask(on: bool) {
    let _ = init();
    let on = on && offered();
    let prev = ASKED.swap(on, Release);
    if !on {
        RUNNING.store(false, Release);
        if prev {
            clear_stamps();
            let mut s = STATUS.lock().unwrap_or_else(|e| e.into_inner());
            s.clear();
        }
    }
}

/// Whether Frame Warp is currently requested.
pub fn asked() -> bool {
    ASKED.load(Acquire)
}

/// Whether Frame Warp ran on the last shown frame.
pub fn running() -> bool {
    asked() && RUNNING.load(Acquire)
}

/// Whether Streamline frame generation currently owns the swap chain.
fn streamline_fg_active() -> bool {
    crate::slfg::live() && crate::dlssfg::asked_count() != 0
}

/// Whether `dlssfg::dispatched` needs to copy depth and capture the camera for
/// Frame Warp even when frame generation is off.
pub(crate) fn needs_inputs() -> bool {
    asked() && crate::device::is_discrete_nvidia() && ngx().is_some() && !streamline_fg_active()
}

/// Next monotonic serial for `dlssfg::submitted` warp inputs.
pub(crate) fn next_serial() -> u64 {
    INPUT_SERIAL.fetch_add(1, Relaxed) + 1
}

/// Registers the HLE look callbacks from `xiaohu_hle::mousehook`.
pub fn set_look_source(
    read_now: fn() -> Option<LookSample>,
    read_stamp: fn() -> FrameStamp,
) {
    let _ = LOOK.set(LookCallbacks {
        read_now,
        read_stamp,
    });
}

// ---------------------------------------------------------------------------
// Frame look-stamp pipeline (Update -> Render -> Submit -> Present)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct StampPipeline {
    built: Option<FrameStamp>,
    posted: VecDeque<Option<FrameStamp>>,
    submitting: Option<FrameStamp>,
    presenting: Option<FrameStamp>,
}

static STAMPS: Mutex<StampPipeline> = Mutex::new(StampPipeline {
    built: None,
    posted: VecDeque::new(),
    submitting: None,
    presenting: None,
});

fn clear_stamps() {
    let mut q = STAMPS.lock().unwrap_or_else(|e| e.into_inner());
    q.built = None;
    q.posted.clear();
    q.submitting = None;
    q.presenting = None;
    drop(q);
    *ORBIT.lock().unwrap_or_else(|e| e.into_inner()) = OrbitTracker::NEW;
}

/// Called from `crate::reflex::frame_built` when the update thread finishes a
/// tick and flips frame heaps. Snapshots the cumulative look turn that tick's
/// `look_pull` consumed, and the player's place.
pub(crate) fn on_frame_built() {
    if !asked() {
        return;
    }
    let Some(cb) = LOOK.get() else { return };
    let stamp = (cb.read_stamp)();
    let mut q = STAMPS.lock().unwrap_or_else(|e| e.into_inner());
    q.built = Some(stamp);
}

/// Called from `crate::reflex::frame_posted` when the render thread posts a
/// frame token (`token == 0` for a new frame).
pub(crate) fn on_frame_posted(token: u64) {
    if !asked() {
        return;
    }
    let mut q = STAMPS.lock().unwrap_or_else(|e| e.into_inner());
    let built = q.built.take();
    if token != 0 {
        return;
    }
    q.posted.push_back(built);
    while q.posted.len() > MAX_QUEUED_STAMPS {
        q.posted.pop_front();
    }
}

/// Called from `crate::reflex::submit_begin` when the submit thread starts a
/// frame at the origin event.
pub(crate) fn on_submit_begin() {
    if !asked() {
        return;
    }
    let mut q = STAMPS.lock().unwrap_or_else(|e| e.into_inner());
    q.submitting = q.posted.pop_front().flatten();
}

/// Called from `crate::reflex::present_begin` right before `host::present`.
pub(crate) fn on_present_begin() {
    if !asked() {
        return;
    }
    let mut q = STAMPS.lock().unwrap_or_else(|e| e.into_inner());
    q.presenting = q.submitting.take();
}

/// The stamp of the frame being presented (if captured for this present).
pub(crate) fn current_present_stamp() -> Option<FrameStamp> {
    if !asked() {
        return None;
    }
    STAMPS.lock().unwrap_or_else(|e| e.into_inner()).presenting
}

// ---------------------------------------------------------------------------
// Pure capability, version, and enable/refuse policy
// ---------------------------------------------------------------------------

/// Checks a PE file version tuple against [`RUNTIME_MAJOR_VERSION`].
pub(crate) fn check_runtime_version(version: Option<[u16; 4]>) -> RuntimeCheck {
    match version {
        Some(v) if v[0] == RUNTIME_MAJOR_VERSION => RuntimeCheck::Accepted(v),
        Some(v) => RuntimeCheck::WrongVersion(v),
        None => RuntimeCheck::NoVersion,
    }
}

/// Pure static/adapter/runtime availability decision.
pub(crate) fn decide_availability(
    is_asked: bool,
    is_nvidia: bool,
    ngx_ready: bool,
    streamline_fg: bool,
    runtime: RuntimeCheck,
) -> EnableDecision {
    if !is_asked {
        return EnableDecision::Disabled;
    }
    if !is_nvidia {
        return EnableDecision::NotNvidia;
    }
    if !ngx_ready {
        return EnableDecision::NgxNotReady;
    }
    if streamline_fg {
        return EnableDecision::StreamlineFgActive;
    }
    match runtime {
        RuntimeCheck::Accepted(_) => EnableDecision::Run,
        RuntimeCheck::Missing => EnableDecision::RuntimeMissing,
        RuntimeCheck::WrongVersion(v) => EnableDecision::RuntimeVersionMismatch(v),
        RuntimeCheck::NoVersion => EnableDecision::RuntimeVersionUnknown,
    }
}

/// Pure per-frame decision given availability and live frame/input state.
pub(crate) fn decide_frame(
    availability: EnableDecision,
    focused: bool,
    has_inputs: bool,
    is_duplicate: bool,
    is_reset: bool,
    look_turn: Option<[f32; 2]>,
) -> EnableDecision {
    if availability != EnableDecision::Run {
        return availability;
    }
    if !focused {
        return EnableDecision::Unfocused;
    }
    if !has_inputs {
        return EnableDecision::NoFrameInputs;
    }
    if is_duplicate {
        return EnableDecision::DuplicateFrame;
    }
    if is_reset {
        return EnableDecision::CameraReset;
    }
    let Some(turn) = look_turn else {
        return EnableDecision::NoLookInput;
    };
    if is_stationary_turn(turn) {
        return EnableDecision::Stationary;
    }
    EnableDecision::Run
}

/// Maps a presented surface format to a UAV-compatible non-SRGB format of the
/// same DXGI family (matching `crate::host::swap_format`).
pub(crate) fn uav_output_format(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    Some(match format.0 {
        27..=32 => DXGI_FORMAT_R8G8B8A8_UNORM,
        87 | 90 | 91 => DXGI_FORMAT_B8G8R8A8_UNORM,
        23..=25 => DXGI_FORMAT_R10G10B10A2_UNORM,
        9..=14 => DXGI_FORMAT_R16G16B16A16_FLOAT,
        _ => return None,
    })
}

/// Formats a refusal message for a [`RuntimeCheck`] failure.
fn runtime_check_message(check: RuntimeCheck, folder: &Path) -> Result<[u16; 4], String> {
    match check {
        RuntimeCheck::Accepted(v) => Ok(v),
        RuntimeCheck::Missing => Err(format!(
            "{RUNTIME_DLL} not found in {} (place your NVIDIA-signed v{RUNTIME_MAJOR_VERSION} copy in the DLSS model folder)",
            folder.display()
        )),
        RuntimeCheck::WrongVersion(v) => Err(format!(
            "{RUNTIME_DLL} is version {}.{}.{}.{}; version {RUNTIME_MAJOR_VERSION}.x is required",
            v[0], v[1], v[2], v[3]
        )),
        RuntimeCheck::NoVersion => Err(format!("{RUNTIME_DLL} has no version resource")),
    }
}

/// Candidate folders beside the running executable where a user may drop
/// `nvngx_latewarp.dll`.
fn beside_exe_candidates() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(exe_dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
    {
        dirs.push(exe_dir.join("dlss"));
        dirs.push(exe_dir.join("streamline"));
    }
    dirs
}

/// Probes `nvngx_latewarp.dll` once (only when Frame Warp is asked for).
fn probe_runtime() -> Result<[u16; 4], String> {
    RUNTIME_PROBE
        .get_or_init(|| {
            let Some(folder) = model_folder().map(PathBuf::from) else {
                return Err(format!("no DLSS model folder configured for {RUNTIME_DLL}"));
            };
            let target = folder.join(RUNTIME_DLL);
            if !target.is_file() {
                let beside = beside_exe_candidates()
                    .into_iter()
                    .map(|d| d.join(RUNTIME_DLL))
                    .find(|f| f.is_file());
                match beside {
                    Some(from) => match std::fs::copy(&from, &target) {
                        Ok(_) => tracing::info!(
                            from = %from.display(),
                            to = %target.display(),
                            "frame warp: copied {RUNTIME_DLL} into DLSS model folder"
                        ),
                        Err(e) => {
                            return Err(format!(
                                "{RUNTIME_DLL} could not be copied into {}: {e}",
                                folder.display()
                            ));
                        }
                    },
                    None => return runtime_check_message(RuntimeCheck::Missing, &folder),
                }
            }
            let bytes = match std::fs::read(&target) {
                Ok(b) => b,
                Err(e) => return Err(format!("{RUNTIME_DLL} could not be read: {e}")),
            };
            let check = check_runtime_version(crate::dlssfg::file_version(&bytes));
            let res = runtime_check_message(check, &folder);
            if let Ok(v) = res {
                tracing::info!(
                    version = format_args!("{}.{}.{}.{}", v[0], v[1], v[2], v[3]),
                    path = %target.display(),
                    "frame warp: {RUNTIME_DLL} accepted"
                );
            }
            res
        })
        .clone()
}

/// Logs `text` once whenever the status changes and stores it for the F1 menu.
fn set_status(text: String) {
    let mut status = STATUS.lock().unwrap_or_else(|e| e.into_inner());
    if *status != text {
        tracing::info!("frame warp: {text}");
        *status = text;
    }
}

/// Status string shown in the F1 settings menu; empty when off.
pub fn status() -> String {
    if !asked() {
        return String::new();
    }
    if !crate::device::is_discrete_nvidia() || ngx().is_none() {
        return xiaohu_core::i18n::text("status.frame_warp_no_card").to_owned();
    }
    if streamline_fg_active() {
        return xiaohu_core::i18n::text("status.frame_warp_streamline_fg").to_owned();
    }
    let s = STATUS.lock().unwrap_or_else(|e| e.into_inner());
    if s.is_empty() {
        xiaohu_core::i18n::text("status.frame_warp_waiting").to_owned()
    } else {
        xiaohu_core::i18n::format("status.frame_warp_said", &[&*s])
    }
}

fn presentation_focused() -> bool {
    let hwnd = crate::host::presentation_hwnd() as usize;
    hwnd == 0 || crate::dxgi::focus::is_window_focused(hwnd)
}

// ---------------------------------------------------------------------------
// Pure camera & turn math (verified against Streamline / NGX row-major ABI)
// ---------------------------------------------------------------------------

/// Clamps `[heading, pitch]` radians to `[-MAX_TURN_RAD, +MAX_TURN_RAD]`;
/// returns `None` if either component is non-finite.
pub(crate) fn clamp_turn(turn: [f32; 2]) -> Option<[f32; 2]> {
    turn.iter()
        .all(|v| v.is_finite())
        .then(|| turn.map(|v| v.clamp(-MAX_TURN_RAD, MAX_TURN_RAD)))
}

/// Returns `true` when the turn is effectively zero and the warp pass can be
/// skipped with zero GPU cost.
pub(crate) fn is_stationary_turn(turn: [f32; 2]) -> bool {
    turn[0].abs() < MIN_TURN_RAD && turn[1].abs() < MIN_TURN_RAD
}

/// Resolves the effective `[heading, pitch]` warp turn from a live [`LookSample`]
/// and the frame's stamped cumulative mouse angle (if any).
///
/// Using `live.mouse_cumulative - stamp` keeps the warp monotonic across
/// update ticks instead of snapping back to zero whenever `look_pull` drains
/// `CAM_DX` / `CAM_DY`.
pub(crate) fn resolve_effective_turn(
    live: LookSample,
    frame_stamped_cum: Option<[f64; 2]>,
) -> Option<[f32; 2]> {
    if !live.mouse_active && !live.pad_active {
        return None;
    }
    let mouse = if live.mouse_active {
        match frame_stamped_cum {
            Some(stamp)
                if stamp.iter().all(|v| v.is_finite())
                    && live.mouse_cumulative.iter().all(|v| v.is_finite()) =>
            {
                let dh = live.mouse_cumulative[0] - stamp[0];
                let dp = live.mouse_cumulative[1] - stamp[1];
                if dh.abs() <= MAX_CUMULATIVE_DELTA_RAD && dp.abs() <= MAX_CUMULATIVE_DELTA_RAD {
                    [dh as f32, dp as f32]
                } else {
                    live.mouse_pending
                }
            }
            _ => live.mouse_pending,
        }
    } else {
        [0.0, 0.0]
    };
    let pad = if live.pad_active {
        live.pad_turn
    } else {
        [0.0, 0.0]
    };
    clamp_turn([mouse[0] + pad[0], mouse[1] + pad[1]])
}

/// Rigid inverse of an orthonormal camera-to-world matrix (`v_world = v_cam * to_world`,
/// row-major, translation in row 3) -> world-to-view matrix (`v_cam = v_world * from_world`).
pub(crate) fn world_to_view(to_world: &[[f64; 4]; 4]) -> [[f64; 4]; 4] {
    let axis = |i: usize| [to_world[i][0], to_world[i][1], to_world[i][2]];
    let (right, up, back, pos) = (axis(0), axis(1), axis(2), axis(3));
    let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    [
        [right[0], up[0], back[0], 0.0],
        [right[1], up[1], back[1], 0.0],
        [right[2], up[2], back[2], 0.0],
        [-dot(pos, right), -dot(pos, up), -dot(pos, back), 1.0],
    ]
}

/// Rotates 3D vector `v` by `angle` radians about unit axis `k` (right-hand rule,
/// counter-clockwise when looking down `k` toward the origin).
pub(crate) fn rotate_vec_about_axis(v: [f64; 3], k: [f64; 3], angle: f64) -> [f64; 3] {
    let (s, c) = angle.sin_cos();
    let cross = [
        k[1] * v[2] - k[2] * v[1],
        k[2] * v[0] - k[0] * v[2],
        k[0] * v[1] - k[1] * v[0],
    ];
    let along = k[0] * v[0] + k[1] * v[1] + k[2] * v[2];
    [
        v[0] * c + cross[0] * s + k[0] * along * (1.0 - c),
        v[1] * c + cross[1] * s + k[1] * along * (1.0 - c),
        v[2] * c + cross[2] * s + k[2] * along * (1.0 - c),
    ]
}

/// Applies `heading` (about world `+Z`) followed by `pitch` (about rotated
/// camera `right`) to a Z-up right-handed `to_world` matrix, preserving
/// right-handed orthonormality. The camera goes round the point it stands
/// `arm` from (along its own right, up and back axes); with an arm of zero its
/// position stays.
pub(crate) fn rotate_camera_to_world(
    to_world: &[[f64; 4]; 4],
    heading: f32,
    pitch: f32,
    arm: [f64; 3],
) -> [[f64; 4]; 4] {
    const WORLD_UP: [f64; 3] = [0.0, 0.0, 1.0];
    let axis = |i: usize| [to_world[i][0], to_world[i][1], to_world[i][2]];
    let (h, p) = (f64::from(heading), f64::from(pitch));
    let right = rotate_vec_about_axis(axis(0), WORLD_UP, h);
    let up = rotate_vec_about_axis(rotate_vec_about_axis(axis(1), WORLD_UP, h), right, p);
    let back = rotate_vec_about_axis(rotate_vec_about_axis(axis(2), WORLD_UP, h), right, p);
    let at = |i: usize| {
        to_world[3][i]
            + (right[i] - to_world[0][i]) * arm[0]
            + (up[i] - to_world[1][i]) * arm[1]
            + (back[i] - to_world[2][i]) * arm[2]
    };
    [
        [right[0], right[1], right[2], 0.0],
        [up[0], up[1], up[2], 0.0],
        [back[0], back[1], back[2], 0.0],
        [at(0), at(1), at(2), to_world[3][3]],
    ]
}

/// `[heading, pitch]` of a camera, in the senses [`rotate_camera_to_world`]
/// turns it.
fn looking(to_world: &[[f64; 4]; 4]) -> [f64; 2] {
    let back = to_world[2];
    [back[0].atan2(-back[1]), (-back[2]).clamp(-1.0, 1.0).asin()]
}

/// The turn from one camera to another, the short way round.
fn turned_between(from: &[[f64; 4]; 4], to: &[[f64; 4]; 4]) -> [f64; 2] {
    use std::f64::consts::{PI, TAU};
    let (a, b) = (looking(from), looking(to));
    [(b[0] - a[0] + PI).rem_euclid(TAU) - PI, b[1] - a[1]]
}

/// Where a camera stands from the player's place, along its own right, up and
/// back axes. The orbit is about the upright line through that place, at the
/// height where the camera looks past it (so nothing along up). `None` looking
/// steeply up or down, where that height says nothing.
fn arm_from(to_world: &[[f64; 4]; 4], player: [f64; 3]) -> Option<[f64; 3]> {
    let (right, back, at) = (to_world[0], to_world[2], to_world[3]);
    let level = back[0].hypot(back[1]);
    let off = [at[0] - player[0], at[1] - player[1]];
    let arm = [
        right[0] * off[0] + right[1] * off[1],
        0.0,
        (back[0] * off[0] + back[1] * off[1]) / (level * level),
    ];
    (level > 0.35 && arm.iter().all(|v| v.is_finite())).then_some(arm)
}

/// How the pictures of one frame may be turned.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Aim {
    /// From the point the camera goes round to the camera ([`arm_from`]).
    pub arm: [f64; 3],
    /// Largest turn, radians.
    pub limit: f64,
    /// Mouse and stick turn from the frame before to this one.
    pub frame_turn: [f64; 2],
    /// The title's camera follows the pitch asked of it (not at its stop).
    pub pitch: bool,
}

impl Aim {
    /// The turn of one picture: `live`, the input since the frame's camera, and
    /// for a generated picture the part of the frame's own turn its camera is
    /// `behind` the frame's (0 for the title's picture). Without that part
    /// generated and real pictures aimed at places half a frame apart in turn.
    fn picture_turn(&self, live: [f32; 2], behind: f64) -> Option<[f32; 2]> {
        let mut turn = [0, 1].map(|i| f64::from(live[i]) + behind * self.frame_turn[i]);
        if !self.pitch {
            turn[1] = 0.0;
        }
        let size = turn[0].hypot(turn[1]);
        if !size.is_finite() {
            return None;
        }
        let part = if size > self.limit { self.limit / size } else { 1.0 };
        Some(turn.map(|v| (v * part) as f32))
    }
}

#[derive(Clone, Copy)]
struct Seen {
    to_world: [[f64; 4]; 4],
    stamp: FrameStamp,
    player: [f64; 3],
}

/// Watches the title's cameras, one call per frame, and says how the frame may
/// be turned:
/// - first person: on the spot;
/// - third person: about the player's place, once the last cameras went round
///   it as they turned. A camera that moves in or out (aiming, a wall) breaks
///   that for some frames, and nothing is warped until it holds again;
/// - not at all in a vehicle or a cinematic camera (no place in the stamp), at
///   a cut, or while the heading does not do what the input asks.
struct OrbitTracker {
    prev: Option<Seen>,
    /// The cameras go round the player's place.
    proven: bool,
    /// Metres the last cameras missed the orbit by, and went along it.
    miss: f64,
    path: f64,
    /// Turn asked for by the input and turn the cameras made, lately.
    asked: [f64; 2],
    made: [f64; 2],
    first_person: bool,
    /// Eases the warp in and out.
    strength: f64,
}

static ORBIT: Mutex<OrbitTracker> = Mutex::new(OrbitTracker::NEW);

impl OrbitTracker {
    const NEW: Self = Self {
        prev: None,
        proven: false,
        miss: 0.0,
        path: 0.0,
        asked: [0.0; 2],
        made: [0.0; 2],
        first_person: false,
        strength: 0.0,
    };

    fn frame(
        &mut self,
        to_world: &[[f64; 4]; 4],
        reset: bool,
        stamp: Option<FrameStamp>,
        third_person: bool,
    ) -> Option<Aim> {
        /// How much of the last frames' sums stays.
        const KEPT: f64 = 0.85;
        let now = stamp.filter(|_| !reset).and_then(|stamp| {
            stamp.player.map(|player| Seen { to_world: *to_world, stamp, player })
        });
        let prev = std::mem::replace(&mut self.prev, now);
        let arm = now.and_then(|now| arm_from(to_world, now.player));
        let step = now.zip(prev).and_then(|(now, prev)| {
            let turn = turned_between(&prev.to_world, to_world);
            let off = |s: &Seen| [0, 1].map(|i| s.to_world[3][i] - s.player[i]);
            let (was, is) = (off(&prev), off(&now));
            let cut = turn[0].abs() > 0.5 || (is[0] - was[0]).hypot(is[1] - was[1]) > 2.0;
            let asked = now.stamp.turn_since(&prev.stamp)?;
            (!cut && now.stamp.first_person == prev.stamp.first_person)
                .then_some((now.stamp, prev, turn, was, is, asked))
        });
        let (Some(arm), Some((stamp, prev, turn, was, is, asked))) = (arm, step) else {
            *self = Self { prev: now, ..Self::NEW };
            return None;
        };

        // Where an orbit would have put the camera, against where it is.
        let nearer = looking(to_world)[1].cos() / looking(&prev.to_world)[1].cos().max(0.01);
        let (sin, cos) = turn[0].sin_cos();
        let round = [(was[0] * cos - was[1] * sin) * nearer, (was[0] * sin + was[1] * cos) * nearer];
        self.miss = self.miss * KEPT + (is[0] - round[0]).hypot(is[1] - round[1]);
        self.path = self.path * KEPT + turn[0].abs() * was[0].hypot(was[1]);
        // A point wrong by a tenth of the arm puts the character about 4 pixels off
        // at ORBIT_TURN_RAD; hence the tight bounds.
        if self.path > 0.06 {
            if self.miss < 0.05 * self.path + 0.004 {
                self.proven = true;
            } else if self.miss > 0.06 * self.path + 0.02 {
                self.proven = false;
            }
        }
        // Whether the title's camera does what the input asks.
        let follows = [0, 1].map(|i| {
            self.asked[i] = self.asked[i] * KEPT + asked[i];
            self.made[i] = self.made[i] * KEPT + turn[i];
            let a = self.asked[i].abs();
            a < 0.003 || (self.made[i] - self.asked[i]).abs() <= 0.35 * a + 0.002
        });
        if self.first_person != stamp.first_person {
            self.first_person = stamp.first_person;
            self.strength = 0.0;
        }
        let reach = is[0].hypot(is[1]);
        let may = follows[0]
            && if stamp.first_person {
                reach < *ORBIT_REACH_M.end()
            } else {
                third_person && self.proven && ORBIT_REACH_M.contains(&reach)
            };
        self.strength = if may { (self.strength + 0.1).min(1.0) } else { (self.strength - 0.5).max(0.0) };
        (self.strength > 0.0).then(|| Aim {
            arm: if stamp.first_person { [0.0; 3] } else { arm },
            limit: self.strength
                * if stamp.first_person { f64::from(MAX_TURN_RAD) } else { ORBIT_TURN_RAD },
            frame_turn: asked,
            pitch: follows[1],
        })
    }
}

/// `XIAOHU_FRAME_WARP_THIRD_PERSON=1`: the third-person view is warped too.
fn third_person() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_core::switch::opt_in("XIAOHU_FRAME_WARP_THIRD_PERSON"))
}

/// `XIAOHU_FRAME_WARP_TRACE=1`: every frame's camera and every picture's turn
/// go to the log.
fn trace() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_core::switch::opt_in("XIAOHU_FRAME_WARP_TRACE"))
}

/// How the pictures of the frame being presented may be turned. Once a frame.
pub(crate) fn frame_aim(
    to_world: &[[f64; 4]; 4],
    reset: bool,
    stamp: Option<FrameStamp>,
) -> Option<Aim> {
    let mut orbit = ORBIT.lock().unwrap_or_else(|e| e.into_inner());
    let aim = orbit.frame(to_world, reset, stamp, third_person());
    if trace() {
        tracing::info!(
            looking = ?looking(to_world),
            at = ?to_world[3],
            ?stamp,
            proven = orbit.proven,
            path = orbit.path,
            miss = orbit.miss,
            asked = ?orbit.asked,
            made = ?orbit.made,
            ?aim,
            "frame warp trace: frame"
        );
    }
    drop(orbit);
    if aim.is_none() && !third_person() && stamp.is_some_and(|s| s.player.is_some() && !s.first_person) {
        set_status(
            "only the first-person view is warped (XIAOHU_FRAME_WARP_THIRD_PERSON=1: third person too)"
                .to_owned(),
        );
    }
    aim
}

fn vec3_dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn vec3_cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn vec3_norm(v: [f64; 3]) -> Option<[f64; 3]> {
    let len = vec3_dot(v, v).sqrt();
    (len > 1.0e-5 && len.is_finite()).then(|| [v[0] / len, v[1] / len, v[2] / len])
}

/// Blends two right-handed `to_world` camera matrices at `t` in `[0.0, 1.0]`
/// (for interpolated frame-generation frames) and re-orthonormalizes the basis
/// while preserving right-handedness (`right x up = back`). Falls back to
/// `current` if the camera jumped by more than 90 degrees or the blended axes
/// are degenerate (e.g. a 180-degree camera cut).
pub(crate) fn blend_camera_to_world(
    earlier: &[[f64; 4]; 4],
    current: &[[f64; 4]; 4],
    t: f64,
) -> [[f64; 4]; 4] {
    let a_back = [earlier[2][0], earlier[2][1], earlier[2][2]];
    let b_back = [current[2][0], current[2][1], current[2][2]];
    if vec3_dot(a_back, b_back) < 0.0 {
        return *current;
    }
    let t = t.clamp(0.0, 1.0);
    let s = 1.0 - t;
    let lerp = |row: usize| {
        [
            earlier[row][0] * s + current[row][0] * t,
            earlier[row][1] * s + current[row][1] * t,
            earlier[row][2] * s + current[row][2] * t,
        ]
    };
    let Some(back) = vec3_norm(lerp(2)) else {
        return *current;
    };
    let raw_up = lerp(1);
    let Some(right) = vec3_norm(vec3_cross(raw_up, back)) else {
        return *current;
    };
    let Some(up) = vec3_norm(vec3_cross(back, right)) else {
        return *current;
    };
    let pos = lerp(3);
    [
        [right[0], right[1], right[2], 0.0],
        [up[0], up[1], up[2], 0.0],
        [back[0], back[1], back[2], 0.0],
        [pos[0], pos[1], pos[2], 1.0],
    ]
}

/// Converts a double-precision 4x4 row-major matrix to Streamline / NGX
/// [`Float4x4`] (`[[f32; 4]; 4]`, four rows in row-major order, translation in row 3).
pub(crate) fn to_abi_matrix(m: &[[f64; 4]; 4]) -> Float4x4 {
    m.map(|row| row.map(|v| v as f32))
}

/// Builds a Streamline / NGX [`ReflexCameraData`] structure from the rendered
/// frame's `to_world` + `view_to_clip` matrices, the target `[heading, pitch]`
/// rotation in radians and the arm it goes round on.
pub(crate) fn build_reflex_camera_data(
    rendered_to_world: &[[f64; 4]; 4],
    view_to_clip: &[[f64; 4]; 4],
    heading: f32,
    pitch: f32,
    arm: [f64; 3],
) -> ReflexCameraData {
    let target_to_world = rotate_camera_to_world(rendered_to_world, heading, pitch, arm);
    let target_view = to_abi_matrix(&world_to_view(&target_to_world));
    let rendered_view = to_abi_matrix(&world_to_view(rendered_to_world));
    let clip = to_abi_matrix(view_to_clip);
    ReflexCameraData::new(target_view, clip, rendered_view, clip)
}

// ---------------------------------------------------------------------------
// NGX feature 15 pass management & GPU evaluation
// ---------------------------------------------------------------------------

struct WarpFeature {
    handle: usize,
    params: usize,
}

// SAFETY: NGX handles and parameter maps are accessed only under `crate::dlss::lock()`.
unsafe impl Send for WarpFeature {}
unsafe impl Sync for WarpFeature {}

impl Drop for WarpFeature {
    fn drop(&mut self) {
        let Some(ngx) = ngx() else { return };
        let _guard = lock();
        // SAFETY: handles created by `ngx.create` / `ngx.allocate`; released
        // only after retiring past GPU completion.
        unsafe {
            let _ = (ngx.release)(self.handle as *mut c_void);
            let _ = (ngx.destroy)(self.params as *mut Params);
        }
    }
}

type PassKey = ([u32; 2], i32);

struct WarpPass {
    feature: WarpFeature,
    output: ID3D12Resource,
    format: DXGI_FORMAT,
    key: PassKey,
}

struct Session {
    pass: Option<Arc<WarpPass>>,
    refused: Option<PassKey>,
    frames: u32,
    serial: u64,
}

impl Session {
    const fn new() -> Self {
        Self {
            pass: None,
            refused: None,
            frames: 0,
            serial: 0,
        }
    }
}

static PRESENT_SESSION: Mutex<Session> = Mutex::new(Session::new());
static FG_SESSION: Mutex<Session> = Mutex::new(Session::new());

fn create_ngx_feature(
    ngx: &Ngx,
    list: &ID3D12GraphicsCommandList,
    size: [u32; 2],
) -> Result<WarpFeature, String> {
    let _guard = lock();
    let mut params = std::ptr::null_mut();
    // SAFETY: NGX allocates a parameter map into our out pointer.
    let res = unsafe { (ngx.allocate)(&mut params) };
    if !succeeded(res) || params.is_null() {
        return Err(format!(
            "NGX parameter map allocation failed ({})",
            result_text(res)
        ));
    }
    let map = Map {
        params,
        layout: ngx.layout,
    };
    map.set_u32(c"Latewarp.Output.Width", size[0]);
    map.set_u32(c"Latewarp.Output.Height", size[1]);
    let mut handle = std::ptr::null_mut();
    // SAFETY: live NGX core, open D3D12 command list, owned parameter map.
    let res = unsafe { (ngx.create)(list.as_raw(), NGX_FEATURE_LATEWARP, params, &mut handle) };
    if !succeeded(res) || handle.is_null() {
        // SAFETY: creation failed, so no feature owns `params`.
        unsafe {
            let _ = (ngx.destroy)(params);
        }
        return Err(format!(
            "NGX Latewarp feature {NGX_FEATURE_LATEWARP} refused ({})",
            result_text(res)
        ));
    }
    Ok(WarpFeature {
        handle: handle as usize,
        params: params as usize,
    })
}

fn create_pass(
    ngx: &Ngx,
    list: &ID3D12GraphicsCommandList,
    size: [u32; 2],
    surface_format: DXGI_FORMAT,
) -> Result<WarpPass, String> {
    let Some(out_format) = uav_output_format(surface_format) else {
        return Err(format!(
            "surface format {} is not UAV-compatible for Frame Warp",
            surface_format.0
        ));
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(size[0]),
        Height: size[1],
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: out_format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let output =
        crate::dlssfg::texture(&desc, D3D12_RESOURCE_STATE_UNORDERED_ACCESS).ok_or_else(|| {
            format!(
                "could not allocate {}x{} UAV output surface",
                size[0], size[1]
            )
        })?;
    let feature = create_ngx_feature(ngx, list, size)?;
    Ok(WarpPass {
        feature,
        output,
        format: out_format,
        key: (size, surface_format.0),
    })
}

#[allow(clippy::too_many_arguments)]
fn evaluate_ngx(
    ngx: &Ngx,
    list: &ID3D12GraphicsCommandList,
    pass: &WarpPass,
    color: &ID3D12Resource,
    depth: &ID3D12Resource,
    size: [u32; 2],
    camera: &DrawnCamera,
    turn: [f32; 2],
    arm: [f64; 3],
    is_rendered_frame: bool,
    frame_id: u32,
) -> u32 {
    let cam = build_reflex_camera_data(&camera.to_world, &camera.to_clip, turn[0], turn[1], arm);
    let map = Map {
        params: pass.feature.params as *mut Params,
        layout: ngx.layout,
    };
    let _guard = lock();
    let set_subrect = |prefix: &str, [w, h]: [u32; 2]| {
        for (suffix, value) in [
            (".Subrect.Base.X", 0u32),
            (".Subrect.Base.Y", 0u32),
            (".Subrect.Width", w),
            (".Subrect.Height", h),
        ] {
            if let Ok(key) = CString::new(format!("{prefix}{suffix}")) {
                map.set_u32(&key, value);
            }
        }
    };
    map.set_resource(c"Latewarp.HudlessColor", color.as_raw());
    map.set_resource(c"Depth", depth.as_raw());
    map.set_resource(c"Output", pass.output.as_raw());
    map.set_resource(c"MotionVectors", std::ptr::null_mut());
    map.set_resource(c"Latewarp.Backbuffer", std::ptr::null_mut());
    map.set_resource(c"Latewarp.UIColorAlpha", std::ptr::null_mut());
    map.set_resource(c"Latewarp.NoWarpMask", std::ptr::null_mut());
    map.set_pointer(c"Latewarp.MatrixBuffer", std::ptr::null());
    set_subrect("Latewarp.HudlessColor", size);
    set_subrect("Latewarp.Depth", camera.render);
    set_subrect("Latewarp.Output", size);
    set_subrect("Latewarp.Backbuffer", size);
    set_subrect("Latewarp.UIColorAlpha", size);
    set_subrect("Latewarp.NoWarpMask", [0, 0]);
    map.set_pointer(
        c"Latewarp.WorldToViewMatrix",
        cam.world_to_view.as_ptr().cast(),
    );
    map.set_pointer(
        c"Latewarp.ViewToClipMatrix",
        cam.view_to_clip.as_ptr().cast(),
    );
    map.set_pointer(
        c"Latewarp.PrevRenderedWorldToViewMatrix",
        cam.prev_rendered_world_to_view.as_ptr().cast(),
    );
    map.set_pointer(
        c"Latewarp.PrevRenderedViewToClipMatrix",
        cam.prev_rendered_view_to_clip.as_ptr().cast(),
    );
    map.set_u32(c"Latewarp.DepthInverted", u32::from(camera.depth_inverted));
    map.set_u32(c"Latewarp.EvalFlags", 0);
    map.set_u32(c"Latewarp.UsePremultiplyUIAlpha", 0);
    map.set_u32(c"Latewarp.IsRenderedFrame", u32::from(is_rendered_frame));
    map.set_u32(c"Latewarp.FrameID", frame_id);
    // SAFETY: color and depth are in shader-read state, output is in UAV state,
    // matrices stay alive on the stack through the evaluation call, and caller
    // retires `pass` and input copies past command-list completion.
    unsafe {
        (ngx.evaluate)(
            list.as_raw(),
            pass.feature.handle as *const c_void,
            map.params,
            std::ptr::null(),
        )
    }
}

/// Retires active passes and resets cached state before swap-chain resize.
pub(crate) fn before_resize() {
    clear_stamps();
    RUNNING.store(false, Release);
    for slot in [&PRESENT_SESSION, &FG_SESSION] {
        let mut s = slot.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pass) = s.pass.take() {
            crate::host::retire(pass);
        }
        s.refused = None;
        s.serial = 0;
    }
}

/// Checks common availability and returns `Some(ngx)` if Frame Warp may run.
fn check_ready_ngx() -> Option<&'static Ngx> {
    let is_asked = asked();
    let is_nvidia = crate::device::is_discrete_nvidia();
    let ngx_ref = ngx();
    let sl_fg = streamline_fg_active();
    let probe = if is_asked && is_nvidia && ngx_ref.is_some() && !sl_fg {
        Some(probe_runtime())
    } else {
        None
    };
    let runtime_check = match &probe {
        Some(Ok(v)) => RuntimeCheck::Accepted(*v),
        _ => RuntimeCheck::Missing,
    };
    match decide_availability(is_asked, is_nvidia, ngx_ref.is_some(), sl_fg, runtime_check) {
        EnableDecision::Run => ngx_ref,
        EnableDecision::Disabled => None,
        EnableDecision::NotNvidia | EnableDecision::NgxNotReady => {
            RUNNING.store(false, Release);
            set_status(xiaohu_core::i18n::text("status.frame_warp_no_card").to_owned());
            None
        }
        EnableDecision::StreamlineFgActive => {
            RUNNING.store(false, Release);
            set_status(xiaohu_core::i18n::text("status.frame_warp_streamline_fg").to_owned());
            None
        }
        EnableDecision::RuntimeMissing
        | EnableDecision::RuntimeVersionMismatch(_)
        | EnableDecision::RuntimeVersionUnknown => {
            RUNNING.store(false, Release);
            if let Some(Err(why)) = probe {
                set_status(why);
            }
            None
        }
        _ => None,
    }
}

/// Opt-in guard to skip Reflex 2 Frame Warp when the title did not present a
/// separate UI plane (`XIAOHU_FRAME_WARP_REQUIRE_UI_PLANE`, alias
/// `VICTORY_FRAME_WARP_REQUIRE_UI_PLANE`, default OFF).
static REQUIRE_UI_PLANE: OnceLock<bool> = OnceLock::new();
static MISSING_UI_SKIPS: AtomicU64 = AtomicU64::new(0);
static MISSING_UI_SKIP_LOGGED: AtomicBool = AtomicBool::new(false);

fn require_ui_plane_enabled() -> bool {
    *REQUIRE_UI_PLANE.get_or_init(|| {
        let on = xiaohu_core::switch::on_either(
            "XIAOHU_FRAME_WARP_REQUIRE_UI_PLANE",
            "VICTORY_FRAME_WARP_REQUIRE_UI_PLANE",
        );
        if on {
            tracing::info!(
                "frame warp: requiring separate UI plane enabled (XIAOHU_FRAME_WARP_REQUIRE_UI_PLANE=1)"
            );
        }
        on
    })
}

fn should_skip_missing_ui_plane(require_ui_plane: bool, has_ui_plane: bool) -> bool {
    require_ui_plane && !has_ui_plane
}

/// Returns `true` when `XIAOHU_FRAME_WARP_REQUIRE_UI_PLANE` is enabled and the
/// present has no separate UI plane (so menus/HUDs composited into the scene
/// plane are not warped).
pub(crate) fn skip_missing_ui_plane(has_ui_plane: bool) -> bool {
    let skip = should_skip_missing_ui_plane(require_ui_plane_enabled(), has_ui_plane);
    if skip {
        let skips = MISSING_UI_SKIPS.fetch_add(1, Relaxed) + 1;
        if !MISSING_UI_SKIP_LOGGED.swap(true, Relaxed) {
            tracing::info!(
                skips,
                "frame warp: skipped present without a separate UI plane"
            );
        }
    }
    skip
}

/// Non-FG present entry point (`crate::host::present`).
///
/// Evaluates Frame Warp reading `shown.texture` (read-only via enhanced barrier
/// bracket) into our dedicated UAV output texture, then transitions the warped
/// output into `COPY_SOURCE` (when `whole`) or `PIXEL_SHADER_RESOURCE` (when
/// `!whole`). Returns `None` without touching `shown` whenever Frame Warp is
/// off, stationary, suppressed (menu/map/Alt-Tab), or refused.
pub(crate) fn record_present(
    list: &ID3D12GraphicsCommandList,
    shown: &crate::resource::HostTexture,
    size: [u32; 2],
    whole: bool,
    plain: bool,
    inputs: Option<PresentInputs>,
) -> Option<WarpedPresent> {
    if !asked() {
        let mut s = PRESENT_SESSION.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pass) = s.pass.take() {
            crate::host::retire(pass);
        }
        return None;
    }
    if plain {
        RUNNING.store(false, Release);
        return None;
    }
    let ngx = check_ready_ngx()?;
    let focused = presentation_focused();
    let is_reset = inputs.as_ref().is_some_and(|i| i.camera.reset);
    let stamp = if focused {
        current_present_stamp()
    } else {
        None
    };
    let aim = match &inputs {
        Some(i) if focused => frame_aim(&i.camera.to_world, is_reset, stamp),
        _ => None,
    };
    let turn = match aim {
        Some(aim) => LOOK
            .get()
            .and_then(|cb| (cb.read_now)())
            .and_then(|live| resolve_effective_turn(live, stamp.and_then(|s| s.mouse)))
            .and_then(|live| aim.picture_turn(live, 0.0)),
        // No turn is right for this camera ([`OrbitTracker`]).
        None if focused && inputs.is_some() && !is_reset => {
            RUNNING.store(false, Release);
            return None;
        }
        None => None,
    };
    match decide_frame(
        EnableDecision::Run,
        focused,
        inputs.is_some(),
        false,
        is_reset,
        turn,
    ) {
        EnableDecision::Run => {}
        EnableDecision::Unfocused => {
            clear_stamps();
            RUNNING.store(false, Release);
            return None;
        }
        EnableDecision::NoFrameInputs => {
            RUNNING.store(false, Release);
            set_status(xiaohu_core::i18n::text("status.frame_warp_no_frame").to_owned());
            return None;
        }
        EnableDecision::CameraReset | EnableDecision::DuplicateFrame => {
            RUNNING.store(false, Release);
            return None;
        }
        EnableDecision::NoLookInput => {
            RUNNING.store(false, Release);
            set_status(xiaohu_core::i18n::text("status.frame_warp_no_look").to_owned());
            return None;
        }
        EnableDecision::Stationary => {
            RUNNING.store(true, Release);
            set_status(xiaohu_core::i18n::text("status.frame_warp_running").to_owned());
            return None;
        }
        _ => return None,
    }
    let inputs = inputs?;
    let (turn, aim) = (turn?, aim?);
    // SAFETY: live title texture.
    let desc = unsafe { shown.texture.GetDesc() };
    if desc.Width != u64::from(size[0]) || desc.Height != size[1] || desc.SampleDesc.Count != 1 {
        RUNNING.store(false, Release);
        return None;
    }
    let key: PassKey = (size, desc.Format.0);
    let mut session = PRESENT_SESSION.lock().unwrap_or_else(|e| e.into_inner());
    if session.refused == Some(key) || inputs.serial == session.serial {
        return None;
    }
    if session.pass.as_ref().is_none_or(|p| p.key != key) {
        if let Some(old) = session.pass.take() {
            crate::host::retire(old);
        }
        match create_pass(ngx, list, size, desc.Format) {
            Ok(pass) => {
                tracing::info!(
                    ?size,
                    format = desc.Format.0,
                    render = ?inputs.camera.render,
                    "frame warp: pass created for non-FG present"
                );
                session.pass = Some(Arc::new(pass));
                session.refused = None;
            }
            Err(reason) => {
                session.refused = Some(key);
                RUNNING.store(false, Release);
                set_status(reason);
                return None;
            }
        }
    }
    let pass = session.pass.clone()?;
    crate::host::retire(pass.clone());
    crate::host::retire(inputs.copies.clone());
    session.frames = session.frames.wrapping_add(1);
    let frame_id = session.frames;

    let (read, unread) = crate::barriers::bracket(shown, crate::barriers::ACCESS_SHADER_RESOURCE);
    crate::barriers::record_textures(list, &read);
    let eval = evaluate_ngx(
        ngx,
        list,
        &pass,
        &shown.texture,
        inputs.copies.depth(),
        size,
        &inputs.camera,
        turn,
        aim.arm,
        true,
        frame_id,
    );
    crate::barriers::record_textures(list, &unread);

    if !succeeded(eval) {
        session.refused = Some(key);
        if let Some(old) = session.pass.take() {
            crate::host::retire(old);
        }
        RUNNING.store(false, Release);
        set_status(format!("evaluation failed ({})", result_text(eval)));
        return None;
    }
    session.serial = inputs.serial;
    drop(session);

    let target_state = if whole {
        D3D12_RESOURCE_STATE_COPY_SOURCE
    } else {
        D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE
    };
    // SAFETY: `pass.output` rests in `UNORDERED_ACCESS`; transitioned to
    // `target_state` for copy/draw and returned to `UNORDERED_ACCESS` in
    // [`finish_present`].
    unsafe {
        list.ResourceBarrier(&[transition(
            &pass.output,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            target_state,
        )]);
    }
    RUNNING.store(true, Release);
    set_status(xiaohu_core::i18n::text("status.frame_warp_running").to_owned());
    Some(WarpedPresent {
        resource: pass.output.clone(),
        format: pass.format,
        state: target_state,
    })
}

/// Restores `warped.resource` back to `UNORDERED_ACCESS` after `host::present`
/// has copied or drawn from it.
pub(crate) fn finish_present(list: &ID3D12GraphicsCommandList, warped: &WarpedPresent) {
    // SAFETY: `warped.resource` was transitioned to `warped.state` by [`record_present`].
    unsafe {
        list.ResourceBarrier(&[transition(
            &warped.resource,
            warped.state,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )]);
    }
}

/// Where generated picture `idx` of `each` stands between the frame before (0)
/// and the frame itself (1).
fn generated_at(idx: usize, each: u32) -> f64 {
    f64::from((idx as u32).saturating_add(1)) / f64::from(each.saturating_add(1).max(2))
}

/// Frame-generation show entry point (`crate::dlssfg::Presenting::record_show_from`).
///
/// Warps `source` (resting in `picture_rest`) into a dedicated FG warp pass's
/// UAV output texture under legacy barriers, then transitions the warped output
/// into `COPY_SOURCE` (`whole`) or `PIXEL_SHADER_RESOURCE` (`!whole`) so both
/// copy and stretched/adjusted draw paths show the warped picture before
/// separate `over` UI planes and our overlay are composited.
#[allow(clippy::too_many_arguments)]
pub(crate) fn record_fg_show(
    list: &ID3D12GraphicsCommandList,
    source: &ID3D12Resource,
    source_size: [u32; 2],
    source_format: DXGI_FORMAT,
    picture_rest: D3D12_RESOURCE_STATES,
    whole: bool,
    batch: &FgWarpBatch,
    shown: FgShown,
) -> Option<WarpedFg> {
    if !asked() {
        let mut s = FG_SESSION.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pass) = s.pass.take() {
            crate::host::retire(pass);
        }
        return None;
    }
    let ngx = check_ready_ngx()?;
    if !presentation_focused() || batch.current.reset {
        RUNNING.store(false, Release);
        return None;
    }
    // No turn is right for this camera ([`OrbitTracker`]).
    let Some(aim) = batch.aim else {
        RUNNING.store(false, Release);
        return None;
    };
    let behind = match shown {
        FgShown::Kept => 0.0,
        FgShown::Generated(idx) => 1.0 - generated_at(idx, batch.each),
    };
    let Some(turn) = LOOK
        .get()
        .and_then(|cb| (cb.read_now)())
        .and_then(|live| resolve_effective_turn(live, batch.stamped_cum))
        .and_then(|live| aim.picture_turn(live, behind))
    else {
        RUNNING.store(false, Release);
        set_status(xiaohu_core::i18n::text("status.frame_warp_no_look").to_owned());
        return None;
    };
    if trace() {
        tracing::info!(serial = batch.serial, ?shown, ?turn, "frame warp trace: picture");
    }
    if is_stationary_turn(turn) {
        RUNNING.store(true, Release);
        set_status(xiaohu_core::i18n::text("status.frame_warp_running").to_owned());
        return None;
    }
    let (camera, is_rendered) = match shown {
        FgShown::Kept => (batch.current, true),
        FgShown::Generated(idx) => {
            let mut blended = batch.current;
            blended.to_world = blend_camera_to_world(
                &batch.earlier_to_world,
                &batch.current.to_world,
                generated_at(idx, batch.each),
            );
            (blended, false)
        }
    };
    let key: PassKey = (source_size, source_format.0);
    let mut session = FG_SESSION.lock().unwrap_or_else(|e| e.into_inner());
    if session.refused == Some(key) {
        return None;
    }
    if session.pass.as_ref().is_none_or(|p| p.key != key) {
        if let Some(old) = session.pass.take() {
            crate::host::retire(old);
        }
        match create_pass(ngx, list, source_size, source_format) {
            Ok(pass) => {
                tracing::info!(
                    size = ?source_size,
                    format = source_format.0,
                    render = ?camera.render,
                    "frame warp: pass created for frame-generation show"
                );
                session.pass = Some(Arc::new(pass));
                session.refused = None;
            }
            Err(reason) => {
                session.refused = Some(key);
                RUNNING.store(false, Release);
                set_status(reason);
                return None;
            }
        }
    }
    let pass = session.pass.clone()?;
    session.frames = session.frames.wrapping_add(1);
    let frame_id = session.frames;

    // SAFETY: `source` rests in `picture_rest`; transition to shader-read for
    // NGX Latewarp, then restore to `picture_rest`.
    unsafe {
        list.ResourceBarrier(&[transition(
            source,
            picture_rest,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        )]);
    }
    let eval = evaluate_ngx(
        ngx,
        list,
        &pass,
        source,
        batch.copies.depth(),
        source_size,
        &camera,
        turn,
        aim.arm,
        is_rendered,
        frame_id,
    );
    // SAFETY: restore `source` to `picture_rest`.
    unsafe {
        list.ResourceBarrier(&[transition(
            source,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            picture_rest,
        )]);
    }

    if !succeeded(eval) {
        session.refused = Some(key);
        if let Some(old) = session.pass.take() {
            crate::host::retire(old);
        }
        RUNNING.store(false, Release);
        set_status(format!("evaluation failed ({})", result_text(eval)));
        return None;
    }
    session.serial = batch.serial;
    drop(session);

    let target_state = if whole {
        D3D12_RESOURCE_STATE_COPY_SOURCE
    } else {
        D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE
    };
    // SAFETY: `pass.output` rests in `UNORDERED_ACCESS`; restored in [`finish_fg_show`].
    unsafe {
        list.ResourceBarrier(&[transition(
            &pass.output,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            target_state,
        )]);
    }
    RUNNING.store(true, Release);
    set_status(xiaohu_core::i18n::text("status.frame_warp_running").to_owned());
    Some(WarpedFg {
        resource: pass.output.clone(),
        format: pass.format,
        state: target_state,
        keep: Box::new((pass, batch.copies.clone())),
    })
}

/// Restores `warped.resource` back to `UNORDERED_ACCESS` after
/// `dlssfg::Presenting::record_show_from` copies/draws from it.
pub(crate) fn finish_fg_show(list: &ID3D12GraphicsCommandList, warped: &WarpedFg) {
    // SAFETY: `warped.resource` was transitioned to `warped.state` by [`record_fg_show`].
    unsafe {
        list.ResourceBarrier(&[transition(
            &warped.resource,
            warped.state,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )]);
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_B8G8R8A8_UNORM_SRGB,
        DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, DXGI_FORMAT_R10G10B10A2_UNORM,
        DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_UNKNOWN,
    };

    use super::*;
    use crate::slfg::abi::REFLEX_CAMERA_DATA;

    fn mul4(a: &[[f64; 4]; 4], b: &[[f64; 4]; 4]) -> [[f64; 4]; 4] {
        let mut out = [[0.0; 4]; 4];
        for i in 0..4 {
            for j in 0..4 {
                out[i][j] = (0..4).map(|k| a[i][k] * b[k][j]).sum();
            }
        }
        out
    }

    fn transform_point_f32(m: &Float4x4, p: [f64; 3]) -> [f64; 4] {
        let v = [p[0], p[1], p[2], 1.0];
        [0, 1, 2, 3].map(|j| (0..4).map(|k| v[k] * f64::from(m[k][j])).sum())
    }

    fn det3(m: &[[f64; 4]; 4]) -> f64 {
        let r = [m[0][0], m[0][1], m[0][2]];
        let u = [m[1][0], m[1][1], m[1][2]];
        let b = [m[2][0], m[2][1], m[2][2]];
        vec3_dot(r, vec3_cross(u, b))
    }

    /// Standard Z-up right-handed camera at `pos`, looking along `+Y`:
    /// right = `+X`, up = `+Z`, back = `-Y` (so forward = `-back = +Y`).
    fn z_up_camera(pos: [f64; 3]) -> [[f64; 4]; 4] {
        [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, -1.0, 0.0, 0.0],
            [pos[0], pos[1], pos[2], 1.0],
        ]
    }

    /// Standard reversed-Z right-handed perspective projection matching `dlssfg::View`.
    fn reversed_z_projection(fov_rad: f64, aspect: f64, near: f64, far: f64) -> [[f64; 4]; 4] {
        let sy = 1.0 / (fov_rad * 0.5).tan();
        let sx = sy / aspect;
        let a = near / (far - near);
        let b = near * far / (far - near);
        [
            [sx, 0.0, 0.0, 0.0],
            [0.0, sy, 0.0, 0.0],
            [0.0, 0.0, a, -1.0],
            [0.0, 0.0, b, 0.0],
        ]
    }

    #[test]
    fn env_switch_defaults_off_and_xiaohu_wins_over_victory() {
        assert!(!parse_env_switch(None, None));
        assert!(!parse_env_switch(Some(OsStr::new("")), None));
        assert!(!parse_env_switch(Some(OsStr::new("0")), None));
        assert!(!parse_env_switch(Some(OsStr::new("off")), None));
        assert!(parse_env_switch(Some(OsStr::new("1")), None));
        assert!(parse_env_switch(Some(OsStr::new("on")), None));
        assert!(parse_env_switch(None, Some(OsStr::new("1"))));
        // XIAOHU_FRAME_WARP wins over VICTORY_FRAME_WARP in both directions.
        assert!(!parse_env_switch(
            Some(OsStr::new("0")),
            Some(OsStr::new("1"))
        ));
        assert!(parse_env_switch(
            Some(OsStr::new("1")),
            Some(OsStr::new("0"))
        ));
    }

    #[test]
    fn world_to_view_inverts_camera_to_world_with_row3_translation() {
        let cam = rotate_camera_to_world(&z_up_camera([12.5, -4.0, 3.25]), 0.35, -0.18, [0.4, 0.1, 2.0]);
        let view = world_to_view(&cam);
        let prod = mul4(&cam, &view);
        for i in 0..4 {
            for j in 0..4 {
                let want = if i == j { 1.0 } else { 0.0 };
                assert!(
                    (prod[i][j] - want).abs() < 1e-12,
                    "prod[{i}][{j}] = {} != {want}",
                    prod[i][j]
                );
            }
        }
        // Row-major row-vector ABI: translation sits in row 3, column 3 is [0,0,0,1].
        assert_eq!(
            [view[0][3], view[1][3], view[2][3], view[3][3]],
            [0.0, 0.0, 0.0, 1.0]
        );
        assert!(view[3][0].abs() + view[3][1].abs() + view[3][2].abs() > 1.0);
    }

    #[test]
    fn rotate_camera_preserves_right_handed_orthonormality_and_projection_sign() {
        let cam = z_up_camera([10.0, 20.0, 2.0]);
        let proj = reversed_z_projection(60.0_f64.to_radians(), 16.0 / 9.0, 0.2, 900.0);

        // Turn right (clockwise about +Z -> negative heading) and pitch up (+pitch).
        let turned = rotate_camera_to_world(&cam, -0.05, 0.04, [0.0; 3]);
        assert_eq!(turned[3], cam[3], "camera position stays fixed");
        assert!(
            (det3(&turned) - 1.0).abs() < 1e-12,
            "right-handed det must stay +1"
        );
        for i in 0..3 {
            let a = [turned[i][0], turned[i][1], turned[i][2]];
            assert!((vec3_dot(a, a) - 1.0).abs() < 1e-12, "axis {i} unit length");
            for j in (i + 1)..3 {
                let b = [turned[j][0], turned[j][1], turned[j][2]];
                assert!(vec3_dot(a, b).abs() < 1e-12, "axes {i} and {j} orthogonal");
            }
        }

        // A static world point 10m straight ahead along +Y projects to center (0, 0)
        // in the rendered camera; after turning right and pitching up, it must shift
        // left (x < 0) and down (y < 0) in clip space.
        let abi = build_reflex_camera_data(&cam, &proj, -0.05, 0.04, [0.0; 3]);
        assert_eq!(abi.base.kind, REFLEX_CAMERA_DATA);
        assert_eq!(abi.base.version, 1);
        assert_eq!(abi.view_to_clip, abi.prev_rendered_view_to_clip);

        let pt = [10.0, 30.0, 2.0];
        let v_old = transform_point_f32(&abi.prev_rendered_world_to_view, pt);
        let c_old = transform_point_f32(
            &abi.prev_rendered_view_to_clip,
            [v_old[0], v_old[1], v_old[2]],
        );
        assert!((c_old[0] / c_old[3]).abs() < 1e-5);
        assert!((c_old[1] / c_old[3]).abs() < 1e-5);
        assert!(c_old[3] > 0.0 && (c_old[2] / c_old[3]) > 0.0 && (c_old[2] / c_old[3]) < 1.0);

        let v_new = transform_point_f32(&abi.world_to_view, pt);
        let c_new = transform_point_f32(&abi.view_to_clip, [v_new[0], v_new[1], v_new[2]]);
        let ndc_x = c_new[0] / c_new[3];
        let ndc_y = c_new[1] / c_new[3];
        assert!(
            ndc_x < -0.02,
            "turning right shifts world point left: ndc_x={ndc_x}"
        );
        assert!(
            ndc_y < -0.02,
            "pitching up shifts world point down: ndc_y={ndc_y}"
        );
    }

    #[test]
    fn blend_camera_interpolates_fg_step_and_handles_degenerate_cut() {
        let a = z_up_camera([0.0, 0.0, 2.0]);
        let b = rotate_camera_to_world(&z_up_camera([4.0, 2.0, 2.0]), 0.2, 0.0, [0.0; 3]);
        let mid = blend_camera_to_world(&a, &b, 0.5);
        assert!((mid[3][0] - 2.0).abs() < 1e-12);
        assert!((mid[3][1] - 1.0).abs() < 1e-12);
        assert!((det3(&mid) - 1.0).abs() < 1e-12);

        // Exact 180-degree opposite camera (degenerate midpoint): falls back safely to `current`.
        let flipped = rotate_camera_to_world(&a, std::f32::consts::PI, 0.0, [0.0; 3]);
        let cut = blend_camera_to_world(&a, &flipped, 0.5);
        assert_eq!(cut, flipped);
    }

    /// The player's place as the title's `GET_ENTITY_COORDS` gave it, in a run
    /// from the same save as [`RECORDED`].
    const PLAYER: [f64; 3] = [-2394.76, -5665.10, 3.79];

    /// The title's own third-person cameras while the stick turned the view:
    /// right, up, back and position of frames 4200, 4205 .. 4225 of a run, five
    /// frames apart. 4200 to 4210 is 2.249 degrees: one 40 fps frame at 90
    /// degrees a second.
    #[rustfmt::skip]
    const RECORDED: [[[f64; 3]; 4]; 6] = [
        [[0.196493238, 0.980505228, -4.55160887e-09], [0.0241092294, -0.00483148452, 0.999697626],
         [0.980208755, -0.196433827, -0.0245885812], [-2392.551513671875, -5665.13525390625, 4.229219913482666]],
        [[0.215668216, 0.976466656, -6.47833287e-10], [0.0240099393, -0.00530297682, 0.999697626],
         [0.976171374, -0.215603009, -0.0245885886], [-2392.552734375, -5665.1787109375, 4.229041576385498]],
        [[0.234814584, 0.972040117, -7.08985848e-09], [0.023901036, -0.00577373756, 0.999697626],
         [0.971746206, -0.23474358, -0.0245885234], [-2392.5546875, -5665.2216796875, 4.228907585144043]],
        [[0.254019946, 0.967198968, -1.05794724e-08], [0.0237820596, -0.00624598283, 0.999697626],
         [0.966906488, -0.253943145, -0.0245885886], [-2392.5576171875, -5665.265625, 4.228832244873047]],
        [[0.272960782, 0.962025106, -9.09627762e-10], [0.0236547869, -0.00671170419, 0.999697626],
         [0.961734235, -0.272878259, -0.0245885309], [-2392.561279296875, -5665.30859375, 4.228832721710205]],
        [[0.291776478, 0.956486523, 1.0589301e-08], [0.0235185642, -0.00717435544, 0.999697626],
         [0.956197321, -0.291688263, -0.0245884974], [-2392.565673828125, -5665.3515625, 4.228832721710205]],
    ];

    fn recorded(i: usize) -> [[f64; 4]; 4] {
        let r = RECORDED[i];
        [0, 1, 2, 3].map(|row| [r[row][0], r[row][1], r[row][2], f64::from(u8::from(row == 3))])
    }

    /// Pixels at 1920x1080 with the recorded projection.
    fn on_screen(cam: &[[f64; 4]; 4], point: [f64; 3]) -> [f64; 2] {
        let off = [0, 1, 2].map(|i| point[i] - cam[3][i]);
        let v = [0, 1, 2].map(|r| vec3_dot(off, [cam[r][0], cam[r][1], cam[r][2]]));
        [960.0 + 960.0 * 1.21875 * v[0] / -v[2], 540.0 - 540.0 * 2.166667 * v[1] / -v[2]]
    }

    fn apart(a: [f64; 2], b: [f64; 2]) -> f64 {
        (a[0] - b[0]).hypot(a[1] - b[1])
    }

    fn stamped(heading: f64) -> Option<FrameStamp> {
        Some(FrameStamp { mouse: Some([heading, 0.0]), player: Some(PLAYER), ..Default::default() })
    }

    #[test]
    fn the_recorded_cameras_orbit_the_player() {
        for i in 0..RECORDED.len() {
            let arm = arm_from(&recorded(i), PLAYER).expect("level camera");
            assert!((arm[0] - 0.400).abs() < 0.005 && (arm[2] - 2.173).abs() < 0.005, "{i}: {arm:?}");
        }
    }

    /// One 40 fps frame at 90 degrees a second, warped, against the camera the
    /// title itself had after that turn.
    #[test]
    fn a_warped_third_person_picture_puts_the_character_where_the_title_does() {
        let (from, to) = (recorded(0), recorded(2));
        let turn = turned_between(&from, &to);
        assert!((turn[0].to_degrees() + 2.2487).abs() < 1e-3, "{turn:?}");
        let arm = arm_from(&from, PLAYER).expect("level camera");
        let spot = rotate_camera_to_world(&from, turn[0] as f32, turn[1] as f32, [0.0; 3]);
        let orbit = rotate_camera_to_world(&from, turn[0] as f32, turn[1] as f32, arm);
        for body in [[0.0, 0.0, 0.35], [0.0, 0.0, 0.75], [0.1, 0.25, 0.3], [-0.1, -0.25, 0.3]] {
            let point = [0, 1, 2].map(|i| PLAYER[i] + body[i]);
            let real = on_screen(&to, point);
            let (before, after) = (apart(on_screen(&spot, point), real), apart(on_screen(&orbit, point), real));
            assert!((47.0..49.0).contains(&before), "{body:?}: {before} px turned on the spot");
            assert!(after < 0.3, "{body:?}: {after} px");
        }
        for (distance, least_before) in [(8.0, 11.0), (20.0, 4.0), (60.0, 1.4)] {
            for side in [-0.4, 0.0, 0.4] {
                let point = [0, 1, 2].map(|i| to[3][i] + distance * (side * to[0][i] - to[2][i]));
                let real = on_screen(&to, point);
                assert!(apart(on_screen(&spot, point), real) > least_before);
                assert!(apart(on_screen(&orbit, point), real) < 0.1);
            }
        }
    }

    /// 40 fps, two pictures a frame, 90 degrees a second: the real and the
    /// generated pictures aim evenly, and the character stands still.
    #[test]
    fn generated_and_real_pictures_aim_at_one_steady_turn() {
        let rate = -90.0_f64.to_radians();
        let frame = rate * 0.025;
        let base = recorded(0);
        let arm = arm_from(&base, PLAYER).expect("level camera");
        let chest = [PLAYER[0], PLAYER[1], PLAYER[2] + 0.35];
        let limit = f64::from(MAX_TURN_RAD);
        let aim = Aim { arm, limit, frame_turn: [frame, 0.0], pitch: true };
        let camera = |turn: f64| rotate_camera_to_world(&base, turn as f32, 0.0, arm);
        // The generated picture is shown 10 ms after its frame's look, the
        // frame's own half a frame later.
        let shown = [(0.5, rate * 0.010), (0.0, rate * 0.0225)];
        let (mut after, mut before) = (Vec::new(), Vec::new());
        for k in 1..5 {
            let at = frame * f64::from(k);
            let (earlier, current) = (camera(at - frame), camera(at));
            for (behind, live) in shown {
                let source = blend_camera_to_world(&earlier, &current, 1.0 - behind);
                let [h, p] = aim.picture_turn([live as f32, 0.0], behind).expect("finite");
                let new = rotate_camera_to_world(&source, h, p, arm);
                after.push((looking(&new)[0], on_screen(&new, chest)[0]));
                // As it was: on the spot, counted from the frame's own camera.
                let old = rotate_camera_to_world(&source, live as f32, 0.0, [0.0; 3]);
                before.push((looking(&old)[0], on_screen(&old, chest)[0]));
            }
        }
        let still = on_screen(&base, chest)[0];
        for pair in after.windows(2) {
            assert!((pair[1].0 - pair[0].0 - frame / 2.0).abs() < 1e-6, "uneven aim: {after:?}");
            assert!((pair[1].1 - still).abs() < 0.3, "the character moved: {after:?}");
        }
        // The fault this replaces: steps of a whole frame and of nothing, and a
        // character that jumps by more than 20 pixels at every picture.
        for pair in before.chunks(2) {
            assert!((pair[1].0 - pair[0].0 - frame).abs() < 1e-4);
            assert!((pair[1].1 - pair[0].1).abs() > 20.0);
        }
    }

    #[test]
    fn a_pictures_turn_stays_in_its_limit_and_drops_a_pitch_at_its_stop() {
        let mut aim = Aim { arm: [0.0; 3], limit: 0.03, frame_turn: [0.02, 0.0], pitch: true };
        assert_eq!(aim.picture_turn([0.0, 0.0], 0.0), Some([0.0, 0.0]));
        assert_eq!(aim.picture_turn([0.0, 0.0], 0.5), Some([0.01, 0.0]));
        let far = aim.picture_turn([0.03, 0.04], 0.0).expect("finite");
        assert!((far[0] - 0.018).abs() < 1e-6 && (far[1] - 0.024).abs() < 1e-6, "{far:?}");
        assert_eq!(aim.picture_turn([f32::NAN, 0.0], 0.0), None);
        aim.pitch = false;
        assert_eq!(aim.picture_turn([0.01, 0.02], 0.0), Some([0.01, 0.0]));
    }

    /// Runs the recorded cameras through a tracker; the aim of each frame.
    fn follow(player: [f64; 3], third_person: bool) -> (OrbitTracker, Vec<Option<Aim>>) {
        let mut orbit = OrbitTracker::NEW;
        let aims = (0..RECORDED.len())
            .map(|i| {
                let cam = recorded(i);
                let stamp = FrameStamp { player: Some(player), ..stamped(looking(&cam)[0]).unwrap() };
                orbit.frame(&cam, false, Some(stamp), third_person)
            })
            .collect();
        (orbit, aims)
    }

    #[test]
    fn third_person_is_warped_only_once_the_cameras_orbit_the_player() {
        let (_, aims) = follow(PLAYER, true);
        assert_eq!(aims[0], None, "one camera says nothing");
        let last = aims[5].expect("a proven orbit");
        assert!((last.arm[2] - 2.173).abs() < 0.005 && last.limit <= ORBIT_TURN_RAD && last.pitch);
        assert!((last.frame_turn[0] - turned_between(&recorded(4), &recorded(5))[0]).abs() < 1e-9);
        // Off unless asked for, and never about a place the cameras do not orbit.
        assert!(follow(PLAYER, false).1.iter().all(Option::is_none));
        for wrong in [[1.5, 0.0], [0.5, 0.0], [0.0, 50.0]] {
            let place = [PLAYER[0] + wrong[0], PLAYER[1] + wrong[1], PLAYER[2]];
            assert!(follow(place, true).1.iter().all(Option::is_none), "{wrong:?}");
        }
    }

    #[test]
    fn a_cut_a_vehicle_or_a_camera_that_moves_in_stops_the_warp() {
        let next = looking(&recorded(5))[0];
        let cam = recorded(5);
        // A cut, no player (vehicle, cinematic), no stamp: at once.
        assert_eq!(follow(PLAYER, true).0.frame(&cam, true, stamped(next), true), None);
        assert_eq!(follow(PLAYER, true).0.frame(&cam, false, None, true), None);
        let gone = stamped(next).map(|s| FrameStamp { player: None, ..s });
        assert_eq!(follow(PLAYER, true).0.frame(&cam, false, gone, true), None);
        // Pushed in by 1.2 metres over four frames: the orbit is unproven again.
        let (mut orbit, _) = follow(PLAYER, true);
        for step in 1..=4 {
            let mut pushed = cam;
            for i in 0..3 {
                pushed[3][i] -= cam[2][i] * 0.3 * f64::from(step);
            }
            let _ = orbit.frame(&pushed, false, stamped(next), true);
        }
        assert!(!orbit.proven);
    }

    #[test]
    fn a_heading_the_title_does_not_follow_stops_the_warp() {
        let (mut orbit, _) = follow(PLAYER, true);
        let cam = recorded(5);
        let heading = looking(&cam)[0];
        // The mouse goes on, the title's camera stands.
        let aims: Vec<_> = (1..=4)
            .map(|i| orbit.frame(&cam, false, stamped(heading + 0.05 * f64::from(i)), true))
            .collect();
        assert_eq!(aims[3], None, "{aims:?}");
    }

    #[test]
    fn first_person_turns_on_the_spot_without_an_orbit() {
        let mut orbit = OrbitTracker::NEW;
        let mut aim = None;
        for i in 0..3 {
            let heading = 0.02 * f64::from(i);
            let eye = [PLAYER[0] + 0.05, PLAYER[1], PLAYER[2] + 0.7];
            let cam = rotate_camera_to_world(&z_up_camera(eye), heading as f32, 0.0, [0.0; 3]);
            let stamp = stamped(heading).map(|s| FrameStamp { first_person: true, ..s });
            aim = orbit.frame(&cam, false, stamp, false);
        }
        assert_eq!(aim.expect("first person needs no switch").arm, [0.0; 3]);
    }

    #[test]
    fn clamp_stationary_and_monotonic_turn_resolution() {
        assert_eq!(clamp_turn([f32::NAN, 0.0]), None);
        assert_eq!(clamp_turn([0.0, f32::INFINITY]), None);
        assert_eq!(clamp_turn([0.5, -0.5]), Some([MAX_TURN_RAD, -MAX_TURN_RAD]));
        assert!(is_stationary_turn([0.0, 0.0]));
        assert!(is_stationary_turn([1e-6, -1e-6]));
        assert!(!is_stationary_turn([0.002, 0.0]));

        // Monotonic stamp prevents rubber-banding when `mouse_pending` resets to 0
        // after the next tick's `look_pull` drains CAM_DX/CAM_DY.
        let sample = LookSample {
            mouse_active: true,
            mouse_pending: [0.0, 0.0],
            mouse_cumulative: [-0.03, 0.01],
            pad_active: true,
            pad_turn: [-0.005, 0.0],
        };
        let turn = resolve_effective_turn(sample, Some([-0.01, 0.005])).expect("valid turn");
        assert!((turn[0] - (-0.025)).abs() < 1e-6, "got {:?}", turn);
        assert!((turn[1] - 0.005).abs() < 1e-6, "got {:?}", turn);

        // Implausibly stale stamp (> MAX_CUMULATIVE_DELTA_RAD) falls back to `mouse_pending`.
        let stale_turn = resolve_effective_turn(
            LookSample {
                mouse_active: true,
                mouse_pending: [0.01, -0.005],
                mouse_cumulative: [5.0, 0.0],
                pad_active: false,
                pad_turn: [0.0, 0.0],
            },
            Some([0.0, 0.0]),
        )
        .expect("fallback pending");
        assert!((stale_turn[0] - 0.01).abs() < 1e-6);
        assert!((stale_turn[1] - (-0.005)).abs() < 1e-6);

        // Neither mouse nor pad active -> None (menu / map / inactive).
        assert_eq!(resolve_effective_turn(LookSample::default(), None), None);
    }

    #[test]
    fn enable_refuse_decisions_and_runtime_version_checks() {
        assert_eq!(
            check_runtime_version(Some([310, 2, 1, 0])),
            RuntimeCheck::Accepted([310, 2, 1, 0])
        );
        assert_eq!(
            check_runtime_version(Some([309, 9, 0, 0])),
            RuntimeCheck::WrongVersion([309, 9, 0, 0])
        );
        assert_eq!(check_runtime_version(None), RuntimeCheck::NoVersion);

        let ok_rt = RuntimeCheck::Accepted([310, 0, 0, 0]);
        assert_eq!(
            decide_availability(false, true, true, false, ok_rt),
            EnableDecision::Disabled
        );
        assert_eq!(
            decide_availability(true, false, true, false, ok_rt),
            EnableDecision::NotNvidia
        );
        assert_eq!(
            decide_availability(true, true, false, false, ok_rt),
            EnableDecision::NgxNotReady
        );
        assert_eq!(
            decide_availability(true, true, true, true, ok_rt),
            EnableDecision::StreamlineFgActive
        );
        assert_eq!(
            decide_availability(true, true, true, false, RuntimeCheck::Missing),
            EnableDecision::RuntimeMissing
        );
        assert_eq!(
            decide_availability(
                true,
                true,
                true,
                false,
                RuntimeCheck::WrongVersion([311, 0, 0, 0])
            ),
            EnableDecision::RuntimeVersionMismatch([311, 0, 0, 0])
        );
        assert_eq!(
            decide_availability(true, true, true, false, RuntimeCheck::NoVersion),
            EnableDecision::RuntimeVersionUnknown
        );
        assert_eq!(
            decide_availability(true, true, true, false, ok_rt),
            EnableDecision::Run
        );

        // Per-frame gates.
        assert_eq!(
            decide_frame(
                EnableDecision::Run,
                false,
                true,
                false,
                false,
                Some([0.01, 0.0])
            ),
            EnableDecision::Unfocused
        );
        assert_eq!(
            decide_frame(
                EnableDecision::Run,
                true,
                false,
                false,
                false,
                Some([0.01, 0.0])
            ),
            EnableDecision::NoFrameInputs
        );
        assert_eq!(
            decide_frame(
                EnableDecision::Run,
                true,
                true,
                true,
                false,
                Some([0.01, 0.0])
            ),
            EnableDecision::DuplicateFrame
        );
        assert_eq!(
            decide_frame(
                EnableDecision::Run,
                true,
                true,
                false,
                true,
                Some([0.01, 0.0])
            ),
            EnableDecision::CameraReset
        );
        assert_eq!(
            decide_frame(EnableDecision::Run, true, true, false, false, None),
            EnableDecision::NoLookInput
        );
        assert_eq!(
            decide_frame(
                EnableDecision::Run,
                true,
                true,
                false,
                false,
                Some([0.0, 0.0])
            ),
            EnableDecision::Stationary
        );
        assert_eq!(
            decide_frame(
                EnableDecision::Run,
                true,
                true,
                false,
                false,
                Some([-0.02, 0.01])
            ),
            EnableDecision::Run
        );
    }

    #[test]
    fn uav_output_format_maps_swap_families_and_rejects_unknown() {
        assert_eq!(
            uav_output_format(DXGI_FORMAT_R8G8B8A8_UNORM),
            Some(DXGI_FORMAT_R8G8B8A8_UNORM)
        );
        assert_eq!(
            uav_output_format(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB),
            Some(DXGI_FORMAT_R8G8B8A8_UNORM)
        );
        assert_eq!(
            uav_output_format(DXGI_FORMAT_B8G8R8A8_UNORM_SRGB),
            Some(DXGI_FORMAT_B8G8R8A8_UNORM)
        );
        assert_eq!(
            uav_output_format(DXGI_FORMAT_R10G10B10A2_UNORM),
            Some(DXGI_FORMAT_R10G10B10A2_UNORM)
        );
        assert_eq!(
            uav_output_format(DXGI_FORMAT_R16G16B16A16_FLOAT),
            Some(DXGI_FORMAT_R16G16B16A16_FLOAT)
        );
        assert_eq!(uav_output_format(DXGI_FORMAT_UNKNOWN), None);
        assert_eq!(uav_output_format(DXGI_FORMAT(999)), None);
    }

    #[test]
    fn require_ui_plane_only_skips_when_enabled_and_ui_plane_missing() {
        assert!(!should_skip_missing_ui_plane(false, false));
        assert!(!should_skip_missing_ui_plane(false, true));
        assert!(should_skip_missing_ui_plane(true, false));
        assert!(!should_skip_missing_ui_plane(true, true));
    }
}
