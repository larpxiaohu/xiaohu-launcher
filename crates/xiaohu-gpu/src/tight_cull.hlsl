// The title's two culling programs of mesh groups with a closer test against
// its depth pyramid (`tight_cull.rs`: why, and how these are bound).
//
// Same inputs, same outputs and the same tests as the title's, but for one:
// the title puts a cube round a group's bounding sphere, along the axes of the
// world, and asks whether that cube's nearest corner lies behind all of the
// pyramid under the rectangle of its eight corners. Here it is the sphere
// itself: its exact outline on the screen (half a pixel wider, for the
// camera's shake) and its exact nearest depth. What the title's drawing would
// show of a group lies in both, so whatever is left out here was hidden by
// what this very frame has already drawn.
//
// Forms (made with `tight_cull/build.ps1`, which must run again after any change here):
//   BATCH=0  CS_BatchCullMeshlets            3b471c122be79b3e
//   BATCH=1  CS_BatchCullBatchCSMeshlets     4fb416369fc50b6e
//   FORM=0   the closer test behind the title's own, in its place: never more
//            groups than the title's keeps.
//   FORM=1   the check: the title's own test decides; what it keeps and what the
//            closer one would keep is counted beside it, in the two halves of the
//            fourth word of the draw's record, which no draw reads.
//   FORM=2   the trial: runs behind the title's own program with its bindings,
//            and writes into a buffer of ours alone what form 1 would have kept.
//   FORM=3   before the title's program: its counts are noted there.
//   FORM=4   behind both: the title's counts and lists against the trial's.
// Forms 2 to 4 write nothing of the title's. They find the buffer by the first
// four dwords of user data, which the title's programs do not use: its slot in the
// view heap, where in it to begin, a number of this trial's own, and the format of
// the title's list.
//
// The heap has an end, and a read past it hangs the card: every index is held
// inside it, as the translation holds it (`xiaohu_shader::emit::view_heap_limit`,
// `view_title_limit`, `heap_view_slot`). Made for a heap of 1,000,000 views;
// `tight_cull.rs` does not bind these with another.
//
// Whatever is not a number keeps the group.

#ifndef BATCH
#define BATCH 0
#endif
#ifndef FORM
#define FORM 0
#endif
#define TITLE_DECIDES (FORM == 1 || FORM == 2)

cbuffer UserData : register(b0, space0) { uint4 ud[3]; };
ByteAddressBuffer table_lists : register(t252, space1);
ByteAddressBuffer view_shifts : register(t253, space1);
ByteAddressBuffer view_strides : register(t255, space1);

static const uint LAST = 0x7FFFFFC0u;
static const uint NULL_SLOT = 1000000u - 1u;
static const uint TITLE_END = NULL_SLOT - 1u - (1u << 17u) - (1u << 18u);
/// The raw view of the title's graphics heap, which a table's word with its top bit set reads through.
static const uint HEAP_VIEW = TITLE_END + 1u;

uint Held(uint slot) { return min(slot, NULL_SLOT); }

struct Constants { uint4 v[4096]; };

/// A raw view: its place in the view heap and the bytes in front of what it names.
struct Raw { uint heap; uint shift; };

uint Moved(uint at, uint shift) { return min(max(at + shift, at), LAST); }

uint Word(uint entry) { return table_lists.Load(min(((ud[1].x + 32u * entry) >> 5) << 2, LAST)); }

uint ShiftOf(uint heap) { return view_shifts.Load(min(min(heap, 2097151u) << 2, LAST)); }

Raw Table(uint entry)
{
    const uint word = Word(entry);
    Raw r;
    if ((word >> 31) != 0) { r.heap = HEAP_VIEW; r.shift = (word << 4) | ((word >> 26) & 12u); }
    else { r.heap = word; r.shift = ShiftOf(word); }
    return r;
}

uint Load1(Raw r, uint at)
{
    ByteAddressBuffer b = ResourceDescriptorHeap[Held(r.heap)];
    return b.Load(Moved(at, r.shift));
}
uint4 Load4(Raw r, uint at) { return uint4(Load1(r, at), Load1(r, at + 4), Load1(r, at + 8), Load1(r, at + 12)); }

/// A buffer the title picks from its heap by number: a raw view, or a constant
/// buffer's where it has no stride.
struct Picked { Raw raw; bool plain; };

Picked Pick(uint word)
{
    Picked p;
    p.raw.heap = min(word & 0x07FFFFFFu, TITLE_END);
    p.raw.shift = ShiftOf(p.raw.heap);
    p.plain = (view_strides.Load(min(min(p.raw.heap, 2097151u) << 2, LAST)) & 0x3FFFFFFFu) != 0;
    return p;
}
uint Get1(Picked p, uint at)
{
    if (p.plain) return Load1(p.raw, at);
    ConstantBuffer<Constants> c = ResourceDescriptorHeap[Held(p.raw.heap)];
    const uint4 four = c.v[at >> 4];
    const uint i = (at >> 2) & 3;
    return i < 2 ? (i == 0 ? four.x : four.y) : (i == 2 ? four.z : four.w);
}
uint4 Get4(Picked p, uint at) { return uint4(Get1(p, at), Get1(p, at + 4), Get1(p, at + 8), Get1(p, at + 12)); }

int Low(uint v) { return int(v << 16) >> 16; }
int High(uint v) { return int(v) >> 16; }
float Byte(uint v) { return mad(asfloat(0x3d020821u), float(v), -1.0); }

// ---------------------------------------------------------------------------
// The constants of a culling: one structure for the two programs' layouts.

struct Cull
{
    float4 view[3];     // rows: view space from the space of the instances
    float4 planes[4];   // the sides of the view, in view space, not of length 1
    float4 clip[4];     // rows: x, y, z, w
    float2 size;        // of the picture whose pyramid it is
    float3 eye;
    float3 towards;     // instead of the eye where the rays are parallel
    float3 origin;
    uint tiles;         // and its whole tiles, two half words
};

#if BATCH
/// A constant view of a table is raw bytes, too: in the heap view, or at the begin of a raw view of its own.
Raw ConstantsAt()
{
    const uint word = Word(6);
    Raw r;
    if ((word >> 31) != 0) { r.heap = HEAP_VIEW; r.shift = word << 4; }
    else { r.heap = word; r.shift = 0; }
    return r;
}
#endif

void Matrix(out float4 rows[4], uint4 a, uint4 b, uint4 c, uint4 d)
{
    // As the title keeps it: what x, y, z and 1 are multiplied with, one after the other.
    const float4 x = asfloat(a), y = asfloat(b), z = asfloat(c), one = asfloat(d);
    rows[0] = float4(x.x, y.x, z.x, one.x);
    rows[1] = float4(x.y, y.y, z.y, one.y);
    rows[2] = float4(x.z, y.z, z.z, one.z);
    rows[3] = float4(x.w, y.w, z.w, one.w);
}

Cull Read()
{
    Cull k;
    float4 view[4], side[4];
#if BATCH
    const Raw s = ConstantsAt();
    Matrix(view, Load4(s, 0x00), Load4(s, 0x10), Load4(s, 0x20), Load4(s, 0x30));
    Matrix(side, Load4(s, 0x40), Load4(s, 0x50), Load4(s, 0x60), Load4(s, 0x70));
    Matrix(k.clip, Load4(s, 0x160), Load4(s, 0x170), Load4(s, 0x180), Load4(s, 0x190));
    k.eye = 0;
    k.towards = asfloat(Load4(s, 0xa0).xyz);
    const uint4 origin = Load4(s, 0xd0);
    k.size = asfloat(uint2(Load1(Table(1), 0x44), Load1(Table(1), 0x48)));
#else
    const Raw t = Table(1);
    Matrix(view, Load4(t, 0x0c), Load4(t, 0x1c), Load4(t, 0x2c), Load4(t, 0x3c));
    Matrix(side, Load4(t, 0x4c), Load4(t, 0x5c), Load4(t, 0x6c), Load4(t, 0x7c));
    Matrix(k.clip, Load4(t, 0x8c), Load4(t, 0x9c), Load4(t, 0xac), Load4(t, 0xbc));
    k.eye = asfloat(Load4(t, 0xe8).xyz);
    k.towards = asfloat(Load4(t, 0xdc).xyz);
    const uint4 origin = Load4(t, 0xcc);
    k.size = asfloat(uint2(Load1(Table(0), 0x44), Load1(Table(0), 0x48)));
#endif
    k.view[0] = view[0]; k.view[1] = view[1]; k.view[2] = view[2];
    k.planes[0] = side[3] + side[0];
    k.planes[1] = side[3] - side[0];
    k.planes[2] = side[3] - side[1];
    k.planes[3] = side[3] + side[1];
    k.origin = asfloat(origin.xyz);
    k.tiles = origin.w;
    return k;
}

// ---------------------------------------------------------------------------
// The tests

/// The title's, against the pyramid: the cube round the sphere.
bool CubeSeen(Cull k, Texture2D<float4> pyramid, float3 c, float r)
{
    float3 lo = float3(1, 1, 0), hi = float3(-1, -1, -1);
    [unroll] for (uint i = 0; i < 8; i++)
    {
        const float4 p = float4(c + r * float3((i & 1) ? 1 : -1, (i & 2) ? 1 : -1, (i & 4) ? 1 : -1), 1);
        const float w = dot(k.clip[3], p), z = dot(k.clip[2], p), o = 1.0 / w;
        const float2 xy = float2(dot(k.clip[0], p), dot(k.clip[1], p)) * o;
        lo.xy = min(lo.xy, xy); hi.xy = max(hi.xy, xy);
        hi.z = max(hi.z, z <= w ? z * o : 1.0);
    }
    if (!(1.0 > hi.z)) return true;
    const float2 full = exp2(floor(log2(k.size * 0.5)));
    const float2 a = floor(full * float2(0.5 * lo.x + 0.5, -0.5 * hi.y + 0.5));
    const float2 b = ceil(full * float2(0.5 * hi.x + 0.5, -0.5 * lo.y + 0.5));
    const float level = max(0.0, ceil(log2(max(b.x - a.x, b.y - a.y))) - 1.0);
    float l = max(0.0, level - 1.0);
    int2 from = int2(floor(a * exp2(-l))), n = int2(ceil(b * exp2(-l))) - from;
    if (n.x > 4 || n.y > 4)
    {
        l = level;
        from = int2(floor(a * exp2(-l))); n = int2(ceil(b * exp2(-l))) - from;
    }
    uint wide, high, levels;
    pyramid.GetDimensions(0, wide, high, levels);
    const int at = min(int(l), int(max(levels, 1u)) - 1);
    float behind = 1.0; // Outside the picture the title reads a border of 0, and so does a load: such a group is kept.
    for (int y = 0; y < min(n.y, 4); y++)
        for (int x = 0; x < min(n.x, 4); x++)
            behind = min(behind, pyramid.Load(int3(from + int2(x, y), at)).x);
    return hi.z >= behind;
}

/// Where a sphere begins and ends in `row / w`: the two planes through the eye
/// that touch it. `w`: its middle's w; `inside`: that, squared, less the
/// sphere's reach.
float2 Outline(float4 row, float4 depth, float3 c, float r, float w, float inside)
{
    const float p = dot(row.xyz, c) + row.w;
    const float3 across = w * row.xyz - p * depth.xyz, turn = cross(row.xyz, depth.xyz);
    const float reach = r * sqrt(max(dot(across, across) - r * r * dot(turn, turn), 0.0));
    const float middle = p * w - r * r * dot(row.xyz, depth.xyz);
    return float2(middle - reach, middle + reach) / inside;
}

/// Whether all of the pyramid's level under the texels `a` to `b` (of level 0) lies in front of `near`.
bool Behind(Texture2D<float4> pyramid, uint2 a, uint2 b, uint level, float near)
{
    a >>= level; b >>= level;
    for (uint y = a.y; y <= b.y; y++)
        for (uint x = a.x; x <= b.x; x++)
            if (!(pyramid.Load(int3(x, y, level)).x > near)) return false;
    return true;
}

/// Ours: the sphere's own outline and its own nearest depth.
bool SphereSeen(Cull k, Texture2D<float4> pyramid, float3 c, float r)
{
    r *= 1.0001;
    const float w = dot(k.clip[3].xyz, c) + k.clip[3].w, s = r * length(k.clip[3].xyz);
    if (!(w > s * 1.001) || !(r > 0.0)) return true;
    const float inside = (w - s) * (w + s);
    const float near = Outline(k.clip[2], k.clip[3], c, r, w, inside).y * 1.00001;
    if (!(near < 1.0) || !(near > 0.0)) return true;
    const float2 xs = Outline(k.clip[0], k.clip[3], c, r, w, inside), ys = Outline(k.clip[1], k.clip[3], c, r, w, inside);
    // In pixels, y down. Half of one for a camera that shakes by as much; the rest
    // for corners the card moves to a 256th of a pixel, and because a pixel whose
    // middle lies on the border of two texels is held by the first of them alone.
    const float2 lo = float2(0.5 * xs.x + 0.5, 0.5 - 0.5 * ys.y) * k.size - 0.51;
    const float2 hi = float2(0.5 * xs.y + 0.5, 0.5 - 0.5 * ys.x) * k.size + 0.51;
    if (!all(hi > 0.0) || !all(lo < k.size) || !all(k.size >= 2.0) || !all(k.size <= 16384.0)) return true;
    const uint2 full = 1u << firstbithigh(uint2(k.size * 0.5));
    const float2 scale = float2(full) / k.size;
    const uint2 a = uint2(max(lo, 0.0) * scale), b = min(uint2(hi * scale), full - 1);
    if (any(a > b)) return true;
    const uint span = max(b.x - a.x, b.y - a.y);
    uint level = span <= 3 ? 0 : firstbithigh(span) - 1;
    if (any((b >> level) - (a >> level) > 3)) level++;
    uint wide, high, levels;
    pyramid.GetDimensions(0, wide, high, levels);
    if (level >= levels) return true;
    if (Behind(pyramid, a, b, level, near)) return false;
    // At most 4 by 4 texels said it may be seen; at most 8 by 8 are asked again.
    return level == 0 || !Behind(pyramid, a, b, level - 1, near);
}

struct Group { float3 c; float r; bool faced; float3 facing; float spread; };

Group Unpack(uint half_radius, uint p, uint q, float3 ax, float3 ay, float3 az, float3 t)
{
    Group g;
    const float reach = float(1u << ((p >> 28) + 7));
    const float unit = reach * asfloat(0x3a000801u);
    const float3 local = float3(mad(unit, float(p & 0xFFFu), -reach), mad(unit, float((p >> 12) & 0xFFFu), -reach),
                                mad(unit, float(q & 0xFFFu), -reach));
    g.c = ax * local.x + ay * local.y + az * local.z + t;
    g.r = max(max(length(ax), length(ay)), length(az)) * f16tof32(half_radius >> 16);
    g.faced = (q >> 14) != 0;
    const float x = Byte((q >> 14) & 63u), y = Byte((q >> 20) & 63u), z = 1.0 - abs(x) - abs(y), over = saturate(-z);
    const float3 n = normalize(float3(x + (x >= 0 ? -over : over), y + (y >= 0 ? -over : over), z));
    g.facing = normalize(ax * n.x + ay * n.y + az * n.z);
    g.spread = Byte(q >> 26);
    return g;
}

#if FORM == 2
/// Whether a group lies so near the limit of one of the title's tests that two
/// programs may round it to different sides: the trial lets those differ, and no
/// others.
bool OnEdge(Cull k, Group g, uint flags, uint pyramid_at)
{
    const float give = 1e-4 * g.r + 1e-5 * (length(g.c) + length(k.eye));
    if ((flags & 1) != 0 && g.faced)
    {
        if ((flags & 8) != 0)
        {
            if (abs(dot(g.facing, k.towards) - g.spread) < 1e-4) return true;
        }
        else
        {
            const float3 d = g.c - k.eye;
            if (abs(dot(d, g.facing) - mad(g.spread, -length(d), g.r)) < give + 1e-5 * length(d)) return true;
        }
    }
    if ((flags & 2) != 0)
    {
        const float4 p = float4(g.c, 1);
        const float4 v = float4(dot(k.view[0], p), dot(k.view[1], p), dot(k.view[2], p), 1);
        [unroll] for (uint i = 0; i < 4; i++)
            if (abs(dot(k.planes[i], v) * rsqrt(dot(k.planes[i], k.planes[i])) + g.r) < give + 1e-5 * length(v)) return true;
    }
    // (Where the title does not ask for a pyramid, none need be there.)
    if ((flags & 4) == 0) return false;
    Texture2D<float4> pyramid = ResourceDescriptorHeap[Held(pyramid_at)];
    return CubeSeen(k, pyramid, g.c, g.r + give) != CubeSeen(k, pyramid, g.c, g.r - give);
}
#endif

/// The title's tests but for the pyramid; `flags`: 1 facing, 2 the view's sides, 4 the pyramid, 8 parallel rays.
bool Wanted(Cull k, Group g, uint flags)
{
    if ((flags & 1) != 0 && g.faced)
    {
        if ((flags & 8) != 0)
        {
            if (!(dot(g.facing, k.towards) > g.spread)) return false;
        }
        else
        {
            const float3 d = g.c - k.eye;
            if (!(dot(d, g.facing) < mad(g.spread, -length(d), g.r))) return false;
        }
    }
    if ((flags & 2) != 0)
    {
        if (!(g.r > 0.0)) return false;
        const float4 p = float4(g.c, 1);
        const float4 v = float4(dot(k.view[0], p), dot(k.view[1], p), dot(k.view[2], p), 1);
        [unroll] for (uint i = 0; i < 4; i++)
            if (!(dot(k.planes[i], v) * rsqrt(dot(k.planes[i], k.planes[i])) >= -g.r)) return false;
    }
    return true;
}

#if FORM >= 2
/// The buffer of ours. In front of a dispatch's part of it 48 words of what came
/// out; then for each of the title's records eight:
/// 0 the count before, 1 the title's rule kept, 2 the closer one would keep,
/// 3 the sum of the entries' marks, 4 and 5 where the list begins and the
/// complement of that (the greatest of each), 6 groups counted without an entry,
/// 7 groups on the edge of a test, kept or not (`OnEdge`).
static const uint RECORDS = 8192u;
RWByteAddressBuffer Ours() { RWByteAddressBuffer r = ResourceDescriptorHeap[Held(ud[0].x)]; return r; }
uint Out(uint word) { return ud[0].y + 4u * word; }
uint Beside(uint record) { return ud[0].y + 192u + 32u * record; }
static const uint JUDGED = 0, GROUPS = 1, CLOSER = 2, GONE = 3, COUNT_DIFFERS = 4, LIST_DIFFERS = 5, ODD_RECORD = 6,
                  OUTSIDE = 7, FIRST_BAD = 8, STAMP = 13, EDGES = 14,
                  UNREAD = 15, BEGINS = 16, SUMS = 17, ONE_GROUP = 18, MORE_GROUPS = 26;
uint Mark(uint entry) { return (entry ^ (entry >> 15)) * 0x9E3779B1u + 1u; }
#endif

/// What the title does with a group that passed: a place in its draw's list.
/// `listed`: false where the title has found no place for the list, and counts alone.
void Keep(uint counts, uint record, uint places, uint entry, uint first, bool closer, bool listed)
{
#if FORM == 2
    RWByteAddressBuffer ours = Ours();
    uint was;
    if ((record & 15u) != 0 || record >= 16u * RECORDS)
    {
        ours.InterlockedAdd(Out(OUTSIDE), 1, was);
        return;
    }
    const uint at = Beside(record >> 4);
    ours.InterlockedAdd(at + 4, 1, was);
    if (closer) ours.InterlockedAdd(at + 8, 1, was);
    if (!listed) { ours.InterlockedAdd(at + 24, 1, was); return; }
    ours.InterlockedAdd(at + 12, Mark(entry), was);
    ours.InterlockedMax(at + 16, first, was);
    ours.InterlockedMax(at + 20, ~first, was);
#else
    RWByteAddressBuffer count = ResourceDescriptorHeap[Held(counts)];
    const uint shift = ShiftOf(counts);
    uint before;
    count.InterlockedAdd(Moved(record, shift), 1, before);
    if (!listed) return;
#if FORM == 1
    // High half: the title's, low half: ours.
    count.InterlockedAdd(Moved(record + 12, shift), closer ? 0x10001u : 0x10000u);
#endif
    RWBuffer<float4> list = ResourceDescriptorHeap[Held(places)];
    list[min(first + before, 134217727u)] = asfloat(entry).xxxx;
#endif
}

#if FORM == 3 || FORM == 4

[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint3 thread : SV_GroupThreadID)
{
    const uint i = group.x * 64u + thread.x;
    if (i >= RECORDS) return;
    const uint counts = Word(BATCH ? 5 : 4), shift = ShiftOf(counts);
    RWByteAddressBuffer title = ResourceDescriptorHeap[Held(counts)];
    RWByteAddressBuffer ours = Ours();
#if FORM == 3
    if (i < 48) ours.Store(Out(i), 0);
    ours.Store4(Beside(i), uint4(title.Load(Moved(i * 16, shift)), 0, 0, 0));
    ours.Store4(Beside(i) + 16, uint4(0, 0, 0, 0));
#else
    if (i == 0) ours.Store(Out(STAMP), ud[0].z);
    const uint4 a = ours.Load4(Beside(i)), b = ours.Load4(Beside(i) + 16);
    const uint after = title.Load(Moved(i * 16, shift)), more = after - a.x;
    if (a.y == 0 && more == 0) return;
    uint was;
    ours.InterlockedAdd(Out(JUDGED), 1, was);
    ours.InterlockedAdd(Out(GROUPS), more, was);
    ours.InterlockedAdd(Out(CLOSER), a.z, was);
    if (a.z == 0) ours.InterlockedAdd(Out(GONE), 1, was);
    bool wrong = false;
    ours.InterlockedAdd(Out(EDGES), b.w, was);
    if (more - a.y + b.w > 2 * b.w) { ours.InterlockedAdd(Out(COUNT_DIFFERS), 1, was); wrong = true; }
    // The words a draw reads beside its count, and the one the check writes.
    if (title.Load(Moved(i * 16 + 4, shift)) != 1 || title.Load(Moved(i * 16 + 8, shift)) != 1
        || title.Load(Moved(i * 16 + 12, shift)) != 0)
    {
        ours.InterlockedAdd(Out(ODD_RECORD), 1, was); wrong = true;
    }
    if (more == a.y && b.z == 0 && b.w == 0)
    {
        // A handle must be of the class of the view under it, and only the processor
        // knows that: the stride words are not kept for a table's entries. Another
        // format than one number of 32 bits is not the list we know: not read, and
        // that is a difference.
        const uint places = Held(Word(BATCH ? 4 : 3)), format = ud[0].w;
        const uint many = min(more, 4096u), from = b.x + a.x;
        uint sum = 0, one = 0;
        if (format == 42u)
        {
            RWBuffer<uint> list = ResourceDescriptorHeap[places];
            one = list.Load(min(from, 134217727u));
            for (uint k = 0; k < many; k++) sum += Mark(list.Load(min(from + k, 134217727u)));
        }
        else if (format == 41u)
        {
            RWBuffer<float> list = ResourceDescriptorHeap[places];
            one = asuint(list.Load(min(from, 134217727u)));
            for (uint k = 0; k < many; k++) sum += Mark(asuint(list.Load(min(from + k, 134217727u))));
        }
        const bool unread = format != 42u && format != 41u, begins = b.x != ~b.y;
        const bool sums = !unread && more <= 4096u && sum != a.w;
        if (unread) ours.InterlockedAdd(Out(UNREAD), 1, was);
        if (begins) ours.InterlockedAdd(Out(BEGINS), 1, was);
        if (sums) ours.InterlockedAdd(Out(SUMS), 1, was);
        if (unread || begins || sums)
        {
            ours.InterlockedAdd(Out(LIST_DIFFERS), 1, was); wrong = true;
            // Best seen in a draw of one group: there our mark says the entry itself.
            const uint tell = more == 1 ? ONE_GROUP : MORE_GROUPS;
            ours.InterlockedMax(Out(tell), i + 1, was);
            if (was == 0)
            {
                ours.Store4(Out(tell + 1), uint4(more, b.x, ~b.y, a.x));
                ours.Store3(Out(tell + 5), uint3(one, sum, a.w));
            }
        }
    }
    if (wrong)
    {
        ours.InterlockedMax(Out(FIRST_BAD), i + 1, was);
        if (was == 0) ours.Store4(Out(FIRST_BAD + 1), uint4(more, a.y, b.x, b.z));
    }
#endif
}

#else

[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint3 thread : SV_GroupThreadID)
{
    uint record, first, entry, flags, index;
    float3 ax, ay, az, t;
    Raw info;
    uint counts, places, pyramid_at;
    bool whole = false;
    const Cull k = Read();

#if BATCH
    const Raw items = Table(2);
    const uint4 item = Load4(items, (ud[1].y + group.x + ud[2].y) << 4);
    const uint draw = ((item.z >> 24) << 10) | (item.y >> 22);
    record = draw * (ud[1].z & 0x03FFFFFFu);
    counts = Word(5);
    Buffer<float4> starts = ResourceDescriptorHeap[Held(Word(0))];
    const uint start = asuint(starts.Load(min(draw, 134217727u)).x);
    if (start == 0xFFFFFFFFu)
    {
        // No place was found for this draw's list: the title counts alone.
        Keep(counts, record, 0, 0, 0, true, false);
        return;
    }
    first = (start << 4) & 0x7FFF0u;
    const Picked instances = Pick(item.y & 0x1FFFFFu);
    const uint at = (item.z & 0xFFFFFFu) << ((item.y & 0x200000u) == 0 ? 4 : 6);
    const float4 m0 = asfloat(Get4(instances, at)), m1 = asfloat(Get4(instances, at + 16)), m2 = asfloat(Get4(instances, at + 32));
    const Picked geometry = Pick(item.x & 0x1FFFFFu);
    info = geometry.raw;
    index = thread.x + (item.w & 0xFFFFu);
    if (index >= (Get1(geometry, 0) & 0x1FFFFu)) return;
    entry = (item.w & 0xFFFF0000u) | index;
    flags = (item.x >> 21) & 7;
    flags |= ((ud[1].z >> 23) | (item.x >> 21)) & 8;
    whole = (flags & 7) == 0;
    const float2 tiles = trunc(float2(m0.w, m1.w) * 0.03125);
    ax = m0.xyz; ay = m1.xyz; az = m2.xyz;
    t = float3((m0.w - k.origin.x - 32.0 * tiles.x) + 32.0 * (tiles.x - float(Low(k.tiles))),
               (m1.w - k.origin.y - 32.0 * tiles.y) + 32.0 * (tiles.y - float(High(k.tiles))), m2.w - k.origin.z);
    places = Word(4);
    pyramid_at = Word(3);
#else
    const Raw constants = Table(1);
    const Picked b = Pick(ud[1].z);
    const uint at = Load1(constants, 0) + (group.x + ud[2].x) * 24;
    const uint4 i0 = Get4(b, at);
    const uint i4 = Get1(b, at + 16);
    const uint size = (i0.y >> 22) & 0xFCu;
    const uint mine = i0.y & 0xFFFFFFu, blend = (i0.z << 4) & 0x0FFFFFF0u;
    const bool rigid = int(i4) >= 0;
    uint many = 0, mask = 0, bits = 0, base = 0;
    if (rigid)
    {
        many = (i0.z >> 22) & 0xFCu;
        mask = 0xFFFFFFFFu >> (24u & ~(i0.z >> 27));
    }
    else
    {
        const uint i5 = Get1(b, at + 20);
        bits = (i5 << 4) & 0x0FFFFFF0u;
        base = ((i5 >> 24) << 8) | (i0.z >> 24);
    }
    if ((i0.y & 0x40000000u) == 0)
    {
        const uint m = Load1(constants, 4) + mine * 48;
        const float4 m0 = asfloat(Get4(b, m)), m1 = asfloat(Get4(b, m + 16)), m2 = asfloat(Get4(b, m + 32));
        ax = m0.xyz; ay = m1.xyz; az = m2.xyz;
        t = float3(m0.w, m1.w, m2.w);
    }
    else
    {
        uint n = i0.w >> 16;
        if (many != 0) n = Get1(b, n * many + blend) & mask;
        const uint m = n * size + (mine << 4);
        const float4 m0 = asfloat(Get4(b, m)), m1 = asfloat(Get4(b, m + 16)), m2 = asfloat(Get4(b, m + 32));
        ax = m0.xyz; ay = m1.xyz; az = m2.xyz;
        t = float3(m0.w - k.origin.x, m1.w - k.origin.y, m2.w - k.origin.z);
        if ((i0.y & 0x80000000u) == 0)
        {
            const float2 tiles = trunc(float2(m0.w, m1.w) * 0.03125);
            t.x = (t.x - 32.0 * tiles.x) + 32.0 * (tiles.x - float(Low(k.tiles)));
            t.y = (t.y - 32.0 * tiles.y) + 32.0 * (tiles.y - float(High(k.tiles)));
        }
        else
        {
            const uint own = Get1(b, m + 0x64);
            t.x += float((Low(own) - Low(k.tiles)) << 5);
            t.y += float((High(own) - High(k.tiles)) << 5);
        }
    }
    const Picked geometry = Pick(i0.x & 0xFFFFFFu);
    info = geometry.raw;
    index = thread.x + (i0.w & 0xFFFFu);
    first = i4 & 0xFFFFFu;
    record = ((i4 >> 20) & 0x3FFu) * (ud[1].y & 0x03FFFFFFu);
    if (index >= (Get1(geometry, 0) & 0x1FFFFu)) return;
    entry = ((i0.w >> 16) << 16) | index;
    flags = i0.x >> 24;
    whole = (flags & 7) == 0;
    if (!rigid)
    {
        // A body: the group hangs on one bone, or on more than one (then it is kept as it is).
        const uint3 head = Get4(geometry, 0).xyz;
        int bone;
        if ((head.x & 0x20000000u) == 0)
        {
            const uint half_at = (((head.x << 4) & 0x001FFFF0u) | 12u) + (head.z << 1) + (head.y << 2) + (index << 1);
            const uint two = Load1(info, half_at & ~3u);
            bone = (half_at & 2u) != 0 ? High(two) : Low(two);
        }
        else bone = int((head.x >> 17) & 0xFFFu);
        if (bone < 0) whole = true;
        else
        {
            uint n = uint(bone);
            if (bits != 0 && bits != 0xFFFFFFFFu)
            {
                n += base;
                const uint word = Load1(b.raw, ((n >> 2) & 0x3FCu) + bits);
                const uint bit = 1u << (n & 15u);
                n &= 0xFFFFF000u;
                if ((word & 0xFFFFu & bit) != 0) n |= (word >> 16) + countbits(word & 0xFFFFu & (bit - 1u)) + 1u;
            }
            const uint m = blend + n * 48;
            const float4 m0 = asfloat(Load4(b.raw, m)), m1 = asfloat(Load4(b.raw, m + 16)), m2 = asfloat(Load4(b.raw, m + 32));
            const float3 x = ax, y = ay, z = az;
            ax = x * m0.x + y * m1.x + z * m2.x;
            ay = x * m0.y + y * m1.y + z * m2.y;
            az = x * m0.z + y * m1.z + z * m2.z;
            t += x * m0.w + y * m1.w + z * m2.w;
        }
    }
    counts = Word(4);
    places = Word(3);
    pyramid_at = Word(2);
#endif

    bool keep = true, closer = true;
    if (!whole)
    {
        const uint at_group = index * 16;
        const Group g = Unpack(Load1(info, at_group + 12), Load1(info, at_group + 20), Load1(info, at_group + 24), ax, ay, az, t);
        keep = Wanted(k, g, flags);
        if (keep && (flags & 4) != 0)
        {
            Texture2D<float4> pyramid = ResourceDescriptorHeap[Held(pyramid_at)];
#if TITLE_DECIDES
            keep = CubeSeen(k, pyramid, g.c, g.r);
            if (keep) closer = SphereSeen(k, pyramid, g.c, g.r);
#else
            keep = CubeSeen(k, pyramid, g.c, g.r);
            if (keep) keep = SphereSeen(k, pyramid, g.c, g.r);
#endif
        }
    }
#if FORM == 2
    if (!whole && (record & 15u) == 0 && record < 16u * RECORDS)
    {
        const uint at_group = index * 16;
        const Group g = Unpack(Load1(info, at_group + 12), Load1(info, at_group + 20), Load1(info, at_group + 24), ax, ay, az, t);
        uint was;
        if (OnEdge(k, g, flags, pyramid_at)) Ours().InterlockedAdd(Beside(record >> 4) + 28, 1, was);
    }
#endif
    if (keep) Keep(counts, record, places, entry, first, closer, true);
}
#endif
