//! ブラウザの試聴欄に出す中身を、ファイルから読む (別スレッドで。画面も `AppData` も知らない)。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use common::audio_decode::{DecodeError, PREVIEW_MAX_SECS, audio_overview};

use crate::browser_index::FileKind;
use crate::libav_decoder::{DecodedBgra, LibavVideoDecoder};
use crate::state::browser::{Film, Picture, PreviewContent, PreviewNotes};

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
    std::thread::sleep(Duration::from_millis(60));
    if !keep_going() {
        return None;
    }
    let picture = if kind == FileKind::Image {
        crate::image_frames::decode_small(path, PICTURE_SIDE).map(|(size, small)| {
            let (w, h) = small.dimensions();
            Picture { size, w, h, bgra: crate::image_frames::rgba_to_bgra(small.into_raw()), film: None }
        })
    } else {
        first_frame(path)
    };
    Some(picture.map_err(|e| reason(path, &e)))
}

fn first_frame(path: &Path) -> Result<Picture, String> {
    let meta = crate::import_video::extract_metadata(path).map_err(|e| e.to_string())?;
    let frame = LibavVideoDecoder::new_preview().decode_at(0, path, 0)?;
    let film = Film { secs: meta.duration_micros as f64 * 1e-6, has_audio: meta.has_audio };
    Ok(Picture { size: (meta.width, meta.height), w: frame.width, h: frame.height, bgra: frame.bgra, film: Some(film) })
}

/// 鳴らしている動画の絵を、時計に合わせて読むスレッド。捨てると止まる。
#[derive(Debug)]
pub struct Reel {
    shared: Arc<ReelShared>,
}

#[derive(Default)]
struct ReelShared {
    stop: AtomicBool,
    /// 画面がまだ受け取っていない、いちばん新しい絵。
    frame: Mutex<Option<DecodedBgra>>,
}

impl std::fmt::Debug for ReelShared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReelShared").field("stop", &self.stop).finish_non_exhaustive()
    }
}

impl Reel {
    /// `since` に `from` 秒だった動画を、そこから流す。
    #[must_use]
    pub fn start(path: PathBuf, from: f64, since: Instant) -> Self {
        /// 絵を替える間隔。
        const TICK: Duration = Duration::from_millis(33);
        let shared = Arc::new(ReelShared::default());
        let out = Arc::clone(&shared);
        std::thread::spawn(move || {
            let mut decoder = LibavVideoDecoder::new_preview();
            while !out.stop.load(Ordering::Relaxed) {
                let began = Instant::now();
                let at = from + began.saturating_duration_since(since).as_secs_f64();
                match decoder.decode_at(0, &path, (at * 1e6) as u64) {
                    Ok(frame) => *out.frame.lock().unwrap_or_else(PoisonError::into_inner) = Some(frame),
                    Err(e) => return tracing::info!(error = %e, "browser video preview stopped"),
                }
                std::thread::sleep(TICK.saturating_sub(began.elapsed()));
            }
        });
        Self { shared }
    }

    /// 前に受け取ってから新しい絵ができていれば。
    pub(crate) fn take(&self) -> Option<DecodedBgra> {
        self.shared.frame.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

impl Drop for Reel {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
    }
}

/// 音とノート。`None` = やめた / 音の無い種類。
pub fn load(path: &Path, kind: FileKind, keep_going: &dyn Fn() -> bool) -> Option<Result<PreviewContent, String>> {
    Some(match kind {
        FileKind::Audio | FileKind::Video => match audio_overview(path, PREVIEW_MAX_SECS, PEAKS, keep_going) {
            Ok(audio) => Ok(PreviewContent::Wave(audio)),
            Err(DecodeError::Cancelled) => return None,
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
