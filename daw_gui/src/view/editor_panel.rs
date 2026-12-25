//! エディタの段 (右カラムの一番下、`view::right_column`): クリップのエディタ / Sampler / MIDI Capture を切り替える
//! タブ + 中身。Mixer は上の別の段なので、クリップを開いても Mixer は消えない (Bitwig / Live と同じ)。
//!
//! gui_01 の `Ui::tab_view_with_state` を使う。どのタブかは `app.cur.view.look.panels.editor_tab` (閉じても覚えている)、
//! widget には `&mut usize` で渡す。タブクリックで `*selected` が書き換わるので、変化があれば
//! `AppEvent::SelectEditorTab` で AppData に反映する。閉じているときは root が呼ばない (`Alt+B` で開閉)。

use common::model::EditorTab;
use daw_ui_core::{Edit, Ui};
use daw_ui_renderer::Rect;

use crate::app::{AppData, AppEvent};
use crate::view::{audio_editor, automation_editor};

/// タブの並び (タブの index ↔ [`EditorTab`] の SSoT)。
const TABS: [EditorTab; 4] = [EditorTab::Clip, EditorTab::Sampler, EditorTab::MidiCapture, EditorTab::Lyrics];

pub fn draw(app: &AppData, ui: &mut Ui<'_, AppData>, area: Rect) {
    let prev_tab = TABS.iter().position(|&t| t == app.cur.view.look.panels.editor_tab).unwrap_or(0);
    let mut tab_idx = prev_tab;

    // Phase 2 PR6: audio clip ダブルクリックで `audio_editor_clip` が
    // セットされるので、 そのときクリップのタブのラベルと中身を Audio Editor
    // に切替 (`docs/plan_audio_clip.md` §3.10 「piano_roll の領域を流用」)。
    // オートメーションクリップも同じ場所を使う (Audio Editor とは開く側が排他にする)。
    let audio_editor_open = app.cur.peph.audio_editor_clip.is_some();
    let automation_editor_open = app.automation_editor_target().is_some();
    let clip_label = if automation_editor_open {
        "Automation Editor"
    } else if audio_editor_open {
        "Audio Editor"
    } else {
        "Piano Roll"
    };

    ui.tab_view_with_state("editor_tabs", area, &mut tab_idx, |tabs| {
        tabs.tab(clip_label, |ui, pane| {
            mirror_clip_editor_drag(app, ui, pane);
            if automation_editor_open {
                automation_editor::draw(app, ui, pane);
            } else if audio_editor_open {
                audio_editor::draw(app, ui, pane);
            } else {
                // 旧 lyric panel は piano_roll widget の L キー編集 (gui_01 #017)
                // で代替されたので削除。 Piano Roll タブの全幅を使う。
                let _ = crate::widgets::piano_roll::piano_roll(app, ui, pane);
            }
        });
        // Global Sampler / MIDI Capture (`docs/plan_global_sampler.md` Q1 / Q2):
        // 音声リング、MIDI 入力の常時捕捉。
        tabs.tab("Sampler", |ui, pane| {
            crate::view::sampler_tab::draw(app, ui, pane);
        });
        tabs.tab("MIDI Capture", |ui, pane| {
            crate::view::midi_capture_tab::draw(app, ui, pane);
        });
        // `docs/plan_daw_screen_mv.md` P6: 歌声トラックの歌詞の本文。
        tabs.tab("歌詞", |ui, pane| {
            crate::view::lyric_sheet_tab::draw(app, ui, pane);
        });
    });

    if tab_idx != prev_tab
        && let Some(&tab) = TABS.get(tab_idx)
    {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            app.handle_event(AppEvent::SelectEditorTab(tab));
        }));
    }
}

/// クリップのエディタの中で押したボタンを押したままかを `peph.clip_editor_drag_active` に写す
/// (再生追従の一時停止に使う。`handler::view_follow`)。押した瞬間に場所で決め、離すまで保つ
/// (ドラッグ中にポインタがエディタの外へ出ても端スクロールは続くので)。
fn mirror_clip_editor_drag(app: &AppData, ui: &mut Ui<'_, AppData>, pane: Rect) {
    let p = ui.pointer();
    let active = if !p.primary_pressed {
        false
    } else if p.primary_just_pressed {
        p.pos.is_some_and(|(x, y)| pane.contains(x, y))
    } else {
        app.cur.peph.clip_editor_drag_active
    };
    if active != app.cur.peph.clip_editor_drag_active {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| app.cur.peph.clip_editor_drag_active = active));
    }
}
