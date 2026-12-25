// Flow: 流れるオーロラ。音量で明るくなり、中域でうねり、高域で細い筋が光る。色は音の高さで寄る。
@fragment
fn fs_main(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let raw = figure_pos(pos.xy);
    let half = F.view.xy / min(F.view.x, F.view.y);
    let t = time() * 0.16;
    let re = F.m.w;
    let lv = F.level * re;
    let s = vec3<f32>(seeded(1.0), seeded(2.0), seeded(3.0)) * 37.0;
    let lean = (seeded(4.0) - 0.5) * 1.5;
    let c = cos(lean);
    let k = sin(lean);
    let p = vec2<f32>(raw.x * c - raw.y * k, raw.x * k + raw.y * c) / F.a.w;
    // 場を場で歪める (2 回)。
    let q = vec2<f32>(fbm(vec3<f32>(p * 0.75, t) + s), fbm(vec3<f32>(p * 0.75 + 5.2, t * 1.1) + s.yzx)) - 0.5;
    let warp = 1.55 + 0.75 * lv.z;
    let w = p + warp * q;
    let r = vec2<f32>(fbm(vec3<f32>(w * 1.05, t * 1.3) + s.zxy), fbm(vec3<f32>(w * 1.05 + 9.1, t * 1.2) + s)) - 0.5;
    let v = p * vec2<f32>(0.85, 1.55) + 2.1 * r + q;
    // 帯: 流れに沿った太い光と、その中の細い筋。
    let body = fbm(vec3<f32>(v * 0.95, t * 0.9) + s.yxz);
    let fold = sin((v.y * 1.9 + body * 3.0) * F.look.y * 1.6 + r.x * 7.0);
    let silk = pow(0.5 + 0.5 * fold, 7.0);
    let thread = pow(0.5 + 0.5 * sin((v.y * 1.9 + body * 3.0) * F.look.y * 7.5 + r.y * 16.0), 14.0);
    let mass = smoothstep(0.27, 0.78, body);
    let energy = 0.26 + 0.75 * F.slow.x * re + 0.38 * lv.x;
    let light_amount = mass * energy * (0.34 * F.look.z + 1.25 * silk) + silk * thread * (0.10 + 0.95 * lv.w) * (0.3 + mass);
    let hue = 0.5 + 1.9 * q.x + 1.2 * r.y + 0.9 * (F.slow.y - 0.42);
    var light = tint(hue) * light_amount * 1.25;
    // 立ち上がりの波が、中心から帯をなぞって通り抜ける。
    for (var i = 0; i < min(i32(F.slow.z), 5); i = i + 1) {
        let o = F.onsets[i];
        if (o.x > 1.6) { continue; }
        let d = length(raw) - 1.7 * o.x;
        light = light * (1.0 + 0.55 * re * o.y * exp(-d * d * 16.0) * exp(-o.x * 1.6));
    }
    // 画面の端で切れて見えないように消す。
    let edge = abs(raw) / half;
    let fade = smoothstep(1.02, 0.55, edge.x) * smoothstep(1.02, 0.45, edge.y);
    return finish(light * fade, pos.xy);
}
