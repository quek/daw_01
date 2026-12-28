//! VOICEVOX engine subprocess の起動 / ヘルスチェック helper。
//!
//! 動作概要:
//! 1. **起動済み判定**: `/version` を 1 秒 timeout で叩いて成功 (2xx) が返れば起動済
//!    (手動で開いた VOICEVOX エディタも内部で engine を立てて :50021 を出すので、
//!    その場合はそれを使う)
//! 2. **path 解決**: env `DAW_VOICEVOX_PATH` → 設定ファイル
//!    `<app data>/voicevox_engine_path.txt` (`common::app_dirs` — `~/.local/share/daw_01`) → エディタが展開した
//!    既定エンジン (VVPP) → デフォルト install 候補 → PATH。
//!    解決対象は GUI エディタ (Electron) ではなく **ヘッドレスエンジン `run`**。エディタは起動すると
//!    ウィンドウが出てフォーカスを奪うが、その中身は結局 `run` を spawn しているだけなので、ウィンドウを
//!    持たない `run` を直接立てる。エンジンの置き場:
//!    - エンジン単体の配布 (`voicevox_engine-linux-*`) を展開したもの: `run`。
//!    - エンジン非同梱のエディタ (0.26 から。エンジンをエディタと別に更新する): エディタがエンジンを VVPP として
//!      userData の `vvpp-engines/<name>+<uuid>/` に展開する ([`default_vvpp_engine`])。
//!    - distro や OS の設定で入れたもの: PATH 上の `voicevox-engine` ([`PACKAGED_ENGINE_FILE`])。nixpkgs のエディタ
//!      (`voicevox`) は store 内のエンジンを直接指していてエディタの置き場からは辿れないので、PATH を探す
//!      ([`engine_on_path`])。
//! 3. **spawn**: `std::process::Command` で起動 (stdout/stderr は null)。`--use_gpu` は **CUDA 版のエンジンにだけ**
//!    付ける ([`engine_supports_gpu`])。CPU 版の core に GPU を求めると core の初期化が失敗してエンジンが起動しない
//!    (`voicevox_engine/core/core_wrapper.py` の `initialize(use_gpu, …)` を `assert_core_success` で検査し、
//!    `core_initializer.py` が例外を上げる)。PATH の `voicevox-engine` は包んだコマンドなので中身を見分けられず、
//!    付けない (GPU で動かすならコマンドの側が付ける)。
//!    呼び出し側が daw_gui の job (`JobHandle::spawn_std`) の中に起こして daw_01 終了時の自動 kill を担保
//! 4. **wait_until_ready**: `/version` を 500ms 間隔で polling、 60 秒 timeout
//!
//! どこにもエンジンが見つからない (editor だけがある) 環境ではエディタを起動する劣化フォールバック。エディタは
//! AppImage (`VOICEVOX.AppImage`) で、公式インストーラの置き場は `~/.voicevox/`
//! (`voicevox/build/linux/installer_linux.template.sh` の `APP_DIR=${APP_DIR:-$HOME/.voicevox}`)。エンジン同梱版の
//! エンジンは AppImage の中にあって直接は起こせないので、エンジン単体も VVPP の既定エンジン
//! (`~/.config/voicevox/vvpp-engines/`) も無ければこのフォールバックになる。
//! 失敗時は何もしない (= ユーザーが手動で起動する fallback)。 daw_gui 起動を止めない。

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::voicevox::VOICEVOX_URL;

const VERSION_PATH: &str = "version";
const POLL_INTERVAL: Duration = Duration::from_millis(500);
const POLL_TIMEOUT: Duration = Duration::from_secs(60);
const HTTP_TIMEOUT: Duration = Duration::from_millis(1000);

/// 解決した起動対象。
///
/// 通常は headless engine (`run`)。 どこにも engine が見つからない
/// (= editor だけがある) 環境でだけ editor (`VOICEVOX.AppImage`) への
/// 劣化フォールバックになる。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedEngine {
    /// ヘッドレスエンジン。 ウィンドウを持たない。
    Headless(PathBuf),
    /// GUI エディタ。 エンジンが見つからないときのみ。
    Editor(PathBuf),
}

impl ResolvedEngine {
    /// 起動する実行ファイルのパス。
    pub fn exe(&self) -> &Path {
        match self {
            ResolvedEngine::Headless(p) | ResolvedEngine::Editor(p) => p,
        }
    }
}

/// ヘッドレスエンジンのファイル名。
const ENGINE_FILE: &str = "run";

/// distro のパッケージが PATH に置くヘッドレスエンジンの名前 (module doc)。
const PACKAGED_ENGINE_FILE: &str = "voicevox-engine";

fn is_engine_name(name: &str) -> bool {
    name == PACKAGED_ENGINE_FILE || name.eq_ignore_ascii_case(ENGINE_FILE)
}

/// GUI エディタのファイル名 (どれか)。
const EDITOR_FILES: &[&str] = &["VOICEVOX.AppImage", "VOICEVOX", "voicevox"];

fn is_editor_name(name: &str) -> bool {
    EDITOR_FILES.iter().any(|e| name.eq_ignore_ascii_case(e))
}

/// 設定ファイルの絶対パス (`<app data>/voicevox_engine_path.txt` — module doc)。
pub fn engine_path_config_file() -> Option<PathBuf> {
    common::app_dirs::AppDirs::production().map(|d| d.voicevox_engine_path_config())
}

/// 起動対象を解決する。 headless engine の探し場所 (優先順):
///
/// 1. env `DAW_VOICEVOX_PATH`
/// 2. 設定ファイル `voicevox_engine_path.txt` の 1 行目 (前後 trim)
/// 3. エディタが展開した既定エンジン ([`default_vvpp_engine`])
/// 4. 公式インストーラの置き場 `~/.voicevox/` (実体の有無は [`derive_engine`] が判定)
/// 5. PATH 上の `voicevox-engine` ([`engine_on_path`])
///
/// 1/2 の値は「VOICEVOX の所在」(install root / エディタ / エンジンの
/// いずれか) として解釈し、 [`derive_engine`] で headless engine を導出する。
/// **窓を出す editor は、どの経路でもエンジンが見つからないときの最後の手段** (1 / 2 / 4 で見つけた最初の
/// editor)。 1 / 2 が editor を指していても、 3 / 4 に headless engine があればそちらを起こす。
/// 何も該当しなければ `None` (= 起動 skip、 ユーザーが手動で立ち上げる想定)。
pub fn resolve_engine_path() -> Option<ResolvedEngine> {
    let mut editor_fallback = None;
    let mut headless = |engine: ResolvedEngine| match engine {
        ResolvedEngine::Headless(_) => Some(engine),
        ResolvedEngine::Editor(_) => {
            editor_fallback.get_or_insert(engine);
            None
        }
    };
    if let Some(env_path) = std::env::var_os("DAW_VOICEVOX_PATH") {
        let p = PathBuf::from(env_path);
        match derive_engine(&p) {
            Some(engine) => {
                if let Some(engine) = headless(engine) {
                    return Some(engine);
                }
            }
            None => tracing::warn!(
                path = %p.display(),
                "DAW_VOICEVOX_PATH does not resolve to a VOICEVOX engine or editor"
            ),
        }
    }
    if let Some(cfg) = engine_path_config_file()
        && let Ok(text) = std::fs::read_to_string(&cfg)
    {
        let p = PathBuf::from(text.trim());
        match derive_engine(&p) {
            Some(engine) => {
                if let Some(engine) = headless(engine) {
                    return Some(engine);
                }
            }
            None => tracing::warn!(
                cfg = %cfg.display(),
                path = %p.display(),
                "voicevox_engine_path.txt does not resolve to a VOICEVOX engine or editor"
            ),
        }
    }
    if let Some(run) = default_vvpp_engine() {
        let engine = ResolvedEngine::Headless(run);
        tracing::info!(?engine, "resolved VOICEVOX via the editor's VVPP engine");
        return Some(engine);
    }
    if let Some(root) = default_install_root()
        && let Some(engine) = derive_engine(&root).and_then(&mut headless)
    {
        tracing::info!(?engine, "resolved VOICEVOX via default install candidate");
        return Some(engine);
    }
    if let Some(exe) = engine_on_path() {
        let engine = ResolvedEngine::Headless(exe);
        tracing::info!(?engine, "resolved VOICEVOX via PATH");
        return Some(engine);
    }
    if let Some(engine) = &editor_fallback {
        tracing::info!(?engine, "no headless VOICEVOX engine found; falling back to the editor");
    }
    editor_fallback
}

/// VOICEVOX エディタの既定エンジンの uuid (エディタの `.env` の `VITE_DEFAULT_ENGINE_INFOS`。
/// <https://github.com/VOICEVOX/voicevox/blob/0.26.3/.env.example> の 4 行目)。
const DEFAULT_ENGINE_UUID: &str = "074fc39e-678b-4c13-8916-ffca8d505d1d";

/// エンジン非同梱のエディタが展開した既定エンジンの実行ファイル (module doc)。置き場は Electron の userData
/// (`app.getPath("userData")` = `~/.config/voicevox`) の `vvpp-engines`。
fn default_vvpp_engine() -> Option<PathBuf> {
    vvpp_engine_in(&dirs::config_dir()?.join("voicevox").join("vvpp-engines"), DEFAULT_ENGINE_UUID)
}

/// `vvpp_root` の下の、`engine_manifest.json` の `uuid` が `uuid` のエンジンの実行ファイル。エディタと同じく
/// 各ディレクトリの manifest を読み、`command` の先頭の語をディレクトリからの相対パスとして使う
/// (voicevox 0.26.3 `src/backend/electron/manager/engineInfoManager.ts` の `loadEngineInfo` /
/// `fetchVvppEngineInfos`。展開途中の `.tmp` は manifest を持たないので外れる)。
fn vvpp_engine_in(vvpp_root: &Path, uuid: &str) -> Option<PathBuf> {
    std::fs::read_dir(vvpp_root).ok()?.flatten().find_map(|entry| {
        let dir = entry.path();
        let text = std::fs::read_to_string(dir.join("engine_manifest.json")).ok()?;
        let manifest: serde_json::Value = serde_json::from_str(&text).ok()?;
        if manifest.get("uuid")?.as_str()? != uuid {
            return None;
        }
        let command = manifest.get("command")?.as_str()?.split_whitespace().next()?;
        Some(dir.join(command)).filter(|exe| exe.is_file())
    })
}

/// `input` (ファイル or ディレクトリ) から実際に起動する engine / editor を導出する。
///
/// - エンジン (`run`) 直指定 → そのまま [`ResolvedEngine::Headless`]
/// - エディタ (等のファイル) 直指定 → 同階層から `run` を探して
///   [`ResolvedEngine::Headless`]、 無ければエディタ自身を
///   [`ResolvedEngine::Editor`]
/// - ディレクトリ (install root) → `<dir>/vv-engine/run` → `<dir>/run`
///   → エディタ ([`EDITOR_FILES`]) の順
///
/// どれも実体が無ければ `None`。
fn derive_engine(input: &Path) -> Option<ResolvedEngine> {
    if input.is_file() {
        let name = input.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if is_engine_name(name) {
            return Some(ResolvedEngine::Headless(input.to_path_buf()));
        }
        // エディタ等 → まず同階層から headless engine を探す。
        if let Some(dir) = input.parent()
            && let Some(run) = find_headless_in(dir)
        {
            return Some(ResolvedEngine::Headless(run));
        }
        if is_editor_name(name) {
            return Some(ResolvedEngine::Editor(input.to_path_buf()));
        }
        return None;
    }
    if input.is_dir() {
        if let Some(run) = find_headless_in(input) {
            return Some(ResolvedEngine::Headless(run));
        }
        if let Some(editor) = EDITOR_FILES.iter().map(|e| input.join(e)).find(|p| p.is_file()) {
            return Some(ResolvedEngine::Editor(editor));
        }
    }
    None
}

/// `dir` 配下から headless engine (`run`) を探す。 install root 直下の
/// `vv-engine/run` を優先し、 次に `dir/run` (= dir が engine ディレクトリ
/// そのものを指す engine 単体配布のケース)。
fn find_headless_in(dir: &Path) -> Option<PathBuf> {
    let nested = dir.join("vv-engine").join(ENGINE_FILE);
    if nested.is_file() {
        return Some(nested);
    }
    let direct = dir.join(ENGINE_FILE);
    if direct.is_file() {
        return Some(direct);
    }
    None
}

/// 公式インストーラの置き場 `~/.voicevox/` (module doc)。
fn default_install_root() -> Option<PathBuf> {
    dirs::home_dir().map(|home| home.join(".voicevox"))
}

/// PATH 上の distro パッケージのエンジン ([`PACKAGED_ENGINE_FILE`])。
fn engine_on_path() -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(PACKAGED_ENGINE_FILE))
        .find(|exe| exe.is_file())
}

/// このエンジンに `--use_gpu` を付けてよいか (module doc)。
/// CUDA の execution provider (`*providers_cuda*`) がエンジンと同じ所にある CUDA 版だけ。
fn engine_supports_gpu(engine_exe: &Path) -> bool {
    let Some(dir) = engine_exe.parent() else { return false };
    std::fs::read_dir(dir).is_ok_and(|entries| {
        entries.flatten().any(|e| e.file_name().to_string_lossy().contains("providers_cuda"))
    })
}

/// VOICEVOX engine が起動中か (`/version` が成功ステータス (2xx) を返せば true)。
/// blocking、 1 秒 timeout。
pub fn is_running() -> bool {
    let Ok(client) = reqwest::blocking::Client::builder()
        .timeout(HTTP_TIMEOUT)
        .build()
    else {
        return false;
    };
    client
        .get(format!("{VOICEVOX_URL}/{VERSION_PATH}"))
        .send()
        .map(|r| r.status().is_success())
        .unwrap_or(false)
}

/// `/version` を polling して engine が ready になるまで待つ。60 秒たつか、待つ用がなくなったら (`wanted`) 諦める。
pub fn wait_until_ready(wanted: impl Fn() -> bool) {
    let start = Instant::now();
    while start.elapsed() < POLL_TIMEOUT && wanted() && !is_running() {
        std::thread::sleep(POLL_INTERVAL);
    }
}

/// 解決した engine / editor を起こす `Command`。 stdout/stderr は捨てる。
/// headless engine は対応していれば `--use_gpu` (GPU 合成) で起動する。 caller は daw_gui の job (`JobHandle::spawn_std`) の中に起こして、
/// daw_01 終了で auto-kill されるようにする。
pub fn engine_command(engine: &ResolvedEngine) -> std::process::Command {
    use std::process::{Command, Stdio};
    let mut cmd = Command::new(engine.exe());
    // headless engine は GPU 合成で起動。 editor フォールバックは引数なし
    // (editor が自前で engine 設定 / GPU 切替を持つ)。
    if let ResolvedEngine::Headless(exe) = engine
        && engine_supports_gpu(exe)
    {
        cmd.arg("--use_gpu");
    }
    cmd.stdout(Stdio::null()).stderr(Stdio::null());
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// `path` (とその親) を作って空ファイルを置く。
    fn touch(path: &Path) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, b"").unwrap();
    }

    #[test]
    fn engine_direct_is_headless() {
        let dir = tempfile::tempdir().unwrap();
        let run = dir.path().join("vv-engine").join(ENGINE_FILE);
        touch(&run);
        assert_eq!(derive_engine(&run), Some(ResolvedEngine::Headless(run)));
    }

    #[test]
    fn install_dir_resolves_nested_engine() {
        let dir = tempfile::tempdir().unwrap();
        let run = dir.path().join("vv-engine").join(ENGINE_FILE);
        touch(&run);
        touch(&dir.path().join(EDITOR_FILES[0]));
        assert_eq!(
            derive_engine(dir.path()),
            Some(ResolvedEngine::Headless(run))
        );
    }

    #[test]
    fn editor_derives_sibling_engine() {
        let dir = tempfile::tempdir().unwrap();
        let editor = dir.path().join(EDITOR_FILES[0]);
        touch(&editor);
        let run = dir.path().join("vv-engine").join(ENGINE_FILE);
        touch(&run);
        assert_eq!(derive_engine(&editor), Some(ResolvedEngine::Headless(run)));
    }

    #[test]
    fn editor_without_engine_falls_back_to_editor() {
        let dir = tempfile::tempdir().unwrap();
        let editor = dir.path().join(EDITOR_FILES[0]);
        touch(&editor);
        assert_eq!(
            derive_engine(&editor),
            Some(ResolvedEngine::Editor(editor))
        );
    }

    #[test]
    fn dir_with_only_editor_falls_back_to_editor() {
        let dir = tempfile::tempdir().unwrap();
        let editor = dir.path().join(EDITOR_FILES[0]);
        touch(&editor);
        assert_eq!(
            derive_engine(dir.path()),
            Some(ResolvedEngine::Editor(editor))
        );
    }

    #[test]
    fn engine_only_dir_resolves_direct_engine() {
        // dir 自身が engine ディレクトリ (vv-engine 無しで run 直下)。
        let dir = tempfile::tempdir().unwrap();
        let run = dir.path().join(ENGINE_FILE);
        touch(&run);
        assert_eq!(
            derive_engine(dir.path()),
            Some(ResolvedEngine::Headless(run))
        );
    }

    #[test]
    fn nested_engine_wins_over_direct() {
        // `vv-engine/run` と `dir/run` が両方あるとき nested を優先する。
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("vv-engine").join(ENGINE_FILE);
        touch(&nested);
        touch(&dir.path().join(ENGINE_FILE));
        assert_eq!(
            derive_engine(dir.path()),
            Some(ResolvedEngine::Headless(nested))
        );
    }

    /// VVPP の既定エンジンは manifest の uuid で選び、実行ファイルは manifest の `command` から引く
    /// (別のエンジン・展開途中の `.tmp`・実体の無い command は選ばない)。
    #[test]
    fn vvpp_engine_is_chosen_by_manifest_uuid_and_command() {
        let root = tempfile::tempdir().unwrap();
        let engine = |dir: &str, uuid: &str, command: &str, exe: Option<&str>| {
            let d = root.path().join(dir);
            fs::create_dir_all(&d).unwrap();
            let manifest = serde_json::json!({ "name": dir, "uuid": uuid, "command": command });
            fs::write(d.join("engine_manifest.json"), manifest.to_string()).unwrap();
            if let Some(exe) = exe {
                touch(&d.join(exe));
            }
            d
        };
        let other = "00000000-0000-0000-0000-000000000000";
        engine("Other Engine+x", other, "run", Some("run"));
        engine("Broken+y", DEFAULT_ENGINE_UUID, "missing", None);
        fs::create_dir_all(root.path().join(".tmp").join("123")).unwrap();
        assert_eq!(vvpp_engine_in(root.path(), DEFAULT_ENGINE_UUID), None, "実体の無い command は選ばない");

        let d = engine("VOICEVOX_Engine+z", DEFAULT_ENGINE_UUID, "engine_run --flag", Some("engine_run"));
        assert_eq!(vvpp_engine_in(root.path(), DEFAULT_ENGINE_UUID), Some(d.join("engine_run")));
        assert_eq!(vvpp_engine_in(&root.path().join("absent"), DEFAULT_ENGINE_UUID), None);
    }

    #[test]
    fn nonexistent_path_resolves_to_none() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(derive_engine(&dir.path().join("nope")), None);
        assert_eq!(derive_engine(&dir.path().join("missing_subdir")), None);
    }
}
