//! Native process-lifetime mod API. The callbacks stay dormant until a mod registers.
mod title_camera;
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, RwLock};
use windows_sys::Win32::System::Diagnostics::Debug::{ReadProcessMemory, WriteProcessMemory};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_READWRITE, PAGE_WRITECOPY, VirtualQuery,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;
use xiaohu_core::mod_api::*;

#[derive(Clone, Copy)]
#[repr(C)]
pub struct Api {
    size: u32,
    version: u32,
    present: extern "C" fn(Option<PresentFn>) -> i32,
    input: extern "C" fn(Option<InputFn>) -> i32,
    audio: extern "C" fn(Option<AudioFn>) -> i32,
    address: extern "C" fn(u32, usize) -> usize,
    read: extern "C" fn(u32, *mut c_void, usize) -> i32,
    write: extern "C" fn(u32, *const c_void, usize) -> i32,
    clock: unsafe extern "C" fn(u32, f32) -> i32,
    log: extern "C" fn(*const u8, usize),
    submitted: extern "C" fn(Option<SubmittedFn>) -> i32,
}
static API: Api = Api {
    size: size_of::<Api>() as u32,
    version: 1,
    present,
    input,
    audio,
    address,
    read,
    write,
    clock: xiaohu_mod_clock,
    log,
    submitted,
};
#[derive(Clone, Copy)]
#[repr(C)]
struct ApiV2 {
    prefix: Api,
    local_epoch: extern "C" fn() -> u64,
    present_v2: extern "C" fn(Option<PresentV2Fn>) -> i32,
    retired: extern "C" fn(Option<RetiredFn>) -> i32,
    unregister: extern "C" fn(u32, usize) -> i32,
}

static API_V2: ApiV2 = ApiV2 {
    prefix: Api {
        size: size_of::<ApiV2>() as u32,
        version: 2,
        ..API
    },
    local_epoch: xiaohu_local_recording_epoch_v1,
    present_v2: xiaohu_on_present_v2,
    retired,
    unregister,
};

#[derive(Clone, Copy)]
#[repr(C)]
struct ApiV3 {
    prefix: ApiV2,
    on_game_update: extern "C" fn(Option<UpdateFn>) -> i32,
    on_pre_view: Option<extern "C" fn(Option<PreViewFn>) -> i32>,
    view_capabilities: u32,
    present_without_title_ui: extern "C" fn(),
}
static API_V3: ApiV3 = ApiV3 {
    prefix: ApiV2 {
        prefix: Api { size: size_of::<ApiV3>() as u32, version: 3, ..API },
        ..API_V2
    },
    on_game_update: game_update,
    on_pre_view: Some(pre_view),
    view_capabilities: 2 | 4,
    present_without_title_ui,

};
static TITLE_API_V3: ApiV3 = ApiV3 { view_capabilities: 2 | 4 | 8, ..API_V3 };
extern "C" fn pre_view(f: Option<PreViewFn>) -> i32 {
    let _ = VIEW_EPOCH.set(view_epoch);
    PRE_VIEW.register(f)
}

extern "C" fn view_epoch() -> u64 {
    let Ok(mut image) = IMAGE.write() else { return 0 };
    image.as_mut().filter(|i| i.clock_ready).map_or(0, |i| i.recording.query())
}

extern "C" fn game_update(f: Option<UpdateFn>) -> i32 {
    if IMAGE.read().is_ok_and(|image| image.as_ref().is_some_and(|i| i.tick_ready)) {
        GAME_UPDATE.register(f)
    } else {
        0
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn xiaohu_get_mod_api(version: u32) -> *const Api {
    match (*ENABLED, version) {
        (true, 1) => &API,
        (true, 3) if TITLE_CAMERA.load(Ordering::Acquire) => &TITLE_API_V3.prefix.prefix,
        (true, 3) => &API_V3.prefix.prefix,
        (true, 2) => &API_V2.prefix,
        _ => std::ptr::null(),
    }
}

extern "C" fn retired(f: Option<RetiredFn>) -> i32 {
    RETIRED.register_between_frames(f)
}

#[unsafe(no_mangle)]
pub extern "C" fn xiaohu_on_present_v2(f: Option<PresentV2Fn>) -> i32 {
    if *ENABLED { PRESENT_V2.upgrade(f) } else { 0 }
}

extern "C" fn unregister(kind: u32, address: usize) -> i32 {
    if in_mod_callback() { return 0; }
    let _present = matches!(kind, 1 | 5).then(|| PRESENT_REGISTRATION.write().unwrap());
    match kind {
        1 => PRESENT.unregister(address),
        2 => INPUT.unregister(address),
        3 => {
            let _lifecycle = LIFECYCLE.lock().unwrap();
            let removed = AUDIO.unregister(address);
            if removed != 0 && !AUDIO.active() { xiaohu_hle::mod_audio::stop(); }
            removed
        }
        4 => SUBMITTED.unregister(address),
        5 => PRESENT_V2.unregister(address),
        6 => RETIRED.unregister(address),
        7 => GAME_UPDATE.unregister(address),
        8 => PRE_VIEW.unregister(address),
        _ => 0,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn xiaohu_report_mod_callback_panic() {
    report_mod_callback_panic();
}

extern "C" fn submitted(f: Option<SubmittedFn>) -> i32 {
    SUBMITTED.register_between_frames(f)
}
extern "C" fn present(f: Option<PresentFn>) -> i32 {
    PRESENT.register_between_frames(f)
}
extern "C" fn input(f: Option<InputFn>) -> i32 {
    INPUT.register(f)
}
extern "C" fn audio(f: Option<AudioFn>) -> i32 {
    if in_mod_callback() { return 0; }
    let _lifecycle = LIFECYCLE.lock().unwrap();
    let registered = AUDIO.register(f);
    if registered != 0
        && let Ok(image) = IMAGE.read()
        && image.is_some()
    {
        xiaohu_hle::mod_audio::start();
    }
    registered
}
extern "C" fn log(p: *const u8, n: usize) {
    if !p.is_null() && n <= 65536 {
        let bytes = unsafe { std::slice::from_raw_parts(p, n) };
        tracing::info!(target: "mod", "{}", String::from_utf8_lossy(bytes));
    }
}

struct Image {
    recording: xiaohu_hle::modules::xnetworking::RecordingEpoch,
    base: usize,
    size: usize,
    clock_ready: bool,
    tick_ready: bool,
}
static LIFECYCLE: Mutex<()> = Mutex::new(());
#[unsafe(no_mangle)]
pub extern "C" fn xiaohu_local_recording_epoch_v1() -> u64 {
    if !*ENABLED {
        return 0;
    }
    let Ok(mut image) = IMAGE.write() else { return 0 };
    image.as_mut().map_or(0, |image| image.recording.query())
}
static IMAGE: RwLock<Option<Image>> = RwLock::new(None);
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
pub struct Attached;
impl Drop for Attached {
    fn drop(&mut self) {
        let _lifecycle = LIFECYCLE.lock().unwrap();
        TITLE_CAMERA.store(false, Ordering::Release);
        *IMAGE.write().unwrap() = None;
        // A title thread winding down can still pass through the installed timer call.
        reset_mod_clock();
        xiaohu_hle::mod_audio::stop();
    }
}
pub fn attach(hash: &str, base: usize, size: usize, tick_ready: bool) -> Option<Attached> {
    if !*ENABLED {
        return None;
    }
    let _lifecycle = LIFECYCLE.lock().unwrap();
    let mut clock_ready = false;
    // The retail 1.0.2.1 game timer call, distinct from its wall/UI clocks.
    if hash == "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93"
        && size >= 0x222675e
    {
        let result = unsafe {
            xiaohu_loader::call_site(
                base + 0x2226759,
                &[0xe8, 0xe2, 0xf8, 0xff, 0xff],
                game_step as *const () as usize,
            )
        };
        match result {
            Ok(()) => {
                ORIGINAL.store(base + 0x2226040, Ordering::Release);
                clock_ready = true;
                title_camera::install(base, size);
            }
            Err(err) => tracing::warn!("mod clock unavailable: {err}"),
        }
    }
    *IMAGE.write().unwrap() = Some(Image {
        recording: Default::default(),
        base,
        size,
        clock_ready,
        tick_ready,
    });
    if AUDIO.active() {
        xiaohu_hle::mod_audio::start();
    }
    Some(Attached)
}

#[cfg(target_env = "msvc")]
unsafe extern "C" {
    fn xiaohu_mod_clock(mode: u32, value: f32) -> i32;
}
#[cfg(not(target_env = "msvc"))]
unsafe extern "C" fn xiaohu_mod_clock(mode: u32, value: f32) -> i32 {
    xiaohu_mod_clock_from(mode, value, 0)
}

#[unsafe(no_mangle)]
pub extern "C" fn xiaohu_set_worker_clock(mode: u32, value: f32, callback_address: usize) -> i32 {
    if !*ENABLED || callback_address == 0 {
        return 0;
    }
    xiaohu_mod_clock_from(mode, value, callback_address)
}

#[unsafe(no_mangle)]
pub extern "C" fn xiaohu_mod_clock_from(mode: u32, value: f32, caller: usize) -> i32 {
    let Ok(image) = IMAGE.read() else { return 0 };
    if !image.as_ref().is_some_and(|s| s.clock_ready)
        || !match mode {
            0 | 1 => true,
            2 => value.is_finite() && (0.05..=2.).contains(&value),
            3 => value.is_finite() && (0.0001..=1.).contains(&value),
            _ => false,
        }
    {
        return 0;
    }
    i32::from(set_mod_clock_from(mode as u8, value, caller))
}
unsafe extern "system" fn game_step(timer: *mut u8, dt: f32, scale: f32, clamp: u8) {
    let original: unsafe extern "system" fn(*mut u8, f32, f32, u8) =
        unsafe { std::mem::transmute(ORIGINAL.load(Ordering::Acquire)) };
    let command = mod_clock_command();
    let value = f32::from_bits(command as u32);
    match command >> 32 {
        1 => unsafe {
            // Keep counters and fractional carry. Clear step, integral step and reciprocal.
            std::ptr::write_bytes(timer.add(12), 0, 12);
        },
        2 => unsafe { original(timer, dt, scale * value, clamp) },
        3 => unsafe { original(timer, value, 1., 0) },
        _ => unsafe { original(timer, dt, scale, clamp) },
    }
}

fn with_address<T>(rva: u32, n: usize, f: impl FnOnce(usize) -> T) -> Option<T> {
    let image = IMAGE.read().ok()?;
    let Image { base, size, .. } = image.as_ref()?;
    let start = rva as usize;
    if n == 0 || start.checked_add(n)? > *size {
        return None;
    }
    Some(f(base.checked_add(start)?))
}
extern "C" fn address(_rva: u32, _n: usize) -> usize {
    // An unleased address cannot survive concurrent title detach.
    0
}
extern "C" fn read(rva: u32, dst: *mut c_void, n: usize) -> i32 {
    with_address(rva, n, |p| unsafe {
        let mut done = 0;
        i32::from(
            ReadProcessMemory(GetCurrentProcess(), p as _, dst, n, &mut done) != 0 && done == n,
        )
    })
    .unwrap_or(0)
}
extern "C" fn write(rva: u32, src: *const c_void, n: usize) -> i32 {
    with_address(rva, n, |p| unsafe {
        let mut region: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
        if VirtualQuery(p as _, &mut region, size_of::<MEMORY_BASIC_INFORMATION>()) == 0
            || region.State != MEM_COMMIT
            || !matches!(region.Protect, PAGE_READWRITE | PAGE_WRITECOPY)
            || (region.BaseAddress as usize)
                .saturating_add(region.RegionSize)
                .saturating_sub(p)
                < n
        {
            return 0;
        }
        let mut done = 0;
        i32::from(
            WriteProcessMemory(GetCurrentProcess(), p as _, src, n, &mut done) != 0 && done == n,
        )
    })
    .unwrap_or(0)
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<ApiV3>() == 144 && std::mem::offset_of!(ApiV3, present_without_title_ui) == 136 && std::mem::offset_of!(ApiV3, view_capabilities) == 128 && std::mem::offset_of!(ApiV3, on_game_update) == 112);
    assert!(size_of::<ApiV2>() == 112);
    assert!(std::mem::offset_of!(ApiV2, local_epoch) == 80);
    assert!(size_of::<PresentV2>() == 80);
    assert!(std::mem::offset_of!(PresentV2, color_space) == 72);
    assert!(size_of::<Api>() == 80);
    assert!(std::mem::offset_of!(Api, present) == 8);
    assert!(std::mem::offset_of!(Api, submitted) == 72);
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mod_unregister_drains_dispatch_and_reuses_capacity() {
        use std::sync::{Barrier, OnceLock};
        static START: OnceLock<Barrier> = OnceLock::new();
        static FINISH: OnceLock<Barrier> = OnceLock::new();
        extern "C" fn capture(_: u64, _: i32) {
            START.get().unwrap().wait();
            FINISH.get().unwrap().wait();
        }
        START.set(Barrier::new(2)).unwrap();
        FINISH.set(Barrier::new(2)).unwrap();
        let registry = Subscribers::<RetiredFn>::new();
        assert_eq!(registry.register(Some(capture)), 1);
        std::thread::scope(|scope| {
            scope.spawn(|| registry.dispatch(1, 1));
            START.get().unwrap().wait();
            let removal = scope.spawn(|| registry.unregister(capture as RetiredFn as usize));
            FINISH.get().unwrap().wait();
            assert_eq!(removal.join().unwrap(), 1);
        });
        assert!(!registry.active());
        for _ in 0..20 {
            assert_eq!(registry.register(Some(capture)), 1);
            assert_eq!(registry.unregister(capture as RetiredFn as usize), 1);
        }
    }

    #[cfg(target_env = "msvc")]
    #[test]
    fn mod_v2_session_and_worker_quarantine() {
        // The flags and module quarantine are process lifetime. Isolate the
        // fixture from parallel tests and keep the parent's environment intact.
        if std::env::var_os("XIAOHU_MOD_V2_TEST_CHILD").is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "mod_api::tests::mod_v2_session_and_worker_quarantine",
                ])
                .env("XIAOHU_MOD_V2_TEST_CHILD", "1")
                .env("XIAOHU_MOD_HOST_API", "1")
                .env_remove("XIAOHU_COOP")
                .env_remove("XIAOHU_MOD_HOST_SAFETY")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        assert_eq!(xiaohu_get_mod_api(1), std::ptr::addr_of!(API));
        assert_eq!(xiaohu_get_mod_api(2), std::ptr::addr_of!(API_V2.prefix));
        assert_eq!(xiaohu_get_mod_api(3), std::ptr::addr_of!(API_V3.prefix.prefix));
        assert!(API_V3.on_pre_view.is_some());
        assert_eq!(API_V3.view_capabilities, 2 | 4);
        assert!(xiaohu_get_mod_api(4).is_null());
        assert_eq!(xiaohu_local_recording_epoch_v1(), 0);
        let first = attach("fixture", 0, 0, false).unwrap();
        let epoch = xiaohu_local_recording_epoch_v1();
        assert_ne!(epoch, 0);
        assert_eq!(unsafe { (API.clock)(1, 0.0) }, 0);
        drop(first);
        assert_eq!(xiaohu_local_recording_epoch_v1(), 0);
        let _second = attach("fixture", 0, 0, false).unwrap();
        assert!(xiaohu_local_recording_epoch_v1() > epoch);
        IMAGE.write().unwrap().as_mut().unwrap().clock_ready = true;
        extern "C" fn fault(_: u64, _: i32) {
            report_mod_callback_panic();
        }
        assert_eq!(retired(Some(fault)), 1);
        fn worker_pause() -> i32 {
            std::thread::spawn(|| unsafe { (API.clock)(1, 0.) })
                .join()
                .unwrap()
        }
        assert_eq!(worker_pause(), 1);
        assert_eq!(mod_clock_command() >> 32, 1);
        assert_eq!(unregister(6, fault as RetiredFn as usize), 1);
        assert_eq!(mod_clock_command(), 0);
        assert_eq!(worker_pause(), 0);
        assert_eq!(retired(Some(fault)), 1);
        extern "C" fn draw(_: *const Present) {}
        extern "C" fn draw_v2(_: *const PresentV2) {}
        assert_eq!(present(Some(draw)), 1);
        assert_eq!(xiaohu_on_present_v2(Some(draw_v2)), 1);
        assert!(!PRESENT.active());
        assert_eq!(unregister(5, draw_v2 as PresentV2Fn as usize), 1);
        extern "C" fn consume(_: *const Input) -> i32 { 1 }
        let key = Input { kind: 1, message: 0, hwnd: 0, wparam: 0, lparam: 0, pad: std::ptr::null() };
        assert_eq!(input(Some(consume)), 1);
        assert!(INPUT.dispatch_key(&key, Some((16, true))));
        assert!(INPUT.key_consumed(16));
        assert_eq!(unregister(2, consume as InputFn as usize), 1);
        assert!(!INPUT.key_consumed(16));
        assert_eq!(input(Some(consume)), 1);
        assert!(INPUT.dispatch_key(&key, Some((16, true))));
        assert_eq!(worker_pause(), 1);
        RETIRED.dispatch(1, 1);
        assert_eq!(mod_clock_command(), 0);
        assert_eq!(worker_pause(), 0);
        assert_eq!(unregister(6, fault as RetiredFn as usize), 1);
        assert!(!RETIRED.active());
        assert!(!INPUT.key_consumed(16));
    }
}
