//! `AppData` の event handler 群 (domain 別)。 app.rs の god-file を
//! docs/plan_arch_refactor.md §7 に沿って分割したもの。 dispatch は
//! app.rs の `handle_event`、 各 arm の本体がここのメソッド。
pub mod activity;
/// r.md #156: オーディオデバイスの設定変更 / 列挙 / daw_audio からの報告。
pub mod audio_device;
pub mod arrange_zoom;
pub mod audio_editor;
pub mod audio_range;
pub mod automation;
/// レーンのクリップの操作 (コピー / 貼り付け / ドラッグ / 端 / 独立化 / 新規)。
mod automation_clips;
pub mod automation_editor;
pub mod automation_lanes;
pub mod automation_points_clipboard;
/// オートメーションの録音 (つまみの動きをレーンへ書く)。
pub mod automation_record;
pub mod bounce;
pub mod bounce_batch;
mod browser;
mod browser_insert;
mod plugin_sound;
mod browser_preview;
/// r.md #129: `Q` の宛先 (Mixer 帯 / マスターパネルの hover → device / Limiter)。
pub mod bypass_target;
/// r.md #157: コードトラックの入口 (`AppEvent::Chord` / `ChordFollow` / `ChordTool`)。
pub mod chord_event;
/// r.md #157 §3.1: 帯の選択 / 作成 / ポップアップ / メニューの口。
pub mod chord_band;
/// r.md #157 Q4: コードのポップアップの操作。
pub mod chord_popup;
/// r.md #157: 帯の箱の Copy / Cut / Paste / 複製。
pub mod chord_clipboard;
/// r.md #157: コード進行プリセットと帯の右クリックメニューの口。
pub mod chord_preset;
pub mod chord_follow_event;
pub mod chord_follow_view;
pub mod chord_tool_event;
/// r.md #157: コードの試聴 (試聴トラックへ voicing どおりのプレビュー音)。
pub mod chord_audition;
pub mod note_audition;
/// r.md #157: オーディオ音源からのコード検出の発注と回収。
pub mod chord_audio;
/// r.md #157: MIDI 鍵盤で弾いた和音をコードに (帯の録音 / Instrument Input)。
pub mod chord_capture;
/// r.md #157: MIDI ファイル → コードトラック (帯へのドロップ)。
pub mod chord_midi_import;
pub mod clip_events;
/// r.md #132 残件: クリップへの編集が効く範囲 = 窓に見えている片 (ひと続きは 1 つとして)。
pub mod clip_window;
/// `AppEvent::Clipboard(..)` の入口 (貼り付け / カット / コピー)。
pub mod clipboard_event;
pub mod clipboard_media;
pub mod clips;
pub mod colors;
/// `AppEvent::Device(..)` の dispatcher (`DeviceEvent` の振り分け)。
pub mod device_event;
/// r.md #129 (Q5): 組み込み内蔵 device を消せない / 包めない / 普通のドラッグで運べない絞り込み。
pub mod device_guard;
pub mod device_relocate;
pub mod devices;
pub mod ended_recording;
pub mod export;
pub mod file_dialog;
pub mod glue;
pub mod grouping;
/// 履歴ジャンプ (undo / redo / 履歴リストの行) の入口と、plugin state の往復を先に挟む判断。
pub mod history;
/// 一度も保存していないプロジェクトを、終了のときに聞かずに次の起動へ持ち越す。
pub mod hold_over;
mod last_settings;
mod param_text;
/// r.md #158: トラックインスペクタの帯の開閉 / 表示 / 幅。
pub mod inspector_view;
/// r.md #158: トラックインスペクタのタイトル (選んでいるもの) と帯の対象の表示。
pub mod inspector_title;
/// r.md #158: インスペクタが 1 フレームに 1 回だけ作る選択のスナップショットと、欄の値の取り出し。
pub mod inspector_selection;
pub mod ipc;
/// ランチャーのセルに置いたホーム (次の Space がセルを鳴らし始める拍)。
mod cell_home;
/// r.md #87: クリップランチャーの発火 / 行の主導権 / 列 (シーン) の CRUD。
pub mod launcher;
/// セルの場所を押した意味。
pub mod launcher_press;
/// セルへの録音。
pub mod cell_takes;
/// ランチャーのセルのループ範囲 (ルーラーの帯 / ノートを外に置いたときの自動の伸長)。
mod launcher_cell_loop;
/// r.md #87: ランチャーのセル CRUD とローンチ設定。
pub(crate) mod import_files;
pub(crate) mod launcher_carry;
pub mod launcher_cells;
/// r.md #87: クリップをセルへ運ぶときのオートメーション追従 (`plan_range_selection.md` §5)。
pub mod launcher_cells_automation;
/// r.md #87: ランチャーのセルの copy / cut / paste。
pub mod launcher_clipboard;
/// アレンジへ録る行を、録音の始まりでアレンジへ返す。
mod launcher_recording;
/// 列 (シーン) を丸ごとアレンジへ置く (見出しのドラッグ)。
pub mod launcher_scene_drop;
pub mod launcher_scenes;
/// r.md #165: 開いたときに読み込めなかったものの一覧を確定する口 (記録は `state::load_report`)。
pub mod load_report;
pub mod loudness;
pub mod master_panel;
pub mod media;
pub mod midi;
/// MIDI Learn の割り当て一覧の言葉と削除。
pub mod midi_bindings;
pub mod midi_devices;
pub mod sampler;
/// r.md #156: オーディオ入力の録音 (トラックの入力 / モニター、開始・終了とクリップ生成)。
pub mod audio_rec;
pub mod mixer;
pub mod modulation;
/// r.md #129: 内蔵 device / master Limiter の値編集と追加 (値 IPC の唯一の口)。
pub mod native_edit;
pub mod note_selection;
pub mod note_nudge;
pub mod note_place;
pub mod note_reverse;
pub mod note_shape;
pub mod notes;
pub(crate) mod pianoroll_open;
mod range_anchor;
/// 右カラムの段 (アレンジ / Mixer / エディタ) の開閉。
pub mod panels;
pub mod plugin_dirty;
pub mod plugin_ports;
pub mod project;
pub mod save_as;
pub mod parallel;
pub mod param_gesture;
/// パラメーターの現在値と、 それを初期値にする `A` キーのレーン追加 (`automation_lanes.rs` から分離)。
pub mod param_value;
/// 選択ノートの始まり / オートメーションの点を曲の格子へ寄せる (`Ctrl+U`)。
pub mod quantize;
pub mod range_ops;
/// autosave / クラッシュ復旧 modal / recovery file の掃除 (`project.rs` から分離)。
pub mod recovery;
pub mod rescue;
/// inline 改名 (トラック / セクション / クリップ / Parallel・chain / 列見出し) の唯一の口。
pub mod rename;
/// r.md #129: Rack の Par パネルの開閉 (見方の都合)。
pub mod rack_view;
/// 本体窓の中に浮かぶ内蔵シンセの画面の開閉と、内蔵シンセの param の表。
pub mod device_window;
pub mod fm4_preset;
/// オフライン描画を plugin の読み込みの確定まで待たせる門と、読み込み待ちの要求 (再生 A7 を含む) を出す唯一の口。
pub mod render_wait;
pub mod save_bundle;
/// `AppEvent::Section(..)` の入口 (Arranger セクション帯の編集)。
pub mod section_event;
/// r.md #129: SC Listen (聴き方の都合、Song に書かない) の唯一の口。
pub mod sc_listen;
pub mod device_mix;
pub mod follow_global;
/// 歌詞の帯の入力欄。
pub mod lyric_edit;
pub mod lyric_text;
pub mod select_all;
pub mod selection_view;
pub mod view_follow;
pub mod camera;
pub mod camera_look;
pub mod shot_editors;
/// r.md #156: 設定 window の開閉と、左のカテゴリの切り替え。
pub mod settings;
/// r.md #61: 終了シーケンスの実行 (子プロセス teardown の待ち合わせ)。
pub mod shutdown;
/// r.md #132: 分割 (`E` / `Shift+E`) と結合 (`J`) の入口。
pub mod split;
/// plugin host の main thread が、プラグインの呼び出しから戻らないとき。
pub mod stuck_plugin;
pub mod sync;
pub mod tabs;
pub mod tick;
/// r.md #131: トラックの無効化 / 有効化 (編集の口と plugin host の追従)。
pub mod track_enable;
pub mod track_preset;
pub mod tracks;
pub mod transport;
/// 取り込み / 生成したメディアの置き場の解決と、未保存の文書の置き場の持ち主 (`crate::unsaved_place`)。
pub mod unsaved_storage;
/// r.md #141: クリップを OS のファイルドラッグで外へ渡すときの素材ファイルの解決。
pub mod os_file_drag;
/// r.md #130: グローバルトランスポーズ (基準値 / 追従 / 演奏プレビューの鍵盤 / ヘッダの印)。
pub mod transpose;
pub mod view_model;
/// `ViewState` の snapshot / restore (保存される表示状態の唯一の口)。
pub mod view_state;
pub mod video_view;
/// r.md #113: PC キーボードによる仮想鍵盤 (PC キー → MIDI 入力と同じ入口)。
pub mod virtual_keyboard;
pub mod voicevox;
