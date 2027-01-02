//! daw_gui 本体を `--script` で起動する検査 (窓なし)。操作と判定は `tests/scripts/*.js`、WAV の中身を見る所だけ Rust。
//!
//! 起動は [`script`] を通し、1 つずつ走る。実物のプラグインを読むものは `real`、窓を出すものは `wayland`。

#[path = "../support/script.rs"]
mod script;
#[allow(dead_code)] // `real` と共用
#[path = "../support/wav.rs"]
mod wav;

mod audio_device_smoke;
mod audio_rec_smoke;
mod browser_smoke;
mod cell_rec_smoke;
mod check_logs;
mod chord_follow_audio;
mod chord_smoke;
mod device_chain_smoke;
mod fm4_smoke;
mod follow_global_smoke;
mod glue_bake_parity;
mod launcher_scene_drop_smoke;
mod launchpad_session_smoke;
mod loudness_analysis_smoke;
mod native_chain_smoke;
mod note_overlap_smoke;
mod odd_plugins;
mod piano_smoke;
mod plugin_isolation;
mod project_tabs_smoke;
mod scale_smoke;
mod settings_smoke;
mod split_glue_smoke;
mod split_glue_video_smoke;
mod track_duplicate_smoke;
