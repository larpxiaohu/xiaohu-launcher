//! Sharpening of the upscaled picture, one strength for whichever upscaler
//! answers the title's (the layer's settings, [`ask`]): FSR sharpens with
//! its own RCAS, given the strength in its dispatch (`crate::fsr`); DLSS
//! has no sharpening of its own, so an NVIDIA Image Scaling pass of ours in
//! its sharpen-only mode runs on DLSS's output, in the title's list where
//! the dispatch stands. With the title's own upscaler nothing is sharpened.
//!
//! The title sharpens neither: its FidelityFX dispatch asks for none (the
//! FSR object's sharpness, 0 from its constructor), and its own sharpening
//! pass runs only below upscaler mode 2, so never with TAA2 (6) or
//! FidelityFX (7). Off
//! by default, as on the console.
//!
//! # The pass ([`record`])
//!
//! NVIDIA's sources (Image Scaling SDK 1.0.3, MIT: `nis/LICENSE.txt`),
//! unchanged, `NVSharpen` with the options NVIDIA's `NISOptimizer` gives
//! sharpening alone on its own cards (DLSS runs on no other), compiled by
//! `D3DCompile` at the first pass (`crate::host::compile`, cs_5_1; NIS's
//! HLSL 5 path takes both compilers it may be, Microsoft's and Wine's
//! vkd3d-shader). NIS reads one texture and writes another; DLSS wrote the
//! title's output, so the output's first subresource is copied into a
//! texture of ours (made for its size and format, again when they change)
//! and NIS writes from that back into the output. The output stands in the
//! unordered access layout the title hands it in (`crate::dlss` `output`):
//! it is taken to the copy's layout and back around the copy, and NIS
//! writes it there. Our texture rests in the common layout, which holds
//! the shader's read, and is taken to the copy's layout and back around
//! the copy; those barriers order the copy after the previous pass's read
//! and before this one's. Root
//! signature, pipeline and the shader-visible heap of the two views are
//! ours; the title's next draw or dispatch sets its own again
//! (`crate::draw::State::after_foreign`, as after NGX).
//!
//! With `XIAOHU_SHARPEN_DIRECT` DLSS writes its picture into our texture
//! itself ([`prepare`]), and NIS writes the title's output from there: the
//! same texels go through the same pass, without the copy between. Not where
//! anything else of ours reads or changes the output in between
//! (`crate::stabilise`, `crate::refl_record`), nor where the output is larger
//! than the picture, whose rest the copy brings along.
//!
//! The mode follows the context's FFX_HDR. With it the upscaler's output
//! is linear and scene-referred (the title's tone mapping comes after it):
//! NIS's linear HDR mode, which sharpens the square root of the luminance
//! and scales the colour by the change, never below 0, and with no clamp
//! (its clamp, at 12.5, would cut the highlights the tone mapping has yet
//! to compress). Without it the input is in [0, 1], as FSR takes it: the
//! SDR mode, which adds the change to each channel, clamped to [0, 1].
//! Not known: where the title's unexposed values lie against the scale
//! NIS's linear mode is tuned for (1.0 is 80 nits, 12.5 is 1000); its edge
//! threshold and its luminance ramp are absolute, its correction relative.
//!
//! A failure (the compiler, the host's objects, a format the host cannot
//! sample or store) is said once and gives the pass up for the run: the
//! picture stays as DLSS made it.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use crate::barriers::{
    ACCESS_COPY_DEST, ACCESS_COPY_SOURCE, ACCESS_UNORDERED_ACCESS, LAYOUT_COMMON, LAYOUT_UNORDERED_ACCESS, SYNC_ALL,
};
use crate::host::HostList;

/// The strength where the settings name none: off (`0.0`), leaving the
/// upscaled picture unsharpened by default. Players can opt in to a light
/// sharpening (e.g. `0.2`) via `F10 -> Picture -> Upscaler sharpening`,
/// `XIAOHU_SHARPENING`, or `VICTORY_NIS_SHARPEN`.
pub const DEFAULT: f64 = 0.0;

/// The strength asked for, 0 (off) to 1, as an `f32`'s bits. Nothing until
/// the settings have asked ([`ask`]), which they do at the start.
static ASKED: AtomicU32 = AtomicU32::new(0);
/// Number of [`ask`] calls seen; used so `settings::load`'s initial default push
/// does not clobber `VICTORY_NIS_SHARPEN` when `XIAOHU_SHARPENING` is unset, while
/// live F10 menu changes afterwards take effect immediately.
static ASK_CALLS: AtomicU32 = AtomicU32::new(0);

/// Parses `VICTORY_NIS_SHARPEN` / `XIAOHU_SHARPENING` text into `[0.0, 1.0]` (`0.0` = off).
pub fn parse_strength(value: Option<&str>) -> f32 {
    let Some(raw) = value.map(str::trim) else { return 0.0 };
    if raw.is_empty()
        || raw.eq_ignore_ascii_case("off")
        || raw.eq_ignore_ascii_case("false")
        || raw.eq_ignore_ascii_case("no")
    {
        return 0.0;
    }
    match raw.parse::<f32>() {
        Ok(v) if v.is_finite() && v > 0.0 => v.clamp(0.0, 1.0),
        _ => 0.0,
    }
}

/// Cached `VICTORY_NIS_SHARPEN` env alias, active only when `XIAOHU_SHARPENING` is unset.
fn victory_env_strength() -> Option<f32> {
    static ENV: OnceLock<Option<f32>> = OnceLock::new();
    *ENV.get_or_init(|| {
        if std::env::var("XIAOHU_SHARPENING").ok().is_some_and(|v| !v.trim().is_empty()) {
            return None;
        }
        let raw = std::env::var("VICTORY_NIS_SHARPEN").ok()?;
        if raw.trim().is_empty() {
            return None;
        }
        let s = parse_strength(Some(&raw));
        if s > 0.0 {
            tracing::info!(strength = s, "Xiaohu sharpening: enabled via VICTORY_NIS_SHARPEN={s:.2}");
        }
        Some(s)
    })
}

fn ensure_init() {
    static INIT: OnceLock<()> = OnceLock::new();
    INIT.get_or_init(|| {
        if let Some(s) = victory_env_strength() {
            ASKED.store(s.to_bits(), Relaxed);
        }
    });
}

/// Asks for a strength, 0 (off) to 1; taken at the next dispatch.
pub fn ask(strength: f64) {
    ensure_init();
    let call = ASK_CALLS.fetch_add(1, Relaxed);
    // Preserve `VICTORY_NIS_SHARPEN` across `settings::load`'s single startup call
    // when `XIAOHU_SHARPENING` is unset; subsequent live menu calls always win.
    if call == 0 && victory_env_strength().is_some() {
        return;
    }
    let s = if strength.is_finite() { strength.clamp(0.0, 1.0) as f32 } else { 0.0 };
    ASKED.store(s.to_bits(), Relaxed);
}

/// Updates sharpening strength from a menu or env string (`""` / `"off"` / `"0"` .. `"1.0"`).
pub fn set_from_str(value: &str) {
    ensure_init();
    ASK_CALLS.fetch_add(1, Relaxed);
    let s = parse_strength(Some(value));
    ASKED.store(s.to_bits(), Relaxed);
}

/// The strength asked for, 0 (off) to 1.
pub fn strength() -> f32 {
    ensure_init();
    f32::from_bits(ASKED.load(Relaxed))
}

/// Diagnostic counters: `(passes_recorded, copy_textures_made, last_hdr)`.
pub fn stats() -> (u64, u64, bool) {
    (PASSES.load(Relaxed), MADE.load(Relaxed), HDR.load(Relaxed))
}

const NIS_MAIN: &str = include_str!("nis/NIS_Main.hlsl");
const NIS_SCALER: &str = include_str!("nis/NIS_Scaler.h");

/// `NISOptimizer` (`NIS_Config.h`) for sharpening alone on NVIDIA's cards:
/// 32 by 32 pixels to a group of 128 threads.
const BLOCK: u32 = 32;
const THREADS: u32 = 128;

/// Views in our heap, used as a ring: a pass writes two (our texture's
/// shader view, the output's unordered access view), which last until its
/// list has run.
const VIEWS: u32 = 64;

/// The first subresource, as a barrier's range.
const FIRST: [u32; 6] = [0; 6];

/// Why the pass was given up for the run.
static GIVEN_UP: OnceLock<String> = OnceLock::new();
/// The frame of the last DLSS evaluation ([`record`]; 0: none yet) and
/// whether it was HDR.
static LAST_DLSS: AtomicU64 = AtomicU64::new(0);
static HDR: AtomicBool = AtomicBool::new(false);
/// Passes recorded since the last report; copies of the output made since
/// the start.
static PASSES: AtomicU64 = AtomicU64::new(0);
static MADE: AtomicU64 = AtomicU64::new(0);

fn give_up(why: String) {
    if GIVEN_UP.set(why.clone()).is_ok() {
        tracing::warn!("sharpening: NVIDIA Image Scaling given up for the run; DLSS's picture is not sharpened: {why}");
    }
}

/// `NISConfig` (`NIS_Config.h`), the shader's constants in their order
/// (read by the shader alone, from the bytes).
#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
struct Config {
    detect_ratio: f32,
    detect_thres: f32,
    min_contrast_ratio: f32,
    ratio_norm: f32,
    contrast_boost: f32,
    eps: f32,
    sharp_start_y: f32,
    sharp_scale_y: f32,
    sharp_strength_min: f32,
    sharp_strength_scale: f32,
    sharp_limit_min: f32,
    sharp_limit_scale: f32,
    scale: [f32; 2],
    dst_norm: [f32; 2],
    src_norm: [f32; 2],
    input_viewport: [u32; 4],
    output_viewport: [u32; 4],
    reserved: [f32; 2],
}

/// The constants' 32-bit values.
const CONSTANTS: u32 = (size_of::<Config>() / 4) as u32;
const _: () = assert!(CONSTANTS == 28);

/// `NVSharpenUpdateConfig` (`NIS_Config.h`) for the whole of a `width` x
/// `height` texture, sharpness `sharpness`, linear HDR (`hdr`) or SDR.
fn config(sharpness: f32, width: u32, height: u32, hdr: bool) -> Config {
    let slider = sharpness.clamp(0.0, 1.0) - 0.5;
    // Different scales below and above the middle: 0 sharpens nothing, 1
    // not too much.
    let (max_scale, min_scale, limit_scale) = if slider >= 0.0 { (1.25, 1.25, 1.25) } else { (1.75, 1.0, 1.0) };
    let (detect_thres, min_contrast, max_contrast, start_y, end_y) =
        if hdr { (32.0 / 1024.0, 1.5, 5.0, 0.3, 0.5) } else { (64.0 / 1024.0, 2.0, 10.0, 0.45, 0.9) };
    let (strength_min, strength_max, limit_min, limit_max) = if hdr {
        (
            (0.4 + slider * min_scale * 1.1f32).max(0.0),
            2.2 + slider * max_scale * 1.8,
            (0.10 + slider * limit_scale * 0.28f32).max(0.06),
            0.6 + slider * limit_scale * 0.6,
        )
    } else {
        (
            (0.4 + slider * min_scale * 1.2f32).max(0.0),
            1.6 + slider * max_scale * 1.8,
            (0.14 + slider * limit_scale * 0.32f32).max(0.1),
            0.5 + slider * limit_scale * 0.6,
        )
    };
    let norm = [1.0 / width.max(1) as f32, 1.0 / height.max(1) as f32];
    Config {
        detect_ratio: 2.0 * 1127.0 / 1024.0,
        detect_thres,
        min_contrast_ratio: min_contrast,
        ratio_norm: 1.0 / (max_contrast - min_contrast),
        contrast_boost: 1.0,
        eps: 1.0 / 255.0,
        sharp_start_y: start_y,
        sharp_scale_y: 1.0 / (end_y - start_y),
        sharp_strength_min: strength_min,
        sharp_strength_scale: strength_max - strength_min,
        sharp_limit_min: limit_min,
        sharp_limit_scale: limit_max - limit_min,
        scale: [1.0, 1.0],
        dst_norm: norm,
        src_norm: norm,
        input_viewport: [0, 0, width, height],
        output_viewport: [0, 0, width, height],
        reserved: [0.0; 2],
    }
}

/// The shader's source: NIS's options ahead of its main file, its header
/// in the place the main file includes it.
fn source(hdr: bool) -> String {
    let options = format!(
        "#define NIS_SCALER 0\n#define NIS_HDR_MODE {}\n#define NIS_CLAMP_OUTPUT {}\n#define NIS_BLOCK_WIDTH {BLOCK}\n\
         #define NIS_BLOCK_HEIGHT {BLOCK}\n#define NIS_THREAD_GROUP_SIZE {THREADS}\n",
        u8::from(hdr),
        u8::from(!hdr)
    );
    options + &NIS_MAIN.replacen("#include \"NIS_Scaler.h\"", NIS_SCALER, 1)
}

/// What the pass records with: the heap of its views, the root signature,
/// a pipeline for each mode (SDR, linear HDR; made at its first pass, None
/// if it could not be), and our texture.
struct Pass {
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
    root: ID3D12RootSignature,
    pipelines: [OnceLock<Option<ID3D12PipelineState>>; 2],
    copy: Mutex<Option<ID3D12Resource>>,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

/// The pass, once it is made, and who makes it.
struct Made {
    pass: OnceLock<Option<Pass>>,
    /// Held by a thread that makes the pass ahead or beside the game: one at a
    /// time, or both compile the same shader and one of the two is thrown away.
    making: Mutex<()>,
}

static PASS: Made = Made::new();

/// Pipelines begun, by all of the process.
#[cfg(test)]
static MAKES: AtomicU32 = AtomicU32::new(0);

pub(crate) fn prewarm(device: &ID3D12Device) -> windows::core::Result<()> {
    PASS.prewarm(device)
}

impl Made {
    const fn new() -> Made {
        Made { pass: OnceLock::new(), making: Mutex::new(()) }
    }

    /// Makes the pass with both pipelines; what is there already is kept. An
    /// error leaves the first use free to try again.
    fn prewarm(&self, device: &ID3D12Device) -> windows::core::Result<()> {
        let _making = self.making.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(reason) = crate::device::host_device_removed_reason(device) {
            return Err(reason.into());
        }
        crate::upscaler_prewarm::publish(&self.pass, || Pass::new(device).map(Some))?;
        if let Some(Some(pass)) = self.pass.get() {
            for hdr in [false, true] {
                crate::upscaler_prewarm::publish(&pass.pipelines[usize::from(hdr)], || pass.make(device, hdr).map(Some))?;
            }
        }
        Ok(())
    }

    /// Makes the pass with the pipeline of one mode. Whether both are there;
    /// nothing is made on a device that is lost.
    fn make_beside(&self, device: &ID3D12Device, hdr: bool) -> bool {
        let _making = self.making.lock().unwrap_or_else(|e| e.into_inner());
        crate::device::host_device_removed_reason(device).is_none()
            && self.pass(device).and_then(|pass| pass.pipeline(device, hdr)).is_some()
    }

    /// The pass and the pipeline of one mode for a list, whose thread makes what is
    /// missing: after whoever is at it already, so nothing is compiled twice and
    /// nothing is made on a device that is lost by then. No lock where both are there.
    fn ready(&self, device: &ID3D12Device, hdr: bool) -> Option<(&Pass, &ID3D12PipelineState)> {
        if !self.there(hdr) && !self.make_beside(device, hdr) {
            return None;
        }
        let pass = self.pass.get()?.as_ref()?;
        let pipeline = pass.pipelines[usize::from(hdr)].get()?.as_ref()?;
        Some((pass, pipeline))
    }

    fn pass(&self, device: &ID3D12Device) -> Option<&Pass> {
        self.pass
            .get_or_init(|| Pass::new(device).map_err(|e| give_up(format!("its heap or root signature ({e})"))).ok())
            .as_ref()
    }

    /// Whether the pipeline of a mode is there, or was given up with the pass.
    fn there(&self, hdr: bool) -> bool {
        match self.pass.get() {
            Some(Some(pass)) => pass.pipelines[usize::from(hdr)].get().is_some(),
            Some(None) => true,
            None => false,
        }
    }
}

/// Whether the recording thread may go on to the pass: the picture is not
/// sharpened while its pipeline is made beside the game (some 260 ms), nor on
/// a device that was lost before it was there.
fn may_record(device: &ID3D12Device, hdr: bool) -> bool {
    static MADE_ASIDE: [crate::upscaler_prewarm::Aside; 2] = [const { crate::upscaler_prewarm::Aside::new() }; 2];
    let there = PASS.there(hdr);
    if !there && crate::device::host_device_removed_reason(device).is_some() {
        return false;
    }
    let aside = crate::upscaler_prewarm::passes_aside();
    MADE_ASIDE[usize::from(hdr)].may_go_on(aside, there, "xiaohu-sharpen", move || {
        let Some(host) = crate::host::host() else { return };
        let started = std::time::Instant::now();
        let made = PASS.make_beside(&host.device, hdr);
        tracing::info!(
            made,
            hdr,
            ms = started.elapsed().as_millis() as u64,
            "sharpening made beside the game (XIAOHU_PASSES_ASIDE; without it in the frame that wants it)"
        );
    })
}

fn should_reclaim_idle(strength: f32, upscaler: u32) -> bool {
    strength <= 0.0 || !matches!(upscaler, crate::dlss::DLSS | crate::dlss::XESS)
}

/// Releases the full-resolution NIS copy texture (`Pool::Sharpen`) once
/// sharpening is turned off or neither DLSS nor XeSS, whose pictures it
/// sharpens, is active any more. `record` attaches
/// the texture to its recording command list via `list.keep(&copy)`, and
/// `host::retire_references` defers COM release past in-flight submissions.
pub(crate) fn reclaim_idle() {
    if !should_reclaim_idle(strength(), crate::dlss::upscaler()) {
        return;
    }
    let Some(pass) = PASS.pass.get().and_then(Option::as_ref) else {
        return;
    };
    let Ok(mut copy) = pass.copy.try_lock() else {
        return;
    };
    if let Some(tex) = copy.take() {
        drop(copy);
        crate::host::retire_references(vec![tex]);
    }
}

impl Pass {
    fn new(device: &ID3D12Device) -> windows::core::Result<Pass> {
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        let range = |kind, at| D3D12_DESCRIPTOR_RANGE {
            RangeType: kind,
            NumDescriptors: 1,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: at,
        };
        // t0, then u0.
        let ranges = [range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 0), range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 1)];
        let params = [
            crate::host::root_param_constants(0, CONSTANTS),
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: ranges.len() as u32,
                        pDescriptorRanges: ranges.as_ptr(),
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        // s0: NIS's `samplerLinearClamp`.
        let sampler = D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
            MaxLOD: f32::MAX,
            ShaderRegister: 0,
            RegisterSpace: 0,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            ..Default::default()
        };
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 1,
            pStaticSamplers: &sampler,
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        // SAFETY: the description points at the live parameters, ranges and
        // sampler; the blob's bytes are used before it is dropped; plain
        // heap creation and queries.
        unsafe {
            let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
            let blob = blob.ok_or_else(windows::core::Error::empty)?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes)?;
            let views: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: VIEWS,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })?;
            Ok(Pass {
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: device.GetDescriptorHandleIncrementSize(kind),
                views,
                next: AtomicU32::new(0),
                root,
                pipelines: [OnceLock::new(), OnceLock::new()],
                copy: Mutex::new(None),
            })
        }
    }

    /// The pipeline of the linear HDR mode (`hdr`) or the SDR one.
    fn pipeline(&self, device: &ID3D12Device, hdr: bool) -> Option<&ID3D12PipelineState> {
        self.pipelines[usize::from(hdr)]
            .get_or_init(|| {
                let made = self.make(device, hdr);
                made.map_err(|e| give_up(format!("its pipeline, HDR {hdr} ({e})"))).ok()
            })
            .as_ref()
    }

    fn make(&self, device: &ID3D12Device, hdr: bool) -> windows::core::Result<ID3D12PipelineState> {
        use windows::core::s;
        #[cfg(test)]
        MAKES.fetch_add(1, Relaxed);
        let code = crate::host::compile(&source(hdr), s!("main"), s!("cs_5_1"))?;
        // SAFETY: the description points at the live code and root
        // signature through the call.
        let _igc = crate::intelgen::igc_lock();
        unsafe {
            let made = device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&self.root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            });
            crate::host::own_pipeline(made, "NIS sharpening of DLSS's picture")
        }
    }

    /// Our texture for an output of `desc`: the one there is if it has the
    /// output's size and format, else a new one in the common layout.
    /// `written`: one that shaders can write too.
    fn copy(&self, device: &ID3D12Device, desc: &D3D12_RESOURCE_DESC, hdr: bool, written: bool) -> Option<ID3D12Resource> {
        let flags = if written { D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS } else { D3D12_RESOURCE_FLAG_NONE };
        let mut copy = self.copy.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = copy.as_ref() {
            // SAFETY: a live resource.
            let d = unsafe { c.GetDesc() };
            if (d.Width, d.Height, d.Format) == (desc.Width, desc.Height, desc.Format) && d.Flags.0 & flags.0 == flags.0 {
                return Some(c.clone());
            }
        }
        if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || desc.DepthOrArraySize != 1 || desc.SampleDesc.Count != 1 {
            give_up(format!("the output is no plain 2D texture ({desc:?})"));
            return None;
        }
        if !usable(device, desc.Format) {
            give_up(format!("the output's format {} cannot be sampled and stored by shaders on this host", desc.Format.0));
            return None;
        }
        // Not given up for one moment without memory (a new resolution, a save
        // that loads): the picture goes unsharpened and it is tried again.
        static FAILED: crate::later::Later = crate::later::Later::new();
        let frame = crate::frame::current();
        if FAILED.waits(frame) {
            return None;
        }
        // The one of the old size goes first (the lists that use it keep it).
        *copy = None;
        let made_desc = D3D12_RESOURCE_DESC {
            MipLevels: 1,
            Alignment: 0,
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: flags,
            ..*desc
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a texture; the common state is the
        // common layout.
        let result = unsafe {
            device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &made_desc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut made,
            )
        };
        let made = match (result, made) {
            (Ok(()), Some(t)) => t,
            (result, _) => {
                if FAILED.failed(frame) {
                    tracing::warn!(
                        "sharpening: no copy of the output ({}x{}, format {}: {result:?}); DLSS's picture is not sharpened \
                         until there is one",
                        desc.Width,
                        desc.Height,
                        desc.Format.0
                    );
                }
                return None;
            }
        };
        FAILED.made();
        crate::hostmem::committed(crate::hostmem::Pool::Sharpen, &heap, &made);
        crate::residency::set_resource(device, &made, crate::residency::Priority::Critical);
        MADE.fetch_add(1, Relaxed);
        tracing::info!(
            size = format_args!("{}x{}", desc.Width, desc.Height),
            format = desc.Format.0,
            mode = if hdr { "linear HDR" } else { "SDR" },
            strength = strength(),
            "sharpening: NVIDIA Image Scaling on DLSS's picture; a copy of the output made for its size and format"
        );
        *copy = Some(made.clone());
        Some(made)
    }
}

/// Whether shaders on the host can sample `format` and store to it through
/// a typed unordered access view.
pub(crate) fn usable(device: &ID3D12Device, format: DXGI_FORMAT) -> bool {
    let mut support = D3D12_FEATURE_DATA_FORMAT_SUPPORT { Format: format, ..Default::default() };
    // SAFETY: a plain query into a struct of its size.
    let asked = unsafe {
        device.CheckFeatureSupport(D3D12_FEATURE_FORMAT_SUPPORT, (&raw mut support).cast(), size_of_val(&support) as u32)
    };
    asked.is_ok()
        && support.Support1.0 & D3D12_FORMAT_SUPPORT1_SHADER_SAMPLE.0 != 0
        && support.Support1.0 & D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW.0 != 0
        && support.Support2.0 & D3D12_FORMAT_SUPPORT2_UAV_TYPED_STORE.0 != 0
}

/// `XIAOHU_SHARPEN_DIRECT` (off): DLSS writes our texture, not the title's
/// output (module comment).
pub(crate) static DIRECT: crate::twin_late::Live = crate::twin_late::Live::new();

/// Our texture, in the layout for DLSS to write, and what the pass behind it
/// needs: it is certain to be recorded ([`Direct::record`]).
pub(crate) struct Direct {
    copy: ID3D12Resource,
    pipeline: ID3D12PipelineState,
    strength: f32,
}

/// Whether a picture of `upscale` pixels is the whole of an output of `desc`.
fn fills(desc: &D3D12_RESOURCE_DESC, upscale: [u32; 2]) -> bool {
    upscale[0] != 0 && upscale[1] != 0 && desc.Width == u64::from(upscale[0]) && desc.Height == upscale[1]
}

/// Our texture for DLSS to write its picture of `upscale` pixels to in place
/// of `output`, the host texture of the title's output. None: DLSS writes the
/// output, and [`record`] follows.
pub(crate) fn prepare(list: &HostList, output: *mut c_void, upscale: [u32; 2], hdr: bool) -> Option<Direct> {
    DIRECT.init(
        "XIAOHU_SHARPEN_DIRECT",
        "VICTORY_SHARPEN_DIRECT",
        "DLSS's picture goes to the sharpening pass without a copy",
    );
    let strength = strength();
    if !DIRECT.on()
        || strength <= 0.0
        || GIVEN_UP.get().is_some()
        || crate::stabilise::mode() != crate::stabilise::Mode::Off
        || crate::refl_record::wants()
    {
        return None;
    }
    // SAFETY: as in [`record`].
    let output = unsafe { ID3D12Resource::from_raw_borrowed(&output) }?;
    let host = crate::host::host()?;
    let pass = PASS.pass(&host.device)?;
    let pipeline = pass.pipeline(&host.device, hdr)?.clone();
    // SAFETY: a live resource.
    let desc = unsafe { output.GetDesc() };
    if !fills(&desc, upscale) {
        return None;
    }
    let copy = pass.copy(&host.device, &desc, hdr, true)?;
    list.keep(&copy);
    crate::indirect_coalesce::flush(list);
    list.leave_mesh();
    crate::barriers::record_textures(&list.list, &[written_by_dlss(&copy)[0]]);
    crate::barriers::drop_covered::opaque(list);
    crate::barriers::dirty_stages::mark_all(list);
    crate::live_words::small_did();
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| tracing::info!("sharpening: DLSS writes its texture itself, no copy (XIAOHU_SHARPEN_DIRECT)"));
    Some(Direct { copy, pipeline, strength })
}

/// The barriers around DLSS's writing of our texture. (Which stages NGX uses
/// is its own affair.)
fn written_by_dlss(copy: &ID3D12Resource) -> [crate::barriers::Texture; 2] {
    let [mut there, mut back] = crate::barriers::around(copy, FIRST, LAYOUT_COMMON, ACCESS_UNORDERED_ACCESS);
    there.sync[1] = SYNC_ALL;
    back.sync[0] = SYNC_ALL;
    [there, back]
}

impl Direct {
    /// The host texture DLSS is to write.
    pub(crate) fn target(&self) -> *mut c_void {
        self.copy.as_raw()
    }

    /// DLSS recorded nothing: our texture goes back to its layout.
    pub(crate) fn leave(self, list: &HostList) {
        crate::barriers::record_textures(&list.list, &[written_by_dlss(&self.copy)[1]]);
        crate::barriers::drop_covered::opaque(list);
    }

    /// DLSS's evaluation was recorded: the pass from our texture into
    /// `output` ([`record`]).
    pub(crate) fn record(self, list: &HostList, state: &mut crate::draw::State, output: *mut c_void, hdr: bool) {
        LAST_DLSS.store(crate::frame::current().max(1), Relaxed);
        HDR.store(hdr, Relaxed);
        // SAFETY: as in [`record`].
        let output = unsafe { ID3D12Resource::from_raw_borrowed(&output) };
        let (Some(output), Some(host)) = (output, crate::host::host()) else { return self.leave(list) };
        let Some(pass) = PASS.pass(&host.device) else { return self.leave(list) };
        let ours = Ours { texture: &self.copy, written: true };
        sharpen(list, state, pass, &host.device, &self.pipeline, ours, output, (self.strength, hdr));
    }
}

/// Our texture ahead of the pass: `written` by DLSS, or yet to be given a copy
/// of the output.
struct Ours<'a> {
    texture: &'a ID3D12Resource,
    written: bool,
}

/// A DLSS evaluation was recorded into `list` (`crate::dlss` `dispatch`),
/// writing `output` (the host texture of the title's output) in linear HDR
/// (`hdr`, the context's FFX_HDR) or not: where a strength is asked, the
/// pass is recorded behind it (module comment), and the title's state is
/// set again by its next draw or dispatch.
pub(crate) fn record(list: &HostList, state: &mut crate::draw::State, output: *mut c_void, hdr: bool) {
    LAST_DLSS.store(crate::frame::current().max(1), Relaxed);
    HDR.store(hdr, Relaxed);
    let strength = strength();
    if strength <= 0.0 || GIVEN_UP.get().is_some() {
        return;
    }
    // SAFETY: the host texture of the title's output, alive while the
    // title's resource is, through this call.
    let Some(output) = (unsafe { ID3D12Resource::from_raw_borrowed(&output) }) else { return };
    let Some(host) = crate::host::host() else { return };
    if !may_record(&host.device, hdr) {
        return;
    }
    let Some((pass, pipeline)) = PASS.ready(&host.device, hdr) else { return };
    // SAFETY: a live resource.
    let desc = unsafe { output.GetDesc() };
    let Some(copy) = pass.copy(&host.device, &desc, hdr, false) else { return };
    if desc.Width == 0 || desc.Height == 0 {
        return;
    }
    list.keep(&copy);
    let ours = Ours { texture: &copy, written: false };
    sharpen(list, state, pass, &host.device, pipeline, ours, output, (strength, hdr));
}

/// The pass from `ours` into `output`, of a size other than 0.
#[allow(clippy::too_many_arguments)]
fn sharpen(
    list: &HostList,
    state: &mut crate::draw::State,
    pass: &Pass,
    device: &ID3D12Device,
    pipeline: &ID3D12PipelineState,
    Ours { texture: copy, written }: Ours<'_>,
    output: &ID3D12Resource,
    (strength, hdr): (f32, bool),
) {
    // SAFETY: a live resource.
    let desc = unsafe { output.GetDesc() };
    let (width, height) = (desc.Width as u32, desc.Height);
    let constants = config(strength, width, height, hdr);
    let slot = pass.next.fetch_add(1, Relaxed) % (VIEWS / 2) * 2;
    let cpu = |at: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: pass.cpu + ((slot + at) * pass.step) as usize };
    let read = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: desc.Format,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
        },
    };
    let write = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: desc.Format,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 } },
    };
    let location = |texture: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: a borrowed pointer the location never releases.
        pResource: unsafe { std::mem::transmute_copy(texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
    };
    let [output_there, output_back] = crate::barriers::around(output, FIRST, LAYOUT_UNORDERED_ACCESS, ACCESS_COPY_SOURCE);
    let [copy_there, copy_back] = crate::barriers::around(copy, FIRST, LAYOUT_COMMON, ACCESS_COPY_DEST);
    crate::cardzones::own(list, "layer: NIS sharpening of DLSS's picture");
    list.leave_mesh();
    #[cfg(feature = "diagnostics")]
    list.note_op(|| "NIS sharpening (ours): DLSS's output copied, sharpened back into it".to_owned());
    #[cfg(not(feature = "diagnostics"))]
    list.note_own("layer: NIS sharpening (copy, then compute)");
    let l = &list.list;
    crate::indirect_coalesce::flush(list);
    crate::barriers::drop_covered::opaque(list);
    crate::barriers::dirty_stages::mark_all(list);
    // SAFETY: an open list; slots of our heap; the output, live, and our
    // texture, which the list keeps; our heap, root signature and pipeline,
    // live as long as the process; constants of the root signature's count.
    unsafe {
        device.CreateShaderResourceView(copy, Some(&read), cpu(0));
        crate::shows::wrote(cpu(0), Some(copy), "as NIS's view of its copy of the upscaled picture");
        device.CreateUnorderedAccessView(output, None::<&ID3D12Resource>, Some(&write), cpu(1));
        crate::shows::wrote(cpu(1), Some(output), "as NIS's view of the upscaled picture");
        if written {
            crate::barriers::record_textures(l, &[written_by_dlss(copy)[1]]);
        } else {
            crate::barriers::record_textures(l, &[output_there, copy_there]);
            l.CopyTextureRegion(&location(copy), 0, 0, 0, &location(output), None);
            crate::barriers::record_textures(l, &[output_back, copy_back]);
        }
        l.SetDescriptorHeaps(&[Some(pass.views.clone())]);
        l.SetComputeRootSignature(&pass.root);
        l.SetPipelineState(pipeline);
        l.SetComputeRoot32BitConstants(0, CONSTANTS, (&raw const constants).cast(), 0);
        l.SetComputeRootDescriptorTable(1, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: pass.gpu + u64::from(slot * pass.step) });
        l.Dispatch(width.div_ceil(BLOCK), height.div_ceil(BLOCK), 1);
    }
    state.after_foreign(list);
    PASSES.fetch_add(1, Relaxed);
}

/// For the settings menu: which sharpener runs, or why none.
pub fn status() -> String {
    if strength() <= 0.0 {
        return xiaohu_core::i18n::text("status.sharpen_off").to_owned();
    }
    if let Some(why) = GIVEN_UP.get() {
        return xiaohu_core::i18n::format("status.sharpen_nis_failed", &[why]);
    }
    match crate::dlss::upscaler() {
        crate::dlss::DLSS | crate::dlss::XESS if LAST_DLSS.load(Relaxed) != 0 => {
            let mode = if HDR.load(Relaxed) {
                xiaohu_core::i18n::text("status.sharpen_mode_hdr")
            } else {
                "SDR"
            };
            xiaohu_core::i18n::format("status.sharpen_nis_mode", &[&mode])
        }
        crate::dlss::DLSS | crate::dlss::XESS => xiaohu_core::i18n::text("status.sharpen_nis").to_owned(),
        crate::dlss::FSR => xiaohu_core::i18n::text("status.sharpen_fsr").to_owned(),
        _ => xiaohu_core::i18n::text("status.sharpen_title_unsupported").to_owned(),
    }
}

/// The report's line (diagnostics builds), once DLSS has evaluated.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    if LAST_DLSS.load(Relaxed) == 0 {
        return;
    }
    tracing::debug!(
        "  sharpening (NIS on DLSS's picture) per frame: {:.2} passes; strength {:.2}; since the start {} copies of the \
         output made{}",
        PASSES.swap(0, Relaxed) as f64 / frames,
        strength(),
        MADE.load(Relaxed),
        GIVEN_UP.get().map_or(String::new(), |why| format!("; given up: {why}")),
    );
}

#[cfg(test)]
mod tests {
    use windows::core::s;

    use super::*;

    /// A device two threads of a test use at once.
    struct Shared(ID3D12Device);

    // SAFETY: D3D12 devices are free-threaded.
    unsafe impl Sync for Shared {}

    impl Shared {
        fn device(&self) -> &ID3D12Device {
            &self.0
        }
    }

    #[test]
    fn made_ahead_and_beside_the_game_at_once_each_pipeline_is_made_once() {
        // Declared first, so dropped last: after the device and all made on it.
        let _warp_lock = crate::warp_test_lock();
        let Some(device) = crate::stabilise::tests::device() else {
            eprintln!("skipped: no D3D12 device, not even the software one");
            return;
        };
        let shared = Shared(device);
        let made = Made::new();
        let together = std::sync::Barrier::new(3);
        let before = MAKES.load(Relaxed);
        std::thread::scope(|threads| {
            threads.spawn(|| {
                together.wait();
                made.prewarm(shared.device()).expect("made while the world loads");
            });
            for hdr in [false, true] {
                let (shared, made, together) = (&shared, &made, &together);
                threads.spawn(move || {
                    together.wait();
                    // (As the game's own thread does with `XIAOHU_PASSES_ASIDE=0`, and as the one beside it does.)
                    if hdr {
                        assert!(made.ready(shared.device(), hdr).is_some());
                    } else {
                        assert!(made.make_beside(shared.device(), hdr));
                    }
                });
            }
        });
        assert!(made.there(false) && made.there(true));
        assert_eq!(MAKES.load(Relaxed) - before, 2, "one for each mode");
    }

    #[test]
    fn nothing_is_made_on_a_lost_device() {
        // It answers why it was removed and ends the test at any other call.
        let lost = crate::upscaler_prewarm::tests::lost_device();
        let made = Made::new();
        for hdr in [false, true] {
            assert!(!made.make_beside(&lost, hdr));
            assert!(made.ready(&lost, hdr).is_none());
        }
        assert!(made.prewarm(&lost).is_err());
        assert!(made.pass.get().is_none(), "nor given up: the run ends with the device");
        assert!(GIVEN_UP.get().is_none());
    }

    #[test]
    fn parse_victory_nis_sharpen_values() {
        assert_eq!(parse_strength(None), 0.0);
        assert_eq!(parse_strength(Some("")), 0.0);
        assert_eq!(parse_strength(Some("0")), 0.0);
        assert_eq!(parse_strength(Some("off")), 0.0);
        assert_eq!(parse_strength(Some("FALSE")), 0.0);
        assert_eq!(parse_strength(Some("-0.5")), 0.0);
        assert_eq!(parse_strength(Some("NaN")), 0.0);
        assert_eq!(parse_strength(Some("inf")), 0.0);
        assert!((parse_strength(Some("0.35")) - 0.35).abs() < 1e-6);
        assert_eq!(parse_strength(Some("1.0")), 1.0);
        assert_eq!(parse_strength(Some("2.0")), 1.0);
    }

    #[test]
    fn dlss_writes_our_texture_only_where_its_picture_fills_the_output() {
        let desc = D3D12_RESOURCE_DESC { Width: 1920, Height: 1080, ..Default::default() };
        assert!(fills(&desc, [1920, 1080]));
        assert!(!fills(&desc, [1920, 1072]) && !fills(&desc, [1280, 1080]) && !fills(&desc, [0, 0]));
        assert!(!fills(&D3D12_RESOURCE_DESC::default(), [0, 0]));
    }

    #[test]
    fn config_hdr_vs_sdr_and_zero_dim_guard() {
        let hdr_cfg = config(0.5, 2560, 1440, true);
        let sdr_cfg = config(0.5, 2560, 1440, false);
        assert!((hdr_cfg.detect_thres - 32.0 / 1024.0).abs() < 1e-6);
        assert!((sdr_cfg.detect_thres - 64.0 / 1024.0).abs() < 1e-6);
        assert!(hdr_cfg.sharp_strength_scale > sdr_cfg.sharp_strength_scale);
        let zero = config(0.5, 0, 0, false);
        assert!(zero.src_norm[0].is_finite() && zero.dst_norm[1].is_finite());
    }

    const FP16_MAX: f32 = 65504.0;
    const HDR_COMPRESSION_FACTOR: f32 = 0.282_842_712;

    fn scaler_source(hdr: bool) -> String {
        let options = format!(
            "#define NIS_SCALER 1\n#define NIS_HDR_MODE {}\n#define NIS_CLAMP_OUTPUT {}\n",
            u8::from(hdr),
            u8::from(!hdr)
        );
        options + &NIS_MAIN.replacen("#include \"NIS_Scaler.h\"", NIS_SCALER, 1)
    }

    fn sanitize_finite_non_neg(v: f32) -> f32 {
        if v.is_finite() { v.clamp(0.0, FP16_MAX) } else { 0.0 }
    }

    fn sanitize_finite_linear(v: f32) -> f32 {
        if v.is_finite() { v.clamp(-FP16_MAX, FP16_MAX) } else { 0.0 }
    }

    fn sanitize_finite_gain(v: f32) -> f32 {
        if v.is_finite() { v.max(0.0) } else { 1.0 }
    }

    fn sanitize_linear_rgb(rgb: [f32; 3]) -> [f32; 3] {
        rgb.map(sanitize_finite_linear)
    }

    fn scale_and_clamp_linear_rgb(rgb: [f32; 3], corr: f32) -> [f32; 3] {
        let gain = sanitize_finite_gain(corr);
        sanitize_linear_rgb(rgb.map(|c| c * gain))
    }

    fn get_y_linear(rgb: [f32; 3]) -> f32 {
        0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2]
    }

    fn get_y_linear_hdr(rgb: [f32; 3]) -> f32 {
        let safe = sanitize_linear_rgb(rgb);
        get_y_linear(safe).max(0.0).sqrt() * HDR_COMPRESSION_FACTOR
    }

    fn nvsharpen_linear_hdr(rgb: [f32; 3], old_y: f32, usm_y: f32) -> ([f32; 3], f32) {
        let safe = sanitize_linear_rgb(rgb);
        let k_eps = 1e-4 * HDR_COMPRESSION_FACTOR * HDR_COMPRESSION_FACTOR;
        let new_y = sanitize_finite_non_neg(old_y + usm_y);
        let old_y = sanitize_finite_non_neg(old_y);
        let corr = (new_y * new_y + k_eps) / (old_y * old_y + k_eps);
        (scale_and_clamp_linear_rgb(safe, corr), corr)
    }

    fn nvscaler_linear_hdr(rgb: [f32; 3], op_y: f32) -> ([f32; 3], f32) {
        let safe = sanitize_linear_rgb(rgb);
        let k_eps = 1e-4;
        let k_norm = 1.0 / HDR_COMPRESSION_FACTOR;
        let op_yn = sanitize_finite_non_neg(op_y) * k_norm;
        let corr = (op_yn * op_yn + k_eps) / (get_y_linear(safe).max(0.0) + k_eps);
        (scale_and_clamp_linear_rgb(safe, corr), corr)
    }

    fn section_between<'a>(text: &'a str, start: &str, end: &str) -> &'a str {
        let (_, tail) = text.split_once(start).unwrap_or_else(|| panic!("missing start: {start}"));
        let (body, _) = tail.split_once(end).unwrap_or_else(|| panic!("missing end: {end}"));
        body
    }

    #[test]
    fn nis_variants_compile_in_sdr_and_linear_hdr_modes() {
        use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
        use windows::Win32::Graphics::Direct3D::ID3DBlob;

        for (name, src) in [
            ("NVSharpen SDR", source(false)),
            ("NVSharpen linear HDR", source(true)),
            ("NVScaler SDR", scaler_source(false)),
            ("NVScaler linear HDR", scaler_source(true)),
        ] {
            let bytecode = crate::host::compile(&src, s!("main"), s!("cs_5_1"))
                .unwrap_or_else(|e| panic!("{name} failed to compile: {e}"));
            assert!(!bytecode.is_empty(), "{name} produced empty DXBC");

            let mut code: Option<ID3DBlob> = None;
            let mut warnings: Option<ID3DBlob> = None;
            // SAFETY: valid HLSL source and entry/target strings live through the call.
            unsafe {
                D3DCompile(
                    src.as_ptr().cast(),
                    src.len(),
                    s!("xiaohu"),
                    None,
                    None,
                    s!("main"),
                    s!("cs_5_1"),
                    0,
                    0,
                    &mut code,
                    Some(&mut warnings),
                )
            }
            .unwrap_or_else(|e| panic!("{name} D3DCompile failed: {e}"));
            if let Some(blob) = warnings {
                // SAFETY: valid non-null pointer for the blob's reported byte length.
                let msg = unsafe {
                    std::slice::from_raw_parts(
                        blob.GetBufferPointer().cast::<u8>(),
                        blob.GetBufferSize(),
                    )
                };
                let text = String::from_utf8_lossy(msg);
                let text = text.trim_matches([' ', '\t', '\r', '\n', '\0']);
                assert!(
                    !text.contains("X3577"),
                    "{name} emitted X3577 (elided isnan) warning: {text}"
                );
                for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
                    assert!(
                        line.contains("warning X4000") && line.contains("GetEdgeMap"),
                        "{name} emitted unexpected D3DCompile warning: {line}"
                    );
                }
            }
        }
    }

    #[test]
    fn nis_linear_hdr_shader_source_contract() {
        assert!(source(false).starts_with(
            "#define NIS_SCALER 0\n#define NIS_HDR_MODE 0\n#define NIS_CLAMP_OUTPUT 1\n"
        ));
        assert!(source(true).starts_with(
            "#define NIS_SCALER 0\n#define NIS_HDR_MODE 1\n#define NIS_CLAMP_OUTPUT 0\n"
        ));

        let is_finite = section_between(NIS_SCALER, "NVB isFiniteNVF(NVF v)", "NVF sanitizeFiniteNonNeg");
        assert!(is_finite.contains("0x7f800000u"));
        assert!(is_finite.contains("!isnan(v) && !isinf(v)"));

        let sanitize_linear =
            section_between(NIS_SCALER, "NVF sanitizeFiniteLinear(NVF v)", "NVF sanitizeFiniteGain");
        assert!(sanitize_linear.contains("isFiniteNVF(v)"));
        assert!(sanitize_linear.contains("-65504.0f"));
        assert!(sanitize_linear.contains("65504.0f"));

        let sanitize_rgb = section_between(
            NIS_SCALER,
            "NVF3 sanitizeLinearRGB(NVF3 rgba)",
            "NVF3 scaleAndClampLinearRGB",
        );
        assert!(sanitize_rgb.contains("sanitizeFiniteLinear("));
        assert!(!sanitize_rgb.contains("sanitizeFiniteNonNeg("));

        let scale_clamp = section_between(
            NIS_SCALER,
            "NVF3 scaleAndClampLinearRGB(NVF3 rgba, NVF corr)",
            "NVF getY(NVF3 rgba)",
        );
        assert!(scale_clamp.contains("sanitizeLinearRGB(rgba * sanitizeFiniteGain(corr))"));
        assert!(!scale_clamp.contains("NVF3(0.0f, 0.0f, 0.0f)"));

        let get_y = section_between(NIS_SCALER, "NVF getY(NVF3 rgba)", "NVF getYLinear(NVF3 rgba)");
        let get_y_hdr = section_between(get_y, "#elif NIS_HDR_MODE == NIS_HDR_MODE_LINEAR", "#else");
        assert!(get_y_hdr.contains("rgba = sanitizeLinearRGB(rgba);"));
        assert!(get_y_hdr.contains("sqrt(max("));

        let nvscaler = section_between(NIS_SCALER, "void NVScaler(", "void NVSharpen(");
        let nvscaler_hdr =
            section_between(nvscaler, "#if NIS_HDR_MODE == NIS_HDR_MODE_LINEAR", "#else");
        assert!(nvscaler_hdr.contains("op.xyz = sanitizeLinearRGB(op.xyz);"));
        assert!(nvscaler_hdr.contains("scaleAndClampLinearRGB(op.xyz, corr);"));
        assert!(!nvscaler_hdr.contains("4.0f"));

        let (_, nvsharpen) = NIS_SCALER.split_once("void NVSharpen(").expect("NVSharpen present");
        let nvsharpen_hdr =
            section_between(nvsharpen, "#if NIS_HDR_MODE == NIS_HDR_MODE_LINEAR", "#else");
        assert!(nvsharpen_hdr.contains("op.xyz = sanitizeLinearRGB(op.xyz);"));
        assert!(nvsharpen_hdr.contains("scaleAndClampLinearRGB(op.xyz, corr);"));
        assert!(!nvsharpen_hdr.contains("4.0f"));
    }

    #[test]
    fn preserves_negative_linear_rgb_and_unclamped_hdr_gain_while_sanitizing_nonfinite() {
        // Negative wide-gamut / TAA ringing channels retain their sign in RGB and luma weighting.
        let negative_channel = [-0.25, 0.5, 0.1];
        assert_eq!(sanitize_linear_rgb(negative_channel), negative_channel);
        let expected_y = (0.2126 * -0.25_f32 + 0.7152 * 0.5 + 0.0722 * 0.1).sqrt()
            * HDR_COMPRESSION_FACTOR;
        assert!((get_y_linear_hdr(negative_channel) - expected_y).abs() < 1e-6);

        // Net-negative luminance clamps only inside sqrt() without zeroing the RGB channels.
        let net_negative = [-0.5, 0.05, 0.0];
        assert_eq!(sanitize_linear_rgb(net_negative), net_negative);
        assert_eq!(get_y_linear_hdr(net_negative), 0.0);
        let (scaled_neg, _) = nvsharpen_linear_hdr(net_negative, 0.0, 0.25);
        assert!(scaled_neg[0] < -0.5, "negative channel lost its sign: {scaled_neg:?}");
        assert!(scaled_neg.iter().all(|c| c.is_finite() && (-FP16_MAX..=FP16_MAX).contains(c)));

        // Dim pixel next to bright edge legitimately needs corr > 4.0.
        let dim_rgb = [0.001, 0.001, 0.001];
        let old_y = get_y_linear_hdr(dim_rgb);
        let target_y = get_y_linear_hdr([1.0, 1.0, 1.0]);
        let (sharpened, sharpen_corr) = nvsharpen_linear_hdr(dim_rgb, old_y, target_y - old_y);
        assert!(sharpen_corr > 4.0, "expected corr > 4.0, got {sharpen_corr}");
        assert!(sharpened[0] > 0.5, "expected unclipped HDR boost, got {sharpened:?}");

        let (scaled, scaler_corr) = nvscaler_linear_hdr(dim_rgb, target_y);
        assert!(scaler_corr > 4.0, "expected scaler corr > 4.0, got {scaler_corr}");
        assert!(scaled[0] > 0.5, "expected unclipped NVScaler boost, got {scaled:?}");

        // Non-finite inputs become 0.0, and huge finite values clamp within [-65504, 65504].
        assert_eq!(sanitize_linear_rgb([f32::NAN, f32::INFINITY, f32::NEG_INFINITY]), [0.0; 3]);
        assert_eq!(
            sanitize_linear_rgb([100_000.0, -100_000.0, 12.5]),
            [FP16_MAX, -FP16_MAX, 12.5]
        );
        let (clamped, _) = nvsharpen_linear_hdr([100.0, -100.0, 1.0], old_y, target_y - old_y);
        assert_eq!(clamped[0], FP16_MAX);
        assert_eq!(clamped[1], -FP16_MAX);
        assert!((clamped[2] - sharpen_corr).abs() < 1e-2);

        let (nonfinite_sharpen, _) =
            nvsharpen_linear_hdr([f32::NAN, -0.25, f32::INFINITY], f32::NAN, f32::NEG_INFINITY);
        assert_eq!(nonfinite_sharpen, [0.0, -0.25, 0.0]);
        let (nonfinite_scaler, _) =
            nvscaler_linear_hdr([f32::NEG_INFINITY, 0.5, f32::NAN], f32::NAN);
        assert!(nonfinite_scaler.iter().all(|c| c.is_finite()));
        assert_eq!(nonfinite_scaler[0], 0.0);
        assert_eq!(nonfinite_scaler[2], 0.0);
    }

    fn f32_to_f16(v: f32) -> u16 {
        let bits = v.to_bits();
        let sign = ((bits >> 16) & 0x8000) as u16;
        let exp = ((bits >> 23) & 0xFF) as i32;
        let mant = bits & 0x007F_FFFF;
        if exp == 0xFF {
            return if mant == 0 { sign | 0x7C00 } else { sign | 0x7E00 };
        }
        let unbiased = exp - 127;
        if unbiased > 15 {
            return sign | 0x7C00;
        }
        if unbiased < -24 {
            return sign;
        }
        if unbiased < -14 {
            let sig = 0x0080_0000 | mant;
            let shift = (-1 - unbiased) as u32;
            let halfway = 1u32 << (shift - 1);
            let rem = sig & ((1u32 << shift) - 1);
            let mut h = (sig >> shift) as u16;
            if rem > halfway || (rem == halfway && (h & 1) != 0) {
                h += 1;
            }
            return sign | h;
        }
        let mut he = (unbiased + 15) as u16;
        let halfway = 1u32 << 12;
        let rem = mant & 0x1FFF;
        let mut hm = (mant >> 13) as u16;
        if rem > halfway || (rem == halfway && (hm & 1) != 0) {
            hm += 1;
            if hm == 0x0400 {
                hm = 0;
                he += 1;
            }
        }
        if he >= 31 { sign | 0x7C00 } else { sign | (he << 10) | hm }
    }

    fn f16_to_f32(bits: u16) -> f32 {
        let sign = u32::from(bits & 0x8000) << 16;
        let exp = (bits >> 10) & 0x1F;
        let mant = u32::from(bits & 0x03FF);
        if exp == 0 {
            if mant == 0 {
                return f32::from_bits(sign);
            }
            let mut m = mant;
            let mut e = 113u32;
            while (m & 0x0400) == 0 {
                m <<= 1;
                e -= 1;
            }
            return f32::from_bits(sign | (e << 23) | ((m & 0x03FF) << 13));
        }
        if exp == 31 {
            return if mant == 0 {
                f32::from_bits(sign | 0x7F80_0000)
            } else {
                f32::from_bits(sign | 0x7FC0_0000 | (mant << 13))
            };
        }
        let e = u32::from(exp) + 112;
        f32::from_bits(sign | (e << 23) | (mant << 13))
    }

    #[test]
    fn f16_roundtrip_and_nonfinite_encoding() {
        assert_eq!(f32_to_f16(0.0), 0x0000);
        assert_eq!(f32_to_f16(-0.0), 0x8000);
        assert_eq!(f32_to_f16(1.0), 0x3C00);
        assert_eq!(f32_to_f16(-0.25), 0xB400);
        assert_eq!(f32_to_f16(20.0), 0x4D00);
        assert_eq!(f32_to_f16(65504.0), 0x7BFF);
        assert_eq!(f32_to_f16(-65504.0), 0xFBFF);
        assert_eq!(f32_to_f16(f32::INFINITY), 0x7C00);
        assert_eq!(f32_to_f16(f32::NEG_INFINITY), 0xFC00);
        assert_eq!(f32_to_f16(f32::NAN), 0x7E00);

        assert_eq!(f16_to_f32(0x3C00), 1.0);
        assert_eq!(f16_to_f32(0xB400), -0.25);
        assert_eq!(f16_to_f32(0x4D00), 20.0);
        assert_eq!(f16_to_f32(0x7BFF), 65504.0);
        assert_eq!(f16_to_f32(0xFBFF), -65504.0);
        assert_eq!(f16_to_f32(0x0001), 2.0f32.powi(-24));
        assert!(f16_to_f32(0x7E00).is_nan());
        assert_eq!(f16_to_f32(0x7C00), f32::INFINITY);
        assert_eq!(f16_to_f32(0xFC00), f32::NEG_INFINITY);
    }

    /// Executes `NIS_Main.hlsl` (`NIS_SCALER=0`, `NIS_HDR_MODE=1`, `cs_5_1`) on a real
    /// D3D12 hardware GPU with D3D12 Debug Layer + GPU-Based Validation enabled, verifying
    /// readback pixel values across:
    /// 1. Dark pixel beside bright HDR edge (`0.02` vs `20.0`) + dim peak reaching `corr > 4.0`.
    /// 2. Valid negative linear RGB channels (preserving `< 0.0` sign, including net-negative luma).
    /// 3. Non-finite `f16` inputs (`NaN`/`±Inf`) sanitized cleanly with zero neighbor bleed and
    ///    `[-65504, 65504]` FP16 range bounds preserved.
    #[test]
    #[ignore = "requires D3D12 hardware GPU with Graphics Tools (Debug Layer + GBV)"]
    fn nis_linear_hdr_executes_on_d3d12_hardware_with_debug_layer_and_gbv() {
        use std::mem::ManuallyDrop;

        use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::*;
        use windows::Win32::Graphics::Dxgi::{
            CreateDXGIFactory2, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_CREATE_FACTORY_FLAGS,
            DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE, IDXGIAdapter1, IDXGIFactory6,
        };
        use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
        use windows::core::Interface;

        const W: u32 = 32;
        const H: u32 = 32;

        // SAFETY: self-contained D3D12 test setup, sync wait, and mapped readback within footprint bounds.
        unsafe {
            let mut debug: Option<ID3D12Debug> = None;
            D3D12GetDebugInterface(&mut debug).expect("D3D12GetDebugInterface (enable Windows Graphics Tools)");
            let debug = debug.expect("ID3D12Debug");
            debug.EnableDebugLayer();
            let debug1: ID3D12Debug1 = debug.cast().expect("ID3D12Debug1 for GBV");
            debug1.SetEnableGPUBasedValidation(true);

            let factory: IDXGIFactory6 =
                CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).expect("CreateDXGIFactory2");
            let mut device: Option<ID3D12Device> = None;
            let mut selected_name = String::new();
            let mut idx = 0u32;
            while let Ok(adapter) =
                factory.EnumAdapterByGpuPreference::<IDXGIAdapter1>(idx, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)
            {
                idx += 1;
                let desc = adapter.GetDesc1().expect("adapter GetDesc1");
                if (desc.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32)) != 0 {
                    continue;
                }
                let mut candidate: Option<ID3D12Device> = None;
                if D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut candidate).is_ok()
                    && let Some(dev) = candidate
                {
                    let end = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
                    selected_name = String::from_utf16_lossy(&desc.Description[..end]);
                    eprintln!(
                        "D3D12 hardware adapter: {selected_name} (vendor={:#06x}, device={:#06x}, vram={} MiB)",
                        desc.VendorId,
                        desc.DeviceId,
                        desc.DedicatedVideoMemory >> 20
                    );
                    device = Some(dev);
                    break;
                }
            }
            let device = device.expect("hardware D3D12 device");
            assert!(!selected_name.is_empty());

            let info_queue: ID3D12InfoQueue = device.cast().expect("ID3D12InfoQueue");
            info_queue.ClearStoredMessages();

            let pass = Pass::new(&device).expect("sharpen Pass::new");
            let pso = pass.make(&device, true).expect("sharpen NIS linear HDR PSO");

            let tex_desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: u64::from(W),
                Height: H,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                Flags: D3D12_RESOURCE_FLAG_NONE,
                ..Default::default()
            };
            let out_desc = D3D12_RESOURCE_DESC {
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..tex_desc
            };
            let default_heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let upload_heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
            let readback_heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };

            let mut input_tex: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource(
                    &default_heap,
                    D3D12_HEAP_FLAG_NONE,
                    &tex_desc,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut input_tex,
                )
                .expect("create input texture");
            let input_tex = input_tex.unwrap();

            let mut output_tex: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource(
                    &default_heap,
                    D3D12_HEAP_FLAG_NONE,
                    &out_desc,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    None,
                    &mut output_tex,
                )
                .expect("create output texture");
            let output_tex = output_tex.unwrap();

            let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
            let mut rows = 0u32;
            let mut row_bytes = 0u64;
            let mut total_bytes = 0u64;
            device.GetCopyableFootprints(
                &tex_desc,
                0,
                1,
                0,
                Some(&mut footprint),
                Some(&mut rows),
                Some(&mut row_bytes),
                Some(&mut total_bytes),
            );
            assert_eq!(rows, H);
            assert!(total_bytes > 0);

            let buf_desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: total_bytes,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: D3D12_RESOURCE_FLAG_NONE,
                ..Default::default()
            };
            let make_buf = |heap: &D3D12_HEAP_PROPERTIES, state| {
                let mut buf: Option<ID3D12Resource> = None;
                device
                    .CreateCommittedResource(heap, D3D12_HEAP_FLAG_NONE, &buf_desc, state, None, &mut buf)
                    .expect("create staging buffer");
                buf.unwrap()
            };
            let upload_buf = make_buf(&upload_heap, D3D12_RESOURCE_STATE_GENERIC_READ);
            let readback_prod = make_buf(&readback_heap, D3D12_RESOURCE_STATE_COPY_DEST);
            let readback_unclamped = make_buf(&readback_heap, D3D12_RESOURCE_STATE_COPY_DEST);

            // Populate synthetic 32x32 R16G16B16A16_FLOAT linear HDR test patterns.
            let encode = |rgba: [f32; 4]| rgba.map(f32_to_f16);
            let mut pixels = vec![encode([0.1, 0.1, 0.1, 1.0]); (W * H) as usize];
            let set_px = |buf: &mut [[u16; 4]], x: u32, y: u32, val: [u16; 4]| {
                buf[(y * W + x) as usize] = val;
            };

            // 1a. Dark pixel (0.02) directly adjacent to bright HDR edge (20.0).
            for y in 2..=9 {
                for x in 2..=5 {
                    set_px(&mut pixels, x, y, encode([0.02, 0.02, 0.02, 1.0]));
                }
                for x in 6..=9 {
                    set_px(&mut pixels, x, y, encode([20.0, 20.0, 20.0, 1.0]));
                }
            }

            // 1b. Dim peak (0.02) next to dark/asymmetric edge to test high sharpening gain (corr > 4).
            for y in 12..=18 {
                for x in 12..=13 {
                    set_px(&mut pixels, x, y, encode([0.001, 0.001, 0.001, 1.0]));
                }
                set_px(&mut pixels, 14, y, encode([0.02, 0.02, 0.02, 1.0]));
                for x in 15..=16 {
                    set_px(&mut pixels, x, y, encode([0.006, 0.006, 0.006, 1.0]));
                }
                // Adjacent bright HDR highlight two columns away outside the 5x5 support of (14, 15).
                for x in 17..=18 {
                    set_px(&mut pixels, x, y, encode([20.0, 20.0, 20.0, 1.0]));
                }
            }

            // 2a. Uniform valid negative linear RGB patch [-0.25, 1.0, 0.5] at (23, 6).
            for y in 4..=8 {
                for x in 21..=25 {
                    set_px(&mut pixels, x, y, encode([-0.25, 1.0, 0.5, 1.0]));
                }
            }
            // 2b. Sharpened negative linear RGB edge centered on [-0.25, 1.0, 0.5] at (23, 15).
            for y in 12..=18 {
                for x in 21..=22 {
                    set_px(&mut pixels, x, y, encode([-0.08, 0.35, 0.15, 1.0]));
                }
                set_px(&mut pixels, 23, y, encode([-0.25, 1.0, 0.5, 1.0]));
                for x in 24..=25 {
                    set_px(&mut pixels, x, y, encode([-0.14, 0.60, 0.25, 1.0]));
                }
            }
            // 2c. Net-negative luminance [-0.5, 0.05, 0.0] at (23, 25).
            for y in 23..=27 {
                for x in 21..=25 {
                    set_px(&mut pixels, x, y, encode([-0.5, 0.05, 0.0, 1.0]));
                }
            }

            // 3a. Non-finite f16 texels (NaN=0x7E00, +Inf=0x7C00, -Inf=0xFC00) surrounded by clean HDR.
            for y in 22..=29 {
                for x in 2..=10 {
                    set_px(&mut pixels, x, y, encode([0.2, 0.4, 0.6, 1.0]));
                }
            }
            set_px(&mut pixels, 5, 25, [0x7E00, f32_to_f16(-0.25), 0x7C00, 0x3C00]);
            set_px(&mut pixels, 6, 25, [0xFC00, 0x7E00, f32_to_f16(0.5), 0x3C00]);
            set_px(&mut pixels, 7, 25, [0x7C00, 0xFC00, 0x7E00, 0x3C00]);

            // 3b. FP16-max peak [65504, 65504, -65504] sharpened upward -> must clamp to [-65504, 65504].
            for y in 23..=27 {
                for x in 13..=14 {
                    set_px(&mut pixels, x, y, encode([30_000.0, 30_000.0, -30_000.0, 1.0]));
                }
                set_px(&mut pixels, 15, y, encode([65_504.0, 65_504.0, -65_504.0, 1.0]));
                for x in 16..=17 {
                    set_px(&mut pixels, x, y, encode([40_000.0, 40_000.0, -40_000.0, 1.0]));
                }
            }

            let mut upload_ptr = std::ptr::null_mut();
            upload_buf.Map(0, None, Some(&mut upload_ptr)).expect("map upload");
            let row_pitch = footprint.Footprint.RowPitch as usize;
            for y in 0..H as usize {
                let dst = upload_ptr.cast::<u8>().add(footprint.Offset as usize + y * row_pitch).cast::<[u16; 4]>();
                std::ptr::copy_nonoverlapping(pixels.as_ptr().add(y * W as usize), dst, W as usize);
            }
            upload_buf.Unmap(0, None);

            // Create SRV (slot 0) and UAV (slot 1) on Pass's shader-visible descriptor heap.
            let cpu = |at: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: pass.cpu + (at * pass.step) as usize };
            device.CreateShaderResourceView(
                &input_tex,
                Some(&D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
                    ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
                    },
                }),
                cpu(0),
            );
            device.CreateUnorderedAccessView(
                &output_tex,
                None::<&ID3D12Resource>,
                Some(&D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
                    ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                        Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 },
                    },
                }),
                cpu(1),
            );

            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .expect("CreateCommandQueue");
            let allocator: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).expect("CreateCommandAllocator");
            let list: ID3D12GraphicsCommandList = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, &pso)
                .expect("CreateCommandList");
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("CreateFence");

            let upload_loc = D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(upload_buf.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
            };
            let tex_loc = |res: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(res.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let readback_loc = |res: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(res.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
            };

            let in_loc = tex_loc(&input_tex);
            let out_loc = tex_loc(&output_tex);
            let rb1_loc = readback_loc(&readback_prod);
            let rb2_loc = readback_loc(&readback_unclamped);

            list.CopyTextureRegion(&in_loc, 0, 0, 0, &upload_loc, None);
            list.ResourceBarrier(&[crate::host::transition(
                &input_tex,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            )]);

            let prod_cfg = config(1.0, W, H, true);
            let unclamped_cfg = Config { sharp_limit_min: 0.5, sharp_limit_scale: 1.5, ..prod_cfg };

            // Dispatch 1: exact production sharpen::config(1.0, 32, 32, true)
            list.SetDescriptorHeaps(&[Some(pass.views.clone())]);
            list.SetComputeRootSignature(&pass.root);
            list.SetPipelineState(&pso);
            list.SetComputeRoot32BitConstants(0, CONSTANTS, (&raw const prod_cfg).cast(), 0);
            list.SetComputeRootDescriptorTable(1, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: pass.gpu });
            list.Dispatch(W.div_ceil(BLOCK), H.div_ceil(BLOCK), 1);

            list.ResourceBarrier(&[crate::host::transition(
                &output_tex,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            list.CopyTextureRegion(&rb1_loc, 0, 0, 0, &out_loc, None);

            // Dispatch 2: same exact NVSharpen linear HDR PSO with sharp_limit > 1.0 to verify corr > 4.0 is unclamped.
            list.ResourceBarrier(&[crate::host::transition(
                &output_tex,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )]);
            list.SetComputeRoot32BitConstants(0, CONSTANTS, (&raw const unclamped_cfg).cast(), 0);
            list.Dispatch(W.div_ceil(BLOCK), H.div_ceil(BLOCK), 1);
            list.ResourceBarrier(&[crate::host::transition(
                &output_tex,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            list.CopyTextureRegion(&rb2_loc, 0, 0, 0, &out_loc, None);

            // Release ManuallyDrop clones in copy locations after Close.
            list.Close().expect("Close command list");
            drop(ManuallyDrop::into_inner(upload_loc.pResource));
            drop(ManuallyDrop::into_inner(in_loc.pResource));
            drop(ManuallyDrop::into_inner(out_loc.pResource));
            drop(ManuallyDrop::into_inner(rb1_loc.pResource));
            drop(ManuallyDrop::into_inner(rb2_loc.pResource));

            queue.ExecuteCommandLists(&[Some(list.cast().expect("ID3D12CommandList"))]);
            queue.Signal(&fence, 1).expect("Signal fence");
            let event = CreateEventW(None, false, false, None).expect("CreateEventW");
            fence.SetEventOnCompletion(1, event).expect("SetEventOnCompletion");
            let wait = WaitForSingleObject(event, 10_000);
            CloseHandle(event).expect("CloseHandle");
            assert_eq!(wait, WAIT_OBJECT_0, "GPU execution fence wait");
            device.GetDeviceRemovedReason().expect("D3D12 device must not be removed");

            let mut serious_msgs = Vec::new();
            let total_msgs = info_queue.GetNumStoredMessages();
            for i in 0..total_msgs {
                let mut size = 0;
                if info_queue.GetMessage(i, None, &mut size).is_err() || size == 0 {
                    continue;
                }
                let mut buf = vec![0u64; size.div_ceil(8)];
                let msg_ptr = buf.as_mut_ptr().cast::<D3D12_MESSAGE>();
                if info_queue.GetMessage(i, Some(msg_ptr), &mut size).is_ok() {
                    let m = &*msg_ptr;
                    let text = std::slice::from_raw_parts(m.pDescription, m.DescriptionByteLength);
                    let text = String::from_utf8_lossy(text).trim_end_matches('\0').to_owned();
                    eprintln!("D3D12 InfoQueue[{i}] sev={} id={}: {text}", m.Severity.0, m.ID.0);
                    if m.Severity.0 <= D3D12_MESSAGE_SEVERITY_WARNING.0 {
                        serious_msgs.push(format!("sev={} id={}: {text}", m.Severity.0, m.ID.0));
                    }
                }
            }
            assert!(
                serious_msgs.is_empty(),
                "D3D12 Debug Layer / GBV reported errors or warnings: {serious_msgs:?}"
            );

            let read_tex = |buf: &ID3D12Resource| -> Vec<[f32; 4]> {
                let mut ptr = std::ptr::null_mut();
                buf.Map(
                    0,
                    Some(&D3D12_RANGE { Begin: 0, End: total_bytes as usize }),
                    Some(&mut ptr),
                )
                .expect("map readback");
                let mut out = Vec::with_capacity((W * H) as usize);
                for y in 0..H as usize {
                    let row = ptr.cast::<u8>().add(footprint.Offset as usize + y * row_pitch).cast::<[u16; 4]>();
                    for x in 0..W as usize {
                        out.push(row.add(x).read_unaligned().map(f16_to_f32));
                    }
                }
                buf.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
                out
            };

            let prod = read_tex(&readback_prod);
            let unclamped = read_tex(&readback_unclamped);
            let px = |buf: &[[f32; 4]], x: u32, y: u32| buf[(y * W + x) as usize];

            // Assert all 1024 texels in both dispatches are finite and within [-65504, 65504].
            for (label, tex) in [("prod", &prod), ("unclamped", &unclamped)] {
                for (i, rgba) in tex.iter().enumerate() {
                    assert!(
                        rgba.iter().all(|c| c.is_finite()),
                        "{label} pixel ({}, {}) has non-finite channel: {rgba:?}",
                        i as u32 % W,
                        i as u32 / W
                    );
                    assert!(
                        rgba[..3].iter().all(|&c| (-FP16_MAX..=FP16_MAX).contains(&c)),
                        "{label} pixel ({}, {}) exceeded FP16 bounds: {rgba:?}",
                        i as u32 % W,
                        i as u32 / W
                    );
                }
            }

            // Readback checks on Dispatch 1 (production config):
            let dark_adj = px(&prod, 5, 6);
            let bright_adj = px(&prod, 6, 6);
            let dim_peak_prod = px(&prod, 14, 15);
            let neg_uniform = px(&prod, 23, 6);
            let neg_sharpened = px(&prod, 23, 15);
            let neg_luma = px(&prod, 23, 25);
            let nan_px_a = px(&prod, 5, 25);
            let nan_px_b = px(&prod, 6, 25);
            let nan_px_c = px(&prod, 7, 25);
            let nan_neighbor = px(&prod, 4, 25);
            let fp16_peak = px(&prod, 15, 25);

            // Readback check on Dispatch 2 (unclamped gain config exercising corr > 4.0):
            let dim_peak_unclamped = px(&unclamped, 14, 15);
            let dim_gain_prod = dim_peak_prod[0] / 0.02;
            let dim_gain_unclamped = dim_peak_unclamped[0] / 0.02;

            eprintln!("GPU readback (prod config(1.0)):");
            eprintln!("  dark beside bright edge (5,6) [in=0.02]:   {dark_adj:?}");
            eprintln!("  bright edge beside dark (6,6) [in=20.0]:   {bright_adj:?}");
            eprintln!("  dim peak (14,15) [in=0.02]:                {dim_peak_prod:?} (gain={dim_gain_prod:.3}x)");
            eprintln!("  neg uniform (23,6) [in=-0.25,1.0,0.5]:     {neg_uniform:?}");
            eprintln!("  neg sharpened (23,15) [in=-0.25,1.0,0.5]:  {neg_sharpened:?}");
            eprintln!("  neg luma (23,25) [in=-0.5,0.05,0.0]:       {neg_luma:?}");
            eprintln!("  non-finite (5,25) [NaN,-0.25,+Inf]:        {nan_px_a:?}");
            eprintln!("  non-finite (6,25) [-Inf,NaN,0.5]:          {nan_px_b:?}");
            eprintln!("  non-finite (7,25) [+Inf,-Inf,NaN]:         {nan_px_c:?}");
            eprintln!("  clean neighbor (4,25) [in=0.2,0.4,0.6]:    {nan_neighbor:?}");
            eprintln!("  FP16-max peak (15,25) [in=+-65504]:        {fp16_peak:?}");
            eprintln!("GPU readback (unclamped sharp_limit=2.0 on exact NVSharpen HDR PSO):");
            eprintln!("  dim peak (14,15) [in=0.02]:                {dim_peak_unclamped:?} (gain={dim_gain_unclamped:.3}x)");

            // Assertions:
            assert!(dim_gain_prod > 3.5 && dim_gain_prod <= 4.0, "expected prod NVSharpen dim peak gain near 3.9x, got {dim_gain_prod:.3}x");
            assert!(dim_gain_unclamped > 4.0, "expected unclamped corr > 4.0x gain on GPU, got {dim_gain_unclamped:.3}x");
            assert!(neg_uniform[0] < -0.20, "uniform negative channel lost sign: {neg_uniform:?}");
            assert!(neg_sharpened[0] < -0.25, "sharpened negative channel lost sign/gain: {neg_sharpened:?}");
            assert!(neg_luma[0] < -0.45, "net-negative luminance zeroed negative channel: {neg_luma:?}");
            assert_eq!(nan_px_a[0], 0.0, "NaN red channel did not sanitize to 0.0: {nan_px_a:?}");
            assert!(nan_px_a[1] < 0.0, "valid negative green beside NaN/Inf lost sign: {nan_px_a:?}");
            assert_eq!(nan_px_a[2], 0.0, "+Inf blue channel did not sanitize to 0.0: {nan_px_a:?}");
            assert_eq!(&nan_px_b[..2], &[0.0, 0.0], "-Inf/NaN did not sanitize to 0.0: {nan_px_b:?}");
            assert_eq!(&nan_px_c[..3], &[0.0, 0.0, 0.0], "all non-finite pixel did not sanitize to 0.0: {nan_px_c:?}");
            assert!(
                (nan_neighbor[0] - 0.2).abs() < 0.05 && (nan_neighbor[1] - 0.4).abs() < 0.05 && (nan_neighbor[2] - 0.6).abs() < 0.05,
                "non-finite neighbor bled into clean pixel: {nan_neighbor:?}"
            );
            assert_eq!(fp16_peak[0], FP16_MAX, "FP16 max positive clamp mismatch: {fp16_peak:?}");
            assert_eq!(fp16_peak[2], -FP16_MAX, "FP16 max negative clamp mismatch: {fp16_peak:?}");
        }
    }

    #[test]
    fn reclaim_idle_triggers_when_sharpening_off_or_dlss_inactive() {
        assert!(!should_reclaim_idle(0.2, crate::dlss::DLSS));
        assert!(!should_reclaim_idle(0.2, crate::dlss::XESS), "made again every second otherwise");
        assert!(should_reclaim_idle(0.0, crate::dlss::XESS));
        assert!(should_reclaim_idle(0.0, crate::dlss::DLSS));
        assert!(should_reclaim_idle(-0.1, crate::dlss::DLSS));
        assert!(should_reclaim_idle(0.2, crate::dlss::FSR));
        assert!(should_reclaim_idle(0.2, 0));
    }
}
