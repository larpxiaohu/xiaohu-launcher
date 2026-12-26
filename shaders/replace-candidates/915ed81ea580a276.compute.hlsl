// xiaohu-dxc: -Gis
// 915ed81ea580a276, compute: CS_Gather_Classified_3, the march through fog, air and clouds. The program is in
// fog_march.hlsli, with what it does otherwise than shaders/replace/915ed81ea580a276.compute.hlsl.
// SPDX-License-Identifier: GPL-3.0-or-later

#include "../replace/view_heap_layout.hlsli"

#define LOCAL_FOG 1
#include "fog_march.hlsli"
