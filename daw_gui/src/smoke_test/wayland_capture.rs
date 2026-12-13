//! Wayland で preview 窓を撮る (`--smoke-test`、`DAW01_WINDOW_BACKEND=wayland`)。
//!
//! Wayland の client は他の窓の中身を読めない。窓の特定は `ext_foreign_toplevel_list_v1` (title と、窓を指す
//! 安定した identifier)、撮影は **compositor の撮影 protocol を使う外部の `grim -T <identifier>`** に頼む
//! (自窓の GPU の中身ではなく、合成された結果を撮る = X11 の `GetImage` と同じ「見える結果」の検査)。
//! 自分のプロセスの窓だけを撮るため、title が一致する窓が複数あれば失敗にする (ユーザーの別の daw_gui を撮らない)。

use std::process::{Command, Stdio};

use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_registry::WlRegistry;
use wayland_client::{Connection, Dispatch, QueueHandle, event_created_child};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::ext_foreign_toplevel_handle_v1::{
    self, ExtForeignToplevelHandleV1,
};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::ext_foreign_toplevel_list_v1::{
    self, ExtForeignToplevelListV1,
};

use super::CapturedFrame;

#[derive(Default)]
struct Toplevels {
    /// (handle の id, title, identifier)。
    seen: Vec<(u32, String, String)>,
}

impl Toplevels {
    fn entry(&mut self, id: u32) -> &mut (u32, String, String) {
        if let Some(i) = self.seen.iter().position(|t| t.0 == id) {
            return &mut self.seen[i];
        }
        self.seen.push((id, String::new(), String::new()));
        self.seen.last_mut().expect("just pushed")
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for Toplevels {
    fn event(_: &mut Self, _: &WlRegistry, _: wayland_client::protocol::wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ExtForeignToplevelListV1, ()> for Toplevels {
    fn event(_: &mut Self, _: &ExtForeignToplevelListV1, _: ext_foreign_toplevel_list_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    event_created_child!(Toplevels, ExtForeignToplevelListV1, [
        ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ExtForeignToplevelHandleV1, ()> for Toplevels {
    fn event(
        state: &mut Self,
        handle: &ExtForeignToplevelHandleV1,
        event: ext_foreign_toplevel_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use wayland_client::Proxy as _;
        let id = handle.id().protocol_id();
        match event {
            ext_foreign_toplevel_handle_v1::Event::Title { title } => state.entry(id).1 = title,
            ext_foreign_toplevel_handle_v1::Event::Identifier { identifier } => state.entry(id).2 = identifier,
            _ => {}
        }
    }
}

/// title が `title` の窓の identifier。
pub fn find(title: &str) -> Result<String, String> {
    let conn = Connection::connect_to_env().map_err(|e| format!("Wayland connect: {e}"))?;
    let (globals, mut queue) = registry_queue_init::<Toplevels>(&conn).map_err(|e| format!("registry: {e}"))?;
    let qh = queue.handle();
    let _list: ExtForeignToplevelListV1 = globals
        .bind(&qh, 1..=1, ())
        .map_err(|e| format!("ext_foreign_toplevel_list_v1 が無い (この compositor では撮れない): {e}"))?;
    let mut state = Toplevels::default();
    // list の toplevel → 各 handle の title / identifier、の 2 往復。
    for _ in 0..2 {
        queue.roundtrip(&mut state).map_err(|e| format!("roundtrip: {e}"))?;
    }
    let mut hits = state.seen.iter().filter(|t| t.1 == title);
    match (hits.next(), hits.next()) {
        (Some(t), None) if !t.2.is_empty() => Ok(t.2.clone()),
        (Some(_), Some(_)) => Err(format!("title {title:?} の窓が複数ある (別の daw_gui が居る?)")),
        _ => Err(format!("preview window not found (looked for title {title:?})")),
    }
}

/// `grim -T` で撮り、PPM (P6) を BGRA にする。
pub fn capture(identifier: &str) -> Result<CapturedFrame, String> {
    let out = Command::new("grim")
        .args(["-T", identifier, "-t", "ppm", "-"])
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("grim を起動できない: {e}"))?;
    if !out.status.success() {
        return Err(format!("grim が失敗: {}", String::from_utf8_lossy(&out.stderr)));
    }
    parse_ppm(&out.stdout)
}

fn parse_ppm(data: &[u8]) -> Result<CapturedFrame, String> {
    // "P6\n<w> <h>\n255\n" + RGB。header の token を空白で 4 つ読む。
    let mut pos = 0;
    let mut token = || -> Result<&[u8], String> {
        while data.get(pos).is_some_and(u8::is_ascii_whitespace) {
            pos += 1;
        }
        let start = pos;
        while data.get(pos).is_some_and(|b| !b.is_ascii_whitespace()) {
            pos += 1;
        }
        (start < pos).then(|| &data[start..pos]).ok_or_else(|| "PPM の header が途切れている".to_owned())
    };
    let magic = token()?;
    let num = |t: &[u8]| std::str::from_utf8(t).ok().and_then(|s| s.parse::<usize>().ok()).ok_or("PPM の数値".to_owned());
    let (w, h, max) = (num(token()?)?, num(token()?)?, num(token()?)?);
    if magic != b"P6" || max != 255 {
        return Err(format!("PPM の形式が想定外 ({:?}, max {max})", String::from_utf8_lossy(magic)));
    }
    let body = data.get(pos + 1..).ok_or("PPM の本体が無い")?;
    if w == 0 || h == 0 || body.len() < w * h * 3 {
        return Err(format!("PPM が小さい: {w}x{h}, {} bytes", body.len()));
    }
    let mut bgra = Vec::with_capacity(w * h * 4);
    for &[r, g, b] in body[..w * h * 3].as_chunks::<3>().0 {
        bgra.extend_from_slice(&[b, g, r, 255]);
    }
    Ok(CapturedFrame { width: w as i32, height: h as i32, bgra })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ppm_is_converted_to_bgra() {
        let mut ppm = b"P6\n2 1\n255\n".to_vec();
        ppm.extend_from_slice(&[1, 2, 3, 4, 5, 6]);
        let f = parse_ppm(&ppm).unwrap();
        assert_eq!((f.width, f.height), (2, 1));
        assert_eq!(f.bgra, [3, 2, 1, 255, 6, 5, 4, 255]);
    }

    #[test]
    fn truncated_ppm_is_an_error() {
        assert!(parse_ppm(b"P6\n4 4\n255\nabc").is_err());
        assert!(parse_ppm(b"P5\n1 1\n255\nx").is_err());
    }
}
