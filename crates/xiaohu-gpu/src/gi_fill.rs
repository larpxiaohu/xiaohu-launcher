//! Fills the holes the title's screen-probe final gather leaves in its indirect
//! light, right after the gather writes it.
//!
//! The names here are the wrong way round, and stay for the switches' sake: the
//! gather's image at dword 96 ([`LIGHT`], "diffuse") is its light for ROUGH
//! REFLECTIONS, the one at dword 112 ([`SPECULAR`]) its DIFFUSE light. Both get
//! the same sums, so nothing is left out by that. But the first is zero on
//! purpose wherever the title traces rays for the reflection: see
//! [`rough_only`]. The final image of the speck removal ([`FINAL`]) is the
//! rough reflections' as well.
//!
//! Licensed under GPL-3.0-or-later.
//!
//! The gather (`FinalGather_0_1_1_0`, `2dc364df5d3278b8`, and its translucent
//! tile pass `FinalGather_1_1_1_0`, `940c2635dc1312f4`) writes the indirect
//! light of each pixel into an `R11G11B10_FLOAT` image (its table 1 UAV at
//! dword 96) from the screen probes around it. Some pixels get no probe and are
//! left at exactly zero. The temporal resolve after it
//! (`CS_ScreenProbes_TemporalResolve`, `34fb51b8a0312e82`) hides them while the
//! picture is still, from the frames before; where it has no history (under
//! and around a moving car, on a moving person, at the edges of a turning
//! camera) they pass through to the picture DLSS is given, one render pixel
//! each, and DLSS smears them into dark blotchy noise (the "black boxes",
//! 16 Dec 2026: seen in the bench's dumps of a reversing car, the holes in the
//! gather's image and in DLSS's colour input at the same places).
//!
//! Here every pixel left at exactly zero with at least three lit pixels in the
//! 5 x 5 around it takes their distance-weighted mean; every other pixel is
//! left as it is (a pixel with light, and a dark region's inside). One 8 x 8
//! dispatch over the image: a few hundredths of a millisecond at 960 x 544.
//!
//! `XIAOHU_GI_HOLE_FILL` / `VICTORY_GI_HOLE_FILL`: unset or `2`: holes and
//! sparse regions (default since 3.3.5); `1`: holes only; `0` / `off` / `false`: off.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::s;

use crate::host::{HostList, host};

/// The gather programs whose image is filled after them.
///
/// The translucent tile pass `940c2635dc1312f4` runs right after the opaque
/// gather each frame and writes the same image, so filling once after it
/// leaves the same final image as filling after both and halves the cost
/// (17 Dec 2026: both fills ran twice a frame, 0.30 ms at 1120 x 624).
/// `XIAOHU_GI_FILL_EVERY_GATHER=1` fills after both again.
pub(crate) fn is_gather(hash: &str) -> bool {
    match hash {
        "940c2635dc1312f4" => true,
        "2dc364df5d3278b8" => every_gather(),
        _ => false,
    }
}

fn every_gather() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| env_u32("XIAOHU_GI_FILL_EVERY_GATHER", "VICTORY_GI_FILL_EVERY_GATHER").unwrap_or(0) != 0)
}

/// The gather's light for rough reflections (not its diffuse light): table 1, dword 96 (a UAV).
pub(crate) const LIGHT: (u8, u32) = (1, 96);

/// The three passes, built once: on first use, or ahead by [`prewarm`].
static FILL_PASS: OnceLock<Option<Pass>> = OnceLock::new();
static PACKED_PASS: OnceLock<Option<Pass>> = OnceLock::new();
static DESPECKLE_PASS: OnceLock<Option<Pass>> = OnceLock::new();
static ROUGH_PASS: OnceLock<Option<Pass>> = OnceLock::new();

/// The title's marks of a pixel's surface beside the gather: table 1, dword 64 (an SRV of the stencil plane). Bit 2 of
/// green: a rough surface, whose reflection is [`LIGHT`]'s.
pub(crate) const MARKS: (u8, u32) = (1, 64);

/// `XIAOHU_GI_FILL_ROUGH_ONLY=1` (or `VICTORY_GI_FILL_ROUGH_ONLY=1`, default OFF): mode 2 on [`LIGHT`] leaves out the
/// pixels whose reflection the title traces. Their zeros are no holes: counted as such, they darken the rough pixels
/// beside them (to three quarters in the mean, for 2 to 10 % of the rough pixels of three recorded frames).
pub(crate) fn rough_only() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_core::switch::on_either("XIAOHU_GI_FILL_ROUGH_ONLY", "VICTORY_GI_FILL_ROUGH_ONLY");
        tracing::info!(on, "GI fill of the rough reflections leaves traced pixels out (XIAOHU_GI_FILL_ROUGH_ONLY)");
        on
    })
}

/// [`SMOOTH_SOURCE`], with the pixels not marked rough outside the image, as it were.
fn rough_source() -> String {
    SMOOTH_SOURCE
        .replace("DescriptorTable(SRV(t0))\"", "DescriptorTable(SRV(t0)), DescriptorTable(SRV(t1))\"")
        .replace("Texture2D<float> depth : register(t0);", "Texture2D<float> depth : register(t0);\nTexture2D<uint4> marks : register(t1);")
        .replace("= ok ? 1 : 0;", "= ok && (marks.Load(int3(q, 0)).y & 4u) != 0u ? 1 : 0;")
        .replace("if (dc == 0.0) return;", "if (dc == 0.0 || inside[lt.y + 4][lt.x + 4] == 0) return;")
}

fn build_rough(device: &ID3D12Device) -> Option<Pass> {
    make_named(device, &rough_source(), s!("smooth"), "layer: GI hole fill")
        .inspect_err(|error| tracing::warn!(%error, "GI fill: no pass for rough pixels alone; the plain one runs"))
        .ok()
}

/// Whether `desc` is the image of [`MARKS`] for light of `light`'s size.
pub(crate) fn fits_marks(desc: &D3D12_RESOURCE_DESC, light: &D3D12_RESOURCE_DESC) -> bool {
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_D24_UNORM_S8_UINT, DXGI_FORMAT_D32_FLOAT_S8X24_UINT, DXGI_FORMAT_R24G8_TYPELESS,
        DXGI_FORMAT_R32G8X24_TYPELESS,
    };
    desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && (desc.Width, desc.Height) == (light.Width, light.Height)
        && desc.SampleDesc.Count == 1
        && matches!(
            desc.Format,
            DXGI_FORMAT_R24G8_TYPELESS
                | DXGI_FORMAT_D24_UNORM_S8_UINT
                | DXGI_FORMAT_R32G8X24_TYPELESS
                | DXGI_FORMAT_D32_FLOAT_S8X24_UINT
        )
}

fn build_fill(device: &ID3D12Device) -> Option<Pass> {
    make(device).inspect_err(|error| tracing::warn!(%error, "GI hole fill unavailable")).ok()
}

fn build_packed(device: &ID3D12Device) -> Option<Pass> {
    make_named(device, SMOOTH_PACKED_SOURCE, s!("smooth"), "layer: GI specular fill")
        .inspect_err(|error| tracing::warn!(%error, "GI fill of the specular light unavailable"))
        .ok()
}

fn build_despeckle(device: &ID3D12Device) -> Option<Pass> {
    make_named(device, DESPECKLE_SOURCE, s!("despeckle"), "layer: GI speck removal")
        .inspect_err(|error| tracing::warn!(%error, "GI speck removal unavailable"))
        .ok()
}

/// Builds the passes that are on, on a background thread, as soon as the
/// device exists (`XIAOHU_GI_PREWARM`, default on; `0` builds them on first
/// use as before). 18 Dec 2026: compiling them on first use cost 188-226 ms on
/// the title's thread inside the first 3D frame after loading. A pass the
/// title reaches while this thread still builds it waits for that build only.
pub(crate) fn prewarm(device: &ID3D12Device) {
    let off = std::env::var("XIAOHU_GI_PREWARM")
        .or_else(|_| std::env::var("VICTORY_GI_PREWARM"))
        .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"));
    if off || (!on() && !despeckle_on()) {
        return;
    }
    struct Device(ID3D12Device);
    // SAFETY: D3D12 devices are free-threaded.
    unsafe impl Send for Device {}
    let device = Device(device.clone());
    let spawned = std::thread::Builder::new().name("xiaohu-gi-prewarm".into()).spawn(move || {
        let device = device;
        let start = std::time::Instant::now();
        // (All of them where the frame plan changes the set: none is made in a frame then.)
        let sets = sets_ahead(&std::env::var("XIAOHU_AT").unwrap_or_default(), set());
        if on() && both_fits() {
            for &set in &sets {
                both_pass(&device.0, set);
            }
        }
        if despeckle_mode() == 3 {
            LONE_PASS.get_or_init(|| build_lone(&device.0));
        }
        if despeckle_on() {
            for &set in &sets {
                despeckle_pass(&device.0, set);
            }
        }
        if on() {
            FILL_PASS.get_or_init(|| build_fill(&device.0));
            if mode() == 2 && rough_only() {
                ROUGH_PASS.get_or_init(|| build_rough(&device.0));
            }
            if specular_on() {
                PACKED_PASS.get_or_init(|| build_packed(&device.0));
            }
        }
        if despeckle_on() {
            DESPECKLE_PASS.get_or_init(|| build_despeckle(&device.0));
        }
        tracing::info!(
            ms = start.elapsed().as_millis() as u64,
            "GI fill and speck removal built ahead (XIAOHU_GI_PREWARM=0 builds them on first use)"
        );
    });
    if let Err(error) = spawned {
        tracing::warn!(%error, "GI prewarm thread not started; the passes are built on first use");
    }
}

/// Whether the fill is on (`XIAOHU_GI_HOLE_FILL`, default on).
pub(crate) fn on() -> bool {
    mode() != 0
}

/// `0` off, `1` the holes alone, `2` the holes and the lit pixels of sparse
/// regions (five or more empty pixels in the 5 x 5 around a pixel: the
/// gather's undersampled places, under and around moving things).
pub(crate) fn mode() -> u32 {
    static MODE: OnceLock<u32> = OnceLock::new();
    *MODE.get_or_init(|| {
        let raw = std::env::var("XIAOHU_GI_HOLE_FILL")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| std::env::var("VICTORY_GI_HOLE_FILL").ok().filter(|v| !v.trim().is_empty()));
        let mode = mode_from(raw.as_deref());
        tracing::info!(mode, "GI hole fill after the screen-probe final gather (XIAOHU_GI_HOLE_FILL: 0 off, 1 holes, 2 holes + sparse regions)");
        mode
    })
}

fn env_u32(xiaohu: &str, victory: &str) -> Option<u32> {
    std::env::var(xiaohu)
        .ok()
        .or_else(|| std::env::var(victory).ok())
        .and_then(|v| v.trim().parse::<u32>().ok())
}

/// Mode 2's reach: 1-4 (3 x 3 to 9 x 9), `XIAOHU_GI_FILL_RADIUS`, default 2.
fn radius() -> u32 {
    static R: OnceLock<u32> = OnceLock::new();
    *R.get_or_init(|| env_u32("XIAOHU_GI_FILL_RADIUS", "VICTORY_GI_FILL_RADIUS").unwrap_or(2).clamp(1, 4))
}

/// Mode 2: how many empty neighbours make a place sparse,
/// `XIAOHU_GI_FILL_EMPTY`, default 3; 0 smooths every pixel.
fn min_empty() -> u32 {
    static E: OnceLock<u32> = OnceLock::new();
    *E.get_or_init(|| {
        let e = env_u32("XIAOHU_GI_FILL_EMPTY", "VICTORY_GI_FILL_EMPTY").unwrap_or(3).min(80);
        tracing::info!(radius = radius(), min_empty = e, "GI fill mode 2 reach (XIAOHU_GI_FILL_RADIUS / XIAOHU_GI_FILL_EMPTY)");
        e
    })
}

fn mode_from(raw: Option<&str>) -> u32 {
    match raw.map(str::trim) {
        None => 2,
        Some(v) if v == "0" || v.eq_ignore_ascii_case("off") || v.eq_ignore_ascii_case("false") => 0,
        Some("2") => 2,
        Some(_) => 1,
    }
}

fn on_from(raw: Option<&str>) -> bool {
    mode_from(raw) != 0
}

const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=2, b0), DescriptorTable(UAV(u0))"
cbuffer Params : register(b0) { uint width; uint height; };
RWTexture2D<float3> light : register(u0);
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void fill(uint3 at : SV_DispatchThreadID) {
    if (at.x >= width || at.y >= height) return;
    float3 c = light[at.xy];
    if (any(c != 0.0)) return;
    float3 sum = 0.0;
    float weight = 0.0;
    uint count = 0;
    [unroll] for (int dy = -2; dy <= 2; dy++) {
        [unroll] for (int dx = -2; dx <= 2; dx++) {
            if (dx == 0 && dy == 0) continue;
            int2 q = int2(at.xy) + int2(dx, dy);
            if (q.x < 0 || q.y < 0 || q.x >= int(width) || q.y >= int(height)) continue;
            float3 v = light[uint2(q)];
            if (any(v != 0.0) && all(v == v) && all(v < 65000.0)) {
                float w = 1.0 / float(abs(dx) + abs(dy));
                sum += v * w;
                weight += w;
                count += 1;
            }
        }
    }
    if (count >= 3) light[at.xy] = sum / weight;
}

"#;

const SMOOTH_SOURCE: &str = r#"
// Mode 2: the 16 x 16 around the group's 8 x 8 read once into group-shared
// memory with the scene's depth; only neighbours on the same surface (depth
// within 5 % of the pixel's) count, so the car's own empty pixels do not
// darken the ground beside it. radius 1-4 (3 x 3 to 9 x 9); min_empty: how many
// empty neighbours make a place sparse (0: every pixel is smoothed).
#define RS "RootConstants(num32BitConstants=4, b0), DescriptorTable(UAV(u0)), DescriptorTable(SRV(t0))"
cbuffer Params : register(b0) { uint width; uint height; uint radius; uint min_empty; };
RWTexture2D<float3> light : register(u0);
Texture2D<float> depth : register(t0);
groupshared float3 tile[16][16];
groupshared float tdepth[16][16];
groupshared uint inside[16][16];
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void smooth(uint3 group : SV_GroupID, uint3 lt : SV_GroupThreadID, uint3 at : SV_DispatchThreadID) {
    int2 base = int2(group.xy) * 8 - 4;
    for (uint i = lt.y * 8 + lt.x; i < 256; i += 64) {
        int2 q = base + int2(i % 16, i / 16);
        bool ok = q.x >= 0 && q.y >= 0 && q.x < int(width) && q.y < int(height);
        float3 v = ok ? light[uint2(q)] : float3(0.0, 0.0, 0.0);
        if (!all(v == v) || any(v >= 65000.0)) v = 0.0;
        tile[i / 16][i % 16] = v;
        tdepth[i / 16][i % 16] = ok ? depth.Load(int3(q, 0)) : 0.0;
        inside[i / 16][i % 16] = ok ? 1 : 0;
    }
    GroupMemoryBarrierWithGroupSync();
    if (at.x >= width || at.y >= height) return;
    float dc = tdepth[lt.y + 4][lt.x + 4];
    if (dc == 0.0) return;
    // Sparse: empty pixels around it, or a dark/lit mix (a pixel far below or
    // above its lit neighbours' mean). There every pixel, empty ones included,
    // takes the weighted mean around it: the level the temporal resolve
    // reaches over many frames when the picture is still, without the grain.
    int r = int(clamp(radius, 1u, 4u));
    float3 c = tile[lt.y + 4][lt.x + 4];
    float3 sum_all = 0.0;
    float w_all = 0.0;
    float3 sum_lit = 0.0;
    float w_lit = 0.0;
    uint lit = 0;
    uint empty = 0;
    for (int dy = -r; dy <= r; dy++) {
        for (int dx = -r; dx <= r; dx++) {
            uint ty = uint(int(lt.y) + 4 + dy);
            uint tx = uint(int(lt.x) + 4 + dx);
            if (inside[ty][tx] == 0) continue;
            if (abs(tdepth[ty][tx] - dc) > 0.05 * dc) continue;
            float3 v = tile[ty][tx];
            float w = 1.0 / (1.0 + float(abs(dx) + abs(dy)));
            sum_all += v * w;
            w_all += w;
            if (any(v != 0.0)) {
                sum_lit += v * w;
                w_lit += w;
                lit += 1;
            } else {
                empty += 1;
            }
        }
    }
    if (lit < 3) return;
    float3 mean_all = sum_all / w_all;
    float3 mean_lit = sum_lit / w_lit;
    float lum_c = dot(c, float3(0.2126, 0.7152, 0.0722));
    float lum_m = dot(mean_lit, float3(0.2126, 0.7152, 0.0722));
    bool speck = lum_c < 0.25 * lum_m || lum_c > 4.0 * lum_m;
    if (min_empty == 0 || empty >= min_empty || speck) light[at.xy] = mean_all;
}
"#;

const SMOOTH_PACKED_SOURCE: &str = r#"
// Mode 2 on the gather's packed specular light (R32_UINT, R9G9B9E5), as on the diffuse: the 16 x 16 around the group's 8 x 8 read once into group-shared
// memory with the scene's depth; only neighbours on the same surface (depth
// within 5 % of the pixel's) count, so the car's own empty pixels do not
// darken the ground beside it. radius 1-4 (3 x 3 to 9 x 9); min_empty: how many
// empty neighbours make a place sparse (0: every pixel is smoothed).
#define RS "RootConstants(num32BitConstants=4, b0), DescriptorTable(UAV(u0)), DescriptorTable(SRV(t0))"
cbuffer Params : register(b0) { uint width; uint height; uint radius; uint min_empty; };
RWTexture2D<uint> packed : register(u0);
float3 unpack(uint v) {
    float s = exp2(float(int(v >> 27) - 24));
    return float3(float(v & 511u), float((v >> 9) & 511u), float((v >> 18) & 511u)) * s;
}
uint pack(float3 c) {
    c = max(c, 0.0);
    float peak = max(c.r, max(c.g, c.b));
    if (peak <= 0.0) return 0u;
    int exponent = max(-16, int(floor(log2(peak)))) + 1;
    float scale = exp2(float(exponent - 9));
    uint3 m = uint3(floor(c / scale + 0.5));
    if (max(m.r, max(m.g, m.b)) > 511u) { exponent++; scale *= 2.0; m = uint3(floor(c / scale + 0.5)); }
    exponent = min(exponent, 16);
    m = min(m, 511u);
    return (uint(exponent + 15) << 27) | m.r | (m.g << 9) | (m.b << 18);
}
Texture2D<float> depth : register(t0);
groupshared float3 tile[16][16];
groupshared float tdepth[16][16];
groupshared uint inside[16][16];
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void smooth(uint3 group : SV_GroupID, uint3 lt : SV_GroupThreadID, uint3 at : SV_DispatchThreadID) {
    int2 base = int2(group.xy) * 8 - 4;
    for (uint i = lt.y * 8 + lt.x; i < 256; i += 64) {
        int2 q = base + int2(i % 16, i / 16);
        bool ok = q.x >= 0 && q.y >= 0 && q.x < int(width) && q.y < int(height);
        float3 v = ok ? unpack(packed[uint2(q)]) : float3(0.0, 0.0, 0.0);
        if (!all(v == v) || any(v >= 65000.0)) v = 0.0;
        tile[i / 16][i % 16] = v;
        tdepth[i / 16][i % 16] = ok ? depth.Load(int3(q, 0)) : 0.0;
        inside[i / 16][i % 16] = ok ? 1 : 0;
    }
    GroupMemoryBarrierWithGroupSync();
    if (at.x >= width || at.y >= height) return;
    float dc = tdepth[lt.y + 4][lt.x + 4];
    if (dc == 0.0) return;
    // Sparse: empty pixels around it, or a dark/lit mix (a pixel far below or
    // above its lit neighbours' mean). There every pixel, empty ones included,
    // takes the weighted mean around it: the level the temporal resolve
    // reaches over many frames when the picture is still, without the grain.
    int r = int(clamp(radius, 1u, 4u));
    float3 c = tile[lt.y + 4][lt.x + 4];
    float3 sum_all = 0.0;
    float w_all = 0.0;
    float3 sum_lit = 0.0;
    float w_lit = 0.0;
    uint lit = 0;
    uint empty = 0;
    for (int dy = -r; dy <= r; dy++) {
        for (int dx = -r; dx <= r; dx++) {
            uint ty = uint(int(lt.y) + 4 + dy);
            uint tx = uint(int(lt.x) + 4 + dx);
            if (inside[ty][tx] == 0) continue;
            if (abs(tdepth[ty][tx] - dc) > 0.05 * dc) continue;
            float3 v = tile[ty][tx];
            float w = 1.0 / (1.0 + float(abs(dx) + abs(dy)));
            sum_all += v * w;
            w_all += w;
            if (any(v != 0.0)) {
                sum_lit += v * w;
                w_lit += w;
                lit += 1;
            } else {
                empty += 1;
            }
        }
    }
    if (lit < 3) return;
    float3 mean_all = sum_all / w_all;
    float3 mean_lit = sum_lit / w_lit;
    float lum_c = dot(c, float3(0.2126, 0.7152, 0.0722));
    float lum_m = dot(mean_lit, float3(0.2126, 0.7152, 0.0722));
    bool speck = lum_c < 0.25 * lum_m || lum_c > 4.0 * lum_m;
    if (min_empty == 0 || empty >= min_empty || speck) packed[at.xy] = pack(mean_all);
}
"#;

/// The last spatial filter of the reflections' rays (`ff6fdf23ce0b9048`):
/// after it their image (table 1, dword 72) goes to the resolve over time
/// (`71883e40620a567a`), which is what the switch's words "final indirect
/// light" and "composite" are about. Both filters write one ray's colour into
/// all of its two by two pixels, and on smooth surfaces they pass each ray
/// through as it is. With ray tracing off as with it on, this is the one place
/// between the rays and their history where a single hot ray is held.
pub(crate) fn is_final_filter(hash: &str) -> bool {
    hash == "ff6fdf23ce0b9048"
}

/// The image of [`is_final_filter`]: table 1, dword 72 (a UAV).
pub(crate) const FINAL: (u8, u32) = (1, 72);

/// Speck removal on [`FINAL`] (`XIAOHU_GI_DESPECKLE`, default `2` strong since
/// 3.3.5; `1` normal; `0` off; `3` strong, and a lone hot ray leaves no spot).
///
/// 17 Dec 2026: the band under a moving car in shade is the final indirect
/// light's dark specks (1 render pixel each, ~5 % of the pixels next to the
/// car; the temporal resolve has no history there) that DLSS smears into grain
/// at 960 x 544; at 1280 x 720 the specks are smaller and DLSS hides them,
/// which is why the owner saw it 'much better' there. Fixing them here costs a
/// single small pass instead of a bigger render size.
pub(crate) fn despeckle_on() -> bool {
    despeckle_mode() != 0
}

/// `0` off, `1` on, `2` strong (wider reach, stricter speck bounds), `3` as
/// `2` by a shader of its own ([`LONE`]).
fn despeckle_mode() -> u32 {
    static MODE: OnceLock<u32> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = despeckle_mode_from(env_u32("XIAOHU_GI_DESPECKLE", "VICTORY_GI_DESPECKLE"));
        tracing::info!(mode, "GI speck removal on the final indirect light (XIAOHU_GI_DESPECKLE: 0 off, 1 on, 2 strong, 3 strong without spots)");
        mode
    })
}

fn despeckle_mode_from(asked: Option<u32>) -> u32 {
    asked.unwrap_or(2).min(3)
}

/// Mode 3's shader, and the side of its groups. If it cannot be made, mode 2
/// runs.
const LONE: &str = include_str!("gi_despeckle_lone.hlsl");
const LONE_GROUP: u32 = 16;
static LONE_PASS: OnceLock<Option<Pass>> = OnceLock::new();

fn lone_source() -> String {
    format!("#define RS \"RootConstants(num32BitConstants=2, b0), DescriptorTable(UAV(u0)), DescriptorTable(SRV(t0))\"\n{LONE}")
}

fn build_lone(device: &ID3D12Device) -> Option<Pass> {
    make_named(device, &lone_source(), s!("despeckle"), "layer: GI speck removal")
        .inspect_err(|error| tracing::warn!(%error, "GI speck removal: no pass for mode 3; mode 2 runs"))
        .ok()
}

const DESPECKLE_SOURCE: &str = r#"
// Speck removal on the final screen-probe indirect light, before the
// composite. The 16 x 16 around the group's 8 x 8 is read once into
// group-shared memory with the scene's depth. A lit pixel far darker or
// brighter than the lit pixels of its own surface around it (depth within
// 5 %, 5 x 5) takes their weighted mean; a pixel a bit darker is pulled half
// way. Pixels at exactly zero (by design empty: the 1-pixel checkerboard on
// moving things, which the composite fills) are neither changed nor counted,
// and a dark pixel whose four diagonal neighbours are dark too is that
// checkerboard's dark half and is left as it is.
#define RS "RootConstants(num32BitConstants=3, b0), DescriptorTable(UAV(u0)), DescriptorTable(SRV(t0))"
cbuffer Params : register(b0) { uint width; uint height; uint strong; };
RWTexture2D<float3> light : register(u0);
Texture2D<float> depth : register(t0);
groupshared float tlum[16][16];
groupshared float3 tile[16][16];
groupshared float tdepth[16][16];
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void despeckle(uint3 group : SV_GroupID, uint3 lt : SV_GroupThreadID, uint3 at : SV_DispatchThreadID) {
    int2 base = int2(group.xy) * 8 - 4;
    for (uint i = lt.y * 8 + lt.x; i < 256; i += 64) {
        int2 q = base + int2(i % 16, i / 16);
        bool ok = q.x >= 0 && q.y >= 0 && q.x < int(width) && q.y < int(height);
        float3 v = ok ? light[uint2(q)] : float3(0.0, 0.0, 0.0);
        if (!all(v == v) || any(v >= 65000.0) || any(v < 0.0)) v = 0.0;
        tile[i / 16][i % 16] = v;
        tlum[i / 16][i % 16] = dot(v, float3(0.2126, 0.7152, 0.0722));
        tdepth[i / 16][i % 16] = ok ? depth.Load(int3(q, 0)) : 0.0;
    }
    GroupMemoryBarrierWithGroupSync();
    if (at.x >= width || at.y >= height) return;
    uint cy = lt.y + 4;
    uint cx = lt.x + 4;
    float dc = tdepth[cy][cx];
    float lc = tlum[cy][cx];
    if (dc == 0.0 || lc <= 0.0) return;
    float3 sum = 0.0;
    float wsum = 0.0;
    float lsum = 0.0;
    uint lit = 0;
    int r = strong != 0 ? 3 : 2;
    for (int dy = -r; dy <= r; dy++) {
        for (int dx = -r; dx <= r; dx++) {
            if (dx == 0 && dy == 0) continue;
            uint ty = uint(int(cy) + dy);
            uint tx = uint(int(cx) + dx);
            float dq = tdepth[ty][tx];
            float lq = tlum[ty][tx];
            if (dq == 0.0 || lq <= 0.0 || abs(dq - dc) > 0.05 * dc) continue;
            float w = 1.0 / (1.0 + float(abs(dx) + abs(dy)));
            sum += tile[ty][tx] * w;
            lsum += lq * w;
            wsum += w;
            lit += 1;
        }
    }
    if (lit < 6) return;
    float lm = lsum / wsum;
    float3 mean = sum / wsum;
    // Strong (XIAOHU_GI_DESPECKLE=2): 7 x 7, specks below 0.6x / above 2x,
    // pixels below 0.9x pulled three quarters of the way.
    float dark = strong != 0 ? 0.6 : 0.5;
    float bright = strong != 0 ? 2.0 : 2.5;
    float soft = strong != 0 ? 0.9 : 0.8;
    float pull = strong != 0 ? 0.75 : 0.5;
    if (lc < dark * lm) {
        // The dark half of a checkerboard: all four diagonals dark as well.
        uint dark_diag = 0;
        dark_diag += tlum[cy - 1][cx - 1] < dark * lm ? 1u : 0u;
        dark_diag += tlum[cy - 1][cx + 1] < dark * lm ? 1u : 0u;
        dark_diag += tlum[cy + 1][cx - 1] < dark * lm ? 1u : 0u;
        dark_diag += tlum[cy + 1][cx + 1] < dark * lm ? 1u : 0u;
        uint lit_orth = 0;
        lit_orth += tlum[cy - 1][cx] >= dark * lm ? 1u : 0u;
        lit_orth += tlum[cy + 1][cx] >= dark * lm ? 1u : 0u;
        lit_orth += tlum[cy][cx - 1] >= dark * lm ? 1u : 0u;
        lit_orth += tlum[cy][cx + 1] >= dark * lm ? 1u : 0u;
        if (dark_diag == 4 && lit_orth == 4) return;
        light[at.xy] = mean;
    } else if (lc > bright * lm) {
        light[at.xy] = mean;
    } else if (lc < soft * lm) {
        light[at.xy] = lerp(tile[cy][cx], mean, pull);
    }
}
"#;

/// The quick set of the passes: one shader for the diffuse and the packed specular light of mode 2, one for the speck
/// removal. See the text's head for what differs and why the picture does not.
const QUICK: &str = include_str!("gi_fill_quick.hlsl");
/// Both quick passes' constants: width, height, `level`, one unused, and the numbers 1 to 8.
const QUICK_CONSTANTS: u32 = 12;
/// The sides of a quick pass's group.
const QUICK_GROUP: u32 = 16;
/// How far mode 2's sums go out in the quick shader: [`radius`] unset.
const QUICK_REACH: u32 = 2;

/// By [`Set`]: the quick set, and the one that skips.
static QUICK_BOTH_PASS: [OnceLock<Option<Pass>>; 2] = [const { OnceLock::new() }; 2];
static QUICK_DESPECKLE_PASS: [OnceLock<Option<Pass>>; 2] = [const { OnceLock::new() }; 2];

/// Which shaders the fill and the speck removal run by: the same picture from each.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Set {
    Plain = 0,
    Quick = 1,
    /// The quick set with `SKIP` ([`QUICK`]).
    Skip = 2,
}

impl Set {
    fn of(number: u8) -> Option<Set> {
        [Set::Plain, Set::Quick, Set::Skip].into_iter().find(|set| *set as u8 == number)
    }

    /// Its place among the quick passes.
    fn place(self) -> Option<usize> {
        (self as usize).checked_sub(1)
    }
}

/// The [`Set`] of `XIAOHU_AT` (`gi_fast=`), or [`NOT_SAID`].
static SAID: AtomicU8 = AtomicU8::new(NOT_SAID);
const NOT_SAID: u8 = u8::MAX;

/// The set that runs now.
fn set() -> Set {
    Set::of(SAID.load(Relaxed)).unwrap_or_else(asked_set)
}

/// The set the switches ask for.
fn asked_set() -> Set {
    static SET: OnceLock<Set> = OnceLock::new();
    *SET.get_or_init(|| {
        let skip = xiaohu_core::switch::on_either("XIAOHU_GI_FILL_SKIP", "VICTORY_GI_FILL_SKIP");
        let quick = xiaohu_core::switch::on_either("XIAOHU_GI_FILL_FAST", "VICTORY_GI_FILL_FAST")
            || crate::roomy_card::on(crate::roomy_card::Item::GiFill);
        let set = set_from(skip, quick);
        tracing::info!(
            ?set,
            "GI fill and speck removal with less work, the same picture (XIAOHU_GI_FILL_FAST: Quick, XIAOHU_GI_FILL_SKIP: Skip)"
        );
        set
    })
}

fn set_from(skip: bool, quick: bool) -> Set {
    match (skip, quick) {
        (true, _) => Set::Skip,
        (false, true) => Set::Quick,
        (false, false) => Set::Plain,
    }
}

/// `XIAOHU_AT="<frame> gi_fast=0|1|2"`: plain, quick, skip from the next pass on. All three are built ahead where
/// `XIAOHU_AT` has the word ([`prewarm`]).
pub(crate) fn ask(number: u8) -> bool {
    let known = Set::of(number).is_some();
    if known {
        SAID.store(number, Relaxed);
    }
    known
}

/// The switches decide again (`crate::live_words`).
pub(crate) fn as_set() {
    SAID.store(NOT_SAID, Relaxed);
}

/// Whether the passes of [`Set::Skip`] are there, so that [`ask`] with 2 makes none in a frame. Asked for the first
/// time, a thread of its own makes them. True as well where neither the fill nor the speck removal would take them.
pub(crate) fn skip_ready() -> bool {
    static BEGUN: std::sync::Once = std::sync::Once::new();
    let fill = on() && both_fits();
    let specks = despeckle_on() && despeckle_mode() != 3;
    let place = Set::Skip as usize - 1;
    if (!fill || QUICK_BOTH_PASS[place].get().is_some()) && (!specks || QUICK_DESPECKLE_PASS[place].get().is_some()) {
        return true;
    }
    if host().is_none() {
        return false;
    }
    BEGUN.call_once(|| {
        let made = std::thread::Builder::new().name("xiaohu-gi-skip".into()).spawn(move || {
            let Some(host) = host() else { return };
            if fill {
                both_pass(&host.device, Set::Skip);
            }
            if specks {
                despeckle_pass(&host.device, Set::Skip);
            }
        });
        if let Err(error) = made {
            tracing::warn!(%error, "GI fill: no thread to make the passes with less work on");
        }
    });
    false
}

/// The sets [`prewarm`] makes: `now`, the one that runs, and those the frame plan `plan` (`XIAOHU_AT`) changes to
/// while the title runs: `gi_fast=` to any, `small=` (`crate::live_words`) to [`Set::Skip`] and back.
fn sets_ahead(plan: &str, now: Set) -> Vec<Set> {
    if plan.contains("gi_fast=") {
        vec![Set::Quick, Set::Skip]
    } else if plan.contains("small=") && now != Set::Skip {
        vec![now, Set::Skip]
    } else {
        vec![now]
    }
}

/// Whether a quick set runs (`XIAOHU_GI_FILL_FAST=1` or `XIAOHU_GI_FILL_SKIP=1`, both default OFF): the fill of the
/// diffuse and the specular light in one dispatch, and the speck removal, by shaders with the same sums and less work
/// ([`QUICK`]). Where one cannot be made or does not fit (another `XIAOHU_GI_FILL_RADIUS`, no specular image), the plain
/// passes run.
pub(crate) fn quick() -> bool {
    set() != Set::Plain
}

/// Whether [`both`] can stand for [`after`] and [`after_packed`]: mode 2 at the reach it is written for, and without
/// [`rough_only`], which it does not know.
pub(crate) fn quick_both() -> bool {
    quick() && both_fits()
}

fn both_fits() -> bool {
    mode() == 2 && radius() == QUICK_REACH && specular_on() && !rough_only()
}

/// The lines ahead of [`QUICK`] for a set and for the check.
fn quick_defines(set: Set, apart: bool) -> String {
    let skip = if set == Set::Skip { "#define SKIP\n" } else { "" };
    format!("{skip}{}", if apart { "#define APART\n" } else { "" })
}

/// The fill's quick text; `apart`: reading images of their own (the check).
fn quick_both_source(set: Set, apart: bool) -> String {
    let more = if apart { ", DescriptorTable(UAV(u2, numDescriptors = 2))" } else { "" };
    let defines = quick_defines(set, apart);
    format!(
        "#define RS \"RootConstants(num32BitConstants=12, b0), DescriptorTable(UAV(u0)), DescriptorTable(UAV(u1)), \
         DescriptorTable(SRV(t0)){more}\"\n#define REACH {QUICK_REACH}\n{defines}{QUICK}"
    )
}

/// The speck removal's quick text, for a mode of [`despeckle_mode`].
fn quick_despeckle_source(set: Set, mode: u32, apart: bool) -> String {
    let more = if apart { ", DescriptorTable(UAV(u2, numDescriptors = 2))" } else { "" };
    let defines = quick_defines(set, apart);
    let reach = if mode >= 2 { 3 } else { 2 };
    format!(
        "#define RS \"RootConstants(num32BitConstants=12, b0), DescriptorTable(UAV(u0)), DescriptorTable(SRV(t0)){more}\"\n\
         #define DESPECKLE\n#define REACH {reach}\n{defines}{QUICK}"
    )
}

fn quick_words([w, h]: [u32; 2], level: u32) -> [u32; QUICK_CONSTANTS as usize] {
    [w, h, level, 0, 1, 2, 3, 4, 5, 6, 7, 8]
}

fn build_quick_both(device: &ID3D12Device, set: Set) -> Option<Pass> {
    make_named(device, &quick_both_source(set, false), s!("fill_both"), "layer: GI hole fill")
        .inspect_err(|error| tracing::warn!(%error, ?set, "GI fill: no quick pass; the plain ones run"))
        .ok()
}

fn build_quick_despeckle(device: &ID3D12Device, set: Set) -> Option<Pass> {
    make_named(device, &quick_despeckle_source(set, despeckle_mode(), false), s!("despeckle"), "layer: GI speck removal")
        .inspect_err(|error| tracing::warn!(%error, ?set, "GI speck removal: no quick pass; the plain one runs"))
        .ok()
}

/// The pass of `set` that stands for both fills, made if it is not yet; none for the plain set.
fn both_pass(device: &ID3D12Device, set: Set) -> Option<&'static Pass> {
    QUICK_BOTH_PASS[set.place()?].get_or_init(|| build_quick_both(device, set)).as_ref()
}

/// The speck removal of `set`, made if it is not yet; none for the plain set.
fn despeckle_pass(device: &ID3D12Device, set: Set) -> Option<&'static Pass> {
    QUICK_DESPECKLE_PASS[set.place()?].get_or_init(|| build_quick_despeckle(device, set)).as_ref()
}

/// Said at the first pass of each set: that it runs.
fn say_first(said: &[std::sync::Once; 3], set: Set, say: impl FnOnce()) {
    said[set as usize].call_once(say);
}

/// [`after`] and [`after_packed`] in one dispatch, over the diffuse light `image` and the specular light `specular`, both
/// of `desc`'s size, with `depth`. False if it recorded nothing: the caller records the two.
pub(crate) fn both(
    list: &HostList,
    desc: &D3D12_RESOURCE_DESC,
    image: D3D12_GPU_DESCRIPTOR_HANDLE,
    specular: D3D12_GPU_DESCRIPTOR_HANDLE,
    depth: D3D12_GPU_DESCRIPTOR_HANDLE,
) -> bool {
    let Some(host) = host() else { return false };
    let set = set();
    let Some(pass) = both_pass(&host.device, set) else {
        return false;
    };
    let size = [desc.Width as u32, desc.Height];
    let words = quick_words(size, min_empty());
    let l = &list.list;
    crate::cardzones::own(list, "layer: GI hole fill");
    crate::barriers::uav_wait(list);
    crate::barriers::drop_covered::work(list);
    crate::barriers::dirty_stages::mark_compute(list);
    // SAFETY: the title's gather just wrote these UAVs; its heap remains set.
    unsafe {
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, QUICK_CONSTANTS, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, image);
        l.SetComputeRootDescriptorTable(2, specular);
        l.SetComputeRootDescriptorTable(3, depth);
        l.SetPipelineState(&pass.pipeline);
        l.Dispatch(size[0].div_ceil(QUICK_GROUP), size[1].div_ceil(QUICK_GROUP), 1);
    }
    crate::barriers::uav_wait(list);
    if set == Set::Skip {
        crate::live_words::small_did();
    }
    static FIRST: [std::sync::Once; 3] = [const { std::sync::Once::new() }; 3];
    say_first(&FIRST, set, || {
        tracing::info!(width = size[0], height = size[1], ?set, "GI hole and specular fill recorded in one quick pass (first time), 1 a frame");
    });
    true
}

/// Records the speck removal over the final indirect light `image` with
/// `depth`. Replaces the list's compute root signature and pipeline; false if
/// it recorded nothing.
pub(crate) fn despeckle(
    list: &HostList,
    desc: &D3D12_RESOURCE_DESC,
    image: D3D12_GPU_DESCRIPTOR_HANDLE,
    depth: D3D12_GPU_DESCRIPTOR_HANDLE,
) -> bool {
    let lone = if despeckle_mode() == 3 {
        LONE_PASS.get_or_init(|| build_lone(&host()?.device)).as_ref()
    } else {
        None
    };
    let set = set();
    let quick = if lone.is_none() { host().and_then(|host| despeckle_pass(&host.device, set)) } else { None };
    let plain = || DESPECKLE_PASS.get_or_init(|| build_despeckle(&host()?.device)).as_ref();
    let Some(pass) = lone.or(quick).or_else(plain) else {
        return false;
    };
    let (w, h) = (desc.Width as u32, desc.Height);
    // (The plain pass takes the first three, mode 3's the first two.)
    let words = quick_words([w, h], u32::from(despeckle_mode() >= 2));
    let (count, group) = match (lone, quick) {
        (Some(_), _) => (2, LONE_GROUP),
        (None, Some(_)) => (QUICK_CONSTANTS, QUICK_GROUP),
        (None, None) => (3, 8),
    };
    let l = &list.list;
    crate::cardzones::own(list, "layer: GI speck removal");
    crate::barriers::uav_wait(list);
    crate::barriers::drop_covered::work(list);
    crate::barriers::dirty_stages::mark_compute(list);
    // SAFETY: the title's filter just wrote this UAV; its heap remains set.
    unsafe {
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, count, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, image);
        l.SetComputeRootDescriptorTable(2, depth);
        l.SetPipelineState(&pass.pipeline);
        l.Dispatch(w.div_ceil(group), h.div_ceil(group), 1);
    }
    crate::barriers::uav_wait(list);
    if set == Set::Skip && quick.is_some() {
        crate::live_words::small_did();
    }
    static FIRST: [std::sync::Once; 3] = [const { std::sync::Once::new() }; 3];
    say_first(&FIRST, set, || {
        tracing::info!(width = w, height = h, ?set, quick = quick.is_some(), lone = lone.is_some(), "GI speck removal recorded (first time), 1 a frame");
    });
    true
}

pub(crate) struct Pass {
    pub(crate) root: ID3D12RootSignature,
    pub(crate) pipeline: ID3D12PipelineState,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

fn make(device: &ID3D12Device) -> windows::core::Result<Pass> {
    // Each source has its own `#define RS`: the smooth one adds the depth table.
    let (source, entry) = if mode() == 2 { (SMOOTH_SOURCE, s!("smooth")) } else { (SOURCE, s!("fill")) };
    make_named(device, source, entry, "layer: GI hole fill")
}

/// [`make_from`], with a name for a recording of the card's work ([`crate::host::name`]).
pub(crate) fn make_named(
    device: &ID3D12Device,
    source: &str,
    entry: windows::core::PCSTR,
    name: &'static str,
) -> windows::core::Result<Pass> {
    let pass = make_from(device, source, entry)?;
    crate::host::name(&pass.pipeline, || name.to_owned());
    Ok(pass)
}

pub(crate) fn make_from(device: &ID3D12Device, source: &str, entry: windows::core::PCSTR) -> windows::core::Result<Pass> {
    let code = crate::host::compile(source, entry, s!("cs_5_1"))?;
    let root = crate::root_sig_fallback::create_root_signature_or_text(device, &code, source)?;
    // SAFETY: `root` and `code` live through `CreateComputePipelineState`.
    unsafe {
        let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
            ..Default::default()
        };
        let _igc = crate::intelgen::igc_lock();
        Ok(Pass { root, pipeline: device.CreateComputePipelineState(&desc)? })
    }
}

/// Whether `desc` is an image the fill can run on: a single 2D
/// `R11G11B10_FLOAT` image of the picture's size.
pub(crate) fn fits(desc: &D3D12_RESOURCE_DESC) -> bool {
    desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && desc.Format == windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R11G11B10_FLOAT
        && desc.SampleDesc.Count == 1
        && desc.Width > 0
        && desc.Width <= 16384
        && desc.Height > 0
        && desc.Height <= 16384
}

/// A typed UAV view of mip zero, slice zero, in `R11G11B10_FLOAT` (or the
/// resource's own format): the dispatch covers the whole of that plane.
pub(crate) fn fits_view(words: Option<&[u32; 10]>) -> bool {
    words.is_none_or(|d| crate::resource::pc_format(d[0]) == 26 && d[4] == 0 && d[5] == 0)
}

/// The gather's packed diffuse light, whatever the name says (table 1, dword 112, a UAV).
pub(crate) const SPECULAR: (u8, u32) = (1, 112);

/// Mode 2 also on the packed specular light (`XIAOHU_GI_FILL_SPECULAR`,
/// default on in mode 2; `0` off).
pub(crate) fn specular_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| mode() == 2 && env_u32("XIAOHU_GI_FILL_SPECULAR", "VICTORY_GI_FILL_SPECULAR").unwrap_or(1) != 0)
}

/// A single 2D `R32_UINT` image (the packed specular light).
pub(crate) fn fits_packed(desc: &D3D12_RESOURCE_DESC) -> bool {
    desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && desc.Format == windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_UINT
        && desc.SampleDesc.Count == 1
        && desc.Width > 0
        && desc.Width <= 16384
        && desc.Height > 0
        && desc.Height <= 16384
}

/// Mode 2 over the packed specular light `image` with `depth`.
pub(crate) fn after_packed(
    list: &HostList,
    desc: &D3D12_RESOURCE_DESC,
    image: D3D12_GPU_DESCRIPTOR_HANDLE,
    depth: D3D12_GPU_DESCRIPTOR_HANDLE,
) -> bool {
    let Some(pass) = PACKED_PASS.get_or_init(|| build_packed(&host()?.device)) else {
        return false;
    };
    let (w, h) = (desc.Width as u32, desc.Height);
    let words = [w, h, radius(), min_empty()];
    let l = &list.list;
    crate::cardzones::own(list, "layer: GI specular fill");
    crate::barriers::uav_wait(list);
    crate::barriers::drop_covered::work(list);
    crate::barriers::dirty_stages::mark_compute(list);
    // SAFETY: the title's gather just wrote this UAV; its heap remains set.
    unsafe {
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, 4, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, image);
        l.SetComputeRootDescriptorTable(2, depth);
        l.SetPipelineState(&pass.pipeline);
        l.Dispatch(w.div_ceil(8), h.div_ceil(8), 1);
    }
    crate::barriers::uav_wait(list);
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| tracing::info!(width = w, height = h, "GI specular fill recorded (first time)"));
    true
}

/// Records the fill over `image` (the gather's UAV, in the heap the list has
/// set). Replaces the list's compute root signature and pipeline; false if it
/// recorded nothing.
/// `depth`: the scene's depth at the image's size, needed by mode 2 (without
/// it mode 2 records nothing).
/// `marks`: the view of [`MARKS`], for [`rough_only`] in mode 2; without it the plain pass runs.
pub(crate) fn after(
    list: &HostList,
    desc: &D3D12_RESOURCE_DESC,
    image: D3D12_GPU_DESCRIPTOR_HANDLE,
    depth: Option<D3D12_GPU_DESCRIPTOR_HANDLE>,
    marks: Option<D3D12_GPU_DESCRIPTOR_HANDLE>,
) -> bool {
    if mode() == 2 && depth.is_none() {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::warn!("GI fill mode 2: no depth of the image's size in the gather's tables; nothing recorded"));
        return false;
    }
    let rough = marks.filter(|_| mode() == 2).and_then(|marks| {
        let pass = ROUGH_PASS.get_or_init(|| build_rough(&host()?.device)).as_ref()?;
        Some((pass, marks))
    });
    let plain = || FILL_PASS.get_or_init(|| build_fill(&host()?.device)).as_ref();
    let Some(pass) = rough.map(|(pass, _)| pass).or_else(plain) else {
        return false;
    };
    let (w, h) = (desc.Width as u32, desc.Height);
    let words = [w, h, radius(), min_empty()];
    let l = &list.list;
    crate::cardzones::own(list, "layer: GI hole fill");
    crate::barriers::uav_wait(list);
    crate::barriers::drop_covered::work(list);
    crate::barriers::dirty_stages::mark_compute(list);
    // SAFETY: the title's gather just wrote this UAV; its heap remains set.
    unsafe {
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, if mode() == 2 { 4 } else { 2 }, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, image);
        if let Some(depth) = depth.filter(|_| mode() == 2) {
            l.SetComputeRootDescriptorTable(2, depth);
        }
        if let Some((_, marks)) = rough {
            l.SetComputeRootDescriptorTable(3, marks);
        }
        l.SetPipelineState(&pass.pipeline);
        l.Dispatch(w.div_ceil(8), h.div_ceil(8), 1);
    }
    crate::barriers::uav_wait(list);
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| tracing::info!(width = w, height = h, rough_only = rough.is_some(), "GI hole fill recorded (first time)"));
    true
}

#[cfg(test)]
mod check;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switch_parsing() {
        assert!(on_from(None));
        assert!(on_from(Some("1")));
        assert!(on_from(Some("on")));
        assert!(!on_from(Some("0")));
        assert!(!on_from(Some("off")));
        assert!(!on_from(Some("FALSE")));
    }

    #[test]
    fn the_sets_by_switch_and_by_number() {
        assert_eq!(set_from(false, false), Set::Plain);
        assert_eq!(set_from(false, true), Set::Quick);
        assert_eq!(set_from(true, false), Set::Skip);
        assert_eq!(set_from(true, true), Set::Skip);
        assert_eq!([0, 1, 2, 3, NOT_SAID].map(Set::of), [Some(Set::Plain), Some(Set::Quick), Some(Set::Skip), None, None]);
        assert_eq!([Set::Plain, Set::Quick, Set::Skip].map(Set::place), [None, Some(0), Some(1)]);
        assert!(!ask(3), "no such set");
    }

    #[test]
    fn what_the_frame_plan_changes_to_is_made_ahead() {
        assert_eq!(sets_ahead("", Set::Plain), [Set::Plain]);
        assert_eq!(sets_ahead("3000 copies=1", Set::Quick), [Set::Quick]);
        assert_eq!(sets_ahead("3000 gi_fast=1", Set::Plain), [Set::Quick, Set::Skip]);
        assert_eq!(sets_ahead("3000-9000/600 small=1|0", Set::Plain), [Set::Plain, Set::Skip]);
        assert_eq!(sets_ahead("3000 small=1", Set::Quick), [Set::Quick, Set::Skip]);
        assert_eq!(sets_ahead("3000 small=1", Set::Skip), [Set::Skip]);
        assert_eq!(sets_ahead("3000 small=1, 4000 gi_fast=0", Set::Plain), [Set::Quick, Set::Skip]);
    }

    #[test]
    fn gathers() {
        assert!(is_gather("940c2635dc1312f4"));
        assert_eq!(is_gather("2dc364df5d3278b8"), every_gather());
        assert!(!is_gather("34fb51b8a0312e82"));
    }

    #[test]
    fn source_compiles() {
        assert!(crate::host::compile(SOURCE, s!("fill"), s!("cs_5_1")).is_ok());
        assert!(crate::host::compile(SMOOTH_SOURCE, s!("smooth"), s!("cs_5_1")).is_ok());
        assert!(crate::host::compile(DESPECKLE_SOURCE, s!("despeckle"), s!("cs_5_1")).is_ok());
    }

    #[test]
    fn the_pass_for_rough_pixels_alone_compiles_and_reads_the_marks() {
        let source = rough_source();
        assert_eq!(source.matches("register(t1)").count(), 1);
        assert_eq!(source.matches("SRV(t1)").count(), 1);
        assert_eq!(source.matches("marks.Load").count(), 1);
        assert_eq!(source.matches("|| inside[lt.y + 4][lt.x + 4] == 0) return;").count(), 1);
        assert!(crate::host::compile(&source, s!("smooth"), s!("cs_5_1")).is_ok());
    }

    /// On the software device: an even glow over a wall whose right half is traced, so empty there. The plain pass
    /// darkens the rough pixels beside it; the marked one leaves them, and still fills a hole among them.
    #[test]
    fn traced_pixels_do_not_darken_the_rough_ones() {
        use crate::ambient::tests::WarpHarness;
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8_UINT, DXGI_FORMAT_R11G11B10_FLOAT, DXGI_FORMAT_R32_FLOAT};
        const W: usize = 32;
        const H: usize = 16;
        const LIT: u32 = (13 << 6) | (13 << 17) | (13 << 27);
        let hole = 8 * W + 6;
        let mut given = [0u32; W * H];
        let mut marked = [0u16; W * H];
        for at in (0..W * H).filter(|at| at % W < 16) {
            given[at] = if at == hole { 0 } else { LIT };
            marked[at] = 4 << 8;
        }
        let mut warp = WarpHarness::new();
        let (writes, reads) = (D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        let from = D3D12_RESOURCE_STATE_COPY_DEST;
        let (w, h, plain) = (W as u32, H as u32, D3D12_RESOURCE_FLAG_NONE);
        let (light, light_desc) =
            warp.make_tex2d(w, h, DXGI_FORMAT_R11G11B10_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, writes);
        let (depth, depth_desc) = warp.make_tex2d(w, h, DXGI_FORMAT_R32_FLOAT, plain, from);
        let (marks, marks_desc) = warp.make_tex2d(w, h, DXGI_FORMAT_R8G8_UINT, plain, from);
        warp.upload_tex(&depth, &depth_desc, &[0.05f32; W * H], from, reads);
        warp.upload_tex(&marks, &marks_desc, &marked, from, reads);
        warp.set_uav_2d(0, &light, DXGI_FORMAT_R11G11B10_FLOAT);
        warp.set_srv_2d(1, &depth, DXGI_FORMAT_R32_FLOAT);
        warp.set_srv_2d(2, &marks, DXGI_FORMAT_R8G8_UINT);
        let heap = warp.heap.clone();
        let tables = [0, 1, 2].map(|slot| warp.gpu(slot));
        let words = [w, h, 2, 3];
        let mut left = |source: &str, used: usize| -> Vec<u32> {
            let pass = make_from(&warp.device, source, s!("smooth")).expect("the pass");
            warp.upload_tex(&light, &light_desc, &given, writes, writes);
            // SAFETY: an open list; the views, the heap and the pass outlive the wait at its end.
            warp.run_list(|list| unsafe {
                list.SetDescriptorHeaps(&[Some(heap.clone())]);
                list.SetComputeRootSignature(&pass.root);
                list.SetComputeRoot32BitConstants(0, 4, words.as_ptr().cast(), 0);
                for (at, table) in (1u32..).zip(&tables[..used]) {
                    list.SetComputeRootDescriptorTable(at, *table);
                }
                list.SetPipelineState(&pass.pipeline);
                list.Dispatch(w.div_ceil(8), h.div_ceil(8), 1);
            });
            warp.read_tex(&light, &light_desc, writes)
        };
        let red = |v: u32| v & 0x7ff;
        let was = left(SMOOTH_SOURCE, 2);
        assert!(red(was[8 * W + 15]) < red(LIT), "the plain pass darkens the edge");
        let is = left(&rough_source(), 3);
        for at in 0..W * H {
            if at == hole {
                // (To 0.88 of the light: the pass counts the hole itself in the mean.)
                assert!((red(LIT) - 24..=red(LIT)).contains(&red(is[at])), "the hole is filled: {:#x}", is[at]);
            } else {
                assert_eq!(is[at], given[at], "pixel {} {}", at % W, at / W);
            }
        }
    }

    #[test]
    fn speck_removal_modes() {
        assert_eq!([None, Some(0), Some(1), Some(2), Some(3), Some(9)].map(despeckle_mode_from), [2, 0, 1, 2, 3, 3]);
        assert!(crate::host::compile(&lone_source(), s!("despeckle"), s!("cs_5_1")).is_ok());
        assert!(LONE.contains(&format!("[numthreads({LONE_GROUP}, {LONE_GROUP}, 1)]")));
    }

    /// On the software device: dark paint with one hot ray, held by its two by two pixels, and a bright mirror image
    /// further right. Mode 2 makes a wide spot of the ray, mode 3 paint; the bright side stays. Once with a ray
    /// everywhere, once as smooth paint has them: every other two by two empty.
    #[test]
    fn a_lone_hot_ray_leaves_no_spot() {
        use crate::ambient::tests::WarpHarness;
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R11G11B10_FLOAT, DXGI_FORMAT_R32_FLOAT};
        const W: usize = 64;
        const H: usize = 32;
        // Powers of two in R11G11B10_FLOAT: the exponents alone.
        let grey = |exponent: u32| (exponent << 6) | (exponent << 17) | (exponent << 27);
        let (paint, bright, ray) = (grey(14), grey(19), grey(21));
        let red = |v: u32| (1.0 + (v & 63) as f32 / 64.0) * 2f32.powi(((v >> 6) & 31) as i32 - 15);
        assert_eq!([paint, bright, ray].map(red), [0.5, 16.0, 64.0]);
        // (The ray lies inside one group of both passes. Groups write into the image others read, so what is asked
        // below holds whichever goes first.)
        let hot = |x: usize, y: usize| (20..22).contains(&x) && (20..22).contains(&y);
        let empty = |x: usize, y: usize| (x / 2 + y / 2) % 2 == 1;
        let given = [false, true].map(|holes| -> Vec<u32> {
            (0..W * H)
                .map(|at| {
                    if holes && empty(at % W, at / W) {
                        0
                    } else if hot(at % W, at / W) {
                        ray
                    } else if at % W >= 48 {
                        bright
                    } else {
                        paint
                    }
                })
                .collect()
        });
        let mut warp = WarpHarness::new();
        let (writes, reads) = (D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        let from = D3D12_RESOURCE_STATE_COPY_DEST;
        let (w, h) = (W as u32, H as u32);
        let (light, light_desc) =
            warp.make_tex2d(w, h, DXGI_FORMAT_R11G11B10_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, writes);
        let (depth, depth_desc) = warp.make_tex2d(w, h, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE, from);
        warp.upload_tex(&depth, &depth_desc, &[0.05f32; W * H], from, reads);
        warp.set_uav_2d(0, &light, DXGI_FORMAT_R11G11B10_FLOAT);
        warp.set_srv_2d(1, &depth, DXGI_FORMAT_R32_FLOAT);
        let heap = warp.heap.clone();
        let tables = [0, 1].map(|slot| warp.gpu(slot));
        let words = [w, h, 1];
        let mut left = |source: &str, count: u32, group: u32, given: &[u32]| -> Vec<f32> {
            let pass = make_from(&warp.device, source, s!("despeckle")).expect("the pass");
            warp.upload_tex(&light, &light_desc, given, writes, writes);
            // SAFETY: an open list; the views, the heap and the pass outlive the wait at its end.
            warp.run_list(|list| unsafe {
                list.SetDescriptorHeaps(&[Some(heap.clone())]);
                list.SetComputeRootSignature(&pass.root);
                list.SetComputeRoot32BitConstants(0, count, words.as_ptr().cast(), 0);
                for (at, table) in (1u32..).zip(tables) {
                    list.SetComputeRootDescriptorTable(at, table);
                }
                list.SetPipelineState(&pass.pipeline);
                list.Dispatch(w.div_ceil(group), h.div_ceil(group), 1);
            });
            let pixels: Vec<u32> = warp.read_tex(&light, &light_desc, writes);
            pixels.into_iter().map(red).collect()
        };
        let around: Vec<usize> =
            (0..W * H).filter(|at| (16..26).contains(&(at % W)) && (16..26).contains(&(at / W))).collect();
        for (holes, given) in [false, true].into_iter().zip(&given) {
            let strong = left(DESPECKLE_SOURCE, 3, 8, given);
            let there = strong[20 * W + 20];
            assert!(there > 4.0, "mode 2 lowers the ray to a mean it is part of: {there}");
            assert!(around.iter().filter(|at| strong[**at] > 1.0).count() > 16, "and lifts the paint beside it");
            let lone = left(&lone_source(), 2, LONE_GROUP, given);
            let most = if holes { 1.3 } else { 0.75 };
            for at in around.iter().copied().filter(|at| given[*at] != 0) {
                assert!((0.45..most).contains(&lone[at]), "holes={holes}: paint at {} {}: {}", at % W, at / W, lone[at]);
            }
            for at in (0..W * H).filter(|at| at % W >= 52 && given[*at] != 0) {
                assert_eq!(lone[at], 16.0, "holes={holes}: the bright side at {} {}", at % W, at / W);
            }
        }
    }

    #[test]
    fn modes() {
        assert_eq!(mode_from(None), 2);
        assert_eq!(mode_from(Some("2")), 2);
        assert_eq!(mode_from(Some("off")), 0);
        assert_eq!(mode_from(Some("1")), 1);
    }
}
