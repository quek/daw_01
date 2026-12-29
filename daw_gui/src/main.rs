use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use common::audio_bridge::AudioBridgeHandle;
use common::metrics_bridge::MetricsBridgeHandle;
use daw_gui::bootstrap::ChildEvent;
use tokio::sync::mpsc::UnboundedReceiver;
use winit::dpi::{LogicalSize, PhysicalPosition};
use daw_gui::app_event_sender::AppEventSender;
use winit::icon::{Icon, RgbaIcon};
use winit::window::WindowAttributes;

use daw_gui::app::{AppData, AppEvent};
use daw_gui::background_run::RunProfile;
use daw_gui::bootstrap::{Bootstrap, bootstrap_subprocess};
use daw_gui::dispatcher::{JobHandleDispatcher, WinitDispatcher};
#[cfg(feature = "script")]
use daw_gui::script::run_scripted;
use daw_gui::view::runner::{RunnerInit, RunnerScript, run as run_runner};

/// CLI 引数。 GUI mode の場合は `script` / `output` / `smoke_test` ともに `None`。
struct CliArgs {
    script: Option<PathBuf>,
    output: Option<PathBuf>,
    /// Free-form `--arg KEY=VALUE` pairs. Exposed to JS as
    /// `daw.scriptArgs[key]` so test scripts can take parameters.
    extra: Vec<(String, String)>,
    /// `--smoke-test <fixture.mp4>` の path。 Some の時は通常 GUI を起動
    /// しつつ background で [`daw_gui::smoke_test::spawn_orchestrator`] が
    /// programmatic に fixture を import → play → preview window capture →
    /// pixel histogram assertion → process::exit(0/1) する。
    /// `--script` とは相互排他。
    smoke_test: Option<PathBuf>,
    /// `--smoke-test-text` 引数なし flag。 true のとき
    /// [`daw_gui::smoke_test::spawn_text_overlay_orchestrator`] が
    /// track 追加 + AddTextClipAt → preview → Play → capture → text 描画
    /// histogram で assertion → process::exit(0/1)。 gui_01 Phase 78 runtime 検証用。
    /// 他の smoke / script 系と相互排他。
    smoke_test_text: bool,
    /// `--gui`: `--script` を **窓・wgpu・poller が生きている本物の GUI** に対して走らせる
    /// (script は別スレッド、app に触る手は event loop へ送る = `crate::script` module doc)。
    /// 無ければ従来どおり headless (winit 無し)。
    gui: bool,
    /// `--mute`: `--script --gui` を無音にする (窓ありの検査用。背景で走るので、実機と同じ条件が要るなら `--realtime` も)。
    /// headless の `--script` は常に無音なので、`--gui` と一緒に使う。
    mute: bool,
    /// `--realtime`: 検証用の起動を本番と同じ条件 (実物のオーディオデバイス・RT スケジューリング・worker の数) で走らせる。
    /// 既定では、ユーザーが使っている daw_gui と同時に走れるよう背景にする ([`daw_gui::background_run`])。
    realtime: bool,
    /// `--background`: 人の起動と同じ形 (single-instance・保存先とも) のまま背景で走らせ、実機の MIDI 機器も開かない。
    /// 私設の compositor の中で本体の窓を検査するテスト用。
    background: bool,
    /// 知らない引数。解釈はログの初期化より先なので、集めておいて後で知らせる。
    unknown: Vec<String>,
}

fn parse_args() -> Result<CliArgs> {
    let args: Vec<String> = std::env::args().collect();
    let mut script: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    let mut extra: Vec<(String, String)> = Vec::new();
    let mut smoke_test: Option<PathBuf> = None;
    let mut smoke_test_text = false;
    let mut gui = false;
    let mut mute = false;
    let mut realtime = false;
    let mut background = false;
    let mut unknown = Vec::new();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--script" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| anyhow::anyhow!("--script needs a path"))?;
                script = Some(PathBuf::from(v));
            }
            "--output" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| anyhow::anyhow!("--output needs a path"))?;
                output = Some(PathBuf::from(v));
            }
            "--arg" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| anyhow::anyhow!("--arg needs KEY=VALUE"))?;
                let (k, val) = v
                    .split_once('=')
                    .ok_or_else(|| anyhow::anyhow!("--arg requires KEY=VALUE form (got {v:?})"))?;
                extra.push((k.to_string(), val.to_string()));
            }
            "--smoke-test" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| anyhow::anyhow!("--smoke-test needs a path"))?;
                smoke_test = Some(PathBuf::from(v));
            }
            "--smoke-test-text" => {
                smoke_test_text = true;
            }
            "--gui" => {
                gui = true;
            }
            "--mute" => {
                mute = true;
            }
            "--realtime" => {
                realtime = true;
            }
            "--background" => {
                background = true;
            }
            "--help" | "-h" => {
                println!(
                    "daw_gui [--script <path.js>] [--output <path.wav>] [--arg KEY=VALUE]... \
                     [--smoke-test <fixture.mp4>] [--smoke-test-text] [--gui [--mute]] [--realtime | --background]"
                );
                std::process::exit(0);
            }
            _ => {
                unknown.push(args[i].clone());
            }
        }
        i += 1;
    }
    if script.is_some() && (smoke_test.is_some() || smoke_test_text) {
        anyhow::bail!("--script and --smoke-test[-text] are mutually exclusive");
    }
    if realtime && background {
        anyhow::bail!("--realtime and --background are mutually exclusive");
    }
    if gui && script.is_none() {
        anyhow::bail!("--gui は --script と一緒に使う (通常起動はもともと GUI)");
    }
    if mute && !gui {
        anyhow::bail!("--mute は --script --gui と一緒に使う (headless の --script は常に無音)");
    }
    if smoke_test.is_some() && smoke_test_text {
        anyhow::bail!("--smoke-test and --smoke-test-text are mutually exclusive");
    }
    Ok(CliArgs {
        script,
        output,
        extra,
        smoke_test,
        smoke_test_text,
        gui,
        mute,
        realtime,
        background,
        unknown,
    })
}

/// メインウィンドウのアイコンを、 build.rs が
/// `OUT_DIR/window_icon.rgba` にラスタライズした 256x256 straight-RGBA から構築する。
/// `RgbaIcon::new` は straight (非 premultiplied) RGBA / 所有 `Vec<u8>` を要求する。
/// 構築失敗 (寸法不一致等) は握りつぶさず warn して None (= アイコン無し) で続行する。
fn window_icon() -> Option<Icon> {
    const ICON_RGBA: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/window_icon.rgba"));
    // 寸法の SSoT は build.rs の WINDOW_ICON_SIZE 一本。 ここで再宣言して二重化せず、
    // build.rs が書いた square straight-RGBA バッファ長から edge を導出する
    // (4 byte/px の正方形なので edge = sqrt(len/4))。
    let edge = ((ICON_RGBA.len() / 4) as f64).sqrt() as u32;
    match RgbaIcon::new(ICON_RGBA.to_vec(), edge, edge) {
        Ok(icon) => Some(Icon::from(icon)),
        Err(e) => {
            tracing::warn!(error = %e, "failed to build window icon; continuing without");
            None
        }
    }
}

fn main() -> Result<std::process::ExitCode> {
    // 終了シグナルを通常の終了シーケンスへ流す。mask は後から作るスレッドへ引き継がれるので、
    // **どのスレッドよりも先に** (ログの書き手のスレッドより前に) 入れる。
    let signals = daw_gui::session_end::block_termination_signals();
    let cli = parse_args()?;
    // 人が使う起動だけが、ログを `logs/` に残す。
    let interactive = cli.script.is_none() && cli.smoke_test.is_none() && !cli.smoke_test_text;
    if !interactive || cli.background {
        daw_gui::background_run::mark_verification();
    }
    let log_dir = common::logging::log_dir(daw_gui::background_run::is_verification());
    let _log_guard = daw_gui::session_end::hold_log_guard(common::logging::init_tracing("daw_gui", &log_dir));
    tracing::info!("daw_gui starting");
    for arg in &cli.unknown {
        tracing::warn!(%arg, "ignoring unknown argument");
    }
    if let Err(e) = signals {
        tracing::warn!(error = %e, "termination signals are not handled; they will kill daw_gui immediately");
    }
    common::shmem::reclaim_orphans();

    if cli.script.is_some() && !cli.gui {
        daw_gui::display_backend::mark_headless();
    }

    // 足りない global を起動前に検査する。必須が欠ければここで止め、
    // 任意が欠けるだけなら何が使えないかをログに出して続ける (docs/plan_wayland_native.md §9.1)。
    if !daw_gui::display_backend::is_headless() {
        match daw_gui::display_backend::probe_wayland() {
            Ok(caps) => {
                for m in &caps.degraded {
                    tracing::warn!("Wayland: {m}");
                }
                if !caps.fatal.is_empty() {
                    anyhow::bail!("この compositor では起動できません: {}", caps.fatal.join(" / "));
                }
            }
            Err(e) => anyhow::bail!("{e}"),
        }
    }

    // 対話 GUI は single-instance。 2 つ目の起動は既存ウィンドウを
    // 前面化して即終了する。 --script (WAV 書き出し) / --smoke-test[-text] (CI
    // 検証) は対象外 — 開発インスタンスを開いたまま並行実行できる必要があるため。
    // bootstrap_subprocess (子プロセス起動 / audio device open) より前に弾く。
    let mut singleton = if interactive {
        match daw_gui::single_instance::acquire() {
            Ok(daw_gui::single_instance::SingleInstance::AlreadyRunning) => {
                tracing::info!(
                    "daw_gui already running; brought the existing window to front, exiting"
                );
                return Ok(std::process::ExitCode::SUCCESS);
            }
            Ok(daw_gui::single_instance::SingleInstance::Primary(g)) => Some(g),
            Err(e) => {
                tracing::warn!(error = ?e, "single-instance gate unavailable; continuing without it");
                None
            }
        }
    } else {
        None
    };

    // 音を聴く起動 (人の起動と、`--mute` 無しの `--script --gui`) 以外は背景で走らせ、窓なしの script と `--mute` は無音。
    let audible = interactive || (cli.gui && !cli.mute);
    let profile = RunProfile {
        mute_output: cli.script.is_some() && !audible,
        background: cli.background || (!audible && !cli.realtime),
    };
    if profile.background {
        daw_gui::background_run::lower_priority();
    }

    // per-user データ root。検証用の起動 (`--script` / `--smoke-test[-text]`) はユーザーが使って
    // いる daw_gui と並んで走るので、recent / recovery / 取り込みキャッシュを一時 root に隔離する
    // (`IsolatedAppDirs` の doc)。drop で消えるので main の終わりまで持つ。
    let isolated = if interactive {
        None
    } else {
        let label = if cli.script.is_some() { "script" } else { "smoke_test" };
        Some(common::app_dirs::IsolatedAppDirs::create(label)?)
    };
    let app_dirs = match &isolated {
        Some(isolated) => Some(isolated.dirs().clone()),
        None => common::app_dirs::AppDirs::production(),
    };

    // r.md #156: 開くオーディオデバイスは app_config から (`AppData::new` が読むのと同じファイル)。検証用の起動は
    // 隔離 root なので既定 (OS 標準の既定デバイス。背景なら音の出ない合成デバイス) で始まり、ユーザーが保存した実機の
    // ドライバーを勝手に開かない。
    let device_config = app_dirs
        .as_ref()
        .map(|d| daw_gui::app_config::load(d.app_config()).audio_device)
        .unwrap_or_default();
    let bootstrap = bootstrap_subprocess(profile, device_config)?;

    if let (Some(script_path), false) = (cli.script.as_ref(), cli.gui) {
        tracing::info!(script = %script_path.display(), "headless script mode");
        #[cfg(feature = "script")]
        return run_scripted(bootstrap, script_path, cli.output.as_deref(), &cli.extra, app_dirs)
            .map(|()| std::process::ExitCode::SUCCESS);
        // boa_engine (JS エンジン) は default ビルドのコールド時間短縮のため除外している。
        // --script を使う headless テストは `--features script` を付けてビルドすること。
        #[cfg(not(feature = "script"))]
        {
            // output / extra は script モード専用。feature off では未使用なので明示的に
            // 読んで dead_code を回避しつつ、bootstrap (子プロセス所有) を畳んでから返す。
            let _ = (cli.output.as_ref(), cli.extra.len());
            bootstrap.shutdown(false);
            anyhow::bail!(
                "--script requires building daw_gui with `--features script` \
                 (the JS test driver / boa_engine is gated out of default builds to keep them fast)"
            );
        }
    }

    // `singleton` は run_gui (= event loop) が返るまで保持し、 ゲートを握り続ける。前面化の要求の受け口だけを
    // 取り出して event loop 側へ渡す。
    let raise_listener = singleton.as_mut().and_then(daw_gui::single_instance::Guard::raise_listener);
    // 人が使う起動だけが実機の MIDI 機器を開く。検証用の起動が開くと、起動中のユーザーの daw_gui が使っている
    // Launchpad を DAW モードに入れ直して LED を上書きし、終わるときに Standalone へ戻す。
    let opens_midi_devices = !daw_gui::background_run::is_verification();
    let outcome = run_gui(
        bootstrap,
        cli.smoke_test,
        cli.smoke_test_text,
        raise_listener,
        app_dirs,
        cli.script.map(|path| GuiScript { path, output: cli.output, extra: cli.extra }),
        opens_midi_devices,
    )?;
    if outcome.forced {
        // `_exit` は drop を通さないので、このスレッドの分だけ先に片付ける。
        drop(isolated);
        drop(singleton);
        daw_gui::session_end::terminate_now(i32::from(outcome.exit_code), || ());
    }
    Ok(std::process::ExitCode::from(outcome.exit_code))
}

/// `--script <js> --gui` の指定 (script の path と、headless と同じ `--output` / `--arg`)。
/// `script` feature 無しのビルドでは中身を読まず「エラーにする」だけなので dead_code を許す。
#[cfg_attr(not(feature = "script"), allow(dead_code))]
struct GuiScript {
    path: PathBuf,
    output: Option<PathBuf>,
    extra: Vec<(String, String)>,
}

/// proxy が出来てから script スレッドを起こす closure。型の正本は `daw_gui::script::ScriptStarter`
/// だが、`script` feature 無しのビルドでも `run_gui` の signature を保つためここで同じ形を持つ。
type ScriptStarter = Box<dyn FnOnce(AppEventSender) + Send>;

/// `app_dirs` は per-user データディレクトリの SSoT (window_state load / AppData の recent /
/// recovery / 取り込みキャッシュが全てここから解決される)。smoke test では隔離 root。
fn run_gui(
    mut bootstrap: Bootstrap,
    smoke_test_fixture: Option<PathBuf>,
    smoke_test_text: bool,
    raise_listener: Option<daw_gui::single_instance::RaiseListener>,
    app_dirs: Option<common::app_dirs::AppDirs>,
    gui_script: Option<GuiScript>,
    opens_midi_devices: bool,
) -> Result<daw_gui::view::runner::RunnerOutcome> {
    tracing::info!("opening main window");

    // GUI mode で必要な channel/handle を `Bootstrap` から取り出す。
    // private keep-alive (子プロセス / job / shmem) は `bootstrap`
    // 自身が握ったまま、 この関数 stack で `run_runner` 終了まで生かす。
    // r.md #61: 解体は `Bootstrap::shutdown()` (明示順序)。event loop を抜けた
    // 時点で子プロセスは既に自力 exit 済み (終了シーケンスが待ち合わせている)。
    let audio_tx = bootstrap.audio_tx.clone();
    let plugin_tx = bootstrap.plugin_tx.clone();
    let incoming_rx = bootstrap
        .take_incoming_rx()
        .expect("Bootstrap.incoming_rx already taken");
    let bridge = Arc::clone(&bootstrap.bridge);
    let metrics = Arc::clone(&bootstrap.metrics);
    // r.md #50: マスター出力サンプルのリング (テレメトリポーラの解析器が読む)。
    let scope = Arc::clone(&bootstrap.scope);
    // r.md #129: EQ Par の device ごとのサンプルリング (同じポーラが読む)。
    let device_scope = Arc::clone(&bootstrap.device_scope);
    let fm4_view = Arc::clone(&bootstrap.fm4_view);
    let job = Arc::clone(&bootstrap.job);
    let plugin_db = bootstrap.plugin_db.clone();
    let supervisor = Arc::clone(&bootstrap.supervisor);
    // (A1 r.md #8) bootstrap が解決したデバイス実レート (Copy なので closure へ move)。
    let sample_rate = bootstrap.sample_rate;
    // r.md #156: daw_audio が起動時に開いたオーディオデバイス。
    let device_info = bootstrap.device_info.clone();

    // 前回終了時の window geometry を復元。 存在しなければ default (1280×800)。
    // 位置は physical (= screen 座標)、 サイズは logical (= DPI 差吸収) で保存。
    let saved_window = app_dirs
        .as_ref()
        .map(|d| d.window_state())
        .and_then(daw_gui::window_state::load);
    let init_state = saved_window.unwrap_or_default();
    let mut window_attrs = daw_gui::display_backend::with_app_id(WindowAttributes::default())
        .with_title("daw_01")
        .with_window_icon(window_icon())
        .with_surface_size(LogicalSize::new(init_state.width, init_state.height));
    // Wayland の窓は位置を持たない (保存も `None`)。位置があるときだけ復元する。
    if let (Some(x), Some(y)) = (init_state.x, init_state.y) {
        window_attrs = window_attrs.with_position(PhysicalPosition::new(x, y));
    }
    if init_state.maximized {
        window_attrs = window_attrs.with_maximized(true);
    }
    // `--script --gui`: runner に渡す受け口と、proxy が出来てから script スレッドを起こす starter。
    // `script` feature 無しのビルドで `--gui` を渡されたら、黙って通常起動にせずエラーにする。
    #[cfg(feature = "script")]
    let (script_attach, script_start): (Option<Box<dyn RunnerScript>>, Option<ScriptStarter>) =
        match gui_script {
            Some(GuiScript { path, output, extra }) => {
                let io = daw_gui::script::ScriptIo::from_bootstrap(&bootstrap);
                let (attach, start) = daw_gui::script::prepare_gui(path, output, extra, io);
                (Some(Box::new(attach)), Some(start))
            }
            None => (None, None),
        };
    #[cfg(not(feature = "script"))]
    let (script_attach, script_start): (Option<Box<dyn RunnerScript>>, Option<ScriptStarter>) = {
        anyhow::ensure!(
            gui_script.is_none(),
            "--script requires building daw_gui with `--features script`"
        );
        (None, None)
    };

    let init = RunnerInit {
        window_attrs,
        script: script_attach,
        build_app: Box::new(move |proxy: AppEventSender| {
            let event_dispatcher: Arc<dyn daw_gui::dispatcher::BackgroundDispatcher> =
                Arc::new(WinitDispatcher::new(proxy.clone()));
            let job_dispatcher: Arc<dyn daw_gui::dispatcher::JobDispatcher> =
                Arc::new(JobHandleDispatcher::new(job));
            let mut app = AppData::new(
                audio_tx,
                plugin_tx,
                None,
                plugin_db,
                event_dispatcher,
                job_dispatcher,
                Some(supervisor),
                app_dirs.clone(),
                sample_rate,
            );
            // resource monitor (r.md #3): per-plugin CPU の直接読み出し用に
            // MetricsBridge ハンドルを AppData へ持たせる。
            app.ipc.shm.audio = Some(Arc::clone(&bridge));
            app.ipc.shm.metrics = Some(Arc::clone(&metrics));
            app.ipc.shm.device_scope = Some(Arc::clone(&device_scope));
            app.ipc.shm.fm4_view = Some(Arc::clone(&fm4_view));
            app.audio_device.info = Some(device_info.clone());
            // 前回の終了で持ち越した未保存のプロジェクトを開き直す (検証用の起動は隔離 root なので何も無い)。
            app.reopen_held_over_docs();
            // r.md #49: smoke test は preview 窓を撮って
            // 検証する。窓がフォーカスを得るかは実行環境次第なので、省電力で描画が
            // 止まると「真っ黒 = 視覚回帰」と誤検出しうる。検証対象は描画結果なので
            // この経路だけアクティブ判定を固定する。
            app.activity.force_active = smoke_test_fixture.is_some() || smoke_test_text;

            // r.md #49: 省電力中は背景 poller 自身に止まってもらう
            // (`AppData` 側が毎イベントで最新値を書き込む共有フラグ)。
            let awake = Arc::clone(&app.activity.awake);
            spawn_playhead_poller(
                PollerHandles {
                    bridge,
                    metrics: Arc::clone(&metrics),
                    scope,
                    device_scope,
                    fm4_view,
                    meter_control: Arc::clone(&app.meter_control),
                    sampler_shared: Arc::clone(&app.sampler.shared),
                    awake: Arc::clone(&awake),
                    active_project: Arc::clone(&app.activity.active_project),
                },
                proxy.clone(),
            );
            spawn_resource_sysinfo_poller(proxy.clone(), awake);
            spawn_autosave_timer(proxy.clone());
            // MIDI 機器 (入力デバイス / Launchpad) は hub スレッドが開く (起動中の抜き差しも拾う)。
            if opens_midi_devices {
                app.start_midi_hub(proxy.clone());
            }
            spawn_incoming_bridge(incoming_rx, proxy.clone());

            // primary インスタンスは、 2 つ目の起動からの前面化要求を
            // 待つ listener を立てる (event 受信 → RaiseMainWindow を event loop へ)。
            // smoke-test / script モードはゲート対象外なので primary フラグは立たない。
            if let Some(listener) = raise_listener {
                let raise_proxy = proxy.clone();
                if let Err(e) = daw_gui::single_instance::spawn_raise_listener(listener, move |token| {
                    let _ = raise_proxy.send_event(AppEvent::RaiseMainWindow { token });
                }) {
                    tracing::warn!(error = ?e, "failed to start single-instance raise listener");
                }
            }

            // `--smoke-test <fixture>` → background orchestrator drives
            // ImportVideo / TogglePreviewWindow / Play via the same
            // proxy and runs a pixel-histogram assertion against the
            // preview window. Process exits with 0 (pass) / 1 (fail)
            // when the orchestrator finishes — see `smoke_test.rs`.
            if let Some(fixture) = smoke_test_fixture {
                tracing::info!(
                    fixture = %fixture.display(),
                    "smoke test mode — orchestrator will exit the process on completion"
                );
                daw_gui::smoke_test::spawn_orchestrator(fixture, proxy.clone());
            }

            // `--smoke-test-text` → text overlay orchestrator drives
            // AddInstrumentTrack + AddTextClipAt → TogglePreviewWindow → Play
            // and asserts the preview shows visible text. Mutually exclusive with the
            // fixture-based smoke (= CLI parser rejects the combination).
            if smoke_test_text {
                tracing::info!(
                    "text overlay smoke test mode — orchestrator will exit the process on completion"
                );
                daw_gui::smoke_test::spawn_text_overlay_orchestrator(proxy.clone());
            }

            // `--script <js> --gui`: proxy が手に入った今、script スレッドを起こす
            // (受け口は `RunnerInit::script` で runner へ渡してある)。
            if let Some(start) = script_start {
                start(proxy.clone());
            }

            app
        }),
    };

    let outcome = match run_runner(init) {
        Ok(outcome) => outcome,
        Err(e) => {
            // シーケンスを通っていないので `drained: false` — `Bootstrap::shutdown`
            // 側で子に graceful exit の猶予を与えてもらう。
            tracing::error!(error = ?e, "event loop error");
            daw_gui::view::runner::RunnerOutcome {
                exit_code: 1,
                drained: false,
                forced: true,
            }
        }
    };
    bootstrap.shutdown(outcome.drained);
    tracing::info!(exit_code = outcome.exit_code, "daw_gui exiting");
    Ok(outcome)
}

// ----- 背景スレッド (GUI mode 専用) -----------------------------------------

fn spawn_incoming_bridge(
    mut rx: UnboundedReceiver<ChildEvent>,
    proxy: AppEventSender,
) {
    std::thread::spawn(move || {
        while let Some(msg) = rx.blocking_recv() {
            // v29: pipe が型分割されたので bridge も 2 系統。 変換は従来どおり
            // 1 protocol event = 1 AppEvent を維持する。
            // direct-wrap: protocol event を丸ごと `AppEvent` に包んで app へ送る。
            // variant ごとの処理接続は `handler::ipc` の dispatch_* が担う
            // (旧 1:1 bridge audio_event_to_app / plugin_event_to_app を廃止)。
            let event = match msg {
                ChildEvent::Audio(ev) => AppEvent::Audio(ev),
                ChildEvent::Plugin(ev) => AppEvent::Plugin(ev),
            };
            if proxy.send_event(event).is_err() {
                break;
            }
        }
    });
}

fn spawn_autosave_timer(proxy: AppEventSender) {
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_secs(30));
            if proxy.send_event(AppEvent::AutosaveTick).is_err() {
                break;
            }
        }
    });
}

/// r.md #49: 省電力中の poll 間隔。
///
/// 完全に止めないのは `on_tick` に同居する 3 つの watchdog (panic 遅延 reinit /
/// 書き出し 60s / plugin state round-trip) を生かしておくため — いずれも閾値が
/// 秒オーダーなので数 Hz で足りる。
///
/// 1 秒まで伸ばさないのは**復帰の応答性**のため。フォーカスが戻っても、寝ている
/// スレッドは起きるまで間隔ぶん待つので、そのまま復帰後のメーター / プレイヘッドの
/// 遅れになる。値が変わらなければ再描画は起きない (指紋比較) ので、この頻度の
/// 起床自体はほぼ無コスト。30Hz のうち 7/8 の起床が消える。
const IDLE_POLL_INTERVAL: Duration = Duration::from_millis(250);

/// リソースモニターの表示更新レート。ステータスバーの読み値 (整数パーセント) は
/// 毎 tick 揺れるので、30Hz で流すと **停止中でも DSP% が変わるだけで全画面を
/// 30fps 描き直す**ことになる。表示に必要なのは数 Hz なので tick を間引く
/// (REAPER が `Meter update frequency` を別設定に持っているのと同じ理由)。
const METRICS_TICK_DIVISOR: u32 = 8;

/// テレメトリスレッドが読む共有面 (全部 `Arc`、GUI スレッドと共有)。
struct PollerHandles {
    bridge: Arc<AudioBridgeHandle>,
    metrics: Arc<MetricsBridgeHandle>,
    scope: Arc<common::scope_bridge::ScopeBridgeHandle>,
    device_scope: Arc<common::device_scope_bridge::DeviceScopeBridgeHandle>,
    fm4_view: Arc<common::fm4_view::Fm4ViewBridge>,
    meter_control: Arc<std::sync::Mutex<daw_gui::master_meter::settings::MeterControl>>,
    sampler_shared: Arc<daw_gui::state::sampler::SamplerShared>,
    awake: Arc<std::sync::atomic::AtomicBool>,
    /// `docs/plan_project_tabs.md` §5.4: 重い面 (メーター / 変調値 / ボイス / ランチャー)
    /// を読むタブ (= アクティブなタブ、`AppData` が切替で書く)。
    active_project: Arc<std::sync::atomic::AtomicU64>,
}

/// 数が曲で決まる面 (トラック / GR / 変調値 / ランチャー行) から読んで流す tick 群と、その使い回しバッファ。
/// 面は engine が作り直す伸びる面 (`docs/plan_unbounded_tracks.md` §3) なので、アクティブなタブの面の
/// id が変わったら開き直す。
#[derive(Default)]
struct PlaneTicks {
    plane: Option<common::audio_bridge::TelemetryPlane>,
    peaks: Vec<(u32, f32, f32)>,
    voices: Vec<(u32, common::audio_bridge::VoiceSnapshot)>,
    native: Vec<(u64, common::audio_bridge::NativeReadout)>,
    mods: common::mod_plane::ModPlane,
    launcher: Vec<(u64, common::audio_bridge::LauncherRowSnapshot)>,
}

impl PlaneTicks {
    /// `send` で流す。`false` = event loop が閉じた。面が開けない tick (engine がまだ作っていない / 開けない) は面の値を
    /// 送らない (GUI は前回値を保つ) — 面に依らない tick を巻き添えで止めない。
    fn send(
        &mut self,
        bridge: &AudioBridgeHandle,
        project: common::protocol::ProjectKey,
        active: &common::audio_bridge::ProjectTelemetry,
        elapsed: f32,
        send: impl Fn(AppEvent) -> bool,
    ) -> bool {
        let plane_id = active.plane_id();
        if self.plane.as_ref().map_or(0, common::audio_bridge::TelemetryPlane::id) != plane_id {
            self.plane = (plane_id != 0)
                .then(|| common::audio_bridge::TelemetryPlane::open(bridge.os_id(), plane_id).ok())
                .flatten();
        }
        // master の Limiter の GR は面の外 (per-track のメーターと同じ tick で送る)。
        let master_limiter_gr_db = active.master_limiter_gr_db();
        let Some(p) = self.plane.as_ref() else {
            return send(AppEvent::TrackPeaksTick { project, tracks: None, native: None, master_limiter_gr_db, elapsed });
        };
        // docs/plan_modulation.md §4.2 / r.md #89: 変調値面は id 表と値の組なので seqlock で読む。破れた tick は
        // **送らない** (破れた組を送ると 1 フレームだけ別のソースの値で絵が動く)。
        if p.read_mod_plane(&mut self.mods) && !send(AppEvent::ModScalarsTick { project, plane: std::mem::take(&mut self.mods) }) {
            return false;
        }
        // トラック面 (post-fader ピークと、変調ラックの per-voice カーソル r.md #117)。破れた tick はピークを
        // `None` で送り (GUI は前回値を保つ)、ボイスは送らない。
        let tracks_ok = p.read_tracks(&mut self.peaks, &mut self.voices);
        if tracks_ok && !send(AppEvent::TrackVoicesTick { project, voices: std::mem::take(&mut self.voices) }) {
            return false;
        }
        // r.md #129: 内蔵 device の値の面は engine の compile 順なので id 昇順に並べて送る (GUI は表示値と
        // 1 回のマージで突き合わせる、`NativeGrDisplay::update`)。
        let native = p.read_native_meters(&mut self.native).then(|| {
            self.native.sort_unstable_by_key(|e| e.0);
            self.native.clone()
        });
        let tracks = tracks_ok.then(|| std::mem::take(&mut self.peaks));
        if !send(AppEvent::TrackPeaksTick { project, tracks, native, master_limiter_gr_db, elapsed }) {
            return false;
        }
        // r.md #87: ランチャーの走行状態。**`Song` には入らない表示専用データ** (計画書 §1.4) で、フォロー
        // アクションで移った先はここにしか出ない。
        p.launcher_row_snapshots(&mut self.launcher);
        send(AppEvent::LauncherRowsTick { project, rows: std::mem::take(&mut self.launcher) })
    }
}

fn spawn_playhead_poller(handles: PollerHandles, proxy: AppEventSender) {
    let PollerHandles {
        bridge,
        metrics,
        scope,
        device_scope,
        fm4_view,
        meter_control,
        sampler_shared,
        awake,
        active_project,
    } = handles;
    std::thread::spawn(move || {
        // Global Sampler (`docs/plan_global_sampler.md` §3.3): 現世代のリングを
        // 読み進めて波形バケツを作る。世代が変わったら reader を作り直す。
        let mut sampler_builder: Option<daw_gui::state::sampler::OverviewBuilder> = None;
        let mut plane_ticks = PlaneTicks::default();
        let mut plugin_plane: Option<common::metrics_bridge::PluginMetricsPlane> = None;
        let mut fm4_views = common::fm4_view::Fm4ViewReader::default();
        let mut device_spectra = daw_gui::master_meter::device_spectrum::DeviceSpectrumPoller::default();
        // r.md #50: マスター出力サンプルのリング読み手と、そこから全メーターを
        // 導く解析器。ここが唯一の読み手 (単一 reader 前提のカーソル)。
        let mut scope_reader = scope.reader();
        let mut scope_buf: Vec<[f32; 2]> =
            Vec::with_capacity(common::scope_bridge::max_read_frames(scope.sample_rate()));
        let mut analyzer =
            daw_gui::master_meter::MasterAnalyzer::new(scope.sample_rate());
        let mut last_meter_at = std::time::Instant::now();
        let mut tick_count: u32 = 0;
        loop {
            let awake_now = awake.load(std::sync::atomic::Ordering::Acquire);
            std::thread::sleep(if awake_now {
                Duration::from_millis(33)
            } else {
                IDLE_POLL_INTERVAL
            });
            tick_count = tick_count.wrapping_add(1);
            // `docs/plan_project_tabs.md` §5.4: transport の軽い面は **開いている全タブ**
            // ぶん送る (タブの ▶ 表示 / 背景タブの再生位置)。r.md #51: 「走っているか」
            // 「録音してよいか」は engine が所有する事実。GUI は他の telemetry と同じ面で
            // 観測する。
            let mut send_failed = false;
            // 面の値より先に読む ([`AudioBridgeHandle::generation`])。
            let generation = bridge.generation();
            let send = |event| proxy.send_event(AppEvent::Telemetry { generation, event: Box::new(event) }).is_ok();
            for (key, slot) in bridge.live_projects() {
                let tick = AppEvent::Tick {
                    project: key,
                    samples: slot.playhead_samples(),
                    beat: slot.playhead_beat(),
                    preroll: slot.preroll_remaining(),
                    playing: slot.playing(),
                    recording_live: slot.recording_live(),
                };
                send_failed = !send(tick);
                if slot.take_stopped_past_end() {
                    send_failed |= !send(AppEvent::StoppedPastSongEnd { project: key });
                }
                if send_failed {
                    break;
                }
            }
            if send_failed {
                break;
            }
            // 重い面 (メーター / 変調値面 / ボイス / ランチャー走行状態) はアクティブな
            // タブの slot だけ。まだ claim されていない (OpenProject 前) なら送らない。
            let active_key = common::protocol::ProjectKey(
                active_project.load(std::sync::atomic::Ordering::Acquire),
            );
            let Some(active) = bridge.find_project(active_key) else {
                continue;
            };
            let preroll = active.preroll_remaining();
            let playing = active.playing();
            // r.md #50: マスターメーター。パネルが閉じているときは解析ごと止める
            // (リングは読み捨ててカーソルだけ進め、再表示で古い音が流れ込まない
            // ようにする)。
            let now = std::time::Instant::now();
            let elapsed = now.duration_since(last_meter_at).as_secs_f32();
            last_meter_at = now;
            scope_buf.clear();
            let outcome = scope_reader.read(&scope, &mut scope_buf);
            let control = meter_control.lock().ok().map(|c| daw_gui::master_meter::settings::MeterControl {
                settings: c.settings,
                loudness_reset_epoch: c.loudness_reset_epoch,
                peak_reset_epoch: c.peak_reset_epoch,
                active: c.active,
            });
            if let Some(control) = control
                && control.active
            {
                // r.md #57: 停止したら積算を止める (EBU Tech 3341 §2.2 の
                // running / stand-by)。count-in 中は engine が scope リングへ何も
                // 書かない = プログラムではないので running に含めない。
                let rolling = playing && preroll == 0;
                let snapshot = analyzer
                    .tick(
                        &control,
                        scope.sample_rate(),
                        &scope_buf,
                        elapsed,
                        outcome.dropped > 0,
                        rolling,
                    )
                    .clone();
                if proxy
                    .send_event(AppEvent::MasterMeterTick(Box::new(snapshot)))
                    .is_err()
                {
                    break;
                }
            }
            if !plane_ticks.send(&bridge, active_key, active, elapsed, send) {
                break;
            }
            // r.md #129 (Q14): EQ Par のスペクトラム。解析はマスターのスペクトラムと同じ設定で回す。
            let spectrum_settings = meter_control.lock().map(|c| c.settings).unwrap_or_default();
            // 表示が変わらない tick (停止中の無音) は送らない (r.md #49、`DeviceSpectrumPoller::tick`)。
            if let Some(t) = device_spectra.tick(&device_scope, active_key, &spectrum_settings)
                && proxy
                    .send_event(AppEvent::DeviceSpectrumTick {
                        project: active_key,
                        spectra: t.spectra,
                        visual_digest: t.visual_digest,
                    })
                    .is_err()
            {
                break;
            }
            // 画面に出ている FM4 の中身 (変わった tick だけ)。
            if let Some(views) = fm4_views.read(&fm4_view, active_key)
                && proxy.send_event(AppEvent::Fm4ViewTick { project: active_key, views }).is_err()
            {
                break;
            }
            // Global Sampler: リングの新着を波形バケツにして流す。1 tick の読み量は
            // 1 秒ぶんに抑える (省電力からの復帰で一気に読み過ぎない、scope と同じ)。
            if let Some((generation, ring)) = sampler_shared.current() {
                if sampler_builder.as_ref().is_none_or(|b| b.generation() != generation) {
                    sampler_builder =
                        Some(daw_gui::state::sampler::OverviewBuilder::new(generation, &ring));
                }
                let max_frames = ring.sample_rate().max(1) as usize;
                if let Some(tick) = sampler_builder
                    .as_mut()
                    .and_then(|b| b.tick(&ring, max_frames))
                    && proxy.send_event(AppEvent::Sampler(daw_gui::event_sampler::SamplerEvent::Tick(tick))).is_err()
                {
                    break;
                }
            } else {
                sampler_builder = None;
            }
            // resource monitor (r.md #3): DSP load (peak は swap でリセット) /
            // xrun / buffer を読み UI へ流す。
            // r.md #49: 表示レートは playhead より低くてよいので間引く。
            if !tick_count.is_multiple_of(METRICS_TICK_DIVISOR) {
                continue;
            }
            let (buffer_frames, sample_rate) = metrics.buffer_info();
            // per-plugin の直近 `process()` 時間は plugin host が作り直す計測面にある (§4)。id が変わったら開き直す。
            let plugin_plane_id = metrics.plugin_plane_id();
            if plugin_plane.as_ref().map_or(0, common::metrics_bridge::PluginMetricsPlane::id) != plugin_plane_id {
                plugin_plane = (plugin_plane_id != 0)
                    .then(|| common::metrics_bridge::PluginMetricsPlane::open(metrics.os_id(), plugin_plane_id).ok())
                    .flatten();
            }
            let mut plugin_us = Vec::new();
            if let Some(pp) = plugin_plane.as_ref() {
                pp.read(&mut plugin_us);
            }
            if proxy
                .send_event(AppEvent::MetricsTick {
                    dsp_load_peak: metrics.take_dsp_load_peak(),
                    dsp_load_avg: metrics.dsp_load_avg(),
                    xrun_count: metrics.xrun_count(),
                    buffer_frames,
                    sample_rate,
                    // グラフ内訳は **ここが唯一の読み手**。swap で 0 に戻すので、
                    // 値は「直近の UI 窓の合計」になる (dsp_load_peak と同じ作法)。
                    graph: metrics.take_graph(),
                    plugin_us,
                })
                .is_err()
            {
                break;
            }
        }
    });
}

/// resource monitor (r.md #3): daw_01 セッション (daw_gui + 子プロセス群) の
/// system CPU% と常駐メモリを sysinfo で ~1Hz ポーリングし UI へ流す。 DSP load
/// とは別物の「アプリ全体の重さ」。 RT パス外の専用スレッド。
fn spawn_resource_sysinfo_poller(
    proxy: AppEventSender,
    awake: Arc<std::sync::atomic::AtomicBool>,
) {
    std::thread::spawn(move || {
        let self_pid = sysinfo::get_current_pid().ok();
        let mut sys = sysinfo::System::new();
        loop {
            std::thread::sleep(Duration::from_millis(1000));
            // r.md #49: `refresh_processes(All)` は**全プロセス列挙**で、この
            // poller の中で圧倒的に重い。省電力中は読み手 (リソースモニター) が
            // 見えていないので、送るのを止めるのではなく **poll 自体をしない**。
            if !awake.load(std::sync::atomic::Ordering::Acquire) {
                continue;
            }
            // 読むのは CPU と常駐メモリだけ (`refresh_processes` の既定はディスク I/O と exe も
            // 全プロセスぶん取る)。親 pid は種類に依らず毎回入る。
            sys.refresh_processes_specifics(
                sysinfo::ProcessesToUpdate::All,
                true,
                sysinfo::ProcessRefreshKind::nothing().with_cpu().with_memory(),
            );
            let Some(self_pid) = self_pid else {
                continue;
            };
            // 自プロセス + その子 (daw_audio / daw_plugin_host / VOICEVOX engine)
            // を合算 = daw_01 セッション全体の負荷。
            let mut cpu = 0.0f32;
            let mut mem_bytes = 0u64;
            for proc in sys.processes().values() {
                if proc.pid() == self_pid || proc.parent() == Some(self_pid) {
                    cpu += proc.cpu_usage();
                    mem_bytes += proc.memory();
                }
            }
            // sysinfo の cpu_usage は 1 コア = 100%。 システム全体に対する % へ正規化。
            let n_cpus = sys.cpus().len().max(1) as f32;
            if proxy
                .send_event(AppEvent::SystemMetricsTick {
                    cpu: cpu / n_cpus,
                    mem_mb: mem_bytes as f32 / (1024.0 * 1024.0),
                })
                .is_err()
            {
                break;
            }
        }
    });
}
