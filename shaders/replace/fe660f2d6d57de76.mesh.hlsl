// xiaohu-dxc: -Gis
// fe660f2d6d57de76, mesh: skinned DeferredTex G-buffer foliage mesh shader replacement (SM 6.6).
// Paired with pixel shader b0e293b1b8fa5a77.
#include "view_heap_layout.hlsli"
#include "host_forms.hlsli"
#include "group_vote.hlsli"
#define GBUF_FOLIAGE_SKINNED 1
#include "gbuf_foliage_mesh_common.hlsli"
