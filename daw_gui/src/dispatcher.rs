//! Background-thread → UI / OS 抽象。
//!
//! `AppData` は production も test も同じ trait object を保持する。
//!   - production: `WinitDispatcher` (winit `AppEventSender` ラップ),
//!     `JobHandleDispatcher` (`JobHandle` ラップ)
//!   - test: `RecordingDispatcher` (送られた `AppEvent` を `Mutex<Vec<_>>` に蓄積),
//!     `NoopJobDispatcher`
//!
//! これにより:
//!   - production コードに `Option` の擬装や test-only 分岐が入らない
//!   - `AppData::new` の引数から winit 依存が消え、 headless 環境
//!     (CI / `cargo test`) でも `AppData` を直接構築して
//!     `handle_event` の連鎖をテストできる
//!   - 将来 dispatch 種類が増えたら trait に method を追加 (KISS のまま)
//!
//! 設計指針: trait surface は 1 method (`send` / `spawn_std`) に絞り、
//! 「dispatch する」 ことだけを抽象化する。 状態管理 (lifecycle) は trait
//! の外で `Arc<Self>` の clone 数で制御する。

use std::sync::{Arc, Mutex};

use anyhow::Result;
use crate::app_event_sender::AppEventSender;

use crate::app::AppEvent;

// ---------------------------------------------------------------------------
// BackgroundDispatcher: bg thread → main thread への AppEvent 投入を抽象化
// ---------------------------------------------------------------------------

/// Background スレッド (autosave / playhead poll / MIDI / IPC bridge / VOICEVOX
/// 合成 / plugin DB rescan) から main thread の event loop へ `AppEvent` を
/// dispatch するための抽象。
///
/// production では winit の `AppEventSender` をラップ、 test では
/// 送信された event を `Mutex<Vec<_>>` に積む実装を使う。
///
/// `Send + Sync + 'static` は、 `Arc<dyn BackgroundDispatcher>` を background
/// thread に move するため。
pub trait BackgroundDispatcher: Send + Sync + 'static {
    /// `event` を main thread の event loop に送る。 失敗 (event loop 破棄済)
    /// は無視する (production では shutdown 競合、 test では未関心)。
    fn send(&self, event: AppEvent);
}

/// Production 実装: winit `AppEventSender` をラップ。
pub struct WinitDispatcher {
    proxy: AppEventSender,
}

impl WinitDispatcher {
    pub fn new(proxy: AppEventSender) -> Self {
        Self { proxy }
    }
}

impl BackgroundDispatcher for WinitDispatcher {
    fn send(&self, event: AppEvent) {
        let _ = self.proxy.send_event(event);
    }
}

/// Test 実装: 送られた `AppEvent` を `Mutex<Vec<_>>` に蓄積する。
/// テストで `recording.events()` で取り出して assert する。
#[derive(Default)]
pub struct RecordingDispatcher {
    events: Mutex<Vec<AppEvent>>,
}

impl RecordingDispatcher {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// 蓄積された event を取り出す (clear はしない)。
    pub fn events(&self) -> Vec<AppEvent> {
        self.events.lock().expect("recording mutex").clone()
    }

    /// 蓄積をクリアして取り出す。
    pub fn drain(&self) -> Vec<AppEvent> {
        std::mem::take(&mut *self.events.lock().expect("recording mutex"))
    }
}

impl BackgroundDispatcher for RecordingDispatcher {
    fn send(&self, event: AppEvent) {
        self.events.lock().expect("recording mutex").push(event);
    }
}

// ---------------------------------------------------------------------------
// JobDispatcher: child process を job の中に起こす処理を抽象化
// ---------------------------------------------------------------------------

/// VOICEVOX engine 等の child process を daw_gui の job (`crate::job`) の中に起こすための
/// 抽象。 production は `JobHandle::spawn_std`、 test は起こさない。
///
/// `'static` は、 lazy spawn する background thread に move するため。
pub trait JobDispatcher: Send + Sync + 'static {
    fn spawn_std(&self, cmd: std::process::Command) -> Result<std::process::Child>;
    /// stdin (パイプ) で頼みを受ける子。
    fn spawn_listening(&self, cmd: std::process::Command) -> Result<std::process::Child>;
}

/// Production 実装: `JobHandle` をラップ。
pub struct JobHandleDispatcher {
    job: Arc<crate::job::JobHandle>,
}

impl JobHandleDispatcher {
    pub fn new(job: Arc<crate::job::JobHandle>) -> Self {
        Self { job }
    }
}

impl JobDispatcher for JobHandleDispatcher {
    fn spawn_std(&self, cmd: std::process::Command) -> Result<std::process::Child> {
        self.job.spawn_std(cmd)
    }
    fn spawn_listening(&self, cmd: std::process::Command) -> Result<std::process::Child> {
        self.job.spawn_listening(cmd)
    }
}

/// Test 実装: 子を起こさずに断る。声のトラックを持つ曲を流すだけで `ensure_voicevox_engine` まで届くので、起こすと
/// PATH にある本物の VOICEVOX engine がテストの後も残る。
pub struct NoopJobDispatcher;

impl JobDispatcher for NoopJobDispatcher {
    fn spawn_std(&self, _cmd: std::process::Command) -> Result<std::process::Child> {
        anyhow::bail!("テストでは子プロセスを起こさない")
    }
    fn spawn_listening(&self, cmd: std::process::Command) -> Result<std::process::Child> {
        self.spawn_std(cmd)
    }
}
