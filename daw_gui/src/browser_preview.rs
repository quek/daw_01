//! ブラウザの試聴欄に出す中身を、ファイルから読む (別スレッドで。画面も `AppData` も知らない)。

use std::path::Path;

use common::audio_decode::{DecodeError, PREVIEW_MAX_SECS, audio_overview};

use crate::browser_index::FileKind;
use crate::state::browser::{Picture, PreviewContent, PreviewNotes};

/// 波形の横の細かさ (欄の最大幅より多い)。
const PEAKS: usize = 1_024;

/// 絵の長い方の辺の上限 (試聴欄より少し大きい)。
const PICTURE_SIDE: u32 = 960;

/// 画像と、動画の最初のコマ。絵の無い種類と、読む前にやめたら `None`。
pub fn picture(path: &Path, kind: FileKind, keep_going: &dyn Fn() -> bool) -> Option<Result<Picture, String>> {
    if !matches!(kind, FileKind::Image | FileKind::Video) {
        return None;
    }
    // 矢印を押し続けて通り過ぎるだけの絵は読まない (大きな写真は 1 枚に 1 秒近くかかる)。
    std::thread::sleep(std::time::Duration::from_millis(60));
    if !keep_going() {
        return None;
    }
    let small = if kind == FileKind::Image {
        crate::image_frames::decode_small(path, PICTURE_SIDE)
    } else {
        crate::import_video::extract_thumbnail(path).map_err(|e| e.to_string()).and_then(|t| {
            let full = image::RgbaImage::from_raw(t.width, t.height, t.rgba).ok_or("frame size mismatch")?;
            Ok(((t.width, t.height), crate::image_frames::shrink(full.into(), PICTURE_SIDE)))
        })
    };
    Some(small.map_err(|e| reason(path, &e)).map(|(size, small)| {
        let (w, h) = small.dimensions();
        Picture { size, w, h, bgra: crate::image_frames::rgba_to_bgra(small.into_raw()) }
    }))
}

/// 音とノート。`None` = やめた / 音の無い種類。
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
