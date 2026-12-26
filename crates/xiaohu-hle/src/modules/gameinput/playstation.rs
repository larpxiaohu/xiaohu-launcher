//! PlayStation pads read straight from HID: the PS4's DualShock 4 (both
//! revisions and Sony's wireless adapter) and the PS5's DualSense and
//! DualSense Edge. They are not XInput devices, so without a remapper (Steam
//! Input, DS4Windows) XInput never lists them. Reports can be USB or
//! Bluetooth. A scan thread looks for new pads every [`SCAN`]; each pad has a
//! reader thread that keeps its latest state until the pad goes away, and
//! sends the pad the motor speeds the title last asked for. By default XInput
//! has priority over HID, since a remapper can present the same pad twice.
//!
//! `VICTORY_DUALSENSE_TRIGGERS` (`VICTORY_DS5_TRIGGERS` / `XIAOHU_DS_TRIGGERS`)
//! forwards the title's adaptive-trigger effects and Xbox impulse-trigger
//! rumble to a DualSense (`1`/`on` active, `2`/`test` strong resistance test,
//! `3`/`demo` title PlayStation preset demo; off by default).
//! `VICTORY_DUALSENSE_ICONS` (`VICTORY_DS5_ICONS`) controls PlayStation button
//! prompts (`1`/`on`/`playstation` force on, `0`/`off`/`xbox` force off,
//! `auto`/unset auto-detect over HID).
//!
//! The DualShock 4 reading and the rumble reports (both pads, with the CRC
//! that Bluetooth output reports carry) are ported from
//! FrancescoGelosoEterea/VIscosity, commit d8db7a0 (`gameinput/hid.rs`, by
//! marquezini), GPL-3.0 like this crate. Its report layouts are the ones
//! Linux's `hid-playstation` and `hid-sony` drivers read and write.
//! Adaptive-trigger encoding, transition release, title effect hook and HID
//! path detection are ported from Darner contributors (GPL-3.0-or-later),
//! with exit-time trigger release and USB report length safety.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use super::{
    A, B, DOWN, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, PadState, RIGHT, RIGHT_SHOULDER,
    RIGHT_STICK, UP, VIEW, X, Y,
};

const SONY: u16 = 0x054C;
/// The DualShock 4 wireless adapter: a USB device that sends the USB
/// reports of the pad paired with it, and reports while no pad is.
const DONGLE: u16 = 0x0BA0;

/// The pads we read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Sony {
    DualShock4,
    DualSense,
}

impl Sony {
    /// The pad with this vendor and product id, `None` for anything else.
    pub(super) fn of(vendor: u16, product: u16) -> Option<Sony> {
        match (vendor, product) {
            // Both revisions, and the wireless adapter.
            (SONY, 0x05C4 | 0x09CC | DONGLE) => Some(Sony::DualShock4),
            // DualSense and DualSense Edge.
            (SONY, 0x0CE6 | 0x0DF2) => Some(Sony::DualSense),
            _ => None,
        }
    }

    /// The calibration feature report: asking for it switches a pad on
    /// Bluetooth from its short reports to the full ones.
    #[cfg(windows)]
    fn full_reports_feature(self) -> u8 {
        match self {
            Sony::DualShock4 => 0x02,
            Sony::DualSense => 0x05,
        }
    }

    /// The feature report with the pad's Bluetooth address at 1..7: the
    /// DualSense's on both transports, the DualShock 4's over USB only.
    #[cfg(windows)]
    fn pairing_feature(self) -> u8 {
        match self {
            Sony::DualShock4 => 0x12,
            Sony::DualSense => 0x09,
        }
    }

    #[cfg(windows)]
    fn name(self) -> &'static str {
        match self {
            Sony::DualShock4 => "DualShock 4",
            Sony::DualSense => "DualSense",
        }
    }
}

/// One DualSense adaptive-trigger effect: the eleven bytes Sony's output
/// report carries (mode, then ten parameters).
pub(super) type Trigger = [u8; 11];

/// The latest effect on each trigger. Zero mode means no active effect.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Triggers {
    pub left: Trigger,
    pub right: Trigger,
}

impl Triggers {
    /// Whether either trigger currently carries an active effect (not off / idle).
    pub(super) fn any_active(self) -> bool {
        let active = |t: Trigger| t[0] != 0 && t[0] != 0x05;
        active(self.left) || active(self.right)
    }
}

/// Real adaptive-trigger & lightbar presets as the title's PlayStation version sets them
/// (its control settings), for the 1.0.2.1 build.
pub(super) mod title_presets {
    use super::{Trigger, encode_multi_position};

    /// 10-zone `Strength` curves (`0` = disabled, `1..=8` = resistance level).
    pub const RIFLE_SHOTGUN_SNIPER: [u8; 10] = [1, 1, 1, 1, 1, 1, 1, 2, 2, 1];
    pub const VEH_BRAKE_HEAVY: [u8; 10] = [0, 0, 0, 2, 3, 5, 5, 3, 2, 2];
    /// Quiet two-stage driving accelerator curve on R2 (`0x21` Multi-Position Feedback):
    /// zone 0 free at rest; Stage 1 (zones 1..=5, ~10-55% pull) light even resistance (2);
    /// Stage 2 (zones 6..=9, ~60-100% pull) firmer resistance (5..6).
    pub const DRIVING_ACCEL_TWO_STAGE: [u8; 10] = [0, 2, 2, 2, 2, 2, 5, 5, 6, 6];
    /// Lighter two-stage throttle curve for aircraft (`Seat::AircraftPilot`).
    pub const AIRCRAFT_THROTTLE_TWO_STAGE: [u8; 10] = [0, 1, 1, 1, 1, 1, 3, 4, 4, 4];
    /// Moderate static resistance used by the `Test (Release)` menu preset (2 s on / 2 s off).
    pub const TEST_RELEASE_RESISTANCE: [u8; 10] = [0, 3, 3, 3, 4, 4, 5, 5, 6, 6];

    /// Lightbar RGB colors from `<Category>lightEffects</Category>`.
    pub const LIGHTBAR_MAGENTA: [u8; 3] = [0xF3, 0x30, 0xD9];
    pub const LIGHTBAR_RED: [u8; 3] = [0xFF, 0x00, 0x00];
    pub const LIGHTBAR_AMBER: [u8; 3] = [0x94, 0x4F, 0x00];
    pub const LIGHTBAR_WHITE: [u8; 3] = [0xFF, 0xFF, 0xFF];

    pub fn resistance(strengths: [u8; 10]) -> Trigger {
        encode_multi_position(0x21, strengths, 0)
    }
}

/// Adaptive-trigger mode selected by `VICTORY_DUALSENSE_TRIGGERS`
/// (with `VICTORY_DS5_TRIGGERS` and `XIAOHU_DS_TRIGGERS` aliases).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TriggerMode {
    Off,
    /// Quiet two-stage driving accelerator + title L2 brake & on-foot effects,
    /// with full timeout/state-change/focus/menu/exit release (`1` / `on`).
    Active,
    /// Previous vibration-based mapping kept for comparison, with release safety (`classic`).
    Classic,
    /// Fixed strong resistance test on both triggers (`2` / `test`).
    Test,
    /// Title PlayStation preset demo: left = heavy brake curve, right = rifle break (`3` / `demo`).
    Demo,
    /// Cycles 2 s moderate resistance -> 2 s clean release (`release` / `4`).
    TestRelease,
}

fn parse_trigger_mode(raw: Option<&str>) -> TriggerMode {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return TriggerMode::Off;
    };
    if s.eq_ignore_ascii_case("1")
        || s.eq_ignore_ascii_case("on")
        || s.eq_ignore_ascii_case("true")
        || s.eq_ignore_ascii_case("active")
        || s.eq_ignore_ascii_case("auto")
    {
        TriggerMode::Active
    } else if s.eq_ignore_ascii_case("classic")
        || s.eq_ignore_ascii_case("on_classic")
        || s.eq_ignore_ascii_case("legacy")
    {
        TriggerMode::Classic
    } else if s.eq_ignore_ascii_case("2") || s.eq_ignore_ascii_case("test") {
        TriggerMode::Test
    } else if s.eq_ignore_ascii_case("3") || s.eq_ignore_ascii_case("demo") {
        TriggerMode::Demo
    } else if s.eq_ignore_ascii_case("4")
        || s.eq_ignore_ascii_case("release")
        || s.eq_ignore_ascii_case("test_release")
    {
        TriggerMode::TestRelease
    } else {
        TriggerMode::Off
    }
}

fn first_env(names: &[&str]) -> Option<String> {
    for &name in names {
        if let Ok(v) = std::env::var(name)
            && !v.trim().is_empty()
        {
            return Some(v);
        }
    }
    None
}

pub(super) fn configured_trigger_mode() -> TriggerMode {
    static MODE: std::sync::LazyLock<TriggerMode> = std::sync::LazyLock::new(|| {
        let raw = first_env(&[
            "XIAOHU_DS_TRIGGERS",
            "VICTORY_DS_TRIGGERS",
            "VICTORY_DUALSENSE_TRIGGERS",
            "VICTORY_DS5_TRIGGERS",
        ]);
        parse_trigger_mode(raw.as_deref())
    });
    *MODE
}

/// Whether DualSense adaptive triggers are enabled via
/// `VICTORY_DUALSENSE_TRIGGERS` / `VICTORY_DS5_TRIGGERS` / `XIAOHU_DS_TRIGGERS`.
pub(super) fn enabled() -> bool {
    configured_trigger_mode() != TriggerMode::Off
}

/// Whether `XIAOHU_TRIGGER_TRACE=1` (`VICTORY_TRIGGER_TRACE=1`) is enabled.
pub(super) fn trace_enabled() -> bool {
    xiaohu_core::logging::trigger_trace_enabled()
}

mod trace {
    use std::io::Write;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{LazyLock, Mutex, PoisonError};
    use std::time::Instant;

    use crate::vehicle::GameplayState;

    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    static PAD_LT: AtomicU32 = AtomicU32::new(0);
    static PAD_RT: AtomicU32 = AtomicU32::new(0);

    pub(super) fn note_pad_triggers(lt: f32, rt: f32) {
        PAD_LT.store(lt.to_bits(), Ordering::Relaxed);
        PAD_RT.store(rt.to_bits(), Ordering::Relaxed);
    }

    pub(super) fn pad_triggers() -> (f32, f32) {
        (
            f32::from_bits(PAD_LT.load(Ordering::Relaxed)),
            f32::from_bits(PAD_RT.load(Ordering::Relaxed)),
        )
    }

    struct Sink {
        file: TraceFile,
        last_rumble: Option<[u32; 4]>,
        last_state: Option<(GameplayState, bool, bool)>,
        last_apply: Option<Vec<(u32, i32, [u8; 16])>>,
    }

    enum TraceFile {
        Sync(Option<std::fs::File>),
        Async,
    }

    #[cfg(test)]
    static TEST_LOG_DIR: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

    #[cfg(test)]
    fn logs_dir() -> std::path::PathBuf {
        #[cfg(test)]
        if let Some(path) = TEST_LOG_DIR.get() {
            return path.clone();
        }
        xiaohu_core::config::Config::load()
            .map(|c| c.logs_dir)
            .unwrap_or_else(|_| std::env::temp_dir())
    }

    #[cfg(not(test))]
    use xiaohu_core::logging::open_trigger_trace as open_file;

    #[cfg(test)]
    fn open_file() -> Option<std::fs::File> {
        if TEST_LOG_DIR.get().is_none() { return xiaohu_core::logging::open_trigger_trace(); }
        let logs_dir = logs_dir();
        let _ = std::fs::create_dir_all(&logs_dir);
        let path = logs_dir.join("trigger-trace.log");
        let mut file = std::fs::File::create(&path).ok();
        if let Some(f) = file.as_mut() {
            let _ = writeln!(
                f,
                "# DualSense trigger trace (XIAOHU_TRIGGER_TRACE=1) path={}",
                path.display()
            );
            let _ = f.flush();
            tracing::info!(path = %path.display(), "trigger_trace: logging to file");
        } else {
            tracing::warn!(path = %path.display(), "trigger_trace: could not create file");
        }
        file
    }

    static FILE: Mutex<Option<std::fs::File>> = Mutex::new(None);
    static ASYNC_OPEN: std::sync::Once = std::sync::Once::new();

    static SINK: LazyLock<Mutex<Sink>> = LazyLock::new(|| {
        let file = if xiaohu_core::logging::async_diagnostics_enabled() {
            TraceFile::Async
        } else {
            TraceFile::Sync(open_file())
        };
        Mutex::new(Sink {
            file,
            last_rumble: None,
            last_state: None,
            last_apply: None,
        })
    });

    fn write_line(file: &mut TraceFile, line: &str) {
        tracing::info!(target: "trigger_trace", "{line}");
        if let TraceFile::Sync(handle) = file {
            if !xiaohu_core::logging::async_diagnostics_enabled() {
                append_line(handle.as_mut(), line.as_bytes());
                return;
            }
            // Logging initialized after the first trace. Hand the open file
            // to the worker once, preserving the header and earlier records.
            ASYNC_OPEN.call_once(|| *FILE.lock().unwrap_or_else(PoisonError::into_inner) = handle.take());
            *file = TraceFile::Async;
        }
        xiaohu_core::logging::queue_diagnostic(line.as_bytes(), write_file);
    }

    fn write_file(line: &[u8]) {
        ASYNC_OPEN.call_once(|| *FILE.lock().unwrap_or_else(PoisonError::into_inner) = open_file());
        append_line(FILE.lock().unwrap_or_else(PoisonError::into_inner).as_mut(), line);
    }

    fn append_line(file: Option<&mut std::fs::File>, line: &[u8]) {
        if let Some(f) = file {
            let _ = f.write_all(line);
            let _ = f.write_all(b"\n");
            let _ = f.flush();
        }
    }

    #[test]
    fn sync_log_rumble_uses_sink_file() {
        const CHILD: &str = "XIAOHU_TEST_SYNC_TRIGGER_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("sync_log_rumble_uses_sink_file")
                .env(CHILD, "1")
                .env("XIAOHU_TRIGGER_TRACE", "1")
                .env("XIAOHU_ASYNC_LOG", "0")
                .output().unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
            return;
        }
        let home = xiaohu_core::test_home::TestHome::new("sync-trigger");
        super::trace_rumble(0.75, 0.0, 0.0, 0.0);
        super::trace_rumble(0.75, 0.0, 0.0, 0.0);
        let saved = std::fs::read_to_string(home.logs_dir().join("trigger-trace.log")).unwrap();
        assert_eq!(saved.matches("kind=rumble low=0.750").count(), 1);
        assert!(FILE.lock().unwrap().is_none());
        if let TraceFile::Sync(handle) = &mut SINK.lock().unwrap().file {
            handle.take();
        }
    }

    #[test]
    fn async_log_rumble_returns_while_file_is_locked() {
        const CHILD: &str = "XIAOHU_TEST_ASYNC_TRIGGER_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("async_log_rumble_returns_while_file_is_locked")
                .env(CHILD, "1")
                .env("XIAOHU_TRIGGER_TRACE", "1")
                .env("XIAOHU_ASYNC_LOG", "1")
                .output().unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
            return;
        }
        let home = xiaohu_core::test_home::TestHome::new("async-trigger");
        // TestHome is thread-local. Give the logger worker this child process's directory.
        TEST_LOG_DIR.set(home.logs_dir()).unwrap();
        xiaohu_core::logging::init();
        let file = FILE.lock().unwrap();
        let (sent, done) = std::sync::mpsc::channel();
        let caller = std::thread::spawn(move || {
            super::trace_rumble(0.75, 0.0, 0.0, 0.0);
            sent.send(()).unwrap();
        });
        let returned = done.recv_timeout(std::time::Duration::from_secs(2));
        drop(file);
        caller.join().unwrap();
        returned.unwrap();
        xiaohu_core::logging::flush();
        let saved = std::fs::read_to_string(home.logs_dir().join("trigger-trace.log")).unwrap();
        assert!(saved.contains("kind=rumble low=0.750"));
        FILE.lock().unwrap().take();
    }

    fn t_ms() -> u64 {
        START.elapsed().as_millis() as u64
    }

    pub(super) fn rumble(low: f32, high: f32, lt: f32, rt: f32) {
        if !super::trace_enabled() {
            return;
        }
        let key = [
            (low.clamp(0.0, 1.0) * 1000.0).round() as u32,
            (high.clamp(0.0, 1.0) * 1000.0).round() as u32,
            (lt.clamp(0.0, 1.0) * 1000.0).round() as u32,
            (rt.clamp(0.0, 1.0) * 1000.0).round() as u32,
        ];
        let mut sink = SINK.lock().unwrap_or_else(PoisonError::into_inner);
        if sink.last_rumble == Some(key) {
            return;
        }
        sink.last_rumble = Some(key);
        let (pad_lt, pad_rt) = pad_triggers();
        let g = crate::vehicle::gameplay_state();
        let line = format!(
            "t_ms={} kind=rumble low={:.3} high={:.3} lt_rumble={:.3} rt_rumble={:.3} lt_in={:.2} rt_in={:.2} valid={} in_play={} seat={:?} cin={}",
            t_ms(),
            low,
            high,
            lt,
            rt,
            pad_lt,
            pad_rt,
            g.valid as u8,
            g.in_play as u8,
            g.seat,
            g.cinematic as u8,
        );
        write_line(&mut sink.file, &line);
    }

    #[test]
    fn async_rumble_returns_while_log_writer_is_blocked() {
        use std::process::{Command, Stdio};
        use std::time::Duration;

        const CHILD: &str = "XIAOHU_TEST_BLOCKED_TRIGGER_SINK";
        if let Some(dir) = std::env::var_os(CHILD) {
            let dir = std::path::PathBuf::from(dir);
            let home = xiaohu_core::test_home::TestHome::new("blocked-trigger");
            let trace = home.logs_dir().join("trigger-trace.log");
            xiaohu_core::logging::init();
            assert!(xiaohu_core::logging::async_diagnostics_enabled());
            // The parent holds stderr unread until our second rumble returns.
            tracing::info!("{}", "x".repeat(1024 * 1024));
            rumble(0.25, 0.0, 0.0, 0.0);
            rumble(0.75, 0.0, 0.0, 0.0);
            assert!(!trace.exists());
            std::fs::write(dir.join("returned"), []).unwrap();
            let start = Instant::now();
            loop {
                if std::fs::read_to_string(&trace)
                    .is_ok_and(|s| s.contains("low=0.250") && s.contains("low=0.750")) {
                    break;
                }
                assert!(start.elapsed() < Duration::from_secs(15));
                std::thread::sleep(Duration::from_millis(10));
            }
            return;
        }
        let dir = std::env::temp_dir().join(format!("trigger-trace-test-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let name = std::thread::current().name().unwrap().to_owned();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--nocapture"])
            .env(CHILD, &dir)
            .env("XIAOHU_LOG", "info")
            .env("XIAOHU_ASYNC_LOG", "1")
            .env("XIAOHU_TRIGGER_TRACE", "1")
            .stderr(Stdio::piped())
            .spawn().unwrap();
        let start = Instant::now();
        while !dir.join("returned").exists() && child.try_wait().unwrap().is_none() {
            if start.elapsed() >= Duration::from_secs(15) {
                let _ = child.kill();
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let output = child.wait_with_output().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        let tail = &output.stderr[output.stderr.len().saturating_sub(1024)..];
        assert!(output.status.success(), "{}", String::from_utf8_lossy(tail));
    }

    pub(super) fn state(focused: bool, f1_open: bool) {
        if !super::trace_enabled() {
            return;
        }
        let g = crate::vehicle::gameplay_state();
        let key = (g, focused, f1_open);
        let mut sink = SINK.lock().unwrap_or_else(PoisonError::into_inner);
        if sink.last_state == Some(key) {
            return;
        }
        sink.last_state = Some(key);
        let (pad_lt, pad_rt) = pad_triggers();
        let line = format!(
            "t_ms={} kind=state valid={} in_play={} seat={:?} cin={} focused={} f1={} lt_in={:.2} rt_in={:.2}",
            t_ms(),
            g.valid as u8,
            g.in_play as u8,
            g.seat,
            g.cinematic as u8,
            focused as u8,
            f1_open as u8,
            pad_lt,
            pad_rt,
        );
        write_line(&mut sink.file, &line);
    }

    pub(super) fn apply(items: &[(u32, i32, [u8; 16])]) {
        if !super::trace_enabled() {
            return;
        }
        let mut sink = SINK.lock().unwrap_or_else(PoisonError::into_inner);
        if sink.last_apply.as_deref() == Some(items) {
            return;
        }
        sink.last_apply = Some(items.to_vec());
        let g = crate::vehicle::gameplay_state();
        let (pad_lt, pad_rt) = pad_triggers();
        if items.is_empty() {
            let line = format!(
                "t_ms={} kind=apply count=0 lt_in={:.2} rt_in={:.2} in_play={} seat={:?}",
                t_ms(),
                pad_lt,
                pad_rt,
                g.in_play as u8,
                g.seat,
            );
            write_line(&mut sink.file, &line);
            return;
        }
        for &(target, ty, raw) in items {
            let f0 = f32::from_le_bytes(raw[0..4].try_into().unwrap());
            let f1 = f32::from_le_bytes(raw[4..8].try_into().unwrap());
            let f2 = f32::from_le_bytes(raw[8..12].try_into().unwrap());
            let line = format!(
                "t_ms={} kind=apply count={} target={} ty={} bytes={:02x}{:02x}{:02x}{:02x}_{:02x}{:02x}{:02x}{:02x}_{:02x}{:02x}{:02x}{:02x} f32=({:.3},{:.3},{:.3}) lt_in={:.2} rt_in={:.2} in_play={} seat={:?}",
                t_ms(),
                items.len(),
                target,
                ty,
                raw[0], raw[1], raw[2], raw[3],
                raw[4], raw[5], raw[6], raw[7],
                raw[8], raw[9], raw[10], raw[11],
                f0, f1, f2,
                pad_lt,
                pad_rt,
                g.in_play as u8,
                g.seat,
            );
            write_line(&mut sink.file, &line);
        }
    }
    pub(super) fn hid(reason: &str, bluetooth: bool, outgoing: super::Triggers) {
        if !super::trace_enabled() {
            return;
        }
        let mut sink = SINK.lock().unwrap_or_else(PoisonError::into_inner);
        let line = format!(
            "t_ms={} kind=hid reason={} bt={} L={:02x}:{:02x}{:02x} R={:02x}:{:02x}{:02x}",
            t_ms(),
            reason,
            bluetooth as u8,
            outgoing.left[0],
            outgoing.left[1],
            outgoing.left[2],
            outgoing.right[0],
            outgoing.right[1],
            outgoing.right[2],
        );
        write_line(&mut sink.file, &line);
    }
}

pub(super) fn note_poll_context(lt: f32, rt: f32, focused: bool, f1_open: bool) {
    trace::note_pad_triggers(lt, rt);
    trace::state(focused, f1_open);
    if enabled() {
        let now_ms = trigger_clock_ms();
        let g = crate::vehicle::gameplay_state();
        let mut eng = ENGINE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        eng.note_poll(now_ms, g, focused, f1_open);
    }
}

pub(super) fn trace_rumble(low: f32, high: f32, lt: f32, rt: f32) {
    trace::rumble(low, high, lt, rt);
}

/// What a PlayStation pad's light bar shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Light {
    /// The pad's own colour: nothing is sent.
    Own,
    /// The colour the title asks for, the pad's own until it asks.
    Game,
    /// One colour; black is off.
    Fixed([u8; 3]),
}

/// The blue a pad shows by itself, sent when it is to have its own colour back.
#[cfg_attr(not(windows), allow(dead_code))]
const OWN_BLUE: [u8; 3] = [0x00, 0x00, 0x40];

/// [`Light`] of a value of `XIAOHU_DS_LIGHTBAR`: `off`, `game`, a colour by name or
/// `RRGGBB` (`#RRGGBB`); `None` for anything else.
fn parse_light(raw: &str) -> Option<Light> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "own" | "default" => Some(Light::Own),
        "game" => Some(Light::Game),
        "off" | "0" | "none" => Some(Light::Fixed([0; 3])),
        other => parse_lightbar_color(other).map(Light::Fixed),
    }
}

/// What `XIAOHU_DS_LIGHTBAR` (`VICTORY_DS_LIGHTBAR`, `VICTORY_DUALSENSE_LIGHTBAR`,
/// `VICTORY_DS5_LIGHTBAR`) says.
fn configured_light() -> Light {
    static LIGHT: std::sync::LazyLock<Light> = std::sync::LazyLock::new(|| {
        first_env(&[
            "XIAOHU_DS_LIGHTBAR",
            "VICTORY_DS_LIGHTBAR",
            "VICTORY_DUALSENSE_LIGHTBAR",
            "VICTORY_DS5_LIGHTBAR",
        ])
        .and_then(|raw| parse_light(&raw))
        .unwrap_or(Light::Own)
    });
    *LIGHT
}

/// A colour in an atomic: [`COLOUR`] and `RRGGBB`.
const COLOUR: u32 = 1 << 24;
const CHOSE_OWN: u32 = 2 << 24;
const CHOSE_GAME: u32 = 3 << 24;

const fn packed_colour([r, g, b]: [u8; 3]) -> u32 {
    COLOUR | (r as u32) << 16 | (g as u32) << 8 | b as u32
}

fn colour_of(packed: u32) -> [u8; 3] {
    let [_, r, g, b] = packed.to_be_bytes();
    [r, g, b]
}

/// The settings menu's choice, which goes over the variable; 0 before it has one.
static LIGHT_CHOSEN: AtomicU32 = AtomicU32::new(0);
/// The colour the title asked for last; 0 when it asked for none or gave it back.
static LIGHT_OF_TITLE: AtomicU32 = AtomicU32::new(0);

fn light() -> Light {
    match LIGHT_CHOSEN.load(Ordering::Relaxed) {
        0 => configured_light(),
        CHOSE_OWN => Light::Own,
        CHOSE_GAME => Light::Game,
        colour => Light::Fixed(colour_of(colour)),
    }
}

/// Puts a choice of the settings menu in effect ([`parse_light`]'s words).
pub(super) fn ask_light(choice: &str) {
    let Some(light) = parse_light(choice) else {
        return;
    };
    let packed = match light {
        Light::Own => CHOSE_OWN,
        Light::Game => CHOSE_GAME,
        Light::Fixed(colour) => packed_colour(colour),
    };
    LIGHT_CHOSEN.store(packed, Ordering::Relaxed);
    // The title's colours are read where its trigger effects are. Before the
    // title is mapped this does nothing, and the runner asks again.
    #[cfg(windows)]
    if light == Light::Game {
        install_hook();
    }
}

/// Notes a light bar effect the title applied: kind 1 holds the colour, kind 2
/// gives the bar back to the pad.
#[cfg_attr(not(windows), allow(dead_code))]
fn note_title_light(kind: i32, raw: &[u8; 16]) {
    match kind {
        1 => LIGHT_OF_TITLE.store(packed_colour([raw[0], raw[1], raw[2]]), Ordering::Relaxed),
        2 => LIGHT_OF_TITLE.store(0, Ordering::Relaxed),
        _ => {}
    }
}

/// The colour a pad's light bar is to have, `None` for its own.
fn light_wanted(light: Light, title: u32) -> Option<[u8; 3]> {
    match light {
        Light::Own => None,
        Light::Game => (title != 0).then(|| colour_of(title)),
        Light::Fixed(colour) => Some(colour),
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn light_wanted_now() -> Option<[u8; 3]> {
    light_wanted(light(), LIGHT_OF_TITLE.load(Ordering::Relaxed))
}

/// The colour to send now, `sent` being the last one this connection was sent:
/// none while the pad shows what it should.
#[cfg_attr(not(windows), allow(dead_code))]
fn light_to_send(wanted: Option<[u8; 3]>, sent: Option<[u8; 3]>) -> Option<[u8; 3]> {
    // Its own colour is sent only to a pad that was given another.
    let colour = match (wanted, sent) {
        (None, None) => return None,
        (None, Some(_)) => OWN_BLUE,
        (Some(colour), _) => colour,
    };
    (sent != Some(colour)).then_some(colour)
}

/// How `VICTORY_DUALSENSE_ICONS` (`VICTORY_DS5_ICONS`) selects PlayStation
/// button prompts:
/// - `"1"` / `"on"` / `"true"` / `"playstation"` / `"ps"` / `"dualsense"`: always on.
/// - `"0"` / `"off"` / `"false"` / `"xbox"`: always off.
/// - `"auto"` / unset / empty: on iff a PlayStation HID pad is connected.
pub(super) fn icons_selected(setting: Option<&str>, pad_connected: impl FnOnce() -> bool) -> bool {
    match setting.map(str::trim).filter(|s| !s.is_empty()) {
        Some(v)
            if v.eq_ignore_ascii_case("1")
                || v.eq_ignore_ascii_case("on")
                || v.eq_ignore_ascii_case("true")
                || v.eq_ignore_ascii_case("playstation")
                || v.eq_ignore_ascii_case("ps")
                || v.eq_ignore_ascii_case("dualsense") =>
        {
            true
        }
        Some(v)
            if v.eq_ignore_ascii_case("0")
                || v.eq_ignore_ascii_case("off")
                || v.eq_ignore_ascii_case("false")
                || v.eq_ignore_ascii_case("xbox") =>
        {
            false
        }
        _ => pad_connected(),
    }
}

/// Evaluates `VICTORY_DUALSENSE_ICONS` / `VICTORY_DS5_ICONS` against live HID presence.
#[cfg(windows)]
pub(super) fn icons_selected_from_env() -> bool {
    let raw = first_env(&["VICTORY_DUALSENSE_ICONS", "VICTORY_DS5_ICONS"]);
    icons_selected(raw.as_deref(), present)
}

fn parse_lightbar_color(raw: &str) -> Option<[u8; 3]> {
    let s = raw.trim();
    for (name, colour) in [("blue", [0x00, 0x00, 0xFF]), ("green", [0x00, 0xFF, 0x00]), ("purple", [0x80, 0x00, 0xFF])] {
        if s.eq_ignore_ascii_case(name) {
            return Some(colour);
        }
    }
    if s.eq_ignore_ascii_case("red") {
        return Some(title_presets::LIGHTBAR_RED);
    }
    if s.eq_ignore_ascii_case("amber") || s.eq_ignore_ascii_case("orange") {
        return Some(title_presets::LIGHTBAR_AMBER);
    }
    if s.eq_ignore_ascii_case("magenta") || s.eq_ignore_ascii_case("pink") {
        return Some(title_presets::LIGHTBAR_MAGENTA);
    }
    if s.eq_ignore_ascii_case("white") {
        return Some(title_presets::LIGHTBAR_WHITE);
    }
    let hex = s.strip_prefix('#').unwrap_or(s);
    // Six hex digits and nothing else: so each pair below is cut between
    // characters, and `from_str_radix` is given no sign to take.
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some([r, g, b])
}

/// A strong vibration on both triggers: full force on every zone. It stays
/// until the process ends, so a pad that takes it is easy to tell from one
/// that does not.
fn test_effect() -> Triggers {
    Triggers {
        left: zone_effect(0x21, 7, 0),
        right: zone_effect(0x21, 7, 0),
    }
}

/// Sends real the title's own PlayStation presets (left = heavy brake curve, right = rifle break).
fn title_demo_effect() -> Triggers {
    Triggers {
        left: title_presets::resistance(title_presets::VEH_BRAKE_HEAVY),
        right: title_presets::resistance(title_presets::RIFLE_SHOTGUN_SNIPER),
    }
}

/// Cleanly disables an adaptive trigger motor (DualSense mode `0x05`).
pub(super) const fn effect_off() -> Trigger {
    [0x05, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
}

/// Encodes a 10-zone `Strength` array (`0` = zone inactive, `1..=8` = force)
/// into DualSense's 11-byte multi-position payload (`0x21` Feedback,
/// `0x25` Weapon, or `0x26` Vibration with `frequency_hz` at byte 9).
pub(super) fn encode_multi_position(mode: u8, strengths: [u8; 10], frequency_hz: u8) -> Trigger {
    let mut effect = [0u8; 11];
    let mut mask = 0u16;
    let mut packed = 0u32;
    for (zone, &strength) in strengths.iter().enumerate() {
        if strength == 0 {
            continue;
        }
        mask |= 1u16 << zone;
        let force = u32::from(strength.min(8) - 1);
        packed |= force << (3 * zone);
    }
    if mask == 0 {
        return effect_off();
    }
    effect[0] = mode;
    effect[1] = (mask & 0xFF) as u8;
    effect[2] = ((mask >> 8) & 0x03) as u8;
    effect[3..7].copy_from_slice(&packed.to_le_bytes());
    effect[9] = frequency_hz;
    effect
}

/// Sony's uniform zone-bitmask form across all 10 zones (`force` in `0..=7`).
fn zone_effect(mode: u8, force: u8, frequency: u8) -> Trigger {
    let mut effect = [0u8; 11];
    effect[0] = mode;
    effect[1] = 0xFF; // zones 0..7
    effect[2] = 0x03; // zones 8..9
    let force = u32::from(force.min(7));
    let mut bits = 0u32;
    for zone in 0..10 {
        bits |= force << (3 * zone);
    }
    effect[3..7].copy_from_slice(&bits.to_le_bytes());
    effect[9] = frequency;
    effect
}

/// Raised during process shutdown (`stop_rumble`) so every DualSense releases
/// its adaptive trigger motors cleanly, including fixed test/demo overrides.
static STOPPING: AtomicBool = AtomicBool::new(false);

/// Monotonic millisecond clock shared by the trigger state machine and HID driver.
fn trigger_clock_ms() -> u64 {
    static START: std::sync::LazyLock<std::time::Instant> =
        std::sync::LazyLock::new(std::time::Instant::now);
    START.elapsed().as_millis() as u64
}

/// Effect lifetime for `SetRumble` trigger levels (title cadence is ~33 ms while active).
const RUMBLE_TTL_MS: u64 = 450;
/// Effect lifetime for transient/on-foot `apply_hook` trigger effects without refresh.
const HOOK_TTL_MS: u64 = 750;
/// Poll-liveness watchdog: releases active triggers if the game input poll loop stalls.
const POLL_LIVENESS_TTL_MS: u64 = 600;
/// Minimum interval between non-release trigger motor changes (4 Hz max to stay quiet).
const MIN_EFFECT_CHANGE_MS: u64 = 250;
/// Extra release re-sends over Bluetooth (total 3 sends: 1 initial + 2 retries).
const BT_RELEASE_RETRIES: u8 = 2;
/// Delay between Bluetooth release re-sends.
const BT_RELEASE_RETRY_MS: u64 = 40;
/// Half-period of the `Test (Release)` menu cycle (2 s engaged / 2 s released).
const TEST_RELEASE_HALF_PERIOD_MS: u64 = 2_000;
/// Minimum scalar trigger rumble level before engaging (prevents zero-force latch).
const RUMBLE_MIN_LEVEL: f32 = 0.08;

/// Decoded title `apply_hook` adaptive-trigger payload (`target == 2` L2 or `target == 3` R2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DecodedTitleTrigger {
    Off,
    Active {
        effect: Trigger,
        /// `true` for sustained vehicle brake curves (`ty == 7` MultiFeedback) that the
        /// title sends once on change while driving rather than every 33 ms.
        sustained_driving: bool,
    },
}

/// Decodes the title's PS5 trigger object bytes at `+0x10` for `target == 2` (L2)
/// or `target == 3` (R2). When `quiet` is `true` (`TriggerMode::Active`), vibration
/// effects (`ty == 5`/`9`) are downgraded to quiet static `0x21` resistance and
/// maximum strength is capped at `6/8` to avoid audible actuator clicking.
fn decode_title_trigger_bytes(ty: i32, raw: &[u8; 16], quiet: bool) -> Option<DecodedTitleTrigger> {
    let cap = if quiet { 6u8 } else { 8u8 };
    let cap_s = |s: u8| s.min(cap);
    match ty {
        2 => Some(DecodedTitleTrigger::Off),
        // Feedback: position (0..=9), strength (0..=8)
        3 => {
            let pos = raw[0].min(9) as usize;
            let strength = cap_s(raw[1]);
            if strength == 0 {
                return Some(DecodedTitleTrigger::Off);
            }
            let mut s = [0u8; 10];
            for z in &mut s[pos..] {
                *z = strength;
            }
            Some(DecodedTitleTrigger::Active {
                effect: encode_multi_position(0x21, s, 0),
                sustained_driving: false,
            })
        }
        // Weapon / section resistance: start (2..=7), end (start+1..=8), strength (0..=8)
        4 => {
            let strength = cap_s(raw[2]);
            if strength == 0 {
                return Some(DecodedTitleTrigger::Off);
            }
            let start = raw[0].clamp(2, 7);
            let end = raw[1].clamp(start + 1, 8);
            let mask: u16 = (1u16 << start) | (1u16 << end);
            let mut out = [0u8; 11];
            out[0] = 0x25;
            out[1..3].copy_from_slice(&mask.to_le_bytes());
            out[3] = (strength - 1) & 7;
            Some(DecodedTitleTrigger::Active {
                effect: out,
                sustained_driving: false,
            })
        }
        // Vibration: position (0..=9), amplitude (0..=8), frequency (Hz)
        5 => {
            let pos = raw[0].min(9) as usize;
            let amp = raw[1].min(8);
            let freq = raw[2];
            if amp == 0 || freq == 0 {
                return Some(DecodedTitleTrigger::Off);
            }
            let mut s = [0u8; 10];
            if quiet {
                let st = (amp.div_ceil(2)).clamp(1, 5);
                for z in &mut s[pos.max(1)..] {
                    *z = st;
                }
                Some(DecodedTitleTrigger::Active {
                    effect: encode_multi_position(0x21, s, 0),
                    sustained_driving: false,
                })
            } else {
                for z in &mut s[pos..] {
                    *z = amp;
                }
                Some(DecodedTitleTrigger::Active {
                    effect: encode_multi_position(0x26, s, freq),
                    sustained_driving: false,
                })
            }
        }
        // MultiFeedback: 10 per-zone strengths (0..=8)
        7 => {
            let mut s = [0u8; 10];
            for (dst, &src) in s.iter_mut().zip(&raw[..10]) {
                *dst = cap_s(src);
            }
            // The title sends uniform `[1; 10]` when sitting idle in a car;
            // keep zone 0 free so the trigger never feels preloaded at rest.
            if s.iter().all(|&v| v == 1) {
                s[0] = 0;
            }
            if s.iter().all(|&v| v == 0) {
                return Some(DecodedTitleTrigger::Off);
            }
            Some(DecodedTitleTrigger::Active {
                effect: encode_multi_position(0x21, s, 0),
                sustained_driving: true,
            })
        }
        // Slope: start (0..=8), end (start+1..=9), start_strength, end_strength
        8 => {
            let start = raw[0].min(8);
            let end = raw[1].clamp(start + 1, 9);
            let s0 = cap_s(raw[2]);
            let s1 = cap_s(raw[3]);
            if s0 == 0 && s1 == 0 {
                return Some(DecodedTitleTrigger::Off);
            }
            let span = f32::from(end - start);
            let mut s = [0u8; 10];
            for (i, z) in s.iter_mut().enumerate() {
                let i = i as u8;
                if i >= start {
                    *z = if i <= end {
                        (f32::from(s0) + (f32::from(s1) - f32::from(s0)) * f32::from(i - start) / span)
                            .round()
                            .clamp(0.0, f32::from(cap)) as u8
                    } else {
                        s1
                    };
                }
            }
            if s.iter().all(|&v| v == 0) {
                return Some(DecodedTitleTrigger::Off);
            }
            Some(DecodedTitleTrigger::Active {
                effect: encode_multi_position(0x21, s, 0),
                sustained_driving: false,
            })
        }
        // MultiVibration: frequency at raw[0], 10 zone amplitudes at raw[1..11]
        9 => {
            let freq = raw[0];
            if freq == 0 {
                return Some(DecodedTitleTrigger::Off);
            }
            let mut s = [0u8; 10];
            for (i, (dst, &src)) in s.iter_mut().zip(&raw[1..11]).enumerate() {
                let amp = src.min(8);
                *dst = if quiet {
                    if amp == 0 || i == 0 {
                        0
                    } else {
                        amp.div_ceil(2).clamp(1, 5)
                    }
                } else {
                    amp
                };
            }
            if s.iter().all(|&v| v == 0) {
                return Some(DecodedTitleTrigger::Off);
            }
            let effect = if quiet {
                encode_multi_position(0x21, s, 0)
            } else {
                encode_multi_position(0x26, s, freq)
            };
            Some(DecodedTitleTrigger::Active {
                effect,
                sustained_driving: false,
            })
        }
        _ => None,
    }
}

/// Quiet static resistance (`0x21`, zone 0 free, strength 1..=5) for scalar trigger rumble.
fn quiet_rumble_resistance(level: f32) -> Trigger {
    if !level.is_finite() || level < RUMBLE_MIN_LEVEL {
        return [0u8; 11];
    }
    let clamped = level.clamp(0.0, 1.0);
    let strength = (1.0 + clamped * 4.0).round().clamp(1.0, 5.0) as u8;
    let mut s = [0u8; 10];
    for z in &mut s[1..] {
        *z = strength;
    }
    encode_multi_position(0x21, s, 0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HookedSlot {
    effect: Trigger,
    sustained_driving: bool,
    updated_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct RumbleSlot {
    level: f32,
    updated_ms: u64,
}

/// Pure, clock-injectable adaptive-trigger state machine. Tracks effect lifetimes,
/// vehicle/gameplay/focus/menu transitions, and exit release cleanly.
#[derive(Clone, Debug)]
struct TriggerEngine {
    mode: TriggerMode,
    stopping: bool,
    focused: bool,
    f1_open: bool,
    gameplay: crate::vehicle::GameplayState,
    last_poll_ms: Option<u64>,
    hooked_left: Option<HookedSlot>,
    hooked_right: Option<HookedSlot>,
    rumble_left: Option<RumbleSlot>,
    rumble_right: Option<RumbleSlot>,
}

impl TriggerEngine {
    const fn new(mode: TriggerMode) -> Self {
        Self {
            mode,
            stopping: false,
            focused: true,
            f1_open: false,
            gameplay: crate::vehicle::GameplayState {
                valid: false,
                in_play: true,
                seat: crate::vehicle::Seat::None,
                cinematic: false,
            },
            last_poll_ms: None,
            hooked_left: None,
            hooked_right: None,
            rumble_left: None,
            rumble_right: None,
        }
    }

    fn clear_latched(&mut self) {
        self.hooked_left = None;
        self.hooked_right = None;
        self.rumble_left = None;
        self.rumble_right = None;
    }

    fn note_stopping(&mut self) {
        self.stopping = true;
        self.clear_latched();
    }

    fn reset(&mut self) {
        self.clear_latched();
    }

    fn blocked(&self) -> bool {
        self.stopping
            || !self.focused
            || self.f1_open
            || (self.gameplay.valid && (!self.gameplay.in_play || self.gameplay.cinematic))
    }

    fn note_poll(
        &mut self,
        now_ms: u64,
        gameplay: crate::vehicle::GameplayState,
        focused: bool,
        f1_open: bool,
    ) {
        let seat_changed = self.gameplay.valid && gameplay.valid && self.gameplay.seat != gameplay.seat;
        self.gameplay = gameplay;
        self.focused = focused;
        self.f1_open = f1_open;
        self.last_poll_ms = Some(now_ms);
        if seat_changed || self.blocked() {
            self.clear_latched();
        }
    }

    fn note_rumble_triggers(&mut self, now_ms: u64, left: f32, right: f32) {
        if self.stopping {
            return;
        }
        let update = |slot: &mut Option<RumbleSlot>, level: f32| {
            if level.is_finite() && level >= RUMBLE_MIN_LEVEL {
                *slot = Some(RumbleSlot {
                    level: level.clamp(0.0, 1.0),
                    updated_ms: now_ms,
                });
            } else {
                *slot = None;
            }
        };
        update(&mut self.rumble_left, left);
        update(&mut self.rumble_right, right);
    }

    fn note_hooked_trigger(&mut self, now_ms: u64, target: u32, ty: i32, raw: &[u8; 16]) {
        if self.stopping {
            return;
        }
        let slot = match target {
            2 => &mut self.hooked_left,
            3 => &mut self.hooked_right,
            _ => return,
        };
        let quiet = self.mode == TriggerMode::Active;
        let Some(decoded) = decode_title_trigger_bytes(ty, raw, quiet) else {
            return;
        };
        match decoded {
            DecodedTitleTrigger::Off => *slot = None,
            DecodedTitleTrigger::Active {
                effect,
                sustained_driving,
            } => {
                *slot = Some(HookedSlot {
                    effect,
                    sustained_driving,
                    updated_ms: now_ms,
                });
            }
        }
    }

    fn poll_stale(&self, now_ms: u64) -> bool {
        self.last_poll_ms
            .is_some_and(|t| now_ms.saturating_sub(t) > POLL_LIVENESS_TTL_MS)
    }

    fn fresh_rumble(&self, slot: Option<RumbleSlot>, now_ms: u64, quiet: bool) -> Trigger {
        let Some(r) = slot else {
            return [0u8; 11];
        };
        if now_ms.saturating_sub(r.updated_ms) > RUMBLE_TTL_MS {
            return [0u8; 11];
        }
        rumble_effect_for_mode(r.level, quiet, configured_trigger_rumble_mode())
    }

    fn fresh_hook(&self, slot: Option<HookedSlot>, now_ms: u64, allow_sustained: bool) -> Trigger {
        let Some(h) = slot else {
            return [0u8; 11];
        };
        if h.sustained_driving && allow_sustained {
            return h.effect;
        }
        if now_ms.saturating_sub(h.updated_ms) > HOOK_TTL_MS {
            return [0u8; 11];
        }
        h.effect
    }

    fn evaluate(&self, now_ms: u64) -> Triggers {
        if self.mode == TriggerMode::Off || self.stopping {
            return Triggers::default();
        }
        match self.mode {
            TriggerMode::Off => return Triggers::default(),
            TriggerMode::Test => return test_effect(),
            TriggerMode::Demo => return title_demo_effect(),
            TriggerMode::TestRelease => {
                let on = (now_ms / TEST_RELEASE_HALF_PERIOD_MS) % 2 == 0;
                return if on {
                    let t = title_presets::resistance(title_presets::TEST_RELEASE_RESISTANCE);
                    Triggers { left: t, right: t }
                } else {
                    Triggers::default()
                };
            }
            TriggerMode::Active | TriggerMode::Classic => {}
        }
        if self.blocked() || self.poll_stale(now_ms) {
            return Triggers::default();
        }
        let driving = self.gameplay.valid
            && matches!(
                self.gameplay.seat,
                crate::vehicle::Seat::Driver | crate::vehicle::Seat::BoatDriver
            );
        let flying =
            self.gameplay.valid && self.gameplay.seat == crate::vehicle::Seat::AircraftPilot;
        if self.mode == TriggerMode::Active {
            let left = {
                let hooked = self.fresh_hook(self.hooked_left, now_ms, driving);
                if hooked[0] != 0 {
                    hooked
                } else {
                    self.fresh_rumble(self.rumble_left, now_ms, true)
                }
            };
            let right = if driving {
                title_presets::resistance(title_presets::DRIVING_ACCEL_TWO_STAGE)
            } else if flying {
                title_presets::resistance(title_presets::AIRCRAFT_THROTTLE_TWO_STAGE)
            } else {
                let hooked = self.fresh_hook(self.hooked_right, now_ms, false);
                if hooked[0] != 0 {
                    hooked
                } else {
                    self.fresh_rumble(self.rumble_right, now_ms, true)
                }
            };
            return Triggers { left, right };
        }
        // `TriggerMode::Classic`: previous vibration-based mapping with release safety.
        let pick = |hooked: Trigger, rumble: Trigger| if hooked[0] != 0 { hooked } else { rumble };
        Triggers {
            left: pick(
                self.fresh_hook(self.hooked_left, now_ms, driving),
                self.fresh_rumble(self.rumble_left, now_ms, false),
            ),
            right: pick(
                self.fresh_hook(self.hooked_right, now_ms, driving),
                self.fresh_rumble(self.rumble_right, now_ms, false),
            ),
        }
    }
}

/// How long a reader leaves its pad's output alone after a report that did
/// not go out. Such a write can take 100 ms (`host::WRITE_MS`), and no input is
/// read meanwhile: tried again after every report, the pad's buttons and
/// sticks came through ten times a second and up to 32 reports late.
const WRITE_REST_MS: u64 = 250;

/// A write that took this long held the reading up as well, whether or not
/// the report went out in the end.
const WRITE_SLOW_MS: u64 = 50;

/// How many reports in a row that stop the motors may fail to go out before
/// the pad is taken to be still: one that takes no output is not asked for ever.
const STOP_TRIES: u8 = 8;

/// From when the output rests, after a write from `began_ms` to `ended_ms`.
#[cfg_attr(not(windows), allow(dead_code))]
fn rest_from(ok: bool, began_ms: u64, ended_ms: u64) -> Option<u64> {
    (!ok || ended_ms.saturating_sub(began_ms) >= WRITE_SLOW_MS).then_some(ended_ms)
}

/// Whether the output rests at `now_ms`, the last write that held the reading
/// up having ended at `rest_ms` ([`rest_from`]).
#[cfg_attr(not(windows), allow(dead_code))]
fn output_rests(rest_ms: Option<u64>, now_ms: u64) -> bool {
    rest_ms.is_some_and(|at| now_ms.saturating_sub(at) < WRITE_REST_MS)
}

/// The speeds the pad's motors are known to have after a report with `asked`;
/// `None` when it was given up, for it may have reached the pad all the same.
/// Speeds that did, for an effect the title ended while the output rested,
/// would otherwise look as if they were never sent, and never be stopped.
/// `failed_stops` counts the stops given up in a row ([`STOP_TRIES`]).
#[cfg_attr(not(windows), allow(dead_code))]
fn motors_after(ok: bool, asked: (u16, u16), failed_stops: &mut u8) -> Option<(u16, u16)> {
    if ok || asked != (0, 0) {
        *failed_stops = 0;
        return ok.then_some(asked);
    }
    *failed_stops = failed_stops.saturating_add(1);
    (*failed_stops >= STOP_TRIES).then_some(asked)
}

/// Per-controller HID output scheduler for DualSense adaptive triggers.
///
/// Guarantees:
/// - When triggers are disabled (`enabled == false`), emits zero trigger payloads.
/// - Never sets DualSense trigger enable bits (`0x04`/`0x08`) on ordinary rumble
///   reports when the trigger effect has not changed (eliminates re-send clicking).
/// - Rate-limits non-release motor changes (`MIN_EFFECT_CHANGE_MS = 250 ms`), while
///   releasing (`0x05`) immediately with zero delay.
/// - Re-sends release (`0x05`) 3 times over Bluetooth (`40 ms` apart) to survive
///   dropped packets, and never marks a failed HID write as sent.
#[derive(Clone, Debug)]
struct PadTriggerDriver {
    enabled: bool,
    bluetooth: bool,
    sent: Triggers,
    /// A failed change may have reached the pad. The previous effect is no
    /// longer certain, even if the failed change was a release.
    maybe_active_left: bool,
    maybe_active_right: bool,
    needs_initial_release: bool,
    last_change_ms: Option<u64>,
    bt_release_left: (u8, u64),
    bt_release_right: (u8, u64),
}

impl PadTriggerDriver {
    fn new(enabled: bool, bluetooth: bool) -> Self {
        Self {
            enabled,
            bluetooth,
            sent: Triggers::default(),
            maybe_active_left: false,
            maybe_active_right: false,
            needs_initial_release: enabled,
            last_change_ms: None,
            bt_release_left: (0, 0),
            bt_release_right: (0, 0),
        }
    }

    fn any_active(&self) -> bool {
        self.sent.any_active() || self.maybe_active_left || self.maybe_active_right
    }

    fn plan_side(
        now_ms: u64,
        sent: Trigger,
        wanted: Trigger,
        maybe_active: bool,
        initial_release: bool,
        bt_retry: (u8, u64),
        can_change: bool,
    ) -> Trigger {
        if initial_release {
            return if wanted[0] != 0 { wanted } else { effect_off() };
        }
        if wanted[0] == 0 {
            if (sent[0] != 0 && sent[0] != 0x05) || maybe_active {
                return effect_off();
            }
            if bt_retry.0 > 0 && now_ms >= bt_retry.1 {
                return effect_off();
            }
            return [0u8; 11];
        }
        if wanted == sent && !maybe_active {
            // Steady active effect: omit trigger valid flags so ordinary rumble
            // updates never re-engage or click the trigger motor.
            return [0u8; 11];
        }
        if can_change { wanted } else { [0u8; 11] }
    }

    /// Returns `Some(outgoing_triggers)` when a HID report should be written now.
    fn plan(
        &self,
        now_ms: u64,
        wanted: Triggers,
        rumble_changed: bool,
        lightbar_needed: bool,
    ) -> Option<Triggers> {
        if !self.enabled {
            return (rumble_changed || lightbar_needed).then_some(Triggers::default());
        }
        let can_change = self
            .last_change_ms
            .is_none_or(|t| now_ms.saturating_sub(t) >= MIN_EFFECT_CHANGE_MS);
        let outgoing = Triggers {
            left: Self::plan_side(
                now_ms,
                self.sent.left,
                wanted.left,
                self.maybe_active_left,
                self.needs_initial_release,
                self.bt_release_left,
                can_change,
            ),
            right: Self::plan_side(
                now_ms,
                self.sent.right,
                wanted.right,
                self.maybe_active_right,
                self.needs_initial_release,
                self.bt_release_right,
                can_change,
            ),
        };
        let trigger_work = outgoing.left[0] != 0 || outgoing.right[0] != 0;
        (trigger_work || rumble_changed || lightbar_needed).then_some(outgoing)
    }

    /// Records the result of writing `outgoing`. Failed writes leave `sent`
    /// unchanged but mark the affected side uncertain until a successful write.
    fn commit(&mut self, now_ms: u64, outgoing: Triggers, write_ok: bool) {
        if !self.enabled {
            return;
        }
        if !write_ok {
            if outgoing.left[0] != 0 && (outgoing.left != effect_off() || self.sent.left[0] != 0) {
                self.maybe_active_left = true;
            }
            if outgoing.right[0] != 0 && (outgoing.right != effect_off() || self.sent.right[0] != 0) {
                self.maybe_active_right = true;
            }
            return;
        }
        let was_initial = self.needs_initial_release;
        if was_initial && outgoing.left[0] != 0 && outgoing.right[0] != 0 {
            self.needs_initial_release = false;
        }
        let bt = self.bluetooth;
        let mut engaged_any = false;
        let mut commit_side = |sent: &mut Trigger, maybe_active: &mut bool, retry: &mut (u8, u64), out: Trigger| {
            if out[0] == 0 {
                return;
            }
            if out == effect_off() {
                let was_active = (sent[0] != 0 && sent[0] != 0x05) || *maybe_active;
                *sent = [0u8; 11];
                *maybe_active = false;
                if was_active || was_initial {
                    if bt {
                        *retry = (BT_RELEASE_RETRIES, now_ms + BT_RELEASE_RETRY_MS);
                    } else {
                        *retry = (0, 0);
                    }
                } else if retry.0 > 0 {
                    retry.0 -= 1;
                    retry.1 = now_ms + BT_RELEASE_RETRY_MS;
                }
            } else {
                *sent = out;
                *maybe_active = false;
                *retry = (0, 0);
                engaged_any = true;
            }
        };
        commit_side(
            &mut self.sent.left,
            &mut self.maybe_active_left,
            &mut self.bt_release_left,
            outgoing.left,
        );
        commit_side(
            &mut self.sent.right,
            &mut self.maybe_active_right,
            &mut self.bt_release_right,
            outgoing.right,
        );
        if engaged_any {
            self.last_change_ms = Some(now_ms);
        }
    }
}

static ENGINE: std::sync::LazyLock<std::sync::Mutex<TriggerEngine>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(TriggerEngine::new(configured_trigger_mode())));

/// Clears all desired trigger effects and marks shutdown so readers send
/// `effect_off()` (`0x05`) for any active trigger.
#[cfg_attr(not(windows), allow(dead_code))]
fn clear_triggers_for_exit() {
    STOPPING.store(true, Ordering::Release);
    ENGINE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .note_stopping();
}

/// Clears active title/rumble trigger effects without locking shutdown
/// (for soft resets / restarts within the same process).
pub(super) fn reset_triggers() {
    ENGINE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .reset();
}

/// [`reset_triggers`] where the thread that panicked may hold the lock itself.
#[cfg(windows)]
fn let_triggers_go() {
    use std::sync::TryLockError;
    match ENGINE.try_lock() {
        Ok(mut engine) => engine.reset(),
        Err(TryLockError::Poisoned(e)) => e.into_inner().reset(),
        Err(TryLockError::WouldBlock) => {}
    }
}

/// Whether the readers were told that the process ends.
#[cfg(test)]
pub(super) fn stopping() -> bool {
    STOPPING.load(Ordering::Acquire)
}

/// The desired trigger effects right now from the state machine.
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn triggers() -> Triggers {
    if !enabled() || STOPPING.load(Ordering::Acquire) {
        return Triggers::default();
    }
    triggers_at(trigger_clock_ms())
}

/// Evaluates desired trigger effects using a caller-provided millisecond clock
/// so `host::read` never calls `trigger_clock_ms()` twice per HID report.
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn triggers_at(now_ms: u64) -> Triggers {
    if !enabled() || STOPPING.load(Ordering::Acquire) {
        return Triggers::default();
    }
    let wanted = ENGINE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .evaluate(now_ms);
    // The fixed test and demo effects are what they are.
    if !matches!(configured_trigger_mode(), TriggerMode::Active | TriggerMode::Classic) {
        return wanted;
    }
    let percent = super::feel::trigger_strength();
    Triggers {
        left: at_strength(wanted.left, percent),
        right: at_strength(wanted.right, percent),
    }
}

/// An effect with its forces at `percent`. A zone with a force keeps one: at
/// the least the lightest (1 of 8), at the most the pad's own most.
fn at_strength(mut effect: Trigger, percent: u32) -> Trigger {
    if percent == 100 {
        return effect;
    }
    // A force of 1 to 8 is written as 0 to 7.
    let scaled = |written: u32| (((written + 1) * percent + 50) / 100).clamp(1, 8) - 1;
    match effect[0] {
        0x21 | 0x26 => {
            let zones = u16::from_le_bytes([effect[1], effect[2]]);
            let forces = u32::from_le_bytes([effect[3], effect[4], effect[5], effect[6]]);
            let mut out = 0u32;
            for zone in 0..10 {
                if zones & (1 << zone) != 0 {
                    out |= scaled((forces >> (3 * zone)) & 7) << (3 * zone);
                }
            }
            effect[3..7].copy_from_slice(&out.to_le_bytes());
        }
        0x25 => effect[3] = scaled(u32::from(effect[3] & 7)) as u8,
        _ => {}
    }
    effect
}

/// Pure single-step transition helper: emits `effect_off()` (`0x05`) when an
/// active trigger drops to zero, omits trigger flags when unchanged.
#[cfg(test)]
pub(super) fn resolve_trigger_transition(sent: Triggers, wanted: Triggers) -> Triggers {
    let transition = |prev: Trigger, next: Trigger| -> Trigger {
        if next == prev {
            [0u8; 11]
        } else if next[0] != 0 {
            next
        } else if prev[0] != 0 && prev[0] != 0x05 {
            effect_off()
        } else {
            [0u8; 11]
        }
    };
    Triggers {
        left: transition(sent.left, wanted.left),
        right: transition(sent.right, wanted.right),
    }
}

/// The title's trigger levels from `SetRumble` (`params[2]`, `params[3]`).
pub(super) fn set_levels(left: f32, right: f32) {
    if STOPPING.load(Ordering::Acquire) {
        return;
    }
    let now_ms = trigger_clock_ms();
    ENGINE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .note_rumble_triggers(now_ms, left, right);
}

/// Parsed mode for `XIAOHU_DS_TRIGGER_RUMBLE` (aliases `VICTORY_DS_TRIGGER_RUMBLE`,
/// `VICTORY_DUALSENSE_TRIGGER_RUMBLE`, `VICTORY_DS5_TRIGGER_RUMBLE`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TriggerRumbleMode {
    /// Unset/empty: quiet static resistance (`0x21`) in Active mode, dynamic
    /// vibration (`0x26`) in Classic mode (exact historical default).
    Default,
    /// `0`/`off`/`false`/`no`: disables trigger rumble mirroring.
    Off,
    /// `1`/`on`/`true`/`yes`: enables trigger rumble mirroring (quiet resistance
    /// in Active mode, dynamic vibration in Classic mode).
    On,
    /// `vibration`/`vibrate`/`dynamic`: forces dynamic trigger vibration (`0x26`).
    Vibration,
    /// `wall`: rigid resistance wall (`0x21`).
    Wall,
}

fn parse_trigger_rumble_mode(raw: Option<&str>) -> TriggerRumbleMode {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return TriggerRumbleMode::Default;
    };
    if s.eq_ignore_ascii_case("0")
        || s.eq_ignore_ascii_case("off")
        || s.eq_ignore_ascii_case("false")
        || s.eq_ignore_ascii_case("no")
    {
        TriggerRumbleMode::Off
    } else if s.eq_ignore_ascii_case("1")
        || s.eq_ignore_ascii_case("on")
        || s.eq_ignore_ascii_case("true")
        || s.eq_ignore_ascii_case("yes")
    {
        TriggerRumbleMode::On
    } else if s.eq_ignore_ascii_case("wall") {
        TriggerRumbleMode::Wall
    } else if s.eq_ignore_ascii_case("vibration")
        || s.eq_ignore_ascii_case("vibrate")
        || s.eq_ignore_ascii_case("dynamic")
    {
        TriggerRumbleMode::Vibration
    } else {
        TriggerRumbleMode::Default
    }
}

fn configured_trigger_rumble_mode() -> TriggerRumbleMode {
    let raw = first_env(&[
        "XIAOHU_DS_TRIGGER_RUMBLE",
        "VICTORY_DS_TRIGGER_RUMBLE",
        "VICTORY_DUALSENSE_TRIGGER_RUMBLE",
        "VICTORY_DS5_TRIGGER_RUMBLE",
    ]);
    parse_trigger_rumble_mode(raw.as_deref())
}

fn rumble_effect_for_mode(level: f32, quiet: bool, mode: TriggerRumbleMode) -> Trigger {
    match mode {
        TriggerRumbleMode::Off => [0u8; 11],
        TriggerRumbleMode::Wall => vibration_for_mode(level, TriggerRumbleMode::Wall),
        TriggerRumbleMode::Vibration => vibration_for_mode(level, TriggerRumbleMode::Vibration),
        TriggerRumbleMode::Default | TriggerRumbleMode::On => {
            if quiet {
                quiet_rumble_resistance(level)
            } else {
                vibration_for_mode(level, mode)
            }
        }
    }
}

/// Maps a scalar trigger rumble level (`0.0..=1.0`) to DualSense adaptive-trigger
/// vibration (`0x26`) with dynamic frequency (`28..=80` Hz), `0x21` rigid wall
/// when `XIAOHU_DS_TRIGGER_RUMBLE=wall`, or off (`[0; 11]`) when set to
/// `0`/`off`/`false`/`no`. Sub-threshold levels that round to force 0 return
/// `[0; 11]` so the DualSense never latches strength 1 across all zones.
fn vibration_for_mode(level: f32, mode: TriggerRumbleMode) -> Trigger {
    if mode == TriggerRumbleMode::Off || !level.is_finite() || level < RUMBLE_MIN_LEVEL {
        return [0u8; 11];
    }
    let clamped = level.clamp(0.0, 1.0);
    let force = (clamped * 7.0).round() as u8;
    if force == 0 {
        return [0u8; 11];
    }
    if mode == TriggerRumbleMode::Wall {
        zone_effect(0x21, force, 0)
    } else {
        let freq = (28.0 + clamped * 52.0).round() as u8;
        zone_effect(0x26, force, freq)
    }
}

#[cfg_attr(not(test), allow(dead_code))]
fn vibration(level: f32) -> Trigger {
    vibration_for_mode(level, configured_trigger_rumble_mode())
}

/// Where the title's `pad` class apply lives in the 1.0.2.1 image, and the
/// vtable slot that holds it (also the base vtable's slot 22).
#[cfg(windows)]
const APPLY_RVA: usize = 0xc16250;
#[cfg(windows)]
const APPLY_SLOT_RVA: usize = 0x65f1cf0;
/// Upper bound on the mapped image, for validating pointers the title passes.
#[cfg(windows)]
const IMAGE_MAX: usize = 0xb06c200;

/// Points the title's pad apply at [`apply_hook`], which forwards the effects
/// it builds and then runs the original. Only when `VICTORY_DUALSENSE_TRIGGERS`
/// (`VICTORY_DS5_TRIGGERS` / `XIAOHU_DS_TRIGGERS`) is enabled or the light bar
/// is to have the title's colours, and only when the slot still holds the
/// expected function. Asked for again, it is placed if it was not yet: the
/// slot is one pointer, and the original stays what it runs.
#[cfg(windows)]
pub(super) fn install_hook() {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_NOACCESS, PAGE_READWRITE,
        VirtualProtect, VirtualQuery,
    };

    static INSTALLED: std::sync::Mutex<bool> = std::sync::Mutex::new(false);
    let mut installed = INSTALLED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if *installed {
        return;
    }
    let mode = configured_trigger_mode();
    if mode == TriggerMode::Off && !trace_enabled() && light() != Light::Game {
        return;
    }
    host::register_exit_cleanup();
    let Some(base) = crate::runtime::main_image() else {
        return;
    };
    let slot = (base + APPLY_SLOT_RVA) as *mut usize;
    let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: plain query on an address in our own process; guards against
    // smaller or unknown executables where `APPLY_SLOT_RVA` is unmapped.
    if unsafe { VirtualQuery(slot.cast(), &mut mbi, size_of_val(&mbi)) } == 0
        || mbi.State != MEM_COMMIT
        || (mbi.Protect & (PAGE_NOACCESS | PAGE_GUARD)) != 0
        || mbi.AllocationBase as usize != base
    {
        tracing::debug!("adaptive triggers: the pad apply slot is outside this image");
        return;
    }
    let original = base + APPLY_RVA;
    // SAFETY: the slot is in the mapped image's read-only data.
    if unsafe { std::ptr::read_volatile(slot) } != original {
        tracing::debug!("adaptive triggers: the pad apply slot is not this build's");
        return;
    }
    let mut old = 0;
    // SAFETY: the slot is inside the mapped image.
    if unsafe {
        VirtualProtect(
            slot.cast(),
            std::mem::size_of::<usize>(),
            PAGE_READWRITE,
            &mut old,
        )
    } == 0
    {
        tracing::warn!("adaptive triggers: could not make the pad apply slot writable");
        return;
    }
    // SAFETY: writable now, and the original is stored before it is replaced.
    ORIGINAL.store(original, Ordering::Release);
    unsafe { std::ptr::write_volatile(slot, apply_hook as *const () as usize) };
    *installed = true;
    // SAFETY: restore the page's protection.
    unsafe {
        VirtualProtect(
            slot.cast(),
            std::mem::size_of::<usize>(),
            old,
            &mut old,
        )
    };
    tracing::info!(?mode, "adaptive triggers: forwarding the title's DualSense effects");
}

#[cfg(windows)]
static ORIGINAL: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(windows)]
unsafe extern "system" fn apply_hook(
    pad: *mut std::ffi::c_void,
    list: *const std::ffi::c_void,
) -> u8 {
    let original = ORIGINAL.load(Ordering::Acquire);
    if original == 0 {
        return 0;
    }
    // SAFETY: the slot held this function until [`install_hook`] replaced it.
    let original: unsafe extern "system" fn(*mut std::ffi::c_void, *const std::ffi::c_void) -> u8 =
        unsafe { std::mem::transmute(original) };
    // SAFETY: forwarded from the title's call.
    let result = unsafe { original(pad, list) };
    if !STOPPING.load(Ordering::Acquire)
        && let Some(base) = crate::runtime::main_image()
    {
        // SAFETY: the list is the title's, and `capture` checks every pointer.
        unsafe { capture(base, list) };
    }
    result
}

/// Reads the effect objects the title built and forwards actual adaptive-trigger
/// targets (`target == 2` L2, `target == 3` R2) to the trigger state machine,
/// and notes the light bar's colour (`4`). Rumble motors (`0`, `1`) are
/// ignored here.
/// The list is `{ pointer, count }` at `list`.
#[cfg(windows)]
unsafe fn capture(base: usize, list: *const std::ffi::c_void) {
    if list.is_null() {
        if trace_enabled() {
            trace::apply(&[]);
        }
        return;
    }
    // SAFETY: the title passes this layout.
    let objects =
        unsafe { std::ptr::read_unaligned(list.cast::<*const *const std::ffi::c_void>()) };
    let count = unsafe { std::ptr::read_unaligned((list as *const u8).add(8).cast::<u32>()) };
    if objects.is_null() || count == 0 || count > 64 {
        if trace_enabled() {
            trace::apply(&[]);
        }
        return;
    }
    let in_image = |address: usize, size: usize| {
        address >= base && address.saturating_add(size) <= base.saturating_add(IMAGE_MAX)
    };
    let mut traced = Vec::new();
    let do_trace = trace_enabled();
    let now_ms = trigger_clock_ms();
    let mut trigger_updates: Vec<(u32, i32, [u8; 16])> = Vec::new();
    for index in 0..count as usize {
        // SAFETY: checked pointer array.
        let object = unsafe { std::ptr::read_unaligned(objects.add(index)) };
        // The objects are heap allocations; only their vtable and getter
        // have to be in the title image.
        if object.is_null() {
            continue;
        }
        // SAFETY: the object starts with its vtable.
        let vtable = unsafe { std::ptr::read_unaligned(object.cast::<usize>()) };
        if !in_image(vtable, 16) {
            continue;
        }
        // SAFETY: the type getter is the object's second vtable method.
        let getter = unsafe { std::ptr::read_unaligned((vtable as *const usize).add(1)) };
        if !in_image(getter, 1) {
            continue;
        }
        let getter: unsafe extern "system" fn(*const std::ffi::c_void) -> i32 =
            unsafe { std::mem::transmute(getter) };
        // SAFETY: a method of this object's vtable.
        let ty = unsafe { getter(object) };
        // SAFETY: the object has its target at +8 (0/1 rumble motors, 2 L2, 3 R2, 4 lightbar)
        // and its raw PS5 effect bytes from +0x10.
        let target = unsafe { std::ptr::read_unaligned((object as *const u8).add(8).cast::<u32>()) };
        let raw_bytes =
            unsafe { std::ptr::read_unaligned((object as *const u8).add(0x10).cast::<[u8; 16]>()) };
        if do_trace {
            traced.push((target, ty, raw_bytes));
        }
        match target {
            2 | 3 => trigger_updates.push((target, ty, raw_bytes)),
            4 => note_title_light(ty, &raw_bytes),
            _ => {}
        }
    }
    if do_trace {
        trace::apply(&traced);
    }
    if !trigger_updates.is_empty() && enabled() {
        let mut eng = ENGINE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (target, ty, raw) in trigger_updates {
            eng.note_hooked_trigger(now_ms, target, ty, &raw);
        }
    }
}

/// The D-pad hat (low nibble of the first button byte): 0 up, clockwise in
/// eighths, 8 and above centred.
fn hat(value: u8) -> u32 {
    match value & 0xF {
        0 => UP,
        1 => UP | RIGHT,
        2 => RIGHT,
        3 => RIGHT | DOWN,
        4 => DOWN,
        5 => DOWN | LEFT,
        6 => LEFT,
        7 => LEFT | UP,
        _ => 0,
    }
}

/// Face buttons in the first button byte, the rest in the second and third
/// (the PS button and the mute button have no console pad button). Both pads
/// lay the three bytes out alike; the DualShock 4's Share is the
/// DualSense's Create.
const BUTTONS: [(usize, u8, u32); 11] = [
    (0, 0x10, X), // square
    (0, 0x20, A), // cross
    (0, 0x40, B), // circle
    (0, 0x80, Y), // triangle
    (1, 0x01, LEFT_SHOULDER),
    (1, 0x02, RIGHT_SHOULDER),
    (1, 0x10, VIEW), // create
    (1, 0x20, MENU), // options
    (1, 0x40, LEFT_STICK),
    (1, 0x80, RIGHT_STICK),
    (2, 0x02, VIEW), // touchpad click
];

/// The pad in one input report, `None` for a report of another kind.
/// `bluetooth`: the pad is connected over Bluetooth, where the DualSense's
/// full report is 0x31 (one byte further in) and 0x01 is the short report
/// the pad sends before it was asked for the full one. The DualShock 4's
/// 0x01 is the same report over USB and Bluetooth (buttons before the
/// triggers, as in the DualSense's short one), and its full Bluetooth report
/// 0x11 is that two bytes further in; 0x11 is never a USB report, so it
/// needs no transport.
pub(super) fn parse(pad: Sony, report: &[u8], bluetooth: bool) -> Option<PadState> {
    // Offsets of the sticks (LX LY RX RY), the triggers (L2 R2) and the
    // three button bytes.
    let (sticks, triggers, buttons) = match (pad, report.first()?, bluetooth) {
        (Sony::DualSense, 0x01, false) => (1, 5, 8),
        (Sony::DualSense, 0x31, true) => (2, 6, 9),
        (Sony::DualSense, 0x01, true) => (1, 8, 5),
        (Sony::DualShock4, 0x01, _) => (1, 8, 5),
        (Sony::DualShock4, 0x11, _) => (3, 10, 7),
        _ => return None,
    };
    if report.len() < sticks + 4 || report.len() < triggers + 2 || report.len() < buttons + 3 {
        return None;
    }
    let bytes = &report[buttons..buttons + 3];
    // 0 to 255 with 128 centred; down is positive on the pad, up here.
    let axis = |v: u8| ((f32::from(v) - 127.5) / 127.5).clamp(-1.0, 1.0);
    Some(PadState {
        buttons: BUTTONS
            .iter()
            .filter(|&&(byte, mask, _)| bytes[byte] & mask != 0)
            .fold(hat(bytes[0]), |all, &(_, _, bit)| all | bit),
        left_trigger: f32::from(report[triggers]) / 255.0,
        right_trigger: f32::from(report[triggers + 1]) / 255.0,
        left_x: axis(report[sticks]),
        left_y: -axis(report[sticks + 1]),
        right_x: axis(report[sticks + 2]),
        right_y: -axis(report[sticks + 3]),
    })
}

/// Extra non-title button bits extracted from the report when controller bindings
/// (`XIAOHU_PAD_BINDINGS=1`) are active: Create, Touchpad click, PS/Guide, and on
/// full DualSense reports (USB `0x01`, Bluetooth `0x31`) Mute and DualSense Edge
/// Fn/back buttons. On DualShock 4 and short DualSense Bluetooth reports, upper
/// bits of byte 2 hold a frame counter and are ignored.
#[cfg(any(windows, test))]
fn extra_buttons_from_report(pad: Sony, report: &[u8], bluetooth: bool) -> u32 {
    use super::bindings::{
        CREATE_BIT, GUIDE_BIT, MISC_BIT, PADDLE_L1_BIT, PADDLE_L2_BIT, PADDLE_R1_BIT,
        PADDLE_R2_BIT, TOUCHPAD_BIT,
    };
    let Some(&report_id) = report.first() else {
        return 0;
    };
    let buttons_off = match (pad, report_id, bluetooth) {
        (Sony::DualSense, 0x01, false) => 8,
        (Sony::DualSense, 0x31, true) => 9,
        (Sony::DualSense, 0x01, true) => 5,
        (Sony::DualShock4, 0x01, _) => 5,
        (Sony::DualShock4, 0x11, _) => 7,
        _ => return 0,
    };
    let Some(bytes) = report.get(buttons_off..buttons_off + 3) else {
        return 0;
    };
    let mut bits = 0u32;
    if bytes[1] & 0x10 != 0 {
        bits |= CREATE_BIT;
    }
    if bytes[2] & 0x02 != 0 {
        bits |= TOUCHPAD_BIT;
    }
    if bytes[2] & 0x01 != 0 {
        bits |= GUIDE_BIT;
    }
    let full_dualsense = matches!(
        (pad, report_id, bluetooth),
        (Sony::DualSense, 0x01, false) | (Sony::DualSense, 0x31, true)
    );
    if full_dualsense {
        if bytes[2] & 0x04 != 0 {
            bits |= MISC_BIT;
        }
        if bytes[2] & 0x10 != 0 {
            bits |= PADDLE_L2_BIT;
        }
        if bytes[2] & 0x20 != 0 {
            bits |= PADDLE_R2_BIT;
        }
        if bytes[2] & 0x40 != 0 {
            bits |= PADDLE_L1_BIT;
        }
        if bytes[2] & 0x80 != 0 {
            bits |= PADDLE_R1_BIT;
        }
    }
    bits
}

/// How far a DualSense trigger has to travel to read as fully pressed: 95%.
///
/// The Xbox build's input checks ask for a press of very nearly 1.0 in places,
/// and a DualSense trigger often stops a few percent short of its end: from
/// wear or unit to unit, and further under the PS5 build's resistance, which
/// xiaohu adds. Rescaling both triggers unconditionally so 95% of travel reads
/// as 1.0 fixes both hold-both prompts under resistance and prompts without
/// resistance (such as workout reps).
#[cfg(any(windows, test))]
const FULL_PRESS: f32 = 0.95;

/// Rescales both triggers so that [`FULL_PRESS`] of their travel reads as 1.0,
/// keeping the pull proportional below it.
#[cfg(any(windows, test))]
fn full_press_short_of_end(state: &mut PadState) {
    let stretch = |value: f32| (value / FULL_PRESS).min(1.0);
    state.left_trigger = stretch(state.left_trigger);
    state.right_trigger = stretch(state.right_trigger);
}

/// The Bluetooth address in a pairing feature report (0x09, the address at
/// 1..7 on both transports), `None` when it is too short or all zeros.
fn mac(pairing: &[u8]) -> Option<[u8; 6]> {
    let mac: [u8; 6] = pairing.get(1..7)?.try_into().ok()?;
    (mac != [0; 6]).then_some(mac)
}

/// The Bluetooth address in the serial number Windows gives a Bluetooth HID
/// device (twelve hex digits, the first byte first as the address is
/// written; separators allowed), in the pairing report's order (last byte
/// first), `None` for anything else. A DualShock 4 on Bluetooth has no
/// pairing report to ask, and without the address its USB twin is not
/// recognised: only that is lost when this reads nothing.
fn serial_mac(serial: &str) -> Option<[u8; 6]> {
    let digits: Vec<u8> = serial
        .bytes()
        .filter(|c| !matches!(c, b':' | b'-'))
        .map(|c| char::from(c).to_digit(16).map(|d| d as u8))
        .collect::<Option<_>>()?;
    if digits.len() != 12 {
        return None;
    }
    let mut mac = [0u8; 6];
    // Last byte first.
    for (byte, pair) in mac.iter_mut().rev().zip(digits.chunks(2)) {
        *byte = pair[0] << 4 | pair[1];
    }
    (mac != [0; 6]).then_some(mac)
}

/// The DualShock 4 adapter's report while no pad is paired with it: bit 2
/// of byte 31 of its 64-byte USB report, which a pad (wired or through the
/// adapter) leaves clear (as Linux's `hid-sony` reads it).
fn dongle_empty(report: &[u8]) -> bool {
    report.len() >= 64 && report[0] == 0x01 && report[31] & 0x04 != 0
}

/// Whether a listed pad that did not answer the question for its full reports
/// is there all the same: over USB the answer changes nothing, and some copies
/// of a DualShock 4 have none. Over Bluetooth it may be switched off, and
/// the DualShock 4 adapter may have no pad. `described`: by its own
/// description it is a pad ([`described_as_pad`]); one device can list others
/// beside it (a keyboard, a maker's own), which answer nothing either.
fn there_without_answer(answered: bool, bluetooth: bool, dongle: bool, described: bool) -> bool {
    !answered && !bluetooth && !dongle && described
}

/// Whether a HID collection says of itself that it is a joystick or a gamepad
/// (page 1, generic desktop, usage 4 or 5; Sony's pads say 5).
fn described_as_pad(usage_page: u16, usage: u16) -> bool {
    usage_page == 0x01 && matches!(usage, 0x04 | 0x05)
}

/// Whether a HID collection with reports of these lengths can be read as a
/// pad. Sony's pads all have feature reports; a copy without any has nothing to
/// answer with, and is read only as one that does not answer (`silent`).
fn readable(input: u16, feature: u16, described: bool, silent: bool) -> bool {
    input != 0 && (feature != 0 || (described && silent))
}

/// `XIAOHU_PS_SILENT_USB` (alias `VICTORY_PS_SILENT_USB`, default on):
/// [`there_without_answer`].
#[cfg(windows)]
fn reads_silent_usb() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_PS_SILENT_USB", "VICTORY_PS_SILENT_USB").unwrap_or(true)
    })
}

/// CRC-32 (IEEE) as Sony's Bluetooth output reports carry it.
fn crc32(parts: &[&[u8]]) -> u32 {
    let mut crc = !0u32;
    for byte in parts.iter().flat_map(|p| p.iter()) {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

/// The output report that sets the motors (`low` the left, heavy one;
/// `high` the right, light one) and, on a DualSense, the adaptive-trigger
/// effects in `triggers`. Over Bluetooth the report is 78 bytes ending in
/// its CRC (seeded with 0xA2, the HID output header). Windows takes a write
/// as long as the device's longest output report (`length`, 547 bytes for
/// these pads over Bluetooth), so the report is padded with zeros to that
/// after the CRC, which stays at 74.
#[cfg(test)]
pub(super) fn rumble_report(
    pad: Sony,
    bluetooth: bool,
    length: usize,
    low: u16,
    high: u16,
    triggers: Triggers,
) -> Vec<u8> {
    rumble_report_with_lightbar(pad, bluetooth, length, low, high, triggers, None)
}

pub(super) fn rumble_report_with_lightbar(
    pad: Sony,
    bluetooth: bool,
    length: usize,
    low: u16,
    high: u16,
    triggers: Triggers,
    lightbar: Option<[u8; 3]>,
) -> Vec<u8> {
    let (low, high) = ((low >> 8) as u8, (high >> 8) as u8);
    // DualSense USB output report 0x02 is 48 bytes (left trigger ends at byte 32,
    // lightbar RGB ends at byte 47); DualShock 4 USB output report 0x05 is 32 bytes.
    let min_usb = if pad == Sony::DualSense { 48 } else { 32 };
    let mut r = vec![0u8; if bluetooth { 78 } else { length.max(min_usb) }];
    // Where the part both transports share (flags, then the motors) starts.
    let common = match (pad, bluetooth) {
        (Sony::DualSense, false) => {
            r[0] = 0x02;
            1
        }
        (Sony::DualSense, true) => {
            r[0] = 0x31;
            r[1] = 0x00; // sequence 0
            r[2] = 0x10; // the tag Sony's driver sends
            3
        }
        (Sony::DualShock4, false) => {
            r[0] = 0x05;
            1
        }
        (Sony::DualShock4, true) => {
            r[0] = 0x11;
            r[1] = 0xC0; // a HID report, with a CRC
            3
        }
    };
    // DualSense: compatible vibration and haptics select, plus the triggers
    // that carry an effect. DualShock 4: the motors, plus the light bar when it
    // is given a colour.
    r[common] = match pad {
        Sony::DualSense => 0x03,
        Sony::DualShock4 => 0x01,
    };
    let motors = match pad {
        Sony::DualSense => common + 2,
        Sony::DualShock4 => common + 3,
    };
    r[motors] = high;
    r[motors + 1] = low;
    if pad == Sony::DualSense {
        if triggers.right[0] != 0 {
            r[common] |= 0x04;
            r[common + 10..common + 21].copy_from_slice(&triggers.right);
        }
        if triggers.left[0] != 0 {
            r[common] |= 0x08;
            r[common + 21..common + 32].copy_from_slice(&triggers.left);
        }
        if let Some([red, green, blue]) = lightbar
            && r.len() > common + 46
        {
            // DS_OUTPUT_VALID_FLAG1_LIGHTBAR_CONTROL_ENABLE (0x04)
            r[common + 1] |= 0x04;
            r[common + 38] |= 0x02; // lightbar setup enable
            r[common + 41] = 0x02; // enable LEDs immediately
            r[common + 44] = red;
            r[common + 45] = green;
            r[common + 46] = blue;
        }
    }
    if pad == Sony::DualShock4
        && let Some(colour) = lightbar
    {
        r[common] |= 0x02;
        r[motors + 2..motors + 5].copy_from_slice(&colour);
    }
    if bluetooth {
        let crc = crc32(&[&[0xA2], &r[..74]]);
        r[74..].copy_from_slice(&crc.to_le_bytes());
        r.resize(length.max(78), 0);
    }
    r
}

#[cfg(windows)]
pub(super) use host::{hid_paths, pads, pads_into, rest, rumble, stop_rumble_and_wait};
#[cfg(all(windows, test))]
pub(super) use host::test_states;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    Off,
    Auto,
    Both,
}

/// What `XIAOHU_DUALSENSE_HID_WITH_SDL` (alias `VICTORY_DUALSENSE_HID_WITH_SDL`)
/// says, `None` when it says nothing.
#[cfg(windows)]
fn hid_with_sdl_asked() -> Option<bool> {
    static ASKED: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    *ASKED.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_DUALSENSE_HID_WITH_SDL", "VICTORY_DUALSENSE_HID_WITH_SDL")
    })
}

/// `XIAOHU_DUALSENSE_HID_WITH_SDL`: when on, tells SDL3 to ignore Sony PlayStation
/// controllers and wraps SDL with PlayStation HID routing so native HID owns
/// DualSense/DS4 alongside `SDL3.dll`. Off unless asked for, though SDL cannot
/// set the adaptive triggers: a pad that DS4Windows makes of the same DualSense
/// is SDL's then, and nothing tells the two apart, so each press would count twice.
#[cfg(windows)]
pub(super) fn hid_with_sdl_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let asked = hid_with_sdl_asked();
        let on = if_asked(asked);
        tracing::info!(enabled = on, ?asked, "XIAOHU_DUALSENSE_HID_WITH_SDL");
        on
    })
}

/// A second way to read PlayStation pads, beside another source that may have the
/// same pad already, is the player's choice alone: a press that counts twice is
/// worse than a pad, or its triggers, left out.
#[cfg(any(windows, test))]
fn if_asked(asked: Option<bool>) -> bool {
    asked.unwrap_or(false)
}

/// A PlayStation pad's state as SDL has it, with the triggers' full press where
/// the HID reader puts it ([`full_press_short_of_end`]). As SDL gives it with
/// `XIAOHU_DUALSENSE_HID_WITH_SDL=0`.
#[cfg(windows)]
pub(super) fn from_sdl(state: PadState) -> PadState {
    if hid_with_sdl_asked() == Some(false) { state } else { with_full_press(state) }
}

#[cfg(any(windows, test))]
fn with_full_press(mut state: PadState) -> PadState {
    full_press_short_of_end(&mut state);
    state
}

/// `VICTORY_DUALSENSE` (`XIAOHU_DUALSENSE`), named before the DualShock 4 was read
/// and kept for both: `0`/`off` reads no PlayStation pad, `1`/`both` reads them
/// beside XInput's pads, and anything else (`auto`/unset) only while XInput lists none.
#[cfg(windows)]
pub(super) fn mode() -> Mode {
    static MODE: std::sync::LazyLock<Mode> = std::sync::LazyLock::new(|| {
        let raw = first_env(&["XIAOHU_DUALSENSE", "VICTORY_DUALSENSE"]);
        match raw.as_deref().map(str::trim) {
            Some(v) if v.eq_ignore_ascii_case("0") || v.eq_ignore_ascii_case("off") => Mode::Off,
            Some(v) if v.eq_ignore_ascii_case("1") || v.eq_ignore_ascii_case("both") => Mode::Both,
            _ => Mode::Auto,
        }
    });
    *MODE
}

/// Whether these ids, as XInput tells them, are a Microsoft pad of the Xbox One
/// or later. Steam Input and DS4Windows, which turn a PlayStation pad into an
/// Xbox one, make an Xbox 360 pad (`028e`). Other programs can imitate these ids
/// too, so they are no proof. `02ff` is what Windows' own Xbox pad driver says
/// for all pads it drives, other makers' too.
#[cfg(any(windows, test))]
pub(super) fn is_microsofts_own(vendor: u16, product: u16) -> bool {
    vendor == 0x045E
        && matches!(
            product,
            0x02D1 | 0x02DD | 0x02E0 | 0x02E3 | 0x02EA | 0x02FD | 0x02FF | 0x0B00 | 0x0B05 | 0x0B0A
                | 0x0B0C | 0x0B12 | 0x0B13 | 0x0B20 | 0x0B21 | 0x0B22
        )
}

/// `XIAOHU_DUALSENSE_BESIDE_XBOX` (alias `VICTORY_DUALSENSE_BESIDE_XBOX`, default
/// off): [`mode_beside`].
#[cfg(windows)]
pub(super) fn beside_xbox() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        if_asked(xiaohu_core::switch::asked_either(
            "XIAOHU_DUALSENSE_BESIDE_XBOX",
            "VICTORY_DUALSENSE_BESIDE_XBOX",
        ))
    })
}

/// [`Mode::Auto`] reads no PlayStation pad while XInput has one, since that may
/// be the same pad a second time. With the switch both are read when every pad
/// XInput has says it is Microsoft's own. `own`: per slot with an XInput pad,
/// whether it does ([`is_microsofts_own`]).
#[cfg(windows)]
pub(super) fn mode_beside(mode: Mode, own: [Option<bool>; super::PADS]) -> Mode {
    if mode != Mode::Auto || own == [None; super::PADS] {
        return mode;
    }
    let mode = both_if_own(own, beside_xbox());
    if mode == Mode::Auto {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::info!(
                "host pads: PlayStation pads are not read over HID while XInput has a pad that may stand for one (XIAOHU_DUALSENSE=1: both are)"
            );
        });
    }
    mode
}

#[cfg(any(windows, test))]
fn both_if_own(own: [Option<bool>; super::PADS], switch: bool) -> Mode {
    if switch && own.iter().flatten().all(|&own| own) { Mode::Both } else { Mode::Auto }
}

/// Whether a PlayStation pad (DualSense, DualSense Edge or DualShock 4) is
/// connected, read from the HID device paths alone, without opening one:
/// the runner draws PlayStation prompts at the start when it is (unless
/// `XIAOHU_PROMPTS=xbox`).
/// None with `XIAOHU_DUALSENSE=0`, which reads no PlayStation pad.
#[cfg(windows)]
pub(super) fn present() -> bool {
    mode() != Mode::Off && hid_paths().iter().any(|path| in_path(&String::from_utf16_lossy(path)).is_some())
}

/// The PlayStation pad a HID device path names by its vendor and product
/// id: `vid_054c&pid_0ce6` on USB, `vid&0002054c_pid&0ce6` on Bluetooth.
pub(super) fn in_path(path: &str) -> Option<Sony> {
    let path = path.to_ascii_lowercase();
    let hex = |key: &str| -> Option<u16> {
        let at = path.find(key)? + key.len();
        u16::from_str_radix(path.get(at..at + 4)?, 16).ok()
    };
    let vendor = hex("vid_").or_else(|| hex("vid&0002"))?;
    let product = hex("pid_").or_else(|| hex("pid&"))?;
    Sony::of(vendor, product)
}

/// Read every inner slot first: a takeover must release its HID owner before
/// even the lowest vacant slot tries to claim that device in this poll. The
/// release callback receives the new state so it can react only on a real
/// takeover.
#[cfg(any(windows, test))]
pub(super) fn read_xinput_slots<T>(
    mut read: impl FnMut(usize) -> Option<T>,
    mut release_hid: impl FnMut(usize, &T),
) -> [Option<T>; super::PADS] {
    std::array::from_fn(|slot| {
        let state = read(slot);
        if let Some(inner_pad) = state.as_ref() {
            release_hid(slot, inner_pad);
        }
        state
    })
}

/// Keep the device already routed to this slot, or take an unclaimed HID pad.
#[cfg(any(windows, test))]
pub(super) fn hid_for_slot(
    slot: usize,
    pads: &[(u64, PadState)],
    owner: impl Fn(usize) -> u64,
) -> Option<(u64, PadState)> {
    if pads.is_empty() {
        return None;
    }
    let current = owner(slot);
    pads.iter()
        .find(|(id, _)| *id == current)
        .or_else(|| pads.iter().find(|(id, _)| !(0..super::PADS).any(|i| owner(i) == *id)))
        .copied()
}

/// XInput does not identify the corresponding physical HID device. Prefer
/// it in automatic mode. If both sources are requested, retain the slot of
/// every connected HID pad unless that slot has been claimed by XInput.
pub(super) fn slots(
    mode: Mode,
    mut xinput: [Option<PadState>; super::PADS],
    assigned: &mut [Option<u64>; super::PADS],
    hid: impl FnOnce() -> Vec<(u64, PadState)>,
) -> [Option<PadState>; super::PADS] {
    if mode == Mode::Off || mode == Mode::Auto && xinput.iter().any(Option::is_some) {
        assigned.fill(None);
        return xinput;
    }
    let pads = hid();
    for (slot, owner) in xinput.iter_mut().zip(assigned.iter_mut()) {
        if slot.is_none()
            && let Some((_, state)) = pads.iter().find(|(id, _)| Some(*id) == *owner)
        {
            *slot = Some(*state);
        } else {
            *owner = None;
        }
    }
    for (id, state) in pads {
        if assigned.contains(&Some(id)) {
            continue;
        }
        let Some(slot) = xinput.iter().position(Option::is_none) else {
            break;
        };
        xinput[slot] = Some(state);
        assigned[slot] = Some(id);
    }
    xinput
}

#[cfg(windows)]
mod host {
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::sync::{LazyLock, Mutex, Once, PoisonError};
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
        DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, SP_DEVICE_INTERFACE_DATA,
        SP_DEVICE_INTERFACE_DETAIL_DATA_W, SetupDiDestroyDeviceInfoList,
        SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
    };
    use windows_sys::Win32::Devices::HumanInterfaceDevice::{
        HIDD_ATTRIBUTES, HIDP_CAPS, HIDP_STATUS_SUCCESS, HidD_FreePreparsedData,
        HidD_GetAttributes, HidD_GetFeature, HidD_GetHidGuid, HidD_GetPreparsedData,
        HidD_GetSerialNumberString, HidP_GetCaps,
    };
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE,
        INVALID_HANDLE_VALUE, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        ReadFile, WriteFile,
    };
    use windows_sys::Win32::System::IO::{
        CancelIoEx, GetOverlappedResult, GetOverlappedResultEx, OVERLAPPED,
    };
    use windows_sys::Win32::System::Threading::CreateEventW;

    use super::{
        BT_RELEASE_RETRIES, DONGLE, PadState, PadTriggerDriver, SONY, STOPPING, Sony, Triggers,
        clear_triggers_for_exit, described_as_pad, dongle_empty, effect_off, enabled, light_to_send, light_wanted_now,
        full_press_short_of_end, mac, motors_after, output_rests, parse, rest_from,
        rumble_report_with_lightbar, serial_mac, trace, trigger_clock_ms, triggers,
    };

    unsafe extern "C" {
        fn atexit(func: extern "C" fn()) -> i32;
    }

    extern "C" fn exit_release_handler() {
        stop_rumble_and_wait();
    }

    /// Registers a one-shot CRT `atexit` hook so DualSense adaptive triggers
    /// and rumble motors are guaranteed to release cleanly on process exit or
    /// restart even if the caller did not invoke `stop_rumble()` explicitly.
    pub(super) fn register_exit_cleanup() {
        static REGISTERED: Once = Once::new();
        REGISTERED.call_once(|| {
            // SAFETY: valid `extern "C" fn()` callback with static lifetime.
            unsafe {
                let _ = atexit(exit_release_handler);
            }
        });
    }

    /// How often to look for newly connected pads.
    const SCAN: Duration = Duration::from_secs(2);

    /// A pad in full-report mode sends reports all the time (hundreds a
    /// second); this long without one and we ask it whether it is still
    /// there. Over Bluetooth Windows can keep the device after the pad is
    /// switched off or out of range, and a read then waits for ever.
    const QUIET_MS: u32 = 500;

    /// The longest a reader waits for a rumble report to go out before it
    /// gives up on it and reads on.
    const WRITE_MS: u32 = 100;

    struct Pad {
        family: Sony,
        /// This connection's: a pad that reconnects gets a new one.
        id: u64,
        /// Open HID handle (as usize) so shutdown can cancel a blocked `ReadFile`.
        handle: usize,
        path: Vec<u16>,
        /// The pad's Bluetooth address, the same over USB and Bluetooth:
        /// one pad seen through both is opened once.
        mac: Option<[u8; 6]>,
        /// `None` until the first report, and while the pad is silent.
        state: Option<PadState>,
        /// Read although it did not answer at its opening
        /// ([`super::there_without_answer`]).
        mute: bool,
        /// The motor speeds (low, high) the title asked for last; the
        /// reader sends them when they change.
        rumble: (u16, u16),
        /// Whether the pad's hardware motors were last sent non-zero speeds.
        rumble_active: bool,
        /// Whether this pad currently has an active DualSense adaptive-trigger
        /// effect (or pending release) that needs flushing on shutdown.
        triggers_active: bool,
    }

    /// The open pads, in the order they were found.
    static PADS: Mutex<Vec<Pad>> = Mutex::new(Vec::new());
    /// Lock-free count of open pads (fast skip when no PlayStation HID pad is open).
    static PAD_COUNT: AtomicUsize = AtomicUsize::new(0);
    /// Generation bumped whenever any pad's requested rumble changes so reader
    /// threads can skip locking `PADS` on unchanged idle HID reports.
    static RUMBLE_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

    /// `XIAOHU_PS_READ_FAST` (or `VICTORY_PS_READ_FAST`, default ON): avoid
    /// duplicate `trigger_clock_ms()` calls, skip `PADS` mutex on unchanged
    /// HID reports when rumble has not changed, and take a non-blocking
    /// `GetOverlappedResult` on synchronous `ReadFile` completion.
    #[inline]
    fn ps_read_fast() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| {
            let val = std::env::var("XIAOHU_PS_READ_FAST")
                .or_else(|_| std::env::var("VICTORY_PS_READ_FAST"))
                .ok();
            !matches!(
                val.as_deref().map(str::trim),
                Some("0" | "false" | "off" | "no" | "FALSE" | "OFF" | "NO")
            )
        })
    }

    fn lock() -> std::sync::MutexGuard<'static, Vec<Pad>> {
        PADS.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Paths found to be a pad already open over its other transport, with
    /// its address: not opened again on every scan (two feature reports
    /// and a log line each time) while that pad stays open.
    static TWINS: Mutex<Vec<(Vec<u16>, [u8; 6])>> = Mutex::new(Vec::new());

    fn ensure_started() {
        static STARTED: LazyLock<()> = LazyLock::new(|| {
            register_exit_cleanup();
            std::thread::spawn(|| {
                loop {
                    scan();
                    std::thread::sleep(SCAN);
                }
            });
        });
        LazyLock::force(&STARTED);
    }

    fn fill_states_at(pads: &[Pad], out: &mut Vec<(u64, PadState)>, steam: &[Option<Sony>]) {
        out.clear();
        out.extend(pads.iter().filter_map(|pad| {
            let state = pad.state?;
            // Steam does not expose the HID connection id. Drop HID pads of a
            // family only when Steam reports at least as many virtual pads of
            // that family; leave ambiguous groups alone rather than dropping
            // another player. One that neither answers nor reports is no pad
            // anybody plays with; Steam has none for it.
            let hid_count = pads
                .iter()
                .filter(|p| p.family == pad.family && !(p.mute && p.state.is_none()))
                .count();
            let steam_count = steam.iter().filter(|s| **s == Some(pad.family)).count();
            if steam_count > 0 && hid_count <= steam_count {
                return None;
            }
            Some((pad.id, state))
        }));
    }

    /// The open pads' latest states with their connection ids, oldest
    /// connection first, without the pads that are silent or yet to report;
    /// the first call starts looking for them.
    pub(in super::super) fn pads() -> Vec<(u64, PadState)> {
        ensure_started();
        if PAD_COUNT.load(Ordering::Acquire) == 0 {
            return Vec::new();
        }
        lock()
            .iter()
            .filter_map(|pad| Some((pad.id, pad.state?)))
            .collect()
    }

    /// Fills `out` with the open pads' latest states and connection ids,
    /// suppressing a Sony family when Steam reports at least as many virtual
    /// pads of that family; the first call starts looking for them.
    pub(in super::super) fn pads_into(
        out: &mut Vec<(u64, PadState)>,
        steam: [Option<Sony>; super::super::PADS],
    ) {
        ensure_started();
        if PAD_COUNT.load(Ordering::Acquire) == 0 {
            out.clear();
            return;
        }
        let pads = lock();
        fill_states_at(&pads, out, &steam);
    }

    /// What [`pads_into`] gives the source for reporting pads of these connection ids,
    /// families and states under `steam` ([`fill_states_at`]), for routing tests.
    #[cfg(test)]
    pub(in super::super) fn test_states(
        pads: &[(u64, Sony, PadState)],
        steam: &[Option<Sony>],
    ) -> Vec<(u64, PadState)> {
        let pads: Vec<Pad> = pads
            .iter()
            .map(|&(id, family, state)| Pad {
                family,
                id,
                handle: 0,
                path: Vec::new(),
                mac: None,
                state: Some(state),
                mute: false,
                rumble: (0, 0),
                rumble_active: false,
                triggers_active: false,
            })
            .collect();
        let mut out = Vec::new();
        fill_states_at(&pads, &mut out, steam);
        out
    }

    #[cfg(test)]
    #[test]
    fn steam_mirror_keeps_the_other_family_and_restores_hid_on_detach() {
        let pad = |id, family| Pad {
            family,
            id,
            handle: 0,
            path: Vec::new(),
            mac: None,
            state: Some(PadState::default()),
            mute: false,
            rumble: (0, 0),
            rumble_active: false,
            triggers_active: false,
        };
        let mut pads = [pad(1, Sony::DualSense), pad(2, Sony::DualShock4)];
        let mut out = Vec::new();
        let steam = [Some(Sony::DualSense)];
        fill_states_at(&pads, &mut out, &steam);
        assert_eq!(out, [(2, PadState::default())]);
        fill_states_at(&pads, &mut out, &[]);
        assert_eq!(out.len(), 2);
        fill_states_at(&pads, &mut out, &[Some(Sony::DualShock4)]);
        assert_eq!(out, [(1, PadState::default())]);
        // 1 DualSense HID + 2 Steam PS5 routes: hid_count (1) <= steam_count (2) -> HID suppressed.
        fill_states_at(&pads, &mut out, &[steam[0], steam[0]]);
        assert_eq!(out, [(2, PadState::default())]);
        // 2 DualSense HID + 2 Steam PS5 routes: hid_count (2) <= steam_count (2) -> both suppressed.
        pads[1].family = Sony::DualSense;
        fill_states_at(&pads, &mut out, &[steam[0], steam[0]]);
        assert!(out.is_empty());
        // 2 DualSense HID + 1 Steam PS5 route: ambiguous (2 > 1) -> both kept.
        fill_states_at(&pads, &mut out, &steam);
        assert_eq!(out.len(), 2);
        // The same with the second one quiet for a moment, as over Bluetooth.
        pads[1].state = None;
        fill_states_at(&pads, &mut out, &steam);
        assert_eq!(out, [(1, PadState::default())]);
        // One that has never answered nor reported is no second pad.
        pads[1].mute = true;
        fill_states_at(&pads, &mut out, &steam);
        assert!(out.is_empty(), "the one pad comes through Steam alone");
        // It counts once it reports: a copy that is played with.
        pads[1].state = Some(PadState::default());
        fill_states_at(&pads, &mut out, &steam);
        assert_eq!(out.len(), 2);
    }

    #[cfg(test)]
    #[test]
    fn a_pad_without_feature_reports_answers_nothing() {
        // (No device: the question is not even put.)
        assert!(!feature(std::ptr::null_mut(), 0x02, &mut []));
        assert!(!full_reports(std::ptr::null_mut(), Sony::DualShock4, &mut []));
        assert_eq!(address(std::ptr::null_mut(), Sony::DualSense, false, &mut []), None);
    }

    #[cfg(test)]
    #[test]
    fn usb_precedes_the_bluetooth_twin_without_reordering_wired_pads() {
        let path = |s: &str| s.encode_utf16().collect::<Vec<_>>();
        let bt = path("HID#{00001124-0000}_VID&0002054C_PID&0CE6");
        let usb = path("HID#VID_054C&PID_0CE6");
        let ds4 = path("HID#VID_054C&PID_09CC");
        let ordered = discovery_order(vec![
            bt.clone(),
            ds4.clone(),
            path("HID#VID_045E"),
            usb.clone(),
        ]);
        assert_eq!(
            ordered.into_iter().map(|(p, _)| p).collect::<Vec<_>>(),
            [ds4, usb, bt]
        );
    }

    /// Asks pad `id` (a connection id from [`pads`]) to run its motors at
    /// these speeds; its reader sends them with the next report. A pad that
    /// went away is ignored.
    pub(in super::super) fn rumble(id: u64, low: u16, high: u16) {
        if let Some(pad) = lock().iter_mut().find(|pad| pad.id == id) {
            if pad.rumble != (low, high) {
                pad.rumble = (low, high);
                RUMBLE_GEN.fetch_add(1, Ordering::Release);
            }
        }
    }

    /// Asks every open pad to stop its motors and calls `wake` with the handle of
    /// each that has something to let go; whether there was one. `wake` runs under
    /// [`PADS`]: a reader that ends takes its pad out under the same lock before it
    /// closes the handle, whose number Windows may give to another file at once.
    fn rest_and_wake(wake: impl Fn(HANDLE)) -> bool {
        let mut pads = lock();
        let mut woken = false;
        let trig_on = enabled();
        for pad in pads.iter_mut() {
            let needs_flush =
                pad.rumble != (0, 0) || pad.rumble_active || pad.triggers_active || trig_on;
            pad.rumble = (0, 0);
            if needs_flush && pad.handle != 0 {
                wake(pad.handle as HANDLE);
                woken = true;
            }
        }
        RUMBLE_GEN.fetch_add(1, Ordering::Release);
        woken
    }

    #[cfg(test)]
    #[test]
    fn a_reader_is_woken_while_its_pad_cannot_be_closed() {
        // No device: the number of no handle, never used as one.
        let (id, handle) = (u64::MAX, 3usize);
        lock().push(Pad {
            family: Sony::DualSense,
            id,
            handle,
            path: Vec::new(),
            mac: None,
            state: None,
            mute: false,
            rumble: (1, 1),
            rumble_active: true,
            triggers_active: false,
        });
        let woken = std::cell::Cell::new(0);
        let any = rest_and_wake(|asked| {
            if asked as usize == handle {
                woken.set(woken.get() + 1);
                assert!(PADS.try_lock().is_err(), "its reader could close it now");
            }
        });
        let mut pads = lock();
        let at = pads.iter().position(|pad| pad.id == id).unwrap();
        let pad = pads.remove(at);
        assert!(any && woken.get() == 1 && pad.rumble == (0, 0));
    }

    /// Asks every open pad to stop its motors and release any active
    /// DualSense adaptive-trigger effects, cancelling blocked HID reads so
    /// reader threads flush `effect_off()` (`0x05`) immediately (with retries
    /// over Bluetooth), and waits briefly (up to 200 ms) for them to finish.
    pub(in super::super) fn stop_rumble_and_wait() {
        clear_triggers_for_exit();
        let woken = rest_and_wake(|handle| {
            // SAFETY: an open HID handle; cancelling pending I/O wakes a blocked
            // `ReadFile` so the reader writes its exit release report.
            unsafe {
                CancelIoEx(handle, std::ptr::null());
            }
        });
        if !woken {
            return;
        }
        let deadline = Instant::now() + Duration::from_millis(200);
        while Instant::now() < deadline {
            let still_open = lock()
                .iter()
                .any(|pad| pad.handle != 0 && (pad.rumble_active || pad.triggers_active || enabled()));
            if !still_open {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// For a panic that may be caught: every motor and trigger is let go, and the
    /// readers read on. They send it with the next report, so this waits as long
    /// as [`stop_rumble_and_wait`] at most, and for no lock.
    pub(in super::super) fn rest() {
        super::let_triggers_go();
        if let Ok(mut pads) = PADS.try_lock() {
            for pad in pads.iter_mut() {
                pad.rumble = (0, 0);
            }
            RUMBLE_GEN.fetch_add(1, Ordering::Release);
        }
        let shaking = || {
            PADS.try_lock()
                .is_ok_and(|pads| pads.iter().any(|pad| pad.rumble_active || pad.triggers_active))
        };
        let deadline = Instant::now() + Duration::from_millis(200);
        while shaking() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Windows sizes each report buffer for its top-level HID collection.
    /// The calibration and pairing reports use the same feature buffer; an
    /// output report is written as long as `output`, 0 when the pad
    /// declares none (then it does not rumble).
    struct Reports {
        input: Vec<u8>,
        /// Empty with a copy that has none ([`super::readable`]).
        feature: Vec<u8>,
        output: usize,
        /// [`described_as_pad`].
        described: bool,
    }

    impl Reports {
        fn for_device(handle: HANDLE) -> Option<Self> {
            let mut data = 0;
            // SAFETY: the device is open and the output is writable.
            if !unsafe { HidD_GetPreparsedData(handle, &mut data) } {
                return None;
            }
            let mut caps = HIDP_CAPS::default();
            // SAFETY: `data` was obtained above and is released after its last use.
            let status = unsafe { HidP_GetCaps(data, &mut caps) };
            unsafe { HidD_FreePreparsedData(data) };
            let described = described_as_pad(caps.UsagePage, caps.Usage);
            if status != HIDP_STATUS_SUCCESS
                || !super::readable(
                    caps.InputReportByteLength,
                    caps.FeatureReportByteLength,
                    described,
                    super::reads_silent_usb(),
                )
            {
                return None;
            }
            Some(Self {
                input: vec![0; usize::from(caps.InputReportByteLength)],
                feature: vec![0; usize::from(caps.FeatureReportByteLength)],
                output: usize::from(caps.OutputReportByteLength),
                described,
            })
        }
    }

    /// Feature report `id` into `buffer` (its first byte), `false` when the
    /// pad did not answer. A round trip to the pad, so over Bluetooth it also
    /// tells whether the pad is still there.
    fn feature(handle: HANDLE, id: u8, buffer: &mut [u8]) -> bool {
        buffer.fill(0);
        let Some(first) = buffer.first_mut() else {
            return false;
        };
        *first = id;
        // SAFETY: the buffer is as long as we say.
        unsafe { HidD_GetFeature(handle, buffer.as_mut_ptr().cast(), buffer.len() as u32) }
    }

    /// Asks for the calibration report: it switches a pad on Bluetooth to
    /// full reports (DualSense 0x31, DualShock 4 0x11), again after it
    /// reconnected; over USB it changes nothing. `false` when the pad did
    /// not answer.
    fn full_reports(handle: HANDLE, pad: Sony, buffer: &mut [u8]) -> bool {
        feature(handle, pad.full_reports_feature(), buffer)
    }

    /// The pad's Bluetooth address, `None` when it does not tell: from its
    /// pairing report, or for a DualShock 4 on Bluetooth (no pairing report
    /// there) from the serial number Windows gives the device.
    fn address(handle: HANDLE, pad: Sony, bluetooth: bool, buffer: &mut [u8]) -> Option<[u8; 6]> {
        if pad == Sony::DualShock4 && bluetooth {
            let mut serial = [0u16; 128];
            // SAFETY: the buffer is as long as we say, in bytes.
            let ok = unsafe {
                HidD_GetSerialNumberString(
                    handle,
                    serial.as_mut_ptr().cast(),
                    size_of_val(&serial) as u32,
                )
            };
            let end = serial.iter().position(|&c| c == 0).unwrap_or(serial.len());
            return ok
                .then(|| serial_mac(&String::from_utf16_lossy(&serial[..end])))
                .flatten();
        }
        feature(handle, pad.pairing_feature(), buffer)
            .then(|| mac(buffer))
            .flatten()
    }

    /// Writes one output report, waiting at most [`WRITE_MS`] for it;
    /// `false` when it did not go out (the reader then notices a pad that
    /// went away on its own).
    fn write(handle: HANDLE, event: HANDLE, report: &[u8]) -> bool {
        // SAFETY: plain data; only the event is set.
        let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        overlapped.hEvent = event;
        let mut put = 0;
        // SAFETY: the report and `overlapped` outlive the write: every way
        // out below waits for it to end first.
        let started = unsafe {
            WriteFile(
                handle,
                report.as_ptr(),
                report.len() as u32,
                std::ptr::null_mut(),
                &mut overlapped,
            )
        };
        // SAFETY: plain query.
        if started == 0 && unsafe { GetLastError() } != ERROR_IO_PENDING {
            return false;
        }
        // SAFETY: the write started above.
        if unsafe { GetOverlappedResultEx(handle, &overlapped, &mut put, WRITE_MS, 0) } != 0 {
            return true;
        }
        // SAFETY: cancel the write and wait for it to end, so nothing reads
        // the report once we return. It may have gone out just before.
        unsafe {
            CancelIoEx(handle, &overlapped);
            GetOverlappedResult(handle, &overlapped, &mut put, 1) != 0
        }
    }

    // The first path opened owns the connection until it goes away. Windows
    // may list Bluetooth first even with a USB cable attached. Prefer the
    // wired path at discovery when `XIAOHU_DUALSENSE_HID_WITH_SDL=1`, without
    // reopening an already active pad.
    fn discovery_order(paths: Vec<Vec<u16>>) -> Vec<(Vec<u16>, String)> {
        let mut sony: Vec<_> = paths
            .into_iter()
            .filter_map(|path| {
                let lower = String::from_utf16_lossy(&path).to_ascii_lowercase();
                lower.contains("054c").then_some((path, lower))
            })
            .collect();
        sony.sort_by_key(|(_, lower)| lower.contains("{00001124-"));
        sony
    }

    /// Opens the pads not open yet, each with a reader thread.
    fn scan() {
        let paths = hid_paths();
        {
            let pads = lock();
            // A twin whose pad went away is opened again: over USB, say,
            // after the Bluetooth link dropped with the cable still in.
            TWINS
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .retain(|(path, mac)| {
                    paths.contains(path) && pads.iter().any(|pad| pad.mac == Some(*mac))
                });
        }
        let ordered: Vec<(Vec<u16>, String)> = if super::hid_with_sdl_enabled() {
            discovery_order(paths)
        } else {
            paths
                .into_iter()
                .filter_map(|path| {
                    let lower = String::from_utf16_lossy(&path).to_ascii_lowercase();
                    lower.contains("054c").then_some((path, lower))
                })
                .collect()
        };
        for (path, lower) in ordered {
            if lock().iter().any(|pad| pad.path == path)
                || TWINS
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .iter()
                    .any(|(twin, _)| *twin == path)
            {
                continue;
            }
            let Some((handle, mut reports, pad, dongle)) = open(&path) else {
                continue;
            };
            // The Bluetooth HID service in the path; reports longer than USB's
            // 64 bytes are Bluetooth's too.
            let bluetooth = lower.contains("{00001124-") || reports.input.len() > 64;
            let name = pad.name();
            // A paired pad that is switched off can still be listed over
            // Bluetooth, and the DualShock 4 adapter without a pad: it does
            // not answer.
            let answered = full_reports(handle, pad, &mut reports.feature);
            let mute = super::there_without_answer(answered, bluetooth, dongle, reports.described)
                && super::reads_silent_usb();
            if !answered && !mute {
                tracing::debug!(path = %lower, pad = name, "PlayStation pad listed but not answering");
                // SAFETY: just opened, nothing else has it.
                unsafe { CloseHandle(handle) };
                continue;
            }
            let link = Link {
                pad,
                dongle,
                bluetooth,
                mute,
            };
            let mac = address(handle, pad, bluetooth, &mut reports.feature);
            static NEXT_ID: AtomicU64 = AtomicU64::new(0);
            let id = {
                let mut pads = lock();
                let twin = mac.is_some() && pads.iter().any(|pad| pad.mac == mac);
                (!twin).then(|| {
                    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
                    pads.push(Pad {
                        family: pad,
                        id,
                        handle: handle as usize,
                        path: path.clone(),
                        mac,
                        state: None,
                        mute,
                        rumble: (0, 0),
                        rumble_active: false,
                        triggers_active: false,
                    });
                    PAD_COUNT.store(pads.len(), Ordering::Release);
                    id
                })
            };
            let Some(id) = id else {
                tracing::info!(path = %lower, pad = name, bluetooth, "PlayStation pad already open over the other transport");
                if let Some(mac) = mac {
                    TWINS
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push((path, mac));
                }
                // SAFETY: just opened, nothing else has it.
                unsafe { CloseHandle(handle) };
                continue;
            };
            tracing::info!(path = %lower, pad = name, bluetooth, "PlayStation pad connected");
            if mute {
                tracing::info!(
                    pad = name,
                    "this pad does not answer as a pad of Sony's does (a copy?): read all the same, over USB (XIAOHU_PS_SILENT_USB)"
                );
            }
            let raw = handle as usize;
            if let Err(error) = std::thread::Builder::new()
                .name("PlayStation pad reader".into())
                .spawn(move || read(raw as HANDLE, id, link, reports))
            {
                let mut pads = lock();
                pads.retain(|pad| pad.id != id);
                PAD_COUNT.store(pads.len(), Ordering::Release);
                // SAFETY: just opened, and no reader has it.
                unsafe { CloseHandle(handle) };
                tracing::warn!(%error, "could not start a PlayStation pad reader");
            }
        }
    }

    /// What a reader needs to know about its pad.
    #[derive(Clone, Copy)]
    struct Link {
        pad: Sony,
        /// The DualShock 4 adapter, which reports while no pad is paired.
        dongle: bool,
        bluetooth: bool,
        /// Read although it did not answer at its opening
        /// ([`super::there_without_answer`]): not asked again.
        mute: bool,
    }

    /// Reads reports until the pad goes away, then forgets it. Between
    /// reports it sends the pad the motor speeds the title asked for, when
    /// they changed: here rather than on the title's thread, which a write
    /// to a pad that went quiet would hold up.
    fn read(handle: HANDLE, id: u64, link: Link, mut reports: Reports) {
        crate::modules::gameinput::input_thread();
        let Link {
            pad: kind,
            dongle,
            bluetooth,
            mute,
        } = link;
        // Sets the state, and tells the motor speeds the title wants.
        let set = |state: Option<PadState>| {
            lock().iter_mut().find(|pad| pad.id == id).map(|pad| {
                pad.state = state;
                pad.rumble
            })
        };
        // SAFETY: unnamed manual-reset events; no security attributes.
        let (event, wrote) = unsafe {
            (
                CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()),
                CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()),
            )
        };
        // The speeds the pad was sent last (a new connection's motors are
        // still; `None`: not known, see `motors_after`) and the ones the
        // title wants.
        let (mut sent, mut wanted) = (Some((0, 0)), (0, 0));
        let mut failed_stops = 0;
        let ds_triggers_on = kind == Sony::DualSense && enabled();
        let mut driver = PadTriggerDriver::new(ds_triggers_on, bluetooth);
        // The colour this connection's light bar was sent last.
        let mut sent_light = None;
        let mut write_failed = false;
        // When the last write that held the reading up ended.
        let mut rest_ms = None;
        let fast = ps_read_fast();
        let mut last_published: Option<Option<PadState>> = None;
        let mut last_rumble_gen = 0u64;
        let why = 'pad: loop {
            if STOPPING.load(Ordering::Acquire) {
                break 'pad "exiting";
            }
            if event.is_null() {
                break 'pad "no event";
            }
            let new_light = light_to_send(light_wanted_now(), sent_light);
            let need_lightbar = new_light.is_some();
            let rumble_changed = sent != Some(wanted);
            let need_output_check = !fast || ds_triggers_on || rumble_changed || need_lightbar;
            if need_output_check {
                let now_ms = trigger_clock_ms();
                let wanted_triggers = if ds_triggers_on {
                    if fast { super::triggers_at(now_ms) } else { triggers() }
                } else {
                    Triggers::default()
                };
                if !output_rests(rest_ms, now_ms)
                    && let Some(outgoing_triggers) =
                        driver.plan(now_ms, wanted_triggers, rumble_changed, need_lightbar)
                    && reports.output > 0
                    && !wrote.is_null()
                {
                    let report = rumble_report_with_lightbar(
                        kind,
                        bluetooth,
                        reports.output,
                        wanted.0,
                        wanted.1,
                        outgoing_triggers,
                        new_light.or(sent_light),
                    );
                    let ok = write(handle, wrote, &report);
                    rest_ms = rest_from(ok, now_ms, trigger_clock_ms());
                    sent = motors_after(ok, wanted, &mut failed_stops);
                    if ok {
                        sent_light = new_light.or(sent_light);
                    } else if !write_failed && !STOPPING.load(Ordering::Acquire) {
                        write_failed = true;
                        tracing::info!(
                            pad = kind.name(),
                            bluetooth,
                            "a PlayStation pad rumble report did not go out"
                        );
                    }
                    driver.commit(now_ms, outgoing_triggers, ok);
                    if ok && (outgoing_triggers.left[0] != 0 || outgoing_triggers.right[0] != 0) {
                        trace::hid("update", bluetooth, outgoing_triggers);
                    }
                    if let Some(pad) = lock().iter_mut().find(|pad| pad.id == id) {
                        pad.rumble_active = sent != Some((0, 0));
                        if kind == Sony::DualSense {
                            pad.triggers_active = driver.any_active();
                        }
                    }
                }
            }
            if STOPPING.load(Ordering::Acquire) {
                break 'pad "exiting";
            }
            // SAFETY: plain data; only the event is set.
            let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
            overlapped.hEvent = event;
            let mut got = 0;
            // SAFETY: the buffer and `overlapped` outlive the read: every way
            // out below waits for it to end first.
            let started = unsafe {
                ReadFile(
                    handle,
                    reports.input.as_mut_ptr(),
                    reports.input.len() as u32,
                    std::ptr::null_mut(),
                    &mut overlapped,
                )
            };
            // SAFETY: plain query.
            if started == 0 && unsafe { GetLastError() } != ERROR_IO_PENDING {
                break 'pad if STOPPING.load(Ordering::Acquire) {
                    "exiting"
                } else {
                    "read failed"
                };
            }
            if fast && started != 0 {
                // Synchronous completion: fetch transferred length without entering
                // the timed `GetOverlappedResultEx` wait path.
                // SAFETY: `ReadFile` completed synchronously on `overlapped`.
                if unsafe { GetOverlappedResult(handle, &overlapped, &mut got, 0) } == 0 {
                    break 'pad if STOPPING.load(Ordering::Acquire) {
                        "exiting"
                    } else {
                        "read failed"
                    };
                }
                if got == 0 {
                    break 'pad "read nothing";
                }
            } else {
                loop {
                    // SAFETY: the read started above.
                    let done =
                        unsafe { GetOverlappedResultEx(handle, &overlapped, &mut got, QUIET_MS, 0) };
                    if done != 0 {
                        if got == 0 {
                            break 'pad "read nothing";
                        }
                        break;
                    }
                    // SAFETY: plain query.
                    if unsafe { GetLastError() } != WAIT_TIMEOUT {
                        break 'pad if STOPPING.load(Ordering::Acquire) {
                            "exiting"
                        } else {
                            "read failed"
                        };
                    }
                    if STOPPING.load(Ordering::Acquire) {
                        // SAFETY: cancel the read and wait for it to end before leaving.
                        unsafe {
                            CancelIoEx(handle, &overlapped);
                            GetOverlappedResult(handle, &overlapped, &mut got, 1);
                        }
                        break 'pad "exiting";
                    }
                    // Silent: whatever was held is not held any more, and the
                    // pad may be gone without the read failing.
                    last_published = Some(None);
                    set(None);
                    if !mute && !full_reports(handle, kind, &mut reports.feature) {
                        // SAFETY: cancel the read and wait for it to end, so
                        // nothing writes into the input buffer once we return.
                        unsafe {
                            CancelIoEx(handle, &overlapped);
                            GetOverlappedResult(handle, &overlapped, &mut got, 1);
                        }
                        break 'pad "not answering";
                    }
                }
            }
            let report = &reports.input[..got as usize];
            // The adapter without a pad: nothing held, and no pad listed.
            let state = if dongle && dongle_empty(report) {
                Some(None)
            } else {
                parse(kind, report, bluetooth).map(|mut state| {
                    if kind == Sony::DualSense {
                        full_press_short_of_end(&mut state);
                    }
                    if super::super::bindings::reads_extra() {
                        state.buttons |= super::extra_buttons_from_report(kind, report, bluetooth);
                    }
                    Some(state)
                })
            };
            if let Some(state) = state {
                let rgen = RUMBLE_GEN.load(Ordering::Acquire);
                if !fast || last_published != Some(state) || rgen != last_rumble_gen {
                    if let Some(asked) = set(state) {
                        wanted = asked;
                    }
                    last_published = Some(state);
                    last_rumble_gen = rgen;
                }
            }
        };
        // Cleanly release motors and any active DualSense adaptive triggers on
        // exit or disconnect. Over Bluetooth re-send the release report so a
        // dropped packet never leaves the pad stiff.
        if reports.output > 0 && !wrote.is_null() {
            let need_trigger_release =
                ds_triggers_on && (STOPPING.load(Ordering::Acquire) || driver.any_active());
            if need_trigger_release {
                let off = Triggers {
                    left: effect_off(),
                    right: effect_off(),
                };
                let report = rumble_report_with_lightbar(
                    kind,
                    bluetooth,
                    reports.output,
                    0,
                    0,
                    off,
                    None,
                );
                let attempts = if bluetooth {
                    usize::from(BT_RELEASE_RETRIES) + 1
                } else {
                    1
                };
                for attempt in 0..attempts {
                    let _ = write(handle, wrote, &report);
                    if attempt == 0 {
                        trace::hid("exit_release", bluetooth, off);
                    }
                    if attempt + 1 < attempts {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                }
            } else if STOPPING.load(Ordering::Acquire) && sent != Some((0, 0)) {
                let report = rumble_report_with_lightbar(
                    kind,
                    bluetooth,
                    reports.output,
                    0,
                    0,
                    Triggers::default(),
                    None,
                );
                let _ = write(handle, wrote, &report);
            }
        }
        tracing::info!(
            why,
            pad = kind.name(),
            bluetooth,
            "PlayStation pad disconnected"
        );
        {
            let mut pads = lock();
            pads.retain(|pad| pad.id != id);
            PAD_COUNT.store(pads.len(), Ordering::Release);
        }
        // SAFETY: ours, and nothing uses them any more.
        unsafe {
            for event in [event, wrote] {
                if !event.is_null() {
                    CloseHandle(event);
                }
            }
            CloseHandle(handle);
        }
    }

    /// The pad at `path` opened for reading and writing, which pad it is and
    /// whether it is the DualShock 4 adapter; `None` when it is something
    /// else or cannot be opened.
    fn open(path: &[u16]) -> Option<(HANDLE, Reports, Sony, bool)> {
        let mut name = path.to_vec();
        name.push(0);
        // SAFETY: a terminated path; no security attributes or template.
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut attributes = HIDD_ATTRIBUTES {
            Size: size_of::<HIDD_ATTRIBUTES>() as u32,
            ..Default::default()
        };
        // SAFETY: an open device and room for its attributes.
        let ours = unsafe { HidD_GetAttributes(handle, &mut attributes) }
            .then(|| Sony::of(attributes.VendorID, attributes.ProductID))
            .flatten();
        if let Some(pad) = ours
            && let Some(reports) = Reports::for_device(handle)
        {
            let dongle = attributes.VendorID == SONY && attributes.ProductID == DONGLE;
            return Some((handle, reports, pad, dongle));
        }
        // SAFETY: just opened.
        unsafe { CloseHandle(handle) };
        None
    }

    /// The device paths of the HID devices present, without terminators
    /// (also [`super::super::generic`]'s scan).
    pub(in super::super) fn hid_paths() -> Vec<Vec<u16>> {
        let mut paths = Vec::new();
        // SAFETY: plain queries into buffers we own; the list is destroyed
        // before returning.
        unsafe {
            let mut guid = std::mem::zeroed();
            HidD_GetHidGuid(&mut guid);
            let set = SetupDiGetClassDevsW(
                &guid,
                std::ptr::null(),
                std::ptr::null_mut(),
                DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
            );
            if set == INVALID_HANDLE_VALUE as isize {
                return paths;
            }
            for index in 0.. {
                let mut interface = SP_DEVICE_INTERFACE_DATA {
                    cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
                    ..std::mem::zeroed()
                };
                if SetupDiEnumDeviceInterfaces(set, std::ptr::null(), &guid, index, &mut interface)
                    == 0
                {
                    break;
                }
                let mut size = 0;
                SetupDiGetDeviceInterfaceDetailW(
                    set,
                    &interface,
                    std::ptr::null_mut(),
                    0,
                    &mut size,
                    std::ptr::null_mut(),
                );
                if size == 0 {
                    continue;
                }
                // u64s keep the detail's alignment.
                let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
                let detail = buffer
                    .as_mut_ptr()
                    .cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
                (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
                if SetupDiGetDeviceInterfaceDetailW(
                    set,
                    &interface,
                    detail,
                    size,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                ) == 0
                {
                    continue;
                }
                let start = std::ptr::addr_of!((*detail).DevicePath).cast::<u16>();
                let room = (size as usize
                    - std::mem::offset_of!(SP_DEVICE_INTERFACE_DETAIL_DATA_W, DevicePath))
                    / 2;
                let wide = std::slice::from_raw_parts(start, room);
                let end = wide.iter().position(|&c| c == 0).unwrap_or(room);
                paths.push(wide[..end].to_vec());
            }
            SetupDiDestroyDeviceInfoList(set);
        }
        paths
    }
}

#[cfg(test)]
mod tests {
    /// A pad whose output does not go out is still read between the tries.
    #[test]
    fn output_rests_after_a_report_that_did_not_go_out() {
        use super::{WRITE_REST_MS, output_rests};
        assert!(!output_rests(None, 0));
        assert!(output_rests(Some(1_000), 1_000));
        assert!(output_rests(Some(1_000), 1_000 + WRITE_REST_MS - 1));
        assert!(!output_rests(Some(1_000), 1_000 + WRITE_REST_MS));
    }

    #[test]
    fn only_a_usb_pad_is_read_without_an_answer() {
        use super::{described_as_pad, readable, there_without_answer};
        // A gamepad, as a DualSense says of itself, and a joystick.
        assert!(described_as_pad(0x01, 0x05) && described_as_pad(0x01, 0x04));
        for (page, usage, what) in [
            (0x01, 0x06, "a keyboard"),
            (0x01, 0x02, "a mouse"),
            (0x0C, 0x01, "a headset's keys"),
            (0x0C, 0x05, "usage 5 of another page"),
            (0xFF00, 0x01, "a maker's own"),
        ] {
            let described = described_as_pad(page, usage);
            assert!(!there_without_answer(false, false, false, described), "{what}");
            assert!(!readable(64, 0, described, true), "{what}");
            // One that answers is taken as before.
            assert!(readable(64, 64, described, true), "{what}");
        }
        // No feature reports at all: nothing to answer with.
        assert!(readable(64, 0, true, true));
        assert!(!readable(64, 0, true, false), "switched off");
        assert!(!readable(0, 64, true, true), "nothing to read");
        for (answered, bluetooth, dongle, read) in [
            (false, false, false, true),
            (false, false, true, false),
            (false, true, false, false),
            (false, true, true, false),
            // One that answers is none of these.
            (true, false, false, false),
            (true, false, true, false),
            (true, true, false, false),
            (true, true, true, false),
        ] {
            assert_eq!(
                there_without_answer(answered, bluetooth, dongle, true),
                read,
                "answered {answered}, bluetooth {bluetooth}, dongle {dongle}"
            );
        }
    }

    /// One that went out, but took as long, holds the reading up as much.
    #[test]
    fn output_rests_after_a_slow_report_too() {
        use super::{WRITE_SLOW_MS, rest_from};
        assert_eq!(rest_from(true, 1_000, 1_000 + WRITE_SLOW_MS - 1), None);
        assert_eq!(rest_from(true, 1_000, 1_000 + WRITE_SLOW_MS), Some(1_000 + WRITE_SLOW_MS));
        assert_eq!(rest_from(false, 1_000, 1_000), Some(1_000));
    }

    /// A report given up may have reached the pad: when the title ends the
    /// effect before the next try, the motors are stopped all the same.
    #[test]
    fn a_report_given_up_is_followed_by_a_stop() {
        use super::{STOP_TRIES, motors_after};
        let still = Some((0, 0));
        let mut failed_stops = 0;
        assert_eq!(motors_after(true, (900, 800), &mut failed_stops), Some((900, 800)));
        // Not known: whatever the title wants next is sent, a stop as well.
        assert_eq!(motors_after(false, (900, 800), &mut failed_stops), None);
        for _ in 1..STOP_TRIES {
            assert_eq!(motors_after(false, (0, 0), &mut failed_stops), None);
        }
        // A pad that takes no output is left alone in the end.
        assert_eq!(motors_after(false, (0, 0), &mut failed_stops), still);
        // The next effect starts the count again.
        assert_eq!(motors_after(false, (1, 0), &mut failed_stops), None);
        assert_eq!(motors_after(false, (0, 0), &mut failed_stops), None);
        assert_eq!(motors_after(true, (0, 0), &mut failed_stops), still);
        assert_eq!(failed_stops, 0);
    }

    /// A DualSense trigger that stops a few percent short of its end reads as
    /// fully pressed whether or not resistance is active, and the pull stays
    /// proportional below that.
    #[test]
    fn a_trigger_reads_full_a_little_before_its_end() {
        use super::super::PadState;
        use super::full_press_short_of_end;
        let read = |left: u8, right: u8| {
            let mut state = PadState {
                left_trigger: f32::from(left) / 255.0,
                right_trigger: f32::from(right) / 255.0,
                ..PadState::default()
            };
            full_press_short_of_end(&mut state);
            (state.left_trigger, state.right_trigger)
        };

        // Triggers stopping just short of 255 (243-249) and full 255 both read 1.0.
        assert_eq!(read(243, 255), (1.0, 1.0));
        assert_eq!(read(249, 243), (1.0, 1.0));
        // Proportional below the full point, and at rest stays at rest.
        let (short, rest) = read(242, 0);
        assert!(
            short < 1.0 && (short - 242.0 / 255.0 / 0.95).abs() < 1e-6,
            "{short}"
        );
        assert_eq!(rest, 0.0);
        let (half, _) = read(121, 0);
        assert!((half - 121.0 / 255.0 / 0.95).abs() < 1e-6, "{half}");
    }
    #[test]
    fn a_playstation_pad_is_found_by_its_device_path() {
        use super::{Sony, in_path};
        let usb = r"\\?\HID#VID_054C&PID_0CE6&MI_03#8&1a2b3c&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        let bluetooth = r"\\?\hid#{00001124-0000-1000-8000-00805f9b34fb}_vid&0002054c_pid&0ce6#9&2b3c4d&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        let edge = r"\\?\HID#VID_054C&PID_0DF2#7&aa&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        let ds4 = r"\\?\HID#VID_054C&PID_09CC#7&bb&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        let xbox = r"\\?\HID#VID_045E&PID_0B13&IG_00#7&cc&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        let sony_other = r"\\?\HID#VID_054C&PID_1234#7&dd&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        assert_eq!(in_path(usb), Some(Sony::DualSense));
        assert_eq!(in_path(bluetooth), Some(Sony::DualSense));
        assert_eq!(in_path(edge), Some(Sony::DualSense));
        assert_eq!(in_path(ds4), Some(Sony::DualShock4));
        assert_eq!(in_path(xbox), None);
        assert_eq!(in_path(sony_other), None);
        // Sony headphones share the vendor id: not a pad.
        let headphones = r"\\?\hid#{0000111e-0000-1000-8000-00805f9b34fb}_vid&0002054c_pid&0d58#a&2&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        assert_eq!(in_path(headphones), None);
        assert_eq!(in_path("no ids here"), None);
    }

    use super::*;

    #[test]
    fn automatic_input_prefers_the_remapper_in_any_slot_and_falls_back_to_hid() {
        let physical = PadState {
            buttons: A,
            ..PadState::default()
        };
        let remapped = PadState {
            buttons: Y,
            ..PadState::default()
        };
        let mut assigned = [None; super::super::PADS];
        let none = [None; super::super::PADS];
        let xinput = [None, None, Some(remapped), None];

        assert_eq!(
            slots(Mode::Auto, none, &mut assigned, || vec![(1, physical)])[0],
            Some(physical)
        );
        assert_eq!(
            slots(Mode::Auto, xinput, &mut assigned, || panic!(
                "HID not needed"
            )),
            xinput
        );
        assert_eq!(
            slots(Mode::Off, none, &mut assigned, || panic!("HID disabled")),
            none
        );
        assert_eq!(
            slots(Mode::Auto, none, &mut assigned, || vec![(2, physical)])[0],
            Some(physical)
        );
    }

    #[test]
    fn a_dualsense_plays_beside_an_xbox_pad_that_cannot_be_its_double() {
        let sony = PadState { buttons: A, ..PadState::default() };
        let xbox = PadState { buttons: Y, ..PadState::default() };
        let xinput = [Some(xbox), None, None, None];
        let read = |ids: (u16, u16), switch: bool| {
            let own = [Some(is_microsofts_own(ids.0, ids.1)), None, None, None];
            let mut assigned = [None; super::super::PADS];
            slots(both_if_own(own, switch), xinput, &mut assigned, || vec![(1, sony)])
        };
        // An Xbox Series pad over Bluetooth, and by Windows' own driver.
        for ids in [(0x045E, 0x0B13), (0x045E, 0x02FF)] {
            assert_eq!(read(ids, true), [Some(xbox), Some(sony), None, None], "{ids:04x?}");
            assert_eq!(read(ids, false), xinput, "as before with the switch off");
        }
        // What the programs make of a PlayStation pad, Steam's own, and no ids.
        for ids in [(0x045E, 0x028E), (0x28DE, 0x11FF), (0, 0)] {
            assert_eq!(read(ids, true), xinput, "{ids:04x?}");
        }
        // One of them beside a real one: it may be the DualSense's.
        assert_eq!(both_if_own([Some(true), Some(false), None, None], true), Mode::Auto);
    }

    #[test]
    fn no_pad_is_read_a_second_way_unless_the_player_asks_for_it() {
        // DS4Windows and the like make an Xbox pad of the DualSense: with both
        // read, each press would count twice.
        assert!(!if_asked(None));
        assert!(!if_asked(Some(false)));
        assert!(if_asked(Some(true)));
        for (name, alias, on) in [
            ("XIAOHU_DUALSENSE_BESIDE_XBOX", "VICTORY_DUALSENSE_BESIDE_XBOX", beside_xbox as fn() -> bool),
            ("XIAOHU_DUALSENSE_HID_WITH_SDL", "VICTORY_DUALSENSE_HID_WITH_SDL", hid_with_sdl_enabled as fn() -> bool),
        ] {
            if std::env::var_os(name).is_none() && std::env::var_os(alias).is_none() {
                assert!(!on(), "{name}: off when unset");
            }
        }
    }

    #[test]
    fn a_surviving_hid_pad_keeps_its_slot_through_disconnect_and_reconnect() {
        let a = PadState {
            buttons: A,
            ..PadState::default()
        };
        let b = PadState {
            buttons: B,
            ..PadState::default()
        };
        let x = PadState {
            buttons: X,
            ..PadState::default()
        };
        let xinput = [None, Some(x), None, None];
        let mut assigned = [None; super::super::PADS];
        assert_eq!(
            slots(Mode::Both, xinput, &mut assigned, || vec![(7, a), (8, b)]),
            [Some(a), Some(x), Some(b), None]
        );
        assert_eq!(
            slots(Mode::Both, xinput, &mut assigned, || vec![(8, b)]),
            [None, Some(x), Some(b), None]
        );
        assert_eq!(
            slots(Mode::Both, xinput, &mut assigned, || vec![(8, b), (9, a)]),
            [Some(a), Some(x), Some(b), None]
        );
    }

    #[test]
    fn the_pairing_report_holds_the_address() {
        let mut pairing = [0u8; 20];
        pairing[0] = 0x09;
        pairing[1..7].copy_from_slice(&[1, 2, 3, 4, 5, 6]);
        assert_eq!(mac(&pairing), Some([1, 2, 3, 4, 5, 6]));
        // a pad that answered with nothing cannot be told apart
        assert_eq!(mac(&[0x09; 1]), None);
        assert_eq!(mac(&[0x09, 0, 0, 0, 0, 0, 0]), None);
    }

    #[test]
    fn a_usb_report_reads_as_a_pad() {
        let mut report = [0u8; 64];
        report[0] = 0x01;
        report[1..5].copy_from_slice(&[0, 255, 128, 128]); // left stick: left, down
        report[5] = 255; // L2
        report[8] = 0x20 | 2; // cross, D-pad right
        report[9] = 0x20 | 0x01; // options, L1
        let pad = parse(Sony::DualSense, &report, false).unwrap();
        assert_eq!(pad.buttons, A | RIGHT | MENU | LEFT_SHOULDER);
        assert_eq!(
            (pad.left_x, pad.left_y, pad.left_trigger),
            (-1.0, -1.0, 1.0)
        );
        assert!(pad.right_x.abs() < 0.01 && pad.right_y.abs() < 0.01);
    }

    #[test]
    fn bluetooth_reports_read_one_byte_further_in() {
        let mut report = [0u8; 78];
        report[0] = 0x31;
        report[2..6].copy_from_slice(&[128, 0, 255, 128]); // left up, right right
        report[7] = 255; // R2
        report[9] = 0x80 | 8; // triangle, D-pad centred
        let pad = parse(Sony::DualSense, &report, true).unwrap();
        assert_eq!(pad.buttons, Y);
        assert_eq!(
            (pad.left_y, pad.right_x, pad.right_trigger),
            (1.0, 1.0, 1.0)
        );
        // the same bytes over USB are not a pad report
        assert_eq!(parse(Sony::DualSense, &report, false), None);
    }

    #[test]
    fn the_short_bluetooth_report_reads_too() {
        let mut report = [0u8; 78];
        report[0] = 0x01;
        report[1..5].copy_from_slice(&[128; 4]);
        report[5] = 0x40 | 4; // circle, D-pad down
        report[7] = 0x02; // touchpad click
        report[8] = 128; // L2 halfway
        let pad = parse(Sony::DualSense, &report, true).unwrap();
        assert_eq!(pad.buttons, B | DOWN | VIEW);
        assert!((pad.left_trigger - 0.5).abs() < 0.01);
    }

    // Ported from VIscosity's hid.rs tests (commit d8db7a0), adapted to
    // this reader: sticks centre at 127.5 here, so 128 reads as nearly 0.

    /// A DualSense USB report: sticks, triggers, counter, three button
    /// bytes, the rest zero.
    fn dualsense_usb(sticks: [u8; 4], triggers: [u8; 2], buttons: [u8; 3]) -> Vec<u8> {
        let mut r = vec![0u8; 64];
        r[0] = 0x01;
        r[1..5].copy_from_slice(&sticks);
        r[5..7].copy_from_slice(&triggers);
        r[8..11].copy_from_slice(&buttons);
        r
    }

    fn at_rest(v: f32) -> bool {
        v.abs() < 0.01
    }

    #[test]
    fn a_dualsense_on_usb_reads_as_a_console_pad() {
        // Cross, R1, Options, D-pad down-left; left stick fully up and
        // left, right stick at rest, L2 full.
        let r = dualsense_usb([0, 0, 128, 128], [255, 0], [0x20 | 5, 0x02 | 0x20, 0]);
        let pad = parse(Sony::DualSense, &r, false).unwrap();
        assert_eq!(pad.buttons, A | RIGHT_SHOULDER | MENU | DOWN | LEFT);
        assert_eq!((pad.left_x, pad.left_y), (-1.0, 1.0));
        assert!(at_rest(pad.right_x) && at_rest(pad.right_y));
        assert_eq!((pad.left_trigger, pad.right_trigger), (1.0, 0.0));
    }

    #[test]
    fn a_dualsense_on_bluetooth_reads_in_both_report_forms() {
        // The full report: the USB layout one byte later.
        let usb = dualsense_usb([255, 255, 0, 255], [0, 128], [0x80 | 8, 0x40, 0x02]);
        let mut full = vec![0x31, 0x00];
        full.extend(&usb[1..]);
        full.resize(78, 0);
        let pad = parse(Sony::DualSense, &full, true).unwrap();
        assert_eq!(pad, parse(Sony::DualSense, &usb, false).unwrap());
        assert_eq!(pad.buttons, Y | LEFT_STICK | VIEW);
        assert_eq!(
            (pad.left_x, pad.left_y, pad.right_x, pad.right_y),
            (1.0, -1.0, -1.0, -1.0)
        );
        // The short report before the full ones are asked for: buttons
        // before triggers.
        let short = [0x01, 128, 128, 128, 128, 0x10, 0x01, 0, 0, 255];
        let pad = parse(Sony::DualSense, &short, true).unwrap();
        assert_eq!(pad.buttons, X | UP | LEFT_SHOULDER);
        assert_eq!(pad.right_trigger, 1.0);
    }

    #[test]
    fn a_dualshock_4_reads_on_usb_and_bluetooth() {
        let mut usb = vec![0u8; 64];
        usb[0] = 0x01;
        usb[1..5].copy_from_slice(&[128, 128, 255, 0]);
        usb[5] = 0x40 | 2; // circle, D-pad right
        usb[6] = 0x10 | 0x80; // share, R3
        usb[7] = 0x02; // touchpad click
        usb[8] = 0;
        usb[9] = 255;
        let pad = parse(Sony::DualShock4, &usb, false).unwrap();
        assert_eq!(pad.buttons, B | RIGHT | VIEW | RIGHT_STICK);
        assert_eq!(
            (pad.right_x, pad.right_y, pad.right_trigger),
            (1.0, 1.0, 1.0)
        );
        assert!(at_rest(pad.left_x) && at_rest(pad.left_y) && pad.left_trigger == 0.0);
        // The same 0x01 report on Bluetooth, before the full ones: the 10
        // bytes the pad sends then.
        assert_eq!(parse(Sony::DualShock4, &usb[..10], true), Some(pad));
        // The full Bluetooth report: two bytes further in.
        let mut bt = vec![0x11, 0xC0, 0x00];
        bt.extend(&usb[1..]);
        bt.resize(547, 0);
        assert_eq!(parse(Sony::DualShock4, &bt, true), Some(pad));
        // Reports that are not input state, or too short.
        assert_eq!(parse(Sony::DualShock4, &[0x05, 0, 0], false), None);
        assert_eq!(parse(Sony::DualShock4, &usb[..9], false), None);
        assert_eq!(parse(Sony::DualSense, &[], false), None);
        // A DualShock 4 report is not a DualSense's, nor the other way.
        assert_eq!(parse(Sony::DualSense, &bt, true), None);
        assert_eq!(parse(Sony::DualShock4, &[0x31; 78], true), None);
    }

    #[test]
    fn extra_buttons_decode_dualsense_edge_and_ignore_short_bt_counter() {
        use super::super::bindings::{
            CREATE_BIT, GUIDE_BIT, MISC_BIT, PADDLE_L1_BIT, PADDLE_L2_BIT, PADDLE_R1_BIT,
            PADDLE_R2_BIT, TOUCHPAD_BIT,
        };
        let mut usb = [0u8; 64];
        usb[0] = 0x01;
        usb[9] = 0x10; // Create
        usb[10] = 0x01 | 0x02 | 0x04 | 0x10 | 0x20 | 0x40 | 0x80; // PS, touch, mute, Edge Fn & back
        assert_eq!(
            extra_buttons_from_report(Sony::DualSense, &usb, false),
            CREATE_BIT
                | GUIDE_BIT
                | TOUCHPAD_BIT
                | MISC_BIT
                | PADDLE_L2_BIT
                | PADDLE_R2_BIT
                | PADDLE_L1_BIT
                | PADDLE_R1_BIT
        );

        // Short Bluetooth report: upper 6 bits of byte 2 are a frame counter, not Edge/mute buttons.
        let mut short_bt = [0u8; 10];
        short_bt[0] = 0x01;
        short_bt[6] = 0x10; // Create
        short_bt[7] = 0x01 | 0x02 | 0xFC; // PS + touchpad + counter bits
        assert_eq!(
            extra_buttons_from_report(Sony::DualSense, &short_bt, true),
            CREATE_BIT | GUIDE_BIT | TOUCHPAD_BIT
        );
    }

    #[test]
    fn the_adapter_without_a_pad_reads_as_no_pad() {
        let mut report = [0u8; 64];
        report[0] = 0x01;
        assert!(!dongle_empty(&report));
        report[31] = 0x04;
        assert!(dongle_empty(&report));
        // only the 64-byte USB report says so
        assert!(!dongle_empty(&report[..32]));
    }

    #[test]
    fn a_bluetooth_serial_number_holds_the_address_last_byte_first() {
        let pairing = Some([0x56, 0x34, 0x12, 0xEF, 0xCD, 0xAB]);
        assert_eq!(serial_mac("abcdef123456"), pairing);
        assert_eq!(serial_mac("AB:CD:EF:12:34:56"), pairing);
        assert_eq!(serial_mac("ab-cd-ef-12-34-56"), pairing);
        assert_eq!(serial_mac("000000000000"), None);
        assert_eq!(serial_mac("abcdef12345"), None);
        assert_eq!(serial_mac("abcdef1234567"), None);
        assert_eq!(serial_mac("Wireless Controller"), None);
        assert_eq!(serial_mac(""), None);
    }

    #[test]
    fn the_crc_is_ieee_crc_32() {
        assert_eq!(crc32(&[b"1234", b"56789"]), 0xCBF4_3926);
    }

    #[test]
    fn rumble_reports_put_the_motors_where_sony_reads_them() {
        let r = rumble_report(Sony::DualSense, false, 48, 0xFF00, 0x8000, Triggers::default());
        assert_eq!(r.len(), 48);
        assert_eq!(&r[..5], &[0x02, 0x03, 0x00, 0x80, 0xFF]);
        let r = rumble_report(Sony::DualShock4, false, 32, 0x1000, 0x2000, Triggers::default());
        assert_eq!(r.len(), 32);
        assert_eq!(&r[..6], &[0x05, 0x01, 0x00, 0x00, 0x20, 0x10]);
        // Over Bluetooth the CRC ends the 78-byte report however long the
        // write is.
        for pad in [Sony::DualSense, Sony::DualShock4] {
            for length in [78, 547] {
                let r = rumble_report(pad, true, length, 0xFFFF, 0, Triggers::default());
                assert_eq!(r.len(), length);
                let crc = crc32(&[&[0xA2], &r[..74]]);
                assert_eq!(&r[74..78], &crc.to_le_bytes());
                assert!(r[78..].iter().all(|&b| b == 0));
            }
        }
        let r = rumble_report(Sony::DualSense, true, 547, 0xFFFF, 0, Triggers::default());
        assert_eq!(&r[..7], &[0x31, 0x00, 0x10, 0x03, 0x00, 0x00, 0xFF]);
        let r = rumble_report(Sony::DualShock4, true, 547, 0xFFFF, 0, Triggers::default());
        assert_eq!(&r[..8], &[0x11, 0xC0, 0x00, 0x01, 0x00, 0x00, 0x00, 0xFF]);
    }

    #[test]
    fn dualsense_reports_carry_trigger_effects() {
        let triggers = Triggers {
            right: [0x06, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10],
            left: [0x03, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20],
        };
        // Even if a caller passes a 32-byte length, DualSense USB uses at least 48 bytes.
        let r = rumble_report(Sony::DualSense, false, 32, 0xCC00, 0x4400, triggers);
        assert_eq!(r.len(), 48);
        assert_eq!(r[1], 0x03 | 0x04 | 0x08);
        assert_eq!((r[3], r[4]), (0x44, 0xCC));
        assert_eq!(&r[11..22], &triggers.right);
        assert_eq!(&r[22..33], &triggers.left);

        // Bluetooth moves the shared part three bytes in, so the effects do
        // too.
        let r = rumble_report(Sony::DualSense, true, 547, 0xCC00, 0x4400, triggers);
        assert_eq!(r[3], 0x03 | 0x04 | 0x08);
        assert_eq!((r[5], r[6]), (0x44, 0xCC));
        assert_eq!(&r[13..24], &triggers.right);
        assert_eq!(&r[24..35], &triggers.left);
        let expected_crc = crc32(&[&[0xA2], &r[..74]]);
        assert_eq!(&r[74..78], &expected_crc.to_le_bytes());

        // The DualShock 4 has no adaptive triggers; only the motors.
        let r = rumble_report(Sony::DualShock4, false, 32, 0, 0, triggers);
        assert_eq!(r[1], 0x01);
        assert!(r[2..].iter().all(|&b| b == 0));
    }

    fn gameplay(in_play: bool, seat: crate::vehicle::Seat, cinematic: bool) -> crate::vehicle::GameplayState {
        crate::vehicle::GameplayState {
            valid: true,
            in_play,
            seat,
            cinematic,
        }
    }

    #[test]
    fn shutdown_releases_triggers_even_under_override_modes() {
        for mode in [
            TriggerMode::Test,
            TriggerMode::Demo,
            TriggerMode::TestRelease,
            TriggerMode::Active,
            TriggerMode::Classic,
        ] {
            let mut eng = TriggerEngine::new(mode);
            eng.note_poll(100, gameplay(true, crate::vehicle::Seat::Driver, false), true, false);
            if mode == TriggerMode::Classic {
                eng.note_rumble_triggers(100, 0.75, 0.75);
            }
            let active = eng.evaluate(100);
            assert!(active.any_active(), "{mode:?} should be active before shutdown");

            eng.note_stopping();
            let wanted = eng.evaluate(100);
            assert_eq!(wanted, Triggers::default(), "{mode:?} must release on shutdown");
            let release = resolve_trigger_transition(active, wanted);
            if active.left[0] != 0 {
                assert_eq!(release.left, effect_off());
            }
            if active.right[0] != 0 {
                assert_eq!(release.right, effect_off());
            }
            let bt = rumble_report(Sony::DualSense, true, 547, 0, 0, release);
            let crc = crc32(&[&[0xA2], &bt[..74]]);
            assert_eq!(&bt[74..78], &crc.to_le_bytes());
        }

        let mut off = TriggerEngine::new(TriggerMode::Off);
        off.note_poll(100, gameplay(true, crate::vehicle::Seat::Driver, false), true, false);
        off.note_rumble_triggers(100, 1.0, 1.0);
        assert_eq!(off.evaluate(100), Triggers::default());
    }

    #[test]
    fn trigger_mode_and_icons_parse_victory_and_xiaohu_values() {
        assert_eq!(parse_trigger_mode(None), TriggerMode::Off);
        assert_eq!(parse_trigger_mode(Some("0")), TriggerMode::Off);
        assert_eq!(parse_trigger_mode(Some("off")), TriggerMode::Off);
        assert_eq!(parse_trigger_mode(Some("1")), TriggerMode::Active);
        assert_eq!(parse_trigger_mode(Some("ON")), TriggerMode::Active);
        assert_eq!(parse_trigger_mode(Some("classic")), TriggerMode::Classic);
        assert_eq!(parse_trigger_mode(Some("CLASSIC")), TriggerMode::Classic);
        assert_eq!(parse_trigger_mode(Some("2")), TriggerMode::Test);
        assert_eq!(parse_trigger_mode(Some("TEST")), TriggerMode::Test);
        assert_eq!(parse_trigger_mode(Some("3")), TriggerMode::Demo);
        assert_eq!(parse_trigger_mode(Some("DEMO")), TriggerMode::Demo);
        assert_eq!(parse_trigger_mode(Some("4")), TriggerMode::TestRelease);
        assert_eq!(parse_trigger_mode(Some("release")), TriggerMode::TestRelease);

        assert!(icons_selected(Some("1"), || panic!("must not probe HID")));
        assert!(icons_selected(Some("on"), || panic!("must not probe HID")));
        assert!(icons_selected(Some("playstation"), || panic!("must not probe HID")));
        assert!(icons_selected(Some("dualsense"), || panic!("must not probe HID")));
        assert!(!icons_selected(Some("0"), || panic!("must not probe HID")));
        assert!(!icons_selected(Some("off"), || panic!("must not probe HID")));
        assert!(!icons_selected(Some("xbox"), || panic!("must not probe HID")));
        assert!(icons_selected(Some("auto"), || true));
        assert!(!icons_selected(Some("auto"), || false));
        assert!(icons_selected(None, || true));
        assert!(!icons_selected(None, || false));
    }

    #[test]
    fn title_trigger_bytes_decode_and_stay_quiet_in_active_mode() {
        // Explicit Off (ty=2)
        assert_eq!(
            decode_title_trigger_bytes(2, &[0; 16], true),
            Some(DecodedTitleTrigger::Off)
        );
        // Zero-strength Feedback (ty=3, strength=0) -> Off (observed in driving trace)
        assert_eq!(
            decode_title_trigger_bytes(3, &[0, 0, 0xf4, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], true),
            Some(DecodedTitleTrigger::Off)
        );
        // Real driving brake curve from trace: [0,0,0,0,0,0,2,3,2,2] (ty=7 MultiFeedback)
        let mut brake_raw = [0u8; 16];
        brake_raw[..10].copy_from_slice(&[0, 0, 0, 0, 0, 0, 2, 3, 2, 2]);
        let Some(DecodedTitleTrigger::Active {
            effect: brake,
            sustained_driving,
        }) = decode_title_trigger_bytes(7, &brake_raw, true)
        else {
            panic!("expected active brake curve");
        };
        assert!(sustained_driving);
        assert_eq!(brake[0], 0x21);
        assert_eq!(&brake[1..3], &[0xC0, 0x03]); // zones 6..=9 = 0b11_1100_0000 = 0x03C0

        // Weapon section resistance (ty=4): start=2, end=6, strength=8 -> capped to 6 in quiet mode
        let mut weap_raw = [0u8; 16];
        weap_raw[..3].copy_from_slice(&[2, 6, 8]);
        let Some(DecodedTitleTrigger::Active { effect: weap_q, .. }) =
            decode_title_trigger_bytes(4, &weap_raw, true)
        else {
            panic!("expected weapon");
        };
        assert_eq!(weap_q, [0x25, 0x44, 0x00, 0x05, 0, 0, 0, 0, 0, 0, 0]);
        let Some(DecodedTitleTrigger::Active { effect: weap_c, .. }) =
            decode_title_trigger_bytes(4, &weap_raw, false)
        else {
            panic!("expected classic weapon");
        };
        assert_eq!(weap_c, [0x25, 0x44, 0x00, 0x07, 0, 0, 0, 0, 0, 0, 0]);

        // Vibration (ty=5) is downgraded to quiet 0x21 in Active mode (no clicking!),
        // and stays 0x26 in Classic mode.
        let mut vib_raw = [0u8; 16];
        vib_raw[..3].copy_from_slice(&[0, 6, 40]);
        let Some(DecodedTitleTrigger::Active { effect: vq, .. }) =
            decode_title_trigger_bytes(5, &vib_raw, true)
        else {
            panic!("expected quiet downgrade");
        };
        assert_eq!(vq[0], 0x21);
        assert_eq!(vq[9], 0);
        assert_eq!(vq[1] & 1, 0, "zone 0 stays free in quiet mode");
        let Some(DecodedTitleTrigger::Active { effect: vc, .. }) =
            decode_title_trigger_bytes(5, &vib_raw, false)
        else {
            panic!("expected classic vibration");
        };
        assert_eq!(vc[0], 0x26);
        assert_eq!(vc[9], 40);

        // Rumble motor ty=0 is ignored by trigger decoder.
        assert_eq!(decode_title_trigger_bytes(0, &[0; 16], true), None);
    }

    #[test]
    fn trigger_levels_guard_zero_force_and_release_cleanly() {
        // Sub-threshold levels (like the 0.004 rumble tail seen in trace) must NEVER
        // latch DualSense strength 1 across all 10 zones.
        assert_eq!(vibration(0.0), [0u8; 11]);
        assert_eq!(vibration(0.004), [0u8; 11]);
        assert_eq!(vibration(0.05), [0u8; 11]);
        assert_eq!(quiet_rumble_resistance(0.004), [0u8; 11]);
        assert_eq!(quiet_rumble_resistance(0.05), [0u8; 11]);

        let q = quiet_rumble_resistance(0.5);
        assert_eq!(q[0], 0x21);
        assert_eq!(q[1] & 1, 0, "zone 0 free at rest");
        assert_eq!(q[9], 0, "no vibration frequency");

        let eff = vibration(1.0);
        assert_eq!(eff[0], 0x26);
        assert_eq!(&eff[1..3], &[0xFF, 0x03]);
        assert_eq!(&eff[3..7], &[0xFF, 0xFF, 0xFF, 0x3F]);
        assert_eq!(eff[9], 80);

        let active = Triggers {
            left: eff,
            right: [0u8; 11],
        };
        let released = resolve_trigger_transition(active, Triggers::default());
        assert_eq!(released.left, effect_off());
        assert_eq!(released.right, [0u8; 11]);
        // Unchanged active effect emits zero trigger bytes so normal rumble never re-sends it.
        assert_eq!(resolve_trigger_transition(active, active), Triggers::default());
    }

    #[test]
    fn trigger_rumble_mode_accepts_off_on_vibration_and_wall_and_keeps_default() {
        assert_eq!(parse_trigger_rumble_mode(None), TriggerRumbleMode::Default);
        assert_eq!(parse_trigger_rumble_mode(Some("  ")), TriggerRumbleMode::Default);
        for v in ["0", "off", "OFF", "false", "no"] {
            assert_eq!(parse_trigger_rumble_mode(Some(v)), TriggerRumbleMode::Off, "{v}");
        }
        for v in ["1", "on", "ON", "true", "yes"] {
            assert_eq!(parse_trigger_rumble_mode(Some(v)), TriggerRumbleMode::On, "{v}");
        }
        for v in ["vibration", "vibrate", "DYNAMIC"] {
            assert_eq!(parse_trigger_rumble_mode(Some(v)), TriggerRumbleMode::Vibration, "{v}");
        }
        assert_eq!(parse_trigger_rumble_mode(Some("wall")), TriggerRumbleMode::Wall);
        assert_eq!(parse_trigger_rumble_mode(Some(" WALL ")), TriggerRumbleMode::Wall);

        // Off disables rumble mirroring in both Classic and Active modes.
        assert_eq!(rumble_effect_for_mode(1.0, false, TriggerRumbleMode::Off), [0u8; 11]);
        assert_eq!(rumble_effect_for_mode(1.0, true, TriggerRumbleMode::Off), [0u8; 11]);

        // Unset/Default and On preserve exact today's behavior (0x21 quiet in Active, 0x26 in Classic).
        assert_eq!(rumble_effect_for_mode(0.5, true, TriggerRumbleMode::Default), quiet_rumble_resistance(0.5));
        assert_eq!(rumble_effect_for_mode(0.5, true, TriggerRumbleMode::On), quiet_rumble_resistance(0.5));
        assert_eq!(rumble_effect_for_mode(1.0, false, TriggerRumbleMode::Default)[0], 0x26);
        assert_eq!(rumble_effect_for_mode(1.0, false, TriggerRumbleMode::On)[0], 0x26);

        // Explicit vibration produces 0x26; wall produces 0x21 with zero frequency.
        let vib = rumble_effect_for_mode(1.0, true, TriggerRumbleMode::Vibration);
        assert_eq!(vib[0], 0x26);
        assert_eq!(vib[9], 80);
        let wall = rumble_effect_for_mode(1.0, false, TriggerRumbleMode::Wall);
        assert_eq!(wall[0], 0x21);
        assert_eq!(wall[9], 0);
    }

    #[test]
    fn state_machine_releases_every_stiff_path_with_simulated_clock() {
        use crate::vehicle::Seat;

        let mut eng = TriggerEngine::new(TriggerMode::Active);
        let on_foot = gameplay(true, Seat::None, false);
        let driving = gameplay(true, Seat::Driver, false);

        // 1. On foot idle: triggers completely free, and rumble motors (target 0/1)
        //    plus light bar (target 4) are NEVER routed to triggers.
        eng.note_poll(1_000, on_foot, true, false);
        eng.note_hooked_trigger(1_000, 0, 0, &[0x00, 0x00, 0x80, 0x3f, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        eng.note_hooked_trigger(1_000, 1, 0, &[0x00, 0x00, 0x80, 0x3b, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        eng.note_hooked_trigger(1_000, 4, 1, &[0xff, 0x00, 0x00, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(eng.evaluate(1_000), Triggers::default());

        // 2. Title sends SetRumble trigger level and stops without sending zero ->
        //    re-arms while refreshed, then releases within RUMBLE_TTL_MS (450 ms).
        eng.note_rumble_triggers(1_000, 0.6, 0.0);
        assert_eq!(eng.evaluate(1_200).left[0], 0x21);
        eng.note_poll(1_300, on_foot, true, false);
        eng.note_rumble_triggers(1_300, 0.6, 0.0); // re-armed!
        assert_eq!(eng.evaluate(1_700).left[0], 0x21);
        eng.note_poll(1_751, on_foot, true, false);
        assert_eq!(eng.evaluate(1_751), Triggers::default());

        // 3. Title sends on-foot apply_hook weapon effect on R2 (target=3) and stops
        //    without sending ty=2 -> releases within HOOK_TTL_MS (750 ms).
        let mut weapon = [0u8; 16];
        weapon[..3].copy_from_slice(&[2, 6, 6]);
        eng.note_poll(2_000, on_foot, true, false);
        eng.note_hooked_trigger(2_000, 3, 4, &weapon);
        assert_eq!(eng.evaluate(2_500).right[0], 0x25);
        eng.note_poll(2_751, on_foot, true, false);
        assert_eq!(eng.evaluate(2_751), Triggers::default());

        // 4. Driving: R2 gets quiet two-stage 0x21 accelerator, L2 gets title brake curve;
        //    leaving the vehicle releases BOTH immediately!
        eng.note_poll(3_000, driving, true, false);
        let mut brake = [0u8; 16];
        brake[..10].copy_from_slice(&[0, 0, 0, 0, 0, 0, 2, 3, 2, 2]);
        eng.note_hooked_trigger(3_000, 2, 7, &brake);
        let drv = eng.evaluate(3_100);
        assert_eq!(drv.right, title_presets::resistance(title_presets::DRIVING_ACCEL_TWO_STAGE));
        assert_eq!(drv.left, title_presets::resistance([0, 0, 0, 0, 0, 0, 2, 3, 2, 2]));
        // Sustained brake holds while driving as long as poll stays alive.
        eng.note_poll(5_000, driving, true, false);
        assert_eq!(eng.evaluate(5_100).left, drv.left);
        // Exit vehicle -> immediate release on both triggers!
        eng.note_poll(5_200, on_foot, true, false);
        assert_eq!(eng.evaluate(5_200), Triggers::default());

        // 5. Cutscene -> immediate release.
        eng.note_poll(6_000, driving, true, false);
        assert!(eng.evaluate(6_000).right[0] == 0x21);
        eng.note_poll(6_050, gameplay(true, Seat::Driver, true), true, false);
        assert_eq!(eng.evaluate(6_050), Triggers::default());

        // 6. Pause / loading / death / map (`in_play = false`) -> immediate release.
        eng.note_poll(7_000, driving, true, false);
        assert!(eng.evaluate(7_000).right[0] == 0x21);
        eng.note_poll(7_050, gameplay(false, Seat::None, false), true, false);
        assert_eq!(eng.evaluate(7_050), Triggers::default());

        // 7. F1 settings menu open -> immediate release.
        eng.note_poll(8_000, driving, true, false);
        assert!(eng.evaluate(8_000).right[0] == 0x21);
        eng.note_poll(8_050, driving, true, true);
        assert_eq!(eng.evaluate(8_050), Triggers::default());

        // 8. Window loses focus -> immediate release.
        eng.note_poll(9_000, driving, true, false);
        assert!(eng.evaluate(9_000).right[0] == 0x21);
        eng.note_poll(9_050, driving, false, false);
        assert_eq!(eng.evaluate(9_050), Triggers::default());

        // 9. Poll loop stalls (freeze / hang) -> watchdog releases within POLL_LIVENESS_TTL_MS.
        eng.note_poll(10_000, driving, true, false);
        assert!(eng.evaluate(10_500).right[0] == 0x21);
        assert_eq!(eng.evaluate(10_601), Triggers::default());

        // 10. TestRelease cycles cleanly 2 s on / 2 s off.
        let tr = TriggerEngine::new(TriggerMode::TestRelease);
        assert!(tr.evaluate(500).any_active());
        assert_eq!(tr.evaluate(2_500), Triggers::default());
        assert!(tr.evaluate(4_500).any_active());
    }

    #[test]
    fn pad_driver_handles_bt_retries_rate_limit_failed_writes_and_second_pad() {
        let accel = title_presets::resistance(title_presets::DRIVING_ACCEL_TWO_STAGE);
        let brake_lo = title_presets::resistance([0, 0, 0, 0, 0, 0, 0, 2, 1, 1]);
        let brake_hi = title_presets::resistance([0, 0, 0, 0, 0, 0, 2, 3, 2, 2]);
        let off_both = Triggers {
            left: effect_off(),
            right: effect_off(),
        };

        // Disabled mode: NEVER sends trigger payloads on connect, rumble, or idle.
        let off_driver = PadTriggerDriver::new(false, true);
        assert_eq!(off_driver.plan(0, Triggers::default(), false, false), None);
        assert_eq!(
            off_driver.plan(10, Triggers::default(), true, false),
            Some(Triggers::default())
        );

        // Bluetooth pad: initial connect sends effect_off() + 2 retries spaced 40 ms apart.
        let mut bt = PadTriggerDriver::new(true, true);
        assert_eq!(bt.plan(0, Triggers::default(), false, false), Some(off_both));
        // Failed write must NOT advance state -> retries on next tick!
        bt.commit(0, off_both, false);
        assert_eq!(bt.plan(10, Triggers::default(), false, false), Some(off_both));
        bt.commit(10, off_both, true);
        // Retry 1 due at 50 ms, not before.
        assert_eq!(bt.plan(40, Triggers::default(), false, false), None);
        assert_eq!(bt.plan(50, Triggers::default(), false, false), Some(off_both));
        bt.commit(50, off_both, true);
        // Retry 2 due at 90 ms.
        assert_eq!(bt.plan(90, Triggers::default(), false, false), Some(off_both));
        bt.commit(90, off_both, true);
        // After 3 total sends, completely quiet.
        assert_eq!(bt.plan(150, Triggers::default(), false, false), None);

        // Engage driving triggers at t=500.
        let wanted1 = Triggers {
            left: brake_lo,
            right: accel,
        };
        assert_eq!(bt.plan(500, wanted1, false, false), Some(wanted1));
        bt.commit(500, wanted1, true);

        // Ordinary motor rumble while triggers are steady -> ZERO trigger flags!
        assert_eq!(bt.plan(533, wanted1, true, false), Some(Triggers::default()));
        bt.commit(533, Triggers::default(), true);

        // Rate limiting: changing brake_lo -> brake_hi at t=550 (50 ms later) is deferred
        // until MIN_EFFECT_CHANGE_MS (250 ms), and R2 stays omitted since R2 is unchanged.
        let wanted2 = Triggers {
            left: brake_hi,
            right: accel,
        };
        assert_eq!(bt.plan(550, wanted2, false, false), None);
        assert_eq!(
            bt.plan(750, wanted2, false, false),
            Some(Triggers {
                left: brake_hi,
                right: [0; 11],
            })
        );
        bt.commit(
            750,
            Triggers {
                left: brake_hi,
                right: [0; 11],
            },
            true,
        );

        // Release bypasses the 250 ms rate limit and fires IMMEDIATELY at t=760,
        // then re-sends twice more on Bluetooth (at 800 ms and 840 ms).
        assert_eq!(bt.plan(760, Triggers::default(), false, false), Some(off_both));
        bt.commit(760, off_both, true);
        assert!(!bt.any_active());
        assert_eq!(bt.plan(800, Triggers::default(), false, false), Some(off_both));
        bt.commit(800, off_both, true);
        assert_eq!(bt.plan(840, Triggers::default(), false, false), Some(off_both));
        bt.commit(840, off_both, true);
        assert_eq!(bt.plan(900, Triggers::default(), false, false), None);

        // Second controller (USB) + reconnect: tracks state independently, 1 release send on USB.
        let mut usb = PadTriggerDriver::new(true, false);
        assert_eq!(usb.plan(1_000, Triggers::default(), false, false), Some(off_both));
        usb.commit(1_000, off_both, true);
        assert_eq!(usb.plan(1_050, Triggers::default(), false, false), None);
        assert_eq!(usb.plan(1_100, wanted1, false, false), Some(wanted1));
        usb.commit(1_100, wanted1, true);
        assert_eq!(usb.plan(1_110, Triggers::default(), false, false), Some(off_both));
        usb.commit(1_110, off_both, true);
        assert_eq!(usb.plan(1_200, Triggers::default(), false, false), None);
    }

    #[test]
    fn a_failed_change_or_release_makes_the_previous_effect_uncertain() {
        let a = title_presets::resistance(title_presets::DRIVING_ACCEL_TWO_STAGE);
        let b = title_presets::resistance([0, 0, 0, 0, 0, 0, 0, 2, 1, 1]);
        let both = Triggers { left: a, right: a };
        for bluetooth in [false, true] {
            for change in [b, effect_off()] {
                let mut driver = PadTriggerDriver::new(true, bluetooth);
                driver.commit(0, both, true);
                driver.commit(300, Triggers { left: change, right: [0; 11] }, false);
                let retry = Triggers { left: a, right: [0; 11] };
                assert_eq!(driver.plan(600, both, false, false), Some(retry));
                driver.commit(600, retry, true);
                assert_eq!(driver.plan(900, both, false, false), None);
            }
        }
    }

    #[test]
    fn a_trigger_effect_whose_write_failed_is_still_released() {
        let accel = title_presets::resistance(title_presets::DRIVING_ACCEL_TWO_STAGE);
        let off_both = Triggers { left: effect_off(), right: effect_off() };
        let pull_right = Triggers { left: [0; 11], right: accel };
        let release_right = Triggers { left: [0; 11], right: effect_off() };

        for bluetooth in [false, true] {
            let mut driver = PadTriggerDriver::new(true, bluetooth);
            assert_eq!(driver.plan(0, Triggers::default(), false, false), Some(off_both));
            driver.commit(0, off_both, true);
            if bluetooth {
                driver.commit(40, off_both, true);
                driver.commit(80, off_both, true);
            }
            assert_eq!(driver.plan(200, Triggers::default(), false, false), None);

            // Engage right trigger, but the HID write times out / fails: the pad may have
            // taken it anyway, so `any_active()` is true, retries still fire if still wanted,
            // and once the title wants none the driver explicitly sends `effect_off()`.
            assert_eq!(driver.plan(300, pull_right, false, false), Some(pull_right));
            driver.commit(300, pull_right, false);
            assert!(driver.any_active(), "bluetooth={bluetooth}");
            assert_eq!(driver.plan(310, pull_right, false, false), Some(pull_right));
            assert_eq!(
                driver.plan(320, Triggers::default(), false, false),
                Some(release_right),
                "bluetooth={bluetooth}"
            );
            driver.commit(320, release_right, true);
            assert!(!driver.any_active(), "bluetooth={bluetooth}");
            if bluetooth {
                assert_eq!(driver.plan(360, Triggers::default(), false, false), Some(release_right));
            } else {
                assert_eq!(driver.plan(360, Triggers::default(), false, false), None);
            }
        }
    }

    #[test]
    fn usb_and_bluetooth_output_report_bytes_match_dualsense_layout_for_each_state() {
        let accel = title_presets::resistance(title_presets::DRIVING_ACCEL_TWO_STAGE);
        let brake = title_presets::resistance([0, 0, 0, 0, 0, 0, 2, 3, 2, 2]);
        let off = effect_off();

        // Verify two-stage driving accelerator payload bytes explicitly:
        // mode 0x21, zones 1..=9 active (mask 0x03FE), z1..=5 = 2 (enc 1), z6..=7 = 5 (enc 4), z8..=9 = 6 (enc 5).
        assert_eq!(accel[0], 0x21);
        assert_eq!(&accel[1..3], &[0xFE, 0x03]);
        let packed = u32::from_le_bytes(accel[3..7].try_into().unwrap());
        assert_eq!(packed & 0x7, 0); // z0 unused
        for z in 1..=5 {
            assert_eq!((packed >> (3 * z)) & 0x7, 1, "stage 1 zone {z}");
        }
        for z in 6..=7 {
            assert_eq!((packed >> (3 * z)) & 0x7, 4, "stage 2 zone {z}");
        }
        for z in 8..=9 {
            assert_eq!((packed >> (3 * z)) & 0x7, 5, "stage 2 zone {z}");
        }
        assert_eq!(accel[9], 0); // no vibration frequency

        let cases = [
            (
                "released",
                Triggers {
                    left: off,
                    right: off,
                },
                0x03 | 0x04 | 0x08,
            ),
            (
                "driving_two_stage_and_brake",
                Triggers {
                    left: brake,
                    right: accel,
                },
                0x03 | 0x04 | 0x08,
            ),
            (
                "driving_accel_only",
                Triggers {
                    left: [0; 11],
                    right: accel,
                },
                0x03 | 0x04,
            ),
            (
                "ordinary_rumble_steady_triggers",
                Triggers::default(),
                0x03,
            ),
        ];

        for (name, tr, expected_flags) in cases {
            // USB 0x02 report (48 bytes)
            let usb = rumble_report(Sony::DualSense, false, 48, 0x8000, 0x4000, tr);
            assert_eq!(usb.len(), 48, "{name} usb len");
            assert_eq!(usb[0], 0x02, "{name} usb id");
            assert_eq!(usb[1], expected_flags, "{name} usb valid_flag0");
            assert_eq!((usb[3], usb[4]), (0x40, 0x80), "{name} usb motors");
            assert_eq!(&usb[11..22], &tr.right, "{name} usb R2");
            assert_eq!(&usb[22..33], &tr.left, "{name} usb L2");

            // Bluetooth 0x31 report (547 bytes padded, CRC-32 at 74..78 seeded with 0xA2)
            let bt = rumble_report(Sony::DualSense, true, 547, 0x8000, 0x4000, tr);
            assert_eq!(bt.len(), 547, "{name} bt len");
            assert_eq!(&bt[..3], &[0x31, 0x00, 0x10], "{name} bt header");
            assert_eq!(bt[3], expected_flags, "{name} bt valid_flag0");
            assert_eq!((bt[5], bt[6]), (0x40, 0x80), "{name} bt motors");
            assert_eq!(&bt[13..24], &tr.right, "{name} bt R2");
            assert_eq!(&bt[24..35], &tr.left, "{name} bt L2");
            let crc = crc32(&[&[0xA2], &bt[..74]]);
            assert_eq!(&bt[74..78], &crc.to_le_bytes(), "{name} bt crc32");
            assert!(bt[78..].iter().all(|&b| b == 0), "{name} bt zero pad");
        }
    }

    #[test]
    fn title_presets_encode_multi_position_and_lightbar() {
        let pistol = title_presets::resistance([1, 1, 1, 1, 1, 1, 1, 1, 2, 1]);
        assert_eq!(pistol[0], 0x21);
        assert_eq!(&pistol[1..3], &[0xFF, 0x03]);
        // Zone 8 has strength 2 (encoded 1), others have strength 1 (encoded 0).
        let packed = u32::from_le_bytes(pistol[3..7].try_into().unwrap());
        assert_eq!((packed >> (3 * 8)) & 0x7, 1);
        assert_eq!((packed >> (3 * 7)) & 0x7, 0);

        let brake = title_presets::resistance(title_presets::VEH_BRAKE_HEAVY);
        assert_eq!(brake[0], 0x21);
        // Zones 0..=2 disabled (0), zones 3..=9 enabled -> 0b11_1111_1000 = 0x03F8.
        assert_eq!(&brake[1..3], &[0xF8, 0x03]);

        let usb = rumble_report_with_lightbar(
            Sony::DualSense,
            false,
            48,
            0,
            0,
            Triggers::default(),
            Some(title_presets::LIGHTBAR_MAGENTA),
        );
        assert_eq!(usb[2] & 0x04, 0x04);
        assert_eq!(&usb[45..48], &[0xF3, 0x30, 0xD9]);

        let bt = rumble_report_with_lightbar(
            Sony::DualSense,
            true,
            547,
            0,
            0,
            Triggers::default(),
            Some(title_presets::LIGHTBAR_RED),
        );
        assert_eq!(bt[4] & 0x04, 0x04);
        assert_eq!(&bt[47..50], &[0xFF, 0x00, 0x00]);
    }

    #[test]
    fn the_light_bar_reads_off_the_game_and_colours() {
        assert_eq!(parse_light("off"), Some(Light::Fixed([0; 3])));
        assert_eq!(parse_light("Game"), Some(Light::Game));
        assert_eq!(parse_light(" "), Some(Light::Own));
        assert_eq!(parse_light("#FF0080"), Some(Light::Fixed([0xFF, 0x00, 0x80])));
        assert_eq!(parse_light("red"), Some(Light::Fixed([0xFF, 0x00, 0x00])));
        assert_eq!(parse_light("nonsense"), None);
        for colour in [[0, 0, 0], [0xF3, 0x30, 0xD9], [0xFF; 3]] {
            assert_eq!(colour_of(packed_colour(colour)), colour);
            assert!(![0, CHOSE_OWN, CHOSE_GAME].contains(&packed_colour(colour)));
        }
    }

    #[test]
    fn the_light_bar_is_sent_a_colour_once_and_its_own_back() {
        let red = Some([0xFF, 0x00, 0x00]);
        let title = packed_colour([1, 2, 3]);
        assert_eq!(light_wanted(Light::Own, title), None);
        assert_eq!(light_wanted(Light::Game, 0), None, "the title has asked for nothing");
        assert_eq!(light_wanted(Light::Game, title), Some([1, 2, 3]));
        assert_eq!(light_wanted(Light::Fixed([0; 3]), title), Some([0; 3]));

        assert_eq!(light_to_send(None, None), None, "a pad nobody chose for is left alone");
        assert_eq!(light_to_send(red, None), red);
        assert_eq!(light_to_send(red, red), None);
        assert_eq!(light_to_send(Some([0; 3]), red), Some([0; 3]));
        assert_eq!(light_to_send(None, red), Some(OWN_BLUE));
        assert_eq!(light_to_send(None, Some(OWN_BLUE)), None);
    }

    /// Flag 0x02 and the three bytes after the motors, over both transports; the
    /// report without a colour stays as it was.
    #[test]
    fn a_dualshock_4_takes_a_colour_beside_its_motors() {
        let report = |bluetooth, colour| {
            rumble_report_with_lightbar(
                Sony::DualShock4,
                bluetooth,
                if bluetooth { 547 } else { 32 },
                0x1200,
                0x3400,
                Triggers::default(),
                colour,
            )
        };
        let usb = report(false, Some([7, 8, 9]));
        assert_eq!((usb[0], usb[1]), (0x05, 0x03));
        assert_eq!(&usb[4..9], &[0x34, 0x12, 7, 8, 9]);
        let bluetooth = report(true, Some([7, 8, 9]));
        assert_eq!((bluetooth[0], bluetooth[3]), (0x11, 0x03));
        assert_eq!(&bluetooth[6..11], &[0x34, 0x12, 7, 8, 9]);
        let plain = report(false, None);
        assert_eq!(plain[1], 0x01);
        assert_eq!(&plain[6..9], &[0, 0, 0]);
    }

    #[test]
    fn the_resistance_scales_and_never_leaves_its_range() {
        let effect = encode_multi_position(0x21, [0, 1, 2, 4, 6, 8, 0, 3, 5, 7], 0);
        assert_eq!(at_strength(effect, 100), effect);
        assert_eq!(at_strength(effect, 50), encode_multi_position(0x21, [0, 1, 1, 2, 3, 4, 0, 2, 3, 4], 0));
        assert_eq!(at_strength(effect, 150), encode_multi_position(0x21, [0, 2, 3, 6, 8, 8, 0, 5, 8, 8], 0));
        let buzz = encode_multi_position(0x26, [4; 10], 28);
        assert_eq!(at_strength(buzz, 50), encode_multi_position(0x26, [2; 10], 28), "the frequency stays");
        let mut weapon = [0u8; 11];
        weapon[0] = 0x25;
        weapon[3] = 5;
        assert_eq!(at_strength(weapon, 50)[3], 2);
        for still in [[0u8; 11], effect_off()] {
            assert_eq!(at_strength(still, 150), still);
        }
    }

    #[test]
    fn sony_pads_are_known_by_vendor_and_product() {
        assert_eq!(Sony::of(0x054C, 0x0CE6), Some(Sony::DualSense));
        assert_eq!(Sony::of(0x054C, 0x0DF2), Some(Sony::DualSense));
        assert_eq!(Sony::of(0x054C, 0x05C4), Some(Sony::DualShock4));
        assert_eq!(Sony::of(0x054C, 0x09CC), Some(Sony::DualShock4));
        assert_eq!(Sony::of(0x054C, 0x0BA0), Some(Sony::DualShock4));
        assert_eq!(Sony::of(0x054C, 0x0268), None); // DualShock 3
        assert_eq!(Sony::of(0x045E, 0x0B12), None);
    }

    /// With a pad connected: sends the fixed test effect (feedback on the
    /// right trigger, a weapon stop on the left) for a few seconds. A pad that
    /// takes it is easy to tell from one that does not.
    #[cfg(windows)]
    #[test]
    #[ignore = "needs a pad: cargo test -p xiaohu-hle connected_playstation_triggers -- --ignored --nocapture"]
    fn connected_playstation_triggers() {
        use std::time::{Duration, Instant};
        // `trigger_mode` is read once, and nothing else has asked yet.
        // SAFETY: this test runs by itself; no other thread reads the environment.
        unsafe { std::env::set_var("VICTORY_DUALSENSE_TRIGGERS", "test") };
        let found = Instant::now();
        while pads().is_empty() && found.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(100));
        }
        eprintln!("sending the fixed trigger effect for 8 seconds");
        std::thread::sleep(Duration::from_secs(8));
        stop_rumble_and_wait();
    }

    /// With a pad connected: rumbles each PlayStation pad for a second, then
    /// prints every change of state for `VICTORY_PAD_SECONDS` (default 20).
    #[cfg(windows)]
    #[test]
    #[ignore = "needs a pad: cargo test -p xiaohu-hle connected_playstation_pads -- --ignored --nocapture"]
    fn connected_playstation_pads() {
        use std::time::{Duration, Instant};
        let found = Instant::now();
        while pads().is_empty() && found.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(100));
        }
        let ids: Vec<u64> = pads().iter().map(|&(id, _)| id).collect();
        eprintln!("PlayStation pads: {ids:?}");
        for &id in &ids {
            rumble(id, 0xFFFF, 0x8000);
        }
        std::thread::sleep(Duration::from_secs(1));
        for &id in &ids {
            rumble(id, 0, 0);
        }
        let seconds = first_env(&["VICTORY_PAD_SECONDS", "XIAOHU_PAD_SECONDS"])
            .and_then(|s| s.parse().ok())
            .unwrap_or(20);
        let end = Instant::now() + Duration::from_secs(seconds);
        let mut last = Vec::new();
        while Instant::now() < end {
            let now = pads();
            if now != last {
                for (id, pad) in &now {
                    eprintln!(
                        "pad {id}: buttons {:#06x} lt {:.2} rt {:.2} left ({:.2}, {:.2}) right ({:.2}, {:.2})",
                        pad.buttons,
                        pad.left_trigger,
                        pad.right_trigger,
                        pad.left_x,
                        pad.left_y,
                        pad.right_x,
                        pad.right_y
                    );
                }
                last = now;
            }
            std::thread::sleep(Duration::from_millis(8));
        }
    }

    /// Six bytes that are not six hex digits are no colour: a character of
    /// more than one byte is not cut in two, and no sign is read as a digit.
    #[test]
    fn lightbar_color_parser_takes_six_hex_digits_only() {
        assert_eq!(parse_lightbar_color(" Green "), Some([0x00, 0xFF, 0x00]));
        assert_eq!(parse_lightbar_color("0a1B2c"), Some([0x0A, 0x1B, 0x2C]));
        for other in [
            "€€",
            "#a\u{e9}bcd",
            "\u{200b}fff",
            "+1+2+3",
            "#+f+f+f",
            "12345",
            "1234567",
            "#",
        ] {
            assert_eq!(parse_lightbar_color(other), None, "{other:?}");
        }
    }

    #[test]
    fn an_unidentified_xinput_pad_does_not_hide_an_independent_hid_pad() {
        let physical = PadState {
            buttons: A,
            ..Default::default()
        };
        let other = PadState {
            buttons: Y,
            ..Default::default()
        };
        let mut owners = [u64::MAX; super::super::PADS];
        let xinput = read_xinput_slots(|i| (i == 2).then_some(other), |i, _| owners[i] = u64::MAX);
        assert_eq!(xinput[2], Some(other));
        assert_eq!(
            hid_for_slot(0, &[(1, physical)], |i| owners[i]),
            Some((1, physical))
        );
    }

    #[test]
    fn hid_for_slot_preserves_assigned_slots_and_reclaims_vacant() {
        let a = PadState {
            buttons: A,
            ..PadState::default()
        };
        let b = PadState {
            buttons: B,
            ..PadState::default()
        };
        let x = PadState {
            buttons: X,
            ..PadState::default()
        };
        let xinput = [None, Some(x), None, None];
        let mut owners = [u64::MAX; super::super::PADS];
        let mut poll = |pads: &[(u64, PadState)]| {
            std::array::from_fn(|slot| {
                xinput[slot].or_else(|| {
                    let reading = hid_for_slot(slot, pads, |i| owners[i]);
                    owners[slot] = reading.map_or(u64::MAX, |(id, _)| id);
                    reading.map(|(_, state)| state)
                })
            })
        };
        assert_eq!(poll(&[(7, a), (8, b)]), [Some(a), Some(x), Some(b), None]);
        assert_eq!(poll(&[(8, b)]), [None, Some(x), Some(b), None]);
        assert_eq!(poll(&[(8, b), (9, a)]), [Some(a), Some(x), Some(b), None]);
    }
}
