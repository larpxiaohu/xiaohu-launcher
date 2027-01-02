// b0e293b1b8fa5a77, pixel (pair form): skinned trunk G-buffer PS with live-toggleable bit-exact dry-day wetness skip
// (`shaders/nvidia/gbuf_deferred_tex_common.hlsli`, `XIAOHU_TRUNK_DRY_FAST`, `XIAOHU_PAIR_HALVES`;
// `render/renewed.rs`, `TRUNK_DRY_FAST`; `native/tools/leaf-pixels-fast.ps1` makes it).
#define XIAOHU_PAIR_HALVES
#define XIAOHU_TRUNK_DRY_FAST
#include "b0e293b1b8fa5a77.pixel.hlsl"
