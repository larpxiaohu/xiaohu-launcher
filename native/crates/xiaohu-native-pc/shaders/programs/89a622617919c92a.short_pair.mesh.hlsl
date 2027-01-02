// 89a622617919c92a, mesh: skinned foliage G-buffer mesh shader with the shorter chain of reads and
// packed foliage-pair outputs (`shaders/nvidia/foliage_mesh_short.hlsli`, `XIAOHU_SHORT_PAIR`;
// `render/renewed.rs`, `SHORT_LEAVES`; `native/tools/short-leaves.ps1` makes it).
#define XIAOHU_SHORT_PAIR
#include "89a622617919c92a.mesh.hlsl"
