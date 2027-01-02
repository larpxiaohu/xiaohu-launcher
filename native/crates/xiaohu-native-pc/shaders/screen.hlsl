// What the window shows (src/render/screen.rs): the engine's picture, and its interface over it.
//
//   dxc -T vs_6_6 -E corner -Fo screen_corner.dxil screen.hlsl
//   dxc -T ps_6_6 -E texel -Fo screen_texel.dxil screen.hlsl
//   dxc -T ps_6_6 -E pane -Fo screen_pane.dxil screen.hlsl
// and with MOVED, for a generated picture whose interface has pieces that hang on the world (src/render/world_icons.rs), by
// native/tools/frame-shaders/build.ps1:
//   dxc -T ps_6_6 -E texel -D MOVED=1 -Fo screen_moved_texel.dxil screen.hlsl
//   dxc -T vs_6_6 -E piece_corner -D MOVED=1 -Fo screen_piece_corner.dxil screen.hlsl
//   dxc -T ps_6_6 -E piece_texel -D MOVED=1 -Fo screen_piece_texel.dxil screen.hlsl
// and with SHARP, which sharpens the picture (src/render/sharpen_last.rs), by the same script:
//   dxc -T ps_6_6 -E texel -D SHARP=1 -Fo screen_sharp_texel.dxil screen.hlsl
// and those three once more with KEEPS_BLACK, where the lift of dark parts leaves black black (`keeps_black` in src/render/screen.rs), by the same script:
//   dxc -T ps_6_6 -E texel -D KEEPS_BLACK=1 -Fo screen_texel_black.dxil screen.hlsl
//   dxc -T ps_6_6 -E texel -D MOVED=1 -D KEEPS_BLACK=1 -Fo screen_moved_texel_black.dxil screen.hlsl
//   dxc -T ps_6_6 -E texel -D SHARP=1 -D KEEPS_BLACK=1 -Fo screen_sharp_texel_black.dxil screen.hlsl
// and with UI_CRISP (`ui_crisp` in src/render/screen.rs, XIAOHU_NATIVE_UI_CRISP=1): 4-tap area downsampling of the separate 4K interface plane when
// scaled down, and linear-light HDR compositing that keeps mid-alpha contrast and additive hold glows from washing out:
//   dxc -T ps_6_6 -E texel -D UI_CRISP=1 -Fo screen_texel_crisp.dxil screen.hlsl
//   dxc -T ps_6_6 -E texel -D MOVED=1 -D UI_CRISP=1 -Fo screen_moved_texel_crisp.dxil screen.hlsl
//   dxc -T ps_6_6 -E texel -D SHARP=1 -D UI_CRISP=1 -Fo screen_sharp_texel_crisp.dxil screen.hlsl
// and with DEBAND (`debands` in src/render/screen.rs, XIAOHU_NATIVE_DEBAND=1): static +/-1-step triangular dither on 8- and 10-bit output,
// keeping pure black and pure white untouched (ordinary and sharpened forms only; other combinations fall back to the forms above):
//   dxc -T ps_6_6 -E texel -D DEBAND=1 -Fo screen_texel_deband.dxil screen.hlsl
//   dxc -T ps_6_6 -E texel -D SHARP=1 -D DEBAND=1 -Fo screen_sharp_texel_deband.dxil screen.hlsl
//
// The interface has a size of its own, and its colours are multiplied by how much they cover. On a screen in HDR the engine makes its picture for
// that (PQ, BT.2020), but not its interface: that is brought there, its white as bright as `white` says (nits).
cbuffer C : register(b0) {
    uint under, over, what;
    float white;
    float2 size;
    // What the light of the picture is multiplied by; 1: it stays as it is.
    float times;
    // How the interface lies on the picture (`Wanted::places` in src/render/laid.rs): how much of its width it takes, in the middle; how large the
    // radar is, 0: it stays where it is; where the radar's left end is.
    float fit, radar, edge;
    // Where the picture begins on the buffer (src/render/canvas.rs); `size` is how large it is there, and black is around it.
    float2 origin;
    // How many of the picture's texels go into a pixel, across and down.
    float by;
    // How much of the height is black, from above and from below, beside the interface.
    float beside;
    // How much lighter its dark parts get: additive on an ordinary screen (with KEEPS_BLACK multiplicative, `raised`), multiplicative below 40 nits in HDR
    // (`lifted`).
    float lift;
#ifdef SHARP
    // What RCAS has of its most, 0 to 1.
    float sharp;
#else
    float unused;
#endif
    // What its red, green and blue are multiplied by besides, for how warm it is (`Wanted::tint`); 1 each: they stay as they are.
    float3 tint;
#ifdef MOVED
    // How much of the way from the interface's own picture back to the one before, and the interface's size in texels.
    float way_back;
    float2 texels;
#endif
#ifdef GRADE
    // Live picture grading (src/render/laid.rs, XIAOHU_NATIVE_PICTURE_GRADE=1): 1.0 each is identity.
    // (Whose idea it is stands in native/NOTICE.md.)
    float contrast, saturation, highlights, shadows;
#endif
};
SamplerState stretch : register(s0);

static const uint COVERED = 1, UNDER_IS_PLAIN = 2, OVER_IS_PLAIN = 4;
#ifdef DEBAND
static const uint TEN_BITS = 8;
#endif

float4 corner(uint i : SV_VertexID) : SV_Position {
    return float4(float2(i & 1, i >> 1) * 4.0 - 1.0, 0.0, 1.0);
}

float3 pq(float3 nits) {
    float3 p = pow(saturate(nits / 10000.0), 0.1593017578125);
    return pow((0.8359375 + 18.8515625 * p) / (1.0 + 18.6875 * p), 78.84375);
}

float3 nits_of(float3 c) {
    float3 p = pow(saturate(c), 1.0 / 78.84375);
    return 10000.0 * pow(max(p - 0.8359375, 0.0) / (18.8515625 - 18.6875 * p), 1.0 / 0.1593017578125);
}

float4 brought(float4 c, float white) {
    float covers = saturate(c.a);
    float3 l = pow(saturate(c.rgb / max(covers, 1e-4)), 2.2);
    float3 wide = float3(
        dot(l, float3(0.6274039, 0.3292830, 0.0433131)),
        dot(l, float3(0.0690973, 0.9195404, 0.0113623)),
        dot(l, float3(0.0163914, 0.0880133, 0.8955953)));
    return float4(pq(wide * white) * covers, covers);
}

#ifdef UI_CRISP
// Blends premultiplied SDR interface `i` over PQ BT.2020 `under_pq` in linear nits, preserving hue for additive glows (`rgb > a`).
float3 over_hdr(float3 under_pq, float4 i, float white) {
    float covers = saturate(i.a);
    float m = max(covers, max(i.r, max(i.g, i.b)));
    float3 ui_nits = 0.0;
    if (m > 1e-4) {
        float3 l = pow(saturate(i.rgb / m), 2.2);
        float3 wide = float3(
            dot(l, float3(0.6274039, 0.3292830, 0.0433131)),
            dot(l, float3(0.0690973, 0.9195404, 0.0113623)),
            dot(l, float3(0.0163914, 0.0880133, 0.8955953)));
        ui_nits = wide * (m * white);
    }
    return pq(nits_of(under_pq) * (1.0 - covers) + ui_nits);
}
#endif

// The radar and what belongs to it lie in this corner of the interface: left of the one, below the other.
// It is widest in a car: a player's picture has its map end at 0.233, and the signs on its frame at 0.242 and from 0.752 down.
static const float2 CORNER = float2(0.25, 0.74);

bool in_corner(float2 p) {
    return p.x >= 0.0 && p.x < CORNER.x && p.y > CORNER.y;
}

#ifdef MOVED
// What moved in the interface since the one before (world_icons.hlsl): how many pieces, then of each its first and last texel and how far back it was.
ByteAddressBuffer moves : register(t0);
static const uint MOVES = 16;
// Texels round a piece that go with it: nothing else is within a cell of it.
static const float ROUND_IT = 3.0;

// Piece `n`, with what goes round it: its edges in texels. False: there is none, or it lies in the radar's corner while that is drawn elsewhere.
bool piece(uint n, out float4 box) {
    box = 0.0;
    if (n >= min(moves.Load(0), MOVES))
        return false;
    box = float4(moves.Load4(16 + n * 32)) + float4(-ROUND_IT, -ROUND_IT, 1.0 + ROUND_IT, 1.0 + ROUND_IT);
    return !(radar > 0.0 && box.x < CORNER.x * texels.x && box.w > CORNER.y * texels.y);
}

// Whether this place of the interface goes with a piece.
bool gone(float2 own) {
    const float2 at = own * texels;
    bool in_one = false;
    for (uint n = 0; n < MOVES; n++) {
        float4 box;
        if (piece(n, box))
            in_one = in_one || (all(at >= box.xy) && all(at < box.zw));
    }
    return in_one;
}
#endif

// The interface at a place of the picture (0 to 1).
float4 interface_at(Texture2D<float4> laid, float2 p) {
    float2 own = p;
    if (fit != 1.0)
        own.x = (p.x - (1.0 - fit) * 0.5) / fit;
#ifdef UI_CRISP
    float4 c = 0.0;
    if (own.x >= 0.0 && own.x <= 1.0) {
        uint ow, oh;
        laid.GetDimensions(ow, oh);
        float2 dest = float2(size.x * fit, size.y);
        if (float(ow) > dest.x * 1.05 || float(oh) > dest.y * 1.05) {
            float2 h = 0.25 / dest;
            c = 0.25 * (
                laid.SampleLevel(stretch, clamp(own + float2(-h.x, -h.y), 0.0, 1.0), 0.0) +
                laid.SampleLevel(stretch, clamp(own + float2( h.x, -h.y), 0.0, 1.0), 0.0) +
                laid.SampleLevel(stretch, clamp(own + float2(-h.x,  h.y), 0.0, 1.0), 0.0) +
                laid.SampleLevel(stretch, clamp(own + float2( h.x,  h.y), 0.0, 1.0), 0.0));
        } else {
            c = laid.SampleLevel(stretch, own, 0.0);
        }
    }
#else
    float4 c = own.x < 0.0 || own.x > 1.0 ? 0.0 : laid.SampleLevel(stretch, own, 0.0);
#endif
#ifdef MOVED
    if (gone(own))
        c = 0.0;
#endif
    if (radar > 0.0) {
        if (in_corner(own))
            c = 0.0;
        float2 by = 1.0 / float2(fit * radar, radar);
        float2 from = float2((p.x - edge) * by.x, 1.0 - (1.0 - p.y) * by.y);
        if (in_corner(from)) {
            // (Smaller than it was drawn: a texel for each quarter of the pixel.)
            float2 q = 0.25 * by / size;
            float4 r = laid.SampleLevel(stretch, from + q, 0.0) + laid.SampleLevel(stretch, from - q, 0.0)
                + laid.SampleLevel(stretch, from + float2(q.x, -q.y), 0.0) + laid.SampleLevel(stretch, from + float2(-q.x, q.y), 0.0);
            r *= 0.25;
            c = r + c * (1.0 - r.a);
        }
    }
    return c;
}

// What is on the picture under a pixel that takes several of its texels: their mean, each as much as is under the pixel, as light.
float3 mean(Texture2D<float4> picture, float2 p, bool bright) {
    float2 first = (p - 0.5) * by, last = first + by;
    float2 most = size * by - 1.0;
    float3 sum = 0.0;
    float parts = 0.0;
    for (float y = floor(first.y); y < last.y; y++) {
        for (float x = floor(first.x); x < last.x; x++) {
            float2 t = float2(x, y);
            float2 there = min(last, t + 1.0) - max(first, t);
            float part = max(there.x, 0.0) * max(there.y, 0.0);
            float3 c = picture.Load(int3(clamp(t, 0.0, most), 0)).rgb;
            sum += part * (bright ? nits_of(c) : pow(max(c, 0.0), 2.2));
            parts += part;
        }
    }
    sum /= max(parts, 1e-6);
    return bright ? pq(sum) : pow(sum, 1.0 / 2.2);
}

// Lifts dark HDR pixels while preserving pure black, hue, and every pixel at or above `LIT` nits bit-for-bit.
static const float LIT = 40.0;

float3 lifted(float3 c) {
    float3 nits = nits_of(c);
    float y = dot(nits, float3(0.2627, 0.6780, 0.0593));
    return y > 0.0 && y < LIT ? pq(nits * (1.0 + 10.0 * lift * (1.0 - smoothstep(-1.0, log2(LIT), log2(y))))) : c;
}

#ifdef KEEPS_BLACK
// The same for an ordinary screen: black stays black and a colour its hue, and what is as light as `LIT_PLAIN` (of white, as light) or lighter stays as it
// is to the bit. At the most (0.3) the darkest parts get two stops. What is lighter before is lighter after.
static const float LIT_PLAIN = 0.2, DARKEST = 0.004;

float3 raised(float3 c) {
    float3 l = pow(max(c, 0.0), 2.2);
    float y = dot(l, float3(0.2126, 0.7152, 0.0722));
    if (y <= 0.0 || y >= LIT_PLAIN)
        return c;
    float more = 1.0 + 10.0 * lift * (1.0 - smoothstep(log2(DARKEST), log2(LIT_PLAIN), log2(y)));
    return pow(saturate(l * more), 1.0 / 2.2);
}
#endif

#ifdef SHARP
// AMD's RCAS, as in rcas.hlsl (its notice is there), of the finished picture: its numbers are from 0 to 1 and even to the eye, as RCAS wants them.
float luma2(float3 c) {
    return c.b * 0.5 + (c.r * 0.5 + c.g);
}

float3 sharpened(Texture2D<float4> picture, int2 at) {
    const int2 last = int2(size) - 1;
    const float3 b = picture.Load(int3(at.x, max(at.y - 1, 0), 0)).rgb;
    const float3 d = picture.Load(int3(max(at.x - 1, 0), at.y, 0)).rgb;
    const float3 e = picture.Load(int3(at, 0)).rgb;
    const float3 f = picture.Load(int3(min(at.x + 1, last.x), at.y, 0)).rgb;
    const float3 h = picture.Load(int3(at.x, min(at.y + 1, last.y), 0)).rgb;
    const float bL = luma2(b), dL = luma2(d), eL = luma2(e), fL = luma2(f), hL = luma2(h);
    const float range = max(max(max(bL, dL), max(eL, fL)), hL) - min(min(min(bL, dL), min(eL, fL)), hL);
    const float lone = saturate(abs(0.25 * (bL + dL + fL + hL) - eL) / max(range, 1e-6));
    const float3 mn4 = min(min(b, d), min(f, h));
    const float3 mx4 = max(max(b, d), max(f, h));
    const float3 hit_min = min(mn4, e) / max(4.0 * mx4, 1e-6);
    const float3 hit_max = (1.0 - max(mx4, e)) / min(4.0 * mn4 - 4.0, -1e-6);
    const float3 lobe3 = max(-hit_min, hit_max);
    const float most = 0.25 - 1.0 / 16.0;
    const float lobe = max(-most, min(max(max(lobe3.r, lobe3.g), lobe3.b), 0.0)) * saturate(sharp) * (1.0 - 0.5 * lone);
    return saturate((lobe * (b + d + f + h) + e) / (4.0 * lobe + 1.0));
}
#endif

#ifdef GRADE
// Perceptual mid-gray contrast, highlight/shadow shaping, and luminance-preserving saturation.
// Works identically in SDR (linear BT.709) and HDR (diffuse-white-relative linear BT.2020); 1.0 each is bit-for-bit identity.
static const float GRADE_MID = 0.18;
static const float GRADE_WHITE_NITS = 203.0;

float3 graded(float3 c, bool bright) {
    if (contrast == 1.0 && saturation == 1.0 && highlights == 1.0 && shadows == 1.0)
        return c;
    float3 w = bright ? float3(0.2627, 0.6780, 0.0593) : float3(0.2126, 0.7152, 0.0722);
    float3 l = bright ? (nits_of(c) / GRADE_WHITE_NITS) : pow(max(c, 0.0), 2.2);
    float y = dot(l, w);
    if (y <= 1e-6)
        return c;
    float y_out = (contrast == 1.0) ? y : GRADE_MID * pow(y / GRADE_MID, contrast);
    if (y_out > GRADE_MID && highlights != 1.0)
        y_out = GRADE_MID * pow(y_out / GRADE_MID, highlights);
    else if (y_out < GRADE_MID && shadows != 1.0)
        y_out = GRADE_MID * pow(y_out / GRADE_MID, 1.0 / max(shadows, 0.05));
    l *= y_out / y;
    if (saturation != 1.0)
        l = max(lerp(y_out.xxx, l, saturation), 0.0);
    return bright ? pq(l * GRADE_WHITE_NITS) : pow(saturate(l), 1.0 / 2.2);
}
#endif

#ifdef DEBAND
// A hash of a whole number: a different one for each of them, spread out.
uint scrambled(uint x) {
    x ^= x >> 16;
    x *= 0x7feb352du;
    x ^= x >> 15;
    x *= 0x846ca68bu;
    x ^= x >> 16;
    return x;
}

// Triangular noise in (-1, 1) at a place of the screen: the difference of two hashes of it, so it is the same in every frame (it does not
// flicker) and its mean is 0.
float triangular(float2 at) {
    uint x = uint(at.x), y = uint(at.y);
    uint a = scrambled(x + scrambled(y));
    uint b = scrambled(y + scrambled(x + 0x9e3779b9u));
    return (float(a >> 8) - float(b >> 8)) * (1.0 / 16777216.0);
}

// Plus or minus one step of the output's colours (8 or 10 bits), leaving pure black and pure white untouched.
float3 debanded(float3 c, float3 raw, float2 at, uint flags) {
    float step = (flags & TEN_BITS) != 0 ? (1.0 / 1023.0) : (1.0 / 255.0);
    float eps = step * 0.01;
    bool plain_under = (flags & UNDER_IS_PLAIN) != 0;
    float d = step * triangular(at);
    float3 inside = float3(
        c.r > eps && c.r < 1.0 - eps && (!plain_under || raw.r < 1.0 - 1e-4),
        c.g > eps && c.g < 1.0 - eps && (!plain_under || raw.g < 1.0 - 1e-4),
        c.b > eps && c.b < 1.0 - eps && (!plain_under || raw.b < 1.0 - 1e-4));
    return saturate(c + inside * d);
}
#endif

float4 texel(float4 pixel : SV_Position) : SV_Target {
    float2 at = pixel.xy - origin;
    if (any(at < 0.0) || any(at >= size))
        return float4(0.0, 0.0, 0.0, 1.0);
    Texture2D<float4> picture = ResourceDescriptorHeap[under];
#ifdef SHARP
    // (The screen asks for this one only where a texel is a pixel.)
    float4 c = float4(sharpened(picture, int2(at)), 1.0);
#else
    float4 c = float4(by == 1.0 ? picture.Load(int3(at, 0)).rgb : mean(picture, at, white > 0.0 && !(what & UNDER_IS_PLAIN)), 1.0);
#endif
#ifdef DEBAND
    float3 raw = c.rgb;
#endif
    if (what & UNDER_IS_PLAIN)
        c = brought(c, white);
    float3 more = times * tint;
    if (any(more != 1.0))
        c.rgb = white > 0.0 ? pq(nits_of(c.rgb) * more) : pow(saturate(pow(max(c.rgb, 0.0), 2.2) * more), 1.0 / 2.2);
    if (lift > 0.0 && white > 0.0) {
        c.rgb = lifted(c.rgb);
    } else if (lift > 0.0) {
#ifdef KEEPS_BLACK
        c.rgb = raised(c.rgb);
#else
        float dark = saturate(1.0 - 2.0 * max(c.r, max(c.g, c.b)));
        c.rgb += lift * dark * dark;
#endif
    }
#ifdef GRADE
    c.rgb = graded(c.rgb, white > 0.0);
#endif
#ifdef DEBAND
    c.rgb = debanded(c.rgb, raw, at, what);
#endif
    if (what & COVERED) {
        Texture2D<float4> laid = ResourceDescriptorHeap[over];
        // (Two pixels of the black are under the interface's edge.)
        if (abs(at.x / size.x - 0.5) * 2.0 > fit - 4.0 / size.x && min(at.y, size.y - at.y) < beside * size.y)
            c.rgb = 0.0;
        float4 i = interface_at(laid, at / size);
#ifdef UI_CRISP
        if (what & OVER_IS_PLAIN) {
            c.rgb = over_hdr(c.rgb, i, white);
        } else {
            c.rgb = c.rgb * (1.0 - i.a) + i.rgb;
        }
#else
        if (what & OVER_IS_PLAIN)
            i = brought(i, white);
        c.rgb = c.rgb * (1.0 - i.a) + i.rgb;
#endif
    }
    return float4(c.rgb, 1.0);
}

#ifdef MOVED
struct Piece {
    float4 at : SV_Position;
    float2 own : TEXCOORD0;
};

// A piece where it was on its way: two triangles, in the picture's own clip space. It goes by whole texels, so it is as sharp as where it stands.
Piece piece_corner(uint i : SV_VertexID, uint n : SV_InstanceID) {
    Piece p;
    p.own = 0.0;
    p.at = float4(2.0, 2.0, 0.0, 1.0);
    float4 box;
    if (piece(n, box)) {
        const float2 came = asfloat(moves.Load2(32 + n * 32));
        const float2 at = lerp(box.xy, box.zw, float2((0x32u >> i) & 1u, (0x2cu >> i) & 1u));
        p.own = at / texels;
        float2 to = (at + floor(came * way_back + 0.5)) / texels;
        to.x = (to.x - 0.5) * fit + 0.5;
        p.at = float4(to.x * 2.0 - 1.0, 1.0 - to.y * 2.0, 0.0, 1.0);
    }
    return p;
}

float4 piece_texel(Piece p) : SV_Target {
    Texture2D<float4> laid = ResourceDescriptorHeap[over];
    float4 c = laid.SampleLevel(stretch, saturate(p.own), 0.0);
    return what & OVER_IS_PLAIN ? brought(c, white) : c;
}
#else
// A panel of ours over it, texel for texel: from where it begins on, row by row, blue in the lowest byte.
//
// This runs for pixels beside the panel as well: they are drawn four at a time, and at its edge some of the four lie outside. Nobody sees what
// comes of them, but they read too, and the card does not know how long the buffer is.
cbuffer P : register(b0) {
    uint2 begins, extent;
    float nits;
};
ByteAddressBuffer sheet : register(t0);

float4 pane(float4 at : SV_Position) : SV_Target {
    uint2 p = min(uint2(at.xy) - begins, extent - 1);
    uint c = sheet.Load(4 * (p.y * extent.x + p.x));
    float4 t = float4(c >> 16 & 255, c >> 8 & 255, c & 255, c >> 24) / 255.0;
    return nits > 0.0 ? brought(t, nits) : t;
}
#endif
