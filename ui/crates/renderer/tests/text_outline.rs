//! 文字の縁取り (`GlyphArea::outline_width_px`) の形。

use daw_ui_renderer::{Color, GlyphArea, OffscreenRenderer, Scene};

const W: u32 = 260;
const H: u32 = 180;

fn render(width: f32, fill: Color, outline: Color) -> Option<Vec<[f32; 3]>> {
    render_with(fill, |a| {
        a.outline_color = outline;
        a.outline_width_px = width;
    })
}

/// 文字を黒地に描き、画素ごとの色 (linear) を返す。GPU が無ければ `None`。
fn render_with(fill: Color, edit: impl FnOnce(&mut GlyphArea)) -> Option<Vec<[f32; 3]>> {
    let mut r = match OffscreenRenderer::new(W, H) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("skip text outline GPU test: no adapter/device ({e})");
            return None;
        }
    };
    let mut scene = Scene::new();
    scene.clear_color = Color::BLACK.to_wgpu();
    let mut area = GlyphArea {
        text: "R4o".into(),
        left: 24.0,
        top: 20.0,
        font_size: 110.0,
        line_height: 132.0,
        color: fill,
        ..GlyphArea::default()
    };
    edit(&mut area);
    scene.push_text(area);
    let bytes = r.render_to_rgba(&scene).expect("render");
    let linear = |b: u8| {
        let c = f32::from(b) / 255.0;
        if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    };
    Some(bytes.as_chunks::<4>().0.iter().map(|p| [linear(p[0]), linear(p[1]), linear(p[2])]).collect())
}

/// 縁の外側の端は、文字の輪郭からどの向きにも同じ距離にある。総当たりで測った距離と突き合わせる。
#[test]
fn outline_follows_the_glyph_at_a_constant_distance() {
    for width in [1.0_f32, 3.0, 12.6] {
        let Some(px) = render(width, Color::rgb(0.0, 1.0, 0.0), Color::rgb(1.0, 0.0, 0.0)) else { return };
        let at = |x: i32, y: i32| px[(y * W.cast_signed() + x) as usize];
        let ink: Vec<(i32, i32, f32)> = (0..H.cast_signed())
            .flat_map(|y| (0..W.cast_signed()).map(move |x| (x, y)))
            .filter_map(|(x, y)| Some((x, y, at(x, y)[1])).filter(|i| i.2 > 0.0))
            .collect();
        assert!(ink.len() > 1000, "文字が描けていない");
        let mut worst = (0.0_f32, 0, 0);
        for y in 0..H.cast_signed() {
            for x in 0..W.cast_signed() {
                let d = ink
                    .iter()
                    .map(|&(ix, iy, a)| ((x - ix) as f32).hypot((y - iy) as f32) + 0.5 - a)
                    .fold(f32::MAX, f32::min);
                let want = (width + 0.5 - d).clamp(0.0, 1.0);
                let [outline, fill, _] = at(x, y);
                let off = (outline + fill - want).abs();
                if off > worst.0 {
                    worst = (off, x, y);
                }
            }
        }
        assert!(worst.0 < 0.06, "太さ {width}: {worst:?}");
    }
}

/// 文字と縁が同じ色なら、境目に継ぎ目 (暗い線) は見えない。
#[test]
fn no_seam_between_fill_and_outline() {
    let white = Color::rgb(1.0, 1.0, 1.0);
    let Some(px) = render(6.0, white, white) else { return };
    // 文字だけの位置は、色を分けて描いた方から取る。
    let split = render(6.0, Color::rgb(0.0, 1.0, 0.0), Color::rgb(1.0, 0.0, 0.0)).expect("2 回目も描ける");
    let text: Vec<f32> = px.iter().zip(&split).filter(|(_, s)| s[1] > 0.0).map(|(p, _)| p[0]).collect();
    assert!(text.len() > 1000, "文字が描けていない");
    let seam = text.into_iter().fold(1.0, f32::min);
    assert!(seam > 0.98, "境目の濃さ {seam}");
}

/// 縁も影も見えない文字は、効果の経路を通っても、そのまま描いた文字と同じ位置・同じ濃さになる (半透明でも)。
#[test]
fn text_without_visible_effects_matches_plain_text() {
    let half = Color::rgba(1.0, 1.0, 1.0, 0.5);
    let clear = Color::rgba(0.0, 0.0, 0.0, 0.0);
    // 影の濃さは 8 bit で見えないほど薄い。経路だけが変わる。
    let faint = Color::rgba(0.0, 0.0, 0.0, 1.0e-4);
    let Some(plain) = render_with(half, |_| {}) else { return };
    let effect = render_with(half, |a| {
        a.outline_color = clear;
        a.outline_width_px = 3.0;
        a.shadow_color = faint;
        a.shadow_offset_px = (2.0, 2.0);
    })
    .expect("2 回目も描ける");
    let worst = plain.iter().zip(&effect).map(|(a, b)| (a[0] - b[0]).abs()).fold(0.0, f32::max);
    assert!(plain.iter().any(|p| p[0] > 0.45), "文字が描けていない");
    assert!(worst < 0.02, "差 {worst}");
}
