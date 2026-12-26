// xiaohu-dxc: -Gis
// Built once more with XIAOHU_SHORT_CHAIN into short-chain/ (README, "Mesh programs with a shorter chain of reads").
// And with XIAOHU_PAIR_HALVES into pair-halves/ and XIAOHU_SHORT_PAIR (both) into short-pair/ (README, "Pairs that send halves").
// Native SM 6.6 mesh shader replacement for 4-bone skinned world/vehicle G-buffer geometry
// (console program 18bbb989c875c8fb, paired with pixel shaders 2af15279e972b948 and 11f05e25425baf60).
#include "view_heap_layout.hlsli"
#include "host_forms.hlsli"
#define WORLD_SKINNED 1
#include "world_mesh_common.hlsli"
