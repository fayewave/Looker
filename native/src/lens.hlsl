// The command palette's glass (lens.rs): compiled by build.rs into the exe.
cbuffer C : register(b0) {
    float4 frame;   // what's behind, in pixels (w, h); pixels a DIP; scRGB's white (0: an SDR frame)
    float4 box;     // middle, half size (DIPs)
    float4 shape;   // how far the sides, and the top and bottom, bow out (DIPs); corner radius; opacity
    float4 look;    // glass, tint, content, blur of what's behind (mip)
    float4 more;    // content's blur (mip), what the dim leaves, solid, what's behind has alpha
    float4 panel;   // the card's colour
    float4 edge;    // its outline's
    float4 wave;    // the wave's distortion: how far it pulls in (< 0: swells out), its colour split (DIPs at the edge); the content's size over the glass's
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

// The content at `q` from the glass's middle (DIPs); nothing past its edges (the wave pulls in from beyond them).
float4 picture(float2 q) {
    float2 uv = q / (half_size(q) * wave.z) * 0.5 + 0.5;
    if (any(uv != saturate(uv))) return 0;
    return content.SampleLevel(smooth, uv, more.x) * look.z;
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

    // The welcome wave's distortion (wave.rs): what's behind and the content pulled in towards the
    // middle (`wave.x` > 0) or swelled out from it (< 0), the more the nearer the edge, their colours splitting outward
    // (`wave.y` DIPs at the edge) as they bend.
    float2 wq = p - box.xy, wu = wq / half_size(wq);
    float wk = dot(wu, wu) * 0.5;
    float2 out_dir = wq / max(length(wq), 1e-3);
    at += wq * wave.x * wk;
    float wsplit = wave.y * saturate(sqrt(wk));
    float4 c = back(at);
    // Only the wave splits colours: the rim's bend did too, plain to see through the clear glass of the opening.
    if (wsplit > 0.1) {
        c.r = back(at - out_dir * wsplit).r;
        c.b = back(at + out_dir * wsplit).b;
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
        float2 q = wq * (1 + wave.x * wk);
        float4 t = picture(q);
        if (wsplit > 0.1) {
            t.r = picture(q - out_dir * wsplit).r;
            t.b = picture(q + out_dir * wsplit).b;
        }
        c = c * (1 - t.a) + t;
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
