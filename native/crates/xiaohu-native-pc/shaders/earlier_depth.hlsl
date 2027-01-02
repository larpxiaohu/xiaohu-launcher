// A frame's depth as the camera of the frame before saw it. AMD's frame generation takes a place to have been as far away in the last frame as it
// is now; the road that comes out from under a car driving on is nearer by then than the car, so it was before it, for the library, and is drawn with
// the car's back on it. What stands still was where the two cameras say; what moved otherwise by its movement keeps its depth.
// A shadow under a car lies on the road and has the road's movement, but goes with the car: by that movement it is drawn once more behind it. So where
// the picture before does not fit by the road's movement, and does by that of what drives above the place, the place gets the latter.
// Compiled: dxc -T cs_6_0 -E main -Fo earlier_depth.dxil earlier_depth.hlsl
// By night road and shadow are some 15 and 5 of 255: less apart than what counts as not fitting by day. With NIGHT that is measured against how bright
// the place is, down to a quarter, as mvfg.hlsl does with F_DARK (`night_shadows` in src/render/fsr_generated.rs; by native/tools/frame-shaders/build.ps1):
//   dxc -T cs_6_0 -E main -D NIGHT=1 -Fo earlier_depth_night.dxil earlier_depth.hlsl
// With WIDE (`wide_shadows` in src/render/fsr_generated.rs, XIAOHU_NATIVE_FSR_WIDE_SHADOWS=1) the thing above is looked for along a fan and farther up, not
// straight up alone: the shadow beside a car was cut upright at the bumper's corner, and a long one across. And lit road that has just come out from under a
// car keeps its own movement, unless there is the edge of a shadow on its way. What is as in the frame before is asked nothing more, as without it:
//   dxc -T cs_6_0 -E main -D WIDE=1 -Fo earlier_depth_wide.dxil earlier_depth.hlsl
cbuffer Frame : register(b0) {
    row_major float4x4 to_earlier;
    // What was drawn, the part of the movements' texture that is used, and what makes pixels of that of a movement.
    uint2 size, vectors_size;
    float2 scale;
    // Of the two pictures; nought: there is none before.
    uint2 shown;
};
Texture2D<float> depth_in : register(t0);
Texture2D<float2> vectors : register(t1);
Texture2D<float4> picture : register(t2);
Texture2D<float4> before : register(t3);
RWTexture2D<float> depth_out : register(u0);
RWTexture2D<float2> vectors_out : register(u1);

float2 raw(float2 uv) {
    return vectors.Load(int3(uv * float2(vectors_size), 0));
}

// In pixels of what was drawn.
float2 moves(float2 v) {
    return v * scale / float2(vectors_size) * float2(size);
}

bool stands_still(float2 uv, float depth, out float was_depth) {
    float4 was = mul(float4(uv.x * 2 - 1, 1 - uv.y * 2, depth, 1), to_earlier);
#ifdef WIDE
    if (!(was.w > 1e-6)) {
        was_depth = depth;
        return false;
    }
#endif
    float2 stands = (was.xy / was.w * float2(0.5, -0.5) + 0.5 - uv) * float2(size);
    was_depth = saturate(was.z / was.w);
    // (The picture itself is moved by parts of a pixel, and a movement has few digits.)
    return was.w > 0 && distance(stands, moves(raw(uv))) <= 1 + 0.06 * length(stands);
}

float light(Texture2D<float4> from, float2 uv) {
    float3 c = max(from.Load(int3(clamp(uv, 0, 0.99999) * float2(shown), 0)).rgb, 0);
    float l = dot(c, float3(0.25, 0.5, 0.25));
    // (With more light than white has, too.)
    return l > 1 ? 2 - 1 / l : l;
}

// How far the picture around a place is from the one before, moved by so many pixels.
float differs(float2 uv, float2 moved) {
    float all = 0;
    for (int y = -1; y <= 1; y++)
        for (int x = -1; x <= 1; x++) {
            float2 at = uv + float2(x, y) * 2 / float2(size);
            all += abs(light(picture, at) - light(before, at + moved / float2(size)));
        }
    return all / 9;
}

#ifdef WIDE
// Whether the place `uv` of the road, at `depth`, goes with what moves at `up`, whose depth is `there`. What is much farther away than the place throws no
// shadow on it. (Nearer is more, here as everywhere in this title.)
bool car_fits(float2 uv, float2 up, float depth, float there, float2 moved, float road, out float2 its) {
    its = raw(up);
    if (there < depth * 0.4)
        return false;
    float2 its_moved = moves(its);
    return length(its_moved - moved) >= 2.0 && differs(uv, its_moved) < 0.4 * road;
}
#endif

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (any(id.xy >= size))
        return;
    float depth = depth_in.Load(int3(id.xy, 0));
    float2 uv = (float2(id.xy) + 0.5) / float2(size);
    float was_depth;
    bool still = stands_still(uv, depth, was_depth);
    float2 vector_here = raw(uv);
    depth_out[id.xy] = still ? was_depth : depth;
    vectors_out[id.xy] = vector_here;
    float2 moved = moves(vector_here);
    if (!still || shown.x == 0 || length(moved) < 2)
        return;
#ifdef WIDE
    if (depth <= 0.0)
        return;
#endif
    float road = differs(uv, moved);
#ifdef WIDE
    float2 was_uv = clamp(uv + moved / float2(size), 0.0, 0.99999);
    float here_l = light(picture, uv);
    float thresh = 0.05 * clamp(4.0 * max(here_l, light(before, was_uv)), 0.25, 1.0);
    if (road < thresh)
        return;
    float was_d = depth_in.Load(int3(was_uv * float2(size), 0)), unused_w;
    if (!stands_still(was_uv, was_d, unused_w)) {
        float2 mid = clamp(uv + 0.5 * moved / float2(size), 0.0, 0.99999);
        float2 from = clamp(uv - 0.5 * moved / float2(size), 0.0, 0.99999);
        float mid_d = depth_in.Load(int3(mid * float2(size), 0)), unused_m;
        bool mid_ok = !stands_still(mid, mid_d, unused_m) || light(picture, mid) >= 0.72 * here_l;
        bool from_ok = here_l >= 0.72 * light(picture, from);
        if (mid_ok && from_ok)
            return;
    }
    bool straight_hit = false;
    for (int i = 1; i <= 20; i++) {
        float2 up = uv - float2(0.0, i * 0.01);
        if (up.y < 0.0) {
            straight_hit = true;
            break;
        }
        float there = depth_in.Load(int3(up * float2(size), 0)), unused;
        if (stands_still(up, there, unused))
            continue;
        straight_hit = true;
        float2 its;
        if (car_fits(uv, up, depth, there, moved, road, its)) {
            depth_out[id.xy] = depth;
            vectors_out[id.xy] = its;
            return;
        }
        break;
    }
    if (!straight_hit) {
        for (int i = 9; i <= 14; i++) {
            float2 up = uv - float2(0.0, i * 0.025);
            if (up.y < 0.0)
                break;
            float there = depth_in.Load(int3(up * float2(size), 0)), unused;
            if (stands_still(up, there, unused))
                continue;
            float2 its;
            if (car_fits(uv, up, depth, there, moved, road, its)) {
                depth_out[id.xy] = depth;
                vectors_out[id.xy] = its;
                return;
            }
            break;
        }
    }
    const float SLOPES[4] = { -1.4, -0.6, 0.6, 1.4 };
    float inv_aspect = float(size.y) / float(size.x);
    uint hit_mask = 0;
    for (int i = 1; i <= 14; i++) {
        float dy = i * 0.025;
        if (uv.y - dy < 0.0)
            break;
        [unroll] for (int k = 0; k < 4; k++) {
            if ((hit_mask & (1u << k)) != 0u)
                continue;
            float2 up = float2(uv.x + SLOPES[k] * inv_aspect * dy, uv.y - dy);
            if (up.x < 0.0 || up.x >= 1.0) {
                hit_mask |= (1u << k);
                continue;
            }
            float there = depth_in.Load(int3(up * float2(size), 0)), unused;
            if (stands_still(up, there, unused))
                continue;
            hit_mask |= (1u << k);
            float2 its;
            if (car_fits(uv, up, depth, there, moved, road, its)) {
                depth_out[id.xy] = depth;
                vectors_out[id.xy] = its;
                return;
            }
        }
        if (hit_mask == 0xFu)
            return;
    }
#else
#ifdef NIGHT
    if (road < 0.05 * clamp(4 * max(light(picture, uv), light(before, uv + moved / float2(size))), 0.25, 1))
#else
    if (road < 0.05)
#endif
        return;
    // What drives is above its shadow: up to a fifth of the picture.
    for (int i = 1; i <= 20; i++) {
        float2 up = uv - float2(0, i * 0.01);
        if (up.y < 0)
            return;
        float there = depth_in.Load(int3(up * float2(size), 0)), unused;
        if (stands_still(up, there, unused))
            continue;
        float2 its = raw(up);
        if (differs(uv, moves(its)) < 0.4 * road) {
            depth_out[id.xy] = depth;
            vectors_out[id.xy] = its;
        }
        return;
    }
#endif
}
