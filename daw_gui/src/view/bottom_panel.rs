//! Bottom panel: Mixer / Piano Roll を切り替えるタブ + 中身。
//!
//! gui_01 の `Ui::tab_view_with_state` を使う。selected の永続は `app.cur.view.bottom_panel`
//! (`Option<u8>`、`None` = 閉じている) で持ち、widget には `&mut usize` で渡す。
//! タブクリックで `*selected` が書き換わるので、変化があれば
//! `AppEvent::SelectBottomPanel` で AppData に反映する
//! (`gui_01_conversation_archive_001.md` #004 で gui_01 から共有されたパターン)。
//! 閉じているときは root が呼ばない (r.md #96: `B` で Mixer を開閉)。

use daw_ui_core::{Edit, Ui};
use daw_ui_renderer::Rect;

use crate::app::{AppData, AppEvent};
use crate::view::{audio_editor, automation_editor, mixer_strips};

/// `tab` は `app.cur.view.bottom_panel` の中身 (root が `Some` を剥がして渡す)。`split_h` = アレンジと
/// 下部パネルを分けている高さ (Mixer の格子の境目のドラッグが使う)。
pub fn draw(app: &AppData, ui: &mut Ui<'_, AppData>, area: Rect, tab: u8, split_h: f32) {
    let prev_tab = tab as usize;
    let mut tab_idx = prev_tab;

    // Phase 2 PR6: audio clip ダブルクリックで `audio_editor_clip` が
    // セットされるので、 そのとき tab 1 のラベルと中身を Audio Editor
    // に切替 (`docs/plan_audio_clip.md` §3.10 「piano_roll の領域を流用」)。
    // オートメーションクリップも同じ場所を使う (Audio Editor とは開く側が排他にする)。
    let audio_editor_open = app.cur.peph.audio_editor_clip.is_some();
    let automation_editor_open = app.automation_editor_target().is_some();
    let tab1_label = if automation_editor_open {
        "Automation Editor"
    } else if audio_editor_open {
        "Audio Editor"
    } else {
        "Piano Roll"
    };

    ui.tab_view_with_state("bottom_tabs", area, &mut tab_idx, |tabs| {
        tabs.tab("Mixer", |ui, pane| {
            mixer_strips::draw(app, ui, pane, split_h);
        });
        tabs.tab(tab1_label, |ui, pane| {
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
        // タブ 2 = 音声リング、タブ 3 = MIDI 入力の常時捕捉。
        tabs.tab("Sampler", |ui, pane| {
            crate::view::sampler_tab::draw(app, ui, pane);
        });
        tabs.tab("MIDI Capture", |ui, pane| {
            crate::view::midi_capture_tab::draw(app, ui, pane);
        });
    });

    if tab_idx != prev_tab {
        let new_idx = tab_idx as u8;
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            app.handle_event(AppEvent::SelectBottomPanel(new_idx));
        }));
    }
}
