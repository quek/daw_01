//! アレンジのクリップ / 範囲を掴んで動かしている間の走行状態
//! (press が作り、continuation が更新し、release が確定する)。
//!
//! `mod.rs` から切り出したのはファイル budget (不変条件 9) のため。中身は移動前と
//! 同じで、兄弟モジュールから読めるようフィールドに `pub(super)` を付けただけ。

use super::{
    AppData, ArrangementClipRef, ArrangementFrame, ArrangementTrack, AutomationClipKey, ClipDragKind, ClipKey, RangeDragSession,
    px_to_beat,
};
use crate::event_launcher::LauncherRow;
use crate::handler::launcher_carry::CarryInto;
use common::model::{TimeSelection, spans_overlap};
use common::snap::range_drag_moved;

#[derive(Clone, Copy, Debug)]
pub(super) struct ClipDragAnchor {
    pub(super) key: ClipKey,
    pub(super) start_beat: f64,
    pub(super) len_beats: f64,
    pub(super) track_index: usize,
    /// 端を引くときに伸ばせる範囲 ([`super::geometry::resize_within`])。Move では使わない。
    pub(super) room: (f64, f64),
}

/// 端を引くときに、止めるものが無い。
pub(super) const FREE_ROOM: (f64, f64) = (0.0, f64::INFINITY);

/// 範囲移動 (`ClipDragSession` の Move) で**一緒に動く automation クリップの断片**。
/// ゴースト専用 — commit は `move_time_range` / `copy_time_range` が範囲から自分で
/// 導く (`docs/plan_range_selection.md` §6)。 ここはその結果を先に描くための写し。
#[derive(Clone, Copy, Debug)]
pub(super) struct AutomationDragAnchor {
    pub(super) key: AutomationClipKey,
    /// 範囲で切った断片 (`shift_one_lane` が `split_at(a)` / `split_at(b)` して動かすもの)。
    pub(super) start_beat: f64,
    pub(super) len_beats: f64,
    /// `true` = トラック行の**追従** (`automation_follows_clips`) で動く断片。 追従は
    /// 「同じトラックへ置くとき」 だけ効くので、縦に動かしている間はゴーストを出さない。
    /// `false` = 範囲に**明示的に入っている lane 行**の断片 (縦移動でも横だけ動く)。
    pub(super) follow: bool,
}

#[derive(Clone, Debug)]
pub(super) struct ClipDragSession {
    pub(super) kind: ClipDragKind,
    pub(super) anchor_mouse: (f32, f32),
    /// drag 中の各 frame で更新される最終 pointer 位置。release frame の `pointer.pos` が
    /// winit の implementation によっては press 位置のままになる事があるため、release では
    /// `last_mouse` を delta 計算に使う (drag preview と一致する位置で確定する)。
    pub(super) last_mouse: (f32, f32),
    /// drag 中の最終 alt 状態。 drag overlay と release commit の **両方** がこれを真値とする
    /// (`pointer.modifiers.alt` を直接見ない)。 continuation frame で毎 frame update し、
    /// release frame では `allow_update = false` で skip することで release 直前の値を保持する。
    /// これにより OS event 順序 (ModifiersChanged が MouseInput(Released) より先に来るケース)
    /// に依存せず、 overlay と commit が必ず同一値で確定する。
    pub(super) last_alt: bool,
    /// M14 Phase 63e (#019): drag 中の最終 ctrl 状態。 `last_alt` と同じ仕組みで保持する
    /// (winit 0.30 の `ModifiersChanged` が `MouseInput(Released)` より先に届く race を回避)。
    /// release 時の Move は `RangeEvent::Move` の `mode` をこれで決める (`last_ctrl + !last_shift` →
    /// `CopyLinked`、 `last_ctrl + last_shift` → `CopyUnique`、 それ以外 → `Move`)。 ghost overlay も
    /// `last_ctrl` を読んで色 / badge glyph を切替えるため、 commit と overlay が必ず同一値で確定する。
    pub(super) last_ctrl: bool,
    /// M14 Phase 63e (#019): drag 中の最終 shift 状態。 `last_ctrl` と組み合わせて
    /// リンクコピー (ctrl のみ) と独立コピー (ctrl + shift) を識別する。
    /// 保持仕組みは `last_alt` / `last_ctrl` と同じ (continuation で update / release で skip)。
    pub(super) last_shift: bool,
    /// Move が動かす**時間範囲** (`docs/plan_range_selection.md` §6)。 press 時に確定する
    /// — いまの選択範囲がこのクリップに掛かっていればその範囲、掛かっていなければ
    /// 掴んだクリップの占有区間。 `anchors` はこの範囲でクリップを切った断片なので、
    /// ゴーストも確定後と同じ「範囲ぶんだけ」を描く。 Resize では使わない。
    pub(super) move_range: (f64, f64),
    /// `move_range` が **時間範囲の選択** 由来か (= 範囲を掴んで動かしている)。
    /// `false` なら掴んだクリップの占有区間そのもの。タブ間 D&D はこの区別で
    /// 「範囲で切った写し」と「クリップ丸ごと」を選ぶ (`docs/plan_project_tabs.md` §5.6)。
    pub(super) from_time_selection: bool,
    /// 先頭は掴んだクリップ (Resize のとき。スナップの基準)。
    pub(super) anchors: Vec<ClipDragAnchor>,
    /// Move が動かす範囲に掛かっている**トラック行** `(track_id, visible-idx)` 全部
    /// (クリップの有無を問わない)。 release の `track_map` はここから組む — anchor
    /// (= クリップ断片) から組むと、クリップの無い行が範囲から置き去りになり、
    /// automation だけの行では `track_map` が空で移動そのものが起きない。
    pub(super) track_rows: Vec<(u32, usize)>,
    /// 範囲と一緒に動く automation クリップの断片 (ゴースト用、Move のみ)。
    pub(super) automation_anchors: Vec<AutomationDragAnchor>,
    /// 掴んだクリップ (一緒に動くものの行き先は、これが指した行へ行くことから決まる)。範囲の移動は automation クリップの名前帯
    /// からも始まり、その短 click はそのクリップを選ぶ。
    pub(super) grabbed: ArrangementClipRef,
    /// グループの行の帯を掴んだなら、そのグループ。子はそれぞれの行のまま、拍だけが動く。
    pub(super) group: Option<u32>,
    /// 範囲に入っている、畳まれて見えないトラックと、その断片 (`track_index` は使わない)。行が無いので縦には運べず、横だけの
    /// ドラッグのときに一緒に動く。端を引くときは、選んでいる見えないクリップ。
    pub(super) hidden_tracks: Vec<u32>,
    pub(super) hidden: Vec<ClipDragAnchor>,
}

impl ClipDragSession {
    /// 面の外 (セル / 別のタブ / OS のファイルドラッグ) へ運ぶ断片。見えない子は、グループの行の帯を掴んだときだけ付いて行く
    /// (ほかの行は、掴んだ行から数えた位置へ運ぶので、行の無いものは行き先が決まらない)。
    pub(super) fn carried(&self) -> impl Iterator<Item = &ClipDragAnchor> {
        self.anchors.iter().chain(self.hidden.iter().filter(|_| self.group.is_some()))
    }

    /// 時間範囲を掴んで動かしているなら、その範囲 (`docs/plan_project_tabs.md` §5.6)。
    /// クリップ本体を掴んだだけなら `None` (= 掴んだクリップを丸ごと運ぶ)。
    pub(super) fn range_move(&self) -> Option<(f64, f64)> {
        self.from_time_selection.then_some(self.move_range)
    }

    /// 掴んだクリップが居るトラック (レーンのクリップなら、その持ち主)。
    pub(super) fn grabbed_track(&self) -> u32 {
        match self.grabbed {
            ArrangementClipRef::Track(k) => k.track_id,
            ArrangementClipRef::Lane(k) => k.track,
        }
    }

    /// Move を `(拍, 行)` だけ動かすとき、動かないものを外す。ゴーストと確定が同じこれを通る。
    ///
    /// 置けない行 (マスター・グループ) に当たる行と、残る行のクリップに重なる行は、レーンごと元の所に残る。掴んだクリップの
    /// トラックが残るなら、全体を動かさない。最後の行の先は新しいトラックになるので置ける。
    pub(super) fn keep_landing(&mut self, app: &AppData, visible: &[ArrangementTrack], (beats, rows): (f64, i32)) {
        if rows == 0 || !matches!(self.kind, ClipDragKind::Move) {
            return;
        }
        let from = LauncherRow::Track(self.grabbed_track());
        let dest = |idx: usize| {
            let to = usize::try_from(i64::try_from(idx).ok()? + i64::from(rows)).ok()?;
            let takes = |t: &ArrangementTrack| app.can_carry(from, LauncherRow::Track(t.id), CarryInto::Arranger);
            visible.get(to).is_none_or(takes).then_some(to)
        };
        let mut moves: Vec<(usize, usize)> = self.track_rows.iter().filter_map(|(_, i)| Some((*i, dest(*i)?))).collect();
        let on_row = |i: usize| self.anchors.iter().filter(move |a| a.track_index == i);
        loop {
            let stays = |i: usize| moves.iter().all(|(from, _)| *from != i);
            let hits = |a: &ClipDragAnchor, b: &ClipDragAnchor| {
                let start = a.start_beat + beats;
                spans_overlap((start, start + a.len_beats), (b.start_beat, b.start_beat + b.len_beats))
            };
            let blocked = |(from, to): &(usize, usize)| stays(*to) && on_row(*from).any(|a| on_row(*to).any(|b| hits(a, b)));
            let next: Vec<_> = moves.iter().filter(|m| !blocked(m)).copied().collect();
            if next.len() == moves.len() {
                break;
            }
            moves = next;
        }
        let (go, stay): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.track_rows).into_iter().partition(|(_, i)| moves.iter().any(|(from, _)| from == i));
        self.track_rows = go;
        let stays = |id: u32| stay.iter().any(|(row, _)| *row == id);
        if stays(self.grabbed_track()) {
            self.anchors.clear();
            self.automation_anchors.clear();
        }
        self.anchors.retain(|a| !stays(a.key.track_id));
        self.automation_anchors.retain(|a| !stays(a.key.track));
    }
}

impl RangeDragSession {
    /// いま離したときの範囲 (ドラッグ中の帯と確定が同じこれを通る)。「掴んだ拍 〜 いまの拍」 × 「掴んだ y 〜 いまの y が横切った行」。
    ///
    /// 行はトラック行とオートメーションレーン行の両方で、**実際に横切った行だけ**が入る (追従設定は編集にだけ効き、範囲の見た目は
    /// 変えない)。グループの行だけは、中のトラックも入る ([`common::model::Song::with_group_contents`])。端の吸着は
    /// [`common::snap::SnapConfig::snap_range`] で、drag 中の Alt が真値
    /// (`last_alt`、離す = 有効 / 押す = 無効)。
    pub(super) fn selection(&self, app: &AppData, f: &ArrangementFrame<'_>) -> TimeSelection {
        let (x, zoom) = (self.last_mouse.0, f.zoom_x_px_per_beat);
        let beat = px_to_beat(x, f.lanes.x, f.lanes.w, f.view);
        let moved = range_drag_moved((beat - self.anchor_beat, zoom), self.last_mouse.1 - self.anchor_y);
        let (start, end) = f.view.snap.snap_range(self.anchor_beat, beat.max(0.0), moved, self.last_alt, zoom);
        let (y0, y1) = (self.anchor_y.min(self.last_mouse.1), self.anchor_y.max(self.last_mouse.1));
        let crossed = f.rows.iter().filter(|row| {
            let top = f.lanes.y - f.view.track_top + row.content_top;
            top + row.height > y0 && top < y1
        });
        TimeSelection {
            start_beat: start.max(0.0),
            end_beat: end.max(0.0),
            lanes: app.cur.song_doc.song().with_group_contents(crossed.map(|row| row.key.lane_ref()).collect()),
        }
    }
}
