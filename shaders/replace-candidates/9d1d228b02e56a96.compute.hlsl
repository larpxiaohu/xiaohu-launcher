// 9d1d228b02e56a96, compute: CS_GenerateRayBinOffsets_895d2139_Wrapped.
// Ray bins to a list of jobs of 32 rays: see ray_bin_offsets.hlsli.
#include "../replace/view_heap_layout.hlsli"
#define RAY_BIN_ROWS 3
#include "ray_bin_offsets.hlsli"

uint ray_bin_first_group() { return ud[2u].z; }

RayBinInput ray_bin_input()
{
    RayBinInput input;
    const uint table1 = ud[1u].y;
    uint base;
    ByteAddressBuffer cb = constant_view(list_word(ud[1u].x, 4128u), base);
    // (ud[1].z: which cascade)
    input.limit = cb.Load(min(base + ((((ud[1u].z + 49u) << 4u) | 8u) & ~3u), MAX_BYTE));
    const uint side = cb.Load(min(base + 176u, MAX_BYTE) + 4u);
    input.rays_per_id = side * side;
    input.counts = list_word(table1, 0u);
    input.counter = list_word(table1, 32u);
    input.offsets = list_word(table1, 64u);
    input.jobs = list_word(table1, 96u);
    return input;
}
