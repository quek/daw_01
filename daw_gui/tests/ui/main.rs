//! 描画と実ポインタの検査: `UiHost` で widget / ルート view を動かし、`Scene` か GPU の絵を見る。daw_gui は起動しない。
//!
//! 1 つのプログラムにまとめてあるのは `app_state/main.rs` と同じ理由 (daw_gui をリンクする回数を減らす)。
//! 新しい検査は、別のプログラム (`tests/*.rs`) を作らずに、ここか隣の target のモジュールに足す (`make arch-lint` が止める)。

mod gpu;

mod about_visual;
mod arr_widget;
mod audio_editor_pointer;
mod arrange_fit_layout;
mod auto_filter_panel;
mod automation_editor;
mod automation_hover_visual;
mod browser_panel;
mod camera_lane_widget;
mod carry_table;
mod chain_split_click;
mod chord_band_visual;
mod chord_band_widget;
mod chord_popup;
mod clip_editor_follow;
mod clip_menu;
mod dirty_guard_click;
mod fm4_panel;
mod font_picker;
mod group_bars;
mod import_drop_launcher;
mod inspector_bands;
mod inspector_visual;
mod lane_height_cap;
mod launcher_header_click;
mod launcher_scene_drop;
mod launcher_thumbnail_visual;
mod loudness_report_visual;
mod master_native_blocks_visual;
mod master_panel_visual;
mod mixer_cell_face;
mod mixer_launcher_input;
mod mixer_launcher_visual;
mod mixer_native_band_visual;
mod mixer_pan_readout_visual;
mod mixer_rename;
mod native_rack_visual;
mod param_gesture_surfaces;
mod param_text;
mod plugin_picker_cursor;
mod pr_widget;
mod resource_panel_move;
mod right_column_layout;
mod settings_window;
mod theme_visual;
mod video_fx_executor;
mod vis_figures;
mod zoom_drag;
