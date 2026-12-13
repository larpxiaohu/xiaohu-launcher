//! Environment-variable feature flags for GPU CPU-overhead optimizations.
//! Every optimization defaults to ON; set `<FLAG>=0` or `<FLAG>=off` to
//! disable it for A/B testing without rebuilding. Set `XIAOHU_CPU_FAST=0`
//! (alias `VICTORY_CPU_FAST=0`) to turn all 13 tri-state CPU fast-path
//! switches off at once unless overridden individually.

use std::sync::OnceLock;

pub(crate) fn prewarm_enabled(cell: &OnceLock<bool>, var: &str, label: &str) -> bool {
    *cell.get_or_init(|| {
        let on = xiaohu_core::switch::prewarm_opt_in(var);
        tracing::info!(on, "perf: {label} ({var})");
        on
    })
}

/// Retry a failed critical-frame ideal processor hint on later role entries.
pub fn critical_ideal_retry() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(
        &ENABLED,
        "XIAOHU_CRITICAL_IDEAL_RETRY",
        "retry critical ideal processor",
    )
}

pub fn diag_p1_ops() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(&ON, "XIAOHU_DIAG_P1_OPS", "lighting recorder operation samples")
}

static AMBIENT_GATHER_TILE128: OnceLock<bool> = OnceLock::new();

/// Resolve this frame-path switch after startup overrides and logging setup.
pub fn init_ambient_gather_tile128() {
    env_bool_default_off(
        &AMBIENT_GATHER_TILE128,
        "XIAOHU_AMBIENT_GATHER_TILE128",
        "stage 128 ambient gather cells per tile",
    );
}

pub(crate) fn ambient_gather_tile128() -> bool {
    AMBIENT_GATHER_TILE128.get().copied().unwrap_or(false)
}

static SKIP_UNREGISTERED_HEAP_SNAPSHOT: OnceLock<bool> = OnceLock::new();

/// Resolve this frame-path switch after startup overrides and logging setup.
pub fn init_skip_unregistered_heap_snapshot() {
    env_bool_default_off(
        &SKIP_UNREGISTERED_HEAP_SNAPSHOT,
        "XIAOHU_SKIP_UNREGISTERED_HEAP_SNAPSHOT",
        "skip range snapshots when dropping unregistered descriptor heaps",
    );
}

pub(crate) fn skip_unregistered_heap_snapshot() -> bool {
    SKIP_UNREGISTERED_HEAP_SNAPSHOT.get().copied().unwrap_or(false)
}

static FG_SKIP_UNUSED_CLOCK: OnceLock<bool> = OnceLock::new();

/// Resolve this frame-path switch after startup overrides and logging setup.
pub fn init_fg_skip_unused_clock() {
    env_bool_default_off(
        &FG_SKIP_UNUSED_CLOCK,
        "XIAOHU_FG_SKIP_UNUSED_CLOCK",
        "skip the frame generation cooldown clock without a refusal",
    );
}

pub(crate) fn fg_skip_unused_clock() -> bool {
    FG_SKIP_UNUSED_CLOCK.get().copied().unwrap_or(false)
}

static REUSE_COPY_BOUNCE: OnceLock<bool> = OnceLock::new();

/// Resolve this frame-path switch after startup overrides and logging setup.
pub fn init_reuse_copy_bounce() {
    env_bool_default_off(
        &REUSE_COPY_BOUNCE,
        "XIAOHU_REUSE_COPY_BOUNCE",
        "reuse the first same-buffer copy bounce within a recording",
    );
}

pub(crate) fn reuse_copy_bounce() -> bool {
    REUSE_COPY_BOUNCE.get().copied().unwrap_or(false)
}

static DEFER_SAMPLER_PADDING: OnceLock<bool> = OnceLock::new();

/// Resolve this frame-path switch after startup overrides and logging setup.
pub fn init_defer_sampler_padding() {
    env_bool_default_off(
        &DEFER_SAMPLER_PADDING,
        "XIAOHU_DEFER_SAMPLER_PADDING",
        "defer redundant sampler heap padding",
    );
}

pub(crate) fn defer_sampler_padding() -> bool {
    DEFER_SAMPLER_PADDING.get().copied().unwrap_or(false)
}

static BLOCK_LAYOUT_COMPARE: OnceLock<bool> = OnceLock::new();

/// Resolve this frame-path switch after startup overrides and logging setup.
pub fn init_block_layout_compare() {
    env_bool_default_off(
        &BLOCK_LAYOUT_COMPARE,
        "XIAOHU_BLOCK_LAYOUT_COMPARE",
        "compare descriptor layout shapes in blocks",
    );
}

pub(crate) fn block_layout_compare() -> bool {
    BLOCK_LAYOUT_COMPARE.get().copied().unwrap_or(false)
}

static ASYNC_PAGING: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_ASYNC_PAGING` once at startup (default ON since 3.2.4;
/// `XIAOHU_ASYNC_PAGING=0` restores the 3.2.3 frame-path residency work).
///
/// When enabled, moves WDDM `SetResidencyPriority` hints to a batched
/// background residency thread, moves streamed-arena `VirtualFree(MEM_DECOMMIT)`
/// off the pager lock onto a bounded background decommit thread, and moves
/// per-frame DXGI/commit budget polling (`cardmem::look`) off the frame path.
pub fn init_async_paging() {
    env_bool(
        &ASYNC_PAGING,
        "XIAOHU_ASYNC_PAGING",
        "move residency priorities, arena decommits, and budget checks off the frame path",
    );
}

#[inline]
pub fn async_paging() -> bool {
    ASYNC_PAGING.get().copied().unwrap_or(false)
}
static FENCE_WAKE_DIRECT: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_FENCE_WAKE_DIRECT` on the startup thread (default OFF).
///
/// When enabled, every fence publication (including bottom-of-pipe writes into
/// a fence's GPU address) wakes `WaitOnAddress`, `Condvar`, and event waiters
/// directly with `SeqCst` ordering, the title fence wait hook stops relying on
/// its 25 ms safety timeout and counts missed wakes, and targeted null-event
/// fence waits see signals already in hand on the relay thread instead of
/// draining unrelated flights.
pub fn init_fence_wake_direct() {
    env_bool_default_off(
        &FENCE_WAKE_DIRECT,
        "XIAOHU_FENCE_WAKE_DIRECT",
        "direct fence signal wakes, in-hand targeted wait, and missed-wake counting",
    );
}

#[inline]
pub fn fence_wake_direct() -> bool {
    FENCE_WAKE_DIRECT.get().copied().unwrap_or(false)
}
static PIPELINE_AHEAD: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_PIPELINE_AHEAD` on the startup thread (default OFF).
///
/// When enabled, starts saved-manifest warmup right after host device and
/// render-phase hook setup (before DLSS init and title boot), prioritizes
/// previously-drawn manifest entries for warm residency, builds world-load and
/// newly created/bound in-play pipelines on worker threads ahead of first draw,
/// warms worker-built mesh pipelines off the frame thread, and parallelizes
/// cold two-stage shader translation. Never skips or alters any draw.
pub fn init_pipeline_ahead() {
    env_bool_default_off(
        &PIPELINE_AHEAD,
        "XIAOHU_PIPELINE_AHEAD",
        "warm manifest pipelines early, build ahead on workers, and pre-warm mesh binds",
    );
}

#[inline]
pub fn pipeline_ahead() -> bool {
    PIPELINE_AHEAD.get().copied().unwrap_or(false)
}

/// Minimum reported DXGI dedicated VRAM in MiB (`7 GiB`) for enabling strict
/// alias-pool sharing by default.
///
/// Covers real 8 GB+ GPUs whose DXGI `DedicatedVideoMemory` reports slightly
/// below `8,192 MiB` after WDDM reservation (e.g. ~7,899–8,016 MiB on NVIDIA
/// 8 GB cards, ~8,151 MiB on AMD 8 GB cards), while keeping <= 6 GB GPUs
/// (at most `6,144 MiB`) and unknown/UMA adapters on the previous any-page
/// overlap until tested.
pub const ALIAS_SHARE_STRICT_MIN_VRAM_MB: u64 = 7_168;

/// Reason the effective `XIAOHU_ALIAS_SHARE_STRICT` setting was chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AliasShareStrictReason {
    /// Explicitly forced on or off via `XIAOHU_ALIAS_SHARE_STRICT` / `VICTORY_ALIAS_SHARE_STRICT`.
    EnvOverride,
    /// Automatically enabled because the host card has >= 8 GB dedicated VRAM.
    CardVramAtLeast8Gb,
    /// Automatically kept off because the host card has <= 6 GB dedicated VRAM.
    CardVramUnder8Gb,
    /// Automatically kept off because the host card's dedicated VRAM size is unknown.
    CardVramUnknown,
}

impl AliasShareStrictReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::EnvOverride => "env override",
            Self::CardVramAtLeast8Gb => "default on (>= 8 GB dedicated VRAM)",
            Self::CardVramUnder8Gb => "default off (<= 6 GB dedicated VRAM)",
            Self::CardVramUnknown => "default off (dedicated VRAM unknown)",
        }
    }
}

/// Pure decision table for `XIAOHU_ALIAS_SHARE_STRICT`:
/// - `Some(false)` (`=0`/`off`/`false`/`no`) turns strict sharing off everywhere.
/// - `Some(true)` (`=1`/`on`/`true`/`yes`) forces strict sharing on everywhere.
/// - `None` (unset / blank / `auto`) enables strict sharing on cards with
///   >= 8 GB dedicated VRAM (`>= ALIAS_SHARE_STRICT_MIN_VRAM_MB`) and keeps the
///   3.2.4 any-shared-page behaviour at <= 6 GB or when VRAM is unknown.
pub const fn decide_alias_share_strict(
    env_override: Option<bool>,
    dedicated_vram_mb: Option<u64>,
) -> (bool, AliasShareStrictReason) {
    match env_override {
        Some(on) => (on, AliasShareStrictReason::EnvOverride),
        None => match dedicated_vram_mb {
            Some(mb) if mb >= ALIAS_SHARE_STRICT_MIN_VRAM_MB => {
                (true, AliasShareStrictReason::CardVramAtLeast8Gb)
            }
            Some(mb) if mb > 0 => (false, AliasShareStrictReason::CardVramUnder8Gb),
            _ => (false, AliasShareStrictReason::CardVramUnknown),
        },
    }
}

/// Parses `XIAOHU_ALIAS_SHARE_STRICT` (or legacy `VICTORY_ALIAS_SHARE_STRICT`).
///
/// A non-empty primary value takes precedence over the legacy alias. Recognises
/// `1`/`true`/`on`/`yes` (`Some(true)`), `0`/`false`/`off`/`no` (`Some(false)`),
/// and `auto` (`None`, without warning). Unset, blank, or unrecognised values
/// return `None` (with a warning on unrecognised words) so the automatic VRAM
/// rule applies.
fn parse_alias_share_strict_override(
    primary: Option<&std::ffi::OsStr>,
    alias: Option<&std::ffi::OsStr>,
) -> Option<bool> {
    let non_empty = |v: &&std::ffi::OsStr| v.to_str().is_none_or(|s| !s.trim().is_empty());
    let (name, value) = if let Some(v) = primary.filter(non_empty) {
        ("XIAOHU_ALIAS_SHARE_STRICT", v)
    } else if let Some(v) = alias.filter(non_empty) {
        ("VICTORY_ALIAS_SHARE_STRICT", v)
    } else {
        return None;
    };
    match xiaohu_core::switch::word_in(
        name,
        Some(value),
        &["1", "true", "on", "yes", "0", "false", "off", "no", "auto"],
    ) {
        Some("1" | "true" | "on" | "yes") => Some(true),
        Some("0" | "false" | "off" | "no") => Some(false),
        _ => None,
    }
}

fn read_alias_share_strict_override() -> Option<bool> {
    parse_alias_share_strict_override(
        std::env::var_os("XIAOHU_ALIAS_SHARE_STRICT").as_deref(),
        std::env::var_os("VICTORY_ALIAS_SHARE_STRICT").as_deref(),
    )
}

static ALIAS_SHARE_STRICT_OVERRIDE: OnceLock<Option<bool>> = OnceLock::new();
static ALIAS_SHARE_STRICT: OnceLock<bool> = OnceLock::new();

/// Read and latch `XIAOHU_ALIAS_SHARE_STRICT` (alias `VICTORY_ALIAS_SHARE_STRICT`)
/// on the startup thread so worker threads never touch the process environment.
///
/// The final effective decision (and its once-only info log with the card size)
/// is latched in [`resolve_alias_share_strict`] once the D3D12 host adapter is
/// created.
pub fn init_alias_share_strict() {
    let _ = ALIAS_SHARE_STRICT_OVERRIDE.get_or_init(read_alias_share_strict_override);
}

/// Latch and log (once, with the card's dedicated VRAM size) the effective
/// `XIAOHU_ALIAS_SHARE_STRICT` decision for this run.
///
/// Default ON for cards with >= 8 GB dedicated VRAM (`>= 7,168 MiB` reported by
/// DXGI, preventing partial-page clobbering that caused car reflection flicker),
/// default OFF at <= 6 GB or unknown VRAM until tested; `=0` turns it off
/// everywhere, `=1` forces it on everywhere.
pub fn resolve_alias_share_strict(dedicated_vram_mb: Option<u64>) -> bool {
    *ALIAS_SHARE_STRICT.get_or_init(|| {
        let env_override = *ALIAS_SHARE_STRICT_OVERRIDE.get_or_init(read_alias_share_strict_override);
        let (on, reason) = decide_alias_share_strict(env_override, dedicated_vram_mb);
        tracing::info!(
            on,
            reason = reason.as_str(),
            card_vram_mb = dedicated_vram_mb.unwrap_or(0),
            min_vram_mb = ALIAS_SHARE_STRICT_MIN_VRAM_MB,
            "perf: strict alias-pool sharing (all pages of smaller member) (XIAOHU_ALIAS_SHARE_STRICT)"
        );
        on
    })
}

#[inline]
pub fn alias_share_strict() -> bool {
    if let Some(&on) = ALIAS_SHARE_STRICT.get() {
        return on;
    }
    ALIAS_SHARE_STRICT_OVERRIDE
        .get()
        .copied()
        .flatten()
        .unwrap_or(false)
}

static ALIAS_SHARE_BY_NEED: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_ALIAS_SHARE_BY_NEED` (alias `VICTORY_ALIAS_SHARE_BY_NEED`)
/// on the startup thread (default OFF).
///
/// When enabled, on a discrete NVIDIA card on native Windows whose budget is
/// at or above the card rule's line and under 16 GiB (in practice a 16 GB
/// card), a placement of the alias pool whose members would take over a
/// quarter of the budget with memory of their own each shares host memory
/// anyway, always under the strict all-pages rule (as
/// `XIAOHU_ALIAS_SHARE_STRICT=1`, whatever that switch says). An explicit
/// `XIAOHU_ALIAS_SHARE` decides first.
pub fn init_alias_share_by_need() {
    env_bool_default_off_with_alias(
        &ALIAS_SHARE_BY_NEED,
        "XIAOHU_ALIAS_SHARE_BY_NEED",
        "VICTORY_ALIAS_SHARE_BY_NEED",
        "alias-pool sharing by need on larger NVIDIA cards (strict all-pages rule)",
    );
}

#[inline]
pub fn alias_share_by_need() -> bool {
    ALIAS_SHARE_BY_NEED.get().copied().unwrap_or(false)
}

static ALIAS_INIT: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_ALIAS_INIT` (alias `VICTORY_ALIAS_INIT`) on the startup
/// thread (default OFF).
///
/// When enabled and `XIAOHU_ALIAS_SHARE` is active, each texture placed in an
/// alias-pool heap is discard-initialised (`UNDEFINED` -> initial layout with
/// `DISCARD`) ahead of its first use, ordered without clobbering overlapping
/// live pool members and synchronised across graphics/compute queues.
pub fn init_alias_init() {
    env_bool_default_off_with_alias(
        &ALIAS_INIT,
        "XIAOHU_ALIAS_INIT",
        "VICTORY_ALIAS_INIT",
        "discard-initialise placed alias-pool textures before first use",
    );
}

#[inline]
pub fn alias_init() -> bool {
    ALIAS_INIT.get().copied().unwrap_or(false)
}

static LAZY_DEPTH_TWINS: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_LAZY_DEPTH_TWINS` (alias `VICTORY_LAZY_DEPTH_TWINS`) on
/// the startup thread (default OFF).
///
/// When enabled, depth-stencil textures created with `ALLOW_UNORDERED_ACCESS`
/// defer allocating their colour/depth-plane UAV twin resources until first
/// actual UAV view creation, legacy UAV barrier, or transition into
/// `LAYOUT_UNORDERED_ACCESS`, instead of allocating them eagerly alongside
/// every host depth texture.
pub fn init_lazy_depth_twins() {
    env_bool_default_off_with_alias(
        &LAZY_DEPTH_TWINS,
        "XIAOHU_LAZY_DEPTH_TWINS",
        "VICTORY_LAZY_DEPTH_TWINS",
        "lazy depth-buffer UAV twin allocation",
    );
}

#[inline]
pub fn lazy_depth_twins() -> bool {
    LAZY_DEPTH_TWINS.get().copied().unwrap_or(false)
}
#[cfg(test)]
#[path = "perf_flag_startup_test.rs"]
mod startup_test;

#[test]
fn ambient_gather_tile128_startup_thread() {
    startup_test::check(
        "XIAOHU_AMBIENT_GATHER_TILE128",
        init_ambient_gather_tile128,
        ambient_gather_tile128,
    );
}

#[test]
fn skip_unregistered_heap_snapshot_startup_thread() {
    startup_test::check(
        "XIAOHU_SKIP_UNREGISTERED_HEAP_SNAPSHOT",
        init_skip_unregistered_heap_snapshot,
        skip_unregistered_heap_snapshot,
    );
}

#[test]
fn fg_skip_unused_clock_startup_thread() {
    startup_test::check(
        "XIAOHU_FG_SKIP_UNUSED_CLOCK",
        init_fg_skip_unused_clock,
        fg_skip_unused_clock,
    );
}

#[test]
fn reuse_copy_bounce_startup_thread() {
    startup_test::check(
        "XIAOHU_REUSE_COPY_BOUNCE",
        init_reuse_copy_bounce,
        reuse_copy_bounce,
    );
}

#[test]
fn defer_sampler_padding_startup_thread() {
    startup_test::check(
        "XIAOHU_DEFER_SAMPLER_PADDING",
        init_defer_sampler_padding,
        defer_sampler_padding,
    );
}

#[test]
fn block_layout_compare_startup_thread() {
    startup_test::check(
        "XIAOHU_BLOCK_LAYOUT_COMPARE",
        init_block_layout_compare,
        block_layout_compare,
    );
}

#[test]
fn async_paging_startup_thread() {
    startup_test::check_default_on("XIAOHU_ASYNC_PAGING", init_async_paging, async_paging);
}
#[test]
fn fence_wake_direct_startup_thread() {
    startup_test::check(
        "XIAOHU_FENCE_WAKE_DIRECT",
        init_fence_wake_direct,
        fence_wake_direct,
    );
}
#[test]
fn pipeline_ahead_startup_thread() {
    startup_test::check("XIAOHU_PIPELINE_AHEAD", init_pipeline_ahead, pipeline_ahead);
}
#[test]
fn alias_share_strict_decision_table() {
    use AliasShareStrictReason as R;

    // Auto (env unset): off for unknown/zero/<=6 GB, on for >=8 GB (real DXGI sizes >= 7,168 MiB).
    assert_eq!(decide_alias_share_strict(None, None), (false, R::CardVramUnknown));
    assert_eq!(decide_alias_share_strict(None, Some(0)), (false, R::CardVramUnknown));
    assert_eq!(decide_alias_share_strict(None, Some(512)), (false, R::CardVramUnder8Gb));
    assert_eq!(decide_alias_share_strict(None, Some(4_096)), (false, R::CardVramUnder8Gb));
    assert_eq!(decide_alias_share_strict(None, Some(5_980)), (false, R::CardVramUnder8Gb));
    assert_eq!(decide_alias_share_strict(None, Some(6_144)), (false, R::CardVramUnder8Gb));
    assert_eq!(
        decide_alias_share_strict(None, Some(ALIAS_SHARE_STRICT_MIN_VRAM_MB - 1)),
        (false, R::CardVramUnder8Gb),
    );
    assert_eq!(
        decide_alias_share_strict(None, Some(ALIAS_SHARE_STRICT_MIN_VRAM_MB)),
        (true, R::CardVramAtLeast8Gb),
    );
    // Real 8 GB cards (NVIDIA ~7,899-8,016 MiB, AMD ~8,151 MiB, exact 8,192 MiB) and larger cards.
    for mb in [7_899, 7_968, 8_016, 8_151, 8_192, 10_067, 10_240, 12_010, 12_288, 16_384, 24_576] {
        assert_eq!(
            decide_alias_share_strict(None, Some(mb)),
            (true, R::CardVramAtLeast8Gb),
            "expected strict ON by default for {mb} MiB card"
        );
    }

    // Explicit =0 turns strict off everywhere (including 8 GB / 12 GB / 24 GB cards).
    for vram in [None, Some(0), Some(6_144), Some(7_899), Some(8_192), Some(12_010), Some(24_576)] {
        assert_eq!(
            decide_alias_share_strict(Some(false), vram),
            (false, R::EnvOverride),
            "expected =0 to force off for {vram:?}"
        );
    }

    // Explicit =1 forces strict on everywhere (including <= 6 GB and unknown VRAM).
    for vram in [None, Some(0), Some(4_096), Some(5_980), Some(6_144), Some(7_899), Some(12_010)] {
        assert_eq!(
            decide_alias_share_strict(Some(true), vram),
            (true, R::EnvOverride),
            "expected =1 to force on for {vram:?}"
        );
    }
}

#[test]
fn alias_share_strict_env_parser() {
    use std::ffi::OsStr;
    let parse = |p: Option<&str>, a: Option<&str>| {
        parse_alias_share_strict_override(p.map(OsStr::new), a.map(OsStr::new))
    };

    assert_eq!(parse(None, None), None);
    assert_eq!(parse(Some(""), Some("")), None);
    assert_eq!(parse(Some("   "), Some("auto")), None);

    for on in ["1", "on", "ON", "true", " yes ", " 1 "] {
        assert_eq!(parse(Some(on), None), Some(true), "primary {on:?}");
        assert_eq!(parse(None, Some(on)), Some(true), "alias {on:?}");
    }
    for off in ["0", "off", "OFF", "false", " no ", " 0 "] {
        assert_eq!(parse(Some(off), None), Some(false), "primary {off:?}");
        assert_eq!(parse(None, Some(off)), Some(false), "alias {off:?}");
    }
    for auto in ["auto", " AUTO ", "unknown_word"] {
        assert_eq!(parse(Some(auto), None), None, "primary {auto:?}");
    }

    // Non-empty primary wins over legacy alias (including explicit off or auto).
    assert_eq!(parse(Some("0"), Some("1")), Some(false));
    assert_eq!(parse(Some("1"), Some("0")), Some(true));
    assert_eq!(parse(Some("auto"), Some("1")), None);
    assert_eq!(parse(Some("invalid"), Some("1")), None);
    // Blank primary falls through to legacy alias.
    assert_eq!(parse(Some("   "), Some("0")), Some(false));
    assert_eq!(parse(Some(""), Some("1")), Some(true));
}

#[test]
fn alias_share_strict_startup_thread() {
    use std::process::Command;
    use std::sync::{Arc, Mutex};

    const CHILD: &str = "XIAOHU_TEST_STRICT_CHILD";
    const VRAM: &str = "XIAOHU_TEST_STRICT_VRAM";
    const EXPECT: &str = "XIAOHU_TEST_STRICT_EXPECT";

    if std::env::var(CHILD).as_deref() != Ok("1") {
        let current = std::thread::current();
        let test = current.name().unwrap();
        let cases: &[(Option<&str>, Option<&str>, Option<u64>, bool)] = &[
            (None, None, Some(12_010), true),
            (None, None, Some(7_899), true),
            (None, None, Some(6_144), false),
            (None, None, None, false),
            (Some("0"), None, Some(12_010), false),
            (Some("1"), None, Some(6_144), true),
            (None, Some("0"), Some(12_010), false),
            (Some("0"), Some("1"), Some(12_010), false),
        ];
        for &(primary, alias, vram, expect) in cases {
            let mut child = Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", test])
                .env(CHILD, "1")
                .env(EXPECT, if expect { "1" } else { "0" })
                .env_remove("XIAOHU_ALIAS_SHARE_STRICT")
                .env_remove("VICTORY_ALIAS_SHARE_STRICT")
                .env_remove(VRAM);
            if let Some(v) = primary {
                child.env("XIAOHU_ALIAS_SHARE_STRICT", v);
            }
            if let Some(v) = alias {
                child.env("VICTORY_ALIAS_SHARE_STRICT", v);
            }
            if let Some(mb) = vram {
                child.env(VRAM, mb.to_string());
            }
            assert!(
                child.status().unwrap().success(),
                "child failed for primary={primary:?} alias={alias:?} vram={vram:?} expect={expect}"
            );
        }
        return;
    }

    let expect = std::env::var(EXPECT).as_deref() == Ok("1");
    let vram = std::env::var(VRAM).ok().and_then(|v| v.parse::<u64>().ok());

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

    let bytes = Arc::new(Mutex::new(Vec::<u8>::new()));
    let writes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let cap_bytes = bytes.clone();
    let cap_writes = writes.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_ansi(false)
        .with_writer(move || {
            cap_writes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Capture(cap_bytes.clone())
        })
        .finish();
    tracing::subscriber::set_global_default(subscriber).unwrap();

    // Before init/resolve: worker sees false and emits nothing.
    assert!(!std::thread::spawn(alias_share_strict).join().unwrap());
    assert_eq!(writes.load(std::sync::atomic::Ordering::Relaxed), 0);

    // Startup thread latches env; resolve latches decision with card size and logs once.
    init_alias_share_strict();
    assert_eq!(resolve_alias_share_strict(vram), expect);
    assert_eq!(std::thread::spawn(alias_share_strict).join().unwrap(), expect);

    // A second resolve with a different card size is a no-op and does not log again.
    let other_vram = if vram.unwrap_or(0) >= ALIAS_SHARE_STRICT_MIN_VRAM_MB {
        Some(4_096)
    } else {
        Some(16_384)
    };
    assert_eq!(resolve_alias_share_strict(other_vram), expect);
    assert_eq!(writes.load(std::sync::atomic::Ordering::Relaxed), 1);

    let logged = String::from_utf8(bytes.lock().unwrap().clone()).unwrap();
    assert!(logged.contains("XIAOHU_ALIAS_SHARE_STRICT"), "missing switch name in log: {logged}");
    assert!(
        logged.contains(&format!("card_vram_mb={}", vram.unwrap_or(0))),
        "missing card size in log: {logged}"
    );
    assert!(
        logged.contains(&format!("on={expect}")),
        "missing decision in log: {logged}"
    );
}
#[test]
fn alias_share_by_need_startup_thread() {
    startup_test::check(
        "XIAOHU_ALIAS_SHARE_BY_NEED",
        init_alias_share_by_need,
        alias_share_by_need,
    );
}
#[test]
fn alias_init_startup_thread() {
    startup_test::check("XIAOHU_ALIAS_INIT", init_alias_init, alias_init);
}
#[test]
fn lazy_depth_twins_startup_thread() {
    startup_test::check(
        "XIAOHU_LAZY_DEPTH_TWINS",
        init_lazy_depth_twins,
        lazy_depth_twins,
    );
}
#[test]
fn lazy_depth_twins_victory_alias() {
    const CHILD: &str = "XIAOHU_TEST_LAZY_DEPTH_TWINS_ALIAS";
    const EXPECT: &str = "XIAOHU_TEST_LAZY_DEPTH_TWINS_EXPECT";
    if std::env::var(CHILD).as_deref() != Ok("1") {
        let test = std::thread::current().name().unwrap().to_owned();
        let cases: [(Option<&str>, Option<&str>, bool); 3] = [
            (None, Some("1"), true),
            (None, Some("0"), false),
            (Some("0"), Some("1"), false),
        ];
        for (primary, alias, expect) in cases {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", &test])
                .env(CHILD, "1")
                .env(EXPECT, if expect { "1" } else { "0" })
                .env_remove("XIAOHU_LAZY_DEPTH_TWINS")
                .env_remove("VICTORY_LAZY_DEPTH_TWINS");
            if let Some(v) = primary {
                child.env("XIAOHU_LAZY_DEPTH_TWINS", v);
            }
            if let Some(v) = alias {
                child.env("VICTORY_LAZY_DEPTH_TWINS", v);
            }
            assert!(
                child.status().unwrap().success(),
                "alias case primary={primary:?} alias={alias:?} expect={expect} failed"
            );
        }
        return;
    }
    let expect = std::env::var(EXPECT).as_deref() == Ok("1");
    assert!(!std::thread::spawn(lazy_depth_twins).join().unwrap());
    init_lazy_depth_twins();
    assert_eq!(std::thread::spawn(lazy_depth_twins).join().unwrap(), expect);
}
/// Where a tri-state CPU fast-path switch got its effective value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CpuSwitchSource {
    Default,
    Switch,
    MasterOff,
}

impl CpuSwitchSource {
    pub const fn label(self) -> &'static str {
        match self {
            CpuSwitchSource::Default => "default",
            CpuSwitchSource::Switch => "switch",
            CpuSwitchSource::MasterOff => "master off",
        }
    }
}

/// Public tri-state value reported for each of the 13 CPU fast-path switches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CpuFastMode {
    Off,
    On,
    Verify,
}

impl CpuFastMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            CpuFastMode::Off => "off",
            CpuFastMode::On => "on",
            CpuFastMode::Verify => "verify",
        }
    }
}

/// One of the 13 CPU fast-path switches, its effective mode, and where it came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuFastSwitch {
    pub name: &'static str,
    pub alias: &'static str,
    pub mode: CpuFastMode,
    pub source: CpuSwitchSource,
}

/// Snapshot of the master `XIAOHU_CPU_FAST` switch and all 13 CPU fast-path switches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CpuFastReport {
    pub master_on: bool,
    pub switches: [CpuFastSwitch; 13],
}

/// Parses the master `XIAOHU_CPU_FAST` / `VICTORY_CPU_FAST` switch (default ON).
/// `XIAOHU_CPU_FAST` takes precedence over `VICTORY_CPU_FAST` when set and non-empty.
/// Returns `(master_on, unrecognized_raw)`.
pub(crate) fn parse_cpu_fast_master<'a>(
    xiaohu: Option<&'a str>,
    victory: Option<&'a str>,
) -> (bool, Option<&'a str>) {
    let raw = xiaohu
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .or_else(|| victory.map(str::trim).filter(|v| !v.is_empty()));
    let Some(v) = raw else {
        return (true, None);
    };
    if v == "0"
        || v.eq_ignore_ascii_case("off")
        || v.eq_ignore_ascii_case("false")
        || v.eq_ignore_ascii_case("no")
    {
        (false, None)
    } else if v == "1"
        || v.eq_ignore_ascii_case("on")
        || v.eq_ignore_ascii_case("true")
        || v.eq_ignore_ascii_case("yes")
    {
        (true, None)
    } else {
        (true, Some(v))
    }
}

/// Effective value of the master `XIAOHU_CPU_FAST` / `VICTORY_CPU_FAST` switch (default ON).
#[inline]
pub(crate) fn cpu_fast_master() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let x = std::env::var("XIAOHU_CPU_FAST").ok();
        let v = std::env::var("VICTORY_CPU_FAST").ok();
        let (on, bad) = parse_cpu_fast_master(x.as_deref(), v.as_deref());
        if let Some(raw) = bad {
            tracing::warn!(
                var = "XIAOHU_CPU_FAST",
                value = raw,
                "unrecognized switch value; leaving on"
            );
        }
        on
    })
}

/// Tri-state mode for default-on performance switches with a side-by-side
/// verification mode (`=verify`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OptMode {
    Off,
    On,
    Verify,
}

impl OptMode {
    #[inline(always)]
    pub(crate) fn is_on(self) -> bool {
        matches!(self, OptMode::On)
    }

    #[inline(always)]
    pub(crate) fn is_verify(self) -> bool {
        matches!(self, OptMode::Verify)
    }

    #[inline(always)]
    pub(crate) fn active(self) -> bool {
        self != OptMode::Off
    }

    const fn into_public(self) -> CpuFastMode {
        match self {
            OptMode::Off => CpuFastMode::Off,
            OptMode::On => CpuFastMode::On,
            OptMode::Verify => CpuFastMode::Verify,
        }
    }
}

fn parse_opt_mode_with_master<'a>(
    primary: Option<&'a std::ffi::OsStr>,
    alias: Option<&'a std::ffi::OsStr>,
    master_on: bool,
) -> (OptMode, CpuSwitchSource, Option<&'a str>) {
    let default = if master_on {
        (OptMode::On, CpuSwitchSource::Default)
    } else {
        (OptMode::Off, CpuSwitchSource::MasterOff)
    };
    let raw = primary
        .and_then(|v| v.to_str())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .or_else(|| {
            alias
                .and_then(|v| v.to_str())
                .map(str::trim)
                .filter(|v| !v.is_empty())
        });
    let Some(v) = raw else {
        return (default.0, default.1, None);
    };
    if v.eq_ignore_ascii_case("verify") {
        (OptMode::Verify, CpuSwitchSource::Switch, None)
    } else if v == "0"
        || v.eq_ignore_ascii_case("off")
        || v.eq_ignore_ascii_case("false")
        || v.eq_ignore_ascii_case("no")
    {
        (OptMode::Off, CpuSwitchSource::Switch, None)
    } else if v == "1"
        || v.eq_ignore_ascii_case("on")
        || v.eq_ignore_ascii_case("true")
        || v.eq_ignore_ascii_case("yes")
    {
        (OptMode::On, CpuSwitchSource::Switch, None)
    } else {
        (default.0, default.1, Some(v))
    }
}

#[cfg(test)]
fn parse_opt_mode(primary: Option<&std::ffi::OsStr>, alias: Option<&std::ffi::OsStr>) -> OptMode {
    parse_opt_mode_with_master(primary, alias, true).0
}

#[inline]
fn env_opt_mode_entry(
    cell: &OnceLock<(OptMode, CpuSwitchSource)>,
    var: &str,
    alias: &str,
) -> (OptMode, CpuSwitchSource) {
    *cell.get_or_init(|| {
        let master_on = cpu_fast_master();
        let x = std::env::var_os(var);
        let v = std::env::var_os(alias);
        let (mode, source, bad) = parse_opt_mode_with_master(x.as_deref(), v.as_deref(), master_on);
        if let Some(raw) = bad {
            let fallback = mode.into_public().as_str();
            tracing::warn!(
                var,
                value = raw,
                fallback,
                "unrecognized switch value; using default"
            );
        }
        (mode, source)
    })
}

#[inline]
pub(crate) fn env_bool(cell: &OnceLock<bool>, var: &str, label: &str) -> bool {
    *cell.get_or_init(|| {
        let on = flag_on(std::env::var_os(var).as_deref());
        tracing::info!(on, "perf: {label} ({var})");
        on
    })
}

/// Default-ON boolean switch supporting both `XIAOHU_*` and `VICTORY_*` names.
#[inline]
pub(crate) fn env_bool_alias(cell: &OnceLock<bool>, var: &str, alias: &str, label: &str) -> bool {
    *cell.get_or_init(|| {
        let primary = std::env::var_os(var);
        let chosen = primary
            .as_deref()
            .filter(|v| v.to_str().is_none_or(|s| !s.trim().is_empty()))
            .map(|v| v.to_os_string())
            .or_else(|| {
                std::env::var_os(alias)
                    .filter(|v| v.to_str().is_none_or(|s| !s.trim().is_empty()))
            });
        let on = chosen
            .as_deref()
            .and_then(|v| v.to_str())
            .map(str::trim)
            .is_none_or(|v| {
                v != "0"
                    && !v.eq_ignore_ascii_case("off")
                    && !v.eq_ignore_ascii_case("false")
                    && !v.eq_ignore_ascii_case("no")
            });
        tracing::info!(on, "perf: {label} ({var})");
        on
    })
}

#[inline]
pub(crate) fn env_bool_with_alias(
    cell: &OnceLock<bool>,
    var: &str,
    alias: &str,
    label: &str,
) -> bool {
    *cell.get_or_init(|| {
        let raw = std::env::var_os(var)
            .filter(|v| v.to_str().is_none_or(|s| !s.trim().is_empty()))
            .or_else(|| {
                std::env::var_os(alias).filter(|v| v.to_str().is_none_or(|s| !s.trim().is_empty()))
            });
        let on = flag_on(raw.as_deref());
        tracing::info!(on, "perf: {label} ({var})");
        on
    })
}

pub fn prewarm_xma_codebooks() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    prewarm_enabled(
        &ON,
        "XIAOHU_PREWARM_XMA_CODEBOOKS",
        "build XMA codebooks during title loading",
    )
}

#[allow(dead_code)]
#[inline]
pub(crate) fn env_bool_default_off(cell: &OnceLock<bool>, var: &str, label: &str) -> bool {
    *cell.get_or_init(|| {
        let on = flag_on_default_off(std::env::var_os(var).as_deref());
        tracing::info!(on, "perf: {label} ({var})");
        on
    })
}

#[inline]
pub(crate) fn env_bool_default_off_with_alias(
    cell: &OnceLock<bool>,
    primary: &str,
    alias: &str,
    label: &str,
) -> bool {
    *cell.get_or_init(|| {
        let on = opt_in_with_alias(primary, alias);
        tracing::info!(on, "perf: {label} ({primary})");
        on
    })
}

/// Request worker placement by role on Intel hybrid hosts.
pub fn hybrid_workers_requested() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(&ON, "XIAOHU_HYBRID_WORKERS", "Intel hybrid worker placement")
}

/// Whether startup CPU topology reporting was explicitly requested.
pub fn diag_topology() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(&ON, "XIAOHU_DIAG_TOPOLOGY", "startup CPU topology")
}

/// Only consult the legacy name when the primary name is unset. Even a
/// malformed primary value must keep an opt-in feature disabled.
pub(crate) fn opt_in_with_alias(primary: &str, alias: &str) -> bool {
    let value = std::env::var_os(primary).or_else(|| std::env::var_os(alias));
    flag_on_default_off(value.as_deref())
}

/// Whether a flag's value leaves its optimization on: unset, or anything but
/// `0` / `off`. The value is trimmed first: `set XIAOHU_OPT_COPY_BATCH=0 ` in a
/// `.cmd` keeps the space, and the switch must still turn the path off.
fn flag_on(value: Option<&std::ffi::OsStr>) -> bool {
    value
        .and_then(|v| v.to_str())
        .map(str::trim)
        .is_none_or(|v| v != "0" && !v.eq_ignore_ascii_case("off"))
}

/// Whether an opt-in (default-off) flag is enabled: `1`, `on`, `true`, or `yes`
/// after trimming ASCII whitespace.
#[allow(dead_code)]
fn flag_on_default_off(value: Option<&std::ffi::OsStr>) -> bool {
    xiaohu_core::switch::explicit_on(value)
}

#[inline]
pub(crate) fn fast_heap_tables() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "XIAOHU_FAST_HEAP_TABLES", "fast heap table cache")
}

#[inline]
pub(crate) fn opt_copy_batch() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "XIAOHU_OPT_COPY_BATCH", "copy-upload batching & coalescing")
}

#[inline]
pub(crate) fn opt_view_mirror() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "XIAOHU_OPT_VIEW_MIRROR", "descriptor view mirror fast path")
}

#[inline]
pub(crate) fn opt_list_reuse() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "XIAOHU_OPT_LIST_REUSE", "command-list reset/recycle fast path")
}
#[inline]
pub(crate) fn opt_release_held() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_OPT_RELEASE_HELD",
        "non-blocking release_held + bounded COM reaper",
    )
}

/// Whether to install the title's native fence wait detour on supported builds.
pub fn opt_fence_wait() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "XIAOHU_OPT_FENCE_WAIT", "title fence wait")
}

#[inline]
pub(crate) fn opt_skip_untouched_lists() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_OPT_SKIP_UNTOUCHED_LISTS",
        "skip submitting untouched title command lists",
    )
}

#[inline]
pub(crate) fn opt_dedup_fixed_state() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_OPT_DEDUP_FIXED_STATE",
        "deduplicate redundant fixed-function state calls",
    )
}

/// `XIAOHU_OPT_RECORD_PRIORITY` (alias `VICTORY_OPT_RECORD_PRIORITY`, opt-in,
/// unlike the flags above): 1 (`1` or `on`) raises the title's recording
/// threads to `THREAD_PRIORITY_HIGHEST` (`crate::list`'s `recording_priority`);
/// 2 (`ab`) switches that at every frame-rate line, for a measurement in one
/// run; 0 (unset or anything else) leaves them as the title made them.
///
/// Windows only, as the docs say: off Windows the setting is not read here
/// at all and every reader reports 0, so raising the threads and the `ab`
/// line are silent no-ops.
pub(crate) fn opt_record_priority() -> u8 {
    #[cfg(windows)]
    {
        *RECORD_PRIORITY.get_or_init(|| {
            let value = std::env::var_os("XIAOHU_OPT_RECORD_PRIORITY")
                .or_else(|| std::env::var_os("VICTORY_OPT_RECORD_PRIORITY"));
            let mode = record_priority_mode(value.as_deref());
            tracing::info!(mode, "perf: title recording threads at HIGHEST priority (XIAOHU_OPT_RECORD_PRIORITY)");
            mode
        })
    }
    #[cfg(not(windows))]
    {
        0
    }
}

/// [`opt_record_priority`]'s mode, read once.
#[cfg(windows)]
static RECORD_PRIORITY: OnceLock<u8> = OnceLock::new();

/// [`opt_record_priority`]'s mode if it has been read (at the first reset of
/// a title list), else 0, without reading it: a report line asks this and
/// says nothing of the setting before the title has recorded anything.
/// Off Windows this is 0 without reading, like [`opt_record_priority`].
pub(crate) fn record_priority_if_read() -> u8 {
    #[cfg(windows)]
    {
        RECORD_PRIORITY.get().copied().unwrap_or(0)
    }
    #[cfg(not(windows))]
    {
        0
    }
}

/// The mode a value of `XIAOHU_OPT_RECORD_PRIORITY` asks for, through the
/// shared switch parser (`xiaohu_core::switch::word_in`): the listed words
/// (`0`, `off`, `1`, `on`, `ab`, case-insensitive, padding ignored) map to
/// 0/0/1/1/2; unset or empty is 0, and any other spelling warns and is 0.
/// See [`opt_record_priority`]. Compiled where it is used: Windows builds
/// read it; tests anywhere exercise the parser (off Windows no reader calls
/// it, so a non-Windows build without tests would leave it dead).
#[cfg(any(windows, test))]
fn record_priority_mode(value: Option<&std::ffi::OsStr>) -> u8 {
    match xiaohu_core::switch::word_in(
        "XIAOHU_OPT_RECORD_PRIORITY",
        value,
        &["0", "off", "1", "on", "ab"],
    ) {
        Some("1" | "on") => 1,
        Some("ab") => 2,
        _ => 0,
    }
}

#[inline]
pub(crate) fn submit_upcast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(&ON, "XIAOHU_SUBMIT_UPCAST", "use the inherited command list interface at submission")
}

#[inline]
pub(crate) fn submit_reuse_ranges() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(&ON, "XIAOHU_SUBMIT_REUSE_RANGES", "skip publishing covered in-flight write ranges")
}

#[inline]
pub(crate) fn opt_target_heap_ranges() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(&ON, "XIAOHU_TARGET_HEAP_RANGES", "reuse target heap starts and bind contiguous RTVs")
}

#[inline]
pub(crate) fn opt_fast_present() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_OPT_FAST_PRESENT",
        "fast-path execute_own and skip redundant backbuffer barrier",
    )
}

#[inline]
pub(crate) fn heap_pass_slot_bitmap() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(&ON, "XIAOHU_HEAP_PASS_SLOT_BITMAP", "track heap-pass candidates in slot bitmaps")
}

#[inline]
pub(crate) fn heap_pass_incremental_snapshot() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(
        &ON,
        "XIAOHU_HEAP_PASS_INCREMENTAL_SNAPSHOT",
        "bound writer lock holds during full heap bitmap snapshots",
    )
}

#[inline]
pub(crate) fn heap_pass_bound_watch() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(&ON, "XIAOHU_HEAP_PASS_BOUND_WATCH", "visit each indexed buffer watch at most once per query")
}

#[inline]
pub(crate) fn heap_pass_sources() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(&ON, "XIAOHU_HEAP_PASS_SOURCES", "report sources of slow heap passes")
}

#[inline]
pub fn heap_pass_preresolve() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(
        &ON,
        "XIAOHU_HEAP_PASS_PRERESOLVE",
        "pre-resolve heap buffer views ahead on a background worker and batch freed-slot cleanup",
    )
}

#[inline]
pub(crate) fn opt_heap_pass_no_renote() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_HEAP_PASS_NO_RENOTE",
        "skip re-noting buffer slots during heap pass / deferred draw mirror",
    )
}

#[inline]
pub(crate) fn opt_heap_pass_opt() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_HEAP_PASS_OPT",
        "single-resolve heap pass, compact Picks, and batched span refresh",
    )
}

#[inline]
pub(crate) fn opt_heap_pass_parallel() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_HEAP_PASS_PARALLEL",
        "parallelize large heap_buffers passes over scoped worker threads",
    )
}

#[inline]
pub(crate) fn opt_uploaded_copy_pooled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_UPLOADED_COPY_POOLED",
        "place Shadow::uploaded_copy buffers in pooled card heaps",
    )
}

#[inline]
pub(crate) fn opt_pooled_copy_zero() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_POOLED_COPY_ZERO",
        "zero reused pooled uploaded-copy tails and OOM copies on the card",
    )
}

#[inline]
pub(crate) fn opt_shadow_index_keep() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_SHADOW_INDEX_KEEP",
        "keep BufferIndex valid across in-place BUFFERS write-lock updates",
    )
}

#[inline]
pub(crate) fn opt_heap_pass_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(
        &ON,
        "XIAOHU_HEAP_PASS_FAST",
        "order dense heap pass nominations with a bitmap",
    )
}

#[inline]
pub(crate) fn opt_heap_pass_watch_index() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_HEAP_PASS_WATCH_INDEX",
        "use a lazy sorted interval index over Picks::by_watch in heap_buffers",
    )
}

#[inline]
pub(crate) fn opt_heap_pass_claim_early() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_with_alias(
        &ON,
        "XIAOHU_HEAP_PASS_CLAIM_EARLY",
        "VICTORY_HEAP_PASS_CLAIM_EARLY",
        "claim heap pass frame before WHOLE_PASS so sibling recorders do not stall",
    )
}

#[inline]
pub(crate) fn opt_card_dirty_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_with_alias(
        &ON,
        "XIAOHU_CARD_DIRTY_FAST",
        "VICTORY_CARD_DIRTY_FAST",
        "lock-free card_dirty fast path skipping CARDED/dirty/sent locks when clean",
    )
}

#[inline]
pub(crate) fn opt_shadow_aug_tree() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_SHADOW_AUG_TREE",
        "maintain incremental 2-level augmented interval index in shadow::Buffers without full rebuilds",
    )
}

#[inline]
pub(crate) fn opt_regions_span_index() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_REGIONS_SPAN_INDEX",
        "use sorted disjoint span partition for O(log k) regions::counters lookup",
    )
}

#[inline]
pub(crate) fn opt_pipeline_static_meta() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_PIPELINE_STATIC_META",
        "precompute static compute/mesh dispatch metadata on HostPipeline",
    )
}

#[inline]
pub(crate) fn split_root_reuse() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(&ON, "XIAOHU_SPLIT_ROOT_REUSE", "keep known root constants after a split dispatch restores its base")
}

#[inline]
pub(crate) fn shadow_hash_bind_once() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(&ON, "XIAOHU_SHADOW_HASH_BIND_ONCE", "reuse shadow hash bindings within one list")
}

#[inline]
pub(crate) fn mvfg_bind_reuse() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(&ON, "XIAOHU_MVFG_BIND_REUSE", "reuse MVFG pipeline and table bindings between dispatches")
}

#[inline]
pub(crate) fn opt_indirect_no_arc() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_INDIRECT_NO_ARC",
        "avoid per-call Arc clones and redundant counter refreshes in ExecuteIndirect",
    )
}

#[inline]
pub(crate) fn opt_fast_dispatch_mesh() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_FAST_DISPATCH_MESH",
        "use cached list7 DispatchMesh, sharded draw counter, and zero-slot input fast path",
    )
}

#[inline]
pub(crate) fn opt_hold_copy_wide() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_HOLD_COPY_WIDE",
        "use 64-slot XOR-hashed held_lately cache in HostList::hold_copy",
    )
}

#[inline]
fn opt_heap_pass_inc_watch_entry() -> (OptMode, CpuSwitchSource) {
    static MODE: OnceLock<(OptMode, CpuSwitchSource)> = OnceLock::new();
    env_opt_mode_entry(
        &MODE,
        "XIAOHU_HEAP_PASS_INC_WATCH",
        "VICTORY_HEAP_PASS_INC_WATCH",
    )
}

#[inline]
pub(crate) fn opt_heap_pass_inc_watch() -> OptMode {
    opt_heap_pass_inc_watch_entry().0
}

#[inline]
fn opt_heap_pass_min_par_entry() -> (OptMode, CpuSwitchSource) {
    static MODE: OnceLock<(OptMode, CpuSwitchSource)> = OnceLock::new();
    env_opt_mode_entry(
        &MODE,
        "XIAOHU_HEAP_PASS_MIN_PAR",
        "VICTORY_HEAP_PASS_MIN_PAR",
    )
}

#[inline]
pub(crate) fn opt_heap_pass_min_par() -> OptMode {
    opt_heap_pass_min_par_entry().0
}

#[inline]
fn opt_skip_fresh_state_clear_entry() -> (OptMode, CpuSwitchSource) {
    static MODE: OnceLock<(OptMode, CpuSwitchSource)> = OnceLock::new();
    env_opt_mode_entry(
        &MODE,
        "XIAOHU_SKIP_FRESH_STATE_CLEAR",
        "VICTORY_SKIP_FRESH_STATE_CLEAR",
    )
}

#[inline]
pub(crate) fn opt_skip_fresh_state_clear() -> OptMode {
    opt_skip_fresh_state_clear_entry().0
}

#[inline]
fn opt_retire_com_batch_entry() -> (OptMode, CpuSwitchSource) {
    static MODE: OnceLock<(OptMode, CpuSwitchSource)> = OnceLock::new();
    env_opt_mode_entry(
        &MODE,
        "XIAOHU_RETIRE_COM_BATCH",
        "VICTORY_RETIRE_COM_BATCH",
    )
}

#[inline]
pub(crate) fn opt_retire_com_batch() -> OptMode {
    opt_retire_com_batch_entry().0
}

#[inline]
fn bind_table_plan_entry() -> (OptMode, CpuSwitchSource) {
    static MODE: OnceLock<(OptMode, CpuSwitchSource)> = OnceLock::new();
    env_opt_mode_entry(
        &MODE,
        "XIAOHU_BIND_TABLE_PLAN",
        "VICTORY_BIND_TABLE_PLAN",
    )
}

/// Precomputed stage/user-data plan, single-lookup `Built` access, reusable
/// byte-view/twin scratch, and 1-entry `list_views` cache in `draw::State::bind`.
#[inline]
pub(crate) fn bind_table_plan() -> OptMode {
    bind_table_plan_entry().0
}

#[inline]
fn bind_rebuild_fast_entry() -> (OptMode, CpuSwitchSource) {
    static MODE: OnceLock<(OptMode, CpuSwitchSource)> = OnceLock::new();
    env_opt_mode_entry(
        &MODE,
        "XIAOHU_BIND_REBUILD_FAST",
        "VICTORY_BIND_REBUILD_FAST",
    )
}

/// Single seqlock record read per non-carried entry, combined kept-view probe,
/// single-pass owed-bitset rebuild, fast transient layout verification, and
/// zero-clone fed-heap constant resolution in `draw::State::stand`.
#[inline]
pub(crate) fn bind_rebuild_fast() -> OptMode {
    bind_rebuild_fast_entry().0
}

#[inline]
fn bind_setup_fast_entry() -> (OptMode, CpuSwitchSource) {
    static MODE: OnceLock<(OptMode, CpuSwitchSource)> = OnceLock::new();
    env_opt_mode_entry(
        &MODE,
        "XIAOHU_BIND_SETUP_FAST",
        "VICTORY_BIND_SETUP_FAST",
    )
}

/// Per-list kept pipeline/root cache, `CAST_USE` dirty gate, cached `Shadow`
/// GPU base address, and zero-clone `Memo::find_ref` in `draw::State::bind`.
#[inline]
pub(crate) fn bind_setup_fast() -> OptMode {
    bind_setup_fast_entry().0
}

#[inline]
fn bind_stage_skip_entry() -> (OptMode, CpuSwitchSource) {
    static MODE: OnceLock<(OptMode, CpuSwitchSource)> = OnceLock::new();
    env_opt_mode_entry(
        &MODE,
        "XIAOHU_BIND_STAGE_SKIP",
        "VICTORY_BIND_STAGE_SKIP",
    )
}

/// Skip a whole stage inside `draw::State::bind` when its pipeline stage,
/// host list, root inputs, epochs, and persistent table versions are provably
/// unchanged and no per-draw work is owed.
#[inline]
pub(crate) fn bind_stage_skip() -> OptMode {
    bind_stage_skip_entry().0
}

/// O(1) per-list pipeline name recording in `HostList::used_pipeline` /
/// `State::bind_pso` (deduplicates by string only on cold error/slow-submit
/// log reads) and single-lock `keep_two` for pipeline + root signature.
/// Pure waste removal with identical GPU commands and crash logs; default ON.
#[inline]
pub(crate) fn bind_pipeline_log_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_BIND_PIPELINE_LOG_FAST",
        "O(1) per-list pipeline name recording",
    )
}

/// Check `State::seen` before `descriptor::read_decoded_record` and
/// `stage::probe` inside `State::read_entry` for standing `Own::None` staged
/// entries (`XIAOHU_BIND_READ_SEEN_FAST`, default OFF).
#[inline]
pub(crate) fn bind_read_seen_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(
        &ON,
        "XIAOHU_BIND_READ_SEEN_FAST",
        "Seen-first fast path in State::read_entry",
    )
}

/// A list's fills of table constant views at its close checked once over
/// the span their sources lie in (`crate::fillclose`), each then copied in
/// place, instead of the region, commit, span and view checks per fill
/// (`XIAOHU_FILL_CLOSE_BATCH`, default OFF).
#[inline]
#[cfg_attr(feature = "diagnostics", allow(dead_code))]
pub(crate) fn fill_close_batch() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(
        &ON,
        "XIAOHU_FILL_CLOSE_BATCH",
        "batched source checks of the table constant fills at a list's close",
    )
}

/// A loaded level's image from upload memory not yet sent (`mips::level_image`)
/// copied after the handles' lock is let go, with the upload buffer held, instead
/// of under it (`XIAOHU_MIP_READ_UNLOCKED`, default OFF).
#[inline]
pub(crate) fn mip_read_unlocked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(
        &ON,
        "XIAOHU_MIP_READ_UNLOCKED",
        "loaded level images copied from upload memory outside the mip lock",
    )
}

/// Per-list dynamic-slot SRV cache for card-buffer constant views
/// (`HostHeap::raw_at` on `Constants::AtCard`, skipping scratch fills;
/// `XIAOHU_BIND_RAW_CONST_CACHE`, default OFF).
#[inline]
pub(crate) fn bind_raw_const_cache() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(
        &ON,
        "XIAOHU_BIND_RAW_CONST_CACHE",
        "per-list card-buffer constant SRV slot cache",
    )
}

#[inline]
pub(crate) fn byte_view_word_hash() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(&ON, "XIAOHU_BYTE_VIEW_WORD_HASH", "hash byte-view keys by descriptor word")
}

/// Per-list dynamic-slot SRV cache for confirmed `carried_bytes` fed-heap
/// entries in `State::view_entry` (`XIAOHU_BIND_BYTE_VIEW_CACHE`, default OFF).
#[inline]
pub(crate) fn bind_byte_view_cache() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(
        &ON,
        "XIAOHU_BIND_BYTE_VIEW_CACHE",
        "per-list fed-heap byte-view slot cache",
    )
}

/// O(1) `u64` bitmask pre-check in `inspect_built_for_stage` to skip scanning
/// `built.bytes` when no byte-view slot overlaps `TablePlan`'s slot-view mask.
/// Pure waste removal with identical output; default ON.
#[inline]
pub(crate) fn bind_bytes_mask_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_BIND_BYTES_MASK_FAST",
        "O(1) bitmask pre-check for built.bytes slot views",
    )
}

/// Partition `Picks::published_spans` by immutable `Shadow` flags and hold
/// `only_held()` heap-pass shadows on `HostList` via one `Arc` batch instead
/// of ~4,100 per-shadow `Arc::clone` + `copies_held` HashMap inserts + `Arc::drop`s
/// on recycle, and bound `HostList::named` capacity via `Reuse`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn heap_spans_batch_hold() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_HEAP_SPANS_BATCH_HOLD",
        "batched Arc hold for only_held heap-pass shadow spans",
    )
}

/// Pre-allocate `list::detach` vectors to `lists.len()`, replace per-list heap
/// `Vec<usize>` `places` with contiguous `Range<usize>`, and skip duplicate
/// tracking on single-list submissions (paired with boxed `HostList`/`State`).
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn list_detach_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_LIST_DETACH_FAST",
        "pre-allocated zero-places-alloc list::detach fast path",
    )
}

/// Batch dynamic descriptor-slot releases per heap in `draw::State::clear`,
/// use compile-time capacity thresholds in `Built::reuse`, skip untouched
/// `SlotTable`s, track populated `persistent_fast` indices sparsely, and avoid
/// calling `Built::reuse` before dropping overflow pool entries.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn state_clear_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_STATE_CLEAR_FAST",
        "batched dynamic release and sparse Built reuse in State::clear",
    )
}

/// Inline 64-slot `owing0`/`owing_high` bitmask in `Built`, cache-line-0
/// `TablePlan` fields + `named_bits0` fast path in `reads_any_owed`/`Reads::has`,
/// and precomputed `Plan::stores`/`stores_by_address`/`has_half_views` so
/// `State::bind` skips `stage.translated()`/`stage.meta()` `OnceLock` lookups.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn bind_owing_inline() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_BIND_OWING_INLINE",
        "inline 64-slot owed bitmask and precomputed stage plan flags",
    )
}

/// Single-lock `HostList::keep_pipeline` (combining `pipelines` push with
/// `keep`/`keep_two` inside `Deferred`) and 4-slot inline `kept_roots` cache
/// in `draw::State::bind_pso`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn bind_pso_batch_keep() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_BIND_PSO_BATCH_KEEP",
        "single-lock keep_pipeline and inline kept_roots cache in bind_pso",
    )
}

/// Hoist hot-path `bindstat` and `CONSTANTS_IN_PLACE` TLS counters onto
/// `draw::State`, skip redundant `STORES` TLS writes when `stores == true`,
/// use lock-free `AtomicU32` range checks in `stage::numbered`, reject
/// non-graphics-heap addresses before `stage::with_mine`, and move single-use
/// `HostTexture` `Arc`s in `barriers::title_groups`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn bind_tls_hoist() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_BIND_TLS_HOIST",
        "hoist bindstat/stage/STORES TLS accesses and move barrier texture Arcs",
    )
}

/// Access `List::state` via `Mutex::get_mut` (zero atomic lock/unlock) on the
/// single-threaded D3D12 command-list recording/reset/detach paths, and fold
/// `tablefill::noted` into a single TLS lookup.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn list_state_unlocked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_LIST_STATE_UNLOCKED",
        "lock-free List::state access via Mutex::get_mut and single-TLS tablefill::noted",
    )
}

/// Precompute `Pipeline::skipped`, merge `is_skipped`/`is_builder`/`host_pipeline`
/// into a single deref, and cache the resolved `&HostPipeline` (and quad variant)
/// on `draw::State` across consecutive draws/dispatches/indirects with the same
/// pipeline when LRU eviction is off.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn pipeline_resolve_cache() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_PIPELINE_RESOLVE_CACHE",
        "single-deref pipeline resolve and per-list HostPipeline cache",
    )
}

/// Pack all 8 per-slot `Seen` bitsets into one `Vec<u8>` (1 byte/slot) with
/// sparse dirty lists, test the local flag bit before loading `HostList`
/// refresh/texture epoch atomics, and eliminate redundant `Seen::ready` calls
/// in `State::list_entry_decoded`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn seen_packed() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_SEEN_PACKED",
        "packed 1-byte/slot Seen flags with lazy epoch checks",
    )
}

/// Skip `HostHeap::keep_shown` mutex lock + COM `AddRef`/`Release` (and
/// `release_dynamic_batch` `kept` mutex drains) for dynamic slots whose buffer
/// is already held by `HostList` (`raw_at_list_held` for `Constants::AtScratch`,
/// `Constants::AtCard`, `State::place`, and `null_raw_at` on list-held slots).
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn raw_at_list_held() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_RAW_AT_LIST_HELD",
        "skip redundant HostHeap::kept lock and COM ref churn for list-held dynamic raw_at slots",
    )
}

/// Compact `stage::Entry` (`key`/`view`/`used` contiguous) and `stage::Kept`
/// (hot fields in cache line 0 ahead of `View`), skip duplicate `answers()`
/// checks in `resolve_probed`, and take a cache-line-0 fast path in `readable()`
/// for staged buffer views without touching cold `Kept::view`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn stage_kept_layout() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_STAGE_KEPT_LAYOUT",
        "cache-line-0 stage Entry/Kept layout and staged buffer readable fast path",
    )
}

/// Coalesce contiguous `UserDataOp::Constant` entries in `Plan::user_data_ops`
/// into `UserDataOp::ConstantRun` slice copies in `State::fill_user_data_fast`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn user_data_runs() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_USER_DATA_RUNS",
        "coalesced contiguous root-constant runs in fill_user_data_fast",
    )
}

/// Normalize placed buffer resource/SRV descriptions in place without 56/40/100-byte
/// stack copies or `memmove` in `descriptor::create_placed_srv`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn placed_srv_fast_norm() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_PLACED_SRV_FAST_NORM",
        "in-place placed SRV normalization without redundant stack copies",
    )
}

/// Fast-path `State::list_entry_decoded`: direct `DecodedRecord::Constant`/`None` exit
/// (no 128 B `Option<View>`), cache-line-0 `Taken::is_texture()`, and reuse of
/// probed `(n, was_named)` state on `resolve_probed` fallback.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn list_entry_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_LIST_ENTRY_FAST",
        "fast-path State::list_entry_decoded without duplicate checks or cold View loads",
    )
}

/// Pre-size and reuse hot per-frame `Vec`s that showed up in `RawVecInner::finish_grow`
/// (`State::stand`, `list::detach`, `HostHeap::release`, `host::bury`, `shadow::owned_upload_held`).
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn vec_presize_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_VEC_PRESIZE_FAST",
        "pre-size and reuse hot per-frame Vecs to avoid RawVecInner::finish_grow",
    )
}

/// Skip empty-vector work and combine scalar resets in `Built::reuse`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn built_reuse_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_BUILT_REUSE_FAST",
        "skip redundant checks and branchless clear in Built::reuse",
    )
}

/// Fast-path BTreeMap range lookups in `regions::OwnedIndex` (inline small-taken cache
/// and direct single-lookup `meeting`), `shadow::object_written`, and `xmem`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn btree_range_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_BTREE_RANGE_FAST",
        "fast-path BTreeMap range queries in regions::OwnedIndex and shadow::object_written",
    )
}

/// Lock-free inline sorted arrays of up to 32 taken buffers and 8 alias pools
/// inside `regions::OwnedFast` seqlock so `touches_taken`/`in_taken`/`owned`/
/// `touches_owned`/`pool_range_of` avoid `RwLock::read` and `BTreeMap` walks.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn regions_taken_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_REGIONS_TAKEN_FAST",
        "lock-free inline sorted taken/pool ranges in regions::OwnedFast",
    )
}

/// Cache `Seen` packed-mode flag locally and reject unset slots in one branch
/// inside `draw::Seen::ready` / `ready_from_flags`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn seen_ready_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_SEEN_READY_FAST",
        "VICTORY_SEEN_READY_FAST",
        "inline Seen::ready with cached packed-mode flag and single-mask reject",
    )
}

/// Fast staged-texture path and `CAST_USE_DIRTY` read gate in `draw::readable`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn readable_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_READABLE_FAST",
        "VICTORY_READABLE_FAST",
        "staged-texture fast path and CAST_USE_DIRTY gate in draw::readable",
    )
}

/// Skip scratch-buffer clears on the common shared-table path, iterate matching
/// byte-view slots via bitmask, and use O(1) `built.at` twin-kind lookup in
/// `draw::inspect_built_for_stage`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn inspect_built_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_INSPECT_BUILT_FAST",
        "VICTORY_INSPECT_BUILT_FAST",
        "zero-clear fast path and bitmask byte-view scan in inspect_built_for_stage",
    )
}

/// Hoist bind-point roots slice, inline common `ConstantRun`/`TableOffset`
/// paths, and cache `user_data_runs` flag in `draw::State::fill_user_data_fast`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn user_data_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_USER_DATA_FAST",
        "VICTORY_USER_DATA_FAST",
        "hoisted roots slice and fast ConstantRun copy in fill_user_data_fast",
    )
}

/// Inline 32-param `kinds`/`values` arrays and cached `card_times` flag inside
/// `draw::Sent::set` (eliminating `Vec<Had>` pointer chase and `OnceLock`s).
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn sent_inline() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_SENT_INLINE",
        "VICTORY_SENT_INLINE",
        "inline root-argument cache and cached card_times flag in Sent::set",
    )
}

/// Inline `[u32; 32]` root-constant bank and single-pass `constant_span_fast`
/// in `draw::Sent::constants`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn sent_consts_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_SENT_CONSTS_FAST",
        "VICTORY_SENT_CONSTS_FAST",
        "inline constant bank and single-pass diff span in Sent::constants",
    )
}

/// Short-circuit `rt_shadow_skip`, `hw_rt`, `raymiss_keep`, and unused
/// `fast_indirect` flag loads using precomputed `StaticDispatchMeta` in
/// `draw::State::dispatch`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn dispatch_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_DISPATCH_FAST",
        "VICTORY_DISPATCH_FAST",
        "static-meta short-circuiting of flag checks in State::dispatch",
    )
}

/// Track occupied `Memo` slots with a 64-bit bitmask for O(filled) clears and
/// bitmask-gated slot probes, plus borrowed `find_ref` for card constants.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn memo_mask_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_MEMO_MASK_FAST",
        "VICTORY_MEMO_MASK_FAST",
        "64-bit occupancy mask for Memo::find/clear and borrowed card-const lookup",
    )
}

/// Direct-indexed `PickSlots` with L1 presence bitset, lazy `inc_watch` lookup,
/// and same-`Arc` in-place span update in `draw::Picks::update`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn picks_dense_slots() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_PICKS_DENSE_SLOTS",
        "VICTORY_PICKS_DENSE_SLOTS",
        "direct-indexed PickSlots and lazy watch-mode lookup in Picks::update",
    )
}

/// Single-writer multi-reader per-thread `AtomicU64` counters for
/// `draw::add_drawn` and `draw::add_dispatched` (zero `lock xadd`, zero
/// `OnceLock`, exact real-time totals).
/// Pure waste removal with identical GPU output and exact counts; default ON.
#[inline]
pub(crate) fn counters_swmr() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_COUNTERS_SWMR",
        "VICTORY_COUNTERS_SWMR",
        "lock-free single-writer per-thread counters in add_drawn/add_dispatched",
    )
}

/// Deduplicate per-list `HostList::keep` calls on descriptor heaps in
/// `draw::State::ensure_heaps`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn ensure_heaps_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_ENSURE_HEAPS_FAST",
        "VICTORY_ENSURE_HEAPS_FAST",
        "per-list heap keepalive deduplication in State::ensure_heaps",
    )
}

/// 2-way set-associative compact 128 B/entry placed-SRV TLS cache with
/// `UnsafeCell` access, O(1) shader-heap bounding-box reject, and inlined
/// carried-bytes encoding in `descriptor::create_placed_srv` and `create_cbv`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn desc_placed_cache_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(
        &ON,
        "XIAOHU_DESC_PLACED_CACHE_FAST",
        "VICTORY_DESC_PLACED_CACHE_FAST",
    )
}

/// Block-hashed 256-stripe descriptor record seqlock (`(handle >> 10) & 255`)
/// and aligned 16-byte stores in `descriptor::write_words` so sequential
/// writes on each thread stay in one L1-hot stripe without cross-core RFO
/// ping-pong. Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn desc_stripe_page() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(
        &ON,
        "XIAOHU_DESC_STRIPE_PAGE",
        "VICTORY_DESC_STRIPE_PAGE",
    )
}

/// Single-parse placed buffer SRV/UAV creation in `make_with_buffer`, fed-heap
/// `view_extent` short-circuit, arithmetic-first 4 GiB SRV limit check, and
/// `PrefoundBuffer` reuse + pre-reserved `FrameSet` in `stage::Mine::frame`
/// and `stage::make_kept`. Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn desc_make_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(
        &ON,
        "XIAOHU_DESC_MAKE_FAST",
        "VICTORY_DESC_MAKE_FAST",
    )
}

/// Lock-free unchanged-slot fast path in `HostHeap::make_from_inner` (with
/// `Release` publication after descriptor/shift/keep), single-pass
/// `note_buffer` stride+buffer classification, lock-free `is_buffer` guard in
/// `HostHeap::buffer_slot_freed`, and unlocked COM drop on `keep` same-ptr hit.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn desc_mirror_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(
        &ON,
        "XIAOHU_DESC_MIRROR_FAST",
        "VICTORY_DESC_MIRROR_FAST",
    )
}

/// Split `HostHeap::heap_view` into an `#[inline]` fast path (on a dedicated
/// read-mostly cache line) plus a `#[cold]` initialization path.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn desc_heap_view_inline() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(
        &ON,
        "XIAOHU_DESC_HEAP_VIEW_INLINE",
        "VICTORY_DESC_HEAP_VIEW_INLINE",
    )
}

/// Lock-free atomic bitmap of populated dynamic `HostHeap::kept` slots so
/// `HostHeap::release` and `release_dynamic_batch` skip `kept` mutex locks on
/// empty slots and pre-size retirement vectors. Pure waste removal with
/// identical GPU output; default ON.
#[inline]
pub(crate) fn desc_release_bitmap() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(
        &ON,
        "XIAOHU_DESC_RELEASE_BITMAP",
        "VICTORY_DESC_RELEASE_BITMAP",
    )
}

/// Inline `stage::Live::begin` fast path, monotonic `VecDeque` for
/// `Order::live`, and cache-line-aligned small-flat `SHARED` shards in
/// `stage::take_placed`. Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn stage_live_and_shard_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(
        &ON,
        "XIAOHU_STAGE_LIVE_AND_SHARD_FAST",
        "VICTORY_STAGE_LIVE_AND_SHARD_FAST",
    )
}

/// Zero-allocation scratch buffers, lock-free `IDLE_LEN` check, bitmask `ran`
/// lookup, and unlocked overflow drop in `list::recycle`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn list_recycle_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(&ON, "XIAOHU_LIST_RECYCLE_FAST", "VICTORY_LIST_RECYCLE_FAST")
}

/// Batch `IDLE` and `SPARE_STATES` pops once per multi-list `list::detach`,
/// use stack duplicate tracking (`<= 32` lists), and split direct/compute
/// idle pools for O(1) pops without `Box<HostList>` pointer chases.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn list_detach_batch() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(&ON, "XIAOHU_LIST_DETACH_BATCH", "VICTORY_LIST_DETACH_BATCH")
}

/// Inline/fast-path `list::count_draw`, `list::maybe_cut`, `list::reset`, and
/// `list::execute_indirect` wrapper checks when card timing and list cutting
/// are off. Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn list_hot_inline() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(&ON, "XIAOHU_LIST_HOT_INLINE", "VICTORY_LIST_HOT_INLINE")
}

/// Cache-dense 8-byte-address `AugIndex` (64-slot blocks) with direct shadow
/// lookup bypassing the second `BTreeMap::get` in `shadow::lookup` and
/// `shadow::find_span`. Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn shadow_aug_direct() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(&ON, "XIAOHU_SHADOW_AUG_DIRECT", "VICTORY_SHADOW_AUG_DIRECT")
}

/// Inline 8-slot thread-local `KEPT_ANSWERS` cache covering all stable buffers
/// (fed, owned, mirrored, and in-class buffer objects) for both `shadow::found`
/// and `shadow::find_span`. Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn shadow_kept_all() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(&ON, "XIAOHU_SHADOW_KEPT_ALL", "VICTORY_SHADOW_KEPT_ALL")
}

/// Watch `XIAOHU_CAPTURE` for on-demand `now` files via a sleeping OS directory
/// notification watcher instead of calling `std::fs::remove_file` (`DeleteFileW` /
/// `NtOpenFile`) on every `Host::present`. Pure waste removal; default ON.
#[inline]
pub(crate) fn capture_now_watch() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_CAPTURE_NOW_WATCH",
        "VICTORY_CAPTURE_NOW_WATCH",
        "event-driven capture `now` file watcher without per-present unlink syscall",
    )
}

/// Lock-free atomic slot-presence pre-filter and `FastMap` slot tables in
/// `texevents::not_shown` / `Registry::forget_slot` so non-registry descriptor
/// slot writes skip the global `REGISTRY` mutex and BTreeMap removals.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn texevents_not_shown_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_TEXEVENTS_NOT_SHOWN_FAST",
        "VICTORY_TEXEVENTS_NOT_SHOWN_FAST",
        "lock-free slot-presence filter and FastMap tables in texevents::not_shown",
    )
}

/// Block-bucketed `stage::Ranged` index with in-place same-range updates,
/// non-empty class bitmask, and lazy wide-query sorted index (eliminates
/// `BTreeSet` node allocs/rebalancing on `Ranged::insert`/`remove`).
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn stage_ranged_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_STAGE_RANGED_FAST",
        "VICTORY_STAGE_RANGED_FAST",
        "block-bucketed stage::Ranged index without BTreeSet insert/remove churn",
    )
}

/// Iterate `HostList::deferred.wrote` in place inside `copyback::buffers::written`
/// without allocating a `Vec` or cloning non-readback `Arc<HostTexture>`s.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn copyback_wrote_no_alloc() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_COPYBACK_WROTE_NO_ALLOC",
        "VICTORY_COPYBACK_WROTE_NO_ALLOC",
        "zero-alloc HostList::for_each_wrote in copyback::buffers::written",
    )
}

/// Reuse `WatchIndex`'s `entries` and `blocks` `Vec` buffers in place across
/// `Picks` rebuilds instead of dropping and re-allocating them, and skip empty
/// change/watch rebuilds. Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn watch_index_reuse() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_WATCH_INDEX_REUSE",
        "VICTORY_WATCH_INDEX_REUSE",
        "reuse WatchIndex Vec buffers across rebuilds",
    )
}

/// Cache process-invariant environment variable overrides in `amdgen`, `dlssfg`,
/// and `mfg` (`OnceLock`) instead of calling `std::env::var` (`to_u16s` +
/// `RtlQueryEnvironmentVariable`) on every command-list submit and present.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn env_cache_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_ENV_CACHE_FAST",
        "VICTORY_ENV_CACHE_FAST",
        "cache hot-path env overrides in amdgen/dlssfg/mfg",
    )
}

/// Weight `Ended::Set` by `1 + framed.len()` in `descriptor::stage::let_go`
/// so large per-frame view sets offload `null_for_retired` + `Arc<Framed>`
/// drops to `xiaohu-drop` instead of running inline on `xiaohu-land`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn stage_reap_weighted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_STAGE_REAP_WEIGHTED",
        "VICTORY_STAGE_REAP_WEIGHTED",
        "weight Ended::Set by framed view count in stage::let_go",
    )
}

/// Partition `RETIRED` and `RETIRED_RELEASE` in place inside `host::bury`
/// instead of `std::mem::take().into_iter().partition(...)` (avoids freeing
/// and allocating two `Vec`s per submission landing).
/// Pure waste removal with identical GPU output; default ON.
#[inline]
#[allow(dead_code)]
pub(crate) fn bury_inplace() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_BURY_INPLACE",
        "VICTORY_BURY_INPLACE",
        "in-place ready partition in host::bury",
    )
}

/// Pack `heapfeed` config flags into one `OnceLock`, bypass `OutsidePieces` when
/// `cards_own` does not intersect `[from, to)`, avoid zero-initializing 1.28 KiB
/// `unlocked_jobs` in `written_batch`, and use single-lookup `Staging::cut_raw`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn heapfeed_trim_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_HEAPFEED_TRIM_FAST",
        "VICTORY_HEAPFEED_TRIM_FAST",
        "packed heapfeed config, non-overlapping outside bypass, and single-lookup staging cut",
    )
}

/// Pack `Pending` hot fields (`asked`, `made_ptr`, `resolved`, `last_used_frame`)
/// onto cache line 0 and check `lru_enabled()` once in `pipeline::make::ready`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn pipeline_ready_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_PIPELINE_READY_FAST",
        "VICTORY_PIPELINE_READY_FAST",
        "cache-line-0 Pending::made_ptr and single lru check in pipeline::make::ready",
    )
}

/// Clamp partial texture barrier ranges to the texture before adding their counts
/// (`XIAOHU_TEXTURE_RANGE_BOUNDS`, default on; `0` turns it off).
#[inline]
pub(crate) fn texture_range_bounds() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "XIAOHU_TEXTURE_RANGE_BOUNDS", "bound partial texture layout ranges before adding counts")
}

/// Lock-free atomic uniform-layout fast path in `HostTexture::stated` / `layouts`,
/// plus `each.resize` capacity reuse.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn texture_stated_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_TEXTURE_STATED_FAST",
        "VICTORY_TEXTURE_STATED_FAST",
        "lock-free uniform layout fast path in HostTexture::stated and layouts",
    )
}

/// Reuse identical consecutive transient tables in the same command list.
#[inline]
pub(crate) fn identical_table_fill() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(&ON, "XIAOHU_IDENTICAL_TABLE_FILL", "reuse identical consecutive transient tables")
}

/// Single unaligned `u64` header read and AVX2 8-wide SIMD comparison (with
/// bounds-check-free scalar tail) in `tablefill::matches_transient_layout`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn tablefill_simd() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_TABLEFILL_SIMD",
        "VICTORY_TABLEFILL_SIMD",
        "AVX2 SIMD transient layout matching in tablefill::matches_transient_layout",
    )
}

/// Lock-free `AtomicU32` state on `allocators::Pooled` (eliminating `Mutex<State>`
/// on `claim`, `Lease::closed`, `Lease::drop`, and `Taken::let_go`), zero-`Arc::clone`
/// drop handoff, reusable reset-worker `Vec` buffers, and batched `Taken::let_go` frees.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn allocators_lockfree() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_ALLOCATORS_LOCKFREE",
        "VICTORY_ALLOCATORS_LOCKFREE",
        "lock-free allocator lease state and reusable reset-worker buffers",
    )
}

/// Reads in place of up to 1 KiB copied by the unrolled SSE2 leaf routine
/// instead of `rep movsb` (`crate::safecopy`; `XIAOHU_SAFECOPY_SMALL`,
/// default OFF until measured in the game). Same bytes either way.
#[inline]
pub(crate) fn safecopy_small() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(
        &ON,
        "XIAOHU_SAFECOPY_SMALL",
        "SSE2 leaf copy for reads in place up to 1 KiB",
    )
}

/// Single `BTreeMap` lookup, single `placed_desc_key`, and single `Arc::clone`
/// inside `texevents::hold` (fusing `find` and `r.entries.get`).
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn texevents_hold_single_lookup() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_TEXEVENTS_HOLD_SINGLE_LOOKUP",
        "VICTORY_TEXEVENTS_HOLD_SINGLE_LOOKUP",
        "single BTreeMap lookup in texevents::hold",
    )
}

/// Lock-free `HAS_KEPT` empty check in `copyback::buffers::written` and VEH-safe
/// `safecopy::copy_known` direct reads (with `read_title` fallback) in `copyback::mapped`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn copyback_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_COPYBACK_FAST",
        "VICTORY_COPYBACK_FAST",
        "lock-free empty check in copyback::buffers::written and VEH-safe reads in copyback::mapped",
    )
}

/// Allocation-free `Texture::footprint` in `resource::footprint` and power-of-two
/// alignment in `xiaohu_formats::texture::Layout::tiled`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn texture_footprint_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_TEXTURE_FOOTPRINT_FAST",
        "VICTORY_TEXTURE_FOOTPRINT_FAST",
        "zero-alloc Texture::footprint in resource::footprint",
    )
}

/// Tri-state mode for default-on CPU optimization switches with a
/// side-by-side verification mode (`<switch>=verify`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SwitchMode {
    Off,
    On,
    Verify,
}

impl SwitchMode {
    const fn into_public(self) -> CpuFastMode {
        match self {
            SwitchMode::Off => CpuFastMode::Off,
            SwitchMode::On => CpuFastMode::On,
            SwitchMode::Verify => CpuFastMode::Verify,
        }
    }
}

/// Parses a default-on `XIAOHU_*` / `VICTORY_*` switch (`off|0|false|no`,
/// `on|1|true|yes`, or `verify`) given the master `XIAOHU_CPU_FAST` state.
/// `XIAOHU_*` takes precedence over `VICTORY_*` when set and non-empty.
/// An individual switch always wins over `master_on = false`.
/// Returns `(mode, source, unrecognized_raw)`.
pub(crate) fn parse_switch_mode_with_master<'a>(
    xiaohu: Option<&'a str>,
    victory: Option<&'a str>,
    master_on: bool,
) -> (SwitchMode, CpuSwitchSource, Option<&'a str>) {
    let default = if master_on {
        (SwitchMode::On, CpuSwitchSource::Default)
    } else {
        (SwitchMode::Off, CpuSwitchSource::MasterOff)
    };
    let raw = xiaohu
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .or_else(|| victory.map(str::trim).filter(|v| !v.is_empty()));
    let Some(v) = raw else {
        return (default.0, default.1, None);
    };
    if v == "0"
        || v.eq_ignore_ascii_case("off")
        || v.eq_ignore_ascii_case("false")
        || v.eq_ignore_ascii_case("no")
    {
        (SwitchMode::Off, CpuSwitchSource::Switch, None)
    } else if v == "1"
        || v.eq_ignore_ascii_case("on")
        || v.eq_ignore_ascii_case("true")
        || v.eq_ignore_ascii_case("yes")
    {
        (SwitchMode::On, CpuSwitchSource::Switch, None)
    } else if v.eq_ignore_ascii_case("verify") {
        (SwitchMode::Verify, CpuSwitchSource::Switch, None)
    } else {
        (default.0, default.1, Some(v))
    }
}

/// Parses a default-on `XIAOHU_*` / `VICTORY_*` switch assuming `XIAOHU_CPU_FAST`
/// is on (default). Returns `(mode, unrecognized_raw)`.
#[cfg(test)]
pub(crate) fn parse_switch_mode<'a>(
    xiaohu: Option<&'a str>,
    victory: Option<&'a str>,
) -> (SwitchMode, Option<&'a str>) {
    let (mode, _, bad) = parse_switch_mode_with_master(xiaohu, victory, true);
    (mode, bad)
}

#[inline]
fn env_switch_mode_entry(
    cell: &OnceLock<(SwitchMode, CpuSwitchSource)>,
    var: &str,
    alias: &str,
) -> (SwitchMode, CpuSwitchSource) {
    *cell.get_or_init(|| {
        let master_on = cpu_fast_master();
        let x = std::env::var(var).ok();
        let v = std::env::var(alias).ok();
        let (mode, source, bad) = parse_switch_mode_with_master(x.as_deref(), v.as_deref(), master_on);
        if let Some(raw) = bad {
            let fallback = mode.into_public().as_str();
            tracing::warn!(
                var,
                value = raw,
                fallback,
                "unrecognized switch value; using default"
            );
        }
        (mode, source)
    })
}

#[inline]
fn fast_indirect_entry() -> (SwitchMode, CpuSwitchSource) {
    static MODE: OnceLock<(SwitchMode, CpuSwitchSource)> = OnceLock::new();
    env_switch_mode_entry(&MODE, "XIAOHU_FAST_INDIRECT", "VICTORY_FAST_INDIRECT")
}

/// Fast ExecuteIndirect and compute dispatch path (default ON; `=verify` compares
/// signature, argument buffer/offset, count buffer, and pipeline metadata).
#[inline]
pub(crate) fn fast_indirect() -> SwitchMode {
    fast_indirect_entry().0
}

#[inline]
fn fast_placed_view_entry() -> (SwitchMode, CpuSwitchSource) {
    static MODE: OnceLock<(SwitchMode, CpuSwitchSource)> = OnceLock::new();
    env_switch_mode_entry(&MODE, "XIAOHU_FAST_PLACED_VIEW", "VICTORY_FAST_PLACED_VIEW")
}

/// Fast placed-buffer SRV and CBV view-record creation path (default ON;
/// `=verify` compares all 8 record words and shader-heap membership).
#[inline]
pub(crate) fn fast_placed_view() -> SwitchMode {
    fast_placed_view_entry().0
}

#[inline]
fn fast_view_copy_entry() -> (SwitchMode, CpuSwitchSource) {
    static MODE: OnceLock<(SwitchMode, CpuSwitchSource)> = OnceLock::new();
    env_switch_mode_entry(&MODE, "XIAOHU_FAST_VIEW_COPY", "VICTORY_FAST_VIEW_COPY")
}

/// Fast descriptor copy and title-slot mirror path skipping unchanged slots and
/// lock-free generation checks (default ON; `=verify` compares slot bytes and host state).
#[inline]
pub(crate) fn fast_view_copy() -> SwitchMode {
    fast_view_copy_entry().0
}

#[inline]
fn fast_refresh_entry() -> (SwitchMode, CpuSwitchSource) {
    static MODE: OnceLock<(SwitchMode, CpuSwitchSource)> = OnceLock::new();
    env_switch_mode_entry(&MODE, "XIAOHU_FAST_REFRESH", "VICTORY_FAST_REFRESH")
}

/// Fast per-thread list-ID refresh/hold cache for owned shadow copies (default ON;
/// `=verify` checks `copies_held` membership against the old path).
#[inline]
pub(crate) fn fast_refresh() -> SwitchMode {
    fast_refresh_entry().0
}

#[inline]
fn fast_barriers_entry() -> (SwitchMode, CpuSwitchSource) {
    static MODE: OnceLock<(SwitchMode, CpuSwitchSource)> = OnceLock::new();
    env_switch_mode_entry(&MODE, "XIAOHU_FAST_BARRIERS", "VICTORY_FAST_BARRIERS")
}

/// Fast barrier-group path: lock-free `host_side` lookup, fused global widen/access,
/// and batched `list.stated` (default ON; `=verify` compares global/texture barriers in order).
#[inline]
pub(crate) fn fast_barriers() -> SwitchMode {
    fast_barriers_entry().0
}

/// Returns the cached effective state and source of the master switch and all 13
/// default-on CPU fast-path switches (each switch read once via its `OnceLock`).
pub fn cpu_fast_report() -> CpuFastReport {
    let opt = |name: &'static str,
               alias: &'static str,
               (mode, source): (OptMode, CpuSwitchSource)| CpuFastSwitch {
        name,
        alias,
        mode: mode.into_public(),
        source,
    };
    let sw = |name: &'static str,
              alias: &'static str,
              (mode, source): (SwitchMode, CpuSwitchSource)| CpuFastSwitch {
        name,
        alias,
        mode: mode.into_public(),
        source,
    };
    CpuFastReport {
        master_on: cpu_fast_master(),
        switches: [
            opt(
                "XIAOHU_HEAP_PASS_INC_WATCH",
                "VICTORY_HEAP_PASS_INC_WATCH",
                opt_heap_pass_inc_watch_entry(),
            ),
            opt(
                "XIAOHU_HEAP_PASS_MIN_PAR",
                "VICTORY_HEAP_PASS_MIN_PAR",
                opt_heap_pass_min_par_entry(),
            ),
            opt(
                "XIAOHU_SKIP_FRESH_STATE_CLEAR",
                "VICTORY_SKIP_FRESH_STATE_CLEAR",
                opt_skip_fresh_state_clear_entry(),
            ),
            opt(
                "XIAOHU_RETIRE_COM_BATCH",
                "VICTORY_RETIRE_COM_BATCH",
                opt_retire_com_batch_entry(),
            ),
            opt(
                "XIAOHU_BIND_TABLE_PLAN",
                "VICTORY_BIND_TABLE_PLAN",
                bind_table_plan_entry(),
            ),
            opt(
                "XIAOHU_BIND_REBUILD_FAST",
                "VICTORY_BIND_REBUILD_FAST",
                bind_rebuild_fast_entry(),
            ),
            opt(
                "XIAOHU_BIND_SETUP_FAST",
                "VICTORY_BIND_SETUP_FAST",
                bind_setup_fast_entry(),
            ),
            opt(
                "XIAOHU_BIND_STAGE_SKIP",
                "VICTORY_BIND_STAGE_SKIP",
                bind_stage_skip_entry(),
            ),
            sw(
                "XIAOHU_FAST_INDIRECT",
                "VICTORY_FAST_INDIRECT",
                fast_indirect_entry(),
            ),
            sw(
                "XIAOHU_FAST_PLACED_VIEW",
                "VICTORY_FAST_PLACED_VIEW",
                fast_placed_view_entry(),
            ),
            sw(
                "XIAOHU_FAST_VIEW_COPY",
                "VICTORY_FAST_VIEW_COPY",
                fast_view_copy_entry(),
            ),
            sw(
                "XIAOHU_FAST_REFRESH",
                "VICTORY_FAST_REFRESH",
                fast_refresh_entry(),
            ),
            sw(
                "XIAOHU_FAST_BARRIERS",
                "VICTORY_FAST_BARRIERS",
                fast_barriers_entry(),
            ),
        ],
    }
}

/// Formats all 13 CPU fast-path switches and their sources into one start-log line.
pub fn format_cpu_fast_start_line(report: &CpuFastReport) -> String {
    let mut out = format!(
        "cpu fast switches (master={}):",
        if report.master_on { "on" } else { "off" }
    );
    for sw in &report.switches {
        out.push(' ');
        out.push_str(sw.name);
        out.push('=');
        out.push_str(sw.mode.as_str());
        out.push_str(" (");
        out.push_str(sw.source.label());
        out.push(')');
    }
    out
}

/// Formats the compact `in effect: cpu fast: ...` value: `"on (default)"`,
/// `"off (master off)"`, or the exceptions.
pub fn format_cpu_fast_in_effect(report: &CpuFastReport) -> String {
    let base = if report.master_on {
        CpuFastMode::On
    } else {
        CpuFastMode::Off
    };
    let exceptions: Vec<String> = report
        .switches
        .iter()
        .filter(|sw| sw.mode != base)
        .map(|sw| format!("{}={} ({})", sw.name, sw.mode.as_str(), sw.source.label()))
        .collect();
    if exceptions.is_empty() {
        if report.master_on {
            "on (default)".to_owned()
        } else {
            "off (master off)".to_owned()
        }
    } else if report.master_on && exceptions.len() == report.switches.len() {
        if report.switches.iter().all(|sw| sw.mode == CpuFastMode::Off) {
            "off (all 13 by switch)".to_owned()
        } else if report
            .switches
            .iter()
            .all(|sw| sw.mode == CpuFastMode::Verify)
        {
            "verify (all 13 by switch)".to_owned()
        } else {
            format!("on (default); exceptions: {}", exceptions.join(", "))
        }
    } else if report.master_on {
        format!("on (default); exceptions: {}", exceptions.join(", "))
    } else {
        format!("off (master off); exceptions: {}", exceptions.join(", "))
    }
}

/// Parses a default-off boolean `XIAOHU_*` / `VICTORY_*` switch (`off|0|false|no`
/// vs `on|1|true|yes`). `XIAOHU_*` takes precedence over `VICTORY_*` when set and
/// non-empty. Returns `(enabled, unrecognized_raw)`.
pub(crate) fn parse_default_off_bool<'a>(
    xiaohu: Option<&'a str>,
    victory: Option<&'a str>,
) -> (bool, Option<&'a str>) {
    let raw = xiaohu
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .or_else(|| victory.map(str::trim).filter(|v| !v.is_empty()));
    let Some(v) = raw else {
        return (false, None);
    };
    if v == "0"
        || v.eq_ignore_ascii_case("off")
        || v.eq_ignore_ascii_case("false")
        || v.eq_ignore_ascii_case("no")
    {
        (false, None)
    } else if v == "1"
        || v.eq_ignore_ascii_case("on")
        || v.eq_ignore_ascii_case("true")
        || v.eq_ignore_ascii_case("yes")
    {
        (true, None)
    } else {
        (false, Some(v))
    }
}

/// A default-ON boolean switch: unset or empty means on, `0|off|false|no` turns
/// it off, an unrecognized value is warned about and leaves it on.
#[inline]
fn env_default_on_bool(cell: &OnceLock<bool>, var: &str, alias: &str) -> bool {
    *cell.get_or_init(|| {
        let x = std::env::var(var).ok();
        let v = std::env::var(alias).ok();
        default_on_bool(x.as_deref(), v.as_deref(), var)
    })
}

/// The pure part of [`env_default_on_bool`].
pub(crate) fn default_on_bool(xiaohu: Option<&str>, victory: Option<&str>, var: &str) -> bool {
    let set = |s: Option<&str>| s.map(str::trim).is_some_and(|t| !t.is_empty());
    if !set(xiaohu) && !set(victory) {
        return true;
    }
    let (on, bad) = parse_default_off_bool(xiaohu, victory);
    if let Some(raw) = bad {
        tracing::warn!(var, value = raw, "unrecognized switch value; leaving on");
        return true;
    }
    on
}

/// Worker-side first-use warm-up for mesh-shader pipelines made in play
/// (`XIAOHU_MESH_WARM` / `VICTORY_MESH_WARM`, default OFF; `1` turns it on).
/// Off by default: together with `XIAOHU_TEX_AHEAD` it measured about 4 % fewer
/// frames in steady play (three runs of three), while either one alone did not.
#[inline]
pub(crate) fn mesh_warm() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let x = std::env::var("XIAOHU_MESH_WARM").ok();
        let v = std::env::var("VICTORY_MESH_WARM").ok();
        let (on, bad) = parse_default_off_bool(x.as_deref(), v.as_deref());
        if let Some(raw) = bad {
            tracing::warn!(
                var = "XIAOHU_MESH_WARM",
                value = raw,
                "unrecognized switch value; leaving off"
            );
        }
        on
    })
}

/// Skip the allocator budget query when its result cannot affect mip eviction.
pub(crate) fn trim_budget_on_demand() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_core::switch::on("XIAOHU_TRIM_BUDGET_ON_DEMAND"))
}

/// Pre-allocates streamed mip host textures on the storage landing thread
/// after detiling and outside the state lock (`XIAOHU_TEX_AHEAD` /
/// `VICTORY_TEX_AHEAD`, default ON; `0` turns it off).
#[inline]
pub(crate) fn tex_ahead() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(&ON, "XIAOHU_TEX_AHEAD", "VICTORY_TEX_AHEAD")
}

/// Hoist `mesh_rest`/`cardzones`/heap setup across stages in `draw::State::bind`,
/// skip `scratch.made` take/scan on `<= 8` tables, use direct `built_opt_plan`,
/// single-pass `starts` chunk check, and split `root_cbvs`/`root_srvs` loops
/// with `SLOT_TABLES` first (`XIAOHU_BIND_FAST_LOOP` / `VICTORY_BIND_FAST_LOOP`,
/// default ON — pure waste removal with identical GPU output).
#[inline]
pub(crate) fn bind_fast_loop() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(&ON, "XIAOHU_BIND_FAST_LOOP", "VICTORY_BIND_FAST_LOOP")
}

/// Decode already-read `[u64; 4]` transient records directly on carry mismatch in
/// `draw::State::stand`, use inline `found0: u64`, avoid zero-filling existing
/// `built.records`, hoist loop-invariant checks, and fuse 2-pass `emptied`/`opened`
/// + `owe()` (`XIAOHU_STAND_SINGLE_READ` / `VICTORY_STAND_SINGLE_READ`, default ON).
#[inline]
pub(crate) fn stand_single_read() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(&ON, "XIAOHU_STAND_SINGLE_READ", "VICTORY_STAND_SINGLE_READ")
}

/// Check `Seen` first for standing `Own::None` staged entries and decode cached
/// `built.records[i]` on `Seen` miss inside `draw::State::read_entry`
/// (`XIAOHU_READ_ENTRY_CACHED_RECORD` / `VICTORY_READ_ENTRY_CACHED_RECORD`,
/// default ON — pure waste removal with identical GPU output).
#[inline]
pub(crate) fn read_entry_cached_record() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(
        &ON,
        "XIAOHU_READ_ENTRY_CACHED_RECORD",
        "VICTORY_READ_ENTRY_CACHED_RECORD",
    )
}

/// Hoist `bind_owing_inline()` inside `draw::reads_any_owed` and use inline-only
/// helper from `stage_lists` (`XIAOHU_READS_OWED_HOIST` / `VICTORY_READS_OWED_HOIST`,
/// default ON).
#[inline]
pub(crate) fn reads_owed_hoist() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(&ON, "XIAOHU_READS_OWED_HOIST", "VICTORY_READS_OWED_HOIST")
}

/// Per-`State` 4-entry `IndirectStateCache` in `draw::State::execute_indirect_with_sig`
/// (zero TLS, zero `RefCell`, zero `Arc`/`Rc` clone, shared `(opened, seq, frame)`
/// snapshot across `args` and `count`, `fed_held_list` fast check;
/// `XIAOHU_INDIRECT_STATE_CACHE` / `VICTORY_INDIRECT_STATE_CACHE`, default ON).
#[inline]
pub(crate) fn indirect_state_cache() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(
        &ON,
        "XIAOHU_INDIRECT_STATE_CACHE",
        "VICTORY_INDIRECT_STATE_CACHE",
    )
}

/// 4-slot persistent-table cache, inline `SlotTable::has_built` guard, no-op
/// re-bind short-circuit, and in-place `Root::Table` write in `draw::State::set_table`
/// (`XIAOHU_SET_TABLE_FAST` / `VICTORY_SET_TABLE_FAST`, default ON).
#[inline]
pub(crate) fn set_table_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(&ON, "XIAOHU_SET_TABLE_FAST", "VICTORY_SET_TABLE_FAST")
}

/// Decode cached `built.records[i]` and reuse per-list dynamic slots for confirmed
/// `carried_bytes` fed-heap views in `draw::State::view_entry`
/// (`XIAOHU_VIEW_ENTRY_CACHED_RAW` / `VICTORY_VIEW_ENTRY_CACHED_RAW`, default ON).
#[inline]
pub(crate) fn view_entry_cached_raw() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(
        &ON,
        "XIAOHU_VIEW_ENTRY_CACHED_RAW",
        "VICTORY_VIEW_ENTRY_CACHED_RAW",
    )
}

/// Dense sequential / bounds-check-free sparse clear in `Seen::clear` and
/// `Seen::empty_list_bits`, plus single-clear `Seen::begin` when `live` changes
/// (`XIAOHU_SEEN_CLEAR_FAST` / `VICTORY_SEEN_CLEAR_FAST`, default ON).
#[inline]
pub(crate) fn seen_clear_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(&ON, "XIAOHU_SEEN_CLEAR_FAST", "VICTORY_SEEN_CLEAR_FAST")
}

/// Sparse `vertex_mask` clear and empty-guards for `refresh_cache`, `last_stage`,
/// `lent`, and persistent-only `SlotTable`s in `draw::State::clear`
/// (`XIAOHU_STATE_CLEAR_TRIM` / `VICTORY_STATE_CLEAR_TRIM`, default ON).
#[inline]
pub(crate) fn state_clear_trim() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(&ON, "XIAOHU_STATE_CLEAR_TRIM", "VICTORY_STATE_CLEAR_TRIM")
}

/// Inline `(heap_key, next, end)` range cursor in `draw::State::single`,
/// eliminating per-list `Vec<u32>` alloc/free (`XIAOHU_SINGLE_RANGE_CURSOR` /
/// `VICTORY_SINGLE_RANGE_CURSOR`, default ON).
#[inline]
pub(crate) fn single_range_cursor() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(
        &ON,
        "XIAOHU_SINGLE_RANGE_CURSOR",
        "VICTORY_SINGLE_RANGE_CURSOR",
    )
}

/// 8-slot inline MRU `kept_psos_fast` cache and skip `kept_roots` when `!new_pso`
/// in `draw::State::bind_pso` (`XIAOHU_BIND_PSO_FAST_CACHE` /
/// `VICTORY_BIND_PSO_FAST_CACHE`, default ON).
#[inline]
pub(crate) fn bind_pso_fast_cache() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(
        &ON,
        "XIAOHU_BIND_PSO_FAST_CACHE",
        "VICTORY_BIND_PSO_FAST_CACHE",
    )
}

/// Zero-atomic `slots == 0 && !indexed` fast path, inline `quad_mask` guard,
/// `mesh_rest == Off` rest-load skip, and empty-target fast return in
/// `draw::State::prepare_indirect_mesh` and `draw::State::prepare_for_mesh`
/// (`XIAOHU_PREPARE_MESH_FAST` / `VICTORY_PREPARE_MESH_FAST`, default ON).
#[inline]
pub(crate) fn prepare_mesh_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(&ON, "XIAOHU_PREPARE_MESH_FAST", "VICTORY_PREPARE_MESH_FAST")
}

/// Batch `Instant::now()` / `PREPARING[0..2].fetch_add` across `Step::Fill` /
/// `Step::Copy` steps in `HostList::run_deferred`, merge its double `deferred`
/// lock, and skip empty `card_declared` / `card_closed` / `open_uses` locks.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn run_deferred_batch_time() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(
        &ON,
        "XIAOHU_RUN_DEFERRED_BATCH_TIME",
        "VICTORY_RUN_DEFERRED_BATCH_TIME",
    )
}

/// Fast bounding-box pre-scan and reusable TLS scratch in `plan_card_order`
/// and `late_blocked`, skipping `CARD_WORK` lock, `owners` Arc clones, and
/// `items`/`gpu_writes` heap allocations when no step overlaps `line.written`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn plan_card_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(&ON, "XIAOHU_PLAN_CARD_FAST", "VICTORY_PLAN_CARD_FAST")
}

/// XOR-folded `read_lately` indexing, single `rest()` check, release-dead
/// `Named::seen` skip, cached `Named::wrote_resource` avoiding repeat
/// `deferred.wrote` locks in `HostList::uses`, and `named.reserve()` +
/// consecutive-texture skip in `HostList::stated_batch*`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn host_uses_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(&ON, "XIAOHU_HOST_USES_FAST", "VICTORY_HOST_USES_FAST")
}

/// 2-way set-associative `held_lately` (64 sets x 2 ways in the same cache line)
/// in `HostList::hold_copy` / `held_lately_hit` plus `CLEAR_HELD_LATELY` dirty
/// bit skipping `held_lately` zeroing in `HostList::clear` when unused.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn hold_copy_2way() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(&ON, "XIAOHU_HOLD_COPY_2WAY", "VICTORY_HOLD_COPY_2WAY")
}

/// Box `Flight` inside `Late::Run`, compute `landable` directly over `&[Late]`
/// with reusable `relay_worker`/`lander` vectors, and skip spurious
/// `LINE_MOVED.notify_one()` wakeups of `late_helper` when `line.poke` is false.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn late_box_flight() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(&ON, "XIAOHU_LATE_BOX_FLIGHT", "VICTORY_LATE_BOX_FLIGHT")
}

/// Inline enum payload in `ReleaseEntry` eliminating `Box<dyn Any + Send>` heap
/// alloc/free per `retire_com_batch` / `retire_com_one` call.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn retire_com_no_box() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(
        &ON,
        "XIAOHU_RETIRE_COM_NO_BOX",
        "VICTORY_RETIRE_COM_NO_BOX",
    )
}

/// Reusable TLS packed-key sort and pre-sorted multi-run emission
/// (`Runs::SortedMulti`) in `copy_send_refs` / `copy_runs_clusters`, removing
/// `places`/`order` heap allocations and the second sort on overlapping runs.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn copy_runs_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(&ON, "XIAOHU_COPY_RUNS_FAST", "VICTORY_COPY_RUNS_FAST")
}

/// Finish loaded texture creation on its placement thread before publishing the handle.
pub(crate) fn loaded_tex_ahead() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(&ON, "XIAOHU_LOADED_TEX_AHEAD", "prepare loaded textures at placement")
}

/// Move pool heap growth, loaded texture placement, and uploaded buffer-object
/// creation onto background allocation workers ahead of the frame path
/// (`XIAOHU_ALLOC_OFF_FRAME`, default off).
pub fn alloc_off_frame() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(
        &ON,
        "XIAOHU_ALLOC_OFF_FRAME",
        "move heap growth, loaded textures, and buffer-object copies off the frame path",
    )
}

/// Pool committed buffer allocations (`Host::shared_buffer`, `Host::card_mapped_buffer_as`,
/// `Host::uav_buffer`, `shadow::card_for`, and recording-thread copy bounces) in
/// background-refilled D3D12 heaps (`XIAOHU_BUF_COMMIT_POOL`, default off).
pub fn buf_commit_pool() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(
        &ON,
        "XIAOHU_BUF_COMMIT_POOL",
        "pool committed buffer allocations off the frame path",
    )
}

/// Allocate the private streaming read buffer before locking the shared mip registry
/// (`XIAOHU_MIP_READ_ALLOC_AHEAD`, default on; `0` turns it off).
pub(crate) fn mip_read_alloc_ahead() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "XIAOHU_MIP_READ_ALLOC_AHEAD", "allocate streaming read buffers before locking")
}

/// Reads and logs the first-use warm-up switches once at startup.
pub(crate) fn log_warm_switches() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        loaded_tex_ahead();
        alloc_off_frame();
        buf_commit_pool();
        mip_read_alloc_ahead();
        tracing::info!(enabled = trim_budget_on_demand(), "XIAOHU_TRIM_BUDGET_ON_DEMAND");
        tracing::info!(
            "warm switches: XIAOHU_MESH_WARM={} XIAOHU_TEX_AHEAD={}",
            if mesh_warm() { "on" } else { "off" },
            if tex_ahead() { "on" } else { "off" },
        );
    });
}

/// Reads and logs all 13 CPU fast-path switches and their sources once at startup in one line.
pub fn log_cpu_fast_switches() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let report = cpu_fast_report();
        tracing::info!("{}", format_cpu_fast_start_line(&report));
    });
}

#[cfg(test)]
mod tests {
    use super::{
        CpuFastMode, CpuFastReport, CpuFastSwitch, CpuSwitchSource, OptMode, SwitchMode,
        default_on_bool, flag_on, flag_on_default_off, format_cpu_fast_in_effect,
        format_cpu_fast_start_line, parse_cpu_fast_master, parse_default_off_bool, parse_opt_mode,
        parse_opt_mode_with_master, parse_switch_mode, parse_switch_mode_with_master,
    };
    use std::ffi::OsStr;

    fn sample_report(master_on: bool) -> CpuFastReport {
        const NAMES: [(&str, &str); 13] = [
            ("XIAOHU_HEAP_PASS_INC_WATCH", "VICTORY_HEAP_PASS_INC_WATCH"),
            ("XIAOHU_HEAP_PASS_MIN_PAR", "VICTORY_HEAP_PASS_MIN_PAR"),
            ("XIAOHU_SKIP_FRESH_STATE_CLEAR", "VICTORY_SKIP_FRESH_STATE_CLEAR"),
            ("XIAOHU_RETIRE_COM_BATCH", "VICTORY_RETIRE_COM_BATCH"),
            ("XIAOHU_BIND_TABLE_PLAN", "VICTORY_BIND_TABLE_PLAN"),
            ("XIAOHU_BIND_REBUILD_FAST", "VICTORY_BIND_REBUILD_FAST"),
            ("XIAOHU_BIND_SETUP_FAST", "VICTORY_BIND_SETUP_FAST"),
            ("XIAOHU_BIND_STAGE_SKIP", "VICTORY_BIND_STAGE_SKIP"),
            ("XIAOHU_FAST_INDIRECT", "VICTORY_FAST_INDIRECT"),
            ("XIAOHU_FAST_PLACED_VIEW", "VICTORY_FAST_PLACED_VIEW"),
            ("XIAOHU_FAST_VIEW_COPY", "VICTORY_FAST_VIEW_COPY"),
            ("XIAOHU_FAST_REFRESH", "VICTORY_FAST_REFRESH"),
            ("XIAOHU_FAST_BARRIERS", "VICTORY_FAST_BARRIERS"),
        ];
        let (mode, source) = if master_on {
            (CpuFastMode::On, CpuSwitchSource::Default)
        } else {
            (CpuFastMode::Off, CpuSwitchSource::MasterOff)
        };
        CpuFastReport {
            master_on,
            switches: NAMES.map(|(name, alias)| CpuFastSwitch {
                name,
                alias,
                mode,
                source,
            }),
        }
    }

    #[test]
    fn opt_mode_defaults_on_and_parses_off_on_and_verify() {
        assert_eq!(parse_opt_mode(None, None), OptMode::On);
        assert_eq!(parse_opt_mode(Some(OsStr::new("")), None), OptMode::On);
        assert_eq!(parse_opt_mode(Some(OsStr::new("  ")), None), OptMode::On);
        assert_eq!(parse_opt_mode(Some(OsStr::new("unknown")), None), OptMode::On);
        for v in ["0", " 0 ", "off", "OFF", "false", "no", "no\r\n"] {
            assert_eq!(parse_opt_mode(Some(OsStr::new(v)), None), OptMode::Off, "{v:?}");
        }
        for v in ["1", " 1 ", "on", "ON", "true", "yes\r\n"] {
            assert_eq!(parse_opt_mode(Some(OsStr::new(v)), None), OptMode::On, "{v:?}");
        }
        for v in ["verify", "VERIFY", " Verify\t"] {
            assert_eq!(parse_opt_mode(Some(OsStr::new(v)), None), OptMode::Verify, "{v:?}");
        }
    }

    #[test]
    fn unset_or_other_values_leave_the_optimization_on() {
        assert!(flag_on(None));
        assert!(flag_on(Some(OsStr::new("1"))));
        assert!(flag_on(Some(OsStr::new("on"))));
        assert!(flag_on(Some(OsStr::new(""))));
    }

    #[test]
    fn zero_or_off_turn_it_off_even_with_spaces() {
        for v in ["0", "off", "OFF", "Off", "0 ", " 0", "off ", "\t0\r\n"] {
            assert!(
                !flag_on(Some(OsStr::new(v))),
                "{v:?} should turn the flag off"
            );
        }
    }

    #[test]
    fn record_priority_is_opt_in() {
        use super::record_priority_mode;
        for (v, mode) in [
            (None, 0),
            (Some(""), 0),
            (Some("0"), 0),
            (Some("off"), 0),
            (Some("yes"), 0),
            (Some("1"), 1),
            (Some(" on "), 1),
            (Some("ON"), 1),
            (Some("ab"), 2),
            (Some("AB\r\n"), 2),
        ] {
            assert_eq!(record_priority_mode(v.map(std::ffi::OsStr::new)), mode, "{v:?}");
        }
    }

    #[test]
    fn opt_in_alias_never_overrides_a_present_primary() {
        // Child processes isolate these environment changes from parallel tests.
        const CHILD: &str = "XIAOHU_TEST_OPT_IN_ALIAS_CHILD";
        const X: &str = "XIAOHU_TEST_OPT_IN_ALIAS";
        const V: &str = "VICTORY_TEST_OPT_IN_ALIAS";
        if let Some(expected) = std::env::var_os(CHILD) {
            assert_eq!(super::opt_in_with_alias(X, V), expected == "1");
            return;
        }
        for (primary, alias, expected) in [
            (None, None, "0"), (Some("flase"), Some("1"), "0"),
            (Some("0"), Some("1"), "0"), (Some("1"), None, "1"),
            (None, Some(" YES "), "1"),
        ] {
            let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
            cmd.args(["--exact", "perf_flags::tests::opt_in_alias_never_overrides_a_present_primary"])
                .env_remove(X).env_remove(V).env(CHILD, expected);
            if let Some(value) = primary { cmd.env(X, value); }
            if let Some(value) = alias { cmd.env(V, value); }
            assert!(cmd.status().unwrap().success());
        }
    }

    #[test]
    fn default_off_flags_require_explicit_enable() {
        assert!(!flag_on_default_off(None));
        for v in ["", "0", "off", "false", "no", "private-fixture"] {
            assert!(!flag_on_default_off(Some(OsStr::new(v))));
        }
        for v in ["1", " 1 ", "on", "ON", "true", "yes\r\n"] {
            assert!(flag_on_default_off(Some(OsStr::new(v))));
        }
    }

    #[test]
    fn opt_mode_defaults_on_and_accepts_alias_and_verify() {
        assert_eq!(parse_opt_mode(None, None), OptMode::On);
        assert_eq!(parse_opt_mode(Some(OsStr::new("0")), Some(OsStr::new("1"))), OptMode::Off);
        assert_eq!(parse_opt_mode(Some(OsStr::new("1")), Some(OsStr::new("0"))), OptMode::On);
        assert_eq!(parse_opt_mode(None, Some(OsStr::new("0"))), OptMode::Off);
        assert_eq!(parse_opt_mode(Some(OsStr::new("")), Some(OsStr::new("0"))), OptMode::Off);
        assert_eq!(parse_opt_mode(None, Some(OsStr::new("1"))), OptMode::On);
        assert_eq!(parse_opt_mode(Some(OsStr::new("verify")), None), OptMode::Verify);
        assert_eq!(parse_opt_mode(None, Some(OsStr::new(" VERIFY "))), OptMode::Verify);
        assert_eq!(parse_opt_mode(Some(OsStr::new("on")), None), OptMode::On);
    }

    #[test]
    fn switch_mode_defaults_on_and_parses_off_on_verify_and_alias() {
        assert_eq!(parse_switch_mode(None, None), (SwitchMode::On, None));
        assert_eq!(parse_switch_mode(Some(""), Some("")), (SwitchMode::On, None));
        assert_eq!(parse_switch_mode(Some("0"), None), (SwitchMode::Off, None));
        assert_eq!(parse_switch_mode(Some(" off "), None), (SwitchMode::Off, None));
        assert_eq!(parse_switch_mode(Some("false"), None), (SwitchMode::Off, None));
        assert_eq!(parse_switch_mode(Some("no"), None), (SwitchMode::Off, None));
        assert_eq!(parse_switch_mode(Some("1"), None), (SwitchMode::On, None));
        assert_eq!(parse_switch_mode(Some(" ON "), None), (SwitchMode::On, None));
        assert_eq!(parse_switch_mode(Some("verify"), None), (SwitchMode::Verify, None));
        assert_eq!(parse_switch_mode(Some(" VERIFY "), None), (SwitchMode::Verify, None));
        assert_eq!(parse_switch_mode(None, Some("0")), (SwitchMode::Off, None));
        assert_eq!(parse_switch_mode(None, Some("1")), (SwitchMode::On, None));
        assert_eq!(parse_switch_mode(None, Some("verify")), (SwitchMode::Verify, None));
        assert_eq!(parse_switch_mode(Some("0"), Some("1")), (SwitchMode::Off, None));
        assert_eq!(parse_switch_mode(Some("1"), Some("0")), (SwitchMode::On, None));
        assert_eq!(parse_switch_mode(Some("verify"), Some("0")), (SwitchMode::Verify, None));
        assert_eq!(parse_switch_mode(Some("bogus"), None), (SwitchMode::On, Some("bogus")));
    }

    #[test]
    fn cpu_fast_master_defaults_on_and_parses_alias() {
        assert_eq!(parse_cpu_fast_master(None, None), (true, None));
        assert_eq!(parse_cpu_fast_master(Some(""), Some("")), (true, None));
        for v in ["0", " 0 ", "off", "OFF", "false", "no"] {
            assert_eq!(parse_cpu_fast_master(Some(v), None), (false, None), "{v:?}");
            assert_eq!(parse_cpu_fast_master(None, Some(v)), (false, None), "alias {v:?}");
        }
        for v in ["1", " 1 ", "on", "ON", "true", "yes"] {
            assert_eq!(parse_cpu_fast_master(Some(v), None), (true, None), "{v:?}");
            assert_eq!(parse_cpu_fast_master(None, Some(v)), (true, None), "alias {v:?}");
        }
        // Primary overrides alias.
        assert_eq!(parse_cpu_fast_master(Some("0"), Some("1")), (false, None));
        assert_eq!(parse_cpu_fast_master(Some("1"), Some("0")), (true, None));
        assert_eq!(parse_cpu_fast_master(Some(""), Some("0")), (false, None));
        // Unrecognized falls back to default ON and reports the raw token.
        assert_eq!(parse_cpu_fast_master(Some("bogus"), None), (true, Some("bogus")));
    }

    #[test]
    fn master_off_disables_unset_switches_while_individual_switches_always_win() {
        // OptMode parser
        assert_eq!(
            parse_opt_mode_with_master(None, None, true),
            (OptMode::On, CpuSwitchSource::Default, None)
        );
        assert_eq!(
            parse_opt_mode_with_master(None, None, false),
            (OptMode::Off, CpuSwitchSource::MasterOff, None)
        );
        assert_eq!(
            parse_opt_mode_with_master(Some(OsStr::new("")), None, false),
            (OptMode::Off, CpuSwitchSource::MasterOff, None)
        );
        assert_eq!(
            parse_opt_mode_with_master(Some(OsStr::new("1")), None, false),
            (OptMode::On, CpuSwitchSource::Switch, None)
        );
        assert_eq!(
            parse_opt_mode_with_master(None, Some(OsStr::new("on")), false),
            (OptMode::On, CpuSwitchSource::Switch, None)
        );
        assert_eq!(
            parse_opt_mode_with_master(Some(OsStr::new("verify")), None, false),
            (OptMode::Verify, CpuSwitchSource::Switch, None)
        );
        assert_eq!(
            parse_opt_mode_with_master(Some(OsStr::new("0")), None, false),
            (OptMode::Off, CpuSwitchSource::Switch, None)
        );
        assert_eq!(
            parse_opt_mode_with_master(Some(OsStr::new("bogus")), None, false),
            (OptMode::Off, CpuSwitchSource::MasterOff, Some("bogus"))
        );

        // SwitchMode parser
        assert_eq!(
            parse_switch_mode_with_master(None, None, true),
            (SwitchMode::On, CpuSwitchSource::Default, None)
        );
        assert_eq!(
            parse_switch_mode_with_master(None, None, false),
            (SwitchMode::Off, CpuSwitchSource::MasterOff, None)
        );
        assert_eq!(
            parse_switch_mode_with_master(Some("  "), None, false),
            (SwitchMode::Off, CpuSwitchSource::MasterOff, None)
        );
        assert_eq!(
            parse_switch_mode_with_master(Some("1"), None, false),
            (SwitchMode::On, CpuSwitchSource::Switch, None)
        );
        assert_eq!(
            parse_switch_mode_with_master(None, Some("on"), false),
            (SwitchMode::On, CpuSwitchSource::Switch, None)
        );
        assert_eq!(
            parse_switch_mode_with_master(Some("verify"), None, false),
            (SwitchMode::Verify, CpuSwitchSource::Switch, None)
        );
        assert_eq!(
            parse_switch_mode_with_master(Some("0"), None, false),
            (SwitchMode::Off, CpuSwitchSource::Switch, None)
        );
        assert_eq!(
            parse_switch_mode_with_master(Some("bogus"), None, false),
            (SwitchMode::Off, CpuSwitchSource::MasterOff, Some("bogus"))
        );
    }

    #[test]
    fn cpu_fast_start_log_and_in_effect_formatting() {
        let def = sample_report(true);
        let start = format_cpu_fast_start_line(&def);
        assert!(!start.contains('\n'));
        assert!(start.starts_with("cpu fast switches (master=on): "));
        assert!(start.contains("XIAOHU_HEAP_PASS_INC_WATCH=on (default)"));
        assert!(start.contains("XIAOHU_FAST_BARRIERS=on (default)"));
        assert_eq!(format_cpu_fast_in_effect(&def), "on (default)");

        let mut with_exc = sample_report(true);
        with_exc.switches[12].mode = CpuFastMode::Off;
        with_exc.switches[12].source = CpuSwitchSource::Switch;
        with_exc.switches[8].mode = CpuFastMode::Verify;
        with_exc.switches[8].source = CpuSwitchSource::Switch;
        assert_eq!(
            format_cpu_fast_in_effect(&with_exc),
            "on (default); exceptions: XIAOHU_FAST_INDIRECT=verify (switch), XIAOHU_FAST_BARRIERS=off (switch)"
        );

        let master_off = sample_report(false);
        let start_off = format_cpu_fast_start_line(&master_off);
        assert!(start_off.starts_with("cpu fast switches (master=off): "));
        assert!(start_off.contains("XIAOHU_FAST_BARRIERS=off (master off)"));
        assert_eq!(format_cpu_fast_in_effect(&master_off), "off (master off)");

        let mut master_off_exc = sample_report(false);
        master_off_exc.switches[12].mode = CpuFastMode::On;
        master_off_exc.switches[12].source = CpuSwitchSource::Switch;
        assert_eq!(
            format_cpu_fast_in_effect(&master_off_exc),
            "off (master off); exceptions: XIAOHU_FAST_BARRIERS=on (switch)"
        );
        assert!(format_cpu_fast_start_line(&master_off_exc).contains("XIAOHU_FAST_BARRIERS=on (switch)"));

        let mut all_verify = sample_report(true);
        for sw in &mut all_verify.switches {
            sw.mode = CpuFastMode::Verify;
            sw.source = CpuSwitchSource::Switch;
        }
        assert_eq!(format_cpu_fast_in_effect(&all_verify), "verify (all 13 by switch)");

        let mut all_off = sample_report(true);
        for sw in &mut all_off.switches {
            sw.mode = CpuFastMode::Off;
            sw.source = CpuSwitchSource::Switch;
        }
        assert_eq!(format_cpu_fast_in_effect(&all_off), "off (all 13 by switch)");
    }

    #[test]
    fn default_off_bool_parses_values_and_alias_precedence() {
        assert_eq!(parse_default_off_bool(None, None), (false, None));
        assert_eq!(parse_default_off_bool(Some(""), Some("")), (false, None));
        assert_eq!(parse_default_off_bool(Some("0"), None), (false, None));
        assert_eq!(parse_default_off_bool(Some(" off "), None), (false, None));
        assert_eq!(parse_default_off_bool(Some("false"), None), (false, None));
        assert_eq!(parse_default_off_bool(Some("no"), None), (false, None));
        assert_eq!(parse_default_off_bool(Some("1"), None), (true, None));
        assert_eq!(parse_default_off_bool(Some(" ON "), None), (true, None));
        assert_eq!(parse_default_off_bool(Some("true"), None), (true, None));
        assert_eq!(parse_default_off_bool(Some("yes"), None), (true, None));
        assert_eq!(parse_default_off_bool(None, Some("1")), (true, None));
        assert_eq!(parse_default_off_bool(Some("0"), Some("1")), (false, None));
        assert_eq!(parse_default_off_bool(Some(""), Some("1")), (true, None));
        assert_eq!(parse_default_off_bool(Some("1"), Some("0")), (true, None));
        assert_eq!(parse_default_off_bool(Some("bogus"), None), (false, Some("bogus")));
    }

    #[test]
    fn default_on_bool_is_on_unless_turned_off() {
        assert!(default_on_bool(None, None, "X"));
        assert!(default_on_bool(Some(""), Some("  "), "X"));
        assert!(default_on_bool(Some("1"), None, "X"));
        assert!(default_on_bool(Some("bogus"), None, "X"));
        assert!(!default_on_bool(Some("0"), None, "X"));
        assert!(!default_on_bool(Some(" off "), None, "X"));
        assert!(!default_on_bool(None, Some("no"), "X"));
        assert!(default_on_bool(Some("1"), Some("0"), "X"));
        assert!(!default_on_bool(Some("0"), Some("1"), "X"));
    }
}

pub fn diag_hle_calls() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(&ON, "XIAOHU_DIAG_HLE_CALLS", "count calls to HLE exports")
}
