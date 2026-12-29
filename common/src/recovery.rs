//! Autosave & crash-recovery file management.
//!
//! Two storage strategies live side by side:
//!
//! - **Sidecar**: 保存済みプロジェクト (`<file>.daw`) を編集中の autosave は
//!   `<file>.daw.autosave.daw` に書く。 元ファイル名で復元できる。
//!   開いたときに見つかった (= 前回落ちた) 控えは、復元か破棄を選ぶまで `<file>.daw.<id>.autosave.daw`
//!   ([`kept_sidecar_for`]) に退避する。同じ名前のままだと、開いた文書の autosave / 保存 / 終了が上書き・削除する。
//! - **Recovery dir**: まだ Save されていないプロジェクトの autosave は
//!   `~/.local/share/daw_01/recovery/<session_uuid>.autosave.daw` に書く。
//!   復元時は新規プロジェクト扱い (file_path=None) で、 ユーザーが Save As で
//!   名前を付ける運用。
//!
//! 起動時に recovery dir + (Open 時に) sidecar を scan して候補を modal に
//! 出し、 「復元 / 破棄」 を選んでもらう。
//!
//! 一度も保存していないプロジェクトは、終了のときに保存を聞かずに recovery dir へ書いて持ち越す。
//! 持ち越した id の一覧 ([`write_held_over`]) にあるものは、次の起動で聞かずに開き直す。

use std::path::{Path, PathBuf};

const AUTOSAVE_SUFFIX: &str = ".autosave.daw";
const LOCK_SUFFIX: &str = ".lock";
const USED_BY_SUFFIX: &str = ".used_by";
const HELD_OVER_FILE: &str = "held_over.txt";
const QUIT_NOTES_FILE: &str = "quit_notes.txt";

/// 未保存の文書を per-user データフォルダの中で識別する id (uuid v4)。
///
/// 1 つの id が、その文書の **autosave** (`recovery/<id>.autosave.daw`)、**素材の置き場**
/// (`import_cache/<id>/` / `bounce_cache/<id>/`、`daw_gui::unsaved_place`)、置き場の
/// **使用中ロック** (`recovery/<id>.lock`)、保存した後もその置き場を使う曲の **印**
/// (`recovery/<id>.used_by`) の名前をそろえる。recovery から復元した文書と、印のある曲を開いた文書は
/// id を引き継ぐので、それまでに取り込んだ素材の置き場もそのまま自分のものになる。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize)]
#[serde(into = "String", try_from = "String")]
pub struct DocId(uuid::Uuid);

impl DocId {
    #[must_use]
    pub fn new() -> Self {
        Self(uuid::Uuid::new_v4())
    }

    /// ファイル / フォルダ名から読む。**書き出す形 (hyphenated 小文字) と一字一句同じ**名前だけを
    /// 受ける — 名前をそのままパスへ繋ぐので、`.` / `..` や別表記 (`{...}` / 大文字) を id として
    /// 通すと、掃除が置き場の親や別のフォルダを指してしまう。
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        let id = uuid::Uuid::try_parse(name).ok().map(Self)?;
        (id.to_string() == name).then_some(id)
    }

    /// recovery dir の `<id>.autosave.daw` の id。sidecar (`<file>.daw.autosave.daw`) は `None`。
    #[must_use]
    pub fn of_recovery_file(autosave: &Path) -> Option<Self> {
        Self::of_file(autosave, AUTOSAVE_SUFFIX)
    }

    /// `recovery/<id>.lock` の id。
    #[must_use]
    pub fn of_lock_file(lock: &Path) -> Option<Self> {
        Self::of_file(lock, LOCK_SUFFIX)
    }

    /// `recovery/<id>.used_by` の id。
    #[must_use]
    pub fn of_used_by_file(used_by: &Path) -> Option<Self> {
        Self::of_file(used_by, USED_BY_SUFFIX)
    }

    fn of_file(path: &Path, suffix: &str) -> Option<Self> {
        Self::parse(path.file_name()?.to_str()?.strip_suffix(suffix)?)
    }
}

impl From<DocId> for String {
    fn from(id: DocId) -> Self {
        id.to_string()
    }
}

impl TryFrom<String> for DocId {
    type Error = String;
    fn try_from(s: String) -> Result<Self, String> {
        Self::parse(&s).ok_or_else(|| format!("invalid id: {s}"))
    }
}

impl Default for DocId {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Display for DocId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.hyphenated().fmt(f)
    }
}

/// recovery dir を `create_dir_all` で作る。 `dir` は呼び出し側が
/// [`crate::app_dirs::AppDirs::recovery_dir`] から解決して渡す。
pub fn ensure_recovery_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)
}

/// `file` (`<file>.daw`) の、復元か破棄をまだ選んでいない退避済みの控え ([`kept_sidecar_for`])。古い順。
/// `file` の名前から探すので、`.DAW` や UTF-8 でない名前のファイルの控えも見つける。
pub fn scan_kept_sidecars(file: &Path) -> Vec<PathBuf> {
    let (Some(dir), Some(own)) = (file.parent(), file.file_name()) else {
        return Vec::new();
    };
    let own = own.as_encoded_bytes();
    // 名前だけの相対 path の親は空文字列で、そのままでは開けない。
    let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
    let mut kept: Vec<PathBuf> = scan_autosaves(dir, |name| {
        name.as_encoded_bytes()
            .strip_prefix(own)
            .and_then(|rest| rest.strip_prefix(b"."))
            .and_then(|rest| rest.strip_suffix(AUTOSAVE_SUFFIX.as_bytes()))
            .and_then(|id| std::str::from_utf8(id).ok())
            .is_some_and(|id| DocId::parse(id).is_some())
    })
    .into_iter()
    .filter_map(|p| Some(file.with_file_name(p.file_name()?)))
    .collect();
    kept.sort_by_cached_key(|p| (std::fs::metadata(p).and_then(|m| m.modified()).ok(), p.clone()));
    kept
}

/// `dir` 内の `*.autosave.daw` を列挙。 ディレクトリが無ければ空 vec。
/// I/O エラーは tracing::warn! で記録した上で空 vec を返し、起動シーケンスを止めない。
/// `NotFound` (初回起動で recovery dir 未作成) は警告対象外。
pub fn scan_recovery_files(dir: &Path) -> Vec<PathBuf> {
    scan_autosaves(dir, |name| name.to_str().is_some_and(|n| n.ends_with(AUTOSAVE_SUFFIX)))
}

/// `dir` 直下の、名前が `wanted` に合うファイル。
fn scan_autosaves(dir: &Path, wanted: impl Fn(&std::ffi::OsStr) -> bool) -> Vec<PathBuf> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            tracing::warn!(error = ?e, dir = ?dir, "recovery dir read failed");
            return Vec::new();
        }
    };
    let mut out = Vec::new();
    for e in entries {
        let entry = match e {
            Ok(entry) => entry,
            Err(e) => {
                tracing::warn!(error = ?e, dir = ?dir, "recovery dir entry read failed");
                continue;
            }
        };
        let p = entry.path();
        if p.file_name().is_some_and(&wanted) && p.is_file() {
            out.push(p);
        }
    }
    out
}

/// 未保存の文書 `id` の recovery file path (`dir / "<id>.autosave.daw"`)。
/// `dir` は呼び出し側が [`crate::app_dirs::AppDirs::recovery_dir`] から渡す。
pub fn recovery_path_for(dir: &Path, id: DocId) -> PathBuf {
    dir.join(format!("{id}{AUTOSAVE_SUFFIX}"))
}

/// 未保存の文書 `id` の素材の置き場を使用中と示すロックファイル (`dir / "<id>.lock"`)。
pub fn lock_path_for(dir: &Path, id: DocId) -> PathBuf {
    dir.join(format!("{id}{LOCK_SUFFIX}"))
}

/// 置き場 `id` を使っている保存済みの曲の一覧 (`dir / "<id>.used_by"`、`daw_gui::unsaved_place`)。
pub fn used_by_path_for(dir: &Path, id: DocId) -> PathBuf {
    dir.join(format!("{id}{USED_BY_SUFFIX}"))
}

/// `<file>.daw` に対する sidecar autosave path (`<file>.daw.autosave.daw`)。
pub fn sidecar_for(file: &Path) -> PathBuf {
    let mut s = file.as_os_str().to_os_string();
    s.push(AUTOSAVE_SUFFIX);
    PathBuf::from(s)
}

/// `<file>.daw` の控えを退避する新しい path (`<file>.daw.<id>.autosave.daw`)。
pub fn kept_sidecar_for(file: &Path) -> PathBuf {
    let mut s = file.as_os_str().to_os_string();
    s.push(format!(".{}{AUTOSAVE_SUFFIX}", DocId::new()));
    PathBuf::from(s)
}

/// 終了時に「次の起動で開き直す」と決めた未保存の文書の一覧 (`dir / "held_over.txt"`)。1 行に 1 つの
/// [`DocId`]、タブの並び順。中身の実体は各 id の recovery file で、これは **落ちた後の残りと区別する印**
/// (一覧にある id は聞かずに開き直し、無い recovery file は復元するかを聞く)。
fn held_over_path(dir: &Path) -> PathBuf {
    dir.join(HELD_OVER_FILE)
}

/// 開き直す文書の一覧を書く。空なら何も書かない (前の一覧を消すのは [`take_held_over`] だけ)。
pub fn write_held_over(dir: &Path, ids: &[DocId]) -> std::io::Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    std::fs::create_dir_all(dir)?;
    let text: String = ids.iter().map(|id| format!("{id}\n")).collect();
    crate::atomic_file::write_replace(&held_over_path(dir), text.as_bytes())
}

/// 開き直す文書の一覧を読んで消す (1 回の起動で 1 度だけ使う — 開き直した後に落ちたら、残っている
/// recovery file は「落ちた後の残り」として聞く)。無ければ空。
pub fn take_held_over(dir: &Path) -> Vec<DocId> {
    take_text(&held_over_path(dir)).lines().filter_map(DocId::parse).collect()
}

/// 終了のときに見せられなかった知らせ (1 行に 1 つ) を、次の起動のために書く。空なら何も書かない。
pub fn write_quit_notes(dir: &Path, notes: &[String]) -> std::io::Result<()> {
    if notes.is_empty() {
        return Ok(());
    }
    std::fs::create_dir_all(dir)?;
    crate::atomic_file::write_replace(&dir.join(QUIT_NOTES_FILE), notes.join("\n").as_bytes())
}

/// 前回の終了の知らせを読んで消す。
pub fn take_quit_notes(dir: &Path) -> Vec<String> {
    take_text(&dir.join(QUIT_NOTES_FILE)).lines().map(str::to_owned).collect()
}

/// ファイルを読んで消す。無ければ (読めなければ) 空。
fn take_text(path: &Path) -> String {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return String::new(),
        Err(e) => {
            tracing::warn!(error = ?e, path = %path.display(), "failed to read a file left by the last quit");
            return String::new();
        }
    };
    if let Err(e) = std::fs::remove_file(path) {
        tracing::warn!(error = ?e, path = %path.display(), "failed to remove a file left by the last quit");
    }
    text
}

/// path が autosave file (suffix 一致) かどうかを判定する helper。
pub fn is_autosave_file(p: &Path) -> bool {
    p.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.ends_with(AUTOSAVE_SUFFIX))
}

/// recovery file が「sidecar 形式」 (`<file>.daw.autosave.daw`) なら、 元の
/// `<file>.daw` を返す (退避した `<file>.daw.<id>.autosave.daw` も同じ)。 recovery_dir 内の単独 file (`<uuid>.autosave.daw`)
/// なら `None` (= 新規プロジェクト扱いで開く)。
pub fn original_file_for_sidecar(autosave: &Path) -> Option<PathBuf> {
    // 拡張子を 1 つずつ外す (UTF-8 でない名前もそのまま扱える)。
    let without = |name: &Path, ext: &str| {
        name.extension().is_some_and(|e| e == ext).then(|| name.file_stem().map(PathBuf::from)).flatten()
    };
    let name = without(Path::new(autosave.file_name()?), "daw")?;
    let name = without(&name, "autosave")?;
    let kept_id = name.extension().and_then(|e| e.to_str()).and_then(DocId::parse);
    let name = if kept_id.is_some() { PathBuf::from(name.file_stem()?) } else { name };
    // recovery_dir の単独 file は ".daw" で終わらない uuid 文字列。
    name.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("daw"))
        .then(|| autosave.with_file_name(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidecar_appends_suffix() {
        let s = sidecar_for(Path::new("song.daw"));
        assert_eq!(s, PathBuf::from("song.daw.autosave.daw"));
    }

    #[test]
    fn is_autosave_detects_suffix() {
        assert!(is_autosave_file(Path::new("x.daw.autosave.daw")));
        assert!(is_autosave_file(Path::new(
            "abc-123.autosave.daw"
        )));
        assert!(!is_autosave_file(Path::new("x.daw")));
    }

    #[test]
    fn original_for_sidecar_extracts_daw() {
        let orig = original_file_for_sidecar(Path::new(
            "/proj/song.daw.autosave.daw",
        ));
        assert_eq!(
            orig,
            Some(PathBuf::from("/proj/song.daw"))
        );
    }

    /// 退避した控えは元の `.daw` に結び付き、隣の別のファイルの控えや autosave 本体とは混ざらない。
    #[test]
    fn kept_sidecars_belong_to_their_file_only() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("song.daw");
        let kept = kept_sidecar_for(&file);
        assert_eq!(original_file_for_sidecar(&kept), Some(file.clone()));
        assert_eq!(DocId::of_recovery_file(&kept), None);
        for p in [&kept, &sidecar_for(&file), &kept_sidecar_for(&dir.path().join("other.daw"))] {
            std::fs::write(p, b"{}").unwrap();
        }
        assert_eq!(scan_kept_sidecars(&file), vec![kept]);

        let upper = dir.path().join("LOUD.DAW");
        let kept = kept_sidecar_for(&upper);
        std::fs::write(&kept, b"{}").unwrap();
        assert_eq!(original_file_for_sidecar(&kept), Some(upper.clone()));
        assert_eq!(scan_kept_sidecars(&upper), vec![kept]);
    }

    #[test]
    fn original_for_recovery_dir_uuid_returns_none() {
        let orig = original_file_for_sidecar(Path::new(
            "/appdata/recovery/abc-uuid.autosave.daw",
        ));
        assert!(orig.is_none());
    }

    #[test]
    fn recovery_and_lock_paths_round_trip_the_doc_id() {
        let dir = Path::new("/appdata/daw_01/recovery");
        let id = DocId::new();
        assert_eq!(DocId::of_recovery_file(&recovery_path_for(dir, id)), Some(id));
        assert_eq!(DocId::of_lock_file(&lock_path_for(dir, id)), Some(id));
        assert_eq!(DocId::of_recovery_file(Path::new("/proj/song.daw.autosave.daw")), None);
    }

    /// 名前をそのままパスへ繋ぐので、書き出す形以外は id として受けない。
    #[test]
    fn doc_id_rejects_names_that_are_not_its_own_spelling() {
        let id = DocId::new();
        assert_eq!(DocId::parse(&id.to_string()), Some(id));
        for bad in [
            String::new(),
            ".".into(),
            "..".into(),
            id.to_string().to_uppercase(),
            format!("{{{id}}}"),
            id.to_string().replace('-', ""),
        ] {
            assert_eq!(DocId::parse(&bad), None, "{bad:?}");
        }
        assert_eq!(DocId::of_recovery_file(Path::new("..autosave.daw")), None);
    }
}
