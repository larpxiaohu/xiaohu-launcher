// 6539386abadf88c7, pixel (pair form): skinned foliage G-buffer PS with live-toggleable bit-exact early-out
// (`leaf_pixels_early.hlsli`, `XIAOHU_PAIR_HALVES`; `render/renewed.rs`, `LEAF_PIXELS_FAST`; `native/tools/leaf-pixels-fast.ps1` makes it).
#define XIAOHU_PAIR_HALVES
#define XIAOHU_LEAF_T1_JITTER 224u
#define XIAOHU_LEAF_T1_VIEW_CB 384u
#define XIAOHU_LEAF_VOXEL_WAVE_FIRST 1
#define XIAOHU_LEAF_BASE_GRAZING_EARLY_OUT 1
#include "leaf_pixels_early.hlsli"
