//! Linux (X11) の OS ファイルドラッグ — XDND (<https://www.freedesktop.org/wiki/Specifications/XDND/>) の **送る側**。
//! Windows の OLE `DoDragDrop` に当たるものが X11 には無いので、規約どおりに組む。
//!
//! - **ポインタを掴まない。** ドラッグはアレンジのクリップを押したまま窓の外へ出たところで始まり、その時点では
//!   winit の接続がボタンを押した窓の暗黙の grab を持っている (他の接続からは `GrabPointer` できない)。位置と
//!   ボタンの状態は `QueryPointer` で読み (約 15 ms ごと)、ボタンが離れたら、離した位置を送ってから落とす。
//!   受け取る側にはポインタの event は要らない (位置は `XdndPosition` で伝える)。
//! - 受け取る側は、カーソルの下を root から子へ辿って **`XdndAware` を持つ一番深い窓**。規約は `XdndAware` を
//!   top-level に付けるとしているが、プラグインのエディタは daw_plugin_host の容れ物の窓 (`XdndAware` 無し) の中に
//!   プラグイン自身の子窓として入っていて、JUCE などはその子窓に `XdndAware` を付けるので、top-level だけを見ると
//!   落とせない (Surge XT で実測)。`XdndProxy` は規約どおり、proxy の側の `XdndAware` を見る。自分のプロセスの窓
//!   (`_NET_WM_PID`) へは落とさない (Windows 版で自分の窓へ戻して離しても何も起きないのと同じ)。
//! - `XdndPosition` は、前の位置への返事 (`XdndStatus`) が来てから次を送る (規約の step 6。来なければ
//!   [`STATUS_RETRY`] ごとに送り直す)。
//! - データは `text/uri-list` (`file://` の URI、`\r\n` 区切り)。`text/plain;charset=utf-8` / `UTF8_STRING` には
//!   パスを改行区切りで返す。
//! - 呼ぶのは本体窓のスレッドだけ (接続は thread-local)。ドラッグの間は winit の event loop が止まる (Windows の
//!   `DoDragDrop` のモーダルループと同じ)。Esc で取り消したときの Esc は winit の側にも届くので、runner が捨てる
//!   ([`take_escape_cancel`])。

use std::cell::{Cell, OnceCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    AtomEnum, ClientMessageEvent, ConnectionExt as _, CreateWindowAux, EventMask, KeyButMask, PropMode,
    QueryPointerReply, SelectionNotifyEvent, SelectionRequestEvent, Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::{CURRENT_TIME, NONE};

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        WM_STATE,
        _NET_WM_PID,
        XdndAware,
        XdndProxy,
        XdndSelection,
        XdndEnter,
        XdndPosition,
        XdndStatus,
        XdndLeave,
        XdndDrop,
        XdndFinished,
        XdndActionCopy,
        TARGETS,
        TIMESTAMP,
        INTEGER,
        UTF8_STRING,
        TEXT_URI_LIST: b"text/uri-list",
        TEXT_PLAIN_UTF8: b"text/plain;charset=utf-8",
    }
}

/// 送る側が名乗る XDND の版 (受け取る側の版と小さい方を使う)。
const XDND_VERSION: u32 = 5;
/// 受け取る側が `XdndAware` で名乗る版の下限 (規約の 3 未満は形式が違う)。
const XDND_MIN_VERSION: u32 = 3;
/// 位置を読む間隔。
const POLL: Duration = Duration::from_millis(15);
/// `XdndStatus` が来ないときに位置を送り直す間隔。
const STATUS_RETRY: Duration = Duration::from_millis(100);
/// 落とした後に `XdndFinished` を待つ上限 (受け取る側がデータを取りに来る間)。
const FINISH_TIMEOUT: Duration = Duration::from_secs(5);
/// ボタンを離した後に、離した位置への返事 (`XdndStatus`) を待つ上限。
const STATUS_GRACE: Duration = Duration::from_millis(200);
/// 窓の木を辿る深さの上限 (循環はしないが、異常な木で回り続けない)。
const MAX_DEPTH: usize = 32;
/// [`primary_button_down`] / [`foreign_window_under_cursor`] の答えを使い回す長さ。どちらも UI スレッドで、
/// プラグインの値が変わるたび / ドラッグ中の毎フレームに呼ばれうる (1 回で X server と数往復する)。
const QUERY_CACHE: Duration = Duration::from_millis(5);
/// Escape の keysym (`X11/keysymdef.h`)。
const XK_ESCAPE: u32 = 0xff1b;

struct X {
    conn: RustConnection,
    root: Window,
    atoms: Atoms,
    /// 接続が壊れたことをログに出したか (以後の問い合わせは黙って false)。
    broken_logged: Cell<bool>,
    button_cache: Cell<Option<(Instant, bool)>>,
    foreign_cache: Cell<Option<(Instant, bool)>>,
}

thread_local! {
    /// 本体窓のスレッドの接続。繋げなかったら `None` のまま (毎回繋ぎ直さない)。
    static X: OnceCell<Option<Rc<X>>> = const { OnceCell::new() };
    /// 直前のドラッグを Esc で取り消したか ([`take_escape_cancel`])。
    static ESCAPE_CANCELLED: Cell<bool> = const { Cell::new(false) };
}

fn x() -> Option<Rc<X>> {
    X.with(|cell| {
        cell.get_or_init(|| match X::connect() {
            Ok(x) => Some(Rc::new(x)),
            Err(e) => {
                tracing::warn!(error = %e, "X11 connection for OS file drag unavailable");
                None
            }
        })
        .clone()
    })
}

impl X {
    fn connect() -> Result<Self> {
        let (conn, screen) = RustConnection::connect(None).context("X11 connect")?;
        let root = conn.setup().roots[screen].root;
        let atoms = Atoms::new(&conn)?.reply()?;
        Ok(Self {
            conn,
            root,
            atoms,
            broken_logged: Cell::new(false),
            button_cache: Cell::new(None),
            foreign_cache: Cell::new(None),
        })
    }

    fn query_pointer(&self, window: Window) -> Option<QueryPointerReply> {
        match self.conn.query_pointer(window).map(|c| c.reply()) {
            Ok(Ok(reply)) => Some(reply),
            // 窓が消えた等 (X の error) は答えが無いだけ。接続の故障は 1 度だけ残す (以後は黙って false になる)。
            Ok(Err(x11rb::errors::ReplyError::X11Error(_))) => None,
            Ok(Err(e)) => {
                self.log_broken(&e);
                None
            }
            Err(e) => {
                self.log_broken(&e);
                None
            }
        }
    }

    fn log_broken(&self, e: &dyn std::fmt::Display) {
        if !self.broken_logged.replace(true) {
            tracing::error!(error = %e, "X11 connection for OS file drag broke; drags out of daw_01 stop working");
        }
    }

    fn property32(&self, window: Window, property: u32, ty: impl Into<u32>) -> Option<u32> {
        let reply = self.conn.get_property(false, window, property, ty, 0, 1).ok()?.reply().ok()?;
        reply.value32()?.next()
    }

    fn has_property(&self, window: Window, property: u32) -> bool {
        self.conn
            .get_property(false, window, property, AtomEnum::ANY, 0, 0)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some_and(|r| r.type_ != NONE)
    }

    /// 窓 (client) を持つプロセスがこのプロセスか。`_NET_WM_PID` が無ければ分からない (= 他人扱い)。
    fn is_own(&self, client: Window) -> bool {
        self.property32(client, self.atoms._NET_WM_PID, AtomEnum::CARDINAL) == Some(std::process::id())
    }

    /// カーソルの下の client (`WM_STATE` を持つ窓。WM が付けない環境では root の直下の窓)。
    fn client_under_pointer(&self) -> Option<Window> {
        let mut window = self.root;
        let mut top = None;
        for _ in 0..MAX_DEPTH {
            let Some(child) = self.query_pointer(window).map(|p| p.child).filter(|&c| c != NONE) else { break };
            top.get_or_insert(child);
            if self.has_property(child, self.atoms.WM_STATE) {
                return Some(child);
            }
            window = child;
        }
        top
    }

    /// 届いている event を捨てる (ドラッグの外で溜まるのは `MappingNotify` くらい)。
    fn drain(&self) {
        while let Ok(Some(_)) = self.conn.poll_for_event() {}
    }
}

/// `cache` に [`QUERY_CACHE`] より新しい答えがあればそれを、無ければ `query` の答えを覚えて返す。
fn cached(cache: &Cell<Option<(Instant, bool)>>, query: impl FnOnce() -> bool) -> bool {
    let now = Instant::now();
    if let Some((at, value)) = cache.get()
        && now.duration_since(at) < QUERY_CACHE
    {
        return value;
    }
    let value = query();
    cache.set(Some((now, value)));
    value
}

/// 実際のマウスの主ボタン (X の論理ボタン 1 — 左右の入れ替えは X server が済ませている) が押されているか。
pub fn primary_button_down() -> bool {
    let Some(x) = x() else { return false };
    cached(&x.button_cache, || {
        x.drain();
        x.query_pointer(x.root).is_some_and(|p| u16::from(p.mask) & u16::from(KeyButMask::BUTTON1) != 0)
    })
}

/// カーソルの下の窓が、自分以外のプロセスのものか。
pub fn foreign_window_under_cursor() -> bool {
    let Some(x) = x() else { return false };
    cached(&x.foreign_cache, || x.client_under_pointer().is_some_and(|client| !x.is_own(client)))
}

/// 直前のドラッグを Esc で取り消したか (読むと落ちる)。その Esc は winit の側にも届いているので、runner が捨てる。
pub fn take_escape_cancel() -> bool {
    ESCAPE_CANCELLED.with(|c| c.replace(false))
}

/// 受け取る側。
struct Target {
    /// `XdndAware` を持つ窓 (メッセージの `window` 欄)。
    window: Window,
    /// メッセージの送り先 (`XdndProxy` があれば proxy)。
    dest: Window,
    version: u32,
    /// 最後の `XdndStatus` が受け入れると言ったか。
    accepted: bool,
    /// 送った位置への返事 (`XdndStatus`) を待っている (送った時刻)。
    awaiting: Option<Instant>,
    /// 最後に送った位置。
    sent_pos: Option<(i16, i16)>,
}

/// カーソルの下の `XdndAware` を持つ一番深い窓 (module doc)。`(XdndAware の窓, 送り先, 版)`。自分のプロセスの窓の
/// 上なら `None`。
fn target_under_pointer(x: &X) -> Option<(Window, Window, u32)> {
    let mut window = x.root;
    let mut found = None;
    for _ in 0..MAX_DEPTH {
        let Some(child) = x.query_pointer(window).map(|p| p.child).filter(|&c| c != NONE) else { break };
        if x.has_property(child, x.atoms.WM_STATE) && x.is_own(child) {
            return None;
        }
        // XdndProxy: proxy の側の XdndAware を見て、メッセージは proxy へ送る (規約: proxy 自身も自分を指す
        // XdndProxy を持つこと — 持たなければ古い proxy の残骸なので無視する)。
        let proxy = x
            .property32(child, x.atoms.XdndProxy, AtomEnum::WINDOW)
            .filter(|&p| x.property32(p, x.atoms.XdndProxy, AtomEnum::WINDOW) == Some(p));
        let aware = proxy.unwrap_or(child);
        if let Some(version) = x.property32(aware, x.atoms.XdndAware, AtomEnum::ATOM)
            && version >= XDND_MIN_VERSION
        {
            found = Some((child, aware, version.min(XDND_VERSION)));
        }
        window = child;
    }
    found
}

/// `paths` を XDND で渡し、落とされる / 取り消されるまで戻らない。戻り値は受け取る側が受け入れたか。
pub fn run(paths: &[PathBuf]) -> Result<bool> {
    let x = x().context("X11 connection for OS file drag unavailable")?;
    x.drain();
    ESCAPE_CANCELLED.with(|c| c.set(false));
    let source = x.conn.generate_id()?;
    x.conn.create_window(
        0,
        source,
        x.root,
        -10,
        -10,
        1,
        1,
        0,
        WindowClass::INPUT_ONLY,
        0,
        &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE).override_redirect(1),
    )?;
    let result = Drag::start(&x, source, paths).and_then(|mut d| d.run());
    let _ = x.conn.destroy_window(source);
    let _ = x.conn.flush();
    result
}

/// 1 回のドラッグ。
struct Drag<'a> {
    x: &'a X,
    source: Window,
    time: u32,
    data: DragData,
    /// Escape の keycode (ドラッグごとに引き直す — 配列が変わっていても合う)。
    escape: Option<u8>,
    target: Option<Target>,
}

impl<'a> Drag<'a> {
    fn start(x: &'a X, source: Window, paths: &[PathBuf]) -> Result<Self> {
        let time = server_time(x, source)?;
        x.conn.set_selection_owner(source, x.atoms.XdndSelection, time)?;
        let owner = x.conn.get_selection_owner(x.atoms.XdndSelection)?.reply()?.owner;
        anyhow::ensure!(owner == source, "could not own the XdndSelection");
        Ok(Self { x, source, time, data: DragData::new(paths), escape: escape_keycode(&x.conn), target: None })
    }

    fn run(&mut self) -> Result<bool> {
        loop {
            // Drop の前の XdndFinished (前の受け取る側の遅れた返事) は意味を持たない。
            let _ = self.pump()?;
            let Some(p) = self.x.query_pointer(self.x.root) else { anyhow::bail!("QueryPointer failed") };
            if self.escape_down() {
                self.leave()?;
                ESCAPE_CANCELLED.with(|c| c.set(true));
                return Ok(false);
            }
            let released = u16::from(p.mask) & u16::from(KeyButMask::BUTTON1) == 0;
            self.follow((p.root_x, p.root_y), released)?;
            if released {
                break;
            }
            std::thread::sleep(POLL);
        }
        self.drop_on_target()
    }

    /// 位置 `pos` の下の受け取る側へ追従する (替わったら Leave → Enter、動いたら Position)。`force` = 返事待ちでも
    /// 送る (離した位置)。
    fn follow(&mut self, pos: (i16, i16), force: bool) -> Result<()> {
        let x = self.x;
        let under = target_under_pointer(x);
        if under.map(|(w, ..)| w) != self.target.as_ref().map(|t| t.window) {
            self.leave()?;
            if let Some((window, dest, version)) = under {
                let t = Target { window, dest, version, accepted: false, awaiting: None, sent_pos: None };
                let types = [x.atoms.TEXT_URI_LIST, x.atoms.TEXT_PLAIN_UTF8, x.atoms.UTF8_STRING];
                // 型は 3 つまでなので XdndTypeList は要らない (bit 0 は立てない)。
                send(x, &t, x.atoms.XdndEnter, [self.source, version << 24, types[0], types[1], types[2]])?;
                self.target = Some(t);
            }
        }
        let (source, time, copy) = (self.source, self.time, x.atoms.XdndActionCopy);
        if let Some(t) = self.target.as_mut() {
            let may_send = t.awaiting.is_none_or(|at| at.elapsed() >= STATUS_RETRY) || force;
            if t.sent_pos != Some(pos) && may_send {
                let packed = (u32::from(pos.0.cast_unsigned()) << 16) | u32::from(pos.1.cast_unsigned());
                send(x, t, x.atoms.XdndPosition, [source, 0, packed, time, copy])?;
                t.sent_pos = Some(pos);
                t.awaiting = Some(Instant::now());
            }
        }
        x.conn.flush()?;
        Ok(())
    }

    fn leave(&mut self) -> Result<()> {
        if let Some(t) = self.target.take() {
            send(self.x, &t, self.x.atoms.XdndLeave, [self.source, 0, 0, 0, 0])?;
            self.x.conn.flush()?;
        }
        Ok(())
    }

    /// ボタンが離れた: 離した位置への返事を待ってから、受け入れるなら Drop して `XdndFinished` を待つ。
    fn drop_on_target(&mut self) -> Result<bool> {
        let grace = Instant::now() + STATUS_GRACE;
        while self.target.as_ref().is_some_and(|t| t.awaiting.is_some()) && Instant::now() < grace {
            self.pump()?;
            std::thread::sleep(Duration::from_millis(5));
        }
        let Some(t) = self.target.as_ref() else { return Ok(false) };
        if !t.accepted {
            self.leave()?;
            return Ok(false);
        }
        let version = t.version;
        send(self.x, t, self.x.atoms.XdndDrop, [self.source, 0, self.time, 0, 0])?;
        self.x.conn.flush()?;
        // 受け取る側がデータを取りに来る (`SelectionRequest`) のに答えながら、`XdndFinished` を待つ。
        let deadline = Instant::now() + FINISH_TIMEOUT;
        while Instant::now() < deadline {
            if let Some(accepted) = self.pump()? {
                // XDND 5 は受け入れたかを返す。それより前の版は Finished が来れば受け入れた。
                return Ok(version < 5 || accepted);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        tracing::warn!("OS file drag: the drop target did not finish within {FINISH_TIMEOUT:?}");
        Ok(false)
    }

    /// 届いている event を全部処理する: データの要求 (`SelectionRequest`) に答え、受け取る側の返事を写す。
    /// `XdndFinished` が来たら、その「受け入れた」bit を返す。
    fn pump(&mut self) -> Result<Option<bool>> {
        let x = self.x;
        let mut finished = None;
        while let Some(event) = x.conn.poll_for_event()? {
            match event {
                Event::SelectionRequest(e) if e.selection == x.atoms.XdndSelection => {
                    answer(x, &self.data, self.time, &e)?;
                }
                Event::ClientMessage(e) => {
                    let d = e.data.as_data32();
                    let Some(t) = self.target.as_mut().filter(|t| t.window == d[0]) else { continue };
                    if e.type_ == x.atoms.XdndStatus {
                        t.accepted = d[1] & 1 != 0;
                        t.awaiting = None;
                    } else if e.type_ == x.atoms.XdndFinished {
                        finished = Some(d[1] & 1 != 0);
                    }
                }
                _ => {}
            }
        }
        x.conn.flush()?;
        Ok(finished)
    }

    fn escape_down(&self) -> bool {
        let Some(code) = self.escape else { return false };
        self.x
            .conn
            .query_keymap()
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some_and(|k| k.keys[usize::from(code / 8)] & (1 << (code % 8)) != 0)
    }
}

fn send(x: &X, t: &Target, message: u32, data: [u32; 5]) -> Result<()> {
    let event = ClientMessageEvent::new(32, t.window, message, data);
    x.conn.send_event(false, t.dest, EventMask::NO_EVENT, event)?;
    Ok(())
}

fn escape_keycode(conn: &RustConnection) -> Option<u8> {
    let (min, max) = (conn.setup().min_keycode, conn.setup().max_keycode);
    let map = conn.get_keyboard_mapping(min, max.checked_sub(min)?.checked_add(1)?).ok()?.reply().ok()?;
    let per = usize::from(map.keysyms_per_keycode);
    if per == 0 {
        return None;
    }
    let i = map.keysyms.chunks(per).position(|syms| syms.first() == Some(&XK_ESCAPE))?;
    u8::try_from(i).ok()?.checked_add(min)
}

/// X server の今の時刻 (selection を持つときに CurrentTime を使わない — ICCCM 2.1)。自分の窓の property を
/// 書いて、返ってくる `PropertyNotify` の時刻を読む。
fn server_time(x: &X, window: Window) -> Result<u32> {
    x.conn.change_property8(PropMode::APPEND, window, AtomEnum::WM_NAME, AtomEnum::STRING, &[])?;
    x.conn.flush()?;
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        match x.conn.poll_for_event()? {
            Some(Event::PropertyNotify(e)) if e.window == window => return Ok(e.time),
            Some(_) => {}
            None => std::thread::sleep(Duration::from_millis(1)),
        }
    }
    Ok(CURRENT_TIME)
}

/// 渡すデータの各形式。
struct DragData {
    uri_list: Vec<u8>,
    plain: Vec<u8>,
}

impl DragData {
    fn new(paths: &[PathBuf]) -> Self {
        use std::os::unix::ffi::OsStrExt as _;
        let mut uri_list = Vec::new();
        let mut plain = Vec::new();
        for p in paths {
            // file URI は絶対パス (相対だと最初の区切りが host に読まれる)。
            let p = std::path::absolute(p).unwrap_or_else(|_| p.clone());
            uri_list.extend_from_slice(b"file://");
            for &b in p.as_os_str().as_bytes() {
                if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
                    uri_list.push(b);
                } else {
                    uri_list.extend_from_slice(format!("%{b:02X}").as_bytes());
                }
            }
            uri_list.extend_from_slice(b"\r\n");
            plain.extend_from_slice(p.as_os_str().as_bytes());
            plain.push(b'\n');
        }
        Self { uri_list, plain }
    }
}

/// データの要求に答える (ICCCM 2.2: property に書いて `SelectionNotify` を返す。答えられない形式は property None)。
/// `MULTIPLE` は答えない (XDND の受け取る側は使わない)。
fn answer(x: &X, data: &DragData, owned_since: u32, e: &SelectionRequestEvent) -> Result<()> {
    let a = &x.atoms;
    // 古い client は property を None で頼む — その時は target を property に使う (ICCCM 2.2)。
    let property = if e.property == NONE { e.target } else { e.property };
    let written = if e.target == a.TARGETS {
        let targets = [a.TARGETS, a.TIMESTAMP, a.TEXT_URI_LIST, a.TEXT_PLAIN_UTF8, a.UTF8_STRING];
        x.conn.change_property32(PropMode::REPLACE, e.requestor, property, AtomEnum::ATOM, &targets)?;
        true
    } else if e.target == a.TIMESTAMP {
        x.conn.change_property32(PropMode::REPLACE, e.requestor, property, a.INTEGER, &[owned_since])?;
        true
    } else if e.target == a.TEXT_URI_LIST {
        x.conn.change_property8(PropMode::REPLACE, e.requestor, property, a.TEXT_URI_LIST, &data.uri_list)?;
        true
    } else if e.target == a.TEXT_PLAIN_UTF8 || e.target == a.UTF8_STRING {
        x.conn.change_property8(PropMode::REPLACE, e.requestor, property, e.target, &data.plain)?;
        true
    } else {
        false
    };
    let notify = SelectionNotifyEvent {
        response_type: x11rb::protocol::xproto::SELECTION_NOTIFY_EVENT,
        sequence: 0,
        time: e.time,
        requestor: e.requestor,
        selection: e.selection,
        target: e.target,
        property: if written { property } else { NONE },
    };
    x.conn.send_event(false, e.requestor, EventMask::NO_EVENT, notify)?;
    x.conn.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `text/uri-list` は file URI (RFC 8089) で、予約外の byte (空白・非 ASCII・`+`) を百分率符号化する。
    #[test]
    fn uri_list_percent_encodes_non_unreserved_bytes() {
        let data = DragData::new(&[PathBuf::from("/tmp/a b/声+1.wav"), PathBuf::from("/x/k-1_2.~wav")]);
        assert_eq!(
            String::from_utf8(data.uri_list).unwrap(),
            "file:///tmp/a%20b/%E5%A3%B0%2B1.wav\r\nfile:///x/k-1_2.~wav\r\n"
        );
        assert_eq!(String::from_utf8(data.plain).unwrap(), "/tmp/a b/声+1.wav\n/x/k-1_2.~wav\n");
    }
}
