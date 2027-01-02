//! daw_gui ライブラリ (binary `daw_gui` と integration test 共通)。
//!
//! `cargo test --test <name>` で `tests/` 配下の integration test が
//! `use daw_gui::...` で `AppData` / `dispatcher` 等の API を参照できる
//! ようにするため、 binary `main.rs` から module 群を切り出して library
//! として公開する。
//!
//! production binary (`src/main.rs`) は `daw_gui::run` を呼ぶ薄い entry
//! 役、 integration test は `AppData::new` を直接呼んで一連の操作を
//! シミュレートする。 dispatcher trait のおかげで winit EventLoop 無しで
//! 構築できる。

pub mod app;
pub mod app_config;
pub mod app_event_sender;
pub mod app_types;
/// autosave の書き出しを UI スレッドの外で行う口 (書き込みと削除の順序付け)。
pub mod autosave_writer;
pub mod background_run;
/// インスペクタの chain list の行モデル (`app_types` から切り出し)。
pub mod chain_rows;
/// 色編集の宛先 (`color_picker` overlay の対象、`app_types` から切り出し)。
pub mod color_target;
pub mod device_addr;
pub mod recent;
pub mod window_state;
#[cfg(test)]
mod app_tests;
#[cfg(test)]
pub(crate) mod test_support;
pub mod browser_index;
pub mod browser_preview;
pub mod browser_rows;
pub mod plugin_audition;
pub mod plugin_presets;
pub mod event_browser;
pub mod event;
/// r.md #156: オーディオ入力の録音のイベント (`AppEvent::AudioRec` の中身)。
pub mod event_audio_rec;
/// 貼り付け / カット / コピーのイベント (`AppEvent::Clipboard` の中身)。
pub mod event_clipboard;
/// チェーン上のデバイス操作のイベント (`AppEvent::Device` の中身)。
pub mod event_device;
/// r.md #129: 内蔵 device / master Limiter の値編集 (`DeviceEvent::NativeEdit` の中身)。
pub mod event_native;
/// r.md #87: クリップランチャーのイベントと値型 (`AppEvent::Launcher` の中身)。
pub mod event_launcher;
/// 範囲選択の中身の移動 / 複製 / ミュート (`AppEvent::Range` の中身)。
pub mod event_range;
pub mod event_sampler;
/// r.md #156: オーディオデバイスの設定のイベント (`AppEvent::AudioDevice` の中身)。
pub mod event_audio_device;
/// MIDI 機器のイベント (`AppEvent::Midi` の中身)。
pub mod event_midi;
/// r.md #157: コードトラックのイベント (`AppEvent::Chord` / `ChordFollow` / `ChordTool` の中身)。
pub mod event_chord;
/// r.md #157: オーディオ音源からのコード検出 (chroma → `match_chord`、off-thread で呼ぶ)。
pub mod chord_audio_detect;
/// Arranger セクション帯の編集 (`AppEvent::Section` の中身)。
pub mod event_section;
/// r.md #132: 分割 / 結合キーのイベント (`AppEvent::SplitJoin` の中身)。
pub mod event_split;
/// オーディオエディタの範囲の操作のイベント (`AppEvent::AudioEditor` の中身)。
pub mod event_audio_editor;
pub mod event_tabs;
pub mod event_virtual_keyboard;
/// r.md #158: トラックインスペクタの帯の開閉 / 表示 / 幅。
pub mod event_inspector;
pub mod event_camera;
pub mod event_lyrics;
pub mod event_video_view;
pub mod event_track_preset;
pub mod track_preset_store;
pub mod event_fm4_preset;
pub mod fm4_preset_store;
pub mod handler;
pub mod aspect_fit;
pub mod audio_source_cache;
pub mod automation_label;
pub mod automation_value;
pub mod bootstrap;
pub mod clipboard;
pub mod dispatcher;
pub mod display_backend;
pub mod editor_link;
pub mod editor_reel;
pub mod file_filter;
pub mod fuzzy;
pub mod group_compose;
pub mod image_compose;
pub mod image_frames;
pub mod import_audio;
pub mod import_image;
pub mod media_bundle;
pub mod media_dest;
pub mod unsaved_place;
pub mod launcher_time;
mod live_replay;
pub mod text_compose;
pub mod import_video;
pub mod libav_decoder;
pub mod libav_encoder;
pub mod render_video;
pub(crate) mod export_layers;
pub mod video_playback;
pub mod video_playback_worker;
pub mod job;
pub mod master_meter;
pub mod midi;
pub mod midi_export;
pub mod midi_import;
pub mod note_ops;
pub mod note_shape;
// `--script` headless テスト駆動。JS エンジン boa_engine を抱えるので `script`
// feature 有効時のみコンパイルする (default ビルドのコールド時間短縮)。
#[cfg(feature = "script")]
pub mod script;
/// r.md #141: クリップを OS のファイルドラッグで別プロセスの窓へ渡す。
pub mod os_file_drag;
/// r.md #61: OS のサインアウト / シャットダウン (終了シグナル)。
pub mod session_end;
/// r.md #61: 終了シーケンスの状態機械 (全終了経路の合流点)。
pub mod shutdown;
pub mod single_instance;
pub mod state;
/// MIDI コントローラー (Launchpad Pro MK3、`docs/plan_midi_devices_launchpad.md`)。
pub mod surface;
pub mod smoke_test;
pub mod subprocess;
/// テスト fixture 用 `ffmpeg` CLI の解決とエンコーダ指定 (テストビルドのみ)。
#[cfg(test)]
pub mod test_ffmpeg;
pub mod theme;
pub mod track_color_rules;
pub mod placement_edit;
pub mod folder_watch;
pub mod sample_facts;
pub mod video_compositor;
pub mod video_fx;
pub mod visualizer;
pub mod view;
/// r.md #113: 仮想鍵盤の配列 (どの PC キーが何半音か) の SSoT。
pub mod virtual_keyboard;
pub mod voicevox_client;
pub mod voicevox_engine;
pub mod widgets;
