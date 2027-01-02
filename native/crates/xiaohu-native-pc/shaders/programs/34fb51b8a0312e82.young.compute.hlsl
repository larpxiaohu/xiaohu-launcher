// 34fb51b8a0312e82, compute, with the light around evened out in its first six frames (`render/young_light.rs`): the pack's own program, made with one word more.
// What the word does is in `native/shaders/replace/light_young.hlsli`.
//
// Made with, here: dxc -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_reflect -Qstrip_debug -I ../../../../shaders/replace 34fb51b8a0312e82.young.compute.hlsl
//   -Fo 34fb51b8a0312e82.young.dxil
#define XIAOHU_NATIVE_VIEW_HEAP_SIZE 1000000u
#define XIAOHU_NATIVE_PACK_TABLES
#define XIAOHU_NATIVE_YOUNG_LIGHT
#include "34fb51b8a0312e82.compute.hlsl"
