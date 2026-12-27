// 文字の縁取り用の「いちばん近い文字の画素」を jump flooding で求める (`text_outline.rs`)。

struct JumpUniform {
    step: i32,
};

@group(0) @binding(0) var glyph_tex: texture_2d<f32>;
@group(0) @binding(1) var seed_tex: texture_2d<u32>;
@group(0) @binding(2) var<uniform> u: JumpUniform;

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    let corner = vec2<f32>(f32((vid << 1u) & 2u), f32(vid & 2u));
    return vec4<f32>(corner * 2.0 - 1.0, 0.0, 1.0);
}

@fragment
fn fs_seed(@builtin(position) pos: vec4<f32>) -> @location(0) u32 {
    let p = vec2<u32>(pos.xy);
    let coverage = textureLoad(glyph_tex, p, 0).a;
    return select(0u, pack_seed(p, coverage), coverage > 0.0);
}

@fragment
fn fs_jump(@builtin(position) pos: vec4<f32>) -> @location(0) u32 {
    let p = vec2<i32>(pos.xy);
    let size = vec2<i32>(textureDimensions(seed_tex));
    var best = 0u;
    var best_d = 1.0e9;
    for (var i = 0; i < 9; i++) {
        let n = p + vec2<i32>(i % 3 - 1, i / 3 - 1) * u.step;
        if (any(n < vec2<i32>(0)) || any(n >= size)) {
            continue;
        }
        let seed = textureLoad(seed_tex, n, 0).x;
        let d = edge_distance(p, seed);
        if (d < best_d) {
            best_d = d;
            best = seed;
        }
    }
    return best;
}
