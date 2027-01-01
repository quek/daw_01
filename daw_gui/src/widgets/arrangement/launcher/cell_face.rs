//! クリップのあるセルの描き方。ランチャー帯 (`draw`) と Mixer の格子 (`view::mixer_launcher`) が **同じ 1 本**で描く
//! (面ごとに書くと、ミュートの斜線や残り拍が片方にだけ無い状態になる)。
//!
//! 2 つの面の違いは、置く場所と [`CellBody`] (中身と名前の重ね方) だけ。

use super::*;

use daw_ui_core::color::composite_over;
use daw_ui_core::theme::{Palette, contrast_ratio};

use super::super::take_wave::{WaveMap, push_take_wave};
use super::cell_curve::{cell_content_map, cell_line};
use super::parts::*;
use crate::handler::cell_takes::{CellTakeView, TakePhase};

/// 中身 (波形 / ノート / 曲線 / 絵) と名前の置き方。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CellBody {
    /// 名前の帯の下に中身 (ランチャー帯。行が低ければ名前だけ)。
    BelowName,
    /// 中身をセルの高さいっぱいに薄く描き、上に名前を重ねる (Mixer の格子。セルの高さが 1 行ぶんしか無い)。
    BehindName,
}

/// [`CellBody::BehindName`] の中身を沈める膜の濃さの範囲と、上の名前に残すコントラスト。
const VEIL_ALPHA: std::ops::RangeInclusive<f32> = 0.55..=0.9;
const VEIL_CONTRAST: f32 = 4.5;
/// 波形の膜の濃さの下限。波形はセルの高さいっぱいを塗るので、線の細いノートと同じ濃さの膜では名前より目立つ。
const WAVEFORM_VEIL_ALPHA: f32 = 0.8;
/// [`CellBody::BehindName`] の名前の大きさ (px)。
pub(crate) const INLINE_NAME_FONT: f32 = 10.0;
/// これより狭い場所に名前は書かない (1 文字も読めない)。
const INLINE_NAME_MIN_W: f32 = 12.0;

/// 1 つの面のセルに共通するもの (1 フレームに 1 度だけ組む)。
pub(crate) struct CellFace<'a> {
    pub app: &'a AppData,
    pub tempo_map: &'a common::audio_render::TempoMap<'a>,
    pub style: &'a ArrangementStyle,
    /// セルを切り取る格子。
    pub grid: Rect,
    /// セルの後ろの面の色。ミュート中のセルは塗りが半透明なので、上に置くものの色はこれと重ねた色から決める。
    pub ground: Color,
    /// 予約中の標識を光らせるフレームか。
    pub blink: bool,
    pub body: CellBody,
}

/// [`draw_filled_cell`] に渡す「このセルの今の状態」。
///
/// 個別引数で並べると 10 個を超えて、呼び出し側で順番を取り違えても型が同じ
/// (`bool` が 2 つ) ので気付けない。
#[derive(Clone, Copy)]
pub(crate) struct CellDraw {
    pub rect: Rect,
    /// トラック行のセルのクリップ (オートメーションレーン行のセルは `None`)。
    pub clip: Option<ClipKey>,
    pub touch: CellTouch,
    /// 走行中 (engine が握って鳴らしている)。
    pub playing: bool,
    /// 走行中セルの進捗 `0..1`。
    pub progress: Option<f32>,
    /// **このセル**に出す予約 ([`queued_for_cell`])。
    pub queued: Option<QueuedView>,
    pub selected: bool,
}

/// このセルに残り拍を出すか。
///
/// 発火予約は **そのセル自身**に、停止 / アレンジへ返す予約は **いま鳴っている
/// セル** (= これから止まる当のもの) に出す。後者を行の停止列に出さないのは、
/// 16px の列では数字が必ず切れるため (`draw::row_buttons` の doc)。
#[must_use]
pub(crate) fn queued_for_cell(queued: Option<QueuedView>, clip_id: u32, is_playing: bool) -> Option<QueuedView> {
    queued.filter(|q| {
        if q.is_stop() || q.is_arranger() { is_playing } else { q.clip_id == clip_id }
    })
}

/// クリップのあるセル。
pub(crate) fn draw_filled_cell(
    hctx: &mut HeavyCtx<'_, '_, AppData>,
    face: &CellFace<'_>,
    d: CellDraw,
    cell: &LauncherCellView,
) {
    let (r, style) = (d.rect, face.style);
    let fill = if cell.muted { muted_dim_fill(cell.color) } else { cell.color };
    // 画面に出る塗りの色 (上に置くものの色はここから決める)。
    let solid = composite_over(fill, face.ground);
    push_rounded(hctx, r, fill, style.clip_border, CELL_RADIUS);
    let x = match face.body {
        CellBody::BelowName => {
            let btn = layout::launch_button_rect(r, style);
            btn.x + btn.w + 2.0
        }
        CellBody::BehindName => r.x + layout::launch_hit_rect(r, style).w,
    };
    let label = Rect { x, w: (r.x + r.w - x - 1.0).max(0.0), ..r };
    match face.body {
        CellBody::BelowName => body_below_name(hctx, face, d, cell, fill, label),
        CellBody::BehindName => body_behind_name(hctx, face, d, cell, fill, label),
    }
    // ▶ は hover / 押下 / **発火待ちの点滅** を同じチップ 1 枚で表す。
    // 予約中の点滅が無いと、量子化 1 小節で押した直後は画面が 1px も変わらず
    // 「押せていない」としか読めない (実際は engine が既に受け取っている)。
    // ▶ を点滅させるのは **このセルの発火予約**だけ。停止 / 返す予約で ▶ を
    // 点滅させると「もうすぐ鳴る」に読めてしまう (実際は止まる) ので、
    // そちらは数字だけ出して行の停止 / 返すボタン側を点滅させる。
    let blink_queued = d.queued.is_some_and(|q| !q.is_stop() && !q.is_arranger()) && face.blink;
    push_cell_launch(hctx, style, r, solid, cell.follow, d.touch, blink_queued);
    // r.md #91: 共有グループの連動ハイライト。アレンジの `draw_active_group_overlay` と
    // 同じ語彙 (明るい中立枠) を、同じ style トークンで重ねる — 面が違っても
    // 「同じ content を共有している」印は 1 つ。走行リング / 選択リングより **前** に描く
    // (選択中の member は選択枠が優先、非選択の member がこの強調の主役 = アレンジと同じ順)。
    if cell.linked && cell.in_active_group {
        push_active_group_overlay(hctx, r, style, Some(face.grid));
    }
    if d.playing {
        push_playing_ring(hctx, face, r, solid, d.selected);
    }
    if let Some(t) = d.progress {
        push_progress(hctx, r, solid, t);
    }
    if d.selected {
        push_selection_ring(hctx, r, style, CELL_RADIUS, Some(face.grid));
    }
    // 1 行のセルは、枠を重ねると名前の高さが残らない: 名前と残り拍は枠の上に書く。
    if face.body == CellBody::BehindName {
        push_inline_name(hctx, face, d, cell, solid, label);
    }
}

/// 録音中のセル (`docs/plan_session_cell_recording.md` §6.3)。始まり待ちは赤い枠と ● が点滅 (カウントインの間は残り小節数も)、録音中は
/// 赤い地に、録れている波形かノートと ● と今の小節数、終わり待ちはその地が点滅。
pub(crate) fn draw_take_cell(hctx: &mut HeavyCtx<'_, '_, AppData>, face: &CellFace<'_>, r: Rect, take: CellTakeView, touch: CellTouch) {
    let (style, blink) = (face.style, face.blink);
    let p = hctx.palette();
    let waiting = take.phase == TakePhase::Waiting;
    let bg = match take.phase {
        TakePhase::Waiting => composite_over(p.control.with_alpha(0.25), face.ground),
        TakePhase::Finishing if blink => composite_over(p.scrim, p.meter_red),
        TakePhase::Recording | TakePhase::Finishing => p.meter_red,
    };
    // 面の上で沈まない赤 (枠と始まり待ちの ●)。点滅の暗い側も消し切らず、押せる場所を残す。
    let red = p.adapt_on(bg, p.meter_red).with_alpha(if blink { 1.0 } else { 0.35 });
    let ink = strong_ink(p, bg);
    push_rounded(hctx, r, bg, if waiting { red } else { Color::TRANSPARENT }, CELL_RADIUS);
    if !waiting {
        take_content(hctx, face, r, take, bg);
    }
    let btn = layout::launch_button_rect(r, style);
    let ind = bare_indicator(hctx.palette(), bg, touch.launch_hover, touch.held);
    push_launch_hover_wash(hctx, touch, r, style, ind);
    push_chip(hctx, btn, ind);
    let dot = square_in(btn, (btn.w * 0.6).max(3.0));
    push_rounded(hctx, dot, if waiting { red } else { ind.ink }, Color::TRANSPARENT, dot.w * 0.5);
    let Some(bars) = take.bars else { return };
    // 右下 (1 行ぶんの高さしか無ければ、上下の中央)。
    let h = (COUNTDOWN_H + 4.0).min(r.h);
    let label = Rect { x: r.x + 2.0, y: r.y + r.h - h, w: (r.w - 4.0).max(0.0), h };
    push_countdown_inline(hctx, label, ink, &bars.to_string());
}

/// 録れている波形かノート。横幅いっぱいが今の小節の終わりまでなので、小節をまたぐたびに縮む。`bg` = 赤い地。
fn take_content(hctx: &mut HeavyCtx<'_, '_, AppData>, face: &CellFace<'_>, r: Rect, view: CellTakeView, bg: Color) {
    let inset = match face.body {
        CellBody::BelowName => clip_content_inset_top(face.style),
        CellBody::BehindName => 0.0,
    };
    let (Some(take), Some(bars)) = (face.app.cur.recording.cell_takes.get(view.take), view.bars) else { return };
    if r.w <= 8.0 || r.h <= inset + 4.0 {
        return;
    }
    let song = face.app.cur.song_doc.song();
    let bpm = f64::from(song.bpm);
    let area = Rect { x: r.x + 2.0, y: r.y + inset, w: (r.w - 4.0).max(1.0), h: r.h - inset };
    let px_per_beat = f64::from(area.w) / (f64::from(bars) * common::model::beats_per_bar(song.time_sig));
    if let Some(audio) = &take.audio {
        let map = WaveMap { frame0: 0.0, frames_per_px: take.frames_per_beat(audio, bpm) / px_per_beat };
        let ink = clip_ink_for(hctx.palette(), bg, face.ground);
        push_take_wave(hctx, (ink, None), area, face.grid, map, &audio.peaks);
    } else {
        let now = take.beat_at(common::mono_time::now_ns(), bpm).unwrap_or(0.0).max(0.0);
        let notes: Vec<_> = take.content(now, bpm).notes.iter().map(MidiNoteDraw::of).collect();
        let map = ContentMap { origin_x: f64::from(area.x), px_per_beat };
        draw_clip_midi_inner(hctx, r, &notes, map, bg, face.style, face.grid.x, inset);
    }
    if face.body == CellBody::BehindName {
        let veil = veil_alpha(hctx.palette(), bg, strong_ink(hctx.palette(), bg)).max(if take.audio.is_some() { WAVEFORM_VEIL_ALPHA } else { 0.0 });
        push_rounded(hctx, r, bg.with_alpha(veil), Color::TRANSPARENT, CELL_RADIUS);
    }
}

/// 走行中の枠の太さ (px)。
const PLAYING_RING_W: f32 = 2.0;

/// セルの縁を、選択と走行の枠が内側へ占める幅。
fn rim_width(style: &ArrangementStyle, playing: bool, selected: bool) -> f32 {
    (if selected { style.clip_selected_border_w * 2.0 } else { 0.0 }) + (if playing { PLAYING_RING_W } else { 0.0 })
}

/// **走行中の印は縁**。色は再生の意味色を実塗り色から寄せる (`adapt_on` は色相を保つ)。
///
/// **選択枠と同じ矩形には描かない。** `push_selection_ring` は外 2px + 内 2px で
/// `r` の縁を完全に覆うので、同じ矩形に描くと選択中のセルでは走行中リングが
/// 1px も残らず、「選択した停止セル」と見分けが付かなくなる。選択と走行は
/// 直交する状態なので、走行側を選択枠の内側へ寄せて両方残す。
fn push_playing_ring(hctx: &mut HeavyCtx<'_, '_, AppData>, face: &CellFace<'_>, r: Rect, solid: Color, selected: bool) {
    let inset = rim_width(face.style, false, selected);
    let ring = Rect { x: r.x + inset, y: r.y + inset, w: r.w - inset * 2.0, h: r.h - inset * 2.0 };
    if ring.w <= 2.0 || ring.h <= 2.0 {
        return;
    }
    let p = hctx.palette();
    hctx.push_rect(RectCommand {
        rect: ring,
        fill: Color::TRANSPARENT,
        border: p.adapt_on(solid, p.meter_green),
        border_width: PLAYING_RING_W,
        radius: [(CELL_RADIUS - inset).max(0.0); 4],
        clip_rect: Some(face.grid),
    });
}

/// 名前の帯の下に中身 ([`CellBody::BelowName`])。`fill` = セルの塗り、`label` = 名前の場所。
fn body_below_name(
    hctx: &mut HeavyCtx<'_, '_, AppData>,
    face: &CellFace<'_>,
    d: CellDraw,
    cell: &LauncherCellView,
    fill: Color,
    label: Rect,
) {
    let (r, style) = (d.rect, face.style);
    let visible = r.intersect(face.grid);
    let ink = clip_text_color_for(hctx.palette(), style, fill, face.ground);
    // 中身 (サムネイル / 波形 / MIDI / 曲線) は **セル全幅** に描く (▶ の裏まで通す)。
    // ▶ にチップを敷かないので、中身が ▶ の右だけに寄っていると左端に不自然な
    // 空白が残る (Bitwig のセルは ▶ の裏にもノートが見える)。縦は名前帯の下から
    // (アレンジのクリップと同じ `clip_content_inset_top`)。
    let map = cell_content_map(r, cell);
    // r.md #94: video / image のサムネイルはアレンジのクリップと同じ順 — fill の上 (名前の帯はその直後)、
    // muted ハッチとラベルの **下** (`draw_video_clip`)。 波形 / MIDI はハッチの上に
    // 描く (アレンジでも content パスがハッチの上に来る) ので、ハッチはこの間に挟む。
    if let (Some(thumb), Some(map)) = (cell.thumbnail, map) {
        draw_thumbnail_tiles(hctx, r, visible, map, thumb);
        draw_name_plate(hctx, r, visible, label, (fill, face.ground), style);
    }
    push_cell_hatch(hctx, face, r, cell.muted);
    if let Some(map) = map {
        cell_content(hctx, face, d.clip, cell, r, map, fill, clip_content_inset_top(style));
    }
    draw_clip_label(hctx, label, &cell.name, cell.linked, ink, style);
    // 残り拍 (発火まで)。セル右端に置く = ラベルの右、進捗バーの上。
    if let Some(q) = d.queued {
        let rim = rim_width(style, d.playing, d.selected);
        let anchor = Rect { w: (r.w - rim).max(0.0), h: (r.h - PROGRESS_BAR_H).max(0.0), ..r };
        push_countdown(hctx, anchor, composite_over(fill, face.ground), &q.label());
    }
}

/// 塗り `solid` のセルの中身 (塗りから一番離れた色まである) を沈める膜の濃さ。名前の色 `ink` が中身の上でも読める、一番薄い所
/// (塗りだけでも [`VEIL_CONTRAST`] に届かない中間の色では、塗りの 8 割まで。膜を厚くしても中身が消えるだけになる)。
fn veil_alpha(p: &Palette, solid: Color, ink: Color) -> f32 {
    let want = VEIL_CONTRAST.min(contrast_ratio(solid, ink) * 0.8);
    let mut alpha = *VEIL_ALPHA.start();
    while alpha < *VEIL_ALPHA.end() && contrast_ratio(composite_over(solid.with_alpha(alpha), p.ink_for(solid)), ink) < want {
        alpha += 0.05;
    }
    alpha
}

/// 中身をセルの高さいっぱいに描いて塗りの膜で沈める ([`CellBody::BehindName`])。名前 (場所は `label`) は [`push_inline_name`]。
fn body_behind_name(
    hctx: &mut HeavyCtx<'_, '_, AppData>,
    face: &CellFace<'_>,
    d: CellDraw,
    cell: &LauncherCellView,
    fill: Color,
    label: Rect,
) {
    let r = d.rect;
    let visible = r.intersect(face.grid);
    let solid = composite_over(fill, face.ground);
    let ink = strong_ink(hctx.palette(), solid);
    if let Some(map) = cell_content_map(r, cell) {
        if let Some(thumb) = cell.thumbnail {
            draw_thumbnail_tiles(hctx, r, visible, map, thumb);
        }
        let waveform = cell_content(hctx, face, d.clip, cell, r, map, fill, 0.0);
        let veil = veil_alpha(hctx.palette(), solid, ink).max(if waveform { WAVEFORM_VEIL_ALPHA } else { 0.0 });
        push_rounded(hctx, r, solid.with_alpha(veil), Color::TRANSPARENT, CELL_RADIUS);
        // 絵は何色でも来るので、名前の幅だけ地を敷く (枠と再生位置の線はこの上)。
        let row = inline_name_row(label);
        let text = inline_name(face, cell);
        if cell.thumbnail.is_some() && !text.is_empty() && row.w >= INLINE_NAME_MIN_W {
            let w = (hctx.ui_mut().measure_text(&text, INLINE_NAME_FONT) + 2.0).min(row.w);
            push_rounded(hctx, Rect { x: row.x - 1.0, w: w + 1.0, ..row }, solid.with_alpha(0.85), Color::TRANSPARENT, 2.0);
        }
    }
    push_cell_hatch(hctx, face, r, cell.muted);
}

/// 1 行のセルに書く名前 (共有なら左に印)。
fn inline_name(face: &CellFace<'_>, cell: &LauncherCellView) -> Arc<str> {
    if cell.linked {
        Arc::from(format!("{}{}", face.style.share_group_link_glyph, cell.name))
    } else {
        cell.name.clone()
    }
}

/// 名前の場所 `label` の、縦中央の 1 行。
fn inline_name_row(label: Rect) -> Rect {
    let h = INLINE_NAME_FONT * 1.2;
    Rect { y: label.y + (label.h - h) * 0.5, h, ..label }
}

/// 1 行のセルの名前 ([`CellBody::BehindName`])。残り拍は名前の右端に出し、狭くて両方は入らないセルでは数字だけにする。
/// `solid` = 画面に出る塗りの色。
fn push_inline_name(
    hctx: &mut HeavyCtx<'_, '_, AppData>,
    face: &CellFace<'_>,
    d: CellDraw,
    cell: &LauncherCellView,
    solid: Color,
    label: Rect,
) {
    let ink = strong_ink(hctx.palette(), solid);
    let label = match d.queued {
        Some(q) => push_countdown_inline(hctx, label, ink, &q.label()),
        None => label,
    };
    if label.w < INLINE_NAME_MIN_W {
        return;
    }
    let row = inline_name_row(label);
    hctx.push_text(GlyphArea {
        text: inline_name(face, cell),
        left: row.x,
        top: row.y,
        font_size: INLINE_NAME_FONT,
        line_height: row.h,
        color: ink,
        clip_rect: Some(row),
        ..GlyphArea::default()
    });
}

/// ミュート中のセルの斜線。
fn push_cell_hatch(hctx: &mut HeavyCtx<'_, '_, AppData>, face: &CellFace<'_>, r: Rect, muted: bool) {
    if !muted {
        return;
    }
    let s = face.style;
    let visible = r.intersect(face.grid);
    push_muted_hatch(hctx, r, visible, s.clip_muted_hatch_color, s.clip_muted_hatch_spacing_px, s.clip_muted_hatch_width_px);
}

/// セルの中身のミニ表示 (`inset` = 上に空ける名前の帯の高さ。行が低いときは何も描かない = 名前だけになる)。
/// サムネイルは含まない (重ねる順が違うので呼び出し側が描く)。戻り値 = 描いたのは波形か。
#[allow(clippy::too_many_arguments)]
fn cell_content(
    hctx: &mut HeavyCtx<'_, '_, AppData>,
    face: &CellFace<'_>,
    clip: Option<ClipKey>,
    cell: &LauncherCellView,
    area: Rect,
    map: ContentMap,
    fill: Color,
    inset: f32,
) -> bool {
    if area.w <= 8.0 || area.h <= inset + 4.0 {
        return false;
    }
    let style = face.style;
    if cell.line.is_some() {
        // 値が上限・下限に張り付いた線が、セルの枠に重ならないように空ける。
        let top = inset.max(2.0);
        let band = (area.y + top, (area.h - top - 2.0).max(1.0));
        let ink = automation_line_ink(hctx.palette(), composite_over(fill, face.ground));
        if let Some(batch) = cell_line(cell, area, band, ink, style.automation_curve_line_width_px) {
            hctx.push_lines(batch);
        }
        return false;
    }
    let Some(clip_key) = clip else {
        return false;
    };
    let song = face.app.cur.song_doc.song();
    let Some(sc) = song.track_by_id(clip_key.track_id).and_then(|t| t.session_clip_by_id(clip_key.clip_id)) else {
        return false;
    };
    let mut spans = Vec::new();
    let Some(content) = content_build::build_one(face.app, face.tempo_map, &sc.clip, None, &mut spans) else {
        return false;
    };
    match content {
        ClipContentDraw::Audio { events } => {
            // 波形の線は id ごとに覚える。同じクリップを面ごとに別の幅で描くので、面で分ける
            // (同じ id で 2 度描くと毎フレーム組み直しになる)。
            let id = match face.body {
                CellBody::BelowName => "launcher_cell_wf",
                CellBody::BehindName => "mixer_cell_wf",
            };
            draw_clip_waveform_inner(hctx, clip_key, area, map, &events, false, face.grid, inset, fill, style, id);
            true
        }
        ClipContentDraw::Midi { notes } => {
            draw_clip_midi_inner(hctx, area, &notes, map, fill, style, face.grid.x, inset);
            false
        }
    }
}
