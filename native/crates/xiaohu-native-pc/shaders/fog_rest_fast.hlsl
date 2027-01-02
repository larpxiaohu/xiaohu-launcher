// Faster bit-identical carry/keep programs for frames in which the fog rests (`render/fog_rest.rs`, `XIAOHU_NATIVE_PC_FOG_CARRY_FAST=1`).
//
// Same bindings, root constants, buffer byte sizes (`32 * W * H + 64` for picture, `8 * W * H * D + 64` for volumes) and pixel/cell outputs as
// `shaders/fog_rest.hlsl` — zero bit difference on every pixel and every froxel cell:
//   1. Picture room interleaves all 8 uints per pixel into two coalesced `uint4` words (`32 * (y * W + x)`) instead of 8 planes 3.69 MB apart.
//   2. `CARRIES` fuses `FAR` + `GLASS` in one bilinear pass whenever `glass <= 0.0` (~90%+ of pixels), avoiding the second projection & 4-tap pass.
//   3. `heaviest_a` (2-bit veil alpha) is cached in registers during accumulation instead of re-loading `kept` three times in `veil_of`.
//   4. Uniform setup (`goes_back`, `looks`, `points`, `points_then`, `brighter`, `limit`, volume trailer, and `CARRIES_VEIL`/`CARRIES_GLOW` slice `far`)
//      runs once per 64-thread group in `groupshared` memory before any thread returns.
//   5. `reaches()` (`look == 0`) skips `off = 1, 2, 4, 8, 16` that `RINGS = 5` already proved non-alike, starting at `before = 16, off = 32`.
//   6. Volume room interleaves `(veil, glow)` into a single `uint2` per cell (`8 * ((z * H + y) * W + x)`): `CARRIES_VEIL` does 1 load/tap (vs 2) and
//      `CARRIES_GLOW` does 1 coalesced `Load2`/tap (vs 2 scattered loads across two halves of the volume).
//
// Taken over from `shaders/fog_rest.hlsl` (Coroq contributors, InternalEXE/coroq 1.6.0, GPL-3.0-or-later); optimized on 2 January 2027.
//
// Made six times from `native/crates/xiaohu-native-pc/shaders/`, `<PART>` in small letters in the file's name (`fog_rest_fast_<part>.dxil`):
//   dxc -nologo -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_reflect -Qstrip_debug -DKEEPS        -Fo fog_rest_fast_keeps.dxil        fog_rest_fast.hlsl
//   dxc -nologo -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_reflect -Qstrip_debug -DCARRIES      -Fo fog_rest_fast_carries.dxil      fog_rest_fast.hlsl
//   dxc -nologo -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_reflect -Qstrip_debug -DKEEPS_VEIL   -Fo fog_rest_fast_keeps_veil.dxil   fog_rest_fast.hlsl
//   dxc -nologo -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_reflect -Qstrip_debug -DCARRIES_VEIL -Fo fog_rest_fast_carries_veil.dxil fog_rest_fast.hlsl
//   dxc -nologo -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_reflect -Qstrip_debug -DKEEPS_GLOW   -Fo fog_rest_fast_keeps_glow.dxil   fog_rest_fast.hlsl
//   dxc -nologo -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_reflect -Qstrip_debug -DCARRIES_GLOW -Fo fog_rest_fast_carries_glow.dxil fog_rest_fast.hlsl

cbuffer Each : register(b0)
{
    // Of the picture, and (for CARRIES) of the volume.
    uint2 size;
    uint2 wide;
    uint deep;
    // How many bytes behind the address each of the four buffers begins.
    uint eye_at;
    uint grid_at;
    uint scales_at;
    uint view_at;
};
ByteAddressBuffer eye : register(t0, space1);
ByteAddressBuffer grid : register(t1, space1);
ByteAddressBuffer scales : register(t2, space1);
ByteAddressBuffer view : register(t3, space1);
RWByteAddressBuffer kept : register(u0, space1);
RWByteAddressBuffer kept_of_the_volume : register(u1, space1);

static const uint CELLS = 0x1d0;
static const uint SLICE_OF_A_DISTANCE = 0x258;
static const uint DISTANCE_OF_A_SLICE = 0x404;
static const uint FARTHEST = 0x4b4;

static const uint LOOKS = 0;
static const uint MORE = 36;

struct Lens
{
    float4 b;
    float4 c;
    float d;
};

Lens looks()
{
    Lens of;
    of.b = asfloat(eye.Load4(eye_at + 16));
    of.c = asfloat(eye.Load4(eye_at + 32));
    of.d = asfloat(eye.Load(eye_at + 48));
    return of;
}

float3 ray_through(Lens of, float2 at)
{
    at = float2(2.0 * at.x - 1.0, 1.0 - 2.0 * at.y);
    float4 b = of.b;
    float4 c = of.c;
    return float3(b.x * at.x + b.y * at.y + b.z, b.w * at.x + c.x * at.y + c.y, c.z * at.x + c.w * at.y + of.d);
}

float2 cells_of(uint at, float2 most)
{
    float2 cells = asfloat(grid.Load2(grid_at + at));
    return all(cells >= 1.0) && all(cells <= most) ? cells : most;
}

void keeps_the_looks(uint at)
{
    Lens of = looks();
    kept.Store4(at + LOOKS, asuint(of.b));
    kept.Store4(at + LOOKS + 16, asuint(of.c));
    kept.Store(at + LOOKS + 32, asuint(of.d));
}

#if defined(KEEPS) || defined(CARRIES)

static const uint POINTS = 0x1b8;
static const uint BRIGHTENED_BY = 4;
static const uint AWAY_FROM_IT = 0xc0;

Texture2D<float> far_from : register(t0);
Texture2D<float> glass_from : register(t1);
RWTexture2D<unorm float4> veil_since : register(u0);
RWTexture2D<uint> light_since : register(u1);
RWTexture2D<unorm float4> veil : register(u2);
RWTexture2D<uint> light : register(u3);
RWTexture2D<unorm float4> veil_to_glass : register(u4);
RWTexture2D<uint> light_to_glass : register(u5);

// Interleaved 32-byte record per pixel:
//   +0..+15 (w0): (far, glass, veil_since, light_since)
//  +16..+31 (w1): (veil, light, veil_to_glass, light_to_glass)
uint pixel_at(uint2 at)
{
    return 32 * (at.y * size.x + at.x);
}

uint after_the_points()
{
    return 32 * size.x * size.y;
}

uint bits_of(float4 v)
{
    uint4 each = uint4(v * float4(1023.0, 1023.0, 1023.0, 3.0) + 0.5);
    return each.x | each.y << 10 | each.z << 20 | each.w << 30;
}

#if defined(KEEPS)

void keeps_the_rest()
{
    uint at = after_the_points();
    keeps_the_looks(at);
    kept.Store2(at + MORE, asuint(cells_of(POINTS, size)));
    kept.Store(at + MORE + 8, scales.Load(scales_at + BRIGHTENED_BY));
    kept.Store3(at + MORE + 12, view.Load3(view_at + AWAY_FROM_IT));
}

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    uint2 at = id.xy;
    if (any(at >= size))
        return;
    if (all(at == 0))
        keeps_the_rest();
    uint p = pixel_at(at);
    kept.Store4(p, uint4(asuint(far_from[at]), asuint(glass_from[at]), bits_of(veil_since[at]), light_since[at]));
    kept.Store4(p + 16, uint4(bits_of(veil[at]), light[at], bits_of(veil_to_glass[at]), light_to_glass[at]));
}

#else

static const float APART = 0.15;
static const float WELL_APART = 0.6;
static const float SKY = 1e5;
static const uint RINGS = 5;
static const int FARTHEST_OFF = 512;
static const uint LIMIT = 56;
static const float FAINTEST = 0.5 / 1023.0;
static const int2 AROUND[8] = { int2(1, 0), int2(-1, 0), int2(0, 1), int2(0, -1), int2(1, 1), int2(-1, -1), int2(1, -1), int2(-1, 1) };

groupshared float4 gs_seen[3];
groupshared float4 gs_gaze[3];
groupshared float4 gs_lens_b;
groupshared float4 gs_lens_c;
groupshared float gs_lens_d;
groupshared float2 gs_points;
groupshared float2 gs_points_then;
groupshared float gs_brighter;
groupshared float gs_limit;
groupshared float2 gs_vol_cells;
groupshared float gs_vol_farthest;
groupshared float2 gs_vol_into;

void init_group()
{
    gs_points = cells_of(POINTS, size);
    uint at = after_the_points();
    float3 moved = asfloat(kept.Load3(at + MORE + 12)) - asfloat(view.Load3(view_at + AWAY_FROM_IT));
    float4 b = asfloat(kept.Load4(at + LOOKS));
    float4 c = asfloat(kept.Load4(at + LOOKS + 16));
    float d = asfloat(kept.Load(at + LOOKS + 32));
    float3 across = float3(b.x, b.w, c.z);
    float3 up = float3(b.y, c.x, c.w);
    float3 ahead = float3(b.z, c.y, d);
    float3 row = cross(up, ahead);
    float one = dot(across, row);
    float per = 1.0 / (abs(one) > 1e-12 ? one : 1e-12);
    float3 x = per * row;
    float3 y = per * cross(ahead, across);
    float3 z = per * cross(across, up);
    float3 rows[3] = { 0.5 * (x + z), 0.5 * (z - y), z };
    [unroll] for (uint n = 0; n < 3; ++n) {
        gs_seen[n] = float4(rows[n], dot(rows[n], moved));
        gs_gaze[n] = float4(2.0 * across[n], -2.0 * up[n], ahead[n] - across[n] + up[n], moved[n]);
    }
    gs_points_then = clamp(asfloat(kept.Load2(at + MORE)), 1.0, float2(size));
    float then = asfloat(kept.Load(at + MORE + 8));
    float now = asfloat(scales.Load(scales_at + BRIGHTENED_BY));
    gs_brighter = then > 0.0 && now > 0.0 ? clamp(now / then, 0.25, 4.0) : 1.0;
    Lens cur = looks();
    gs_lens_b = cur.b;
    gs_lens_c = cur.c;
    gs_lens_d = cur.d;
    gs_limit = asfloat(eye.Load(eye_at + LIMIT));
    if (deep != 0) {
        uint vat = 8 * wide.x * wide.y * deep + MORE;
        gs_vol_cells = clamp(asfloat(kept_of_the_volume.Load2(vat)), 1.0, float2(wide));
        gs_vol_farthest = asfloat(kept_of_the_volume.Load(vat + 8));
        gs_vol_into = asfloat(kept_of_the_volume.Load2(vat + 12));
    }
}

Lens group_lens()
{
    Lens of;
    of.b = gs_lens_b;
    of.c = gs_lens_c;
    of.d = gs_lens_d;
    return of;
}

float3 in_the_title_s(Lens of, float2 at, float far, float moved)
{
    float4 spot = float4(far * ray_through(of, at), moved);
    float d = dot(gs_seen[2], spot);
    float2 on = float2(dot(gs_seen[0], spot), dot(gs_seen[1], spot)) / max(d, 1e-3);
    return float3(d > 1e-3 ? clamp(on, -1.0, 2.0) : at, d);
}

float as_long(Lens of, float2 at, float far)
{
    float3 spot = far * ray_through(of, at);
    float3 moved = float3(gs_gaze[0].w, gs_gaze[1].w, gs_gaze[2].w);
    return length(spot) / max(length(spot + moved), 1e-3);
}

float long_ago(Lens of, float2 at, float far)
{
    float3 spot = far * ray_through(of, at);
    float3 moved = float3(gs_gaze[0].w, gs_gaze[1].w, gs_gaze[2].w);
    return max(length(spot + moved), 1e-3);
}

float as_far_on(float2 on, float reach)
{
    float3 way = float3(on, 1.0);
    return reach / length(float3(dot(gs_gaze[0].xyz, way), dot(gs_gaze[1].xyz, way), dot(gs_gaze[2].xyz, way)));
}

float3 unpack_veil3(uint bits)
{
    return float3(bits & 1023, bits >> 10 & 1023, bits >> 20 & 1023);
}

float3 unpacked(uint packed_light)
{
    return float3(packed_light & 511, packed_light >> 9 & 511, packed_light >> 18 & 511) * asfloat(((packed_light >> 27) + 103) << 23);
}

uint packed(float3 v)
{
    v = clamp(v, 0.0, 65408.0);
    float top = max(max(max(asfloat(0x37800000), v.x), v.y), v.z);
    uint scale = (asuint(top) + 0x07804000) & 0x7f800000;
    uint3 bits = asuint(asfloat(scale) + v);
    return bits.z << 18 | ((scale << 4) + 0x10000000) | bits.y << 9 | (bits.x & 511);
}

float alike(float far, float wanted, float spread)
{
    bool same = (far >= SKY && wanted >= SKY) || (far <= 0.0 && wanted <= 0.0);
    return same ? 1.0 : wanted > 0.0 ? saturate(2.0 - 2.0 * abs(far - wanted) / (spread * wanted)) : 0.0;
}

bool is_alike(int2 at, uint guide_off, float wanted, float spread)
{
    bool there = all(at >= 0) && all(float2(at) < gs_points_then);
    return there && alike(asfloat(kept.Load(pixel_at(uint2(at)) + guide_off)), wanted, spread) > 0.0;
}

int first_alike(int2 from, int2 way, uint guide_off, float wanted, float spread, int start_before, int start_off)
{
    int before = start_before;
    int off = start_off;
    [loop] while (off <= FARTHEST_OFF && !is_alike(from + off * way, guide_off, wanted, spread)) {
        before = off;
        off *= 2;
    }
    [loop] for (uint turn = 0; turn < 5 && off <= FARTHEST_OFF && before + 1 < off; ++turn) {
        int half_way = (before + off) >> 1;
        if (is_alike(from + half_way * way, guide_off, wanted, spread))
            off = half_way;
        else
            before = half_way;
    }
    return off <= FARTHEST_OFF ? off : 0;
}

struct Next
{
    int2 at;
    float far;
};

float apart_by(float far, float wanted)
{
    return max(far, wanted) / min(far, wanted);
}

void looks_beside(inout Next next, int2 from, int2 way, float wanted)
{
    [loop] for (int off = 1; off <= FARTHEST_OFF; off *= 2) {
        int2 at = from + off * way;
        float far = all(at >= 0) && all(float2(at) < gs_points_then) ? asfloat(kept.Load(pixel_at(uint2(at)))) : 0.0;
        if (far > 0.0 && apart_by(far, wanted) < apart_by(next.far, wanted)) {
            next.at = at;
            next.far = far;
        }
    }
}

float4 veil_on_the_way(float2 on, float far)
{
    uint3 last = uint3(wide, deep) - 1;
    float slice = gs_vol_into.y * log2(saturate(far / gs_vol_farthest) * gs_vol_into.x + 1.0) * deep;
    float3 cell = clamp(float3(on * gs_vol_cells, slice) - 0.5, 0.0, float3(gs_vol_cells, deep) - 1.0);
    uint3 first = uint3(cell);
    float3 part = cell - first;
    float4 sum = 0.0;
    [unroll] for (uint n = 0; n < 8; ++n) {
        uint3 beside = uint3(n & 1, n >> 1 & 1, n >> 2);
        uint3 at = min(first + beside, last);
        float3 share = select(beside != 0, part, 1.0 - part);
        // Volume room interleaves (veil, glow) as uint2: stride = 8 bytes.
        uint bits = kept_of_the_volume.Load(8 * ((at.z * wide.y + at.y) * wide.x + at.x));
        if (bits >> 30 != 0)
            sum += share.x * share.y * share.z * float4(bits & 1023, bits >> 10 & 1023, bits >> 20 & 1023, 1023.0);
    }
    return sum.w > 0.01 ? float4(sum.xyz / sum.w, 1.0) : 0.0;
}

float3 left_as_far(float3 whole, float2 on, float far, float reach)
{
    float3 by_the_whole = pow(whole, far / reach);
    if (deep == 0)
        return by_the_whole;
    float end = min(far, gs_vol_farthest);
    float4 seen_there = veil_on_the_way(on, end);
    if (seen_there.w <= 0.0)
        return by_the_whole;
    float3 there = max(seen_there.xyz, FAINTEST);
    float3 goes_on = pow(there, far / end);
    return far > end && reach > far ? min(goes_on, there * pow(whole / there, (far - end) / (reach - end))) : goes_on;
}

void goes_only_as_far(inout float3 v, inout float3 l, float2 on, float span, float reach)
{
    float far = as_far_on(on, span);
    float3 whole = max(v / 1023.0, FAINTEST);
    float3 left = left_as_far(whole, on, far, reach);
    l *= select(whole < 0.999, (1.0 - left) / max(1.0 - whole, 0.001), (far / reach).xxx);
    v = 1023.0 * left;
}

struct Sum
{
    float3 veil[2];
    float3 light[2];
    float weight;
    float most;
    float nearer;
    uint heaviest_a[2];
    bool covered;
};

struct GlassSum
{
    float3 veil;
    float3 light;
    float weight;
    float most;
    float nearer;
    uint heaviest_a;
    bool covered;
};

void takes_far(inout Sum sum, int2 at, float weight)
{
    uint p = pixel_at(uint2(at));
    uint2 pair0 = kept.Load2(p + 8);
    uint2 pair1 = kept.Load2(p + 16);
    sum.veil[0] += weight * unpack_veil3(pair0.x);
    sum.light[0] += weight * unpacked(pair0.y);
    sum.veil[1] += weight * unpack_veil3(pair1.x);
    sum.light[1] += weight * unpacked(pair1.y);
    sum.weight += weight;
    if (weight > sum.most) {
        sum.most = weight;
        sum.heaviest_a[0] = pair0.x >> 30;
        sum.heaviest_a[1] = pair1.x >> 30;
    }
}

void takes_glass(inout GlassSum gsum, int2 at, float weight)
{
    uint2 pair2 = kept.Load2(pixel_at(uint2(at)) + 24);
    gsum.veil += weight * unpack_veil3(pair2.x);
    gsum.light += weight * unpacked(pair2.y);
    gsum.weight += weight;
    if (weight > gsum.most) {
        gsum.most = weight;
        gsum.heaviest_a = pair2.x >> 30;
    }
}

void adds_far(inout Sum sum, int2 at, float weight, float far_wanted, float spread)
{
    if (weight <= 0.0 || any(at < 0) || any(float2(at) >= gs_points_then))
        return;
    float far = asfloat(kept.Load(pixel_at(uint2(at))));
    weight *= alike(far, far_wanted, spread);
    if (weight > 0.0)
        takes_far(sum, at, weight);
}

void adds_glass(inout GlassSum gsum, int2 at, float weight, float glass_wanted, float spread)
{
    if (weight <= 0.0 || any(at < 0) || any(float2(at) >= gs_points_then))
        return;
    float g = asfloat(kept.Load(pixel_at(uint2(at)) + 4));
    weight *= alike(g, glass_wanted, spread);
    if (weight > 0.0)
        takes_glass(gsum, at, weight);
}

void adds_both(inout Sum sum, inout GlassSum gsum, int2 at, float weight, float far_wanted, bool fuse_glass)
{
    if (weight <= 0.0 || any(at < 0) || any(float2(at) >= gs_points_then))
        return;
    uint p = pixel_at(uint2(at));
    uint4 w0 = kept.Load4(p);
    float wf = weight * alike(asfloat(w0.x), far_wanted, APART);
    // When glass <= 0.0, alike(kept_glass, 0.0) is (kept_glass <= 0.0 ? 1.0 : 0.0).
    float wg = (fuse_glass && asfloat(w0.y) <= 0.0) ? weight : 0.0;
    if (wf <= 0.0 && wg <= 0.0)
        return;
    uint4 w1 = kept.Load4(p + 16);
    if (wf > 0.0) {
        sum.veil[0] += wf * unpack_veil3(w0.z);
        sum.light[0] += wf * unpacked(w0.w);
        sum.veil[1] += wf * unpack_veil3(w1.x);
        sum.light[1] += wf * unpacked(w1.y);
        sum.weight += wf;
        if (wf > sum.most) {
            sum.most = wf;
            sum.heaviest_a[0] = w0.z >> 30;
            sum.heaviest_a[1] = w1.x >> 30;
        }
    }
    if (wg > 0.0) {
        gsum.veil += wg * unpack_veil3(w1.z);
        gsum.light += wg * unpacked(w1.w);
        gsum.weight += wg;
        if (wg > gsum.most) {
            gsum.most = wg;
            gsum.heaviest_a = w1.z >> 30;
        }
    }
}

void reaches_far(inout Sum sum, int2 nearest, float far_wanted)
{
    [loop] for (uint look = 0; look < 2 && sum.weight <= 0.0; ++look) {
        float spread = look == 0 ? APART : WELL_APART;
        // RINGS = 5 already proved off = 1, 2, 4, 8, 16 non-alike for APART.
        int start_before = look == 0 ? 16 : 0;
        int start_off = look == 0 ? 32 : 1;
        [loop] for (uint n = 0; n < 8; ++n) {
            int off = first_alike(nearest, AROUND[n], 0, far_wanted, spread, start_before, start_off);
            if (off > 0)
                adds_far(sum, nearest + off * AROUND[n], 1.0 / float(off * off * dot(AROUND[n], AROUND[n])), far_wanted, spread);
        }
    }
}

void reaches_glass(inout GlassSum gsum, int2 nearest, float glass_wanted)
{
    [loop] for (uint look = 0; look < 2 && gsum.weight <= 0.0; ++look) {
        float spread = look == 0 ? APART : WELL_APART;
        int start_before = look == 0 ? 16 : 0;
        int start_off = look == 0 ? 32 : 1;
        [loop] for (uint n = 0; n < 8; ++n) {
            int off = first_alike(nearest, AROUND[n], 4, glass_wanted, spread, start_before, start_off);
            if (off > 0)
                adds_glass(gsum, nearest + off * AROUND[n], 1.0 / float(off * off * dot(AROUND[n], AROUND[n])), glass_wanted, spread);
        }
    }
}

void takes_the_next_far(inout Sum sum, float2 cell, float span, float far_wanted)
{
    int2 nearest = int2(cell + 0.5);
    Next next = { nearest, asfloat(kept.Load(pixel_at(uint2(nearest)))) };
    bool shorter = far_wanted > 0.0 && far_wanted < min(next.far, gs_limit);
    [loop] for (uint n = 0; n < 8 && shorter; ++n)
        looks_beside(next, nearest, AROUND[n], far_wanted);
    takes_far(sum, next.at, 1.0);
    if (shorter) {
        goes_only_as_far(sum.veil[0], sum.light[0], (cell + 0.5) / gs_points_then, span, min(next.far, gs_limit));
        sum.veil[1] = sum.veil[0];
        sum.light[1] = sum.light[0];
    }
}

float4 veil_out(float3 sum_veil, float weight, float nearer, bool covered, uint heaviest_a)
{
    float3 base = saturate(sum_veil / (1023.0 * weight));
    float3 v = nearer > 0.0 ? pow(base, nearer) : float3(1.0, 1.0, 1.0);
    return float4(floor(1023.0 * v + 0.5) / 1023.0, covered ? heaviest_a / 3.0 : 0.0);
}

uint light_out(float3 sum_light, float weight, float nearer)
{
    return packed(gs_brighter * sum_light * nearer / weight);
}

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID, uint gidx : SV_GroupIndex)
{
    if (gidx == 0)
        init_group();
    GroupMemoryBarrierWithGroupSync();

    uint2 pixel = id.xy;
    if (any(float2(pixel) >= gs_points))
        return;

    Lens cur = group_lens();
    float2 at = (float2(pixel) + 0.5) / gs_points;
    float far = far_from[pixel];
    float glass = glass_from[pixel];
    bool fuse_glass = glass <= 0.0;

    float3 from = in_the_title_s(cur, at, far, 1.0);
    float far_wanted = far > 0.0 ? max(from.z, 1e-3) : 0.0;
    float2 cell = clamp(from.xy * gs_points_then - 0.5, 0.0, gs_points_then - 1.0);
    int2 first = int2(cell);
    float2 part = cell - first;

    Sum sum = (Sum)0;
    GlassSum gsum = (GlassSum)0;
    adds_both(sum, gsum, first, (1.0 - part.x) * (1.0 - part.y), far_wanted, fuse_glass);
    adds_both(sum, gsum, first + int2(1, 0), part.x * (1.0 - part.y), far_wanted, fuse_glass);
    adds_both(sum, gsum, first + int2(0, 1), (1.0 - part.x) * part.y, far_wanted, fuse_glass);
    adds_both(sum, gsum, first + int2(1, 1), part.x * part.y, far_wanted, fuse_glass);

    sum.covered = sum.weight >= 0.01;
    int2 nearest = int2(cell + 0.5);
    [loop] for (uint ring = 0; ring < RINGS && sum.weight < 0.01; ++ring) {
        [loop] for (uint n = 0; n < 8; ++n)
            adds_far(sum, nearest + (AROUND[n] << ring), 1.0, far_wanted, APART);
    }
    reaches_far(sum, nearest, far_wanted);
    if (sum.weight <= 0.0)
        takes_the_next_far(sum, cell, long_ago(cur, at, far), far_wanted);
    sum.nearer = as_long(cur, at, far);

    veil_since[pixel] = veil_out(sum.veil[0], sum.weight, sum.nearer, sum.covered, sum.heaviest_a[0]);
    light_since[pixel] = light_out(sum.light[0], sum.weight, sum.nearer);
    veil[pixel] = veil_out(sum.veil[1], sum.weight, sum.nearer, sum.covered, sum.heaviest_a[1]);
    light[pixel] = light_out(sum.light[1], sum.weight, sum.nearer);

    if (fuse_glass) {
        gsum.covered = gsum.weight >= 0.01;
        [loop] for (uint ring = 0; ring < RINGS && gsum.weight < 0.01; ++ring) {
            [loop] for (uint n = 0; n < 8; ++n)
                adds_glass(gsum, nearest + (AROUND[n] << ring), 1.0, 0.0, APART);
        }
        reaches_glass(gsum, nearest, 0.0);
        if (gsum.weight <= 0.0)
            takes_glass(gsum, nearest, 1.0);
        gsum.nearer = sum.nearer;
    } else {
        float3 gfrom = in_the_title_s(cur, at, glass, 1.0);
        float glass_wanted = max(gfrom.z, 1e-3);
        float2 gcell = clamp(gfrom.xy * gs_points_then - 0.5, 0.0, gs_points_then - 1.0);
        int2 gfirst = int2(gcell);
        float2 gpart = gcell - gfirst;
        adds_glass(gsum, gfirst, (1.0 - gpart.x) * (1.0 - gpart.y), glass_wanted, APART);
        adds_glass(gsum, gfirst + int2(1, 0), gpart.x * (1.0 - gpart.y), glass_wanted, APART);
        adds_glass(gsum, gfirst + int2(0, 1), (1.0 - gpart.x) * gpart.y, glass_wanted, APART);
        adds_glass(gsum, gfirst + int2(1, 1), gpart.x * gpart.y, glass_wanted, APART);
        gsum.covered = gsum.weight >= 0.01;
        int2 gnearest = int2(gcell + 0.5);
        [loop] for (uint ring = 0; ring < RINGS && gsum.weight < 0.01; ++ring) {
            [loop] for (uint n = 0; n < 8; ++n)
                adds_glass(gsum, gnearest + (AROUND[n] << ring), 1.0, glass_wanted, APART);
        }
        reaches_glass(gsum, gnearest, glass_wanted);
        if (gsum.weight <= 0.0)
            takes_glass(gsum, gnearest, 1.0);
        gsum.nearer = as_long(cur, at, glass);
    }

    veil_to_glass[pixel] = veil_out(gsum.veil, gsum.weight, gsum.nearer, gsum.covered, gsum.heaviest_a);
    light_to_glass[pixel] = light_out(gsum.light, gsum.weight, gsum.nearer);
}

#endif

#else

// Interleaved uint2 per froxel cell: +0 = veil, +4 = glow.
uint cell_at(uint3 at, uint3 whole)
{
    return 8 * ((at.z * whole.y + at.y) * whole.x + at.x);
}

uint after_the_cells(uint3 whole)
{
    return 8 * whole.x * whole.y * whole.z;
}

struct Slices
{
    float2 cells;
    float farthest;
    float2 into;
};

Slices sliced(uint2 xy)
{
    Slices of;
    of.cells = cells_of(CELLS, xy);
    of.farthest = asfloat(grid.Load(grid_at + FARTHEST));
    of.into = asfloat(grid.Load2(grid_at + SLICE_OF_A_DISTANCE));
    return of;
}

#if defined(KEEPS_VEIL) || defined(CARRIES_VEIL)

typedef float4 Texel;
RWTexture3D<unorm float4> volume : register(u0);

uint bits_at(uint3 at, uint3 whole)
{
    return cell_at(at, whole);
}

uint bits_of(Texel of)
{
    uint4 each = uint4(of * float4(1023.0, 1023.0, 1023.0, 3.0) + 0.5);
    return each.x | each.y << 10 | each.z << 20 | each.w << 30;
}

Texel value_of(uint bits)
{
    return float4(bits & 1023, bits >> 10 & 1023, bits >> 20 & 1023, bits >> 30) / float4(1023.0, 1023.0, 1023.0, 3.0);
}

Texel rounded(Texel of, bool found)
{
    of.a = found;
    return value_of(bits_of(of));
}

#else

typedef float3 Texel;
RWTexture3D<float3> volume : register(u0);

uint bits_at(uint3 at, uint3 whole)
{
    return cell_at(at, whole) + 4;
}

uint bits_of(Texel of)
{
    uint3 each = f32tof16(of);
    return (each.x >> 4 & 0x7ff) | (each.y >> 4 & 0x7ff) << 11 | (each.z >> 5 & 0x3ff) << 22;
}

Texel value_of(uint bits)
{
    return f16tof32(uint3((bits & 0x7ff) << 4, (bits >> 11 & 0x7ff) << 4, bits >> 22 << 5));
}

Texel rounded(Texel of, bool found)
{
    uint3 each = f32tof16(clamp(of, 0.0, 64000.0)) + uint3(8, 8, 16);
    return f16tof32(uint3(each.xy & 0x7ff0, each.z & 0x7fe0));
}

#endif

#if defined(KEEPS_VEIL) || defined(KEEPS_GLOW)

void keeps_the_rest(uint3 whole)
{
    uint at = after_the_cells(whole);
    Slices of = sliced(whole.xy);
    keeps_the_looks(at);
    kept.Store2(at + MORE, asuint(of.cells));
    kept.Store3(at + MORE + 8, asuint(float3(of.farthest, of.into)));
}

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    uint3 whole;
    volume.GetDimensions(whole.x, whole.y, whole.z);
    if (all(id == 0))
        keeps_the_rest(whole);
    if (all(id < whole))
        kept.Store(bits_at(id, whole), bits_of(volume[id]));
}

#else

groupshared uint3 gs_whole;
groupshared float2 gs_now_cells;
groupshared float2 gs_then_cells;
groupshared float gs_then_farthest;
groupshared float2 gs_then_into;
groupshared float4 gs_seen[3];
groupshared float4 gs_lens_b;
groupshared float4 gs_lens_c;
groupshared float gs_lens_d;
groupshared float gs_far;

void init_vol_group(uint slice_z)
{
    uint3 w;
    volume.GetDimensions(w.x, w.y, w.z);
    gs_whole = w;
    Slices now = sliced(w.xy);
    gs_now_cells = now.cells;
    uint at = after_the_cells(w);
    float4 b = asfloat(kept.Load4(at + LOOKS));
    float4 c = asfloat(kept.Load4(at + LOOKS + 16));
    float d = asfloat(kept.Load(at + LOOKS + 32));
    float3 across = float3(b.x, b.w, c.z);
    float3 up = float3(b.y, c.x, c.w);
    float3 ahead = float3(b.z, c.y, d);
    float3 row = cross(up, ahead);
    float one = dot(across, row);
    float per = 1.0 / (abs(one) > 1e-12 ? one : 1e-12);
    float3 x = per * row;
    float3 y = per * cross(ahead, across);
    float3 z = per * cross(across, up);
    float3 rows[3] = { 0.5 * (x + z), 0.5 * (z - y), z };
    [unroll] for (uint n = 0; n < 3; ++n)
        gs_seen[n] = float4(rows[n], 0.0);
    float3 distances = asfloat(kept.Load3(at + MORE + 8));
    gs_then_cells = clamp(asfloat(kept.Load2(at + MORE)), 1.0, float2(w.xy));
    gs_then_farthest = distances.x;
    gs_then_into = distances.yz;
    Lens cur = looks();
    gs_lens_b = cur.b;
    gs_lens_c = cur.c;
    gs_lens_d = cur.d;
    float2 out_of = asfloat(grid.Load2(grid_at + DISTANCE_OF_A_SLICE));
    gs_far = now.farthest * out_of.y * (exp2((slice_z + 0.5) / w.z * out_of.x) - 1.0);
}

float3 vol_in_the_title_s(Lens of, float2 at, float far)
{
    float4 spot = float4(far * ray_through(of, at), 0.0);
    float d = dot(gs_seen[2], spot);
    float2 on = float2(dot(gs_seen[0], spot), dot(gs_seen[1], spot)) / max(d, 1e-3);
    return float3(d > 1e-3 ? clamp(on, -1.0, 2.0) : at, d);
}

uint3 last_filled(uint3 at, uint3 whole)
{
    uint low = 0;
    uint high = at.z;
    [loop] for (uint turn = 0; turn < 8 && low + 1 < high; ++turn) {
        uint half_way = (low + high) >> 1;
        if (kept.Load(cell_at(uint3(at.xy, half_way), whole)) >> 30 != 0)
            low = half_way;
        else
            high = half_way;
    }
    return uint3(at.xy, low);
}

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID, uint gidx : SV_GroupIndex)
{
    if (gidx == 0)
        init_vol_group(id.z);
    GroupMemoryBarrierWithGroupSync();

    uint3 whole = gs_whole;
    if (any(id >= whole))
        return;

    Lens cur;
    cur.b = gs_lens_b;
    cur.c = gs_lens_c;
    cur.d = gs_lens_d;

    float3 from = vol_in_the_title_s(cur, (float2(id.xy) + 0.5) / gs_now_cells, gs_far);
    float slice = gs_then_into.y * log2(saturate(from.z / gs_then_farthest) * gs_then_into.x + 1.0) * whole.z;
    float3 cell = clamp(float3(from.xy * gs_then_cells, slice) - 0.5, 0.0, float3(gs_then_cells, whole.z) - 1.0);
    uint3 first = uint3(cell);
    float3 part = cell - first;
    Texel sum = 0.0;
    float weight = 0.0;
    [unroll] for (uint n = 0; n < 8; ++n) {
        uint3 on = uint3(n & 1, n >> 1 & 1, n >> 2);
        uint3 at = min(first + on, whole - 1);
        float3 each = select(on != 0, part, 1.0 - part);
#if defined(CARRIES_VEIL)
        uint bits = kept.Load(cell_at(at, whole));
        if (bits >> 30 != 0) {
            float of_it = each.x * each.y * each.z;
            sum += of_it * value_of(bits);
            weight += of_it;
        }
#else
        uint2 vg = kept.Load2(cell_at(at, whole));
        if (vg.x >> 30 != 0) {
            float of_it = each.x * each.y * each.z;
            sum += of_it * value_of(vg.y);
            weight += of_it;
        }
#endif
    }
    if (weight < 0.01) {
        sum = value_of(kept.Load(bits_at(last_filled(uint3(cell + 0.5), whole), whole)));
        volume[id] = rounded(sum, false);
        return;
    }
    volume[id] = rounded(sum / weight, weight > 0.5);
}

#endif

#endif
