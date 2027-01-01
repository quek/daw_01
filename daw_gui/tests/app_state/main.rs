//! AppData の検査: `AppEvent` を流し、Song・状態・子プロセスへ送る command を見る。描画も DAW の起動もしない。
//!
//! 1 つのプログラムにまとめてあるのは、`tests/*.rs` が 1 本ごとに daw_gui の依存 (wgpu / tokio / FFmpeg 等) を丸ごと
//! リンクするため (91 本あった 2026-12 には、全件のビルド 1 回で 60 GB 書いていた)。中のテストは同じプロセスで並んで
//! 走るので、環境変数・カレントディレクトリ・process に 1 つの状態は書き換えない。
//!
//! 描画と実ポインタは `ui`、DAW の起動は `launch`、実物のプラグインは `real`、窓を出すものは `wayland`。
//! 新しい検査は、別のプログラムを作らずに、このどれかのモジュールに足す (`make arch-lint` が止める)。

mod support;

mod ara_copy;
mod audio_range;
mod automation_clip_zoom;
mod baked_tail;
mod clip_rename;
mod dangling_routes;
mod default_track_names;
mod device_relocate;
mod dirty_guard;
mod grid_split;
mod group_track_lifecycle;
mod history_plugin_state;
mod import_drop_midi;
mod import_drop_track;
mod last_settings;
mod launcher_wiring;
mod linked_clip_bounds;
mod load_report;
mod loop_region;
mod loudness_analysis;
mod make_unique;
mod media_stretch;
mod modulation_arm;
mod modulation_bypass;
mod modulation_follower_edit;
mod modulation_id_hygiene;
mod native_edit;
mod native_rack;
mod note_nudge_lock;
mod onset_edits;
mod open_stays_clean;
mod overlay_edges;
mod parallel;
mod pending_state_queue;
mod picker_insert;
mod playhead_nav;
mod plugin_dirty;
mod plugin_load_failure;
mod plugin_ports;
mod project_tabs;
mod range_edit;
mod raw_heads;
mod recent_persistence;
mod reconcile_slot_diff;
mod record_transport;
mod render_wait;
mod rescue;
mod reverse_trimmed;
mod select_all_tiers;
mod shutdown_sequence;
mod song_refs;
mod split_fidelity;
mod state_roundtrip_watchdog;
mod stuck_plugin;
mod subtitle_clips;
mod sync_flush;
mod theme_switch;
mod track_delete;
mod track_enable;
mod track_gain_boost;
mod track_reparent;
mod transform_edit_regress;
mod view_state;
mod virtual_keyboard;
mod voicevox_cell_focus;
mod voicevox_progress;
