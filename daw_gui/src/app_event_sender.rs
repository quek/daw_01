//! 別スレッドから UI スレッドへ `AppEvent` を送る口。
//!
//! winit 0.31 は user event (`EventLoop<T>`) を廃止し、`EventLoopProxy` は「起こす」ことしか
//! できない。そこで event の本体は `mpsc` で運び、`EventLoopProxy::wake_up` で loop を起こす。
//! 受け側 (`Runner`) は `proxy_wake_up` と `about_to_wait` の両方で [`AppEventReceiver::try_recv`] を空になるまで呼んで
//! する (about_to_wait の drain が、処理の途中で積まれた分を拾う)。loop がエラーで終わった後だけ [`AppEventReceiver::recv_timeout`]。

use std::sync::mpsc;

use winit::event_loop::EventLoopProxy;

use crate::app::AppEvent;

/// 送り先の受け側 (event loop) が既に無い。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppEventSendError;

/// `AppEvent` の送信側。clone して各スレッドへ配る。
#[derive(Clone)]
pub struct AppEventSender {
    tx: mpsc::Sender<AppEvent>,
    wake: EventLoopProxy,
}

impl AppEventSender {
    /// `event` を積み、event loop を起こす。受け側が破棄済みなら `Err`。
    ///
    /// # Errors
    /// 受け側 (`AppEventReceiver`) が drop 済みのとき。
    pub fn send_event(&self, event: AppEvent) -> Result<(), AppEventSendError> {
        self.tx.send(event).map_err(|_| AppEventSendError)?;
        self.wake.wake_up();
        Ok(())
    }
}

/// `AppEvent` の受信側。UI スレッドの `Runner` だけが持つ。
pub struct AppEventReceiver {
    rx: mpsc::Receiver<AppEvent>,
}

impl AppEventReceiver {
    /// 積まれている event を 1 つ取り出す。空 (または送信側が全部無い) なら `None`。
    pub fn try_recv(&self) -> Option<AppEvent> {
        self.rx.try_recv().ok()
    }

    /// 次の event を `limit` まで待つ (event loop が終わった後の `AppData::rescue_unsaved_docs` 用)。
    pub fn recv_timeout(&self, limit: std::time::Duration) -> Option<AppEvent> {
        self.rx.recv_timeout(limit).ok()
    }
}

/// 送受信の組を作る。`wake` は event loop の proxy (`EventLoop::create_proxy`)。
#[must_use]
pub fn channel(wake: EventLoopProxy) -> (AppEventSender, AppEventReceiver) {
    let (tx, rx) = mpsc::channel();
    (AppEventSender { tx, wake }, AppEventReceiver { rx })
}
