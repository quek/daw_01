//! 縦横比を保って中央に収める計算。画像の取り込み・動画のコマ・プレビューと書き出しの画面の箱が、全部ここを使う。

/// `src` の縦横比のまま `dst` に収めた箱。`(x, y, w, h)` は `dst` を 1 とした割合で、`w` も `h` も 1 を超えない
/// (`1.0 - w` で挟む側が頼る)。どれかの寸法が 0 以下なら全面。
#[must_use]
pub fn aspect_fit_norm(dst: (f32, f32), src: (f32, f32)) -> (f32, f32, f32, f32) {
    if dst.0 <= 0.0 || dst.1 <= 0.0 || src.0 <= 0.0 || src.1 <= 0.0 {
        return (0.0, 0.0, 1.0, 1.0);
    }
    let (dst_aspect, src_aspect) = (dst.0 / dst.1, src.0 / src.1);
    if src_aspect >= dst_aspect {
        // 横長: 上下に余り。
        let h = dst_aspect / src_aspect;
        (0.0, (1.0 - h) * 0.5, 1.0, h)
    } else {
        // 縦長: 左右に余り。
        let w = src_aspect / dst_aspect;
        ((1.0 - w) * 0.5, 0.0, w, 1.0)
    }
}

/// [`aspect_fit_norm`] を `dst` と同じ px で。
#[must_use]
pub fn aspect_fit_rect(dst: (f32, f32), src: (f32, f32)) -> (f32, f32, f32, f32) {
    let (dw, dh) = (dst.0.max(0.0), dst.1.max(0.0));
    let (x, y, w, h) = aspect_fit_norm(dst, src);
    (x * dw, y * dh, w * dw, h * dh)
}

/// 画像を画面 (`Song.video_resolution`) に収めた既定の置き場所 (割合)。
#[must_use]
pub(crate) fn image_box(screen: (u32, u32), image: (u32, u32)) -> (f32, f32, f32, f32) {
    aspect_fit_norm((screen.0 as f32, screen.1 as f32), (image.0 as f32, image.1 as f32))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(got: (f32, f32, f32, f32), want: (f32, f32, f32, f32)) {
        let d = [got.0 - want.0, got.1 - want.1, got.2 - want.2, got.3 - want.3];
        assert!(d.iter().all(|d| d.abs() < 1e-3), "{got:?} != {want:?}");
    }

    #[test]
    fn 縦横比を保って中央に収める() {
        // 横長は上下に、縦長は左右に余りが出る。同じ比なら全面。
        close(aspect_fit_norm((640.0, 480.0), (1920.0, 1080.0)), (0.0, 0.125, 1.0, 0.75));
        close(aspect_fit_norm((640.0, 480.0), (1080.0, 1920.0)), (0.289_06, 0.0, 0.421_88, 1.0));
        close(aspect_fit_norm((1920.0, 1080.0), (1280.0, 720.0)), (0.0, 0.0, 1.0, 1.0));
        close(aspect_fit_rect((640.0, 480.0), (1920.0, 1080.0)), (0.0, 60.0, 640.0, 360.0));
        close(aspect_fit_rect((640.0, 480.0), (1080.0, 1920.0)), (185.0, 0.0, 270.0, 480.0));
    }

    #[test]
    fn 寸法が_0_なら全面にする() {
        assert_eq!(image_box((0, 1080), (500, 500)), (0.0, 0.0, 1.0, 1.0));
        assert_eq!(image_box((1920, 1080), (0, 500)), (0.0, 0.0, 1.0, 1.0));
        assert_eq!(aspect_fit_rect((640.0, 480.0), (0.0, 0.0)), (0.0, 0.0, 640.0, 480.0));
    }
}
