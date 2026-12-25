// 光る線分を加算で重ねる (Radial / Particles / Lissajous / Chord)。線分は電子線のように「点の光を a から b まで
// 動かした積分」で描くので、端どうしをつないだ折れ線の継ぎ目が明るくならない。

struct StrokeOut {
    @builtin(position) pos: vec4<f32>,
    // 線分に沿った位置 / 線分からの距離
    @location(0) at: vec2<f32>,
    @location(1) @interpolate(flat) shape: vec4<f32>,
    @location(2) @interpolate(flat) rgb: vec3<f32>,
};

@vertex
fn vs_stroke(
    @builtin(vertex_index) vi: u32,
    @location(0) ends: vec4<f32>,
    @location(1) shape: vec3<f32>,
    @location(2) rgb: vec3<f32>,
) -> StrokeOut {
    let px = 2.0 / min(F.view.x, F.view.y);
    // 1 画素より細い線は、太さを保って暗くする (ちらつかない)。
    let sigma = max(shape.x, 0.62 * px);
    let dim = shape.x / sigma;
    let reach = max(3.0 * sigma, select(0.0, 2.6 * shape.y, shape.z > 0.0));
    let ab = ends.zw - ends.xy;
    let len = length(ab);
    var dir = vec2<f32>(1.0, 0.0);
    if (len > 1e-5) { dir = ab / len; }
    let corner = vec2<f32>(f32(vi & 1u), f32((vi >> 1u) & 1u));
    let at = vec2<f32>(mix(-reach, len + reach, corner.x), mix(-reach, reach, corner.y));
    let p = ends.xy + dir * at.x + vec2<f32>(-dir.y, dir.x) * at.y;
    let ndc = p * min(F.view.x, F.view.y) / F.view.xy;
    var out: StrokeOut;
    out.pos = vec4<f32>(ndc.x, -ndc.y, 0.0, 1.0);
    out.at = at;
    out.shape = vec4<f32>(sigma, shape.y, shape.z, len);
    out.rgb = rgb * dim;
    return out;
}

fn erf(x: f32) -> f32 {
    let a = abs(x);
    let q = 1.0 + a * (0.278393 + a * (0.230389 + a * (0.000972 + a * 0.078108)));
    let q2 = q * q;
    return sign(x) * (1.0 - 1.0 / (q2 * q2));
}

fn beam(at: vec2<f32>, len: f32, sigma: f32) -> f32 {
    let across = exp(-at.y * at.y / (2.0 * sigma * sigma));
    if (len <= 1e-5) {
        return across * exp(-at.x * at.x / (2.0 * sigma * sigma));
    }
    let k = 1.0 / (1.41421356 * sigma);
    return across * 0.5 * (erf(at.x * k) - erf((at.x - len) * k));
}

@fragment
fn fs_stroke(in: StrokeOut) -> @location(0) vec4<f32> {
    // にじみは四角形の端で切れて見えないよう、端で 0 にする。
    let reach = 2.6 * in.shape.y;
    let out_x = select(0.0, in.at.x, in.shape.w <= 1e-5);
    let edge = max(1.0 - (in.at.y * in.at.y + out_x * out_x) / (reach * reach), 0.0);
    let light = beam(in.at, in.shape.w, in.shape.x) + in.shape.z * edge * edge * beam(in.at, in.shape.w, in.shape.y);
    return vec4<f32>(in.rgb * light, 1.0);
}

@group(0) @binding(1) var hdr: texture_2d<f32>;

@fragment
fn fs_resolve(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return finish(textureLoad(hdr, vec2<i32>(pos.xy), 0).rgb, pos.xy);
}
