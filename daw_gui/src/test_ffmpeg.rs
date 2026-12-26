//! テスト fixture を作る `ffmpeg` CLI の解決と、そこで使うエンコーダの SSoT。
//!
//! **flake.nix が pin した FFmpeg (rsmpeg がリンクするのと同じビルド) だけを使う**。その `bin/` を dev shell が
//! `FFMPEG_BIN_DIR` で渡す。PATH へのフォールバックは **意図的に持たない**: ここで探すビルドを 1 つに固定すると、
//! テストの結果が開発機にたまたま入っている `ffmpeg` に依らない。見つからないときはテスト側が SKIP する。

use std::path::PathBuf;

/// fixture の符号化に使う H.264 エンコーダ。pin したビルド (nixpkgs の `ffmpeg_7-headless`) が持つ
/// ソフトウェアエンコーダ (`ffmpeg -encoders` で確認できる)。
///
/// ハードウェアエンコーダ (`h264_nvenc` / `h264_qsv` / `h264_vaapi`) は GPU / ドライバの有無で結果が
/// 変わるので fixture には使わない。
pub const H264_ENCODER: &str = "libx264";

/// pin 済みの `ffmpeg` 実行ファイル。dev shell の外なら `None` (呼び出し側は SKIP)。
#[must_use]
pub fn locate_ffmpeg() -> Option<PathBuf> {
    let pinned = PathBuf::from(std::env::var_os("FFMPEG_BIN_DIR")?).join("ffmpeg");
    pinned.is_file().then_some(pinned)
}

/// `locate_ffmpeg` の SKIP 理由 (テストごとに文面を書き分けない)。
#[must_use]
pub fn skip_reason(test_name: &str) -> String {
    format!("{test_name}: pin 済みの FFmpeg が無いので SKIP (`nix develop` の中で回す)")
}
