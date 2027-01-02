//! handler::media — audio/video/image/text/MIDI の import
//!
//! app.rs から機械分割した `impl AppData` メソッド群 (挙動は元と同一)。
use crate::state::*;
use crate::app_types::*;
use std::path::PathBuf;
use common::model::natural_span::{ImportedSound, NaturalSpan, loop_beats};
use common::model::{AudioContent, AudioEvent, Clip, ClipContent, TrackSlot};
use crate::handler::import_files::{ImportPlacement, ImportReport, MidiTally};
use crate::import_audio;
use crate::media_dest::MediaPool;

impl AppData {
    /// Import one or more audio files into the song (Phase 1 PR3).
    /// Synchronous — blocks the UI until decode completes (Phase 2
    /// will move this to a background thread; spec §7.4). Each file:
    ///
    /// 1. Hash + copy into `<project_dir>/samples/` (or import_cache
    ///    fallback for unsaved projects, §13 Q2).
    /// 2. Decode (WAV-only in Phase 1).
    /// 3. Allocate `AudioSourceId`, register on `Song.audio_sources`.
    /// 4. Stash decoded buffer in `audio_source_cache`.
    /// 5. Build a single `AudioEvent` covering the whole source and
    ///    wrap it in a fresh `ClipContent::Audio` content. Place a
    ///    `Clip` on the cursor track at the playhead. Phase 2 / PR4
    ///    refines drop-coordinate → (track, beat) resolution.
    ///
    /// Failures (unsupported format, oversize, decode error) surface
    /// in `status_message`; partial progress (= some files succeeded)
    /// is preserved.
    /// File menu → "Import Audio..." 経路。 `rfd` の native file picker
    /// (multi-select、 audio filter) を開いて、 選択された path を
    /// `action_import_audio` に転送するだけのラッパ。 dialog をキャンセル
    /// した場合は no-op。 起点が違うだけで採番 / dedup / コピー / decode
    /// は drag&drop と完全に同じ pipeline。 filter は `common::audio_decode`
    /// の対応拡張子 SSoT (WAV/AIFF/FLAC/MP3/OGG/M4A、 r.md #19)。
    pub(crate) fn action_open_import_audio_dialog(&mut self) {
        let dialog = crate::file_filter::open_filter(
            rfd::FileDialog::new(),
            "Audio",
            common::audio_decode::SUPPORTED_AUDIO_EXTENSIONS,
        )
            .set_title("Import Audio");
        self.spawn_file_dialog(
            dialog,
            FileDialogMode::PickFiles,
            FileDialogKind::ImportAudio,
        );
    }

    /// PR-D 段階 3: Audio Editor の context menu "Add From Source..."。
    /// `rfd` で 1 ファイル選択 → `AddAudioEventFromFile` に転送 (= 内部
    /// で `import_audio::import_one` 経由で decode + AudioSource 採番)。
    /// `position_in_clip_beats` は呼び出し側 (= context menu 発火位置 =
    /// 直前 event の右端) で決定。 `handle_event` 経由なので auto Undo
    /// snapshot が積まれる。
    pub fn action_open_audio_event_dialog(
        &mut self,
        target: ClipKey,
        position_in_clip_beats: f64,
    ) {
        let dialog = crate::file_filter::open_filter(
            rfd::FileDialog::new(),
            "Audio",
            common::audio_decode::SUPPORTED_AUDIO_EXTENSIONS,
        )
            .set_title("Add Audio Event");
        self.spawn_file_dialog(
            dialog,
            FileDialogMode::PickFile,
            FileDialogKind::AddAudioEvent {
                clip: target,
                position_in_clip_beats,
            },
        );
    }

    pub(crate) fn action_import_audio(
        &mut self,
        paths: Vec<PathBuf>,
        target: ImportTrackTarget,
        target_beat: Option<f64>,
    ) {
        let mut at = self.begin_placement(target, target_beat);
        if target == ImportTrackTarget::NoHint {
            // 位置情報なし (File menu / dialog) はカーソルのトラックへ。
            let song = self.cur.song_doc.song();
            let Some(track) = song.tracks.get(self.cursor_track_index().unwrap_or(0)) else {
                self.ui_ephemeral.status_message = "Audio import: 配置先のトラックが無いため取り込めません".to_string();
                return;
            };
            at.fixed_dest = Some(track.id);
        }
        let report = self.import_audio_files(&paths, &mut at);
        self.report_import("Audio import", report);
    }

    /// 音声ファイルを `at` から順に置く。`None` = 続けられない (理由はもう出した)。
    pub(super) fn import_audio_files(&mut self, paths: &[PathBuf], at: &mut ImportPlacement) -> Option<ImportReport> {
        let Some(dest) = self.media_dest(MediaPool::Samples, "Audio import") else {
            return Some(ImportReport::unplaced(paths, &std::mem::take(&mut self.ui_ephemeral.status_message)));
        };
        let mut report = ImportReport::default();
        for path in paths {
            match import_audio::import_one(path, &dest) {
                Ok(mut imported) => {
                    if at.from_browser {
                        imported.source.original_bpm = self.synced_loop_bpm(path).map(|bpm| bpm as f32);
                    }
                    if !self.place_imported_audio(at, imported) {
                        return None;
                    }
                    report.files += 1;
                }
                Err(e) => report.fail(path, &e),
            }
        }
        Some(report)
    }

    /// 取り込んだものの配置先を確定する (1 drop の全部のファイルで共有する走行状態)。
    ///
    /// 配置先 track の決定 (r.md #31):
    ///  - Track / LauncherCell: drop が乗った既存 track。2 件目以降は同じ track の後ろ (ランチャーなら次のシーン) へ順送り。
    ///    もう無い / セルを持てない行なら、一番下に新規トラックを作る側へ倒す。
    ///  - NewTrack / NoHint: 1 件ごとに新規 track を作り、同じ拍 / 同じシーンで縦に並べる。
    pub(crate) fn begin_placement(&self, target: ImportTrackTarget, target_beat: Option<f64>) -> ImportPlacement {
        let fixed_dest = self.open_import_track(target);
        ImportPlacement {
            target,
            fixed_dest,
            slot: fixed_dest.map_or(target.new_track_slot(), TrackSlot::After),
            next_start_beat: self.import_start_beat(target, target_beat),
            cell_offset: 0,
            from_browser: false,
        }
    }

    /// 取り込みの開始拍: drop の位置 (`target_beat`)、無ければ playhead。セル行きは 0 — セルは曲の時間の上に無いので、
    /// 帯の横の位置や playhead を拍と読むと、曲の長さやテンポの原点がそこまで動く。
    pub(crate) fn import_start_beat(&self, target: ImportTrackTarget, target_beat: Option<f64>) -> f64 {
        if import_cell_index(target, 0).is_some() {
            return 0.0;
        }
        target_beat.or(self.cur.transport.playhead_beat).unwrap_or(0.0).max(0.0)
    }

    /// 取り込み済みの 1 件を置く (ファイル取り込みと Global Sampler の切り出しが
    /// **同じ 1 本**を通る — 経路ごとに手写しすると片方だけセルに落ちなくなる)。
    /// 書き出し中で編集が拒否されたら `false`。
    pub(crate) fn place_imported_audio(
        &mut self,
        p: &mut ImportPlacement,
        imported: import_audio::ImportedAudio,
    ) -> bool {
        let fixed_dest = p.fixed_dest;
        let slot = p.slot;
        let track_name = imported.display_name.clone();
        let next_start_beat = p.next_start_beat;
        // 落とし先の列 (表示順 index)。`song` を要らないので閉包の外で解く
        // (edit_song の閉包の中に入れるとネストが 1 段深くなる)。
        let cell_index = p.cell_index();
        let (sample_rate, frames) = (imported.buffer.sample_rate, imported.buffer.frames);
        let loop_bpm = imported.source.original_bpm;
        let (span, event_len, clip_len) = {
            let song = self.cur.song_doc.song();
            let start = cell_index.is_none().then_some(next_start_beat);
            let sound = loop_bpm.map_or(ImportedSound::File, |bpm| ImportedSound::Loop { bpm });
            let span = song.imported_span(sound, start, sample_rate, frames);
            let natural = span.length_beats;
            let (event_len, clip_len) = match loop_bpm {
                // 試聴で繰り返した拍の数。
                Some(bpm) => (natural, loop_beats(frames as f64 / f64::from(sample_rate.max(1)), f64::from(bpm))),
                // r.md #87: セルへ落としたファイルは小節にフィットさせる (`fit_cell` の doc)。
                None if cell_index.is_some() => fit_cell(&span, song.time_sig),
                None => (natural, natural),
            };
            (span, event_len, clip_len)
        };
        let Some((source_id, new_track_id)) = self.edit_song(|song| {
            let source_id = song.alloc_audio_source_id();
            song.media.audio_sources.insert(source_id, imported.source);

            // v29: 新規 content の単一 event なので id=1 / allocator は 2 から。
            let event = AudioEvent {
                id: 1,
                source_id,
                event_start_in_clip_beats: 0.0,
                // 素材全体 (`source_*_frames`) を `event_len` 拍に写す。
                event_length_beats: event_len,
                source_start_frames: 0,
                source_end_frames: imported.buffer.frames,
                stretch_mode: span.stretch_mode,
                beat_markers: span.markers.clone(),
                ..AudioEvent::default()
            };
            let content_id = song.alloc_content(
                ClipContent::Audio(AudioContent {
                    events: vec![event],
                    next_event_id: 2,
                }),
                imported.display_name.clone(),
            );

            // 既存 track が無ければ 1 件ごとに `slot` へ新設する。
            let dest = fixed_dest.unwrap_or_else(|| new_import_track(song, slot, track_name));
            // r.md #87: ランチャーのセルへ落としたときは **arrangement ではなく
            // その行のセル**に置く。
            let clip = Clip { start_beat: next_start_beat, length_beats: clip_len, content_id, ..Clip::default() };
            place_imported_clip(song, dest, cell_index, clip);
            (source_id, fixed_dest.is_none().then_some(dest))
        }) else {
            return false;
        };
        self.cur.media.audio_source_cache.insert(source_id, imported.buffer.clone());
        p.placed(clip_len, new_track_id);
        true
    }

    /// Video import (docs/plan_video.md P2). For each path:
    ///   1. `import_one_video` does the libav metadata read + audio
    ///      extract + decode (on the GUI thread; typical phone-video
    ///      imports finish in 1-3s).
    ///   2. Allocate `AudioSourceId` for the extracted audio (if any),
    ///      register it on `Song.audio_sources`, cache the decoded
    ///      buffer.
    ///   3. Allocate `VideoSourceId`, link it to the audio id, register
    ///      on `Song.video_sources`.
    ///   4. Build one `VideoEvent` covering the whole source and wrap
    ///      it in a fresh `ClipContent::Video`.
    ///   5. Place the video clip where the drop said (`target`, audio / image
    ///      import と同じ `ImportTrackTarget` の語彙) and (when audio is present)
    ///      a paired audio clip **on a new track right below** the video's track:
    ///      - `Track`: video clip on that track, paired audio track inserted
    ///        after it (same group as the video track)。
    ///      - `LauncherCell { track_id, scene }`: video **cell** in that row /
    ///        column, paired audio cell in a new row right below, same column
    ///        (both cells loop with the same length so they stay in phase)。
    ///      - `NewTrack { slot, .. }`: new video track + paired audio track at
    ///        `slot`; each further file gets its own pair right below, at the same
    ///        beat / column。 `NoHint`: the same at the bottom。
    ///
    /// On an existing row, subsequent imports stack at the end of the timeline by
    /// bumping `next_start_beat` (cells go to the next column instead). Failures are
    /// collected per path and surfaced in `status_message` along with the
    /// success count.
    pub(crate) fn action_import_video(
        &mut self,
        paths: Vec<PathBuf>,
        target: ImportTrackTarget,
        target_beat: Option<f64>,
    ) {
        let mut at = self.begin_placement(target, target_beat);
        let report = self.import_video_files(&paths, &mut at);
        self.report_import("Video import", report);
    }

    /// 映像ファイルを `at` から順に置く ([`Self::import_audio_files`] と同じ約束)。
    pub(super) fn import_video_files(&mut self, paths: &[PathBuf], at: &mut ImportPlacement) -> Option<ImportReport> {
        let Some(dest) = self.media_dest(MediaPool::Samples, "Video import") else {
            return Some(ImportReport::unplaced(paths, &std::mem::take(&mut self.ui_ephemeral.status_message)));
        };
        let bpm = self.cur.song_doc.song().bpm;
        let mut report = ImportReport::default();
        for path in paths {
            let imported = match crate::import_video::import_one_video(path, &dest) {
                Ok(i) => i,
                Err(e) => {
                    report.fail(path, &e);
                    continue;
                }
            };
            let display_name = imported.display_name.clone();
            let duration_micros = imported.video_source.duration_micros;
            let video_length_beats = micros_to_beats(duration_micros, bpm);

            // 1) Register paired audio (if present) before video so we
            //    have the AudioSourceId for the video back-link.
            let audio_source_id = match &imported.audio {
                Some(audio) => {
                    let id = self.edit_song(|song| {
                        let id = song.alloc_audio_source_id();
                        song.media.audio_sources.insert(id, audio.source.clone());
                        id
                    })?;
                    self.cur.media.audio_source_cache.insert(id, audio.buffer.clone());
                    Some(id)
                }
                None => None,
            };

            // 2) Register video source with the audio back-link.
            let mut vs = imported.video_source;
            vs.audio_source_id = audio_source_id;
            let video_source_id = self.edit_song(|song| {
                let id = song.alloc_video_source_id();
                song.media.video_sources.insert(id, vs);
                id
            })?;

            // 2b) Stash the thumbnail RGBA (if extracted) and queue
            //     a GPU upload. The runner picks this up next frame
            //     (P3.5) and writes the resulting TextureHandle into
            //     `video_texture_cache` for the arrangement view to
            //     read.
            if let Some(thumb) = imported.thumbnail {
                self.cur.media.video_thumbnail_rgba.insert(
                    video_source_id,
                    (thumb.width, thumb.height, std::sync::Arc::new(thumb.rgba)),
                );
                self.cur.media.pending_thumbnail_uploads.push(video_source_id);
            }

            // 3) Video clip + (音声があれば) 対の音声 clip を 1 undo step で置く。
            let audio_pair = imported.audio.zip(audio_source_id).map(|(audio, id)| {
                let start = at.cell_index().is_none().then_some(at.next_start_beat);
                let span = self.cur.song_doc.song().imported_span(ImportedSound::OfVideo, start, audio.buffer.sample_rate, audio.buffer.frames);
                PairedAudio { source_id: id, frames: audio.buffer.frames, span }
            });
            let placement = VideoPlacement {
                dest_track: at.fixed_dest,
                slot: at.slot,
                cell_idx: at.cell_index(),
                start_beat: at.next_start_beat,
            };
            let video = VideoToPlace {
                source_id: video_source_id,
                duration_micros,
                length_beats: video_length_beats,
                display_name,
            };
            let last_new = self.edit_song(|song| place_video_pair(song, &video, audio_pair.as_ref(), placement))?;
            at.placed(video_length_beats, last_new);
            report.files += 1;
        }
        Some(report)
    }

    /// File menu → "Import Video..." 経路。 `rfd` の native file picker
    /// (multi-select、 mp4/mov/mkv/webm filter) を開いて、 選択された
    /// path を `action_import_video` に転送する。
    pub(crate) fn action_open_import_video_dialog(&mut self) {
        let dialog = crate::file_filter::open_filter(
            rfd::FileDialog::new(),
            "Video",
            crate::import_video::SUPPORTED_VIDEO_EXTENSIONS,
        )
            .set_title("Import Video...");
        self.spawn_file_dialog(
            dialog,
            FileDialogMode::PickFiles,
            FileDialogKind::ImportVideo,
        );
    }

    /// v13 (`docs/plan_image_overlay.md` §P2): import one or more
    /// image files as PiP overlay clips. Each successful import:
    ///
    /// 1. Allocates an `ImageSourceId` and registers an `ImageSource`
    ///    in `Song.image_sources` (path / dimensions / format).
    /// 2. Stages the BGRA8 bytes in `image_source_bgra` and queues a
    ///    GPU texture upload via `pending_image_uploads` — the runner
    ///    picks this up next frame (P3) and writes the resulting
    ///    `TextureHandle` into `image_texture_cache`.
    /// 3. Creates a Video-kind Track + an Image clip occupying the
    ///    project length (= so the user immediately sees the image
    ///    on top of any active video). PiP rect defaults to full-
    ///    screen; the user shrinks/positions it via the P5 drag
    ///    handle UI or the P4 inspector.
    ///
    /// Errors are accumulated; partial-success is permitted (= the
    /// status bar summarizes how many files succeeded / failed).
    pub(crate) fn action_import_image(
        &mut self,
        paths: Vec<PathBuf>,
        target: ImportTrackTarget,
        target_beat: Option<f64>,
    ) {
        let mut at = self.begin_placement(target, target_beat);
        // 位置情報なし (dialog 経由) で新規 track を作るときだけ beat 0 始まり (各画像が自分の track を持つ)。
        if target_beat.is_none() && at.fixed_dest.is_none() {
            at.next_start_beat = 0.0;
        }
        let report = self.import_image_files(&paths, &mut at);
        self.report_import("Image import", report);
    }

    /// 画像ファイルを `at` から順に置く ([`Self::import_audio_files`] と同じ約束)。
    pub(super) fn import_image_files(&mut self, paths: &[PathBuf], at: &mut ImportPlacement) -> Option<ImportReport> {
        let Some(dest) = self.media_dest(MediaPool::Images, "Image import") else {
            return Some(ImportReport::unplaced(paths, &std::mem::take(&mut self.ui_ephemeral.status_message)));
        };
        let image_clip_length_beats = (self.cur.song_doc.song().length_beats * 0.5).max(8.0);
        let mut report = ImportReport::default();
        for path in paths {
            let imported = match crate::import_image::import_one_image(path, &dest) {
                Ok(i) => i,
                Err(e) => {
                    report.fail(path, &e);
                    continue;
                }
            };

            // 1) Register ImageSource + stage the BGRA frames for GPU upload.
            let (image_source_id, src_w, src_h) = self.edit_song(|song| {
                let image_source_id = song.alloc_image_source_id();
                song.media.image_sources.insert(image_source_id, imported.source);
                let src = &song.media.image_sources[&image_source_id];
                (image_source_id, src.width, src.height)
            })?;
            self.cur
                .media
                .image_source_bgra
                .insert(image_source_id, std::sync::Arc::new(imported.pixels));
            self.cur.media.pending_image_uploads.push(image_source_id);

            // 2) Build the Image clip content. Single ImageEvent
            // covering the whole clip。 デフォルト PiP rect は
            // `Song.video_resolution` と画像 aspect で「アスペクト比
            // 維持の中央配置」 を計算する (= 縦長画像を 16:9 preview に
            // 入れると上下に余白、 横長画像なら左右に余白)。 ユーザーが
            // 後から inspector / preview drag で自由に拡縮 / 配置できる。
            let display_name = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("image")
                .to_string();
            let (def_x, def_y, def_w, def_h) = crate::aspect_fit::image_box(
                self.cur.song_doc.song().video_resolution,
                (src_w, src_h),
            );
            let ImportPlacement { fixed_dest, slot, next_start_beat, .. } = *at;
            let cell_idx = at.cell_index();
            let new_track_id = self.edit_song(|song| {
                let event = common::model::ImageEvent {
                    source_id: image_source_id,
                    event_start_in_clip_beats: 0.0,
                    event_length_beats: image_clip_length_beats,
                    x: def_x,
                    y: def_y,
                    w: def_w,
                    h: def_h,
                    ..common::model::ImageEvent::default()
                };
                let content = ClipContent::Image(common::model::ImageContent { events: vec![event] });
                let i_content_id = song.alloc_content(content, display_name.clone());

                // 3) 配置先 track を決める。
                //    - 既存 track (drop 先): そのトラックにそのまま貼る。
                //    - 新規 track: `slot` (ドロップした境目 / 一番下) に track を作って
                //      貼る (r.md #31: ドロップ位置どおり。以前は先頭 index 0 に
                //      insert して既存 video layer の手前に合成していた — composite は
                //      top-wins なので下 = 奥になる、plan_video §4 P7)。
                let place_at =
                    fixed_dest.unwrap_or_else(|| new_import_track(song, slot, format!("{display_name} (Image)")));
                // r.md #87: セルへ落としたときは **アレンジではなくその行のセル**へ。
                let clip = Clip {
                    start_beat: next_start_beat,
                    length_beats: image_clip_length_beats,
                    content_id: i_content_id,
                    ..Clip::default()
                };
                place_imported_clip(song, place_at, cell_idx, clip);
                fixed_dest.is_none().then_some(place_at)
            })?;
            at.placed(image_clip_length_beats, new_track_id);
            report.files += 1;
        }
        // No `flush_song_sync` — image clips have no audio engine implications, the daw_audio process never sees them.
        Some(report)
    }

    /// 新しく作る Text クリップの中身 (既定の文と体裁)。アレンジ ([`Self::add_text_clip_to_track`]) とランチャーのセル
    /// ([`Self::create_text_cell`]) が共有する。クリップ名は付けない — 表示名は本文から導く (`clip_display_label`)。
    pub(super) fn new_text_content() -> common::model::ClipContent {
        common::model::ClipContent::Text(common::model::TextContent {
            text: "Title".into(),
            ..common::model::TextContent::default()
        })
    }

    /// docs/plan_text_clip_creation.md: 空きレーン右クリック → "Text クリップ" 経路。
    /// `track_id` の track の `start_beat` 位置に `ClipContent::Text` clip を 1 個追加する。
    /// 字幕は default 体裁 ("Title" / 64px / 中央横帯)。
    /// 「text トラック」 は存在せず (v16 で全 track 統一済み)、 text は他 clip と同じく
    /// 任意の track 上にタイムラインで生成する。 content / styles は inspector、 PiP rect は
    /// preview drag で編集。 clip 長は他 clip 生成 (`create_clip`) と同じ `DEFAULT_CLIP_LENGTH`。
    pub(crate) fn add_text_clip_to_track(&mut self, track_id: u32, start_beat: f64) {
        if self.cur.song_doc.song().track_by_id(track_id).is_none() {
            return;
        }
        let start_beat = start_beat.max(0.0);
        let length_beats = DEFAULT_CLIP_LENGTH;

        let Some(Some(new_clip_id)) = self.edit_song(|song| {
            let content_id = song.alloc_content(Self::new_text_content(), String::new());
            song.place_clip(track_id, Clip { start_beat, length_beats, content_id, ..Clip::default() })
        }) else {
            return;
        };

        // create_clip と同様、 生成直後の clip を選択して inspector に出す。
        // 住所は **安定 id** (`Track::id` / `Clip::id`)。 index で組むと
        // `live_clip_key` の解決に失敗して「作った直後の Text クリップが選ばれない」
        // (= inspector に本文欄が出ない) になる。
        let r = ClipKey { track_id, clip_id: new_clip_id };
        self.set_single_clip_selection(r);
        self.select_track(track_id);

        self.ui_ephemeral.status_message = "Text clip 追加".into();
    }

    /// File menu → "Import Image..." 経路。 `rfd` の native file picker
    /// (multi-select、 png/jpg/jpeg/webp/bmp/tiff/tga/gif/apng filter) を開いて、 選択
    /// された path を `action_import_image` に転送する。 OS-neutral
    /// (= image crate のみ)。
    pub(crate) fn action_open_import_image_dialog(&mut self) {
        let dialog = crate::file_filter::open_filter(
            rfd::FileDialog::new(),
            "Image",
            crate::import_image::SUPPORTED_IMAGE_EXTENSIONS,
        )
            .set_title("Import Image...");
        self.spawn_file_dialog(
            dialog,
            FileDialogMode::PickFiles,
            FileDialogKind::ImportImage,
        );
    }

    /// File menu → "Import MIDI..." 経路 (r.md #66)。`rfd` の native picker を
    /// 開いて選択 path を `action_import_midi` に転送する。起点が違うだけで
    /// 解析 / track 生成 / 配置は drag&drop と完全に同じ pipeline。
    pub(crate) fn action_open_import_midi_dialog(&mut self) {
        let dialog = crate::file_filter::open_filter(
            rfd::FileDialog::new(),
            "MIDI",
            crate::midi_import::SUPPORTED_MIDI_EXTENSIONS,
        )
            .set_title("Import MIDI...");
        self.spawn_file_dialog(dialog, FileDialogMode::PickFiles, FileDialogKind::ImportMidi);
    }

    /// MIDI (SMF) ファイルの取り込み (r.md #66、設計正本
    /// [`docs/plan_midi_import.md`](../../../docs/plan_midi_import.md))。
    ///
    /// 1. 全ファイルを解析 (`midi_import::parse_midi_bytes`)。SMF track 1 本 =
    ///    daw_01 track 1 本、1 SMF track に複数 channel が混在すれば channel 分割。
    /// 2. 曲にクリップが 1 つも無いときだけ、SMF のテンポ / 拍子を採用する
    ///    (既存クリップがある曲で BPM を変えると audio / video の実時間位置が
    ///    全部ずれるため。ユーザー確定事項)。
    /// 3. `target` が既存 track を指していれば 1 本目をその track に載せ、2 本目
    ///    以降はその直下へ挿入 (階層はアンカー track と同じ)。新規 track の drop
    ///    (`NewTrack`) は全部その位置から縦に、位置情報なしは一番下に追加 (r.md #31)。
    /// 4. clip は「content の窓」として作る: content-local 拍は SMF tick 0 起点の
    ///    まま保ち、`content_offset_beats` で音の始まる小節まで窓を進める。
    ///
    /// 解析 / ファイル I/O は `edit_song` の外で済ませ、Song 変更は 1 回の
    /// `edit_song` に閉じる (= 1 undo step、dirty / 子プロセス sync は chokepoint 任せ)。
    pub(crate) fn action_import_midi(
        &mut self,
        paths: Vec<PathBuf>,
        target: ImportTrackTarget,
        target_beat: Option<f64>,
    ) {
        let mut at = self.begin_placement(target, target_beat);
        let report = self.import_midi_files(&paths, &mut at);
        self.report_import("MIDI import", report);
    }

    /// MIDI ファイルを `at` から置く ([`Self::import_audio_files`] と同じ約束)。アレンジでは全部のファイルが同じ拍を原点に
    /// 下へ積まれ、セルでは 1 ファイルずつ次のシーンへ並ぶ (1 つのファイルの中のトラックは、同じシーンで下へ並ぶ)。
    pub(super) fn import_midi_files(&mut self, paths: &[PathBuf], at: &mut ImportPlacement) -> Option<ImportReport> {
        if at.cell_index().is_none() {
            return self.import_midi_together(paths, at);
        }
        let mut report = ImportReport::default();
        for path in paths {
            report.add(self.import_midi_together(std::slice::from_ref(path), at)?);
        }
        Some(report)
    }

    fn import_midi_together(&mut self, paths: &[PathBuf], at: &mut ImportPlacement) -> Option<ImportReport> {
        // SMPTE timing (division 負値) の SMF は tick が「秒の細分」なので、
        // 取り込み先プロジェクトのテンポで拍に直す。metrical のファイルでは使われない。
        let tempo_map = common::tempo_map::TempoMap::from_song(self.cur.song_doc.song());
        let seconds_to_beat = |s: f64| tempo_map.seconds_to_beat(s);

        let mut report = ImportReport::default();
        let mut parsed_files: Vec<(PathBuf, String, crate::midi_import::ParsedMidi)> = Vec::new();
        for path in paths {
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("MIDI")
                .to_string();
            match crate::midi_import::read_and_parse(path, &seconds_to_beat) {
                Ok(p) => parsed_files.push((path.clone(), stem, p)),
                Err(e) => report.fail(path, &e),
            }
        }
        if parsed_files.is_empty() {
            return Some(report);
        }

        // SMF tick 0 の置き場所。
        let drop_beat = at.next_start_beat;
        let cell_index = at.cell_index();
        let song_is_empty = song_has_no_clips(self.cur.song_doc.song());

        // ---- 採用するテンポ / 拍子を先に確定する (空の曲のときだけ) ----
        let adopted_time_sig = if song_is_empty {
            parsed_files[0].2.time_sig
        } else {
            None
        };
        let adopted_bpm: Option<f32> = if song_is_empty {
            parsed_files[0].2.tempo.first().map(|&(_, bpm)| bpm)
        } else {
            None
        };
        // SMPTE (絶対時刻) のファイルは「秒 → 拍」を**取り込み前の**テンポで解いている。
        // テンポを採用すると換算に使った BPM と再生 BPM が食い違い、SMPTE 経路が
        // 守ろうとした実時間位置がずれる。採用後のテンポで解き直す。
        if let Some(bpm) = adopted_bpm {
            let adopted_conv = |s: f64| s * f64::from(bpm) / 60.0;
            for (path, _, parsed) in parsed_files.iter_mut() {
                if !parsed.is_smpte {
                    continue;
                }
                match crate::midi_import::read_and_parse(path, &adopted_conv) {
                    Ok(again) => *parsed = again,
                    Err(e) => tracing::warn!(error = %e, path = %path.display(),
                        "SMPTE MIDI の再解析に失敗 (取り込み前のテンポのまま配置する)"),
                }
            }
        }
        // テンポカーブを作るのは metrical のファイルだけ。SMPTE は絶対時刻が正本で
        // tempo meta は再生タイミングの正本ではないので、曲頭 BPM だけ採用する。
        let tempo_curve: &[(f64, f32)] = if adopted_bpm.is_some() && !parsed_files[0].2.is_smpte {
            &parsed_files[0].2.tempo
        } else {
            &[]
        };
        // テンポ clip が覆うべき範囲 (= 取り込む素材の終端、content-local 拍)。
        let content_end = parsed_files
            .iter()
            .map(|(_, _, p)| p.end_beat())
            .fold(0.0_f64, f64::max);

        let mut midi = MidiTally::default();
        // 1 本目だけ既存 track に載せ、以降はその直下 (新規 track の drop なら `slot`) から 1 本ずつ下へ並べる。
        let mut anchor = at.fixed_dest;
        let mut slot = at.slot;

        self.edit_song(|song| {
            let mut song_end = 0.0_f64;
            // ---- テンポ / 拍子 ----
            if let Some(ts) = adopted_time_sig {
                song.time_sig = ts;
            }
            // 小節長 (拍) — 拍子採用後の値で計算する。
            let bar_beats = common::note_value::beats_per_bar(song.time_sig);
            if let Some(bpm) = adopted_bpm {
                song.bpm = bpm;
                midi.tempo_adopted = true;
                if tempo_curve.len() > 1 {
                    song_end = install_song_tempo_lane(song, tempo_curve, drop_beat, content_end, bar_beats);
                }
            }

            // ---- 配置 ----
            for (_, stem, parsed) in &parsed_files {
                midi.dropped_events += parsed.dropped_events;
                let windows = midi_windows(parsed, bar_beats, cell_index.is_some());
                for (ptrack, (win_start, win_end)) in parsed.tracks.iter().zip(windows) {
                    let name = midi_track_name(ptrack, stem);
                    let content_id = alloc_midi_content(song, ptrack, &name);
                    let dest = anchor.take().unwrap_or_else(|| {
                        midi.created_tracks += 1;
                        new_import_track(song, slot, name)
                    });
                    slot = TrackSlot::After(dest);
                    let clip = Clip {
                        start_beat: drop_beat + win_start,
                        length_beats: win_end - win_start,
                        content_offset_beats: win_start,
                        content_id,
                        ..Clip::default()
                    };
                    song_end = song_end.max(drop_beat + win_end);
                    // r.md #87: セルへ落としたら **アレンジではなくセル**へ置く (複数トラックも同じ列に 1 つずつ)。
                    place_imported_clip(song, dest, cell_index, clip);
                    midi.clips += 1;
                    midi.notes += ptrack.notes.len();
                    midi.lyrics_cut += ptrack.lyrics_cut;
                }
            }
            // 取り込みが曲の長さを超えたら伸ばす (後でクリップを消しても曲長は保つ)。
            // 縮めることはしない。セルは曲の時間の上に無いので、伸ばさない (テンポのレーンの分も)。
            if cell_index.is_none() {
                song.length_beats = song.length_beats.max(song_end);
            }
        })?;
        self.resize_track_peak_display();
        at.slot = slot;
        if at.fixed_dest.is_some() {
            at.cell_offset += 1;
        }
        report.files = parsed_files.len();
        report.midi = midi;
        Some(report)
    }
}

/// 曲にクリップが 1 つも無いか (= MIDI import がテンポ / 拍子を取り込んでよいか)。
/// track の clip、track automation lane の clip、song automation lane の clip を
/// すべて見る (「クリップが 1 つも無い曲」というユーザー向けの定義そのまま)。
///
/// r.md #87: **ランチャーのセルと列も「クリップ」に数える** — `Track::all_clips`
/// (= `clips` + `session_clips`) を通し、列 (`Song::scenes`) が 1 つでもあれば
/// その時点で「空でない」。アレンジを使わずセルだけで組んだ曲を「空」と誤判定
/// すると、SMF を落としただけで曲の BPM と拍子が置き換わり、全セルの Raw
/// オーディオが伸縮して `LaunchQuantize::Bars` の境界まで動く。
pub(crate) fn song_has_no_clips(song: &common::model::Song) -> bool {
    song.scenes.is_empty()
        && song.tracks.iter().all(|t| {
            t.all_clips().next().is_none()
                && t.automation_lanes.iter().all(|l| l.all_clips().next().is_none())
        })
        && song.song_lanes.iter().all(|l| l.all_clips().next().is_none())
}

/// 取り込む各トラックのクリップが見せる窓 `(頭, 終わり)` (SMF の tick 0 からの拍): 音の始まる小節から、終わる小節まで。
/// セルは撃った瞬間に揃って鳴り始めて同じ長さで回るので、全部のトラックを 1 つの窓にする (窓が違うと、トラックどうしが
/// ずれる)。
fn midi_windows(parsed: &crate::midi_import::ParsedMidi, bar_beats: f64, into_cell: bool) -> Vec<(f64, f64)> {
    let bars_of = |track: &crate::midi_import::ParsedTrack| {
        let (first, last) = track.span_beats();
        let start = (first / bar_beats).floor() * bar_beats;
        let end = ((last - 1e-9) / bar_beats).ceil() * bar_beats;
        (start, end.max(start + bar_beats))
    };
    let own: Vec<(f64, f64)> = parsed.tracks.iter().map(bars_of).collect();
    match own.iter().copied().reduce(|a, b| (a.0.min(b.0), a.1.max(b.1))) {
        Some(whole) if into_cell => vec![whole; own.len()],
        _ => own,
    }
}

/// 取り込むトラックの中身。クリップ名は歌詞が無いときだけ入れる — 明示名はクリップ表示で歌詞より優先されるので、歌詞入り
/// (.kar) では歌詞を隠してしまう (`widgets/arrangement/view_build.rs` の表示優先順位)。
fn alloc_midi_content(song: &mut common::model::Song, track: &crate::midi_import::ParsedTrack, name: &str) -> u32 {
    let content = common::model::MidiContent {
        next_note_id: track.notes.len() as u32 + 1,
        notes: track.notes.clone(),
        lyric_text: track.lyric_text.clone(),
        ..Default::default()
    };
    let name = if track.has_lyrics() { String::new() } else { name.to_string() };
    song.alloc_content(ClipContent::Midi(content), name)
}

/// import した track の表示名。SMF の TrackName meta を優先し、無ければファイル名。
/// 1 つの SMF track を channel で割った場合は ch 番号を付けて区別する。
pub(crate) fn midi_track_name(track: &crate::midi_import::ParsedTrack, stem: &str) -> String {
    let base = track.name.clone().unwrap_or_else(|| stem.to_string());
    if track.channel_split {
        format!("{base} ch{}", u16::from(track.channel) + 1)
    } else {
        base
    }
}

/// SMF の tempo breakpoint を `SongTempo` automation lane として組み、作った
/// automation clip の終端 (song 拍) を返す (`midi_export.rs` の階段近似の逆写像)。
/// SMF は step tempo なので [`AutomationCurve::Hold`] を使う。`origin_beat` は
/// SMF tick 0 を置いた song 拍、`content_end_beat` は取り込む素材の終端 (content-local)。
///
/// **clip は最後の breakpoint を厳密に内側に含む長さにする**。automation clip の
/// 範囲は半開区間 `[start, start + length)` (`common/src/automation.rs` の
/// `clip_covering`) なので、clip 長を「最後の breakpoint の拍」ぴったりにすると
/// 最後のテンポ変化が評価されず、しかも clip の外は `lane.default_value` (= 曲頭
/// BPM) に戻るため、テンポ変化が 2 点だけの普通のファイルでテンポマップが丸ごと
/// 無効になる。
fn install_song_tempo_lane(
    song: &mut common::model::Song,
    tempo: &[(f64, f32)],
    origin_beat: f64,
    content_end_beat: f64,
    bar_beats: f64,
) -> f64 {
    use common::model::{AutomationClip, AutomationContent, AutomationCurve, AutomationLane, AutomationTarget};
    let Some(&(first_beat, first_bpm)) = tempo.first() else {
        return 0.0;
    };
    let start_beat = origin_beat + first_beat;
    // 最後の breakpoint より必ず先へ伸ばし、素材の終端まで覆う
    // (半開区間なので「最後の point = clip 終端」だとその変化が効かない)。
    let last_point_beat = origin_beat + tempo.last().map_or(first_beat, |&(b, _)| b);
    let bar = bar_beats.max(1e-6);
    let end_beat = (origin_beat + content_end_beat).max(last_point_beat + bar);
    let points = tempo
        .iter()
        .map(|&(beat, bpm)| ((origin_beat + beat - start_beat).max(0.0), f64::from(bpm), AutomationCurve::Hold));
    let content = ClipContent::Automation(AutomationContent::from_points(points));
    let content_id = song.alloc_content(content, "Tempo".to_string());
    // 既に SongTempo lane があればそこへ clip を足す (lane は target ごとに 1 本)。
    let lane = if let Some(idx) = song
        .song_lanes
        .iter()
        .position(|l| l.target == AutomationTarget::SongTempo)
    {
        &mut song.song_lanes[idx]
    } else {
        let lane_id = song.alloc_song_lane_id();
        let mut lane = AutomationLane::new(AutomationTarget::SongTempo, f64::from(first_bpm));
        lane.id = lane_id;
        song.song_lanes.push(lane);
        song.song_lanes.last_mut().expect("just pushed")
    };
    // clip の外 (= 取り込み位置より前) で使われる値。新規 lane / 再利用 lane で
    // 挙動が割れないよう、どちらでも曲頭 BPM に揃える。
    lane.default_value = f64::from(first_bpm);
    lane.place_clip(AutomationClip {
        start_beat,
        length_beats: (end_beat - start_beat).max(bar),
        content_id,
        ..AutomationClip::default()
    });
    end_beat
}

/// 落とし先が既にあるトラックなら、その id。`None` = 新しいトラックを作って置く ([`ImportTrackTarget::new_track_slot`]):
/// 行の境目 / 余白への drop、位置情報なし、もう無い行、セルを置けない行 (グループ) のセル。
#[must_use]
pub(crate) fn existing_import_track(song: &common::model::Song, target: ImportTrackTarget) -> Option<u32> {
    match target {
        ImportTrackTarget::Track(id) => song.track_by_id(id).map(|t| t.id),
        ImportTrackTarget::LauncherCell { track_id, .. } => {
            let row = crate::event_launcher::LauncherRow::Track(track_id);
            crate::handler::launcher_cells::row_accepts_cells(song, row).then_some(track_id)
        }
        ImportTrackTarget::NoHint | ImportTrackTarget::NewTrack { .. } => None,
    }
}

/// `slot` に `name` のトラックを作る。返り値はその id。
pub(crate) fn new_import_track(song: &mut common::model::Song, slot: TrackSlot, name: String) -> u32 {
    let id = song.alloc_track_id();
    song.insert_track(slot, track_with(|t| (t.id, t.name) = (id, name)));
    id
}

/// 取り込んだクリップを `track_id` の行へ置く **唯一の口** (オーディオ / 画像 / 映像 / MIDI の全部が通る)。
///
/// `cell_index` (表示順の列) が `Some` なら、列を実体化してランチャーのセルとして置く (`start_beat` は捨てて 0 —
/// セルは「撃った瞬間」を原点にする契約)。置き換えは `put_session_clip` を通すので、**鳴っているセルの上に落としても
/// 主導権が新しい id へ移り、音が止まらない**。経路ごとに `clips.push` を手写しすると、その経路だけセルに落ちない。
pub(crate) fn place_imported_clip(
    song: &mut common::model::Song,
    track_id: u32,
    cell_index: Option<usize>,
    clip: Clip,
) {
    let cell_scene = cell_index.map(|i| song.ensure_scene_at(i));
    let Some(track) = song.track_by_id_mut(track_id) else {
        return;
    };
    match cell_scene {
        Some(scene_id) => {
            let clip = Clip { id: track.alloc_clip_id(), start_beat: 0.0, ..clip };
            let launch = common::model::LaunchSettings::default();
            track.put_session_clip(common::model::SessionClip { scene_id, clip, launch });
        }
        // アレンジ側は非重なり不変条件があるので `Song::place_clip` (上書き規則) を通す。
        None => {
            song.place_clip(track_id, clip);
        }
    }
}

/// セルへ落とすときの `(音の長さ, セルの長さ)` (拍)。
///
/// **セルの長さ = ループ長**なので、素材の実長 (端数拍) のままだとループが小節からずれて曲と合わない。いちばん近い小節数へ
/// 丸め、テンポに付いて来る音はその長さへ time-stretch する (`source_*_frames` は動かさないので中身は全部鳴る)。元の速さの
/// まま鳴らす短い音は伸ばさず、セルの残りは無音にする。
#[must_use]
fn fit_cell(span: &NaturalSpan, time_sig: (u8, u8)) -> (f64, f64) {
    let bars = fit_to_bars(span.length_beats, time_sig);
    if span.stretch_mode == common::model::StretchMode::Raw { (span.length_beats, bars) } else { (bars, bars) }
}

/// 素材の長さ (拍) を **いちばん近い小節数** に丸める (最低 1 小節)。
///
/// ランチャーのセルはこの長さでループするので、端数拍のままだと曲の小節と
/// ずれ続ける。丸めた長さへ time-stretch して「撃てばそのまま合う」状態にする。
#[must_use]
fn fit_to_bars(natural_beats: f64, time_sig: (u8, u8)) -> f64 {
    let bar = common::model::beats_per_bar(time_sig);
    if !natural_beats.is_finite() || natural_beats <= 0.0 || bar <= 0.0 {
        return bar.max(1.0);
    }
    let bars = (natural_beats / bar).round().max(1.0);
    bars * bar
}

/// `place_video_pair` に渡す video 側の材料。
struct VideoToPlace {
    source_id: common::model::VideoSourceId,
    duration_micros: u64,
    length_beats: f64,
    display_name: String,
}

/// `place_video_pair` に渡す対の音声 (無ければ `None`)。
struct PairedAudio {
    source_id: common::model::AudioSourceId,
    frames: u64,
    span: NaturalSpan,
}

/// video を置く行 / 列と、次に作るトラックの位置。
#[derive(Clone, Copy)]
struct VideoPlacement {
    /// drop 先の既存行。`None` = `slot` に新規 video トラック。
    dest_track: Option<u32>,
    /// 次に作るトラックの位置。既存行へ落としたときは対の音声トラックの位置
    /// (その行の直下、2 本目からは前の音声トラックの直下)。
    slot: TrackSlot,
    /// セルへの drop なら列 (表示順 index)。
    cell_idx: Option<usize>,
    start_beat: f64,
}

/// video clip を drop 先の行 (無ければ `slot` に新設した行) に置き、音声があれば対の
/// 音声 clip を **その直下に新設した行** (同じグループ階層) に置く。セルへの drop
/// では両セルを同じ長さにして位相を揃える。戻り値 = 最後に作ったトラックの id
/// (次のファイルはその直下に並べる)。
fn place_video_pair(
    song: &mut common::model::Song,
    video: &VideoToPlace,
    audio: Option<&PairedAudio>,
    placement: VideoPlacement,
) -> Option<u32> {
    use common::model::{AudioContent, AudioEvent, ClipContent, VideoContent, VideoEvent};
    let v_content_id = song.alloc_content(
        ClipContent::Video(VideoContent::of(vec![VideoEvent {
                source_id: video.source_id,
                event_start_in_clip_beats: 0.0,
                event_length_beats: video.length_beats,
                source_start_micros: 0,
                source_end_micros: video.duration_micros,
                ..VideoEvent::default()
            }])),
        video.display_name.clone(),
    );
    let video_track = placement
        .dest_track
        .unwrap_or_else(|| new_import_track(song, placement.slot, format!("{} (Video)", video.display_name)));
    let video_new = placement.dest_track.is_none().then_some(video_track);
    let clip = |length_beats, content_id| Clip {
        start_beat: placement.start_beat,
        length_beats,
        content_id,
        ..Clip::default()
    };
    place_imported_clip(song, video_track, placement.cell_idx, clip(video.length_beats, v_content_id));
    let Some(audio) = audio else {
        return video_new;
    };
    let a_content_id = song.alloc_content(
        ClipContent::Audio(AudioContent {
            events: vec![AudioEvent {
                // v29: 新規 content の単一 event = id 1。
                id: 1,
                source_id: audio.source_id,
                event_start_in_clip_beats: 0.0,
                event_length_beats: audio.span.length_beats,
                source_start_frames: 0,
                source_end_frames: audio.frames,
                stretch_mode: audio.span.stretch_mode,
                beat_markers: audio.span.markers.clone(),
                ..AudioEvent::default()
            }],
            next_event_id: 2,
        }),
        format!("{} (audio)", video.display_name),
    );
    // 対の音声トラックは video トラックの **直下** に挿し、同じグループ階層に入れる
    // (`add_track` の兄弟挿入と同じ規約)。既存行へ落としたときは `slot` がその直下
    // (2 本目からは前の音声トラックの直下)。
    let audio_slot = video_new.map_or(placement.slot, TrackSlot::After);
    let audio_track = new_import_track(song, audio_slot, format!("{} (Audio)", video.display_name));

    // セルは対で同じ長さにして位相を揃える (セルの長さ = ループ 1 周)。
    // アレンジでは各自の自然長 (従来どおり)。
    let audio_place_len =
        if placement.cell_idx.is_some() { video.length_beats } else { audio.span.length_beats };
    place_imported_clip(song, audio_track, placement.cell_idx, clip(audio_place_len, a_content_id));
    Some(audio_track)
}

/// 取り込み先の列 (表示順 index)。ランチャーのセル / 新規トラック行への drop の
/// ときだけ `Some`。`offset` は既存のセルへの drop で 2 件目以降を右の列へ送る量
/// (新規トラックは 1 件 1 行なので、呼び側が送らない = 全件同じ列)。
pub(crate) fn import_cell_index(target: ImportTrackTarget, offset: usize) -> Option<usize> {
    match target {
        ImportTrackTarget::LauncherCell { scene_index, .. } => Some(scene_index as usize + offset),
        ImportTrackTarget::NewTrack { scene_index, .. } => scene_index.map(|i| i as usize + offset),
        _ => None,
    }
}

#[cfg(test)]
mod video_import_target_tests {
    use std::path::PathBuf;

    use common::model::{ClipContent, Track};

    use crate::app_types::{ImportTrackTarget, track_with};
    use crate::test_ffmpeg::{H264_ENCODER, locate_ffmpeg, skip_reason};
    use crate::test_support::headless_app_with_data_root;

    /// 1 小節より長い 3 秒の映像 + 220Hz の音声を持つ mp4 を作る (音声が無いと対の行が生まれない)。
    fn video_with_audio(dir: &std::path::Path) -> Option<PathBuf> {
        let ffmpeg = locate_ffmpeg()?;
        let src = dir.join("clip.mp4");
        let status = std::process::Command::new(ffmpeg)
            .args([
                "-f", "lavfi", "-i", "testsrc=duration=3:size=160x120:rate=30",
                "-f", "lavfi", "-i", "sine=frequency=220:duration=3:sample_rate=48000",
                "-c:v", H264_ENCODER, "-c:a", "aac", "-pix_fmt", "yuv420p", "-shortest", "-y",
                src.to_str().unwrap(),
            ])
            .stderr(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .status()
            .ok()?;
        status.success().then_some(src)
    }

    fn kind_of(app: &crate::state::AppData, content_id: common::model::ContentId) -> &'static str {
        match app.cur.song_doc.song().clip_contents.get(&content_id) {
            Some(ClipContent::Video(_)) => "video",
            Some(ClipContent::Audio(_)) => "audio",
            _ => "other",
        }
    }

    /// 映像は実時間で進むので、対の音声も (長くても) 元の速さのまま。
    fn assert_plays_in_real_time(app: &crate::state::AppData, content_id: common::model::ContentId) {
        let events = app.cur.song_doc.song().clip_contents[&content_id].audio_events().expect("audio");
        assert!(events[0].event_length_beats > 4.0 && events[0].reads_in_real_time(), "{:?}", events[0]);
    }

    /// セルへ落とした動画は **その行のセル**になり、対の音声は直下に新しい行を作って
    /// 同じ列のセルに入る (アレンジには何も置かない)。両セルは同じ長さ。
    #[test]
    fn video_dropped_on_a_cell_lands_in_that_cell_with_audio_cell_below() {
        let dir = tempfile::tempdir().unwrap();
        let Some(src) = video_with_audio(dir.path()) else {
            eprintln!("{}", skip_reason("video_dropped_on_a_cell"));
            return;
        };
        // 未保存プロジェクトの取り込み先はテストごとの一時 root (ユーザーの import_cache ではない)。
        let mut app = headless_app_with_data_root(&dir.path().join("appdata"));
        app.cur.song_doc.replace_song(common::model::Song {
            tracks: vec![
                track_with(|t| { t.id = 10; t.name = "A".into(); }),
                track_with(|t| { t.id = 20; t.name = "B".into(); }),
            ],
            ..Default::default()
        });
        app.action_import_video(
            vec![src],
            ImportTrackTarget::LauncherCell { track_id: 10, scene_index: 2 },
            Some(4.0),
        );
        let song = app.cur.song_doc.song();
        assert_eq!(song.tracks.len(), 3, "対の音声行が 1 本増える: {}", app.ui_ephemeral.status_message);
        assert_eq!(song.tracks[0].id, 10);
        assert_eq!(song.tracks[1].name, "clip (Audio)", "音声行は video 行の直下");
        assert_eq!(song.tracks[2].id, 20);
        let cells = |t: &Track| t.session_clips.clone();
        let v = cells(&song.tracks[0]);
        let a = cells(&song.tracks[1]);
        assert_eq!(v.len(), 1, "video セル");
        assert_eq!(a.len(), 1, "audio セル");
        assert_eq!(v[0].scene_id, a[0].scene_id, "同じ列");
        assert_eq!(song.scene_index(v[0].scene_id), Some(2), "落とした列");
        assert_eq!(kind_of(&app, v[0].clip.content_id), "video");
        assert_eq!(kind_of(&app, a[0].clip.content_id), "audio");
        assert_plays_in_real_time(&app, a[0].clip.content_id);
        assert_eq!(v[0].clip.length_beats, a[0].clip.length_beats, "対のセルは同じ長さで位相を揃える");
        assert!(song.tracks.iter().all(|t| t.clips.is_empty()), "アレンジには置かない");
    }

    /// 既存トラックへ落とした動画はそのトラックのクリップになり、対の音声は直下に
    /// 新しいトラックを作って同じ拍に置く。
    #[test]
    fn video_dropped_on_a_track_places_clip_there_and_audio_track_below() {
        let dir = tempfile::tempdir().unwrap();
        let Some(src) = video_with_audio(dir.path()) else {
            eprintln!("{}", skip_reason("video_dropped_on_a_track"));
            return;
        };
        let mut app = headless_app_with_data_root(&dir.path().join("appdata"));
        app.cur.song_doc.replace_song(common::model::Song {
            tracks: vec![
                track_with(|t| { t.id = 10; t.parent_group_id = Some(99); }),
                track_with(|t| { t.id = 20; }),
            ],
            ..Default::default()
        });
        app.action_import_video(vec![src], ImportTrackTarget::Track(10), Some(4.0));
        let song = app.cur.song_doc.song();
        assert_eq!(song.tracks.len(), 3, "対の音声トラックが 1 本増える: {}", app.ui_ephemeral.status_message);
        assert_eq!(song.tracks[0].clips.len(), 1, "video clip は落とした行");
        assert_eq!(song.tracks[0].clips[0].start_beat, 4.0);
        assert_eq!(kind_of(&app, song.tracks[0].clips[0].content_id), "video");
        assert_eq!(song.tracks[1].clips.len(), 1, "audio clip は直下の新しい行");
        assert_eq!(song.tracks[1].clips[0].start_beat, 4.0);
        assert_eq!(kind_of(&app, song.tracks[1].clips[0].content_id), "audio");
        assert_plays_in_real_time(&app, song.tracks[1].clips[0].content_id);
        assert_eq!(song.tracks[1].parent_group_id, Some(99), "同じグループ階層に入る");
        assert_eq!(song.tracks[2].id, 20);
    }
}
