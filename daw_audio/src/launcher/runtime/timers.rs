//! 行の出来事の時計: ワンショットの終端・フォローアクションの発火・Repeat の撃ち直し。

use super::*;

/// 行が拍 `at` に新しい供給元へ入った直後のタイマーを張り直す。
///
/// セルの途中から入ると (位相付き / Legato)、起点 `launch_beat` は過去にある。フォローアクションは過ぎた周期ではなく、`at` より
/// 後の最初の周期から (過去へ張ると、入ったそばから次へ移る)。
///
/// **張る契機は「行が新しい供給元へ入った」1 つだけ**なので、`follow_at` /
/// `end_at` / `follow_clip_id` をここでまとめて所有する。逆に「鳴り終わった」
/// (ワンショットの終端) はここを通さない — `end_at` だけを畳んで、フォローの
/// 予定は残すのが正しい (`apply_event` の `OneShotEnd`)。
pub(super) fn arm_timers(row: &mut RowRuntime, cells: &RowCells<'_>, at: f64) {
    row.follow_clip_id = 0;
    row.follow_at = f64::INFINITY;
    row.armed_follow = FollowAction::default();
    row.end_at = one_shot_end(row.phase);
    let RowPhase::Cell { clip_id, launch_beat, loop_len, .. } = row.phase else {
        return;
    };
    let Some(c) = cells.find_by_clip(clip_id) else {
        return;
    };
    row.armed_follow = c.follow.clone();
    if let Some(due) = follow::next_due_beat(&c.follow, launch_beat, loop_len, just_after(at)) {
        row.follow_clip_id = clip_id;
        row.follow_at = due;
    }
}

/// 走行中にセルのフォローアクションの設定が変わった行を張り直す (`resync_cells` から)。
/// 起点 `launch_beat` から周期を刻んで `now` 以降で最初の発火へ (過去へ張ると暴発する)。
pub(super) fn rearm_follow(row: &mut RowRuntime, cell: &CellRef, now: f64) {
    row.armed_follow = cell.follow.clone();
    row.follow_clip_id = 0;
    row.follow_at = f64::INFINITY;
    let RowPhase::Cell { clip_id, launch_beat, loop_len, .. } = row.phase else {
        return;
    };
    if let Some(at) = follow::next_due_beat(&cell.follow, launch_beat, loop_len, now) {
        row.follow_clip_id = clip_id;
        row.follow_at = at;
    }
}

/// `at` を過ぎた所。`at` ちょうどに当たる周期を「もう過ぎた」と数えるための `now` ([`follow::next_due_beat`])。
#[must_use]
pub(super) fn just_after(at: f64) -> f64 {
    at + 1e-6
}

/// ワンショットが鳴り終わる song 拍 (`INFINITY` = ループする / 鳴っていない)。
#[must_use]
pub(super) fn one_shot_end(phase: RowPhase) -> f64 {
    match phase {
        RowPhase::Cell { launch_beat, loop_len, looping: false, .. } if is_positive(loop_len) => {
            launch_beat + loop_len
        }
        _ => f64::INFINITY,
    }
}

/// [`LaunchMode::Repeat`] の自動再予約。
///
/// 周期は **量子化の粒度** ([`LaunchMode::Repeat`] の doc が SSoT: 「押している間、
/// 量子化の周期で撃ち直し続ける」)。セル長で撃ち直すと、既定の `looping: true` の
/// セルではもともとセル長で折り返しているので Repeat が Trigger と区別できない。
/// 量子化なし (`Off`) のときだけセル長へ倒す — 格子が無いと周期が決まらないため。
pub(super) fn repeat_queue(
    target: QueueTarget,
    at: f64,
    cell: &CellRef,
    global_q: LaunchQuantize,
    time_sig: (u8, u8),
) -> Option<Queued> {
    let next = match quantize::resolve(cell.quantize, global_q, time_sig) {
        // `at` は既にその格子の上に居るので、そのまま解くと `at` 自身が返って
        // 同じ拍へ無限に再予約する。半周期ずらして「次の格子点」を取る。
        Some(q) => quantize::next_boundary(at + q * 0.5, q),
        None if is_positive(cell.length_beats) => at + cell.length_beats,
        None => return None,
    };
    (next > at).then_some(Queued {
        target,
        at_beat: next,
        legato: false,
        from_repeat: true,
        start_phase: 0.0,
    })
}
