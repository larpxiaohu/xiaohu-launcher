// b1317a69b11072be, compute: CS_VirtualTable_SortJobs_4b56d26d_Wrapped.
// Sorts the words of a job list by their top byte: count, sum up, scatter.
//
// One group of 256 threads does the whole list, and nothing else runs meanwhile (four to six times a frame,
// 10 to 20 us each on an RTX 4070 with 0.4 % of the thread slots in use). Each thread of the title's program
// reads one job, waits for it, counts it, reads the next. Here each thread asks for eight jobs at once and
// then counts them, and the sums are made by the waves, without the title's loop of one thread.
//
// The same jobs land in the same bucket ranges. Which place a job gets INSIDE its bucket is given by the
// order in which the threads reach an atomic, in the title's program as here: it is not the same from one
// run to the next with either.
//
// User data b0 space0: ud[1].y = the view table, ud[1].z = element of the count, ud[2].z = first group.
// Table: +0x00 Buffer<float4> jobs, +0x20 RWBuffer<float4> sorted jobs, +0x40 RWBuffer<float4> counts.
#include "../replace/view_heap_layout.hlsli"

cbuffer UserData : register(b0, space0)
{
    uint4 ud[3];
};

ByteAddressBuffer table_lists : register(t252, space1);

static const uint MAX_BYTE = 2147483584u;
static const uint MAX_ELEM = 134217727u;
static const uint AT_ONCE = 8u;

groupshared uint s_bucket[256]; // jobs in the bucket; then the next free place of the bucket
groupshared uint s_wave[8];

uint list_word(uint table, uint b)
{
    return table_lists.Load(min(((table + b) >> 5u) << 2u, MAX_BYTE));
}

[numthreads(256, 1, 1)]
[WaveSize(32)]
void main(uint3 group_id : SV_GroupID, uint tid : SV_GroupIndex)
{
    const uint table = ud[1u].y;
    const uint first = ((group_id.x + ud[2u].z) << 8u) + tid;

    s_bucket[tid] = 0u;
    RWBuffer<float4> counts = ResourceDescriptorHeap[min(list_word(table, 64u), NULL_SLOT)];
    const uint n = asuint(counts[min(ud[1u].z, MAX_ELEM)].x);
    Buffer<float4> jobs = ResourceDescriptorHeap[min(list_word(table, 0u), NULL_SLOT)];
    GroupMemoryBarrierWithGroupSync();

    uint i;
    uint at;
    float job[AT_ONCE];
    for (at = first; at < n; at += 256u * AT_ONCE)
    {
        [unroll] for (i = 0u; i < AT_ONCE; ++i)
            job[i] = jobs[min(at + 256u * i, MAX_ELEM)].x;
        [unroll] for (i = 0u; i < AT_ONCE; ++i)
            if (at + 256u * i < n)
                InterlockedAdd(s_bucket[asuint(job[i]) >> 24u], 1u);
    }
    GroupMemoryBarrierWithGroupSync();

    const uint count = s_bucket[tid];
    const uint before = WavePrefixSum(count);
    const uint sum = WaveActiveSum(count);
    if ((tid & 31u) == 0u)
        s_wave[tid >> 5u] = sum;
    GroupMemoryBarrierWithGroupSync();

    uint place = before;
    [unroll] for (i = 0u; i < 7u; ++i)
        place += i < (tid >> 5u) ? s_wave[i] : 0u;
    s_bucket[tid] = place;
    GroupMemoryBarrierWithGroupSync();

    if (first >= n)
        return;
    RWBuffer<float4> sorted = ResourceDescriptorHeap[min(list_word(table, 32u), NULL_SLOT)];
    for (at = first; at < n; at += 256u * AT_ONCE)
    {
        [unroll] for (i = 0u; i < AT_ONCE; ++i)
            job[i] = jobs[min(at + 256u * i, MAX_ELEM)].x;
        [unroll] for (i = 0u; i < AT_ONCE; ++i)
        {
            if (at + 256u * i < n)
            {
                uint to;
                InterlockedAdd(s_bucket[asuint(job[i]) >> 24u], 1u, to);
                sorted[min(to, MAX_ELEM)] = job[i].xxxx;
            }
        }
    }
}
