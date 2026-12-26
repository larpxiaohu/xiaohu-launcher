// 2809db6c31de483d, compute: CS_GenerateRayBinOffsets_d9de1a55_Wrapped.
// Ray bins to a list of jobs of 32 rays: see ray_bin_offsets.hlsli.
#include "../replace/view_heap_layout.hlsli"
#define RAY_BIN_ROWS 2
#include "ray_bin_offsets.hlsli"

uint ray_bin_first_group() { return ud[1u].z; }

RayBinInput ray_bin_input()
{
    RayBinInput input;
    const uint table1 = ud[1u].y;
    uint base;
    ByteAddressBuffer cb = constant_view(list_word(table1, 128u), base);
    const uint2 size = cb.Load2(min(base + 144u, MAX_BYTE));
    input.limit = size.x * size.y;
    input.rays_per_id = cb.Load(min(base + 496u, MAX_BYTE) + 4u) << 15u;
    input.counts = list_word(table1, 0u);
    input.jobs = list_word(table1, 32u);
    input.counter = list_word(table1, 64u);
    input.offsets = list_word(table1, 96u);
    return input;
}
