//! daw_01 のキーボードショートカット定義 (SSoT)。
//!
//! 全ショートカットは [`SHORTCUTS`] と、面がキーを受け取っている間だけ効く [`SCOPED`] で `(name, keys, category,
//! description)` を宣言する。実際のキー登録 ([`daw_shortcut_map`]) と F1 の一覧
//! オーバーレイ (`shortcuts_help`) は **どちらもこの 2 つから派生** する。
//! 将来キーバインドを設定可能にする際もこのテーブルが入口になる。
//!
//! `Ui::take_shortcut(name)` で root 末尾 (`root.rs::dispatch_shortcuts`) から拾って
//! AppEvent に変換する。`name` の文字列はそのまま `take_shortcut` の引数になるので
//! 変更しないこと。
//!
//! r.md #67: 「typing 中はテキスト入力に譲る」 (`typing_only`) と「押しっぱなしで連射してよい」
//! (`repeatable`) も **この表が宣言する**。 daw-ui core 側は宣言を引くだけで name を知らない
//! (旧 `is_typing_only_shortcut` が `piano_roll.edit_lyric` 等を名前でハードコードしていた
//! ドメイン知識の漏れを解消)。
//!
//! NOTE: `Shortcut::parse` が受理するキー表記は alphanumeric / 特殊キー / F1-F24 /
//! 記号 11 種 (`/` `;` `,` `.` `-` `=` `[` `]` `\` `'` `` ` ``)。`+` は区切り文字。

use daw_ui_core::{ShortcutMap, UiHost};

use crate::app::AppData;

/// 一覧オーバーレイのカテゴリ。表示はこの enum 単位でグルーピングする。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShortcutCategory {
    File,
    Edit,
    Transport,
    Track,
    ClipNote,
    Automation,
    GridView,
    Browser,
    AudioEditor,
    Help,
}

impl ShortcutCategory {
    /// 一覧の見出しに使う日本語ラベル。
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::File => "ファイル",
            Self::Edit => "編集",
            Self::Transport => "再生",
            Self::Track => "トラック",
            Self::ClipNote => "クリップ・ノート",
            Self::Automation => "オートメーション",
            Self::GridView => "グリッド・表示",
            Self::Browser => "ブラウザ",
            Self::AudioEditor => "オーディオエディタ",
            Self::Help => "ヘルプ",
        }
    }
}

/// キーボードショートカット 1 件の定義 (SSoT)。
pub struct ShortcutDef {
    /// `take_shortcut` で使うシンボル名。
    pub name: &'static str,
    /// 割り当てキー。先頭が主表記、以降は alias (例: redo は Ctrl+Shift+Z / Ctrl+Y)。
    pub keys: &'static [&'static str],
    pub category: ShortcutCategory,
    /// 一覧に出す日本語説明。文脈で挙動が変わるものは括弧で補足する。
    pub description: &'static str,
    /// `true` のものは一覧に出さない (開発用など)。キー登録はされる。
    pub hidden: bool,
    /// r.md #36: **プラグインエディタ窓など daw_gui の外にフォーカスがあるとき**も
    /// 効かせるショートカット。 `true` の行のキーだけが plugin-host へ転送対象として
    /// 通知され、 **プラグインより先にホストが取って** daw_gui へ返す (プラグインには届かない)。
    ///
    /// ここが「どのキーを外部窓から拾うか」 の唯一の宣言。 plugin-host 側にも
    /// プレビュー窓側にも同じ知識を複製しない。
    ///
    /// 立ててよいのは **プラグインのテキスト入力と競合しても実害が小さく、 かつ
    /// フォーカスがどこにあっても効いてほしい** ものに限る。 素の英数字キー
    /// (P / R / F / S / D / …) はプラグイン自身のショートカットと衝突するので立てない。
    pub forward_from_external_window: bool,
    /// `true` の行は **テキスト入力中は global 発火させない** (daw-ui core の
    /// `ShortcutMap::set_typing_only`)。 入力欄が focus されているフレームでは shortcut 層が
    /// 消費せず、 text_input に届く。
    ///
    /// 立てるべきなのは「テキスト編集中は編集側の意味になるキー」:
    /// Ctrl+A / Delete / Ctrl+X / Ctrl+C / Ctrl+V / Ctrl+Z / Ctrl+Y、 Home / End / **矢印** のような
    /// 非 char のカーソル移動キー、 素キー (`L`)。
    ///
    /// 非 char キー (矢印 / Home / End) は core の `bare_char_key` 判定に該当しないので、
    /// ここを立て忘れると **入力欄のカーソル移動が丸ごと死ぬ**。
    pub typing_only: bool,
    /// `true` の行は **OS のキーリピート (押しっぱなし) でも発火** する
    /// (daw-ui core の `ShortcutMap::set_repeatable`)。
    ///
    /// 既定は false。 shortcut は Delete / 複製のような離散コマンドなので、 repeat で
    /// 連射されると「Delete 長押しでトラックが次々消える」 類の破壊的挙動になる (r.md #43)。
    /// 連続適用が自然な nudge 系 (矢印でノートを 1 グリッドずつ動かす、 r.md #67) だけ立てる。
    pub repeatable: bool,
}

/// `Enter` の shortcut 名。1 つのキーは 1 つの名前でしか届かないので、Enter を使う面は全部これを取る
/// (ランチャーの選択セルを撃つ / daw-ui の `ModalStyle::close_on_enter` の dialog を閉じる — 名前は daw-ui と共通)。
/// モーダルを開いている間は背後の面が `take_shortcut` で取れない (daw-ui の guard) ので、取り合いにはならない。
pub const ENTER: &str = "enter";

/// 保存の確認に「はい」(保存する) と答えるキーの shortcut 名。
pub const CONFIRM_YES: &str = "daw.confirm_yes";
/// 保存の確認に「いいえ」(保存しない) と答えるキーの shortcut 名。
pub const CONFIRM_NO: &str = "daw.confirm_no";

/// 全キーボードショートカット。カテゴリ順 = 一覧の表示順。
///
/// ここに 1 行足すだけで「キー登録」と「F1 一覧」の両方に反映される。
pub static SHORTCUTS: &[ShortcutDef] = &[
    // ----- ファイル -----
    ShortcutDef { name: "new", keys: &["Ctrl+N"], category: ShortcutCategory::File, description: "新しいタブに新規プロジェクト", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "open", keys: &["Ctrl+O"], category: ShortcutCategory::File, description: "プロジェクトを開く (新しいタブ)", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    // `docs/plan_project_tabs.md` §5.3: プロジェクトタブ。Ctrl+Tab はドラッグ中も効く
    // (運んでいるクリップを別タブへ持ち込む、Q10)。
    ShortcutDef { name: "daw.tab_next", keys: &["Ctrl+Tab"], category: ShortcutCategory::File, description: "次のプロジェクトタブへ", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.tab_prev", keys: &["Ctrl+Shift+Tab"], category: ShortcutCategory::File, description: "前のプロジェクトタブへ", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.tab_close", keys: &["Ctrl+W"], category: ShortcutCategory::File, description: "プロジェクトタブを閉じる (プラグインの画面ではその画面)", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "save", keys: &["Ctrl+S"], category: ShortcutCategory::File, description: "保存", hidden: false, forward_from_external_window: true, typing_only: false, repeatable: false },
    ShortcutDef { name: "save_as", keys: &["Ctrl+Shift+S"], category: ShortcutCategory::File, description: "名前を付けて保存", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.export_wav", keys: &["Ctrl+E"], category: ShortcutCategory::File, description: "WAV 書き出し", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    // r.md #61: 終了。3 つの bool はいずれも **立てない**:
    // - `forward_from_external_window`: プラグインエディタにフォーカスがある状態の
    //   Ctrl+Q はそのプラグイン自身の binding である可能性が高く、DAW ごと終了する
    //   のは驚きが大きすぎる (Ctrl+S = 保存とは破壊性が違う)。
    // - `typing_only`: Ctrl+Q はテキスト編集の意味を持たないので、入力欄に focus が
    //   あるときだけ text_input へ譲る理由が無い。
    // - `repeatable`: 終了は離散コマンド。押しっぱなしで連発する意味が無い。
    ShortcutDef { name: "quit", keys: &["Ctrl+Q"], category: ShortcutCategory::File, description: "終了", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    // 保存の確認 (`dirty_guard_modal`) だけが取る。
    ShortcutDef { name: CONFIRM_YES, keys: &["Y"], category: ShortcutCategory::File, description: "保存の確認: 保存して閉じる / 終了、保存した時点に戻す", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: CONFIRM_NO, keys: &["N"], category: ShortcutCategory::File, description: "保存の確認: 保存せず閉じる / 終了、戻すのをやめる", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    // ----- 編集 -----
    ShortcutDef { name: "undo", keys: &["Ctrl+Z"], category: ShortcutCategory::Edit, description: "元に戻す", hidden: false, forward_from_external_window: false, typing_only: true, repeatable: false },
    ShortcutDef { name: "redo", keys: &["Ctrl+Shift+Z", "Ctrl+Y"], category: ShortcutCategory::Edit, description: "やり直し", hidden: false, forward_from_external_window: false, typing_only: true, repeatable: false },
    ShortcutDef { name: "daw.toggle_undo_history", keys: &["Ctrl+Alt+Z"], category: ShortcutCategory::Edit, description: "編集履歴パネルを開く / 閉じる", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    // r.md #48: 設定 (テーマ選択)。REAPER の Options > Preferences と同じ Ctrl+P。
    ShortcutDef { name: "daw.toggle_settings", keys: &["Ctrl+P"], category: ShortcutCategory::Edit, description: "設定を開く / 閉じる", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    // r.md #54: 範囲のラウドネスをオフラインで解析する (WAV 書き出し Ctrl+E と同じ「実行系」)。
    ShortcutDef { name: "daw.analyze_loudness", keys: &["Ctrl+L"], category: ShortcutCategory::File, description: "範囲のラウドネスを解析 (EBU R128)", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "cut", keys: &["Ctrl+X"], category: ShortcutCategory::Edit, description: "カット (選択中の面)", hidden: false, forward_from_external_window: false, typing_only: true, repeatable: false },
    ShortcutDef { name: "copy", keys: &["Ctrl+C"], category: ShortcutCategory::Edit, description: "コピー (選択中の面)", hidden: false, forward_from_external_window: false, typing_only: true, repeatable: false },
    ShortcutDef { name: "paste", keys: &["Ctrl+V"], category: ShortcutCategory::Edit, description: "ペースト", hidden: false, forward_from_external_window: false, typing_only: true, repeatable: false },
    ShortcutDef { name: "select_all", keys: &["Ctrl+A"], category: ShortcutCategory::Edit, description: "すべて選択 (文脈依存)", hidden: false, forward_from_external_window: false, typing_only: true, repeatable: false },
    ShortcutDef { name: "delete", keys: &["Delete"], category: ShortcutCategory::Edit, description: "削除 (選択中の面)", hidden: false, forward_from_external_window: false, typing_only: true, repeatable: false },
    ShortcutDef { name: "escape", keys: &["Esc"], category: ShortcutCategory::Edit, description: "閉じる / 選択解除 / 編集をキャンセル", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    // ----- 再生 -----
    ShortcutDef { name: "daw.play_toggle", keys: &["Space"], category: ShortcutCategory::Transport, description: "再生 / 停止", hidden: false, forward_from_external_window: true, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.play_continue", keys: &["Shift+Space"], category: ShortcutCategory::Transport, description: "停止した位置から再生を続ける (ホームは動かない)", hidden: false, forward_from_external_window: true, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.toggle_loop", keys: &["P"], category: ShortcutCategory::Transport, description: "ループ ON / OFF", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.loop_selected_clip", keys: &["R"], category: ShortcutCategory::Transport, description: "選択クリップの範囲をループして再生 (再押下で解除、未選択ならループ ON/OFF)", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.play_from_cursor", keys: &["F"], category: ShortcutCategory::Transport, description: "カーソル位置から再生 (Alt で吸着なし)", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.goto_timeline_home", keys: &["Home"], category: ShortcutCategory::Transport, description: "プレイヘッドを最後のクリップ先頭へ (再押下で 1.1.1)", hidden: false, forward_from_external_window: false, typing_only: true, repeatable: false },
    ShortcutDef { name: "daw.goto_timeline_end", keys: &["End"], category: ShortcutCategory::Transport, description: "プレイヘッドを最後のクリップの後ろへ", hidden: false, forward_from_external_window: false, typing_only: true, repeatable: false },
    ShortcutDef { name: "daw.cycle_arrange_follow", keys: &["Alt+F"], category: ShortcutCategory::Transport, description: "再生追従スクロール: OFF → 連続 → ページ を循環", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    // r.md #113: 窓が開いている間は鍵盤に使うキー (Z..P 等) が key grab に横取りされ、
    // それらに bind された素キー shortcut (S / Q / D / E ...) は効かない (docs/plan_virtual_keyboard.md)。
    ShortcutDef { name: "daw.toggle_virtual_keyboard", keys: &["K"], category: ShortcutCategory::Transport, description: "仮想鍵盤 (PC キーボードで演奏) を開く / 閉じる", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.toggle_automation_lanes", keys: &["Alt+A"], category: ShortcutCategory::Automation, description: "全オートメーションレーンの表示 / 非表示 (1 本でも隠れていれば全部出す)", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    // Live §6.11 "…Time" (docs/plan_time_ops.md): 範囲選択の **時間そのもの** を全トラック
    // 縦断で動かす。 キーは Live と同じ。 `Ctrl+Shift+Delete` は素の Delete と同じく
    // typing 中に食わないよう typing_only。
    ShortcutDef { name: "daw.cut_time", keys: &["Ctrl+Shift+X"], category: ShortcutCategory::Edit, description: "時間をカット: 範囲の時間を全トラックから切り取って詰める (clipboard へ)", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.copy_time", keys: &["Ctrl+Shift+C"], category: ShortcutCategory::Edit, description: "時間をコピー: 範囲の時間を全トラックぶん clipboard へ写す", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.paste_time", keys: &["Ctrl+Shift+V"], category: ShortcutCategory::Edit, description: "時間を貼り付け: clipboard の時間を範囲の先頭に差し込む (以降を押し出す)", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.duplicate_time", keys: &["Ctrl+Shift+D"], category: ShortcutCategory::Edit, description: "時間を複製: 範囲を直後に時間ごと複製する (以降を押し出す)", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.delete_time", keys: &["Ctrl+Shift+Delete"], category: ShortcutCategory::Edit, description: "時間を削除: 範囲の時間を全トラックから取り除いて詰める", hidden: false, forward_from_external_window: false, typing_only: true, repeatable: false },
    ShortcutDef { name: "daw.insert_silence", keys: &["Ctrl+I"], category: ShortcutCategory::Edit, description: "無音を挿入: 範囲の先頭に範囲の長さぶんの空き時間を差し込む", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    // ----- トラック -----
    ShortcutDef { name: "daw.add_track", keys: &["Ctrl+T"], category: ShortcutCategory::Track, description: "トラックを追加", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.add_plugin", keys: &["T"], category: ShortcutCategory::Track, description: "選択トラックにプラグインを追加 (マスターではエフェクト)", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.group_tracks", keys: &["Ctrl+G"], category: ShortcutCategory::Track, description: "選択トラックをグループ化", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.ungroup_tracks", keys: &["Alt+G"], category: ShortcutCategory::Track, description: "グループを解除", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.toggle_track_solo", keys: &["S"], category: ShortcutCategory::Track, description: "カーソル下 / インスペクタに表示中のトラックをソロ切替 (素早く 2 回でそのトラックだけ)", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.toggle_mute", keys: &["Q"], category: ShortcutCategory::Track, description: "選択 / カーソル下のものをミュート・バイパス切替 (トラックは無効化)", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    // ----- クリップ・ノート -----
    ShortcutDef { name: "daw.duplicate_clip_shared", keys: &["D"], category: ShortcutCategory::ClipNote, description: "クリップ/トラックを複製 (共有・リンク)。ノートやオーディオエディタの範囲を選択中はその複製", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.duplicate_clip_unique", keys: &["Alt+D"], category: ShortcutCategory::ClipNote, description: "クリップ/トラックを複製 (独立コピー)。オーディオエディタの範囲を選択中はその複製", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.split_clip_at_cursor", keys: &["E"], category: ShortcutCategory::ClipNote, description: "カーソル位置でクリップ / ノートを分割", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.split_clip_at_cursor_no_snap", keys: &["Alt+E"], category: ShortcutCategory::ClipNote, description: "クリップ / ノートを分割 (スナップ無効)", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    // r.md #132: 対象は E と同じ (ノート / クリップ / オーディオエディタの event)。
    ShortcutDef { name: "daw.split_at_grid", keys: &["Shift+E"], category: ShortcutCategory::ClipNote, description: "グリッド線ごとにクリップ / ノートを分割", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.glue_selected_clips", keys: &["J"], category: ShortcutCategory::ClipNote, description: "範囲を 1 クリップに結合 (ピアノロールでは同じ音のノートを結合)", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.rename_clip", keys: &["F2"], category: ShortcutCategory::ClipNote, description: "クリップ / トラック名を変更", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.quantize", keys: &["Ctrl+U"], category: ShortcutCategory::ClipNote, description: "選択ノートの始まり / オートメーションの点を格子に揃える", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.quantize_pitches_to_scale", keys: &["Shift+P"], category: ShortcutCategory::ClipNote, description: "選択ノートの音程をスケールに補正", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "add_note", keys: &["Insert"], category: ShortcutCategory::ClipNote, description: "ノートを追加 (ピアノロール)", hidden: false, forward_from_external_window: false, typing_only: true, repeatable: false },
    ShortcutDef { name: "piano_roll.edit_lyric", keys: &["L"], category: ShortcutCategory::ClipNote, description: "選んだノートの歌詞を直す (ピアノロール)", hidden: false, forward_from_external_window: false, typing_only: true, repeatable: false },
    // ----- r.md #67: カーソルキーでノートを編集 (ピアノロール、 ノート選択中のみ) -----
    // 無修飾 = 位置 / Ctrl = そのノート自身の量 (長さ) / Shift = 大きいステップ /
    // Alt = スナップ一時無効、 という daw_01 全体の修飾キー規約に揃えてある
    // (Ableton Live / Bitwig / Cubase Nudge と各行が一致)。
    // 全行 typing_only (矢印は非 char キーなので、 立てないと入力欄のカーソル移動が死ぬ) +
    // repeatable (押しっぱなしで連続移動)。 プラグイン窓へは転送しない
    // (プラグイン自身のテキスト入力・リスト移動を奪わないため)。
    ShortcutDef { name: "daw.nudge_note_left", keys: &["Left"], category: ShortcutCategory::ClipNote, description: "選択ノートをグリッド 1 つ分 左へ (ピアノロール)", hidden: false, forward_from_external_window: false, typing_only: true, repeatable: true },
    ShortcutDef { name: "daw.nudge_note_right", keys: &["Right"], category: ShortcutCategory::ClipNote, description: "選択ノートをグリッド 1 つ分 右へ (ピアノロール)", hidden: false, forward_from_external_window: false, typing_only: true, repeatable: true },
    ShortcutDef { name: "daw.nudge_note_left_bar", keys: &["Shift+Left"], category: ShortcutCategory::ClipNote, description: "選択ノートを 1 小節分 左へ", hidden: false, forward_from_external_window: false, typing_only: true, repeatable: true },
    ShortcutDef { name: "daw.nudge_note_right_bar", keys: &["Shift+Right"], category: ShortcutCategory::ClipNote, description: "選択ノートを 1 小節分 右へ", hidden: false, forward_from_external_window: false, typing_only: true, repeatable: true },
    ShortcutDef { name: "daw.nudge_note_left_fine", keys: &["Alt+Left"], category: ShortcutCategory::ClipNote, description: "選択ノートを微小量 左へ (スナップ無効)", hidden: false, forward_from_external_window: false, typing_only: true, repeatable: true },
    ShortcutDef { name: "daw.nudge_note_right_fine", keys: &["Alt+Right"], category: ShortcutCategory::ClipNote, description: "選択ノートを微小量 右へ (スナップ無効)", hidden: false, forward_from_external_window: false, typing_only: true, repeatable: true },
    ShortcutDef { name: "daw.nudge_note_shorter", keys: &["Ctrl+Left"], category: ShortcutCategory::ClipNote, description: "選択ノートをグリッド 1 つ分 短く", hidden: false, forward_from_external_window: false, typing_only: true, repeatable: true },
    ShortcutDef { name: "daw.nudge_note_longer", keys: &["Ctrl+Right"], category: ShortcutCategory::ClipNote, description: "選択ノートをグリッド 1 つ分 長く", hidden: false, forward_from_external_window: false, typing_only: true, repeatable: true },
    ShortcutDef { name: "daw.nudge_note_up", keys: &["Up"], category: ShortcutCategory::ClipNote, description: "選択ノートを半音 (スケール表示中はスケール音) 上へ / コードを半音上へ", hidden: false, forward_from_external_window: false, typing_only: true, repeatable: true },
    ShortcutDef { name: "daw.nudge_note_down", keys: &["Down"], category: ShortcutCategory::ClipNote, description: "選択ノートを半音 (スケール表示中はスケール音) 下へ / コードを半音下へ", hidden: false, forward_from_external_window: false, typing_only: true, repeatable: true },
    ShortcutDef { name: "daw.nudge_note_octave_up", keys: &["Shift+Up"], category: ShortcutCategory::ClipNote, description: "選択ノートを 1 オクターブ上へ", hidden: false, forward_from_external_window: false, typing_only: true, repeatable: true },
    ShortcutDef { name: "daw.nudge_note_octave_down", keys: &["Shift+Down"], category: ShortcutCategory::ClipNote, description: "選択ノートを 1 オクターブ下へ", hidden: false, forward_from_external_window: false, typing_only: true, repeatable: true },
    // ----- オートメーション -----
    ShortcutDef { name: "daw.add_automation_from_last_touched", keys: &["A"], category: ShortcutCategory::Automation, description: "最後に触れたパラメータのレーンを追加", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    // ----- グリッド・表示 -----
    ShortcutDef { name: "daw.toggle_snap", keys: &["G"], category: ShortcutCategory::GridView, description: "グリッドスナップ ON / OFF", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.fit_view", keys: &["X"], category: ShortcutCategory::GridView, description: "表示をフィット (アレンジは直前のズームへ)", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.zoom_selected_clip", keys: &["Z"], category: ShortcutCategory::GridView, description: "選択クリップへ段階ズーム (アレンジ)", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.narrow_grid", keys: &["1"], category: ShortcutCategory::GridView, description: "グリッドを細かく", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.widen_grid", keys: &["2"], category: ShortcutCategory::GridView, description: "グリッドを粗く", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.toggle_triplet", keys: &["3"], category: ShortcutCategory::GridView, description: "三連符グリッド ON / OFF", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.toggle_screen_overlay", keys: &["Shift+F12"], category: ShortcutCategory::GridView, description: "映像トラックを本体の画面に重ねて表示する / しない", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.toggle_placement_edit", keys: &["Alt+F12"], category: ShortcutCategory::GridView, description: "映像の配置を本体の画面の上でドラッグして直すモードに入る / 出る", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.toggle_export_size_view", keys: &["Ctrl+F12"], category: ShortcutCategory::GridView, description: "本体の画面を書き出しサイズ (プロジェクト解像度) で組んで表示する / しない", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.toggle_screen_fx_view", keys: &["Ctrl+Shift+F12"], category: ShortcutCategory::GridView, description: "マスターの映像効果を手元の画面にもかける / かけない", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    // カメラのレーン。F9 / F10 はエディタの窓からも転送する別名 (素の C はプラグイン側の打鍵なので転送しない)。
    ShortcutDef { name: "daw.put_shot", keys: &["C"], category: ShortcutCategory::GridView, description: "今の画面をカメラのショットとして再生位置に置く", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.put_shot_global", keys: &["F9"], category: ShortcutCategory::GridView, description: "今の画面をカメラのショットとして再生位置に置く (プラグインのエディタからも)", hidden: false, forward_from_external_window: true, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.toggle_camera", keys: &["Shift+C"], category: ShortcutCategory::GridView, description: "カメラ (ショットに合わせて画面を切り替える) を ON / OFF", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.toggle_camera_global", keys: &["F10"], category: ShortcutCategory::GridView, description: "カメラを ON / OFF (プラグインのエディタからも)", hidden: false, forward_from_external_window: true, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.toggle_camera_lane", keys: &["Alt+C"], category: ShortcutCategory::GridView, description: "カメラのレーンを表示する / 隠す", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.toggle_preview_window", keys: &["F12"], category: ShortcutCategory::GridView, description: "ビデオプレビューウィンドウを開く / 閉じる", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.toggle_master_panel", keys: &["M", "Ctrl+Alt+M"], category: ShortcutCategory::GridView, description: "マスターパネル (フェーダー + 各種メーター) を開く / 閉じる", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    // r.md #96: Bitwig の `B` (Mixer パネル toggle) 流。素の英字キーなので typing 中は
    // core の `bare_char_key` 逃がしで自動的に入力欄へ譲る (S / G と同じ扱い)。
    ShortcutDef { name: "daw.toggle_mixer_panel", keys: &["B"], category: ShortcutCategory::GridView, description: "ミキサーを開く / 閉じる", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    // 右カラムの段 (アレンジ / Mixer / エディタ) の残り 2 つ。`B` の仲間で揃える。
    ShortcutDef { name: "daw.toggle_editor_panel", keys: &["Alt+B"], category: ShortcutCategory::GridView, description: "エディタ (Piano Roll / Sampler / MIDI Capture) を開く / 閉じる", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.toggle_arrangement_collapsed", keys: &["Ctrl+Alt+B"], category: ShortcutCategory::GridView, description: "アレンジを畳む / 戻す (Mixer とエディタで画面を使う)", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    // r.md #158: Logic Pro の `I` (View > Show Inspector) と同キー。素の英字キーなので typing 中は入力欄へ譲る。
    ShortcutDef { name: "daw.toggle_inspector", keys: &["I"], category: ShortcutCategory::GridView, description: "インスペクタを開く / 閉じる (画面左)", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.toggle_browser", keys: &["F4"], category: ShortcutCategory::Browser, description: "ブラウザを開く / 閉じる (画面左端)", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.browser_find", keys: &["Ctrl+F"], category: ShortcutCategory::Browser, description: "ブラウザで検索する (前の検索語は選択済み)", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    // r.md #87 (クリップランチャー、計画書 Q5-b): 両方 → ランチャーのみ → アレンジのみ を巡回。
    // Ableton と同じ `Tab` 単体。daw-ui core の default binding には `tab_next` / `tab_prev`
    // (Tab focus traversal) があるが、**daw_gui はこの表からしか map を組まない**
    // (`daw_shortcut_map` は `ShortcutMap::new()` 始まり) ので、ここに宣言しなければ
    // Tab は完全にこちらのもの。traversal 側は `Ui::focusable` の登録が daw_gui / daw-ui
    // widget に 1 つも無く実挙動が無かったため、宣言ごと落とした。
    // `typing_only` は立てる — 名前の編集中に Tab で帯が飛ぶのは事故なので、
    // テキスト入力中は shortcut 層で消費しない。
    ShortcutDef { name: "daw.cycle_launcher_layout", keys: &["Tab"], category: ShortcutCategory::GridView, description: "ランチャー帯の表示を巡回 (両方 → ランチャーのみ → アレンジのみ)。ミキサーの上では、ミキサーのセッションビューを開閉", hidden: false, forward_from_external_window: false, typing_only: true, repeatable: false },
    // ランチャーのセルを撃つ。矢印での選択移動は **既存の nudge 系 binding
    // (`daw.nudge_note_*`) を文脈で振り分ける** ので、ここに行を足さない —
    // `ShortcutMap::matches` は同じキーに複数の name が bind されていても
    // **先勝ちで 1 つしか返さない**ので、`Left` を 2 つ宣言すると後の行は
    // 永久に発火しない (先に宣言されている nudge が全部取る)。
    // 削除 (`Delete`) と複製 (`Ctrl+D`) も同じ理由で既存 binding に合流する。
    ShortcutDef { name: ENTER, keys: &["Enter"], category: ShortcutCategory::GridView, description: "ランチャーの選択セルを撃つ (空セルはその行を停止)", hidden: false, forward_from_external_window: false, typing_only: true, repeatable: false },
    ShortcutDef { name: "daw.close_all_device_windows", keys: &["Ctrl+Shift+W"], category: ShortcutCategory::GridView, description: "開いているプラグインの画面をまとめて閉じる", hidden: false, forward_from_external_window: true, typing_only: false, repeatable: false },
    // ----- オーディオエディタ -----
    ShortcutDef { name: "daw.duplicate_audio_event", keys: &["Ctrl+D"], category: ShortcutCategory::AudioEditor, description: "選択範囲の音をすぐ後ろへ複製", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.next_audio_event", keys: &["Ctrl+]"], category: ShortcutCategory::AudioEditor, description: "次のオーディオイベントへ", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.prev_audio_event", keys: &["Ctrl+["], category: ShortcutCategory::AudioEditor, description: "前のオーディオイベントへ", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    ShortcutDef { name: "daw.auto_warp_clip", keys: &["Alt+W"], category: ShortcutCategory::AudioEditor, description: "選択オーディオクリップを自動ワープ (transient を拍グリッドに整列)", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    // ----- ヘルプ -----
    ShortcutDef { name: "daw.toggle_help", keys: &["F1"], category: ShortcutCategory::Help, description: "このショートカット一覧を開く / 閉じる", hidden: false, forward_from_external_window: false, typing_only: false, repeatable: false },
    // NOTE: `daw.synthesize_vocal` (旧 V) は PR-V4 で builtin VOICEVOX plugin の
    // 自動 synth に置き換わり dispatch から削除された。死蔵 bind なのでこのテーブルにも
    // 載せない (= キー登録もしない)。再 synth は notes を編集すれば自動 trigger される。
];

/// ある面がキーを受け取っている間だけ効く割り当て。[`SHORTCUTS`] と同じキーがあれば、こちらが先に取る。
pub struct ScopedShortcuts {
    /// [`key_scope`] の答え。
    pub scope: &'static str,
    pub defs: &'static [ShortcutDef],
}

const BROWSER_SCOPE: &str = "browser";
const FM4_PRESETS_SCOPE: &str = "fm4_presets";

pub const SCOPED: &[ScopedShortcuts] = &[
    ScopedShortcuts { scope: BROWSER_SCOPE, defs: BROWSER_KEYS },
    ScopedShortcuts { scope: FM4_PRESETS_SCOPE, defs: FM4_PRESET_KEYS },
];

/// ブラウザの一覧を最後に押した間のキー ([`AppData::browser_has_keys`])。
const BROWSER_KEYS: &[ShortcutDef] = &[
    ShortcutDef { name: "daw.browser_up", keys: &["Up"], category: ShortcutCategory::Browser, description: "一覧: 上の行", hidden: false, forward_from_external_window: false, typing_only: true, repeatable: true },
    ShortcutDef { name: "daw.browser_down", keys: &["Down"], category: ShortcutCategory::Browser, description: "一覧: 下の行", hidden: false, forward_from_external_window: false, typing_only: true, repeatable: true },
    ShortcutDef { name: "daw.browser_in", keys: &["Right"], category: ShortcutCategory::Browser, description: "一覧: 開く / 中へ / 試聴", hidden: false, forward_from_external_window: false, typing_only: true, repeatable: false },
    ShortcutDef { name: "daw.browser_out", keys: &["Left"], category: ShortcutCategory::Browser, description: "一覧: 閉じる / 親へ", hidden: false, forward_from_external_window: false, typing_only: true, repeatable: false },
    ShortcutDef { name: "daw.browser_activate", keys: &["Enter"], category: ShortcutCategory::Browser, description: "一覧: 選択中のトラックへ入れる", hidden: false, forward_from_external_window: false, typing_only: true, repeatable: false },
    ShortcutDef { name: "daw.browser_tag_1", keys: &["1"], category: ShortcutCategory::Browser, description: "一覧: コレクション 1〜7 に入れる / 外す", hidden: false, forward_from_external_window: false, typing_only: true, repeatable: false },
    ShortcutDef { name: "daw.browser_tag_2", keys: &["2"], category: ShortcutCategory::Browser, description: "一覧: コレクション 2 に入れる / 外す", hidden: true, forward_from_external_window: false, typing_only: true, repeatable: false },
    ShortcutDef { name: "daw.browser_tag_3", keys: &["3"], category: ShortcutCategory::Browser, description: "一覧: コレクション 3 に入れる / 外す", hidden: true, forward_from_external_window: false, typing_only: true, repeatable: false },
    ShortcutDef { name: "daw.browser_tag_4", keys: &["4"], category: ShortcutCategory::Browser, description: "一覧: コレクション 4 に入れる / 外す", hidden: true, forward_from_external_window: false, typing_only: true, repeatable: false },
    ShortcutDef { name: "daw.browser_tag_5", keys: &["5"], category: ShortcutCategory::Browser, description: "一覧: コレクション 5 に入れる / 外す", hidden: true, forward_from_external_window: false, typing_only: true, repeatable: false },
    ShortcutDef { name: "daw.browser_tag_6", keys: &["6"], category: ShortcutCategory::Browser, description: "一覧: コレクション 6 に入れる / 外す", hidden: true, forward_from_external_window: false, typing_only: true, repeatable: false },
    ShortcutDef { name: "daw.browser_tag_7", keys: &["7"], category: ShortcutCategory::Browser, description: "一覧: コレクション 7 に入れる / 外す", hidden: true, forward_from_external_window: false, typing_only: true, repeatable: false },
    ShortcutDef { name: "daw.browser_clear_tags", keys: &["0"], category: ShortcutCategory::Browser, description: "一覧: コレクションから全部外す", hidden: false, forward_from_external_window: false, typing_only: true, repeatable: false },
];

/// FM シンセの音色の一覧を開いている間のキー。
const FM4_PRESET_KEYS: &[ShortcutDef] = &[
    ShortcutDef { name: "daw.fm4_preset_up", keys: &["Up"], category: ShortcutCategory::Browser, description: "", hidden: true, forward_from_external_window: false, typing_only: true, repeatable: true },
    ShortcutDef { name: "daw.fm4_preset_down", keys: &["Down"], category: ShortcutCategory::Browser, description: "", hidden: true, forward_from_external_window: false, typing_only: true, repeatable: true },
];

/// いまキーを受け取っている面 (手前のものから)。
fn key_scope(app: &AppData) -> Option<&'static str> {
    if app.loudness_in_progress() {
        // Esc (中止) だけを通す (`root::dispatch_shortcuts`)。
        None
    } else if app.cur.peph.fm4_preset.browser.is_some() {
        Some(FM4_PRESETS_SCOPE)
    } else {
        app.browser_has_keys().then_some(BROWSER_SCOPE)
    }
}

/// 全部の割り当て (`None` = いつでも効く)。
pub fn all() -> impl Iterator<Item = (Option<&'static str>, &'static ShortcutDef)> {
    let scoped = SCOPED.iter().flat_map(|s| s.defs.iter().map(|d| (Some(s.scope), d)));
    SHORTCUTS.iter().map(|d| (None, d)).chain(scoped)
}

/// 本体の窓のキーの割り当てを `host` に入れる。
pub fn install(host: &mut UiHost<AppData>) {
    *host.shortcut_map_mut() = daw_shortcut_map();
    host.set_key_scope(key_scope);
}

/// [`SHORTCUTS`] と [`SCOPED`] から実際の `ShortcutMap` を構築する。面ごとのキーは [`install`] で入れた窓でだけ効く。
#[must_use]
pub fn daw_shortcut_map() -> ShortcutMap {
    let mut m = ShortcutMap::new();
    for (scope, def) in all() {
        for &key in def.keys {
            match scope {
                None => m.bind(def.name, key),
                Some(scope) => m.bind_in(scope, def.name, key),
            }
        }
        // 属性は name 単位 (alias が複数あっても 1 度で足りる)。
        if def.typing_only {
            m.set_typing_only(def.name);
        }
        if def.repeatable {
            m.set_repeatable(def.name);
        }
    }
    m
}

/// メニュー項目の右端に出すキーバインドヒント (`MenuItemSpec::shortcut_hint`)。
/// [`SHORTCUTS`] の **主表記** (= `keys` の先頭) を返す。表に無い名前は `None`。
///
/// 「どのキーが割り当たっているか」の SSoT は [`SHORTCUTS`] なので、メニュー側に
/// "Ctrl+Q" のような文字列を焼き込まない (将来キーバインドを設定可能にしたとき、
/// 表示だけ古いまま残るのを防ぐ)。
#[must_use]
pub fn shortcut_hint(name: &str) -> Option<String> {
    find(name).and_then(|d| d.keys.first()).map(|k| (*k).to_string())
}

/// 一覧に出す説明文 (同じことをするボタンの吹き出しに使う)。
#[must_use]
pub fn description(name: &str) -> Option<&'static str> {
    find(name).map(|d| d.description)
}

fn find(name: &str) -> Option<&'static ShortcutDef> {
    all().map(|(_, d)| d).find(|d| d.name == name)
}

/// プラグインのエディタ窓で押したとき、そのエディタだけを閉じるキー。本体窓の同じキーは、focus のある浮かぶ画面か、
/// 無ければプロジェクトタブを閉じる (どれも「前面のものを閉じる」)。効き先が窓で変わるので [`SHORTCUTS`] の行にはしない。
const CLOSE_FOCUSED_EDITOR_KEY: &str = "Ctrl+W";

/// プラグインのエディタ窓から転送されてきたキーの意味。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForwardedKey {
    /// 本体窓で押したのと同じ shortcut。
    Shortcut(&'static str),
    /// キーが押されたエディタを閉じる。
    CloseEditor,
}

/// r.md #36: `forward_from_external_window` が立った行と [`CLOSE_FOCUSED_EDITOR_KEY`] を
/// `(chord, 意味)` に展開する。
///
/// **キー表記 → 仮想キーの変換はここ 1 箇所だけ**。 plugin-host には chord
/// (数値) しか渡さないので、 向こう側に「Space = 再生」 のような意味論が漏れない。
/// 逆向き (plugin-host から返ってきた chord → shortcut 名) も同じ表から引く。
#[must_use]
pub fn forwarded_editor_chords() -> Vec<(common::protocol::KeyChord, ForwardedKey)> {
    let mut out = Vec::new();
    out.extend(chord_from_spec(CLOSE_FOCUSED_EDITOR_KEY).map(|c| (c, ForwardedKey::CloseEditor)));
    for def in SHORTCUTS.iter().filter(|d| d.forward_from_external_window) {
        for &spec in def.keys {
            if let Some(chord) = chord_from_spec(spec) {
                out.push((chord, ForwardedKey::Shortcut(def.name)));
            } else {
                // 表記を増やしたのに変換表を更新し忘れた場合は転送されないだけで
                // 済むが、 気づけないので警告を残す (テストでも固定してある)。
                tracing::warn!(spec, "forwarded shortcut: 仮想キーに変換できない表記");
            }
        }
    }
    out
}

/// `"Ctrl+S"` / `"Space"` 等の shortcut 表記を chord に変換する。
/// 対応していないキー名は `None` (= 転送対象にしない)。
fn chord_from_spec(spec: &str) -> Option<common::protocol::KeyChord> {
    let mut ctrl = false;
    let mut shift = false;
    let mut alt = false;
    let mut key: Option<&str> = None;
    for tok in spec.split('+') {
        match tok.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => ctrl = true,
            "shift" => shift = true,
            "alt" => alt = true,
            // Logo / Super は転送対象にしない (OS 側が奪う)。
            "logo" | "super" | "win" | "cmd" => return None,
            _ => {
                if key.is_some() {
                    return None; // key トークンが 2 つ = 表記異常
                }
                key = Some(tok);
            }
        }
    }
    let vk = virtual_key(key?)?;
    Some(common::protocol::KeyChord { vk, ctrl, shift, alt })
}

/// shortcut のキー表記 → 仮想キーコード。
/// 番号の意味は `common::protocol::KeyChord::vk` (`VK_*`) が正本で、plugin-host が同じ番号を keysym へ引き直す。
fn virtual_key(key: &str) -> Option<u16> {
    let lower = key.to_ascii_lowercase();
    Some(match lower.as_str() {
        "space" => 0x20,
        "enter" | "return" => 0x0D,
        "esc" | "escape" => 0x1B,
        "tab" => 0x09,
        "delete" | "del" => 0x2E,
        "backspace" => 0x08,
        "insert" => 0x2D,
        "home" => 0x24,
        "end" => 0x23,
        "pageup" => 0x21,
        "pagedown" => 0x22,
        "left" => 0x25,
        "up" => 0x26,
        "right" => 0x27,
        "down" => 0x28,
        _ => {
            let mut it = lower.chars();
            let c = it.next()?;
            if it.next().is_some() {
                // "F1".."F24"
                let n: u8 = lower.strip_prefix('f')?.parse().ok()?;
                if (1..=24).contains(&n) {
                    return Some(0x70 + u16::from(n) - 1);
                }
                return None;
            }
            if c.is_ascii_alphanumeric() {
                // VK_0-9 / VK_A-Z は ASCII 大文字と同値。
                u16::from(c.to_ascii_uppercase() as u8)
            } else {
                return None;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 全エントリのキー表記が parse 可能で、`daw_shortcut_map` が panic せず
    /// 全 (name, key) を登録する。`bind` 内の `Shortcut::parse` は不正表記で panic
    /// するので、この呼び出し自体が parse の網羅検証になる。
    #[test]
    fn daw_shortcut_map_binds_every_entry() {
        let m = daw_shortcut_map();
        let expected: usize = SHORTCUTS.iter().map(|d| d.keys.len()).sum();
        assert_eq!(m.iter().count(), expected, "全 (name, key) が登録される");
    }

    /// 異なる name が同じキー表記を共有していない (先勝ちで片方が死ぬのを防ぐ)。
    #[test]
    fn no_two_shortcuts_share_a_key() {
        let mut seen = std::collections::HashSet::new();
        for (scope, def) in all() {
            for &key in def.keys {
                assert!(seen.insert((scope, key)), "キー {key:?} が重複している ({})", def.name);
            }
        }
    }

    /// 主要な既存バインドが維持されている回帰確認 (テーブル化で漏れていないか)。
    #[test]
    fn well_known_bindings_present() {
        let m = daw_shortcut_map();
        let names: std::collections::HashSet<&str> = m.iter().map(|(_, n)| *n).collect();
        for name in [
            "undo", "redo", "save", "select_all", "delete", "escape",
            "daw.play_toggle", "daw.toggle_help", "daw.duplicate_clip_shared",
            "add_note", "piano_roll.edit_lyric",
        ] {
            assert!(names.contains(name), "{name} が登録されていない");
        }
        // 死蔵 bind は登録しない。
        assert!(!names.contains("daw.synthesize_vocal"), "死蔵 V bind を復活させない");
    }

    /// r.md #67: 矢印バインドは **必ず typing_only**。 矢印は非 char キーなので daw-ui core の
    /// `bare_char_key` 逃がしに該当せず、 typing_only を落とすと shortcut 層が frame 頭で
    /// 消費して **全テキスト入力欄のカーソル移動と picker のリスト移動が死ぬ**
    /// (プラグイン検索 / フォント検索の候補移動は `TextInputResponse::nav` = 矢印)。
    /// 同時に repeatable でないと押しっぱなしで動かない。
    #[test]
    fn arrow_bindings_are_typing_only_and_repeatable() {
        let arrows: Vec<&ShortcutDef> = SHORTCUTS
            .iter()
            .filter(|d| d.keys.iter().any(|k| {
                k.ends_with("Left") || k.ends_with("Right") || k.ends_with("Up") || k.ends_with("Down")
            }))
            .collect();
        assert_eq!(arrows.len(), 12, "矢印バインドは 12 行 (無修飾/Shift/Ctrl/Alt × 左右 + 上下)");
        for def in arrows {
            assert!(def.typing_only, "{} は typing_only であるべき", def.name);
            assert!(def.repeatable, "{} は repeatable であるべき", def.name);
            assert!(
                !def.forward_from_external_window,
                "{} をプラグイン窓から転送してはいけない",
                def.name
            );
        }
    }

    /// 宣言 (`ShortcutDef`) が `ShortcutMap` の属性として実際に届いている
    /// (`daw_shortcut_map` で set し忘れると黙って挙動だけ壊れる)。
    #[test]
    fn map_carries_typing_only_and_repeatable_flags() {
        let m = daw_shortcut_map();
        for def in SHORTCUTS {
            assert_eq!(m.is_typing_only(def.name), def.typing_only, "{} typing_only", def.name);
            assert_eq!(m.allows_repeat(def.name), def.repeatable, "{} repeatable", def.name);
        }
        // 旧 `is_typing_only_shortcut` がハードコードしていた集合が宣言側へ移っている。
        for name in ["select_all", "delete", "cut", "copy", "paste", "undo", "redo", "add_note", "piano_roll.edit_lyric",
                     "daw.goto_timeline_home", "daw.goto_timeline_end"] {
            assert!(m.is_typing_only(name), "{name} は typing_only のまま維持");
        }
    }

    // -------- r.md #36: プラグインエディタ窓からの転送 -----------------------

    /// 転送対象はここに並べたものだけ。
    ///
    /// 素の英数字キー (P / R / F / S / D / …) を足すとプラグイン自身のショートカットと
    /// 衝突する。 Home / End / Delete / Ctrl+X / Ctrl+C / Ctrl+V / Ctrl+A / 矢印は
    /// `typing_only` 宣言で既に「テキスト入力へ譲る」 と決めている集合なので
    /// 外部窓からも奪わない。 Esc / Tab / F1 はプラグイン自身のポップアップ閉じ /
    /// フォーカス移動 / ヘルプ。 この境界が緩むのを防ぐ。
    ///
    /// r.md #55 の Ctrl+Shift+W は「エディタ窓を操作している最中に押したい」 操作
    /// そのものなので転送必須。 Ctrl+Shift 付きなのでプラグインのテキスト入力とは
    /// 衝突しない。
    #[test]
    fn forwarded_set_is_transport_save_and_close_editors() {
        use ForwardedKey::{CloseEditor, Shortcut};
        let keys: Vec<ForwardedKey> = forwarded_editor_chords().into_iter().map(|(_, k)| k).collect();
        assert_eq!(
            keys,
            vec![
                CloseEditor,
                Shortcut("save"),
                Shortcut("daw.play_toggle"),
                Shortcut("daw.play_continue"),
                Shortcut("daw.put_shot_global"),
                Shortcut("daw.toggle_camera_global"),
                Shortcut("daw.close_all_device_windows"),
            ]
        );
    }

    /// 転送 chord は 仮想キーに正しく変換されている
    /// (plugin-host 側は数値比較しかしないので、 ここがずれると黙って効かなくなる)。
    #[test]
    fn forwarded_chords_map_to_virtual_keys() {
        let chords = forwarded_editor_chords();
        let space = chords
            .iter()
            .find(|(_, n)| *n == ForwardedKey::Shortcut("daw.play_toggle"))
            .expect("play_toggle が転送対象")
            .0;
        assert_eq!(space.vk, 0x20, "VK_SPACE");
        assert!(!space.ctrl && !space.shift && !space.alt);
        let save = chords.iter().find(|(_, n)| *n == ForwardedKey::Shortcut("save")).expect("save が転送対象").0;
        assert_eq!(save.vk, u16::from(b'S'), "VK_S");
        assert!(save.ctrl && !save.shift && !save.alt);
    }

    /// 転送対象に挙げた行のキー表記が全て 仮想キーに変換できる
    /// (変換できないと黙って転送されないだけなので、 テストで固定する)。
    #[test]
    fn every_forwarded_key_spec_converts() {
        for def in SHORTCUTS.iter().filter(|d| d.forward_from_external_window) {
            for &spec in def.keys {
                assert!(
                    chord_from_spec(spec).is_some(),
                    "{} の {spec:?} が 仮想キーに変換できない",
                    def.name
                );
            }
        }
    }

    /// chord → shortcut 名の逆引きが一意 (runner が `find` で引くので衝突すると誤発火する)。
    #[test]
    fn forwarded_chords_are_unique() {
        let chords = forwarded_editor_chords();
        let mut seen = std::collections::HashSet::new();
        for (c, name) in &chords {
            assert!(seen.insert(*c), "chord {c:?} が重複 ({name:?})");
        }
    }
}
