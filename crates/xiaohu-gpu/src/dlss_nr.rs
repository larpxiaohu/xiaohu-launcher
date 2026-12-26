//! NVIDIA's DLSS 5, 3D-guided neural rendering (`XIAOHU_DLSS_NR`, alias
//! `VICTORY_DLSS_NR`, off), for a player who brings a file of their own:
//! `nvngx_dlssnr.dll`, in the folder [`FOLDER`] of the launcher. The layer
//! neither has the file nor says where to get it.
//!
//! - Off, nothing is looked for, made or copied: a present reads one flag.
//! - Only a file with a valid signature of NVIDIA's is handed to NGX
//!   ([`verify_nvidia_signed`]); one that was changed is not supported.
//! - Which cards and drivers it runs on is NVIDIA's to say: NGX is asked once,
//!   at the start ([`before_ngx`], [`after_ngx`]), and its answer is what the
//!   menu and the log show. So the file must be there, and the row on, when
//!   the game starts; off and on again works at any time after that.
//! - It runs on the title's finished first plane, before any frame generation
//!   takes it and before the interface's plane is laid over it, with the depth
//!   and motion vectors the upscaler had (`crate::dlssfg::nr_inputs`). Its
//!   picture is a texture of ours; the title's is only read.
//! - Whatever fails, the title's picture is shown as it is, and the feature
//!   turns itself off with one line in the log ([`stop`]).
//!
//! The names and kinds of the parameters are those of NVIDIA's public header
//! for the feature, and what is set follows NVIDIA's own open-source renderer.
//! No line of the running path was tried by us: nobody here has such a card.

use std::any::Any;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{
    AtomicBool, AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM,
    DXGI_SAMPLE_DESC,
};
use windows::core::Interface;

use crate::dlss::{Map, Params, init_result_text, lock, ngx, result_text, succeeded, verify_nvidia_signed};
use crate::host::{Host, transition};
use crate::resource::HostTexture;

/// `NVSDK_NGX_Feature_DLSSNR`.
const FEATURE: i32 = 18;
/// The player's file.
const FILE: &str = "nvngx_dlssnr.dll";
/// The one folder it goes in, in the launcher's: an update of the launcher
/// leaves everything in `nvidia-sdk` alone.
const FOLDER: [&str; 2] = ["nvidia-sdk", "DLSS5"];
/// The first driver NVIDIA named for DLSS 5 (616.64), said where NGX itself
/// names none.
const LEAST_DRIVER: u32 = 61664;
/// `NVSDK_NGX_Result_FAIL_FeatureNotSupported` and `..._FAIL_OutOfDate`.
const NOT_SUPPORTED: u32 = 0xBAD0_0001;
const OUT_OF_DATE: u32 = 0xBAD0_000C;
/// `NVSDK_NGX_DLSSNR_Hint_Render_Preset_B`: the lighter network, which
/// NVIDIA's own renderer asks for.
const PRESET: i32 = 2;

const MODEL_FORMAT: DXGI_FORMAT = DXGI_FORMAT_R8G8B8A8_UNORM;
const READ: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
const WRITE: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
const REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_COMMON;
/// How much brighter the model may make a pixel of an HDR picture.
const HDR_RATIO_MOST: f32 = 2.0;
/// Evaluations or pictures in a row that did not work, until it stops.
const FAILURES_MOST: u32 = 8;
/// Lists of ours that may wait for the card at once.
const LISTS_MOST: usize = 8;
const VIEWS: u32 = 4;
/// Free memory on the card the feature is made with at the least: a guess, as
/// what it takes was never measured (the log's line about its making says it).
const FREE_LEAST: u64 = 768 << 20;
const REPORT_EVERY: Duration = Duration::from_secs(60);

/// What the start found: what the menu says, and whether it can run at all.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Verdict {
    NoFile,
    /// Why Windows does not take it for NVIDIA's.
    NotSigned(String),
    /// The least driver, as `61664`.
    Driver(u32),
    /// NVIDIA's file does not take this card; its answer.
    Card(String),
    /// The file is good, and NGX has not answered (it did not start).
    Waiting,
    Ready,
}

/// NGX's answer about the feature.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Answer {
    available: Option<i32>,
    old_driver: Option<i32>,
    least_driver: Option<(u32, u32)>,
    init_result: Option<i32>,
}

static VERDICT: Mutex<Option<Verdict>> = Mutex::new(None);
/// [`Verdict::Ready`].
static READY: AtomicBool = AtomicBool::new(false);
static ASKED: AtomicBool = AtomicBool::new(false);
/// The one flag a present reads: it is asked for, or something of it is left.
static LIVE: AtomicBool = AtomicBool::new(false);
/// It turned itself off: why, until it is turned off and on again.
static STOPPED: Mutex<Option<String>> = Mutex::new(None);
static HALTED: AtomicBool = AtomicBool::new(false);
/// A picture of its was shown since it was turned on.
static RUNS: AtomicBool = AtomicBool::new(false);
/// The upscaler dispatches submitted while it can run, and whether one of them
/// since the last picture had the title's reset.
static DISPATCHES: AtomicU64 = AtomicU64::new(0);
static RESET: AtomicBool = AtomicBool::new(false);
/// The file's version, for the log.
static VERSION: OnceLock<String> = OnceLock::new();

fn held<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Turns it on or off, from the settings at the start and from the menu.
pub fn ask(on: bool) {
    if !on {
        ASKED.store(false, Release);
        RUNS.store(false, Relaxed);
        return;
    }
    if !ASKED.swap(true, Release) {
        *held(&STOPPED) = None;
        HALTED.store(false, Release);
    }
    LIVE.store(true, Release);
}

/// Whether the copies of the upscaler's depth and motion vectors are wanted.
#[inline]
pub(crate) fn needs_inputs() -> bool {
    ASKED.load(Relaxed) && READY.load(Relaxed) && !HALTED.load(Relaxed)
}

/// The title submitted an upscaler dispatch whose inputs were copied; `reset`
/// is the title's own flag of it.
#[inline]
pub(crate) fn note_submitted(reset: bool) {
    if needs_inputs() {
        if reset {
            RESET.store(true, Relaxed);
        }
        DISPATCHES.fetch_add(1, Release);
    }
}

/// What the menu says under the row; nothing with it off.
pub fn status() -> String {
    use xiaohu_core::i18n::{format, text};
    if !ASKED.load(Acquire) {
        return String::new();
    }
    let key = match held(&VERDICT).as_ref() {
        Some(Verdict::Ready) if HALTED.load(Relaxed) => {
            let why = held(&STOPPED).clone().unwrap_or_default();
            return format("status.dlss_nr_stopped", &[&why]);
        }
        Some(Verdict::NoFile) => "status.dlss_nr_no_file",
        Some(Verdict::NotSigned(_)) => "status.dlss_nr_not_signed",
        Some(Verdict::Driver(least)) => return format("status.dlss_nr_driver", &[&version_text(*least)]),
        Some(Verdict::Card(_)) => "status.dlss_nr_card",
        Some(Verdict::Waiting) => "status.dlss_nr_no_dlss",
        Some(Verdict::Ready) if !crate::dlss::on() => "status.dlss_nr_upscaler",
        Some(Verdict::Ready) if RUNS.load(Relaxed) => "status.dlss_nr_running",
        Some(Verdict::Ready) => "status.dlss_nr_starting",
        // Not looked for at the start: another maker's card, no DLSS in this
        // run, or turned on since.
        None if !crate::device::is_discrete_nvidia() => "status.dlss_nr_card",
        None if ngx().is_none() => "status.dlss_nr_no_dlss",
        None => "status.dlss_nr_restart",
    };
    text(key).to_owned()
}

/// `61664` as a driver is named: `616.64`.
fn version_text(driver: u32) -> String {
    format!("{}.{:02}", driver / 100, driver % 100)
}

/// The picture the model works on, as a part of the output's width and height
/// (`XIAOHU_DLSS_NR_SCALE`, alias `VICTORY_DLSS_NR_SCALE`; 1).
fn scale() -> f32 {
    static SCALE: OnceLock<f32> = OnceLock::new();
    *SCALE.get_or_init(|| {
        let asked = ["XIAOHU_DLSS_NR_SCALE", "VICTORY_DLSS_NR_SCALE"]
            .into_iter()
            .find_map(|name| std::env::var(name).ok().filter(|v| !v.trim().is_empty()));
        scale_of(asked.as_deref())
    })
}

/// `0.75`, `75` or `75%`; from a quarter to the whole.
fn scale_of(asked: Option<&str>) -> f32 {
    asked
        .and_then(|text| text.trim().trim_end_matches('%').trim().parse::<f32>().ok())
        .filter(|v| v.is_finite() && *v > 0.0)
        .map_or(1.0, |v| if v > 1.0 { v / 100.0 } else { v }.clamp(0.25, 1.0))
}

/// The model's picture for an output of `size`: even sides, 64 pixels or more.
fn work_size(size: [u32; 2], scale: f32) -> [u32; 2] {
    if scale >= 1.0 {
        return size;
    }
    size.map(|v| (((v as f32 * scale).round() as u32) & !1).clamp(64.min(v), v))
}

// ---------------------------------------------------------------------------
// The start: the file, then NGX's answer
// ---------------------------------------------------------------------------

/// The file's folder, from the program's own: the launcher's folder holds
/// `target\release\victory.exe`.
fn own_folder(exe_dir: &Path) -> PathBuf {
    let is = |dir: Option<&Path>, names: &[&str]| {
        dir.and_then(Path::file_name)
            .is_some_and(|name| names.iter().any(|want| name.eq_ignore_ascii_case(want)))
    };
    let base = match exe_dir.parent() {
        Some(target) if is(Some(exe_dir), &["release", "debug"]) && is(Some(target), &["target"]) => {
            target.parent().unwrap_or(exe_dir)
        }
        _ => exe_dir,
    };
    base.join(FOLDER[0]).join(FOLDER[1])
}

/// Looks at the file in `folder`, and at any other of its name in the folders
/// NGX looks in as well. `signed` says whether Windows takes one for NVIDIA's.
fn look(folder: &Path, others: &[PathBuf], signed: impl Fn(&Path) -> Result<(), String>) -> Verdict {
    let file = folder.join(FILE);
    if !file.is_file() {
        return Verdict::NoFile;
    }
    let more = others.iter().map(|dir| dir.join(FILE)).filter(|path| path.is_file());
    for path in std::iter::once(file).chain(more) {
        if let Err(why) = signed(&path) {
            return Verdict::NotSigned(why);
        }
    }
    Verdict::Waiting
}

/// Before NGX starts, with the folders it is given: a good file's folder goes
/// with them. Nothing where the feature is not asked for.
pub(crate) fn before_ngx(folders: &mut Vec<PathBuf>) {
    if !ASKED.load(Acquire) {
        return;
    }
    let started = Instant::now();
    let Some(exe_dir) = std::env::current_exe().ok().and_then(|exe| exe.parent().map(Path::to_path_buf)) else {
        return;
    };
    let folder = own_folder(&exe_dir);
    let mut others = folders.clone();
    others.push(exe_dir);
    let verdict = look(&folder, &others, verify_nvidia_signed);
    let version = file_version(&folder.join(FILE)).unwrap_or_else(|| "unknown".to_owned());
    match &verdict {
        Verdict::NoFile => tracing::info!(
            "DLSS 5: no {FILE} in the folder {} of {}: nothing done (it takes a file of your own)",
            FOLDER[1],
            FOLDER[0]
        ),
        Verdict::NotSigned(why) => tracing::warn!(
            version,
            "DLSS 5: {FILE} is not used, it has no valid signature of NVIDIA's ({why}); only NVIDIA's unchanged file works"
        ),
        _ => {
            tracing::info!(
                version,
                ms = started.elapsed().as_millis() as u64,
                "DLSS 5: {FILE} found, signed by NVIDIA"
            );
            let _ = VERSION.set(version);
            folders.push(folder);
        }
    }
    *held(&VERDICT) = Some(verdict);
}

/// What NGX's answer means on a card with `driver`.
fn judge(answer: &Answer, driver: Option<u32>) -> Verdict {
    let least = answer
        .least_driver
        .map(|(major, minor)| major * 100 + minor)
        .filter(|&least| least != 0)
        .unwrap_or(LEAST_DRIVER);
    if answer.old_driver.is_some_and(|v| v != 0) || answer.init_result == Some(OUT_OF_DATE as i32) {
        return Verdict::Driver(least);
    }
    if answer.available == Some(1) {
        return Verdict::Ready;
    }
    // A driver from before the feature knows nothing of it, whatever the card.
    if driver.is_some_and(|driver| driver < least) {
        return Verdict::Driver(least);
    }
    Verdict::Card(init_result_text(answer.init_result))
}

/// NGX started: what it says of the feature, from its map of what there is.
/// Nothing where [`before_ngx`] gave it no file.
pub(crate) fn after_ngx(map: Map) {
    let mut verdict = held(&VERDICT);
    if *verdict != Some(Verdict::Waiting) {
        return;
    }
    let answer = Answer {
        available: map.get_i32(c"DLSSNR.Available"),
        old_driver: map.get_i32(c"DLSSNR.NeedsUpdatedDriver"),
        least_driver: map
            .get_u32(c"DLSSNR.MinDriverVersionMajor")
            .zip(map.get_u32(c"DLSSNR.MinDriverVersionMinor")),
        init_result: map.get_i32(c"DLSSNR.FeatureInitResult"),
    };
    let driver = crate::host::host().and_then(Host::nvidia_driver_version);
    let judged = judge(&answer, driver);
    tracing::info!(
        available = ?answer.available,
        needs_newer_driver = ?answer.old_driver,
        least_driver = ?answer.least_driver,
        init_result = %init_result_text(answer.init_result),
        driver = driver.map_or_else(|| "unknown".to_owned(), version_text),
        "DLSS 5: NVIDIA's answer: {}",
        match &judged {
            Verdict::Ready => "it can run here".to_owned(),
            Verdict::Driver(least) => format!("the driver is too old, {} or newer is needed", version_text(*least)),
            _ => "this card is not supported by NVIDIA's file yet".to_owned(),
        }
    );
    READY.store(judged == Verdict::Ready, Release);
    *verdict = Some(judged);
}

/// The version of a file, from its version resource alone (the file has 266 MB).
fn file_version(path: &Path) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileVersionInfoSizeW, GetFileVersionInfoW, VS_FIXEDFILEINFO, VerQueryValueW,
    };
    let name: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: a terminated path; the size is only asked for.
    let bytes = unsafe { GetFileVersionInfoSizeW(name.as_ptr(), std::ptr::null_mut()) };
    if bytes == 0 {
        return None;
    }
    let mut block = vec![0u8; bytes as usize];
    let mut at: *mut c_void = std::ptr::null_mut();
    let mut len = 0u32;
    let root = [u16::from(b'\\'), 0];
    // SAFETY: a block of the size asked for; the value points into it.
    let fixed = unsafe {
        if GetFileVersionInfoW(name.as_ptr(), 0, bytes, block.as_mut_ptr().cast()) == 0
            || VerQueryValueW(block.as_ptr().cast(), root.as_ptr(), &mut at, &mut len) == 0
            || at.is_null()
            || (len as usize) < size_of::<VS_FIXEDFILEINFO>()
        {
            return None;
        }
        at.cast::<VS_FIXEDFILEINFO>().read_unaligned()
    };
    let (high, low) = (fixed.dwFileVersionMS, fixed.dwFileVersionLS);
    Some(format!("{}.{}.{}.{}", high >> 16, high & 0xFFFF, low >> 16, low & 0xFFFF))
}

/// Whether the file loaded into this process is the player's (NVIDIA's updater
/// can put another in its place), for the log. `None`: none is loaded.
fn loaded_is_own() -> Option<bool> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW};
    let name: Vec<u16> = FILE.encode_utf16().chain(Some(0)).collect();
    let mut path = [0u16; 1024];
    // SAFETY: a terminated name, and a buffer of the length given.
    let len = unsafe {
        let module = GetModuleHandleW(name.as_ptr());
        if module.is_null() {
            return None;
        }
        GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32) as usize
    };
    let loaded = PathBuf::from(std::ffi::OsString::from_wide(path.get(..len)?));
    let own = own_folder(std::env::current_exe().ok()?.parent()?).join(FILE);
    Some(loaded.canonicalize().ok()? == own.canonicalize().ok()?)
}

/// It turns itself off, until the player turns it off and on again.
fn stop(why: String) {
    RUNS.store(false, Relaxed);
    tracing::warn!("DLSS 5: turned itself off, the game's own picture is shown: {why}");
    *held(&STOPPED) = Some(why);
    HALTED.store(true, Release);
}

// ---------------------------------------------------------------------------
// The card's side
// ---------------------------------------------------------------------------

/// The depth and motion vectors of the frame, from `crate::dlssfg::nr_inputs`.
pub(crate) struct NrInputs {
    pub(crate) copies: Arc<crate::dlssfg::InputCopies>,
    pub(crate) render: [u32; 2],
    pub(crate) vectors_size: [u32; 2],
    pub(crate) vectors_scale: [f32; 2],
    pub(crate) jitter: [f32; 2],
    pub(crate) depth_inverted: bool,
    /// The camera jumped since the last frame, and the title did not say so.
    pub(crate) cut: bool,
}

/// `Params` of `dlss_nr.hlsl`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct Constants {
    mode: u32,
    hdr: u32,
    direct: u32,
    same_size: u32,
    src: [u32; 2],
    work: [u32; 2],
    white: f32,
    max_ratio: f32,
    pad: [f32; 2],
}

const WORDS: u32 = (size_of::<Constants>() / 4) as u32;
const _: () = assert!(WORDS == 12);

/// The two passes of `dlss_nr.hlsl`.
struct Passes {
    root: ID3D12RootSignature,
    pipeline: ID3D12PipelineState,
    heap: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
}

impl Passes {
    fn new(device: &ID3D12Device) -> Result<Passes, String> {
        let range = |kind, count, at| D3D12_DESCRIPTOR_RANGE {
            RangeType: kind,
            NumDescriptors: count,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: at,
        };
        let ranges =
            [range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 3, 0), range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 1, 3)];
        let params = [
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: 0, Num32BitValues: WORDS },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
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
        let sampler = D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            MaxLOD: f32::MAX,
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
        let code = crate::host::compile(include_str!("dlss_nr.hlsl"), windows::core::s!("main"), windows::core::s!("cs_5_1"))
            .map_err(|e| format!("its passes could not be compiled ({e})"))?;
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        let made = || -> windows::core::Result<Passes> {
            // SAFETY: plain object creation; every description lives through its call.
            unsafe {
                let mut blob: Option<ID3DBlob> = None;
                D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
                let blob = blob.ok_or_else(windows::core::Error::empty)?;
                let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
                let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes)?;
                let pipeline: ID3D12PipelineState =
                    device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                        pRootSignature: std::mem::transmute_copy(&root),
                        CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                        ..Default::default()
                    })?;
                crate::host::name(&pipeline, || "layer: DLSS-NR conversion".to_owned());
                let heap: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: kind,
                    NumDescriptors: VIEWS * 2 * LISTS_MOST as u32,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })?;
                Ok(Passes {
                    cpu: heap.GetCPUDescriptorHandleForHeapStart().ptr,
                    gpu: heap.GetGPUDescriptorHandleForHeapStart().ptr,
                    step: device.GetDescriptorHandleIncrementSize(kind),
                    root,
                    pipeline,
                    heap,
                })
            }
        };
        made().map_err(|e| format!("its passes could not be made ({e})"))
    }

    /// Records one pass with the table `table` of the heap: `read` into `into`.
    ///
    /// # Safety
    /// `list` is open, no list the card still runs uses the table, and the
    /// textures are in the states a compute pass reads and writes them in.
    #[allow(clippy::too_many_arguments)]
    unsafe fn record(
        &self,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList,
        table: u32,
        read: [Option<(&ID3D12Resource, DXGI_FORMAT)>; 3],
        into: (&ID3D12Resource, DXGI_FORMAT),
        constants: &Constants,
        pixels: [u32; 2],
    ) {
        let first = table * VIEWS;
        let cpu = |i: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.cpu + ((first + i) * self.step) as usize };
        // SAFETY: as the caller says; the descriptions live through their calls.
        unsafe {
            for (i, view) in read.into_iter().enumerate() {
                let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: view.map_or(MODEL_FORMAT, |(_, format)| format),
                    ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
                    },
                };
                device.CreateShaderResourceView(view.map(|(texture, _)| texture), Some(&desc), cpu(i as u32));
            }
            let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: into.1,
                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV::default() },
            };
            device.CreateUnorderedAccessView(into.0, None::<&ID3D12Resource>, Some(&desc), cpu(3));
            list.SetDescriptorHeaps(&[Some(self.heap.clone())]);
            list.SetComputeRootSignature(&self.root);
            list.SetPipelineState(&self.pipeline);
            list.SetComputeRoot32BitConstants(0, WORDS, std::ptr::from_ref(constants).cast(), 0);
            let table = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: self.gpu + u64::from(first) * u64::from(self.step) };
            list.SetComputeRootDescriptorTable(1, table);
            list.Dispatch(pixels[0].div_ceil(8), pixels[1].div_ceil(8), 1);
        }
    }
}

/// NGX's feature and its parameter map, let go when no list names them.
struct Feature {
    handle: usize,
    params: usize,
}

impl Drop for Feature {
    fn drop(&mut self) {
        let Some(ngx) = ngx() else { return };
        let _held = lock();
        // SAFETY: the core's own, each let go once, behind the lists that used them.
        unsafe {
            if self.handle != 0 {
                let _ = (ngx.release)(self.handle as *mut c_void);
            }
            if self.params != 0 {
                let _ = (ngx.destroy)(self.params as *mut Params);
            }
        }
    }
}

struct Textures {
    /// What the model is shown, and what it gives.
    shown: ID3D12Resource,
    given: ID3D12Resource,
    /// The picture the frame goes on with.
    picture: Arc<HostTexture>,
}

/// What the feature and its textures were made for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Shape {
    size: [u32; 2],
    work: [u32; 2],
    format: DXGI_FORMAT,
}

struct Slot {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    /// The fence's value behind its last run, and whether that was timed.
    sent: u64,
    timed: bool,
}

/// Two timestamps for each slot.
struct Clock {
    heap: ID3D12QueryHeap,
    back: ID3D12Resource,
    at: *const u64,
    /// Timestamps in a millisecond.
    rate: f64,
}

// SAFETY: a read-back buffer that stays mapped; only the session reads it.
unsafe impl Send for Clock {}

impl Clock {
    fn new(host: &Host) -> Option<Clock> {
        let count = 2 * LISTS_MOST as u32;
        let place = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: u64::from(count) * 8,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let (mut heap, mut back, mut at) = (None::<ID3D12QueryHeap>, None::<ID3D12Resource>, std::ptr::null_mut());
        // SAFETY: plain object creation; a read-back buffer may stay mapped.
        let rate = unsafe {
            let kind = D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: count, NodeMask: 0 };
            host.device.CreateQueryHeap(&kind, &mut heap).ok()?;
            let state = D3D12_RESOURCE_STATE_COPY_DEST;
            host.device.CreateCommittedResource(&place, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut back).ok()?;
            back.as_ref()?.Map(0, None, Some(&mut at)).ok()?;
            host.swap_chain_queue().GetTimestampFrequency().ok()?
        };
        (!at.is_null() && rate != 0).then_some(())?;
        Some(Clock { heap: heap?, back: back?, at: at.cast(), rate: rate as f64 / 1000.0 })
    }

    /// What slot `slot`'s last run took on the card, in milliseconds.
    fn took(&self, slot: usize) -> f64 {
        // SAFETY: two values inside the buffer, which the card has written.
        let [start, end] = [0, 1].map(|i| unsafe { self.at.add(slot * 2 + i).read_volatile() });
        end.saturating_sub(start) as f64 / self.rate
    }
}

/// What the line in the log every [`REPORT_EVERY`] says.
#[derive(Default)]
struct Counts {
    pictures: u64,
    resets: u64,
    /// Frames shown as the title made them: no inputs, no list free or not run.
    without_inputs: u64,
    not_run: u64,
    /// Pictures the title presented with no plane over them: an interface it
    /// drew itself went through the model.
    one_plane: u64,
    timed: u64,
    ms: f64,
    ms_most: f64,
}

struct Session {
    fence: ID3D12Fence,
    sent: u64,
    slots: Vec<Slot>,
    /// What lists name, until the fence reaches the value.
    leaving: VecDeque<(u64, Box<dyn Any + Send>)>,
    passes: Passes,
    clock: Option<Clock>,
    shape: Option<Shape>,
    textures: Option<Arc<Textures>>,
    /// With the fence's value behind the list that made it.
    feature: Option<(Arc<Feature>, u64)>,
    /// The dispatch the last picture was made with ([`DISPATCHES`]).
    seen: u64,
    /// The next evaluation starts from nothing.
    anew: bool,
    failures: u32,
    counts: Counts,
    reported: Instant,
}

static SESSION: Mutex<Option<Session>> = Mutex::new(None);

impl Session {
    fn new(host: &Host) -> Result<Session, String> {
        // SAFETY: plain object creation.
        let fence = unsafe { host.device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }
            .map_err(|e| format!("no fence ({e})"))?;
        Ok(Session {
            fence,
            sent: 0,
            slots: Vec::new(),
            leaving: VecDeque::new(),
            passes: Passes::new(&host.device)?,
            clock: Clock::new(host),
            shape: None,
            textures: None,
            feature: None,
            seen: 0,
            anew: true,
            failures: 0,
            counts: Counts::default(),
            reported: Instant::now(),
        })
    }

    /// Lets go of what the card is done with; the fence's value.
    fn land(&mut self) -> u64 {
        // SAFETY: a live fence. (A removed device answers with the highest value.)
        let done = unsafe { self.fence.GetCompletedValue() };
        while self.leaving.front().is_some_and(|(at, _)| *at <= done) {
            self.leaving.pop_front();
        }
        done
    }

    fn keep(&mut self, thing: impl Any + Send) {
        self.leaving.push_back((self.sent, Box::new(thing)));
    }

    /// Lets the feature and its textures go, behind the lists that name them.
    fn clear(&mut self) {
        let (feature, textures) = (self.feature.take(), self.textures.take());
        self.shape = None;
        self.anew = true;
        if feature.is_some() || textures.is_some() {
            self.keep((feature, textures));
        }
    }

    /// A slot whose last run is over, its time counted; another one while there
    /// is room.
    fn slot(&mut self, host: &Host, done: u64) -> Option<usize> {
        let free = self.slots.iter().position(|slot| slot.sent <= done);
        if let Some(i) = free {
            if std::mem::take(&mut self.slots[i].timed)
                && let Some(clock) = &self.clock
            {
                let ms = clock.took(i);
                self.counts.timed += 1;
                self.counts.ms += ms;
                self.counts.ms_most = self.counts.ms_most.max(ms);
            }
            return Some(i);
        }
        if self.slots.len() >= LISTS_MOST {
            return None;
        }
        let kind = D3D12_COMMAND_LIST_TYPE_DIRECT;
        // SAFETY: plain object creation; the list is closed as a used one is.
        let (allocator, list) = unsafe {
            let allocator: ID3D12CommandAllocator = host.device.CreateCommandAllocator(kind).ok()?;
            let list: ID3D12GraphicsCommandList = host.device.CreateCommandList(0, kind, &allocator, None).ok()?;
            list.Close().ok()?;
            (allocator, list)
        };
        self.slots.push(Slot { allocator, list, sent: 0, timed: false });
        Some(self.slots.len() - 1)
    }

    /// Records a list of ours in `slot` and sends it behind what the title sent.
    fn run(&mut self, host: &Host, slot: usize, timed: bool, record: impl FnOnce(&ID3D12GraphicsCommandList)) -> bool {
        let Slot { allocator, list, .. } = &self.slots[slot];
        let clock = self.clock.as_ref().filter(|_| timed);
        let stamp = slot as u32 * 2;
        // SAFETY: the card is done with the slot's last run.
        unsafe {
            if allocator.Reset().is_err() || list.Reset(allocator, None).is_err() {
                return false;
            }
            if let Some(clock) = clock {
                list.EndQuery(&clock.heap, D3D12_QUERY_TYPE_TIMESTAMP, stamp);
            }
            record(list);
            if let Some(clock) = clock {
                list.EndQuery(&clock.heap, D3D12_QUERY_TYPE_TIMESTAMP, stamp + 1);
                let to = u64::from(stamp) * 8;
                list.ResolveQueryData(&clock.heap, D3D12_QUERY_TYPE_TIMESTAMP, stamp, 2, &clock.back, to);
            }
            if list.Close().is_err() {
                return false;
            }
        }
        host.graphics_behind_compute();
        if host.run_own(list, &self.fence, self.sent + 1, None).is_err() {
            return false;
        }
        let timed = clock.is_some();
        self.sent += 1;
        self.slots[slot].sent = self.sent;
        self.slots[slot].timed = timed;
        true
    }

    /// Textures and NGX's feature for `shape`; it can be evaluated once the
    /// list that makes it has run.
    fn make(&mut self, host: &Host, shape: Shape, done: u64) -> Result<(), String> {
        self.clear();
        let free = || host.video_memory().map(|[budget, usage, ..]| budget.saturating_sub(usage));
        let before = free();
        if before.is_some_and(|free| free < FREE_LEAST) {
            return Err(format!("only {} MB are free on the graphics card", before.unwrap_or(0) >> 20));
        }
        let textures = Textures {
            shown: texture(host, shape.work, MODEL_FORMAT, READ)?,
            given: texture(host, shape.work, MODEL_FORMAT, WRITE)?,
            picture: Arc::new(HostTexture::own(texture(host, shape.size, shape.format, REST)?, REST.0 as u32)),
        };
        let ngx = ngx().ok_or("NGX is gone")?;
        let slot = self.slot(host, done).ok_or("no command list")?;
        let started = Instant::now();
        let mut params = std::ptr::null_mut();
        {
            let _held = lock();
            // SAFETY: the core's export; it writes the map's pointer.
            let result = unsafe { (ngx.allocate)(&mut params) };
            if !succeeded(result) || params.is_null() {
                return Err(format!("NGX gave no parameter map ({})", result_text(result)));
            }
        }
        let map = Map { params, layout: ngx.layout };
        let mut handle = std::ptr::null_mut();
        let mut result = 0;
        let ran = self.run(host, slot, false, |list| {
            let _held = lock();
            map.set_u32(c"CreationNodeMask", 1);
            map.set_u32(c"VisibilityNodeMask", 1);
            map.set_u32(c"DLSSNR.Width", shape.work[0]);
            map.set_u32(c"DLSSNR.Height", shape.work[1]);
            map.set_i32(c"DLSSNR.Hint.Render.Preset", PRESET);
            // SAFETY: the core's export, an open list and the map it gave.
            result = unsafe { (ngx.create)(list.as_raw(), FEATURE, params, &mut handle) };
        });
        // (Let go by its drop, behind the list, where it did not work.)
        let feature = Arc::new(Feature { handle: handle as usize, params: params as usize });
        let made = ran && succeeded(result) && !handle.is_null();
        let mb = |free: Option<u64>| free.map_or(-1, |free| (free >> 20) as i64);
        tracing::info!(
            result = %if succeeded(result) { format!("{result:#x}") } else { result_text(result) },
            ran,
            picture = ?shape.size,
            model = ?shape.work,
            format = shape.format.0,
            hdr = crate::hdr::hdr_active(),
            ms = started.elapsed().as_millis() as u64,
            free_mb_before = mb(before),
            free_mb_after = mb(free()),
            version = VERSION.get().map_or("unknown", String::as_str),
            loaded_is_the_players = ?loaded_is_own(),
            "DLSS 5: the feature was {}made",
            if made { "" } else { "not " }
        );
        if !made {
            self.keep((feature, textures));
            match result {
                NOT_SUPPORTED => refuse(Verdict::Card(result_text(result))),
                OUT_OF_DATE => refuse(Verdict::Driver(LEAST_DRIVER)),
                _ => {}
            }
            return Err(format!("NVIDIA's file could not be started ({})", result_text(result)));
        }
        self.textures = Some(Arc::new(textures));
        self.feature = Some((feature, self.sent));
        self.shape = Some(shape);
        Ok(())
    }

    fn report(&mut self) {
        if self.reported.elapsed() < REPORT_EVERY {
            return;
        }
        self.reported = Instant::now();
        let counts = std::mem::take(&mut self.counts);
        tracing::info!(
            pictures = counts.pictures,
            card_ms = format_args!("{:.2}", if counts.timed == 0 { -1.0 } else { counts.ms / counts.timed as f64 }),
            card_ms_most = format_args!("{:.2}", counts.ms_most),
            started_anew = counts.resets,
            without_inputs = counts.without_inputs,
            not_run = counts.not_run,
            without_an_interface_plane = counts.one_plane,
            "DLSS 5: the last minute"
        );
    }
}

/// NGX refused what it had offered: the menu says so from now on.
fn refuse(verdict: Verdict) {
    READY.store(false, Release);
    *held(&VERDICT) = Some(verdict);
}

fn texture(
    host: &Host,
    size: [u32; 2],
    format: DXGI_FORMAT,
    state: D3D12_RESOURCE_STATES,
) -> Result<ID3D12Resource, String> {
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
    let place = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain object creation.
    unsafe { host.device.CreateCommittedResource(&place, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made) }
        .map_err(|e| format!("no texture of {}x{} ({e})", size[0], size[1]))?;
    let made = made.ok_or("no texture")?;
    crate::hostmem::committed(crate::hostmem::Pool::FrameGen, &place, &made);
    Ok(made)
}

/// Whether the picture's format, as the window has it, is one the passes read
/// and write: with HDR only the ten-bit one, which then holds PQ.
fn takes(format: DXGI_FORMAT, hdr: bool) -> bool {
    format == DXGI_FORMAT_R10G10B10A2_UNORM
        || (!hdr && matches!(format, DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM))
}

/// What the evaluation is told. The strengths are the defaults of NVIDIA's own
/// renderer; no mask and no interface is given.
fn set_evaluation(map: &Map, textures: &Textures, inputs: &NrInputs, work: [u32; 2], reset: bool) {
    let finite = |v: f32, or: f32| if v.is_finite() { v } else { or };
    let scale = |v: f32| if v == 0.0 { 1.0 } else { finite(v, 1.0) };
    map.set_resource(c"DLSSNR.Color", textures.shown.as_raw());
    map.set_resource(c"DLSSNR.Output", textures.given.as_raw());
    map.set_resource(c"DLSSNR.Depth", inputs.copies.depth().as_raw());
    map.set_resource(c"DLSSNR.MVec", inputs.copies.vectors().as_raw());
    for name in [
        c"DLSSNR.Backbuffer",
        c"DLSSNR.BidirectionalDistortionField",
        c"DLSSNR.ControlMask",
        c"DLSSNR.UI",
        c"DLSSNR.UIAlpha",
    ] {
        map.set_resource(name, std::ptr::null_mut());
    }
    for (x, y, width, height, size) in [
        (
            c"DLSSNR.ColorSubrectBaseX",
            c"DLSSNR.ColorSubrectBaseY",
            c"DLSSNR.ColorSubrectWidth",
            c"DLSSNR.ColorSubrectHeight",
            work,
        ),
        (
            c"DLSSNR.OutputSubrectBaseX",
            c"DLSSNR.OutputSubrectBaseY",
            c"DLSSNR.OutputSubrectWidth",
            c"DLSSNR.OutputSubrectHeight",
            work,
        ),
        (
            c"DLSSNR.DepthSubrectBaseX",
            c"DLSSNR.DepthSubrectBaseY",
            c"DLSSNR.DepthSubrectWidth",
            c"DLSSNR.DepthSubrectHeight",
            inputs.render,
        ),
        (
            c"DLSSNR.MVecSubrectBaseX",
            c"DLSSNR.MVecSubrectBaseY",
            c"DLSSNR.MVecSubrectWidth",
            c"DLSSNR.MVecSubrectHeight",
            inputs.vectors_size,
        ),
    ] {
        map.set_u32(x, 0);
        map.set_u32(y, 0);
        map.set_u32(width, size[0]);
        map.set_u32(height, size[1]);
    }
    map.set_f32(c"DLSSNR.MVecScaleX", scale(inputs.vectors_scale[0]));
    map.set_f32(c"DLSSNR.MVecScaleY", scale(inputs.vectors_scale[1]));
    map.set_f32(c"Jitter.Offset.X", finite(inputs.jitter[0], 0.0));
    map.set_f32(c"Jitter.Offset.Y", finite(inputs.jitter[1], 0.0));
    map.set_i32(c"DLSSNR.Enabled", 1);
    map.set_i32(c"DLSSNR.Reset", i32::from(reset));
    map.set_i32(c"DLSSNR.DepthInverted", i32::from(inputs.depth_inverted));
    map.set_i32(c"DLSSNR.UICorrection", 0);
    map.set_f32(c"DLSSNR.Intensity", 1.0);
    map.set_f32(c"DLSSNR.LocalStructureStrength", 0.7);
    map.set_f32(c"DLSSNR.LocalToneStrength", 0.3);
    map.set_f32(c"DLSSNR.SkinStructureStrength", 0.5);
    map.set_i32(c"DLSSNR.UseAutoMask", 1);
    map.set_i32(c"DLSSNR.MaskBlendMode", 0);
    map.set_u32(c"DLSSNR.Style", 0);
}

/// The title presents `shown`, of `size`, which the window reads as `format`;
/// `one_plane`: with nothing over it. Back: the picture to go on with in its
/// place, in the common layout. `None`: the title's.
#[inline]
pub(crate) fn present(
    host: &Host,
    shown: &HostTexture,
    size: [u32; 2],
    format: DXGI_FORMAT,
    one_plane: bool,
) -> Option<Arc<HostTexture>> {
    if !LIVE.load(Relaxed) {
        return None;
    }
    present_live(host, shown, size, format, one_plane)
}

#[inline(never)]
fn present_live(
    host: &Host,
    shown: &HostTexture,
    size: [u32; 2],
    format: DXGI_FORMAT,
    one_plane: bool,
) -> Option<Arc<HostTexture>> {
    let mut guard = held(&SESSION);
    let wanted = needs_inputs();
    if !wanted || !crate::dlss::on() {
        if let Some(session) = guard.as_mut() {
            session.clear();
            if session.land() < session.sent {
                // The card is still at it: looked at again at the next present.
                return None;
            }
            *guard = None;
            crate::dlssfg::nr_let_go();
        }
        if !wanted {
            LIVE.store(false, Release);
            // Turned on in between.
            if needs_inputs() {
                LIVE.store(true, Release);
            }
        }
        return None;
    }
    let session = match &mut *guard {
        Some(session) => session,
        empty => match Session::new(host) {
            Ok(made) => empty.insert(made),
            Err(why) => {
                stop(why);
                return None;
            }
        },
    };
    session.report();
    let done = session.land();
    let dispatches = DISPATCHES.load(Acquire);
    let inputs = if dispatches == session.seen { None } else { crate::dlssfg::nr_inputs() };
    let Some(inputs) = inputs else {
        // A menu, a film, a load: the title's picture, and a new start behind it.
        session.counts.without_inputs += 1;
        session.anew = true;
        return None;
    };
    session.seen = dispatches;
    session.anew |= RESET.swap(false, Relaxed) || inputs.cut;
    let hdr = crate::hdr::hdr_active();
    if !takes(format, hdr) {
        // (It can differ for a frame while HDR is turned on or off.)
        session.anew = true;
        session.failures += 1;
        if session.failures >= FAILURES_MOST * 8 {
            stop(format!("it cannot take the picture's format ({})", format.0));
        }
        return None;
    }
    let shape = Shape { size, work: work_size(size, scale()), format };
    if session.shape != Some(shape) {
        if let Err(why) = session.make(host, shape, done) {
            stop(why);
        }
        return None;
    }
    let (feature, made_at) = session.feature.clone()?;
    if done < made_at {
        return None;
    }
    let textures = session.textures.clone()?;
    let ngx = ngx()?;
    let Some(slot) = session.slot(host, done) else {
        session.counts.not_run += 1;
        session.anew = true;
        return None;
    };
    let reset = session.anew;
    let constants = Constants {
        hdr: u32::from(hdr),
        direct: u32::from(size == shape.work && format != DXGI_FORMAT_R10G10B10A2_UNORM),
        same_size: u32::from(size == shape.work),
        src: size,
        work: shape.work,
        white: crate::hdr::paper_white(),
        max_ratio: HDR_RATIO_MOST,
        ..Default::default()
    };
    let (there, back) = crate::barriers::bracket(shown, crate::barriers::ACCESS_SHADER_RESOURCE);
    let table = slot as u32 * 2;
    // (Shares of the session's own, which the run below borrows.)
    let Passes { root, pipeline, heap, cpu, gpu, step } = &session.passes;
    let passes =
        Passes { root: root.clone(), pipeline: pipeline.clone(), heap: heap.clone(), cpu: *cpu, gpu: *gpu, step: *step };
    let mut result = 0;
    let ran = session.run(host, slot, true, |list| {
        crate::barriers::record_textures(list, &there);
        // SAFETY: an open list; the title's picture where shaders read it, our
        // textures in their states of rest, which they are left in, and the
        // slot's own part of the heap.
        unsafe {
            list.ResourceBarrier(&[transition(&textures.shown, READ, WRITE)]);
            let picture = Some((&shown.texture, format));
            let into = (&textures.shown, MODEL_FORMAT);
            passes.record(&host.device, list, table, [picture, None, None], into, &constants, shape.work);
            list.ResourceBarrier(&[transition(&textures.shown, WRITE, READ)]);
            {
                let _held = lock();
                let map = Map { params: feature.params as *mut Params, layout: ngx.layout };
                set_evaluation(&map, &textures, &inputs, shape.work, reset);
                result = (ngx.evaluate)(list.as_raw(), feature.handle as *const c_void, map.params, std::ptr::null());
            }
            if succeeded(result) {
                let ours = &textures.picture.texture;
                list.ResourceBarrier(&[transition(&textures.given, WRITE, READ), transition(ours, REST, WRITE)]);
                let read = [picture, Some((&textures.shown, MODEL_FORMAT)), Some((&textures.given, MODEL_FORMAT))];
                let behind = Constants { mode: 1, ..constants };
                passes.record(&host.device, list, table + 1, read, (ours, format), &behind, size);
                list.ResourceBarrier(&[transition(&textures.given, READ, WRITE), transition(ours, WRITE, REST)]);
            }
        }
        crate::barriers::record_textures(list, &back);
    });
    session.keep((feature, textures.clone(), inputs.copies.clone(), shown.texture.clone()));
    if !ran || !succeeded(result) {
        session.counts.not_run += 1;
        session.anew = true;
        session.failures += 1;
        if session.failures >= FAILURES_MOST {
            let why = if ran { result_text(result) } else { "a command list did not run".to_owned() };
            stop(format!("{FAILURES_MOST} pictures in a row failed, the last: {why}"));
        }
        return None;
    }
    session.failures = 0;
    session.anew = false;
    session.counts.pictures += 1;
    session.counts.resets += u64::from(reset);
    session.counts.one_plane += u64::from(one_plane);
    if !RUNS.swap(true, Relaxed) {
        tracing::info!(
            picture = ?size,
            model = ?shape.work,
            depth = ?inputs.render,
            motion_vectors = ?inputs.vectors_size,
            hdr,
            one_plane,
            "DLSS 5: running, the first picture was sent to the card"
        );
    }
    Some(textures.picture.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_folder_is_the_launchers_wherever_the_program_lies_in_it() {
        let folder = Path::new(r"D:\Xiaohu\nvidia-sdk\DLSS5");
        assert_eq!(own_folder(Path::new(r"D:\Xiaohu\target\release")), folder);
        assert_eq!(own_folder(Path::new(r"D:\Xiaohu\Target\Debug")), folder);
        assert_eq!(own_folder(Path::new(r"D:\Xiaohu")), folder);
        // Only both names together are the build's folders.
        assert_eq!(own_folder(Path::new(r"D:\game\release")), Path::new(r"D:\game\release\nvidia-sdk\DLSS5"));
    }

    #[test]
    fn only_a_signed_file_in_its_own_folder_is_taken() {
        let root = std::env::temp_dir().join(format!("xiaohu-dlss5-look-{}", std::process::id()));
        let (own, other) = (root.join("own"), root.join("other"));
        for dir in [&own, &other] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let others = [other.clone()];
        let good = |_: &Path| Ok(());
        let never = |_: &Path| -> Result<(), String> { panic!("no file, and one was looked at") };
        assert_eq!(look(&own, &others, never), Verdict::NoFile);
        // One elsewhere does not stand in for it.
        std::fs::write(other.join(FILE), b"x").unwrap();
        assert_eq!(look(&own, &others, never), Verdict::NoFile);
        std::fs::write(own.join(FILE), b"x").unwrap();
        assert_eq!(look(&own, &others, good), Verdict::Waiting);
        // NGX could take the one elsewhere: it must be signed as well.
        let own_only = |path: &Path| if path.starts_with(&own) { Ok(()) } else { Err("no signature".to_owned()) };
        assert_eq!(look(&own, &others, own_only), Verdict::NotSigned("no signature".to_owned()));
        // Windows' own answer for a file that is no program.
        assert!(verify_nvidia_signed(&own.join(FILE)).is_err());
        assert!(matches!(look(&own, &[], verify_nvidia_signed), Verdict::NotSigned(_)));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_file_signed_by_another_maker_is_not_nvidias() {
        // Signed by Microsoft in the file itself, on every Windows with it.
        let edge = Path::new(r"C:\Program Files (x86)\Microsoft\EdgeUpdate\MicrosoftEdgeUpdate.exe");
        if edge.is_file() {
            assert!(verify_nvidia_signed(edge).is_err());
        }
    }

    #[test]
    fn ngxs_answer_is_told_in_the_four_ways_the_menu_has() {
        let answer = |available, old_driver, least_driver, init_result| Answer {
            available: Some(available),
            old_driver: Some(old_driver),
            least_driver,
            init_result,
        };
        let new = Some(62147);
        assert_eq!(judge(&answer(1, 0, None, Some(1)), new), Verdict::Ready);
        // NGX decides: what it offers on an older driver than NVIDIA named runs.
        assert_eq!(judge(&answer(1, 0, None, Some(1)), Some(61088)), Verdict::Ready);
        // Its own least version is said where it has one, else NVIDIA's.
        assert_eq!(judge(&answer(0, 1, Some((620, 5)), None), new), Verdict::Driver(62005));
        assert_eq!(judge(&answer(0, 1, Some((0, 0)), None), new), Verdict::Driver(LEAST_DRIVER));
        assert_eq!(judge(&answer(0, 0, None, Some(OUT_OF_DATE as i32)), new), Verdict::Driver(LEAST_DRIVER));
        // An old driver may not know the feature at all.
        assert_eq!(judge(&Answer::default(), Some(60000)), Verdict::Driver(LEAST_DRIVER));
        // The card.
        let refused = judge(&answer(0, 0, None, Some(NOT_SUPPORTED as i32)), new);
        assert!(matches!(&refused, Verdict::Card(why) if why.contains("0xbad00001")), "{refused:?}");
        assert!(matches!(judge(&Answer::default(), None), Verdict::Card(_)));
        assert_eq!(version_text(LEAST_DRIVER), "616.64");
        assert_eq!(version_text(62005), "620.05");
    }

    #[test]
    fn the_scale_is_a_part_or_a_percentage() {
        for (text, want) in [("0.75", 0.75), ("75%", 0.75), (" 50 ", 0.5), ("1", 1.0), ("100%", 1.0), ("0.01", 0.25)] {
            assert_eq!(scale_of(Some(text)), want, "{text}");
        }
        for text in [None, Some(""), Some("half"), Some("-1"), Some("0"), Some("NaN")] {
            assert_eq!(scale_of(text), 1.0, "{text:?}");
        }
        assert_eq!(work_size([2560, 1440], 1.0), [2560, 1440]);
        assert_eq!(work_size([1919, 1081], 1.0), [1919, 1081]);
        assert_eq!(work_size([1920, 1080], 0.75), [1440, 810]);
        assert_eq!(work_size([1921, 1083], 0.5), [960, 542]);
        assert_eq!(work_size([100, 50], 0.25), [64, 50]);
    }

    #[test]
    fn with_hdr_only_the_ten_bit_picture_is_taken() {
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16G16B16A16_FLOAT;
        for format in [DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_B8G8R8A8_UNORM] {
            assert!(takes(format, false) && !takes(format, true));
        }
        assert!(takes(DXGI_FORMAT_R10G10B10A2_UNORM, false) && takes(DXGI_FORMAT_R10G10B10A2_UNORM, true));
        assert!(!takes(DXGI_FORMAT_R16G16B16A16_FLOAT, false));
    }

    /// The states are the process's: one test for all of them.
    #[test]
    fn off_costs_a_flag_and_a_new_start_clears_why_it_stopped() {
        assert!(!LIVE.load(Relaxed) && !needs_inputs());
        note_submitted(true);
        assert_eq!((DISPATCHES.load(Relaxed), RESET.load(Relaxed)), (0, false));
        let mut folders = vec![PathBuf::from("a")];
        before_ngx(&mut folders);
        assert_eq!(folders.len(), 1);
        assert!(held(&VERDICT).is_none(), "nothing is looked for with it off");
        ask(false);
        assert!(!LIVE.load(Relaxed));
        assert_eq!(status(), "");

        ask(true);
        assert!(LIVE.load(Relaxed) && !needs_inputs(), "not before NGX said yes");
        *held(&VERDICT) = Some(Verdict::Ready);
        READY.store(true, Relaxed);
        assert!(needs_inputs());
        note_submitted(true);
        assert_eq!((DISPATCHES.load(Relaxed), RESET.load(Relaxed)), (1, true));
        stop("a test".to_owned());
        assert!(!needs_inputs());
        assert!(status().contains("a test"), "{}", status());
        ask(true);
        assert!(!needs_inputs(), "asked for already: still stopped");
        ask(false);
        ask(true);
        assert!(needs_inputs());
        for (verdict, key) in [
            (Verdict::NoFile, "status.dlss_nr_no_file"),
            (Verdict::NotSigned(String::new()), "status.dlss_nr_not_signed"),
            (Verdict::Card(String::new()), "status.dlss_nr_card"),
            (Verdict::Waiting, "status.dlss_nr_no_dlss"),
        ] {
            *held(&VERDICT) = Some(verdict);
            assert_eq!(status(), xiaohu_core::i18n::text(key));
            assert_ne!(status(), key, "no text for {key}");
        }
        *held(&VERDICT) = Some(Verdict::Driver(LEAST_DRIVER));
        assert!(status().contains("616.64"), "{}", status());

        ask(false);
        *held(&VERDICT) = None;
        READY.store(false, Relaxed);
        LIVE.store(false, Relaxed);
        RESET.store(false, Relaxed);
        DISPATCHES.store(0, Relaxed);
    }

    #[test]
    fn the_passes_compile() {
        crate::host::compile(include_str!("dlss_nr.hlsl"), windows::core::s!("main"), windows::core::s!("cs_5_1"))
            .expect("dlss_nr.hlsl");
    }
}
