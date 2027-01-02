//! フォルダの中身が変わったのを知る (inotify)。
//!
//! 見張りは**読む前に**付ける ([`FolderWatch::add`] を、走査が各フォルダを読む直前に呼ぶ)。読んだ後に付けると、その間に
//! 増えたファイルを取りこぼす。ほかの機械が NAS に書いた変化は届かない (Linux の inotify は、この機械の変化だけを知らせる)。

use std::ffi::{CString, OsStr};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::time::{Duration, Instant};

const WHAT: u32 = libc::IN_CREATE
    | libc::IN_DELETE
    | libc::IN_MOVED_FROM
    | libc::IN_MOVED_TO
    | libc::IN_CLOSE_WRITE
    | libc::IN_DELETE_SELF
    | libc::IN_MOVE_SELF
    | libc::IN_ONLYDIR;

/// 続けて変わっている間は待つ (大きなコピーの途中で何度も読み直さない)。
const QUIET: Duration = Duration::from_secs(1);
/// 変わり続けていても、これだけ経ったら 1 度知らせる。
const LONGEST: Duration = Duration::from_secs(15);

#[derive(Debug)]
pub struct FolderWatch {
    fd: OwnedFd,
    /// 見張りの上限 (`fs.inotify.max_user_watches`) に当たった。
    full: bool,
}

impl FolderWatch {
    pub fn new() -> io::Result<Self> {
        // SAFETY: 引数は flag だけ。返った fd は、負でなければこの関数だけが持っている。
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: 上で開いたばかりの、ほかに持ち主のいない fd。
        Ok(Self { fd: unsafe { OwnedFd::from_raw_fd(fd) }, full: false })
    }

    pub fn add(&mut self, dir: &Path) {
        let Ok(path) = CString::new(dir.as_os_str().as_bytes()) else { return };
        if self.full {
            return;
        }
        // SAFETY: `fd` は開いている inotify、`path` は呼び出しの間生きている NUL 終端の文字列。
        if unsafe { libc::inotify_add_watch(self.fd.as_raw_fd(), path.as_ptr(), WHAT) } < 0 {
            let e = io::Error::last_os_error();
            self.full = e.raw_os_error() == Some(libc::ENOSPC);
            tracing::warn!(error = %e, dir = %dir.display(), "folder is not watched");
        }
    }

    /// `matters` な名前のもの (フォルダは全部) が変わって、落ち着くまで待つ。`false` = `keep_going` がやめさせた。
    pub fn wait(&self, matters: &dyn Fn(&Path) -> bool, keep_going: &dyn Fn() -> bool) -> bool {
        let (mut first, mut last): (Option<Instant>, Option<Instant>) = (None, None);
        loop {
            if !keep_going() {
                return false;
            }
            if self.ready(QUIET / 2) && self.read(matters) {
                last = Some(Instant::now());
                first = first.or(last);
            }
            if last.is_some_and(|t| t.elapsed() >= QUIET) || first.is_some_and(|t| t.elapsed() >= LONGEST) {
                return true;
            }
        }
    }

    fn ready(&self, wait: Duration) -> bool {
        let mut p = libc::pollfd { fd: self.fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: `p` は 1 つだけの pollfd で、呼び出しの間生きている。
        unsafe { libc::poll(&raw mut p, 1, i32::try_from(wait.as_millis()).unwrap_or(1)) > 0 }
    }

    /// 溜まっている知らせを読み切る。`matters` なものが 1 つでもあったか。
    fn read(&self, matters: &dyn Fn(&Path) -> bool) -> bool {
        let mut buffer = [0u8; 16 * 1024];
        let mut any = false;
        loop {
            // SAFETY: `buffer` の長さをそのまま渡している。
            let got = unsafe { libc::read(self.fd.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len()) };
            let Some(events) = usize::try_from(got).ok().filter(|n| *n > 0).and_then(|n| buffer.get(..n)) else { return any };
            any |= changes(events).any(|(mask, name)| {
                // 溢れた・フォルダごと消えた (名前が付かない) ときは、何が変わったか分からない。
                mask & (libc::IN_ISDIR | libc::IN_Q_OVERFLOW | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF | libc::IN_UNMOUNT) != 0
                    || mask & libc::IN_IGNORED == 0 && matters(name)
            });
        }
    }
}

/// `struct inotify_event` の並び: wd, mask, cookie, len (4 バイトずつ) と、NUL で埋めた `len` バイトの名前。
fn changes(mut bytes: &[u8]) -> impl Iterator<Item = (u32, &Path)> {
    std::iter::from_fn(move || {
        let word = |i: usize| Some(u32::from_ne_bytes(*bytes.get(i * 4..)?.first_chunk()?));
        let (mask, len) = (word(1)?, word(3)? as usize);
        let end = len.checked_add(16)?;
        let name = bytes.get(16..end)?;
        bytes = &bytes[end..];
        let name = name.split(|b| *b == 0).next().unwrap_or_default();
        Some((mask, Path::new(OsStr::from_bytes(name))))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 使うファイルの変化だけを_落ち着いてから知らせる() {
        let dir = tempfile::tempdir().unwrap();
        let mut watch = FolderWatch::new().unwrap();
        watch.add(dir.path());
        let wav = |p: &Path| p.extension().is_some_and(|e| e == "wav");
        let soon = |secs: f32| {
            let until = Instant::now() + Duration::from_secs_f32(secs);
            move || Instant::now() < until
        };
        std::fs::write(dir.path().join("memo.txt"), b"x").unwrap();
        assert!(!watch.wait(&wav, &soon(1.6)), "関係の無いファイルで知らせた");
        std::fs::write(dir.path().join("a.wav"), b"x").unwrap();
        let began = Instant::now();
        assert!(watch.wait(&wav, &soon(10.0)));
        assert!(began.elapsed() >= QUIET);
        std::fs::create_dir(dir.path().join("new")).unwrap();
        assert!(watch.wait(&wav, &soon(10.0)), "増えたフォルダ");
    }
}
