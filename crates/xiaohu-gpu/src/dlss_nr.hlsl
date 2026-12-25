// The passes before and behind NVIDIA's DLSS 5 (`crate::dlss_nr`), compiled
// when the feature is first made, never with it off.
//
// Pass 0 (encode): converts the title's presented SDR or HDR10 picture into an
// 8-bit display-encoded sRGB proxy at the model's working resolution. HDR10
// (PQ over BT.2020) is converted to linear BT.709 relative to paper white and
// compressed into [0, 1) with a single hue-preserving peak scalar
// `x * rsqrt(m^2 + 1)` so highlights never clip.
//
// Pass 1 (resolve): applies the neural model's output back onto the title's
// full-resolution picture into a private output surface. Full-size SDR copies
// the model output directly; scaled SDR and HDR10 transfer the model's change
// as a bounded linear-light ratio `(orig + K) * (given + K) / (shown + K) - K`
// so sub-pixel detail and HDR highlights remain intact.
//
// The title's picture is read as the window has it: encoded, never decoded by
// the view.

cbuffer Params : register(b0) {
    uint g_mode;       // 0 = encode proxy, 1 = resolve output
    uint g_hdr;        // 1 = HDR10 (PQ / BT.2020), 0 = SDR
    uint g_direct;     // 1 = the model's output is the picture (8-bit SDR at full size)
    uint g_same_size;  // 1 = working size equals source size
    uint g_src_w;
    uint g_src_h;
    uint g_work_w;
    uint g_work_h;
    float g_white;     // HDR10 paper white in nits
    float g_max_ratio; // HDR10 maximum linear highlight boost ratio
    float g_pad0;
    float g_pad1;
};

Texture2D<float4> g_src   : register(t0); // title picture
Texture2D<float4> g_proxy : register(t1); // resolve: proxy sent to model
Texture2D<float4> g_model : register(t2); // resolve: model output
RWTexture2D<float4> g_dst : register(u0); // encode: proxy; resolve: private output
SamplerState g_linear     : register(s0);

static const float K = 0.05;

// SMPTE ST 2084 (PQ) constants.
static const float PQ_M1 = 0.1593017578125;
static const float PQ_M2 = 78.84375;
static const float PQ_C1 = 0.8359375;
static const float PQ_C2 = 18.8515625;
static const float PQ_C3 = 18.6875;

float3 finite_or_zero(float3 v) {
    return float3(
        isfinite(v.x) ? v.x : 0.0,
        isfinite(v.y) ? v.y : 0.0,
        isfinite(v.z) ? v.z : 0.0
    );
}

float3 srgb_to_linear(float3 v) {
    v = saturate(v);
    return lerp(v / 12.92, pow((v + 0.055) / 1.055, 2.4), step(0.04045, v));
}

float3 linear_to_srgb(float3 v) {
    v = saturate(v);
    return lerp(v * 12.92, 1.055 * pow(max(v, 1e-8), 1.0 / 2.4) - 0.055, step(0.0031308, v));
}

float3 pq_to_nits(float3 e) {
    float3 p = pow(saturate(e), 1.0 / PQ_M2);
    return 10000.0 * pow(max(p - PQ_C1, 0.0) / max(PQ_C2 - PQ_C3 * p, 1e-6), 1.0 / PQ_M1);
}

float3 nits_to_pq(float3 nits) {
    float3 y = pow(saturate(nits / 10000.0), PQ_M1);
    return pow((PQ_C1 + PQ_C2 * y) / (1.0 + PQ_C3 * y), PQ_M2);
}

float3 bt2020_to_bt709(float3 c) {
    return float3(
        dot(c, float3(1.6604910, -0.5876411, -0.0728499)),
        dot(c, float3(-0.1245505, 1.1328999, -0.0083494)),
        dot(c, float3(-0.0181508, -0.1005789, 1.1187297))
    );
}

float3 bt709_to_bt2020(float3 c) {
    return float3(
        dot(c, float3(0.6274040, 0.3292820, 0.0433136)),
        dot(c, float3(0.0690970, 0.9195400, 0.0113612)),
        dot(c, float3(0.0163916, 0.0880132, 0.8955950))
    );
}

float3 decode_src(float3 c) {
    if (g_hdr != 0) {
        return finite_or_zero(bt2020_to_bt709(pq_to_nits(c)) / max(g_white, 1.0));
    }
    return srgb_to_linear(c);
}

float3 encode_dst(float3 lin) {
    if (g_hdr != 0) {
        return nits_to_pq(max(bt709_to_bt2020(lin), 0.0) * max(g_white, 1.0));
    }
    return linear_to_srgb(lin);
}

float3 compress_for_proxy(float3 lin) {
    lin = max(lin, 0.0);
    if (g_hdr == 0) {
        return saturate(lin);
    }
    float peak = max(lin.r, max(lin.g, lin.b));
    return peak > 1e-6 ? lin * rsqrt(peak * peak + 1.0) : lin;
}

float4 sample_src_for_work(uint2 tid) {
    if (g_same_size != 0) {
        int2 q = clamp(int2(tid), int2(0, 0), int2((int)g_src_w - 1, (int)g_src_h - 1));
        return g_src.Load(int3(q, 0));
    }
    float2 uv = (float2(tid) + 0.5) / float2(max(g_work_w, 1), max(g_work_h, 1));
    return g_src.SampleLevel(g_linear, uv, 0.0);
}

void run_encode(uint2 tid) {
    if (tid.x >= g_work_w || tid.y >= g_work_h) {
        return;
    }
    float4 src = sample_src_for_work(tid);
    float3 lin = decode_src(src.rgb);
    float3 proxy = linear_to_srgb(compress_for_proxy(lin));
    g_dst[tid] = float4(proxy, src.a);
}

void run_resolve(uint2 tid) {
    if (tid.x >= g_src_w || tid.y >= g_src_h) {
        return;
    }
    float4 src = g_src.Load(int3(int2(tid), 0));
    if (g_direct != 0) {
        float4 given = g_model.Load(int3(int2(tid), 0));
        g_dst[tid] = float4(saturate(finite_or_zero(given.rgb)), src.a);
        return;
    }
    float3 shown_srgb;
    float3 given_srgb;
    if (g_same_size != 0) {
        shown_srgb = g_proxy.Load(int3(int2(tid), 0)).rgb;
        given_srgb = g_model.Load(int3(int2(tid), 0)).rgb;
    } else {
        float2 uv = (float2(tid) + 0.5) / float2(max(g_src_w, 1), max(g_src_h, 1));
        shown_srgb = g_proxy.SampleLevel(g_linear, uv, 0.0).rgb;
        given_srgb = g_model.SampleLevel(g_linear, uv, 0.0).rgb;
    }
    float3 orig_lin = decode_src(src.rgb);
    float3 shown_lin = srgb_to_linear(finite_or_zero(shown_srgb));
    float3 given_lin = srgb_to_linear(finite_or_zero(given_srgb));
    float3 ratio = (given_lin + K) / max(shown_lin + K, 1e-4);
    if (g_hdr != 0) {
        ratio = clamp(ratio, 0.0, max(g_max_ratio, 1.0));
    } else {
        ratio = clamp(ratio, 0.0, 4.0);
    }
    float3 out_lin = max((orig_lin + K) * ratio - K, 0.0);
    g_dst[tid] = float4(encode_dst(out_lin), src.a);
}

[numthreads(8, 8, 1)]
void main(uint3 dtid : SV_DispatchThreadID) {
    if (g_mode == 0) {
        run_encode(dtid.xy);
    } else {
        run_resolve(dtid.xy);
    }
}
