//! ランチャーのセルを掴んで運ぶ session。ランチャー帯と Mixer の格子が **1 つを共有する** (アプリに同時に 1 つ) ので、
//! どちらで掴んでも、帯・格子・アレンジのレーンのどこへでも落とせる。面は「ポインタの下の行き先」を解いて、着地を
//! 描き ([`mark_landed`])、離したフレームに確定する。
//!
//! 進める・捨てるのは [`begin_frame`] だけ (面ごとに描く前と、[`end_frame`] が呼ぶ)。どの面にも着地しない所のゴーストとカーソルは
//! [`end_frame`] (root が、全部の面の後に呼ぶ)。

use daw_ui_core::WidgetId;
use daw_ui_platform::Modifiers;

use super::*;
use crate::handler::launcher_carry::{CarryInto, settle};
use crate::view::launcher_bridge::row_of;

/// 掴んだセル (移動 / 複製 / アレンジへの持ち出し)。
#[derive(Clone, Debug)]
pub(crate) struct CellDragSession {
    /// 掴んだタブ (セルの id は曲ごと)。
    project: common::protocol::ProjectKey,
    /// press の持ち主。別の widget が取ったら捨てる。
    owner: WidgetId,
    /// 掴んだ面 (動かさずに離したとき、選ぶのはこの面)。
    pub pane: LauncherPane,
    /// 掴んだセル。
    pub primary: LauncherCellKey,
    /// 運ぶセル群 ([`grab_set`])。
    pub cells: Vec<LauncherCellKey>,
    /// 着地しない所でカーソルに付くゴーストの大きさ (= 掴んだ面のセル)。
    size: (f32, f32),
    pub anchor_mouse: (f32, f32),
    pub last_mouse: (f32, f32),
    /// 押していた最後のフレームの修飾キー。release フレームでは更新しない (`drag` module doc の race)。
    held: Modifiers,
    /// このフレームに、どれかの面が着地を描いたか。
    landed: bool,
    /// ポインタが Mixer の上か (Mixer が書く。[`set_over_mixer`])。
    pub over_mixer: bool,
}

/// [`CellDragSession::begin`] の、掴んだ面の側の分。
pub(crate) struct Grab {
    pub owner: WidgetId,
    pub pane: LauncherPane,
    pub primary: LauncherCellKey,
    pub cells: Vec<LauncherCellKey>,
    pub size: (f32, f32),
}

impl CellDragSession {
    /// クリックでなく運んでいるか。
    #[must_use]
    pub(crate) fn moved(&self) -> bool {
        let (dx, dy) = (self.last_mouse.0 - self.anchor_mouse.0, self.last_mouse.1 - self.anchor_mouse.1);
        dx.abs() + dy.abs() >= CELL_DRAG_SLOP_PX
    }

    #[must_use]
    pub(crate) fn mode(&self) -> ClipCopyMode {
        ClipCopyMode::from_modifiers(self.held.ctrl, self.held.shift)
    }

    #[must_use]
    pub(crate) fn modifiers(&self) -> Modifiers {
        self.held
    }
}

#[derive(Default)]
struct Slot(Option<CellDragSession>);

fn slot<'u>(ui: &'u mut Ui<'_, AppData>) -> &'u mut Option<CellDragSession> {
    &mut ui.widget_state::<Slot>(WidgetId::ROOT.child(b"launcher_cell_carry")).0
}

/// 面を描く前に呼ぶ (同じフレームに何度呼んでも同じ): Esc・離したのを見られなかった掴み・前のフレームに離した掴みを
/// 捨て、残りを進める。press の持ち主は離したフレームの末尾で消えるので、持ち主が違えばもう掴んでいない。
pub fn begin_frame(app: &AppData, ui: &mut Ui<'_, AppData>) {
    let Some(owner) = slot(ui).as_ref().map(|d| d.owner) else {
        return;
    };
    let pointer = ui.pointer();
    let gone = ui.drag_cancel_requested() || ui.press_owner() != Some(owner) || ui.primary_idle();
    let slot = slot(ui);
    if gone || slot.as_ref().is_some_and(|d| d.project != app.pk()) {
        *slot = None;
    }
    let Some(d) = slot else {
        return;
    };
    if !pointer.primary_just_released && let Some(pos) = pointer.pos {
        (d.last_mouse, d.held) = (pos, pointer.modifiers);
    }
}

/// 全部の面の後に 1 回: 運んでいる間のカーソルと、どの面にも着地しない所のゴースト。
pub fn end_frame(app: &AppData, ui: &mut Ui<'_, AppData>) {
    // 掴んだ後にどの面も描かれなくなっても、離しと Esc で終える。
    begin_frame(app, ui);
    let released = ui.pointer().primary_just_released;
    let Some(d) = slot(ui).as_mut().filter(|_| !released) else {
        return;
    };
    let landed = std::mem::take(&mut d.landed);
    let d = d.clone();
    ui.set_cursor(CursorIcon::Move);
    if !d.moved() || landed {
        return;
    }
    let (w, h) = d.size;
    let rect = Rect { x: d.last_mouse.0 - w * 0.5, y: d.last_mouse.1 - h * 0.5, w, h };
    let (fill, border) = ghost_style(&ArrangementStyle::from_theme(&app.theme), d.mode());
    ui.push_rect(ghost_rect(rect, fill, border, None));
}

/// ドラッグ中のゴーストの `(塗り, 縁)`。運び方 (移動 / リンク複製 / 独立複製) で
/// 色が変わるのはアレンジのクリップドラッグと同じ語彙。
#[must_use]
pub(crate) fn ghost_style(style: &ArrangementStyle, mode: ClipCopyMode) -> (Color, Color) {
    let (fill, border) = match mode {
        ClipCopyMode::Move => (style.clip_selected_fill, style.clip_selected_border),
        ClipCopyMode::CloneLinked => (style.clip_clone_linked_fill, style.clip_clone_linked_border),
        ClipCopyMode::CloneIndependent => (style.clip_clone_indep_fill, style.clip_clone_indep_border),
    };
    (fill.with_alpha(DRAG_PREVIEW_FILL_ALPHA), border)
}

/// ゴースト 1 つ。
#[must_use]
pub(crate) fn ghost_rect(rect: Rect, fill: Color, border: Color, clip_rect: Option<Rect>) -> RectCommand {
    RectCommand { rect, fill, border, border_width: 1.0, radius: [CELL_RADIUS; 4], clip_rect }
}

/// 掴む。press フレームに呼ぶ。
pub(crate) fn grab(project: common::protocol::ProjectKey, ui: &mut Ui<'_, AppData>, g: Grab) {
    let pointer = ui.pointer();
    let Some(pos) = pointer.pos else { return };
    ui.claim_press(g.owner);
    let Grab { owner, pane, primary, cells, size } = g;
    let held = pointer.modifiers;
    *slot(ui) = Some(CellDragSession { project, owner, pane, primary, cells, size, anchor_mouse: pos, last_mouse: pos, held, landed: false, over_mixer: pane == LauncherPane::Mixer });
}

/// いまの掴み (離したフレームも含む。離したかは `primary_just_released`)。
#[must_use]
pub(crate) fn current(ui: &mut Ui<'_, AppData>) -> Option<CellDragSession> {
    slot(ui).clone()
}

/// このフレームの着地を面が描いた。
pub(crate) fn mark_landed(ui: &mut Ui<'_, AppData>) {
    if let Some(d) = slot(ui) {
        d.landed = true;
    }
}

/// ポインタが Mixer の上か。Mixer を描くたびに書く。
pub(crate) fn set_over_mixer(ui: &mut Ui<'_, AppData>, over: bool) {
    if let Some(d) = slot(ui) {
        d.over_mixer = over;
    }
}

/// 掴みを捨てる (別のタブへの持ち込みに変わったとき)。
pub(crate) fn clear(ui: &mut Ui<'_, AppData>) {
    *slot(ui) = None;
}

/// `primary` を掴んだときに運ぶセル: 選択に入っていれば選択の全部 (面に出ている行のもの)、なければ 1 つ。
///
/// 並びは (行の表示順, シーンの順) で決まる。handler は同じ行 / 列を通る移動をこの順に当てるので、`HashMap` の走査順に
/// すると、同じ操作でもセルが消えたり残ったりする。`clip_at` = (行, シーン id) のセルのクリップ id。
pub(crate) fn grab_set(
    primary: LauncherCellKey,
    rows: impl Iterator<Item = ArrangementRowKey>,
    scenes: &[LauncherSceneView],
    clip_at: impl Fn(ArrangementRowKey, u32) -> Option<u32>,
    selected: impl Fn(crate::event_launcher::LauncherCellKey) -> bool,
) -> Vec<LauncherCellKey> {
    let selected = |c: &LauncherCellKey| c.model_key().is_some_and(&selected);
    if !selected(&primary) {
        return vec![primary];
    }
    let mut out = Vec::new();
    for row in rows {
        for (scene_index, scene) in (0..).zip(scenes) {
            let key = |clip_id| LauncherCellKey { row, scene_index, scene_id: scene.id, clip_id };
            out.extend(clip_at(row, scene.id).map(key).filter(&selected));
        }
    }
    out
}

/// 格子のセル `target` の上で離したときの着地先。面は `rows` = 自分の行の並びだけを渡す。
///
/// 掴んだセルが指した所へ行き、残りは相対の位置を保つ。置けない分と、残るセルに重なる分は運ばない (元の所に残る。
/// 判断は `handler::launcher_carry`)。掴んだセル自身が置けないなら空。最初のシーンより手前へはみ出すときは、全体をまとめて
/// 止める (1 件ずつ詰めると、別々のセルが同じ所に重なって消える)。
///
/// **見た目 (ゴースト) と確定の両方がこの 1 本を通る。**
#[must_use]
pub(crate) fn plan_moves(
    app: &AppData,
    cd: &CellDragSession,
    rows: &[ArrangementRowKey],
    target: (ArrangementRowKey, u32),
) -> Vec<LauncherCellMove> {
    let index_of = |row: ArrangementRowKey| rows.iter().position(|r| *r == row);
    let accepts = |from, to| app.can_carry(row_of(from), row_of(to), CarryInto::Cells);
    let (Some(base), Some(anchor)) = (index_of(target.0), index_of(cd.primary.row)) else {
        return Vec::new();
    };
    if !accepts(cd.primary.row, target.0) {
        return Vec::new();
    }
    let first = cd.cells.iter().map(|c| i64::from(c.scene_index)).min().unwrap_or(0);
    let shift = (i64::from(target.1) - i64::from(cd.primary.scene_index)).max(-first);
    let land = |cell: &LauncherCellKey| {
        let to_row = *rows.get((index_of(cell.row)? + base).checked_sub(anchor)?)?;
        let to_scene_index = u32::try_from(i64::from(cell.scene_index) + shift).ok()?;
        accepts(cell.row, to_row).then_some((to_row, to_scene_index))
    };
    let slots: Vec<_> = cd.cells.iter().map(|c| ((c.row, c.scene_index), land(c))).collect();
    let lands = settle(&slots);
    let mut moves = Vec::with_capacity(slots.len());
    for ((from, (_, to)), lands) in cd.cells.iter().zip(slots).zip(lands) {
        if let Some((to_row, to_scene_index)) = to.filter(|_| lands) {
            moves.push(LauncherCellMove { from: *from, to_row, to_scene_index });
        }
    }
    moves
}

/// 運んだものを `to` (指した行) で離したのに、値の範囲が分からないレーンのせいで運べない分があれば、理由を知らせる。
pub(crate) fn explain_refusal(app: &AppData, ui: &mut Ui<'_, AppData>, cd: &CellDragSession, to: ArrangementRowKey) {
    if cd.cells.iter().any(|c| app.lacks_scale_between(row_of(c.row), row_of(to))) {
        ui.push_edit(Edit::mutate(AppData::say_unknown_scale));
    }
}
