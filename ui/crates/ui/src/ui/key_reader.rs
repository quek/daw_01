//! 押したキーを誰が読むか。
//!
//! キーを配る shortcut 層 (`UiHost::frame` の頭) と、1 フレームに載せる量を決める [`crate::InputAccumulator`] が、
//! 「入力中のキーを欄に残すか、アプリへ出すか」と「鍵盤のキーを横取りするか」の答えを共有する。
//!
//! `ui.rs` からの切り出し (不変条件 9 のサイズ budget)。

use daw_ui_platform::{KeyEvent, Modifiers, PhysicalKey};

use super::UiHost;
use crate::popup::PopupOpenState;
use crate::widgets::text_input::{is_paste, splits_line};

/// 押したキーを読む所の、読み方。続けて押したキーを 1 フレームにいくつ載せられるかが決まる。
///
/// まとめて読める所のキーを 1 つずつに分けると、描画が重いとき、離した後もキーが効き続ける (入力欄では、押しっぱなしの
/// 繰り返しを IME が「離す + 押す」で作り、`repeat` の印が無い)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeyReader {
    /// 届いた順に全部読む所 (入力欄の中の編集 / 仮想鍵盤)。読む相手の無いキーも同じ。
    InOrder,
    /// 同じキーの続きを回数で読む所 (矢印での移動 / undo / 入力欄から出る Tab と矢印)。
    Counted,
    /// 前のキーの結果を見てから、1 つずつ読む所 (ほかの shortcut / 入力欄の確定と取り消し)。
    Single,
}

impl<M: ?Sized + 'static> UiHost<M> {
    /// 次のフレームで `ev` の押下を読む所。
    pub(crate) fn key_reader(&self, ev: &KeyEvent, modifiers: Modifiers) -> KeyReader {
        if !self.grab_blocked() && self.key_grab.takes_press(ev.physical_key, modifiers) {
            return KeyReader::InOrder;
        }
        match self.shortcut_map.matches(ev, modifiers) {
            Some(name) if !self.stays_in_field(name, ev, modifiers) => {
                let counted = self.shortcut_map.allows_repeat(name) || is_undo(name);
                if counted { KeyReader::Counted } else { KeyReader::Single }
            }
            // 複数行の文の 1 行なら、行をつなぐ / 足すキーの後は、次に開く欄へ届く。
            name if self.last_typing_focus && self.last_typing_line.is_some() => match ev.physical_key {
                PhysicalKey::Backspace => if self.joins_line(ev) { KeyReader::Single } else { KeyReader::Counted },
                _ if is_paste(ev, modifiers, name) => KeyReader::Single,
                key => in_field(key),
            },
            _ if self.last_typing_focus => in_field(ev.physical_key),
            _ => KeyReader::InOrder,
        }
    }

    /// 次のフレームで `ev` が、行の頭の Backspace として前の行につなぐか (続きのキーは、つないだ先の欄が読む)。
    pub(crate) fn joins_line(&self, ev: &KeyEvent) -> bool {
        self.last_typing_focus && self.last_typing_line == Some(true) && ev.physical_key == PhysicalKey::Backspace && !ev.repeat
    }

    /// 複数行の文の 1 行を打っていて、`key` が行をつなぐ・分けることのあるキーか。押しっぱなしで行を越えさせない。
    pub(crate) fn joins_or_splits_lines(&self, key: PhysicalKey, modifiers: Modifiers) -> bool {
        self.last_typing_focus
            && self.last_typing_line.is_some()
            && match key {
                PhysicalKey::Backspace => true,
                PhysicalKey::Enter | PhysicalKey::NumpadEnter => splits_line(modifiers),
                _ => false,
            }
    }

    /// 鍵盤のキーの横取り ([`crate::key_grab`]) を止めるか (入力中 / 真のモーダル中)。
    pub(super) fn grab_blocked(&self) -> bool {
        self.last_typing_focus || self.dialog_open()
    }

    /// 真のモーダルが開いているか (背景のキーボードを止める)。
    pub(super) fn dialog_open(&self) -> bool {
        self.open_popups.values().any(PopupOpenState::is_dialog)
    }

    /// 入力中に当たった shortcut `name` を、アプリへ出さず欄に残すか。typing-only と宣言されたものと、command 修飾
    /// (Ctrl / Alt / Logo) の無い文字キー (英数字 / Space。Shift だけ付きも含む) は、欄の中の編集と文字になる
    /// (daw_01 #056)。Ctrl+S や F1〜F24 / Escape は、打っている間もアプリに効く。打つ前の欄は、undo / redo をアプリへ
    /// 譲っていることがある ([`super::Ui::pass_undo_to_app`])。
    pub(super) fn stays_in_field(&self, name: &str, ev: &KeyEvent, modifiers: Modifiers) -> bool {
        let bare_char_key = matches!(ev.physical_key, PhysicalKey::Char(_) | PhysicalKey::Digit(_) | PhysicalKey::Space)
            && !modifiers.ctrl
            && !modifiers.alt
            && !modifiers.logo;
        self.last_typing_focus
            && !(self.last_undo_to_app && is_undo(name))
            && (bare_char_key || self.shortcut_map.is_typing_only(name))
    }
}

fn is_undo(name: &str) -> bool {
    matches!(name, "undo" | "redo")
}

/// 入力欄に届いたキーを読む所。Enter / Esc / Tab / 矢印は、欄の外 (確定の次に開く欄 / 候補 / 隣の項目) に効くことがある。
fn in_field(key: PhysicalKey) -> KeyReader {
    use PhysicalKey as K;
    match key {
        K::Enter | K::NumpadEnter | K::Escape => KeyReader::Single,
        K::Tab | K::ArrowUp | K::ArrowDown | K::ArrowLeft | K::ArrowRight => KeyReader::Counted,
        _ => KeyReader::InOrder,
    }
}
