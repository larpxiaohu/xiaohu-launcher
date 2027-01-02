// Fast native HLSL compute stand-in for `8dd8d739047fe557` (`CS_GenerateShaderBinOffsets`, `render/shader_bins.rs`).
//
// The translated pack program (`8dd8d739047fe557.3.0.dxil`, 670 lines of LLVM IR) runs `[257, 1, 1]`
// (16,448 threads across 16,385-16,386 shader bin slots) 4-7 times per frame and spends most of its
// time on work that drops out immediately on empty bins:
//   1. It loads `t_meta` at `bin_id * 116` (1.90 MB strided span = 16,384 cache-line misses per
//      dispatch) for EVERY thread BEFORE checking `count != 0`. Without ray tracing, 16,384 of
//      16,386 bins are empty (only the last two bins, `CS_RayMiss` and `CS_ResolveScreenSpace`,
//      can be non-zero); even with rays on, >98% of bins are empty.
//   2. Every one of the 257 threadgroups executes serialized global `InterlockedAdd(u_totals, 0)`
//      atomics on the same 8 bytes even when the group's bin-count sum is zero.
//   3. Wave64-on-Wave32 emulation inserts 34 `GroupMemoryBarrierWithGroupSync` barriers and an
//      LDS atomic wave-ID counter per group, plus 64-bit integer emulation for `(c + tile - 1) / tile`.
//
// Here each 64-thread group computes its wave sums cleanly (wave-size-agnostic: Wave4/16/32/64):
//   - All six typed buffer views (`t1/t2/u3..u6`) are declared as `Buffer<float4>` / `RWBuffer<float4>`
//     (`TypedBuffer<4xF32>`), matching `render.pack` (`xiaohu-native-shader` `lower.rs:16409-16477`) and
//     `render/decode.rs:101-109` (`as_float(39) = DXGI_FORMAT_R32_FLOAT`), using `asuint`/`asfloat`.
//   - Empty groups (checked via `WaveActiveBitOr` so even a 2^32 sum wrap cannot skip work) clear
//     `u_offsets0[bin_id]` (and `u_offsets1[bin_id]` when `has_second`) to `0` and exit immediately
//     with zero `t_meta` reads, zero global atomics, and zero second barrier.
//   - Non-empty groups unconditionally write `u_offsets0/1[bin_id] = base + prefix` for every in-bounds
//     lane (matching the pack's unconditional-write contract with zero stale offsets from prior passes).
//
// Bindings (matching `render.pack` USUAL `8dd8d739047fe557` root signature):
//   b0, space0 : UserData (12 dwords: ud[1].y = table 1, ud[1].z = num_shader_types,
//                ud[1].w = wave_tile, ud[2].x = has_second, ud[2].y = num_bins,
//                ud[2].z = first_group_x, ud[2].w = raw_shifts)
//   t0, space2 : t_meta      (table 0, entry 36; ByteAddressBuffer, stride 116 B, shift bits 30..31)
//   t1, space2 : t_counts1   (table 1, entry 0;  Buffer<float4>, R32_FLOAT/R32_UINT, null when has_second == 0)
//   t2, space2 : t_counts0   (table 1, entry 1;  Buffer<float4>, R32_FLOAT/R32_UINT)
//   u0, space2 : u_totals    (table 1, entry 2;  RWByteAddressBuffer, shift bits 28..29)
//   u1, space2 : u_args0     (table 1, entry 4;  RWByteAddressBuffer, shift bits 26..27)
//   u2, space2 : u_args1     (table 1, entry 6;  RWByteAddressBuffer, shift bits 24..25, null when has_second == 0)
//   u3, space2 : u_bin_list1 (table 1, entry 3;  RWBuffer<float4>, R16_UINT, null when has_second == 0)
//   u4, space2 : u_offsets1  (table 1, entry 5;  RWBuffer<float4>, R32_FLOAT/R32_UINT, null when has_second == 0)
//   u5, space2 : u_offsets0  (table 1, entry 7;  RWBuffer<float4>, R32_FLOAT/R32_UINT)
//   u6, space2 : u_bin_list0 (table 1, entry 8;  RWBuffer<float4>, R16_UINT)
//
// Made with: dxc -nologo -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_reflect -Qstrip_debug -Fo 8dd8d739047fe557.fast.dxil 8dd8d739047fe557.fast.compute.hlsl

cbuffer UserData : register(b0, space0)
{
    uint4 ud[3];
};

ByteAddressBuffer   t_meta      : register(t0, space2);
Buffer<float4>      t_counts1   : register(t1, space2);
Buffer<float4>      t_counts0   : register(t2, space2);

RWByteAddressBuffer u_totals    : register(u0, space2);
RWByteAddressBuffer u_args0     : register(u1, space2);
RWByteAddressBuffer u_args1     : register(u2, space2);
RWBuffer<float4>    u_bin_list1 : register(u3, space2);
RWBuffer<float4>    u_offsets1  : register(u4, space2);
RWBuffer<float4>    u_offsets0  : register(u5, space2);
RWBuffer<float4>    u_bin_list0 : register(u6, space2);

// Up to 16 waves per 64-thread group (covers Wave64=1, Wave32=2, Wave16=4, Wave4=16).
groupshared uint g_wave_sum0[16];
groupshared uint g_wave_sum1[16];
groupshared uint g_wave_any0[16];
groupshared uint g_wave_any1[16];
groupshared uint g_group_base0;
groupshared uint g_group_base1;

[numthreads(64, 1, 1)]
void main(uint3 gid : SV_GroupID, uint gidx : SV_GroupIndex)
{
    const uint num_shader_types = ud[1].z;
    const uint wave_tile        = max(ud[1].w, 1u);
    const bool has_second       = (ud[2].x != 0u);
    const uint num_bins         = ud[2].y;
    const uint first_group_x    = ud[2].z;
    const uint raw_shifts       = ud[2].w;

    const uint bin_id    = ((gid.x + first_group_x) << 6u) + gidx;
    const bool in_bounds = (bin_id < num_bins);

    const uint c0 = in_bounds ? asuint(t_counts0.Load(bin_id).x) : 0u;
    const uint c1 = (in_bounds && has_second) ? asuint(t_counts1.Load(bin_id).x) : 0u;

    const uint prefix0 = WavePrefixSum(c0);
    const uint wsum0   = WaveActiveSum(c0);
    const uint wany0   = WaveActiveBitOr(c0);
    const uint prefix1 = has_second ? WavePrefixSum(c1) : 0u;
    const uint wsum1   = has_second ? WaveActiveSum(c1) : 0u;
    const uint wany1   = has_second ? WaveActiveBitOr(c1) : 0u;

    const uint totals_shift = (raw_shifts >> 26u) & 12u;
    uint base0 = 0u;
    uint base1 = 0u;

    const uint lane_count = WaveGetLaneCount();
    if (lane_count >= 64u)
    {
        if (wany0 == 0u && wany1 == 0u)
        {
            if (in_bounds)
            {
                u_offsets0[bin_id] = asfloat(uint4(0u, 0u, 0u, 0u));
                if (has_second)
                {
                    u_offsets1[bin_id] = asfloat(uint4(0u, 0u, 0u, 0u));
                }
            }
            return;
        }
        if (WaveIsFirstLane())
        {
            if (wany0 != 0u)
            {
                u_totals.InterlockedAdd(totals_shift, wsum0, base0);
            }
            if (wany1 != 0u)
            {
                u_totals.InterlockedAdd(totals_shift + 4u, wsum1, base1);
            }
        }
        base0 = WaveReadLaneFirst(base0);
        base1 = WaveReadLaneFirst(base1);
    }
    else
    {
        const uint num_waves = 64u / lane_count;
        const uint wave_id   = gidx / lane_count;
        if (WaveIsFirstLane())
        {
            g_wave_sum0[wave_id] = wsum0;
            g_wave_sum1[wave_id] = wsum1;
            g_wave_any0[wave_id] = wany0;
            g_wave_any1[wave_id] = wany1;
        }
        GroupMemoryBarrierWithGroupSync();

        uint total0 = 0u;
        uint total1 = 0u;
        uint any0   = 0u;
        uint any1   = 0u;
        uint woff0  = 0u;
        uint woff1  = 0u;
        for (uint w = 0u; w < num_waves; ++w)
        {
            const uint s0 = g_wave_sum0[w];
            const uint s1 = g_wave_sum1[w];
            if (w < wave_id)
            {
                woff0 += s0;
                woff1 += s1;
            }
            total0 += s0;
            total1 += s1;
            any0   |= g_wave_any0[w];
            any1   |= g_wave_any1[w];
        }

        // Uniform exit across all 64 threads: clear offsets so no stale values survive, then skip t_meta & atomics.
        if (any0 == 0u && any1 == 0u)
        {
            if (in_bounds)
            {
                u_offsets0[bin_id] = asfloat(uint4(0u, 0u, 0u, 0u));
                if (has_second)
                {
                    u_offsets1[bin_id] = asfloat(uint4(0u, 0u, 0u, 0u));
                }
            }
            return;
        }

        if (gidx == 0u)
        {
            uint b0 = 0u;
            uint b1 = 0u;
            if (any0 != 0u)
            {
                u_totals.InterlockedAdd(totals_shift, total0, b0);
            }
            if (any1 != 0u)
            {
                u_totals.InterlockedAdd(totals_shift + 4u, total1, b1);
            }
            g_group_base0 = b0;
            g_group_base1 = b1;
        }
        GroupMemoryBarrierWithGroupSync();

        base0 = g_group_base0 + woff0;
        base1 = g_group_base1 + woff1;
    }

    // Match the pack's unconditional-write contract for every in-bounds bin in non-empty groups too.
    if (in_bounds)
    {
        u_offsets0[bin_id] = asfloat(uint4(base0 + prefix0, 0u, 0u, 0u));
        if (has_second)
        {
            u_offsets1[bin_id] = asfloat(uint4(base1 + prefix1, 0u, 0u, 0u));
        }
    }

    if (c0 == 0u && c1 == 0u)
    {
        return;
    }

    // Look up shader_type only for bins that actually have work.
    uint shader_type;
    if (bin_id == num_bins - 1u)
    {
        shader_type = num_shader_types - 1u;
    }
    else if (bin_id == num_bins - 2u)
    {
        shader_type = num_shader_types - 2u;
    }
    else
    {
        const uint meta_shift = (raw_shifts >> 28u) & 12u;
        shader_type = t_meta.Load(bin_id * 116u + meta_shift) >> 22u;
    }

    const uint list_base = shader_type * num_bins;

    if (c0 != 0u)
    {
        const uint groups_x = (c0 - 1u) / wave_tile + 1u;
        const uint args0_off = (shader_type << 5u) + ((raw_shifts >> 24u) & 12u);
        uint ignored;
        u_args0.InterlockedMax(args0_off, groups_x, ignored);
        uint slot;
        u_args0.InterlockedAdd(args0_off + 4u, 1u, slot);
        u_bin_list0[list_base + slot] = asfloat(uint4(bin_id, 0u, 0u, 0u));
    }

    if (c1 != 0u)
    {
        const uint groups_x = (c1 - 1u) / wave_tile + 1u;
        const uint args1_off = (shader_type << 5u) + ((raw_shifts >> 22u) & 12u);
        uint ignored;
        u_args1.InterlockedMax(args1_off, groups_x, ignored);
        uint slot;
        u_args1.InterlockedAdd(args1_off + 4u, 1u, slot);
        u_bin_list1[list_base + slot] = asfloat(uint4(bin_id, 0u, 0u, 0u));
    }
}
