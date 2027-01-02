//! handler::browser_preview — ブラウザの試聴 (`docs/plan_browser.md` §5)。
//!
//! 音声は daw_audio がファイルを自分で読んで鳴らす (`AudioCommand::FilePreview`)。MIDI は、選んでいるトラックの音源へ
//! ノートを送る (MIDI Capture の試聴と同じ口)。欄に描く波形 / ノートは、こちらが別スレッドで読む。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use common::fm4_presets::Category;
use common::model::beats_per_bar;
use common::plugin_preset::{AuditionDone, AuditionError, AuditionRequest, PresetAddr};
use common::protocol::{AudioCommand, PluginCommand, PreviewNote, PreviewSync, ProjectKey};

use crate::app_types::PluginCategory;
use crate::browser_index::FileKind;
use crate::event::AppEvent;
use crate::event_browser::BrowserEvent as Ev;
use crate::plugin_audition::Auditioner;
use crate::sample_facts::{Order, Shape, Tag};
use crate::state::AppData;
use crate::browser_preview::Reel;
use crate::state::browser::{ItemId, MadeSound, Picture, Playback, Preview, PreviewContent, PreviewState};
use crate::state::fm4_preset::{PresetKey, entries};

/// 1 度に送る MIDI の試聴のノートの上限。
const MAX_NOTES: usize = 20_000;

impl AppData {
    /// 選んでいる行を試聴欄に出す。自動で試聴するなら鳴らす。
    pub(crate) fn preview_browser_cursor(&mut self) {
        let b = &self.ui_ephemeral.browser;
        let item = b.cursor_index().and_then(|i| b.rows[i].item());
        match item {
            Some(ItemId::File(path)) if let Some(kind) = FileKind::of(path).filter(|k| *k != FileKind::Project) => {
                self.show_browser_preview(path.clone(), kind, None);
                self.auto_play_browser_preview();
            }
            Some(&ItemId::Fm4(key)) => self.load_browser_sound(key),
            Some(ItemId::PluginPreset { plugin_id, addr }) => self.load_browser_preset(&plugin_id.clone(), &addr.clone()),
            _ => self.clear_browser_preview(),
        }
    }

    /// FM シンセの音色: daw_plugin_host に 1 音鳴らした WAV を作らせて、音声のファイルと同じに試聴する。
    fn load_browser_sound(&mut self, key: PresetKey) {
        let Some(e) = entries(&self.ui_prefs.fm4_presets).into_iter().find(|e| e.key == key) else { return };
        let values: Vec<(u32, f64)> = (0u32..).zip(e.values).map(|(id, v)| (id, f64::from(*v))).collect();
        // ベースは、使う高さで。
        let note = if e.category == Category::Bass { 36 } else { 60 };
        let (name, bits) = (e.name.to_string(), values.iter().map(|(_, v)| v.to_bits()).collect::<Vec<_>>());
        let Some(path) = self.sound_path(u64::from(note), &bits) else { return self.clear_browser_preview() };
        let made = MadeSound { name, of: "FM シンセの音色".into() };
        self.show_browser_preview(path.clone(), FileKind::Audio, Some(made));
        // 頼みは host と一緒に消えることがあるので、選び直すたびに送る。
        if let Some(request) = self.ui_ephemeral.browser.preview.as_ref().filter(|p| p.rendering).map(|p| p.request) {
            self.send_plugin(PluginCommand::RenderFm4 { request, values, key: note, path });
        }
        self.auto_play_browser_preview();
    }

    /// 音源のプリセット: 別のプロセスで読み込んで 1 音鳴らした WAV を、音声のファイルと同じに試聴する。エフェクトは、鳴らす元の音が
    /// 無いので断る。
    fn load_browser_preset(&mut self, plugin_id: &str, addr: &PresetAddr) {
        let Some(e) = self.ipc.plugin_db.as_ref().and_then(|db| db.find_by_id(plugin_id)) else { return self.clear_browser_preview() };
        let (format, plugin, of) = (e.format, e.path.clone(), format!("{} のプリセット", e.name));
        let instrument = PluginCategory::of_entry(e).contains(&PluginCategory::Instrument);
        let listed = self.ui_ephemeral.browser.plugin_presets.iter().find(|l| l.preset.plugin_id == plugin_id && l.preset.addr == *addr);
        let Some(preset) = listed.map(|l| &l.preset) else { return self.clear_browser_preview() };
        // ベースは、使う高さで。
        let is_bass = |told: &String| crate::sample_facts::names::read(told).tags.has(Tag::Bass);
        let key = if preset.folder.iter().chain(&preset.tags).chain([&preset.name]).any(is_bass) { 36 } else { 60 };
        let (made, bpm) = (MadeSound { name: preset.name.clone(), of }, self.browser_song_bpm());
        // 上書き保存したプリセットは、鳴らし直す。
        let file = match addr {
            PresetAddr::Clap { file, .. } => file.as_deref(),
            PresetAddr::Vst3 { file } => Some(file.as_str()),
            PresetAddr::Lv2 { .. } => None,
        };
        let saved = file.and_then(|f| std::fs::metadata(f).ok()).map(|m| (m.modified().ok(), m.len()));
        let Some(path) = self.sound_path(u64::from(key), &(plugin_id, addr, bpm.to_bits(), saved)) else { return self.clear_browser_preview() };
        if self.show_browser_preview(path.clone(), FileKind::Audio, Some(made))
            && let Some(p) = &mut self.ui_ephemeral.browser.preview
        {
            if instrument {
                let (plugin_id, addr) = (plugin_id.to_string(), addr.clone());
                p.to_ask = Some(Box::new(AuditionRequest { request: p.request, format, path: plugin, plugin_id, addr, key, bpm, out: path }));
            } else {
                p.error = Some("エフェクトのプリセットは、入れて聴きます".into());
            }
        }
        self.auto_play_browser_preview();
    }

    /// 鳴らして作った音の置き場所。同じ音なら同じ所で、作ってあればそれを使う。
    fn sound_path(&mut self, seed: u64, sound: &impl std::hash::Hash) -> Option<PathBuf> {
        let b = &mut self.ui_ephemeral.browser;
        if b.sounds_dir.is_none() {
            let made = tempfile::Builder::new().prefix("daw_01-sounds-").tempdir();
            b.sounds_dir = made.inspect_err(|e| tracing::warn!(error = %e, "no place for auditioned sounds")).ok();
        }
        Some(b.sounds_dir.as_ref()?.path().join(format!("{:016x}.wav", Order::shuffled(seed, sound))))
    }

    /// 頼んでいない音を、鳴らして作らせる。
    fn ask_for_browser_preset(&mut self) {
        let b = &mut self.ui_ephemeral.browser;
        let Some(request) = b.preview.as_mut().and_then(|p| p.to_ask.take()) else { return };
        let (proxy, job) = (&self.ipc.event_proxy, &self.ipc.child_job);
        let auditioner = b.auditioner.get_or_insert_with(|| {
            let proxy = proxy.clone();
            Auditioner::start(Arc::clone(job), move |done| proxy.send(AppEvent::Browser(Ev::PresetAuditioned(done))))
        });
        auditioner.ask(*request);
    }

    pub(crate) fn on_preset_auditioned(&mut self, done: AuditionDone) {
        let why = done.error.map(|e| match e {
            AuditionError::Silent => "1 音では鳴らないプリセットです",
            AuditionError::Failed(_) => "プリセットを読み込めませんでした",
            AuditionError::Crashed => "試聴中にプラグインが落ちました",
            AuditionError::Hung => "プラグインが応答しないので、やめました",
        });
        self.on_browser_sound_rendered(done.request, why);
    }

    pub(crate) fn on_fm4_rendered(&mut self, request: u64, error: Option<String>) {
        if let Some(e) = &error {
            tracing::warn!(error = %e, "sound could not be auditioned");
        }
        self.on_browser_sound_rendered(request, error.map(|_| "試聴の音を作れませんでした"));
    }

    fn on_browser_sound_rendered(&mut self, request: u64, error: Option<&str>) {
        let b = &mut self.ui_ephemeral.browser;
        let Some(p) = b.preview.as_mut().filter(|p| p.request == request) else { return };
        if let Some(e) = error {
            (p.error, p.state) = (Some(e.into()), PreviewState::Stopped);
            return;
        }
        p.rendering = false;
        let from = if let PreviewState::Starting { from } = p.state { Some(from) } else { None };
        self.read_browser_preview();
        if let Some(from) = from {
            self.play_browser_preview(from);
        }
    }

    fn clear_browser_preview(&mut self) {
        self.stop_browser_preview();
        self.ui_ephemeral.browser.preview_wanted.store(0, Ordering::Relaxed);
        self.ui_ephemeral.browser.preview = None;
    }

    /// 欄に出す。`made` の `path` がまだ無ければ、これから作る (`on_browser_sound_rendered` で読む)。戻り値 = 新しく出したので、
    /// まだ無い音なら頼む。
    fn show_browser_preview(&mut self, path: PathBuf, kind: FileKind, made: Option<MadeSound>) -> bool {
        self.stop_browser_preview();
        let b = &mut self.ui_ephemeral.browser;
        let rendering = made.is_some() && !path.exists();
        // 同じファイルなら、読んだものを使う。
        let new = b.preview.as_ref().is_none_or(|p| p.path != path || p.error.is_some());
        if new {
            let request = b.next_request();
            b.preview_wanted.store(request, Ordering::Relaxed);
            b.preview = Some(Preview {
                path,
                made,
                rendering,
                to_ask: None,
                kind,
                request,
                content: None,
                picture: None,
                sound: 0,
                state: PreviewState::Stopped,
                error: None,
            });
            if !rendering {
                self.read_browser_preview();
            }
        }
        new && rendering
    }

    fn auto_play_browser_preview(&mut self) {
        if self.ui_prefs.browser.auto_preview {
            self.play_browser_preview(0.0);
        }
    }

    /// 欄に描く中身を、別スレッドで読む。
    fn read_browser_preview(&self) {
        let b = &self.ui_ephemeral.browser;
        let Some(p) = &b.preview else { return };
        let (path, kind, request) = (p.path.clone(), p.kind, p.request);
        let (wanted, proxy) = (Arc::clone(&b.preview_wanted), self.ipc.event_proxy.clone());
        std::thread::spawn(move || {
            let keep_going = || wanted.load(Ordering::Relaxed) == request;
            read_file(&path, kind, request, &keep_going, &|ev| proxy.send(AppEvent::Browser(ev)));
        });
    }

    pub(crate) fn on_browser_preview_loaded(&mut self, request: u64, content: Result<Arc<PreviewContent>, String>) {
        let Some(p) = self.ui_ephemeral.browser.preview.as_mut().filter(|p| p.request == request) else { return };
        match content {
            Ok(content) => p.content = Some(content),
            Err(reason) => p.error = Some(reason),
        }
        // 読めてから鳴らすもの (絵の読めない動画は、ここで止まる)。
        if (p.kind == FileKind::Midi || p.kind == FileKind::Video && p.picture.is_none())
            && let PreviewState::Starting { from } = p.state
        {
            self.play_browser_preview(from);
        }
    }

    pub(crate) fn on_browser_picture_loaded(&mut self, request: u64, picture: Arc<Picture>) {
        let Some(p) = self.ui_ephemeral.browser.preview.as_mut().filter(|p| p.request == request) else { return };
        p.picture = Some(picture);
        // 動画は、音があるか分かってから鳴らす。
        if let PreviewState::Starting { from } = p.state {
            self.play_browser_preview(from);
        }
    }

    pub(crate) fn toggle_browser_preview(&mut self) {
        let Some(p) = &self.ui_ephemeral.browser.preview else { return };
        if p.is_on() {
            self.stop_browser_preview();
        } else {
            self.play_browser_preview(0.0);
        }
    }

    /// 試聴欄のものを `from` 秒から鳴らす。
    pub(crate) fn play_browser_preview(&mut self, from: f64) {
        self.stop_browser_preview();
        let gain = self.ui_prefs.browser.gain();
        let b = &mut self.ui_ephemeral.browser;
        let sound = b.next_request();
        let Some(p) = b.preview.as_mut().filter(|p| p.error.is_none() && p.kind != FileKind::Image) else { return };
        p.sound = sound;
        p.state = PreviewState::Starting { from };
        if p.rendering {
            // 鳴らすのは、できてから (`on_browser_sound_rendered`)。
            self.ask_for_browser_preset();
        } else if p.kind == FileKind::Midi {
            let Some(content) = p.content.clone() else { return };
            self.play_browser_notes(&content, from);
        } else if p.kind == FileKind::Video && p.picture.is_none() {
            // 読めてから (`on_browser_picture_loaded`)。
        } else if p.picture.as_ref().and_then(|v| v.film).is_some_and(|f| !f.has_audio) {
            self.browser_preview_plays(from, Playback::Silent);
        } else {
            let (path, kind) = (p.path.clone(), p.kind);
            let bpm = self.synced_loop_bpm(&path).filter(|_| kind == FileKind::Audio);
            let sync = bpm.map(|bpm| PreviewSync { bpm, song_bpm: self.browser_song_bpm() });
            // 小節の頭から鳴り始めるので、途中からなら素材の中の小節の頭へ寄せる。
            let bar = bpm.filter(|_| self.cur.transport.is_playing).map(|bpm| beats_per_bar(self.cur.song_doc.song().time_sig) * 60.0 / bpm);
            let from = bar.map_or(from, |bar| (from / bar + 1e-6).floor() * bar);
            if let Some(p) = &mut self.ui_ephemeral.browser.preview {
                p.state = PreviewState::Starting { from };
            }
            self.send_audio(AudioCommand::FilePreview { request: sound, path, start_secs: from, gain, sync });
        }
    }

    /// `path` が曲のテンポに合わせるループなら、そのテンポ。倍と半分は、曲にいちばん近いものを取る。
    pub(crate) fn synced_loop_bpm(&self, path: &Path) -> Option<f64> {
        if self.ui_prefs.browser.sync_preview { self.loop_bpm_near_song(path) } else { None }
    }

    /// 曲が回り始めた: 止まっている間に鳴らし始めたループを、小節の頭から鳴らし直す。
    pub(crate) fn realign_browser_preview(&mut self) {
        let state = self.ui_ephemeral.browser.preview.as_ref().map(|p| &p.state);
        if matches!(state, Some(PreviewState::Playing { by: Playback::Audio { repeat: Some(_), .. }, .. })) {
            self.play_browser_preview(0.0);
        }
    }

    pub(crate) fn loop_bpm_near_song(&self, path: &Path) -> Option<f64> {
        let facts = crate::browser_rows::facts_of(&self.browser_places(), path);
        let bpm = f64::from(facts.bpm.filter(|_| facts.shape == Some(Shape::Loop))?);
        let octaves = (self.browser_song_bpm() / bpm).log2().round();
        Some(bpm * octaves.exp2())
    }

    /// 再生位置の曲のテンポ。
    fn browser_song_bpm(&self) -> f64 {
        let beat = self.cur.transport.playhead_beat.unwrap_or(0.0);
        f64::from(common::automation::evaluate_song_tempo(self.cur.song_doc.song(), beat))
    }

    fn browser_preview_plays(&mut self, from: f64, by: Playback) {
        let b = &mut self.ui_ephemeral.browser;
        let Some(p) = &mut b.preview else { return };
        let since = Instant::now();
        p.state = PreviewState::Playing { from, since, by };
        if p.kind == FileKind::Video {
            b.reel = Some(Reel::start(p.path.clone(), from, since));
        }
    }

    fn play_browser_notes(&mut self, content: &PreviewContent, from: f64) {
        let PreviewContent::Notes(content) = content else { return };
        let stopped = |app: &mut Self, why: &str| {
            if let Some(p) = &mut app.ui_ephemeral.browser.preview {
                p.state = PreviewState::Stopped;
            }
            app.ui_ephemeral.status_message = why.into();
        };
        let track = self.cursor_track_id().filter(|id| self.cur.song_doc.song().track_by_id(*id).is_some());
        let Some(track_id) = track else {
            return stopped(self, "MIDI の試聴: 鳴らすトラックを選んでください");
        };
        let secs_per_beat = 60.0 / f64::from(self.cur.song_doc.song().bpm).max(1.0);
        let rate = f64::from(self.ipc.sample_rate.max(1));
        let frames = |secs: f64| (secs * rate).round().max(0.0) as u64;
        let notes: Vec<PreviewNote> = content
            .notes
            .iter()
            .filter(|n| n.start_beat * secs_per_beat >= from - 1e-9)
            .take(MAX_NOTES)
            .filter_map(|n| {
                Some(PreviewNote {
                    offset_frames: frames(n.start_beat * secs_per_beat - from),
                    duration_frames: frames(n.duration_beats * secs_per_beat).max(1),
                    pitch: self.transposed_preview_key(track_id, n.pitch)?,
                    velocity: n.velocity,
                })
            })
            .collect();
        if notes.is_empty() {
            return stopped(self, "MIDI の試聴: ここから先にノートがありません");
        }
        self.stop_midi_capture_preview();
        let project = self.pk();
        self.browser_preview_plays(from, Playback::Midi(project));
        self.send_audio(AudioCommand::PreviewSequence { project, track_id, notes });
    }

    /// 鳴らしていれば (鳴らし始めるところでも) 止める。
    pub(crate) fn stop_browser_preview(&mut self) {
        self.ui_ephemeral.browser.reel = None;
        let Some(p) = &mut self.ui_ephemeral.browser.preview else { return };
        match std::mem::take(&mut p.state) {
            PreviewState::Stopped | PreviewState::Playing { by: Playback::Silent, .. } => {}
            PreviewState::Playing { by: Playback::Midi(project), .. } => {
                self.send_audio(AudioCommand::PreviewSequenceStop { project });
            }
            PreviewState::Starting { .. } | PreviewState::Playing { .. } => self.send_audio(AudioCommand::FilePreviewStop),
        }
    }

    /// `project` の音源で鳴らしている MIDI の試聴を止める (曲の差し替え・タブを閉じるとき)。
    pub(crate) fn stop_browser_notes_of(&mut self, project: ProjectKey) {
        let state = self.ui_ephemeral.browser.preview.as_ref().map(|p| &p.state);
        if matches!(state, Some(PreviewState::Playing { by: Playback::Midi(owner), .. }) if *owner == project) {
            self.stop_browser_preview();
        }
    }

    pub(crate) fn on_file_preview_started(&mut self, sound: u64, rate: f64, repeat: Option<f64>) {
        if let Some(p) = self.ui_ephemeral.browser.preview.as_ref().filter(|p| p.sound == sound)
            && let PreviewState::Starting { from } = p.state
        {
            self.browser_preview_plays(from, Playback::Audio { rate, repeat });
        }
    }

    /// MIDI と音の無い動画の試聴が終わりまで行ったら畳む (音声と違って、終わりを知らせる口が無い)。
    pub(crate) fn browser_preview_housekeeping(&mut self, now: Instant) {
        let Some(p) = &self.ui_ephemeral.browser.preview else { return };
        let PreviewState::Playing { by: Playback::Midi(_) | Playback::Silent, .. } = p.state else { return };
        let secs = p.secs(f64::from(self.cur.song_doc.song().bpm));
        if p.position(now).is_some_and(|at| at > secs) {
            self.stop_browser_preview();
        }
    }

    /// `sound` が終わった。鳴らせなかったのなら `error` に理由が入る。
    pub(crate) fn on_browser_preview_finished(&mut self, sound: u64, error: Option<String>) {
        let b = &mut self.ui_ephemeral.browser;
        if let Some(p) = b.preview.as_mut().filter(|p| p.sound == sound) {
            p.state = PreviewState::Stopped;
            b.reel = None;
            // 欄の方で分かった理由があれば、そちら (日本語)。
            p.error = p.error.take().or(error);
        }
    }

    pub(crate) fn set_browser_preview_volume(&mut self, volume: f32, commit: bool) {
        self.ui_prefs.browser.volume = volume.clamp(0.0, 1.0);
        self.send_audio(AudioCommand::SetFilePreviewGain(self.ui_prefs.browser.gain()));
        if commit {
            self.persist_app_config();
        }
    }
}

/// 別スレッドで: 絵、音とノートの順に読んで渡す。
fn read_file(path: &Path, kind: FileKind, request: u64, keep_going: &dyn Fn() -> bool, send: &dyn Fn(Ev)) {
    match crate::browser_preview::picture(path, kind, keep_going) {
        Some(Ok(picture)) => {
            let silent = picture.film.is_some_and(|f| !f.has_audio);
            send(Ev::PreviewPicture { request, picture: Arc::new(picture) });
            if silent {
                return;
            }
        }
        Some(Err(reason)) => return send(Ev::PreviewLoaded { request, content: Err(reason) }),
        None => {}
    }
    if let Some(content) = crate::browser_preview::load(path, kind, keep_going) {
        send(Ev::PreviewLoaded { request, content: content.map(Arc::new) });
    }
}
