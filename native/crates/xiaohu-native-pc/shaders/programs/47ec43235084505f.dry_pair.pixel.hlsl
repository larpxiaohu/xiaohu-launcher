// 47ec43235084505f, pixel (pair form): rigid trunk G-buffer PS with live-toggleable bit-exact dry-day wetness skip
// (`shaders/nvidia/gbuf_deferred_tex_common.hlsli`, `XIAOHU_TRUNK_DRY_FAST`, `XIAOHU_PAIR_HALVES`;
// `render/renewed.rs`, `TRUNK_DRY_FAST`; `native/tools/leaf-pixels-fast.ps1` makes it).
#define XIAOHU_PAIR_HALVES
#define XIAOHU_TRUNK_DRY_FAST
#include "47ec43235084505f.pixel.hlsl"
