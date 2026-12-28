//! handler::bounce_batch — 選んだクリップ全部の Bounce。engine の offline render は同時に 1 本なので 1 つずつ焼き
//! (`handler::bounce`)、**全部そろってから 1 回の編集で置く** (= 1 undo step)。焼けなかったクリップは飛ばし、理由を
//! 最後に status へ出す。

use std::collections::VecDeque;
use std::sync::Arc;

use common::model::{AudioSourceId, BakedWav, Clip, ClipContent, ClipKey, Song, shows_window};

use crate::app_types::BounceMode;
use crate::audio_source_cache::AudioSourceBuffer;
use crate::state::*;

/// 描画中の 1 クリップ。どう焼くか・どの操作かは `BounceBatch` が持つ。
#[derive(Debug, Clone)]
pub struct PendingClipFxBounce {
    pub source: ClipKey,
    /// 焼き始めたときのクリップと中身。置くときに変わっていれば結果を捨てる (焼いた音が今の中身と違う)。
    pub clip: Clip,
    pub content: ClipContent,
    pub clip_name: String,
    pub out_path: std::path::PathBuf,
    pub source_path: common::model::AudioSourcePath,
    /// 焼いた音を主役の楽器の直後から流すか (`common::model::BakeRoute`)。
    pub after_instrument: bool,
}

/// 焼き終えて、置くのを待っている 1 つ。
pub struct BakedClip {
    clip: PendingClipFxBounce,
    frames: u64,
    /// decode 済みの音 (置いたらすぐ鳴るように)。失敗していれば次の save / load で読み直す。
    buffer: Option<Arc<AudioSourceBuffer>>,
}

/// 進行中の Bounce 1 回ぶん (`ProjectIpc::bounce_batch`)。いま焼いているものは `pending_clip_fx_bounce` /
/// `pending_vocal_synth_bounce` / `PendingRender::Bounce` のどれか 1 つに居る。
pub struct BounceBatch {
    pub mode: BounceMode,
    /// 発注した操作の履歴ラベル (完了を運ぶ IPC event の名前で積まない)。
    pub label: &'static str,
    waiting: VecDeque<ClipKey>,
    baked: Vec<BakedClip>,
    /// 焼けなかった理由。
    failed: Vec<String>,
    /// 焼き始めるときに録音を終えた ([`ended_recording_note`])。
    pub(crate) ended_recording: bool,
}

impl BounceBatch {
    /// 焼き終えて置くのを待っている WAV (まだ song に載っていない)。
    pub(crate) fn baked_paths(&self) -> impl Iterator<Item = &std::path::Path> {
        self.baked.iter().map(|b| b.clip.out_path.as_path())
    }

    /// 終わった数 (焼けなかったものを含む)。
    fn done(&self) -> usize {
        self.baked.len() + self.failed.len()
    }
}

/// 焼き始めるときに録音を終えたら、焼いている間と焼き終わりの文に添える (黙って終えない)。
pub(crate) fn ended_recording_note(ended: bool) -> &'static str {
    if ended { " (焼き始めたので録音を終えました)" } else { "" }
}

pub(crate) fn mode_name(mode: BounceMode) -> &'static str {
    match mode {
        BounceMode::InPlace => "Bounce In Place",
        BounceMode::WithFx => "Bounce (with FX)",
    }
}

impl AppData {
    /// Bounce の入口。対象は [`Self::clip_targets`]。
    pub(crate) fn bounce_clips(&mut self, target: ClipKey, mode: BounceMode) {
        if self.refuse_render_while_another("Bounce") {
            return;
        }
        let mut targets = self.clip_targets(target);
        if mode == BounceMode::InPlace {
            // 同じ content の同じ窓を見るリンクは 1 つ焼けば全部置き換わる (`Song::replace_window_content`)。
            // 音はトラックの音源で決まるので、右クリックしたものがあればそれを焼く。
            targets.sort_by_key(|k| *k != target);
            let song = self.cur.song_doc.song();
            let mut seen: Vec<&Clip> = Vec::new();
            targets.retain(|k| {
                let Some(c) = song.clip_by_key(*k) else { return false };
                let new = !seen.iter().any(|s| shows_window(s, c.content_id, c.content_window()));
                seen.push(c);
                new
            });
        }
        self.cur.pipc.bounce_batch = Some(BounceBatch {
            mode,
            label: self.cur.song_doc.event_label(),
            waiting: targets.into(),
            baked: Vec::new(),
            failed: Vec::new(),
            ended_recording: false,
        });
        self.pump_bounce_batch();
    }

    /// 進み具合 (`" (2/3)"`、1 つだけなら無し) と、録音を終えた知らせ。
    pub(crate) fn bounce_progress(&self) -> String {
        let Some(b) = &self.cur.pipc.bounce_batch else { return String::new() };
        let left = b.done() + b.waiting.len();
        let progress = if left > 0 { format!(" ({}/{})", b.done() + 1, left + 1) } else { String::new() };
        progress + ended_recording_note(b.ended_recording)
    }

    /// 待ちが明けた 1 つを始めた結果 / 1 つが終わった結果を受けて、続ける。
    pub(crate) fn continue_bounce(&mut self, result: Result<(), String>) {
        if let (Err(reason), Some(batch)) = (result, self.cur.pipc.bounce_batch.as_mut()) {
            batch.failed.push(reason);
        }
        self.pump_bounce_batch();
    }

    /// 次のクリップを焼き始める。全部済んでいればまとめて置く (焼いている最中 / 待っている最中なら何もしない)。
    fn pump_bounce_batch(&mut self) {
        while !self.bounce_in_flight() {
            let Some(batch) = self.cur.pipc.bounce_batch.as_mut() else { return };
            let rendered = batch.done() > 0;
            let Some(next) = batch.waiting.pop_front() else {
                if let Some(done) = self.cur.pipc.bounce_batch.take() {
                    self.place_bounces(done);
                }
                return;
            };
            if let Err(reason) = self.request_bounce(next) {
                if let Some(batch) = self.cur.pipc.bounce_batch.as_mut() {
                    batch.failed.push(reason);
                }
            } else if rendered && self.cur.pipc.pending_clip_fx_bounce.is_none() {
                // 合成 / 読み込みを待つ間は再生できるので、前の 1 つのために積んだ song を残さない。
                self.restore_engine_song_after_bounce();
            }
        }
    }

    /// 1 つを焼いている / そのための読み込みか歌唱の合成を待っている。
    fn bounce_in_flight(&self) -> bool {
        let pipc = &self.cur.pipc;
        pipc.pending_clip_fx_bounce.is_some()
            || pipc.pending_vocal_synth_bounce.is_some()
            || matches!(self.cur.transport.pending_render, Some(PendingRender::Bounce { .. }))
    }

    /// 1 つ焼き終えた / 焼けなかった。続きがあれば次へ進む。
    pub(crate) fn finish_bounce_clip(&mut self, clip: PendingClipFxBounce, result: Result<u64, String>) {
        let result = result.map(|frames| {
            let buffer = crate::import_audio::decode_audio(&clip.out_path)
                .inspect_err(|e| tracing::warn!(error = %e, path = %clip.out_path.display(), "bounce WAV decode for cache failed"))
                .ok()
                .map(Arc::new);
            if let Some(batch) = self.cur.pipc.bounce_batch.as_mut() {
                batch.baked.push(BakedClip { clip: clip.clone(), frames, buffer });
            }
        });
        if result.is_err() {
            let _ = std::fs::remove_file(&clip.out_path);
        }
        self.continue_bounce(result);
    }

    /// 進行中の Bounce を捨てる: 何も置かず、WAV を消し、engine / host を live へ戻す。進行中だったら `true`。
    pub(crate) fn abort_bounce(&mut self) -> bool {
        let batch = self.cur.pipc.bounce_batch.take();
        let rendering = self.cur.pipc.pending_clip_fx_bounce.take();
        let synth = self.cur.pipc.pending_vocal_synth_bounce.take();
        let paths = batch.iter().flat_map(BounceBatch::baked_paths);
        for path in paths.chain(rendering.iter().map(|p| p.out_path.as_path())) {
            let _ = std::fs::remove_file(path);
        }
        if rendering.is_some() {
            // engine は plugin の初期化を待っていることがある。
            self.send_audio(common::protocol::AudioCommand::CancelExport);
        }
        if rendering.is_some() || synth.is_some() {
            self.send_plugin(common::protocol::PluginCommand::SetRenderMode(common::protocol::RenderMode::Realtime));
            self.restore_engine_song_after_bounce();
        }
        batch.is_some() || rendering.is_some() || synth.is_some()
    }

    /// 焼いたもの全部を 1 undo step で置く。
    fn place_bounces(&mut self, batch: BounceBatch) {
        let BounceBatch { mode, label, baked, mut failed, ended_recording, .. } = batch;
        let mut alive: Vec<BakedClip> = Vec::with_capacity(baked.len());
        for mut b in baked {
            // 合成 / 読み込みを待つ間は編集できる。中身や位置が変わっていれば、焼いた音はもう今のクリップの音ではない。
            let ready = if is_unchanged(self.cur.song_doc.song(), &b.clip) {
                self.settle_render_output(&mut b.clip.out_path, &b.clip.source_path)
            } else {
                Err("待つ間に編集されたので結果を破棄しました".to_string())
            };
            match ready {
                Ok(()) => alive.push(b),
                Err(reason) => {
                    failed.push(format!("'{}': {reason}", b.clip.clip_name));
                    let _ = std::fs::remove_file(&b.clip.out_path);
                }
            }
        }
        // 同じトラックのクリップをまとめる (トラックの並び順)。
        let song = self.cur.song_doc.song();
        alive.sort_by_key(|b| song.track_index_by_id(b.clip.source.track_id));
        let sample_rate = self.ipc.sample_rate;
        // 発注した操作の名前で独立した 1 step (進行中のドラッグの bracket には入れない)。
        let gesture = self.cur.song_doc.enter_own_gesture(label);
        let (placed, new_tracks) = if alive.is_empty() {
            (Vec::new(), Vec::new())
        } else {
            self.edit_song(|song| match mode {
                BounceMode::InPlace => (replace_in_place(song, &alive, sample_rate), Vec::new()),
                BounceMode::WithFx => place_with_fx(song, &alive, sample_rate),
            })
            .unwrap_or_default()
        };
        self.cur.song_doc.leave_own_gesture(gesture);
        if placed.is_empty() {
            // 編集が無い = epoch flush が engine の song を戻さない。
            self.restore_engine_song_after_bounce();
        }
        let name = mode_name(mode);
        let mut report: Vec<String> = Vec::new();
        match (&placed[..], mode) {
            ([], _) => {}
            ([_], BounceMode::InPlace) => report.push(format!("{name} 完了: '{}'", alive[0].clip.clip_name)),
            (all, BounceMode::InPlace) => report.push(format!("{name} 完了: {} 個のクリップ", all.len())),
            (_, BounceMode::WithFx) => {
                report.push(format!("{name} 完了: 新トラック '{}' を追加 (元クリップはミュート)", new_tracks.join("', '")));
            }
        }
        if let Some(done) = report.first_mut() {
            *done += &self.unsung_note(|track| alive.iter().any(|b| b.clip.source.track_id == track));
        }
        for (id, b) in placed.into_iter().zip(alive) {
            if let Some(buffer) = b.buffer {
                self.cur.media.audio_source_cache.insert(id, buffer);
            }
        }
        if !new_tracks.is_empty() {
            self.resize_track_peak_display();
        }
        match &failed[..] {
            [] => {}
            [reason] if report.is_empty() => report.push(reason.clone()),
            [reason, ..] => report.push(format!("{} 個は焼けませんでした ({reason})", failed.len())),
        }
        self.ui_ephemeral.status_message = report.join(" / ") + ended_recording_note(ended_recording);
    }
}

/// 焼き始めたときのクリップと、位置・窓・中身が同じか。
fn is_unchanged(song: &Song, p: &PendingClipFxBounce) -> bool {
    song.clip_by_key(p.source).is_some_and(|c| {
        c.start_beat == p.clip.start_beat && shows_window(c, p.clip.content_id, p.clip.content_window())
    }) && song.clip_contents.get(&p.clip.content_id) == Some(&p.content)
}

/// 焼いた WAV を登録し、元クリップの窓に置く event の content にする。path は確定済 (ProjectRelative or Absolute)。
/// r.md #44: event は元 clip の窓の起点に置く (窓 offset をそのまま引き継ぐ)。
fn add_baked(song: &mut Song, b: &BakedClip, sample_rate: u32) -> (AudioSourceId, common::model::AudioContent) {
    let (p, c) = (&b.clip, &b.clip.clip);
    let wav = BakedWav { path: p.source_path.clone(), sample_rate, frames: b.frames };
    song.add_baked_audio(wav, (c.start_beat, c.start_beat + c.length_beats), c.content_offset_beats, p.after_instrument)
}

/// In Place: 元クリップの content を置換 (= flat 化)。同じ窓を見る linked clip も追従し、別の窓を見る
/// 分割の片は元の content のまま (`Song::replace_window_content`)。
fn replace_in_place(song: &mut Song, baked: &[BakedClip], sample_rate: u32) -> Vec<AudioSourceId> {
    let mut ids = Vec::with_capacity(baked.len());
    for b in baked {
        let (id, content) = add_baked(song, b, sample_rate);
        let (content_id, window) = (b.clip.clip.content_id, b.clip.clip.content_window());
        // r.md #159: 張り替える linked clip ごとに、それぞれの位置で素材が動いていた基準を写す (置き換える前に)。
        let bases = song.baked_window_bases(content_id, window, &content.events[0]);
        // content は `is_unchanged` が確かめてある。
        let _ = song.replace_window_content(content_id, window, ClipContent::Audio(content));
        song.set_chord_bases(bases);
        ids.push(id);
    }
    ids
}

/// With FX: 元のトラックごとに、焼いたクリップを新しいトラック 1 本に置く。`(素材, 新しいトラックの名前)`。
fn place_with_fx(song: &mut Song, baked: &[BakedClip], sample_rate: u32) -> (Vec<AudioSourceId>, Vec<String>) {
    let mut ids = Vec::with_capacity(baked.len());
    let mut names = Vec::new();
    for group in baked.chunk_by(|a, b| a.clip.source.track_id == b.clip.source.track_id) {
        let track_id = group[0].clip.source.track_id;
        let name = match group {
            [one] => format!("{} (FX)", one.clip.clip_name),
            _ => format!("{} (FX)", song.track_display_name(track_id)),
        };
        let mut clips = Vec::with_capacity(group.len());
        for b in group {
            let (id, content) = add_baked(song, b, sample_rate);
            let event = content.events[0].clone();
            let content_id = song.alloc_content(ClipContent::Audio(content), format!("{} (bounced FX)", b.clip.clip_name));
            let mut clip = Clip {
                start_beat: b.clip.clip.start_beat,
                length_beats: b.clip.clip.length_beats,
                content_id,
                content_offset_beats: b.clip.clip.content_offset_beats,
                ..Clip::default()
            };
            // r.md #159: 焼いた音 (= 書いた音) を元の素材と同じ基準で動かす (写すのは元を置き換える前)。
            clip.chord_basis = song.baked_chord_basis(&[b.clip.source], &clip, &event);
            ids.push(id);
            clips.push((b.clip.source.clip_id, clip));
        }
        // 元クリップは `is_unchanged` が確かめてある。
        let _ = song.place_bounce_with_fx(track_id, name.clone(), clips);
        names.push(name);
    }
    (ids, names)
}
