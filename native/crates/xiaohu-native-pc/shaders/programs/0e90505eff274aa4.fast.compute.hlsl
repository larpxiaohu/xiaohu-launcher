// 0e90505eff274aa4, compute: bit-exact fast form of CS_ProjDecalClassify (XIAOHU_NATIVE_PC_PROJ_DECAL_FAST=1).
//
// Same bindings, same tile classification key, and same groups_a/groups_b/tiles outputs to the bit as
// `0e90505eff274aa4.compute.hlsl`, with three reductions:
// 1. Only reads `objects` (u0 UAV) when `object != 0u && decals != 0xffffffffu` (skipping 99.7% to 100% of UAV loads).
// 2. Deduplicates `instances.Load` and `list_of.Load` across a wave via `WaveActiveAllEqual` + `WaveReadLaneFirst`.
// 3. Replaces the init barrier + up to 64 LDS atomics with `WaveActiveMin`/`WaveActiveMax`:
//    - Wave64 (AMD RDNA): 0 barriers, 0 LDS accesses, 0 LDS atomics.
//    - Wave32/Wave16/Wave8 (NVIDIA, RDNA Wave32, Intel): 1 barrier, 0 LDS atomics, 0 loops.
cbuffer UserData : register(b0, space0) { uint4 ud[2]; };
cbuffer Root : register(b128, space1) { uint4 root[4096]; };
ByteAddressBuffer list_of : register(t0, space2);
ByteAddressBuffer instances : register(t1, space2);
Texture2D<uint4> visibility : register(t2, space2);
RWByteAddressBuffer objects : register(u0, space2);
RWByteAddressBuffer tiles : register(u1, space2);
RWByteAddressBuffer groups_a : register(u2, space2);
RWByteAddressBuffer groups_b : register(u3, space2);

static const uint MAX_BYTE = 2147483584u;

groupshared uint wave_lo[8];
groupshared uint wave_hi[8];

// How many bytes a raw view begins before the console's: two bits each in the user data.
uint early(uint bit) { return (ud[1].z >> bit) & 12u; }
uint at(uint off, uint begins) { return min(max(off, off + begins), MAX_BYTE); }

[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint t : SV_GroupIndex) {
    uint lane_lo = 0xffffffffu;
    uint lane_hi = 0u;
    uint2 size = root[0].xy;
    uint2 pixel = group.xy * 8u + uint2(t & 7u, t >> 3u);
    if (all(pixel < size)) {
        uint vis = visibility.Load(int3(pixel, 0)).y;
        if (vis != 0u) {
            uint inst = vis >> 16u;
            uint object = 0u;
            if (WaveActiveAllEqual(inst)) {
                if (WaveIsFirstLane()) {
                    object = instances.Load(inst * 48u + 32u + early(26u)) & 0xffffu;
                }
                object = WaveReadLaneFirst(object);
            } else {
                object = instances.Load(inst * 48u + 32u + early(26u)) & 0xffffu;
            }
            if (object != 0u) {
                uint decals = 0xffffffffu;
                if (WaveActiveAllEqual(object)) {
                    if (WaveIsFirstLane()) {
                        decals = list_of.Load(object * 8u + early(28u));
                    }
                    decals = WaveReadLaneFirst(decals);
                } else {
                    decals = list_of.Load(object * 8u + early(28u));
                }
                if (decals != 0xffffffffu) {
                    uint flags = objects.Load(at(((vis & 0xffffu) - 1u) * 12u + 8u, early(24u)));
                    uint2 field = root[1].xy;
                    uint kind = (flags & field.x) >> (firstbitlow(field.x) & 31u);
                    if (kind < 64u) {
                        uint more = (flags & field.y) >> (firstbitlow(field.y) & 31u);
                        uint key = decals | (kind << 16u) | (more << 24u);
                        lane_lo = key;
                        lane_hi = key;
                    }
                }
            }
        }
    }

    uint w_lo = WaveActiveMin(lane_lo);
    uint w_hi = WaveActiveMax(lane_hi);
    uint lane_count = WaveGetLaneCount();
    uint lo = w_lo;
    uint hi = w_hi;
    if (lane_count < 64u) {
        uint waves = 64u / lane_count;
        uint wave_id = t / lane_count;
        if (WaveIsFirstLane()) {
            wave_lo[wave_id] = w_lo;
            wave_hi[wave_id] = w_hi;
        }
        GroupMemoryBarrierWithGroupSync();
        if (t != 0u) return;
        lo = wave_lo[0];
        hi = wave_hi[0];
        if (waves > 1u) {
            lo = min(lo, wave_lo[1]);
            hi = max(hi, wave_hi[1]);
        }
        if (waves > 2u) {
            lo = min(lo, min(wave_lo[2], wave_lo[3]));
            hi = max(hi, max(wave_hi[2], wave_hi[3]));
        }
        if (waves > 4u) {
            lo = min(lo, min(min(wave_lo[4], wave_lo[5]), min(wave_lo[6], wave_lo[7])));
            hi = max(hi, max(max(wave_hi[4], wave_hi[5]), max(wave_hi[6], wave_hi[7])));
        }
    } else {
        if (t != 0u) return;
    }
    // (Nobody takes any: both are as they were at first.)
    if (lo > hi) return;

    bool one = lo == hi;
    uint counter = one ? 0u : 32u, slot, unused;
    groups_a.InterlockedAdd(counter + early(20u), 1u, slot);
    groups_b.InterlockedAdd(counter + early(18u), 1u, unused);
    uint place = one ? slot : root[0].z * root[0].w - 1u - slot;
    tiles.Store(at(place << 2u, early(22u)), (group.y << 16u) | (group.x & 0xffffu));
}
