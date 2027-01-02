// fe660f2d6d57de76, mesh: skinned trunk G-buffer MS with live-toggleable bit-exact far-wind skip,
// static Pass-1 reuse, and wave-uniform wind-field broadcast (`shaders/nvidia/gbuf_foliage_mesh_common.hlsli`,
// `XIAOHU_TRUNK_FAR_WIND`; `render/renewed.rs`, `TRUNK_FAR_WIND_FAST`; `native/tools/trunk-far-wind-fast.ps1` makes it).
#define XIAOHU_TRUNK_FAR_WIND
#include "fe660f2d6d57de76.mesh.hlsl"
