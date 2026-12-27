// 縁取りの「いちばん近い文字の画素」の詰め方と距離。`text_outline.wgsl` と `text_effect_composite.wgsl` の頭に繋ぐ。
// x 12 bit | y 12 bit | 文字の濃さ 8 bit。濃さ 0 (= 0) は「まだ見つかっていない」。

fn pack_seed(p: vec2<u32>, coverage: f32) -> u32 {
    return (p.x << 20u) | (p.y << 8u) | u32(round(coverage * 255.0));
}

/// 画素 `p` から文字の輪郭までの距離。途中の濃さの画素は、輪郭がその画素の中を通っているとみなして補正する
/// (縁の端が文字の輪郭と同じ滑らかさになる)。
fn edge_distance(p: vec2<i32>, seed: u32) -> f32 {
    let coverage = f32(seed & 0xffu) / 255.0;
    if (coverage == 0.0) {
        return 1.0e9;
    }
    let q = vec2<f32>(f32(seed >> 20u), f32((seed >> 8u) & 0xfffu));
    return distance(vec2<f32>(p), q) + 0.5 - coverage;
}
