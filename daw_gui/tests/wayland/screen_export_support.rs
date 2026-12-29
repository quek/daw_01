//! 書き出した mp4 の絵を見る検査の共通部分 (`screen_export_camera.rs` / `screen_export_editor.rs` / `screen_fx.rs`)。

use std::path::{Path, PathBuf};
use std::process::Command;

/// mp4 の全コマを `filter` に通して gray で読む (`frame_len` = 1 コマの画素数)。
pub fn frames(path: &Path, filter: &str, frame_len: usize) -> Vec<Vec<u8>> {
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(path)
        .args(["-vf", filter, "-f", "rawvideo", "-pix_fmt", "gray", "-"])
        .output()
        .expect("ffmpeg (dev shell)");
    assert!(out.status.success(), "{}: {}", path.display(), String::from_utf8_lossy(&out.stderr));
    out.stdout.chunks_exact(frame_len).map(<[u8]>::to_vec).collect()
}

/// mp4 の音の長さ (秒)。
pub fn audio_secs(path: &Path) -> f64 {
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(path)
        .args(["-map", "0:a", "-f", "f32le", "-ac", "1", "-ar", "48000", "-"])
        .output()
        .expect("ffmpeg (dev shell)");
    assert!(out.status.success(), "{}: {}", path.display(), String::from_utf8_lossy(&out.stderr));
    out.stdout.len() as f64 / 4.0 / 48_000.0
}

/// 響きの無い曲の動画は、描いた `body` コマの後、音の最後に残る 0.5 秒の無音の分だけ止まる。描いたコマを返す。
pub fn drawn(mut frames: Vec<Vec<u8>>, body: usize, fps: usize) -> Vec<Vec<u8>> {
    assert_eq!(frames.len(), body + fps / 2);
    frames.truncate(body);
    frames
}

/// 明るさが 24/255 より大きく違う画素の数 (圧縮の揺らぎは数えない)。
pub fn changed(a: &[u8], b: &[u8]) -> usize {
    a.iter().zip(b).filter(|(x, y)| x.abs_diff(**y) > 24).count()
}

/// 書き出し先。`DAW01_KEEP_OUT` を渡すと、書き出した mp4 を残して目で見られる。
pub fn out_dir(tmp: &Path) -> PathBuf {
    std::env::var_os("DAW01_KEEP_OUT").map_or_else(|| tmp.to_path_buf(), Into::into)
}

/// `tests/scripts/<script>` を窓つき・消音で走らせる command。
pub fn script_command(script: &str, args: &[String], tmp: &Path) -> Command {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/scripts").join(script);
    let mut command = Command::new(env!("CARGO_BIN_EXE_daw_gui"));
    command
        .arg("--script")
        .arg(&script)
        .args(["--gui", "--mute"])
        .args(args.iter().flat_map(|a| ["--arg", a]))
        .env("TMPDIR", tmp)
        .env("RUST_LOG", "info")
        .env_remove("DISPLAY");
    command
}

/// [`script_command`] を走らせて、成功を確かめる。出力を返す。
pub fn run_script(script: &str, args: &[String], tmp: &Path) -> String {
    let run = script_command(script, args, tmp).output().expect("spawn daw_gui");
    let log = format!("{}{}", String::from_utf8_lossy(&run.stdout), String::from_utf8_lossy(&run.stderr));
    assert!(run.status.success(), "script failed: {:?}\n{log}", run.status);
    log
}
