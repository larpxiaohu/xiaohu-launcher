//! AMD FSR frame generation: the second of [`crate::dlssfg`]'s three
//! generators, through AMD's FidelityFX SDK v2.4.0 runtime ([`crate::ffx`]).
//! Runs FSR 4 ML frame generation on RDNA 4 (SDR & HDR10), and analytical
//! FSR 3.1 frame interpolation (2x max, SDR / HDR10 / scRGB) on RDNA 2/3/3.5
//! and on NVIDIA RTX 20/30 alongside NVIDIA Reflex + PCL ([`crate::reflex`]).
//!
//! Honors `VICTORY_FSR_FRAMEGEN=1` (analytical FSR 3) and
//! `VICTORY_FSR_FRAMEGEN=4` (FSR 4 ML on RDNA 4, falling back to FSR 3 on
//! RDNA 2/3/3.5 and NVIDIA RTX 20/30), plus `VICTORY_FSR_FRAMEGEN_DEBUG=1` /
//! `XIAOHU_FSR_FRAMEGEN_DEBUG=1` for FidelityFX tear/pacing overlay lines.
//! HDR10 PQ transfer handling and FSR 4 format guards incorporate improvements
//! ported from Darner contributors (`GPL-3.0-or-later`).
//!
//! It is driven by hand (`frame-interpolation-api.md`, "Dispatch frame
//! generation"): AMD's replacement swap chain is not made, since
//! [`crate::dlssfg`] shows and paces the pictures itself and [`crate::reflex`]
//! drives NVIDIA Reflex + PCL latency markers without proxy conflict. The
//! configuration and the preparation name
//! `FFX_FRAMEGENERATION_FLAG_NO_SWAPCHAIN_CONTEXT_NOTIFY` (the generation has
//! no flags), which keeps the context off the swap chain, as AMD's sample does
//! where it has no replacement swap chain (`fsrapirendermodule.cpp`).
//!
//! A frame of the title's is given to it by three calls, in the order FSR 4
//! requires (`frame-interpolation-ml.md`, "Call order"), all recorded at the
//! title's present on [`crate::dlssfg`]'s list, on the graphics queue
//! (no asynchronous work): the configuration; the preparation, with the
//! frame's depth, motion vectors, jitter and camera, as the title gives
//! them to its own FidelityFX upscaler; and the generation, with the
//! title's picture in and the frame before it out. The three name one
//! frame number, one more than the last frame's: any other step, or a
//! reset, starts the generation anew.
//!
//! The context is not thread-safe (`frame-interpolation-api.md`, "Thread
//! safety"): it is made, used and destroyed under [`crate::dlssfg`]'s lock
//! of its presenting side.

use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::{ID3D12GraphicsCommandList, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM,
    DXGI_FORMAT_R10G10B10A2_TYPELESS, DXGI_FORMAT_R10G10B10A2_UNORM,
    DXGI_FORMAT_R16G16B16A16_FLOAT,
};
use windows::core::Interface;

use crate::ffx::{self, Header, OK, OverrideVersion, Resource};

/// `FfxApiCreateContextFramegenerationFlags`.
const MOTION_VECTORS_AT_OUTPUT: u32 = 1 << 1;
const MOTION_VECTORS_JITTERED: u32 = 1 << 2;
const DEPTH_INVERTED: u32 = 1 << 3;
const HIGH_DYNAMIC_RANGE: u32 = 1 << 5;

/// `FfxApiDispatchFrameGenerationFlags`.
const DRAW_DEBUG_TEAR_LINES: u32 = 1 << 0;
/// `FFX_FRAMEGENERATION_FLAG_NO_SWAPCHAIN_CONTEXT_NOTIFY`.
const NO_SWAP_CHAIN: u32 = 1 << 3;
const DRAW_DEBUG_PACING_LINES: u32 = 1 << 4;

/// `FFX_FRAMEGENERATION_VERSION`: the headers these descriptions are from
/// (4.0.2).
const HEADERS_VERSION: u32 = (4 << 22) | 2;

/// `FfxApiBackbufferTransferFunction`.
const TRANSFER_SRGB: u32 = 0;
const TRANSFER_PQ: u32 = 1;
const TRANSFER_SCRGB: u32 = 2;

/// Requested FSR frame generation mode from `VICTORY_FSR_FRAMEGEN`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EnvMode {
    /// Unset: let FidelityFX pick FSR 4 ML on RDNA 4 (when format supported) else FSR 3.
    Auto,
    /// `VICTORY_FSR_FRAMEGEN=1`: analytical FSR 3 (`3.1.x`; RTX 20/30 or RDNA 2/3/3.5/4).
    Analytical,
    /// `VICTORY_FSR_FRAMEGEN=4`: FSR 4 ML (`4.x` on RDNA 4), falling back to analytical FSR 3.
    Ml,
    /// `VICTORY_FSR_FRAMEGEN=0` / `off` / `false` / `no`: explicitly off.
    Off,
}

/// Parses `VICTORY_FSR_FRAMEGEN` (`"1"` analytical FSR 3, `"4"` FSR 4 ML, `"0"`/`"off"` off).
pub(crate) fn parse_env_mode(value: Option<&str>) -> EnvMode {
    let Some(raw) = value.map(str::trim) else { return EnvMode::Auto };
    if raw.is_empty() {
        return EnvMode::Auto;
    }
    if raw == "4" || raw.eq_ignore_ascii_case("ml") || raw.eq_ignore_ascii_case("fsr4") {
        return EnvMode::Ml;
    }
    if raw == "1"
        || raw == "2"
        || raw.eq_ignore_ascii_case("2x")
        || raw.eq_ignore_ascii_case("on")
        || raw.eq_ignore_ascii_case("true")
        || raw.eq_ignore_ascii_case("fsr3")
    {
        return EnvMode::Analytical;
    }
    if raw == "0"
        || raw.eq_ignore_ascii_case("off")
        || raw.eq_ignore_ascii_case("false")
        || raw.eq_ignore_ascii_case("no")
    {
        return EnvMode::Off;
    }
    EnvMode::Auto
}

/// Cached `VICTORY_FSR_FRAMEGEN` mode.
pub(crate) fn env_mode() -> EnvMode {
    static MODE: OnceLock<EnvMode> = OnceLock::new();
    *MODE.get_or_init(|| parse_env_mode(std::env::var("VICTORY_FSR_FRAMEGEN").ok().as_deref()))
}

/// Formats accepted by AMD FSR 4 ML frame generation (Darner contributors,
/// `GPL-3.0-or-later`): SDR (`R8G8B8A8_UNORM`, `B8G8R8A8_UNORM`) and HDR10 PQ
/// (`R10G10B10A2_UNORM`). Linear float scRGB stays on analytical FSR 3 (`3.1.x`).
pub(crate) fn fsr4_format_supported(format: DXGI_FORMAT) -> bool {
    matches!(
        format,
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_R10G10B10A2_UNORM
    )
}

/// `VICTORY_FSR_FRAMEGEN_DEBUG=1` or `XIAOHU_FSR_FRAMEGEN_DEBUG=1`: overlay tear
/// and pacing debug lines on generated frames (off by default).
fn debug_flags() -> u32 {
    static FLAGS: OnceLock<u32> = OnceLock::new();
    *FLAGS.get_or_init(|| {
        let on = std::env::var("XIAOHU_FSR_FRAMEGEN_DEBUG")
            .or_else(|_| std::env::var("VICTORY_FSR_FRAMEGEN_DEBUG"))
            .is_ok_and(|v| v.trim() == "1");
        if on { DRAW_DEBUG_TEAR_LINES | DRAW_DEBUG_PACING_LINES } else { 0 }
    })
}

/// Selects the FidelityFX backbuffer transfer function and `[min, max]` luminance
/// range for SDR, HDR10 PQ (`R10G10B10A2_UNORM`), or linear scRGB (`R16G16B16A16_FLOAT`).
#[cfg(test)]
fn transfer_and_luminance(format: DXGI_FORMAT, hdr10_active: bool, display_nits: Option<[f32; 3]>) -> (u32, [f32; 2]) {
    let transfer = transfer_for(format, hdr10_active);
    (transfer, luminance_for(transfer, display_nits))
}

/// `ffxCreateContextDescFrameGeneration`.
#[repr(C)]
struct CreateDesc {
    header: Header,
    flags: u32,
    display: [u32; 2],
    max_render: [u32; 2],
    format: u32,
}

/// `ffxCreateContextDescFrameGenerationVersion`.
#[repr(C)]
struct CreateVersion {
    header: Header,
    version: u32,
}

/// `ffxConfigureDescFrameGeneration`.
#[repr(C)]
struct Configure {
    header: Header,
    swap_chain: *mut c_void,
    present_callback: *const c_void,
    present_callback_context: *mut c_void,
    generation_callback: *const c_void,
    generation_callback_context: *mut c_void,
    enabled: bool,
    allow_async: bool,
    hudless: Resource,
    flags: u32,
    only_generated: bool,
    rect: [i32; 4],
    frame: u64,
}

/// `ffxDispatchDescFrameGenerationPrepareV2`.
#[repr(C)]
struct Prepare {
    header: Header,
    frame: u64,
    flags: u32,
    list: *mut c_void,
    render: [u32; 2],
    jitter: [f32; 2],
    vectors_scale: [f32; 2],
    frame_ms: f32,
    reset: bool,
    near: f32,
    far: f32,
    fov: f32,
    meters: f32,
    depth: Resource,
    vectors: Resource,
    position: [f32; 3],
    up: [f32; 3],
    right: [f32; 3],
    forward: [f32; 3],
}

/// `ffxDispatchDescFrameGeneration`.
#[repr(C)]
struct Generate {
    header: Header,
    list: *mut c_void,
    picture: Resource,
    outputs: [Resource; 4],
    count: u32,
    reset: bool,
    transfer: u32,
    luminance: [f32; 2],
    rect: [i32; 4],
    frame: u64,
}

/// `FfxApiEffectMemoryUsage` and `ffxQueryDescFrameGenerationGetGPUMemoryUsage`.
#[repr(C)]
#[derive(Default)]
struct MemoryUsage {
    total: u64,
    aliasable: u64,
}

#[repr(C)]
struct MemoryQuery {
    header: Header,
    usage: *mut MemoryUsage,
}

// The headers' layouts on x64.
const _: () = {
    assert!(std::mem::size_of::<Resource>() == 48);
    assert!(std::mem::size_of::<CreateDesc>() == 40);
    assert!(std::mem::size_of::<Configure>() == 144);
    assert!(std::mem::size_of::<Prepare>() == 232);
    assert!(std::mem::size_of::<Generate>() == 312);
};

/// The context's creation flags for these inputs and pictures; a context
/// is made again when they change.
pub(crate) fn flags(
    depth_inverted: bool,
    vectors_jittered: bool,
    vectors_at_output: bool,
    picture: DXGI_FORMAT,
) -> u32 {
    flags_for(
        depth_inverted,
        vectors_jittered,
        vectors_at_output,
        picture,
        crate::hdr::hdr_active(),
    )
}

fn flags_for(
    depth_inverted: bool,
    vectors_jittered: bool,
    vectors_at_output: bool,
    picture: DXGI_FORMAT,
    hdr_active: bool,
) -> u32 {
    let transfer = transfer_for(picture, hdr_active);
    let mut flags = 0;
    for (on, flag) in [
        (depth_inverted, DEPTH_INVERTED),
        (vectors_jittered, MOTION_VECTORS_JITTERED),
        (vectors_at_output, MOTION_VECTORS_AT_OUTPUT),
        (transfer != TRANSFER_SRGB, HIGH_DYNAMIC_RANGE),
    ] {
        if on {
            flags |= flag;
        }
    }
    flags
}

/// The transfer function the FSR runtime uses for the current swap-chain
/// picture. Half-float is linear scRGB. A 10-bit picture is PQ only while
/// our swap chain has successfully entered HDR10; otherwise it remains sRGB.
fn transfer_for(picture: DXGI_FORMAT, hdr_active: bool) -> u32 {
    if picture == DXGI_FORMAT_R16G16B16A16_FLOAT {
        TRANSFER_SCRGB
    } else if hdr_active
        && (picture == DXGI_FORMAT_R10G10B10A2_UNORM || picture == DXGI_FORMAT_R10G10B10A2_TYPELESS)
    {
        TRANSFER_PQ
    } else {
        TRANSFER_SRGB
    }
}

fn transfer(picture: DXGI_FORMAT) -> u32 {
    transfer_for(picture, crate::hdr::hdr_active())
}

/// The luminance range, in nits, matching the transfer function.
fn luminance_for(transfer: u32, display: Option<[f32; 3]>) -> [f32; 2] {
    match transfer {
        TRANSFER_SCRGB => [0.0, 80.0],
        TRANSFER_PQ => display
            .map(|[min, max, _]| [min, max])
            .filter(|[min, max]| min.is_finite() && max.is_finite() && *min >= 0.0 && *max > *min)
            .unwrap_or([0.01, 1000.0]),
        _ => [0.0, 0.0],
    }
}

fn luminance(transfer: u32) -> [f32; 2] {
    luminance_for(transfer, crate::hdr::display_info())
}

/// A frame generation context of the runtime's.
pub(crate) struct Context {
    handle: ffx::Context,
    /// The number of the next frame given to it.
    next: AtomicU64,
    /// The version the runtime runs for it, as it names it.
    pub(crate) provider: String,
    /// The card memory it took, in bytes (0: not said).
    pub(crate) memory: u64,
}

// SAFETY: the runtime's handle, used under [`crate::dlssfg`]'s lock.
unsafe impl Send for Context {}
// SAFETY: as above.
unsafe impl Sync for Context {}

impl Drop for Context {
    fn drop(&mut self) {
        let Some(api) = ffx::api() else { return };
        let _ffx = ffx::lifecycle_lock();
        // Every list of ours that named the context has run (as for NGX's
        // feature, `crate::dlssfg`). The SDK's shutdown configures the
        // context off first to flush its replacement swap chain's work,
        // which there is none of here.
        // SAFETY: a context the runtime made.
        let result = unsafe { (api.destroy)(&mut self.handle, std::ptr::null()) };
        drop(_ffx);
        if result != OK {
            tracing::warn!(result, "FSR frame generation: the context could not be destroyed");
        }
    }
}

/// What one generation is given.
pub(crate) struct Frame<'a> {
    /// The swap chain the pictures are shown on.
    pub swap_chain: *mut c_void,
    /// Our copies of the frame's depth and motion vectors, in the state of
    /// a shader's read outside the pixel stage.
    pub depth: &'a ID3D12Resource,
    pub vectors: &'a ID3D12Resource,
    /// The title's picture, in the same state; and the generated one's
    /// texture, in the state of unordered access. Each is left as it was.
    pub picture: &'a ID3D12Resource,
    pub output: &'a ID3D12Resource,
    pub size: [u32; 2],
    pub format: DXGI_FORMAT,
    pub render: [u32; 2],
    /// As the title gives them to its upscaler: jitter in render pixels,
    /// the motion vectors' scale to pixels, the two plane distances in its
    /// order and the vertical field of view in radians.
    pub jitter: [f32; 2],
    pub vectors_scale: [f32; 2],
    pub planes: [f32; 2],
    pub fov: f32,
    pub frame_ms: f32,
    pub reset: bool,
    /// The camera in the world: its position and its unit axes.
    pub position: [f32; 3],
    pub up: [f32; 3],
    pub right: [f32; 3],
    pub forward: [f32; 3],
    /// The colour without the interface (`crate::hudless`), read by the
    /// configuration; none: the input stays empty.
    pub hudless: Option<&'a ID3D12Resource>,
}

/// The FidelityFX runtime, unless the host device was removed. AMD's frame
/// generation goes on on a removed device: it makes objects there, gets none
/// and calls them, an access violation in
/// `amd_fidelityfx_framegeneration_dx12.dll` that ends the run before the
/// removal is reported.
fn runtime() -> Result<&'static ffx::Api, String> {
    if device_removed() {
        return Err(REMOVED.to_owned());
    }
    ffx::api().ok_or_else(|| "no FidelityFX runtime".to_owned())
}

const REMOVED: &str = "the host device was removed";

fn device_removed() -> bool {
    #[cfg(test)]
    if REMOVED_FOR_TEST.get() {
        return true;
    }
    crate::host::device_removed()
}

#[cfg(test)]
thread_local! {
    static REMOVED_FOR_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

impl Context {
    /// A context for pictures of `size` and `format`, from inputs of
    /// `render` at most, with creation `flags` ([`flags`]).
    ///
    /// Selects FSR 4 ML (`4.x`) on RDNA 4 when the back-buffer format is
    /// SDR or HDR10 PQ and `VICTORY_FSR_FRAMEGEN` did not request analytical
    /// FSR 3 (`"1"`); otherwise selects the newest analytical FSR 3 (`3.1.x`)
    /// provider (RDNA 2/3/3.5, NVIDIA RTX 20/30, or scRGB float back buffers).
    pub(crate) fn make(size: [u32; 2], format: DXGI_FORMAT, render: [u32; 2], flags: u32) -> Result<Context, String> {
        let api = runtime()?;
        let offered = ffx::versions(ffx::CREATE_FRAMEGENERATION);
        let mode = env_mode();
        let max_major = match mode {
            EnvMode::Analytical => Some(3),
            EnvMode::Auto | EnvMode::Ml | EnvMode::Off => (!fsr4_format_supported(format)).then_some(3),
        };
        let requested = std::env::var("XIAOHU_FSR_FG_VERSION")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| std::env::var("VICTORY_FSR_FG_VERSION").ok());
        let pinned = resolve_fg_version_override(requested.as_deref(), &offered);
        let picked = if pinned.is_some() {
            None
        } else {
            let p = ffx::pick_provider(&offered, max_major);
            if mode == EnvMode::Ml
                && p.is_some_and(|(_, name)| ffx::parse_semver(name).is_none_or(|(maj, _, _)| maj < 4))
            {
                tracing::info!(
                    format = format.0,
                    selected = p.map(|(_, name)| name).unwrap_or("default"),
                    "Xiaohu FSR FG: FSR 4 ML provider not available for this card/format; falling back to analytical FSR 3"
                );
            }
            p
        };

        let try_create = |override_id: Option<u64>| -> Result<ffx::Context, String> {
            let mut backend = ffx::backend()
                .ok_or_else(|| format!("the context could not be made (FidelityFX {})", ffx::ERROR))?;
            let mut version = CreateVersion {
                header: Header { kind: ffx::CREATE_FRAMEGENERATION_VERSION, next: &mut backend.header },
                version: HEADERS_VERSION,
            };
            let mut override_desc = OverrideVersion {
                header: Header { kind: ffx::OVERRIDE_VERSION, next: &mut version.header },
                version_id: override_id.unwrap_or(0),
            };
            let next = if override_id.is_some() { &mut override_desc.header } else { &mut version.header };
            let mut desc = CreateDesc {
                header: Header { kind: ffx::CREATE_FRAMEGENERATION, next },
                flags,
                display: size,
                max_render: render,
                format: ffx::surface_format(format),
            };
            let mut handle: ffx::Context = std::ptr::null_mut();
            // Serialize FidelityFX context lifecycle across threads under
            // `XIAOHU_FSR_SAFE_SWITCH`, then serialize compute PSO creation with
            // `igc_lock()` on Intel Arc (`igc-default64.dll`).
            let _ffx = ffx::lifecycle_lock();
            let _igc = crate::intelgen::igc_lock();
            // SAFETY: a chain of descriptions that live until the call returns;
            // no allocation callbacks.
            let result = unsafe { (api.create)(&mut handle, &mut desc.header, std::ptr::null()) };
            if result == OK && !handle.is_null() {
                Ok(handle)
            } else {
                Err(format!("the context could not be made (FidelityFX {result})"))
            }
        };

        let cap = max_major.filter(|_| ffx::keep_to_version() && !offered.is_empty());
        let mut handle = if let Some(cap) = cap {
            let pinned = pinned.as_ref().map(|(id, name)| (*id, name.as_str()));
            create_fg_within(pinned, &ffx::within(&offered, cap), try_create)?
        } else if let Some(pinned) = pinned.as_ref() {
            create_fg_context_with_fallback(Some(pinned), &offered, try_create)?
        } else if let Some((picked_id, picked_name)) = picked {
            match try_create(Some(picked_id)) {
                Ok(h) => h,
                Err(first_err) => {
                    tracing::warn!(
                        err = %first_err,
                        provider = picked_name,
                        "Xiaohu FSR FG: provider override failed; retrying with FidelityFX loader default and older providers"
                    );
                    if ffx::keep_to_version() && ffx::parse_semver(picked_name).is_some_and(|(maj, _, _)| maj >= 4) {
                        create_fg_after_refused_fsr4(&offered, &try_create)?
                    } else {
                        let eligible: Vec<(u64, String)> = offered
                            .iter()
                            .filter(|(_, name)| {
                                max_major.is_none_or(|cap| {
                                    ffx::parse_semver(name).is_some_and(|(maj, _, _)| maj <= cap)
                                })
                            })
                            .cloned()
                            .collect();
                        create_fg_context_with_fallback(None, &eligible, try_create)?
                    }
                }
            }
        } else {
            create_fg_context_with_fallback(None, &offered, try_create)?
        };
        let provider = ffx::provider(&mut handle).unwrap_or_else(|| "?".to_owned());
        let is_ml = ffx::parse_semver(&provider).is_some_and(|(maj, _, _)| maj >= 4);
        let color_mode = match transfer(format) {
            TRANSFER_SCRGB => "scRGB",
            TRANSFER_PQ => "HDR10 PQ",
            _ => "SDR",
        };
        tracing::info!(
            provider = %provider,
            kind = if is_ml { "FSR 4 ML" } else { "FSR 3 analytical" },
            color_mode,
            format = format.0,
            "Xiaohu FSR FG: confirmed frame generation provider (2x max)"
        );
        let mut usage = MemoryUsage::default();
        let mut query = MemoryQuery { header: Header::new(ffx::QUERY_FRAMEGENERATION_GPU_MEMORY_USAGE), usage: &mut usage };
        // SAFETY: a context the runtime made; it writes the usage.
        let memory = if unsafe { (api.query)(&mut handle, &mut query.header) } == OK { usage.total } else { 0 };
        Ok(Context { handle, next: AtomicU64::new(0), provider, memory })
    }

    /// Records the generation of the frame before `f`'s picture on `list`;
    /// Err: the call that failed and its code.
    pub(crate) fn generate(&self, list: &ID3D12GraphicsCommandList, f: &Frame) -> Result<(), String> {
        // (Before the frame's number is taken.)
        let api = runtime()?;
        let frame = self.next.fetch_add(1, Relaxed);
        let rect = [0, 0, f.size[0] as i32, f.size[1] as i32];
        let dispatch_flags = NO_SWAP_CHAIN | debug_flags();
        let mut handle = self.handle;
        // FidelityFX compares hudless and backbuffer pixel-by-pixel; skip hudless
        // on a resize transition frame where dimensions do not yet match.
        let hudless = f.hudless.filter(|t| {
            // SAFETY: live D3D12 texture.
            let desc = unsafe { t.GetDesc() };
            let same = [desc.Width as u32, desc.Height] == f.size;
            if !same {
                static WARNED: AtomicBool = AtomicBool::new(false);
                if !WARNED.swap(true, Relaxed) {
                    tracing::warn!(
                        hudless = ?[desc.Width as u32, desc.Height],
                        picture = ?f.size,
                        "Xiaohu FSR FG: skipping hudless texture whose size does not match picture (said once)"
                    );
                }
            }
            same
        });
        let configure = Configure {
            header: Header::new(ffx::CONFIGURE_FRAMEGENERATION),
            swap_chain: f.swap_chain,
            present_callback: std::ptr::null(),
            present_callback_context: std::ptr::null_mut(),
            generation_callback: std::ptr::null(),
            generation_callback_context: std::ptr::null_mut(),
            enabled: true,
            allow_async: false,
            hudless: hudless.map_or(Resource::NONE, |t| ffx::resource(t, ffx::STATE_COMPUTE_READ)),
            flags: dispatch_flags,
            only_generated: false,
            rect,
            frame,
        };
        // SAFETY: a context the runtime made and a description that lives
        // until the call returns.
        let result = unsafe { (api.configure)(&mut handle, &configure.header) };
        if result != OK {
            return Err(format!("configuring returned FidelityFX {result}"));
        }
        let frame_ms = if f.frame_ms.is_finite() && f.frame_ms > 0.0 { f.frame_ms } else { 16.667 };
        let prepare = Prepare {
            header: Header::new(ffx::DISPATCH_FRAMEGENERATION_PREPARE_V2),
            frame,
            flags: dispatch_flags,
            list: list.as_raw(),
            render: f.render,
            jitter: f.jitter.map(|v| if v.is_finite() { v } else { 0.0 }),
            vectors_scale: f.vectors_scale.map(|v| if v.is_finite() && v != 0.0 { v } else { 1.0 }),
            frame_ms,
            reset: f.reset,
            near: f.planes[0],
            far: f.planes[1],
            fov: f.fov,
            // As AMD's sample: the runtime's own unit.
            meters: 0.0,
            depth: ffx::resource(f.depth, ffx::STATE_COMPUTE_READ),
            vectors: ffx::resource(f.vectors, ffx::STATE_COMPUTE_READ),
            position: f.position,
            up: f.up,
            right: f.right,
            forward: f.forward,
        };
        // SAFETY: as above; an open list of ours and live textures.
        let result = unsafe { (api.dispatch)(&mut handle, &prepare.header) };
        if result != OK {
            return Err(format!("the preparation returned FidelityFX {result}"));
        }
        let mut outputs = [Resource::NONE; 4];
        outputs[0] = ffx::resource(f.output, ffx::STATE_UNORDERED_ACCESS);
        let transfer = transfer(f.format);
        let generate = Generate {
            header: Header::new(ffx::DISPATCH_FRAMEGENERATION),
            list: list.as_raw(),
            picture: ffx::resource(f.picture, ffx::STATE_COMPUTE_READ),
            outputs,
            count: 1,
            reset: f.reset,
            transfer,
            luminance: luminance(transfer),
            rect,
            frame,
        };
        // SAFETY: as above.
        let result = unsafe { (api.dispatch)(&mut handle, &generate.header) };
        if result != OK {
            return Err(format!("the generation returned FidelityFX {result}"));
        }
        Ok(())
    }
}
fn parse_version_tuple(name: &str) -> Vec<u32> {
    name.trim()
        .split('.')
        .map(|part| part.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse::<u32>().unwrap_or(0))
        .collect()
}

fn version_matches(requested: &str, offered: &str) -> bool {
    let req = requested.trim();
    let off = offered.trim();
    if req.is_empty() {
        return false;
    }
    off.eq_ignore_ascii_case(req)
        || (off.len() > req.len()
            && off.get(..req.len()).is_some_and(|p| p.eq_ignore_ascii_case(req))
            && off.as_bytes().get(req.len()) == Some(&b'.'))
}

/// Resolves `XIAOHU_FSR_FG_VERSION` against AMD's offered frame-generation providers.
fn resolve_fg_version_override(
    requested: Option<&str>,
    offered: &[(u64, String)],
) -> Option<(u64, String)> {
    let req = requested.map(str::trim).filter(|s| !s.is_empty())?;
    let best = offered
        .iter()
        .filter(|(_, name)| version_matches(req, name))
        .max_by(|(_, a), (_, b)| parse_version_tuple(a).cmp(&parse_version_tuple(b)))
        .cloned();
    if let Some((id, name)) = best {
        tracing::info!(requested = req, selected = %name, id, "FSR frame generation: XIAOHU_FSR_FG_VERSION selected provider");
        Some((id, name))
    } else {
        let list = offered.iter().map(|(_, n)| n.as_str()).collect::<Vec<_>>().join(", ");
        tracing::warn!(
            requested = req,
            offered = %list,
            "FSR frame generation: XIAOHU_FSR_FG_VERSION matched no offered provider; using runtime default"
        );
        None
    }
}

/// Returns older offered AMD FG providers in descending version order, skipping
/// the highest (default) provider already tried by an unpinned create call.
fn fallback_fg_providers(offered: &[(u64, String)]) -> Vec<(u64, String)> {
    if offered.len() <= 1 {
        return Vec::new();
    }
    let mut sorted = offered.to_vec();
    sorted.sort_by(|(_, a), (_, b)| parse_version_tuple(b).cmp(&parse_version_tuple(a)));
    sorted.into_iter().skip(1).collect()
}

/// Attempts context creation with `pinned` (the player's own choice), then
/// with the providers `within` the versions that may run, in their order. Never
/// with none named: the loader would take its newest, the one left out.
fn create_fg_within<T>(
    pinned: Option<(u64, &str)>,
    within: &[(u64, &str)],
    mut try_create: impl FnMut(Option<u64>) -> Result<T, String>,
) -> Result<T, String> {
    let mut last = "AMD's library offers no FSR 3 frame generation, and FSR 4 is ruled out here".to_owned();
    let others = within.iter().copied().filter(|&(id, _)| pinned.is_none_or(|p| p.0 != id));
    for (id, name) in pinned.into_iter().chain(others) {
        match try_create(Some(id)) {
            Ok(context) => return Ok(context),
            Err(err) => {
                tracing::warn!(
                    provider = name,
                    id,
                    %err,
                    "FSR frame generation: this version was refused; an older one is tried, if there is one \
                     (XIAOHU_FSR_KEEP_TO_VERSION)"
                );
                last = err;
            }
        }
    }
    Err(last)
}

/// Attempts context creation after an FSR 4 (RX 9000 alone is offered one) was refused: with
/// the versions before it, newest first, and only then with the loader's own choice, which is
/// the FSR 4 just refused: a second try of it held the frame for as long as the first.
fn create_fg_after_refused_fsr4<T>(
    offered: &[(u64, String)],
    try_create: impl Fn(Option<u64>) -> Result<T, String>,
) -> Result<T, String> {
    create_fg_within(None, &ffx::within(offered, 3), &try_create).or_else(|_| try_create(None))
}

/// Attempts context creation with either a pinned `XIAOHU_FSR_FG_VERSION` provider
/// (retrying once unpinned on failure) or the runtime default (automatically
/// falling back to older offered AMD FG providers on creation failure).
fn create_fg_context_with_fallback<T, F>(
    pinned: Option<&(u64, String)>,
    offered: &[(u64, String)],
    mut try_create: F,
) -> Result<T, String>
where
    F: FnMut(Option<u64>) -> Result<T, String>,
{
    if let Some((id, name)) = pinned {
        match try_create(Some(*id)) {
            Ok(ctx) => return Ok(ctx),
            Err(err) => {
                tracing::warn!(
                    provider = %name,
                    id,
                    %err,
                    "FSR frame generation: pinned XIAOHU_FSR_FG_VERSION provider failed; retrying unpinned"
                );
                return try_create(None);
            }
        }
    }
    match try_create(None) {
        Ok(ctx) => Ok(ctx),
        Err(first_err) => {
            let fallbacks = fallback_fg_providers(offered);
            if fallbacks.is_empty() {
                return Err(first_err);
            }
            tracing::warn!(
                err = %first_err,
                "FSR frame generation: default provider failed context creation; trying older offered providers"
            );
            let mut last_err = first_err;
            for (id, name) in fallbacks {
                match try_create(Some(id)) {
                    Ok(ctx) => {
                        tracing::info!(
                            provider = %name,
                            id,
                            "FSR frame generation: fallback provider succeeded"
                        );
                        return Ok(ctx);
                    }
                    Err(err) => {
                        tracing::warn!(provider = %name, id, %err, "FSR frame generation: fallback provider failed");
                        last_err = err;
                    }
                }
            }
            Err(last_err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_mode_parses_victory_fsr_framegen_values() {
        assert_eq!(parse_env_mode(None), EnvMode::Auto);
        assert_eq!(parse_env_mode(Some("")), EnvMode::Auto);
        assert_eq!(parse_env_mode(Some("0")), EnvMode::Off);
        assert_eq!(parse_env_mode(Some("off")), EnvMode::Off);
        assert_eq!(parse_env_mode(Some("1")), EnvMode::Analytical);
        assert_eq!(parse_env_mode(Some("2x")), EnvMode::Analytical);
        assert_eq!(parse_env_mode(Some("4")), EnvMode::Ml);
        assert_eq!(parse_env_mode(Some(" 4 ")), EnvMode::Ml);
        assert_eq!(parse_env_mode(Some("fsr4")), EnvMode::Ml);
    }

    #[test]
    fn hdr10_and_scrgb_flags_and_transfer_functions() {
        assert!(fsr4_format_supported(DXGI_FORMAT_R8G8B8A8_UNORM));
        assert!(fsr4_format_supported(DXGI_FORMAT_B8G8R8A8_UNORM));
        assert!(fsr4_format_supported(DXGI_FORMAT_R10G10B10A2_UNORM));
        assert!(!fsr4_format_supported(DXGI_FORMAT_R16G16B16A16_FLOAT));

        // With HDR10 inactive, 10-bit stays SDR; half-float is always scRGB HDR.
        assert_eq!(flags(true, false, false, DXGI_FORMAT_R10G10B10A2_UNORM) & HIGH_DYNAMIC_RANGE, 0);
        assert_ne!(flags(true, false, false, DXGI_FORMAT_R16G16B16A16_FLOAT) & HIGH_DYNAMIC_RANGE, 0);

        assert_eq!(transfer_and_luminance(DXGI_FORMAT_R8G8B8A8_UNORM, false, None), (TRANSFER_SRGB, [0.0, 0.0]));
        assert_eq!(
            transfer_and_luminance(DXGI_FORMAT_R10G10B10A2_UNORM, false, None),
            (TRANSFER_SRGB, [0.0, 0.0])
        );
        assert_eq!(
            transfer_and_luminance(DXGI_FORMAT_R10G10B10A2_UNORM, true, Some([0.005, 1000.0, 600.0])),
            (TRANSFER_PQ, [0.005, 1000.0])
        );
        assert_eq!(
            transfer_and_luminance(DXGI_FORMAT_R16G16B16A16_FLOAT, true, Some([0.005, 1000.0, 600.0])),
            (TRANSFER_SCRGB, [0.0, 80.0])
        );
    }

    #[test]
    fn resolve_fg_version_override_picks_newest_matching_amd_provider() {
        let offered = vec![
            (1, "2.3.4".to_owned()),
            (2, "3.1.4".to_owned()),
            (3, "3.1.6".to_owned()),
            (4, "4.0.1".to_owned()),
            (5, "4.1.2".to_owned()),
        ];

        assert_eq!(
            resolve_fg_version_override(Some("3.1"), &offered),
            Some((3, "3.1.6".to_owned()))
        );
        assert_eq!(
            resolve_fg_version_override(Some("4"), &offered),
            Some((5, "4.1.2".to_owned()))
        );
        assert_eq!(
            resolve_fg_version_override(Some("4.0.1"), &offered),
            Some((4, "4.0.1".to_owned()))
        );
        // Must not match "3.1" against "3.10.0" or unknown prefix
        assert_eq!(
            resolve_fg_version_override(Some("3.1"), &[(9, "3.10.0".to_owned())]),
            None
        );
        assert_eq!(
            resolve_fg_version_override(Some("9.9"), &offered),
            None
        );
    }

    #[test]
    fn create_fg_context_falls_back_from_default_to_older_providers_in_order() {
        let offered = vec![
            (10, "2.3.4".to_owned()),
            (30, "4.0.1".to_owned()),
            (20, "3.1.6".to_owned()),
        ];
        let mut tried = Vec::new();
        let res = create_fg_context_with_fallback(None, &offered, |ov| {
            tried.push(ov);
            match ov {
                None => Err("FidelityFX 6".to_owned()),
                Some(20) => Ok("ctx-3.1.6"),
                other => Err(format!("unexpected {other:?}")),
            }
        });
        assert_eq!(res.as_deref(), Ok("ctx-3.1.6"));
        // Default (None) failed -> tried 3.1.6 (id 20) next and succeeded.
        assert_eq!(tried, vec![None, Some(20)]);
    }

    #[test]
    fn fsr_4_never_stands_in_for_a_refused_fsr_3() {
        let offered = [(1, "4.0.2".to_owned()), (2, "3.1.6".to_owned()), (3, "3.1.4".to_owned())];
        let run = |pinned, within: &[(u64, &str)], works: Option<u64>| {
            let mut tried = Vec::new();
            let made = create_fg_within(pinned, within, |id| {
                tried.push(id);
                if id == works { Ok(id) } else { Err("FidelityFX 6".to_owned()) }
            });
            (made.is_ok(), tried)
        };
        let fsr3 = ffx::within(&offered, 3);
        assert_eq!(run(None, &fsr3, Some(2)), (true, vec![Some(2)]));
        assert_eq!(run(None, &fsr3, Some(3)), (true, vec![Some(2), Some(3)]));
        assert_eq!(run(None, &fsr3, Some(1)), (false, vec![Some(2), Some(3)]));
        // The one the player named goes first, once.
        assert_eq!(run(Some((3, "3.1.4")), &fsr3, Some(2)), (true, vec![Some(3), Some(2)]));
        // FSR 4 alone on offer: none.
        assert_eq!(run(None, &ffx::within(&offered[..1], 3), Some(1)), (false, Vec::new()));
    }

    #[test]
    fn a_refused_fsr_4_is_not_asked_for_again_before_fsr_3() {
        let offered = [(1, "4.0.2".to_owned()), (2, "3.1.6".to_owned()), (3, "3.1.4".to_owned())];
        let run = |offered: &[(u64, String)], works: Option<Option<u64>>| {
            let tried = std::cell::RefCell::new(Vec::new());
            let made = create_fg_after_refused_fsr4(offered, |id| {
                tried.borrow_mut().push(id);
                if Some(id) == works { Ok(()) } else { Err("FidelityFX 6".to_owned()) }
            });
            (made.is_ok(), tried.into_inner())
        };
        assert_eq!(run(&offered, Some(Some(2))), (true, vec![Some(2)]));
        assert_eq!(run(&offered, Some(Some(3))), (true, vec![Some(2), Some(3)]));
        // The loader's own choice last: a refusal that would pass once more is not lost.
        assert_eq!(run(&offered, Some(None)), (true, vec![Some(2), Some(3), None]));
        assert_eq!(run(&offered, None), (false, vec![Some(2), Some(3), None]));
        assert_eq!(run(&offered[..1], None), (false, vec![None]));
    }

    #[test]
    fn create_fg_context_pinned_override_retries_unpinned_on_failure() {
        let offered = vec![(20, "3.1.6".to_owned()), (30, "4.0.1".to_owned())];
        let pinned = (30, "4.0.1".to_owned());
        let mut tried = Vec::new();
        let res = create_fg_context_with_fallback(Some(&pinned), &offered, |ov| {
            tried.push(ov);
            match ov {
                Some(30) => Err("FidelityFX 6".to_owned()),
                None => Ok("ctx-default"),
                _ => Err("other".to_owned()),
            }
        });
        assert_eq!(res.as_deref(), Ok("ctx-default"));
        assert_eq!(tried, vec![Some(30), None]);
    }

    #[test]
    fn frame_generation_transfer_tracks_the_active_swap_chain_colour_space() {
        assert_eq!(
            transfer_for(DXGI_FORMAT_R16G16B16A16_FLOAT, false),
            TRANSFER_SCRGB,
        );
        assert_eq!(
            transfer_for(DXGI_FORMAT_R10G10B10A2_UNORM, true),
            TRANSFER_PQ,
        );
        assert_eq!(
            transfer_for(DXGI_FORMAT_R10G10B10A2_TYPELESS, true),
            TRANSFER_PQ,
        );
        assert_eq!(
            transfer_for(DXGI_FORMAT_R10G10B10A2_UNORM, false),
            TRANSFER_SRGB,
        );
        assert_eq!(
            transfer_for(DXGI_FORMAT_R8G8B8A8_UNORM, true),
            TRANSFER_SRGB,
        );
    }

    #[test]
    fn frame_generation_flags_and_luminance_match_the_transfer_function() {
        let hdr10 = flags_for(false, false, false, DXGI_FORMAT_R10G10B10A2_UNORM, true);
        assert_ne!(hdr10 & HIGH_DYNAMIC_RANGE, 0);
        let scrgb = flags_for(false, false, false, DXGI_FORMAT_R16G16B16A16_FLOAT, false);
        assert_ne!(scrgb & HIGH_DYNAMIC_RANGE, 0);
        let sdr = flags_for(false, false, false, DXGI_FORMAT_R10G10B10A2_UNORM, false);
        assert_eq!(sdr & HIGH_DYNAMIC_RANGE, 0);
        assert_eq!(
            flags_for(true, true, true, DXGI_FORMAT_R10G10B10A2_UNORM, true),
            DEPTH_INVERTED
                | MOTION_VECTORS_JITTERED
                | MOTION_VECTORS_AT_OUTPUT
                | HIGH_DYNAMIC_RANGE,
        );

        assert_eq!(luminance_for(TRANSFER_SCRGB, None), [0.0, 80.0]);
        assert_eq!(
            luminance_for(TRANSFER_PQ, Some([0.05, 600.0, 450.0])),
            [0.05, 600.0]
        );
        assert_eq!(luminance_for(TRANSFER_PQ, None), [0.01, 1000.0]);
        assert_eq!(luminance_for(TRANSFER_PQ, Some([-1.0, 1000.0, 800.0])), [0.01, 1000.0]);
        assert_eq!(
            luminance_for(TRANSFER_PQ, Some([0.0, 0.0, 0.0])),
            [0.01, 1000.0]
        );
        assert_eq!(
            luminance_for(TRANSFER_SRGB, Some([0.05, 600.0, 450.0])),
            [0.0, 0.0]
        );
    }

    /// A 64x64 texture of `format` on the machine's device, else on the
    /// software one; none where there is neither.
    fn texture(
        format: DXGI_FORMAT,
        flags: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAGS,
    ) -> Option<ID3D12Resource> {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory4};
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: plain creation, into an out pointer of ours.
        if unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_11_0, &mut device) }.is_err() {
            // SAFETY: plain queries and creation, as above.
            unsafe {
                let warp: IDXGIAdapter =
                    CreateDXGIFactory1::<IDXGIFactory4>().ok()?.EnumWarpAdapter().ok()?;
                D3D12CreateDevice(&warp, D3D_FEATURE_LEVEL_11_0, &mut device).ok()?;
            }
        }
        let device = device?;
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 64,
            Height: 64,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: flags,
            ..Default::default()
        };
        let mut out: Option<ID3D12Resource> = None;
        // SAFETY: plain texture creation on a live local device.
        unsafe {
            device
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut out,
                )
                .ok()?;
        }
        out
    }

    /// Every way into the runtime's frame generation stops at the removal,
    /// before the runtime is even looked for (tests have none).
    #[test]
    fn a_removed_device_is_not_given_to_the_runtime() {
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_FLAG_NONE,
        };
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_TYPELESS;
        // (Until the textures are gone: they can be the software device's.)
        let _software = crate::warp_test_lock();
        let depth = texture(DXGI_FORMAT_R32_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL);
        let colour = texture(DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_NONE);
        let make = || Context::make([64; 2], DXGI_FORMAT_R8G8B8A8_UNORM, [64; 2], 0).err();

        // The control: with the device there, the answer is another one.
        assert!(runtime().err().is_none_or(|why| why != REMOVED));
        REMOVED_FOR_TEST.set(true);
        assert_eq!(make().as_deref(), Some(REMOVED));
        if let (Some(depth), Some(colour)) = (depth, colour) {
            let context = std::mem::ManuallyDrop::new(Context {
                handle: std::ptr::null_mut(),
                next: AtomicU64::new(5),
                provider: String::new(),
                memory: 0,
            });
            let (list, _log) = crate::host::pix_test_support::mock_host_list();
            let frame = Frame {
                swap_chain: std::ptr::null_mut(),
                depth: &depth,
                vectors: &colour,
                picture: &colour,
                output: &colour,
                size: [64; 2],
                format: DXGI_FORMAT_R8G8B8A8_UNORM,
                render: [64; 2],
                jitter: [0.0; 2],
                vectors_scale: [1.0; 2],
                planes: [0.1, 1000.0],
                fov: 1.0,
                frame_ms: 16.0,
                reset: false,
                position: [0.0; 3],
                up: [0.0, 0.0, 1.0],
                right: [1.0, 0.0, 0.0],
                forward: [0.0, 1.0, 0.0],
                hudless: None,
            };
            assert_eq!(context.generate(&list.list, &frame).err().as_deref(), Some(REMOVED));
            assert_eq!(context.next.load(Relaxed), 5, "no frame number is taken");
        } else {
            eprintln!("skipped the generation: no D3D12 device, not even the software one");
        }
        REMOVED_FOR_TEST.set(false);
    }
}
