//! Named shared-memory region (cross-process) の RAII wrapper。
//!
//! POSIX `shm_open` + `mmap`。名前は `/dev/shm` に残り続けるので、**作成者が drop で `shm_unlink` する** — 作成者が
//! 閉じたら名前は消え、map 済みの領域は握り手が munmap するまで生きる。名前は世代入りで作り直しごとに変わるので、
//! unlink しないと作り直すたびに `/dev/shm` にエントリ (とその実メモリ) が溜まる。プロセスが異常終了した (drop が
//! 走らない) 分は [`reclaim_orphans`] が各プロセスの起動時に回収する — 放っておくと再起動まで tmpfs のメモリを
//! 持ち続け、pid が再利用されたときに同じ名前の `create` (O_EXCL) が失敗する。
//!
//! `create` は「新規作成のみ、既存名なら失敗」。
//! `open` は既存 region への attach + 実サイズが `min_size` 以上であることの検証まで行う。
//!
//! # 呼び出し側の責務: 名前を再利用しない
//!
//! 上の「既存名なら失敗」は**緩めてはならない** (既存名に相乗りすると、他プロセスが
//! まだ旧世代として読み書きしている領域を新世代が上書きする)。裏返しとして、`create`
//! に渡す名前は **1 回のリソース生成につき 1 回限り**でなければならない — 握り手が手放す時刻に上限は無いので、
//! 再利用される id (device_id 等) を名前にすると、作り直した世代と前の世代の持ち主が重なって create が失敗したり、
//! 遅れて `open` した相手が別の世代を掴んだりする。
//! 命名契約の詳細と現行の適用状況は [`crate::plugin_ref`] の module doc を参照。

use std::collections::BTreeMap;
use std::ffi::CString;
use std::fs::File;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use anyhow::{Context, Result};

pub struct NamedShmem {
    ptr: *mut u8,
    len: usize,
    /// 作成者だけが持つ名前 (drop で `shm_unlink` する)。open 側は `None`。
    owned_name: Option<CString>,
}

/// POSIX shm 名は先頭 `/` 必須 (shm_open(3))。呼び出し側はプレーンな名前 (`daw_01_audio_<pid>` 等) を渡し、
/// ここで付ける。
fn shm_name(name: &str) -> Result<CString> {
    CString::new(format!("/{name}")).with_context(|| format!("shm name {name}"))
}

fn last_errno(op: &str, name: &str) -> anyhow::Error {
    anyhow::Error::new(std::io::Error::last_os_error()).context(format!("{op} {name}"))
}

impl NamedShmem {
    pub fn create(name: &str, size: usize) -> Result<Self> {
        let cname = shm_name(name)?;
        // O_EXCL: 既存名なら失敗。プロセス異常終了で /dev/shm に stale エントリが残った場合も
        // ここで失敗する (モジュール doc 参照)。
        let fd = unsafe {
            libc::shm_open(
                cname.as_ptr(),
                libc::O_CREAT | libc::O_EXCL | libc::O_RDWR,
                0o600 as libc::mode_t,
            )
        };
        if fd < 0 {
            return Err(last_errno("shm_open(create)", name));
        }
        let ok = unsafe { libc::ftruncate(fd, libc::off_t::try_from(size)?) } == 0;
        if !ok {
            let e = last_errno("ftruncate", name);
            unsafe {
                libc::close(fd);
                libc::shm_unlink(cname.as_ptr());
            }
            return Err(e);
        }
        let ptr = Self::map(fd, size, name);
        unsafe { libc::close(fd) };
        match ptr {
            Ok(ptr) => Ok(Self { ptr, len: size, owned_name: Some(cname) }),
            Err(e) => {
                unsafe { libc::shm_unlink(cname.as_ptr()) };
                Err(e)
            }
        }
    }

    pub fn open(name: &str, min_size: usize) -> Result<Self> {
        let cname = shm_name(name)?;
        let fd = unsafe { libc::shm_open(cname.as_ptr(), libc::O_RDWR, 0) };
        if fd < 0 {
            return Err(last_errno("shm_open(open)", name));
        }
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd, &raw mut st) } != 0 {
            let e = last_errno("fstat", name);
            unsafe { libc::close(fd) };
            return Err(e);
        }
        let len = usize::try_from(st.st_size)?;
        if len < min_size {
            unsafe { libc::close(fd) };
            anyhow::bail!("shmem {name} too small: {len} < {min_size}");
        }
        let ptr = Self::map(fd, len, name);
        unsafe { libc::close(fd) };
        Ok(Self { ptr: ptr?, len, owned_name: None })
    }

    fn map(fd: libc::c_int, len: usize, name: &str) -> Result<*mut u8> {
        let p = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        if p == libc::MAP_FAILED {
            return Err(last_errno("mmap", name));
        }
        Ok(p.cast())
    }

    pub fn as_ptr(&self) -> *mut u8 {
        self.ptr
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl Drop for NamedShmem {
    fn drop(&mut self) {
        unsafe {
            libc::munmap(self.ptr.cast(), self.len);
            if let Some(name) = &self.owned_name {
                libc::shm_unlink(name.as_ptr());
            }
        }
    }
}

// 生ポインタで !Send/!Sync に落ちるだけで、mapping 自体はプロセス間共有が前提。中身の同期は各 bridge 構造体
// (全 field atomic / event の handshake) が担う。
unsafe impl Send for NamedShmem {}
unsafe impl Sync for NamedShmem {}

/// 異常終了したプロセスが残した名前を消す (module doc)。**プロセスの頭で、自分の名前を 1 つも作る前に呼ぶ。**
///
/// daw_01 の名前は `daw_01_<種類>_<pid>[_…]` (`common::plugin_ref` の命名契約。`<種類>` は数字だけの区切りを
/// 含まない) で、`<pid>` はその名前の世代を持つプロセス (daw_gui か plugin_host)。持ち主が生きているかは pid では見ない —
/// コンテナの中と外のように pid の名前空間が違うと、`/dev/shm` は同じなのに相手の pid は見えない。各プロセスが、ここで
/// 自分の `daw_01_owner_<pid>` を flock して終わるまで握り、消すのは **そのファイルがあって、鍵が空いている** pid の名前だけ。
/// 持ち主のファイルが無い名前には触らない。
pub fn reclaim_orphans() {
    static OWNER: std::sync::OnceLock<Option<File>> = std::sync::OnceLock::new();
    let dir = Path::new("/dev/shm");
    let me = std::process::id();
    let owner = OWNER.get_or_init(|| hold_owner(dir, me));
    if owner.is_none() {
        tracing::warn!("another daw_01 process holds the shared memory names of this pid");
    }
    let reclaimed = reclaim_in(dir, owner.is_some().then_some(me));
    if reclaimed > 0 {
        tracing::info!(reclaimed, "removed shared memory left by daw_01 processes that exited abnormally");
    }
}

const OWNER_PREFIX: &str = "daw_01_owner_";

/// `pid` の持ち主のファイルを作って鍵を握る。鍵はプロセスが終われば (異常終了でも) OS が外す。生きている別のプロセスが
/// 握っていれば (pid の名前空間が違う同じ番号) `None`。
fn hold_owner(dir: &Path, pid: u32) -> Option<File> {
    let path = dir.join(format!("{OWNER_PREFIX}{pid}"));
    // 前の持ち主の残りを片付けている相手が一瞬だけ鍵を握ることがある。
    for _ in 0..50 {
        let file = File::options().read(true).write(true).create(true).truncate(false).mode(0o600).open(&path).ok()?;
        if file.try_lock().is_ok() && is_at(&file, &path) {
            return Some(file);
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    None
}

/// `path` が今も `file` を指すか (鍵を取る前に消されて、別のファイルになっていないか)。
fn is_at(file: &File, path: &Path) -> bool {
    match (file.metadata(), std::fs::symlink_metadata(path)) {
        (Ok(a), Ok(b)) => (a.dev(), a.ino()) == (b.dev(), b.ino()),
        _ => false,
    }
}

/// `dir` の、持ち主がもう居ない名前を消して数を返す。`mine` = 鍵を握った自分の pid。その名前が残っていれば、前に同じ pid
/// だったプロセスのもの (自分はまだ何も作っていない)。
fn reclaim_in(dir: &Path, mine: Option<u32>) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    let mut names: BTreeMap<u32, Vec<String>> = BTreeMap::new();
    let mut owners = Vec::new();
    for name in entries.flatten().filter_map(|e| e.file_name().into_string().ok()) {
        if let Some(pid) = name.strip_prefix(OWNER_PREFIX) {
            owners.extend(pid.parse::<u32>());
        } else if let Some(pid) = orphan_owner(&name) {
            names.entry(pid).or_default().push(name);
        }
    }
    let mut remove = |pid| {
        names.remove(&pid).unwrap_or_default().iter().filter(|name| std::fs::remove_file(dir.join(name)).is_ok()).count()
    };
    let mut reclaimed = mine.map_or(0, &mut remove);
    for pid in owners.into_iter().filter(|pid| Some(*pid) != mine) {
        let path = dir.join(format!("{OWNER_PREFIX}{pid}"));
        let Ok(file) = File::options().read(true).write(true).open(&path) else { continue };
        if file.try_lock().is_ok() && is_at(&file, &path) {
            reclaimed += remove(pid);
            // 最後に消す (先に消すと、同じ pid の新しいプロセスが作り始めた名前まで消しうる)。
            let _ = std::fs::remove_file(&path);
        }
    }
    reclaimed
}

/// `daw_01_<種類>_<pid>[_…]` の `<pid>` (最初の数字だけの区切り)。daw_01 の名前でなければ `None`。
fn orphan_owner(name: &str) -> Option<u32> {
    name.strip_prefix("daw_01_")?
        .split('_')
        .find(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))?
        .parse()
        .ok()
}

/// create → open → 双方向書き込み可視、の同一プロセス内 round-trip。
/// (クロスプロセスの実挙動は daw_gui 実機 smoke で検証する。)
#[cfg(test)]
mod tests {
    use super::{NamedShmem, hold_owner, orphan_owner, reclaim_in};

    /// 命名契約 (`common::plugin_ref`) の名前から持ち主の pid を取り出す — `<種類>` に `_` を含む名前、世代や
    /// plane の番号が後ろに続く名前。daw_01 の名前でないものは触らない。
    #[test]
    fn orphan_owner_は種類の後の最初の数字を持ち主の_pid_とみなす() {
        assert_eq!(orphan_owner(&crate::plugin_ref::process_data_shmem_id(123, 5, 17)), Some(123));
        assert_eq!(orphan_owner(&crate::plugin_ref::worker_wake_event_name(42, 3, 0)), Some(42));
        assert_eq!(orphan_owner(&crate::audio_bridge::plane::plane_shmem_id("daw_01_audio_7", 9)), Some(7));
        assert_eq!(orphan_owner("daw01_shmem_test_x_1"), None);
        assert_eq!(orphan_owner("pulse-shm-1234"), None);
    }

    /// 持ち主が生きているかは鍵だけで決まる。pid 1 は必ず居て、4000000 番台 (`pid_max` の上限の近く) は居ない。
    #[test]
    fn 鍵を握った持ち主の名前は_pid_が見えなくても残り_鍵の空いた名前だけ消える() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let put = |name: &str| std::fs::write(dir.join(name), "").unwrap();
        let left = || {
            let mut v: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
            v.sort();
            v
        };
        let live = hold_owner(dir, 4_194_301).unwrap();
        drop(hold_owner(dir, 1).unwrap());
        let mine = hold_owner(dir, 7).unwrap();
        for name in ["daw_01_audio_4194301", "daw_01_audio_1", "daw_01_worker_wake_1_2_3", "daw_01_audio_7", "daw_01_audio_9", "pulse-shm-1"] {
            put(name);
        }
        assert!(hold_owner(dir, 4_194_301).is_none(), "同じ番号の別のプロセスは握れない");
        assert_eq!(reclaim_in(dir, Some(7)), 3);
        // 9 は持ち主のファイルが無い (生きているか分からない)。
        assert_eq!(left(), ["daw_01_audio_4194301", "daw_01_audio_9", "daw_01_owner_4194301", "daw_01_owner_7", "pulse-shm-1"]);
        drop((live, mine));
        assert_eq!(reclaim_in(dir, None), 1);
        assert_eq!(left(), ["daw_01_audio_9", "pulse-shm-1"]);
    }

    fn unique_name(tag: &str) -> String {
        format!("daw01_shmem_test_{tag}_{}", std::process::id())
    }

    #[test]
    fn create_open_roundtrip_and_size_check() {
        let name = unique_name("rt");
        let created = NamedShmem::create(&name, 4096).unwrap();
        assert!(created.len() >= 4096);
        unsafe { created.as_ptr().write(0xAB) };

        let opened = NamedShmem::open(&name, 4096).unwrap();
        assert!(opened.len() >= 4096);
        assert_eq!(unsafe { opened.as_ptr().read() }, 0xAB);

        // open 側の書き込みが create 側から見える (双方向)
        unsafe { opened.as_ptr().add(1).write(0xCD) };
        assert_eq!(unsafe { created.as_ptr().add(1).read() }, 0xCD);
    }

    #[test]
    fn create_fails_if_already_exists() {
        let name = unique_name("dup");
        let _held = NamedShmem::create(&name, 1024).unwrap();
        assert!(NamedShmem::create(&name, 1024).is_err());
    }

    #[test]
    fn open_fails_if_too_small() {
        let name = unique_name("small");
        let _held = NamedShmem::create(&name, 1024).unwrap();
        assert!(NamedShmem::open(&name, 1024 * 1024).is_err());
    }

    /// 作成者が落ちた後の名前は引けない (`/dev/shm` に残さない)。先に open していた側の領域は生きている。
    #[test]
    fn 作成者が_drop_すると名前が消え_open_済みの領域は残る() {
        let name = unique_name("drop");
        let created = NamedShmem::create(&name, 4096).unwrap();
        let opened = NamedShmem::open(&name, 4096).unwrap();
        unsafe { created.as_ptr().write(0x5A) };
        drop(created);
        assert_eq!(unsafe { opened.as_ptr().read() }, 0x5A);
        drop(opened);
        assert!(NamedShmem::open(&name, 16).is_err());
        assert!(NamedShmem::create(&name, 16).is_ok(), "同じ名前をもう一度作れる");
    }

    #[test]
    fn open_fails_if_missing() {
        assert!(NamedShmem::open(&unique_name("missing"), 16).is_err());
    }
}
