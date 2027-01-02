// 64ea0f3428db6a24, pixel (pair form): rigid foliage G-buffer PS with live-toggleable bit-exact early-out
// (`leaf_pixels_early.hlsli`, `XIAOHU_PAIR_HALVES`; `render/renewed.rs`, `LEAF_PIXELS_FAST`; `native/tools/leaf-pixels-fast.ps1` makes it).
#define XIAOHU_PAIR_HALVES
#define XIAOHU_LEAF_T1_JITTER 192u
#define XIAOHU_LEAF_T1_VIEW_CB 320u
#define XIAOHU_LEAF_VOXEL_WAVE_FIRST 0
#define XIAOHU_LEAF_BASE_GRAZING_EARLY_OUT 0
#include "leaf_pixels_early.hlsli"
