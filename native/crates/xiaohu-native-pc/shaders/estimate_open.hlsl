// What is reflected where the screen has nothing for it, by whether the sky reaches the place (src/render/estimate.rs, `Over::Sky`). From Xiaohu's
// ambient.rs (GPL-3.0-or-later; `sky_map`, `miss_meter` and `reflect_light_indoor` there), fitted to the cells and points of estimate.hlsl, which is taken in
// whole: its own programs are made as before.
//
//   dxc -HV 2018 -T cs_6_6 -E <entry> -Fo estimate_<entry>.dxil estimate_open.hlsl      for open_sky, sky_meter, reflect_open,
//   raise_open, sky_cover and sky_cover_wide
//
// Without rays the engine gives every ray of reflections that found nothing the sky's light, in a cellar too: up to 300 where the room has 0.05. But the
// light it resolves from its probes has the sky in it only where the sky is seen from: about three times what the surfaces around send out under the open
// sky, no more than that in a room. So this tells one from the other, before `raise` writes over it.
#include "estimate.hlsl"

// Behind the last place of the list at MORE (three surfaces a point), one a cell: how many times the light around the engine's own light is, that light, 0,
// and whether the cell shows a surface.
#define SKY_AT (MORE + 1 + 3 * PX * PY)
// How many times as bright as the picture what the rays without a hit bring is, over the last frames; in w whether the cells above are there.
#define SKY_SAID (SKY_AT + CELLS)

// One a point, behind those of estimate_shine.hlsl, for what covers the sky (`XIAOHU_NATIVE_SKY_GUARD`): in x what `sky_cover` found in this frame (the
// share of the sky that is covered, or -1 where this picture cannot tell), in y that made wide and held over the frames (`sky_cover_wide`), in z how far
// the point was then, in w whether y is there.
#define GUARD_AT (MORE + 1 + 3 * PX * PY + CELLS + 1 + PX * PY)
// `count` as bits, for `reflect_open` and `raise_open`: 1 where the sky's part is held down under a cover.
#define GUARDS 1u
// 4 (`SKY_SHADE`): lower-strength, hemisphere-weighted sky shade that drops to zero under cover and never lifts ceilings.
#define SHADE_GUARDED 4u
// 8 (`SKY_SHADE` on a rested gather frame): `34fb51b8.rested` reprojected `pastLightTex` without adding `BLEND` of fresh sky.
#define RESTED_SKY 8u
// How much of the sky's light a full cover takes. (Not all: what is beside the picture may be open.)
static const float GUARD = 0.9;
// With the guard, how much of the engine's own light is kept in the open: without rays it was a fifth to a third brighter and bluer than rays have it in
// shade (a house's front, sand; 1 Jan 2027).
static const float OPEN_KEPT = 0.8;
// How much of the engine's light is new in a frame; the rest is what we wrote the frame before. (With a tenth here, four fifths came to 0.61 in a street's
// shade, which a twenty-fifth explains: 1 Jan 2027, city-0.)
static const float BLEND = 0.04;
// A cover is this far above the place (metres): a girder's web has the deck right above it; farther is the top of a tower across the street, where the
// engine's light was right.
static const float COVER_LOW = 0.3;
static const float COVER_HIGH = 14.0;
// A cover has to be broad: seven columns, three metres apart, and more than two thirds of them covered. One palm's crown, a trunk, a lamp or a wire is none.
#define COLUMNS 7
static const float APART = 3.0;
// Places up a column.
#define UP 10

float bright(float3 c) { return dot(max(c, 0.0), LUMA); }
float3 sound(float3 c) { return any(isnan(c)) || any(isinf(c)) ? 0.0 : max(c, 0.0); }

// The share of the sky that is covered at a surface `z` away, between the four points around: `g0` the first of them, `f` how far towards the next.
float covered(int2 g0, float2 f, float z) {
    float sum = 0.0, all = 0.0;
    for (int k = 0; k < 4; k++) {
        int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX, PY) - 1);
        uint of = uint(q.y * PX + q.x);
        float4 said = points[GUARD_AT + of];
        if (said.w <= 0.0) continue;
        float wgt = ((k & 1 ? f.x : 1.0 - f.x) * (k >> 1 ? f.y : 1.0 - f.y) + 1e-3) * at_depth(points[OTHER_Z + of].x, z);
        sum += wgt * said.y;
        all += wgt;
    }
    return all > 1e-9 ? saturate(sum / all) : 0.0;
}

// What the picture shows above one place `foot` (`up`: which way is up there; `wall`: the place is on a wall, which a cover in front of it shades too).
// 1: something lies over it. 0: nothing does. -1: this picture cannot tell.
//
// The sight lines that pass over the place show a cover's underside further away low in the picture and nearer high in it. So a cover lies over the place
// if they show something at the place's distance or beyond and something at it or before, both about as high above it. One surface straight above is not
// asked for (seen flat from below, the part of a ceiling over a place 20 m away is a few texels high), nor a flat one: under a bridge the sight lines meet
// the girders' sides, one behind the other.
//
// What counts is solid: two texels to either side it goes on at the same distance. A wire, a post, a palm's leaf and the leaves of a tree do not; a tree is
// not to go dark again. And the place itself has to be in the picture: what stands on the ground in front of it (a bus, a trunk, a wall) hides it, and is
// no cover though it is nearer and as high as the house behind.
float lies_over(float3 foot, float3 up, bool wall, float2 size) {
    if (foot.z < 0.5) return -1.0;
    float2 ndc = float2(foot.x / (tan_y * size.x / size.y * foot.z), -foot.y / (tan_y * foot.z));
    float2 at = (ndc * 0.5 + 0.5) * size;
    // (Beside the picture, or so high in it that nothing is above.)
    if (at.x < 2.0 || at.x >= size.x - 2.0 || at.y >= size.y || at.y < 0.06 * size.y) return -1.0;
    // On a wall (e.g. a narrow pillar under an overhang) side columns land in open air behind it; only a foreground occluder hides it.
    float z_here = seen(int2(at), size).z;
    float near_slack = 0.5 + 0.1 * foot.z;
    if (wall ? z_here < foot.z - near_slack : abs(z_here - foot.z) > near_slack) return -1.0;
    float high[UP], far[UP];
    int n = 0;
    bool top = false;
    for (int s = 1; s <= UP; s++) {
        int2 q = int2(at.x, max(at.y * (1.0 - float(s) / float(UP)), 2.0));
        float3 there = seen(q, size);
        if (there.z >= 999.0) continue;
        float above = dot(there - foot, up);
        if (above < COVER_LOW || above > COVER_HIGH) continue;
        float same = 0.1 + 0.03 * there.z;
        if (abs(seen(q + int2(2, 0), size).z - there.z) > same || abs(seen(q - int2(2, 0), size).z - there.z) > same) continue;
        high[n] = above;
        far[n] = there.z;
        n++;
        top = top || s == UP;
    }
    // (As near as the places up the column are apart.)
    float slack = 0.75 + 0.1 * foot.z;
    float nearest = 1e9;
    // Of those at the place or before it: how many have one at it or beyond about as high. Two: the arm of a traffic light or a pipe across the street is
    // solid, nearer and as high as the house behind, but one place up the column high; a deck goes on towards the eye.
    int over = 0;
    for (int j = 0; j < n; j++) {
        nearest = min(nearest, far[j]);
        if (far[j] > foot.z + slack) continue;
        bool pair = false;
        for (int i = 0; i < n; i++) {
            if (far[i] < foot.z - slack - (wall ? 4.0 : 0.0)) continue;
            // A cover extends in depth towards the eye (`far[i] > far[j]`) at roughly level height; exclude self-pairs and vertical walls.
            float df = far[i] - far[j];
            if (df <= 0.5) continue;
            pair = pair || abs(high[i] - high[j]) < 0.25 + 0.35 * df;
        }
        if (pair) over++;
    }
    if (over >= 2) return 1.0;
    // It is all beyond, and goes on out of the picture towards the eye: the part over this place is not in the picture.
    if (n > 0 && nearest > foot.z + slack && top) return -1.0;
    return 0.0;
}

// One thread a point: whether the picture shows a broad cover over it. Without rays nothing else says so: the engine's own light has the sky's under a roof,
// a bridge or a house on stilts as in the open, and `raise_open` kept it there, bright and blue where rays leave it dark.
//
// Seven columns stand three metres apart, beside the point along the ground or along its wall; each says whether something solid lies over its place
// (`lies_over`). Fewer than four that can tell: the point cannot tell (near the eye most of them are beside the picture, and what is over them above it). Else
// the point is covered by how far more than two thirds of them are. What faces down is covered by itself. Up is up in the picture, or the way the ground
// faces where the point is on it. If in doubt, no cover.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void sky_cover(uint3 at : SV_DispatchThreadID) {
    if (at.x >= PX || at.y >= PY) return;
    float2 size = float2(width, height);
    int2 p = int2((float2(at.xy) + 0.5) * size / float2(PX, PY));
    float3 c = seen(p, size);
    float found = -1.0;
    if (c.z < 999.0) {
        float3 n = facing(p, size, c);
        float3 up = n.y > 0.85 ? n : float3(0.0, 1.0, 0.0);
        bool wall = dot(n, up) < 0.5;
        float3 side = wall ? float3(n.z, 0.0, -n.x) : float3(1.0, 0.0, 0.0) - up * up.x;
        side /= max(length(side), 1e-4);
        float tell = 0.0, over = 0.0;
        for (int k = 0; k < COLUMNS; k++) {
            float said = lies_over(c + (float(k) - 0.5 * float(COLUMNS - 1)) * APART * side, up, wall, size);
            if (said < 0.0) continue;
            tell += 1.0;
            over += said;
        }
        if (tell >= 4.0) found = smoothstep(0.6, 0.78, over / tell);
        // What faces down sees no sky whatever is above it: a ceiling, the floor of a house on stilts, the roof of a car from inside.
        // (Steeply down: the leaves of a tree face all ways, and it is not to go dark again.)
        float down = smoothstep(0.6, 0.9, -n.y);
        if (down > 0.0) found = max(found, down);
    }
    raw_points.Store((GUARD_AT + at.y * PX + at.x) * 16, asuint(found));
}

// One thread a point: what `sky_cover` found, made wide among the points around that are about as far away, and held over the frames. A point that cannot
// tell takes what those around it say, and what it had: under a roof that is the ground near the eye, whose cover is above the picture, and it has the cover
// of the ground further on within a few frames. Nobody around who can tell: no cover.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void sky_cover_wide(uint3 at : SV_DispatchThreadID) {
    if (at.x >= PX || at.y >= PY) return;
    uint me = at.y * PX + at.x;
    float z = points[OTHER_Z + me].x;
    float4 mine = points[GUARD_AT + me];
    float wide = 0.0;
    if (z > 0.0) {
        float sum = 0.0, all = 0.0;
        for (int dy = -4; dy <= 4; dy++) {
            for (int dx = -4; dx <= 4; dx++) {
                int2 q = int2(at.xy) + int2(dx, dy);
                if (q.x < 0 || q.y < 0 || q.x >= PX || q.y >= PY) continue;
                uint of = uint(q.y * PX + q.x);
                float far = points[OTHER_Z + of].x;
                if (far <= 0.0) continue;
                float4 said = points[GUARD_AT + of];
                // (What it found now; else what it had, for half.)
                float value = said.x >= 0.0 ? said.x : said.y;
                float sure = said.x >= 0.0 ? 1.0 : said.w > 0.0 ? 0.5 : 0.0;
                float off = (far - z) / z;
                float wgt = sure * exp(-float(dx * dx + dy * dy) / 18.0) / (1.0 + 16.0 * off * off);
                sum += wgt * value;
                all += wgt;
            }
        }
        // (A point that can tell counts for one by itself.)
        if (all > 0.75) wide = saturate(sum / all);
        // What nobody has seen for a while goes, slowly: the ground near the eye under a roof has its cover from thirty points away.
        if (mine.x < 0.0) wide *= 0.998;
        // Over the frames, while the point shows a place about as far away as before.
        if (mine.w > 0.0 && abs(mine.z - z) < 0.25 * z) wide = lerp(mine.y, wide, 0.2);
    }
    // (A program has the points as numbers or as bytes, not both; nobody else writes this one.)
    points[GUARD_AT + me] = float4(mine.x, wide, z, 1.0);
}
float3 unpack(uint v) { return float3(v & 511, (v >> 9) & 511, (v >> 18) & 511) * exp2(float(v >> 27) - 24.0); }
// The last frame's mean light, with what the lamps were held down by.
float picture_now() { return cells[WHOLE].w + bright(evenly()); }

[RootSignature(RS)]
[numthreads(8, 4, 1)]
void open_sky(uint3 at : SV_DispatchThreadID) {
    if (cells[CELLS].a == 0.0 || points[POINTS_READY].x == 0.0) return;
    float2 size = float2(width, height);
    float even = bright(evenly());
    float engines = 0.0, around = 0.0, count_of = 0.0;
    for (uint i = 0; i < 9; i++) {
        uint2 p = min(uint2((float2(at.xy) + (float2(i % 3, i / 3) + 0.5) / 3.0) * size / float2(CX, CY)), uint2(width - 1, height - 1));
        if (seen(int2(p), size).z >= 999.0) continue;
        uint2 q = min(uint2((float2(p) + 0.5) / size * float2(PX, PY)), uint2(PX - 1, PY - 1));
        uint at0 = (q.y * PX + q.x) * 3;
        engines += bright(sound(unpack(light[p])));
        around += bright(float3(points[at0].w, points[at0 + 1].w, points[at0 + 2].w)) + even;
        count_of += 1.0;
    }
    // A cell of sky alone is as open as can be.
    float4 said = float4(4.0, max(picture_now() * 2.0, 10.0), 0.0, 0.0);
    if (count_of > 0.0) {
        engines /= count_of;
        around /= count_of;
        said = float4(clamp(engines / max(around, 1e-4), 0.0, 4.0), engines, 0.0, 1.0);
    }
    points[SKY_AT + at.y * CX + at.x] = said;
    if (all(at.xy == 0)) points[SKY_SAID].w = 1.0;
}

[RootSignature(RS)]
[numthreads(1, 1, 1)]
void sky_meter() {
    uint w, h;
    reflected.GetDimensions(w, h);
    if (w == 0 || h == 0) return;
    float2 size = float2(width, height);
    float sum = 0.0, count_of = 0.0;
    for (uint i = 0; i < 144; i++) {
        uint2 p = uint2((i % 16 * w + w / 2) / 16, (i / 16 * h + h / 2) / 9);
        if (seen(int2((float2(p) + 0.5) * size / float2(w, h)), size).z >= 999.0) continue;
        sum += bright(sound(reflected[p]));
        count_of += 1.0;
    }
    float now = sum / max(count_of, 1.0) / max(picture_now(), 1e-4);
    float was = points[SKY_SAID].x;
    // (Another place at once, what flickers by a quarter.)
    points[SKY_SAID].x = was <= 0.0 || abs(now - was) > 0.5 * max(now, was) ? now : lerp(was, now, 0.25);
}

// `level`: the share of the light around. `other`, as bits: 1 for what one sees through, whose own depth is not here (it is the depth of what is behind it);
// 2 where a sky darker than the light around is not to stay as dark as it is (`REFLECT_ROOM`: a floor by night).
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void reflect_open(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    reflected.GetDimensions(w, h);
    if (at.x >= w || at.y >= h) return;
    // Before anybody has told the open sky from a room: nothing, as without this.
    if (cells[CELLS].a == 0.0 || points[POINTS_READY].x == 0.0 || points[SKY_SAID].w == 0.0) {
        reflected[at.xy] = 0.0;
        return;
    }
    float3 was = sound(reflected[at.xy]);
    float has = dot(was, LUMA);
    uint how = uint(other);
    // A place no ray was sent for stays empty: with light in it a pair of glasses glows. (Not where a black sky is to be made up for.)
    if (has <= 1e-5 && (how & 2) == 0) {
        reflected[at.xy] = 0.0;
        return;
    }
    float2 size = float2(width, height);
    int2 p = int2((float2(at.xy) + 0.5) * size / float2(w, h));
    float3 c = seen(p, size);
    bool far = c.z >= 999.0;
    // (The sky reflects nothing; a window in front of it does.)
    if (far && (how & 1) == 0) return;

    // How open it is, between the four cells around: those with a surface first, for the sky in a window says nothing of the room beside it.
    float2 g = (float2(at.xy) + 0.5) / float2(w, h) * float2(CX, CY) - 0.5;
    int2 g0 = int2(floor(g));
    float2 f = g - float2(g0);
    float3 every = 0.0, surfaces = 0.0;
    for (int i = 0; i < 4; i++) {
        int2 q = clamp(g0 + int2(i & 1, i >> 1), int2(0, 0), int2(CX, CY) - 1);
        float4 said = points[SKY_AT + uint(q.y * CX + q.x)];
        float3 one = (i & 1 ? f.x : 1.0 - f.x) * (i >> 1 ? f.y : 1.0 - f.y) * float3(said.xy, 1.0);
        every += one;
        surfaces += one * said.w;
    }
    float3 cell = surfaces.z > 1e-4 ? surfaces / surfaces.z : every;
    // The sky's reflection is up to seven times the sky's light on a surface that sees it, and fifty times and more in a room.
    float not_here = smoothstep(14.0, 32.0, has / max(cell.y, 1e-4));
    float open = smoothstep(1.3, 2.2, cell.x) * (1.0 - not_here);
    // Under a cover the sky is not what is reflected either, whatever the engine's own light says there. (Not for what one sees through: the depth here is
    // that of what is behind it, and a car's window is in the open though its seats are under a roof.)
    if ((count & GUARDS) != 0 && (how & 1) == 0) {
        float2 gp = (float2(p) + 0.5) / size * float2(PX, PY) - 0.5;
        open *= 1.0 - GUARD * covered(int2(floor(gp)), gp - floor(gp), c.z);
    }

    float3 room = max(cells[WHOLE].rgb, 0.0);
    float now = picture_now();
    float scene = max(dot(room, LUMA), now);
    if (open >= 0.999) {
        reflected[at.xy] = was * min(1.0, max(scene * 16.0, 25.0) / has);
        return;
    }

    // Else the light around from where the ray goes, as `reflect_light` has it; for a window in front of the sky that of the room.
    float3 all = room, found = room;
    if (!far) {
        float3 n = facing(p, size, c), v = normalize(c);
        float3 ray = v - 2.0 * dot(v, n) * n;
        g = (float2(p) + 0.5) / size * float2(PX, PY) - 0.5;
        g0 = int2(floor(g));
        f = g - float2(g0);
        float4 sr = 0.0, sg = 0.0, sb = 0.0;
        float sum = 0.0;
        for (int k = 0; k < 4; k++) {
            int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX, PY) - 1);
            uint of = uint(q.y * PX + q.x);
            // (How far the point was when its light was gathered, which may have been a frame ago.)
            float wgt = ((k & 1 ? f.x : 1.0 - f.x) * (k >> 1 ? f.y : 1.0 - f.y) + 1e-3) * at_depth(points[OTHER_Z + of].x, c.z);
            sr += wgt * points[of * 3];
            sg += wgt * points[of * 3 + 1];
            sb += wgt * points[of * 3 + 2];
            sum += wgt;
        }
        sum = max(sum, 1e-20);
        all = float3(sr.w, sg.w, sb.w) / sum;
        found = clamp(all + 2.0 * float3(dot(sr.xyz, ray), dot(sg.xyz, ray), dot(sb.xyz, ray)) / sum, 0.1 * all, 3.0 * all) + evenly();
        all += evenly();
    }
    // The room's light is remembered for seconds: not from the bright street into a dark hall.
    float mean = dot(room, LUMA);
    if (now > 1e-5 && mean > 1.5 && now < 0.4 && mean > now * 1.5) room *= now * 1.5 / mean;
    // Where the picture shows nothing bright any more, more of what the room was.
    float dark = 1.0 - bright(found) / max(dot(room, LUMA), 1e-4);
    found = sound(lerp(found, room, lerp(0.2, 0.65, smoothstep(0.15, 0.85, dark))) * level);

    // Too bright for a room: by all of the picture, by this place, or by the engine's own light on it.
    float around = max(bright(all), max(now, 1e-4));
    float leaks = max(max(smoothstep(10.0, 22.0, points[SKY_SAID].x), smoothstep(2.5, 8.0, has / around)), not_here);
    if ((how & 2) != 0 && bright(found) > has) leaks = max(leaks, 0.5);
    was *= min(1.0, max(max(around * 12.0, scene * 16.0), 25.0) / has);
    reflected[at.xy] = lerp(was, found, (1.0 - open) * leaks);
}
// `raise` as Classic has it: no shade in creases, a fifth of the mean of the picture, and up to two thirds of it where the picture shows nothing bright any
// more (else a room turned dark as its lamp left the view). `other` above 0: the engine's own light stays where it is brighter, for that is the sky's, which no
// surface in the picture sends out; no more than four times the light around. This is asked everywhere and not by `open_sky`: the picture written here is what
// the engine blends its next light into, so where ours once went over the sky's, next to nothing of it would be seen in the frames after.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void raise_open(uint3 at : SV_DispatchThreadID) {
    if (at.x >= width || at.y >= height) return;
    if (cells[CELLS].a == 0.0 || points[POINTS_READY].x == 0.0) return;
    float2 size = float2(width, height);
    int2 p = int2(at.xy);
    float3 c = seen(p, size);
    float3 n = facing(p, size, c);
    float noise = frac(52.9829189 * frac(dot(float2(p), float2(0.06711056, 0.00583715))));
    float2 g = (float2(p) + 0.5) / size * float2(PX, PY) - 0.5 + (noise - 0.5) * 0.5;
    int2 g0 = int2(floor(g));
    float2 f = g - float2(g0);
    float4 sr = 0.0, sg = 0.0, sb = 0.0;
    float sum = 0.0;
    for (int k = 0; k < 4; k++) {
        int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX, PY) - 1);
        float4 zs = points[OTHER_Z + uint(q.y * PX + q.x)];
        float share = (k & 1 ? f.x : 1.0 - f.x) * (k >> 1 ? f.y : 1.0 - f.y) + 1e-3;
        // The point's own surface, then the others of its tile, where it has them.
        for (uint j = 0; j < 4; j++) {
            if (j > 0 && zs[j] <= 0.0) continue;
            float wgt = share * at_depth(zs[j], c.z);
            uint from = uint(q.y * PX + q.x) * 3 + (j > 0 ? OTHERS + (j - 1) * PX * PY * 3 : 0);
            sr += wgt * points[from];
            sg += wgt * points[from + 1];
            sb += wgt * points[from + 2];
            sum += wgt;
        }
    }
    sum = max(sum, 1e-20);
    float3 all = float3(sr.w, sg.w, sb.w) / sum;
    float3 found = clamp(all + 1.2 * float3(dot(sr.xyz, n), dot(sg.xyz, n), dot(sb.xyz, n)) / sum, 0.2 * all, 2.5 * all);
    // `decode`: how much of the light nobody sees is made up for (0: none). The cells are what the picture shows, so what faces the eye has next to none of
    // them in front of it: a face with the lit ground behind it may get a fifth of the light around, though what is behind the eye lights it as well.
    if (decode > 0.0) found = lerp(found, max(found, all), min(decode, 1.0) * saturate(-dot(n, normalize(c))));
    float3 room = max(cells[CELLS].rgb, 0.0);
    float dark = 1.0 - bright(found) / max(dot(room, LUMA), 1e-4);
    found = sound((lerp(found, room, lerp(0.2, 0.65, smoothstep(0.15, 0.85, dark))) + evenly()) * level);
    if (other > 0.0) {
        float3 was = sound(unpack(light[p]));
        // (Blocks of what the engine's memory held: colours no sky has.)
        if (max(was.r, was.b) > 0.02 && (was.g < 0.5 * min(was.r, was.b) || (was.b > 2.5 * was.g && was.b > was.r))) was = 0.0;
        bool guarded = (count & GUARDS) != 0;
        if ((count & SHADE_GUARDED) != 0) {
            float cov = guarded ? covered(g0, f, c.z) : 0.0;
            // Hemisphere weight: downward ceilings get none, vertical walls half-sky, upward faces full; full cover drops share to zero.
            float hemi = smoothstep(-0.5, 0.0, n.y) * lerp(0.55, 1.0, saturate(n.y));
            float share = saturate(other) * hemi * (1.0 - cov);
            float base = max(dot(found, LUMA), bright(cells[WHOLE].rgb) * level * 0.5);
            float top = max(base * (1.0 + 3.0 * share), max(dot(found, LUMA), 1e-6));
            was *= min(1.0, top / max(dot(was, LUMA), 1e-6));
            if ((count & RESTED_SKY) != 0) {
                if (share <= 0.0) was = 0.0;
            } else {
                was *= share / (BLEND + (1.0 - BLEND) * share);
            }
            float3 now = max(was, found);
            found = now * min(1.0, top / max(dot(now, LUMA), 1e-6));
        } else {
            float top = max(max(dot(found, LUMA), bright(cells[WHOLE].rgb) * level) * 4.0, 1e-6);
            was *= min(1.0, top / max(dot(was, LUMA), 1e-6));
            // Under a cover the sky's light is held down: what the surfaces in the picture send there is left, as without this part.
            if (guarded) {
                // The share of the sky's light that is to stay. What is written here is what the engine blends its next light into, a tenth of it new in each
                // frame: a plain factor would be taken again and again (four fifths came to less than half), so this is the one that comes to the share.
                float share = OPEN_KEPT * (1.0 - GUARD * covered(g0, f, c.z));
                was *= share / (BLEND + (1.0 - BLEND) * share);
            }
            float3 now = max(was, found);
            found = now * min(1.0, top / max(dot(now, LUMA), 1e-6));
        }
    }
    light[p] = pack(found);
}
