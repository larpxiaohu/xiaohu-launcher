//! Build-flag policy and once-per-set logging for host ray-tracing
//! acceleration structures (`XIAOHU_RT_FAST_TRACE` / `VICTORY_RT_FAST_TRACE`).
//!
//! By default (`XIAOHU_RT_FAST_TRACE` off) every build and prebuild passes the
//! title's masked D3D12 build flags (`flags & 0x3F`) unchanged. When enabled,
//! static bottom-level acceleration structures (no `ALLOW_UPDATE` and no
//! `PERFORM_UPDATE`) ask D3D12 for `PREFER_FAST_TRACE` with
//! `PREFER_FAST_BUILD` cleared (D3D12 forbids combining both bits), while
//! top-level structures and any updatable or refitted structures keep their
//! exact title flags. Each distinct `(level, title_flags)` set is logged once
//! at `INFO` with a lock-free relaxed load fast path thereafter.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_COMPACTION,
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE,
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_MINIMIZE_MEMORY,
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PERFORM_UPDATE,
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_BUILD,
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
};

/// `D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE` (`0x01`).
pub(crate) const ALLOW_UPDATE: u32 =
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE.0 as u32;
/// `D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_COMPACTION` (`0x02`).
pub(crate) const ALLOW_COMPACTION: u32 =
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_COMPACTION.0 as u32;
/// `D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE` (`0x04`).
pub(crate) const PREFER_FAST_TRACE: u32 =
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE.0 as u32;
/// `D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_BUILD` (`0x08`).
pub(crate) const PREFER_FAST_BUILD: u32 =
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_BUILD.0 as u32;
/// `D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_MINIMIZE_MEMORY` (`0x10`).
pub(crate) const MINIMIZE_MEMORY: u32 =
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_MINIMIZE_MEMORY.0 as u32;
/// `D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PERFORM_UPDATE` (`0x20`).
pub(crate) const PERFORM_UPDATE: u32 =
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PERFORM_UPDATE.0 as u32;

/// Mask of the six standard D3D12 acceleration-structure build-flag bits (`0x3F`).
pub(crate) const BUILD_FLAGS_MASK: u32 = ALLOW_UPDATE
    | ALLOW_COMPACTION
    | PREFER_FAST_TRACE
    | PREFER_FAST_BUILD
    | MINIMIZE_MEMORY
    | PERFORM_UPDATE;

const _: () = {
    assert!(ALLOW_UPDATE == 0x01);
    assert!(ALLOW_COMPACTION == 0x02);
    assert!(PREFER_FAST_TRACE == 0x04);
    assert!(PREFER_FAST_BUILD == 0x08);
    assert!(MINIMIZE_MEMORY == 0x10);
    assert!(PERFORM_UPDATE == 0x20);
    assert!(BUILD_FLAGS_MASK == 0x3F);
};

static RT_FAST_TRACE: OnceLock<bool> = OnceLock::new();

/// Reads and latches `XIAOHU_RT_FAST_TRACE` (alias `VICTORY_RT_FAST_TRACE`,
/// default off) once on the startup thread, logging its state once.
pub fn init_rt_fast_trace() {
    crate::perf_flags::env_bool_default_off_with_alias(
        &RT_FAST_TRACE,
        "XIAOHU_RT_FAST_TRACE",
        "VICTORY_RT_FAST_TRACE",
        "static BLAS PREFER_FAST_TRACE build flag",
    );
}

/// Returns the startup-latched `XIAOHU_RT_FAST_TRACE` decision (`false` before
/// [`init_rt_fast_trace`] runs; never reads the process environment on worker
/// threads).
#[inline]
pub(crate) fn rt_fast_trace() -> bool {
    RT_FAST_TRACE.get().copied().unwrap_or(false)
}

/// Pure build-flag mapping from the title's requested flags to the D3D12 flags
/// passed to `GetRaytracingAccelerationStructurePrebuildInfo` and
/// `BuildRaytracingAccelerationStructure`.
///
/// - Drops console-specific bits outside [`BUILD_FLAGS_MASK`] (`0x3F`).
/// - When `fast_trace` is `false` (default), returns the masked title flags
///   unchanged.
/// - When `fast_trace` is `true`, promotes static bottom-level acceleration
///   structures (`!top` with neither `ALLOW_UPDATE` nor `PERFORM_UPDATE`) to
///   `PREFER_FAST_TRACE` while clearing `PREFER_FAST_BUILD` (D3D12 forbids
///   combining both preference bits). Top-level structures and updatable or
///   refitted structures are left unchanged.
#[inline]
pub(crate) const fn map_build_flags(top: bool, title_flags: u32, fast_trace: bool) -> u32 {
    let flags = title_flags & BUILD_FLAGS_MASK;
    if !fast_trace || top || (flags & (ALLOW_UPDATE | PERFORM_UPDATE)) != 0 {
        return flags;
    }
    (flags & !PREFER_FAST_BUILD) | PREFER_FAST_TRACE
}

/// Formats a masked D3D12 build-flag bitset into readable flag names for
/// one-shot startup/first-seen logs.
pub(crate) fn format_build_flags(flags: u32) -> String {
    const NAMES: [(u32, &str); 6] = [
        (ALLOW_UPDATE, "ALLOW_UPDATE"),
        (ALLOW_COMPACTION, "ALLOW_COMPACTION"),
        (PREFER_FAST_TRACE, "PREFER_FAST_TRACE"),
        (PREFER_FAST_BUILD, "PREFER_FAST_BUILD"),
        (MINIMIZE_MEMORY, "MINIMIZE_MEMORY"),
        (PERFORM_UPDATE, "PERFORM_UPDATE"),
    ];
    let masked = flags & BUILD_FLAGS_MASK;
    if masked == 0 {
        return "NONE".to_owned();
    }
    let mut out = String::new();
    for (bit, name) in NAMES {
        if masked & bit != 0 {
            if !out.is_empty() {
                out.push('|');
            }
            out.push_str(name);
        }
    }
    out
}

/// Lock-free once-per-`(level, title_flags)` sighting tracker.
///
/// The six standard build-flag bits (`0..=63`) map cleanly to one `u64` bitset
/// per acceleration-structure level (`0` = bottom, `1` = top). After the first
/// occurrence of a flag set, subsequent lookups perform a single relaxed load
/// with no atomic writes or log formatting.
pub(crate) struct FlagLogTracker {
    seen: [AtomicU64; 2],
}

impl FlagLogTracker {
    pub(crate) const fn new() -> Self {
        Self {
            seen: [AtomicU64::new(0), AtomicU64::new(0)],
        }
    }

    /// Marks `(top, title_flags & 0x3F)` as seen and returns `true` only on
    /// the first sighting.
    #[inline]
    pub(crate) fn mark_first(&self, top: bool, title_flags: u32) -> bool {
        let slot = &self.seen[usize::from(top)];
        let bit = 1u64 << (title_flags & BUILD_FLAGS_MASK);
        if slot.load(Ordering::Relaxed) & bit != 0 {
            return false;
        }
        slot.fetch_or(bit, Ordering::Relaxed) & bit == 0
    }
}

static SEEN_BUILD_FLAGS: FlagLogTracker = FlagLogTracker::new();

/// Resolves the host D3D12 build flags from the title's raw header word and
/// logs each distinct `(level, title_flags)` set once at `INFO`.
#[inline]
pub(crate) fn resolve_build_flags(top: bool, raw_flags: u32) -> u32 {
    let title = raw_flags & BUILD_FLAGS_MASK;
    let fast_trace = rt_fast_trace();
    let host = map_build_flags(top, title, fast_trace);
    if SEEN_BUILD_FLAGS.mark_first(top, title) {
        log_first_flag_set(top, title, host, fast_trace);
    }
    host
}

#[cold]
#[inline(never)]
fn log_first_flag_set(top: bool, title: u32, host: u32, fast_trace: bool) {
    let level = if top { "top" } else { "bottom" };
    let title_names = format_build_flags(title);
    let host_names = format_build_flags(host);
    tracing::info!(
        level,
        title = format_args!("{title:#x}"),
        title_flags = title_names.as_str(),
        host = format_args!("{host:#x}"),
        host_flags = host_names.as_str(),
        fast_trace,
        "host ray tracing: build flag set first seen ({level} {title:#x} [{title_names}] -> {host:#x} [{host_names}])"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOTH_PREFER: u32 = PREFER_FAST_TRACE | PREFER_FAST_BUILD;

    #[test]
    fn map_build_flags_exhaustive_off_and_on() {
        for top in [false, true] {
            for flags in 0u32..=BUILD_FLAGS_MASK {
                let with_upper = flags | 0xFFFF_FFC0;
                // Off: exact old behaviour (only bits 0..=5 kept).
                assert_eq!(map_build_flags(top, flags, false), flags);
                assert_eq!(map_build_flags(top, with_upper, false), flags);

                let out_on = map_build_flags(top, flags, true);
                assert_eq!(map_build_flags(top, with_upper, true), out_on);
                assert_eq!(out_on & !BUILD_FLAGS_MASK, 0);

                let is_updated = (flags & (ALLOW_UPDATE | PERFORM_UPDATE)) != 0;
                if top || is_updated {
                    // Top-level and updatable/refitted structures are untouched.
                    assert_eq!(out_on, flags, "top={top} flags={flags:#x}");
                } else {
                    // Static bottom-level structures request PREFER_FAST_TRACE
                    // and never combine it with PREFER_FAST_BUILD.
                    let expected = (flags & !PREFER_FAST_BUILD) | PREFER_FAST_TRACE;
                    assert_eq!(out_on, expected, "static bottom flags={flags:#x}");
                    assert_ne!(out_on & PREFER_FAST_TRACE, 0);
                    assert_eq!(out_on & PREFER_FAST_BUILD, 0);
                    assert_ne!(out_on & BOTH_PREFER, BOTH_PREFER);
                    assert_eq!(
                        out_on & (ALLOW_COMPACTION | MINIMIZE_MEMORY),
                        flags & (ALLOW_COMPACTION | MINIMIZE_MEMORY),
                    );
                    assert_eq!(out_on & (ALLOW_UPDATE | PERFORM_UPDATE), 0);
                }

                // Every valid D3D12 input never produces both PREFER bits (on or off).
                if (flags & BOTH_PREFER) != BOTH_PREFER {
                    assert_ne!(map_build_flags(top, flags, false) & BOTH_PREFER, BOTH_PREFER);
                    assert_ne!(out_on & BOTH_PREFER, BOTH_PREFER);
                }

                // Mapping is idempotent in both modes.
                assert_eq!(map_build_flags(top, out_on, true), out_on);
                assert_eq!(map_build_flags(top, map_build_flags(top, flags, false), false), flags);
            }
        }
    }

    #[test]
    fn map_build_flags_representative_sets_and_update_contract() {
        // Static bottom-level structures: promoted to PREFER_FAST_TRACE when on.
        let static_cases = [
            (0x00, 0x04),
            (ALLOW_COMPACTION, ALLOW_COMPACTION | PREFER_FAST_TRACE),
            (PREFER_FAST_TRACE, PREFER_FAST_TRACE),
            (ALLOW_COMPACTION | PREFER_FAST_TRACE, ALLOW_COMPACTION | PREFER_FAST_TRACE),
            (PREFER_FAST_BUILD, PREFER_FAST_TRACE),
            (ALLOW_COMPACTION | PREFER_FAST_BUILD, ALLOW_COMPACTION | PREFER_FAST_TRACE),
            (MINIMIZE_MEMORY, PREFER_FAST_TRACE | MINIMIZE_MEMORY),
            (PREFER_FAST_TRACE | MINIMIZE_MEMORY, PREFER_FAST_TRACE | MINIMIZE_MEMORY),
            (PREFER_FAST_BUILD | MINIMIZE_MEMORY, PREFER_FAST_TRACE | MINIMIZE_MEMORY),
            (
                ALLOW_COMPACTION | PREFER_FAST_BUILD | MINIMIZE_MEMORY,
                ALLOW_COMPACTION | PREFER_FAST_TRACE | MINIMIZE_MEMORY,
            ),
        ];
        for (input, expected_on) in static_cases {
            assert_eq!(map_build_flags(false, input, false), input);
            assert_eq!(map_build_flags(false, input, true), expected_on);
        }

        // Updatable and refitted bottom-level structures: never altered.
        let updated_cases = [
            ALLOW_UPDATE,
            ALLOW_UPDATE | ALLOW_COMPACTION | PREFER_FAST_TRACE,
            ALLOW_UPDATE | PREFER_FAST_BUILD,
            ALLOW_UPDATE | ALLOW_COMPACTION | PREFER_FAST_BUILD,
            ALLOW_UPDATE | PREFER_FAST_BUILD | PERFORM_UPDATE,
            ALLOW_UPDATE | ALLOW_COMPACTION | PREFER_FAST_BUILD | PERFORM_UPDATE,
            PERFORM_UPDATE,
        ];
        for input in updated_cases {
            assert_eq!(map_build_flags(false, input, false), input);
            assert_eq!(map_build_flags(false, input, true), input);
        }

        // Prebuild/full-build flags match in-place PERFORM_UPDATE flags (modulo bit 5).
        for base in [
            ALLOW_UPDATE,
            ALLOW_UPDATE | ALLOW_COMPACTION,
            ALLOW_UPDATE | PREFER_FAST_TRACE,
            ALLOW_UPDATE | PREFER_FAST_BUILD,
            ALLOW_UPDATE | ALLOW_COMPACTION | PREFER_FAST_BUILD,
            ALLOW_UPDATE | MINIMIZE_MEMORY,
        ] {
            for on in [false, true] {
                let full = map_build_flags(false, base, on);
                let update = map_build_flags(false, base | PERFORM_UPDATE, on);
                assert_eq!(full, update & !PERFORM_UPDATE);
            }
        }

        // Top-level structures: never altered regardless of flags.
        for input in [0x00, 0x01, 0x04, 0x06, 0x08, 0x09, 0x0a, 0x0b, 0x14, 0x29, 0x2b] {
            assert_eq!(map_build_flags(true, input, false), input);
            assert_eq!(map_build_flags(true, input, true), input);
        }
    }

    #[test]
    fn flag_log_tracker_marks_each_level_and_set_once() {
        let tracker = FlagLogTracker::new();
        for top in [false, true] {
            for flags in 0u32..=BUILD_FLAGS_MASK {
                assert!(tracker.mark_first(top, flags));
                assert!(!tracker.mark_first(top, flags));
                // Upper bits outside 0x3F map to the same masked set.
                assert!(!tracker.mark_first(top, flags | 0x8000_0040));
            }
        }
    }

    #[test]
    fn format_build_flags_names_bits_cleanly() {
        assert_eq!(format_build_flags(0), "NONE");
        assert_eq!(format_build_flags(0xFF00), "NONE");
        assert_eq!(format_build_flags(ALLOW_UPDATE), "ALLOW_UPDATE");
        assert_eq!(format_build_flags(ALLOW_COMPACTION), "ALLOW_COMPACTION");
        assert_eq!(format_build_flags(PREFER_FAST_TRACE), "PREFER_FAST_TRACE");
        assert_eq!(format_build_flags(PREFER_FAST_BUILD), "PREFER_FAST_BUILD");
        assert_eq!(format_build_flags(MINIMIZE_MEMORY), "MINIMIZE_MEMORY");
        assert_eq!(format_build_flags(PERFORM_UPDATE), "PERFORM_UPDATE");
        assert_eq!(
            format_build_flags(ALLOW_COMPACTION | PREFER_FAST_BUILD),
            "ALLOW_COMPACTION|PREFER_FAST_BUILD",
        );
        assert_eq!(
            format_build_flags(ALLOW_UPDATE | ALLOW_COMPACTION | PREFER_FAST_BUILD | PERFORM_UPDATE),
            "ALLOW_UPDATE|ALLOW_COMPACTION|PREFER_FAST_BUILD|PERFORM_UPDATE",
        );
    }

    #[test]
    fn rt_fast_trace_switch_defaults_off_reads_startup_thread_and_alias() {
        use std::process::Command;
        use std::sync::{Arc, Mutex};
        use std::sync::atomic::AtomicUsize;

        const CHILD: &str = "XIAOHU_TEST_RT_FAST_TRACE_CHILD";
        const EXPECT: &str = "XIAOHU_TEST_RT_FAST_TRACE_EXPECT";

        if std::env::var(CHILD).as_deref() != Ok("1") {
            let test = std::thread::current().name().unwrap().to_owned();
            let cases: [(Option<&str>, Option<&str>, bool); 5] = [
                (None, None, false),
                (Some("1"), None, true),
                (Some("yes"), None, true),
                (None, Some("1"), true),
                (Some("0"), Some("1"), false),
            ];
            for (primary, alias, expect) in cases {
                let mut child = Command::new(std::env::current_exe().unwrap());
                child
                    .args(["--exact", &test])
                    .env(CHILD, "1")
                    .env(EXPECT, if expect { "1" } else { "0" })
                    .env_remove("XIAOHU_RT_FAST_TRACE")
                    .env_remove("VICTORY_RT_FAST_TRACE");
                if let Some(v) = primary {
                    child.env("XIAOHU_RT_FAST_TRACE", v);
                }
                if let Some(v) = alias {
                    child.env("VICTORY_RT_FAST_TRACE", v);
                }
                assert!(
                    child.status().unwrap().success(),
                    "child failed for primary={primary:?} alias={alias:?} expect={expect}",
                );
            }
            return;
        }

        let expect = std::env::var(EXPECT).as_deref() == Ok("1");
        let startup = std::thread::current().id();
        let writes = Arc::new(AtomicUsize::new(0));
        let bytes = Arc::new(Mutex::new(Vec::<u8>::new()));

        #[derive(Clone)]
        struct Capture(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for Capture {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let cap_writes = writes.clone();
        let cap_bytes = bytes.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_ansi(false)
            .with_writer(move || {
                assert_eq!(std::thread::current().id(), startup);
                cap_writes.fetch_add(1, Ordering::Relaxed);
                Capture(cap_bytes.clone())
            })
            .finish();
        tracing::subscriber::set_global_default(subscriber).unwrap();

        // Before init: worker sees default-off and emits no log.
        assert!(!std::thread::spawn(rt_fast_trace).join().unwrap());
        assert_eq!(writes.load(Ordering::Relaxed), 0);

        // Init latches on the startup thread and logs once; repeat calls are no-ops.
        init_rt_fast_trace();
        assert_eq!(std::thread::spawn(rt_fast_trace).join().unwrap(), expect);
        init_rt_fast_trace();
        assert_eq!(writes.load(Ordering::Relaxed), 1);

        let logged = String::from_utf8(bytes.lock().unwrap().clone()).unwrap();
        assert!(logged.contains("XIAOHU_RT_FAST_TRACE"), "missing switch name in log: {logged}");
        assert!(logged.contains(&format!("on={expect}")), "missing state in log: {logged}");
    }

    #[test]
    fn resolve_build_flags_logs_each_distinct_set_once() {
        use std::process::Command;
        use std::sync::{Arc, Mutex};
        use std::sync::atomic::AtomicUsize;

        const CHILD: &str = "XIAOHU_TEST_RT_FLAG_LOG_CHILD";
        const MODE: &str = "XIAOHU_TEST_RT_FLAG_LOG_MODE";

        if std::env::var(CHILD).as_deref() != Ok("1") {
            let test = std::thread::current().name().unwrap().to_owned();
            for mode in ["off", "on"] {
                let mut child = Command::new(std::env::current_exe().unwrap());
                child
                    .args(["--exact", &test])
                    .env(CHILD, "1")
                    .env(MODE, mode)
                    .env_remove("XIAOHU_RT_FAST_TRACE")
                    .env_remove("VICTORY_RT_FAST_TRACE");
                if mode == "on" {
                    child.env("XIAOHU_RT_FAST_TRACE", "1");
                }
                assert!(child.status().unwrap().success(), "child failed for mode={mode}");
            }
            return;
        }

        let on = std::env::var(MODE).as_deref() == Ok("on");
        let writes = Arc::new(AtomicUsize::new(0));
        let bytes = Arc::new(Mutex::new(Vec::<u8>::new()));

        #[derive(Clone)]
        struct Capture(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for Capture {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let cap_writes = writes.clone();
        let cap_bytes = bytes.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_ansi(false)
            .with_writer(move || {
                cap_writes.fetch_add(1, Ordering::Relaxed);
                Capture(cap_bytes.clone())
            })
            .finish();
        tracing::subscriber::set_global_default(subscriber).unwrap();

        init_rt_fast_trace();
        assert_eq!(writes.load(Ordering::Relaxed), 1);

        // Static BLAS with ALLOW_COMPACTION | PREFER_FAST_BUILD (0xa).
        let expected_static = if on {
            ALLOW_COMPACTION | PREFER_FAST_TRACE
        } else {
            ALLOW_COMPACTION | PREFER_FAST_BUILD
        };
        assert_eq!(resolve_build_flags(false, 0x0a), expected_static);
        assert_eq!(writes.load(Ordering::Relaxed), 2);
        // Repeated builds with the same set emit no additional log lines.
        for _ in 0..8 {
            assert_eq!(resolve_build_flags(false, 0x0a), expected_static);
        }
        assert_eq!(writes.load(Ordering::Relaxed), 2);

        // Updatable BLAS (0x09) and TLAS (0x08): logged once each, never altered.
        assert_eq!(resolve_build_flags(false, 0x09), 0x09);
        assert_eq!(resolve_build_flags(false, 0x09), 0x09);
        assert_eq!(resolve_build_flags(true, 0x08), 0x08);
        assert_eq!(resolve_build_flags(true, 0x08), 0x08);
        assert_eq!(writes.load(Ordering::Relaxed), 4);

        let logged = String::from_utf8(bytes.lock().unwrap().clone()).unwrap();
        if on {
            assert!(
                logged.contains("bottom 0xa [ALLOW_COMPACTION|PREFER_FAST_BUILD] -> 0x6 [ALLOW_COMPACTION|PREFER_FAST_TRACE]"),
                "unexpected log: {logged}",
            );
        } else {
            assert!(
                logged.contains("bottom 0xa [ALLOW_COMPACTION|PREFER_FAST_BUILD] -> 0xa [ALLOW_COMPACTION|PREFER_FAST_BUILD]"),
                "unexpected log: {logged}",
            );
        }
        assert!(logged.contains("bottom 0x9 [ALLOW_UPDATE|PREFER_FAST_BUILD] -> 0x9"), "unexpected log: {logged}");
        assert!(logged.contains("top 0x8 [PREFER_FAST_BUILD] -> 0x8"), "unexpected log: {logged}");
    }
}
