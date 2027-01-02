//! 試聴欄の絵を GPU に載せる。載せるのは 1 枚だけで、選び直したら前のを捨てる。

use crate::app::AppData;
use crate::browser_preview::Reel;
use crate::export_layers::ExportCanvas;
use crate::state::browser::PictureTexture;

/// いま見せる絵と、載せてある絵を合わせる (フレームを組む前に呼ぶ)。
pub(crate) fn sync(app: &mut AppData, canvas: &mut impl ExportCanvas) {
    let b = &mut app.ui_ephemeral.browser;
    let wanted = b.preview.as_ref().and_then(|p| Some((p.request, p.picture.as_ref()?)));
    if b.picture_texture.map(|t| t.request) != wanted.map(|(request, _)| request) {
        if let Some(old) = b.picture_texture.take() {
            canvas.destroy_texture(old.handle);
        }
        b.picture_texture = wanted.map(|(request, p)| load(canvas, request, (p.w, p.h), &p.bgra));
    }
    // 流している動画の、次の絵。
    let Some(frame) = b.reel.as_ref().and_then(Reel::take) else { return };
    let Some(shown) = b.picture_texture else { return };
    let size = (frame.width, frame.height);
    if shown.size == size {
        canvas.upload_texture_bgra(shown.handle, &frame.bgra);
    } else {
        canvas.destroy_texture(shown.handle);
        b.picture_texture = Some(load(canvas, shown.request, size, &frame.bgra));
    }
}

fn load(canvas: &mut impl ExportCanvas, request: u64, size: (u32, u32), bgra: &[u8]) -> PictureTexture {
    let handle = canvas.create_texture_bgra(size.0, size.1);
    canvas.upload_texture_bgra(handle, bgra);
    PictureTexture { request, handle, size }
}

/// [`sync`] の、窓の無い描画から使う口。
pub fn sync_offscreen(app: &mut AppData, renderer: &mut daw_ui_renderer::OffscreenRenderer) {
    sync(app, renderer);
}
