//! handler::launcher_scenes — シーン (列) の選択と並べ替え。

use crate::app::EditSurface;
use crate::state::AppData;
use crate::widgets::select_modifier::SelectModifier;

/// 並び `order` のうち `ids` を、いまの順のままひとまとめにして境目 `gap` (`0..=order.len()`、動かす前の番号) へ
/// 移した並び。運んでいる途中の判定と確定が同じこの 1 本を通る。
#[must_use]
pub(crate) fn moved_order(order: &[u32], ids: &[u32], gap: usize) -> Vec<u32> {
    let (before, after) = order.split_at(gap.min(order.len()));
    let rest = |part: &[u32]| part.iter().copied().filter(|id| !ids.contains(id)).collect::<Vec<_>>();
    let moving = order.iter().copied().filter(|id| ids.contains(id)).collect();
    [rest(before), moving, rest(after)].concat()
}

impl AppData {
    /// シーン見出しの click による列選択 (無修飾 = 置換 / Ctrl = トグル / Shift = 範囲)。
    ///
    /// **セルの選択は落とす。** 列とセルはインスペクタの同じ面 (ローンチ) を使うので、
    /// 両方が非空だと「セルの設定」と「列の設定」が同時に出て、どちらを触っているのか
    /// 分からなくなる (`SelectionState::selected_scene_ids` の doc)。
    ///
    /// 範囲は表示順の連続区間 (トラック / セクションと同じ 1 次元の面)。
    pub fn select_scene(&mut self, scene_id: u32, modifier: SelectModifier) {
        let order = self.scene_ids();
        if !order.contains(&scene_id) {
            return;
        }
        let anchor = self.cur.selection.scene_anchor;
        let next = modifier.resolve(&self.cur.selection.selected_scene_ids, scene_id, || {
            let a = anchor?;
            crate::widgets::select_modifier::range_ordered(&order, a, scene_id)
        });
        self.cur.selection.selected_scene_ids = next;
        if modifier.updates_anchor() {
            self.cur.selection.scene_anchor = Some(scene_id);
        }
        if self.cur.selection.selected_scene_ids.is_empty() {
            self.drop_scenes_tag();
            return;
        }
        // **直近確定面を列へ移す** ([[feedback_selection_action_last_wins]])。
        // これを書かないと、列を選んでも `last_edit_select` が前の面 (アレンジの
        // 範囲など) を指したままになり、続く Delete がそちらを消す。
        self.cur.selection.last_edit_select = Some(crate::app::EditSurface::Scenes);
        // 列を選んだらセル側は空にする (上記の排他)。
        self.drop_cell_selection();
    }

    /// 全部の列を選ぶ (`Ctrl+A`)。
    pub fn select_all_scenes(&mut self) {
        self.cur.selection.selected_scene_ids = self.scene_ids();
        self.cur.selection.last_edit_select = Some(EditSurface::Scenes);
        self.drop_cell_selection();
    }

    /// 列の選択を捨てる (`Esc`)。
    pub(crate) fn drop_scene_selection(&mut self) {
        self.cur.selection.selected_scene_ids.clear();
        self.cur.selection.scene_anchor = None;
        self.drop_scenes_tag();
    }

    /// 列の選択が空になったら、自分が立てたタグだけ降ろす (`select_track` と同じ作法)。残すと `edit_surface` が
    /// 「タグはあるが面は空」で `None` を返し続け、Delete が無反応になる。
    fn drop_scenes_tag(&mut self) {
        if self.cur.selection.last_edit_select == Some(EditSurface::Scenes) {
            self.cur.selection.last_edit_select = None;
        }
    }

    /// 列 `scene_ids` を、並び順のままひとまとめにして境目 `gap` へ動かす ([`moved_order`]、見出しのドラッグ)。
    pub fn move_scenes(&mut self, scene_ids: &[u32], gap: usize) {
        let order = self.scene_ids();
        let next = moved_order(&order, scene_ids, gap);
        self.edit_song_checked(|song| {
            if next == order {
                return false;
            }
            song.scenes.sort_by_key(|s| next.iter().position(|id| *id == s.id));
            true
        });
    }
}
