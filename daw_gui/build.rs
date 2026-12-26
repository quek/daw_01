//! daw_gui build script — two responsibilities:
//!
//! 1. **App icon (#47):** rasterize `assets/icon.svg` (vector SSoT) at build
//!    time via resvg into a 256px straight-RGBA buffer (`OUT_DIR/window_icon.rgba`,
//!    consumed by `src/main.rs` for the winit window icon). See
//!    `docs/plan_icon_and_console.md`.
//!
//! 2. **FFmpeg:** bake `FFMPEG_LIBS_DIR` (the FFmpeg that flake.nix provides) into the
//!    rpath of the binaries, so the dynamically-linked rsmpeg / libav* resolve at
//!    runtime without LD_LIBRARY_PATH. See `docs/plan_video_export_libav.md`.

use std::{env, fs, path::PathBuf};

use resvg::{tiny_skia, usvg};

/// daw_01 app icon source (256x256 square viewBox; no `<text>` so no font dep).
const ICON_SVG: &[u8] = include_bytes!("assets/icon.svg");
/// winit window-icon edge size. Sole owner of the window-icon dimension —
/// `daw_gui/src/main.rs::window_icon()` derives the edge from the buffer length,
/// so there is no matching constant to keep in sync there.
const WINDOW_ICON_SIZE: u32 = 256;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    build_icon();
    link_ffmpeg_rpath();
}

/// Rasterize the SVG to a square `size`x`size` **straight** (un-premultiplied)
/// RGBA8 buffer (`4*size*size` bytes, row-major, top-to-bottom, R,G,B,A).
/// tiny-skia pixels are premultiplied; winit wants straight RGBA, so
/// demultiply via the built-in (exact at a==0/255, rounded for partial alpha).
fn rasterize(size: u32) -> Vec<u8> {
    let opt = usvg::Options::default(); // empty fontdb is fine: the icon has no text
    let tree = usvg::Tree::from_data(ICON_SVG, &opt).expect("parse assets/icon.svg");
    let mut pixmap = tiny_skia::Pixmap::new(size, size).expect("alloc icon pixmap");
    let isz = tree.size();
    let transform =
        tiny_skia::Transform::from_scale(size as f32 / isz.width(), size as f32 / isz.height());
    resvg::render(&tree, transform, &mut pixmap.as_mut());

    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for px in pixmap.pixels() {
        let c = px.demultiply();
        out.extend_from_slice(&[c.red(), c.green(), c.blue(), c.alpha()]);
    }
    out
}

/// #47: rasterize the icon -> `window_icon.rgba` (`main.rs` `include_bytes!`s it).
fn build_icon() {
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR set by cargo"));
    println!("cargo:rerun-if-changed=assets/icon.svg");
    fs::write(out_dir.join("window_icon.rgba"), rasterize(WINDOW_ICON_SIZE)).expect("write window_icon.rgba");
}

/// daw_gui の実行ファイル / test / example がどれも libav* を引けるように、`FFMPEG_LIBS_DIR` (flake.nix の nixpkgs の
/// FFmpeg) を rpath に焼く。
fn link_ffmpeg_rpath() {
    println!("cargo:rerun-if-env-changed=FFMPEG_LIBS_DIR");
    if let Ok(libs_dir) = env::var("FFMPEG_LIBS_DIR")
        && PathBuf::from(&libs_dir).is_absolute()
    {
        println!("cargo:rustc-link-arg=-Wl,-rpath,{libs_dir}");
    }
}
