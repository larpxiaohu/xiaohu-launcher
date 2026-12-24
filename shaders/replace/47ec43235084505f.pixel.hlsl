// xiaohu-dxc: -Gis
// 47ec43235084505f, pixel: DeferredTex G-buffer pixel shader replacement (SM 6.6).
// Paired with mesh shader 903776ba469c8bac (~82 draws/frame).
#include "view_heap_layout.hlsli"
#include "host_forms.hlsli"
#define T1_CAMERA_OFF 0x00c0u
#define T1_ORIGIN_OFF 0x0160u
#include "gbuf_deferred_tex_common.hlsli"
