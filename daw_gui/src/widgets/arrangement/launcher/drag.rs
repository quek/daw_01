//! ランチャー帯の drag 継続 (`advance`) と session の take。
//!
//! **`last_mouse` は release フレームでは更新しない。** winit は release で
//! `pointer.pos` を press 位置へ巻き戻すことがあり、そのまま上書きすると移動量が 0 に
//! なって「元に戻る」ように見える (アレンジ側の全 session と同じ規約)。
//! `last_ctrl` / `last_shift` も同じ理由で release フレームは据え置く
//! (`ModifiersChanged` が `MouseInput(Released)` より先に届く race)。

use super::clip_carry::ClipCarry;
use super::*;

/// drag 継続 + 帯の view 状態 (幅 / 列幅 / 横スクロール) の per-frame 反映。
pub(crate) fn advance(ui: &mut Ui<'_, AppData>, f: &ArrangementFrame<'_>) {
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

/// アレンジのクリップの Move ドラッグを、セルへ運ぶ形にする (浮かぶ窓の上では `None`)。Mixer の上なら Mixer へ渡す。
pub(crate) fn offer_clips(
    ui: &mut Ui<'_, AppData>,
    f: &ArrangementFrame<'_>,
    live: &mut LiveSessions,
    released: &ReleasedSessions,
) -> Option<ClipCarry> {
    let clips = if f.pointer.primary_just_released {
        ClipCarry::of(released.clip_drag.as_ref(), released.automation_clip_drag.as_ref())
    } else {
        ClipCarry::of(live.clip_drag.as_ref(), live.automation_clip_drag.as_ref())
    };
    let hidden = f.pointer.pos.is_none() && !f.pointer.primary_just_released;
    let over_mixer = clips.as_ref().is_some_and(|c| carry::is_over_mixer(ui, c.at));
    live.clip_away = clips.is_some() && (hidden || over_mixer);
    let clips = clips.filter(|_| !hidden);
    carry::offer_clips(ui, clips.clone().filter(|_| over_mixer));
    clips
}

/// session の overlay 用スナップショットと release take。
pub(crate) fn take(ui: &mut Ui<'_, AppData>, f: &ArrangementFrame<'_>) -> LauncherSessions {
    let released = f.pointer.primary_just_released;
    let (cell_drag, scene_drag) = (carry::current(ui), carry::current_scene(ui));
    // 浮かぶ窓の上や別のタブで離しても、押した見た目を残さない。
    let button_up = !ui.raw_pointer().primary_pressed;
    let state: &mut ArrangementState = ui.widget_state(f.wid);
    let s = &mut state.launcher;
    if button_up {
        s.held_button = None;
    }
    let out = LauncherSessions {
        released_cell_drag: cell_drag.clone().filter(|_| released),
        live_cell_drag: cell_drag,
        live_scene_drag: scene_drag,
        released_scene_drag: scene_drag.filter(|_| released),
        live_held_button: s.held_button,
    };
    if released {
        // 幅 / 列幅は per-frame で最終値まで書き終わっているので take して捨てるだけ
        // (アレンジの `header_resize_drag` / `track_row_resize_drag` と同 idiom)。
        s.pane_width_drag = None;
        s.col_width_drag = None;
    }
    out
}
