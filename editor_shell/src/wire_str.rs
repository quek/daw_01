//! X / IPC / socket から来て Wayland の request に渡る文字列の正規化 (§3.2 の 8)。
//!
//! wayland-client は文字列を `CString::new(..).unwrap()` で送るので NUL で panic し、長すぎる message は
//! libwayland の buffer の上限 (4096 byte) で接続を壊す。必ずここを通す。

/// title / app_id の上限 (byte)。winit も title を 1024 byte で切る。
pub const TITLE_MAX: usize = 1024;
/// mime / atom 名の上限 (byte)。
pub const NAME_MAX: usize = 255;

/// NUL を除き、不正な UTF-8 を置き換え、UTF-8 の境界で `max` byte 以内に切る。
pub fn wire_str(raw: impl AsRef<[u8]>, max: usize) -> String {
    let lossy = String::from_utf8_lossy(raw.as_ref());
    let mut out = String::with_capacity(lossy.len().min(max));
    for c in lossy.chars().filter(|&c| c != '\0') {
        if out.len() + c.len_utf8() > max {
            break;
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_nul_and_cuts_on_char_boundary() {
        assert_eq!(wire_str(b"a\0b", 10), "ab");
        // "あ" は 3 byte。4 byte に収まるのは 1 文字だけ。
        assert_eq!(wire_str("ああ".as_bytes(), 4), "あ");
        assert_eq!(wire_str(vec![b'x'; 8192], TITLE_MAX).len(), TITLE_MAX);
        assert_eq!(wire_str([0xff, b'a'], 10), "\u{fffd}a");
    }
}
