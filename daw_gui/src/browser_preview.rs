//! ブラウザの試聴欄に出す中身を、ファイルから読む (別スレッドで。画面も `AppData` も知らない)。

use std::path::Path;

use common::audio_decode::{DecodeError, PREVIEW_MAX_SECS, audio_overview};

use crate::browser_index::FileKind;
use crate::state::browser::{PreviewContent, PreviewNotes};

/// 波形の横の細かさ (欄の最大幅より多い)。
const PEAKS: usize = 1_024;

/// `None` = やめた。
pub fn load(path: &Path, kind: FileKind, keep_going: &dyn Fn() -> bool) -> Option<Result<PreviewContent, String>> {
    Some(match kind {
        FileKind::Audio | FileKind::Video => match audio_overview(path, PREVIEW_MAX_SECS, PEAKS, keep_going) {
            Ok(audio) => Ok(PreviewContent::Wave(audio)),
            Err(DecodeError::Cancelled) => return None,
            // 音の無い動画はふつうにある。
            Err(_) if kind == FileKind::Video => Err("音声がありません".into()),
            Err(e) => Err(reason(path, &e)),
        },
        FileKind::Midi => notes_of(path),
        FileKind::Image | FileKind::Project => return None,
    })
}

fn reason(path: &Path, e: &dyn std::fmt::Display) -> String {
    tracing::info!(path = %path.display(), error = %e, "browser preview failed");
    if path.exists() { "読めないファイルです".into() } else { "ファイルがありません".into() }
}

fn notes_of(path: &Path) -> Result<PreviewContent, String> {
    // 絶対時刻 (SMPTE) のファイルだけが使う換算。試聴では 120 BPM とみなす。
    let midi = crate::midi_import::read_and_parse(path, &|secs| secs * 2.0).map_err(|e| reason(path, &e))?;
    let beats = midi.end_beat();
    let mut notes: Vec<_> = midi.tracks.into_iter().flat_map(|t| t.notes).collect();
    notes.sort_by(|a, b| a.start_beat.total_cmp(&b.start_beat));
    if notes.is_empty() {
        return Err("ノートがありません".into());
    }
    Ok(PreviewContent::Notes(PreviewNotes { notes, beats }))
}
