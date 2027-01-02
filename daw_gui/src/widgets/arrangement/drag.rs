//! drag 継続フェーズ: 生きている session の `last_*` 更新 → 端オートスクロール →
//! per-frame の live 値発火。 **この 3 つの順序は現行と同一に保つ** (端スクロールが
//! anchor を逆補正した結果を per-frame 発火が読む)。

use super::*;
use crate::widgets::release_rewind::{RewindAxes, accept_release_pos};

pub(super) fn advance(app: &AppData, ui: &mut Ui<'_, AppData>, f: &ArrangementFrame<'_>) {
    update_sessions(ui, f);
    edge_autoscroll(app, ui, f);
    emit_lane_height(ui, f);
    emit_row_height(ui, f);
    emit_header_w(ui, f);
    follow_ruler(ui, f);
    header_fader::advance(ui, f);
}

/// 音量フェーダー ([`header_fader::advance`]) ・ルーラー ([`follow_ruler`]) 以外の 11 個の session の `last_mouse` / `last_alt` / `last_ctrl` / `last_shift` を更新する。
///
/// drag 中なら continuation frame で `last_mouse` / `last_alt` (および各 drag の last_*) を
/// update。 **release frame の `last_alt` は update しない** — 同 frame に
/// ModifiersChanged(alt=false) が先行する現象 (alt が一瞬 false に化ける) を回避するため、
/// release 直前 frame の値を保持する。 **release frame の `last_mouse` は pointer.pos が
/// anchor と異なる場合のみ update** — winit は release frame で `pointer.pos` を press 位置
/// に戻すことがあり、 そのまま上書きすると delta = 0 で commit not pushed (drag が「元に戻る」
/// ように見える)。 その判定 (`accept_release_pos`) の **軸は対象ごとに 4 通りに割れている**
/// ので、 `RewindAxes` で受ける。 規則自体は 1 つも変えていない。
///
/// `ui.widget_state(f.wid)` を 1 度だけ取り、 その `&mut ArrangementState` で 11 個を順に
/// 処理する。 **`push_edit` をこのブロック内で呼ばない** (borrow が閉じていない)。
#[allow(clippy::too_many_lines)]
fn update_sessions(ui: &mut Ui<'_, AppData>, f: &ArrangementFrame<'_>) {
    let Some((px, py)) = f.pointer.pos else { return };
    let alt_now = f.pointer.modifiers.alt;
    let ctrl_now = f.pointer.modifiers.ctrl;
    let shift_now = f.pointer.modifiers.shift;
    let is_release = f.pointer.primary_just_released;
    let state: &mut ArrangementState = ui.widget_state(f.wid);
    if let Some(ref mut nd) = state.clip_drag {
        if accept_release_pos(
            is_release,
            RewindAxes::BothExact { cur: (px, py), anchor: nd.anchor_mouse },
        ) {
            nd.last_mouse = (px, py);
        }
        if !is_release {
            nd.last_alt = alt_now;
            // M14 Phase 63e (#019): ctrl / shift も同じ仕組みで update。 release frame は
            // ModifiersChanged が MouseInput より先に届いて false 化するリスクがあるので skip。
            nd.last_ctrl = ctrl_now;
            nd.last_shift = shift_now;
        }
    }
    // 時間範囲のドラッグ: last_mouse は常に、 alt (= 範囲のスナップ on/off) は
    // continuation でだけ更新する (release frame の生読みは modifier race で化ける)。
    if let Some(ref mut rd) = state.range_drag {
        if accept_release_pos(
            is_release,
            RewindAxes::BothExact { cur: (px, py), anchor: (rd.last_mouse.0, rd.last_mouse.1) },
        ) {
            rd.last_mouse = (px, py);
        }
        if !is_release {
            rd.last_alt = alt_now;
        }
    }
    // M14 Phase 127 (daw_01 #105): section drag continuation。 clip_drag と同じく continuation で
    // last_mouse / last_alt / last_ctrl を update、 release frame は巻き戻し検知時のみ update。
    if let Some(ref mut sd) = state.section_drag {
        if accept_release_pos(is_release, RewindAxes::X { cur: px, anchor: sd.anchor_mouse.0 }) {
            sd.last_mouse = (px, py);
        }
        if !is_release {
            sd.last_alt = alt_now;
            sd.last_ctrl = ctrl_now;
            sd.last_shift = shift_now;
        }
    }
    if let Some(ref mut tr) = state.track_reorder {
        // continuation は常に update。 release 時は winit 巻き戻し検知のため
        // anchor と differ する場合のみ update (clip_drag と同 pattern)。
        // M14 Phase 101 (daw_01 #072): y / x を独立に判定して update (片軸だけ巻き戻る
        // ケースでも他軸の真値を保持)。
        if accept_release_pos(is_release, RewindAxes::Y { cur: py, anchor: tr.anchor_mouse_y }) {
            tr.last_mouse_y = py;
        }
        if accept_release_pos(is_release, RewindAxes::X { cur: px, anchor: tr.anchor_mouse_x }) {
            tr.last_mouse_x = px;
        }
    }
    if let Some(fade) = state.fade_drag.as_mut() {
        fade.follow((px, py), is_release);
    }
    if let Some(pd) = state.automation_point_drag.as_mut() {
        pd.follow((px, py), alt_now, is_release);
    }
    // M14 Phase 63n-5 (#030): automation_lane_resize_drag continuation で last_mouse_y を update
    // (release frame は release block で処理 = **巻き戻し判定なし**)。
    if let Some(ref mut rd) = state.automation_lane_resize_drag
        && !is_release
    {
        rd.last_mouse_y = py;
    }
    // M14 Phase 63n-6 (#031): track_row_resize_drag continuation で last_mouse_y を update
    // (lane_resize_drag と同 pattern、 release frame は per-frame 内で final 済 + take 廃棄)。
    if let Some(ref mut rd) = state.track_row_resize_drag
        && !is_release
    {
        rd.last_mouse_y = py;
    }
    // M14 Phase 117 (daw_01 #091): header_resize_drag continuation で last_mouse_x を update
    // (track_row_resize_drag の横軸版、 release frame は per-frame 内で final 済 + take 廃棄)。
    if let Some(ref mut hd) = state.header_resize_drag
        && !is_release
    {
        hd.last_mouse_x = px;
    }
    // M14 Phase 63n-3 (#028): automation_clip_drag continuation で last_mouse +
    // last_alt / last_ctrl / last_shift を update (`ClipDragSession` と同 pattern)。
    // release frame の `last_mouse` は pointer.pos != anchor のときのみ update、 modifier は
    // release では保持 (ModifiersChanged が MouseInput より先に届く race を回避)。
    if let Some(ref mut acd) = state.automation_clip_drag {
        if accept_release_pos(
            is_release,
            RewindAxes::BothExact { cur: (px, py), anchor: acd.anchor_mouse },
        ) {
            acd.last_mouse = (px, py);
        }
        if !is_release {
            acd.last_alt = alt_now;
            acd.last_ctrl = ctrl_now;
            acd.last_shift = shift_now;
        }
    }
    // r.md #73: 形はここで作り直す (離す前の見た目も、離したときの確定もこれ)。
    if let Some(segment) = state.automation_segment_bend.as_mut() {
        segment.bend.follow(py, is_release);
    }
}

/// ドラッグ端オートスクロール。
///
/// drag 中、pointer が lanes の外へ出るか端に少しとどまったら view を自動スクロールし、掴んでいる対象が
/// カーソルに追従し続ける (実 DAW 標準)。横 (beat) と縦 (track_top) の両軸。relative-delta で
/// 位置を決める session (clip / section / automation point/clip / 時間範囲) は実
/// スクロール px ぶん anchor を逆方向に shift して追従させる (= content space delta)。track 並べ
/// 替え (live 行 top 再解決) と ruler の loop/playhead (絶対 px→beat 再解決) は anchor shift 不要。
///
/// `state.edge_scroll_press` を書くのはここだけ (コードの帯の端スクロールも読む)。
fn edge_autoscroll(app: &AppData, ui: &mut Ui<'_, AppData>, f: &ArrangementFrame<'_>) {
    let pointer = f.pointer;
    if !pointer.primary_pressed || pointer.primary_just_released {
        return;
    }
    // `docs/plan_project_tabs.md` §5.6: **別のタブから運んできている** ドラッグ。
    // press は元のタブで起きていて、このタブには session も press 位置も無いので、
    // 下の移動量ゲート / session 判定では永久に動かない。payload が生きている間は
    // クリップの Move と同じ両軸で端スクロールさせる (anchor 補正は不要 — ゴーストも
    // 着地位置も毎フレーム pointer から解き直すので、スクロールに自動追従する)。
    let xfer_drag = ui
        .drag_payload::<crate::app_types::ProjectTransferPayload>(
            crate::app_types::PROJECT_XFER_DRAG_KIND,
        )
        .is_some();
    // 端スクロールは、press からその端の側へ動かしたときだけ (`Ui::drag_edge_scroll`)。
    let (press, axes) = {
        let state: &mut ArrangementState = ui.widget_state(f.wid);
        if pointer.primary_just_pressed {
            state.edge_scroll_press = pointer.pos;
        }
        (state.edge_scroll_press, arrangement_edge_scroll_axes(state))
    };
    if pointer.pos.is_some_and(|p| is_over_other_target(app, ui, f, p, xfer_drag)) {
        return;
    }
    let (dx, dy) = if xfer_drag {
        let (dx, dy) = ui.carried_edge_scroll(pointer.pos, f.lanes);
        // ヘッダ列も落とし先。行を選ぶ間、時間の方は動かさない。
        let on_headers = pointer.pos.is_some_and(|(x, y)| f.header_pane.contains(x, y));
        (if on_headers { 0.0 } else { dx }, dy)
    } else if let Some((ax, ay)) = axes {
        ui.drag_edge_scroll(press, pointer.pos, f.lanes, ax, ay)
    } else {
        return;
    };
    if dx == 0.0 && dy == 0.0 {
        return;
    }
    // 実際に適用された scroll 量 (px) を求め、その分だけ anchor を逆 shift する。
    let mut applied_beat_px = 0.0_f32;
    let mut applied_track_px = 0.0_f32;
    if dx != 0.0 && f.beat_per_px > 1e-6 {
        // r.md #53: 端自動スクロールは 1px に満たない連続量でも進むので、
        // スナップ済の表示原点に足すと動き始め (< 0.5px/frame) で端数が
        // 毎フレーム捨てられて一切進まなくなる。 基準は連続値のモデル側。
        let new_start = (f.view.scroll_beat_raw + f64::from(dx) * f.beat_per_px).max(0.0);
        #[allow(clippy::cast_possible_truncation)]
        let adx = ((new_start - f.view.scroll_beat_raw) / f.beat_per_px) as f32;
        if adx != 0.0 {
            applied_beat_px = adx;
            ui.push_edit({
                let v_b = new_start;
                // 端スクロールは「運んでいる」だけなので追従を解除しない (`AutoScrollArrange`)。
                Edit::mutate(move |app: &mut AppData| {
                    app.handle_event(AppEvent::AutoScrollArrange(v_b));
                })
            });
        }
    }
    if dy != 0.0 {
        // 下は、最後の行の下に 1 行ぶんの余白 (新しいトラックを作る所) が見える所まで。ホイールでもっと下に居るなら、そこまで。
        let bottom = f.rows.last().map_or(0.0, |r| r.content_top + r.height) + f.view.track_row_h - f.lanes.h;
        let new_top = (f.view.track_top + dy).clamp(0.0, bottom.max(f.view.track_top).max(0.0));
        let ady = new_top - f.view.track_top;
        if ady != 0.0 {
            applied_track_px = ady;
            ui.push_edit({
                let v_t = new_top;
                Edit::mutate(move |app: &mut AppData| {
                    app.cur.view.look.arrange_track_top = v_t.max(0.0);
                })
            });
        }
    }
    // 別タブからの運搬は session を持たない (補正する anchor が無い)。
    if !xfer_drag && (applied_beat_px != 0.0 || applied_track_px != 0.0) {
        let st: &mut ArrangementState = ui.widget_state(f.wid);
        arrangement_compensate_anchor(st, applied_beat_px, applied_track_px);
    }
}

/// 運んでいる物の、レーン以外の落とし先の上か。その間は、裏で画面を送らない。`xfer` = 別のタブから運んできた物。
fn is_over_other_target(app: &AppData, ui: &mut Ui<'_, AppData>, f: &ArrangementFrame<'_>, pos: (f32, f32), xfer: bool) -> bool {
    let state: &mut ArrangementState = ui.widget_state(f.wid);
    let clips = state.clip_drag.as_ref().is_some_and(|d| d.kind == ClipDragKind::Move);
    let automation = state.automation_clip_drag.as_ref().is_some_and(|d| d.kind == ClipDragKind::Move);
    let tracks = state.track_reorder.is_some();
    (xfer || clips || tracks) && crate::view::tab_strip::rect(app, ui).contains(pos.0, pos.1)
        || (xfer || clips || automation) && launcher::release::is_over_cells(ui, f, pos)
        || clips && f.chord_rect.contains(pos.0, pos.1)
}

/// arrangement の active drag session について edge auto-scroll の有効軸
/// `(enable_x, enable_y)` を返す。`None` = auto-scroll 非対象 (local 操作 / drag 無し)。
/// 横 = 時間軸 (beat)、縦 = track 方向 (track_top)。clip resize や section / ruler は横のみ、
/// track 並べ替えは縦のみ。
pub(super) fn arrangement_edge_scroll_axes(state: &ArrangementState) -> Option<(bool, bool)> {
    if let Some(nd) = state.clip_drag.as_ref() {
        // Move は横 + 縦 (track 跨ぎ)、 Resize は横のみ (縦に動かさない)。
        return Some(match nd.kind {
            ClipDragKind::Move => (true, true),
            ClipDragKind::ResizeLeft | ClipDragKind::ResizeRight => (true, false),
        });
    }
    if state.section_drag.is_some() {
        return Some((true, false)); // section (リージョン) は arranger lane 上の横移動のみ。
    }
    if state.automation_point_drag.is_some() {
        return Some((true, false)); // automation point: 横 (time)。縦は値で scroll 軸でない。
    }
    if let Some(acd) = state.automation_clip_drag.as_ref() {
        return Some(match acd.kind {
            ClipDragKind::Move => (true, true), // lane 跨ぎ move は縦も。
            ClipDragKind::ResizeLeft | ClipDragKind::ResizeRight => (true, false),
        });
    }
    if state.range_drag.is_some() {
        return Some((true, true)); // 時間範囲のドラッグは両軸。
    }
    if state.track_reorder.is_some() {
        return Some((false, true)); // track 並べ替えは縦のみ (横は indent 相対)。
    }
    if state.ruler_drag.is_live() {
        return Some((true, false)); // ruler の loop / playhead seek は横のみ。
    }
    None
}

/// active drag session の anchor を実スクロール px ぶん逆方向に shift して、掴んでいる
/// 対象がカーソルに追従し続けるようにする (= content space delta)。相対 delta で位置を決める session
/// (clip / section / automation point/clip) のみ対象。時間範囲のドラッグは掴んだ拍が絶対値
/// なので、掴んだ行の画面 y だけ shift する。track 並べ替え (live 行 top 再解決) と
/// ruler の loop/playhead (絶対 px→beat 再解決) は自動追従するので shift しない。`dy` は縦スクロール
/// 非対象 session では 0 が渡る (= 無害)。
fn arrangement_compensate_anchor(state: &mut ArrangementState, dx: f32, dy: f32) {
    if let Some(rd) = state.range_drag.as_mut() {
        rd.anchor_y -= dy;
    }
    if let Some(nd) = state.clip_drag.as_mut() {
        nd.anchor_mouse.0 -= dx;
        nd.anchor_mouse.1 -= dy;
    }
    if let Some(sd) = state.section_drag.as_mut() {
        sd.anchor_mouse.0 -= dx;
    }
    if let Some(ad) = state.automation_point_drag.as_mut() {
        ad.anchor_mouse.0 -= dx;
    }
    if let Some(acd) = state.automation_clip_drag.as_mut() {
        acd.anchor_mouse.0 -= dx;
    }
}

// default value の per-frame 編集は caller の scrubable_number_at overlay が担う
// (旧 band drag の per-frame SetLaneDefault emit は廃止)。

/// M14 Phase 63n-5 (#030): automation_lane_resize_drag の per-frame live update。
/// drag 中は user に「lane が伸び縮みする様子」 を見せたいので、 height 変化を毎 frame 発行する。
/// release frame は release block で最終値を発行するためここでは skip。
fn emit_lane_height(ui: &mut Ui<'_, AppData>, f: &ArrangementFrame<'_>) {
    let Some((_px, py)) = f.pointer.pos else { return };
    if f.pointer.primary_just_released {
        return;
    }
    // M14 Phase 63n-6 (#031): max は `min(style.max, lanes.h)` で runtime clamp。
    // style 値は絶対 cap、 lanes.h は描画 pane の現在縦サイズ (= 「画面いっぱい」)。
    let max_h = effective_lane_max_height(f.lanes);
    let min_h = MIN_ARRANGE_LANE_H_PX;
    let mut emit: Option<(AutomationLaneKey, u16, u16)> = None;
    {
        let state: &mut ArrangementState = ui.widget_state(f.wid);
        if let Some(ref mut rd) = state.automation_lane_resize_drag {
            let dy = py - rd.anchor_mouse_y;
            let raw = f32::from(rd.anchor_height_px) + dy;
            let next = clamp_height_px(raw, min_h, max_h);
            if next != rd.last_emitted_height {
                emit = Some((rd.lane, rd.anchor_height_px, next));
                rd.last_emitted_height = next;
            }
        }
    }
    if let Some((lane, prev, next)) = emit {
        ui.push_edit({
            let v_lane = lane;
            let v_prev = prev;
            let v_next = next;
            Edit::mutate(move |app: &mut AppData| {
                app.handle_event(AppEvent::SetLaneHeight {
                    track_id: v_lane.track,
                    lane_id: v_lane.lane,
                    prev_px: v_prev,
                    next_px: v_next,
                });
            })
        });
    }
}

/// M14 Phase 63n-6 (#031): track_row_resize_drag の per-frame live update。
/// drag 中は **対象 track の `t.row_h`** が変わる度に caller が `SetSingleTrackRowH` を mutate
/// する (= per-track override 化、 Bitwig per-track zoom と同 idiom)。 widget は floor 1 px の
/// u16 で発火 (caller-side で `[min, max]` clamp)、 同値抑制 0.5 px 閾値で u16 quantization 込み。
fn emit_row_height(ui: &mut Ui<'_, AppData>, f: &ArrangementFrame<'_>) {
    let Some((_px, py)) = f.pointer.pos else { return };
    if f.pointer.primary_just_released {
        return;
    }
    let mut row_emit: Option<(u32, u16, u16)> = None;
    {
        let state: &mut ArrangementState = ui.widget_state(f.wid);
        if let Some(ref mut rd) = state.track_row_resize_drag {
            let dy = py - rd.anchor_mouse_y;
            let next_f = (rd.anchor_row_h + dy).max(1.0);
            if (next_f - rd.last_emitted_height).abs() >= 0.5 {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let next = next_f.round().clamp(1.0, f32::from(u16::MAX)) as u16;
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let prev = rd.anchor_row_h.round().clamp(1.0, f32::from(u16::MAX)) as u16;
                row_emit = Some((rd.track, prev, next));
                rd.last_emitted_height = next_f;
            }
        }
    }
    if let Some((track, prev, next)) = row_emit {
        ui.push_edit({
            let v_track = track;
            let v_prev = prev;
            let v_next = next;
            Edit::mutate(move |app: &mut AppData| {
                app.handle_event(AppEvent::SetSingleTrackRowH {
                    track_id: v_track,
                    prev_px: v_prev,
                    next_px: v_next,
                });
            })
        });
    }
}

/// M14 Phase 117 (daw_01 #091): header_resize_drag の per-frame live update。 drag 中は
/// header 幅変化を毎 frame `SetHeaderW { prev: anchor, next }` で発行する (caller が
/// `view.header_w` を更新 → 次 frame に header / lanes が連動伸縮)。 `next` は raw px
/// (NaN/負値防止の `max(0.0)` floor のみ、 実用 clamp は caller)、 同値抑制 0.5 px。
fn emit_header_w(ui: &mut Ui<'_, AppData>, f: &ArrangementFrame<'_>) {
    let Some((px, _py)) = f.pointer.pos else { return };
    if f.pointer.primary_just_released {
        return;
    }
    let mut header_emit: Option<(f32, f32)> = None;
    {
        let state: &mut ArrangementState = ui.widget_state(f.wid);
        if let Some(ref mut hd) = state.header_resize_drag {
            let dx = px - hd.anchor_mouse_x;
            let next = (hd.anchor_header_w + dx).max(0.0);
            if (next - hd.last_emitted_w).abs() >= 0.5 {
                header_emit = Some((hd.anchor_header_w, next));
                hd.last_emitted_w = next;
            }
        }
    }
    if let Some((_prev, next)) = header_emit {
        ui.push_edit({
            let v_next = next;
            Edit::mutate(move |app: &mut AppData| {
                app.handle_event(AppEvent::SetArrangeHeaderW(v_next));
            })
        });
    }
}

/// ルーラーのドラッグを進める。再生位置は拍が変わったフレームに流す (押したフレームの分は `actions.seek_beat`)。
fn follow_ruler(ui: &mut Ui<'_, AppData>, f: &ArrangementFrame<'_>) {
    let Some((px, _py)) = f.pointer.pos else { return };
    let state: &mut ArrangementState = ui.widget_state(f.wid);
    let seek = state.ruler_drag.follow(&f.ruler_axis(), px, f.pointer.modifiers.alt, f.pointer.primary_just_released);
    if let Some(beat) = seek {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| app.seek_playhead_to(beat)));
    }
}
