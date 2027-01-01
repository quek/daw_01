//! **分割の SSoT** — note / audio event / content を「切る位置の集合」で割る。
//!
//! 分割を伴う経路は切る位置の決め方だけが違い、片の作り方 (id / 歌詞 / 窓 / fade / 読み上げ) と
//! 「短すぎる片は隣の片にくっつける」規則 ([`split_boundaries`]) はここだけが持つ:
//!
//! - ピアノロールの `E` (カーソルの 1 点) / `Shift+E` (グリッド線) → [`MidiContent::split_notes`]
//! - オーディオエディタの `E` / `Shift+E` → [`AudioContent::split_events`]
//! - クリップの分割 (`E` / `Shift+E`) / 時間を動かす操作の境目 (`Song::ripple`) /
//!   範囲操作の両端 (`handler::range_ops`) → [`Song::split_clips`] (content を切ってから、窓を片に割る)
//! - content だけを切る経路 (時間の削除・クロスフェードの窓の端) と [`Song::split_clips`] の前半 → [`Song::cut_clip_contents`]
//!
//! クリップの上のノートを割る経路は必ず [`Song::cut_clip_contents`] を通す。後ろの片は新しい id なので、置いた時点の
//! コードの記録 ([`Song::copy_note_basis`]) を写さないと、帯のコードを書き換えたときに前の片だけが動く。ピアノロールの `E` は
//! [`MidiContent::split_notes`] を直接呼ぶので、自分で写す (`handler/split.rs`)。
//!
//! **分割は切れ目を入れるだけ** — 分割直後の再生・書き出し・描画は分割前と同じ (r.md #132 残件)。例外は歌詞の本文のある
//! クリップのノートで、片も本文の次の字を歌う (`docs/plan_note_ownership.md` §3)。
//! note は後ろの片を長音「ー」にし、時間軸を持つ event (audio / video / image) は元の event の
//! 窓を切り出す ([`super::event_piece`]: source の写像・fade のランプは切り口を跨いで続く)。 字幕は event を
//! 持たないので content は切らず、片ごとに自分の中身を持たせる ([`Song::split_clips`])。
//!
//! クリップの分割で content も切るのは、窓 (クリップ) を割っただけでは「跨いだ note の後半」を
//! 後半の窓が鳴らせないから (再生側は「発音開始が窓内」の note しか鳴らさない)。 同じ content を見るほかのクリップの鳴り方は
//! 変えない (copy-on-write の規則は [`Song::cut_clip_contents`])。

use std::collections::{BTreeMap, HashMap};

use super::note_feel::onset;
use crate::model::{
    AudioContent, AudioEvent, BEAT_EPS, Clip, ClipContent, ClipKey, ClipWindow, ContentId, MidiContent, Note, NoteFeel, Song,
    TimedEvent, VideoContent, at_or_after, cuts_span, same_beat, split_pieces,
};

/// 区間 `[start, end)` を `cuts` で割るときに**実際に使う切り口**を昇順で返す。
///
/// 切り口は順不同・重複可で、区間の外 / 端ちょうどは無視する。 どの片も `min_piece` 以上
/// (かつ長さ 0 を超える) になるように、短い片を作る切り口を捨てる = その片は隣の片に
/// くっつく (先頭の短い片は次の片へ、末尾の短い片は前の片へ、グリッドが `min_piece` より
/// 細かいときは後ろへ順に)。 空なら割らない。
#[must_use]
pub fn split_boundaries(
    start: f64,
    end: f64,
    cuts: impl IntoIterator<Item = f64>,
    min_piece: f64,
) -> Vec<f64> {
    let fits = |len: f64| len > BEAT_EPS && len >= min_piece - BEAT_EPS;
    let mut sorted: Vec<f64> = cuts.into_iter().filter(|c| c.is_finite()).collect();
    sorted.sort_by(f64::total_cmp);
    let mut kept = Vec::new();
    let mut last = start;
    for c in sorted {
        if fits(c - last) && fits(end - c) {
            kept.push(c);
            last = c;
        }
    }
    kept
}

impl MidiContent {
    /// ノートを切る。 `cuts(note)` がそのノートを切る位置 (content-local 拍、順不同・重複可・
    /// ノートの外は無視) を返し、空なら触らない。 `min_piece` より短い片は作らず隣の片に
    /// くっつける ([`split_boundaries`])。
    ///
    /// - 先頭の片が元の `id` を持つ。 後ろの片は新しい `id`。
    /// - 歌詞の本文は変えないので、後ろのノートが歌う字は片の数だけずれる ([`crate::lyric_text`])。
    /// - pitch / velocity / muted は全片が継ぐ (遅れて鳴るノートの、鳴り出す前の片だけは黙る)。 片同士は隣接するだけなので同じ音程の
    ///   重なりは作らない (重なり解消は要らない)。
    ///
    /// 返り値は後ろの片ごとの `(元のノートの id, 片の id)` (r.md #159: 置いた時点のコードの記録を片へ写す
    /// `Song::copy_note_basis` に渡す)。割ったノートの数は元の id の数。
    pub fn split_notes(&mut self, mut cuts: impl FnMut(&Note) -> Vec<f64>, min_piece: f64) -> Vec<(u32, u32)> {
        let mut pieces: Vec<Note> = Vec::new();
        let mut pairs: Vec<(u32, u32)> = Vec::new();
        for i in 0..self.notes.len() {
            let note = &self.notes[i];
            let end = note.start_beat + note.duration_beats;
            let kept = split_boundaries(note.start_beat, end, cuts(note), min_piece);
            let Some(&first) = kept.first() else {
                continue;
            };
            let (note, onset) = (note.clone(), onset(note));
            self.notes[i].duration_beats = first - note.start_beat;
            self.notes[i].muted |= at_or_after(onset, first);
            for (j, &at) in kept.iter().enumerate() {
                let to = kept.get(j + 1).copied().unwrap_or(end);
                let id = self.alloc_note_id();
                pairs.push((note.id, id));
                // 前の片に続けて切り口から鳴る。遅れて鳴るノートは、鳴り出す所までの片を黙らせて、残りの遅れを持つ。
                let feel = NoteFeel { strum: (onset - at).max(0.0), timing: 0.0, velocity: note.feel.velocity };
                let muted = note.muted || at_or_after(onset, to);
                pieces.push(Note { id, start_beat: at, duration_beats: to - at, feel, muted, ..note.clone() });
            }
        }
        if !pairs.is_empty() {
            self.notes.extend(pieces);
            self.notes.sort_by(|a, b| a.start_beat.total_cmp(&b.start_beat));
        }
        pairs
    }
}

impl AudioContent {
    /// audio event を切る ([`MidiContent::split_notes`] の event 版、切り口の規則は同じ)。
    ///
    /// 片は元の event の窓 ([`super::event_piece`]): source の範囲・伸縮・onset・warp marker は全片が
    /// そのまま継ぎ、take の窓 (`take_head_beats` / `take_tail_beats`) と fade のランプだけが片ごとに
    /// 変わる。 先頭の片が元の `id`、後ろの片は新しい `id` で、全片が元の take (`take_id`) を継ぐ。
    ///
    /// 返り値は割った event の**全片の id** (event ごとに先頭の片から)。
    pub fn split_events(
        &mut self,
        mut cuts: impl FnMut(&AudioEvent) -> Vec<f64>,
        min_piece: f64,
    ) -> Vec<u32> {
        let mut extra: Vec<AudioEvent> = Vec::new();
        let mut ids = Vec::new();
        for i in 0..self.events.len() {
            let mut pieces = split_pieces(&self.events[i], cuts(&self.events[i]), min_piece).into_iter();
            let Some(head) = pieces.next() else {
                continue;
            };
            ids.push(head.id);
            let take = head.take_key();
            self.events[i] = head;
            for mut piece in pieces {
                piece.id = self.alloc_event_id();
                piece.take_id = take;
                ids.push(piece.id);
                extra.push(piece);
            }
        }
        if !extra.is_empty() {
            self.events.extend(extra);
            sort_by_start(&mut self.events);
        }
        ids
    }
}

impl VideoContent {
    /// 映像の event を切り口 `ats` で割る。先頭の片が元の `id`、後ろの片は新しい `id`。
    fn split_events(&mut self, ats: &[f64]) {
        // 切り口ごとに、同じ id の片が並ぶ。
        split_timed(&mut self.events, ats);
        let mut seen = std::collections::HashSet::with_capacity(self.events.len());
        for i in 0..self.events.len() {
            if !seen.insert(self.events[i].id) {
                self.events[i].id = self.alloc_event_id();
            }
        }
    }
}

/// 時間軸を持つ event 列を開始拍順に並べる (安定)。
fn sort_by_start<E: TimedEvent>(events: &mut [E]) {
    events.sort_by(|a, b| a.start().total_cmp(&b.start()));
}

/// event 列 (video / image) を切り口 `ats` で割る。id は写すだけ。
fn split_timed<E: TimedEvent>(events: &mut Vec<E>, ats: &[f64]) {
    let mut out: Vec<E> = Vec::with_capacity(events.len());
    let mut split = false;
    for ev in events.drain(..) {
        let pieces = split_pieces(&ev, ats.iter().copied(), 0.0);
        if pieces.is_empty() {
            out.push(ev);
        } else {
            split = true;
            out.extend(pieces);
        }
    }
    if split {
        sort_by_start(&mut out);
    }
    *events = out;
}

/// 時間軸を持つ event の content を切り口 `ats` で割る (字幕とオートメーションは割るものが無い)。
fn cut_events_at(content: &mut ClipContent, ats: &[f64]) {
    match content {
        ClipContent::Audio(a) => {
            a.split_events(|_| ats.to_vec(), 0.0);
        }
        ClipContent::Video(v) => v.split_events(ats),
        ClipContent::Image(i) => split_timed(&mut i.events, ats),
        ClipContent::Midi(_) | ClipContent::Automation(_) | ClipContent::Text(_) => {}
    }
}

/// 切り口 `ats` (昇順) をまたぐノートと切り口の組、全部。
pub(super) fn note_cuts(notes: &[Note], ats: &[f64]) -> Vec<NoteCut> {
    let of_note = |n: &Note| {
        let (note, start, end) = (n.id, n.start_beat, n.start_beat + n.duration_beats);
        let after = ats.partition_point(|&at| at_or_after(start, at));
        ats[after..].iter().take_while(move |&&at| cuts_span(at, start, end)).map(move |&at| NoteCut { note, start, at })
    };
    notes.iter().flat_map(of_note).collect()
}

/// ノートが切り口をまたぐ所 1 つ。
pub(super) struct NoteCut {
    note: u32,
    pub(super) start: f64,
    at: f64,
}

/// ノートが切り口をまたぐ所 1 つへの、クリップの都合。
#[derive(Clone, Copy, PartialEq)]
enum Stance {
    /// ここで切る。
    Cut,
    /// 切ると、切り口から新しく鳴り出してしまう。
    Whole,
    /// 切っても切らなくても鳴り方は変わらない。
    Either,
}

impl Stance {
    /// 同じ中身を見る 2 つのクリップの都合を合わせる。合わなければ `None`。
    fn agree(self, other: Self) -> Option<Self> {
        match (self, other) {
            (Self::Either, s) | (s, Self::Either) => Some(s),
            (a, b) => (a == b).then_some(a),
        }
    }
}

/// 同じ content を見ているクリップと、[`NoteCut`] ごとの都合。
type Viewer = (ClipKey, Vec<Stance>);

impl Song {
    /// クリップ (アレンジ / セル) の content を、それぞれの content-local 拍で切る。**窓は割らない**。切り口を跨ぐ note / event を
    /// 割り (片の作り方は [`MidiContent::split_notes`] / [`super::event_piece`])、位置は動かさない。切り口は構造上の境界なので
    /// 短い片も作る (窓の境界ちょうどで切れていないと、後ろの窓が鳴らせない)。
    ///
    /// **どのクリップの鳴り方も変えない**: 頭が窓の外に隠れていて鳴っていないノートは、切り口をまたいでいても切らない
    /// (切ると、後ろの片が鳴り出す)。切り口を窓で鳴らすのに自分は切らないクリップがあれば、切る側が中身を分けてから切る
    /// (copy-on-write)。鳴らさないクリップ (同じクリップを割った隣の片など) と、同じ所で一緒に切るクリップどうしは、同じ
    /// 中身を見たまま — だから**一緒に切るクリップは 1 回で渡す**。時間軸を持つ event (audio / video / image) は切れ目を入れる
    /// だけで 1 sample も変わらないので、いつも見たまま切る (audio は ARA の編集も共有したまま続く)。
    ///
    /// 例外は歌詞の本文のある中身: 片が増えた分、同じ中身を見る隣の片のかなも本文の順にずれる ([`MidiContent::split_notes`])。
    ///
    /// 割ったノートの後ろの片へは、置いた時点のコードの記録を写す (r.md #159)。
    pub fn cut_clip_contents(&mut self, cuts: &[(ClipKey, Vec<f64>)]) {
        let mut own: HashMap<ClipKey, Vec<f64>> = HashMap::new();
        let mut points: BTreeMap<ContentId, Vec<f64>> = BTreeMap::new();
        for (key, ats) in cuts {
            if let Some(clip) = self.clip_by_key(*key) {
                own.entry(*key).or_default().extend(ats);
                points.entry(clip.content_id).or_default().extend(ats);
            }
        }
        own.values_mut().for_each(|ats| ats.sort_by(f64::total_cmp));
        let mut crossed: BTreeMap<ContentId, Vec<NoteCut>> = BTreeMap::new();
        for (id, mut ats) in points {
            ats.sort_by(f64::total_cmp);
            ats.dedup_by(|b, a| same_beat(*a, *b));
            match self.clip_contents.get_mut(&id) {
                Some(ClipContent::Midi(m)) => {
                    let found = note_cuts(&m.notes, &ats);
                    if !found.is_empty() {
                        crossed.insert(id, found);
                    }
                }
                Some(content) => cut_events_at(content, &ats),
                None => {}
            }
        }
        self.head_cut_pieces(&cuts.iter().map(|(key, _)| *key).collect::<Vec<_>>());
        if crossed.is_empty() {
            return;
        }
        let mut viewers: BTreeMap<ContentId, Vec<Viewer>> = BTreeMap::new();
        for track in &self.tracks {
            for clip in track.all_clips() {
                let Some(crossed) = crossed.get(&clip.content_id) else { continue };
                let key = ClipKey { track_id: track.id, clip_id: clip.id };
                let own = own.get(&key).map_or(&[][..], Vec::as_slice);
                let stance = |cut: &NoteCut| {
                    let cuts_here =
                        own.get(own.partition_point(|&at| !at_or_after(at, cut.at))).is_some_and(|&at| same_beat(at, cut.at));
                    match cuts_here {
                        true if clip.window_has_onset(cut.start) => Stance::Cut,
                        true => Stance::Whole,
                        false if clip.window_has_onset(cut.at) => Stance::Whole,
                        false => Stance::Either,
                    }
                };
                viewers.entry(clip.content_id).or_default().push((key, crossed.iter().map(stance).collect()));
            }
        }
        for (content_id, viewers) in viewers {
            self.cut_viewed_notes(&crossed[&content_id], viewers);
        }
    }

    /// 1 つの content を見る全クリップ `viewers` を、都合の合うものどうしの組に分け、組ごとに 1 つの content を切る。
    fn cut_viewed_notes(&mut self, cuts: &[NoteCut], mut viewers: Vec<Viewer>) {
        // 切らないクリップから組んで、元の content を見たままにする。
        viewers.sort_by_key(|(_, stances)| stances.contains(&Stance::Cut));
        let mut groups: Vec<(Vec<ClipKey>, Vec<Stance>)> = Vec::new();
        for (key, stances) in viewers {
            let joined = groups.iter_mut().find_map(|(clips, group)| {
                let agreed: Vec<Stance> = group.iter().zip(&stances).map(|(a, b)| a.agree(*b)).collect::<Option<_>>()?;
                *group = agreed;
                Some(clips)
            });
            match joined {
                Some(clips) => clips.push(key),
                None => groups.push((vec![key], stances)),
            }
        }
        // 元の content を切るのは、ほかの組が分かれた後。
        for (clips, stances) in groups.into_iter().rev() {
            let mut ats: HashMap<u32, Vec<f64>> = HashMap::new();
            for (cut, _) in cuts.iter().zip(stances).filter(|(_, stance)| *stance == Stance::Cut) {
                ats.entry(cut.note).or_default().push(cut.at);
            }
            if ats.is_empty() {
                continue;
            }
            self.unshare_clips(&clips);
            let Some(content_id) = self.clip_by_key(clips[0]).map(|c| c.content_id) else { continue };
            let Some(ClipContent::Midi(m)) = self.clip_contents.get_mut(&content_id) else { continue };
            let pairs = m.split_notes(|note| ats.get(&note.id).cloned().unwrap_or_default(), 0.0);
            self.copy_note_basis(content_id, &pairs);
        }
    }

    /// アレンジのクリップを、それぞれの song 拍 (順不同・窓の外は無視) で割り、割れたクリップごとの全片の `ClipKey` を先頭
    /// から返す (先頭の片 = 元のクリップ)。ランチャーのセルは曲の時間軸に居ないので割らない。同じクリップは 1 度だけ渡し、
    /// 一緒に割るクリップは 1 回で渡す ([`Self::cut_clip_contents`])。
    ///
    /// content を切ってから窓を割る ([`ClipWindow::piece`])。片は同じ content を別の窓で見るので、窓の外に隠れていた素材は
    /// 失われない (字幕の後ろの片だけは自分の中身を持つ、[`Self::give_pieces_own_text`])。
    pub fn split_clips(&mut self, cuts: &[(ClipKey, Vec<f64>)]) -> Vec<Vec<ClipKey>> {
        let (windows, contents): (Vec<_>, Vec<_>) = cuts
            .iter()
            .filter(|(key, _)| !self.is_session_clip(*key))
            .filter_map(|(key, beats)| {
                let clip = self.clip_by_key(*key)?;
                let (start, end) = clip.song_window();
                let beats = split_boundaries(start, end, beats.iter().copied(), 0.0);
                let local: Vec<f64> = beats.iter().map(|&beat| clip.song_to_content_beat(beat)).collect();
                (!beats.is_empty()).then_some(((*key, beats), (*key, local)))
            })
            .unzip();
        self.cut_clip_contents(&contents);
        windows.iter().map(|(key, beats)| self.split_window(*key, beats)).collect()
    }

    /// [`Self::split_clips`] を 1 つのクリップに (割れなければ空)。
    pub fn split_clip(&mut self, key: ClipKey, cuts: &[f64]) -> Vec<ClipKey> {
        self.split_clips(&[(key, cuts.to_vec())]).pop().unwrap_or_default()
    }

    /// `on_track` のトラックのクリップを拍 `beats` で割る、割り方 ([`Self::split_clips`] に渡す)。
    #[must_use]
    pub fn cuts_at(&self, beats: &[f64], on_track: impl Fn(u32) -> bool) -> Vec<(ClipKey, Vec<f64>)> {
        self.clips_crossing(beats).filter(|(key, _)| on_track(key.track_id)).map(|(key, _)| (key, beats.to_vec())).collect()
    }

    /// アレンジのクリップのうち、`beats` のどれかが窓を割るもの。
    pub(super) fn clips_crossing(&self, beats: &[f64]) -> impl Iterator<Item = (ClipKey, &Clip)> {
        self.tracks
            .iter()
            .flat_map(|t| t.clips.iter().map(|c| (ClipKey { track_id: t.id, clip_id: c.id }, c)))
            .filter(|(_, c)| {
                let (start, end) = c.song_window();
                beats.iter().any(|&beat| cuts_span(beat, start, end))
            })
    }

    /// アレンジのクリップ `key` の窓を song 拍 `cuts` (昇順・窓の内側) で割り、全片の `ClipKey` を先頭から返す。content は
    /// 切り終えている前提 — 片は、content の張り替えとコードの記録の写しが済んだクリップから作る。
    fn split_window(&mut self, key: ClipKey, cuts: &[f64]) -> Vec<ClipKey> {
        let (Some(mut whole), Some(&first)) = (self.clip_by_key(key).cloned(), cuts.first()) else {
            return Vec::new();
        };
        let (start, end) = whole.song_window();
        if let Some(front) = self.clip_by_key_mut(key) {
            front.trim_to(start, first);
        }
        let heads = self.split_raw_heads(&mut whole);
        let mut pieces = Vec::new();
        for (i, &at) in cuts.iter().enumerate() {
            if let Some(piece) = whole.piece(at, cuts.get(i + 1).copied().unwrap_or(end)) {
                let raw_heads = heads(piece.content_window());
                pieces.extend(self.place_clip(key.track_id, Clip { id: 0, raw_heads, ..piece }));
            }
        }
        self.give_pieces_own_text(key.track_id, &pieces);
        std::iter::once(key).chain(pieces.into_iter().map(|clip_id| ClipKey { clip_id, ..key })).collect()
    }

    /// `at` を厳密に跨ぐ要素があるか。
    pub(super) fn content_crosses(content: &ClipContent, at: f64) -> bool {
        fn any_crosses<E: TimedEvent>(events: &[E], at: f64) -> bool {
            events.iter().any(|e| cuts_span(at, e.start(), e.end()))
        }
        match content {
            ClipContent::Midi(m) => {
                m.notes.iter().any(|n| cuts_span(at, n.start_beat, n.start_beat + n.duration_beats))
            }
            ClipContent::Audio(a) => any_crosses(&a.events, at),
            ClipContent::Video(v) => any_crosses(&v.events, at),
            ClipContent::Image(i) => any_crosses(&i.events, at),
            // automation point は幅を持たないので切る対象が無い (窓の外の point も
            // 補間には効くので、境界に point を挿す必要も無い)。 字幕は時間軸そのものを持たない。
            ClipContent::Automation(_) | ClipContent::Text(_) => false,
        }
    }
}
