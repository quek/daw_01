//! handler::browser_preview — ブラウザの試聴 (`docs/plan_browser.md` §5)。
//!
//! 音声は daw_audio がファイルを自分で読んで鳴らす (`AudioCommand::FilePreview`)。MIDI は、選んでいるトラックの音源へ
//! ノートを送る (MIDI Capture の試聴と同じ口)。欄に描く波形 / ノートは、こちらが別スレッドで読む。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use common::protocol::{AudioCommand, PreviewNote, PreviewSync, ProjectKey};

use crate::browser_index::FileKind;
use crate::event::AppEvent;
use crate::event_browser::BrowserEvent as Ev;
use crate::sample_facts::Shape;
use crate::state::AppData;
use crate::browser_preview::Reel;
use crate::state::browser::{ItemId, Picture, Playback, Preview, PreviewContent, PreviewState};

/// 1 度に送る MIDI の試聴のノートの上限。
const MAX_NOTES: usize = 20_000;

impl AppData {
    /// 選んでいる行を試聴欄に出す。自動で試聴するなら鳴らす。
    pub(crate) fn preview_browser_cursor(&mut self) {
        let b = &self.ui_ephemeral.browser;
        let item = b.cursor_index().and_then(|i| b.rows[i].item());
        let Some(ItemId::File(path)) = item else {
            self.clear_browser_preview();
            return;
        };
        let path = path.clone();
        match FileKind::of(&path) {
            Some(kind) if kind != FileKind::Project => self.load_browser_preview(path, kind),
            _ => self.clear_browser_preview(),
        }
    }

    fn clear_browser_preview(&mut self) {
        self.stop_browser_preview();
        self.ui_ephemeral.browser.preview_wanted.store(0, Ordering::Relaxed);
        self.ui_ephemeral.browser.preview = None;
    }

    fn load_browser_preview(&mut self, path: PathBuf, kind: FileKind) {
        self.stop_browser_preview();
        let b = &mut self.ui_ephemeral.browser;
        // 同じファイルなら、読んだものを使う。
        if b.preview.as_ref().is_none_or(|p| p.path != path || p.error.is_some()) {
            let request = b.next_request();
            b.preview_wanted.store(request, Ordering::Relaxed);
            b.preview = Some(Preview { path: path.clone(), kind, request, content: None, picture: None, sound: 0, state: PreviewState::Stopped, error: None });
            let (wanted, proxy) = (Arc::clone(&b.preview_wanted), self.ipc.event_proxy.clone());
            std::thread::spawn(move || {
                let keep_going = || wanted.load(Ordering::Relaxed) == request;
                read_file(&path, kind, request, &keep_going, &|ev| proxy.send(AppEvent::Browser(ev)));
            });
        }
        if self.ui_prefs.browser.auto_preview {
            self.play_browser_preview(0.0);
        }
    }

    pub(crate) fn on_browser_preview_loaded(&mut self, request: u64, content: Result<Arc<PreviewContent>, String>) {
        let Some(p) = self.ui_ephemeral.browser.preview.as_mut().filter(|p| p.request == request) else { return };
        match content {
            Ok(content) => p.content = Some(content),
            Err(reason) => p.error = Some(reason),
        }
        // MIDI は読めてから鳴らす。
        if p.kind == FileKind::Midi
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
        if p.kind == FileKind::Midi {
            let Some(content) = p.content.clone() else { return };
            self.play_browser_notes(&content, from);
        } else if p.kind == FileKind::Video && p.picture.is_none() {
            // 読めてから (`on_browser_picture_loaded`)。
        } else if p.picture.as_ref().and_then(|v| v.film).is_some_and(|f| !f.has_audio) {
            self.browser_preview_plays(from, Playback::Silent);
        } else {
            let (path, kind) = (p.path.clone(), p.kind);
            let sync = self.browser_loop_bpm(&path).filter(|_| kind == FileKind::Audio);
            let sync = sync.map(|bpm| PreviewSync { bpm, song_bpm: self.browser_song_bpm() });
            self.send_audio(AudioCommand::FilePreview { request: sound, path, start_secs: from, gain, sync });
        }
    }

    /// `path` が曲のテンポに合わせるループなら、そのテンポ。倍と半分は、曲にいちばん近いものを取る。
    pub(crate) fn browser_loop_bpm(&self, path: &Path) -> Option<f64> {
        if self.ui_prefs.browser.sync_preview { self.browser_loop_bpm_if_synced(path) } else { None }
    }

    pub(crate) fn browser_loop_bpm_if_synced(&self, path: &Path) -> Option<f64> {
        let facts = crate::browser_rows::facts_of(&self.browser_places(), path);
        let bpm = f64::from(facts.bpm.filter(|_| facts.shape == Some(Shape::Loop))?);
        let octaves = (self.browser_song_bpm() / bpm).log2().round();
        Some(bpm * octaves.exp2())
    }

    /// 再生位置の曲のテンポ。
    fn browser_song_bpm(&self) -> f64 {
        const STEP: f64 = 0.01;
        let beat = self.cur.transport.playhead_beat.unwrap_or(0.0);
        let curve = self.tempo_map_cached().as_ref().map(|map| 60.0 * STEP / map.seconds_between(beat, beat + STEP));
        curve.unwrap_or_else(|| f64::from(self.cur.song_doc.song().bpm)).clamp(1.0, 1_000.0)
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
