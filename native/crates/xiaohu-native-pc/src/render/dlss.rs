//! NVIDIA's DLSS in the place of the engine's upscaler, and the engine's calls to it, which go on to AMD's FSR if that is to do it ([`super::fsr`]).
//!
//! The engine can hand its picture to an upscaler that is not its own ([`super::upscaler`]: which, and how large the engine draws for it). It then
//! calls four functions of a library of AMD's (their descriptions are public: `ffx_api.h`, `ffx_upscale.h`). Those four are here and are answered by
//! DLSS, which is recorded in a list of ours where the engine's call stands ([`Recorder::aside`]). The library with NVIDIA's part of it comes with the
//! driver and is called through its exports (`nvsdk_ngx.h`); nothing of it is in this program. From Xiaohu Native's `dlss.rs` (GPL-3.0-or-later).
use std::collections::HashMap;
use std::ffi::{CStr, OsStr, c_void};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use super::arch::{DlssTier, dlss_tier};
use super::clock;
use super::fsr;
use super::passes::{Is, plain, turn};
use super::recorder::Recorder;
use super::rr;
use super::sharpen;
use super::stretch;
use super::textures::Tex;
use super::upscaler::{self, Who};

pub(super) type Params = c_void;
type Init = unsafe extern "C" fn(*const u8, i32, *const u8, *const u16, *mut c_void, u32, *const Info) -> u32;
pub(super) type GetParams = unsafe extern "C" fn(*mut *mut Params) -> u32;
type Destroy = unsafe extern "C" fn(*mut Params) -> u32;
type Create = unsafe extern "C" fn(*mut c_void, i32, *mut Params, *mut *mut c_void) -> u32;
type Evaluate = unsafe extern "C" fn(*mut c_void, *const c_void, *const Params, *const c_void) -> u32;
type Release = unsafe extern "C" fn(*mut c_void) -> u32;

/// `NVSDK_NGX_FeatureCommonInfo`.
#[repr(C)]
struct Info {
    paths: *const *const u16,
    count: u32,
    internal: *mut c_void,
    log: usize,
    level: u32,
    alone: bool,
}

/// Places in the table of `NVSDK_NGX_Parameter`: the compiler puts functions of one name in the reverse order.
pub(super) mod slot {
    pub(in super::super) const SET_POINTER: usize = 0;
    pub(super) const SET_RESOURCE: usize = 1;
    pub(super) const SET_I32: usize = 3;
    pub(super) const SET_U32: usize = 4;
    pub(super) const SET_F32: usize = 6;
    pub(in super::super) const GET_I32: usize = 11;
    pub(in super::super) const GET_U32: usize = 12;
}

#[derive(Clone, Copy)]
pub(super) struct Map(pub(super) *mut Params);

impl Map {
    fn at(self, slot: usize) -> usize {
        // SAFETY: a live object of the library's, its table first; the table has 17 places.
        unsafe { (*(self.0 as *const *const usize)).add(slot).read() }
    }

    pub(super) fn u32(self, name: &CStr, value: u32) {
        // SAFETY: the table's function for this kind of value, by the library's header; a text with an end.
        unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(*mut Params, *const i8, u32)>(self.at(slot::SET_U32))(self.0, name.as_ptr(), value) }
    }

    pub(super) fn i32(self, name: &CStr, value: i32) {
        // SAFETY: as above.
        unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(*mut Params, *const i8, i32)>(self.at(slot::SET_I32))(self.0, name.as_ptr(), value) }
    }

    pub(super) fn f32(self, name: &CStr, value: f32) {
        // SAFETY: as above.
        unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(*mut Params, *const i8, f32)>(self.at(slot::SET_F32))(self.0, name.as_ptr(), value) }
    }

    pub(super) fn resource(self, name: &CStr, value: *mut c_void) {
        // SAFETY: as above.
        unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(*mut Params, *const i8, *mut c_void)>(self.at(slot::SET_RESOURCE))(self.0, name.as_ptr(), value) }
    }

    /// The library reads what is there when it is called next.
    pub(super) fn pointer(self, name: &CStr, value: *const c_void) {
        // SAFETY: as above.
        unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(*mut Params, *const i8, *const c_void)>(self.at(slot::SET_POINTER))(self.0, name.as_ptr(), value) }
    }

    pub(super) fn get(self, slot: usize, name: &CStr) -> Option<u32> {
        let mut out = 0u64;
        // SAFETY: as above; no kind of value has more than eight bytes.
        let said = unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(*const Params, *const i8, *mut u64) -> u32>(self.at(slot))(self.0, name.as_ptr(), &mut out) };
        well(said).then_some(out as u32)
    }
}

/// Failures are 0xBAD0_0000 and on.
pub(super) fn well(said: u32) -> bool {
    said & 0xFFF0_0000 != 0xBAD0_0000
}

#[derive(Clone, Copy)]
pub(super) struct Ngx {
    pub(super) allocate: GetParams,
    pub(super) destroy: Destroy,
    pub(super) create: Create,
    pub(super) evaluate: Evaluate,
    pub(super) release: Release,
}

pub(super) static NGX: OnceLock<Ngx> = OnceLock::new();
/// The library is for one thread at a time.
pub(super) static ONE: Mutex<()> = Mutex::new(());

/// Whether DLSS is to be had.
pub(crate) fn there() -> bool {
    NGX.get().is_some()
}

/// Its file alone is missing: the card could have it.
static FILE_MISSING: AtomicBool = AtomicBool::new(false);

pub(super) fn is_file_missing() -> bool {
    FILE_MISSING.load(Relaxed)
}

/// The card could have it, and the driver is too old for the file.
static OLD_DRIVER: AtomicBool = AtomicBool::new(false);

pub(super) fn is_driver_old() -> bool {
    OLD_DRIVER.load(Relaxed)
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// Where the driver says its part is.
fn cores() -> Vec<String> {
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    let keys = [
        (r"SYSTEM\CurrentControlSet\Services\nvlddmkm\Parameters\NGXCore", "NGXPath"),
        (r"SYSTEM\CurrentControlSet\Services\nvlddmkm\NGXCore", "NGXPath"),
        (r"SOFTWARE\NVIDIA Corporation\Global\NGXCore", "FullPath"),
    ];
    let read = |(key, value): (&str, &str)| {
        let (key, value, mut text, mut bytes) = (wide(key), wide(value), vec![0u16; 1024], 2048u32);
        // SAFETY: texts with an end, and room for so many bytes.
        let said = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, key.as_ptr(), value.as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), text.as_mut_ptr().cast(), &mut bytes) };
        let end = text.iter().position(|&c| c == 0)?;
        (said == 0).then(|| format!(r"{}\_nvngx.dll", String::from_utf16_lossy(&text[..end]).trim_end_matches('\\')))
    };
    keys.into_iter().filter_map(read).collect()
}

/// Gets the driver's part ready. `models`: folders with `nvngx_dlss.dll`. An error says why DLSS is not to be had.
pub(super) fn prepare(device: &ID3D12Device, models: &[std::path::PathBuf]) -> Result<String, String> {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW};
    // SAFETY: texts with an end; the driver's own library.
    let found = cores().into_iter().find_map(|path| {
        let library = unsafe { LoadLibraryExW(wide(&path).as_ptr(), std::ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
        (!library.is_null()).then_some((library, path))
    });
    let (library, path) = found.ok_or("the driver has no part for it")?;
    let export = |name: &CStr| {
        // SAFETY: a library that stays, a text with an end.
        unsafe { GetProcAddress(library, name.as_ptr().cast()) }.map(|f| f as usize).ok_or_else(|| format!("the driver's part has no {}", name.to_string_lossy()))
    };
    // SAFETY: the exports by their header.
    let (init, able, ngx) = unsafe {
        (
            std::mem::transmute::<usize, Init>(export(c"NVSDK_NGX_D3D12_Init_ProjectID")?),
            std::mem::transmute::<usize, GetParams>(export(c"NVSDK_NGX_D3D12_GetCapabilityParameters")?),
            Ngx {
                allocate: std::mem::transmute::<usize, GetParams>(export(c"NVSDK_NGX_D3D12_AllocateParameters")?),
                destroy: std::mem::transmute::<usize, Destroy>(export(c"NVSDK_NGX_D3D12_DestroyParameters")?),
                create: std::mem::transmute::<usize, Create>(export(c"NVSDK_NGX_D3D12_CreateFeature")?),
                evaluate: std::mem::transmute::<usize, Evaluate>(export(c"NVSDK_NGX_D3D12_EvaluateFeature")?),
                release: std::mem::transmute::<usize, Release>(export(c"NVSDK_NGX_D3D12_ReleaseFeature")?),
            },
        )
    };
    // (It may look into these at any time.)
    let folders: Vec<*const u16> = models.iter().map(|m| wide(&m.to_string_lossy()).leak().as_ptr()).collect();
    let folders = folders.leak();
    let info = Box::leak(Box::new(Info { paths: folders.as_ptr(), count: folders.len() as u32, internal: std::ptr::null_mut(), log: 0, level: 0, alone: false }));
    let data = wide(&std::env::temp_dir().to_string_lossy());
    // SAFETY: texts with an end, a live device, and what stays for good.
    let said = unsafe { init(c"6e0c1f52-5b0a-4c1e-9d63-2f1a7c9b4d10".as_ptr().cast(), 0, c"1.0".as_ptr().cast(), data.as_ptr(), device.as_raw(), 0x15, info) };
    if !well(said) {
        return Err(format!("it does not begin ({said:#x})"));
    }
    let mut can = std::ptr::null_mut();
    // SAFETY: a place for the answer.
    let said = unsafe { able(&mut can) };
    if !well(said) || can.is_null() {
        return Err(format!("it does not say what it can do ({said:#x})"));
    }
    let map = Map(can);
    // (Whether its table is the one we think it is.)
    map.u32(c"xiaohu-native.try", 0x1234_5678);
    if map.get(slot::GET_U32, c"xiaohu-native.try") != Some(0x1234_5678) {
        return Err("its parameters are laid out in a way we do not know".into());
    }
    super::neural::core_is(&ngx, able);
    let there = map.get(slot::GET_I32, c"SuperSampling.Available");
    let why = map.get(slot::GET_I32, c"SuperSampling.FeatureInitResult");
    let old = is_old(map.get(slot::GET_I32, c"SuperSampling.NeedsUpdatedDriver"), why);
    let rays = [c"SuperSamplingDenoising.Available", c"SuperSamplingDenoising.NeedsUpdatedDriver", c"SuperSamplingDenoising.FeatureInitResult"].map(|n| map.get(slot::GET_I32, n));
    // (Which card it is has a say in what is told of frame generation.)
    super::arch::card_is(device);
    let generates = super::dlssg::able(map);
    // SAFETY: what it made for us.
    unsafe { (ngx.destroy)(can) };
    if there != Some(1) {
        let missing = missing(why, models.iter().any(|m| m.join(super::nvidia_files::UPSCALER).is_file()));
        if let Some(missing) = &missing {
            FILE_MISSING.store(true, Relaxed);
            super::generate::offered(super::generate::Generator::Dlss, Err(missing.clone()));
        }
        OLD_DRIVER.store(old && missing.is_none(), Relaxed);
        let without = if old { "the driver is too old for it" } else { "this card or driver has none" };
        return Err(missing.unwrap_or_else(|| format!("{without} ({why:x?})")));
    }
    rr::offered(rr::answer(rays, models.iter().any(|m| m.join(super::nvidia_files::RAYS).is_file())));
    let _ = NGX.set(ngx);
    super::generate::offered(super::generate::Generator::Dlss, generates);
    Ok(path)
}

/// What to do where the card could have DLSS and only the library's file is not there: `why` it is not to be had, and whether the `file` is in one of
/// the folders looked in.
fn missing(why: Option<u32>, file: bool) -> Option<String> {
    /// NVSDK_NGX_Result_FAIL_FeatureNotFound
    const NOT_FOUND: u32 = 0xBAD0_0004;
    (why == Some(NOT_FOUND) && !file).then(|| format!("{} is missing: `Get-NVIDIA-DLSS.cmd` fetches it", super::nvidia_files::UPSCALER))
}

/// Whether it asks for a newer driver: `needs` and `why` as the library says them.
fn is_old(needs: Option<u32>, why: Option<u32>) -> bool {
    /// NVSDK_NGX_Result_FAIL_OutOfDate
    const OUT_OF_DATE: u32 = 0xBAD0_000C;
    needs == Some(1) || why == Some(OUT_OF_DATE)
}

/// Gets DLSS ready if it is to be had.
pub(super) fn install(device: &ID3D12Device) {
    let models = super::nvidia_files::folders();
    match prepare(device, &models) {
        Ok(path) => tracing::info!("DLSS: ready ({path}; models: {models:?})"),
        Err(why) => tracing::warn!("DLSS: not to be had: {why}"),
    }
}

/// Our function for one of the library's names.
pub(crate) fn function(name: &str) -> Option<usize> {
    let ours = match name {
        "ffxCreateContext" => create as *const () as usize,
        "ffxDestroyContext" => destroy as *const () as usize,
        "ffxQuery" => query as *const () as usize,
        "ffxDispatch" => dispatch as *const () as usize,
        _ => return None,
    };
    upscaler::any().then_some(ours)
}

const DONE: u32 = 0;
const FAILED: u32 = 1;
const UNKNOWN: u32 = 2;
const WRONG: u32 = 6;

// How the engine describes its upscaler.
const HDR: u32 = 1;
const VECTORS_AT_OUTPUT: u32 = 1 << 1;
const VECTORS_JITTERED: u32 = 1 << 2;
const DEPTH_INVERTED: u32 = 1 << 3;
const AUTO_EXPOSURE: u32 = 1 << 5;

struct Feature {
    handle: usize,
    params: usize,
    render: [u32; 2],
    output: [u32; 2],
    auto_exposure: bool,
    model: u32,
    part: i32,
    /// Measured local card VRAM delta when created without `ngx_memory` callbacks.
    measured_bytes: u64,
}

#[derive(Default)]
struct Asked {
    flags: u32,
    most: [u32; 2],
    feature: Option<Feature>,
    /// While the part `dlss_lighter` takes turns: the one of the other model, so that neither is made anew with every turn. Else none.
    spare: Option<Feature>,
    /// The one that takes the noise out of rays too ([`super::rr`]), since when it has made every picture, and how many that were.
    rays: Option<Feature>,
    /// While `rr_lighter` takes turns: the other Ray Reconstruction model, kept beside `rays` so turns do not recreate it.
    rays_spare: Option<Feature>,
    steady: Option<(Instant, u32)>,
    /// Pictures in a row it could not make.
    missed: u32,
    /// The camera of the picture right before this one, if that was one with the rays.
    before: Option<rr::View>,
    /// AMD's, if that is who does it ([`super::fsr`]), with its measured local VRAM delta.
    fsr: Option<(fsr::Context, u64)>,
    /// AMD's was to do it and did not begin, and there is no DLSS for it.
    wanting: Option<Wanting>,
    /// Sizes and model the library did not begin with, and when that was.
    refused: Option<(([u32; 2], [u32; 2], u32), Instant)>,
    /// Which made the picture before this one (that with the rays: `true`); none: there is nothing before the next.
    last: Option<bool>,
    /// Wall-clock time of the last successful upscaler dispatch (for pause-gap history reset).
    last_dispatch: Option<Instant>,
}

/// AMD's library did not begin with what the engine wants: it is asked for the same once more after a while, as what was in its way may have been the card's
/// memory. (Each try may be a long frame: so ten seconds, twice as long each time, five minutes at the most.)
struct Wanting {
    of: fsr::Described,
    last: Instant,
    tries: u32,
}

impl Wanting {
    fn new(of: fsr::Described, now: Instant) -> Wanting {
        Wanting { of, last: now, tries: 1 }
    }

    fn is_due(&self, now: Instant) -> bool {
        const LONGEST: Duration = Duration::from_secs(300);
        now.saturating_duration_since(self.last) >= (AGAIN * (1u32 << (self.tries - 1).min(8))).min(LONGEST)
    }

    /// Once more in vain, at `now`.
    fn refused(&mut self, now: Instant) {
        (self.last, self.tries) = (now, self.tries.saturating_add(1));
    }
}

/// Why AMD's library makes none of the pictures there are now, though it is to, and whether DLSS does it in its place.
static FSR_MAKES_NONE: Mutex<Option<(String, bool)>> = Mutex::new(None);

/// That, for the menu.
pub(super) fn fsr_makes_none() -> Option<(String, bool)> {
    held(&FSR_MAKES_NONE).clone()
}

/// AMD's library was to make this picture and did not, for `why`: the engine's own is `stretched`, as where DLSS refuses. (Without one the screen keeps the
/// picture before, or shows none at all.) `missed`: so many in a row; its next one counts nothing before it.
pub(super) fn without_fsr(why: String, missed: &mut u32, stretched: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    *missed = missed.saturating_add(1);
    once(&why);
    *held(&FSR_MAKES_NONE) = Some((why, false));
    super::crash::here()?;
    stretched()
}

static CONTEXTS: Mutex<Option<HashMap<usize, Asked>>> = Mutex::new(None);
/// Features nobody records with any more, which lists on their way may still use.
static LEFT: Mutex<Vec<(Instant, usize, usize, u64)>> = Mutex::new(Vec::new());
/// The same of AMD's contexts.
static LEFT_FSR: Mutex<Vec<(Instant, fsr::Context, u64)>> = Mutex::new(Vec::new());
static NEXT: AtomicUsize = AtomicUsize::new(1);
static MADE: AtomicU64 = AtomicU64::new(0);
/// Estimated VRAM held by DLSS/RR/FSR upscaler features when `ngx_memory` callbacks are not active.
static FEATURE_BYTES: AtomicU64 = AtomicU64::new(0);

/// Card memory currently held by the upscaler (DLSS/RR/FSR) and sharpening intermediate buffer.
pub(super) fn bytes_on_card() -> u64 {
    let ngx = super::ngx_memory::bytes();
    let upscaler = if ngx > 0 { ngx } else { FEATURE_BYTES.load(Relaxed) };
    upscaler.saturating_add(super::sharpen::bytes())
}

pub(super) fn held<T>(lock: &'static Mutex<T>) -> std::sync::MutexGuard<'static, T> {
    lock.lock().unwrap_or_else(|e| e.into_inner())
}

/// The card is through with everything recorded so long ago.
const GONE: Duration = Duration::from_secs(5);

/// Whether the one with the rays has made all pictures for a while, so that the other can give its memory back. (By the clock too: a card that is
/// full shows few pictures a second, and needs that memory most.)
fn settled(pictures: u32, lasting: Duration) -> bool {
    pictures >= 300 || (pictures >= 20 && lasting >= Duration::from_secs(5))
}

fn leave(feature: Option<Feature>) {
    if let Some(f) = feature {
        held(&LEFT).push((Instant::now(), f.handle, f.params, f.measured_bytes));
    }
}

/// Lets go of features left long ago. The library is ours meanwhile.
fn sweep(ngx: &Ngx) {
    if super::crash::is_gone() {
        return;
    }
    held(&LEFT).retain(|&(since, handle, params, bytes)| {
        let stays = since.elapsed() < GONE;
        if !stays {
            // SAFETY: made by the library for us; the card is long through with what used them.
            unsafe {
                (ngx.release)(handle as *mut c_void);
                (ngx.destroy)(params as *mut Params);
            }
            if bytes > 0 {
                FEATURE_BYTES.fetch_sub(bytes.min(FEATURE_BYTES.load(Relaxed)), Relaxed);
            }
        }
        stays
    });
}

/// What was left so long ago that the card is through with it.
fn gone<T>(left: &mut Vec<(Instant, T, u64)>, now: Instant) -> Vec<(T, u64)> {
    left.extract_if(.., |(since, ..)| now.saturating_duration_since(*since) >= GONE).map(|(_, old, bytes)| (old, bytes)).collect()
}

/// AMD's contexts left long ago go. (Once a frame: [`create`] only looks when the engine begins with FSR again, and [`super::reset`] at the beginning of a change.
/// One that was left after that would lie on the card until the next change.)
pub(super) fn sweep_fsr() {
    let old = gone(&mut held(&LEFT_FSR), Instant::now());
    if !old.is_empty() {
        // (Nobody begins with the library or has a picture of it meanwhile.)
        let _books = held(&CONTEXTS);
        let freed: u64 = old.iter().map(|(_, b)| *b).sum();
        if freed > 0 {
            FEATURE_BYTES.fetch_sub(freed.min(FEATURE_BYTES.load(Relaxed)), Relaxed);
        }
        drop(old);
    }
}

/// Features and contexts of the size there was, for [`super::reset`].
#[derive(Default)]
pub(super) struct Old {
    ngx: Vec<(usize, usize, u64)>,
    fsr: Vec<(fsr::Context, u64)>,
}

/// All features there are, those that were left and those pictures are made with (the engine begins with other sizes, and with these again it costs the time to
/// make them), and AMD's contexts that were left. None: somebody has the books just now. Only while the card is through with every list, and none is begun.
pub(super) fn takes() -> Option<Old> {
    let mut ngx = super::reset::at_once(&CONTEXTS, |all| {
        let mut gone = Vec::new();
        for asked in all.iter_mut().flat_map(|all| all.values_mut()) {
            gone.extend([asked.feature.take(), asked.spare.take(), asked.rays.take(), asked.rays_spare.take()].into_iter().flatten().map(|f| (f.handle, f.params, f.measured_bytes)));
            (asked.last, asked.last_dispatch, asked.before, asked.steady) = (None, None, None, None);
        }
        gone
    })?;
    ngx.extend(super::reset::at_once(&LEFT, std::mem::take).into_iter().flatten().map(|(_, handle, params, bytes)| (handle, params, bytes)));
    let fsr = super::reset::at_once(&LEFT_FSR, std::mem::take).into_iter().flatten().map(|(_, context, bytes)| (context, bytes)).collect();
    Some(Old { ngx, fsr })
}

impl Old {
    pub(super) fn count(&self) -> [usize; 2] {
        [self.ngx.len(), self.fsr.len()]
    }

    /// Gives them back to their libraries.
    pub(super) fn goes(self) {
        if let Some(ngx) = NGX.get().filter(|_| !self.ngx.is_empty()) {
            let _one = held(&ONE);
            for (handle, params, bytes) in self.ngx {
                // SAFETY: made by the library for us; the card is through with every list there was when they were taken, and nobody has had them since.
                unsafe {
                    (ngx.release)(handle as *mut c_void);
                    (ngx.destroy)(params as *mut Params);
                }
                if bytes > 0 {
                    FEATURE_BYTES.fetch_sub(bytes.min(FEATURE_BYTES.load(Relaxed)), Relaxed);
                }
            }
        }
        let freed: u64 = self.fsr.iter().map(|(_, b)| *b).sum();
        if freed > 0 {
            FEATURE_BYTES.fetch_sub(freed.min(FEATURE_BYTES.load(Relaxed)), Relaxed);
        }
        drop(self.fsr);
    }
}

/// # Safety
/// `desc` is one of the engine's descriptions, which has a `T` there.
unsafe fn field<T: Copy>(desc: *const u8, at: usize) -> T {
    // SAFETY: by contract.
    unsafe { desc.add(at).cast::<T>().read_unaligned() }
}

/// How often the engine began with its upscaler so far: at the start, and whenever a setting wants its pictures made anew.
pub(super) fn begun() -> usize {
    NEXT.load(Relaxed)
}

extern "system" fn create(context: *mut usize, desc: *const u8, _memory: usize) -> u32 {
    if context.is_null() || desc.is_null() {
        return WRONG;
    }
    // SAFETY: a description of the engine's, by its kind, and its place for the answer.
    unsafe {
        if field::<u64>(desc, 0) != 0x1_0000 {
            return UNKNOWN;
        }
        let mut asked = Asked { flags: field(desc, 0x10), most: [field(desc, 0x14), field(desc, 0x18)], ..Asked::default() };
        // (The engine begins anew with every reset, which is when another upscaler counts.)
        *held(&FSR_MAKES_NONE) = None;
        if upscaler::who() == Who::Fsr {
            held(&LEFT_FSR).retain(|(since, _, bytes)| {
                let stays = since.elapsed() < GONE;
                if !stays && *bytes > 0 {
                    FEATURE_BYTES.fetch_sub((*bytes).min(FEATURE_BYTES.load(Relaxed)), Relaxed);
                }
                stays
            });
            let device = super::card::get().map(|card| card.device.clone());
            let before = super::card::memory_used().map(|[used, _]| used);
            match device.ok_or("there is no card".to_owned()).and_then(|device| super::crash::here().and_then(|()| fsr::Context::new(&device, desc))) {
                Ok(context) => {
                    let delta = before.zip(super::card::memory_used().map(|[used, _]| used)).map_or(0, |(b, a)| a.saturating_sub(b));
                    if delta > 0 {
                        FEATURE_BYTES.fetch_add(delta, Relaxed);
                    }
                    asked.fsr = Some((context, delta));
                }
                Err(why) => {
                    tracing::warn!("FSR: not made: {why}; {}", if there() { "DLSS does it" } else { "the engine's picture is only stretched, and it is tried again after a while" });
                    // (The same description, still there for this call.)
                    asked.wanting = (!there()).then(|| Wanting::new(fsr::Described::of(desc), Instant::now()));
                    *held(&FSR_MAKES_NONE) = Some((why, there()));
                }
            }
        }
        tracing::info!("upscaler: the engine begins with it: at most {:?}, to {:?}, marks {:#x}", asked.most, [field::<u32>(desc, 0x1C), field::<u32>(desc, 0x20)], asked.flags);
        let name = NEXT.fetch_add(1, Relaxed);
        held(&CONTEXTS).get_or_insert_default().insert(name, asked);
        context.write(name);
    }
    DONE
}

extern "system" fn destroy(context: *mut usize, _memory: usize) -> u32 {
    if context.is_null() {
        return WRONG;
    }
    // SAFETY: the engine's place for what `create` gave it.
    let name = unsafe { context.replace(0) };
    match held(&CONTEXTS).get_or_insert_default().remove(&name) {
        Some(asked) => {
            leave(asked.feature);
            leave(asked.spare);
            leave(asked.rays);
            held(&LEFT_FSR).extend(asked.fsr.map(|(context, bytes)| (Instant::now(), context, bytes)));
        }
        None => return WRONG,
    }
    DONE
}

/// The Halton sequence, by which the picture is moved by parts of a pixel.
fn halton(mut index: i32, base: i32) -> f32 {
    let (mut part, mut sum) = (1.0f32, 0.0f32);
    while index > 0 {
        part /= base as f32;
        sum += part * (index % base) as f32;
        index /= base;
    }
    sum
}

const PHASES_MIN_SR: i32 = 16;
const PHASES_WITH_RAYS: i32 = 32;
/// Wall-clock gap after which temporal history is reset (`XIAOHU_NATIVE_DLSS_CLEAN_INPUTS`).
const MAX_HISTORY_GAP: Duration = Duration::from_secs(1);
const CLEAN_INPUTS_SWITCH: &str = "XIAOHU_NATIVE_DLSS_CLEAN_INPUTS";
/// Whether [`CLEAN_INPUTS_SWITCH`] is on when unset (on since 2 January 2027: no frame lost in a run through the city).
const CLEAN_INPUTS_BY_ITSELF: bool = true;

/// Opt-in `XIAOHU_NATIVE_DLSS_MIN_PHASES=1` (default off): floors DLSS SR jitter phases to 16
/// per NVIDIA's DLSS Programming Guide section 2.2 (raising DLAA from 8 and Ultra Quality from 14).
fn min_phases() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_native_core::switch::on("XIAOHU_NATIVE_DLSS_MIN_PHASES");
        if on {
            tracing::info!("DLSS: minimum 16 jitter phases for Super Resolution (XIAOHU_NATIVE_DLSS_MIN_PHASES=1)");
        }
        on
    })
}

/// Resolves [`CLEAN_INPUTS_SWITCH`] from raw environment value `value` and default `by_itself`.
fn clean_inputs_in(value: Option<&OsStr>, by_itself: bool) -> bool {
    match value {
        None => by_itself,
        Some(_) => xiaohu_native_core::switch::default_on_in(CLEAN_INPUTS_SWITCH, value),
    }
}

/// `XIAOHU_NATIVE_DLSS_CLEAN_INPUTS` (by itself as [`CLEAN_INPUTS_BY_ITSELF`] says; `=1` turns it on, `=0` off):
/// nulls `ExposureTexture` when `DLSS_AUTO_EXPOSURE` is set, sanitizes non-finite/non-positive scalars
/// for DLSS and FSR, and resets temporal history after a >1 s pause or failed dispatch.
fn clean_inputs() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = clean_inputs_in(std::env::var_os(CLEAN_INPUTS_SWITCH).as_deref(), CLEAN_INPUTS_BY_ITSELF);
        if on {
            tracing::info!("DLSS/FSR: sanitized inputs, auto-exposure exclusion and pause-gap reset active ({CLEAN_INPUTS_SWITCH}=0: off)");
        }
        on
    })
}

/// Diagnostic switch `XIAOHU_NATIVE_DLSS_JITTER=negate` (default off): negates DLSS jitter offsets
/// for empirical sign verification.
fn negate_jitter() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_native_core::switch::word("XIAOHU_NATIVE_DLSS_JITTER", &["negate"]).is_some();
        if on {
            tracing::info!("DLSS: jitter offsets negated (XIAOHU_NATIVE_DLSS_JITTER=negate)");
        }
        on
    })
}

fn sanitize_jitter(jitter: [f32; 2]) -> [f32; 2] {
    jitter.map(|v| if v.is_finite() { v } else { 0.0 })
}

fn sanitize_mv_scale(scale: [f32; 2]) -> [f32; 2] {
    scale.map(|v| if v.is_finite() && v != 0.0 { v } else { 1.0 })
}

fn sanitize_pre_exposure(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 { v } else { 1.0 }
}

fn sanitize_frame_ms(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 { v } else { 16.667 }
}

/// Passes null `ExposureTexture` when `clean` is on and the feature uses `DLSS_AUTO_EXPOSURE`
/// (Super Resolution only; Ray Reconstruction does not set the auto-exposure feature flag).
fn effective_exposure(auto_exposure: bool, rays: bool, raw: *mut c_void, clean: bool) -> *mut c_void {
    if clean && auto_exposure && !rays { std::ptr::null_mut() } else { raw }
}

fn history_gap_reset(last: Option<Instant>, now: Instant) -> bool {
    last.is_some_and(|prev| now.saturating_duration_since(prev) > MAX_HISTORY_GAP)
}

/// How many such places there are for a width drawn and a width shown.
fn phases_for(render: u32, output: u32, rays: bool, min_sr: bool) -> i32 {
    let by_size = (8 * u128::from(output).pow(2)).div_ceil(u128::from(render.max(1)).pow(2)).min(i32::MAX as u128) as i32;
    if rays {
        by_size.max(PHASES_WITH_RAYS)
    } else if min_sr {
        by_size.max(PHASES_MIN_SR)
    } else {
        by_size
    }
}

/// How many such places there are for a width drawn and a width shown.
#[cfg(test)]
fn phases(render: u32, output: u32, rays: bool) -> i32 {
    phases_for(render, output, rays, false)
}

extern "system" fn query(context: *mut usize, desc: *mut u8) -> u32 {
    if desc.is_null() {
        return WRONG;
    }
    let desc = desc.cast_const();
    if !context.is_null() {
        // SAFETY: the engine's place for what `create` gave it.
        let name = unsafe { context.read() };
        let mut all = held(&CONTEXTS);
        // SAFETY: a description of the engine's.
        let said = all.as_mut().and_then(|all| unsafe { all.get_mut(&name)?.fsr.as_mut()?.0.query(desc) });
        if let Some(DONE) = said {
            return DONE;
        }
    }
    // SAFETY: a description of the engine's, by its kind, with places for the answers.
    unsafe {
        match field::<u64>(desc, 0) {
            0x1_0004 => {
                let out = field::<*mut i32>(desc, 0x18);
                if out.is_null() {
                    return WRONG;
                }
                out.write(phases_for(field(desc, 0x10), field(desc, 0x14), rr::on(), min_phases()));
            }
            0x1_0005 => {
                let (index, count) = (field::<i32>(desc, 0x10), field::<i32>(desc, 0x14));
                let (x, y) = (field::<*mut f32>(desc, 0x18), field::<*mut f32>(desc, 0x20));
                if count <= 0 || x.is_null() || y.is_null() {
                    return WRONG;
                }
                let index = index.rem_euclid(count) + 1;
                x.write(halton(index, 2) - 0.5);
                y.write(halton(index, 3) - 0.5);
            }
            0x1_0008 => {
                let out = field::<*mut [u64; 2]>(desc, 0x10);
                if out.is_null() {
                    return WRONG;
                }
                out.write_unaligned([0; 2]);
            }
            _ => return UNKNOWN,
        }
    }
    DONE
}

/// What the library calls a part of the output's size.
fn quality(part: f32) -> i32 {
    match part {
        // (DLAA is for the whole size alone: 99 in 100 is none.)
        p if p >= 0.995 => 5,
        p if p >= 0.65 => 2,
        p if p >= 0.57 => 1,
        p if p >= 0.49 => 0,
        _ => 3,
    }
}

const PRESET_E: u32 = 5;
const PRESET_J: u32 = 10;
const PRESET_K: u32 = 11;
const PRESET_L: u32 = 12;
const PRESET_M: u32 = 13;
/// No model is chosen.
const OURS: u32 = u32::MAX;
static MODEL: AtomicU32 = AtomicU32::new(OURS);

/// The library chooses the model by itself.
const ITS_OWN: u32 = 0;

/// The player's plain words for the model, in the row `dlss_preset` and in `XIAOHU_NATIVE_DLSS_PRESET` (`faster`, `sharper`): one model lighter or heavier
/// than this card has by itself at the step that is drawn ([`stands_for`]). They are no numbers of the library's, whose letters end at 26.
pub(crate) const FASTER: u32 = 100;
pub(crate) const SHARPER: u32 = 101;

/// One model lighter: E below K and J, K below M and L; below E there is none. By NVIDIA's own table (DLSS Programming Guide 310.6.0, "DLSS Execution Times
/// & GPU RAM Usage", at Performance) K takes 2.0 to 2.9 times as long as E on every card, and M twice as long as K on an RTX 20 or 30, 1.2 to 1.3 times on
/// an RTX 40 or 50; they keep 95, 144 and 204 MB of the card for a picture of 2560x1440, and 198, 307 and 456 MB for one of 3840x2160. Here, on an RTX
/// 4070 at Quality to 2560x1440: E 0.55, K 1.21, M 2.30 ms.
fn lighter(model: u32) -> u32 {
    match model {
        PRESET_M | PRESET_L => PRESET_K,
        PRESET_K | PRESET_J => PRESET_E,
        other => other,
    }
}

/// One model heavier: K above E, M above K and J. Above M there is none: L is NVIDIA's for Ultra Performance alone and takes half as long again. At full
/// size (`step` 5) K stays, as it is there by itself on every card: the model works on every pixel of the output there.
fn heavier(model: u32, step: i32) -> u32 {
    match model {
        PRESET_E => PRESET_K,
        PRESET_K | PRESET_J if step != 5 => PRESET_M,
        other => other,
    }
}

/// The model this card has at `step` where nobody chose one.
fn by_itself(step: i32, tier: DlssTier, rule: DefaultRule) -> u32 {
    match wished_of(OURS, step, tier, rule) {
        OURS => hint(OURS, step),
        model => model,
    }
}

/// What a plain word ([`FASTER`], [`SHARPER`]) stands for on this card at `step`.
fn stands_for(word: u32, step: i32, tier: DlssTier, rule: DefaultRule) -> u32 {
    let own = by_itself(step, tier, rule);
    if word == FASTER { lighter(own) } else { heavier(own, step) }
}

/// Whether the player's word for the model is `faster`. (AMD's upscaler asks when it is made: `render/fsr.rs`.)
pub(super) fn faster_chosen() -> bool {
    MODEL.load(Relaxed) == FASTER
}

/// The model in the place of nobody's choice: the player's, or [`FASTER`] while the part `dlss_lighter` is on (`XIAOHU_NATIVE_DLSS_LIGHTER=1`, off by
/// itself; it can take turns in a run). What a player chose, by a letter or a plain word, stays whatever the part says.
fn chosen_or(chosen: u32, part_on: bool) -> u32 {
    if chosen == OURS && part_on { FASTER } else { chosen }
}

/// Said once for each model a plain word leads to.
fn says_plain(word: u32, step: i32, own: u32, model: u32) {
    static SAID: Mutex<Vec<(u32, i32, u32)>> = Mutex::new(Vec::new());
    let mut said = held(&SAID);
    if said.len() < 16 && !said.contains(&(word, step, model)) {
        said.push((word, step, model));
        let (name, than) = if word == FASTER { ("faster", "lighter") } else { ("sharper", "heavier") };
        if model == own {
            tracing::info!("DLSS: \"{name}\" changes nothing here: model {} is what this card has by itself, and there is none {than} (F1 > Picture > DLSS model)", letter(own));
        } else {
            tracing::info!("DLSS: \"{name}\": model {} in the place of {}, which this card has by itself (F1 > Picture > DLSS model, or XIAOHU_NATIVE_DLSS_PRESET)", letter(model), letter(own));
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DefaultRule {
    Legacy,
    SdkPreset,
    /// As [`DefaultRule::Legacy`], but K on an RTX 40 at Quality and Balanced: 1.1 ms cheaper than M, and on films as sharp where nothing moves. While driving
    /// it is about 7 % softer (`XIAOHU_NATIVE_DLSS_MODEL_BY_CARD=1`; now a part of what is so by itself).
    Measured,
    ByCard,
    /// By itself: an RTX 20 or 30 has the model the launcher gives it (E, or K on the faster ones), also where the game was started without the launcher, for M costs it
    /// 2.5 ms and more. An RTX 40 has K at Quality and Balanced, as by [`DefaultRule::Measured`]: whole starts of 150 s gave 52.7 frames a second for 49.6 (RTX 4070,
    /// 2560x1440, Quality, 30 Dec 2026). All others as by [`DefaultRule::Legacy`]: on an RTX 50 nobody has compared them.
    Older,
}

fn parse_card_switch(raw: Option<&OsStr>) -> Option<DefaultRule> {
    let raw = raw?;
    let text = raw.to_string_lossy();
    match text.trim().to_ascii_lowercase().as_str() {
        "" => None,
        "1" | "on" | "true" | "yes" => Some(DefaultRule::Measured),
        "all" => Some(DefaultRule::ByCard),
        "0" | "off" | "false" | "no" => Some(DefaultRule::Legacy),
        _ => {
            tracing::warn!("XIAOHU_NATIVE_DLSS_MODEL_BY_CARD: {raw:?} is not a switch word, read as off; use 1, all or 0");
            Some(DefaultRule::Legacy)
        }
    }
}

fn resolve_default_rule(card_raw: Option<&OsStr>, sdk_preset: bool) -> DefaultRule {
    match parse_card_switch(card_raw) {
        Some(rule) => rule,
        None if sdk_preset => DefaultRule::SdkPreset,
        None => DefaultRule::Older,
    }
}

fn default_rule() -> DefaultRule {
    static RULE: OnceLock<DefaultRule> = OnceLock::new();
    *RULE.get_or_init(|| {
        let raw = std::env::var_os("XIAOHU_NATIVE_DLSS_MODEL_BY_CARD");
        let sdk = xiaohu_native_core::switch::on("XIAOHU_NATIVE_DLSS_SDK_PRESET");
        resolve_default_rule(raw.as_deref(), sdk)
    })
}

/// Whether the model goes by the card and the step here, so that the launcher's own choice for older cards is not wanted: with
/// `XIAOHU_NATIVE_DLSS_MODEL_BY_CARD=all` or `XIAOHU_NATIVE_DLSS_SDK_PRESET=1`. By itself, and with `=1` ([`DefaultRule::Measured`]), that choice counts.
pub(crate) fn card_defaults_on() -> bool {
    matches!(default_rule(), DefaultRule::SdkPreset | DefaultRule::ByCard)
}

/// Default Super Resolution model when no model was chosen by hand (`MODEL == OURS`).
/// `part` is NGX `PerfQualityValue`: 5=DLAA, 2=Quality, 1=Balanced, 0=Performance, 3=UltraPerformance.
fn default_preset_for_quality(part: i32, tier: DlssTier, rule: DefaultRule) -> u32 {
    match rule {
        DefaultRule::Measured | DefaultRule::Older if tier == DlssTier::Ada && matches!(part, 1 | 2) => PRESET_K,
        DefaultRule::Older if matches!(tier, DlssTier::Turing | DlssTier::AmpereLight) => PRESET_E,
        DefaultRule::Older if tier == DlssTier::AmpereDesktop => PRESET_K,
        DefaultRule::Legacy | DefaultRule::Measured | DefaultRule::Older => if part == 5 { PRESET_K } else { PRESET_M },
        DefaultRule::SdkPreset => match part {
            0 => PRESET_M,
            3 => PRESET_L,
            _ => PRESET_K,
        },
        DefaultRule::ByCard => match tier {
            // Matches shipped launcher/Classic defaults; DLAA stays E until measured on Turing/AmpereLight.
            DlssTier::Turing | DlssTier::AmpereLight => PRESET_E,
            DlssTier::AmpereDesktop => PRESET_K,
            // Measured on RTX 4070 at Quality (1.21 vs 2.30 ms); UltraPerf stays M until L is measured.
            DlssTier::Ada => match part {
                0 | 3 => PRESET_M,
                _ => PRESET_K,
            },
            // Unmeasured on RTX 50 and unknown cards: stay as today (K at DLAA, M elsewhere).
            DlssTier::Blackwell | DlssTier::Other => if part == 5 { PRESET_K } else { PRESET_M },
        },
    }
}

/// The model this card has at a size of `part` of the finished picture while nobody chose one, by the library's number; with `dlss_lighter` on, which
/// counts where nobody chose, the lighter one it has then.
pub(crate) fn model_by_itself(part: f32) -> u32 {
    let (step, tier, rule) = (quality(part), dlss_tier(), default_rule());
    match chosen_or(OURS, crate::engine::parts::DLSS_LIGHTER.on()) {
        OURS => by_itself(step, tier, rule),
        word => stands_for(word, step, tier, rule),
    }
}

/// Whether the player chose the model by a plain word, `faster` or `sharper`, and not by its letter.
pub(crate) fn plain_word_chosen() -> bool {
    matches!(MODEL.load(Relaxed), FASTER | SHARPER)
}

/// The model a feature is made for, and asked for by from then on. By [`DefaultRule::Legacy`] that is [`OURS`], which stands for one model at each step
/// ([`hint`]): where the size wanders over a step, what is there goes on, as in 4.1.0.
fn wished_of(chosen: u32, step: i32, tier: DlssTier, rule: DefaultRule) -> u32 {
    match rule {
        _ if matches!(chosen, FASTER | SHARPER) => stands_for(chosen, step, tier, rule),
        _ if chosen != OURS => chosen,
        DefaultRule::Legacy => OURS,
        DefaultRule::Older if matches!(tier, DlssTier::Blackwell | DlssTier::Other) => OURS,
        rule => default_preset_for_quality(step, tier, rule),
    }
}

/// What the library is told of `model` for the step `part`.
fn hint(model: u32, part: i32) -> u32 {
    // (No card has another by that rule.)
    if model == OURS { default_preset_for_quality(part, DlssTier::Other, DefaultRule::Legacy) } else { model }
}

/// The library's number of the model a choice (none: nobody's) comes to on this card at a part of the output's size, for the menu.
pub(crate) fn model_for(chosen: Option<u32>, part: f64) -> u32 {
    let step = quality(part as f32);
    hint(wished_of(chosen.unwrap_or(OURS), step, dlss_tier(), default_rule()), step)
}

/// The model the player wants, by the library's number. Another one than before is a new try, also for a DLSS that was given up: what was refused with the
/// one before is not counted against it.
pub(crate) fn ask_model(model: Option<u32>) {
    let model = model.unwrap_or(OURS);
    if MODEL.swap(model, Relaxed) != model {
        begins_anew();
        upscaler::tries_dlss_again();
    }
}

fn marks(flags: u32, auto_exposure: bool, rays: bool) -> i32 {
    let marks = [
        (flags & HDR != 0, 1),
        (flags & VECTORS_AT_OUTPUT == 0, 2),
        (flags & VECTORS_JITTERED != 0, 4),
        (flags & DEPTH_INVERTED != 0, 8),
        (auto_exposure && !rays, 64),
    ];
    marks.iter().map(|&(on, bit)| if on { bit } else { 0 }).sum()
}

/// The library is asked again so long after it did not begin: what was in its way may have been the card's memory.
const AGAIN: Duration = Duration::from_secs(10);
/// So long it may make no picture, and so often be asked in vain, before it is given up for the upscaler that is next ([`upscaler::gives_up_dlss`]).
const ENOUGH: Duration = Duration::from_secs(25);
const TRIES: u32 = 3;

/// It makes none of the pictures there are now.
#[derive(Clone)]
struct Nothing {
    why: String,
    since: Instant,
    tries: u32,
}

impl Nothing {
    /// Once more, at `now`.
    fn again(before: Option<Nothing>, why: String, now: Instant) -> Nothing {
        let (since, tries) = before.map_or((now, 0), |b| (b.since, b.tries));
        Nothing { why, since, tries: tries.saturating_add(1) }
    }

    fn is_enough(&self, now: Instant) -> bool {
        self.tries >= TRIES && now.saturating_duration_since(self.since) >= ENOUGH
    }
}

/// None: it makes them, or nobody asked it yet.
static MAKES_NONE: Mutex<Option<Nothing>> = Mutex::new(None);
/// The model of ours (or the player's) this library or driver does not take, while it takes its own.
static NOT_TAKEN: Mutex<Option<u32>> = Mutex::new(None);
/// The Ray Reconstruction model request whose first candidate was refused here.
static RR_NOT_TAKEN: Mutex<Option<u32>> = Mutex::new(None);

/// Why it makes no picture, for the menu.
pub(super) fn makes_none() -> Option<String> {
    held(&MAKES_NONE).as_ref().map(|none| none.why.clone())
}

/// Nothing is known of what it refuses any more.
pub(super) fn begins_anew() {
    *held(&MAKES_NONE) = None;
    *held(&NOT_TAKEN) = None;
    *held(&RR_NOT_TAKEN) = None;
}

/// A new Ray Reconstruction preset was asked for: forget any earlier refusal.
pub(super) fn rr_begins_anew() {
    *held(&RR_NOT_TAKEN) = None;
}

/// Tries Ray Reconstruction `candidates` in order (e.g. `A -> D -> Auto` for `lighter`), remembering if the first was refused for `wished`.
fn with_rr_model<T>(wished: u32, candidates: &[u32], make: impl Fn(u32) -> Result<T, String>) -> Result<(T, u32), String> {
    let known = *held(&RR_NOT_TAKEN) == Some(wished);
    let skip_first = known && candidates.len() > 1;
    let mut first_err: Option<String> = None;
    let mut last_err = String::new();
    for (idx, &cand) in candidates.iter().enumerate() {
        if idx == 0 && skip_first {
            continue;
        }
        match make(cand) {
            Ok(made) => {
                if idx > 0 && !known && candidates[0] != ITS_OWN {
                    tracing::warn!(
                        "Ray Reconstruction: model {} is refused here ({}), using {}",
                        letter(candidates[0]),
                        first_err.as_deref().unwrap_or("refused"),
                        letter(cand)
                    );
                    *held(&RR_NOT_TAKEN) = Some(wished);
                }
                return Ok((made, cand));
            }
            Err(why) => {
                if first_err.is_none() {
                    first_err = Some(why.clone());
                }
                last_err = why;
            }
        }
    }
    Err(match first_err {
        Some(first) if first != last_err => format!("{first}; fallback: {last_err}"),
        Some(first) => first,
        None => "no Ray Reconstruction model candidates".into(),
    })
}

/// `make` with the model wished; where that is refused, with the library's own choice: an older file or driver does not know the newest models. An error
/// says why neither goes.
fn with_a_model<T>(wished: u32, make: impl Fn(u32) -> Result<T, String>) -> Result<T, String> {
    let known = *held(&NOT_TAKEN) == Some(wished);
    let first = if known { Err(String::new()) } else { make(wished) };
    first.or_else(|why| {
        if wished == ITS_OWN {
            return Err(why);
        }
        let made = make(ITS_OWN).map_err(|own| if known { own } else { format!("{why}; with a model of its own choice: {own}") })?;
        if !known {
            tracing::warn!("DLSS: model {} is refused here ({why}), so the library chooses its own", letter(wished));
            *held(&NOT_TAKEN) = Some(wished);
        }
        Ok(made)
    })
}

/// Whether pictures that are refused are put down to the model: `before` were refused in a row, and it is not the library's own already.
fn is_the_models_fault(wished: u32, not_taken: Option<u32>, before: u32) -> bool {
    wished != ITS_OWN && not_taken != Some(wished) && before + 1 >= TRIES
}

/// The library is ours, and `list` is open.
///
/// `model`: that of the one without rays; the other has its own ([`rr::model`]).
#[allow(clippy::too_many_arguments)]
fn feature(ngx: &Ngx, flags: u32, list: *mut c_void, render: [u32; 2], output: [u32; 2], part: i32, auto_exposure: bool, rays: bool, model: u32, defaulted: bool) -> Result<Feature, String> {
    super::crash::here()?;
    let mut params = std::ptr::null_mut();
    // SAFETY: a place for the answer.
    let said = unsafe { (ngx.allocate)(&mut params) };
    if !well(said) || params.is_null() {
        return Err(format!("no parameters ({said:#x})"));
    }
    let map = Map(params);
    for (name, value) in [(c"CreationNodeMask", 1), (c"VisibilityNodeMask", 1), (c"Width", render[0]), (c"Height", render[1]), (c"OutWidth", output[0]), (c"OutHeight", output[1])] {
        map.u32(name, value);
    }
    map.i32(c"PerfQualityValue", part);
    map.i32(c"DLSS.Feature.Create.Flags", marks(flags, auto_exposure, rays));
    map.i32(c"DLSS.Enable.Output.Subrects", 0);
    map.i32(c"FreeMemOnReleaseFeature", 1);
    if rays {
        // (One model for all of it, roughness beside the way surfaces face, depth as the engine has it.)
        map.i32(c"DLSS.Denoise.Mode", 1);
        map.u32(c"DLSS.Roughness.Mode", 1);
        map.u32(c"DLSS.Use.HW.Depth", 1);
        for name in [
            c"RayReconstruction.Hint.Render.Preset.DLAA",
            c"RayReconstruction.Hint.Render.Preset.Quality",
            c"RayReconstruction.Hint.Render.Preset.Balanced",
            c"RayReconstruction.Hint.Render.Preset.Performance",
            c"RayReconstruction.Hint.Render.Preset.UltraPerformance",
            c"RayReconstruction.Hint.Render.Preset.UltraQuality",
        ] {
            map.u32(name, model);
        }
    } else {
        for (name, step) in [
            (c"DLSS.Hint.Render.Preset.DLAA", 5),
            (c"DLSS.Hint.Render.Preset.Quality", 2),
            (c"DLSS.Hint.Render.Preset.Balanced", 1),
            (c"DLSS.Hint.Render.Preset.Performance", 0),
            (c"DLSS.Hint.Render.Preset.UltraPerformance", 3),
        ] {
            map.u32(name, hint(model, step));
        }
    }
    super::ngx_memory::give(map);
    let before = super::card::memory_used().map(|[used, _]| used);
    let mut handle = std::ptr::null_mut();
    // SAFETY: an open list of ours, the parameters just filled, a place for the answer.
    let said = unsafe { (ngx.create)(list, if rays { 13 } else { 1 }, params, &mut handle) };
    if !well(said) || handle.is_null() {
        // SAFETY: made just now.
        unsafe { (ngx.destroy)(params) };
        return Err(format!("{render:?} to {output:?} is refused ({said:#x})"));
    }
    let measured_bytes = before.zip(super::card::memory_used().map(|[used, _]| used)).map_or(0, |(b, a)| a.saturating_sub(b));
    if measured_bytes > 0 {
        FEATURE_BYTES.fetch_add(measured_bytes, Relaxed);
    }
    let named = if !rays && defaulted && model != ITS_OWN {
        format!("{} (default)", letter(hint(model, part)))
    } else {
        letter(model)
    };
    tracing::info!(
        "{}: made for {render:?} to {output:?}, model {named}, number {} (~{} MiB)",
        if rays { "Ray Reconstruction" } else { "DLSS" },
        MADE.fetch_add(1, Relaxed) + 1,
        measured_bytes >> 20
    );
    Ok(Feature { handle: handle as usize, params: params as usize, render, output, auto_exposure, model, part, measured_bytes })
}

/// A model for people.
fn letter(model: u32) -> String {
    match model {
        OURS => "not chosen".into(),
        1..=26 => char::from(b'A' + model as u8 - 1).into(),
        _ => "the library's choice".into(),
    }
}

/// Whether the library is left alone with pictures like these (`of`) for now.
fn rests(refused: Option<(([u32; 2], [u32; 2], u32), Instant)>, of: ([u32; 2], [u32; 2], u32), now: Instant) -> bool {
    refused.is_some_and(|(what, since)| what == of && now.saturating_duration_since(since) < AGAIN)
}

/// The first `render` pixels of the engine's picture are made as large as `output` by themselves, into `into`, which programs write and which is like `out`.
#[allow(clippy::too_many_arguments)]
fn stretched_into(device: &ID3D12Device, list: &ID3D12GraphicsCommandList7, color: &Tex, render: [u32; 2], into: &ID3D12Resource, out: &Tex, output: [u32; 2], jitter: [f32; 2]) -> Result<(), String> {
    let format = |f: u32| plain(windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(f as i32));
    let from = (&color.resource, format(color.view_format(0, false, 0).unwrap_or(color.format)));
    stretch::record(device, list, from, render, (into, format(out.format)), output, jitter)
}

fn once(why: &str) {
    static SAID: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let mut said = held(&SAID);
    if said.len() < 40 && !said.iter().any(|s| s == why) {
        tracing::warn!("upscaler: a picture without it: {why}");
        said.push(why.to_owned());
    }
}

extern "system" fn dispatch(context: *mut usize, desc: *const u8) -> u32 {
    if context.is_null() || desc.is_null() {
        return WRONG;
    }
    // SAFETY: a description of the engine's.
    if unsafe { field::<u64>(desc, 0) } != 0x1_0001 {
        return UNKNOWN;
    }
    // SAFETY: as above.
    let (name, token) = unsafe { (context.read(), field::<usize>(desc, 0x10)) };
    let mut done = Err("no list of the engine's was found for it".to_owned());
    super::hooks::recording(token, |r| {
        // SAFETY: this thread records into the context; the description is there for the call.
        done = unsafe { evaluate(r, name, desc) };
    });
    match done {
        Ok(()) => DONE,
        Err(why) => {
            once(&why);
            FAILED
        }
    }
}

/// `XIAOHU_NATIVE_RR_RAW_NO_SPARK_MASK=1` (off by default): with raw reflections on, drop the
/// synthetic bright-pixel bias mask when the engine supplied no reactive mask of its own, so
/// single reflection rays hitting night lamps are denoised instead of sparkling.
fn rr_raw_no_spark_mask() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_native_core::switch::on("XIAOHU_NATIVE_RR_RAW_NO_SPARK_MASK"))
}

/// Whether `DLSS.Input.Bias.Current.Color.Mask` should receive the light-clean pass's mask output.
fn rr_bias_mask_wanted(has_engine_mask: bool, suppress_spark_mask: bool) -> bool {
    has_engine_mask || !suppress_spark_mask
}

/// # Safety
/// The recorder's context is this thread's, and `desc` is the engine's description of a picture.
unsafe fn evaluate(r: &mut Recorder, name: usize, desc: *const u8) -> Result<(), String> {
    super::crash::here()?;
    let renderer = r.renderer();
    // SAFETY: fields of the description, by its header.
    let at = |offset: usize| unsafe { field::<usize>(desc, offset) };
    // SAFETY: as above.
    let pair = |offset: usize| unsafe { field::<[u32; 2]>(desc, offset) };
    // SAFETY: as above.
    let number = |offset: usize| unsafe { field::<f32>(desc, offset) };
    let texture = |offset: usize, what: &str| renderer.texture(at(offset), offset == 0x138).ok_or_else(|| format!("there is no {what} (object {:#x})", at(offset)));
    let (color, depth, vectors, out) = (texture(0x18, "picture")?, texture(0x48, "depth")?, texture(0x78, "movement")?, texture(0x138, "place for it")?);
    let exposure = renderer.textures.get(at(0xA8));
    let (render, output) = (pair(0x178), pair(0x180));
    // SAFETY: as above.
    let reset = unsafe { field::<u8>(desc, 0x198) } != 0;
    let mut all = held(&CONTEXTS);
    let asked = all.as_mut().and_then(|all| all.get_mut(&name)).ok_or("the engine did not begin with it")?;
    if asked.fsr.is_none()
        && let Some(wanting) = asked.wanting.as_mut().filter(|wanting| wanting.is_due(Instant::now()))
    {
        let before = super::card::memory_used().map(|[used, _]| used);
        match wanting.of.again(&renderer.device) {
            Ok(context) => {
                let delta = before.zip(super::card::memory_used().map(|[used, _]| used)).map_or(0, |(b, a)| a.saturating_sub(b));
                if delta > 0 {
                    FEATURE_BYTES.fetch_add(delta, Relaxed);
                }
                tracing::info!("FSR: made after all, it makes the pictures from here on");
                (asked.fsr, asked.wanting) = (Some((context, delta)), None);
                *held(&FSR_MAKES_NONE) = None;
            }
            Err(why) => {
                once(&why);
                wanting.refused(Instant::now());
            }
        }
    }
    // (Nought where the engine has no such mask. Ray Reconstruction takes the first, for raw reflections.)
    let masks = if asked.fsr.is_some() || (rr::on() && rr::raw()) { [0xD8, 0x108].map(|offset| renderer.textures.get(at(offset))) } else { [None, None] };
    let clean_in = clean_inputs();
    let now = clean_in.then(Instant::now);
    let gap_reset = now.is_some_and(|t| history_gap_reset(asked.last_dispatch, t));
    let auto_exposure = asked.flags & AUTO_EXPOSURE != 0 || exposure.is_none();
    // (By the largest picture the engine asks for, which it is made for: where the size wanders it is not made anew with each step that crosses, and a small first
    // picture does not make another step of it.)
    // (A larger one than it said counts from then on, too: with sizes that come and go over a step the model would change with each.)
    asked.most = [asked.most[0].max(render[0]), asked.most[1].max(render[1])];
    let part = quality(asked.most[0] as f32 / output[0].max(1) as f32);
    let lighter_part = &crate::engine::parts::DLSS_LIGHTER;
    let raw_model = chosen_or(MODEL.load(Relaxed), lighter_part.on());
    let defaulted = raw_model == OURS;
    let rule = default_rule();
    let wished = wished_of(raw_model, part, dlss_tier(), rule);
    if matches!(raw_model, FASTER | SHARPER) {
        says_plain(raw_model, part, by_itself(part, dlss_tier(), rule), wished);
    }
    let fits = |f: &Feature, model: u32| f.model == model && f.output == output && render[0] <= f.render[0] && render[1] <= f.render[1] && (f.auto_exposure || !auto_exposure);
    let right = |f: &Option<Feature>| f.as_ref().is_some_and(|f| fits(f, wished) && (f.part == part || !defaulted || matches!(rule, DefaultRule::Legacy | DefaultRule::Measured | DefaultRule::Older)));
    if !right(&asked.feature) {
        // (In turns the two models change places, so each is made once and not with every turn. Whichever is let go goes as every one does: [`leave`]
        // puts it aside until the card is through with the lists that read it.)
        if lighter_part.turns() {
            std::mem::swap(&mut asked.feature, &mut asked.spare);
        }
        if !right(&asked.feature) {
            leave(asked.feature.take());
        }
        asked.last = asked.last.filter(|rays| *rays);
    }
    if !lighter_part.turns() {
        leave(asked.spare.take());
    }
    let rr_lighter_part = &crate::engine::parts::RR_LIGHTER;
    let rr_wished = rr::model();
    if !rr::on() || !asked.rays.as_ref().is_some_and(|f| fits(f, rr_wished)) {
        if rr::on() && rr_lighter_part.turns() {
            std::mem::swap(&mut asked.rays, &mut asked.rays_spare);
        }
        if !rr::on() || !asked.rays.as_ref().is_some_and(|f| fits(f, rr_wished)) {
            leave(asked.rays.take());
        }
        asked.last = asked.last.filter(|rays| !*rays);
    }
    if !rr_lighter_part.turns() {
        leave(asked.rays_spare.take());
    }
    let jitter = [number(0x168), number(0x16C)];
    let (hdr, vectors_at_output) = (asked.flags & HDR != 0, asked.flags & VECTORS_AT_OUTPUT != 0);
    let found = if rr::on() && asked.fsr.is_none() {
        rr::find(&renderer, &rr::Wanted { render, jitter, depth: &depth, vectors: &vectors, hdr, vectors_at_output })
    } else {
        None
    };
    let reactive = if asked.fsr.is_some() && masks[0].is_none() { super::reactive_mask::take(render, renderer.space.frames(), out.id) } else { None };
    let used: Vec<_> = [&color, &depth, &vectors, &out].into_iter().chain(&exposure).chain(masks.iter().flatten()).chain(&reactive).chain(found.iter().flat_map(|f| f.textures())).cloned().collect();
    let mut done = Err("no list to be had".to_owned());
    let mut neural = None;
    let mut inputs = None;
    let said = super::generate::Said {
        render,
        vectors_size: if asked.flags & VECTORS_AT_OUTPUT != 0 { output } else { render },
        vectors_scale: [number(0x170), number(0x174)],
        jitter: [number(0x168), number(0x16C)],
        reset,
        planes: [number(0x19C), number(0x1A0)],
        fov: number(0x1A4),
        inverted: asked.flags & DEPTH_INVERTED != 0,
        vectors_jittered: asked.flags & VECTORS_JITTERED != 0,
    };
    let record = |list: &ID3D12GraphicsCommandList7| {
        turn(list, &out.resource, Is::Home, Is::Written);
        if let Some((context, _)) = &mut asked.fsr {
            let textures = [Some(&color), Some(&depth), Some(&vectors), exposure.as_ref(), masks[0].as_ref().or(reactive.as_ref()), masks[1].as_ref()];
            let mut read: Vec<_> = textures.into_iter().flatten().collect();
            read.sort_by_key(|t| t.id);
            read.dedup_by_key(|t| t.id);
            read.iter().for_each(|t| turn(list, &t.resource, Is::Home, Is::Read));
            let [a, b, c, d, e, f] = textures.map(|t| t.map(|t| &t.resource));
            let force_reset = asked.missed > 0 || clean_in && (gap_reset || asked.last != Some(false));
            clock::part("FSR or XeSS");
            // SAFETY: the engine's description; an open list of ours, which keeps the textures.
            done = unsafe { context.record_clean(list, desc, [a, b, c, d, e, f, Some(&out.resource)], sharpen::of_fsr(), clean_in, force_reset) };
            if reactive.is_some()
                && let Err(why) = &done
            {
                super::reactive_mask::give_up(why);
                // SAFETY: as above; once more, without the mask.
                done = unsafe { context.record_clean(list, desc, [a, b, c, d, None, f, Some(&out.resource)], sharpen::of_fsr(), clean_in, force_reset) };
            }
            if clean_in {
                if done.is_ok() {
                    asked.last = Some(false);
                    asked.last_dispatch = now;
                } else {
                    asked.last = None;
                }
            }
            read.iter().for_each(|t| turn(list, &t.resource, Is::Read, Is::Home));
            match std::mem::replace(&mut done, Ok(())) {
                Ok(()) if asked.missed == 0 => {}
                Ok(()) => {
                    asked.missed = 0;
                    *held(&FSR_MAKES_NONE) = None;
                }
                Err(why) => done = without_fsr(why, &mut asked.missed, || stretched_into(&renderer.device, list, &color, render, &out.resource, &out, output, jitter)),
            }
            turn(list, &out.resource, Is::Written, Is::Home);
            if done.is_ok() {
                inputs = super::generate::copied(list, &depth, &vectors, said);
            }
            neural = super::neural::copied(list, &depth, &vectors, said, inputs.as_ref().map(|i| &i.copies));
            return;
        }
        let Some(ngx) = NGX.get() else {
            let why = fsr_makes_none().map_or_else(|| "neither FSR nor DLSS is there".into(), |none| none.0);
            done = without_fsr(why, &mut asked.missed, || stretched_into(&renderer.device, list, &color, render, &out.resource, &out, output, jitter));
            turn(list, &out.resource, Is::Written, Is::Home);
            if done.is_ok() {
                inputs = super::generate::copied(list, &depth, &vectors, said);
            }
            return;
        };
        let _one = held(&ONE);
        sweep(ngx);
        // (To be sharpened, the picture goes into a texture of ours first.)
        let between = sharpen::between(&renderer.device, &out, output);
        if let Some(between) = &between {
            turn(list, between, Is::Home, Is::Written);
        }
        let most = [asked.most[0].max(render[0]), asked.most[1].max(render[1])];
        // What both of its kinds are told; the answer of the library.
        let make = |f: &Feature, fresh: bool, picture: &ID3D12Resource, rays: bool| {
            let map = Map(f.params as *mut Params);
            map.resource(c"Color", picture.as_raw());
            map.resource(c"Output", between.as_ref().unwrap_or(&out.resource).as_raw());
            map.resource(c"Depth", depth.resource.as_raw());
            map.resource(c"MotionVectors", vectors.resource.as_raw());
            let raw_exposure = exposure.as_ref().map_or(std::ptr::null_mut(), |t| t.resource.as_raw());
            map.resource(c"ExposureTexture", effective_exposure(f.auto_exposure, rays, raw_exposure, clean_in));
            let or_one = |v: f32| if v == 0.0 { 1.0 } else { v };
            let mut eval_jitter = if clean_in { sanitize_jitter(jitter) } else { jitter };
            if negate_jitter() {
                eval_jitter = [-eval_jitter[0], -eval_jitter[1]];
            }
            let (mv_scale, pre_exposure, frame_ms) = if clean_in {
                (
                    sanitize_mv_scale([number(0x170), number(0x174)]),
                    sanitize_pre_exposure(number(0x194)),
                    sanitize_frame_ms(number(0x190)),
                )
            } else {
                ([or_one(number(0x170)), or_one(number(0x174))], or_one(number(0x194)), number(0x190))
            };
            for (name, value) in [
                (c"Jitter.Offset.X", eval_jitter[0]),
                (c"Jitter.Offset.Y", eval_jitter[1]),
                (c"MV.Scale.X", mv_scale[0]),
                (c"MV.Scale.Y", mv_scale[1]),
                (c"Sharpness", 0.0),
                (c"DLSS.Pre.Exposure", pre_exposure),
                (c"DLSS.Exposure.Scale", 1.0),
                (c"FrameTimeDeltaInMsec", frame_ms),
            ] {
                map.f32(name, value);
            }
            map.i32(c"Reset", i32::from(reset || fresh || gap_reset));
            map.u32(c"DLSS.Render.Subrect.Dimensions.Width", render[0]);
            map.u32(c"DLSS.Render.Subrect.Dimensions.Height", render[1]);
            clock::part(if found.is_some() { "Ray Reconstruction" } else { "DLSS" });
            // (Much was recorded since the first look.)
            super::crash::here()?;
            // SAFETY: an open list of ours; the feature and the textures stay for as long as the card needs them.
            let said = unsafe { (ngx.evaluate)(list.as_raw(), f.handle as *const c_void, map.0, std::ptr::null()) };
            if well(said) { Ok(()) } else { Err(format!("the library refuses a picture ({said:#x})")) }
        };
        done = (|| {
            if let Some(found) = &found {
                let made = (|| {
                    let scale = [0x170, 0x174].map(|at| if number(at) == 0.0 { 1.0 } else { number(at) });
                    let before = asked.before.take().filter(|_| !(reset || gap_reset) && asked.last == Some(true));
                    let clean_in = (hdr && rr::raw()).then(|| (&*color, masks[0].as_deref()));
                    let (guides, motion, clean) = rr::guides_and_light(&renderer.device, list, found, render, &rr::Before { view: before.as_ref(), scale }, clean_in)?;
                    if asked.rays.is_none() {
                        let rr_part = quality(most[0] as f32 / output[0].max(1) as f32);
                        let candidates = rr::model_candidates();
                        let (f, chosen) = with_rr_model(rr_wished, &candidates, |model| {
                            feature(ngx, asked.flags, list.as_raw(), most, output, rr_part, auto_exposure, true, model, false)
                        })?;
                        if rr_wished == rr::LIGHTER {
                            rr::says_lighter(chosen);
                        }
                        asked.rays = Some(Feature { model: rr_wished, ..f });
                    }
                    let f = asked.rays.as_ref().ok_or("it is not made")?;
                    let map = Map(f.params as *mut Params);
                    let names = [c"DLSS.Input.DiffuseAlbedo", c"DLSS.Input.SpecularAlbedo", c"GBuffer.Normals", c"DLSSD.SpecularHitDistance"];
                    names.iter().zip(&guides).for_each(|(name, guide)| map.resource(name, guide.as_raw()));
                    map.resource(c"GBuffer.Roughness", std::ptr::null_mut());
                    // (It takes how far the rays went, or how what they show moves.)
                    map.resource(c"GBuffer.SpecularMvec", motion.as_ref().map_or(std::ptr::null_mut(), |m| m.as_raw()));
                    if motion.is_some() {
                        map.resource(c"DLSSD.SpecularHitDistance", std::ptr::null_mut());
                    }
                    // (Nothing unless asked for: with it the library smooths the detail of skin away, see `rr/skin.rs`. Nothing in a picture without
                    // people either: the one before must not stay.)
                    let skin = rr::skin(&color, render, renderer.space.frames());
                    map.resource(c"DLSSD.ScreenSpaceSubsurfaceScatteringGuide", skin.as_ref().map_or(std::ptr::null_mut(), |s| s.as_raw()));
                    let (of_world, projection) = (found.view.of_world(), found.view.projection);
                    map.pointer(c"WorldToViewMatrix", of_world.as_ptr().cast());
                    map.pointer(c"ViewToClipMatrix", projection.as_ptr().cast());
                    let bind_mask = rr_bias_mask_wanted(masks[0].is_some(), rr_raw_no_spark_mask());
                    map.resource(c"DLSS.Input.Bias.Current.Color.Mask", clean.as_ref().filter(|_| bind_mask).map_or(std::ptr::null_mut(), |c| c[1].as_raw()));
                    make(f, asked.last != Some(true), clean.as_ref().map_or(&color.resource, |c| &c[0]), true)
                })();
                match made {
                    Ok(()) => {
                        rr::made();
                        asked.last = Some(true);
                        if clean_in {
                            asked.last_dispatch = now;
                        }
                        asked.missed = 0;
                        asked.before = found.exact.then_some(found.view);
                        let (since, pictures) = asked.steady.get_or_insert_with(|| (Instant::now(), 0));
                        *pictures = pictures.saturating_add(1);
                        if settled(*pictures, since.elapsed()) {
                            leave(asked.feature.take());
                        }
                        return Ok(());
                    }
                    Err(why) => rr::refused(&why),
                }
            }
            asked.steady = None;
            let missed = asked.missed;
            asked.missed = missed.saturating_add(1);
            let stretched = || stretched_into(&renderer.device, list, &color, render, between.as_ref().unwrap_or(&out.resource), &out, output, jitter);
            // (No DLSS is made for one picture or two: its memory is more than a full card has.)
            if rr::on() && asked.feature.is_none() && stretch::wanted(missed) {
                match stretched() {
                    Ok(()) => {
                        asked.last = None;
                        return Ok(());
                    }
                    Err(why) => once(&why),
                }
            }
            let of = (render, output, wished);
            let mut why = None;
            if asked.feature.is_none() && !rests(asked.refused, of, Instant::now()) {
                match with_a_model(of.2, |model| feature(ngx, asked.flags, list.as_raw(), most, output, part, auto_exposure, false, model, defaulted)) {
                    // (It stands for the model that was wished, or it would be made anew for each picture.)
                    Ok(f) => (asked.feature, asked.refused) = (Some(Feature { model: of.2, ..f }), None),
                    Err(refusal) => {
                        asked.refused = Some((of, Instant::now()));
                        why = Some(refusal);
                    }
                }
            }
            if let Some(f) = &asked.feature {
                match make(f, asked.last != Some(false), &color.resource, false) {
                    Ok(()) => {
                        asked.last = Some(false);
                        if clean_in {
                            asked.last_dispatch = now;
                        }
                        if held(&MAKES_NONE).take().is_some() {
                            upscaler::tries_dlss_again();
                        }
                        return Ok(());
                    }
                    Err(refusal) => {
                        why = Some(refusal);
                        // (An older file may take a model it does not know, and then refuse each picture.)
                        let before = held(&MAKES_NONE).as_ref().map_or(0, |none| none.tries);
                        if is_the_models_fault(of.2, *held(&NOT_TAKEN), before) {
                            tracing::warn!("DLSS: model {} makes no picture here, so the library chooses its own", letter(of.2));
                            *held(&NOT_TAKEN) = Some(of.2);
                            leave(asked.feature.take());
                        }
                    }
                }
            }
            // (Without one the screen keeps the picture before, or shows none at all. A plain one is better than that.)
            asked.last = None;
            if let Some(why) = why {
                once(&why);
                // (Without the time the PC slept.)
                let now = xiaohu_native_core::Awake::instant();
                let mut none = held(&MAKES_NONE);
                let more = Nothing::again(none.take(), why, now);
                // (The engine changes to another one at its next reset. Until then, and where it cannot, each picture is stretched.)
                if more.is_enough(now) {
                    upscaler::gives_up_dlss(&more.why);
                }
                *none = Some(more);
            }
            stretched()
        })();
        clock::part("sharpening");
        match &between {
            Some(between) if done.is_ok() => sharpen::record(&renderer.device, list, between, &out, output, hdr),
            Some(between) => turn(list, between, Is::Written, Is::Home),
            None => {}
        }
        turn(list, &out.resource, Is::Written, Is::Home);
        clock::part("copies for pictures in between");
        if done.is_ok() {
            inputs = super::generate::copied(list, &depth, &vectors, said);
        }
        neural = super::neural::copied(list, &depth, &vectors, said, inputs.as_ref().map(|i| &i.copies));
    };
    // External upscaler DLLs (NGX DLSS/RR, AMD FSR, Intel XeSS) record legacy barriers and `CreateFeature`,
    // and FG tracks `r.last()` as a dedicated submission boundary: always isolate them in their own list.
    // SAFETY: the caller's.
    unsafe { r.aside_alone(&used, record) };
    if let Some(inputs) = inputs {
        super::generate::recorded(r.last(), inputs);
    }
    if let Some(inputs) = neural {
        super::neural::recorded(r.last(), inputs);
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_file_is_named_and_a_card_without_it_is_not_blamed_on_a_file() {
        let not_found = Some(0xBAD0_0004_u32);
        assert_eq!(missing(not_found, false).as_deref(), Some("nvngx_dlss.dll is missing: `Get-NVIDIA-DLSS.cmd` fetches it"));
        // The file is there, and the library does not take it; the card has none; the library did not say.
        for (why, file) in [(not_found, true), (Some(0xBAD0_0001_u32), false), (None, false)] {
            assert_eq!(missing(why, file), None, "{why:x?} {file}");
        }
    }

    /// What the library says with the models of one folder, `XIAOHU_NATIVE_TEST_MODELS`. (It begins once in a program, so this is one for by hand.)
    #[test]
    #[ignore = "asks NVIDIA's library about a folder"]
    fn what_the_library_has_with_a_folder() {
        let folder = std::path::PathBuf::from(std::env::var_os("XIAOHU_NATIVE_TEST_MODELS").expect("XIAOHU_NATIVE_TEST_MODELS names a folder"));
        let gpu = super::super::testgpu::Gpu::get().expect("a card");
        println!("{folder:?}: {:?}", prepare(&gpu.device, &[folder.clone()]));
        println!("{:?}", rr::there());
    }

    #[test]
    fn a_driver_that_is_too_old_is_told_from_a_card_without_it() {
        assert!(is_old(Some(1), None) && is_old(Some(0), Some(0xBAD0_000C)) && is_old(None, Some(0xBAD0_000C)));
        assert!(!is_old(Some(0), Some(0xBAD0_0001)) && !is_old(None, None));
    }

    /// A model the library does not know is tried once, then its own at once; and where that goes neither, both are told.
    #[test]
    fn a_model_that_is_refused_gives_way_to_the_librarys_own() {
        let _alone = held(&ONE);
        begins_anew();
        let tried = std::cell::RefCell::new(Vec::new());
        let old = |model: u32| {
            tried.borrow_mut().push(model);
            if model == ITS_OWN { Ok(model) } else { Err("no such model".to_owned()) }
        };
        assert_eq!((with_a_model(OURS, old), with_a_model(OURS, old)), (Ok(ITS_OWN), Ok(ITS_OWN)));
        assert_eq!(tried.take(), [OURS, ITS_OWN, ITS_OWN], "refused once, it is not asked for again");
        // Another choice is a new question.
        assert_eq!(with_a_model(PRESET_K, old), Ok(ITS_OWN));
        assert_eq!(tried.take(), [PRESET_K, ITS_OWN]);
        begins_anew();
        let none = |model: u32| -> Result<(), String> { Err(format!("no memory for {model}")) };
        let why = with_a_model(PRESET_K, none).unwrap_err();
        assert!(why.contains("no memory for 11") && why.contains("no memory for 0"), "{why}");
        // Nothing went, so nothing is known of the model: when there is memory again it is asked for as before.
        assert_eq!(with_a_model(PRESET_K, |model| Ok::<_, String>(model)), Ok(PRESET_K));
        assert_eq!(with_a_model(ITS_OWN, none).unwrap_err(), "no memory for 0");
        begins_anew();
    }

    /// The menu says that another model may work: that one has its three tries and its time, too.
    #[test]
    fn another_model_is_not_judged_by_what_was_refused_before() {
        let _alone = held(&ONE);
        let refused = || {
            let none = held(&MAKES_NONE);
            none.as_ref().map(|none| none.tries)
        };
        ask_model(Some(PRESET_M));
        *held(&MAKES_NONE) = Some(Nothing { why: "no".into(), since: Instant::now(), tries: TRIES - 1 });
        *held(&NOT_TAKEN) = Some(PRESET_M);
        ask_model(Some(PRESET_M));
        assert_eq!((refused(), *held(&NOT_TAKEN)), (Some(TRIES - 1), Some(PRESET_M)), "the same one is no new try");
        ask_model(Some(PRESET_K));
        assert_eq!((refused(), *held(&NOT_TAKEN)), (None, None));
        assert!(!is_the_models_fault(PRESET_K, None, refused().unwrap_or(0)));
        ask_model(None);
    }

    #[test]
    fn rr_model_fallback_tries_candidates_in_order_and_remembers_refusal() {
        let _alone = held(&ONE);
        begins_anew();
        let tried = std::cell::RefCell::new(Vec::new());
        let no_cnn = |model: u32| {
            tried.borrow_mut().push(model);
            if model == 1 { Err("Preset A removed".to_owned()) } else { Ok(model) }
        };
        assert_eq!(with_rr_model(rr::LIGHTER, &[1, 4, 0], no_cnn), Ok((4, 4)));
        assert_eq!(tried.take(), [1, 4]);
        // Second call skips refused candidate 1 directly to 4.
        assert_eq!(with_rr_model(rr::LIGHTER, &[1, 4, 0], no_cnn), Ok((4, 4)));
        assert_eq!(tried.take(), [4]);
        // Changing model clears refusal memory.
        rr_begins_anew();
        assert_eq!(with_rr_model(rr::LIGHTER, &[1, 4, 0], |m| Ok::<_, String>(m)), Ok((1, 1)));
        // All fail: combines first and fallback error.
        let none = |m: u32| -> Result<u32, String> { Err(format!("refused {m}")) };
        let why = with_rr_model(rr::LIGHTER, &[1, 4, 0], none).unwrap_err();
        assert!(why.contains("refused 1") && why.contains("refused 0"), "{why}");
        begins_anew();
    }

    #[test]
    fn pictures_that_are_refused_are_put_down_to_the_model_once() {
        assert_eq!([0, 1, 2, 9].map(|before| is_the_models_fault(OURS, None, before)), [false, false, true, true]);
        assert!(!is_the_models_fault(OURS, Some(OURS), 9) && !is_the_models_fault(ITS_OWN, None, 9));
        assert!(is_the_models_fault(PRESET_K, Some(OURS), 2), "another model than the one before");
    }

    /// One refusal, or many within a moment, is no reason to change the upscaler.
    #[test]
    fn it_is_given_up_only_when_it_lasts() {
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        let mut none = None;
        let mut again = |s: u64| {
            let more = Nothing::again(none.take(), "why".into(), at(s));
            let enough = more.is_enough(at(s));
            none = Some(more);
            enough
        };
        assert_eq!([0, 1, 2, 24].map(&mut again), [false; 4]);
        assert!(again(25));
        // A long pause between the first two is no third try.
        let two = Nothing::again(Some(Nothing::again(None, "why".into(), at(0))), "why".into(), at(600));
        assert!(!two.is_enough(at(600)));
    }

    #[test]
    fn what_was_refused_is_asked_for_again_after_a_while_and_at_once_for_another_model() {
        let (of, now) = (([1120, 624], [1920, 1080], OURS), Instant::now());
        let refused = Some((of, now));
        assert!(rests(refused, of, now) && rests(refused, of, now + AGAIN / 2));
        assert!(!rests(refused, of, now + AGAIN) && !rests(None, of, now));
        assert!(!rests(refused, (of.0, of.1, PRESET_K), now), "another model");
        assert!(!rests(refused, ([960, 544], of.1, of.2), now), "another size");
    }

    /// Ten seconds after the first refusal, twice as long after each other one, and never not again.
    #[test]
    fn a_refused_fsr_is_asked_again_less_and_less_often() {
        let (start, second) = (Instant::now(), Duration::from_secs(1));
        // SAFETY: as long as a description, all of it nought, with nothing behind it in its chain.
        let of = unsafe { fsr::Described::of([0u64; 6].as_ptr().cast()) };
        let (mut wanting, mut now) = (Wanting::new(of, start), start);
        for wait in [10u32, 20, 40, 80, 160, 300, 300, 300, 300, 300, 300] {
            assert!(!wanting.is_due(now) && !wanting.is_due(now + second * (wait - 1)), "{wait}");
            now += second * wait;
            assert!(wanting.is_due(now), "{wait}");
            wanting.refused(now);
        }
    }

    #[test]
    fn a_slow_card_gets_the_memory_of_the_one_without_rays_back_as_soon() {
        let seconds = Duration::from_secs;
        assert!(settled(300, seconds(5)) && settled(300, seconds(2)), "at 60 pictures a second and at 150, as ever");
        assert!(settled(35, seconds(5)), "at 7 a second it does not take three quarters of a minute");
        assert!(!settled(35, seconds(4)) && !settled(299, seconds(4)));
        assert!(!settled(3, seconds(9)), "a few pictures say nothing");
    }

    #[test]
    fn what_was_left_goes_once_the_card_is_through_with_it() {
        let start = Instant::now();
        let mut left = vec![(start, 1, 100u64), (start + GONE / 2, 2, 200u64)];
        assert_eq!((gone(&mut left, start + GONE / 2), left.len()), (vec![], 2));
        assert_eq!((gone(&mut left, start + GONE), gone(&mut left, start + GONE)), (vec![(1, 100)], vec![]));
        assert_eq!((gone(&mut left, start + GONE * 2), left.len()), (vec![(2, 200)], 0));
    }

    #[test]
    fn places_within_a_pixel_are_as_many_as_the_guide_says() {
        assert_eq!([2560, 1280, 1707].map(|render| phases(render, 2560, false)), [8, 32, 18]);
        assert_eq!([2560, 1280, 1707, 853].map(|render| phases(render, 2560, true)), [32, 32, 32, 73], "Ray Reconstruction wants no fewer than 32");
        let all: Vec<[f32; 2]> = (1..=8).map(|i| [halton(i, 2) - 0.5, halton(i, 3) - 0.5]).collect();
        assert!(all.iter().flatten().all(|v| (-0.5..0.5).contains(v)));
        assert_eq!(all[0][0], 0.0);
    }

    #[test]
    fn ray_reconstruction_is_not_told_to_find_the_exposure() {
        let flags = HDR | DEPTH_INVERTED;
        assert_eq!([true, false].map(|auto_exposure| marks(flags, auto_exposure, false)), [1 | 2 | 8 | 64, 1 | 2 | 8]);
        assert_eq!([true, false].map(|auto_exposure| marks(flags, auto_exposure, true)), [1 | 2 | 8; 2]);
        assert_eq!(marks(VECTORS_AT_OUTPUT | VECTORS_JITTERED, false, true), 4);
    }

    #[test]
    fn the_engine_s_questions_are_answered() {
        let mut count = 0i32;
        let mut desc = [0u64; 4];
        desc[0] = 0x1_0004;
        desc[2] = 1280 | 2560 << 32;
        desc[3] = &raw mut count as u64;
        assert_eq!((query(std::ptr::null_mut(), desc.as_mut_ptr().cast()), count), (DONE, 32));
        desc[0] = 5;
        assert_eq!(query(std::ptr::null_mut(), desc.as_mut_ptr().cast()), UNKNOWN);
    }

    #[test]
    fn card_and_mode_defaults_preserve_old_switch_and_keep_unmeasured_entries_unchanged() {
        let parts = [5, 2, 1, 0, 3];
        for tier in [DlssTier::Blackwell, DlssTier::Ada, DlssTier::AmpereDesktop, DlssTier::AmpereLight, DlssTier::Turing, DlssTier::Other] {
            assert_eq!(parts.map(|q| default_preset_for_quality(q, tier, DefaultRule::Legacy)), [PRESET_K, PRESET_M, PRESET_M, PRESET_M, PRESET_M]);
            assert_eq!(parts.map(|q| default_preset_for_quality(q, tier, DefaultRule::SdkPreset)), [PRESET_K, PRESET_K, PRESET_K, PRESET_M, PRESET_L]);
        }
        assert_eq!(parts.map(|q| default_preset_for_quality(q, DlssTier::Ada, DefaultRule::ByCard)), [PRESET_K, PRESET_K, PRESET_K, PRESET_M, PRESET_M]);
        assert_eq!(parts.map(|q| default_preset_for_quality(q, DlssTier::Blackwell, DefaultRule::ByCard)), [PRESET_K, PRESET_M, PRESET_M, PRESET_M, PRESET_M]);
        assert_eq!(parts.map(|q| default_preset_for_quality(q, DlssTier::Other, DefaultRule::ByCard)), [PRESET_K, PRESET_M, PRESET_M, PRESET_M, PRESET_M]);
        assert_eq!(parts.map(|q| default_preset_for_quality(q, DlssTier::AmpereDesktop, DefaultRule::ByCard)), [PRESET_K; 5]);
        assert_eq!(parts.map(|q| default_preset_for_quality(q, DlssTier::AmpereLight, DefaultRule::ByCard)), [PRESET_E; 5]);
        assert_eq!(parts.map(|q| default_preset_for_quality(q, DlssTier::Turing, DefaultRule::ByCard)), [PRESET_E; 5]);
        assert_eq!(resolve_default_rule(None, false), DefaultRule::Older);
        assert_eq!(resolve_default_rule(None, true), DefaultRule::SdkPreset);
        assert_eq!(resolve_default_rule(Some(OsStr::new("1")), false), DefaultRule::Measured);
        assert_eq!(resolve_default_rule(Some(OsStr::new("all")), false), DefaultRule::ByCard);
        assert_eq!(resolve_default_rule(Some(OsStr::new("0")), true), DefaultRule::Legacy);
        assert_eq!(resolve_default_rule(Some(OsStr::new("off")), true), DefaultRule::Legacy);
    }

    /// DLSS is made anew where another model is wished than it was made for. By itself that is never so when only the size changes.
    #[test]
    fn a_size_that_wanders_over_a_step_wishes_for_the_same_model() {
        let parts = [5, 2, 1, 0, 3];
        for tier in [DlssTier::Blackwell, DlssTier::Ada, DlssTier::AmpereDesktop, DlssTier::AmpereLight, DlssTier::Turing, DlssTier::Other] {
            assert_eq!(parts.map(|step| wished_of(OURS, step, tier, DefaultRule::Legacy)), [OURS; 5]);
        }
        // The library has the model for each step from the start, as 4.1.0 told it.
        assert_eq!(parts.map(|step| hint(OURS, step)), [PRESET_K, PRESET_M, PRESET_M, PRESET_M, PRESET_M]);
        // What the player chose is the same at each, and what it is left to choose itself.
        for chosen in [PRESET_E, PRESET_K, ITS_OWN] {
            assert_eq!(parts.map(|step| wished_of(chosen, step, DlssTier::Ada, DefaultRule::Legacy)), [chosen; 5]);
            assert_eq!(parts.map(|step| hint(chosen, step)), [chosen; 5]);
        }
        // By itself an RTX 20 or 30 has one model at every step, the launcher's, and everything else is as ever.
        for (tier, model) in [(DlssTier::Turing, PRESET_E), (DlssTier::AmpereLight, PRESET_E), (DlssTier::AmpereDesktop, PRESET_K), (DlssTier::Blackwell, OURS), (DlssTier::Other, OURS)] {
            assert_eq!(parts.map(|step| wished_of(OURS, step, tier, DefaultRule::Older)), [model; 5]);
            assert_eq!(wished_of(PRESET_M, 2, tier, DefaultRule::Older), PRESET_M, "the player's own stays");
        }
        // An RTX 40 has K at full size, Quality and Balanced, and M below; what its player chose stays.
        assert_eq!(parts.map(|step| wished_of(OURS, step, DlssTier::Ada, DefaultRule::Older)), [PRESET_K, PRESET_K, PRESET_K, PRESET_M, PRESET_M]);
        assert_eq!(wished_of(PRESET_M, 2, DlssTier::Ada, DefaultRule::Older), PRESET_M);
        // The other rules are as they were.
        assert_eq!(parts.map(|step| wished_of(OURS, step, DlssTier::Ada, DefaultRule::Measured)), [PRESET_K, PRESET_K, PRESET_K, PRESET_M, PRESET_M]);
    }

    #[test]
    fn faster_and_sharper_are_one_model_from_the_cards_own() {
        let parts = [5, 2, 1, 0, 3];
        let by = |word: u32, tier: DlssTier| parts.map(|step| wished_of(word, step, tier, DefaultRule::Older));
        // An RTX 20 and the smaller RTX 30 have E: nothing is lighter, and K is the next.
        for tier in [DlssTier::Turing, DlssTier::AmpereLight] {
            assert_eq!((by(FASTER, tier), by(SHARPER, tier)), ([PRESET_E; 5], [PRESET_K; 5]));
        }
        // An RTX 3070 to 3090 has K: E is lighter, M heavier, but not at full size.
        assert_eq!(by(FASTER, DlssTier::AmpereDesktop), [PRESET_E; 5]);
        assert_eq!(by(SHARPER, DlssTier::AmpereDesktop), [PRESET_K, PRESET_M, PRESET_M, PRESET_M, PRESET_M]);
        // An RTX 40 has K, K, K, M, M.
        assert_eq!(by(FASTER, DlssTier::Ada), [PRESET_E, PRESET_E, PRESET_E, PRESET_K, PRESET_K]);
        assert_eq!(by(SHARPER, DlssTier::Ada), [PRESET_K, PRESET_M, PRESET_M, PRESET_M, PRESET_M]);
        // An RTX 50 and a card nobody knows have K, M, M, M, M.
        for tier in [DlssTier::Blackwell, DlssTier::Other] {
            assert_eq!(by(FASTER, tier), [PRESET_E, PRESET_K, PRESET_K, PRESET_K, PRESET_K]);
            assert_eq!(by(SHARPER, tier), [PRESET_K, PRESET_M, PRESET_M, PRESET_M, PRESET_M]);
        }
        // Where the library's own table counts, its L at Ultra Performance gives way to K.
        assert_eq!(wished_of(FASTER, 3, DlssTier::Ada, DefaultRule::SdkPreset), PRESET_K);
        // By every rule, on every card, at every step: a model the library has, "faster" never heavier than the card's own and "sharper" never lighter.
        // (One step each, but from L, which has M between itself and K.)
        let weight = |model: u32| [PRESET_E, PRESET_K, PRESET_M, PRESET_L].iter().position(|m| *m == model).expect("one of E, K, M, L");
        for rule in [DefaultRule::Legacy, DefaultRule::SdkPreset, DefaultRule::Measured, DefaultRule::ByCard, DefaultRule::Older] {
            for tier in [DlssTier::Blackwell, DlssTier::Ada, DlssTier::AmpereDesktop, DlssTier::AmpereLight, DlssTier::Turing, DlssTier::Other] {
                for step in parts {
                    let own = weight(by_itself(step, tier, rule));
                    let (less, more) = (weight(wished_of(FASTER, step, tier, rule)), weight(wished_of(SHARPER, step, tier, rule)));
                    assert!(less <= own && own <= more && more - own <= 1 && own - less <= if own == 3 { 2 } else { 1 }, "{rule:?}, {tier:?}, step {step}");
                }
            }
        }
        assert_eq!((lighter(PRESET_J), lighter(PRESET_L), heavier(PRESET_J, 2), heavier(PRESET_L, 2), heavier(PRESET_M, 0)), (PRESET_E, PRESET_K, PRESET_M, PRESET_L, PRESET_M));
        // A letter stays what it is beside them, and the part for runs counts only where nobody chose.
        assert_eq!(wished_of(PRESET_M, 2, DlssTier::Turing, DefaultRule::Older), PRESET_M);
        assert_eq!([chosen_or(OURS, true), chosen_or(OURS, false), chosen_or(PRESET_M, true), chosen_or(SHARPER, true), chosen_or(ITS_OWN, true)], [FASTER, OURS, PRESET_M, SHARPER, ITS_OWN]);
        assert!(letter(FASTER) != letter(PRESET_E) && !matches!(FASTER, 0..=26) && !matches!(SHARPER, 0..=26));
    }

    #[test]
    fn only_an_rtx_40_at_quality_and_balanced_has_another_model_where_that_is_asked_for() {
        let parts = [5, 2, 1, 0, 3];
        assert_eq!(parts.map(|q| default_preset_for_quality(q, DlssTier::Ada, DefaultRule::Measured)), [PRESET_K, PRESET_K, PRESET_K, PRESET_M, PRESET_M]);
        for tier in [DlssTier::Blackwell, DlssTier::AmpereDesktop, DlssTier::AmpereLight, DlssTier::Turing, DlssTier::Other] {
            assert_eq!(parts.map(|q| default_preset_for_quality(q, tier, DefaultRule::Measured)), parts.map(|q| default_preset_for_quality(q, tier, DefaultRule::Legacy)));
        }
        // (The launcher's choice for an RTX 20 or 30 is only put aside where the switches ask for that.)
        if ["XIAOHU_NATIVE_DLSS_MODEL_BY_CARD", "XIAOHU_NATIVE_DLSS_SDK_PRESET"].iter().all(|k| std::env::var_os(k).is_none()) {
            assert!(!card_defaults_on());
        }
        // The sizes the engine asks for at 1920, 2560 and 3440 wide.
        assert_eq!([1280.0 / 1920.0, 1704.0 / 2560.0, 1120.0 / 1920.0, 1488.0 / 2560.0, 1280.0 / 2560.0].map(quality), [2, 2, 1, 1, 0]);
    }

    #[test]
    fn min_sr_phases_raises_dlaa_and_ultra_quality_to_sixteen() {
        assert_eq!([2560, 1971, 1704, 1280].map(|render| phases_for(render, 2560, false, false)), [8, 14, 19, 32]);
        assert_eq!([2560, 1971, 1704, 1280].map(|render| phases_for(render, 2560, false, true)), [16, 16, 19, 32]);
        assert_eq!([2560, 1971, 1704, 853].map(|render| phases_for(render, 2560, true, true)), [32, 32, 32, 73]);
    }

    #[test]
    fn clean_inputs_sanitizes_scalars_exposure_and_pause_gap() {
        assert_eq!(sanitize_jitter([f32::NAN, f32::INFINITY]), [0.0, 0.0]);
        assert_eq!(sanitize_jitter([-0.25, 0.375]), [-0.25, 0.375]);
        assert_eq!(sanitize_mv_scale([0.0, f32::NAN]), [1.0, 1.0]);
        assert_eq!(sanitize_mv_scale([-1.0, -0.5]), [-1.0, -0.5]);
        assert_eq!([sanitize_pre_exposure(0.0), sanitize_pre_exposure(-2.0), sanitize_pre_exposure(f32::NAN), sanitize_pre_exposure(2.5)], [1.0, 1.0, 1.0, 2.5]);
        assert_eq!([sanitize_frame_ms(0.0), sanitize_frame_ms(-1.0), sanitize_frame_ms(f32::INFINITY), sanitize_frame_ms(11.1)], [16.667, 16.667, 16.667, 11.1]);
        let ptr = 0x1000usize as *mut c_void;
        assert_eq!(effective_exposure(true, false, ptr, false), ptr);
        assert_eq!(effective_exposure(true, false, ptr, true), std::ptr::null_mut(), "auto-exposure SR drops conflicting texture");
        assert_eq!(effective_exposure(true, true, ptr, true), ptr, "RR keeps exposure texture when auto-exposure flag is off");
        assert_eq!(effective_exposure(false, false, ptr, true), ptr);
        let t0 = Instant::now();
        assert!(!history_gap_reset(None, t0));
        assert!(!history_gap_reset(Some(t0), t0 + Duration::from_millis(500)));
        assert!(history_gap_reset(Some(t0), t0 + Duration::from_millis(1001)));
        assert!(clean_inputs_in(None, true));
        assert!(!clean_inputs_in(None, false));
        assert_eq!(clean_inputs_in(None, CLEAN_INPUTS_BY_ITSELF), CLEAN_INPUTS_BY_ITSELF);
        for by_itself in [true, false] {
            for off in ["", "0", " 0 ", "off", "OFF", "false", "no"] {
                assert!(!clean_inputs_in(Some(OsStr::new(off)), by_itself), "{off:?} ({by_itself})");
            }
            for on in ["1", " on ", "ON", "true", "yes"] {
                assert!(clean_inputs_in(Some(OsStr::new(on)), by_itself), "{on:?} ({by_itself})");
            }
        }
        if std::env::var_os(CLEAN_INPUTS_SWITCH).is_none() {
            assert_eq!(clean_inputs(), CLEAN_INPUTS_BY_ITSELF);
        }
    }

    #[test]
    fn raw_rr_spark_mask_is_suppressed_only_without_engine_mask_and_when_asked() {
        assert!(rr_bias_mask_wanted(false, false));
        assert!(rr_bias_mask_wanted(true, false));
        assert!(rr_bias_mask_wanted(true, true));
        assert!(!rr_bias_mask_wanted(false, true));
    }
}
