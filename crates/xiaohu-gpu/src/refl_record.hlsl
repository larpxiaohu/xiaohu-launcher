// refl_record.hlsl - writes what the reflections are made of into a buffer the processor reads (crate::refl_record,
// which has the why and the layout). Compiled by D3DCompile (cs_5_1).

#define RS "RootConstants(num32BitConstants=8, b0), DescriptorTable(SRV(t0)), DescriptorTable(SRV(t1)), DescriptorTable(SRV(t2)), DescriptorTable(SRV(t3)), DescriptorTable(UAV(u0)), UAV(u1)"

cbuffer Constants : register(b0)
{
    uint2 size;     // of the images, pixels
    uint first;     // the byte of the first plane this writes; the next ones follow it
    uint stamp;     // written at `stamp_at` when this ran
    uint stamp_at;
    uint known;     // what is there of the inputs: as crate::refl_calm has it (ROUGHNESS, CAMERA with the rays'
                    // lengths); of the upscaler's: 1 the exposure
    uint2 unused;
};

Texture2D<float4> t0_image : register(t0);     // the depth; the upscaler's input
Texture2D<float4> t1_image : register(t1);     // the motion vectors; the exposure
Texture2D<float4> t2_image : register(t2);     // the surface's normal, roughness in w
Texture2D<float4> t3_image : register(t3);     // how far the reflected rays went (x), at half size in the upper left quarter
RWTexture2D<uint> packed : register(u0);       // R9G9B9E5 in 32 bits
RWTexture2D<float4> colours : register(u0);
RWByteAddressBuffer record : register(u1);

uint pack(float3 c)
{
    c = clamp(c, 0.0, 65408.0);
    const float peak = max(c.r, max(c.g, c.b));
    int exponent = max(-16, int(floor(log2(max(peak, 1e-10))))) + 1;
    float scale = exp2(float(exponent - 9));
    uint3 m = uint3(floor(c / scale + 0.5));
    if (max(m.r, max(m.g, m.b)) > 511u)
    {
        exponent += 1;
        scale *= 2.0;
        m = uint3(floor(c / scale + 0.5));
    }
    exponent = min(exponent, 16);
    m = min(m, 511u);
    return peak > 0.0 ? (uint(exponent + 15) << 27) | m.r | (m.g << 9) | (m.b << 18) : 0u;
}

uint place(uint2 at, uint width) { return first + 4u * (at.y * width + at.x); }
uint plane() { return 4u * size.x * size.y; }

void stamped(uint2 at)
{
    if (all(at == 0u))
        record.Store(stamp_at, stamp);
}

// The opaque surfaces: depth, vectors, surfaces, the title's image; then the rays' lengths at half size.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void before(uint3 id : SV_DispatchThreadID)
{
    if (any(id.xy >= size))
        return;
    const uint to = place(id.xy, size.x);
    const int3 at = int3(id.xy, 0);
    record.Store(to, asuint(t0_image.Load(at).x));
    const float2 v = t1_image.Load(at).xy;
    record.Store(to + plane(), f32tof16(v.x) | (f32tof16(v.y) << 16));
    const float4 s = (known & 1u) != 0u ? t2_image.Load(at) : 0.0;
    const uint4 q = uint4(saturate(s) * 255.0 + 0.5);
    record.Store(to + 2u * plane(), q.x | (q.y << 8) | (q.z << 16) | (q.w << 24));
    record.Store(to + 3u * plane(), packed[id.xy]);
    const uint2 halved = (size + 1u) / 2u;
    if (all(id.xy < halved))
        record.Store(place(id.xy, halved.x) + 4u * plane(), (known & 2u) != 0u ? asuint(t3_image.Load(at).x) : 0u);
    stamped(id.xy);
}

// A packed image as it is.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void image(uint3 id : SV_DispatchThreadID)
{
    if (any(id.xy >= size))
        return;
    record.Store(place(id.xy, size.x), packed[id.xy]);
    stamped(id.xy);
}

// A picture written through an unordered access view.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void written(uint3 id : SV_DispatchThreadID)
{
    if (any(id.xy >= size))
        return;
    record.Store(place(id.xy, size.x), pack(colours[id.xy].rgb));
    stamped(id.xy);
}

// The upscaler's input; its exposure at byte 16.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void given(uint3 id : SV_DispatchThreadID)
{
    if (any(id.xy >= size))
        return;
    record.Store(place(id.xy, size.x), pack(t0_image.Load(int3(id.xy, 0)).rgb));
    if (all(id.xy == 0u))
        record.Store(16, (known & 1u) != 0u ? asuint(t1_image.Load(int3(0, 0, 0)).x) : 0u);
    stamped(id.xy);
}
