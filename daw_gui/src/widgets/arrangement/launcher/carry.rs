//! ランチャーのセルとシーンの見出しを掴んで運ぶ session。ランチャー帯と Mixer が **1 つを共有する** (アプリに同時に 1 つ)
//! ので、どちらで掴んでも、帯・Mixer・アレンジのどこへでも落とせる。面は「ポインタの下の行き先」を解いて、着地を描き
//! ([`mark_landed`])、離したフレームに確定する。アレンジのクリップの session はアレンジが持ち、Mixer の上にある間だけ
//! 中身を渡す ([`offer_clips`])。
//!
//! 進める・捨てるのは [`begin_frame`] だけ (面ごとに描く前と、[`end_frame`] が呼ぶ)。どの面にも着地しない所のゴーストとカーソルは
//! [`end_frame`] (root が、全部の面の後に呼ぶ)。

use daw_ui_core::WidgetId;
use daw_ui_platform::Modifiers;

use super::clip_carry::ClipCarry;
use super::*;
use super::build::arrangement_row_key;
use crate::event_launcher::LauncherRow;
use crate::handler::launcher::cells_of_group;
use crate::handler::launcher_carry::{CarryAim, CarryInto, Grabbed, settle};
use crate::view::launcher_bridge::row_of;

/// 掴んでいるポインタ (セルとシーンの見出しに共通)。
#[derive(Clone, Copy, Debug)]
pub(crate) struct Grip {
    /// 掴んだタブ (id は曲ごと)。
    project: common::protocol::ProjectKey,
    /// press の持ち主。別の widget が取ったら捨てる。
    owner: WidgetId,
    /// 掴んだ面 (動かさずに離したとき、選ぶのはこの面)。
    pub pane: LauncherPane,
    anchor: (f32, f32),
    last: (f32, f32),
    /// 押していた最後のフレームの修飾キー。release フレームでは更新しない (`drag` module doc の race)。
    held: Modifiers,
    /// ポインタが浮かぶ窓の上にある (位置が背景に届かない)。どこにも着地しない。
    hidden: bool,
    /// ポインタが Mixer の上か。
    pub over_mixer: bool,
}

impl Grip {
    /// いまのポインタの位置。浮かぶ窓の上なら `None`。
    #[must_use]
    pub(crate) fn at(&self) -> Option<(f32, f32)> {
        (!self.hidden).then_some(self.last)
    }

    /// 掴んだ所からの移動量。
    #[must_use]
    pub(crate) fn delta(&self) -> (f32, f32) {
        (self.last.0 - self.anchor.0, self.last.1 - self.anchor.1)
    }

    #[must_use]
    pub(crate) fn mode(&self) -> ClipCopyMode {
        ClipCopyMode::from_modifiers(self.held.ctrl, self.held.shift)
    }

    #[must_use]
    pub(crate) fn modifiers(&self) -> Modifiers {
        self.held
    }

    /// Esc・離したのを見られなかった・別のタブに移った。press の持ち主は離したフレームの末尾で消えるので、持ち主が違えば
    /// もう掴んでいない。
    fn gone(&self, app: &AppData, ui: &mut Ui<'_, AppData>) -> bool {
        ui.drag_cancel_requested() || ui.press_owner() != Some(self.owner) || ui.primary_idle() || self.project != app.pk()
    }

    fn follow(&mut self, pointer: &daw_ui_core::PointerFrame, mixer: Option<Rect>) {
        if pointer.primary_just_released {
            return;
        }
        self.hidden = pointer.pos.is_none();
        self.held = pointer.modifiers;
        if let Some((x, y)) = pointer.pos {
            self.last = (x, y);
            self.over_mixer = mixer.is_some_and(|r| r.contains(x, y));
        }
    }
}

/// 掴んだセル (移動 / 複製 / アレンジへの持ち出し)。
#[derive(Clone, Debug)]
pub(crate) struct CellDragSession {
    pub grip: Grip,
    /// 掴んだセル。
    pub primary: LauncherCellKey,
    /// 運ぶセル群 ([`grab_set`])。
    pub cells: Vec<LauncherCellKey>,
    /// 着地しない所でカーソルに付くゴーストの大きさ (= 掴んだ面のセル)。
    size: (f32, f32),
    /// このフレームに、どれかの面が着地を描いたか。
    landed: bool,
}

/// 掴んだセルの、面の側の分。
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
        self.moved_to(self.grip.last)
    }

    /// `at` まで来たら運んでいるか (浮かぶ窓の上の位置は `grip` に入らない)。
    #[must_use]
    pub(super) fn moved_to(&self, at: (f32, f32)) -> bool {
        let (x, y) = self.grip.anchor;
        (at.0 - x).abs() + (at.1 - y).abs() >= CELL_DRAG_SLOP_PX
    }

    /// まとめセルを掴んでいるなら、そのグループ。受け持つセルをそれぞれの行のまま運ぶ (変わるのはシーンか、アレンジの拍だけ)。
    #[must_use]
    pub(crate) fn group(&self) -> Option<u32> {
        match self.primary.row {
            ArrangementRowKey::Track(id) if self.primary.is_empty() => Some(id),
            _ => None,
        }
    }

    /// セルへ落としたときのゴーストの位置。まとめセルなら、グループの行にも出す (畳んでいると、行き先の行が見えない)。
    #[must_use]
    pub(crate) fn ghost_slots(&self, moves: &[LauncherCellMove]) -> Vec<(ArrangementRowKey, u32)> {
        let group = self.group_lands_at(moves).map(|c| (c.row, c.scene_index));
        moves.iter().map(|m| (m.to_row, m.to_scene_index)).chain(group).collect()
    }

    /// まとめセルを運んだ先のまとめセル。離した後はここを選ぶ (畳んだグループの子を選ぶと、見えない行に焦点が移る)。
    #[must_use]
    pub(crate) fn group_lands_at(&self, moves: &[LauncherCellMove]) -> Option<LauncherCellKey> {
        self.group()?;
        Some(LauncherCellKey { scene_index: moves.first()?.to_scene_index, ..self.primary })
    }
}

#[derive(Default)]
struct Slots {
    cells: Option<CellDragSession>,
    scene: Option<SceneDragSession>,
    clips: Option<ClipCarry>,
    /// Mixer の面 (出していなければ `None`)。
    mixer: Option<Rect>,
}

fn slots<'u>(ui: &'u mut Ui<'_, AppData>) -> &'u mut Slots {
    ui.widget_state::<Slots>(WidgetId::ROOT.child(b"launcher_carry"))
}

/// Mixer の面を決める。root が、どの面を描くより前に毎フレーム呼ぶ。
pub fn set_mixer_area(ui: &mut Ui<'_, AppData>, area: Rect) {
    slots(ui).mixer = (area.w > 0.0 && area.h > 0.0).then_some(area);
}

#[must_use]
pub(crate) fn is_over_mixer(ui: &mut Ui<'_, AppData>, (x, y): (f32, f32)) -> bool {
    slots(ui).mixer.is_some_and(|r| r.contains(x, y))
}

/// 面を描く前に呼ぶ (同じフレームに何度呼んでも同じ): 終わった掴みを捨て、残りを進める。
pub fn begin_frame(app: &AppData, ui: &mut Ui<'_, AppData>) {
    let (cells, scene) = (slots(ui).cells.as_ref().map(|d| d.grip), slots(ui).scene.map(|d| d.grip));
    if cells.is_some_and(|g| g.gone(app, ui)) {
        slots(ui).cells = None;
    }
    if scene.is_some_and(|g| g.gone(app, ui)) {
        slots(ui).scene = None;
    }
    let pointer = ui.pointer();
    let Slots { cells, scene, mixer, .. } = slots(ui);
    for grip in cells.iter_mut().map(|d| &mut d.grip).chain(scene.iter_mut().map(|d| &mut d.grip)) {
        grip.follow(&pointer, *mixer);
    }
}

/// 全部の面の後に 1 回: 運んでいる間のカーソルと、どの面にも着地しない所のゴースト。
pub fn end_frame(app: &AppData, ui: &mut Ui<'_, AppData>) {
    // 掴んだ後にどの面も描かれなくなっても、離しと Esc で終える。
    begin_frame(app, ui);
    if ui.pointer().primary_just_released {
        return;
    }
    if slots(ui).cells.is_some() || slots(ui).scene.is_some_and(|d| d.moved()) {
        ui.set_cursor(CursorIcon::Move);
    }
    let Some(d) = slots(ui).cells.as_mut() else {
        return;
    };
    let landed = std::mem::take(&mut d.landed);
    let d = d.clone();
    let Some((x, y)) = d.grip.at().filter(|_| d.moved() && !landed) else {
        return;
    };
    let (w, h) = d.size;
    let rect = Rect { x: x - w * 0.5, y: y - h * 0.5, w, h };
    let (fill, border) = ghost_style(&ArrangementStyle::from_theme(&app.theme), d.grip.mode());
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

/// press フレームに呼ぶ。`owner` が press を持つ。
fn grip(app: &AppData, ui: &mut Ui<'_, AppData>, owner: WidgetId, pane: LauncherPane) -> Option<Grip> {
    let pointer = ui.pointer();
    let pos = pointer.pos?;
    ui.claim_press(owner);
    Some(Grip {
        project: app.pk(),
        owner,
        pane,
        anchor: pos,
        last: pos,
        held: pointer.modifiers,
        hidden: false,
        over_mixer: pane == LauncherPane::Mixer,
    })
}

/// セルを掴む。
pub(crate) fn grab(app: &AppData, ui: &mut Ui<'_, AppData>, g: Grab) {
    let Grab { owner, pane, primary, cells, size } = g;
    if let Some(grip) = grip(app, ui, owner, pane) {
        slots(ui).cells = Some(CellDragSession { grip, primary, cells, size, landed: false });
    }
}

/// シーンの見出しを掴む。
pub(crate) fn grab_scene(app: &AppData, ui: &mut Ui<'_, AppData>, owner: WidgetId, pane: LauncherPane, scene_id: u32) {
    if let Some(grip) = grip(app, ui, owner, pane) {
        slots(ui).scene = Some(SceneDragSession { grip, scene_id });
    }
}

/// いま掴んでいるセル (離したフレームも含む。離したかは `primary_just_released`)。
#[must_use]
pub(crate) fn current(ui: &mut Ui<'_, AppData>) -> Option<CellDragSession> {
    slots(ui).cells.clone()
}

/// いま掴んでいるシーンの見出し ([`current`] と同じ)。
#[must_use]
pub(crate) fn current_scene(ui: &mut Ui<'_, AppData>) -> Option<SceneDragSession> {
    slots(ui).scene
}

/// このフレームの着地を面が描いた。
pub(crate) fn mark_landed(ui: &mut Ui<'_, AppData>) {
    if let Some(d) = &mut slots(ui).cells {
        d.landed = true;
    }
}

/// セルの掴みを捨てる (別のタブへの持ち込みに変わったとき)。
pub(crate) fn clear(ui: &mut Ui<'_, AppData>) {
    slots(ui).cells = None;
}

/// アレンジが、Mixer の上まで運んでいるクリップを渡す (毎フレーム。運んでいなければ `None`)。
pub(crate) fn offer_clips(ui: &mut Ui<'_, AppData>, clips: Option<ClipCarry>) {
    slots(ui).clips = clips;
}

/// [`offer_clips`] を受け取る。
#[must_use]
pub(crate) fn take_clips(ui: &mut Ui<'_, AppData>) -> Option<ClipCarry> {
    slots(ui).clips.take()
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

/// 空のセル `primary` がまとめセルなら、掴んだときに運ぶセル (畳んで見えない子の分も)。運ぶものが無ければ空。
#[must_use]
pub(crate) fn group_set(song: &common::model::Song, primary: LauncherCellKey) -> Vec<LauncherCellKey> {
    use crate::event_launcher::LauncherCellKey as Model;
    let ArrangementRowKey::Track(group) = primary.row else { return Vec::new() };
    if !song.track_is_pure_group(group) {
        return Vec::new();
    }
    let key = |cell| match cell {
        Model::Track(k) => Some(LauncherCellKey { row: ArrangementRowKey::Track(k.track_id), clip_id: k.clip_id, ..primary }),
        Model::Lane(_) => None,
    };
    cells_of_group(song, group, primary.scene_id).into_iter().filter_map(key).collect()
}

/// 離したときの着地先。ゴーストと確定が同じものを通る。
#[derive(Debug)]
pub(crate) struct Landing<T> {
    pub items: Vec<T>,
    /// 値の範囲が分からないレーンのせいで、運べないものがある。
    unknown_scale: bool,
}

impl<T> Default for Landing<T> {
    fn default() -> Self {
        Self { items: Vec::new(), unknown_scale: false }
    }
}

impl<T> Landing<T> {
    /// 行 `from` のものを `to` へ運べるか。運べない理由を覚える。
    fn accepts(&mut self, app: &AppData, from: LauncherRow, to: LauncherRow, into: CarryInto) -> bool {
        self.unknown_scale |= app.lacks_scale_between(from, to);
        app.can_carry(from, to, into)
    }

    /// `grabbed` を掴んで `target` の行へ運ぶ。面は `rows` = 自分の行の並びだけを渡す。`None` = 掴んだもの自身を置けないので、
    /// 何も運ばない。
    pub(super) fn aim(
        &mut self,
        app: &AppData,
        rows: &[ArrangementRowKey],
        (grabbed, target): (ArrangementRowKey, ArrangementRowKey),
        into: CarryInto,
    ) -> Option<Aim> {
        let (grabbed, target) = (row_of(grabbed), row_of(target));
        self.unknown_scale |= app.lacks_scale_between(grabbed, target);
        let rows = rows.iter().map(|r| row_of(*r)).collect();
        let carry = app.aim_carry(rows, Grabbed::Row(grabbed), target, into)?;
        Some(Aim { grabbed, carry, into })
    }

    /// 一緒に運ぶ `row` のものの行き先。
    pub(super) fn row(&mut self, app: &AppData, aim: &Aim, row: ArrangementRowKey) -> Option<ArrangementRowKey> {
        let row = row_of(row);
        let to = aim.carry.land_row(aim.grabbed, row)?;
        self.accepts(app, row, to, aim.into).then(|| arrangement_row_key(to))
    }

    /// 行を動かさずに運ぶ `row` のものの行き先 (グループの行の帯)。
    pub(super) fn own_row(&mut self, app: &AppData, row: ArrangementRowKey, into: CarryInto) -> Option<ArrangementRowKey> {
        self.accepts(app, row_of(row), row_of(row), into).then_some(row)
    }

    /// 離したフレームに呼ぶ: 運べない分があれば、理由を知らせる。
    pub(crate) fn explain(&self, ui: &mut Ui<'_, AppData>) {
        if self.unknown_scale {
            ui.push_edit(Edit::mutate(AppData::say_unknown_scale));
        }
    }
}

/// 掴んだものと指した行 ([`Landing::aim`])。
pub(super) struct Aim {
    grabbed: LauncherRow,
    carry: CarryAim,
    into: CarryInto,
}

/// 格子のセル `target` の上で離したときの着地先。面は `rows` = 自分の行の並びだけを渡す。
///
/// 掴んだセルが指した所へ行き、残りは相対の位置を保つ。置けない分と、残るセルに重なる分は運ばない (元の所に残る。
/// 判断は `handler::launcher_carry`)。掴んだセル自身が置けないなら空。最初のシーンより手前へはみ出すときは、全体をまとめて
/// 止める (1 件ずつ詰めると、別々のセルが同じ所に重なって消える)。まとめセルは行を動かさず、`target` のシーンだけを見る。
#[must_use]
pub(crate) fn plan_moves(
    app: &AppData,
    cd: &CellDragSession,
    rows: &[ArrangementRowKey],
    target: (ArrangementRowKey, u32),
) -> Landing<LauncherCellMove> {
    let mut out = Landing::default();
    let aim = if cd.group().is_some() {
        None
    } else if let Some(aim) = out.aim(app, rows, (cd.primary.row, target.0), CarryInto::Cells) {
        Some(aim)
    } else {
        return out;
    };
    let first = cd.cells.iter().map(|c| i64::from(c.scene_index)).min().unwrap_or(0);
    let shift = (i64::from(target.1) - i64::from(cd.primary.scene_index)).max(-first);
    let mut land = |cell: &LauncherCellKey| {
        let to_row = aim.as_ref().map_or(Some(cell.row), |aim| out.row(app, aim, cell.row))?;
        let scene = u32::try_from(i64::from(cell.scene_index) + shift).ok()?;
        (!app.cell_is_recording(row_of(to_row), scene as usize)).then_some((to_row, scene))
    };
    let slots: Vec<_> = cd.cells.iter().map(|c| ((c.row, c.scene_index), land(c))).collect();
    let lands = settle(&slots);
    for ((from, (_, to)), lands) in cd.cells.iter().zip(slots).zip(lands) {
        if let Some((to_row, to_scene_index)) = to.filter(|_| lands) {
            out.items.push(LauncherCellMove { from: *from, to_row, to_scene_index });
        }
    }
    out
}
