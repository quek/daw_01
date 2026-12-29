//! Shift+クリックの範囲選択 (`docs/plan_range_selection.md` §3.1)。範囲で選ぶ 3 つの面 (アレンジのクリップ / ピアノロールの
//! ノート / オーディオエディタのイベント) は、全部 [`AppData::select_range_to`] を通る。

use crate::app::AppEvent;
use crate::handler::note_selection::key_track_lanes;
use crate::note_ops::NoteRef;
use crate::state::*;
use common::model::{AudioEvent, ClipContent, ClipKey, LaneRef, TimeSelection};

/// 選んだ物が範囲の中で占める場所。
struct Place {
    span: (f64, f64),
    lane: LaneRef,
}

impl AppData {
    /// 起点から `to` までを選ぶ: 2 つを対角にした長方形 (間の行は、左ドラッグで横切ったときと同じ)。起点が無ければ `to` だけ。
    pub(crate) fn select_range_to(&mut self, to: RangeEnd) {
        let anchor = self.live_range_anchor();
        let Some(next) = anchor.and_then(|anchor| self.range_between(anchor, to)) else {
            return self.select_range_end(to);
        };
        match to {
            RangeEnd::Note(key) => {
                self.cur.peph.pianoroll_focus_clip = Some(key.clip);
                self.set_note_range(Some(next));
                let ends = [anchor, Some(to)].into_iter().flatten();
                let ends: Vec<_> = ends.filter_map(|i| if let RangeEnd::Note(key) = i { Some(key) } else { None }).collect();
                self.hold_hidden_note(&ends);
            }
            RangeEnd::Clip(_) => {
                self.set_time_selection(Some(next));
                self.cur.recording.step_run = None;
            }
            RangeEnd::AudioEvent { .. } => self.set_time_selection(Some(next)),
        }
    }

    /// 素のクリックと同じに、`item` だけを選ぶ。
    fn select_range_end(&mut self, item: RangeEnd) {
        match item {
            RangeEnd::Clip(key) => self.select_clip(key, false),
            RangeEnd::Note(key) => self.select_note(key, false),
            RangeEnd::AudioEvent { clip, event } => {
                let index = self.audio_events(clip).iter().position(|e| e.id == event);
                self.handle_event(AppEvent::SelectAudioEditorEvent(index));
            }
        }
    }

    /// Shift+クリックの起点。いまの範囲から外れたもの (消えた / 選択を外した / 別の面を選んだ) は無いのと同じ。
    pub(crate) fn live_range_anchor(&self) -> Option<RangeEnd> {
        let anchor = self.cur.selection.range_anchor?;
        let sel = self.cur.selection.time.as_ref()?;
        let Place { span: (start, end), lane } = self.range_place(anchor)?;
        (sel.has_lane(lane) && sel.intersects(start, end - start)).then_some(anchor)
    }

    /// オーディオエディタの `idx` 番のイベントを、Shift+クリックの起点にする。
    pub(crate) fn anchor_audio_event(&mut self, idx: usize) {
        let Some(clip) = self.cur.peph.audio_editor_clip else { return };
        let end = self.audio_events(clip).get(idx).map(|e| RangeEnd::AudioEvent { clip, event: e.id });
        self.cur.selection.range_anchor = end;
    }

    fn audio_events(&self, key: ClipKey) -> &[AudioEvent] {
        let song = self.cur.song_doc.song();
        match song.clip_by_key(key).and_then(|clip| song.clip_contents.get(&clip.content_id)) {
            Some(ClipContent::Audio(audio)) => &audio.events,
            _ => &[],
        }
    }

    fn range_place(&self, item: RangeEnd) -> Option<Place> {
        let song = self.cur.song_doc.song();
        match item {
            RangeEnd::Clip(key) => {
                let clip = song.clip_by_key(key).filter(|_| !song.is_session_clip(key))?;
                Some(Place { span: clip.song_window(), lane: LaneRef::Track(key.track_id) })
            }
            RangeEnd::Note(key) => {
                let n = NoteRef::in_clip(song, key.clip).find(|n| n.key == key)?;
                let start = n.origin + n.note.start_beat;
                let lane = LaneRef::KeyTrack { clip: key.clip, pitch: n.note.pitch };
                Some(Place { span: (start, start + n.note.duration_beats), lane })
            }
            RangeEnd::AudioEvent { clip: key, event } => {
                let clip = song.clip_by_key(key)?;
                let e = self.audio_events(key).iter().find(|e| e.id == event)?;
                let start = clip.content_to_song_beat(e.event_start_in_clip_beats);
                Some(Place { span: (start, start + e.event_length_beats), lane: LaneRef::AudioLane(key) })
            }
        }
    }

    /// `a` と `b` を対角にした範囲。同じ面に並んで出ていなければ `None`。
    fn range_between(&self, a: RangeEnd, b: RangeEnd) -> Option<TimeSelection> {
        let (a, b) = (self.range_place(a)?, self.range_place(b)?);
        let lanes = self.lanes_between(a.lane, b.lane)?;
        TimeSelection::new(a.span.0.min(b.span.0), a.span.1.max(b.span.1), lanes)
    }

    fn lanes_between(&self, a: LaneRef, b: LaneRef) -> Option<Vec<LaneRef>> {
        match (a, b) {
            (LaneRef::Track(_), LaneRef::Track(_)) => {
                let rows: Vec<LaneRef> = self.cur.peph.last_arrange_rows.iter().map(|r| r.key.lane_ref()).collect();
                let at = |lane| rows.iter().position(|r| *r == lane);
                let (a, b) = (at(a)?, at(b)?);
                Some(rows[a.min(b)..=a.max(b)].to_vec())
            }
            (LaneRef::KeyTrack { clip: ca, pitch: pa }, LaneRef::KeyTrack { clip: cb, pitch: pb }) => {
                let shown = self.shown_pianoroll_clips();
                (shown.contains(&ca) && shown.contains(&cb)).then(|| self.key_rows_between(pa, pb))
            }
            (LaneRef::AudioLane(ca), LaneRef::AudioLane(cb)) => {
                (ca == cb).then(|| self.cur.song_doc.song().content_lanes_for(ca, a).collect())
            }
            _ => None,
        }
    }

    /// 出ているクリップ全部の、高さ `a` から `b` まで (両端を含む) の鍵盤行。
    pub(super) fn key_rows_between(&self, a: u8, b: u8) -> Vec<LaneRef> {
        let shown = self.shown_pianoroll_clips();
        let rows = shown.iter().flat_map(|&clip| (a.min(b)..=a.max(b)).map(move |pitch| (clip, pitch)));
        key_track_lanes(self.cur.song_doc.song(), rows)
    }
}

#[cfg(test)]
mod tests {
    use common::model::{AudioContent, AudioEvent, Clip, ClipContent, ClipKey};

    use crate::app::{AppData, AppEvent};
    use crate::state::RangeEnd;

    const CLIP: ClipKey = ClipKey { track_id: 1, clip_id: 1 };

    fn app_with_audio_events() -> AppData {
        let mut app = crate::test_support::headless_app();
        app.edit_song(|song| {
            let event = |id: u32| AudioEvent {
                id,
                event_start_in_clip_beats: f64::from(id) * 2.0,
                event_length_beats: 1.0,
                ..AudioEvent::default()
            };
            let content = AudioContent { events: (1..=4).map(event).collect(), next_event_id: 5 };
            let content_id = song.alloc_content(ClipContent::Audio(content), String::new());
            song.tracks[0].id = CLIP.track_id;
            song.tracks[0].clips = vec![Clip { id: CLIP.clip_id, content_id, length_beats: 16.0, ..Clip::default() }];
        });
        app.cur.peph.audio_editor_clip = Some(CLIP);
        app
    }

    #[test]
    fn オーディオイベントは起点から伸びも縮みもする() {
        let mut app = app_with_audio_events();
        let to = |app: &mut AppData, event| {
            app.handle_event(AppEvent::SelectRangeTo(RangeEnd::AudioEvent { clip: CLIP, event }));
            app.selected_audio_event_indices()
        };
        assert_eq!(to(&mut app, 2), [1], "起点が無ければ、押した物だけ");
        assert_eq!(to(&mut app, 4), [1, 2, 3], "起点はいま押した物");
        assert_eq!(to(&mut app, 3), [1, 2], "近い方を押すと縮む");
        assert_eq!(to(&mut app, 1), [0, 1], "反対側");
        app.edit_song(|song| {
            let Some(ClipContent::Audio(a)) = song.clip_contents.values_mut().find(|c| matches!(c, ClipContent::Audio(_))) else {
                panic!("オーディオの中身")
            };
            a.events.retain(|e| e.id != 2);
        });
        assert_eq!(to(&mut app, 4), [2], "起点が消えたら、押した物だけ");
    }
}
