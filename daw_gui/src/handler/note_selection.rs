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

use std::collections::{HashMap, HashSet};

use crate::handler::pianoroll_open::is_note_range;
use crate::note_ops::{NoteKey, NoteLookup, NoteRef};
use crate::state::*;
use common::model::{ClipKey, ContentId, LaneRef, Song, TimeSelection};

/// [`NoteKey`] を解決した 1 件 ([`AppData::resolve_note_entries`])。
pub(crate) struct NoteEntry<'s, T> {
    /// 所属 content の代表 (その content を見せている entry のうち、表示順で最初のクリップ)。
    pub rep: ClipKey,
    /// `at.key.clip` = この entry を見せていたクリップ (座標系 = そのクリップの content 原点)。
    pub at: NoteRef<'s>,
    pub payload: T,
}

/// `entries` を代表のクリップごとに束ねる。束は表示順 (`shown`)、束の中は渡された順。
pub(crate) fn group_by_rep<'s, T>(
    shown: &[ClipKey],
    entries: Vec<NoteEntry<'s, T>>,
) -> Vec<(ClipKey, Vec<NoteEntry<'s, T>>)> {
    let mut groups: Vec<(ClipKey, Vec<NoteEntry<'s, T>>)> = Vec::new();
    let mut at: HashMap<ClipKey, usize> = HashMap::new();
    for e in entries {
        let i = *at.entry(e.rep).or_insert_with(|| {
            groups.push((e.rep, Vec::new()));
            groups.len() - 1
        });
        groups[i].1.push(e);
    }
    let order = display_order(shown);
    groups.sort_by_key(|(rep, _)| order(rep));
    groups
}

/// 表示順で何番目のクリップか。出ていないクリップは後ろ。
fn display_order(shown: &[ClipKey]) -> impl Fn(&ClipKey) -> usize + use<> {
    let order: HashMap<ClipKey, usize> = shown.iter().enumerate().map(|(i, k)| (*k, i)).collect();
    move |key| order.get(key).copied().unwrap_or(usize::MAX)
}

/// 鍵盤行 `rows` (クリップと pitch) を選ぶときに範囲へ入れるレーン ([`Song::content_lanes_for`])。重複は除く。
pub(super) fn key_track_lanes(song: &Song, rows: impl IntoIterator<Item = (ClipKey, u8)>) -> Vec<LaneRef> {
    let mut rows_seen = HashSet::new();
    let mut lanes_seen = HashSet::new();
    rows.into_iter()
        .filter(|row| rows_seen.insert(*row))
        .flat_map(|(clip, pitch)| song.content_lanes_for(clip, LaneRef::KeyTrack { clip, pitch }))
        .filter(|lane| lanes_seen.insert(*lane))
        .collect()
}

/// `notes` を全部覆う範囲 = 外接する時間 × 鍵盤行 (ピッチは飛び飛びでよい)。1 つも無ければ `None`。
fn range_covering<'s>(song: &Song, notes: impl Iterator<Item = NoteRef<'s>>) -> Option<TimeSelection> {
    let mut start = f64::INFINITY;
    let mut end = f64::NEG_INFINITY;
    let rows = notes.map(|n| {
        let s = n.origin + n.note.start_beat;
        start = start.min(s);
        end = end.max(s + n.note.duration_beats);
        (n.key.clip, n.note.pitch)
    });
    let lanes = key_track_lanes(song, rows);
    TimeSelection::new(start, end, lanes)
}

impl AppData {
    /// `entries` を [`NoteEntry`] に解決する。消えたノートとロック中のクリップの entry は落とす。
    ///
    /// **同じノートが複数の住所を持ちうる**のが要点 — 同じ content を linked clip 2 本で同時に表示すると、
    /// ノートはクリップごとに別の [`NoteKey`] で出る (矩形選択は表示中の全クリップに鍵盤行を足す)。
    /// content を編集する側は代表のクリップでまとめて content ごとに 1 回だけ触る
    /// ([`Self::for_each_note_clip_group`]、見せていたクリップごとの座標系が要る分割は `handler::split`)。
    pub(crate) fn resolve_note_entries<T>(
        &self,
        shown: &[ClipKey],
        entries: impl IntoIterator<Item = (NoteKey, T)>,
    ) -> Vec<NoteEntry<'_, T>> {
        let mut lookup = NoteLookup::new(self.cur.song_doc.song());
        let mut out: Vec<NoteEntry<'_, T>> = entries
            .into_iter()
            .filter_map(|(key, payload)| Some(NoteEntry { rep: key.clip, at: lookup.get(key)?, payload }))
            .filter(|e| !self.is_pianoroll_clip_locked_in(shown, e.rep))
            .collect();
        let order = display_order(shown);
        let mut rep: HashMap<ContentId, ClipKey> = HashMap::new();
        for e in &out {
            let r = rep.entry(e.at.clip.content_id).or_insert(e.rep);
            if order(&e.rep) < order(r) {
                *r = e.rep;
            }
        }
        for e in &mut out {
            e.rep = rep[&e.at.clip.content_id];
        }
        out
    }

    /// 選択されているノート。 **範囲からの導出**。
    ///
    /// 並びは表示順 ([`Self::shown_pianoroll_clips`]) × content の中の並び順。最後の 1 つがアンカー。
    /// 隠れたノートは、直接クリックした 1 つ (`SelectionState::hidden_note`) だけが入る。
    pub(crate) fn selected_notes(&self) -> impl Iterator<Item = NoteRef<'_>> {
        // 鍵盤行 1 本 = 1 bit (pitch)。行の集合をクリップごとに 1 回だけまとめ、ノートごとの線形探索をしない。
        let pitch_bit = |pitch: u8| 1u128.checked_shl(u32::from(pitch)).unwrap_or(0);
        let sel = self.cur.selection.time.as_ref();
        let mut rows: HashMap<ClipKey, u128> = HashMap::new();
        for lane in sel.into_iter().flat_map(|sel| &sel.lanes) {
            if let LaneRef::KeyTrack { clip, pitch } = *lane {
                *rows.entry(clip).or_default() |= pitch_bit(pitch);
            }
        }
        // **鍵盤行が 1 つも無ければノートは選ばれていない。** 表示クリップを引かない — 引くと、
        // アレンジャーの範囲を持っているだけのフレームでも表示クリップの解決と
        // 全ノート走査が毎フレーム走る (`edit_surface` / view_build から呼ばれる)。
        let shown = if rows.is_empty() { Vec::new() } else { self.shown_pianoroll_clips() };
        let song = self.cur.song_doc.song();
        let picked = move |n: &NoteRef<'_>, pitches: u128| {
            pitches & pitch_bit(n.note.pitch) != 0
                && self.is_note_workable(n)
                && sel.is_some_and(|sel| sel.intersects(n.origin + n.note.start_beat, n.note.duration_beats))
        };
        shown
            .into_iter()
            .filter_map(move |key| Some((key, *rows.get(&key)?)))
            .flat_map(move |(key, pitches)| NoteRef::in_clip(song, key).filter(move |n| picked(n, pitches)))
    }

    /// 選択のアンカー = [`Self::selected_notes`] の最後の 1 音。
    pub(crate) fn anchor_selected_note(&self) -> Option<NoteRef<'_>> {
        self.selected_notes().last()
    }

    /// [`Self::selected_notes`] の住所だけ。
    #[must_use]
    pub fn selected_note_ids(&self) -> Vec<NoteKey> {
        self.selected_notes().map(|n| n.key).collect()
    }

    /// 操作が効くノートか = 隠れていないか、直接クリックして選んである隠れたノート。編集の取り消しなどでノートか範囲だけが
    /// 動くと選択から外れるので、覚えた住所だけでなく、いまの範囲に入っているかも見る。
    pub(crate) fn is_note_workable(&self, n: &NoteRef<'_>) -> bool {
        !n.is_hidden()
            || self.cur.selection.hidden_note == Some(n.key)
                && self.cur.selection.time.as_ref().is_some_and(|sel| {
                    sel.has_lane(LaneRef::KeyTrack { clip: n.key.clip, pitch: n.note.pitch })
                        && sel.intersects(n.origin + n.note.start_beat, n.note.duration_beats)
                })
    }

    /// `keys` を選んだとき、その中の隠れたノートの最後の 1 つを、選んだままにする例外として覚える。
    pub(super) fn hold_hidden_note(&mut self, keys: &[NoteKey]) {
        let mut lookup = NoteLookup::new(self.cur.song_doc.song());
        self.cur.selection.hidden_note =
            keys.iter().rev().copied().find(|&key| lookup.get(key).is_some_and(|n| n.is_hidden()));
    }

    /// ピアノロールに出ている、鳴る全部のノート。並びは [`Self::selected_notes`] と同じ。
    pub(crate) fn shown_notes(&self) -> impl Iterator<Item = NoteRef<'_>> {
        let song = self.cur.song_doc.song();
        let notes = self.shown_pianoroll_clips().into_iter().flat_map(|key| NoteRef::in_clip(song, key));
        notes.filter(|n| !n.is_hidden())
    }

    /// ノート選択を差し替える = **範囲を張り直す** ([`range_covering`])。消えたノートは飛ばす。
    /// 選ぶノートが無ければ選択解除 (クリップは開いたまま、[`Self::set_note_range`])。編集で窓の外へ出たノートは、
    /// それが鳴るクリップの側で選ぶ。鳴るクリップが出ていないノートは、最後の 1 つだけ選べる。
    pub(crate) fn set_note_selection(&mut self, keys: &[NoteKey]) {
        let song = self.cur.song_doc.song();
        let homes = self.note_homes(&self.shown_pianoroll_clips());
        let mut lookup = NoteLookup::new(song);
        let mut notes: Vec<NoteRef<'_>> = Vec::with_capacity(keys.len());
        let mut anchor = self.cur.selection.range_anchor;
        for &key in keys {
            let Some(n) = lookup.get(key) else { continue };
            let home = homes.of(&n);
            if anchor == Some(RangeEnd::Note(key)) {
                anchor = Some(RangeEnd::Note(home));
            }
            notes.extend(lookup.get(home));
        }
        let keys: Vec<NoteKey> = notes.iter().map(|n| n.key).collect();
        let next = range_covering(song, notes.into_iter());
        self.set_note_range(next);
        self.cur.selection.range_anchor = anchor;
        self.anchor_among(keys.iter().copied().map(RangeEnd::Note));
        self.hold_hidden_note(&keys);
    }

    /// 編集 `edit` の間、選んでいるノートを選んだままにする (ノートの位置や音程を書き換える操作の共通の口)。
    ///
    /// 選択は範囲からの導出なので、編集で動いたノートは範囲から外れる。**編集前**に選んでいたノートを、編集後の位置で
    /// 選び直す (消えたノートは外れる)。1 つの操作につき 1 回だけ — 束ごとに選び直すと、動いた後のノートと動く前のノートを
    /// 一緒に囲む範囲が途中にでき、間に居る選んでいないノートまで拾う。選んでいるノートが 1 つも変わらなければ範囲に触らない。
    pub(crate) fn keep_note_selection<R>(&mut self, edit: impl FnOnce(&mut Self) -> R) -> R {
        type Place = (f64, f64, u8);
        let place = |n: &NoteRef<'_>| (n.note.start_beat, n.note.duration_beats, n.note.pitch);
        let before: Vec<(NoteKey, Place)> = self.selected_notes().map(|n| (n.key, place(&n))).collect();
        let out = edit(self);
        let mut lookup = NoteLookup::new(self.cur.song_doc.song());
        if before.iter().any(|&(key, was)| lookup.get(key).is_none_or(|n| place(&n) != was)) {
            let keys: Vec<NoteKey> = before.into_iter().map(|(key, _)| key).collect();
            self.set_note_selection(&keys);
        }
        out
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
        let lanes = self.key_rows_between(&self.shown_pianoroll_clips(), pitch_lo, pitch_hi);
        // 幅ゼロのドラッグ (= ただのクリック) はノート選択の解除。
        self.set_note_range(TimeSelection::new(start_beat, end_beat, lanes));
    }

    /// 1 つのノートをクリックで選ぶ (`docs/plan_range_selection.md` §1)。
    ///
    /// `additive` (Ctrl+クリック) ならその鍵盤行を範囲に足し、時間を外接まで広げる
    /// (アレンジャーの Ctrl+クリックと同じ規則)。 そうでなければそのノートだけ。描く・貼る先もそのクリップになる。
    pub(crate) fn select_note(&mut self, key: NoteKey, additive: bool) {
        let song = self.cur.song_doc.song();
        let found = NoteRef::in_clip(song, key.clip).find(|n| n.key == key);
        let Some(next) = range_covering(song, found.into_iter()) else {
            return;
        };
        // 広げる前に見る (広げた範囲に、もう選んでいない隠れたノートが入ることがある)。
        let mut hidden: Vec<NoteKey> = self.selected_notes().filter(NoteRef::is_hidden).map(|n| n.key).collect();
        self.cur.peph.pianoroll_focus_clip = Some(key.clip);
        self.cur.selection.range_anchor = Some(RangeEnd::Note(key));
        if additive && let Some(sel) = self.cur.selection.time.as_mut().filter(|sel| is_note_range(sel)) {
            sel.extend(next.start_beat, next.end_beat, next.lanes);
            self.open_selected_note_clips();
            self.drop_cell_selection_if_arrangement();
            self.follow_edited_time_selection();
            hidden.push(key);
            self.hold_hidden_note(&hidden);
        } else {
            self.set_note_range(Some(next));
            self.hold_hidden_note(&[key]);
        }
    }

    /// 表示中クリップの**全ノート**を選択する (`Ctrl+A` の最上段)。
    pub(crate) fn select_all_shown_notes(&mut self) {
        let next = self.shown_notes_selection(|_| true);
        self.set_note_range(next);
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
        let row = hover_pitch.and_then(|p| self.shown_notes_selection(|n| n.note.pitch == p));
        match row {
            Some(row) if self.cur.selection.time.as_ref() != Some(&row) => self.set_note_range(Some(row)),
            _ => self.select_all_shown_notes(),
        }
    }

    /// 表示中クリップのうち `keep` に通るノートを全部覆う範囲 (ノートの外接区間 × そのノートの
    /// 鍵盤行レーン)。 該当ノートが無ければ `None`。
    fn shown_notes_selection(&self, keep: impl Fn(&NoteRef<'_>) -> bool) -> Option<TimeSelection> {
        range_covering(self.cur.song_doc.song(), self.shown_notes().filter(keep))
    }
}

impl AppData {
    /// ノート選択を解除する。
    ///
    /// 選択の SSoT は範囲 1 本なので、**ピアノロールの範囲 (鍵盤行を含む範囲) の
    /// ときだけ**捨てる。 アレンジャーの範囲が立っている状態でノート編集の後始末が
    /// 走っても、アレンジの選択を巻き込まない。
    pub(crate) fn clear_note_selection(&mut self) {
        if self.cur.selection.time.as_ref().is_some_and(is_note_range) {
            self.set_note_range(None);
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
        let events = self.audio_events(key);
        let picked: Vec<_> =
            indices.iter().filter_map(|i| events.get(*i)).map(|e| RangeEnd::AudioEvent { clip: key, event: e.id }).collect();
        self.set_time_selection(next);
        self.anchor_among(picked);
    }
}

#[cfg(test)]
mod tests {
    use common::model::{Clip, ClipContent, ClipKey, LaneRef, MidiContent, Note, TimeSelection, Track};
    use common::scale::{Scale, ScaleChange};

    use crate::app::{AppData, AppEvent, NoteKey, NotePlacement, QuantizePitchTarget};

    /// `tracks` = トラックごとのノート `(拍, 長さ, pitch)` (id は並び順に 1 から)。1 本に頭 0 拍・64 拍のクリップを 1 つ
    /// ずつ置き、全部をピアノロールに出す。
    fn app_with_tracks(tracks: &[&[(f64, f64, u8)]]) -> (AppData, Vec<ClipKey>) {
        let mut app = crate::test_support::headless_app();
        app.edit_song(|song| {
            song.tracks.clear();
            for (notes, track_id) in tracks.iter().zip(1..) {
                let note = |(&(start_beat, duration_beats, pitch), id)| Note { id, start_beat, duration_beats, pitch, ..Note::default() };
                let notes: Vec<Note> = notes.iter().zip(1..).map(note).collect();
                let content_id = song.alloc_content_id();
                let next_note_id = notes.len() as u32 + 1;
                song.clip_contents.insert(content_id, ClipContent::Midi(MidiContent { notes, next_note_id, ..MidiContent::default() }));
                let clip = Clip { id: 1, length_beats: 64.0, content_id, ..Clip::default() };
                song.tracks.push(Track { id: track_id, clips: vec![clip], next_clip_id: 2, ..Track::default() });
            }
        });
        let clips: Vec<ClipKey> = (1..).take(tracks.len()).map(|track_id| ClipKey { track_id, clip_id: 1 }).collect();
        app.handle_event(AppEvent::SetClipSelection(clips.clone()));
        assert_eq!(app.shown_pianoroll_clips(), clips, "前提: 全部出ている");
        (app, clips)
    }

    const HIDDEN: (u32, f64, u8) = (1, 0.0, 60);

    /// 頭を 2 拍詰めたクリップ (窓は中身の 2..8)。隠れた長いノート 1 (0..8) と、鳴るノート 2 (3..4)。
    fn app_with_a_hidden_note() -> (AppData, ClipKey) {
        let (mut app, clips) = app_with_tracks(&[&[(0.0, 8.0, 60), (3.0, 1.0, 62)]]);
        app.edit_song(|song| {
            let clip = &mut song.tracks[0].clips[0];
            (clip.start_beat, clip.length_beats, clip.content_offset_beats) = (2.0, 6.0, 2.0);
        });
        app.handle_event(AppEvent::SetClipSelection(clips.clone()));
        (app, clips[0])
    }

    fn notes_in(app: &AppData, clip: ClipKey) -> Vec<(u32, f64, u8)> {
        app.notes_of(clip).iter().map(|n| (n.id, n.start_beat, n.pitch)).collect()
    }

    /// 隠れたノートには、全選択・範囲・E・音階へ寄せる、のどれも効かない。
    #[test]
    fn 隠れたノートには選ぶ操作もまとめての操作も効かない() {
        let (mut app, clip) = app_with_a_hidden_note();
        app.select_all_pianoroll(None);
        assert_eq!(app.selected_note_ids(), vec![NoteKey { clip, note: 2 }]);
        app.delete_current_surface(true);
        assert_eq!(notes_in(&app, clip), vec![HIDDEN], "全選択して消す");
        app.select_all_pianoroll(Some(60));
        app.delete_current_surface(true);
        assert_eq!(notes_in(&app, clip), vec![HIDDEN], "隠れたノートしか無いクリップで全選択して消す");

        // 尻が窓に掛かっている所を、鍵盤の行ごと範囲で囲む。
        let (mut app, clip) = app_with_a_hidden_note();
        app.set_pianoroll_rect_selection(1.0, 6.0, 60, 60);
        app.delete_current_surface(true);
        assert_eq!(notes_in(&app, clip), vec![HIDDEN, (2, 3.0, 62)], "範囲で囲んで消す");

        app.handle_event(AppEvent::ClearNoteSelection);
        app.split_notes(crate::event_split::SplitAt::Grid);
        assert_eq!(app.notes_of(clip)[0].duration_beats, 8.0, "何も選ばずに割る");

        app.edit_song(|song| {
            song.scale_changes = vec![ScaleChange { beat: 0.0, root: 11, scale: Scale::Major }];
        });
        app.handle_event(AppEvent::QuantizePitchesToScale(QuantizePitchTarget::SelectedClipAllNotes));
        let pitches: Vec<u8> = app.notes_of(clip).iter().map(|n| n.pitch).collect();
        assert!(pitches[0] == 60 && pitches[1] != 62, "鳴るノートだけ寄る: {pitches:?}");
    }

    /// 割った片方だけを開いて全部消しても、もう片方で鳴るノートは残る。
    #[test]
    fn 割った片方の全選択と削除はもう片方のノートを消さない() {
        let (mut app, clips) = app_with_tracks(&[&[(1.0, 1.0, 60), (5.0, 1.0, 60)]]);
        app.edit_song(|song| {
            let clips = &mut song.tracks[0].clips;
            clips[0].length_beats = 4.0;
            clips.push(Clip { id: 2, start_beat: 4.0, content_offset_beats: 4.0, ..clips[0].clone() });
        });
        app.handle_event(AppEvent::SetClipSelection(clips.clone()));
        app.select_all_pianoroll(None);
        app.delete_current_surface(true);
        assert_eq!(notes_in(&app, clips[0]), vec![(2, 5.0, 60)]);
    }

    /// 直接クリックした隠れたノートだけは選べて、続けて編集できる。別のノートを選べば外れる。
    #[test]
    fn 直接クリックした隠れたノートだけは編集できる() {
        let (mut app, clip) = app_with_a_hidden_note();
        let key = |note| NoteKey { clip, note };
        app.handle_event(AppEvent::SelectNote { note: key(1), additive: false });
        assert_eq!(app.selected_note_ids(), vec![key(1)]);
        for _ in 0..2 {
            app.handle_event(AppEvent::NudgeSelectedNotePitch { octave: false, steps: -1 });
        }
        assert_eq!(notes_in(&app, clip)[0], (1, 0.0, 58));
        // 取り消すと、ノートだけが範囲の外へ戻る。
        app.handle_event(AppEvent::Undo);
        let first = app.notes_of(clip)[0].pitch;
        assert_eq!((first, app.selected_note_ids()), (60, vec![]), "前提: 選択から外れる");
        let works = |n: crate::note_ops::NoteRef<'_>| app.is_note_workable(&n);
        let at = crate::note_ops::NoteRef::in_clip(app.cur.song_doc.song(), clip).map(works).collect::<Vec<_>>();
        assert_eq!(at, vec![false, true], "選択から外れたら効かない");

        app.handle_event(AppEvent::SelectNote { note: key(1), additive: false });
        app.select_all_pianoroll(None);
        assert_eq!(app.selected_note_ids(), vec![key(2)]);
        let sel = app.cur.selection.time.clone().expect("範囲");
        assert_eq!((sel.start_beat, sel.end_beat), (3.0, 4.0), "範囲も隠れたノートまで広げない");
    }

    /// 隠れたノートを複製した後に別のノートを足しても、元の隠れたノートは選び直されない。
    #[test]
    fn 複製した後に足しても元の隠れたノートは選ばれない() {
        let (mut app, clips) = app_with_tracks(&[&[(1.0, 2.0, 60), (3.0, 1.0, 60)]]);
        let clip = clips[0];
        app.edit_song(|song| {
            let clip = &mut song.tracks[0].clips[0];
            (clip.start_beat, clip.length_beats, clip.content_offset_beats) = (2.0, 14.0, 2.0);
        });
        app.handle_event(AppEvent::SetClipSelection(clips));
        let key = |note| NoteKey { clip, note };
        app.handle_event(AppEvent::SelectNote { note: key(1), additive: false });
        app.handle_event(AppEvent::DuplicateSelectedNotes);
        app.handle_event(AppEvent::SelectNote { note: key(2), additive: true });
        assert!(!app.selected_note_ids().contains(&key(1)), "{:?}", app.selected_note_ids());
    }

    /// 257 個以上のクリップを並べて出しても、編集は選んだノートのクリップにだけ効く (以前は 257 個目から先頭のクリップへ
    /// 戻って、そちらの同じ番号のノートが動いた / 消えた)。
    #[test]
    fn クリップを_257_個以上出してもノートの編集はそのクリップにだけ効く() {
        let (mut app, clips) = app_with_tracks(&[&[(0.0, 0.5, 60)][..]; 300]);
        // 元の高さ (60) から変わったノートのクリップ (何個目か)。`None` = 消えた。
        let changed = |app: &AppData| -> Vec<(usize, Option<u8>)> {
            let pitches = clips.iter().map(|&clip| app.notes_of(clip).first().map(|n| n.pitch));
            (1..).zip(pitches).filter(|&(_, pitch)| pitch != Some(60)).collect()
        };
        app.handle_event(AppEvent::SetNoteSelection(vec![NoteKey { clip: clips[256], note: 1 }]));
        app.handle_event(AppEvent::NudgeSelectedNotePitch { octave: false, steps: 1 });
        assert_eq!(changed(&app), [(257, Some(61))]);
        // Delete キー。
        app.delete_current_surface(false);
        assert_eq!(changed(&app), [(257, None)]);
    }

    /// クリップを跨いで選んだノートを動かしても、選んでいないノートは選択に混ざらない (クリップごとに選び直すと、動いた後の
    /// ノートと動く前のノートを一緒に囲む範囲が途中にでき、間に居るノートまで拾う)。
    #[test]
    fn クリップを跨いで動かしても選んでいないノートは選択に混ざらない() {
        let (mut app, clips) = app_with_tracks(&[&[(0.0, 1.0, 60), (10.0, 1.0, 60)], &[(8.0, 1.0, 62)]]);
        let picked = [clips[0], clips[1]].map(|clip| NoteKey { clip, note: 1 });
        app.handle_event(AppEvent::SetNoteSelection(picked.to_vec()));
        app.handle_event(AppEvent::PlaceNotes(NotePlacement::moving([(picked[0], 20.0, 60), (picked[1], 28.0, 62)])));
        assert_eq!(app.selected_note_ids(), picked);
    }

    /// ノートを選んでいないときの編集 (`Shift+P` = クリップの全ノートを寄せる) は、アレンジの範囲を変えない。
    #[test]
    fn ノートを選んでいないときの編集はアレンジの範囲を変えない() {
        let (mut app, clips) = app_with_tracks(&[&[(2.0, 1.0, 61)]]);
        app.edit_song(|song| song.scale_changes.push(ScaleChange { beat: 0.0, root: 0, scale: Scale::Major }));
        let range = TimeSelection::new(1.0, 5.0, vec![LaneRef::Track(clips[0].track_id)]);
        app.set_time_selection(range.clone());
        app.handle_event(AppEvent::QuantizePitchesToScale(QuantizePitchTarget::SelectedClipAllNotes));
        assert_ne!(app.notes_of(clips[0])[0].pitch, 61, "前提: 寄っている");
        assert_eq!(app.cur.selection.time, range);
    }

    /// 範囲の終わりからはみ出すノートを `D` で複製しても、元のノートは残る (複製の頭で切れる)。
    #[test]
    fn 範囲からはみ出すノートを複製しても元のノートは残る() {
        let (mut app, clips) = app_with_tracks(&[&[(0.0, 5.0, 60)]]);
        app.set_pianoroll_rect_selection(0.0, 4.0, 60, 60);
        app.handle_event(AppEvent::DuplicateSelectedNotes);
        let spans: Vec<(f64, f64)> = app.notes_of(clips[0]).iter().map(|n| (n.start_beat, n.duration_beats)).collect();
        assert_eq!(spans, vec![(0.0, 4.0), (4.0, 5.0)]);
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
        app.handle_event(AppEvent::DrawNote { key: cell, at: 1.0, len: 1.0, pitch: 60, alt: false });
        assert_eq!(app.shown_pianoroll_clips(), vec![cell]);
        app.set_pianoroll_rect_selection(2.0, 2.0, 60, 60);
        assert_eq!(app.shown_pianoroll_clips(), vec![cell], "ノート選択を解除しても開いたまま");
    }

    /// セルのノートを選んでも、アレンジのクリップは巻き込まれない。
    ///
    /// セルの窓は常に 0 拍始まりなので、トラック行の区間として張ると「曲頭に
    /// 居るだけの無関係なクリップ」が表示集合に割り込む。
    #[test]
    fn セルのノートを選んでもアレンジのクリップは混ざらない() {
        let mut app = build_app();
        let cell = seed_with_cell(&mut app);
        let arranged = put_arrangement_clip(&mut app);
        app.open_cell_editor(LauncherCellKey::Track(cell));

        app.handle_event(AppEvent::DrawNote { key: cell, at: 1.0, len: 1.0, pitch: 60, alt: false });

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
        assert_eq!(app.image_first_event_of(rep.clip, |e| e.x), Some(0.25), "画像の欄が出る");

        app.handle_event(AppEvent::SetClipImageParam { target: cell, param: common::model::ImageBuiltinParam::X, value: 0.75 });
        assert_eq!(app.image_first_event(cell, |e| e.x), Some(0.75), "編集がセルの event に届く");
    }

    /// セルを開いたあとピアノロールの中を触っても (= 面タグが `Notes` へ倒れても)
    /// インスペクタの対象はセルのまま (r.md #90 と同じ根拠、 対象の判定はタグを見ない)。
    #[test]
    fn ピアノロール内を触ってもインスペクタの対象はセルのまま() {
        let mut app = build_app();
        let cell = seed_with_cell(&mut app);
        app.open_cell_editor(LauncherCellKey::Track(cell));
        app.handle_event(AppEvent::DrawNote { key: cell, at: 1.0, len: 1.0, pitch: 60, alt: false });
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
            app.handle_event(AppEvent::DrawNote { key: cell, at: start, len: 1.0, pitch, alt: false });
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
