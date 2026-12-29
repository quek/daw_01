//! ランチャー帯の widget が返した「意図」を `AppEvent::Launcher` へ橋渡しする。
//!
//! **widget は `Song` も engine も触らない** ([`LauncherIntent`] の doc) ので、
//! 押した結果を実際に効かせるのはここが唯一の口。この橋が無いと、セルを押しても
//! 何も起きない (widget は intent を積むだけ、handler は `AppEvent` を待つだけ、で
//! 両方が「自分は正しい」まま噛み合わない — 実際に r.md #87 の統合でそうなった)。
//!
//! 変換は 1 対 1 が原則で、ここで意味を足さない。例外は 2 つだけで、どちらも
//! **widget 側の語彙に無い区別**をここで解くもの:
//!
//! - 空セル (`clip_id == 0`) の ▶ は「その行を止める」 (計画書 Q11)。
//! - 空セルの選択は掴む実体が無いので、セルではなく位置を選ぶ (`SelectSlot`、焦点と選択は 1 つ)。

use daw_ui_core::{Edit, Ui};
use daw_ui_renderer::Rect;

use crate::app::{AppData, AppEvent, ImportTrackTarget};
use crate::state::{HeldPress, LauncherFocus, RenameSurface, RenameTarget};
use crate::view::clip_menu::{self, ClipMenuTarget};
use crate::view::{mouse_hold, push_event};
use crate::event_launcher::{
    ArrangementClipRef as EvClipRef, CellToArrangerDrop as EvCellToArranger,
    ClipToCellDrop as EvClipToCell, LauncherCellKey as EvCellKey, LauncherCellMove as EvCellMove,
    LauncherDropMode, LauncherEvent, LauncherPane, LauncherRow,
};
use crate::widgets::arrangement::{
    ArrangementClipRef as WidgetClipRef, ArrangementResponse, ArrangementRowKey, ClipCopyMode,
    LauncherCellKey, LauncherIntent,
};
use crate::widgets::arrangement::launcher::LAUNCH_HIT_W;
use crate::widgets::select_modifier::SelectModifier;

/// widget の行キー → handler の行キー。
pub(crate) fn row_of(row: ArrangementRowKey) -> LauncherRow {
    match row {
        ArrangementRowKey::Track(id) => LauncherRow::Track(id),
        ArrangementRowKey::Lane(l) => LauncherRow::Lane(l),
    }
}

/// widget のセルキー → handler のセルキー。**空セルは `None`**
/// (handler 側の鍵は「実在するクリップ」を指す形なので、空セルは表現できない)。
fn cell_of(cell: LauncherCellKey) -> Option<EvCellKey> {
    cell.clip_key().map(EvCellKey::Track).or_else(|| cell.automation_clip_key().map(EvCellKey::Lane))
}

/// widget が掴んだアレンジのクリップ → handler の参照。
fn clip_ref_of(r: WidgetClipRef) -> EvClipRef {
    match r {
        WidgetClipRef::Track(k) => EvClipRef::Track(k),
        WidgetClipRef::Lane(k) => EvClipRef::Lane(k),
    }
}

fn drop_mode_of(mode: ClipCopyMode) -> LauncherDropMode {
    match mode {
        ClipCopyMode::Move => LauncherDropMode::Move,
        ClipCopyMode::CloneLinked => LauncherDropMode::CopyLinked,
        ClipCopyMode::CloneIndependent => LauncherDropMode::CopyIndependent,
    }
}

/// このフレームの intent を全部 `AppEvent` へ流す。**発生順**を保つ
/// (選択 → 発火 の順序が入れ替わると、撃った先が 1 フレーム古い選択になる)。
pub(super) fn dispatch(app: &AppData, ui: &mut Ui<'_, AppData>, resp: &ArrangementResponse) {
    // ポインタが乗っているセルを毎フレーム `AppData` へ移す。
    // **貼り付け先の解決 (`Ctrl+V`) とキーボード操作の対象判定がこれを読む**ので、
    // 配線を落とすと「セルをコピーできるのに貼れない」「セルを選ぶまで矢印も
    // Enter も効かない」になる (widget は `hovered_cell` を計算していたのに、
    // それを受け取る口が誰も呼ばれていなかった)。
    let hover = resp
        .launcher
        .hovered_cell
        .map(|k| LauncherFocus { row: row_of(k.row), scene_index: k.scene_index as usize });
    mirror_hover(app, ui, LauncherPane::Band, hover);
    let on_head = !ui.has_open_popups()
        && ui.hover_pos().is_some_and(|(x, y)| resp.launcher.scene_rects.iter().any(|(_, _, r)| r.contains(x, y)));
    mirror_scene_hover(app, ui, LauncherPane::Band, on_head);
    let events: Vec<LauncherEvent> = resp.launcher.intents.iter().filter_map(convert).collect();
    let press = HeldPress::launch(app.pk(), &events);
    for ev in events {
        push_event(ui, AppEvent::Launcher(ev));
    }
    if !press.releases.is_empty() {
        mouse_hold::hold(ui, press);
    }
}

/// 面 `pane` のポインタの下のセルを `AppData` へ移す。変化したフレームだけ Edit を積む (毎フレーム mutate しない)。
pub(super) fn mirror_hover(app: &AppData, ui: &mut Ui<'_, AppData>, pane: LauncherPane, hover: Option<LauncherFocus>) {
    if hover != app.cur.launcher.hover[pane as usize] {
        let at = hover.map(|f| (f.row, f.scene_index));
        push_event(ui, AppEvent::Launcher(LauncherEvent::SetHover { pane, at }));
    }
}

/// 面 `pane` のシーンの見出しにポインタが乗っているかを `AppData` へ移す ([`mirror_hover`] と同じ)。
pub(super) fn mirror_scene_hover(app: &AppData, ui: &mut Ui<'_, AppData>, pane: LauncherPane, on_head: bool) {
    if on_head != app.cur.launcher.hover_scenes[pane as usize] {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| app.cur.launcher.hover_scenes[pane as usize] = on_head));
    }
}

/// intent 1 件を `LauncherEvent` へ。`None` = このフレームでは何もしない。
pub(super) fn convert(intent: &LauncherIntent) -> Option<LauncherEvent> {
    Some(match intent {
        LauncherIntent::Launch { cell, immediate } => match cell_of(*cell) {
            Some(c) => LauncherEvent::LaunchCell { cell: c, pressed: true, immediate: *immediate },
            // 空セルの ▶ は「その行を止める」 (計画書 Q11)。
            None => LauncherEvent::StopRow { row: row_of(cell.row), immediate: *immediate },
        },
        LauncherIntent::LaunchGroup { group, scene_id, immediate } => {
            LauncherEvent::LaunchGroup { group: *group, scene_id: *scene_id, pressed: true, immediate: *immediate }
        }
        LauncherIntent::LaunchScene { scene_id, immediate } => {
            LauncherEvent::LaunchScene { scene_id: *scene_id, pressed: true, immediate: *immediate }
        }
        LauncherIntent::StopRow { row, immediate } => {
            LauncherEvent::StopRow { row: row_of(*row), immediate: *immediate }
        }
        LauncherIntent::StopAllRows { immediate } => {
            LauncherEvent::StopAllRows { immediate: *immediate }
        }
        LauncherIntent::SwitchRowToArranger(row) => {
            LauncherEvent::RowToArranger { row: row_of(*row) }
        }
        LauncherIntent::SwitchAllToArranger => LauncherEvent::AllToArranger,
        LauncherIntent::SelectCell { cell, additive, range } => {
            let (modifier, pane) = (SelectModifier::from_modifiers(*range, *additive), LauncherPane::Band);
            match cell_of(*cell) {
                Some(c) => LauncherEvent::SelectCell { cell: c, modifier, pane },
                // 空セルは掴む実体が無いので、位置を選ぶ (選択集合は空、焦点がそこへ移って選択と同じ枠が出る。
                // 矢印キーの起点になり、そのまま `Enter` で撃てる)。
                None => LauncherEvent::SelectSlot {
                    row: row_of(cell.row),
                    scene_index: cell.scene_index as usize,
                    modifier,
                    pane,
                },
            }
        }
        LauncherIntent::SelectScene { scene_id, additive, range } => LauncherEvent::SelectScene {
            scene_id: *scene_id,
            modifier: SelectModifier::from_modifiers(*range, *additive),
        },
        LauncherIntent::CreateCell { row, scene_index } => LauncherEvent::CreateCell {
            row: row_of(*row),
            scene_index: *scene_index as usize,
        },
        // 開くのは既存のクリップ編集面 (ピアノロール / オーディオエディタ / Automation Editor)。
        // どちらを開くかは content 種別で決まるので、判定は handler 側 1 箇所
        // (アレンジのクリップのダブルクリックと同じ式) に置く。
        LauncherIntent::OpenCellEditor(cell) => LauncherEvent::OpenCellEditor(cell_of(*cell)?),
        LauncherIntent::MoveCells { moves, mode } => {
            let moves: Vec<EvCellMove> = moves
                .iter()
                .filter_map(|m| {
                    Some(EvCellMove {
                        from: cell_of(m.from)?,
                        to_row: row_of(m.to_row),
                        to_scene_index: m.to_scene_index as usize,
                    })
                })
                .collect();
            if moves.is_empty() {
                return None;
            }
            LauncherEvent::MoveCells { moves, mode: drop_mode_of(*mode) }
        }
        LauncherIntent::DropClipsToCells { drops, mode } => {
            let drops: Vec<EvClipToCell> = drops
                .iter()
                .map(|d| EvClipToCell {
                    from: clip_ref_of(d.from),
                    to_row: row_of(d.to_row),
                    to_scene_index: d.to_scene_index as usize,
                })
                .collect();
            if drops.is_empty() {
                return None;
            }
            LauncherEvent::DropClipsToCells { drops, mode: drop_mode_of(*mode) }
        }
        LauncherIntent::DropCellsToArranger { drops, mode } => {
            let drops: Vec<EvCellToArranger> = drops
                .iter()
                .filter_map(|d| {
                    Some(EvCellToArranger {
                        from: cell_of(d.from)?,
                        to_row: row_of(d.to_row),
                        to_start_beat: d.to_start_beat,
                    })
                })
                .collect();
            if drops.is_empty() {
                return None;
            }
            LauncherEvent::DropCellsToArranger { drops, mode: drop_mode_of(*mode) }
        }
        LauncherIntent::DropSceneToArranger { scene_id, to_start_beat, mode } => {
            LauncherEvent::DropSceneToArranger {
                scene_id: *scene_id,
                to_start_beat: *to_start_beat,
                mode: drop_mode_of(*mode),
            }
        }
        LauncherIntent::ReorderScenes { scene_ids, gap } => {
            LauncherEvent::MoveScenes { scene_ids: scene_ids.clone(), gap: *gap as usize }
        }
    })
}

/// ファイルを落とした座標がランチャーのセルに当たっていれば、その取り込み先。
///
/// **行は帯が返した行の y 帯 (`row_bands`) で解く** — X だけで解くと停止列 /
/// 返す列に落としたときまでセル扱いになるし、`cell_rects` (= セルを置ける行しか
/// 載らない) で解くと **グループ行 / マスター行 / テンポ・拍子レーン行に落とした
/// ファイルが「一番下に新トラックを作る」に化ける** (セルの上下インセットで空く
/// 行間 4px の隙間でも同じ)。
///
/// 「その行にセルを置けるか」は [`row_accepts_cells`](crate::handler::launcher_cells::row_accepts_cells)
/// **1 本だけ**を引く (作成 / 移動 / drop / 貼り付けと同じ判定)。置けない行は
/// `None` = 何もしない。オートメーションレーン行はメディア (オーディオ / 画像 /
/// MIDI) を置けないのでこれも `None`。
///
/// **`None` は「何も置かない」であって「帯の外だった」ではない。** 呼び側
/// (`arrangement_view::file_drop_target`) は帯の中に落ちた drop をここだけで解き、
/// `None` をアレンジ側の解決へ倒さない — 倒すと停止列 / 返す列の余白に落とした
/// ファイルが「アレンジの一番下に新トラック」に化ける (r.md #93)。
pub(crate) fn cell_drop_target(
    app: &AppData,
    resp: &ArrangementResponse,
    pos: (f32, f32),
) -> Option<ImportTrackTarget> {
    let grid = resp.launcher.grid_rect;
    if grid.w <= 0.0 || !grid.contains(pos.0, pos.1) {
        // 停止列 / 返す列 / 見出し行 / つかみ代の上に落ちた。格子ではないので
        // **セルにもアレンジにも置かない** (帯の上に落としたものがアレンジの
        // 拍 0 へ飛ぶ方が事故が大きい)。
        return None;
    }
    let (row, scene_index) = cell_slot_at(resp, pos)?;
    // 行の境目はその位置に新しいトラック (アレンジのレーンと同じ判定、`view::track_gap`)。
    if let Some((slot, _)) = crate::view::track_gap::launcher_gap_at(app, resp, pos.1) {
        return Some(ImportTrackTarget::NewTrack { slot, scene_index: Some(scene_index) });
    }
    match row {
        Some(ArrangementRowKey::Track(track_id)) => {
            // グループ行 / マスター行はセルを持てない (置いても鳴らない)。
            let row = LauncherRow::Track(track_id);
            crate::handler::launcher_cells::row_accepts_cells(app.cur.song_doc.song(), row)
                .then_some(ImportTrackTarget::LauncherCell { track_id, scene_index })
        }
        // オートメーションレーン行にはオーディオ / 画像 / MIDI を置けない。
        Some(ArrangementRowKey::Lane(_)) => None,
        None => Some(ImportTrackTarget::NewTrack {
            slot: common::model::TrackSlot::Bottom,
            scene_index: Some(scene_index),
        }),
    }
}

/// 帯の格子の上の点 → `(行, 列)`。行が `None` なら **行が 1 つも無い下の余白**
/// (呼ぶ側が「一番下に新しいトラックを作る」を選ぶ)。格子の外 (停止列 / 返す列 /
/// 見出し / つかみ代) は `None`。
///
/// 落とし先の解決 ([`cell_drop_target`]) と、別タブからの持ち込み
/// (`view::capture_drop`) が **この 1 本**を共有する — 列の解き方 (セルの rect に
/// 当たらない隙間でも列は決まる) と行の解き方 (`row_bands` = セルを置けない行も
/// 含む y 帯) を 2 箇所に書くと、ゴーストと着地が静かに食い違う。
pub(crate) fn cell_slot_at(
    resp: &ArrangementResponse,
    pos: (f32, f32),
) -> Option<(Option<ArrangementRowKey>, u32)> {
    let grid = resp.launcher.grid_rect;
    if grid.w <= 0.0 || !grid.contains(pos.0, pos.1) {
        return None;
    }
    // 列は**セルの rect に当たらなくても**解く (列と列の 2px の隙間、行が 1 つも
    // 無い下の余白、行と行の隙間 — どこに落ちても列は決まる)。
    let col_w = resp.launcher.col_w;
    if col_w <= 0.0 {
        return None;
    }
    let rel = (pos.0 - grid.x) / col_w + resp.launcher.scroll_scene;
    if rel < 0.0 {
        return None;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let scene_index = rel.floor() as u32;
    // 行は「その y を含む行の帯」から引く。**行が 1 つも無い下の余白**のときだけ
    // `None` (アレンジ側の `NEW_TRACK_BOTTOM` と同じ約束を、ランチャーの語彙で持つ)。
    let row = resp
        .launcher
        .row_bands
        .iter()
        .find(|(_, r)| pos.1 >= r.y && pos.1 < r.y + r.h)
        .map(|(k, _)| *k);
    Some((row, scene_index))
}

/// 空セルの右クリックメニュー (トラック行)。
const EMPTY_CELL_MENU: &[&str] = &["空のクリップを作る", "Text クリップ"];

/// 空セルの右クリックメニュー (オートメーションレーン行 — 置けるのはオートメーションだけ)。
const EMPTY_LANE_CELL_MENU: &[&str] = &["空のクリップを作る"];

/// セルの右クリックメニューと改名の入力欄を重ねる (widget は rect を返すだけ)。
pub(crate) fn cell_overlays(app: &AppData, ui: &mut Ui<'_, AppData>, resp: &ArrangementResponse) {
    for (key, rect) in &resp.launcher.cell_rects {
        let surface = RenameSurface::Header;
        cell_menu(app, ui, cell_of(*key), row_of(key.row), key.scene_index as usize, *rect, surface);
    }
}

/// セル 1 つの右クリックメニューと改名の入力欄。ランチャー帯と Mixer の格子 (`view::mixer_launcher`) が
/// **この 1 本**を使う。中身のあるセルの項目はアレンジのクリップと共通 (`clip_menu`)。`cell` = `None` は空セル
/// (中身を作るだけ。列がプレースホルダなら handler が実体化する)。
pub(crate) fn cell_menu(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    cell: Option<EvCellKey>,
    row: LauncherRow,
    scene_index: usize,
    rect: Rect,
    surface: RenameSurface,
) {
    let Some(cell) = cell else {
        let items = match row {
            LauncherRow::Track(_) => EMPTY_CELL_MENU,
            LauncherRow::Lane(_) => EMPTY_LANE_CELL_MENU,
        };
        let pane = LauncherPane::of_surface(surface);
        // id は座標ではなく位置から作る (開いている間に面が動いても、別のセルのメニューにならない)。
        let open_at = ui.take_secondary_click_in_rect(rect);
        ui.context_menu_at((b"empty_cell_menu", surface, row, scene_index), open_at, items, move |idx, ui| {
            ui.push_edit(empty_cell_menu_edit(idx, row, scene_index, pane));
        });
        return;
    };
    let target = ClipMenuTarget::Cell(cell);
    clip_menu::menu(ui, target, surface, rect);
    // 左端の ▶ は空けておく (改名中の click で撃たない)。
    let input = Rect { x: rect.x + LAUNCH_HIT_W, w: (rect.w - LAUNCH_HIT_W).max(0.0), h: rect.h.min(18.0), ..rect };
    clip_menu::draw_rename_input(app, ui, target, surface, input);
}

/// [`EMPTY_CELL_MENU`] / [`EMPTY_LANE_CELL_MENU`] の選択 → 適用する編集。右クリックは焦点を動かさないので、先にその位置を
/// 選ぶ (作ったセルの選択は、最後に触った面に付く)。
fn empty_cell_menu_edit(idx: usize, row: LauncherRow, scene_index: usize, pane: LauncherPane) -> Edit<AppData> {
    Edit::mutate(move |app: &mut AppData| {
        let create = match idx {
            0 => LauncherEvent::CreateCell { row, scene_index },
            1 => LauncherEvent::CreateTextCell { row, scene_index },
            _ => return,
        };
        let modifier = SelectModifier::Single;
        app.handle_event(AppEvent::Launcher(LauncherEvent::SelectSlot { row, scene_index, modifier, pane }));
        app.handle_event(AppEvent::Launcher(create));
    })
}

/// シーン見出しの右クリックメニューの項目 (表示順)。
const SCENE_MENU: &[&str] =
    &["名前を変更", "色...", "複製", "鳴っているセルを取り込む", "削除"];

/// [`SCENE_MENU`] の選択 → 適用する編集。メニューのコールバックから **本体を
/// 引き剥がす**ためのヘルパ (インデント段数を budget 内に収める)。
fn scene_menu_edit(idx: usize, scene_id: u32, rect: Rect, surface: RenameSurface) -> Edit<AppData> {
    Edit::mutate(move |app: &mut AppData| match idx {
        0 => app.handle_event(AppEvent::BeginRename { target: RenameTarget::Scene(scene_id), surface }),
        1 => app.open_color_picker(crate::app::ColorPickerTarget::Scene(scene_id), rect),
        // r.md #108: `D` と同じリンク複製 (右クリックした列 1 本)。
        2 => app.handle_event(AppEvent::Launcher(LauncherEvent::DuplicateScenes {
            scene_ids: vec![scene_id],
            unique: false,
        })),
        3 => app.handle_event(AppEvent::Launcher(LauncherEvent::CaptureScene)),
        4 => app.handle_event(AppEvent::Launcher(LauncherEvent::DeleteScenes(vec![scene_id]))),
        _ => {}
    })
}

/// シーン見出しの右クリックメニューと、rename 中の inline text input。
///
/// **widget は rect を返すだけ**なので、メニューも入力欄も caller が重ねる
/// (track / clip の rename と同 idiom)。これが無いと「列を右クリックしても何も出ない /
/// 名前を変えられない」になる。
pub(crate) fn scene_overlays(app: &AppData, ui: &mut Ui<'_, AppData>, resp: &ArrangementResponse) {
    for &(scene_id, index, rect) in &resp.launcher.scene_rects {
        scene_menu(app, ui, (scene_id, index as usize), rect, RenameSurface::Header);
    }
}

/// シーンの見出し 1 つ (`scene` = id と表示 index。まだ実体の無い列は id 0) の右クリックメニューと、rename 中の inline text input。ランチャー帯 (`Header`) と
/// Mixer の格子 (`Mixer`) がこの 1 本を使う。入力欄は rename を始めた面にだけ出す — 両方に同じ列の入力欄を出すと、
/// 片方の欄の中を押しただけでもう片方が「外を押された」と確定してしまう。
pub(crate) fn scene_menu(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    (scene_id, index): (u32, usize),
    rect: Rect,
    surface: RenameSurface,
) {
    // id は座標ではなくシーンから作る (まだ実体の無い列は番号)。座標で作ると、開いたまま行を送ったとき、同じ場所へ来た
    // 別のシーンのメニューになる。
    let menu = (b"scene_menu", surface, scene_id, if scene_id == 0 { index } else { 0 });
    let open_at = ui.take_secondary_click_in_rect(rect);
    // まだ実体の無い列は名前も色も持てないので、項目は「ここに列を作る」だけ。**押した位置に**生やす
    // (末尾追加だと「列 5 を右クリックしたのに列 1 が生える」)。
    if scene_id == 0 {
        ui.context_menu_at(menu, open_at, PLACEHOLDER_MENU, move |_, ui| {
            ui.push_edit(Edit::mutate(move |app: &mut AppData| {
                app.handle_event(AppEvent::Launcher(LauncherEvent::AddSceneAt(index)));
            }));
        });
        return;
    }
    ui.context_menu_at(menu, open_at, SCENE_MENU, move |idx, ui| {
        ui.push_edit(scene_menu_edit(idx, scene_id, rect, surface));
    });
    // 見出しの上に重ねる (Enter でも外クリックでも確定)。
    let input_rect = Rect { x: rect.x + 2.0, y: rect.y + 1.0, w: rect.w - 4.0, h: 20.0_f32.min(rect.h - 2.0) };
    crate::view::rename_input::draw(app, ui, RenameTarget::Scene(scene_id), surface, input_rect);
}

/// プレースホルダ列の右クリックメニュー。
const PLACEHOLDER_MENU: &[&str] = &["シーンを追加"];

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::Arc;

    use common::protocol::{AudioCommand, PluginCommand};
    use tokio::sync::mpsc;

    use crate::dispatcher::{
        BackgroundDispatcher, JobDispatcher, NoopJobDispatcher, RecordingDispatcher,
    };
    use crate::widgets::arrangement::LauncherResponse;

    fn build_app() -> AppData {
        let (audio_tx, _audio_rx) = mpsc::unbounded_channel::<AudioCommand>();
        let (plugin_tx, _plugin_rx) = mpsc::unbounded_channel::<PluginCommand>();
        let event_dispatcher: Arc<dyn BackgroundDispatcher> = RecordingDispatcher::new();
        let job_dispatcher: Arc<dyn JobDispatcher> = Arc::new(NoopJobDispatcher);
        AppData::new(
            audio_tx,
            plugin_tx,
            None,
            None,
            event_dispatcher,
            job_dispatcher,
            None,
            None,
            common::audio_bridge::DEFAULT_SAMPLE_RATE,
        )
    }

    /// 行 `10` = グループ (子 `11` を持つ) / 行 `11` = 通常トラック。
    /// 帯は 1 列ぶんだけ描かれていて、行の帯は y = 0..20 / 20..40。
    fn app_and_resp() -> (AppData, ArrangementResponse) {
        let mut app = build_app();
        app.edit_song(|song| {
            song.tracks.clear();
            song.tracks.push(common::model::Track {
                id: 10,
                name: "group".into(),
                ..common::model::Track::default()
            });
            song.tracks.push(common::model::Track {
                id: 11,
                name: "child".into(),
                parent_group_id: Some(10),
                ..common::model::Track::default()
            });
        });
        let launcher = LauncherResponse {
            grid_rect: Rect { x: 0.0, y: 0.0, w: 100.0, h: 100.0 },
            col_w: 100.0,
            scroll_scene: 0.0,
            row_bands: vec![
                (
                    ArrangementRowKey::Track(10),
                    Rect { x: 0.0, y: 0.0, w: 100.0, h: 20.0 },
                ),
                (
                    ArrangementRowKey::Track(11),
                    Rect { x: 0.0, y: 20.0, w: 100.0, h: 20.0 },
                ),
            ],
            ..LauncherResponse::default()
        };
        let resp = ArrangementResponse { launcher, ..ArrangementResponse::default() };
        (app, resp)
    }

    /// **行と行の境目** (±5px) はその位置に新トラック (Bitwig と同じ)。境目の外は
    /// その行のセル。
    #[test]
    fn 行の境目に落とすとその位置に新トラックになる() {
        let (app, resp) = app_and_resp();
        assert_eq!(
            cell_drop_target(&app, &resp, (10.0, 21.0)),
            Some(ImportTrackTarget::NewTrack {
                slot: common::model::TrackSlot::Before(11),
                scene_index: Some(0),
            }),
        );
        for y in [26.0, 30.0] {
            let want = ImportTrackTarget::LauncherCell { track_id: 11, scene_index: 0 };
            assert_eq!(cell_drop_target(&app, &resp, (10.0, y)), Some(want), "y={y}");
        }
        // 行が 1 つも無い下の余白は「一番下」(最後の行の直後だと、それがグループの子のとき中に入る)。
        assert_eq!(
            cell_drop_target(&app, &resp, (10.0, 80.0)),
            Some(ImportTrackTarget::NewTrack { slot: common::model::TrackSlot::Bottom, scene_index: Some(0) }),
        );
    }
}
