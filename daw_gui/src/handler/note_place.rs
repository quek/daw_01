//! handler::note_place — ピアノロールでノートを置く (動かす / 描く / 貼る / 写す / 伸縮する) 口。
//!
//! どれも [`common::model::Song::plan_note_landing`] が出した「置いた後の姿」を書く: 置いた所にクリップが無ければ、窓が
//! 小節単位で伸びる (`docs/plan_note_ownership.md`)。掴んでいる間の試し鳴らし (`handler::note_audition`) も同じ計画を見る。
//! 拍はどれも**ピアノロールの軸の拍** ([`common::model::Song::editor_origin_beat`])。

use std::collections::HashMap;

use common::model::{
    Clip, ClipKey, ContentId, LaneRef, MIN_NOTE_LEN_BEATS, Note, NoteBlocked, NoteLanding, NoteSource, NoteWant, RangeCopy,
};

use crate::note_ops::{NoteKey, NoteLookup, NotePlacement, NoteRef, PlaceKind};
use crate::state::AppData;

const BLOCKED: &str = "ほかのクリップの上には置けません";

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
    /// 操作 `placement` を今確定したときの、置いた後の姿。動かす・写す・長さを変える操作の、試し鳴らしと確定が
    /// 同じこれを見る。
    ///
    /// ロック中のトラックのノートは動かさない。Snap on Draw は、動いたノートの行き先の拍のスケールで高さを寄せる。
    pub(crate) fn plan_on_roll(&self, placement: &NotePlacement) -> Result<NoteLanding, NoteBlocked> {
        let snap = matches!(placement.kind, PlaceKind::Move | PlaceKind::Copy) && !placement.alt;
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
                let (NoteSource::Move(key) | NoteSource::Copy(key)) = &mut want.source else { return Some(want) };
                let note = lookup.get(*key)?;
                *key = homes.of(&note);
                let clip = key.clip;
                let still = matches!(want.source, NoteSource::Move(_))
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
    fn land(&mut self, landing: Result<NoteLanding, NoteBlocked>) -> Option<Vec<NoteKey>> {
        let Ok(landing) = landing else {
            self.ui_ephemeral.status_message = BLOCKED.into();
            return None;
        };
        if landing.is_noop() {
            return Some(landing.placed().to_vec());
        }
        // 表示の位置をまだ覚えていないクリップは頭から見せるので、頭が伸びる前の位置をここで覚える。
        self.piano_roll_view_entry();
        self.edit_song(|song| song.land_notes(landing))
    }

    /// ドラッグ / カーソルキーの確定。写しは写しを、それ以外は動いた後の同じノートを選んだままにする。
    pub(crate) fn place_notes(&mut self, placement: &NotePlacement) {
        let landing = self.plan_on_roll(placement);
        if placement.kind == PlaceKind::Copy {
            if let Some(placed) = self.land(landing).filter(|placed| !placed.is_empty()) {
                self.set_note_selection(&placed);
            }
            return;
        }
        self.keep_note_selection(|app| app.land(landing));
        // 端を引いた長さは、次に描くノートの既定長になる。
        if placement.kind == PlaceKind::Resize
            && let Some(len) = placement.wants.first().and_then(|w| w.len)
        {
            self.cur.view.last_note_duration_beats = len.max(MIN_NOTE_LEN_BEATS);
        }
    }

    /// クリップ `key` の拍 `at` にノートを 1 つ描き、選ぶ。
    pub(crate) fn draw_note(&mut self, key: ClipKey, at: f64, len: f64, pitch: u8, alt: bool) {
        // r.md #64: ロック中トラックへは鉛筆 / Insert でも描けない
        // (既存ノートが掴めないのに新規だけ描ける、 という判定の食い違いを消す)。
        if self.reject_write_if_pianoroll_locked(key) {
            return;
        }
        let len = len.max(MIN_NOTE_LEN_BEATS);
        let pitch = if alt { pitch } else { self.drawn_note_pitch(key, at, pitch) };
        let velocity = common::model::DEFAULT_NOTE_VELOCITY;
        let note = Note { duration_beats: len, velocity, ..Note::default() };
        let want = NoteWant { source: NoteSource::New { from: key, note: Box::new(note) }, start: at, len: None, pitch };
        let landing = self.cur.song_doc.song().plan_note_landing(&[want], None);
        let Some(placed) = self.land(landing).filter(|placed| !placed.is_empty()) else {
            return;
        };
        // 描いたクリップを対象に揃えるだけで、出しているほかのクリップはそのまま。
        self.cur.peph.pianoroll_focus_clip = Some(key);
        self.set_note_selection(&placed);
        self.cur.view.last_note_duration_beats = len;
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
        let Some(placed) = self.land(landing).filter(|placed| !placed.is_empty()) else {
            return 0;
        };
        self.set_note_selection(&placed);
        count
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
        // 範囲を 1 つ後ろへ送る。 選択されたノートは範囲から導出されるので、これだけで「複製が新しい選択」になる。
        if let Some(placed) = self.land(landing)
            && let Some(t) = self.cur.selection.time.as_mut()
        {
            t.start_beat += offset;
            t.end_beat += offset;
            self.hold_hidden_note(&placed);
        }
    }

    /// クリップ `key` の拍 `beat` に `pitch` で置いたノートが実際に取る高さ (Snap on Draw なら、その位置のスケールへ
    /// 寄せる)。
    fn drawn_note_pitch(&self, key: ClipKey, beat: f64, pitch: u8) -> u8 {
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
