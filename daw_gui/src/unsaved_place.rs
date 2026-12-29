//! 未保存の文書の **素材の置き場** (`import_cache/<id>/` / `bounce_cache/<id>/`、
//! [`crate::media_dest::MediaPool::unsaved_dir`]) の持ち主と後始末。
//!
//! 持ち主の記録は 3 つで、どれも [`DocId`] で名前が決まる:
//! - **起動中**: 文書の [`UnsavedPlace`] が `recovery/<id>.lock` を OS のファイルロックで握っている。
//!   ほかの daw_gui (single-instance ゲートの効かない別セッション) の掃除は、ロックを
//!   取れない置き場を消さない。
//! - **落ちた後 / 終了で次の起動へ持ち越した後** (`handler::hold_over`): `recovery/<id>.autosave.daw` が
//!   残っている。復元した文書が id ごと引き継ぐ (`AppData::restore_recovery`)。
//! - **保存した後もまだ使っている間**: `recovery/<id>.used_by` に、この置き場を使う曲のファイルを並べる (「印」)。
//!   描画中で運べなかった / 運ぶのに失敗した / 保存の後に焼き上がった素材は置き場に残り、それを指す参照が
//!   曲のファイルや控えに書かれる。**書く前に印を付ける** ([`UnsavedPlace::mark`])。
//!   印のある置き場は、並んだ曲と控えを読み、どれも要らないと確かめられたときだけ消す ([`still_needed`])。
//!   その曲を次に開いた / 復元した文書が置き場を引き継ぎ (`AppData::take_over_marked_place`)、保存で bundle へ運ぶ。
//!
//! クリップになっていない録音 ([`common::audio_take::is_unfinished_take`]) だけは、持ち主がいなくても消さない。
//!
//! ほかの、どれも無い置き場は誰のものでもない。消す時機は、保存して中身が bundle へ移り、live / 履歴の
//! どれも指さなくなったとき (`AppData::release_unsaved_place_if_unreferenced`)、保存せずに閉じた /
//! 終了したとき (recovery ファイルと一緒に。次の起動へ持ち越す文書のものは残す)、recovery を破棄したとき、起動時に持ち主の記録が無い
//! ものを見つけたとき ([`sweep_orphans`])。
//!
//! 消し方は **直接削除** (ゴミ箱を経由しない)。消すのは、持ち主の記録が無いか、印の付いた曲と控えを全部読んで
//! 要らないと確かめた置き場だけ (推定では消さない)。bundle の未参照ファイルをゴミ箱へ送る
//! (`media_bundle::trash_files`) のは、ユーザーのプロジェクトフォルダの中身を「参照されていない」という推定で
//! 消すからで、事情が違う。

use std::fs;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use common::app_dirs::AppDirs;
use common::model::Song;
use common::recovery::{DocId, lock_path_for, recovery_path_for, used_by_path_for};

use crate::media_dest::MediaPool;

/// 1 つの文書が持つ未保存の置き場。`SongDoc` が文書と同じ寿命で持つ。
#[derive(Debug)]
pub struct UnsavedPlace {
    id: DocId,
    /// `Some` = このプロセスが置き場へ書いた / 引き継いだ (= 中身があり得る)。drop で OS の
    /// ロックは外れるが中身は消えない — 消すのは [`UnsavedPlace::release`] だけ。
    lock: Option<PlaceLock>,
    /// 付けたが、まだファイルに書けていない印。
    unwritten: Vec<Mark>,
}

/// 印の 1 件: 置き場の素材を使っている保存済みの曲。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mark {
    /// `Song::project_id`。同じ場所に別の曲が置かれたのを見分ける。0 (未採番。読むたびに違う番号が振られる) なら見分けない。
    pub project_id: u64,
    pub daw: PathBuf,
}

impl Mark {
    /// `<project_id> <path>` + NUL。path は生の byte 列 (UTF-8 とは限らず、改行も入りうる)。
    fn encode(&self) -> Vec<u8> {
        [self.project_id.to_string().as_bytes(), b" ", self.daw.as_os_str().as_bytes(), b"\0"].concat()
    }

    fn decode(bytes: &[u8]) -> io::Result<Self> {
        let invalid = || io::Error::new(io::ErrorKind::InvalidData, "broken mark of an unsaved media place");
        let space = bytes.iter().position(|b| *b == b' ').ok_or_else(invalid)?;
        let id = std::str::from_utf8(&bytes[..space]).ok().and_then(|id| id.parse().ok()).ok_or_else(invalid)?;
        Ok(Self { project_id: id, daw: std::ffi::OsString::from_vec(bytes[space + 1..].to_vec()).into() })
    }
}

/// `recovery/<id>.lock` の排他ロック。ハンドルを持っていること自体がロックで、drop で外れる。
#[derive(Debug)]
struct PlaceLock {
    held: fs::File,
}

/// 閉じるだけでなく **明示的に unlock する**。`flock` は open file description に付くので、別のスレッドが
/// 子プロセスを起こした瞬間 (fork / vfork から exec までの間) は子も同じ description を持っていて、close だけでは
/// その子が exec するまでロックが残る (直後に同じ id を引き継ぐと `Busy` になる)。`LOCK_UN` は description ごと外す。
impl Drop for PlaceLock {
    fn drop(&mut self) {
        if let Err(e) = self.held.unlock() {
            tracing::warn!(error = %e, "failed to unlock unsaved media place");
        }
    }
}

/// 置き場を使えなかった理由。
#[derive(Debug)]
pub enum ClaimError {
    /// 別の文書がこの id の置き場を使っている (同じ recovery を別の daw_gui が復元した、など)。
    Busy,
    Io(io::Error),
}

impl std::fmt::Display for ClaimError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Busy => f.write_str("このプロジェクトの素材置き場は、別のタブか別の daw_gui が使用中です"),
            Self::Io(e) => write!(f, "未保存プロジェクトの素材置き場を確保できません: {e}"),
        }
    }
}

impl std::error::Error for ClaimError {}

impl From<io::Error> for ClaimError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

impl Default for UnsavedPlace {
    fn default() -> Self {
        Self::new()
    }
}

impl UnsavedPlace {
    /// 新しい文書の置き場 (まだ何も作らない)。
    #[must_use]
    pub fn new() -> Self {
        Self { id: DocId::new(), lock: None, unwritten: Vec::new() }
    }

    /// autosave のファイル名と置き場の名前。
    #[must_use]
    pub fn id(&self) -> DocId {
        self.id
    }

    /// このプロセスがこの置き場へ書いた / 引き継いだまま、まだ消していないか (= 中身があり得る)。
    #[must_use]
    pub fn is_claimed(&self) -> bool {
        self.lock.is_some()
    }

    /// 置き場へ書く前に呼ぶ: このプロセスが使っていると記録する。2 回目以降は何もしない。
    pub fn claim(&mut self, dirs: &AppDirs) -> Result<(), ClaimError> {
        if self.lock.is_none() {
            self.lock = Some(PlaceLock::acquire(dirs, self.id)?);
        }
        Ok(())
    }

    /// 前からある置き場 `id` を使用中にして引き継ぐ (recovery `id` から復元する / 印のある曲を開く文書)。別の文書
    /// (別のプロセスかタブ) が先に使っていたら [`ClaimError::Busy`]。
    pub fn adopt(dirs: &AppDirs, id: DocId) -> Result<Self, ClaimError> {
        Ok(Self { id, lock: Some(PlaceLock::acquire(dirs, id)?), unwritten: Vec::new() })
    }

    /// 印を付ける: 保存済みの曲 (かその控え) が、この置き場の素材を指しうる。**それを書く前に呼ぶ**。戻り値は、新しく
    /// 付けたか (曲を書けなかったら [`Self::unmark`] で外す)。置き場を使っていなければ何もしない。書けなかった印は
    /// 覚えておき、次の機会に書く (それまで [`Self::release`] は消さない)。
    pub fn mark(&mut self, dirs: &AppDirs, mark: Mark) -> io::Result<bool> {
        if !self.is_claimed() {
            return Ok(false);
        }
        let new = !self.unwritten.contains(&mark) && !marks(dirs, self.id).is_ok_and(|m| m.contains(&mark));
        if new {
            self.unwritten.push(mark);
        }
        self.write_marks(dirs).map(|()| new)
    }

    /// まだ書けていない印を書く。
    fn write_marks(&mut self, dirs: &AppDirs) -> io::Result<()> {
        if self.unwritten.is_empty() {
            return Ok(());
        }
        let mut all = marks(dirs, self.id)?;
        all.extend(self.unwritten.iter().cloned());
        store_marks(dirs, self.id, &all)?;
        self.unwritten.clear();
        Ok(())
    }

    /// 付けた印を外す (曲のファイルを書けなかった)。
    pub fn unmark(&mut self, dirs: &AppDirs, mark: &Mark) {
        self.unwritten.retain(|m| m != mark);
        let removed = marks(dirs, self.id).and_then(|mut all| {
            all.retain(|m| m != mark);
            store_marks(dirs, self.id, &all)
        });
        if let Err(e) = removed {
            tracing::warn!(error = %e, id = %self.id, "failed to unmark an unsaved media place");
        }
    }

    /// 置き場を手放し、中身ごと消す。印の付いた曲がまだ要る ([`still_needed`]) か、印を書けていないなら、中身と印を残して
    /// ロックだけ外す — この文書はもう使わないので、以後は別の id になる。`written` は [`still_needed`] と同じ。
    /// 書いていなければ (= 置き場を作っていない) 何もしない。消した後にまた書くなら [`UnsavedPlace::claim`] が作り直す。
    pub fn release(&mut self, dirs: &AppDirs, written: Option<(&Path, &Song)>) {
        if !self.is_claimed() {
            return;
        }
        let marked = self.write_marks(dirs);
        if let Err(e) = &marked {
            tracing::error!(error = %e, id = %self.id, "cannot mark an unsaved media place; keeping it");
        }
        if marked.is_err() || still_needed(dirs, self.id, written) {
            *self = Self::new();
        } else if let Some(lock) = self.lock.take() {
            remove_place(dirs, self.id, lock);
        }
    }
}

impl PlaceLock {
    fn acquire(dirs: &AppDirs, id: DocId) -> Result<Self, ClaimError> {
        let dir = dirs.recovery_dir();
        fs::create_dir_all(&dir)?;
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path_for(&dir, id))?;
        match file.try_lock() {
            Ok(()) => Ok(Self { held: file }),
            Err(fs::TryLockError::WouldBlock) => Err(ClaimError::Busy),
            Err(fs::TryLockError::Error(e)) => Err(ClaimError::Io(e)),
        }
    }
}

/// 置き場 `id` の印。無ければ空。
pub fn marks(dirs: &AppDirs, id: DocId) -> io::Result<Vec<Mark>> {
    match fs::read(used_by_path_for(&dirs.recovery_dir(), id)) {
        Ok(bytes) => bytes.split(|b| *b == 0).filter(|m| !m.is_empty()).map(Mark::decode).collect(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

fn store_marks(dirs: &AppDirs, id: DocId, marks: &[Mark]) -> io::Result<()> {
    let path = used_by_path_for(&dirs.recovery_dir(), id);
    if !marks.is_empty() {
        return common::atomic_file::write_replace(&path, &marks.iter().flat_map(Mark::encode).collect::<Vec<u8>>());
    }
    match fs::remove_file(&path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// 印のある置き場の id。
pub fn marked_places(dirs: &AppDirs) -> Vec<DocId> {
    entries(&dirs.recovery_dir()).filter_map(|(name, _)| DocId::of_used_by_file(Path::new(&name))).collect()
}

/// 印の付いた曲のどれかが、ファイルか控えから、まだ置き場 `id` の素材を要るか。**確かめられない** (ファイルが
/// 見つからない・読めない・別の曲に替わっている、外付けのディスクが無い) なら要るとみなす。
/// `written` = いま書いたばかりの曲と中身 (読み直さない)。
fn still_needed(dirs: &AppDirs, id: DocId, written: Option<(&Path, &Song)>) -> bool {
    let marks = match marks(dirs, id) {
        Ok(marks) => marks,
        Err(e) => {
            tracing::warn!(error = %e, %id, "cannot read the marks of an unsaved media place; keeping it");
            return true;
        }
    };
    marks.iter().any(|Mark { project_id, daw }| {
        let Some(dir) = daw.parent() else { return true };
        let needs = |song: &Song| crate::media_bundle::needs_place(song, dir, dirs, id);
        let read = |path: &Path, needs: &dyn Fn(&Song) -> bool| match common::project::load_project(path) {
            Ok(loaded) => needs(&loaded.song),
            Err(e) => {
                tracing::warn!(error = %format!("{e:#}"), path = %path.display(), %id, "cannot tell whether this project needs an unsaved media place; keeping it");
                true
            }
        };
        let file_needs = |song: &Song| (*project_id != 0 && song.project_id != *project_id) || needs(song);
        let in_file = match written {
            Some((path, song)) if path == daw => file_needs(song),
            _ => read(daw, &file_needs),
        };
        let sidecar = common::recovery::sidecar_for(daw);
        in_file
            // フォルダを読めないと、控えが無いのか分からない。
            || fs::read_dir(dir).is_err()
            || (sidecar.exists() && read(&sidecar, &needs))
            || common::recovery::scan_kept_sidecars(daw).iter().any(|kept| read(kept, &needs))
    })
}

/// 置き場 `id` に残っている、クリップになっていない録音。
pub fn unfinished_takes(dirs: &AppDirs, id: DocId) -> Vec<PathBuf> {
    common::audio_take::unfinished_takes_in(&MediaPool::Samples.unsaved_dir(dirs, id))
}

/// ロックを握ったまま置き場と印とロックファイルを消し、最後に手放す。消せなかったもの (別の
/// スレッドがまだ開いている動画など) は残り、次の起動の [`sweep_orphans`] が拾う。[`unfinished_takes`] は残す。
fn remove_place(dirs: &AppDirs, id: DocId, lock: PlaceLock) {
    let takes = unfinished_takes(dirs, id);
    for dir in MediaPool::unsaved_dirs(dirs, id) {
        if !takes.iter().any(|t| t.starts_with(&dir)) {
            remove_logged(&dir, fs::remove_dir_all(&dir));
            continue;
        }
        for (name, is_dir) in entries(&dir) {
            let path = dir.join(name);
            if !takes.contains(&path) {
                remove_logged(&path, if is_dir { fs::remove_dir_all(&path) } else { fs::remove_file(&path) });
            }
        }
    }
    let marks = used_by_path_for(&dirs.recovery_dir(), id);
    remove_logged(&marks, fs::remove_file(&marks));
    let lock_file = lock_path_for(&dirs.recovery_dir(), id);
    remove_logged(&lock_file, fs::remove_file(&lock_file));
    drop(lock);
}

fn remove_logged(path: &Path, removed: io::Result<()>) {
    log_removal(path, removed, "unsaved media place");
}

/// `files` を消す。無ければ何もせず、消せなければログに出す。`what` はログの文言。
pub(crate) fn remove_files(files: &[PathBuf], what: &str) {
    for file in files {
        log_removal(file, fs::remove_file(file), what);
    }
}

fn log_removal(path: &Path, removed: io::Result<()>, what: &str) {
    match removed {
        Ok(()) => tracing::info!(path = %path.display(), "removed ({what})"),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => tracing::warn!(error = %e, path = %path.display(), "failed to remove ({what})"),
    }
}

/// どの文書も持っていない `id` の置き場を消す (recovery を破棄したとき / 起動時の掃除)。
/// recovery ファイルが残っている、別の持ち主がロックしている、印の付いた曲がまだ要るなら消さない。
/// 戻り値は、持ち主がいないのに残した、クリップになっていない録音。
pub fn remove_unowned(dirs: &AppDirs, id: DocId) -> Vec<PathBuf> {
    if recovery_path_for(&dirs.recovery_dir(), id).exists() {
        return Vec::new();
    }
    match PlaceLock::acquire(dirs, id) {
        Ok(lock) => {
            if still_needed(dirs, id, None) {
                tracing::info!(%id, "keeping an unsaved media place that a saved project still needs");
            } else {
                remove_place(dirs, id, lock);
            }
            unfinished_takes(dirs, id)
        }
        Err(ClaimError::Busy) => Vec::new(),
        Err(ClaimError::Io(e)) => {
            tracing::warn!(error = %e, %id, "cannot lock unsaved media place; leaving it");
            Vec::new()
        }
    }
}

/// 起動時: 持ち主の記録 (起動中の文書 `live` / recovery ファイル / ロック / 印) が無い置き場を消す。
/// 対象は id の名前を持つフォルダとロックファイルと印だけで、文書ごとに分ける前の版が直下に置いた
/// ファイルには触らない ([`AppDirs::import_cache_dir`] の doc)。戻り値は、持ち主のいない置き場に残した、クリップに
/// なっていない録音。
pub fn sweep_orphans(dirs: &AppDirs, live: &[DocId]) -> Vec<PathBuf> {
    let mut ids: Vec<DocId> = Vec::new();
    for pool in MediaPool::UNSAVED_ROOTS {
        ids.extend(
            entries(&pool.unsaved_root(dirs))
                .filter(|(_, is_dir)| *is_dir)
                .filter_map(|(name, _)| DocId::parse(&name)),
        );
    }
    ids.extend(
        entries(&dirs.recovery_dir())
            .filter(|(_, is_dir)| !*is_dir)
            .filter_map(|(name, _)| DocId::of_lock_file(Path::new(&name))),
    );
    ids.extend(marked_places(dirs));
    ids.sort_unstable();
    ids.dedup();
    ids.into_iter().filter(|id| !live.contains(id)).flat_map(|id| remove_unowned(dirs, id)).collect()
}

/// `dir` 直下の (名前, フォルダか)。読めなければ空。
fn entries(dir: &Path) -> impl Iterator<Item = (String, bool)> {
    fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|e| {
        let is_dir = e.file_type().ok()?.is_dir();
        Some((e.file_name().into_string().ok()?, is_dir))
    })
}
