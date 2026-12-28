//! AppData ステートマシン系 integration test の統合バイナリ。
//!
//! 旧来は dirty_guard / pending_state_queue / group_track_lifecycle /
//! state_roundtrip_watchdog / plugin_load_failure が `tests/*.rs` の独立
//! バイナリ 5 本で、(a) make_plugin_db / build_app / drain 等の fixture が
//! ほぼ verbatim で 5 重複、(b) `cargo test` のたびに daw_gui の依存グラフ
//! 全体 (wgpu/tokio/rsmpeg 等) を 5 回フルリンクしていた。
//! `tests/app_state/main.rs` 配下のサブモジュールに統合してリンク 1 回に
//! まとめ、共有 fixture は `support` に一本化した。
//!
//! この 5 本は合成 fixture のみ (実プラグインのロード / サブプロセス起動 / ネットワーク
//! bind / env 変更なし) なので同一バイナリで安全に並走できる。実プラグインを
//! ロードする pdc_real_vst3 / sidechain_real_vst3 は fault isolation のため
//! 独立バイナリのまま残している。

mod support;

mod ara_copy;
mod baked_tail;
mod clip_rename;
mod dangling_routes;
mod default_track_names;
mod device_relocate;
mod dirty_guard;
mod grid_split;
mod group_track_lifecycle;
mod history_plugin_state;
mod linked_clip_bounds;
mod load_report;
mod make_unique;
mod media_stretch;
mod modulation_arm;
mod modulation_bypass;
mod modulation_follower_edit;
mod modulation_id_hygiene;
mod native_edit;
mod native_rack;
mod open_stays_clean;
mod overlay_edges;
mod pending_state_queue;
mod picker_insert;
mod plugin_dirty;
mod plugin_load_failure;
mod project_tabs;
mod parallel;
mod range_edit;
mod render_wait;
mod rescue;
mod shutdown_sequence;
mod song_refs;
mod split_fidelity;
mod state_roundtrip_watchdog;
mod subtitle_clips;
mod sync_flush;
mod track_delete;
mod track_enable;
mod track_reparent;
mod transform_edit_regress;
