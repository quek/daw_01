//! 他のプロセスの絵を貼って操作させる利用者 (ホスト) が、widget を通さずに使う口。

use super::{Ui, UiHost};
use crate::input::PointerFrame;

impl<M: ?Sized + 'static> UiHost<M> {
    /// クリップボードへ文字列を書く。
    pub fn set_clipboard_text(&mut self, text: String) {
        if let Some(c) = self.clipboard.as_mut() {
            c.set_text(text);
        }
    }
}

impl<M: ?Sized + 'static> Ui<'_, M> {
    /// いま focus を持つ widget。
    #[must_use]
    pub fn focused_widget(&self) -> Option<crate::WidgetId> {
        self.pending_focus
    }

    /// 遮るもの (窓 / popup / モーダル) を考えない、このフレームの pointer。押している間の追跡と、「どこか他の所が
    /// 押された」の判定にだけ使う (hover / click は [`Self::pointer`])。
    #[must_use]
    pub fn raw_pointer(&self) -> PointerFrame {
        self.pointer_raw
    }
}
