//! どの窓の backend で動くか (docs/plan_wayland_native.md §9)。
//!
//! Linux の既定は **Wayland** (決定 8)。`DAW01_WINDOW_BACKEND=x11` のときだけ X11 に戻せる (X11 の経路を撤去するとき
//! この env ごと消える)。Windows は winit の既定。

use winit::window::WindowAttributes;

/// アプリの識別子 (Wayland の `app_id`)。desktop file の名前と、compositor の window rule の宛先。
pub const APP_ID: &str = "io.github.quek.daw_01";

/// env の名前。
pub const ENV: &str = "DAW01_WINDOW_BACKEND";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayBackend {
    /// Windows、または Linux の X11。
    Default,
    /// Linux の winit Wayland backend (opt-in)。
    Wayland,
}

/// 窓を作らない起動 (`--script` の headless) か。そのときは compositor に繋がず、プラグインのエディタ用の入れ子 compositor も起こさない。
static HEADLESS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 窓を作らない起動であることを宣言する (`main` が引数を読んだ直後に 1 度)。
pub fn mark_headless() {
    HEADLESS.store(true, std::sync::atomic::Ordering::Relaxed);
}

impl DisplayBackend {
    /// 起動時に 1 度だけ決まる。Linux は `DAW01_WINDOW_BACKEND=x11` 以外 (未設定を含む) が Wayland、それ以外の OS は既定。
    #[must_use]
    pub fn selected() -> Self {
        if HEADLESS.load(std::sync::atomic::Ordering::Relaxed) {
            return Self::Default;
        }
        Self::from_env(std::env::var_os(ENV).as_deref())
    }

    fn from_env(v: Option<&std::ffi::OsStr>) -> Self {
        #[cfg(target_os = "linux")]
        if !v.is_some_and(|v| v == "x11") {
            return Self::Wayland;
        }
        let _ = v;
        Self::Default
    }

    #[must_use]
    pub fn is_wayland(self) -> bool {
        self == Self::Wayland
    }
}

/// `app_id` を窓へ付ける (Wayland のときだけ。X11 / Windows は何も変えない)。Windows の owner の
/// ように別の platform 属性を足す窓は、これを先に通してから足す (`with_platform_attributes` は上書き)。
#[must_use]
pub fn with_app_id(attrs: WindowAttributes, backend: DisplayBackend) -> WindowAttributes {
    #[cfg(target_os = "linux")]
    if backend.is_wayland() {
        use winit::platform::wayland::WindowAttributesWayland;
        return attrs.with_platform_attributes(Box::new(
            WindowAttributesWayland::default().with_name(APP_ID, "daw_gui"),
        ));
    }
    let _ = backend;
    attrs
}

/// 起動時の検査の結果 (docs/plan_wayland_native.md §9.1)。
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Capabilities {
    /// 足りなくて **起動できない** もの。
    pub fatal: Vec<String>,
    /// 足りないが起動はできるもの (何が使えなくなるかの文)。
    pub degraded: Vec<String>,
}

/// compositor が出している global (interface 名, version) から、足りないものを判定する。
#[must_use]
pub fn evaluate(globals: &[(String, u32)]) -> Capabilities {
    let version = |name: &str| globals.iter().filter(|(n, _)| n == name).map(|(_, v)| *v).max();
    let has = |name: &str| version(name).is_some();
    let mut caps = Capabilities::default();
    if version("wl_compositor").is_none() {
        caps.fatal.push("wl_compositor が無い".into());
    }
    // popup の reposition (3 以上) に使う。
    if version("xdg_wm_base").is_none_or(|v| v < 3) {
        caps.fatal.push("xdg_wm_base (version 3 以上) が無い".into());
    }
    if version("wl_data_device_manager").is_none_or(|v| v < 3) {
        caps.fatal.push("wl_data_device_manager (version 3 以上) が無い".into());
    }
    if !has("zwp_text_input_manager_v3") {
        caps.degraded.push("日本語入力 (text-input-v3) が使えません: 歌詞欄などで IME が効きません".into());
    }
    if !has("zxdg_exporter_v2") || !has("zxdg_importer_v2") {
        caps.degraded.push("プラグインのエディタは本体に従属しません (xdg-foreign が無い)".into());
    }
    if !has("xdg_activation_v1") {
        caps.degraded.push("2 つ目の起動で本体が前面に出ません (xdg-activation が無い)".into());
    }
    if !has("wl_subcompositor") || !has("wp_viewporter") {
        caps.degraded.push("プラグインのエディタを開けません (wl_subcompositor / wp_viewporter が無い)".into());
    }
    if version("zwp_linux_dmabuf_v1").is_none_or(|v| v < 4) {
        caps.degraded.push("GL を使うプラグインはソフト描画になります (linux-dmabuf v4 が無い)".into());
    }
    caps
}

/// session の compositor へ繋いで global を調べる。繋げなければ `Err` (起動を止める理由)。
///
/// # Errors
/// `WAYLAND_DISPLAY` が無い / 接続できない / registry を読めないとき。
#[cfg(target_os = "linux")]
pub fn probe_wayland() -> Result<Capabilities, String> {
    use wayland_client::Connection;
    use wayland_client::globals::registry_queue_init;

    struct Nop;
    impl wayland_client::Dispatch<wayland_client::protocol::wl_registry::WlRegistry, wayland_client::globals::GlobalListContents> for Nop {
        fn event(
            _: &mut Self,
            _: &wayland_client::protocol::wl_registry::WlRegistry,
            _: wayland_client::protocol::wl_registry::Event,
            _: &wayland_client::globals::GlobalListContents,
            _: &Connection,
            _: &wayland_client::QueueHandle<Self>,
        ) {
        }
    }

    let conn = Connection::connect_to_env().map_err(|e| format!("Wayland の compositor へ接続できません: {e}"))?;
    let (list, _queue) =
        registry_queue_init::<Nop>(&conn).map_err(|e| format!("Wayland の registry を読めません: {e}"))?;
    let globals: Vec<(String, u32)> =
        list.contents().with_list(|l| l.iter().map(|g| (g.interface.clone(), g.version)).collect());
    Ok(evaluate(&globals))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn linux_is_wayland_unless_x11_is_asked() {
        assert_eq!(DisplayBackend::from_env(Some(OsStr::new("x11"))), DisplayBackend::Default);
        #[cfg(target_os = "linux")]
        for v in [None, Some(OsStr::new("")), Some(OsStr::new("wayland")), Some(OsStr::new("garbage"))] {
            assert_eq!(DisplayBackend::from_env(v), DisplayBackend::Wayland);
        }
        #[cfg(not(target_os = "linux"))]
        assert_eq!(DisplayBackend::from_env(None), DisplayBackend::Default);
    }

    fn g(list: &[(&str, u32)]) -> Vec<(String, u32)> {
        list.iter().map(|(n, v)| ((*n).to_owned(), *v)).collect()
    }

    #[test]
    fn missing_required_globals_are_fatal() {
        let caps = evaluate(&g(&[("wl_compositor", 6), ("xdg_wm_base", 2)]));
        assert_eq!(caps.fatal.len(), 2, "{caps:?}"); // xdg_wm_base が古い + data device が無い
        assert!(caps.fatal.iter().any(|m| m.contains("xdg_wm_base")));
        assert!(caps.fatal.iter().any(|m| m.contains("wl_data_device_manager")));
    }

    #[test]
    fn full_compositor_has_nothing_to_report() {
        let caps = evaluate(&g(&[
            ("wl_compositor", 6),
            ("xdg_wm_base", 6),
            ("wl_data_device_manager", 3),
            ("zwp_text_input_manager_v3", 1),
            ("zxdg_exporter_v2", 1),
            ("zxdg_importer_v2", 1),
            ("xdg_activation_v1", 1),
            ("wl_subcompositor", 1),
            ("wp_viewporter", 1),
            ("zwp_linux_dmabuf_v1", 5),
        ]));
        assert_eq!(caps, Capabilities::default());
    }

    #[test]
    fn weston_like_compositor_degrades_without_failing() {
        // WSLg の Weston: text-input-v3 / xdg-activation / xdg-foreign が無い。
        let caps = evaluate(&g(&[
            ("wl_compositor", 6),
            ("xdg_wm_base", 5),
            ("wl_data_device_manager", 3),
            ("wl_subcompositor", 1),
            ("wp_viewporter", 1),
            ("zwp_linux_dmabuf_v1", 4),
        ]));
        assert!(caps.fatal.is_empty());
        assert_eq!(caps.degraded.len(), 3, "{caps:?}");
    }
}
