//! 本体の中に出すプラグインエディタの、専用の口 (docs/plan_daw_screen_mv.md §5.5)。daw_plugin_host の wl-shell
//! (`editor_shell`) と daw_gui が、絵 (fd)・入力・カーソル・popup の配置を直接やり取りする。
//!
//! 普段の IPC (`common::ipc`) は fd を運べず、plugin-main を通すとプラグインの描画中に入力が詰まるので分ける。
//! `SOCK_SEQPACKET` の 1 packet = 1 message (`common::wire` の長さ prefix は要らない)、fd は `SCM_RIGHTS` で添える。
//!
//! 受け口を開くのは daw_gui ([`listen`]。plugin_host より先に居て、plugin_host が作り直されても残る)。場所は
//! [`SOCKET_ENV`] で plugin_host へ渡す。

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};

use bincode::{Decode, Encode};

/// エディタの名前。意味は使う側が決める (daw では project と device の id)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
pub struct EditorId(pub u64, pub u64);

/// ボタンの evdev の番号。
pub const BTN_LEFT: u32 = 0x110;
pub const BTN_RIGHT: u32 = 0x111;
pub const BTN_MIDDLE: u32 = 0x112;
pub const BTN_SIDE: u32 = 0x113;
pub const BTN_EXTRA: u32 = 0x114;

/// plugin_host へ受け口の場所を渡す環境変数。
pub const SOCKET_ENV: &str = "DAW01_EDITOR_LINK";

/// 1 message の上限。カーソルの絵 ([`CURSOR_MAX_SIDE`] 四方の RGBA) が入る大きさ。
const MAX_MESSAGE: usize = 128 * 1024;
/// 1 message で送れるクリップボードの文字列の上限 (byte)。
pub const CLIPBOARD_MAX: usize = MAX_MESSAGE - 64;
/// 1 message に添えられる fd の上限 (`zwp_linux_buffer_params_v1` の plane は 0..=3)。
pub const MAX_FDS: usize = 4;
/// カーソルの絵の一辺の上限。
pub const CURSOR_MAX_SIDE: u32 = 160;

/// 絵の置き場所の形。fd は message に添える (dmabuf は plane ごと、shm は 1 つ)。
#[derive(Debug, Clone, PartialEq, Eq, Encode, Decode)]
pub enum BufferKind {
    Dmabuf { fourcc: u32, modifier: u64, planes: Vec<Plane> },
    /// 32bit の `[x|A]RGB8888` (little-endian = B, G, R, A)。`opaque` ならアルファは意味を持たない。
    Shm { offset: u32, stride: u32, opaque: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
pub struct Plane {
    pub offset: u32,
    pub stride: u32,
}

/// wl-shell → daw_gui。
#[derive(Debug, Clone, PartialEq, Encode, Decode)]
pub enum ToGui {
    /// X 窓が出た (エディタの本体は `parent` 無し、メニュー類はその親の X 窓)。`at` は親の左上からの位置。
    Map { xid: u32, editor: EditorId, parent: Option<u32>, at: (i32, i32) },
    Unmap { xid: u32 },
    /// 新しい buffer (fd はこの 1 回だけ)。
    Buffer { id: u64, width: u32, height: u32, kind: BufferKind },
    /// `xid` の絵が `buffer` になった。写し終えたら [`ToShell::Return`] で返す。
    Commit { xid: u32, buffer: u64 },
    BufferGone { id: u64 },
    /// [`ToShell::CatchUp`] の返事。頼まれた時点の値をプラグインの画面へ渡し、plugin-main がその場で描いて X server が
    /// 受け終えた絵は、これより先に送ってある。
    ///
    /// 保証しないもの: プラグインが自分のタイマー (期限がまだ) や自分のスレッドで後から描く分、プラグインの X の接続に
    /// 溜まったままの要求 (X server が接続をまたいで処理する順は決まっていない)。これらは続く [`ToGui::Commit`] で届く。
    CaughtUp { seq: u64 },
    /// 絵のほかに、本体の窓に頼むこと。
    Ask(Ask),
    /// [`ToShell::Resend`] を受けた (送り直す絵が無くても届く)。
    Resending,
}

/// 本体の中のエディタが、本体の窓に頼むこと。
#[derive(Debug, Clone, PartialEq, Encode, Decode)]
pub enum Ask {
    /// エディタの上のカーソル。
    Cursor(Cursor),
    /// プラグインがカーソルを固定した (つまみの無限ドラッグ)。放すまで [`ToShell::Relative`] を送る。
    Lock,
    /// 放した。`at` はカーソルを置く所 (X 窓と、その左上からの位置)。無ければ、そのまま。
    Unlock { at: Option<(u32, (f64, f64))> },
    /// 文字列がコピーされた。
    Clipboard(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Encode, Decode)]
pub enum Cursor {
    Default,
    Hidden,
    /// B, G, R, A の並び (乗算済みアルファ)。
    Image { width: u32, height: u32, hotspot: (i32, i32), bgra: Vec<u8> },
}

/// daw_gui → wl-shell。
#[derive(Debug, Clone, PartialEq, Encode, Decode)]
pub enum ToShell {
    /// 本体の GPU が import できる modifier。入れ子の dmabuf の feedback をこれだけに絞る。
    Modifiers(Vec<u64>),
    /// 絵を写し終えた。
    Return { buffer: u64 },
    /// `xid` の新しい絵を画面に出した (プラグインの次の描画を促す)。
    Drawn { xid: u32 },
    /// プラグインの画面を、いまの音に追いつかせる (書き出しの 1 コマごと)。終わったら [`ToGui::CaughtUp`]。
    CatchUp { seq: u64 },
    /// 最新の絵を全部送り直す (GPU を作り直した)。
    Resend,
    /// pointer が `xid` の左上からこの位置に来た。`None` はどのエディタの上でもない。
    Pointer(Option<(u32, (f64, f64))>),
    /// 直前の [`ToShell::Pointer`] の位置で、ボタン (evdev の番号) を押した / 離した。
    Button { code: u32, down: bool },
    /// ホイール (1 目盛り = 120、右と下が正)。
    Wheel { x120: i32, y120: i32 },
    /// タッチパッドなどの、目盛りの無いスクロール (窓の px、右と下が正)。
    Scroll { x: f64, y: f64 },
    /// カーソルを固定している間の動き (窓の px)。`unaccel` は加速を掛ける前。
    Relative { delta: (f64, f64), unaccel: (f64, f64) },
    /// キーを受けるエディタ。`held` は今押されているキー (evdev の番号)。
    KeyFocus { xid: Option<u32>, held: Vec<u32> },
    Key { code: u32, down: bool },
    /// NumLock・CapsLock など (xkb の mask) と、配列の番号。
    KeyLocks { locked: u32, group: u32 },
    /// 本体の窓からはみ出すメニューを、親の左上からこの位置へ動かす。
    PlacePopup { xid: u32, at: (i32, i32) },
    /// クリップボードの文字列 (プラグインでの貼り付け用)。
    Clipboard(String),
    /// ファイル (`file://` の URI) のドラッグが `xid` に入った。`at` はその左上からの位置。
    FilesEntered { xid: u32, at: (f64, f64), uris: Vec<String> },
    /// 入っている X 窓の中で動いた。
    FilesMoved { at: (f64, f64) },
    /// 落とさずに出た。
    FilesLeft,
    /// 最後の位置に落とした。
    FilesDropped,
}

fn cvt(r: libc::ssize_t) -> io::Result<usize> {
    usize::try_from(r).map_err(|_| io::Error::last_os_error())
}

fn socket(flags: libc::c_int) -> io::Result<OwnedFd> {
    // SAFETY: 引数は整数だけ。戻り値の fd は検査してから所有する。
    unsafe {
        let s = libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC | flags, 0);
        if s < 0 { Err(io::Error::last_os_error()) } else { Ok(OwnedFd::from_raw_fd(s)) }
    }
}

fn address(path: &Path) -> io::Result<libc::sockaddr_un> {
    use std::os::unix::ffi::OsStrExt as _;
    // SAFETY: sockaddr_un は全 0 が妥当な値。
    let mut a: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    a.sun_family = libc::AF_UNIX as libc::sa_family_t;
    let bytes = path.as_os_str().as_bytes();
    if bytes.len() >= a.sun_path.len() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "socket path is too long"));
    }
    for (d, b) in a.sun_path.iter_mut().zip(bytes) {
        *d = *b as libc::c_char;
    }
    Ok(a)
}

/// daw_gui の受け口。drop でパスも消す。
pub struct Listener {
    fd: OwnedFd,
    path: PathBuf,
}

/// `path` (本人だけの置き場の中) に受け口を開く。
///
/// # Errors
/// socket を作れない。
pub fn listen(path: PathBuf) -> io::Result<Listener> {
    // 同じ pid の前のプロセスの残り。
    let _ = std::fs::remove_file(&path);
    let addr = address(&path)?;
    let fd = socket(0)?;
    // SAFETY: addr は初期化済みで、長さはその型の大きさ。
    let ok = unsafe {
        libc::bind(fd.as_raw_fd(), (&raw const addr).cast(), size_of_val(&addr) as libc::socklen_t) == 0
            && libc::listen(fd.as_raw_fd(), 1) == 0
    };
    if ok { Ok(Listener { fd, path }) } else { Err(io::Error::last_os_error()) }
}

impl Listener {
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 次の plugin_host が繋ぐまで待つ。
    ///
    /// # Errors
    /// `accept` の失敗。
    pub fn accept(&self) -> io::Result<Link> {
        loop {
            // SAFETY: 相手の住所は受け取らない (null)。
            let s = unsafe { libc::accept4(self.fd.as_raw_fd(), std::ptr::null_mut(), std::ptr::null_mut(), libc::SOCK_CLOEXEC) };
            if s >= 0 {
                // SAFETY: いま受け取った、他に持ち主のいない fd。
                return Ok(Link { fd: unsafe { OwnedFd::from_raw_fd(s) } });
            }
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::Interrupted {
                return Err(e);
            }
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// つながった口。送りは待たない (相手が止まっても、描画や入力を止めない)。
pub struct Link {
    fd: OwnedFd,
}

impl Link {
    /// plugin_host の側から繋ぐ。待たない (受け口が詰まっていても、入れ子の compositor を止めない)。
    ///
    /// # Errors
    /// 受け口が無い / 前の接続が受けられないまま溜まっている (`WouldBlock`)。
    pub fn connect(path: &Path) -> io::Result<Self> {
        let addr = address(path)?;
        let fd = socket(libc::SOCK_NONBLOCK)?;
        // SAFETY: [`listen`] と同じ。待たないのは繋ぐ間だけで、`recv` の `wait` のために戻す (fd は作ったばかりで、他に
        // 状態の旗は無い)。
        let ok = unsafe {
            libc::connect(fd.as_raw_fd(), (&raw const addr).cast(), size_of_val(&addr) as libc::socklen_t) == 0
                && libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, 0) == 0
        };
        if ok { Ok(Self { fd }) } else { Err(io::Error::last_os_error()) }
    }

    /// 同じ口を指すもう 1 つ (送る側と受ける側を別のスレッドに置く)。
    ///
    /// # Errors
    /// fd を複製できない。
    pub fn try_clone(&self) -> io::Result<Self> {
        Ok(Self { fd: self.fd.try_clone()? })
    }

    #[must_use]
    pub fn as_fd(&self) -> &OwnedFd {
        &self.fd
    }

    /// 1 message 送る。相手が読まずに溜まっていれば `WouldBlock`。
    ///
    /// # Errors
    /// 相手が居ない / 溜まっている / 大きすぎる。
    pub fn send<M: Encode>(&self, msg: &M, fds: &[RawFd]) -> io::Result<()> {
        let mut body = bincode::encode_to_vec(msg, bincode::config::standard()).map_err(io::Error::other)?;
        if body.len() > MAX_MESSAGE || fds.len() > MAX_FDS {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "editor link message is too large"));
        }
        let mut iov = libc::iovec { iov_base: body.as_mut_ptr().cast(), iov_len: body.len() };
        let mut control = [0u64; 8];
        // SAFETY: msghdr は全 0 が妥当。iov と control はこの呼び出しの間生きていて、control は MAX_FDS 個の fd の
        // cmsg (16 + 16 byte) より大きく、cmsghdr の境界 (8) に揃っている。
        let sent = unsafe {
            let mut m: libc::msghdr = std::mem::zeroed();
            m.msg_iov = &raw mut iov;
            m.msg_iovlen = 1;
            if !fds.is_empty() {
                let len = size_of_val(fds) as libc::c_uint;
                m.msg_control = control.as_mut_ptr().cast();
                m.msg_controllen = libc::CMSG_SPACE(len) as _;
                let c = libc::CMSG_FIRSTHDR(&raw const m);
                (*c).cmsg_level = libc::SOL_SOCKET;
                (*c).cmsg_type = libc::SCM_RIGHTS;
                (*c).cmsg_len = libc::CMSG_LEN(len) as _;
                std::ptr::copy_nonoverlapping(fds.as_ptr().cast::<u8>(), libc::CMSG_DATA(c), size_of_val(fds));
            }
            libc::sendmsg(self.fd.as_raw_fd(), &raw const m, libc::MSG_NOSIGNAL | libc::MSG_DONTWAIT)
        };
        cvt(sent).map(|_| ())
    }

    /// 落とすと両端の状態が食い違う message を送る。相手が読まずに溜まっていたら、1 通だけ落とすのではなく口ごと切る
    /// (両端とも切れたときの後始末をして、繋ぎ直す)。
    ///
    /// # Errors
    /// [`Self::send`] と同じ。
    pub fn send_or_cut<M: Encode>(&self, msg: &M, fds: &[RawFd]) -> io::Result<()> {
        let sent = self.send(msg, fds);
        if sent.as_ref().is_err_and(|e| e.kind() == io::ErrorKind::WouldBlock) {
            // SAFETY: 生きている socket。複製した fd の側も EOF になる。
            unsafe { libc::shutdown(self.fd.as_raw_fd(), libc::SHUT_RDWR) };
        }
        sent
    }

    /// 1 message 受ける。`body` は使い回す受け皿。`wait` でなければ、無いとき `WouldBlock`。相手が閉じたら `UnexpectedEof`。
    ///
    /// # Errors
    /// 相手が閉じた / 形が合わない。
    pub fn recv<M: Decode<()>>(&self, body: &mut Vec<u8>, wait: bool) -> io::Result<(M, Vec<OwnedFd>)> {
        body.resize(MAX_MESSAGE, 0);
        let mut control = [0u64; 8];
        let mut fds = Vec::new();
        // SAFETY: send と同じ。受けた fd は、届いた分だけを 1 回ずつ所有する。
        let (len, flags) = unsafe {
            let mut iov = libc::iovec { iov_base: body.as_mut_ptr().cast(), iov_len: body.len() };
            let mut m: libc::msghdr = std::mem::zeroed();
            m.msg_iov = &raw mut iov;
            m.msg_iovlen = 1;
            m.msg_control = control.as_mut_ptr().cast();
            m.msg_controllen = size_of_val(&control) as _;
            let flags = libc::MSG_CMSG_CLOEXEC | if wait { 0 } else { libc::MSG_DONTWAIT };
            let n = loop {
                match cvt(libc::recvmsg(self.fd.as_raw_fd(), &raw mut m, flags)) {
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    r => break r?,
                }
            };
            let c = libc::CMSG_FIRSTHDR(&raw const m);
            if !c.is_null() && (*c).cmsg_level == libc::SOL_SOCKET && (*c).cmsg_type == libc::SCM_RIGHTS {
                let count = ((*c).cmsg_len as usize).saturating_sub(libc::CMSG_LEN(0) as usize) / size_of::<RawFd>();
                for i in 0..count {
                    fds.push(OwnedFd::from_raw_fd(libc::CMSG_DATA(c).cast::<RawFd>().add(i).read_unaligned()));
                }
            }
            (n, m.msg_flags)
        };
        if len == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if flags & (libc::MSG_TRUNC | libc::MSG_CTRUNC) != 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "editor link message was truncated"));
        }
        let (msg, used) = bincode::decode_from_slice(&body[..len], bincode::config::standard())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        if used != len {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "trailing bytes in an editor link message"));
        }
        Ok((msg, fds))
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read as _, Write as _};

    use super::*;

    /// 相手が読まない: 溜まりきったら口が切れ、両端が気づく。
    #[test]
    fn a_stuck_reader_is_cut_off() {
        let dir = tempfile::tempdir().unwrap();
        let listener = listen(dir.path().join("l.sock")).unwrap();
        let shell = Link::connect(listener.path()).unwrap();
        let gui = listener.accept().unwrap();
        let full = (0..100_000).find_map(|xid| gui.send_or_cut(&ToShell::Drawn { xid }, &[]).err());
        assert_eq!(full.unwrap().kind(), io::ErrorKind::WouldBlock);
        let mut buf = Vec::new();
        let end = std::iter::repeat_with(|| shell.recv::<ToShell>(&mut buf, true)).find_map(Result::err);
        assert_eq!(end.unwrap().kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(gui.recv::<ToGui>(&mut buf, true).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
    }

    /// 受け口が誰も受けないまま埋まっても、繋ぐ側は止まらない。
    #[test]
    fn a_full_listener_does_not_block() {
        let dir = tempfile::tempdir().unwrap();
        let listener = listen(dir.path().join("l.sock")).unwrap();
        let mut waiting = Vec::new();
        let full = (0..16).find_map(|_| Link::connect(listener.path()).map(|l| waiting.push(l)).err());
        assert_eq!(full.unwrap().kind(), io::ErrorKind::WouldBlock);
    }

    #[test]
    fn carries_messages_and_fds_and_reports_the_end() {
        let dir = tempfile::tempdir().unwrap();
        let listener = listen(dir.path().join("l.sock")).unwrap();
        let shell = Link::connect(listener.path()).unwrap();
        let gui = listener.accept().unwrap();
        let mut buf = Vec::new();
        assert_eq!(gui.recv::<ToGui>(&mut buf, false).unwrap_err().kind(), io::ErrorKind::WouldBlock);

        let (mut r, w) = std::io::pipe().unwrap();
        let msg = ToGui::Buffer { id: 7, width: 4, height: 3, kind: BufferKind::Shm { offset: 0, stride: 16, opaque: true } };
        shell.send(&msg, &[w.as_raw_fd()]).unwrap();
        drop(w);
        let (got, mut fds) = gui.recv::<ToGui>(&mut buf, true).unwrap();
        assert_eq!((got, fds.len()), (msg, 1));
        std::fs::File::from(fds.remove(0)).write_all(b"ok").unwrap();
        let mut s = String::new();
        r.read_to_string(&mut s).unwrap();
        assert_eq!(s, "ok");

        let big = Cursor::Image { width: 160, height: 160, hotspot: (0, 0), bgra: vec![1; 160 * 160 * 4] };
        shell.send(&ToGui::Ask(Ask::Cursor(big.clone())), &[]).unwrap();
        assert_eq!(gui.recv::<ToGui>(&mut buf, true).unwrap().0, ToGui::Ask(Ask::Cursor(big)));

        drop(shell);
        assert_eq!(gui.recv::<ToGui>(&mut buf, true).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
    }
}
