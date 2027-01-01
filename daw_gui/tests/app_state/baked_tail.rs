//! 焼いたクリップの減衰 tail: 窓の端で隠れていて、クリップを伸ばすと出る。 逆再生やフェードは窓の端が基準のまま。

use common::model::{AudioContent, AudioEvent, AudioSourcePath, BakedWav, Clip, ClipContent};

use daw_gui::app_types::ResizeClipEntry;
use daw_gui::app::{AppData, AppEvent};
use daw_gui::app_types::ClipKey;

use super::support;

const CLIP: ClipKey = ClipKey { track_id: 1, clip_id: 1 };
/// 120 bpm / 48 kHz の 4 拍 (96000 frame) + tail 1.5 拍 (36000 frame)。
const FRAMES: u64 = 132_000;

fn app_with_baked_clip() -> AppData {
    let (mut app, _a, _p, _d) = support::build_app();
    app.edit_song(|song| {
        song.bpm = 120.0;
        let wav = BakedWav { path: AudioSourcePath::Generated { id: 1 }, sample_rate: 48_000, frames: FRAMES };
        let (_, content) = song.add_baked_audio(wav, (0.0, 4.0), 0.0, false);
        let content_id = song.alloc_content(ClipContent::Audio(content), "baked".into());
        song.tracks[0].clips =
            vec![Clip { id: 1, start_beat: 0.0, length_beats: 4.0, content_id, ..Default::default() }];
    });
    app
}

fn event(app: &AppData) -> AudioEvent {
    let song = app.cur.song_doc.song();
    match song.content_by_key(CLIP) {
        Some(ClipContent::Audio(AudioContent { events, .. })) => events[0].clone(),
        other => panic!("audio: {other:?}"),
    }
}

fn resize(app: &mut AppData, length: f64) {
    app.handle_event(AppEvent::ResizeClips { clips: vec![ResizeClipEntry { key: CLIP, start_beat: 0.0, len_beats: length }], stretch: false });
}

#[test]
fn extending_the_clip_reveals_the_tail_and_no_more() {
    let mut app = app_with_baked_clip();
    resize(&mut app, 5.0);
    assert_eq!((event(&app).event_length_beats, event(&app).take_tail_beats), (5.0, 0.5));
    // 縮めてから一気に伸ばしても、残りの尻まで出る。
    resize(&mut app, 2.0);
    resize(&mut app, 8.0);
    let e = event(&app);
    assert!((e.event_length_beats - 5.5).abs() < 1e-9 && e.take_tail_beats.abs() < 1e-9, "{e:?}");
    assert_eq!((e.source_start_frames, e.source_end_frames), (0, FRAMES));
}

#[test]
fn reversing_a_baked_clip_reverses_only_what_is_visible() {
    let mut app = app_with_baked_clip();
    app.handle_event(AppEvent::ToggleClipReversed(CLIP));
    let e = event(&app);
    assert!(e.reversed);
    assert_eq!((e.source_start_frames, e.source_end_frames, e.event_length_beats), (0, 96_000, 4.0));
}
