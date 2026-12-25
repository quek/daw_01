// Terrain: 奥へ流れる山並み。手前の列がいまの音。手前の山は奥の山を隠す。シードで、低音の山の並び (中央の山 / 片側に
// 寄った山 / 両脇の山に挟まれた谷 / 双子の山)・下地の起伏・太陽の位置と大きさ・地平線の高さが変わる。
struct Land {
    // 低音の山の並び (0..3) と、山の中心。
    kind: i32,
    peak: f32,
    // 下地の起伏の高さと細かさ。
    hills: f32,
    grain: f32,
    shift: f32,
    // 低音の山の細さ (大きいほど広い)。
    broad: f32,
};
var<private> land: Land;

// 横位置 → 0 (低音) .. 1 (高音)。
fn tone_at(x: f32) -> f32 {
    switch land.kind {
        case 0: { return abs(x - land.peak * 0.15); }
        case 1: { return abs(x - land.peak) / (1.0 + abs(land.peak)); }
        // 手前の列は横の 0.69 までしか画面に入らないので、低音の山はその内側に置く。
        case 2: { return 1.0 - abs(x - land.peak * 0.1) / 0.62; }
        default: { return abs(abs(x) - 0.5) * 2.0; }
    }
}

fn row_value(row: i32, x: f32) -> f32 {
    let u = clamp(tone_at(x), 0.0, 1.0);
    let q = pow(u, land.broad) * f32(BANDS - 1);
    let i = min(i32(q), BANDS - 2);
    let k = row * BANDS + i;
    let v = mix(F.rows[k / 4][k % 4], F.rows[(k + 1) / 4][(k + 1) % 4], smoothstep(0.0, 1.0, q - f32(i)));
    return v * v * smoothstep(1.0, 0.72, u) * smoothstep(1.0, 0.86, abs(x));
}

// 列 `row` の、横位置 `x` (-1..1) の高さ。
fn height(row: i32, x: f32, world_row: f32) -> f32 {
    // 音が無くても、なだらかな起伏が残る。
    let hills = noise2(vec2<f32>(x * land.grain + land.shift, world_row * 0.21));
    let ripple = noise2(vec2<f32>(x * 26.0, world_row * 1.7 + 31.0)) - 0.5;
    let v = row_value(row, x);
    return land.hills * hills + v * (0.42 + 0.16 * ripple) * F.m.w;
}

@fragment
fn fs_main(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let p = figure_pos(pos.xy);
    let half = F.view.xy / min(F.view.x, F.view.y);
    let size = F.a.w;
    let rows = clamp(i32(F.look.y), 2, 64);
    let px = 2.0 / min(F.view.x, F.view.y);
    land.kind = min(i32(seeded(11.0) * 4.0), 3);
    land.peak = vary(2.0, 0.35, 0.70) * select(1.0, -1.0, seeded(3.0) < 0.5);
    land.hills = vary(4.0, 0.08, 0.34);
    land.grain = vary(5.0, 2.0, 7.0);
    land.broad = vary(10.0, 0.60, 1.25);
    land.shift = seeded(6.0) * 50.0;
    let sun_at = vary(7.0, -0.60, 0.60) * half.x;
    let sun_size = vary(8.0, 0.55, 1.5);
    let horizon = vary(9.0, -0.34, -0.06) * half.y;
    let bottom = 0.90 * half.y;
    var light = vec3<f32>(0.0);
    var hidden = false;
    for (var i = 0; i < rows; i = i + 1) {
        // 奥行き 0 (手前) → 1 (奥)。いまの行の進みぶんずつ滑らかに動く。
        let z = (f32(i) + F.slow.w) / f32(rows);
        if (z >= 1.0) { break; }
        let depth = 1.0 / (1.0 + 3.6 * z);
        let ground = horizon + (bottom - horizon) * (depth - 0.2174) / 0.7826;
        let width = 1.45 * max(half.x, 0.75) * mix(1.0, depth, 0.42) * size;
        let x = p.x / width;
        if (abs(x) > 1.0) { continue; }
        let tall = 1.25 * depth * size * min(half.y, 1.2);
        let world = F.b.w - f32(i);
        // 列は音の粒度で決まるので、起伏の番号は行の区切りと揃えて、流れても形が変わらない。
        // 稜線がどんなに高くても届かない所は、高さを計算せずに次の列へ。
        if (p.y < ground - (land.hills + 0.5 * F.m.w) * tall - 0.10 * depth) { continue; }
        let h = height(i, x, world);
        let y = ground - h * tall;
        let e = 0.004;
        let slope = (height(i, x + e, world) - h) * tall / (e * width);
        let away = abs(p.y - y);
        let d = away / sqrt(1.0 + slope * slope);
        let line = max(0.0034 * depth, 0.75 * px);
        let peak = clamp((ground - y) / (0.42 * tall), 0.0, 1.0);
        // 生まれたての行と、奥の端は薄くする。
        let fade = smoothstep(0.0, 1.0, z * f32(rows)) * smoothstep(1.0, 0.55, z) * smoothstep(1.0, 0.90, abs(x));
        let color = tint(z * 1.25 - 0.35 * peak + 0.05);
        let glow = exp(-away / (0.022 * depth + 0.002)) * 0.17 * F.look.z;
        light = light + color * (exp(-d * d / (line * line)) * (0.50 + 1.3 * peak) + glow * (0.25 + peak)) * fade;
        if (p.y > y && fade > 0.35) {
            hidden = true;
            // 山肌: 稜線の下がうっすら光る。
            light = light + color * 0.10 * peak * exp(-(p.y - y) * 7.0 / depth) * fade;
            break;
        }
    }
    if (!hidden) {
        // 地平線の向こうの光。低域でふくらむ。
        let c = vec2<f32>(p.x - sun_at, p.y - horizon);
        let sun = exp(-dot(c, c) * 7.0 / (size * size * sun_size * sun_size)) * (0.05 + 0.40 * F.level.y * F.m.w + 0.16 * F.slow.x);
        let line = exp(-abs(c.y) * 24.0) * exp(-c.x * c.x * 1.6) * (0.10 + 0.28 * F.slow.x);
        light = light + (F.b.rgb * line + tint(0.45) * sun) * F.look.z;
    }
    return finish(light, pos.xy);
}
