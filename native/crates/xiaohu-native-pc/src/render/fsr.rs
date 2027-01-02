//! AMD's FSR in the place of the engine's upscaler: the engine's calls ([`super::dlss`]) passed on to AMD's library for the PC, whose descriptions
//! are the same (`ffx_api.h`, `ffx_upscale.h`), with the console's device, list and textures replaced by ours.
//!
//! The library is loaded from a folder and called through its exports; nothing of it is in this program. It records with the older kind of barriers
//! and wants what it reads and writes as compute programs do: so every texture leaves home for the layout those barriers know for that, and comes
//! back behind it. From Xiaohu Native's `ffx.rs` and `fsr.rs` (GPL-3.0-or-later).
use std::ffi::{CStr, c_void};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use super::card::{self, Radeon};
use super::generate::{self, Generator};

#[path = "fsr_files.rs"]
pub(super) mod files;
#[path = "fsr_generated.rs"]
pub(super) mod generated;

const LIBRARY: &str = "amd_fidelityfx_loader_dx12.dll";
const UPSCALER: &str = "amd_fidelityfx_upscaler_dx12.dll";

static OWN: AtomicBool = AtomicBool::new(false);

/// The player wants an upscaler of their own in the place of AMD's. Counts at the start.
pub(crate) fn ask_own(on: bool) {
    OWN.store(on, Relaxed);
}

/// AMD's folder with the player's upscaler (`home`\fsr4-int8) in the place of AMD's: a copy, `home`\amd-fidelityfx-int8, as in Xiaohu Native.
fn with_own(home: &Path, amd: &Path) -> Result<PathBuf, String> {
    let theirs = home.join("fsr4-int8").join(UPSCALER);
    if !theirs.is_file() {
        return Err(format!("{} is not there", theirs.display()));
    }
    let made = home.join("amd-fidelityfx-int8");
    let copy = |from: &Path, to: &Path| -> std::io::Result<()> {
        // (What is the same already may be in use by another program.)
        let bytes = std::fs::read(from)?;
        if std::fs::read(to).is_ok_and(|b| b == bytes) { Ok(()) } else { std::fs::write(to, bytes) }
    };
    let fill = || -> std::io::Result<()> {
        std::fs::create_dir_all(&made)?;
        for entry in std::fs::read_dir(amd)? {
            let entry = entry?;
            let name = entry.file_name();
            if entry.file_type()?.is_file() && !name.to_string_lossy().eq_ignore_ascii_case(UPSCALER) {
                copy(&entry.path(), &made.join(name))?;
            }
        }
        // (From another of AMD's folders, and of another version it may be.)
        for entry in std::fs::read_dir(&made)? {
            let name = entry?.file_name();
            let text = name.to_string_lossy().to_ascii_lowercase();
            if text.starts_with("amd_fidelityfx_") && text.ends_with(".dll") && text != UPSCALER && !amd.join(&name).is_file() {
                std::fs::remove_file(made.join(&name))?;
            }
        }
        copy(&theirs, &made.join(UPSCALER))
    };
    fill().map_err(|e| format!("{} is not made: {e}", made.display()))?;
    Ok(made)
}

const VERSIONS: u64 = 4;
const PINNED: u64 = 5;
const PROVIDER: u64 = 6;
const BACKEND: u64 = 2;
const CREATE: u64 = 0x1_0000;
const VERSION: u64 = 0x1_000B;

/// Every description begins with its kind and the next one of its chain.
#[repr(C)]
#[derive(Clone, Copy)]
struct Header {
    kind: u64,
    next: *mut Header,
}

const fn alone(kind: u64) -> Header {
    Header { kind, next: std::ptr::null_mut() }
}

#[repr(C)]
struct Backend {
    header: Header,
    device: *mut c_void,
}

#[repr(C)]
struct Version {
    header: Header,
    version: u32,
}

#[repr(C)]
struct Versions {
    header: Header,
    of: u64,
    device: *mut c_void,
    count: *mut u64,
    ids: *mut u64,
    names: *mut *const i8,
}

/// The version that is to answer, by its number of [`versions`].
#[repr(C)]
struct Pinned {
    header: Header,
    id: u64,
}

#[repr(C)]
struct Provider {
    header: Header,
    id: u64,
    name: *const i8,
}

type Message = unsafe extern "C" fn(kind: u32, text: *const u16);

#[repr(C)]
#[derive(Clone, Copy)]
struct Create {
    header: Header,
    flags: u32,
    most: [u32; 2],
    output: [u32; 2],
    message: Option<Message>,
}

/// A texture in a description.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
struct Named {
    resource: *mut c_void,
    kind: u32,
    format: u32,
    width: u32,
    height: u32,
    depth: u32,
    levels: u32,
    flags: u32,
    usage: u32,
    state: u32,
}

const NONE: Named = Named { resource: std::ptr::null_mut(), kind: 0, format: 0, width: 0, height: 0, depth: 0, levels: 0, flags: 0, usage: 0, state: 0 };
/// What a texture is at around the call.
const WRITTEN: u32 = 1 << 1;
const READ: u32 = 1 << 2;

#[repr(C)]
#[derive(Clone, Copy)]
struct Picture {
    header: Header,
    list: *mut c_void,
    /// The picture, depth, movement, exposure, two masks, and where it goes.
    textures: [Named; 7],
    jitter: [f32; 2],
    vectors: [f32; 2],
    render: [u32; 2],
    output: [u32; 2],
    sharpen: u8,
    sharpness: f32,
    milliseconds: f32,
    pre_exposure: f32,
    reset: u8,
    planes: [f32; 2],
    fov: f32,
    meters: f32,
    flags: u32,
}

/// What the engine said of its upscaler as it began with it: kept, so that AMD's library can be asked for the same once more.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Described {
    flags: u32,
    most: [u32; 2],
    output: [u32; 2],
    version: Option<u32>,
}

impl Described {
    /// # Safety
    /// As for [`Context::new`].
    pub(super) unsafe fn of(desc: *const u8) -> Described {
        // SAFETY: by contract.
        let (engine, version) = unsafe {
            let engine = desc.cast::<Create>().read_unaligned();
            (engine, version_in(engine.header.next))
        };
        Described { flags: engine.flags, most: engine.most, output: engine.output, version }
    }

    /// The same description again, for as long as `f` runs.
    fn with<R>(&self, f: impl FnOnce(*const u8) -> R) -> R {
        let mut version = self.version.map(|version| Version { header: alone(VERSION), version });
        let next = version.as_mut().map_or(std::ptr::null_mut(), |version| &raw mut version.header);
        let create = Create { header: Header { kind: CREATE, next }, flags: self.flags, most: self.most, output: self.output, message: None };
        f((&raw const create).cast())
    }

    /// Asks the library once more.
    pub(super) fn again(&self, device: &ID3D12Device) -> Result<Context, String> {
        super::crash::here()?;
        // SAFETY: a description as the engine's, there for the call.
        self.with(|desc| unsafe { Context::new(device, desc) })
    }
}

/// The version of the headers the engine's descriptions are from: in the chain, beside the console's device.
///
/// # Safety
/// `next` is the chain of one of the engine's descriptions.
unsafe fn version_in(mut next: *mut Header) -> Option<u32> {
    let mut version = None;
    for _ in 0..8 {
        if next.is_null() {
            break;
        }
        // SAFETY: by contract; the kind says what it is.
        unsafe {
            let header = next.read_unaligned();
            if header.kind == VERSION {
                version = Some(next.cast::<Version>().read_unaligned().version);
            }
            next = header.next;
        }
    }
    version
}

const _: () = {
    assert!(size_of::<Pinned>() == 0x18 && std::mem::offset_of!(Pinned, id) == 0x10);
    assert!(size_of::<Named>() == 0x30 && size_of::<Create>() == 0x30 && size_of::<Picture>() == 0x1B0);
    assert!(std::mem::offset_of!(Picture, jitter) == 0x168 && std::mem::offset_of!(Picture, sharpness) == 0x18C && std::mem::offset_of!(Picture, reset) == 0x198);
};

/// Where the picture goes, in [`Picture::textures`].
pub(super) const OUT: usize = 6;

/// The library's functions. A context is for one thread at a time.
pub(super) struct Library {
    create: unsafe extern "C" fn(*mut *mut c_void, *mut Header, *const c_void) -> u32,
    destroy: unsafe extern "C" fn(*mut *mut c_void, *const c_void) -> u32,
    query: unsafe extern "C" fn(*mut *mut c_void, *mut Header) -> u32,
    dispatch: unsafe extern "C" fn(*mut *mut c_void, *const Header) -> u32,
    configure: unsafe extern "C" fn(*mut *mut c_void, *const Header) -> u32,
}

static FSR: OnceLock<Library> = OnceLock::new();
static ACTIVE_VERSION: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Whether FSR is to be had.
pub(super) fn there() -> bool {
    FSR.get().is_some()
}

/// The active FSR upscaler version string reported by the library when the context was created.
pub(crate) fn active_version() -> Option<String> {
    ACTIVE_VERSION.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The active FSR frame generation version string reported by the library when the context was created.
pub(crate) fn active_fg_version() -> Option<String> {
    generated::active_version()
}

/// Loads the library of `folder`: what it can be called by, and its file.
pub(super) fn load(folder: &Path) -> Result<(Library, PathBuf), String> {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW};
    let path = std::path::absolute(folder.join(LIBRARY)).map_err(|e| e.to_string())?;
    let name: Vec<u16> = std::os::windows::ffi::OsStrExt::encode_wide(path.as_os_str()).chain([0]).collect();
    // SAFETY: a text with an end. (The libraries it needs are looked for beside it.)
    let library = unsafe { LoadLibraryExW(name.as_ptr(), std::ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
    if library.is_null() {
        return Err(format!("{} cannot be loaded: {}", path.display(), std::io::Error::last_os_error()));
    }
    let export = |name: &CStr| {
        // SAFETY: a library that stays, a text with an end.
        unsafe { GetProcAddress(library, name.as_ptr().cast()) }.map(|f| f as usize).ok_or_else(|| format!("{LIBRARY} has no {}", name.to_string_lossy()))
    };
    // SAFETY: the exports by their header.
    let fsr = unsafe {
        Library {
            create: std::mem::transmute::<usize, unsafe extern "C" fn(*mut *mut c_void, *mut Header, *const c_void) -> u32>(export(c"ffxCreateContext")?),
            destroy: std::mem::transmute::<usize, unsafe extern "C" fn(*mut *mut c_void, *const c_void) -> u32>(export(c"ffxDestroyContext")?),
            query: std::mem::transmute::<usize, unsafe extern "C" fn(*mut *mut c_void, *mut Header) -> u32>(export(c"ffxQuery")?),
            dispatch: std::mem::transmute::<usize, unsafe extern "C" fn(*mut *mut c_void, *const Header) -> u32>(export(c"ffxDispatch")?),
            configure: std::mem::transmute::<usize, unsafe extern "C" fn(*mut *mut c_void, *const Header) -> u32>(export(c"ffxConfigure")?),
        }
    };
    Ok((fsr, path))
}

/// Loads the library of `folder` and asks it what it has for this card.
fn prepare(device: &ID3D12Device, folder: &Path) -> Result<String, String> {
    let (fsr, path) = load(folder)?;
    let versions = versions(&fsr, device, CREATE);
    if versions.is_empty() {
        return Err(format!("{} has no upscaler for this card (is {UPSCALER} beside it?)", path.display()));
    }
    let generators = self::versions(&fsr, device, generated::CREATE);
    let _ = FSR.set(fsr);
    let none = || format!("AMD's library has none for this card (is {} beside {LIBRARY}?)", generated::PART);
    generate::offered(Generator::Fsr, if generators.is_empty() { Err(none()) } else { Ok(generated::MOST) });
    Ok(format!("{}; versions: {}; of frame generation: {}", path.display(), named(&versions), if generators.is_empty() { "none".into() } else { named(&generators) }))
}

fn text(name: *const i8) -> String {
    if name.is_null() {
        return "?".into();
    }
    // SAFETY: a text with an end, which the library keeps.
    unsafe { CStr::from_ptr(name) }.to_string_lossy().into_owned()
}

fn named(versions: &[(u64, String)]) -> String {
    versions.iter().map(|v| v.1.as_str()).collect::<Vec<_>>().join(", ")
}

/// `XIAOHU_NATIVE_RADEON_FSR31_DEFAULT=1` (off by default): when no explicit FSR version switch is set, prefer FSR 3.1
/// on RX 6000 and RX 7000 cards (upscaler and frame generation) while keeping the library default (FSR 4) on RX 9000.
pub(super) fn fsr31_default() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_native_core::switch::on("XIAOHU_NATIVE_RADEON_FSR31_DEFAULT"))
}

/// Whether FSR 3.1 is to answer though the library has a newer one, as `XIAOHU_NATIVE_FSR_VERSION` says: `3.1`, or `card`: on an RX 6000 or 7000. Those have
/// no units of their own for FSR 4's network and work it out like any other program. Not set, or anything else: the library chooses.
fn wants_three(said: Option<&str>, card: Option<Radeon>) -> bool {
    wants_three_with(said, card, false)
}

/// As [`wants_three`], defaulting unset `said` to `card` when `default_card` (`XIAOHU_NATIVE_RADEON_FSR31_DEFAULT`) is on.
fn wants_three_with(said: Option<&str>, card: Option<Radeon>, default_card: bool) -> bool {
    match said.map(str::trim) {
        Some("3" | "3.1") => true,
        Some(word) if word.eq_ignore_ascii_case("card") => matches!(card, Some(Radeon::Rdna2 | Radeon::Rdna3)),
        None if default_card => matches!(card, Some(Radeon::Rdna2 | Radeon::Rdna3)),
        _ => false,
    }
}

/// Whether FSR 3.1 is preferred on an RX 6000 or 7000 where nobody named a version: by `XIAOHU_NATIVE_RADEON_FSR31_DEFAULT`, or by the player's word
/// `faster` in the row of the upscaler's model (F1 > Picture > DLSS model), which stands for the lighter one of whoever makes the pictures. By AMD's own
/// tables (FidelityFX SDK, `docs/techniques/super-resolution-ml.md` and `super-resolution-temporal.md`) FSR 4 takes 2.0 to 3.2 ms there (RX 7800 XT 2.05 and
/// RX 6700 XT 2.46 at 2560x1440, RX 6900 XT 3.19 at 3840x2160) and FSR 3.1 0.4 to 1.0 ms for the same pictures; FSR 3.1 keeps 20 to 120 MB more.
fn prefers_three(switch: bool, faster: bool) -> bool {
    switch || faster
}

/// Whether FSR 3.1 is tried where the library refuses its own choice (`auto`).
fn tries_three_next(said: Option<&str>) -> bool {
    said.is_some_and(|word| word.trim().eq_ignore_ascii_case("auto"))
}

/// The newest FSR 3.1 of what the library has.
fn newest_three(all: &[(u64, String)]) -> Option<&(u64, String)> {
    let numbers = |name: &str| -> Option<[u32; 3]> {
        let not = |c: char| !c.is_ascii_digit();
        let mut parts = name.trim_start_matches(not).split('.').map(|part| part.trim_end_matches(not).parse::<u32>().ok());
        Some([parts.next()??, parts.next()??, parts.next().flatten().unwrap_or(0)])
    };
    let three = |v: &(u64, String)| numbers(&v.1).filter(|n| v.0 != 0 && n[0] == 3 && n[1] >= 1);
    all.iter().filter(|v| three(v).is_some()).max_by_key(|v| three(v))
}

/// What it has for this card of the kind that `of` makes, by its number and its name, the newest first.
fn versions(fsr: &Library, device: &ID3D12Device, of: u64) -> Vec<(u64, String)> {
    let mut count = 0u64;
    let mut ask = Versions { header: alone(VERSIONS), of, device: device.as_raw(), count: &mut count, ids: std::ptr::null_mut(), names: std::ptr::null_mut() };
    // SAFETY: a question without a context, and a place for the number.
    if unsafe { (fsr.query)(std::ptr::null_mut(), &mut ask.header) } != 0 || count == 0 {
        return Vec::new();
    }
    let (mut ids, mut names) = (vec![0u64; count as usize], vec![std::ptr::null(); count as usize]);
    (ask.ids, ask.names) = (ids.as_mut_ptr(), names.as_mut_ptr());
    // SAFETY: room for as many as it said.
    if unsafe { (fsr.query)(std::ptr::null_mut(), &mut ask.header) } != 0 {
        return Vec::new();
    }
    ids.into_iter().zip(names.into_iter().map(text)).collect()
}

/// Gets FSR ready if there is a folder with it ([`files`]).
pub(super) fn install(device: &ID3D12Device) {
    let home = files::home();
    let mut folder = match files::first(&files::places()) {
        Ok((folder, passed)) => {
            if !passed.is_empty() {
                tracing::info!("FSR: from {}; not from {passed}", folder.display());
            }
            folder
        }
        Err(looked) => {
            tracing::info!("FSR: not to be had. Looked in {looked}. `Get-AMD-FSR.cmd` fetches AMD's files");
            return;
        }
    };
    if OWN.load(Relaxed) {
        match home.ok_or("there is no folder for it".to_owned()).and_then(|home| with_own(&home, &folder)) {
            Ok(made) => {
                tracing::info!("FSR: with the player's own upscaler (FSR 4 INT8 model), in {}", made.display());
                folder = made;
            }
            Err(why) => tracing::warn!("FSR: AMD's own upscaler, not the FSR 4 INT8 model: {why}"),
        }
    }
    match prepare(device, &folder) {
        Ok(what) => tracing::info!("FSR: ready ({what})"),
        Err(why) => tracing::warn!("FSR: not to be had: {why}"),
    }
}

/// What the library has to say.
unsafe extern "C" fn message(kind: u32, text: *const u16) {
    static SAID: AtomicU64 = AtomicU64::new(0);
    if text.is_null() || SAID.fetch_add(1, Relaxed) >= 50 {
        return;
    }
    // SAFETY: a text with an end, there for the call.
    let text = unsafe { String::from_utf16_lossy(windows::core::PCWSTR(text).as_wide()) };
    tracing::warn!("FSR: the library says ({}): {}", if kind == 0 { "an error" } else { "a warning" }, text.trim_end());
}

/// A context of the library's.
pub(super) struct Context {
    library: &'static Library,
    made: *mut c_void,
}

// SAFETY: the library's name for something, used by one thread at a time (whoever holds the engine's contexts).
unsafe impl Send for Context {}

impl Drop for Context {
    /// (Only when the card is through with all it recorded.)
    fn drop(&mut self) {
        if super::crash::is_gone() {
            return;
        }
        // SAFETY: made by the library, and nobody uses it any more.
        unsafe { (self.library.destroy)(&mut self.made, std::ptr::null()) };
    }
}

impl Context {
    /// What the engine describes, made for our device.
    ///
    /// # Safety
    /// `desc` is the engine's description of an upscaler, with its chain.
    pub(super) unsafe fn new(device: &ID3D12Device, desc: *const u8) -> Result<Context, String> {
        let library = FSR.get().ok_or("it is not there")?;
        let said = std::env::var("XIAOHU_NATIVE_FSR_VERSION").ok();
        let faster = super::dlss::faster_chosen();
        let default_card = prefers_three(fsr31_default(), faster);
        if wants_three_with(said.as_deref(), card::radeon(), default_card) {
            let all = versions(library, device, CREATE);
            match newest_three(&all) {
                // SAFETY: by contract.
                Some((id, name)) => match unsafe { Context::of(library, device, desc, Some(*id)) } {
                    Ok(context) => {
                        if said.is_none() && faster {
                            tracing::info!("FSR: \"faster\": {name} makes the pictures in the place of the library's newest (F1 > Picture > DLSS model, or XIAOHU_NATIVE_FSR_VERSION)");
                        }
                        return Ok(context);
                    }
                    Err(why) => tracing::warn!("FSR: {name} was asked for (XIAOHU_NATIVE_FSR_VERSION), but {why}. The library chooses"),
                },
                None => tracing::warn!("FSR: 3.1 was asked for (XIAOHU_NATIVE_FSR_VERSION), but the library has only {}. It chooses", named(&all)),
            }
        }
        // SAFETY: by contract.
        let why = match unsafe { Context::of(library, device, desc, None) } {
            Ok(context) => return Ok(context),
            Err(why) => why,
        };
        if !tries_three_next(said.as_deref()) && !(said.is_none() && default_card) {
            return Err(why);
        }
        let all = versions(library, device, CREATE);
        let Some((id, name)) = newest_three(&all) else { return Err(why) };
        tracing::warn!("FSR: {why} by the library's own choice; {name} is tried (XIAOHU_NATIVE_FSR_VERSION=auto)");
        // SAFETY: by contract.
        unsafe { Context::of(library, device, desc, Some(*id)) }
    }

    /// `id`: the number of the version that is to answer; `None`: the library chooses.
    ///
    /// # Safety
    /// As [`Self::new`].
    unsafe fn of(library: &'static Library, device: &ID3D12Device, desc: *const u8, id: Option<u64>) -> Result<Context, String> {
        // SAFETY: by contract.
        let (engine, version) = unsafe {
            let engine = desc.cast::<Create>().read_unaligned();
            (engine, version_in(engine.header.next))
        };
        let mut version = version.map(|version| Version { header: alone(VERSION), version });
        let mut backend = Backend { header: alone(BACKEND), device: device.as_raw() };
        if let Some(version) = &mut version {
            backend.header.next = &mut version.header;
        }
        let backend = &raw mut backend.header;
        let mut pinned = Pinned { header: Header { kind: PINNED, next: backend }, id: id.unwrap_or(0) };
        let next = if id.is_some() { &raw mut pinned.header } else { backend };
        let mut create = Create { header: Header { kind: CREATE, next }, message: Some(message), ..engine };
        let mut made = std::ptr::null_mut();
        // SAFETY: a chain of our descriptions, there for the call.
        let said = unsafe { (library.create)(&mut made, &mut create.header, std::ptr::null()) };
        if said != 0 || made.is_null() {
            return Err(format!("{:?} to {:?} is refused ({said})", engine.most, engine.output));
        }
        let mut context = Context { library, made };
        let mut provider = Provider { header: alone(PROVIDER), id: 0, name: std::ptr::null() };
        // SAFETY: the context just made, and a place for the answer.
        let named = unsafe { (library.query)(&mut context.made, &mut provider.header) } == 0;
        let provider_name = text(if named { provider.name } else { std::ptr::null() });
        if named && provider_name != "?" {
            *ACTIVE_VERSION.lock().unwrap_or_else(|e| e.into_inner()) = Some(provider_name.clone());
        }
        tracing::info!("FSR: made for at most {:?} to {:?}, marks {:#x}: {}", engine.most, engine.output, engine.flags, provider_name);
        Ok(context)
    }

    /// The engine's question, if the library answers those.
    ///
    /// # Safety
    /// `desc` is the engine's description of a question, with places for the answers.
    pub(super) unsafe fn query(&mut self, desc: *const u8) -> Option<u32> {
        // SAFETY: by contract.
        let words = match unsafe { desc.cast::<u64>().read_unaligned() } {
            0x1_0004 => 4,
            0x1_0005 => 5,
            0x1_0008 => 3,
            _ => return None,
        };
        let mut copy = [0u64; 5];
        // SAFETY: as long as a question of its kind is.
        unsafe { std::ptr::copy_nonoverlapping(desc, copy.as_mut_ptr().cast(), 8 * words) };
        copy[1] = 0;
        // SAFETY: a context of the library's, a question it knows.
        Some(unsafe { (self.library.query)(&mut self.made, copy.as_mut_ptr().cast()) })
    }

    /// Records a picture. The textures, in the order the description has them, are at [`super::passes::Is::Read`], the last at
    /// [`super::passes::Is::Written`]; they are left so.
    ///
    /// # Safety
    /// `desc` is the engine's description of a picture; `list` is open and ours, and what is named stays until the card is through with it.
    #[cfg(test)]
    pub(super) unsafe fn record(&mut self, list: &ID3D12GraphicsCommandList7, desc: *const u8, textures: [Option<&ID3D12Resource>; OUT + 1], sharpness: f32) -> Result<(), String> {
        // SAFETY: by contract.
        unsafe { self.record_clean(list, desc, textures, sharpness, false, false) }
    }

    /// As [`Self::record`], optionally sanitizing non-finite/non-positive scalars (`clean`); `force_reset`: nothing before this picture counts.
    ///
    /// # Safety
    /// As [`Self::record`].
    pub(super) unsafe fn record_clean(
        &mut self,
        list: &ID3D12GraphicsCommandList7,
        desc: *const u8,
        textures: [Option<&ID3D12Resource>; OUT + 1],
        sharpness: f32,
        clean: bool,
        force_reset: bool,
    ) -> Result<(), String> {
        super::crash::here()?;
        // SAFETY: by contract.
        let mut picture = unsafe { desc.cast::<Picture>().read_unaligned() };
        picture.header.next = std::ptr::null_mut();
        picture.list = list.as_raw();
        for (n, (named, texture)) in picture.textures.iter_mut().zip(textures).enumerate() {
            *named = texture.map_or(NONE, |t| describe(t, if n == OUT { WRITTEN } else { READ }));
        }
        (picture.sharpen, picture.sharpness) = (u8::from(sharpness > 0.0), sharpness);
        if clean {
            sanitize_picture(&mut picture, force_reset);
        } else if force_reset {
            picture.reset = 1;
        }
        // SAFETY: by contract.
        match unsafe { (self.library.dispatch)(&mut self.made, &picture.header) } {
            0 => Ok(()),
            said => Err(format!("the library refuses a picture ({said})")),
        }
    }
}

/// Replaces non-finite jitter, zero/non-finite motion-vector scale, non-positive/non-finite
/// pre-exposure and frame delta, and applies a forced temporal history reset.
fn sanitize_picture(picture: &mut Picture, force_reset: bool) {
    for j in &mut picture.jitter {
        if !j.is_finite() {
            *j = 0.0;
        }
    }
    for s in &mut picture.vectors {
        if !s.is_finite() || *s == 0.0 {
            *s = 1.0;
        }
    }
    if !picture.pre_exposure.is_finite() || picture.pre_exposure <= 0.0 {
        picture.pre_exposure = 1.0;
    }
    if !picture.milliseconds.is_finite() || picture.milliseconds <= 0.0 {
        picture.milliseconds = 16.667;
    }
    if force_reset {
        picture.reset = 1;
    }
}

/// The library's number for a format (0: it has none).
fn number(format: DXGI_FORMAT) -> u32 {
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
        DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_D32_FLOAT_S8X24_UINT | DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS | DXGI_FORMAT_D32_FLOAT | DXGI_FORMAT_R32_FLOAT => 28,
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

/// A texture as the library has it described.
fn describe(texture: &ID3D12Resource, state: u32) -> Named {
    // SAFETY: a plain query.
    let desc = unsafe { texture.GetDesc() };
    let depth = match desc.Format {
        DXGI_FORMAT_D16_UNORM | DXGI_FORMAT_D32_FLOAT => 1 << 2,
        DXGI_FORMAT_D24_UNORM_S8_UINT | DXGI_FORMAT_D32_FLOAT_S8X24_UINT => 1 << 2 | 1 << 5,
        _ => 0,
    };
    let kind = match (desc.Dimension, desc.DepthOrArraySize) {
        (D3D12_RESOURCE_DIMENSION_TEXTURE1D, _) => 1,
        (D3D12_RESOURCE_DIMENSION_TEXTURE2D, 6) => 3,
        (D3D12_RESOURCE_DIMENSION_TEXTURE2D, _) => 2,
        (D3D12_RESOURCE_DIMENSION_TEXTURE3D, _) => 4,
        _ => 0,
    };
    Named {
        resource: texture.as_raw(),
        kind,
        format: number(desc.Format),
        width: desc.Width as u32,
        height: desc.Height,
        depth: desc.DepthOrArraySize.into(),
        levels: desc.MipLevels.into(),
        flags: 0,
        usage: depth | if desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS) { 1 << 1 } else { 0 },
        state,
    }
}

#[cfg(test)]
#[path = "fsr_tests.rs"]
mod tests;
