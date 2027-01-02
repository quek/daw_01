//! handler::audio_range — オーディオエディタの選択範囲の編集 (`docs/plan_range_selection.md` §8.1)。
//!
//! 範囲が片の途中に掛かっていれば、端で切ってから、範囲に入った片だけを編集する。
use crate::event_audio_editor::AudioEditorEvent;
use crate::state::*;
use common::model::{AudioEvent, ClipContent, ClipKey, EventFade, LaneRef, TakeEdge, TimeSelection, TimedEvent, piece_runs, run_fade};

impl AppData {
    pub(crate) fn handle_audio_editor_event(&mut self, event: AudioEditorEvent) {
        match event {
            AudioEditorEvent::SelectRange { start, end } => self.select_audio_range((start, end)),
            AudioEditorEvent::ExtendTo { event_idx } => self.extend_audio_range(event_idx),
            AudioEditorEvent::Move { delta_beats, copy } => self.move_audio_range(delta_beats, copy),
            AudioEditorEvent::Stretch { edge, delta_beats } => self.stretch_audio_range(edge, delta_beats),
            AudioEditorEvent::ToggleReversed => self.toggle_audio_range_reversed(),
        }
    }

    /// オーディオエディタで開いているクリップと、その波形の上の選択範囲 (中身の拍、クリップの窓まで)。波形の行を選んでいなければ
    /// `None`。
    #[must_use]
    pub fn audio_range(&self) -> Option<(ClipKey, (f64, f64))> {
        let key = self.cur.peph.audio_editor_clip?;
        let sel = self.cur.selection.time.as_ref().filter(|sel| sel.has_lane(LaneRef::AudioLane(key)))?;
        let clip = self.cur.song_doc.song().clip_by_key(key)?;
        let window = clip.content_window();
        let span = (clip.song_to_content_beat(sel.start_beat).max(window.0), clip.song_to_content_beat(sel.end_beat).min(window.1));
        (span.0 < span.1).then_some((key, span))
    }

    fn select_audio_range(&mut self, (a, b): (f64, f64)) {
        let Some(key) = self.cur.peph.audio_editor_clip else { return };
        let Some(window) = self.cur.song_doc.song().clip_by_key(key).map(common::model::Clip::content_window) else { return };
        let (lo, hi) = (a.min(b).max(window.0), a.max(b).min(window.1));
        if hi > lo {
            self.select_audio_span(key, (lo, hi));
        } else {
            self.set_audio_event_selection(&[]);
        }
    }

    /// クリップ `key` の中身の拍 `span` を、窓に見えている所だけ選ぶ (はみ出すと、アレンジで隣のクリップまで選んだことになる)。
    /// Shift+クリックの起点は、入った片の中に移す。
    pub(super) fn select_audio_span(&mut self, key: ClipKey, span: (f64, f64)) {
        let song = self.cur.song_doc.song();
        let Some(clip) = song.clip_by_key(key) else { return };
        let window = clip.content_window();
        let span = (span.0.max(window.0), span.1.min(window.1));
        let (a, b) = (clip.content_to_song_beat(span.0), clip.content_to_song_beat(span.1));
        let next = TimeSelection::new(a, b, song.content_lanes_for(key, LaneRef::AudioLane(key)).collect());
        let events = self.audio_events(key);
        let inside: Vec<RangeEnd> =
            song.audio_in_span(key, span).into_iter().map(|i| RangeEnd::AudioEvent { clip: key, event: events[i].id }).collect();
        self.set_time_selection(next);
        self.anchor_among(inside);
    }

    fn extend_audio_range(&mut self, event_idx: usize) {
        let Some(key) = self.cur.peph.audio_editor_clip else { return };
        let Some(piece) = self.audio_events(key).get(event_idx).map(|e| (e.start(), e.end())) else { return };
        let span = self.audio_range().map_or(piece, |(_, span)| (span.0.min(piece.0), span.1.max(piece.1)));
        self.select_audio_span(key, span);
        self.anchor_audio_event(event_idx);
    }

    fn move_audio_range(&mut self, delta: f64, copy: bool) {
        let Some((key, span)) = self.audio_range() else { return };
        let room = self.cur.song_doc.song().audio_span_room(key, span);
        let delta = delta.clamp(room.0, room.1);
        // 動かないなら、切れ目も入れない。
        if common::model::same_beat(delta, 0.0) {
            return;
        }
        let placed = self.edit_song_checked(|song| {
            if copy { song.copy_audio_span(key, span, delta) } else { song.move_audio_span(key, span, delta).is_some() }
        });
        if placed {
            self.select_audio_span(key, (span.0 + delta, span.1 + delta));
        }
    }

    fn stretch_audio_range(&mut self, edge: TakeEdge, delta: f64) {
        let Some((key, span)) = self.audio_range() else { return };
        let to = self.cur.song_doc.song().stretched_audio_span(key, span, edge, delta);
        if self.edit_song_checked(|song| song.stretch_audio_span(key, span, edge, delta).is_some()) {
            self.select_audio_span(key, to);
        }
    }

    /// `Ctrl+D`: 範囲の音を、範囲の長さだけ後ろへ写して、写しを選ぶ。
    pub(crate) fn duplicate_audio_editor_event(&mut self) {
        let Some((key, span)) = self.audio_range() else { return };
        if self.cur.song_doc.song().audio_in_span(key, span).is_empty() {
            return;
        }
        let by = span.1 - span.0;
        if self.edit_song_checked(|song| song.copy_audio_span(key, span, by)) {
            self.select_audio_span(key, (span.0 + by, span.1 + by));
        } else {
            self.ui_ephemeral.status_message = "すぐ後ろに別のクリップがあるので、複製を置けません".into();
        }
    }

    /// 範囲の音を消す (時間は詰めない)。消した後は選択を外す。events が空になっても content は残す。
    pub(crate) fn delete_audio_editor_selection(&mut self) {
        let Some((key, span)) = self.audio_range() else { return };
        if self.edit_song_checked(|song| song.delete_audio_span(key, span)) {
            self.set_audio_event_selection(&[]);
        }
    }

    fn toggle_audio_range_reversed(&mut self) {
        let Some((key, _)) = self.audio_range() else { return };
        let indices = self.selected_audio_event_indices();
        let events = self.audio_events(key);
        let all = indices.iter().all(|&i| events[i].reversed);
        self.set_clip_audio_event_reversed(&[key], !all);
    }

    /// クリップ `target` への編集の前に呼ぶ: オーディオエディタの範囲が片の途中に掛かっていれば、端で切る (続く編集が
    /// 範囲の外に及ばない)。`changes` = その編集で変わる片か。変わる片が無ければ切らない。
    pub(super) fn cut_at_audio_range(&mut self, target: ClipKey, changes: impl Fn(&AudioEvent) -> bool) {
        let Some((key, span)) = self.audio_range().filter(|(key, _)| *key == target) else { return };
        let song = self.cur.song_doc.song();
        let Some(events) = song.content_by_key(key).and_then(ClipContent::audio_events) else { return };
        // 窓の端まで選んだ側は、隠れた続きも同じ片のまま変える (クリップを伸ばし戻したときに、途中から元の値に戻らない)。
        let window = song.clip_by_key(key).map_or(span, common::model::Clip::content_window);
        let lo = if common::model::same_beat(span.0, window.0) { f64::NEG_INFINITY } else { span.0 };
        let hi = if common::model::same_beat(span.1, window.1) { f64::INFINITY } else { span.1 };
        if song.audio_span_crosses(key, (lo, hi)) && song.audio_in_span(key, span).into_iter().any(|i| changes(&events[i])) {
            self.edit_song(|song| song.cut_audio_span(key, (lo, hi)));
        }
    }

    /// クリップ `target` の選択範囲に入った片のひと続きごとの、範囲の中だけの fade (範囲を選んでいなければ空)。
    pub(super) fn audio_range_fades(&self, target: ClipKey) -> Vec<EventFade> {
        let Some((key, span)) = self.audio_range().filter(|(key, _)| *key == target) else { return Vec::new() };
        let song = self.cur.song_doc.song();
        let Some(events) = song.content_by_key(key).and_then(ClipContent::audio_events) else { return Vec::new() };
        let runs = piece_runs(events, &song.audio_in_span(key, span));
        runs.iter().filter_map(|run| run_fade(events, run)).map(|fade| fade.within(span)).collect()
    }
}
