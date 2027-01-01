//! 本体の中に出すプラグインエディタの受け側: plugin_host の wl-shell ([`editor_wire`]) から届く絵を、自前の
//! texture へ写して UI に渡す (docs/plan_daw_screen_mv.md §5.5)。
//!
//! 絵の取り込みと写しは専用のスレッドで行う (UI のフレームを待たせない)。UI は [`take_frame`] で窓の一覧を受け取り、
//! 描いた後に [`frame_drawn`] を呼ぶ (= プラグインの次の描画を促す)。

use std::collections::{BTreeMap, HashMap};
use std::os::fd::{AsRawFd as _, OwnedFd};
use std::os::unix::fs::FileExt as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, mpsc};
use std::time::{Duration, Instant};

use common::protocol::{DeviceAddr, ProjectKey};
use editor_wire::{Ask, BufferKind, CLIPBOARD_MAX, Link, Listener, ToGui, ToShell};
use daw_ui_renderer::dmabuf::{DmabufImage, DmabufPlane, importable_modifiers};
use daw_ui_renderer::{WindowPainter, WindowPixels, WindowTexture, wgpu};

/// GPU が写し終えるのを見に行く間。
const GPU_POLL: Duration = Duration::from_millis(1);
/// 接続を受けられなかったとき (fd が足りないなど)、次に試すまで。
const ACCEPT_RETRY: Duration = Duration::from_secs(1);
/// 描きかけの絵の完成を待つ上限。
const RENDER_WAIT: Duration = Duration::from_millis(50);
/// 接続が切れた後、GPU が読み終えるのを待つ上限。
const DRAIN_WAIT: Duration = Duration::from_secs(1);
/// `DRM_FORMAT_ARGB8888` (乗算済みアルファ) と、アルファを使わない `DRM_FORMAT_XRGB8888`。
const ARGB: u32 = u32::from_le_bytes(*b"AR24");
const XRGB: u32 = u32::from_le_bytes(*b"XR24");

/// エディタの X 窓 1 枚 (本体か、そこから開いたメニュー)。
#[derive(Clone)]
pub struct EditorWindow {
    pub device: DeviceAddr,
    /// メニューなら、親の X 窓。
    pub parent: Option<u32>,
    /// 親の左上からの位置。
    pub at: (i32, i32),
    /// 出た順 (親は子より先)。
    pub order: u64,
    /// 最新の絵 (まだ来ていなければ `None`)。大きさが変わると別のものになる。
    pub picture: Option<Arc<WindowTexture>>,
    /// いまの絵の番号 (窓を開き直しても、前の番号には戻らない)。
    pub serial: u64,
}

/// 絵を写す先の GPU。作り直されるたびに別のものになる。
struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    /// 最初の絵が来たときに作る (使わない起動では作らない)。
    painter: OnceLock<WindowPainter>,
}

impl Gpu {
    fn painter(&self) -> &WindowPainter {
        self.painter.get_or_init(|| WindowPainter::new(&self.device, &self.queue))
    }

    /// device を失っているか。wgpu は直に答えないので、小さい buffer の map が断られるかで見る。
    fn is_lost(&self) -> bool {
        // 失ったことは、次に命令を渡したときに分かる。
        self.queue.submit([]);
        let probe = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("editor link probe"),
            size: 4,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let refused = Arc::new(AtomicBool::new(false));
        let for_callback = refused.clone();
        probe.slice(..).map_async(wgpu::MapMode::Read, move |r| for_callback.store(r.is_err(), Ordering::Release));
        // 生きていれば、答えはまだ来ない (この後 `probe` を落とすと中止のエラーが来るが、もう見ない)。
        refused.load(Ordering::Acquire)
    }
}

/// runner に頼むこと。
pub enum Request {
    /// wl-shell から (カーソル・ロック・クリップボード)。
    Shell(Ask),
    /// このエディタの絵を GPU に取り込めなかった。
    CannotShow(DeviceAddr),
}

#[derive(Default)]
struct State {
    link: Option<Arc<Link>>,
    gpu: Option<Arc<Gpu>>,
    windows: BTreeMap<u32, EditorWindow>,
    /// 絵が変わって、まだ画面に出していない窓と、その絵が届いた時刻。
    undrawn: BTreeMap<u32, Instant>,
    /// 窓が出た順の番号。
    mapped: u64,
    /// 届いた絵の数。
    pictures: u64,
    /// 最後に頼んだ [`ToShell::CatchUp`] と、最後に返ってきた番号。
    catch_up: (u64, u64),
    requests: Vec<Request>,
    /// プラグインの側から最後にコピーされた文字列 (同じものを送り返すと、X の所有者を奪う)。
    copied: Option<String>,
    stats: Stats,
}

/// 1 秒ごとに debug ログへ出す計測 (`RUST_LOG=daw_gui::editor_link=debug`)。
#[derive(Default)]
struct Stats {
    since: Option<Instant>,
    frames: u32,
    commits: u32,
    /// 届いてから、それを描いたフレームを出し終えるまで。
    waits: Vec<Duration>,
}

impl Stats {
    fn frame(&mut self, undrawn: &BTreeMap<u32, Instant>) {
        if !tracing::enabled!(tracing::Level::DEBUG) {
            return;
        }
        self.frames += 1;
        self.waits.extend(undrawn.values().map(Instant::elapsed));
        let since = *self.since.get_or_insert_with(Instant::now);
        if since.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.waits.sort_unstable();
        let at = |q: usize| self.waits.get(self.waits.len() * q / 100).copied().unwrap_or_default();
        tracing::debug!(
            secs = since.elapsed().as_secs_f32(),
            frames = self.frames,
            commits = self.commits,
            median = ?at(50),
            p99 = ?at(99),
            "本体の中のエディタ"
        );
        *self = Self { since: Some(Instant::now()), ..Self::default() };
    }
}

struct Shared {
    path: PathBuf,
    state: Mutex<State>,
    /// UI を起こす口。
    wake: OnceLock<Box<dyn Fn() + Send + Sync>>,
    /// 起こしたのに、まだ [`take_frame`] されていない (続けて何度も起こさない)。
    woken: AtomicBool,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wake(&self) {
        if let Some(wake) = self.wake.get()
            && !self.woken.swap(true, Ordering::AcqRel)
        {
            wake();
        }
    }

    /// 描画中のフレームを待たずに、今すぐ起こす ([`State::requests`] を渡す)。
    fn wake_now(&self) {
        self.woken.store(false, Ordering::Release);
        self.wake();
    }
}

static SHARED: OnceLock<Option<Arc<Shared>>> = OnceLock::new();

/// 受け口 (初めて呼ぶと開く)。
fn shared() -> Option<&'static Arc<Shared>> {
    SHARED
        .get_or_init(|| {
            let listener = common::ipc::runtime_dir()
                .map_err(std::io::Error::other)
                .and_then(|dir| editor_wire::listen(dir.join(format!("daw_01_{}_editor.sock", std::process::id()))))
                .inspect_err(|e| tracing::warn!(%e, "エディタを本体の中に出す口を開けない"))
                .ok()?;
            let shared = Arc::new(Shared {
                path: listener.path().to_owned(),
                state: Mutex::default(),
                wake: OnceLock::new(),
                woken: AtomicBool::new(false),
            });
            let for_thread = shared.clone();
            std::thread::Builder::new()
                .name("editor-link".into())
                .spawn(move || serve(&for_thread, &listener))
                .inspect_err(|e| tracing::warn!(%e, "エディタの絵を受けるスレッドを起こせない"))
                .ok()?;
            Some(shared)
        })
        .as_ref()
}

/// plugin_host へ渡す受け口の場所 (初めて呼ぶと開く)。
#[must_use]
pub fn socket_path() -> Option<PathBuf> {
    shared().map(|s| s.path.clone())
}

/// 新しい絵が来たら `wake` を呼ばせる (最初の 1 回だけ効く)。
pub fn on_frame(wake: impl Fn() + Send + Sync + 'static) {
    if let Some(s) = shared() {
        let _ = s.wake.set(Box::new(wake));
    }
}

/// 絵を写す先の GPU を渡す / 作り直した。前の GPU の絵は捨てて、全部送り直してもらう。
pub fn set_gpu(device: &wgpu::Device, queue: &wgpu::Queue) {
    let Some(s) = shared() else { return };
    let gpu = Arc::new(Gpu { device: device.clone(), queue: queue.clone(), painter: OnceLock::new() });
    let mut st = s.lock();
    st.gpu = Some(gpu);
    st.windows.values_mut().for_each(|w| w.picture = None);
    if let Some(link) = st.link.clone() {
        greet(&link, device);
        send(&link, &ToShell::Resend);
    }
}

/// いまの窓の一覧 (UI のフレームの頭で呼ぶ)。
#[must_use]
pub fn take_frame() -> BTreeMap<u32, EditorWindow> {
    let Some(s) = shared() else { return BTreeMap::new() };
    s.woken.store(false, Ordering::Release);
    s.lock().windows.clone()
}

/// `device` のエディタの最新の絵と、その番号 (絵が変わると変わる)。
#[must_use]
pub fn picture_of(device: DeviceAddr) -> Option<(u64, Arc<WindowTexture>)> {
    let st = shared()?.lock();
    let w = st.windows.values().find(|w| w.device == device && w.parent.is_none())?;
    Some((w.serial, w.picture.clone()?))
}

fn gpu() -> Option<Arc<Gpu>> {
    shared()?.lock().gpu.clone()
}

/// プラグインの画面を、いまの音に追いつかせるよう頼む。返した番号を [`caught_up`] で見る。`None` = 繋がっていない。
#[must_use]
pub fn catch_up() -> Option<u64> {
    let mut st = shared()?.lock();
    let link = st.link.clone()?;
    st.catch_up.0 += 1;
    let seq = st.catch_up.0;
    drop(st);
    send(&link, &ToShell::CatchUp { seq });
    Some(seq)
}

/// [`catch_up`] の頼みが済んだか (繋がりが切れたら、もう来ないので `true`)。何が届いているかは [`ToGui::CaughtUp`]。
#[must_use]
pub fn caught_up(seq: u64) -> bool {
    shared().is_none_or(|s| {
        let st = s.lock();
        st.catch_up.1 >= seq
    })
}

/// 絵を読み戻す (GPU が読み終えるまで待つので、UI のスレッドでは呼ばない)。
pub fn read(picture: &WindowTexture) -> Result<WindowPixels, String> {
    gpu().ok_or("GPU がありません")?.painter().read(picture).map_err(|e| e.to_string())
}

/// 絵の入れ物を作る。
#[must_use]
pub fn new_picture(size: (u32, u32)) -> Option<WindowTexture> {
    gpu()?.painter().texture(size.0, size.1)
}

/// [`read`] で読んだ絵を入れる。
pub fn write(picture: &WindowTexture, pixels: &WindowPixels) {
    if let Some(gpu) = gpu() {
        gpu.painter().upload(picture, &pixels.bgra, pixels.size.0 * 4, pixels.opaque);
    }
}

/// wl-shell が頼んできた、カーソル・ロック・クリップボードの仕事を取り出す。
#[must_use]
pub fn take_requests() -> Vec<Request> {
    shared().map(|s| std::mem::take(&mut s.lock().requests)).unwrap_or_default()
}

/// 絵を受ける口が、wl-shell と繋がっているか (口が開いていなければ、開かずに `false`)。
#[must_use]
pub fn connected() -> bool {
    SHARED.get().and_then(Option::as_ref).is_some_and(|s| s.lock().link.is_some())
}

/// 受け口を片付ける (終了するとき)。
pub fn close() {
    if let Some(s) = SHARED.get().and_then(Option::as_ref) {
        let _ = std::fs::remove_file(&s.path);
    }
}

/// OS のクリップボードの文字列を、プラグインで貼り付けられるようにする。持ち主のアプリが応答しないと読み終わらない
/// ので、別のスレッドで読む。
pub fn offer_clipboard() {
    static READING: AtomicBool = AtomicBool::new(false);
    if READING.swap(true, Ordering::AcqRel) {
        return;
    }
    let read = || {
        use daw_ui_core::ClipboardProvider as _;
        let text = daw_ui_core::ArboardClipboard::new().get_text();
        READING.store(false, Ordering::Release);
        let Some(s) = shared() else { return };
        // 文字列が無い (画像など) / 長すぎるときも、前に渡した文字列が貼られないように、空を渡す。
        let mut text = text.unwrap_or_default();
        {
            let mut st = s.lock();
            if st.copied.as_ref() == Some(&text) {
                return;
            }
            // ここからは、X の所有者がプラグインではなくなる。
            st.copied = None;
        }
        if text.len() > CLIPBOARD_MAX {
            tracing::warn!(len = text.len(), max = CLIPBOARD_MAX, "クリップボードの文字列が長すぎるので、プラグインへ渡さない");
            text.clear();
        }
        send_input(&ToShell::Clipboard(text));
    };
    if let Err(e) = std::thread::Builder::new().name("clipboard".into()).spawn(read) {
        READING.store(false, Ordering::Release);
        tracing::warn!(%e, "クリップボードを読むスレッドを起こせない");
    }
}

/// 本体の中のエディタへの入力を送る。
pub fn send_input(msg: &ToShell) {
    if let Some(link) = shared().and_then(|s| s.lock().link.clone()) {
        send(&link, msg);
    }
}

/// メニューを、親の左上から `at` へ動かす (X 窓も一緒に動く)。
pub fn place_popup(xid: u32, at: (i32, i32)) {
    let Some(s) = shared() else { return };
    if let Some(w) = s.lock().windows.get_mut(&xid) {
        w.at = at;
    }
    send_input(&ToShell::PlacePopup { xid, at });
}

/// [`take_frame`] で受けた絵を画面に出した。
pub fn frame_drawn() {
    let Some(s) = shared() else { return };
    let mut st = s.lock();
    if st.windows.is_empty() {
        return;
    }
    let undrawn = std::mem::take(&mut st.undrawn);
    st.stats.frame(&undrawn);
    let link = st.link.clone().filter(|_| !undrawn.is_empty());
    drop(st);
    if let Some(link) = link {
        for xid in undrawn.into_keys() {
            send(&link, &ToShell::Drawn { xid });
        }
    }
}

fn send(link: &Link, msg: &ToShell) {
    match link.send_or_cut(msg, &[]) {
        // 1 message に入りきらない (千を超えるファイルをまとめて落とした など)。口はそのまま使える。
        Err(e) if e.kind() == std::io::ErrorKind::InvalidInput => tracing::warn!(%e, "wl-shell へ送れない"),
        Err(e) => tracing::debug!(%e, "wl-shell へ送れない"),
        Ok(()) => {}
    }
}

fn greet(link: &Link, device: &wgpu::Device) {
    let modifiers = importable_modifiers(device);
    // 取り込めない GPU では絞らない (絞ると、別の窓のエディタまで GPU で描けなくなる)。
    if !modifiers.is_empty() {
        send(link, &ToShell::Modifiers(modifiers));
    }
}

/// plugin_host が作り直されるたびに、次の接続を受ける。
fn serve(shared: &Shared, listener: &Listener) {
    loop {
        let link = match listener.accept() {
            Ok(l) => Arc::new(l),
            Err(e) => {
                tracing::warn!(%e, "エディタの絵の接続を受けられない");
                std::thread::sleep(ACCEPT_RETRY);
                continue;
            }
        };
        {
            let mut st = shared.lock();
            if let Some(gpu) = &st.gpu {
                greet(&link, &gpu.device);
            }
            st.link = Some(link.clone());
        }
        let e = Receiver::new(shared, link).run();
        tracing::info!(%e, "エディタの絵の接続が終わった");
        let mut st = shared.lock();
        st.link = None;
        st.windows.clear();
        st.undrawn.clear();
        st.copied = None;
        // 返事はもう来ない (すぐ繋ぎ直されても、待たせない)。
        st.catch_up.1 = st.catch_up.0;
        // 固定したまま居なくなったら、放す。
        st.requests.push(Request::Shell(Ask::Unlock { at: None }));
        drop(st);
        shared.wake_now();
    }
}

/// 届いた buffer の中身。
enum Source {
    /// [`Receiver::gpu`] に取り込んだもの。`fence` はその fd (相手の描画が終わると読める)。
    Gpu { image: Arc<DmabufImage>, fence: OwnedFd },
    Shm { file: std::fs::File, offset: u32, stride: u32 },
}

struct Buffer {
    size: (u32, u32),
    opaque: bool,
    source: Source,
}

/// 写し終えた image と、写したときの [`Receiver::generation`]。
type Done = (u64, Arc<DmabufImage>);

/// 1 本の接続を読む。
struct Receiver<'a> {
    shared: &'a Shared,
    link: Arc<Link>,
    /// 取り込み先の GPU と、その世代 (作り直されるたびに 1 増える)。
    gpu: Option<Arc<Gpu>>,
    generation: u64,
    buffers: HashMap<u64, Buffer>,
    /// 取り込めなかった buffer。
    rejected: std::collections::HashSet<u64>,
    /// GPU が読み終えた image の戻り口。image は、読み終わる前にも callback の中でも落とさない。
    done: (mpsc::Sender<Done>, mpsc::Receiver<Done>),
    /// いまの世代の GPU が読んでいる途中の数。
    in_flight: usize,
    scratch: Vec<u8>,
}

fn readable(fd: &OwnedFd, wait: Duration) -> bool {
    let mut p = libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    // SAFETY: 要素 1 つの配列として渡す。
    unsafe { libc::poll(&raw mut p, 1, i32::try_from(wait.as_millis()).unwrap_or(1)) != 0 }
}

impl<'a> Receiver<'a> {
    fn new(shared: &'a Shared, link: Arc<Link>) -> Self {
        Self {
            shared,
            link,
            gpu: None,
            generation: 0,
            buffers: HashMap::new(),
            rejected: Default::default(),
            done: mpsc::channel(),
            in_flight: 0,
            scratch: Vec::new(),
        }
    }

    /// 接続が切れるまで受ける。
    fn run(mut self) -> std::io::Error {
        let mut body = Vec::new();
        let e = loop {
            if self.in_flight > 0 && !readable(self.link.as_fd(), GPU_POLL) {
                self.collect_done();
                continue;
            }
            match self.link.recv::<ToGui>(&mut body, true) {
                Ok((msg, fds)) => self.on_message(msg, fds),
                Err(e) => break e,
            }
            self.collect_done();
        };
        // 途中の image は callback も持っているので、待ちきれなくても GPU より先には消えない。
        let since = Instant::now();
        while self.in_flight > 0 && since.elapsed() < DRAIN_WAIT {
            self.collect_done();
            std::thread::sleep(GPU_POLL);
        }
        e
    }

    /// GPU が作り直されていたら、前の GPU に取り込んだものを手放す (持ち続けると前の device が片付かず、callback も
    /// 来ない)。中身は送り直してもらえる ([`set_gpu`])。
    fn follow_gpu(&mut self) {
        let now = self.shared.lock().gpu.clone();
        if match (&now, &self.gpu) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        } {
            return;
        }
        self.gpu = now;
        self.generation += 1;
        self.in_flight = 0;
        self.buffers.retain(|_, b| matches!(b.source, Source::Shm { .. }));
    }

    /// GPU を進めて、読み終えた image を片付ける。待たない (待つと UI の submit を塞ぐ)。
    fn collect_done(&mut self) {
        self.follow_gpu();
        if self.in_flight > 0
            && let Some(gpu) = &self.gpu
        {
            let _ = gpu.device.poll(wgpu::PollType::Poll);
        }
        let done = self.done.1.try_iter().filter(|(generation, _)| *generation == self.generation).count();
        self.in_flight -= done;
    }

    fn on_message(&mut self, msg: ToGui, fds: Vec<OwnedFd>) {
        match msg {
            ToGui::Map { xid, editor, parent, at } => {
                let device = DeviceAddr::new(ProjectKey(editor.0), editor.1);
                let mut st = self.shared.lock();
                st.mapped += 1;
                let order = st.mapped;
                // もう出ている窓なら、位置が変わっただけ。
                let w = st.windows.entry(xid).or_insert(EditorWindow { device, parent, at, order, picture: None, serial: 0 });
                (w.device, w.parent, w.at) = (device, parent, at);
                drop(st);
                self.shared.wake();
            }
            ToGui::Unmap { xid } => {
                self.shared.lock().windows.remove(&xid);
                self.shared.wake();
            }
            ToGui::Buffer { id, width, height, kind } => {
                self.follow_gpu();
                self.rejected.remove(&id);
                tracing::debug!(id, width, height, ?kind, "エディタの buffer");
                match self.open((width, height), kind, fds) {
                    Ok(buffer) => {
                        self.buffers.insert(id, buffer);
                    }
                    Err(e) => {
                        self.buffers.remove(&id);
                        self.rejected.insert(id);
                        tracing::warn!(%e, id, "エディタの絵を取り込めない");
                    }
                }
            }
            ToGui::BufferGone { id } => {
                self.rejected.remove(&id);
                self.buffers.remove(&id);
            }
            ToGui::Commit { xid, buffer } => self.on_commit(xid, buffer),
            ToGui::CaughtUp { seq } => {
                let mut st = self.shared.lock();
                // 前の接続で頼んだ分が、遅れて届くことがある。
                st.catch_up.1 = st.catch_up.1.max(seq);
            }
            ToGui::Resending => self.follow_gpu(),
            ToGui::Ask(ask) => {
                let mut st = self.shared.lock();
                if let Ask::Clipboard(text) = &ask {
                    st.copied = Some(text.clone());
                }
                st.requests.push(Request::Shell(ask));
                drop(st);
                self.shared.wake_now();
            }
        }
    }

    fn open(&self, size: (u32, u32), kind: BufferKind, mut fds: Vec<OwnedFd>) -> Result<Buffer, String> {
        match kind {
            BufferKind::Shm { offset, stride, opaque } => {
                let file = std::fs::File::from(fds.pop().ok_or("no fd")?);
                Ok(Buffer { size, opaque, source: Source::Shm { file, offset, stride } })
            }
            BufferKind::Dmabuf { fourcc, modifier, planes } => {
                if fourcc != ARGB && fourcc != XRGB {
                    return Err(format!("format {fourcc:#x}"));
                }
                let gpu = self.gpu.as_ref().ok_or("no GPU")?;
                let planes: Vec<_> =
                    planes.iter().map(|p| DmabufPlane { offset: p.offset, stride: p.stride }).collect();
                let fence = fds.first().ok_or("no fd")?.try_clone().map_err(|e| e.to_string())?;
                let image = Arc::new(DmabufImage::import(&gpu.device, size, modifier, &planes, fds)?);
                Ok(Buffer { size, opaque: fourcc == XRGB, source: Source::Gpu { image, fence } })
            }
        }
    }

    /// 写せない絵を返す。
    fn give_back(&self, id: u64) {
        send(&self.link, &ToShell::Return { buffer: id });
    }

    fn on_commit(&mut self, xid: u32, id: u64) {
        let arrived = Instant::now();
        self.follow_gpu();
        let Some(gpu) = self.gpu.clone() else {
            self.give_back(id);
            return;
        };
        let Some(b) = self.buffers.get(&id) else {
            // 取り込めなかった buffer か、GPU を作り直す前のもの (送り直しが来る)。
            self.give_back(id);
            // GPU を失っている間の失敗は、絵のせいではない (作り直せば送り直しが来る)。
            if self.rejected.contains(&id) && !gpu.is_lost() {
                let mut st = self.shared.lock();
                if let Some(device) = st.windows.get(&xid).map(|w| w.device) {
                    st.requests.push(Request::CannotShow(device));
                }
                drop(st);
                self.shared.wake_now();
            }
            return;
        };
        let current = self.shared.lock().windows.get(&xid).and_then(|w| w.picture.clone());
        let made = current.filter(|p| p.size() == b.size).or_else(|| gpu.painter().texture(b.size.0, b.size.1).map(Arc::new));
        let Some(picture) = made else {
            self.give_back(id);
            return;
        };
        match &b.source {
            Source::Gpu { image, fence } => {
                // 相手が GPU の完了を待たずに commit する driver では、描き終わるまで待つ。
                readable(fence, RENDER_WAIT);
                let (link, done, held) = (self.link.clone(), self.done.0.clone(), (self.generation, image.clone()));
                self.in_flight += 1;
                gpu.painter().copy(&picture, image, b.opaque, move || {
                    send(&link, &ToShell::Return { buffer: id });
                    let _ = done.send(held);
                });
            }
            Source::Shm { file, offset, stride } => {
                // 相手が縮めうる file なので、mmap (SIGBUS) ではなく読む。
                let len = u64::from(*stride) * u64::from(b.size.1);
                let read = usize::try_from(len).ok().filter(|_| len <= 1 << 28).is_some_and(|len| {
                    self.scratch.resize(len, 0);
                    file.read_exact_at(&mut self.scratch, u64::from(*offset)).is_ok()
                });
                self.give_back(id);
                if !read {
                    return;
                }
                gpu.painter().upload(&picture, &self.scratch, *stride, b.opaque);
            }
        }
        let mut st = self.shared.lock();
        // 写している間に GPU が作り直されていたら、この絵は前の GPU のもの。
        if !st.gpu.as_ref().is_some_and(|now| Arc::ptr_eq(now, &gpu)) {
            return;
        }
        st.pictures += 1;
        let serial = st.pictures;
        if let Some(w) = st.windows.get_mut(&xid) {
            w.picture = Some(picture);
            w.serial = serial;
            st.undrawn.entry(xid).or_insert(arrived);
            st.stats.commits += 1;
        }
        drop(st);
        self.shared.wake();
    }
}
