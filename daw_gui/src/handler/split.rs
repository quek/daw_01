//! handler::split — r.md #132: 分割 (`E` / `Alt+E` / `Shift+E`) と結合 (`J`) の入口
//! (`docs/plan_rmd_132_grid_split.md`)。
//!
//! 3 つの面 (ピアノロールのノート / アレンジのクリップ / オーディオエディタの event) で
//! 「どの位置で切るか」だけを決め、片の作り方と短い片をくっつける規則は common の分割 SSoT
//! (`common::model::content_split`) に任せる。 グリッドの単位は各画面のスナップ設定の
//! [`SnapConfig::grid_unit`](common::snap::SnapConfig::grid_unit) (スナップ OFF でも選んで
//! いる分割)、原点は曲の拍 0。
use std::collections::{HashMap, HashSet};

use common::model::{ClipContent, ClipKey, Song, TimedEvent, MIN_CLIP_LEN_BEATS, MIN_NOTE_LEN_BEATS, at_or_after};
use common::snap::grid_lines_within;

use super::note_selection::group_by_rep;
use crate::app_types::*;
use crate::event_split::{SplitAt, SplitJoinEvent, SplitSurface};
use crate::state::*;

/// 区間 `[start, end)` (拍) → 実際に使う切り口 (昇順)。
type ClipCuts = Box<dyn Fn(f64, f64) -> Vec<f64>>;

/// ピアノロールの切り口の規則 (song 拍の世界で決まり、クリップごとに content-local へ写す)。
#[derive(Clone, Copy)]
enum NoteCut {
    /// song 拍の 1 点。
    Point(f64),
    /// 曲の拍 0 を原点にした、この単位 (拍) のグリッド線。
    Grid(f64),
}

/// 1 つのクリップでのノートの見え方: content 原点 (軸の拍) と、鳴り終わり (content-local 拍)。
#[derive(Clone, Copy)]
struct SeenAt {
    origin: f64,
    end: f64,
}

impl NoteCut {
    /// content 原点が song 拍 `origin` のクリップで、ノート `[start, end)` (content-local 拍) を
    /// 切る位置 (content-local 拍)。
    fn positions(self, origin: f64, start: f64, end: f64) -> Vec<f64> {
        match self {
            Self::Point(p) => vec![p - origin],
            Self::Grid(unit) => grid_lines_within(unit, -origin, start, end),
        }
    }
}

impl AppData {
    /// [`SplitJoinEvent`] の処理 (`AppEvent::SplitJoin` の 1 arm)。
    pub(crate) fn handle_split_join_event(&mut self, ev: SplitJoinEvent) {
        match ev {
            SplitJoinEvent::Split { surface: SplitSurface::Notes, at } => self.split_notes(at),
            SplitJoinEvent::Split { surface: SplitSurface::Clips, at } => self.split_clips(at),
            SplitJoinEvent::Join { surface: SplitSurface::Notes } => self.action_join_selected_notes(),
            SplitJoinEvent::Join { surface: SplitSurface::Clips } => self.action_glue_selected_clips(),
        }
    }

    /// ピアノロールのノートを割る。
    ///
    /// - 切り口: `Cursor` = ピアノロール上のポインタ拍 (吸着はピアノロールのスナップ、ポインタが
    ///   grid 外なら再生ヘッド) / `Grid` = ピアノロールのグリッド線すべて。
    /// - 対象 (`E` と `Shift+E` で共通): ポインタ直下のノートが選択外ならその 1 音、選択が
    ///   あれば選択全体、どちらも無ければ表示中の鳴る全ノート。
    /// - 最短ノート長より短い片は作らない ([`MIN_NOTE_LEN_BEATS`])。 後ろの片の歌詞は「ー」。
    ///
    /// 選択は範囲 (時間 × 鍵盤行) なので、割っても片はすべて選択されたまま。 同じ content を
    /// 複数のクリップで表示していても content ごとに 1 回だけ切る ([`Self::resolve_note_entries`])。
    pub(crate) fn split_notes(&mut self, at: SplitAt) {
        let Some(cut) = self.note_cut(at) else {
            return;
        };
        let targets = self.split_note_targets();
        if targets.is_empty() {
            self.ui_ephemeral.status_message = "Split: 分割するノートがありません".into();
            return;
        }
        // content ごとに 1 回だけ切る。 linked clip を同時に表示していると同じノートが複数の
        // クリップに出るので、ノートごとに「表示していたクリップの content 原点」を全部持ち、
        // それぞれの座標系で見えている位置を切る (= 画面に出ているどの複製でも、カーソル /
        // グリッド線の下で切れる)。
        let shown = self.shown_pianoroll_clips();
        let entries = self.resolve_note_entries(&shown, targets.into_iter().map(|key| (key, ())));
        //
        // 切るのは鳴っている部分だけ — 窓の外の尻や隠れたノートを切ると、後ろの片が別のクリップで鳴り出す。
        let mut groups: Vec<(ClipKey, HashMap<u32, Vec<SeenAt>>)> = Vec::new();
        for (rep, group) in group_by_rep(&shown, entries) {
            let mut origins: HashMap<u32, Vec<SeenAt>> = HashMap::new();
            for e in group {
                if let Some(len) = e.at.clip.windowed_note_len(e.at.note) {
                    let seen = SeenAt { origin: e.at.origin, end: e.at.note.start_beat + len };
                    origins.entry(e.at.key.note).or_default().push(seen);
                }
            }
            groups.push((rep, origins));
        }
        let split_count: usize =
            groups.iter().map(|(rep, origins)| self.split_notes_of_clip(*rep, origins, cut)).sum();
        self.ui_ephemeral.status_message = match (split_count, at) {
            (0, SplitAt::Cursor { .. }) => {
                "Split: カーソルがノートの範囲外のため何も分割されませんでした".into()
            }
            (0, SplitAt::Grid) => "Split: グリッド線を跨ぐノートがありません".into(),
            (n, _) => format!("Split: {n} ノートを分割しました"),
        };
    }

    /// クリップ `key` の content で、`seen` (ノートの id → そのノートの見え方、表示していたクリップごと) のノートを `cut` で割る。
    /// 返り値は割ったノートの数 (0 なら undo step を積まない)。
    fn split_notes_of_clip(&mut self, key: ClipKey, seen: &HashMap<u32, Vec<SeenAt>>, cut: NoteCut) -> usize {
        let mut n = 0usize;
        self.edit_song_checked(|song| {
            let Some(content) = midi_content_in_clip_mut(song, key) else {
                return false;
            };
            let pairs = content.split_notes(
                |note| {
                    let of = |s: &SeenAt| {
                        let end = s.end;
                        cut.positions(s.origin, note.start_beat, end).into_iter().filter(move |at| !at_or_after(*at, end))
                    };
                    seen.get(&note.id).into_iter().flatten().flat_map(of).collect()
                },
                MIN_NOTE_LEN_BEATS,
            );
            let mut split: Vec<u32> = pairs.iter().map(|(from, _)| *from).collect();
            split.dedup();
            n = split.len();
            // r.md #159: 後ろの片も元のノートと同じく置いた時点のコードで鳴る (この content を見る全クリップ)。
            if let Some(content_id) = song.clip_by_key(key).map(|c| c.content_id) {
                song.copy_note_basis(content_id, &pairs);
            }
            n > 0
        });
        n
    }

    /// ピアノロールの切り口を解決する。 解決できなければ理由をステータスバーに出して `None`。
    fn note_cut(&mut self, at: SplitAt) -> Option<NoteCut> {
        let cfg = crate::view::snap::piano_roll_snap_config(self);
        let zoom = self.pianoroll_zoom_x();
        let cut = match at {
            SplitAt::Cursor { snap } => self
                .cur
                .peph
                .pianoroll_hover_beat_song_raw
                .or_else(|| self.pianoroll_playhead_beat(self.pianoroll_target_clip()?))
                .map(|raw| NoteCut::Point(cfg.snap_beat(raw, !snap, zoom))),
            SplitAt::Grid => cfg.grid_unit(zoom).map(NoteCut::Grid),
        };
        if cut.is_none() {
            self.ui_ephemeral.status_message = match at {
                SplitAt::Cursor { .. } => {
                    "Split: マウスをピアノロールに置くか再生中に E を押してください".into()
                }
                SplitAt::Grid => "Split: グリッドの分割が選ばれていません".into(),
            };
        }
        cut
    }

    /// 分割するノート。 `E` / `Shift+E` 共通の規則 — ポインタ直下のノートが選択に
    /// 入っていなければその 1 音、選択があれば選択全体 (velocity lane の掴み方と同じ)、
    /// どちらも無ければ表示中クリップの **鳴る全ノート** (切り口を跨ぐものだけが実際に割れる)。
    fn split_note_targets(&self) -> Vec<NoteKey> {
        let selected = self.selected_note_ids();
        match self.cur.peph.pianoroll_hover_note {
            Some(key) if !selected.contains(&key) => vec![key],
            _ if !selected.is_empty() => selected,
            _ => self.shown_notes().map(|n| n.key).collect(),
        }
    }

    /// アレンジのクリップを割る。 オーディオエディタの波形の上にポインタがあるときは、
    /// 開いているクリップの event を割る ([`Self::split_audio_editor_events`])。
    ///
    /// - 切り口: `Cursor` = アレンジのポインタ拍 (`snap` でアレンジのスナップに吸着、ポインタが
    ///   キャンバス外なら再生ヘッド) / `Grid` = アレンジのグリッド線すべて。
    /// - 対象 (`E` と `Shift+E` で共通): ポインタ直下のクリップ、無ければ選択クリップ。
    /// - `Grid` はクリップの最短長より短い片を作らない ([`MIN_CLIP_LEN_BEATS`])。
    ///
    /// 片は全部選択される。 割り方は [`split_clips_by_hand`]。
    pub(crate) fn split_clips(&mut self, at: SplitAt) {
        if self.cur.peph.audio_editor_clip.is_some()
            && self.cur.peph.audio_editor_hover_beat_in_clip.is_some()
        {
            self.split_audio_editor_events(at);
            return;
        }
        let Some(cuts_for) = self.clip_cuts(at) else {
            return;
        };
        let Some(targets) = self.split_clip_targets() else {
            self.ui_ephemeral.status_message =
                "Split: clip にマウスを乗せるか clip を選択してください".into();
            return;
        };
        let cuts: Vec<(ClipKey, Vec<f64>)> = targets
            .into_iter()
            .filter_map(|key| {
                let (start, end) = self.cur.song_doc.song().clip_by_key(key)?.song_window();
                Some((key, cuts_for(start, end)))
            })
            .filter(|(_, cuts)| !cuts.is_empty())
            .collect();
        if cuts.is_empty() {
            self.ui_ephemeral.status_message = match at {
                SplitAt::Cursor { .. } => {
                    "Split: カーソルが clip 範囲外のため何も分割されませんでした".into()
                }
                SplitAt::Grid => "Split: グリッド線を跨ぐ clip がありません".into(),
            };
            return;
        }
        let Some(split) = self.edit_song(|song| split_clips_by_hand(song, &cuts)) else { return };
        self.select_new_clips(&split.concat());
        self.ui_ephemeral.status_message = format!("Split: {} clip を分割しました", split.len());
    }

    /// アレンジの切り口 = 「クリップの区間 `[start, end)` (song 拍) → 使う切り口」 の関数。
    /// 解決できなければ理由をステータスバーに出して `None`。
    fn clip_cuts(&mut self, at: SplitAt) -> Option<ClipCuts> {
        let peph = &self.cur.peph;
        let playhead = self.cur.transport.playhead_beat;
        let cut = match at {
            SplitAt::Cursor { snap: true } => {
                peph.arrangement_hover_beat.or(peph.arrangement_hover_beat_raw).or(playhead)
            }
            SplitAt::Cursor { snap: false } => {
                peph.arrangement_hover_beat_raw.or(peph.arrangement_hover_beat).or(playhead)
            }
            SplitAt::Grid => None,
        };
        let unit = crate::view::snap::arrange_snap_config(self)
            .grid_unit(self.cur.view.look.arrange_zoom_x.max(1.0));
        match (at, cut, unit) {
            (SplitAt::Cursor { .. }, Some(p), _) => {
                Some(Box::new(move |s, e| common::model::split_boundaries(s, e, [p], 0.0)))
            }
            (SplitAt::Grid, _, Some(unit)) => Some(Box::new(move |s, e| {
                let lines = grid_lines_within(unit, 0.0, s, e);
                common::model::split_boundaries(s, e, lines, MIN_CLIP_LEN_BEATS)
            })),
            (SplitAt::Cursor { .. }, None, _) => {
                self.ui_ephemeral.status_message =
                    "Split: マウスを arrangement に置くか再生中に E を押してください".into();
                None
            }
            (SplitAt::Grid, _, None) => {
                self.ui_ephemeral.status_message = "Split: グリッドの分割が選ばれていません".into();
                None
            }
        }
    }

    /// 分割するアレンジのクリップ。 ポインタ直下のクリップ、無ければ選択クリップ
    /// (範囲が立っているとき)。 ランチャーのセルは曲の時間軸に居ないので含めない。
    fn split_clip_targets(&self) -> Option<Vec<ClipKey>> {
        let targets = match self.cur.peph.arrangement_hover_clip {
            Some(hover) => vec![hover],
            None if self.cur.selection.time.is_some() => self.selected_clip_refs(),
            None => return None,
        };
        let song = self.cur.song_doc.song();
        Some(targets.into_iter().filter(|k| !song.is_session_clip(*k)).collect())
    }

    /// オーディオエディタで、ポインタが乗っている event を割る。
    ///
    /// - 切り口: `Cursor` = ポインタの拍 (吸着なし) / `Grid` = アレンジのスナップ設定の
    ///   グリッド線 (単位はオーディオエディタの表示倍率で決まる)。
    /// - `Cursor` は後ろの片を、`Grid` は全片を選択する。
    fn split_audio_editor_events(&mut self, at: SplitAt) {
        let (Some(target), Some(hover)) =
            (self.cur.peph.audio_editor_clip, self.cur.peph.audio_editor_hover_beat_in_clip)
        else {
            return;
        };
        let unit = crate::view::snap::arrange_snap_config(self)
            .grid_unit(self.cur.peph.audio_editor_zoom_x.max(1.0));
        let Some((content_id, origin)) = self
            .cur
            .song_doc
            .song()
            .clip_by_key(target)
            .map(|c| (c.content_id, c.content_origin_beat()))
        else {
            return;
        };
        // 切るのは「ポインタが乗っている event」。 1 点で切るときは切り口が端に来ない event
        // (= 内側に乗っている) を選ぶ。
        let under = |s: f64, e: f64| match at {
            SplitAt::Cursor { .. } => common::model::cuts_span(hover, s, e),
            SplitAt::Grid => hover >= s && hover < e,
        };
        let event_id = match self.cur.song_doc.song().clip_contents.get(&content_id) {
            Some(ClipContent::Audio(audio)) => audio
                .events
                .iter()
                .find(|e| under(e.start(), e.end()))
                .map(|e| e.id),
            _ => return,
        };
        let Some(event_id) = event_id else {
            self.ui_ephemeral.status_message =
                "Split: カーソル位置に分割可能な event がありません".into();
            return;
        };
        let (cuts, min_piece): (ClipCuts, f64) = match (at, unit) {
            (SplitAt::Cursor { .. }, _) => (Box::new(move |_, _| vec![hover]), 0.0),
            (SplitAt::Grid, Some(unit)) => {
                (Box::new(move |s, e| grid_lines_within(unit, -origin, s, e)), MIN_CLIP_LEN_BEATS)
            }
            (SplitAt::Grid, None) => {
                self.ui_ephemeral.status_message = "Split: グリッドの分割が選ばれていません".into();
                return;
            }
        };
        let mut pieces: Vec<u32> = Vec::new();
        self.edit_song_checked(|song| {
            let Some(ClipContent::Audio(audio)) = song.clip_contents.get_mut(&content_id) else {
                return false;
            };
            pieces = audio.split_events(
                |e| {
                    if e.id == event_id {
                        cuts(e.start(), e.end())
                    } else {
                        Vec::new()
                    }
                },
                min_piece,
            );
            !pieces.is_empty()
        });
        if pieces.is_empty() {
            self.ui_ephemeral.status_message = match at {
                SplitAt::Cursor { .. } => "Split: カーソル位置に分割可能な event がありません".into(),
                SplitAt::Grid => "Split: グリッド線を跨ぐ event がありません".into(),
            };
            return;
        }
        // 選択は index (範囲からの導出) なので、編集後の並びで id を引き直す。
        let select: HashSet<u32> = match at {
            // 1 点で切ったら後ろの片 (分割直後に続きを編集することが多い、Reaper / Bitwig 流)。
            SplitAt::Cursor { .. } => pieces.iter().copied().filter(|&id| id != event_id).collect(),
            SplitAt::Grid => pieces.iter().copied().collect(),
        };
        let indices: Vec<usize> = match self.cur.song_doc.song().clip_contents.get(&content_id) {
            Some(ClipContent::Audio(a)) => a
                .events
                .iter()
                .enumerate()
                .filter(|(_, e)| select.contains(&e.id))
                .map(|(i, _)| i)
                .collect(),
            _ => Vec::new(),
        };
        self.set_audio_event_selection(&indices);
        self.ui_ephemeral.status_message = "Split: event を分割しました".into();
    }
}

/// アレンジのクリップを、それぞれの song 拍で割り、割れたクリップごとの全片を返す ([`Song::split_clips`])。
///
/// 時間を動かす操作の境目と違うのは、後ろの片から口パク自動生成の印を外すこと (それでも口の作り直しは、自動の口を
/// 置く範囲にある片を上書きする。`docs/plan_pakupaku.md` §3 の 8)。
pub(crate) fn split_clips_by_hand(song: &mut Song, cuts: &[(ClipKey, Vec<f64>)]) -> Vec<Vec<ClipKey>> {
    let split = song.split_clips(cuts);
    for piece in split.iter().flat_map(|pieces| pieces.iter().skip(1)) {
        if let Some(clip) = song.clip_by_key_mut(*piece) {
            clip.auto_lipsync = false;
            clip.lipsync_gen = 0;
        }
    }
    split
}

/// 範囲の両端でクリップを割ってから中のクリップを扱う操作 (ミュート / `J` / 範囲の移動) の、割る所。トラック `track_ids` の
/// クリップを `beats` で割る ([`split_clips_by_hand`])。
pub(crate) fn split_tracks_by_hand(song: &mut Song, track_ids: &[u32], beats: &[f64]) {
    let cuts = song.cuts_at(beats, |id| track_ids.contains(&id));
    split_clips_by_hand(song, &cuts);
}
