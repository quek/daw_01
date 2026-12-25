//! `text_input` ウィジェット — 1 行テキスト編集 (UTF-8 / IME / OS 標準 selection)。
//!
//! - **Focus 取得時に全選択** (click / programmatic / `text_input_at_focused` 統一、F2 rename 標準挙動)。
//!   `TextInputStyle::select_all_on_focus = false` の欄はクリックでは全選択せず、下のマウス操作になる
//! - **マウス** (focus 中の欄): 押した位置にカーソル、ドラッグで範囲選択、Shift+クリックで選択を伸ばす、
//!   ダブルクリックで同じ字種の並びを選ぶ
//! - **anchor + cursor の 2 点 selection** (egui `CCursorRange` 流、anchor==cursor で no-selection)
//! - **Shift+Arrow** で anchor 固定 cursor のみ動かして範囲拡張、修飾なし矢印で collapse / 移動
//! - **Ctrl+A** で全選択、文字入力 / Backspace / Delete / IME Commit / Paste は **すべて
//!   `replace_range(min..max, new)` 1 形式** に正規化して selection を範囲削除 → insert で完結
//! - **Ctrl+C / Ctrl+V / Ctrl+X** で OS clipboard 経由の cut/copy/paste
//! - **Delete** で selection あれば範囲削除、なければ cursor 後 1 char 削除
//! - **Enter / Escape** は既存通り (Response.committed / 自己 blur)
//! - **IME preedit/commit** は selection を末尾 collapse + 範囲 replace
//!
//! shortcut layer 衝突 (piano_roll / arrangement の `take_shortcut("delete")` 等) は
//! `Ui::set_typing_focus(true)` + `take_typing_shortcut(name)` で回避する (M14 Phase 57)。

use std::hash::Hash;

use daw_ui_platform::{ElementState, PhysicalKey};
use daw_ui_renderer::{Color, GlyphArea, LineBatch, LineSegment, Rect, RectCommand};

use crate::edit::Edit;
use crate::id::WidgetId;
use crate::input::ImeEvent;
use crate::scenegraph::hash_inputs;
use crate::ui::Ui;

/// text_input の永続状態。
#[derive(Debug, Default)]
pub(crate) struct TextInputState {
    /// cursor の byte 位置 (selection の primary 端、Shift+Arrow で動く方)。
    /// char 境界に揃っていることを保証する。
    cursor_byte: usize,
    /// selection の anchor 端 (Shift+Arrow で固定される方)。
    /// `anchor_byte == cursor_byte` で no-selection、不等で selection あり。
    anchor_byte: usize,
    /// IME 変換中の preedit テキスト。空文字列なら preedit 中ではない。
    /// model.text には反映されず、描画のときに cursor 位置に挿入表示する。
    preedit: String,
    /// 前フレームの **呼び出しの終わり** に focus を持っていたか (Esc / 自分で検知した blur の後の値)。
    /// `was_focused == true && last_focused == false` で「focus 取得」と判定し全選択する。
    /// `last_focused == true` なのに今は focus が無ければ「外で失った」(`blurred` に載せる)。
    last_focused: bool,
    /// **(M14 Phase 59)** focus 中の編集 buffer (uncontrolled mode の source-of-truth)。
    ///
    /// 設計理由 (CLAUDE.md「ユーザに同じ workaround を書かせる API は設計欠陥」):
    /// - 旧設計: 毎フレーム `working = text.to_string()` で reset、 caller の on_change で都度 model 書き戻す
    ///   (= controlled)。 「commit するまで model に書かない」 (= rename / lyric / dialog input / search)
    ///   UX では caller が自前 buffer を持って on_change で writeback する boilerplate が必要だった。
    /// - 新設計: `was_focused == true` の間は `state.buffer_text` を source-of-truth にし、
    ///   typing で buffer を mutate、 frame 末に書き戻す。 `gained_focus` (= `last_focused == false`
    ///   から `was_focused == true` に変わった frame) で `text` 引数の値で初期化 + 全選択。
    ///   `!was_focused` のときは text 引数をそのまま表示 (controlled、 既存挙動と完全互換)。
    ///
    /// 効果:
    /// - 既存 controlled callers (daw_01 #013 rename 等): 各 keystroke で on_change → caller が
    ///   model 更新 → 次 frame text 引数 = model 値 = buffer 値、 となり挙動完全互換
    /// - uncontrolled callers (piano_roll 歌詞 inline 編集 等): on_change を no-op にしても
    ///   buffer に typed text が蓄積、 commit (Enter) で `committed_text` が正しい final text を返す
    /// - 唯一の挙動差: focus 中に **外部から `text` 引数が変わった場合** (= caller の on_change
    ///   経由ではなく、 別経路で model が変化)、 buffer が ignore する (= ユーザの typing が勝つ)。
    ///   undo/redo 中の rename 等のレアケース、 むしろ「ユーザの typing が消えない」 方が直感的。
    buffer_text: String,
    /// **(daw_01 #067)** 直前フレームに IME composition 活動 (Commit/Preedit/ReplaceRange/
    /// SetSelection) があり、その確定/取消 key (Enter/Esc) の KeyEvent が **次フレームに割れて
    /// 届く**可能性があるか。立っている間の Enter/Esc は composition 操作とみなし
    /// `committed`/blur に昇格させない (frame 跨ぎ guard)。
    ///
    /// `ime_activity && !composition_key_this_frame` で更新する点が肝: Commit と Enter が **同
    /// frame に batched** されたケースでは `composition_key_this_frame == true` で false に落ちる
    /// ので、直後に押す **意図的な submit Enter は抑制されない** (daw_01 提案の単純 1-frame bool
    /// だと batched 後の submit Enter まで誤抑制する欠陥があったため refine)。
    composing_last_frame: bool,
    /// 横スクロール量 (px)。 欄より長いテキストを打ったとき、 **cursor が常に見えるよう**
    /// 内容を左へずらす量 (0 で先頭表示)。 widget は横スクロールバーを持たず、 テキストは
    /// rect で clip するので、 これが無いと欄からはみ出した入力が単に見えなくなる。
    /// focus を失ったら 0 に戻して先頭から見せる。
    scroll_x: f32,
    /// マウスで決めた選択 `(anchor, cursor)`。欄に入れるのは [`Ui::text_input_sync_focus`]。
    mouse_selection: Option<(usize, usize)>,
    /// 押したままドラッグして選択を伸ばしている間の、固定する端 (byte 位置)。
    drag_anchor: Option<usize>,
}

/// `text` の `from` 位置から左方向に直近の char 境界を返す (`from` が境界ならそのまま返す)。
fn prev_char_boundary(text: &str, from: usize) -> usize {
    let mut i = from.min(text.len());
    while i > 0 && !text.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// `text` の `from` 位置から右方向に直近の char 境界を返す (`from` が境界ならそのまま返す)。
fn next_char_boundary(text: &str, from: usize) -> usize {
    let mut i = from.min(text.len());
    while i < text.len() && !text.is_char_boundary(i) {
        i += 1;
    }
    i
}

/// `at` にある文字と同じ字種が続く範囲 (ダブルクリックで選ぶ「単語」。日本語は辞書を使わず字種で切る)。
fn word_range(text: &str, at: usize) -> (usize, usize) {
    #[derive(PartialEq)]
    enum Class {
        Space,
        Hiragana,
        Katakana,
        Word,
        Other,
    }
    let class = |c: char| match c {
        c if c.is_whitespace() => Class::Space,
        '\u{3041}'..='\u{309F}' => Class::Hiragana,
        '\u{30A0}'..='\u{30FF}' => Class::Katakana,
        c if c.is_alphanumeric() || c == '_' => Class::Word,
        _ => Class::Other,
    };
    let at = prev_char_boundary(text, at);
    let Some(here) = text[at..].chars().next().map(class) else { return (at, at) };
    let start = text[..at].char_indices().rev().take_while(|(_, c)| class(*c) == here).last().map_or(at, |(i, _)| i);
    let end = text[at..].char_indices().find(|(_, c)| class(*c) != here).map_or(text.len(), |(i, _)| at + i);
    (start, end)
}

/// 範囲削除 ([min, max)) 一発。`cursor == anchor` (no-selection) なら何もせず false を返す。
/// 削除すると `cursor = anchor = min` に collapse する。
fn delete_range(working: &mut String, cursor: &mut usize, anchor: &mut usize) -> bool {
    let lo = (*cursor).min(*anchor);
    let hi = (*cursor).max(*anchor);
    if lo == hi {
        return false;
    }
    working.replace_range(lo..hi, "");
    *cursor = lo;
    *anchor = lo;
    true
}

/// `text_input_at` のタイポグラフィと内側余白。
///
/// **色は持たない**: 入力欄の面 / 枠 / 文字色は palette が SSoT で、 caller ごとに
/// 変える理由が無い (r.md #48 の「テーマ色を読む Default を作らない」 に抵触しない)。
/// 逆に **font_size / pad_x は caller が持たないと成立しない**: 旧実装はこの 2 つを
/// `draw_text_input` に 14.0 / 8.0 で埋め込んでいたため、
/// (a) `scrubable_number_at` が `style.font_size` を渡していても **編集モードに入った瞬間
///     文字が 14px に跳ねる** (inspector の 11px 欄で実際に起きていた)、
/// (b) mixer strip のような **狭い欄に入力を置けない** (`8 + "L100"@14px = 37px` 必要)、
/// という 2 つの欠陥があった。 widget のタイポグラフィは widget instance の属性。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextInputStyle {
    /// 文字と cursor 計測の font size (px)。
    pub font_size: f32,
    /// rect 左端からテキスト開始までの内側余白 (px)。 cursor / 選択矩形 / IME 候補位置も
    /// この原点から測る。
    pub pad_x: f32,
    /// クリックで focus を取ったとき全選択するか (名前の変更など、打ち直すのが普通の欄)。`false` の欄は最初の
    /// 押下からカーソルを置き、そのままドラッグで選べる (長い文の一部を直す欄)。focus 中はどちらの欄も同じ。
    pub select_all_on_focus: bool,
    /// Enter で確定したら focus を放すか (確定したことが見える)。
    pub blur_on_enter: bool,
}

impl Default for TextInputStyle {
    fn default() -> Self {
        Self { font_size: 14.0, pad_x: 8.0, select_all_on_focus: true, blur_on_enter: false }
    }
}

impl TextInputStyle {
    /// 1 行の高さ (= `font_size * 1.2`)。 テキストの縦センタリングと cursor 高の SSoT。
    #[must_use]
    fn line_height(self) -> f32 {
        self.font_size * 1.2
    }
}

// `focused` / `committed` / `nav_up` / `nav_down` は **意味の異なる 1 frame edge** で、
// state machine や enum にまとめると caller の `if resp.nav_up { ... }` 等の自然な扱いが
// 損なわれる (例: ↑↓ 同フレーム push を 1 つの Option<NavKey> に潰すと丸める情報が出る)。
// この struct に限り `struct_excessive_bools` を許容する。
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Default)]
pub struct TextInputResponse {
    /// この widget が現在キーボードフォーカスを持っているか。
    pub focused: bool,
    /// このフレームで Enter / NumpadEnter キーが押されたか。
    pub committed: bool,
    /// (M14 Phase 59 / daw_01 #017) commit frame でのみ Some。Enter / NumpadEnter 押下時の
    /// 最終テキスト (= 直前の編集を含む working buffer)。変更が無いまま Enter したケースは
    /// caller passed `text` の clone。通常 frame は None。
    ///
    /// `on_change` callback は per-keystroke で呼ばれ、commit 時の確定 text を取り出す手段が
    /// なかった (`piano_roll` の歌詞 inline 編集で「Enter で commit text を取り出して
    /// `split_into_morae` で分割→次 note へ分配」が必要になり追加)。
    pub committed_text: Option<String>,
    /// (daw_01 #112) このフレームで focus を失ったか (= focus loss commit)。 rect 外の primary
    /// press をこの widget が見たフレームに立つほか、 **外で失った focus** (先に描いた widget が
    /// press を消費した / hit clip の外を押した / 別の widget が focus を取った) では、 それに
    /// 気付く次のフレームに立つ。 1 回の focus 喪失につき 1 回だけ。 Enter (`committed`) と区別する:
    /// 値編集の caller は `committed || blurred` で確定し、 picker 等の検索ボックスは `committed`
    /// のみ見て blur を無視できる (外 click は picker 自身の dismiss が閉じる)。 **Esc による
    /// focus 解除では false** (Esc は cancel なので blur に昇格させない)。 前フレームに描かれて
    /// いなかった widget でも false (見えない間に外れた focus で確定しない)。 blur frame でも
    /// [`Self::committed_text`] に確定 text を載せる (typing の source-of-truth = buffer)。
    pub blurred: bool,
    /// (M14 Phase 86 / daw_01 #057) focus 中にこのフレームで ↑ キーが押されたか。
    /// text_input は単一行で ↑↓ を内部利用しないため、 type-ahead picker / combobox 等
    /// 「検索ボックスに focus を保ったまま候補リストの cursor を上下移動したい」 caller に
    /// 委譲する。 Left/Right は cursor 移動に使うため返さない。
    pub nav_up: bool,
    /// (M14 Phase 86 / daw_01 #057) focus 中にこのフレームで ↓ キーが押されたか。 詳細は [`Self::nav_up`]。
    pub nav_down: bool,
    /// focus 中にこのフレームでキーの押下 / IME / 編集 shortcut の入力を受けたか (text が変わったかは
    /// 問わない。キーの解放と修飾キー単独は数えない)。
    /// 「打っている間はカーソルを隠す」([`Ui::hide_cursor_until_pointer_moves`]) の合図に使う。
    pub typed: bool,
}

/// 「打った」([`TextInputResponse::typed`]) に数えるキー入力か。キーの解放と修飾キー単独 (文字を持たない
/// `Other`) は数えない — 打ち終えてマウスへ手を移した後の解放や、Ctrl+click のための Ctrl で
/// カーソルを隠さないため。
fn is_typing_press(k: &daw_ui_platform::KeyEvent) -> bool {
    matches!(k.state, ElementState::Pressed)
        && (k.text.is_some() || !matches!(k.physical_key, PhysicalKey::Other(_)))
}

impl<'a, M: ?Sized + 'static> Ui<'a, M> {
    /// 欄のマウス操作: focus の取得と、カーソル / 選択 (`mouse_selection` に置く)。
    ///
    /// 全選択する欄 (`select_all_on_focus`) が focus を持っていない間は、クリック (release) で focus を取るだけ。
    /// それ以外は押した所にカーソルを置き、ドラッグで選択を伸ばす。Shift を押していれば今の選択を伸ばし、
    /// ダブルクリックは同じ字種の並びを選ぶ。
    fn text_input_pointer(&mut self, wid: WidgetId, text: &str, rect: Rect, style: &TextInputStyle, inside: bool) {
        let pointer = self.pointer;
        let clicked = self.primary_click(wid, inside).clicked;
        let had_focus = self.widget_state::<TextInputState>(wid).last_focused;
        if !had_focus && style.select_all_on_focus {
            if clicked {
                self.set_focus(wid);
            }
            return;
        }
        if self.press_owner() != Some(wid) {
            return;
        }
        let Some((x, _)) = pointer.pos else { return };
        if pointer.primary_just_pressed && inside {
            let double = self.take_double_click_press_in_rect(rect).is_some();
            let (shown, caret, under) = self.text_input_hit(wid, text, rect, style, x);
            let state: &mut TextInputState = self.widget_state(wid);
            if double {
                state.drag_anchor = None;
                state.mouse_selection = Some(word_range(&shown, under));
            } else {
                let anchor = if pointer.modifiers.shift && had_focus { state.anchor_byte } else { caret };
                state.drag_anchor = Some(anchor);
                state.mouse_selection = Some((anchor, caret));
            }
            self.set_focus(wid);
        } else if let Some(anchor) = self.widget_state::<TextInputState>(wid).drag_anchor {
            let (_, caret, _) = self.text_input_hit(wid, text, rect, style, x);
            self.widget_state::<TextInputState>(wid).mouse_selection = Some((anchor, caret));
        }
        if pointer.primary_just_released {
            self.widget_state::<TextInputState>(wid).drag_anchor = None;
            // 欄の外で離しても focus は残す (host は誰も名乗らない release で focus を外す)。
            self.set_focus(wid);
        }
    }

    /// x (px) の下にある `(表示中の文, 一番近い文字の境目, x を含む文字の始まり)`。focus 中は編集中の文と
    /// 横スクロールで、そうでなければ `text` で測る (描画と同じ原点 `rect.x + pad_x - scroll_x`)。
    fn text_input_hit(&mut self, wid: WidgetId, text: &str, rect: Rect, style: &TextInputStyle, x: f32) -> (String, usize, usize) {
        let (shown, scroll_x) = {
            let state: &mut TextInputState = self.widget_state(wid);
            if state.last_focused { (state.buffer_text.clone(), state.scroll_x) } else { (text.to_string(), 0.0) }
        };
        let rel = x - (rect.x + style.pad_x) + scroll_x;
        let (mut caret, mut best, mut under) = (0usize, rel.abs(), 0usize);
        for (i, c) in shown.char_indices() {
            let end = i + c.len_utf8();
            let w = self.measure_text(&shown[..end], style.font_size);
            if (w - rel).abs() < best {
                (caret, best) = (end, (w - rel).abs());
            }
            if w <= rel && end < shown.len() {
                under = end;
            }
        }
        (shown, caret, under)
    }

    /// focus を取ったフレームなら buffer を `text` で初期化して全選択し、マウスで決めた選択があれば入れる
    /// (変換中は動かさない)。
    fn text_input_sync_focus(&mut self, wid: WidgetId, text: &str, was_focused: bool) {
        if !was_focused {
            return;
        }
        let state: &mut TextInputState = self.widget_state(wid);
        if !state.last_focused {
            state.buffer_text = text.to_string();
            state.anchor_byte = 0;
            state.cursor_byte = state.buffer_text.len();
        }
        if let Some((anchor, cursor)) = state.mouse_selection.take()
            && state.preedit.is_empty()
        {
            state.anchor_byte = prev_char_boundary(&state.buffer_text, anchor);
            state.cursor_byte = prev_char_boundary(&state.buffer_text, cursor);
        }
    }

    /// アプリ共通の操作 widget 文字サイズ ([`Ui::control_font_size`]) で組んだ
    /// [`TextInputStyle`]。`TextInputStyle::default()` はライブラリ単体の見た目
    /// (14px) なので、アプリの通常欄はこちらを使う (daw_01 r.md #103)。
    #[must_use]
    pub fn text_input_style(&self) -> TextInputStyle {
        TextInputStyle { font_size: self.control_font_size(), ..TextInputStyle::default() }
    }

    /// 矩形指定で 1 行 text_input を描画 + キー入力処理。
    /// 編集が起きたら `on_change(new_text)` を Edit 列に積む。
    /// `style` は font_size / 内側余白 ([`TextInputStyle`])。
    #[allow(clippy::too_many_lines)]
    pub fn text_input_at<F>(
        &mut self,
        id: impl Hash,
        rect: Rect,
        text: &str,
        style: &TextInputStyle,
        on_change: F,
    ) -> TextInputResponse
    where
        F: FnOnce(String) -> Edit<M>,
    {
        let wid = WidgetId::ROOT.child((b"text_input", &id));
        let pointer = self.pointer;
        let inside = pointer.pos.is_some_and(|(px, py)| rect.contains(px, py));

        self.text_input_pointer(wid, text, rect, style, inside);

        // Press が rect 外で発生 + 自分が focus を持っていたら自己 blur。
        // これで「外をクリック → 次の入力イベントを待たずに枠線が即座に消える」になる。
        // daw_01 #112: この click 由来の focus loss を `blurred` として Response に載せ、
        // 値編集 caller が「外 click で確定」できるようにする。 Esc 由来の focus 解除
        // (下の `escape_pressed` 経路) では blurred を立てない (Esc は cancel)。
        let blurred = pointer.primary_just_pressed && !inside && self.is_focused(wid);
        if blurred {
            self.clear_focus_if_focused(wid);
        }
        let lost_focus_elsewhere = self.text_input_lost_focus_elsewhere(wid, blurred);

        // daw_01 #112: blur frame でも frame-start focus に溜まった入力を取りこぼさないよう、
        // blurred を was_focused に畳んで下の入力処理ブロックを通す。 特に Windows は composition 中の
        // 外 click で composition を finalize し、 確定 `Ime::Commit` を mouse press と **同 frame** に
        // 送るため、 ここで処理しないと「変換確定した日本語」が buffer に入らず空/古い値で commit される。
        // `take_*_if_focused` は committed focus (`self.focused` = frame-start) を見るので、 直上で
        // pending_focus を clear 済みでも drain できる。
        let was_focused = self.is_focused(wid) || blurred;

        // gained_focus 検知 + 全選択 + buffer_text 初期化 (M14 Phase 59)。
        // click / programmatic focus / `text_input_at_focused` を 1 箇所で処理 (F2 rename 標準挙動)。
        // `buffer_text` は focus 中の source-of-truth で、 gained_focus でのみ `text` 引数から
        // 初期化、 typing で mutate される。 `!was_focused` のとき `text` 引数表示 (controlled)。
        self.text_input_sync_focus(wid, text, was_focused);

        // 表示 / working buffer の source-of-truth を決定 (M14 Phase 59):
        // - was_focused: state.buffer_text (uncontrolled、 typing で mutate)
        // - !was_focused: text 引数 (controlled、 caller が source-of-truth)
        // 後段の typing 処理で buffer_text が変化したら、 frame 末に再 read して描画 / IME /
        // committed_text に反映するため `mut` で持つ。
        let mut displayed_text: String = if was_focused {
            let state: &mut TextInputState = self.widget_state(wid);
            state.buffer_text.clone()
        } else {
            text.to_string()
        };

        // フォーカス中の shortcut + IME + キー入力処理。selection を考慮して
        // 文字入力 / Backspace / Delete / IME Commit / Paste は全部
        // `replace_range(min..max, new)` 1 形式に正規化する。
        let mut new_text: Option<String> = None;
        let mut committed = false;
        let mut escape_pressed = false;
        let mut nav_up = false;
        let mut nav_down = false;
        let mut typed = false;
        if was_focused {
            // typing-only shortcut (前フレームに `set_typing_focus(true)` を出していたフレームで
            // shortcut layer から keyboard_events に残してある) を先に拾う。
            let select_all_pressed = self.take_typing_shortcut("select_all");
            let delete_pressed = self.take_typing_shortcut("delete");
            let cut_pressed = self.take_typing_shortcut("cut");
            let copy_pressed = self.take_typing_shortcut("copy");
            let paste_pressed = self.take_typing_shortcut("paste");
            let pasted_text = if paste_pressed {
                self.take_clipboard_paste()
            } else {
                None
            };

            let ime_events = self.take_ime_events_if_focused(wid);
            let key_events = self.take_keyboard_events_if_focused(wid);
            let mods = pointer.modifiers;
            let edited = select_all_pressed
                || delete_pressed
                || cut_pressed
                || copy_pressed
                || paste_pressed
                || !ime_events.is_empty();
            let any_input = edited || !key_events.is_empty();
            typed = edited || key_events.iter().any(is_typing_press);

            if any_input {
                let state: &mut TextInputState = self.widget_state(wid);
                // M14 Phase 59: working は state.buffer_text (focus 中の source-of-truth)
                // から開始。 旧設計の毎フレーム `text` reset を廃止し、 typing が frame 跨ぎで
                // 蓄積されるように。 frame 末で state.buffer_text に書き戻す。
                let mut working = state.buffer_text.clone();
                let mut cursor = state.cursor_byte.min(working.len());
                let mut anchor = state.anchor_byte.min(working.len());
                let mut changed = false;
                let mut clipboard_write: Option<String> = None;

                // daw_01 #067: composition 確定/取消の Enter/Esc を rename commit/cancel に
                // 昇格させないための guard (詳細は TextInputState.composing_last_frame)。
                let preedit_was_active = !state.preedit.is_empty();
                let prev_composing = state.composing_last_frame;
                let ime_activity = !ime_events.is_empty();
                let mut composition_key_this_frame = false;
                let composition_active = preedit_was_active || ime_activity || prev_composing;

                // IME 先: preedit 開始時に selection を範囲削除して collapse、
                // commit は (preedit 経由で既に collapse 済みのはずだが念のため) 再度範囲削除して insert。
                for ev in ime_events {
                    match ev {
                        ImeEvent::Preedit { text: pre, .. } => {
                            if state.preedit.is_empty()
                                && delete_range(&mut working, &mut cursor, &mut anchor)
                            {
                                changed = true;
                            }
                            state.preedit = pre;
                        }
                        ImeEvent::Commit(committed_text) => {
                            state.preedit.clear();
                            if delete_range(&mut working, &mut cursor, &mut anchor) {
                                changed = true;
                            }
                            if !committed_text.is_empty() {
                                working.insert_str(cursor, &committed_text);
                                cursor += committed_text.len();
                                anchor = cursor;
                                changed = true;
                            }
                        }
                        // M15: OS text store (TSF) 由来の任意 range 置換 (まぜ書き変換結果 /
                        // 再変換)。selection ではなく明示 range を `replace_range` で書き換える。
                        ImeEvent::ReplaceRange { start_byte, end_byte, text: rep, new_cursor } => {
                            state.preedit.clear();
                            let len = working.len();
                            let mut lo = start_byte.min(len);
                            let mut hi = end_byte.min(len);
                            if lo > hi {
                                std::mem::swap(&mut lo, &mut hi);
                            }
                            // ACP→byte 変換は char 境界を保証するが、防御的に丸める。
                            lo = prev_char_boundary(&working, lo);
                            hi = next_char_boundary(&working, hi);
                            working.replace_range(lo..hi, &rep);
                            cursor = prev_char_boundary(&working, new_cursor.min(working.len()));
                            anchor = cursor;
                            changed = true;
                        }
                        // M15: text store (TSF) からの selection 変更 (text 不変)。
                        ImeEvent::SetSelection { anchor_byte, cursor_byte } => {
                            state.preedit.clear();
                            let len = working.len();
                            anchor = prev_char_boundary(&working, anchor_byte.min(len));
                            cursor = prev_char_boundary(&working, cursor_byte.min(len));
                            // text 不変なので changed は立てない (cursor/anchor のみ更新)。
                        }
                    }
                }

                // 通常キー (preedit 中は KeyEvent::text の文字挿入は IME に取られる想定で空が多い)。
                for ev in key_events {
                    if !matches!(ev.state, ElementState::Pressed) {
                        continue;
                    }
                    match ev.physical_key {
                        PhysicalKey::Backspace => {
                            if delete_range(&mut working, &mut cursor, &mut anchor) {
                                changed = true;
                            } else if cursor > 0 {
                                let prev = prev_char_boundary(&working, cursor - 1);
                                working.replace_range(prev..cursor, "");
                                cursor = prev;
                                anchor = prev;
                                changed = true;
                            }
                        }
                        PhysicalKey::ArrowLeft => {
                            if mods.shift {
                                // selection 拡張: anchor 固定で cursor だけ左移動。
                                if cursor > 0 {
                                    cursor = prev_char_boundary(&working, cursor - 1);
                                }
                            } else if cursor != anchor {
                                // selection を min に collapse。
                                let lo = cursor.min(anchor);
                                cursor = lo;
                                anchor = lo;
                            } else if cursor > 0 {
                                cursor = prev_char_boundary(&working, cursor - 1);
                                anchor = cursor;
                            }
                        }
                        PhysicalKey::ArrowRight => {
                            if mods.shift {
                                if cursor < working.len() {
                                    cursor = next_char_boundary(&working, cursor + 1);
                                }
                            } else if cursor != anchor {
                                let hi = cursor.max(anchor);
                                cursor = hi;
                                anchor = hi;
                            } else if cursor < working.len() {
                                cursor = next_char_boundary(&working, cursor + 1);
                                anchor = cursor;
                            }
                        }
                        // Home / End (daw_01 r.md #10): 単一行なので行頭 (offset 0) /
                        // 行末 (len) へカーソル移動。 Shift で anchor 固定の選択拡張
                        // (ArrowLeft/Right と同 idiom)。 text は変えないので changed 無し。
                        // これらは `ShortcutMap::set_typing_only` 宣言で typing 中 global seek を
                        // 抑止した上で widget に届く (抑止しないとプレイヘッドが飛ぶ)。
                        PhysicalKey::Home => {
                            cursor = 0;
                            if !mods.shift {
                                anchor = 0;
                            }
                        }
                        PhysicalKey::End => {
                            cursor = working.len();
                            if !mods.shift {
                                anchor = cursor;
                            }
                        }
                        // M14 Phase 57 (daw_01 #016): NumpadEnter も commit 扱い。
                        // DAW の数値入力 (BPM / time_sig / 拍数 / ピッチ等) でテンキー Enter を
                        // 多用する慣習 (Cubase / REAPER / Logic 全部 numpad Enter で commit)。
                        PhysicalKey::Enter | PhysicalKey::NumpadEnter => {
                            // daw_01 #067: composition 確定 Enter は IME が消費したものとみなし
                            // commit に昇格させない。素の Enter は従来どおり commit。
                            // 長押しのリピートも確定にしない (確定で出た確認を、見る前に通してしまう)。
                            composition_key_this_frame = true;
                            if !composition_active && !ev.repeat {
                                committed = true;
                            }
                        }
                        PhysicalKey::Escape => {
                            // daw_01 #067 (副次): composition 取消 Esc を rename cancel に波及させない。
                            composition_key_this_frame = true;
                            if !composition_active {
                                escape_pressed = true;
                            }
                        }
                        // (M14 Phase 86 / daw_01 #057) ↑↓ は text_input 単一行では未使用なので
                        // edge を Response に積んで caller に委譲 (type-ahead picker / combobox 用)。
                        // keyboard_events から消費されるが ev.text は無いので text への影響なし。
                        PhysicalKey::ArrowUp => {
                            nav_up = true;
                        }
                        PhysicalKey::ArrowDown => {
                            nav_down = true;
                        }
                        _ => {
                            if let Some(input_text) = &ev.text {
                                let filtered: String =
                                    input_text.chars().filter(|c| !c.is_control()).collect();
                                if !filtered.is_empty() {
                                    delete_range(&mut working, &mut cursor, &mut anchor);
                                    working.insert_str(cursor, &filtered);
                                    cursor += filtered.len();
                                    anchor = cursor;
                                    changed = true;
                                }
                            }
                        }
                    }
                }

                // typing-only shortcut の処理 (key 処理後)。
                if select_all_pressed {
                    anchor = 0;
                    cursor = working.len();
                }
                if cut_pressed || copy_pressed {
                    let lo = cursor.min(anchor);
                    let hi = cursor.max(anchor);
                    if lo != hi {
                        clipboard_write = Some(working[lo..hi].to_string());
                        if cut_pressed {
                            working.replace_range(lo..hi, "");
                            cursor = lo;
                            anchor = lo;
                            changed = true;
                        }
                    }
                }
                if paste_pressed
                    && let Some(p) = pasted_text
                {
                    let filtered: String = p.chars().filter(|c| !c.is_control()).collect();
                    if delete_range(&mut working, &mut cursor, &mut anchor) {
                        changed = true;
                    }
                    if !filtered.is_empty() {
                        working.insert_str(cursor, &filtered);
                        cursor += filtered.len();
                        anchor = cursor;
                        changed = true;
                    }
                }
                if delete_pressed {
                    if delete_range(&mut working, &mut cursor, &mut anchor) {
                        changed = true;
                    } else if cursor < working.len() {
                        let next = next_char_boundary(&working, cursor + 1);
                        working.replace_range(cursor..next, "");
                        // cursor / anchor は変わらない (削除された分が後ろに詰まる)
                        anchor = cursor;
                        changed = true;
                    }
                }

                if changed {
                    new_text = Some(working.clone());
                }
                state.cursor_byte = cursor.min(working.len());
                state.anchor_byte = anchor.min(working.len());
                // M14 Phase 59: buffer_text に書き戻す (frame 跨ぎの source-of-truth)
                state.buffer_text.clone_from(&working);
                // daw_01 #067: composition 活動があり、その確定/取消 key が **この frame に
                // 来ていない** ときだけ次フレーム guard を立てる (batched なら false)。
                state.composing_last_frame = ime_activity && !composition_key_this_frame;
                // displayed_text も typing 後の値に更新 (描画 / IME / committed_text 用)
                displayed_text = working;
                if let Some(s) = clipboard_write {
                    self.set_clipboard_text(s);
                }
            } else {
                // (review) guard は「次に割れて届く 1 frame」 限定。 無入力 frame で
                // 必ず false に落とす — 落とさないと、 Enter を伴わない IME 確定
                // (マウス候補クリック / 自動確定) の後、 何秒後でも最初の submit
                // Enter / Esc が 1 回無視される。
                let state: &mut TextInputState = self.widget_state(wid);
                state.composing_last_frame = false;
            }
        }
        if escape_pressed || (committed && style.blur_on_enter) {
            self.clear_focus_if_focused(wid);
        }
        // 次フレームの gained_focus / `lost_focus_elsewhere` の基準 = この呼び出しの終わりに focus を持っているか。
        // Esc と自分で検知した blur はここで落ちるので、 次フレームに 2 度目の合図を出さない。
        self.widget_state::<TextInputState>(wid).last_focused = self.is_focused(wid);

        // 描画用 cursor + anchor + preedit を state から取り出す。
        // M14 Phase 59: cursor / anchor の clamp は displayed_text (= focus 中 buffer_text、
        // 非 focus 中 text 引数) の長さに対して行う。
        let (cursor_byte_for_draw, anchor_byte_for_draw, preedit_for_draw) = {
            let state: &mut TextInputState = self.widget_state(wid);
            (
                state.cursor_byte.min(displayed_text.len()),
                state.anchor_byte.min(displayed_text.len()),
                state.preedit.clone(),
            )
        };

        // 横スクロール: cursor が欄の内側に収まるよう最小限だけずらす (= OS / ブラウザの
        // 1 行入力欄と同じ規則)。 非 focus では 0 に戻して先頭を見せる。 テキストは rect で
        // clip されるので、 これが無いと欄より長い入力が「打っているのに見えない」 になる
        // (piano_roll の note 幅 lyric 欄 / mixer strip の 30px pan 欄)。
        //
        // **非 focus では一切 measure しない**: text_input は picker の検索欄のように
        // 「常に描かれているが focus されていない」 使い方が普通で、 そこで毎フレーム
        // shape を走らせるのは無駄 (scroll は focus 中の cursor 追従にしか要らない)。
        let scroll_x = if was_focused {
            let preedit_w = self.measure_text(&preedit_for_draw, style.font_size);
            let caret_rel = self.measure_text(
                displayed_text.get(..cursor_byte_for_draw).unwrap_or(""),
                style.font_size,
            ) + preedit_w;
            let total_w = self.measure_text(&displayed_text, style.font_size) + preedit_w;
            let visible_w = (rect.w - style.pad_x * 2.0).max(1.0);
            let state: &mut TextInputState = self.widget_state(wid);
            let mut sx = state.scroll_x;
            if caret_rel < sx {
                sx = caret_rel;
            } else if caret_rel > sx + visible_w {
                sx = caret_rel - visible_w;
            }
            // 末尾を消した後に空白だけが見えている状態を作らない。
            state.scroll_x = sx.clamp(0.0, (total_w - visible_w).max(0.0));
            state.scroll_x
        } else {
            let state: &mut TextInputState = self.widget_state(wid);
            state.scroll_x = 0.0;
            0.0
        };

        // 描画。M4 Phase 11: with_widget_node で input_hash キャッシュ。
        // text / cursor / anchor / preedit / focused が同じなら描画スキップ可。
        let input_hash = hash_inputs((
            b"text_input",
            rect.x.to_bits(),
            rect.y.to_bits(),
            rect.w.to_bits(),
            rect.h.to_bits(),
            displayed_text.as_str(),
            cursor_byte_for_draw as u64,
            anchor_byte_for_draw as u64,
            preedit_for_draw.as_str(),
            was_focused,
            // tuple の Hash impl は 12 要素までなので、 タイポグラフィ系はまとめて畳む。
            (style.font_size.to_bits(), style.pad_x.to_bits(), scroll_x.to_bits()),
        ));
        let preedit_str = preedit_for_draw.clone();
        let displayed_for_draw = displayed_text.clone();
        let style_copy = *style;
        self.with_widget_node(wid, input_hash, |ui| {
            draw_text_input(
                ui,
                rect,
                &displayed_for_draw,
                was_focused,
                cursor_byte_for_draw,
                anchor_byte_for_draw,
                &preedit_str,
                style_copy,
                scroll_x,
            );
        });

        // フォーカス中なら IME 候補ウィンドウ位置を要求する (cursor 直下)。
        if was_focused {
            let pad_x = style.pad_x;
            let font_size = style.font_size;
            let prefix = displayed_text.get(..cursor_byte_for_draw).unwrap_or("");
            let cursor_x = rect.x + pad_x - scroll_x
                + self.measure_text(prefix, font_size)
                + self.measure_text(&preedit_for_draw, font_size);
            // 描画側 (`draw_text_input`) と同じ caret 幾何 (= 行の高さを rect 中央に置く)。
            let caret = caret_rect(rect, *style, cursor_x);
            self.request_ime(caret);
            // M15: text store (TSF) に text + selection + caret を publish。rtry のまぜ書き
            // GetText / MS-IME 再変換がアプリのテキストを読めるようにする。preedit 中は selection
            // を collapse 済みなので displayed の cursor/anchor をそのまま渡す。
            // E1 (r.md #8): 各文字境界の (x, byte) を測って publish。GetACPFromPoint の
            // 逆 hit-test (点→ACP、MS-IME マウス再変換) に使う。caret_x と同じ
            // `rect.x + pad_x + 累積幅` 座標系。1 文字ずつ累積するので kerning は無視するが
            // (O(n)、focused field のみ)、再変換の単語選択には十分。
            let char_boundaries = {
                let mut bounds = Vec::with_capacity(displayed_text.len() + 1);
                let mut x = rect.x + pad_x - scroll_x;
                let mut byte = 0usize;
                bounds.push((x, byte));
                let mut buf = [0u8; 4];
                for c in displayed_text.chars() {
                    x += self.measure_text(c.encode_utf8(&mut buf), font_size);
                    byte += c.len_utf8();
                    bounds.push((x, byte));
                }
                bounds
            };
            self.publish_text_document(
                &displayed_text,
                anchor_byte_for_draw,
                cursor_byte_for_draw,
                caret,
                char_boundaries,
            );
            // M8 Phase 30: typing 中フラグを立てて、修飾なし shortcut の global 発動を抑制可能に。
            self.set_typing_focus(true);
        }

        // commit frame では「確定時点の working buffer の最終値」を返す。 Enter (committed) と
        // blur (外 click, blurred) は両方 was_focused=true で入力処理を通している (上記 #112) ため、
        // displayed_text は typing / batched IME を反映した buffer。 そのまま返せばよい。
        // 外で失った focus は既に focus が無い (displayed_text は `text` 引数) ので、 前フレームまでの buffer を返す。
        let committed_text = (committed || blurred)
            .then(|| displayed_text.clone())
            .or_else(|| lost_focus_elsewhere.then(|| self.widget_state::<TextInputState>(wid).buffer_text.clone()));

        if let Some(t) = new_text {
            let edit = on_change(t);
            self.push_edit(edit);
        }

        TextInputResponse {
            focused: was_focused,
            committed,
            committed_text,
            blurred: blurred || lost_focus_elsewhere,
            nav_up,
            nav_down,
            typed,
        }
    }

    /// 自分の知らないところで失った focus か: 前フレームの終わりに持っていたのに、 今は持っていない
    /// (`self_blurred` = このフレームに自分で外の press を見た。 そちらで数えたものは数えない)。
    ///
    /// 外の press が自分に届かなかった (先に描いた widget が消費した / hit clip の外を押した) ときは host が
    /// release フレームの末尾に focus を外すので、 気付くのは次のフレーム。 別の widget が focus を取ったときも
    /// 同じ。 どれも「外で確定」の合図なので [`TextInputResponse::blurred`] に載せる (載せないと、 押した場所
    /// しだいで確定されず、 入力欄だけ残る)。 前フレームに描かれていなければ数えない — 見えない間に外れた
    /// だけで、 再表示したときに古い buffer で確定しない。
    fn text_input_lost_focus_elsewhere(&mut self, wid: WidgetId, self_blurred: bool) -> bool {
        !self_blurred
            && !self.is_focused(wid)
            && self.was_widget_visible_last_frame(wid)
            && self.widget_state::<TextInputState>(wid).last_focused
    }

    /// vstack カーソル位置に 1 行 text_input を追加 (高さ 28px、幅は cursor 幅)。
    pub fn text_input<F>(
        &mut self,
        id: impl Hash,
        text: &str,
        on_change: F,
    ) -> TextInputResponse
    where
        F: FnOnce(String) -> Edit<M>,
    {
        let pad = 8.0;
        let h = 28.0;
        let rect = Rect {
            x: self.cursor.x + pad,
            y: self.cursor.y + self.next_y,
            w: self.cursor.w - pad * 2.0,
            h,
        };
        let resp = self.text_input_at(id, rect, text, &TextInputStyle::default(), on_change);
        self.next_y += h + pad;
        resp
    }

    /// M11 Phase 52 (daw_01 conversation #013): `text_input_at` と同じ挙動だが、widget が
    /// 「前フレームに登場していなかった」場合に **自動でキーボードフォーカスを取得**
    /// + 全選択する (`text_input_at` の gained_focus 検知が 1 箇所で処理する)。
    ///
    /// 用途: rename UI / inline edit の「メニュー → text_input 表示 → 即タイプで上書き」
    /// (Logic / Bitwig / Cubase / OS の F2 rename 慣習) を 1 関数で実現する。
    ///
    /// 「初回 show」判定は internal Scenegraph (前フレーム登場 widget の eviction 機構)
    /// を使う実装で、caller 側の boolean flag は不要。完全に非表示 (フレーム飛ばし) →
    /// 戻ったときも再度 focus する。
    ///
    /// M14 Phase 57 で「初回 show 時 cursor を末尾」→「初回 show 時 全選択」に変更
    /// (CLAUDE.md「破壊的 API 変更を恐れない」、OS の F2 rename 標準挙動と一致)。
    pub fn text_input_at_focused<F>(
        &mut self,
        id: impl Hash,
        rect: Rect,
        text: &str,
        style: &TextInputStyle,
        on_change: F,
    ) -> TextInputResponse
    where
        F: FnOnce(String) -> Edit<M>,
    {
        let wid = WidgetId::ROOT.child((b"text_input", &id));
        if !self.was_widget_visible_last_frame(wid) {
            // 初回 show (or 一度消えて再登場): 自動 focus 取得 + state reset。
            // **重要 (M14 Phase 59 / daw_01 #017 再表示 bug fix)**:
            // state.last_focused が前 session の終了時 (`true`) のまま残っていると、
            // 直後の `text_input_at` で `prev == true` となり gained_focus が検知されず
            // buffer / 全選択 reset が走らない (= 前回入力した text が再表示される、
            // ユーザーから見ると「既に分配済の歌詞 'abc' が再び出てしまう」 症状)。
            // ここで明示的に `last_focused = false` に戻して、 直後の gained_focus path を
            // 発火させる (buffer = text 引数で初期化 + 全選択)。
            self.set_focus(wid);
            let state: &mut TextInputState = self.widget_state(wid);
            state.last_focused = false;
        }
        self.text_input_at(id, rect, text, style, on_change)
    }
}

/// cursor (キャレット) の矩形。 **行の高さをそのまま rect 中央に置く** ので、
/// font_size を小さくしても「文字より短い / はみ出す」 が起きない (旧実装の
/// `rect.h - 8.0` は font 14 / 高さ 22-28px の欄でしか成立しない固定値だった)。
/// 描画 (`draw_text_input`) と IME 候補位置要求が同じ写像を共有する。
fn caret_rect(rect: Rect, style: TextInputStyle, cursor_x: f32) -> Rect {
    let h = style.line_height().min(rect.h - 2.0).max(1.0);
    Rect { x: cursor_x, y: rect.y + (rect.h - h) * 0.5, w: 1.0, h }
}

// text / focus / cursor / anchor / preedit / style / scroll は各々独立した描画入力で、
// struct にまとめても呼び出しが 1 段深くなるだけ (`draw_scrubable_number` と同じ判断)。
#[allow(clippy::too_many_arguments)]
fn draw_text_input<M: ?Sized + 'static>(
    ui: &mut Ui<'_, M>,
    rect: Rect,
    text: &str,
    focused: bool,
    cursor_byte: usize,
    anchor_byte: usize,
    preedit: &str,
    style: TextInputStyle,
    scroll_x: f32,
) {
    // 背景。 palette の寿命は host の `'a` なので、 以下の `ui.push_*` (= `&mut`) と衝突しない。
    let p = ui.palette();
    let bg_fill = p.inset_bg;
    let border = if focused { p.border_focus } else { p.border };
    ui.push_rect(RectCommand {
        rect,
        fill: bg_fill,
        border,
        border_width: 1.5,
        radius: [3.0; 4],
        clip_rect: None,
    });

    // テキスト + preedit。preedit は cursor 位置に挿入して表示する。
    let pad_x = style.pad_x;
    let font_size = style.font_size;
    let line_h = style.line_height();
    // 横スクロール分だけ内容を左へ。 rect で clip するので欄の外へは出ない。
    let tx = rect.x + pad_x - scroll_x;
    let ty = rect.y + (rect.h - line_h) * 0.5;

    // M14 Phase 58: prefix / preedit の x advance を **glyphon と同じ shape** で実測。
    // 旧 `approx_text_width` (ASCII 7px / CJK 14px の固定概算) は proportional system font
    // の "m" (~11px) や "i" (~4px) で実 advance と大きくずれていた。
    let prefix = text.get(..cursor_byte).unwrap_or("");
    let suffix = text.get(cursor_byte..).unwrap_or("");
    let prefix_w = ui.measure_text(prefix, font_size);
    let preedit_w = ui.measure_text(preedit, font_size);

    // M14 Phase 57: 選択範囲の半透明矩形 (背景の上、テキストの下に積む)。
    // preedit 中は selection は collapse 済みなので考慮不要。focus 喪失時は描画しない。
    let sel_lo = cursor_byte.min(anchor_byte);
    let sel_hi = cursor_byte.max(anchor_byte);
    if focused && sel_lo != sel_hi && preedit.is_empty() {
        let lo_str = text.get(..sel_lo).unwrap_or("");
        let hi_str = text.get(..sel_hi).unwrap_or("");
        let sel_lo_w = ui.measure_text(lo_str, font_size);
        let sel_hi_w = ui.measure_text(hi_str, font_size);
        let sel_x = tx + sel_lo_w;
        let sel_w = sel_hi_w - sel_lo_w;
        ui.push_rect(RectCommand {
            rect: Rect { x: sel_x, y: ty, w: sel_w, h: line_h },
            fill: p.accent.with_alpha(0.45),
            border: Color::TRANSPARENT,
            border_width: 0.0,
            radius: [0.0; 4],
            clip_rect: Some(rect),
        });
    }

    // テキスト全体 (prefix + preedit + suffix) を 1 つの GlyphArea で描画する。
    // glyphon の自動レイアウトに任せれば、フォントの実 advance に基づいて正確に並ぶ
    // (proportional でも monospace でも OK)。preedit の色分けは GlyphArea が単色なので
    // 諦め、代わりに下線で区別する。
    let combined = if preedit.is_empty() {
        text.to_string()
    } else {
        let mut s = String::with_capacity(text.len() + preedit.len());
        s.push_str(prefix);
        s.push_str(preedit);
        s.push_str(suffix);
        s
    };
    if !combined.is_empty() {
        ui.push_text(GlyphArea {
            text: combined.into(),
            left: tx,
            top: ty,
            font_size,
            line_height: line_h,
            color: p.text,
            // 欄に収まらない長さを打ったとき、 グリフを欄の外へ流さない (この widget は
            // 横スクロールを持たないので溢れた分は見えなくなる)。 mixer strip のような
            // 狭い欄では、 溢れたグリフが隣の strip の上に重なって描かれてしまう。
            clip_rect: Some(rect),
            ..GlyphArea::default()
        });
    }

    // preedit の下線 (位置は実 measure)。 縦位置は **テキスト行の下端** に置く
    // (旧 `rect.h - 4.0` は font 14 / 高さ 28px の欄前提で、 font を下げると
    // 下線が文字の上に重なる)。
    if !preedit.is_empty() {
        let pre_x = tx + prefix_w;
        let underline_y = (ty + line_h - 1.0).min(rect.y + rect.h - 1.0);
        ui.push_lines(LineBatch {
            segments: vec![LineSegment {
                a: [pre_x, underline_y],
                b: [pre_x + preedit_w, underline_y],
                // IME composition (preedit) 専用の下線マーカー。 警告色でも選択色でもない
                // composition affordance なので、 専用トークンを持つ (r.md #48)。
                color: p.ime_preedit_underline,
            }]
            .into(),
            line_width_px: 1.5,
            clip_rect: Some(rect),
        });
    }

    // カーソル (フォーカス中のみ、preedit があれば末尾)。
    if focused {
        let caret = caret_rect(rect, style, tx + prefix_w + preedit_w);
        ui.push_lines(LineBatch {
            segments: vec![LineSegment {
                a: [caret.x, caret.y],
                b: [caret.x, caret.y + caret.h],
                color: p.text,
            }]
            .into(),
            line_width_px: 1.5,
            clip_rect: Some(rect),
        });
    }
}

#[cfg(test)]
mod tests {
    //! M11 Phase 52: `text_input_at_focused` のテスト群。
    //! 「初回 show」判定が前フレームの Scenegraph 登場有無に基づくこと、再登場時に
    //! 再 focus されること、連続 visible では caller の手動 blur を上書きしないこと
    //! を確認する。

    use daw_ui_platform::PhysicalSize;
    use daw_ui_renderer::{Rect, Scene};

    use super::{TextInputResponse, TextInputStyle};
    use crate::edit::Edit;
    use crate::id::WidgetId;
    use crate::input::FrameInput;
    use crate::ui::UiHost;

    /// `text_input_at_focused` が内部で計算する WidgetId と同じ式。テスト用 helper。
    fn text_input_wid(id: &str) -> WidgetId {
        WidgetId::ROOT.child((b"text_input", &id))
    }

    #[test]
    fn focused_variant_takes_focus_on_first_show() {
        // frame 1: text_input_at_focused 呼び出し → focus 取得
        let mut host: UiHost<()> = UiHost::no_redraw();
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: 800, height: 600 };

        host.frame_to_edits(&(), &mut scene, screen, FrameInput::default(), |(), ui| {
            ui.text_input_at_focused(
                "rename",
                Rect { x: 10.0, y: 10.0, w: 200.0, h: 28.0 },
                "abc",
                &TextInputStyle::default(),
                |_new| Edit::mutate(|()| {}),
            );
        });

        assert_eq!(
            host.focused_widget(),
            Some(text_input_wid("rename")),
            "初回 show でキーボードフォーカスを取得"
        );
    }

    /// r.md #62: 欄より長いテキストでも **cursor が欄の内側に留まる** (= 横スクロール)。
    /// テキストは rect で clip するので、 スクロールが無いと「打っているのに見えない」 に
    /// なる (piano_roll の note 幅 lyric 欄 / mixer strip の 30px pan 欄)。
    #[test]
    fn long_text_scrolls_horizontally_to_keep_caret_visible() {
        let mut host: UiHost<()> = UiHost::no_redraw();
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: 800, height: 600 };
        // 欄より確実に長い文字列。 focus 取得で cursor は末尾に置かれる。
        let long = "abcdefghijklmnopqrstuvwxyz0123456789";
        let style = TextInputStyle { font_size: 10.0, pad_x: 4.0, ..TextInputStyle::default() };
        let rect = Rect { x: 10.0, y: 10.0, w: 30.0, h: 16.0 };

        let mut total_w = 0.0_f32;
        host.frame_to_edits(&(), &mut scene, screen, FrameInput::default(), |(), ui| {
            total_w = ui.measure_text(long, style.font_size);
            ui.text_input_at_focused("scroll", rect, long, &style, |_new| Edit::mutate(|()| {}));
        });

        let glyph = scene
            .iter_glyphs()
            .find(|g| g.text.as_ref() == long)
            .expect("テキストが描画される");
        assert!(
            total_w > rect.w,
            "前提: テキスト幅 {total_w}px は欄幅 {}px より長い",
            rect.w
        );
        // cursor は末尾 = tx + total_w。 これが欄の内側 (右 pad の内) に収まる。
        let caret_x = glyph.left + total_w;
        assert!(
            caret_x <= rect.x + rect.w - style.pad_x + 0.01,
            "cursor ({caret_x}) が欄の右端 ({}) の内側に留まる",
            rect.x + rect.w - style.pad_x
        );
        assert!(
            glyph.left < rect.x + style.pad_x,
            "内容が左へスクロールしている (left={} / 非スクロール時 {})",
            glyph.left,
            rect.x + style.pad_x
        );
    }

    #[test]
    fn focused_variant_does_not_steal_focus_when_continuously_visible() {
        // frame 1: text_input_at_focused 呼び出し → focus 取得
        // frame 2: caller 側で別の widget に focus 移動 (set_focus 直接呼び)
        //          → text_input_at_focused は連続 visible なので focus を奪い返さない
        let mut host: UiHost<()> = UiHost::no_redraw();
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: 800, height: 600 };
        let other_wid = WidgetId::ROOT.child(b"other_input");

        // frame 1
        host.frame_to_edits(&(), &mut scene, screen, FrameInput::default(), |(), ui| {
            ui.text_input_at_focused(
                "rename",
                Rect { x: 10.0, y: 10.0, w: 200.0, h: 28.0 },
                "abc",
                &TextInputStyle::default(),
                |_new| Edit::mutate(|()| {}),
            );
        });
        assert_eq!(host.focused_widget(), Some(text_input_wid("rename")));
        scene.clear();

        // frame 2: caller 側で別 widget に focus 移動 + text_input_at_focused 連続呼び出し
        host.frame_to_edits(&(), &mut scene, screen, FrameInput::default(), |(), ui| {
            ui.set_focus(other_wid);
            ui.text_input_at_focused(
                "rename",
                Rect { x: 10.0, y: 10.0, w: 200.0, h: 28.0 },
                "abc",
                &TextInputStyle::default(),
                |_new| Edit::mutate(|()| {}),
            );
        });
        assert_eq!(
            host.focused_widget(),
            Some(other_wid),
            "連続 visible なら focus を奪い返さない (= caller の set_focus が勝つ)"
        );
    }

    #[test]
    fn focused_variant_re_focuses_after_invisible_frame() {
        // frame 1: 表示 → focus 取得
        // frame 2: 表示せず (= 不可視 → eviction)
        // frame 3: 再表示 → 再度 focus 取得
        let mut host: UiHost<()> = UiHost::no_redraw();
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: 800, height: 600 };
        let other_wid = WidgetId::ROOT.child(b"other_input");

        // frame 1: text_input_at_focused 表示 → focus
        host.frame_to_edits(&(), &mut scene, screen, FrameInput::default(), |(), ui| {
            ui.text_input_at_focused(
                "rename",
                Rect { x: 10.0, y: 10.0, w: 200.0, h: 28.0 },
                "abc",
                &TextInputStyle::default(),
                |_new| Edit::mutate(|()| {}),
            );
        });
        assert_eq!(host.focused_widget(), Some(text_input_wid("rename")));
        scene.clear();

        // frame 2: 表示なし (text_input_at_focused 呼び出さない) + 別 widget に focus 移動
        // (この間に scenegraph eviction で text_input の entry は消える)
        host.frame_to_edits(&(), &mut scene, screen, FrameInput::default(), |(), ui| {
            ui.set_focus(other_wid);
        });
        assert_eq!(host.focused_widget(), Some(other_wid));
        scene.clear();

        // frame 3: 再表示 → 再 focus
        host.frame_to_edits(&(), &mut scene, screen, FrameInput::default(), |(), ui| {
            ui.text_input_at_focused(
                "rename",
                Rect { x: 10.0, y: 10.0, w: 200.0, h: 28.0 },
                "abc",
                &TextInputStyle::default(),
                |_new| Edit::mutate(|()| {}),
            );
        });
        assert_eq!(
            host.focused_widget(),
            Some(text_input_wid("rename")),
            "不可視 → 再表示で再度 focus 取得 (= eviction で初回 show と同じ扱い)"
        );
    }

    /// daw_01 #016: テンキー Enter (`PhysicalKey::NumpadEnter`) も commit 扱いになる。
    /// メインキー Enter (`PhysicalKey::Enter`) と同じく `TextInputResponse.committed = true`
    /// を返す。DAW 数値入力 (BPM / time_sig / 拍数 / ピッチ等) でテンキー Enter を多用する
    /// 業界慣習 (Cubase / REAPER / Logic) に合わせる。
    #[test]
    fn commit_fires_on_numpad_enter() {
        use std::cell::Cell;

        use daw_ui_platform::{ElementState, KeyEvent, PhysicalKey};

        let mut host: UiHost<()> = UiHost::no_redraw();
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: 800, height: 600 };

        // frame 1: text_input_at_focused 表示 → 自動 focus
        host.frame_to_edits(&(), &mut scene, screen, FrameInput::default(), |(), ui| {
            ui.text_input_at_focused(
                "ti",
                Rect { x: 10.0, y: 10.0, w: 200.0, h: 28.0 },
                "abc",
                &TextInputStyle::default(),
                |_new| Edit::mutate(|()| {}),
            );
        });

        // frame 2: NumpadEnter を送って committed = true を確認
        let committed = Cell::new(false);
        let numpad_enter = KeyEvent {
            state: ElementState::Pressed,
            text: None,
            physical_key: PhysicalKey::NumpadEnter, repeat: false
        };
        host.frame_to_edits(
            &(),
            &mut scene,
            screen,
            FrameInput { keyboard: vec![numpad_enter], ..Default::default() },
            |(), ui| {
                let resp = ui.text_input_at_focused(
                    "ti",
                    Rect { x: 10.0, y: 10.0, w: 200.0, h: 28.0 },
                    "abc",
                    &TextInputStyle::default(),
                    |_new| Edit::mutate(|()| {}),
                );
                committed.set(resp.committed);
            },
        );
        assert!(committed.get(), "NumpadEnter で committed=true");
    }

    /// 既存挙動の回帰確認: メインキー Enter でも引き続き commit する。
    #[test]
    fn commit_still_fires_on_main_enter() {
        use std::cell::Cell;

        use daw_ui_platform::{ElementState, KeyEvent, PhysicalKey};

        let mut host: UiHost<()> = UiHost::no_redraw();
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: 800, height: 600 };

        host.frame_to_edits(&(), &mut scene, screen, FrameInput::default(), |(), ui| {
            ui.text_input_at_focused(
                "ti",
                Rect { x: 10.0, y: 10.0, w: 200.0, h: 28.0 },
                "abc",
                &TextInputStyle::default(),
                |_new| Edit::mutate(|()| {}),
            );
        });

        let committed = Cell::new(false);
        let enter = KeyEvent {
            state: ElementState::Pressed,
            text: None,
            physical_key: PhysicalKey::Enter, repeat: false
        };
        host.frame_to_edits(
            &(),
            &mut scene,
            screen,
            FrameInput { keyboard: vec![enter], ..Default::default() },
            |(), ui| {
                let resp = ui.text_input_at_focused(
                    "ti",
                    Rect { x: 10.0, y: 10.0, w: 200.0, h: 28.0 },
                    "abc",
                    &TextInputStyle::default(),
                    |_new| Edit::mutate(|()| {}),
                );
                committed.set(resp.committed);
            },
        );
        assert!(committed.get(), "Enter でも従来通り committed=true (回帰防止)");
    }

    // ============================================================================
    // M14 Phase 57: selection / Ctrl+A / Shift+Arrow / Delete / cut/copy/paste
    // ============================================================================

    use std::sync::{Arc, Mutex};

    use daw_ui_platform::{ElementState, KeyEvent, Modifiers, PhysicalKey};

    use crate::clipboard::ClipboardProvider;
    use crate::input::PointerFrame;

    /// テスト用 clipboard provider (Arc<Mutex<...>> で内容を共有して assertion で確認できる)。
    struct MemClipboard {
        text: Arc<Mutex<Option<String>>>,
    }

    impl ClipboardProvider for MemClipboard {
        fn get_text(&mut self) -> Option<String> {
            self.text.lock().unwrap().clone()
        }
        fn set_text(&mut self, t: String) {
            *self.text.lock().unwrap() = Some(t);
        }
    }

    fn key_pressed(physical: PhysicalKey) -> KeyEvent {
        KeyEvent { state: ElementState::Pressed, text: None, physical_key: physical , repeat: false}
    }

    fn key_pressed_text(physical: PhysicalKey, t: &str) -> KeyEvent {
        KeyEvent {
            state: ElementState::Pressed,
            text: Some(t.into()),
            physical_key: physical, repeat: false
        }
    }

    fn frame_with_keys(keys: Vec<KeyEvent>, mods: Modifiers) -> FrameInput {
        FrameInput {
            pointer: PointerFrame { modifiers: mods, ..Default::default() },
            keyboard: keys,
            ..Default::default()
        }
    }

    /// マウス操作の列を "abc あいう" の欄に流し、最後に X を打った後の文を返す。`(文字の境目, 押し始め, 離した)`
    /// を 1 フレームずつ。境目は `text` の byte 位置で、その x に pointer を置く (`None` = 欄の右の外)。
    fn mouse_then_type(select_all_on_focus: bool, steps: &[(Option<usize>, bool, bool)], shift_from: usize) -> String {
        let mut host: UiHost<()> = UiHost::no_redraw();
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: 800, height: 600 };
        let rect = Rect { x: 10.0, y: 10.0, w: 200.0, h: 28.0 };
        let style = TextInputStyle { select_all_on_focus, ..TextInputStyle::default() };
        let out: Arc<Mutex<String>> = Arc::new(Mutex::new("abc あいう".into()));
        let xs: Arc<Mutex<Vec<(usize, f32)>>> = Arc::default();
        let mut run = |input: FrameInput| {
            let (o, xs) = (out.clone(), xs.clone());
            let text = out.lock().unwrap().clone();
            host.frame(&mut (), &mut scene, screen, input, |(), ui| {
                let ends = text.char_indices().map(|(i, _)| i).chain([text.len()]);
                *xs.lock().unwrap() = ends.map(|i| (i, rect.x + style.pad_x + ui.measure_text(&text[..i], style.font_size))).collect();
                ui.text_input_at("ti", rect, &text, &style, move |new| {
                    *o.lock().unwrap() = new;
                    Edit::mutate(|()| {})
                });
            });
        };
        run(FrameInput::default());
        let mut held = false;
        for (n, &(at, press, release)) in steps.iter().enumerate() {
            let x = at.map_or(400.0, |at| xs.lock().unwrap().iter().find(|(i, _)| *i == at).unwrap().1 + 0.5);
            held = (held || press) && !release;
            run(FrameInput {
                pointer: PointerFrame {
                    pos: Some((x, 20.0)),
                    primary_pressed: held,
                    primary_just_pressed: press,
                    primary_just_released: release,
                    modifiers: Modifiers { shift: n >= shift_from, ..Default::default() },
                    ..Default::default()
                },
                ..Default::default()
            });
        }
        run(FrameInput::default());
        run(frame_with_keys(vec![key_pressed_text(PhysicalKey::Char('X'), "X")], Modifiers::default()));
        out.lock().unwrap().clone()
    }

    #[test]
    fn click_places_caret() {
        // 全選択しない欄は最初のクリックから、する欄は focus を取った後のクリックで。
        assert_eq!(mouse_then_type(false, &[(Some(2), true, true)], 99), "abXc あいう");
        assert_eq!(mouse_then_type(true, &[(Some(2), true, true)], 99), "X");
        let twice = [(Some(10), true, true), (None, false, false), (Some(2), true, true)];
        assert_eq!(mouse_then_type(true, &twice, 99), "abXc あいう");
    }

    #[test]
    fn drag_selects_a_range() {
        // 左→右、右→左、欄の外で離す (選択と focus が残る)。
        assert_eq!(mouse_then_type(false, &[(Some(1), true, false), (Some(7), false, false), (Some(7), false, true)], 99), "aXいう");
        assert_eq!(mouse_then_type(false, &[(Some(7), true, false), (Some(1), false, false), (Some(1), false, true)], 99), "aXいう");
        assert_eq!(mouse_then_type(false, &[(Some(4), true, false), (None, false, false), (None, false, true)], 99), "abc X");
    }

    #[test]
    fn shift_click_extends_and_double_click_selects_a_word() {
        let far = [(Some(1), true, true), (None, false, false), (Some(3), true, true)];
        assert_eq!(mouse_then_type(false, &far, 2), "aX あいう");
        assert_eq!(mouse_then_type(false, &[(Some(7), true, true), (Some(7), true, true)], 99), "abc X");
        assert_eq!(mouse_then_type(false, &[(Some(1), true, true), (Some(1), true, true)], 99), "X あいう");
    }

    /// Frame 1 (focus 取得 + 全選択 + typing_focus 立て) を回す helper。
    /// `frame()` を使うので末尾で clipboard provider への flush も走る (cut/copy 検証用)。
    fn run_focus_frame(host: &mut UiHost<()>, scene: &mut Scene, screen: PhysicalSize, text: &str) {
        let mut m = ();
        host.frame(&mut m, scene, screen, FrameInput::default(), |(), ui| {
            ui.text_input_at_focused(
                "ti",
                Rect { x: 10.0, y: 10.0, w: 200.0, h: 28.0 },
                text,
                &TextInputStyle::default(),
                |_new| Edit::mutate(|()| {}),
            );
        });
    }

    /// Frame 2: 与えた input でキー処理を 1 回回し、on_change に渡された text を返す。
    /// `text_input_at_focused` を使うので caller は連続して同じ text を渡せばよい。
    fn run_input_frame(
        host: &mut UiHost<()>,
        scene: &mut Scene,
        screen: PhysicalSize,
        text: &str,
        input: FrameInput,
    ) -> Option<String> {
        let observed: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let observed_capt = observed.clone();
        let mut m = ();
        host.frame(&mut m, scene, screen, input, |(), ui| {
            ui.text_input_at_focused(
                "ti",
                Rect { x: 10.0, y: 10.0, w: 200.0, h: 28.0 },
                text,
                &TextInputStyle::default(),
                |new| {
                    *observed_capt.lock().unwrap() = Some(new);
                    Edit::mutate(|()| {})
                },
            );
        });
        observed.lock().unwrap().clone()
    }

    #[test]
    fn gained_focus_selects_all_and_typing_replaces_text() {
        // Frame 1: focus 取得 → 全選択 (anchor=0, cursor=3 for "abc")
        // Frame 2: 't' 入力 → selection 範囲削除 + 't' insert → "t" になる
        let mut host: UiHost<()> = UiHost::no_redraw();
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: 800, height: 600 };

        run_focus_frame(&mut host, &mut scene, screen, "abc");
        scene.clear();

        let input = frame_with_keys(
            vec![key_pressed_text(PhysicalKey::Char('T'), "t")],
            Modifiers::default(),
        );
        let observed = run_input_frame(&mut host, &mut scene, screen, "abc", input);
        assert_eq!(observed.as_deref(), Some("t"), "全選択 → 't' で全置換");
    }

    #[test]
    fn ctrl_a_selects_all_then_delete_clears_text() {
        // Frame 1: focus 取得 (= 全選択)。
        // Frame 2: ArrowRight 2回 → selection collapse + cursor=末尾 (no-selection, cursor=3)。
        // Frame 3: Ctrl+A → 全選択 (anchor=0, cursor=3)。
        // Frame 4: Delete → 範囲削除 → "" になる。
        let mut host: UiHost<()> = UiHost::no_redraw();
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: 800, height: 600 };

        run_focus_frame(&mut host, &mut scene, screen, "abc");
        scene.clear();

        // Frame 2: ArrowRight (selection を末尾に collapse、cursor=3 anchor=3)
        let _ = run_input_frame(
            &mut host,
            &mut scene,
            screen,
            "abc",
            frame_with_keys(vec![key_pressed(PhysicalKey::ArrowRight)], Modifiers::default()),
        );
        scene.clear();

        // Frame 3: Ctrl+A → 全選択 (typing-only shortcut なので keyboard_events に残り、
        // text_input が take_typing_shortcut("select_all") で受ける)。
        let ctrl = Modifiers { ctrl: true, ..Modifiers::empty() };
        let _ = run_input_frame(
            &mut host,
            &mut scene,
            screen,
            "abc",
            frame_with_keys(vec![key_pressed(PhysicalKey::Char('A'))], ctrl),
        );
        scene.clear();

        // Frame 4: Delete → 範囲削除 → ""
        let observed = run_input_frame(
            &mut host,
            &mut scene,
            screen,
            "abc",
            frame_with_keys(vec![key_pressed(PhysicalKey::Delete)], Modifiers::default()),
        );
        assert_eq!(observed.as_deref(), Some(""), "Ctrl+A → Delete で空文字列");
    }

    #[test]
    fn delete_no_selection_removes_one_char_after_cursor() {
        // Frame 1: focus + 全選択
        // Frame 2: ArrowLeft → cursor=anchor=0 (collapse to min)
        // Frame 3: Delete → cursor 後 1 char ("abc" → "bc")
        let mut host: UiHost<()> = UiHost::no_redraw();
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: 800, height: 600 };

        run_focus_frame(&mut host, &mut scene, screen, "abc");
        scene.clear();
        let _ = run_input_frame(
            &mut host,
            &mut scene,
            screen,
            "abc",
            frame_with_keys(vec![key_pressed(PhysicalKey::ArrowLeft)], Modifiers::default()),
        );
        scene.clear();
        let observed = run_input_frame(
            &mut host,
            &mut scene,
            screen,
            "abc",
            frame_with_keys(vec![key_pressed(PhysicalKey::Delete)], Modifiers::default()),
        );
        assert_eq!(observed.as_deref(), Some("bc"), "selection なし Delete で 1 char 削除");
    }

    #[test]
    fn backspace_with_selection_removes_range() {
        // 全選択状態で Backspace → 範囲削除 → ""
        let mut host: UiHost<()> = UiHost::no_redraw();
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: 800, height: 600 };

        run_focus_frame(&mut host, &mut scene, screen, "abc");
        scene.clear();
        let observed = run_input_frame(
            &mut host,
            &mut scene,
            screen,
            "abc",
            frame_with_keys(vec![key_pressed(PhysicalKey::Backspace)], Modifiers::default()),
        );
        assert_eq!(observed.as_deref(), Some(""), "全選択 + Backspace で範囲削除");
    }

    #[test]
    fn shift_arrow_extends_selection_then_typing_replaces_only_selection() {
        // Frame 1: focus + 全選択 (anchor=0 cursor=3)
        // Frame 2: ArrowRight → collapse cursor=3 anchor=3
        // Frame 3: Shift+ArrowLeft → cursor=2 anchor=3 (= "c" 1 char 選択)
        // Frame 4: 'X' → "ab" + "X" = "abX"
        let mut host: UiHost<()> = UiHost::no_redraw();
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: 800, height: 600 };

        run_focus_frame(&mut host, &mut scene, screen, "abc");
        scene.clear();
        let _ = run_input_frame(
            &mut host,
            &mut scene,
            screen,
            "abc",
            frame_with_keys(vec![key_pressed(PhysicalKey::ArrowRight)], Modifiers::default()),
        );
        scene.clear();
        let shift = Modifiers { shift: true, ..Modifiers::empty() };
        let _ = run_input_frame(
            &mut host,
            &mut scene,
            screen,
            "abc",
            frame_with_keys(vec![key_pressed(PhysicalKey::ArrowLeft)], shift),
        );
        scene.clear();
        let observed = run_input_frame(
            &mut host,
            &mut scene,
            screen,
            "abc",
            frame_with_keys(
                vec![key_pressed_text(PhysicalKey::Char('X'), "X")],
                Modifiers::default(),
            ),
        );
        assert_eq!(
            observed.as_deref(),
            Some("abX"),
            "Shift+ArrowLeft で 1 char 選択 → 'X' で末尾 1 char を置換"
        );
    }

    #[test]
    fn copy_writes_selection_to_clipboard_without_modifying_text() {
        // 全選択 + Ctrl+C → clipboard に "abc"、text 不変
        let clip_text: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let provider = MemClipboard { text: clip_text.clone() };

        let mut host: UiHost<()> = UiHost::no_redraw().with_clipboard(provider);
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: 800, height: 600 };

        run_focus_frame(&mut host, &mut scene, screen, "abc");
        scene.clear();
        let ctrl = Modifiers { ctrl: true, ..Modifiers::empty() };
        let observed = run_input_frame(
            &mut host,
            &mut scene,
            screen,
            "abc",
            frame_with_keys(vec![key_pressed(PhysicalKey::Char('C'))], ctrl),
        );
        // text 不変 → on_change が呼ばれず observed = None
        assert_eq!(observed, None, "Ctrl+C は text を変えない");
        assert_eq!(
            clip_text.lock().unwrap().as_deref(),
            Some("abc"),
            "selection が clipboard に書かれる"
        );
    }

    #[test]
    fn cut_writes_selection_to_clipboard_and_removes() {
        // 全選択 + Ctrl+X → clipboard に "abc"、text = ""
        let clip_text: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let provider = MemClipboard { text: clip_text.clone() };

        let mut host: UiHost<()> = UiHost::no_redraw().with_clipboard(provider);
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: 800, height: 600 };

        run_focus_frame(&mut host, &mut scene, screen, "abc");
        scene.clear();
        let ctrl = Modifiers { ctrl: true, ..Modifiers::empty() };
        let observed = run_input_frame(
            &mut host,
            &mut scene,
            screen,
            "abc",
            frame_with_keys(vec![key_pressed(PhysicalKey::Char('X'))], ctrl),
        );
        assert_eq!(observed.as_deref(), Some(""), "Ctrl+X で範囲削除");
        assert_eq!(
            clip_text.lock().unwrap().as_deref(),
            Some("abc"),
            "selection が clipboard に書かれる"
        );
    }

    // ============================================================================
    // M14 Phase 86 (daw_01 #057): focus 中の ↑↓ を `TextInputResponse` に edge 返却
    // ============================================================================

    /// focus 中の ArrowUp → `resp.nav_up == true` / text 不変 / cursor 不変。
    /// ArrowDown も同様。 type-ahead picker (検索ボックスに focus を保ったまま
    /// 候補リストの cursor を上下移動) 用。
    #[test]
    fn arrow_up_down_reported_via_response_without_text_change() {
        use std::cell::Cell;

        let mut host: UiHost<()> = UiHost::no_redraw();
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: 800, height: 600 };

        // Frame 1: focus 取得
        run_focus_frame(&mut host, &mut scene, screen, "abc");
        scene.clear();

        // Frame 2: ArrowUp → nav_up = true、 text に影響なし
        let nav_up = Cell::new(false);
        let nav_down = Cell::new(false);
        let mut m = ();
        host.frame(
            &mut m,
            &mut scene,
            screen,
            frame_with_keys(vec![key_pressed(PhysicalKey::ArrowUp)], Modifiers::default()),
            |(), ui| {
                let resp = ui.text_input_at_focused(
                    "ti",
                    Rect { x: 10.0, y: 10.0, w: 200.0, h: 28.0 },
                    "abc",
                    &TextInputStyle::default(),
                    |new| {
                        // 反映しない (controlled caller の最小形): on_change が呼ばれたら不正。
                        panic!("ArrowUp で on_change が呼ばれた (text={new})");
                    },
                );
                nav_up.set(resp.nav_up);
                nav_down.set(resp.nav_down);
            },
        );
        assert!(nav_up.get(), "ArrowUp で nav_up=true");
        assert!(!nav_down.get(), "ArrowUp 単独で nav_down は false のまま");
        scene.clear();

        // Frame 3: ArrowDown → nav_down = true
        let nav_up = Cell::new(false);
        let nav_down = Cell::new(false);
        host.frame(
            &mut m,
            &mut scene,
            screen,
            frame_with_keys(vec![key_pressed(PhysicalKey::ArrowDown)], Modifiers::default()),
            |(), ui| {
                let resp = ui.text_input_at_focused(
                    "ti",
                    Rect { x: 10.0, y: 10.0, w: 200.0, h: 28.0 },
                    "abc",
                    &TextInputStyle::default(),
                    |new| panic!("ArrowDown で on_change が呼ばれた (text={new})"),
                );
                nav_up.set(resp.nav_up);
                nav_down.set(resp.nav_down);
            },
        );
        assert!(!nav_up.get(), "ArrowDown 単独で nav_up は false のまま");
        assert!(nav_down.get(), "ArrowDown で nav_down=true");
    }

    /// focus を持たない widget は ↑↓ を Response に積まない (keyboard_events に届かない)。
    /// ↑↓ は global shortcut layer を通り抜けるが、 take_keyboard_events_if_focused が
    /// focus 持ちにのみ events を渡すので、 非 focus widget の Response は false のまま。
    #[test]
    fn arrow_up_down_not_reported_when_not_focused() {
        use std::cell::Cell;

        let mut host: UiHost<()> = UiHost::no_redraw();
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: 800, height: 600 };

        // text_input_at_focused は初回 show で auto focus するが、 別 widget に focus を移してから
        // 連続 visible で text_input は focus を奪い返さない (= 非 focus 状態を作る)。
        run_focus_frame(&mut host, &mut scene, screen, "abc");
        scene.clear();

        let other_wid = WidgetId::ROOT.child(b"other_input");
        // Frame 2: 別 widget に focus 移動
        host.frame(
            &mut (),
            &mut scene,
            screen,
            FrameInput::default(),
            |(), ui| {
                ui.set_focus(other_wid);
                let _ = ui.text_input_at_focused(
                    "ti",
                    Rect { x: 10.0, y: 10.0, w: 200.0, h: 28.0 },
                    "abc",
                    &TextInputStyle::default(),
                    |_new| Edit::mutate(|()| {}),
                );
            },
        );
        scene.clear();

        // Frame 3: ArrowUp/Down を送る → 非 focus なので Response は false のまま
        let nav_up = Cell::new(true);
        let nav_down = Cell::new(true);
        host.frame(
            &mut (),
            &mut scene,
            screen,
            frame_with_keys(
                vec![key_pressed(PhysicalKey::ArrowUp), key_pressed(PhysicalKey::ArrowDown)],
                Modifiers::default(),
            ),
            |(), ui| {
                let resp = ui.text_input_at_focused(
                    "ti",
                    Rect { x: 10.0, y: 10.0, w: 200.0, h: 28.0 },
                    "abc",
                    &TextInputStyle::default(),
                    |_new| Edit::mutate(|()| {}),
                );
                nav_up.set(resp.nav_up);
                nav_down.set(resp.nav_down);
            },
        );
        assert!(!nav_up.get(), "非 focus widget は nav_up を返さない");
        assert!(!nav_down.get(), "非 focus widget は nav_down を返さない");
    }

    #[test]
    fn paste_replaces_selection_with_clipboard_content() {
        // 全選択 + Ctrl+V (clipboard 内容 = "XYZ") → text = "XYZ"
        let clip_text: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(Some("XYZ".to_string())));
        let provider = MemClipboard { text: clip_text };

        let mut host: UiHost<()> = UiHost::no_redraw().with_clipboard(provider);
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: 800, height: 600 };

        run_focus_frame(&mut host, &mut scene, screen, "abc");
        scene.clear();
        let ctrl = Modifiers { ctrl: true, ..Modifiers::empty() };
        let observed = run_input_frame(
            &mut host,
            &mut scene,
            screen,
            "abc",
            frame_with_keys(vec![key_pressed(PhysicalKey::Char('V'))], ctrl),
        );
        assert_eq!(observed.as_deref(), Some("XYZ"), "Ctrl+V で範囲を clipboard 内容で置換");
    }

    // ============================================================================
    // M15: ImeEvent::ReplaceRange (TSF まぜ書き / 再変換の書き戻し)
    // ============================================================================

    /// rtry まぜ書き相当: focus 中の selection に関係なく、IME 指定の **任意 range** を変換結果で
    /// 置換する。selection (focus で全選択) ではなく `[3..12]` を狙って置換できることを確認。
    #[test]
    fn replace_range_rewrites_arbitrary_range_for_mazegaki() {
        use crate::input::ImeEvent;

        let mut host: UiHost<()> = UiHost::no_redraw();
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: 800, height: 600 };

        // focus → 全選択 (anchor=0, cursor=12)。buffer_text = "あきしゃ" (各 3 byte)。
        run_focus_frame(&mut host, &mut scene, screen, "あきしゃ");
        scene.clear();

        // [3..12) = "きしゃ" を "汽車" に置換、cursor を末尾 (3 + 6 = 9) へ。
        let input = FrameInput {
            ime: vec![ImeEvent::ReplaceRange {
                start_byte: 3,
                end_byte: 12,
                text: "汽車".to_string(),
                new_cursor: 9,
            }],
            ..Default::default()
        };
        let observed = run_input_frame(&mut host, &mut scene, screen, "あきしゃ", input);
        assert_eq!(
            observed.as_deref(),
            Some("あ汽車"),
            "selection でない range を変換結果で置換 (まぜ書き)"
        );
    }

    /// `ReplaceRange` の境界 clamp: 範囲外 byte を渡しても panic せず末尾に丸める。
    #[test]
    fn replace_range_clamps_out_of_range() {
        use crate::input::ImeEvent;

        let mut host: UiHost<()> = UiHost::no_redraw();
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: 800, height: 600 };

        run_focus_frame(&mut host, &mut scene, screen, "abc");
        scene.clear();

        // end_byte=999, new_cursor=999 → working.len()=3 に clamp。"ab" + "Z" 置換。
        let input = FrameInput {
            ime: vec![ImeEvent::ReplaceRange {
                start_byte: 2,
                end_byte: 999,
                text: "Z".to_string(),
                new_cursor: 999,
            }],
            ..Default::default()
        };
        let observed = run_input_frame(&mut host, &mut scene, screen, "abc", input);
        assert_eq!(observed.as_deref(), Some("abZ"), "範囲外 end は末尾に clamp");
    }

    // ============================================================================
    // daw_01 #067: IME composition 確定 Enter を text_input commit に昇格させない
    // ============================================================================

    /// 1 frame 回して `resp.committed` を返す。
    fn committed_for(
        host: &mut UiHost<()>,
        scene: &mut Scene,
        screen: PhysicalSize,
        input: FrameInput,
    ) -> bool {
        let committed = std::cell::Cell::new(false);
        let mut m = ();
        host.frame(&mut m, scene, screen, input, |(), ui| {
            let resp = ui.text_input_at_focused(
                "ti",
                Rect { x: 10.0, y: 10.0, w: 200.0, h: 28.0 },
                "abc",
                &TextInputStyle::default(),
                |_new| Edit::mutate(|()| {}),
            );
            committed.set(resp.committed);
        });
        committed.get()
    }

    /// Commit と Enter が同 frame (batched) → Enter は commit に昇格しない。
    #[test]
    fn ime_commit_enter_same_frame_does_not_commit() {
        use crate::input::ImeEvent;

        let mut host: UiHost<()> = UiHost::no_redraw();
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: 800, height: 600 };
        run_focus_frame(&mut host, &mut scene, screen, "abc");
        scene.clear();

        let input = FrameInput {
            ime: vec![ImeEvent::Commit("猫".to_string())],
            keyboard: vec![key_pressed(PhysicalKey::Enter)],
            ..Default::default()
        };
        assert!(
            !committed_for(&mut host, &mut scene, screen, input),
            "composition 確定と同 frame の Enter は commit しない (daw_01 #067)"
        );
    }

    /// Commit と Enter が別 frame に割れても (frame 跨ぎ guard) → Enter は commit しない。
    #[test]
    fn ime_commit_then_split_enter_does_not_commit() {
        use crate::input::ImeEvent;

        let mut host: UiHost<()> = UiHost::no_redraw();
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: 800, height: 600 };
        run_focus_frame(&mut host, &mut scene, screen, "abc");
        scene.clear();

        // frame: Commit のみ (Enter は次 frame に割れる)。
        let _ = committed_for(
            &mut host,
            &mut scene,
            screen,
            FrameInput { ime: vec![ImeEvent::Commit("猫".to_string())], ..Default::default() },
        );
        scene.clear();
        // frame: Enter のみ → composing_last_frame guard で抑制。
        let c = committed_for(
            &mut host,
            &mut scene,
            screen,
            frame_with_keys(vec![key_pressed(PhysicalKey::Enter)], Modifiers::default()),
        );
        assert!(!c, "frame 跨ぎで割れた確定 Enter も commit しない (daw_01 #067)");
    }

    /// batched commit の **直後**に押す意図的な submit Enter は commit する
    /// (daw_01 提案の単純 1-frame bool だと誤抑制する箇所を refine で回避していることの検証)。
    #[test]
    fn deliberate_enter_after_batched_commit_commits() {
        use crate::input::ImeEvent;

        let mut host: UiHost<()> = UiHost::no_redraw();
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: 800, height: 600 };
        run_focus_frame(&mut host, &mut scene, screen, "abc");
        scene.clear();

        // frame: Commit + Enter batched → 抑制 (composing_last_frame は false に落ちる)。
        let _ = committed_for(
            &mut host,
            &mut scene,
            screen,
            FrameInput {
                ime: vec![ImeEvent::Commit("猫".to_string())],
                keyboard: vec![key_pressed(PhysicalKey::Enter)],
                ..Default::default()
            },
        );
        scene.clear();
        // frame: 意図的な submit Enter → commit する (誤抑制しない)。
        let c = committed_for(
            &mut host,
            &mut scene,
            screen,
            frame_with_keys(vec![key_pressed(PhysicalKey::Enter)], Modifiers::default()),
        );
        assert!(c, "batched commit 直後の意図的 submit Enter は commit する");
    }

    // ============================================================================
    // daw_01 #112: テキスト入力は focus loss (rect 外 click) で確定 (blurred)。
    // Esc では blurred を立てない (Esc は cancel)。
    // ============================================================================

    /// widget rect (10,10,200,28) の外 (500,500) を primary press する frame。
    fn frame_press_outside() -> FrameInput {
        FrameInput {
            pointer: PointerFrame {
                pos: Some((500.0, 500.0)),
                primary_just_pressed: true,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    /// 1 frame 回して TextInputResponse 全体を返す。
    fn resp_for(
        host: &mut UiHost<()>,
        scene: &mut Scene,
        screen: PhysicalSize,
        text: &str,
        input: FrameInput,
    ) -> TextInputResponse {
        let captured: Arc<Mutex<TextInputResponse>> =
            Arc::new(Mutex::new(TextInputResponse::default()));
        let capt = captured.clone();
        let mut m = ();
        host.frame(&mut m, scene, screen, input, |(), ui| {
            let resp = ui.text_input_at_focused(
                "ti",
                Rect { x: 10.0, y: 10.0, w: 200.0, h: 28.0 },
                text,
                &TextInputStyle::default(),
                |_new| Edit::mutate(|()| {}),
            );
            *capt.lock().unwrap() = resp;
        });
        captured.lock().unwrap().clone()
    }

    /// type した後 rect 外を click → blurred=true / committed=false、 確定 text は
    /// controlled `text` 引数ではなく typing の buffer (= on_change を撃たない caller でも確定可)。
    #[test]
    fn click_outside_blurs_and_commits_buffer() {
        let mut host: UiHost<()> = UiHost::no_redraw();
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: 800, height: 600 };

        // Frame 1: focus + 全選択。
        run_focus_frame(&mut host, &mut scene, screen, "abc");
        scene.clear();
        // Frame 2: 'Z' を type (全選択 → "Z")。 buffer_text = "Z"。
        let _ = run_input_frame(
            &mut host,
            &mut scene,
            screen,
            "abc",
            frame_with_keys(
                vec![key_pressed_text(PhysicalKey::Char('Z'), "Z")],
                Modifiers::default(),
            ),
        );
        scene.clear();
        // Frame 3: rect 外 click → blur。 controlled text は "abc" のまま (model に未反映を模擬)。
        let resp = resp_for(&mut host, &mut scene, screen, "abc", frame_press_outside());
        assert!(!resp.committed, "外 click は Enter ではないので committed=false");
        assert!(resp.blurred, "rect 外 click で focus 喪失 → blurred=true");
        // blur frame は frame-start focus を保持する (batched IME 取りこぼし防止のため was_focused に
        // blurred を畳む #112)。 実 focus は解放済みで、 次 frame では focused=false になる (下で確認)。
        assert_eq!(
            resp.committed_text.as_deref(),
            Some("Z"),
            "blur frame の committed_text は typing buffer ('Z')、 controlled text ('abc') ではない"
        );
        // 次 frame: click 無しで再描画 → focus は解放済み (blur が pending_focus を clear した)。
        scene.clear();
        let next = resp_for(&mut host, &mut scene, screen, "abc", FrameInput::default());
        assert!(!next.focused, "blur の次 frame では focus が解放されている");
        assert!(!next.blurred, "click が無ければ blurred は false");
    }

    /// daw_01 #112 回帰: IME 変換確定 (Ime::Commit) と rect 外 click が **同 frame** に来ても
    /// (Windows は composition 中の外 click で composition を finalize し、 Commit を mouse press と
    /// 同 frame に送る)、 確定した日本語が committed_text に載ること。 blur frame で input 処理を
    /// skip すると確定文字が buffer に取り込まれず空/古いまま commit される regression を防ぐ。
    #[test]
    fn batched_ime_commit_with_click_outside_commits_confirmed_text() {
        use crate::input::ImeEvent;

        let mut host: UiHost<()> = UiHost::no_redraw();
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: 800, height: 600 };

        // Frame 1: 空文字で focus 取得。
        run_focus_frame(&mut host, &mut scene, screen, "");
        scene.clear();

        // Frame 2: Ime::Commit("猫") と rect 外 click を同 frame に投入。
        let input = FrameInput {
            ime: vec![ImeEvent::Commit("猫".to_string())],
            pointer: PointerFrame {
                pos: Some((500.0, 500.0)),
                primary_just_pressed: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let resp = resp_for(&mut host, &mut scene, screen, "", input);
        assert!(resp.blurred, "外 click で blurred=true");
        assert_eq!(
            resp.committed_text.as_deref(),
            Some("猫"),
            "同 frame の batched IME Commit が確定文字として commit される (空/古い値にならない)"
        );
    }

    /// Esc は focus を失っても blurred=false (Esc は cancel なので commit に昇格させない)。
    #[test]
    fn escape_does_not_set_blurred() {
        let mut host: UiHost<()> = UiHost::no_redraw();
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: 800, height: 600 };

        run_focus_frame(&mut host, &mut scene, screen, "abc");
        scene.clear();
        let resp = resp_for(
            &mut host,
            &mut scene,
            screen,
            "abc",
            frame_with_keys(vec![key_pressed(PhysicalKey::Escape)], Modifiers::default()),
        );
        assert!(!resp.blurred, "Esc 由来の focus 解除は blurred=false");
        assert!(!resp.committed, "Esc は committed=false");
        assert!(resp.committed_text.is_none(), "Esc では committed_text は None");
        // 次のフレームも「外で失った」に数えない (Esc で外した focus は自分で落としている)。
        scene.clear();
        let next = resp_for(&mut host, &mut scene, screen, "abc", FrameInput::default());
        assert!(!next.blurred, "Esc の次のフレームも blurred=false");
    }

    /// 1 frame 回す。 `eat_press` = 入力欄より先に描いた widget が press / release を消費したことにする。
    fn resp_after(
        host: &mut UiHost<()>,
        scene: &mut Scene,
        screen: PhysicalSize,
        draw: bool,
        eat_press: bool,
        input: FrameInput,
    ) -> TextInputResponse {
        let captured: Arc<Mutex<TextInputResponse>> = Arc::new(Mutex::new(TextInputResponse::default()));
        let capt = captured.clone();
        let mut m = ();
        host.frame(&mut m, scene, screen, input, |(), ui| {
            if eat_press {
                ui.consume_pointer_click();
            }
            if draw {
                let resp = ui.text_input_at_focused(
                    "ti",
                    Rect { x: 10.0, y: 10.0, w: 200.0, h: 28.0 },
                    "abc",
                    &TextInputStyle::default(),
                    |_new| Edit::mutate(|()| {}),
                );
                *capt.lock().unwrap() = resp;
            }
        });
        captured.lock().unwrap().clone()
    }

    /// 外で click した (press も release も同じフレーム)。
    fn frame_click_outside() -> FrameInput {
        FrameInput {
            pointer: PointerFrame {
                pos: Some((500.0, 500.0)),
                primary_just_pressed: true,
                primary_just_released: true,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    /// 外の click を先に描いた widget が消費すると、 入力欄はそのフレームに blur を見られない。 host が
    /// release フレームの末尾に focus を外すので、 次のフレームに 1 回だけ blurred を返し、 確定 text は
    /// typing の buffer。
    #[test]
    fn focus_lost_to_an_earlier_widget_blurs_on_the_next_frame() {
        let mut host: UiHost<()> = UiHost::no_redraw();
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: 800, height: 600 };
        run_focus_frame(&mut host, &mut scene, screen, "abc");
        scene.clear();
        let typed = frame_with_keys(vec![key_pressed_text(PhysicalKey::Char('Z'), "Z")], Modifiers::default());
        let _ = run_input_frame(&mut host, &mut scene, screen, "abc", typed);
        scene.clear();

        let eaten = resp_after(&mut host, &mut scene, screen, true, true, frame_click_outside());
        assert!(!eaten.blurred, "press を見ていないフレームでは気付けない");
        scene.clear();
        let next = resp_after(&mut host, &mut scene, screen, true, false, FrameInput::default());
        assert!(!next.focused, "host が focus を外している");
        assert!(next.blurred, "外で失った focus を次のフレームに blurred で返す");
        assert_eq!(next.committed_text.as_deref(), Some("Z"), "確定 text は typing の buffer ('Z')");
        scene.clear();
        let after = resp_after(&mut host, &mut scene, screen, true, false, FrameInput::default());
        assert!(!after.blurred, "1 回の focus 喪失につき 1 回だけ");
    }

    /// 見えない間 (描かれていない間) に外れた focus では確定しない — 再表示したときに古い buffer で確定しない。
    #[test]
    fn focus_lost_while_hidden_does_not_blur() {
        let mut host: UiHost<()> = UiHost::no_redraw();
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: 800, height: 600 };
        run_focus_frame(&mut host, &mut scene, screen, "abc");
        scene.clear();
        // 描かないフレームで外を click (host が focus を外す)。
        let _ = resp_after(&mut host, &mut scene, screen, false, false, frame_click_outside());
        scene.clear();
        let shown = resp_after(&mut host, &mut scene, screen, true, false, FrameInput::default());
        assert!(!shown.blurred, "前フレームに描かれていなければ blurred=false");
    }
}
