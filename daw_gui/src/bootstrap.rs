//! Subprocess + IPC + shmem bootstrap、 GUI mode と script mode で共通化。
//!
//! `bootstrap_subprocess()` は daw_audio / daw_plugin_host を spawn し、
//! Unix domain socket で Hello / Ack handshake を行い、 audio shmem +
//! worker pool の各 OS リソースを作成して `Bootstrap` 構造体に
//! 詰めて返す。 GUI mode (`main.rs::run_gui`) と script mode
//! (`script::run_scripted`) は同じ `Bootstrap` を受け取り、 異なる driver
//! (winit event loop / boa script runtime) を被せる。
//!
//! v29 (`docs/plan_arch_refactor.md` §3): pipe は宛先ごとに型が分かれる。
//! gui→audio は [`AudioCommand`]、 audio→gui は [`AudioEvent`]、
//! gui→plugin_host は [`PluginCommand`]、 plugin_host→gui は
//! [`PluginEvent`]。 incoming は [`ChildEvent`] (2 pipe の多重化 enum) で
//! 1 本の channel に集約する。 handshake では子の Hello に載る
//! `protocol_fingerprint` を [`PROTOCOL_FINGERPRINT`] と照合し、 ビルド
//! 世代の混在 (silent misdecode) を接続時に検出する。
//!
//! (r.md #61) 解体は [`Bootstrap::shutdown`] が順序を書き下して行う。
//! 正常終了ではその前に [`crate::shutdown`] のシーケンスが子へ
//! `Shutdown` を送り、子が自分でプラグインを畳んで exit し終えている。
//! job はそこに間に合わなかったもの (crash / hang / VOICEVOX engine)
//! を回収する **backstop** で、正常終了の主経路ではない。

use std::sync::Arc;

use anyhow::{Context as _, Result};
use crate::background_run::RunProfile;
use common::audio_bridge::{AudioBridgeHandle, CHANNELS, DEFAULT_SAMPLE_RATE, MAX_FRAMES, shmem_id};
use common::audio_device::{AudioDeviceConfig, AudioDeviceInfo};
use common::metrics_bridge::{MetricsBridgeHandle, metrics_shmem_id};
use common::ipc::{ParentStream, Server};
use common::plugin_db::PluginDatabase;
use common::protocol::{
    AudioCommand, AudioEvent, AudioSession, ChildKind, PROTOCOL_FINGERPRINT, PluginCommand,
    PluginEvent, WorkerPoolSpec,
};
use common::wire::{read_msg, write_msg};
use tokio::process::Child;
use tokio::runtime::Runtime;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::job::JobHandle;

/// 2 本の pipe (daw_audio / daw_plugin_host) からの incoming event を
/// 1 本の channel に多重化する enum。 pipe 自体は [`AudioEvent`] /
/// [`PluginEvent`] で型分割されたまま、 GUI mode の `spawn_incoming_bridge` /
/// script mode の `pump_until` が単一 receiver で drain できるようにする。
#[derive(Debug, Clone, PartialEq)]
pub enum ChildEvent {
    Audio(AudioEvent),
    Plugin(PluginEvent),
}

/// 子の Hello が載せた `protocol_fingerprint` が親の
/// [`PROTOCOL_FINGERPRINT`] と一致しない (= 子 exe のビルドが古い)。
/// respawn 側はこれを downcast して「respawn loop に入らず、 make build を
/// 促す status message を出す」 分岐に使う (`docs/plan_arch_refactor.md` §3)。
#[derive(Debug, Clone, Copy)]
pub struct FingerprintMismatch {
    pub kind: ChildKind,
    pub child_fingerprint: u64,
}

impl std::fmt::Display for FingerprintMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "protocol fingerprint mismatch for {}: child={:#018x} parent={:#018x} \
             (daw_audio / daw_plugin_host のビルドが古い — make build を実行してください)",
            self.kind.as_str(),
            self.child_fingerprint,
            PROTOCOL_FINGERPRINT,
        )
    }
}

impl std::error::Error for FingerprintMismatch {}

/// 子プロセス起動 + IPC + shmem 全部を保持するセッション。 GUI mode と
/// script mode が共通で受け取る。 解体は [`Bootstrap::shutdown`] を呼ぶ
/// (drop 任せにすると解体順が宣言順という暗黙知に依存する — r.md #61)。
pub struct Bootstrap {
    /// daw_audio への IPC 送信 channel。
    pub audio_tx: UnboundedSender<AudioCommand>,
    /// daw_plugin_host への IPC 送信 channel。
    pub plugin_tx: UnboundedSender<PluginCommand>,
    /// 子プロセスからの incoming events (2 pipe 多重化)。 GUI mode では
    /// `spawn_incoming_bridge` がここから drain して `AppEventSender` に
    /// flow させる、 script mode では同期 `pump_until` が直接 drain する。
    /// 一度しか consume できないので `Option` で持って `take_incoming_rx`
    /// で取り出す。 script mode は struct 全体を move するので
    /// `incoming_rx` フィールドを直接見る。
    pub incoming_rx: Option<UnboundedReceiver<ChildEvent>>,
    /// Audio shmem ハンドル。 audio_bridge::AudioBridgeHandle は playhead /
    /// peak meter 等の state を保持する shared memory region を参照する。
    pub bridge: Arc<AudioBridgeHandle>,
    /// (A1 r.md #8) 解決済みオーディオセッションのサンプルレート (= daw_audio が開いた
    /// デバイスの実レート、 どれも開けなかったら `DEFAULT_SAMPLE_RATE`)。 GUI の拍↔sample
    /// 変換 (seek / export range / clip 尺) はこの値を使い、 engine と一致させる。
    /// respawn で変わりうるので AppData 側の複製は respawn 結果で更新する。
    pub sample_rate: u32,
    /// r.md #156: daw_audio が起動時に開いたオーディオデバイス (`AppData::audio_device.info` の初期値)。
    pub device_info: AudioDeviceInfo,
    /// resource monitor (r.md #3) の MetricsBridge ハンドル。 DSP load / xrun /
    /// per-plugin CPU を daw_audio / daw_plugin_host が書き、 poller と AppData
    /// (per-plugin 直接読み) が読む。
    pub metrics: Arc<MetricsBridgeHandle>,
    /// r.md #50 のマスター出力サンプルリング。daw_audio が `render_master_buffer`
    /// の出力を毎バッファ書き、テレメトリポーラの `MasterAnalyzer` が読む。
    pub scope: Arc<common::scope_bridge::ScopeBridgeHandle>,
    /// r.md #129 (§11.2): EQ Par のスペクトラム用 device ごとのサンプルリング。daw_audio が
    /// watch 中の device の出力を書き、テレメトリポーラが読む。
    pub device_scope: Arc<common::device_scope_bridge::DeviceScopeBridgeHandle>,
    pub fm4_view: Arc<common::fm4_view::Fm4ViewBridge>,
    /// 取りこぼした子プロセス (crash / hang / VOICEVOX engine) を回収する
    /// **backstop** の job。正常終了の主経路ではない ([`JobHandle`] の doc)。
    pub job: Arc<JobHandle>,
    /// 起動時に読み込んだ plugin database (CLAP / VST3 enumeration)。
    pub plugin_db: Option<Arc<PluginDatabase>>,
    /// pipe loop task と子プロセス Handle を生かす tokio runtime。
    /// 解体順 (children → runtime) は [`Bootstrap::shutdown`] が保証する。
    pub rt: Runtime,
    /// 子プロセス自動再起動用 supervisor。 pipe loop が break して
    /// `AudioEvent::ChildDisconnected` / `PluginEvent::ChildDisconnected` を
    /// 発火したら、 AppData が `supervisor.respawn_audio()` /
    /// `respawn_plugin()` で新 child を spawn + handshake + Session/
    /// OpenWorkerPool 再送し、 新 tx を受け取って AppData の `audio_tx` /
    /// `plugin_tx` を差し替える。 worker pool の event の
    /// keep-alive も supervisor が世代ごと管理する。
    pub supervisor: Arc<ChildSupervisor>,
    _worker_bridge: common::worker_bridge::WorkerBridgeHandle,
}

/// worker pool の現世代 state。 event 名は
/// `worker_wake_event_name(pid, generation, idx)` で mint され、 pool
/// 再構築 (= `OpenWorkerPool` 再送) のたびに generation を bump する —
/// poisoned pair (dispatch timeout 後) が残した stale な依頼と signal を
/// 旧世代へ隔離するため (`common::plugin_ref` の contract 参照)。 respawn 後、
/// 生存している側の子プロセスにも同じ世代を re-open させるために `spec` を
/// [`RespawnedAudio`] / [`RespawnedPlugin`] へ複製して返す。
struct WorkerPoolState {
    spec: WorkerPoolSpec,
    /// この世代の named event の **名前の持ち主** (`common::os_event::NamedEvent::create`)。 子はどちらも
    /// open するだけなので、 親が先に作っておくことで「両子の open 順序 race」を消す。 世代交代で古い世代は
    /// drop される (名前を消す)。 子はそれぞれ自分で開いたものを持つので、
    /// ここで落としても現役の pair は壊れない (呼ばれるのは世代交代 / 終了時のみ)。
    _events: Vec<common::os_event::NamedEvent>,
}

/// `respawn_audio` の結果。 呼び出し側 (AppData) は `tx` を差し替え、
/// `sample_rate` の複製を更新し、 生存側 plugin_host へ
/// `CloseWorkerPool` + `OpenWorkerPool(pool)` を送って新世代 pool に
/// 載せ替える。
pub struct RespawnedAudio {
    pub tx: UnboundedSender<AudioCommand>,
    /// 新しい daw_audio が開いたデバイスのレートを採用した session の実レート
    /// (デバイスを開けなかったら旧値を維持)。
    pub sample_rate: u32,
    pub pool: WorkerPoolSpec,
    /// r.md #156: 新しい daw_audio が開いたデバイス。
    pub device_info: AudioDeviceInfo,
}

/// `respawn_plugin` の結果。 呼び出し側 (AppData) は `tx` を差し替え、
/// 生存側 daw_audio へ `OpenWorkerPool(pool)` を送る (`CloseWorkerPool` は host が居なくなった時点で送ってある)。
pub struct RespawnedPlugin {
    pub tx: UnboundedSender<PluginCommand>,
    pub pool: WorkerPoolSpec,
}

/// 子プロセス re-spawn 用の context。 daw_audio / daw_plugin_host が
/// pipe break で死亡したとき、 `respawn_audio()` / `respawn_plugin()` で
/// 新 child を spawn + handshake + Session/OpenWorkerPool 再送し、 新
/// sender を返す。
///
/// 子プロセスは `Mutex<Option<Child>>` で保持 (= Drop で自動 kill、
/// 再 spawn 時は古い child を `start_kill` してから置換)。 OS 上の
/// shared memory は `Bootstrap` 側で保持し続けるので、 新 child は
/// OpenShared で join できる。 worker pool の named event は世代ごとに
/// 新規作成する (上記 [`WorkerPoolState`] 参照)。
pub struct ChildSupervisor {
    pid: u32,
    rt_handle: tokio::runtime::Handle,
    job: Arc<JobHandle>,
    /// (r.md #61) 終了シーケンスに入ったか。**pipe loop と共有**する。
    ///
    /// 子が自力で正常 exit すると pipe は **子側から先に閉じる**ので、
    /// reader が EOF を拾って crash とまったく同じ `ChildDisconnected` を
    /// 合成し、`handle_child_disconnected` が respawn を始めてしまう
    /// (「終了しようとしているのに子が生き返る」)。writer 側にだけあった
    /// 「意図的 teardown」の意図表現を reader にも通すためのフラグ。
    ///
    /// `tokio::select!` は writer / reader のどちらが先に完了するか非決定なので、
    /// 「tx を drop して writer を先に終わらせる」作戦では塞げない
    /// (子が先に exit すると reader が勝つ) — **reader 側の抑止が本質**。
    shutting_down: Arc<std::sync::atomic::AtomicBool>,
    /// 現在の session。 audio respawn で新しい daw_audio が開いたデバイスのレートを
    /// 採用して更新される (= 以後の plugin respawn も新レートで Session を
    /// 受ける)。
    session: std::sync::Mutex<AudioSession>,
    /// r.md #156: daw_audio に開かせるオーディオデバイス (handshake の `OpenDevice` で渡す)。所有者は
    /// `AppData::audio_device.config` で、これは「次に起こす daw_audio へ渡す写し」
    /// ([`Self::set_device_config`])。crash からの respawn も同じデバイスを開き直す。
    device_config: std::sync::Mutex<AudioDeviceConfig>,
    /// 起こし直す daw_audio の代を進める ([`AudioBridgeHandle::begin_generation`])。
    pub bridge: Arc<AudioBridgeHandle>,
    /// [`RunProfile::background`]。起こし直す子にも同じ条件を渡す。
    background: bool,
    /// r.md #156: 今の audio pipe loop の「こちらが終わらせるところ」flag (`audio_pipe_loop` の `retiring`)。
    /// respawn のたびに新しい loop 用の flag へ差し替える。
    audio_retiring: std::sync::Mutex<Arc<std::sync::atomic::AtomicBool>>,
    /// 同じ物の、plugin host の分。立てた後は、その host の知らせも捨てる。
    plugin_retiring: std::sync::Mutex<Arc<std::sync::atomic::AtomicBool>>,
    n_runners: u32,
    worker_bridge_shmem_id: String,
    /// worker pool の現世代 (event 名 + keep-alive)。
    pool: std::sync::Mutex<WorkerPoolState>,
    incoming_tx: UnboundedSender<ChildEvent>,
    audio_child: std::sync::Mutex<Option<Child>>,
    plugin_child: std::sync::Mutex<Option<Child>>,
}

impl ChildSupervisor {
    /// (r.md #61) 終了シーケンスの開始を pipe loop / respawn 経路へ伝える。
    /// 以後 pipe が切れても `ChildDisconnected` は合成されない。
    pub fn begin_shutdown(&self) {
        self.shutting_down
            .store(true, std::sync::atomic::Ordering::Release);
    }

    /// 子プロセスの生死を **非ブロッキング** で観測し、まだ生きている子を返す
    /// (空 = 全員 exit した)。
    ///
    /// 終了シーケンスの完了判定はこれ。返信 event ではなく **プロセスの exit
    /// そのもの** を真実源にするのは、「返事を書けた」と「プラグインを unload し
    /// 終えた」が別の事実だから。
    ///
    /// `tokio::process::Child::try_wait` は同期・非ブロッキング・runtime
    /// context 不要なので GUI メインスレッドから毎フレーム叩いてよい。
    /// exit を観測した子は slot を空にする — `try_wait` が `Some` を返すと
    /// tokio は内部を `FusedChild::Done` に遷移させ、以後 `raw_handle()` が
    /// `None` になる (= その `Child` は二度と `assign` できない) ため、
    /// 「観測済みの死骸」を持ち回らない。
    pub fn poll_live_children(&self) -> Vec<ChildKind> {
        let mut live = Vec::new();
        for (kind, slot) in [
            (ChildKind::Audio, &self.audio_child),
            (ChildKind::PluginHost, &self.plugin_child),
        ] {
            let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
            let Some(child) = guard.as_mut() else {
                continue; // 既に観測済み / respawn で手放した。
            };
            match child.try_wait() {
                Ok(Some(status)) => {
                    tracing::info!(?kind, ?status, "child process exited");
                    *guard = None;
                }
                Ok(None) => live.push(kind),
                Err(e) => {
                    // 観測できない子を「生きている」と報告し続けると deadline
                    // まで無駄に待つので、諦めて backstop に委ねる。
                    tracing::warn!(error = ?e, ?kind, "try_wait failed; giving up on observing this child");
                    *guard = None;
                }
            }
        }
        live
    }

    /// (r.md #61) 全子プロセスの exit を **有界に** 待つ (blocking)。frame loop を
    /// 持たない経路 (script mode) 用。GUI は `AppData::poll_shutdown` が frame
    /// ごとに非ブロッキングで同じ判定をする — 「何を送るか」の policy は
    /// `AppData::begin_shutdown` 1 箇所、ここは待ち方だけが違う。
    ///
    /// 戻り値 = 期限内に終わらなかった子 (空 = 全員 clean に exit)。
    pub fn wait_for_children_exit(&self, deadline: std::time::Instant) -> Vec<ChildKind> {
        loop {
            let live = self.poll_live_children();
            if live.is_empty() {
                return live;
            }
            if std::time::Instant::now() >= deadline {
                return live;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    /// (r.md #61) 期限内に終われなかった子を強制終了する (backstop)。
    /// `start_kill` は非同期を待たずに返る — 直後に `JobHandle::close` が
    /// 走るので、取りこぼしはそちらが確実に回収する。
    pub fn kill_remaining(&self) {
        for (kind, slot) in [
            (ChildKind::Audio, &self.audio_child),
            (ChildKind::PluginHost, &self.plugin_child),
        ] {
            let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(mut child) = guard.take() {
                tracing::warn!(?kind, "child did not exit in time; killing");
                let _ = child.start_kill();
            }
        }
    }

    /// 現在の session snapshot (sample_rate は respawn で更新されうる)。
    pub fn current_session(&self) -> AudioSession {
        self.session
            .lock()
            .map(|s| s.clone())
            .unwrap_or_else(|e| e.into_inner().clone())
    }

    /// worker pool の世代を bump し、 新しい event を mint して
    /// 現世代として保持する。 戻り値は新世代の `OpenWorkerPool` payload。
    fn rotate_worker_pool(&self) -> Result<WorkerPoolSpec> {
        let mut guard = self.pool.lock().unwrap_or_else(|e| e.into_inner());
        let generation = guard.spec.generation.wrapping_add(1).max(1);
        let state = build_worker_pool_state(
            self.pid,
            generation,
            self.n_runners,
            &self.worker_bridge_shmem_id,
        )?;
        let spec = state.spec.clone();
        // 旧世代の event はここで drop。 stale な signal
        //  は旧世代の名前空間ごと消える。
        *guard = state;
        Ok(spec)
    }

    /// r.md #156: 次に起こす daw_audio に開かせるデバイスを替える (今の daw_audio には効かない —
    /// 呼び出し側が続けて `respawn_audio` する)。
    pub fn set_device_config(&self, config: AudioDeviceConfig) {
        *self.device_config.lock().unwrap_or_else(|e| e.into_inner()) = config;
    }

    /// r.md #156: 今の daw_audio をこれからこちらが終わらせる (`AudioCommand::Shutdown` を送る直前に呼ぶ)。
    /// 以後その pipe が切れても `ChildDisconnected` は合成されない (crash として拾い直さない)。
    pub fn expect_audio_exit(&self) {
        self.audio_retiring
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .store(true, std::sync::atomic::Ordering::Release);
    }

    /// 固まっている daw_plugin_host を、待たずに終わらせる (起こし直す直前に呼ぶ。`ChildDisconnected` は合成されない)。
    pub fn kill_plugin_host(&self) {
        self.plugin_retiring.lock().unwrap_or_else(|e| e.into_inner()).store(true, std::sync::atomic::Ordering::Release);
        if let Some(child) = self.plugin_child.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
            && let Err(e) = child.start_kill()
        {
            tracing::warn!(error = ?e, "failed to kill the stuck daw_plugin_host");
        }
    }

    /// daw_audio を再起動する。 新しい daw_audio が開いたデバイスのレートを採用して
    /// session を再構築し (`docs/plan_arch_refactor.md` §3)、 新世代の
    /// worker pool を open した上で送信 channel を返す。
    pub fn respawn_audio(&self) -> Result<RespawnedAudio> {
        let (server, child, device_info) = self.spawn_and_handshake_one(ChildKind::Audio)?;
        let device_info = device_info.context("audio handshake returned no device info")?;

        // 開いたデバイスの実レートを session に採用 (どのデバイスも開けなかったら維持)。
        let session = {
            let mut guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
            if device_info.sample_rate > 0 {
                guard.sample_rate = device_info.sample_rate;
            }
            guard.clone()
        };
        let pool = self.rotate_worker_pool()?;

        let mut server = server;
        let session_msg = AudioCommand::Session(session.clone());
        let open_pool = AudioCommand::OpenWorkerPool(pool.clone());
        self.rt_handle.block_on(async {
            write_msg(&mut server, &session_msg).await?;
            write_msg(&mut server, &open_pool).await?;
            anyhow::Ok(())
        })?;

        let (tx, rx) = unbounded_channel::<AudioCommand>();
        let incoming_tx = self.incoming_tx.clone();
        let retiring = Arc::new(std::sync::atomic::AtomicBool::new(false));
        *self.audio_retiring.lock().unwrap_or_else(|e| e.into_inner()) = Arc::clone(&retiring);
        self.rt_handle.spawn(audio_pipe_loop(
            server,
            rx,
            incoming_tx,
            Arc::clone(&self.shutting_down),
            retiring,
        ));

        if let Ok(mut guard) = self.audio_child.lock() {
            *guard = Some(child);
        }
        tracing::info!("audio child respawned");
        Ok(RespawnedAudio {
            tx,
            sample_rate: session.sample_rate,
            pool,
            device_info,
        })
    }

    /// daw_plugin_host を再起動する。 現 session + 新世代 worker pool を
    /// 送った上で送信 channel を返す。
    pub fn respawn_plugin(&self) -> Result<RespawnedPlugin> {
        let (server, child, _hello) = self.spawn_and_handshake_one(ChildKind::PluginHost)?;
        let session = self.current_session();
        let pool = self.rotate_worker_pool()?;

        let mut server = server;
        let session_msg = PluginCommand::Session(session);
        let open_pool = PluginCommand::OpenWorkerPool(pool.clone());
        // r.md #36: 「エディタ窓で拾ってよいキー」 も Session / worker pool と同じ
        // **子起動ごとに必ず送る初期状態**。 respawn で送り忘れると plugin-host の
        // forwarded_keys が空のままになり、 プラグインエディタ上の Space が黙って
        // 効かなくなる (キーは素通しされるので症状が「何も起きない」= 気づけない)。
        let forwarded_keys = forwarded_editor_keys_cmd();
        self.rt_handle.block_on(async {
            write_msg(&mut server, &session_msg).await?;
            write_msg(&mut server, &open_pool).await?;
            write_msg(&mut server, &forwarded_keys).await?;
            anyhow::Ok(())
        })?;

        let (tx, rx) = unbounded_channel::<PluginCommand>();
        let incoming_tx = self.incoming_tx.clone();
        let retiring = Arc::new(std::sync::atomic::AtomicBool::new(false));
        // 前の host は、もう何を言っても古い。
        std::mem::replace(&mut *self.plugin_retiring.lock().unwrap_or_else(|e| e.into_inner()), Arc::clone(&retiring))
            .store(true, std::sync::atomic::Ordering::Release);
        self.rt_handle.spawn(plugin_pipe_loop(
            server,
            rx,
            incoming_tx,
            Arc::clone(&self.shutting_down),
            retiring,
        ));

        if let Ok(mut guard) = self.plugin_child.lock() {
            *guard = Some(child);
        }
        tracing::info!("plugin_host child respawned");
        Ok(RespawnedPlugin { tx, pool })
    }

    /// respawn の共通前段: 旧 child kill → pipe server 再作成 → spawn →
    /// Hello handshake (fingerprint 検証込み)。 audio pipe は
    /// `AudioEvent::Hello`、 plugin pipe は `PluginEvent::Hello` を受けるが、
    /// audio は続けて「開くデバイスを渡す → 開いたデバイスの報告を受ける」まで済ませ、その報告を返す
    /// (plugin は常に `None`)。
    fn spawn_and_handshake_one(
        &self,
        kind: ChildKind,
    ) -> Result<(ParentStream, Child, Option<AudioDeviceInfo>)> {
        // 1) 既存 child を kill / drop。 OS pipe の解放を待つ前提で、
        // 同じ endpoint を再利用する (= `Server::bind` を回す)。
        let child_slot = match kind {
            ChildKind::Audio => &self.audio_child,
            ChildKind::PluginHost => &self.plugin_child,
        };
        if let Ok(mut guard) = child_slot.lock()
            && let Some(mut c) = guard.take()
        {
            // 入れ子の compositor が死んで終わった plugin_host の次は、エディタを出さない形 (`none`) で起こす
            // (Xwayland が無い / 立ち上がらないのに nested で起こし直すと、同じ理由で落ち続ける)。
            if kind == ChildKind::PluginHost
                && c.try_wait().ok().flatten().and_then(|s| s.code()) == Some(crate::subprocess::EXIT_EDITOR_SHELL_LOST)
            {
                tracing::warn!("daw_plugin_host の入れ子 compositor が落ちた: 以後のエディタは出さずに respawn する");
                crate::subprocess::disable_editor_shell();
            }
            match kind {
                // r.md #156: 古い daw_audio が **デバイスを手放してから** 新しい方を起こす。ALSA の `hw:` の
                // ように同時に 1 つのプロセスからしか開けないデバイスでは、並んで走ると新しい方が開けずに既定の
                // デバイスへ戻ってしまう。待ちは有界 (落ちた子なら即座に返る)。
                ChildKind::Audio => retire_child_and_wait(&self.rt_handle, c),
                ChildKind::PluginHost => retire_child(&self.rt_handle, kind, c),
            }
        }
        if kind == ChildKind::Audio {
            self.bridge.begin_generation();
        }
        let device_config = self.device_config.lock().unwrap_or_else(|e| e.into_inner()).clone();

        let pipe = common::ipc::endpoint(self.pid, kind)?;
        let binary = match kind {
            ChildKind::Audio => "daw_audio",
            ChildKind::PluginHost => "daw_plugin_host",
        };

        // 2) 新 server を作成 → 子 spawn → handshake、 を tokio runtime 内で
        // 実行。 handshake に timeout を付ける: respawn は GUI main thread の
        // block_on で呼ばれるので、 新 child が Hello を送る前にハング/
        // crash すると main thread が永久に固まる。 有界に待って諦め、Err を返す
        // (audio はデバイスを開くところまでが handshake なので長め)。
        let timeout = match kind {
            ChildKind::Audio => AUDIO_HANDSHAKE_TIMEOUT,
            ChildKind::PluginHost => std::time::Duration::from_secs(5),
        };
        let pipe_for_spawn = pipe.clone();
        let job = self.job.clone();
        let background = self.background;
        self.rt_handle.block_on(async move {
            let server = Server::bind(&pipe_for_spawn)?;
            let mut child = crate::subprocess::spawn_sibling(binary, [&pipe_for_spawn], &job, background)?;
            let handshake_result = tokio::time::timeout(timeout, async {
                match kind {
                    ChildKind::Audio => {
                        let (info, server) = handshake_audio(server, &device_config, !background).await?;
                        Ok((Some(info), server))
                    }
                    ChildKind::PluginHost => {
                        let (_hello, server) = handshake_plugin(server).await?;
                        Ok((None, server))
                    }
                }
            })
            .await
            .context("respawn handshake timed out (new child died before handshake?)");
            let (device_info, server) = match handshake_result {
                Ok(Ok(v)) => v,
                Ok(Err(e)) | Err(e) => {
                    // fingerprint 不一致 / handshake 失敗した子は生かして
                    // おかない (pipe server はここで drop されるので子も
                    // 追随して exit するが、 明示 kill で即回収する)。
                    let _ = child.start_kill();
                    return Err(e);
                }
            };
            anyhow::Ok((server, child, device_info))
        })
    }
}

/// daw_audio との handshake の期限。Hello / Ack に加えて **デバイスを開く** ところまでを含む (r.md #156)。
/// 初回起動は遅くなり得るので、起動時と respawn で同じ余裕を持たせる。
const AUDIO_HANDSHAKE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// r.md #156: 置き換える古い daw_audio の exit を **有界に待ってから** 返る (期限を過ぎたら強制終了)。
///
/// pipe の親側は呼び出し前に閉じてある (`AppData` が `audio_tx` を落とす / 子が落ちている) ので、子は EOF を見て
/// stream を止め、デバイスを手放して exit する。GUI スレッドを止める待ちなので [`RETIRE_GRACE`] で打ち切る。
fn retire_child_and_wait(rt: &tokio::runtime::Handle, mut child: Child) {
    rt.block_on(async move {
        match tokio::time::timeout(RETIRE_GRACE, child.wait()).await {
            Ok(Ok(status)) => tracing::info!(?status, "retired daw_audio exited on its own"),
            Ok(Err(e)) => tracing::warn!(error = ?e, "failed to wait for retired daw_audio"),
            Err(_) => {
                tracing::warn!("retired daw_audio did not exit in time; killing");
                let _ = child.start_kill();
                let _ = child.wait().await;
            }
        }
    });
}

/// respawn で置き換えられた古い child に与える graceful exit の猶予。
/// [`crate::shutdown::DRAIN_TIMEOUT`] より短くして、終了シーケンス中に
/// respawn が絡んでも先に収束するようにする。
const RETIRE_GRACE: std::time::Duration = std::time::Duration::from_secs(3);

/// (r.md #61 同件) 置き換えられた古い child を **有界に待ってから** 強制終了する。
///
/// `ChildDisconnected` は「子の死」だけでなく **writer task の死**
/// (`write_msg` 失敗 = 16MB 超 encode 等) でも合成される。後者では子は
/// **生きていて active な plugin を抱えている**ので、旧実装の無条件
/// `start_kill()` は「強制 kill が正規経路になっている」という r.md #61 の
/// 指摘がそのまま当てはまる 2 つ目の箇所だった (プラグインの deactivate /
/// destroy が走らないまま SIGKILL)。
///
/// pipe loop が抜けた時点で親側の pipe half は read/write とも drop 済みなので、
/// 子は EOF を見て自分でプラグインを畳んで exit する。その猶予を与え、期限を
/// 過ぎたものだけ kill する。**GUI スレッドは待たない** (detached task)。
///
/// 猶予中は新旧の子が一瞬共存するが、worker pool の named event は
/// `rotate_worker_pool` が世代を bump し、shmem 名も incarnation 込みなので
/// 名前空間は衝突しない (`common::plugin_ref` の poisoning contract)。
fn retire_child(rt: &tokio::runtime::Handle, kind: ChildKind, mut child: Child) {
    rt.spawn(async move {
        match tokio::time::timeout(RETIRE_GRACE, child.wait()).await {
            Ok(Ok(status)) => {
                tracing::info!(?kind, ?status, "retired child exited on its own");
            }
            Ok(Err(e)) => {
                tracing::warn!(error = ?e, ?kind, "failed to wait for retired child");
            }
            Err(_) => {
                tracing::warn!(
                    ?kind,
                    grace_ms = RETIRE_GRACE.as_millis() as u64,
                    "retired child did not exit in time; killing"
                );
                let _ = child.start_kill();
            }
        }
    });
}

/// 子プロセスを spawn → handshake → Session / OpenWorkerPool 配信 →
/// pipe loop spawn まで一連の起動処理。 GUI mode と script mode の前段は
/// 完全に同一なのでこの 1 関数でカバー。
///
/// `device_config`: daw_audio に開かせるオーディオデバイス (r.md #156。`app_config.json` の値)。
pub fn bootstrap_subprocess(profile: RunProfile, device_config: AudioDeviceConfig) -> Result<Bootstrap> {
    let job = Arc::new(JobHandle::new()?);
    let rt = Runtime::new().context("failed to create tokio runtime")?;

    let pid = std::process::id();
    // A1 (r.md #8): sample_rate は暫定 (DEFAULT)。 daw_audio が handshake で報告する
    // 「開いたデバイスの実レート」で spawn_and_handshake 後に上書きする (= エンジンはハード
    // ウェアのレートで動く)。 shmem_id 等は sample_rate 非依存なのでここで確定。
    let mut session = AudioSession {
        shmem_id: shmem_id(pid),
        metrics_shmem_id: metrics_shmem_id(pid),
        scope_shmem_id: common::scope_bridge::scope_shmem_id(pid),
        device_scope_shmem_id: common::device_scope_bridge::device_scope_shmem_id(pid),
        fm4_view_shmem_id: common::fm4_view::fm4_view_shmem_id(pid),
        sample_rate: DEFAULT_SAMPLE_RATE,
        max_frames: MAX_FRAMES,
        channels: CHANNELS as u16,
        mute_output: profile.mute_output,
    };
    let bridge = Arc::new(
        AudioBridgeHandle::create(&session.shmem_id).context("failed to create audio shmem")?,
    );
    // resource monitor (r.md #3): DSP load / xrun / per-plugin CPU を集約する
    // 共有メモリ。 daw_gui (親) が create し、 daw_audio / daw_plugin_host が
    // session.metrics_shmem_id 経由で open する。
    let metrics = Arc::new(
        MetricsBridgeHandle::create(&session.metrics_shmem_id)
            .context("failed to create metrics shmem")?,
    );
    // r.md #50: マスター出力サンプルのリング。daw_audio が RT スレッドから書き、
    // daw_gui のテレメトリポーラが全メーターの計測元として読む。
    let scope = Arc::new(
        common::scope_bridge::ScopeBridgeHandle::create(&session.scope_shmem_id)
            .context("failed to create scope shmem")?,
    );
    // r.md #129: EQ Par のスペクトラム用 (device ごとのリング)。同じく daw_gui が create する。
    let device_scope = Arc::new(
        common::device_scope_bridge::DeviceScopeBridgeHandle::create(&session.device_scope_shmem_id)
            .context("failed to create device scope shmem")?,
    );
    // 鳴っている FM4 の中身 (daw_plugin_host が書き、テレメトリポーラと daw_audio の書き出しが読む)。
    let fm4_view = Arc::new(
        common::fm4_view::Fm4ViewBridge::create(&session.fm4_view_shmem_id)
            .context("failed to create fm4 view shmem")?,
    );
    tracing::info!(?session, "created audio session handles");

    let n_runners = pick_worker_count(profile.background);
    let worker_bridge_shmem_id = common::plugin_ref::worker_bridge_shmem_id(pid);
    let worker_bridge = common::worker_bridge::WorkerBridgeHandle::create(&worker_bridge_shmem_id)
        .context("failed to create worker_bridge shmem")?;
    // 初回 pool は generation 1 (respawn ごとに rotate_worker_pool が bump)。
    let pool_state = build_worker_pool_state(pid, 1, n_runners, &worker_bridge_shmem_id)?;
    tracing::info!(n_runners, n_pairs = pool_state.spec.n_pairs, "created plugin worker pool handles (generation 1)");

    let (audio_child, plugin_child, mut audio_server, mut plugin_server, device_info) =
        rt.block_on(spawn_and_handshake(&job, &device_config, profile.background))?;
    // A1 (r.md #8): daw_audio が開いたデバイスの実レートを session の SSoT にする。
    // どのデバイスも開けなかった (0) なら DEFAULT_SAMPLE_RATE のまま。
    if device_info.sample_rate > 0 {
        session.sample_rate = device_info.sample_rate;
    }
    tracing::info!(sample_rate = session.sample_rate, "resolved audio session sample rate");

    // worker を作らせるのは handshake (= daw_audio がデバイスを開き終えた) の後。デバイスのコールバックの
    // スレッドが worker より先に rtkit の枠を取ることがこの順に依っている (daw_audio の `settle_realtime`)。
    let open_pool_audio = AudioCommand::OpenWorkerPool(pool_state.spec.clone());
    let open_pool_plugin = PluginCommand::OpenWorkerPool(pool_state.spec.clone());
    let forwarded_keys = forwarded_editor_keys_cmd();
    rt.block_on(async {
        write_msg(&mut audio_server, &AudioCommand::Session(session.clone())).await?;
        write_msg(&mut plugin_server, &PluginCommand::Session(session.clone())).await?;
        write_msg(&mut audio_server, &open_pool_audio).await?;
        write_msg(&mut plugin_server, &open_pool_plugin).await?;
        // r.md #36: 転送対象キー (SHORTCUTS 由来) も起動時の初期状態として送る。
        write_msg(&mut plugin_server, &forwarded_keys).await?;
        anyhow::Ok(())
    })
    .context("failed to send audio session / worker pool")?;

    let (audio_tx, audio_rx) = unbounded_channel::<AudioCommand>();
    let (plugin_tx, plugin_rx) = unbounded_channel::<PluginCommand>();
    let (incoming_tx, incoming_rx) = unbounded_channel::<ChildEvent>();
    // (r.md #61) 終了シーケンスの合図。pipe loop / supervisor が共有する。
    let shutting_down = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let audio_retiring = Arc::new(std::sync::atomic::AtomicBool::new(false));
    rt.spawn(audio_pipe_loop(
        audio_server,
        audio_rx,
        incoming_tx.clone(),
        Arc::clone(&shutting_down),
        Arc::clone(&audio_retiring),
    ));
    let plugin_retiring = Arc::new(std::sync::atomic::AtomicBool::new(false));
    rt.spawn(plugin_pipe_loop(
        plugin_server,
        plugin_rx,
        incoming_tx.clone(),
        Arc::clone(&shutting_down),
        Arc::clone(&plugin_retiring),
    ));

    let plugin_db =
        load_or_build_plugin_db(&crate::dispatcher::JobHandleDispatcher::new(Arc::clone(&job)));

    let supervisor = Arc::new(ChildSupervisor {
        pid,
        rt_handle: rt.handle().clone(),
        job: job.clone(),
        session: std::sync::Mutex::new(session.clone()),
        device_config: std::sync::Mutex::new(device_config),
        bridge: Arc::clone(&bridge),
        background: profile.background,
        audio_retiring: std::sync::Mutex::new(audio_retiring),
        plugin_retiring: std::sync::Mutex::new(plugin_retiring),
        n_runners,
        worker_bridge_shmem_id: worker_bridge_shmem_id.clone(),
        pool: std::sync::Mutex::new(pool_state),
        incoming_tx,
        audio_child: std::sync::Mutex::new(Some(audio_child)),
        plugin_child: std::sync::Mutex::new(Some(plugin_child)),
        shutting_down,
    });

    Ok(Bootstrap {
        audio_tx,
        plugin_tx,
        incoming_rx: Some(incoming_rx),
        bridge,
        sample_rate: session.sample_rate,
        device_info,
        metrics,
        scope,
        device_scope,
        fm4_view,
        job,
        plugin_db,
        rt,
        supervisor,
        _worker_bridge: worker_bridge,
    })
}

impl Bootstrap {
    /// `incoming_rx` を 1 度だけ取り出す。 GUI mode は `spawn_incoming_bridge`
    /// に渡すために take、 script mode は host が `&mut self.incoming_rx` で
    /// 直接 poll する (= take せず option として残す)。
    pub fn take_incoming_rx(&mut self) -> Option<UnboundedReceiver<ChildEvent>> {
        self.incoming_rx.take()
    }

    /// (r.md #61) 明示的な解体。
    ///
    /// 旧実装は `drop(bootstrap)` 1 行で、実際に子が kill されるのは
    /// **`Arc<JobHandle>` の最後の 1 本が落ちた瞬間** (owner は
    /// `Bootstrap.job` / `ChildSupervisor.job` / `JobHandleDispatcher` の 3 つ) と
    /// いう暗黙知に依存していた。さらにフィールド宣言順の解体は doc の主張
    /// (「children → runtime の順」) と逆で、実際は `rt` が `supervisor` より
    /// 先に落ちていた。ここで順序を書き下して依存を消す。
    ///
    /// 正常終了ではここに来る時点で子は既に自力 exit 済み (= `shutdown`
    /// シーケンスが待ち合わせている) なので、kill も job close も空振りする。
    /// `already_drained` = 呼び出し側が既に子の exit を有界に待ち切っている。
    ///
    /// GUI (`crate::shutdown` のシーケンス) と script mode はどちらも
    /// `DRAIN_TIMEOUT` ぶん待ってからここへ来るので `true` を渡す。ここで
    /// **もう一度**新しい `DRAIN_TIMEOUT` を張ると、応答しないプラグインを
    /// 抱えた終了が合計 10 秒かかり、しかも後半 5 秒は event loop が止まった
    /// あとなのでメインウィンドウが凍ったまま画面に残る (compositor に「応答なし」
    /// 扱いされる)。`false` を渡すのは **シーケンスを通らずに来た経路**
    /// (event loop のエラー / `--script` の early return) だけ。
    pub fn shutdown(self, already_drained: bool) {
        let Bootstrap {
            audio_tx,
            plugin_tx,
            incoming_rx,
            bridge,
            metrics,
            scope,
            device_scope,
            fm4_view,
            job,
            plugin_db,
            rt,
            supervisor,
            _worker_bridge,
            sample_rate: _,
            device_info: _,
        } = self;

        // (1) 親側の pipe half を閉じる。sender を落とすと writer task が
        //     「rx closed = 意図的 teardown」で抜け、reader も畳まれる。
        //     子がまだ生きていれば EOF を見て自力 teardown に入る。
        supervisor.begin_shutdown();
        drop(audio_tx);
        drop(plugin_tx);
        drop(incoming_rx);

        // (2) シーケンスを通らずに来た経路だけ、子の exit を有界に待つ。
        //     いきなり強制 kill せず、pipe EOF 経由の graceful teardown に
        //     猶予を与えるため。既に待ち切っている場合は 1 回観測するだけ。
        let stragglers = if already_drained {
            supervisor.poll_live_children()
        } else {
            let deadline = std::time::Instant::now() + crate::shutdown::DRAIN_TIMEOUT;
            supervisor.wait_for_children_exit(deadline)
        };

        // (3) 期限内に終われなかった子を強制終了 (backstop の 1 段目)。
        if !stragglers.is_empty() {
            let names: Vec<&str> = stragglers.iter().map(|k| k.as_str()).collect();
            tracing::warn!(?names, "children still alive at bootstrap teardown; killing");
        }
        supervisor.kill_remaining();
        drop(supervisor);

        // (4) job を閉じる (backstop の 2 段目)。取りこぼした子と、
        //     handle を `std::mem::forget` している VOICEVOX engine の
        //     唯一の停止手段。`&self` なので Arc の refcount に依存しない。
        job.close();
        drop(job);

        // (5) shmem / worker bridge を解放してから runtime を落とす。
        //     Runtime の drop は blocking task の完了を待ちうるので最後。
        drop(bridge);
        drop(metrics);
        drop(scope);
        drop(device_scope);
        drop(fm4_view);
        drop(plugin_db);
        drop(_worker_bridge);
        drop(rt);
        tracing::info!("bootstrap shutdown complete");
    }
}

/// audio 側で plugin を依頼する runner (callback スレッド + audio worker) の数。pair は予備
/// (`common::worker_bridge::SPARE_PAIRS`) を足した数なので、合計が `MAX_WORKERS` に収まるようにする。
/// audio 側 runner (= 同時に走らせるプラグインの本数) をいくつにするか。
///
/// **out-of-process ホスティングでは、1 プラグインを同時に処理するのに 2 スレッド要る**
/// — 依頼して完了を待つ audio runner と、`process()` を回す plugin_host worker。
/// なので「論理コア数」をそのまま runner 数にすると、実際に立つスレッドはその 2 倍になる。
/// 旧実装は `論理コア - 1` で、32 論理 (物理 16) のマシンで 60 スレッドが高優先度で並んでいた。
///
/// 既定は **論理コア数の 5/4** (1 本も空けられない小さい PC では 3/4)。各トラックを先に描き溜める (`docs/plan_anticipative_render.md`) ので、runner が多くて個々の
/// `process()` が延びても周期の締め切りは割れず、使える CPU の量だけが効く。依頼した側は完了まで寝て待つので、
/// CPU を取り合うのは実質 1 本に 1 スレッド。論理コア数より少し多いのは、受け渡しの合間に空く CPU を埋めるため
/// (RT worker は 1 本の CPU を空けておくので、GUI は止まらない: `common::cpu_topology::spare_one_cpu`)。実測の表は同文書。
///
/// 検証用の起動は `background_run::WORKERS` 本。`DAW_AUDIO_WORKERS` で上書きできる。
fn pick_worker_count(background: bool) -> u32 {
    let n = std::env::var("DAW_AUDIO_WORKERS")
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
        .or_else(|| background.then_some(crate::background_run::WORKERS))
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map(|n| {
                    let spares = n.get() >= common::cpu_topology::MIN_CPUS_TO_SPARE;
                    (n.get() as u32 * if spares { 5 } else { 3 } / 4).max(1)
                })
                .unwrap_or(2)
        });
    n.clamp(1, common::worker_bridge::MAX_WORKERS as u32 - common::worker_bridge::SPARE_PAIRS)
}

/// 指定世代の worker pool state (event 名 + 親の keep-alive) を作る。
/// 名前は `worker_wake_event_name(pid, generation, idx)` — 世代を名前に
/// 含めることで、 旧世代 pair の stale な signal が新 pool に
/// 漏れない (`common::plugin_ref` の poisoning contract)。pair は runner の数 + 予備。
fn build_worker_pool_state(
    pid: u32,
    generation: u32,
    n_runners: u32,
    worker_bridge_shmem_id: &str,
) -> Result<WorkerPoolState> {
    let n_pairs = n_runners + common::worker_bridge::SPARE_PAIRS;
    let mut wake_names = Vec::with_capacity(n_pairs as usize);
    let mut done_names = Vec::with_capacity(n_pairs as usize);
    let mut events = Vec::with_capacity(2 * n_pairs as usize);
    for i in 0..n_pairs {
        let wn = common::plugin_ref::worker_wake_event_name(pid, generation, i);
        let dn = common::plugin_ref::worker_done_event_name(pid, generation, i);
        events.push(
            common::os_event::NamedEvent::create(&wn)
                .with_context(|| format!("failed to create wake event {i} (gen {generation})"))?,
        );
        events.push(
            common::os_event::NamedEvent::create(&dn)
                .with_context(|| format!("failed to create done event {i} (gen {generation})"))?,
        );
        wake_names.push(wn);
        done_names.push(dn);
    }
    Ok(WorkerPoolState {
        spec: WorkerPoolSpec {
            n_pairs,
            n_runners,
            generation,
            worker_bridge_shmem_id: worker_bridge_shmem_id.to_string(),
            wake_event_names: wake_names,
            done_event_names: done_names,
        },
        _events: events,
    })
}

async fn spawn_and_handshake(
    job: &JobHandle,
    device_config: &AudioDeviceConfig,
    background: bool,
) -> Result<(Child, Child, ParentStream, ParentStream, AudioDeviceInfo)> {
    let pid = std::process::id();
    let audio_pipe = common::ipc::endpoint(pid, ChildKind::Audio)?;
    let plugin_pipe = common::ipc::endpoint(pid, ChildKind::PluginHost)?;

    let audio_server = Server::bind(&audio_pipe)?;
    let plugin_server = Server::bind(&plugin_pipe)?;

    let audio_child = crate::subprocess::spawn_sibling("daw_audio", [&audio_pipe], job, background)?;
    let plugin_child = crate::subprocess::spawn_sibling("daw_plugin_host", [&plugin_pipe], job, background)?;

    // respawn 側 (5s timeout) と同様、 handshake 前に子が crash / hang すると
    // ここが無限ブロックし GUI が起動しないまま固まる。 初回起動は
    // respawn より遅くなり得るので余裕を持った 15s にする。
    // fingerprint 不一致 (= 古いビルド) もここで明示 fail する — decode が偶然
    // 通って silent misdecode のまま走り出すことを構造的に防ぐ。
    let (audio_result, plugin_result) = tokio::time::timeout(
        AUDIO_HANDSHAKE_TIMEOUT,
        async {
            tokio::try_join!(
                handshake_audio(audio_server, device_config, !background),
                handshake_plugin(plugin_server),
            )
        },
    )
    .await
    .context("initial handshake timed out (child process died before handshake?)")??;
    // A1 (r.md #8) / r.md #156: daw_audio が開いたデバイス (その `sample_rate` が session.sample_rate の SSoT)。
    let (device_info, audio_server) = audio_result;
    let (plugin_hello, plugin_server) = plugin_result;
    tracing::info!(?device_info, "audio handshake complete");
    tracing::info!(?plugin_hello, "plugin_host handshake complete");

    Ok((audio_child, plugin_child, audio_server, plugin_server, device_info))
}

/// daw_audio との handshake: `AudioEvent::Hello` を受けて fingerprint を
/// 検証し、 `AudioCommand::Ack` を返す。 不一致は [`FingerprintMismatch`]
/// で明示 fail (呼び出し側が downcast して respawn loop を止める)。
///
/// r.md #156: 続けて開くデバイス (`AudioCommand::OpenDevice`) を渡し、daw_audio が開いたデバイスの報告
/// (`AudioEvent::DeviceInfo`) を受けて返す。
async fn handshake_audio(
    server: Server,
    device_config: &AudioDeviceConfig,
    real_devices: bool,
) -> Result<(AudioDeviceInfo, ParentStream)> {
    let mut server = server.accept().await?;
    let hello: AudioEvent = read_msg(&mut server).await?;
    let AudioEvent::Hello {
        protocol_fingerprint,
        ..
    } = &hello
    else {
        anyhow::bail!("expected Hello from daw_audio, got {:?}", hello);
    };
    if *protocol_fingerprint != PROTOCOL_FINGERPRINT {
        return Err(FingerprintMismatch {
            kind: ChildKind::Audio,
            child_fingerprint: *protocol_fingerprint,
        }
        .into());
    }
    write_msg(&mut server, &AudioCommand::Ack).await?;
    write_msg(&mut server, &AudioCommand::OpenDevice { config: device_config.clone(), real_devices }).await?;
    match read_msg::<_, AudioEvent>(&mut server).await? {
        AudioEvent::DeviceInfo(info) => Ok((*info, server)),
        other => anyhow::bail!("expected DeviceInfo from daw_audio, got {:?}", other),
    }
}

/// daw_plugin_host との handshake: `PluginEvent::Hello` + fingerprint 検証 +
/// `PluginCommand::Ack`。
async fn handshake_plugin(server: Server) -> Result<(PluginEvent, ParentStream)> {
    let mut server = server.accept().await?;
    let hello: PluginEvent = read_msg(&mut server).await?;
    let PluginEvent::Hello {
        protocol_fingerprint,
        ..
    } = &hello
    else {
        anyhow::bail!("expected Hello from daw_plugin_host, got {:?}", hello);
    };
    if *protocol_fingerprint != PROTOCOL_FINGERPRINT {
        return Err(FingerprintMismatch {
            kind: ChildKind::PluginHost,
            child_fingerprint: *protocol_fingerprint,
        }
        .into());
    }
    write_msg(&mut server, &PluginCommand::Ack).await?;
    Ok((hello, server))
}

/// pipe loop の終わり方。 writer task は「write 失敗 = 子が読まない/パイプ死」
/// を true で返し、 「rx closed = 親側の意図的な teardown (respawn で tx
/// 差し替え / shutdown)」 を false で返す。 前者のみ `ChildDisconnected` を
/// 合成する — 従来は read 断しか検知せず、 writer task 死 (16MB 超 encode
/// 失敗等) が沈黙のゾンビになっていた (`docs/plan_arch_refactor.md` §3)。
///
/// (r.md #61) `shutting_down` が立っていたら **どちらの切れ方でも合成しない**。
/// 終了シーケンス中は子が自力 exit して pipe が **子側から先に閉じる**ので、
/// reader が EOF を拾って crash と同じ切断イベントを作り、respawn が走って
/// しまう。`tokio::select!` は writer / reader のどちらが先に完了するか非決定
/// なので、「tx を drop して writer を先に終わらせる」だけでは塞げない。
///
/// r.md #156: `retiring` はこの loop が相手にしている daw_audio を **こちらが終わらせるところ** か
/// (オーディオデバイスの切り替え — [`ChildSupervisor::expect_audio_exit`])。立っていれば同じく合成しない。
/// loop ごとに別の flag なので、起こし直した後の daw_audio の crash は今までどおり拾う。
async fn audio_pipe_loop(
    pipe: ParentStream,
    mut rx: UnboundedReceiver<AudioCommand>,
    incoming_tx: UnboundedSender<ChildEvent>,
    shutting_down: Arc<std::sync::atomic::AtomicBool>,
    retiring: Arc<std::sync::atomic::AtomicBool>,
) {
    // read/write half を別タスクに分けて read を絶対 cancel しない
    // (詳細は plugin_pipe_loop / daw_plugin_host::pipe_loop)。旧 select! 構造は
    // read_msg を write 発火で途中 cancel し stream を desync させていた。
    let (mut read_half, mut write_half) = tokio::io::split(pipe);
    let mut writer = tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            if let Err(e) = write_msg(&mut write_half, &msg).await {
                tracing::error!(error = ?e, ?msg, "failed to send message to daw_audio");
                return true; // writer death = 切断扱い
            }
        }
        false // tx dropped = 意図的 teardown
    });
    let reader_incoming = incoming_tx.clone();
    let mut reader = tokio::spawn(async move {
        loop {
            match read_msg::<_, AudioEvent>(&mut read_half).await {
                Ok(m) => {
                    if reader_incoming.send(ChildEvent::Audio(m)).is_err() {
                        tracing::info!("incoming receiver dropped; audio pipe loop exiting");
                        return false; // 受け手消滅 = shutdown
                    }
                }
                Err(e) => {
                    tracing::info!(error = ?e, "daw_audio pipe closed");
                    return true;
                }
            }
        }
    });
    let disconnected = tokio::select! {
        w = &mut writer => {
            reader.abort();
            w.unwrap_or(true)
        }
        r = &mut reader => {
            writer.abort();
            r.unwrap_or(true)
        }
    };
    if disconnected
        && !shutting_down.load(std::sync::atomic::Ordering::Acquire)
        && !retiring.load(std::sync::atomic::Ordering::Acquire)
    {
        // 子プロセス側 (or 自前 write) が die / decode 失敗で抜けたケース。
        // 上位 (AppData::handle_event) で respawn + state restore に拾ってもらう。
        let _ = incoming_tx.send(ChildEvent::Audio(AudioEvent::ChildDisconnected));
    }
    tracing::info!("audio pipe loop ended");
}

async fn plugin_pipe_loop(
    pipe: ParentStream,
    mut rx: UnboundedReceiver<PluginCommand>,
    incoming_tx: UnboundedSender<ChildEvent>,
    shutting_down: Arc<std::sync::atomic::AtomicBool>,
    retiring: Arc<std::sync::atomic::AtomicBool>,
) {
    // read_msg / write_msg (wire.rs の read_exact / write_all) は
    // cancellation-unsafe。旧構造の `select! { read_msg, rx.recv()=>write_msg }`
    // は、大きい message (例: 3.8MB の LoadSong response) の read 途中で write が
    // 発火すると read future を drop し消費済みバイトを捨てて stream を desync
    // させる (1GB garbage length → 切断ループの真因)。read/write half を別タスクに
    // 分けて read を絶対 cancel しない (daw_plugin_host::pipe_loop と同じ)。
    let (mut read_half, mut write_half) = tokio::io::split(pipe);
    let mut writer = tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            if let Err(e) = write_msg(&mut write_half, &msg).await {
                tracing::error!(error = ?e, ?msg, "failed to send message to plugin_host");
                return true;
            }
        }
        false
    });
    let reader_incoming = incoming_tx.clone();
    let reader_retiring = Arc::clone(&retiring);
    let mut reader = tokio::spawn(async move {
        loop {
            match read_msg::<_, PluginEvent>(&mut read_half).await {
                Ok(_) if reader_retiring.load(std::sync::atomic::Ordering::Acquire) => {}
                Ok(m) => {
                    if reader_incoming.send(ChildEvent::Plugin(m)).is_err() {
                        tracing::info!("incoming receiver dropped; pipe loop exiting");
                        return false;
                    }
                }
                Err(e) => {
                    tracing::info!(error = ?e, "plugin_host pipe closed");
                    return true;
                }
            }
        }
    });
    let disconnected = tokio::select! {
        w = &mut writer => {
            reader.abort();
            w.unwrap_or(true)
        }
        r = &mut reader => {
            writer.abort();
            r.unwrap_or(true)
        }
    };
    if disconnected
        && !shutting_down.load(std::sync::atomic::Ordering::Acquire)
        && !retiring.load(std::sync::atomic::Ordering::Acquire)
    {
        let _ = incoming_tx.send(ChildEvent::Plugin(PluginEvent::ChildDisconnected));
    }
    tracing::info!("plugin pipe loop ended");
}

fn load_or_build_plugin_db(
    job: &dyn crate::dispatcher::JobDispatcher,
) -> Option<Arc<PluginDatabase>> {
    use common::plugin_db::default_cache_path;
    if let Some(cache) = default_cache_path() {
        match PluginDatabase::load_from_file(&cache) {
            Ok(Some(mut db)) => {
                // builtin (VOICEVOX 等) はコードが Single Source of Truth。
                // 古い cache には欠落 / 旧版が混じりうるので、load 後に必ず
                // 最新の builtin descriptors を注入する (cache を消さずに新
                // builtin が反映され、vocal track の instrument ロードが通る)。
                db.ensure_builtins();
                tracing::info!(
                    count = db.entries().len(),
                    path = %cache.display(),
                    "loaded cached plugin database"
                );
                return Some(Arc::new(db));
            }
            Ok(None) => {
                tracing::info!(path = %cache.display(), "no plugin cache");
            }
            Err(e) => {
                tracing::warn!(error = ?e, "failed to load plugin cache");
            }
        }
        // 検証用の起動は、頼まれずに実物のプラグインを読み込まない。
        if crate::background_run::is_verification() {
            tracing::warn!("verification run without a plugin cache: only the builtin plugins are available; songs that use other plugins play without them");
            let mut db = PluginDatabase::default();
            db.ensure_builtins();
            return Some(Arc::new(db));
        }
        // 実ロードによる scan は plugin-host の `--scan-plugins` 使い捨てプロセスが行う
        // (GUI プロセスは dlopen しない、S5-3)。失敗時は builtin のみで起動する。
        match crate::subprocess::scan_plugins(job, &[], false) {
            Some(db) => {
                if let Err(e) = db.save_to_file(&cache) {
                    tracing::warn!(error = ?e, "failed to write plugin cache");
                } else {
                    tracing::info!(
                        count = db.entries().len(),
                        path = %cache.display(),
                        "wrote plugin database cache"
                    );
                }
                return Some(Arc::new(db));
            }
            None => {
                tracing::error!("plugin scan subprocess failed; starting with builtins only");
            }
        }
    }
    None
}

/// r.md #36: プラグインエディタ窓で拾ってよいキー (= `SHORTCUTS` の
/// `forward_from_external_window` が立った行) を plugin-host へ通知する command。
///
/// 「どのキーが何をするか」 の意味論は daw_gui 側の `SHORTCUTS` だけが持ち、
/// plugin-host には chord (数値) しか渡らない。 **子プロセス起動ごとに必ず送る
/// 初期状態** なので、 初回 bootstrap と respawn の両方から呼ぶ。
fn forwarded_editor_keys_cmd() -> PluginCommand {
    let chords: Vec<common::protocol::KeyChord> = crate::view::shortcuts::forwarded_editor_chords()
        .into_iter()
        .map(|(c, _)| c)
        .collect();
    PluginCommand::SetEditorForwardedKeys { chords }
}
