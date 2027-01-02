// Rested RT-frame variant of CS_ScreenSpaceBentConesCheckerboard (117143a278e9a631):
// writes bit-exact u0 (bent normals + AO read by tiled lighting every frame) while skipping
// the unread u1 disocclusion pass.
//
// Compile:
//   dxc -nologo -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_reflect -Qstrip_debug -Fo 117143a278e9a631.rested.dxil 117143a278e9a631.rested.compute.hlsl
#define BENT_CONES_RESTED 1
#include "117143a278e9a631.fast.compute.hlsl"
