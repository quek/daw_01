// Ripples: 立ち上がりごとに生まれて広がる波紋。低い音は中心から、高い音ほど外の点から広がる。波どうしは干渉する。シードで
// 輪の形 (円 / 角の丸い三角〜六角)・中心の位置・高い音の散らばり方・水面のゆらぎが変わる。
struct Shape {
    // 角の数 (0 = 円) と、多角形への寄せ方、向き。
    sides: f32,
    corner: f32,
    tilt: f32,
};

// 中心からの「輪の距離」。
fn ring_radius(d: vec2<f32>, s: Shape) -> f32 {
    let r = length(d);
    if (s.sides < 1.0) { return r; }
    let step = TAU / s.sides;
    let a = atan2(d.y, d.x) + s.tilt;
    // 辺の真ん中からの角度 (角で折り返す)。0.9 を掛けて、折り返しの角を丸める。
    let from_edge = asin(0.90 * sin(a * s.sides * 0.5)) * 2.0 / s.sides;
    return r * mix(1.0, cos(from_edge) / cos(step * 0.30), s.corner);
}

@fragment
fn fs_main(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let p = figure_pos(pos.xy) / F.a.w;
    let t = time();
    let re = F.m.w;
    let s = vec3<f32>(seeded(1.0), seeded(2.0), seeded(3.0));
    // 水面のゆらぎ (輪が真円のままだと硬い)。
    let q = p + vary(4.0, 0.04, 0.26) * (vec2<f32>(noise(vec3<f32>(p * 1.7, t * 0.25) + s * 30.0), noise(vec3<f32>(p * 1.7, t * 0.25) + s.zxy * 50.0)) - 0.5);
    var shape: Shape;
    let kind = i32(seeded(5.0) * 6.0);
    shape.sides = select(f32(kind) + 1.0, 0.0, kind < 2);
    shape.corner = vary(6.0, 0.65, 1.0);
    shape.tilt = seeded(7.0) * TAU + 0.05 * t;
    // 低い音の中心。画面の真ん中とは限らない。
    let half = F.view.xy / min(F.view.x, F.view.y);
    let aim = seeded(8.0) * TAU;
    let center = vec2<f32>(cos(aim), sin(aim)) * half * 0.62 * seeded(9.0) / F.a.w;
    // 画面の外では生まれない。
    let edge = 0.88 * half / F.a.w;
    let reach = vary(10.0, 0.45, 1.30);
    let stripes = max(round(F.look.y), 1.0);
    var wave = 0.0;
    var light = vec3<f32>(0.0);
    let n = i32(F.slow.z);
    for (var i = 0; i < n; i = i + 1) {
        let o = F.onsets[i];
        let age = o.x * (0.35 + 0.65 * F.look.x);
        if (age > 4.5) { continue; }
        // 生まれる場所は音の高さで決まる: 低い音は中心、高い音ほど外。
        let turn = TAU * (s.x + o.z * (1.5 + 2.0 * s.y)) + 0.10 * t;
        let home = clamp(center + vec2<f32>(cos(turn), sin(turn)) * reach * smoothstep(0.36, 0.85, o.z), -edge, edge);
        let r = ring_radius(q - home, shape);
        let front = 0.62 * age + 0.16 * (1.0 - exp(-age * 5.0));
        let width = 0.045 + 0.040 * age;
        let life = exp(-age * 0.95) * (0.30 + 0.90 * o.y) * o.w * (0.45 + 0.55 * re);
        // 波の束: 前線の後ろに縞が続く。
        let x = (r - front) / (width * stripes * 0.5);
        let packet = exp(-x * x * 2.0) * cos(x * PI * stripes * 0.9);
        wave = wave + packet * life;
        let off = (r - front) / (0.006 + 0.004 * age);
        let rim = exp(-off * off);
        let halo = exp(-abs(r - front) * 9.0) * 0.20 * F.look.z;
        light = light + tint(o.z * 1.5 - 0.15) * (rim * 1.05 + halo) * life;
    }
    // 静かな所でも、ごく弱い同心円がゆっくり流れる。
    let r = ring_radius(q - center, shape);
    let idle = pow(0.5 + 0.5 * cos(r * 34.0 - t * 1.1), 10.0) * exp(-r * 1.3) * 0.055;
    let crest = pow(max(wave, 0.0), 1.5);
    let trough = pow(max(-wave, 0.0), 1.5);
    light = light + F.a.rgb * (crest * 0.85 + idle) + F.b.rgb * (trough * 0.55 + idle * 0.6);
    // 低域でふくらむ中心の光。
    light = light + tint(0.35) * exp(-r * r * 38.0) * (0.06 + 0.42 * F.level.y * re) * F.look.z;
    return finish(light, pos.xy);
}
