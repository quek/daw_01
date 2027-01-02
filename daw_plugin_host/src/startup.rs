//! プロセスの入口: CLI のモードの振り分け、pipe の handshake、plugin-main スレッドと pipe の多重化。

use anyhow::{Context, Result};
use common::ipc::ChildStream;
use common::protocol::{PluginCommand, PluginEvent};
use common::wire::{read_msg, write_msg};
use tokio::sync::mpsc as tmpsc;

use crate::plugin_thread::{self, MainLoopExit, PluginThread, PluginThreadSender};
use crate::selftest::{ara_selftest, editor_selftest};
use crate::shell_link::{Early, Note};
use crate::{HostMsg, audition, clap_plugin, load_bench, plugin_scan, preset_scan, scan_worker, vst3_plugin};

pub(crate) async fn run(early: Early) -> Result<()> {
    // probe (--probe-vst3 / --probe-clap) の早期 return より前に guard を束縛し、
    // probe 実行分のログも flush されるようにする。
    let log_guard = common::logging::init_tracing_for("daw_plugin_host");
    tracing::info!("daw_plugin_host started");
    for note in &early.notes {
        match note {
            Note::Info(m) => tracing::info!("{m}"),
            Note::Warn(m) => tracing::warn!("{m}"),
        }
    }
    let Early { args, mut shell, .. } = early;
    let arg = |i: usize| args.get(i).cloned();
    common::client::outlive_session_signals();
    common::shmem::reclaim_orphans();

    // one-shot VST3 port-probe モード。 daw_gui の rescan が VST3 ごとに
    // このプロセスを使い捨てで起動し、 bus 構成から port 構成を得る。
    if arg(1).as_deref() == Some("--probe-vst3") {
        scan_worker::leave_no_core()?;
        let path = arg(2)
            .context("--probe-vst3 needs <path>")?;
        let target_id = arg(3).unwrap_or_default();
        let probed = std::thread::spawn(move || {
            vst3_plugin::probe_ports(std::path::Path::new(&path), &target_id, |probe| println!("{}", probe.to_line()))
        })
        .join();
        if let Ok(Err(e)) = probed {
            tracing::warn!(error = ?e, "VST3 probe failed");
        }
        return Ok(());
    }

    // one-shot CLAP port-probe モード (VST3 と対称)。
    if arg(1).as_deref() == Some("--probe-clap") {
        scan_worker::leave_no_core()?;
        let path = arg(2)
            .context("--probe-clap needs <path>")?;
        let target_id = arg(3).unwrap_or_default();
        let ports = std::thread::spawn(move || {
            clap_plugin::probe_ports(std::path::Path::new(&path), &target_id)
        })
        .join();
        if let Ok(Ok(cfg)) = ports {
            println!("{}", cfg.to_line());
        }
        return Ok(());
    }

    // one-shot plugin scan モード (`--scan-plugins [--skip <path>]… [--limit-ms <n>]`)。daw_gui の cold-start / rescan が
    // このプロセスを使い捨てで起動し、システムの CLAP/VST3/LV2 を列挙した `PluginDatabase` (JSON) を stdout に出す。DSO の
    // 実ロードは、このプロセスが起こす子 ([`scan_worker::MODE`]) が担う。
    let values = |name: &str| args.windows(2).filter(|w| w[0] == name).map(|w| w[1].clone()).collect::<Vec<_>>();
    let skip: Vec<_> = values("--skip").into_iter().map(std::path::PathBuf::from).collect();
    if arg(1).as_deref() == Some("--scan-plugins") {
        let limit = match values("--limit-ms").first() {
            Some(ms) => std::time::Duration::from_millis(ms.parse().context("--limit-ms")?),
            None => scan_worker::LIMIT,
        };
        let db = std::thread::spawn(move || plugin_scan::scan_system(&skip, limit)).join();
        match db {
            Ok(Ok(db)) => match serde_json::to_string(&db) {
                Ok(json) => println!("{json}"),
                Err(e) => tracing::error!(error = ?e, "failed to serialize scanned plugin_db"),
            },
            Ok(Err(e)) => tracing::error!(error = ?e, "plugin scan failed"),
            Err(_) => tracing::error!("plugin scan panicked on worker thread"),
        }
        return Ok(());
    }

    // プラグインが自分で持つプリセットの一覧 (`--scan-presets [--skip <path>]…`)。`Vec<PluginPreset>` (JSON) を stdout に出す。
    if arg(1).as_deref() == Some("--scan-presets") {
        // SAFETY: 引数は定数。読むのはほかの仕事が空いているときでよい (起こす子も同じになる)。
        unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, 15) };
        match std::thread::spawn(move || preset_scan::scan_system(&skip)).join() {
            Ok(Ok(presets)) => println!("{}", serde_json::to_string(&presets)?),
            Ok(Err(e)) => tracing::error!(error = ?e, "preset scan failed"),
            Err(_) => tracing::error!("preset scan panicked"),
        }
        return Ok(());
    }

    let worker = arg(1);
    if let Some(mode @ (scan_worker::MODE | scan_worker::PRESET_MODE)) = worker.as_deref() {
        scan_worker::leave_no_core()?;
        let files = scan_worker::receive_files()?;
        let presets = mode == scan_worker::PRESET_MODE;
        let run = move || if presets { scan_worker::run(files, preset_scan::read_file) } else { scan_worker::run(files, plugin_scan::read_file) };
        return std::thread::spawn(run).join().unwrap_or_else(|_| Err(anyhow::anyhow!("scan worker panicked")));
    }

    // ブラウザの試聴: プリセットを読み込んで 1 音だけ鳴らした WAV を、頼まれるたびに作る。
    if arg(1).as_deref() == Some(common::plugin_preset::AUDITION_MODE) {
        scan_worker::leave_no_core()?;
        return std::thread::spawn(audition::serve).join().unwrap_or_else(|_| Err(anyhow::anyhow!("audition panicked")));
    }

    // one-shot ARA bring-up self-test (r.md #5)。 Loads a plug-in and runs
    // the exact load-time ARA sequence with synchronous stdout tracing so a
    // plug-in segfault pinpoints the crashing call.
    if arg(1).as_deref() == Some("--ara-selftest") {
        let path = arg(2).context("--ara-selftest needs <path>")?;
        let target_id = arg(3).unwrap_or_default();
        let wav = arg(4);
        let joined = std::thread::spawn(move || {
            ara_selftest(std::path::Path::new(&path), &target_id, wav.as_deref())
        })
        .join();
        match joined {
            Ok(Ok(())) => println!("ara-selftest: SUCCESS"),
            Ok(Err(e)) => println!("ara-selftest: ERROR {e:#}"),
            Err(_) => println!("ara-selftest: PANIC on worker thread"),
        }
        return Ok(());
    }

    // one-shot editor-window self-test (r.md #65)。 プラグインを 1 つロードして
    // **daw_gui を一切起動せずに** エディタ窓だけを開き、activation / focus 系の
    // event をログに出し続ける。「アクティブにならない / すぐ非アクティブに
    // 戻る」の犯人が daw_gui 側か、プラグイン側か、こちらの窓の処理かを切り分ける
    // ための最小再現環境 (`--ara-selftest` と同じ使い捨てプロセス方式)。
    //
    //   RUST_LOG=info,editor_resize=debug daw_plugin_host --editor-selftest "<path>.vst3" [plugin_id] [seconds]
    if arg(1).as_deref() == Some("--editor-selftest") {
        let path = arg(2)
            .context("--editor-selftest needs <path>")?;
        let target_id = arg(3).unwrap_or_default();
        let seconds: u64 = arg(4)
            .and_then(|s| s.parse().ok())
            .unwrap_or(30);
        let shell = shell.take();
        let joined = std::thread::spawn(move || {
            editor_selftest(std::path::Path::new(&path), &target_id, seconds, shell)
        })
        .join();
        match joined {
            Ok(Ok(())) => println!("editor-selftest: SUCCESS"),
            Ok(Err(e)) => println!("editor-selftest: ERROR {e:#}"),
            Err(_) => println!("editor-selftest: PANIC on worker thread"),
        }
        return Ok(());
    }

    // one-shot 読み込みベンチ。引数の解釈から出力まで `load_bench` が持つ
    // (使い方と flag は同モジュールの doc が正本)。
    if arg(1).as_deref() == Some("--load-bench") {
        return load_bench::run_from_args(&args);
    }

    let pipe_name = arg(1)
        .context("expected pipe name as first argument")?;

    let mut pipe = common::client::perform_plugin_handshake(&pipe_name).await?;
    tracing::info!("daw_plugin_host handshake complete");

    let session = common::client::read_plugin_session(&mut pipe).await?;
    tracing::info!(?session, "audio session received");

    let (evt_tx, evt_rx) = tmpsc::unbounded_channel::<PluginEvent>();
    let (exit_tx, mut exit_rx) = tokio::sync::oneshot::channel::<MainLoopExit>();
    let plugin_thread = PluginThread::spawn(session, evt_tx, exit_tx, shell.take())?;

    // Multiplex pipe I/O: read commands in, write events out.
    // plugin-main が終わるのは普通 `pipe_loop` が終わった後 (下の `plugin_thread.shutdown()` が頼む)。先に
    // 終わったら **自分から終わった** (worker の wedge / panic): 命令を受ける
    // 相手がもう居ないので、pipe を開いたまま残らずにプロセスを終えて daw_gui の respawn に任せる
    // (`plugin_thread` の module doc)。`None` = panic (送らずに sender が落ちた)。`SessionLost` だけは終わる前に来る。
    let mut io = std::pin::pin!(pipe_loop(pipe, plugin_thread.sender(), evt_rx));
    let early_exit = tokio::select! {
        () = &mut io => None,
        exit = &mut exit_rx => Some(exit.ok()),
    };
    if early_exit == Some(Some(MainLoopExit::SessionLost)) {
        // daw_gui が控えを書き終えて居なくなる (pipe が切れる) まで、応答を返し続ける。
        let gui_ended = tokio::time::timeout(plugin_thread::SESSION_LOST_LIMIT, io).await.is_ok();
        tracing::info!(gui_ended, "answered daw_gui after losing the session compositor");
    }
    match early_exit {
        Some(Some(MainLoopExit::Wedged)) => plugin_thread::terminate_wedged(log_guard),
        Some(Some(MainLoopExit::EditorShellLost | MainLoopExit::SessionLost)) => plugin_thread::terminate_editor_shell_lost(log_guard),
        Some(exit) => {
            tracing::error!(?exit, "plugin-main thread ended on its own; exiting daw_plugin_host so daw_gui respawns it");
        }
        None => tracing::info!("daw_plugin_host shutting down"),
    }
    plugin_thread.shutdown();
    // 終了要求と同時に worker が固まった / editor shell を失った場合も、普通の終了 (共有ライブラリの後始末) を通さない。
    if early_exit.is_none() {
        match exit_rx.try_recv() {
            Ok(MainLoopExit::Wedged) => plugin_thread::terminate_wedged(log_guard),
            Ok(MainLoopExit::EditorShellLost | MainLoopExit::SessionLost) => plugin_thread::terminate_editor_shell_lost(log_guard),
            Ok(MainLoopExit::Normal) | Err(_) => {}
        }
    }
    tracing::info!("daw_plugin_host exiting");
    Ok(())
}

// --- pipe_loop: multiplex read (commands) + write (events) ---------------

async fn pipe_loop(
    pipe: ChildStream,
    plugin: PluginThreadSender,
    mut evt_rx: tmpsc::UnboundedReceiver<PluginEvent>,
) {
    // wire.rs の framing は cancellation-unsafe なので pipe を read/write
    // half に split して別タスクで回し、read を絶対に cancel しない
    // (daw_audio::recv_loop と同じ pattern)。
    let (mut read_half, mut write_half) = tokio::io::split(pipe);
    let writer = tokio::spawn(async move {
        while let Some(evt) = evt_rx.recv().await {
            if let Err(e) = write_msg(&mut write_half, &evt).await {
                tracing::error!(error = ?e, ?evt, "failed to forward plugin event");
                break;
            }
        }
    });
    loop {
        match read_msg::<_, PluginCommand>(&mut read_half).await {
            // (r.md #61) 正常終了要求。plugin-main へ転送せず **ここで loop を
            // 抜ける** — 後段の `plugin_thread.shutdown()` が `HostMsg::Shutdown`
            // を送って同じ teardown を走らせるので、終わり方は 1 本のまま。
            // 親 crash 時の pipe EOF (下の `Err` 枝) もそこへ合流する。
            Ok(PluginCommand::Shutdown) => {
                tracing::info!("received Shutdown");
                break;
            }
            Ok(m) => {
                log_command(&m);
                plugin.send(HostMsg::Cmd(m));
            }
            Err(e) => {
                tracing::info!(error = ?e, "pipe ended");
                break;
            }
        }
    }
    // teardown 中に emit される `SlotPluginShmemReleased` 等は、送り先の
    // daw_gui も同時に畳まれている (= Shutdown を送ったのは終了シーケンス
    // だけ) か既に消えている (= pipe EOF) ので、ここで writer を落として
    // よい。`emit` の `send` は receiver 消滅で失敗するが握り潰される。
    writer.abort();
}

/// 受信 command の diagnosis ログ (payload の大きい variant は要約)。
fn log_command(cmd: &PluginCommand) {
    match cmd {
        PluginCommand::SetSlotPlugin {
            device,
            format,
            path,
            plugin_id,
            initial_state,
            controller_state,
            param_keys,
            sound,
            wired_inputs,
            generation,
        } => {
            tracing::info!(
                ?device,
                ?format,
                path = %path.display(),
                id = %plugin_id,
                has_state = initial_state.is_some(),
                has_controller_state = controller_state.is_some(),
                param_keys = param_keys.len(),
                ?sound,
                wired_inputs,
                generation,
                "received SetSlotPlugin"
            );
        }
        PluginCommand::SetBuiltinPluginNoteMetadata { device, bpm, chunk_secs, entries, talk } => {
            tracing::debug!(
                ?device,
                bpm,
                chunk_secs,
                count = entries.len(),
                talk = talk.len(),
                "received SetBuiltinPluginNoteMetadata"
            );
        }
        // r.md #75: トランスポート中に毎 tick 来る順序ヒント。**必ず arm を持つこと** —
        // 下の catch-all は `info!` なので、arm が無いとログが優先度ヒントで溢れる。
        PluginCommand::SetVocalSynthPriority { device, playhead_beats } => {
            tracing::trace!(?device, playhead_beats, "received SetVocalSynthPriority");
        }
        // 鍵盤を押すたびに来るので、こちらも catch-all の `info!` に落とさない。
        PluginCommand::PrepareVocalKeyPreview { device, key, singer_id } => {
            tracing::trace!(?device, key, singer_id, "received PrepareVocalKeyPreview");
        }
        PluginCommand::SetupAraDocument { device, clips, bpm, archive, .. } => {
            tracing::info!(
                ?device,
                n = clips.len(),
                bpm,
                has_archive = archive.is_some(),
                "received SetupAraDocument"
            );
        }
        PluginCommand::UpdateAraRegions { device, regions } => {
            tracing::info!(?device, n = regions.len(), "received UpdateAraRegions");
        }
        other => {
            tracing::info!(?other, "received command");
        }
    }
}
