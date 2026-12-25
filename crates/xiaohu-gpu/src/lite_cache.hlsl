// Half of the title's light cache checks a frame (lite_cache.rs), in two steps ahead of
// the title's own check pass, which is not changed:
// - pick: the cells of the title's list that are due go to the front of a copy of it,
//   the others to its end;
// - put: the copy goes back into the title's two lists, and the title's own group count
//   becomes that of the cells due.
// Raw 32-bit buffers only and no wave operations: nothing depends on the wave size.

#define RS "RootConstants(num32BitConstants=6, b0), UAV(u0), UAV(u1), UAV(u2), UAV(u3), UAV(u4), UAV(u5), SRV(t0)"

cbuffer Params : register(b0) {
    uint cache;    // 0: the cache at the rays' hits, 1: the one at the surfaces seen
    uint count_at; // the title's counter of the list's cells, in bytes
    uint shift_at; // how far each box moved this frame (int3 every 16 bytes), in bytes
    uint size_at;  // cells of a box, in bytes
    uint cap;      // cells the lists have room for, a multiple of 64
    uint unused;
};

RWByteAddressBuffer cells : register(u0);  // the title's list: cell, cell of the last frame
RWByteAddressBuffer slots : register(u1);  // beside it: slot, slot of the last frame
RWByteAddressBuffer counts : register(u2); // the title's counters
RWByteAddressBuffer args : register(u3);   // the title's group count of the check
RWByteAddressBuffer work : register(u4);   // cells put in front, at the end; from byte 16 the copy
RWByteAddressBuffer state : register(u5);  // what lasts from frame to frame
ByteAddressBuffer grid : register(t0);     // the title's constants of the caches

// state, in bytes: for each cache the half whose turn it is and a bit a box, then:
#define AT_BEFORE 16 // cells on the title's shading list ahead of the check
#define AT_TESTED 20 // cells checked
#define AT_KIND 24   // 0 nothing to compare, 1 half was checked, 2 all
#define AT_MEAN 28   // share of the checked cells found changed, over the last halves
#define AT_HOLD 32   // frames that still check all

#define BOXES 5
#define BOX_CELLS 32768 // 32 x 32 x 32
#define SHADED 72       // the title's counter of its shading list (the hits' cache)
#define HOLD_FRAMES 6

bool known_grid() {
    return grid.Load(size_at) == BOX_CELLS;
}

// A box follows the camera in steps of a cell, so a place in the world changes its
// cell's number. The bit a box carries undoes that: the turn stays with the place.
uint box_bit(uint box) {
    uint3 moved = grid.Load3(shift_at + box * 16);
    return ((state.Load(cache * 8 + 4) >> box) ^ moved.x ^ moved.y ^ moved.z) & 1;
}

// A checkerboard in space: neighbours are due on different frames.
bool due_now(uint cell) {
    uint box = min(cell / BOX_CELLS, BOXES - 1);
    uint side = cell ^ (cell >> 5) ^ (cell >> 10) ^ box;
    return ((side ^ box_bit(box) ^ state.Load(cache * 8)) & 1) == 0;
}

// The frames that still check all, as this pass has it. The second cache looks at what
// the check of the first one just found: far more changed cells than lately (a light
// switched on, a door) and both check all for a few frames, as the title does.
uint hold_now(out float mean) {
    uint hold = state.Load(AT_HOLD);
    mean = asfloat(state.Load(AT_MEAN));
    if (cache != 0) {
        hold = hold > 0 ? hold - 1 : 0;
        if (state.Load(AT_KIND) == 1) {
            uint tested = max(state.Load(AT_TESTED), 1u);
            uint before = state.Load(AT_BEFORE);
            uint now = counts.Load(SHADED);
            uint found = now > before ? min(now - before, tested) : 0;
            if (float(found) > 1.5 * mean * float(tested) + 32.0) hold = HOLD_FRAMES;
            mean = saturate(mean + (float(found) / float(tested) - mean) * 0.125);
        }
    }
    return hold;
}

groupshared uint g_due[64];
groupshared uint g_front;
groupshared uint g_back;

[RootSignature(RS)]
[numthreads(64, 1, 1)]
void pick(uint3 id : SV_DispatchThreadID, uint lane : SV_GroupIndex) {
    uint n = min(counts.Load(count_at), cap);
    bool inside = id.x < n;
    uint2 cell = 0;
    uint2 slot = 0;
    uint due = 2;
    if (inside) {
        cell = cells.Load2(id.x * 8);
        slot = slots.Load2(id.x * 8);
        float mean;
        due = (hold_now(mean) > 0 || !known_grid() || due_now(cell.x)) ? 1 : 0;
    }
    g_due[lane] = due;
    GroupMemoryBarrierWithGroupSync();
    uint front = 0;
    uint back = 0;
    uint fronts = 0;
    uint backs = 0;
    for (uint k = 0; k < 64; k++) {
        uint d = g_due[k];
        if (d == 1) {
            fronts++;
            if (k < lane) front++;
        } else if (d == 0) {
            backs++;
            if (k < lane) back++;
        }
    }
    if (lane == 0) {
        uint at_front = 0;
        uint at_back = 0;
        if (fronts > 0) work.InterlockedAdd(0, fronts, at_front);
        if (backs > 0) work.InterlockedAdd(4, backs, at_back);
        g_front = at_front;
        g_back = at_back;
    }
    GroupMemoryBarrierWithGroupSync();
    if (!inside) return;
    uint to = due == 1 ? g_front + front : n - 1 - (g_back + back);
    if (to < n) work.Store4(16 + to * 16, uint4(cell, slot));
}

[RootSignature(RS)]
[numthreads(64, 1, 1)]
void put(uint3 id : SV_DispatchThreadID) {
    uint n = min(counts.Load(count_at), cap);
    if (id.x < n) {
        uint4 v = work.Load4(16 + id.x * 16);
        cells.Store2(id.x * 8, v.xy);
        slots.Store2(id.x * 8, v.zw);
    }
    if (id.x != 0) return;
    uint tested = min(work.Load(0), n);
    work.Store2(0, uint2(0, 0));
    args.Store3(0, uint3((tested + 31) / 32, 1, 1));
    float mean;
    uint hold = hold_now(mean);
    bool known = known_grid();
    uint bits = 0;
    for (uint box = 0; box < BOXES; box++) bits |= box_bit(box) << box;
    uint half_now = state.Load(cache * 8);
    state.Store2(cache * 8, uint2(half_now ^ 1, bits));
    if (cache == 0) {
        state.Store3(AT_BEFORE, uint3(counts.Load(SHADED), tested, hold > 0 || !known ? 2 : 1));
    } else {
        state.Store3(AT_KIND, uint3(0, asuint(mean), hold));
    }
}
