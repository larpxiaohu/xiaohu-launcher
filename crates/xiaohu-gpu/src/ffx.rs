//! AMD's FidelityFX runtime on the host: the loader
//! `amd_fidelityfx_loader_dx12.dll` and the effect libraries beside it
//! (`amd_fidelityfx_upscaler_dx12.dll`, `amd_fidelityfx_framegeneration_dx12.dll`),
//! discovered from `XIAOHU_FSR_PATH`, `VICTORY_AMD_SDK_DIR`, `VICTORY_FSR_DIR`,
//! `VICTORY_FIDELITYFX_DIR`, or Xiaohu's default `amd-sdk\FidelityFX\bin` and
//! `fidelityfx` folders. FSR upscaling ([`crate::dlss`]) and FSR frame
//! generation ([`crate::dlssfg`]) call it through [`api`].
//!
//! The runtime is loaded and called by function pointer, not linked:
//! nothing of AMD's is part of this program. Its API is the public one of
//! the SDK's headers (`ffx_api.h`, `dx12/ffx_api_dx12.h`, `ffx_upscale.h`,
//! `ffx_framegeneration.h`): five calls taking chains of descriptions, each
//! headed by its type and the next in the chain. The loader picks, for each
//! effect, the newest version the device has (FSR 4 on the AMD cards that
//! have it, else FSR 3.1); [`prepare`] says which versions it offers.
//!
//! Provider semver selection (`pick_provider`) and bounded version queries
//! incorporate improvements ported from Darner contributors (`GPL-3.0-or-later`).

use std::ffi::{OsStr, c_void};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

use windows::core::Interface;

/// `ffxReturnCode_t` values (`FfxApiReturnCodes`).
pub const OK: u32 = 0;
pub const ERROR: u32 = 1;
pub const UNKNOWN_DESCTYPE: u32 = 2;
pub const PARAMETER: u32 = 6;

/// Description types (`ffx_api.h`, `ffx_api_dx12.h`, `ffx_upscale.h`,
/// `ffx_framegeneration.h`, FidelityFX SDK v2.4.0).
pub const QUERY_GET_VERSIONS: u64 = 4;
pub const OVERRIDE_VERSION: u64 = 5;
pub const QUERY_GET_PROVIDER_VERSION: u64 = 6;
pub const CREATE_BACKEND_DX12: u64 = 0x0000_0002;
pub const CREATE_UPSCALE: u64 = 0x0001_0000;
pub const DISPATCH_UPSCALE: u64 = 0x0001_0001;
pub const QUERY_UPSCALE_JITTER_PHASE_COUNT: u64 = 0x0001_0004;
pub const QUERY_UPSCALE_JITTER_OFFSET: u64 = 0x0001_0005;
pub const QUERY_UPSCALE_GPU_MEMORY: u64 = 0x0001_0008;
pub const QUERY_UPSCALE_RESOURCE_REQUIREMENTS: u64 = 0x0001_000A;
pub const CREATE_UPSCALE_VERSION: u64 = 0x0001_000B;
pub const CREATE_FRAMEGENERATION: u64 = 0x0002_0001;
pub const CONFIGURE_FRAMEGENERATION: u64 = 0x0002_0002;
pub const DISPATCH_FRAMEGENERATION: u64 = 0x0002_0003;
pub const DISPATCH_FRAMEGENERATION_PREPARE: u64 = 0x0002_0004;
pub const QUERY_FRAMEGENERATION_GPU_MEMORY_USAGE: u64 = 0x0002_0007;
pub const CREATE_FRAMEGENERATION_HUDLESS: u64 = 0x0002_0009;
pub const DISPATCH_FRAMEGENERATION_PREPARE_CAMERAINFO: u64 = 0x0002_000A;
pub const DISPATCH_FRAMEGENERATION_PREPARE_V2: u64 = 0x0002_000C;
pub const CREATE_FRAMEGENERATION_VERSION: u64 = 0x0002_000E;

/// `FfxApiResourceState`: the state a resource named in a description is
/// in, and is left in, around the call that records with it.
pub const STATE_COMMON: u32 = 1 << 0;
pub const STATE_UNORDERED_ACCESS: u32 = 1 << 1;
pub const STATE_COMPUTE_READ: u32 = 1 << 2;
pub const STATE_PIXEL_READ: u32 = 1 << 3;
pub const STATE_PIXEL_COMPUTE_READ: u32 = STATE_PIXEL_READ | STATE_COMPUTE_READ;
pub const STATE_COPY_SRC: u32 = 1 << 4;
pub const STATE_COPY_DEST: u32 = 1 << 5;
pub const STATE_INDIRECT_ARGUMENT: u32 = 1 << 6;
pub const STATE_RENDER_TARGET: u32 = 1 << 8;
pub const STATE_DEPTH_ATTACHMENT: u32 = 1 << 9;

const LOADER_DLL: &str = "amd_fidelityfx_loader_dx12.dll";
const UPSCALER_DLL: &str = "amd_fidelityfx_upscaler_dx12.dll";
const FRAMEGEN_DLL: &str = "amd_fidelityfx_framegeneration_dx12.dll";
const MAX_PROVIDERS: u64 = 64;

/// `FfxApiResourceDescription`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ResourceDescription {
    pub kind: u32,
    pub format: u32,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub mip_count: u32,
    pub flags: u32,
    pub usage: u32,
}

/// `FfxApiResource`: a resource named in a description.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Resource {
    pub resource: *mut c_void,
    pub description: ResourceDescription,
    pub state: u32,
}

impl Resource {
    /// None named.
    pub const NONE: Resource = Resource {
        resource: std::ptr::null_mut(),
        description: ResourceDescription { kind: 0, format: 0, width: 0, height: 0, depth: 0, mip_count: 0, flags: 0, usage: 0 },
        state: 0,
    };
}

/// `ffxApiGetSurfaceFormatDX12`: a DXGI format as the runtime names it
/// (0, unknown, for the ones it has none for).
pub fn surface_format(format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT) -> u32 {
    use windows::Win32::Graphics::Dxgi::Common::*;
    match format {
        DXGI_FORMAT_R32G32B32A32_TYPELESS => 1,
        DXGI_FORMAT_R32G32B32A32_UINT => 2,
        DXGI_FORMAT_R32G32B32A32_FLOAT => 3,
        DXGI_FORMAT_R16G16B16A16_FLOAT => 4,
        DXGI_FORMAT_R32G32_FLOAT => 6,
        DXGI_FORMAT_X32_TYPELESS_G8X24_UINT | DXGI_FORMAT_X24_TYPELESS_G8_UINT | DXGI_FORMAT_R8_UINT => 7,
        DXGI_FORMAT_R24G8_TYPELESS | DXGI_FORMAT_D24_UNORM_S8_UINT | DXGI_FORMAT_R24_UNORM_X8_TYPELESS | DXGI_FORMAT_R32_UINT => 8,
        DXGI_FORMAT_R8G8B8A8_TYPELESS => 9,
        DXGI_FORMAT_R8G8B8A8_UNORM => 10,
        DXGI_FORMAT_R8G8B8A8_SNORM => 11,
        DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => 12,
        DXGI_FORMAT_B8G8R8A8_TYPELESS => 13,
        DXGI_FORMAT_B8G8R8A8_UNORM => 14,
        DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => 15,
        DXGI_FORMAT_R11G11B10_FLOAT => 16,
        DXGI_FORMAT_R10G10B10A2_UNORM => 17,
        DXGI_FORMAT_R16G16_FLOAT => 18,
        DXGI_FORMAT_R16G16_UINT => 19,
        DXGI_FORMAT_R16_FLOAT => 21,
        DXGI_FORMAT_R16_UINT => 22,
        DXGI_FORMAT_D16_UNORM | DXGI_FORMAT_R16_UNORM => 23,
        DXGI_FORMAT_R16_SNORM => 24,
        DXGI_FORMAT_R8_UNORM | DXGI_FORMAT_A8_UNORM => 25,
        DXGI_FORMAT_R8G8_UNORM => 26,
        DXGI_FORMAT_R8G8_UINT => 27,
        DXGI_FORMAT_R32G8X24_TYPELESS
        | DXGI_FORMAT_D32_FLOAT_S8X24_UINT
        | DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS
        | DXGI_FORMAT_D32_FLOAT
        | DXGI_FORMAT_R32_FLOAT => 28,
        DXGI_FORMAT_R9G9B9E5_SHAREDEXP => 29,
        DXGI_FORMAT_R16G16B16A16_TYPELESS => 30,
        DXGI_FORMAT_R32G32_TYPELESS => 31,
        DXGI_FORMAT_R10G10B10A2_TYPELESS => 32,
        DXGI_FORMAT_R16G16_TYPELESS => 33,
        DXGI_FORMAT_R16_TYPELESS => 34,
        DXGI_FORMAT_R8_TYPELESS => 35,
        DXGI_FORMAT_R8G8_TYPELESS => 36,
        DXGI_FORMAT_R32_TYPELESS => 37,
        DXGI_FORMAT_R8_SNORM => 39,
        _ => 0,
    }
}

/// `ffxApiGetResourceDX12`: a texture of the host device in `state`, as a
/// description names it.
pub fn resource(texture: &windows::Win32::Graphics::Direct3D12::ID3D12Resource, state: u32) -> Resource {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_DIMENSION_TEXTURE1D, D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_DIMENSION_TEXTURE3D,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    };
    use windows::Win32::Graphics::Dxgi::Common::*;
    // SAFETY: a live resource.
    let desc = unsafe { texture.GetDesc() };
    /// `FfxApiResourceUsage`.
    const DEPTH_TARGET: u32 = 1 << 2;
    const STENCIL_TARGET: u32 = 1 << 5;
    const UAV: u32 = 1 << 1;
    let mut usage = match desc.Format {
        DXGI_FORMAT_D16_UNORM | DXGI_FORMAT_D32_FLOAT => DEPTH_TARGET,
        DXGI_FORMAT_D24_UNORM_S8_UINT | DXGI_FORMAT_D32_FLOAT_S8X24_UINT => DEPTH_TARGET | STENCIL_TARGET,
        _ => 0,
    };
    if desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS) {
        usage |= UAV;
    }
    // `FfxApiResourceType` (`ffxApiGetResourceDX12`): buffer 0, 1D 1, 2D 2,
    // cube 3 (a 2D texture of six layers), 3D 4.
    let kind = match (desc.Dimension, desc.DepthOrArraySize) {
        (D3D12_RESOURCE_DIMENSION_TEXTURE1D, _) => 1,
        (D3D12_RESOURCE_DIMENSION_TEXTURE2D, 6) => 3,
        (D3D12_RESOURCE_DIMENSION_TEXTURE2D, _) => 2,
        (D3D12_RESOURCE_DIMENSION_TEXTURE3D, _) => 4,
        _ => 0,
    };
    Resource {
        resource: texture.as_raw(),
        description: ResourceDescription {
            kind,
            format: surface_format(desc.Format),
            width: desc.Width as u32,
            height: desc.Height,
            depth: u32::from(desc.DepthOrArraySize),
            mip_count: u32::from(desc.MipLevels),
            flags: 0,
            usage,
        },
        state,
    }
}

/// `ffxApiHeader`: every description starts with one.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Header {
    pub kind: u64,
    pub next: *mut Header,
}

impl Header {
    pub const fn new(kind: u64) -> Self {
        Self { kind, next: std::ptr::null_mut() }
    }
}

/// `ffxCreateBackendDX12Desc`: chained to an effect's creation, the device
/// it runs on.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct BackendDx12 {
    pub header: Header,
    pub device: *mut c_void,
}

/// `ffxQueryDescGetVersions`.
#[repr(C)]
struct GetVersions {
    header: Header,
    create_desc_type: u64,
    device: *mut c_void,
    count: *mut u64,
    ids: *mut u64,
    names: *mut *const u8,
}

/// `ffxOverrideVersion`: chained to a creation description to pick a specific
/// provider ID returned by [`versions`].
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct OverrideVersion {
    pub header: Header,
    pub version_id: u64,
}

/// `ffxQueryGetProviderVersion`.
#[repr(C)]
pub struct ProviderVersion {
    pub header: Header,
    pub id: u64,
    pub name: *const u8,
}

const _: () = {
    assert!(std::mem::size_of::<OverrideVersion>() == 24);
    assert!(std::mem::size_of::<ProviderVersion>() == 32);
};

pub type Context = *mut c_void;
type Create = unsafe extern "C" fn(*mut Context, *mut Header, *const c_void) -> u32;
type Destroy = unsafe extern "C" fn(*mut Context, *const c_void) -> u32;
type Configure = unsafe extern "C" fn(*mut Context, *const Header) -> u32;
type Query = unsafe extern "C" fn(*mut Context, *mut Header) -> u32;
type Dispatch = unsafe extern "C" fn(*mut Context, *const Header) -> u32;

/// The runtime's five calls. A context is not thread-safe
/// (`frame-interpolation-api.md`, "Thread safety"): each is used under a
/// lock of its own.
pub struct Api {
    pub create: Create,
    pub destroy: Destroy,
    pub configure: Configure,
    pub query: Query,
    pub dispatch: Dispatch,
}

static API: OnceLock<Api> = OnceLock::new();
static LOADER_DIR: OnceLock<PathBuf> = OnceLock::new();
static SAFE_SWITCH: OnceLock<bool> = OnceLock::new();
/// Serializes FidelityFX context creation and destruction across FSR upscaler
/// (`crate::fsr`) and FSR frame generation (`crate::fsrfg`) when
/// `XIAOHU_FSR_SAFE_SWITCH` is enabled so background `xiaohu-land`/`xiaohu-drop`/
/// `xiaohu-frame-pacer` teardowns can never overlap `ffxCreateContext`.
///
/// Lock order: `dlssfg::PRESENTING` -> `LIFECYCLE_LOCK` -> `intelgen::IGC_LOCK`.
/// Never acquired while holding `host::LINE` or `fsr::RETIRE_TRACKER`.
static LIFECYCLE_LOCK: Mutex<()> = Mutex::new(());

/// Parses `XIAOHU_FSR_SAFE_SWITCH` (alias `VICTORY_FSR_SAFE_SWITCH`, default ON).
/// `0` / `off` / `false` / `no` disables it; unset or empty keeps it ON.
pub(crate) fn parse_safe_switch(primary: Option<&OsStr>, alias: Option<&OsStr>) -> bool {
    fn non_empty<'a>(v: Option<&'a OsStr>) -> Option<&'a OsStr> {
        v.filter(|raw| raw.to_str().is_none_or(|s| !s.trim().is_empty()))
    }
    let Some(raw) = non_empty(primary).or_else(|| non_empty(alias)) else {
        return true;
    };
    let Some(text) = raw.to_str() else {
        tracing::warn!("XIAOHU_FSR_SAFE_SWITCH: {raw:?} is not Unicode text, read as off; use 1 or 0");
        return false;
    };
    let trimmed = text.trim();
    let word = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .map(str::trim)
        .unwrap_or(trimmed);
    if word.is_empty()
        || word == "1"
        || word.eq_ignore_ascii_case("on")
        || word.eq_ignore_ascii_case("true")
        || word.eq_ignore_ascii_case("yes")
    {
        true
    } else if word == "0"
        || word.eq_ignore_ascii_case("off")
        || word.eq_ignore_ascii_case("false")
        || word.eq_ignore_ascii_case("no")
    {
        false
    } else {
        tracing::warn!("XIAOHU_FSR_SAFE_SWITCH: {raw:?} is not a switch word, read as on; use 1 or 0");
        true
    }
}

/// Whether the safe FSR quality-change teardown and FidelityFX lifecycle lock
/// are active (`XIAOHU_FSR_SAFE_SWITCH`, alias `VICTORY_FSR_SAFE_SWITCH`,
/// default ON; `=0` restores exact previous behaviour).
#[inline]
pub(crate) fn safe_switch() -> bool {
    *SAFE_SWITCH.get_or_init(|| {
        let on = parse_safe_switch(
            std::env::var_os("XIAOHU_FSR_SAFE_SWITCH").as_deref(),
            std::env::var_os("VICTORY_FSR_SAFE_SWITCH").as_deref(),
        );
        tracing::info!(
            on,
            "FSR: safe quality-switch teardown and FidelityFX lifecycle serialization (XIAOHU_FSR_SAFE_SWITCH)"
        );
        on
    })
}

/// Acquires the process-wide FidelityFX context lifecycle lock (`create` /
/// `destroy`) when `XIAOHU_FSR_SAFE_SWITCH` is enabled; `None` when disabled.
#[inline]
pub(crate) fn lifecycle_lock() -> Option<MutexGuard<'static, ()>> {
    safe_switch().then(|| LIFECYCLE_LOCK.lock().unwrap_or_else(|e| e.into_inner()))
}

/// The runtime, once [`prepare`] loaded it.
pub fn api() -> Option<&'static Api> {
    API.get()
}

/// The resolved directory from which AMD's FidelityFX DLLs were loaded, if ready.
pub fn loader_dir() -> Option<&'static Path> {
    LOADER_DIR.get().map(PathBuf::as_path)
}

/// A [`BackendDx12`] for the host device; `None` before the device is made.
pub fn backend() -> Option<BackendDx12> {
    let host = crate::host::host()?;
    Some(BackendDx12 { header: Header::new(CREATE_BACKEND_DX12), device: host.device.as_raw() })
}

fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.encode_wide().chain(Some(0)).collect()
}

fn export(module: usize, name: &std::ffi::CStr) -> Result<usize, String> {
    use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
    // SAFETY: a loaded module and a terminated name.
    match unsafe { GetProcAddress(module as _, name.as_ptr().cast()) } {
        Some(f) => Ok(f as usize),
        None => Err(format!("the FidelityFX loader has no {}", name.to_string_lossy())),
    }
}

/// Parses a FidelityFX provider version string like `"4.1.2"`, `"4.0.2"`, or `"3.1.6"`.
pub fn parse_semver(name: &str) -> Option<(u32, u32, u32)> {
    let mut parts = name.trim().split('.').map(|n| n.parse::<u32>().ok());
    Some((parts.next()??, parts.next()??, parts.next().flatten().unwrap_or(0)))
}

/// Picks the best FidelityFX provider from `offered` (`(id, name)` pairs from [`versions`]).
///
/// - When `max_major` is `None`: prefers the newest `4.x` provider (FSR 4 on RDNA 4, or
///   INT8 FSR 4 where exposed on RDNA 2/3/3.5), then the newest `3.1.x` provider, else the
///   first offered entry.
/// - When `max_major` is `Some(cap)` (e.g. `Some(3)` for analytical FSR 3): prefers the
///   newest provider with `major <= cap` (prioritising `3.1+` when `cap >= 3`).
///
/// Ported from Darner contributors (`GPL-3.0-or-later`).
pub fn pick_provider<'a>(offered: &'a [(u64, String)], max_major: Option<u32>) -> Option<(u64, &'a str)> {
    let best = |want: &dyn Fn((u32, u32, u32)) -> bool| {
        offered
            .iter()
            .filter_map(|(id, name)| {
                (*id != 0)
                    .then(|| parse_semver(name).filter(|&v| want(v)).map(|v| (v, *id, name.as_str())))
                    .flatten()
            })
            .max_by_key(|(v, _, _)| *v)
            .map(|(_, id, name)| (id, name))
    };
    match max_major {
        None => best(&|(maj, _, _)| maj >= 4)
            .or_else(|| best(&|(maj, min, _)| maj == 3 && min >= 1))
            .or_else(|| offered.iter().find(|(id, _)| *id != 0).map(|(id, name)| (*id, name.as_str()))),
        Some(cap) => best(&|(maj, min, _)| maj <= cap && (maj < 3 || min >= 1))
            .or_else(|| best(&|(maj, _, _)| maj <= cap)),
    }
}

/// The providers of `offered` of major version `cap` at most, newest first.
pub(crate) fn within(offered: &[(u64, String)], cap: u32) -> Vec<(u64, &str)> {
    let mut fit: Vec<((u32, u32, u32), u64, &str)> = offered
        .iter()
        .filter(|(id, _)| *id != 0)
        .filter_map(|(id, name)| Some((parse_semver(name)?, *id, name.as_str())))
        .filter(|(version, _, _)| version.0 <= cap)
        .collect();
    fit.sort_by(|a, b| b.0.cmp(&a.0));
    fit.into_iter().map(|(_, id, name)| (id, name)).collect()
}

/// `XIAOHU_FSR_KEEP_TO_VERSION` (on): where FSR 4 is ruled out (asked for 3.1,
/// or a picture FSR 4 generates no frames for), a refused provider is followed
/// by the older ones alone, not by the loader's default, which is FSR 4.
pub(crate) fn keep_to_version() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool_alias(
        &ON,
        "XIAOHU_FSR_KEEP_TO_VERSION",
        "VICTORY_FSR_KEEP_TO_VERSION",
        "FSR never falls to a version that was ruled out",
    )
}

/// The versions the runtime offers on the host device for an effect,
/// newest first as the runtime lists them: (id, name).
pub fn versions(create_desc_type: u64) -> Vec<(u64, String)> {
    let (Some(api), Some(host)) = (api(), crate::host::host()) else { return Vec::new() };
    let mut count = 0u64;
    let mut q = GetVersions {
        header: Header::new(QUERY_GET_VERSIONS),
        create_desc_type,
        device: host.device.as_raw(),
        count: &mut count,
        ids: std::ptr::null_mut(),
        names: std::ptr::null_mut(),
    };
    // SAFETY: the runtime's query with no context; it writes the count.
    if unsafe { (api.query)(std::ptr::null_mut(), &mut q.header) } != OK || !(1..=MAX_PROVIDERS).contains(&count) {
        return Vec::new();
    }
    let mut ids = vec![0u64; count as usize];
    let mut names = vec![std::ptr::null::<u8>(); count as usize];
    q.ids = ids.as_mut_ptr();
    q.names = names.as_mut_ptr();
    // SAFETY: arrays of `count` entries, as the first call said.
    if unsafe { (api.query)(std::ptr::null_mut(), &mut q.header) } != OK {
        return Vec::new();
    }
    let n = (count as usize).min(ids.len());
    ids.iter()
        .zip(&names)
        .take(n)
        .map(|(&id, &name)| {
            let text = if name.is_null() {
                String::from("?")
            } else {
                // SAFETY: a terminated string the runtime keeps.
                unsafe { std::ffi::CStr::from_ptr(name.cast()) }.to_string_lossy().into_owned()
            };
            (id, text)
        })
        .collect()
}

/// The version a made context runs, as the runtime names it.
pub fn provider(context: &mut Context) -> Option<String> {
    let api = api()?;
    let mut q = ProviderVersion { header: Header::new(QUERY_GET_PROVIDER_VERSION), id: 0, name: std::ptr::null() };
    // SAFETY: a context the runtime made; it writes the name's pointer.
    if unsafe { (api.query)(context, &mut q.header) } != OK || q.name.is_null() {
        return None;
    }
    // SAFETY: a terminated string the runtime keeps.
    Some(unsafe { std::ffi::CStr::from_ptr(q.name.cast()) }.to_string_lossy().into_owned())
}

/// Given a candidate directory (such as `amd-sdk`, `amd-sdk\FidelityFX\bin`, or `fidelityfx`),
/// returns the concrete directory containing `amd_fidelityfx_loader_dx12.dll` if present.
fn resolve_loader_in_dir(base: &Path) -> Option<PathBuf> {
    for rel in [Path::new(""), Path::new("FidelityFX").join("bin").as_path(), Path::new("bin")] {
        let dir = if rel.as_os_str().is_empty() { base.to_path_buf() } else { base.join(rel) };
        if dir.join(LOADER_DLL).is_file() {
            return Some(dir);
        }
    }
    None
}

/// Searches env vars (`XIAOHU_FSR_PATH`, `VICTORY_AMD_SDK_DIR`, `VICTORY_FSR_DIR`,
/// `VICTORY_FIDELITYFX_DIR`) and default SDK folders (`amd-sdk\FidelityFX\bin`,
/// `amd-sdk`, `fidelityfx`, `fsr`) for AMD FidelityFX SDK v2.4.0 DLLs.
fn find_loader_dir() -> Result<(PathBuf, &'static str), String> {
    const ENV_VARS: [&str; 4] = [
        "XIAOHU_FSR_PATH",
        "VICTORY_AMD_SDK_DIR",
        "VICTORY_FSR_DIR",
        "VICTORY_FIDELITYFX_DIR",
    ];
    let mut explicit_missing: Vec<String> = Vec::new();
    for var in ENV_VARS {
        if let Some(raw) = std::env::var_os(var) {
            let trimmed = raw.to_string_lossy();
            let trimmed = trimmed.trim();
            if trimmed.is_empty() {
                continue;
            }
            let base = PathBuf::from(trimmed);
            if let Some(found) = resolve_loader_in_dir(&base) {
                return Ok((found, var));
            }
            explicit_missing.push(format!("{var}={}", base.display()));
        }
    }

    // Auto-discover in Xiaohu's `amd-sdk\`, `fidelityfx\`, and `fsr\` folders beside the exe,
    // up to two parent directories (e.g. `target\release\<exe>` inside repo), and CWD.
    let mut roots: Vec<(PathBuf, &'static str)> = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        if exe_dir.join(LOADER_DLL).is_file() {
            return Ok((exe_dir.to_path_buf(), "exe-dir"));
        }
        roots.push((exe_dir.to_path_buf(), "exe-dir"));
        let mut parent = exe_dir.parent();
        for _ in 0..2 {
            if let Some(p) = parent {
                roots.push((p.to_path_buf(), "repo-dir"));
                parent = p.parent();
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir()
        && !roots.iter().any(|(r, _)| r == &cwd)
    {
        roots.push((cwd, "cwd"));
    }

    for (root, source) in &roots {
        for sub in [
            Path::new("amd-sdk").join("FidelityFX").join("bin"),
            Path::new("amd-sdk").join("bin"),
            PathBuf::from("amd-sdk"),
            Path::new("fidelityfx").join("bin"),
            PathBuf::from("fidelityfx"),
            PathBuf::from("fsr"),
        ] {
            let candidate = root.join(&sub);
            if let Some(found) = resolve_loader_in_dir(&candidate) {
                return Ok((found, *source));
            }
        }
    }

    if !explicit_missing.is_empty() {
        Err(format!(
            "no {LOADER_DLL} found in {} or default amd-sdk\\FidelityFX\\bin (run Get-AMD-FSR.cmd or set VICTORY_AMD_SDK_DIR / XIAOHU_FSR_PATH)",
            explicit_missing.join(", ")
        ))
    } else {
        Err(format!(
            "AMD FidelityFX SDK v2.4.0 not found (checked XIAOHU_FSR_PATH, VICTORY_AMD_SDK_DIR, VICTORY_FSR_DIR, VICTORY_FIDELITYFX_DIR, and amd-sdk\\FidelityFX\\bin; run Get-AMD-FSR.cmd)"
        ))
    }
}

/// Loads the AMD FidelityFX SDK v2.4.0 runtime once the host device is made.
/// Ok: the line to print, with the versions offered on this device; Err:
/// why FSR is not there. Calling again returns the first answer.
pub fn prepare() -> Result<String, String> {
    static ANSWER: OnceLock<Result<String, String>> = OnceLock::new();
    ANSWER.get_or_init(load).clone()
}

fn load() -> Result<String, String> {
    use windows_sys::Win32::System::LibraryLoader::{LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW};
    crate::host::host().ok_or("no host D3D12 device")?;
    let (dir, source) = find_loader_dir()?;
    let dir = std::path::absolute(&dir).unwrap_or(dir);

    // Pre-load sibling effect DLLs from the exact resolved SDK directory when present,
    // so `amd_fidelityfx_loader_dx12.dll` binds our SDK v2.4.0 modules regardless of CWD.
    let mut preloaded: Vec<&str> = Vec::new();
    for dll in [UPSCALER_DLL, FRAMEGEN_DLL] {
        let p = dir.join(dll);
        if p.is_file() {
            let w = wide(p.as_os_str());
            // SAFETY: NUL-terminated absolute path to an existing DLL.
            let h = unsafe { LoadLibraryExW(w.as_ptr(), std::ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
            if !h.is_null() {
                preloaded.push(dll);
            } else {
                tracing::warn!(
                    dll = %p.display(),
                    error = %std::io::Error::last_os_error(),
                    "Xiaohu FidelityFX: optional effect library did not pre-load"
                );
            }
        }
    }

    let path = dir.join(LOADER_DLL);
    let w = wide(path.as_os_str());
    // SAFETY: a terminated absolute path. The altered search finds the effect
    // libraries the loader loads from its own folder.
    let module = unsafe { LoadLibraryExW(w.as_ptr(), std::ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
    if module.is_null() {
        return Err(format!(
            "no FidelityFX loader at {} ({})",
            path.display(),
            std::io::Error::last_os_error()
        ));
    }
    let module = module as usize;
    let (create, destroy, configure, query, dispatch) = (
        export(module, c"ffxCreateContext")?,
        export(module, c"ffxDestroyContext")?,
        export(module, c"ffxConfigure")?,
        export(module, c"ffxQuery")?,
        export(module, c"ffxDispatch")?,
    );
    // SAFETY: the loader's exports, of these signatures (`ffx_api.h`).
    let api = unsafe {
        Api {
            create: std::mem::transmute::<usize, Create>(create),
            destroy: std::mem::transmute::<usize, Destroy>(destroy),
            configure: std::mem::transmute::<usize, Configure>(configure),
            query: std::mem::transmute::<usize, Query>(query),
            dispatch: std::mem::transmute::<usize, Dispatch>(dispatch),
        }
    };
    let _ = API.set(api);
    let _ = LOADER_DIR.set(dir);
    let names = |kind| {
        let v: Vec<String> = versions(kind).into_iter().map(|(_, name)| name).collect();
        if v.is_empty() { "none".to_owned() } else { v.join(", ") }
    };
    let upscaler = names(CREATE_UPSCALE);
    let framegeneration = names(CREATE_FRAMEGENERATION);
    tracing::info!(
        source,
        loader = %path.display(),
        preloaded = ?preloaded,
        upscaler = %upscaler,
        framegeneration = %framegeneration,
        "Xiaohu FidelityFX SDK runtime loaded"
    );
    Ok(format!(
        "FidelityFX loader {} ({source}); upscaler versions {upscaler}; frame generation versions {framegeneration}",
        path.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pick_provider_prefers_newest_fsr4_then_fsr31_and_respects_major_cap() {
        let offered = vec![
            (1, "3.1.4".to_owned()),
            (2, "4.0.2".to_owned()),
            (3, "4.1.2".to_owned()),
            (4, "3.1.6".to_owned()),
            (5, "2.3.4".to_owned()),
        ];
        assert_eq!(pick_provider(&offered, None), Some((3, "4.1.2")));
        assert_eq!(pick_provider(&offered, Some(3)), Some((4, "3.1.6")));
        assert_eq!(pick_provider(&offered[..1], None), Some((1, "3.1.4")));
        assert_eq!(pick_provider(&offered[4..], None), Some((5, "2.3.4")));
        assert_eq!(pick_provider(&offered[4..], Some(3)), Some((5, "2.3.4")));
        assert_eq!(pick_provider(&[], None), None);
    }

    #[test]
    fn providers_within_a_version_come_newest_first() {
        let offered = [
            (1, "2.3.4".to_owned()),
            (2, "4.1.2".to_owned()),
            (3, "3.1.6".to_owned()),
            (0, "3.1.7".to_owned()),
            (4, "3.1.10".to_owned()),
            (5, "?".to_owned()),
        ];
        assert_eq!(within(&offered, 3), [(4, "3.1.10"), (3, "3.1.6"), (1, "2.3.4")]);
        assert_eq!(within(&offered, 4)[0], (2, "4.1.2"));
        assert!(within(&offered[1..2], 3).is_empty());
        // The first is the one picked.
        assert_eq!(within(&offered, 3).first().copied(), pick_provider(&offered, Some(3)));
    }

    #[test]
    fn resolve_loader_finds_direct_and_fidelityfx_bin_layouts() {
        let root = std::env::temp_dir().join(format!("xiaohu_ffx_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("FidelityFX").join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        assert_eq!(resolve_loader_in_dir(&root), None);
        std::fs::write(bin.join(LOADER_DLL), b"").unwrap();
        assert_eq!(resolve_loader_in_dir(&root), Some(bin.clone()));
        assert_eq!(resolve_loader_in_dir(&bin), Some(bin));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn parse_safe_switch_defaults_on_and_respects_alias_and_off_words() {
        fn s(v: &str) -> Option<&OsStr> {
            Some(OsStr::new(v))
        }
        assert!(parse_safe_switch(None, None));
        assert!(parse_safe_switch(s(""), s("   ")));
        for on in ["1", "on", "ON", "true", "yes", "\"1\""] {
            assert!(parse_safe_switch(s(on), None), "{on}");
            assert!(parse_safe_switch(None, s(on)), "alias {on}");
        }
        for off in ["0", "off", "OFF", "false", "no", " \"0\" "] {
            assert!(!parse_safe_switch(s(off), None), "{off}");
            assert!(!parse_safe_switch(None, s(off)), "alias {off}");
        }
        // Primary XIAOHU_FSR_SAFE_SWITCH takes precedence over VICTORY_FSR_SAFE_SWITCH.
        assert!(!parse_safe_switch(s("0"), s("1")));
        assert!(parse_safe_switch(s("1"), s("0")));
        // Empty primary falls back to non-empty alias.
        assert!(!parse_safe_switch(s("  "), s("0")));
    }
}
