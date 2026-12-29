//! plugin-main の run loop に、プラグインが登録する fd とタイマーを載せる。
//!
//! OS が配ってくれる共通の message queue は無いので、プラグインの GUI
//! (X11 の接続の fd・内部の再描画タイマー) はホストの main thread の event loop に自分を登録して回してもらう。
//! 規格の口は 2 つ:
//!
//! - CLAP: `ext/posix-fd-support.h` (`register_fd` / `modify_fd` / `unregister_fd` → `on_fd`) と
//!   `ext/timer-support.h` (`register_timer` / `unregister_timer` → `on_timer`)。どれも `[main-thread]`。
//! - VST3: `Linux::IRunLoop` (`iplugview.h` の "Linux specific"。`IPlugFrame` と、ホストの context の queryInterface で渡す。
//!   `registerEventHandler` / `registerTimer` → `IEventHandler::onFDIsSet` / `ITimerHandler::onTimer`)。
//!   SDK の editorhost (`samples/vst-hosting/editorhost/source/platform/linux/runloop.cpp`) と同じ形。
//!
//! 登録簿は plugin-main スレッドの thread-local ([`enter`] の間だけ在る) で、他のスレッドからの登録は断る
//! (どちらの規格も main thread の呼び出し)。plugin-main の `poll(2)` が [`append_pollfds`] の fd と
//! [`next_deadline`] の期限で起き、[`dispatch`] が来たものをプラグインへ配る。
//!
//! **配っている間に登録簿が変わる** (コールバックの中で登録 / 解除される) ので、配る前に「誰に配るか」を写し取って
//! 借用を手放し、配る直前にまだ登録されているかを見直す。外した登録 (VST3 の handler の `ComPtr`) も借用の外で
//! 落とす (`release` がプラグインのデストラクタを走らせ、それがまた解除を呼びうる)。プラグインが消える前には
//! [`purge`] で、そのプラグインの登録を全部外す (解除し忘れたプラグインのコールバックを、解放済みのコードへ呼ばない)。
//!
//! `process()` の中に居るプラグインの登録には、戻ってくるまで配らない ([`Gate`])。来ていた fd は、その間 poll に載せない (読まれ
//! ないので空回りする)。
//!
//! 壊れた fd で空回りしない: `POLLNVAL` (登録したまま close された) の登録は外す。`POLLHUP` / `POLLERR` は 1 回
//! プラグインへ知らせ (CLAP は `CLAP_POSIX_FD_ERROR`)、それでも登録が残っていれば、`modify_fd` / 登録し直すまで
//! poll に載せない (どちらも条件が消えない限り poll が即座に返り続ける)。

use std::cell::RefCell;
use std::time::{Duration, Instant};

use clap_sys::ext::posix_fd_support::{CLAP_EXT_POSIX_FD_SUPPORT, CLAP_POSIX_FD_ERROR, CLAP_POSIX_FD_READ, CLAP_POSIX_FD_WRITE, clap_plugin_posix_fd_support};
use clap_sys::ext::timer_support::{CLAP_EXT_TIMER_SUPPORT, clap_plugin_timer_support};
use clap_sys::plugin::clap_plugin;
use vst3::ComPtr;
use vst3::Steinberg::Linux::{IEventHandler, IEventHandlerTrait, ITimerHandler, ITimerHandlerTrait};

use crate::main_watch;
use crate::process_watch::{Gate, Reach};

/// 登録の持ち主 (CLAP: その instance の `clap_host` の番地 / VST3: 登録した `IRunLoop` を実装する物の番地 = エディタの
/// `IPlugFrame`、DSO の context、instance の context のどれか)。
/// [`purge`] の鍵。
pub type Owner = usize;

/// fd に何かが来たときに呼ぶ相手。
#[derive(Clone)]
pub enum FdTarget {
    /// `plugin` は登録のときにはまだ無いことがある (`init` の中の登録) ので、配るときに引く。
    Clap { plugin: fn(Owner) -> *const clap_plugin },
    Vst3(ComPtr<IEventHandler>),
}

/// タイマーの期限に呼ぶ相手。
#[derive(Clone)]
pub enum TimerTarget {
    Clap { plugin: fn(Owner) -> *const clap_plugin },
    Vst3(ComPtr<ITimerHandler>),
}

struct FdEntry {
    owner: Owner,
    gate: Gate,
    fd: i32,
    /// `CLAP_POSIX_FD_*` の組 (VST3 は読み込みだけ — `onFDIsSet` は読めるときに呼ぶ)。
    flags: u32,
    target: FdTarget,
    /// `POLLHUP` / `POLLERR` を知らせ済み (module doc)。`modify_fd` で戻る。
    errored: bool,
    /// 来ているが、まだ配れない。
    held: bool,
}

impl FdEntry {
    fn is_polled(&self) -> bool {
        !self.errored && (!self.held || self.gate.reach() == Reach::Open)
    }
}

impl FdEntry {
    /// `owner` が `target` で `fd` に掛けた登録か。
    fn is(&self, owner: Owner, fd: i32, target: &FdTarget) -> bool {
        self.owner == owner
            && self.fd == fd
            && match (&self.target, target) {
                (FdTarget::Vst3(a), FdTarget::Vst3(b)) => a.as_ptr() == b.as_ptr(),
                _ => true,
            }
    }
}

struct TimerEntry {
    owner: Owner,
    gate: Gate,
    /// host が振る id (CLAP の `timer_id`)。プロセスの中で重ならない。
    id: u64,
    period: Duration,
    next: Instant,
    target: TimerTarget,
}

#[derive(Default)]
struct Registry {
    fds: Vec<FdEntry>,
    timers: Vec<TimerEntry>,
    next_timer_id: u64,
}

thread_local! {
    static REGISTRY: RefCell<Option<Registry>> = const { RefCell::new(None) };
}

/// plugin-main の頭で 1 回。戻り値を持っている間、このスレッドで登録を受け付ける。
pub fn enter() -> Entered {
    REGISTRY.with(|r| *r.borrow_mut() = Some(Registry { next_timer_id: 1, ..Registry::default() }));
    Entered
}

/// [`enter`] の印。落とすと登録簿を捨てる (plugin を全部畳んだ後)。
pub struct Entered;

impl Drop for Entered {
    fn drop(&mut self) {
        // 取り出してから (借用を手放してから) 落とす (module doc)。
        let registry = REGISTRY.with(|r| r.borrow_mut().take());
        drop(registry);
    }
}

impl Entered {
    /// 登録簿を **落とさずに** 手放す (wedge — 固まったプラグインのスレッドを残したまま抜けるとき)。残った VST3 の
    /// handler を `release` すると、固まったスレッドが握るロックをプラグインの中で待ちうる。
    pub fn leak(self) {
        let registry = REGISTRY.with(|r| r.borrow_mut().take());
        std::mem::forget(registry);
        std::mem::forget(self);
    }
}

/// このスレッドで登録を受け付けているか ([`enter`] の間)。
pub fn is_running() -> bool {
    with(|_| ()).is_some()
}

fn with<R>(f: impl FnOnce(&mut Registry) -> R) -> Option<R> {
    REGISTRY.with(|r| r.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

/// 登録の口 ([`register_fd`] / [`register_timer`]) の [`with`]。断った (plugin-main 以外のスレッド / [`enter`] の外 /
/// 配っている最中の再入) ことをログに残す — プラグインからは失敗の理由が見えない。
fn with_registering<R>(what: &str, owner: Owner, f: impl FnOnce(&mut Registry) -> R) -> Option<R> {
    let r = with(f);
    if r.is_none() {
        tracing::warn!(
            owner = format!("{owner:#x}"),
            thread = std::thread::current().name().unwrap_or("?"),
            "run loop: {what} refused (only on the plugin-main thread, outside a dispatch)"
        );
    }
    r
}

/// `keep` が false の登録を外し、外したものを返す (借用の外で落とすため)。
fn take_fds(r: &mut Registry, keep: impl Fn(&FdEntry) -> bool) -> Vec<FdEntry> {
    let (kept, removed) = std::mem::take(&mut r.fds).into_iter().partition(|e| keep(e));
    r.fds = kept;
    removed
}

fn take_timers(r: &mut Registry, keep: impl Fn(&TimerEntry) -> bool) -> Vec<TimerEntry> {
    let (kept, removed) = std::mem::take(&mut r.timers).into_iter().partition(|t| keep(t));
    r.timers = kept;
    removed
}

/// [`register_fd`] の結果 (VST3 は `kInvalidArgument` と `kResultFalse` を分けて返す)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Registered {
    Yes,
    /// 負の fd / 同じ持ち主の同じ fd (VST3 は同じ handler の同じ fd) の二重登録。
    InvalidArgument,
    /// 受け付けられない (plugin-main の外など — [`with_registering`] がログに残す)。
    Refused,
}

/// CLAP `register_fd` / VST3 `registerEventHandler`。同じ持ち主の同じ fd は 1 つまで (CLAP の規定)。VST3 は、別の
/// handler なら同じ fd を受ける。
pub fn register_fd(owner: Owner, gate: &Gate, fd: i32, flags: u32, target: FdTarget) -> Registered {
    if fd < 0 {
        return Registered::InvalidArgument;
    }
    with_registering("fd registration", owner, |r| {
        if r.fds.iter().any(|e| e.is(owner, fd, &target)) {
            return Registered::InvalidArgument;
        }
        tracing::debug!(owner = format!("{owner:#x}"), fd, flags, "run loop: fd registered");
        r.fds.push(FdEntry { owner, gate: gate.clone(), fd, flags, target, errored: false, held: false });
        Registered::Yes
    })
    .unwrap_or(Registered::Refused)
}

/// CLAP `modify_fd`。
pub fn modify_fd(owner: Owner, fd: i32, flags: u32) -> bool {
    with(|r| match r.fds.iter_mut().find(|e| e.owner == owner && e.fd == fd) {
        Some(e) => {
            e.flags = flags;
            (e.errored, e.held) = (false, false);
            true
        }
        None => false,
    })
    .unwrap_or(false)
}

/// CLAP `unregister_fd`。
pub fn unregister_fd(owner: Owner, fd: i32) -> bool {
    let removed = with(|r| take_fds(r, |e| !(e.owner == owner && e.fd == fd))).unwrap_or_default();
    !removed.is_empty()
}

/// VST3 `unregisterEventHandler` (その handler の登録を全部)。
pub fn unregister_fd_handler(owner: Owner, handler: *mut IEventHandler) -> bool {
    let removed = with(|r| {
        take_fds(r, |e| !(e.owner == owner && matches!(&e.target, FdTarget::Vst3(h) if h.as_ptr() == handler)))
    })
    .unwrap_or_default();
    !removed.is_empty()
}

/// CLAP `register_timer` / VST3 `registerTimer`。戻り値は host が振った id。`period_ms` は 1 以上 (0 は呼び側で断る
/// — VST3 は `kInvalidArgument`、CLAP は規定が無いので 1 ms に丸める)。
pub fn register_timer(owner: Owner, gate: &Gate, period_ms: u64, target: TimerTarget) -> Option<u64> {
    let period = Duration::from_millis(period_ms.max(1));
    with_registering("timer registration", owner, |r| {
        let id = r.next_timer_id;
        r.next_timer_id += 1;
        tracing::debug!(owner = format!("{owner:#x}"), id, period_ms, "run loop: timer registered");
        r.timers.push(TimerEntry { owner, gate: gate.clone(), id, period, next: Instant::now() + period, target });
        id
    })
}

/// CLAP `unregister_timer`。
pub fn unregister_timer(owner: Owner, id: u64) -> bool {
    let removed = with(|r| take_timers(r, |t| !(t.owner == owner && t.id == id))).unwrap_or_default();
    !removed.is_empty()
}

/// VST3 `unregisterTimer` (その handler の登録を全部)。
pub fn unregister_timer_handler(owner: Owner, handler: *mut ITimerHandler) -> bool {
    let removed = with(|r| {
        take_timers(r, |t| !(t.owner == owner && matches!(&t.target, TimerTarget::Vst3(h) if h.as_ptr() == handler)))
    })
    .unwrap_or_default();
    !removed.is_empty()
}

/// `owner` の登録を全部外す (そのプラグインを消す直前・直後)。
pub fn purge(owner: Owner) {
    let removed = with(|r| (take_fds(r, |e| e.owner != owner), take_timers(r, |t| t.owner != owner)));
    let Some((fds, timers)) = removed else { return };
    let n = fds.len() + timers.len();
    if n > 0 {
        tracing::info!(owner = format!("{owner:#x}"), n, "run loop: dropped registrations still in place");
    }
    // 借用の外で落とす (module doc)。
    drop((fds, timers));
}

/// `owner` の登録を、プラグインのコードに入らずに捨てる (handler を `release` しない)。`process()` から戻らない
/// プラグインを手放すとき: 配り続けると、固まったスレッドが握るロックを plugin-main が待ちうる。
pub fn abandon(owner: Owner) {
    let removed = with(|r| (take_fds(r, |e| e.owner != owner), take_timers(r, |t| t.owner != owner)));
    std::mem::forget(removed);
}

/// `owner` の登録の数 (fd とタイマー)。
pub fn count(owner: Owner) -> usize {
    with(|r| r.fds.iter().filter(|e| e.owner == owner).count() + r.timers.iter().filter(|t| t.owner == owner).count()).unwrap_or(0)
}

/// 落とすと `owner` の登録を全部外す ([`purge`])。プラグインの参照より **先に** 落とすこと: 解除し忘れた handler の
/// release は、プラグインのコードを呼ぶ。
pub struct Registrations(Owner);

impl Registrations {
    pub fn of(owner: Owner) -> Self {
        Self(owner)
    }
}

impl Drop for Registrations {
    fn drop(&mut self) {
        purge(self.0);
    }
}

/// poll の集合に、登録された fd を足す (`out` の末尾へ。[`dispatch`] は fd で突き合わせる)。
pub fn append_pollfds(out: &mut Vec<libc::pollfd>) {
    with(|r| {
        for e in r.fds.iter().filter(|e| e.is_polled()) {
            let mut events = 0;
            if e.flags & CLAP_POSIX_FD_READ != 0 {
                events |= libc::POLLIN;
            }
            if e.flags & CLAP_POSIX_FD_WRITE != 0 {
                events |= libc::POLLOUT;
            }
            out.push(libc::pollfd { fd: e.fd, events, revents: 0 });
        }
    });
}

/// 次に起きる時刻: 一番近いタイマーの期限か、配るのを止めている登録を見直す時刻。
pub fn next_deadline() -> Option<Instant> {
    let now = Instant::now();
    let next = |gate: &Gate, at: Instant| match gate.reach() {
        Reach::Open => Some(at),
        Reach::Held(recheck) => Some(at.max(now + recheck)),
        Reach::Gone => None,
    };
    with(|r| {
        let timers = r.timers.iter().filter_map(|t| next(&t.gate, t.next));
        timers.chain(r.fds.iter().filter(|e| e.held).filter_map(|e| next(&e.gate, now))).min()
    })
    .flatten()
}

/// poll の結果 (`polled` = [`append_pollfds`] が足した分) と期限の来たタイマーをプラグインへ配る。
///
/// poll の結果とは **fd で** 突き合わせる (位置ではない): `append_pollfds` から ここまでの間に X11 の event を
/// 配っていて (`os_loop`)、その中でプラグインが登録 / 解除しうる。
pub fn dispatch(polled: &[libc::pollfd], now: Instant) {
    // 写し取ってから借用を手放す (配っている間の登録 / 解除で RefCell が衝突しないように)。
    let (ready, closed) = with(|r| {
        let closed = take_fds(r, |e| {
            e.gate.reach() != Reach::Open || !polled.iter().any(|p| p.fd == e.fd && p.revents & libc::POLLNVAL != 0)
        });
        let mut ready: Vec<(Owner, i32, u32, FdTarget)> = Vec::new();
        for e in r.fds.iter_mut().filter(|e| !e.errored) {
            let Some(p) = polled.iter().find(|p| p.fd == e.fd) else { continue };
            // 待たせている間に、プラグインがほかの所で読み終えていることもある。
            e.held = p.revents != 0 && e.gate.reach() != Reach::Open;
            if p.revents == 0 || e.held {
                continue;
            }
            let mut flags = 0;
            if p.revents & libc::POLLIN != 0 {
                flags |= CLAP_POSIX_FD_READ;
            }
            if p.revents & libc::POLLOUT != 0 {
                flags |= CLAP_POSIX_FD_WRITE;
            }
            if p.revents & (libc::POLLERR | libc::POLLHUP) != 0 {
                flags |= CLAP_POSIX_FD_ERROR;
                tracing::warn!(owner = format!("{:#x}", e.owner), fd = e.fd, revents = p.revents, "run loop: fd hung up / errored");
            }
            ready.push((e.owner, e.fd, flags, e.target.clone()));
        }
        (ready, closed)
    })
    .unwrap_or_default();
    for e in &closed {
        tracing::warn!(owner = format!("{:#x}", e.owner), fd = e.fd, "run loop: fd closed while registered (POLLNVAL); unregistered");
    }
    drop(closed);
    for (owner, fd, flags, target) in ready {
        let still = with(|r| {
            let e = r.fds.iter_mut().find(|e| e.is(owner, fd, &target))?;
            e.held = e.gate.reach() != Reach::Open;
            if e.held {
                return None;
            }
            // 知らせるのは 1 回 (module doc)。プラグインが `modify_fd` / 登録し直すまで poll に載せない。
            e.errored |= flags & CLAP_POSIX_FD_ERROR != 0;
            Some(e.gate.owner())
        });
        let Some(device) = still.flatten() else { continue };
        let _call = main_watch::calling(device);
        match target {
            FdTarget::Clap { plugin } => clap_on_fd(plugin(owner), fd, flags),
            // VST3 は「読めるようになった」の知らせだけ (`IEventHandler::onFDIsSet`)。
            FdTarget::Vst3(handler) => unsafe { handler.onFDIsSet(fd) },
        }
    }

    let due = with(|r| r.timers.iter().filter(|t| t.next <= now).map(|t| (t.owner, t.id, t.target.clone())).collect::<Vec<_>>());
    for (owner, id, target) in due.unwrap_or_default() {
        let ticks = with(|r| {
            let t = r.timers.iter_mut().find(|t| t.owner == owner && t.id == id && t.gate.reach() == Reach::Open)?;
            // 寝過ごした分を連打しない (次の期限は今から数える)。
            t.next = now + t.period;
            Some(t.gate.owner())
        });
        let Some(device) = ticks.flatten() else { continue };
        let _call = main_watch::calling(device);
        match target {
            TimerTarget::Clap { plugin } => clap_on_timer(plugin(owner), id),
            TimerTarget::Vst3(handler) => unsafe { handler.onTimer() },
        }
    }
}

fn clap_on_fd(plugin: *const clap_plugin, fd: i32, flags: u32) {
    if plugin.is_null() {
        return;
    }
    // SAFETY: 登録の持ち主の plugin はまだ生きている (消す前に `purge` する)。拡張は配るときに引く。
    unsafe {
        let Some(get) = (*plugin).get_extension else { return };
        let ext = get(plugin, CLAP_EXT_POSIX_FD_SUPPORT.as_ptr()).cast::<clap_plugin_posix_fd_support>();
        if let Some(on_fd) = ext.as_ref().and_then(|e| e.on_fd) {
            on_fd(plugin, fd, flags);
        }
    }
}

fn clap_on_timer(plugin: *const clap_plugin, id: u64) {
    if plugin.is_null() {
        return;
    }
    // SAFETY: 同上。`timer_id` は `clap_id` (u32) — `register_timer` で振った id は u32 に収まる範囲だけ渡す。
    unsafe {
        let Some(get) = (*plugin).get_extension else { return };
        let ext = get(plugin, CLAP_EXT_TIMER_SUPPORT.as_ptr()).cast::<clap_plugin_timer_support>();
        if let (Some(on_timer), Ok(id)) = (ext.as_ref().and_then(|e| e.on_timer), u32::try_from(id)) {
            on_timer(plugin, id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_plugin(_: Owner) -> *const clap_plugin {
        std::ptr::null()
    }

    #[test]
    fn 登録は_enter_の間だけ受け付け_purge_で持ち主の分が消える() {
        let open = Gate::default();
        assert!(register_timer(1, &open, 10, TimerTarget::Clap { plugin: no_plugin }).is_none(), "enter 前は断る");
        let _entered = enter();
        let a = register_timer(1, &open, 10, TimerTarget::Clap { plugin: no_plugin }).unwrap();
        let b = register_timer(2, &open, 5, TimerTarget::Clap { plugin: no_plugin }).unwrap();
        assert_ne!(a, b);
        assert_eq!(register_fd(1, &open, 0, CLAP_POSIX_FD_READ, FdTarget::Clap { plugin: no_plugin }), Registered::Yes);
        assert_eq!(
            register_fd(1, &open, 0, CLAP_POSIX_FD_READ, FdTarget::Clap { plugin: no_plugin }),
            Registered::InvalidArgument,
            "同じ fd は 1 つまで"
        );
        let mut fds = Vec::new();
        append_pollfds(&mut fds);
        assert_eq!(fds.len(), 1);
        assert_eq!(fds[0].events, libc::POLLIN);
        assert!(next_deadline().is_some());
        purge(1);
        let mut fds = Vec::new();
        append_pollfds(&mut fds);
        assert!(fds.is_empty());
        assert!(!unregister_timer(1, a), "purge で消えている");
        assert!(unregister_timer(2, b));
        assert!(next_deadline().is_none());
    }

    fn poll_and_dispatch() {
        let mut fds = Vec::new();
        append_pollfds(&mut fds);
        unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, 0) };
        dispatch(&fds, Instant::now());
    }

    #[test]
    fn an_fd_read_elsewhere_while_held_does_not_keep_the_loop_awake() {
        use std::io::{Read, Write};
        use std::os::fd::AsRawFd;
        let _entered = enter();
        let watch = std::sync::Arc::new(crate::process_watch::ProcessWatch::default());
        let (mut rx, mut tx) = std::io::pipe().unwrap();
        register_fd(1, &Gate::of(&watch), rx.as_raw_fd(), CLAP_POSIX_FD_READ, FdTarget::Clap { plugin: no_plugin });
        tx.write_all(&[1]).unwrap();
        watch.enter();
        poll_and_dispatch();
        assert!(next_deadline().is_some(), "待たせている");
        rx.read_exact(&mut [0]).unwrap();
        watch.leave();
        poll_and_dispatch();
        assert!(next_deadline().is_none());
    }

    #[test]
    fn a_tick_is_not_lost_when_the_plugin_goes_back_into_process() {
        thread_local! {
            static WATCH: std::sync::Arc<crate::process_watch::ProcessWatch> = Default::default();
            static TICKS: std::cell::RefCell<Vec<Owner>> = Default::default();
        }
        fn tick(owner: Owner) -> *const clap_plugin {
            TICKS.with_borrow_mut(|t| t.push(owner));
            if owner == 1 {
                WATCH.with(|w| w.enter());
            }
            std::ptr::null()
        }
        let _entered = enter();
        let gate = WATCH.with(Gate::of);
        for owner in [1, 2] {
            register_timer(owner, &gate, 1000, TimerTarget::Clap { plugin: tick }).unwrap();
        }
        let due = Instant::now() + std::time::Duration::from_secs(2);
        dispatch(&[], due);
        assert_eq!(TICKS.take(), [1]);
        WATCH.with(|w| w.leave());
        dispatch(&[], due);
        assert_eq!(TICKS.take(), [2]);
    }
}
