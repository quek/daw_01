//! S4c Phase B-E: piano_roll widget の描画 helper 群 (heavy/cached 内の背景・note・
//! 歌詞・selection overlay・drag preview・鍵盤ラベル)。下段レーン (ベロシティ / 発音確率) は `lane.rs`。
//! `HeavyCtx` は `<M: ?Sized>` 汎用のまま (描画は Model 型に依存しない = arrangement と同idiom)。
//! 型・pure helper は `use super::*` で親から継承する。

#![allow(clippy::too_many_arguments)]

use super::*;
use daw_ui_core::widgets::heavy::HeavyCtx;

use common::scale::{pitch_class_name_spelled, pitch_name};

use crate::theme::Palette;

/// ノートの上に描く標識 (歌詞 / 発音確率の印 / コード適合の標識 / 輪郭) のインク。標識はすべてこの 1 つの規則で
/// 色を決める (SSoT。可変背景の上の標識、daw_gui/CLAUDE.md)。`selected` は選択の塗りが上に重なった後に描くか。
///
/// ノートの見えている色が 1 色に決まらないので、取りうる色を全部数えて `ink_for_all` に渡す: ミュートのノートは
/// 塗りが半透明 (`muted_dim_fill`) で、下の行の帯 (黒鍵行 / スケールの帯) とコードのガイドの帯 (拍で変わる) が
/// 透ける ([`row_backdrops`])。`ink_for` は alpha を見ないので、合成せずに渡すと濃い元色で明暗を選んで沈み、
/// 白鍵行の地 1 色で近似すると黒鍵行 / ガイドの帯で 3:1 を割る (2.9:1)。不透明な塗りでは全部同じ色になる。
#[must_use]
pub(super) fn note_ink(
    p: &Palette,
    style: &PianoRollStyle,
    note: &Note,
    selected: bool,
    scale: Option<PianoRollScale>,
) -> Color {
    // 選択の塗りが乗るのは鳴る所だけ ([`draw_selection_overlay`])。
    let fill = if selected && note.sounding.is_some() { style.note_selected_fill } else { note_fill_color(note, style.velocity_ramp, style.bg) };
    ink_over(p, style, fill, note.pitch, scale)
}

/// 高さ `pitch` の行に置いた塗り `fill` の上のインク ([`note_ink`] の規則)。
pub(super) fn ink_over(p: &Palette, style: &PianoRollStyle, fill: Color, pitch: u8, scale: Option<PianoRollScale>) -> Color {
    p.ink_for_all(&row_backdrops(style, scale, pitch).map(|under| daw_ui_core::color::composite_over(fill, under)))
}

/// `pitch` の音が置かれる場所の地として取りうる見えている色 (行の帯 [`row_backdrop`] と、その上にコードのガイドの
/// 帯 (構成音 / ルート、拍で変わる) が乗った色)。Fold でスケール外の音は上下の in-scale 行にまたがって描かれる
/// (`RowGeometry::pitch_to_y_and_h`) ので、両方の行を数える。それ以外は同じ行を 2 回数える (結果は変わらない)。
#[must_use]
pub(super) fn row_backdrops(style: &PianoRollStyle, scale: Option<PianoRollScale>, pitch: u8) -> [Color; 6] {
    let (upper, lower) = match scale {
        Some(sc) if sc.mode == PianoRollScaleMode::Fold && !sc.is_in_scale(pitch) => (
            (pitch.saturating_add(1)..=127).find(|&q| sc.is_in_scale(q)).unwrap_or(pitch),
            (0..pitch).rev().find(|&q| sc.is_in_scale(q)).unwrap_or(pitch),
        ),
        _ => (pitch, pitch),
    };
    let with_guide = |row: Color| {
        let over = daw_ui_core::color::composite_over;
        [row, over(style.guide_tone_fill, row), over(style.guide_root_fill, row)]
    };
    let [a, b, c] = with_guide(row_backdrop(style, scale, upper));
    let [d, e, f] = with_guide(row_backdrop(style, scale, lower));
    [a, b, c, d, e, f]
}

/// note の最終 fill を決める (color/dim/lock/mute を統合)。`draw_notes` と
/// [`note_ink`] が共有して描画一致を保証する。`bg` は dim の寄せ先 (grid 背景)。
#[must_use]
pub(super) fn note_fill_color(note: &Note, velocity_ramp: VelocityRamp, bg: Color) -> Color {
    let base = match note.style.color {
        Some(c) => shade_by_velocity(c, note.velocity),
        None => velocity_ramp.fill(note.velocity),
    };
    let base = dim_toward(base, bg, sink_of(note));
    if note.muted {
        daw_ui_core::widgets::muted_dim_fill(base)
    } else {
        base
    }
}

/// ノートの色を地へ寄せる量。ロック (参照専用) は非対象のトラックより強く、鳴らない所 (窓の外に隠れたノート・クリップの
/// 終わりを越えた尻) はどちらの中でも見分けられるように。
pub(super) fn sink_of(note: &Note) -> f32 {
    match (note.style.locked, note.sounding.is_none()) {
        (true, true) => 0.85,
        (true, false) => 0.72,
        (false, true) => 0.62,
        (false, false) if note.style.dimmed => 0.48,
        (false, false) => 0.0,
    }
}

/// `r` のグリッドに入る部分。無ければ `None`。
pub(super) fn clip_to(r: Rect, grid: Rect) -> Option<Rect> {
    let x0 = r.x.max(grid.x);
    let x1 = (r.x + r.w).min(grid.x + grid.w);
    let y0 = r.y.max(grid.y);
    let y1 = (r.y + r.h).min(grid.y + grid.h);
    (x1 > x0 && y1 > y0).then_some(Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 })
}

/// ノートの、薄い尻を除いた所のグリッドに入る部分。
pub(super) fn main_rect(note: &Note, view: PianoRollView, grid: Rect) -> Option<Rect> {
    clip_to(note_geometry_to_rect(note.start_beat, note.main_len(), note.pitch, view, grid), grid)
}

/// ノートの薄い尻 (クリップの終わりを越えて鳴らない所) のグリッドに入る部分。
fn tail_rect((start, len, pitch): (f64, f64, u8), sounding: Option<f64>, view: PianoRollView, grid: Rect) -> Option<Rect> {
    let sounding = sounding.filter(|s| *s < len - common::model::BEAT_EPS)?;
    clip_to(note_geometry_to_rect(start + sounding, len - sounding, pitch, view, grid), grid)
}

/// note rect を生成 (角丸 + radius 指定)。
pub(super) fn note_rect_command(rect: Rect, fill: Color, radius_px: f32) -> RectCommand {
    RectCommand {
        rect,
        fill,
        border: Color::TRANSPARENT,
        border_width: 0.0,
        radius: [radius_px; 4],
        clip_rect: None,
    }
}

// ============================================================
// Internal drawing helpers
// ============================================================

/// M14 Phase 117 (daw_01 #093): 鍵盤オクターブラベルの色を、 その行の **実効背景** から決める。
/// `key_fill` (白鍵 / 黒鍵 fill) の上に `overlay` (root_row_overlay / out overlay、 無ければ `None`) を
/// alpha 合成した「実際に目に入る色」 を [`Palette::ink_for`] に渡し、 明背景なら暗インク・暗背景なら
/// 明インクを得る。 鍵盤 fill は白鍵 / 黒鍵 / scale overlay で **可変** なので、 ここは `p.text` では
/// なく極性固定インク (r.md #48)。 `label_auto_contrast == false` なら `fallback` をそのまま返す。
pub(super) fn keyboard_label_color(
    p: &Palette,
    style: &PianoRollStyle,
    key_fill: Color,
    overlay: Option<Color>,
    fallback: Color,
) -> Color {
    if !style.label_auto_contrast {
        return fallback;
    }
    let bg = match overlay {
        Some(ov) => daw_ui_core::color::composite_over(ov, key_fill),
        None => key_fill,
    };
    p.ink_for(bg)
}

/// r.md #73: **歌詞はノートの塗りの上に乗る標識**なので、色は塗りから決める ([`note_ink`])。
///
/// ノートの塗りは `note_fill_color` = ユーザー着色 × ベロシティ × dim / lock で、
/// locked は背景側へ 0.72 寄せるので暗くなる。 固定の暗インク (旧 `style.lyric_color`
/// = `ink_on_bright`) だと暗いノートの上で歌詞が読めない。 VOICEVOX 歌唱がこの
/// プロジェクトの中心機能なので、ここが沈むと実害が大きい
/// (memory `feedback_ui_indicator_contrast_on_variable_bg`)。
///
/// 鍵盤ラベルと同じ `label_auto_contrast` で opt-out できる (どちらも「ラベルは
/// 下地に追従する」という 1 つの規則)。 opt-out 時は従来の固定色。
#[must_use]
pub(super) fn lyric_color_for(
    p: &Palette,
    style: &PianoRollStyle,
    note: &Note,
    selected: bool,
    scale: Option<PianoRollScale>,
) -> Color {
    if !style.label_auto_contrast {
        return style.lyric_color;
    }
    note_ink(p, style, note, selected, scale)
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::too_many_lines)]
pub(super) fn draw_grid_background<M: ?Sized + 'static>(
    hctx: &mut HeavyCtx<'_, '_, M>,
    grid: Rect,
    kbd: Rect,
    view: PianoRollView,
    style: &PianoRollStyle,
    key_names: Option<&KeyNames>,
) {
    // 鍵盤ラベルの極性判定に使う (戻りは host の `'a` 借用なので push_rect と衝突しない)。
    let p = hctx.palette();

    // (a) 主領域背景
    hctx.push_rect(RectCommand {
        rect: grid,
        fill: style.bg,
        border: Color::TRANSPARENT,
        border_width: 0.0,
        radius: [0.0; 4],
        clip_rect: None,
    });

    let geom = RowGeometry::compute(view, grid);
    let scale = view.scale;
    let root_pc_opt = geom.root_pc();

    // Per-row 背景 (黒鍵 overlay + scale overlay 3rd pass、規則は `row_overlays`)。 mode で行の並べ方が変わる:
    // Fold は in-scale 行のみの等高 row_h、 Linear (None / Highlight) は 12 行 1 octave。
    let row_ys: Vec<(u8, f32)> = if geom.fold {
        geom.fold_rows.iter().enumerate().map(|(idx, &pitch)| (pitch, grid.y + idx as f32 * geom.row_h)).collect()
    } else {
        let pitch_top_int = view.pitch_top.floor() as i32;
        let pitch_visible_int = view.pitch_visible.ceil() as i32;
        (0..=pitch_visible_int)
            .map(|i| pitch_top_int - i)
            .filter(|p| (0..=127).contains(p))
            .map(|p| (p as u8, grid.y + (view.pitch_top - p as f32) * geom.row_h))
            .collect()
    };
    for (pitch, y) in row_ys {
        for band in row_overlays(style, scale, pitch).into_iter().flatten() {
            hctx.push_rect(RectCommand {
                rect: Rect { x: grid.x, y, w: grid.w, h: geom.row_h },
                fill: band,
                border: Color::TRANSPARENT,
                border_width: 0.0,
                radius: [0.0; 4],
                clip_rect: None,
            });
        }
    }

    // (c) 拍縦線 (1 拍ごと細線、bar 縦線) — M13 Phase 55 で library `Ui::bar_beat_grid` に統合。
    // この関数の caller (piano_roll cached layer) で `hctx.bar_beat_grid` を呼ぶ。

    // (d) keyboard widget (左端、kbd.w > 0 のみ)
    //
    // 以下の鍵盤描画はすべて `clip_rect: Some(kbd)` で鍵盤矩形に閉じる。 Linear
    // 分岐は `0..=ceil(pitch_visible)` を回すので最終行の rect が必ず kbd 下端を
    // 1 行分 (row_h = zoom_y、 最大 40px) はみ出し、 その下の「鍵盤の真下 ×
    // velocity レーンの左」 = どの pass も塗らないガターに白鍵 / 黒鍵の帯と
    // C ラベルが残っていた。
    if kbd.w == 0.0 {
        return;
    }
    // 背景
    hctx.push_rect(RectCommand {
        rect: kbd,
        fill: style.keyboard_bg,
        border: Color::TRANSPARENT,
        border_width: 0.0,
        radius: [0.0; 4],
        clip_rect: Some(kbd),
    });

    if geom.fold {
        // Fold: in-scale 行のみ、 全行にラベル
        for (idx, &pitch) in geom.fold_rows.iter().enumerate() {
            let y = grid.y + idx as f32 * geom.row_h;
            let key_rect = Rect {
                x: kbd.x,
                y,
                w: (kbd.w - 1.0).max(0.0),
                h: (geom.row_h - 1.0).max(0.0),
            };
            let fill =
                if is_black_key(pitch) { style.black_key } else { style.white_key };
            hctx.push_rect(RectCommand {
                rect: key_rect,
                fill,
                border: Color::TRANSPARENT,
                border_width: 0.0,
                radius: [0.0; 4],
                clip_rect: Some(kbd),
            });
            // root row overlay
            if Some(pitch % 12) == root_pc_opt {
                hctx.push_rect(RectCommand {
                    rect: key_rect,
                    fill: style.root_row_overlay,
                    border: Color::TRANSPARENT,
                    border_width: 0.0,
                    radius: [0.0; 4],
                    clip_rect: Some(kbd),
                });
            }
            // Label: 全 in-scale 行に
            if geom.row_h >= 8.0 {
                let pc = pitch % 12;
                let prefer_flats = scale.is_some_and(|s| s.prefer_flats);
                let is_root = Some(pc) == root_pc_opt;
                let (text, fallback) = if is_root {
                    (pitch_name(pitch, prefer_flats), style.root_label_fg)
                } else {
                    (pitch_class_name_spelled(pc, prefer_flats).to_string(), style.in_scale_label_fg)
                };
                // M14 Phase 117 (daw_01 #093): root 行は root_row_overlay 重畳、 in-scale 行は key fill のみ。
                // 実効背景の輝度で dark/light を選ぶ (白鍵 in-scale 行で明文字が潰れる旧 symptom も解消)。
                let overlay = if is_root { Some(style.root_row_overlay) } else { None };
                let color = keyboard_label_color(p, style, fill, overlay, fallback);
                hctx.push_text(GlyphArea {
                    text: text.into(),
                    left: kbd.x + 4.0,
                    top: y,
                    font_size: style.c_label_font_px,
                    line_height: style.c_label_font_px * 1.2,
                    color,
                    clip_rect: Some(kbd),
                    ..GlyphArea::default()
                });
            }
            // r.md #138: 音源が申告する名前 (root 行は上と同じ overlay 込みの背景でコントラストを取る)。
            if geom.row_h >= 8.0
                && let Some(name) = key_names.and_then(|k| k.get(pitch))
            {
                let overlay = (Some(pitch % 12) == root_pc_opt).then_some(style.root_row_overlay);
                draw_key_name(hctx, p, style, kbd, y, name, fill, overlay);
            }
        }
    } else {
        // Linear (None / Highlight)
        let pitch_top_int = view.pitch_top.floor() as i32;
        let pitch_visible_int = view.pitch_visible.ceil() as i32;
        for i in 0..=pitch_visible_int {
            let pitch_i = pitch_top_int - i;
            if !(0..=127).contains(&pitch_i) {
                continue;
            }
            let pitch = pitch_i as u8;
            let y = grid.y + (view.pitch_top - pitch_i as f32) * geom.row_h;
            let key_rect = Rect {
                x: kbd.x,
                y,
                w: (kbd.w - 1.0).max(0.0),
                h: (geom.row_h - 1.0).max(0.0),
            };
            let fill =
                if is_black_key(pitch) { style.black_key } else { style.white_key };
            hctx.push_rect(RectCommand {
                rect: key_rect,
                fill,
                border: Color::TRANSPARENT,
                border_width: 0.0,
                radius: [0.0; 4],
                clip_rect: Some(kbd),
            });
            // scale overlay (Highlight)
            if let Some(sc) = scale {
                let pc = pitch % 12;
                if pc == sc.root % 12 {
                    hctx.push_rect(RectCommand {
                        rect: key_rect,
                        fill: style.root_row_overlay,
                        border: Color::TRANSPARENT,
                        border_width: 0.0,
                        radius: [0.0; 4],
                        clip_rect: Some(kbd),
                    });
                } else if !sc.is_in_scale(pitch) {
                    hctx.push_rect(RectCommand {
                        rect: key_rect,
                        fill: style.out_of_scale_row_overlay,
                        border: Color::TRANSPARENT,
                        border_width: 0.0,
                        radius: [0.0; 4],
                        clip_rect: Some(kbd),
                    });
                }
            }
            // r.md #138: 音源が申告する名前 (上の scale overlay と同じ実効背景でコントラストを取る)。
            if geom.row_h >= 8.0
                && let Some(name) = key_names.and_then(|k| k.get(pitch))
            {
                let overlay = highlight_overlay(style, scale, pitch);
                draw_key_name(hctx, p, style, kbd, y, name, fill, overlay);
            }
            // Label
            if geom.row_h >= 8.0 {
                if let Some(root_pc) = root_pc_opt {
                    // Highlight mode: root pitch class のオクターブだけ label
                    if pitch % 12 == root_pc {
                        // M14 Phase 117 (daw_01 #093): Highlight mode の root 行は常に root_row_overlay
                        // 重畳 (warm cream)。 その実効背景で auto-contrast → warm-on-warm 潰れを解消。
                        let color = keyboard_label_color(
                            p,
                            style,
                            fill,
                            Some(style.root_row_overlay),
                            style.root_label_fg,
                        );
                        hctx.push_text(GlyphArea {
                            text: pitch_name(pitch, scale.is_some_and(|s| s.prefer_flats)).into(),
                            left: kbd.x + 4.0,
                            top: y,
                            font_size: style.c_label_font_px,
                            line_height: style.c_label_font_px * 1.2,
                            color,
                            clip_rect: Some(kbd),
                            ..GlyphArea::default()
                        });
                    }
                } else if pitch.is_multiple_of(12) {
                    // 旧挙動: C オクターブだけ
                    // M14 Phase 117 (daw_01 #093): scale=None の C 行は overlay 無し (key fill のみ)。
                    // C は白鍵なので auto-contrast で暗文字が選ばれ、 旧 `c_label_color` (dark) と整合。
                    let color = keyboard_label_color(p, style, fill, None, style.c_label_color);
                    hctx.push_text(GlyphArea {
                        text: pitch_name(pitch, false).into(),
                        left: kbd.x + 4.0,
                        top: y,
                        font_size: style.c_label_font_px,
                        line_height: style.c_label_font_px * 1.2,
                        color,
                        clip_rect: Some(kbd),
                        ..GlyphArea::default()
                    });
                }
            }
        }
    }
}

/// pitch 行に重ねる帯 `[黒鍵, スケール]` ([`draw_grid_background`] の行の塗りと [`row_backdrop`] の SSoT)。
/// Fold は in-scale 行だけなのでスケールの帯はルート行だけ、Linear は [`highlight_overlay`]。
fn row_overlays(style: &PianoRollStyle, scale: Option<PianoRollScale>, pitch: u8) -> [Option<Color>; 2] {
    let black = is_black_key(pitch).then_some(style.black_row_overlay);
    let band = match scale {
        Some(sc) if sc.mode == PianoRollScaleMode::Fold => (pitch % 12 == sc.root % 12).then_some(style.root_row_overlay),
        _ => highlight_overlay(style, scale, pitch),
    };
    [black, band]
}

/// pitch 行の背景の見えている色 (grid の `bg` に [`row_overlays`] を重ねた色)。コードのガイドの薄い帯 (`harmony`、
/// 拍で変わる) は含まない。
fn row_backdrop(style: &PianoRollStyle, scale: Option<PianoRollScale>, pitch: u8) -> Color {
    row_overlays(style, scale, pitch)
        .into_iter()
        .flatten()
        .fold(style.bg, |under, band| daw_ui_core::color::composite_over(band, under))
}

/// Linear (None / Highlight) で鍵に重なる scale overlay (上の鍵の塗りと同じ規則)。
fn highlight_overlay(style: &PianoRollStyle, scale: Option<PianoRollScale>, pitch: u8) -> Option<Color> {
    let sc = scale?;
    if pitch % 12 == sc.root % 12 {
        Some(style.root_row_overlay)
    } else if !sc.is_in_scale(pitch) {
        Some(style.out_of_scale_row_overlay)
    } else {
        None
    }
}

/// r.md #138: 音源が申告する鍵盤の名前を、鍵盤の名前の列 (左の C / root ラベルの右) に描く。
/// 色は鍵の実効背景 (`key_fill` に `overlay` を重ねたもの) から `keyboard_label_color` で
/// 決めるので、白鍵・黒鍵・scale overlay のどれの上でも読める。鍵盤の右端で切る。
#[allow(clippy::too_many_arguments)]
fn draw_key_name<M: ?Sized + 'static>(
    hctx: &mut HeavyCtx<'_, '_, M>,
    p: &Palette,
    style: &PianoRollStyle,
    kbd: Rect,
    y: f32,
    name: &str,
    key_fill: Color,
    overlay: Option<Color>,
) {
    let color = keyboard_label_color(p, style, key_fill, overlay, style.c_label_color);
    hctx.push_text(GlyphArea {
        text: name.to_string().into(),
        left: kbd.x + super::key_names::NAME_COLUMN_X,
        top: y,
        font_size: style.c_label_font_px,
        line_height: style.c_label_font_px * 1.2,
        color,
        clip_rect: Some(Rect { x: kbd.x, y: kbd.y, w: (kbd.w - 1.0).max(0.0), h: kbd.h }),
        ..GlyphArea::default()
    });
}

/// ノートの本体 1 枚。
fn push_body<M: ?Sized + 'static>(hctx: &mut HeavyCtx<'_, '_, M>, note: &Note, r: Rect, view: PianoRollView, style: &PianoRollStyle) {
    // クリップ色 (色 None なら velocity 色) → dim / lock / 鳴らない所の沈め → mute 沈め。
    let fill = note_fill_color(note, style.velocity_ramp, style.bg);
    // 輪郭は塗りに対して読めるインク (`note_ink`) を薄めたもの。 隣接 / 分割した音の継ぎ目を
    // 塗りの中の線として残す (輪郭が無いと同色の 2 音が 1 本に見える)。
    let mut cmd = note_rect_command(r, fill, style.note_border_radius_px);
    if style.note_outline_w > 0.0 {
        cmd.border = note_ink(hctx.palette(), style, note, false, view.scale).with_alpha(style.note_outline_alpha);
        cmd.border_width = style.note_outline_w;
    }
    hctx.push_rect(cmd);
    if note.muted {
        daw_ui_core::widgets::push_muted_hatch(
            hctx,
            r,
            r,
            style.note_muted_hatch_color,
            style.note_muted_hatch_spacing_px,
            style.note_muted_hatch_width_px,
        );
    }
}

/// 鳴らない所 (隠れたノートと尻) を描く。同じ高さに薄いノート `faint` があれば、そこは空けておく: 実際に鳴るのはそちら。
pub(super) fn draw_silent<M: ?Sized + 'static>(
    hctx: &mut HeavyCtx<'_, '_, M>,
    visible: &[Note],
    faint: &[Note],
    view: PianoRollView,
    grid: Rect,
    style: &PianoRollStyle,
) {
    for note in visible {
        let (from, end) = (note.start_beat + note.sounding.unwrap_or(0.0), note.start_beat + note.len_beats);
        if end - from <= common::model::BEAT_EPS {
            continue;
        }
        let silent = Note { sounding: None, ..note.clone() };
        for (start, end) in uncovered((from, end), note.pitch, faint) {
            if let Some(r) = clip_to(note_geometry_to_rect(start, end - start, note.pitch, view, grid), grid) {
                push_body(hctx, &silent, r, view, style);
            }
        }
    }
}

/// 区間から、高さ `pitch` の `notes` (`start_beat` 昇順) がある所を除いた残り。
fn uncovered((mut at, end): (f64, f64), pitch: u8, notes: &[Note]) -> Vec<(f64, f64)> {
    let mut out = Vec::new();
    for n in notes.iter().take_while(|n| n.start_beat < end).filter(|n| n.pitch == pitch) {
        if n.start_beat > at {
            out.push((at, n.start_beat));
        }
        at = at.max(n.start_beat + n.main_len());
    }
    if at < end {
        out.push((at, end));
    }
    out
}

/// ずれて鳴るノートの、実際に鳴る所のグリッドに入る部分 (早く鳴るなら、書いた始まりの左へ出る)。
fn played_rect(note: &Note, view: PianoRollView, grid: Rect) -> Option<Rect> {
    clip_to(note_geometry_to_rect(note.start_beat + note.onset, note.main_len() - note.onset, note.pitch, view, grid), grid)
}

/// note rect (塗り = クリップ色) の、鳴る所。鳴らない所は [`draw_silent`]。遅れて鳴るノートは、鳴り始めるまでを薄く描く。
pub(super) fn draw_notes<M: ?Sized + 'static>(
    hctx: &mut HeavyCtx<'_, '_, M>,
    visible: &[Note],
    view: PianoRollView,
    grid: Rect,
    style: &PianoRollStyle,
) {
    for note in visible.iter().filter(|n| n.sounding.is_some()) {
        if note.onset > 0.0
            && let Some(r) = main_rect(note, view, grid)
        {
            push_body(hctx, &Note { sounding: None, ..note.clone() }, r, view, style);
        }
        if let Some(r) = played_rect(note, view, grid) {
            push_body(hctx, note, r, view, style);
        }
    }
}

/// (M14 Phase 59) note 上に歌詞を描画する独立 pass。 selection overlay / drag preview の
/// **後** に呼んで lyric を最前面に置く (旧設計では cached 内 draw_notes 内で描いていたため
/// selection の黄色 fill に覆われていた、 daw_01 #017 動作確認で発覚)。
///
/// font_size は note rect の高さに連動 (`note_h * 0.7` を `lyric_font_px_max` で cap)。
/// 縦方向中央寄せで note 内に収める。
pub(super) fn draw_lyrics<M: ?Sized + 'static>(
    hctx: &mut HeavyCtx<'_, '_, M>,
    visible: &[Note],
    view: PianoRollView,
    grid: Rect,
    style: &PianoRollStyle,
    selected: &std::collections::HashSet<NoteKey>,
) {
    // r.md #73: 歌詞の色は 1 音ごとに **その音の塗り** から決めるので palette が要る。
    // `HeavyCtx::palette` は host 寿命の参照なので、以降 `hctx` を可変で使っても衝突しない。
    let p = hctx.palette();
    let lyric_font_px_max = style.lyric_font_px;
    for note in visible {
        let Some(lyric) = note.lyric.as_ref() else {
            continue;
        };
        let Some(clipped) = main_rect(note, view, grid) else { continue };
        // note 高さに比例した font (cap = lyric_font_px_max)、 最低 7px 以上で描画。
        // caller が lyric_font_px < 7.0 を style に設定した場合、 floor を cap まで下げて
        // `f32::clamp(min > max)` の panic を防ぐ (cap が勝つ動作)。
        let floor = 7.0_f32.min(lyric_font_px_max);
        let font_size = (clipped.h * 0.75).clamp(floor, lyric_font_px_max);
        if clipped.h < font_size + 1.0 || clipped.w < font_size {
            continue;
        }
        // 縦方向中央寄せ: top = clipped.y + (clipped.h - font_size) / 2
        let top = clipped.y + ((clipped.h - font_size) * 0.5).max(0.0);
        hctx.push_text(GlyphArea {
            text: lyric.clone(),
            left: clipped.x + 2.0,
            top,
            font_size,
            line_height: font_size * 1.1,
            color: lyric_color_for(p, style, note, selected.contains(&note.id), view.scale),
            clip_rect: Some(clipped),
            ..GlyphArea::default()
        });
    }
}

/// selected note に黄色ハイライト + 白枠 overlay を描画 (cached の外、毎フレーム)。
pub(super) fn draw_selection_overlay<M: ?Sized + 'static>(
    hctx: &mut HeavyCtx<'_, '_, M>,
    visible: &[Note],
    selected_set: &HashSet<NoteKey>,
    view: PianoRollView,
    grid: Rect,
    style: &PianoRollStyle,
) {
    // 塗りを全部 → 枠を全部、 の 2 pass。 1 pass だと隣り合う選択ノート (分割直後の両半分など)
    // の後ろ側の塗りが前の枠を覆って 1 本の黄色い塊に見える。 枠を後から重ねれば継ぎ目に
    // 両方の枠が残り、 「2 本」 と分かる。
    let pad = style.note_selected_pad_px;
    let rect_of = |note: &Note, start: f64, len: f64| {
        let r = note_geometry_to_rect(start, len, note.pitch, view, grid);
        Rect { x: r.x - pad, y: r.y - pad, w: r.w + pad * 2.0, h: r.h + pad * 2.0 }
    };
    // grid で clip する — 他 pass (draw_notes / drag preview / lyrics) は全て clamp/clip 済みで、
    // ここだけ無 clip だと視界端の選択 note のハイライトが keyboard / ruler / velocity lane に
    // はみ出す (review)。
    // 塗るのは鳴る所だけ。遅れて鳴るノートの鳴り始めるまでと、隠れたノートと尻は、選んでいても枠だけにして、鳴らないことが分かるようにする。
    for (note, len) in visible.iter().filter(|n| selected_set.contains(&n.id)).filter_map(|n| Some((n, n.sounding?))) {
        hctx.push_rect(RectCommand {
            rect: rect_of(note, note.start_beat + note.onset, len - note.onset),
            fill: style.note_selected_fill,
            border: Color::TRANSPARENT,
            border_width: 0.0,
            radius: [3.0; 4],
            clip_rect: Some(grid),
        });
    }
    for note in visible.iter().filter(|n| selected_set.contains(&n.id)) {
        hctx.push_rect(RectCommand {
            rect: rect_of(note, note.start_beat, note.len_beats),
            fill: Color::TRANSPARENT,
            border: style.note_selected_border,
            border_width: style.note_selected_border_w,
            radius: [3.0; 4],
            clip_rect: Some(grid),
        });
    }
}

/// 掴んでいる / 描いているノート 1 つを、置いた後の姿 (始まり・長さ・高さと、鳴る長さ、発音確率の印) で描く。色は
/// [`held_plan::HeldNotes::colors`]。下のノートの上に重なるので、印もここで塗りの上に描き直す。
pub(super) fn draw_placed_note<M: ?Sized + 'static>(
    hctx: &mut HeavyCtx<'_, '_, M>,
    note: &Note,
    view: PianoRollView,
    grid: Rect,
    style: &PianoRollStyle,
    (fill, border): (Color, Color),
) {
    let (start, len, pitch) = note.place();
    if let Some(r) = tail_rect(note.place(), note.sounding, view, grid) {
        hctx.push_rect(note_rect_command(r, fill.with_alpha(0.35), style.note_border_radius_px));
    }
    // 窓の外に隠れたまま動かすノートは、枠だけ。
    if let Some(r) = main_rect(note, view, grid).filter(|_| note.sounding.is_some()) {
        hctx.push_rect(note_rect_command(r, fill, style.note_border_radius_px));
    }
    if let Some(r) = clip_to(note_geometry_to_rect(start, len, pitch, view, grid), grid) {
        let mut cmd = note_rect_command(r, Color::TRANSPARENT, style.note_border_radius_px);
        (cmd.border, cmd.border_width) = (border, style.note_selected_border_w);
        hctx.push_rect(cmd);
    }
    if lane::has_probability_mark(note) {
        let under = if note.sounding.is_some() { fill } else { Color::TRANSPARENT };
        lane::draw_probability_mark(hctx, note, ink_over(hctx.palette(), style, under, pitch, view.scale), view, grid);
    }
}

/// **時間範囲の帯**をピアノロールに描く (`docs/plan_range_selection.md` §4)。
///
/// アレンジャーと同じ見た目 — 半透明の明色で塗り、左右端に縦線。 ただし「レーン」 は
/// **鍵盤の行** (Live の "key track") なので、範囲に入っている鍵盤の行だけを塗る。
/// ノートより手前に重ねるので、範囲がノートを部分的に覆っているときも境目が見える。
pub(super) fn draw_time_range_overlay<M: ?Sized + 'static>(
    hctx: &mut HeavyCtx<'_, '_, M>,
    grid: Rect,
    view: PianoRollView,
    range: (f64, f64),
    pitches: &[u8],
    style: &PianoRollStyle,
) {
    if pitches.is_empty() {
        return;
    }
    let beat_to_px = f64::from(grid.w) / view.len_beats.max(1e-6);
    let x0 = (grid.x + ((range.0 - view.start_beat) * beat_to_px) as f32).max(grid.x);
    let x1 = (grid.x + ((range.1 - view.start_beat) * beat_to_px) as f32).min(grid.x + grid.w);
    if x1 <= x0 {
        return;
    }
    let geom = RowGeometry::compute(view, grid);
    for pitch in pitches {
        let (y, h) = geom.pitch_to_y_and_h(*pitch);
        // 行の実効高 (fold では圧縮される) ぶんを塗る。 grid の外は clip する。
        let y0 = y.max(grid.y);
        let y1 = (y + h).min(grid.y + grid.h);
        if y1 <= y0 {
            continue;
        }
        hctx.push_rect(note_rect_command(
            Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 },
            style.time_range_fill,
            0.0,
        ));
    }
    // 左右端の縦線は grid の縦いっぱいに 1 本ずつ (どこからどこまでが範囲かを示す)。
    for x in [x0, x1 - 1.0] {
        hctx.push_rect(note_rect_command(
            Rect { x, y: grid.y, w: 1.0, h: grid.h },
            style.time_range_edge,
            0.0,
        ));
    }
}
