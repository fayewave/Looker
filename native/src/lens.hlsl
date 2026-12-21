// The command palette's glass (lens.rs): compiled by build.rs into the exe.
cbuffer C : register(b0) {
    float4 frame;   // what's behind, in pixels (w, h); pixels a DIP; scRGB's white (0: an SDR frame)
    float4 box;     // middle, half size (DIPs)
    float4 shape;   // how far the sides, and the top and bottom, bow out (DIPs); corner radius; opacity
    float4 look;    // glass, tint, content, blur of what's behind (mip)
    float4 more;    // content's blur (mip), what the dim leaves, solid, what's behind has alpha
    float4 panel;   // the card's colour
    float4 edge;    // its outline's
    float4 wave;    // the colour wave: its front (a share of the way out to the edge), its band's strength, the rim's, seconds
};
Texture2D behind : register(t0);
Texture2D content : register(t1);
Texture2D under : register(t2);   // scRGB: the frame the glass goes on, as it stands (dimmed, with the shadow)
SamplerState smooth : register(s0);

float4 vs(uint i : SV_VertexID) : SV_Position {
    return float4(float2((i << 1) & 2, i & 2) * float2(2, -2) + float2(-1, 1), 0, 1);
}

float3 encode(float3 c) {
    float3 a = abs(c);
    return sign(c) * (a <= 0.0031308 ? a * 12.92 : 1.055 * pow(max(a, 1e-6), 1 / 2.4) - 0.055);
}
float3 decode(float3 c) {
    float3 a = abs(c);
    return sign(c) * (a <= 0.04045 ? a / 12.92 : pow(max((a + 0.055) / 1.055, 1e-6), 2.4));
}

// An scRGB frame as the SDR one's values (over 1 past white), for the rest to work the same on both.
float4 as_srgb(float4 c) {
    float a = more.w > 0.5 ? c.a : 1;
    if (a <= 0) return 0;
    return float4(encode(c.rgb / a / frame.w) * a, a);
}
float4 to_srgb(float4 pos : SV_Position) : SV_Target {
    return as_srgb(behind.Load(int3(pos.xy, 0)));
}

float2 half_size(float2 q) {
    float2 n = clamp(q / box.zw, -1, 1);
    return max(box.zw + shape.xy * (1 - n.yx * n.yx), 1);
}

// The distance to the outline. Continuous corners: the curve starts 1.53 radii from the corner and eases in, as Apple's
// (squircle.rs), through the round corner's middle; where there's no room for that it goes back to round.
float outline(float2 p, float radius) {
    float2 q = p - box.xy, e = half_size(q);
    float m = min(e.x, e.y), r = min(radius, m), E = min(r * 1.5287, m);
    float n = lerp(2, 3.26, saturate((E - r) / (r * 0.5287)));
    float2 a = abs(q) - e + E;
    if (max(a.x, a.y) < 0) return max(a.x, a.y) - E;
    float2 c = max(a, 1e-4) / E;
    float L = pow(pow(c.x, n) + pow(c.y, n), 1 / n);
    return (L - 1) * E / length(pow(c / max(L, 1e-4), n - 1));
}

// One mip through a cubic B-spline: a wide blur off a small mip with none of its squares showing.
float4 cubic(float2 uv, float mip) {
    float2 size = max(floor(frame.xy / exp2(mip)), 1), x = uv * size - 0.5, f = frac(x), i = x - f;
    float2 g = 1 - f, w0 = g * g * g / 6, w1 = (4 - 6 * f * f + 3 * f * f * f) / 6;
    float2 w3 = f * f * f / 6, w2 = 1 - w0 - w1 - w3, s0 = w0 + w1, s1 = w2 + w3;
    float2 a = (i - 0.5 + w1 / s0) / size, b = (i + 1.5 + w3 / s1) / size;
    return (behind.SampleLevel(smooth, a, mip) * s0.x + behind.SampleLevel(smooth, float2(b.x, a.y), mip) * s1.x) * s0.y
         + (behind.SampleLevel(smooth, float2(a.x, b.y), mip) * s0.x + behind.SampleLevel(smooth, b, mip) * s1.x) * s1.y;
}
float4 back(float2 p) {
    float2 uv = p * frame.z / frame.xy;
    float lod = max(look.w, 0), m = floor(lod);
    float4 c = 0;
    if (lod < 2) c = behind.SampleLevel(smooth, uv, lod);
    if (lod > 1) c = lerp(c, lerp(cubic(uv, m), cubic(uv, m + 1), lod - m), saturate(lod - 1));
    if (more.w < 0.5) c.a = 1;
    return c;
}

// The welcome's distortion wave's colours (wave.rs `COLOURFUL`), flowing into one another.
static const float3 WAVE[7] = {
    float3(1.0, 0.788, 0.082), float3(0.494, 0.769, 1.0), float3(0.706, 0.157, 0.902), float3(0.922, 0.392, 0.627),
    float3(1.0, 0.690, 0.478), float3(0.604, 0.627, 1.0), float3(0.498, 0.851, 0.933)
};
float3 wave_colour(float u) {
    float x = frac(u) * 7;
    int i = min(int(x), 6), j = i == 6 ? 0 : i + 1;
    float m = frac(x);
    return lerp(WAVE[i], WAVE[j], m * m * (3 - 2 * m));
}

struct Out {
    float4 colour : SV_Target0;
    float4 cover : SV_Target1;
};

Out ps(float4 pos : SV_Position) {
    float2 p = pos.xy / frame.z;
    float d = outline(p, shape.z), cover = saturate(0.5 - d * frame.z) * shape.w;
    if (cover <= 0) discard;
    float G = look.x, T = look.y, solid = more.z;

    // The bevel is that of a rounder shape than the outline, or it creases along the diagonal of a tight corner.
    float R = max(shape.z, 36), dl = outline(p, R);
    float2 n = float2(outline(p + float2(0.8, 0), R), outline(p + float2(0, 0.8), R)) - dl;
    n /= max(length(n), 1e-3);
    float f = 1 - saturate(-dl / 30), bend = pow(f, 2.4) * 58 * G;
    float2 at = p - n * bend;

    // The colour wave (2026-12-22, after the welcome's: wave.rs): a ring going out from the middle swells what's
    // behind under its front, splitting its colours, with a band of the wave's colours riding it.
    float2 wq = p - box.xy, we = half_size(wq);
    float wr = length(wq / we), reach = min(we.x, we.y);
    float wd = (wr - wave.x) * reach;   // DIPs past the front (ahead of it > 0)
    float2 out_dir = wq / max(length(wq), 1e-3);
    float swell = wave.y > 0 ? exp(-wd * wd / 900) * wave.y * 9 : 0;
    at -= out_dir * swell;
    float split = max(bend * 0.1, swell * 0.35);
    float4 c = back(at);
    if (split > 0.1) {
        float2 s = bend * 0.1 > swell * 0.35 ? n : out_dir;
        c.r = back(at - s * split).r;
        c.b = back(at + s * split).b;
    }
    // Past white behind clear glass; behind the card as it stands, no brighter than white, or nothing reads on it.
    c.rgb = min(c.rgb, lerp(16, 1, solid));
    float dim = lerp(1, more.y, 0.45 + 0.55 * solid);
    c = float4(c.rgb * dim, 1 - (1 - c.a) * dim);
    c.rgb = max(lerp(c.rgb, dot(c.rgb, float3(0.3, 0.6, 0.1)), -0.18 * G), 0);
    c = lerp(c, float4(panel.rgb, 1), T);

    // Light on the rim: from above left, and its bounce below right. No glint inside it: the mockup's sat on the search
    // icon; and no shade below right, which was a dark blob in that corner.
    float3 most = max(c.rgb, 1);
    float lit = dot(n, normalize(float2(-0.5, -0.86)));
    float rim = smoothstep(2.6, 0.2, -d) * (0.16 + 0.84 * pow(abs(lit), 2.2) * (lit > 0 ? 1 : 0.6));
    c.rgb += G * (rim * 0.85 + pow(f, 3) * 0.1 * (0.6 + 0.4 * lit));
    c = lerp(c, float4(edge.rgb, 1), T * look.z * (1 - smoothstep(0.5, 1.1, -d)));

    if (panel.w > 0.5) {
        float2 q = p - box.xy;
        float4 t = content.SampleLevel(smooth, q / half_size(q) * 0.5 + 0.5, more.x) * look.z;
        c = c * (1 - t.a) + t;
    }

    // The wave's band: sharp ahead of the front, trailing off behind it in lobes, pink just ahead and blue behind as
    // the welcome's; and the rim lit in its colours once the front has reached it, the light running round.
    if (wave.y > 0 || wave.z > 0) {
        float turn = atan2(wq.y / we.y, wq.x / we.x), time = wave.w;
        float lobes = 0.5 + 0.5 * sin(2 * turn + time * 1.4) * cos(turn - time * 0.7 + 1.2);
        float band = 0;
        if (wd < 22) band = wd >= 0 ? pow(1 - wd / 22, 3) : pow(1 - saturate(-wd / (46 * lerp(0.6, 1.3, lobes))), 2.3);
        band *= wave.y;
        float3 col = wave_colour(0.62 + turn / 6.2832 + time * 0.13 + wd * 0.0015);
        col = lerp(col, float3(1, 0.478, 0.714), 0.5 * exp(-(wd - 12) * (wd - 12) / 400));
        col = lerp(col, float3(0.353, 0.745, 1), 0.5 * exp(-(wd + 34) * (wd + 34) / 800));
        col = lerp(col, 1, 0.55 * exp(-(wd + 3) * (wd + 3) / 100));
        float hug = exp(-d * d / 9) * smoothstep(-0.2, 0.25, wave.x - 1) * wave.z;
        float3 rimc = wave_colour(turn / 6.2832 + time * 0.3);
        float a = 1 - (1 - band) * (1 - hug);
        if (a > 0.0005) {
            float3 w = (col * band + rimc * hug * (1 - band)) / max(a, 1e-3);
            c.rgb = lerp(c.rgb, w * c.a, a);
        }
    }
    // The light stops at white, on an HDR screen too: only what's behind goes past it.
    c.rgb = clamp(c.rgb, 0, most);
    c.a = saturate(c.a);
    if (frame.w > 0) {
        // Laid over the frame here, as SDR values: the buffer's own blending is of light, and a thin bright rim fading
        // out over something dark stays far too bright in it.
        c = lerp(as_srgb(under.Load(int3(pos.xy, 0))), c, cover);
        cover = 1;
        c.rgb = decode(c.rgb / max(c.a, 1e-3)) * c.a * frame.w;
    } else {
        // Half a level of noise: the blurred colours would step.
        c.rgb = saturate(c.rgb + (frac(52.9829189 * frac(dot(pos.xy, float2(0.06711056, 0.00583715)))) - 0.5) / 255);
    }
    Out o;
    o.colour = c * cover;
    o.cover = cover;
    return o;
}
