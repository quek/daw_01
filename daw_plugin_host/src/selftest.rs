//! 使い捨ての自己診断モード (`--editor-selftest` / `--ara-selftest`)。daw_gui を起こさずにプラグインを 1 つ読み込み、
//! 窓や ARA の手順だけを走らせる。入口の振り分けは `startup`。

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use common::plugin_format::PluginFormat;

use crate::os_loop::pump_pending_messages;
use crate::plugin_instance::{HostCallbacks, LoadAudioFormat, LoadedPlugin, load_plugin};
use crate::{editor_window, module_cache, plugin_instance};
#[cfg(target_os = "linux")]
use crate::{run_loop, wsl_quirks};

/// Editor-window self-test (see the `--editor-selftest` dispatch in [`crate::startup::run`]).
///
/// **daw_gui を起動しない**ので、ここで観測される activation / focus の挙動には
/// daw_gui は一切関与しない。ここでも「クリックした瞬間だけアクティブ色になって
/// すぐ戻る」が再現するならホスト側 (この WNDPROC or プラグイン) が原因、
/// 再現しないなら daw_gui 側が原因、という二分になる。
pub(crate) fn editor_selftest(
    path: &std::path::Path,
    target_id: &str,
    seconds: u64,
    mut shell: Option<crate::shell_link::ShellLink>,
) -> Result<()> {
    use std::io::Write;
    let step = |msg: &str| {
        let mut out = std::io::stdout();
        let _ = writeln!(out, "editor-selftest: {msg}");
        let _ = out.flush();
    };

    anyhow::ensure!(
        crate::shell_link::mode() != crate::shell_link::EditorShellMode::None,
        "editor shell is disabled (--editor-shell none; the reason is in the log)"
    );
    // `--editor-shell nested`: :N の XWM が動くまで :N に触らない (本番の plugin-main と同じ — `plugin_main_loop`)。
    if let Some(s) = &mut shell {
        s.wait_ready(None).map_err(anyhow::Error::msg)?;
        step("editor shell ready");
        // 検査用: 本体窓の xdg-foreign の handle を env で受け、エディタを本体の子にする (本番は `OpenSlotGuiEmbedded` で届く)。
        if let Ok(h) = std::env::var("DAW01_TEST_OWNER_HANDLE") {
            crate::shell_link::set_owner(Some(h));
            step("owner handle set");
        }
    }
    // Linux: プラグインの GUI の fd / タイマーを受け付ける (本番の plugin-main と同じ — `plugin_main_loop`)。
    #[cfg(target_os = "linux")]
    let _run_loop = run_loop::enter();
    #[cfg(target_os = "linux")]
    wsl_quirks::pin_wsl_d3d12();
    let format = PluginFormat::from_file_path(path);
    step(&format!(
        "loading {} as {format:?} (target_id={target_id:?})",
        path.display()
    ));
    let mut modules = module_cache::ModuleCache::default();
    // selftest は activate しない (LV2 の instantiate にだけ効く形式)。
    let audio = LoadAudioFormat { sample_rate: 48_000.0, max_frames: 1024 };
    let mut plugin = load_plugin(&mut modules, format, path, target_id, audio, HostCallbacks::noop())
        .context("load_plugin failed")?;
    anyhow::ensure!(
        plugin.gui_is_embed_supported(),
        "plugin does not support an embedded win32 GUI"
    );
    plugin.gui_create_embedded()?;
    let resizable = plugin
        .gui_sizer()
        .is_some_and(|s| plugin_instance::should_offer_resize_frame(&s.can_resize()));
    let size = plugin
        .gui_get_size()
        .filter(|&(w, h)| w > 0 && h > 0)
        .unwrap_or((800, 600));
    step(&format!(
        "gui created: resizable={resizable} size={}x{}",
        size.0, size.1
    ));

    // selftest は daw_gui 抜きで走るので owner になれる本体窓が無い。
    // owner 無しなら `WS_EX_TOOLWINDOW` も付かない (`OwnerBinding` の doc 参照)。
    let mut editor = editor_window::EditorWindow::create(
        size.0,
        size.1,
        "editor-selftest",
        resizable,
        None,
        editor_window::OwnerBinding::Standalone,
    )
    .map_err(|e| anyhow::anyhow!("create editor window: {e}"))?;
    step(&format!("container hwnd={:#x}", editor.hwnd_u64()));
    let dpi_scale = editor_window::window_dpi_scale(editor.hwnd_u64());
    let _ = plugin.gui_set_scale(dpi_scale);
    // open_gui と同じ順序 (attach の直前に差し込む) を保つ — 再現環境が本番と
    // 違う順序で動くと切り分けの意味が無くなる。
    if let Some(sizer) = plugin.gui_sizer() {
        editor.attach_sizer(sizer);
    }
    plugin.gui_set_parent_hwnd(editor.hwnd_u64())?;
    pump_pending_messages();
    let shown = plugin.gui_show()?;
    let resizable_now = plugin
        .gui_sizer()
        .is_some_and(|s| plugin_instance::should_offer_resize_frame(&s.can_resize()));
    if resizable_now != resizable {
        editor.set_resizable(resizable_now);
    }
    let final_size = plugin
        .gui_get_size()
        .filter(|&(w, h)| w > 0 && h > 0)
        .unwrap_or(size);
    editor.set_client_size(final_size.0, final_size.1);
    editor.show_and_focus();
    step(&format!(
        "attached: show={shown} final={}x{} resizable_after_attach={resizable_now} — pumping {seconds}s",
        final_size.0, final_size.1,
    ));

    // 窓メッセージをひたすら回す。トレースは editor_window の WNDPROC が出す。
    let deadline = Instant::now() + Duration::from_secs(seconds);
    while Instant::now() < deadline {
        pump_pending_messages();
        // 本番の plugin-main の host timer (`os_loop::HostTimers`) の代わり。LV2 の UI の `idle()` 等。
        if plugin.idle_rate() != plugin_instance::IdleRate::None {
            plugin.idle();
        }
        if editor.take_close_request() {
            step("close requested (✕)");
            break;
        }
        if let Some(reason) = shell.as_mut().and_then(|s| s.poll()) {
            anyhow::bail!("editor shell lost: {reason}");
        }
        std::thread::sleep(Duration::from_millis(5));
    }

    step("tearing down");
    plugin.gui_destroy();
    drop(editor);
    drop(plugin);
    if let Some(s) = shell {
        s.shutdown();
    }
    Ok(())
}

/// Headless ARA bring-up self-test (see the `--ara-selftest` dispatch in
/// [`crate::startup::run`]).
pub(crate) fn ara_selftest(path: &std::path::Path, target_id: &str, wav: Option<&str>) -> Result<()> {
    use std::io::Write;
    let step = |msg: &str| {
        let mut out = std::io::stdout();
        let _ = writeln!(out, "ara-selftest: {msg}");
        let _ = out.flush();
    };

    let format = PluginFormat::from_file_path(path);
    step(&format!("loading {} as {format:?} (target_id={target_id:?})", path.display()));
    let mut modules = module_cache::ModuleCache::default();
    // 下の activate (48 kHz / 512) と同じ形式。
    let audio = LoadAudioFormat { sample_rate: 48_000.0, max_frames: 512 };
    let mut plugin = load_plugin(&mut modules, format, path, target_id, audio, HostCallbacks::noop())
        .context("load_plugin failed")?;
    step("loaded ok; calling bind_ara_if_capable");
    let bound = plugin
        .bind_ara_if_capable()
        .context("bind_ara_if_capable failed")?;
    step(&format!("bind_ara_if_capable returned {bound}"));
    if bound {
        let clips: Vec<common::protocol::AraClipSpec> = match wav {
            Some(w) => {
                step(&format!("building clip from {w}"));
                vec![common::protocol::AraClipSpec {
                    source_wav: std::path::PathBuf::from(w),
                    source_id: common::ara_ids::source_id(1),
                    modification_id: common::ara_ids::modification_id(
                        1,
                        &common::model::AudioEvent { id: 1, source_id: 1, ..Default::default() },
                    ),
                    modification_origins: Vec::new(),
                    region_key: common::ara_ids::region_key(1, 1),
                    placement: common::protocol::AraRegionPlacement {
                        start_in_playback_seconds: 0.0,
                        duration_in_playback_seconds: 10.0,
                        start_in_modification_seconds: 0.0,
                        duration_in_modification_seconds: 10.0,
                        time_stretch: false,
                    },
                }]
            }
            None => Vec::new(),
        };
        step(&format!("calling setup_ara with {} clip(s)", clips.len()));
        let starts = crate::ara::session::Starts::default();
        let _ = plugin.setup_ara(crate::ara::AraEdit { clips: &clips, bpm: 120.0, time_sig: (4, 4), archive: None, starts: &starts });
        step("setup_ara returned");

        // Activate AFTER the ARA bind + region setup, mirroring the real
        // engine's install order.
        match plugin.activate(48_000.0, 64, 512) {
            Ok(()) => step("plugin activated"),
            Err(e) => step(&format!("activate failed: {e:#}")),
        }
        let _ = plugin.start_processing();

        // (r.md #5 ARA2) Render repro: a render thread drives the audio
        // half's process() while this thread pumps `notifyModelUpdates`.
        if wav.is_some() {
            // region を作れなかった instance の `process()` は plugin を呼ばない (`set_ara_idle`)。呼んでいない
            // のに「固まらなかった」と出さない。
            if plugin.ara_session().is_some_and(|s| s.has_playback_regions()) {
                ara_render_concurrency_test(plugin.as_ref(), &step);
            } else {
                step("render test SKIPPED: no playback region was created (process() would not call the plug-in)");
            }
        }
    }
    step("dropping plugin (teardown)");
    drop(plugin);
    step("teardown complete");
    Ok(())
}

/// Headless reproduction of the ARA realtime-render concurrency: a render
/// thread drives the **audio half** `process()` (like a worker-pool thread)
/// while the caller's thread pumps `notifyModelUpdates` on the **main half**
/// (like plugin-main). v29 split-half によりこの並行は Rust の aliasing 的
/// にも正当 (旧: 同一オブジェクトへの `&mut` 並存)。
fn ara_render_concurrency_test(plugin: &dyn LoadedPlugin, step: &dyn Fn(&str)) {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    let audio = plugin.audio_half();

    let render_count = Arc::new(AtomicU64::new(0));
    let in_process = Arc::new(AtomicBool::new(false));
    let stop = Arc::new(AtomicBool::new(false));
    // Max abs output sample seen, in micro-units — non-zero means the
    // plug-in actually rendered audio for the region.
    let peak_micros = Arc::new(AtomicU64::new(0));

    let rc = Arc::clone(&render_count);
    let ip = Arc::clone(&in_process);
    let st = Arc::clone(&stop);
    let pk = Arc::clone(&peak_micros);
    let render_half = Arc::clone(&audio);
    let render = std::thread::spawn(move || {
        let sr = 48_000u32;
        let frames = 512u32;
        let silence = vec![0.0f32; frames as usize];
        let input: Vec<&[f32]> = vec![&silence, &silence];
        let mut playhead = 0u64;
        while !st.load(Ordering::Relaxed) {
            let song_pos_beats = playhead as f64 * 120.0 / (60.0 * f64::from(sr));
            let transport = crate::plugin_instance::TransportContext {
                bpm: 120.0,
                sample_rate: sr,
                // Mimic the real engine: the true song position lives in
                // `song_pos_beats` alone, and an arranger-driven row mirrors it
                // into `row.pos_beats` (r.md #87). ARA regions sit on the song
                // timeline, so this harness always drives an arranger row.
                song_pos_beats,
                tsig_num: 4,
                tsig_denom: 4,
                is_playing: true,
                is_looping: false,
                loop_start_beats: 0.0,
                loop_end_beats: 0.0,
                row: common::process_data::RowTransport {
                    pos_beats: song_pos_beats,
                    ..Default::default()
                },
                pin_to_song: false,
            };
            ip.store(true, Ordering::SeqCst);
            // SAFETY: this render thread is the only accessor of the audio
            // half while it runs (main thread only pumps main-half methods).
            let half = unsafe { render_half.get() };
            let _ = half.process(frames, &[], &[], &input, &[], &transport);
            ip.store(false, Ordering::SeqCst);
            // Scan main-output channels for the peak.
            let mut m = 0.0f32;
            for ch in 0..2 {
                if let Some(out) = half.output_buffer(ch) {
                    for &s in out.iter().take(frames as usize) {
                        m = m.max(s.abs());
                    }
                }
            }
            pk.fetch_max((m * 1_000_000.0) as u64, Ordering::Relaxed);
            rc.fetch_add(1, Ordering::SeqCst);
            playhead += u64::from(frames);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    });

    // This thread = plugin-main: pump notify every ~30 ms and watch the
    // render counter. ~500 rounds * 30 ms ≈ 15 s.
    let mut last = 0u64;
    let mut stalled_rounds = 0u32;
    let mut hung = false;
    for round in 0..500u32 {
        plugin.notify_ara_model_updates();
        std::thread::sleep(std::time::Duration::from_millis(30));
        let now = render_count.load(Ordering::SeqCst);
        if now == last {
            stalled_rounds += 1;
            // ~100 rounds * 30 ms ≈ 3 s with no progress = a real stall.
            if stalled_rounds >= 100 {
                step(&format!(
                    "RENDER STALLED: process() count stuck at {now} (in_process={}) after round {round}",
                    in_process.load(Ordering::SeqCst)
                ));
                hung = true;
                break;
            }
        } else {
            stalled_rounds = 0;
            last = now;
        }
        if round % 50 == 0 {
            let reads = crate::ara::host_controllers::AUDIO_READ_SAMPLES_CALLS
                .load(Ordering::Relaxed);
            step(&format!(
                "render progress: {now} process() calls, {reads} analysis sample-reads (round {round})"
            ));
        }
    }
    let reads = crate::ara::host_controllers::AUDIO_READ_SAMPLES_CALLS.load(Ordering::Relaxed);
    let peak = peak_micros.load(Ordering::Relaxed) as f64 / 1_000_000.0;
    if !hung {
        step(&format!(
            "render OK: {} process() calls, {reads} analysis sample-reads, output peak={peak:.4}, no stall",
            render_count.load(Ordering::SeqCst)
        ));
    } else {
        step(&format!("(at stall: {reads} sample-reads, output peak={peak:.4})"));
    }
    stop.store(true, Ordering::SeqCst);
    // If process() is hung the render thread can't observe `stop`.
    if hung {
        step("(render thread left detached — process() is stuck)");
        std::mem::forget(render);
    } else {
        let _ = render.join();
    }
}
