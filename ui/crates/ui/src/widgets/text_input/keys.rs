//! 入力欄のキー / IME 入力を編集モデル ([`crate::text_edit::TextEditor`]) へ流す。
//!
//! shortcut layer は、入力中 (`Ui::set_typing_focus`) は typing-only の shortcut を消費せず欄に残す。欄は残ったキーを
//! [`Command`] に読み替えて、他のキーと **届いた順に** 処理する。

use daw_ui_platform::{ElementState, KeyEvent, Modifiers, PhysicalKey};

use super::TextInputState;
use crate::id::WidgetId;
use crate::input::ImeEvent;
use crate::text_edit::EditKind;
use crate::ui::Ui;

/// キーの割り当てを持つ編集操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Command {
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    SelectAll,
}

impl Command {
    /// `shortcut` = このキーに割り当たっている shortcut の名前。割り当ての無い昔からのキー (Shift+Insert 等) も読む。
    fn of(key: &KeyEvent, mods: Modifiers, shortcut: Option<&str>) -> Option<Self> {
        match shortcut {
            Some("undo") => return Some(Self::Undo),
            Some("redo") => return Some(Self::Redo),
            Some("cut") => return Some(Self::Cut),
            Some("copy") => return Some(Self::Copy),
            Some("paste") => return Some(Self::Paste),
            Some("select_all") => return Some(Self::SelectAll),
            _ => {}
        }
        match (key.physical_key, mods.ctrl, mods.shift, mods.alt || mods.logo) {
            (PhysicalKey::Insert, false, true, false) => Some(Self::Paste),
            (PhysicalKey::Insert, true, false, false) => Some(Self::Copy),
            (PhysicalKey::Delete, false, true, false) => Some(Self::Cut),
            _ => None,
        }
    }
}

/// 1 フレームのキー / IME 入力の結果。意味は [`super::TextInputResponse`] の同名の field。
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Default)]
pub(super) struct KeyOutcome {
    /// 文が変わったか。
    pub(super) changed: bool,
    pub(super) committed: bool,
    pub(super) escaped: bool,
    pub(super) nav_up: bool,
    pub(super) nav_down: bool,
    pub(super) typed: bool,
}

/// 「打った」([`super::TextInputResponse::typed`]) に数えるキー入力か。キーの解放と修飾キー単独 (文字を持たない
/// `Other`) は数えない — 打ち終えてマウスへ手を移した後の解放や、Ctrl+click のための Ctrl で
/// カーソルを隠さないため。
fn is_typing_press(k: &KeyEvent) -> bool {
    k.state == ElementState::Pressed && (k.text.is_some() || !matches!(k.physical_key, PhysicalKey::Other(_)))
}

/// 1 行の欄に入れられる形にする: 改行・タブなどの制御文字を捨てる。空白に置き換えないのは、歌詞の欄が 1 文字を
/// 1 ノートに割り当てる (空白が 1 ノートを取り、後ろの歌詞がずれる) から。
fn single_line(pasted: &str) -> String {
    pasted.chars().filter(|c| !c.is_control()).collect()
}

impl<M: ?Sized + 'static> Ui<'_, M> {
    /// focus 中の欄に届いたキー / IME 入力を処理する。
    pub(super) fn text_input_keys(&mut self, wid: WidgetId) -> KeyOutcome {
        let ime = self.take_ime_events_if_focused(wid);
        let keys = self.take_keyboard_events_if_focused(wid);
        if ime.is_empty() && keys.is_empty() {
            // guard は「次に割れて届く 1 フレーム」限定。無入力フレームで必ず落とす — 落とさないと、Enter を伴わない
            // IME 確定 (候補のクリック / 自動確定) の後、何秒後でも最初の Enter / Esc が 1 回無視される。
            self.widget_state::<TextInputState>(wid).composing_last_frame = false;
            return KeyOutcome::default();
        }
        let mods = self.pointer.modifiers;
        let mut out = KeyOutcome { typed: !ime.is_empty() || keys.iter().any(is_typing_press), ..KeyOutcome::default() };
        let keys: Vec<(KeyEvent, Option<Command>)> = keys
            .into_iter()
            .filter(|k| k.state == ElementState::Pressed)
            .map(|k| {
                let command = Command::of(&k, mods, self.shortcut_map.matches(&k, mods));
                (k, command)
            })
            .collect();
        // OS の clipboard は貼り付けるときだけ読む (他プロセスへの問い合わせなので安くない)。
        let mut clipboard = if keys.iter().any(|(_, c)| *c == Some(Command::Paste)) { self.read_clipboard_text() } else { None };
        let mut copied = None;

        let state: &mut TextInputState = self.widget_state(wid);
        let ime_activity = !ime.is_empty();
        let composing = !state.preedit.is_empty() || ime_activity || state.composing_last_frame;
        let mut composition_key = false;
        out.changed |= state.apply_ime(ime);
        for (key, command) in keys {
            if let Some(command) = command {
                if let Some(text) = state.apply_command(command, clipboard.as_deref(), &mut out) {
                    // 同じフレームの「コピー → 貼り付け」は、いまコピーした文を貼る。
                    clipboard = Some(text.clone());
                    copied = Some(text);
                }
                continue;
            }
            match key.physical_key {
                // daw_01 #067: 変換の確定 / 取り消しの Enter / Esc は IME のもの。欄の確定 / 取り消しにしない。
                PhysicalKey::Enter | PhysicalKey::NumpadEnter => {
                    composition_key = true;
                    // 長押しのリピートも確定にしない (確定で出た確認を、見る前に通してしまう)。
                    out.committed |= !composing && !key.repeat;
                }
                PhysicalKey::Escape => {
                    composition_key = true;
                    out.escaped |= !composing;
                }
                _ => state.apply_key(&key, mods, &mut out),
            }
        }
        // 変換の活動があり、その確定 / 取り消しのキーがこのフレームに来ていないときだけ、次フレームに割れて届くのを待つ。
        state.composing_last_frame = ime_activity && !composition_key;
        if let Some(text) = copied {
            self.set_clipboard_text(text);
        }
        out
    }
}

impl TextInputState {
    /// IME の入力を反映する。文が変わったら `true`。
    fn apply_ime(&mut self, events: Vec<ImeEvent>) -> bool {
        let mut changed = false;
        let mut composed = !self.preedit.is_empty();
        for ev in events {
            match ev {
                ImeEvent::Preedit { text, .. } => {
                    // 変換を始めたら選択を消す (空の preedit は変換の終わりの合図で、選択には触らない)。
                    if self.preedit.is_empty() && !text.is_empty() {
                        changed |= self.editor.insert("", EditKind::Compose);
                    }
                    composed |= !text.is_empty();
                    self.preedit = text;
                }
                ImeEvent::Commit(text) => {
                    self.preedit.clear();
                    // 変換を経ない確定 (漢字直接入力など) は、1 文字ずつの打ち込みと同じ。
                    let kind = if composed { EditKind::Compose } else { EditKind::Type };
                    changed |= self.editor.insert(&text, kind);
                }
                // M15: OS text store (TSF) 由来の任意 range 置換 (まぜ書き変換結果 / 再変換)。
                ImeEvent::ReplaceRange { start_byte, end_byte, text, new_cursor } => {
                    self.preedit.clear();
                    let (lo, hi) = (start_byte.min(end_byte), start_byte.max(end_byte));
                    changed |= self.editor.replace(lo, hi, &text, EditKind::Other);
                    self.editor.move_to(new_cursor, false);
                }
                // M15: OS text store (TSF) 由来の選択の変更 (文は変わらない)。
                ImeEvent::SetSelection { anchor_byte, cursor_byte } => {
                    self.preedit.clear();
                    self.editor.select(anchor_byte, cursor_byte);
                }
            }
        }
        changed
    }

    /// 編集操作を実行する。clipboard に書く文があれば返す。
    fn apply_command(&mut self, command: Command, clipboard: Option<&str>, out: &mut KeyOutcome) -> Option<String> {
        let ed = &mut self.editor;
        // 変換中の文字はカーソルの所に浮いているので、下の文を履歴で動かさない。
        let composing = !self.preedit.is_empty();
        match command {
            Command::Undo => out.changed |= !composing && ed.undo(),
            Command::Redo => out.changed |= !composing && ed.redo(),
            Command::SelectAll => ed.select_all(),
            Command::Copy => return ed.selected_text().map(str::to_string),
            Command::Cut => {
                let cut = ed.selected_text()?.to_string();
                out.changed |= ed.insert("", EditKind::Other);
                return Some(cut);
            }
            Command::Paste => {
                // 読めない / 空の clipboard では何もしない (選択を消さない)。
                let text = single_line(clipboard?);
                if !text.is_empty() {
                    out.changed |= ed.insert(&text, EditKind::Other);
                }
            }
        }
        None
    }

    fn apply_key(&mut self, key: &KeyEvent, mods: Modifiers, out: &mut KeyOutcome) {
        let ed = &mut self.editor;
        match key.physical_key {
            PhysicalKey::Backspace => out.changed |= ed.erase(false, mods.ctrl),
            PhysicalKey::Delete => out.changed |= ed.erase(true, mods.ctrl),
            PhysicalKey::ArrowLeft => ed.step(false, mods.ctrl, mods.shift),
            PhysicalKey::ArrowRight => ed.step(true, mods.ctrl, mods.shift),
            PhysicalKey::Home => ed.move_to(0, mods.shift),
            PhysicalKey::End => ed.move_to(ed.text().len(), mods.shift),
            PhysicalKey::ArrowUp => out.nav_up = true,
            PhysicalKey::ArrowDown => out.nav_down = true,
            _ => {
                // 割り当ての無い Ctrl+1 / Alt+x でも OS は文字を付けて届けることがある。文字として入れない
                // (Ctrl+Alt は AltGr なので文字)。
                if mods.logo || mods.ctrl != mods.alt {
                    return;
                }
                let typed: String = key.text.iter().flat_map(|t| t.chars()).filter(|c| !c.is_control()).collect();
                if !typed.is_empty() {
                    out.changed |= ed.insert(&typed, EditKind::Type);
                }
            }
        }
    }
}
