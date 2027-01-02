//! daw_01 のper-user データディレクトリと、その下に永続化する全ファイルの
//! **Single Source of Truth**。
//!
//! 従来 `recent::default_path` / `recovery::recovery_dir` /
//! `window_state::default_path` がそれぞれ `dirs::data_local_dir()?.join("daw_01")`
//! を個別に解決していた (= 同じ root が 4 箇所に重複)。 root を 1 度だけ解決して
//! `AppData` へ注入することで:
//!
//! - root 解決ロジックが 1 箇所に集約される (DRY / SSoT)
//! - test は [`AppDirs::under`] で tempdir を渡し、 永続化を隔離できる
//!   (= 実 `~/.local/share/daw_01/` を汚染しない)。 `dispatcher` の
//!   `BackgroundDispatcher` / `JobDispatcher` と同じ DI パターン
//!
//! `AppData::new` は `Option<AppDirs>` を受け取る。 `None` は「永続化しない」
//! を意味し、 永続化先を不要とする test がこれを渡す。

use std::path::{Path, PathBuf};

/// per-user データディレクトリ (`<root>`) と、 その下の各永続化ファイルの
/// パスを導出する。 root は [`AppDirs::production`] / [`AppDirs::under`] で
/// 1 度だけ確定し、 以降は不変。
#[derive(Debug, Clone)]
pub struct AppDirs {
    root: PathBuf,
}

impl AppDirs {
    /// production の root: `$XDG_DATA_HOME/daw_01/` (既定 `~/.local/share/daw_01/`)。解決できない極端な
    /// 環境では `None` (= 呼び出し側は従来どおり「永続化なし」 として扱う)。
    pub fn production() -> Option<Self> {
        Some(Self {
            root: dirs::data_local_dir()?.join("daw_01"),
        })
    }

    /// 任意のディレクトリを root として全永続化ファイルをその下に置く。
    /// test が tempdir を渡して永続化を隔離するために使う。
    pub fn under(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// root ディレクトリそのもの (`<root>`)。
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// `<root>/recent.json` — 「最近開いたファイル」 履歴。
    pub fn recent(&self) -> PathBuf {
        self.root.join("recent.json")
    }

    /// `<root>/recent_saved.json` — 「最近保存したファイル」 履歴。
    pub fn recent_saved(&self) -> PathBuf {
        self.root.join("recent_saved.json")
    }

    /// `<root>/recovery/` — autosave / crash-recovery ディレクトリ。 未保存の文書の
    /// 素材の置き場を使用中と示すロック (`<id>.lock`) と、保存した後もまだ使っている曲の一覧
    /// (`<id>.used_by`) も同じ id でここに置く ([`crate::recovery::lock_path_for`] / [`crate::recovery::used_by_path_for`])。
    pub fn recovery_dir(&self) -> PathBuf {
        self.root.join("recovery")
    }

    /// `<root>/window_state.json` — メインウィンドウ geometry。
    pub fn window_state(&self) -> PathBuf {
        self.root.join("window_state.json")
    }

    /// `<root>/app_config.json` — プロジェクト非依存のアプリ全体設定
    /// (resource monitor の常駐表示 on/off など)。
    pub fn app_config(&self) -> PathBuf {
        self.root.join("app_config.json")
    }

    /// `<root>/track_presets/` — トラックプリセット。1 件 1 フォルダ (`<id>/`) に、選んだトラックだけの
    /// プロジェクトと素材の写しを置く (`daw_gui::track_preset_store`)。
    pub fn track_presets_dir(&self) -> PathBuf {
        self.root.join("track_presets")
    }

    /// `<root>/fm4_presets/` — 内蔵 FM シンセの自分の音色。1 件 1 ファイル (`<id>.json`、`daw_gui::fm4_preset_store`)。
    pub fn fm4_presets_dir(&self) -> PathBuf {
        self.root.join("fm4_presets")
    }

    /// `<root>/themes/` — ユーザーが追加したテーマ (`*.json`) の置き場 (r.md #48)。
    /// ここに置いたファイルが設定画面のテーマ一覧に出る。ディレクトリが無くてもよい
    /// (= 組込みテーマだけになる)。
    pub fn themes_dir(&self) -> PathBuf {
        self.root.join("themes")
    }

    /// `<root>/logs/` — 各プロセスの日次ローテーション tracing ログ置き場。
    /// 端末なしで起動しても、 ここに `<process>.YYYY-MM-DD` が常時書かれる。
    pub fn logs_dir(&self) -> PathBuf {
        self.root.join("logs")
    }

    /// `<root>/logs_check/` — 検証用の起動 (`daw_gui --script` / `--smoke-test` / `--background`) のログ置き場。テストが
    /// 起動した分が人の起動のログに混ざらないように分ける。
    ///
    /// `logs/` の中で名前だけを変えてはいけない: 古い日次ファイルの削除は名前の先頭 (`daw_gui`) で選ぶので、人の起動のログが
    /// 消される。
    pub fn check_logs_dir(&self) -> PathBuf {
        self.root.join("logs_check")
    }

    /// `<root>/voicevox_cache/` — VOICEVOX 合成結果 (WAV) の per-user 永続
    /// キャッシュ ([`crate::voicevox_cache`])。鍵は合成の入力 (歌詞 / pitch / bpm / speaker / エンジンの版) だけで
    /// 決まるので、プロジェクト跨ぎで再利用できる per-user global に置く。 プロジェクトを開き直しても再合成しない
    /// ためのディスクキャッシュ。 合成プロセス (daw_plugin_host) も
    /// `dirs::data_local_dir` で同じ root を解決できる。
    pub fn voicevox_cache_dir(&self) -> PathBuf {
        self.root.join("voicevox_cache")
    }

    /// `<root>/import_cache/` — **未保存プロジェクト**に取り込んだ素材
    /// (audio / video / image) の置き場の親。 文書ごとに `<id>/` を切る
    /// ([`crate::recovery::DocId`]、所有と後始末は `daw_gui::unsaved_place`)。 保存時に
    /// `<project_dir>/{samples,images}/` へ移送される (`daw_gui::media_bundle`)。
    /// 取り込み側は注入された `AppDirs` からだけ解決する (`daw_gui::media_dest`) —
    /// ここを `production()` から直接引くと、テストも検証起動もユーザーの実データへ書く。
    ///
    /// 直下に文書の id を持たないファイルがあれば、文書ごとに切る前の版が置いたもの。
    /// 旧版で未保存のまま動画 / 画像を取り込んでから保存したプロジェクト (当時は保存時に
    /// 移していなかった) が絶対パスで指しているかもしれないので、掃除では触らない。
    ///
    /// root は [`AppDirs`] だけが決める。ここが別に解決して `<repo>/target/` の下に着地すると、`make clean`
    /// (= `cargo clean`) が**未保存プロジェクトの実データを黙って消す** (r.md #81)。
    pub fn import_cache_dir(&self) -> PathBuf {
        self.root.join("import_cache")
    }

    /// `<root>/bounce_cache/` — **未保存プロジェクト**の Bounce 出力 WAV の置き場の親
    /// (文書ごとの `<id>/` は [`AppDirs::import_cache_dir`] と同じ)。
    /// 保存時に `<project_dir>/bounce/` へ移送される。
    pub fn bounce_cache_dir(&self) -> PathBuf {
        self.root.join("bounce_cache")
    }

    /// `<root>/plugin_database.json` — プラグインのスキャン結果のキャッシュ。
    pub fn plugin_database(&self) -> PathBuf {
        self.root.join("plugin_database.json")
    }

    /// `<root>/plugin_presets.json` — プラグインが自分で持つプリセットの一覧の控え (消しても、また集めるだけ)。
    pub fn plugin_presets(&self) -> PathBuf {
        self.root.join("plugin_presets.json")
    }

    /// `<root>/sample_facts.bin` — ブラウザが素材を聴いて分かったこと (消しても、また聴き直すだけ)。
    pub fn sample_facts(&self) -> PathBuf {
        self.root.join("sample_facts.bin")
    }

    /// `<root>/voicevox_engine_path.txt` — VOICEVOX engine の場所の設定。
    pub fn voicevox_engine_path_config(&self) -> PathBuf {
        self.root.join("voicevox_engine_path.txt")
    }

    /// `<root>/voicevox_engine_seen.json` — 最後に応答した VOICEVOX エンジンの版と歌手
    /// ([`crate::voicevox_engine_info`]。エンジンが応答する前に、合成キャッシュの鍵を作るのに使う)。
    pub fn voicevox_engine_seen(&self) -> PathBuf {
        self.root.join("voicevox_engine_seen.json")
    }
}

/// 検証用の起動 (`daw_gui --script` / `--smoke-test`) の per-user データ root。
///
/// これらは `cargo test` や agent の検証から起動され、**ユーザーが使っている daw_gui と
/// 同時に**走る。production の root を使うと、ユーザーの recent / recovery / app_config を
/// 読み書きし、未保存プロジェクトの取り込みキャッシュへテストの素材を置いていく
/// (実際に `import_cache` / `bounce_cache` にテストの残骸が溜まっていた)。
/// 起動ごとに一意な一時フォルダを root にし、drop で丸ごと消す (watchdog の
/// `process::exit` などで drop を通らなかった回は残る — 一時フォルダの下なので害は無い)。
///
/// 対象は `AppDirs` が持つ per-user 状態だけ。ログは終わった後に読めるよう [`AppDirs::check_logs_dir`] に残す。プラグイン DB、VOICEVOX の
/// エンジン設定 / 合成キャッシュは機械の設定 / 内容アドレスの共有物として従来どおり引く。
pub struct IsolatedAppDirs {
    dirs: AppDirs,
}

impl IsolatedAppDirs {
    /// `<temp>/daw_01_<label>_<uuid>/` を作る。
    pub fn create(label: &str) -> std::io::Result<Self> {
        let root = std::env::temp_dir()
            .join(format!("daw_01_{label}_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root)?;
        Ok(Self { dirs: AppDirs::under(root) })
    }

    pub fn dirs(&self) -> &AppDirs {
        &self.dirs
    }
}

impl Drop for IsolatedAppDirs {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_dir_all(self.dirs.root()) {
            tracing::warn!(error = %e, root = %self.dirs.root().display(), "isolated app data root を消せない");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derives_all_paths_under_root() {
        let root = Path::new("probe").join("daw_01");
        let dirs = AppDirs::under(&root);
        assert_eq!(dirs.root(), root);
        assert_eq!(dirs.recent(), root.join("recent.json"));
        assert_eq!(dirs.recent_saved(), root.join("recent_saved.json"));
        assert_eq!(dirs.recovery_dir(), root.join("recovery"));
        assert_eq!(dirs.window_state(), root.join("window_state.json"));
    }
}
