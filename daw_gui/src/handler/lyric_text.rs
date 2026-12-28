//! 歌詞の本文 → ノートのかな歌詞 (`docs/plan_daw_screen_mv.md` P5)。対応の規則は `common::lyric_text`。

use common::model::Song;

use crate::app::{AppData, AppEvent, ClipKey};
use crate::event_lyrics::LyricEvent;

impl AppData {
    pub(crate) fn handle_lyric_event(&mut self, ev: LyricEvent) {
        match ev {
            LyricEvent::SetClipText { clip, text } => self.set_clip_lyric_text(clip, text),
            LyricEvent::ReadingsLoaded { readings, queried, .. } => self.apply_lyric_readings(&readings, &queried),
            LyricEvent::SetSubtitleTrack { clips, track } => {
                for clip in clips {
                    self.mutate_clip_text(clip, |t| t.lyric_track = track);
                }
            }
        }
    }

    /// クリップ `clip` の本文を `text` にして流し込む。読みの分からない漢字があれば VOICEVOX に聞く
    /// (届いたら [`Self::apply_lyric_readings`] が流し込み直す)。ロック中トラックは変えない。
    fn set_clip_lyric_text(&mut self, clip: ClipKey, text: String) {
        if self.reject_write_if_pianoroll_locked(clip) {
            return;
        }
        self.edit_song_checked(|song| {
            let Some(c) = midi_content_mut(song, clip) else { return false };
            if c.lyric_text == text {
                return false;
            }
            c.lyric_text = text;
            common::lyric_text::apply(c);
            true
        });
        self.request_lyric_readings();
    }

    /// 本文に読みの分からない漢字があれば、まだ聞いていないものを VOICEVOX に聞く (background thread)。
    pub(crate) fn request_lyric_readings(&mut self) {
        let song = self.cur.song_doc.song();
        let mut queries: Vec<common::lyric_text::ReadingQuery> = Vec::new();
        for c in song.clip_contents.values().filter_map(|c| match c {
            common::model::ClipContent::Midi(m) if !m.lyric_text.is_empty() => Some(m),
            _ => None,
        }) {
            for q in common::lyric_text::missing_readings(&c.lyric_text, &c.lyric_readings) {
                let asking = self.voicevox.lyric_reading_inflight.get(&q.surface).is_some_and(|t| t.elapsed() < crate::state::voicevox::LYRIC_READING_RETRY);
                if !asking && !queries.iter().any(|o| o.surface == q.surface) {
                    queries.push(q);
                }
            }
        }
        if queries.is_empty() {
            return;
        }
        tracing::info!(count = queries.len(), "lyric: VOICEVOX に読みを聞く");
        self.ensure_voicevox_engine();
        let now = std::time::Instant::now();
        self.voicevox.lyric_reading_inflight.extend(queries.iter().map(|q| (q.surface.clone(), now)));
        let queried: Vec<String> = queries.iter().map(|q| q.surface.clone()).collect();
        let proxy = self.ipc.event_proxy.clone();
        let project = self.pk();
        std::thread::spawn(move || {
            crate::voicevox_engine::wait_until_ready(|| true);
            let client = crate::voicevox_client::VoicevoxClient::open();
            let readings = queries
                .iter()
                .filter_map(|q| match client.reading(&q.text()) {
                    Ok(r) => r.map(|r| (q.surface.clone(), q.strip(&r))),
                    Err(e) => {
                        tracing::warn!(error = ?e, text = %q.text(), "VOICEVOX reading query failed");
                        None
                    }
                })
                .collect();
            proxy.send(AppEvent::Lyrics(LyricEvent::ReadingsLoaded { project, readings, queried }));
        });
    }

    /// 届いた読みを、その漢字を使っている本文の表に入れて流し込み直す。聞いたもの (`queried`、読めなかった
    /// ものも) は問い合わせ中から外す (次の編集で聞き直す)。
    fn apply_lyric_readings(&mut self, readings: &[(String, String)], queried: &[String]) {
        tracing::info!(count = readings.len(), asked = queried.len(), "lyric: 読みが届いた");
        for surface in queried {
            self.voicevox.lyric_reading_inflight.remove(surface);
        }
        if readings.is_empty() {
            return;
        }
        self.edit_during_nudge(|app| {
            app.edit_song_checked(|song| {
                let mut changed = false;
                for c in song.clip_contents.values_mut().filter_map(common::model::ClipContent::midi_mut) {
                    changed |= take_readings(c, readings);
                }
                changed
            });
        });
    }
}

/// 届いた読み `readings` を使う本文なら、表に入れて流し込み直す (ほかの本文のノートには触らない)。変えたら `true`。
fn take_readings(c: &mut common::model::MidiContent, readings: &[(String, String)]) -> bool {
    if c.lyric_text.is_empty() {
        return false;
    }
    let missing = common::lyric_text::missing_readings(&c.lyric_text, &c.lyric_readings);
    let mut got = false;
    for (surface, reading) in readings.iter().filter(|(surface, _)| missing.iter().any(|q| &q.surface == surface)) {
        c.lyric_readings.insert(surface.clone(), reading.clone());
        got = true;
    }
    if got {
        common::lyric_text::apply(c);
    }
    got
}

/// クリップ `clip` の MIDI の中身。
pub(crate) fn midi_content_mut(song: &mut Song, clip: ClipKey) -> Option<&mut common::model::MidiContent> {
    let content_id = song.clip_by_key(clip)?.content_id;
    song.clip_contents.get_mut(&content_id)?.midi_mut()
}
