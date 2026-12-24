// xiaohu-dxc: -Gis
// 3084ebdc38f9b9ec, pixel: alpha-tested sun shadow cascade pixel shader (SM 6.6).
// Paired with mesh shader ff2afa5e9a460ff0 (CascadeShadows).
//
// Written directly from the console PS_CascadeShadows_texture program (49 RDNA instructions):
//   - Exact binding interface (user data b0 space0 20 dwords, t252/t253 space1, SM 6.6 heaps)
//   - Exact 3-element / 3-vector input signature (SV_Position, TEXCOORD0.xy, COLOR0.xyzw), 0 outputs
//   - Eliminates redundant post-discard quad-liveness emulation (isHelperLane + 4x QuadReadLaneAt + 2x Discard)
//     because texture sampling occurs before the sole discard and no code runs after it
//   - Compiled with -Gis so (legacy_mul(col0.w, alphaScale) * 2.0f) cannot be reassociated to overflow on FLT_MAX
//   - Uses branchless FP-pipe legacy_mul (bit-exact across all 2^32 x 2^32 IEEE-754 inputs)
//   - Uses SHIFT_MAX unsigned wrap guard and eliminates redundant UMin clamps

#include "view_heap_layout.hlsli"
#include "host_forms.hlsli"

cbuffer UserData : register(b0, space0)
{
    uint4 ud[5];
};

ByteAddressBuffer table_lists : register(t252, space1);
ByteAddressBuffer view_shifts : register(t253, space1);

static const uint MAX_BYTE = 2147483584u;

uint table_entry(uint tableBase, uint byteOff)
{
    return table_lists.Load(((tableBase + byteOff) >> 5u) << 2u);
}

struct RawView
{
    uint slot;
    uint shift;
};

RawView make_raw(uint e)
{
    RawView r;
    bool placed = (e >> 31u) != 0u;
    r.slot = XIAOHU_ONE_SLOT(min(select(placed, HEAP_VIEW_SLOT, e), NULL_SLOT));
    uint loadedShift = view_shifts.Load(min(select(placed, 0u, e), 2097151u) << 2u);
    r.shift = select(placed, (e << 4u) | ((e >> 26u) & 12u), loadedShift);
    return r;
}

uint raw_u1(RawView r, uint off)
{
    uint b = max(off + r.shift, off);
    ByteAddressBuffer buf = ResourceDescriptorHeap[r.slot];
    return buf.Load(min(b, MAX_BYTE));
}

float legacy_mul(float a, float b)
{
    return select(min(abs(a), abs(b)) < asfloat(0x00800000u), 0.0f, a * b);
}

struct PSInput
{
    float4 pos  : SV_Position;
    float2 tc0  : TEXCOORD0;
    float4 col0 : COLOR0;
};

void main(PSInput pin)
{
    uint udShift = XIAOHU_HOST_ZERO(ud[4].y);
    uint4 ud2 = ud[2u + udShift];
    uint4 ud3 = ud[3u + udShift];
    uint t0Base = ud2.x;
    uint t1Base = ud2.y;
    uint texIdxOff = ud3.z;

    RawView texIdxBuf     = make_raw(table_entry(t0Base, 0x0740u));
    RawView alphaScaleBuf = make_raw(table_entry(t1Base, 0x0020u));
    RawView alphaRefBuf   = make_raw(table_entry(t0Base, 0x0400u));

    uint  texSlot    = raw_u1(texIdxBuf, texIdxOff) & 0x07ffffffu;
    float alphaScale = asfloat(raw_u1(alphaScaleBuf, 0u));
    float alphaRef   = asfloat(raw_u1(alphaRefBuf, 0x10u));

    Texture2D<float4> alphaTex = ResourceDescriptorHeap[XIAOHU_ONE_SLOT(min(texSlot, TITLE_LIMIT))];
    SamplerState      smp67    = SamplerDescriptorHeap[67];
    float texAlpha = alphaTex.Sample(smp67, pin.tc0).a;

    float scaled = legacy_mul(pin.col0.w, alphaScale) * 2.0f;
    float alpha  = legacy_mul(scaled, texAlpha);

    if (alphaRef > alpha)
    {
        discard;
    }
}
