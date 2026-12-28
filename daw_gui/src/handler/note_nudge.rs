//! handler::note_nudge — r.md #67: カーソルキーによるノート編集 (移動 / 伸縮 / 音程) と、
//! ナッジ後の追従スクロール (試聴は `handler/note_audition.rs`)。
//!
//! `handler/notes.rs` から切り出した `impl AppData` メソッド群 (挙動は元と同一、不変条件 9 の
//! サイズ budget)。
use crate::state::*;
use crate::app_types::*;
use crate::event::*;
use crate::note_ops::{NoteLookup, NoteRef};
use std::collections::HashMap;
use std::collections::hash_map::Entry;

use common::model::{ContentId, MIN_NOTE_LEN_BEATS, NoteSource, NoteStop, NoteWant};

impl AppData {
    /// カーソルキー 1 押しが動かす拍数。
    ///
    /// - `Grid`: ピアノロールの現在のスナップ 1 つ分。 スナップ OFF / `Off` のときは
    ///   「グリッド」 が定義できないので `Fine` に倒す (Ableton Live / Bitwig と同じ)。
    /// - `Bar`: 1 小節 (`time_sig.0 * 4 / time_sig.1` 拍)。
    /// - `Fine`: グリッド 1 つの 1/16。 スナップ設定が `Off` でも 1/16 音符基準で決まる
    ///   (= 何も設定していなくても常に微調整できる)。
    ///
    /// 戻り値は必ず正の有限値。
    #[must_use]
    pub fn nudge_beat_unit(&self, step: NudgeStep) -> f64 {
        let cfg = crate::view::snap::piano_roll_snap_config(self);
        let zoom = self.pianoroll_zoom_x();
        // スナップ OFF でも「選ばれている分割」 は決まっている (`SnapConfig::grid_unit`)。
        let selected_unit = cfg
            .grid_unit(zoom)
            .filter(|u| u.is_finite() && *u > 0.0)
            // `SnapMode::Off` は `beat_unit` が None。 1/16 音符 (= ピアノロール既定) を基準に。
            .unwrap_or(0.25);
        match step {
            NudgeStep::Bar => common::note_value::beats_per_bar(self.cur.song_doc.song().time_sig),
            NudgeStep::Grid if cfg.is_active(false) => selected_unit,
            // Alt (Fine) と「スナップ OFF での Grid」 は同じ微移動量。
            NudgeStep::Grid | NudgeStep::Fine => selected_unit / 16.0,
        }
    }

    /// 選択ノートのうち **いま編集できるもの**。同じノートが複数のクリップに出ているときは 1 つにまとめ、鳴っている側、
    /// その中では対象クリップの側を残す (ドラッグは掴んだ側を残す、`widgets::piano_roll::note_drag`)。
    ///
    /// ロック中クリップのノートは除外する。 **除外を delta 決定の前に
    /// やる** のが要点で、 ロック中の音が端に居るせいで選択全体が動かない、 を防ぐ。
    fn editable_selected_notes(&self) -> Vec<NoteRef<'_>> {
        let shown = self.shown_pianoroll_clips();
        let target = self.pianoroll_target_in(&shown);
        let homes = self.note_homes(&shown);
        let mut lookup = NoteLookup::new(self.cur.song_doc.song());
        let mut seen: HashMap<(ContentId, u32), usize> = HashMap::new();
        let mut out: Vec<NoteRef<'_>> = Vec::new();
        let rank = |n: &NoteRef<'_>| (!n.is_hidden(), Some(n.key.clip) == target);
        for n in self.selected_notes().filter(|n| !self.is_pianoroll_clip_locked_in(&shown, n.key.clip)) {
            let Some(n) = lookup.get(homes.of(&n)) else { continue };
            match seen.entry((n.clip.content_id, n.note.id)) {
                Entry::Vacant(e) => {
                    e.insert(out.len());
                    out.push(n);
                }
                Entry::Occupied(e) if rank(&n) > rank(&out[*e.get()]) => out[*e.get()] = n,
                Entry::Occupied(_) => {}
            }
        }
        out
    }

    /// ←/→: 選択ノートを時間軸に移動する。ドラッグと同じく、空きへ出ればクリップが小節単位で伸び、置けない所の手前で
    /// 全体が止まる ([`common::model::NoteRoom::settle`])。
    pub(crate) fn nudge_selected_notes_time(&mut self, step: NudgeStep, steps: i32) {
        if steps == 0 {
            return;
        }
        let movable = self.editable_selected_notes();
        if movable.is_empty() {
            return;
        }
        let raw = self.nudge_beat_unit(step) * f64::from(steps);
        // 1 小節の途中で止まるときは、格子 1 つ分の刻みで止まる。
        let unit = raw.abs().min(self.nudge_beat_unit(NudgeStep::Grid));
        let room = self.cur.song_doc.song().note_room(movable.iter().map(|n| n.key.clip));
        let starts = movable.iter().map(|n| (n.key.clip, n.origin + n.note.start_beat));
        let delta = room.settle(starts, raw, NoteStop { phase: 0.0, unit: Some(unit) });
        if common::model::same_beat(delta, 0.0) {
            return; // 端で止まっている (spurious な undo step を積まない)
        }
        let entries: Vec<(NoteKey, f64, u8)> = movable
            .iter()
            .map(|n| (n.key, n.origin + n.note.start_beat + delta, n.note.pitch))
            .collect();
        // 連続したカーソル操作は 1 undo step に畳む (押しっぱなしで 100 step は誤り)。
        self.cur.song_doc.use_stream_scope(StreamGesture::NoteNudgeMove);
        self.place_notes(&NotePlacement::moving(entries));
        self.follow_nudged_notes();
    }

    /// Ctrl+←/→: 選択ノートの長さを伸縮する。
    ///
    /// 位置と同じく **集合クランプ**。 1 音ずつ下限で止めると相対的な長さの比が壊れ、
    /// 逆キーを押しても元に戻らない (可逆でなくなる)。
    pub(crate) fn nudge_selected_notes_length(&mut self, step: NudgeStep, steps: i32) {
        if steps == 0 {
            return;
        }
        let movable = self.editable_selected_notes();
        if movable.is_empty() {
            return;
        }
        let raw = self.nudge_beat_unit(step) * f64::from(steps);
        let lens = movable.iter().map(|n| n.note.duration_beats);
        let delta = raw.max(-crate::widgets::piano_roll::shared_slack(lens, MIN_NOTE_LEN_BEATS));
        if common::model::same_beat(delta, 0.0) {
            return;
        }
        // アンカー (最後の 1 音) を主役にする。
        let wants = movable.iter().rev().map(|n| NoteWant {
            source: NoteSource::Move(n.key),
            start: n.origin + n.note.start_beat,
            len: Some(n.note.duration_beats + delta),
            pitch: n.note.pitch,
        });
        let placement = NotePlacement { kind: PlaceKind::Resize, wants: wants.collect(), alt: false };
        self.cur.song_doc.use_stream_scope(StreamGesture::NoteNudgeLength);
        self.place_notes(&placement);
        self.follow_nudged_notes();
    }

    /// ↑/↓ (`octave = false`) / Shift+↑/↓ (`octave = true`): 選択ノートの音程を変える。
    ///
    /// **スケールが効いているときは半音ではなくスケール音 1 つ単位**で動く:
    /// - Fold 表示中は行そのものが in-scale 音なので、 半音で動かすと画面の 1 行と一致しない。
    /// - Snap on Draw 中は書き込み口 ([`AppData::plan_on_roll`]) が pitch を in-scale に吸着するので、
    ///   半音で動かすと吸着で押し戻されて **キーが効かない** ように見える。
    ///
    /// オクターブは Fold / Snap on Draw 中は「そのスケールの音数」 ぶんの degree
    /// (7 音音階なら 7 degree = 12 半音)。
    pub(crate) fn nudge_selected_notes_pitch(&mut self, octave: bool, steps: i32) {
        if steps == 0 {
            return;
        }
        let movable = self.editable_selected_notes();
        if movable.is_empty() {
            return;
        }
        let scale = self.pianoroll_scale();
        // 「スケール音 1 つ単位で動かすか」。 Fold は表示がそうなっているから、
        // Snap on Draw は書き戻しで吸着されるから (どちらも半音移動が破綻する)。
        let degree_scale = scale.filter(|sc| {
            matches!(sc.mode, crate::widgets::piano_roll::PianoRollScaleMode::Fold)
                || self.cur.view.snap_on_draw
        });
        let per_step = match (octave, degree_scale) {
            // スケールの 1 オクターブ = そのスケールの音数ぶんの degree。
            (true, Some(sc)) => i32::try_from(sc.in_scale_mask.count_ones()).unwrap_or(12).max(1),
            (true, None) => 12,
            (false, _) => 1,
        };
        let raw = steps.saturating_mul(per_step);
        let delta = crate::widgets::piano_roll::clamp_shared_pitch_delta(
            movable.iter().map(|n| n.note.pitch),
            raw,
            degree_scale,
        );
        if delta == 0 {
            return;
        }
        let entries: Vec<(NoteKey, f64, u8)> = movable
            .iter()
            .map(|n| {
                let pitch = n.note.pitch;
                let next = match degree_scale {
                    Some(sc) => sc.scale_degree_to_pitch(sc.pitch_to_scale_degree(pitch) + delta),
                    None => u8::try_from((i32::from(pitch) + delta).clamp(0, 127)).unwrap_or(pitch),
                };
                (n.key, n.origin + n.note.start_beat, next)
            })
            .collect();
        self.cur.song_doc.use_stream_scope(StreamGesture::NoteNudgeMove);
        let moved: Vec<NoteKey> = entries.iter().map(|&(key, ..)| key).collect();
        self.place_notes(&NotePlacement::moving(entries));
        self.follow_nudged_notes();
        self.audition_nudged_notes(&moved);
    }

    /// 動かした選択が画面外へ出たらピアノロールをスクロールして追う。
    ///
    /// 表示範囲の広さは view しか知らない (grid の px サイズ ÷ zoom) ので、widget が毎フレーム
    /// mirror している `pianoroll_viewport` を読む。まだ 1 度も描かれていないとき (= 値なし)
    /// は追従しない (見えていない物を追う必要がない)。
    ///
    /// 追従の基準は **アンカー** (最後に選んだ 1 音)。 選択集合全体を入れようとすると
    /// 広い選択ではズームを変えるしかなくなり、 意図しない表示倍率変更になる。
    fn follow_nudged_notes(&mut self) {
        let Some((visible_beats, visible_pitches)) = self.cur.peph.pianoroll_viewport else {
            return;
        };
        let Some(anchor) = self.anchor_selected_note() else {
            return;
        };
        let pitch = anchor.note.pitch;
        // widget が note を描く位置は song-absolute (= content-local + content 原点)。
        let song_start = anchor.origin + anchor.note.start_beat;
        let song_end = song_start + anchor.note.duration_beats;
        let shown = self.shown_pianoroll_clips();
        let (scroll_origin, floor) = (self.pianoroll_origin_in(&shown), self.pianoroll_scroll_floor_in(&shown));
        let rows = f64::from(visible_pitches).floor().max(1.0);
        let Some(view) = self.piano_roll_view_entry_in(&shown) else {
            return;
        };
        #[allow(clippy::cast_possible_truncation)]
        {
            let left = f64::from(view.scroll_beat) + scroll_origin;
            let right = left + visible_beats;
            if song_start < left {
                view.scroll_beat = (song_start.max(floor) - scroll_origin) as f32;
            } else if song_end > right {
                view.scroll_beat = ((song_end - visible_beats).max(floor) - scroll_origin) as f32;
            }
            // 可視 MIDI pitch 範囲は Fold / linear どちらも `[pitch_top - pitch_visible, pitch_top]`
            // (Fold は同じ範囲を in-scale 行だけで並べ直すだけ、`RowGeometry::compute`)。
            let top = i32::from(view.top_pitch);
            let bottom = top - rows as i32 + 1;
            let p = i32::from(pitch);
            if p > top {
                view.top_pitch = u8::try_from(p.clamp(0, 127)).unwrap_or(view.top_pitch);
            } else if p < bottom {
                let next = p + rows as i32 - 1;
                view.top_pitch = u8::try_from(next.clamp(0, 127)).unwrap_or(view.top_pitch);
            }
        }
    }
}
