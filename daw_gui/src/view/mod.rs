// gui_01 (daw-ui) ベースの view モジュール群。

pub mod about;
pub(crate) mod hint;
pub mod main_export;
pub mod wayland_activation;
pub mod wayland_seat;
pub mod arrangement_view;
pub mod color_picker_overlay;
/// r.md #157: コードのポップアップと帯の右クリックメニュー。
pub mod chord_popup;
pub mod chord_menu;
pub mod audio_editor;
pub mod automation_editor;
pub(crate) mod automation_point_menu;
pub(crate) mod automation_value_input;
pub(crate) mod clip_ruler;
/// 右カラムの一番下の段: クリップのエディタ / Sampler / MIDI Capture のタブ。
pub mod editor_panel;
/// 右カラムを アレンジ / Mixer / エディタ の段に分ける (段の高さ・境目のドラッグ)。
pub mod right_column;
pub mod browser;
/// `Q` (カーソル直下のものを無効化 / 有効化) の宛先解決と発行 (root.rs から分離)。
pub mod bypass_toggle;
pub mod capture_drop;
pub(crate) mod session_drop;
pub(crate) mod track_gap;
/// Ctrl+C / Ctrl+X / Ctrl+V / D — 編集面ごとのクリップボード操作 (root.rs から分離)。
pub mod clipboard_ops;
pub mod auto_filter;
pub mod device_windows;
mod editor_input;
pub mod dirty_guard_modal;
/// r.md #74: 開閉マーク (disclosure triangle) の glyph 規則の SSoT。
pub mod disclosure;
pub mod export_overlay;
/// r.md #61: 終了処理中オーバーレイ。
pub mod shutdown_overlay;
pub mod export_range_modal;
/// r.md #157: 「コードを抽出…」の設定ダイアログ。
pub mod chord_extract_modal;
/// クリップの右クリックメニュー (アレンジのクリップとランチャーのセルで共通)。
pub(crate) mod clip_menu;
pub mod font_picker;
/// r.md #87: クリップランチャーのキーボード操作と widget イベントの流し込み。
pub mod launcher_keys;
pub mod lyric_sheet_tab;
pub mod midi_capture_tab;
pub mod sampler_tab;
/// ランチャー widget の intent を `AppEvent` へ橋渡しする (view → handler の唯一の口)。
pub(crate) mod inline_field;
pub mod launcher_bridge;
pub mod load_overlay;
/// r.md #165: 開いたときに読み込めなかったものの一覧。
pub mod load_report_modal;
pub(crate) mod floating_window;
/// 内蔵 FM シンセの画面 (Rack の Par / 本体窓の中に浮かぶ画面)。
pub mod fm4;
pub mod loudness_report;
pub mod master_panel;
pub mod master_strip_ui;
/// 上部 menu bar (File / Edit / View / Help)。root.rs から分離。
pub mod menu_bar;
pub(crate) mod icons;
/// トランスポートの「Learn」を右クリックで開く MIDI 割り当ての一覧。
pub mod midi_bindings_list;
/// Mixer の列の並び (ストリップ + オートメーションレーンの列、r.md #164)。
mod mixer_cell_drag;
mod mixer_drop;
pub mod mixer_columns;
pub mod mixer_launcher;
pub mod mixer_scene_column;
pub mod mixer_strips;
pub mod modulation;
pub(crate) mod mouse_hold;
/// r.md #129: 内蔵 device の共有描画部品 (Rack / Mixer 帯 / マスターパネル)。
pub mod native_device;
pub mod note_shape_panel;
pub mod param_gesture;
pub mod plugin_picker;
pub mod preview_window;
pub mod recovery_modal;
pub mod rename_input;
pub mod resource_monitor;
pub mod root;
pub mod runner;
pub mod scrub_gesture;
pub mod settings;
pub mod shortcuts;
pub mod shortcuts_help;
pub mod snap;
pub mod split_keys;
pub mod status_bar;
pub mod tab_strip;
pub mod strip_sections;
pub mod track_color;
pub mod track_header_menu;
pub mod undo_history;
/// r.md #113: 仮想鍵盤ウィンドウ (true-floating)。
pub mod virtual_keyboard;
pub mod window_placement;
pub mod track_inspector;
pub mod track_picker;
pub mod track_preset_dialog;
pub mod transport;
mod transport_chord;
pub(crate) mod value_chip;
pub mod voicevox_overlay;

/// 画面のフェーダーとメーターの目盛。音量系のつまみとレーンも同じ表 ([`common::fader`]) で動く。
#[allow(clippy::cast_possible_truncation)]
pub(crate) const FADER_SCALE: daw_ui_core::MeterScale = daw_ui_core::MeterScale {
    labels_db: &[6.0, 0.0, -6.0, -12.0, -18.0, -24.0, -30.0, -36.0, -42.0, -48.0, -54.0, -60.0],
    db_to_frac: |db| common::fader::db_to_frac(f64::from(db)) as f32,
    frac_to_db: |frac| common::fader::frac_to_db(f64::from(frac)) as f32,
    emphasize_zero: true,
};

/// 右クリックメニューの排他選択項目に ✓ を付けたラベルを作る
/// (master panel のメーター設定 / transport のカウントイン)。
pub(crate) fn checked(label: &str, on: bool) -> String {
    if on { format!("\u{2713} {label}") } else { format!("  {label}") }
}

/// `event` を 1 つ送る。表示中のタブを替えうるもの ([`AppEvent::may_switch_tab`]) は、同じフレームの他の操作が全部
/// 済んでから効かせる: 先に替えると、ドラッグの最後の動きが替えた先のタブに入る。
///
/// [`AppEvent::may_switch_tab`]: crate::app::AppEvent::may_switch_tab
pub(crate) fn push_event(ui: &mut daw_ui_core::Ui<'_, crate::app::AppData>, event: crate::app::AppEvent) {
    let last = event.may_switch_tab();
    let edit = daw_ui_core::Edit::mutate(move |app: &mut crate::app::AppData| {
        let shown = app.cur.song_doc.id_session();
        app.handle_event(event);
        debug_assert!(last || app.cur.song_doc.id_session() == shown, "`AppEvent::may_switch_tab` に足りない event");
    });
    if last { ui.push_epilogue_edit(edit) } else { ui.push_edit(edit) }
}

/// 一覧を、`row` 行目 (無ければ先頭) が見える所まで送り、送る合図を `done` で下ろす。`list_view` の直前に呼ぶ。
/// 下ろすのは同じフレームの他の操作より先: 後だと、このフレームの矢印が立てた次の合図まで消す。
pub(crate) fn reveal_row(
    ui: &mut daw_ui_core::Ui<'_, crate::app::AppData>,
    id: impl std::hash::Hash,
    list: daw_ui_renderer::Rect,
    row: Option<usize>,
    style: &daw_ui_core::ListViewStyle,
    done: fn(&mut crate::app::AppData),
) {
    ui.reveal_list_row(id, list, row.unwrap_or(0), style);
    ui.push_prelude_edit(daw_ui_core::Edit::mutate(done));
}
