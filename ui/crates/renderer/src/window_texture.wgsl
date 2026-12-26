// 他プロセスの窓の絵を、UI の描画が使う straight alpha にして写す (window_texture.rs の module doc)。
// `src`・`vs_main`・乗算済みを割り戻す `fs_main` は、前に繋ぐ pipelines/unpremultiply.wgsl のもの。

@fragment
fn fs_opaque(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return vec4<f32>(textureLoad(src, vec2<i32>(pos.xy), 0).rgb, 1.0);
}

// 半分の大きさにする (2x2 の平均。透ける所の色が混ざらないよう、アルファで重みをつける)。
@fragment
fn fs_halve(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let at = vec2<i32>(pos.xy) * 2;
    var rgb = vec3<f32>(0.0);
    var a = 0.0;
    for (var i = 0; i < 4; i++) {
        let c = textureLoad(src, at + vec2<i32>(i & 1, i >> 1u), 0);
        rgb += c.rgb * c.a;
        a += c.a;
    }
    if (a <= 0.0) {
        return vec4<f32>(0.0);
    }
    return vec4<f32>(rgb / a, a * 0.25);
}
