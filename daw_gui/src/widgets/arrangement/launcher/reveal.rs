//! 帯とアレンジが見せたいもの (Launchpad の受け持ち範囲 / キーボードの焦点 / 改名を始めたもの) が見えるまで
//! スクロールする。「改名を始めた直後か」の判定 ([`rename_to_reveal`]) は Mixer の格子も使う。
//!
//! 追うのは、それが動いた直後のフレームだけ (受け持ち範囲は動いた回数 `LauncherView::ring_reveal` が前に見た値と
//! 違うとき、焦点は矢印で動かして `LauncherView::focus_reveal` が立っているとき、改名は始まったとき) — いつも
//! 追わせると、その外を見ようとしてスクロールしても戻されてしまう。

use super::*;

use crate::event_launcher::LauncherPane;
use crate::state::{RenameSurface, RenameTarget};
use daw_ui_core::reveal_offset;

/// シーン `first..last` (表示位置、列数) と画面の縦範囲 `rows` (行の上端〜下端) が帯の格子に見えるまで、横 (シーン) と
/// 縦 (アレンジの縦スクロール `arrange_track_top`) をスクロールする。`rows` が `None` なら縦は動かさない。
pub(super) fn reveal(ui: &mut Ui<'_, AppData>, app: &AppData, f: &ArrangementFrame<'_>, (first, last): (usize, usize), rows: Option<Rect>) {
    let l = &f.launcher;
    if l.collapsed || l.col_w <= 0.0 {
        return;
    }
    let span = (l.grid.w / l.col_w).floor().max(1.0);
    let scroll = l.scroll_scene;
    #[allow(clippy::cast_precision_loss)]
    let next_scroll = reveal_offset(scroll, span, first as f32, last as f32);
    // 縦: 画面 px のずれを、アレンジの縦スクロールに足す。
    let dy = rows.map_or(0.0, |r| reveal_offset(l.grid.y, l.grid.h, r.y, r.y + r.h) - l.grid.y);
    if (next_scroll - scroll).abs() < f32::EPSILON && dy == 0.0 {
        return;
    }
    let track_top = app.cur.view.look.arrange_track_top + dy;
    ui.push_edit(Edit::mutate(move |app: &mut AppData| {
        app.cur.view.look.launcher_scroll_scene = next_scroll.max(0.0);
        if dy != 0.0 {
            app.cur.view.look.arrange_track_top = track_top.max(0.0);
        }
    }));
}

/// `surface` で改名を始めた直後のフレームだけ、その対象 (画面の外だと入力欄が出ないまま改名だけが始まり、Esc まで Delete /
/// コピーが止まるので、面は見える所までスクロールする)。始めた 1 回だけなので、改名中に自分でスクロールしても戻さない。
pub(crate) fn rename_to_reveal(app: &AppData, ui: &mut Ui<'_, AppData>, surface: RenameSurface) -> Option<RenameTarget> {
    #[derive(Default)]
    struct Seen(Option<RenameTarget>);
    let renaming = app.cur.peph.inline_rename.as_ref().filter(|r| r.surface == surface).map(|r| r.target);
    let seen = ui.widget_state::<Seen>(daw_ui_core::WidgetId::ROOT.child((b"rename_reveal", surface)));
    if seen.0 == renaming {
        return None;
    }
    seen.0 = renaming;
    renaming
}

/// `lo..hi` のうち窓 `0..view` に見えているのが `need` より狭ければ、見えるまでのスクロール量 (足りていれば 0)。
fn shortfall(view: f32, lo: f32, hi: f32, need: f32) -> f32 {
    let seen = hi.min(view) - lo.max(0.0);
    if seen >= need.min(hi - lo) { 0.0 } else { reveal_offset(0.0, view, lo, hi) }
}

/// 改名の入力欄が読める、最小の見えている幅と高さ (px)。これだけ見えていれば画面を動かさない (長いクリップの途中を
/// 右クリックして改名したとき、頭まで飛ばさない)。
const RENAME_SEEN: (f32, f32) = (80.0, 20.0);
/// トラック名の入力欄が行の上端から占める高さ (px、`track_header_menu::draw_rename_input`)。
const TRACK_INPUT_H: f32 = 24.0;

/// 帯 / アレンジで改名を始めたシーン・セル・クリップ・トラックを見せる。
fn follow_rename(ui: &mut Ui<'_, AppData>, app: &AppData, f: &ArrangementFrame<'_>) {
    let Some(target) = rename_to_reveal(app, ui, RenameSurface::Header) else { return };
    let song = app.cur.song_doc.song();
    if let RenameTarget::Scene(id) = target {
        if let Some(i) = song.scene_index(id) {
            reveal(ui, app, f, (i, i + 1), None);
        }
        return;
    }
    let row_key = match target {
        RenameTarget::Track(id) => ArrangementRowKey::Track(id),
        RenameTarget::Clip(k) => ArrangementRowKey::Track(k.track_id),
        RenameTarget::AutomationClip(k) => ArrangementRowKey::Lane(k.lane_key()),
        _ => return,
    };
    if let Some(row) = f.rows.iter().find(|r| r.key == row_key) {
        let top = layout::row_screen_top(f, row) - f.lanes.y;
        // クリップの入力欄は見えている所に出る。トラックのものは行の上端に付くので、上端が見えていなければならない。
        let h = if matches!(target, RenameTarget::Track(_)) { row.height.min(TRACK_INPUT_H) } else { row.height };
        let need = if matches!(target, RenameTarget::Track(_)) { h } else { RENAME_SEEN.1 };
        let dy = shortfall(f.lanes.h, top, top + h, need);
        if dy != 0.0 {
            let track_top = (app.cur.view.look.arrange_track_top + dy).max(0.0);
            ui.push_edit(Edit::mutate(move |app: &mut AppData| app.cur.view.look.arrange_track_top = track_top));
        }
    }
    if let Some(at) = target.cell().and_then(|cell| app.launcher_slot_of(cell)) {
        reveal(ui, app, f, (at.scene_index, at.scene_index + 1), None);
        return;
    }
    let window = match target {
        RenameTarget::Clip(k) => song.clip_by_key(k).map(|c| (c.start_beat, c.length_beats)),
        RenameTarget::AutomationClip(k) => song.automation_clip(k).map(|(c, _)| (c.start_beat, c.length_beats)),
        _ => None,
    };
    let Some((start, len)) = window else { return };
    let (scroll, zoom) = (app.cur.view.look.arrange_scroll_beat, f64::from(f.zoom_x_px_per_beat.max(f32::MIN_POSITIVE)));
    #[allow(clippy::cast_possible_truncation)]
    let [lo, hi] = [start, start + len].map(|beat| ((beat - scroll) * zoom) as f32);
    let dx = shortfall(f.lanes.w, lo, hi, RENAME_SEEN.0);
    if dx != 0.0 {
        // 手で送ったのと同じ扱い (再生の追従を続けると、次の瞬間に戻されて入力欄が消える)。
        let scroll = scroll + f64::from(dx) / zoom;
        ui.push_edit(Edit::mutate(move |app: &mut AppData| app.handle_event(crate::app::AppEvent::SetArrangeScroll(scroll))));
    }
}

/// 矢印で焦点を動かした直後のフレームだけ、焦点のセルが帯の中に見えるまで横 (シーン) と縦 (行) をスクロールする
/// (Mixer の格子で動かしたときも — 焦点は両面で 1 つ)。追ったら印を下ろす。改名を始めたものも見せる ([`follow_rename`])。
pub(in crate::widgets::arrangement) fn follow_focus(ui: &mut Ui<'_, AppData>, app: &AppData, f: &ArrangementFrame<'_>) {
    follow_rename(ui, app, f);
    if !f.launcher_view.focus_reveal {
        return;
    }
    ui.push_edit(Edit::mutate(|app: &mut AppData| {
        app.cur.launcher.focus_reveal_pending[LauncherPane::Band as usize] = false;
    }));
    let Some((row_key, scene)) = f.launcher_view.focus else {
        return;
    };
    let rows = f.rows.iter().find(|r| r.key == row_key).map(|r| Rect {
        x: f.launcher.grid.x,
        y: layout::row_screen_top(f, r),
        w: 0.0,
        h: r.height,
    });
    reveal(ui, app, f, (scene, scene + 1), rows);
}
