//! handler::shot_editors — ショットに映るプラグインエディタを、カメラ ON と書き出しの間だけ開いておき、書き出しでは
//! その絵を撮る (`docs/plan_daw_screen_mv.md` §5.5 / §5.6)。

use std::collections::{BTreeSet, HashMap};

use common::model::{ChainRef, for_each_native, plugins};
use common::protocol::{DeviceAddr, PluginCommand, ScreenDevices, WavExportKind};

use crate::editor_reel::{self, EditorCapture, EditorReel};
use crate::handler::device_window::editors_reach_main;
use crate::state::AppData;
use crate::state::camera::CameraMode;

impl AppData {
    fn editor_capture(&self) -> Option<&EditorCapture> {
        self.cur.transport.pending_video_export.as_ref()?.capture.as_ref()
    }

    /// いま開いておくエディタ。
    fn wanted_shot_editors(&self) -> BTreeSet<u64> {
        let mut out = self.cur.transport.export_editors.clone();
        out.extend(self.editor_capture().iter().flat_map(|c| &c.devices));
        if self.cur.camera.mode != CameraMode::Off {
            let shots = &self.cur.song_doc.song().camera.shots;
            out.extend(shots.iter().flat_map(|s| &s.look.device_windows).map(|w| w.device_id));
        }
        out
    }

    /// 足りないものを窓を出さずに開き、要らなくなったものを閉じる。フレームごとに呼ぶ。
    pub(crate) fn sync_shot_editors(&mut self) {
        let wanted = self.wanted_shot_editors();
        self.cur.camera.editors.tried.retain(|id| wanted.contains(id));
        let new: Vec<u64> = wanted.difference(&self.cur.camera.editors.tried).copied().collect();
        self.cur.camera.editors.wanted = wanted;
        for id in new {
            self.try_open_shot_editor(id);
        }
        // ショットを当てている間は、手元の画面に出しているかが分からない。
        if self.cur.view_base.is_some() {
            return;
        }
        let editors = &self.cur.camera.editors;
        let done: Vec<u64> = editors.opened.difference(&editors.wanted).copied().collect();
        for id in done {
            // 手元の画面にも出していれば、そのまま残す。
            if self.device_window_open(id) {
                self.cur.camera.editors.opened.remove(&id);
            } else {
                self.close_shot_editor(id);
            }
        }
    }

    fn try_open_shot_editor(&mut self, id: u64) {
        let open = self.cur.pipc.open_plugin_guis.contains_key(&id);
        let ready = if open {
            !self.cur.camera.editors.closing.contains(&id)
        } else {
            self.cur.pipc.loaded_devices.contains_key(&id) && editors_reach_main() && self.can_open_editor(id)
        };
        // 閉じ終わっていない / 読み込み中・トラックが無効・口がまだ繋がっていない。次のフレームでまた見る。
        if !ready {
            return;
        }
        self.cur.camera.editors.tried.insert(id);
        if !open {
            self.open_editor(id, false);
            if self.cur.pipc.open_plugin_guis.contains_key(&id) {
                self.cur.camera.editors.opened.insert(id);
            }
        }
    }

    /// カメラのために開いたエディタを閉じる。
    pub(crate) fn close_shot_editor(&mut self, id: u64) {
        self.cur.camera.editors.opened.remove(&id);
        self.cur.camera.editors.closing.insert(id);
        self.send_plugin(PluginCommand::CloseSlotGui { device: self.dev(id) });
    }

    /// 画面の書き出しに映るエディタを、音声の段で撮り始める (映るものが無ければ `None`)。
    pub(crate) fn begin_editor_capture(&self, range: Option<(f64, f64)>, fps: f32) -> Result<Option<EditorCapture>, String> {
        let song = self.cur.song_doc.song();
        let (start, end) = crate::render_video::resolve_render_window(range, common::timing::song_end_beat(song));
        let tempo = common::tempo_map::TempoMap::from_song(song);
        let (from, to) = (tempo.beat_to_seconds(start), tempo.beat_to_seconds(end));
        if fps <= 0.0 {
            return Ok(None);
        }
        let on = |ids: &mut dyn Iterator<Item = u64>| -> Vec<DeviceAddr> {
            ids.filter(|id| self.can_open_editor(*id)).map(|id| self.dev(id)).collect()
        };
        let shown = on(&mut self.shown_device_windows().map(|w| w.device_id));
        let shots = song.camera.shots.iter().map(|s| (s.id, on(&mut s.look.device_windows.iter().map(|w| w.device_id))));
        let shots: HashMap<u32, Vec<DeviceAddr>> = shots.collect();
        let at = |n: u64| {
            let shot = song.camera.shot_at(tempo.seconds_to_beat(from + n as f64 / f64::from(fps)));
            shot.map_or(&shown, |s| &shots[&s.id]).as_slice()
        };
        let spans = editor_reel::spans(crate::render_video::frame_count(to - from, fps), at);
        if spans.is_empty() {
            return Ok(None);
        }
        let bridge = self.ipc.shm.audio.clone().ok_or("音声エンジンと繋がっていません")?;
        EditorCapture::start(bridge, self.pk(), spans, f64::from(fps)).map(Some)
    }

    /// 書き出しに映るエディタを開く。窓が隠れているとフレームが来ないので、始めるときに呼ぶ。
    pub(crate) fn open_export_editors(&mut self) {
        let Some(devices) = self.editor_capture().map(|c| c.devices.clone()) else { return };
        // カメラ ON の間にユーザーが閉じたものも、書き出しには映す。
        let open = &self.cur.pipc.open_plugin_guis;
        self.cur.camera.editors.tried.retain(|id| open.contains_key(id) || !devices.contains(id));
        self.sync_plugin_editors();
    }

    /// 動画の音声の本番の種類。
    pub(crate) fn main_render_kind(&self) -> WavExportKind {
        let screen = self.cur.transport.pending_video_export.as_ref().is_some_and(|p| p.opts.screen);
        WavExportKind::Video { paced: self.editor_capture().is_some(), screen: screen.then(|| self.screen_devices()) }
    }

    /// 画面の書き出しで、動く図が映りうる device: 浮かぶ画面のものと、インスペクタに出すトラック (ショットごと / ショットの
    /// 無い時刻は手元のもの) の全部。どの行が見えるかは、画面を組むまで決まらない。録れる数には限りがあるので、必ず映る
    /// 浮かぶ画面のものを先に並べる。
    pub(crate) fn screen_devices(&self) -> ScreenDevices {
        let song = self.cur.song_doc.song();
        let floating = song.camera.shots.iter().flat_map(|s| &s.look.device_windows).map(|w| w.device_id);
        let mut ids: Vec<u64> = floating.chain(self.cur.view.look.device_windows.iter().map(|w| w.device_id)).collect();
        let shots = song.camera.shots.iter().filter_map(|s| self.shot_selection(s).selected_track_ids.last().copied());
        let tracks: BTreeSet<u32> = shots.chain(self.cursor_track_id()).collect();
        for devices in tracks.into_iter().filter_map(|id| song.chain_devices(ChainRef::Track(id))) {
            for_each_native(devices, &mut |n| ids.push(n.id));
            ids.extend(plugins(devices).map(|p| p.id));
        }
        let mut out = ScreenDevices::default();
        for id in ids {
            let shown = if self.is_fm4(id) {
                &mut out.fm4
            } else if self.cur.song_doc.native_by_id(id).is_some_and(|n| n.kind().shows_spectrum()) {
                &mut out.spectra
            } else {
                continue;
            };
            if !shown.contains(&id) {
                shown.push(id);
            }
        }
        out
    }

    /// 撮るのに失敗していれば、書き出しごと止める。
    pub(crate) fn abort_failed_capture(&mut self) {
        let failure = self.editor_capture().and_then(EditorCapture::failure).map(str::to_owned);
        if let Some(e) = failure {
            self.abort_audio_export(format!("動画の書き出しに失敗: {e}"));
        }
    }

    /// 撮っている最中に daw_plugin_host が落ちた (絵の続きはもう来ない)。
    pub(crate) fn abort_capture_on_host_loss(&mut self) -> bool {
        self.editor_capture().is_some() && self.abort_audio_export("プラグインのプロセスが落ちたため、書き出しを中止しました".into())
    }

    /// 完了の知らせに足す、映らなかったエディタ。
    pub(crate) fn missing_editors_note(&self, reel: &EditorReel) -> Option<String> {
        let name = |d: &DeviceAddr| self.plugin_node(d.device_id).map(|(p, _)| self.resolve_name(p));
        let names: Vec<String> = reel.missing.iter().filter_map(name).collect();
        (!names.is_empty()).then(|| format!(" (絵が来ず、映っていないエディタ: {})", names.join("、")))
    }
}
