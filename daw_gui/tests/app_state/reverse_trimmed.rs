//! 端を縮めた音声クリップの逆再生は、見えている所だけを裏返す (隠した所の音は鳴らない)。

use common::model::{
    AudioContent, AudioEvent, AudioSource, AudioSourcePath, Clip, ClipContent, ClipKey, StretchMode, shown_indices,
};
use daw_gui::app_types::ResizeClipEntry;
use daw_gui::app::{AppData, AppEvent};

use super::support::build_app;

const SR: u32 = 48_000;
/// 8 拍 (120 BPM、1 拍 = 24000 frame)。
const FRAMES: u64 = 192_000;
const CLIP: ClipKey = ClipKey { track_id: 1, clip_id: 1 };
/// `CLIP` と同じ中身を全部見せるクリップ。
const WHOLE: ClipKey = ClipKey { track_id: 1, clip_id: 2 };

fn app(stretch_mode: StretchMode) -> AppData {
    let (mut app, _audio, _plugin, _d) = build_app();
    app.edit_song(|song| {
        song.bpm = 120.0;
        let path = AudioSourcePath::Absolute("/reverse/a.wav".into());
        let source = AudioSource { path, sample_rate: SR, channels: 1, frames: FRAMES, original_bpm: None, root_key: None };
        song.media.audio_sources.insert(1, source);
        let event = AudioEvent { id: 1, source_id: 1, event_length_beats: 8.0, source_end_frames: FRAMES, stretch_mode, ..AudioEvent::default() };
        let content_id = song.alloc_content(ClipContent::Audio(AudioContent { events: vec![event], next_event_id: 2 }), String::new());
        let clip = |id, start_beat| Clip { id, start_beat, length_beats: 8.0, content_id, ..Clip::default() };
        song.tracks[0].clips = vec![clip(CLIP.clip_id, 0.0), clip(WHOLE.clip_id, 16.0)];
        song.tracks[0].next_clip_id = 100;
    });
    app
}

fn trim(app: &mut AppData, start_beat: f64, length: f64) {
    app.handle_event(AppEvent::ResizeClips { clips: vec![ResizeClipEntry { key: CLIP, start_beat, len_beats: length }], stretch: false });
}

/// クリップに見えている片の (content の頭と終わりの拍, 読む素材の頭と終わりの拍, 逆か)。
fn shown(app: &AppData, key: ClipKey) -> Vec<(f64, f64, f64, f64, bool)> {
    let song = app.cur.song_doc.song();
    let clip = song.clip_by_key(key).expect("クリップ");
    let events = song.clip_contents[&clip.content_id].audio_events().expect("audio");
    let piece = |i: usize| {
        let e = &events[i];
        // どの片も 1 拍 = 24000 frame で読む。逆の片は、窓の終わりから。
        let (head, end) = (e.take_head_beats, e.take_head_beats + e.event_length_beats);
        #[allow(clippy::cast_precision_loss)]
        let (lo, hi) = (e.source_start_frames as f64 / 24_000.0, e.source_end_frames as f64 / 24_000.0);
        let (from, to) = if e.reversed { (hi - end, hi - head) } else { (lo + head, lo + end) };
        let at = e.event_start_in_clip_beats;
        (at, at + e.event_length_beats, from, to, e.reversed)
    };
    shown_indices(events, clip.content_window()).into_iter().map(piece).collect()
}

/// 両端を縮めてから逆再生すると、見えている拍 2〜6 の音だけが逆に鳴る。もう一度押すと元に戻り、1 回の Undo で切れ目ごと戻る。
#[test]
fn 縮めたクリップの逆再生は見えている所だけを裏返す() {
    for mode in [StretchMode::Raw, StretchMode::Stretch, StretchMode::Repitch] {
        let mut app = app(mode);
        trim(&mut app, 2.0, 4.0);
        let events = |app: &AppData| {
            let song = app.cur.song_doc.song();
            song.clip_contents[&song.clip_by_key(CLIP).expect("クリップ").content_id].audio_events().expect("audio").to_vec()
        };
        let before = events(&app);
        app.handle_event(AppEvent::ToggleClipReversed(CLIP));
        assert_eq!(shown(&app, CLIP), [(2.0, 6.0, 2.0, 6.0, true)], "{mode:?}");
        app.handle_event(AppEvent::ToggleClipReversed(CLIP));
        assert_eq!(shown(&app, CLIP), [(2.0, 6.0, 2.0, 6.0, false)], "{mode:?}: もう一度");
        app.handle_event(AppEvent::Undo);
        app.handle_event(AppEvent::Undo);
        assert_eq!(events(&app), before, "{mode:?}: 取り消し");
    }
}

/// 同じ中身を全部見せているクリップは、裏返した所だけが変わり、ほかの所はそのまま鳴る。
#[test]
fn 中身を共有するクリップの音は欠けない() {
    for mode in [StretchMode::Raw, StretchMode::Stretch] {
        let mut app = app(mode);
        trim(&mut app, 2.0, 4.0);
        app.handle_event(AppEvent::ToggleClipReversed(CLIP));
        let want = [(0.0, 2.0, 0.0, 2.0, false), (2.0, 6.0, 2.0, 6.0, true), (6.0, 8.0, 6.0, 8.0, false)];
        assert_eq!(shown(&app, WHOLE), want, "{mode:?}");
    }
}

/// Audio Editor で event を選んでいても同じ。選択は見えている片に付いていき、続けて押すと元に戻る。
#[test]
fn エディタで選んだ音も見えている所だけを裏返す() {
    let mut app = app(StretchMode::Raw);
    trim(&mut app, 2.0, 4.0);
    app.handle_event(AppEvent::OpenAudioEditor(CLIP));
    app.handle_event(AppEvent::SelectAudioEditorEvent(Some(0)));
    for reversed in [true, false] {
        app.handle_event(AppEvent::ToggleClipReversed(CLIP));
        assert_eq!(shown(&app, CLIP), [(2.0, 6.0, 2.0, 6.0, reversed)]);
    }
}

/// テンポを上げて次のクリップの頭で止まったクリップも、逆再生した所だけが鳴る (テンポを戻しても、隠れた分が順再生のまま出てこない)。
#[test]
fn テンポで止まったクリップの逆再生はテンポを戻しても順再生が混ざらない() {
    let mut app = app(StretchMode::Raw);
    app.edit_song(|song| song.tracks[0].clips[1].start_beat = 8.0);
    app.handle_event(AppEvent::SetSongBpmFromScrub(240.0));
    app.handle_event(AppEvent::ToggleClipReversed(CLIP));
    app.handle_event(AppEvent::SetSongBpmFromScrub(120.0));
    let pieces = shown(&app, CLIP);
    assert!(!pieces.is_empty() && pieces.iter().all(|p| p.4), "{pieces:?}");
}
