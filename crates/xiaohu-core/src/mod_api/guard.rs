use super::*;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, RwLock, RwLockReadGuard};
use std::time::Duration;

thread_local! {
    static IN_CALLBACK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static OWNER: std::cell::Cell<Option<&'static Module>> = const { std::cell::Cell::new(None) };
    // Nested callbacks save and restore this flag independently.
    static REPORTED_PANIC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

// A Rust mod must catch an unwind inside its own runtime, before its extern
// "C" callback returns. The optional host export lets it report that failure.
pub fn report_mod_callback_panic() {
    REPORTED_PANIC.set(true);
}

// Low 40 bits are the ABI clock command. The next byte is its module slot
// (zero for unguarded callers). Each of at most 96 quarantines advances the
// generation so a concurrent writer must recheck its module's disabled flag.
const GENERATION: u64 = 1 << 48;
const COMMAND_MASK: u64 = (1 << 40) - 1;
static CLOCK: AtomicU64 = AtomicU64::new(0);

static REGISTER: Mutex<()> = Mutex::new(());
pub fn in_mod_callback() -> bool { IN_CALLBACK.get() }
pub static PRESENT_REGISTRATION: RwLock<()> = RwLock::new(());
static MODULES: [OnceLock<Module>; 96] = [const { OnceLock::new() }; 96];

pub fn set_mod_clock(mode: u8, value: f32) -> bool {
    set_mod_clock_from(mode, value, 0)
}

pub fn set_mod_clock_from(mode: u8, value: f32, caller: usize) -> bool {
    if let Some(owner) = OWNER.get() {
        return publish_clock(mode, value, Some(owner));
    }
    if !*ENABLED {
        return publish_clock(mode, value, None);
    }
    #[cfg(all(windows, target_env = "msvc"))]
    let address = unsafe { xiaohu_callback_module(caller) };
    #[cfg(not(all(windows, target_env = "msvc")))]
    let address = {
        let _ = caller;
        0
    };
    set_worker_clock(mode, value, address, &MODULES)
}

fn set_worker_clock(
    mode: u8,
    value: f32,
    address: usize,
    modules: &'static [OnceLock<Module>],
) -> bool {
    modules
        .iter()
        .map_while(OnceLock::get)
        .find(|m| m.address == address)
        .is_some_and(|m| publish_clock(mode, value, Some(m)))
}

fn publish_clock(mode: u8, value: f32, owner: Option<&Module>) -> bool {
    let slot = owner.map_or(0, |m| u64::from(m.slot));
    let command = (slot << 40) | (u64::from(mode) << 32) | u64::from(value.to_bits());
    CLOCK
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |old| {
            if owner.is_some_and(|m| m.disabled.load(Ordering::Acquire) || m.subscriptions.load(Ordering::Acquire) == 0) {
                None
            } else {
                Some((old & !(GENERATION - 1)) | command)
            }
        })
        .is_ok()
}

fn release_clock(slot: u8) {
    let _ = CLOCK.fetch_update(Ordering::AcqRel, Ordering::Acquire, |old| {
        let next = (old & !(GENERATION - 1)).wrapping_add(GENERATION);
        Some(if (old >> 40) as u8 == slot {
            next
        } else {
            next | (old & (GENERATION - 1))
        })
    });
}

#[inline]
pub fn mod_clock_command() -> u64 {
    CLOCK.load(Ordering::Acquire) & COMMAND_MASK
}

pub fn reset_mod_clock() {
    CLOCK.fetch_and(!(GENERATION - 1), Ordering::AcqRel);
}

static WARNING_THREAD: OnceLock<std::thread::Thread> = OnceLock::new();

fn start_warning_thread() -> bool {
    if WARNING_THREAD.get().is_some() {
        return true;
    }
    // Registration serializes startup before publishing a guarded entry.
    let Ok(worker) = std::thread::Builder::new()
        .name("mod-warnings".into())
        .spawn(|| {
            loop {
                std::thread::park_timeout(Duration::from_secs(30));
                PRESENT.log_warnings("present");
                PRESENT_V2.log_warnings("present v2");
                GAME_UPDATE.log_warnings("game update");
                PRE_VIEW.log_warnings("pre-view");
                RETIRED.log_warnings("retired");
                INPUT.log_warnings("input");
                AUDIO.log_warnings("audio");
                SUBMITTED.log_warnings("submitted");
            }
        })
    else {
        return false;
    };
    WARNING_THREAD.set(worker.thread().clone()).is_ok()
}

pub(super) struct Module {
    address: usize,
    slot: u8,
    subscriptions: AtomicUsize,
    disabled: AtomicBool,
}

pub(super) struct Subscription<T> {
    pub(super) callback: T,
    module: Option<&'static Module>,
    // Zero until the first slow return, MAX once the worker takes the sample.
    keys: [AtomicU64; 4],
    warning_us: AtomicU64,
}

impl<T: Copy> Subscription<T> {
    fn call<R: Default>(
        &self,
        kind: &str,
        direct: impl FnOnce(T) -> R,
        guarded: impl FnOnce(T) -> (u32, R),
    ) -> R {
        struct Restore(bool);
        impl Drop for Restore {
            fn drop(&mut self) {
                IN_CALLBACK.set(self.0);
            }
        }
        let _restore = Restore(IN_CALLBACK.replace(true));
        let Some(module) = self.module else {
            return direct(self.callback);
        };
        if module.disabled.load(Ordering::Acquire) {
            return R::default();
        }
        let previous_panic = REPORTED_PANIC.replace(false);
        let previous_owner = OWNER.replace(Some(module));
        let start = Instant::now();
        let (fault, result) = guarded(self.callback);
        let elapsed = start.elapsed();
        OWNER.set(previous_owner);
        let reported_panic = REPORTED_PANIC.replace(previous_panic);
        if fault != 0 || reported_panic {
            if !module.disabled.swap(true, Ordering::AcqRel) {
                release_clock(module.slot);
                tracing::error!(
                    kind,
                    module = %crate::guests::file_name_at(module.address),
                    fault,
                    reported_panic,
                    "disabled faulting mod"
                );
            }
            return R::default();
        }
        if elapsed >= Duration::from_millis(2)
            && self
                .warning_us
                .compare_exchange(
                    0,
                    elapsed.as_micros().min(u128::from(u64::MAX - 1)) as u64,
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                )
                .is_ok()
            && let Some(worker) = WARNING_THREAD.get()
        {
            worker.unpark();
        }
        if module.disabled.load(Ordering::Acquire) {
            R::default()
        } else {
            result
        }
    }
}

// Dispatch holds a shared lock. Successful removal drains in-flight calls.
pub struct Subscribers<T> {
    entries: RwLock<Vec<Subscription<T>>>,
    active: AtomicBool,
}
impl<T: Copy> Subscribers<T> {
    pub const fn new() -> Self {
        Self {
            entries: RwLock::new(Vec::new()),
            active: AtomicBool::new(false),
        }
    }

    pub(super) fn insert(&self, callback: T, module: Option<&'static Module>) -> i32 {
        let mut entries = self.entries.write().unwrap();
        if entries.len() >= 16 {
            return 0;
        }
        if let Some(owner) = module {
            owner.subscriptions.fetch_add(1, Ordering::AcqRel);
        }
        entries.push(Subscription {
            callback,
            module,
            keys: Default::default(),
            warning_us: 0.into(),
        });
        self.active.store(true, Ordering::Release);
        1
    }

    fn remove(&self, matches: impl Fn(&Subscription<T>) -> bool) -> i32 {
        if IN_CALLBACK.get() {
            return 0;
        }
        let mut entries = self.entries.write().unwrap();
        let before = entries.len();
        entries.retain(|entry| {
            if !matches(entry) { return true; }
            if let Some(owner) = entry.module
                && owner.subscriptions.fetch_sub(1, Ordering::AcqRel) == 1 {
                release_clock(owner.slot);
            }
            false
        });
        self.active.store(!entries.is_empty(), Ordering::Release);
        i32::from(before != entries.len())
    }

    fn register_address(&self, callback: T, address: usize) -> i32 {
        if IN_CALLBACK.get() {
            return 0;
        }
        if !*ENABLED {
            return self.insert(callback, None);
        }
        self.register_guarded(callback, address)
    }

    fn register_guarded(&self, callback: T, address: usize) -> i32 {
        #[cfg(all(windows, target_env = "msvc"))]
        let module_address = unsafe { xiaohu_callback_module(address) };
        #[cfg(not(all(windows, target_env = "msvc")))]
        let module_address = {
            let _ = address;
            0
        };
        if module_address == 0 {
            return 0;
        }

        // Module identities persist across unregister and quarantine.
        // Serialize registration only, so rejected registrations consume no slots.

        let _lock = REGISTER.lock().unwrap_or_else(|e| e.into_inner());
        if self.entries().len() >= 16 {
            return 0;
        }
        if !start_warning_thread() {
            return 0;
        }
        for (index, slot) in MODULES.iter().enumerate() {
            let module = slot.get_or_init(|| Module {
                address: module_address,
                slot: (index + 1) as u8,
                subscriptions: 0.into(),
                disabled: false.into(),
            });
            if module.address == module_address {
                return if module.disabled.load(Ordering::Acquire) {
                    0
                } else {
                    self.insert(callback, Some(module))
                };
            }
        }
        0
    }

    pub(super) fn entries(&self) -> RwLockReadGuard<'_, Vec<Subscription<T>>> {
        self.entries.read().unwrap()
    }

    fn log_warnings(&self, kind: &str) {
        for entry in self.entries().iter() {
            if let Ok(elapsed_us) =
                entry
                    .warning_us
                    .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |us| {
                        (us != 0 && us != u64::MAX).then_some(u64::MAX)
                    })
            {
                tracing::warn!(
                    kind,
                    module = %crate::guests::file_name_at(entry.module.unwrap().address),
                    elapsed_us,
                    "mod callback exceeded 2 ms budget"
                );
            }
        }
    }

    pub fn active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }
}

#[cfg(all(windows, target_env = "msvc"))]
unsafe extern "C" {
    fn xiaohu_callback_module(address: usize) -> usize;
    fn xiaohu_guard_present_v2(cb: PresentV2Fn, event: *const PresentV2) -> u32;
    fn xiaohu_guard_view(cb: PreViewFn, frame: u64, pose: *mut ViewPose, edited: *mut i32) -> u32;
    fn xiaohu_guard_update(cb: UpdateFn, id: u64, phase: u32, timestamp: u64) -> u32;
    fn xiaohu_guard_retired(cb: RetiredFn, frame: u64, success: i32) -> u32;
    fn xiaohu_guard_present(cb: PresentFn, event: *const Present) -> u32;
    fn xiaohu_guard_input(cb: InputFn, event: *const Input, consumed: *mut i32) -> u32;
    fn xiaohu_guard_audio(cb: AudioFn, event: *const Audio) -> u32;
    fn xiaohu_guard_submitted(cb: SubmittedFn, frame: u64, queue: *mut c_void) -> u32;
}

macro_rules! registration {
    ($cb:ty) => {
        impl Subscribers<$cb> {
            pub fn unregister(&self, address: usize) -> i32 {
                if IN_CALLBACK.get() { return 0; }
                let _registration = REGISTER.lock().unwrap();
                self.remove(|entry| entry.callback as usize == address)
            }
            pub fn register(&self, callback: Option<$cb>) -> i32 {
                callback.map_or(0, |f| self.register_address(f, f as usize))
            }
            /// Registration that Present admission samples (Present callbacks, and
            /// the lifecycle listeners that decide whether a frame takes a
            /// retirement ticket) completes only between frames. Callbacks cannot
            /// register at all, and on the Present thread one would wait on its own
            /// admission, so reentry is refused before the lock.
            pub fn register_between_frames(&self, callback: Option<$cb>) -> i32 {
                if IN_CALLBACK.get() { return 0; }
                let _present = PRESENT_REGISTRATION.write().unwrap();
                self.register(callback)
            }
        }
    };
}

registration!(PresentFn);
registration!(AudioFn);
registration!(SubmittedFn);
registration!(InputFn);
registration!(PresentV2Fn);
registration!(RetiredFn);
registration!(UpdateFn);
registration!(PreViewFn);

impl Subscribers<PreViewFn> {
    pub fn edited_pose(&self, frame: u64, native: ViewPose) -> Option<(ViewPose, bool)> {
        self.entries().iter().find_map(|entry| {
            let previous = WITHOUT_UI.replace(false);
            let mut pose = native;
            let edited = entry.call("pre-view", |f| {
                let mut value = native;
                (f(frame, &mut value), value)
            }, |f| {
                #[cfg(all(windows, target_env = "msvc"))]
                {
                    let mut result = 0;
                    let fault = unsafe { xiaohu_guard_view(f, frame, &mut pose, &mut result) };
                    (fault, (result, pose))
                }
                #[cfg(not(all(windows, target_env = "msvc")))]
                { let _ = f; unreachable!("guarded registration requires Windows MSVC") }
            });
            let hide = WITHOUT_UI.replace(previous);
            (edited.0 == 1).then_some((edited.1, hide))
        })
    }
}


#[test]
fn hud_request_belongs_only_to_an_accepted_view() {
    extern "C" fn decline(_: u64, _: *mut ViewPose) -> i32 {
        present_without_title_ui();
        0
    }
    extern "C" fn edit(frame: u64, _: *mut ViewPose) -> i32 {
        if frame == 1 { present_without_title_ui(); }
        1
    }
    let views = Subscribers::<PreViewFn>::new();
    views.insert(decline, None);
    let native = [0.0; 13];
    assert_eq!(views.edited_pose(1, native), None);
    views.insert(edit, None);
    assert_eq!(views.edited_pose(1, native), Some((native, true)));
    assert_eq!(views.edited_pose(2, native), Some((native, false)));
}

macro_rules! notify {
    ($cb:ty, $kind:literal, $guard:ident, $( $arg:ident: $ty:ty ),+) => {
        impl Subscribers<$cb> {
            pub fn dispatch(&self, $( $arg: $ty ),+) {
                if !self.active() { return; }
                for entry in self.entries().iter() {
                    entry.call($kind, |f| f($($arg),+), |f| {
                        #[cfg(all(windows, target_env = "msvc"))]
                        { (unsafe { $guard(f, $($arg),+) }, ()) }
                        #[cfg(not(all(windows, target_env = "msvc")))]
                        { let _ = f; unreachable!("guarded registration requires Windows MSVC") }
                    });
                }
            }
        }
    };
}

notify!(PresentV2Fn, "present v2", xiaohu_guard_present_v2, event: &PresentV2);
notify!(UpdateFn, "game update", xiaohu_guard_update, id: u64, phase: u32, timestamp: u64);
notify!(RetiredFn, "retired", xiaohu_guard_retired, frame: u64, success: i32);
notify!(PresentFn, "present", xiaohu_guard_present, event: &Present);
notify!(AudioFn, "audio", xiaohu_guard_audio, event: &Audio);
notify!(SubmittedFn, "submitted", xiaohu_guard_submitted, frame: u64, queue: *mut c_void);

impl Subscribers<PresentV2Fn> {
    pub fn upgrade(&self, callback: Option<PresentV2Fn>) -> i32 {
        if IN_CALLBACK.get() { return 0; }
        let Some(f) = callback else { return 0 };
        let _present = PRESENT_REGISTRATION.write().unwrap();
        if self.register(Some(f)) == 0 { return 0; }
        let owner = self.entries().iter().find(|e| e.callback as usize == f as usize).and_then(|e| e.module);
        if let Some(owner) = owner {
            let _registration = REGISTER.lock().unwrap();
            PRESENT.remove(|e| e.module.is_some_and(|m| m.slot == owner.slot));
        }
        1
    }
}
impl Subscribers<InputFn> {
    pub fn key_consumed(&self, key: u8) -> bool {
        if !self.active() {
            return false;
        }
        self.entries().iter().any(|entry| {
            let held = |vk: u8| {
                entry.keys[usize::from(vk / 64)].load(Ordering::Acquire) & (1 << (vk % 64)) != 0
            };
            entry.module.is_none_or(|m| !m.disabled.load(Ordering::Acquire))
                && (held(key) || (key == 0x10 && (held(0xa0) || held(0xa1))))
        })
    }
    pub fn clear_keys(&self) {
        for entry in self.entries().iter() {
            for word in &entry.keys { word.store(0, Ordering::Release); }
        }
    }
    pub fn dispatch(&self, event: &Input) -> bool {
        self.dispatch_key(event, None)
    }
    pub fn dispatch_key(&self, event: &Input, key: Option<(u8, bool)>) -> bool {
        let entries = self.entries();
        if let Some((vk, _)) = key {
            for entry in entries.iter() {
                entry.keys[usize::from(vk / 64)].fetch_and(!(1 << (vk % 64)), Ordering::AcqRel);
            }
        }
        entries.iter().any(|entry| {
            let consumed = entry.call(
                "input",
                |f| f(event),
                |f| {
                    #[cfg(all(windows, target_env = "msvc"))]
                    {
                        let mut consumed = 0;
                        let fault = unsafe { xiaohu_guard_input(f, event, &mut consumed) };
                        (fault, consumed)
                    }
                    #[cfg(not(all(windows, target_env = "msvc")))]
                    {
                        let _ = f;
                        unreachable!("guarded registration requires Windows MSVC")
                    }
                },
            ) != 0;
            if consumed && let Some((vk, true)) = key {
                entry.keys[usize::from(vk / 64)].fetch_or(1 << (vk % 64), Ordering::Release);
            }
            consumed
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn module() -> &'static Module {
        Box::leak(Box::new(Module {
            address: 1,
            slot: 1,
            subscriptions: 1.into(),
                disabled: false.into(),
        }))
    }

    #[test]
    fn disabled_guard_calls_directly_and_skips_timing() {
        let entry = Subscription {
            callback: 42,
            module: None,
            keys: Default::default(),
            warning_us: 0.into(),
        };
        assert_eq!(entry.call("test", |f| f, |_| unreachable!()), 42);
        assert_eq!(entry.warning_us.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn over_budget_return_warns_but_keeps_callback_available() {
        let registry = Subscribers::new();
        registry.insert(42, Some(module()));
        let entries = registry.entries();
        let entry = &entries[0];
        assert_eq!(
            entry.call(
                "test",
                |_| unreachable!(),
                |f| {
                    std::thread::sleep(Duration::from_millis(4));
                    (0, f)
                }
            ),
            42
        );
        assert!((2000..u64::MAX).contains(&entry.warning_us.load(Ordering::Relaxed)));
        registry.log_warnings("test");
        assert_eq!(entry.warning_us.load(Ordering::Relaxed), u64::MAX);
        assert_eq!(entry.call("test", |_| unreachable!(), |f| (0, f)), 42);
    }

    #[test]
    fn reported_panic_quarantines_siblings_and_preserves_other_modules() {
        let owner = module();
        let entry = |module| Subscription {
            callback: 7,
            module: Some(module),
            keys: Default::default(),
            warning_us: 0.into(),
        };
        assert_eq!(
            entry(owner).call(
                "present",
                |_| unreachable!(),
                |f| {
                    if std::panic::catch_unwind(|| panic!("fixture")).is_err() {
                        report_mod_callback_panic();
                    }
                    (0, f)
                }
            ),
            0
        );
        assert_eq!(
            entry(owner).call::<i32>("input", |_| unreachable!(), |_| unreachable!()),
            0
        );
        assert_eq!(
            entry(module()).call("input", |_| unreachable!(), |f| (0, f)),
            7
        );
    }

    #[test]
    fn quarantine_releases_only_its_own_clock_and_input() {
        // Synthetic slots beyond the production registry keep this test
        // independent of native fault fixtures running concurrently.
        let entry = |slot| Subscription {
            callback: (),
            module: Some(Box::leak(Box::new(Module {
                slot,
                address: 1,
                subscriptions: 1.into(),
                disabled: false.into(),
            })) as &'static Module),
            keys: Default::default(),
            warning_us: 0.into(),
        };
        static WORKERS: [OnceLock<Module>; 1] = [OnceLock::new()];
        let worker = WORKERS[0].get_or_init(|| Module {
            address: 42,
            slot: 199,
            subscriptions: 1.into(),
            disabled: false.into(),
        });
        let pause = || {
            std::thread::spawn(|| set_worker_clock(1, 0.0, 42, &WORKERS))
                .join()
                .unwrap()
        };
        assert!(pause());
        let fault = Subscription {
            callback: (),
            module: Some(worker),
            keys: Default::default(),
            warning_us: 0.into(),
        };
        fault.call("present", |_| unreachable!(), |_| (1, ()));
        assert_eq!(mod_clock_command(), 0);
        assert!(!pause());
        for mode in [1, 2, 3] {
            let bad = entry(200);
            bad.call(
                "present",
                |_| unreachable!(),
                |_| {
                    assert!(set_mod_clock(mode, 0.5));
                    assert_eq!(mod_clock_command() >> 32, u64::from(mode));
                    (1, ())
                },
            );
            assert_eq!(mod_clock_command(), 0);
        }
        let bad = entry(201);
        let healthy = entry(202);
        let consumed = bad.call(
            "input",
            |_| unreachable!(),
            |_| {
                assert!(set_mod_clock(1, 0.0));
                healthy.call(
                    "present",
                    |_| unreachable!(),
                    |_| {
                        assert!(set_mod_clock(2, 0.5));
                        (0, ())
                    },
                );
                bad.call(
                    "submitted",
                    |_| unreachable!(),
                    |_| {
                        report_mod_callback_panic();
                        (0, ())
                    },
                );
                // The outer callback was still executing when its sibling faulted.
                assert!(!set_mod_clock(1, 0.0));
                (0, 1)
            },
        );
        assert_eq!(consumed, 0);
        assert_eq!(
            mod_clock_command(),
            (2u64 << 32) | u64::from(0.5f32.to_bits())
        );
        reset_mod_clock();
    }

    #[cfg(all(windows, target_env = "msvc"))]
    #[test]
    fn native_worker_clock_uses_explicit_registered_module() {
        // Isolate the process-lifetime module registry and safety switch.
        const CHILD: &str = "XIAOHU_TEST_NATIVE_WORKER_CLOCK";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("native_worker_clock_uses_explicit_registered_module")
                .env(CHILD, "1")
                .env("XIAOHU_MOD_HOST_API", "1")
                .output().unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
            return;
        }
        type WorkerClock = extern "C" fn(u32, f32, usize) -> i32;
        unsafe extern "C" {
            safe fn xiaohu_test_tail_clock(clock: WorkerClock, owner: usize) -> i32;
            safe fn xiaohu_test_faulting_input(event: *const Input) -> i32;
        }
        extern "C" fn clock(mode: u32, value: f32, owner: usize) -> i32 {
            i32::from(set_mod_clock_from(mode as u8, value, owner))
        }
        let callback: InputFn = xiaohu_test_faulting_input;
        let address = callback as usize;
        let registry = Subscribers::<InputFn>::new();
        assert_eq!(xiaohu_test_tail_clock(clock, address), 0);
        assert_eq!(registry.register(Some(callback)), 1);
        std::thread::spawn(move || {
            assert_eq!(xiaohu_test_tail_clock(clock, 0), 0);
            assert_eq!(xiaohu_test_tail_clock(clock, address), 1);
        }).join().unwrap();
        assert_eq!(mod_clock_command() >> 32, 1);
        let entries = registry.entries();
        let entry = entries.first().unwrap();
        entry.call("input", |_| unreachable!(), |_| (1, ()));
        assert_eq!(mod_clock_command(), 0);
        assert_eq!(xiaohu_test_tail_clock(clock, address), 0);
    }

    #[cfg(all(windows, target_env = "msvc"))]
    #[test]
    fn native_input_fault_falls_through_to_healthy_mod() {
        unsafe extern "C" {
            safe fn xiaohu_test_faulting_input(event: *const Input) -> i32;
        }
        extern "C" fn consume(_: *const Input) -> i32 {
            1
        }
        let registry = Subscribers::<InputFn>::new();
        let sibling = Subscribers::<SubmittedFn>::new();
        static SIBLING_RAN: AtomicBool = AtomicBool::new(false);
        extern "C" fn on_submitted(_: u64, _: *mut c_void) {
            SIBLING_RAN.store(true, Ordering::Relaxed);
        }
        let fault: InputFn = xiaohu_test_faulting_input;
        let submitted: SubmittedFn = on_submitted;
        assert_eq!(registry.register_guarded(fault, fault as usize), 1);
        assert_eq!(sibling.register_guarded(submitted, submitted as usize), 1);
        let healthy = module();
        registry.insert(consume, Some(healthy));
        let event = Input {
            kind: 1,
            message: 0,
            hwnd: 0,
            wparam: 0,
            lparam: 0,
            pad: std::ptr::null(),
        };
        assert!(registry.dispatch(&event));
        sibling.dispatch(0, std::ptr::null_mut());
        assert!(!SIBLING_RAN.load(Ordering::Relaxed));
        assert_eq!(sibling.register_guarded(submitted, submitted as usize), 0);
        assert!(!healthy.disabled.load(Ordering::Acquire));
        assert!(registry.dispatch(&event));
        assert_ne!(
            unsafe { xiaohu_callback_module(consume as InputFn as usize) },
            0
        );
    }
}
