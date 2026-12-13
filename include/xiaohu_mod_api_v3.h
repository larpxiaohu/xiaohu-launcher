#pragma once
#include "xiaohu_mod_api_v2.h"
#ifdef __cplusplus
extern "C" {
#endif
#define XIAOHU_MOD_API_VERSION_3 3u
enum XiaohuUpdatePhase { XIAOHU_UPDATE_BEGIN=1, XIAOHU_UPDATE_END=2 };
enum XiaohuCallbackKindV3 { XIAOHU_GAME_UPDATE=7, XIAOHU_PRE_VIEW=8 };
typedef void (*XiaohuGameUpdateCallback)(uint64_t update_id, uint32_t phase, uint64_t timestamp_ns);
/* Frame-local main-view pose. Basis vectors are world-space unit vectors.
   Return 1 to apply the edited pose for this view. */
typedef struct XiaohuViewPose {
    float right[3], up[3], back[3], position[3], vertical_fov_degrees;
} XiaohuViewPose;
typedef int32_t (*XiaohuPreViewCallback)(uint64_t frame, XiaohuViewPose *pose);
enum XiaohuViewCapabilities {
    XIAOHU_VIEW_PRE_CULL = 1u,
    /* Culling still uses the game camera, so large moves can show missing objects. */
    XIAOHU_VIEW_DRAW_CONSTANTS = 2u,
    XIAOHU_VIEW_WITHOUT_TITLE_UI = 4u,
    /* The same on_pre_view callback runs at main viewport publication. */
    XIAOHU_VIEW_TITLE_PUBLISHER = 8u
};
typedef struct XiaohuModApiV3 {
    XiaohuModApiV2 prefix;
    /* Update-thread observation in an eligible local epoch. Registration
       requires an attached title with a verified tick hook. Subscription and
       epoch boundaries can truncate pairs. IDs are independent of Present. */
    int32_t (*on_game_update)(XiaohuGameUpdateCallback);
    /* NULL when no main-view override is available.
       Check before taking clock or input ownership for free camera. */
    int32_t (*on_pre_view)(XiaohuPreViewCallback);
    /* Read only if prefix size covers this member. Zero means unavailable. */
    uint32_t view_capabilities;
    /* Call from on_pre_view before returning 1. Applies only to this edited frame. */
    void (*present_without_title_ui)(void);
} XiaohuModApiV3;
#ifdef __cplusplus
}
#endif
