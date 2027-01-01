//! Shift+クリックの範囲選択 (`docs/plan_range_selection.md` §3.1)。範囲で選ぶ 3 つの面 (アレンジのクリップ / ピアノロールの
//! ノート / オーディオエディタのイベント) は、全部 [`AppData::select_range_to`] を通る。

use std::collections::HashSet;

use crate::app::AppEvent;
use crate::handler::note_selection::key_track_lanes;
use crate::note_ops::{NoteKey, NoteRef};
use crate::state::*;
use common::model::{AudioEvent, ClipContent, ClipKey, LaneRef, TimeSelection, at_or_after, same_span, spans_overlap};

/// 選んだ物が範囲の中で占める場所。
struct Place {
    span: (f64, f64),
    lane: LaneRef,
}

impl AppData {
    /// 起点から `to` までを選ぶ: 2 つを対角にした長方形 (間の行は、左ドラッグで横切ったときと同じ)。起点が無ければ `to` だけ。
    pub(crate) fn select_range_to(&mut self, to: RangeEnd) {
        let anchor = self.live_range_anchor().map(|anchor| match (anchor, to) {
            // クリップの中を触った後にアレンジのクリップを押したら、触っていたクリップから。
            (RangeEnd::Note(NoteKey { clip, .. }) | RangeEnd::AudioEvent { clip, .. }, RangeEnd::Clip(_)) => RangeEnd::Clip(clip),
            _ => anchor,
        });
        let Some(next) = anchor.and_then(|anchor| self.range_between(anchor, to)) else {
            return self.select_range_end(to);
        };
        self.cur.selection.range_anchor = anchor;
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

    /// 起点のクリップが `[a, b)` の移動・複製 (`delta` 拍、`track_map` の行き先) に入っているなら、その分の行き先 (トラックと区間)。
    /// 割れたり別のトラックへ移ったりして id が変わるので、済んだ後に [`Self::anchor_at_landing`] で場所から付け替える。
    pub(super) fn anchor_landing(&self, (a, b): (f64, f64), delta: f64, track_map: &[(u32, u32)]) -> Option<(u32, (f64, f64))> {
        let Some(RangeEnd::Clip(key)) = self.cur.selection.range_anchor else { return None };
        let &(_, to) = track_map.iter().find(|(from, _)| *from == key.track_id)?;
        let (start, end) = self.cur.song_doc.song().clip_by_key(key)?.song_window();
        let (start, end) = (start.max(a), end.min(b));
        (!at_or_after(start, end)).then_some((to, (start + delta, end + delta)))
    }

    /// 動かした・写したクリップを、Shift+クリックの起点にする ([`Self::anchor_landing`])。
    pub(super) fn anchor_at_landing(&mut self, landing: Option<(u32, (f64, f64))>) {
        let Some((track_id, span)) = landing else { return };
        let track = self.cur.song_doc.song().track_by_id(track_id);
        let clip = track.and_then(|t| t.clips.iter().find(|c| same_span(c.song_window(), span)));
        if let Some(clip_id) = clip.map(|c| c.id) {
            self.cur.selection.range_anchor = Some(RangeEnd::Clip(ClipKey { track_id, clip_id }));
        }
    }

    /// 編集の結果の `items` を選んだ: 起点がその中に無ければ、最後の物を起点にする。
    pub(super) fn anchor_among(&mut self, items: impl IntoIterator<Item = RangeEnd>) {
        let mut last = None;
        for item in items {
            if self.cur.selection.range_anchor == Some(item) {
                return;
            }
            last = Some(item);
        }
        self.cur.selection.range_anchor = last.or(self.cur.selection.range_anchor);
    }

    /// オーディオエディタの `idx` 番のイベントを、Shift+クリックの起点にする。
    pub(crate) fn anchor_audio_event(&mut self, idx: usize) {
        let Some(clip) = self.cur.peph.audio_editor_clip else { return };
        let end = self.audio_events(clip).get(idx).map(|e| RangeEnd::AudioEvent { clip, event: e.id });
        self.cur.selection.range_anchor = end;
    }

    pub(super) fn audio_events(&self, key: ClipKey) -> &[AudioEvent] {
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
        let span = (a.span.0.min(b.span.0), a.span.1.max(b.span.1));
        TimeSelection::new(span.0, span.1, self.lanes_between(a.lane, b.lane, span)?)
    }

    fn lanes_between(&self, a: LaneRef, b: LaneRef, span: (f64, f64)) -> Option<Vec<LaneRef>> {
        match (a, b) {
            (LaneRef::Track(_), LaneRef::Track(_)) => {
                let rows: Vec<LaneRef> = self.cur.peph.last_arrange_rows.iter().map(|r| r.key.lane_ref()).collect();
                let at = |lane| rows.iter().position(|r| *r == lane);
                // 畳まれて見えない行 (グループの行の帯で選んだ子) は、見えている親の行で数え、その親の子を全部入れる。
                let song = self.cur.song_doc.song();
                let parent = |lane: &LaneRef| {
                    let LaneRef::Track(id) = lane else { return None };
                    song.track_by_id(*id)?.parent_group_id.map(LaneRef::Track)
                };
                let shown = |lane| std::iter::successors(Some(lane), parent).take(64).find(|l| at(*l).is_some());
                let (sa, sb) = (shown(a)?, shown(b)?);
                let (ia, ib) = (at(sa)?, at(sb)?);
                let mut lanes = rows[ia.min(ib)..=ia.max(ib)].to_vec();
                for (lane, shown) in [(a, sa), (b, sb)] {
                    if let LaneRef::Track(group) = shown
                        && lane != shown
                    {
                        let children = song.group_cell_tracks(group).map(|t| LaneRef::Track(t.id));
                        let new: Vec<_> = children.filter(|l| !lanes.contains(l)).collect();
                        lanes.extend(new);
                    }
                }
                Some(song.with_group_contents(lanes))
            }
            (LaneRef::KeyTrack { clip: ca, pitch: pa }, LaneRef::KeyTrack { clip: cb, pitch: pb }) => {
                let mut clips = self.shown_pianoroll_clips();
                if !clips.contains(&ca) || !clips.contains(&cb) {
                    return None;
                }
                // 範囲に行が入ったクリップは、インスペクタの相手にもなる。ノートの入らないクリップまで選ばない。
                let inside = |n: &NoteRef<'_>| {
                    let start = n.origin + n.note.start_beat;
                    (pa.min(pb)..=pa.max(pb)).contains(&n.note.pitch) && spans_overlap((start, start + n.note.duration_beats), span)
                };
                let with_notes: HashSet<ClipKey> = self.shown_notes().filter(inside).map(|n| n.key.clip).collect();
                clips.retain(|clip| [ca, cb].contains(clip) || with_notes.contains(clip));
                Some(self.key_rows_between(&clips, pa, pb))
            }
            (LaneRef::AudioLane(ca), LaneRef::AudioLane(cb)) => {
                (ca == cb).then(|| self.cur.song_doc.song().content_lanes_for(ca, a).collect())
            }
            _ => None,
        }
    }

    /// クリップ `clips` の、高さ `a` から `b` まで (両端を含む) の鍵盤行。
    pub(super) fn key_rows_between(&self, clips: &[ClipKey], a: u8, b: u8) -> Vec<LaneRef> {
        let rows = clips.iter().flat_map(|&clip| (a.min(b)..=a.max(b)).map(move |pitch| (clip, pitch)));
        key_track_lanes(self.cur.song_doc.song(), rows)
    }
}

#[cfg(test)]
mod tests {
    use common::model::{AudioContent, AudioEvent, Clip, ClipContent, ClipKey, MidiContent, Note, Track};

    use crate::app::{AppData, AppEvent, NoteKey};
    use crate::event_range::{RangeEvent, RangeMoveMode, RowDest};
    use crate::state::RangeEnd;
    use crate::widgets::arrangement::{ArrangementRow, ArrangementRowKey};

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

    const A: ClipKey = ClipKey { track_id: 1, clip_id: 1 };
    const B: ClipKey = ClipKey { track_id: 2, clip_id: 1 };

    /// トラック 1〜3 に、拍 0 から 4 のクリップを 1 つずつ (音符は 60 が 2 つ)。全部アレンジに出ている。
    fn app_with_clips() -> AppData {
        let mut app = crate::test_support::headless_app();
        app.edit_song(|song| {
            song.tracks.clear();
            for id in 1..=3 {
                let note = |id: u32| Note { id, start_beat: f64::from(id), duration_beats: 0.5, pitch: 60, ..Note::default() };
                let midi = MidiContent { notes: vec![note(1), note(2)], next_note_id: 3, ..MidiContent::default() };
                let content_id = song.alloc_content(ClipContent::Midi(midi), String::new());
                let clip = Clip { id: 1, length_beats: 4.0, content_id, ..Clip::default() };
                song.tracks.push(Track { id, clips: vec![clip], next_clip_id: 2, ..Track::default() });
            }
        });
        let row = |id: u32| ArrangementRow { key: ArrangementRowKey::Track(id), content_top: 0.0, height: 24.0 };
        app.cur.peph.last_arrange_rows = (1..=3).map(row).collect();
        app
    }

    fn shift_click(app: &mut AppData, to: RangeEnd) {
        app.handle_event(AppEvent::SelectRangeTo(to));
    }

    /// 出ているクリップのうち、選んだ長方形にノートのあるものだけを選ぶ (ほかのクリップまで、インスペクタの相手にしない)。
    #[test]
    fn ノートの範囲はノートのあるクリップだけを選ぶ() {
        let mut app = app_with_clips();
        app.handle_event(AppEvent::SetClipSelection(vec![A, B]));
        app.edit_song(|song| {
            let content = song.tracks[0].clips[0].content_id;
            let Some(ClipContent::Midi(m)) = song.clip_contents.get_mut(&content) else { panic!("MIDI") };
            m.notes.iter_mut().for_each(|n| n.pitch = 72);
        });
        app.select_note(NoteKey { clip: B, note: 1 }, false);
        shift_click(&mut app, RangeEnd::Note(NoteKey { clip: B, note: 2 }));
        assert_eq!(app.selected_note_ids(), NoteKey::in_clip(B, [1, 2]));
        assert_eq!(app.selected_clip_refs(), [B], "A のノートは長方形に無い");
        assert_eq!(app.shown_pianoroll_clips(), [A, B], "A は開いたまま");
        // 間にノートがあれば、そのクリップも入る。
        app.edit_song(|song| {
            let content = song.tracks[0].clips[0].content_id;
            let Some(ClipContent::Midi(m)) = song.clip_contents.get_mut(&content) else { panic!("MIDI") };
            m.notes[0].pitch = 60;
        });
        shift_click(&mut app, RangeEnd::Note(NoteKey { clip: B, note: 2 }));
        assert_eq!(app.selected_clip_refs(), [A, B]);
    }

    /// 動かした物・別のトラックへ移した物・写した物・描いた物が、次の Shift+クリックの起点になる。
    #[test]
    fn 動かした物と描いた物が起点になる() {
        let moved = |mode, to: u32, range: (f64, f64)| {
            let mut app = app_with_clips();
            app.handle_event(AppEvent::SelectClip { target: ClipKey { track_id: 3, clip_id: 1 }, additive: false });
            let rows = vec![(1, RowDest::Track(to))];
            app.handle_event(AppEvent::Range(RangeEvent::Move { range, delta_beats: 8.0, rows, mode, grabbed: Some(A) }));
            let song = app.cur.song_doc.song();
            let landed = song.track_by_id(to).unwrap().clips.iter().find(|c| c.start_beat >= 8.0).expect("動いた");
            (RangeEnd::Clip(ClipKey { track_id: to, clip_id: landed.id }), app.live_range_anchor())
        };
        for mode in [RangeMoveMode::Move, RangeMoveMode::CopyLinked] {
            for (to, range) in [(1, (0.0, 4.0)), (2, (0.0, 4.0)), (1, (1.0, 3.0)), (2, (1.0, 3.0))] {
                let (landed, anchor) = moved(mode, to, range);
                assert_eq!(anchor, Some(landed), "{mode:?} トラック {to} へ {range:?}");
            }
        }

        let mut app = app_with_clips();
        app.handle_event(AppEvent::SetClipSelection(vec![A]));
        app.select_note(NoteKey { clip: A, note: 1 }, false);
        app.handle_event(AppEvent::DrawNote { key: A, at: 3.0, len: 0.5, pitch: 64, alt: false });
        shift_click(&mut app, RangeEnd::Note(NoteKey { clip: A, note: 2 }));
        assert_eq!(app.selected_note_ids().len(), 2, "描いたノートから");

        // ピアノロールの D: 起点だったノートの写しから。
        app.select_note(NoteKey { clip: A, note: 1 }, false);
        app.duplicate_selected_notes();
        let copy = app.selected_note_ids();
        assert_eq!(copy.len(), 1);
        assert_eq!(app.live_range_anchor(), copy.first().map(|key| RangeEnd::Note(*key)), "写したノートから");
    }

    /// クリップの中のノートを触った後の、アレンジの Shift+クリックは、触っていたクリップから。
    #[test]
    fn ノートを触った後はそのクリップからクリップを選ぶ() {
        let mut app = app_with_clips();
        app.handle_event(AppEvent::SetClipSelection(vec![A]));
        app.select_note(NoteKey { clip: A, note: 1 }, false);
        shift_click(&mut app, RangeEnd::Clip(ClipKey { track_id: 3, clip_id: 1 }));
        assert_eq!(app.selected_clip_refs().len(), 3);
        shift_click(&mut app, RangeEnd::Clip(B));
        assert_eq!(app.selected_clip_refs(), [A, B], "起点は A のまま");
    }
}
