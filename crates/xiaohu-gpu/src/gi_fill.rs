//! Fills the holes the title's screen-probe final gather leaves in its diffuse
//! indirect light, right after the gather writes it.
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

/// The gather's diffuse light: table 1, dword 96 (a UAV).
pub(crate) const LIGHT: (u8, u32) = (1, 96);

/// The three passes, built once: on first use, or ahead by [`prewarm`].
static FILL_PASS: OnceLock<Option<Pass>> = OnceLock::new();
static PACKED_PASS: OnceLock<Option<Pass>> = OnceLock::new();
static DESPECKLE_PASS: OnceLock<Option<Pass>> = OnceLock::new();

fn build_fill(device: &ID3D12Device) -> Option<Pass> {
    make(device).inspect_err(|error| tracing::warn!(%error, "GI hole fill unavailable")).ok()
}

fn build_packed(device: &ID3D12Device) -> Option<Pass> {
    make_from(device, SMOOTH_PACKED_SOURCE, s!("smooth"))
        .inspect_err(|error| tracing::warn!(%error, "GI fill of the specular light unavailable"))
        .ok()
}

fn build_despeckle(device: &ID3D12Device) -> Option<Pass> {
    make_from(device, DESPECKLE_SOURCE, s!("despeckle"))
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
        if on() {
            FILL_PASS.get_or_init(|| build_fill(&device.0));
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

/// The last spatial filter of the screen-probe indirect light
/// (`ff6fdf23ce0b9048`): after it the light image (table 1, dword 72) is final
/// and goes to the composite (`71883e40620a567a`).
pub(crate) fn is_final_filter(hash: &str) -> bool {
    hash == "ff6fdf23ce0b9048"
}

/// The final indirect light image: table 1, dword 72 (a UAV) of the last filter.
pub(crate) const FINAL: (u8, u32) = (1, 72);

/// Speck removal on the final indirect light (`XIAOHU_GI_DESPECKLE`, default
/// `2` strong since 3.3.5; `1` normal; `0` off).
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

/// `0` off, `1` on, `2` strong (wider reach, stricter speck bounds).
fn despeckle_mode() -> u32 {
    static MODE: OnceLock<u32> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = env_u32("XIAOHU_GI_DESPECKLE", "VICTORY_GI_DESPECKLE").unwrap_or(2).min(2);
        tracing::info!(mode, "GI speck removal on the final indirect light (XIAOHU_GI_DESPECKLE: 0 off, 1 on, 2 strong)");
        mode
    })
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

/// Records the speck removal over the final indirect light `image` with
/// `depth`. Replaces the list's compute root signature and pipeline; false if
/// it recorded nothing.
pub(crate) fn despeckle(
    list: &HostList,
    desc: &D3D12_RESOURCE_DESC,
    image: D3D12_GPU_DESCRIPTOR_HANDLE,
    depth: D3D12_GPU_DESCRIPTOR_HANDLE,
) -> bool {
    let Some(pass) = DESPECKLE_PASS.get_or_init(|| build_despeckle(&host()?.device)) else {
        return false;
    };
    let (w, h) = (desc.Width as u32, desc.Height);
    let words = [w, h, u32::from(despeckle_mode() == 2)];
    let l = &list.list;
    crate::cardzones::own(list, "layer: GI speck removal");
    crate::barriers::uav_wait(list);
    crate::barriers::drop_covered::work(list);
    crate::barriers::dirty_stages::mark_compute(list);
    // SAFETY: the title's filter just wrote this UAV; its heap remains set.
    unsafe {
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, 3, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, image);
        l.SetComputeRootDescriptorTable(2, depth);
        l.SetPipelineState(&pass.pipeline);
        l.Dispatch(w.div_ceil(8), h.div_ceil(8), 1);
    }
    crate::barriers::uav_wait(list);
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| tracing::info!(width = w, height = h, "GI speck removal recorded (first time)"));
    true
}

struct Pass {
    root: ID3D12RootSignature,
    pipeline: ID3D12PipelineState,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

fn make(device: &ID3D12Device) -> windows::core::Result<Pass> {
    // Each source has its own `#define RS`: the smooth one adds the depth table.
    let (source, entry) = if mode() == 2 { (SMOOTH_SOURCE, s!("smooth")) } else { (SOURCE, s!("fill")) };
    make_from(device, source, entry)
}

fn make_from(device: &ID3D12Device, source: &str, entry: windows::core::PCSTR) -> windows::core::Result<Pass> {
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

/// The gather's packed specular light (table 1, dword 112, a UAV).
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
pub(crate) fn after(
    list: &HostList,
    desc: &D3D12_RESOURCE_DESC,
    image: D3D12_GPU_DESCRIPTOR_HANDLE,
    depth: Option<D3D12_GPU_DESCRIPTOR_HANDLE>,
) -> bool {
    if mode() == 2 && depth.is_none() {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::warn!("GI fill mode 2: no depth of the image's size in the gather's tables; nothing recorded"));
        return false;
    }
    let Some(pass) = FILL_PASS.get_or_init(|| build_fill(&host()?.device)) else {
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
        l.SetPipelineState(&pass.pipeline);
        l.Dispatch(w.div_ceil(8), h.div_ceil(8), 1);
    }
    crate::barriers::uav_wait(list);
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| tracing::info!(width = w, height = h, "GI hole fill recorded (first time)"));
    true
}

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
    fn modes() {
        assert_eq!(mode_from(None), 2);
        assert_eq!(mode_from(Some("2")), 2);
        assert_eq!(mode_from(Some("off")), 0);
        assert_eq!(mode_from(Some("1")), 1);
    }
}
