//! Prepare device-wide objects during startup, before there is a title command list.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

pub(crate) fn prepare(mvfg_offered: bool) {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    if !crate::perf_flags::prewarm_enabled(
        &ENABLED,
        "XIAOHU_UPSCALER_PREWARM",
        "prepare MVFG and sharpening pipelines at startup",
    ) {
        return;
    }
    let Some(host) = crate::host::host() else { return };
    let started = std::time::Instant::now();
    if mvfg_offered {
        if let Err(reason) = crate::dlssfg::prewarm_first_present(host) {
            tracing::warn!(%reason, "frame generation startup preparation failed");
        }
        if let Err(reason) = crate::mvfg::prewarm(&host.device) {
            tracing::warn!(%reason, "MVFG startup preparation failed");
        }
    }
    if let Err(reason) = crate::sharpen::prewarm(&host.device) {
        tracing::warn!(%reason, "sharpening startup preparation failed");
    }
    if let Err(reason) = crate::upscale_sanitize::prewarm(&host.device) {
        tracing::warn!(%reason, "upscaler sanitize startup preparation failed");
    }
    tracing::info!(ms = started.elapsed().as_millis() as u64, "upscaler startup preparation finished");
}

/// Whether [`behind_loading`] is on (`XIAOHU_PASSES_AHEAD`, default on).
fn passes_ahead() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool_alias(
        &ON,
        "XIAOHU_PASSES_AHEAD",
        "VICTORY_PASSES_AHEAD",
        "sharpening and the light's stand-in are made while the world loads, not in its first frame",
    )
}

/// NVIDIA cards alone: elsewhere no compile of ours is added beside the ones
/// the start makes (Intel's compiler takes one at a time, AMD's has crashed
/// under load), and the passes are made at their first use as before, unless
/// `XIAOHU_PASSES_AHEAD=1` asks for it (`asked`).
fn wanted_on(vendor: u32, asked: bool) -> bool {
    vendor == crate::hwrt_policy::NVIDIA_VENDOR_ID || asked
}

fn asked_ahead() -> bool {
    xiaohu_core::switch::asked_either("XIAOHU_PASSES_AHEAD", "VICTORY_PASSES_AHEAD") == Some(true)
}

/// Makes the passes a recording thread would else compile in the world's
/// first frames, or in play when the menu turns them on, on a thread of their
/// own, once: the sharpening (a median of 263 ms in 11 logs), without ray
/// tracing the stand-in for the indirect light (278 ms in 8), and MVFG's where
/// it is the generator asked for. Called while the world loads, when the
/// settings and the ray tracing choice are long made.
pub(crate) fn behind_loading() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // (No thread of the driver's at work when a test's process ends.)
        let vendor = crate::intelgen::rules_vendor(crate::host::host_vendor());
        if cfg!(test) || !wanted_on(vendor, asked_ahead()) || !passes_ahead() {
            return;
        }
        let spawned = std::thread::Builder::new().name("xiaohu-passes-ahead".into()).spawn(|| {
            let Some(host) = crate::host::host() else { return };
            // (On its thread; elsewhere than here it is asked at the first frame it is used for.)
            if matches!(crate::dlssfg::wanted(), (crate::dlssfg::Generator::Mvfg, 1..)) {
                let _ = crate::mvfg::ready();
            }
            let started = std::time::Instant::now();
            let light = crate::ambient::prewarm();
            let light_ms = started.elapsed().as_millis() as u64;
            let sharpening = crate::sharpen::prewarm(&host.device)
                .inspect_err(|error| tracing::warn!(%error, "sharpening not made ahead; it is made at its first use"))
                .is_ok();
            tracing::info!(
                light,
                light_ms,
                sharpening,
                ms = started.elapsed().as_millis() as u64,
                "passes of ours made while the world loads (XIAOHU_PASSES_AHEAD=0: at their first use)"
            );
        });
        if let Err(error) = spawned {
            tracing::warn!(%error, "no thread to make passes ahead; each is made at its first use");
        }
    });
}

/// `XIAOHU_PASSES_ASIDE` (alias `VICTORY_PASSES_ASIDE`, off until it was seen in a
/// run): a pass of ours that is not there when a recording thread first wants it
/// is made on a thread of its own ([`Aside`]).
pub(crate) fn passes_aside() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_PASSES_ASIDE",
        "VICTORY_PASSES_ASIDE",
        "sharpening and the stabiliser are made beside the game when they are turned on, not in a frame",
    )
}

/// One pass of ours a recording thread wants and does not wait for: its first
/// frames go without it.
pub(crate) struct Aside(AtomicU8);

const NOT_BEGUN: u8 = 0;
const UNDER_WAY: u8 = 1;
const OVER: u8 = 2;

impl Aside {
    pub(crate) const fn new() -> Aside {
        Aside(AtomicU8::new(NOT_BEGUN))
    }

    /// Whether the recording thread may go on to the pass. Not while it is being
    /// made, which the first call begins, on a thread named `name`. At once with
    /// `on` false and where it is `there` already (made at the start or while the
    /// world loaded). Once the making is over, and where no thread starts: what
    /// it did not leave behind is then made, or given up, by the caller, as before.
    pub(crate) fn may_go_on(
        &'static self,
        on: bool,
        there: bool,
        name: &str,
        make: impl FnOnce() + Send + 'static,
    ) -> bool {
        if !on || there {
            return true;
        }
        if let Err(state) =
            self.0.compare_exchange(NOT_BEGUN, UNDER_WAY, Ordering::AcqRel, Ordering::Acquire)
        {
            return state == OVER;
        }
        /// Says that the making is over, also where it panics.
        struct Ends(&'static Aside);
        impl Drop for Ends {
            fn drop(&mut self) {
                self.0.0.store(OVER, Ordering::Release);
            }
        }
        let ends = Ends(self);
        let spawned = std::thread::Builder::new().name(name.to_owned()).spawn(move || {
            let _ends = ends;
            make();
        });
        match spawned {
            Ok(_) => false,
            // (The closure is gone, and `Ends` with it: over.)
            Err(error) => {
                tracing::warn!(%error, name, "no thread to make a pass of ours beside the game; it is made in the frame");
                true
            }
        }
    }
}

/// Only publish successful speculative work. A transient startup failure must leave
/// first use free to try again with its normal failure reporting and fallback.
pub(crate) fn publish<T, E>(slot: &OnceLock<T>, make: impl FnOnce() -> Result<T, E>) -> Result<(), E> {
    if slot.get().is_none() {
        let _ = slot.set(make()?);
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use std::ffi::c_void;
    use std::mem::{offset_of, size_of};

    use windows::Win32::Foundation::E_NOINTERFACE;
    use windows::Win32::Graphics::Direct3D12::{ID3D12Device, ID3D12Device_Vtbl};
    use windows::Win32::Graphics::Dxgi::DXGI_ERROR_DEVICE_REMOVED;
    use windows::core::{GUID, HRESULT, Interface};

    use super::*;

    unsafe extern "system" fn no_other(_: *mut c_void, _: *const GUID, out: *mut *mut c_void) -> HRESULT {
        if !out.is_null() {
            // SAFETY: the caller's slot.
            unsafe { *out = std::ptr::null_mut() };
        }
        E_NOINTERFACE
    }

    unsafe extern "system" fn one_left(_: *mut c_void) -> u32 {
        1
    }

    unsafe extern "system" fn removed(_: *mut c_void) -> HRESULT {
        DXGI_ERROR_DEVICE_REMOVED
    }

    /// (Called with whatever a method takes, so it looks at none of it and does not return.)
    unsafe extern "system" fn used() -> ! {
        eprintln!("a lost device was asked for more than why it was removed");
        std::process::abort()
    }

    /// A device the driver took away. It says so, and any other call ends the
    /// test program. It is never freed.
    pub(crate) fn lost_device() -> ID3D12Device {
        const SLOT: usize = size_of::<*const ()>();
        let mut methods = [used as *const (); size_of::<ID3D12Device_Vtbl>() / SLOT];
        methods[0] = no_other as *const ();
        methods[1] = one_left as *const ();
        methods[2] = one_left as *const ();
        methods[offset_of!(ID3D12Device_Vtbl, GetDeviceRemovedReason) / SLOT] = removed as *const ();
        let methods: *const *const () = Box::leak(Box::new(methods)).as_ptr();
        let object: *mut *const *const () = Box::leak(Box::new(methods));
        // SAFETY: an object as COM lays it out, its table of methods first; it lives as long as the process, and
        // its count does not matter.
        unsafe { ID3D12Device::from_raw(object.cast()) }
    }

    #[test]
    fn passes_are_made_ahead_on_nvidia_alone() {
        assert!(wanted_on(0x10de, false));
        assert!(!wanted_on(0x1002, false));
        assert!(!wanted_on(0x8086, false));
        assert!(!wanted_on(0, false), "a vendor nobody knows yet");
        for vendor in [0x10de, 0x1002, 0x8086] {
            assert!(wanted_on(vendor, true), "{vendor:#x} asked for");
        }
    }

    #[test]
    fn a_pass_turned_on_in_play_is_made_beside_the_recording_thread_once() {
        static PASS: Aside = Aside::new();
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let (made, seen) = std::sync::mpsc::channel::<Option<String>>();
        let begun = std::time::Instant::now();
        assert!(!PASS.may_go_on(true, false, "xiaohu-aside-test", move || {
            wait.recv().unwrap();
            made.send(std::thread::current().name().map(str::to_owned)).unwrap();
        }));
        // The maker still waits, and the caller was not held; nothing is begun twice.
        for _ in 0..3 {
            assert!(!PASS.may_go_on(true, false, "xiaohu-aside-test", || panic!("begun already")));
        }
        go.send(()).unwrap();
        assert_eq!(seen.recv().unwrap().as_deref(), Some("xiaohu-aside-test"));
        while !PASS.may_go_on(true, false, "xiaohu-aside-test", || panic!("begun already")) {
            assert!(begun.elapsed().as_secs() < 30, "the making never ended");
            std::thread::yield_now();
        }
    }

    #[test]
    fn a_pass_that_is_there_or_switched_back_is_taken_at_once() {
        static PASS: Aside = Aside::new();
        assert!(PASS.may_go_on(true, true, "xiaohu-aside-test", || panic!("it is there")));
        assert!(PASS.may_go_on(false, false, "xiaohu-aside-test", || panic!("made by the caller")));
        assert_eq!(PASS.0.load(Ordering::Relaxed), NOT_BEGUN);
    }

    #[test]
    fn a_making_that_dies_does_not_keep_the_pass_away_for_good() {
        static PASS: Aside = Aside::new();
        let begun = std::time::Instant::now();
        assert!(!PASS.may_go_on(true, false, "xiaohu-aside-test", || panic!("(a test's own panic)")));
        while !PASS.may_go_on(true, false, "xiaohu-aside-test", || ()) {
            assert!(begun.elapsed().as_secs() < 30, "the making never ended");
            std::thread::yield_now();
        }
    }

    #[test]
    fn startup_failure_leaves_first_use_free_to_retry() {
        let slot = OnceLock::new();
        assert_eq!(publish(&slot, || Err("out of memory")), Err("out of memory"));
        assert_eq!(slot.get(), None);
        assert_eq!(*slot.get_or_init(|| 42), 42);
    }

    #[test]
    fn startup_success_is_reused_by_first_use_and_repeated_prepare() {
        let slot = OnceLock::new();
        publish(&slot, || Ok::<_, ()>(42)).unwrap();
        publish(&slot, || -> Result<_, ()> { panic!("already prepared") }).unwrap();
        assert_eq!(*slot.get_or_init(|| panic!("already prepared")), 42);
    }
}
