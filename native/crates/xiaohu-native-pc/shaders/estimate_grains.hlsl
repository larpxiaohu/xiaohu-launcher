// In a room, the sky by night and single bright points of a sky are not reflected either (src/render/estimate.rs, `ROOM_GRAINS`). By Xiaohu's contributors,
// GPL-3.0-or-later; all of it stands in estimate_shine.hlsl, which is taken in whole: its own programs are made as before.
//
//   dxc -HV 2018 -T cs_6_6 -E hold_grains -Fo estimate_hold_grains.dxil estimate_grains.hlsl
//
// What `hold_shine` lets through in a dark house at night, rays off: blue and white points on doors, frames and floors.
//
// 1. It looks at nothing that is 0.02 bright or less, for by day a sky is not. By night all of the sky is darker than that, and an unlit room darker still,
//    so there it did nothing at all.
// 2. The engine gives a texel's reflection the light of ONE probe near by, drawn by lot, and its light the mean of up to four. Where one of them has the sky
//    with a tenth of the weight, one texel in ten reflects all of the sky, and the light there has a tenth of it. `hold_shine` knows a sky by the light being a
//    good part of what is reflected; at such points it is not, so each was taken for a lamp and stayed.
#define GRAINS
// (The one that asks once what the picture is like, so `tell_picture` of estimate_shine.hlsl has to have run as well.)
#define hold_shine_once hold_grains
#include "estimate_shine.hlsl"
