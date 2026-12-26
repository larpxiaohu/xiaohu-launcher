// 89a622617919c92a, mesh: skinned foliage G-buffer mesh shader replacement (SM 6.6).
// Paired with pixel shader 6539386abadf88c7.
// xiaohu-dxc: -Gis
// Built once more with XIAOHU_SHORT_CHAIN into short-chain/ (README, "Mesh programs with a shorter chain of reads").
#include "view_heap_layout.hlsli"
#include "host_forms.hlsli"
#include "group_vote.hlsli"
#define FOLIAGE_SKINNED 1
#include "foliage_mesh_common.hlsli"
