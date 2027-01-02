//! S3b-1: AppData state group (UiEphemeral)。 docs/plan_arch_refactor.md §7.5
//! の分割表に従って app.rs の AppData から機械移送したフィールド群。

use std::path::PathBuf;

use common::protocol::ProjectKey;

use crate::app::{DirtyGuardAction, ExportRangePicker, InspectorScrubField, PluginPickEntry};
use crate::state::file_dialog::DialogSlot;

/// **いま 1 本の undo step へ束ねている UI ジェスチャの所有者。**
///
/// スクラブ / ドラッグ中の欄は `Song` を毎フレーム書くので、
/// [`SongDoc::begin_gesture`](crate::state::SongDoc::begin_gesture) で束ねないと
/// 1 ドラッグで数十 undo step が積まれ `UNDO_LIMIT` を溢れさせる。
///
/// **開始と終了の「対」に頼らない。** 欄が画面から消えると (選択が変わる /
/// パネルが閉じる / トラックが削除される) 終了側が二度と呼ばれず、
/// **以降の編集が全部 1 undo step に束ねられ続ける**。所有者をこの 1 本で持ち、
/// 「所有者が今フレームも描かれている間だけ生きる」
/// ([`crate::view::scrub_gesture`]) に縛ることで、消えたら必ず閉じる。
///
/// 面ごとに別フィールドを持たないのも同じ理由 —
/// `SongDoc` の bracket は 1 本しか無いので、追跡側が 5 本あると
/// 「A が開けたまま B が閉じる」が黙って作れてしまう。
#[derive(Debug, Clone, PartialEq)]
pub enum ScrubGesture {
    /// インスペクタ (audio / image / text / plugin param / ローンチ) の数値欄。
    Inspector(InspectorScrubField),
    /// アレンジャーのオートメーションレーン見出しの「既定値」欄。
    LaneDefault(common::model::AutomationLaneKey),
    /// ツマミ / フェーダーの **変調深さ** ドラッグ (`docs/plan_modulation.md`)。
    /// r.md #129: 所有者に**面**を含める — 同じ `(track, target)` を別の面が描いていても、
    /// ドラッグしていない面の非アクティブな申告が bracket を閉じて ◉ を解除しない。
    ModDepth {
        surface: crate::state::ParamSurface,
        track_id: u32,
        target: common::model::AutomationTarget,
    },
    /// 変調ラックの数値欄 (ラック内で同時にドラッグできる欄は 1 つなので集約 1 本)。
    ModRack,
    /// 立ち絵グループ変換 (`docs/plan_tachie_group_transform.md`)。r.md #129: Par は device ごとに
    /// 独立して開くので、どの Transform device の欄かを鍵に含める。
    GroupTransform { device_id: u64, param: common::model::GroupTransformParam },
    /// マスターの音量 (`Song.master_gain`)。マスターパネルとインスペクタが同時に描くので面を含める。
    MasterGain { surface: crate::state::ParamSurface },
    /// ピアノロールの下段レーン (ベロシティ / 発音確率) のドラッグ。
    NoteLane,
}

/// r.md #115: 変調ラックでポインタが乗っているもの (`Q` のバイパス対象)。 住所は安定 id。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModRackHover {
    /// モジュレーターのヘッダ行 / 展開した本体。
    Source(u32),
    /// routing 1 行 (`ModRouting::id`)。
    Routing(u32),
}

pub struct UiEphemeral {
    /// 配置編集モード (`Alt+F12`、`docs/plan_daw_screen_mv.md` P2)。runner が本体の窓の pointer を
    /// 配置編集へ回す。session-only。
    pub placement_edit: bool,
    /// 画面ごとの書き出しが書き出し用の UI を組んでいる最中 (進捗の modal など、書き出しに映さない
    /// ものを描かない)。runner (`view::runner::screen_export`) がそのフレームの間だけ立てる。
    pub capturing_screen: bool,
    /// いま組んでいる UI の大きさ (px)。runner が `build_root` の前に書く。
    pub screen_size: (f32, f32),
    /// トラックプリセットの保存 / 一覧のダイアログ。`None` = 閉じている。
    pub track_preset_dialog: Option<crate::state::track_preset::TrackPresetDialog>,
    /// ブラウザの、保存しない状態 (見ている分類 / 検索語 / 選択 / 試聴)。
    pub browser: crate::state::browser::BrowserState,
    /// オフライン描画を始めるので終えた録音の知らせ (`handler::ended_recording`)。描き終わるまで持つ。
    pub ended_recordings: Option<crate::handler::ended_recording::EndedRecordings>,
    /// 書き出しサイズで表示 (`docs/plan_daw_screen_mv.md` P3): 窓の UI もプロジェクト解像度で組み、窓に
    /// 収めて出す (画面ごとの書き出しと同じ配置で編集できる)。session-only。
    pub export_size_view: bool,
    /// マスターの映像効果を手元の画面にもかけるか (`docs/plan_daw_screen_mv.md` §6)。session-only
    /// (操作しづらい絵のまま起動しない)。画面ごとの書き出しには、これに依らず常にかかる。
    pub screen_fx_view: bool,
    /// プロジェクトが切り替わるたびに +1 される世代印。
    ///
    /// GPU テクスチャ (`video_texture_cache` / `image_texture_cache`)・
    /// preview のフレームテクスチャ・デコード ring は `Renderer` を持つ runner
    /// でしか解放できないので、AppData 側からは「捨てろ」を **この値の変化**
    /// として伝える。runner は自分が最後に見た世代と比較して破棄する。
    pub project_generation: u64,
    /// `docs/plan_project_tabs.md` §5.6: ドラッグ中に Ctrl+Tab / Ctrl+Shift+Tab が押された
    /// ときの切替先。すぐ切り替えずにアレンジ widget に渡し、運んでいるクリップ /
    /// トラックを payload に昇格させてから切り替える (widget が消費して `None` に戻す)。
    pub pending_tab_switch: Option<common::protocol::ProjectKey>,
    /// §5.6: 閉じたタブの retained widget state (arrangement / piano roll) を捨てる予約。
    /// `AppData` は `Ui` を持たないので、root が毎フレーム drain して
    /// `Ui::remove_widget_state` を呼ぶ。
    pub retained_state_to_drop: Vec<common::protocol::ProjectKey>,
    /// r.md #42: 参照を捨てた **main renderer** の `TextureHandle` の破棄予約。
    ///
    /// `AppData` は `Renderer` を持たない (モデルを GPU に依存させない) ので、
    /// cache を purge する側はここに積むだけにし、runner が毎フレーム drain して
    /// `Renderer::destroy_texture` を呼ぶ。積み忘れると GPU 側 store に entry が
    /// 残り続け、プロジェクトを開き直すたびに VRAM が単調増加する
    /// (サムネイルはネイティブ解像度なので 4K なら 1 枚 33MB)。
    pub pending_texture_destroys: Vec<daw_ui_renderer::TextureHandle>,
    /// r.md #75: 設定 window の「合成の塊の長さ」を drag / text 編集中か
    /// (確定 = 立ち下がりの edge 検出用)。session-only。
    ///
    /// この値の確定は **曲全体の再合成 + app_config.json への書き込み**を意味するので、
    /// drag の per-frame 値では確定させない (掴んで振っている間ずっと engine を叩き、
    /// 毎フレーム設定ファイルを書くことになる)。
    pub voicevox_chunk_editing: bool,
    /// Global Sampler の「長さ (秒)」欄をドラッグ / 入力中か (立ち下がりで確定)。
    pub sampler_secs_editing: bool,
    /// view 層が OS clipboard へ書く保留テキスト。`Ui` を持たない handler (plugin state の収集を待つ
    /// トラック / デバイスの copy / cut、時間の cut) が serialize した envelope JSON をここに積み、
    /// `dispatch_shortcuts` が毎フレーム drain して `Ui::set_clipboard_text` する。
    pub pending_clipboard_write: Option<String>,
    /// 詳細パネルが開いているか (session-only、 Esc / 再クリックで閉じる)。
    pub resource_panel_open: bool,
    /// r.md #48: 設定画面に出すテーマ一覧のキャッシュ (session-only)。
    ///
    /// **毎フレーム作り直してはいけない** — 実体は `themes/` の `read_dir` +
    /// 各ファイルの JSON パースで、描画ループでディスク I/O を回すことになる。
    /// 設定 window を **開いたとき**に 1 回だけ更新する (= 開き直せば新しく置いた
    /// テーマファイルが出る。再起動は不要)。
    pub available_themes: Vec<crate::theme::Theme>,
    /// 履歴パネルが最後に auto-scroll で追従した履歴 index。 現在位置
    /// ([`crate::state::SongDoc::history_current`]) がこれと変わったフレームだけ
    /// current 行が見えるよう scroll offset を合わせ、 手動 scroll は妨げない。
    pub undo_history_follow_pos: usize,
    pub plugin_picker_entries: Vec<PluginPickEntry>,
    pub plugin_picker_visible: Vec<PluginPickEntry>,
    /// プラグインピッカーの検索ボックスに入力中の絞り込みクエリ。
    /// 1 文字毎に [`AppEvent::SetPluginPickerQuery`] で更新し、
    /// [`AppData::refresh_picker_visible`] で絞り込みに使う。
    pub plugin_picker_query: String,
    pub is_plugin_picker_open: bool,
    /// r.md #110: picker を開いた `+ プラグイン` の chain (挿入先)。 `None` = cursor track の
    /// top-level 末尾。 picker が開いている間 (`is_plugin_picker_open`) だけ有効 — 閉じた後の
    /// 値は読まない (`AppData::select_plugin_from_db`)。
    pub plugin_picker_target: Option<common::model::ChainRef>,
    /// 検索結果リスト ([`plugin_picker_visible`]) 内のカーソル位置 (0-based)。
    /// `text_input` focus 中の ↑↓ (gui_01 #057 / Phase 86 `TextInputResponse::nav`)
    /// で [`AppEvent::MovePluginPickerCursor`] を発火して移動し、 Enter で
    /// `plugin_picker_visible.get(cursor)` を確定する。 `refresh_picker_visible` が
    /// 呼ばれる度 (絞り込み再計算 / モーダル open / rescan 完了) に 0 にリセット。
    pub plugin_picker_cursor: usize,
    /// 次の描画で、`plugin_picker_cursor` の行が見える所まで一覧を送る。
    pub plugin_picker_reveal: bool,

    // -------- Font picker (Text クリップのフォント選択) ----------
    /// `available_font_families()` で列挙したシステムフォント名 (キャッシュ)。
    /// 初回 open 時に background thread で 1 度だけ読む (renderer と同じ走査済みの font DB から列挙する。
    /// フォントの追加 / 削除は再起動まで反映されない)。
    pub font_picker_families: Vec<std::sync::Arc<str>>,
    /// background のフォント列挙が走行中。
    pub font_picker_loading: bool,

    /// スピナー回転位相の基準時刻 (construction で固定、単調増加)。
    pub anim_epoch: std::time::Instant,
    /// 現フレームの時刻。`render_frame` 冒頭で 1 度設定し、その frame の
    /// overlay / clip スピナー / engine 未接続判定がすべて**同じ時刻**を読むことで、
    /// 「スピナー描画」と「再描画を続けるか (`voicevox_animating`)」の判定が 5s 境界で
    /// 食い違わないようにする (= 警告へ切り替わる frame を確実に 1 枚描く)。
    pub frame_now: std::time::Instant,
    pub status_message: String,
    /// r.md #71 (プラグインのコピー / 移動): view から **解決済みの shortcut 名** を
    /// 次フレームへ注入する queue。 runner の frame loop が drain して
    /// `UiHost::inject_shortcut` に流す。
    ///
    /// 右クリックメニューの「貼り付け」のように、 キー入力でないのに
    /// 「Ctrl+V と完全に同じ経路」 を起こしたい場面のための seam。 view から
    /// OS クリップボードを別途読むと paste の経路が 2 本になるので、
    /// **shortcut レイヤという一段上の高さ**に注入する (r.md #36 の
    /// `EditorKey` 転送と同じ idiom)。
    pub pending_shortcut_injections: Vec<&'static str>,

    /// Export WAV / Video のレンジピッカーモーダルの状態。 `Some` の
    /// 間だけ `export_range_modal` を描画してレンジ確定を待つ。 確定後は元の
    /// export action (file dialog) を `kind` に応じて起動する。 `None` = 非表示。
    pub export_range_picker: Option<ExportRangePicker>,

    /// 起動時 recovery_dir scan + Open 時 sidecar 検出で蓄積される復元候補。
    /// `recovery_modal` が空でない間 modal を出す。
    pub recovery_candidates: Vec<PathBuf>,
    /// 復元 / 破棄に失敗した候補と、その行に出す文 (status は modal の裏で見えない)。候補と一緒に
    /// `AppData::forget_recovery_candidate` が外す。
    pub recovery_failures: std::collections::HashMap<PathBuf, String>,
    /// `recovery_candidates` を modal に出すかどうか (Dismiss で false)。
    pub show_recovery_modal: bool,
    /// 未保存変更がある状態で「タブを破棄する操作」 (= 終了 / タブを閉じる) を
    /// 行おうとしたとき表示する確認モーダル (`dirty_guard_modal`)。 `Some(action)` の間
    /// モーダルが開き、 「保存」「保存しない」「キャンセル」 を選ばせる。
    /// **モーダルは常にアクティブなタブについて出る** ので、呼び出し側は対象タブへ
    /// 切り替えてから立てる (`docs/plan_project_tabs.md` §5.2)。
    pub dirty_guard: Option<DirtyGuardAction>,
    /// ガードモーダルで「保存して続行」 を選び、保存が済むのを待っている間 `Some` (plugin state の取得か、
    /// 保存先の選択を待つ)。そのタブの保存が済んだら `action` を実行する。保存が失敗 / 取り消しなら捨てる
    /// (後続の手動 save が誤って action を実行しないように)。
    pub guard_after_save: Option<GuardAfterSave>,

    /// 本体窓の xdg-foreign v2 の handle (runner が export して書く)。エディタの親にする (§7.1)。
    pub main_window_foreign_handle: Option<String>,
    /// 本体の中に出しているプラグインエディタの絵 (runner が UI を組む前に書く)。
    pub editor_panels: std::collections::HashMap<common::protocol::DeviceAddr, super::editor_panel::EditorPanel>,
    pub editor_input: super::editor_panel::EditorInput,
    /// 開いたばかりで、画面に出たら focus を渡す浮かぶ画面 (`view::device_windows`)。
    pub focus_on_open: Option<common::protocol::DeviceAddr>,
    /// r.md #141: アレンジのクリップを窓の外へ運んだときに OS のファイルドラッグで渡す素材ファイル。
    /// `AppData::request_os_file_drag` が積み、runner がフレームの後に取り出して
    /// OS のドラッグを始める (空 = 予約なし)。
    pub pending_os_file_drag: Vec<PathBuf>,
    /// いま自分が出している OS のファイルドラッグのファイル (runner が書く。出していなければ空)。
    pub own_file_drag: Vec<PathBuf>,
    /// 動画の書き出し先の選択の返事待ち。
    pub export_dialog: DialogSlot<()>,
    /// Save As の保存先の選択の返事待ち。持ち主 = 保存するタブ (待つ間に別のタブへ移っても、そのタブを保存する)。
    pub save_as_dialog: DialogSlot<ProjectKey>,
}

/// 「保存して続行」の続き ([`UiEphemeral::guard_after_save`])。
#[derive(Debug, Clone, PartialEq)]
pub struct GuardAfterSave {
    /// 保存を待っているタブ。ほかのタブの保存が先に済んでも `action` は実行しない。
    pub project: ProjectKey,
    pub action: DirtyGuardAction,
}
