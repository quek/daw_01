//! 検証用の起動とテストで読み込むプラグインを、ユーザーの画面と session bus から切り離す値。

/// 画面と session bus の環境変数に入れる、つながらない値。
///
/// 変数は消さない。消すと既定の行き先 (`$XDG_RUNTIME_DIR` の `wayland-0` と `bus`) = ユーザーの画面へつながる。DISPLAY は、
/// 名前解決に行かないよう `:` を含めない。
pub const DETACHED_SESSION_ENV: [(&str, &str); 3] = [
    ("DISPLAY", "daw01-verification"),
    ("WAYLAND_DISPLAY", "/nonexistent/daw01-verification"),
    ("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent/daw01-verification"),
];
