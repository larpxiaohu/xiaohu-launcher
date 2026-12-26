//! A stand-in for the indirect light the title traces rays for when hardware
//! ray tracing is off (`!xiaohu_shader::emit::hw_rt()`).
//!
//! Licensed under GPL-3.0-or-later.
//!
//! When hardware ray tracing is off, the title's rays find nothing. Its
//! program that resolves the diffuse light of its screen probes
//! (`CS_ScreenProbes_TemporalResolve_*`) then leaves the sky's light outdoors,
//! nothing indoors (walls are black where no lamp or sun reaches) and, in
//! blocks of the picture's tiles, what the probes' memory held. Right after
//! that program the light is raised to an estimate and bounded by a multiple
//! of it.
//!
//! The estimate is worked out from the frame itself, so it follows the hour,
//! the room and its lamps: the light the visible surfaces send out (kept by
//! `CS_CacheScreenSpaceRadiance` the frame before) is averaged in 64x36 cells,
//! and every point gets the mean of the cells weighted by the share of its
//! surroundings they cover, as a directional value (first-order harmonics at
//! 160x90 points, taken between them by depth).
//!
//! Every control accepts both `XIAOHU_*` and `VICTORY_*` environment variable
//! names (`XIAOHU_*` takes precedence when both are set), and every RT-off
//! stand-in and indoor white-bloom fix turns off automatically whenever
//! `xiaohu_shader::emit::hw_rt()` is true:
//!
//! - `XIAOHU_AMBIENT` / `VICTORY_AMBIENT`:
//!   - unset: `0.8` when `!hw_rt()` (default ON when RT is off).
//!   - `0` / `off` / `false`: disabled.
//!   - a positive number: that share of the estimate (`1`: all of it).
//!   - `constant:<level>`: a constant ambient level shaded in creases.
//! - `XIAOHU_INDOOR_BLOOM_FIX` / `VICTORY_INDOOR_BLOOM_FIX`:
//!   - default OFF (`false`; opt-in via `=1` / `on` / `true` when `!hw_rt()`,
//!     strictly OFF when `hw_rt()` is true). When enabled, applies the
//!     aggressive indoor white-bloom overrides (`AMBIENT_ONCE=1`,
//!     `INDOOR_BLOOM_CAP`, `AMBIENT_MOST=1.5`, `AMBIENT_HOLD=0.5`,
//!     `AMBIENT_GUARD=1`, `AMBIENT_AIR=1.5`, `AMBIENT_AIR_ROOM=1`,
//!     `AMBIENT_FILTER=2`, `AMBIENT_REFLECT=3`). When left off, outdoor and
//!     indoor scenes use the clean proven defaults (`AMBIENT=0.8`,
//!     `AMBIENT_MOST=4.0`, `MEAN_SHARE=0.2`, `AMBIENT_HOLD=0.0`,
//!     `AMBIENT_FILTER=0`, `AMBIENT_ALPHA=0.0`, `AMBIENT_REFLECT=0.0`,
//!     `AMBIENT_FAST=1`).
//! - `XIAOHU_RAYMISS_KEEP` / `VICTORY_RAYMISS_KEEP`:
//!   - unset / `1` / `true` / `on`: keeps `CS_RayMiss` always (default).
//!   - `0` / `off` / `rt`: skips opaque `CS_RayMiss` when `!hw_rt()`,
//!     keeps when `hw_rt()`.
//! - `XIAOHU_RT_SHADOW_SKIP` / `VICTORY_RT_SHADOW_SKIP`:
//!   - default `0` (`false`; opt-in via `1` / `true` / `on` when `!hw_rt()`,
//!     strictly off when `hw_rt()` is true).
//! - `XIAOHU_AMBIENT_ALPHA` / `VICTORY_AMBIENT_ALPHA=<multiple>`:
//!   - default `0` (opt-in when `!hw_rt()`, strictly off when `hw_rt()` is true).
//! - `XIAOHU_AMBIENT_FILTER` / `VICTORY_AMBIENT_FILTER`:
//!   - `0` none (default); `1` magenta and deep blue; `2` neon green too.
//! - `XIAOHU_PROBE_NEUTRAL` / `VICTORY_PROBE_NEUTRAL=<level>`:
//!   - replaces diffuse screen-probe light with neutral irradiance (capped at 2).
//! - `XIAOHU_AMBIENT_SHADE` / `VICTORY_AMBIENT_SHADE=<strength>,<radius>`
//!   - default `0,0.6` (crease AO off, avoiding noisy dark blotches under
//!     vehicles and depth edges; set e.g. `1.0,0.6` or `1.0` to re-enable).
//! - `XIAOHU_AMBIENT_SPECULAR` / `VICTORY_AMBIENT_SPECULAR=<share>[,<sky>[,<cap>]]`
//! - `XIAOHU_AMBIENT_SPECULAR_ALPHA` / `VICTORY_AMBIENT_SPECULAR_ALPHA`
//! - `XIAOHU_AMBIENT_SPECULAR_BOUND` / `VICTORY_AMBIENT_SPECULAR_BOUND`
//! - `XIAOHU_REFLECT_MISS_SEED` / `VICTORY_REFLECT_MISS_SEED`
//! - `XIAOHU_INDOOR_LIGHT` / `VICTORY_INDOOR_LIGHT`:
//!   - sky-occlusion-aware RT-off indoor reflection stand-in (strictly off when
//!     `hw_rt()` is true). Uses the title's own pre-raise diffuse screen-probe
//!     sky visibility to replace leaked outdoor sky/sun radiance in `CS_RayMiss`
//!     indoors while leaving outdoor daylight and night reflections intact.
//! - `XIAOHU_AMBIENT_ROOM_FIX` / `VICTORY_AMBIENT_ROOM_FIX`:
//!   - default ON when `!hw_rt()` (`=0` / `off` / `false` restores the previous
//!     behaviour exactly; strictly off when `hw_rt()` is true). Prevents indoor
//!     diffuse GI, indoor reflections, and volumetric fog inscattering from
//!     collapsing when lamps or windows rotate off-screen.
//! - `XIAOHU_AMBIENT_SUN_GUARD` / `VICTORY_AMBIENT_SUN_GUARD`:
//!   - default OFF (`=1` / `on` / `true` enables when `!hw_rt()`, strictly off
//!     when `hw_rt()` is true). Stops the RT-off diffuse stand-in from adding
//!     light on or in a coplanar halo around directly sunlit indoor patches, and
//!     closes the `title_open` / sky-cell-bleed reflection hole indoors.
//! - `XIAOHU_AMBIENT_ROOM_NEAR` / `VICTORY_AMBIENT_ROOM_NEAR`:
//!   - default OFF (`=1` / `on` / `true` enables when `!hw_rt()`, strictly off
//!     when `hw_rt()` is true). The room's remembered light is that of what is
//!     near: the sky and the street seen through a window are no part of it.
//! - `XIAOHU_AMBIENT_SUN_HALO` / `VICTORY_AMBIENT_SUN_HALO`:
//!   - default OFF (`=1` / `on` / `true` enables when `!hw_rt()`, strictly off
//!     when `hw_rt()` is true). A patch of sun lights no surface it lies in: no
//!     soft halo on the floor around it.

use std::ffi::{OsStr, OsString};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::s;

use crate::host::{HostList, host};

fn env_str(xiaohu: &str, victory: &str) -> Option<String> {
    std::env::var(xiaohu).ok().or_else(|| std::env::var(victory).ok())
}

fn env_os(xiaohu: &str, victory: &str) -> Option<OsString> {
    std::env::var_os(xiaohu).or_else(|| std::env::var_os(victory))
}

/// Programs of the title the stand-in follows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Role {
    /// Resolves the diffuse light.
    Resolve,
    /// Keeps the light visible surfaces send out.
    Radiance,
    /// Adds the lamps' light to what the air scatters (the last program
    /// that writes that volume before it is summed up along the view).
    Air,
    /// Filters the light transparent surfaces and particles get, a volume
    /// before the eye (`CS_SpatialFilterAlpha`; opt-in via `AMBIENT_ALPHA`).
    Alpha,
    /// Writes the title's glossy opaque reflections history
    /// (`CS_TemporalResolve2_Opaque*` / `CS_TemporalResolveOpaque*`;
    /// `AMBIENT_REFLECT` / `INDOOR_BLOOM_FIX`).
    Reflect,
    /// Gives the reflection rays that found nothing the sky's light
    /// (`CS_RayMiss`, not `CS_RayMiss_Volumetrics` nor the screen probes').
    Miss,
}

/// The 34 unoccluded RT traced-shadow compute shader hashes skipped when
/// hardware ray tracing is off and [`rt_shadow_skip`] is enabled (sorted for
/// binary search).
const RT_SHADOW_HASHES: [&str; 34] = [
    "0275bde6a28e48ad",
    "08ef61b38bdc988b",
    "1250dc0656b3c091",
    "17829ac71aab4e8d",
    "221925bf9ed4e06e",
    "22f3f0f74693bff9",
    "43ce3255529b200a",
    "534b3645dd344ab2",
    "693d1d787d4a22eb",
    "7ec122fc9eedf367",
    "813783478ebb80e6",
    "881646f629ed5b13",
    "9701445db7a7e2f9",
    "9ad3577822ed8af2",
    "a0544eac81df1fc8",
    "a1b20bc47e3c9597",
    "a1e563ed5a217ebb",
    "a41f0b553a07e79d",
    "a96bb7e19625fc8d",
    "afeea48bbb9913ad",
    "b1e1f8b58b12a8bb",
    "b53dd5baea7ac7da",
    "ba263b6ab4b6d619",
    "c2d3fdeffa839418",
    "c331a83aa58c3d33",
    "d2f4f8e0e2610d8c",
    "d4c32d1ea3b676be",
    "d50c03da6d935d87",
    "e8c962358d862e3f",
    "e9c39e7efe3c508d",
    "f656e96a62bb116b",
    "fb515ca95d694c18",
    "ff6a098566877642",
    "ffd9788ba9fec033",
];

/// Whether `hash` (the 16-hex-char BLAKE3 shader identifier on
/// `pipeline::Shader::hash`) is one of the 34 unoccluded RT traced-shadow
/// compute shaders.
#[inline]
pub(crate) fn is_rt_shadow_hash(hash: &str) -> bool {
    RT_SHADOW_HASHES.binary_search(&hash).is_ok()
}

/// Matches a compute shader's [`Role`] from its 16-hex-char BLAKE3 hash.
pub(crate) fn role_by_hash(hash: &str) -> Option<Role> {
    role_by_hash_with_opts(hash, alpha() > 0.0, reflect_cap() > 0.0)
}

fn role_by_hash_with_opts(hash: &str, alpha_on: bool, reflect_on: bool) -> Option<Role> {
    match hash {
        // CS_ScreenProbes_TemporalResolve* (6 variants)
        "2bed88a03a2f5558"
        | "2fc5d11ece80c884"
        | "34fb51b8a0312e82"
        | "3b4f6eb5edb79848"
        | "5053352ac4370ca1"
        | "cf76630573822d04" => Some(Role::Resolve),
        // CS_CacheScreenSpaceRadiance_eed2fc35
        "e6d8226a6870f577" => Some(Role::Radiance),
        // CS_AccumulateLocalLightInscatteringVolume_7e2f5eef
        "b7de1a805fbbac3c" => Some(Role::Air),
        // CS_SpatialFilterAlpha_08e7839f
        "0b922bb75dab88ed" if alpha_on => Some(Role::Alpha),
        // CS_TemporalResolveOpaque* / CS_TemporalResolve2_Opaque* (4 variants)
        "3c9d23fa83d63d43" | "4031c6c05fa7ec48" | "71883e40620a567a" | "81c535cf85fd9fd5"
            if reflect_on =>
        {
            Some(Role::Reflect)
        }
        // CS_RayMiss_de6b91a6 (volumetrics CS_RayMiss_Volumetrics excluded)
        "06bb6e728c7c99bf" => Some(Role::Miss),
        _ => None,
    }
}

/// The program's part in this, by its name in the shader container.
#[allow(dead_code)]
pub(crate) fn role(container: &[u8]) -> Option<Role> {
    role_with_opts(container, alpha() > 0.0, reflect_cap() > 0.0)
}

#[cfg_attr(not(test), allow(dead_code))]
fn role_with_opts(container: &[u8], alpha_on: bool, reflect_on: bool) -> Option<Role> {
    let has = |name: &[u8]| container.windows(name.len()).any(|w| w == name);
    if has(b"CS_ScreenProbes_TemporalResolve") {
        Some(Role::Resolve)
    } else if has(b"CS_CacheScreenSpaceRadiance") {
        Some(Role::Radiance)
    } else if has(b"CS_AccumulateLocalLightInscatteringVolume") {
        Some(Role::Air)
    } else if alpha_on && has(b"CS_SpatialFilterAlpha") {
        Some(Role::Alpha)
    } else if reflect_on
        && (has(b"CS_TemporalResolve2_Opaque") || has(b"CS_TemporalResolveOpaque"))
    {
        Some(Role::Reflect)
    } else if is_miss(container) {
        Some(Role::Miss)
    } else {
        None
    }
}

/// `CS_RayMiss_` and the eight hex digits of a variant's hash.
#[cfg_attr(not(test), allow(dead_code))]
fn is_miss(container: &[u8]) -> bool {
    const NAME: &[u8] = b"CS_RayMiss_";
    container.windows(NAME.len() + 9).any(|w| {
        w.starts_with(NAME)
            && w[NAME.len()..NAME.len() + 8].iter().all(u8::is_ascii_hexdigit)
            && w[NAME.len() + 8] == b'_'
    })
}

/// Where the resolve writes the diffuse light (`R9G9B9E5` as 32-bit integers)
/// and reads the scene's depth, and where the other writes the light of
/// visible surfaces: root parameter and place in its table, in dwords.
pub(crate) const LIGHT: (u8, u32) = (1, 176);
pub(crate) const DEPTH: (u8, u32) = (0, 464);
pub(crate) const RADIANCE: (u8, u32) = (1, 16);
/// Where the light the air scatters is.
pub(crate) const AIR: (u8, u32) = (1, 32);
/// Where `CS_SpatialFilterAlpha` writes the light of transparent surfaces and
/// particles (a 3D volume of `R11G11B10_FLOAT`).
pub(crate) const ALPHA: (u8, u32) = (1, 24);
/// Where `CS_TemporalResolve2_Opaque_FrameStatistics` (`71883e40620a567a`)
/// writes the opaque glossy reflection outputs (packed `R9G9B9E5` in
/// `R32_UINT` at `(1, 144)` and float `R11G11B10_FLOAT` at `(1, 128)`).
pub(crate) const REFLECT_PACKED: (u8, u32) = (1, 144);
pub(crate) const REFLECT_FLOAT: (u8, u32) = (1, 128);
/// Where the miss program writes the reflected light (`R11G11B10`, half the
/// picture's size) and where it reads the depth it is given (a 32-bit depth
/// of the picture's size).
pub(crate) const MISS_LIGHT: (u8, u32) = (1, 104);
pub(crate) const MISS_DEPTH: (u8, u32) = (0, 1000);
/// The miss program's first root constant: which surfaces its rays are of.
pub(crate) const MISS_OPAQUE: u32 = 0;
pub(crate) const MISS_ALPHA: u32 = 1;

const DEFAULT_AMBIENT_LEVEL: f32 = 0.8;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Set {
    Off,
    Estimate(f32),
    Constant(f32),
}

fn parse(set: &str) -> Set {
    let set = set.trim();
    let number = |t: &str| t.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0);
    match set.strip_prefix("constant:") {
        Some(level) => number(level).map_or(Set::Off, Set::Constant),
        None => number(set).map_or(Set::Off, Set::Estimate),
    }
}

fn set_from(raw: Option<&str>, hw_rt: bool) -> Set {
    if hw_rt {
        return Set::Off;
    }
    match raw {
        None => Set::Estimate(DEFAULT_AMBIENT_LEVEL),
        Some(s) => parse(s),
    }
}

fn set() -> Set {
    static SET: OnceLock<Set> = OnceLock::new();
    *SET.get_or_init(|| {
        set_from(
            env_str("XIAOHU_AMBIENT", "VICTORY_AMBIENT").as_deref(),
            xiaohu_shader::emit::hw_rt(),
        )
    })
}

/// One RT-off picture switch's effective value and environment keys, for the
/// startup `in effect:` log block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PictureSwitch {
    pub name: &'static str,
    pub value: String,
    pub env_keys: (&'static str, &'static str),
    pub forced_by_rt: bool,
}

/// Effective values of every picture switch that changes the look when hardware
/// ray tracing is off (and whether hardware RT forces any of them off).
pub fn picture_switches() -> Vec<PictureSwitch> {
    let hw_rt = xiaohu_shader::emit::hw_rt();
    let fmt_f32 = |v: f32| {
        let s = format!("{v:.3}");
        s.trim_end_matches('0').trim_end_matches('.').to_owned()
    };
    let ambient_val = match set() {
        Set::Off => "off".to_owned(),
        Set::Estimate(v) => fmt_f32(v),
        Set::Constant(v) => format!("constant:{}", fmt_f32(v)),
    };
    let air_val = {
        let a = air();
        if a <= 0.0 { "off".to_owned() } else { fmt_f32(a) }
    };
    let spec_val = match specular() {
        None => "off".to_owned(),
        Some(sp) => format!("{},{},{}", fmt_f32(sp.share), fmt_f32(sp.sky), fmt_f32(sp.cap)),
    };
    let on_off = |b: bool| if b { "on".to_owned() } else { "off".to_owned() };
    vec![
        PictureSwitch {
            name: "ambient",
            value: ambient_val,
            env_keys: ("XIAOHU_AMBIENT", "VICTORY_AMBIENT"),
            forced_by_rt: hw_rt,
        },
        PictureSwitch {
            name: "ambient_air",
            value: air_val,
            env_keys: ("XIAOHU_AMBIENT_AIR", "VICTORY_AMBIENT_AIR"),
            forced_by_rt: hw_rt,
        },
        PictureSwitch {
            name: "ambient_specular",
            value: spec_val,
            env_keys: ("XIAOHU_AMBIENT_SPECULAR", "VICTORY_AMBIENT_SPECULAR"),
            forced_by_rt: hw_rt,
        },
        PictureSwitch {
            name: "ambient_guard",
            value: on_off(guard()),
            env_keys: ("XIAOHU_AMBIENT_GUARD", "VICTORY_AMBIENT_GUARD"),
            forced_by_rt: hw_rt,
        },
        PictureSwitch {
            name: "ambient_air_room",
            value: on_off(air_room() && !room_fix()),
            env_keys: ("XIAOHU_AMBIENT_AIR_ROOM", "VICTORY_AMBIENT_AIR_ROOM"),
            forced_by_rt: hw_rt,
        },
        PictureSwitch {
            name: "ambient_room_fix",
            value: on_off(room_fix()),
            env_keys: ("XIAOHU_AMBIENT_ROOM_FIX", "VICTORY_AMBIENT_ROOM_FIX"),
            forced_by_rt: hw_rt,
        },
        PictureSwitch {
            name: "ambient_sun_guard",
            value: on_off(sun_guard()),
            env_keys: ("XIAOHU_AMBIENT_SUN_GUARD", "VICTORY_AMBIENT_SUN_GUARD"),
            forced_by_rt: hw_rt,
        },
        PictureSwitch {
            name: "ambient_room_near",
            value: on_off(room_near()),
            env_keys: ("XIAOHU_AMBIENT_ROOM_NEAR", "VICTORY_AMBIENT_ROOM_NEAR"),
            forced_by_rt: hw_rt,
        },
        PictureSwitch {
            name: "ambient_sun_halo",
            value: on_off(sun_halo()),
            env_keys: ("XIAOHU_AMBIENT_SUN_HALO", "VICTORY_AMBIENT_SUN_HALO"),
            forced_by_rt: hw_rt,
        },
        PictureSwitch {
            name: "raymiss_keep",
            value: on_off(raymiss_keep()),
            env_keys: ("XIAOHU_RAYMISS_KEEP", "VICTORY_RAYMISS_KEEP"),
            forced_by_rt: hw_rt,
        },
        PictureSwitch {
            name: "bvh_miss",
            value: on_off(xiaohu_shader::emit::bvh_miss()),
            env_keys: ("XIAOHU_BVH_MISS", "VICTORY_BVH_MISS"),
            forced_by_rt: hw_rt,
        },
        PictureSwitch {
            name: "bvh_miss_shade",
            value: on_off(xiaohu_shader::emit::bvh_miss_shade()),
            env_keys: ("XIAOHU_BVH_MISS_SHADE", "VICTORY_BVH_MISS_SHADE"),
            forced_by_rt: hw_rt,
        },
        PictureSwitch {
            name: "nan_scrub",
            value: on_off(xiaohu_shader::emit::nan_scrub()),
            env_keys: ("XIAOHU_NAN_SCRUB", "VICTORY_NAN_SCRUB"),
            forced_by_rt: false,
        },
    ]
}

/// Whether a stand-in is on (for the diffuse light or for reflections):
/// strictly OFF whenever hardware ray tracing is active.
pub(crate) fn on() -> bool {
    !xiaohu_shader::emit::hw_rt()
        && (set() != Set::Off || specular().is_some() || indoor_light())
}

/// `XIAOHU_INDOOR_LIGHT` / `VICTORY_INDOOR_LIGHT`: sky-occlusion-aware RT-off
/// indoor reflection stand-in (default ON when `!hw_rt()`, strictly OFF
/// whenever `hw_rt()` is true; set `0` / `off` to disable). Uses the title's
/// own pre-raise diffuse screen-probe sky visibility
/// (`CS_ScreenProbes_TemporalResolve`) combined with the ray-miss-to-diffuse
/// ratio to replace unoccluded outdoor sky leaks indoors while leaving outdoor
/// daylight, sunset, and night reflections intact.
pub(crate) fn indoor_light() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = indoor_light_from(
            env_os("XIAOHU_INDOOR_LIGHT", "VICTORY_INDOOR_LIGHT").as_deref(),
            xiaohu_shader::emit::hw_rt(),
        );
        if on {
            tracing::info!(
                "sky-occlusion-aware RT-off indoor reflection stand-in enabled (XIAOHU_INDOOR_LIGHT)"
            );
        }
        on
    })
}

fn indoor_light_from(raw: Option<&OsStr>, hw_rt: bool) -> bool {
    !hw_rt && opt_bool(raw, true)
}

/// `XIAOHU_AMBIENT_ROOM_FIX` / `VICTORY_AMBIENT_ROOM_FIX`: keeps indoor room
/// diffuse light, reflections, and volumetric fog scattering from collapsing
/// when lamps or windows rotate off-screen (default ON when `!hw_rt()`,
/// `=0` / `off` / `false` restores the previous behaviour exactly; strictly
/// OFF whenever `hw_rt()` is true).
pub(crate) fn room_fix() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let hw_rt = xiaohu_shader::emit::hw_rt();
        let on = room_fix_from(
            env_os("XIAOHU_AMBIENT_ROOM_FIX", "VICTORY_AMBIENT_ROOM_FIX").as_deref(),
            hw_rt,
        );
        if !hw_rt {
            tracing::info!(
                on,
                "indoor ambient room-memory, fog inscattering, and far-weight fix (XIAOHU_AMBIENT_ROOM_FIX)"
            );
        }
        on
    })
}

fn room_fix_from(raw: Option<&OsStr>, hw_rt: bool) -> bool {
    !hw_rt && opt_bool(raw, true)
}

/// `XIAOHU_AMBIENT_SUN_GUARD` / `VICTORY_AMBIENT_SUN_GUARD`: guards directly
/// sunlit indoor patches from RT-off diffuse self-bounce halos/washout and
/// closes the `title_open` / sky-cell-bleed indoor reflection bypass (default
/// OFF; `=1` / `on` / `true` enables when `!hw_rt()`, strictly OFF whenever
/// `hw_rt()` is true).
pub(crate) fn sun_guard() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let hw_rt = xiaohu_shader::emit::hw_rt();
        let on = sun_guard_from(
            env_os("XIAOHU_AMBIENT_SUN_GUARD", "VICTORY_AMBIENT_SUN_GUARD").as_deref(),
            hw_rt,
        );
        if !hw_rt {
            tracing::info!(
                on,
                "indoor sunlit-patch diffuse halo & reflection sky-bypass guard (XIAOHU_AMBIENT_SUN_GUARD)"
            );
        }
        on
    })
}

fn sun_guard_from(raw: Option<&OsStr>, hw_rt: bool) -> bool {
    !hw_rt && opt_bool(raw, false)
}

/// `XIAOHU_AMBIENT_ROOM_NEAR` / `VICTORY_AMBIENT_ROOM_NEAR` (default OFF; `=1` /
/// `on` / `true` enables when `!hw_rt()`, strictly OFF whenever `hw_rt()` is
/// true): what the room's remembered light is the mean of.
///
/// `mean` takes all 64x36 cells alike, the sky and the street in a window among
/// them, which the kept light counts up to 20: a window over a tenth of the
/// picture makes the memory of a room at 0.1 about 1.5. [`room_fix`] then gives
/// every surface darker than that memory up to 65 % of it, and the indoor
/// reflections too: the room is milky while a window is in view, and dark again
/// once it is not. The same number is what a ray's sky light is held against
/// (`miss_meter`, `reflect_light_indoor`), so the window also hides the leak
/// those look for. With this on a cell counts by its distance, the sky not at
/// all, and a sun patch or lamp no more than four times what is usual there;
/// where nearly nothing is near, the plain mean stays. The ceiling on the
/// title's own light in `raise` stays that of the plain mean (kept in the
/// memory's alpha): outdoors that light is the sky's, about three times what
/// the surfaces send back and far more over dark ones, and a ceiling from the
/// surfaces alone would darken shaded streets. The cells' own light,
/// which the surroundings of a point are gathered from, is untouched. A cell of
/// sky in `sky_map` says nothing of the surfaces beside it, so it is left out
/// between cells unless there is nothing else.
pub(crate) fn room_near() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let hw_rt = xiaohu_shader::emit::hw_rt();
        let on = room_near_from(
            env_os("XIAOHU_AMBIENT_ROOM_NEAR", "VICTORY_AMBIENT_ROOM_NEAR").as_deref(),
            hw_rt,
        );
        if !hw_rt {
            tracing::info!(on, "the room's light without what windows show (XIAOHU_AMBIENT_ROOM_NEAR)");
        }
        on
    })
}

fn room_near_from(raw: Option<&OsStr>, hw_rt: bool) -> bool {
    !hw_rt && opt_bool(raw, xiaohu_core::menu_defaults::AMBIENT_ROOM_NEAR)
}

/// `XIAOHU_AMBIENT_SUN_HALO` / `VICTORY_AMBIENT_SUN_HALO` (default OFF; `=1` /
/// `on` / `true` enables when `!hw_rt()`, strictly OFF whenever `hw_rt()` is
/// true): the one rule of [`sun_guard`] that is about the halo.
///
/// `gather` gives a point the mean of the cells around it by their distance,
/// whichever way they lie. A patch of sun on a floor so lights the floor beside
/// it, which it cannot: they are one plane. On the picture that is a soft glow
/// half a metre wide and more around the patch, and too much light in it. With
/// this on, a cell far brighter than the room counts for a point only as far as
/// it stands above the point's own surface; walls and things beside the patch
/// keep its light. Nothing else changes: the room's memory, and no light is
/// taken away in `raise`, which is where [`sun_guard`] made squares.
pub(crate) fn sun_halo() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let hw_rt = xiaohu_shader::emit::hw_rt();
        let on = sun_halo_from(env_os("XIAOHU_AMBIENT_SUN_HALO", "VICTORY_AMBIENT_SUN_HALO").as_deref(), hw_rt);
        if !hw_rt {
            tracing::info!(on, "no halo around patches of sun (XIAOHU_AMBIENT_SUN_HALO)");
        }
        on
    })
}

fn sun_halo_from(raw: Option<&OsStr>, hw_rt: bool) -> bool {
    !hw_rt && opt_bool(raw, false)
}

/// `XIAOHU_AMBIENT_SPECULAR` / `VICTORY_AMBIENT_SPECULAR=<share>[,<sky>[,<cap>]]`:
/// reflections whose rays found nothing take `share` of the estimate along the
/// reflected direction instead of the sky's light; `sky` (0 to 1, 0 if not
/// given) stays the title's sky, made no brighter than `cap` times the
/// estimate (`cap` defaults to 1.0 when omitted). Unset or 0: disabled.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Specular {
    share: f32,
    sky: f32,
    cap: f32,
}

fn parse_specular(set: &str) -> Option<Specular> {
    let mut parts = set
        .split(',')
        .map(|t| t.trim().parse::<f32>().ok().filter(|v| v.is_finite()));
    let share = parts.next().flatten().filter(|v| *v > 0.0)?;
    let sky = parts.next().flatten().map_or(0.0, |v| v.clamp(0.0, 1.0));
    let cap = parts
        .next()
        .flatten()
        .filter(|v| *v > 0.0)
        .map_or(1.0, |v| v.clamp(0.1, 8.0));
    Some(Specular { share, sky, cap })
}

fn specular() -> Option<Specular> {
    static SET: OnceLock<Option<Specular>> = OnceLock::new();
    *SET.get_or_init(|| {
        if xiaohu_shader::emit::hw_rt() {
            return None;
        }
        env_str("XIAOHU_AMBIENT_SPECULAR", "VICTORY_AMBIENT_SPECULAR")
            .as_deref()
            .and_then(parse_specular)
    })
}

fn opt_bool(raw: Option<&OsStr>, default_on: bool) -> bool {
    match raw.and_then(|v| v.to_str()).map(str::trim) {
        Some("1") => true,
        Some(v) if v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("on") || v.eq_ignore_ascii_case("yes") => {
            true
        }
        Some("0") => false,
        Some(v) if v.eq_ignore_ascii_case("off") || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("no") => {
            false
        }
        _ => default_on,
    }
}

fn opt_pos_f32(raw: Option<&str>, default_val: f32, max_val: f32) -> f32 {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => default_val,
        Some(v) if v == "0" || v.eq_ignore_ascii_case("off") || v.eq_ignore_ascii_case("false") => 0.0,
        Some(v) => v
            .parse::<f32>()
            .ok()
            .filter(|x| x.is_finite() && *x > 0.0)
            .map_or(default_val, |x| x.min(max_val)),
    }
}

/// Master indoor white-bloom override bundle (`XIAOHU_INDOOR_BLOOM_FIX` /
/// `VICTORY_INDOOR_BLOOM_FIX`): default OFF (`false`; opt-in via `=1` / `on` /
/// `true` when `!xiaohu_shader::emit::hw_rt()`, strictly OFF when hardware RT
/// is active).
pub(crate) fn indoor_bloom_fix() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = indoor_bloom_fix_from(
            env_os("XIAOHU_INDOOR_BLOOM_FIX", "VICTORY_INDOOR_BLOOM_FIX").as_deref(),
            xiaohu_shader::emit::hw_rt(),
        );
        if on {
            tracing::info!(
                "indoor white-bloom & RT-OFF reflection/shadow fix enabled (XIAOHU_INDOOR_BLOOM_FIX)"
            );
        }
        on
    })
}

fn indoor_bloom_fix_from(fix: Option<&OsStr>, hw_rt: bool) -> bool {
    !hw_rt && opt_bool(fix, false)
}

/// Whether the 34 unoccluded RT traced-shadow compute shaders are skipped
/// (`XIAOHU_RT_SHADOW_SKIP` / `VICTORY_RT_SHADOW_SKIP`): strictly OFF when
/// `hw_rt()` is true; defaults to `false` (opt-in via `=1`) so aliased
/// transient shadow-mask UAVs are never left uninitialized.
pub(crate) fn rt_shadow_skip() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = rt_shadow_skip_from(
            env_os("XIAOHU_RT_SHADOW_SKIP", "VICTORY_RT_SHADOW_SKIP").as_deref(),
            xiaohu_shader::emit::hw_rt(),
        );
        if on {
            tracing::info!(
                "skipping unoccluded RT traced-shadow compute shaders while RT is off (XIAOHU_RT_SHADOW_SKIP)"
            );
        }
        on
    })
}

fn rt_shadow_skip_from(raw: Option<&OsStr>, hw_rt: bool) -> bool {
    !hw_rt && opt_bool(raw, false)
}

/// Whether `CS_RayMiss` for opaque surfaces is kept rather than skipped
/// (`XIAOHU_RAYMISS_KEEP` / `VICTORY_RAYMISS_KEEP`):
/// - Always `true` when `xiaohu_shader::emit::hw_rt()` is true (real RT rays).
/// - When RT is off: unset, `1`, `true`, `on` keep `CS_RayMiss` (the default
///   since v2.6: skipping it left some cars black); `0` / `off` / `false` /
///   `rt` skip opaque `CS_RayMiss` (transparent `MISS_ALPHA` and water layers
///   always run).
pub(crate) fn raymiss_keep() -> bool {
    static KEEP: OnceLock<bool> = OnceLock::new();
    *KEEP.get_or_init(|| {
        raymiss_keep_from(
            env_os("XIAOHU_RAYMISS_KEEP", "VICTORY_RAYMISS_KEEP").as_deref(),
            xiaohu_shader::emit::hw_rt(),
        )
    })
}

fn raymiss_keep_from(raw: Option<&OsStr>, hw_rt: bool) -> bool {
    if hw_rt {
        return true;
    }
    match raw.and_then(|v| v.to_str()).map(str::trim) {
        Some(v)
            if v == "0"
                || v.eq_ignore_ascii_case("false")
                || v.eq_ignore_ascii_case("off")
                || v.eq_ignore_ascii_case("no")
                || v.eq_ignore_ascii_case("rt") =>
        {
            false
        }
        _ => true,
    }
}

/// `XIAOHU_AMBIENT_FAST` / `VICTORY_AMBIENT_FAST`: 64-thread `[numthreads(8,8,1)]`
/// `groupshared`-tiled `gather`, reuses `Role::Resolve`'s per-frame `points` in
/// `Role::Miss`, and skips dead `u31` UAV reads when `sky == 0`. Default ON
/// (`=0` / `off` / `false` disables).
pub(crate) fn fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = fast_from(env_os("XIAOHU_AMBIENT_FAST", "VICTORY_AMBIENT_FAST").as_deref());
        if on {
            tracing::info!("fast tiled ambient gather and point reuse enabled (XIAOHU_AMBIENT_FAST)");
        }
        on
    })
}

fn fast_from(raw: Option<&OsStr>) -> bool {
    opt_bool(raw, true)
}

/// `XIAOHU_REFLECT_MISS_SEED` / `VICTORY_REFLECT_MISS_SEED` (off by default):
/// when `CS_RayMiss` for opaque/alpha surfaces is left out, seed `u31` with the
/// directional room-light estimate (`constant = 0.0`, no sky blend) before
/// `CS_ResolveScreenSpace` overwrites SSR hits.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum MissSeed {
    Off,
    All,
    OpaqueOnly,
}

pub(crate) fn reflect_miss_seed() -> MissSeed {
    static MODE: OnceLock<MissSeed> = OnceLock::new();
    *MODE.get_or_init(|| {
        if xiaohu_shader::emit::hw_rt() {
            return MissSeed::Off;
        }
        reflect_miss_seed_for(env_os("XIAOHU_REFLECT_MISS_SEED", "VICTORY_REFLECT_MISS_SEED").as_deref())
    })
}

fn reflect_miss_seed_for(env: Option<&OsStr>) -> MissSeed {
    match env.and_then(|v| v.to_str()).map(str::trim) {
        Some("1") => MissSeed::All,
        Some(v) if v.eq_ignore_ascii_case("opaque") => MissSeed::OpaqueOnly,
        _ => MissSeed::Off,
    }
}

pub(crate) fn miss_seed_covers(mode: MissSeed, layer: u32) -> bool {
    match mode {
        MissSeed::Off => false,
        MissSeed::All => matches!(layer, MISS_OPAQUE | MISS_ALPHA),
        MissSeed::OpaqueOnly => layer == MISS_OPAQUE,
    }
}

fn miss_params(specular: Option<Specular>, force_zero_sky: bool) -> Option<(f32, f32, f32)> {
    let Specular { share, sky, cap } = specular?;
    Some((share, if force_zero_sky { 0.0 } else { sky }, cap))
}

/// `XIAOHU_AMBIENT_GUARD` / `VICTORY_AMBIENT_GUARD`: guards ambient passes on
/// GPU readiness flags (`cells[CELLS].a`, `points[POINTS_READY].x`) instead of
/// CPU atomics.
pub(crate) fn guard() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = opt_bool(
            env_os("XIAOHU_AMBIENT_GUARD", "VICTORY_AMBIENT_GUARD").as_deref(),
            indoor_bloom_fix(),
        );
        if on {
            tracing::info!("ambient lighting guarded on GPU readiness (XIAOHU_AMBIENT_GUARD)");
        }
        on
    })
}

/// `XIAOHU_AMBIENT_AIR_ROOM` / `VICTORY_AMBIENT_AIR_ROOM`: caps near indoor
/// volumetric fog in `clear_air` to `min(room_luma, seen_luma)` instead of
/// `room_luma` alone.
fn air_room() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = opt_bool(
            env_os("XIAOHU_AMBIENT_AIR_ROOM", "VICTORY_AMBIENT_AIR_ROOM").as_deref(),
            indoor_bloom_fix(),
        );
        if on && !room_fix() {
            tracing::info!("indoor near-air room cap enabled (XIAOHU_AMBIENT_AIR_ROOM)");
        }
        on
    })
}

/// `XIAOHU_AMBIENT_HOLD` / `VICTORY_AMBIENT_HOLD=<0..0.9>`: weights slow room
/// mean higher and darkens 4x slower when bright lights rotate out of view.
fn hold() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| {
        let share = hold_from(
            env_str("XIAOHU_AMBIENT_HOLD", "VICTORY_AMBIENT_HOLD").as_deref(),
            indoor_bloom_fix(),
        );
        if share > 0.0 {
            tracing::info!(share, "the stand-in holds the room's light (XIAOHU_AMBIENT_HOLD)");
        }
        share
    })
}

fn hold_from(raw: Option<&str>, indoor_bloom_fix: bool) -> f32 {
    let def = if indoor_bloom_fix { 0.5 } else { 0.0 };
    opt_pos_f32(raw, def, 0.9)
}

/// `XIAOHU_AMBIENT_ALPHA` / `VICTORY_AMBIENT_ALPHA=<multiple>`: bounds
/// `CS_SpatialFilterAlpha` (3D indoor transparent/dust/particle light volume at
/// `(1, 24)`) by a multiple of local room light. Defaults to `0.0` (opt-in) so
/// outdoor transmissive glass lamps and hair alpha scattering are not
/// over-clamped; strictly off when `hw_rt()` is true.
fn alpha() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| {
        let val = alpha_from(
            env_str("XIAOHU_AMBIENT_ALPHA", "VICTORY_AMBIENT_ALPHA").as_deref(),
            xiaohu_shader::emit::hw_rt(),
        );
        if val > 0.0 {
            tracing::info!(val, "bounding transparent/particle volume light (XIAOHU_AMBIENT_ALPHA)");
        }
        val
    })
}

fn alpha_from(raw: Option<&str>, hw_rt: bool) -> f32 {
    if hw_rt {
        return 0.0;
    }
    opt_pos_f32(raw, 0.0, 16.0)
}

/// `XIAOHU_AMBIENT_REFLECT` / `VICTORY_AMBIENT_REFLECT=<multiple>`: scrubs
/// NaN/Inf and clamps runaway specular reflection spikes written by
/// `CS_TemporalResolve2_Opaque*` / `CS_TemporalResolveOpaque*` (`Role::Reflect`).
fn reflect_cap() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| {
        reflect_cap_from(
            env_str("XIAOHU_AMBIENT_REFLECT", "VICTORY_AMBIENT_REFLECT").as_deref(),
            indoor_bloom_fix(),
        )
    })
}

fn reflect_cap_from(raw: Option<&str>, indoor_bloom_fix: bool) -> f32 {
    let def = if indoor_bloom_fix { 3.0 } else { 0.0 };
    opt_pos_f32(raw, def, 16.0)
}

/// `XIAOHU_AMBIENT_MOST` / `VICTORY_AMBIENT_MOST=<multiple>`: ceiling on the
/// title's `CS_ScreenProbes_TemporalResolve` leftover (`was`) relative to the
/// stand-in estimate (`found`).
fn most() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| {
        most_from(
            env_str("XIAOHU_AMBIENT_MOST", "VICTORY_AMBIENT_MOST").as_deref(),
            indoor_bloom_fix(),
        )
    })
}

fn most_from(raw: Option<&str>, indoor_bloom_fix: bool) -> f32 {
    let def = if indoor_bloom_fix { 1.5 } else { 4.0 };
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => def,
        Some(v) => v
            .parse::<f32>()
            .ok()
            .filter(|x| x.is_finite() && *x >= 0.0)
            .map_or(def, |x| x.min(16.0)),
    }
}

/// `XIAOHU_AMBIENT_ONCE` / `VICTORY_AMBIENT_ONCE`: one bounce of the light the
/// title's own lighting put there, breaking positive feedback near pale walls.
fn once() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        opt_bool(
            env_os("XIAOHU_AMBIENT_ONCE", "VICTORY_AMBIENT_ONCE").as_deref(),
            indoor_bloom_fix(),
        )
    })
}

/// The most the air scatters, as a multiple of the light around
/// (`XIAOHU_AMBIENT_AIR` / `VICTORY_AMBIENT_AIR=<multiple>`; default `1.5`
/// under `indoor_bloom_fix()`, `=0` disables).
fn air() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| {
        let def = if indoor_bloom_fix() { 1.5 } else { 0.0 };
        opt_pos_f32(
            env_str("XIAOHU_AMBIENT_AIR", "VICTORY_AMBIENT_AIR").as_deref(),
            def,
            16.0,
        )
    })
}

/// Opt-in chromatic probe-garbage scrub (`XIAOHU_AMBIENT_CHROMA_SCRUB` /
/// `VICTORY_AMBIENT_CHROMA_SCRUB=1`; off by default).
fn chroma_scrub() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        chroma_scrub_for(env_os("XIAOHU_AMBIENT_CHROMA_SCRUB", "VICTORY_AMBIENT_CHROMA_SCRUB").as_deref())
    })
}

fn chroma_scrub_for(env: Option<&OsStr>) -> bool {
    env.is_some_and(|v| v == "1")
}

/// Which colours of what the probes' memory held are taken as garbage and
/// dropped (`XIAOHU_AMBIENT_FILTER` / `VICTORY_AMBIENT_FILTER`):
/// `0` none; `1` magenta and deep blue; `2` neon green too
/// (`green > 1.8 * max(r, b) && g > 0.05`). Defaults to `0` (so green hedges
/// and blue ocean are not zeroed), or `2` under opt-in `indoor_bloom_fix()`.
fn ambient_filter() -> u32 {
    static SET: OnceLock<u32> = OnceLock::new();
    *SET.get_or_init(|| {
        let raw = env_str("XIAOHU_AMBIENT_FILTER", "VICTORY_AMBIENT_FILTER");
        let default_kinds = default_ambient_filter(indoor_bloom_fix());
        let kinds = parse_ambient_filter(raw.as_deref(), default_kinds);
        if raw.is_some() || kinds != 0 {
            tracing::info!(
                kinds,
                "probe colours taken as garbage: 0 none, 1 magenta and deep blue, 2 neon green too (XIAOHU_AMBIENT_FILTER)"
            );
        }
        kinds
    })
}

fn default_ambient_filter(indoor_bloom_fix: bool) -> u32 {
    if indoor_bloom_fix { 2 } else { 0 }
}

fn parse_ambient_filter(raw: Option<&str>, default_kinds: u32) -> u32 {
    raw.and_then(|v| v.trim().parse::<u32>().ok())
        .filter(|&v| v <= 2)
        .unwrap_or(default_kinds)
}

/// Encodes `chroma_scrub` and `ambient_filter` into `words[12]` of `SOURCE`
/// without changing the root signature:
/// - bit 0 (`1`): `AMBIENT_CHROMA_SCRUB=1` (acid-green `>2.5x`, cyan `<0.35x`)
/// - bit 1 (`2`): `AMBIENT_FILTER=2` (neon-green `>1.8x` probe/reflection garbage)
/// - bit 2 (`4`): `AMBIENT_FILTER=0` (disable default magenta/deep-blue drop)
fn probe_filter_flags(chroma: bool, filter: u32) -> u32 {
    let mut flags = u32::from(chroma);
    if filter >= 2 {
        flags |= 2;
    } else if filter == 0 {
        flags |= 4;
    }
    flags
}

/// Strength and radius of the creases' shade (`XIAOHU_AMBIENT_SHADE` /
/// `VICTORY_AMBIENT_SHADE=<strength>,<radius>`; default `0.0,0.6`, opt-in to
/// avoid noisy dark blotches under vehicles and depth edges).
fn shade_from(raw: Option<&str>) -> [f32; 2] {
    let mut shade = [0.0, 0.6];
    if let Some(set) = raw {
        for (to, v) in shade.iter_mut().zip(set.split(',')) {
            if let Ok(v) = v.trim().parse::<f32>()
                && v.is_finite()
                && v >= 0.0
            {
                *to = v;
            }
        }
    }
    shade
}

fn shade() -> [f32; 2] {
    static SET: OnceLock<[f32; 2]> = OnceLock::new();
    *SET.get_or_init(|| shade_from(env_str("XIAOHU_AMBIENT_SHADE", "VICTORY_AMBIENT_SHADE").as_deref()))
}

/// Whether `Role::Miss` also covers the alpha layer (`XIAOHU_AMBIENT_SPECULAR_ALPHA` /
/// `VICTORY_AMBIENT_SPECULAR_ALPHA`; default ON, `=0` disables).
pub(crate) fn specular_alpha() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !env_str("XIAOHU_AMBIENT_SPECULAR_ALPHA", "VICTORY_AMBIENT_SPECULAR_ALPHA")
            .is_some_and(|v| v.trim() == "0")
    })
}

const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=13, b0), DescriptorTable(SRV(t0, flags=DESCRIPTORS_VOLATILE)), DescriptorTable(UAV(u0)), UAV(u1), UAV(u2)"
#define CX 64
#define CY 36
#define CELLS (CX * CY)
#define PX 160
#define PY 90
#define POINTS_READY (PX * PY * 3)
#define POINTS_SKY (POINTS_READY + 1)
#ifdef AMBIENT_SUN_HALO
// The mean of a point as it is without that switch, for `sky_map`.
#define POINTS_PLAIN (POINTS_SKY + CELLS)
#endif
cbuffer Set : register(b0) {
    float level; float constant; float strength; float radius;
    float near; float tan_y; uint width; uint height;
    float follow; float most; float air; float once;
    uint chroma_scrub;
};
Texture2D<float> depth : register(t0);
// Cells: the light they send out (then, at CELLS, the slow mean), from
// CELLS + 1 on where they are, from SHARES on the share of the title's own
// light at each of the 25 places of a cell the keep reads (x; y: written).
#define SHARES (2 * CELLS + 1)
RWStructuredBuffer<float4> cells : register(u1);
// Three a point: red, green and blue, each a mean and a direction.
RWStructuredBuffer<float4> points : register(u2);
static const float3 LUMA = float3(0.2126, 0.7152, 0.0722);
#ifdef HOLD
static const float MEAN_SHARE = HOLD;
#else
static const float MEAN_SHARE = 0.2;
#endif

// The point seen at a texel, in metres from the eye (x right, y up, z away).
float3 seen(int2 p, float2 size) {
    float d = depth.Load(int3(clamp(p, int2(0, 0), int2(size) - 1), 0));
    float z = min(near / max(d, 1e-7), 1000.0);
    float2 ndc = (float2(p) + 0.5) / size * 2.0 - 1.0;
    return float3(ndc.x * tan_y * size.x / size.y * z, -ndc.y * tan_y * z, z);
}

#ifdef KEEP
RWTexture2D<float3> radiance : register(u0);
[RootSignature(RS)]
[numthreads(8, 4, 1)]
void keep(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    radiance.GetDimensions(w, h);
    float3 sum = 0;
    for (uint y = 0; y < 5; y++) for (uint x = 0; x < 5; x++) {
        uint2 p = uint2((float2(at.xy) + (float2(x, y) + 0.5) / 5.0) * float2(w, h) / float2(CX, CY));
        float3 c = max(radiance[p], 0.0);
        c = any(isnan(c)) || any(isinf(c)) ? 0.0 : c;
        // Lamps and glints count, but not for everything.
        c /= max(1.0, dot(c, LUMA) / 20.0);
        // Not the stand-in's own light, reflected (`once`).
        float4 share = cells[SHARES + (at.y * CX + at.x) * 25 + y * 5 + x];
        sum += once > 0.0 && share.y > 0.0 ? c * saturate(share.x) : c;
    }
#ifdef AMBIENT_SUN_GUARD
    cells[at.y * CX + at.x] = float4(sum / 25.0, 0.0);
#else
    cells[at.y * CX + at.x] = float4(sum / 25.0, 1.0);
#endif
}
#ifdef AMBIENT_ROOM_NEAR
// How far a cell is part of the room: by its distance where it was last placed
// (the kept light is of that frame too), the sky and a cell never placed not at
// all.
float near_share(uint i) {
    float4 at = cells[CELLS + 1 + i];
    return at.w > 0.0 && at.z > 0.0 && at.z < 999.0 ? 1.0 / (1.0 + at.z * at.z / 64.0) : 0.0;
}
#endif
[RootSignature(RS)]
[numthreads(1, 1, 1)]
void mean() {
#ifdef AMBIENT_SUN_GUARD
    float log_sum = 0.0;
    for (uint j = 0; j < CELLS; j++) {
        float jl = dot(max(cells[j].rgb, 0.0), LUMA);
        log_sum += log2(max(jl, 1e-4));
    }
    float geo = exp2(log_sum / float(CELLS));
    float sun_cap = max(geo * 3.0, 0.08);
    float3 sum = 0;
    float3 raw_sum = 0;
    float w_sum = 0.0;
    for (uint i = 0; i < CELLS; i++) {
        float3 c = max(cells[i].rgb, 0.0);
        float l = dot(c, LUMA);
        float excess = smoothstep(sun_cap, sun_cap * 2.0, l);
        float3 clamped = l > sun_cap ? c * (sun_cap / max(l, 1e-6)) : c;
        cells[i] = float4(clamped, excess);
        float w_cell = 1.0 - excess;
        sum += clamped * w_cell;
        w_sum += w_cell;
        raw_sum += clamped;
    }
    float4 was = cells[CELLS];
    float3 now = w_sum > 1e-3 ? sum / w_sum : raw_sum / float(CELLS);
#else
    float3 sum = 0;
    for (uint i = 0; i < CELLS; i++) sum += cells[i].rgb;
    float4 was = cells[CELLS];
    float3 now = sum / CELLS;
#endif
#ifdef AMBIENT_ROOM_NEAR
    float plain_luma = dot(max(now, 0.0), LUMA);
    float near_log = 0.0, near_sum = 0.0;
    // This one thread reads every cell twice more. Eight at a time, so that it
    // waits for memory 288 times a loop, not 2304.
    for (uint a = 0; a < CELLS; a += 8) {
        [unroll]
        for (uint a8 = 0; a8 < 8; a8++) {
            float wa = near_share(a + a8);
            near_log += wa * log2(max(dot(max(cells[a + a8].rgb, 0.0), LUMA), 1e-4));
            near_sum += wa;
        }
    }
    // From next to nothing near to enough by degrees: `now` is used unheld too.
    if (near_sum > 4.0) {
        float usual = max(exp2(near_log / near_sum) * 4.0, 0.05);
        float3 near_light = 0;
        for (uint b = 0; b < CELLS; b += 8) {
            [unroll]
            for (uint b8 = 0; b8 < 8; b8++) {
                float3 cb = max(cells[b + b8].rgb, 0.0);
                near_light += near_share(b + b8) * min(1.0, usual / max(dot(cb, LUMA), 1e-6)) * cb;
            }
        }
        now = lerp(now, near_light / near_sum, smoothstep(4.0, 16.0, near_sum));
    }
#endif
#ifdef AMBIENT_ROOM_FIX
    float was_luma = dot(max(was.rgb, 0.0), LUMA);
    float now_luma = dot(max(now, 0.0), LUMA);
    bool hard_cut = was.a > 0.0 && was_luma > 1.5 && now_luma < 0.35 && was_luma > now_luma * 8.0;
    float rate = now_luma < was_luma ? follow * 0.20 : follow;
#ifdef AMBIENT_ROOM_NEAR
    // The plain mean's brightness beside it, held by the same rules: what the
    // title's own light is bounded by in `raise` (never 0, which says that no
    // light is kept).
    bool plain_cut = was.a > 1.5 && plain_luma < 0.35 && was.a > plain_luma * 8.0;
    float plain_rate = plain_luma < was.a ? follow * 0.20 : follow;
    float plain_held = (was.a > 0.0 && !plain_cut) ? lerp(was.a, plain_luma, plain_rate) : plain_luma;
    cells[CELLS] = float4((was.a > 0.0 && !hard_cut) ? lerp(was.rgb, now, rate) : now, max(plain_held, 1e-6));
#else
    cells[CELLS] = float4((was.a > 0.0 && !hard_cut) ? lerp(was.rgb, now, rate) : now, 1.0);
#endif
#elif defined(HOLD)
    float rate = dot(now, LUMA) < dot(was.rgb, LUMA) ? follow * 0.25 : follow;
    cells[CELLS] = float4(was.a > 0.0 ? lerp(was.rgb, now, rate) : now, 1.0);
#else
    cells[CELLS] = float4(was.a > 0.0 ? lerp(was.rgb, now, follow) : now, 1.0);
#endif
#if defined(AMBIENT_GUARD) || defined(INDOOR_LIGHT)
    points[POINTS_READY].z = dot(max(now, 0.0), LUMA);
#endif
}
#endif

#ifdef PLACE
[RootSignature(RS)]
[numthreads(8, 4, 1)]
void place(uint3 at : SV_DispatchThreadID) {
    float2 size = float2(width, height);
    float3 p = seen(int2((float2(at.xy) + 0.5) * size / float2(CX, CY)), size);
#ifdef AMBIENT_ROOM_FIX
    float w = min(p.z * p.z, 64.0);
    cells[CELLS + 1 + at.y * CX + at.x] = float4(p, w);
#else
    cells[CELLS + 1 + at.y * CX + at.x] = float4(p, p.z * p.z);
#endif
}
#endif

#ifdef GATHER
#ifdef AMBIENT_SUN_HALO
// How much of a cell of light `L` in the direction `dir` reaches a surface that
// faces `n` (AMBIENT_SUN_HALO): all of it, unless it is far brighter than the
// room and hardly above that surface.
float above(float3 L, float room, float3 dir, float3 n) {
    float bright = smoothstep(1.5, 3.0, dot(max(L, 0.0), LUMA) / room);
    return 1.0 - bright * (1.0 - smoothstep(0.15, 0.45, dot(dir, n)));
}
#endif
#ifdef AMBIENT_FAST
#ifdef AMBIENT_GATHER_TILE128
#define TILE_CELLS 128
#else
#define TILE_CELLS 64
#endif
groupshared float4 tile_pos[TILE_CELLS];
#ifdef AMBIENT_SUN_GUARD
groupshared float4 tile_lit[TILE_CELLS];
#else
groupshared float3 tile_lit[TILE_CELLS];
#endif
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void gather(uint3 at : SV_DispatchThreadID, uint3 gtid : SV_GroupThreadID) {
    bool active = at.x < PX && at.y < PY;
#ifdef AMBIENT_GUARD
    // Keep GroupMemoryBarrierWithGroupSync in statically uniform control flow (FXC X3663).
    if (cells[CELLS].a == 0.0) active = false;
#endif
    float2 size = float2(width, height);
    uint2 clamped_at = min(at.xy, uint2(PX - 1, PY - 1));
    int2 p_px = int2((float2(clamped_at) + 0.5) * size / float2(PX, PY));
    float3 p = seen(p_px, size);
#ifdef AMBIENT_SUN_HALO
    float room = max(dot(max(cells[CELLS].rgb, 0.0), LUMA), 0.02);
    float2 plain = 0;
#endif
#if defined(AMBIENT_SUN_GUARD) || defined(AMBIENT_SUN_HALO)
    int2 np = clamp(p_px, int2(1, 1), max(int2(size) - 2, int2(1, 1)));
    float3 pc = seen(np, size);
    float3 nl = seen(np + int2(-1, 0), size), nr = seen(np + int2(1, 0), size);
    float3 nu = seen(np + int2(0, -1), size), nd = seen(np + int2(0, 1), size);
    float3 dx = abs(nl.z - pc.z) < abs(nr.z - pc.z) ? pc - nl : nr - pc;
    float3 dy = abs(nu.z - pc.z) < abs(nd.z - pc.z) ? pc - nu : nd - pc;
    float3 n = normalize(cross(dy, dx) + float3(0, 0, -1e-9));
    if (dot(n, pc) > 0.0) n = -n;
#endif
    float r2 = 0.25 + 0.0025 * p.z * p.z;
    float whole = 0;
    float3 toward = 0, light = 0, red = 0, green = 0, blue = 0;
    uint lid = gtid.y * 8 + gtid.x;
    for (uint base = 0; base < CELLS; base += TILE_CELLS) {
        uint idx = base + lid;
        tile_pos[lid] = cells[CELLS + 1 + idx];
#ifdef AMBIENT_SUN_GUARD
        tile_lit[lid] = cells[idx];
#else
        tile_lit[lid] = cells[idx].rgb;
#endif
#ifdef AMBIENT_GATHER_TILE128
        // CELLS is a multiple of 128. The same lanes stage the second half.
        tile_pos[lid + 64] = cells[CELLS + 1 + idx + 64];
#ifdef AMBIENT_SUN_GUARD
        tile_lit[lid + 64] = cells[idx + 64];
#else
        tile_lit[lid + 64] = cells[idx + 64].rgb;
#endif
#endif
        GroupMemoryBarrierWithGroupSync();
        if (active) {
            for (uint k = 0; k < TILE_CELLS; k++) {
                float4 c = tile_pos[k];
#ifdef AMBIENT_SUN_GUARD
                float4 L4 = tile_lit[k];
                float3 L = L4.rgb;
#else
                float3 L = tile_lit[k];
#endif
                float3 d = c.xyz - p;
                float dd = dot(d, d);
                float w = c.w / (dd + r2);
                float3 dir = d * rsqrt(dd + 0.25 * r2);
#ifdef AMBIENT_SUN_GUARD
                w *= 1.0 - saturate(L4.a) * (1.0 - smoothstep(0.15, 0.45, dot(dir, n)));
#elif defined(AMBIENT_SUN_HALO)
                plain += w * float2(dot(L, LUMA), 1.0);
                w *= above(L, room, dir, n);
#endif
                whole += w;
                toward += w * dir;
                light += w * L;
                red += w * L.r * dir;
                green += w * L.g * dir;
                blue += w * L.b * dir;
            }
        }
        GroupMemoryBarrierWithGroupSync();
    }
    if (active) {
        whole = max(whole, 1e-6);
        light /= whole;
        toward /= whole;
        uint at0 = (at.y * PX + at.x) * 3;
        points[at0] = float4(red / whole - light.r * toward, light.r);
        points[at0 + 1] = float4(green / whole - light.g * toward, light.g);
        points[at0 + 2] = float4(blue / whole - light.b * toward, light.b);
#if defined(AMBIENT_SUN_HALO) && defined(INDOOR_LIGHT)
        points[POINTS_PLAIN + at.y * PX + at.x] = float4(plain.x / max(plain.y, 1e-6), 0.0, 0.0, 0.0);
#endif
#if defined(AMBIENT_GUARD) || defined(INDOOR_LIGHT)
        if (at.x == 0 && at.y == 0) points[POINTS_READY].x = 1.0;
#endif
    }
}
#else
[RootSignature(RS)]
[numthreads(8, 2, 1)]
void gather(uint3 at : SV_DispatchThreadID) {
#ifdef AMBIENT_GUARD
    if (cells[CELLS].a == 0.0) return;
#endif
    float2 size = float2(width, height);
    int2 p_px = int2((float2(at.xy) + 0.5) * size / float2(PX, PY));
    float3 p = seen(p_px, size);
#ifdef AMBIENT_SUN_HALO
    float room = max(dot(max(cells[CELLS].rgb, 0.0), LUMA), 0.02);
    float2 plain = 0;
#endif
#if defined(AMBIENT_SUN_GUARD) || defined(AMBIENT_SUN_HALO)
    int2 np = clamp(p_px, int2(1, 1), max(int2(size) - 2, int2(1, 1)));
    float3 pc = seen(np, size);
    float3 nl = seen(np + int2(-1, 0), size), nr = seen(np + int2(1, 0), size);
    float3 nu = seen(np + int2(0, -1), size), nd = seen(np + int2(0, 1), size);
    float3 dx = abs(nl.z - pc.z) < abs(nr.z - pc.z) ? pc - nl : nr - pc;
    float3 dy = abs(nu.z - pc.z) < abs(nd.z - pc.z) ? pc - nu : nd - pc;
    float3 n = normalize(cross(dy, dx) + float3(0, 0, -1e-9));
    if (dot(n, pc) > 0.0) n = -n;
#endif
    float r2 = 0.25 + 0.0025 * p.z * p.z;
    float whole = 0;
    float3 toward = 0, light = 0, red = 0, green = 0, blue = 0;
    for (uint i = 0; i < CELLS; i++) {
        float4 c = cells[CELLS + 1 + i];
#ifdef AMBIENT_SUN_GUARD
        float4 L4 = cells[i];
        float3 L = L4.rgb;
#else
        float3 L = cells[i].rgb;
#endif
        float3 d = c.xyz - p;
        float dd = dot(d, d);
        float w = c.w / (dd + r2);
        float3 dir = d / sqrt(dd + 0.25 * r2);
#ifdef AMBIENT_SUN_GUARD
        w *= 1.0 - saturate(L4.a) * (1.0 - smoothstep(0.15, 0.45, dot(dir, n)));
#elif defined(AMBIENT_SUN_HALO)
        plain += w * float2(dot(L, LUMA), 1.0);
        w *= above(L, room, dir, n);
#endif
        whole += w;
        toward += w * dir;
        light += w * L;
        red += w * L.r * dir;
        green += w * L.g * dir;
        blue += w * L.b * dir;
    }
    whole = max(whole, 1e-6);
    light /= whole;
    toward /= whole;
    uint at0 = (at.y * PX + at.x) * 3;
    points[at0] = float4(red / whole - light.r * toward, light.r);
    points[at0 + 1] = float4(green / whole - light.g * toward, light.g);
    points[at0 + 2] = float4(blue / whole - light.b * toward, light.b);
#if defined(AMBIENT_SUN_HALO) && defined(INDOOR_LIGHT)
    points[POINTS_PLAIN + at.y * PX + at.x] = float4(plain.x / max(plain.y, 1e-6), 0.0, 0.0, 0.0);
#endif
#if defined(AMBIENT_GUARD) || defined(INDOOR_LIGHT)
    if (at.x == 0 && at.y == 0) points[POINTS_READY].x = 1.0;
#endif
}
#endif
#endif

#ifdef AIR
RWTexture3D<float3> scattered : register(u0);
// No more than a multiple of the light around: of the room as the last
// seconds showed it, and of the surface seen in this direction (towards a
// window the air outside may be as bright as the sky is).
[RootSignature(RS)]
[numthreads(8, 8, 2)]
void clear_air(uint3 at : SV_DispatchThreadID) {
    uint w, h, d;
    scattered.GetDimensions(w, h, d);
    if (at.x >= w || at.y >= h || at.z >= d) return;
#ifdef AMBIENT_GUARD
    float4 room = cells[CELLS];
    if (room.a == 0.0) return;
    uint2 q = min(uint2((float2(at.xy) + 0.5) / float2(w, h) * float2(PX, PY)), uint2(PX - 1, PY - 1));
    uint at0 = (q.y * PX + q.x) * 3;
    float3 seen_there = room.rgb;
    if (points[POINTS_READY].x > 0.0) {
        seen_there = float3(points[at0].w, points[at0 + 1].w, points[at0 + 2].w);
    }
    float far = float(at.z) / float(d);
#ifdef AMBIENT_ROOM_FIX
    float seen_luma = max(dot(seen_there, LUMA), 0.0);
    float room_luma = max(dot(room.rgb, LUMA), 0.0);
    float near_luma = max(room_luma, 0.15);
    float far_luma = max(near_luma, seen_luma);
    float cap = max(air * lerp(near_luma, far_luma, far), 0.25);
#elif defined(AMBIENT_AIR_ROOM)
    float seen_luma = max(dot(seen_there, LUMA), 0.0);
    float room_luma = min(max(dot(room.rgb, LUMA), 0.0), seen_luma);
    float cap = air * lerp(room_luma, seen_luma, far);
#else
    float cap = air * lerp(dot(room.rgb, LUMA), dot(seen_there, LUMA), far);
#endif
#else
    uint2 q = min(uint2((float2(at.xy) + 0.5) / float2(w, h) * float2(PX, PY)), uint2(PX - 1, PY - 1));
    uint at0 = (q.y * PX + q.x) * 3;
    float3 seen_there = float3(points[at0].w, points[at0 + 1].w, points[at0 + 2].w);
    float far = float(at.z) / float(d);
#ifdef AMBIENT_ROOM_FIX
    float seen_luma = max(dot(seen_there, LUMA), 0.0);
    float room_luma = max(dot(cells[CELLS].rgb, LUMA), 0.0);
    float near_luma = max(room_luma, 0.15);
    float far_luma = max(near_luma, seen_luma);
    float cap = max(air * lerp(near_luma, far_luma, far), 0.25);
#elif defined(AMBIENT_AIR_ROOM)
    float seen_luma = max(dot(seen_there, LUMA), 0.0);
    float room_luma = min(max(dot(cells[CELLS].rgb, LUMA), 0.0), seen_luma);
    float cap = air * lerp(room_luma, seen_luma, far);
#else
    float cap = air * lerp(dot(cells[CELLS].rgb, LUMA), dot(seen_there, LUMA), far);
#endif
#endif
    float3 c = scattered[at];
    if (any(isnan(c)) || any(isinf(c))) { scattered[at] = 0.0; return; }
    float has = dot(max(c, 0.0), LUMA);
    if (has > cap) scattered[at] = c * (cap / has);
}
#endif

#ifdef REFLECT
RWTexture2D<float3> reflected : register(u0);
// Each texel of the reflections' image (half the picture's size): the light
// the points around send along the reflected direction, as `raise` takes it
// along the normal; `level` is the share, `constant` the share of the
// title's sky kept, made no brighter than that.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void reflect_light(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    reflected.GetDimensions(w, h);
    if (at.x >= w || at.y >= h) return;
#ifdef AMBIENT_GUARD
    if (cells[CELLS].a == 0.0 || points[POINTS_READY].x == 0.0) return;
#endif
    float2 size = float2(width, height);
    int2 p = int2((float2(at.xy) + 0.5) * size / float2(w, h));
    float3 c = seen(p, size);
    // Nothing is reflected by the sky.
    if (c.z >= 999.0) return;
    float3 l = seen(p + int2(-1, 0), size), r = seen(p + int2(1, 0), size);
    float3 u = seen(p + int2(0, -1), size), d = seen(p + int2(0, 1), size);
    float3 dx = abs(l.z - c.z) < abs(r.z - c.z) ? c - l : r - c;
    float3 dy = abs(u.z - c.z) < abs(d.z - c.z) ? c - u : d - c;
    float3 n = normalize(cross(dy, dx) + float3(0, 0, -1e-9));
    if (dot(n, c) > 0.0) n = -n;
    float3 v = normalize(c);
    float3 ray = v - 2.0 * dot(v, n) * n;
    float2 g = (float2(p) + 0.5) / size * float2(PX, PY) - 0.5;
    int2 g0 = int2(floor(g));
    float2 f = g - float2(g0);
    float4 sr = 0, sg = 0, sb = 0;
    float sum = 0;
    for (int k = 0; k < 4; k++) {
        int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX, PY) - 1);
        float z = seen(int2((float2(q) + 0.5) * size / float2(PX, PY)), size).z;
        float2 b = float2(k & 1 ? f.x : 1 - f.x, k >> 1 ? f.y : 1 - f.y);
        float wgt = (b.x * b.y + 1e-3) / (0.02 + abs(z - c.z) / c.z);
        uint at0 = (q.y * PX + q.x) * 3;
        sr += wgt * points[at0];
        sg += wgt * points[at0 + 1];
        sb += wgt * points[at0 + 2];
        sum += wgt;
    }
    float3 all = float3(sr.w, sg.w, sb.w) / sum;
    float3 found = all + 2.0 * float3(dot(sr.xyz, ray), dot(sg.xyz, ray), dot(sb.xyz, ray)) / sum;
    found = clamp(found, 0.1 * all, 3.0 * all);
    found = lerp(found, cells[CELLS].rgb, MEAN_SHARE) * level;
    found = any(isnan(found)) || any(isinf(found)) ? 0.0 : max(found, 0.0);
#ifdef AMBIENT_FAST
    if (constant <= 0.0) {
        reflected[at.xy] = found;
        return;
    }
#endif
    float3 was = reflected[at.xy];
    was = any(isnan(was)) || any(isinf(was)) ? 0.0 : max(was, 0.0);
    if ((chroma_scrub & 2) != 0 && was.g > 1.8 * max(was.r, was.b) && was.g > 0.05) {
        was = found;
    }
    float has = dot(was, LUMA);
#ifdef AMBIENT_SKY_CAP
    was *= min(1.0, dot(found, LUMA) * most / max(has, 1e-6));
#else
    was *= min(1.0, dot(found, LUMA) / max(has, 1e-6));
#endif
    reflected[at.xy] = lerp(found, was, constant);
}
#endif

#ifdef BOUND
RWTexture2D<float3> reflected : register(u0);
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void bound_light(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    reflected.GetDimensions(w, h);
    if (at.x >= w || at.y >= h) return;
#ifdef AMBIENT_GUARD
    float4 room = cells[CELLS];
    if (room.a == 0.0) return;
    float3 found = room.rgb;
    if (points[POINTS_READY].x > 0.0) {
#else
    float3 found = cells[CELLS].rgb;
    if (strength > 0.0) {
#endif
        uint2 q = min(uint2((float2(at.xy) + 0.5) / float2(w, h) * float2(PX, PY)), uint2(PX - 1, PY - 1));
        uint at0 = (q.y * PX + q.x) * 3;
        float3 seen_there = float3(points[at0].w, points[at0 + 1].w, points[at0 + 2].w);
        found = lerp(seen_there, found, MEAN_SHARE);
    }
    found *= level;
    found = any(isnan(found)) || any(isinf(found)) ? 0.0 : max(found, 0.0);
#ifdef AMBIENT_FAST
    if (constant <= 0.0) {
        reflected[at.xy] = found;
        return;
    }
#endif
    float3 was = reflected[at.xy];
    was = any(isnan(was)) || any(isinf(was)) ? 0.0 : max(was, 0.0);
    if ((chroma_scrub & 2) != 0 && was.g > 1.8 * max(was.r, was.b) && was.g > 0.05) {
        was = found;
    }
    float has = dot(was, LUMA);
#ifdef AMBIENT_SKY_CAP
    was *= min(1.0, dot(found, LUMA) * most / max(has, 1e-6));
#else
    was *= min(1.0, dot(found, LUMA) / max(has, 1e-6));
#endif
    reflected[at.xy] = lerp(found, was, constant);
}
#endif

#if defined(RAISE) || defined(CLAMP_REFLECT) || defined(SKY_MAP)
float3 unpack(uint v) {
    return float3(v & 511, (v >> 9) & 511, (v >> 18) & 511) * exp2(float(v >> 27) - 24.0);
}
uint pack(float3 c) {
    c = clamp(c, 0.0, 65408.0);
    float top = max(c.r, max(c.g, c.b));
    int e = clamp(int(floor(log2(max(top, 1e-9)))) + 16, 0, 31);
    float scale = exp2(float(24 - e));
    if (top * scale >= 511.5) { e = min(e + 1, 31); scale = exp2(float(24 - e)); }
    uint3 m = min(uint3(c * scale + 0.5), 511u);
    return m.r | (m.g << 9) | (m.b << 18) | (uint(e) << 27);
}
#endif

#ifdef CLAMP_REFLECT
RWTexture2D<uint> reflected_hist : register(u0);
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void clamp_reflect(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    reflected_hist.GetDimensions(w, h);
    if (at.x >= w || at.y >= h) return;
#ifdef AMBIENT_GUARD
    if (cells[CELLS].a == 0.0) return;
#endif
    float3 room = max(cells[CELLS].rgb, 0.0);
    float room_luma = dot(room, LUMA);
    float around = room_luma;
#ifdef AMBIENT_GUARD
    if (points[POINTS_READY].x > 0.0) {
#endif
        uint2 q = min(uint2((float2(at.xy) + 0.5) / float2(w, h) * float2(PX, PY)), uint2(PX - 1, PY - 1));
        uint at0 = (q.y * PX + q.x) * 3;
        float3 local_l = max(float3(points[at0].w, points[at0 + 1].w, points[at0 + 2].w), 0.0);
        around = min(max(dot(local_l, LUMA), room_luma), room_luma * 2.0);
#ifdef AMBIENT_GUARD
    }
#endif
    float cap = max(air * max(around * level, 0.15), 0.25);
    float3 c = unpack(reflected_hist[at.xy]);
    if (any(isnan(c)) || any(isinf(c))) {
        reflected_hist[at.xy] = 0u;
        return;
    }
    c = max(c, 0.0);
    if ((chroma_scrub & 2) != 0 && c.g > 1.8 * max(c.r, c.b) && c.g > 0.05) {
        reflected_hist[at.xy] = 0u;
        return;
    }
    float has = dot(c, LUMA);
    if (has > cap) {
        reflected_hist[at.xy] = pack(c * (cap / has));
    }
}
#endif

#ifdef CLAMP_REFLECT_F32
RWTexture2D<float3> reflected_f32 : register(u0);
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void clamp_reflect_f32(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    reflected_f32.GetDimensions(w, h);
    if (at.x >= w || at.y >= h) return;
#ifdef AMBIENT_GUARD
    if (cells[CELLS].a == 0.0) return;
#endif
    float3 room = max(cells[CELLS].rgb, 0.0);
    float room_luma = dot(room, LUMA);
    float around = room_luma;
#ifdef AMBIENT_GUARD
    if (points[POINTS_READY].x > 0.0) {
#endif
        uint2 q = min(uint2((float2(at.xy) + 0.5) / float2(w, h) * float2(PX, PY)), uint2(PX - 1, PY - 1));
        uint at0 = (q.y * PX + q.x) * 3;
        float3 local_l = max(float3(points[at0].w, points[at0 + 1].w, points[at0 + 2].w), 0.0);
        around = min(max(dot(local_l, LUMA), room_luma), room_luma * 2.0);
#ifdef AMBIENT_GUARD
    }
#endif
    float cap = max(air * max(around * level, 0.15), 0.25);
    float3 c = reflected_f32[at.xy];
    if (any(isnan(c)) || any(isinf(c))) {
        reflected_f32[at.xy] = 0.0;
        return;
    }
    c = clamp(c, 0.0, 64512.0);
    if ((chroma_scrub & 2) != 0 && c.g > 1.8 * max(c.r, c.b) && c.g > 0.05) {
        reflected_f32[at.xy] = 0.0;
        return;
    }
    float has = dot(c, LUMA);
    if (has > cap) {
        reflected_f32[at.xy] = c * (cap / has);
    }
}
#endif

#ifdef RAISE
RWTexture2D<uint> light : register(u0);
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void raise(uint3 at : SV_DispatchThreadID) {
    float2 size = float2(width, height);
    if (at.x >= width || at.y >= height) return;
#ifdef AMBIENT_GUARD
    if (constant == 0.0 && (cells[CELLS].a == 0.0 || points[POINTS_READY].x == 0.0)) return;
#endif
    int2 p = int2(at.xy);
    float3 c = seen(p, size);
    float3 l = seen(p + int2(-1, 0), size), r = seen(p + int2(1, 0), size);
    float3 u = seen(p + int2(0, -1), size), d = seen(p + int2(0, 1), size);
    float3 dx = abs(l.z - c.z) < abs(r.z - c.z) ? c - l : r - c;
    float3 dy = abs(u.z - c.z) < abs(d.z - c.z) ? c - u : d - c;
    float3 n = normalize(cross(dy, dx) + float3(0, 0, -1e-9));
    if (dot(n, c) > 0.0) n = -n;
    float open = 1.0;
    float px = min(radius * size.y / (2.0 * tan_y * c.z), 128.0);
    float noise = frac(52.9829189 * frac(dot(float2(p), float2(0.06711056, 0.00583715))));
    if (strength > 0.0 && px >= 1.5 && c.z < 400.0) {
        float sum = 0.0;
        const int N = 12;
        for (int i = 0; i < N; i++) {
            float a = i * 2.399963 + noise * 6.2831853;
            float2 o = float2(cos(a), sin(a)) * (sqrt((i + 0.5) / N) * px);
            float3 v = seen(p + int2(round(o)), size) - c;
            float vv = dot(v, v);
            float over = dot(v, n) - 0.004 * c.z - 0.005;
            sum += max(over, 0.0) / sqrt(vv + 1e-6) * saturate(1.0 - vv / (radius * radius));
        }
        open = saturate(1.0 - strength * 2.0 * sum / N);
    }
    float3 found;
    if (constant > 0.0) {
        found = float3(1.0, 0.98, 0.94) * constant * open;
        light[p] = pack(found);
        return;
    }
    float2 g = (float2(p) + 0.5) / size * float2(PX, PY) - 0.5 + (noise - 0.5) * 0.5;
    int2 g0 = int2(floor(g));
    float2 f = g - float2(g0);
    float4 sr = 0, sg = 0, sb = 0;
    float sum = 0;
    for (int k = 0; k < 4; k++) {
        int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX, PY) - 1);
        float z = seen(int2((float2(q) + 0.5) * size / float2(PX, PY)), size).z;
        float2 b = float2(k & 1 ? f.x : 1 - f.x, k >> 1 ? f.y : 1 - f.y);
        float w = (b.x * b.y + 1e-3) / (0.02 + abs(z - c.z) / c.z);
        uint at0 = (q.y * PX + q.x) * 3;
        sr += w * points[at0];
        sg += w * points[at0 + 1];
        sb += w * points[at0 + 2];
        sum += w;
    }
    float3 all = float3(sr.w, sg.w, sb.w) / sum;
    found = all + 1.2 * float3(dot(sr.xyz, n), dot(sg.xyz, n), dot(sb.xyz, n)) / sum;
#ifdef INDOOR_BLOOM_CAP
    found = clamp(found, 0.25 * all, 1.8 * all);
#else
    found = clamp(found, 0.2 * all, 2.5 * all);
#endif
#ifdef AMBIENT_ROOM_FIX
    float3 room_mem = max(cells[CELLS].rgb, 0.0);
    float local_l = dot(max(found, 0.0), LUMA);
    float mem_l = dot(room_mem, LUMA);
    float dark_share = max(MEAN_SHARE, 0.65);
    float share = lerp(MEAN_SHARE, dark_share, smoothstep(0.15, 0.85, 1.0 - local_l / max(mem_l, 1e-4)));
    found = lerp(found, room_mem, share) * level * open;
#else
    found = lerp(found, cells[CELLS].rgb, MEAN_SHARE) * level * open;
#endif
    found = (isnan(found) || isinf(found)) ? 0.0 : max(found, 0.0);
#ifdef AMBIENT_SUN_GUARD
    uint2 sc = min(uint2((float2(p) + 0.5) / size * float2(CX, CY)), uint2(CX - 1, CY - 1));
    float sun_mask = saturate(cells[sc.y * CX + sc.x].a);
    found *= (1.0 - sun_mask);
#endif
#ifdef INDOOR_BLOOM_CAP
    float room_luma = dot(max(cells[CELLS].rgb, 0.0), LUMA);
    float found_cap = max(room_luma * level * 2.5, 0.25);
    float found_luma = dot(found, LUMA);
    if (found_luma > found_cap) {
        found *= found_cap / found_luma;
    }
#endif
    float3 was = unpack(light[p]);
    was = (isnan(was) || isinf(was)) ? 0.0 : max(was, 0.0);
    if ((chroma_scrub & 4) == 0) {
        if (was.g < 0.5 * min(was.r, was.b) && max(was.r, was.b) > 0.02) was = 0.0;
        if (was.b > 2.5 * was.g && was.b > was.r && was.b > 0.02) was = 0.0;
    }
    if ((chroma_scrub & 2) != 0) {
        if (was.g > 1.8 * max(was.r, was.b) && was.g > 0.05) was = 0.0;
    }
    if ((chroma_scrub & 1) != 0) {
        if (was.g > 2.5 * max(was.r, was.b) && was.g > 0.02) was = 0.0;
        if (was.r < 0.35 * min(was.g, was.b) && max(was.g, was.b) > 0.02) was = 0.0;
    }
#ifdef AMBIENT_ROOM_FIX
#ifdef AMBIENT_ROOM_NEAR
    float top = max(max(dot(found, LUMA), max(mem_l, cells[CELLS].a) * level) * most, 1e-6);
#else
    float top = max(max(dot(found, LUMA), mem_l * level) * most, 1e-6);
#endif
#elif defined(AMBIENT_SUN_GUARD)
    float top = max(max(dot(found, LUMA), dot(max(cells[CELLS].rgb, 0.0), LUMA) * level) * most, 1e-6);
#else
    float top = max(dot(found, LUMA) * most, 1e-6);
#endif
#ifdef INDOOR_BLOOM_CAP
    float sky_cap = max(room_luma * level * 3.0, 0.25);
    top = min(top, sky_cap);
#endif
    float has = dot(was, LUMA);
    was *= min(1.0, top / max(has, 1e-6));
    float3 now = max(was, found);
#ifdef AMBIENT_ROOM_FIX
    float out_top = max(top, dot(found, LUMA));
    float now_luma = dot(now, LUMA);
    if (now_luma > out_top) {
        now *= out_top / now_luma;
    }
#endif
    light[p] = pack(now);
    if (once > 0.0) {
        float2 gc = (float2(p) + 0.5) / size * float2(CX, CY);
        uint2 cell = min(uint2(gc), uint2(CX - 1, CY - 1));
        uint2 k = min(uint2((gc - float2(cell)) * 5.0), uint2(4, 4));
        uint2 q = uint2((float2(cell) + (float2(k) + 0.5) / 5.0) * size / float2(CX, CY));
        if (q.x == uint(p.x) && q.y == uint(p.y)) {
            float share = dot(was, LUMA) / max(dot(now, LUMA), 1e-6);
            cells[SHARES + (cell.y * CX + cell.x) * 25 + k.y * 5 + k.x] = float4(share, 1.0, 0.0, 0.0);
        }
    }
}
#endif
#ifdef SKY_MAP
RWTexture2D<uint> light : register(u0);
[RootSignature(RS)]
[numthreads(8, 4, 1)]
void sky_map(uint3 at : SV_DispatchThreadID) {
    if (at.x >= CX || at.y >= CY) return;
    uint w, h;
    light.GetDimensions(w, h);
    if (w == 0 || h == 0) return;
    float2 size = float2(width, height);
    float was_sum = 0.0, found_sum = 0.0, cnt = 0.0;
    for (uint sy = 0; sy < 3; sy++) {
        for (uint sx = 0; sx < 3; sx++) {
            uint2 p = min(
                uint2((float2(at.xy) + (float2(sx, sy) + 0.5) / 3.0) * float2(w, h) / float2(CX, CY)),
                uint2(w - 1, h - 1)
            );
            float z = seen(int2((float2(p) + 0.5) * size / float2(w, h)), size).z;
            if (z >= 999.0) continue;
            float3 was = unpack(light[p]);
            was = any(isnan(was)) || any(isinf(was)) ? 0.0 : max(was, 0.0);
            uint2 q = min(uint2((float2(p) + 0.5) / float2(w, h) * float2(PX, PY)), uint2(PX - 1, PY - 1));
#ifdef AMBIENT_SUN_HALO
            // Without the sun patch's light a floor in a room would look lit by the open sky here, and
            // `reflect_light_indoor` would let the sky's reflection through on it.
            was_sum += dot(was, LUMA);
            found_sum += max(points[POINTS_PLAIN + q.y * PX + q.x].x, 0.0);
#else
            uint at0 = (q.y * PX + q.x) * 3;
            float3 f3 = max(float3(points[at0].w, points[at0 + 1].w, points[at0 + 2].w), 0.0);
            was_sum += dot(was, LUMA);
            found_sum += dot(f3, LUMA);
#endif
            cnt += 1.0;
        }
    }
    float ratio = 4.0;
    float cell_was = max(points[POINTS_READY].z * 2.0, 10.0);
    float cell_found = 0.0;
    if (cnt > 0.0) {
        cell_was = was_sum / cnt;
        cell_found = found_sum / cnt;
        ratio = clamp(cell_was / max(cell_found, 1e-4), 0.0, 4.0);
    }
#if defined(AMBIENT_SUN_GUARD) || defined(AMBIENT_ROOM_NEAR)
    points[POINTS_SKY + at.y * CX + at.x] = float4(ratio, cell_was, cell_found, cnt);
#else
    points[POINTS_SKY + at.y * CX + at.x] = float4(ratio, cell_was, cell_found, 1.0);
#endif
    if (at.x == 0 && at.y == 0) {
        points[POINTS_READY].w = 1.0;
    }
}
#endif

#ifdef MISS_METER
RWTexture2D<float3> reflected : register(u0);
[RootSignature(RS)]
[numthreads(1, 1, 1)]
void miss_meter() {
    uint w, h;
    reflected.GetDimensions(w, h);
    if (w == 0 || h == 0) return;
    float2 size = float2(width, height);
    float m_sum = 0.0, n_surf = 0.0;
    for (uint sy = 0; sy < 9; sy++) {
        for (uint sx = 0; sx < 16; sx++) {
            uint2 p = uint2((sx * w + w / 2) / 16, (sy * h + h / 2) / 9);
            float z = seen(int2((float2(p) + 0.5) * size / float2(w, h)), size).z;
            if (z >= 999.0) continue;
            n_surf += 1.0;
            float3 c = reflected[p];
            c = any(isnan(c)) || any(isinf(c)) ? 0.0 : max(c, 0.0);
            m_sum += dot(c, LUMA);
        }
    }
    float cells_now = points[POINTS_READY].z;
    float ref_luma = cells_now > 1e-5 ? cells_now : dot(max(cells[CELLS].rgb, 0.0), LUMA);
    float raw_ratio = (m_sum / max(n_surf, 1.0)) / max(ref_luma, 1e-4);
    float prev = points[POINTS_READY].y;
    float next = (prev <= 0.0 || abs(raw_ratio - prev) > 0.5 * max(raw_ratio, prev))
        ? raw_ratio
        : lerp(prev, raw_ratio, 0.25);
    points[POINTS_READY].y = next;
}
#endif

#ifdef REFLECT_INDOOR
RWTexture2D<float3> reflected : register(u0);
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void reflect_light_indoor(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    reflected.GetDimensions(w, h);
    if (at.x >= w || at.y >= h) return;
    if (cells[CELLS].a == 0.0 || points[POINTS_READY].x == 0.0 || points[POINTS_READY].w == 0.0) return;
    float3 was = reflected[at.xy];
    if (any(isnan(was)) || any(isinf(was))) {
        reflected[at.xy] = 0.0;
        return;
    }
    was = max(was, 0.0);
    float has = dot(was, LUMA);
    // Leave SSR hits and empty alpha texels untouched.
    if (has <= 1e-5) return;
    float2 size = float2(width, height);
    int2 p = int2((float2(at.xy) + 0.5) * size / float2(w, h));
    float3 c = seen(p, size);
    if (c.z >= 999.0) return;
    float2 sg = (float2(at.xy) + 0.5) / float2(w, h) * float2(CX, CY) - 0.5;
    int2 s0 = int2(floor(sg));
    float2 sf = sg - float2(s0);
    float diff_ratio = 0.0;
    float cell_was = 0.0;
#ifdef AMBIENT_SUN_GUARD
    float sky_w_sum = 0.0;
    for (int sk = 0; sk < 4; sk++) {
        int2 sq = clamp(s0 + int2(sk & 1, sk >> 1), int2(0, 0), int2(CX, CY) - 1);
        float bw = (sk & 1 ? sf.x : 1.0 - sf.x) * (sk >> 1 ? sf.y : 1.0 - sf.y);
        float4 sky_info = points[POINTS_SKY + uint(sq.y * CX + sq.x)];
        if (sky_info.w > 0.0) {
            diff_ratio += bw * sky_info.x;
            cell_was += bw * sky_info.y;
            sky_w_sum += bw;
        }
    }
    if (sky_w_sum > 1e-6) {
        diff_ratio /= sky_w_sum;
        cell_was /= sky_w_sum;
    }
    float sky_mismatch = smoothstep(6.0, 14.0, has / max(cell_was, 1e-4));
    float open_sky = smoothstep(0.6, 1.8, cell_was);
    float title_open = smoothstep(1.30, 2.20, diff_ratio) * (1.0 - sky_mismatch) * open_sky;
#else
#ifdef AMBIENT_ROOM_NEAR
    // Between cells that hold a surface only, unless none does (a wire or a
    // leaf before the sky).
    float3 surfaces = 0;
#endif
    for (int sk = 0; sk < 4; sk++) {
        int2 sq = clamp(s0 + int2(sk & 1, sk >> 1), int2(0, 0), int2(CX, CY) - 1);
        float bw = (sk & 1 ? sf.x : 1.0 - sf.x) * (sk >> 1 ? sf.y : 1.0 - sf.y);
        float4 sky_info = points[POINTS_SKY + uint(sq.y * CX + sq.x)];
        diff_ratio += bw * sky_info.x;
        cell_was += bw * sky_info.y;
#ifdef AMBIENT_ROOM_NEAR
        if (sky_info.w > 0.0) surfaces += bw * float3(sky_info.xy, 1.0);
#endif
    }
#ifdef AMBIENT_ROOM_NEAR
    if (surfaces.z > 1e-4) {
        diff_ratio = surfaces.x / surfaces.z;
        cell_was = surfaces.y / surfaces.z;
    }
#endif
    // A pixel whose ray-miss radiance is 14..32x brighter than the title's own
    // diffuse sky irradiance at this cell is sky-occluded even if a very dark
    // indoor corner made diff_ratio noisy (outdoors: 1.4..7.3x, indoors: 50..8500x).
    float sky_mismatch = smoothstep(14.0, 32.0, has / max(cell_was, 1e-4));
    float title_open = smoothstep(1.30, 2.20, diff_ratio) * (1.0 - sky_mismatch);
#endif
    float3 room_rgb = max(cells[CELLS].rgb, 0.0);
    float room_luma = dot(room_rgb, LUMA);
    float cells_now = points[POINTS_READY].z;
    float scene_luma = max(room_luma, cells_now);
    if (title_open >= 0.999) {
#ifdef AMBIENT_SUN_GUARD
        float out_cap = max(scene_luma * 16.0, 4.0);
#else
        float out_cap = max(scene_luma * 16.0, 25.0);
#endif
        if (has > out_cap) {
            reflected[at.xy] = was * (out_cap / has);
        }
        return;
    }
    float3 l = seen(p + int2(-1, 0), size), r = seen(p + int2(1, 0), size);
    float3 u = seen(p + int2(0, -1), size), d = seen(p + int2(0, 1), size);
    float3 dx = abs(l.z - c.z) < abs(r.z - c.z) ? c - l : r - c;
    float3 dy = abs(u.z - c.z) < abs(d.z - c.z) ? c - u : d - c;
    float3 n = normalize(cross(dy, dx) + float3(0, 0, -1e-9));
    if (dot(n, c) > 0.0) n = -n;
    float3 v = normalize(c);
    float3 ray = v - 2.0 * dot(v, n) * n;
    float2 g = (float2(p) + 0.5) / size * float2(PX, PY) - 0.5;
    int2 g0 = int2(floor(g));
    float2 f = g - float2(g0);
    float4 sr = 0, sg_v = 0, sb = 0;
    float sum = 0;
    for (int k = 0; k < 4; k++) {
        int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX, PY) - 1);
        float z = seen(int2((float2(q) + 0.5) * size / float2(PX, PY)), size).z;
        float2 b = float2(k & 1 ? f.x : 1.0 - f.x, k >> 1 ? f.y : 1.0 - f.y);
        float wgt = (b.x * b.y + 1e-3) / (0.02 + abs(z - c.z) / c.z);
        uint at0 = (q.y * PX + q.x) * 3;
        sr += wgt * points[at0];
        sg_v += wgt * points[at0 + 1];
        sb += wgt * points[at0 + 2];
        sum += wgt;
    }
    float3 all = float3(sr.w, sg_v.w, sb.w) / sum;
    float3 found = all + 2.0 * float3(dot(sr.xyz, ray), dot(sg_v.xyz, ray), dot(sb.xyz, ray)) / sum;
    found = clamp(found, 0.1 * all, 3.0 * all);
#ifdef AMBIENT_ROOM_FIX
    if (cells_now > 1e-5 && room_luma > 1.5 && cells_now < 0.4 && room_luma > cells_now * 1.5) {
        room_rgb *= (cells_now * 1.5) / room_luma;
    }
    float refl_local_l = dot(max(found, 0.0), LUMA);
    float refl_mem_l = dot(room_rgb, LUMA);
    float refl_dark_share = max(MEAN_SHARE, 0.65);
    float refl_share = lerp(
        MEAN_SHARE,
        refl_dark_share,
        smoothstep(0.15, 0.85, 1.0 - refl_local_l / max(refl_mem_l, 1e-4))
    );
    found = lerp(found, room_rgb, refl_share) * level;
#else
    if (cells_now > 1e-5 && room_luma > cells_now * 1.5) {
        room_rgb *= (cells_now * 1.5) / room_luma;
    }
    found = lerp(found, room_rgb, MEAN_SHARE) * level;
#endif
    found = any(isnan(found)) || any(isinf(found)) ? 0.0 : max(found, 0.0);
    float frame_miss_ratio = points[POINTS_READY].y;
    float daylight_indoor = smoothstep(10.0, 22.0, frame_miss_ratio);
    float local_luma = max(dot(all, LUMA), max(cells_now, 1e-4));
    float pixel_excess = smoothstep(2.5, 8.0, has / local_luma);
    float indoor_leak = (1.0 - title_open) * max(max(daylight_indoor, pixel_excess), sky_mismatch);
#ifdef AMBIENT_SUN_GUARD
    float out_cap = max(max(local_luma * 12.0, scene_luma * 16.0), 4.0);
#else
    float out_cap = max(max(local_luma * 12.0, scene_luma * 16.0), 25.0);
#endif
    float3 kept = has > out_cap ? was * (out_cap / has) : was;
    reflected[at.xy] = lerp(kept, found, indoor_leak);
}
#endif
"#;

const CELLS: u64 = 64 * 36;
const CELL_BYTES: u64 = (2 * CELLS + 1 + 25 * CELLS) * 16;
const POINT_BYTES: u64 = 160 * 90 * 48;
const POINT_BYTES_GUARDED: u64 = (160 * 90 * 3 + 1) * 16;
const POINT_BYTES_INDOOR: u64 = (160 * 90 * 3 + 1 + CELLS) * 16;
/// What `AMBIENT_SUN_HALO` adds to [`POINT_BYTES_INDOOR`]: `POINTS_PLAIN`.
const POINT_BYTES_PLAIN: u64 = 160 * 90 * 16;

fn point_bytes_for(guarded: bool, indoor: bool) -> u64 {
    if indoor {
        POINT_BYTES_INDOOR
    } else if guarded {
        POINT_BYTES_GUARDED
    } else {
        POINT_BYTES
    }
}

#[cfg(test)]
fn point_bytes(guarded: bool) -> u64 {
    point_bytes_for(guarded, false)
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ShaderOpts {
    fast: bool,
    gather_tile128: bool,
    guard: bool,
    air_room: bool,
    hold: f32,
    sky_cap: bool,
    indoor_cap: bool,
    clamp_reflect: bool,
    indoor_light: bool,
    room_fix: bool,
    sun_guard: bool,
    room_near: bool,
    sun_halo: bool,
    /// The parts only a switch asks for: the bound on the air's and the
    /// particles' light (`clear_air`), and the stand-ins for reflections
    /// (`reflect_light`, `bound_light`).
    air: bool,
    reflect: bool,
}

impl ShaderOpts {
    fn current() -> Self {
        Self {
            fast: fast(),
            gather_tile128: crate::perf_flags::ambient_gather_tile128(),
            guard: guard(),
            air_room: air_room(),
            hold: hold(),
            sky_cap: specular().is_some_and(|s| s.cap != 1.0),
            indoor_cap: indoor_bloom_fix(),
            clamp_reflect: reflect_cap() > 0.0,
            indoor_light: indoor_light(),
            room_fix: room_fix(),
            sun_guard: sun_guard(),
            room_near: room_near(),
            sun_halo: sun_halo(),
            air: air() > 0.0 || alpha() > 0.0,
            reflect: specular().is_some(),
        }
    }
}

fn shader_source_for(part: &str, opts: ShaderOpts) -> String {
    let mut src = format!("#define {part}\n");
    if opts.fast {
        src.push_str("#define AMBIENT_FAST 1\n");
    }
    if part == "GATHER" && opts.fast && opts.gather_tile128 {
        src.push_str("#define AMBIENT_GATHER_TILE128 1\n");
    }
    if opts.guard {
        src.push_str("#define AMBIENT_GUARD 1\n");
    }
    if opts.air_room {
        src.push_str("#define AMBIENT_AIR_ROOM 1\n");
    }
    if opts.hold > 0.0 {
        src.push_str(&format!("#define HOLD {:.6}\n", opts.hold));
    }
    if opts.sky_cap {
        src.push_str("#define AMBIENT_SKY_CAP 1\n");
    }
    if opts.indoor_cap {
        src.push_str("#define INDOOR_BLOOM_CAP 1\n");
    }
    if opts.indoor_light {
        src.push_str("#define INDOOR_LIGHT 1\n");
    }
    if opts.room_fix {
        src.push_str("#define AMBIENT_ROOM_FIX 1\n");
    }
    if opts.sun_guard {
        src.push_str("#define AMBIENT_SUN_GUARD 1\n");
    }
    if opts.room_near {
        src.push_str("#define AMBIENT_ROOM_NEAR 1\n");
    }
    // (The guard has the rule in it, with a mask of its own.)
    if matches!(part, "GATHER" | "SKY_MAP") && opts.sun_halo && !opts.sun_guard {
        src.push_str("#define AMBIENT_SUN_HALO 1\n");
    }
    src.push_str(SOURCE);
    src
}

/// Whether the title's resolve of its probes gathers the light around in each
/// frame, so that its ray misses find it there: not where that program's own
/// stand-in needs none (`Constant`, or `Off` with `specular`), unless the
/// reflections `indoor` are weighed by the light it is about to replace
/// (`sky_map`); and not where a level takes that program's place altogether
/// (`neutral`: `XIAOHU_PROBE_NEUTRAL`).
fn resolve_gathers(set: Set, specular: bool, indoor: bool, neutral: bool) -> bool {
    !neutral
        && match set {
            Set::Estimate(_) => true,
            Set::Off | Set::Constant(_) => indoor && !specular,
        }
}

const fn gather_dispatch(fast: bool) -> (u32, u32, u32) {
    if fast { (20, 12, 1) } else { (20, 45, 1) }
}

fn should_gather_in_miss(
    fast: bool,
    skip_gather: bool,
    estimate_diffuse: bool,
    guarded: bool,
    gathered_once: bool,
) -> bool {
    if skip_gather {
        return false;
    }
    if fast {
        !estimate_diffuse || (!guarded && !gathered_once)
    } else {
        true
    }
}

struct Pass {
    root: ID3D12RootSignature,
    keep: ID3D12PipelineState,
    mean: ID3D12PipelineState,
    place: ID3D12PipelineState,
    gather: ID3D12PipelineState,
    raise: ID3D12PipelineState,
    air: Option<ID3D12PipelineState>,
    reflect: Option<ID3D12PipelineState>,
    bound: Option<ID3D12PipelineState>,
    clamp_reflect: Option<ID3D12PipelineState>,
    clamp_reflect_f32: Option<ID3D12PipelineState>,
    sky_map: Option<ID3D12PipelineState>,
    miss_meter: Option<ID3D12PipelineState>,
    reflect_indoor: Option<ID3D12PipelineState>,
    fast: bool,
    cells: ID3D12Resource,
    points: ID3D12Resource,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

fn make(device: &ID3D12Device, buffer: impl Fn(u64) -> Option<ID3D12Resource>) -> windows::core::Result<Pass> {
    make_with(device, buffer, ShaderOpts::current())
}

fn make_with(
    device: &ID3D12Device,
    buffer: impl Fn(u64) -> Option<ID3D12Resource>,
    opts: ShaderOpts,
) -> windows::core::Result<Pass> {
    let mut root: Option<ID3D12RootSignature> = None;
    let mut pipeline = |part: &str, entry| -> windows::core::Result<ID3D12PipelineState> {
        let source = shader_source_for(part, opts);
        let code = crate::host::compile(&source, entry, s!("cs_5_1"))?;
        if root.is_none() {
            root = Some(crate::root_sig_fallback::create_root_signature_or_text(
                device,
                &code,
                &source,
            )?);
        }
        // SAFETY: `root` and `code` live through `CreateComputePipelineState`.
        unsafe {
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            };
            let _igc = crate::intelgen::igc_lock();
            crate::host::own_pipeline(device.CreateComputePipelineState(&desc), &format!("ambient, {}", part.to_ascii_lowercase()))
        }
    };
    let keep = pipeline("KEEP", s!("keep"))?;
    let mean = pipeline("KEEP", s!("mean"))?;
    let place = pipeline("PLACE", s!("place"))?;
    let gather = pipeline("GATHER", s!("gather"))?;
    let raise = pipeline("RAISE", s!("raise"))?;
    // (Only what this run asks for: without the prewarm behind loading, AMD
    // and Intel cards make these in the first frame of the world.)
    let air = opts.air.then(|| pipeline("AIR", s!("clear_air"))).transpose()?;
    let reflect = opts.reflect.then(|| pipeline("REFLECT", s!("reflect_light"))).transpose()?;
    let bound = opts
        .reflect
        .then(|| {
            pipeline("BOUND", s!("bound_light"))
                .inspect_err(|e| tracing::warn!(error = %e, "no stand-in for reflections without the scene's depth"))
                .ok()
        })
        .flatten();
    let clamp_reflect = opts
        .clamp_reflect
        .then(|| {
            pipeline("CLAMP_REFLECT", s!("clamp_reflect"))
                .inspect_err(|e| tracing::warn!(error = %e, "no packed reflection luminance clamp pass"))
                .ok()
        })
        .flatten();
    let clamp_reflect_f32 = opts
        .clamp_reflect
        .then(|| {
            pipeline("CLAMP_REFLECT_F32", s!("clamp_reflect_f32"))
                .inspect_err(|e| tracing::warn!(error = %e, "no float reflection luminance clamp pass"))
                .ok()
        })
        .flatten();
    let sky_map = opts
        .indoor_light
        .then(|| {
            pipeline("SKY_MAP", s!("sky_map"))
                .inspect_err(|e| tracing::warn!(error = %e, "no indoor sky-visibility map pass"))
                .ok()
        })
        .flatten();
    let miss_meter = opts
        .indoor_light
        .then(|| {
            pipeline("MISS_METER", s!("miss_meter"))
                .inspect_err(|e| tracing::warn!(error = %e, "no indoor ray-miss meter pass"))
                .ok()
        })
        .flatten();
    let reflect_indoor = opts
        .indoor_light
        .then(|| {
            pipeline("REFLECT_INDOOR", s!("reflect_light_indoor"))
                .inspect_err(|e| tracing::warn!(error = %e, "no indoor reflection stand-in pass"))
                .ok()
        })
        .flatten();
    let made = |bytes| buffer(bytes).ok_or_else(windows::core::Error::empty);
    Ok(Pass {
        root: root.ok_or_else(windows::core::Error::empty)?,
        keep,
        mean,
        place,
        gather,
        raise,
        air,
        reflect,
        bound,
        clamp_reflect,
        clamp_reflect_f32,
        sky_map,
        miss_meter,
        reflect_indoor,
        fast: opts.fast,
        cells: made(CELL_BYTES)?,
        points: made(
            point_bytes_for(opts.guard, opts.indoor_light)
                + if opts.sun_halo && !opts.sun_guard && opts.indoor_light { POINT_BYTES_PLAIN } else { 0 },
        )?,
    })
}

/// Shared `cells` UAV buffer (`0..CELLS` grid + `cells[CELLS]` slow mean) for
/// `crate::reflect_fast` (`room` / `env` / `clamp` modes). Never triggers lazy
/// shader compilation.
pub(crate) fn cells_buffer() -> Option<&'static ID3D12Resource> {
    if !guard() && !KEPT.load(AtomicOrdering::Relaxed) {
        return None;
    }
    PASS.get()?.as_ref().map(|p| &p.cells)
}

static PASS: OnceLock<Option<Pass>> = OnceLock::new();

fn build() -> Option<Pass> {
    let host = host()?;
    make(&host.device, |bytes| host.uav_buffer(crate::hostmem::Pool::Bind, bytes))
        .inspect_err(|e| tracing::warn!(error = %e, "no stand-in for the indirect light"))
        .ok()
}

/// Builds the passes on the calling thread if a stand-in is on
/// (`crate::upscaler_prewarm::behind_loading`); whether they are there. A
/// recording thread that needs them meanwhile waits for this build only.
pub(crate) fn prewarm() -> bool {
    on() && PASS.get_or_init(build).is_some()
}

/// Whether the passes are built on a background thread (`XIAOHU_AMBIENT_ASIDE=1`
/// / `VICTORY_AMBIENT_ASIDE=1`).
fn aside() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        env_os("XIAOHU_AMBIENT_ASIDE", "VICTORY_AMBIENT_ASIDE").is_some_and(|v| v == "1")
    })
}

fn pass() -> Option<&'static Pass> {
    if !aside() {
        return PASS.get_or_init(build).as_ref();
    }
    static ASKED: std::sync::Once = std::sync::Once::new();
    ASKED.call_once(|| {
        let made = std::thread::Builder::new()
            .name("xiaohu-ambient".into())
            .spawn(|| {
                let began = std::time::Instant::now();
                PASS.get_or_init(build);
                tracing::info!(
                    ms = began.elapsed().as_millis() as u64,
                    "the passes of the stand-in for the indirect light are made"
                );
            });
        if let Err(e) = made {
            tracing::warn!(error = %e, "no thread to make the stand-in for the indirect light");
            let _ = PASS.set(None);
        }
    });
    PASS.get()?.as_ref()
}

fn parse_neutral(value: &str) -> Option<f32> {
    value
        .trim()
        .parse::<f32>()
        .ok()
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(|v| v.min(2.0))
}

pub(crate) fn neutral_level() -> Option<f32> {
    static LEVEL: OnceLock<Option<f32>> = OnceLock::new();
    *LEVEL.get_or_init(|| {
        if xiaohu_shader::emit::hw_rt() {
            return None;
        }
        env_str("XIAOHU_PROBE_NEUTRAL", "VICTORY_PROBE_NEUTRAL")
            .as_deref()
            .and_then(parse_neutral)
    })
}

fn neutral_image(role: Role, desc: &D3D12_RESOURCE_DESC) -> bool {
    role == Role::Resolve
        && desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && desc.Format == windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_UINT
        && desc.SampleDesc.Count == 1
        && desc.DepthOrArraySize == 1
        && desc.Width > 0
        && desc.Width <= u64::from(u32::MAX)
        && desc.Height > 0
}

/// A default UAV uses mip zero; explicit views must name a 2D `R32_UINT`
/// mip-zero colour plane so full-resource dispatch bounds are valid.
pub(crate) fn neutral_uav(words: Option<&[u32; 10]>) -> bool {
    words.is_none_or(|d| crate::resource::pc_format(d[0]) == 42 && d[1] == 4 && d[4] == 0 && d[5] == 0)
}

const NEUTRAL_SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=3, b0), DescriptorTable(UAV(u0))"
cbuffer Params : register(b0) { float level; uint width; uint height; };
RWTexture2D<uint> light : register(u0);
uint pack(float3 c) {
    float peak = max(c.r, max(c.g, c.b));
    int exponent = max(-16, int(floor(log2(max(peak, 1e-9))))) + 1;
    float scale = exp2(float(exponent - 9));
    uint3 m = uint3(floor(c / scale + 0.5));
    if (max(m.r, max(m.g, m.b)) > 511) {
        exponent++; scale *= 2; m = uint3(floor(c / scale + 0.5));
    }
    return (uint(exponent + 15) << 27) | m.r | (m.g << 9) | (m.b << 18);
}
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void neutral(uint3 at : SV_DispatchThreadID) {
    if (at.x >= width || at.y >= height) return;
    light[at.xy] = pack(float3(1.0, 0.98, 0.94) * level);
}
"#;

struct NeutralPass {
    root: ID3D12RootSignature,
    pipeline: ID3D12PipelineState,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for NeutralPass {}
// SAFETY: as above.
unsafe impl Sync for NeutralPass {}

fn make_neutral(device: &ID3D12Device) -> windows::core::Result<NeutralPass> {
    let code = crate::host::compile(NEUTRAL_SOURCE, s!("neutral"), s!("cs_5_1"))?;
    let root = crate::root_sig_fallback::create_root_signature_or_text(device, &code, NEUTRAL_SOURCE)?;
    // SAFETY: `root` and `code` live through `CreateComputePipelineState`.
    unsafe {
        let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
            ..Default::default()
        };
        let _igc = crate::intelgen::igc_lock();
        let made = device.CreateComputePipelineState(&desc);
        Ok(NeutralPass { root, pipeline: crate::host::own_pipeline(made, "ambient neutral")? })
    }
}

/// Replaces only the diffuse probe UAV, before materials and the UI are composed.
pub(crate) fn neutral_after(
    list: &HostList,
    role: Role,
    desc: &D3D12_RESOURCE_DESC,
    image: D3D12_GPU_DESCRIPTOR_HANDLE,
) -> bool {
    let Some(level) = neutral_level().filter(|_| neutral_image(role, desc)) else {
        return false;
    };
    static PASS: OnceLock<Option<NeutralPass>> = OnceLock::new();
    let Some(pass) = PASS.get_or_init(|| {
        make_neutral(&host()?.device)
            .inspect_err(|error| tracing::warn!(%error, "neutral probe replacement unavailable"))
            .ok()
    }) else {
        return false;
    };
    let words = [level.to_bits(), desc.Width as u32, desc.Height];
    let l = &list.list;
    crate::cardzones::own(list, "layer: ambient neutral");
    crate::barriers::uav_wait(list);
    crate::barriers::drop_covered::work(list);
    crate::barriers::dirty_stages::mark_compute(list);
    // SAFETY: the title just wrote this UAV; its heap remains set.
    unsafe {
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, 3, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, image);
        l.SetPipelineState(&pass.pipeline);
        l.Dispatch((desc.Width as u32).div_ceil(8), desc.Height.div_ceil(8), 1);
    }
    crate::barriers::uav_wait(list);
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| tracing::info!(level, "neutral probe replacement recorded (XIAOHU_PROBE_NEUTRAL)"));
    true
}

/// Whether the light of a frame has been kept.
static KEPT: AtomicBool = AtomicBool::new(false);
/// Whether the points have been gathered once.
static GATHERED: AtomicBool = AtomicBool::new(false);
/// Whether a list has the pass that weighs the title's probes against the
/// points (`sky_map`): until one does, `reflect_light_indoor` leaves every
/// texel as it is, and its dispatch is left out.
static SKY_MAPPED: AtomicBool = AtomicBool::new(false);

fn bound_asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        env_os("XIAOHU_AMBIENT_SPECULAR_BOUND", "VICTORY_AMBIENT_SPECULAR_BOUND").is_some_and(|v| v == "1")
    })
}

/// What the passes read and write, as views in the heap the list has set.
pub(crate) struct Views {
    /// The image the title's program just wrote.
    pub(crate) image: D3D12_GPU_DESCRIPTOR_HANDLE,
    /// The scene's depth, for [`Role::Resolve`] and [`Role::Miss`].
    pub(crate) depth: D3D12_GPU_DESCRIPTOR_HANDLE,
    /// The size of the image, and how many slices it has.
    pub(crate) size: [u32; 2],
    pub(crate) slices: u32,
    /// The size of the depth (the image's except for [`Role::Miss`]).
    pub(crate) depth_size: [u32; 2],
}

struct Said {
    ran: AtomicU64,
    frames: AtomicU64,
    water: AtomicU64,
    not_ready: AtomicU64,
    bound: AtomicU64,
    last_frame: AtomicU64,
    layers: AtomicU64,
}

static SAID_MISS: Said = Said {
    ran: AtomicU64::new(0),
    frames: AtomicU64::new(0),
    water: AtomicU64::new(0),
    not_ready: AtomicU64::new(0),
    bound: AtomicU64::new(0),
    last_frame: AtomicU64::new(u64::MAX),
    layers: AtomicU64::new(0),
};

/// What came of a dispatch of the miss program, counted for telemetry.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum MissNote {
    Ran(u32),
    Water,
    NotReady,
    Bound,
}

pub(crate) fn note_miss(note: MissNote) {
    use AtomicOrdering::Relaxed;
    if specular().is_none() {
        return;
    }
    let s = &SAID_MISS;
    match note {
        MissNote::Ran(layer) => {
            s.ran.fetch_add(1, Relaxed);
            s.layers.fetch_or(1 << layer.min(3), Relaxed);
            let frame = crate::frame::current();
            if s.last_frame.swap(frame, Relaxed) != frame {
                s.frames.fetch_add(1, Relaxed);
            }
        }
        MissNote::Water => {
            s.water.fetch_add(1, Relaxed);
        }
        MissNote::NotReady => {
            s.not_ready.fetch_add(1, Relaxed);
        }
        MissNote::Bound => {
            s.bound.fetch_add(1, Relaxed);
        }
    }
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let now = std::time::Instant::now();
    let Some(since) = *last else {
        *last = Some(now);
        return;
    };
    if now.duration_since(since).as_secs_f32() < 10.0 {
        return;
    }
    *last = Some(now);
    let layers = s.layers.swap(0, Relaxed);
    let named: Vec<&str> = [(1, "opaque"), (2, "alpha"), (4, "water"), (8, "other")]
        .iter()
        .filter(|(bit, _)| layers & bit != 0)
        .map(|(_, name)| *name)
        .collect();
    let Specular { share, sky, cap } = specular().unwrap_or(Specular { share: 0.0, sky: 0.0, cap: 1.0 });
    tracing::info!(
        "a stand-in for reflections (XIAOHU_AMBIENT_SPECULAR={share},{sky},{cap}) in the last {:.0} s: \
         {} frames, {} dispatches of CS_RayMiss followed (surfaces: {}); {} of water/alpha, \
         {} before a frame's light was kept, {} without a depth (XIAOHU_AMBIENT_SPECULAR_BOUND=1: {})",
        now.duration_since(since).as_secs_f32(),
        s.frames.swap(0, Relaxed),
        s.ran.swap(0, Relaxed),
        if named.is_empty() { "none".to_owned() } else { named.join(", ") },
        s.water.swap(0, Relaxed),
        s.not_ready.swap(0, Relaxed),
        s.bound.swap(0, Relaxed),
        if bound_asked() { "on" } else { "off" },
    );
}

/// After a dispatch of the miss program whose tables hold the rays' image
/// (`views.image`) and no depth of the picture.
pub(crate) fn without_depth_with(list: &HostList, views: &Views, seed: bool) -> bool {
    use AtomicOrdering::Relaxed;
    let Some((share, sky, cap)) = miss_params(specular(), seed) else {
        return false;
    };
    let guarded = guard();
    if (!seed && !bound_asked()) || (!guarded && !KEPT.load(Relaxed)) {
        return false;
    }
    let Some(pass) = pass() else {
        return false;
    };
    let Some(bound) = &pass.bound else {
        return false;
    };
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        tracing::info!(
            size = ?views.size,
            share,
            sky,
            cap,
            seed,
            "a stand-in for reflections without the scene's depth"
        );
    });
    list.keep(&pass.cells);
    list.keep(&pass.points);
    let gathered = if GATHERED.load(Relaxed) { 1.0f32 } else { 0.0 };
    let mut words = [0u32; 13];
    for (to, v) in words.iter_mut().zip([share, sky, gathered]) {
        *to = v.to_bits();
    }
    words[9] = cap.to_bits();
    words[12] = probe_filter_flags(chroma_scrub(), ambient_filter());
    let l = &list.list;
    crate::cardzones::own(list, "layer: ambient reflections");
    crate::barriers::uav_wait(list);
    crate::barriers::drop_covered::work(list);
    crate::barriers::dirty_stages::mark_compute(list);
    // SAFETY: an open list with the heap of the view set; buffers the list keeps.
    unsafe {
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, 13, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, views.image);
        l.SetComputeRootDescriptorTable(2, views.image);
        l.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
        l.SetPipelineState(bound);
        l.Dispatch(views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
    }
    crate::barriers::uav_wait(list);
    true
}

/// Clamps a reflection UAV (`packed = true` for `R32_UINT` `R9G9B9E5` at
/// [`REFLECT_PACKED`]; `packed = false` for `R11G11B10_FLOAT` at
/// [`REFLECT_FLOAT`]) after `CS_TemporalResolve2_Opaque*` (`Role::Reflect`).
pub(crate) fn clamp_reflect_after(list: &HostList, views: &Views, packed: bool) -> bool {
    use AtomicOrdering::Relaxed;
    let cap = reflect_cap();
    if cap <= 0.0 {
        return false;
    }
    let level = match set() {
        Set::Estimate(level) => level,
        _ => return false,
    };
    if !guard() && !KEPT.load(Relaxed) {
        return false;
    }
    let Some(pass) = pass() else {
        return false;
    };
    let Some(pso) = (if packed { pass.clamp_reflect.as_ref() } else { pass.clamp_reflect_f32.as_ref() }) else {
        return false;
    };
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        tracing::info!(
            size = ?views.size,
            packed,
            cap,
            "opaque glossy reflection luminance clamp enabled (XIAOHU_AMBIENT_REFLECT)"
        );
    });
    list.keep(&pass.cells);
    list.keep(&pass.points);
    let mut words = [0u32; 13];
    words[0] = level.to_bits();
    words[10] = cap.to_bits();
    words[12] = probe_filter_flags(chroma_scrub(), ambient_filter());
    let l = &list.list;
    crate::cardzones::own(list, "layer: ambient reflect clamp");
    crate::barriers::uav_wait(list);
    crate::barriers::drop_covered::work(list);
    crate::barriers::dirty_stages::mark_compute(list);
    // SAFETY: an open list with the program's view heap set; the title's
    // program just wrote `views.image` with matching format/dimension.
    unsafe {
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, 13, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, views.image);
        l.SetComputeRootDescriptorTable(2, views.image);
        l.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
        l.SetPipelineState(pso);
        l.Dispatch(views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
    }
    crate::barriers::uav_wait(list);
    true
}

/// After the title's program of that role, in `list` with the program's view
/// heap set. Replaces the list's compute root signature and pipeline; false if
/// it recorded nothing.
pub(crate) fn after_with(
    list: &HostList,
    role: Role,
    views: &Views,
    force_zero_sky: bool,
    skip_gather: bool,
    miss_layer: u32,
) -> bool {
    if role == Role::Reflect {
        return clamp_reflect_after(list, views, true);
    }
    use AtomicOrdering::Relaxed;
    let Some(pass) = pass() else {
        return false;
    };
    let indoor = indoor_light();
    let miss_mode = miss_params(specular(), force_zero_sky);
    let use_indoor_miss = role == Role::Miss
        && miss_mode.is_none()
        && indoor
        && pass.reflect_indoor.is_some()
        && SKY_MAPPED.load(Relaxed);
    let (level, constant, sky_cap) = match (role, set(), miss_mode) {
        (Role::Miss, _, Some((share, sky, cap))) => (share, sky, cap),
        (Role::Miss, _, None) if use_indoor_miss => (0.75, 0.0, 1.0),
        (Role::Miss, _, None) => return false,
        (Role::Radiance, Set::Off, Some(_)) => (0.0, 0.0, 1.0),
        (Role::Radiance | Role::Resolve, Set::Off, None) if indoor => (0.0, 0.0, 1.0),
        (_, Set::Off, _) => return false,
        (_, Set::Estimate(level), _) => (level, 0.0f32, 1.0),
        (_, Set::Constant(level), _) => (0.0, level, 1.0),
    };
    let estimate = role == Role::Miss || constant == 0.0;
    let guarded = guard();
    if role != Role::Radiance && estimate && !guarded && !KEPT.load(Relaxed) {
        if role == Role::Miss {
            note_miss(MissNote::NotReady);
        }
        return false;
    }
    if role == Role::Air && (constant > 0.0 || air() == 0.0) {
        return false;
    }
    if role == Role::Alpha && (constant > 0.0 || alpha() == 0.0) {
        return false;
    }
    static SAID: Mutex<u32> = Mutex::new(0);
    {
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if *said < 8 {
            *said += 1;
            tracing::info!(?role, size = ?views.size, level, constant, sky_cap, "a stand-in for the indirect light");
        }
    }
    list.keep(&pass.cells);
    list.keep(&pass.points);
    let [strength, radius] = shade();
    let floats = [level, constant, strength, radius, 0.1, 0.45];
    let mut words = [0u32; 13];
    for (to, v) in words.iter_mut().zip(floats) {
        *to = v.to_bits();
    }
    words[6] = views.depth_size[0];
    words[7] = views.depth_size[1];
    words[8] = 0.04f32.to_bits();
    words[9] = if role == Role::Miss { sky_cap } else { most() }.to_bits();
    words[10] = match role {
        Role::Alpha => alpha(),
        Role::Reflect => reflect_cap(),
        _ => air(),
    }
    .to_bits();
    words[11] = if once() { 1.0f32 } else { 0.0 }.to_bits();
    words[12] = probe_filter_flags(chroma_scrub(), ambient_filter());
    let l = &list.list;
    crate::cardzones::own(list, "layer: ambient stand-in");
    let (gx, gy, gz) = gather_dispatch(pass.fast);
    crate::barriers::uav_wait(list);
    // SAFETY: an open list with the heap of the views set; buffers the list keeps.
    unsafe {
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, 13, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, views.depth);
        l.SetComputeRootDescriptorTable(2, views.image);
        l.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
        let run = |pso: &ID3D12PipelineState, x, y, z| {
            crate::barriers::drop_covered::work(list);
            crate::barriers::dirty_stages::mark_compute(list);
            l.SetPipelineState(pso);
            l.Dispatch(x, y, z);
            crate::barriers::uav_wait(list);
        };
        let run_bufs = |pso: &ID3D12PipelineState, x, y, z, bufs: &[&ID3D12Resource]| {
            crate::barriers::drop_covered::work(list);
            crate::barriers::dirty_stages::mark_compute(list);
            l.SetPipelineState(pso);
            l.Dispatch(x, y, z);
            crate::barriers::uav_wait_buffers(list, bufs);
        };
        match role {
            Role::Radiance => {
                // `keep` writes only `pass.cells` (`mean` reads `cells` next);
                // keep the trailing global `uav_wait` after `mean` for WAR on `views.image`.
                run_bufs(&pass.keep, 8, 9, 1, &[&pass.cells]);
                run(&pass.mean, 1, 1, 1);
                KEPT.store(true, Relaxed);
            }
            Role::Air | Role::Alpha => {
                if let Some(air) = pass.air.as_ref() {
                    run(air, views.size[0].div_ceil(8), views.size[1].div_ceil(8), views.slices.div_ceil(2));
                }
            }
            Role::Reflect => {}
            Role::Resolve => {
                // (With a constant for the diffuse light the reflections indoors
                // need the points all the same, once a frame's light is kept.)
                if constant == 0.0
                    || ((guarded || KEPT.load(Relaxed))
                        && resolve_gathers(set(), specular().is_some(), indoor && pass.sky_map.is_some(), false))
                {
                    // `place` writes only `pass.cells`; `gather` writes only `pass.points`.
                    // `sky_map` reads `views.image` before `raise` writes it, so `sky_map`
                    // keeps the global `uav_wait` for WAR on `views.image`.
                    run_bufs(&pass.place, 8, 9, 1, &[&pass.cells]);
                    run_bufs(&pass.gather, gx, gy, gz, &[&pass.points]);
                    GATHERED.store(true, Relaxed);
                    if let Some(sky_map) = pass.sky_map.as_ref() {
                        run(sky_map, 8, 9, 1);
                        SKY_MAPPED.store(true, Relaxed);
                    }
                }
                if set() != Set::Off {
                    run(&pass.raise, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
                }
            }
            Role::Miss => {
                let need_gather = should_gather_in_miss(
                    pass.fast,
                    skip_gather,
                    resolve_gathers(
                        set(),
                        specular().is_some(),
                        indoor && pass.sky_map.is_some(),
                        neutral_level().is_some(),
                    ),
                    guarded,
                    GATHERED.load(Relaxed),
                );
                if need_gather {
                    run_bufs(&pass.place, 8, 9, 1, &[&pass.cells]);
                    run_bufs(&pass.gather, gx, gy, gz, &[&pass.points]);
                    GATHERED.store(true, Relaxed);
                }
                if use_indoor_miss {
                    if miss_layer == MISS_OPAQUE
                        && let Some(meter) = pass.miss_meter.as_ref()
                    {
                        run(meter, 1, 1, 1);
                    }
                    if let Some(reflect_indoor) = pass.reflect_indoor.as_ref() {
                        run(reflect_indoor, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
                    }
                } else if let Some(reflect) = pass.reflect.as_ref() {
                    run(reflect, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
                }
            }
        }
    }
    true
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn rt_shadow_hashes_are_sorted_and_complete() {
        assert_eq!(RT_SHADOW_HASHES.len(), 34);
        assert!(RT_SHADOW_HASHES.windows(2).all(|w| w[0] < w[1]));
        for hash in RT_SHADOW_HASHES {
            assert_eq!(hash.len(), 16);
            assert!(is_rt_shadow_hash(hash));
        }
        assert!(!is_rt_shadow_hash("06bb6e728c7c99bf"));
        assert!(!is_rt_shadow_hash("0000000000000000"));
    }

    #[test]
    fn roles_by_hash_and_container_name() {
        assert_eq!(role_by_hash_with_opts("2fc5d11ece80c884", false, false), Some(Role::Resolve));
        assert_eq!(role_by_hash_with_opts("e6d8226a6870f577", false, false), Some(Role::Radiance));
        assert_eq!(role_by_hash_with_opts("b7de1a805fbbac3c", false, false), Some(Role::Air));
        assert_eq!(role_by_hash_with_opts("0b922bb75dab88ed", false, false), None);
        assert_eq!(role_by_hash_with_opts("0b922bb75dab88ed", true, false), Some(Role::Alpha));
        assert_eq!(role_by_hash_with_opts("71883e40620a567a", false, false), None);
        assert_eq!(role_by_hash_with_opts("71883e40620a567a", false, true), Some(Role::Reflect));
        assert_eq!(role_by_hash_with_opts("06bb6e728c7c99bf", false, false), Some(Role::Miss));
        assert_eq!(role_by_hash_with_opts("47ab71a31354a7c6", true, true), None);

        assert_eq!(role_with_opts(b"..CS_ScreenProbes_TemporalResolve_a911b49c_Wrapped..", false, false), Some(Role::Resolve));
        assert_eq!(role_with_opts(b"..CS_CacheScreenSpaceRadiance_eed2fc35..", false, false), Some(Role::Radiance));
        assert_eq!(role_with_opts(b"CS_AccumulateLocalLightInscatteringVolume_7e2f5eef", false, false), Some(Role::Air));
        assert_eq!(role_with_opts(b"..CS_SpatialFilterAlpha_08e7839f..", true, false), Some(Role::Alpha));
        assert_eq!(role_with_opts(b"..CS_TemporalResolve2_Opaque_FrameStatistics_357e0818..", false, true), Some(Role::Reflect));
        assert_eq!(role_with_opts(b"..CS_RayMiss_de6b91a6_Wrapped..", false, false), Some(Role::Miss));
        assert_eq!(role_with_opts(b"..CS_RayMiss_Volumetrics_3c5d8c00_Wrapped..", true, true), None);
        assert_eq!(role_with_opts(b"..CS_ScreenProbe_RayMiss_80a88544_Wrapped..", true, true), None);
    }

    #[test]
    fn settings_and_hw_rt_gating() {
        let s = OsStr::new;
        // Default ON when RT is off, strictly OFF when HW RT is on.
        assert_eq!(set_from(None, false), Set::Estimate(DEFAULT_AMBIENT_LEVEL));
        assert_eq!(set_from(Some("0"), false), Set::Off);
        assert_eq!(set_from(Some("off"), false), Set::Off);
        assert_eq!(set_from(Some("constant:0.3"), false), Set::Constant(0.3));
        assert_eq!(set_from(None, true), Set::Off);
        assert_eq!(set_from(Some("0.8"), true), Set::Off);

        // Opt-in indoor bloom override bundle: default OFF when unset, strictly OFF when HW RT is on.
        assert!(!indoor_bloom_fix_from(None, false));
        assert!(indoor_bloom_fix_from(Some(s("1")), false));
        assert!(!indoor_bloom_fix_from(Some(s("0")), false));
        assert!(!indoor_bloom_fix_from(Some(s("off")), false));
        assert!(!indoor_bloom_fix_from(None, true));
        assert!(!indoor_bloom_fix_from(Some(s("1")), true));

        // Sky-occlusion-aware indoor reflection stand-in: default ON when RT is off, strictly OFF when HW RT is on.
        assert!(indoor_light_from(None, false));
        assert!(indoor_light_from(Some(s("1")), false));
        assert!(!indoor_light_from(Some(s("0")), false));
        assert!(!indoor_light_from(Some(s("off")), false));
        assert!(!indoor_light_from(None, true));
        assert!(!indoor_light_from(Some(s("1")), true));
        assert_eq!(point_bytes_for(true, true), POINT_BYTES_INDOOR);
        assert_eq!(point_bytes_for(false, true), POINT_BYTES_INDOOR);

        // Indoor room-memory, fog inscattering, and far-weight fix: default ON when RT is off,
        // =0 restores old behaviour exactly, strictly OFF when HW RT is on.
        assert!(room_fix_from(None, false));
        assert!(room_fix_from(Some(s("1")), false));
        assert!(room_fix_from(Some(s("on")), false));
        assert!(!room_fix_from(Some(s("0")), false));
        assert!(!room_fix_from(Some(s("off")), false));
        assert!(!room_fix_from(Some(s("false")), false));
        assert!(!room_fix_from(None, true));
        assert!(!room_fix_from(Some(s("1")), true));

        // Sunlit indoor floor patch & reflection sky-bypass guard: default OFF,
        // =1/on/true enables when RT is off, strictly OFF when HW RT is on.
        assert!(!sun_guard_from(None, false));
        assert!(sun_guard_from(Some(s("1")), false));
        assert!(sun_guard_from(Some(s("on")), false));
        assert!(sun_guard_from(Some(s("true")), false));
        assert!(!sun_guard_from(Some(s("0")), false));
        assert!(!sun_guard_from(Some(s("off")), false));
        assert!(!sun_guard_from(Some(s("false")), false));
        assert!(!sun_guard_from(None, true));
        assert!(!sun_guard_from(Some(s("1")), true));

        assert_eq!(room_near_from(None, false), xiaohu_core::menu_defaults::AMBIENT_ROOM_NEAR);
        assert!(!room_near_from(None, true));
        assert!(room_near_from(Some(s("1")), false));
        assert!(!room_near_from(Some(s("0")), false));
        assert!(!room_near_from(Some(s("1")), true));
        assert!(!sun_halo_from(None, false));
        assert!(sun_halo_from(Some(s("1")), false));
        assert!(!sun_halo_from(Some(s("1")), true));

        assert!(!rt_shadow_skip_from(None, false));
        assert!(!rt_shadow_skip_from(Some(s("0")), false));
        assert!(rt_shadow_skip_from(Some(s("1")), false));
        assert!(!rt_shadow_skip_from(Some(s("1")), true));

        assert!(fast_from(None));
        assert!(fast_from(Some(s("1"))));
        assert!(!fast_from(Some(s("0"))));
        assert!(!fast_from(Some(s("off"))));

        assert_eq!(hold_from(None, false), 0.0);
        assert_eq!(hold_from(None, true), 0.5);
        assert_eq!(hold_from(Some("0.6"), false), 0.6);
        assert_eq!(hold_from(Some("0"), true), 0.0);

        assert_eq!(reflect_cap_from(None, false), 0.0);
        assert_eq!(reflect_cap_from(None, true), 3.0);
        assert_eq!(reflect_cap_from(Some("2.5"), false), 2.5);
        assert_eq!(reflect_cap_from(Some("0"), true), 0.0);

        assert_eq!(alpha_from(None, false), 0.0);
        assert_eq!(alpha_from(Some("0"), false), 0.0);
        assert_eq!(alpha_from(Some("off"), false), 0.0);
        assert_eq!(alpha_from(Some("1.5"), false), 1.5);
        assert_eq!(alpha_from(Some("32"), false), 16.0);
        assert_eq!(alpha_from(Some("1.5"), true), 0.0);

        assert!(raymiss_keep_from(None, false));
        assert!(!raymiss_keep_from(Some(s("off")), false));
        assert!(!raymiss_keep_from(Some(s("rt")), false));
        assert!(!raymiss_keep_from(Some(s("0")), false));
        assert!(raymiss_keep_from(Some(s("1")), false));
        assert!(raymiss_keep_from(None, true));
        assert!(raymiss_keep_from(Some(s("rt")), true));
        assert!(raymiss_keep_from(Some(s("0")), true));

        assert_eq!(parse_specular(""), None);
        assert_eq!(parse_specular("0"), None);
        assert_eq!(parse_specular("1, 0.6, 1.5"), Some(Specular { share: 1.0, sky: 0.6, cap: 1.5 }));

        assert_eq!(default_ambient_filter(false), 0);
        assert_eq!(default_ambient_filter(true), 2);
        assert_eq!(parse_ambient_filter(None, default_ambient_filter(false)), 0);
        assert_eq!(parse_ambient_filter(None, default_ambient_filter(true)), 2);
        assert_eq!(parse_ambient_filter(Some("0"), 2), 0);
        assert_eq!(parse_ambient_filter(Some("1"), 0), 1);
        assert_eq!(parse_ambient_filter(Some("2"), 0), 2);
        assert_eq!(probe_filter_flags(false, 1), 0);
        assert_eq!(probe_filter_flags(true, 1), 1);
        assert_eq!(probe_filter_flags(false, 2), 2);
        assert_eq!(probe_filter_flags(true, 2), 3);
        assert_eq!(probe_filter_flags(false, 0), 4);

        assert_eq!(most_from(None, false), 4.0);
        assert_eq!(most_from(None, true), 1.5);
        assert_eq!(most_from(Some("2.5"), true), 2.5);
        assert_eq!(point_bytes(false), POINT_BYTES);
        assert_eq!(point_bytes(true), POINT_BYTES_GUARDED);
        assert_eq!(gather_dispatch(false), (20, 45, 1));
        assert_eq!(gather_dispatch(true), (20, 12, 1));
        assert!(!chroma_scrub_for(None));
        assert!(chroma_scrub_for(Some(s("1"))));

        assert_eq!(shade_from(None), [0.0, 0.6]);
        assert_eq!(shade_from(Some("1.0,0.6")), [1.0, 0.6]);
        assert_eq!(shade_from(Some("1.0")), [1.0, 0.6]);
        assert_eq!(shade_from(Some("0,0")), [0.0, 0.0]);
        assert_eq!(shade_from(Some("-1,nan")), [0.0, 0.6]);
    }

    /// A part no switch asks for is not made: it would be made in a frame.
    #[test]
    fn parts_nothing_asks_for_are_not_made() {
        let warp = WarpHarness::new();
        let plain = warp.make_pass(ShaderOpts { air: false, reflect: false, ..launcher_opts(true) });
        assert!(plain.air.is_none() && plain.reflect.is_none() && plain.bound.is_none());
        assert!(plain.sky_map.is_some() && plain.miss_meter.is_some() && plain.reflect_indoor.is_some());
        let asked = warp.make_pass(launcher_opts(true));
        assert!(asked.air.is_some() && asked.reflect.is_some() && asked.bound.is_some());
    }

    /// The misses gather for themselves exactly where the title's resolve does
    /// not in each frame: else the points stay those of the first frame, or are
    /// never there (with the guard).
    #[test]
    fn the_misses_gather_where_the_resolve_does_not() {
        let (estimate, constant) = (Set::Estimate(0.8), Set::Constant(0.3));
        // (what the diffuse light is, a specular stand-in, reflections indoors, a neutral level) -> the resolve gathers
        for (set, specular, indoor, neutral, gathers) in [
            (estimate, false, true, false, true), // the default
            (estimate, true, true, false, true),
            (estimate, false, false, false, true),
            (estimate, true, true, true, false),
            (Set::Off, false, true, false, true),
            (Set::Off, true, true, false, false),
            (Set::Off, true, true, true, false),
            (constant, false, true, false, true),
            (constant, false, false, false, false),
            (constant, true, true, false, false),
        ] {
            let what = format!("{set:?} specular {specular} indoor {indoor} neutral {neutral}");
            assert_eq!(resolve_gathers(set, specular, indoor, neutral), gathers, "{what}");
            for guarded in [false, true] {
                // In the frames after the first gather.
                let misses = should_gather_in_miss(true, false, gathers, guarded, true);
                assert_eq!(misses, !gathers, "{what} guarded {guarded}");
            }
        }
    }

    #[test]
    fn neutral_probe_settings_and_image_scope() {
        for value in ["", "0", "off", "-1", "nan", "inf", "constant:0.3"] {
            assert_eq!(parse_neutral(value), None, "{value}");
        }
        assert_eq!(parse_neutral(" 0.3 "), Some(0.3));
        assert_eq!(parse_neutral("100"), Some(2.0));
        assert!(neutral_uav(None));
        let mut view = [0u32; 10];
        view[0] = 42;
        view[1] = 4;
        assert!(neutral_uav(Some(&view)));
        for (word, value) in [(0, 26), (1, 5), (4, 1), (5, 1)] {
            let mut invalid = view;
            invalid[word] = value;
            assert!(!neutral_uav(Some(&invalid)));
        }
        let image = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_UINT,
            Width: 1280,
            Height: 720,
            DepthOrArraySize: 1,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        assert!(neutral_image(Role::Resolve, &image));
        for role in [Role::Radiance, Role::Air, Role::Alpha, Role::Reflect, Role::Miss] {
            assert!(!neutral_image(role, &image));
        }
    }

    #[test]
    fn all_hlsl_passes_compile_in_legacy_and_bloom_fix_variants() {
        let passes = [
            ("KEEP", s!("keep")),
            ("KEEP", s!("mean")),
            ("PLACE", s!("place")),
            ("GATHER", s!("gather")),
            ("RAISE", s!("raise")),
            ("AIR", s!("clear_air")),
            ("REFLECT", s!("reflect_light")),
            ("BOUND", s!("bound_light")),
            ("CLAMP_REFLECT", s!("clamp_reflect")),
            ("CLAMP_REFLECT_F32", s!("clamp_reflect_f32")),
            ("SKY_MAP", s!("sky_map")),
            ("MISS_METER", s!("miss_meter")),
            ("REFLECT_INDOOR", s!("reflect_light_indoor")),
        ];
        let legacy = ShaderOpts {
            fast: false,
            gather_tile128: false,
            guard: false,
            air_room: false,
            hold: 0.0,
            sky_cap: false,
            indoor_cap: false,
            clamp_reflect: true,
            indoor_light: false,
            room_fix: false,
            sun_guard: false,
            room_near: false,
            sun_halo: false,
            air: true,
            reflect: true,
        };
        let bloom_fix = ShaderOpts {
            fast: true,
            gather_tile128: false,
            guard: true,
            air_room: true,
            hold: 0.6,
            sky_cap: true,
            indoor_cap: true,
            clamp_reflect: true,
            indoor_light: true,
            room_fix: false,
            sun_guard: false,
            room_near: false,
            sun_halo: false,
            air: true,
            reflect: true,
        };
        let launcher_room_fix = ShaderOpts {
            fast: true,
            gather_tile128: false,
            guard: true,
            air_room: true,
            hold: 0.0,
            sky_cap: false,
            indoor_cap: false,
            clamp_reflect: true,
            indoor_light: true,
            room_fix: true,
            sun_guard: false,
            room_near: false,
            sun_halo: false,
            air: true,
            reflect: true,
        };
        let legacy_room_fix = ShaderOpts { room_fix: true, ..legacy };
        let bloom_room_fix = ShaderOpts { room_fix: true, ..bloom_fix };
        let launcher_sun_guard = ShaderOpts { sun_guard: true, ..launcher_room_fix };
        let legacy_sun_guard = ShaderOpts { sun_guard: true, ..legacy };
        let launcher_room_near = ShaderOpts { room_near: true, ..launcher_room_fix };
        let legacy_room_near = ShaderOpts { room_near: true, ..legacy };
        let guard_and_near = ShaderOpts { room_near: true, ..launcher_sun_guard };
        let launcher_sun_halo = ShaderOpts { sun_halo: true, ..launcher_room_fix };
        let legacy_sun_halo = ShaderOpts { sun_halo: true, ..legacy };
        // AMBIENT_SUN_HALO is in `gather` and `sky_map` alone, and in neither where the guard is.
        for (part, _) in passes {
            let same = shader_source_for(part, launcher_sun_halo) == shader_source_for(part, launcher_room_fix);
            assert_eq!(same, !matches!(part, "GATHER" | "SKY_MAP"), "{part} with AMBIENT_SUN_HALO");
            let both = ShaderOpts { sun_halo: true, ..launcher_sun_guard };
            assert_eq!(shader_source_for(part, both), shader_source_for(part, launcher_sun_guard), "{part}");
        }
        assert!(!shader_source_for("KEEP", launcher_room_fix).contains("#define AMBIENT_ROOM_NEAR"));
        assert!(!shader_source_for("AIR", legacy).contains("#define AMBIENT_ROOM_FIX"));
        assert!(shader_source_for("AIR", launcher_room_fix).contains("#define AMBIENT_ROOM_FIX 1"));
        assert!(!shader_source_for("RAISE", launcher_room_fix).contains("#define AMBIENT_SUN_GUARD"));
        assert!(shader_source_for("RAISE", launcher_sun_guard).contains("#define AMBIENT_SUN_GUARD 1"));
        for opts in [
            legacy,
            bloom_fix,
            launcher_room_fix,
            legacy_room_fix,
            bloom_room_fix,
            launcher_sun_guard,
            legacy_sun_guard,
            launcher_room_near,
            legacy_room_near,
            guard_and_near,
            launcher_sun_halo,
            legacy_sun_halo,
        ] {
            for (part, entry) in passes {
                let src = shader_source_for(part, opts);
                let code = crate::host::compile(&src, entry, s!("cs_5_1"));
                assert!(code.is_ok(), "part={part} opts={opts:?}: {:?}", code.err());
            }
        }
        // Passes untouched by AMBIENT_SUN_GUARD emit byte-identical DXBC with the guard on or off.
        for (part, entry) in [
            ("PLACE", s!("place")),
            ("AIR", s!("clear_air")),
            ("REFLECT", s!("reflect_light")),
            ("BOUND", s!("bound_light")),
            ("CLAMP_REFLECT", s!("clamp_reflect")),
            ("CLAMP_REFLECT_F32", s!("clamp_reflect_f32")),
            ("MISS_METER", s!("miss_meter")),
        ] {
            let off = crate::host::compile(&shader_source_for(part, launcher_room_fix), entry, s!("cs_5_1")).unwrap();
            let on = crate::host::compile(&shader_source_for(part, launcher_sun_guard), entry, s!("cs_5_1")).unwrap();
            assert_eq!(off, on, "untouched pass {part} must emit byte-identical DXBC");
        }
        // AMBIENT_ROOM_NEAR is in `mean`, `raise`, `sky_map` and `reflect_light_indoor` alone.
        for (part, entry) in passes {
            if matches!(part, "RAISE" | "SKY_MAP" | "REFLECT_INDOOR") {
                continue;
            }
            let off = crate::host::compile(&shader_source_for(part, launcher_room_fix), entry, s!("cs_5_1")).unwrap();
            let on = crate::host::compile(&shader_source_for(part, launcher_room_near), entry, s!("cs_5_1")).unwrap();
            // SAFETY: a literal of the list above.
            let is_mean = unsafe { entry.as_bytes() } == b"mean";
            assert_eq!(off == on, !is_mean, "{part} with AMBIENT_ROOM_NEAR");
        }
        let wide = ShaderOpts { gather_tile128: true, ..bloom_room_fix };
        let src = shader_source_for("GATHER", wide);
        assert!(crate::host::compile(&src, s!("gather"), s!("cs_5_1")).is_ok());
        let wide_halo = ShaderOpts { sun_halo: true, ..wide };
        assert!(crate::host::compile(&shader_source_for("GATHER", wide_halo), s!("gather"), s!("cs_5_1")).is_ok());
        let wide_guard = ShaderOpts { sun_guard: true, ..wide };
        assert!(crate::host::compile(&shader_source_for("GATHER", wide_guard), s!("gather"), s!("cs_5_1")).is_ok());
        assert!(crate::host::compile(NEUTRAL_SOURCE, s!("neutral"), s!("cs_5_1")).is_ok());
    }

    fn test_luma(c: [f32; 3]) -> f32 {
        c[0] * 0.2126 + c[1] * 0.7152 + c[2] * 0.0722
    }

    pub(crate) fn unpack_rgb9e5(v: u32) -> [f32; 3] {
        let scale = ((v >> 27) as f32 - 24.0).exp2();
        [
            (v & 511) as f32 * scale,
            ((v >> 9) & 511) as f32 * scale,
            ((v >> 18) & 511) as f32 * scale,
        ]
    }

    pub(crate) fn pack_rgb9e5(c: [f32; 3]) -> u32 {
        let c = c.map(|v| v.clamp(0.0, 65408.0));
        let top = c[0].max(c[1]).max(c[2]);
        let mut e = (top.max(1e-9).log2().floor() as i32 + 16).clamp(0, 31);
        let mut scale = ((24 - e) as f32).exp2();
        if top * scale >= 511.5 {
            e = (e + 1).min(31);
            scale = ((24 - e) as f32).exp2();
        }
        let m = c.map(|v| ((v * scale + 0.5) as u32).min(511));
        m[0] | (m[1] << 9) | (m[2] << 18) | ((e as u32) << 27)
    }

    pub(crate) struct WarpHarness {
        pub(crate) device: ID3D12Device,
        queue: ID3D12CommandQueue,
        allocator: ID3D12CommandAllocator,
        fence: ID3D12Fence,
        fence_val: u64,
        pub(crate) heap: ID3D12DescriptorHeap,
        step: u32,
        cpu0: usize,
        gpu0: u64,
        // Drop last so all WARP COM objects are released before another test enters FXC/WARP.
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl WarpHarness {
        pub(crate) fn new() -> Self {
            use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
            use windows::Win32::Graphics::Dxgi::{
                CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1, IDXGIFactory4,
            };
            let _lock = crate::warp_test_lock();
            // SAFETY: WARP creates a real software D3D12 device for unit tests.
            unsafe {
                let factory: IDXGIFactory4 =
                    CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).expect("CreateDXGIFactory2");
                let adapter: IDXGIAdapter1 = factory.EnumWarpAdapter().expect("EnumWarpAdapter");
                let mut device = None;
                D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device)
                    .expect("D3D12CreateDevice(WARP)");
                let device: ID3D12Device = device.expect("WARP device");
                let queue: ID3D12CommandQueue = device
                    .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                        Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                        ..Default::default()
                    })
                    .expect("CreateCommandQueue");
                let allocator: ID3D12CommandAllocator = device
                    .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                    .expect("CreateCommandAllocator");
                let fence: ID3D12Fence =
                    device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("CreateFence");
                let heap: ID3D12DescriptorHeap = device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                        NumDescriptors: 8,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        NodeMask: 0,
                    })
                    .expect("CreateDescriptorHeap");
                let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
                let cpu0 = heap.GetCPUDescriptorHandleForHeapStart().ptr;
                let gpu0 = heap.GetGPUDescriptorHandleForHeapStart().ptr;
                Self { device, queue, allocator, fence, fence_val: 0, heap, step, cpu0, gpu0, _lock }
            }
        }

        fn cpu(&self, slot: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
            D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.cpu0 + (slot * self.step) as usize }
        }

        pub(crate) fn gpu(&self, slot: u32) -> D3D12_GPU_DESCRIPTOR_HANDLE {
            D3D12_GPU_DESCRIPTOR_HANDLE { ptr: self.gpu0 + u64::from(slot * self.step) }
        }

        fn make_buffer(
            &self,
            heap_type: D3D12_HEAP_TYPE,
            bytes: u64,
            flags: D3D12_RESOURCE_FLAGS,
            state: D3D12_RESOURCE_STATES,
        ) -> ID3D12Resource {
            use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
            let heap = D3D12_HEAP_PROPERTIES { Type: heap_type, ..Default::default() };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: bytes,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: flags,
                ..Default::default()
            };
            let mut res: Option<ID3D12Resource> = None;
            // SAFETY: standard committed buffer creation on WARP device.
            unsafe {
                self.device
                    .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut res)
                    .expect("CreateCommittedResource(buffer)");
            }
            res.expect("buffer")
        }

        fn make_pass(&self, opts: ShaderOpts) -> Pass {
            make_with(
                &self.device,
                |bytes| {
                    Some(self.make_buffer(
                        D3D12_HEAP_TYPE_DEFAULT,
                        bytes,
                        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                        D3D12_RESOURCE_STATE_COMMON,
                    ))
                },
                opts,
            )
            .expect("ambient make_with")
        }

        pub(crate) fn make_tex2d(
            &self,
            w: u32,
            h: u32,
            format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
            flags: D3D12_RESOURCE_FLAGS,
            state: D3D12_RESOURCE_STATES,
        ) -> (ID3D12Resource, D3D12_RESOURCE_DESC) {
            use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: u64::from(w),
                Height: h,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                Flags: flags,
                ..Default::default()
            };
            let mut res: Option<ID3D12Resource> = None;
            // SAFETY: standard 2D texture creation on WARP device.
            unsafe {
                self.device
                    .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut res)
                    .expect("CreateCommittedResource(tex2d)");
            }
            (res.expect("tex2d"), desc)
        }

        fn make_tex3d(
            &self,
            w: u32,
            h: u32,
            d: u16,
            format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
            state: D3D12_RESOURCE_STATES,
        ) -> (ID3D12Resource, D3D12_RESOURCE_DESC) {
            use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE3D,
                Width: u64::from(w),
                Height: h,
                DepthOrArraySize: d,
                MipLevels: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            };
            let mut res: Option<ID3D12Resource> = None;
            // SAFETY: standard 3D texture creation on WARP device.
            unsafe {
                self.device
                    .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut res)
                    .expect("CreateCommittedResource(tex3d)");
            }
            (res.expect("tex3d"), desc)
        }

        pub(crate) fn run_list(&mut self, record: impl FnOnce(&ID3D12GraphicsCommandList)) {
            use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
            use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
            use windows::core::Interface;
            // SAFETY: single-threaded synchronous submission on WARP.
            unsafe {
                self.allocator.Reset().expect("allocator Reset");
                let list: ID3D12GraphicsCommandList = self
                    .device
                    .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &self.allocator, None)
                    .expect("CreateCommandList");
                record(&list);
                list.Close().expect("list Close");
                self.queue.ExecuteCommandLists(&[Some(list.cast().expect("ID3D12CommandList"))]);
                self.fence_val += 1;
                self.queue.Signal(&self.fence, self.fence_val).expect("Signal");
                let event = CreateEventW(None, false, false, None).expect("CreateEventW");
                self.fence.SetEventOnCompletion(self.fence_val, event).expect("SetEventOnCompletion");
                let wait = WaitForSingleObject(event, 30_000);
                CloseHandle(event).expect("CloseHandle");
                assert_eq!(wait, WAIT_OBJECT_0, "WARP fence wait");
                self.device.GetDeviceRemovedReason().expect("WARP device removed");
            }
        }

        fn uav_barrier(list: &ID3D12GraphicsCommandList) {
            let barrier = D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER::default()),
                },
            };
            // SAFETY: global UAV barrier with null resource pointer.
            unsafe { list.ResourceBarrier(&[barrier]) };
        }

        fn upload_buffer_f32x4(&mut self, dst: &ID3D12Resource, dst_offset_elems: u64, data: &[[f32; 4]]) {
            let bytes = std::mem::size_of_val(data) as u64;
            let upload = self.make_buffer(
                D3D12_HEAP_TYPE_UPLOAD,
                bytes,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_GENERIC_READ,
            );
            // SAFETY: mapping freshly created upload buffer of exact byte length.
            unsafe {
                let mut ptr = std::ptr::null_mut();
                upload.Map(0, None, Some(&mut ptr)).expect("map upload");
                std::ptr::copy_nonoverlapping(data.as_ptr().cast::<u8>(), ptr.cast::<u8>(), bytes as usize);
                upload.Unmap(0, None);
            }
            self.run_list(|list| {
                // SAFETY: `dst` starts in COMMON (buffer decay), auto-promotes to COPY_DEST.
                unsafe { list.CopyBufferRegion(dst, dst_offset_elems * 16, &upload, 0, bytes) };
            });
        }

        fn read_buffer_f32x4(&mut self, src: &ID3D12Resource, src_offset_elems: u64, count: usize) -> Vec<[f32; 4]> {
            let bytes = (count * 16) as u64;
            let rb = self.make_buffer(
                D3D12_HEAP_TYPE_READBACK,
                bytes,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );
            self.run_list(|list| {
                // SAFETY: `src` starts in COMMON (buffer decay), auto-promotes to COPY_SOURCE.
                unsafe { list.CopyBufferRegion(&rb, 0, src, src_offset_elems * 16, bytes) };
            });
            let mut out = vec![[0.0f32; 4]; count];
            // SAFETY: reading back after fence wait.
            unsafe {
                let mut ptr = std::ptr::null_mut();
                rb.Map(0, None, Some(&mut ptr)).expect("map readback");
                std::ptr::copy_nonoverlapping(ptr.cast::<u8>(), out.as_mut_ptr().cast::<u8>(), bytes as usize);
                rb.Unmap(0, None);
            }
            out
        }

        pub(crate) fn upload_tex<T: Copy>(
            &mut self,
            tex: &ID3D12Resource,
            desc: &D3D12_RESOURCE_DESC,
            data: &[T],
            before: D3D12_RESOURCE_STATES,
            after: D3D12_RESOURCE_STATES,
        ) {
            use std::mem::ManuallyDrop;
            let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
            let mut total_bytes = 0u64;
            // SAFETY: querying copyable footprint for subresource 0.
            unsafe {
                self.device.GetCopyableFootprints(
                    desc,
                    0,
                    1,
                    0,
                    Some(&mut footprint),
                    None,
                    None,
                    Some(&mut total_bytes),
                );
            }
            let upload = self.make_buffer(
                D3D12_HEAP_TYPE_UPLOAD,
                total_bytes,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_GENERIC_READ,
            );
            let w = desc.Width as usize;
            let h = desc.Height as usize;
            let d = usize::from(desc.DepthOrArraySize);
            let row_pitch = footprint.Footprint.RowPitch as usize;
            let slice_pitch = row_pitch * h;
            assert_eq!(data.len(), w * h * d);
            // SAFETY: copying tightly packed slice/row data into pitched upload buffer.
            unsafe {
                let mut ptr = std::ptr::null_mut();
                upload.Map(0, None, Some(&mut ptr)).expect("map tex upload");
                let base = ptr.cast::<u8>().add(footprint.Offset as usize);
                for z in 0..d {
                    for y in 0..h {
                        let dst = base.add(z * slice_pitch + y * row_pitch).cast::<T>();
                        let src = data.as_ptr().add((z * h + y) * w);
                        std::ptr::copy_nonoverlapping(src, dst, w);
                    }
                }
                upload.Unmap(0, None);
            }
            self.run_list(|list| {
                let src_loc = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: ManuallyDrop::new(Some(upload.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
                };
                let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: ManuallyDrop::new(Some(tex.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                // SAFETY: valid states and copy locations kept alive through Close.
                unsafe {
                    if before != D3D12_RESOURCE_STATE_COPY_DEST {
                        list.ResourceBarrier(&[crate::host::transition(tex, before, D3D12_RESOURCE_STATE_COPY_DEST)]);
                    }
                    list.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, None);
                    if after != D3D12_RESOURCE_STATE_COPY_DEST {
                        list.ResourceBarrier(&[crate::host::transition(tex, D3D12_RESOURCE_STATE_COPY_DEST, after)]);
                    }
                }
                drop(ManuallyDrop::into_inner(src_loc.pResource));
                drop(ManuallyDrop::into_inner(dst_loc.pResource));
            });
        }

        pub(crate) fn read_tex<T: Copy + Default>(
            &mut self,
            tex: &ID3D12Resource,
            desc: &D3D12_RESOURCE_DESC,
            cur_state: D3D12_RESOURCE_STATES,
        ) -> Vec<T> {
            use std::mem::ManuallyDrop;
            let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
            let mut total_bytes = 0u64;
            // SAFETY: querying copyable footprint for subresource 0.
            unsafe {
                self.device.GetCopyableFootprints(
                    desc,
                    0,
                    1,
                    0,
                    Some(&mut footprint),
                    None,
                    None,
                    Some(&mut total_bytes),
                );
            }
            let rb = self.make_buffer(
                D3D12_HEAP_TYPE_READBACK,
                total_bytes,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );
            self.run_list(|list| {
                let src_loc = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: ManuallyDrop::new(Some(tex.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: ManuallyDrop::new(Some(rb.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
                };
                // SAFETY: valid states and copy locations.
                unsafe {
                    list.ResourceBarrier(&[crate::host::transition(
                        tex,
                        cur_state,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                    )]);
                    list.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, None);
                    list.ResourceBarrier(&[crate::host::transition(
                        tex,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                        cur_state,
                    )]);
                }
                drop(ManuallyDrop::into_inner(src_loc.pResource));
                drop(ManuallyDrop::into_inner(dst_loc.pResource));
            });
            let w = desc.Width as usize;
            let h = desc.Height as usize;
            let d = usize::from(desc.DepthOrArraySize);
            let row_pitch = footprint.Footprint.RowPitch as usize;
            let slice_pitch = row_pitch * h;
            let mut out = vec![T::default(); w * h * d];
            // SAFETY: reading back mapped readback buffer after fence wait.
            unsafe {
                let mut ptr = std::ptr::null_mut();
                rb.Map(0, None, Some(&mut ptr)).expect("map tex readback");
                let base = ptr.cast::<u8>().add(footprint.Offset as usize);
                for z in 0..d {
                    for y in 0..h {
                        let src = base.add(z * slice_pitch + y * row_pitch).cast::<T>();
                        let dst = out.as_mut_ptr().add((z * h + y) * w);
                        std::ptr::copy_nonoverlapping(src, dst, w);
                    }
                }
                rb.Unmap(0, None);
            }
            out
        }

        pub(crate) fn set_srv_2d(&self, slot: u32, tex: &ID3D12Resource, format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT) {
            // SAFETY: valid SRV descriptor creation into our shader-visible heap.
            unsafe {
                self.device.CreateShaderResourceView(
                    tex,
                    Some(&D3D12_SHADER_RESOURCE_VIEW_DESC {
                        Format: format,
                        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                            Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
                        },
                    }),
                    self.cpu(slot),
                );
            }
        }

        pub(crate) fn set_uav_2d(&self, slot: u32, tex: &ID3D12Resource, format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT) {
            // SAFETY: valid 2D UAV descriptor creation into our shader-visible heap.
            unsafe {
                self.device.CreateUnorderedAccessView(
                    tex,
                    None::<&ID3D12Resource>,
                    Some(&D3D12_UNORDERED_ACCESS_VIEW_DESC {
                        Format: format,
                        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                            Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 },
                        },
                    }),
                    self.cpu(slot),
                );
            }
        }

        fn set_uav_3d(&self, slot: u32, tex: &ID3D12Resource, format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT) {
            // SAFETY: valid 3D UAV descriptor creation into our shader-visible heap.
            unsafe {
                self.device.CreateUnorderedAccessView(
                    tex,
                    None::<&ID3D12Resource>,
                    Some(&D3D12_UNORDERED_ACCESS_VIEW_DESC {
                        Format: format,
                        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE3D,
                        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                            Texture3D: D3D12_TEX3D_UAV { WSize: u32::MAX, ..Default::default() },
                        },
                    }),
                    self.cpu(slot),
                );
            }
        }
    }

    fn default_words(width: u32, height: u32, level: f32) -> [u32; 13] {
        [
            level.to_bits(),
            0.0f32.to_bits(),
            0.0f32.to_bits(),
            0.6f32.to_bits(),
            0.1f32.to_bits(),
            0.45f32.to_bits(),
            width,
            height,
            0.04f32.to_bits(),
            4.0f32.to_bits(),
            1.5f32.to_bits(),
            0.0f32.to_bits(),
            probe_filter_flags(false, 0),
        ]
    }

    fn launcher_opts(room_fix: bool) -> ShaderOpts {
        launcher_opts_with_guard(room_fix, false)
    }

    fn launcher_opts_with_guard(room_fix: bool, sun_guard: bool) -> ShaderOpts {
        ShaderOpts {
            fast: true,
            gather_tile128: false,
            guard: true,
            air_room: true,
            hold: 0.0,
            sky_cap: false,
            indoor_cap: false,
            clamp_reflect: false,
            indoor_light: true,
            room_fix,
            sun_guard,
            room_near: false,
            sun_halo: false,
            air: true,
            reflect: true,
        }
    }

    fn launcher_opts_near(room_near: bool) -> ShaderOpts {
        ShaderOpts { room_near, ..launcher_opts(true) }
    }

    /// A room at 0.1 seen from 2 m, with `bright` light at depth `bright_depth`
    /// over the right `columns` of 64: the room's memory after one frame, and
    /// the light `raise` puts on a wall far from it, where the title had none.
    fn room_with(warp: &mut WarpHarness, bright: f32, bright_depth: f32, columns: u32, room_near: bool) -> (f32, f32) {
        let at = |i: u32| if i % 64 >= 64 - columns { (bright, bright_depth) } else { (0.1, 0.05) };
        scene_with(warp, at, 0.0, room_near)
    }

    /// As [`room_with`], with the light and depth of each of the 64x36 texels
    /// from `at`, and `title` the light the title's own program left everywhere.
    fn scene_with(
        warp: &mut WarpHarness,
        at: impl Fn(u32) -> (f32, f32),
        title: f32,
        room_near: bool,
    ) -> (f32, f32) {
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R32G32B32A32_FLOAT,
        };
        const W: u32 = 64;
        const H: u32 = 36;
        let (depth, depth_desc) =
            warp.make_tex2d(W, H, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST);
        let uav = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        let state = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let (radiance, rad_desc) = warp.make_tex2d(W, H, DXGI_FORMAT_R32G32B32A32_FLOAT, uav, state);
        let (light, light_desc) = warp.make_tex2d(W, H, DXGI_FORMAT_R32_UINT, uav, state);
        warp.set_srv_2d(0, &depth, DXGI_FORMAT_R32_FLOAT);
        warp.set_uav_2d(1, &radiance, DXGI_FORMAT_R32G32B32A32_FLOAT);
        warp.set_uav_2d(2, &light, DXGI_FORMAT_R32_UINT);
        let depths: Vec<f32> = (0..W * H).map(|i| at(i).1).collect();
        let lights: Vec<[f32; 4]> = (0..W * H)
            .map(|i| {
                let l = at(i).0;
                [l, l, l, 1.0]
            })
            .collect();
        warp.upload_tex(
            &depth,
            &depth_desc,
            &depths,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        );
        warp.upload_tex(&radiance, &rad_desc, &lights, state, state);
        let left = pack_rgb9e5([title, title, title]);
        warp.upload_tex(&light, &light_desc, &vec![left; (W * H) as usize], state, state);
        let words = default_words(W, H, DEFAULT_AMBIENT_LEVEL);
        let pass = warp.make_pass(launcher_opts_near(room_near));
        let heap = warp.heap.clone();
        let (depth_gpu, rad_gpu, light_gpu) = (warp.gpu(0), warp.gpu(1), warp.gpu(2));
        warp.run_list(|list| unsafe {
            list.SetDescriptorHeaps(&[Some(heap)]);
            list.SetComputeRootSignature(&pass.root);
            list.SetComputeRoot32BitConstants(0, 13, words.as_ptr().cast(), 0);
            list.SetComputeRootDescriptorTable(1, depth_gpu);
            list.SetComputeRootDescriptorTable(2, rad_gpu);
            list.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
            // The cells were placed by the frame before.
            for pso in [&pass.place, &pass.keep] {
                list.SetPipelineState(pso);
                list.Dispatch(8, 9, 1);
                WarpHarness::uav_barrier(list);
            }
            list.SetPipelineState(&pass.mean);
            list.Dispatch(1, 1, 1);
            WarpHarness::uav_barrier(list);
            let (gx, gy, gz) = gather_dispatch(pass.fast);
            list.SetPipelineState(&pass.gather);
            list.Dispatch(gx, gy, gz);
            WarpHarness::uav_barrier(list);
            list.SetComputeRootDescriptorTable(2, light_gpu);
            list.SetPipelineState(&pass.raise);
            list.Dispatch(W.div_ceil(8), H.div_ceil(8), 1);
            WarpHarness::uav_barrier(list);
        });
        let mem = warp.read_buffer_f32x4(&pass.cells, CELLS, 1)[0];
        let px: Vec<u32> = warp.read_tex(&light, &light_desc, state);
        (test_luma([mem[0], mem[1], mem[2]]), test_luma(unpack_rgb9e5(px[((H / 2) * W + 4) as usize])))
    }

    #[test]
    fn a_window_is_no_part_of_the_rooms_light() {
        let mut warp = WarpHarness::new();
        // The sky at 15 over a tenth of the picture (depth 0: no surface).
        let (mem, wall) = room_with(&mut warp, 15.0, 0.0, 6, false);
        assert!(mem > 1.0, "all cells alike: the window is most of the memory: {mem}");
        assert!(wall > 0.5, "and lights every wall: {wall}");
        let (mem, wall) = room_with(&mut warp, 15.0, 0.0, 6, true);
        assert!((mem - 0.1).abs() < 0.01, "the room alone: {mem}");
        assert!((0.05..0.15).contains(&wall), "a wall lit by the room: {wall}");
        // A sunlit street 50 m off through the same window.
        let (mem, _) = room_with(&mut warp, 15.0, 0.1 / 50.0, 6, true);
        assert!(mem < 0.15, "the street hardly counts: {mem}");
        // A patch of sun in the room itself counts, but does not rule.
        let (mem, _) = room_with(&mut warp, 10.0, 0.05, 6, true);
        assert!((0.1..0.25).contains(&mem), "a sun patch: {mem}");
    }

    #[test]
    fn the_skys_light_on_shaded_ground_is_not_cut() {
        let mut warp = WarpHarness::new();
        // Dark ground in the shade under a strip of sky, which the title lit to
        // 4.0 by the sky (what it was measured to do outdoors in the shade).
        for near in [false, true] {
            let at = |i: u32| if i % 64 >= 58 { (15.0, 0.0) } else { (0.1, 0.05) };
            let (_, ground) = scene_with(&mut warp, at, 4.0, near);
            assert!(ground > 3.8, "near={near}: the title's sky light stays: {ground}");
        }
    }

    #[test]
    fn a_room_with_no_window_and_a_picture_of_sky_keep_their_mean() {
        let mut warp = WarpHarness::new();
        let (plain, wall) = room_with(&mut warp, 0.1, 0.05, 6, false);
        let (near, near_wall) = room_with(&mut warp, 0.1, 0.05, 6, true);
        assert!((plain - near).abs() < 1e-3 && (wall - near_wall).abs() < 1e-3, "{plain} {near} {wall} {near_wall}");
        // Nothing near at all: the plain mean, not nothing.
        let (sky, _) = room_with(&mut warp, 3.0, 0.0, 64, true);
        assert!((sky - 3.0).abs() < 0.05, "{sky}");
        // Nine near cells of 2304 (they weigh 8.5): part of the way, no step.
        let at = |i: u32| if i < 9 { (0.1, 0.05) } else { (3.0, 0.0) };
        let (few, _) = scene_with(&mut warp, at, 0.0, true);
        assert!((1.5..2.6).contains(&few), "{few}");
    }

    #[test]
    fn light_source_offscreen_room_diffuse_and_title_gi_preserved() {
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R32G32B32A32_FLOAT,
        };
        const W: u32 = 64;
        const H: u32 = 36;
        let mut warp = WarpHarness::new();
        let (depth, depth_desc) = warp.make_tex2d(
            W,
            H,
            DXGI_FORMAT_R32_FLOAT,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COPY_DEST,
        );
        // z = near / d = 0.1 / 0.05 = 2.0 m across the indoor room.
        warp.upload_tex(
            &depth,
            &depth_desc,
            &vec![0.05f32; (W * H) as usize],
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        );
        let (radiance, rad_desc) = warp.make_tex2d(
            W,
            H,
            DXGI_FORMAT_R32G32B32A32_FLOAT,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        );
        let (light, light_desc) = warp.make_tex2d(
            W,
            H,
            DXGI_FORMAT_R32_UINT,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        );
        warp.set_srv_2d(0, &depth, DXGI_FORMAT_R32_FLOAT);
        warp.set_uav_2d(1, &radiance, DXGI_FORMAT_R32G32B32A32_FLOAT);
        warp.set_uav_2d(2, &light, DXGI_FORMAT_R32_UINT);

        let words = default_words(W, H, DEFAULT_AMBIENT_LEVEL);
        let run_scenario = |warp: &mut WarpHarness, room_fix: bool, sun_guard: bool| -> (f32, f32, f32, f32) {
            let pass = warp.make_pass(launcher_opts_with_guard(room_fix, sun_guard));
            let heap = warp.heap.clone();
            let depth_gpu = warp.gpu(0);
            let rad_gpu = warp.gpu(1);
            let light_gpu = warp.gpu(2);
            // Phase 1: looking at the lit side of the room (40 frames).
            warp.upload_tex(
                &radiance,
                &rad_desc,
                &vec![[0.50f32, 0.45, 0.40, 1.0]; (W * H) as usize],
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );
            warp.run_list(|list| unsafe {
                list.SetDescriptorHeaps(&[Some(heap.clone())]);
                list.SetComputeRootSignature(&pass.root);
                list.SetComputeRoot32BitConstants(0, 13, words.as_ptr().cast(), 0);
                list.SetComputeRootDescriptorTable(1, depth_gpu);
                list.SetComputeRootDescriptorTable(2, rad_gpu);
                list.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
                list.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
                for _ in 0..40 {
                    list.SetPipelineState(&pass.keep);
                    list.Dispatch(8, 9, 1);
                    WarpHarness::uav_barrier(list);
                    list.SetPipelineState(&pass.mean);
                    list.Dispatch(1, 1, 1);
                    WarpHarness::uav_barrier(list);
                }
            });
            // Phase 2: lamp/window rotates off-screen; facing dark wall for 60 frames (~1 s).
            warp.upload_tex(
                &radiance,
                &rad_desc,
                &vec![[0.01f32, 0.01, 0.01, 1.0]; (W * H) as usize],
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );
            warp.run_list(|list| unsafe {
                list.SetDescriptorHeaps(&[Some(heap.clone())]);
                list.SetComputeRootSignature(&pass.root);
                list.SetComputeRoot32BitConstants(0, 13, words.as_ptr().cast(), 0);
                list.SetComputeRootDescriptorTable(1, depth_gpu);
                list.SetComputeRootDescriptorTable(2, rad_gpu);
                list.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
                list.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
                for _ in 0..60 {
                    list.SetPipelineState(&pass.keep);
                    list.Dispatch(8, 9, 1);
                    WarpHarness::uav_barrier(list);
                    list.SetPipelineState(&pass.mean);
                    list.Dispatch(1, 1, 1);
                    WarpHarness::uav_barrier(list);
                }
                list.SetPipelineState(&pass.place);
                list.Dispatch(8, 9, 1);
                WarpHarness::uav_barrier(list);
                let (gx, gy, gz) = gather_dispatch(pass.fast);
                list.SetPipelineState(&pass.gather);
                list.Dispatch(gx, gy, gz);
                WarpHarness::uav_barrier(list);
            });
            let mem = warp.read_buffer_f32x4(&pass.cells, CELLS, 1)[0];
            let mem_luma = test_luma([mem[0], mem[1], mem[2]]);

            let run_raise = |warp: &mut WarpHarness, init_rgb: [f32; 3]| -> f32 {
                let packed = pack_rgb9e5(init_rgb);
                warp.upload_tex(
                    &light,
                    &light_desc,
                    &vec![packed; (W * H) as usize],
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                );
                warp.run_list(|list| unsafe {
                    list.SetDescriptorHeaps(&[Some(heap.clone())]);
                    list.SetComputeRootSignature(&pass.root);
                    list.SetComputeRoot32BitConstants(0, 13, words.as_ptr().cast(), 0);
                    list.SetComputeRootDescriptorTable(1, depth_gpu);
                    list.SetComputeRootDescriptorTable(2, light_gpu);
                    list.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
                    list.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
                    list.SetPipelineState(&pass.raise);
                    list.Dispatch(W.div_ceil(8), H.div_ceil(8), 1);
                    WarpHarness::uav_barrier(list);
                });
                let pixels: Vec<u32> = warp.read_tex(&light, &light_desc, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                let center = unpack_rgb9e5(pixels[((H / 2) * W + (W / 2)) as usize]);
                test_luma(center)
            };

            let dark_angle_luma = run_raise(warp, [0.0, 0.0, 0.0]);
            let kept_title_gi = run_raise(warp, [0.30, 0.28, 0.25]);
            let clamped_spike = run_raise(warp, [10.0, 10.0, 10.0]);
            (mem_luma, dark_angle_luma, kept_title_gi, clamped_spike)
        };

        // Old code (XIAOHU_AMBIENT_ROOM_FIX=0): reproduces the dark-room collapse and crushed title GI.
        let (old_mem, old_dark, old_gi, _) = run_scenario(&mut warp, false, false);
        assert!(old_mem < 0.06, "old room memory should collapse when facing away: {old_mem}");
        assert!(old_dark < 0.03, "old diffuse fill should collapse to dark: {old_dark}");
        assert!(old_gi < 0.08, "old raise should crush valid title GI (0.28) down to 4*found: {old_gi}");

        // New code (XIAOHU_AMBIENT_ROOM_FIX=1): holds room diffuse light, preserves title GI, clamps spikes to top.
        let (new_mem, new_dark, new_gi, new_spike) = run_scenario(&mut warp, true, false);
        assert!(new_mem > 0.22, "new room memory must hold across dark angle: {new_mem}");
        assert!(new_dark > 0.12, "new diffuse fill must stay well-lit when lamp is off-screen: {new_dark}");
        assert!(new_gi >= 0.26, "new raise must preserve valid title GI (0.28): {new_gi}");
        let expected_top = new_mem * DEFAULT_AMBIENT_LEVEL * 4.0;
        assert!(
            new_spike <= expected_top + 0.03,
            "new raise must still clamp extreme probe spikes to top ({expected_top}): {new_spike}"
        );

        // With XIAOHU_AMBIENT_SUN_GUARD=1, every 3.3.0 room-fix guarantee still holds identically.
        let (sg_mem, sg_dark, sg_gi, sg_spike) = run_scenario(&mut warp, true, true);
        assert!((sg_mem - new_mem).abs() < 1e-3, "sun_guard must preserve room memory hold: {sg_mem} vs {new_mem}");
        assert!((sg_dark - new_dark).abs() < 5e-3, "sun_guard must preserve dark-angle fill: {sg_dark} vs {new_dark}");
        assert!(sg_gi >= 0.26, "sun_guard must preserve valid title GI (0.28): {sg_gi}");
        assert!(
            sg_spike <= sg_mem * DEFAULT_AMBIENT_LEVEL * 4.0 + 0.03,
            "sun_guard must still clamp extreme probe spikes: {sg_spike}"
        );

        // Outdoor->indoor hard cut: bright outdoor memory (3.0) snaps cleanly to indoor (0.15) on cut.
        let cut_pass = warp.make_pass(launcher_opts(true));
        warp.upload_buffer_f32x4(&cut_pass.cells, CELLS, &[[3.0, 3.0, 3.0, 1.0]]);
        warp.upload_tex(
            &radiance,
            &rad_desc,
            &vec![[0.15f32, 0.15, 0.15, 1.0]; (W * H) as usize],
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        );
        let heap = warp.heap.clone();
        let depth_gpu = warp.gpu(0);
        let rad_gpu = warp.gpu(1);
        let light_gpu = warp.gpu(2);
        warp.run_list(|list| unsafe {
            list.SetDescriptorHeaps(&[Some(heap.clone())]);
            list.SetComputeRootSignature(&cut_pass.root);
            list.SetComputeRoot32BitConstants(0, 13, words.as_ptr().cast(), 0);
            list.SetComputeRootDescriptorTable(1, depth_gpu);
            list.SetComputeRootDescriptorTable(2, rad_gpu);
            list.SetComputeRootUnorderedAccessView(3, cut_pass.cells.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(4, cut_pass.points.GetGPUVirtualAddress());
            list.SetPipelineState(&cut_pass.keep);
            list.Dispatch(8, 9, 1);
            WarpHarness::uav_barrier(list);
            list.SetPipelineState(&cut_pass.mean);
            list.Dispatch(1, 1, 1);
            WarpHarness::uav_barrier(list);
        });
        let after_cut = warp.read_buffer_f32x4(&cut_pass.cells, CELLS, 1)[0];
        let after_cut_luma = test_luma([after_cut[0], after_cut[1], after_cut[2]]);
        assert!(after_cut_luma < 0.20, "outdoor->indoor cut must reset cells[CELLS]: {after_cut_luma}");

        // Night exterior stays dark (no artificial ambient floor brightening).
        let night_pass = warp.make_pass(launcher_opts(true));
        warp.upload_tex(
            &radiance,
            &rad_desc,
            &vec![[0.01f32, 0.01, 0.01, 1.0]; (W * H) as usize],
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        );
        warp.upload_tex(
            &light,
            &light_desc,
            &vec![0u32; (W * H) as usize],
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        );
        warp.run_list(|list| unsafe {
            list.SetDescriptorHeaps(&[Some(heap.clone())]);
            list.SetComputeRootSignature(&night_pass.root);
            list.SetComputeRoot32BitConstants(0, 13, words.as_ptr().cast(), 0);
            list.SetComputeRootDescriptorTable(1, depth_gpu);
            list.SetComputeRootDescriptorTable(2, rad_gpu);
            list.SetComputeRootUnorderedAccessView(3, night_pass.cells.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(4, night_pass.points.GetGPUVirtualAddress());
            list.SetPipelineState(&night_pass.keep);
            list.Dispatch(8, 9, 1);
            WarpHarness::uav_barrier(list);
            list.SetPipelineState(&night_pass.mean);
            list.Dispatch(1, 1, 1);
            WarpHarness::uav_barrier(list);
            list.SetPipelineState(&night_pass.place);
            list.Dispatch(8, 9, 1);
            WarpHarness::uav_barrier(list);
            let (gx, gy, gz) = gather_dispatch(night_pass.fast);
            list.SetPipelineState(&night_pass.gather);
            list.Dispatch(gx, gy, gz);
            WarpHarness::uav_barrier(list);
            list.SetComputeRootDescriptorTable(2, light_gpu);
            list.SetPipelineState(&night_pass.raise);
            list.Dispatch(W.div_ceil(8), H.div_ceil(8), 1);
            WarpHarness::uav_barrier(list);
        });
        let night_px: Vec<u32> = warp.read_tex(&light, &light_desc, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        let night_luma = test_luma(unpack_rgb9e5(night_px[((H / 2) * W + (W / 2)) as usize]));
        assert!(night_luma < 0.015, "night scenes must stay dark: {night_luma}");
    }

    #[test]
    fn clear_air_preserves_indoor_fog_when_facing_dark_wall() {
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R32G32B32A32_FLOAT};
        const W: u32 = 16;
        const H: u32 = 8;
        const D: u16 = 8;
        let mut warp = WarpHarness::new();
        let (depth, depth_desc) = warp.make_tex2d(
            64,
            36,
            DXGI_FORMAT_R32_FLOAT,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COPY_DEST,
        );
        warp.upload_tex(
            &depth,
            &depth_desc,
            &vec![0.05f32; 64 * 36],
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        );
        let (scattered, air_desc) =
            warp.make_tex3d(W, H, D, DXGI_FORMAT_R32G32B32A32_FLOAT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        warp.set_srv_2d(0, &depth, DXGI_FORMAT_R32_FLOAT);
        warp.set_uav_3d(1, &scattered, DXGI_FORMAT_R32G32B32A32_FLOAT);

        let mut pts = vec![[0.0f32; 4]; (160 * 90 * 3) + 1];
        for py in 0..90usize {
            for px in 0..160usize {
                let seen_val = if px < 80 { 0.005f32 } else { 4.0f32 };
                let at0 = (py * 160 + px) * 3;
                pts[at0] = [0.0, 0.0, 0.0, seen_val];
                pts[at0 + 1] = [0.0, 0.0, 0.0, seen_val];
                pts[at0 + 2] = [0.0, 0.0, 0.0, seen_val];
            }
        }
        pts[160 * 90 * 3] = [1.0, 0.0, 0.005, 1.0];

        let mut init_fog = vec![[0.20f32, 0.18, 0.16, 0.0]; (W * H * u32::from(D)) as usize];
        let idx = |x: u32, y: u32, z: u32| ((z * H + y) * W + x) as usize;
        // Sky-leak white bloom froxel on the dark-wall side.
        init_fog[idx(4, 4, 1)] = [8.0, 8.0, 8.0, 0.0];
        // Bright outdoor air seen through a window at the far slice.
        init_fog[idx(12, 4, 7)] = [3.0, 3.0, 3.0, 0.0];

        let words = default_words(64, 36, DEFAULT_AMBIENT_LEVEL);
        let run_air = |warp: &mut WarpHarness, room_fix: bool| -> Vec<[f32; 4]> {
            let pass = warp.make_pass(launcher_opts(room_fix));
            warp.upload_buffer_f32x4(&pass.cells, CELLS, &[[0.35, 0.32, 0.28, 1.0]]);
            warp.upload_buffer_f32x4(&pass.points, 0, &pts);
            warp.upload_tex(
                &scattered,
                &air_desc,
                &init_fog,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );
            let heap = warp.heap.clone();
            let depth_gpu = warp.gpu(0);
            let air_gpu = warp.gpu(1);
            warp.run_list(|list| unsafe {
                list.SetDescriptorHeaps(&[Some(heap)]);
                list.SetComputeRootSignature(&pass.root);
                list.SetComputeRoot32BitConstants(0, 13, words.as_ptr().cast(), 0);
                list.SetComputeRootDescriptorTable(1, depth_gpu);
                list.SetComputeRootDescriptorTable(2, air_gpu);
                list.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
                list.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
                list.SetPipelineState(pass.air.as_ref().expect("asked for"));
                list.Dispatch(W.div_ceil(8), H.div_ceil(8), u32::from(D).div_ceil(2));
                WarpHarness::uav_barrier(list);
            });
            warp.read_tex(&scattered, &air_desc, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)
        };

        let luma_at = |vol: &[[f32; 4]], x: u32, y: u32, z: u32| {
            let v = vol[idx(x, y, z)];
            test_luma([v[0], v[1], v[2]])
        };

        // Old code (XIAOHU_AMBIENT_ROOM_FIX=0): crushes indoor fog to near-black when facing a dark wall.
        let old_vol = run_air(&mut warp, false);
        assert!(luma_at(&old_vol, 2, 4, 1) < 0.01, "old near indoor fog should collapse to black");
        assert!(luma_at(&old_vol, 2, 4, 6) < 0.01, "old far indoor fog should collapse to black");

        // New code (XIAOHU_AMBIENT_ROOM_FIX=1): preserves indoor fog inscattering while still clamping sky bloom.
        let new_vol = run_air(&mut warp, true);
        assert!(
            luma_at(&new_vol, 2, 4, 1) >= 0.18,
            "new near indoor fog must stay lit: {}",
            luma_at(&new_vol, 2, 4, 1)
        );
        assert!(
            luma_at(&new_vol, 2, 4, 6) >= 0.18,
            "new far indoor fog must stay lit: {}",
            luma_at(&new_vol, 2, 4, 6)
        );
        assert!(
            luma_at(&new_vol, 4, 4, 1) <= 0.55,
            "new clear_air must still clamp indoor white-bloom sky leaks: {}",
            luma_at(&new_vol, 4, 4, 1)
        );
        assert!(
            luma_at(&new_vol, 12, 4, 7) >= 2.95,
            "new clear_air must keep bright far window escape: {}",
            luma_at(&new_vol, 12, 4, 7)
        );
    }

    #[test]
    fn place_caps_far_z_squared_weight() {
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R32_UINT};
        const W: u32 = 64;
        const H: u32 = 36;
        let mut warp = WarpHarness::new();
        let (depth, depth_desc) = warp.make_tex2d(
            W,
            H,
            DXGI_FORMAT_R32_FLOAT,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COPY_DEST,
        );
        let (dummy_uav, _) = warp.make_tex2d(
            4,
            4,
            DXGI_FORMAT_R32_UINT,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        );
        let mut d_data = vec![0.05f32; (W * H) as usize];
        for y in 0..H {
            for x in 0..W {
                d_data[(y * W + x) as usize] = if x < 20 {
                    0.05 // z = 2 m
                } else if x < 44 {
                    0.002 // z = 50 m
                } else {
                    0.0 // z = 1000 m (sky)
                };
            }
        }
        warp.upload_tex(
            &depth,
            &depth_desc,
            &d_data,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        );
        warp.set_srv_2d(0, &depth, DXGI_FORMAT_R32_FLOAT);
        warp.set_uav_2d(1, &dummy_uav, DXGI_FORMAT_R32_UINT);
        let words = default_words(W, H, DEFAULT_AMBIENT_LEVEL);

        let run_place = |warp: &mut WarpHarness, room_fix: bool| -> Vec<[f32; 4]> {
            let pass = warp.make_pass(launcher_opts(room_fix));
            let heap = warp.heap.clone();
            let depth_gpu = warp.gpu(0);
            let uav_gpu = warp.gpu(1);
            warp.run_list(|list| unsafe {
                list.SetDescriptorHeaps(&[Some(heap)]);
                list.SetComputeRootSignature(&pass.root);
                list.SetComputeRoot32BitConstants(0, 13, words.as_ptr().cast(), 0);
                list.SetComputeRootDescriptorTable(1, depth_gpu);
                list.SetComputeRootDescriptorTable(2, uav_gpu);
                list.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
                list.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
                list.SetPipelineState(&pass.place);
                list.Dispatch(8, 9, 1);
                WarpHarness::uav_barrier(list);
            });
            warp.read_buffer_f32x4(&pass.cells, CELLS + 1, CELLS as usize)
        };

        let cell_w = |pos: &[[f32; 4]], x: usize, y: usize| pos[y * 64 + x][3];
        let old_pos = run_place(&mut warp, false);
        assert!((cell_w(&old_pos, 10, 18) - 4.0).abs() < 0.05);
        assert!(cell_w(&old_pos, 32, 18) > 2400.0, "old 50 m cell weight should be ~2500");
        assert!(cell_w(&old_pos, 56, 18) > 999_000.0, "old sky cell weight should be ~1e6");

        let new_pos = run_place(&mut warp, true);
        assert!((cell_w(&new_pos, 10, 18) - 4.0).abs() < 0.05);
        assert!((cell_w(&new_pos, 32, 18) - 64.0).abs() < 1e-3, "new 50 m cell weight must cap at 64");
        assert!((cell_w(&new_pos, 56, 18) - 64.0).abs() < 1e-3, "new sky cell weight must cap at 64");
    }

    #[test]
    fn reflect_light_indoor_preserves_room_memory_at_dark_angle() {
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R32G32B32A32_FLOAT};
        const W: u32 = 64;
        const H: u32 = 36;
        let mut warp = WarpHarness::new();
        let (depth, depth_desc) = warp.make_tex2d(
            W,
            H,
            DXGI_FORMAT_R32_FLOAT,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COPY_DEST,
        );
        warp.upload_tex(
            &depth,
            &depth_desc,
            &vec![0.05f32; (W * H) as usize],
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        );
        let (reflected, refl_desc) = warp.make_tex2d(
            W,
            H,
            DXGI_FORMAT_R32G32B32A32_FLOAT,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        );
        warp.set_srv_2d(0, &depth, DXGI_FORMAT_R32_FLOAT);
        warp.set_uav_2d(1, &reflected, DXGI_FORMAT_R32G32B32A32_FLOAT);

        let words = default_words(W, H, 0.75);
        let run_refl = |warp: &mut WarpHarness, room_fix: bool, sun_guard: bool, room_rgb: [f32; 4], cells_now: f32| -> f32 {
            let pass = warp.make_pass(launcher_opts_with_guard(room_fix, sun_guard));
            warp.upload_buffer_f32x4(&pass.cells, CELLS, &[room_rgb]);
            let mut pts = vec![[0.0f32; 4]; (160 * 90 * 3) + 1 + CELLS as usize];
            for px in 0..(160 * 90) {
                let at0 = px * 3;
                pts[at0] = [0.0, 0.0, 0.0, 0.01];
                pts[at0 + 1] = [0.0, 0.0, 0.0, 0.01];
                pts[at0 + 2] = [0.0, 0.0, 0.0, 0.01];
            }
            pts[160 * 90 * 3] = [1.0, 25.0, cells_now, 1.0];
            for s in 0..CELLS as usize {
                pts[160 * 90 * 3 + 1 + s] = [0.05, 0.01, 0.01, 1.0];
            }
            warp.upload_buffer_f32x4(&pass.points, 0, &pts);
            warp.upload_tex(
                &reflected,
                &refl_desc,
                &vec![[10.0f32, 10.0, 10.0, 1.0]; (W * H) as usize],
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );
            let heap = warp.heap.clone();
            let depth_gpu = warp.gpu(0);
            let refl_gpu = warp.gpu(1);
            let pso = pass.reflect_indoor.as_ref().expect("reflect_indoor pso");
            warp.run_list(|list| unsafe {
                list.SetDescriptorHeaps(&[Some(heap)]);
                list.SetComputeRootSignature(&pass.root);
                list.SetComputeRoot32BitConstants(0, 13, words.as_ptr().cast(), 0);
                list.SetComputeRootDescriptorTable(1, depth_gpu);
                list.SetComputeRootDescriptorTable(2, refl_gpu);
                list.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
                list.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
                list.SetPipelineState(pso);
                list.Dispatch(W.div_ceil(8), H.div_ceil(8), 1);
                WarpHarness::uav_barrier(list);
            });
            let out: Vec<[f32; 4]> = warp.read_tex(&reflected, &refl_desc, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            let c = out[((H / 2) * W + (W / 2)) as usize];
            test_luma([c[0], c[1], c[2]])
        };

        // Old code: clamps indoor room_rgb down to 1.5 * cells_now (0.015), killing specular room fill.
        let old_refl = run_refl(&mut warp, false, false, [0.40, 0.38, 0.35, 1.0], 0.01);
        assert!(old_refl < 0.02, "old reflect_light_indoor should collapse at dark angle: {old_refl}");

        // New code: preserves indoor room memory at dark viewing angles.
        let new_refl = run_refl(&mut warp, true, false, [0.40, 0.38, 0.35, 1.0], 0.01);
        assert!(new_refl > 0.15, "new reflect_light_indoor must preserve room memory: {new_refl}");

        // New code still clamps outdoor-to-indoor cut (room_luma=3.0 > 1.5, cells_now=0.15 < 0.4).
        let cut_refl = run_refl(&mut warp, true, false, [3.0, 3.0, 3.0, 1.0], 0.15);
        assert!(cut_refl < 0.25, "outdoor->indoor reflection cut must still clamp bright room_rgb: {cut_refl}");

        // With XIAOHU_AMBIENT_SUN_GUARD=1, dark-angle room reflection and cut clamp still hold.
        let sg_refl = run_refl(&mut warp, true, true, [0.40, 0.38, 0.35, 1.0], 0.01);
        assert!((sg_refl - new_refl).abs() < 1e-3, "sun_guard must preserve dark-angle reflection: {sg_refl} vs {new_refl}");
        let sg_cut = run_refl(&mut warp, true, true, [3.0, 3.0, 3.0, 1.0], 0.15);
        assert!(sg_cut < 0.25, "sun_guard must keep outdoor->indoor reflection cut clamp: {sg_cut}");
    }

    #[test]
    fn sun_guard_eliminates_sunlit_floor_patch_addition_and_halo() {
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R32G32B32A32_FLOAT,
        };
        const W: u32 = 64;
        const H: u32 = 36;
        let mut warp = WarpHarness::new();
        let (depth, depth_desc) = warp.make_tex2d(
            W,
            H,
            DXGI_FORMAT_R32_FLOAT,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COPY_DEST,
        );
        // Dark room with a vertical back wall (rows 0..12, z = 5.0 m) and a flat 3D floor plane
        // (rows 12..36, camera 1.8 m above floor pitched down 30 deg -> z = 4.72..2.05 m).
        let sin_t = 0.5f32;
        let cos_t = 0.866_025_4f32;
        let tan_y = 0.45f32;
        let mut d_data = vec![0.02f32; (W * H) as usize];
        for y in 12..H {
            let ndc_y = ((y as f32 + 0.5) / H as f32) * 2.0 - 1.0;
            let z = 1.8f32 / (sin_t + ndc_y * tan_y * cos_t);
            let d = 0.1f32 / z;
            for x in 0..W {
                d_data[(y * W + x) as usize] = d;
            }
        }
        warp.upload_tex(
            &depth,
            &depth_desc,
            &d_data,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        );
        let (radiance, rad_desc) = warp.make_tex2d(
            W,
            H,
            DXGI_FORMAT_R32G32B32A32_FLOAT,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        );
        let (light, light_desc) = warp.make_tex2d(
            W,
            H,
            DXGI_FORMAT_R32_UINT,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        );
        warp.set_srv_2d(0, &depth, DXGI_FORMAT_R32_FLOAT);
        warp.set_uav_2d(1, &radiance, DXGI_FORMAT_R32G32B32A32_FLOAT);
        warp.set_uav_2d(2, &light, DXGI_FORMAT_R32_UINT);

        let dim = [0.08f32, 0.08, 0.08, 1.0];
        let sun = [10.0f32, 9.5, 8.5, 1.0];
        let rad_dim = vec![dim; (W * H) as usize];
        let mut rad_patch = rad_dim.clone();
        // Rectangular directly sunlit patch on the floor: x in 22..42, y in 20..30 (200/2304 = 8.7%).
        for y in 20..30u32 {
            for x in 22..42u32 {
                rad_patch[(y * W + x) as usize] = sun;
            }
        }

        let words = default_words(W, H, DEFAULT_AMBIENT_LEVEL);
        // The room's memory, the light left by `raise`, and the brightness `sky_map` compares the title's light with.
        let run_opts = |warp: &mut WarpHarness, opts: ShaderOpts, rad_data: &[[f32; 4]]| -> (f32, Vec<u32>, Vec<f32>) {
            let pass = warp.make_pass(opts);
            let sky_map = pass.sky_map.as_ref().expect("sky_map pso");
            warp.upload_tex(
                &radiance,
                &rad_desc,
                rad_data,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );
            // Sky visibility closed indoors: title pre-raise diffuse light is 0.
            warp.upload_tex(
                &light,
                &light_desc,
                &vec![0u32; (W * H) as usize],
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );
            let heap = warp.heap.clone();
            let depth_gpu = warp.gpu(0);
            let rad_gpu = warp.gpu(1);
            let light_gpu = warp.gpu(2);
            warp.run_list(|list| unsafe {
                list.SetDescriptorHeaps(&[Some(heap)]);
                list.SetComputeRootSignature(&pass.root);
                list.SetComputeRoot32BitConstants(0, 13, words.as_ptr().cast(), 0);
                list.SetComputeRootDescriptorTable(1, depth_gpu);
                list.SetComputeRootDescriptorTable(2, rad_gpu);
                list.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
                list.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
                list.SetPipelineState(&pass.keep);
                list.Dispatch(8, 9, 1);
                WarpHarness::uav_barrier(list);
                list.SetPipelineState(&pass.mean);
                list.Dispatch(1, 1, 1);
                WarpHarness::uav_barrier(list);
                list.SetPipelineState(&pass.place);
                list.Dispatch(8, 9, 1);
                WarpHarness::uav_barrier(list);
                let (gx, gy, gz) = gather_dispatch(pass.fast);
                list.SetPipelineState(&pass.gather);
                list.Dispatch(gx, gy, gz);
                WarpHarness::uav_barrier(list);
                list.SetComputeRootDescriptorTable(2, light_gpu);
                list.SetPipelineState(sky_map);
                list.Dispatch(8, 9, 1);
                WarpHarness::uav_barrier(list);
                list.SetPipelineState(&pass.raise);
                list.Dispatch(W.div_ceil(8), H.div_ceil(8), 1);
                WarpHarness::uav_barrier(list);
            });
            let mem = warp.read_buffer_f32x4(&pass.cells, CELLS, 1)[0];
            let mem_luma = test_luma([mem[0], mem[1], mem[2]]);
            let px: Vec<u32> = warp.read_tex(&light, &light_desc, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            let sky = warp.read_buffer_f32x4(&pass.points, 160 * 90 * 3 + 1, CELLS as usize);
            (mem_luma, px, sky.iter().map(|cell| cell[2]).collect())
        };

        let luma_at = |px: &[u32], x: u32, y: u32| test_luma(unpack_rgb9e5(px[(y * W + x) as usize]));

        let run_case = |warp: &mut WarpHarness, sun_guard: bool, rad_data: &[[f32; 4]]| {
            let (mem, px, _) = run_opts(warp, launcher_opts_with_guard(true, sun_guard), rad_data);
            (mem, px)
        };

        // Reference dark room without sunlit patch.
        let (base_mem, base_px) = run_case(&mut warp, false, &rad_dim);
        let base_floor = luma_at(&base_px, 10, 25);
        assert!((base_mem - 0.08).abs() < 0.005, "baseline room memory: {base_mem}");
        assert!((base_floor - 0.064).abs() < 0.005, "baseline shaded floor: {base_floor}");

        // Guard OFF: reproduces the fault — inflated room memory, bright GI added inside the
        // sunlit patch, and a wide halo across 1..6 cells outside the rectangular patch edge.
        let (off_mem, off_px) = run_case(&mut warp, false, &rad_patch);
        let off_patch = luma_at(&off_px, 32, 25);
        let off_halo1 = luma_at(&off_px, 21, 25);
        let off_halo2 = luma_at(&off_px, 20, 25);
        let off_halo4 = luma_at(&off_px, 18, 25);
        let off_halo6 = luma_at(&off_px, 16, 25);
        assert!(off_mem > 0.80, "guard off should inflate room memory (>10x): {off_mem}");
        assert!(off_patch > 2.0, "guard off should add heavy diffuse light inside sunlit patch: {off_patch}");
        assert!(off_halo1 > 0.80, "guard off should create strong 1-cell halo: {off_halo1}");
        assert!(off_halo2 > 0.55, "guard off should create strong 2-cell halo: {off_halo2}");
        assert!(off_halo4 > 0.35, "guard off should create 4-cell halo: {off_halo4}");
        assert!(off_halo6 > 0.25, "guard off should create 6-cell halo: {off_halo6}");

        // The rule against the halo alone (XIAOHU_AMBIENT_SUN_HALO): the floor is as even beside
        // the patch as far from it, the patch gets no more than the floor, the wall behind keeps
        // its light, and the room's memory stays as it is without it.
        let halo_opts = ShaderOpts { sun_halo: true, ..launcher_opts(true) };
        let (halo_mem, halo_px, halo_sky) = run_opts(&mut warp, halo_opts, &rad_patch);
        assert!((halo_mem - off_mem).abs() < 1e-3, "the memory is not its business: {halo_mem} vs {off_mem}");
        let off_far = luma_at(&off_px, 10, 25);
        assert!(off_halo1 - off_far > 0.3, "without it the floor glows beside the patch: {off_halo1} vs {off_far}");
        let far = luma_at(&halo_px, 10, 25);
        for x in [16, 18, 20, 21, 22, 32] {
            let here = luma_at(&halo_px, x, 25);
            assert!((here - far).abs() < 0.05, "an even floor at {x}: {here} vs {far}");
        }
        let (wall, off_wall) = (luma_at(&halo_px, 32, 6), luma_at(&off_px, 32, 6));
        assert!((wall - off_wall).abs() < 0.1 * off_wall, "the wall keeps its light: {wall} vs {off_wall}");
        // The test for the open sky sees what it saw without the rule: else the floor of a sunny room would
        // pass for one outdoors, and the sky's reflection would be let through on it.
        let (.., off_sky) = run_opts(&mut warp, launcher_opts(true), &rad_patch);
        for (cell, (now, was)) in halo_sky.iter().zip(&off_sky).enumerate() {
            assert!((now - was).abs() <= 0.01 * was, "the light found in cell {cell}: {now} vs {was}");
        }
        // A room without a patch of sun is lit as before.
        let (_, plain_px, _) = run_opts(&mut warp, halo_opts, &rad_dim);
        for (x, y) in [(10, 25), (32, 25), (32, 6)] {
            let (now, was) = (luma_at(&plain_px, x, y), luma_at(&base_px, x, y));
            assert!((now - was).abs() < 0.002, "no patch at {x} {y}: {now} vs {was}");
        }

        // Guard ON: zero light added inside sunlit patch, halo gone across all floor cells
        // outside the patch, and room memory unchanged within tight tolerance.
        let (on_mem, on_px) = run_case(&mut warp, true, &rad_patch);
        let on_patch = luma_at(&on_px, 32, 25);
        let on_patch_edge = luma_at(&on_px, 22, 25);
        let on_halo1 = luma_at(&on_px, 21, 25);
        let on_halo2 = luma_at(&on_px, 20, 25);
        let on_halo4 = luma_at(&on_px, 18, 25);
        let on_far_floor = luma_at(&on_px, 10, 25);
        assert!(
            on_patch < 1e-3 && on_patch_edge < 1e-3,
            "guard on must add ~0 light inside sunlit patch: center={on_patch}, edge={on_patch_edge}"
        );
        assert!(
            (on_mem - base_mem).abs() < 0.005,
            "guard on must keep room memory unchanged: {on_mem} vs {base_mem}"
        );
        for (dist, val) in [(1, on_halo1), (2, on_halo2), (4, on_halo4)] {
            assert!(
                (val - base_floor).abs() < 0.01,
                "guard on must eliminate floor halo at {dist} cells outside patch: {val} vs base {base_floor}"
            );
        }
        assert!(
            (on_far_floor - base_floor).abs() < 0.01,
            "guard on must keep shaded room floor unchanged: {on_far_floor} vs {base_floor}"
        );
    }

    #[test]
    fn sun_guard_closes_indoor_reflection_title_open_and_sky_bleed_holes() {
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R32G32B32A32_FLOAT,
        };
        const W: u32 = 128;
        const H: u32 = 72;
        let mut warp = WarpHarness::new();
        let (depth, depth_desc) = warp.make_tex2d(
            W,
            H,
            DXGI_FORMAT_R32_FLOAT,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COPY_DEST,
        );
        let (light, light_desc) = warp.make_tex2d(
            W,
            H,
            DXGI_FORMAT_R32_UINT,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        );
        let (reflected, refl_desc) = warp.make_tex2d(
            W,
            H,
            DXGI_FORMAT_R32G32B32A32_FLOAT,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        );
        warp.set_srv_2d(0, &depth, DXGI_FORMAT_R32_FLOAT);
        warp.set_uav_2d(1, &reflected, DXGI_FORMAT_R32G32B32A32_FLOAT);
        warp.set_uav_2d(2, &light, DXGI_FORMAT_R32_UINT);

        let words = default_words(W, H, 0.75);

        // Case A: glossy indoor floor near a window with modest diffuse probe sky bounce
        // (cell_was=0.40, cell_found=0.08 -> diff_ratio=4.0) and CS_RayMiss outdoor sky=5.0
        // (has/cell_was = 12.5 < 14.0). Guard off hits title_open=1.0 early return and leaks 5.0;
        // guard on closes the bypass via open_sky + tightened sky_mismatch.
        warp.upload_tex(
            &depth,
            &depth_desc,
            &vec![0.05f32; (W * H) as usize],
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        );
        let run_direct_refl = |warp: &mut WarpHarness,
                               sun_guard: bool,
                               room_val: f32,
                               frame_miss_ratio: f32,
                               sky_cell: [f32; 4],
                               miss_val: f32|
         -> f32 {
            let pass = warp.make_pass(launcher_opts_with_guard(true, sun_guard));
            warp.upload_buffer_f32x4(&pass.cells, CELLS, &[[room_val, room_val, room_val, 1.0]]);
            let mut pts = vec![[0.0f32; 4]; (160 * 90 * 3) + 1 + CELLS as usize];
            for px in 0..(160 * 90) {
                let at0 = px * 3;
                pts[at0] = [0.0, 0.0, 0.0, sky_cell[2]];
                pts[at0 + 1] = [0.0, 0.0, 0.0, sky_cell[2]];
                pts[at0 + 2] = [0.0, 0.0, 0.0, sky_cell[2]];
            }
            pts[160 * 90 * 3] = [1.0, frame_miss_ratio, room_val, 1.0];
            for s in 0..CELLS as usize {
                pts[160 * 90 * 3 + 1 + s] = sky_cell;
            }
            warp.upload_buffer_f32x4(&pass.points, 0, &pts);
            warp.upload_tex(
                &reflected,
                &refl_desc,
                &vec![[miss_val, miss_val, miss_val, 1.0]; (W * H) as usize],
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );
            let heap = warp.heap.clone();
            let depth_gpu = warp.gpu(0);
            let refl_gpu = warp.gpu(1);
            let pso = pass.reflect_indoor.as_ref().expect("reflect_indoor pso");
            warp.run_list(|list| unsafe {
                list.SetDescriptorHeaps(&[Some(heap)]);
                list.SetComputeRootSignature(&pass.root);
                list.SetComputeRoot32BitConstants(0, 13, words.as_ptr().cast(), 0);
                list.SetComputeRootDescriptorTable(1, depth_gpu);
                list.SetComputeRootDescriptorTable(2, refl_gpu);
                list.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
                list.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
                list.SetPipelineState(pso);
                list.Dispatch(W.div_ceil(8), H.div_ceil(8), 1);
                WarpHarness::uav_barrier(list);
            });
            let out: Vec<[f32; 4]> = warp.read_tex(&reflected, &refl_desc, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            let c = out[((H / 2) * W + (W / 2)) as usize];
            test_luma([c[0], c[1], c[2]])
        };

        let off_bypass = run_direct_refl(&mut warp, false, 0.08, 35.0, [4.0, 0.40, 0.08, 9.0], 5.0);
        assert!(off_bypass > 4.5, "guard off should leak outdoor sky through title_open bypass: {off_bypass}");
        let on_bypass = run_direct_refl(&mut warp, true, 0.08, 35.0, [4.0, 0.40, 0.08, 9.0], 5.0);
        assert!(on_bypass < 0.15, "guard on must close indoor title_open reflection bypass: {on_bypass}");

        // Outdoor daylight stays untouched (cell_was=12.0, diff_ratio=3.0, miss=20.0 -> kept).
        let on_outdoor = run_direct_refl(&mut warp, true, 8.0, 2.5, [3.0, 12.0, 4.0, 9.0], 20.0);
        assert!(on_outdoor > 19.0, "guard on must keep outdoor daylight sky reflections intact: {on_outdoor}");

        // Night exterior stays untouched (miss=0.02, room=0.015, frame_miss_ratio=0.2 -> kept).
        let on_night = run_direct_refl(&mut warp, true, 0.015, 0.2, [1.3, 0.02, 0.015, 9.0], 0.02);
        assert!((on_night - 0.02).abs() < 0.005, "guard on must keep night reflections intact: {on_night}");

        // Case B: pure-sky window cell adjacent to an indoor floor pixel in sky_map.
        // Left half (x < 64): indoor floor (z=2.5 m, pre-raise light=0.06).
        // Right half (x >= 64): open sky through a window (d=0 -> z=1000 m).
        let mut win_depth = vec![0.0f32; (W * H) as usize];
        let mut win_light = vec![0u32; (W * H) as usize];
        let indoor_packed = pack_rgb9e5([0.06, 0.06, 0.06]);
        for y in 0..H {
            for x in 0..(W / 2) {
                win_depth[(y * W + x) as usize] = 0.04;
                win_light[(y * W + x) as usize] = indoor_packed;
            }
        }
        warp.upload_tex(
            &depth,
            &depth_desc,
            &win_depth,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        );
        warp.upload_tex(
            &light,
            &light_desc,
            &win_light,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        );

        let run_window_seam = |warp: &mut WarpHarness, opts: ShaderOpts| -> f32 {
            let pass = warp.make_pass(opts);
            warp.upload_buffer_f32x4(&pass.cells, CELLS, &[[0.08, 0.08, 0.08, 1.0]]);
            let mut pts = vec![[0.0f32; 4]; (160 * 90 * 3) + 1 + CELLS as usize];
            for px in 0..(160 * 90) {
                let at0 = px * 3;
                pts[at0] = [0.0, 0.0, 0.0, 0.08];
                pts[at0 + 1] = [0.0, 0.0, 0.0, 0.08];
                pts[at0 + 2] = [0.0, 0.0, 0.0, 0.08];
            }
            pts[160 * 90 * 3] = [1.0, 35.0, 0.08, 0.0];
            warp.upload_buffer_f32x4(&pass.points, 0, &pts);
            warp.upload_tex(
                &reflected,
                &refl_desc,
                &vec![[15.0f32, 15.0, 15.0, 1.0]; (W * H) as usize],
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );
            let heap = warp.heap.clone();
            let depth_gpu = warp.gpu(0);
            let refl_gpu = warp.gpu(1);
            let light_gpu = warp.gpu(2);
            let sky_pso = pass.sky_map.as_ref().expect("sky_map pso");
            let refl_pso = pass.reflect_indoor.as_ref().expect("reflect_indoor pso");
            warp.run_list(|list| unsafe {
                list.SetDescriptorHeaps(&[Some(heap)]);
                list.SetComputeRootSignature(&pass.root);
                list.SetComputeRoot32BitConstants(0, 13, words.as_ptr().cast(), 0);
                list.SetComputeRootDescriptorTable(1, depth_gpu);
                list.SetComputeRootDescriptorTable(2, light_gpu);
                list.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
                list.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
                list.SetPipelineState(sky_pso);
                list.Dispatch(8, 9, 1);
                WarpHarness::uav_barrier(list);
                list.SetComputeRootDescriptorTable(2, refl_gpu);
                list.SetPipelineState(refl_pso);
                list.Dispatch(W.div_ceil(8), H.div_ceil(8), 1);
                WarpHarness::uav_barrier(list);
            });
            let out: Vec<[f32; 4]> = warp.read_tex(&reflected, &refl_desc, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            // Rightmost indoor floor pixel adjacent to the open-sky window seam (x = 63).
            let c = out[((H / 2) * W + (W / 2 - 1)) as usize];
            test_luma([c[0], c[1], c[2]])
        };

        let off_seam = run_window_seam(&mut warp, launcher_opts(true));
        assert!(off_seam > 2.5, "guard off should bleed window sky cell onto adjacent indoor floor: {off_seam}");
        let on_seam = run_window_seam(&mut warp, launcher_opts_with_guard(true, true));
        assert!(on_seam < 0.15, "guard on must block sky-cell bilinear bleed onto indoor floor: {on_seam}");
        let near_seam = run_window_seam(&mut warp, launcher_opts_near(true));
        assert!(near_seam < 0.15, "a sky cell says nothing of the floor beside it: {near_seam}");
    }
}
