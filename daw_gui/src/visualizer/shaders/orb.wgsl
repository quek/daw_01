// Orb: 少しずつずれた薄い膜を重ねた光の玉。低域で膨らみ、中域で大きく、高域で細かく輪郭が波打つ。
@fragment
fn fs_main(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let p = figure_pos(pos.xy) / F.a.w;
    let r = length(p);
    let dir = p / max(r, 1e-4);
    let t = time();
    let re = F.m.w;
    let lv = F.level * re;
    let offset = vec3<f32>(seeded(1.0), seeded(2.0), seeded(3.0)) * 40.0;
    let lobes = 0.9 + 1.3 * seeded(4.0);
    // 左右対称に、下から上へ低音 → 高音。
    let around = 1.0 - abs(atan2(dir.x, dir.y)) / PI;
    let tone = band(1.0 - around) * re;
    let n = max(i32(round(F.look.y)), 1);
    let base = 0.44 + 0.13 * lv.y + 0.012 * sin(t * 0.9);
    var light = vec3<f32>(0.0);
    for (var i = 0; i < n; i = i + 1) {
        let f = (f32(i) + 0.5) / f32(n);
        let big = noise(vec3<f32>(dir * lobes, t * 0.28 + f * 0.95) + offset) - 0.5;
        let fine = noise(vec3<f32>(dir * lobes * 2.9, t * 0.55 + f * 1.8) + offset.yzx) - 0.5;
        let edge = base + (f - 0.5) * 0.10
            + big * (0.20 + 0.42 * lv.z)
            + fine * (0.05 + 0.30 * lv.w)
            + tone * 0.13 * (1.0 - f);
        let v = r - edge;
        let d = abs(v);
        let w = 0.0032 + 0.0030 * f;
        // 急な斜面でも線の太さを揃える。
        let steep = length(vec2<f32>(dpdx(v), dpdy(v))) * 0.5 * min(F.view.x, F.view.y) * F.a.w;
        let dl = d / clamp(steep, 1.0, 3.0);
        let core = w * w / (dl * dl + w * w);
        let veil = exp(-d * mix(26.0, 13.0, clamp(F.look.z * 0.5, 0.0, 1.0))) * 0.17 * F.look.z;
        // 膜の内側だけ、うっすら満たす。
        let fill = 0.075 * smoothstep(edge + 0.01, edge - 0.10, r) * pow(clamp(r / edge, 0.0, 1.0), 3.0);
        let hue = f * 0.65 + 0.7 * big + 0.24 * dir.y + 0.17;
        light = light + tint(hue) * (core * 0.75 + veil + fill) * (0.62 + 0.55 * lv.x);
    }
    light = light * 7.0 / (f32(n) + 3.0) * 1.15;
    // 芯の光。
    let heart = exp(-r * r * 22.0) * (0.04 + 0.40 * lv.y);
    light = light + tint(0.5) * heart * F.look.z;
    return finish(light, pos.xy);
}
