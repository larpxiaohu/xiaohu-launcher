//! Exact rational monitor refresh-rate lookup via Windows `QueryDisplayConfig`.
//!
//! Cached by `(hwnd, revision)` where `revision` bumps whenever the presented
//! window receives `WM_DISPLAYCHANGE`, `WM_DPICHANGED`, or `WM_WINDOWPOSCHANGED`,
//! so steady-state frames incur zero Win32 display queries.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, PoisonError};

/// Exact rational display refresh rate (`num / den` Hz, e.g. `60_000 / 1001`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RefreshRate {
    pub num: u32,
    pub den: u32,
}

impl RefreshRate {
    #[cfg(test)]
    pub(crate) const fn hz(hz: u32) -> Self {
        Self { num: hz, den: 1 }
    }
}

static DISPLAY_REVISION: AtomicU64 = AtomicU64::new(0);

/// Invalidates the cached monitor refresh rate after a display mode, DPI, or
/// window position change on the presented window.
pub(crate) fn display_changed() {
    DISPLAY_REVISION.fetch_add(1, Relaxed);
}

/// Returns the active display's exact rational refresh rate for `hwnd`, cached
/// until `hwnd` or [`DISPLAY_REVISION`] changes.
pub(crate) fn monitor_refresh(hwnd: usize) -> Option<RefreshRate> {
    static CACHE: Mutex<Option<((usize, u64), Option<RefreshRate>)>> = Mutex::new(None);
    let key = (hwnd, DISPLAY_REVISION.load(Relaxed));
    let mut guard = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((cached_key, cached_rate)) = *guard
        && cached_key == key
    {
        return cached_rate;
    }
    let rate = monitor_device_name(hwnd).and_then(|dev| query_display_config_rate(&dev));
    *guard = Some((key, rate));
    rate
}

/// The rate of the main screen in whole Hz, before there is a window; 0 where Windows
/// does not say (it answers 0 or 1 for "the screen's own").
pub fn main_screen_hz() -> u32 {
    use windows::Win32::Graphics::Gdi::{GetDC, GetDeviceCaps, ReleaseDC, VREFRESH};
    // SAFETY: the screen's device context, asked one thing and given back.
    let hz = unsafe {
        let screen = GetDC(None);
        let hz = GetDeviceCaps(Some(screen), VREFRESH);
        ReleaseDC(None, screen);
        hz
    };
    u32::try_from(hz).ok().filter(|&hz| hz > 1).unwrap_or(0)
}

/// The rate in whole Hz of the screen the game's window is on (59.94 is 60), before
/// there is a window that of the main screen; 0 where Windows does not say.
pub fn shown_screen_hz() -> u32 {
    let rate = crate::host::shown_window().and_then(|hwnd| monitor_refresh(hwnd.0 as usize));
    rate.map_or_else(main_screen_hz, whole_hz)
}

fn whole_hz(rate: RefreshRate) -> u32 {
    let (num, den) = (u64::from(rate.num), u64::from(rate.den.max(1)));
    u32::try_from((num + den / 2) / den).unwrap_or(0)
}

fn monitor_device_name(hwnd: usize) -> Option<[u16; 32]> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MONITORINFOEXW, MonitorFromWindow,
    };
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: `MONITORINFOEXW` begins with `MONITORINFO` and `cbSize` names the full struct.
    let ok = unsafe {
        GetMonitorInfoW(
            MonitorFromWindow(HWND(hwnd as *mut _), MONITOR_DEFAULTTONEAREST),
            std::ptr::from_mut(&mut info).cast::<MONITORINFO>(),
        )
    };
    ok.as_bool().then_some(info.szDevice)
}

fn trim_nul(buf: &[u16; 32]) -> &[u16] {
    let len = buf.iter().position(|&ch| ch == 0).unwrap_or(buf.len());
    &buf[..len]
}

fn device_names_equal(lhs: &[u16; 32], rhs: &[u16; 32]) -> bool {
    let a = trim_nul(lhs);
    let b = trim_nul(rhs);
    a.len() == b.len()
        && a.iter().zip(b).all(|(&x, &y)| {
            char::from_u32(u32::from(x)).map(|c| c.to_ascii_lowercase())
                == char::from_u32(u32::from(y)).map(|c| c.to_ascii_lowercase())
        })
}

fn validate_rational(num: u32, den: u32) -> Option<RefreshRate> {
    (num != 0 && den != 0 && num / den > 1).then_some(RefreshRate { num, den })
}

fn query_display_config_rate(device: &[u16; 32]) -> Option<RefreshRate> {
    let r = active_path(device)?.targetInfo.refreshRate;
    validate_rational(r.Numerator, r.Denominator)
}

/// The adapter the monitor of `hwnd` hangs on, by the display configuration; cached as
/// [`monitor_refresh`] is.
pub(crate) fn monitor_adapter(hwnd: usize) -> Option<windows::Win32::Foundation::LUID> {
    type Known = ((usize, u64), Option<windows::Win32::Foundation::LUID>);
    static CACHE: Mutex<Option<Known>> = Mutex::new(None);
    let key = (hwnd, DISPLAY_REVISION.load(Relaxed));
    let mut guard = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((cached_key, adapter)) = *guard
        && cached_key == key
    {
        return adapter;
    }
    let adapter = monitor_device_name(hwnd).and_then(|dev| active_path(&dev)).map(|p| p.sourceInfo.adapterId);
    *guard = Some((key, adapter));
    adapter
}

/// The active display path whose source is the GDI device `device`.
fn active_path(device: &[u16; 32]) -> Option<windows::Win32::Devices::Display::DISPLAYCONFIG_PATH_INFO> {
    use windows::Win32::Devices::Display::{
        DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_HEADER,
        DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SOURCE_DEVICE_NAME,
        DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS,
        QueryDisplayConfig,
    };
    let mut path_count = 0u32;
    let mut mode_count = 0u32;
    // SAFETY: buffer lengths are queried from Windows with identical flags, and
    // a concurrent display topology change returns an error instead of partial data.
    unsafe {
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count)
            .is_err()
        {
            return None;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
        if QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut path_count,
            paths.as_mut_ptr(),
            &mut mode_count,
            modes.as_mut_ptr(),
            None,
        )
        .is_err()
        {
            return None;
        }
        paths.truncate(path_count as usize);
        paths.into_iter().find(|path| {
            let mut src_name = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                    size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                    adapterId: path.sourceInfo.adapterId,
                    id: path.sourceInfo.id,
                },
                ..Default::default()
            };
            DisplayConfigGetDeviceInfo((&raw mut src_name).cast()) == 0
                && device_names_equal(&src_name.viewGdiDeviceName, device)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_name_matching_is_case_insensitive_and_validates_rationals() {
        let mut a = [0u16; 32];
        let mut b = [0u16; 32];
        for (i, ch) in r"\\.\DISPLAY1".encode_utf16().enumerate() {
            a[i] = ch;
        }
        for (i, ch) in r"\\.\display1".encode_utf16().enumerate() {
            b[i] = ch;
        }
        assert!(device_names_equal(&a, &b));
        b[11] = u16::from(b'2');
        assert!(!device_names_equal(&a, &b));
        assert_eq!(
            validate_rational(60_000, 1001),
            Some(RefreshRate { num: 60_000, den: 1001 })
        );
        assert_eq!(validate_rational(0, 1), None);
        assert_eq!(validate_rational(60, 0), None);
        assert_eq!(validate_rational(1, 1), None);
    }
}
