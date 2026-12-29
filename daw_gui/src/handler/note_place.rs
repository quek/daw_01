//! handler::note_place — ピアノロールでノートを置く (動かす / 描く / 貼る / 写す / 伸縮する) 口。
//!
//! どれも [`common::model::Song::plan_note_landing`] が出した「置いた後の姿」を書く: ノートは置いた所のクリップのものになり、
//! クリップが無ければ窓が小節単位で伸びる (`docs/plan_note_ownership.md`)。掴んでいる間の試し鳴らし (`handler::note_audition`) も同じ計画を見る。
//! 拍はどれも**ピアノロールの軸の拍** ([`common::model::Song::editor_origin_beat`])。

use std::collections::{HashMap, HashSet};

use common::model::{
    Clip, ClipKey, ContentId, LaneRef, MIN_NOTE_LEN_BEATS, Note, NoteBlocked, NoteLanding, NoteOutcome, NoteSource, NoteWant,
    PlacedNote, RangeCopy, Song, TimeSelection,
};

use crate::note_ops::{NoteKey, NoteLookup, NotePlacement, NoteRef, PlaceKind};
use crate::state::{AppData, RangeEnd};

pub(crate) const BLOCKED: &str = "ノートの入らないクリップの上には置けません";

/// 同じ中身を同じ所に重ねて出しているクリップ (割った片・並べて開いたセル) の表。そこでは 1 つのノートがどのクリップの
/// 住所でも出るので、窓の外にある方は、鳴っているクリップ (複数なら対象のクリップ優先) のものとみなす。画面にも
/// そちらだけを出す (どのクリップでも鳴らないノートと、重なった窓の両方で鳴るノートは、それぞれの住所のまま)。
pub(crate) struct NoteHomes<'s> {
    /// 中身ごとの `(クリップ, 中身の 0 拍 (軸の拍), 中身)`。
    clips: HashMap<ContentId, Vec<(ClipKey, f64, &'s Clip)>>,
}

impl NoteHomes<'_> {
    /// ノート `n` の、1 つに決めた住所。
    pub(crate) fn of(&self, n: &NoteRef<'_>) -> NoteKey {
        if !n.is_hidden() {
            return n.key;
        }
        let same_place = self.clips.get(&n.clip.content_id).into_iter().flatten();
        let home = same_place
            .filter(|(_, origin, _)| common::model::same_beat(*origin, n.origin))
            .find(|(.., clip)| clip.window_has_onset(n.note.start_beat));
        NoteKey { clip: home.map_or(n.key.clip, |h| h.0), ..n.key }
    }
}

impl AppData {
    /// 操作 `placement` を今確定したときの、置いた後の姿。掴んでいる間の絵・試し鳴らし・確定が同じこれを見る。
    ///
    /// ロック中のトラックのノートは動かさない。Snap on Draw は、描いた・動いたノートの行き先の拍のスケールで高さを寄せる。
    pub(crate) fn plan_on_roll(&self, placement: &NotePlacement) -> Result<NoteLanding, NoteBlocked> {
        let snap = !matches!(placement.kind, PlaceKind::Resize | PlaceKind::Stretch) && !placement.alt;
        self.cur.song_doc.song().plan_note_landing(&self.editable_wants(&placement.wants, snap), None)
    }

    /// `wants` のうち編集できるもの。
    fn editable_wants(&self, wants: &[NoteWant], snap_pitch: bool) -> Vec<NoteWant> {
        let shown = self.shown_pianoroll_clips();
        let homes = self.note_homes(&shown);
        let mut lookup = NoteLookup::new(self.cur.song_doc.song());
        let wants = wants.iter().filter(|w| !self.is_pianoroll_clip_locked_in(&shown, w.from()));
        wants
            .filter_map(|want| {
                let mut want = want.clone();
                let (NoteSource::Move(key) | NoteSource::Resize(key) | NoteSource::Copy(key)) = &mut want.source else {
                    if snap_pitch {
                        want.pitch = self.drawn_note_pitch(want.from(), want.start, want.pitch);
                    }
                    return Some(want);
                };
                let note = lookup.get(*key)?;
                *key = homes.of(&note);
                let clip = key.clip;
                let still = !matches!(want.source, NoteSource::Copy(_))
                    && want.pitch == note.note.pitch
                    && (want.start - note.origin - note.note.start_beat).abs() <= 1e-6;
                if snap_pitch && !still {
                    want.pitch = self.drawn_note_pitch(clip, want.start, want.pitch);
                }
                Some(want)
            })
            .collect()
    }

    /// `shown` (表示中のクリップ) の [`NoteHomes`]。
    pub(crate) fn note_homes(&self, shown: &[ClipKey]) -> NoteHomes<'_> {
        let song = self.cur.song_doc.song();
        let mut clips: HashMap<ContentId, Vec<(ClipKey, f64, &Clip)>> = HashMap::new();
        for key in self.pianoroll_target_in(shown).into_iter().chain(shown.iter().copied()) {
            if let Some(clip) = song.clip_by_key(key).filter(|_| !self.is_pianoroll_clip_locked_in(shown, key)) {
                clips.entry(clip.content_id).or_default().push((key, song.editor_origin_beat(key), clip));
            }
        }
        NoteHomes { clips }
    }

    /// 計画を曲へ書く。置けなければ理由を出して `None`。何も変わらなければ、取り消しの段を増やさない。
    fn land(&mut self, landing: Result<NoteLanding, NoteBlocked>) -> Option<Vec<PlacedNote>> {
        let Ok(landing) = landing else {
            self.ui_ephemeral.status_message = BLOCKED.into();
            return None;
        };
        if landing.is_noop() {
            return Some(landing.placed().to_vec());
        }
        let outcome = self.cur.song_doc.song().note_outcome(&landing);
        self.write_landing(&outcome, |song| song.land_notes(landing))
    }

    /// ノートを置く編集 `write` を行い、変わることの文を下の帯に出す。書き出し中なら `None`。
    pub(super) fn write_landing<R>(&mut self, outcome: &NoteOutcome, write: impl FnOnce(&mut Song) -> R) -> Option<R> {
        let changes = self.describe_outcome(outcome);
        if !outcome.grown.is_empty() {
            // 表示の位置をまだ覚えていないクリップは頭から見せるので、頭が伸びる前の位置をここで覚える。
            self.piano_roll_view_entry();
        }
        let written = self.edit_song(write)?;
        if !changes.is_empty() {
            self.ui_ephemeral.status_message = changes.join("・");
        }
        Some(written)
    }

    /// 置いた結果のうち、置いたノートそのもののほかに変わることの文 (掴んでいる間の札と、置いた後の下の帯)。
    pub(crate) fn describe_outcome(&self, outcome: &NoteOutcome) -> Vec<String> {
        let bar = common::note_value::beats_per_bar(self.cur.song_doc.song().time_sig);
        let grown: f64 = outcome.grown.iter().map(|(_, was, now)| (now.1 - now.0) - (was.1 - was.0)).sum();
        let mut out = Vec::new();
        if grown > 0.0 {
            let bars = format!("{:.2}", grown / bar);
            out.push(format!("クリップ +{} 小節", bars.trim_end_matches('0').trim_end_matches('.')));
        }
        for (notes, what) in [(&outcome.appeared, "鳴り出すノート"), (&outcome.silenced, "ほかの写しで鳴らなくなるノート")] {
            if !notes.is_empty() {
                out.push(format!("{what} {}", notes.len()));
            }
        }
        out
    }

    /// 置いた `placed` を選ぶ。描く・貼る先は、先頭 (掴んだ / 描いたノート) のクリップになる。何も残らなければ `false`。
    fn select_placed(&mut self, placed: &[PlacedNote]) -> bool {
        let keys: Vec<NoteKey> = placed.iter().map(|p| p.to).collect();
        let Some(first) = keys.first() else { return false };
        self.cur.peph.pianoroll_focus_clip = Some(first.clip);
        self.cur.selection.range_anchor = Some(RangeEnd::Note(*first));
        self.set_note_selection(&keys);
        true
    }

    /// ドラッグ / カーソルキーの確定。写しは写しを、それ以外は動いた後の同じノートを選んだままにする (隣のクリップへ移った
    /// ノートは、移った先で選ぶ)。選んでいないノートを掴んで動かしたら、そのノートを選ぶ。戻り値は置いたノート。
    pub(crate) fn place_notes(&mut self, placement: &NotePlacement) -> Vec<PlacedNote> {
        let landing = self.plan_on_roll(placement);
        if placement.kind == PlaceKind::Copy {
            let placed = self.land(landing).unwrap_or_default();
            self.select_placed(&placed);
            return placed;
        }
        let (selected, target) = (self.selected_note_ids(), self.pianoroll_target_clip());
        let changes = landing.as_ref().is_ok_and(|l| !l.is_noop() || l.placed().iter().any(|p| p.from != Some(p.to)));
        let placed = self.land(landing).unwrap_or_default();
        if changes {
            // 選択は範囲からの導出なので、動いたノートは範囲から外れる。
            let to: HashMap<NoteKey, NoteKey> = placed.iter().filter_map(|p| Some((p.from?, p.to))).collect();
            let mut keys: Vec<NoteKey> = selected.iter().map(|key| to.get(key).copied().unwrap_or(*key)).collect();
            if !placed.iter().any(|p| p.from.is_some_and(|from| selected.contains(&from))) {
                keys = placed.iter().map(|p| p.to).collect();
            }
            if let Some(first) = placed.first().filter(|p| p.from.map(|from| from.clip) == target) {
                self.cur.peph.pianoroll_focus_clip = Some(first.to.clip);
            }
            self.cur.selection.range_anchor = placed.first().map(|p| RangeEnd::Note(p.to));
            self.set_note_selection(&keys);
        }
        // 端を引いた長さは、次に描くノートの既定長になる。
        if placement.kind == PlaceKind::Resize
            && let Some(len) = placement.wants.first().and_then(|w| w.len)
        {
            self.cur.view.last_note_duration_beats = len.max(MIN_NOTE_LEN_BEATS);
        }
        placed
    }

    /// クリップ `key` の拍 `at` にノートを 1 つ描き、選ぶ。
    pub(crate) fn draw_note(&mut self, key: ClipKey, at: f64, len: f64, pitch: u8, alt: bool) {
        // r.md #64: ロック中トラックへは鉛筆 / Insert でも描けない
        // (既存ノートが掴めないのに新規だけ描ける、 という判定の食い違いを消す)。
        if self.reject_write_if_pianoroll_locked(key) {
            return;
        }
        let landing = self.plan_on_roll(&NotePlacement::drawing(key, at, len, pitch, alt));
        if let Some(placed) = self.land(landing)
            && self.select_placed(&placed)
        {
            self.cur.view.last_note_duration_beats = len.max(MIN_NOTE_LEN_BEATS);
        }
    }

    /// クリップ `key` の窓の中に、ステップ入力のノート (中身の拍) を 1 つ書き、選ぶ。クリップの外へ置く操作ではないので、
    /// 終わりを越える長さは切り、クリップを伸ばさない。
    pub(crate) fn write_step_note(&mut self, key: ClipKey, mut note: Note) -> Option<u32> {
        let song = self.cur.song_doc.song();
        let clip = song.clip_by_key(key)?;
        // 長さを `NoteWant::len` で言うと、最短の長さまで戻されて、ごく短いクリップが伸びる。
        note.duration_beats = note.duration_beats.min(clip.content_window().1 - note.start_beat);
        let want = NoteWant {
            start: song.editor_origin_beat(key) + note.start_beat,
            len: None,
            pitch: note.pitch,
            source: NoteSource::New { from: key, note: Box::new(note) },
        };
        let landing = song.plan_note_landing(&[want], None);
        let placed = self.land(landing).unwrap_or_default();
        self.select_placed(&placed).then(|| placed[0].to.note)
    }

    /// ノート群を対象クリップ ([`Self::pianoroll_target_clip`]) の拍 `at` に貼り、選ぶ。`notes` は最早 = 0 に正規化済みで、
    /// 値域も呼び出し側で直してある。1 つでも置けなければ何も貼らない (フレーズに穴が開く)。戻り値は貼った数。
    pub fn paste_notes_at(&mut self, notes: Vec<Note>, at: f64) -> usize {
        if notes.is_empty() {
            return 0;
        }
        let Some(from) = self.pianoroll_target_clip().or_else(|| self.selected_clip_ref()) else {
            self.ui_ephemeral.status_message = "貼り付け先のクリップが選択されていません".to_string();
            return 0;
        };
        // r.md #64: ロック中トラックには **新規ノートも入れない** (既存ノートを掴めない
        // のに貼り付けだけ通ると、貼った直後から編集不能なノートが増える)。
        if self.reject_write_if_pianoroll_locked(from) {
            return 0;
        }
        let count = notes.len();
        let want = |note: Note| NoteWant {
            start: at + note.start_beat,
            len: None,
            pitch: note.pitch,
            source: NoteSource::New { from, note: Box::new(note) },
        };
        let wants: Vec<NoteWant> = notes.into_iter().map(want).collect();
        let landing = self.cur.song_doc.song().plan_note_landing(&wants, None);
        let placed = self.land(landing).unwrap_or_default();
        if self.select_placed(&placed) { count } else { 0 }
    }

    /// ピアノロールの D = **範囲を 1 つ後ろへ複製**する (`docs/plan_range_selection.md` §6)。
    ///
    /// 送る量は**選択範囲の長さ**で、ノートの外接 span ではない。 裏拍のパターンは頭と尻に空白があるので、外接 span で
    /// 送ると 1 回ごとに詰まってグリッドから外れる (実機で報告された症状)。 範囲そのものも同じだけ後ろへ動くので、
    /// D 連打でパターンが後方へ連鎖する。1 つでも置けなければ何もしない。
    pub(crate) fn duplicate_selected_notes(&mut self) {
        let Some(sel) = self.cur.selection.time.clone() else {
            return;
        };
        let offset = sel.len_beats();
        let copy = |n: NoteRef<'_>| NoteWant {
            source: NoteSource::Copy(n.key),
            start: n.origin + n.note.start_beat + offset,
            len: None,
            pitch: n.note.pitch,
        };
        let copies: Vec<NoteWant> = self.selected_notes().map(copy).collect();
        let copies = self.editable_wants(&copies, false);
        if copies.is_empty() || offset <= f64::EPSILON {
            return;
        }
        let row = |lane: &LaneRef| match *lane {
            LaneRef::KeyTrack { clip, pitch } => Some((clip, pitch)),
            _ => None,
        };
        let range = RangeCopy {
            dest: (sel.start_beat + offset, sel.end_beat + offset),
            rows: sel.lanes.iter().filter_map(row).collect(),
        };
        let landing = self.cur.song_doc.song().plan_note_landing(&copies, Some(&range));
        let Some(placed) = self.land(landing) else { return };
        // 範囲を 1 つ後ろへ送る。 選択されたノートは範囲から導出されるので、これだけで「複製が新しい選択」になる。隣の
        // クリップに落ちた写しの鍵盤行は、そのクリップのものに付け替える。
        let moved: HashSet<(ClipKey, ClipKey)> = placed.iter().filter_map(|p| Some((p.from?.clip, p.to.clip))).collect();
        let song = self.cur.song_doc.song();
        let rows = range.rows.iter().flat_map(|&(from, pitch)| {
            let to: Vec<ClipKey> = moved.iter().filter(|m| m.0 == from).map(|m| m.1).collect();
            (if to.is_empty() { vec![from] } else { to }).into_iter().map(move |clip| (clip, pitch))
        });
        let lanes = super::note_selection::key_track_lanes(song, rows);
        self.set_note_range(TimeSelection::new(sel.start_beat + offset, sel.end_beat + offset, lanes));
        let of_anchor = |p: &&PlacedNote| p.from.map(RangeEnd::Note) == self.cur.selection.range_anchor;
        let copy = placed.iter().find(of_anchor).or(placed.first()).map(|p| RangeEnd::Note(p.to));
        self.cur.selection.range_anchor = copy;
        self.hold_hidden_note(&placed.iter().map(|p| p.to).collect::<Vec<_>>());
    }

    /// クリップ `key` の拍 `beat` に `pitch` で置いたノートが実際に取る高さ (Snap on Draw なら、その位置のスケールへ
    /// 寄せる)。
    pub(super) fn drawn_note_pitch(&self, key: ClipKey, beat: f64, pitch: u8) -> u8 {
        if !self.cur.view.snap_on_draw {
            return pitch;
        }
        self.cur.song_doc.song().scale_at(self.scale_beat_of(key, beat)).map_or(pitch, |sc| sc.snap(pitch))
    }

    /// クリップ `key` の拍 `beat` のスケールを引く曲の拍。セルは曲の時間軸に居ないので、画面のスケール表示
    /// ([`Self::pianoroll_scale`]) と同じ窓の頭で引く。
    pub(super) fn scale_beat_of(&self, key: ClipKey, beat: f64) -> f64 {
        let song = self.cur.song_doc.song();
        match song.clip_by_key(key) {
            Some(clip) if song.is_session_clip(key) => clip.start_beat,
            _ => beat,
        }
    }
}
