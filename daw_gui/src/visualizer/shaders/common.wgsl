// 抽象図形の shader の共通部 (gpu.rs が各 shader の頭に付ける)。`Frame` の並びは figure.rs の `uniform` と同じ。

const PI: f32 = 3.14159265;
const TAU: f32 = 6.28318531;
const BANDS: i32 = 48;

struct Frame {
    // (幅 px, 高さ px, 絵が進んだ量 (速さ 1 なら秒), シード)
    view: vec4<f32>,
    // (色 1, 大きさ) / (中間の色, 音への反応) / (色 2, いまの行の番号)
    a: vec4<f32>,
    m: vec4<f32>,
    b: vec4<f32>,
    // (空き, 細かさ, 光のにじみ, 背景の不透明度)
    look: vec4<f32>,
    // (音量, 低域, 中域, 高域)
    level: vec4<f32>,
    // (ゆっくりした音量, 音の高さの重心, 立ち上がりの数, いまの行の進み)
    slow: vec4<f32>,
    bands: array<vec4<f32>, 12>,
    // (何秒前 (Ripples は輪の広がり具合の年齢), 強さ, 音の高さ, 古い順に押し出される前の薄れ 1..0)
    onsets: array<vec4<f32>, 16>,
    // 64 行 × 48 帯 (0 行目 = いま)
    rows: array<vec4<f32>, 768>,
};

@group(0) @binding(0) var<uniform> F: Frame;

// 短い辺の半分を 1、中心を原点とする座標 (y は下向き)。
fn figure_pos(px: vec2<f32>) -> vec2<f32> {
    return (2.0 * px - F.view.xy) / min(F.view.x, F.view.y);
}

// 色 1 (0) → 中間 → 色 2 (1)。
fn tint(t: f32) -> vec3<f32> {
    let k = clamp(t, 0.0, 1.0) * 2.0;
    return mix(mix(F.a.rgb, F.m.rgb, min(k, 1.0)), F.b.rgb, max(k - 1.0, 0.0));
}

fn time() -> f32 { return F.view.z; }

// シードごとに違う 0..1。
fn seeded(salt: f32) -> f32 { return hash3(vec3<i32>(i32(F.view.w), i32(salt), 5)); }

// シードで決まる lo..hi の値。
fn vary(salt: f32, lo: f32, hi: f32) -> f32 { return mix(lo, hi, seeded(salt)); }

// 整数の格子点 → 0..1。小数で作ると、隣の升から見た同じ点の値が丸めで食い違い、絵に直線の継ぎ目が出る。
fn hash3(p: vec3<i32>) -> f32 {
    var v = vec3<u32>(p) * 1664525u + 1013904223u;
    v.x = v.x + v.y * v.z;
    v.y = v.y + v.z * v.x;
    v.z = v.z + v.x * v.y;
    v = v ^ (v >> vec3<u32>(16u));
    v.x = v.x + v.y * v.z;
    return f32(v.x >> 8u) / 16777216.0;
}

// 滑らかな乱数の場 (0..1)。
fn noise(p: vec3<f32>) -> f32 {
    let i = vec3<i32>(floor(p));
    let f = fract(p);
    let u = f * f * f * (f * (f * 6.0 - 15.0) + 10.0);
    let e = vec2<i32>(0, 1);
    let x00 = mix(hash3(i), hash3(i + e.yxx), u.x);
    let x10 = mix(hash3(i + e.xyx), hash3(i + e.yyx), u.x);
    let x01 = mix(hash3(i + e.xxy), hash3(i + e.yxy), u.x);
    let x11 = mix(hash3(i + e.xyy), hash3(i + e.yyy), u.x);
    return mix(mix(x00, x10, u.y), mix(x01, x11, u.y), u.z);
}

fn noise2(p: vec2<f32>) -> f32 {
    let i = vec3<i32>(vec2<i32>(floor(p)), 7);
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    let e = vec2<i32>(0, 1);
    return mix(mix(hash3(i), hash3(i + e.yxx), u.x), mix(hash3(i + e.xyx), hash3(i + e.yyx), u.x), u.y);
}

fn fbm(p: vec3<f32>) -> f32 {
    var q = p;
    var sum = 0.0;
    var amp = 0.5;
    for (var i = 0; i < 4; i = i + 1) {
        sum = sum + amp * noise(q);
        q = vec3<f32>(q.x * 1.6 - q.y * 1.2, q.x * 1.2 + q.y * 1.6, q.z * 1.4 + 7.3);
        amp = amp * 0.5;
    }
    return sum / 0.9375;
}

fn band(x: f32) -> f32 {
    let p = clamp(x, 0.0, 1.0) * f32(BANDS - 1);
    let i = min(i32(p), BANDS - 2);
    let t = smoothstep(0.0, 1.0, p - f32(i));
    return mix(F.bands[i / 4][i % 4], F.bands[(i + 1) / 4][(i + 1) % 4], t);
}


// 重ねた光 (linear、上限なし) → 出力の 1 画素 (straight alpha)。
// 明るい所は白へ寄せて飛ばす。alpha は光の強さより多めに取る — alpha は 8 bit の linear なので、そのままだと暗い
// にじみに段が見える。残る段は 1 段ぶんの揺らぎで散らす。
fn finish(light: vec3<f32>, px: vec2<f32>) -> vec4<f32> {
    let hot = max(max(light.r, light.g), light.b);
    let whitened = light + vec3<f32>(0.18) * max(hot - 0.9, 0.0);
    let c = 1.0 - exp(-whitened);
    let m = max(max(c.r, c.g), c.b);
    var a = pow(m, 0.7);
    let dither = fract(52.9829189 * fract(dot(px, vec2<f32>(0.06711056, 0.00583715)))) - 0.5;
    a = clamp(a + dither / 255.0 * step(0.0005, m), 0.0, 1.0);
    let bg = F.look.w;
    let out_a = a + bg * (1.0 - a);
    if (out_a <= 0.0) {
        return vec4<f32>(0.0);
    }
    return vec4<f32>(min(c / out_a, vec3<f32>(1.0)), out_a);
}

@vertex
fn vs_full(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let xy = vec2<f32>(f32(i32(i & 1u) * 4 - 1), f32(i32(i >> 1u) * 4 - 1));
    return vec4<f32>(xy, 0.0, 1.0);
}
