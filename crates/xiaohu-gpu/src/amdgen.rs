//! AMD Radeon generation detection by PCI device ID and AMD-only runtime
//! workaround switches (`XIAOHU_AMD_*` / `VICTORY_AMD_*`).
//!
//! Every workaround switch here defaults to ON only on AMD adapters
//! (`VendorId == 0x1002`), and OFF on NVIDIA/Intel so non-AMD hosts stay
//! completely unchanged. Setting `XIAOHU_AMD_<NAME>=0` disables a single fix on
//! AMD; setting `=1` forces it on a non-AMD host for testing.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

/// AMD Radeon generation, identified by PCI device ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AmdGen {
    Rdna1,
    Rdna2,
    Rdna3,
    Rdna4,
}

impl AmdGen {
    pub(crate) fn label(self) -> &'static str {
        match self {
            AmdGen::Rdna1 => "RDNA1",
            AmdGen::Rdna2 => "RDNA2",
            AmdGen::Rdna3 => "RDNA3",
            AmdGen::Rdna4 => "RDNA4",
        }
    }
}

/// The generation of the graphics built into a processor or a handheld's chip, by PCI `DeviceId`.
///
/// The names are those of the public list of PCI ids, the generations (GC 10.3 for RDNA 2, GC 11.0
/// and 11.5 for RDNA 3 / 3.5) those of the Linux kernel's table of AMD processors.
fn integrated_generation(device_id: u32) -> Option<AmdGen> {
    match device_id {
        // Van Gogh and Sephiroth (0x163f, 0x1435), Rembrandt (0x164d, 0x1681: Radeon 660M/680M),
        // Raphael (0x164e), Granite Ridge (0x13c0), Mendocino (0x1506: Radeon 610M)
        0x13c0 | 0x1435 | 0x1506 | 0x163f | 0x164d | 0x164e | 0x1681 => Some(AmdGen::Rdna2),
        // Phoenix and Hawk Point (0x15bf, 0x15c8, 0x164f, 0x1900, 0x1901: Radeon 740M to 780M),
        // Strix (0x150e: 880M, 890M), Strix Halo (0x1586: 8050S, 8060S), Krackan (0x1114, 0x1902: 820M to 860M)
        0x1114 | 0x150e | 0x1586 | 0x15bf | 0x15c8 | 0x164f | 0x1900 | 0x1901 | 0x1902 => {
            Some(AmdGen::Rdna3)
        }
        _ => None,
    }
}

/// Whether `device_id` is one of the integrated graphics [`generation`] knows.
pub(crate) fn is_integrated(device_id: u32) -> bool {
    integrated_generation(device_id).is_some()
}

/// Whether an adapter of `vendor` and `device_id` is the chip of a Steam Deck: the first one's
/// (0x163f) or the OLED one's (0x1435). Its memory is the machine's own, whatever part of it the
/// firmware sets aside and however the driver divides it.
pub(crate) fn is_steam_deck(vendor: u32, device_id: u32) -> bool {
    vendor == 0x1002 && matches!(device_id, 0x163f | 0x1435)
}

/// Identifies the generation from the adapter's PCI `DeviceId`, cards and integrated graphics.
pub(crate) fn generation(device_id: u32) -> Option<AmdGen> {
    match device_id {
        // Navi 33 under a number of the RX 6000 range (RX 7600M XT)
        0x73f0 => Some(AmdGen::Rdna3),
        // Navi 10 / 12 / 14 (RX 5000)
        0x7310..=0x737f => Some(AmdGen::Rdna1),
        // Navi 21 / 22 / 23 / 24 (RX 6000)
        0x73a0..=0x73ff | 0x7420..=0x743f => Some(AmdGen::Rdna2),
        // Navi 31 / 32 / 33 (RX 7000)
        0x7440..=0x749f => Some(AmdGen::Rdna3),
        // Navi 48 (0x7550: RX 9070 / 9070 XT), Navi 44 (0x7590: RX 9060 XT)
        0x7500..=0x75ff => Some(AmdGen::Rdna4),
        _ => integrated_generation(device_id),
    }
}

static HOST_DEVICE_ID: AtomicU32 = AtomicU32::new(0);

/// Records the active GPU's PCI `DeviceId` during host device creation.
pub(crate) fn set_host_device_id(device_id: u32) {
    HOST_DEVICE_ID.store(device_id, Ordering::Relaxed);
}

/// Returns the active GPU's PCI `DeviceId` (0 if not yet initialized).
pub(crate) fn host_device_id() -> u32 {
    HOST_DEVICE_ID.load(Ordering::Relaxed)
}

/// Returns whether the active host is an AMD Radeon RX 9000 (RDNA 4) GPU.
pub(crate) fn is_host_amd_rx9000() -> bool {
    xiaohu_shader::emit::host_is_amd() && generation(host_device_id()) == Some(AmdGen::Rdna4)
}

/// Whether the host is an RDNA 2 card or processor graphics (RX 6000, Radeon 680M) with
/// AMD's own driver, not under Wine.
pub(crate) fn is_windows_rdna2() -> bool {
    windows_rdna2_for(xiaohu_shader::emit::host_is_amd(), host_device_id(), crate::host::on_wine())
}

fn windows_rdna2_for(is_amd: bool, device_id: u32, on_wine: bool) -> bool {
    is_amd && !on_wine && generation(device_id) == Some(AmdGen::Rdna2)
}

/// Parses an explicit AMD boolean override (`XIAOHU_AMD_*` / `VICTORY_AMD_*`),
/// returning `None` when unset or unrecognized so the caller's default applies.
fn parse_amd_bool_override(xiaohu: &str, victory: &str) -> Option<bool> {
    let raw = std::env::var(xiaohu)
        .ok()
        .or_else(|| std::env::var(victory).ok());
    match raw.as_deref().map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("1" | "true" | "on" | "yes") => Some(true),
        Some("0" | "false" | "off" | "no") => Some(false),
        _ => None,
    }
}

/// Parses an AMD-only runtime boolean switch (`XIAOHU_AMD_*` / `VICTORY_AMD_*`).
pub(crate) fn parse_amd_bool(xiaohu: &str, victory: &str, is_amd: bool) -> bool {
    parse_amd_bool_override(xiaohu, victory).unwrap_or(is_amd)
}

#[inline]
fn cached_amd_bool(
    cache: &OnceLock<Option<bool>>,
    xiaohu: &str,
    victory: &str,
    default_on: bool,
) -> bool {
    if crate::perf_flags::env_cache_fast() {
        cache
            .get_or_init(|| parse_amd_bool_override(xiaohu, victory))
            .unwrap_or(default_on)
    } else {
        parse_amd_bool(xiaohu, victory, default_on)
    }
}

/// Default for Windows-only `amdxc64.dll` workarounds: explicit override wins;
/// otherwise ON on native Windows AMD and OFF on non-AMD or under Wine/Proton
/// (where `amdxc64.dll` is not used).
pub(crate) fn amd_windows_default(
    override_val: Option<bool>,
    is_amd: bool,
    on_wine: bool,
) -> bool {
    override_val.unwrap_or(is_amd && !on_wine)
}

#[inline]
fn cached_amd_windows_bool(
    cache: &OnceLock<Option<bool>>,
    xiaohu: &str,
    victory: &str,
) -> bool {
    let ovr = if crate::perf_flags::env_cache_fast() {
        *cache.get_or_init(|| parse_amd_bool_override(xiaohu, victory))
    } else {
        parse_amd_bool_override(xiaohu, victory)
    };
    amd_windows_default(
        ovr,
        xiaohu_shader::emit::host_is_amd(),
        crate::host::on_wine(),
    )
}

/// Whether pipeline worker threads are capped to at most 8 by default on
/// native Windows AMD (`amdxc64.dll` crashes more frequently under heavy
/// parallel compilation). Off by default under Wine/Proton (no `amdxc64.dll`).
/// Explicit `XIAOHU_PRELOAD_THREADS` / `VICTORY_PIPELINE_WORKERS_FORCE` still win.
/// Default: ON on Windows AMD, OFF on NVIDIA/Intel/Wine. Override: `XIAOHU_AMD_WORKER_CAP=0|1`.
pub(crate) fn amd_worker_cap() -> bool {
    static OVERRIDE: OnceLock<Option<bool>> = OnceLock::new();
    cached_amd_windows_bool(&OVERRIDE, "XIAOHU_AMD_WORKER_CAP", "VICTORY_AMD_WORKER_CAP")
}

/// Whether the vectored exception guard catches `amdxc64.dll` null-page access
/// violations on pipeline worker threads and quarantines crashing pipelines.
/// Default: ON on Windows AMD, OFF on NVIDIA/Intel/Wine. Override: `XIAOHU_AMD_COMPILER_GUARD=0|1`.
pub(crate) fn amd_compiler_guard() -> bool {
    static OVERRIDE: OnceLock<Option<bool>> = OnceLock::new();
    cached_amd_windows_bool(
        &OVERRIDE,
        "XIAOHU_AMD_COMPILER_GUARD",
        "VICTORY_AMD_COMPILER_GUARD",
    )
}

/// Whether a title thread that needs a pipeline AMD's compiler has not seen
/// leaves it to a worker, where [`amd_compiler_guard`] catches a crash in it.
/// Asked only once that guard is in place, so on no other maker's card.
/// `XIAOHU_AMD_GUARD_WAITS` (alias `VICTORY_AMD_GUARD_WAITS`), off until its
/// run on such a card: the waiting thread compiles, and a crash there ends the game.
pub(crate) fn amd_guard_waits() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_AMD_GUARD_WAITS", "VICTORY_AMD_GUARD_WAITS").unwrap_or(false)
    })
}

/// Whether stray sampler records found in CBV/SRV/UAV view heaps are replaced
/// with a null view instead of calling `CreateSampler` into a view heap.
/// Default: ON on all GPUs (w22 port). Override: `XIAOHU_AMD_SAMPLER_GUARD=0|1`.
pub(crate) fn amd_sampler_guard() -> bool {
    static OVERRIDE: OnceLock<Option<bool>> = OnceLock::new();
    cached_amd_bool(
        &OVERRIDE,
        "XIAOHU_AMD_SAMPLER_GUARD",
        "VICTORY_AMD_SAMPLER_GUARD",
        true,
    )
}

/// Whether `card_before`'s compare command list is submitted in its own
/// `ExecuteCommandLists` call (avoids COPY_DEST -> root SRV state hazard on
/// AMD RDNA 2). Default: ON on AMD, OFF on NVIDIA/Intel.
/// Override: `XIAOHU_AMD_COMPARE_SPLIT=0|1`.
pub(crate) fn amd_compare_split() -> bool {
    static OVERRIDE: OnceLock<Option<bool>> = OnceLock::new();
    cached_amd_bool(
        &OVERRIDE,
        "XIAOHU_AMD_COMPARE_SPLIT",
        "VICTORY_AMD_COMPARE_SPLIT",
        xiaohu_shader::emit::host_is_amd(),
    )
}

/// Logs the effective state of every AMD workaround switch on startup so run
/// logs and crash reports always show which fixes were active.
pub(crate) fn log_amd_switches(is_amd: bool, device_id: u32) {
    let amd_gen = if is_amd {
        generation(device_id).map_or("unknown", AmdGen::label)
    } else {
        "non-amd"
    };
    let nlq = match xiaohu_shader::emit::amd_no_live_quads_key() {
        None => "0".to_string(),
        Some(ref s) if s == "all" => "all".to_string(),
        Some(_) => "1".to_string(),
    };
    let glass_keep = xiaohu_core::config::amd_glass_prepass();
    let leave_out = crate::pipeline::amd_leave_out_summary();
    tracing::info!(
        is_amd,
        device_id = format_args!("{device_id:#06x}"),
        amd_gen,
        integrated = is_amd && is_integrated(device_id),
        heap_index_split = u8::from(xiaohu_shader::emit::amd_heap_index_split()),
        heap_first_lane = u8::from(xiaohu_shader::emit::amd_heap_first_lane()),
        no_live_quads = %nlq,
        coherent_views = u8::from(xiaohu_shader::emit::amd_coherent_views()),
        bvh_fences = u8::from(xiaohu_shader::emit::amd_bvh_fences()),
        wave32_fallback = u8::from(xiaohu_shader::emit::amd_wave32_fallback()),
        wave32_lane_mask = u8::from(xiaohu_shader::emit::amd_wave32_lane_mask()),
        loop_exit = u8::from(xiaohu_shader::emit::amd_loop_exit()),
        join_edges = u8::from(xiaohu_shader::emit::amd_join_edges()),
        scalar_clamp = u8::from(xiaohu_shader::emit::amd_scalar_clamp()),
        rq_lane_guard = u8::from(xiaohu_shader::emit::amd_rq_lane_guard()),
        worker_cap = u8::from(amd_worker_cap()),
        compiler_guard = u8::from(amd_compiler_guard()),
        guard_waits = u8::from(amd_compiler_guard() && amd_guard_waits()),
        sampler_guard = u8::from(amd_sampler_guard()),
        compare_split = u8::from(amd_compare_split()),
        leave_out = %leave_out,
        glass_prepass = u8::from(glass_keep),
        "amd switches: effective settings"
    );
}

/// Compact summary of every `XIAOHU_AMD_*` workaround switch currently in force
/// (`"none"` when all are off; otherwise comma-separated `name=value` pairs).
pub(crate) fn active_amd_switches_summary() -> String {
    let mut active: Vec<String> = Vec::new();
    let bools = [
        ("heap_index_split", xiaohu_shader::emit::amd_heap_index_split()),
        ("heap_first_lane", xiaohu_shader::emit::amd_heap_first_lane()),
        ("coherent_views", xiaohu_shader::emit::amd_coherent_views()),
        ("bvh_fences", xiaohu_shader::emit::amd_bvh_fences()),
        ("wave32_fallback", xiaohu_shader::emit::amd_wave32_fallback()),
        ("wave32_lane_mask", xiaohu_shader::emit::amd_wave32_lane_mask()),
        ("loop_exit", xiaohu_shader::emit::amd_loop_exit()),
        ("join_edges", xiaohu_shader::emit::amd_join_edges()),
        ("scalar_clamp", xiaohu_shader::emit::amd_scalar_clamp()),
        ("rq_lane_guard", xiaohu_shader::emit::amd_rq_lane_guard()),
        ("worker_cap", amd_worker_cap()),
        ("compiler_guard", amd_compiler_guard()),
        ("sampler_guard", amd_sampler_guard()),
        ("compare_split", amd_compare_split()),
    ];
    for (name, on) in bools {
        if on {
            active.push(format!("{name}=1"));
        }
    }
    if let Some(nlq) = xiaohu_shader::emit::amd_no_live_quads_key() {
        let label = if nlq == "all" { "all" } else { "1" };
        active.push(format!("no_live_quads={label}"));
    }
    let leave_out = crate::pipeline::amd_leave_out_summary();
    if leave_out != "0" {
        active.push(format!("leave_out={leave_out}"));
    }
    if active.is_empty() {
        "none".to_owned()
    } else {
        active.join(",")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generation_matches_known_amd_device_ids() {
        assert_eq!(generation(0x7550), Some(AmdGen::Rdna4)); // RX 9070 / 9070 XT
        assert_eq!(generation(0x7590), Some(AmdGen::Rdna4)); // RX 9060 XT
        assert_eq!(generation(0x744c), Some(AmdGen::Rdna3)); // RX 7900 XTX
        assert_eq!(generation(0x747e), Some(AmdGen::Rdna3)); // RX 7800 XT
        assert_eq!(generation(0x73bf), Some(AmdGen::Rdna2)); // RX 6800 XT / 6900 XT
        assert_eq!(generation(0x73df), Some(AmdGen::Rdna2)); // RX 6700 XT / 6750 XT
        assert_eq!(generation(0x731f), Some(AmdGen::Rdna1)); // RX 5700 XT
        assert_eq!(generation(0x73f0), Some(AmdGen::Rdna3)); // RX 7600M XT, among the RX 6000's numbers
        for id in [0x13c0, 0x1435, 0x1506, 0x163f, 0x164d, 0x164e, 0x1681] {
            assert_eq!(generation(id), Some(AmdGen::Rdna2), "{id:#x}");
            assert!(is_integrated(id), "{id:#x}");
        }
        for id in [0x1114, 0x150e, 0x1586, 0x15bf, 0x15c8, 0x164f, 0x1900, 0x1901, 0x1902] {
            assert_eq!(generation(id), Some(AmdGen::Rdna3), "{id:#x}");
            assert!(is_integrated(id), "{id:#x}");
        }
        assert!(!is_integrated(0x73f0) && !is_integrated(0x744c));
        assert_eq!(generation(0x73ef), Some(AmdGen::Rdna2));
        assert_eq!(generation(0x73f1), Some(AmdGen::Rdna2));
        assert_eq!(generation(0x1638), None); // integrated, before RDNA
        assert_eq!(generation(0x2786), None); // NVIDIA
    }

    #[test]
    fn the_rdna2_rule_holds_for_that_generation_alone() {
        // RX 6600, 6650 XT, 6700 XT, 6900 XT, 6500 XT, and all integrated RDNA 2 chips
        for id in [0x73ff, 0x73ef, 0x73df, 0x73bf, 0x743f, 0x13c0, 0x1435, 0x1506, 0x163f, 0x164d, 0x164e, 0x1681] {
            assert!(windows_rdna2_for(true, id, false), "{id:#x}");
            assert!(!windows_rdna2_for(true, id, true), "{id:#x} under Wine");
            assert!(!windows_rdna2_for(false, id, false), "{id:#x} of another maker");
        }
        // RX 5700 XT, 7600, 7600M XT, 7800 XT, 780M, Phoenix, Krackan 2, 9060 XT, unknown
        for id in [0x731f, 0x7480, 0x73f0, 0x747e, 0x15bf, 0x164f, 0x1902, 0x7590, 0] {
            assert!(!windows_rdna2_for(true, id, false), "{id:#x}");
        }
    }

    #[test]
    fn the_steam_decks_are_two_built_in_chips() {
        for id in [0x163f, 0x1435] {
            assert!(is_steam_deck(0x1002, id) && is_integrated(id), "{id:#x}");
            assert!(!is_steam_deck(0x10de, id), "{id:#x} of another maker");
        }
        // 680M, 780M, 8060S, RX 6600
        for id in [0x1681, 0x15bf, 0x1586, 0x73ff, 0] {
            assert!(!is_steam_deck(0x1002, id), "{id:#x}");
        }
    }

    #[test]
    fn amd_windows_workarounds_stay_off_under_wine_unless_forced() {
        assert!(amd_windows_default(None, true, false));
        assert!(!amd_windows_default(None, true, true));
        assert!(!amd_windows_default(None, false, false));
        assert!(amd_windows_default(Some(true), true, true));
        assert!(amd_windows_default(Some(true), false, false));
        assert!(!amd_windows_default(Some(false), true, false));
    }

    #[test]
    fn cpuj_env_cache_matches_uncached_and_microbench() {
        assert_eq!(
            amd_compare_split(),
            parse_amd_bool(
                "XIAOHU_AMD_COMPARE_SPLIT",
                "VICTORY_AMD_COMPARE_SPLIT",
                xiaohu_shader::emit::host_is_amd(),
            )
        );
        assert_eq!(
            amd_sampler_guard(),
            parse_amd_bool("XIAOHU_AMD_SAMPLER_GUARD", "VICTORY_AMD_SAMPLER_GUARD", true)
        );

        const N: usize = 20_000;
        let t0 = std::time::Instant::now();
        let mut acc = 0usize;
        for _ in 0..N {
            acc += usize::from(std::hint::black_box(parse_amd_bool(
                "XIAOHU_AMD_COMPARE_SPLIT",
                "VICTORY_AMD_COMPARE_SPLIT",
                false,
            )));
        }
        let uncached_ns = t0.elapsed().as_nanos() as f64 / N as f64;

        let t1 = std::time::Instant::now();
        for _ in 0..N {
            acc += usize::from(std::hint::black_box(amd_compare_split()));
        }
        let cached_ns = t1.elapsed().as_nanos() as f64 / N as f64;

        let t2 = std::time::Instant::now();
        for _ in 0..N {
            acc += usize::from(std::hint::black_box(crate::mfg::enabled()));
        }
        let mfg_cached_ns = t2.elapsed().as_nanos() as f64 / N as f64;

        eprintln!(
            "CPUJ_BENCH env_cache_fast: parse_amd_bool={uncached_ns:.1} ns/call -> amd_compare_split={cached_ns:.2} ns/call ({:.1}x), mfg_enabled={mfg_cached_ns:.2} ns/call (acc={acc})",
            uncached_ns / cached_ns.max(0.01)
        );
    }
}
