// Fast native HLSL compute stand-in for `f753697c1c03772b` (`CS_AlphaTransmissionBlurGaussianY`, `render/alpha_blur.rs`).
//
// Separable 13-tap Karis-weighted vertical Gaussian blur over an 8x8 tile (5 mips per frame).
// Exact vertical counterpart of `3d002bca51069e01.fast.compute.hlsl`: replaces 5 barriers, 64-bit
// shifts, unaligned `@code` weight reads, and 44 fp16 pack/unpacks per pixel with clean fp32 LDS
// (`float4[20][8]`, zero bank conflicts for horizontal lanes), 1 barrier, and compile-time weights.
//
// Bindings (matching `render.pack` USUAL `f753697c1c03772b` root signature):
//   b0, space0   : UserData (8 dwords: ud[1].y = table 1, ud[1].z = mip_index, ud[1].w = raw_shifts)
//   b128, space1 : Params   (table 1, entry 3: p[3].z = use_karis)
//   t128, space1 : exp_buf  (table 0, entry 38; ByteAddressBuffer, shift bits 0..1)
//   t0, space2   : mip_dims (table 1, entry 0;  ByteAddressBuffer, shift bits 30..31, stride 32 B)
//   t1, space2   : t_src    (table 1, entry 1;  Texture2D<float4>)
//   t2, space2   : t_karis  (table 0, entry 159; Texture2D<float4>)
//   u0, space2   : u_dst    (table 1, entry 2;  RWTexture2D<float4>)
//
// Made with: dxc -nologo -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_reflect -Qstrip_debug -Fo f753697c1c03772b.fast.dxil f753697c1c03772b.fast.compute.hlsl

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

groupshared float4 g_tile[20][8];

static const float3 LUMA = float3(0.2125f, 0.7154f, 0.0721f);
static const float  EPS  = 0.00010001659393310547f; // exact fp16 1678 from pack DXIL

// Exact Gaussian kernel weights decoded from `f753697c1c03772b` `@code` / center fp16 12759.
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
    const int  x         = int(gid.x * 8u + gtid.x);
    const int  base_y    = int(gid.y * 8u) - 6;

    g_tile[gtid.y][gtid.x]       = load_weighted(int2(x, base_y + int(gtid.y)),       max_coord, exp_in, exp_out, karis_scale);
    g_tile[gtid.y + 8u][gtid.x]  = load_weighted(int2(x, base_y + int(gtid.y) + 8),   max_coord, exp_in, exp_out, karis_scale);
    if (gtid.y < 4u)
    {
        g_tile[gtid.y + 16u][gtid.x] = load_weighted(int2(x, base_y + int(gtid.y) + 16), max_coord, exp_in, exp_out, karis_scale);
    }

    GroupMemoryBarrierWithGroupSync();

    const uint2 px = gid.xy * 8u + gtid.xy;
    if (px.x >= dims.x || px.y >= dims.y)
    {
        return;
    }

    const uint cy = gtid.y + 6u;
    float4 acc = W0 * g_tile[cy][gtid.x];
    acc += W1 * (g_tile[cy - 1u][gtid.x] + g_tile[cy + 1u][gtid.x]);
    acc += W2 * (g_tile[cy - 2u][gtid.x] + g_tile[cy + 2u][gtid.x]);
    acc += W3 * (g_tile[cy - 3u][gtid.x] + g_tile[cy + 3u][gtid.x]);
    acc += W4 * (g_tile[cy - 4u][gtid.x] + g_tile[cy + 4u][gtid.x]);
    acc += W5 * (g_tile[cy - 5u][gtid.x] + g_tile[cy + 5u][gtid.x]);
    acc += W6 * (g_tile[cy - 6u][gtid.x] + g_tile[cy + 6u][gtid.x]);

    const float inv_w = 1.0f / max(acc.w, EPS);
    u_dst[px] = float4(acc.rgb * inv_w, 1.0f);
}
