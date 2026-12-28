//! オートメーションレーンの本体で、離したときとダブルクリックで決まる操作 (押すほうは `press_lanes`、クリップの
//! ドラッグは `lane_clip_drag`)。

use super::*;

/// 点を離した ([`PointDrag::commit`])。
pub(super) fn point(ui: &mut Ui<'_, AppData>, f: &ArrangementFrame<'_>, response: &mut ArrangementResponse, pd: &PointDrag) {
    let grabbed = LaneLayout::of(f).clip(pd.point.clip);
    let shown = grabbed.into_iter().flat_map(|(_, clip)| clip.shown_points());
    pd.commit(ui, lane_line::point_moves(f, pd), shown);
    response.selection_changed |= pd.is_click();
}

/// レーンの本体のダブルクリック。`pos` がレーンの上でなければ何もせず `false` (トラック行は呼び側が受ける)。
pub(super) fn double_click(ui: &mut Ui<'_, AppData>, f: &ArrangementFrame<'_>, pos: (f32, f32)) -> bool {
    let layout = LaneLayout::of(f);
    let Some(body) = layout.at_y(pos.1) else {
        return false;
    };
    let alt = f.pointer.modifiers.alt;
    let zoom = f.zoom_x_px_per_beat;
    let send = |ui: &mut Ui<'_, AppData>, event: AppEvent| {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| app.handle_event(event)));
    };
    if let Some(key) = layout.point_at(pos, f.selected_automation_points) {
        // 点の上: 値を数値で入力する (入力欄は caller が `editing_point_rect` に出す)。
        send(ui, AppEvent::BeginEditAutomationPointValue { key });
    } else if let Some(s) = alt.then(|| layout.segment_at(pos)).flatten() {
        // Alt で線の上: その区間を直線に戻す。もう直線でも、下の「点を足す」へは落とさない。
        curve::set_curve(ui, s.point, s.bend.straightened());
    } else if let Some(clip) = body.clip_at(pos.0) {
        let key = body.clip_key(clip);
        if !alt && press_lanes::automation_clip_in_header(body.clip_rect(clip), pos.1, f.style) {
            // 名前の帯: Automation Editor で開く (トラック行のクリップと同じく、編集面へ入る操作)。Alt を付ければ、
            // 低くて全体が帯になっているクリップにも点を足せる。
            ui.push_edit(Edit::mutate(move |app: &mut AppData| app.open_automation_editor(key)));
        } else {
            let plot = body.plot(clip);
            let beat = f.view.snap.snap_beat(clip.start_beat + plot.beat(pos.0), alt, zoom) - clip.start_beat;
            let value = body.lane.range.value_at_height(plot.height_at(pos.1));
            send(ui, AppEvent::AddAutomationPoint { clip: key, time_beat: beat.clamp(0.0, clip.len_beats), value });
        }
    } else {
        // クリップの無い所: 新しいクリップ (長さと、空きへの収め方は handler が決める)。
        let at_beat = px_to_beat(pos.0, f.lanes.x, f.lanes.w, f.view);
        let start_beat = f.view.snap.snap_beat_to_cell_start(at_beat, alt, zoom);
        send(ui, AppEvent::CreateAutomationClip { lane: body.key(), at_beat, start_beat });
    }
    true
}
