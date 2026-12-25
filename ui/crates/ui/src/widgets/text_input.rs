//! `text_input` ウィジェット — 1 行テキスト編集 (UTF-8 / IME / OS 標準 selection)。
//!
//! - **Focus 取得時に全選択** (click / programmatic / `text_input_at_focused` 統一、F2 rename 標準挙動)。
//!   `TextInputStyle::select_all_on_focus = false` の欄はクリックでは全選択せず、下のマウス操作になる
//! - **マウス** (focus 中の欄。[`pointer`]): 押した位置にカーソル、ドラッグで範囲選択 (欄の外まで引くと横に送る)、
//!   Shift+クリックで選択を伸ばす、ダブルクリックで単語 (そのままドラッグで単語ごと)、トリプルクリックで行
//! - **キー** ([`keys`]): 矢印 / Home / End でカーソル、Ctrl+矢印で単語ごと、Shift を足すと選択。
//!   Backspace / Delete、Ctrl を足すと単語ごと。Enter / Escape は確定 / 自己 blur
//! - **shortcut**: 元に戻す / やり直し (欄の中だけの履歴。focus を取るたびに空から始まる)、全選択、
//!   カット / コピー / ペースト (Shift+Delete / Ctrl+Insert / Shift+Insert も)
//! - **IME preedit/commit** は選択を消して差し込む
//!
//! 文の変更と履歴は [`crate::text_edit::TextEditor`]、文字と x の対応は [`crate::caret_stops::CaretStops`] が持つ。
//! shortcut layer との衝突 (piano_roll / arrangement の `take_shortcut("delete")` 等) は `Ui::set_typing_focus(true)`
//! で避ける: typing-only と宣言された shortcut は、入力中は消費されずに欄へ届く。

use std::borrow::Cow;
use std::hash::Hash;

use daw_ui_renderer::{Color, GlyphArea, LineBatch, LineSegment, Rect, RectCommand};

use crate::caret_stops::CaretStops;
use crate::edit::Edit;
use crate::id::WidgetId;
use crate::scenegraph::hash_inputs;
use crate::text_edit::TextEditor;
use crate::ui::Ui;

mod keys;
mod pointer;

use keys::KeyOutcome;
use pointer::DragSelect;

/// text_input の永続状態。
#[derive(Debug, Default)]
pub(crate) struct TextInputState {
    /// focus 中に編集している文とカーソル・履歴 (focus 中の source-of-truth。uncontrolled)。
    ///
    /// focus を取ったフレームに `text` 引数で始め、以後 focus を失うまで `text` 引数は見ない。だから
    /// 「確定するまで model に書かない」欄 (歌詞 / 改名 / 数値) が、caller の自前 buffer なしで書ける。
    /// focus 中に外から model が変わっても、打っている文が勝つ。
    editor: TextEditor,
    /// IME 変換中の preedit テキスト。空文字列なら preedit 中ではない。
    /// 文には入れず、描画のときに cursor 位置に挿入表示する。
    preedit: String,
    /// 前フレームの **呼び出しの終わり** に focus を持っていたか (Esc / 自分で検知した blur の後の値)。
    /// `was_focused == true && last_focused == false` で「focus 取得」と判定し全選択する。
    /// `last_focused == true` なのに今は focus が無ければ「外で失った」(`blurred` に載せる)。
    last_focused: bool,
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
    /// 押したままドラッグして選択を伸ばしている間の、伸ばし方。
    drag: Option<DragSelect>,
    /// いま見せている文の、文字の境目と x (文が変わるまで使い回す)。
    layout: CaretStops,
}

impl TextInputState {
    /// 変換中の文字をカーソルの所に挟んだ、見せる文。
    fn composed(&self) -> Cow<'_, str> {
        let text = self.editor.text();
        if self.preedit.is_empty() {
            return Cow::Borrowed(text);
        }
        let (before, after) = text.split_at(self.editor.cursor());
        Cow::Owned([before, &self.preedit, after].concat())
    }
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
    /// まだ何も打っていない間の Ctrl+Z / Ctrl+Y をアプリへ渡すか。確定すると次の欄が続けて開く欄 (歌詞 / コード) で、
    /// いま確定したものをすぐ取り消せるようにする。1 文字でも打てば欄の中だけの履歴に効く。
    pub undo_to_app_until_edited: bool,
}

impl Default for TextInputStyle {
    fn default() -> Self {
        Self { font_size: 14.0, pad_x: 8.0, select_all_on_focus: true, blur_on_enter: false, undo_to_app_until_edited: false }
    }
}

impl TextInputStyle {
    /// 1 行の高さ (= `font_size * 1.2`)。 テキストの縦センタリングと cursor 高の SSoT。
    #[must_use]
    fn line_height(self) -> f32 {
        self.font_size * 1.2
    }

    /// `rect` のうち文が見える幅。
    fn visible_w(self, rect: Rect) -> f32 {
        (rect.w - self.pad_x * 2.0).max(1.0)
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

impl<M: ?Sized + 'static> Ui<'_, M> {
    /// focus を取ったフレームなら編集モデルを `text` で始めて全選択し、マウスで決めた選択があれば入れる
    /// (変換中は動かさない)。
    ///
    /// `undo_to_app_until_edited` の欄は、打つまでは `text` の変化も追う: アプリ側の undo で値が戻ったのに古い文を
    /// 見せ続けると、閉じるときの確定がその undo を打ち消してしまう。
    fn text_input_sync_focus(&mut self, wid: WidgetId, text: &str, style: &TextInputStyle) {
        let state: &mut TextInputState = self.widget_state(wid);
        let follow = style.undo_to_app_until_edited
            && state.preedit.is_empty()
            && state.editor.is_untouched()
            && state.editor.text() != text;
        if !state.last_focused || follow {
            state.editor.begin(text);
            state.preedit.clear();
        }
        if let Some((anchor, cursor)) = state.mouse_selection.take()
            && state.preedit.is_empty()
        {
            state.editor.select(anchor, cursor);
        }
    }

    /// `state.layout` を、いま見せる文 (focus 中は変換中の文字を挟んだ編集中の文、そうでなければ `text`) のものにする。
    /// 文が前と同じなら shape しない。
    fn text_input_layout(&mut self, wid: WidgetId, text: &str, focused: bool, font_size: f32) {
        let state: &mut TextInputState = self.widget_state(wid);
        let shown = if focused { state.composed() } else { Cow::Borrowed(text) };
        if state.layout.is_for(&shown, font_size) {
            return;
        }
        let shown = shown.into_owned();
        let stops = self.text_metrics.caret_stops(&mut *self.font_system, &shown, font_size);
        self.widget_state::<TextInputState>(wid).layout = CaretStops { text: shown, font_size, stops };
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
        // (下の `escaped` 経路) では blurred を立てない (Esc は cancel)。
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

        // focus 中は編集モデル (uncontrolled)、そうでなければ `text` 引数 (controlled) を見せる。
        let keys = if was_focused {
            self.text_input_sync_focus(wid, text, style);
            self.text_input_keys(wid)
        } else {
            KeyOutcome::default()
        };
        if keys.escaped || (keys.committed && style.blur_on_enter) {
            self.clear_focus_if_focused(wid);
        }
        // 次フレームの gained_focus / `lost_focus_elsewhere` の基準 = この呼び出しの終わりに focus を持っているか。
        // Esc と自分で検知した blur はここで落ちるので、 次フレームに 2 度目の合図を出さない。
        self.widget_state::<TextInputState>(wid).last_focused = self.is_focused(wid);

        if was_focused {
            self.text_input_show_focused(wid, rect, text, style);
        } else {
            // focus の無い欄は毎フレーム描かれるので、測りも複製もしない。
            self.widget_state::<TextInputState>(wid).scroll_x = 0.0;
            self.text_input_draw(wid, rect, style, Shown { text, ..Shown::default() });
        }

        // 確定時点の文。 Enter / 外 click / 外で失った focus のどれも、正本は編集モデル (typing と、同じフレームに
        // 届いた IME の確定を反映済み)。
        let state: &mut TextInputState = self.widget_state(wid);
        let committed_text =
            (keys.committed || blurred || lost_focus_elsewhere).then(|| state.editor.text().to_string());
        if keys.changed {
            let edit = on_change(state.editor.text().to_string());
            self.push_edit(edit);
        }

        TextInputResponse {
            focused: was_focused,
            committed: keys.committed,
            committed_text,
            blurred: blurred || lost_focus_elsewhere,
            nav_up: keys.nav_up,
            nav_down: keys.nav_down,
            typed: keys.typed,
        }
    }

    /// focus 中の欄を描き、IME と OS の text store に位置と文を伝える。
    fn text_input_show_focused(&mut self, wid: WidgetId, rect: Rect, text: &str, style: &TextInputStyle) {
        self.text_input_layout(wid, text, true, style.font_size);
        let visible_w = style.visible_w(rect);
        let state: &mut TextInputState = self.widget_state(wid);
        // 描く間だけ借り出す (下で戻す)。
        let layout = std::mem::take(&mut state.layout);
        let (anchor, cursor) = (state.editor.anchor(), state.editor.cursor());
        let preedit_len = state.preedit.len();
        let caret_x = layout.x_of(cursor + preedit_len);

        // 横スクロール: cursor が欄の内側に収まるよう最小限だけずらす (= OS / ブラウザの 1 行入力欄と同じ規則)。
        // テキストは rect で clip するので、これが無いと欄より長い入力が「打っているのに見えない」になる。
        // 末尾を消した後に空白だけが見えている状態も作らない。
        let shifted = if caret_x < state.scroll_x { caret_x } else { state.scroll_x.max(caret_x - visible_w) };
        let scroll_x = shifted.clamp(0.0, (layout.width() - visible_w).max(0.0));
        state.scroll_x = scroll_x;

        let (lo, hi) = state.editor.selection();
        let doc_text = state.editor.text().to_string();
        let shown = Shown {
            text: &layout.text,
            focused: true,
            scroll_x,
            caret_x,
            selection: if preedit_len == 0 { ordered(layout.x_of(lo), layout.x_of(hi)) } else { (0.0, 0.0) },
            preedit: if preedit_len == 0 { (0.0, 0.0) } else { ordered(layout.x_of(cursor), caret_x) },
        };
        self.text_input_draw(wid, rect, style, shown);

        // IME 候補ウィンドウの位置 (cursor 直下)。描画側と同じ caret 幾何。
        let origin = rect.x + style.pad_x - scroll_x;
        let caret = caret_rect(rect, *style, origin + caret_x);
        self.request_ime(caret);
        // M15: text store (TSF) に text + selection + caret を publish。rtry のまぜ書き GetText / MS-IME 再変換が
        // アプリのテキストを読めるようにする。各境目の x は GetACPFromPoint の逆 hit-test (点→ACP) に使う (E1 / r.md #8)。
        // 変換中の文字は文に入っていないので、境目からも外して後ろを詰める。
        let boundaries = layout
            .stops
            .iter()
            .filter(|&&(b, _)| preedit_len == 0 || b <= cursor || b > cursor + preedit_len)
            .map(|&(b, x)| (origin + x, if b <= cursor { b } else { b - preedit_len }))
            .collect();
        self.publish_text_document(doc_text, anchor, cursor, caret, boundaries);
        // M8 Phase 30: typing 中フラグを立てて、修飾なし shortcut の global 発動を抑制可能に。
        self.set_typing_focus(true);
        let state: &mut TextInputState = self.widget_state(wid);
        state.layout = layout;
        if style.undo_to_app_until_edited && preedit_len == 0 && state.editor.is_untouched() {
            self.pass_undo_to_app();
        }
    }

    /// 見た目が前フレームと同じなら描画を再利用する (M4 Phase 11 の `with_widget_node`)。
    fn text_input_draw(&mut self, wid: WidgetId, rect: Rect, style: &TextInputStyle, shown: Shown<'_>) {
        let input_hash = hash_inputs((
            b"text_input",
            [rect.x, rect.y, rect.w, rect.h, style.font_size, style.pad_x].map(f32::to_bits),
            shown.text,
            shown.focused,
            [shown.scroll_x, shown.caret_x].map(f32::to_bits),
            [shown.selection.0, shown.selection.1, shown.preedit.0, shown.preedit.1].map(f32::to_bits),
        ));
        self.with_widget_node(wid, input_hash, |ui| draw_text_input(ui, rect, *style, shown));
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

/// 欄の中に見せるもの。x は文の先頭からの px (描くときに余白と横スクロールを足す)。
#[derive(Debug, Clone, Copy, Default)]
struct Shown<'t> {
    text: &'t str,
    focused: bool,
    scroll_x: f32,
    caret_x: f32,
    /// 選択範囲の左右の端 (等しければ選択なし)。
    selection: (f32, f32),
    /// 変換中の文字の左右の端 (等しければ変換中でない)。
    preedit: (f32, f32),
}

/// 左右の順にした 2 つの x (右から左へ書く字では、文の後ろの方が左に来る)。
fn ordered(a: f32, b: f32) -> (f32, f32) {
    (a.min(b), a.max(b))
}

fn draw_text_input<M: ?Sized + 'static>(ui: &mut Ui<'_, M>, rect: Rect, style: TextInputStyle, shown: Shown<'_>) {
    // 背景。 palette の寿命は host の `'a` なので、 以下の `ui.push_*` (= `&mut`) と衝突しない。
    let p = ui.palette();
    let border = if shown.focused { p.border_focus } else { p.border };
    ui.push_rect(RectCommand {
        rect,
        fill: p.inset_bg,
        border,
        border_width: 1.5,
        radius: [3.0; 4],
        clip_rect: None,
    });

    let line_h = style.line_height();
    // 横スクロール分だけ内容を左へ。 rect で clip するので欄の外へは出ない。
    let tx = rect.x + style.pad_x - shown.scroll_x;
    let ty = rect.y + (rect.h - line_h) * 0.5;

    // 選択範囲の半透明矩形 (背景の上、テキストの下に積む)。
    let (sel_lo, sel_hi) = shown.selection;
    if sel_hi > sel_lo {
        ui.push_rect(RectCommand {
            rect: Rect { x: tx + sel_lo, y: ty, w: sel_hi - sel_lo, h: line_h },
            fill: p.accent.with_alpha(0.45),
            border: Color::TRANSPARENT,
            border_width: 0.0,
            radius: [0.0; 4],
            clip_rect: Some(rect),
        });
    }

    // 変換中の文字も含めた全体を 1 つの GlyphArea で描く (glyphon が実 advance で並べる)。GlyphArea は単色なので、
    // 変換中の文字は色でなく下線で区別する。
    if !shown.text.is_empty() {
        ui.push_text(GlyphArea {
            text: shown.text.into(),
            left: tx,
            top: ty,
            font_size: style.font_size,
            line_height: line_h,
            color: p.text,
            // 欄に収まらないグリフを隣の widget の上に流さない (mixer strip のような狭い欄)。
            clip_rect: Some(rect),
            ..GlyphArea::default()
        });
    }

    let mut line = |a: [f32; 2], b: [f32; 2], color: Color| {
        ui.push_lines(LineBatch {
            segments: vec![LineSegment { a, b, color }].into(),
            line_width_px: 1.5,
            clip_rect: Some(rect),
        });
    };
    // 変換中の下線 (IME 専用の色。r.md #48)。 縦位置は **テキスト行の下端** (font を下げても文字に重ならない)。
    let (pre_lo, pre_hi) = shown.preedit;
    if pre_hi > pre_lo {
        let y = (ty + line_h - 1.0).min(rect.y + rect.h - 1.0);
        line([tx + pre_lo, y], [tx + pre_hi, y], p.ime_preedit_underline);
    }
    if shown.focused {
        let caret = caret_rect(rect, style, tx + shown.caret_x);
        line([caret.x, caret.y], [caret.x, caret.y + caret.h], p.text);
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
    use crate::input::{ImeEvent, PointerFrame};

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
        // text_input に届く)。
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

    // ============================================================================
    // 一般的な入力欄の編集操作 (元に戻す / 単語ごと / トリプルクリック / 端のドラッグ / 貼り付け)
    // ============================================================================

    /// 1 つの欄を実際の使い方どおりに回す。確定するまで model に書かない欄 (`text` は変わらない)。
    struct Field {
        host: UiHost<()>,
        scene: Scene,
        clipboard: Arc<Mutex<Option<String>>>,
        rect: Rect,
        style: TextInputStyle,
        initial: String,
        /// 直近の `on_change` に渡った文。
        text: String,
        /// 欄が消費せず、アプリの shortcut として届いたもの。
        leaked: Vec<&'static str>,
    }

    const CTRL: Modifiers = Modifiers { ctrl: true, shift: false, alt: false, logo: false };
    const SHIFT: Modifiers = Modifiers { ctrl: false, shift: true, alt: false, logo: false };
    const CTRL_SHIFT: Modifiers = Modifiers { ctrl: true, shift: true, alt: false, logo: false };

    impl Field {
        /// focus を取り、カーソルを文の末尾に置いた欄 (選択なし)。
        fn new(initial: &str) -> Self {
            let clipboard: Arc<Mutex<Option<String>>> = Arc::default();
            let host = UiHost::no_redraw().with_clipboard(MemClipboard { text: clipboard.clone() });
            let rect = Rect { x: 10.0, y: 10.0, w: 200.0, h: 28.0 };
            let mut f = Self { host, scene: Scene::new(), clipboard, rect, style: TextInputStyle { select_all_on_focus: false, ..TextInputStyle::default() }, initial: initial.into(), text: initial.into(), leaked: Vec::new() };
            f.frame(FrameInput::default());
            f.key(PhysicalKey::End, Modifiers::default());
            f
        }

        fn frame(&mut self, input: FrameInput) {
            self.scene.clear();
            let style = self.style;
            let changed: Arc<Mutex<Option<String>>> = Arc::default();
            let mut leaked = Vec::new();
            self.host.frame(&mut (), &mut self.scene, PhysicalSize { width: 800, height: 600 }, input, |(), ui| {
                let out = changed.clone();
                ui.text_input_at_focused("f", self.rect, &self.initial, &style, move |new| {
                    *out.lock().unwrap() = Some(new);
                    Edit::mutate(|()| {})
                });
                leaked.extend(["undo", "redo", "copy", "paste", "cut", "select_all", "delete"].into_iter().filter(|n| ui.take_shortcut(n)));
            });
            self.leaked.extend(leaked);
            if let Some(new) = changed.lock().unwrap().take() {
                self.text = new;
            }
        }

        fn key(&mut self, key: PhysicalKey, mods: Modifiers) {
            self.frame(frame_with_keys(vec![key_pressed(key)], mods));
        }

        fn ctrl(&mut self, c: char) {
            self.key(PhysicalKey::Char(c), CTRL);
        }

        fn type_str(&mut self, s: &str) {
            for c in s.chars() {
                self.frame(frame_with_keys(vec![key_pressed_text(PhysicalKey::Other(0), &c.to_string())], Modifiers::default()));
            }
        }

        fn mouse(&mut self, x: f32, press: bool, release: bool) {
            let pointer = PointerFrame {
                pos: Some((x, 20.0)),
                primary_just_pressed: press,
                primary_just_released: release,
                primary_pressed: !release,
                ..Default::default()
            };
            self.frame(FrameInput { pointer, ..Default::default() });
        }

        fn click(&mut self, x: f32) {
            self.mouse(x, true, true);
        }

        /// 描かれている文の左端の x (横に送ると小さくなる)。
        fn text_left(&self) -> f32 {
            self.scene.iter_glyphs().next().expect("文が描かれている").left
        }

        /// 選択して残っている文 (コピーして確かめる)。
        fn selected(&mut self) -> Option<String> {
            *self.clipboard.lock().unwrap() = None;
            self.ctrl('C');
            self.clipboard.lock().unwrap().clone()
        }
    }

    #[test]
    fn ctrl_z_and_ctrl_y_edit_the_field_not_the_document() {
        let mut f = Field::new("ab");
        f.type_str("cd ef");
        f.ctrl('Z');
        assert_eq!(f.text, "abcd ");
        f.ctrl('Z');
        assert_eq!(f.text, "ab");
        // 戻すものが尽きても、曲の元に戻すには落とさない。
        f.ctrl('Z');
        f.ctrl('Y');
        assert_eq!(f.text, "abcd ");
        f.key(PhysicalKey::Char('Z'), CTRL_SHIFT);
        assert_eq!(f.text, "abcd ef");
        assert!(f.leaked.is_empty(), "{:?}", f.leaked);
    }

    #[test]
    fn holding_ctrl_z_repeats() {
        let mut f = Field::new("");
        f.type_str("a b c");
        for repeat in [false, true, true] {
            let ev = KeyEvent { repeat, ..key_pressed(PhysicalKey::Char('Z')) };
            f.frame(frame_with_keys(vec![ev], CTRL));
        }
        assert_eq!(f.text, "");
    }

    #[test]
    fn undo_history_starts_empty_each_time_the_field_gets_focus() {
        let mut f = Field::new("ab");
        f.type_str("c");
        f.key(PhysicalKey::Escape, Modifiers::default());
        f.click(150.0);
        f.ctrl('Z');
        assert_eq!(f.selected(), None);
        f.type_str("X");
        assert_eq!(f.text, "abX", "確定しなかった編集も履歴も残らない");
    }

    #[test]
    fn ctrl_arrows_and_ctrl_deletes_work_word_by_word() {
        let mut f = Field::new("foo bar baz");
        f.key(PhysicalKey::ArrowLeft, CTRL);
        f.key(PhysicalKey::ArrowLeft, CTRL_SHIFT);
        assert_eq!(f.selected().as_deref(), Some("bar "));
        f.key(PhysicalKey::ArrowRight, CTRL);
        f.key(PhysicalKey::Backspace, CTRL);
        assert_eq!(f.text, "foo  baz");
        f.key(PhysicalKey::Home, Modifiers::default());
        f.key(PhysicalKey::Delete, CTRL);
        assert_eq!(f.text, "  baz");
        assert_eq!(f.leaked, [] as [&str; 0]);
    }

    /// 左の余白を押したままにしても、文が送られて選択が伸びたりしない。
    #[test]
    fn holding_in_the_padding_does_not_scroll_or_select() {
        let mut f = Field::new(&"abc ".repeat(40));
        f.mouse(13.0, true, false);
        for _ in 0..20 {
            f.mouse(13.0, false, false);
        }
        f.mouse(13.0, false, true);
        assert_eq!(f.selected(), None);
    }

    /// `undo_to_app_until_edited` の欄は、打つまでは Ctrl+Z をアプリへ渡し、打った後は自分で使う。
    #[test]
    fn untouched_field_can_hand_undo_to_the_app() {
        let mut f = Field::new("foo");
        f.style.undo_to_app_until_edited = true;
        f.frame(FrameInput::default());
        f.ctrl('Z');
        assert_eq!(f.leaked, ["undo"]);
        // アプリの undo で値が変わったら、打っていない欄はそれを見せる (選択は全体のまま)。
        f.initial = "bar".into();
        f.frame(FrameInput::default());
        assert_eq!(f.selected().as_deref(), Some("bar"));
        f.key(PhysicalKey::End, Modifiers::default());
        f.type_str("x");
        f.ctrl('Z');
        f.ctrl('Z');
        assert_eq!((f.text.as_str(), f.leaked.as_slice()), ("bar", ["undo"].as_slice()));
    }

    #[test]
    fn triple_click_selects_the_line_and_word_drag_grows_by_words() {
        let mut f = Field::new("foo bar baz");
        f.click(20.0);
        f.click(20.0);
        assert_eq!(f.selected().as_deref(), Some("foo"));
        f.click(20.0);
        assert_eq!(f.selected().as_deref(), Some("foo bar baz"));

        let mut f = Field::new("foo bar baz");
        let origin = f.rect.x + TextInputStyle::default().pad_x;
        let char_w = {
            let mut fonts = daw_ui_renderer::fonts::new_font_system();
            crate::text_metrics::TextMetrics::new().measure_advance(&mut fonts, "foo bar baz", 14.0) / 11.0
        };
        let at = |i: f32| origin + char_w * i;
        f.click(at(5.0));
        f.mouse(at(5.0), true, false);
        f.mouse(at(9.0), false, false);
        assert_eq!(f.selected().as_deref(), Some("bar baz"), "右へ引くと次の単語まで");
        f.mouse(at(1.0), false, false);
        assert_eq!(f.selected().as_deref(), Some("foo bar"), "左へ引いても始めの単語は残る");
    }

    #[test]
    fn dragging_past_the_edge_scrolls_until_the_end() {
        let long = "abcdefghij".repeat(10);
        let mut f = Field::new(&long);
        f.key(PhysicalKey::Home, Modifiers::default());
        let start = f.text_left();
        f.mouse(20.0, true, false);
        f.mouse(230.0, false, false);
        let first = f.text_left();
        assert!(first < start && start - first <= 18.0, "1 フレームに少しずつ送る: {start} → {first}");
        // マウスを止めたままでも、フレームが進めば端まで届く。
        for _ in 0..400 {
            f.mouse(230.0, false, false);
        }
        assert!(f.selected().is_some_and(|s| long.ends_with(&s) && s.len() > 90));
    }

    #[test]
    fn paste_keeps_one_line_and_the_old_insert_keys_work() {
        let mut f = Field::new("x");
        *f.clipboard.lock().unwrap() = Some("一行目\r\n二行目\t末\n".into());
        f.ctrl('V');
        assert_eq!(f.text, "x一行目二行目末");
        f.ctrl('Z');
        assert_eq!(f.text, "x", "貼り付けは 1 段で戻る");
        *f.clipboard.lock().unwrap() = Some("P".into());
        f.key(PhysicalKey::Insert, SHIFT);
        assert_eq!(f.text, "xP");
        f.ctrl('A');
        f.key(PhysicalKey::Delete, SHIFT);
        assert_eq!(f.text, "");
        assert_eq!(f.clipboard.lock().unwrap().as_deref(), Some("xP"));
    }

    #[test]
    fn unreadable_clipboard_leaves_the_selection_alone() {
        let mut f = Field::new("keep");
        f.ctrl('A');
        f.ctrl('V');
        assert_eq!(f.text, "keep");
        assert_eq!(f.selected().as_deref(), Some("keep"));
    }

    /// 割り当ての無い Ctrl+1 / Alt+1 は、OS が文字を付けて届けても打ち込みにしない。AltGr (Ctrl+Alt) は文字。
    #[test]
    fn command_modified_characters_are_not_typed() {
        let mut f = Field::new("");
        let key = || vec![key_pressed_text(PhysicalKey::Digit(1), "1")];
        f.frame(frame_with_keys(key(), CTRL));
        f.frame(frame_with_keys(key(), Modifiers { alt: true, ..Modifiers::default() }));
        assert_eq!(f.text, "");
        f.frame(frame_with_keys(key(), Modifiers { ctrl: true, alt: true, ..Modifiers::default() }));
        assert_eq!(f.text, "1");
    }

    #[test]
    fn ime_commit_undoes_as_one_step_and_restores_the_selection() {
        let mut f = Field::new("古い");
        f.ctrl('A');
        let ime = |ev| FrameInput { ime: vec![ev], ..FrameInput::default() };
        // 変換の終わりの合図 (空の preedit) だけでは、選択に触らない。
        f.frame(ime(ImeEvent::Preedit { text: String::new(), cursor: None }));
        assert_eq!(f.selected().as_deref(), Some("古い"));
        f.frame(ime(ImeEvent::Preedit { text: "あた".into(), cursor: None }));
        f.ctrl('Z');
        assert_eq!(f.text, "", "変換中は履歴を動かさない");
        f.frame(ime(ImeEvent::Commit("新しい".into())));
        assert_eq!(f.text, "新しい");
        f.ctrl('Z');
        assert_eq!(f.text, "古い");
        assert_eq!(f.selected().as_deref(), Some("古い"));
    }
}
