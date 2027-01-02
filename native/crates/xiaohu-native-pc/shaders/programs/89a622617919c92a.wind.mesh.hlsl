// 89a622617919c92a, mesh: skinned foliage G-buffer MS (128 threads) with live-toggleable bit-exact
// early visBit skip, pBoneBase==cBoneBase reuse, far-wind skip, static Pass-1 trunk reuse,
// zero-amplitude micro-flutter skip, and wave-uniform wind broadcast (`shaders/nvidia/foliage_mesh_common.hlsli`,
// `XIAOHU_LEAF_FAR_WIND`; `render/renewed.rs`, `LEAF_FAR_WIND_FAST`; `native/tools/leaf-far-wind-fast.ps1` makes it).
#define XIAOHU_LEAF_FAR_WIND
#include "89a622617919c92a.mesh.hlsl"
