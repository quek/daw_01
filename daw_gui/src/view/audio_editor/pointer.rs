//! Audio Editor の波形の面のポインタ操作 (`docs/plan_range_selection.md` §3.1)。アレンジのクリップと同じ:
//! 片の上端の帯 = 移動 (`Ctrl` で写し)、両端 = 長さ (`Shift` で伸縮)、波形の上 = 範囲。`Alt` を押して始めると、どこからでも範囲。
//! 範囲の端は、`Shift` を押して始めると掴める (範囲の音の伸縮)。
//!
//! 波形の上のダブルクリックか `Alt`+クリックは warp marker を足す (marker の上なら消す)。

use common::model::{AudioEvent, Song, TakeEdge, TimedEvent, spans_overlap};
use common::snap::CLICK_SLOP_PX;
use daw_ui_core::widgets::edge_scroll::{EdgeScrollCfg, drag_edge_scroll};
use daw_ui_core::{CursorIcon, DragKind, Edit, Modifiers, NearestHit, Ui, WidgetId};

use super::surface::{GRIP_W, Surface};
use crate::app::{AppData, AppEvent, AudioEventTrimSide};
use crate::event_audio_editor::AudioEditorEvent;
use crate::state::RangeEnd;

/// warp marker の当たり帯の半幅 (px)。
const MARKER_HIT_HALF_W: f32 = 5.0;

/// 押した所。片は id で持つ (引いている間に番号が変わっても、別の片を動かさない)。
#[derive(Clone, Copy, PartialEq)]
enum Zone {
    Trim { event: u32, side: AudioEventTrimSide },
    /// 選択範囲の端 (`Shift` を押して始めたときだけ)。
    RangeEdge(TakeEdge),
    Strip { event: u32 },
    Marker { event: u32, marker: usize },
    /// 波形の上か、片の無い所。
    Wave,
}

#[derive(Clone, Copy)]
struct Grab {
    zone: Zone,
    /// 押した所の中身の拍 (引いている間に画面が送られても動かない)。
    anchor: f64,
    /// クリックの遊びを越えて動かしたか。越えたら、元の所へ戻してもクリックにはしない。
    moved: bool,
    /// 離す前の修飾キー (離したフレームでは、先に離れていることがある)。
    held: Modifiers,
}

#[derive(Default)]
struct PointerState {
    grab: Option<Grab>,
    /// 直前の操作が、修飾の無いクリックか (ダブルクリックの 1 度目になれるか)。
    clicked: bool,
}

/// 引いている間の予告 (中身の拍)。
pub(super) enum Preview {
    Move { span: (f64, f64), delta: f64 },
    /// 編集した後の中身 (`song` = [`Song::audio_scratch`])。`beat` = 引いている端か warp marker、`range` = 編集した後の選択範囲。
    Edited { song: Box<Song>, range: Option<(f64, f64)>, beat: f64, marker: bool },
    /// 縦線 (長さを変える端 / warp marker)。
    Line { beat: f64, marker: bool },
    Range((f64, f64)),
}

fn emit(ui: &mut Ui<'_, AppData>, event: AppEvent) {
    ui.push_edit(Edit::mutate(move |app: &mut AppData| app.handle_event(event)));
}

pub(super) fn handle(ui: &mut Ui<'_, AppData>, s: &Surface<'_>) -> Option<Preview> {
    // メニューの項目を押したクリックは、背景にも届く。
    if ui.has_open_popups() && ui.pointer().primary_just_pressed {
        return None;
    }
    let wid = WidgetId::ROOT.child((b"audio_editor_pointer", s.target.track_id, s.target.clip_id));
    // Esc で取りやめる (離すまでの残りのフレームは、掴んだ物が無いので何もしない)。
    if ui.drag_cancel_requested() {
        ui.widget_state::<PointerState>(wid).grab = None;
    }
    // 速いクリックは、押すのと離すのが同じフレームに届く。
    let up = ui.pointer().primary_just_released;
    let Some(drag) = ui.take_drag_in_rect(("audio_editor", s.target.track_id, s.target.clip_id), s.area) else {
        hover_cursor(ui, s);
        return None;
    };
    let mut grab = if drag.kind == DragKind::Started {
        let zone = zone_at(s, drag.anchor, drag.start_modifiers);
        press(ui, s, zone, drag.start_modifiers);
        Grab { zone, anchor: s.beat_at(drag.anchor.0), moved: false, held: drag.start_modifiers }
    } else {
        ui.widget_state::<PointerState>(wid).grab?
    };
    let raw = s.beat_at(drag.current.0) - grab.anchor;
    grab.moved |= (raw / s.beats_per_px()).abs() >= f64::from(CLICK_SLOP_PX);
    let released = drag.kind == DragKind::Released || up;
    if drag.kind != DragKind::Released {
        grab.held = drag.modifiers;
    }
    let state = ui.widget_state::<PointerState>(wid);
    state.grab = (!released).then_some(grab);
    let clicks = released && !grab.moved && grab.held == Modifiers::default();
    let second = clicks && state.clicked;
    if released {
        state.clicked = clicks;
    }
    set_zone_cursor(ui, grab.zone);

    let preview = if grab.moved { preview(s, grab, raw) } else { None };
    if released {
        let doubled = second && ui.take_double_click_in_rect(s.area).is_some();
        release(ui, s, grab, raw, doubled);
        // 編集が効くのは次のフレームから。それまで元の波形に戻さない。
        return preview.filter(|p| matches!(p, Preview::Edited { .. }));
    }
    if !grab.moved {
        return None;
    }
    let (dx, _) = drag_edge_scroll(Some(drag.anchor), Some(drag.current), s.area, EdgeScrollCfg::default(), true, false);
    if dx != 0.0 {
        let to = s.start + f64::from(dx) * s.beats_per_px();
        // 運んでいるだけなので、再生の追従は解かない。
        ui.push_edit(Edit::mutate(move |app: &mut AppData| app.set_audio_editor_scroll(to)));
        ui.request_redraw();
    }
    preview
}

fn zone_at(s: &Surface<'_>, (x, y): (f32, f32), held: Modifiers) -> Zone {
    // 伸縮の `Alt` は、吸着を外すだけ。
    if held.alt && !held.shift {
        return Zone::Wave;
    }
    let range_edge = if held.shift { range_edge_at(s, x) } else { None };
    if let Some((edge, true)) = range_edge {
        return Zone::RangeEdge(edge);
    }
    let trim = |event: &AudioEvent, side| Zone::Trim { event: event.id, side };
    for (_, e, p) in s.pieces() {
        let (left, right) = p.grips();
        if left.is_some_and(|r| r.contains(x, y)) {
            return trim(e, AudioEventTrimSide::Left);
        }
        if right.is_some_and(|r| r.contains(x, y)) {
            return trim(e, AudioEventTrimSide::Right);
        }
    }
    if let Some((edge, _)) = range_edge {
        return Zone::RangeEdge(edge);
    }
    if held.alt {
        return Zone::Wave;
    }
    if let Some((_, e, _)) = s.pieces().rev().find(|(_, _, p)| p.strip().contains(x, y)) {
        return Zone::Strip { event: e.id };
    }
    marker_at(s, x).map_or(Zone::Wave, |(event, marker)| Zone::Marker { event, marker })
}

/// `x` の下の、音の入った選択範囲の端 (近い方) と、`x` が範囲の中か。中なら範囲の端が、外なら隣の片の端が先。
fn range_edge_at(s: &Surface<'_>, x: f32) -> Option<(TakeEdge, bool)> {
    let (key, span) = s.app.audio_range()?;
    let (lo, hi) = (s.x_of(span.0), s.x_of(span.1));
    let (edge, at) = if (x - lo).abs() < (x - hi).abs() { (TakeEdge::Head, lo) } else { (TakeEdge::Tail, hi) };
    let hit = (x - at).abs() <= GRIP_W && !s.app.cur.song_doc.song().audio_in_span(key, span).is_empty();
    hit.then_some((edge, lo <= x && x < hi))
}

/// `x` の下の warp marker。当たり帯は隣と重なるので、近い 1 本 (同じ距離なら後に描いた方)。
fn marker_at(s: &Surface<'_>, x: f32) -> Option<(u32, usize)> {
    // 分割の片は同じ marker を全部持っているので、ポインタの下の片の物だけを見る。
    let (_, event) = s.event_at(x)?;
    let near = s.markers(event).into_iter().map(|(i, mx)| (i, (x - mx).abs())).filter(|&(_, d)| d <= MARKER_HIT_HALF_W);
    near.collect::<NearestHit<_>>().best().map(|(marker, _)| (event.id, marker))
}

fn find<'a>(s: &'a Surface<'_>, id: u32) -> Option<(usize, &'a AudioEvent)> {
    s.audio.events.iter().enumerate().find(|(_, e)| e.id == id)
}

/// 帯を掴んだ片が選択範囲に掛かっていれば、その範囲。
fn range_over(s: &Surface<'_>, event: &AudioEvent) -> Option<(f64, f64)> {
    let (_, span) = s.app.audio_range()?;
    spans_overlap((event.start(), event.end()), span).then_some(span)
}

fn press(ui: &mut Ui<'_, AppData>, s: &Surface<'_>, zone: Zone, held: Modifiers) {
    let select = match zone {
        Zone::Trim { event, .. } => find(s, event),
        // 範囲に掛かっている片なら、範囲ごと動かす。
        Zone::Strip { event } if !held.ctrl && !held.shift => find(s, event).filter(|(_, e)| range_over(s, e).is_none()),
        _ => None,
    };
    if let Some((idx, _)) = select {
        emit(ui, AppEvent::SelectAudioEditorEvent(Some(idx)));
    }
}

/// 長さを変える端の、いまの拍と動き。
fn trim_delta(s: &Surface<'_>, event: &AudioEvent, side: AudioEventTrimSide, raw: f64, alt: bool) -> (f64, f64) {
    let edge = if side == AudioEventTrimSide::Left { event.start() } else { event.end() };
    (edge, s.snap_delta(edge, raw, alt))
}

/// 選択範囲の端 `edge` の、グリッドに合わせた動きと、そこまで伸縮する範囲の (前, 後)。
#[allow(clippy::type_complexity)]
fn stretch(s: &Surface<'_>, edge: TakeEdge, raw: f64, alt: bool) -> Option<(f64, (f64, f64), (f64, f64))> {
    let (key, span) = s.app.audio_range()?;
    let delta = s.snap_delta(if edge == TakeEdge::Head { span.0 } else { span.1 }, raw, alt);
    Some((delta, span, s.app.cur.song_doc.song().stretched_audio_span(key, span, edge, delta)))
}

/// 引いている端が伸縮なら、その端。片の端は、長さを変えるのと `Shift` でいつでも切り替わる (押した片が選択範囲になっている)。
fn stretched_edge(grab: Grab) -> Option<TakeEdge> {
    match grab.zone {
        Zone::RangeEdge(edge) => Some(edge),
        Zone::Trim { side, .. } if grab.held.shift => Some(if side == AudioEventTrimSide::Left { TakeEdge::Head } else { TakeEdge::Tail }),
        _ => None,
    }
}

/// 帯を掴んで動かす範囲と、動き。
fn move_delta(s: &Surface<'_>, event: &AudioEvent, raw: f64, alt: bool) -> ((f64, f64), f64) {
    let (lo, hi) = s.clip.content_window();
    let span = range_over(s, event).unwrap_or((event.start().max(lo), event.end().min(hi)));
    let room = s.app.cur.song_doc.song().audio_span_room(s.target, span);
    (span, s.snap_delta(span.0, raw, alt).clamp(room.0, room.1))
}

/// 引いた範囲 (クリップの窓まで)。
fn dragged_range(s: &Surface<'_>, grab: Grab, raw: f64) -> (f64, f64) {
    let (lo, hi) = s.clip.content_window();
    let (start, end) = s.snap_range(grab.anchor, (grab.anchor + raw).max(lo), grab.moved, grab.held.alt);
    (start.clamp(lo, hi), end.clamp(lo, hi))
}

fn preview(s: &Surface<'_>, grab: Grab, raw: f64) -> Option<Preview> {
    let alt = grab.held.alt;
    if let Some(edge) = stretched_edge(grab) {
        let (delta, span, to) = stretch(s, edge, raw, alt)?;
        let mut song = s.app.cur.song_doc.song().audio_scratch(s.target)?;
        song.stretch_audio_span(s.target, span, edge, delta);
        let beat = if edge == TakeEdge::Head { to.0 } else { to.1 };
        return Some(Preview::Edited { song: Box::new(song), range: Some(to), beat, marker: false });
    }
    Some(match grab.zone {
        Zone::RangeEdge(_) => return None,
        Zone::Trim { event, side } => {
            let (edge, delta) = trim_delta(s, find(s, event)?.1, side, raw, alt);
            Preview::Line { beat: edge + delta, marker: false }
        }
        Zone::Strip { event } => {
            let (span, delta) = move_delta(s, find(s, event)?.1, raw, alt);
            Preview::Move { span, delta }
        }
        Zone::Marker { event, marker } => {
            let (event_idx, e) = find(s, event)?;
            let to = marker_beat(e, grab.anchor + raw);
            let mut song = s.app.cur.song_doc.song().audio_scratch(s.target)?;
            song.move_warp_marker(s.target, event_idx, marker, to);
            Preview::Edited { song: Box::new(song), range: None, beat: e.take_start_in_clip_beats() + to, marker: true }
        }
        Zone::Wave => Preview::Range(dragged_range(s, grab, raw)),
    })
}

/// 中身の拍 `at` へ引いた warp marker の、take の拍 (片の見えている所まで)。
fn marker_beat(event: &AudioEvent, at: f64) -> f64 {
    (at - event.take_start_in_clip_beats()).clamp(event.take_head_beats, event.take_head_beats + event.event_length_beats)
}

fn release(ui: &mut Ui<'_, AppData>, s: &Surface<'_>, grab: Grab, raw: f64, doubled: bool) {
    let Grab { zone, anchor, moved, held } = grab;
    if let Some(edge) = stretched_edge(grab).filter(|_| moved) {
        if let Some((delta_beats, ..)) = stretch(s, edge, raw, held.alt) {
            emit(ui, AppEvent::AudioEditor(AudioEditorEvent::Stretch { edge, delta_beats }));
        }
        return;
    }
    if !moved && doubled && matches!(zone, Zone::Marker { .. } | Zone::Wave) {
        return toggle_marker(ui, s, anchor);
    }
    match zone {
        Zone::Trim { event, side } => {
            let Some((event_idx, e)) = find(s, event).filter(|_| moved) else { return };
            let (_, delta_beats) = trim_delta(s, e, side, raw, held.alt);
            // 動いていない端を書くと、音が変わらないのに Undo が増える。
            if delta_beats != 0.0 {
                emit(ui, AppEvent::SetAudioEventTrim { clip: s.target, event_idx, side, delta_beats });
            }
        }
        Zone::Strip { event } => {
            let Some((idx, e)) = find(s, event) else { return };
            if !moved {
                return click(ui, s, Some((idx, e)), held);
            }
            let (_, delta_beats) = move_delta(s, e, raw, held.alt);
            if range_over(s, e).is_none() {
                emit(ui, AppEvent::SelectAudioEditorEvent(Some(idx)));
            }
            emit(ui, AppEvent::AudioEditor(AudioEditorEvent::Move { delta_beats, copy: held.ctrl }));
        }
        Zone::Marker { event, marker } => {
            // 1 px から効かせる (細かい合わせに使う)。
            let Some((event_idx, e)) = find(s, event).filter(|_| (raw / s.beats_per_px()).abs() >= 1.0) else { return };
            emit(ui, AppEvent::MoveWarpMarker { event_idx, marker_idx: marker, new_locked_beat: marker_beat(e, anchor + raw) });
        }
        Zone::Wave if moved => {
            let (start, end) = dragged_range(s, grab, raw);
            emit(ui, AppEvent::AudioEditor(AudioEditorEvent::SelectRange { start, end }));
        }
        Zone::Wave if held.alt => toggle_marker(ui, s, anchor),
        Zone::Wave | Zone::RangeEdge(_) => click(ui, s, s.event_at(s.x_of(anchor)), held),
    }
}

/// 片のクリック: 素 = その片だけ / `Ctrl` = 外接まで広げる / `Shift` = 起点からそこまで。片の無い所は選択を外す。
fn click(ui: &mut Ui<'_, AppData>, s: &Surface<'_>, hit: Option<(usize, &AudioEvent)>, held: Modifiers) {
    match hit {
        Some((_, e)) if held.shift => emit(ui, AppEvent::SelectRangeTo(RangeEnd::AudioEvent { clip: s.target, event: e.id })),
        Some((event_idx, _)) if held.ctrl => emit(ui, AppEvent::AudioEditor(AudioEditorEvent::ExtendTo { event_idx })),
        None if held.shift || held.ctrl => {}
        hit => emit(ui, AppEvent::SelectAudioEditorEvent(hit.map(|(idx, _)| idx))),
    }
}

/// ダブルクリックと `Alt`+クリック: 下に warp marker があれば消し、無ければそこに足す。
fn toggle_marker(ui: &mut Ui<'_, AppData>, s: &Surface<'_>, at: f64) {
    let x = s.x_of(at);
    if let Some((event, marker_idx)) = marker_at(s, x) {
        if let Some((event_idx, _)) = find(s, event) {
            emit(ui, AppEvent::DeleteWarpMarker { event_idx, marker_idx });
        }
        return;
    }
    let Some((event_idx, event)) = s.event_at(x) else { return };
    let local = (at - event.start()).clamp(0.0, event.event_length_beats);
    emit(ui, AppEvent::AddWarpMarker { event_idx, locked_beat: event.take_head_beats + local });
}

fn hover_cursor(ui: &mut Ui<'_, AppData>, s: &Surface<'_>) {
    let pointer = ui.pointer();
    let Some(pos) = pointer.pos.filter(|&(x, y)| s.area.contains(x, y)) else { return };
    if !ui.has_open_popups() && !pointer.primary_pressed && !s.audio.events.is_empty() {
        set_zone_cursor(ui, zone_at(s, pos, pointer.modifiers));
    }
}

fn set_zone_cursor(ui: &mut Ui<'_, AppData>, zone: Zone) {
    ui.set_cursor(match zone {
        Zone::Trim { .. } | Zone::RangeEdge(_) | Zone::Marker { .. } => CursorIcon::EwResize,
        Zone::Strip { .. } => CursorIcon::Move,
        Zone::Wave => CursorIcon::Text,
    });
}

/// 右クリックのメニュー。範囲の上ならその範囲に、外ならその片を選んでから出す。効くのはどれも選択範囲。
pub(super) fn context_menu(ui: &mut Ui<'_, AppData>, s: &Surface<'_>) {
    let range = s.app.audio_range();
    let open_at = ui.take_secondary_click_in_rect(s.area).filter(|&(x, _)| {
        let at = s.beat_at(x);
        if range.is_some_and(|(_, (lo, hi))| lo <= at && at < hi) {
            return true;
        }
        let hit = s.event_at(x);
        if let Some((idx, _)) = hit {
            emit(ui, AppEvent::SelectAudioEditorEvent(Some(idx)));
        }
        hit.is_some()
    });
    let (target, picked) = (s.target, s.app.selected_audio_event_indices());
    let reversed = !picked.is_empty() && picked.iter().all(|&i| s.audio.events.get(i).is_some_and(|e| e.reversed));
    let reverse = if reversed { "逆再生を戻す" } else { "逆再生" };
    ui.context_menu_at(
        ("audio_editor_menu", target.track_id, target.clip_id),
        open_at,
        &[reverse, "複製", "削除", "ファイルから追加..."],
        move |item, ui| match item {
            0 => emit(ui, AppEvent::AudioEditor(AudioEditorEvent::ToggleReversed)),
            1 => emit(ui, AppEvent::DuplicateAudioEditorEvent),
            2 => emit(ui, AppEvent::DeleteAudioEditorSelection),
            _ => ui.push_edit(Edit::mutate(move |app: &mut AppData| {
                if let Some((_, (_, end))) = app.audio_range() {
                    app.action_open_audio_event_dialog(target, end);
                }
            })),
        },
    );
}
