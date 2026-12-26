//! The DXGI side of the device: one adapter with one output, reached from
//! the device by interface query. Tables follow the PC interfaces' order
//! (IUnknown, the object methods, then each interface's methods).
//!
//! Also provides host-side DXGI helpers for Xiaohu:
//! - Atomic dual-GPU laptop discrete GPU selection (`DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE`,
//!   partitioning discrete GPUs over hybrid iGPUs, honoring `VICTORY_ADAPTER` / `XIAOHU_ADAPTER`).
//! - 8 GB / 10 GB VRAM adapter tier detection (`VramTier`).
//! - Window title branding (`Xiaohu`) and caption formatting.
//! - Clean `Present`-loss handling (`DXGI_ERROR_DEVICE_REMOVED` / `DEVICE_HUNG` /
//!   `DEVICE_RESET` / `DRIVER_INTERNAL_ERROR`) and tearing override (`VICTORY_TEARING=0` /
//!   `XIAOHU_TEARING=0`) with automatic refusal fallback.
//! - Real foreground-window / focus-pause tracking (`focus`).
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_FEATURE_PRESENT_ALLOW_TEARING,
    DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE, DXGI_PRESENT, DXGI_PRESENT_ALLOW_TEARING,
    DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING, IDXGIAdapter1, IDXGIFactory1,
    IDXGIFactory2, IDXGIFactory5, IDXGIFactory6, IDXGISwapChain3,
};
use windows::core::{Interface, PCWSTR, w};

use crate::object::{
    self, ADAPTER, DXGI_DEVICE, E_INVALIDARG, FACTORY, HRESULT, Iid, MORE_DATA, NOT_FOUND, OUTPUT,
    Object, S_OK, Table, This, guid,
};

/// The DXGI device interfaces, base first (as on PC).
pub(crate) const DEVICE_IIDS: [Iid; 3] = [
    guid(
        0x54ec77fa,
        0x1377,
        0x44e6,
        [0x8c, 0x32, 0x88, 0xfd, 0x5f, 0x44, 0xc8, 0x4c],
    ),
    guid(
        0x77db970f,
        0x6276,
        0x48ba,
        [0xba, 0x28, 0x07, 0x01, 0x43, 0xb4, 0x39, 0x2c],
    ),
    guid(
        0x05008617,
        0xfbfd,
        0x4051,
        [0xa7, 0x90, 0x14, 0x48, 0x84, 0xb4, 0xf6, 0xa9],
    ),
];
const ADAPTER_IIDS: [Iid; 3] = [
    guid(
        0x2411e7e1,
        0x12ac,
        0x4ccf,
        [0xbd, 0x14, 0x97, 0x98, 0xe8, 0x53, 0x4d, 0xc0],
    ),
    guid(
        0x29038f61,
        0x3839,
        0x4626,
        [0x91, 0xfd, 0x08, 0x68, 0x79, 0x01, 0x1a, 0x05],
    ),
    guid(
        0x0aa1ae0a,
        0xfa0e,
        0x4b84,
        [0x86, 0x44, 0xe0, 0x5f, 0xf8, 0xe5, 0xac, 0xb5],
    ),
];
const FACTORY_IIDS: [Iid; 3] = [
    guid(
        0x7b7166ec,
        0x21c7,
        0x44ae,
        [0xb2, 0x1a, 0xc9, 0xae, 0x32, 0x1a, 0xe3, 0x69],
    ),
    guid(
        0x770aae78,
        0xf26f,
        0x4dba,
        [0xa8, 0x29, 0x25, 0x3c, 0x83, 0xd1, 0xb3, 0x87],
    ),
    guid(
        0x50c83a1c,
        0xe072,
        0x4c48,
        [0x87, 0xb0, 0x36, 0x30, 0xfa, 0x36, 0xa6, 0xd0],
    ),
];
const OUTPUT_IIDS: [Iid; 1] = [guid(
    0xae02eedb,
    0xc735,
    0x4690,
    [0x8d, 0x52, 0x5a, 0x8d, 0xc2, 0x02, 0x13, 0xaa],
)];

static DEVICE: Object = Object::new(&DEVICE_FUNCTIONS);
static ADAPTER_OBJECT: Object = Object::new(&ADAPTER_FUNCTIONS);
static FACTORY_OBJECT: Object = Object::new(&FACTORY_FUNCTIONS);
static OUTPUT_OBJECT: Object = Object::new(&OUTPUT_FUNCTIONS);

pub(crate) fn device() -> This {
    &DEVICE
}

/// `found` if `iid` is one of `known`.
fn query(kind: usize, iid: *const Iid, known: &[Iid], found: This, out: *mut This) -> HRESULT {
    object::answer(kind, iid, object::is(iid, known).then_some(found), out)
}

fn enumeration_not_found(out: *mut This) -> HRESULT {
    if !out.is_null() {
        // SAFETY: the caller supplies a writable output slot when non-null.
        unsafe { out.write(std::ptr::null()) };
    }
    NOT_FOUND
}

/// The DXGI device also answers for the D3D12 device.
extern "system" fn device_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    if crate::device::is_device(iid) {
        return object::answer(DXGI_DEVICE, iid, Some(crate::device::device()), out);
    }
    query(DXGI_DEVICE, iid, &DEVICE_IIDS, this, out)
}
extern "system" fn device_parent(_: This, iid: *const Iid, out: *mut This) -> HRESULT {
    query(DXGI_DEVICE, iid, &ADAPTER_IIDS, &ADAPTER_OBJECT, out)
}
extern "system" fn device_adapter(_: This, out: *mut This) -> HRESULT {
    object::answer(DXGI_DEVICE, &ADAPTER_IIDS[0], Some(&ADAPTER_OBJECT), out)
}

extern "system" fn adapter_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    query(ADAPTER, iid, &ADAPTER_IIDS, this, out)
}
extern "system" fn adapter_parent(_: This, iid: *const Iid, out: *mut This) -> HRESULT {
    query(ADAPTER, iid, &FACTORY_IIDS, &FACTORY_OBJECT, out)
}
extern "system" fn adapter_outputs(_: This, index: u32, out: *mut This) -> HRESULT {
    if index != 0 {
        return enumeration_not_found(out);
    }
    object::answer(ADAPTER, &OUTPUT_IIDS[0], Some(&OUTPUT_OBJECT), out)
}

#[repr(C)]
struct AdapterDescription {
    name: [u16; 128],
    vendor: u32,
    device: u32,
    subsystem: u32,
    revision: u32,
    dedicated_video_memory: usize,
    dedicated_system_memory: usize,
    shared_system_memory: usize,
    luid: [u32; 2],
}
const _: () = assert!(size_of::<AdapterDescription>() == 0x130);

const AMD: u32 = 0x1002;

extern "system" fn adapter_description(_: This, out: *mut AdapterDescription) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    let mut name = [0; 128];
    for (slot, unit) in name.iter_mut().zip("Xiaohu console GPU".encode_utf16()) {
        *slot = unit;
    }
    // shortcut: memory sizes are the title's split (GPU-optimal, standard),
    // not measured; revisit once memory is emulated.
    let (gpu_optimal, standard) = crate::console::current().title_memory();
    let description = AdapterDescription {
        name,
        vendor: AMD,
        device: 0,
        subsystem: 0,
        revision: 0,
        dedicated_video_memory: gpu_optimal,
        dedicated_system_memory: 0,
        shared_system_memory: standard,
        luid: [1, 0],
    };
    // SAFETY: checked non-null; the title passes room for the description.
    unsafe { out.write(description) };
    S_OK
}

extern "system" fn factory_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    query(FACTORY, iid, &FACTORY_IIDS, this, out)
}
extern "system" fn factory_adapters(_: This, index: u32, out: *mut This) -> HRESULT {
    if index != 0 {
        return enumeration_not_found(out);
    }
    object::answer(FACTORY, &ADAPTER_IIDS[0], Some(&ADAPTER_OBJECT), out)
}

extern "system" fn output_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    query(OUTPUT, iid, &OUTPUT_IIDS, this, out)
}
extern "system" fn output_parent(_: This, iid: *const Iid, out: *mut This) -> HRESULT {
    query(OUTPUT, iid, &ADAPTER_IIDS, &ADAPTER_OBJECT, out)
}

/// IUnknown 3, object 4, device 5 + 2 + 3.
static DEVICE_FUNCTIONS: Table<32> = {
    let mut f = object::missing_table::<DXGI_DEVICE, 32>();
    f[0] = device_query as *const ();
    f[6] = device_parent as *const (); // 0x30
    f[7] = device_adapter as *const (); // 0x38
    Table(f)
};

/// IUnknown 3, object 4, adapter 3 + 1 + 1.
static ADAPTER_FUNCTIONS: Table<24> = {
    let mut f = object::missing_table::<ADAPTER, 24>();
    f[0] = adapter_query as *const ();
    f[6] = adapter_parent as *const (); // 0x30
    f[7] = adapter_outputs as *const (); // 0x38
    f[8] = adapter_description as *const (); // 0x40
    Table(f)
};

/// IUnknown 3, object 4, factory 5 + 2 + 11.
static FACTORY_FUNCTIONS: Table<32> = {
    let mut f = object::missing_table::<FACTORY, 32>();
    f[0] = factory_query as *const ();
    f[7] = factory_adapters as *const (); // 0x38
    f[12] = factory_adapters as *const (); // 0x60, the same for version 1
    Table(f)
};

/// A display mode as the console lists it: size, refresh rate (numerator,
/// denominator), format, scanline order, scaling, flags.
#[repr(C)]
struct Mode {
    width: u32,
    height: u32,
    refresh: [u32; 2],
    format: u32,
    scanlines: u32,
    scaling: u32,
    flags: u32,
}
const _: () = assert!(size_of::<Mode>() == 32);

/// Parses `XIAOHU_DISPLAY_SIZE` / `VICTORY_DISPLAY_SIZE` (`<W>x<H>` within
/// `640..=7680` x `360..=4320`), defaulting to `3840x2160`.
fn resolve_display_size(primary: Option<&str>, alias: Option<&str>) -> (u32, u32) {
    let parse_one = |v: &str| {
        let (w, h) = v.trim().split_once(['x', 'X'])?;
        let w = w.trim().parse::<u32>().ok()?;
        let h = h.trim().parse::<u32>().ok()?;
        ((640..=7680).contains(&w) && (360..=4320).contains(&h)).then_some((w, h))
    };
    let raw = primary
        .filter(|v| !v.trim().is_empty())
        .or_else(|| alias.filter(|v| !v.trim().is_empty()));
    raw.and_then(parse_one).unwrap_or((3840, 2160))
}

/// The size of the display the console reports: the verified native output if
/// set, else `XIAOHU_DISPLAY_SIZE=WxH` (or `VICTORY_DISPLAY_SIZE=WxH`) if set
/// (as a console reports the television it is plugged into: a Series X on a
/// 1080p set lists a 1080p mode), else 3840x2160.
fn display_size() -> (u32, u32) {
    if let Some(native) = xiaohu_core::NATIVE_OUTPUT.get().copied() {
        static LOGGED: std::sync::Once = std::sync::Once::new();
        LOGGED.call_once(|| {
            tracing::info!(width = native.0, height = native.1, "display: the mode reported to the title");
        });
        return native;
    }
    static SIZE: OnceLock<(u32, u32)> = OnceLock::new();
    *SIZE.get_or_init(|| {
        let primary = std::env::var("XIAOHU_DISPLAY_SIZE").ok();
        let alias = std::env::var("VICTORY_DISPLAY_SIZE").ok();
        let size = resolve_display_size(primary.as_deref(), alias.as_deref());
        tracing::info!(width = size.0, height = size.1, "display: the mode reported to the title");
        size
    })
}

/// The refresh rates the mode list offers: 60 Hz, and with
/// `XIAOHU_DISPLAY_REFRESH=<hz>` / `VICTORY_DISPLAY_REFRESH=<hz>` (61..=240, e.g. 120)
/// that rate too, as a console on a television with a faster mode lists it.
/// The title looks for a 120 Hz mode to allow 120 Hz frame intervals.
fn refresh_rates() -> &'static [u32] {
    static RATES: OnceLock<Vec<u32>> = OnceLock::new();
    RATES.get_or_init(|| {
        let mut rates = vec![60];
        if let Some(hz) = std::env::var("XIAOHU_DISPLAY_REFRESH")
            .or_else(|_| std::env::var("VICTORY_DISPLAY_REFRESH"))
            .ok()
            .and_then(|v| v.trim().parse::<u32>().ok())
        {
            if (61..=240).contains(&hz) {
                rates.push(hz);
            } else {
                tracing::warn!(hz, "VICTORY_DISPLAY_REFRESH / XIAOHU_DISPLAY_REFRESH outside 61..=240: ignored");
            }
        }
        tracing::info!(?rates, "display refresh rates reported to the title");
        rates
    })
}

/// The console's mode list: the display size at each rate of [`refresh_rates`]
/// (by default one 4K mode at 60 Hz, or the native mode selected at startup).
extern "system" fn modes(
    _: This,
    _format: u32,
    _flags: u32,
    count: *mut u32,
    out: *mut Mode,
) -> HRESULT {
    // SAFETY: the title passes its count (null is tolerated).
    let Some(count) = (unsafe { count.as_mut() }) else {
        return E_INVALIDARG;
    };
    let rates = refresh_rates();
    let n = rates.len() as u32;
    if out.is_null() {
        *count = n;
        return S_OK;
    }
    // As DXGI: what fits is written; a short buffer says so and keeps its count.
    let fits = (*count).min(n) as usize;
    let (width, height) = display_size();
    for (i, &hz) in rates.iter().take(fits).enumerate() {
        let mode = Mode {
            width,
            height,
            refresh: [hz, 1],
            format: 0,
            scanlines: 1, // progressive
            scaling: 0,
            flags: 0,
        };
        // SAFETY: checked non-null; `i` < the title's `count`.
        unsafe { out.add(i).write(mode) };
    }
    if *count < n {
        return MORE_DATA;
    }
    *count = n;
    S_OK
}

/// IUnknown 3, object 4, output 15 (12 as on PC, then 3 console ones).
static OUTPUT_FUNCTIONS: Table<32> = {
    let mut f = object::missing_table::<OUTPUT, 32>();
    f[0] = output_query as *const ();
    f[6] = output_parent as *const (); // 0x30
    f[21] = modes as *const (); // 0xa8
    Table(f)
};

// ============================================================================
// Host-side DXGI: Dual-GPU laptop dGPU selection, VRAM tier, branding,
// Present-loss recovery, tearing control, and foreground-focus tracking.
// ============================================================================

/// Win32 window class name for the Xiaohu host window.
pub const WINDOW_CLASS_WIDE: PCWSTR = w!("Xiaohu");

/// Default Xiaohu window title (UTF-8), derived from `xiaohu_core::VERSION`.
pub fn window_title() -> &'static str {
    xiaohu_core::version::brand()
}

/// Default Xiaohu window title (null-terminated UTF-16), derived from `xiaohu_core::VERSION`.
pub fn window_title_wide() -> PCWSTR {
    static WIDE: OnceLock<Vec<u16>> = OnceLock::new();
    let buf = WIDE.get_or_init(|| {
        let mut wide: Vec<u16> = window_title().encode_utf16().collect();
        wide.push(0);
        wide
    });
    PCWSTR(buf.as_ptr())
}

/// Formats the window caption cleanly branded with the Xiaohu version.
///
/// Replaces any empty or bare `"xiaohu"` base title with [`window_title()`] so
/// the game window always presents clean Xiaohu branding.
pub fn format_window_caption(
    base_title: &str,
    fps: f64,
    ms: f64,
    draws: f64,
    fg_shown_fps: Option<f64>,
    fg_why: Option<&str>,
) -> String {
    let base = base_title.trim();
    let brand = window_title();
    let prefix = if base.is_empty() || base.eq_ignore_ascii_case("xiaohu") {
        brand
    } else {
        base
    };
    match fg_shown_fps {
        Some(shown) => {
            let why = fg_why.unwrap_or("");
            format!(
                "{prefix} | {brand} {fps:.0} fps (shown {shown:.0} fps{why}) {ms:.1} ms/frame {draws:.0} draws/frame"
            )
        }
        None => format!("{prefix} | {brand} {fps:.0} fps {ms:.1} ms/frame {draws:.0} draws/frame"),
    }
}

/// Dedicated VRAM threshold from which an adapter is treated as discrete if not
/// matched by a known integrated/virtual name.
const CARD_MEMORY: u64 = 2 << 30;

/// One candidate hardware adapter seen during DXGI enumeration.
#[derive(Clone, Debug)]
pub struct AdapterCandidate<A> {
    pub adapter: A,
    pub name: String,
    pub dedicated_bytes: u64,
    pub has_monitor: bool,
    pub luid: LUID,
    pub high_perf_rank: usize,
}

/// One atomically resolved adapter record: name, VRAM, LUID, and handle all
/// belong to the exact same adapter.
#[derive(Clone, Debug)]
pub struct SelectedAdapter<A> {
    pub adapter: A,
    pub name: String,
    pub dedicated_bytes: u64,
    pub luid: LUID,
}

/// Metadata for the active selected host GPU adapter (Send + Sync, no COM handle).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectedAdapterInfo {
    pub name: String,
    pub dedicated_bytes: u64,
    pub luid_low: u32,
    pub luid_high: i32,
    pub tier: VramTier,
}

impl SelectedAdapterInfo {
    pub fn from_parts(name: String, dedicated_bytes: u64, luid: LUID) -> Self {
        Self::from_parts_with_sim(name, dedicated_bytes, luid, simulated_vram_mb())
    }

    pub fn from_parts_with_sim(
        name: String,
        dedicated_bytes: u64,
        luid: LUID,
        sim_vram_mb: Option<u64>,
    ) -> Self {
        let effective_bytes = cap_dedicated_bytes_with(dedicated_bytes, sim_vram_mb);
        let tier = VramTier::from_dedicated_bytes(effective_bytes);
        Self {
            name,
            dedicated_bytes: effective_bytes,
            luid_low: luid.LowPart,
            luid_high: luid.HighPart,
            tier,
        }
    }

    pub fn dedicated_mb(&self) -> u64 {
        self.dedicated_bytes >> 20
    }
}

/// Dedicated VRAM tier classification for adapter-aware defaults (e.g. 8 GB / 10 GB
/// guardrails and frame-generation multiplier caps).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum VramTier {
    /// <= 8.5 GiB dedicated VRAM (6 GB / 8 GB cards; 2x FG cap, tight residency).
    Tight8Gb,
    /// > 8.5 GiB and <= 10.5 GiB dedicated VRAM (e.g. RTX 3080 10 GB).
    Mid10Gb,
    /// > 10.5 GiB and <= 12.5 GiB dedicated VRAM (12 GB cards).
    Standard12Gb,
    /// > 12.5 GiB and <= 17 GiB dedicated VRAM (16 GB cards).
    High16Gb,
    /// > 17 GiB dedicated VRAM (20 GB / 24 GB / 32 GB+ cards).
    Ultra24GbPlus,
}

/// Upper dedicated-VRAM thresholds in MiB for each tier.
pub const TIER_8GB_MAX_MB: u64 = 8_704; // 8.5 GiB
pub const TIER_10GB_MAX_MB: u64 = 10_752; // 10.5 GiB
pub const TIER_12GB_MAX_MB: u64 = 12_800; // 12.5 GiB
pub const TIER_16GB_MAX_MB: u64 = 17_408; // 17.0 GiB

impl VramTier {
    /// Classifies an adapter's dedicated video memory in bytes into a [`VramTier`].
    pub const fn from_dedicated_bytes(bytes: u64) -> Self {
        Self::from_dedicated_mb(bytes >> 20)
    }

    /// Classifies an adapter's dedicated video memory in MiB into a [`VramTier`].
    pub const fn from_dedicated_mb(mb: u64) -> Self {
        if mb <= TIER_8GB_MAX_MB {
            Self::Tight8Gb
        } else if mb <= TIER_10GB_MAX_MB {
            Self::Mid10Gb
        } else if mb <= TIER_12GB_MAX_MB {
            Self::Standard12Gb
        } else if mb <= TIER_16GB_MAX_MB {
            Self::High16Gb
        } else {
            Self::Ultra24GbPlus
        }
    }

    /// True for 8 GB-class (and smaller) cards (<= 8.5 GiB dedicated VRAM).
    pub const fn is_8gb_class(self) -> bool {
        matches!(self, Self::Tight8Gb)
    }

    /// True for cards under 10 GB dedicated VRAM (8 GB-class cards where the
    /// 8 GB profile turns on automatically).
    pub const fn is_under_10gb(self) -> bool {
        matches!(self, Self::Tight8Gb)
    }

    /// True for 8 GB and 10 GB cards (<= 10.5 GiB dedicated VRAM).
    pub const fn is_10gb_or_under(self) -> bool {
        matches!(self, Self::Tight8Gb | Self::Mid10Gb)
    }

    /// Recommended maximum frame-generation multiplier for this VRAM tier
    /// (8 GB / 10 GB cap at 2x; 12 GB+ allow up to 4x).
    pub const fn recommended_fg_cap(self) -> u32 {
        match self {
            Self::Tight8Gb | Self::Mid10Gb => 2,
            Self::Standard12Gb | Self::High16Gb | Self::Ultra24GbPlus => 4,
        }
    }

    /// Short human-readable label for logs and reports.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Tight8Gb => "8GB",
            Self::Mid10Gb => "10GB",
            Self::Standard12Gb => "12GB",
            Self::High16Gb => "16GB",
            Self::Ultra24GbPlus => "24GB+",
        }
    }
}

/// Minimum accepted value (in MiB) for `XIAOHU_SIMULATE_VRAM_MB` /
/// `VICTORY_SIMULATE_VRAM_MB` so accidental boolean values like `1` are
/// ignored with a warning rather than simulating a 1 MiB card.
pub const SIMULATE_VRAM_MIN_MB: u64 = 1_024;

/// Maximum accepted value (in MiB) for `XIAOHU_SIMULATE_VRAM_MB` /
/// `VICTORY_SIMULATE_VRAM_MB`.
pub const SIMULATE_VRAM_MAX_MB: u64 = 1_048_576;

/// Fraction of dedicated VRAM exposed as Windows WDDM DXGI local budget
/// (~84%: e.g. 6,144 MiB -> 5,160 MiB, matching a real 6 GB card's ~5,152 MiB
/// WDDM budget; 8,192 MiB -> 6,881 MiB; 10,240 MiB -> 8,601 MiB).
pub const SIMULATE_DXGI_BUDGET_NUM: u64 = 84;
pub const SIMULATE_DXGI_BUDGET_DEN: u64 = 100;

#[derive(Debug, Clone, PartialEq, Eq)]
struct SimulateVramState {
    vram_mb: Option<u64>,
    invalid: Option<(&'static str, String)>,
}

/// Pure parser for `XIAOHU_SIMULATE_VRAM_MB` (primary) and
/// `VICTORY_SIMULATE_VRAM_MB` (alias).
///
/// Unset, empty, `0`, `off`, `false`, `no`, or `default` leaves simulation off.
/// Integers in `SIMULATE_VRAM_MIN_MB..=SIMULATE_VRAM_MAX_MB` enable simulation
/// at that MiB ceiling; anything else leaves simulation off and records the
/// rejected raw value for a single startup warning.
pub fn parse_simulate_vram_mb(
    primary: Option<&str>,
    alias: Option<&str>,
) -> (Option<u64>, Option<(&'static str, String)>) {
    let chosen = primary
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| ("XIAOHU_SIMULATE_VRAM_MB", s))
        .or_else(|| {
            alias
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| ("VICTORY_SIMULATE_VRAM_MB", s))
        });
    let Some((name, raw)) = chosen else {
        return (None, None);
    };
    if raw == "0"
        || raw.eq_ignore_ascii_case("off")
        || raw.eq_ignore_ascii_case("false")
        || raw.eq_ignore_ascii_case("no")
        || raw.eq_ignore_ascii_case("default")
    {
        return (None, None);
    }
    match raw.parse::<u64>() {
        Ok(mb) if (SIMULATE_VRAM_MIN_MB..=SIMULATE_VRAM_MAX_MB).contains(&mb) => (Some(mb), None),
        _ => (None, Some((name, raw.to_owned()))),
    }
}

/// Simulated Windows WDDM DXGI local budget (in MiB) corresponding to a card
/// with `sim_vram_mb` MiB of dedicated VRAM (`84%`).
pub const fn simulated_dxgi_budget_mb_for(sim_vram_mb: u64) -> u64 {
    sim_vram_mb.saturating_mul(SIMULATE_DXGI_BUDGET_NUM) / SIMULATE_DXGI_BUDGET_DEN
}

/// Caps `real_bytes` of dedicated VRAM by `sim_vram_mb` (only ever lowers a
/// non-zero reading; never invents VRAM when `real_bytes == 0`).
pub const fn cap_dedicated_bytes_with(real_bytes: u64, sim_vram_mb: Option<u64>) -> u64 {
    match sim_vram_mb {
        Some(mb) if real_bytes > 0 => {
            let cap = mb.saturating_mul(1 << 20);
            if cap < real_bytes { cap } else { real_bytes }
        }
        _ => real_bytes,
    }
}

/// Caps `real_mb` of dedicated VRAM in MiB by `sim_vram_mb`.
pub const fn cap_dedicated_mb_with(real_mb: u64, sim_vram_mb: Option<u64>) -> u64 {
    match sim_vram_mb {
        Some(mb) if real_mb > 0 => {
            if mb < real_mb { mb } else { real_mb }
        }
        _ => real_mb,
    }
}

/// Caps `real_budget_bytes` (DXGI `LOCAL` budget) by the simulated card's
/// WDDM budget (`simulated_dxgi_budget_mb_for(sim_vram_mb) << 20`).
pub const fn cap_dxgi_budget_bytes_with(real_budget_bytes: u64, sim_vram_mb: Option<u64>) -> u64 {
    match sim_vram_mb {
        Some(mb) if real_budget_bytes > 0 => {
            let cap = simulated_dxgi_budget_mb_for(mb).saturating_mul(1 << 20);
            if cap < real_budget_bytes { cap } else { real_budget_bytes }
        }
        _ => real_budget_bytes,
    }
}

static SIMULATE_VRAM_STATE: OnceLock<SimulateVramState> = OnceLock::new();

fn simulate_vram_state() -> &'static SimulateVramState {
    SIMULATE_VRAM_STATE.get_or_init(|| {
        let primary = std::env::var("XIAOHU_SIMULATE_VRAM_MB").ok();
        let alias = std::env::var("VICTORY_SIMULATE_VRAM_MB").ok();
        let (vram_mb, invalid) = parse_simulate_vram_mb(primary.as_deref(), alias.as_deref());
        SimulateVramState { vram_mb, invalid }
    })
}

/// Latched `XIAOHU_SIMULATE_VRAM_MB` / `VICTORY_SIMULATE_VRAM_MB` ceiling in
/// MiB (`None` when off). Safe to call before logging is initialized.
pub fn simulated_vram_mb() -> Option<u64> {
    simulate_vram_state().vram_mb
}

/// Latched simulated DXGI local budget cap in MiB (`None` when simulation is off).
pub fn simulated_dxgi_budget_mb() -> Option<u64> {
    simulated_vram_mb().map(simulated_dxgi_budget_mb_for)
}

/// Resolves `XIAOHU_SIMULATE_VRAM_MB` / `VICTORY_SIMULATE_VRAM_MB` once at
/// startup and logs its state once (including `simulated card <n> MiB` when on).
pub fn init_simulate_vram() {
    let state = simulate_vram_state();
    static LOGGED: std::sync::Once = std::sync::Once::new();
    LOGGED.call_once(|| {
        if let Some(mb) = state.vram_mb {
            let budget_mb = simulated_dxgi_budget_mb_for(mb);
            tracing::info!(
                simulated_vram_mb = mb,
                simulated_budget_mb = budget_mb,
                "simulated card {mb} MiB (XIAOHU_SIMULATE_VRAM_MB; DXGI budget cap {budget_mb} MiB)"
            );
        } else if let Some((var, ref bad)) = state.invalid {
            tracing::warn!(
                var,
                value = %bad,
                min_mb = SIMULATE_VRAM_MIN_MB,
                max_mb = SIMULATE_VRAM_MAX_MB,
                "invalid {var} (expected {SIMULATE_VRAM_MIN_MB}..={SIMULATE_VRAM_MAX_MB} MiB or 0/off): ignored"
            );
        } else {
            tracing::info!(on = false, "simulated card: off (XIAOHU_SIMULATE_VRAM_MB)");
        }
    });
}

/// Caps a physical dedicated-VRAM byte count by `XIAOHU_SIMULATE_VRAM_MB` when active.
pub fn cap_dedicated_bytes(real_bytes: u64) -> u64 {
    cap_dedicated_bytes_with(real_bytes, simulated_vram_mb())
}

/// Caps a physical dedicated-VRAM MiB count by `XIAOHU_SIMULATE_VRAM_MB` when active.
pub fn cap_dedicated_mb(real_mb: u64) -> u64 {
    cap_dedicated_mb_with(real_mb, simulated_vram_mb())
}

/// Caps a DXGI `LOCAL` budget byte count by the simulated card's WDDM budget when active.
pub fn cap_dxgi_budget_bytes(real_budget_bytes: u64) -> u64 {
    cap_dxgi_budget_bytes_with(real_budget_bytes, simulated_vram_mb())
}

/// Optional VRAM budget cap in MiB from `VICTORY_VRAM_BUDGET_MB` / `XIAOHU_VRAM_BUDGET_MB`
/// (values below 2048 MiB are ignored).
pub fn vram_budget_override_mb() -> Option<u64> {
    static OVERRIDE: OnceLock<Option<u64>> = OnceLock::new();
    *OVERRIDE.get_or_init(|| {
        let raw = std::env::var("XIAOHU_VRAM_BUDGET_MB")
            .or_else(|_| std::env::var("VICTORY_VRAM_BUDGET_MB"))
            .ok()?;
        let mb = raw.trim().parse::<u64>().ok()?;
        if mb < 2048 {
            tracing::warn!(mb, "VICTORY_VRAM_BUDGET_MB / XIAOHU_VRAM_BUDGET_MB below 2048 MiB: ignored");
            return None;
        }
        tracing::info!(mb, "VRAM budget cap overridden (VICTORY_VRAM_BUDGET_MB / XIAOHU_VRAM_BUDGET_MB)");
        Some(mb)
    })
}

/// Detects the selected host GPU's [`VramTier`] and dedicated VRAM in MiB
/// (respecting `XIAOHU_SIMULATE_VRAM_MB` and `VICTORY_VRAM_BUDGET_MB` /
/// `XIAOHU_VRAM_BUDGET_MB` when set to a lower cap).
pub fn detected_vram_tier() -> Option<(VramTier, u64)> {
    static TIER: OnceLock<Option<(VramTier, u64)>> = OnceLock::new();
    *TIER.get_or_init(|| {
        let (name, raw_mb) = selected_card()?;
        let sim_mb = cap_dedicated_mb(raw_mb);
        let effective_mb = vram_budget_override_mb().map_or(sim_mb, |cap| sim_mb.min(cap));
        let tier = VramTier::from_dedicated_mb(effective_mb);
        tracing::info!(
            adapter = %name,
            dedicated_mb = raw_mb,
            effective_mb,
            tier = tier.label(),
            fg_cap = tier.recommended_fg_cap(),
            "host adapter VRAM tier detected"
        );
        Some((tier, effective_mb))
    })
}

/// Returns true for virtual/software display adapters that must not beat a real GPU.
pub fn is_virtual_gpu(name: &str) -> bool {
    let u = name.to_ascii_uppercase();
    u.contains("MICROSOFT BASIC DISPLAY")
        || u.contains("MICROSOFT BASIC RENDER")
        || u.contains("VIRTUAL DISPLAY")
        || u.contains("PARSEC")
        || u.contains("CITRIX")
        || u.contains("VMWARE")
        || u.contains("REMOTE DISPLAY")
        || u.contains("IDDSAMPLE")
        || u.contains("RDPDD")
        || u.contains("META VIRTUAL")
        || u.contains("OCULUS VIRTUAL")
}

/// Returns true for known discrete GPU brands/families that must never be
/// classified as integrated.
fn is_known_discrete_name(upper: &str) -> bool {
    if upper.contains("NVIDIA")
        || upper.contains("GEFORCE")
        || upper.contains("QUADRO")
        || upper.contains("TITAN")
        || upper.contains("TESLA")
        || upper.contains("RADEON RX")
        || upper.contains("RADEON(TM) RX")
        || upper.contains("RADEON PRO")
        || upper.contains("RADEON(TM) PRO")
        || upper.contains("RADEON VII")
        || upper.contains("INSTINCT")
    {
        return true;
    }
    // Discrete Intel Arc:
    // - Arc Pro (e.g. "Intel(R) Arc(TM) Pro A40/A60M/B50/B60 Graphics")
    // - Arc Mobile (e.g. "Intel(R) Arc(TM) Mobile Graphics")
    // - Arc A-series / B-series desktop & mobile (e.g. "Arc(TM) A770", "Arc(TM) A770M",
    //   "Arc(TM) A370M", "Arc(TM) B580", "Arc(TM) B50").
    let mut search = upper;
    while let Some(at) = search.find("ARC") {
        let boundary_before = at == 0 || !search.as_bytes()[at - 1].is_ascii_alphanumeric();
        let after_arc = &search[at + 3..];
        let after_tm = after_arc.trim_start_matches("(TM)");
        let boundary_after = after_tm.is_empty() || after_tm.starts_with(char::is_whitespace);
        if boundary_before && boundary_after {
            let rest = after_tm.trim_start();
            let token = rest.split_whitespace().next().unwrap_or("");
            if matches!(token, "PRO" | "MOBILE") {
                return true;
            }
            if let Some(digits) = token.strip_prefix(['A', 'B']) {
                let digits = digits.strip_suffix('M').unwrap_or(digits);
                if (2..=3).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit()) {
                    return true;
                }
            }
        }
        search = after_arc;
    }
    false
}

/// Returns true for integrated GPUs (AMD Ryzen iGPUs such as Radeon 610M/780M/890M
/// or "AMD Radeon(TM) Graphics", Intel UHD/Iris/HD/integrated Arc Graphics) and
/// virtual display adapters.
pub fn is_integrated_gpu(name: &str) -> bool {
    if name.trim().is_empty() {
        return false;
    }
    if is_virtual_gpu(name) {
        return true;
    }
    let u = name.to_ascii_uppercase();
    if is_known_discrete_name(&u) {
        return false;
    }
    // A Steam Deck's chip: "AMD Custom GPU 0405" (the first) and "... 0932" (the OLED one), with
    // "(RADV VANGOGH)" behind it on Linux, and "AMD RADV VANGOGH" from an older driver there.
    if u.contains("VANGOGH") || u.contains("CUSTOM GPU 0405") || u.contains("CUSTOM GPU 0932") {
        return true;
    }
    // Plain AMD Ryzen desktop/laptop iGPU ("AMD Radeon(TM) Graphics" / "AMD Radeon Graphics").
    if u.starts_with("AMD RADEON(TM) GRAPHICS") || u.starts_with("AMD RADEON GRAPHICS") {
        return true;
    }
    // AMD integrated mobile/APU SKUs: Radeon(TM) 610M, 660M, 680M, 740M, 760M, 780M, 880M, 890M,
    // 8050S, 8060S, Vega 8 Graphics, etc. (discrete "Radeon RX ...M" already excluded above).
    if let Some(at) = u.find("RADEON") {
        let rest = u[at + 6..].trim_start_matches("(TM)").trim_start();
        if rest.starts_with("VEGA") && rest.contains("GRAPHICS") {
            return true;
        }
        if rest.starts_with("8050S") || rest.starts_with("8060S") {
            return true;
        }
        let token = rest.split_whitespace().next().unwrap_or("");
        if token.len() == 4
            && token.ends_with('M')
            && token[..3].bytes().all(|b| b.is_ascii_digit())
        {
            return true;
        }
    }
    // Intel integrated GPUs (UHD, Iris, HD, plain Intel Graphics, Core Ultra Arc Graphics / 130V / 140V / 130T / 140T).
    if u.contains("INTEL")
        && (u.contains("UHD GRAPHICS")
            || u.contains("IRIS")
            || u.contains("HD GRAPHICS")
            || u == "INTEL(R) GRAPHICS"
            || u == "INTEL GRAPHICS"
            || u.contains("ARC(TM) GRAPHICS")
            || u.contains("ARC GRAPHICS")
            || u.contains("130V")
            || u.contains("140V")
            || u.contains("130T")
            || u.contains("140T"))
    {
        return true;
    }
    false
}

fn is_discrete_candidate<A>(c: &AdapterCandidate<A>) -> bool {
    if is_integrated_gpu(&c.name) {
        return false;
    }
    c.dedicated_bytes >= CARD_MEMORY || is_known_discrete_name(&c.name.to_ascii_uppercase())
}

/// Optional adapter name substring override from `XIAOHU_ADAPTER` (preferred)
/// or `VICTORY_ADAPTER`.
pub fn adapter_override() -> Option<String> {
    std::env::var("XIAOHU_ADAPTER")
        .or_else(|_| std::env::var("VICTORY_ADAPTER"))
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

/// Pure, deterministic adapter ranking from an enumerated candidate list.
///
/// The first element matches [`select_adapter`]; subsequent elements provide
/// fallback hardware adapters in priority order when the preferred adapter
/// fails device creation or lacks required D3D12 features (e.g. Enhanced Barriers).
pub(crate) fn rank_adapters<A>(
    all: Vec<AdapterCandidate<A>>,
    named: Option<&str>,
) -> Vec<SelectedAdapter<A>> {
    fn sort_pool<A>(mut pool: Vec<AdapterCandidate<A>>) -> Vec<AdapterCandidate<A>> {
        // Multiple discrete GPUs (e.g. desktop RTX 5070 with monitor + RTX 5060 Ti without monitor):
        // keep the first monitor-attached >= 2 GiB card first so frames are not copied across PCIe.
        let monitor_winner = if pool.len() > 1 {
            pool.iter()
                .position(|c| c.has_monitor && c.dedicated_bytes >= CARD_MEMORY)
        } else {
            None
        };
        let mut ordered = Vec::with_capacity(pool.len());
        if let Some(pos) = monitor_winner {
            ordered.push(pool.remove(pos));
        }
        pool.sort_by(|a, b| {
            b.dedicated_bytes
                .cmp(&a.dedicated_bytes)
                .then_with(|| a.high_perf_rank.cmp(&b.high_perf_rank))
        });
        ordered.extend(pool);
        ordered
    }

    let to_selected = |c: AdapterCandidate<A>| SelectedAdapter {
        adapter: c.adapter,
        name: c.name,
        dedicated_bytes: c.dedicated_bytes,
        luid: c.luid,
    };

    let named = named
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_ascii_lowercase);
    let mut all = all;
    let mut out = Vec::with_capacity(all.len());
    if let Some(ref needle) = named
        && let Some(pos) = all
            .iter()
            .position(|c| c.name.to_ascii_lowercase().contains(needle.as_str()))
    {
        out.push(to_selected(all.remove(pos)));
    }

    let has_non_virtual = all.iter().any(|c| !is_virtual_gpu(&c.name));
    let hw: Vec<AdapterCandidate<A>> = if has_non_virtual {
        all.into_iter().filter(|c| !is_virtual_gpu(&c.name)).collect()
    } else {
        all
    };
    let (discrete, integrated): (Vec<_>, Vec<_>) = hw.into_iter().partition(is_discrete_candidate);
    out.extend(sort_pool(discrete).into_iter().map(to_selected));
    out.extend(sort_pool(integrated).into_iter().map(to_selected));
    out
}

/// Pure, deterministic adapter selection from an enumerated candidate list.
///
/// Selection rules:
/// 1. If `named` (`VICTORY_ADAPTER` / `XIAOHU_ADAPTER`) is non-empty, return the first
///    hardware adapter whose name contains `named` (case-insensitive).
/// 2. Exclude virtual/software adapters whenever any real hardware adapter exists.
/// 3. If one or more discrete GPUs exist, choose strictly among discrete GPUs (an
///    integrated GPU with a display attached and >= 2 GiB UMA never beats a discrete GPU).
/// 4. Among multiple discrete GPUs, prefer the first with `has_monitor && dedicated_bytes >= 2 GiB`
///    (desktop dual-dGPU rule: play on the card the monitor is plugged into).
/// 5. Otherwise pick the candidate with the largest `dedicated_bytes`, breaking ties by
///    `DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE` rank (`high_perf_rank`).
pub fn select_adapter<A>(
    all: Vec<AdapterCandidate<A>>,
    named: Option<&str>,
) -> Option<SelectedAdapter<A>> {
    rank_adapters(all, named).into_iter().next()
}

/// Enumerates hardware DXGI adapters preferring `IDXGIFactory6::EnumAdapterByGpuPreference(HIGH_PERFORMANCE)`
/// (falling back to `IDXGIFactory1::EnumAdapters1`) and returns them in selection priority order.
pub(crate) fn ranked_hardware_adapters() -> Vec<SelectedAdapter<IDXGIAdapter1>> {
    // SAFETY: plain DXGI queries.
    unsafe {
        let Ok(factory): Result<IDXGIFactory1, _> = CreateDXGIFactory1() else {
            return Vec::new();
        };
        let mut all = Vec::new();
        let mut rank = 0usize;

        if let Ok(factory6) = factory.cast::<IDXGIFactory6>() {
            for i in 0.. {
                let Ok(adapter): Result<IDXGIAdapter1, _> =
                    factory6.EnumAdapterByGpuPreference(i, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)
                else {
                    break;
                };
                let Ok(desc) = crate::adapter_ids::desc(&adapter) else { continue };
                if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                    continue;
                }
                let len = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
                let name = String::from_utf16_lossy(&desc.Description[..len]);
                let has_monitor = adapter.EnumOutputs(0).is_ok();
                all.push(AdapterCandidate {
                    adapter,
                    name,
                    dedicated_bytes: desc.DedicatedVideoMemory as u64,
                    has_monitor,
                    luid: desc.AdapterLuid,
                    high_perf_rank: rank,
                });
                rank += 1;
            }
        }

        if all.is_empty() {
            for i in 0.. {
                let Ok(adapter) = factory.EnumAdapters1(i) else { break };
                let Ok(desc) = crate::adapter_ids::desc(&adapter) else { continue };
                if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                    continue;
                }
                let len = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
                let name = String::from_utf16_lossy(&desc.Description[..len]);
                let has_monitor = adapter.EnumOutputs(0).is_ok();
                all.push(AdapterCandidate {
                    adapter,
                    name,
                    dedicated_bytes: desc.DedicatedVideoMemory as u64,
                    has_monitor,
                    luid: desc.AdapterLuid,
                    high_perf_rank: rank,
                });
                rank += 1;
            }
        }

        rank_adapters(all, adapter_override().as_deref())
    }
}

/// Enumerates hardware DXGI adapters preferring `IDXGIFactory6::EnumAdapterByGpuPreference(HIGH_PERFORMANCE)`
/// (falling back to `IDXGIFactory1::EnumAdapters1`) and selects the single adapter the game uses.
pub fn hardware_adapter_with_luid() -> Option<(IDXGIAdapter1, String, u64, LUID)> {
    let sel = ranked_hardware_adapters().into_iter().next()?;
    Some((sel.adapter, sel.name, sel.dedicated_bytes, sel.luid))
}

/// Selected hardware adapter handle, name, and dedicated video memory in bytes.
pub fn hardware_adapter() -> Option<(IDXGIAdapter1, String, u64)> {
    hardware_adapter_with_luid().map(|(a, name, bytes, _)| (a, name, bytes))
}

/// Atomically returns `(name, dedicated_mb)` of the single card the game selects.
pub fn selected_card() -> Option<(String, u64)> {
    hardware_adapter_with_luid().map(|(_, name, bytes, _)| (name, bytes >> 20))
}

/// Identifying details for the single hardware adapter selected for this run.
#[derive(Debug, Clone)]
pub struct SelectedCardInfo {
    pub vendor_id: u32,
    pub device_id: u32,
    pub name: String,
    /// Raw physical dedicated video memory in MiB from DXGI `GetDesc1`.
    pub dedicated_vram_mb: u64,
    /// Effective dedicated video memory in MiB after honoring any lower
    /// `VICTORY_VRAM_BUDGET_MB` / `XIAOHU_VRAM_BUDGET_MB` cap.
    pub effective_vram_mb: u64,
}

/// Atomically returns vendor/device IDs, adapter description, and dedicated VRAM
/// for the single hardware adapter selected for this run (cached once).
pub fn selected_adapter() -> Option<&'static SelectedCardInfo> {
    static SELECTED: OnceLock<Option<SelectedCardInfo>> = OnceLock::new();
    SELECTED
        .get_or_init(|| {
            let (adapter, name, bytes, _) = hardware_adapter_with_luid()?;
            let desc = crate::adapter_ids::desc(&adapter).ok()?;
            let dedicated_vram_mb = cap_dedicated_mb(bytes >> 20);
            let effective_vram_mb =
                vram_budget_override_mb().map_or(dedicated_vram_mb, |cap| dedicated_vram_mb.min(cap));
            Some(SelectedCardInfo {
                vendor_id: desc.VendorId,
                device_id: desc.DeviceId,
                name,
                dedicated_vram_mb,
                effective_vram_mb,
            })
        })
        .as_ref()
}

/// Whether the graphics selected for this run are a Steam Deck's.
pub fn selected_is_steam_deck() -> bool {
    selected_adapter().is_some_and(|c| crate::amdgen::is_steam_deck(c.vendor_id, c.device_id))
}

/// Whether the graphics selected for this run are part of the processor, by name or by number.
pub fn selected_is_built_in() -> bool {
    selected_adapter().is_some_and(|c| built_in(c.vendor_id, c.device_id, &c.name))
}

fn built_in(vendor_id: u32, device_id: u32, name: &str) -> bool {
    is_integrated_gpu(name) || (vendor_id == 0x1002 && crate::amdgen::is_integrated(device_id))
}

// ============================================================================
// Present-loss handling (DXGI_ERROR_DEVICE_REMOVED / DEVICE_HUNG) & tearing.
// ============================================================================

pub const DXGI_ERROR_DEVICE_REMOVED_CODE: u32 = 0x887A_0005;
pub const DXGI_ERROR_DEVICE_HUNG_CODE: u32 = 0x887A_0006;
pub const DXGI_ERROR_DEVICE_RESET_CODE: u32 = 0x887A_0007;
pub const DXGI_ERROR_DRIVER_INTERNAL_ERROR_CODE: u32 = 0x887A_0020;
pub const DXGI_STATUS_OCCLUDED_CODE: u32 = 0x087A_0001;

/// Latched once a tearing present is refused so subsequent presents fall back
/// to VSync cleanly without retrying tearing every frame.
static PRESENT_TEARING_REFUSED: AtomicBool = AtomicBool::new(false);

/// Whether `hr` from `IDXGISwapChain::Present` indicates a GPU device loss / TDR
/// rather than a tearing-flag refusal.
pub const fn is_device_removed_hr(hr: windows::core::HRESULT) -> bool {
    matches!(
        hr.0 as u32,
        DXGI_ERROR_DEVICE_REMOVED_CODE
            | DXGI_ERROR_DEVICE_HUNG_CODE
            | DXGI_ERROR_DEVICE_RESET_CODE
            | DXGI_ERROR_DRIVER_INTERNAL_ERROR_CODE
    )
}

/// Whether `hr` is the benign `DXGI_STATUS_OCCLUDED` status (window minimized/locked).
pub const fn is_occluded_hr(hr: windows::core::HRESULT) -> bool {
    hr.0 as u32 == DXGI_STATUS_OCCLUDED_CODE
}

/// Classified outcome of an `IDXGISwapChain::Present` call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresentOutcome {
    Ok,
    Occluded,
    DeviceLost(u32),
    TearingRefused(u32),
    OtherError(u32),
}

/// Pure classifier for an `IDXGISwapChain::Present` HRESULT.
pub const fn classify_present_result(
    hr: windows::core::HRESULT,
    used_tearing: bool,
) -> PresentOutcome {
    if hr.0 == 0 {
        PresentOutcome::Ok
    } else if is_occluded_hr(hr) {
        PresentOutcome::Occluded
    } else if is_device_removed_hr(hr) {
        PresentOutcome::DeviceLost(hr.0 as u32)
    } else if hr.0 < 0 && used_tearing {
        PresentOutcome::TearingRefused(hr.0 as u32)
    } else if hr.0 < 0 {
        PresentOutcome::OtherError(hr.0 as u32)
    } else {
        PresentOutcome::Ok
    }
}

/// Menu / `settings.ini` V-Sync request (`0` = default/unset, `1` = off, `2` = on).
static ASKED_VSYNC: AtomicU8 = AtomicU8::new(0);

/// Records the `vsync` choice loaded from `settings.ini` / F1 menu at startup.
/// `None` leaves the default (Off, tearing allowed); `Some(true)` enables V-Sync
/// (no tearing); `Some(false)` explicitly keeps V-Sync off.
pub fn ask_vsync(vsync: Option<bool>) {
    let raw = match vsync {
        None => 0,
        Some(false) => 1,
        Some(true) => 2,
    };
    ASKED_VSYNC.store(raw, Ordering::Relaxed);
}

/// Returns the `vsync` choice recorded by [`ask_vsync`].
pub fn asked_vsync() -> Option<bool> {
    match ASKED_VSYNC.load(Ordering::Relaxed) {
        1 => Some(false),
        2 => Some(true),
        _ => None,
    }
}

/// Parses an on/off boolean flag (`1`/`on`/`true`/`yes` -> `Some(true)`,
/// `0`/`off`/`false`/`no` -> `Some(false)`).
pub fn parse_bool_flag(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => Some(true),
        "0" | "off" | "false" | "no" => Some(false),
        _ => None,
    }
}

/// Resolves whether V-Sync (no tearing) is requested from all configuration
/// sources, highest precedence first:
/// 1. `XIAOHU_VSYNC` (`1`/`on` = V-Sync on, `0`/`off` = V-Sync off)
/// 2. `VICTORY_VSYNC` (alias of `XIAOHU_VSYNC`)
/// 3. `XIAOHU_TEARING` (`0`/`off` = V-Sync on, `1`/`on` = V-Sync off)
/// 4. `VICTORY_TEARING` (alias of `XIAOHU_TEARING`)
/// 5. `XIAOHU_NO_TEARING` (`1`/`on` = V-Sync on)
/// 6. `VICTORY_NO_TEARING` (alias of `XIAOHU_NO_TEARING`)
/// 7. F1 menu / `settings.ini` choice (`vsync = on | off`)
/// 8. Default: `false` (V-Sync off; tearing allowed when supported)
pub fn resolve_vsync_choice(
    xiaohu_vsync: Option<&str>,
    victory_vsync: Option<&str>,
    xiaohu_tearing: Option<&str>,
    victory_tearing: Option<&str>,
    xiaohu_no_tearing: Option<&str>,
    victory_no_tearing: Option<&str>,
    settings_vsync: Option<bool>,
) -> bool {
    if let Some(v) = xiaohu_vsync.and_then(parse_bool_flag) {
        return v;
    }
    if let Some(v) = victory_vsync.and_then(parse_bool_flag) {
        return v;
    }
    if let Some(tearing) = xiaohu_tearing.and_then(parse_bool_flag) {
        return !tearing;
    }
    if let Some(tearing) = victory_tearing.and_then(parse_bool_flag) {
        return !tearing;
    }
    if xiaohu_no_tearing.and_then(parse_bool_flag) == Some(true)
        || victory_no_tearing.and_then(parse_bool_flag) == Some(true)
    {
        return true;
    }
    settings_vsync.unwrap_or(false)
}

/// Resolves environment-only V-Sync / tearing overrides once (`None` falls back
/// to `settings.ini` / [`asked_vsync`]).
fn vsync_env_override() -> Option<bool> {
    static CHOICE: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    *CHOICE.get_or_init(|| {
        let env_opt = |name: &str| {
            std::env::var(name)
                .ok()
                .filter(|v| !v.trim().is_empty())
        };
        let xv = env_opt("XIAOHU_VSYNC");
        let vv = env_opt("VICTORY_VSYNC");
        let xt = env_opt("XIAOHU_TEARING");
        let vt = env_opt("VICTORY_TEARING");
        let xnt = env_opt("XIAOHU_NO_TEARING");
        let vnt = env_opt("VICTORY_NO_TEARING");
        // Probe with both settings defaults: if both agree, an env var decided it.
        let with_false = resolve_vsync_choice(
            xv.as_deref(),
            vv.as_deref(),
            xt.as_deref(),
            vt.as_deref(),
            xnt.as_deref(),
            vnt.as_deref(),
            Some(false),
        );
        let with_true = resolve_vsync_choice(
            xv.as_deref(),
            vv.as_deref(),
            xt.as_deref(),
            vt.as_deref(),
            xnt.as_deref(),
            vnt.as_deref(),
            Some(true),
        );
        (with_false == with_true).then_some(with_false)
    })
}

/// Whether V-Sync (no tearing) is requested via environment variables or `settings.ini`.
pub fn vsync_requested() -> bool {
    vsync_env_override().unwrap_or_else(|| asked_vsync().unwrap_or(false))
}

/// Start-line description of the active V-Sync / tearing mode.
pub const fn vsync_status_line(vsync_on: bool) -> &'static str {
    if vsync_on {
        "V-Sync: on (frames shown at the next refresh)"
    } else {
        "V-Sync: off (frames shown at once; tearing possible on a fixed-refresh screen)"
    }
}

/// Whether tearing was disabled via V-Sync / tearing configuration (`XIAOHU_VSYNC=1`,
/// `XIAOHU_TEARING=0`, `VICTORY_TEARING=0`, `XIAOHU_NO_TEARING=1`, or `settings.ini`).
pub fn tearing_env_disabled() -> bool {
    vsync_requested()
}

/// Whether a previous tearing present was refused by DXGI.
pub fn present_tearing_refused() -> bool {
    PRESENT_TEARING_REFUSED.load(Ordering::Relaxed)
}

/// Whether a refused tearing present was refused for the tearing: the same
/// present without it was taken. A present that fails both ways (its window
/// is gone, no memory for a moment) says nothing of tearing, and neither does
/// one that Windows only answered with "nothing is shown now" (locked, covered).
pub const fn tearing_was_the_cause(retry: windows::core::HRESULT) -> bool {
    retry.0 == 0
}

/// Tearing presents in a row that were refused and taken without tearing.
static REFUSED_IN_A_ROW: AtomicU32 = AtomicU32::new(0);

/// `XIAOHU_TEARING_REFUSALS` (alias `VICTORY_TEARING_REFUSALS`, default 3): how
/// many of them end tearing until the display changes. One alone can be the
/// moment of a lock screen or a change of the display mode, and used to take
/// variable refresh from the rest of the run. 1: as before.
fn refusals_needed() -> u32 {
    static NEEDED: OnceLock<u32> = OnceLock::new();
    *NEEDED.get_or_init(|| {
        ["XIAOHU_TEARING_REFUSALS", "VICTORY_TEARING_REFUSALS"]
            .iter()
            .find_map(|name| xiaohu_core::switch::number_in::<u32>(name, std::env::var_os(name).as_deref()))
            .map_or(3, |n| n.clamp(1, 100))
    })
}

/// How many refusals in a row there are after one whose retry without tearing
/// gave `retry`, with `before` before it, and whether tearing ends now.
const fn refusal_step(retry: windows::core::HRESULT, before: u32, needed: u32) -> (u32, bool) {
    if needed <= 1 {
        return (before, retry.0 >= 0);
    }
    if !tearing_was_the_cause(retry) {
        return (before, false);
    }
    let now = before.saturating_add(1);
    (now, now >= needed)
}

/// Takes note of a tearing present that was refused with `hr`, and of what the
/// same present without tearing gave.
pub fn note_tearing_refusal(hr: windows::core::HRESULT, retry: windows::core::HRESULT, frame: u64) {
    let (now, ends) = refusal_step(retry, REFUSED_IN_A_ROW.load(Ordering::Relaxed), refusals_needed());
    REFUSED_IN_A_ROW.store(now, Ordering::Relaxed);
    if ends {
        let _ = handle_present_result(hr, frame, true);
        return;
    }
    static SAID: AtomicU32 = AtomicU32::new(0);
    if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
        tracing::warn!(
            code = format_args!("{:#010x}", hr.0 as u32),
            retry = format_args!("{:#010x}", retry.0 as u32),
            in_a_row = now,
            frame,
            "swap chain: tearing Present refused; tried again with the next picture (first 8 said)"
        );
    }
}

/// A tearing present was taken: refusals before it were of the moment.
#[inline]
pub fn tearing_present_taken() {
    if REFUSED_IN_A_ROW.load(Ordering::Relaxed) != 0 {
        REFUSED_IN_A_ROW.store(0, Ordering::Relaxed);
    }
}

/// The display has changed, or the window came to the front again: tearing is
/// tried again (not with `XIAOHU_TEARING_REFUSALS=1`).
pub fn forget_tearing_refusal() {
    if refusals_needed() > 1 && PRESENT_TEARING_REFUSED.swap(false, Ordering::Relaxed) {
        REFUSED_IN_A_ROW.store(0, Ordering::Relaxed);
        tracing::info!("swap chain: tearing is tried again (the display changed or the window is in front again)");
    }
}

/// Latches that DXGI refused tearing so subsequent presents omit `DXGI_PRESENT_ALLOW_TEARING`.
pub fn mark_tearing_refused() {
    PRESENT_TEARING_REFUSED.store(true, Ordering::Relaxed);
}

/// Queries whether the swap chain should enable `DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING`,
/// honoring `XIAOHU_VSYNC` / `XIAOHU_TEARING` / `settings.ini` and `IDXGIFactory5::CheckFeatureSupport`.
/// Not asked: whether tearing presents are refused at the moment ([`present_tearing_refused`]). The
/// presents mind that themselves ([`effective_present_flags`]) until it is over, and a swap chain made
/// without the flag in between would never tear again: no variable refresh for the rest of the run.
pub fn tearing_allowed(factory: &IDXGIFactory2) -> bool {
    if vsync_requested() {
        return false;
    }
    let Ok(factory5) = factory.cast::<IDXGIFactory5>() else {
        return false;
    };
    let mut allowed = windows::core::BOOL(0);
    // SAFETY: a BOOL-sized answer for DXGI_FEATURE_PRESENT_ALLOW_TEARING.
    let asked = unsafe {
        factory5.CheckFeatureSupport(
            DXGI_FEATURE_PRESENT_ALLOW_TEARING,
            std::ptr::from_mut(&mut allowed).cast(),
            size_of_val(&allowed) as u32,
        )
    };
    let ok = asked.is_ok() && allowed.as_bool();
    tracing::info!(
        tearing = ok,
        "swap chain: frames shown as soon as presented (XIAOHU_VSYNC=1 or XIAOHU_TEARING=0: at the next refresh)"
    );
    ok
}

/// Effective `DXGI_SWAP_CHAIN_FLAG` for swap-chain creation and `ResizeBuffers`.
pub const fn effective_swap_chain_flags(tearing_enabled: bool) -> DXGI_SWAP_CHAIN_FLAG {
    if tearing_enabled {
        DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING
    } else {
        DXGI_SWAP_CHAIN_FLAG(0)
    }
}

/// Pure helper computing effective `DXGI_PRESENT` flags at sync interval 0.
pub const fn effective_present_flags_with_refused(
    tearing_enabled: bool,
    tearing_refused: bool,
) -> DXGI_PRESENT {
    if tearing_enabled && !tearing_refused {
        DXGI_PRESENT_ALLOW_TEARING
    } else {
        DXGI_PRESENT(0)
    }
}

/// Effective `DXGI_PRESENT` flags at sync interval 0, accounting for tearing refusal.
pub fn effective_present_flags(tearing_enabled: bool) -> DXGI_PRESENT {
    effective_present_flags_with_refused(tearing_enabled, present_tearing_refused())
}

/// Classifies and logs an `IDXGISwapChain::Present` result without aborting.
pub fn handle_present_result(
    hr: windows::core::HRESULT,
    frame: u64,
    used_tearing: bool,
) -> PresentOutcome {
    static REFUSED_LOGGED: AtomicBool = AtomicBool::new(false);
    let outcome = classify_present_result(hr, used_tearing);
    match outcome {
        PresentOutcome::Ok | PresentOutcome::Occluded => {}
        PresentOutcome::DeviceLost(code) => {
            tracing::error!(
                code = format_args!("{code:#010x}"),
                message = %hr.message(),
                frame,
                "swap chain: host GPU device lost at Present"
            );
        }
        PresentOutcome::TearingRefused(code) => {
            mark_tearing_refused();
            tracing::warn!(
                code = format_args!("{code:#010x}"),
                frame,
                "swap chain: tearing Present refused; falling back to VSync"
            );
        }
        PresentOutcome::OtherError(code) => {
            if !REFUSED_LOGGED.swap(true, Ordering::Relaxed) {
                tracing::warn!(
                    code = format_args!("{code:#010x}"),
                    message = %hr.message(),
                    frame,
                    "swap chain: Present refused (logged once)"
                );
            }
        }
    }
    outcome
}

/// Fails cleanly with full device-removal diagnostics (`host::fail`) if `hr`
/// indicates GPU device removal / hang / reset / driver internal error.
pub fn check_present_hr_or_fail(hr: windows::core::HRESULT, frame: u64) {
    if is_device_removed_hr(hr) {
        crate::dred_after_hang::note_device_removed(Some(hr.0 as u32));
        crate::host::fail(format_args!(
            "host GPU device removed at Present ({:#010x}: {}) on frame {frame}",
            hr.0 as u32,
            hr.message()
        ));
    }
}

/// Executes `swap_chain.Present(0, flags)` with clean `DEVICE_REMOVED` / `DEVICE_HUNG`
/// handling and automatic tearing-refusal retry.
pub fn present_checked(swap_chain: &IDXGISwapChain3, frame: u64, allow_tearing: bool) {
    let use_tearing = allow_tearing && !present_tearing_refused();
    let flags = if use_tearing {
        DXGI_PRESENT_ALLOW_TEARING
    } else {
        DXGI_PRESENT(0)
    };
    let _hitch = crate::hitch::Kind::Present.enter();
    let _call = xiaohu_core::host_call::enter(xiaohu_core::host_call::HostCall::Present);
    let pre_qpc = crate::present_trace::now_qpc_if_enabled();
    #[cfg(feature = "diagnostics")]
    if crate::framerec::on() {
        crate::framerec::queue(windows::core::Interface::as_raw(swap_chain), &format!("PRESENT frame {frame}"));
    }
    // SAFETY: live swap chain with back buffer ready to present.
    let hr = unsafe { swap_chain.Present(0, flags) };
    let mut final_hr = hr;
    match handle_present_result(hr, frame, use_tearing) {
        PresentOutcome::DeviceLost(_) => check_present_hr_or_fail(hr, frame),
        PresentOutcome::TearingRefused(_) => {
            // SAFETY: retry once without tearing flag.
            let retry = unsafe { swap_chain.Present(0, DXGI_PRESENT(0)) };
            final_hr = retry;
            check_present_hr_or_fail(retry, frame);
        }
        PresentOutcome::Ok | PresentOutcome::Occluded | PresentOutcome::OtherError(_) => {}
    }
    crate::hitch_more::present_stats(swap_chain);
    if pre_qpc != 0 {
        crate::present_trace::record(
            swap_chain,
            crate::present_trace::PresentMeta::plain(frame),
            pre_qpc,
            final_hr,
            0,
        );
    }
}

// ============================================================================
// Foreground-window / focus-pause tracking (`VICTORY_FOCUS_REAL` / `XIAOHU_FOCUS_REAL`).
// ============================================================================

pub mod focus {
    use super::*;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        GA_ROOTOWNER, GetAncestor, GetClassNameW, GetForegroundWindow, GetWindowThreadProcessId,
    };

    /// `VICTORY_FOCUS_REAL=1` / `XIAOHU_FOCUS_REAL=1`: track the system's real
    /// foreground window for focus-pause detection and telemetry.
    pub fn real_enabled() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| {
            std::env::var("XIAOHU_FOCUS_REAL")
                .or_else(|_| std::env::var("VICTORY_FOCUS_REAL"))
                .is_ok_and(|v| v.trim() == "1")
        })
    }

    /// `XIAOHU_FOCUS_PAUSE=1` / `VICTORY_FOCUS_PAUSE=1`: opt-in pause/throttle
    /// when the game window is not the foreground window.
    pub fn pause_enabled() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| {
            std::env::var("XIAOHU_FOCUS_PAUSE")
                .or_else(|_| std::env::var("VICTORY_FOCUS_PAUSE"))
                .is_ok_and(|v| v.trim() == "1")
        })
    }

    /// The system's foreground window handle as `usize` (0: none).
    pub fn foreground() -> usize {
        // SAFETY: plain Win32 query.
        unsafe { GetForegroundWindow().0 as usize }
    }

    /// Window `hwnd`'s root owner (itself when none; 0 for no window).
    pub fn root_owner(hwnd: usize) -> usize {
        if hwnd == 0 {
            return 0;
        }
        // SAFETY: plain Win32 query.
        unsafe { GetAncestor(HWND(hwnd as *mut _), GA_ROOTOWNER).0 as usize }
    }

    /// Whether foreground window `front` (with root owner `root`) counts as our
    /// game window `ours` (itself or a dialog/child window owned by `ours`).
    pub const fn counts_as_ours(front: usize, root: usize, ours: usize) -> bool {
        ours != 0 && (front == ours || root == ours)
    }

    /// Returns whether `ours` (or an owned dialog) is currently the foreground window.
    pub fn is_window_focused(ours: usize) -> bool {
        let front = foreground();
        counts_as_ours(front, root_owner(front), ours)
    }

    /// Detects when frame generation is silently paused due to loss of focus
    /// (window not focused and frames shown <= presents with FG on).
    pub const fn paused_out_of_focus(focused: bool, presents_on: u64, frames_shown: u64) -> bool {
        !focused && presents_on > 0 && frames_shown <= presents_on
    }

    /// A foreground window named by executable file name (no folder/title) and class.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Named {
        pub program: String,
        pub class: String,
    }

    impl std::fmt::Display for Named {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            if self.class.is_empty() {
                f.write_str(&self.program)
            } else {
                write!(f, "{} ({})", self.program, self.class)
            }
        }
    }

    const NO_WINDOW: &str = "(no window in front)";

    /// Names window `hwnd` (0: no window), caching the last `(hwnd, pid)` lookup
    /// so periodic telemetry never re-queries unchanged foreground windows.
    pub fn named(hwnd: usize) -> Named {
        static LAST: Mutex<Option<(usize, u32, Named)>> = Mutex::new(None);
        if hwnd == 0 {
            return Named {
                program: NO_WINDOW.to_owned(),
                class: String::new(),
            };
        }
        let mut process = 0u32;
        // SAFETY: plain query into `process`.
        unsafe { GetWindowThreadProcessId(HWND(hwnd as *mut _), Some(&mut process)) };
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((window, owner, cached)) = last.as_ref()
            && *window == hwnd
            && *owner == process
        {
            return cached.clone();
        }
        let result = Named {
            program: program(process),
            class: class(hwnd),
        };
        *last = Some((hwnd, process, result.clone()));
        result
    }

    fn program(process: u32) -> String {
        use windows_sys::Win32::Foundation::{CloseHandle, GetLastError};
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW,
        };
        if process == 0 {
            return "(no program: the window is gone)".to_owned();
        }
        // SAFETY: limited-info process handle, closed before returning.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process);
            if handle.is_null() {
                return format!("(a program this one may not look at, error {})", GetLastError());
            }
            let mut path = [0u16; 1024];
            let mut length = path.len() as u32;
            let read = QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_WIN32,
                path.as_mut_ptr(),
                &mut length,
            ) != 0;
            let error = GetLastError();
            CloseHandle(handle);
            if !read {
                return format!("(a program whose name could not be read, error {error})");
            }
            file_name(&String::from_utf16_lossy(&path[..(length as usize).min(path.len())]))
                .to_owned()
        }
    }

    pub(crate) fn file_name(path: &str) -> &str {
        path.rsplit(['\\', '/']).next().unwrap_or(path)
    }

    fn class(hwnd: usize) -> String {
        let mut name = [0u16; 256];
        // SAFETY: valid buffer passed to GetClassNameW.
        let n = unsafe { GetClassNameW(HWND(hwnd as *mut _), &mut name) };
        String::from_utf16_lossy(&name[..n.clamp(0, name.len() as i32) as usize])
    }

    static EACH_SECOND: OnceLock<fn()> = OnceLock::new();

    /// Registers a once-per-second focus check hook for the present meter.
    pub fn each_second(run: fn()) {
        let _ = EACH_SECOND.set(run);
    }

    /// Invokes the registered once-per-second focus check hook, if any.
    pub fn second() {
        if let Some(run) = EACH_SECOND.get() {
            run();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot<F: Copy>(object: &Object, offset: usize) -> F {
        // SAFETY: test helper reading a COM vtable slot at byte `offset` on static `Object`.
        unsafe { std::mem::transmute_copy(&*object.table().add(offset / std::mem::size_of::<usize>())) }
    }

    type Indexed = extern "system" fn(This, u32, *mut This) -> HRESULT;

    fn cand(name: &str, dedicated_mb: u64, has_monitor: bool, rank: usize) -> AdapterCandidate<usize> {
        AdapterCandidate {
            adapter: rank,
            name: name.to_owned(),
            dedicated_bytes: dedicated_mb << 20,
            has_monitor,
            luid: LUID {
                LowPart: rank as u32,
                HighPart: 0,
            },
            high_perf_rank: rank,
        }
    }

    #[test]
    fn hybrid_ryzen_with_rtx_5090_laptop_always_picks_dgpu() {
        let cards = vec![
            cand("AMD Radeon(TM) 610M", 2048, true, 1),
            cand("NVIDIA GeForce RTX 5090 Laptop GPU", 24463, false, 0),
        ];
        let sel = select_adapter(cards, None).expect("adapter selected");
        assert_eq!(sel.name, "NVIDIA GeForce RTX 5090 Laptop GPU");
        assert_eq!(sel.dedicated_bytes >> 20, 24463);

        // Even when Windows lists the iGPU first with 4 GB UMA.
        let igpu_first = vec![
            cand("AMD Radeon(TM) 610M", 4096, true, 0),
            cand("NVIDIA GeForce RTX 5090 Laptop GPU", 24463, false, 1),
        ];
        let sel2 = select_adapter(igpu_first, None).expect("adapter selected");
        assert_eq!(sel2.name, "NVIDIA GeForce RTX 5090 Laptop GPU");
    }

    #[test]
    fn victory_adapter_override_and_desktop_dual_dgpu_and_intel_hybrid() {
        let cards = vec![
            cand("AMD Radeon(TM) 610M", 512, true, 1),
            cand("NVIDIA GeForce RTX 5090 Laptop GPU", 24463, false, 0),
        ];
        let sel = select_adapter(cards, Some("610m")).expect("override matched");
        assert_eq!(sel.name, "AMD Radeon(TM) 610M");

        let desktop = vec![
            cand("AMD Radeon(TM) Graphics", 2048, true, 2),
            cand("NVIDIA GeForce RTX 5070", 12288, true, 1),
            cand("NVIDIA GeForce RTX 5060 Ti", 16384, false, 0),
        ];
        assert_eq!(select_adapter(desktop, None).unwrap().name, "NVIDIA GeForce RTX 5070");

        let intel_hybrid = vec![
            cand("Intel(R) Arc(TM) Graphics", 2048, true, 1),
            cand("NVIDIA GeForce RTX 4070 Laptop GPU", 8188, false, 0),
        ];
        assert_eq!(
            select_adapter(intel_hybrid, None).unwrap().name,
            "NVIDIA GeForce RTX 4070 Laptop GPU"
        );
    }

    #[test]
    fn a_steam_deck_is_built_in_by_name_and_by_number() {
        for name in ["AMD Custom GPU 0405 (RADV VANGOGH)", "AMD Custom GPU 0932", "AMD RADV VANGOGH"] {
            assert!(is_integrated_gpu(name), "{name}");
        }
        assert!(built_in(0x1002, 0x163f, "a name nobody knows"));
        assert!(built_in(0x1002, 0x15bf, "AMD Radeon 780M Graphics (RADV PHOENIX)"));
        assert!(!built_in(0x10de, 0x163f, "NVIDIA GeForce RTX 4070"));
        assert!(!built_in(0x1002, 0x747e, "AMD Radeon RX 7700 XT (RADV NAVI32)"));
        // A card beside it goes first.
        let docked = vec![
            cand("AMD Custom GPU 0405 (RADV VANGOGH)", 8192, true, 0),
            cand("AMD Radeon RX 7600 (RADV NAVI33)", 8176, false, 1),
        ];
        assert_eq!(select_adapter(docked, None).unwrap().name, "AMD Radeon RX 7600 (RADV NAVI33)");
    }

    #[test]
    fn intel_arc_discrete_mobile_pro_and_integrated_classification() {
        for discrete in [
            "Intel(R) Arc(TM) A770 Graphics",
            "Intel(R) Arc(TM) A770M Graphics",
            "Intel(R) Arc(TM) A370M Graphics",
            "Intel(R) Arc(TM) B580 Graphics",
            "Intel(R) Arc(TM) B50 Graphics",
            "Intel(R) Arc(TM) Pro A40 Graphics",
            "Intel(R) Arc(TM) Pro A60M Graphics",
            "Intel(R) Arc(TM) Pro B60 Graphics",
            "Intel(R) Arc(TM) Mobile Graphics",
        ] {
            assert!(!is_integrated_gpu(discrete), "{discrete} must be discrete");
            assert!(
                is_known_discrete_name(&discrete.to_ascii_uppercase()),
                "{discrete} must match known discrete"
            );
        }
        for integrated in [
            "Intel(R) Arc(TM) Graphics",
            "Intel Arc Graphics",
            "Intel(R) Arc(TM) 130V GPU",
            "Intel(R) Arc(TM) 140V GPU",
            "Intel(R) Arc(TM) 130T GPU",
            "Intel(R) Arc(TM) 140T GPU",
            "Intel(R) UHD Graphics 770",
            "Intel(R) Iris(R) Xe Graphics",
        ] {
            assert!(is_integrated_gpu(integrated), "{integrated} must be integrated");
        }

        let arc_pro_laptop = vec![
            cand("Intel(R) Iris(R) Xe Graphics", 2048, true, 0),
            cand("Intel(R) Arc(TM) Pro A60M Graphics", 8192, false, 1),
        ];
        let ranked = rank_adapters(arc_pro_laptop, None);
        assert_eq!(ranked.len(), 2);
        assert_eq!(ranked[0].name, "Intel(R) Arc(TM) Pro A60M Graphics");
        assert_eq!(ranked[1].name, "Intel(R) Iris(R) Xe Graphics");

        let arc_mobile_laptop = vec![
            cand("Intel(R) UHD Graphics", 128, true, 0),
            cand("Intel(R) Arc(TM) Mobile Graphics", 4096, false, 1),
        ];
        assert_eq!(
            select_adapter(arc_mobile_laptop, None).unwrap().name,
            "Intel(R) Arc(TM) Mobile Graphics"
        );

        let core_ultra_only = vec![cand("Intel(R) Arc(TM) Graphics", 128, true, 0)];
        assert_eq!(
            select_adapter(core_ultra_only, None).unwrap().name,
            "Intel(R) Arc(TM) Graphics"
        );
    }

    #[test]
    fn vram_tier_classifies_8gb_10gb_12gb_16gb_24gb() {
        assert_eq!(VramTier::from_dedicated_mb(7_968), VramTier::Tight8Gb);
        assert_eq!(VramTier::from_dedicated_mb(8_192), VramTier::Tight8Gb);
        assert!(VramTier::Tight8Gb.is_8gb_class());
        assert!(VramTier::Tight8Gb.is_under_10gb());
        assert_eq!(VramTier::Tight8Gb.recommended_fg_cap(), 2);

        assert_eq!(VramTier::from_dedicated_mb(10_067), VramTier::Mid10Gb);
        assert_eq!(VramTier::from_dedicated_mb(10_240), VramTier::Mid10Gb);
        assert!(!VramTier::Mid10Gb.is_8gb_class());
        assert!(VramTier::Mid10Gb.is_10gb_or_under());

        assert_eq!(VramTier::from_dedicated_mb(12_288), VramTier::Standard12Gb);
        assert_eq!(VramTier::Standard12Gb.recommended_fg_cap(), 4);
        assert_eq!(VramTier::from_dedicated_mb(16_384), VramTier::High16Gb);
        assert_eq!(VramTier::from_dedicated_mb(24_463), VramTier::Ultra24GbPlus);
    }

    #[test]
    fn present_result_classifies_device_loss_occluded_and_tearing_refusal() {
        assert_eq!(classify_present_result(windows::core::HRESULT(0), true), PresentOutcome::Ok);
        assert_eq!(
            classify_present_result(windows::core::HRESULT(DXGI_STATUS_OCCLUDED_CODE as i32), true),
            PresentOutcome::Occluded
        );
        for code in [
            DXGI_ERROR_DEVICE_REMOVED_CODE,
            DXGI_ERROR_DEVICE_HUNG_CODE,
            DXGI_ERROR_DEVICE_RESET_CODE,
            DXGI_ERROR_DRIVER_INTERNAL_ERROR_CODE,
        ] {
            assert_eq!(
                classify_present_result(windows::core::HRESULT(code as i32), true),
                PresentOutcome::DeviceLost(code)
            );
        }
        let invalid_call = windows::core::HRESULT(0x887A_0001_u32 as i32);
        assert!(tearing_was_the_cause(windows::core::HRESULT(0)));
        let occluded = windows::core::HRESULT(DXGI_STATUS_OCCLUDED_CODE as i32);
        assert!(!tearing_was_the_cause(occluded), "nothing was shown: nothing is known");
        assert!(!tearing_was_the_cause(invalid_call), "a window that is gone refuses both");
        assert_eq!(
            classify_present_result(invalid_call, true),
            PresentOutcome::TearingRefused(0x887A_0001)
        );
        assert_eq!(
            classify_present_result(invalid_call, false),
            PresentOutcome::OtherError(0x887A_0001)
        );
    }

    #[test]
    fn tearing_ends_only_after_some_refusals_in_a_row() {
        let taken = windows::core::HRESULT(0);
        let occluded = windows::core::HRESULT(DXGI_STATUS_OCCLUDED_CODE as i32);
        let refused = windows::core::HRESULT(0x887A_0001_u32 as i32);
        assert_eq!(refusal_step(taken, 0, 3), (1, false));
        assert_eq!(refusal_step(taken, 1, 3), (2, false));
        assert_eq!(refusal_step(taken, 2, 3), (3, true));
        // Locked, or refused both ways: neither for nor against.
        for retry in [occluded, refused] {
            assert_eq!(refusal_step(retry, 2, 3), (2, false));
        }
        // As before.
        assert!(refusal_step(taken, 0, 1).1 && refusal_step(occluded, 0, 1).1);
        assert!(!refusal_step(refused, 0, 1).1);
    }

    /// A swap chain made while tearing is refused (the screens go dark or come back) can tear once it
    /// is not refused any more.
    #[test]
    fn a_swap_chain_made_during_a_refusal_keeps_the_way_back_to_tearing() {
        crate::host::alone_in_process::alone(
            module_path!(),
            "a_swap_chain_made_during_a_refusal_keeps_the_way_back_to_tearing",
            &[("XIAOHU_VSYNC", "0"), ("XIAOHU_TEARING_REFUSALS", "3")],
            || {
                // SAFETY: plain object creation.
                let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory2>() }) else {
                    eprintln!("skipped: no DXGI here");
                    return;
                };
                let supported = tearing_allowed(&factory);
                mark_tearing_refused();
                assert_eq!(tearing_allowed(&factory), supported, "the flag of the swap chain");
                assert_eq!(effective_present_flags(true), DXGI_PRESENT(0), "refused: presented without");
                forget_tearing_refusal();
                assert_eq!(effective_present_flags(true), DXGI_PRESENT_ALLOW_TEARING, "and with it again");
            },
        );
    }

    #[test]
    fn window_caption_brands_xiaohu() {
        let brand = format!("Xiaohu v{}", xiaohu_core::VERSION);
        assert_eq!(window_title(), brand);
        let wide = unsafe { window_title_wide().to_string().expect("valid UTF-16 title") };
        assert_eq!(wide, brand);
        let expected_prefix = format!("{brand} | {brand} ");
        assert!(format_window_caption("", 60.0, 16.7, 1200.0, None, None).starts_with(&expected_prefix));
        assert!(format_window_caption("xiaohu", 60.0, 16.7, 1200.0, None, None).starts_with(&expected_prefix));
        let with_fg = format_window_caption("Title", 45.0, 22.2, 1500.0, Some(90.0), Some(" (focus paused)"));
        assert!(with_fg.starts_with(&format!("Title | {brand} ")));
        assert!(with_fg.contains("shown 90 fps (focus paused)"));
    }

    #[test]
    fn out_of_range_enumeration_clears_output() {
        for (object, offset, method) in [
            (&FACTORY_OBJECT, 0x38, "EnumAdapters"),
            (&FACTORY_OBJECT, 0x60, "EnumAdapters1"),
            (&ADAPTER_OBJECT, 0x38, "EnumOutputs"),
        ] {
            let enumerate = slot::<Indexed>(object, offset);
            let mut out = object as This;
            assert_eq!(enumerate(object, 1, &mut out), NOT_FOUND, "{method}");
            assert!(out.is_null(), "{method} left a stale output pointer");
        }
    }

    #[test]
    fn focus_helpers_identify_owned_windows_and_pause() {
        assert!(focus::counts_as_ours(0x10, 0x10, 0x10));
        assert!(focus::counts_as_ours(0x30, 0x10, 0x10));
        assert!(!focus::counts_as_ours(0x20, 0x20, 0x10));
        assert!(focus::paused_out_of_focus(false, 40, 40));
        assert!(!focus::paused_out_of_focus(true, 40, 40));
        assert!(!focus::paused_out_of_focus(false, 40, 80));
        assert_eq!(focus::file_name(r"C:\Dir\other.exe"), "other.exe");
    }

    #[test]
    fn vsync_precedence_env_over_tearing_over_settings_over_default() {
        // Default: V-Sync off (tearing allowed).
        assert!(!resolve_vsync_choice(None, None, None, None, None, None, None));

        // Menu / settings.ini alone.
        assert!(resolve_vsync_choice(None, None, None, None, None, None, Some(true)));
        assert!(!resolve_vsync_choice(None, None, None, None, None, None, Some(false)));

        // Legacy XIAOHU_NO_TEARING / VICTORY_NO_TEARING wins over settings.ini off.
        assert!(resolve_vsync_choice(None, None, None, None, Some("1"), None, Some(false)));
        assert!(resolve_vsync_choice(None, None, None, None, None, Some("on"), Some(false)));
        // XIAOHU_NO_TEARING=0 falls through to settings.ini.
        assert!(resolve_vsync_choice(None, None, None, None, Some("0"), None, Some(true)));

        // XIAOHU_TEARING / VICTORY_TEARING wins over settings.ini and NO_TEARING.
        assert!(resolve_vsync_choice(None, None, Some("0"), None, None, None, Some(false)));
        assert!(!resolve_vsync_choice(None, None, Some("1"), None, Some("1"), None, Some(true)));
        assert!(resolve_vsync_choice(None, None, None, Some("0"), None, None, Some(false)));
        // XIAOHU_TEARING wins over VICTORY_TEARING.
        assert!(!resolve_vsync_choice(None, None, Some("1"), Some("0"), None, None, Some(true)));
        assert!(resolve_vsync_choice(None, None, Some("0"), Some("1"), None, None, Some(false)));

        // XIAOHU_VSYNC / VICTORY_VSYNC wins over XIAOHU_TEARING, NO_TEARING, and settings.ini.
        assert!(resolve_vsync_choice(Some("1"), None, Some("1"), Some("1"), None, None, Some(false)));
        assert!(!resolve_vsync_choice(Some("0"), None, Some("0"), Some("0"), Some("1"), None, Some(true)));
        assert!(resolve_vsync_choice(Some("on"), Some("0"), Some("1"), None, None, None, Some(false)));
        assert!(!resolve_vsync_choice(Some("off"), Some("1"), Some("0"), None, None, None, Some(true)));
        assert!(resolve_vsync_choice(None, Some("1"), Some("1"), None, None, None, Some(false)));
        assert!(!resolve_vsync_choice(None, Some("0"), Some("0"), None, None, None, Some(true)));

        // Unrecognized XIAOHU_VSYNC falls through cleanly to lower-precedence sources.
        assert!(resolve_vsync_choice(Some("maybe"), None, Some("0"), None, None, None, Some(false)));
        assert!(resolve_vsync_choice(Some("invalid"), None, None, None, None, None, Some(true)));
    }

    #[test]
    fn effective_flags_and_status_line_match_each_vsync_case() {
        // Tearing allowed (V-Sync off), not refused: both swap chain and Present carry ALLOW_TEARING.
        assert_eq!(effective_swap_chain_flags(true), DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING);
        assert_eq!(effective_present_flags_with_refused(true, false), DXGI_PRESENT_ALLOW_TEARING);

        // Tearing allowed on swap chain, but DXGI refused tearing at Present: Present falls back to 0.
        assert_eq!(effective_present_flags_with_refused(true, true), DXGI_PRESENT(0));

        // V-Sync on (tearing not allowed): both swap chain and Present flags are 0.
        assert_eq!(effective_swap_chain_flags(false), DXGI_SWAP_CHAIN_FLAG(0));
        assert_eq!(effective_present_flags_with_refused(false, false), DXGI_PRESENT(0));
        assert_eq!(effective_present_flags_with_refused(false, true), DXGI_PRESENT(0));

        // Exact startup log lines.
        assert_eq!(
            vsync_status_line(true),
            "V-Sync: on (frames shown at the next refresh)"
        );
        assert_eq!(
            vsync_status_line(false),
            "V-Sync: off (frames shown at once; tearing possible on a fixed-refresh screen)"
        );
    }

    #[test]
    fn simulate_vram_parser_handles_off_valid_invalid_and_precedence() {
        assert_eq!(parse_simulate_vram_mb(None, None), (None, None));
        assert_eq!(parse_simulate_vram_mb(Some(""), None), (None, None));
        assert_eq!(parse_simulate_vram_mb(Some("   "), Some("")), (None, None));
        for off in ["0", "off", "OFF", "false", "no", "default", " off "] {
            assert_eq!(parse_simulate_vram_mb(Some(off), None), (None, None), "{off}");
            assert_eq!(parse_simulate_vram_mb(None, Some(off)), (None, None), "alias {off}");
        }
        // Valid primary & alias values.
        assert_eq!(parse_simulate_vram_mb(Some("6144"), None), (Some(6_144), None));
        assert_eq!(parse_simulate_vram_mb(Some(" 8192 "), None), (Some(8_192), None));
        assert_eq!(parse_simulate_vram_mb(None, Some("6144")), (Some(6_144), None));
        assert_eq!(parse_simulate_vram_mb(Some("1024"), None), (Some(1_024), None));
        assert_eq!(parse_simulate_vram_mb(Some("1048576"), None), (Some(1_048_576), None));
        // Primary XIAOHU_ wins over VICTORY_ alias, including explicit off.
        assert_eq!(parse_simulate_vram_mb(Some("6144"), Some("8192")), (Some(6_144), None));
        assert_eq!(parse_simulate_vram_mb(Some("0"), Some("6144")), (None, None));
        assert_eq!(parse_simulate_vram_mb(Some("off"), Some("6144")), (None, None));
        // Invalid values return None + warning payload (never crash or simulate 1 MiB).
        for bad in ["1", "512", "1023", "1048577", "-6144", "6gb", "abc"] {
            let (mb, warn) = parse_simulate_vram_mb(Some(bad), None);
            assert_eq!(mb, None, "bad={bad}");
            assert_eq!(warn, Some(("XIAOHU_SIMULATE_VRAM_MB", bad.to_owned())), "bad={bad}");
        }
        let (mb, warn) = parse_simulate_vram_mb(None, Some("512"));
        assert_eq!(mb, None);
        assert_eq!(warn, Some(("VICTORY_SIMULATE_VRAM_MB", "512".to_owned())));
    }

    #[test]
    fn simulate_vram_caps_dedicated_budget_and_downstream_decisions() {
        const MIB: u64 = 1 << 20;
        let real_vram_mb = 12_288u64;
        let real_vram_bytes = real_vram_mb * MIB;
        let real_budget_bytes = 11_242 * MIB;

        // Off: exact physical values untouched.
        assert_eq!(cap_dedicated_mb_with(real_vram_mb, None), real_vram_mb);
        assert_eq!(cap_dedicated_bytes_with(real_vram_bytes, None), real_vram_bytes);
        assert_eq!(cap_dxgi_budget_bytes_with(real_budget_bytes, None), real_budget_bytes);

        // Unknown / zero values are never inflated.
        assert_eq!(cap_dedicated_mb_with(0, Some(6_144)), 0);
        assert_eq!(cap_dedicated_bytes_with(0, Some(6_144)), 0);
        assert_eq!(cap_dxgi_budget_bytes_with(0, Some(6_144)), 0);

        // Simulating a larger card than physical never inflates a smaller physical card.
        assert_eq!(cap_dedicated_mb_with(6_144, Some(12_288)), 6_144);
        assert_eq!(cap_dxgi_budget_bytes_with(5_152 * MIB, Some(6_144)), 5_152 * MIB);

        // 6 GB simulation on a 12 GB 4070:
        let sim6_mb = cap_dedicated_mb_with(real_vram_mb, Some(6_144));
        let sim6_bytes = cap_dedicated_bytes_with(real_vram_bytes, Some(6_144));
        let sim6_budget = cap_dxgi_budget_bytes_with(real_budget_bytes, Some(6_144));
        assert_eq!(sim6_mb, 6_144);
        assert_eq!(sim6_bytes, 6_144 * MIB);
        assert_eq!(simulated_dxgi_budget_mb_for(6_144), 5_160);
        assert_eq!(sim6_budget, 5_160 * MIB);

        // SelectedAdapterInfo classifies the 12 GB card as Tight8Gb (2x FG cap).
        let sel6 = SelectedAdapterInfo::from_parts_with_sim(
            "Test 12GB".to_owned(),
            real_vram_bytes,
            LUID { LowPart: 1, HighPart: 0 },
            Some(6_144),
        );
        assert_eq!(sel6.dedicated_mb(), 6_144);
        assert_eq!(sel6.tier, VramTier::Tight8Gb);
        assert_eq!(sel6.tier.recommended_fg_cap(), 2);

        // Texture heap allocator selects 32 MiB small-card blocks instead of 64 MiB.
        assert_eq!(crate::texheap::block_for(real_vram_bytes), crate::texheap::BLOCK);
        assert_eq!(crate::texheap::block_for(sim6_bytes), crate::texheap::SMALL_CARD_BLOCK);

        // Strict alias-pool sharing defaults OFF for simulated 6 GB and ON for simulated 8 GB.
        assert_eq!(
            crate::perf_flags::decide_alias_share_strict(None, Some(sim6_mb)),
            (false, crate::perf_flags::AliasShareStrictReason::CardVramUnder8Gb)
        );
        let sim8_mb = cap_dedicated_mb_with(real_vram_mb, Some(8_192));
        assert_eq!(
            crate::perf_flags::decide_alias_share_strict(None, Some(sim8_mb)),
            (true, crate::perf_flags::AliasShareStrictReason::CardVramAtLeast8Gb)
        );

        // Off-frame background allocation defaults OFF for simulated 6 GB and 8 GB,
        // and ON for simulated 12 GB (and 10 GB+, i.e. >= 9,216 MiB).
        assert_eq!(
            crate::perf_flags::decide_alloc_off_frame(None, Some(sim6_mb)),
            (false, crate::perf_flags::AllocOffFrameReason::AutoVramUnder10Gb)
        );
        assert_eq!(
            crate::perf_flags::decide_alloc_off_frame(None, Some(sim8_mb)),
            (false, crate::perf_flags::AllocOffFrameReason::AutoVramUnder10Gb)
        );
        let sim12_mb = cap_dedicated_mb_with(16_384, Some(12_288));
        assert_eq!(sim12_mb, 12_288);
        assert_eq!(
            crate::perf_flags::decide_alloc_off_frame(None, Some(sim12_mb)),
            (true, crate::perf_flags::AllocOffFrameReason::AutoVramAtLeast10Gb)
        );

        // 12 GB Series X profile turns OFF under simulated 6 GB (budget 5,160 < 9,500 MiB).
        assert!(crate::cardmem::decide_card12_profile(
            None,
            crate::console::Console::SeriesX,
            Some(real_budget_bytes),
        ));
        assert!(!crate::cardmem::decide_card12_profile(
            None,
            crate::console::Console::SeriesX,
            Some(sim6_budget),
        ));

        // cardmem small-card target applies (< 7.5 GiB budget -> 5,160 - 512 = 4,648 MiB).
        let figs = crate::cardmem::Figures {
            budget: sim6_budget,
            system: sim6_budget,
            used: 0,
        };
        assert_eq!(figs.target(), (5_160 - 512) * MIB);
    }

    #[test]
    fn simulate_vram_startup_init_logs_once_and_caps_helpers() {
        use std::process::Command;
        use std::sync::{Arc, Mutex};

        const CHILD: &str = "XIAOHU_TEST_SIM_VRAM_CHILD";
        const EXPECT_MB: &str = "XIAOHU_TEST_SIM_VRAM_EXPECT_MB";
        const EXPECT_WARN: &str = "XIAOHU_TEST_SIM_VRAM_EXPECT_WARN";

        if std::env::var(CHILD).as_deref() != Ok("1") {
            let current = std::thread::current();
            let test = current.name().unwrap();
            let cases: &[(Option<&str>, Option<&str>, u64, bool)] = &[
                (None, None, 0, false),
                (Some("0"), None, 0, false),
                (Some("off"), None, 0, false),
                (Some("6144"), None, 6_144, false),
                (None, Some("6144"), 6_144, false),
                (Some("8192"), Some("6144"), 8_192, false),
                (Some("512"), None, 0, true),
            ];
            for &(primary, alias, expect_mb, expect_warn) in cases {
                let mut child = Command::new(std::env::current_exe().unwrap());
                child
                    .args(["--exact", test])
                    .env(CHILD, "1")
                    .env(EXPECT_MB, expect_mb.to_string())
                    .env(EXPECT_WARN, if expect_warn { "1" } else { "0" })
                    .env_remove("XIAOHU_SIMULATE_VRAM_MB")
                    .env_remove("VICTORY_SIMULATE_VRAM_MB");
                if let Some(v) = primary {
                    child.env("XIAOHU_SIMULATE_VRAM_MB", v);
                }
                if let Some(v) = alias {
                    child.env("VICTORY_SIMULATE_VRAM_MB", v);
                }
                assert!(
                    child.status().unwrap().success(),
                    "child failed for primary={primary:?} alias={alias:?} expect_mb={expect_mb} expect_warn={expect_warn}"
                );
            }
            return;
        }

        let expect_mb: u64 = std::env::var(EXPECT_MB).unwrap().parse().unwrap();
        let expect_warn = std::env::var(EXPECT_WARN).as_deref() == Ok("1");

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

        // Reading simulated_vram_mb before init_simulate_vram (as prepare_hardware_profile does)
        // latches silently without emitting any log line.
        let expected = (expect_mb > 0).then_some(expect_mb);
        assert_eq!(simulated_vram_mb(), expected);
        assert_eq!(writes.load(std::sync::atomic::Ordering::Relaxed), 0);

        // init_simulate_vram logs exactly once even when called repeatedly.
        init_simulate_vram();
        init_simulate_vram();
        assert_eq!(writes.load(std::sync::atomic::Ordering::Relaxed), 1);

        let logged = String::from_utf8(bytes.lock().unwrap().clone()).unwrap();
        if let Some(mb) = expected {
            let expected_msg = format!("simulated card {mb} MiB");
            assert!(
                logged.contains(&expected_msg),
                "expected `{expected_msg}` in log: {logged}"
            );
            assert_eq!(cap_dedicated_mb(12_288), mb);
            assert_eq!(cap_dedicated_bytes(12_288 << 20), mb << 20);
            assert_eq!(
                cap_dxgi_budget_bytes(11_242 << 20),
                simulated_dxgi_budget_mb_for(mb) << 20
            );
        } else {
            assert_eq!(cap_dedicated_mb(12_288), 12_288);
            assert_eq!(cap_dedicated_bytes(12_288 << 20), 12_288 << 20);
            assert_eq!(cap_dxgi_budget_bytes(11_242 << 20), 11_242 << 20);
            if expect_warn {
                assert!(logged.contains("WARN"), "expected WARN in log: {logged}");
            } else {
                assert!(
                    logged.contains("simulated card: off"),
                    "expected off line in log: {logged}"
                );
            }
        }
    }

    #[test]
    fn display_size_prefers_xiaohu_over_victory_and_defaults_to_4k() {
        assert_eq!(resolve_display_size(None, None), (3840, 2160));
        assert_eq!(resolve_display_size(Some("2560x1440"), Some("1920x1080")), (2560, 1440));
        assert_eq!(resolve_display_size(None, Some("1920x1080")), (1920, 1080));
        assert_eq!(resolve_display_size(Some("  "), Some("1920x1080")), (1920, 1080));
        assert_eq!(resolve_display_size(Some("borderless"), None), (3840, 2160));
    }
}
