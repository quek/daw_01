//! ランチャー帯の drag 継続 (`advance`) と session の take。
//!
//! **`last_mouse` は release フレームでは更新しない。** winit は release で
//! `pointer.pos` を press 位置へ巻き戻すことがあり、そのまま上書きすると移動量が 0 に
//! なって「元に戻る」ように見える (アレンジ側の全 session と同じ規約)。
//! `last_ctrl` / `last_shift` も同じ理由で release フレームは据え置く
//! (`ModifiersChanged` が `MouseInput(Released)` より先に届く race)。

use super::*;

/// drag 継続 + 帯の view 状態 (幅 / 列幅 / 横スクロール) の per-frame 反映。
pub(crate) fn advance(ui: &mut Ui<'_, AppData>, f: &ArrangementFrame<'_>) {
    update_sessions(ui, f);
    emit_pane_width(ui, f);
    emit_col_width(ui, f);
    zoom_cols(ui, f);
    scroll_scenes(ui, f);
}

/// `Ctrl` + ホイールで列幅を横ズームする (アレンジの `Ctrl` + ホイール = 横ズームと同じ語彙、
/// 同じ係数)。マウス直下の列を anchor に `scroll_scene` を同フレームで補正し、指している
/// 列が画面上で動かない。`scroll_scenes` より先に呼び、`Ctrl` 中のホイールはここが消費する。
fn zoom_cols(ui: &mut Ui<'_, AppData>, f: &ArrangementFrame<'_>) {
    if !f.pointer.modifiers.ctrl || f.launcher.collapsed || f.launcher.col_w <= 0.0 {
        return;
    }
    let Some((px, py)) = f.pointer.pos else { return };
    if !f.launcher.pane.contains(px, py) {
        return;
    }
    let (_, dy) = ui.take_scroll_in_rect(f.launcher.pane);
    if dy.abs() <= 0.0 {
        return;
    }
    let col_w = f.launcher.col_w;
    let next_w = (col_w * (dy * 0.0015).exp()).clamp(MIN_COL_W, MAX_COL_W);
    if (next_w - col_w).abs() < 1e-3 {
        return;
    }
    // 格子の左端からの距離を列数に直し、新しい列幅でも同じ列が同じ x に来る scroll を求める。
    let mouse_cols = (px - f.launcher.grid.x).max(0.0);
    let scene_at_mouse = f.launcher.scroll_scene + mouse_cols / col_w;
    let next_scroll = (scene_at_mouse - mouse_cols / next_w).clamp(0.0, MAX_SCROLL_SCENES);
    ui.push_edit(Edit::mutate(move |app: &mut AppData| {
        app.cur.view.look.launcher_scene_col_w = next_w;
        app.cur.view.look.launcher_scroll_scene = next_scroll;
    }));
}

fn update_sessions(ui: &mut Ui<'_, AppData>, f: &ArrangementFrame<'_>) {
    let is_release = f.pointer.primary_just_released;
    let Some(pos) = f.pointer.pos else { return };
    let m = f.pointer.modifiers;
    let state: &mut ArrangementState = ui.widget_state(f.wid);
    let s = &mut state.launcher;
    if is_release {
        return;
    }
    if let Some(d) = s.cell_drag.as_mut() {
        d.last_mouse = pos;
        d.last_ctrl = m.ctrl;
        d.last_shift = m.shift;
        d.last_alt = m.alt;
    }
    if let Some(d) = s.scene_reorder.as_mut() {
        d.last_mouse = pos;
        d.last_ctrl = m.ctrl;
        d.last_shift = m.shift;
    }
}

/// 帯幅 drag の per-frame 反映。**端まで寄せたらレイアウトそのものを切り替える**
/// (左端 = アレンジのみ / 右端 = ランチャーのみ、計画書 Q5)。
///
/// **「表示に使う幅」と「『両方』として覚える幅」を分ける。** ポインタは掴み代
/// ([`layout::pane_w_bounds`]) まで連続に追従するが、`ui_prefs.launcher_width` へ書くのは
/// 両側が実用幅で収まる範囲 ([`layout::both_pane_w_bounds`]) に居るあいだだけ。
/// 分けないと、端まで引く途中の「格子が 1 列も入らない幅」で最後の書き込みが起き、
/// `Tab` で「両方」へ戻したとき掴み代だけの帯が出る (計画書 Q5-b の
/// 「『両方』の比率は覚えている」が成り立たない)。
fn emit_pane_width(ui: &mut Ui<'_, AppData>, f: &ArrangementFrame<'_>) {
    let Some((px, _)) = f.pointer.pos else { return };
    if f.pointer.primary_just_released {
        return;
    }
    let avail = (f.rect.w - f.header_w).max(1.0);
    let (lo, hi) = layout::pane_w_bounds(avail);
    let mut emit: Option<f32> = None;
    {
        let state: &mut ArrangementState = ui.widget_state(f.wid);
        if let Some(d) = state.launcher.pane_width_drag.as_mut() {
            let next = (d.anchor_pane_w + (px - d.anchor_mouse_x)).clamp(lo, hi);
            if (next - d.last_emitted_w).abs() >= 0.5 {
                d.last_emitted_w = next;
                emit = Some(next);
            }
        }
    }
    let Some(next) = emit else { return };
    let (both_lo, both_hi) = layout::both_pane_w_bounds(avail);
    // 「両方」として成立しない幅まで引いたら、その時点で端へ吸着する
    // (`|| next <= lo + 1.0` は窓が狭くて両側の最低幅を取れないときの退化ケース)。
    let layout = if next < both_lo || next <= lo + 1.0 {
        LauncherLayout::ArrangerOnly
    } else if next > both_hi || next >= hi - 1.0 {
        LauncherLayout::LauncherOnly
    } else {
        LauncherLayout::Both
    };
    ui.push_edit(Edit::mutate(move |app: &mut AppData| {
        app.cur.view.look.launcher_layout = layout;
        if layout == LauncherLayout::Both {
            app.cur.view.look.launcher_width = next;
        }
    }));
}

/// 列幅 drag の per-frame 反映 (全列共通)。
fn emit_col_width(ui: &mut Ui<'_, AppData>, f: &ArrangementFrame<'_>) {
    let Some((px, _)) = f.pointer.pos else { return };
    if f.pointer.primary_just_released {
        return;
    }
    let mut emit: Option<f32> = None;
    {
        let state: &mut ArrangementState = ui.widget_state(f.wid);
        if let Some(d) = state.launcher.col_width_drag.as_mut() {
            let next =
                (d.anchor_col_w + (px - d.anchor_mouse_x)).clamp(MIN_COL_W, MAX_COL_W);
            if (next - d.last_emitted_w).abs() >= 0.5 {
                d.last_emitted_w = next;
                emit = Some(next);
            }
        }
    }
    let Some(next) = emit else { return };
    ui.push_edit(Edit::mutate(move |app: &mut AppData| {
        app.cur.view.look.launcher_scene_col_w = next;
    }));
}

/// `Shift` + ホイール、または横ホイール軸 (チルト / トラックパッド水平) で列を横スクロールする。
///
/// **`Shift` を押していない縦ホイールは消費しない** — 素の縦ホイールは行の縦スクロール
/// (`release::commit_releases` の wheel ブロックが `header_pane ∪ 帯 ∪ lanes` で拾う) で、
/// 帯の上でも行が動くのが正しい。アレンジ側の `Shift` = 横スクロールと同じ語彙。
/// 修飾なしのときは横成分だけ消費し (`take_scroll_x_in_rect`)、縦成分は行スクロールへ残す。
fn scroll_scenes(ui: &mut Ui<'_, AppData>, f: &ArrangementFrame<'_>) {
    if f.launcher.collapsed || f.launcher.col_w <= 0.0 {
        return;
    }
    let Some((px, py)) = f.pointer.pos else { return };
    if !f.launcher.pane.contains(px, py) {
        return;
    }
    let delta = if f.pointer.modifiers.shift {
        let (dx, dy) = ui.take_scroll_in_rect(f.launcher.pane);
        // 横成分があればそれを、無ければ縦成分を横へ倒す (ホイールしか無いマウス用)。
        // 向きはアレンジの Shift+ホイール (`scroll_beat_raw - dy * ...`: ホイール上 = 手前 /
        // 左へ) と同じ。旧実装は `-dy` で逆向きだった。
        if dx.abs() > 0.0 { dx } else { dy }
    } else {
        ui.take_scroll_x_in_rect(f.launcher.pane)
    };
    if delta.abs() <= 0.0 {
        return;
    }
    let cur = f.launcher.scroll_scene;
    // 右にはプレースホルダ列が (実シーンの数に関係なく) 並んでいるので、上限は実シーン数
    // ではなく列の上限。旧実装は `scenes.len()` で止めていたため、帯が狭いと「最初の空き列が
    // 左端に来た」ところで止まり、その先の空き列 (実シーン 4 本なら Scene 21 など) へ
    // 一切届かなかった。
    let next = (cur - delta / f.launcher.col_w).clamp(0.0, MAX_SCROLL_SCENES);
    if (next - cur).abs() < 1e-4 {
        return;
    }
    ui.push_edit(Edit::mutate(move |app: &mut AppData| {
        app.cur.view.look.launcher_scroll_scene = next;
    }));
}

/// シーン並べ替えの落とし先 (表示 index)。**overlay の指標線と commit が同じこの 1 本を通る**
/// ので、線が指す位置と着地位置が必ず一致する。
#[must_use]
pub(super) fn drop_scene_index(f: &ArrangementFrame<'_>, x: f32) -> usize {
    let n = f.launcher_view.scenes.len();
    if n == 0 {
        return 0;
    }
    let l = &f.launcher;
    // 列の**中心**を境に着地先を決める (中心より右なら 1 つ右の列)。
    // `Song::move_scene` は remove → insert なので、指標線を「列の左端」に出す
    // だけだと右方向のドラッグで 1 列ずれて着地する。
    let rel = ((x - l.grid.x) / l.col_w.max(1.0) + l.scroll_scene).max(0.0);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let raw = (rel + 0.5).floor() as usize;
    raw.min(n.saturating_sub(1))
}

/// session の overlay 用スナップショットと release take。
pub(crate) fn take(ui: &mut Ui<'_, AppData>, f: &ArrangementFrame<'_>) -> LauncherSessions {
    let released = f.pointer.primary_just_released;
    let state: &mut ArrangementState = ui.widget_state(f.wid);
    let s = &mut state.launcher;
    let mut out = LauncherSessions {
        live_cell_drag: s.cell_drag.clone(),
        live_scene_reorder: s.scene_reorder,
        // 押下中の見た目に使うので **take せず覗くだけ** (take は release 時のみ)。
        live_held_button: s.held_button,
        ..LauncherSessions::default()
    };
    if released {
        out.released_cell_drag = s.cell_drag.take();
        out.released_scene_reorder = s.scene_reorder.take();
        out.released_button = s.held_button.take();
        // 幅 / 列幅は per-frame で最終値まで書き終わっているので take して捨てるだけ
        // (アレンジの `header_resize_drag` / `track_row_resize_drag` と同 idiom)。
        s.pane_width_drag = None;
        s.col_width_drag = None;
    }
    out
}
