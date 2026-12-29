//! プラグインから見える環境を、普通の Linux のデスクトップに揃える。
//!
//! そこでは、プラグインが `dlopen("libjack.so.0")` などをすれば見つかる。NixOS では既定の検索先に無いので見つからず、作者が
//! 試していない道に入る。[`provide_libraries`] が先に読んでおくと、同じ soname の `dlopen` は読み込み済みのものを返す。
//!
//! 起きたこと (どれも 2026-12-29、Renoise Redux 1.4.5):
//!
//! - `libjack.so.0` (PipeWire の JACK 互換): Redux は自分の DSO が読み込まれる瞬間に探す。見つからないとホストに描かせる
//!   出口を捨てて `DummyAudioDevice` に切り替え、自分のスレッドでも約 0.19 秒ごとに 8192 フレームを描く。ホストの
//!   `process()` と同じエンジンを排他なしに触るのでヒープが壊れ、daw_plugin_host ごと落ちた。探すのは 1 回だけなので、
//!   Redux を読んだ後に読んでも効かない。
//! - `libmpg123.so.0`: MP3 のサンプルが入った楽器を読むと、main thread が Redux の中で待ち続け、daw_plugin_host ごと
//!   応答しなくなった。
//! - `libfontconfig.so.1`: 動くが、自分のフォントに無い文字を補うフォントが無効になる (Redux のログ)。
//!
//! 依存 (fontconfig の freetype / expat / zlib / libpng など) も一緒に読まれる。普通の Linux と同じく、プラグインが同じ soname の
//! 別の版を持っていても、こちらの版が使われる。プラグインの方が新しい版を要るときに備え、OS を更新したらビルドし直す。

use libloading::Library;

/// 先に読んでおくライブラリの絶対パス (`:` 区切り)。`flake.nix` がビルド時に渡す (値が変われば cargo がビルドし直す)。
const LIBRARIES: Option<&str> = option_env!("DAW01_PLUGIN_LIBS");

fn paths() -> impl Iterator<Item = &'static str> {
    // 空文字を渡すと、dlopen は何も読まずに成功する (exe 自身を返す)。
    LIBRARIES.unwrap_or_default().split(':').filter(|path| !path.is_empty())
}

/// [`LIBRARIES`] を読み、手放さない。プロセスの入口で、プラグインを 1 つも読まないうちに 1 回呼ぶ。読めなければ (場所を
/// 渡されずにビルドした / そこから消えた) 警告だけ出し、プラグインが自分で探すのに任せる。
pub fn provide_libraries() {
    if paths().next().is_none() {
        tracing::warn!("built without DAW01_PLUGIN_LIBS: plugins that look for libjack etc. may crash or hang (Renoise Redux)");
    }
    for path in paths() {
        // SAFETY: flake が渡した nixpkgs の共有ライブラリ。どれも読んだだけでは接続もスレッドの起動もせず (strace で確認)、
        // 環境変数を読むだけ。環境変数を書き換えるのは、スレッドが 1 本のうち (`early_init`) に済んでいる。
        match unsafe { Library::new(path) } {
            Ok(lib) => std::mem::forget(lib),
            Err(error) => {
                tracing::warn!(path, %error, "cannot load a library that plugins look for: they may crash or hang without it");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use libloading::os::unix::{Library, RTLD_LAZY};

    /// プラグインが探す名前で見つかる。
    #[test]
    fn libraries_are_found_by_name() {
        provide_libraries();
        for name in ["libjack.so.0", "libmpg123.so.0", "libfontconfig.so.1"] {
            // 名前だけだと、ほかのテストが読んだプラグインの依存でも見つかるので、渡した場所の方も見る。
            let path = paths().find(|path| path.ends_with(name)).unwrap_or_else(|| panic!("{name}: flake.nix が渡していない"));
            for file in [path, name] {
                // SAFETY: 読み込み済みかを見るだけ。
                let found = unsafe { Library::open(Some(file), RTLD_LAZY | libc::RTLD_NOLOAD) };
                assert!(found.is_ok(), "{found:?}");
            }
        }
    }
}
