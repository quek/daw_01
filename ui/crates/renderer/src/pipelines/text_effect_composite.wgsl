// M14 Phase 78 (daw_01 #049): text effect composite shader。
// shadow (blurred separable gaussian 済) + outline (輪郭からの距離) + fill (glyph α)
// を 1 fragment pass で合成。

struct CompositeUniform {
    /// (texture_size_px.x, texture_size_px.y, _pad, _pad)
    tex_size: vec4<f32>,
    /// (outline_width_px, 文字色の不透明度, _pad, _pad)
    outline: vec4<f32>,
    /// outline_color (rgba 0..1)
    outline_color: vec4<f32>,
    /// (shadow_offset_px.x, shadow_offset_px.y, _pad, _pad)
    shadow_offset: vec4<f32>,
    /// shadow_color (rgba 0..1)
    shadow_color: vec4<f32>,
};

@group(0) @binding(0) var glyph_tex: texture_2d<f32>;
@group(0) @binding(2) var shadow_tex: texture_2d<f32>;
@group(0) @binding(3) var shadow_sampler: sampler;
@group(0) @binding(4) var<uniform> u_comp: CompositeUniform;
/// いちばん近い文字の画素 (`text_outline.rs`)。
@group(0) @binding(5) var seed_tex: texture_2d<u32>;

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
};

// 共通: フルスクリーン quad (6 vertex triangle list)。
@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VsOut {
    var positions = array<vec2<f32>, 6>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 1.0, -1.0),
        vec2<f32>(-1.0,  1.0),
        vec2<f32>( 1.0, -1.0),
        vec2<f32>( 1.0,  1.0),
        vec2<f32>(-1.0,  1.0),
    );
    var out: VsOut;
    out.clip_pos = vec4<f32>(positions[vid], 0.0, 1.0);
    return out;
}

/// 縁の無い文字では seed_tex が 1x1 なので、範囲の外は「無し」。
fn seed_at(p: vec2<i32>) -> u32 {
    if (any(p >= vec2<i32>(textureDimensions(seed_tex)))) {
        return 0u;
    }
    return textureLoad(seed_tex, p, 0).x;
}

/// 影・縁・文字を重ねた画素 `p` の色 (乗算済み)。
fn layers(p: vec2<i32>) -> vec4<f32> {
    let glyph = textureLoad(glyph_tex, p, 0);
    let opacity = u_comp.outline.y;

    // shadow_tex は blur 済みの文字。uv を逆へずらして読むと、影が +offset へ動く。
    let shadow_uv = (vec2<f32>(p) + 0.5 - u_comp.shadow_offset.xy) / u_comp.tex_size.xy;
    var shadow_alpha = 0.0;
    if (all(shadow_uv >= vec2<f32>(0.0)) && all(shadow_uv <= vec2<f32>(1.0))) {
        shadow_alpha = textureSampleLevel(shadow_tex, shadow_sampler, shadow_uv, 0.0).a * u_comp.shadow_color.a * opacity;
    }

    // 縁は輪郭から `outline.x` px 以内の、文字の外側だけ (半透明の文字の裏には敷かない)。端は 1 画素で 0 へ落ちる。
    // 文字と縁は 1 画素を分け合うので、重ねずに足す (重ねると境目の画素が透けて継ぎ目が出る)。
    let covered = clamp(u_comp.outline.x + 0.5 - edge_distance(p, seed_at(p)), 0.0, 1.0);
    let outline_alpha = max(covered - glyph.a, 0.0) * u_comp.outline_color.a * opacity;

    let text = glyph * opacity + vec4<f32>(u_comp.outline_color.rgb, 1.0) * outline_alpha;
    return text + vec4<f32>(u_comp.shadow_color.rgb, 1.0) * shadow_alpha * (1.0 - text.a);
}

/// 出力は乗算前の色 (`TexturedQuad` の約束)。
@fragment
fn fs_composite(in: VsOut) -> @location(0) vec4<f32> {
    let p = vec2<i32>(in.clip_pos.xy);
    let color = layers(p);
    if (color.a > 0.0) {
        return vec4<f32>(color.rgb / color.a, color.a);
    }
    // 透明な画素の色も、端数の位置や回転で描くと補間で隣へにじむ。隣の画素の色を入れておく。
    var near = vec4<f32>(0.0);
    let size = vec2<i32>(u_comp.tex_size.xy);
    for (var i = 0; i < 9; i++) {
        let n = p + vec2<i32>(i % 3 - 1, i / 3 - 1);
        if (all(n >= vec2<i32>(0)) && all(n < size)) {
            near += layers(n);
        }
    }
    return vec4<f32>(near.rgb / max(near.a, 1.0e-6), 0.0);
}
