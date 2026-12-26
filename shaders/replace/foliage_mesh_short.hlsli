// The same program as `main` in foliage_mesh_common.hlsli in another order (build `short-chain/`,
// XIAOHU_REPLACE_SHORT_CHAIN=1): a group is 32 threads, each of which makes four vertices and four triangles,
// and every read is sent as soon as its address is known, those of the four vertices side by side.
//
// Why: an NVIDIA card runs a group of 128 threads as ONE wave of 32 that takes the four quarters one after the
// other, and the group holds the room for its 128 vertices (15 KB of the 48 KB of a core) all that time. In the
// old order the reads of a quarter stand 23 deep behind one another without wind and 60 to 90 with it.
//
//   - The wind at a plant is one value for all its vertices. Four threads a plant work it out, one for each of
//     {this frame, the frame before} x {0.8 of the trunk, its top}, and leave it in group memory.
//   - A wind field asks all its volumes and maps at once and picks afterwards (the old order asks one, decides,
//     asks the next). What is picked is the same.
//   - The branches of a rig bend for both frames in the same turn, and a turn reads the next branch's record
//     while it waits for its own noise.
// The sums are those of the other file, line for line: the picture is the same to the bit.
//
// Rules kept: a vertex that is not drawn is never fetched (geom_vb is a root view without an end); reads made
// without asking first go through heap views, which answer 0 past their end.

#define FOL_MESHLETS 8u     // plants whose wind is held at a time; a group with more takes another round
#define FOL_AT_ONCE  2u     // vertices that bend at a time

groupshared float4 gs_wind1[FOL_MESHLETS * 2u]; // local wind at 0.8 of the trunk, its speed in the world
groupshared float3 gs_wind2[FOL_MESHLETS * 2u]; // local wind at the top
groupshared float2 gs_fade[FOL_MESHLETS * 2u];  // 1 - mask, distance fade
groupshared uint4  gs_seed[FOL_MESHLETS];       // base u, base v, seed (all as bits), 1 = has wind

// ---- The wind state of one frame, read in one go ----

struct WindState
{
    float  interior;    // 0x5c
    float  p0;          // 0x60
    uint   flags;       // 0x8c
    uint   zones;       // 0x00
    float  p1;          // 0x174
    float4 wa0;         // base direction
    float4 wb0;         // height range, g0.xy
    float4 wc0;         // g0.z, warp, g1.xy
    float4 wd0;         // g1.z, gust scale
    float4 we0;         // height blend, terrain origin x
    float2 wf0;         // terrain origin yz
    float4 w100;        // terrain scale, cell x
    float2 w110;        // cell yz
    float  wScale;      // 0x118
    uint   gusts;       // 0x11c
    float  mScale;      // 0x120
    float  gScale;      // 0x124
    float3 lOrig;       // the local volume in use
    float3 lInv;
    float  lSc;
    float3 mOrig;
    float3 mInv;
    float  mSc;
    float3 gOrig;
    float3 gInv;
    float  gSc;
};

// `o`: where the frame's state begins. Both kinds of local volume are read and the flag picks.
WindState read_wind_state(RawView st, uint o)
{
    WindState s;
    float2 w5c = raw_f2(st, o + 0x5cu);
    s.interior = w5c.x;
    s.p0       = w5c.y;
    s.flags    = raw_u1(st, o + 0x8cu);
    s.zones    = raw_u1(st, o + 0x0u);
    s.p1       = raw_f1(st, o + 0x174u);
    s.wa0      = raw_f4(st, o + 0xa0u);
    s.wb0      = raw_f4(st, o + 0xb0u);
    s.wc0      = raw_f4(st, o + 0xc0u);
    s.wd0      = raw_f4(st, o + 0xd0u);
    s.we0      = raw_f4(st, o + 0xe0u);
    s.wf0      = raw_f2(st, o + 0xf0u);
    s.w100     = raw_f4(st, o + 0x100u);
    s.w110     = raw_f2(st, o + 0x110u);
    s.wScale   = raw_f1(st, o + 0x118u);
    s.gusts    = raw_u1(st, o + 0x11cu);
    float2 w120 = raw_f2(st, o + 0x120u);
    s.mScale   = w120.x;
    s.gScale   = w120.y;
    float3 rgbOrig  = raw_f3(st, o + 0x128u);
    float3 rgbInv   = raw_f3(st, o + 0x14cu);
    float  rgbSc    = raw_f1(st, o + 0x15cu);
    float3 rgbaOrig = raw_f3(st, o + 0x1e8u);
    float3 rgbaInv  = raw_f3(st, o + 0x20cu);
    float  rgbaSc   = raw_f1(st, o + 0x21cu);
    bool rgba = ((s.flags >> 2u) & 1u) != 0u;
    s.lOrig    = select(rgba, rgbaOrig, rgbOrig);
    s.lInv     = select(rgba, rgbaInv, rgbInv);
    s.lSc      = select(rgba, rgbaSc, rgbSc);
    s.mOrig    = raw_f3(st, o + 0x188u);
    s.mInv     = raw_f3(st, o + 0x1acu);
    s.mSc      = raw_f1(st, o + 0x1bcu);
    s.gOrig    = raw_f3(st, o + 0x248u);
    s.gInv     = raw_f3(st, o + 0x26cu);
    s.gSc      = raw_f1(st, o + 0x27cu);
    return s;
}

// The two frames have a buffer each, and threads beside each other ask for different ones.
float4 raw_f4_any(RawView r, uint off)
{
    ByteAddressBuffer b = ResourceDescriptorHeap[NonUniformResourceIndex(r.slot)];
    return asfloat(b.Load4(raw_addr(r, off)));
}

float2 raw_f2_any(RawView r, uint off)
{
    ByteAddressBuffer b = ResourceDescriptorHeap[NonUniformResourceIndex(r.slot)];
    return asfloat(b.Load2(raw_addr(r, off)));
}

struct GustRec
{
    float4 gw0;     // p0.xyz, ax1.x
    float4 gw1;     // ax1.yz, gDir.xy
    float4 gw2;     // gDir.z, ax2.xyz
    float2 scAm;
};

GustRec read_gust(RawView b, uint i)
{
    GustRec g;
    uint gb = i * 60u;
    g.gw0  = raw_f4_any(b, gb + 0u);
    g.gw1  = raw_f4_any(b, gb + 16u);
    g.gw2  = raw_f4_any(b, gb + 32u);
    g.scAm = raw_f2_any(b, gb + 52u);
    return g;
}

struct ZoneRec
{
    float3 zOrig;
    float2 zInv;
    float4 zP0;
    float4 zP1;
    float3 zSub;
    float3 zMul;
    float3 zBias;
    float3 zGain;
    uint4  zTail;
};

ZoneRec read_zone(RawView b, uint i)
{
    ZoneRec z;
    uint zb = i * 144u;
    z.zOrig = raw_f3(b, zb + 0u);
    z.zInv  = raw_f2(b, zb + 24u);
    z.zP0   = raw_f4(b, zb + 36u);
    z.zP1   = raw_f4(b, zb + 52u);
    z.zSub  = raw_f3(b, zb + 64u);
    z.zMul  = raw_f3(b, zb + 80u);
    z.zBias = raw_f3(b, zb + 96u);
    z.zGain = raw_f3(b, zb + 112u);
    z.zTail = raw_u4(b, zb + 128u);
    return z;
}

struct WindSlots
{
    RawView gustBuf;
    RawView zoneBuf;
    uint tex3dLocal;
    uint tex3dGlobal;
    uint tex3dMid;
    uint tex3dMask;
    uint tex2dGustScale;
    uint tex2dGustDir;
    uint tex2dGustWave;
    uint tex2dTerrain;
    float matInteriorScale;
};

// eval_wind_field of foliage_mesh_common.hlsli; every read that hangs on the place alone goes out first.
float3 eval_wind_field_short(WindSlots w, WindState s, float3 pos, bool usePrev)
{
    SamplerState smp64 = SamplerDescriptorHeap[64];
    SamplerState smp66 = SamplerDescriptorHeap[66];

    float interiorWeight = lmul(s.interior, w.matInteriorScale);
    bool useRgbaVol = ((s.flags >> 2u) & 1u) != 0u;
    bool useMaskVol = (((s.flags >> 1u) & 1u) != 0u) && (interiorWeight > 0.0f);

    // ---- Where each volume and map is asked.
    float3 lTmp = lmul3(pos - s.lOrig, s.lInv);
    float3 lUvw = lmul3(lTmp, float3(s.lSc, s.lSc, s.lSc));
    float3 lAc  = abs(mad(lTmp, s.lSc, -0.5f));
    float3 gUvw = lmul3(lmul3(pos - s.gOrig, s.gInv), float3(s.gSc, s.gSc, s.gSc));
    float3 mTmp = lmul3(pos - s.mOrig, float3(s.mSc, s.mSc, s.mSc));
    float3 mUvw = lmul3(mTmp, s.mInv);
    float3 mAc  = abs(mad(mTmp, s.mInv, -0.5f));
    float3 g0   = float3(s.wb0.zw, s.wc0.x);
    float3 g1   = float3(s.wc0.zw, s.wd0.x);
    float2 uvS  = lmul2(pos.xy - g1.xy, float2(g1.z, g1.z));
    float2 uvD  = lmul2(pos.xy - g0.xy, float2(g0.z, g0.z));
    float3 tOrig  = float3(s.we0.w, s.wf0.xy);
    float3 tScale = s.w100.xyz;
    float3 tCell  = float3(s.w100.w, s.w110.xy);
    float u = lmul(pos.x - tOrig.x, tScale.y);
    float v = mad(-(pos.y - tOrig.y), tScale.z, 1.0f);

    // ---- All of them at once, with the first gust and the first zone.
    Texture3D<float4> texL   = ResourceDescriptorHeap[NonUniformResourceIndex(w.tex3dLocal)];
    Texture3D<float4> texM   = ResourceDescriptorHeap[w.tex3dMask];
    Texture3D<float4> texG   = ResourceDescriptorHeap[NonUniformResourceIndex(w.tex3dGlobal)];
    Texture3D<float4> texMid = ResourceDescriptorHeap[NonUniformResourceIndex(w.tex3dMid)];
    Texture2D<float4> texGS  = ResourceDescriptorHeap[w.tex2dGustScale];
    Texture2D<float4> texGD  = ResourceDescriptorHeap[w.tex2dGustDir];
    Texture2D<float4> texT   = ResourceDescriptorHeap[w.tex2dTerrain];
    float4 lS      = texL.SampleLevel(smp64, lUvw, 0.0f);
    float  maskS   = texM.SampleLevel(smp64, lUvw, 0.0f).x;
    float3 gS      = texG.SampleLevel(smp64, gUvw, 0.0f).xyz;
    float3 mSample = texMid.SampleLevel(smp64, mUvw, 0.0f).xyz;
    float3 gustS   = texGS.SampleLevel(smp66, uvS, 0.0f).xyz;
    float3 dirS    = texGD.SampleLevel(smp66, uvD, 0.0f).xyz;
    float4 g       = texT.GatherRed(s0, float2(u, v));
    uint tw, th;
    texT.GetDimensions(tw, th);
    uint zStart = usePrev ? s.zones : 0u;
    GustRec gust = read_gust(w.gustBuf, 0u);
    ZoneRec zone = read_zone(w.zoneBuf, zStart);

    float3 wind = float3(0.0f, 0.0f, 0.0f);
    float globalMask = 0.0f;
    float volBlend = 0.0f;

    // Step W1: Local 3D wind volume
    if (lAc.x <= 0.5f && lAc.y <= 0.5f && lAc.z <= 0.5f)
    {
        wind = lS.xyz;
        float edge = max(lAc.x, max(lAc.y, lAc.z)) - 0.5f;
        if (useRgbaVol)
        {
            volBlend = saturate(lmul(-10.0f, edge));
            globalMask = saturate(lmul(lS.w, interiorWeight));
        }
        else
        {
            volBlend = saturate(lmul(-5.0f, edge));
            if (useMaskVol)
            {
                float m = maskS;
                float p0 = s.p0;
                float p1 = s.p1;
                float spd = sqrt(dot3_yxz(wind, wind));
                float invP1 = ieee_rcp(p1);
                float expDen = clamp(mad(-spd, invP1, 2.0f - p0), EPS_MED, 1.0f);
                float t = 1.0f - exp2(lmul(log2(1.0f - m), ieee_rcp(expDen)));
                globalMask = saturate(lmul(t, interiorWeight));
            }
        }
    }

    // Step W2: Global 3D wind volume blend
    if (globalMask > 0.0f)
    {
        float3 gWind = lmul3(gS, float3(s.gScale, s.gScale, s.gScale));
        wind = mad(gWind - wind, globalMask, wind);
        volBlend = 1.0f;
    }

    float4 baseDir = s.wa0;
    float2 hRange  = s.wb0.xy;

    // Step W3: Mid-range 3D wind volume
    if (volBlend < 1.0f)
    {
        if (mAc.x <= 0.5f && mAc.y <= 0.5f && mAc.z <= 0.5f)
        {
            float  mScale  = s.mScale;
            float  hAmt    = mad(hRange.y - hRange.x, saturate(lmul(pos.z, baseDir.w)), hRange.x);
            float3 baseW   = lmul3(baseDir.xyz, float3(hAmt, hAmt, hAmt));
            float3 wSubB   = mad(-hAmt, baseDir.xyz, wind);
            float3 mSubB   = mad(-hAmt, baseDir.xyz, mSample);
            float3 deltaW  = mad(-mSubB, mScale, wSubB);
            float3 basePM  = mad(mScale, mSubB, baseW);
            wind = mad(deltaW, volBlend, basePM);
            volBlend = saturate(lmul(-10.0f, max(mAc.x, max(mAc.y, mAc.z)) - 0.5f));
        }
    }

    // Step W4: 2D Gusts + Terrain-following & Wind Zones
    [branch]
    if (globalMask == 0.0f)
    {
        // W4a: 2D Gust bands
        [branch]
        if (volBlend < 1.0f || !useRgbaVol)
        {
            float3 gustBase = lmul3(gustS, s.wd0.yzw);
            uint numGusts = s.gusts;

            float3 maxContrib = float3(0.0f, 0.0f, 0.0f);
            float3 domDir     = float3(0.0f, 0.0f, 0.0f);
            [branch]
            if (numGusts != 0u)
            {
                float warpAmt = s.wc0.y;
                float2 warp = lmul2(mad(dirS.xy, 2.0f, -1.0f), float2(warpAmt, warpAmt));
                float dLenSq = dot3_yxz(dirS, dirS);
                float invDL = rsqrt(dLenSq);
                float3 dNorm = (dLenSq > EPS_MED) ? lmul3(dirS, float3(invDL, invDL, invDL)) : float3(0.0f, 0.0f, 0.0f);
                Texture2D<float4> texGW = ResourceDescriptorHeap[w.tex2dGustWave];

                uint gustLim = min(numGusts, 256u);
                [loop]
                for (uint i = 0u; i < gustLim; ++i)
                {
                    float4 gw0  = gust.gw0;
                    float4 gw1  = gust.gw1;
                    float4 gw2  = gust.gw2;
                    float2 scAm = gust.scAm;

                    float3 p0   = gw0.xyz;
                    float3 ax1  = float3(gw0.w, gw1.xy);
                    float3 gDir = float3(gw1.zw, gw2.x);
                    float3 ax2  = gw2.yzw;

                    float3 rel = float3((pos.x - p0.x) + warp.x, (pos.y - p0.y) + warp.y, pos.z - p0.z);
                    float uG = dot3_yxz(ax2, rel);
                    float vG = mad(-ax1.z, rel.z, -mad(ax1.x, rel.x, lmul(ax1.y, rel.y)));
                    float2 gUv = lmul2(float2(uG, vG), float2(scAm.x, scAm.x));
                    float3 wv  = texGW.SampleLevel(smp66, gUv, 0.0f).xyz;
                    gust = read_gust(w.gustBuf, i + 1u);    // the next one, while this one's wave is on its way
                    float3 contrib = lmul3(lmul3(lmul3(float3(scAm.y, scAm.y, scAm.y), gustBase), wv), dNorm);

                    maxContrib = max(maxContrib, contrib);
                    domDir.x = select(abs(gDir.x) > abs(domDir.x), gDir.x, domDir.x);
                    domDir.y = select(abs(gDir.y) > abs(domDir.y), gDir.y, domDir.y);
                    domDir.z = select(abs(gDir.z) > abs(domDir.z), gDir.z, domDir.z);
                }
            }
            float gSum = (maxContrib.y + maxContrib.x) + maxContrib.z;
            wind = mad(gSum, domDir, wind);
        }

        // W4b: Terrain height/normal + Wind Zones
        [branch]
        if (volBlend < 1.0f)
        {
            uint numZ = s.zones;
            uint tw16 = ((tw - 1u) & 0xffffu) + 1u;
            uint th16 = ((th - 1u) & 0xffffu) + 1u;
            float fu = frac_exact(mad(float(int(tw16)), u, -0.5f));
            float fv = frac_exact(mad(float(int(th16)), v, -0.5f));
            float gzw = g.z - g.w;
            float gxw = g.x - g.w;
            float gyz = g.y - g.z;
            float top = mad(gzw, fu, g.w);
            float bot = mad(g.y - g.x, fu, g.x);
            float terrainZ = mad(tScale.x, mad(bot - top, fv, top), tOrig.z);

            float dz_gxw = lmul(tCell.z, gxw);
            float dz_gzw = lmul(tCell.z, gzw);
            float dhDy = mad(lmul(tCell.z, gyz - gxw), fu, dz_gxw);
            float dhDxSlope = mad(tCell.z, g.y, mad(-tCell.z, gzw, -lmul(tCell.z, g.x)));
            float dhDx = mad(dhDxSlope, fv, dz_gzw);

            float dx2    = tCell.x + tCell.x;
            float dy2    = tCell.y + tCell.y;
            float negDx2 = lmul(tCell.x, -2.0f);
            float area   = lmul(dy2, dx2);
            float3 tnRaw = float3(lmul(dy2, dhDx), lmul(negDx2, dhDy), -area);
            float invTn = rsqrt(mad(area, area, mad(tnRaw.x, tnRaw.x, lmul(tnRaw.y, tnRaw.y))));
            float3 tn = lmul3(tnRaw, float3(invTn, invTn, invTn));

            float hAmt = mad(hRange.y - hRange.x, saturate(lmul(pos.z, baseDir.w)), hRange.x);
            float3 baseW = lmul3(baseDir.xyz, float3(hAmt, hAmt, hAmt));
            float3 zoneSum = float3(0.0f, 0.0f, 0.0f);

            [branch]
            if (numZ != 0u)
            {
                float aboveBase = pos.z - terrainZ;
                float belowBase = terrainZ - pos.z;
                uint zLim   = min(numZ, 256u);
                [loop]
                for (uint zi = 0u; zi < zLim; ++zi)
                {
                    float3 zOrig = zone.zOrig;
                    float2 zInv  = zone.zInv;
                    float4 zP0   = zone.zP0;
                    float4 zP1   = zone.zP1;
                    float3 zSub  = zone.zSub;
                    float3 zMul  = zone.zMul;
                    float3 zBias = zone.zBias;
                    float3 zGain = zone.zGain;
                    uint4  zTail = zone.zTail;

                    float zWeight = asfloat(zTail.x);
                    float zLodSc  = asfloat(zTail.y);
                    uint  zNormMd = zTail.z;
                    uint  zTexIdx = zTail.w;

                    float zu = lmul(pos.x - zOrig.x, zInv.x);
                    float zv = mad(-(pos.y - zOrig.y), zInv.y, 1.0f);
                    float zLod = lmul(pos.z - zOrig.z, zLodSc);

                    Texture2D<float4> texZ = ResourceDescriptorHeap[NonUniformResourceIndex(heap_slot(zTexIdx))];
                    float3 zs = texZ.SampleLevel(smp64, float2(zu, zv), zLod).xyz;
                    zone = read_zone(w.zoneBuf, zStart + zi + 1u);  // the next one, while this one's map is on its way
                    float3 zv3 = mad(saturate(lmul3(zs - zSub, zMul)), zGain, zBias);

                    if (zNormMd == 1u)
                    {
                        float lsq = mad(zv3.x, zv3.x, lmul(zv3.y, zv3.y));
                        float inv = select(lsq > EPS_SMALL, rsqrt(lsq), 0.0f);
                        zv3.xy = lmul2(zv3.xy, float2(inv, inv));
                    }
                    else if (zNormMd == 2u)
                    {
                        float lsq = dot3_yxz(zv3, zv3);
                        float inv = select(lsq > EPS_SMALL, rsqrt(lsq), 0.0f);
                        zv3 = lmul3(zv3, float3(inv, inv, inv));
                    }

                    float above = saturate(lmul(aboveBase - zP1.y, zP1.z));
                    float below = saturate(lmul(belowBase + zP0.w, zP1.x));
                    float wXY   = select(above > 0.0f, lmul(zP0.y, above), lmul(zP0.x, below));
                    float wZ1   = 1.0f - max(above, below);
                    float wAll  = lmul(zWeight, select(above < 1.0f, 1.0f, 0.0f));

                    zoneSum.x = mad(lmul(wXY, zv3.x), wAll, zoneSum.x);
                    zoneSum.y = mad(lmul(wXY, zv3.y), wAll, zoneSum.y);
                    zoneSum.z = mad(lmul(lmul(zP0.z, zv3.z), wZ1), wAll, zoneSum.z);
                }
            }
            float3 totalW = zoneSum + baseW;

            // Project onto terrain tangent plane
            float dN = dot3_yxz(tn, totalW);
            float3 proj = mad(tn, -dN, totalW);
            float pLenSq = dot3_yxz(proj, proj);
            float3 aligned = float3(0.0f, 0.0f, 0.0f);
            if (pLenSq > EPS_MED)
            {
                float invP = rsqrt(pLenSq);
                float twLen = sqrt(dot3_xyz(totalW, totalW));
                aligned = lmul3(lmul3(proj, float3(invP, invP, invP)), float3(twLen, twLen, twLen));
            }

            float3 hCfg = s.we0.xyz;
            float hBlend = lmul(saturate(lmul((terrainZ - pos.z) + hCfg.x, hCfg.y)), hCfg.z);
            float3 tWind = mad(aligned - totalW, hBlend, totalW);
            wind = mad(wind - tWind, volBlend, tWind);
        }
    }

    return wind;
}

// ---- One bend of one branch, in two halves: what it asks, and what it makes of the answers ----

struct BranchRec
{
    uint   w0;
    uint   w12;
    uint   w16;
    uint   w20;
    uint   w24;
    float  w28;
    float3 axA;
    float3 axB;
};

BranchRec read_branch(RawView rigBuf, uint bIdx)
{
    uint bOff = bIdx * 80u;
    uint4  bHdr0 = raw_u4(rigBuf, bOff + 0u);  // bW0, _, _, bW12
    uint4  bHdr1 = raw_u4(rigBuf, bOff + 16u); // bW16, bW20, bW24, bW28
    float4 bAx0  = raw_f4(rigBuf, bOff + 32u); // bAxA.xyz, bAxB.x
    float2 bAx1  = raw_f2(rigBuf, bOff + 48u); // bAxB.yz
    BranchRec r;
    r.w0  = bHdr0.x;
    r.w12 = bHdr0.w;
    r.w16 = bHdr1.x;
    r.w20 = bHdr1.y;
    r.w24 = bHdr1.z;
    r.w28 = asfloat(bHdr1.w);
    r.axA = bAx0.xyz;
    r.axB = float3(bAx0.w, bAx1);
    return r;
}

struct BranchAnswer
{
    float  curveR;
    float2 nA;      // noise at the first frequency
    float2 nB;      // and at the second
};

BranchAnswer ask_branch(uint tex1dCurve, uint tex2dNoise, uint w16, uint w20, float wLen, float timeCycles, float2 uvB, float2 rDir)
{
    Texture1D<float4> tex1d = ResourceDescriptorHeap[tex1dCurve];
    Texture2D<float4> tex2dN = ResourceDescriptorHeap[tex2dNoise];
    SamplerState smp65 = SamplerDescriptorHeap[65];
    SamplerState smp67 = SamplerDescriptorHeap[67];
    float spdLo = f16tof32(w16 & 0xffffu);
    float spdHi = f16tof32(w16 >> 16u);
    float spdSpan = spdHi - spdLo;
    float spdU = saturate(lmul(wLen - spdLo, ieee_rcp(spdSpan)));
    float freq0 = lmul(mad(f16tof32(w20 & 0xffffu), CENTI, 0.0f), timeCycles);
    float freq1 = lmul(mad(f16tof32(w20 >> 16u), CENTI, 0.0f), timeCycles);
    BranchAnswer a;
    a.curveR = tex1d.SampleLevel(smp65, spdU, 0.0f).x;
    a.nA = tex2dN.SampleLevel(smp67, mad(freq0, rDir, uvB), 0.0f).xy;
    a.nB = tex2dN.SampleLevel(smp67, mad(freq1, rDir, uvB), 0.0f).xy;
    return a;
}

// The frame R0..R2 a branch hands on, and the way its vertices have gone so far.
struct Bend
{
    float3 R0;
    float3 R1;
    float3 R2;
    float3 disp;
};

void bend_branch(inout Bend b, BranchRec r, BranchAnswer a, float tVal, float fade, float lvlMask, float3 w1Dir, bool handOn)
{
    float bLen    = max(f16tof32(r.w0 >> 16u), EPS_SMALL);
    uint curveIdx = (r.w0 >> 8u) & 7u;
    float fadeAmt = mad(f16tof32(r.w12 >> 16u), fade, 0.0f);
    float amp = lmul(fadeAmt, a.curveR);

    float turbLo = f16tof32(r.w24 & 0xffffu);
    float turbHi = f16tof32(r.w24 >> 16u);
    float turbAmp = mad(amp, turbHi - turbLo, turbLo);
    float windAmp = lmul(amp, r.w28);

    float3 A = float3(dot3_xyz(b.R0, r.axA), dot3_xyz(b.R1, r.axA), dot3_xyz(b.R2, r.axA));
    float3 B = float3(dot3_xyz(b.R0, r.axB), dot3_xyz(b.R1, r.axB), dot3_xyz(b.R2, r.axB));
    float3 C = cross_exact(A, B);

    float swayA = mad(dot3_yxz(A, w1Dir), windAmp, lmul(mad((a.nB.x - a.nA.x) * 2.0f, amp, mad(a.nA.x, 2.0f, -1.0f)), turbAmp));
    float swayB = mad(dot3_yxz(B, w1Dir), windAmp, lmul(mad((a.nB.y - a.nA.y) * 2.0f, amp, mad(a.nA.y, 2.0f, -1.0f)), turbAmp));

    float sA, sB;
    float3 bDisp = eval_cantilever_disp(A, B, C, tVal, bLen, curveIdx, swayA, swayB, sA, sB);
    b.disp = mad(bDisp, lvlMask, b.disp);

    if (handOn)
    {
            float3 rawNA = mad(-sA, C, A);
            float3 rawNB = mad(-sB, C, B);
            float3 rawNC = mad(sB, B, mad(sA, A, C));
            float invNA = rsqrt(dot3_yxz(rawNA, rawNA));
            float invNB = rsqrt(dot3_yxz(rawNB, rawNB));
            float invNC = rsqrt(dot3_yxz(rawNC, rawNC));
            float3 nA = lmul3(rawNA, float3(invNA, invNA, invNA));
            float3 nB = lmul3(rawNB, float3(invNB, invNB, invNB));
            float3 nC = lmul3(rawNC, float3(invNC, invNC, invNC));
        b.R0 = float3(nA.x, nB.x, nC.x);
        b.R1 = float3(nA.y, nB.y, nC.y);
        b.R2 = float3(nA.z, nB.z, nC.z);
    }
}

// ---- The trunk's own record (used where the distance fade is under 1) ----

struct TrunkRec
{
    uint   rW12, rW16, rW20, rW24;
    float  rW28;
    float3 rAxA, rAxB, rOrig, rAxis;
};

TrunkRec read_trunk(RawView rigBuf, uint rootRigIdx)
{
    uint rOff = rootRigIdx * 80u;
    uint rW12, rW16, rW20, rW24;
    float rW28;
    float3 rAxA, rAxB, rOrig, rAxis;
    uint rEnd = rOff + 76u;
    uint rShiftedEnd = rEnd + rigBuf.shift;
    if (rOff <= MAX_BYTE - 76u && rShiftedEnd >= rEnd && rShiftedEnd <= MAX_BYTE)
    {
        uint4  rQ1 = raw_u4(rigBuf, rOff + 12u); // rW12, rW16, rW20, rW24
        float4 rQ2 = raw_f4(rigBuf, rOff + 28u); // rW28, rAxA.xyz
        float4 rQ3 = raw_f4(rigBuf, rOff + 44u); // rAxB.xyz, rOrig.x
        float4 rQ4 = raw_f4(rigBuf, rOff + 60u); // rOrig.yz, rAxis.xy
        float  rAxisZ = raw_f1(rigBuf, rOff + 76u);

        rW12  = rQ1.x;
        rW16  = rQ1.y;
        rW20  = rQ1.z;
        rW24  = rQ1.w;
        rW28  = rQ2.x;
        rAxA  = rQ2.yzw;
        rAxB  = rQ3.xyz;
        rOrig = float3(rQ3.w, rQ4.xy);
        rAxis = float3(rQ4.zw, rAxisZ);
    }
    else
    {
        rW12  = raw_u1(rigBuf, rOff + 12u);
        rW16  = raw_u1(rigBuf, rOff + 16u);
        rW20  = raw_u1(rigBuf, rOff + 20u);
        rW24  = raw_u1(rigBuf, rOff + 24u);
        rW28  = raw_f1(rigBuf, rOff + 28u);
        rAxA  = float3(raw_f1(rigBuf, rOff + 32u), raw_f1(rigBuf, rOff + 36u), raw_f1(rigBuf, rOff + 40u));
        rAxB  = float3(raw_f1(rigBuf, rOff + 44u), raw_f1(rigBuf, rOff + 48u), raw_f1(rigBuf, rOff + 52u));
        rOrig = float3(raw_f1(rigBuf, rOff + 56u), raw_f1(rigBuf, rOff + 60u), raw_f1(rigBuf, rOff + 64u));
        rAxis = float3(raw_f1(rigBuf, rOff + 68u), raw_f1(rigBuf, rOff + 72u), raw_f1(rigBuf, rOff + 76u));
    }
    TrunkRec t;
    t.rW12 = rW12;
    t.rW16 = rW16;
    t.rW20 = rW20;
    t.rW24 = rW24;
    t.rW28 = rW28;
    t.rAxA = rAxA;
    t.rAxB = rAxB;
    t.rOrig = rOrig;
    t.rAxis = rAxis;
    return t;
}

uint stream_at(uint desc, uint vIdx)
{
    return ((desc >> 3u) & 60u) * vIdx + ((desc >> 7u) & 0x01fffffcu);
}

// Which plant and which meshlet stand at `linearIdx` of the draw: from the list the title's cull left, or by counting.
void find_entry(uint linearIdx, uint rootConst0, uint totalBatchMeshlets, uint batchEntry, uint listSlotWord, uint meshletCount,
    out uint instEntryIdx, out uint meshletIdx)
{
    instEntryIdx = (meshletCount != 0u) ? (linearIdx / meshletCount) : 0u;
    meshletIdx   = (meshletCount != 0u) ? (linearIdx % meshletCount) : 0u;
#if !FOLIAGE_SKINNED
    uint packedIndir = 0xffffffffu;
    [branch]
    if ((rootConst0 & 0x10000000u) != 0u)
    {
        uint chunk = batchEntry & 0x7fffu;
        bool viaTable = (rootConst0 & 0x08000000u) != 0u;
        [branch]
        if (!viaTable || (chunk != 0x7fffu))
        {
            uint clampedIdx = select((rootConst0 >> 29u) != 0u, min(totalBatchMeshlets - 1u, linearIdx), linearIdx);
            uint indirSlot = heap_slot(select(viaTable, listSlotWord, rootConst0 & 0x3ffu));
            uint indirIdx  = select(viaTable, (chunk << 4u) + clampedIdx, ((rootConst0 >> 6u) & 0x001ffff0u) + linearIdx);
            Buffer<float4> indirBuf = ResourceDescriptorHeap[indirSlot];
            packedIndir = asuint(indirBuf.Load(min(indirIdx, MAX_ELEMENT)).x);
        }
    }
    if (int(packedIndir) > -1)
    {
        instEntryIdx = packedIndir >> 16u;
        meshletIdx   = packedIndir & 0xffffu;
    }
#endif
}

// ---- One place in the list of plants: which plant, which meshlet, how big ----

struct Entry
{
    uint2 mHdr;
    uint  instEntryIdx;
    uint  instPack;
};

struct Vtx
{
    uint2  pos;
    uint   nt;
    uint3  fol;
    uint   col;
    uint2  uv;
#if FOLIAGE_SKINNED
    uint   bw;
    uint4  bi;
#endif
};

#if FOLIAGE_SKINNED
// The three rows of the four bones, `b`: where each begins. A bone counts only if all before it have a weight.
void blend_bones(float4 m[12], float4 bw, out float4 row0, out float4 row1, out float4 row2)
{
    float4 bw0 = float4(bw.x, bw.x, bw.x, bw.x);
    row0 = lmul1_4(bw0, m[0]);
    row1 = lmul1_4(bw0, m[1]);
    row2 = lmul1_4(bw0, m[2]);
    bool two   = ord_ne_zero(bw.y);
    bool three = two && ord_ne_zero(bw.z);
    bool four  = three && ord_ne_zero(bw.w);
    row0 = select(two, mad(m[3], bw.y, row0), row0);
    row1 = select(two, mad(m[4], bw.y, row1), row1);
    row2 = select(two, mad(m[5], bw.y, row2), row2);
    row0 = select(three, mad(m[6], bw.z, row0), row0);
    row1 = select(three, mad(m[7], bw.z, row1), row1);
    row2 = select(three, mad(m[8], bw.z, row2), row2);
    row0 = select(four, mad(m[9], bw.w, row0), row0);
    row1 = select(four, mad(m[10], bw.w, row1), row1);
    row2 = select(four, mad(m[11], bw.w, row2), row2);
}
#endif

[outputtopology("triangle")]
[numthreads(32, 1, 1)]
void main(
    uint lane : SV_GroupIndex,
    uint3 gid3 : SV_GroupID,
    out vertices VertexOut verts[128],
    out indices uint3 tris[128])
{
    uint gid = gid3.x;
    uint tid = lane * 4u;
    uint udShift = XIAOHU_HOST_ZERO(ud[4].y);
    uint4 ud2 = ud[2u + udShift];
    uint4 ud3 = ud[3u + udShift];
    uint t0Base = ud2.x;
    uint t1Base = ud2.y;
    uint t2Base = ud2.z;
    uint rootConst0 = ud3.y;
    uint batchShift = rootConst0 >> 29u;

    // Read 1 and 2: the tables, where each view begins, the vertex buffer's head.
    RawView meshletBuf  = make_raw(table_entry(t1Base, T1_MESHLETS));
    RawView drawParams  = make_raw(table_entry(t1Base, T1_DRAW_PARAMS));
    RawView instPackBuf = make_raw(table_entry(t1Base, T1_INST_PACK));
    CbvView viewCb      = make_cbv(table_entry(t1Base, T1_VIEW_CB));
    RawView currMatBuf  = make_raw(table_entry(t1Base, T1_CURR_MATS));
    RawView prevMatBuf  = make_raw(table_entry(t1Base, T1_PREV_MATS));
    RawView passCb      = make_raw(table_entry(t1Base, T1_PASS_CB));
    RawView visMaskBuf  = make_raw(table_entry(t1Base, T1_VIS_MASK));
    RawView rigBuf      = make_raw(table_entry(t1Base, T1_RIGS));
    RawView matTable    = make_raw(table_entry(t0Base, 0x0b20u));
    RawView globalBuf   = make_raw(table_entry(t0Base, 0x0640u));
    RawView batchTable  = make_raw(table_entry(t0Base, 0x0ac0u));
    RawView folMatBuf   = make_raw(table_entry(t0Base, 0x0320u));
    uint tex1dCurve     = tex_slot(table_entry(t1Base, T1_CURVE_1D));
    uint tex2dNoise     = tex_slot(table_entry(t0Base, 0x0f00u));
    CbvView materialCb  = make_cbv(table_entry(t2Base, 0u));
    RawView timeBuf     = make_raw(table_entry(t0Base, 0x06e0u));
#if FOLIAGE_SKINNED
    RawView skinInfoBuf  = make_raw(table_entry(t1Base, T1_SKIN_INFO));
    RawView currBoneIdxB = make_raw(table_entry(t1Base, T1_CURR_BONES));
    RawView prevBoneIdxB = make_raw(table_entry(t1Base, T1_PREV_BONES));
    RawView bonePalette  = make_raw(table_entry(t0Base, 0x00a0u));
    uint bwDesc = geom_vb.Load(0x18u);
    uint biDesc = geom_vb.Load(0x20u);
#endif
    uint4 vbDesc = geom_vb.Load4(0u);
    uint colDesc = geom_vb.Load(0x30u);
    float4 q0    = asfloat(geom_vb.Load4(0x60u));
    float4 q1    = asfloat(geom_vb.Load4(0x70u));

    // Read 3: the views' heads.
    uint2 meshletMeta = raw_u2(meshletBuf, 0u);
    uint  hdr0        = raw_u1(meshletBuf, 12u);
    uint  matRowIdx   = raw_u1(drawParams, 0x14u);
    float windDisableF = raw_f1(drawParams, 0u);
    uint  seedMode    = raw_u1(drawParams, 0x24u);
    uint2 dp28        = raw_u2(drawParams, 0x28u);
    float2 mvScale    = raw_f2(passCb, 0x44u);
    float  fadeScale  = raw_f1(globalBuf, 0x07f0u);
    float2 times      = raw_f2(timeBuf, 0x608u);        // this frame, the frame before
    uint4 camCellRaw  = cbv_u4(viewCb, 0xd0u);
    float3 windOrigin = cbv_f4(viewCb, 0xc0u).xyz;
    float4 matLeaf0   = cbv_f4(materialCb, 0x50u);
    float4 matLeaf1   = cbv_f4(materialCb, 0x60u);
    float4 matLeaf2   = cbv_f4(materialCb, 0x70u);
    uint rigBytes;
    {
        ByteAddressBuffer rigB = ResourceDescriptorHeap[XIAOHU_SIZE_SLOT(rigBuf.slot)];
        rigB.GetDimensions(rigBytes);
    }
    uint  rootRigIdx  = (max(rigBytes, rigBuf.shift) - rigBuf.shift) / 80u - 1u;
    uint  rootRigWord0 = raw_u1(rigBuf, rootRigIdx * 80u);
#if FOLIAGE_SKINNED
    uint2 defBones    = raw_u2(skinInfoBuf, 0x30u);
#endif
    bool viaTable = (rootConst0 & 0x08000000u) != 0u;
    uint batchEntry = 0u;
    uint listSlotWord = 0u;
    [branch]
    if (viaTable)
    {
        batchEntry   = raw_u1(batchTable, (rootConst0 << 2u) & 0x1ffffffcu);
        listSlotWord = raw_u1(globalBuf, 0x07f8u);
    }
    float3 camOff = asfloat(camCellRaw.xyz);
    float2 cellXY = float2(float(int(camCellRaw.w << 16u) >> 16), float(int(camCellRaw.w) >> 16));

    uint meshletCount = meshletMeta.x & 0x0001ffffu;
    uint primBaseByte = ((meshletMeta.x << 4u) & 0x001ffff0u) | 12u;
    uint vIdxBaseByte = primBaseByte + (meshletMeta.y << 2u);

    // Which meshlet of the group a vertex and a triangle belong to. Places 0 to 3: this thread's four; 4 to 7: the
    // first of each quarter, whose sizes count for the quarter; 8: the plant whose wind this thread works out.
#if FOLIAGE_SKINNED
    uint totalBatchMeshlets = select((batchShift != 0u) && viaTable, batchEntry >> 15u, 0u);
#else
    bool listed = (rootConst0 & 0x10000000u) != 0u;
    uint totalBatchMeshlets = select((batchShift != 0u) && viaTable && listed, batchEntry >> 15u, 0u);
#endif
    uint baseMeshlet = gid << batchShift;
    uint maxV = (hdr0 & 0x7fu) + 1u;
    uint maxP = ((hdr0 >> 7u) & 0x7fu) + 1u;
    uint vertSub[4];
    uint primSub[4];
    [unroll]
    for (uint k = 0u; k < 4u; ++k)
    {
        vertSub[k] = select(batchShift != 0u, (tid + k) / maxV, 0u);
        primSub[k] = select(batchShift != 0u, (tid + k) / maxP, 0u);
    }

    // Read 4 to 6: the list of what is left after the cull, the meshlets' heads, the plants.
    Entry e[8];
    [branch]
    if (batchShift == 0u)
    {
        Entry one;
        uint instMeshlet;
        find_entry(gid, rootConst0, 0u, batchEntry, listSlotWord, meshletCount, one.instEntryIdx, instMeshlet);
        one.mHdr = raw_u2(meshletBuf, 12u + (instMeshlet << 4u));
        one.instPack = raw_u1(instPackBuf, one.instEntryIdx * 4u);
        [unroll]
        for (uint k = 0u; k < 8u; ++k)
        {
            e[k] = one;
        }
    }
    else
    {
        uint meshlet[8];
        [unroll]
        for (uint k = 0u; k < 8u; ++k)
        {
            uint sub = (k < 4u) ? vertSub[k & 3u] : (((k - 4u) * 32u) / maxV);
            find_entry(baseMeshlet + sub, rootConst0, totalBatchMeshlets, batchEntry, listSlotWord, meshletCount, e[k].instEntryIdx, meshlet[k]);
        }
        [unroll]
        for (uint k = 0u; k < 8u; ++k)
        {
            e[k].mHdr = raw_u2(meshletBuf, 12u + (meshlet[k] << 4u));
            e[k].instPack = raw_u1(instPackBuf, e[k].instEntryIdx * 4u);
        }
    }
    uint matWord = raw_u1(matTable, matRowIdx * 48u + 36u);
    uint folMatOff = (matWord & 0xffffu) * 76u;

    // The sizes each quarter of 32 goes by, as its first thread saw them.
    uint groupSpan = select(batchShift != 0u, min(baseMeshlet + (1u << batchShift), totalBatchMeshlets) - baseMeshlet, 1u);
    uint2 quarter[4];
    uint emitVerts = 0u;
    uint emitPrims = 0u;
    [unroll]
    for (uint q = 0u; q < 4u; ++q)
    {
        uint wv = groupSpan * ((e[4u + q].mHdr.x & 0x7fu) + 1u);
        uint wp = groupSpan * (((e[4u + q].mHdr.x >> 7u) & 0x7fu) + 1u);
        bool valid = (wv != 0u) && (wp != 0u) && (wv <= 128u) && (wp <= 128u);
        quarter[q] = select(valid, uint2(wv, wp), uint2(0u, 0u));
        emitVerts = max(emitVerts, quarter[q].x);
        emitPrims = max(emitPrims, quarter[q].y);
    }
    SetMeshOutputCounts(emitVerts, emitPrims);
    if (emitVerts == 0u || emitPrims == 0u)
    {
        return;
    }
    // This thread's four stand in one quarter.
    uint2 mine = (lane < 8u) ? quarter[0] : ((lane < 16u) ? quarter[1] : ((lane < 24u) ? quarter[2] : quarter[3]));
    uint waveVerts = mine.x;
    uint wavePrims = mine.y;
    bool waveValid = waveVerts != 0u;

    bool active[4];
    uint vertStart[4];
    uint viByte[4];
    uint viWord[4];
    uint packedPrim[4];
    uint totalPrims[4];
    uint instIdx[4];
    uint instColorPacked[4];
    uint instExtraPacked[4];
    uint visWord[4];
#if FOLIAGE_SKINNED
    uint cBoneBase[4];
    uint pBoneBase[4];
#endif
    [unroll]
    for (uint k = 0u; k < 4u; ++k)
    {
        uint g = tid + k;
        uint2 mHdr = e[k].mHdr;
        uint vertsPerM = (mHdr.x & 0x7fu) + 1u;
        uint primsPerM = ((mHdr.x >> 7u) & 0x7fu) + 1u;
        vertStart[k] = ((mHdr.x << 2u) & 0x10000u) | (mHdr.y & 0xffffu);
        uint primStart = ((mHdr.x << 1u) & 0x10000u) | (mHdr.y >> 16u);
        uint vIdxByteOff = vIdxBaseByte + (vertStart[k] << 1u);
        totalPrims[k] = groupSpan * primsPerM;
        active[k] = waveValid && (g < groupSpan * vertsPerM) && (g < waveVerts);
        viByte[k] = vIdxByteOff + ((g - vertsPerM * vertSub[k]) << 1u);
        viWord[k] = raw_u1(meshletBuf, viByte[k] & 0x7ffffffcu);
        packedPrim[k] = raw_u1(meshletBuf, primBaseByte + ((primStart + (g - primsPerM * primSub[k])) << 2u));
        instIdx[k] = e[k].instPack & 0xffffu;
        instColorPacked[k] = raw_u1(currMatBuf, instIdx[k] * 64u + 52u);
        instExtraPacked[k] = raw_u1(currMatBuf, instIdx[k] * 64u + 60u);
        visWord[k] = raw_u1(visMaskBuf, (instIdx[k] >> 5u) << 2u);
#if FOLIAGE_SKINNED
        cBoneBase[k] = raw_u1(currBoneIdxB, instIdx[k] * 4u);
        pBoneBase[k] = raw_u1(prevBoneIdxB, instIdx[k] * 4u);
#endif
    }
    uint folFlags = raw_u1(folMatBuf, folMatOff + 0x48u);
    float fadeStart    = lmul(fadeScale, raw_f1(folMatBuf, folMatOff + 52u));
    float fadeInvRange = raw_f1(folMatBuf, folMatOff + 60u);
    float rootRigHeight = f16tof32(rootRigWord0 >> 16u);
    bool stillDraw = ord_ne_zero(windDisableF) || ((folFlags & 1u) != 0u);

    // Read 7: the vertices' streams.
    Vtx v[4];
    [unroll]
    for (uint k = 0u; k < 4u; ++k)
    {
        v[k] = (Vtx)0;
    }
    bool anyActive = active[0] || active[1] || active[2] || active[3];
    if (anyActive)
    {
        uint vi[4];
        [unroll]
        for (uint k = 0u; k < 4u; ++k)
        {
            vi[k] = select(((viByte[k] >> 1u) & 1u) != 0u, viWord[k] >> 16u, viWord[k] & 0xffffu);
        }
        uint drawn = active[0] ? vi[0] : (active[1] ? vi[1] : (active[2] ? vi[2] : vi[3]));
        [unroll]
        for (uint k = 0u; k < 4u; ++k)
        {
            vi[k] = select(active[k], vi[k], drawn);
            v[k].pos   = geom_vb.Load2(stream_at(vbDesc.x, vi[k]));
            v[k].nt    = geom_vb.Load(stream_at(vbDesc.z, vi[k]));
            v[k].fol.x = geom_vb.Load(stream_at(vbDesc.y, vi[k]));
            v[k].col   = geom_vb.Load(stream_at(colDesc, vi[k]));
            uint uvOff = stream_at(vbDesc.w, vi[k]);
            v[k].uv.x  = geom_vb.Load(uvOff);
            v[k].uv.y  = geom_vb.Load(uvOff + select((vbDesc.w & 15u) == 2u, 4u, 0u));
#if FOLIAGE_SKINNED
            v[k].bw    = geom_vb.Load(stream_at(bwDesc, vi[k]));
            v[k].bi.x  = geom_vb.Load(stream_at(biDesc, vi[k]));
#endif
        }
        [branch]
        if ((vbDesc.y & 15u) != 6u)
        {
            [unroll]
            for (uint k = 0u; k < 4u; ++k)
            {
                v[k].fol.yz = geom_vb.Load2(stream_at(vbDesc.y, vi[k]) + 4u);
            }
        }
#if FOLIAGE_SKINNED
        [branch]
        if ((biDesc & 15u) != 5u)
        {
            [unroll]
            for (uint k = 0u; k < 4u; ++k)
            {
                v[k].bi.yzw = geom_vb.Load3(stream_at(biDesc, vi[k]) + 4u);
            }
        }
#endif
    }

    // The triangles: their words came with read 6.
    [unroll]
    for (uint p = 0u; p < 4u; ++p)
    {
        uint g = tid + p;
        if (g < emitPrims)
        {
            uint3 tri = uint3(0u, 0u, 0u);
            if (waveValid && (g < wavePrims))
            {
                uint primVBase = ((e[p].mHdr.x & 0x7fu) + 1u) * primSub[p];
                uint p0 = (packedPrim[p] & 0x7fu) + primVBase;
                uint p1 = ((packedPrim[p] >> 7u) & 0x7fu) + primVBase;
                uint p2 = ((packedPrim[p] >> 14u) & 0x7fu) + primVBase;
                uint primW = p0 | (p1 << 10u) | (p2 << 20u);
                if (g >= totalPrims[p])
                {
                    // Past its own meshlet's count the title leaves another number in the register: one bit, or
                    // none, which is a triangle without a face either way; a skinned thread without a vertex
                    // leaves its place in the list of plants.
#if FOLIAGE_SKINNED
                    bool hadVertex = g < groupSpan * ((e[p].mHdr.x & 0x7fu) + 1u);
                    primW = select(hadVertex, 0u, e[p].instEntryIdx);
#else
                    primW = 0u;
#endif
                }
                if (int(primW) >= 0)
                {
                    uint i0 = primW & 0x3ffu;
                    uint i1 = (primW >> 10u) & 0x3ffu;
                    uint i2 = (primW >> 20u) & 0x3ffu;
                    if (i0 < waveVerts && i1 < waveVerts && i2 < waveVerts)
                    {
                        tri = uint3(i0, i1, i2);
                    }
                }
            }
            tris[g] = tri;
        }
    }

    // ---- The wind, in rounds of FOL_MESHLETS plants (one round but for groups of very small plants).
    float3 currDisp[4];
    float3 prevDisp[4];
    float3 localPosOf[4];
    float3 localNOf[4];
    float3 localTOf[4];
    float3 folAttrOf[4];
    float bitanSignOf[4];
#if FOLIAGE_SKINNED
    float3 currLocalPosOf[4];
    float3 prevLocalPosOf[4];
#endif
    [unroll]
    for (uint k = 0u; k < 4u; ++k)
    {
        currDisp[k] = float3(0.0f, 0.0f, 0.0f);
        prevDisp[k] = float3(0.0f, 0.0f, 0.0f);

        uint2 posRaw = v[k].pos;
        uint pxU = posRaw.x >> 8u;
        uint pyU = (posRaw.x & 0xffu) | ((posRaw.y & 0xffffu) << 8u);
        uint pzU = posRaw.y >> 16u;
        float qxVal = mad(float(pxU), q1.x, q0.x);
        float qyVal = mad(float(pyU), q1.y, q0.y);
        float qzVal = mad(float(pzU), q1.z, q0.z);

        uint swiz = asuint(q0.w);
        float3 localPos = select(swiz == 0u, float3(qzVal, qyVal, qxVal),
            select(swiz == 1u, float3(qyVal, qzVal, qxVal), float3(qxVal, qyVal, qzVal)));
        localPosOf[k] = localPos;
        decode_tbn(v[k].nt, localNOf[k], localTOf[k], bitanSignOf[k]);
        folAttrOf[k] = select((vbDesc.y & 15u) == 6u, unpack_unorm8x3(v[k].fol.x), asfloat(v[k].fol));
#if FOLIAGE_SKINNED
        uint4 boneIndices = v[k].bi;
        if ((biDesc & 15u) == 5u)
        {
            uint bwRaw = v[k].bi.x;
            boneIndices = uint4(bwRaw & 0xffu, (bwRaw >> 8u) & 0xffu, (bwRaw >> 16u) & 0xffu, bwRaw >> 24u);
        }
        v[k].bi = boneIndices & 0xfffu;
        cBoneBase[k] = select(cBoneBase[k] == 0xffffffffu, defBones.x, cBoneBase[k]);
        pBoneBase[k] = select(pBoneBase[k] == 0xffffffffu, defBones.y, pBoneBase[k]);
#endif
    }

#if FOLIAGE_SKINNED
    // The bones, a vertex at a time and all its rows together.
    [unroll]
    for (uint k = 0u; k < 4u; ++k)
    {
        currLocalPosOf[k] = localPosOf[k];
        prevLocalPosOf[k] = localPosOf[k];
        if (active[k])
        {
            float4 bw = unpack_unorm8x4(v[k].bw);
            float4 cm[12];
            float4 pm[12];
            [unroll]
            for (uint z = 0u; z < 12u; ++z)
            {
                cm[z] = float4(0.0f, 0.0f, 0.0f, 0.0f);
                pm[z] = float4(0.0f, 0.0f, 0.0f, 0.0f);
            }
            [unroll]
            for (uint b = 0u; b < 2u; ++b)
            {
                uint cb = (cBoneBase[k] + v[k].bi[b]) * 48u;
                uint pb = (pBoneBase[k] + v[k].bi[b]) * 48u;
                [unroll]
                for (uint r = 0u; r < 3u; ++r)
                {
                    cm[b * 3u + r] = raw_f4(bonePalette, cb + r * 16u);
                    pm[b * 3u + r] = raw_f4(bonePalette, pb + r * 16u);
                }
            }
            [branch]
            if (ord_ne_zero(bw.y) && ord_ne_zero(bw.z))
            {
                [unroll]
                for (uint b = 2u; b < 4u; ++b)
                {
                    uint cb = (cBoneBase[k] + v[k].bi[b]) * 48u;
                    uint pb = (pBoneBase[k] + v[k].bi[b]) * 48u;
                    [unroll]
                    for (uint r = 0u; r < 3u; ++r)
                    {
                        cm[b * 3u + r] = raw_f4(bonePalette, cb + r * 16u);
                        pm[b * 3u + r] = raw_f4(bonePalette, pb + r * 16u);
                    }
                }
            }
            float3 localPos = localPosOf[k];
            float3 localN = localNOf[k];
            float3 localT = localTOf[k];
            float3 currLocalPos, prevLocalPos;
            float4 sR0, sR1, sR2;
            blend_bones(cm, bw, sR0, sR1, sR2);
            currLocalPos = float3(
                dot3_xyz(sR0.xyz, localPos) + sR0.w,
                dot3_xyz(sR1.xyz, localPos) + sR1.w,
                dot3_xyz(sR2.xyz, localPos) + sR2.w
            );
            float3 skinN = float3(dot3_xyz(sR0.xyz, localN), dot3_xyz(sR1.xyz, localN), dot3_xyz(sR2.xyz, localN));
            float3 skinT = float3(dot3_xyz(sR0.xyz, localT), dot3_xyz(sR1.xyz, localT), dot3_xyz(sR2.xyz, localT));
            float invSN = rsqrt(dot3_yxz(skinN, skinN));
            float invST = rsqrt(dot3_yxz(skinT, skinT));
            localN = lmul3(skinN, float3(invSN, invSN, invSN));
            localT = lmul3(skinT, float3(invST, invST, invST));
            float4 pR0, pR1, pR2;
            blend_bones(pm, bw, pR0, pR1, pR2);
            prevLocalPos = float3(
                dot3_xyz(pR0.xyz, localPos) + pR0.w,
                dot3_xyz(pR1.xyz, localPos) + pR1.w,
                dot3_xyz(pR2.xyz, localPos) + pR2.w
            );
            currLocalPosOf[k] = currLocalPos;
            prevLocalPosOf[k] = prevLocalPos;
            localNOf[k] = localN;
            localTOf[k] = localT;
        }
    }
#endif

    [branch]
    if (!stillDraw)
    {
        WindSlots ws;
        bool lanePrev = (lane & 1u) != 0u;
        bool laneTop  = (lane & 2u) != 0u;
        bool evalPrev = lanePrev && !laneTop;       // the top of the trunk stands in this frame's wind in both
        uint plants = select(batchShift != 0u, (emitVerts - 1u) / maxV + 1u, 1u);
        [loop]
        for (uint first = 0u; first < plants; first += FOL_MESHLETS)
        {
            uint slot = lane >> 2u;
            [branch]
            if (first + slot < plants)
            {
                // The way to the plant (this thread's four vertices may stand on others).
                uint place, unusedMeshlet;
                find_entry(select(batchShift != 0u, baseMeshlet + first + slot, gid), rootConst0, totalBatchMeshlets, batchEntry,
                    listSlotWord, meshletCount, place, unusedMeshlet);
                RawView windStateBuf = make_raw(table_entry(t0Base, 0x0380u));
                RawView gustBufCurr  = make_raw(table_entry(t0Base, 0x0400u));
                RawView gustBufPrev  = make_raw(table_entry(t0Base, 0x07c0u));
                RawView maskTileBuf  = make_raw(table_entry(t0Base, 0x0940u));
                ws.zoneBuf           = make_raw(table_entry(t0Base, 0x0a60u));
                ws.gustBuf.slot      = select(evalPrev, gustBufPrev.slot, gustBufCurr.slot);
                ws.gustBuf.shift     = select(evalPrev, gustBufPrev.shift, gustBufCurr.shift);
                uint localRgbaCurr   = tex_slot(table_entry(t0Base, 0x1700u));
                uint localRgbCurr    = tex_slot(table_entry(t0Base, 0x0f60u));
                uint globalCurr      = tex_slot(table_entry(t0Base, 0x14c0u));
                uint midCurr         = tex_slot(table_entry(t0Base, 0x1360u));
                uint localRgbaPrev   = tex_slot(table_entry(t0Base, 0x0fa0u));
                uint localRgbPrev    = tex_slot(table_entry(t0Base, 0x10e0u));
                uint globalPrev      = tex_slot(table_entry(t0Base, 0x1600u));
                uint midPrev         = tex_slot(table_entry(t0Base, 0x0c20u));
                ws.tex3dGlobal       = select(evalPrev, globalPrev, globalCurr);
                ws.tex3dMid          = select(evalPrev, midPrev, midCurr);
                ws.tex3dMask         = tex_slot(table_entry(t0Base, 0x0d80u));
                ws.tex2dGustScale    = tex_slot(table_entry(t0Base, 0x16e0u));
                ws.tex2dGustDir      = tex_slot(table_entry(t0Base, 0x1320u));
                ws.tex2dGustWave     = tex_slot(table_entry(t0Base, 0x16a0u));
                ws.tex2dTerrain      = tex_slot(table_entry(t0Base, 0x1260u));
                ws.matInteriorScale  = cbv_f1(materialCb, 0x48u);

                float3 camPos         = raw_f3(passCb, 0x54u);
                float2 maskTileOrigin = raw_f2(maskTileBuf, 0u);
                WindState st          = read_wind_state(windStateBuf, evalPrev ? 0x2a8u : 0x0u);
                bool rgbaVol          = ((st.flags >> 2u) & 1u) != 0u;
                ws.tex3dLocal         = select(evalPrev,
                    select(rgbaVol, localRgbaPrev, localRgbPrev),
                    select(rgbaVol, localRgbaCurr, localRgbCurr));
                uint plantIdx = raw_u1(instPackBuf, place * 4u) & 0xffffu;

                uint mOff = plantIdx * 64u;
                uint extra = raw_u1(currMatBuf, mOff + 60u);
                RawView rowsBuf;
                rowsBuf.slot  = select(lanePrev, prevMatBuf.slot, currMatBuf.slot);
                rowsBuf.shift = select(lanePrev, prevMatBuf.shift, currMatBuf.shift);
                float4 M0 = raw_f4_any(rowsBuf, mOff + 0u);
                float4 M1 = raw_f4_any(rowsBuf, mOff + 16u);
                float4 M2 = raw_f4_any(rowsBuf, mOff + 32u);
                float3 instRelTrans = adjust_world_origin(float3(M0.w, M1.w, M2.w), camOff, cellXY);
                float3 instRowX = M0.xyz;
                float3 instRowY = M1.xyz;
                float3 instRowZ = M2.xyz;

                float instWindFlag = float((extra >> 16u) & 0xffu) * INV_255;
                bool skipWind = ord_ne_zero(instWindFlag) && (seedMode != 0u);

                if ((lane & 3u) == 0u)
                {
                    uint instSeed;
                    if (seedMode != 0u)
                    {
                        instSeed = asuint(float(extra >> 24u) * INV_255);
                    }
                    else if ((dp28.x & 1u) != 0u)
                    {
                        instSeed = dp28.y;
                    }
                    else
                    {
                        instSeed = hash_instance_pos(float3(M0.w, M1.w, M2.w));
                    }
                    uint pa = mad_u24(instSeed, PRNG_MUL, PRNG_ADD);
                    uint pb = mad_u24(PRNG_MUL, pa, PRNG_ADD);
                    uint pc = mad_u24(pa, PRNG_MUL, PRNG_ADD2);
                    pc = mad_u24(PRNG_MUL, pc, PRNG_ADD);
                    pa = mad_u24(pb, pc, pa);
                    pb = mad_u24(pa, pc, pb);
                    pc = mad_u24(pa, pb, pc);
                    pa ^= (pa >> 12u); pb ^= (pb >> 12u); pc ^= (pc >> 12u);
                    pa = mad_u24(pb, pc, pa);
                    pb = mad_u24(pa, pc, pb);
                    pc = mad_u24(pa, pb, pc);
                    float baseU = float(pa & 0x00ffffffu);
                    float baseV = float(pb & 0x00ffffffu);
                    uint  rand2Bits = asuint(float(pc & 0x00ffffffu) * INV_2P24);
                    gs_seed[slot] = uint4(asuint(baseU), asuint(baseV), rand2Bits, skipWind ? 0u : 1u);
                }

                [branch]
                if (!skipWind)
                {
                    SamplerState smp65 = SamplerDescriptorHeap[65];
                    // The place in the wind, and beside it what the lower one of the two also asks: the mask and the fade.
                    float height = select(laneTop, rootRigHeight, mad(rootRigHeight, 0.8f, 0.0f));
                    float3 samplePos = mad(height, instRowZ, instRelTrans) - windOrigin;

                    float2 rel = ((instRelTrans.xy - windOrigin.xy) - maskTileOrigin) * asfloat(0x3b000000u);
                    bool inMask = rel.x >= 0.0f && rel.y >= 0.0f && rel.x < 2.0f && rel.y < 2.0f;
                    uint tileIdx = raw_u1(maskTileBuf, 8u + ((select(inMask, uint(rel.y), 0u) * 2u + select(inMask, uint(rel.x), 0u)) << 2u));
                    float3 toCam = instRelTrans - camPos;
                    float dist = sqrt(dot3_yxz(toCam, toCam));
                    float fadeU = saturate(lmul(-(dist - fadeStart), fadeInvRange) + 1.0f);
                    Texture1D<float4> tex = ResourceDescriptorHeap[tex1dCurve];
                    float fadeS = tex.SampleLevel(smp65, fadeU, 0.0f).b;

                    float3 worldWind = eval_wind_field_short(ws, st, samplePos, evalPrev);
                    worldWind = lmul3(worldWind, float3(st.wScale, st.wScale, st.wScale));

                    float maskS = 0.0f;
                    if (inMask)
                    {
                        Texture2D<float4> texTile = ResourceDescriptorHeap[NonUniformResourceIndex(heap_slot(tileIdx))];
                        maskS = texTile.SampleLevel(smp65, float2(frac_exact(rel.x), 1.0f - frac_exact(rel.y)), 0.0f).g;
                    }
                    float fade = (0.0f >= fadeStart) ? 1.0f : (1.0f - fadeS);

                    float lenSqX = dot3_yxz(instRowX, instRowX);
                    float lenSqY = dot3_yxz(instRowY, instRowY);
                    float lenSqZ = dot3_yxz(instRowZ, instRowZ);
                    float invX = select(lenSqX > 0.0f, rsqrt(lenSqX), 0.0f);
                    float invY = select(lenSqY > 0.0f, rsqrt(lenSqY), 0.0f);
                    float invZ = select(lenSqZ > 0.0f, rsqrt(lenSqZ), 0.0f);
                    float3 localWind = float3(
                        select(lenSqX > 0.0f, lmul(dot3_xyz(worldWind, instRowX), invX), 0.0f),
                        select(lenSqY > 0.0f, lmul(dot3_xyz(worldWind, instRowY), invY), 0.0f),
                        select(lenSqZ > 0.0f, lmul(dot3_xyz(worldWind, instRowZ), invZ), 0.0f)
                    );
                    uint at = slot * 2u + select(lanePrev, 1u, 0u);
                    if (laneTop)
                    {
                        gs_wind2[at] = localWind;
                    }
                    else
                    {
                        gs_wind1[at] = float4(localWind, sqrt(dot3_yxz(worldWind, worldWind)));
                        gs_fade[at]  = float2(1.0f - maskS, fade);
                    }
                }
            }
            GroupMemoryBarrierWithGroupSync();

            // ---- The bends, FOL_AT_ONCE vertices at a time and both frames together.
            [unroll]
            for (uint turn = 0u; turn < 4u; turn += FOL_AT_ONCE)
            {
                bool moves[FOL_AT_ONCE];
                uint4 seedOf[FOL_AT_ONCE];
                bool any2 = false;
                [unroll]
                for (uint j = 0u; j < FOL_AT_ONCE; ++j)
                {
                    uint k = turn + j;
                    bool here = active[k] && (vertSub[k] - first < FOL_MESHLETS);
                    seedOf[j] = gs_seed[select(here, vertSub[k] - first, 0u)];
                    moves[j] = here && (seedOf[j].w != 0u);
                    any2 = any2 || moves[j];
                }
                if (any2)
                {
                    // What each vertex hangs on: its rig record, its plant's wind in both frames, the first branch.
                    uint rigIdx[FOL_AT_ONCE];
                    uint levels[FOL_AT_ONCE];
                    uint2 parents[FOL_AT_ONCE];
                    BranchRec own[FOL_AT_ONCE];
                    float3 rigOrig[FOL_AT_ONCE];
                    float3 rigAxis[FOL_AT_ONCE];
                    float4 wind1[FOL_AT_ONCE * 2u];
                    float3 wind2[FOL_AT_ONCE * 2u];
                    float2 fades[FOL_AT_ONCE * 2u];
                    BranchRec rec[FOL_AT_ONCE];
                    float w1Len[FOL_AT_ONCE * 2u];
                    float3 w1Dir[FOL_AT_ONCE * 2u];
                    Bend bend[FOL_AT_ONCE * 2u];
                    uint curSeed[FOL_AT_ONCE];
                    uint maxLevels = 0u;
                    TrunkRec trunk = read_trunk(rigBuf, rootRigIdx);
                    [unroll]
                    for (uint j = 0u; j < FOL_AT_ONCE; ++j)
                    {
                        uint k = turn + j;
                        rigIdx[j] = uint(mad(255.0f, folAttrOf[k].x, 0.5f));
                        uint rigOff = rigIdx[j] * 80u;
                        uint4  r0 = raw_u4(rigBuf, rigOff + 0u);
                        uint4  r1 = raw_u4(rigBuf, rigOff + 16u);
                        float4 r2 = raw_f4(rigBuf, rigOff + 32u);
                        float4 r3 = raw_f4(rigBuf, rigOff + 48u);
                        float4 r4 = raw_f4(rigBuf, rigOff + 64u);
                        own[j].w0  = r0.x;
                        own[j].w12 = r0.w;
                        own[j].w16 = r1.x;
                        own[j].w20 = r1.y;
                        own[j].w24 = r1.z;
                        own[j].w28 = asfloat(r1.w);
                        own[j].axA = r2.xyz;
                        own[j].axB = float3(r2.w, r3.xy);
                        rigOrig[j] = float3(r3.zw, r4.x);
                        rigAxis[j] = r4.yzw;
                        parents[j] = r0.yz;
                        uint at = select(moves[j], vertSub[k] - first, 0u) * 2u;
                        wind1[j * 2u]      = gs_wind1[at];
                        wind1[j * 2u + 1u] = gs_wind1[at + 1u];
                        wind2[j * 2u]      = gs_wind2[at];
                        wind2[j * 2u + 1u] = gs_wind2[at + 1u];
                        fades[j * 2u]      = gs_fade[at];
                        fades[j * 2u + 1u] = gs_fade[at + 1u];
                    }
                    [unroll]
                    for (uint j = 0u; j < FOL_AT_ONCE; ++j)
                    {
                        // Far out, where the fade is exactly 0 in both frames, only the trunk's bend is left of the sum.
                        bool near = (fades[j * 2u].y != 0.0f) || (fades[j * 2u + 1u].y != 0.0f);
                        levels[j] = select(moves[j] && near, own[j].w0 & 0xffu, 0u);
                        maxLevels = max(maxLevels, levels[j]);
                        curSeed[j] = seedOf[j].z;
                        [unroll]
                        for (uint f = 0u; f < 2u; ++f)
                        {
                            uint i = j * 2u + f;
                            float3 localWind1 = wind1[i].xyz;
                            float w1LenSq = dot3_xyz(localWind1, localWind1);
                            float invW1   = rsqrt(w1LenSq);
                            w1Len[i] = sqrt(w1LenSq);
                            w1Dir[i] = (w1Len[i] > EPS_SMALL) ? lmul3(localWind1, float3(invW1, invW1, invW1)) : float3(0.0f, 0.0f, 0.0f);
                            bend[i].R0 = float3(1.0f, 0.0f, 0.0f);
                            bend[i].R1 = float3(0.0f, 1.0f, 0.0f);
                            bend[i].R2 = float3(0.0f, 0.0f, 1.0f);
                            bend[i].disp = float3(0.0f, 0.0f, 0.0f);
                        }
                    }
                    float2 timeCycles = float2(lmul(times.x, INV_2PI), lmul(times.y, INV_2PI));

                    // 1. The branches from the trunk outwards.
                    [branch]
                    if (maxLevels != 0u)
                    {
                        [unroll]
                        for (uint j = 0u; j < FOL_AT_ONCE; ++j)
                        {
                            rec[j] = read_branch(rigBuf, get_rig_byte(parents[j], 0u));
                        }
                        [loop]
                        for (uint lvl = 0u; lvl < maxLevels; ++lvl)
                        {
                            BranchRec now[FOL_AT_ONCE];
                            BranchAnswer ans[FOL_AT_ONCE * 2u];
                            [unroll]
                            for (uint j = 0u; j < FOL_AT_ONCE; ++j)
                            {
                                now[j] = rec[j];
                                float2 uvB, rDir;
                                uint nextSeed;
                                prng_branch_uv(curSeed[j] + get_rig_byte(parents[j], lvl), asfloat(seedOf[j].x), asfloat(seedOf[j].y), uvB, rDir, nextSeed);
                                curSeed[j] = select(lvl < levels[j], nextSeed, curSeed[j]);
                                ans[j * 2u]      = ask_branch(tex1dCurve, tex2dNoise, now[j].w16, now[j].w20, w1Len[j * 2u], timeCycles.x, uvB, rDir);
                                ans[j * 2u + 1u] = ask_branch(tex1dCurve, tex2dNoise, now[j].w16, now[j].w20, w1Len[j * 2u + 1u], timeCycles.y, uvB, rDir);
                                rec[j] = read_branch(rigBuf, get_rig_byte(parents[j], lvl + 1u));
                            }
                            [unroll]
                            for (uint j = 0u; j < FOL_AT_ONCE; ++j)
                            {
                                [branch]
                                if (lvl < levels[j])
                                {
                                    // How far up this branch the next one stands.
                                    float tVal = f16tof32(select(lvl + 1u < levels[j], rec[j].w12, own[j].w12) & 0xffffu);
                                    bend_branch(bend[j * 2u], now[j], ans[j * 2u], tVal, fades[j * 2u].y,
                                        (lvl == 0u) ? fades[j * 2u].x : 1.0f, w1Dir[j * 2u], true);
                                    bend_branch(bend[j * 2u + 1u], now[j], ans[j * 2u + 1u], tVal, fades[j * 2u + 1u].y,
                                        (lvl == 0u) ? fades[j * 2u + 1u].x : 1.0f, w1Dir[j * 2u + 1u], true);
                                }
                            }
                        }
                    }

                    // 2 to 4. The vertex's own branch, the trunk alone for far plants, the leaf: all asked together.
                    BranchAnswer ownAns[FOL_AT_ONCE * 2u];
                    float2 trunkA[FOL_AT_ONCE];
                    float2 trunkB[FOL_AT_ONCE];
                    float3 leaf0[FOL_AT_ONCE * 2u];
                    float3 leaf1[FOL_AT_ONCE * 2u];
                    float leafCurve[FOL_AT_ONCE * 2u];
                    Texture1D<float4> tex1d = ResourceDescriptorHeap[tex1dCurve];
                    Texture2D<float4> tex2dN = ResourceDescriptorHeap[tex2dNoise];
                    SamplerState smp65b = SamplerDescriptorHeap[65];
                    SamplerState smp67 = SamplerDescriptorHeap[67];
                    [unroll]
                    for (uint j = 0u; j < FOL_AT_ONCE; ++j)
                    {
                        uint k = turn + j;
                        float baseU = asfloat(seedOf[j].x);
                        float baseV = asfloat(seedOf[j].y);
                        float3 folAttr = folAttrOf[k];
                        float2 uvB, rDir;
                        uint unusedSeed;
                        prng_branch_uv(curSeed[j] + rigIdx[j], baseU, baseV, uvB, rDir, unusedSeed);
                        ownAns[j * 2u]      = ask_branch(tex1dCurve, tex2dNoise, own[j].w16, own[j].w20, w1Len[j * 2u], timeCycles.x, uvB, rDir);
                        ownAns[j * 2u + 1u] = ask_branch(tex1dCurve, tex2dNoise, own[j].w16, own[j].w20, w1Len[j * 2u + 1u], timeCycles.y, uvB, rDir);

                        float2 uvT, tDir;
                        uint unusedSeed2;
                        prng_branch_uv(seedOf[j].z + rootRigIdx, baseU, baseV, uvT, tDir, unusedSeed2);
                        float tf0 = lmul(mad(f16tof32(trunk.rW20 & 0xffffu), CENTI, 0.0f), timeCycles.x);
                        float tf1 = lmul(mad(f16tof32(trunk.rW20 >> 16u), CENTI, 0.0f), timeCycles.x);
                        trunkA[j] = tex2dN.SampleLevel(smp67, mad(tf0, tDir, uvT), 0.0f).xy;
                        trunkB[j] = tex2dN.SampleLevel(smp67, mad(tf1, tDir, uvT), 0.0f).xy;

                        float rand0F = baseU * INV_2P24;
                        float rand1F = baseV * INV_2P24;
                        uint la = mad_u24(PRNG_MUL, asuint(rand0F), PRNG_ADD);
                        uint lb = mad_u24(PRNG_MUL, asuint(rand1F), PRNG_ADD);
                        uint lc = mad_u24(asuint(folAttr.y), PRNG_MUL, PRNG_ADD);
                        la = mad_u24(lb, lc, la);
                        lb = mad_u24(la, lc, lb);
                        lc = mad_u24(la, lb, lc);
                        la ^= (la >> 12u); lb ^= (lb >> 12u); lc ^= (lc >> 12u);
                        la = mad_u24(lb, lc, la);
                        lb = mad_u24(la, lc, lb);
                        lc = mad_u24(la, lb, lc);
                        float2 lUvBase = float2(float(la & 0x00ffffffu) * INV_2P24, float(lb & 0x00ffffffu) * INV_2P24);

                        uint da = mad_u24(PRNG_MUL, la, PRNG_ADD);
                        uint db = mad_u24(PRNG_MUL, lb, PRNG_ADD);
                        uint dc = mad_u24(PRNG_MUL, lc, PRNG_ADD);
                        da = mad_u24(db, dc, da);
                        db = mad_u24(da, dc, db);
                        dc = mad_u24(da, db, dc);
                        da ^= (da >> 12u); db ^= (db >> 12u); dc ^= (dc >> 12u);
                        da = mad_u24(db, dc, da);
                        db = mad_u24(da, dc, db);
                        float2 lDirRaw = float2(
                            mad(INV_2P23, float(da & 0x00ffffffu), -1.0f),
                            mad(INV_2P23, float(db & 0x00ffffffu), -1.0f)
                        );
                        float lDirInv = rsqrt(mad(lDirRaw.x, lDirRaw.x, lDirRaw.y * lDirRaw.y));
                        float2 lDir = lmul2(lDirRaw, float2(lDirInv, lDirInv));
                        float leafAmpF = folAttr.z;
                        [unroll]
                        for (uint f = 0u; f < 2u; ++f)
                        {
                            uint i = j * 2u + f;
                            float leafTime = mad(matLeaf2.z, leafAmpF, timeCycles[f]);
                            float f0 = lmul(CENTI * matLeaf0.z, leafTime);
                            float f1 = lmul(CENTI * matLeaf0.w, leafTime);
                            leaf0[i] = tex2dN.SampleLevel(smp67, mad(f0, lDir, lUvBase), 0.0f).xyz;
                            leaf1[i] = tex2dN.SampleLevel(smp67, mad(f1, lDir, lUvBase), 0.0f).xyz;
                            float worldSpd = wind1[i].w;
                            float lSpan = matLeaf0.y - matLeaf0.x;
                            float lSpdU = saturate(lmul(worldSpd - matLeaf0.x, ieee_rcp(lSpan)));
                            leafCurve[i] = tex1d.SampleLevel(smp65b, lSpdU, 0.0f).y;
                        }
                    }
                    [unroll]
                    for (uint i = 0u; i < FOL_AT_ONCE * 2u; ++i)
                    {
                        uint j = i >> 1u;
                        uint k = turn + j;
                        if (moves[j])
                        {
                            float3 localPos = localPosOf[k];
                            float3 localN = localNOf[k];
                            float3 localT = localTOf[k];
                            float3 localB = lmul3(cross_exact(localT, localN), float3(bitanSignOf[k], bitanSignOf[k], bitanSignOf[k]));
                            float leafAmpF = folAttrOf[k].z;
                            float fade = fades[i].y;
                            float rigT = saturate(dot3_yxz(localPos - rigOrig[j], rigAxis[j]));
                            bend_branch(bend[i], own[j], ownAns[i], rigT, fade, (levels[j] == 0u) ? fades[i].x : 1.0f, w1Dir[i], false);
                            float3 disp = bend[i].disp;

                            if (fade < 1.0f)
                            {
                                float3 localWind2 = wind2[i];
                                float w2LenSq = dot3_xyz(localWind2, localWind2);
                                float w2Len   = sqrt(w2LenSq);
                                float invW2   = rsqrt(w2LenSq);
                                float3 w2Dir  = (w2Len > EPS_SMALL) ? lmul3(localWind2, float3(invW2, invW2, invW2)) : float3(0.0f, 0.0f, 0.0f);
                                uint rW12 = trunk.rW12;
                                uint rW16 = trunk.rW16;
                                uint rW24 = trunk.rW24;
                                float rW28 = trunk.rW28;
                                float3 rAxA = trunk.rAxA;
                                float3 rAxB = trunk.rAxB;
                                float3 rOrig = trunk.rOrig;
                                float3 rAxis = trunk.rAxis;
                                float rootT = saturate(dot3_yxz(localPos - rOrig, rAxis));
                                float spdLo = f16tof32(rW16 & 0xffffu);
                                float spdHi = f16tof32(rW16 >> 16u);
                                float spdSpan = spdHi - spdLo;
                                float amp = mad(f16tof32(rW12 >> 16u), saturate(lmul(w2Len - spdLo, ieee_rcp(spdSpan))), 0.0f);
                                float2 n0 = trunkA[j];
                                float2 n1 = trunkB[j];
                                float turbLo = f16tof32(rW24 & 0xffffu);
                                float turbHi = f16tof32(rW24 >> 16u);
                                float turbAmp = mad(amp, turbHi - turbLo, turbLo);
                                float windAmp = lmul(amp, rW28);

                                float3 C = cross_exact(rAxA, rAxB);
                                float swayA = mad(dot3_yxz(rAxA, w2Dir), windAmp, lmul(mad((n1.x - n0.x) * 2.0f, amp, mad(n0.x, 2.0f, -1.0f)), turbAmp));
                                float swayB = mad(dot3_yxz(rAxB, w2Dir), windAmp, lmul(mad((n1.y - n0.y) * 2.0f, amp, mad(n0.y, 2.0f, -1.0f)), turbAmp));
                                uint curveIdx = (rootRigWord0 >> 8u) & 7u;
                                float rLen = max(rootRigHeight, EPS_SMALL);
                                float unusedSA, unusedSB;
                                float3 trunkDisp = eval_cantilever_disp(rAxA, rAxB, C, rootT, rLen, curveIdx, swayA, swayB, unusedSA, unusedSB);

                                disp = mad(disp - trunkDisp, fade, trunkDisp);
                            }

                            float3 ln0 = leaf0[i];
                            float3 ln1 = leaf1[i];
                            float lWeight = saturate(lmul(leafCurve[i], fade));
                            float3 lNoise = mad((ln1 - ln0) * 2.0f, lWeight, mad(ln0, 2.0f, -1.0f));
                            float  lScale = CENTI * leafAmpF;
                            float  ampT = lmul(lmul(lScale, lNoise.x), mad(matLeaf1.y - matLeaf1.x, lWeight, matLeaf1.x));
                            float  ampB = lmul(lmul(lScale, lNoise.y), mad(matLeaf1.w - matLeaf1.z, lWeight, matLeaf1.z));
                            float  ampN = lmul(lmul(lScale, lNoise.z), mad(matLeaf2.y - matLeaf2.x, lWeight, matLeaf2.x));

                            disp = mad(ampB, localB, disp);
                            disp = mad(ampT, localT, disp);
                            disp = mad(ampN, localN, disp);
                            if ((i & 1u) != 0u)
                            {
                                prevDisp[k] = disp;
                            }
                            else
                            {
                                currDisp[k] = disp;
                            }
                        }
                    }
                }
            }
            GroupMemoryBarrierWithGroupSync();
        }
    }

    // ---- Where the vertices stand, two at a time (their plants' rows are read here).
    float4 vp0  = cbv_f4(viewCb, 0x160u);
    float4 vp1  = cbv_f4(viewCb, 0x170u);
    float4 vp2  = cbv_f4(viewCb, 0x180u);
    float4 vp3  = cbv_f4(viewCb, 0x190u);
    float4 vm0  = cbv_f4(viewCb, 0x00u);
    float4 vm1  = cbv_f4(viewCb, 0x10u);
    float4 vm2  = cbv_f4(viewCb, 0x20u);
    float4 vm3  = cbv_f4(viewCb, 0x30u);
    float4 pvp0 = cbv_f4(viewCb, 0x1a0u);
    float4 pvp1 = cbv_f4(viewCb, 0x1b0u);
    float4 pvp2 = cbv_f4(viewCb, 0x1c0u);
    float4 pvp3 = cbv_f4(viewCb, 0x1d0u);
    [unroll]
    for (uint turn2 = 0u; turn2 < 4u; turn2 += 2u)
    {
        if (tid + turn2 >= emitVerts)
        {
            break;
        }
        float4 rows[12];
        [unroll]
        for (uint r = 0u; r < 12u; ++r)
        {
            uint rowOff = instIdx[turn2 + r / 6u] * 64u + (r % 3u) * 16u;
            if ((r % 6u) < 3u)
            {
                rows[r] = raw_f4(currMatBuf, rowOff);
            }
            else
            {
                rows[r] = raw_f4(prevMatBuf, rowOff);
            }
        }
        [unroll]
        for (uint j2 = 0u; j2 < 2u; ++j2)
        {
            uint k = turn2 + j2;
            uint g = tid + k;
            if (g >= emitVerts)
            {
                break;
            }
            VertexOut vout = (VertexOut)0;
            if (active[k])
            {
                float4 cM0 = rows[j2 * 6u + 0u];
                float4 cM1 = rows[j2 * 6u + 1u];
                float4 cM2 = rows[j2 * 6u + 2u];
                float4 pM0 = rows[j2 * 6u + 3u];
                float4 pM1 = rows[j2 * 6u + 4u];
                float4 pM2 = rows[j2 * 6u + 5u];
                uint colorWord = instColorPacked[k];
                float3 localN = localNOf[k];
                float3 localT = localTOf[k];
                float bitanSign = bitanSignOf[k];
#if FOLIAGE_SKINNED
                float3 currLocalPos = currLocalPosOf[k];
                float3 prevLocalPos = prevLocalPosOf[k];
#else
                float3 currLocalPos = localPosOf[k];
                float3 prevLocalPos = localPosOf[k];
#endif
                float4 vertColor = unpack_unorm8x4(v[k].col);
                float2 uv0 = select((vbDesc.w & 15u) == 2u, asfloat(v[k].uv), lmul1_2(unpack_snorm16x2(v[k].uv.x), float2(q1.w, q1.w)));
                uint rigIdx = uint(mad(255.0f, folAttrOf[k].x, 0.5f));
                float instFade = float((e[k].instPack >> 16u) & 0xffu) * INV_255;
                float3 currRelTrans = adjust_world_origin(float3(cM0.w, cM1.w, cM2.w), camOff, cellXY);
                float3 prevRelTrans = adjust_world_origin(float3(pM0.w, pM1.w, pM2.w), camOff, cellXY);
                float3 instTint = float3(
                    float(colorWord & 0xffu) * INV_255,
                    float((colorWord >> 8u) & 0xffu) * INV_255,
                    float((colorWord >> 16u) & 0xffu) * INV_255
                );
                float instAlphaScale = (((colorWord >> 31u) & 1u) != 0u)
                    ? (float((colorWord >> 24u) & 0x7fu) * INV_127)
                    : 1.0f;

                precise float3 defCurrLocal = currLocalPos + currDisp[k];
                precise float3 defPrevLocal = prevLocalPos + prevDisp[k];
                precise float3 currWorld = mad(defCurrLocal.z, cM2.xyz, mad(defCurrLocal.y, cM1.xyz, lmul3(float3(defCurrLocal.x, defCurrLocal.x, defCurrLocal.x), cM0.xyz))) + currRelTrans;
                precise float3 prevWorld = mad(defPrevLocal.z, pM2.xyz, mad(defPrevLocal.y, pM1.xyz, lmul3(float3(defPrevLocal.x, defPrevLocal.x, defPrevLocal.x), pM0.xyz))) + prevRelTrans;

                float3 worldN = mad(localN.z, cM2.xyz, mad(localN.y, cM1.xyz, lmul3(float3(localN.x, localN.x, localN.x), cM0.xyz)));
                float3 worldT = mad(localT.z, cM2.xyz, mad(localT.y, cM1.xyz, lmul3(float3(localT.x, localT.x, localT.x), cM0.xyz)));
                float3 worldB = lmul3(cross_exact(worldT, worldN), float3(bitanSign, bitanSign, bitanSign));
                precise float4 clipPos = mad(vp2, currWorld.z, mad(vp1, currWorld.y, lmul4(vp0, float4(currWorld.x, currWorld.x, currWorld.x, currWorld.x)))) + vp3;
                if ((visWord[k] & (1u << (instIdx[k] & 31u))) != 0u)
                {
                    clipPos = float4(0.0f, 0.0f, 0.0f, 1.0f);
                }
                float3 viewPos = mad(vm2.xyz, currWorld.z, mad(vm1.xyz, currWorld.y, lmul3(vm0.xyz, float3(currWorld.x, currWorld.x, currWorld.x)))) + vm3.xyz;
                precise float4 prevClip = mad(pvp2, prevWorld.z, mad(pvp1, prevWorld.y, lmul4(pvp0, float4(prevWorld.x, prevWorld.x, prevWorld.x, prevWorld.x)))) + pvp3;
                precise float4 tc6Out = float4(
                    lmul(mvScale.x, prevClip.x * 0.5f),
                    lmul(mvScale.y, lmul(-0.5f, prevClip.y)),
                    prevClip.z,
                    prevClip.w
                );
                vout.pos  = clipPos;
                vout.tc0  = float4(uv0, 1.0f, 1.0f);
                vout.tc1  = worldN;
                vout.col3 = instFade;
                vout.tc11 = viewPos;
                vout.tc2  = worldT;
                vout.tc3  = worldB;
                vout.tc4  = currWorld;
                vout.tc5  = ((rigIdx & 0xffu) << 16u) | instIdx[k];
                vout.col1 = float4(instTint, lmul(vertColor.w, instAlphaScale));
                vout.tc6  = tc6Out;
            }
            else if (waveValid && (g < waveVerts))
            {
                uint vertsPerM = (e[k].mHdr.x & 0x7fu) + 1u;
                uint primsPerM = ((e[k].mHdr.x >> 7u) & 0x7fu) + 1u;
                vout.tc0 = float4(
                    asfloat(primSub[k]),
                    asfloat(vertStart[k]),
                    asfloat((batchShift != 0u) ? (primsPerM * primSub[k]) : (vertsPerM - 1u)),
                    asfloat(primsPerM - 1u)
                );
            }
            verts[g] = vout;
        }
    }
}
