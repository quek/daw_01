//! 映像の見え方の切り替え: Video Preview 窓 (`docs/plan_video.md` P4)、本体の画面への重ね表示と
//! 配置編集モード (`docs/plan_daw_screen_mv.md` P1 / P2)。窓や合成の資源を実際に作る / 捨てるのは runner
//! (`sync_preview_window` / `sync_screen_overlay`)、配置編集の pointer も runner が受ける。ここは旗を倒すだけ。

use crate::app::AppData;
use crate::event_video_view::VideoViewEvent;

impl AppData {
    pub(crate) fn handle_video_view_event(&mut self, ev: VideoViewEvent) {
        match ev {
            VideoViewEvent::TogglePreviewWindow => self.toggle_preview_window(),
            VideoViewEvent::ToggleScreenOverlay => self.toggle_screen_overlay(),
            VideoViewEvent::TogglePlacementEdit => self.toggle_placement_edit(),
            VideoViewEvent::SelectTrack(track_id) => self.press_track(track_id),
            VideoViewEvent::ToggleAspectLock => {
                self.ui_prefs.aspect_locked = !self.ui_prefs.aspect_locked;
                self.persist_app_config();
            }
            VideoViewEvent::ToggleExportSizeView => {
                let on = !self.ui_ephemeral.export_size_view;
                self.ui_ephemeral.export_size_view = on;
                self.ui_ephemeral.status_message =
                    if on { "書き出しサイズで表示: ON" } else { "書き出しサイズで表示: OFF" }.into();
            }
            VideoViewEvent::ToggleScreenFxView => {
                let on = !self.ui_ephemeral.screen_fx_view;
                self.ui_ephemeral.screen_fx_view = on;
                let master = &self.cur.song_doc.song().master_fx_chain;
                let any = common::model::plugins(master).any(|p| {
                    crate::video_fx::shader_def(&p.plugin_id).is_some() && !p.bypassed && !common::model::bypassed_by_parallel(master, p.id)
                });
                self.ui_ephemeral.status_message = match (on, any) {
                    (true, true) => "画面の映像効果: 手元でも表示",
                    (true, false) => "画面の映像効果: 手元でも表示 (マスターに有効な映像効果がありません)",
                    (false, _) => "画面の映像効果: 画面ごとの書き出しだけ",
                }
                .into();
            }
            VideoViewEvent::OpenScreenExport => {
                self.open_export_range_picker_with(crate::app::ExportRangeKind::Mp4, true);
            }
            VideoViewEvent::SetExportScreen(on) => {
                if let Some(p) = self.ui_ephemeral.export_range_picker.as_mut() {
                    p.screen = on;
                }
            }
        }
    }

    /// `Alt+F12`: 配置編集モードに入る / 出る。入るときは重ね表示も ON にする (編集する絵が見えないと困る)。
    fn toggle_placement_edit(&mut self) {
        let on = !self.ui_ephemeral.placement_edit;
        self.ui_ephemeral.placement_edit = on;
        if on && !self.ui_prefs.screen_overlay_visible {
            self.ui_prefs.screen_overlay_visible = true;
            self.persist_app_config();
        }
        self.ui_ephemeral.status_message = if on {
            let key = crate::view::shortcuts::shortcut_hint("daw.toggle_placement_edit").unwrap_or_default();
            format!("配置編集: 絵をクリックで選択、枠とハンドルをドラッグで移動 / 拡大 / 回転 ({key} で終了)")
        } else {
            "配置編集: 終了".into()
        };
    }

    /// `F12`: Video Preview 窓を開閉する。
    fn toggle_preview_window(&mut self) {
        self.ui_prefs.preview_window_visible = !self.ui_prefs.preview_window_visible;
        self.ui_ephemeral.status_message = if self.ui_prefs.preview_window_visible {
            "映像プレビュー: 表示".into()
        } else {
            "映像プレビュー: 非表示".into()
        };
    }

    /// `Shift+F12`: 映像トラックを本体の画面に重ねるかを切り替える (app_config に保存)。
    fn toggle_screen_overlay(&mut self) {
        self.ui_prefs.screen_overlay_visible = !self.ui_prefs.screen_overlay_visible;
        self.ui_ephemeral.status_message = if self.ui_prefs.screen_overlay_visible {
            "映像の重ね表示: 表示".into()
        } else {
            "映像の重ね表示: 非表示".into()
        };
        // 重ね表示を消したら、配置編集も続けられない。
        if !self.ui_prefs.screen_overlay_visible {
            self.ui_ephemeral.placement_edit = false;
        }
        self.persist_app_config();
    }

    /// 画面ごとの書き出しの後段を runner へ渡す (`docs/plan_daw_screen_mv.md` P3)。音声の前段が終わったところ
    /// (`ExportWavComplete`) から呼ぶ。進捗 / 完了は runner が `ExportProgress` / `ExportFinished` で返す。
    pub(crate) fn begin_screen_export(
        &mut self,
        path: std::path::PathBuf,
        audio_wav: Option<std::path::PathBuf>,
        range_beats: Option<(f64, f64)>,
        opts: crate::state::transport::VideoExportOpts,
        reel: Option<crate::editor_reel::EditorReel>,
    ) {
        if self.cur.transport.export_stage.is_some() {
            self.ui_ephemeral.status_message = "動画の書き出しを実行中です".into();
            return;
        }
        self.cur.transport.export_cancel = Some(std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)));
        self.cur.transport.export_stage = Some(crate::app::ExportStage::VideoRender { done: 0, total: 0 });
        self.ui_ephemeral.status_message = format!("画面の書き出しを開始: {}", path.display());
        self.cur.transport.screen_export_request = Some(crate::state::transport::ScreenExportRequest {
            project: self.pk(),
            path,
            audio_wav,
            range_beats,
            opts,
            reel,
        });
    }
}
