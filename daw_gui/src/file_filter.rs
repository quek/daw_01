//! 「開く」ダイアログの拡張子フィルタ。
//!
//! ファイルダイアログ (xdg-desktop-portal / zenity = GTK の `GtkFileFilter`) は、フィルタの pattern を
//! **大文字小文字を区別して** 照合する。rfd は拡張子 `mov` を `*.mov` として渡すので、そのままだと `a.MOV`
//! (カメラやスマホが付ける大文字の拡張子) が一覧に出ない (2026-12-12 に実機で発覚。GTK 4.24 の `gtk_filter_match` で
//! `*.mov` が `a.MOV` に当たらず、`*.[mM][oO][vV]` は当たることを確認)。
//!
//! 「開く」ダイアログにフィルタを足すときは `rfd::FileDialog::add_filter` を直接呼ばず、[`open_filter`] を通す。
//! 保存のダイアログは対象外 (一覧を絞る用途ではなく、pattern を文字クラスにする理由が無い)。

/// `dialog` に「開く」用のフィルタを足す。`extensions` = 小文字の拡張子 (`.` なし)。
pub fn open_filter(dialog: rfd::FileDialog, name: &str, extensions: &[&str]) -> rfd::FileDialog {
    let patterns: Vec<String> = extensions.iter().map(|ext| any_case(ext)).collect();
    dialog.add_filter(name, &patterns)
}

/// 拡張子を、英字ごとに大文字小文字の両方に当たる glob にする (`mov` → `[mM][oO][vV]`、`mp4` → `[mM][pP]4`)。
/// rfd はこれに `*.` を付けて渡す。
fn any_case(ext: &str) -> String {
    let mut pattern = String::with_capacity(ext.len() * 4);
    for c in ext.chars() {
        if c.is_ascii_alphabetic() {
            pattern.extend(['[', c.to_ascii_lowercase(), c.to_ascii_uppercase(), ']']);
        } else {
            pattern.push(c);
        }
    }
    pattern
}
