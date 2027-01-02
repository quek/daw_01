//! 試聴欄の絵を GPU に載せる。載せるのは 1 枚だけで、選び直したら前のを捨てる。

use crate::app::AppData;
use crate::export_layers::ExportCanvas;

/// いま見せる絵と、載せてある絵を合わせる (フレームを組む前に呼ぶ)。
pub(crate) fn sync(app: &mut AppData, canvas: &mut impl ExportCanvas) {
    let b = &mut app.ui_ephemeral.browser;
    let wanted = b.preview.as_ref().and_then(|p| Some((p.request, p.picture.as_ref()?)));
    if b.picture_texture.map(|(request, _)| request) == wanted.map(|(request, _)| request) {
        return;
    }
    if let Some((_, old)) = b.picture_texture.take() {
        canvas.destroy_texture(old);
    }
    if let Some((request, picture)) = wanted {
        let handle = canvas.create_texture_bgra(picture.w, picture.h);
        canvas.upload_texture_bgra(handle, &picture.bgra);
        b.picture_texture = Some((request, handle));
    }
}

/// [`sync`] の、窓の無い描画から使う口。
pub fn sync_offscreen(app: &mut AppData, renderer: &mut daw_ui_renderer::OffscreenRenderer) {
    sync(app, renderer);
}
