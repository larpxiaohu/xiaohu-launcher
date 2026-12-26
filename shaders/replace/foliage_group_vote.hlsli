#ifndef XIAOHU_FOLIAGE_GROUP_VOTE_INCLUDED
#define XIAOHU_FOLIAGE_GROUP_VOTE_INCLUDED

// How far the wind can move a plant's vertex, and whether it can still come into the picture then.
// Included behind the helpers of a foliage mesh program (RawView, raw_*, get_rig_byte).
//
// `eval_cantilever_disp` for one level: with s = slope * sway and d = displacement * sway, d / s is
// rho = len * t * (c0 + c1 t^2) / (d0 + d1 t^2), at most 0.525 * len * t for its eight curves and t up
// to 1. Its result is, for each of the two axes, (rho (q - 1) C - d A) / q with q = sqrt(1 + s^2); C
// is the cross product of the axes, so the two parts stand at right angles and their length is at
// most sqrt(2) * rho * max(|A|, |C|), however strong the wind. A level above has turned the frame:
// its three columns have length 1 but need not be at right angles, so |A|^2 grows up to three times.
static const float VOTE_REACH = 1.53f; // 2 sqrt(2) 0.525 = 1.485, and some for rounding

float vote_level(float len, float t, float3 axA, float3 axB, bool first)
{
    float a = max(dot(axA, axA), dot(axB, axB)) * (first ? 1.0f : 3.0f);
    // Not a number, or past the curves' end: no limit is known.
    return (abs(t) <= 1.0f && a < 1e6f) ? VOTE_REACH * max(len, EPS_SMALL) * abs(t) * max(sqrt(a), a) : 1e30f;
}

/// The furthest `eval_foliage_displacement` can move a vertex in the plant's own space, the flutter of
/// the leaf aside: its own level and those it hangs on, or the trunk alone, which far plants blend to.
float vote_sway(RawView rig, uint rigIdx, float3 localPos)
{
    uint rigBytes;
    ByteAddressBuffer rigB = ResourceDescriptorHeap[XIAOHU_SIZE_SLOT(rig.slot)];
    rigB.GetDimensions(rigBytes);
    uint rootOff = ((max(rigBytes, rig.shift) - rig.shift) / 80u - 1u) * 80u;
    float trunk = vote_level(f16tof32(raw_u1(rig, rootOff) >> 16u), 1.0f, raw_f3(rig, rootOff + 32u), raw_f3(rig, rootOff + 44u), true);

    uint own = rigIdx * 80u;
    uint4 head = raw_u4(rig, own);
    uint levels = head.x & 0xffu;
    if (levels > 8u)
    {
        return 1e30f;
    }
    float path = 0.0f, len = 0.0f;
    float3 axA = 0.0f, axB = 0.0f;
    [loop]
    for (uint i = 0u; i < levels; ++i)
    {
        uint at = get_rig_byte(head.yz, i) * 80u;
        uint4 level = raw_u4(rig, at);
        if (i != 0u)
        {
            path += vote_level(len, f16tof32(level.w & 0xffffu), axA, axB, i == 1u);
        }
        len = f16tof32(level.x >> 16u);
        axA = raw_f3(rig, at + 32u);
        axB = raw_f3(rig, at + 44u);
    }
    if (levels != 0u)
    {
        path += vote_level(len, f16tof32(head.w & 0xffffu), axA, axB, levels == 1u);
    }
    float t = saturate(dot(localPos - raw_f3(rig, own + 56u), raw_f3(rig, own + 68u)));
    path += vote_level(f16tof32(head.x >> 16u), min(t + 0.001f, 1.0f), raw_f3(rig, own + 32u), raw_f3(rig, own + 44u), levels == 0u);
    return max(path, trunk);
}

/// The leaf's flutter along its normal and tangents (each at most 1 long), from noise of -1 to 1.
float vote_flutter(CbvView material, float amp)
{
    float4 a = abs(cbv_f4(material, 0x60u));
    float2 b = abs(cbv_f4(material, 0x70u).xy);
    return 0.0101f * abs(amp) * (max(a.x, a.y) + max(a.z, a.w) + max(b.x, b.y));
}

/// The sides of the picture (bit 0 left, 1 right, 2 lower, 3 upper) this vertex lies past, wherever
/// within `sway` of its place (in the plant's space, whose axes are `ax`, `ay`, `az`) the wind puts it.
/// A comparison with something that is no number is false: such a vertex keeps its group.
uint vote_past(float3 at, float sway, float3 ax, float3 ay, float3 az, float4 vp0, float4 vp1, float4 vp2, float4 vp3)
{
    float4 clip = vp0 * at.x + (vp1 * at.y + (vp2 * at.z + vp3));
    // Some for rounding: the sums are made in another order here.
    float give = 0.004f * (abs(clip.x) + abs(clip.y) + abs(clip.w)) + 1e-3f;
    uint past = 0u;
    [unroll]
    for (uint i = 0u; i < 4u; ++i)
    {
        // Inside is where dot(side, clip) is not negative.
        float3 side = float3(i < 2u ? 1.0f - 2.0f * float(i) : 0.0f, i < 2u ? 0.0f : 5.0f - 2.0f * float(i), 1.0f);
        float3 n = float3(dot(side, vp0.xyw), dot(side, vp1.xyw), dot(side, vp2.xyw));
        float reach = length(float3(dot(n, ax), dot(n, ay), dot(n, az))) * sway * 1.001f;
        past |= (dot(side, clip.xyw) + reach + give < 0.0f) ? (1u << i) : 0u;
    }
    return past;
}

#endif
