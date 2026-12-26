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

use std::ffi::CString;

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
/// 含まない) で、`<pid>` はその名前の世代を持つプロセス (daw_gui か plugin_host)。消すのは `<pid>` が
/// - 自分 = 前に同じ pid だった、もう居ないプロセスの残り (自分はまだ何も作っていない)。
/// - もう居ない (`kill(pid, 0)` が `ESRCH`)。
///
/// 他人の生きている名前は消さない。消しても map 済みの領域はそのまま使えるので、まだ握っている相手も壊れない。
pub fn reclaim_orphans() {
    let Ok(entries) = std::fs::read_dir("/dev/shm") else { return };
    let me = std::process::id();
    let mut reclaimed = 0usize;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(pid) = orphan_owner(name) else { continue };
        // SAFETY: signal 0 = 送らずに居るかだけ見る。
        let gone = pid == me || (unsafe { libc::kill(pid.cast_signed(), 0) } != 0
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH));
        if !gone {
            continue;
        }
        let Ok(cname) = std::ffi::CString::new(format!("/{name}")) else { continue };
        // SAFETY: NUL 終端の名前を渡すだけ。
        if unsafe { libc::shm_unlink(cname.as_ptr()) } == 0 {
            reclaimed += 1;
        }
    }
    if reclaimed > 0 {
        tracing::info!(reclaimed, "removed shared memory left by daw_01 processes that exited abnormally");
    }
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
    use super::{NamedShmem, orphan_owner};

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
