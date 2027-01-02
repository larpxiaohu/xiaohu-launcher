//! What the driver and Windows do about pipelines beside us (`docs/PC_RENDER.md`, "Pipelines before play").
//!
//! NVIDIA's driver and Windows each keep something of every pipeline, in files that belong to the path of the program ([`files`]).
//!
//! Windows' has the finished code of the card ([`Place`]). Nothing else has it: neither what the driver gives us to keep nor a library of Direct3D's. A pipeline
//! that is there takes the driver a thousandth of a second or two; one that is not up to 700, although we have kept what it gave us, and threads of its own
//! compile on behind for a quarter of a second ([`behind`]). So that file is as good as a part of the game, and stays.
//!
//! The driver's own is of no use to us: without it everything goes as fast. It opens it at the first pipeline it has to compile, and reads it whole. With
//! the one of all of the game's pipelines the game stood still for two seconds, and had 3.6 GB less memory from then on. So whoever has had them compiled
//! deletes it ([`forget`]), and what there is of it the driver has to open while the game starts, for a program nobody needs ([`wake`]).
use std::collections::BTreeSet;
use std::ffi::c_void;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::{CloseHandle, FILETIME, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::System::Memory::{MEM_COMMIT, MEM_MAPPED, MEMORY_BASIC_INFORMATION, VirtualQuery};
use windows::Win32::System::ProcessStatus::K32GetMappedFileNameW;
use windows::Win32::System::Threading::{CreateEventW, GetCurrentProcess, GetProcessTimes, GetThreadTimes, OpenThread, THREAD_QUERY_LIMITED_INFORMATION, WaitForSingleObject};
use windows::core::{BOOL, Interface};

use crate::d3d::err;

const WAKE: &[u8] = include_bytes!("../../shaders/wake.dxil");
/// Where such files are, below the user's `AppData\Local`.
const FOLDERS: [&str; 5] = [r"NVIDIA\DXCache\", r"D3DSCache\", r"AMD\DxCache\", r"AMD\DxcCache\", r"Intel\ShaderCache\"];

/// Where the PC is set up for developers a program can switch Windows' copy and the driver's own off, and v2026.12.23.01 did. Then nothing keeps the finished
/// code: 12 runs of three PCs took 33 to 72 ms for a pipeline from disk, 8 where Windows had refused it 2 to 6. So they are switched on, in case that lasts;
/// where the PC is not set up so, they are on anyway. What came of it, for the log.
pub(super) fn with_its_own(device: &ID3D12Device) -> &'static str {
    let kinds = D3D12_SHADER_CACHE_KIND_FLAG_IMPLICIT_D3D_CACHE_FOR_DRIVER | D3D12_SHADER_CACHE_KIND_FLAG_IMPLICIT_DRIVER_MANAGED;
    // SAFETY: a plain call.
    match device.cast::<ID3D12Device9>().and_then(|d| unsafe { d.ShaderCacheControl(kinds, D3D12_SHADER_CACHE_CONTROL_FLAG_ENABLE) }) {
        Ok(()) => "is switched on",
        Err(_) => "stays on",
    }
}

/// Tells the driver that nothing it has found out about the programs while they ran is of use any more. By that it compiles some of them again, on two
/// threads of its own beside the game, and puts them into Windows' file: `XIAOHU_NATIVE_PC_RENDER_LEARN=0` says it every second, to see what the learning is
/// worth and what it costs. (Not to do such a thing at all it can only be told where the PC is set up for developers.)
pub(super) fn learnt_nothing(device: &ID3D12Device) -> Result<(), String> {
    let device = device.cast::<ID3D12Device6>().map_err(err("a device that learns"))?;
    // SAFETY: a plain call; there is nothing to signal.
    unsafe { device.SetBackgroundProcessingMode(D3D12_BACKGROUND_PROCESSING_MODE_ALLOWED, D3D12_MEASUREMENTS_ACTION_DISCARD_PREVIOUS, None, None) }
        .map_err(err("what the driver learnt"))
}

/// Opt-in (`XIAOHU_NATIVE_PC_DRIVER_KEEPS=1`, off by itself): commits D3D12 background shader measurements
/// (`D3D12_MEASUREMENTS_ACTION_COMMIT_RESULTS`, retail-allowed without Developer Mode) after [`MIDPLAY_COMMIT_AFTER`]
/// of world play and again at clean shutdown before `TerminateProcess`, so driver PGO results can persist to `D3DSCache`.
pub(super) const KEEPS_SWITCH: &str = "XIAOHU_NATIVE_PC_DRIVER_KEEPS";
const MIDPLAY_COMMIT_AFTER: Duration = Duration::from_secs(120);

pub(super) fn keeps_wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_native_core::switch::on(KEEPS_SWITCH))
}

/// Outcome of committing D3D12 background shader measurements.
#[derive(Clone, Copy, Debug)]
pub(super) struct KeepOutcome {
    pub(super) completed: bool,
    pub(super) further_desired: bool,
    pub(super) elapsed: Duration,
}

/// Whether a mid-play commit should fire now (once, after [`MIDPLAY_COMMIT_AFTER`] in the world).
pub(super) fn should_commit_midplay(world_since: Option<Instant>, now: Instant, committed: bool) -> bool {
    !committed && world_since.is_some_and(|since| now.saturating_duration_since(since) >= MIDPLAY_COMMIT_AFTER)
}

/// Tells Direct3D to commit accumulated background shader measurements (`D3D12_MEASUREMENTS_ACTION_COMMIT_RESULTS`).
/// When `wait` is non-zero, waits up to `wait` on `hEventToSignalUponCompletion` for background compilations to finish.
pub(super) fn commit_learnt(device: &ID3D12Device, wait: Duration) -> Result<KeepOutcome, String> {
    let device = device.cast::<ID3D12Device6>().map_err(err("a device that learns"))?;
    let began = Instant::now();
    let event = if wait.is_zero() {
        None
    } else {
        // SAFETY: plain unnamed auto-reset event creation.
        Some(unsafe { CreateEventW(None, false, false, None) }.map_err(err("an event for driver shader commit"))?)
    };
    let mut further = BOOL::default();
    // SAFETY: valid device, optional live event handle, and stack-allocated BOOL out-parameter.
    let res = unsafe {
        device.SetBackgroundProcessingMode(
            D3D12_BACKGROUND_PROCESSING_MODE_ALLOWED,
            D3D12_MEASUREMENTS_ACTION_COMMIT_RESULTS,
            event,
            Some(&mut further),
        )
    };
    let completed = match (res, event) {
        (Ok(()), Some(handle)) => {
            let ms = wait.as_millis().min(u32::MAX as u128) as u32;
            // SAFETY: valid event handle waited on and closed immediately after.
            let done = unsafe { WaitForSingleObject(handle, ms) == WAIT_OBJECT_0 };
            let _ = unsafe { CloseHandle(handle) };
            done
        }
        (Ok(()), None) => false,
        (Err(e), Some(handle)) => {
            // SAFETY: close event handle before returning error.
            let _ = unsafe { CloseHandle(handle) };
            return Err(err("committing what the driver learnt")(e));
        }
        (Err(e), None) => return Err(err("committing what the driver learnt")(e)),
    };
    Ok(KeepOutcome { completed, further_desired: further.as_bool(), elapsed: began.elapsed() })
}

/// A number no start had before, as far as anybody can tell.
fn now() -> u32 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| (d.as_nanos() / 100) as u32)
}

/// Has the driver compile something it never saw, and says how long that took.
pub(super) fn wake(device: &ID3D12Device) -> Result<Duration, String> {
    compile(device, now())
}

/// A small program under a root signature with `number` in it: that makes it another one to the driver.
fn compile(device: &ID3D12Device, number: u32) -> Result<Duration, String> {
    let range = |kind| D3D12_DESCRIPTOR_RANGE1 { RangeType: kind, NumDescriptors: 1, ..Default::default() };
    let ranges = [range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV), range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV)];
    let table = |of: &D3D12_DESCRIPTOR_RANGE1| D3D12_ROOT_PARAMETER1 {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
        Anonymous: D3D12_ROOT_PARAMETER1_0 { DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 { NumDescriptorRanges: 1, pDescriptorRanges: of } },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    };
    let unused = D3D12_ROOT_PARAMETER1 {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
        Anonymous: D3D12_ROOT_PARAMETER1_0 {
            // (The highest spaces are Windows' own.)
            Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 1, RegisterSpace: number & 0x7fff_ffff, Num32BitValues: 1 },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    };
    let parameters = [table(&ranges[0]), table(&ranges[1]), unused];
    let sampler = D3D12_STATIC_SAMPLER_DESC {
        Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
        AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
        MaxLOD: f32::MAX,
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        ..Default::default()
    };
    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: parameters.len() as u32,
                pParameters: parameters.as_ptr(),
                NumStaticSamplers: 1,
                pStaticSamplers: &sampler,
                Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
            },
        },
    };
    // SAFETY: descriptions that live for the calls; a program of ours.
    unsafe {
        let mut blob = None;
        D3D12SerializeVersionedRootSignature(&desc, &mut blob, None).map_err(err("a root signature to wake the driver with"))?;
        let blob = blob.ok_or("no root signature")?;
        let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        let signature: ID3D12RootSignature = device.CreateRootSignature(0, bytes).map_err(err("a root signature to wake the driver with"))?;
        let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::ManuallyDrop::new(Some(signature)),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: WAKE.as_ptr().cast(), BytecodeLength: WAKE.len() },
            ..Default::default()
        };
        let began = Instant::now();
        let made = device.CreateComputePipelineState::<ID3D12PipelineState>(&desc);
        let took = began.elapsed();
        std::mem::ManuallyDrop::drop(&mut desc.pRootSignature);
        made.map(|_| took).map_err(err("a pipeline to wake the driver with"))
    }
}

/// The part of a file's name below `AppData\Local`, if it is one of those the driver or Windows keep shaders in. `locals`: [`locals`]; the folder may
/// lie elsewhere, and Windows does not mind how a name is written.
fn of_shaders(file: &str, locals: &[PathBuf]) -> Option<String> {
    let small = file.to_ascii_lowercase();
    // (Windows says a volume where we have a drive.)
    let own = locals.iter().filter_map(|local| Some(local.to_str()?.split_once(':')?.1.trim_end_matches('\\').to_ascii_lowercase() + "\\"));
    // (Such a folder may be a drive's own, or have a name that stands elsewhere in the file's, too: only where one of the shaders' folders follows it counts.)
    own.chain([r"\appdata\local\".to_owned()]).find_map(|local| {
        small.match_indices(&local).find_map(|(at, _)| {
            let name = file.get(at + local.len()..)?;
            let folder = FOLDERS.iter().find(|f| name.get(..f.len()).is_some_and(|begins| begins.eq_ignore_ascii_case(f)))?;
            Some(format!("{folder}{}", &name[folder.len()..]))
        })
    })
}

/// The files the driver and Windows keep this process' shaders in, as far as they are open now, below the user's `AppData\Local`.
pub(super) fn files() -> Vec<String> {
    let (mut all, locals) = (BTreeSet::new(), locals());
    let mut at = 0usize;
    loop {
        let mut of = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: a plain question about addresses of this process.
        if unsafe { VirtualQuery(Some(at as *const c_void), &mut of, size_of::<MEMORY_BASIC_INFORMATION>()) } == 0 {
            break;
        }
        if of.State == MEM_COMMIT && of.Type == MEM_MAPPED && of.BaseAddress == of.AllocationBase {
            let mut name = [0u16; 520];
            // SAFETY: as above; the name is cut to the room there is.
            let len = unsafe { K32GetMappedFileNameW(GetCurrentProcess(), of.BaseAddress, &mut name) } as usize;
            let name = String::from_utf16_lossy(&name[..len.min(name.len())]);
            all.extend(of_shaders(&name, &locals));
        }
        let end = of.BaseAddress as usize + of.RegionSize;
        if end <= at {
            break;
        }
        at = end;
    }
    all.into_iter().collect()
}

/// AMD's driver under Windows gives Windows next to nothing (45 KB for all of the game's pipelines, measured on an RX 7900 XT). The finished code is in files of
/// its own, `<the program's name, the card, the driver>.<number>.parc`: each process writes one, and reads all there are when it first has to do with the compiler.
/// (It does not keep them mapped, so [`files`] does not find them: they are known by their folder and their times.)
const OF_AMDS: &str = r"AMD\DxcCache";
/// Less than this in them is as good as nothing. (A few hundred pipelines are 16 MiB.)
const NEW: u64 = 1 << 20;

/// When this process began, as the times of files are counted. (Not known: later than any file.)
fn begun() -> u64 {
    let [mut made, mut gone, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: a plain question about this process.
    let asked = unsafe { GetProcessTimes(GetCurrentProcess(), &mut made, &mut gone, &mut kernel, &mut user) };
    asked.map_or(u64::MAX, |()| u64::from(made.dwHighDateTime) << 32 | u64::from(made.dwLowDateTime))
}

/// Those of AMD's files that were made (`made`) or else written in at `since` or later: how long each is, and when it was written in last.
fn of_amds(local: &Path, since: u64, made: bool) -> Vec<(u64, u64)> {
    let mut all = Vec::new();
    for file in std::fs::read_dir(local.join(OF_AMDS)).into_iter().flatten().flatten().map(|file| file.path()) {
        // (Asked of the file itself: what the folder says of one that is open may be old.)
        if file.extension().is_some_and(|e| e == "parc")
            && let Ok(is) = std::fs::metadata(&file)
            && (if made { is.creation_time() } else { is.last_write_time() }) >= since
        {
            all.push((is.len(), is.last_write_time()));
        }
    }
    all
}

/// Whether AMD's driver has made its files for this process only now, and nothing is in them yet. It does that some time after it was woken; more than three
/// seconds nobody waits for it.
pub(super) fn are_new() -> bool {
    let (began, since) = (Instant::now(), begun());
    loop {
        if let Some(new) = locals().iter().find_map(|local| are_new_in(local, since)) {
            return new;
        }
        if began.elapsed() >= Duration::from_secs(3) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// None: it has made none since then.
fn are_new_in(local: &Path, since: u64) -> Option<bool> {
    let made = of_amds(local, since, true);
    (!made.is_empty()).then(|| made.iter().map(|(bytes, _)| bytes).sum::<u64>() < NEW)
}

/// Waits until AMD's driver has written what it has: the files it wrote in since this process began stay as they are for `STILL`. No longer than `MOST`:
/// whoever started this process does not wait for ever either. (It writes on threads of its own, and says nowhere when it is through.)
pub(super) fn amds_are_written() {
    const STILL: Duration = Duration::from_secs(3);
    const MOST: Duration = Duration::from_secs(8);
    let (locals, since) = (locals(), begun());
    let look = || -> Vec<(u64, u64)> { locals.iter().flat_map(|local| of_amds(local, since, false)).collect() };
    let began = Instant::now();
    let (mut last, mut still) = (look(), Instant::now());
    while still.elapsed() < STILL && began.elapsed() < MOST {
        std::thread::sleep(Duration::from_millis(100));
        let now = look();
        if now != last {
            (last, still) = (now, Instant::now());
        }
    }
}

/// How long process disk writes must stay quiet before a pipeline pre-compile process exits.
const IO_CALM_WINDOW: Duration = Duration::from_secs(4);
/// Any sample writing at most this many bytes counts as quiet (background log or bookkeeping traffic).
const IO_CALM_BYTES: u64 = 64 * 1024;
/// Sampling cadence for [`io_settle`].
const IO_POLL_STEP: Duration = Duration::from_millis(250);

/// Tracks cumulative write bytes of a process until disk I/O stays quiet for [`IO_CALM_WINDOW`].
#[derive(Default)]
struct IoCalm {
    last_written: Option<u64>,
    calm_since: Option<Instant>,
}

impl IoCalm {
    fn observe(&mut self, written: u64, now: Instant) -> bool {
        let Some(prev) = self.last_written.replace(written) else {
            self.calm_since = Some(now);
            return false;
        };
        if written.saturating_sub(prev) > IO_CALM_BYTES {
            self.calm_since = Some(now);
            return false;
        }
        self.calm_since.is_some_and(|since| now.saturating_duration_since(since) >= IO_CALM_WINDOW)
    }
}

/// Cumulative write bytes issued by this process (`GetProcessIoCounters`).
fn process_write_bytes() -> Option<u64> {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessIoCounters, IO_COUNTERS};
    // SAFETY: zero-initialized plain C struct queried for the current process handle.
    unsafe {
        let mut counters: IO_COUNTERS = std::mem::zeroed();
        (GetProcessIoCounters(GetCurrentProcess(), &mut counters) != 0).then_some(counters.WriteTransferCount)
    }
}

/// Waits for Windows' `D3DSCache` SQLite WAL and driver cache threads to finish flushing to disk before the prepare
/// process exits. Returns `(bytes_written_while_waiting, elapsed)`.
pub(super) fn io_settle(max_wait: Duration) -> (u64, Duration) {
    let Some(start_bytes) = process_write_bytes() else {
        return (0, Duration::ZERO);
    };
    let began = Instant::now();
    let mut calm = IoCalm::default();
    let mut latest = start_bytes;
    let _ = calm.observe(start_bytes, began);
    while began.elapsed() < max_wait {
        std::thread::sleep(IO_POLL_STEP);
        let Some(now_bytes) = process_write_bytes() else { break };
        latest = now_bytes;
        if calm.observe(now_bytes, Instant::now()) {
            break;
        }
    }
    (latest.saturating_sub(start_bytes), began.elapsed())
}

const WINDOWS: &str = r"D3DSCache\";

fn number(n: &str) -> bool {
    (1..=16).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The user's folder for such things: by the variable, and where Windows has it by itself. (A start with another variable changes nothing for the driver.)
fn locals() -> Vec<PathBuf> {
    let of = |name: &str| std::env::var_os(name).filter(|at| !at.is_empty()).map(PathBuf::from);
    let mut all: Vec<_> = of("LOCALAPPDATA").into_iter().chain(of("USERPROFILE").map(|home| home.join(r"AppData\Local"))).collect();
    all.dedup();
    all
}

/// Where Windows keeps the finished code of a program's pipelines: the file of a folder that is named after the card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Place {
    /// The folder's name.
    pub name: String,
    /// When the file was made. (Another one is made when somebody deletes it.)
    pub made: u64,
    /// How long it was when somebody looked. (It only grows.)
    pub bytes: u64,
}

impl Place {
    /// The one among a program's files, `names` as [`files`] said them there. (Only the smallest of the folder's files is seen in the process.)
    pub(super) fn among(names: &[String]) -> Option<Place> {
        locals().iter().find_map(|local| Self::among_in(local, names))
    }

    fn among_in(local: &Path, names: &[String]) -> Option<Place> {
        let folder = names.iter().find_map(|name| name.strip_prefix(WINDOWS)?.split_once('\\')?.0.into()).filter(|name: &&str| number(name))?;
        Self::now(local, folder)
    }

    fn now(local: &Path, folder: &str) -> Option<Place> {
        let all = std::fs::read_dir(local.join(WINDOWS).join(folder)).ok()?.flatten().map(|file| file.path());
        // (There is one more for Direct3D's own. Both begin with the same length.)
        let of_card = |path: &PathBuf| path.extension().is_some_and(|e| e == "dxcache") && path.to_string_lossy().contains("_VEN_");
        let file = all.filter(of_card).filter_map(|path| std::fs::metadata(path).ok()).max_by_key(std::fs::Metadata::len)?;
        Some(Place { name: folder.to_owned(), made: file.creation_time(), bytes: file.len() })
    }

    /// It is there still, with all that was in it.
    pub(super) fn is_there(&self) -> bool {
        locals().iter().any(|local| self.is_in(local))
    }

    fn is_in(&self, local: &Path) -> bool {
        number(&self.name) && Self::now(local, &self.name).is_some_and(|now| now.made == self.made && now.bytes >= self.bytes)
    }
}

fn background_ids() -> BTreeSet<u32> {
    xiaohu_native_loader::Thread::others().iter().filter(|t| t.name().starts_with("D3D Background")).map(|t| t.id()).collect()
}

fn behind_of(ids: &BTreeSet<u32>) -> Duration {
    let of = |id| {
        // SAFETY: a handle for the one question, closed behind it.
        unsafe {
            let thread = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, false, id).ok()?;
            let [mut made, mut gone, mut kernel, mut user] = [FILETIME::default(); 4];
            let asked = GetThreadTimes(thread, &mut made, &mut gone, &mut kernel, &mut user);
            let _ = CloseHandle(thread);
            asked.ok()?;
            let hundreds = |t: FILETIME| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
            Some(Duration::from_nanos((hundreds(kernel) + hundreds(user)) * 100))
        }
    };
    ids.iter().filter_map(|&id| of(id)).sum()
}

/// The time the threads of this process took that the driver compiles on with behind everybody.
pub(super) fn behind() -> Duration {
    behind_of(&background_ids())
}

/// Thousandths of a millisecond a second, by the last two looks.
static LATELY: AtomicU64 = AtomicU64::new(0);

/// Looks at how much those threads do. `last`: what the last look left. (It asks Windows for every thread of the process: not in a frame's way.)
pub(super) fn look(last: &mut Option<(Instant, Duration)>) {
    let ids = background_ids();
    let now = (Instant::now(), behind_of(&ids));
    if let Some((when, was)) = last.replace(now) {
        // (One of them may have ended, and its time with it.)
        LATELY.store((now.1.saturating_sub(was).as_secs_f64() / (now.0 - when).as_secs_f64().max(0.001) * 1e6) as u64, Relaxed);
    }
    aside_of(&ids);
    efficiency_aside_of(&ids);
}

fn efficiency_wanted(said: Option<&str>) -> bool {
    said.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

fn efficiency_wanted_with(said: Option<&str>, on_wine: bool) -> bool {
    match said {
        Some(_) => efficiency_wanted(said),
        None => !on_wine,
    }
}

/// Puts Direct3D background shader-compile threads into Windows efficiency mode (`ThreadPowerThrottling`) without lowering thread priority
/// (on by default on Windows, off on Wine; `XIAOHU_NATIVE_DRIVER_EFFICIENCY=0` turns it off).
fn efficiency_aside_of(now: &BTreeSet<u32>) {
    const SWITCH: &str = "XIAOHU_NATIVE_DRIVER_EFFICIENCY";
    static ON: OnceLock<bool> = OnceLock::new();
    static KNOWN: Mutex<BTreeSet<u32>> = Mutex::new(BTreeSet::new());
    let enabled = *ON.get_or_init(|| {
        efficiency_wanted_with(std::env::var(SWITCH).ok().as_deref(), crate::panels::on_wine())
    });
    if !enabled {
        return;
    }
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    let new = now.iter().filter(|id| !known.contains(*id)).filter(|id| set_efficiency(**id)).count();
    if new > 0 {
        tracing::info!("PC renderer: {new} background driver threads placed in Windows efficiency mode ({SWITCH}=0: not)");
    }
    *known = now.clone();
}

fn set_efficiency(id: u32) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenThread, SetThreadInformation, THREAD_POWER_THROTTLING_CURRENT_VERSION, THREAD_POWER_THROTTLING_EXECUTION_SPEED,
        THREAD_POWER_THROTTLING_STATE, THREAD_SET_INFORMATION, ThreadPowerThrottling,
    };
    let state = THREAD_POWER_THROTTLING_STATE {
        Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
    };
    // SAFETY: plain handle opened for `SetThreadInformation` and closed immediately; `state` outlives the call.
    unsafe {
        let thread = OpenThread(THREAD_SET_INFORMATION, 0, id);
        if thread.is_null() {
            return false;
        }
        let ok = SetThreadInformation(thread, ThreadPowerThrottling, (&raw const state).cast(), size_of_val(&state) as u32) != 0;
        CloseHandle(thread);
        ok
    }
}

/// What `XIAOHU_NATIVE_DRIVER_THREADS` says: by default slow cores when `hybrid` is on or the last quarter of `>= 12` usable
/// processors via [`crate::system::cores::aside`] (soft CPU-set hint, no-op on Wine and `< 12` non-hybrid threads; `=0` turns it off),
/// or explicit `1`/`on`/`<count>`.
fn places_with(said: Option<&str>, hybrid: bool, usable: usize) -> Option<Option<usize>> {
    match said {
        None if hybrid || usable >= 12 => Some(None),
        _ => places(said),
    }
}

fn places(said: Option<&str>) -> Option<Option<usize>> {
    match said.unwrap_or_default().trim() {
        "1" | "on" => Some(None),
        n => n.parse().ok().filter(|&n| n > 1).map(Some),
    }
}

/// Keeps those threads where they are in few others' way (on by default on hybrids and `>= 12` usable processors; `=0` turns it off).
///
/// They work for minutes, on up to a third of a player's processors, and Windows puts them on the other half of the very cores the engine records on. It is
/// a wish, and for several processors: held hard to two of them, one that has a lock of the driver's could keep a frame waiting.
fn aside_of(now: &BTreeSet<u32>) {
    static THERE: OnceLock<Vec<u32>> = OnceLock::new();
    static KNOWN: Mutex<BTreeSet<u32>> = Mutex::new(BTreeSet::new());
    let there = THERE.get_or_init(|| match places_with(
        std::env::var("XIAOHU_NATIVE_DRIVER_THREADS").ok().as_deref(),
        crate::system::cores::hybrid_on(),
        xiaohu_native_core::processors::usable(),
    ) {
        Some(Some(last)) => crate::system::cores::aside(Some(last)),
        Some(None) if crate::system::cores::hybrid_on() => crate::system::cores::slow().to_vec(),
        Some(None) => crate::system::cores::aside(None),
        None => Vec::new(),
    });
    if there.is_empty() {
        return;
    }
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    let new = now.iter().filter(|id| !known.contains(*id)).filter(|id| crate::system::cores::puts_aside(**id, there)).count();
    if new > 0 {
        let on = there.len();
        tracing::info!("PC renderer: {new} threads the driver compiles with beside the game keep to {on} processors (XIAOHU_NATIVE_DRIVER_THREADS=0: to none)");
    }
    // (Not more than there are now: Windows gives a number again to another thread.)
    *known = now.clone();
}

/// How many milliseconds they worked in a second.
pub(super) fn lately() -> f64 {
    LATELY.load(Relaxed) as f64 / 1000.0
}

/// Live snapshot of `"D3D Background"` threads (count and cumulative CPU ms), called only on frames over 100 ms.
pub(super) fn hang_threads() -> String {
    let all = xiaohu_native_loader::Thread::others();
    let mut bg = 0usize;
    let mut bg_ns = 0u64;
    for t in all.iter().filter(|t| t.name().starts_with("D3D Background")) {
        bg += 1;
        // SAFETY: a handle opened for thread times and closed immediately.
        unsafe {
            if let Ok(thread) = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, false, t.id()) {
                let [mut made, mut gone, mut kernel, mut user] = [FILETIME::default(); 4];
                if GetThreadTimes(thread, &mut made, &mut gone, &mut kernel, &mut user).is_ok() {
                    let h = |f: FILETIME| u64::from(f.dwHighDateTime) << 32 | u64::from(f.dwLowDateTime);
                    bg_ns += (h(kernel) + h(user)) * 100;
                }
                let _ = CloseHandle(thread);
            }
        }
    }
    format!("D3D Background threads: {bg} of {} ({:.1} ms total CPU)", all.len(), bg_ns as f64 / 1e6)
}

/// Waits until those threads have nothing more to do. `look` gets the time they have taken, again and again, and says whether to go on waiting.
pub(super) fn quiet(look: &mut dyn FnMut(Duration) -> bool) {
    /// What they do in this time is nothing, if it comes to no more than that.
    const LOOKS: Duration = Duration::from_millis(100);
    const NOTHING: Duration = Duration::from_millis(2);
    /// They are done when they did nothing for so long.
    const DONE: Duration = Duration::from_secs(3);
    let mut last = (behind(), Instant::now());
    while last.1.elapsed() < DONE && look(last.0) {
        std::thread::sleep(LOOKS);
        let now = behind();
        if now > last.0 + NOTHING {
            last = (now, Instant::now());
        }
    }
}

/// What belongs to one program among the driver's own files. (Of the other makers' nobody has looked at that yet.)
fn of_program(name: &str) -> Option<&str> {
    name.strip_prefix(r"NVIDIA\DXCache\")?.strip_suffix(".nvph").is_some_and(number).then_some(name)
}

/// Deletes what the driver kept by itself for a program that compiled everything and has ended: `names` as [`files`] said them there. How many
/// bytes that were.
pub(super) fn forget(names: &[String]) -> u64 {
    locals().iter().map(|local| forget_in(local, names)).sum()
}

fn forget_in(local: &Path, names: &[String]) -> u64 {
    let all: BTreeSet<PathBuf> = names.iter().filter_map(|name| of_program(name)).map(|name| local.join(name)).collect();
    let mut bytes = 0;
    for path in all {
        let had = std::fs::metadata(&path).map_or(0, |m| m.len());
        match std::fs::remove_file(&path) {
            Ok(()) => bytes += had,
            // (It lies in the other of the two, or is gone already.)
            Err(why) if why.kind() == std::io::ErrorKind::NotFound => {}
            Err(why) => tracing::info!("{}: {why}; it stays", path.display()),
        }
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::testgpu::Gpu;

    #[test]
    fn driver_efficiency_and_threads_defaults_isolate_background_compiler() {
        assert!(!efficiency_wanted(None) && !efficiency_wanted(Some("0")) && !efficiency_wanted(Some("")));
        assert!(efficiency_wanted(Some("1")) && efficiency_wanted(Some(" 1 ")) && efficiency_wanted(Some("on")));
        assert!(efficiency_wanted_with(None, false) && !efficiency_wanted_with(None, true));
        assert!(!efficiency_wanted_with(Some("0"), false) && !efficiency_wanted_with(Some("off"), false));
        assert!(efficiency_wanted_with(Some("1"), true));
        assert!(!set_efficiency(0));
        assert_eq!(places_with(None, false, 8), None);
        assert_eq!(places_with(None, false, 12), Some(None));
        assert_eq!(places_with(None, false, 16), Some(None));
        assert_eq!(places_with(None, true, 8), Some(None));
        assert_eq!(places_with(Some("0"), false, 16), None);
        assert_eq!(places_with(Some("0"), true, 20), None);
        assert_eq!(places_with(Some("4"), true, 20), Some(Some(4)));
    }

    #[test]
    fn what_the_driver_kept_for_one_program_goes_and_nothing_else() {
        let local = crate::render::compiled::tests::folder("forget");
        let file = |name: &str| {
            let path = local.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, [7; 100]).unwrap();
        };
        let ours = [r"NVIDIA\DXCache\0002a91ab3aa6b95.nvph", r"NVIDIA\DXCache\7c2aa91a6a9d96db.nvph"];
        let others = [
            r"D3DSCache\c20a976f3ebf293a\6F75932F-7DFC.dxcache-shm",
            r"NVIDIA\DXCache\7c2aa91ab3aa6b95.nvph",
            r"NVIDIA\DXCache\settings.txt",
            r"D3DSCache\61e0fc577efe3f6\A.dxcache",
            r"D3DSCache\loose.txt",
            r"AMD\DxCache\1234.bin",
            r"Else\1234\5.bin",
        ];
        ours.iter().chain(&others).for_each(|f| file(f));
        let mut names: Vec<String> = ours.iter().chain(&others[..1]).map(|n| (*n).to_owned()).collect();
        // (Names that nobody says, and that nothing may come of.)
        names.extend([r"NVIDIA\DXCache\settings.txt", r"NVIDIA\DXCache\..\..\Else\1234", r"D3DSCache\loose.txt", r"D3DSCache\..\Else", ""].map(str::to_owned));
        names.extend([others[5].to_owned(), others[6].to_owned(), r"D3DSCache\ffff\gone.bin".to_owned()]);
        assert_eq!(forget_in(&local, &names), 200);
        assert!(ours.iter().all(|name| !local.join(name).exists()));
        for name in others {
            assert!(local.join(name).exists(), "{name}");
        }
        let _ = std::fs::remove_dir_all(&local);
    }

    #[test]
    fn files_of_amds_with_nothing_in_them_are_new() {
        let local = crate::render::compiled::tests::folder("new-files");
        assert_eq!(are_new_in(&local, 0), None, "there is no such folder");
        std::fs::create_dir_all(local.join(OF_AMDS)).unwrap();
        let file = |name: &str, bytes: u64| std::fs::write(local.join(OF_AMDS).join(name), vec![1; bytes as usize]).unwrap();
        file("e9bc.ebc6.71ef.14e5.txt", 2 * NEW);
        assert_eq!(are_new_in(&local, 0), None);
        file("e9bc.ebc6.71ef.14e5.0.parc", 100);
        assert_eq!((are_new_in(&local, begun()), are_new_in(&local, u64::MAX)), (Some(true), None), "made by this process, and not by one that begins later");
        file("e9bc.ebc6.71ef.14e5.1.parc", NEW);
        assert_eq!(are_new_in(&local, 0), Some(false));
        assert_eq!((of_amds(&local, 0, false).len(), of_amds(&local, u64::MAX, false).len()), (2, 0));
        let _ = std::fs::remove_dir_all(&local);
    }

    #[test]
    fn what_the_driver_learnt_may_be_thrown_away() {
        let Some(gpu) = Gpu::get() else { return };
        // (Without Windows' developer mode. To keep it from learning at all would take that.)
        assert_eq!(learnt_nothing(&gpu.device), Ok(()));
    }

    #[test]
    fn what_the_driver_learnt_may_be_committed() {
        if std::env::var_os(KEEPS_SWITCH).is_none() {
            assert!(!keeps_wanted(), "off by itself");
        }
        let t0 = Instant::now();
        assert!(!should_commit_midplay(None, t0 + MIDPLAY_COMMIT_AFTER, false));
        assert!(!should_commit_midplay(Some(t0), t0 + MIDPLAY_COMMIT_AFTER - Duration::from_secs(1), false));
        assert!(should_commit_midplay(Some(t0), t0 + MIDPLAY_COMMIT_AFTER, false));
        assert!(!should_commit_midplay(Some(t0), t0 + MIDPLAY_COMMIT_AFTER, true));
        let Some(gpu) = Gpu::get() else { return };
        // Retail-allowed without Developer Mode.
        assert!(commit_learnt(&gpu.device, Duration::from_secs(2)).is_ok());
    }

    #[test]
    fn windows_file_is_the_same_until_somebody_deletes_it() {
        let local = crate::render::compiled::tests::folder("place");
        let folder = local.join(r"D3DSCache\5b2c7ac7e4c6900b");
        std::fs::create_dir_all(&folder).unwrap();
        let file = |name: &str, bytes: usize| std::fs::write(folder.join(name), vec![1; bytes]).unwrap();
        let names = [r"NVIDIA\DXCache\0002a91a6a9d96db.nvph", r"D3DSCache\5b2c7ac7e4c6900b\6F75_VEN_10DE&DEV_2F04.dxcache-shm"].map(str::to_owned);
        assert_eq!(Place::among_in(&local, &names), None, "nothing is in it");
        file("F4EB.dxcache", 4000);
        assert_eq!(Place::among_in(&local, &names), None, "the other one");
        file("6F75_VEN_10DE&DEV_2F04.dxcache", 1000);
        file("6F75_VEN_10DE&DEV_2F04.dxcache-wal", 5000);
        let place = Place::among_in(&local, &names).unwrap();
        assert_eq!((&*place.name, place.bytes), ("5b2c7ac7e4c6900b", 1000));
        assert!(place.is_in(&local));
        file("6F75_VEN_10DE&DEV_2F04.dxcache", 1200);
        assert!(place.is_in(&local), "it grew");
        file("6F75_VEN_10DE&DEV_2F04.dxcache", 900);
        assert!(!place.is_in(&local));
        // (Made anew, Windows gives it the time of the one before if that is only just gone.)
        let other = Place { made: place.made - 1, bytes: 900, ..place.clone() };
        assert!(!other.is_in(&local) && Place { bytes: 900, ..place.clone() }.is_in(&local));
        std::fs::remove_dir_all(&folder).unwrap();
        assert!(!place.is_in(&local));
        // (Names nobody says, which nothing may come of.)
        for name in [r"D3DSCache\..\Else", r"D3DSCache\loose.txt", ""] {
            assert_eq!(Place::among_in(&local, &[name.to_owned()]), None);
        }
        assert!(!Place { name: "..".into(), made: 0, bytes: 0 }.is_in(&local));
        let _ = std::fs::remove_dir_all(&local);
    }

    #[test]
    fn only_files_of_shaders_are_named() {
        let at = |rest: &str| format!(r"\Device\HarddiskVolume3\Users\Somebody\AppData\Local\{rest}");
        let of = |file: &str| of_shaders(file, &[PathBuf::from(r"E:\Other Place\")]);
        assert_eq!(of(&at(r"NVIDIA\DXCache\0002a91ab9e2d87c.nvph")).as_deref(), Some(r"NVIDIA\DXCache\0002a91ab9e2d87c.nvph"));
        assert_eq!(of(&at(r"D3DSCache\61e0fc577efe3f6\A.dxcache-shm")).as_deref(), Some(r"D3DSCache\61e0fc577efe3f6\A.dxcache-shm"));
        // Written another way, and in a folder that was put elsewhere.
        assert_eq!(of(r"\Device\HarddiskVolume3\USERS\Somebody\appdata\LOCAL\nvidia\dxcache\0A.nvph").as_deref(), Some(r"NVIDIA\DXCache\0A.nvph"));
        assert_eq!(of(r"\Device\HarddiskVolume5\other place\NVIDIA\DXCache\0A.nvph").as_deref(), Some(r"NVIDIA\DXCache\0A.nvph"));
        for other in [at(r"NVIDIA\Other\a.bin"), at("game.pack"), r"\Device\HarddiskVolume2\NVIDIA\DXCache\a.nvph".to_owned(), String::new()] {
            assert_eq!(of(&other), None, "{other}");
        }
        // The variable names a drive, or a folder whose name stands in the file's before: the file is found all the same, there and where it is by itself.
        let there = r"NVIDIA\DXCache\0A.nvph";
        for local in [r"D:\", "D:", r"D:\Users", r"D:\NVIDIA"] {
            let of = |file: &str| of_shaders(file, &[PathBuf::from(local)]);
            assert_eq!(of(&at(there)).as_deref(), Some(there), "{local}");
            assert_eq!(of(&at(r"Else\a.bin")), None, "{local}");
        }
        assert_eq!(of_shaders(r"\Device\HarddiskVolume5\NVIDIA\DXCache\0A.nvph", &[PathBuf::from(r"D:\")]).as_deref(), Some(there));
    }

    /// A new number is new to the driver; a known one is not compiled again.
    #[test]
    fn the_driver_compiles_what_it_is_woken_with() {
        let Some(gpu) = Gpu::get() else { return };
        let first = wake(&gpu.device).expect("a pipeline");
        let number = now();
        let took = [number, number, number, number ^ 1, number ^ 2].map(|n| compile(&gpu.device, n).expect("a pipeline").as_secs_f64() * 1000.0);
        println!("woken in {:.1} ms; then a new number, twice the same, two new: {took:.2?} ms", first.as_secs_f64() * 1000.0);
        println!("kept in {:?}: {:?}", files(), Place::among(&files()));
        let mut looks = 0;
        quiet(&mut |_| {
            looks += 1;
            true
        });
        println!("its own threads took {:?} until now; {looks} looks", behind());
        assert!(looks > 5);
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    #[test]
    fn its_threads_are_left_alone_unless_somebody_says_where() {
        assert!([None, Some(""), Some(" 0 "), Some("off"), Some("-3"), Some("x")].map(places).iter().all(Option::is_none));
        assert_eq!([Some("1"), Some(" on ")].map(places), [Some(None); 2]);
        assert_eq!(places(Some("4")), Some(Some(4)));
    }

    #[test]
    fn io_calm_waits_for_four_quiet_seconds_and_resets_on_burst() {
        let t0 = Instant::now();
        let mut calm = IoCalm::default();
        assert!(!calm.observe(1_000_000, t0));
        // Small trickle (<= 64 KiB) keeps the calm window advancing.
        assert!(!calm.observe(1_000_000 + IO_CALM_BYTES, t0 + Duration::from_secs(3)));
        // A write burst > 64 KiB resets the quiet clock.
        assert!(!calm.observe(1_000_000 + IO_CALM_BYTES * 3, t0 + Duration::from_secs(4)));
        assert!(!calm.observe(1_000_000 + IO_CALM_BYTES * 3, t0 + Duration::from_secs(7)));
        assert!(calm.observe(1_000_000 + IO_CALM_BYTES * 3, t0 + Duration::from_secs(8)));
        assert!(process_write_bytes().is_some());
    }
}
