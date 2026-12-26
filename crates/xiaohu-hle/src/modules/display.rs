//! The display and what the system shell does for a title: HDR mode, screen
//! timeout deferrals, launching URIs, screenshots.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::{c_char, c_void};

use super::xgameruntime::{
    Guid, HRESULT, Interface, Methods, NOT_SUPPORTED, Object, add_ref, missing, put, text,
};

/// HDR mode; asked for with this interface id since 2020.
pub const HDR_PROVIDER: Guid = Guid::new(
    0x03f0_fe74,
    0xfdd9,
    0x4e5c,
    [0xb6, 0x30, 0xf9, 0x33, 0x9c, 0x47, 0xac, 0xc5],
);
pub const HDR_IID: Guid = Guid::new(
    0x35f0_7670,
    0x706e,
    0x4bfb,
    [0x94, 0x76, 0x09, 0x07, 0x98, 0xc5, 0xeb, 0xf3],
);
/// Launching URIs and screen timeout deferrals; the interface id is the
/// provider's.
pub const SHELL: Guid = Guid::new(
    0x1b33_9674,
    0x328d,
    0x4283,
    [0xa2, 0x00, 0x31, 0x71, 0xf1, 0x8d, 0x36, 0x39],
);
/// Screenshots and clips.
pub const CAPTURE_PROVIDER: Guid = Guid::new(
    0xa4f1_aee2,
    0x4bf1,
    0x4485,
    [0xb0, 0x08, 0xa7, 0xc2, 0x6d, 0x52, 0xac, 0x27],
);
/// As the title (2026) asks for it; it calls 0x28 (take a
/// screenshot) with the public API's arguments.
pub const CAPTURE_IID_2026: Guid = Guid::new(
    0x22e6_72d7,
    0xb4e3,
    0x406c,
    [0xbd, 0x50, 0x8f, 0x0d, 0x25, 0x23, 0x6f, 0x9e],
);

pub static HDR_OBJECT: Object = Object::new("hdr", &HDR_VTABLE);
pub static SHELL_OBJECT: Object = Object::new("shell", &SHELL_VTABLE);
pub static CAPTURE_OBJECT: Object = Object::new("capture", &CAPTURE_VTABLE);

pub const INTERFACES: &[Interface] = &[
    (HDR_PROVIDER, HDR_IID, &HDR_OBJECT),
    (SHELL, SHELL, &SHELL_OBJECT),
    (CAPTURE_PROVIDER, CAPTURE_IID_2026, &CAPTURE_OBJECT),
];

type This = *const Object;

/// 1: enabled (HDR10 when `XIAOHU_HDR=1` and the display is in HDR), 2: disabled (SDR).
extern "system" fn try_enable_hdr(_: This, preference: u32, info: *mut c_void) -> u32 {
    if let Some([min, max, max_full]) = xiaohu_gpu::hdr::display_info() {
        if !info.is_null() {
            // XDisplayHdrModeInfo: { f32 minToneMapLuminance, maxToneMapLuminance, maxFullFrameToneMapLuminance }
            // SAFETY: title-provided out struct of 3 f32s.
            unsafe {
                let out = info.cast::<[f32; 3]>();
                out.write([min, max, max_full]);
            }
        }
        tracing::info!(preference, min, max, max_full, "HDR mode: enabled (HDR10)");
        return 1;
    }
    tracing::debug!(preference, "HDR mode: disabled (SDR presentation)");
    2
}

/// Nothing launches URIs for the title: no store, browser or console app
/// exists here, and the console's are online services.
extern "system" fn launch_uri(_: This, _user: *const c_void, uri: *const c_char) -> HRESULT {
    tracing::debug!(uri = text(uri).unwrap_or_default(), "URI: not launched");
    NOT_SUPPORTED
}

/// A deferral keeps the host display on, as on the console, through a
/// power request; the handle is that request.
extern "system" fn acquire_deferral(_: This, out: *mut *mut c_void) -> HRESULT {
    use windows_sys::Win32::System::Power::{
        PowerCreateRequest, PowerRequestDisplayRequired, PowerSetRequest,
    };
    use windows_sys::Win32::System::Threading::{
        POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT,
    };
    if out.is_null() {
        return super::xasync::E_INVALIDARG;
    }
    let mut reason: Vec<u16> = "Title display deferral\0".encode_utf16().collect();
    let mut context = REASON_CONTEXT {
        Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
        ..Default::default()
    };
    context.Reason.SimpleReasonString = reason.as_mut_ptr();
    // SAFETY: a valid context; the string is copied by the call.
    let request = unsafe { PowerCreateRequest(&context) };
    if request as isize == -1 {
        return last_error();
    }
    // SAFETY: the request we just created.
    if unsafe { PowerSetRequest(request, PowerRequestDisplayRequired) } == 0 {
        let hr = last_error();
        // SAFETY: as above; not handed out.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(request) };
        return hr;
    }
    put(out, request)
}

extern "system" fn close_deferral(_: This, handle: *mut c_void) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Power::{PowerClearRequest, PowerRequestDisplayRequired};
    if !handle.is_null() {
        // SAFETY: a request from `acquire_deferral`.
        unsafe {
            PowerClearRequest(handle, PowerRequestDisplayRequired);
            CloseHandle(handle);
        }
    }
}

fn last_error() -> HRESULT {
    // SAFETY: no preconditions.
    let code = unsafe { windows_sys::Win32::Foundation::GetLastError() };
    (0x8007_0000 | (code & 0xffff)) as i32
}

/// `APPCAPTURE_MAX_LOCALID_LENGTH` from the GDK capture header.
const MAX_SCREENSHOT_LOCAL_ID: usize = 250;
/// `XAppCaptureScreenshotFormatFlag::SDR`.
const SCREENSHOT_FORMAT_SDR: u16 = 1;
/// Subfolder under the user's Pictures known folder where Photo Mode pictures go.
const SCREENSHOT_SUBFOLDER: &str = "Grand Theft Auto VI";

/// Matches `XAppCaptureTakeScreenshotResult`: 250-byte NUL-terminated local ID
/// followed by a `u16` `XAppCaptureScreenshotFormatFlag` bitmask (252 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TakeScreenshotResult {
    local_id: [u8; MAX_SCREENSHOT_LOCAL_ID],
    available_formats: u16,
}

const _: () = {
    assert!(std::mem::size_of::<TakeScreenshotResult>() == 252);
    assert!(std::mem::align_of::<TakeScreenshotResult>() == 2);
    assert!(std::mem::offset_of!(TakeScreenshotResult, local_id) == 0);
    assert!(std::mem::offset_of!(TakeScreenshotResult, available_formats) == 250);
};

impl TakeScreenshotResult {
    fn new(id: &str, available_formats: u16) -> Self {
        let mut local_id = [0u8; MAX_SCREENSHOT_LOCAL_ID];
        let bytes = id.as_bytes();
        let copy_len = bytes.len().min(MAX_SCREENSHOT_LOCAL_ID - 1);
        local_id[..copy_len].copy_from_slice(&bytes[..copy_len]);
        Self {
            local_id,
            available_formats,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LocalTimestamp {
    pub(crate) year: u16,
    pub(crate) month: u16,
    pub(crate) day: u16,
    pub(crate) hour: u16,
    pub(crate) minute: u16,
    pub(crate) second: u16,
}

impl LocalTimestamp {
    pub(crate) fn now() -> Self {
        let mut st = windows_sys::Win32::Foundation::SYSTEMTIME::default();
        // SAFETY: `st` is valid writable storage for `GetLocalTime`.
        unsafe {
            windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut st);
        }
        Self::from_system(&st)
    }

    /// The local time of a file's date; `None` for one Windows cannot express.
    pub(crate) fn of(time: std::time::SystemTime) -> Option<Self> {
        use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
        use windows_sys::Win32::Storage::FileSystem::FileTimeToLocalFileTime;
        use windows_sys::Win32::System::Time::FileTimeToSystemTime;

        /// 100 ns steps from 1601 to 1970.
        const TO_1970: u64 = 116_444_736_000_000_000;
        let since = time.duration_since(std::time::UNIX_EPOCH).ok()?;
        let steps = u64::try_from(since.as_nanos() / 100).ok()?.checked_add(TO_1970)?;
        let utc = FILETIME { dwLowDateTime: steps as u32, dwHighDateTime: (steps >> 32) as u32 };
        let (mut local, mut st) = (FILETIME::default(), SYSTEMTIME::default());
        // SAFETY: valid storage for both calls.
        let known = unsafe { FileTimeToLocalFileTime(&utc, &mut local) != 0 && FileTimeToSystemTime(&local, &mut st) != 0 };
        known.then(|| Self::from_system(&st))
    }

    fn from_system(st: &windows_sys::Win32::Foundation::SYSTEMTIME) -> Self {
        Self {
            year: st.wYear,
            month: st.wMonth,
            day: st.wDay,
            hour: st.wHour,
            minute: st.wMinute,
            second: st.wSecond,
        }
    }

    pub(crate) fn format_stem(self) -> String {
        format!(
            "{:04}-{:02}-{:02}_{:02}-{:02}-{:02}",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }
}

/// Resolves the user's Pictures folder through the Windows Known Folder API.
fn known_pictures_dir() -> Option<std::path::PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_Pictures, KF_FLAG_DEFAULT, SHGetKnownFolderPath};

    // SAFETY: `FOLDERID_Pictures` is a valid known-folder GUID; the allocated
    // UTF-16 buffer returned on success is freed with `CoTaskMemFree`.
    unsafe {
        let raw = SHGetKnownFolderPath(&FOLDERID_Pictures, KF_FLAG_DEFAULT, None).ok()?;
        let os = OsString::from_wide(raw.as_wide());
        CoTaskMemFree(Some(raw.0.cast()));
        (!os.is_empty()).then(|| std::path::PathBuf::from(os))
    }
}

fn screenshot_dir(pictures_root: &std::path::Path) -> std::path::PathBuf {
    pictures_root.join(SCREENSHOT_SUBFOLDER)
}

/// Where the player's pictures of this title go. Need not be there yet.
pub(crate) fn picture_dir() -> Option<std::path::PathBuf> {
    known_pictures_dir().map(|pictures| screenshot_dir(&pictures))
}

/// Ensures `<pictures_root>\Grand Theft Auto VI` exists and reserves a unique
/// `<yyyy-MM-dd_HH-mm-ss>.png` destination (appending `_1`, `_2`, ... only on
/// same-second collisions so rapid captures never overwrite one another).
fn reserve_screenshot_target_in(
    recent: &mut Option<(String, u32)>,
    pictures_root: &std::path::Path,
    timestamp: LocalTimestamp,
) -> std::io::Result<(String, std::path::PathBuf)> {
    let dir = screenshot_dir(pictures_root);
    std::fs::create_dir_all(&dir)?;

    let base = timestamp.format_stem();
    let mut suffix = match recent.as_ref() {
        Some((last_base, next_n)) if *last_base == base => *next_n,
        _ => 0,
    };
    loop {
        let stem = if suffix == 0 {
            base.clone()
        } else {
            format!("{base}_{suffix}")
        };
        let candidate = dir.join(format!("{stem}.png"));
        if !candidate.exists() {
            *recent = Some((base, suffix.saturating_add(1)));
            return Ok((stem, candidate));
        }
        suffix = suffix.saturating_add(1);
    }
}

fn next_screenshot_target() -> Option<(String, std::path::PathBuf)> {
    static RECENT: std::sync::Mutex<Option<(String, u32)>> = std::sync::Mutex::new(None);
    let pictures = known_pictures_dir()?;
    let mut recent = RECENT.lock().unwrap_or_else(|e| e.into_inner());
    match reserve_screenshot_target_in(&mut recent, &pictures, LocalTimestamp::now()) {
        Ok(target) => Some(target),
        Err(e) => {
            tracing::warn!(error = %e, pictures = %pictures.display(), "screenshot: could not create folder");
            None
        }
    }
}

fn take_screenshot_impl(
    result: *mut TakeScreenshotResult,
    hdr_active: bool,
    resolve_target: impl FnOnce() -> Option<(String, std::path::PathBuf)>,
    enqueue: impl FnOnce(std::path::PathBuf),
) -> HRESULT {
    if result.is_null() {
        return super::xasync::E_INVALIDARG;
    }
    let Some((local_id, path)) = resolve_target() else {
        tracing::warn!("screenshot: not taken; Pictures folder unavailable");
        return NOT_SUPPORTED;
    };
    tracing::info!(
        path = %path.display(),
        hdr_active,
        "screenshot: scheduled next presented frame"
    );
    enqueue(path);
    put(
        result,
        TakeScreenshotResult::new(&local_id, SCREENSHOT_FORMAT_SDR),
    )
}

/// Queues the next presented frame (8-bit SDR, 10-bit SDR/HDR10 PQ, or scRGB
/// f16 tonemapped to sRGB) to be saved as a full-size PNG (excluding our
/// overlay) and returns immediately so the presenting thread cannot deadlock.
/// Read-back streams remain unimplemented (`missing`).
extern "system" fn take_screenshot(
    _: This,
    _user: *const c_void,
    result: *mut c_void,
) -> HRESULT {
    take_screenshot_impl(
        result.cast::<TakeScreenshotResult>(),
        xiaohu_gpu::hdr::hdr_active(),
        next_screenshot_target,
        xiaohu_gpu::capture::request_screenshot,
    )
}

static HDR_VTABLE: Methods<5> = Methods([
    missing::<0> as *const (),
    add_ref as *const (),
    add_ref as *const (),
    missing::<3> as *const (),
    try_enable_hdr as *const (), // 0x20
]);

static SHELL_VTABLE: Methods<6> = Methods([
    missing::<0> as *const (),
    add_ref as *const (),
    add_ref as *const (),
    launch_uri as *const (),       // 0x18
    acquire_deferral as *const (), // 0x20
    close_deferral as *const (),   // 0x28
]);

static CAPTURE_VTABLE: Methods<18> = Methods([
    missing::<0> as *const (),
    add_ref as *const (),
    add_ref as *const (),
    missing::<3> as *const (),    // 0x18 diagnostic screenshot
    missing::<4> as *const (),    // 0x20 diagnostic clip
    take_screenshot as *const (), // 0x28 XAppCaptureTakeScreenshot
    // Padded so follow-up capture calls (e.g. screenshot streams) log cleanly
    // via `missing` rather than reading past the end of the table.
    missing::<6> as *const (),
    missing::<7> as *const (),
    missing::<8> as *const (),
    missing::<9> as *const (),
    missing::<10> as *const (),
    missing::<11> as *const (),
    missing::<12> as *const (),
    missing::<13> as *const (),
    missing::<14> as *const (),
    missing::<15> as *const (),
    missing::<16> as *const (),
    missing::<17> as *const (),
]);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::xgameruntime::S_OK;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    struct WarnCollector(Arc<Mutex<Vec<String>>>);

    impl tracing::Subscriber for WarnCollector {
        fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
            *metadata.level() <= tracing::Level::WARN
        }

        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

        fn event(&self, event: &tracing::Event<'_>) {
            if event.metadata().level() != &tracing::Level::WARN {
                return;
            }
            struct Msg(String);
            impl tracing::field::Visit for Msg {
                fn record_debug(
                    &mut self,
                    field: &tracing::field::Field,
                    value: &dyn std::fmt::Debug,
                ) {
                    if field.name() == "message" {
                        self.0 = format!("{value:?}");
                    }
                }
            }
            let mut msg = Msg(String::new());
            event.record(&mut msg);
            self.0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(msg.0);
        }

        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    #[test]
    fn take_screenshot_result_matches_gdk_layout_and_nul_terminates() {
        assert_eq!(std::mem::size_of::<TakeScreenshotResult>(), 252);
        assert_eq!(std::mem::align_of::<TakeScreenshotResult>(), 2);
        assert_eq!(std::mem::offset_of!(TakeScreenshotResult, local_id), 0);
        assert_eq!(
            std::mem::offset_of!(TakeScreenshotResult, available_formats),
            250
        );

        let short = TakeScreenshotResult::new("2026-12-18_09-05-03", SCREENSHOT_FORMAT_SDR);
        assert_eq!(&short.local_id[..20], b"2026-12-18_09-05-03\0");
        assert!(short.local_id[20..].iter().all(|&b| b == 0));
        assert_eq!(short.available_formats, 1);

        let overlong = "a".repeat(300);
        let clamped = TakeScreenshotResult::new(&overlong, SCREENSHOT_FORMAT_SDR);
        assert!(clamped.local_id[..249].iter().all(|&b| b == b'a'));
        assert_eq!(clamped.local_id[249], 0);
        assert_eq!(clamped.available_formats, 1);
    }

    #[test]
    fn screenshot_path_uses_game_subfolder_and_timestamp_format() {
        let root = std::env::temp_dir().join(format!(
            "xiaohu-hle-photo-path-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let mut recent = None;

        let ts = LocalTimestamp {
            year: 2026,
            month: 1,
            day: 5,
            hour: 7,
            minute: 8,
            second: 9,
        };
        let (id1, path1) =
            reserve_screenshot_target_in(&mut recent, &root, ts).expect("first target");
        assert_eq!(id1, "2026-01-05_07-08-09");
        assert_eq!(
            path1,
            root.join("Grand Theft Auto VI")
                .join("2026-01-05_07-08-09.png")
        );
        assert!(root.join("Grand Theft Auto VI").is_dir());

        // Same-second rapid capture before the first file lands on disk gets `_1`.
        let (id2, path2) =
            reserve_screenshot_target_in(&mut recent, &root, ts).expect("second target");
        assert_eq!(id2, "2026-01-05_07-08-09_1");
        assert_eq!(
            path2,
            root.join("Grand Theft Auto VI")
                .join("2026-01-05_07-08-09_1.png")
        );

        // Pre-existing file on disk is also skipped cleanly.
        std::fs::write(&path1, b"existing").expect("seed existing file");
        let mut fresh_recent = None;
        let (id3, path3) = reserve_screenshot_target_in(&mut fresh_recent, &root, ts)
            .expect("collision target");
        assert_eq!(id3, "2026-01-05_07-08-09_1");
        assert_eq!(path3, path2);

        // Next second resets to the plain timestamp name.
        let next_ts = LocalTimestamp { second: 10, ..ts };
        let (id4, path4) =
            reserve_screenshot_target_in(&mut recent, &root, next_ts).expect("next second");
        assert_eq!(id4, "2026-01-05_07-08-10");
        assert_eq!(
            path4,
            root.join("Grand Theft Auto VI")
                .join("2026-01-05_07-08-10.png")
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn take_screenshot_hdr_fills_result_and_queues_capture() {
        let expected_path = PathBuf::from(r"E:\vt\tmp\Grand Theft Auto VI\2026-12-18_10-20-31.png");
        let mut queued = None;
        let mut out = TakeScreenshotResult {
            local_id: [0x55; MAX_SCREENSHOT_LOCAL_ID],
            available_formats: 0,
        };
        let warnings = Arc::new(Mutex::new(Vec::new()));
        let hr = tracing::subscriber::with_default(WarnCollector(Arc::clone(&warnings)), || {
            take_screenshot_impl(
                &mut out,
                true,
                || Some(("2026-12-18_10-20-31".to_owned(), expected_path.clone())),
                |p| queued = Some(p),
            )
        });
        assert_eq!(hr, S_OK);
        assert_eq!(queued, Some(expected_path));
        assert_eq!(&out.local_id[..20], b"2026-12-18_10-20-31\0");
        assert_eq!(out.available_formats, SCREENSHOT_FORMAT_SDR);
        assert!(warnings.lock().unwrap_or_else(|e| e.into_inner()).is_empty());
    }

    #[test]
    fn take_screenshot_sdr_fills_result_and_queues_capture() {
        assert_eq!(
            take_screenshot_impl(
                std::ptr::null_mut(),
                false,
                || panic!("null result must fail before resolving target"),
                |_| panic!("null result must fail before queueing"),
            ),
            super::super::xasync::E_INVALIDARG
        );

        let expected_path = PathBuf::from(r"E:\vt\tmp\Grand Theft Auto VI\2026-12-18_10-20-30.png");
        let mut queued = None;
        let mut out = TakeScreenshotResult {
            local_id: [0xAA; MAX_SCREENSHOT_LOCAL_ID],
            available_formats: 0,
        };
        let hr = take_screenshot_impl(
            &mut out,
            false,
            || Some(("2026-12-18_10-20-30".to_owned(), expected_path.clone())),
            |p| queued = Some(p),
        );
        assert_eq!(hr, S_OK);
        assert_eq!(queued, Some(expected_path));
        assert_eq!(&out.local_id[..20], b"2026-12-18_10-20-30\0");
        assert_eq!(out.available_formats, SCREENSHOT_FORMAT_SDR);
    }

    #[test]
    fn capture_vtable_is_padded_past_take_screenshot() {
        assert!(CAPTURE_VTABLE.0.len() >= 14);
        assert_eq!(CAPTURE_VTABLE.0[5], take_screenshot as *const ());
        for slot in &CAPTURE_VTABLE.0[6..] {
            assert!(!slot.is_null());
        }
    }
}
