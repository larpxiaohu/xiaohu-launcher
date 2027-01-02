// Single-pass 16x16 fused reach scan for both lamp shadow-mask programs (`render/lamp_squares.rs`, `XIAOHU_NATIVE_PC_LAMP_SQUARES_FAST=1`).
//
// Computes the indirect dispatch bounds `(max_x, max_y, 1)` for BOTH `CS_GenerateShadowMasks_HairOnly` (`at + 0`) and
// `CS_GenerateShadowMasks_Checkerboard_NoHair` (`at + 16`) in one dispatch of `[16, 16, 1]` groups (8x fewer threadgroups than running two
// `[8, 8, 1]` scans), skips the `kinds` texture load on tiles without a lamp, reduces per-wave maxima in `groupshared` so at most one atomic
// pair per 256 tiles hits global memory, and clears the 32-byte slot half a round ahead (`clears`).
//
// Made with: dxc -nologo -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_reflect -Qstrip_debug -Fo lamp_squares_fast.dxil lamp_squares_fast.hlsl
#define RS \
    "RootConstants(num32BitConstants=4, b0)," \
    "DescriptorTable(SRV(t0, flags=DESCRIPTORS_VOLATILE | DATA_VOLATILE))," \
    "DescriptorTable(SRV(t1, flags=DESCRIPTORS_VOLATILE | DATA_VOLATILE))," \
    "UAV(u0)"

cbuffer Each : register(b0)
{
    uint2 groups;
    // Byte offset of this run's 32-byte indirect args: [0..12) = HairOnly, [16..28) = NoHair.
    uint at;
    // Byte offset of the 32-byte slot half a round ahead to clear to 0.
    uint clears;
};
Texture2D<uint4> kinds : register(t0);
Texture3D<uint4> lamps : register(t1);
RWByteAddressBuffer numbers : register(u0);

groupshared uint g_reach[4];

[RootSignature(RS)]
[WaveSize(32)]
[numthreads(16, 16, 1)]
void main(uint3 square : SV_DispatchThreadID, uint gidx : SV_GroupIndex)
{
    if (gidx < 4u)
    {
        g_reach[gidx] = 0u;
    }
    GroupMemoryBarrierWithGroupSync();

    bool in_bounds = all(square.xy < groups);
    bool has_lamp = in_bounds && (lamps.Load(int4(square.xy, 0, 0)).x != 0xffffffffu);
    bool is_hair = false;
    if (has_lamp)
    {
        is_hair = (kinds.Load(int3(square.xy >> 1, 0)).x & 64u) != 0u;
    }

    uint2 coord = square.xy + 1u;
    uint2 hair_reach = WaveActiveMax((has_lamp && is_hair) ? coord : uint2(0u, 0u));
    uint2 other_reach = WaveActiveMax((has_lamp && !is_hair) ? coord : uint2(0u, 0u));
    if (WaveIsFirstLane())
    {
        if (hair_reach.x != 0u)
        {
            InterlockedMax(g_reach[0], hair_reach.x);
            InterlockedMax(g_reach[1], hair_reach.y);
        }
        if (other_reach.x != 0u)
        {
            InterlockedMax(g_reach[2], other_reach.x);
            InterlockedMax(g_reach[3], other_reach.y);
        }
    }
    GroupMemoryBarrierWithGroupSync();

    if (gidx == 0u)
    {
        if (g_reach[0] != 0u)
        {
            numbers.InterlockedMax(at, g_reach[0]);
            numbers.InterlockedMax(at + 4u, g_reach[1]);
        }
        if (g_reach[2] != 0u)
        {
            numbers.InterlockedMax(at + 16u, g_reach[2]);
            numbers.InterlockedMax(at + 20u, g_reach[3]);
        }
        if (all(square.xy == 0u))
        {
            numbers.InterlockedMax(at + 8u, 1u);
            numbers.InterlockedMax(at + 24u, 1u);
            numbers.Store4(clears, uint4(0u, 0u, 0u, 0u));
            numbers.Store4(clears + 16u, uint4(0u, 0u, 0u, 0u));
        }
    }
}
