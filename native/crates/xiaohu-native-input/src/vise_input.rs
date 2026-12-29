//! Optional menu-open gate for VISE (`vise-menu.asi`, menu extension ABI 1.1+).
//!
//! Disabled by default so Native users without VISE pay a single atomic load per frame
//! with zero OS calls, zero loader locks, and zero allocations. When VISE is bootstrapped
//! by `xiaohu-native-pc`, this module queries `vise-menu.asi`'s `is_menu_open()` callback
//! while holding a short-lived module reference so plugin reload and unload stay safe.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleExW, GetProcAddress};

/// UTF-16 null-terminated module name for `vise-menu.asi` (zero runtime allocation).
const MENU_MODULE_W: &[u16] = &[
    b'v' as u16,
    b'i' as u16,
    b's' as u16,
    b'e' as u16,
    b'-' as u16,
    b'm' as u16,
    b'e' as u16,
    b'n' as u16,
    b'u' as u16,
    b'.' as u16,
    b'a' as u16,
    b's' as u16,
    b'i' as u16,
    0,
];

/// Re-probe cadence while `vise-menu.asi` is not loaded (avoids loader-lock traffic every frame).
const MISSING_PROBE_INTERVAL: Duration = Duration::from_millis(500);

/// Expected major version and minimum minor version of `vise_menu_ext_v1` (`is_menu_open`
/// was appended in menu extension ABI 1.1).
const MENU_EXT_ABI_MAJOR: u16 = 1;
const MENU_EXT_ABI_MIN_MINOR: u16 = 1;

static ENABLED: AtomicBool = AtomicBool::new(false);
static OPEN: AtomicBool = AtomicBool::new(false);

type IsMenuOpenFn = unsafe extern "C" fn() -> i32;
type GetMenuExtFn = unsafe extern "C" fn() -> *const ViseMenuExtV1_1;

/// Prefix of the append-only C11 `vise_menu_ext_v1` table covering ABI 1.1.
#[repr(C)]
struct ViseMenuExtV1_1 {
    size: u32,
    abi_major: u16,
    abi_minor: u16,
    v1_0_callbacks: [usize; 6],
    is_menu_open: Option<IsMenuOpenFn>,
}

const _: () = {
    assert!(std::mem::offset_of!(ViseMenuExtV1_1, abi_major) == 4);
    assert!(std::mem::offset_of!(ViseMenuExtV1_1, abi_minor) == 6);
    assert!(std::mem::offset_of!(ViseMenuExtV1_1, is_menu_open) == 56);
    assert!(size_of::<ViseMenuExtV1_1>() == 64);
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AbiError {
    NullTable,
    SizeTooSmall { reported: u32, required: usize },
    UnsupportedMajor { reported: u16 },
    UnsupportedMinor { reported: u16 },
    MissingCallback,
}

#[derive(Default)]
struct Cache {
    /// Base address of the currently resolved `vise-menu.asi` generation (0 if none).
    module_base: usize,
    /// Cached `is_menu_open` callback for `module_base` (`None` if ABI unsupported).
    query: Option<IsMenuOpenFn>,
    /// Module base for which an ABI warning was already emitted (log once per load).
    warned_base: usize,
    /// Earliest instant to probe again after `vise-menu.asi` was observed absent.
    next_probe: Option<Instant>,
}

static CACHE: Mutex<Cache> = Mutex::new(Cache {
    module_base: 0,
    query: None,
    warned_base: 0,
    next_probe: None,
});

/// Enables or disables per-frame polling of the VISE menu extension.
pub fn set_enabled(on: bool) {
    ENABLED.store(on, Relaxed);
    if !on {
        reset_state();
    }
}

/// Clears cached handles and restores normal gameplay input on shutdown.
pub(crate) fn shut_down() {
    set_enabled(false);
}

/// Whether the VISE menu currently owns gameplay input.
pub(crate) fn active() -> bool {
    OPEN.load(Relaxed)
}

fn reset_state() {
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    *cache = Cache::default();
    let _ = update_open(false);
}

fn update_open(open: bool) -> bool {
    if OPEN.swap(open, Relaxed) != open {
        tracing::info!("vise: menu gameplay input blocked={open}");
    }
    open
}

/// Validates the advertised `vise_menu_ext_v1` header and extracts `is_menu_open`.
///
/// # Safety
/// If `api` is non-null, it must point to a valid, readable `vise_menu_ext_v1` table
/// whose `size` field accurately describes its initialized byte length.
unsafe fn validate_menu_ext(api: *const ViseMenuExtV1_1) -> Result<IsMenuOpenFn, AbiError> {
    if api.is_null() {
        return Err(AbiError::NullTable);
    }
    // SAFETY: `size`, `abi_major`, and `abi_minor` occupy the first 8 bytes of every v1 table.
    let (size, major, minor) = unsafe {
        let base = api.cast::<u8>();
        let size = base.cast::<u32>().read_unaligned();
        let major = base.add(4).cast::<u16>().read_unaligned();
        let minor = base.add(6).cast::<u16>().read_unaligned();
        (size, major, minor)
    };
    if major != MENU_EXT_ABI_MAJOR {
        return Err(AbiError::UnsupportedMajor { reported: major });
    }
    if minor < MENU_EXT_ABI_MIN_MINOR {
        return Err(AbiError::UnsupportedMinor { reported: minor });
    }
    let required = size_of::<ViseMenuExtV1_1>();
    if (size as usize) < required {
        return Err(AbiError::SizeTooSmall {
            reported: size,
            required,
        });
    }
    // SAFETY: `size >= size_of::<ViseMenuExtV1_1>()` guarantees `is_menu_open` is in bounds.
    let query = unsafe { (*api).is_menu_open };
    query.ok_or(AbiError::MissingCallback)
}

/// Resolves and validates `vise_menu_get_ext_v1` on a pinned `vise-menu.asi` module.
///
/// # Safety
/// `module` must be a valid pinned `HMODULE` for `vise-menu.asi`.
unsafe fn resolve_query(module: HMODULE) -> Result<IsMenuOpenFn, AbiError> {
    // SAFETY: `module` is pinned by the caller; symbol name is NUL-terminated.
    let symbol = unsafe { GetProcAddress(module, c"vise_menu_get_ext_v1".as_ptr().cast()) };
    let Some(symbol) = symbol else {
        return Err(AbiError::NullTable);
    };
    // SAFETY: `vise_menu_get_ext_v1` returns `const vise_menu_ext_v1*`.
    let get_ext: GetMenuExtFn =
        unsafe { std::mem::transmute::<*const c_void, GetMenuExtFn>(symbol as *const c_void) };
    let api = unsafe { get_ext() };
    // SAFETY: `api` comes directly from the pinned `vise-menu.asi` module.
    unsafe { validate_menu_ext(api) }
}

/// Refreshes whether the VISE menu is currently open. Called once per frame before
/// Xiaohu routes controller and keyboard input.
pub(crate) fn refresh() -> bool {
    if !ENABLED.load(Relaxed) {
        return false;
    }
    let now = Instant::now();
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    if cache.module_base == 0 && cache.next_probe.is_some_and(|at| now < at) {
        return update_open(false);
    }

    let mut module: HMODULE = std::ptr::null_mut();
    // SAFETY: Passing flags = 0 increments the module refcount so `vise-menu.asi`
    // cannot be unmapped while we inspect or invoke `is_menu_open`; released below.
    let found = unsafe { GetModuleHandleExW(0, MENU_MODULE_W.as_ptr(), &mut module) } != 0
        && !module.is_null();

    if !found {
        if cache.module_base != 0 {
            tracing::debug!("vise: vise-menu.asi unloaded; restoring normal gameplay input");
        }
        cache.module_base = 0;
        cache.query = None;
        cache.warned_base = 0;
        cache.next_probe = Some(now + MISSING_PROBE_INTERVAL);
        return update_open(false);
    }

    let base = module as usize;
    cache.next_probe = None;
    if cache.module_base != base {
        cache.module_base = base;
        // SAFETY: `module` is pinned until `FreeLibrary` below.
        match unsafe { resolve_query(module) } {
            Ok(query) => {
                cache.query = Some(query);
                cache.warned_base = 0;
            }
            Err(err) => {
                cache.query = None;
                if cache.warned_base != base {
                    cache.warned_base = base;
                    tracing::warn!(
                        "vise: vise-menu.asi menu extension ABI unsupported ({err:?}); gameplay input suppression disabled"
                    );
                }
            }
        }
    }

    let open = cache.query.is_some_and(|query| {
        // SAFETY: `module` is still pinned by `GetModuleHandleExW` and `query` is
        // documented thread-safe in `vise_menu_ext_v1`.
        unsafe { query() != 0 }
    });

    // SAFETY: Pairs with the successful `GetModuleHandleExW(0, ...)` above so VISE
    // can still unload or hot-reload `vise-menu.asi` cleanly.
    unsafe { FreeLibrary(module) };

    update_open(open)
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "C" fn always_open() -> i32 {
        1
    }

    unsafe extern "C" fn always_closed() -> i32 {
        0
    }

    #[test]
    fn disabled_mode_returns_false_without_side_effects() {
        set_enabled(false);
        assert!(!active());
        assert!(!refresh());
        assert!(!active());
    }

    #[test]
    fn abi_validation_accepts_v1_1_and_append_only_v1_2_tables() {
        let v1_1 = ViseMenuExtV1_1 {
            size: size_of::<ViseMenuExtV1_1>() as u32,
            abi_major: 1,
            abi_minor: 1,
            v1_0_callbacks: [0; 6],
            is_menu_open: Some(always_open),
        };
        // SAFETY: valid stack table.
        let query = unsafe { validate_menu_ext(&raw const v1_1) }.expect("ABI 1.1 accepted");
        assert_eq!(unsafe { query() }, 1);

        let v1_2 = ViseMenuExtV1_1 {
            size: (size_of::<ViseMenuExtV1_1>() + 80) as u32,
            abi_major: 1,
            abi_minor: 2,
            v1_0_callbacks: [0; 6],
            is_menu_open: Some(always_closed),
        };
        // SAFETY: valid stack table; `validate_menu_ext` only reads the v1.1 prefix.
        let query = unsafe { validate_menu_ext(&raw const v1_2) }.expect("ABI 1.2 accepted");
        assert_eq!(unsafe { query() }, 0);
    }

    #[test]
    fn abi_validation_rejects_null_short_and_unsupported_versions() {
        // SAFETY: null pointer is handled explicitly.
        assert_eq!(
            unsafe { validate_menu_ext(std::ptr::null()) },
            Err(AbiError::NullTable)
        );

        let wrong_major = ViseMenuExtV1_1 {
            size: size_of::<ViseMenuExtV1_1>() as u32,
            abi_major: 2,
            abi_minor: 1,
            v1_0_callbacks: [0; 6],
            is_menu_open: Some(always_open),
        };
        assert_eq!(
            unsafe { validate_menu_ext(&raw const wrong_major) },
            Err(AbiError::UnsupportedMajor { reported: 2 })
        );

        let old_minor = ViseMenuExtV1_1 {
            size: size_of::<ViseMenuExtV1_1>() as u32,
            abi_major: 1,
            abi_minor: 0,
            v1_0_callbacks: [0; 6],
            is_menu_open: Some(always_open),
        };
        assert_eq!(
            unsafe { validate_menu_ext(&raw const old_minor) },
            Err(AbiError::UnsupportedMinor { reported: 0 })
        );

        let too_small = ViseMenuExtV1_1 {
            size: 56,
            abi_major: 1,
            abi_minor: 1,
            v1_0_callbacks: [0; 6],
            is_menu_open: Some(always_open),
        };
        assert_eq!(
            unsafe { validate_menu_ext(&raw const too_small) },
            Err(AbiError::SizeTooSmall {
                reported: 56,
                required: 64
            })
        );

        let missing_fn = ViseMenuExtV1_1 {
            size: size_of::<ViseMenuExtV1_1>() as u32,
            abi_major: 1,
            abi_minor: 1,
            v1_0_callbacks: [0; 6],
            is_menu_open: None,
        };
        assert_eq!(
            unsafe { validate_menu_ext(&raw const missing_fn) },
            Err(AbiError::MissingCallback)
        );
    }

    #[test]
    fn missing_plugin_restores_open_state_to_false() {
        update_open(true);
        assert!(active());
        set_enabled(true);
        // `vise-menu.asi` is not loaded in the test runner process.
        assert!(!refresh());
        assert!(!active());
        shut_down();
        assert!(!active());
    }
}
