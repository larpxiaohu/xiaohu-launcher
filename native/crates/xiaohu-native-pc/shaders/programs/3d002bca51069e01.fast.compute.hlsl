// Fast native HLSL compute stand-in for `3d002bca51069e01` (`CS_AlphaTransmissionBlurGaussianX`, `render/alpha_blur.rs`).
//
// Separable 13-tap Karis-weighted horizontal Gaussian blur over an 8x8 tile (5 mips per frame).
// The translated pack program (`3d002bca51069e01.3.0.dxil`, 745 lines of LLVM IR) uses 5 barriers,
// 64-bit integer shifts indexing an unaligned `@code` weight table, and packs/unpacks fp16 LDS on
// every 3-tap iteration (30 f16->f32 + 14 f32->f16 conversions per pixel).
// This native rewrite uses clean fp32 LDS (`float4[8][20]`), 1 barrier, compile-time weights from
// the pack's `@code` table, and zero fp16 conversions or 64-bit integer math.
//
// Bindings (matching `render.pack` USUAL `3d002bca51069e01` root signature):
//   b0, space0   : UserData (8 dwords: ud[1].y = table 1, ud[1].z = mip_index, ud[1].w = raw_shifts)
//   b128, space1 : Params   (table 1, entry 3: p[3].z = use_karis)
//   t128, space1 : exp_buf  (table 0, entry 38; ByteAddressBuffer, shift bits 0..1)
//   t0, space2   : mip_dims (table 1, entry 0;  ByteAddressBuffer, shift bits 30..31, stride 32 B)
//   t1, space2   : t_src    (table 1, entry 1;  Texture2D<float4>)
//   t2, space2   : t_karis  (table 0, entry 159; Texture2D<float4>)
//   u0, space2   : u_dst    (table 1, entry 2;  RWTexture2D<float4>)
//
// Made with: dxc -nologo -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_reflect -Qstrip_debug -Fo 3d002bca51069e01.fast.dxil 3d002bca51069e01.fast.compute.hlsl

cbuffer UserData : register(b0, space0)
{
    uint4 ud[2];
};

cbuffer Params : register(b128, space1)
{
    uint4 p[4];
};

ByteAddressBuffer   exp_buf  : register(t128, space1);
ByteAddressBuffer   mip_dims : register(t0, space2);
Texture2D<float4>   t_src    : register(t1, space2);
Texture2D<float4>   t_karis  : register(t2, space2);
RWTexture2D<float4> u_dst    : register(u0, space2);

groupshared float4 g_tile[8][20];

static const float3 LUMA = float3(0.2125f, 0.7154f, 0.0721f);
static const float  EPS  = 0.00010001659393310547f; // exact fp16 1678 from pack DXIL

// Exact Gaussian kernel weights decoded from `3d002bca51069e01` `@code` / center fp16 12759.
static const float W0 = 0.1824951171875f;
static const float W1 = 0.1644287109375f;
static const float W2 = 0.1201171875f;
static const float W3 = 0.0711669921875f;
static const float W4 = 0.034210205078125f;
static const float W5 = 0.013336181640625f;
static const float W6 = 0.00421905517578125f;

inline float4 load_weighted(int2 coord, int2 max_coord, float exp_in, float exp_out, float karis_scale)
{
    const int2 cxy = clamp(coord, int2(0, 0), max_coord);
    const float3 c = t_src.Load(int3(cxy, 0)).rgb * exp_in;
    // Ordered non-zero check (`c > 0 || c < 0`) rejects zero and all-NaN pixels identically to the pack's
    // `fcmp olt || fcmp ogt`. Gate both `cw` and `w` on `nz` and non-NaN (including partial-channel NaN
    // such as `(NaN, 1, 0)` where `nz` is true but `dot(c, LUMA)` -> `w` is NaN) so a stray NaN texel
    // never enters `g_tile` or spreads into a 13x13 block across the separable X + Y blur.
    const bool   nz = any(c > 0.0f) || any(c < 0.0f);
    const float  w  = 1.0f / (dot(c, LUMA) * karis_scale + 1.0f);
    if (!nz || any(isnan(c)) || isnan(w))
    {
        return float4(0.0f, 0.0f, 0.0f, 0.0f);
    }
    // Console `v_mul_legacy_f32` (`0 * x = 0` and `x * 0 = 0` even when the other operand is Inf).
    const float3 cw = (w == 0.0f) ? float3(0.0f, 0.0f, 0.0f) : float3(
        c.x == 0.0f ? 0.0f : c.x * w,
        c.y == 0.0f ? 0.0f : c.y * w,
        c.z == 0.0f ? 0.0f : c.z * w);
    return float4(cw * exp_out, w);
}

[numthreads(8, 8, 1)]
void main(uint3 gid : SV_GroupID, uint3 gtid : SV_GroupThreadID)
{
    const uint mip_index  = ud[1].z;
    const uint raw_shifts = ud[1].w;

    const uint dims_shift = (raw_shifts >> 28u) & 12u;
    const uint exp_shift  = (raw_shifts << 2u) & 12u;

    const uint2 dims = mip_dims.Load2((mip_index << 5u) + dims_shift);
    const float2 exp_pair = asfloat(exp_buf.Load2(exp_shift));
    const float exp_in  = exp_pair.x;
    const float exp_out = exp_pair.y;
    const float karis_scale = (p[3].z != 0u) ? t_karis.Load(int3(0, 0, 0)).x : 0.0f;

    const int2 max_coord = max(int2(dims) - 1, int2(0, 0));
    const int  base_x    = int(gid.x * 8u) - 6;
    const int  y         = int(gid.y * 8u + gtid.y);

    g_tile[gtid.y][gtid.x]       = load_weighted(int2(base_x + int(gtid.x),       y), max_coord, exp_in, exp_out, karis_scale);
    g_tile[gtid.y][gtid.x + 8u]  = load_weighted(int2(base_x + int(gtid.x) + 8,   y), max_coord, exp_in, exp_out, karis_scale);
    if (gtid.x < 4u)
    {
        g_tile[gtid.y][gtid.x + 16u] = load_weighted(int2(base_x + int(gtid.x) + 16, y), max_coord, exp_in, exp_out, karis_scale);
    }

    GroupMemoryBarrierWithGroupSync();

    const uint2 px = gid.xy * 8u + gtid.xy;
    if (px.x >= dims.x || px.y >= dims.y)
    {
        return;
    }

    const uint cx = gtid.x + 6u;
    float4 acc = W0 * g_tile[gtid.y][cx];
    acc += W1 * (g_tile[gtid.y][cx - 1u] + g_tile[gtid.y][cx + 1u]);
    acc += W2 * (g_tile[gtid.y][cx - 2u] + g_tile[gtid.y][cx + 2u]);
    acc += W3 * (g_tile[gtid.y][cx - 3u] + g_tile[gtid.y][cx + 3u]);
    acc += W4 * (g_tile[gtid.y][cx - 4u] + g_tile[gtid.y][cx + 4u]);
    acc += W5 * (g_tile[gtid.y][cx - 5u] + g_tile[gtid.y][cx + 5u]);
    acc += W6 * (g_tile[gtid.y][cx - 6u] + g_tile[gtid.y][cx + 6u]);

    const float inv_w = 1.0f / max(acc.w, EPS);
    u_dst[px] = float4(acc.rgb * inv_w, 1.0f);
}
