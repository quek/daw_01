//! autosave の書き出しを UI スレッドの外で行う口 (process に 1 つ)。
//!
//! autosave は未保存の間 60 秒ごとに曲全体を serialize してディスクへ書く。plugin の state を含むので数 MB〜十数 MB に
//! なり、UI スレッドで書くと 20 ms 前後止まっていた (実際の曲で計測、2026-11-29)。UI スレッドは snapshot (曲の複製は
//! plugin の state を共有するので安い) を渡すだけにし、serialize・一時ファイルへの書き込み・ディスクへの確定は worker が
//! 行う。
//!
//! **公開 (rename) と削除は同じ鍵で順序付ける。** 保存 / 破棄 / 文書を閉じる / 終了は autosave を消すが、その直前に始まった
//! 書き込みが消した後に公開されると、保存済みの文書に古い autosave が残り、次の起動で復元を聞かれる (保存した作業の
//! 巻き戻し)。削除は必ず [`AutosaveWriter::remove`]、改名は [`AutosaveWriter::rename`] を通し、その path の世代を進める。worker は鍵を取ってから世代を
//! 確かめ、進んでいれば公開しない (一時ファイルは捨てる) — 削除の後には決して公開しない。鍵を持つのは世代の照合と
//! rename / 削除の間だけなので (重い書き込みと確定は鍵の外)、UI スレッドの削除が他の書き込みに長く待たされることは無い。
//!
//! process で 1 つなのは、守る対象 (path ごとのファイル) が process で共有だから (タブごとに持つと別のタブの文書を閉じる
//! 削除と順序付けられない)。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, LazyLock, Mutex, MutexGuard};
use std::time::Instant;

use common::atomic_file::PendingFile;
use common::model::{Song, ViewState};

#[derive(Default)]
struct State {
    /// path ごとの世代。削除と改名で 1 進む。worker は仕事を出した時点の値と比べる。
    generation: HashMap<PathBuf, u64>,
    /// 書いている最中の path (同じ path へ 2 本目を出さない) と、その間に頼まれた分。worker が書き終わったら続けて書く
    /// (最後に頼まれたものだけ)。
    in_flight: HashMap<PathBuf, Option<Job>>,
}

/// 書く中身 ([`crate::state::AppData::autosave_content`])。
#[derive(Default)]
pub struct AutosaveContent {
    pub song: Song,
    pub view: ViewState,
    /// 公開したら消すファイル (控えに載るまで残しておく録音の名前。[`crate::state::UnwrittenTake`])。
    pub release: Vec<PathBuf>,
}

/// 1 回ぶんの書き出し。
struct Job {
    /// 頼まれた時点の `path` の世代。
    generation: u64,
    content: AutosaveContent,
}

impl State {
    /// `path` にこれまで頼まれた書き込みを、公開させない。
    fn supersede(&mut self, path: &Path) {
        *self.generation.entry(path.to_path_buf()).or_insert(0) += 1;
        if let Some(next) = self.in_flight.get_mut(path) {
            *next = None;
        }
    }
}

pub struct AutosaveWriter {
    state: Mutex<State>,
    idle: Condvar,
}

static WRITER: LazyLock<AutosaveWriter> =
    LazyLock::new(|| AutosaveWriter { state: Mutex::new(State::default()), idle: Condvar::new() });

/// process に 1 つの writer。
pub fn writer() -> &'static AutosaveWriter {
    &WRITER
}

/// 書いている最中の印。worker が終わる (panic を含む) と必ず外す — 外し損ねるとその path の autosave が以後ずっと
/// 出せなくなる。
struct InFlight {
    writer: &'static AutosaveWriter,
    path: PathBuf,
    /// もう外した ([`Self::next`])。直後に始まった別の書き込みの印を、drop で外さない。
    cleared: bool,
}

impl InFlight {
    fn new(writer: &'static AutosaveWriter, path: PathBuf) -> Self {
        Self { writer, path, cleared: false }
    }

    /// 書いている間に頼まれた分。無ければ、同じ鍵の中で印を外す (外す直前に頼まれた分を取りこぼさない)。
    fn next(&mut self) -> Option<Job> {
        let mut st = self.writer.lock();
        let job = st.in_flight.get_mut(&self.path).and_then(Option::take);
        if job.is_none() {
            st.in_flight.remove(&self.path);
            self.cleared = true;
            self.writer.idle.notify_all();
        }
        job
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        if self.cleared {
            return;
        }
        // [`Self::next`] を通らずに終わった ([`AutosaveWriter::write_now`] / panic)。
        self.writer.lock().in_flight.remove(&self.path);
        self.writer.idle.notify_all();
    }
}

impl AutosaveWriter {
    fn lock(&self) -> MutexGuard<'_, State> {
        // 鍵の中の更新は 1 つの代入で完結するので、他の thread の panic で毒されても中身は壊れていない。
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn generation_of(st: &State, path: &Path) -> u64 {
        st.generation.get(path).copied().unwrap_or(0)
    }

    /// `content` を `path` へ書く仕事を worker に出す。同じ `path` を書いている最中なら、終わってから書く。`false` = 出せなかった。
    /// 結果はログに出す (UI へは返さない — 失敗しても次の 60 秒でもう一度書く)。
    pub fn spawn_write(&'static self, path: PathBuf, content: AutosaveContent) -> bool {
        let first = {
            let mut st = self.lock();
            let job = Job { generation: Self::generation_of(&st, &path), content };
            if let Some(next) = st.in_flight.get_mut(&path) {
                *next = Some(job);
                return true;
            }
            st.in_flight.insert(path.clone(), None);
            job
        };
        let mut mark = InFlight::new(self, path);
        let spawned = std::thread::Builder::new().name("autosave".into()).spawn(move || {
            let mut next = Some(first);
            while let Some(job) = next {
                match self.write_unless_removed(&mark.path, job) {
                    Ok(true) => tracing::info!(path = %mark.path.display(), "autosaved"),
                    Ok(false) => tracing::info!(path = %mark.path.display(), "autosave dropped (removed while writing)"),
                    Err(e) => tracing::warn!(error = ?e, path = %mark.path.display(), "autosave failed"),
                }
                next = mark.next();
            }
        });
        // thread を作れなかった (資源切れ): 渡した印は閉包と一緒に戻らず drop 済みなので、書いている最中の記録も外れている。
        if let Err(e) = spawned {
            tracing::warn!(error = ?e, "failed to start the autosave thread");
            return false;
        }
        true
    }

    /// `content` を `path` へ、呼んだスレッドで書き切る (終了時の持ち越し: 書けたかを呼び出し側が見て、
    /// 書けなければユーザーに聞く)。同じ `path` を書いている最中なら、それが終わるのを待ってから書く (その次に
    /// 頼まれていた分は、この中身より古いので捨てる)。
    pub fn write_now(&'static self, path: &Path, content: AutosaveContent) -> anyhow::Result<()> {
        let generation = {
            let mut st = self.lock();
            while let Some(next) = st.in_flight.get_mut(path) {
                *next = None;
                st = self.idle.wait(st).unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            st.in_flight.insert(path.to_path_buf(), None);
            Self::generation_of(&st, path)
        };
        let _mark = InFlight::new(self, path.to_path_buf());
        anyhow::ensure!(self.write_unless_removed(path, Job { generation, content })?, "removed while writing");
        Ok(())
    }

    /// serialize → 一時ファイルへ書いて確定 (鍵の外) → 鍵の中で世代を照合して公開。公開したら `release` を消して `Ok(true)`、
    /// 書いている間に消された (世代が進んだ) なら公開せずに `Ok(false)` (一時ファイルは drop で消える)。
    fn write_unless_removed(&self, path: &Path, Job { generation, content }: Job) -> anyhow::Result<bool> {
        let json = common::project::serialize_project(content.song, Some(&content.view))?;
        let pending = PendingFile::new(path);
        std::fs::write(pending.path(), json.as_bytes())?;
        pending.sync()?;
        let st = self.lock();
        if Self::generation_of(&st, path) != generation {
            return Ok(false);
        }
        pending.publish_replace()?;
        drop(st);
        crate::unsaved_place::remove_files(&content.release, "take name kept until the autosave");
        Ok(true)
    }

    /// `path` の autosave を消す。公開と同じ鍵の中で世代を進めるので、消す前に出た書き込みが後から公開することは
    /// 無い。消したら `Ok(true)`、もともと無ければ `Ok(false)`。
    pub fn remove(&self, path: &Path) -> std::io::Result<bool> {
        let mut st = self.lock();
        st.supersede(path);
        match std::fs::remove_file(path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// `from` を `to` へ改名する (あれば置き換える)。[`Self::remove`] と同じ鍵の中で両方の世代を進めるので、改名の前に
    /// 出た書き込みが、後から `from` を作り直すことも `to` を上書きすることも無い。
    pub fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        let mut st = self.lock();
        for path in [from, to] {
            st.supersede(path);
        }
        std::fs::rename(from, to)
    }

    /// 書きかけの autosave が全部終わるまで待つ (終了時: 書きかけの一時ファイルを残さない / test: 書いた結果を読む)。
    pub fn wait_idle(&self) {
        let mut st = self.lock();
        while !st.in_flight.is_empty() {
            st = self.idle.wait(st).unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    /// [`Self::wait_idle`] を `deadline` まで。全部終わっていれば `true`。
    pub fn wait_idle_until(&self, deadline: Instant) -> bool {
        let left = deadline.saturating_duration_since(Instant::now());
        let idle = self.idle.wait_timeout_while(self.lock(), left, |st| !st.in_flight.is_empty());
        idle.unwrap_or_else(std::sync::PoisonError::into_inner).0.in_flight.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 書きかけの autosave を消したら、書き込みがどちらの順で終わっても後に残らない (先に公開されれば消し、
    /// 消すのが先なら公開しない)。保存済みの文書に古い autosave が残ると、次の起動で復元を聞かれる。一時ファイルも残さない。
    #[test]
    fn 書いている最中に消した_autosave_は残らない() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..20 {
            let path = dir.path().join(format!("p{i}.autosave.daw"));
            assert!(writer().spawn_write(path.clone(), AutosaveContent::default()));
            writer().remove(&path).unwrap();
            writer().wait_idle();
            assert!(!path.exists(), "消した後に書き戻した: {}", path.display());
        }
        // 改名した先へも、書きかけが後から公開しない。元の名前も作り直さない。
        for i in 0..20 {
            let (from, to) = (dir.path().join(format!("f{i}.autosave.daw")), dir.path().join(format!("t{i}.autosave.daw")));
            std::fs::write(&from, b"renamed").unwrap();
            assert!(writer().spawn_write(to.clone(), AutosaveContent::default()));
            writer().rename(&from, &to).unwrap();
            writer().wait_idle();
            assert_eq!(std::fs::read(&to).unwrap(), b"renamed");

            assert!(writer().spawn_write(to.clone(), AutosaveContent::default()));
            writer().rename(&to, &from).unwrap();
            writer().wait_idle();
            assert!(!to.exists(), "改名した後に元の名前へ書き戻した");
        }
        // 消していなければ書く。
        let kept = dir.path().join("kept.autosave.daw");
        assert!(writer().spawn_write(kept.clone(), AutosaveContent::default()));
        writer().wait_idle();
        assert!(common::project::load_project(&kept).is_ok());
        let partials = std::fs::read_dir(dir.path())
            .unwrap()
            .filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().ends_with(common::atomic_file::PARTIAL_SUFFIX))
            .count();
        assert_eq!(partials, 0, "一時ファイルを残した");
    }

    /// 書いている最中に頼まれた分も、書き終わったら書く (最後に頼まれた中身が残る)。
    #[test]
    fn 書いている最中に頼んだ分も書く() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..20 {
            let path = dir.path().join(format!("p{i}.autosave.daw"));
            for bpm in [101.0, 102.0, 103.0] {
                assert!(writer().spawn_write(path.clone(), AutosaveContent { song: Song { bpm, ..Song::default() }, ..AutosaveContent::default() }));
            }
            writer().wait_idle();
            assert_eq!(common::project::load_project(&path).unwrap().song.bpm, 103.0);
        }
    }
}
