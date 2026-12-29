//! 私設の sway headless の中で、daw_gui の窓を実際に出す検査。全部 `#[ignore]` で、`make test-wayland` だけが回す
//! (1 つの sway を共有するので `--test-threads=1`)。

#[path = "../../../editor_shell/tests/wl_support/mod.rs"]
mod wl_support;

mod screen_export_support;

mod editor_in_main;
mod export_tail;
mod screen_export_camera;
mod screen_export_editor;
mod screen_fx;
mod wayland_clipboard;
mod wayland_dnd;
mod wayland_smoke;
