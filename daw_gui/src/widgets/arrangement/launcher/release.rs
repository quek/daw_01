//! ランチャー帯の release 確定 — drag の結果 / ダブルクリックを [`LauncherIntent`] にして
//! `ArrangementResponse` へ移す。
//!
//! **ここでも `Song` は書かない。** 「何が起きたか」だけを返し、`AppEvent` への翻訳と
//! `AudioCommand` の送信は caller (束 D) が行う (計画書 §3 の分担)。

use super::*;
use crate::handler::launcher_carry::CarryInto;
use super::carry::Landing;
use super::clip_carry::ClipCarry;

/// `run.rs` の最後の方で呼ぶ。press が積んだ意図の回収も含めてここが唯一の出口。
pub(crate) fn commit(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    f: &ArrangementFrame<'_>,
    sessions: LauncherSessions,
    response: &mut ArrangementResponse,
) {
    // press ブロックが貯めた意図 (発火 / 停止 / 返す) を先に出す。
    {
        let state: &mut ArrangementState = ui.widget_state(f.wid);
        let pending = std::mem::take(&mut state.launcher.pending_intents);
        response.launcher.intents.extend(pending);
    }
    if let Some(sd) = sessions.released_scene_drag {
        scene_drag::commit(f, &sd, response);
    }
    if let Some(cd) = sessions.released_cell_drag {
        commit_cell_drag(app, ui, f, &cd, response);
    }
    hovered_cell(f, response);
    double_click(ui, f, response);
}

/// ポインタ下のセル (`hovered_clip` と同じ毎フレーム算出の hover state)。
fn hovered_cell(f: &ArrangementFrame<'_>, response: &mut ArrangementResponse) {
    // hover 用 (r.md #124: 別 widget のドラッグ中は出さない。 共有クリップの連動強調もここ経由)。
    if let Some((x, y)) = f.hover_pos {
        response.launcher.hovered_cell = layout::cell_at(f, x, y).map(|(k, _)| k);
    }
}

/// 空セルのダブルクリック = 空クリップ作成 / クリップ有りのダブルクリック = エディタを開く。
fn double_click(
    ui: &mut Ui<'_, AppData>,
    f: &ArrangementFrame<'_>,
    response: &mut ArrangementResponse,
) {
    // popup が開いているフレームは背景の入力を拾わない (`press::dispatch` と同じ理由 —
    // context menu は anchor の外で背景の pointer をマスクしない)。項目の連打が
    // 「空セルのダブルクリック」に化けると、押した覚えのないセルが作られる。
    if f.launcher.collapsed || ui.has_open_popups() {
        return;
    }
    let Some((cx, cy)) = ui.take_double_click_in_rect(f.launcher.grid) else {
        return;
    };
    let Some((key, rect)) = layout::cell_at(f, cx, cy) else {
        return;
    };
    // ▶ (発火ボタン) の上は「撃つ」だけの場所。**press と同じ 1 本の分割規則**
    // (`launch_hit_rect`) を通す — 通さないと、クリップを撃ち直す 2 連打が
    // そのまま `OpenCellEditor` になり、空セルの ■ を 2 度叩いて行を止める操作が
    // `CreateCell` になる (止める / 撃ち直すつもりの操作が曲の中身を変える)。
    if layout::launch_hit_rect(rect, f.style).contains(cx, cy) {
        return;
    }
    // セルを所有できない行 (マスター行 / グループ行) には作らない・開かない。
    // 落とし先 (`drop_cell_at`) と caller へ返す rect が通るのと同じ 1 本。
    if !layout::row_takes_cells(f, key.row) {
        return;
    }
    if key.is_empty() {
        response
            .launcher
            .intents
            .push(LauncherIntent::CreateCell { row: key.row, scene_index: key.scene_index });
    } else {
        response.launcher.intents.push(LauncherIntent::OpenCellEditor(key));
    }
}

// ============================================================
// セルのドラッグ
// ============================================================

fn commit_cell_drag(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    f: &ArrangementFrame<'_>,
    cd: &CellDragSession,
    response: &mut ArrangementResponse,
) {
    if !cd.moved() {
        // 短クリックは選択に格下げ (クリップの drag と同じ demote)。Mixer で掴んだものは Mixer が選ぶ。
        if cd.grip.pane == LauncherPane::Band {
            let m = cd.grip.modifiers();
            response.launcher.intents.push(LauncherIntent::SelectCell { cell: cd.primary, additive: m.ctrl && !m.shift, range: m.shift });
        }
        return;
    }
    let mode = cd.grip.mode();
    let CellLanding { moves, drops, group_drop } = cell_landing(app, f, cd);
    moves.explain(ui);
    drops.explain(ui);
    if !moves.items.is_empty() {
        let group = cd.group_lands_at(&moves.items);
        response.launcher.intents.push(LauncherIntent::MoveCells { moves: moves.items, mode });
        let select = |cell| LauncherIntent::SelectCell { cell, additive: false, range: false };
        response.launcher.intents.extend(group.map(select));
    }
    if !drops.items.is_empty() {
        response.launcher.intents.push(LauncherIntent::DropCellsToArranger { drops: drops.items, mode });
    }
    if let Some((group, to_start_beat)) = group_drop {
        let scene_id = cd.primary.scene_id;
        response.launcher.intents.push(LauncherIntent::DropSceneToArranger { scene_id, group: Some(group), to_start_beat, mode });
    }
}

/// 運んでいるセルを今の位置で離したら、この面で起きること。見た目 (`draw::cell_ghosts`) と確定が同じこれを通る。帯と
/// アレンジは重ならないので、あるのはどれか 1 つ。
pub(super) struct CellLanding {
    /// 帯のセルへ。
    pub moves: Landing<LauncherCellMove>,
    /// アレンジのレーンへ。
    pub drops: Landing<CellToClipDrop>,
    /// まとめセルをアレンジへ: `(グループ, 開始拍)`。列を丸ごと置くのと同じ並べ方にする ([`scene_drag`])。
    pub group_drop: Option<(u32, f64)>,
}

impl CellLanding {
    pub fn is_empty(&self) -> bool {
        self.moves.items.is_empty() && self.drops.items.is_empty() && self.group_drop.is_none()
    }
}

pub(super) fn cell_landing(app: &AppData, f: &ArrangementFrame<'_>, cd: &CellDragSession) -> CellLanding {
    let group_drop = cd.group().and_then(|group| Some((group, scene_drag::arranger_start(f, &cd.grip)?)));
    CellLanding { moves: plan_cell_moves(app, f, cd), drops: plan_arranger_drops(app, f, cd), group_drop }
}

/// アレンジのレーンへ運んでいるセルの **着地先** (行 + スナップ済の開始拍)。
///
/// r.md #123: ゴーストが乗っている拍にそのまま落ちる ([`cell_landing`])。ポインタがレーンの外なら空。置けない行 (種類違い /
/// グループ / マスター) に当たる分は運ばない。
/// 同じ行のセルは、列の順に前の終わりから続けて並べる (重ねると後のものが前を上書きする)。
#[must_use]
fn plan_arranger_drops(app: &AppData, f: &ArrangementFrame<'_>, cd: &CellDragSession) -> Landing<CellToClipDrop> {
    let mut out = Landing::default();
    if cd.group().is_some() {
        return out;
    }
    let Some((mx, my)) = cd.grip.at().filter(|&(x, y)| f.lanes.contains(x, y) && layout::arranger_shown(f)) else {
        return out;
    };
    let Some(target) = arrangement_row_at_y(f, my) else {
        return out;
    };
    let Some(aim) = out.aim(app, &row_keys(f), (cd.primary.row, target), CarryInto::Arranger) else {
        return out;
    };
    let start = arranger_drop_beat(f, mx, cd.grip.modifiers().alt);
    let mut cells: Vec<LauncherCellKey> = cd.cells.clone();
    cells.sort_by_key(|cell| cell.scene_index);
    let mut ends: Vec<(ArrangementRowKey, f64)> = Vec::new();
    for cell in cells {
        let Some(to_row) = out.row(app, &aim, cell.row) else {
            continue;
        };
        let to_start_beat = ends.iter().rev().find(|(row, _)| *row == to_row).map_or(start, |(_, end)| *end);
        ends.push((to_row, to_start_beat + cell_len_beats(f, cell)));
        out.items.push(CellToClipDrop { from: cell, to_row, to_start_beat });
    }
    out
}

/// セルの長さ (= アレンジへ置いたときのクリップの長さ)。
pub(super) fn cell_len_beats(f: &ArrangementFrame<'_>, cell: LauncherCellKey) -> f64 {
    f.launcher_view.rows.get(&cell.row).and_then(|row| row.cells.get(&cell.scene_id)).map_or(0.0, |c| c.len_beats)
}

/// 帯からアレンジのレーンの `x` へ落としたときの開始拍 (スナップ済み。`alt` = スナップしない)。
#[must_use]
pub(super) fn arranger_drop_beat(f: &ArrangementFrame<'_>, x: f32, alt: bool) -> f64 {
    let raw = px_to_beat(x, f.lanes.x, f.lanes.w, f.view);
    f.view.snap.snap_beat(raw, alt, f.zoom_x_px_per_beat).max(0.0)
}

/// 運んでいるセルを帯の格子で離したときの着地先 ([`carry::plan_moves`])。
fn plan_cell_moves(app: &AppData, f: &ArrangementFrame<'_>, cd: &CellDragSession) -> Landing<LauncherCellMove> {
    let target = |(x, y)| match cd.group() {
        Some(_) => layout::drop_scene_at(f, x, y).map(|scene| (cd.primary.row, scene)),
        None => layout::drop_cell_at(f, x, y).map(|at| (at.row, at.scene_index)),
    };
    match cd.grip.at().and_then(target) {
        Some(target) => carry::plan_moves(app, cd, &row_keys(f), target),
        None => Landing::default(),
    }
}

// ============================================================
// アレンジのクリップをセルへ落とす
// ============================================================

/// アレンジのクリップを、帯の格子で離したときの着地先 ([`ClipCarry::plan`])。
pub(super) fn plan_clip_drops(app: &AppData, f: &ArrangementFrame<'_>, clips: &ClipCarry) -> Landing<ClipToCellDrop> {
    let (x, y) = clips.at;
    let target = match clips.grabbed_group() {
        Some(group) => layout::drop_scene_at(f, x, y).map(|scene| (ArrangementRowKey::Track(group), scene)),
        None => layout::drop_cell_at(f, x, y).map(|at| (at.row, at.scene_index)),
    };
    target.map_or_else(Landing::default, |target| clips.plan(app, &row_keys(f), target))
}

/// セルの落とし先 (開いた帯 / Mixer) の上か。
pub(in crate::widgets::arrangement) fn is_over_cells(ui: &mut Ui<'_, AppData>, f: &ArrangementFrame<'_>, at: (f32, f32)) -> bool {
    !f.launcher.collapsed && f.launcher.pane.contains(at.0, at.1) || carry::is_over_mixer(ui, at)
}

/// アレンジのクリップを **帯か Mixer の上で離した** ら、アレンジ側の移動を取り上げ、帯の格子ならセルへの drop 意図を積む
/// (Mixer の格子は `view::mixer_cell_drag`)。`release::commit_releases` の手前で呼ぶ。
///
/// 格子の外 (帯の停止列 / 見出し、Mixer のフェーダーなど) では何も起きない。素通りさせるとアレンジ側の移動が走り、帯なら掴んだ
/// クリップが拍 0 へ飛び、Mixer なら隠れた行か新しいトラックへ移る。
pub(crate) fn take_clip_drop(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    f: &ArrangementFrame<'_>,
    released: &mut ReleasedSessions,
    response: &mut ArrangementResponse,
) {
    let Some(clips) = ClipCarry::of(released.clip_drag.as_ref(), released.automation_clip_drag.as_ref()) else {
        return;
    };
    if !is_over_cells(ui, f, clips.at) {
        return;
    }
    (released.clip_drag, released.automation_clip_drag) = (None, None);
    let landing = plan_clip_drops(app, f, &clips);
    landing.explain(ui);
    if !landing.items.is_empty() {
        let group = clips.group_lands_at(&landing.items);
        response.launcher.intents.push(LauncherIntent::DropClipsToCells { drops: landing.items, mode: clips.mode });
        let select = |(row, scene_index)| LauncherIntent::SelectCell {
            cell: LauncherCellKey { row, scene_index, scene_id: 0, clip_id: 0 },
            additive: false,
            range: false,
        };
        response.launcher.intents.extend(group.map(select));
    }
}

// ============================================================
// 行 index の写像
// ============================================================

fn row_keys(f: &ArrangementFrame<'_>) -> Vec<ArrangementRowKey> {
    f.rows.iter().map(|r| r.key).collect()
}

/// アレンジのレーン側の y にある行 (帯の格子と同じ行モデルで引く)。
fn arrangement_row_at_y(f: &ArrangementFrame<'_>, y: f32) -> Option<ArrangementRowKey> {
    if y < f.lanes.y || y >= f.lanes.y + f.lanes.h {
        return None;
    }
    f.rows
        .iter()
        .find(|r| {
            let top = layout::row_screen_top(f, r);
            y >= top && y < top + r.height
        })
        .map(|r| r.key)
}
