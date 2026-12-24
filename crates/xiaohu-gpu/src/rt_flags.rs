//! Build-flag policy and once-per-set logging for host ray-tracing
//! acceleration structures (`XIAOHU_RT_FAST_TRACE` / `VICTORY_RT_FAST_TRACE`
//! and `XIAOHU_RT_TLAS_FAST_BUILD` / `VICTORY_RT_TLAS_FAST_BUILD`).
//!
//! By default (both switches off) every build and prebuild passes the title's
//! masked D3D12 build flags (`flags & 0x3F`) unchanged.
//! - When `XIAOHU_RT_FAST_TRACE=1`, static bottom-level acceleration structures
//!   (no `ALLOW_UPDATE` and no `PERFORM_UPDATE`) ask D3D12 for
//!   `PREFER_FAST_TRACE` with `PREFER_FAST_BUILD` cleared (D3D12 forbids
//!   combining both bits), while top-level structures and any updatable or
//!   refitted structures keep their exact title flags.
//! - When `XIAOHU_RT_TLAS_FAST_BUILD=1`, non-updatable top-level acceleration
//!   structures (`top == true`, no `ALLOW_UPDATE` and no `PERFORM_UPDATE`,
//!   which the title rebuilds from scratch every frame with
//!   `PREFER_FAST_TRACE` or `NONE`) ask D3D12 for `PREFER_FAST_BUILD` with
//!   `PREFER_FAST_TRACE` cleared, while static BLASes keep their high-quality
//!   traversal trees. Because both `prebuild()` and `built()` go through
//!   `resolve_build_flags()`, D3D12 sizing and build flags stay matched.
//!
//! Each distinct `(level, title_flags)` set is logged once at `INFO` with a
//! lock-free relaxed load fast path thereafter.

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
static RT_TLAS_FAST_BUILD: OnceLock<bool> = OnceLock::new();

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

/// Reads and latches `XIAOHU_RT_TLAS_FAST_BUILD` (alias
/// `VICTORY_RT_TLAS_FAST_BUILD`, default off) once on the startup thread,
/// logging its state once.
pub fn init_rt_tlas_fast_build() {
    crate::perf_flags::env_bool_default_off_with_alias(
        &RT_TLAS_FAST_BUILD,
        "XIAOHU_RT_TLAS_FAST_BUILD",
        "VICTORY_RT_TLAS_FAST_BUILD",
        "top-level acceleration structure PREFER_FAST_BUILD build flag",
    );
}

/// Returns the startup-latched `XIAOHU_RT_FAST_TRACE` decision (`false` before
/// [`init_rt_fast_trace`] runs; never reads the process environment on worker
/// threads).
#[inline]
pub(crate) fn rt_fast_trace() -> bool {
    RT_FAST_TRACE.get().copied().unwrap_or(false)
}

/// Returns the startup-latched `XIAOHU_RT_TLAS_FAST_BUILD` decision (`false`
/// before [`init_rt_tlas_fast_build`] runs; never reads the process environment
/// on worker threads).
#[inline]
pub(crate) fn rt_tlas_fast_build() -> bool {
    RT_TLAS_FAST_BUILD.get().copied().unwrap_or(false)
        || crate::roomy_card::on(crate::roomy_card::Item::RtTopFastBuild)
}

/// Cumulative counters for `XIAOHU_RT_TLAS_FAST_BUILD` (relaxed; zero writes when off).
static TLAS_FAST_REMAPPED: AtomicU64 = AtomicU64::new(0);
static TLAS_FAST_BUILDS: AtomicU64 = AtomicU64::new(0);
static TLAS_FAST_INSTANCES: AtomicU64 = AtomicU64::new(0);
static TLAS_FAST_MAX_INSTANCES: AtomicU64 = AtomicU64::new(0);
static TLAS_FAST_LAST_LOGGED: AtomicU64 = AtomicU64::new(0);

/// Records one top-level acceleration structure build emitted while
/// `XIAOHU_RT_TLAS_FAST_BUILD=1` is active.
#[inline]
pub(crate) fn note_tlas_fast_build_recorded(instances: u32) {
    if !rt_tlas_fast_build() {
        return;
    }
    TLAS_FAST_BUILDS.fetch_add(1, Ordering::Relaxed);
    TLAS_FAST_INSTANCES.fetch_add(u64::from(instances), Ordering::Relaxed);
    TLAS_FAST_MAX_INSTANCES.fetch_max(u64::from(instances), Ordering::Relaxed);
}

fn format_tlas_fast_build_line(remapped: u64, builds: u64, instances: u64, max_instances: u64) -> String {
    let avg = if builds > 0 { instances as f64 / builds as f64 } else { 0.0 };
    format!(
        "  host ray tracing, TLAS fast-build (XIAOHU_RT_TLAS_FAST_BUILD): \
         builds={builds}, remapped_headers={remapped}, instances_avg={avg:.1}, instances_max={max_instances}"
    )
}

/// Periodic 5-second INFO status line proving `XIAOHU_RT_TLAS_FAST_BUILD=1` ran
/// with live counts. Silent and allocation-free when off or idle.
pub(crate) fn tlas_fast_build_status_line() {
    if !rt_tlas_fast_build() {
        return;
    }
    let builds = TLAS_FAST_BUILDS.load(Ordering::Relaxed);
    let remapped = TLAS_FAST_REMAPPED.load(Ordering::Relaxed);
    let total = builds.saturating_add(remapped);
    if total == 0 {
        return;
    }
    let prev = TLAS_FAST_LAST_LOGGED.swap(total, Ordering::Relaxed);
    if prev == total {
        return;
    }
    let instances = TLAS_FAST_INSTANCES.load(Ordering::Relaxed);
    let max_instances = TLAS_FAST_MAX_INSTANCES.load(Ordering::Relaxed);
    tracing::info!("{}", format_tlas_fast_build_line(remapped, builds, instances, max_instances));
}

/// Pure build-flag mapping from the title's requested flags to the D3D12 flags
/// passed to `GetRaytracingAccelerationStructurePrebuildInfo` and
/// `BuildRaytracingAccelerationStructure`.
///
/// - Drops console-specific bits outside [`BUILD_FLAGS_MASK`] (`0x3F`).
/// - When both switches are `false` (default), returns the masked title flags
///   unchanged.
/// - When `fast_trace` is `true`, promotes static bottom-level acceleration
///   structures (`!top` with neither `ALLOW_UPDATE` nor `PERFORM_UPDATE`) to
///   `PREFER_FAST_TRACE` while clearing `PREFER_FAST_BUILD`.
/// - When `tlas_fast_build` is `true`, promotes non-updatable top-level
///   acceleration structures (`top` with neither `ALLOW_UPDATE` nor
///   `PERFORM_UPDATE`) to `PREFER_FAST_BUILD` while clearing
///   `PREFER_FAST_TRACE`.
/// - Never combines `PREFER_FAST_TRACE | PREFER_FAST_BUILD` (forbidden by D3D12)
///   and never alters updatable/refitted structures (`ALLOW_UPDATE` /
///   `PERFORM_UPDATE`).
#[inline]
pub(crate) const fn map_build_flags_with(
    top: bool,
    title_flags: u32,
    fast_trace: bool,
    tlas_fast_build: bool,
) -> u32 {
    let flags = title_flags & BUILD_FLAGS_MASK;
    if (flags & (ALLOW_UPDATE | PERFORM_UPDATE)) != 0 {
        return flags;
    }
    if top {
        if !tlas_fast_build {
            return flags;
        }
        return (flags & !PREFER_FAST_TRACE) | PREFER_FAST_BUILD;
    }
    if !fast_trace {
        return flags;
    }
    (flags & !PREFER_FAST_BUILD) | PREFER_FAST_TRACE
}

/// `flags` with `PREFER_FAST_TRACE` turned into `PREFER_FAST_BUILD` for a bottom level that is
/// updated in place (`ALLOW_UPDATE` or `PERFORM_UPDATE`), where `on`
/// (`XIAOHU_INTEL_REFIT_FAST_BUILD`, on for Intel). The full build and every update of it carry
/// the same preference, so both come out alike and D3D12's rule that an update keeps the flags
/// of its build holds. Static bottom levels and top levels stay as they are.
#[inline]
pub(crate) const fn refit_flags(top: bool, flags: u32, on: bool) -> u32 {
    if on && !top && flags & (ALLOW_UPDATE | PERFORM_UPDATE) != 0 && flags & PREFER_FAST_TRACE != 0 {
        (flags & !PREFER_FAST_TRACE) | PREFER_FAST_BUILD
    } else {
        flags
    }
}

/// Convenience wrapper for static-BLAS `PREFER_FAST_TRACE` mapping only.
#[inline]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const fn map_build_flags(top: bool, title_flags: u32, fast_trace: bool) -> u32 {
    map_build_flags_with(top, title_flags, fast_trace, false)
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
    let tlas_fast_build = rt_tlas_fast_build();
    let host = refit_flags(
        top,
        map_build_flags_with(top, title, fast_trace, tlas_fast_build),
        crate::intelgen::intel_refit_fast_build(),
    );
    if top && tlas_fast_build && host != title {
        TLAS_FAST_REMAPPED.fetch_add(1, Ordering::Relaxed);
    }
    if SEEN_BUILD_FLAGS.mark_first(top, title) {
        log_first_flag_set(top, title, host, fast_trace, tlas_fast_build);
    }
    host
}

#[cold]
#[inline(never)]
fn log_first_flag_set(top: bool, title: u32, host: u32, fast_trace: bool, tlas_fast_build: bool) {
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
        tlas_fast_build,
        "host ray tracing: build flag set first seen ({level} {title:#x} [{title_names}] -> {host:#x} [{host_names}])"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOTH_PREFER: u32 = PREFER_FAST_TRACE | PREFER_FAST_BUILD;

    #[test]
    fn refits_ask_for_a_quick_build_only_where_on_and_match_their_full_build() {
        assert_eq!(refit_flags(false, 0x07, true), 0x0b);
        assert_eq!(refit_flags(false, 0x27, true), 0x2b);
        for top in [false, true] {
            for flags in 0u32..=BUILD_FLAGS_MASK {
                assert_eq!(refit_flags(top, flags, false), flags, "off: as the title asks");
                let out = refit_flags(top, flags, true);
                if top || flags & (ALLOW_UPDATE | PERFORM_UPDATE) == 0 || flags & PREFER_FAST_TRACE == 0 {
                    assert_eq!(out, flags, "top={top} flags={flags:#x}");
                } else {
                    assert_eq!(out & BOTH_PREFER, PREFER_FAST_BUILD);
                    assert_eq!(out | BOTH_PREFER, flags | BOTH_PREFER, "no other bit changes");
                }
                assert_eq!(refit_flags(top, out, true), out);
                if flags & ALLOW_UPDATE != 0 {
                    let update = refit_flags(top, flags | PERFORM_UPDATE, true);
                    assert_eq!(update & !PERFORM_UPDATE, refit_flags(top, flags & !PERFORM_UPDATE, true));
                }
            }
        }
    }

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

    #[test]
    fn map_build_flags_with_tlas_fast_build_exhaustive_and_orthogonal() {
        for top in [false, true] {
            for flags in 0u32..=BUILD_FLAGS_MASK {
                let with_upper = flags | 0xFFFF_FFC0;
                // Both switches off: exact masked title flags.
                assert_eq!(map_build_flags_with(top, with_upper, false, false), flags);

                for fast_trace in [false, true] {
                    let out = map_build_flags_with(top, with_upper, fast_trace, true);
                    assert_eq!(out & !BUILD_FLAGS_MASK, 0);
                    let is_updated = (flags & (ALLOW_UPDATE | PERFORM_UPDATE)) != 0;
                    if top {
                        if is_updated {
                            assert_eq!(out, flags, "updatable top flags={flags:#x}");
                        } else {
                            let expected = (flags & !PREFER_FAST_TRACE) | PREFER_FAST_BUILD;
                            assert_eq!(out, expected, "non-updatable top flags={flags:#x}");
                            assert_ne!(out & PREFER_FAST_BUILD, 0);
                            assert_eq!(out & PREFER_FAST_TRACE, 0);
                            assert_ne!(out & BOTH_PREFER, BOTH_PREFER);
                            assert_eq!(
                                out & (ALLOW_COMPACTION | MINIMIZE_MEMORY),
                                flags & (ALLOW_COMPACTION | MINIMIZE_MEMORY),
                            );
                        }
                    } else {
                        // Bottom-level mapping is completely unaffected by tlas_fast_build.
                        assert_eq!(out, map_build_flags(false, flags, fast_trace));
                    }
                    // Idempotent under both switches.
                    assert_eq!(map_build_flags_with(top, out, fast_trace, true), out);
                }
            }
        }
        // Representative title TLAS flag sets from 3.4.0 logs: 0x0 [NONE] and 0x4 [PREFER_FAST_TRACE].
        assert_eq!(map_build_flags_with(true, 0x0, false, true), PREFER_FAST_BUILD);
        assert_eq!(map_build_flags_with(true, PREFER_FAST_TRACE, false, true), PREFER_FAST_BUILD);
        assert_eq!(
            map_build_flags_with(true, ALLOW_UPDATE | PREFER_FAST_TRACE, false, true),
            ALLOW_UPDATE | PREFER_FAST_TRACE,
        );
    }

    #[test]
    fn format_tlas_fast_build_line_reports_counts_and_switch_name() {
        let line = format_tlas_fast_build_line(120, 60, 600_000, 12_345);
        assert!(line.contains("XIAOHU_RT_TLAS_FAST_BUILD"), "{line}");
        assert!(line.contains("builds=60"), "{line}");
        assert!(line.contains("remapped_headers=120"), "{line}");
        assert!(line.contains("instances_avg=10000.0"), "{line}");
        assert!(line.contains("instances_max=12345"), "{line}");
    }

    #[test]
    fn rt_tlas_fast_build_switch_defaults_off_reads_startup_thread_and_alias() {
        use std::process::Command;
        use std::sync::{Arc, Mutex};
        use std::sync::atomic::AtomicUsize;

        const CHILD: &str = "XIAOHU_TEST_RT_TLAS_FAST_BUILD_CHILD";
        const EXPECT: &str = "XIAOHU_TEST_RT_TLAS_FAST_BUILD_EXPECT";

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
                    .env_remove("XIAOHU_RT_TLAS_FAST_BUILD")
                    .env_remove("VICTORY_RT_TLAS_FAST_BUILD");
                if let Some(v) = primary {
                    child.env("XIAOHU_RT_TLAS_FAST_BUILD", v);
                }
                if let Some(v) = alias {
                    child.env("VICTORY_RT_TLAS_FAST_BUILD", v);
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

        assert!(!std::thread::spawn(rt_tlas_fast_build).join().unwrap());
        assert_eq!(writes.load(Ordering::Relaxed), 0);

        init_rt_tlas_fast_build();
        assert_eq!(std::thread::spawn(rt_tlas_fast_build).join().unwrap(), expect);
        init_rt_tlas_fast_build();
        assert_eq!(writes.load(Ordering::Relaxed), 1);

        let mapped = resolve_build_flags(true, PREFER_FAST_TRACE);
        assert_eq!(mapped, if expect { PREFER_FAST_BUILD } else { PREFER_FAST_TRACE });
        note_tlas_fast_build_recorded(4096);
        tlas_fast_build_status_line();

        let logged = String::from_utf8(bytes.lock().unwrap().clone()).unwrap();
        assert!(logged.contains("XIAOHU_RT_TLAS_FAST_BUILD"), "missing switch name in log: {logged}");
        assert!(logged.contains(&format!("on={expect}")), "missing state in log: {logged}");
        if expect {
            assert!(logged.contains("builds=1"), "missing counts line in log: {logged}");
            assert!(logged.contains("instances_max=4096"), "missing max instances in log: {logged}");
        } else {
            assert!(!logged.contains("builds=1"), "unexpected status line when off: {logged}");
        }
    }
}
