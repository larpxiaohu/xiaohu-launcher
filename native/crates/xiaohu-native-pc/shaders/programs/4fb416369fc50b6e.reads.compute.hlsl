// 4fb416369fc50b6e, compute: which mesh groups of what is drawn in batches are drawn, as in `shaders/nvidia`, with the reads of the depth pyramid asked for together
// where the renderer wants that (`render/renewed.rs`, `READS`; `native/tools/cull-reads.ps1` makes it).
#define BATCH 1
#define XIAOHU_READS_TOGETHER
#include "hidden_groups.hlsli"
