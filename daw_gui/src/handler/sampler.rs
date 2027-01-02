//! handler::sampler — Global Sampler / MIDI Capture (`docs/plan_global_sampler.md`)。
//!
//! - リングの世代管理 (create → `OpenSamplerRing` → 旧世代 drop)。長さ / 録音源の
//!   変更と audio 子プロセスの再起動で世代を進める / 送り直す。
//! - 選択範囲の切り出し: リング → 32-bit float WAV (scratch) → `import_one`
//!   (samples/ へ hash 付き複製) → [`AppData::place_imported_audio`] (ファイル取り込みと
//!   同じ配置経路)。
//! - MIDI Capture の捕捉 / 切り出し ([`crate::state::midi_capture::build_clip_notes`]) /
//!   試聴 (`PreviewSequence`)。

use std::sync::Arc;

use common::protocol::{AudioCommand, PreviewNote, SamplerSource};
use common::sampler_ring::{SamplerRingHandle, sampler_shmem_id};

use crate::app_types::*;
use crate::event_sampler::SamplerEvent;
use crate::state::midi_capture::{CaptureWindow, build_clip_notes};
use crate::state::sampler::{Overview, SamplerTick, wall_clock_ns};
use crate::state::*;

impl AppData {
    /// [`AppEvent::Sampler`](crate::app::AppEvent::Sampler) の入口。
    pub fn handle_sampler_event(&mut self, ev: SamplerEvent) {
        use SamplerEvent as E;
        match ev {
            // エディタの段の Sampler / MIDI Capture のタブを開閉する (`AppData::toggle_editor_tab`)。
            E::TogglePanel => self.toggle_editor_tab(common::model::EditorTab::Sampler),
            E::ToggleMidiCapturePanel => self.toggle_editor_tab(common::model::EditorTab::MidiCapture),
            E::Tick(tick) => self.on_sampler_tick(tick),
            E::SetSource(source) => self.set_sampler_source(source),
            E::SetSeconds { seconds, commit } => self.set_sampler_seconds(seconds, commit),
            E::TogglePaused => self.toggle_sampler_paused(),
            E::SetSelection(sel) => self.set_sampler_selection(sel),
            E::ShiftSweep(delta) => {
                if delta.is_finite() {
                    self.sampler.sweep_shift = (self.sampler.sweep_shift + delta).rem_euclid(1.0);
                }
            }
            E::TogglePreview => self.toggle_sampler_preview(),
            E::Drop { start_frame, end_frame, target, target_beat } => {
                self.sampler_drop(start_frame, end_frame, target, target_beat);
            }
            E::MidiCaptured { at_ns, channel, pitch, velocity } => {
                self.on_midi_captured(at_ns, channel, pitch, velocity);
            }
            E::SetMidiSelection(sel) => self.set_midi_capture_selection(sel),
            E::ShiftMidiSweep(delta) => {
                if delta.is_finite() {
                    self.midi_capture.sweep_shift = (self.midi_capture.sweep_shift + delta).rem_euclid(1.0);
                }
            }
            E::ToggleMidiPaused => self.toggle_midi_capture_paused(),
            E::ToggleMidiPreview => self.toggle_midi_capture_preview(),
            E::MidiDrop { start_ns, end_ns, target, target_beat } => {
                self.midi_capture_drop(start_ns, end_ns, target, target_beat);
            }
        }
    }

    /// 溜める長さ (秒)。SSoT は `app_config.json` (`UiPrefs::sampler_seconds`)。
    pub(crate) fn sampler_seconds(&self) -> u32 {
        self.ui_prefs.sampler_seconds.clamp(1, common::sampler_ring::MAX_SECONDS)
    }

    /// 新しい世代のリングを create して audio へ open させる。旧世代は
    /// GUI 側の Arc を落とす (audio 側は bundle の recycle で drop) — 名前が
    /// 違うので解放の順序は問わない (`project_shmem_name_reuse_race`)。
    ///
    /// 子プロセスが居ない経路 (test / script) では何もしない。
    pub(crate) fn reopen_sampler_ring(&mut self) {
        if self.ipc.supervisor.is_none() {
            return;
        }
        let generation = self.sampler.generation().wrapping_add(1).max(1);
        let shmem_id = sampler_shmem_id(std::process::id(), generation);
        let ring = match SamplerRingHandle::create(&shmem_id, self.sampler_seconds(), self.ipc.sample_rate) {
            Ok(r) => Arc::new(r),
            Err(e) => {
                tracing::warn!(error = ?e, %shmem_id, "failed to create sampler ring");
                self.ui_ephemeral.status_message = format!("Sampler: リングを確保できません ({e})");
                return;
            }
        };
        ring.set_paused(self.sampler.paused);
        self.sampler.overview = Overview::with_capacity_frames(ring.capacity());
        self.sampler.write_frames = 0;
        self.sampler.segments.clear();
        self.sampler.selection = None;
        self.stop_sampler_preview();
        self.sampler.install(generation, ring);
        self.send_open_sampler_ring();
    }

    /// 現世代の `OpenSamplerRing` を送る (初回 / 再確保 / audio 再起動後の再送)。
    pub(crate) fn send_open_sampler_ring(&self) {
        let generation = self.sampler.generation();
        if generation == 0 {
            return;
        }
        self.send_audio(AudioCommand::OpenSamplerRing {
            shmem_id: sampler_shmem_id(std::process::id(), generation),
            source: self.sampler.source,
        });
    }

    /// audio 子プロセスの再起動後: レートが同じなら現世代を open し直し、変わって
    /// いれば (リングの時間軸が狂うので) 新世代で作り直す。
    pub(crate) fn resume_sampler_ring_after_respawn(&mut self) {
        let same_rate = self
            .sampler
            .ring()
            .is_some_and(|r| r.sample_rate() == self.ipc.sample_rate);
        if same_rate {
            self.send_open_sampler_ring();
        } else {
            self.reopen_sampler_ring();
        }
    }

    pub(crate) fn set_sampler_source(&mut self, source: SamplerSource) {
        if self.sampler.source == source {
            return;
        }
        self.sampler.source = source;
        // 別の音になるので中身は捨てる (Q3)。
        self.reopen_sampler_ring();
    }

    /// 「長さ (秒)」。確定 (`commit`) まで prefs に触らない — ドラッグ中の一時値で
    /// `on_tick` の prune が走ると、通り過ぎた小さい値で捕捉済みノートが消える。
    /// ドラッグ中の表示は widget が自分で持つ。
    pub(crate) fn set_sampler_seconds(&mut self, seconds: u32, commit: bool) {
        if !commit {
            return;
        }
        let next = seconds.clamp(1, common::sampler_ring::MAX_SECONDS);
        if next == self.ui_prefs.sampler_seconds {
            return;
        }
        self.ui_prefs.sampler_seconds = next;
        self.persist_app_config();
        self.midi_capture.prune(wall_clock_ns(), next);
        if self.sampler.ring().is_some_and(|r| r.capacity() as u64 != u64::from(next) * u64::from(r.sample_rate())) {
            self.reopen_sampler_ring();
        }
    }

    pub(crate) fn toggle_sampler_paused(&mut self) {
        self.sampler.paused = !self.sampler.paused;
        if let Some(r) = self.sampler.ring() {
            r.set_paused(self.sampler.paused);
        }
    }

    pub(crate) fn set_sampler_selection(&mut self, sel: Option<(u64, u64)>) {
        self.sampler.selection = sel.filter(|(s, e)| e > s);
        if self.sampler.selection.is_none() {
            self.stop_sampler_preview();
        }
    }

    pub(crate) fn toggle_sampler_preview(&mut self) {
        if self.sampler.preview_until.is_some() {
            self.stop_sampler_preview();
            return;
        }
        let Some((start, end)) = self.sampler.selection else { return };
        let secs = (end - start) as f64 / f64::from(self.sampler.sample_rate().max(1));
        self.sampler.preview_until =
            Some(std::time::Instant::now() + std::time::Duration::from_secs_f64(secs));
        self.send_audio(AudioCommand::SamplerPreview { start_frame: start, end_frame: end });
    }

    pub(crate) fn stop_sampler_preview(&mut self) {
        if self.sampler.preview_until.take().is_some() {
            self.send_audio(AudioCommand::SamplerPreviewStop);
        }
    }

    pub(crate) fn on_sampler_tick(&mut self, tick: SamplerTick) {
        if tick.generation != self.sampler.generation() {
            return;
        }
        self.sampler.overview.apply(tick.first_bucket, &tick.buckets);
        self.sampler.write_frames = tick.write_frames;
        if let Some(segs) = tick.segments {
            self.sampler.segments = segs;
        }
        self.sampler.prune_selection();
    }

    /// `on_tick` から: 試聴 (ブラウザのものも) の期限切れ (engine 側も止める) と MIDI Capture の古いノートの回収。
    pub(crate) fn sampler_housekeeping(&mut self) {
        let now = std::time::Instant::now();
        if self.sampler.preview_until.is_some_and(|t| t <= now) {
            self.stop_sampler_preview();
        }
        if self.midi_capture.preview.is_some_and(|(_, until)| until <= now) {
            self.stop_midi_capture_preview();
        }
        self.browser_preview_housekeeping(now);
        let seconds = self.sampler_seconds();
        self.midi_capture.prune(wall_clock_ns(), seconds);
    }

    /// 選択範囲をリングから読み、`samples/` (未保存なら import cache) へ WAV を
    /// **1 回だけ**書いて、ファイル取り込みと同じ配置経路で clip にする
    /// (temp → decode → hash → copy の往復はしない)。
    pub(crate) fn sampler_drop(
        &mut self,
        start_frame: u64,
        end_frame: u64,
        target: ImportTrackTarget,
        target_beat: Option<f64>,
    ) {
        let Some(ring) = self.sampler.ring() else { return };
        let mut frames: Vec<[f32; 2]> = Vec::new();
        if let Err(e) = ring.read_range(start_frame, end_frame, &mut frames) {
            self.ui_ephemeral.status_message = format!("Sampler: {e}");
            return;
        }
        let name = format!(
            "Sampler_{}_{}",
            source_label_short(self, self.sampler.source),
            chrono_stamp()
        );
        let Some(dest) = self.media_dest(crate::media_dest::MediaPool::Samples, "Sampler") else {
            return;
        };
        let imported = match materialize_capture(&name, &frames, ring.sample_rate(), &dest) {
            Ok(i) => i,
            Err(e) => {
                self.ui_ephemeral.status_message = format!("Sampler: WAV を書けません ({e})");
                return;
            }
        };
        let mut placement = self.begin_placement(target, target_beat);
        if self.place_imported_audio(&mut placement, imported) {
            self.ui_ephemeral.status_message = format!("Sampler: {name} を配置しました");
        }
    }

    // ---- MIDI Capture -----------------------------------------------------

    pub(crate) fn on_midi_captured(&mut self, at_ns: u64, channel: u8, pitch: u8, velocity: Option<u8>) {
        let beat = self.beat_at_wall_ns(at_ns);
        match velocity {
            Some(v) => self.midi_capture.note_on(at_ns, channel, pitch, v, beat),
            None => self.midi_capture.note_off(at_ns, channel, pitch, beat),
        }
    }

    /// wall-clock `at_ns` に曲がどの拍を再生していたか。停止中は `None`。
    ///
    /// 第一候補は engine の走行セグメント (wall-clock ↔ 拍がサンプル精度で対応する
    /// SSoT)。まだ届いていない (再生開始直後の ≤33ms) / リング無しのときだけ
    /// 30Hz tick の `transport.playhead_beat` へ落とす。
    fn beat_at_wall_ns(&self, at_ns: u64) -> Option<f64> {
        // 「再生中か」の所有者は engine で GUI はその観測 (`is_playing`)。停止していれば
        // セグメントが古い「再生中」を指していても外挿しない。
        if !self.cur.transport.is_playing {
            return None;
        }
        crate::state::sampler::beat_at_wall_ns(
            &self.sampler.segments,
            at_ns,
            self.sampler.sample_rate(),
        )
        .or(self.cur.transport.playhead_beat)
    }

    pub(crate) fn set_midi_capture_selection(&mut self, sel: Option<(u64, u64)>) {
        self.midi_capture.selection = sel.filter(|(s, e)| e > s);
        if self.midi_capture.selection.is_none() {
            self.stop_midi_capture_preview();
        }
    }

    pub(crate) fn toggle_midi_capture_paused(&mut self) {
        self.midi_capture.paused = !self.midi_capture.paused;
    }

    /// 選択ノートを cursor track のインストで鳴らす (buffer 精度、engine 側)。
    pub(crate) fn toggle_midi_capture_preview(&mut self) {
        if self.midi_capture.preview.is_some() {
            self.stop_midi_capture_preview();
            return;
        }
        let Some((start_ns, end_ns)) = self.midi_capture.selection else { return };
        // 試聴の口は曲に 1 つ。
        self.stop_browser_preview();
        let Some(track_id) = self.cursor_track_id() else {
            self.ui_ephemeral.status_message = "MIDI Capture: 試聴するトラックを選んでください".into();
            return;
        };
        let now = wall_clock_ns();
        let sr = f64::from(self.ipc.sample_rate.max(1));
        let ns_to_frames = |ns: u64| (ns as f64 * sr / 1e9).round() as u64;
        // r.md #130: 試聴は移調込みの鍵盤 (範囲外は鳴らさない)。engine は送った鍵盤で on / off を組むので、ここで
        // 鍵盤に直して送る。r.md #159: コードへは寄せない — 置く位置も置くトラックもまだ決まっていない (置いたときに
        // 置く位置のコードへ寄る、`midi_capture_drop`)。
        let mut notes: Vec<PreviewNote> = self
            .midi_capture
            .notes_in(start_ns, end_ns, now)
            .filter_map(|n| {
                let on = n.on_ns.max(start_ns) - start_ns;
                let off = n.end_ns(now).min(end_ns).max(n.on_ns.max(start_ns)) - start_ns;
                Some(PreviewNote {
                    offset_frames: ns_to_frames(on),
                    duration_frames: ns_to_frames(off - on).max(1),
                    pitch: self.transposed_preview_key(track_id, n.pitch)?,
                    velocity: n.velocity,
                })
            })
            .collect();
        if notes.is_empty() {
            return;
        }
        notes.sort_by_key(|n| n.offset_frames);
        let secs = (end_ns - start_ns) as f64 / 1e9;
        self.midi_capture.preview =
            Some((self.pk(), std::time::Instant::now() + std::time::Duration::from_secs_f64(secs)));
        self.send_audio(AudioCommand::PreviewSequence { project: self.pk(), track_id, notes });
    }

    pub(crate) fn stop_midi_capture_preview(&mut self) {
        if let Some((project, _)) = self.midi_capture.preview.take() {
            self.send_audio(AudioCommand::PreviewSequenceStop { project });
        }
    }

    /// `project` の音源で鳴らしている試聴 (MIDI Capture / ブラウザの MIDI) を止める (曲の差し替え・タブを閉じるとき)。
    pub(crate) fn stop_note_previews_of(&mut self, project: common::protocol::ProjectKey) {
        if self.midi_capture.preview.is_some_and(|(owner, _)| owner == project) {
            self.stop_midi_capture_preview();
        }
        self.stop_browser_notes_of(project);
    }

    /// 選択範囲を MIDI clip にしてアレンジ / セルへ置く。
    pub(crate) fn midi_capture_drop(
        &mut self,
        start_ns: u64,
        end_ns: u64,
        target: ImportTrackTarget,
        target_beat: Option<f64>,
    ) {
        let song = self.cur.song_doc.song();
        let win = CaptureWindow {
            start_ns,
            end_ns,
            bpm: f64::from(song.bpm),
            beats_per_bar: common::model::beats_per_bar(song.time_sig),
            now_ns: wall_clock_ns(),
        };
        let Some((mut notes, length_beats)) = build_clip_notes(&self.midi_capture, win) else {
            self.ui_ephemeral.status_message = "MIDI Capture: 選択範囲にノートがありません".into();
            return;
        };
        let dest = self.open_import_track(target);
        let start_beat = self.import_start_beat(target, target_beat);
        let cell_index = crate::handler::media::import_cell_index(target, 0);
        // r.md #159 Q2: 最寄りのコード音 / スケールで追従するトラックのアレンジへ置くなら、置く位置のコードへ寄せた音を
        // 書く (書いたノートに記録は無いので、再生は書いた音のまま)。セル / 新しいトラックは弾いた音のまま。
        if let Some(track_id) = dest.filter(|_| cell_index.is_none()) {
            for n in &mut notes {
                n.pitch = self.live_input_key_at(track_id, n.pitch, start_beat + n.start_beat);
            }
        }
        let name = format!("Capture_{}", chrono_stamp());
        let n_notes = notes.len();
        let applied = self.edit_song(|song| {
            let content_id = song.alloc_content(
                common::model::ClipContent::Midi(common::model::MidiContent {
                    next_note_id: n_notes as u32 + 1,
                    notes,
                    ..Default::default()
                }),
                name.clone(),
            );
            let dest = dest.unwrap_or_else(|| {
                crate::handler::media::new_import_track(song, target.new_track_slot(), name.clone())
            });
            let clip = common::model::Clip { start_beat, length_beats, content_id, ..Default::default() };
            crate::handler::media::place_imported_clip(song, dest, cell_index, clip);
            if cell_index.is_none() {
                song.length_beats = song.length_beats.max(start_beat + length_beats);
            }
        });
        if applied.is_some() {
            self.resize_track_peak_display();
            self.ui_ephemeral.status_message =
                format!("MIDI Capture: {n_notes} ノートを配置しました");
        }
    }
}

/// 録音源の短い表示名 (ファイル名に入る)。トラック名は**録音源のタブ** (`project`) の Song から引く —
/// 録音源は別タブのトラックも選べる (`view/sampler_tab.rs`) ので、今のタブの Song で引くと
/// 同じ id を持つ無関係なトラックの名前 (無ければ「削除済み」) になる。
fn source_label_short(app: &AppData, source: SamplerSource) -> String {
    match source {
        SamplerSource::Master => "Master".to_string(),
        SamplerSource::Track { project, tap } => {
            let name = match (tap.source_track(), app.tab(project)) {
                (Some(id), Some(ps)) => ps.song_doc.song().track_display_name(id),
                // タブを閉じると録音源は Master へ戻る (`handler/tabs.rs`) ので、ここは chain 由来の tap だけ。
                _ => std::borrow::Cow::Borrowed("Track"),
            };
            let safe: String = name
                .chars()
                .map(|c| if c.is_alphanumeric() { c } else { '_' })
                .take(24)
                .collect();
            format!("{safe}_{}", tap_point_label(tap.tap_point))
        }
    }
}

pub(crate) fn tap_point_label(tp: common::model::TapPoint) -> &'static str {
    match tp {
        common::model::TapPoint::PreFx => "Pre-FX",
        common::model::TapPoint::PostFx => "Post-FX",
        common::model::TapPoint::PostFader => "Post-Fader",
    }
}

/// `HH-MM-SS` (ローカル時刻)。ファイル名に使うのでコロンは使わない。
fn chrono_stamp() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let local = secs as i64 + local_utc_offset_secs();
    let day = local.rem_euclid(86_400);
    format!("{:02}-{:02}-{:02}", day / 3600, (day % 3600) / 60, day % 60)
}

/// ローカル時刻の UTC からのずれ (秒): `localtime_r` の `tm_gmtoff` (UTC からの秒。TZ / /etc/localtime の夏時間込み)。
#[allow(clippy::useless_conversion, reason = "tm_gmtoff (c_long) は 64 bit では i64 だが、32 bit では i32")]
fn local_utc_offset_secs() -> i64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| libc::time_t::try_from(d.as_secs()).unwrap_or(0));
    // SAFETY: 有効な入力と出力先を渡すだけ (`localtime_r` は再入可能)。
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&raw const now, &raw mut tm).is_null() {
            return 0;
        }
        i64::from(tm.tm_gmtoff)
    }
}

/// 切り出した PCM を 32-bit float / stereo WAV として **1 回で** 置き場へ書き、
/// 取り込み済み ([`crate::import_audio::ImportedAudio`]) として返す。
///
/// ファイル名 / 置き場 / `AudioSourcePath` の規約は `import_audio::import_one` と同じ
/// (`<stem>_<sha256 先頭 8 桁>.wav`、保存済みなら `samples/` = `ProjectRelative`、
/// 未保存なら import cache = `Absolute` で save 時に移動、[`crate::media_dest`])。decode し直さないので
/// バッファはメモリ上の PCM から直接組む。
pub(crate) fn materialize_capture(
    stem: &str,
    frames: &[[f32; 2]],
    sample_rate: u32,
    dest: &crate::media_dest::MediaDest,
) -> anyhow::Result<crate::import_audio::ImportedAudio> {
    use sha2::{Digest, Sha256};
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: sample_rate.max(1),
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut bytes: Vec<u8> = Vec::with_capacity(44 + frames.len() * 8);
    {
        let mut w = hound::WavWriter::new(std::io::Cursor::new(&mut bytes), spec)?;
        for f in frames {
            w.write_sample(f[0])?;
            w.write_sample(f[1])?;
        }
        w.finalize()?;
    }
    let digest = Sha256::digest(&bytes);
    let hash8 = crate::import_audio::hash8_hex(&digest);
    let filename = format!("{stem}_{hash8}.wav");
    let dir = dest.dir();
    std::fs::create_dir_all(&dir)?;
    let dst = dir.join(&filename);
    // 名前が内容 hash なので、既にあれば同じ WAV。書きかけを最終名に出さない。
    common::atomic_file::write_new(&dst, &bytes)?;
    let n = frames.len() as u64;
    let buffer = crate::audio_source_cache::AudioSourceBuffer {
        origin: dst,
        sample_rate: sample_rate.max(1),
        channels: 2,
        frames: n,
        samples: vec![
            frames.iter().map(|f| f[0]).collect(),
            frames.iter().map(|f| f[1]).collect(),
        ],
        lod: daw_ui_core::WaveformLod::default(),
    };
    Ok(crate::import_audio::ImportedAudio {
        buffer: Arc::new(buffer),
        source: common::model::AudioSource {
            path: dest.audio_path(&filename),
            sample_rate: sample_rate.max(1),
            channels: 2,
            frames: n,
            original_bpm: None,
            root_key: None,
        },
        display_name: stem.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::protocol::ProjectKey;

    /// 試聴中のアプリ (cursor track で 60 秒ぶんを鳴らしている) と、audio へ送った停止の宛先を引く受け口。
    fn auditioning() -> (AppData, tokio::sync::mpsc::UnboundedReceiver<AudioCommand>) {
        let mut app = crate::test_support::headless_app();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        app.ipc.audio_tx = Some(tx);
        let t1 = app.cur.song_doc.song().tracks[0].id;
        app.select_track(t1);
        let start = wall_clock_ns() - 60_000_000_000;
        app.midi_capture.note_on(start, 0, 60, 100, None);
        app.set_midi_capture_selection(Some((start, start + 60_000_000_000)));
        app.toggle_midi_capture_preview();
        assert!(app.midi_capture.preview.is_some());
        (app, rx)
    }

    fn stopped(rx: &mut tokio::sync::mpsc::UnboundedReceiver<AudioCommand>) -> Vec<ProjectKey> {
        std::iter::from_fn(|| rx.try_recv().ok())
            .filter_map(|c| match c {
                AudioCommand::PreviewSequenceStop { project } => Some(project),
                _ => None,
            })
            .collect()
    }

    /// タブを替えただけでは鳴り続け、止めるボタンは始めたタブに効く。始めたタブを閉じればボタンも消える。
    #[test]
    fn 試聴の停止は始めたタブに効く() {
        let (mut app, mut rx) = auditioning();
        let first = app.pk();
        app.new_tab().expect("2 つ目のタブ");
        assert!(stopped(&mut rx).is_empty());
        app.toggle_midi_capture_preview();
        assert_eq!(stopped(&mut rx), [first]);

        let (mut app, mut rx) = auditioning();
        let first = app.pk();
        app.new_tab().expect("2 つ目のタブ");
        app.close_tab_now(first);
        assert_eq!(stopped(&mut rx), [first]);
        assert!(app.midi_capture.preview.is_none());
    }

    /// パニックは試聴も止める (マスターが戻った後に続きが鳴らない)。
    #[test]
    fn パニックで試聴も止まる() {
        let (mut app, mut rx) = auditioning();
        app.panic();
        assert_eq!(stopped(&mut rx), [app.pk()]);
        assert!(app.midi_capture.preview.is_none());

        app.set_sampler_selection(Some((0, 48_000 * 60)));
        app.toggle_sampler_preview();
        app.panic();
        assert!(std::iter::from_fn(|| rx.try_recv().ok()).any(|c| matches!(c, AudioCommand::SamplerPreviewStop)));
        assert!(app.sampler.preview_until.is_none());
    }

    /// 同じタブの曲が替わったら止める (残りのノートが、新しい曲の同じ番号のトラックで鳴らない)。
    #[test]
    fn 曲が替わると試聴を止める() {
        let (mut app, mut rx) = auditioning();
        let tab = app.pk();
        app.after_song_replaced();
        assert_eq!(stopped(&mut rx), [tab]);
        assert!(app.midi_capture.preview.is_none());
    }
}
