//! Audio Editor の片 1 つの描画 (帯・波形・スライスの境目・warp marker・枠)。

use std::sync::Arc;

use common::audio_render::{TempoMap, WaveSpan};
use common::model::AudioEvent;
use daw_ui_core::{
    ChannelLayout, SampleSlices, Ui, WaveformInk, WaveformRenderMode, WaveformSegment, WaveformSource, WaveformStyle, WaveformView,
};
use daw_ui_renderer::{Color, LineBatch, LineSegment, Rect, RectCommand};

use super::surface::{Piece, Surface};
use crate::app::AppData;

/// common な mono / stereo source 用の borrowed-plane スタック配列サイズ。
/// channel 数がこれ以下なら event ループ内の毎フレーム `Vec` 確保を消せる。
/// これを超える source (5.1 等) は Vec フォールバックで全 plane を描く。
const MAX_WAVEFORM_CHANNELS: usize = 2;

/// 片 `event` を描く。`wave_spans` は使い回しの入れ物。
pub(super) fn draw(
    ui: &mut Ui<'_, AppData>,
    s: &Surface<'_>,
    (idx, event, piece): (usize, &AudioEvent, Piece),
    is_selected: bool,
    wf_bg: Color,
    (tempo, wave_spans): (&TempoMap<'_>, &mut Vec<WaveSpan>),
) {
    let (app, event_rect, wf_area) = (s.app, piece.wave(), s.area);
    let p = &app.theme.core;
    draw_strip(ui, &piece, is_selected, wf_area);
    if let Some(buffer) = app.cur.media.audio_source_cache.get(event.source_id) {
        draw_wave(ui, s, (idx, event), event_rect, is_selected, wf_bg, &buffer, (tempo, wave_spans));
    } else {
        // 波形を出せない片。空白のままだと「無音」と見分けが付かない。
        let text = if app.audio_decode_pending() { "音声を読み込み中..." } else { "音声ファイルを読めません (ファイルの場所を確認してください)" };
        let r = Rect { x: event_rect.x + 8.0, y: event_rect.y + 8.0, w: event_rect.w - 16.0, h: 12.0 * 1.2 };
        if r.w > 0.0 {
            ui.label_at_clipped(("audio_editor_unavailable", idx), text, r, 12.0, p.text_dim);
        }
    }
    push_event_frame(ui, piece.rect, piece.cut, is_selected, wf_area);
}

/// 掴んで動かす帯。
fn draw_strip(ui: &mut Ui<'_, AppData>, piece: &Piece, selected: bool, clip: Rect) {
    let p = ui.palette();
    let fill = if selected { p.selection_warm.with_alpha(0.75) } else { p.text_dim.with_alpha(0.4) };
    ui.push_rect(RectCommand {
        rect: piece.strip(),
        fill,
        border: Color::TRANSPARENT,
        border_width: 0.0,
        radius: [0.0; 4],
        clip_rect: Some(clip),
    });
}

#[allow(clippy::too_many_arguments)]
fn draw_wave(
    ui: &mut Ui<'_, AppData>,
    s: &Surface<'_>,
    (idx, event): (usize, &AudioEvent),
    event_rect: Rect,
    is_selected: bool,
    wf_bg: Color,
    buffer: &crate::audio_source_cache::AudioSourceBuffer,
    (tempo, wave_spans): (&TempoMap<'_>, &mut Vec<WaveSpan>),
) {
    let (app, wf_area) = (s.app, s.area);
    let p = &app.theme.core;
    // SampleSlices::Planar 用の borrowed-plane。 common な mono/stereo は
    // スタック配列で event ループ内の毎フレーム heap 確保を消し、 稀な
    // >2ch source のときだけ Vec にフォールバックして全 plane を描く
    // (= channel を黙って捨てない)。
    let mut planes_buf: [&[f32]; MAX_WAVEFORM_CHANNELS] = [&[]; MAX_WAVEFORM_CHANNELS];
    let planes_fallback: Vec<&[f32]>;
    let planes_borrowed: &[&[f32]] = if buffer.samples.len() <= MAX_WAVEFORM_CHANNELS {
        for (i, plane) in buffer.samples.iter().enumerate() {
            planes_buf[i] = plane.as_slice();
        }
        &planes_buf[..buffer.samples.len()]
    } else {
        planes_fallback = buffer.samples.iter().map(Vec::as_slice).collect();
        &planes_fallback
    };
    // r.md #48: 波形インクは **テーマではなく「何の上に描くか」** で決まる。
    // Audio Editor は clip 色を敷かず編集面の地に描くので、 その色を
    // `waveform_for` に渡して明暗を選ばせる (旧実装は暗背景用の色を無条件に
    // 選んでいたので、 ライトテーマでは波形が背景に溶けて消えていた)。
    let fg = if is_selected {
        p.waveform_for(wf_bg, WaveformInk::Selected).with_alpha(0.95)
    } else {
        p.waveform_for(wf_bg, WaveformInk::Normal).with_alpha(0.85)
    };
    let style = WaveformStyle {
        fg,
        fg_clipped: p.waveform_for(wf_bg, WaveformInk::Peak),
        // r.md #41: 中央線は波形区間ごとではなく event 全幅に 1 度描く (下記)。
        // 区間ごとに任せると Slice の gap (= 音が鳴らない隙間) だけ中央線が
        // 途切れ、「描画が抜けている」 ように見えてしまう。
        baseline: None,
        channel_layout: ChannelLayout::Stack,
        render_mode: WaveformRenderMode::Auto,
        line_width_px: 1.0,
    };

    // 中央線 (無音の直線) を event 可視範囲の全幅に channel ごと 1 本。 Slice の
    // gap / ピッチで鳴り終わったあとの余りも「無音がそこにある」 と読める。
    {
        let n_ch = planes_borrowed.len().max(1);
        #[allow(clippy::cast_precision_loss)]
        let ch_h = event_rect.h / n_ch as f32;
        let base_color = p.grid_line.with_alpha(0.15);
        let baselines: Vec<LineSegment> = (0..n_ch)
            .map(|i| {
                #[allow(clippy::cast_precision_loss)]
                let y = event_rect.y + ch_h * (i as f32 + 0.5);
                LineSegment {
                    a: [event_rect.x, y],
                    b: [event_rect.x + event_rect.w, y],
                    color: base_color,
                }
            })
            .collect();
        ui.push_lines(LineBatch {
            segments: Arc::from(baselines),
            line_width_px: 1.0,
            clip_rect: Some(wf_area),
        });
    }

    // ----- 波形 (r.md #41: 全 mode 共通の span 列 1 経路) -----
    // engine と同じ時間写像 (`event_wave_spans`) が返す「鳴る拍区間 → source 範囲」
    // をそのまま区間として描く。 Slice のスライス配置 / gap、 Stretch の warp 区分
    // 線形、 逆再生、 ピッチで早く鳴り終わる Raw / Repitch を **すべて同じ経路** で
    // 表す (旧実装は `markers.len() >= 2` で分岐しており、 再生が marker を無視する
    // Raw / Repitch / Slice でも warp 形状を描いてしまっていた)。 LOD ピラミッドは
    // 素材のバッファに 1 つ (`AudioSourceBuffer::lod`) で、 区間を増やしても複製されない。
    // `event_rect` は hit-test / 選択枠の slot なので縮めない。
    s.wave_spans(event, buffer.sample_rate, tempo, wave_spans);
    let view_end_beat = s.start + s.len;
    let mut segs: Vec<WaveformSegment> = Vec::with_capacity(wave_spans.len());
    for sp in wave_spans.iter() {
        let b0 = event.event_start_in_clip_beats + sp.start_beat;
        let b1 = event.event_start_in_clip_beats + sp.end_beat;
        // view 外の区間は捨てる (可視部分の切り詰めは widget 側のカリングが行う)。
        if b1 <= s.start || b0 >= view_end_beat {
            continue;
        }
        let (x0, x1) = (s.x_exact(b0), s.x_exact(b1));
        let view = WaveformView {
            start_sample: sp.source_start,
            len_samples: sp.source_end.saturating_sub(sp.source_start).max(1),
            vertical_gain: app.cur.view.look.audio_editor_vertical_gain,
            reversed: sp.reversed,
        };
        segs.extend(WaveformSegment::from_span(x0, x1.max(x0 + 1.0), event_rect.y, event_rect.h, view, wf_area));
    }
    if !segs.is_empty() {
        let source = WaveformSource {
            samples: SampleSlices::Planar(planes_borrowed),
            valid_len: buffer.frames as usize,
            generation: buffer.generation(),
            sample_rate: buffer.sample_rate,
        };
        // scissor = wf_area。 zoom 中に画面外へ大きくはみ出す区間の pixel ループを
        // widget 側カリングで有界化する (旧手書きクリップ計算の置き換え)。
        ui.with_clip_rect(wf_area, |ui| {
            let _ = ui.waveform_segments_with_lod(
                ("audio_editor_wf", s.clip.id, idx),
                &buffer.lod,
                source,
                &segs,
                style,
            );
        });
    }

    // ----- r.md #41: slice 境界 (transient) マーカー -----
    // Slice mode は onset ごとに音が切り替わるので、 「どこで切れているか」 を
    // Ableton の Beats モード同様に縦線で示す。 warp marker (`loop_band` の空色・
    // 3px/1.5px) とは色 (`daw.slice_divider` の amber) と太さ (2.5px/1.0px) で区別する。
    // 可変背景 (波形) 上でも読めるよう極性固定の暗い `scrim` を backing に敷いて
    // 2 層で描く (`feedback_ui_indicator_contrast_on_variable_bg`)。
    if matches!(event.stretch_mode, common::model::StretchMode::Slice) && wave_spans.len() > 1 {
        // event 左端と一致する先頭スライスの頭は event 境界そのものなので出さない。
        // tempo 曲線で分割された継続 span (`head == false`) は音の切れ目ではない。
        // 密なスライス (長尺素材の onset は数百〜数千本) は縦線だけで領域が埋まり
        // 波形が読めなくなるので、 アレンジビューと同じ最小間隔で間引く。
        let event_x0 = s.x_of(event.event_start_in_clip_beats);
        let slice_xs = crate::widgets::thin_slice_dividers(
            wave_spans
                .iter()
                .filter(|sp| sp.head)
                .map(|sp| s.x_of(event.event_start_in_clip_beats + sp.start_beat))
                .filter(|x| (*x - event_x0).abs() > 0.5)
                .filter(|x| *x >= wf_area.x - 0.5 && *x <= wf_area.x + wf_area.w + 0.5),
        );
        if !slice_xs.is_empty() {
            let mut backing: Vec<LineSegment> = Vec::with_capacity(slice_xs.len());
            let mut bright: Vec<LineSegment> = Vec::with_capacity(slice_xs.len());
            for &x in &slice_xs {
                backing.push(LineSegment {
                    a: [x, event_rect.y],
                    b: [x, event_rect.y + event_rect.h],
                    color: p.scrim,
                });
                bright.push(LineSegment {
                    a: [x, event_rect.y],
                    b: [x, event_rect.y + event_rect.h],
                    color: app.theme.daw.slice_divider.with_alpha(0.85),
                });
            }
            ui.push_lines(LineBatch {
                segments: Arc::from(backing),
                line_width_px: 2.5,
                clip_rect: Some(s.line_clip()),
            });
            ui.push_lines(LineBatch {
                segments: Arc::from(bright),
                line_width_px: 1.0,
                clip_rect: Some(s.line_clip()),
            });
        }
    }

    // ----- B12-manual: warp marker 描画 + 手動編集 -----
    // 各 marker を locked_beat の x に縦線で描く。 可変な波形/背景上でも
    // 視認できるよう極性固定の `scrim` を backing (太) に敷き、 その上に
    // `loop_band` の空色 (細) を重ねる 2 層
    // (`feedback_ui_indicator_contrast_on_variable_bg`)。
    let marker_xs = s.markers(event);
    if !marker_xs.is_empty() {
        let mut backing: Vec<LineSegment> = Vec::with_capacity(marker_xs.len());
        let mut bright: Vec<LineSegment> = Vec::with_capacity(marker_xs.len());
        for &(_, x) in &marker_xs {
            backing.push(LineSegment {
                a: [x, event_rect.y],
                b: [x, event_rect.y + event_rect.h],
                color: p.scrim,
            });
            bright.push(LineSegment {
                a: [x, event_rect.y],
                b: [x, event_rect.y + event_rect.h],
                color: p.loop_band.with_alpha(0.92),
            });
        }
        ui.push_lines(LineBatch {
            segments: Arc::from(backing),
            line_width_px: 3.0,
            clip_rect: Some(s.line_clip()),
        });
        ui.push_lines(LineBatch {
            segments: Arc::from(bright),
            line_width_px: 1.5,
            clip_rect: Some(s.line_clip()),
        });
    }
}

/// event の枠。選択していなくても薄く出す (隣り合う片の境目と、掴める範囲が分かるように)。
/// `cut` = 左 / 右が表示範囲の外へ続いているか。その側の線は `clip` の外へ逃がす。
fn push_event_frame(ui: &mut Ui<'_, AppData>, rect: Rect, cut: (bool, bool), selected: bool, clip: Rect) {
    const OUT: f32 = 4.0;
    let p = ui.palette();
    let (border, border_width) =
        if selected { (p.selection_warm.with_alpha(0.85), 1.5) } else { (p.text_dim.with_alpha(0.45), 1.0) };
    let left = if cut.0 { OUT } else { 0.0 };
    let right = if cut.1 { OUT } else { 0.0 };
    ui.push_rect(RectCommand {
        rect: Rect { x: rect.x - left, w: rect.w + left + right, ..rect },
        fill: Color::TRANSPARENT,
        border,
        border_width,
        radius: [0.0; 4],
        clip_rect: Some(clip),
    });
}
