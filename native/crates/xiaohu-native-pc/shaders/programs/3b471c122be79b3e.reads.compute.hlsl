// 3b471c122be79b3e, compute: which mesh groups of single objects are drawn, as in `shaders/nvidia`, with the reads of the depth pyramid asked for together
// where the renderer wants that (`render/renewed.rs`, `READS`; `native/tools/cull-reads.ps1` makes it).
#define BATCH 0
#define XIAOHU_READS_TOGETHER
#include "hidden_groups.hlsli"
