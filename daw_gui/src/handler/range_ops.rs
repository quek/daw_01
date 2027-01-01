//! handler::range_ops — **時間範囲に対する編集** (`docs/plan_range_selection.md` §8)
//!
//! 範囲操作は「範囲の境界で分割し、範囲部分だけに適用する」 で統一されている。消すだけなら窓を削り
//! ([`common::model::carve_range`] = 非重なり規則と同じ 1 本)、中のクリップを残して扱うなら両端で割る
//! ([`super::split::split_tracks_by_hand`])。ノートとオーディオ event の選択の削除はここを通らない (選んだもの自体を消す)。

use super::pianoroll_open::is_note_range;
use super::split::split_tracks_by_hand;
use crate::app_types::EditSurface;
use crate::clipboard::FollowingAutomation;
use crate::event::AppEvent;
use crate::event_range::{RangeEvent, RangeMoveMode, RowDest};
use crate::state::*;
use common::model::{
    AutomationClip, AutomationLaneKey, BEAT_EPS, ClipWindow, LaneRef, TimeSelection, at_or_after, mark_cut_tails, same_beat,
    same_span, span_within, spans_overlap,
};

impl AppData {
    /// 範囲がアクティブなときの `Delete` と、`Ctrl+X` の消す側 (`cut`)。
    ///
    /// 範囲の境界で分割し、**範囲部分だけ**を削除する。時間は詰めない (詰めるのは [`Self::remove_time`])。
    /// 選択範囲そのものは残す (Live と同じ — 続けて別の操作ができる)。カットでは、頭を取られて残る片を続きの片にする
    /// ([`mark_cut_tails`])。
    pub(crate) fn remove_time_selection(&mut self, cut: bool) {
        let Some(sel) = self.cur.selection.time.clone() else {
            return;
        };
        let lanes = self.range_lanes(&sel);
        let (a, b) = (sel.start_beat, sel.end_beat);
        if !has_clips_in(self.cur.song_doc.song(), (a, b), sel.track_row_ids(), &lanes) {
            return;
        }
        self.edit_song(|song| {
            for track_id in sel.track_row_ids() {
                if cut && let Some(track) = song.track_by_id_mut(track_id) {
                    mark_cut_tails(&mut track.clips, a, b);
                }
                song.carve_clip_range(track_id, a, b, None);
            }
            for key in &lanes {
                if let Some(lane) = song.automation_lane_by_key_mut(key.track, key.lane) {
                    lane.carve_clip_range(a, b, None);
                }
            }
        });
    }

    /// 範囲がアクティブなときの `Q` (ミュート)。
    ///
    /// 範囲の境界でクリップを分割し、**範囲部分だけ**の `muted` を反転する
    /// (Live §6.9 "Pressing the 0 key deactivates a selection of material,
    /// even if it contains multiple clips")。 範囲内のクリップが全部ミュート済みなら
    /// 解除、1 つでも鳴っていればミュート。
    pub fn apply_mute_time_selection(&mut self) {
        let Some(sel) = self.cur.selection.time.clone() else {
            return;
        };
        // 反転方向は「1 つでも鳴っていればミュート」 (トグルの一般規約)。
        let song = self.cur.song_doc.song();
        let rows = sel.track_row_ids().filter_map(|id| song.track_by_id(id));
        let mut clips = rows.flat_map(|t| &t.clips).filter(|c| sel.intersects(c.start_beat, c.length_beats)).peekable();
        if clips.peek().is_none() {
            return;
        }
        let next = !clips.all(|c| c.muted);
        self.edit_song(|song| {
            // 境界で割ってから、範囲に完全に入るクリップだけを反転する。
            let tracks: Vec<u32> = sel.track_row_ids().collect();
            split_tracks_by_hand(song, &tracks, &[sel.start_beat, sel.end_beat]);
            for track_id in tracks {
                if let Some(track) = song.track_by_id_mut(track_id) {
                    for clip in &mut track.clips {
                        if sel.contains_span(clip.start_beat, clip.length_beats) {
                            clip.muted = next;
                        }
                    }
                }
            }
        });
    }
}

/// 範囲の移動 / 複製で一緒に運ぶレーン: 明示して選んだ `lanes` と、`follow` なら同じトラックへ置く行のレーン。
/// **同じレーンを二度運ばない** (二重にずらすと 2 倍動く)。
fn carried_lanes(
    song: &common::model::Song,
    track_map: &[(u32, u32)],
    follow: bool,
    mut lanes: Vec<AutomationLaneKey>,
) -> Vec<AutomationLaneKey> {
    let kept_rows = track_map.iter().filter(|(from, to)| follow && from == to);
    for key in kept_rows.flat_map(|&(id, _)| lane_keys_of(song, id)) {
        if !lanes.contains(&key) {
            lanes.push(key);
        }
    }
    lanes
}

/// 範囲 `lanes` を `track_map` で動かすとき、`track` は (行ごと置けなくて) 元の所に残るか。範囲に入っていないトラックは残るとは
/// 言わない (レーンだけを選んで動かせる)。
fn stays_behind(lanes: &[LaneRef], track_map: &[(u32, u32)], track: u32) -> bool {
    lanes.contains(&LaneRef::Track(track)) && track_map.iter().all(|(from, _)| *from != track)
}

/// トラック `tracks` とレーン `lanes` の `[a, b)` に、クリップが掛かっているか。無ければ範囲の編集は何も変えない。
fn has_clips_in(
    song: &common::model::Song,
    (a, b): (f64, f64),
    tracks: impl IntoIterator<Item = u32>,
    lanes: &[AutomationLaneKey],
) -> bool {
    fn any_in<T: ClipWindow>(clips: &[T], range: (f64, f64)) -> bool {
        clips.iter().any(|c| spans_overlap((c.window_start(), c.window_end()), range))
    }
    tracks.into_iter().filter_map(|id| song.track_by_id(id)).any(|t| any_in(&t.clips, (a, b)))
        || lanes.iter().filter_map(|k| song.automation_lane_by_key(k.track, k.lane)).any(|l| any_in(&l.clips, (a, b)))
}

impl AppData {
    /// 範囲を **形のまま** クリップボードへ (`Ctrl+C` / `Ctrl+X`)。
    ///
    /// - 位置は**範囲の先頭**を原点にした相対 — 範囲 4〜12 で素材が 6〜10 にしか
    ///   無ければ先頭 2 拍ぶんの空白も一緒にコピーされ、貼った先でも同じ間隔になる。
    /// - 範囲からはみ出したクリップは**窓を詰めて**取り込む (content は触らない)。
    /// - トラックは範囲が掛かっている行のうち最上段を 0 とした相対 index。
    /// - オートメーションも、カットで消えるものを全部運ぶ ([`Self::range_lanes`])。レーンの行だけを選んだ範囲なら、
    ///   オートメーションクリップとして写す (貼り先はマウスの下のレーン)。
    pub fn copy_time_selection_clip(&self) -> Option<(String, usize)> {
        let sel = self.cur.selection.time.as_ref()?;
        let song = self.cur.song_doc.song();
        let (a, b) = (sel.start_beat, sel.end_beat);
        let piece_of = |key: AutomationLaneKey| -> Option<(AutomationLaneKey, Vec<AutomationClip>)> {
            let lane = song.automation_lane_by_key(key.track, key.lane)?;
            let pieces: Vec<AutomationClip> = lane.clips.iter().filter_map(|c| c.piece(a, b)).collect();
            (!pieces.is_empty()).then_some((key, pieces))
        };
        let lanes: Vec<_> = self.range_lanes(sel).into_iter().filter_map(piece_of).collect();
        let Some(top_row) = sel.track_row_ids().min_by_key(|id| song.track_index_by_id(*id)) else {
            let clips: Vec<_> = lanes.into_iter().flat_map(|(key, clips)| clips.into_iter().map(move |c| (key, c))).collect();
            return self.automation_clips_json(&clips, a);
        };
        let (clips, top_track) = match self.time_selection_clips_copy() {
            Some((clips, _, top)) => (clips, song.tracks.get(top)?.id),
            None => (Vec::new(), top_row),
        };
        let count = if clips.is_empty() { lanes.iter().map(|(_, c)| c.len()).sum() } else { clips.len() };
        if count == 0 {
            return None;
        }
        let mut envelope = self.envelope_with_media(crate::clipboard::ClipboardPayload::Clips(clips));
        envelope.top_track = Some(top_track);
        envelope.automation = FollowingAutomation::of(song, top_track, (a, b), lanes);
        Some((envelope.to_json()?, count))
    }

    /// 範囲の編集が効くオートメーションのレーン: 範囲に入れたレーンの行と、追従設定が ON なら、範囲に入れたトラックの
    /// 全部のレーン (閉じているものも)。
    fn range_lanes(&self, sel: &TimeSelection) -> Vec<AutomationLaneKey> {
        let song = self.cur.song_doc.song();
        let mut keys: Vec<AutomationLaneKey> = Vec::new();
        for lane in &sel.lanes {
            match *lane {
                LaneRef::Automation(key) => keys.push(key),
                LaneRef::Track(id) if self.ui_prefs.automation_follows_clips => keys.extend(lane_keys_of(song, id)),
                _ => {}
            }
        }
        let mut seen = std::collections::HashSet::new();
        keys.retain(|key| seen.insert(*key));
        keys
    }

    /// 範囲で切ったクリップの写し (copy と、§5.6 の範囲ドラッグの昇格が共用)。
    /// 戻りは `(写し, 範囲の先頭 = 相対拍の原点, 最上段の track index)`。
    pub(crate) fn time_selection_clips_copy(
        &self,
    ) -> Option<(Vec<crate::clipboard::ClipCopy>, f64, usize)> {
        let sel = self.cur.selection.time.as_ref()?;
        let song = self.cur.song_doc.song();
        let mut resolved: Vec<(usize, common::model::Clip)> = Vec::new();
        let mut carrier = song.raw_head_carrier();
        for key in self.selected_clip_refs() {
            let (Some(t_idx), Some(clip)) =
                (song.track_index_by_id(key.track_id), song.clip_by_key(key))
            else {
                continue;
            };
            if let Some(mut piece) = clip.piece(sel.start_beat, sel.end_beat) {
                carrier.carry(key, &mut piece);
                resolved.push((t_idx, piece));
            }
        }
        if resolved.is_empty() {
            return None;
        }
        let min_track = resolved.iter().map(|(ti, _)| *ti).min().unwrap_or(0);
        let mut clips = Vec::with_capacity(resolved.len());
        for (ti, c) in &resolved {
            // 写しから content を作る貼り付けは、audio の take を元の編集から始める (`AudioEvent::take_origins`)。
            let content = song.clip_contents.get(&c.content_id).map(|x| x.copied_from(song.project_id, c.content_id)).unwrap_or_default();
            let name = song.clip_content_names.get(&c.content_id).cloned();
            let track_offset = (*ti as i64) - (min_track as i64);
            // **範囲の先頭が原点** — 前後の空白がそのまま運ばれる。
            clips.push(crate::clipboard::ClipCopy::of(c, content, name, track_offset, c.start_beat - sel.start_beat));
        }
        Some((clips, sel.start_beat, min_track))
    }
}

impl AppData {
    /// [`RangeEvent`] の処理 (`AppEvent::Range` の 1 arm)。
    pub(crate) fn handle_range_event(&mut self, ev: RangeEvent) {
        match ev {
            RangeEvent::Mute => self.apply_mute_time_selection(),
            RangeEvent::Nudge { delta_beats } => self.nudge_time_selection(delta_beats),
            RangeEvent::Duplicate { unique } => self.duplicate_time_selection(unique),
            RangeEvent::Move { range, delta_beats, rows, mode, grabbed } => {
                if let Some(key) = grabbed {
                    self.cur.selection.range_anchor = Some(RangeEnd::Clip(key));
                }
                self.move_range_to_rows(range, delta_beats, &rows, mode);
            }
        }
    }

    /// アレンジャーの `D` / `Alt+D` = **範囲を 1 つ後ろへ複製**する
    /// (`docs/plan_range_selection.md` §6)。
    ///
    /// 送る量は範囲の長さ。 行き先は上書き規則で削られるので、複製後の範囲には
    /// **複製したものしか居ない** — 次の `D` が元から居たクリップを巻き込まない。
    fn duplicate_time_selection(&mut self, unique: bool) {
        let Some(sel) = self.time_selection() else {
            return;
        };
        let (a, b) = (sel.start_beat, sel.end_beat);
        let map: Vec<(u32, u32)> = sel.track_row_ids().map(|id| (id, id)).collect();
        let automation_clips = self.cur.selection.last_edit_select == Some(EditSurface::AutomationClips);
        self.copy_time_range(a, b, b - a, &map, unique);
        // オートメーションクリップを選んで押したなら、続けてのコピーや削除も複製したクリップに効く。
        if automation_clips {
            self.cur.selection.selected_automation_clips = self.arrangement_selected_automation_clip_refs();
            self.cur.selection.last_edit_select = Some(EditSurface::AutomationClips);
        }
    }

    /// クリップヘッダのドラッグの確定: 範囲の中身を行ごとの行き先へ動かす / 複製する。
    /// 行の無い余白へ落ちた行 ([`RowDest::NewTrack`]) のぶんだけ先にトラックを作る
    /// (作れなければ何もしない)。
    fn move_range_to_rows(&mut self, (a, b): (f64, f64), delta_beats: f64, rows: &[(u32, RowDest)], mode: RangeMoveMode) {
        let new_tracks = rows
            .iter()
            .filter_map(|(_, dest)| match dest {
                RowDest::NewTrack(i) => Some(i + 1),
                RowDest::Track(_) => None,
            })
            .max()
            .unwrap_or(0);
        let created = self.append_empty_tracks_ids(new_tracks);
        if created.len() != new_tracks {
            return;
        }
        let map: Vec<(u32, u32)> = rows
            .iter()
            .map(|&(from, dest)| match dest {
                RowDest::Track(to) => (from, to),
                RowDest::NewTrack(i) => (from, created[i]),
            })
            .collect();
        match mode {
            RangeMoveMode::Move => self.move_time_range(a, b, delta_beats, &map),
            RangeMoveMode::CopyLinked => self.copy_time_range(a, b, delta_beats, &map, false),
            RangeMoveMode::CopyUnique => self.copy_time_range(a, b, delta_beats, &map, true),
        }
    }

    /// 範囲がアクティブなときの ←→ = **範囲内の素材をナッジ**する
    /// (Live §6.9 "You can nudge a selection of material using the left and right
    /// arrow keys")。 範囲そのものも同じ量だけ動く。
    ///
    /// 境界でクリップを割ってから、範囲に完全に入るものだけを動かす。 移動先は
    /// 上書き規則で削ってから置く。 追従設定が ON ならそのトラックの automation も
    /// 同じ量だけ動く。
    pub fn nudge_time_selection(&mut self, delta_beats: f64) {
        if same_beat(delta_beats, 0.0) {
            return;
        }
        let Some(sel) = self.cur.selection.time.clone() else {
            return;
        };
        // ナッジは縦に動かさないので写像は恒等。 **トラック行**だけが対象 —
        // オートメーションレーン行しか掛かっていないトラックのクリップは動かさない。
        let map: Vec<(u32, u32)> = sel.track_row_ids().map(|id| (id, id)).collect();
        // 押しっぱなしのキーリピートを 1 undo step に畳む (ノートの nudge と同じ)。
        self.cur.song_doc.use_stream_scope(StreamGesture::RangeNudge);
        self.move_time_range(sel.start_beat, sel.end_beat, delta_beats, &map);
    }

    /// `[a, b)` × `track_map` の移動が、いま選んでいる範囲を動かすものなら、その範囲。選んでいないクリップを掴んだときは、拍が
    /// たまたま同じでも `None`。
    fn selection_moved_by(&self, (a, b): (f64, f64), track_map: &[(u32, u32)]) -> Option<&TimeSelection> {
        let sel = self.cur.selection.time.as_ref().filter(|t| !is_note_range(t))?;
        let selected = track_map.iter().all(|(from, _)| sel.has_lane(LaneRef::Track(*from)));
        (selected && same_span((sel.start_beat, sel.end_beat), (a, b))).then_some(sel)
    }

    /// いま選んでいる範囲が**まさに** `[a, b)` なら、そこに入っているオートメーション
    /// レーン行を返す。 行として明示的に選ばれているので、追従設定に依らず動く / 複製される。
    /// 残るトラック ([`stays_behind`]) のレーンは入らない。
    fn range_automation_lanes(&self, (a, b): (f64, f64), track_map: &[(u32, u32)]) -> Vec<AutomationLaneKey> {
        let Some(sel) = self.selection_moved_by((a, b), track_map) else { return Vec::new() };
        let lane_key = |l: &LaneRef| if let LaneRef::Automation(k) = l { Some(*k) } else { None };
        sel.lanes.iter().filter_map(lane_key).filter(|k| !stays_behind(&sel.lanes, track_map, k.track)).collect()
    }

    /// **範囲の中身を動かす唯一の口** (`docs/plan_range_selection.md` §6)。
    ///
    /// 矢印キーのナッジと、クリップヘッダのドラッグが共有する。 「クリップを動かす」
    /// 操作は無い — 動かせるのは常に範囲で、クリップ 1 つを選んだ状態はその範囲が
    /// たまたまクリップの占有区間と一致しているだけ。
    ///
    /// `track_map` は `(移動元トラック, 行き先トラック)`。 縦に動かさないナッジは
    /// 恒等写像を渡す。 境界でクリップを割ってから、範囲に完全に入るものだけを
    /// 動かし、行き先は上書き規則 ([`Track::place_clip`]) で削ってから置く。
    ///
    /// automation が追従するのは**同じトラックへ動かすとき**だけ。 行き先が別トラック
    /// なら、そこのレーンは別のデバイス / パラメータなので対応付けようがない。
    pub fn move_time_range(
        &mut self,
        a: f64,
        b: f64,
        delta_beats: f64,
        track_map: &[(u32, u32)],
    ) {
        if at_or_after(a, b) {
            return;
        }
        // 曲頭より前へは動かさない (クランプ量ぶん全体を詰める)。
        let delta = delta_beats.max(-a);
        let vertical = track_map.iter().any(|(from, to)| from != to);
        if same_beat(delta, 0.0) && !vertical {
            return;
        }
        let follow = self.ui_prefs.automation_follows_clips;
        let same_range = self.selection_moved_by((a, b), track_map).is_some();
        let auto_lanes = self.range_automation_lanes((a, b), track_map);
        let lanes = carried_lanes(self.cur.song_doc.song(), track_map, follow, auto_lanes);
        let sources: Vec<u32> = track_map.iter().map(|&(from, _)| from).collect();
        let anchor = self.anchor_landing((a, b), delta, track_map);
        // 中身の無い範囲なら、動くのは範囲そのものだけ。
        let filled = has_clips_in(self.cur.song_doc.song(), (a, b), sources.iter().copied(), &lanes);
        let edit = |song: &mut common::model::Song| {
            // 1. 元の場所から全部抜く。 行き先を空ける前に抜き終える — 移動元と
            //    行き先が交差していても、抜いたものを削ってしまわない。
            split_tracks_by_hand(song, &sources, &[a, b]);
            let mut moving: Vec<(u32, common::model::Clip)> = Vec::new();
            for &(from, to) in track_map {
                take_range_clips(song, from, to, (a, b), delta, &mut moving);
            }
            // 2. 行き先へ置く (上書き規則は `place_clip` が持つ)。
            for (to, clip) in moving {
                song.place_clip(to, clip);
            }
            // 3. automation。
            for key in lanes {
                shift_one_lane(song, key, a, b, delta);
            }
        };
        if filled {
            self.edit_song(edit);
        }
        // 4. 範囲そのものも一緒に動く (行き先トラックへ貼り替える)。 この区間を
        //    選んでいなかった (= ヘッダを掴んだのが選択外のクリップ) なら、動かした
        //    先を新しい選択にする。
        if same_range {
            if let Some(sel) = self.cur.selection.time.as_mut() {
                sel.start_beat += delta;
                sel.end_beat += delta;
                // 動かさなかったトラックの行は、範囲からも外す (残すと、動かしていない所を次の操作が触る)。
                let was = sel.lanes.clone();
                sel.lanes.retain(|lane| match lane {
                    LaneRef::Track(id) => !stays_behind(&was, track_map, *id),
                    LaneRef::Automation(key) => !stays_behind(&was, track_map, key.track),
                    _ => true,
                });
                for lane in &mut sel.lanes {
                    if let LaneRef::Track(id) = lane
                        && let Some(&(_, to)) = track_map.iter().find(|(from, _)| from == id)
                    {
                        *id = to;
                    }
                }
            }
            self.follow_edited_time_selection();
        } else {
            let mut lanes: Vec<LaneRef> = Vec::new();
            for &(_, to) in track_map {
                if !lanes.contains(&LaneRef::Track(to)) {
                    lanes.push(LaneRef::Track(to));
                }
            }
            self.set_time_selection(TimeSelection::new(a + delta, b + delta, lanes));
        }
        self.anchor_at_landing(anchor);
    }

    /// 範囲の中身を**複製**して行き先へ置く (クリップヘッダの Ctrl+ドラッグ)。
    ///
    /// [`Self::move_time_range`] と対になる 1 本。 元は 1 拍も触らない — 範囲から
    /// はみ出した部分は**窓を詰めて**コピーするので、元クリップを割る必要が無い。
    /// `unique` なら content も fork する (`Ctrl+Shift`)。
    pub fn copy_time_range(
        &mut self,
        a: f64,
        b: f64,
        delta_beats: f64,
        track_map: &[(u32, u32)],
        unique: bool,
    ) {
        if at_or_after(a, b) {
            return;
        }
        let delta = delta_beats.max(-a);
        let follow = self.ui_prefs.automation_follows_clips;
        let anchor = self.anchor_landing((a, b), delta, track_map);
        let auto_lanes = self.range_automation_lanes((a, b), track_map);
        let song = self.cur.song_doc.song();
        let lanes = carried_lanes(song, track_map, follow, auto_lanes.clone());
        if has_clips_in(song, (a, b), track_map.iter().map(|&(from, _)| from), &lanes) {
            self.edit_song(|song| {
                let mut copies: Vec<(u32, common::model::Clip)> = Vec::new();
                for &(from, to) in track_map {
                    collect_range_copies(song, from, to, (a, b), delta, &mut copies);
                }
                for (to, mut clip) in copies {
                    if unique {
                        clip.content_id = song.fork_content(clip.content_id);
                    }
                    song.place_clip(to, clip);
                }
                for key in lanes {
                    copy_one_lane(song, key, (a, b), delta, unique);
                }
            });
        }
        // 複製を選択にする (D 連打の後方連鎖と同じ規約)。 行は複製した先の
        // トラック行 + 明示的に選ばれていたオートメーションレーン行。
        let mut lanes: Vec<LaneRef> = Vec::new();
        for &(_, to) in track_map {
            if !lanes.contains(&LaneRef::Track(to)) {
                lanes.push(LaneRef::Track(to));
            }
        }
        for key in auto_lanes {
            if !lanes.contains(&LaneRef::Automation(key)) {
                lanes.push(LaneRef::Automation(key));
            }
        }
        self.set_time_selection(TimeSelection::new(a + delta, b + delta, lanes));
        self.anchor_at_landing(anchor);
    }

    /// 範囲がアクティブなときの Shift+←→ = **範囲の右端を伸縮**する
    /// (Live §6.9 "hold Shift and use the arrow keys to extend or shorten the selection")。
    /// 左端 (アンカー) は動かない。 幅がゼロ以下になる縮小は無視する。
    pub(crate) fn resize_time_selection(&mut self, delta_beats: f64) {
        let Some(sel) = self.cur.selection.time.as_mut() else {
            return;
        };
        let next_end = sel.end_beat + delta_beats;
        if at_or_after(sel.start_beat, next_end) {
            return;
        }
        sel.end_beat = next_end;
        self.follow_edited_time_selection();
    }

    /// クリップの端を動かす編集。範囲が、掛かっているクリップの外接区間ちょうど (= クリップを選んだだけ) なら、編集後の
    /// 外接区間へ張り直す — 前の長さのままだと、次の移動や複製がクリップをそこで割る。
    pub(crate) fn keeping_range_on_clips(&mut self, edit: impl FnOnce(&mut Self)) {
        let (clips, lane_clips) = (self.arrangement_selected_clip_refs(), self.arrangement_selected_automation_clip_refs());
        let span = |app: &Self| {
            let song = app.cur.song_doc.song();
            let on_track = clips.iter().filter_map(|k| song.clip_by_key(*k)).map(common::model::Clip::song_window);
            let on_lane = lane_clips.iter().filter_map(|k| song.automation_clip(*k)).map(|(c, _)| (c.window_start(), c.window_end()));
            on_track.chain(on_lane).reduce(|a, b| (a.0.min(b.0), a.1.max(b.1)))
        };
        let before = span(self);
        edit(self);
        let after = span(self);
        if let (Some(sel), Some(before), Some(after)) = (self.cur.selection.time.as_mut(), before, after)
            && same_span((sel.start_beat, sel.end_beat), before)
        {
            (sel.start_beat, sel.end_beat) = after;
        }
    }

    /// 範囲をその場で書き換えた (動かした / 伸ばした) 後の追従。最後に触った面も範囲へ移す (見出しを押した後に
    /// クリップを動かして Delete を押すと、クリップでなくトラックが消えてしまう)。カーソルが範囲の中のクリップの行に居れば動かさず、
    /// 居なければ [`Self::time_selection_home_track`] へ移す。
    pub(crate) fn follow_edited_time_selection(&mut self) {
        self.cur.selection.track_pressed = false;
        if let Some(face) = self.time_selection_surface() {
            self.cur.selection.last_edit_select = Some(face);
        }
        let cursor = self.cursor_track_id();
        let mut on_clip = false;
        self.visit_arrangement_selected_clips(|c| on_clip |= Some(c.key.track_id) == cursor);
        if !on_clip && let Some(tid) = self.time_selection_home_track() {
            self.select_track(tid);
        }
    }

    /// 選択範囲にカーソルを追従させるトラック: 範囲の中のクリップが居る最初の行、クリップが無ければ最初の行。
    /// 空の行から範囲を引いたときにその行を取ると、インスペクタが選んだクリップでなく空のトラックを見せる。
    pub(crate) fn time_selection_home_track(&self) -> Option<u32> {
        let mut home = None;
        self.visit_arrangement_selected_clips(|c| home = home.or(Some(c.key.track_id)));
        home.or_else(|| self.time_selection()?.track_ids().next())
    }
}

/// トラックの automation レーンの住所を全部並べる (閉じているレーンも含む)。
fn lane_keys_of(
    song: &common::model::Song,
    track_id: u32,
) -> Vec<common::model::AutomationLaneKey> {
    song.track_by_id(track_id)
        .map(|t| {
            t.automation_lanes
                .iter()
                .map(|l| common::model::AutomationLaneKey { track: track_id, lane: l.id })
                .collect()
        })
        .unwrap_or_default()
}

/// `from` トラックの `[a, b)` に掛かるクリップを、範囲で**窓を詰めて**複製し
/// `delta` 先へ置いたものを `out` へ積む (行き先 `to` 付き)。 元は 1 拍も触らない。
fn collect_range_copies(
    song: &common::model::Song,
    from: u32,
    to: u32,
    (a, b): (f64, f64),
    delta: f64,
    out: &mut Vec<(u32, common::model::Clip)>,
) {
    let Some(track) = song.track_by_id(from) else {
        return;
    };
    for mut copy in track.clips.iter().filter_map(|c| c.piece(a, b)) {
        copy.id = 0;
        copy.start_beat += delta;
        // 新規クリップにクロスフェードの張り出しは無い。
        copy.xfade_lead_beats = 0.0;
        copy.xfade_tail_beats = 0.0;
        copy.auto_lipsync = false;
        copy.lipsync_gen = 0;
        out.push((to, copy));
    }
}

/// `from` トラックから、`[a, b)` に**完全に入った**クリップを抜いて `delta` ずらしたものを `out` へ積む
/// (行き先 `to` 付き。範囲の両端では割り終えている前提)。 抜くだけで置きはしない —
/// 移動元と行き先が交差していても、抜いたものを削ってしまわないため。
fn take_range_clips(
    song: &mut common::model::Song,
    from: u32,
    to: u32,
    (a, b): (f64, f64),
    delta: f64,
    out: &mut Vec<(u32, common::model::Clip)>,
) {
    let Some(track) = song.track_by_id_mut(from) else {
        return;
    };
    track.clips.retain(|c| {
        if !span_within(c.song_window(), (a, b)) {
            return true;
        }
        let mut c = c.clone();
        c.start_beat += delta;
        // 別トラックへ渡すなら id は行き先で採番し直す。 `place_clip` は同じ id を
        // 「置き直し」と見なすので、借りてきた id をそのまま渡すと行き先の無関係な
        // クリップが黙って消える。
        if to != from {
            c.id = 0;
        }
        out.push((to, c));
        false
    });
}

/// 1 レーンの `[a, b)` の automation クリップを `delta` ずらす。
fn shift_one_lane(
    song: &mut common::model::Song,
    key: common::model::AutomationLaneKey,
    a: f64,
    b: f64,
    delta: f64,
) {
    let Some(lane) = song.automation_lane_by_key_mut(key.track, key.lane) else {
        return;
    };
    lane.split_at(a);
    lane.split_at(b);
    let mut moving: Vec<common::model::AutomationClip> = Vec::new();
    lane.clips.retain(|c| {
        let inside = span_within((c.window_start(), c.window_end()), (a, b));
        if inside {
            moving.push(c.clone());
        }
        !inside
    });
    if moving.is_empty() {
        return;
    }
    lane.carve_clip_range(a + delta, b + delta, None);
    for mut c in moving {
        c.start_beat += delta;
        lane.clips.push(c);
    }
}

impl AppData {
    /// 範囲がアクティブなときの ↑↓ = **範囲をレーン方向へ伸ばす**
    /// (`docs/plan_range_selection.md` §3.2)。
    ///
    /// `dir > 0` で今の範囲の一番下の行の**次の行**を、`dir < 0` で一番上の行の
    /// **前の行**を範囲に足す。 行の並びは widget がこのフレームにレイアウトしたもの
    /// (`ui_ephemeral.last_arrange_rows`) を使うので、折り畳み / オートメーションレーンの
    /// 展開状態がそのまま反映される。
    pub(crate) fn extend_time_selection_lanes(&mut self, dir: i32) {
        let rows = self.cur.peph.last_arrange_rows.clone();
        let Some(sel) = self.cur.selection.time.as_mut() else {
            return;
        };
        let index_of = |row: &crate::widgets::arrangement::ArrangementRow| -> Option<usize> {
            let lane = row.key.lane_ref();
            sel.lanes.iter().position(|l| *l == lane)
        };
        let included: Vec<usize> = rows
            .iter()
            .enumerate()
            .filter(|(_, r)| index_of(r).is_some())
            .map(|(i, _)| i)
            .collect();
        let Some((&first, &last)) = included.first().zip(included.last()) else {
            return;
        };
        let next = if dir > 0 { last.checked_add(1) } else { first.checked_sub(1) };
        let Some(next) = next.filter(|i| *i < rows.len()) else {
            return;
        };
        let lane = rows[next].key.lane_ref();
        for lane in self.cur.song_doc.song().with_group_contents(vec![lane]) {
            if !sel.lanes.contains(&lane) {
                sel.lanes.push(lane);
            }
        }
        self.follow_edited_time_selection();
    }
}

/// 1 レーンの `[a, b)` の automation クリップを、範囲で窓を詰めて `offset` 先へ**複製**する (元は触らない)。
/// 複製先は上書き規則で空けてから置く。`unique` なら中身も分ける。
fn copy_one_lane(
    song: &mut common::model::Song,
    key: common::model::AutomationLaneKey,
    (a, b): (f64, f64),
    offset: f64,
    unique: bool,
) {
    let Some(lane) = song.automation_lane_by_key(key.track, key.lane) else {
        return;
    };
    let mut copies: Vec<_> = lane.clips.iter().filter_map(|c| c.piece(a, b)).collect();
    if copies.is_empty() {
        return;
    }
    for c in &mut copies {
        c.id = 0;
        c.start_beat += offset;
        if unique {
            c.content_id = song.fork_content(c.content_id);
        }
    }
    let Some(lane) = song.automation_lane_by_key_mut(key.track, key.lane) else {
        return;
    };
    lane.fill_range(a + offset, b + offset, copies);
}

// ============================================================
// Live §6.11 "…Time": 全トラック縦断で時間そのものを動かす (docs/plan_time_ops.md)
// ============================================================

impl AppData {
    /// "…Time" 5 コマンドの dispatch (`handle_event` の巨大 match を太らせないための 1 arm)。
    pub(crate) fn handle_time_event(&mut self, ev: AppEvent) {
        match ev {
            AppEvent::DeleteTime => self.remove_time(false),
            AppEvent::CutTime => self.remove_time(true),
            AppEvent::DuplicateTime => self.duplicate_time(),
            AppEvent::InsertSilence => self.insert_silence(),
            AppEvent::PasteTime { copy, source_project_id } => {
                self.paste_time(&copy, source_project_id);
            }
            _ => {}
        }
    }

    /// **曲の時間軸の上の**範囲選択。セルの中の選択 (ノート / オーディオ) はセル自身の拍なので `None` —
    /// 曲の拍として読むと、曲頭の無関係な区間を全トラックで切ってしまう。
    pub(crate) fn song_time_selection(&self) -> Option<&common::model::TimeSelection> {
        let song = self.cur.song_doc.song();
        self.cur.selection.time.as_ref().filter(|sel| {
            !sel.lanes.iter().any(|l| match l {
                LaneRef::KeyTrack { clip, .. } | LaneRef::AudioLane(clip) => song.is_session_clip(*clip),
                LaneRef::Track(_) | LaneRef::Automation(_) => false,
            })
        })
    }

    /// 範囲選択の `[start, end)`。無ければ status に理由を出して `None`。
    ///
    /// "…Time" コマンド群は**レーンの選択を見ない** (Live §6.11 と同じく全トラックに効く)
    /// — 見るのは時間区間だけ。
    pub(crate) fn time_ops_range(&mut self) -> Option<(f64, f64)> {
        match self.song_time_selection() {
            Some(sel) if sel.len_beats() > BEAT_EPS => Some((sel.start_beat, sel.end_beat)),
            _ => {
                self.ui_ephemeral.status_message =
                    "時間範囲を選んでください (アレンジの空きをドラッグ)".to_string();
                None
            }
        }
    }

    /// **全トラック** の時間ごとの写しを clipboard JSON に。
    /// 範囲が無ければ `None`。
    pub fn copy_time_clip(&self) -> Option<(String, common::model::TimeRangeCopy)> {
        let sel = self.song_time_selection()?;
        let copy = self.cur.song_doc.song().copy_time_range(sel.start_beat, sel.end_beat)?;
        Some((self.time_clip_json(copy.clone())?, copy))
    }

    fn time_clip_json(&self, copy: common::model::TimeRangeCopy) -> Option<String> {
        let payload = crate::clipboard::ClipboardPayload::Time(Box::new(copy));
        crate::clipboard::ClipboardEnvelope::new(self.clipboard_source(), payload).to_json()
    }

    /// 範囲の時間を全トラックから取り除いて詰める (Delete Time `Ctrl+Shift+Delete` と、`cut` = Cut Time `Ctrl+Shift+X`)。
    /// 範囲選択も、指していた時間ごと消える。
    ///
    /// カットの写しは `pending_clipboard_write` に積む (root が OS clipboard へ flush、トラックの cut と同じ経路) ので、
    /// view を通らないメニューからも呼べる。
    fn remove_time(&mut self, cut: bool) {
        let Some((a, b)) = self.time_ops_range() else { return };
        let mut taken = None;
        let ripple = self.edit_song_rippling(|song| {
            if !cut {
                return song.delete_time_range(a, b);
            }
            let (copy, ripple) = song.cut_time_range(a, b)?;
            taken = Some(copy);
            Some(ripple)
        });
        if ripple.is_none() {
            return;
        }
        if let Some(copy) = taken {
            self.ui_ephemeral.pending_clipboard_write = self.time_clip_json(copy);
        }
        let verb = if cut { "カット" } else { "削除" };
        self.ui_ephemeral.status_message = format!("時間を{verb}: {:.2} 拍", b - a);
    }

    /// 時間を差し込む編集 `f` をして、差し込んだ時間を選ぶ (行はそのまま)。差し込んだら `true`。
    fn insert_time_with(
        &mut self,
        what: &str,
        f: impl FnOnce(&mut common::model::Song) -> Option<common::model::Ripple>,
    ) -> bool {
        let lanes = self.cur.selection.time.as_ref().map(|t| t.lanes.clone()).unwrap_or_default();
        let Some(common::model::Ripple::Insert { at, len }) = self.edit_song_rippling(f) else { return false };
        self.keep_camera_through(|app| app.set_time_selection(TimeSelection::new(at, at + len, lanes)));
        self.ui_ephemeral.status_message = format!("{what}: {len:.2} 拍");
        true
    }

    /// Duplicate Time (`Ctrl+Shift+D`): 範囲を直後に時間ごと複製する。複製した方が選ばれる
    /// (Live と同じ — 続けて押すと繰り返し複製できる)。
    pub(crate) fn duplicate_time(&mut self) {
        let Some((a, b)) = self.time_ops_range() else { return };
        self.insert_time_with("時間を複製", |song| song.duplicate_time_range(a, b));
    }

    /// Insert Silence (`Ctrl+I`): 範囲の先頭に範囲の長さぶんの空き時間を差し込む。
    pub(crate) fn insert_silence(&mut self) {
        let Some((a, b)) = self.time_ops_range() else { return };
        self.insert_time_with("無音を挿入", |song| song.insert_time(a, b - a));
    }

    /// Paste Time (`Ctrl+Shift+V`): clipboard の時間ごとの写しを範囲選択の先頭に差し込む。写し元と違う曲
    /// (`AppData::paste_source`) へは貼らない。
    pub(crate) fn paste_time(&mut self, copy: &common::model::TimeRangeCopy, source_project_id: u64) {
        let song = self.cur.song_doc.song();
        if source_project_id != song.project_id {
            self.ui_ephemeral.status_message = "時間は、コピーした曲の中にだけ貼れます (閉じて開き直した曲にも貼れません)".into();
            return;
        }
        let missing = song.missing_time_targets(copy);
        let Some((a, _)) = self.time_ops_range() else { return };
        if self.insert_time_with("時間を貼り付け", |song| song.paste_time_range(a, copy)) && missing > 0 {
            let note = format!(" (貼り先のトラックかレーンが無い {missing} 個は貼れませんでした)");
            self.ui_ephemeral.status_message.push_str(&note);
        }
    }

    /// 時間を動かした `ripple` に、範囲選択を付いていかせる — 選んでいたのは区間でなく、そこにあった中身。中身が丸ごと消えたら
    /// 選択も消える。選び直しではないので [`Self::set_time_selection`] は通さず、最後に触った面は変えない。
    pub(crate) fn ripple_time_selection(&mut self, ripple: common::model::Ripple) {
        let Some(sel) = self.song_time_selection() else { return };
        let Some(to) = ripple.span(sel.start_beat, sel.end_beat) else { return self.set_time_selection(None) };
        if let Some(sel) = &mut self.cur.selection.time {
            (sel.start_beat, sel.end_beat) = to;
        }
        self.prune_automation_selection();
    }
}
