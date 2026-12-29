//! プラグインから見える環境を、普通の Linux のデスクトップに揃える。
//!
//! そこでは、プラグインが `dlopen("libjack.so.0")` などをすれば見つかる。NixOS では既定の検索先に無いので見つからず、作者が
//! 試していない道に入る。`flake.nix` の `pluginLibs` が一式を 1 つの置き場にまとめ、ld.so がどこにも見つけられなかったときに
//! 最後に見る場所として足す。使われないものは読まれない。
//!
//! 起きたこと (どれも 2026-12-29、Renoise Redux 1.4.5):
//!
//! - `libjack.so.0` (PipeWire の JACK 互換): Redux は自分の DSO が読み込まれる瞬間に探す。見つからないとホストに描かせる
//!   出口を捨てて `DummyAudioDevice` に切り替え、自分のスレッドでも約 0.19 秒ごとに 8192 フレームを描く。ホストの
//!   `process()` と同じエンジンを排他なしに触るのでヒープが壊れ、daw_plugin_host ごと落ちた。
//! - `libmpg123.so.0`: MP3 のサンプルが入った楽器を読むと、main thread が Redux の中で待ち続け、daw_plugin_host ごと
//!   応答しなくなった。
//! - `libfontconfig.so.1`: 動くが、自分のフォントに無い文字を補うフォントが無効になる (Redux のログ)。
//!
//! # なぜ `LD_AUDIT` か
//!
//! 同じ名前のライブラリを同梱しているプラグインには、同梱の方が渡らなければならない (普通の Linux ではそうなる)。
//! 「最後に見る場所」を足せるのは audit だけだった (2026-12-29 に、`NEEDED` と `dlopen` の両方を小さな見本で確認):
//!
//! | 渡し方 | RUNPATH の同梱 | RPATH の同梱 |
//! |---|---|---|
//! | 先に読んでおく | 負ける | 負ける |
//! | `LD_LIBRARY_PATH` | 負ける | 勝つ |
//! | audit (`plugin_libs_audit.c`) | 勝つ | 勝つ |
//!
//! ld.so が `LD_AUDIT` を見るのはプロセスの起動のときだけなので、[`search_desktop_libraries`] が `main` の先頭で自分を 1 回
//! exec し直す (起こす側は daw_gui の 3 か所・テスト・人の手とあるので、host の側で済ませる)。exe に焼く `DT_AUDIT` は、
//! Rust の既定のリンカ (rust-lld) が書けない。exec では pid・開いている fd・`PR_SET_PDEATHSIG`・process group が変わらないので、
//! daw_gui からは 1 つのプロセスのままに見える。環境変数は exec の後すぐに戻すので、プラグインが起こす子プロセスには渡らない。
//!
//! 残っている違い: dev shell が `LD_LIBRARY_PATH` で渡す分 (`flake.nix` の `runtimeLibs`。X11 や GL) は、RUNPATH の同梱より先に使われる。
//! 1 度読まれたライブラリは、同じ soname を探したほかのプラグインにも渡る (普通の Linux と同じ)。

use std::ffi::OsString;
use std::os::unix::process::CommandExt;
use std::path::Path;

/// 置き場。`flake.nix` がビルド時に渡す (値が変われば cargo がビルドし直す)。中は `lib/` と `audit.so`。
const PLUGIN_LIBS: Option<&str> = option_env!("DAW01_PLUGIN_LIBS");

const LD_AUDIT: &str = "LD_AUDIT";

/// exec し直した後の印。値は元の `LD_AUDIT`。`LD_AUDIT` の有無で見分けると、ld.so がそれを環境から消す場合 (setuid や file
/// capability の付いた exe) に、いつまでも exec し直す。
const REEXECUTED: &str = "DAW01_PLUGIN_LIBS_REEXECUTED";

/// プラグインが探すライブラリを見つけられるようにする。`main` の先頭で、スレッドが 1 本のうちに呼ぶ。できなければ、ログに
/// 出す警告を返す (プラグインが自分で探すのに任せて動き続ける)。
pub fn search_desktop_libraries() -> Option<String> {
    if let Some(original) = std::env::var_os(REEXECUTED) {
        // SAFETY: スレッドは main 1 本だけ。
        unsafe {
            std::env::remove_var(REEXECUTED);
            if original.is_empty() {
                std::env::remove_var(LD_AUDIT);
            } else {
                std::env::set_var(LD_AUDIT, original);
            }
        }
        return None;
    }
    let reason = match PLUGIN_LIBS.filter(|dir| !dir.is_empty()) {
        None => "built without DAW01_PLUGIN_LIBS".to_owned(),
        Some(dir) => reexecute(dir),
    };
    Some(format!("plugins cannot find common libraries such as libjack and may crash or hang (Renoise Redux): {reason}"))
}

/// audit を付けて自分を exec し直す。戻ってくるのは失敗したときだけ。
fn reexecute(dir: &str) -> String {
    let audit = Path::new(dir).join("audit.so");
    // 無い audit を渡しても ld.so は警告して続けるが、警告が stderr にしか出ない。
    if !audit.exists() {
        return format!("{} is gone, rebuild with `make build`", audit.display());
    }
    // `/proc/self/exe` のままだと、プロセスの名前が `exe` になる。
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(error) => return format!("current_exe: {error}"),
    };
    let original = std::env::var_os(LD_AUDIT).unwrap_or_default();
    let mut value = OsString::from(audit);
    if !original.is_empty() {
        value.push(":");
        value.push(&original);
    }
    let mut args = std::env::args_os();
    let mut command = std::process::Command::new(&exe);
    if let Some(arg0) = args.next() {
        command.arg0(arg0);
    }
    let error = command.args(args).env(LD_AUDIT, value).env(REEXECUTED, original).exec();
    format!("exec {}: {error}", exe.display())
}
