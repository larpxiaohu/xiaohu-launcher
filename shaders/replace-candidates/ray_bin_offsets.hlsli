// The two CS_GenerateRayBinOffsets programs with their serial part spread over the group.
//
// The title: each thread has one id with eight bins. For every bin it takes room in the job list with one
// atomic for the whole wave of 64, then writes that bin's entries (one for 32 rays) one after the other. In
// the game one to four ids are live, so one to four threads write thousands of entries while the card stands
// empty behind them (30 to 42 us on an RTX 4070 in the frame's X-ray, 2 % of the cores at work).
//
// Here the eight counts are read at once, the room for all eight bins is taken with ONE atomic (the same
// numbers: bins in order, inside a bin the ids in order), and every thread of the group writes its share of
// each run of entries. Every entry gets the value and the place it had. With more than one group in a
// dispatch the groups' runs may stand in another order among each other, which the title leaves open too.
//
// The including file gives: RAY_BIN_ROWS (rows of user data) and ray_bin_input().
#include "../replace/view_heap_layout.hlsli"

cbuffer UserData : register(b0, space0)
{
    uint4 ud[RAY_BIN_ROWS];
};

ByteAddressBuffer table_lists : register(t252, space1);
ByteAddressBuffer view_shifts : register(t253, space1);

static const uint MAX_BYTE = 2147483584u;
static const uint MAX_ELEM = 134217727u;

groupshared uint s_count[512]; // rays of [id in the group * 8 + bin]
groupshared uint s_run[512];   // rays of the id's bins before it
groupshared uint s_pre[512];   // entries of the same bin and wave before it
groupshared uint s_wave[16];   // entries of [wave * 8 + bin]
groupshared uint s_base;       // first entry this group has in the job list

uint list_word(uint table, uint b)
{
    return table_lists.Load(min(((table + b) >> 5u) << 2u, MAX_BYTE));
}

struct RayBinInput
{
    uint limit;       // ids there are
    uint rays_per_id; // room each id has in the ray list
    uint counts;      // slot: Buffer<float4>, rays per bin (raw bits in .x)
    uint jobs;        // slot: RWBuffer<float4>, the job list
    uint counter;     // table word: RWByteAddressBuffer, entries taken so far
    uint offsets;     // slot: RWBuffer<float4>, rays before each bin
};

// A constant buffer that may live in the big heap view (bit 31 of its table word).
ByteAddressBuffer constant_view(uint word, out uint base)
{
    const bool heap = (word >> 31u) != 0u;
    base = heap ? (word << 4u) : 0u;
    return ResourceDescriptorHeap[min(heap ? HEAP_VIEW_SLOT : word, NULL_SLOT)];
}

RayBinInput ray_bin_input();
uint ray_bin_first_group();

uint entries_of(uint rays)
{
    return rays != 0u ? ((31u + rays) >> 5u) : 0u;
}

[numthreads(64, 1, 1)]
[WaveSize(32)]
void main(uint3 group_id : SV_GroupID, uint tid : SV_GroupIndex)
{
    const uint id0 = (group_id.x + ray_bin_first_group()) << 6u;
    const uint id = id0 + tid;
    const RayBinInput input = ray_bin_input();
    // (one value for the whole group)
    const uint live = input.limit > id0 ? min(input.limit - id0, 64u) : 0u;
    if (live == 0u)
        return;

    uint k;
    uint rays[8];
    if (tid < live)
    {
        Buffer<float4> counts = ResourceDescriptorHeap[min(input.counts, NULL_SLOT)];
        [unroll] for (k = 0u; k < 8u; ++k)
            rays[k] = asuint(counts[min((id << 3u) + k, MAX_ELEM)].x);
    }
    else
    {
        [unroll] for (k = 0u; k < 8u; ++k)
            rays[k] = 0u;
    }

    RWBuffer<float4> offsets = ResourceDescriptorHeap[min(input.offsets, NULL_SLOT)];
    uint running = 0u;
    [unroll] for (k = 0u; k < 8u; ++k)
    {
        const uint entries = entries_of(rays[k]);
        s_count[tid * 8u + k] = rays[k];
        s_run[tid * 8u + k] = running;
        s_pre[tid * 8u + k] = WavePrefixSum(entries);
        const uint sum = WaveActiveSum(entries);
        if ((tid & 31u) == 0u)
            s_wave[(tid >> 5u) * 8u + k] = sum;
        if (tid < live)
            offsets[min((id << 3u) + k, MAX_ELEM)] = asfloat(running).xxxx;
        running += rays[k];
    }
    GroupMemoryBarrierWithGroupSync();

    uint before[8]; // entries of this group in the bins before
    uint total = 0u;
    [unroll] for (k = 0u; k < 8u; ++k)
    {
        before[k] = total;
        total += s_wave[k] + s_wave[8u + k];
    }
    if (tid == 0u)
    {
        uint base = 0u;
        if (total != 0u)
        {
            const uint word = input.counter;
            const uint shift = view_shifts.Load(min(min(word, 2097151u) << 2u, MAX_BYTE));
            RWByteAddressBuffer counter = ResourceDescriptorHeap[min(word, NULL_SLOT)];
            counter.InterlockedAdd(min(shift, MAX_BYTE), total, base);
        }
        s_base = base;
    }
    GroupMemoryBarrierWithGroupSync();
    if (total == 0u)
        return;

    RWBuffer<float4> jobs = ResourceDescriptorHeap[min(input.jobs, NULL_SLOT)];
    // Few ids: every thread writes each 64th entry of all of them. Many: each its own, as the title does.
    const bool spread = live <= 16u;
    const uint first = spread ? 0u : tid;
    const uint end = spread ? live : min(tid + 1u, live);
    const uint step = spread ? 64u : 1u;
    for (uint t = first; t < end; ++t)
    {
        const uint rays_before_id = (id0 + t) * input.rays_per_id;
        [unroll] for (k = 0u; k < 8u; ++k)
        {
            const uint count = s_count[t * 8u + k];
            const uint entries = entries_of(count);
            const uint at = s_base + before[k] + (t >= 32u ? s_wave[k] : 0u) + s_pre[t * 8u + k];
            const uint ray = rays_before_id + s_run[t * 8u + k];
            for (uint c = spread ? tid : 0u; c < entries; c += step)
            {
                const uint tail = c + 1u == entries ? (count << 27u) : 0u;
                const uint entry = (((c << 5u) + ray) & 0x07ffffffu) | tail;
                jobs[min(at + c, MAX_ELEM)] = asfloat(entry).xxxx;
            }
        }
    }
}
