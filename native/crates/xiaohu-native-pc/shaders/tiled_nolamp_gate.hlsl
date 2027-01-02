// Frame-level GPU lamp check for PS_PBR_MATERIAL_STANDARD (1cd9bc634417a981) without lamps (`render/tiled_nolamp.rs`).
//
// Reads slice 0 of the title's light-cluster head texture (`tex295`, `t13 = s1+0x140`, Texture3D<uint4>) right after
// `CS_ShadowMaskPrune` (307e048e) and before the indirect draw of `VS_TiledLighting` + `PS_PBR_MATERIAL_STANDARD`.
// Each texel holds 0xffffffff when no local lamp reaches that 8x8 tile (the exact test `1cd9bc63` runs before its
// 3,200-line local-lamp loop).
//
// Each ring slot holds two ExecuteIndirect count words: `[nolamp_count, full_count]`, seeded to `[1, 0]` ahead of time.
// If ANY visible tile has `lamps.Load(int4(tile, 0, 0)).x != 0xffffffff` (or if the texture is degenerate), we write
// `[0, 1]` so only the stock shader runs; otherwise `[1, 0]` stays and only the bit-exact 0-lamp stand-in runs.
//
// Made with: native/tools/tiled-nolamp.ps1
//   dxc -nologo -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_reflect -Qstrip_debug -Fo tiled_nolamp_gate.dxil tiled_nolamp_gate.hlsl
#define RS \
    "RootConstants(num32BitConstants=3, b0)," \
    "DescriptorTable(SRV(t0, flags=DESCRIPTORS_VOLATILE | DATA_VOLATILE))," \
    "UAV(u0)"

cbuffer Each : register(b0)
{
    // Viewport max extent in 8x8 tiles (including TopLeftX/TopLeftY).
    uint2 tiles;
    // Byte offset of this run's [nolamp_count, full_count] slot (seeded to [1, 0] right before Dispatch).
    uint at;
};

// Slice 0: a texel per 8x8 pixel tile; 0xffffffff means no local lamp touches the tile.
Texture3D<uint4> lamps : register(t0);
RWByteAddressBuffer counts : register(u0);

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void main(uint3 tile : SV_DispatchThreadID)
{
    uint w, h, d;
    lamps.GetDimensions(w, h, d);
    uint2 limit = min(tiles, uint2(w, h));
    bool has_lamp = all(tile.xy < limit) && (lamps.Load(int4(tile.xy, 0, 0)).x != 0xffffffffu);
    if (WaveActiveAnyTrue(has_lamp) && WaveIsFirstLane())
    {
        counts.Store2(at, uint2(0u, 1u));
    }
    if (all(tile.xy == 0u))
    {
        if (w == 0u || h == 0u || d == 0u || w < tiles.x || h < tiles.y) counts.Store2(at, uint2(0u, 1u));
    }
}
