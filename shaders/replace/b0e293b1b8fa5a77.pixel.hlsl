// xiaohu-dxc: -Gis
// b0e293b1b8fa5a77, pixel: DeferredTex G-buffer pixel shader replacement (SM 6.6).
// Paired with mesh shader fe660f2d6d57de76 (~37 draws/frame).
#include "view_heap_layout.hlsli"
#include "host_forms.hlsli"
#define T1_CAMERA_OFF 0x00e0u
#define T1_ORIGIN_OFF 0x01a0u
#include "gbuf_deferred_tex_common.hlsli"
