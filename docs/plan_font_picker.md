# plan_font_picker — Text クリップのフォントを検索付きピッカーで選ぶ（行=実フォント描画 + ライブプレビュー）

FIXME #25「Text クリップのフォントをプラグインピッカーと同じように選べるように」。
grill-me（2026-06-10）。

## 現状 (2026-06-10)

- `TextContent.font_family: String`（[text_content.rs](../common/src/model/text_content.rs)）。
  `""` = renderer default（`HackGen Console NF`、gui_01
  [glyph.rs:23](../ui/crates/renderer/src/pipelines/glyph.rs)）。
- inspector の Font 欄は **plain text_input**（手入力）
  （[track_inspector.rs:1227-1251](../daw_gui/src/view/track_inspector.rs)）。
  `ClipTextFontFamilyEditChanged` / `CommitClipTextFontFamilyEdit`、commit は全選択 clip に broadcast
  （[app.rs:11334-11345](../daw_gui/src/app.rs)）。
- renderer は glyphon（cosmic-text）。`font_family` は `Attrs::family(Family::Name(...))` で渡る
  （[glyph.rs:181](../ui/crates/renderer/src/pipelines/glyph.rs)）。
  **`FontSystem` / fontdb は `GlyphPipeline` 内に private**
  （[glyph.rs:61](../ui/crates/renderer/src/pipelines/glyph.rs)）。
  → **インストール済みフォントを列挙する public API が無い**（= gui_01 依存の核）。
- プラグインピッカーは検索付きモーダル + `list_view`
  （[plugin_picker.rs](../daw_gui/src/view/plugin_picker.rs)）。これを template に。

## 確定仕様 (grill-me 2026-06-10) — 見える挙動

- inspector の Font 欄を「ボタン → ピッカー」に。**プラグインピッカーと同じ検索付きモーダル、
  選択で閉じる**。
- **各行はそのフォント名を、そのフォント自身で描画**（本物のプレビュー）。日本語フォントは名前自体が
  日本語なのでそのまま見本になる。
- **ライブプレビュー**: 候補を ↑↓ / ホバーで辿ると、選択中のテキストクリップが**即その候補フォントで
  描き換わる**。確定で固定、Esc / 外クリックで元のフォントに復帰。辿っている間の書体は**画面だけの仮の値**で、曲
  (保存・書き出し・undo・未保存の印) には出ない。
- **開いた直後** (検索を空に戻したときも): いま使っている書体の行を強調し、見える所まで一覧を送る。絵は変えず、
  そのまま Enter なら書体を変えずに閉じる。矢印はその行から動く。書体の違う字幕をまとめて選んでいるときは、
  いちばん早く始まる字幕の書体の行。一覧に無い書体 (この PC に入っていないなど) なら強調なしで先頭を見せ、矢印は
  先頭の行から始まる。止まっているマウスの下の行は選ばない。
- タイトルの帯を掴んで動かせる (字幕に被るため)。動かした位置は app_config が覚え、次に開いたときもそこに出る。
  開いている間も後ろの画面は暗くしない (字幕の色や縁を見ながら選ぶため)。
- 先頭に「**デフォルト**」項目（= `""`、renderer default）。
- 複数選択クリップへ**一括適用**（プレビューも確定も、開いたときに選んでいた字幕全部。確定は 1 undo step）。

## gui_01 依存（#096 で要望提出）

- **ハード要件**: インストール済みフォントファミリ名の列挙 API
  （例: `daw_ui_renderer::available_font_families() -> Vec<String>`、ソート済み・重複排除、
  renderer が実際に使う fontdb と同一集合）。
- **行ごとの任意フォント描画**: heavy block の `push_text(GlyphArea { font_family, .. })` で
  daw_01 側だけで実現できる見込み（list_view を使わず heavy で行を自前描画）。
  `push_text` が font 指定を取れない場合のみ `label_at`-with-font variant を要望。#096 で確認する。
- **ライブプレビュー自体は gui_01 追加不要**: 既存の text 描画の `font_family` を差し替えるだけ。

## 実装メモ

- `view/font_picker.rs`（`plugin_picker.rs` を template に新設）。ピッカー 1 回分の状態 (対象・検索・
  絞り込んだ一覧・強調行) は `ProjectEphemeral::font_picker: Option<FontPickerState>`、フォントの一覧は
  `UiEphemeral::font_picker_families`（初回に background thread で 1 回だけ列挙する）。
- **ライブプレビュー**: 画面へ出す字幕は `AppData::shown_texts` が集め、対象の字幕の書体だけを、選んだ行 (辿った行、検索中は先頭の行) の書体に差し替える
  （プレビュー窓と本体の画面が同じ 1 本を通る。書き出しは曲だけを読む）。SSoT（字幕の `font_family`）を書き換えるのは
  **確定時のみ**。タブを切り替える / 終了に入るときは、仮の書体ごと閉じる。
  （2026-12-28 まではプレビューのたびに曲を書き換え、取り消しで元の値を書き戻していた。最初の字幕 1 つにしか効かず、
  辿っただけで undo の段と未保存の印が付き、プレビュー中のタブ切り替えで仮の書体が曲に残った。）
- 確定 → `AppData::commit_font_from_picker` が対象の字幕全部へ書く。

関連: [plan_unified_plugin_picker.md](plan_unified_plugin_picker.md)（共通の検索付きピッカー widget）、
[plan_text_overlay.md](plan_text_overlay.md)（字幕のモデル）、
[plan_text_clip_creation.md](plan_text_clip_creation.md)。
gui_01 要望: `docs/gui_01_conversation.md` #096。
