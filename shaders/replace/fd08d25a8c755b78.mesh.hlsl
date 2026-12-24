// xiaohu-dxc: -Gis
// Native SM 6.6 mesh shader replacement for rigid world/vehicle G-buffer geometry
// (console program fd08d25a8c755b78, paired with pixel shaders 2af15279e972b948 and 11f05e25425baf60).
#include "view_heap_layout.hlsli"
#include "host_forms.hlsli"
#define WORLD_SKINNED 0
#include "world_mesh_common.hlsli"
