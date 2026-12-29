//! セルとボタンの見た目の部品。ランチャー帯と Mixer の格子が同じものを描く。
//!
//! どれも矩形と色と [`CellTouch`] だけを受け取り、置く場所 (行と列の並び) を知らない。

use super::*;

use daw_ui_core::color::composite_over;
use daw_ui_core::theme::{Palette, contrast_ratio};

use crate::handler::cell_takes::{CellTakeView, TakePhase};
use crate::view::icons;

pub(crate) use super::layout::launch_hit_rect;

/// セル 1 つの上のポインタの状態。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct CellTouch {
    /// 記号の押せる範囲 ([`launch_hit_rect`]) に乗っている。
    pub launch_hover: bool,
    /// 記号の外の本体に乗っている。
    pub body_hover: bool,
    /// 記号を押したまま。
    pub held: bool,
}

/// 可変背景の上に置く標識の材料。
#[derive(Clone, Copy, Debug)]
pub(crate) struct Indicator {
    /// 敷くチップ (半透明)。
    pub chip: Color,
    /// チップを敷いた**あと**の実効背景。この上に置くものは全部ここを基準に色を選ぶ。
    pub eff_bg: Color,
    /// 記号のインク。
    pub ink: Color,
}

impl Indicator {
    /// クローム面 (停止列 / 見出し / 空セル) に置く標識: インクを [`icons::symbol_ink`] にする。
    #[must_use]
    pub(crate) fn on_chrome(self, p: &Palette) -> Self {
        Self { ink: icons::symbol_ink(p, self.eff_bg), ..self }
    }
}

/// 可変背景 `bg` の上に標識を置くための材料を作る。
///
/// チップ (`Palette::scrim`) を 1 枚敷いて背景を正規化し、**その合成結果から**
/// インクを決める。呼び出し側が明暗を選ばないので、明るいクリップ色でも暗い
/// クリップ色でも記号が沈まない。
///
/// **極性 2 択 (`ink_for`) だけでは足りない。** 半透明チップを明るい面に敷くと
/// 実効背景が明暗の境目付近に来ることがあり、そこでは 2 択のどちらを選んでも
/// 3:1 に届かない (ライトテーマのレーン色で実測 2.54:1)。極性を選んだうえで
/// [`Palette::adapt_on`] で必要なぶんだけ明度を寄せる。
#[must_use]
pub(crate) fn indicator_on(p: &Palette, bg: Color) -> Indicator {
    let chip = p.scrim;
    let eff_bg = composite_over(chip, bg);
    Indicator { chip, eff_bg, ink: p.adapt_on(eff_bg, p.ink_for(eff_bg)) }
}

/// ボタンの「押されている / 乗っている」を、可変背景の上でも沈まない形で出す。
///
/// **チップの濃さだけで表す。** 記号の色や大きさを変えると、クリップ色によって
/// 見え方が反転する (明るい塗りの上では濃くしたつもりが薄く見える)。チップは
/// [`Palette::scrim`] の重ね塗りなので、どの塗りの上でも「押すほど沈む」向きが
/// 保たれる。
#[must_use]
pub(crate) fn interactive_indicator(p: &Palette, bg: Color, hovered: bool, held: bool) -> Indicator {
    let base = indicator_on(p, bg);
    if !hovered && !held {
        return base;
    }
    // 押下 = チップ 2 枚重ね / hover = 1.5 枚相当。合成後の実効背景から
    // インクを引き直すので、濃くしてもコントラストは保たれる。
    let extra = if held { p.scrim } else { p.scrim.with_alpha(p.scrim.a * 0.5) };
    let eff_bg = composite_over(extra, base.eff_bg);
    // 2 枚を 1 枚にまとめた濃さ (同じ色の重ね塗り)。
    let chip = p.scrim.with_alpha(1.0 - (1.0 - base.chip.a) * (1.0 - extra.a));
    Indicator { chip, eff_bg, ink: p.adapt_on(eff_bg, p.ink_for(eff_bg)) }
}

/// セルのボタン (▶ / ■ / ●) の材料。**平常時はチップを敷かない** (`chip` は透明、
/// 実効背景 = 塗りそのもの) — 枠が無いので中身のノート / 波形がボタンの裏まで
/// 通り、Bitwig のセルと同じ見え方になる。hover / 押下のときだけ
/// [`interactive_indicator`] に倒してチップで沈める (押せた / 乗っているの
/// フィードバックはチップの濃さで表す規則のまま)。
///
/// インクは塗りから直接 [`Palette::adapt_on`] で寄せるので、どの塗りでも沈まない
/// (`tests::セルの標識はどの塗りの上でも読める` がチップ有り / 無しの両方を測る)。
#[must_use]
pub(crate) fn bare_indicator(p: &Palette, bg: Color, hovered: bool, held: bool) -> Indicator {
    if hovered || held {
        return interactive_indicator(p, bg, hovered, held);
    }
    Indicator { chip: Color::TRANSPARENT, eff_bg: bg, ink: p.adapt_on(bg, p.ink_for(bg)) }
}

/// `r` の中央に一辺 `size` の正方形を取る。
pub(crate) fn square_in(r: Rect, size: f32) -> Rect {
    let s = size.min(r.w - 2.0).min(r.h - 2.0).max(3.0);
    Rect { x: r.x + (r.w - s) * 0.5, y: r.y + (r.h - s) * 0.5, w: s, h: s }
}

pub(crate) fn push_rounded(
    hctx: &mut HeavyCtx<'_, '_, AppData>,
    r: Rect,
    fill: Color,
    border: Color,
    radius: f32,
) {
    hctx.push_rect(RectCommand {
        rect: r,
        fill,
        border,
        border_width: if border.a > 0.0 { 1.0 } else { 0.0 },
        radius: [radius; 4],
        clip_rect: None,
    });
}

/// 標識のチップ。透明 ([`bare_indicator`] の平常時) なら何も積まない。
pub(crate) fn push_chip(hctx: &mut HeavyCtx<'_, '_, AppData>, btn: Rect, ind: Indicator) {
    if ind.chip.a > 0.0 {
        push_rounded(hctx, btn, ind.chip, Color::TRANSPARENT, 2.0);
    }
}

/// r.md #143: セルの ▶ の押せる範囲 ([`launch_hit_rect`]) に乗っている間、その範囲を薄く起こす
/// (記号より広い範囲が押せることを見せる)。色は記号のインク (背景に対してコントラストが保証された色) を薄めたもの。
pub(crate) fn push_launch_hover_wash(
    hctx: &mut HeavyCtx<'_, '_, AppData>,
    touch: CellTouch,
    cell: Rect,
    style: &ArrangementStyle,
    ind: Indicator,
) {
    if touch.launch_hover {
        push_rounded(hctx, launch_hit_rect(cell, style), ind.ink.with_alpha(0.16), Color::TRANSPARENT, CELL_RADIUS);
    }
}

/// ▶ (発火)。`striped` でボタン矩形に斜線を重ねる = フォローアクションが設定されている印
/// (Live と同じ視覚言語)。
pub(crate) fn push_launch_glyph(
    hctx: &mut HeavyCtx<'_, '_, AppData>,
    btn: Rect,
    ind: Indicator,
    striped: bool,
) {
    push_chip(hctx, btn, ind);
    if striped {
        push_muted_hatch(hctx, btn, btn, ind.ink.with_alpha(0.55), 3.0, 1.0);
    }
    hctx.push_lines(icons::play_triangle(btn, ind.ink, None));
}

/// ■ (Stop Clips)。**グリフではなく矩形で描く** — 記号の有無をフォントに依存させると、
/// フォールバックが無い環境で「見えないのに押せるボタン」になる
/// (`arrangement/header.rs` が `▽` / `▷` で踏んだのと同じ罠)。
pub(crate) fn push_stop_glyph(hctx: &mut HeavyCtx<'_, '_, AppData>, btn: Rect, ind: Indicator) {
    push_rounded(hctx, btn, ind.chip, Color::TRANSPARENT, 2.0);
    push_rounded(hctx, icons::stop_square(btn), ind.ink, Color::TRANSPARENT, 0.0);
}

/// ▶| (Switch Playback to Arranger)。`lit` でランチャー主導の行を強調する。
pub(crate) fn push_return_glyph(
    hctx: &mut HeavyCtx<'_, '_, AppData>,
    btn: Rect,
    ind: Indicator,
    lit: bool,
    style: &ArrangementStyle,
) {
    push_rounded(hctx, btn, ind.chip, Color::TRANSPARENT, 2.0);
    // 点灯色も **チップを敷いたあとの実効背景**から寄せる (チップの半透明色を
    // そのまま背景として渡すと、明るい面の上で寄せ足りずに沈む)。
    let p = hctx.palette();
    let accent =
        if lit { p.adapt_on(ind.eff_bg, style.playhead_color) } else { ind.ink };
    hctx.push_lines(icons::play_triangle(Rect { w: btn.w - 3.0, ..btn }, accent, None));
    // 右端の縦棒で「アレンジ (右) へ返す」を表す。
    push_rounded(
        hctx,
        Rect { x: btn.x + btn.w - 3.0, y: btn.y + 2.0, w: 1.5, h: (btn.h - 4.0).max(1.0) },
        accent,
        Color::TRANSPARENT,
        0.0,
    );
}

/// `bg` の上の小さな文字の色。`ink_for` と同じ極性の、純黒か純白 (`ink_for` が守るのは 3:1 まで)。
pub(crate) fn strong_ink(p: &Palette, bg: Color) -> Color {
    let ink = p.ink_for(bg);
    if contrast_ratio(ink, Color::BLACK) < contrast_ratio(ink, Color::WHITE) { Color::BLACK } else { Color::WHITE }
}

/// 予約の残り拍の数字の大きさ (px)。
const COUNTDOWN_FONT: f32 = 9.0;
/// 残り拍のチップの高さ (px)。
const COUNTDOWN_H: f32 = COUNTDOWN_FONT * 1.3;

/// 残り拍 `text` のチップの幅。
fn countdown_width(text: &str) -> f32 {
    #[allow(clippy::cast_precision_loss)]
    let chars = text.chars().count() as f32;
    chars * COUNTDOWN_FONT * 0.62
}

/// 予約の残り拍を小さく出す (`anchor` の下端に右寄せ)。
///
/// 高さが足りない行では **何も描かない** — 潰れた数字を出すより、点滅だけで
/// 「待っている」を伝えるほうが読み違えが少ない。
pub(crate) fn push_countdown(hctx: &mut HeavyCtx<'_, '_, AppData>, anchor: Rect, bg: Color, text: &str) {
    if anchor.h < COUNTDOWN_FONT * 2.2 || anchor.w < COUNTDOWN_FONT * 1.5 {
        return;
    }
    let ind = indicator_on(hctx.palette(), bg);
    let w = countdown_width(text).min(anchor.w - 2.0);
    let chip = Rect {
        x: anchor.x + anchor.w - w - 1.0,
        y: anchor.y + anchor.h - COUNTDOWN_H - 1.0,
        w,
        h: COUNTDOWN_H,
    };
    push_countdown_chip(hctx, chip, (ind.chip, ind.ink), text);
}

/// 1 行ぶんの高さしか無いセル用の残り拍: `label` (名前の場所) の右端に、上下の中央で出す。後ろに
/// 中身が見えているので、名前と同じ色 `ink` の地に抜き文字で書く。戻り値 = 数字の左に残る、名前の場所。
pub(crate) fn push_countdown_inline(hctx: &mut HeavyCtx<'_, '_, AppData>, label: Rect, ink: Color, text: &str) -> Rect {
    let w = countdown_width(text).min(label.w);
    let h = COUNTDOWN_H.min(label.h);
    let chip = Rect { x: label.x + label.w - w, y: label.y + (label.h - h) * 0.5, w, h };
    let ground = ink.with_alpha(1.0);
    let digits = strong_ink(hctx.palette(), ground);
    push_countdown_chip(hctx, chip, (ground, digits), text);
    Rect { w: (label.w - w - 2.0).max(0.0), ..label }
}

/// `(ground, ink)` = 地と数字の色。
fn push_countdown_chip(hctx: &mut HeavyCtx<'_, '_, AppData>, chip: Rect, (ground, ink): (Color, Color), text: &str) {
    push_rounded(hctx, chip, ground, Color::TRANSPARENT, 2.0);
    hctx.push_text(GlyphArea {
        text: text.into(),
        left: chip.x,
        top: chip.y,
        font_size: COUNTDOWN_FONT,
        line_height: COUNTDOWN_H,
        color: ink,
        clip_rect: Some(chip),
        ..GlyphArea::default()
    });
}

/// 走行中セルの進捗バー (セル下端)。
///
/// 溝はチップ、伸びる側は再生の意味色を **チップから導いた明度**に寄せる
/// (`adapt_on` は色相を保つので緑のまま、コントラストだけが上がる)。
pub(crate) fn push_progress(hctx: &mut HeavyCtx<'_, '_, AppData>, cell: Rect, fill: Color, t: f32) {
    let Some(s) = super::progress::progress_shapes(hctx.palette(), cell, fill, t) else {
        return;
    };
    push_rounded(hctx, s.groove, s.groove_color, Color::TRANSPARENT, 1.0);
    push_rounded(hctx, s.bar, s.color, Color::TRANSPARENT, 1.0);
    push_filled_rect(hctx, s.playhead, s.color);
}

/// 空セル。録音待機の行なら録音の丸、そうでなければ停止の四角 (Bitwig)。`ground` = セルの後ろの面の色。
pub(crate) fn push_empty_cell(
    hctx: &mut HeavyCtx<'_, '_, AppData>,
    style: &ArrangementStyle,
    r: Rect,
    ground: Color,
    armed: bool,
    touch: CellTouch,
) {
    let p = hctx.palette();
    // 本体に乗っているだけでも薄く起こす (「ここは押せる場所です」を示す面)。
    // **記号の上と本体では濃さを変える** — 押して起きることが違うので
    // (記号 = その行を止める / 本体 = 焦点を移すだけ)、同じ見た目にしない。
    let face = p.control.with_alpha(if touch.body_hover { 0.40 } else { 0.25 });
    push_rounded(hctx, r, face, Color::TRANSPARENT, 0.0);
    let btn = super::layout::launch_button_rect(r, style);
    let ind = bare_indicator(p, composite_over(face, ground), touch.launch_hover, touch.held).on_chrome(p);
    push_launch_hover_wash(hctx, touch, r, style, ind);
    push_chip(hctx, btn, ind);
    let s = (btn.w * 0.6).max(3.0);
    let inner = Rect { x: btn.x + (btn.w - s) * 0.5, y: btn.y + (btn.h - s) * 0.5, w: s, h: s };
    if armed {
        // 録音の丸。**赤は「アーム」の意味色なので、面から離れる明度へ寄せて必ず立たせる**
        // (`adapt_on` は色相を保つので赤のままコントラストだけが上がる)。
        let dot = p.adapt_on(ind.eff_bg, p.meter_red);
        push_rounded(hctx, inner, dot, Color::TRANSPARENT, s * 0.5);
    } else {
        push_rounded(hctx, inner, ind.ink, Color::TRANSPARENT, 0.0);
    }
}

/// 録音中のセル (`docs/plan_session_cell_recording.md` §6.3)。始まり待ちは赤い枠と ● が点滅、録音中は赤い地に ● と今の小節数、
/// 終わり待ちはその地が点滅。`ground` = セルの後ろの面の色。
pub(crate) fn push_take_cell(
    hctx: &mut HeavyCtx<'_, '_, AppData>,
    style: &ArrangementStyle,
    r: Rect,
    ground: Color,
    take: CellTakeView,
    touch: CellTouch,
    blink: bool,
) {
    let p = hctx.palette();
    let waiting = take.phase == TakePhase::Waiting;
    let bg = match take.phase {
        TakePhase::Waiting => composite_over(p.control.with_alpha(0.25), ground),
        TakePhase::Finishing if blink => composite_over(p.scrim, p.meter_red),
        TakePhase::Recording | TakePhase::Finishing => p.meter_red,
    };
    // 面の上で沈まない赤 (枠と始まり待ちの ●)。点滅の暗い側も消し切らず、押せる場所を残す。
    let red = p.adapt_on(bg, p.meter_red).with_alpha(if blink { 1.0 } else { 0.35 });
    push_rounded(hctx, r, bg, if waiting { red } else { Color::TRANSPARENT }, CELL_RADIUS);
    let btn = super::layout::launch_button_rect(r, style);
    let ind = bare_indicator(p, bg, touch.launch_hover, touch.held);
    push_launch_hover_wash(hctx, touch, r, style, ind);
    push_chip(hctx, btn, ind);
    let dot = square_in(btn, (btn.w * 0.6).max(3.0));
    push_rounded(hctx, dot, if waiting { red } else { ind.ink }, Color::TRANSPARENT, dot.w * 0.5);
    let Some(bars) = take.bars else { return };
    // 右下 (1 行ぶんの高さしか無ければ、上下の中央)。
    let h = (COUNTDOWN_H + 4.0).min(r.h);
    let label = Rect { x: r.x + 2.0, y: r.y + r.h - h, w: (r.w - 4.0).max(0.0), h };
    push_countdown_inline(hctx, label, strong_ink(p, bg), &bars.to_string());
}

/// クリップのあるセルの ▶。`fill` = セルの塗り、`striped` = フォローアクションが設定されている、`blink` = 発火待ちの
/// 点滅 (押した見た目と同じ沈み方)。
pub(crate) fn push_cell_launch(
    hctx: &mut HeavyCtx<'_, '_, AppData>,
    style: &ArrangementStyle,
    r: Rect,
    fill: Color,
    striped: bool,
    touch: CellTouch,
    blink: bool,
) {
    let ind = bare_indicator(hctx.palette(), fill, touch.launch_hover, touch.held || blink);
    push_launch_hover_wash(hctx, touch, r, style, ind);
    push_launch_glyph(hctx, super::layout::launch_button_rect(r, style), ind, striped);
}

/// まとめセルの ▶ と名前の間 (px)。
const GROUP_NAME_GAP: f32 = 6.0;

/// まとめセルの面: 子孫のセルの色の横縞と ▶ (撃つセルが無ければ ■)。戻り値 = 上に載せる名前の色。縞が無い列は空セルと同じ見た目
/// (押すと子孫を止める) で、名前は載せない (`None`)。明るい縞と暗い縞が並んで 1 色の文字ではどこかに沈むときは、▶ と
/// 名前 (幅 `name_w`) の下に地を敷く。
pub(crate) fn push_group_cell(
    hctx: &mut HeavyCtx<'_, '_, AppData>,
    style: &ArrangementStyle,
    r: Rect,
    ground: Color,
    column: Option<&GroupColumn>,
    touch: CellTouch,
    name_w: f32,
) -> Option<Color> {
    let Some((column, &first)) = column.and_then(|c| Some((c, c.stripes.first()?))) else {
        push_empty_cell(hctx, style, r, ground, false, touch);
        return None;
    };
    let stripes = &column.stripes[..];
    #[allow(clippy::cast_precision_loss)]
    let h = r.h / stripes.len() as f32;
    for (i, c) in stripes.iter().enumerate() {
        #[allow(clippy::cast_precision_loss)]
        let y = r.y + i as f32 * h;
        push_rounded(hctx, Rect { x: r.x, y, w: r.w, h }, *c, Color::TRANSPARENT, 0.0);
    }
    let btn = super::layout::launch_button_rect(r, style);
    let p = hctx.palette();
    let ink = p.ink_for_all(stripes);
    let readable = stripes.iter().all(|&c| contrast_ratio(ink, c) >= 4.5);
    let (bg, ink) = if readable { (first, ink) } else { (p.panel, p.text) };
    let ind = Indicator { ink, ..bare_indicator(p, bg, touch.launch_hover, touch.held) };
    if !readable {
        let w = (btn.x + btn.w + GROUP_NAME_GAP + name_w + 3.0 - r.x).min(r.w);
        let h = (btn.h + 4.0).min(r.h);
        push_rounded(hctx, Rect { y: btn.y + (btn.h - h) * 0.5, w, h, ..r }, bg, Color::TRANSPARENT, 2.0);
    }
    push_launch_hover_wash(hctx, touch, r, style, ind);
    if column.launches {
        push_launch_glyph(hctx, btn, ind, false);
    } else {
        push_stop_glyph(hctx, btn, ind);
    }
    Some(ink)
}

/// 行を止める ■ のボタン。`bg` = 後ろの面の色、`blink` = 止める予約の点滅。
pub(crate) fn push_stop_button(hctx: &mut HeavyCtx<'_, '_, AppData>, r: Rect, bg: Color, hover: bool, blink: bool) {
    let p = hctx.palette();
    push_stop_glyph(hctx, square_in(r, 8.0), interactive_indicator(p, bg, hover, blink).on_chrome(p));
}

/// アレンジへ返す ▶| のボタン。`lit` = ランチャーが握っている (押して意味がある) ので点灯、`blink` = 返す予約の点滅。
pub(crate) fn push_return_button(
    hctx: &mut HeavyCtx<'_, '_, AppData>,
    style: &ArrangementStyle,
    r: Rect,
    bg: Color,
    hover: bool,
    lit: bool,
    blink: bool,
) {
    let p = hctx.palette();
    push_return_glyph(hctx, square_in(r, 10.0), interactive_indicator(p, bg, hover, blink).on_chrome(p), lit, style);
}
