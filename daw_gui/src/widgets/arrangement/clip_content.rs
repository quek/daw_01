//! クリップの矩形の中に重ねる中身 (波形 / ノートのミニ表示)。アレンジのクリップ・ドラッグのゴースト・ランチャーと Mixer の
//! セルが、全部ここで描く。描く物は `content_build` が集める。

#![allow(clippy::too_many_arguments)]

use super::*;

/// MIDI mini-preview 用のノート 1 件 (widget 内描画に必要な最小フィールド)。
#[derive(Clone, Copy)]
pub(super) struct MidiNoteDraw {
    pub(super) pitch: u8,
    /// **content-local** 開始拍 (r.md #68。 窓の offset は [`ContentMap`] が持つ)。
    pub(super) start_beat: f64,
    pub(super) duration_beats: f64,
    pub(super) velocity: u8,
    /// `Note.muted` (鳴らない)。
    pub(super) muted: bool,
}

impl MidiNoteDraw {
    pub(super) fn of(n: &common::model::Note) -> Self {
        Self { pitch: n.pitch, start_beat: n.start_beat, duration_beats: n.duration_beats, velocity: n.velocity, muted: n.muted }
    }
}

/// clip 内の audio event 1 件ぶんの波形描画データ (r.md #41)。
///
/// `spans` は [`common::audio_render::event_wave_spans`] が返す「実際に鳴る
/// event-local 拍区間 → source 範囲」 の列。 engine と同じ時間写像なので、 これを
/// そのまま並べれば Slice のスライス配置 / gap も warp 区間も逆再生も正しく出る。
pub(super) struct AudioEventDraw {
    pub(super) buffer: Arc<AudioSourceBuffer>,
    /// 波形 widget の id 弁別子 (= `AudioEvent.id`、 未採番なら model index 由来)。
    pub(super) key: u64,
    /// event の **content-local** 開始拍 (複数 event / 分割 clip に対応)。
    /// r.md #68: 窓ローカルではなく content-local (= model の
    /// `AudioEvent::event_start_in_clip_beats` そのもの)。 窓の offset は
    /// [`ContentMap`] の原点側が持つ。
    pub(super) start_in_clip_beats: f64,
    /// event の長さ (拍)。 span が張られていない末尾 (= 鳴り終わったあと) を
    /// 無音ベースラインで示すのに使う。
    pub(super) len_beats: f64,
    pub(super) stretch_mode: common::model::StretchMode,
    pub(super) spans: Vec<common::audio_render::WaveSpan>,
}

/// clip rect 内に重ねる中身 (波形 / MIDI)。`&AppData` (model + audio cache) から 1 フレーム分だけ
/// 集めて heavy closure に move する (`Arc<AudioSourceBuffer>` は refcount clone で安価)。
pub(super) enum ClipContentDraw {
    /// clip 内の **全** audio event (旧実装は先頭 1 件だけを描いており、 分割 / glue で
    /// 複数 event になった clip は 2 件目以降が見えなかった)。
    Audio { events: Vec<AudioEventDraw> },
    /// r.md #68: `len_beats` (= clip の長さ) は持たない。 ノートの x 写像に clip 長を
    /// 使っていたのが「トリムなのに中身がストレッチ表示される」 の主因だった
    /// (ゴーストは drag 後の矩形 × drag 前の長さで描いていたので、 ちょうど
    /// time-stretch と pixel 一致する絵になっていた)。
    Midi { notes: Vec<MidiNoteDraw> },
}

/// S4b Phase C: 1 つの audio clip rect 内に波形を描く (旧 app 側 clip 波形 overlay の
/// widget 内版)。 `inset_top` はラベル帯と共有する [`clip_content_inset_top`] の値。
///
/// r.md #41: clip 内の **全 audio event** を、 それぞれ
/// [`common::audio_render::event_wave_spans`] が返す span 列で描く。 「content 拍 → x」 は
/// `map` 1 本で、 mode 別の分岐は持たない
/// (Slice のスライス配置 / gap、 warp 区間、 逆再生はすべて span 側の情報)。
/// span の無い区間 (= 無音) には薄いベースラインを引き、 Slice はスライス頭に
/// 区切り線を出す。
///
/// r.md #68: x 写像は [`ContentMap`] (= ビューのズーム) のみ。 旧実装は
/// `content.w / clip_len_beats` = 「インセット済み表示幅 ÷ クリップ長」 で、
/// (a) 波形がルーラーのグリッドと 2px ずれ、 (b) 原点が窓の左端だったため左端 drag で
/// 波形が掴んだ端に付いて滑っていた (確定時は `content_offset_beats += δ` で絶対時間に
/// 留まるので preview ≠ commit)。 clip 矩形は縦レイアウトと切り抜きにだけ使う。
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_clip_waveform_inner<M: ?Sized + 'static>(
    hctx: &mut HeavyCtx<'_, '_, M>,
    key: ClipKey,
    clip_rect: Rect,
    // content-local 拍 → 画面 x (clip の表示幅には依存しない)。
    map: ContentMap,
    events: &[AudioEventDraw],
    is_selected: bool,
    lanes: Rect,
    inset_top: f32,
    // r.md #45: この clip が実際に塗られている色 (`clip_effective_fill`)。
    // 波形色をここからの auto-contrast で選ぶ。
    clip_bg: Color,
    style: &ArrangementStyle,
    // waveform widget の id 弁別子。 base 描画 (content path) は `"audio_clip_wf"`、 drag ghost や別の面は
    // 別 tag を渡す。 波形の線は id ごとに覚えるので、 同一 (track, clip) の波形を 1 フレームで 2 度描く
    // (元 clip + ghost) 場合に同 id だと、 毎フレーム組み直しになる。
    wf_id_tag: &'static str,
) {
    use daw_ui_renderer::{LineBatch, LineSegment};

    let p = hctx.palette();
    let inset_lr: f32 = 2.0;
    let content = Rect {
        x: clip_rect.x + inset_lr,
        y: clip_rect.y + inset_top,
        w: (clip_rect.w - inset_lr * 2.0).max(0.0),
        h: (clip_rect.h - inset_top - inset_lr).max(0.0),
    };
    if content.w <= 0.0
        || content.h <= 0.0
        || !map.px_per_beat.is_finite()
        || map.px_per_beat <= 0.0
        || events.is_empty()
    {
        return;
    }
    // 波形の scissor = clip の中身領域 ∩ lanes (widget 側のセグメントカリングも
    // この rect を使うので、 画面外にはみ出す span の pixel ループが有界になる)。
    let cx0 = content.x.max(lanes.x);
    let cy0 = content.y.max(lanes.y);
    let cx1 = (content.x + content.w).min(lanes.x + lanes.w);
    let cy1 = (content.y + content.h).min(lanes.y + lanes.h);
    if cx1 <= cx0 || cy1 <= cy0 {
        return;
    }
    let scissor = Rect { x: cx0, y: cy0, w: cx1 - cx0, h: cy1 - cy0 };

    // r.md #45: 波形色は clip の実塗り色からの auto-contrast (固定ブルーだと
    // 明るい clip 色の上で消えていた)。 alpha は従来どおり選択で少し濃く。
    let (base_fg, fg_clipped) = waveform_colors_for(p, clip_bg, style.bg, is_selected);
    let fg = base_fg.with_alpha(if is_selected { 0.95 } else { WAVEFORM_ALPHA });
    let wstyle = WaveformStyle {
        fg,
        fg_clipped,
        baseline: None,
        channel_layout: ChannelLayout::Overlay,
        render_mode: WaveformRenderMode::Auto,
        line_width_px: 1.0,
    };
    // 無音区間のベースライン (= 波形が 0 の直線) と slice 区切り線。
    // clip 色はユーザーが任意色に設定できる可変背景なので、 中央線も区切り線も
    // 暗い backing + 明色の 2 層で描く (`feedback_ui_indicator_contrast_on_variable_bg`)。
    // 単層だと明るい clip 色 (既定パレットの黄 / アンバー等) の上で消え、
    // 「隙間があるのか描画が抜けているのか」 が判別できなくなる。
    // r.md #48: 裏打ちは「常に暗い」 ことが意味そのものなので極性固定の `scrim`
    // (テーマを切り替えても反転しない)。 濃さだけは線の役割ごとに call site で決める。
    let silent_color = fg.with_alpha(0.85);
    let backing_color = p.scrim.with_alpha(0.55);
    let mid_y = content.y + content.h * 0.5;
    let mut silent_backing: Vec<LineSegment> = Vec::new();
    let mut silent: Vec<LineSegment> = Vec::new();
    let mut div_backing: Vec<LineSegment> = Vec::new();
    let mut div_bright: Vec<LineSegment> = Vec::new();

    hctx.with_clip_rect(scissor, |hctx| {
        for ev in events {
            let x_at = |beat: f64| map.x(ev.start_in_clip_beats + beat);
            let x_at_f64 = |beat: f64| map.x_f64(ev.start_in_clip_beats + beat);
            let ev_x0 = x_at(0.0);
            let mut segs: Vec<WaveformSegment> = Vec::with_capacity(ev.spans.len());
            let show_dividers = ev.spans.len() > 1
                && matches!(ev.stretch_mode, common::model::StretchMode::Slice);
            let mut divider_xs: Vec<f32> = Vec::new();
            let mut prev_end_x: Option<f32> = None;
            let mut push_silent = |x0: f32, x1: f32| {
                silent_backing.push(LineSegment {
                    a: [x0, mid_y],
                    b: [x1, mid_y],
                    color: backing_color,
                });
                silent.push(LineSegment {
                    a: [x0, mid_y],
                    b: [x1, mid_y],
                    color: silent_color,
                });
            };
            for sp in &ev.spans {
                let x0 = x_at(sp.start_beat);
                let x1 = x_at(sp.end_beat);
                // 区間は f64 の端のまま scissor へ切り詰める (高倍率で端が画面から遠いと、f32 の
                // Rect に入れた時点で丸まり波形が横にずれる)。1px 未満のスライスも「そこに音が
                // ある」 ことは描く (0 幅だと消える)。
                let (fx0, fx1) = (x_at_f64(sp.start_beat), x_at_f64(sp.end_beat));
                let view = WaveformView {
                    start_sample: sp.source_start,
                    len_samples: sp.source_end.saturating_sub(sp.source_start).max(1),
                    vertical_gain: 1.0,
                    reversed: sp.reversed,
                };
                segs.extend(WaveformSegment::from_span(fx0, fx1.max(fx0 + 1.0), content.y, content.h, view, scissor));
                if let Some(pe) = prev_end_x
                    && x0 > pe + 0.5
                {
                    push_silent(pe, x0);
                }
                // 区切り線は「スライスとスライスの間」 に出す。 tempo 曲線で分割された
                // 継続 span (`head == false`) は音の切れ目ではないので対象外。
                // event 左端と一致する先頭スライスの頭は clip 境界そのものなので出さない。
                if show_dividers && sp.head && (x0 - ev_x0).abs() > 0.5 {
                    divider_xs.push(x0);
                }
                prev_end_x = Some(x1);
            }
            // 密なスライスは線だけで領域が埋まるので間引く (audio editor と同規約)。
            for x in crate::widgets::thin_slice_dividers(divider_xs) {
                div_backing.push(LineSegment {
                    a: [x, content.y],
                    b: [x, content.y + content.h],
                    color: p.scrim.with_alpha(0.65),
                });
                div_bright.push(LineSegment {
                    a: [x, content.y],
                    b: [x, content.y + content.h],
                    color: style.slice_divider_color,
                });
            }
            // event 冒頭 / 末尾の無音 (= 最初の trigger 前 / 鳴り終わり後) もベースラインで示す。
            let ev_x1 = x_at(ev.len_beats);
            let first_x0 = ev.spans.first().map(|sp| x_at(sp.start_beat));
            if let (Some(first), Some(last)) = (first_x0, prev_end_x) {
                if first > ev_x0 + 0.5 {
                    push_silent(ev_x0, first);
                }
                if ev_x1 > last + 0.5 {
                    push_silent(last, ev_x1);
                }
            }
            if segs.is_empty() {
                continue;
            }
            // SampleSlices::Planar 用の &[&[f32]] (毎フレーム alloc は GUI 描画 path なので許容)。
            let planes_borrowed: Vec<&[f32]> =
                ev.buffer.samples.iter().map(Vec::as_slice).collect();
            let source = WaveformSource {
                samples: SampleSlices::Planar(&planes_borrowed),
                valid_len: ev.buffer.frames as usize,
                generation: ev.buffer.generation(),
                sample_rate: ev.buffer.sample_rate,
            };
            let _ = hctx.waveform_segments_with_lod(
                (wf_id_tag, key.track_id, key.clip_id, ev.key),
                &ev.buffer.lod,
                source,
                &segs,
                wstyle,
            );
        }
        if !silent.is_empty() {
            hctx.push_lines(LineBatch {
                segments: Arc::<[LineSegment]>::from(silent_backing),
                line_width_px: 2.0,
                clip_rect: None,
            });
            hctx.push_lines(LineBatch {
                segments: Arc::<[LineSegment]>::from(silent),
                line_width_px: 1.0,
                clip_rect: None,
            });
        }
        // 可変背景 (clip 色 / 波形) 上でも読めるよう暗い backing + 明色の 2 層
        // (`feedback_ui_indicator_contrast_on_variable_bg`)。 warp marker
        // (audio editor の空色 3px/1.5px) とは色・太さで区別する。
        if !div_backing.is_empty() {
            hctx.push_lines(LineBatch {
                segments: Arc::<[LineSegment]>::from(div_backing),
                line_width_px: 2.0,
                clip_rect: None,
            });
            hctx.push_lines(LineBatch {
                segments: Arc::<[LineSegment]>::from(div_bright),
                line_width_px: 1.0,
                clip_rect: None,
            });
        }
    });
}

/// これより低いミュートのノートには斜線を引かない (線が点にしか見えない)。塗りの薄さだけで見分ける。
const MUTED_NOTE_HATCH_MIN_H: f32 = 5.0;

/// S4b Phase C: 1 つの MIDI clip rect 内にノートプレビューを描く (旧 app 側
/// 旧 app 側 clip MIDI overlay の widget 内版、 共有 `inset_top`)。`clip_bg` は clip の実効塗り色
/// (selected なら `clip_selected_fill`)、 ノート色は背景輝度から auto-contrast で選ぶ。
///
/// r.md #68: 横方向の写像は [`ContentMap`] (= ビューのズーム) だけ。 clip 矩形は
/// (a) 縦レイアウト (pitch レンジ) と (b) 左右の切り抜きにしか使わない。 旧実装の
/// `view_rect.w / clip_len_beats` は「表示幅 ÷ クリップ長」 そのもので、 ドラッグ
/// ゴーストがこれに drag 前の長さを渡していたためトリム中に time-stretch の絵になっていた。
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_clip_midi_inner<M: ?Sized + 'static>(
    hctx: &mut HeavyCtx<'_, '_, M>,
    clip_rect: Rect,
    notes: &[MidiNoteDraw],
    map: ContentMap,
    clip_bg: Color,
    style: &ArrangementStyle,
    lanes_x: f32,
    inset_top: f32,
) {
    if notes.is_empty() {
        return;
    }
    let p = hctx.palette();
    let inset_lr: f32 = 2.0;
    let inset_bottom: f32 = 2.0;
    let view_rect = Rect {
        x: clip_rect.x + inset_lr,
        y: clip_rect.y + inset_top,
        w: (clip_rect.w - inset_lr * 2.0).max(0.0),
        h: (clip_rect.h - inset_top - inset_bottom).max(0.0),
    };
    if view_rect.w <= 0.0 || view_rect.h <= 0.0 {
        return;
    }
    let visible_left = lanes_x.max(view_rect.x);
    let visible_right = view_rect.x + view_rect.w;
    if visible_right <= visible_left {
        return;
    }
    let mut min_pitch: u8 = 127;
    let mut max_pitch: u8 = 0;
    for n in notes {
        if n.pitch < min_pitch {
            min_pitch = n.pitch;
        }
        if n.pitch > max_pitch {
            max_pitch = n.pitch;
        }
    }
    let pad: u8 = 2;
    let min_p = min_pitch.saturating_sub(pad);
    let max_p = max_pitch.saturating_add(pad).min(127);
    // 音の行の数 (両端を含む。番号 0 が最低音だと下の余白が無いので、その音の行も要る)。
    let pitch_span = (i32::from(max_p) - i32::from(min_p) + 1) as f32;
    // 位置は音域の全部が収まる間隔で取る (低い行で 1px に切り上げた高さで並べると、低い音が下へはみ出して消える)。
    let step = view_rect.h / pitch_span;
    let row_h = step.max(1.0);
    let effective_bg = daw_ui_core::color::composite_over(clip_bg, style.bg);
    // r.md #48: ノートが乗るのはユーザー着色の clip = 可変背景なので、テーマ従属の `text`
    // ではなく極性固定インク (`ink_for`)。 ライトテーマでも「明 clip には暗ノート」 が保たれる。
    let base_fill = p.ink_for(effective_bg);
    for n in notes {
        let nx = map.x(n.start_beat);
        let nw = map.w(n.duration_beats).max(1.0);
        let drawn_x = nx.max(visible_left);
        let drawn_x_end = (nx + nw).min(visible_right);
        if drawn_x_end <= drawn_x {
            continue;
        }
        let row_from_top = (i32::from(max_p) - i32::from(n.pitch)).clamp(0, pitch_span as i32) as f32;
        let ny = view_rect.y + row_from_top * step;
        if ny + row_h <= view_rect.y || ny >= view_rect.y + view_rect.h {
            continue;
        }
        let mut fill = base_fill;
        let v = (f32::from(n.velocity) / 127.0).clamp(0.0, 1.0);
        fill.a = 0.5 + v * 0.5;
        // 鳴らないノートはピアノロールと同じ見分け方 (薄い塗り + 斜線)。
        if n.muted {
            fill = muted_dim_fill(fill);
        }
        let r = Rect {
            x: drawn_x,
            y: ny,
            w: (drawn_x_end - drawn_x).max(1.0),
            h: row_h.max(1.0),
        };
        hctx.push_rect(RectCommand {
            rect: r,
            fill,
            border: Color::TRANSPARENT,
            border_width: 0.0,
            radius: [0.0; 4],
            clip_rect: None,
        });
        if n.muted && r.h >= MUTED_NOTE_HATCH_MIN_H {
            push_muted_hatch(
                hctx,
                r,
                r,
                style.clip_muted_hatch_color,
                style.clip_muted_hatch_spacing_px,
                style.clip_muted_hatch_width_px,
            );
        }
    }
}
