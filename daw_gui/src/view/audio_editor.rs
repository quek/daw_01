//! Audio Editor: 音声クリップの中の片を、波形の上で編集する (エディタの段のクリップのタブ)。
//!
//! 座標は [`surface`]、片の描画は [`events`]、ポインタの操作は [`pointer`]。編集の規則は `docs/plan_audio_clip.md` §3.10 と
//! `docs/plan_range_selection.md` §8.1、処理は `handler::audio_range` / `handler::audio_editor`。

mod events;
mod pointer;
mod surface;

use std::sync::Arc;

use common::model::{TimedEvent, same_beat, span_within, spans_overlap};
use daw_ui_core::{Edit, Ui};
use daw_ui_renderer::{Color, LineBatch, LineSegment, Rect, RectCommand};

use crate::app::{AppData, AppEvent, MIN_AUDIO_EDITOR_VIEW_LEN_BEATS};
use crate::event_launcher::LauncherCellKey;
use crate::view::clip_ruler;
use pointer::Preview;
use surface::Surface;

pub fn draw(app: &AppData, ui: &mut Ui<'_, AppData>, area: Rect) {
    // Audio Editor の面はパレットのクローム面 (panel)。 この上に載る文字は
    // 可変背景ではないので極性固定インクではなく `p.text` で正しい。
    let p = &app.theme.core;
    ui.panel("audio_editor_bg", area, p.panel, 0.0);

    // 開いている clip を解決。 audio_editor_clip がセットされていない、
    // または範囲外 / 非 audio なら placeholder を出して return (= clip
    // が削除された / Undo で消えた場合の防御)。
    let target = match app.cur.peph.audio_editor_clip {
        Some(t) => t,
        None => {
            ui.label_at(
                "audio_editor_empty",
                "クリップが選ばれていません",
                area.x + 12.0,
                area.y + 18.0,
                12.0,
                p.text,
            );
            return;
        }
    };
    let Some(track) = app.cur.song_doc.song().track_by_id(target.track_id) else {
        return;
    };
    let Some(clip) = track.clip_by_id(target.clip_id) else {
        return;
    };
    let Some(common::model::ClipContent::Audio(audio)) =
        app.cur.song_doc.song().clip_contents.get(&clip.content_id)
    else {
        return;
    };

    // ----- Header (clip 名 + length + close button) -------------------
    let (pad, header_h, ruler_h) = (clip_ruler::PAD, clip_ruler::HEADER_H, clip_ruler::RULER_H);
    let name = match app.cur.song_doc.song().content_name(clip.content_id) {
        "" => "音声クリップ",
        name => name,
    };
    if clip_ruler::draw_header(app, ui, "audio_editor", area, name, clip.length_beats) {
        ui.push_edit(Edit::mutate(|app: &mut AppData| app.handle_event(AppEvent::CloseAudioEditor)));
    }

    // ----- View state (scroll / zoom) ------------------------------------
    // 表示の開始と幅 (`AppData::audio_editor_view_state`) は、記憶が無ければクリップ全体。wheel handler が
    // SetAudioEditorScroll / SetAudioEditorZoom を発火すると記憶ができる。描画前に clamp し直して視覚的に無効値を
    // 防ぐ (= clip が縮んだ等で view が clip 外に飛び出すケース)。
    // 軸 (content-local) と clamp の規則は `AppData::audio_editor_view` が持つ。
    let (view_start_beat, view_len_beats) = app.audio_editor_view(clip);

    // ----- Ruler (MIDI エディタ同様、 song 全体の絶対 bar 番号を表示) -
    // viewport は view_start_beat .. view_start_beat + view_len_beats を
    // sample 単位に換算 (clip.start_beat 加算で song 絶対座標)。 zoom
    // 中も bar 番号は曲全体基準で表示される。
    let ruler_rect = Rect {
        x: area.x + pad,
        y: area.y + header_h,
        w: (area.w - pad * 2.0).max(0.0),
        h: ruler_h,
    };
    let ruler_view = clip_ruler::RulerView {
        start_song: clip.content_to_song_beat(view_start_beat),
        len_beats: view_len_beats,
        pad: 0.0,
    };
    let snap = crate::view::snap::editor_snap_config(app);
    clip_ruler::draw(
        app,
        ui,
        ("audio_editor", target.track_id, target.clip_id),
        ruler_rect,
        ruler_view,
        snap,
        if app.cur.song_doc.song().is_session_clip(target) {
            let window = (clip.start_beat, clip.start_beat + clip.length_beats);
            clip_ruler::RulerTarget::Cell { cell: LauncherCellKey::Track(target), window }
        } else {
            clip_ruler::RulerTarget::Song
        },
    );

    // ----- Waveform area --------------------------------------------
    let wf_area = Rect {
        x: area.x + pad,
        y: area.y + header_h + ruler_h + 4.0,
        w: (area.w - pad * 2.0).max(0.0),
        h: (area.h - header_h - ruler_h - 4.0 - 24.0).max(0.0),
    };
    if wf_area.w <= 0.0 || wf_area.h <= 0.0 {
        return;
    }

    // 波形の無い所 (無音・event の隙間) も編集面だと分かるように、地とグリッドを敷く。
    let grid_style = crate::widgets::arrangement::ArrangementStyle::from_theme(&app.theme);
    clip_ruler::draw_grid(app, ui, "audio_editor", wf_area, ruler_view, snap, &grid_style);

    if audio.events.is_empty() {
        ui.label_at("audio_editor_no_event", "音声が入っていません", wf_area.x + 4.0, wf_area.y + 8.0, 11.0, p.text);
    }
    let zoom_view = clip_ruler::ZoomView {
        start: view_start_beat,
        len: view_len_beats,
        origin: clip.content_offset_beats,
        total: clip.length_beats.max(MIN_AUDIO_EDITOR_VIEW_LEN_BEATS),
        min_len: app.clip_editor_min_view_len(wf_area.w),
    };
    let s = Surface { app, target, clip, audio, area: wf_area, start: view_start_beat, len: view_len_beats, snap };
    wheel(ui, &s, zoom_view);

    let preview = pointer::handle(ui, &s);
    let range = match preview {
        Some(Preview::Range(span)) => Some(span).filter(|(lo, hi)| hi > lo),
        Some(Preview::Edited { range: Some(span), .. }) => Some(span),
        _ => app.audio_range().map(|(_, span)| span),
    };
    // 伸縮と warp marker は、引いている間も離した後の波形を描く。
    let edited = match &preview {
        Some(Preview::Edited { song, .. }) => song.clip_by_key(target).zip(song.content_by_key(target)),
        _ => None,
    };
    let s = match edited {
        Some((clip, common::model::ClipContent::Audio(audio))) => Surface { clip, audio, ..s },
        _ => s,
    };
    let clip = s.clip;
    let window = clip.content_window();
    let tempo = s.tempo();
    let mut wave_spans = Vec::new();
    for (idx, event, piece) in s.pieces() {
        // 見えている分が範囲に丸ごと入る片だけを、選んだ片として光らせる (途中まで掛かった片は、範囲の帯が示す)。
        let shown = (event.start().max(window.0), event.end().min(window.1));
        let selected = range.is_some_and(|span| span_within(shown, span));
        events::draw(ui, &s, (idx, event, piece), selected, grid_style.automation_lane_bg, (&tempo, &mut wave_spans));
    }
    // 重なった片に隠れないよう、範囲と予告は全部の片の後に描く。
    if let Some(span) = range {
        draw_range(ui, &s, span, (grid_style.time_range_fill, grid_style.time_range_edge));
    }
    if let Some(preview) = &preview {
        draw_preview(ui, &s, preview);
    }
    pointer::context_menu(ui, &s);

    // ファイルのドロップは、落とした所に足す (先頭の 1 本だけ)。
    if let Some(drop) = ui.take_file_drop_in_rect(wf_area)
        && let Some(path) = drop.paths.into_iter().next()
    {
        let position_in_clip_beats = s.beat_at(drop.position.0.max(wf_area.x));
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            app.handle_event(AppEvent::AddAudioEventFromFile { clip: target, path, position_in_clip_beats });
        }));
    }

    publish_hover(ui, &s);
    draw_playhead(ui, &s);
    draw_source_info(app, ui, audio, app.audio_editor_anchor_event(), Rect { x: area.x + pad, y: area.y + area.h - 18.0, w: area.w - pad * 2.0, h: 12.0 });

    let press = Rect { y: ruler_rect.y, h: wf_area.y + wf_area.h - ruler_rect.y, ..wf_area };
    if let Some((view_start_beat, view_len_beats)) = zoom_view.drag(ui, "audio_editor", press, wf_area) {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            app.handle_event(AppEvent::SetAudioEditorZoom { view_start_beat, view_len_beats });
        }));
    }
}

/// 素 = 横スクロール (`Shift` で 3 倍) / `Ctrl` = ポインタの拍を保つ横ズーム / `Alt` = 波形の縦の拡大 (音は変えない)。
fn wheel(ui: &mut Ui<'_, AppData>, s: &Surface<'_>, zoom: clip_ruler::ZoomView) {
    let pointer = ui.pointer();
    let Some((px, _)) = pointer.pos.filter(|&(x, y)| s.area.contains(x, y)) else { return };
    let (sx, sy) = pointer.scroll_delta;
    if sy.abs() <= 0.001 && sx.abs() <= 0.001 {
        return;
    }
    let m = pointer.modifiers;
    if m.ctrl {
        let frac = f64::from(((px - s.area.x) / s.area.w).clamp(0.0, 1.0));
        let (view_start_beat, view_len_beats) = zoom.wheel(sy, frac);
        if (view_len_beats - s.len).abs() > 1e-6 {
            ui.push_edit(Edit::mutate(move |app: &mut AppData| {
                app.handle_event(AppEvent::SetAudioEditorZoom { view_start_beat, view_len_beats });
            }));
        }
    } else if m.alt {
        let factor = ((sx + sy) * 0.01).exp();
        if (factor - 1.0).abs() > 1e-6 {
            ui.push_edit(Edit::mutate(move |app: &mut AppData| {
                let gain = &mut app.cur.view.look.audio_editor_vertical_gain;
                *gain = (*gain * factor).clamp(0.25, 16.0);
            }));
        }
    } else {
        // ピアノロールと同じ符号 (上へ回すと、前の拍へ)。
        let speed = if m.shift { 3.0 } else { 1.0 };
        let to = s.start - f64::from(sx + sy) * s.beats_per_px() * speed;
        let to = to.clamp(zoom.origin, zoom.origin + (zoom.total - zoom.len).max(0.0));
        if !same_beat(to, s.start) {
            ui.push_edit(Edit::mutate(move |app: &mut AppData| app.handle_event(AppEvent::SetAudioEditorScroll(to))));
        }
    }
}

/// 選択範囲の帯 (アレンジの時間範囲と同じ見た目)。
fn draw_range(ui: &mut Ui<'_, AppData>, s: &Surface<'_>, (lo, hi): (f64, f64), (fill, edge): (Color, Color)) {
    let (left, right) = (s.area.x, s.area.x + s.area.w);
    let (x0, x1) = (s.x_of(lo), s.x_of(hi));
    let (a, b) = (x0.max(left), x1.min(right));
    if b <= a {
        return;
    }
    let mut rect = |x: f32, w: f32, fill: Color| {
        ui.push_rect(RectCommand {
            rect: Rect { x, w, ..s.area },
            fill,
            border: Color::TRANSPARENT,
            border_width: 0.0,
            radius: [0.0; 4],
            clip_rect: Some(s.area),
        });
    };
    rect(a, b - a, fill);
    // 画面の外へ続いている側には、端の線を引かない。
    if x0 >= left {
        rect(x0, 1.0, edge);
    }
    if x1 <= right + 0.5 {
        rect(x1 - 1.0, 1.0, edge);
    }
}

/// 引いている間の予告。掴んでいる物は選択と同じ warm (波形の寒色と、どちらのテーマでも分かれる)。
fn draw_preview(ui: &mut Ui<'_, AppData>, s: &Surface<'_>, preview: &Preview) {
    let warm = ui.palette().selection_warm.with_alpha(0.85);
    let (top, bottom) = (s.area.y, s.area.y + s.area.h);
    let vertical = |x: f32, color| LineSegment { a: [x, top], b: [x, bottom], color };
    let (segments, line_width_px) = match *preview {
        Preview::Range(_) => return,
        Preview::Line { beat, marker: true } | Preview::Edited { beat, marker: true, .. } => (vec![vertical(s.x_of(beat), ui.palette().loop_band.with_alpha(0.6))], 1.5),
        Preview::Line { beat, marker: false } | Preview::Edited { beat, marker: false, .. } => (vec![vertical(s.x_of(beat), warm)], 2.0),
        Preview::Move { span, delta } => {
            let moving = s.audio.events.iter().map(|e| (e.start(), e.end())).filter(|&e| spans_overlap(e, span));
            let outline = |(a, b): (f64, f64)| {
                let (x0, x1) = (s.x_of(a.max(span.0) + delta), s.x_of(b.min(span.1) + delta));
                let across = |y: f32| LineSegment { a: [x0, y], b: [x1, y], color: warm };
                [vertical(x0, warm), vertical(x1, warm), across(top), across(bottom)]
            };
            (moving.flat_map(outline).collect(), 2.0)
        }
    };
    ui.push_lines(LineBatch { segments: Arc::from(segments), line_width_px, clip_rect: Some(s.line_clip()) });
}

/// `E` / 貼り付けが使うポインタの拍 (中身の拍、クリップの窓まで) と、`Shift+E` のグリッドを決める倍率を写す。
fn publish_hover(ui: &mut Ui<'_, AppData>, s: &Surface<'_>) {
    let (lo, hi) = s.clip.content_window();
    let hover = ui.pointer().pos.filter(|&(x, y)| s.area.contains(x, y)).map(|(x, _)| s.beat_at(x).clamp(lo, hi));
    if s.app.cur.peph.audio_editor_hover_beat_in_clip != hover {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| app.cur.peph.audio_editor_hover_beat_in_clip = hover));
    }
    let zoom_x = s.zoom_x();
    if s.app.cur.peph.audio_editor_zoom_x.to_bits() != zoom_x.to_bits() {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| app.cur.peph.audio_editor_zoom_x = zoom_x));
    }
}

/// 再生位置の線。セルを開いているときはセル内の位相 (r.md #87)。
fn draw_playhead(ui: &mut Ui<'_, AppData>, s: &Surface<'_>) {
    let Some(at) = s.app.editor_playhead_beat(s.target).map(|beat| s.clip.song_to_content_beat(beat)) else { return };
    if at < s.start || at >= s.start + s.len {
        return;
    }
    let (x, color) = (s.x_of(at), s.app.theme.daw.playhead.with_alpha(0.9));
    ui.push_lines(LineBatch {
        segments: Arc::from(vec![LineSegment { a: [x, s.area.y], b: [x, s.area.y + s.area.h], color }]),
        line_width_px: 1.5,
        clip_rect: Some(s.line_clip()),
    });
}

/// 選択中 (無ければ先頭) の event の音源の情報を下端に出す。
fn draw_source_info(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    audio: &common::model::AudioContent,
    anchor_idx: Option<usize>,
    rect: Rect,
) {
    use common::model::AudioSourcePath;
    let Some(event) = anchor_idx.and_then(|i| audio.events.get(i)).or(audio.events.first()) else { return };
    let Some(source) = app.cur.song_doc.song().media.audio_sources.get(&event.source_id) else { return };
    let path = match &source.path {
        AudioSourcePath::ProjectRelative(p) | AudioSourcePath::Absolute(p) => p.display().to_string(),
        AudioSourcePath::Generated { id } => format!("生成した音声 #{id}"),
    };
    let channels = channels_text(source.channels);
    #[allow(clippy::cast_precision_loss)]
    let secs = source.frames as f64 / f64::from(source.sample_rate.max(1));
    let pieces = if audio.events.len() > 1 { format!("  ·  このクリップに {} 片", audio.events.len()) } else { String::new() };
    let text = format!("{path}  ·  {secs:.1} 秒  ·  {} Hz  ·  {channels}{pieces}", source.sample_rate);
    ui.label_at_clipped("audio_editor_meta", &text, rect, 10.0, app.theme.core.text_dim);
}

/// チャンネル数の表示名。
pub(crate) fn channels_text(channels: u16) -> String {
    match channels {
        1 => "モノラル".into(),
        2 => "ステレオ".into(),
        n => format!("{n} ch"),
    }
}
