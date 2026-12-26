// xiaohu-dxc: -Gis
// 8bbcbda6008eaa37, compute: CS_Gather_Classified_2, the march through fog, air and clouds. The program is in
// fog_march.hlsli, with what it does otherwise than shaders/replace/8bbcbda6008eaa37.compute.hlsl.
// SPDX-License-Identifier: GPL-3.0-or-later

#include "../replace/view_heap_layout.hlsli"

#define LOCAL_FOG 0
#include "fog_march.hlsli"
