// Enables the title's own depth-pyramid test inside `CS_Grass_BatchCull` (`9209777e8face9dd`) for the duration of that single dispatch
// (`render/grass_depth.rs`, `XIAOHU_NATIVE_GRASS_DEPTH=1`, off by default).
//
// `set` runs immediately before `CS_Grass_BatchCull` on the same command list: it reads the first job's view record from the shared
// scene-record buffer (`t0.86` / `u0.185`), verifies it is a main perspective view with frustum culling on and depth culling off,
// resolves a non-zero pyramid slot (from the view itself, from a same-list sibling tree/prop batch culler, or from an explicit fallback
// slot), saves the original words into our scratch ring (`saved`), and sets bit 5 (`32`) in `view+276`.
// `restore` runs immediately after `CS_Grass_BatchCull` and puts the original words back verbatim so no later dispatch sees a changed view.
//
// Made with: pwsh -NoProfile -File native/tools/grass-depth.ps1
#define RS \
    "RootConstants(num32BitConstants=8, b0)," \
    "SRV(t0)," \
    "SRV(t1)," \
    "UAV(u0)," \
    "UAV(u1)"

cbuffer Params : register(b0)
{
    uint slot_byte;
    uint records_len;
    uint has_sib;
    uint fallback_slot;
    uint fallback_off;
    uint pad0;
    uint pad1;
    uint pad2;
};

ByteAddressBuffer jobs : register(t0);
ByteAddressBuffer sib_jobs : register(t1);
RWByteAddressBuffer records : register(u0);
RWByteAddressBuffer saved : register(u1);

static const uint ASKS = 276u;
static const uint SCALE = 280u;
static const uint PYR_A = 924u;
static const uint PYR_B = 928u;
static const uint VIEW_END = 932u;

static const uint FLAG_SHADOW = 2u;
static const uint FLAG_FRUSTUM = 4u;
static const uint FLAG_DEPTH = 32u;
static const uint PLACE_MASK = 0x07FFFFFFu;

bool valid_offset(uint off, uint need, uint limit)
{
    return (off & 3u) == 0u && off <= limit && need <= (limit - off);
}

bool valid_perspective_scale(float s)
{
    return isfinite(s) && s > 0.0f && s < 1000.0f && s != 1.0f;
}

[RootSignature(RS)]
[numthreads(1, 1, 1)]
void set(uint3 dtid : SV_DispatchThreadID)
{
    // Clear active flag first so `restore` is always a no-op if we bail out early.
    saved.Store4(slot_byte, uint4(0u, 0u, 0u, 0u));
    saved.Store(slot_byte + 16u, 0u);

    uint job = jobs.Load(0u);
    if (!valid_offset(job, 12u, records_len))
    {
        return;
    }
    uint view = records.Load(job);
    if (!valid_offset(view, VIEW_END, records_len))
    {
        return;
    }

    uint asks = records.Load(view + ASKS);
    float scale = asfloat(records.Load(view + SCALE));
    // Only touch a main perspective view where frustum culling is active and depth culling is currently off.
    if ((asks & FLAG_DEPTH) != 0u || (asks & FLAG_SHADOW) != 0u || (asks & FLAG_FRUSTUM) == 0u || !valid_perspective_scale(scale))
    {
        return;
    }

    uint p924 = records.Load(view + PYR_A);
    uint p928 = records.Load(view + PYR_B);
    uint new924 = p924;
    uint new928 = p928;

    if ((new924 & PLACE_MASK) == 0u && (new928 & PLACE_MASK) == 0u)
    {
        if (has_sib != 0u)
        {
            uint sjob = sib_jobs.Load(0u);
            if (valid_offset(sjob, 12u, records_len))
            {
                uint sview = records.Load(sjob);
                if (sview != view && valid_offset(sview, VIEW_END, records_len))
                {
                    uint sasks = records.Load(sview + ASKS);
                    float sscale = asfloat(records.Load(sview + SCALE));
                    if ((sasks & FLAG_SHADOW) == 0u && sscale == scale)
                    {
                        uint sp924 = records.Load(sview + PYR_A);
                        uint sp928 = records.Load(sview + PYR_B);
                        if ((sp924 & PLACE_MASK) != 0u || (sp928 & PLACE_MASK) != 0u)
                        {
                            new924 = sp924;
                            new928 = sp928;
                        }
                    }
                }
            }
        }
        if ((new924 & PLACE_MASK) == 0u && (new928 & PLACE_MASK) == 0u && (fallback_slot & PLACE_MASK) != 0u)
        {
            if (fallback_off == PYR_A)
            {
                new924 = fallback_slot & PLACE_MASK;
            }
            else if (fallback_off == PYR_B)
            {
                new928 = fallback_slot & PLACE_MASK;
            }
        }
    }

    // Never set FLAG_DEPTH without a non-zero pyramid slot (else CS_Grass_BatchCull samples HEAP[0]).
    if ((new924 & PLACE_MASK) == 0u && (new928 & PLACE_MASK) == 0u)
    {
        return;
    }

    saved.Store4(slot_byte, uint4(1u, view, asks, p924));
    saved.Store(slot_byte + 16u, p928);
    if (new924 != p924)
    {
        records.Store(view + PYR_A, new924);
    }
    if (new928 != p928)
    {
        records.Store(view + PYR_B, new928);
    }
    records.Store(view + ASKS, asks | FLAG_DEPTH);
}

[RootSignature(RS)]
[numthreads(1, 1, 1)]
void restore(uint3 dtid : SV_DispatchThreadID)
{
    uint4 s0 = saved.Load4(slot_byte);
    if (s0.x == 0u)
    {
        return;
    }
    uint view = s0.y;
    if (!valid_offset(view, VIEW_END, records_len))
    {
        return;
    }
    uint p928 = saved.Load(slot_byte + 16u);
    records.Store(view + ASKS, s0.z);
    records.Store(view + PYR_A, s0.w);
    records.Store(view + PYR_B, p928);
    saved.Store(slot_byte, 0u);
}
