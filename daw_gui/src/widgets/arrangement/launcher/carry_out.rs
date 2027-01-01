//! 掴んだセル ([`carry`]) を、別のタブか別のプロセスの窓へ持ち出す。帯と Mixer のどちらで掴んでも、アレンジを畳んでいても
//! 効くよう、root が面を描くより前に呼ぶ。アレンジのクリップとトラックの分は `widgets::arrangement::xfer`。

use super::*;
use crate::app_types::{PROJECT_XFER_DRAG_KIND, ProjectTransferPayload};
use crate::event_launcher::{LauncherCellKey as CellKey, LauncherRow};
use crate::event_tabs::TabEvent;
use crate::handler::launcher_carry::CarriedRow;
use crate::view::launcher_bridge::row_of;
use crate::view::{push_event, tab_strip};

/// 面を描く前に毎フレーム呼ぶ。`arrangement` = このフレームにアレンジを描くか。
pub fn run(app: &AppData, ui: &mut Ui<'_, AppData>, arrangement: bool) {
    carry::begin_frame(app, ui);
    tab_strip::end_spring(ui);
    let cells = carry::current(ui);
    let carrying = cells.is_some();
    if carrying != app.cur.peph.cell_xfer_drag_active {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| app.cur.peph.cell_xfer_drag_active = carrying));
    }
    let Some(cd) = cells else {
        // 持ち出すものが無い Ctrl+Tab は、アレンジを描く間はアレンジが受ける (`xfer::promote`)。
        if !arrangement && let Some(key) = tab_strip::take_pending_switch(app, ui) {
            push_event(ui, AppEvent::Tab(TabEvent::Switch(key)));
        }
        return;
    };
    let target = tab_strip::take_pending_switch(app, ui).or_else(|| tab_strip::spring_target(app, ui));
    if let Some(target) = target.filter(|t| *t != app.pk())
        && let Some(payload) = payload(app, &cd)
    {
        carry::clear(ui);
        tracing::info!(target = target.0, from = app.pk().0, "launcher cells promoted to project transfer");
        ui.begin_drag(PROJECT_XFER_DRAG_KIND, payload);
        push_event(ui, AppEvent::Tab(TabEvent::Switch(target)));
        return;
    }
    to_os_file_drag(app, ui, &cd);
}

/// 運んでいるセル (空セルは運ばない)。
fn cell_keys(cd: &CellDragSession) -> Vec<CellKey> {
    cd.cells.iter().filter_map(|c| c.model_key()).collect()
}

/// 運んでいるセル群を envelope に写す (copy と同じ写し)。
///
/// **行差だけは、掴んだ面の表示行での、掴んだセルからの位置 ([`CarriedRow`]) に直して運ぶ。** `launcher_cells_copy` の行差は
/// 曲の全行 (`all_launcher_rows`) の index 差 (Ctrl+C / Ctrl+V が畳み方に依らず同じ行へ貼るための基準) だが、持ち込みの
/// ゴーストも着地も **見えている行**で解く (`docs/plan_project_tabs.md` §5.6)。
fn payload(app: &AppData, cd: &CellDragSession) -> Option<ProjectTransferPayload> {
    let cells = cell_keys(cd);
    let mut copy = app.launcher_cells_copy(&cells)?;
    let all = app.all_launcher_rows();
    // まとめセルは、一番上の子のセルを掴んだのと同じに運ぶ。畳んで見えない子も運ぶので、曲の全行で数える。
    let (visible, grabbed) = match cd.group() {
        Some(_) => (all.clone(), cells.first()?.row()),
        None => (app.launcher_rows_in(cd.grip.pane), row_of(cd.primary.row)),
    };
    // 写しの原点 = 運ぶ群の一番上の行と、一番手前のシーン。
    let min_all = cells.iter().filter_map(|c| all.iter().position(|r| *r == c.row())).min()?;
    let row_at = |offset: i64| all.get(usize::try_from(min_all as i64 + offset).ok()?).copied();
    let rows: Vec<_> = copy.iter().map(|c| row_at(c.row_offset)).collect::<Option<_>>()?;
    let carried = rows.iter().map(|row| CarriedRow::of(&visible, grabbed, *row)).collect::<Option<_>>()?;
    // 行の無い余白では、トラックの並びの順に新しいトラックになる。
    let mut owners: Vec<u32> = visible.iter().map(|r| r.track_id()).collect();
    owners.dedup();
    let owner = |row: &LauncherRow| owners.iter().position(|id| *id == row.track_id());
    let top = rows.iter().filter_map(owner).min()?;
    for (c, row) in copy.iter_mut().zip(&rows) {
        c.row_offset = (owner(row)? - top) as i64;
    }
    let first_scene = cd.cells.iter().map(|c| c.scene_index).min()?;
    let mut envelope = app.envelope_with_media(crate::clipboard::ClipboardPayload::LauncherCells(copy));
    // 落とし先では常に独立コピー (§5.6): 元 project と一致しない id (0) を載せる。
    envelope.source_project_id = 0;
    Some(ProjectTransferPayload {
        envelope,
        grab_beat_offset: 0.0,
        grab_scene_offset: cd.primary.scene_index.saturating_sub(first_scene) as usize,
        grabbed_lane: grabbed.lane_key().is_some(),
        carried,
    })
}

/// r.md #141: 音声の素材があるセルを OS のファイルドラッグにする (規則は `xfer::promote_to_os_file_drag` と同じ)。
fn to_os_file_drag(app: &AppData, ui: &mut Ui<'_, AppData>, cd: &CellDragSession) {
    // OS のドラッグの間はホイールが届かないので、Mixer の上にいる間は切り替えない (運びながら格子を送る)。ただし、別の窓で
    // 開いたエディタがあれば切り替える: 本体に重なっていても位置は本体の中としてしか届かず、上で離すと裏のセルに落ちる。
    // 本体の中のエディタは、上に来たときに切り替える。
    let to_editor = app.has_editor_in_own_window() || app.ui_ephemeral.editor_input.over;
    let moved = ui.raw_pointer().pos.map_or_else(|| cd.moved(), |at| cd.moved_to(at));
    if !moved || (cd.grip.over_mixer && !to_editor) {
        return;
    }
    // セルのクリップも同じ id 空間 (`Track::clip_by_id` がセルも引く)。
    let keys: Vec<ClipKey> = cd.cells.iter().filter_map(|c| c.clip_key()).collect();
    crate::widgets::arrangement::xfer::start_os_file_drag(app, ui, keys);
}
