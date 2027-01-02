// 903776ba469c8bac, mesh (pair form): rigid trunk G-buffer MS with live-toggleable bit-exact far-wind skip,
// static Pass-1 reuse, and wave-uniform wind-field broadcast (`shaders/nvidia/gbuf_foliage_mesh_common.hlsli`,
// `XIAOHU_TRUNK_FAR_WIND`, `XIAOHU_PAIR_HALVES`; `render/renewed.rs`, `TRUNK_FAR_WIND_FAST`;
// `native/tools/trunk-far-wind-fast.ps1` makes it).
#define XIAOHU_PAIR_HALVES
#define XIAOHU_TRUNK_FAR_WIND
#include "903776ba469c8bac.mesh.hlsl"
