//! inline 改名の入力欄 (トラック / セクション / クリップ / Parallel・chain / 列見出しで共通の 1 本)。
//! 状態と確定の中身は `handler/rename.rs`。

use daw_ui_core::{Edit, Ui};
use daw_ui_renderer::Rect;

use crate::app::{AppData, AppEvent};
use crate::state::{RenameSurface, RenameTarget};
use crate::view::inline_field::{self, InlineField};

/// `target` を `surface` の面で編集中なら `rect` に入力欄を重ねる (初回 show で focus + 全選択)。描いたら `true`。
///
/// Enter でも外の click (focus を失った = `blurred`) でも確定する。外の press が入力欄に届かなくても (先に描いた部品が
/// 取った / スクロールの外を押した)、focus を失った次のフレームに blurred が立つ。Esc は blurred に乗らず、root の
/// escape handler が取り消す (`ProjectState::cancel_inline_renames`)。
pub(crate) fn draw(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    target: RenameTarget,
    surface: RenameSurface,
    rect: Rect,
) -> bool {
    let Some(text) = app.cur.peph.renaming(target, surface) else {
        return false;
    };
    let resp = inline_field::draw(ui, InlineField::Rename, rect, |ui| {
        ui.text_input_at_focused(("inline_rename", app.pk(), target, surface), rect, text, &ui.text_input_style(), |text| {
            Edit::mutate(move |app: &mut AppData| app.handle_event(AppEvent::RenameTextChanged { target, text }))
        })
    });
    if resp.committed || resp.blurred {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| app.handle_event(AppEvent::CommitRename(target))));
    }
    true
}
