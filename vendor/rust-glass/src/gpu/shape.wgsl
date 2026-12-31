// Everything that is not glass: fills, strokes, shadows, text, icons, images.

struct Shape {
    rect: vec4f,
    uv: vec4f,          // texture coords, or gradient direction in xy
    color: vec4f,
    color2: vec4f,
    radius: vec2f,
    stroke: f32,
    soft: f32,
    clip: vec4f,
    kind: u32,
    mask: u32,
    power: f32,
    pad: f32,
};

@group(0) @binding(3) var<storage, read> shapes: array<Shape>;
@group(1) @binding(0) var glyphs: texture_2d<f32>;
@group(1) @binding(1) var sprites: texture_2d<f32>;
@group(2) @binding(0) var image: texture_2d<f32>;

const RRECT: u32 = 0u;
const GLYPH: u32 = 1u;
const SPRITE: u32 = 2u;
const IMAGE: u32 = 3u;
const ARC: u32 = 4u;
const LINE: u32 = 5u;
// The inside of glass drawn at half resolution: premultiplied, scaled up.
const HALF: u32 = 6u;
// GPU-native PS3/PSP undulating procedural wallpaper.
const WAVE_BG: u32 = 7u;

fn wave_hex(r: u32, g: u32, b: u32) -> vec3f {
    return vec3f(f32(r), f32(g), f32(b)) / 255.0;
}

fn wave_ramp3(a: vec3f, b: vec3f, c: vec3f, t_in: f32) -> vec3f {
    let t = clamp(t_in, 0.0, 1.0) * 2.0;
    if (t < 1.0) {
        return mix(a, b, smoothstep(0.0, 1.0, t));
    }
    return mix(b, c, smoothstep(0.0, 1.0, t - 1.0));
}

fn wave_ramp4(a: vec3f, b: vec3f, c: vec3f, d: vec3f, t_in: f32) -> vec3f {
    let t = clamp(t_in, 0.0, 1.0) * 3.0;
    if (t < 1.0) {
        return mix(a, b, smoothstep(0.0, 1.0, t));
    }
    if (t < 2.0) {
        return mix(b, c, smoothstep(0.0, 1.0, t - 1.0));
    }
    return mix(c, d, smoothstep(0.0, 1.0, t - 2.0));
}

fn wave_hash(sx: f32, sy: f32, k: f32) -> f32 {
    return abs(fract(sin(sx * 127.1 + sy * 311.7 + k) * 43758.547));
}

fn wave_aurora(
    ax: f32,
    ay: f32,
    phase: f32,
    intensity: f32,
    detail: f32,
    swirl: f32,
    base0: vec3f,
    base1: vec3f,
    base2: vec3f,
    base3: vec3f,
    col0: vec3f,
    col1: vec3f,
    col2: vec3f,
    col3: vec3f,
) -> vec3f {
    let cols = array<vec3f, 4>(col0, col1, col2, col3);
    var c = wave_ramp4(base0, base1, base2, base3, ay);
    let layers = select(select(3, 4, detail > 0.35), 4, detail > 0.70);
    for (var i = 0; i < 4; i++) {
        if (i >= layers) { break; }
        let f = f32(i);
        let dir = select(-1.0, 1.0, (i & 1) == 0);
        let drift = phase * (0.28 + f * 0.09) * dir;
        let primary = sin(ax * (1.7 + f * 0.55) + drift + f * 1.9);
        let secondary = select(
            0.0,
            0.048 * intensity * cos(ax * (4.6 + swirl * 1.2) - drift * 1.4 + f * 0.8 + ay * swirl * 2.4),
            detail > 0.35
        );
        let roll = swirl * 0.065 * intensity * sin(ay * 4.2 + drift * 1.2 + f * 1.1);
        let wave_y = 0.27 + f * 0.115 + (0.115 * intensity) * primary + secondary + roll;
        let d = ay - wave_y;
        let glow = select(exp(d * 20.0), exp(-d * (5.2 - swirl * 0.8)), d > 0.0);
        let crest = exp(-d * d * 520.0) * (0.22 + 0.14 * intensity);
        let streak = select(
            0.85,
            0.70 + 0.30 * (sin(ax * 28.0 + drift * 2.5 + f * 6.0) * cos(ax * 13.0 - drift * 1.3)),
            detail > 0.35
        );
        c = mix(c, cols[i], clamp(glow * streak * (0.44 + 0.12 * intensity), 0.0, 0.82));
        c = c + cols[i] * crest * (0.35 + 0.15 * swirl);
    }
    if (detail > 0.70 && ay < 0.72) {
        let gx = ax * 38.0 + phase * 0.18 * (0.5 + swirl);
        let gy = ay * 38.0 - phase * swirl * 0.28;
        let sx = floor(gx);
        let sy = floor(gy);
        let h0 = wave_hash(sx, sy, 0.0);
        if (h0 > 0.80) {
            let ox = 0.2 + 0.6 * wave_hash(sx, sy, 1.0);
            let oy = 0.2 + 0.6 * wave_hash(sx, sy, 2.0);
            let dx = gx - sx - ox;
            let dy = gy - sy - oy;
            let dist = sqrt(dx * dx + dy * dy);
            let r = 0.032 + 0.038 * wave_hash(sx, sy, 3.0);
            let twinkle = 0.45 + 0.55 * sin(phase * (1.8 + 2.4 * h0) + h0 * 31.4);
            let spark_col = mix(vec3f(1.0), col0, 0.35 * swirl);
            c = mix(c, spark_col, smoothstep(r, r * 0.2, dist) * (0.22 + 0.42 * twinkle) * intensity);
        }
    }
    return c;
}

fn wave_bg_color(preset: u32, ax: f32, ay: f32, phase: f32, intensity: f32, detail: f32) -> vec3f {
    let inten = clamp(intensity, 0.25, 1.6);
    let p = phase;
    if (preset == 0u) {
        // HRPC Aurora: PS3 XMB Silk Curtains
        return wave_aurora(
            ax, ay, p, inten, detail, 0.0,
            wave_hex(5u, 9u, 20u), wave_hex(11u, 19u, 40u), wave_hex(17u, 16u, 38u), wave_hex(6u, 10u, 20u),
            wave_hex(56u, 189u, 248u), wave_hex(139u, 92u, 246u), wave_hex(52u, 211u, 153u), wave_hex(99u, 102u, 241u)
        );
    }
    if (preset == 1u) {
        // Obsidian: PSP Braided Liquid Filaments
        var c = wave_ramp3(wave_hex(20u, 23u, 32u), wave_hex(13u, 15u, 22u), wave_hex(9u, 10u, 15u), ay);
        let max_f = select(select(3, 4, detail > 0.35), 6, detail > 0.70);
        for (var i = 0; i < 6; i++) {
            if (i >= max_f) { break; }
            let f = f32(i);
            let dir = select(-1.0, 1.0, (i & 1) == 0);
            let drift = p * (0.26 + f * 0.06) * dir;
            let path = -0.02
                + f * (0.20 + select(0.14, 0.0, detail > 0.70))
                + (0.145 * inten) * sin(ax * (1.95 + 0.28 * f) + drift + f * 1.6)
                + select(0.0, 0.042 * inten * cos(ax * 5.0 - drift * 1.2 + f * 2.1), detail > 0.35);
            let w = (0.052 + 0.016 * sin(ax * 3.1 + p * 0.55 + f)) * (0.85 + 0.15 * inten);
            let d = (ay - path) / max(w, 0.01);
            if (abs(d) < 1.0) {
                let s = sqrt(max(1.0 - d * d, 0.0));
                let travel = 0.72 + 0.28 * sin(ax * 3.6 - drift * 2.2 + f * 1.4);
                let hl = max(1.0 - pow((d + 0.44) / 0.16, 2.0), 0.0) * 0.72 * travel
                    + max(1.0 - pow((d - 0.60) / 0.12, 2.0), 0.0) * 0.30;
                let rim_col = select(wave_hex(56u, 189u, 248u), wave_hex(139u, 92u, 246u), (i & 1) == 0);
                let body = mix(wave_hex(9u, 11u, 16u), wave_hex(36u, 42u, 58u), s * 0.68);
                let sheen = mix(body, rim_col, hl * (0.48 + 0.14 * inten));
                let final_fil = mix(sheen, vec3f(0.94), hl * 0.38);
                c = mix(c, final_fil, smoothstep(1.0, 0.93, abs(d)));
            } else if (d > 1.0 && d < 2.25) {
                c = mix(c, vec3f(0.0), (2.25 - d) / 1.25 * 0.30);
            }
        }
        return c;
    }
    if (preset == 2u) {
        // Pulse Wave: Classic PSP/PS3 XMB Harmonic Lissajous Sweep
        var c = wave_ramp3(wave_hex(10u, 8u, 24u), wave_hex(21u, 17u, 48u), wave_hex(10u, 13u, 28u), ay);
        let max_r = select(select(3, 4, detail > 0.35), 5, detail > 0.70);
        let rcols = array<vec3f, 5>(
            wave_hex(139u, 92u, 246u),
            wave_hex(56u, 189u, 248u),
            wave_hex(236u, 72u, 153u),
            wave_hex(52u, 211u, 153u),
            wave_hex(99u, 102u, 241u)
        );
        let base_ys = array<f32, 5>(0.34, 0.50, 0.64, 0.44, 0.74);
        let amps = array<f32, 5>(0.13, 0.11, 0.10, 0.09, 0.08);
        for (var i = 0; i < 5; i++) {
            if (i >= max_r) { break; }
            let f = f32(i);
            let dir = select(-1.0, 1.0, (i & 1) == 0);
            let freq = 2.1 + f * 0.42;
            let env = 0.65 + 0.35 * sin(ax * 1.15 - p * 0.34 * dir + f * 1.3);
            let wave_y = base_ys[i] + amps[i] * inten * env * sin(ax * freq + p * (0.45 + f * 0.08) * dir + f * 1.5);
            let dy = abs(ay - wave_y);
            let band = exp(-dy * (11.5 - f * 0.8));
            let silk_edge = exp(-dy * 42.0);
            let k = (0.30 + 0.16 * inten) * band + (0.28 + 0.12 * inten) * silk_edge;
            c = c + rcols[i] * k * 0.62;
        }
        if (detail > 0.70) {
            let gx = ax * 30.0 - p * 0.55;
            let gy = ay * 30.0 + p * 0.32;
            let sx = floor(gx);
            let sy = floor(gy);
            let h0 = wave_hash(sx, sy, 7.0);
            if (h0 > 0.85) {
                let dx = gx - sx - (0.25 + 0.5 * wave_hash(sx, sy, 8.0));
                let dy = gy - sy - (0.25 + 0.5 * wave_hash(sx, sy, 9.0));
                let dist = sqrt(dx * dx + dy * dy);
                let pulse = 0.35 + 0.65 * sin(p * 2.8 + h0 * 24.0);
                c = c + wave_hex(165u, 224u, 255u) * smoothstep(0.08, 0.015, dist) * pulse * 0.35 * inten;
            }
        }
        return clamp(c, vec3f(0.0), vec3f(1.0));
    }
    if (preset == 3u) {
        // Glacier: Prismatic Arctic Caustic Tide
        let diag = (ax * 0.45 + ay * 0.85) * 0.72 + 0.04 * inten * sin(p * 0.32 + ax * 1.4);
        var c = wave_ramp4(wave_hex(238u, 244u, 251u), wave_hex(220u, 234u, 249u), wave_hex(215u, 230u, 247u), wave_hex(232u, 239u, 250u), diag);
        let bcols = array<vec3f, 3>(
            wave_hex(56u, 189u, 248u),
            wave_hex(99u, 102u, 241u),
            wave_hex(52u, 211u, 153u)
        );
        let bys = array<f32, 3>(0.28, 0.54, 0.78);
        let bamps = array<f32, 3>(0.09, 0.11, 0.08);
        for (var i = 0; i < 3; i++) {
            let f = f32(i);
            let dir = select(-1.0, 1.0, (i & 1) == 0);
            let drift = p * (0.24 + f * 0.07) * dir;
            let wave_y = bys[i] + bamps[i] * inten * sin(ax * (2.1 + f * 0.45) + drift + f * 1.7);
            let band = exp(-abs(ay - wave_y) * 8.2);
            let caustic = select(
                1.0,
                0.78 + 0.22 * cos(ax * 9.0 + ay * 6.0 - drift * 2.1 + f),
                detail > 0.35
            );
            c = mix(c, bcols[i], clamp(band * caustic * (0.26 + 0.10 * inten), 0.0, 0.55));
        }
        if (detail > 0.70) {
            let prism = sin((ax * 3.8 + ay * 2.9) - p * 0.5) * cos((ax * 2.6 - ay * 4.2) + p * 0.35);
            let shimmer = max(prism, 0.0) * 0.065 * inten;
            c = mix(c, wave_hex(255u, 255u, 255u), shimmer);
        }
        return clamp(c, vec3f(0.0), vec3f(1.0));
    }
    if (preset == 4u) {
        // Ember: Parallax Solar Horizon Dunes
        let sky_shift = 0.04 * inten * sin(p * 0.25);
        var c = wave_ramp4(
            wave_hex(155u, 199u, 240u),
            wave_hex(207u, 226u, 245u),
            wave_hex(249u, 222u, 194u),
            wave_hex(245u, 174u, 121u),
            ay * 1.35 + sky_shift
        );
        let pa = array<vec3f, 4>(
            wave_hex(234u, 126u, 86u),
            wave_hex(216u, 90u, 67u),
            wave_hex(180u, 61u, 64u),
            wave_hex(120u, 40u, 69u)
        );
        let pb = array<vec3f, 4>(
            wave_hex(201u, 78u, 62u),
            wave_hex(158u, 51u, 57u),
            wave_hex(107u, 39u, 63u),
            wave_hex(56u, 25u, 59u)
        );
        for (var i = 0; i < 4; i++) {
            let f = f32(i);
            let speed = 0.16 + f * 0.11;
            let px_x = ax + p * speed * 0.42;
            let h = 0.46
                + f * 0.135
                + (0.058 * inten) * sin(px_x * (2.0 + f * 0.55) + f * 1.8)
                + select(0.0, 0.022 * inten * cos(px_x * (4.8 - f * 0.4) - p * 0.22 + f * 0.8), detail > 0.35);
            if (ay > h) {
                let d = clamp((ay - h) * 3.2, 0.0, 1.0);
                let ridge = smoothstep(0.015, 0.0, ay - h);
                let k = mix(pa[i], pb[i], d);
                let sun = 0.36 + 0.16 * sin(ax * 3.2 - p * 0.45 + f);
                c = mix(k, wave_hex(255u, 213u, 166u), ridge * sun * inten);
            }
        }
        return clamp(c, vec3f(0.0), vec3f(1.0));
    }
    // Preset 5u: Crimson Aurora — Swirling Magnetic Plasma Veils
    return wave_aurora(
        ax, ay, p * 1.18, inten, detail, 1.0,
        wave_hex(6u, 8u, 18u), wave_hex(11u, 17u, 36u), wave_hex(20u, 11u, 28u), wave_hex(7u, 9u, 18u),
        wave_hex(235u, 38u, 60u), wave_hex(56u, 189u, 248u), wave_hex(124u, 58u, 237u), wave_hex(244u, 63u, 94u)
    );
}

struct VOut {
    @builtin(position) pos: vec4f,
    @location(0) p: vec2f,
    @location(1) t: vec2f,
    @location(2) @interpolate(flat) i: u32,
};

@vertex
fn vs(@builtin(vertex_index) vi: u32, @builtin(instance_index) ii: u32) -> VOut {
    let s = shapes[ii];
    let c = quad_corner(vi);
    var lo = s.rect.xy;
    var hi = s.rect.zw;
    if (s.kind == LINE) {
        let r = s.stroke + 1.0;
        lo = min(s.rect.xy, s.rect.zw) - r;
        hi = max(s.rect.xy, s.rect.zw) + r;
    } else if (s.kind == RRECT || s.kind == ARC) {
        let e = s.soft * 2.5 + 1.0;
        lo -= e;
        hi += e;
    }
    var o: VOut;
    o.p = mix(lo, hi, c);
    o.t = mix(s.uv.xy, s.uv.zw, c);
    o.pos = to_ndc(o.p);
    o.i = ii;
    return o;
}

@fragment
fn fs(in: VOut) -> @location(0) vec4f {
    let s = shapes[in.i];
    let p = in.p;
    var cov = 1.0;
    var color = s.color;
    let center = (s.rect.xy + s.rect.zw) * 0.5;
    let half = (s.rect.zw - s.rect.xy) * 0.5;

    if (s.kind == HALF) {
        let t = textureSampleLevel(image, samp, in.t, 0.0);
        return t * clip_coverage(s.clip, p) * mask_coverage(s.mask, p);
    }
    if (s.kind == WAVE_BG) {
        let rect_size = max(s.rect.zw - s.rect.xy, vec2f(1.0));
        let ax = (p.x - s.rect.x) / rect_size.y;
        let ay = (p.y - s.rect.y) / rect_size.y;
        let preset_id = u32(s.uv.w + 0.5);
        let col = wave_bg_color(preset_id, ax, ay, s.uv.x, s.uv.y, s.uv.z);
        let a = s.color.a * clip_coverage(s.clip, p) * mask_coverage(s.mask, p);
        return vec4f(col * a, a);
    }
    if (s.kind == GLYPH) {
        cov = textureSampleLevel(glyphs, samp, in.t, 0.0).r;
    } else if (s.kind == SPRITE) {
        let t = textureSampleLevel(sprites, samp, in.t, 0.0);
        color = vec4f(t.rgb / max(t.a, 1e-4), t.a * s.color.a);
    } else if (s.kind == LINE) {
        let a = s.rect.xy;
        let ab = s.rect.zw - a;
        let h = clamp(dot(p - a, ab) / max(dot(ab, ab), 1e-5), 0.0, 1.0);
        let d = length(p - a - ab * h) - s.stroke;
        cov = edge_aa(d);
    } else if (s.kind == ARC) {
        // radius.x = start angle, radius.y = sweep, round caps
        let q = p - center;
        let rr = min(half.x, half.y) - s.stroke;
        var ang = atan2(q.y, q.x) - s.radius.x;
        ang = ang - floor(ang / 6.2831853) * 6.2831853;
        var d: f32;
        if (ang <= s.radius.y) {
            d = abs(length(q) - rr) - s.stroke;
        } else {
            let e0 = vec2f(cos(s.radius.x), sin(s.radius.x)) * rr;
            let e = s.radius.x + s.radius.y;
            let e1 = vec2f(cos(e), sin(e)) * rr;
            d = min(length(q - e0), length(q - e1)) - s.stroke;
        }
        cov = edge_aa(d);
        // The round cap before the start keeps the start color.
        var at = clamp(ang / max(s.radius.y, 1e-3), 0.0, 1.0);
        if (ang > s.radius.y && 6.2831853 - ang < ang - s.radius.y) {
            at = 0.0;
        }
        color = mix(s.color, s.color2, at);
    } else {
        let d = sd_squircle(p - center, half, s.radius, s.power).x;
        if (s.stroke > 0.0) {
            cov = edge_aa(abs(d + s.stroke * 0.5) - s.stroke * 0.5);
        } else if (s.soft > 0.0) {
            cov = 1.0 / (1.0 + exp(d / (s.soft * 0.42)));
        } else {
            cov = edge_aa(d);
        }
        if (s.kind == IMAGE) {
            let texels = abs(s.uv.zw - s.uv.xy) * vec2f(textureDimensions(image));
            let ratio = texels / max(half * 2.0, vec2f(1.0));
            let lod = max(log2(max(max(ratio.x, ratio.y), 0.001)), 0.0);
            let t = textureSampleLevel(image, samp, in.t, lod);
            color = vec4f(t.rgb * s.color.rgb, t.a * s.color.a);
        } else {
            let t = clamp(dot((p - s.rect.xy) / max(half * 2.0, vec2f(1.0)), s.uv.xy), 0.0, 1.0);
            color = mix(s.color, s.color2, t);
        }
    }

    let a = color.a * cov * clip_coverage(s.clip, p) * mask_coverage(s.mask, p);
    return vec4f(color.rgb * a, a);
}
