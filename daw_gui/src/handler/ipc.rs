//! handler::ipc — 子プロセス (daw_audio / daw_plugin_host) からの protocol event を
//! 直接 dispatch する。
//!
//! 旧構造では `main.rs` / `script.rs` が `AudioEvent` / `PluginEvent` を
//! `AppEvent::*FromChild` へ 1:1 変換していた (bridge match)。 これを廃し、
//! `AppEvent::Audio(AudioEvent)` / `AppEvent::Plugin(PluginEvent)` へ丸ごと包む
//! direct-wrap に統一した。 protocol variant ごとの「既存処理への接続」はここが
//! 一手に担う (意味は旧 bridge + handle_event arm と同一)。

use crate::app_types::*;
use crate::state::*;
use common::protocol::{AudioCommand, AudioEvent, ChildKind, DeviceAddr, PluginCommand, PluginEvent};
use common::port_config::PluginPorts;

impl AppData {
    /// daw_audio の `AudioEvent` を既存ハンドラへ接続する (旧 `audio_event_to_app`
    /// + 対応 handle_event arm)。
    pub(crate) fn dispatch_audio_event(&mut self, ev: AudioEvent) {
        match ev {
            AudioEvent::Hello { .. } => {}
            // r.md #156: オーディオデバイス (handler::audio_device)。
            AudioEvent::DeviceInfo(info) => self.on_audio_device_info(*info),
            AudioEvent::AudioDevices(list) => self.on_audio_devices_listed(*list),
            AudioEvent::DeviceRestartRequired { reason } => self.on_audio_device_restart_required(reason),
            AudioEvent::ChildDisconnected => {
                self.handle_child_disconnected(ChildKind::Audio);
            }
            AudioEvent::ExportWavComplete { error, cancelled, .. } => {
                // 直前の書き出しの完了とキャンセルが行き違ったら、キャンセルとして畳む。
                let cancelled = cancelled
                    || (std::mem::take(&mut self.cur.transport.export_cancel_requested)
                        && self.cur.transport.pending_video_export.as_ref().is_some_and(|p| p.rendering_lead));
                // この完了が今 track している音声 render のものでなければ無視する
                // (BounceClipFxComplete の stale ガードと対称)。crash / watchdog で
                // 既に abort 済みの後着完了 (= 中止 status を「完了」で上書きしてしまう)
                // や、daw_audio の二重起動ガードが弾いた reject 完了が、走行中 export の
                // overlay / plugin render mode / status を壊すのを防ぐ。正規完了は
                // 標準 WAV / video 前段とも export_stage=AudioRender なので素通りする。
                if !matches!(self.cur.transport.export_stage, Some(ExportStage::AudioRender { .. }))
                    && self.cur.transport.pending_video_export.is_none()
                {
                    tracing::warn!(
                        ?error,
                        cancelled,
                        "ExportWavComplete with no active audio export; ignoring"
                    );
                    return;
                }
                if !cancelled && self.begin_main_export_after_lead(error.as_deref()) {
                    return;
                }
                // Either way, hand the plugins back to realtime mode
                // (we set Offline before triggering the export).
                self.send_plugin(PluginCommand::SetRenderMode(
                    common::protocol::RenderMode::Realtime,
                ));
                // 音声 freewheel フェーズ終了。overlay の AudioRender 状態を
                // 必ずクリアする（標準 WAV はこれで overlay が閉じ、video 後段は
                // この後 `action_export_mp4` が VideoRender を再設定する）。
                // watchdog 用の進捗タイムスタンプも落とす。
                self.cur.transport.export_progress_at = None;
                self.cur.transport.export_stage = None;
                if let Some(pending) = self.cur.transport.pending_video_export.take() {
                    if cancelled {
                        // 前段（音声）でキャンセル → video export 全体を中止し、
                        // 映像 render には進まない。
                        self.remove_export_temp_wav();
                        self.ui_ephemeral.status_message = "動画の書き出しをキャンセルしました".into();
                    } else if let Some(err) = &error {
                        // 音の無い映像を出来上がりにしない (画面ごと撮るなら、表示値とエディタの絵も途切れている)。
                        self.remove_export_temp_wav();
                        self.ui_ephemeral.status_message = format!("動画の書き出しに失敗: {err}");
                    } else {
                        // 音声と同じ拍範囲 + picker で選んだ解像度 / fps で video を render する。
                        self.start_video_stage(pending);
                    }
                } else if cancelled {
                    self.ui_ephemeral.status_message = "WAV 書き出しをキャンセルしました".into();
                } else if let Some(err) = error {
                    self.ui_ephemeral.status_message = format!("WAV 書き出し失敗: {err}");
                } else {
                    self.ui_ephemeral.status_message = format!("WAV 書き出し完了{}", self.unsung_note(|_| true));
                }
            }
            AudioEvent::ExportWavProgress { done, total, .. } => {
                // daw_audio の音声 freewheel 進捗。標準 WAV export / video 前段の
                // どちらでも来る。stage が AudioRender でない (= export 非実行 or
                // 既に映像フェーズ) なら stale とみなして無視する (overlay の
                // 亡霊化を防ぐ)。
                if matches!(self.cur.transport.export_stage, Some(ExportStage::AudioRender { .. })) {
                    self.cur.transport.export_stage = Some(ExportStage::AudioRender { done, total });
                    // watchdog: 進捗が来ている間は生存とみなしてタイマーをリセット。
                    self.cur.transport.export_progress_at = Some(std::time::Instant::now());
                }
                self.abort_failed_capture();
            }
            // r.md #54: 範囲ラウドネス解析。途中経過は数値も曲線も入っているので、
            // レポート窓は走査に合わせて伸びるグラフをそのまま描ける。
            AudioEvent::LoudnessAnalysisProgress { report, .. } => {
                self.on_loudness_progress(report);
            }
            AudioEvent::LoudnessAnalysisComplete { report, error, cancelled, .. } => {
                self.on_loudness_complete(report, error, cancelled);
            }
            AudioEvent::BakeAwaitsPlugins { request, .. } => self.reinit_plugins_for_bake(request),
            AudioEvent::BakeReleasesPlugins { request } => self.release_plugins_from_bake(request),
            AudioEvent::BounceClipFxComplete {
                path,
                source_track,
                source_clip,
                error,
                frames,
                ..
            } => {
                // Glue の焼き込みも同じ offline render / 完了通知を使うので、
                // 先に Glue 側へ照合させる (`docs/plan_glue_bake.md` §4)。
                if self.handle_glue_bake_complete(&path, source_track, error.as_deref(), frames) {
                    return;
                }
                self.handle_bounce_clip_fx_complete(path, source_track, source_clip, error, frames);
            }
            // r.md #156: オーディオ入力の録音を engine が書き終えた (handler::audio_rec)。
            AudioEvent::AudioTakesFinished { result, .. } => self.handle_audio_takes_finished(*result),
            AudioEvent::AudioTakeProgress { progress, .. } => self.handle_audio_take_progress(*progress),
            AudioEvent::CellTakeProgress { progress, .. } => self.on_cell_take_progress(*progress),
            AudioEvent::CellTakeFinished { result, .. } => self.on_cell_take_finished(*result),
            // 起こし直す前の plugin host の物・載せ直す前の物についての知らせは、もう関係ない。
            AudioEvent::PluginUnresponsive { device, token }
                if self.cur.pipc.loaded_devices.get(&device.device_id).is_none_or(|loaded| loaded.token != token) => {}
            AudioEvent::FilePreviewStarted { request, from, rate, repeat } => self.on_file_preview_started(request, from, rate, repeat),
            AudioEvent::FilePreviewEnded { request } => self.on_browser_preview_finished(request, None),
            AudioEvent::FilePreviewFailed { request, reason } => self.on_browser_preview_finished(request, Some(reason)),
            AudioEvent::PluginUnresponsive { device: DeviceAddr { device_id, .. }, .. } => {
                // (v29 §4) dispatch timeout → 該当 device は quarantine 済み (解除は respawn / 再ロード)。
                self.on_plugin_silenced(device_id, PluginProblem::Unresponsive);
            }
            AudioEvent::WorkerPoolStalled => {
                // (v29 §4) pool 全体の stall = plugin_host 応答不能と解釈し、
                // 既存の respawn + state restore 経路に乗せる。
                tracing::error!("worker pool stalled; treating as plugin_host death");
                self.handle_child_disconnected(common::protocol::ChildKind::PluginHost);
            }
        }
    }

    /// daw_plugin_host の `PluginEvent` を既存ハンドラへ接続する (旧
    /// `plugin_event_to_app` + 対応 handle_event arm)。
    pub(crate) fn dispatch_plugin_event(&mut self, ev: PluginEvent) {
        match ev {
            // Hello は `bootstrap::handshake_plugin` が socket から直接読んで消費するので、
            // ここには到達しない (網羅性を満たすための空 arm。 `AudioEvent::Hello` と同じ)。
            PluginEvent::Hello { .. } => {}
            // r.md #36: エディタ窓で plugin-host が先に取った転送対象キー。 winit 経路では
            // `view::runner::Runner::user_event` が **AppData に渡す前に** 横取りして
            // `UiHost::inject_shortcut` に流す (= メインウィンドウで押したのと同じ
            // `take_shortcut` 経路に合流し、 ここに action の arm が増えない)。
            // headless script mode には UiHost が無いので何もしない。
            PluginEvent::EditorKey { .. } => {}
            // r.md #49: プラグインエディタ窓のアクティブ / 非アクティブ。daw_gui からは
            // 見えない (エディタ窓は plugin-host 所有の別プロセス top-level) ので、
            // これが「プラグインを触っている間もアプリはアクティブ」の唯一の根拠。
            PluginEvent::EditorPointer { down } => crate::os_file_drag::set_editor_pointer(down),
            PluginEvent::HostWindowsActive(active) => {
                self.activity.plugin_host_active = active;
                self.sync_app_active_with_audio();
            }
            PluginEvent::ChildDisconnected => self.handle_child_disconnected(ChildKind::PluginHost),
            // `docs/plan_project_tabs.md` §5.1: Panic (`ReinitAllPlugins { project: None, .. }`) の完了は **デバイス全体** の
            // 事実なので `project` が無く、`target_project` の配送に乗らない (いま見えているタブに着弾する)。撃ったタブは
            // ここで master を戻すので、全タブを見る。**待っている書き出し / 解析は始めない** — 待っているのは自分が
            // 頼んだ起こし直しの返事で、歌の合成待ちの間にこれが届くこともある。
            PluginEvent::PluginsReinitDone { project: None, .. } => {
                for key in self.tabs.order.clone() {
                    self.with_project(key, Self::release_panic);
                }
            }
            // やめた描画が頼んだ初期化の返事。
            PluginEvent::PluginsReinitDone { request, .. } if request != self.cur.pipc.reinit_request => {}
            PluginEvent::PluginsReinitDone { .. } => {
                // 待っている間にキャンセルされていたら、始めずに畳む。
                if self.cur.transport.export_cancel_requested && self.cur.transport.pending_export.is_some() {
                    self.abort_audio_export("書き出しをキャンセルしました".into());
                }
                // plugins are now reinitialised to a clean state —
                // fire the stashed offline export. (If nothing is pending, a
                // stray reply; ignore.)
                if let Some((path, range, kind)) = self.cur.transport.pending_export.take() {
                    self.send_audio(AudioCommand::ExportWav {
                        project: self.pk(),
                        path,
                        range,
                        kind,
                    });
                }
                // r.md #54: 同じ reinit ハンドシェイクでラウドネス解析も発火する
                // (書き出しと解析は engine 側で排他なので、両方 pending になる
                // ことはない)。
                self.fire_pending_loudness_analysis();
            }
            PluginEvent::BakeReleased { request } => self.send_audio(AudioCommand::BakePluginsReleased { request }),
            PluginEvent::DevicesReinitDone { request, .. } => {
                self.send_audio(AudioCommand::BakePluginsReady { project: self.pk(), request });
            }
            PluginEvent::VocalSynthReady { device: DeviceAddr { device_id, .. }, request, finished } => {
                self.vocal_synth_ready(device_id, request, finished);
            }
            PluginEvent::SlotPluginLoaded {
                device: DeviceAddr { device_id, .. },
                id,
                name,
                shmem_id,
                token,
                state_load_error,
                aux_output_count,
                aux_input_count,
                ports,
                generation,
            } => {
                self.on_plugin_loaded_from_child(
                    device_id,
                    id,
                    name,
                    shmem_id,
                    token,
                    state_load_error,
                    PluginPorts { aux_output_count, aux_input_count, config: ports },
                    generation,
                );
            }
            PluginEvent::PluginPortsChanged { device: DeviceAddr { device_id, .. }, ports } => {
                self.cur.pipc.ports_due.insert(device_id, ports);
            }
            PluginEvent::SlotPluginLoadFailed {
                device: DeviceAddr { device_id, .. },
                plugin_id,
                reason,
                generation,
            } => {
                self.on_plugin_load_failed_from_child(device_id, plugin_id, reason, generation);
            }
            PluginEvent::SlotPluginLost { device: DeviceAddr { device_id, .. }, reason } => {
                self.on_plugin_silenced(device_id, PluginProblem::Lost(reason));
            }
            PluginEvent::PluginStateNotCarried { device: DeviceAddr { device_id, .. }, reason } => {
                self.on_plugin_state_not_carried(device_id, &reason);
            }
            PluginEvent::AllPluginStates { request, entries, .. } => {
                self.on_all_states_from_child(request, entries);
            }
            PluginEvent::PluginStatesSoFar { request, entries, .. } => self.on_states_so_far(request, entries),
            PluginEvent::PluginHostStuck { device } => self.on_plugin_host_stuck(device),
            PluginEvent::PluginHostBack => self.on_plugin_host_back(),
            PluginEvent::Fm4Rendered { request, error } => self.on_fm4_rendered(request, error),
            PluginEvent::SlotGuiGeometry {
                device: DeviceAddr { device_id, .. },
                geometry,
            } => {
                self.on_gui_geometry(device_id, geometry);
            }
            PluginEvent::SlotGuiResizeRefused { .. } => {
                self.ui_ephemeral.status_message = "このプラグインのエディタは大きさを変えられません (Ctrl を押しながら角をドラッグすると、絵を拡大縮小できます)".into();
            }
            PluginEvent::SlotGuiClosed { device: DeviceAddr { device_id, .. } } => {
                self.on_gui_closed(device_id);
            }
            PluginEvent::SlotPluginShmemReleased { device: DeviceAddr { device_id, .. } } => {
                self.on_plugin_shmem_released_from_child(device_id);
            }
            PluginEvent::SlotPluginUnloaded { device: DeviceAddr { device_id, .. } } => {
                self.on_plugin_unloaded_from_child(device_id);
            }
            PluginEvent::PluginLatencyChanged { device: DeviceAddr { device_id, .. }, samples, from_song } => {
                self.on_plugin_latency_changed(device_id, samples, from_song);
            }
            PluginEvent::PluginTailChanged { device: DeviceAddr { device_id, .. }, tail } => {
                self.set_device_tail(device_id, tail);
            }
            PluginEvent::PluginParamList {
                device: DeviceAddr { device_id, .. },
                params,
            } => {
                self.cur.pipc.plugin_params.insert(device_id, params);
            }
            PluginEvent::PluginParamValues { device: DeviceAddr { device_id, .. }, values } => {
                for (param_id, value) in values {
                    self.cur.pipc.plugin_param_values.insert(DeviceParamKey { device_id, param_id }, value);
                }
                self.cur.pipc.plugin_params.texts_changed(device_id);
                self.forget_plugin_params_panel(device_id);
            }
            PluginEvent::PluginParamTexts { device: DeviceAddr { device_id, .. }, texts } => {
                self.cur.pipc.plugin_params.texts_answered(device_id, texts);
            }
            PluginEvent::PluginParamTextRead { device: DeviceAddr { device_id, .. }, request, value } => {
                self.on_typed_param_read(device_id, request, value);
            }
            PluginEvent::PluginKeyNames { device: DeviceAddr { device_id, .. }, names } => {
                match crate::widgets::piano_roll::KeyNames::from_wire(names) {
                    Some(k) => {
                        self.cur.pipc.plugin_key_names.insert(device_id, std::sync::Arc::new(k));
                    }
                    None => {
                        self.cur.pipc.plugin_key_names.remove(&device_id);
                    }
                }
            }
            PluginEvent::PluginParamTouched {
                device: DeviceAddr { device_id, .. },
                param_id,
                ..
            } => {
                self.cur.pipc.plugins_with_gestures.insert(device_id);
                // 補った gesture が開いていれば本物へ引き継ぐ (期限で本物を閉じない)。
                self.cur.pipc.inferred_plugin_gestures.remove(&DeviceParamKey { device_id, param_id });
                self.plugin_window_gesture_begin(device_id, param_id);
            }
            PluginEvent::PluginParamValueChanged {
                device: DeviceAddr { device_id, .. },
                param_id,
                value,
            } => {
                let key = DeviceParamKey { device_id, param_id };
                self.lv2_window_value_changed(device_id, param_id);
                // 補う gesture は、控えがまだ変わる前の値のうちに始める (オートメーションの録音は、掴んだ時の値と比べて
                // 動いたかを見る)。
                if self.cur.pipc.plugin_param_values.get(&key) != Some(&value)
                    && self.plugin_window_gesture_inferable(key)
                    && crate::os_file_drag::cursor_over_foreign_window()
                {
                    self.infer_plugin_window_gesture(key);
                }
                // Phase 4 Step C-3: plugin GUI knob の最新値を `(device_id, param_id)` cache に保存。
                self.cur.pipc.plugin_param_values.insert(key, value);
                self.forget_plugin_params_panel(device_id);
                self.plugin_window_value_arrived(device_id, param_id);
            }
            PluginEvent::PluginParamGestureEnd { device: DeviceAddr { device_id, .. }, param_id } => {
                self.plugin_window_gesture_end(device_id, param_id);
            }
            PluginEvent::PluginStateChanged { device: DeviceAddr { device_id, .. } } => {
                self.on_plugin_state_changed(device_id);
            }
            PluginEvent::VoicevoxSynthStatus {
                device: DeviceAddr { device_id, .. },
                progress,
            } => {
                self.apply_voicevox_synth_status(device_id, progress);
            }
        }
    }
}
