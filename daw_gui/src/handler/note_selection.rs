//! handler::note_selection — **ノート選択を時間範囲から導出する**
//! (`docs/plan_range_selection.md` §1)。
//!
//! 選択の SSoT は `SelectionState::time` 1 本で、ピアノロールでは「レーン」 が
//! **鍵盤の行** ([`LaneRef::KeyTrack`]、Live の "key track") になる。 2 次元の
//! ドラッグは「時間区間 × 横切った鍵盤行の集合」 になり、そこに交差するノートが
//! 選択されているノートである。
//!
//! 鍵盤行は**任意集合**なので、離れた 2 つのピッチだけを持つこともできる
//! (時間だけが単一の区間)。 アレンジャーで「トラック集合は飛び飛び、時間は 1 区間」
//! なのと同じ形。

use crate::state::*;
use common::model::{ClipKey, ContentId, LaneRef};

/// ピアノロールの packed note id を解決した 1 件 ([`AppData::resolve_note_entries`])。
pub(crate) struct NoteEntry<T> {
    /// 所属 content の代表 slot (その content を見せている entry のうち最小の slot)。
    pub rep_slot: usize,
    /// この entry を表示していた slot (座標系 = そのクリップの content 原点)。
    pub slot: usize,
    /// content 内の index。
    pub local: usize,
    pub payload: T,
}

impl AppData {
    /// packed note id の `entries` を [`NoteEntry`] (所属 content の代表 slot / 表示していた slot /
    /// content 内 index / payload) に解決する。 範囲外 slot / ロック中クリップの entry は落とす。
    ///
    /// **同じノートが複数の packed id を持ちうる**のが要点 — 同じ content を linked clip 2 本で
    /// 同時に表示すると、ノートは slot ごとに別の id で出る (矩形選択は表示中の全クリップに
    /// 鍵盤行を足す)。 content を編集する側は代表 slot でまとめて content ごとに 1 回だけ
    /// 触る ([`Self::for_each_note_clip_group`]、表示していた slot ごとの座標系が要る分割は
    /// `handler::split`)。 代表 slot = その content を見せている entry のうち最小の slot。
    pub(crate) fn resolve_note_entries<T>(
        &self,
        shown: &[ClipKey],
        entries: impl IntoIterator<Item = (u32, T)>,
    ) -> Vec<NoteEntry<T>> {
        let song = self.cur.song_doc.song();
        let mut out: Vec<(ContentId, NoteEntry<T>)> = Vec::new();
        for (id, payload) in entries {
            let slot = Self::note_id_clip_slot(id);
            let Some(&r) = shown.get(slot) else { continue };
            if self.is_pianoroll_clip_locked_in(shown, r) {
                continue;
            }
            let Some(content) = song.clip_by_key(r).map(|c| c.content_id) else {
                continue;
            };
            let local = Self::note_id_local_index(id);
            out.push((content, NoteEntry { rep_slot: slot, slot, local, payload }));
        }
        let mut rep: std::collections::HashMap<ContentId, usize> = std::collections::HashMap::new();
        for (content, e) in &out {
            rep.entry(*content).and_modify(|s| *s = (*s).min(e.slot)).or_insert(e.slot);
        }
        out.into_iter().map(|(content, e)| NoteEntry { rep_slot: rep[&content], ..e }).collect()
    }
}

impl AppData {
    /// 選択されているノート (packed note id)。 **範囲からの導出**。
    ///
    /// `clip_slot` は [`Self::shown_pianoroll_clips`] 内の位置なので、
    /// widget へ渡す id 空間と常に一致する。
    #[must_use]
    pub fn selected_note_ids(&self) -> Vec<u32> {
        let Some(sel) = self.cur.selection.time.as_ref() else {
            return Vec::new();
        };
        // **鍵盤行が 1 つも無ければノートは選ばれていない。** この早期 return が無いと、
        // アレンジャーの範囲を持っているだけのフレームでも表示クリップの解決と
        // 全ノート走査が毎フレーム走る (`edit_surface` / view_build から呼ばれる)。
        if !sel.lanes.iter().any(|l| matches!(l, LaneRef::KeyTrack { .. })) {
            return Vec::new();
        }
        let song = self.cur.song_doc.song();
        let shown = self.shown_pianoroll_clips();
        let mut out = Vec::new();
        // 鍵盤行 1 本 = 1 bit (pitch)。行の集合を clip ごとに 1 回だけ引き、ノートごとの線形探索をしない。
        let pitch_bit = |pitch: u8| 1u128.checked_shl(u32::from(pitch)).unwrap_or(0);
        for (slot, key) in shown.iter().enumerate() {
            let pitches = sel.lanes.iter().fold(0u128, |mask, lane| match lane {
                LaneRef::KeyTrack { clip, pitch } if clip == key => mask | pitch_bit(*pitch),
                _ => mask,
            });
            if pitches == 0 {
                continue;
            }
            let Some(clip) = song.clip_by_key(*key) else {
                continue;
            };
            let origin = song.editor_origin_beat(*key);
            for (idx, note) in song.clip_notes(clip).iter().enumerate() {
                if pitches & pitch_bit(note.pitch) == 0 {
                    continue;
                }
                let start = origin + note.start_beat;
                if sel.intersects(start, note.duration_beats) {
                    out.push(Self::pack_note_id(slot, idx));
                }
            }
        }
        out
    }

    /// ノート選択を差し替える = **範囲を張り直す**。
    ///
    /// 時間は渡されたノートの外接区間、レーンはそれらの `(クリップ, ピッチ)` 集合。
    /// ピッチは飛び飛びでよいので、離れた 2 音だけを選ぶこともできる。
    /// 空を渡すと選択解除。
    pub(crate) fn set_note_selection(&mut self, ids: &[u32]) {
        let shown = self.shown_pianoroll_clips();
        let song = self.cur.song_doc.song();
        let mut start = f64::INFINITY;
        let mut end = f64::NEG_INFINITY;
        let mut lanes: Vec<LaneRef> = Vec::new();
        for id in ids {
            let Some((key, idx)) = Self::decode_note_id_in(&shown, *id) else {
                continue;
            };
            let Some(clip) = song.clip_by_key(key) else {
                continue;
            };
            let Some(note) = song.clip_notes(clip).get(idx) else {
                continue;
            };
            let s = song.editor_origin_beat(key) + note.start_beat;
            start = start.min(s);
            end = end.max(s + note.duration_beats);
            for lane in song.content_lanes_for(key, LaneRef::KeyTrack { clip: key, pitch: note.pitch }) {
                if !lanes.contains(&lane) {
                    lanes.push(lane);
                }
            }
        }
        if lanes.is_empty() {
            // ノート選択の解除。 **範囲を捨てずにクリップの範囲へ落とす** —
            // 捨てるとピアノロールに出ていたクリップまで消えて、空白クリック 1 回で
            // エディタが真っ白になる。
            self.collapse_note_selection_to_clips(&shown);
            return;
        }
        self.set_time_selection(common::model::TimeSelection::new(start, end, lanes));
        self.cur.selection.range_anchor = self.cur.selection.time.as_ref().map(|t| t.start_beat);
    }

    /// ノート選択だけを解除し、表示していたクリップの範囲へ落とす。
    fn collapse_note_selection_to_clips(&mut self, shown: &[ClipKey]) {
        let song = self.cur.song_doc.song();
        let mut start = f64::INFINITY;
        let mut end = f64::NEG_INFINITY;
        let mut lanes: Vec<LaneRef> = Vec::new();
        for key in shown {
            // ランチャーのセルは曲の時間軸に居ないので、落とせる範囲が無い
            // ([`Song::content_lanes_for`] と同じ理由)。 セルを開いているときはセル選択
            // (`live_launcher_cells`) が表示を支えるので、範囲は捨ててよい —
            // ここで無理にトラック行の区間を張ると、面タグがアレンジへ倒れて
            // **セルのピアノロールで空白を 1 回クリックしただけで
            // 「クリップが選択されていません」** になる (r.md #90)。
            if song.is_session_clip(*key) {
                continue;
            }
            let Some(clip) = song.clip_by_key(*key) else {
                continue;
            };
            let (s, e) = clip.song_window();
            start = start.min(s);
            end = end.max(e);
            let lane = LaneRef::Track(key.track_id);
            if !lanes.contains(&lane) {
                lanes.push(lane);
            }
        }
        let next = if lanes.is_empty() {
            None
        } else {
            common::model::TimeSelection::new(start, end, lanes)
        };
        self.set_time_selection(next);
        self.cur.selection.range_anchor = self.cur.selection.time.as_ref().map(|t| t.start_beat);
    }

    /// ピアノロールの 2 次元ドラッグ (時間 × 鍵盤行) を範囲にする。
    ///
    /// `pitch_lo` / `pitch_hi` は掴んだ鍵盤行の範囲 (両端含む)。 対象クリップは
    /// 表示中の MIDI クリップ全部 (複数同時表示のまま矩形で拾える)。
    pub(crate) fn set_pianoroll_rect_selection(
        &mut self,
        start_beat: f64,
        end_beat: f64,
        pitch_lo: u8,
        pitch_hi: u8,
    ) {
        let (lo, hi) = if pitch_lo <= pitch_hi { (pitch_lo, pitch_hi) } else { (pitch_hi, pitch_lo) };
        let shown = self.shown_pianoroll_clips();
        let song = self.cur.song_doc.song();
        let mut lanes: Vec<LaneRef> = Vec::new();
        for key in &shown {
            // 鍵盤行に加えてクリップのトラック行も入れる — アレンジ側でそのクリップが
            // 選択表示になり、 `shown_pianoroll_clips` もトラック行から解決できる。
            // **セルには足さない** (`Song::content_lanes_for` が契約の SSoT)。 手で
            // `LaneRef::Track` を足していたので、 セルのピアノロールでノートを囲んだ
            // 瞬間にセル選択が排他で降り、 エディタとインスペクタが空になっていた。
            for pitch in lo..=hi {
                for lane in song.content_lanes_for(*key, LaneRef::KeyTrack { clip: *key, pitch }) {
                    if !lanes.contains(&lane) {
                        lanes.push(lane);
                    }
                }
            }
        }
        match common::model::TimeSelection::new(start_beat, end_beat, lanes) {
            Some(next) => {
                self.set_time_selection(Some(next));
                self.cur.selection.range_anchor =
                    self.cur.selection.time.as_ref().map(|t| t.start_beat);
            }
            // 幅ゼロのドラッグ (= ただのクリック) はノート選択の解除。
            None => self.collapse_note_selection_to_clips(&shown),
        }
    }

    /// 1 つのノートを選択に足す / 外す (Ctrl・Shift+クリック)。
    ///
    /// `additive` ならその鍵盤行を範囲に足し、時間を外接まで広げる
    /// (アレンジャーの Ctrl+クリックと同じ規則)。 そうでなければそのノートだけ。
    pub(crate) fn select_note_in_range(&mut self, id: u32, additive: bool) {
        let shown = self.shown_pianoroll_clips();
        let Some((key, idx)) = Self::decode_note_id_in(&shown, id) else {
            return;
        };
        let song = self.cur.song_doc.song();
        let Some(clip) = song.clip_by_key(key) else {
            return;
        };
        let Some(note) = song.clip_notes(clip).get(idx) else {
            return;
        };
        let s = song.editor_origin_beat(key) + note.start_beat;
        let e = s + note.duration_beats;
        let lanes: Vec<LaneRef> = song
            .content_lanes_for(key, LaneRef::KeyTrack { clip: key, pitch: note.pitch })
            .collect();
        if additive && let Some(sel) = self.cur.selection.time.as_mut() {
            sel.extend(s, e, lanes);
            self.drop_cell_selection_if_arrangement();
            self.follow_edited_time_selection();
            return;
        }
        let next = common::model::TimeSelection::new(s, e, lanes);
        self.set_time_selection(next);
        self.cur.selection.range_anchor = Some(s);
    }

    /// 表示中クリップの**全ノート**を選択する (`Ctrl+A` の最上段)。
    pub(crate) fn select_all_shown_notes(&mut self) {
        let next = self.shown_notes_selection(|_| true);
        self.set_time_selection(next);
        self.cur.selection.range_anchor = self.cur.selection.time.as_ref().map(|t| t.start_beat);
    }

    /// r.md #119: ピアノロールの `Ctrl+A` — **段階拡大**。
    ///
    /// 1. ポインタの鍵盤行 (`hover_pitch`) にあるノートを全部 (その行のノートの外接区間 ×
    ///    その行のレーン)。
    /// 2. 今の範囲が既に 1 の結果と一致している (または行にノートが無い / ポインタが grid の
    ///    外) なら、表示中クリップの全ノート。
    ///
    /// 段の判定は「今の範囲が前段の結果と一致するか」だけで、押した回数は数えない
    /// (アレンジの `select_all_arrangement` と同じ規則)。
    pub(crate) fn select_all_pianoroll(&mut self, hover_pitch: Option<u8>) {
        let row = hover_pitch.and_then(|p| self.shown_notes_selection(|n| n.pitch == p));
        match row {
            Some(row) if self.cur.selection.time.as_ref() != Some(&row) => {
                self.set_time_selection(Some(row));
                self.cur.selection.range_anchor = self.cur.selection.time.as_ref().map(|t| t.start_beat);
            }
            _ => self.select_all_shown_notes(),
        }
    }

    /// 表示中クリップのうち `keep` に通るノートを全部覆う範囲 (ノートの外接区間 × そのノートの
    /// 鍵盤行レーン)。 該当ノートが無ければ `None`。
    fn shown_notes_selection(
        &self,
        keep: impl Fn(&common::model::Note) -> bool,
    ) -> Option<common::model::TimeSelection> {
        let shown = self.shown_pianoroll_clips();
        let song = self.cur.song_doc.song();
        let mut start = f64::INFINITY;
        let mut end = f64::NEG_INFINITY;
        let mut lanes: Vec<LaneRef> = Vec::new();
        for key in &shown {
            let Some(clip) = song.clip_by_key(*key) else {
                continue;
            };
            let origin = song.editor_origin_beat(*key);
            for note in song.clip_notes(clip).iter().filter(|n| keep(n)) {
                let s = origin + note.start_beat;
                start = start.min(s);
                end = end.max(s + note.duration_beats);
                for lane in
                    song.content_lanes_for(*key, LaneRef::KeyTrack { clip: *key, pitch: note.pitch })
                {
                    if !lanes.contains(&lane) {
                        lanes.push(lane);
                    }
                }
            }
        }
        common::model::TimeSelection::new(start, end, lanes)
    }


    /// `ClipKey` と clip 内 index からその時点の packed id を作る (再選択用)。
    #[must_use]
    pub fn pack_note_ids_for(&self, key: ClipKey, indices: &[usize]) -> Vec<u32> {
        let shown = self.shown_pianoroll_clips();
        let Some(slot) = shown.iter().position(|k| *k == key) else {
            return Vec::new();
        };
        indices.iter().map(|i| Self::pack_note_id(slot, *i)).collect()
    }
}

impl AppData {
    /// ノート選択を解除する。
    ///
    /// 選択の SSoT は範囲 1 本なので、**ピアノロールの範囲 (鍵盤行を含む範囲) の
    /// ときだけ**捨てる。 アレンジャーの範囲が立っている状態でノート編集の後始末が
    /// 走っても、アレンジの選択を巻き込まない。
    pub(crate) fn clear_note_selection(&mut self) {
        let is_note_range = self
            .cur.selection
            .time
            .as_ref()
            .is_some_and(|t| t.lanes.iter().any(|l| matches!(l, LaneRef::KeyTrack { .. })));
        if is_note_range {
            self.cur.selection.time = None;
            self.cur.selection.range_anchor = None;
        }
    }
}

impl AppData {
    /// オーディオエディタで選択されている event の index。 **範囲からの導出**。
    ///
    /// レーンは波形行 ([`LaneRef::AudioLane`]) 1 本。 index は
    /// `ui_ephemeral.audio_editor_clip` が指すクリップの `AudioContent.events` への添字。
    #[must_use]
    pub fn selected_audio_event_indices(&self) -> Vec<usize> {
        let Some(key) = self.cur.peph.audio_editor_clip else {
            return Vec::new();
        };
        let Some(sel) = self.cur.selection.time.as_ref() else {
            return Vec::new();
        };
        if !sel.has_lane(LaneRef::AudioLane(key)) {
            return Vec::new();
        }
        let song = self.cur.song_doc.song();
        let Some(clip) = song.clip_by_key(key) else {
            return Vec::new();
        };
        let Some(common::model::ClipContent::Audio(audio)) =
            song.clip_contents.get(&clip.content_id)
        else {
            return Vec::new();
        };
        audio
            .events
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                let start = clip.content_to_song_beat(e.event_start_in_clip_beats);
                sel.intersects(start, e.event_length_beats)
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// オーディオエディタの event 選択を差し替える = **範囲を張り直す**。
    ///
    /// 時間は渡された event の外接区間、レーンは波形行 1 本。
    /// 空を渡すとそのクリップの区間へ落とす (エディタが空表示にならないよう、
    /// ノート選択の解除と同じ扱い)。
    pub(crate) fn set_audio_event_selection(&mut self, indices: &[usize]) {
        let Some(key) = self.cur.peph.audio_editor_clip else {
            return;
        };
        let song = self.cur.song_doc.song();
        let Some(clip) = song.clip_by_key(key).cloned() else {
            return;
        };
        let mut start = f64::INFINITY;
        let mut end = f64::NEG_INFINITY;
        if let Some(common::model::ClipContent::Audio(audio)) =
            song.clip_contents.get(&clip.content_id)
        {
            for i in indices {
                let Some(e) = audio.events.get(*i) else {
                    continue;
                };
                let s = clip.content_to_song_beat(e.event_start_in_clip_beats);
                start = start.min(s);
                end = end.max(s + e.event_length_beats);
            }
        }
        let cell = song.is_session_clip(key);
        let next = if start.is_finite() && end > start {
            common::model::TimeSelection::new(
                start,
                end,
                song.content_lanes_for(key, LaneRef::AudioLane(key)).collect(),
            )
        } else if cell {
            // セルは曲の時間軸に居ないので落とせる区間が無い
            // ([`Song::content_lanes_for`] と同じ理由)。 エディタの表示は
            // `ui_ephemeral.audio_editor_clip` が支えるので範囲は捨てる。
            None
        } else {
            // 選択解除: クリップの区間へ落とす (エディタの表示は保つ)。
            let (s, e) = clip.song_window();
            common::model::TimeSelection::new(s, e, vec![LaneRef::Track(key.track_id)])
        };
        self.set_time_selection(next);
        self.cur.selection.range_anchor = self.cur.selection.time.as_ref().map(|t| t.start_beat);
    }
}

#[cfg(test)]
mod launcher_cell_editing_tests {
    //! r.md #90: ランチャーのセルをピアノロールで開いた後、**ピアノロールの中を
    //! 触ってもセルが開いたまま**であること。
    //!
    //! セルは曲の時間軸に居ない (`start_beat` は常に 0 / `track.clips` にも居ない)
    //! ので、セルのノート選択をアレンジの時間範囲として書き戻すと壊れる。
    //! 壊れ方は 2 通りあって、どちらも同じ根 (`Song::content_lanes_for`) を持つ。
    use common::model::{Clip, ClipContent, ClipKey, ImageContent, ImageEvent, Track};

    use crate::app::{AppData, AppEvent};
    use crate::event_launcher::{LauncherCellKey, LauncherEvent, LauncherRow};
    use crate::widgets::select_modifier::SelectModifier;

    fn build_app() -> AppData {
        crate::test_support::headless_app()
    }

    /// トラック 1 本 + 列 1 本の曲を作り、その行にセルを 1 つ置く。
    fn seed_with_cell(app: &mut AppData) -> ClipKey {
        app.edit_song(|song| {
            song.tracks.clear();
            song.scenes.clear();
            song.tracks.push(Track { id: 1, next_clip_id: 1, ..Track::default() });
            song.ids.next_track_id = 2;
            song.push_scene();
        });
        app.handle_event(AppEvent::Launcher(LauncherEvent::CreateCell {
            row: LauncherRow::Track(1),
            scene_index: 0,
        }));
        let scene_id = app.cur.song_doc.song().scenes[0].id;
        let cell = app
            .cell_in_row_at_scene(LauncherRow::Track(1), scene_id)
            .expect("セルが作られている");
        let LauncherCellKey::Track(key) = cell else {
            panic!("トラック行のセル");
        };
        key
    }

    /// アレンジ側の 0..4 拍に MIDI クリップを 1 つ置く (セルの窓と重なる位置)。
    fn put_arrangement_clip(app: &mut AppData) -> ClipKey {
        let mut key = ClipKey { track_id: 1, clip_id: 0 };
        app.edit_song(|song| {
            let content_id = song.alloc_content_id();
            song.clip_contents.insert(content_id, common::model::ClipContent::default());
            let track = song.track_by_id_mut(1).expect("track");
            let id = track.alloc_clip_id();
            track.clips.push(Clip {
                id,
                start_beat: 0.0,
                length_beats: 4.0,
                content_id,
                ..Clip::default()
            });
            key.clip_id = id;
        });
        key
    }

    /// セルを開いた後にグリッドの空白をクリックしても、セルは開いたまま。
    ///
    /// 空白クリックは幅ゼロの範囲ドラッグ (widget の `range_release`) として届く。
    /// 以前はここでセルの窓をアレンジのトラック行の区間として張り直していたため、
    /// 面タグが `TimeRange` へ倒れて表示集合が空になり、ピアノロールが
    /// 「(クリップが選択されていません)」 になっていた。
    #[test]
    fn セルを開いた後に空白をクリックしてもセルは開いたまま() {
        let mut app = build_app();
        let cell = seed_with_cell(&mut app);
        app.open_cell_editor(LauncherCellKey::Track(cell));
        assert_eq!(app.shown_pianoroll_clips(), vec![cell], "ダブルクリックで開く");

        app.set_pianoroll_rect_selection(2.0, 2.0, 60, 60);
        assert_eq!(app.shown_pianoroll_clips(), vec![cell], "空白クリック後も開いたまま");

        // ノートを選んで (= 面タグが Notes へ移る) から、もう一度空白クリック。
        app.handle_event(AppEvent::AddNote {
            key: cell,
            start_beat: 1.0,
            duration: 1.0,
            pitch: 60,
        });
        assert_eq!(app.shown_pianoroll_clips(), vec![cell]);
        app.set_pianoroll_rect_selection(2.0, 2.0, 60, 60);
        assert_eq!(app.shown_pianoroll_clips(), vec![cell], "ノート選択を解除しても開いたまま");
    }

    /// セルのノートを選んでも、アレンジのクリップは巻き込まれない。
    ///
    /// セルの窓は常に 0 拍始まりなので、トラック行の区間として張ると「曲頭に
    /// 居るだけの無関係なクリップ」が表示集合に割り込む。 しかも開始拍順に
    /// 並ぶので先頭に入り、packed note id の `clip_slot` がずれて
    /// ノート選択が別のクリップを指す。
    #[test]
    fn セルのノートを選んでもアレンジのクリップは混ざらない() {
        let mut app = build_app();
        let cell = seed_with_cell(&mut app);
        let arranged = put_arrangement_clip(&mut app);
        app.open_cell_editor(LauncherCellKey::Track(cell));

        app.handle_event(AppEvent::AddNote {
            key: cell,
            start_beat: 1.0,
            duration: 1.0,
            pitch: 60,
        });

        assert_eq!(app.shown_pianoroll_clips(), vec![cell], "映るのはセルだけ");
        assert!(
            !app.selected_clip_refs().contains(&arranged),
            "アレンジのクリップは選択されない"
        );
    }

    /// アレンジのクリップを選んだらセル選択は降り、ピアノロールもそちらへ移る
    /// (オブジェクト選択は 1 面だけ)。
    #[test]
    fn アレンジのクリップを選ぶとセル選択は降りる() {
        let mut app = build_app();
        let cell = seed_with_cell(&mut app);
        let arranged = put_arrangement_clip(&mut app);
        app.open_cell_editor(LauncherCellKey::Track(cell));
        assert_eq!(app.shown_pianoroll_clips(), vec![cell]);

        app.handle_event(AppEvent::SelectClip { target: arranged, additive: false });

        assert!(
            app.cur.selection.selected_launcher_cells.is_empty(),
            "セル選択は降りる (選択枠も消える)"
        );
        assert_eq!(app.shown_pianoroll_clips(), vec![arranged], "ピアノロールはアレンジへ移る");
    }

    /// セルの中身を画像 1 event (x = 0.25) にする。
    fn make_cell_image(app: &mut AppData, cell: ClipKey) {
        app.edit_song(|song| {
            let content_id = song
                .track_by_id(cell.track_id)
                .and_then(|t| t.clip_by_id(cell.clip_id))
                .map(|c| c.content_id)
                .expect("セルが居る");
            song.clip_contents.insert(
                content_id,
                ClipContent::Image(ImageContent {
                    events: vec![ImageEvent {
                        x: 0.25,
                        event_length_beats: 4.0,
                        ..ImageEvent::default()
                    }],
                }),
            );
        });
    }

    /// r.md #97: セルを選ぶとインスペクタの対象になり、 画像クリップの欄 (x / y ...) が
    /// 出て、 その編集がセルに効く。 曲頭に居るだけのアレンジのクリップは混ざらない。
    ///
    /// 以前は「選択されているクリップ」 の導出 (`selected_clip_refs`) がアレンジの
    /// 範囲しか見ておらず、 セル選択中はインスペクタが「クリップ未選択」 扱いだった。
    #[test]
    fn セルを選ぶと画像パラメータがインスペクタに出て編集がセルに効く() {
        let mut app = build_app();
        let cell = seed_with_cell(&mut app);
        make_cell_image(&mut app, cell);
        let _arranged = put_arrangement_clip(&mut app);

        app.select_launcher_cell(LauncherCellKey::Track(cell), SelectModifier::Single, crate::event_launcher::LauncherPane::Band);

        assert_eq!(app.inspector_target_refs(), vec![cell], "対象はセルだけ");
        assert_eq!(app.selected_clip_ref(), Some(cell));
        assert_eq!(
            app.arrangement_selected_clip_refs(),
            Vec::<ClipKey>::new(),
            "アレンジ widget のハイライト集合にセルは混ざらない"
        );
        let rep = app.inspector_selection().rep().expect("代表はセル");
        assert_eq!(rep.key, cell);
        assert!(app.inspector_image_event_summary(rep).is_some(), "画像の欄が出る");
        assert_eq!(app.image_first_event(cell, |e| e.x), Some(0.25));

        app.handle_event(AppEvent::SetClipImageX { target: cell, value: 0.75 });
        assert_eq!(app.image_first_event(cell, |e| e.x), Some(0.75), "編集がセルの event に届く");
    }

    /// セルを開いたあとピアノロールの中を触っても (= 面タグが `Notes` へ倒れても)
    /// インスペクタの対象はセルのまま (r.md #90 と同じ根拠、 対象の判定はタグを見ない)。
    #[test]
    fn ピアノロール内を触ってもインスペクタの対象はセルのまま() {
        let mut app = build_app();
        let cell = seed_with_cell(&mut app);
        app.open_cell_editor(LauncherCellKey::Track(cell));
        app.handle_event(AppEvent::AddNote {
            key: cell,
            start_beat: 1.0,
            duration: 1.0,
            pitch: 60,
        });
        app.set_pianoroll_rect_selection(0.5, 1.5, 59, 61);

        assert_eq!(app.shown_pianoroll_clips(), vec![cell], "ノートを囲んでもセルは開いたまま");
        assert_eq!(app.inspector_target_refs(), vec![cell]);
        assert_eq!(app.selected_clip_ref(), Some(cell));
    }

    /// r.md #119: Ctrl+A は 1 回目でポインタ行の全ノート、 2 回目で全ノート。 行にノートが
    /// 無い / grid 外なら即全ノート。 全ノート選択済みなら冪等。
    #[test]
    fn ピアノロールのctrl_aは行の全ノートから全ノートへ段階拡大する() {
        use common::model::LaneRef;
        let mut app = build_app();
        let cell = seed_with_cell(&mut app);
        app.open_cell_editor(LauncherCellKey::Track(cell));
        for (start, pitch) in [(0.0, 60), (2.0, 60), (1.0, 64)] {
            app.handle_event(AppEvent::AddNote { key: cell, start_beat: start, duration: 1.0, pitch });
        }
        let row60 = LaneRef::KeyTrack { clip: cell, pitch: 60 };
        let row64 = LaneRef::KeyTrack { clip: cell, pitch: 64 };
        let sel = |app: &AppData| app.cur.selection.time.clone().expect("範囲がある");

        // 1 回目: 行 60 の 2 つ (0..3 拍、 行 60 だけ)。
        app.select_all_pianoroll(Some(60));
        let s = sel(&app);
        assert_eq!((s.start_beat, s.end_beat), (0.0, 3.0));
        assert_eq!(s.lanes, vec![row60]);
        // 2 回目: 全ノート (0..3 拍、 行 60 + 64)。
        app.select_all_pianoroll(Some(60));
        let s = sel(&app);
        assert_eq!((s.start_beat, s.end_beat), (0.0, 3.0));
        assert!(s.lanes.contains(&row60) && s.lanes.contains(&row64) && s.lanes.len() == 2);
        // 全ノート選択済みで別の行を指しても、 その行だけに縮む (段の判定は「前段と一致するか」)。
        app.select_all_pianoroll(Some(64));
        let s = sel(&app);
        assert_eq!((s.start_beat, s.end_beat, s.lanes), (1.0, 2.0, vec![row64]));
        // 行にノートが無い → 即全ノート。 grid 外 (None) も同じ。
        app.select_all_pianoroll(Some(72));
        assert_eq!(sel(&app).lanes.len(), 2);
        app.set_pianoroll_rect_selection(5.0, 5.0, 60, 60);
        app.select_all_pianoroll(None);
        assert_eq!(sel(&app).lanes.len(), 2);
    }
}
