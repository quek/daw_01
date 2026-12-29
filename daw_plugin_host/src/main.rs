//! daw_plugin_host — CLAP / VST3 / builtin plugin をホストする子プロセス。
//!
//! v29 (`docs/plan_arch_refactor.md` §6): bookkeeping は
//! **安定 `device: DeviceAddr` keyed の単一 `HashMap<DeviceAddr, InstanceRecord>`** に
//! 一本化。旧 `(track, index)` positional キーの並行 4 map
//! (plugin_lookup / loaded_id_for_slot / loaded_meta_for_slot /
//! editor_windows) と、削除 / 並べ替え時の再キー儀式 (shift / permute) は
//! 全て削除 — reorder は Song 編集だけで完結し、plugin_host は順序概念を
//! 持たない (処理順は daw_audio の schedule が Song から compile する)。

mod ara;
mod audio_thread;
mod ara_host;
mod builtin;
mod clap_scan;
mod clean_state;
mod plugin_paths;
mod plugin_scan;
mod vst3_scan;
mod clap_host;
mod clap_notes;
#[cfg(test)]
mod clap_notes_tests;
mod clap_params;
mod clap_plugin;
mod clap_ports;
mod editor_host;
mod editor_keys;
mod gui_param_edits;
mod host_notify;
mod key_names;
mod load_bench;
mod lv2;
mod module_cache;
mod editor_dnd;
mod editor_focus;
mod editor_window;
mod loop_wake;
mod main_loop;
mod os_loop;
mod owed;
mod out_notes;
mod plugin_env;
mod param_board;
mod param_fold;
mod plugin_instance;
mod plugin_thread;
mod process_scaffold;
mod process_server;
mod process_watch;
mod startup;
/// 実物のプラグインを読み込むテストを、ユーザーの画面から切り離す。環境変数を書き換えてよいのはスレッドが 1 本の間だけなので、
/// テストのスレッドができる前 (`main` より前) に行う。
#[cfg(test)]
#[used]
#[unsafe(link_section = ".init_array")]
static DETACH_TESTS_FROM_SESSION: extern "C" fn() = {
    extern "C" fn detach() {
        for (name, value) in common::verification::DETACHED_SESSION_ENV {
            let (name, value) = (std::ffi::CString::new(name).unwrap(), std::ffi::CString::new(value).unwrap());
            // SAFETY: NUL 終端の文字列。まだスレッドは 1 本。
            unsafe { libc::setenv(name.as_ptr(), value.as_ptr(), 1) };
        }
    }
    detach
};

#[cfg(test)]
#[test]
fn tests_are_detached_from_the_user_session() {
    for (name, value) in common::verification::DETACHED_SESSION_ENV {
        assert_eq!(std::env::var(name).as_deref(), Ok(value));
    }
}

#[cfg(test)]
mod surge_tests;
mod quiesce;
mod restart;
mod selftest;
mod shell_link;
mod run_loop;
mod thread_timer;
mod unprocessed_edits;
#[cfg(test)]
mod unprocessed_edits_tests;
mod user_edit;
mod vst3_controller_feed;
mod vst3_enums;
mod vst3_events;
mod vst3_host;
mod vst3_params;
mod vst3_parts;
mod vst3_plugin;
#[cfg(test)]
mod vst3_plugin_tests;
mod vst3_stream;
mod vst3_units;
mod wsl_quirks;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use anyhow::Result;
use common::plugin_format::PluginFormat;
use common::plugin_ref::process_data_shmem_id;
use common::protocol::{AraArchive, AudioSession, DeviceAddr, InstanceToken, PluginCommand, PluginEvent, ProjectKey, SlotState, TailLength, WindowEdits};
use tokio::sync::mpsc as tmpsc;

use crate::host_notify::{HostNotify, NotifySender, Rescan, RestartKind};
use crate::plugin_instance::{HostCallbacks, LoadAudioFormat, LoadedPlugin, TransportContext, load_plugin};
use crate::process_server::{
    METRIC_SLOT_UNASSIGNED, PluginEntry, PluginRegistry, registry_holds, registry_insert, registry_release_metric_slot,
    registry_remove,
};

/// (r.md #5 ARA2) Thread-timer interval used by the plugin-main thread to
/// pump every loaded ARA document's `notifyModelUpdates`.
pub(crate) const ARA_NOTIFY_TIMER_MS: u32 = 30;

// ====================================================================
// plugin-main thread bookkeeping
// ====================================================================

/// 1 ロード済み plugin instance の全 bookkeeping (`docs/plan_arch_refactor.md`
/// §6)。旧 4 並行 map + shmem map + editor map を 1 record に併合。
/// **Field 宣言順 = drop 順が契約**: `plugin` (Drop 内で gui_destroy → FFI
/// destroy) が `editor` (窓の破棄) より先に落ちる。
struct InstanceRecord {
    plugin: Box<dyn LoadedPlugin>,
    /// Editor container window (open 中のみ Some)。`plugin` の後に drop。
    editor: Option<editor_window::EditorWindow>,
    /// GUI が要求した plugin id 文字列 (dedup キー — picker double-fire /
    /// 同プロジェクト 2 度目 LoadSong の再 emit 判定)。
    requested_id: String,
    /// 実際にロードされた descriptor id / 表示名 / パラアウト数 (dedup
    /// 再 emit 用キャッシュ)。
    loaded_id: String,
    name: String,
    aux_output_count: u8,
    aux_input_count: u8,
    /// instance が実際に持つ port 構成 (`PluginInstance::port_config`。再 emit 用キャッシュ)。
    ports: Option<common::port_config::PortConfig>,
    /// 読み込んだときに saved state を戻せなかった理由 (再 emit 用キャッシュ)。再 emit は state を戻し直さないので、
    /// 戻せなかった事実を言い直す — 言わないと、後の要求の応答だけを受理する daw_gui には「戻せた」と届く。
    state_load_error: Option<String>,
    /// この device の `ProcessData` shmem の RAII owner (作成者 = 本
    /// プロセス)。record が生きている間 mapping を保持する。
    shmem: common::process_data::ProcessDataHandle,
    shmem_id: String,
    /// この instantiation の token (`docs/plan_project_tabs.md` §1.3) — worker registry /
    /// metrics slot / shmem 名の incarnation を兼ねる。プロセス生存中に再利用しない。
    token: InstanceToken,
    /// plugin が頼んだ作り直し。
    restarts: restart::Restarts,
    /// 最後に聞いた遅れ (サンプル)。
    latency: u32,
    /// r.md #138: 最後に daw_gui へ送った鍵盤ごとの名前 (取り直しの変化検出用)。
    key_names: Vec<common::protocol::KeyName>,
    /// 作り直す前の実体の、最新の ARA アーカイブ。document を組むまでの間だけ持つ。daw_gui が渡すアーカイブは最後に
    /// 保存した時点の物で、その後の Melodyne の編集を持たない。
    unbuilt_ara: Option<AraArchive>,
    /// 作り直す前の実体の [`Self::editor_touch`]。
    carried_touch: u64,
    /// 窓での編集が処理を待っている。
    waiting: Option<unprocessed_edits::Waiting>,
    /// `process()` の中に居ない間にする仕事。
    owed: owed::Owed,
    /// param を聞き直すよう知らされた。
    rescan: Option<Rescan>,
}

impl InstanceRecord {
    /// 今の中身が、曲の設定を戻せなかったときの既定の値のままなら、その理由。窓で触った後は、今の中身がユーザーの設定。
    fn unrestored(&self) -> Option<&String> {
        self.state_load_error.as_ref().filter(|_| self.editor_touch() == 0)
    }

    /// エディタ窓へ届いた最後の入力の印 (`SlotState::editor_touch`)。
    fn editor_touch(&self) -> u64 {
        match self.plugin.editor_touch() {
            0 => self.carried_touch,
            mark => mark,
        }
    }

    /// `process()` から戻らないので、今の設定を聞けない。
    fn unanswered_state(&self, device_id: u64, window_edits: WindowEdits) -> SlotState {
        SlotState {
            device_id,
            data: None,
            controller_state: None,
            ara_archive: None,
            error: Some("応答していません".into()),
            editor_touch: self.editor_touch(),
            window_edits,
        }
    }

    /// 今の ARA の状態。
    fn ara_archive(&self) -> Option<AraArchive> {
        self.unbuilt_ara.clone().or_else(|| self.plugin.store_ara_archive())
    }

    /// worker の registry に載せる項目。
    fn registry_entry(&self, device: DeviceAddr) -> PluginEntry {
        PluginEntry {
            device,
            audio: self.plugin.audio_half(),
            process_data: self.shmem.ptr(),
            err_logged: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            metric_slot: METRIC_SLOT_UNASSIGNED,
            // r.md #87: ARA を bind した instance は musical timeline を song に固定する。
            transport_pinned_to_song: self.plugin.has_ara_session(),
        }
    }
}

/// 開いているプロジェクト (= タブ) ごとの状態。`SetProjectDir` で upsert、
/// `UnloadProject` で消える。
#[derive(Default)]
struct ProjectCtx {
    /// ARA WAV 解決等 (v29 時点では `AraClipSpec.source_wav` が常に絶対
    /// パスなので参照されないが、契約として保持)。
    project_dir: Option<PathBuf>,
}

/// Commands processed serially on the plugin-main thread. wire の
/// [`PluginCommand`] をそのまま運ぶ (protocol 分割で audio 専用 variant が
/// 消えたので 1:1 転送できる)。
enum HostMsg {
    Cmd(PluginCommand),
    Shutdown,
}

/// tokio の `#[tokio::main]` は使わない: `--editor-shell nested` の DISPLAY は、スレッドが main 1 本しか無い間に
/// 決める必要がある (`shell_link::early_init`、docs/plan_wayland_native.md §13.4)。
fn main() -> Result<()> {
    // 自分を exec し直すので、いちばん先。
    let library_warning = plugin_env::search_desktop_libraries();
    let mut early = shell_link::early_init();
    early.notes.extend(library_warning.map(shell_link::Note::Warn));
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    rt.block_on(startup::run(early))
}


// --- Plugin-main thread host state ------------------------------------------

/// plugin-main thread の全状態 + command handler 群。
struct PluginHost {
    session: AudioSession,
    /// 鳴っている FM4 の中身を画面へ返す面 (開けなければ、画面が動かないだけで音は出る)。
    fm4_view: Option<Arc<common::fm4_view::Fm4ViewBridge>>,
    evt_tx: tmpsc::UnboundedSender<PluginEvent>,
    notify_tx: NotifySender,
    pid: u32,
    /// `ProcessData` shmem 名の世代カウンタ (`process_data_shmem_id` の
    /// `incarnation`)。**リソースの作成者が名前を所有する = SSoT** なので
    /// daw_gui 側の `generation` (stale 応答ガード用の client 側カウンタ) は
    /// 借りない。instantiate ごとに bump するだけで、名前は不透明 String と
    /// して daw_gui → daw_audio へ素通しされる。
    /// 契約は `common::plugin_ref` の module doc を参照。
    next_shmem_incarnation: u64,
    /// **唯一の bookkeeping** (v29): 安定 device → record。
    instances: HashMap<DeviceAddr, InstanceRecord>,
    /// 読み込み済みモジュール (パス単位で 1 つ)。同じプラグインを N 本立てても DSO を
    /// 読み直さない。`crate::module_cache` の module doc に一次情報と実測。
    modules: module_cache::ModuleCache,
    /// worker pool が dispatch 中に読む registry の正本 (worker へは snapshot の受け渡しで届く)。
    registry: PluginRegistry,
    worker_pool: Option<process_server::WorkerPool>,
    /// pool を閉じても止まらなかった worker が `process()` の中にいる plugin の token。空でなくなったら plugin_host は
    /// pool を作り直せない (その plugin を別の worker が並行に呼ぶことになる) ので終わり、daw_gui の respawn に任せる。
    wedged: Vec<InstanceToken>,
    /// 書き出し / 焼き込みの最中 (`PluginCommand::SetRenderMode`)。
    rendering: bool,
    /// 焼き込みを終える要求に、まだ答えていない ([`Self::finish_bake_release`])。
    bake_released: Option<u64>,
    /// 開いているプロジェクト (= タブ) の帳簿。instance は `DeviceAddr.project` で
    /// 帰属するので、ここには project 単位の情報だけ。
    projects: HashMap<ProjectKey, ProjectCtx>,
    /// document の外に取っておく ARA の状態 (コピーが写す元、`ara::states`)。
    ara_states: ara::states::AraStates,
}

impl PluginHost {
    fn new(
        session: AudioSession,
        evt_tx: tmpsc::UnboundedSender<PluginEvent>,
        notify_tx: NotifySender,
    ) -> Self {
        let fm4_view = match common::fm4_view::Fm4ViewBridge::open(&session.fm4_view_shmem_id) {
            Ok(bridge) => Some(Arc::new(bridge)),
            Err(e) => {
                tracing::warn!(error = ?e, "fm4 view shmem を開けない (FM4 の画面が音に合わせて動かない)");
                None
            }
        };
        Self {
            session,
            fm4_view,
            evt_tx,
            notify_tx,
            pid: std::process::id(),
            next_shmem_incarnation: 0,
            instances: HashMap::new(),
            modules: module_cache::ModuleCache::default(),
            registry: PluginRegistry::default(),
            worker_pool: None,
            wedged: Vec::new(),
            rendering: false,
            bake_released: None,
            projects: HashMap::new(),
            ara_states: ara::states::AraStates::default(),
        }
    }

    /// Per-device host callbacks: 各ロード plugin は自分の **安定
    /// device** を capture する (焼き込み座標の stale 問題が構造的に
    /// 消滅 — `docs/plan_arch_refactor.md` §1)。
    fn make_callbacks(&self, device: DeviceAddr) -> HostCallbacks {
        let notify = |tx: &NotifySender| tx.clone();
        HostCallbacks {
            fm4_view: self.fm4_view.clone().map(|bridge| (bridge, device)),
            on_request_resize: {
                let tx = notify(&self.notify_tx);
                Arc::new(move |w, h| {
                    tx.send(HostNotify::Resize(device, w, h));
                })
            },
            on_closed: {
                let tx = notify(&self.notify_tx);
                Arc::new(move || {
                    tx.send(HostNotify::Closed(device));
                })
            },
            on_request_show: {
                let tx = notify(&self.notify_tx);
                Arc::new(move || {
                    tx.send(HostNotify::Show(device, true));
                })
            },
            on_request_hide: {
                let tx = notify(&self.notify_tx);
                Arc::new(move || {
                    tx.send(HostNotify::Show(device, false));
                })
            },
            on_restart_component: {
                let tx = notify(&self.notify_tx);
                Arc::new(move |flags: i32| {
                    tx.send(HostNotify::Restart(device, RestartKind::Vst3(flags), Instant::now()));
                })
            },
            on_request_restart: {
                let tx = notify(&self.notify_tx);
                Arc::new(move || {
                    tx.send(HostNotify::Restart(device, RestartKind::Full, Instant::now()));
                })
            },
            on_state_not_carried: {
                let tx = self.evt_tx.clone();
                Arc::new(move |reason| _ = tx.send(PluginEvent::PluginStateNotCarried { device, reason }))
            },
            on_request_callback: {
                let tx = notify(&self.notify_tx);
                Arc::new(move || {
                    tx.send(HostNotify::MainThreadCallback(device));
                })
            },
            on_latency_changed: {
                let tx = notify(&self.notify_tx);
                Arc::new(move || {
                    tx.send(HostNotify::LatencyChanged(device));
                })
            },
            on_params_rescan: {
                let tx = notify(&self.notify_tx);
                Arc::new(move |what| {
                    tx.send(HostNotify::ParamsRescan(device, what));
                })
            },
            on_key_names_changed: {
                let tx = notify(&self.notify_tx);
                Arc::new(move || {
                    tx.send(HostNotify::KeyNamesChanged(device));
                })
            },
            // VST3 param gesture (IComponentHandler)。CLAP plugin はこの
            // callback を呼ばない (out_events 経由) ので二重発火しない。
            on_param_gesture_begin: {
                let tx = self.evt_tx.clone();
                Arc::new(move |param_id| {
                    let _ = tx.send(PluginEvent::PluginParamTouched {
                        device,
                        param_id,
                        // display_name は daw_gui 側で plugin_params cache
                        // から解決する。
                        display_name: format!("Param {param_id}"),
                    });
                })
            },
            on_param_value: {
                let tx = self.evt_tx.clone();
                Arc::new(move |param_id, value| {
                    let _ = tx.send(PluginEvent::PluginParamValueChanged {
                        device,
                        param_id,
                        value,
                    });
                })
            },
            on_param_gesture_end: {
                let tx = self.evt_tx.clone();
                Arc::new(move |param_id| {
                    let _ = tx.send(PluginEvent::PluginParamGestureEnd { device, param_id });
                })
            },
            // builtin VOICEVOX の合成状態報告 (旧 set_voicevox_status_reporter
            // の第 2 callback 機構を HostCallbacks に統合)。
            on_vocal_synth_status: {
                let tx = self.evt_tx.clone();
                Arc::new(move |progress| {
                    let _ = tx.send(PluginEvent::VoicevoxSynthStatus {
                        device,
                        progress,
                    });
                })
            },
            // r.md #65: エディタ窓の id は plugin 側 (`gui_set_parent` /
            // `gui_destroy`) が書き込む。plugin-main は窓の所有だけを持ち、
            // この atomic には触らない (「今どの窓に attach しているか」が SSoT)。
            editor_window_id: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            editor_session: user_edit::EditorSession::default(),
            on_state_changed: {
                let tx = self.evt_tx.clone();
                Arc::new(move || {
                    let _ = tx.send(PluginEvent::PluginStateChanged { device });
                })
            },
        }
    }

    fn emit(&self, evt: PluginEvent) {
        let _ = self.evt_tx.send(evt);
    }

    /// `device` の plugin latency と響きの長さを再 query して `PluginLatencyChanged` / `PluginTailChanged`
    /// を emit する (activate 直後 / 載ったままの plugin の言い直し / restart / reinit / CLAP latency.changed
    /// の共通関数 — `docs/plan_arch_refactor.md` §6 の非対称是正)。遅れが前に聞いた値と違えば `true`。初期化に失敗して
    /// 外したままの plugin は鳴らないので、窓から知らせてきても 0 のまま。
    fn requery_latency_and_emit(&mut self, device: DeviceAddr) -> bool {
        if !self.is_attached(device) {
            return false;
        }
        let Some(rec) = self.instances.get_mut(&device) else {
            return false;
        };
        let (samples, from_song, tail) = (rec.plugin.query_latency(), rec.plugin.plays_from_song(), rec.plugin.query_tail());
        let changed = std::mem::replace(&mut rec.latency, samples) != samples;
        rec.restarts.latency_asked();
        self.emit_latency(device, samples, from_song, tail);
        changed
    }

    fn emit_latency(&self, device: DeviceAddr, samples: u32, from_song: bool, tail: TailLength) {
        tracing::info!(?device, samples, from_song, ?tail, "plugin reported latency and tail");
        self.emit(PluginEvent::PluginLatencyChanged { device, samples, from_song });
        self.emit(PluginEvent::PluginTailChanged { device, tail });
    }

    /// `device` の plugin が registry に載っているか (= worker が走らせる)。初期化し直しに失敗した物は外れたまま残る。
    fn is_attached(&self, device: DeviceAddr) -> bool {
        self.instances.get(&device).is_some_and(|rec| registry_holds(&self.registry, rec.token))
    }

    /// 外れたままの plugin をもう一度初期化して、registry に載せる。
    fn revive(&mut self, device: DeviceAddr) -> bool {
        let Some(rec) = self.instances.get_mut(&device) else { return false };
        let started = Instant::now();
        if let Err(e) = clean_state::reactivate(&mut *rec.plugin, f64::from(self.session.sample_rate), self.session.max_frames) {
            tracing::error!(error = ?e, ?device, "外れた plugin の初期化にまた失敗した。作り直す");
            return false;
        }
        rec.restarts.activated_since(started);
        let entry = rec.registry_entry(device);
        registry_insert(&self.registry, rec.token, entry);
        true
    }

    /// 読み込みに失敗し、鳴らせる plugin が device に居ない (前の plugin を片付けた後か、activate し直せないとき)。前の plugin の遅れも取り消す。
    fn emit_load_failed_silent(&self, device: DeviceAddr, plugin_id: &str, reason: String, generation: u64) {
        self.emit(PluginEvent::PluginLatencyChanged { device, samples: 0, from_song: false });
        self.emit(PluginEvent::SlotPluginLoadFailed { device, plugin_id: plugin_id.to_string(), reason, generation });
    }

    /// 初期化し直せず、registry から外したままにした。遅れも取り消す。
    fn emit_lost(&self, device: DeviceAddr, e: &anyhow::Error) {
        tracing::error!(error = ?e, ?device, "plugin を初期化し直せない。外したままにする");
        self.emit(PluginEvent::PluginLatencyChanged { device, samples: 0, from_song: false });
        self.emit(PluginEvent::SlotPluginLost { device, reason: format!("初期化し直しに失敗しました: {e:#}") });
    }

    /// param の値か一覧が変わったと知らされた。続けて来る知らせは、周回の終わりに 1 回へまとめる ([`Self::run_due_rescans`])。
    fn note_rescan(&mut self, device: DeviceAddr, what: Rescan) {
        if let Some(rec) = self.instances.get_mut(&device) {
            rec.rescan = rec.rescan.max(Some(what));
        }
    }

    fn run_due_rescans(&mut self) {
        for device in self.instances.keys().copied().collect::<Vec<_>>() {
            // 前の 1 つに聞いている間に次の block へ入りうるので、聞く直前に見る。
            let Some(rec) = self.instances.get_mut(&device).filter(|rec| rec.is_reachable()) else { continue };
            let Some(what) = rec.rescan.take() else { continue };
            if what == Rescan::List {
                self.emit_param_list(device);
            }
            self.refresh_param_values(device);
        }
    }

    /// 全 param の今の値を聞き直し、変調の基準値と daw_gui の控えを合わせる (読み込み・初期化し直し・知らせの後)。
    fn refresh_param_values(&self, device: DeviceAddr) {
        let Some(rec) = self.instances.get(&device) else { return };
        let values = rec.plugin.ask_param_values();
        if !values.is_empty() {
            self.emit(PluginEvent::PluginParamValues { device, values });
        }
    }

    /// param 一覧を (再) 送信する (activate 直後 / CLAP params.rescan)。
    fn emit_param_list(&mut self, device: DeviceAddr) {
        let Some(rec) = self.instances.get_mut(&device) else {
            return;
        };
        let params = rec.plugin.enumerate_params();
        if !params.is_empty() {
            tracing::info!(?device, count = params.len(), "plugin enumerated params");
        }
        self.emit(PluginEvent::PluginParamList { device, params });
    }

    // ----------------------------------------------------------------
    // command handlers
    // ----------------------------------------------------------------

    fn handle_command(&mut self, cmd: PluginCommand) {
        match cmd {
            // handshake 段階で消費される variant (ここに来るのは配線異常)。
            PluginCommand::Ack | PluginCommand::Session(_) => {
                tracing::warn!("unexpected handshake message after handshake; ignored");
            }
            PluginCommand::SetProjectDir { project, dir } => {
                tracing::info!(?project, ?dir, "project dir updated");
                self.projects.entry(project).or_default().project_dir = dir;
            }
            PluginCommand::OpenWorkerPool(spec) => {
                if !self.close_worker_pool() {
                    return;
                }
                match process_server::WorkerPool::open(
                    &spec,
                    &self.session.metrics_shmem_id,
                    &self.registry,
                    self.evt_tx.clone(),
                ) {
                    Ok(pool) => self.worker_pool = Some(pool),
                    Err(e) => {
                        tracing::error!(error = ?e, "failed to open plugin worker pool");
                    }
                }
            }
            PluginCommand::CloseWorkerPool => {
                self.close_worker_pool();
            }
            PluginCommand::SetRenderMode(mode) => self.set_render_mode(mode),
            PluginCommand::ReleaseFromBake { request } => {
                self.set_render_mode(common::protocol::RenderMode::Realtime);
                self.bake_released = Some(request);
            }
            PluginCommand::ReinitAllPlugins { project, request } => self.reinit_all_plugins(project, request),
            PluginCommand::ReinitDevices { project, device_ids, request } => {
                let devices = device_ids.into_iter().map(|id| DeviceAddr::new(project, id)).collect();
                self.reinit_plugins(devices);
                self.emit(PluginEvent::DevicesReinitDone { project, request });
            }
            // r.md #156: レートは activate のたびに `session` から読むので、書き換えてから全 plugin を
            // activate し直せば全員が新しいレートになる。
            PluginCommand::SetSessionSampleRate(sample_rate) => {
                tracing::info!(old = self.session.sample_rate, new = sample_rate, "session sample rate changed");
                self.session.sample_rate = sample_rate;
                self.reinit_all_plugins(None, 0);
            }
            PluginCommand::SetSlotPlugin {
                device,
                format,
                path,
                plugin_id,
                initial_state,
                controller_state,
                generation,
            } => {
                self.set_slot_plugin(
                    device,
                    format,
                    &path,
                    &plugin_id,
                    initial_state,
                    controller_state,
                    generation,
                );
            }
            PluginCommand::RemoveSlotPlugin { device } => {
                // 降ろす ARA document の状態を取っておく (そこに居たクリップを後で別のトラックへ写せる)。
                self.keep_ara_document(device);
                self.teardown_device(device, true);
            }
            // (r.md #61) 終了要求は `pipe_loop` が read ループを抜けるために
            // 消費するので、ここへは届かない。届いたら配線が壊れているので
            // 黙って無視せず警告する (プロセスは pipe EOF で正しく畳まれる)。
            PluginCommand::Shutdown => {
                tracing::warn!("Shutdown reached handle_command; pipe_loop should have consumed it");
            }
            PluginCommand::UnloadProject { project } => {
                // タブを閉じた。列挙元は自分の帳簿 (open 応答が返る前の device も漏らさない)。
                let mut ids: Vec<DeviceAddr> = self
                    .instances
                    .keys()
                    .copied()
                    .filter(|d| d.project == project)
                    .collect();
                ids.sort_unstable();
                tracing::info!(?project, count = ids.len(), "UnloadProject");
                // 閉じるプロジェクトの document の状態は取っておかない (もう引かれない)。 同じ key のタブへ次に開く
                // プロジェクトは、また取っておく。
                for id in ids {
                    self.teardown_device(id, true);
                }
                self.ara_states.close_project(project);
                self.projects.remove(&project);
                // まとめて消えた直後 = 死んだ Weak が一番たまる位置。
                self.modules.prune();
            }
            PluginCommand::RequestAllStates { project, request } => {
                let entries = self.collect_all_states(project);
                self.emit(PluginEvent::AllPluginStates { project, request, entries });
            }
            PluginCommand::RefreshKeyNames { device } => {
                if let Some(rec) = self.instances.get_mut(&device) {
                    rec.owed.key_names.get_or_insert(false);
                }
            }
            PluginCommand::OpenSlotGuiEmbedded {
                device,
                title,
                geometry,
                owner_foreign_handle,
                route,
            } => {
                // Wayland の入れ子のエディタ: 本体窓を親にする (以後に作る toplevel に効く)。
                shell_link::set_owner(owner_foreign_handle);
                match self.open_gui(device, &title, geometry, route) {
                    Ok(Some(geometry)) => {
                        self.emit(PluginEvent::SlotGuiGeometry { device, geometry });
                    }
                    Ok(None) => {
                        self.emit(PluginEvent::SlotGuiClosed { device });
                    }
                    Err(e) => {
                        tracing::error!(error = ?e, ?device, "failed to open GUI");
                        // open_gui cleaned up its own (plugin + window) on
                        // failure; close_slot_gui is idempotent and also
                        // emits SlotGuiClosed.
                        self.close_slot_gui(device);
                    }
                }
            }
            PluginCommand::CloseSlotGui { device } => {
                self.close_slot_gui(device);
            }
            PluginCommand::SetSlotGuiRoute { device, route } => {
                if let Some(editor) = self.instances.get(&device).and_then(|rec| rec.editor.as_ref()) {
                    shell_link::set_route(device, editor.window_id(), route);
                }
            }
            PluginCommand::ResizeSlotGui { device, width, height } => self.resize_slot_gui(device, width, height),
            // 窓が既に閉じている (✕ と行き違い) なら何もしない — 閉じた窓を開き直す理由にはしない。
            PluginCommand::SetSlotGuiTitle { device, title } => {
                if let Some(editor) = self.instances.get(&device).and_then(|rec| rec.editor.as_ref()) {
                    editor.set_title(&title);
                }
            }
            // r.md #55: 開いている窓は host 自身が知っている。daw_gui から
            // device を並べてもらう形にすると、open 応答が返る前の窓が
            // 列挙から漏れて閉じ残る (`UnloadProject` と同じ理由)。
            PluginCommand::CloseAllSlotGuis => {
                let ids: Vec<DeviceAddr> = self
                    .instances
                    .iter()
                    .filter_map(|(&id, rec)| rec.editor.is_some().then_some(id))
                    .collect();
                tracing::info!(count = ids.len(), "CloseAllSlotGuis");
                for id in ids {
                    self.close_slot_gui(id);
                }
            }
            // r.md #36: daw_gui の SHORTCUTS から導出された chord 列をそのまま保持する。
            // ここに意味論 (どのキーが何をするか) は無い。
            PluginCommand::SetEditorForwardedKeys { chords } => {
                tracing::info!(count = chords.len(), "editor forwarded keys updated");
                editor_keys::with_router(|r| r.set_forwarded_keys(chords));
            }
            PluginCommand::SetEditorSendAllKeys { device, enabled } => {
                editor_keys::with_router(|r| r.set_send_all_keys(device, enabled));
            }
            PluginCommand::SetBuiltinPluginNoteMetadata {
                device,
                bpm,
                chunk_secs,
                entries,
                talk,
            } => {
                let Some(rec) = self.instances.get_mut(&device) else {
                    tracing::warn!(?device, "SetBuiltinPluginNoteMetadata: ?device not found");
                    return;
                };
                // VocalSynth capability (builtin VOICEVOX のみ Some)。CLAP /
                // VST3 は None → silent no-op (IPC 経路は format-neutral)。
                if let Some(vs) = rec.plugin.as_vocal_synth() {
                    vs.set_note_metadata(bpm, chunk_secs, &entries, &talk);
                }
            }
            PluginCommand::PrepareVocalSynth { device, request } => {
                self.prepare_vocal_synth(device, request);
            }
            PluginCommand::SetVocalSynthPriority { device, playhead_beats } => {
                // device 未発見でも **warn を出さない** — トランスポート中に毎秒来る
                // 順序ヒントなので、ログを汚さない。
                if let Some(rec) = self.instances.get_mut(&device)
                    && let Some(vs) = rec.plugin.as_vocal_synth()
                {
                    vs.set_priority_beats(playhead_beats);
                }
            }
            PluginCommand::PrepareVocalKeyPreview { device, key, singer_id } => {
                // device 未発見は黙って捨てる (鍵盤を押すたびに来る。load 前なら鳴らす相手も居ない)。
                if let Some(rec) = self.instances.get_mut(&device)
                    && let Some(vs) = rec.plugin.as_vocal_synth()
                {
                    vs.prepare_key_preview(key, singer_id);
                }
            }
            PluginCommand::SetupAraDocument { device, clips, bpm, time_sig, archive, archive_ids } => {
                self.setup_ara_document(device, &clips, bpm, time_sig, archive.as_deref(), &archive_ids);
            }
            PluginCommand::ClearAraDocument { device } => self.clear_ara_document(device),
            PluginCommand::SnapshotAraClipboard { project, project_id, modifications } => {
                self.snapshot_ara_clipboard(project, project_id, &modifications);
            }
            PluginCommand::KeepDormantAraArchive { device, plugin_id, archive, archive_ids } => {
                self.ara_states.keep_dormant(device, &plugin_id, archive, archive_ids);
            }
            PluginCommand::UpdateAraRegions { device, regions } => {
                match self.instances.get(&device) {
                    Some(rec) if !rec.plugin.audio_half().watch().settle_or_give_up() => {
                        tracing::warn!(?device, "plugin is stuck in process(); ARA regions not updated");
                    }
                    Some(rec) => {
                        rec.plugin.update_ara_regions(&regions);
                        tracing::info!(?device, n = regions.len(), "ARA regions updated");
                    }
                    None => {
                        tracing::warn!(?device, "UpdateAraRegions: no plugin for ?device");
                    }
                }
            }
        }
    }

    /// `SetSlotPlugin`: device の plugin を load / replace する。
    #[allow(clippy::too_many_arguments)]
    fn set_slot_plugin(
        &mut self,
        device: DeviceAddr,
        format: PluginFormat,
        path: &std::path::Path,
        plugin_id: &str,
        initial_state: Option<Vec<u8>>,
        controller_state: Option<Vec<u8>>,
        generation: u64,
    ) {
        // Defensive dedup against picker double-fire / 同プロジェクト 2 度目
        // LoadSong: 同じ plugin id が既にこの device に居るなら reload せず、
        // ただし daw_gui の `pending_plugin_loads` を解放するため
        // `SlotPluginLoaded` は必ず再 emit する (generation echo 付き)。遅れも言い直す: 起こし直した daw_audio
        // (オーディオデバイスの切り替え / crash) は何も知らない。param の一覧と鍵盤の名前は daw_gui が持ち続けている。
        //
        // 初期化し直しに失敗して registry から外れたままなら、もう一度初期化する。それも失敗したら作り直す。どちらでも
        // 設定は元の実体の物 (`initial_state` は最後に保存した時点の物で、その後のつまみの変更を持たない)。
        let same = self.instances.get(&device).is_some_and(|rec| rec.requested_id == plugin_id);
        // 応答しなくなった plugin の再読込: engine は言い直しを受けると、また走らせる。前の `process()` が抜けていなければ
        // 並行に走るので断る。
        if same && let Some(token) = self.instances.get(&device).map(|rec| rec.token) && !self.quiesce(&[token]).is_empty() {
            self.emit_load_failed_silent(device, plugin_id, "前の処理がまだ終わっていません".into(), generation);
            return;
        }
        let revived = same && (self.is_attached(device) || self.revive(device));
        let rebuild = same && !revived;
        if revived && let Some(rec) = self.instances.get(&device) {
            tracing::info!(
                ?device,
                id = %plugin_id,
                "SetSlotPlugin: same plugin already loaded, re-emitting SlotPluginLoaded"
            );
            let evt = PluginEvent::SlotPluginLoaded {
                device,
                id: rec.loaded_id.clone(),
                name: rec.name.clone(),
                shmem_id: rec.shmem_id.clone(),
                token: rec.token,
                // 同 plugin の re-emit path。state_load は呼び直さないので、読み込んだときの結果を言い直す。
                state_load_error: rec.unrestored().cloned(),
                aux_output_count: rec.aux_output_count,
                aux_input_count: rec.aux_input_count,
                ports: rec.ports,
                generation,
            };
            self.emit(evt);
            self.requery_latency_and_emit(device);
            return;
        }

        let kept = self.instances.get(&device).filter(|rec| rebuild && rec.unrestored().is_none());
        let controller_state = kept.and_then(|rec| rec.plugin.controller_state_save()).or(controller_state);
        let kept = kept.and_then(|rec| {
            let (state, failed) = rec.plugin.state_save_partial().unwrap_or_else(|e| (None, Some(format!("{e:#}"))));
            if let Some(reason) = failed {
                tracing::error!(%reason, ?device, "外れた plugin の設定を全部は取れない。取れない分は保存済みの設定で作り直す");
                self.emit(PluginEvent::PluginStateNotCarried { device, reason });
            }
            state
        });
        let initial_state = kept.or(initial_state);

        // (1) 新 plugin の instantiate。失敗 ⇒ 旧 plugin は touch せず早期
        //     return (旧 plugin が居れば継続再生)。
        // 読み込みが遅いときに「どこで」を後から言えるように、フェーズごとの所要を測る。
        // ログ 1 行 = 1 device (`plugin load timing`)。推測でなく数字で切り分けるための器。
        let t_load = Instant::now();
        let callbacks = self.make_callbacks(device);
        let audio = LoadAudioFormat {
            sample_rate: f64::from(self.session.sample_rate),
            max_frames: self.session.max_frames,
        };
        let mut plugin = match load_plugin(&mut self.modules, format, path, plugin_id, audio, callbacks) {
            Ok(p) => p,
            Err(e) => {
                tracing::error!(error = ?e, ?format, path = %path.display(), "load failed");
                self.emit(PluginEvent::SlotPluginLoadFailed {
                    device,
                    plugin_id: plugin_id.to_string(),
                    reason: format!("{e}"),
                    generation,
                });
                return;
            }
        };
        let load_ms = t_load.elapsed().as_millis();
        // (r.md #5 ARA2) Bind ARA before the first state load / activate /
        // GUI creation, as the ARA spec requires.
        let t_ara = Instant::now();
        if let Err(e) = plugin.bind_ara_if_capable() {
            tracing::error!(error = ?e, ?device, "ARA bind at load failed");
        }
        // state_load 失敗は握りつぶさず `state_load_error` で daw_gui へ
        // (silent corruption fix)。plugin 自体は default 状態で進む。
        let ara_ms = t_ara.elapsed().as_millis();
        let t_state = Instant::now();
        let state_load_error: Option<String> = if let Some(bytes) = initial_state {
            match plugin.state_load(&bytes) {
                Ok(()) => None,
                Err(e) => {
                    let reason = format!("{e:#}");
                    tracing::error!(
                        ?device,
                        plugin = %plugin_id,
                        error = %reason,
                        "state_load failed (= plugin は default 状態で進む)",
                    );
                    Some(reason)
                }
            }
        } else {
            None
        };
        if state_load_error.is_none() && let Some(bytes) = controller_state.filter(|bytes| !bytes.is_empty()) {
            plugin.controller_state_load(&bytes);
        }

        // (2) 旧 instance の teardown (registry detach → quiesce → drop)。
        //     旧 plugin の unload は GUI へは通知しない (直後の
        //     SlotPluginLoaded が同 device を上書きする)。ただし
        //     `SlotPluginShmemReleased` は teardown_device が必ず送るので、
        //     daw_audio は下の (4) で作る新 mapping を開く前に旧 mapping を
        //     落とす (= 旧へ書いて新を読む窓が閉じる)。 差し替える ARA document の状態は取っておく。
        let state_ms = t_state.elapsed().as_millis();
        let t_teardown = Instant::now();
        // 作り直すときは、新しい方が鳴らせると決まるまで元の実体を残す (外れているので並んでいてよい)。
        if !rebuild {
            self.keep_ara_document(device);
            self.teardown_device(device, false);
        }
        let teardown_ms = t_teardown.elapsed().as_millis();

        // (3) activate + start_processing。v29: 失敗した plugin は registry
        //     に **publish しない** (旧実装は無条件 publish でゾンビ化 →
        //     RT worker が毎 buffer error を吐いた)。失敗は
        //     `SlotPluginLoadFailed` で GUI へ可視化する。
        let sr = f64::from(self.session.sample_rate);
        let mf = self.session.max_frames;
        let t_activate = Instant::now();
        if let Err(e) = plugin
            .activate(sr, plugin_instance::MIN_BLOCK_FRAMES, mf)
            .and_then(|()| plugin.start_processing())
        {
            tracing::error!(error = ?e, ?device, "activate/start_processing failed; not publishing");
            teardown_plugin(plugin);
            self.emit_load_failed_silent(device, plugin_id, format!("activate failed: {e:#}"), generation);
            return;
        }

        // (4) ProcessData shmem を作成。名前は **この instantiation 専用**
        //     (incarnation を焼き込む)。device を再利用すると、前世代の
        //     mapping を daw_audio がまだ握っている間に同名 create が走って
        //     `already exists` で失敗する (解放は非同期で上限が無い) —
        //     `common::plugin_ref` の命名契約を参照。世代を含めれば前世代が
        //     生き残っていても create は必ず成功し、旧 mapping は保持者が
        //     居なくなった時点で静かに消える。
        let activate_ms = t_activate.elapsed().as_millis();
        let t_shmem = Instant::now();
        self.next_shmem_incarnation += 1;
        let token = InstanceToken(self.next_shmem_incarnation);
        let shmem_id = process_data_shmem_id(self.pid, device.device_id, token.0);
        // 一意名にした後で `already exists` が出たら本物の設計バグ (同
        // incarnation の二重 create) なので、`NamedShmem::create` の排他
        // チェックは検出器として残してある。
        let shmem = match common::process_data::ProcessDataHandle::create(&shmem_id) {
            Ok(handle) => {
                // 名前をログに残す: この class の障害 (名前の再利用 / 世代ずれ) は
                // 「どの名前を誰が握っているか」が分からないと追えない。
                tracing::info!(?device, %shmem_id, "created ProcessData shmem");
                handle
            }
            Err(e) => {
                tracing::error!(error = ?e, ?device, %shmem_id, "failed to create ProcessData shmem");
                teardown_plugin(plugin);
                self.emit_load_failed_silent(device, plugin_id, format!("shmem create failed: {e}"), generation);
                return;
            }
        };

        // (5) record 化 + registry publish + 通知。latency / params query は
        //     publish **前** (= plugin-main が排他アクセスを持つ間) に行う。
        let shmem_ms = t_shmem.elapsed().as_millis();
        let t_query = Instant::now();
        let loaded_id = plugin.id().to_string();
        let loaded_name = plugin.name().to_string();
        let aux_output_count = plugin.aux_output_port_count().min(u8::MAX as usize) as u8;
        let aux_input_count = plugin.aux_input_port_count().min(u8::MAX as usize) as u8;
        let ports = plugin.port_config();
        let (latency_samples, from_song, tail) = (plugin.query_latency(), plugin.plays_from_song(), plugin.query_tail());
        let params = plugin.enumerate_params();
        // 埋め込み GUI の有無はここで聞かない (VST3 では `createView` = エディタ実体の
        // 生成で、1 本あたり +130 MiB / +860 ms)。plugin DB が SSoT。
        let query_ms = t_query.elapsed().as_millis();
        let t_publish = Instant::now();

        let restored = state_load_error.is_none();
        // 作り直すときの、まだ残っている元の実体。
        let replaced = self.instances.get(&device).filter(|_| rebuild);
        let rec = InstanceRecord {
            plugin,
            editor: None,
            requested_id: plugin_id.to_string(),
            loaded_id: loaded_id.clone(),
            name: loaded_name.clone(),
            aux_output_count,
            aux_input_count,
            ports,
            state_load_error: state_load_error.clone(),
            shmem,
            shmem_id: shmem_id.clone(),
            token,
            restarts: restart::Restarts::loaded_since(t_load),
            latency: latency_samples,
            key_names: Vec::new(),
            // まだ何も載せていない document の空のアーカイブで、保存した物を隠さない。
            unbuilt_ara: replaced.and_then(InstanceRecord::ara_archive).filter(|a| !a.ids.is_empty()),
            // 設定を戻せなかったら、窓で触った中身はこの実体に無い。
            carried_touch: replaced.filter(|_| restored).map_or(0, InstanceRecord::editor_touch),
            waiting: None,
            owed: Default::default(),
            rescan: None,
        };
        let entry = rec.registry_entry(device);
        if rebuild {
            self.keep_ara_document(device);
            self.teardown_device(device, false);
        }
        self.instances.insert(device, rec);
        registry_insert(&self.registry, token, entry);

        self.emit(PluginEvent::SlotPluginLoaded {
            device,
            id: loaded_id,
            name: loaded_name,
            shmem_id,
            token,
            state_load_error,
            aux_output_count,
            aux_input_count,
            ports,
            generation,
        });
        tracing::info!(
            ?device,
            load_ms,
            ara_ms,
            state_ms,
            teardown_ms,
            activate_ms,
            shmem_ms,
            query_ms,
            publish_ms = t_publish.elapsed().as_millis(),
            total_ms = t_load.elapsed().as_millis(),
            n_params = params.len(),
            "plugin load timing"
        );
        self.emit_latency(device, latency_samples, from_song, tail);
        if !params.is_empty() {
            tracing::info!(?device, count = params.len(), "plugin enumerated params");
        }
        self.emit(PluginEvent::PluginParamList { device, params });
        self.refresh_param_values(device);
        self.emit_key_names(device);
    }

    /// device の instance を完全 teardown する。`emit_unloaded` は
    /// `SlotPluginUnloaded` を送るか (replace 経路では送らない — 直後の
    /// `SlotPluginLoaded` が同 device を上書きするので、daw_gui の
    /// bookkeeping を一度空にする必要はない)。
    ///
    /// `SlotPluginShmemReleased` は **`emit_unloaded` に関わらず必ず**送る。
    /// 「この device の shmem はもう無い」は「device が空になった」とは別の
    /// 事実で、daw_audio が旧 mapping を掴んだまま新 instance と食い違うのを
    /// 防ぐのはこちらの責務 (protocol の doc 参照)。
    fn teardown_device(&mut self, device: DeviceAddr, emit_unloaded: bool) {
        let Some(mut rec) = self.instances.remove(&device) else {
            return;
        };
        // (0) daw_audio に mapping を落とさせる。plugin の destroy より先に
        //     送ることで、daw_gui → daw_audio の順序保証 (Released → 後続の
        //     Loaded) がそのまま「close が open に先行する」になる。
        self.emit(PluginEvent::SlotPluginShmemReleased { device });
        // (1) registry から外す → (2) in-flight dispatch 排出。record は既に帳簿から
        //     外してあるので `detach_and_quiesce` (帳簿で token を引く) ではなく token 直。
        if registry_remove(&self.registry, rec.token).is_some() && !self.quiesce(&[rec.token]).is_empty() {
            self.abandon_stuck_device(device, rec, emit_unloaded);
            return;
        }
        // worker が触れなくなった後で per-plugin 計測の枠を空ける (detach 中に壊された instance も含む)。
        registry_release_metric_slot(&self.registry, rec.token);
        // (3) editor を先に取り出しておく (drop は plugin teardown の後)。
        let editor = rec.editor.take();
        // r.md #36: キー横取りの索引から外す (窓は (5) で壊す)。
        editor_keys::with_router(|r| r.unregister_editor(device));
        // (4) plugin-main thread で teardown + drop。
        //     **teardown 順序を守ること**: stop_processing → deactivate →
        //     gui_destroy → drop (kHs 系 VST3 の Drop crash 防止)。
        teardown_plugin(rec.plugin);
        // (5) container window の破棄 (gui_destroy の後) + GUI 開状態の同期。
        if editor.is_some() {
            drop(editor);
            // r.md #49: `close_slot_gui` と同じ理由 — 窓が尽きたら非アクティブへ落とす。
            if self.instances.values().all(|r| r.editor.is_none()) {
                editor_window::clear_windows_active();
            }
            self.emit(PluginEvent::SlotGuiClosed { device });
        }
        // (6) shmem handle は rec ごと drop 済 (rec.shmem)。名前は
        //     incarnation 入りで二度と再利用されないので、daw_audio 側の
        //     解放が遅れても次の create と衝突しない。
        if emit_unloaded {
            // daw_gui はこれを受けて自分側の bookkeeping を片付ける
            // (shmem の close は上の `SlotPluginShmemReleased` が担当)。
            self.emit(PluginEvent::SlotPluginUnloaded { device });
        }
    }

    /// ReinitAllPlugins: plugin を clean state へ (export 前 / パニック)。
    /// `project = None` は全 instance、`Some` はその project だけ (背景タブの再生を乱さない)。
    fn reinit_all_plugins(&mut self, project: Option<ProjectKey>, request: u64) {
        let devices = self.instances.keys().copied().filter(|d| project.is_none_or(|p| d.project == p)).collect();
        self.reinit_plugins(devices);
        self.emit(PluginEvent::PluginsReinitDone { project, request });
    }

    /// `device_ids` の plugin を clean state へ (居ないものは飛ばす)。
    fn reinit_plugins(&mut self, mut device_ids: Vec<DeviceAddr>) {
        // 中身は `clean_state::restore`。
        // Safety contract: registry detach → quiesce → mutate (this thread)
        // → republish。
        device_ids.sort_unstable();
        let mut saved: HashMap<InstanceToken, PluginEntry> = device_ids
            .iter()
            .filter_map(|d| {
                let token = self.instances.get(d)?.token;
                registry_remove(&self.registry, token).map(|e| (token, e))
            })
            .collect();
        let stuck = self.quiesce(&saved.keys().copied().collect::<Vec<_>>());
        let sr = f64::from(self.session.sample_rate);
        let mf = self.session.max_frames;
        let mut restored: HashMap<InstanceToken, PluginEntry> = HashMap::new();
        let mut reinitialised: Vec<DeviceAddr> = Vec::new();
        let ring_out_end = Instant::now() + clean_state::RING_OUT_BUDGET;
        for (i, device) in device_ids.iter().enumerate() {
            // 残りの時間を、残りの plugin で分ける (先に鳴り続ける plugin が居ても、後ろの分を残す)。
            let limit = ring_out_end.saturating_duration_since(Instant::now()) / (device_ids.len() - i) as u32;
            let Some(rec) = self.instances.get_mut(device) else {
                continue;
            };
            let token = rec.token;
            // 前に失敗して外れたままの物は起こさない (daw_gui は「読み込めなかった」と思っている。起こすのは再読込)。
            let Some(entry) = saved.remove(&token) else { continue };
            if stuck.contains(&token) {
                // `process()` から抜けないので触れずにそのまま戻す。
                restored.insert(token, entry);
                continue;
            }
            // SAFETY: `ProcessData` は record の shmem が生きている間有効。読むだけ。
            let transport =
                TransportContext::from_process_data(unsafe { &*rec.shmem.ptr() }, rec.plugin.has_ara_session());
            let started = Instant::now();
            // SAFETY: 上で registry から外し、quiesce で worker が抜けている。
            if let Err(e) = unsafe { clean_state::restore(&mut *rec.plugin, sr, mf, transport, limit) } {
                // 失敗した plugin は publish しない (ゾンビ防止 — worker は無音バイパス)。
                self.emit_lost(*device, &e);
                continue;
            }
            rec.restarts.activated_since(started);
            reinitialised.push(*device);
            restored.insert(token, entry);
        }
        // 外した分だけ戻す (`registry_restore_all` で丸ごと置き換えると、project 限定の
        // reinit で他タブの entry が消える)。
        for (token, entry) in restored {
            registry_insert(&self.registry, token, entry);
        }
        // v29: reinit 完了時にも per-plugin latency を再 query + re-emit
        // (restartComponent 経路と共通関数 — 旧実装は非対称で export 前
        // reinit 後に PDC が stale になった)。query は active な plugin
        // にしか許されない (CLAP latency ext は `[main-thread & active]`)
        // ので、reinit に成功したものだけ。
        let n = reinitialised.len();
        for device in reinitialised {
            self.ask_after_activation(device);
        }
        tracing::info!(plugins = n, "reinitialised plugins to clean state (render prep / panic)");
    }

    /// 焼き込みを終えたと答える ([`PluginCommand::ReleaseFromBake`])。焼き込みの間と、終える処理の中で頼まれた作り直しは、
    /// 再生が戻る前に済ませる (戻ってから外すと、その音が抜ける)。周回が、頼みの知らせを受け取ってから呼ぶ。
    fn finish_bake_release(&mut self) {
        let Some(request) = self.bake_released.take() else { return };
        self.run_due_restarts(Instant::now());
        self.emit(PluginEvent::BakeReleased { request });
    }

    fn set_render_mode(&mut self, mode: common::protocol::RenderMode) {
        if mode == common::protocol::RenderMode::Realtime {
            // 描く間に処理が来なかった plugin の、届いていない編集。activate し直す前に渡さないと、編集の前の遅れを聞く。
            let pending = |(d, rec): (&DeviceAddr, &InstanceRecord)| rec.plugin.unprocessed_edits().is_some().then_some(*d);
            for device in self.instances.iter().filter_map(pending).collect::<Vec<_>>() {
                let (events, _) = self.flush_edits(device, Instant::now());
                events.into_iter().for_each(|e| self.emit(e));
            }
        }
        // 固まっている plugin に伝えるのは、戻ってきてから。
        let stuck = |(&d, rec): (&DeviceAddr, &InstanceRecord)| (!rec.plugin.audio_half().watch().settle_or_give_up()).then_some(d);
        let stuck: Vec<DeviceAddr> = self.instances.iter().filter_map(stuck).collect();
        self.rendering = mode == common::protocol::RenderMode::Offline;
        process_watch::set_rendering(self.rendering);
        for (device, rec) in &mut self.instances {
            rec.owed.render_mode = stuck.contains(device).then_some(mode);
        }
        for device in self.instances.keys().copied().filter(|d| !stuck.contains(d)).collect::<Vec<_>>() {
            self.apply_render_mode(device, mode);
        }
        tracing::info!(?mode, "render mode broadcast to all plugins");
    }

    fn apply_render_mode(&mut self, device: DeviceAddr, mode: common::protocol::RenderMode) {
        let restart = self.instances.get_mut(&device).is_some_and(|rec| rec.plugin.set_render_mode(mode));
        // 描く plugin は、この後の初期化 (`ReinitAllPlugins` / `ReinitDevices`) で書き出しの側になる。終わりには初期化が
        // 無いので、ここで戻す。
        if restart && mode == common::protocol::RenderMode::Realtime {
            _ = self.reactivate_attached(device);
        }
    }

    /// bounce / 曲全体の WAV 書き出しの前に、直前に渡された歌を描き終えるのを待ち、`VocalSynthReady` を返す
    /// (待ちの規則は `plugin_instance::spawn_vocal_synth_wait`)。
    fn prepare_vocal_synth(&mut self, device: DeviceAddr, request: u64) {
        let progress = self
            .instances
            .get_mut(&device)
            .and_then(|rec| rec.plugin.as_vocal_synth().map(|vs| vs.synth_progress()));
        let spawned = progress.is_some_and(|p| {
            let tx = self.evt_tx.clone();
            crate::plugin_instance::spawn_vocal_synth_wait(device, request, p, move |ev| {
                let _ = tx.send(ev);
            })
        });
        if !spawned {
            // 描く builtin が居ない / 待つ thread を起こせない。黙っていると、頼んだ側が待ち続ける。
            self.emit(PluginEvent::VocalSynthReady { device, request, finished: false });
        }
    }

    fn collect_all_states(&mut self, project: ProjectKey) -> Vec<SlotState> {
        let window_edits = self.settle_edits(project);
        // r.md #160: 以後の「中身が変わった」はまた報告させる (集める前に — `user_edit` の doc)。
        user_edit::note_state_requested();
        let mut out = Vec::new();
        // Iterate in deterministic device order so save files diff cleanly.
        let mut ids: Vec<DeviceAddr> = self
            .instances
            .keys()
            .copied()
            .filter(|d| d.project == project)
            .collect();
        ids.sort_unstable();
        for device in ids {
            let Some(rec) = self.instances.get_mut(&device) else {
                continue;
            };
            if !rec.plugin.audio_half().watch().settle_or_give_up() {
                tracing::error!(?device, plugin = rec.plugin.name(), "plugin is stuck in process(); its state is not asked");
                out.push(rec.unanswered_state(device.device_id, window_edits.get(&device).copied().unwrap_or_default()));
                continue;
            }
            // r.md #160: state を集める前に読む — 集めている最中の入力は次の応答に載せる。
            let editor_touch = rec.editor_touch();
            let (data, error) = match rec.plugin.state_save_partial() {
                Ok((data, error)) => {
                    if let Some(reason) = &error {
                        tracing::error!(?device, plugin = rec.plugin.name(), error = %reason, "state was only partly saved");
                    }
                    (data, error)
                }
                Err(e) => {
                    let reason = format!("{e:#}");
                    tracing::error!(
                        ?device,
                        plugin = rec.plugin.name(),
                        error = %reason,
                        "state_save failed (= SlotState.error 経由で daw_gui に通知)",
                    );
                    (None, Some(reason))
                }
            };
            out.push(SlotState {
                device_id: device.device_id,
                data,
                controller_state: rec.plugin.controller_state_save(),
                ara_archive: rec.ara_archive(),
                error,
                editor_touch,
                window_edits: window_edits.get(&device).copied().unwrap_or_default(),
            });
        }
        out
    }

    // ----------------------------------------------------------------
    // GUI
    // ----------------------------------------------------------------


    fn has_any_ara_session(&self) -> bool {
        self.instances.values().any(|r| r.plugin.has_ara_session())
    }

    /// 全 instance の周期の仕事の要求のうち最も速いもの (`os_loop::HostTimers`)。
    fn idle_rate(&self) -> plugin_instance::IdleRate {
        let watch = if self.has_unprocessed_edits() { plugin_instance::IdleRate::Slow } else { plugin_instance::IdleRate::None };
        self.instances.values().map(|r| r.plugin.idle_rate()).fold(watch, Ord::max)
    }

    /// 周期の仕事を要る instance の `idle()` を、時刻を待たずに呼ぶ。
    pub(crate) fn idle_plugins(&mut self) {
        for rec in self.instances.values_mut() {
            if rec.plugin.idle_rate() != plugin_instance::IdleRate::None && rec.plugin.audio_half().watch().settle() {
                rec.plugin.idle();
            }
        }
        self.flush_stalled_edits();
    }

    /// process 終了時の teardown。worker pool を先に閉じてから plugin を
    /// drop する (順序を逆にすると UAF)。
    ///
    /// (r.md #61) **plugin の畳み方は [`Self::teardown_device`] 一本**。
    /// 旧実装はここだけ `gui_destroy` + `instances.clear()` という独自順序で、
    /// `stop_processing` / `deactivate` を通らなかった。`ClapPlugin::drop` は
    /// ARA session がある場合しか deactivate しないので、通常の CLAP プラグインは
    /// **active のまま `clap_plugin.destroy`** に入っていた
    /// (CLAP `plugin.h`: `destroy` は `[main-thread & !active]`、
    /// "It is required to deactivate the plugin prior to this call")。
    ///
    /// `UnloadProject` と同じ列挙 (= plugin_host 自身の `instances`。こちらは project で
    /// 絞らない) と同じ teardown を通すので、「全部畳め」の実装は 1 つしかない。
    /// 戻り値 = `process()` から戻らない worker が残ったか (`wedged`)。残っていたら呼び出し側がプロセスを
    /// 後始末を通さずに終える (`plugin_thread::terminate_wedged`)。
    fn shutdown(mut self) -> bool {
        // (1) worker pool を先に止める。`shutdown` は全 worker thread を join
        //     するので、以後 registry を触る RT スレッドは存在しない
        //     (= teardown_device の `detach_and_quiesce` より強い保証)。
        //     止まらなかった worker が `process()` の中にいる plugin は、teardown_device が壊さずに手放す。
        self.close_worker_pool();
        // (2) 全 device を正規経路で畳む。`emit_unloaded` は false — device が
        //     「Song から外れた」のではなくプロセスが終わるだけで、受け手の
        //     daw_gui も同時に畳まれている。
        let ids: Vec<DeviceAddr> = self.instances.keys().copied().collect();
        tracing::info!(count = ids.len(), "shutdown: tearing down all devices");
        for id in ids {
            self.teardown_device(id, false);
        }
        !self.wedged.is_empty()
    }
}

// --- Plugin-main thread loop ----------------------------------------------

/// CLAP / VST3 spec の teardown 順 (stop_processing → deactivate →
/// gui_destroy → drop) を実行する。呼び出し側は事前に registry detach +
/// `WorkerPool::quiesce` を済ませて、worker からの参照が無いことを保証する。
pub(crate) fn teardown_plugin(mut plugin: Box<dyn LoadedPlugin>) {
    plugin.stop_processing();
    plugin.deactivate();
    plugin.gui_destroy();
    drop(plugin);
}


#[cfg(test)]
mod tests {
    use super::*;


    pub(super) fn test_host() -> (PluginHost, tmpsc::UnboundedReceiver<PluginEvent>) {
        let (host, evt_rx, _) = test_host_with_notify();
        (host, evt_rx)
    }

    /// plugin からの頼みも受け取る [`test_host`]。
    pub(super) fn test_host_with_notify() -> (PluginHost, tmpsc::UnboundedReceiver<PluginEvent>, tmpsc::UnboundedReceiver<HostNotify>) {
        let (evt_tx, evt_rx) = tmpsc::unbounded_channel();
        let (notify_tx, notify_rx) = tmpsc::unbounded_channel();
        let (wake, _inbox) = loop_wake::pair().expect("loop_wake");
        let notify_tx = NotifySender::new(notify_tx, wake);
        let session = AudioSession {
            shmem_id: String::new(),
            metrics_shmem_id: String::new(),
            scope_shmem_id: String::new(),
            device_scope_shmem_id: String::new(),
            fm4_view_shmem_id: String::new(),
            sample_rate: 48_000,
            max_frames: 256,
            channels: 2,
            mute_output: false,
        };
        (PluginHost::new(session, evt_tx, notify_tx), evt_rx, notify_rx)
    }

    pub(super) fn set_silence(host: &mut PluginHost, device: DeviceAddr) {
        host.handle_command(PluginCommand::SetSlotPlugin {
            device,
            format: PluginFormat::Builtin,
            path: PathBuf::from(common::plugin_db::BUILTIN_ID_SILENCE),
            plugin_id: common::plugin_db::BUILTIN_ID_SILENCE.to_string(),
            initial_state: None,
            controller_state: None,
            generation: 1,
        });
    }

    /// 描いている間に plugin が頼んだ作り直しは、描き終えてから 1 回だけ行う (途中で外すと、その音が抜ける)。
    #[test]
    fn 描いている間の作り直しは_描き終えてから行う() {
        use common::protocol::RenderMode;
        let (mut host, mut evt_rx) = test_host();
        let a = DeviceAddr::new(ProjectKey(1), 7_702);
        set_silence(&mut host, a);
        let mut restarts = move || {
            let said = std::iter::from_fn(|| evt_rx.try_recv().ok());
            said.filter(|e| matches!(e, PluginEvent::PluginLatencyChanged { .. })).count()
        };
        restarts();
        host.handle_command(PluginCommand::SetRenderMode(RenderMode::Offline));
        let now = Instant::now();
        for _ in 0..2 {
            host.note_restart(a, RestartKind::Full, now, now);
        }
        host.run_due_restarts(now);
        assert_eq!((restarts(), host.next_restart()), (0, None));
        host.handle_command(PluginCommand::SetRenderMode(RenderMode::Realtime));
        host.run_due_restarts(now);
        assert_eq!(restarts(), 1);
        host.run_due_restarts(now);
        assert_eq!(restarts(), 0);
        host.shutdown();
    }

    /// 載ったままの plugin は載せ直さず、遅れを言い直す。初期化し直しに失敗して registry から外れたままなら、
    /// 初期化し直すか作り直す。保存した後のつまみの変更は、どこで失敗しても失わない。
    #[test]
    fn 載ったままの_plugin_は言い直し_外れたままなら設定を保って載せ直す() {
        let (mut host, mut evt_rx) = test_host();
        // 共有メモリの名前は pid と device id と連番。並んで走る他のテストの host と重ねない。
        let a = DeviceAddr::new(ProjectKey(1), 7_701);
        set_silence(&mut host, a);
        let first = host.instances[&a].token;
        while evt_rx.try_recv().is_ok() {}
        set_silence(&mut host, a);
        assert_eq!(host.instances[&a].token, first);
        let said: Vec<_> = std::iter::from_fn(|| evt_rx.try_recv().ok()).collect();
        assert!(matches!(said[..], [PluginEvent::SlotPluginLoaded { .. }, PluginEvent::PluginLatencyChanged { .. }, PluginEvent::PluginTailChanged { .. }]), "{said:?}");

        host.wedged.push(first);
        set_silence(&mut host, a);
        let said: Vec<_> = std::iter::from_fn(|| evt_rx.try_recv().ok()).collect();
        let refused = matches!(said[..], [PluginEvent::PluginLatencyChanged { samples: 0, .. }, PluginEvent::SlotPluginLoadFailed { .. }]);
        assert!(refused, "`process()` が抜けていない物を、また走らせない: {said:?}");
        host.wedged.clear();

        // 窓を触り、保存した後に Melodyne を編集した実体。
        let ara = AraArchive { bytes: b"edited".to_vec(), ids: vec!["m1".into()] };
        crate::builtin::SEED.set(crate::builtin::Seed { touch: 3, ara: Some(ara.clone()) });
        host.teardown_device(a, false);
        set_silence(&mut host, a);
        host.instances.get_mut(&a).unwrap().plugin.state_load(b"knob").unwrap();
        // 読み込みでは設定を戻せず、その後に窓で設定し直した実体でもある。
        host.instances.get_mut(&a).unwrap().state_load_error = Some("戻せない".into());
        // 初期化し直しに失敗して外れてから、`refuse` 回の activate が失敗する。戻り値 = (実体が同じか, 載っているか, 失敗と知らせたか)。
        let mut reload_after = |refuse: u32| {
            crate::builtin::REFUSE_ACTIVATE.set(1);
            host.reinit_plugins(vec![a]);
            assert!(!host.is_attached(a), "前提: 外れた");
            let said: Vec<_> = std::iter::from_fn(|| evt_rx.try_recv().ok()).collect();
            let lost = |e: &PluginEvent| matches!(e, PluginEvent::SlotPluginLost { device, .. } if *device == a);
            assert!(said.iter().any(lost), "外したことを知らせる: {said:?}");
            let before = host.instances[&a].token;
            crate::builtin::REFUSE_ACTIVATE.set(refuse);
            set_silence(&mut host, a);
            let rec = &host.instances[&a];
            assert_eq!(rec.plugin.state_save().unwrap().as_deref(), Some(&b"knob"[..]), "保存した後の変更 ({refuse})");
            let failed = std::iter::from_fn(|| evt_rx.try_recv().ok()).any(|e| matches!(e, PluginEvent::SlotPluginLoadFailed { .. }));
            (rec.token == before, host.is_attached(a), failed)
        };
        assert_eq!(reload_after(0), (true, true, false), "同じ実体を初期化し直す");
        assert_eq!(reload_after(1), (false, true, false), "作り直す");
        assert_eq!(reload_after(2), (true, false, true), "作り直しも失敗したら、元の実体を残す");
        let state = host.collect_all_states(a.project).remove(0);
        assert_eq!((state.editor_touch, state.ara_archive), (3, Some(ara)), "窓を触った印と、最新の ARA の編集も失わない");

        // 作り直しで設定を戻せなければ、触った中身はもう無い。印を渡すと、daw_gui が既定の値を曲に書く。
        crate::builtin::REFUSE_ACTIVATE.set(1);
        host.reinit_plugins(vec![a]);
        crate::builtin::REFUSE_ACTIVATE.set(1);
        crate::builtin::REFUSE_STATE.set(true);
        set_silence(&mut host, a);
        crate::builtin::REFUSE_STATE.set(false);
        assert!(host.is_attached(a) && host.instances[&a].state_load_error.is_some(), "前提: 作り直して、戻せなかった");
        assert_eq!(host.collect_all_states(a.project).remove(0).editor_touch, 0);

        // 外れた実体が設定を返せなければ、保存済みの設定で作り直し、引き継げなかったと知らせる。
        host.teardown_device(a, false);
        set_silence(&mut host, a);
        crate::builtin::REFUSE_ACTIVATE.set(1);
        host.reinit_plugins(vec![a]);
        while evt_rx.try_recv().is_ok() {}
        crate::builtin::REFUSE_ACTIVATE.set(1);
        crate::builtin::REFUSE_SAVE.set(true);
        set_silence(&mut host, a);
        crate::builtin::REFUSE_SAVE.set(false);
        assert!(host.is_attached(a), "前提: 作り直した");
        let said: Vec<_> = std::iter::from_fn(|| evt_rx.try_recv().ok()).collect();
        assert!(said.iter().any(|e| matches!(e, PluginEvent::PluginStateNotCarried { device, .. } if *device == a)), "{said:?}");
    }

    /// `docs/plan_project_tabs.md` §4: 同じ `device_id` でも project が違えば別 instance。
    /// registry (worker が引く側) は token で引くので 2 つとも載り、`UnloadProject` は
    /// その project の分だけ消す。
    #[test]
    fn 同じ_device_id_は_project_ごとに別_instance_で_unload_project_は片方だけ消す() {
        let (mut host, mut evt_rx) = test_host();
        let a = DeviceAddr::new(ProjectKey(1), 1);
        let b = DeviceAddr::new(ProjectKey(2), 1);
        set_silence(&mut host, a);
        set_silence(&mut host, b);
        assert_eq!(host.instances.len(), 2);
        let ta = host.instances[&a].token;
        let tb = host.instances[&b].token;
        assert_ne!(ta, tb, "token はプロセス内で一意");
        assert_eq!(host.registry.snapshot().len(), 2);
        assert_eq!(host.registry.snapshot()[&ta].device, a);
        assert_eq!(host.registry.snapshot()[&tb].device, b);

        let mut loaded = Vec::new();
        while let Ok(ev) = evt_rx.try_recv() {
            if let PluginEvent::SlotPluginLoaded { device, token, .. } = ev {
                loaded.push((device, token));
            }
        }
        assert_eq!(loaded, vec![(a, ta), (b, tb)], "応答は住所 + token を返す");

        host.handle_command(PluginCommand::UnloadProject { project: ProjectKey(1) });
        assert_eq!(host.instances.len(), 1);
        assert!(host.instances.contains_key(&b));
        assert_eq!(host.registry.snapshot().len(), 1);
        assert!(host.registry.snapshot().contains_key(&tb));
        let mut unloaded = Vec::new();
        while let Ok(ev) = evt_rx.try_recv() {
            if let PluginEvent::SlotPluginUnloaded { device } = ev {
                unloaded.push(device);
            }
        }
        assert_eq!(unloaded, vec![a], "閉じた project の分だけ通知が返る");
        host.shutdown();
    }

    /// `RequestAllStates` / `ReinitAllPlugins { Some }` は project で絞られる。
    #[test]
    fn 状態収集と_reinit_は_project_で絞られる() {
        let (mut host, mut evt_rx) = test_host();
        let a = DeviceAddr::new(ProjectKey(1), 5);
        let b = DeviceAddr::new(ProjectKey(2), 5);
        set_silence(&mut host, a);
        set_silence(&mut host, b);
        while evt_rx.try_recv().is_ok() {}

        host.handle_command(PluginCommand::RequestAllStates { project: ProjectKey(2), request: 41 });
        let Ok(PluginEvent::AllPluginStates { project, request, entries }) = evt_rx.try_recv() else {
            panic!("AllPluginStates expected");
        };
        assert_eq!((project, request), (ProjectKey(2), 41), "要求の番号をそのまま返す");
        assert_eq!(entries.iter().map(|e| e.device_id).collect::<Vec<_>>(), vec![5]);

        host.handle_command(PluginCommand::ReinitAllPlugins { project: Some(ProjectKey(1)), request: 9 });
        let mut done = None;
        while let Ok(ev) = evt_rx.try_recv() {
            if let PluginEvent::PluginsReinitDone { project, request } = ev {
                done = Some((project, request));
            }
        }
        assert_eq!(done, Some((Some(ProjectKey(1)), 9)));
        assert_eq!(host.registry.snapshot().len(), 2, "他 project の entry が registry から消えない");

        // 焼き込みの前の初期化: 居ない device (焼く直前に消えた) が混ざっていても、返事は要求の番号で必ず返る。
        host.handle_command(PluginCommand::ReinitDevices { project: ProjectKey(1), device_ids: vec![5, 99], request: 7 });
        let done = std::iter::from_fn(|| evt_rx.try_recv().ok())
            .any(|ev| matches!(ev, PluginEvent::DevicesReinitDone { project: ProjectKey(1), request: 7 }));
        assert!(done);
        assert_eq!(host.registry.snapshot().len(), 2, "初期化した device も registry へ戻る");
        host.handle_command(PluginCommand::ReleaseFromBake { request: 7 });
        host.finish_bake_release();
        assert!(std::iter::from_fn(|| evt_rx.try_recv().ok()).any(|ev| matches!(ev, PluginEvent::BakeReleased { request: 7 })));
        host.shutdown();
    }
}
