//! プラグインから見える環境を、JACK の入った普通の Linux に揃える。
//!
//! そこでは、プラグインが `dlopen("libjack.so.0")` すれば見つかる。NixOS では既定の検索先に無いので見つからず、作者が
//! 試していない道に入る。[`provide_libjack`] が先に読んでおくと、同じ soname の `dlopen` は読み込み済みのものを返す。
//!
//! 起きたこと (2026-12-29、Renoise Redux 1.4.5): Redux は自分の DSO が読み込まれる瞬間に `libjack.so.0` を探す。見つからないと
//! ホストに描かせる出口を捨てて `DummyAudioDevice` に切り替え、自分のスレッドでも約 0.19 秒ごとに 8192 フレームを描く。
//! ホストの `process()` と同じエンジンを排他なしに触るのでヒープが壊れ、daw_plugin_host ごと落ちた。探すのは 1 回だけなので、
//! Redux を読んだ後に読んでも効かない。

use libloading::Library;

/// PipeWire の JACK 互換の `libjack.so.0` の場所 (`flake.nix` がビルド時に渡す。値が変われば cargo がビルドし直す)。
const LIBJACK: Option<&str> = option_env!("DAW01_LIBJACK");

/// `libjack.so.0` を読み、手放さない。プロセスの入口で、プラグインを 1 つも読まないうちに 1 回呼ぶ。読めなければ (場所を
/// 渡されずにビルドした / そこから消えた) 警告だけ出し、プラグインが自分で探すのに任せる。
pub fn provide_libjack() {
    // 空文字を渡すと、dlopen は libjack を読まずに成功する (exe 自身を返す)。
    let Some(path) = LIBJACK.filter(|path| !path.is_empty()) else {
        tracing::warn!("built without DAW01_LIBJACK: plugins may not find libjack.so.0 (Renoise Redux crashes without it)");
        return;
    };
    // SAFETY: PipeWire の共有ライブラリ。constructor は `pw_init` (環境変数を見て、log の plugin を読む) までで、接続も
    // スレッドの起動もしない (strace で確認)。まだプラグインも worker も無い。
    match unsafe { Library::new(path) } {
        Ok(lib) => std::mem::forget(lib),
        Err(error) => {
            tracing::warn!(path, %error, "cannot load libjack: plugins may not find it (Renoise Redux crashes without it)");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use libloading::os::unix::{Library, RTLD_LAZY};

    /// プラグインが探す名前で見つかる。
    #[test]
    fn libjack_is_found_by_name() {
        provide_libjack();
        // SAFETY: 読み込み済みかを見るだけ。
        let found = unsafe { Library::open(Some("libjack.so.0"), RTLD_LAZY | libc::RTLD_NOLOAD) };
        assert!(found.is_ok(), "DAW01_LIBJACK = {LIBJACK:?} (flake.nix が渡す): {found:?}");
    }
}
