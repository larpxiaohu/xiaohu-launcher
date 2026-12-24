// Steadies the indirect light of pixels the title's temporal resolve has only just begun to gather: see gi_fresh.rs.
//
// Set ahead of this text by gi_fresh.rs: RS, and unpack() / pack() of the title's packed light.
//
// The images are read and written in place. A pixel whose neighbour was done before it reads that one's steadied
// light, else the raw one: both are the light of the same surface, and the next frame has another order.

cbuffer Params : register(b0) { uint width; uint height; uint frames; uint unused; };
// The resolved diffuse light, packed.
RWTexture2D<uint> diffuse : register(u0);
// The resolved light of the probes for rough surfaces. The title writes it only there: at any other pixel it holds what
// the memory held (the image comes in with its contents given up).
RWTexture2D<float3> glow : register(u1);
// Bits 0-3: the frames gathered, this one included (up to 15); bits 6-7: the kind of surface.
RWTexture2D<uint> seen : register(u2);
// How far the pixel is, as the title's resolve has just kept it: below zero where it wrote `glow`, one far value where it
// wrote no light at all (and left `seen` as it was).
RWTexture2D<float> reaches : register(u3);
// The scene's depth, larger is nearer: it goes evenly over a flat surface on the screen.
Texture2D<float> depth : register(t0);
// The surface: twelve bits each of the folded normal's x and y; roughness in the lower seven bits of w.
Texture2D<float4> surface : register(t1);

float3 normal_of(float3 raw) {
    uint3 b = uint3(raw * 255.0 + 0.5);
    uint bits = b.x | (b.y << 8) | (b.z << 16);
    float2 f = float2(float(bits & 4095u), float((bits >> 12) & 4095u)) * (2.0 / 4095.0) - 1.0;
    float3 n = float3(f, 1.0 - abs(f.x) - abs(f.y));
    float under = saturate(-n.z);
    n.x += n.x >= 0.0 ? -under : under;
    n.y += n.y >= 0.0 ? -under : under;
    return normalize(n);
}

float roughness_of(float w) {
    return float(uint(w * 255.0 + 0.5) & 127u) / 127.0;
}

// The depth's change over one pixel, taken from the side that stays on the surface.
float slope_of(float before, float here, float after) {
    float a = here - before;
    float b = after - here;
    return abs(a) < abs(b) ? a : b;
}

bool good(float3 v) {
    return all(v >= 0.0) && all(v < 65000.0);
}

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void steady(uint3 at : SV_DispatchThreadID) {
    if (at.x >= width || at.y >= height) return;
    int2 p = int2(at.xy);
    uint mine = seen[at.xy];
    uint count = mine & 15u;
    if (count > frames) return;
    float dc = depth.Load(int3(p, 0));
    if (dc <= 0.0) return;
    float2 slope = float2(
        slope_of(depth.Load(int3(p + int2(-1, 0), 0)), dc, depth.Load(int3(p + int2(1, 0), 0))),
        slope_of(depth.Load(int3(p + int2(0, -1), 0)), dc, depth.Load(int3(p + int2(0, 1), 0))));
    float4 own = surface.Load(int3(p, 0));
    float3 n = normal_of(own.xyz);
    float rough = roughness_of(own.w);
    float3 light = unpack(diffuse[at.xy]);
    float3 shine = glow[at.xy];
    float reach = reaches[at.xy];
    bool shines = reach < 0.0 && good(shine);
    reach = abs(reach);

    // Every pixel weighs by the frames it has gathered: a neighbour with a history counts for more than a new one.
    float self = float(count) + 1.0;
    float3 light_sum = light * self;
    float light_w = self;
    float3 shine_sum = shines ? shine * self : float3(0.0, 0.0, 0.0);
    float shine_w = shines ? self : 0.0;
    uint found = 0;
    // 5 x 5, two pixels apart: the title works the occlusion out for every other pixel and hands it to the one beside,
    // so the next pixel's grain is no other grain.
    [loop] for (int y = -2; y <= 2; y++) {
        [loop] for (int x = -2; x <= 2; x++) {
            int2 away = int2(x, y) * 2;
            int2 q = p + away;
            if ((x == 0 && y == 0) || q.x < 0 || q.y < 0 || q.x >= int(width) || q.y >= int(height)) continue;
            float dq = depth.Load(int3(q, 0));
            if (dq <= 0.0 || abs(dq - (dc + dot(slope, float2(away)))) > 0.02 * dc) continue;
            // (A tile the title left out beside this one: no light there, and an old count.)
            float their_reach = reaches[uint2(q)];
            if (!(abs(their_reach) <= 2.0 * reach && reach <= 2.0 * abs(their_reach))) continue;
            uint theirs = seen[uint2(q)];
            if (((theirs ^ mine) >> 6) != 0u) continue;
            float4 other = surface.Load(int3(q, 0));
            float facing = saturate(dot(n, normal_of(other.xyz)));
            facing *= facing;
            facing *= facing;
            facing *= facing;
            facing *= facing;
            float w = facing * exp2(-0.36 * float(x * x + y * y)) * (float(min(theirs & 15u, 8u)) + 1.0);
            if (w <= 0.0) continue;
            found++;
            light_sum += unpack(diffuse[uint2(q)]) * w;
            light_w += w;
            float3 s = glow[uint2(q)];
            if (their_reach < 0.0 && good(s)) {
                float v = w * saturate(1.0 - 4.0 * abs(roughness_of(other.w) - rough));
                shine_sum += s * v;
                shine_w += v;
            }
        }
    }
    if (found < 3) return;
    // Whole for the first frames, half for the last one that is touched.
    float pull = saturate(float(frames + 1u - count) * 0.5);
    diffuse[at.xy] = pack(lerp(light, light_sum / light_w, pull));
    if (shines) glow[at.xy] = lerp(shine, shine_sum / shine_w, pull);
}
