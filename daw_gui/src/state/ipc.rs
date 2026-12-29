//! S3b-1: AppData state group (IpcState)。 docs/plan_arch_refactor.md §7.5
//! の分割表に従って app.rs の AppData から機械移送したフィールド群。

use std::sync::{Arc, Mutex};

use common::plugin_db::PluginDatabase;
use common::protocol::{AudioCommand, PluginCommand};
use tokio::sync::mpsc::UnboundedSender;

use crate::dispatcher::{BackgroundDispatcher, JobDispatcher};

/// `(device_id, param_id)` の複合キー。 生タプルにしないのは、 positional
/// キーと見分けが付かなくなる (arch-lint / 読み手の双方) ため。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DeviceParamKey {
    pub device_id: u64,
    pub param_id: u32,
}

/// UI スレッドが直接読む shmem のハンドル (poller スレッドが読む分は `main.rs` の `PollerHandles`)。
#[derive(Default)]
pub struct ShmHandles {
    /// AudioBridge (エディタの絵を撮りながらの書き出しで、音の進みを決める)。
    pub audio: Option<Arc<common::audio_bridge::AudioBridgeHandle>>,
    /// MetricsBridge (xrun カウンタのクリア用)。
    pub metrics: Option<Arc<common::metrics_bridge::MetricsBridgeHandle>>,
    /// `docs/plan_daw_screen_mv.md` P4: 可視化の絵が読む device scope (EQ の scope は poller が読む)。
    pub device_scope: Option<Arc<common::device_scope_bridge::DeviceScopeBridgeHandle>>,
    /// 描いた FM4 の画面が、鳴っている中身を要求する面 (中身は poller が読む)。
    pub fm4_view: Option<Arc<common::fm4_view::Fm4ViewBridge>>,
}

pub struct IpcState {
    // PDC の入力となる「plugin が報告した latency」 は daw_gui では **持たない**。
    // plugin_host からの `PluginEvent::PluginLatencyChanged` を
    // `AudioCommand::SetDeviceLatency` としてそのまま engine へ中継し、
    // track / master の合計は `compile_schedule` が device chain から導出する
    // (r.md #9: 集計値を `Song` に書き戻すと保存され、 開き直しで「開いただけで `*`」)。

    // -------- Resource monitor (r.md #3) --------
    /// 集計済みリソース指標 (DSP load / system CPU / fps / xrun / mem)。 poller
    /// (DSP/xrun/buffer) / sysinfo スレッド (CPU/mem) / runner (fps) が別々に
    /// 更新し、 status bar 常駐メーターと詳細パネルが読む。
    pub metrics: common::metrics_bridge::ResourceMetrics,
    /// UI スレッドが直接読む daw_audio との shmem。GUI mode のみ `Some`、script / test は `None`。
    pub shm: ShmHandles,
    /// per-plugin の直近 `process()` 時間 (μs、instance token キー)。poller が plugin host の計測面から読んで
    /// `MetricsTick` で届ける (枠の割り当て / 解放は plugin host の仕事で、GUI は読むだけ)。
    pub plugin_us: std::collections::HashMap<common::protocol::InstanceToken, u32>,

    // -------- Plugin database / picker --------
    pub plugin_db: Option<Arc<PluginDatabase>>,

    // -------- IPC senders --------
    pub audio_tx: Option<UnboundedSender<AudioCommand>>,
    /// `send_atomic` の入れ子の深さ。`BeginAtomic` / `EndAtomic` を送るのは一番外側だけ
    /// (engine の括りは入れ子にできない)。
    pub atomic_depth: u32,
    pub plugin_tx: Option<UnboundedSender<PluginCommand>>,
    /// 子プロセス自動再起動 supervisor (`bootstrap::ChildSupervisor`)。
    /// production (GUI mode) では `Some`、 script / test 経路では `None`。
    /// `ChildDisconnected` event 受信時に `respawn(kind)` で新 child を
    /// spawn + handshake + Session/OpenWorkerPool 再送し、 新 tx で
    /// `audio_tx` / `plugin_tx` を差し替える。
    pub supervisor: Option<Arc<crate::bootstrap::ChildSupervisor>>,
    /// 落ちた子プロセスを自動で起こし直すか。headless の `--script` は false — 検証の途中で子が落ちたことを
    /// 起こし直しで隠さない (オーディオデバイスの切り替えのように **こちらが頼む** 起こし直しは、false でも通る)。
    pub respawn_crashed_children: bool,
    /// (A1 r.md #8) オーディオセッションの実サンプルレート (= daw_audio が報告した
    /// デバイス実レート、 `bootstrap.sample_rate`)。 拍↔sample 変換 (seek / export
    /// range / clip 尺) はこの値を使い、 engine と一致させる。 session-only。
    pub sample_rate: u32,
    /// いまの daw_audio の代 (`AudioBridgeHandle::generation`)。違う代の
    /// [`AppEvent::Telemetry`](crate::event::AppEvent::Telemetry) は捨てる。
    pub audio_generation: u64,
    /// 直近の child 切断時刻 (kind 別)。短時間に閾値以上切断したら crash-loop と
    /// 判断して自動 respawn を止める (= 落ちるプラグインを抱えたプロジェクトで
    /// respawn→reload→再 crash の無限ループに陥り GUI が固まるのを防ぐ)。session-only。
    pub child_disconnect_log: Vec<(common::protocol::ChildKind, std::time::Instant)>,
    /// plugin host が、このプラグインの呼び出しから戻らない (`handler::stuck_plugin`)。
    pub stuck_plugin: Option<crate::handler::stuck_plugin::StuckPlugin>,
    /// いまの焼き込み (Bounce / Glue の 1 本) の番号。焼くたびに進む。engine の焼き込みは全タブで 1 本なので、
    /// タブごとに数えない (別のタブの返事と取り違える)。
    pub bake_request: u64,


    // -------- Plugin load tracking (A7 race-condition fix) -----------
    /// v29: `SetSlotPlugin` の要求世代 counter (AppData-wide 単調増加 =
    /// per-device 単調増加を含意)。 送信ごとに bump して
    /// `pending_plugin_loads` へ記録する。
    pub(crate) next_plugin_load_generation: u64,

    // -------- Background workers --------
    pub rescan_result: Arc<Mutex<Option<PluginDatabase>>>,
    pub is_rescanning: bool,

    /// 背景スレッド (autosave / playhead poll / MIDI / IPC bridge / VOICEVOX
    /// 合成 / plugin DB rescan) からメインスレッドへ `AppEvent` を送るための
    /// dispatcher。 production は `WinitDispatcher` (`AppEventSender`
    /// ラップ)、 test は `RecordingDispatcher` (Mutex<Vec> に蓄積)。
    pub event_proxy: Arc<dyn BackgroundDispatcher>,

    /// daw_gui が spawn する使い捨ての子プロセス (VOICEVOX engine・plugin の scan / probe) を
    /// job (`crate::job`) に入れる口。daw_gui を閉じたら一緒に止まる。production は `JobHandleDispatcher`、
    /// test は `NoopJobDispatcher`。
    pub child_job: Arc<dyn JobDispatcher>,
}
