//! caller (`arrangement_view.rs`) が context menu / overlay の anchor に使う rect 群を
//! `ArrangementResponse` に積む。 積む順序は **描画順 (上から下、 左から右)** で、
//! caller はこの順序に依存している (`ArrangementResponse::clip_rects` の doc 参照)。
//!
//! 右クリックメニューや数値入力欄を出すのは caller の仕事で、ここは「どこに出すか」だけを毎フレーム返す
//! (メニューを開いた後のフレームでも、アンカーが要るため)。

use super::*;

/// caller が **当たり判定 / メニューのアンカー**に使う rect を、それが乗っている面で
/// クリップする。面から出た部分が残ると `w <= 1.0` で捨てる。
///
/// **描画は scissor で切られるのに返す rect は切られない、を作らないための 1 本。**
/// r.md #87 でヘッダとレーンの間にランチャー帯が挟まったので、ビューの左外へ伸びた
/// クリップ / 点の rect は**帯やヘッダの上まで届く** — そこを右クリックすると、見えて
/// いないアレンジのクリップのメニューが、帯のセルのメニューと同時に開く
/// (`take_secondary_click_in_rect` は consume しない)。
///
/// **レイアウトのミラー (`automation_lane_rects` / `response.rows`) には使わない** —
/// あれは「行が実際にどこにあるか」を返す値で、切ると縦ズームの写像が狂う。
#[must_use]
fn hit_rect(r: Rect, surface: Rect) -> Option<Rect> {
    let hit = r.intersect(surface);
    (hit.w > 1.0 && hit.h > 1.0).then_some(hit)
}

pub(super) fn collect(
    f: &ArrangementFrame<'_>,
    live: &LiveSessions,
    response: &mut ArrangementResponse,
) {
    push_clip_rects(f, response);
    push_lane_headers(f, response);
    push_point_drag_live(f, live, response);
    push_editing_point(f, response);
    push_automation_clip_and_lane_rects(f, response);
    // M14 Phase 63n-3 (#028): drag 中の automation clip kind を response に反映 (cursor /
    // status indicator 用)。 既存 `dragging` (MIDI clip 用) と直交。
    // **rect 収集の後、 このフェーズの最後の文**という位置を動かさないこと
    // (`response` への書き込み順を旧実装と 1:1 に保つ)。
    response.dragging_automation_clip = live.automation_clip_drag.as_ref().map(|acd| acd.kind);
}

/// M14 Phase 63f (#020): clip_rects を visible-tracks 順 (= 描画順) で積む。
/// draw_clips と同じ culling: row が lanes 外 / clip が view beat 範囲外なら除外。
/// 部分的に見えている clip は **lanes で切った可視部分**を返す ([`hit_rect`]) —
/// full rect のままだと、ビューの左外へ伸びたクリップの当たり判定がランチャー帯や
/// トラックヘッダの上まで届く。caller の `context_menu_for` は可視部分をアンカーに
/// すれば十分で、はみ出しは `popup_rect_clamped_at` が吸収する。
fn push_clip_rects(f: &ArrangementFrame<'_>, response: &mut ArrangementResponse) {
    let view_end = f.view.start_beat + f.view.len_beats;
    for (i, t) in f.visible_tracks.iter().enumerate() {
        let row_top = f.tops[i];
        let row_h = effective_track_row_h(t, f.view.track_row_h);
        if row_top + row_h < f.lanes.y || row_top > f.lanes.y + f.lanes.h {
            continue;
        }
        for c in &t.clips {
            let end = c.start_beat + c.len_beats;
            if end < f.view.start_beat || c.start_beat > view_end {
                continue;
            }
            let r = clip_to_rect(row_top, row_h, c, f.view, f.lanes);
            let Some(hit) = hit_rect(r, f.lanes) else {
                continue;
            };
            response.clip_rects.push((ClipKey { track_id: t.id, clip_id: c.id }, hit));
        }
    }
}

/// 開いているレーンの見出しと、見出しの中の既定値の欄。
fn push_lane_headers(f: &ArrangementFrame<'_>, response: &mut ArrangementResponse) {
    for body in LaneLayout::of(f).on_screen() {
        // 見出し全体 (右クリックメニュー用) は当たり判定なので pane で切る。
        if let Some(hit) = hit_rect(body.header, f.header_pane) {
            response.automation_lane_header_rects.push((body.key(), hit));
        }
        // 欄の矩形は切らない: caller が数値入力欄をここに描くので、切ると欄そのものが潰れる。
        if let Some(field) = automation_lane_header_layout(body.header, f.style).and_then(|l| l.default_field_rect) {
            response.automation_lane_default_rects.push((body.key(), field));
        }
    }
}

/// ドラッグ中の点の、いまの値と画面の位置 (caller がカーソルの近くに値を出す)。まだクリックのうちと、離したフレームでは
/// 出さない。
fn push_point_drag_live(f: &ArrangementFrame<'_>, live: &LiveSessions, response: &mut ArrangementResponse) {
    if f.pointer.primary_just_released {
        return;
    }
    let Some(pd) = live.point_drag else { return };
    let moves = lane_line::point_moves(f, &pd);
    let Some(m) = moves.iter().find(|m| m.key == pd.point) else { return };
    let Some((body, clip)) = LaneLayout::of(f).clip(pd.point.clip) else { return };
    let plot = body.plot(clip);
    let cursor = (plot.x(m.time_beat), plot.y(m.value));
    response.automation_point_drag = Some(AutomationPointDragInfo { key: pd.point, value: m.value, cursor });
}

/// 値を数値で入力している点の矩形 (caller が入力欄を出す所)。画面の外なら出さない。
fn push_editing_point(f: &ArrangementFrame<'_>, response: &mut ArrangementResponse) {
    let Some(key) = f.editing_point else { return };
    let Some((body, clip)) = LaneLayout::of(f).clip(key.clip) else { return };
    let Some(p) = clip.shown_points().find(|p| p.id == key.point) else { return };
    let (x, y) = body.plot(clip).at(p);
    let r = f.style.automation_point_radius_px.max(2.0);
    response.editing_point_rect = hit_rect(Rect { x: x - r, y: y - r, w: r * 2.0, h: r * 2.0 }, f.lanes);
}

/// レーンの本体と、見えているオートメーションクリップの矩形。
fn push_automation_clip_and_lane_rects(f: &ArrangementFrame<'_>, response: &mut ArrangementResponse) {
    for body in LaneLayout::of(f).on_screen() {
        // daw_01 #086: Z 縦ズームがレイアウトを複製せずにレーンの実 y を引けるように、切らずに返す。
        response.automation_lane_rects.push((body.key(), body.rect));
        for clip in body.clips() {
            // clip_rects と同じ理由で lanes で切る (右クリックメニューのアンカー)。
            if let Some(hit) = hit_rect(body.clip_rect(clip), f.lanes) {
                response.automation_clip_rects.push((body.clip_key(clip), hit));
            }
        }
    }
}
