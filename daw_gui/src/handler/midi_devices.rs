//! MIDI 機器の出入り / 設定画面の ON・OFF / Launchpad の操作と LED (`docs/plan_midi_devices_launchpad.md`)。
//!
//! - 機器の一覧は hub が送ってくる ([`MidiEvent::Devices`])。開いているコントローラーごとに [`Launchpad`] の
//!   状態を持ち、消えたら捨てる (受け持ち範囲は session-only)。
//! - LED は [`AppData::sync_surfaces`] が「いまの見え方」を組んで、前に送ったものとの差だけ hub へ送る。
//!   runner がイベントの処理後とフレームの後に呼ぶ (再生位置 / 予約 / 再生中の変化は 30Hz の tick で届く)。
//! - 押されたものは [`Launchpad::input`] が [`Action`] にし、ここが既存の口 (`LauncherEvent`、
//!   `AppEvent::PlayToggle` など) で実行する。
//! - Launchpad を押したまま閉じたら (抜いた / OFF にした)、もう離しが届かないので、その場で離す。

use std::sync::Arc;

use common::model::MidiBindInput;

use crate::app_event_sender::AppEventSender;
use crate::event::AppEvent;
use crate::event_launcher::{LauncherEvent, LauncherRow};
use crate::event_midi::MidiEvent;
use crate::midi::hub::MidiHub;
use crate::state::{AppData, HeldPress};
use crate::surface::launchpad::{
    self, Action, CellState, FaderKind, GridCell, GridModel, GridScene, GridTrack, Launchpad, protocol,
};

/// Launchpad の Quantise + パッドで寄せる格子 (拍) = 16 分音符 (User Guide §5.3.5)。
const SURFACE_QUANTIZE_GRID: f64 = 0.25;
/// 再生中、自動化で動くフェーダーを Launchpad へ追わせる間隔。
const LIVE_FADER_INTERVAL: std::time::Duration = std::time::Duration::from_millis(50);

impl AppData {
    /// 実機の MIDI 機器を開くスレッドを起こす (窓のある起動だけが呼ぶ)。
    pub fn start_midi_hub(&mut self, proxy: AppEventSender) {
        match MidiHub::spawn(proxy, self.midi.disabled.clone()) {
            Ok(hub) => self.midi.hub = Some(hub),
            Err(e) => tracing::warn!(error = %e, "failed to start the MIDI hub thread"),
        }
    }

    /// 終了: コントローラーを Standalone へ戻す (終了シーケンスの開始から呼ぶ)。
    pub(crate) fn release_midi_devices(&mut self) {
        if let Some(mut hub) = self.midi.hub.take() {
            hub.shutdown();
        }
    }

    pub(crate) fn handle_midi_event(&mut self, ev: MidiEvent) {
        match ev {
            MidiEvent::Devices(devices) => {
                // 開いているコントローラーだけ状態を持つ (閉じた / 抜いたものは忘れる)。
                let is_open = |lp: &Launchpad| devices.controllers.iter().any(|c| c.open && c.id == lp.id);
                let closed: Vec<Launchpad> = self.midi.launchpads.extract_if(.., |lp| !is_open(lp)).collect();
                for mut lp in closed {
                    self.release_presses(lp.release_all());
                }
                for c in devices.controllers.iter().filter(|c| c.open) {
                    if !self.midi.launchpads.iter().any(|lp| lp.id == c.id) {
                        self.midi.launchpads.push(Launchpad::new(Arc::clone(&c.id)));
                    }
                }
                self.midi.devices = devices;
            }
            MidiEvent::ControllerConnected(id) => {
                if let Some(lp) = self.midi.launchpads.iter_mut().find(|lp| lp.id == id) {
                    lp.sent = None;
                    let held = lp.release_all();
                    self.release_presses(held);
                } else {
                    self.midi.launchpads.push(Launchpad::new(id));
                }
            }
            MidiEvent::ControllerInput { controller, bytes } => self.surface_input(&controller, &bytes),
            MidiEvent::ControlLost { channel, controller } => {
                self.release_midi(channel, MidiBindInput::ControlChange(controller), common::mono_time::now_ns());
            }
            MidiEvent::EndPlayedNote { pitch, chord, at_ns } => {
                self.end_played_note(pitch, chord, at_ns.unwrap_or_else(common::mono_time::now_ns));
            }
            MidiEvent::SetInputEnabled { name, enabled } => {
                let changed =
                    if enabled { self.midi.disabled.inputs.remove(&name) } else { self.midi.disabled.inputs.insert(name) };
                if changed {
                    self.apply_midi_disabled();
                }
            }
            MidiEvent::SetControllerEnabled { id, enabled } => {
                let changed = if enabled {
                    self.midi.disabled.controllers.remove(&id)
                } else {
                    self.midi.disabled.controllers.insert(id)
                };
                if changed {
                    self.apply_midi_disabled();
                }
            }
        }
    }

    fn apply_midi_disabled(&mut self) {
        if let Some(hub) = &self.midi.hub {
            hub.set_disabled(self.midi.disabled.clone());
        }
        self.persist_app_config();
    }

    fn surface_input(&mut self, controller: &str, bytes: &[u8]) {
        let Some(input) = protocol::parse(bytes) else {
            return;
        };
        // 読むのに要るのはトラック / シーンの並びだけなので、最後に LED を揃えたときの見え方を使う (フェーダーを
        // 動かすと CC が毎秒数十通届く。1 通ごとに組み直さない)。LED はどのイベントの後にも揃えているので古くない。
        let model = match &self.midi.model {
            Some(m) => Arc::clone(m),
            None => Arc::new(self.surface_grid_model()),
        };
        let Some(lp) = self.midi.launchpads.iter_mut().find(|lp| &*lp.id == controller) else {
            return;
        };
        let actions = lp.input(input, &model, std::time::Instant::now());
        // 枠 / 修飾 / モードが変わったかもしれないので、次の `sync_surfaces` は必ず揃え直す。
        self.midi.synced_fingerprint = None;
        for action in actions {
            self.run_surface_action(action);
        }
    }

    fn release_presses(&mut self, presses: Vec<HeldPress>) {
        for press in presses {
            self.release(press);
        }
    }

    fn run_surface_action(&mut self, action: Action) {
        match action {
            Action::Launch(event) => self.handle_event(AppEvent::Launcher(event)),
            Action::Release(press) => self.release(press),
            Action::SelectCell { track_id, scene_id } => {
                // パッドは画面の面ではないので、矢印の向きは焦点を置いていた面のまま。
                if let Some(scene_index) = self.cur.song_doc.song().scene_index(scene_id) {
                    self.handle_event(AppEvent::Launcher(LauncherEvent::SelectSlot {
                        row: LauncherRow::Track(track_id),
                        scene_index,
                        modifier: crate::widgets::select_modifier::SelectModifier::Single,
                        pane: self.cur.launcher.focus_pane,
                    }));
                }
            }
            Action::DeleteCell { track_id, scene_id } => {
                if let Some(cell) = self.shown_cell_in_row(LauncherRow::Track(track_id), scene_id) {
                    self.handle_event(AppEvent::Launcher(LauncherEvent::DeleteCells(vec![cell])));
                }
            }
            Action::DuplicateCell { track_id, scene_id } => {
                if let Some(cell) = self.shown_cell_in_row(LauncherRow::Track(track_id), scene_id) {
                    // ランチャーの Ctrl+D と同じ (同じ行の次の空きシーンへ、リンク複製)。
                    self.handle_event(AppEvent::Launcher(LauncherEvent::DuplicateCells { cells: vec![cell], unique: false }));
                }
            }
            Action::QuantizeCell { track_id, scene_id } => {
                if let Some(crate::event_launcher::LauncherCellKey::Track(key)) =
                    self.shown_cell_in_row(LauncherRow::Track(track_id), scene_id)
                {
                    self.quantize_clip_notes(key, SURFACE_QUANTIZE_GRID);
                }
            }
            Action::SelectTrack(track_id) => {
                let order = self.surface_track_ids();
                self.apply_select_tracks(track_id, crate::widgets::select_modifier::SelectModifier::Single, &order);
            }
            Action::ToggleArm(track_id) => self.handle_event(AppEvent::ToggleTrackArmed(track_id)),
            Action::ToggleMute(track_id) => self.handle_event(AppEvent::ToggleTrackMute(track_id)),
            Action::ToggleSolo(track_id) => self.handle_event(AppEvent::ToggleTrackSolo(track_id)),
            Action::Fader { kind, track_id, value } => {
                // フェーダーを動かすと CC は数十通続けて届く。1 通 = 1 undo step にすると履歴が溢れてそれ以前の
                // 編集が捨てられるので、途切れるまでを 1 step に畳む (MIDI Learn の CC と同じ口)。
                self.cur.song_doc.use_stream_scope(crate::state::StreamGesture::MidiCc);
                match kind {
                    FaderKind::Volume => self.set_track_volume(track_id, fader_to_gain(value)),
                    FaderKind::Pan => self.set_track_pan(track_id, fader_to_pan(value)),
                    FaderKind::Send => self.set_first_send_gain(track_id, fader_to_gain(value)),
                }
            }
            Action::Undo => self.handle_event(AppEvent::Undo),
            Action::Redo => self.handle_event(AppEvent::Redo),
            Action::ToggleMetronome => {
                let on = !self.cur.transport.metronome_enabled;
                self.handle_event(AppEvent::SetMetronomeEnabled(on));
            }
            Action::TogglePlay => self.handle_event(AppEvent::PlayToggle),
            Action::RingMoved(ring) => {
                self.midi.ring_reveal_gen = self.midi.ring_reveal_gen.wrapping_add(1);
                self.midi.ring_reveal = ring;
            }
        }
    }

    /// Launchpad の列に並べるトラック = Mixer に見えているストリップの順 (`song.tracks` の順から、折り畳んだ
    /// グループの配下を除く — `mixer_strips::draw` / `is_hidden_under_collapsed_group` と同じ可視集合)。
    /// LED を揃えるたびに呼ぶので、`track_mix` (自動化の値まで解く) は通らない。
    pub(crate) fn surface_track_ids(&self) -> Vec<u32> {
        let song = self.cur.song_doc.song();
        let collapsed = &self.cur.view.look.collapsed_groups;
        if collapsed.is_empty() {
            return song.tracks.iter().map(|t| t.id).collect();
        }
        let parent: std::collections::HashMap<u32, Option<u32>> =
            song.tracks.iter().map(|t| (t.id, t.parent_group_id)).collect();
        let hidden = |id: u32| {
            let mut cursor = parent.get(&id).copied().flatten();
            // 32 hop で打ち切る (cycle 安全、`is_hidden_under_collapsed_group` と同じ)。
            for _ in 0..=32 {
                let Some(pid) = cursor else { return false };
                if collapsed.contains(&pid) {
                    return true;
                }
                cursor = parent.get(&pid).copied().flatten();
            }
            false
        };
        song.tracks.iter().map(|t| t.id).filter(|id| !hidden(*id)).collect()
    }

    /// LED を決めるのに要るものを、いま見えているタブ (`cur`) から組む。
    pub(crate) fn surface_grid_model(&self) -> GridModel {
        let song = self.cur.song_doc.song();
        let disabled = self.disabled_track_ids();
        // フェーダーは画面の Mixer と同じく、再生中は自動化の値を出す (表は 1 回だけ組む)。
        let scope = self.live_param_scope();
        let tracks = self
            .surface_track_ids()
            .into_iter()
            .filter_map(|id| song.track_by_id(id))
            .map(|t| self.surface_track(t, !disabled.contains(&t.id), &scope))
            .collect();
        let scenes = song
            .scenes
            .iter()
            .map(|s| GridScene {
                id: s.id,
                color: led_rgb(crate::view::track_color::to_renderer(crate::view::track_color::effective_scene_color(s))),
            })
            .collect();
        GridModel { project: self.cur.key, tracks, scenes, playing: self.cur.transport.is_playing }
    }

    /// トラック 1 本ぶん (`enabled` = 無効トラックでない — 無効ならセルを灰色にする、ランチャー帯と同じ)。
    fn surface_track(
        &self,
        t: &common::model::Track,
        enabled: bool,
        scope: &crate::handler::view_model::LiveParamScope,
    ) -> GridTrack {
        use crate::view::track_color;
        use common::model::{AutomationTarget, TrackBuiltinParam};
        let param = |p: TrackBuiltinParam, fallback: f32| {
            let owner = crate::view::native_device::ParamOwner::of_track(t);
            self.live_lane_value(scope, owner, &AutomationTarget::TrackBuiltin(p), fallback)
        };
        let send = self.cur.song_doc.song().sends_in_track_order(t).first().map(|s| {
            let gain = param(TrackBuiltinParam::SendGain { send_id: s.id, legacy_send_idx: None }, s.gain);
            gain_to_fader(gain)
        });
        let group = self.cur.song_doc.song().track_is_pure_group(t.id);
        let takes: std::collections::HashMap<_, _> = self.cell_take_views(t.id).into_iter().map(|(at, view)| (at, view.phase)).collect();
        let playing_cell = match group {
            true => self.group_is_playing_cells(t.id),
            false => self.launcher_row_live(t.id, 0, t.launcher, |_| None).playback.playing_clip_id().is_some(),
        };
        GridTrack {
            id: t.id,
            group,
            cells: if group { self.surface_group_cells(t.id) } else { self.surface_cells(t, enabled) },
            color: led_rgb(track_color::to_renderer(track_color::effective_track_color(&self.ui_prefs.track_color_rules, t))),
            armed: t.armed,
            muted: t.muted,
            soloed: t.solo,
            selected: self.cur.selection.selected_track_ids.contains(&t.id),
            launcher_playing: playing_cell || !takes.is_empty(),
            takes,
            records: self.empty_cell_records(t.id),
            volume: gain_to_fader(param(TrackBuiltinParam::Volume, t.volume)),
            pan: pan_to_fader(param(TrackBuiltinParam::Pan, t.pan)),
            send,
        }
    }

    /// トラックのセル (`enabled` = 無効トラックでない)。
    fn surface_cells(&self, t: &common::model::Track, enabled: bool) -> Vec<(u32, GridCell)> {
        use crate::view::track_color;
        // 鳴っているセル / 予約はランチャー帯・Mixer の格子と同じ 1 本で決める (進捗は LED に出さない)。
        let live = self.launcher_row_live(t.id, 0, t.launcher, |_| None);
        let playing = live.playback.playing_clip_id();
        let queued = live.queued.map(|(id, _)| id);
        let track_rgb = track_color::effective_track_color(&self.ui_prefs.track_color_rules, t);
        let cell = |sc: &common::model::SessionClip| {
            let color = track_color::to_renderer(track_color::effective_clip_color(track_rgb, &sc.clip));
            let color = crate::widgets::arrangement::view_build::clip_color_for(color, enabled);
            let state = if queued == Some(sc.clip.id) {
                CellState::Queued
            } else if playing == Some(sc.clip.id) {
                CellState::Playing
            } else {
                CellState::Stopped
            };
            (sc.scene_id, GridCell { clip_id: sc.clip.id, color: led_rgb(color), state })
        };
        t.session_clips.iter().map(cell).collect()
    }

    /// グループのまとめセル: 子のセルのある列に 1 つずつ。色は上から最初の子の色、鳴っている子・待っている子が 1 つでも
    /// あればその状態。
    fn surface_group_cells(&self, group: u32) -> Vec<(u32, GridCell)> {
        let song = self.cur.song_doc.song();
        let mut out: Vec<(u32, GridCell)> = Vec::new();
        for t in song.group_cell_tracks(group) {
            let enabled = song.track_effectively_enabled(t.id);
            for (scene_id, cell) in self.surface_cells(t, enabled) {
                match out.iter_mut().find(|(s, _)| *s == scene_id) {
                    Some((_, c)) => c.state = c.state.max(cell.state),
                    None => out.push((scene_id, cell)),
                }
            }
        }
        out
    }

    /// LED / フェーダーに出るものの指紋 (変わっていなければ揃え直さない)。曲の中身は編集の epoch、走行状態は
    /// 行ごとの状態 / 鳴っているセル / 予約 (進捗は LED に出ないので入れない — 入れると再生中ずっと変わる)。
    fn surface_fingerprint(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.cur.key.0.hash(&mut h);
        self.cur.song_doc.sync_epoch().hash(&mut h);
        (self.cur.transport.is_playing, &self.cur.selection.selected_track_ids).hash(&mut h);
        let mut collapsed: Vec<u32> = self.cur.view.look.collapsed_groups.iter().copied().collect();
        collapsed.sort_unstable();
        collapsed.hash(&mut h);
        // 録音待機 / ミュート / ソロ / 音量などは編集の epoch を通らない口もあるので、値そのものを入れる。
        for t in &self.cur.song_doc.song().tracks {
            (t.id, t.armed, t.muted, t.solo, t.volume.to_bits(), t.pan.to_bits()).hash(&mut h);
            t.sends.iter().for_each(|s| s.gain.to_bits().hash(&mut h));
        }
        // 録れるトラックは、入力のデバイスを替えても変わる。
        self.audio_device.info.as_ref().map(|i| i.active_inputs).hash(&mut h);
        for take in self.cur.recording.cell_takes.iter() {
            (take.clip, take.place, self.view_of_take(take).phase as u8).hash(&mut h);
        }
        for (key, s) in &self.cur.launcher.running {
            (key, s.state, s.playing_clip_id, s.queued_clip_id).hash(&mut h);
        }
        h.finish()
    }

    /// 開いている Launchpad の LED を、いまの見え方へ揃える (変わった LED だけ送る)。hub が無い起動 (script の
    /// 仮想コントローラー) では送らずに `sent` へ残すだけ。
    ///
    /// runner がイベントのたび (再生中は 30Hz の tick が何種類も届く) とフレームのたびに呼ぶので、出るものの指紋
    /// ([`Self::surface_fingerprint`]) が変わっていなければ何もしない。再生中だけは自動化で動くフェーダーを追う
    /// ために [`LIVE_FADER_INTERVAL`] ごとに組み直す。
    pub fn sync_surfaces(&mut self) {
        if self.midi.launchpads.is_empty() {
            return;
        }
        let fingerprint = self.surface_fingerprint();
        let now = std::time::Instant::now();
        let unsent = self.midi.launchpads.iter().any(|lp| lp.sent.is_none());
        let live_due = self.cur.transport.is_playing
            && self.midi.synced_at.is_none_or(|t| now.duration_since(t) >= LIVE_FADER_INTERVAL);
        if self.midi.synced_fingerprint == Some(fingerprint) && !unsent && !live_due {
            return;
        }
        let model = Arc::new(self.surface_grid_model());
        self.midi.model = Some(Arc::clone(&model));
        self.midi.synced_fingerprint = Some(fingerprint);
        self.midi.synced_at = Some(now);
        for lp in &mut self.midi.launchpads {
            lp.ring = lp.ring.clamped(model.tracks.len(), model.scenes.len());
            let next = launchpad::out::frame(&model, lp.ring, lp.held, lp.mode);
            if lp.sent.as_deref() == Some(&next) {
                continue;
            }
            let messages = launchpad::out::diff(lp.sent.as_deref(), &next);
            lp.sent = Some(Box::new(next));
            if let Some(hub) = &self.midi.hub {
                hub.send(Arc::clone(&lp.id), messages);
            }
        }
    }
}

/// 画面の色 (linear) → LED の 0-127 (sRGB の 8bit を半分に)。
fn led_rgb(c: daw_ui_renderer::Color) -> [u8; 3] {
    let [r, g, b, _] = c.to_srgb8();
    [r >> 1, g >> 1, b >> 1]
}

/// Launchpad のフェーダーの 0-127 は、画面の Mixer のフェーダーと同じ目盛りの位置。端の 0 は無音。
#[allow(clippy::cast_possible_truncation)]
fn fader_to_gain(value: u8) -> f32 {
    common::fader::frac_to_amp(f64::from(value) / 127.0) as f32
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn gain_to_fader(gain: f32) -> u8 {
    (common::fader::amp_to_frac(f64::from(gain)) * 127.0).round() as u8
}

/// パン: 0 = 左いっぱい、64 = **ちょうど中央** (パン則は中央で厳密に 1.0 — 63.5 を中央にすると 0 に戻せない)、
/// 127 = 右いっぱい。
fn fader_to_pan(value: u8) -> f32 {
    let v = f32::from(value.min(127));
    if v < 64.0 { (v - 64.0) / 64.0 } else { (v - 64.0) / 63.0 }
}

fn pan_to_fader(pan: f32) -> u8 {
    let p = pan.clamp(-1.0, 1.0);
    let v = if p < 0.0 { 64.0 + p * 64.0 } else { 64.0 + p * 63.0 };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let v = v.round() as u8;
    v
}
