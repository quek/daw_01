//! 元の速さで読む音声 (Raw と切れ目の無い Slice) は、どの編集の口を通っても、隠れた頭の素材の位置
//! (`Clip::raw_heads`) を持ち、見えている頭の素材が変わらない。

use common::audio_render::{TempoMap, event_wave_spans, source_frame_at_beat};
use common::model::{
    AudioContent, AudioEvent, AudioSource, AudioSourcePath, AutomationClip, AutomationContent, AutomationCurve,
    AutomationLane, AutomationPoint, AutomationTarget, Clip, ClipContent, ClipKey, StretchMode,
};
use daw_gui::app::{AppData, AppEvent};
use daw_gui::clipboard::{ClipboardEnvelope, ClipboardPayload};
use daw_gui::event::AudioEventTrimSide;
use daw_gui::event_clipboard::{ClipPasteDest, ClipboardEvent, PasteContent, PasteOrigin};
use daw_gui::event_range::{RangeEvent, RangeMoveMode, RowDest};
use daw_gui::event_split::{SplitAt, SplitJoinEvent, SplitSurface};

use super::support::build_app;

const TRACK: u32 = 1;
const CLIP: ClipKey = ClipKey { track_id: TRACK, clip_id: 1 };

/// 拍 0 から 8 拍の Raw (か切れ目の無い Slice) のクリップ 1 つ。テンポは拍 0〜12 が 120、その先は 80。
fn app(mode: StretchMode) -> AppData {
    let (mut app, _audio, _plugin, _d) = build_app();
    app.edit_song(|song| {
        song.bpm = 120.0;
        let path = AudioSourcePath::Absolute("/raw-heads/a.wav".into());
        song.media.audio_sources.insert(
            1,
            AudioSource { path, sample_rate: 48_000, channels: 1, frames: 2_000_000, original_bpm: None, root_key: None },
        );
        let event = AudioEvent {
            id: 1,
            source_id: 1,
            event_length_beats: 8.0,
            source_start_frames: 200_000,
            source_end_frames: 1_000_000,
            stretch_mode: mode,
            ..AudioEvent::default()
        };
        let content = ClipContent::Audio(AudioContent { events: vec![event], next_event_id: 2 });
        let content_id = song.alloc_content(content, String::new());
        song.tracks[0].clips = vec![Clip { id: 1, length_beats: 8.0, content_id, ..Clip::default() }];
        song.tracks[0].next_clip_id = 100;
        let point = |id, time_beat, value| AutomationPoint { id, time_beat, value, curve: AutomationCurve::Hold };
        let points = vec![point(1, 0.0, 120.0), point(2, 12.0, 80.0)];
        let content = ClipContent::Automation(AutomationContent { points, next_point_id: 3 });
        let content_id = song.alloc_content(content, String::new());
        let mut lane = AutomationLane { id: 1, ..AutomationLane::new(AutomationTarget::SongTempo, 120.0) };
        lane.clips.push(AutomationClip { id: 1, length_beats: 64.0, content_id, ..AutomationClip::default() });
        song.song_lanes.push(lane);
    });
    app
}

/// 見えている元の速さの event は、どれも、クリップごとに 1 つずつ錨を持つ。
fn check(app: &AppData, what: &str) {
    let song = app.cur.song_doc.song();
    let mut seen = 0;
    for clip in &song.tracks[0].clips {
        let (start, end) = clip.content_window();
        let Some(events) = song.clip_contents[&clip.content_id].audio_events() else { continue };
        for e in events.iter().filter(|e| e.event_start_in_clip_beats < end - 1e-6 && start + 1e-6 < e.event_start_in_clip_beats + e.event_length_beats) {
            seen += 1;
            assert_eq!(e.reads_in_real_time(), clip.raw_anchor(e).is_some(), "{what}: {clip:?} {e:?}");
        }
        assert!(clip.raw_heads.len() <= events.len(), "{what}: 錨が {} 個", clip.raw_heads.len());
    }
    assert!(seen > 0, "{what}");
}

/// `clip` の頭で鳴る素材。
fn head(app: &AppData, clip: &Clip) -> f64 {
    let song = app.cur.song_doc.song();
    let start = clip.content_window().0;
    let events = song.clip_contents[&clip.content_id].audio_events().expect("audio");
    let shown = |e: &&AudioEvent| e.event_start_in_clip_beats <= start + 1e-6 && start + 1e-3 < e.event_start_in_clip_beats + e.event_length_beats;
    let e = events.iter().find(shown).expect("頭に見えている片");
    let mut spans = Vec::new();
    let seen_from = start - e.event_start_in_clip_beats;
    let visible = clip.content_to_song_beat(e.event_start_in_clip_beats);
    event_wave_spans(e, 48_000, &TempoMap::from_song(song), visible, clip.raw_anchor(e), &mut spans);
    source_frame_at_beat(&spans, seen_from.max(0.0)).expect("鳴っている")
}

fn at(app: &AppData, beat: f64) -> Clip {
    let clips = &app.cur.song_doc.song().tracks[0].clips;
    clips.iter().find(|c| (c.start_beat - beat).abs() < 1e-6).unwrap_or_else(|| panic!("拍 {beat}: {clips:?}")).clone()
}

fn close(what: &str, got: f64, want: f64) {
    assert!((got - want).abs() < 40.0, "{what}: {got} / {want}");
}

fn move_range(app: &mut AppData, range: (f64, f64), delta_beats: f64, mode: RangeMoveMode) {
    let rows = vec![(TRACK, RowDest::Track(TRACK))];
    app.handle_event(AppEvent::Range(RangeEvent::Move { range, delta_beats, rows, mode, grabbed: None }));
}

#[test]
fn どの編集を通っても_隠れた頭の素材の位置を持つ() {
    for mode in [StretchMode::Raw, StretchMode::Slice] {
        let mut app = app(mode);
        check(&app, "置いた");
        let source = |beats: f64| 200_000.0 + beats * 24_000.0;

        // 範囲の移動 (割って、テンポの違う所へ)。割ってから動かすまでが 1 回の編集。
        move_range(&mut app, (3.0, 5.0), 11.0, RangeMoveMode::Move);
        check(&app, "範囲の移動");
        close("動かした片", head(&app, &at(&app, 14.0)), source(3.0));
        close("残った後ろの片", head(&app, &at(&app, 5.0)), source(5.0));
        app.handle_event(AppEvent::Undo);
        check(&app, "戻した");
        app.handle_event(AppEvent::Redo);
        check(&app, "やり直した");
        close("やり直した片", head(&app, &at(&app, 14.0)), source(3.0));

        // 複製 (中身を共有する / しない)。
        for (i, mode) in [RangeMoveMode::CopyLinked, RangeMoveMode::CopyUnique].into_iter().enumerate() {
            let to = 20.0 + 4.0 * i as f64;
            move_range(&mut app, (5.5, 7.5), to - 5.5, mode);
            check(&app, "複製");
            close("写した片", head(&app, &at(&app, to)), source(5.5));
            close("写した元", head(&app, &at(&app, 5.0)), source(5.0));
        }

        // 上書き: 前の片の頭を削る。
        move_range(&mut app, (0.0, 1.0), 5.0, RangeMoveMode::CopyUnique);
        check(&app, "上書き");
        close("頭を削られた片", head(&app, &at(&app, 6.0)), source(6.0));

        // 端の移動と、オーディオエディタの端の移動。
        app.handle_event(AppEvent::ResizeClip {
            target: ClipKey { track_id: TRACK, clip_id: at(&app, 6.0).id },
            start_beat: 6.5,
            length: 1.5,
            stretch: false,
        });
        check(&app, "左端の移動");
        close("左端を縮めた片", head(&app, &at(&app, 6.5)), source(6.5));
        app.handle_event(AppEvent::SetAudioEventTrim { clip: CLIP, event_idx: 0, side: AudioEventTrimSide::Left, delta_beats: 0.5 });
        check(&app, "event の左端");

        // 曲のテンポと、写像を変える編集。
        app.handle_event(AppEvent::SetSongBpmFromScrub(97.0));
        check(&app, "曲のテンポ");
        app.handle_event(AppEvent::SetClipPitchSemitones { targets: vec![CLIP], semitones: 5.0 });
        check(&app, "移調");
        app.handle_event(AppEvent::ToggleClipReversed(CLIP));
        check(&app, "逆再生");
        for _ in 0..4 {
            app.handle_event(AppEvent::Undo);
            check(&app, "続けて戻した");
        }
    }
}

#[test]
fn 割って_クロスフェードを掛けて_テンポの違う所へ貼っても_頭の素材は変わらない() {
    let mut app = app(StretchMode::Raw);
    app.cur.view.arrange_snap_choice = 0; // 2 拍
    app.cur.view.arrange_snap_enabled = true;
    app.cur.peph.arrangement_hover_clip = Some(CLIP);
    app.handle_event(AppEvent::SplitJoin(SplitJoinEvent::Split { surface: SplitSurface::Clips, at: SplitAt::Grid }));
    app.cur.peph.arrangement_hover_clip = None;
    check(&app, "分割");
    let want: Vec<f64> = [0.0, 2.0, 4.0, 6.0].iter().map(|&b| head(&app, &at(&app, b))).collect();
    for (i, w) in want.iter().enumerate() {
        close("分割の片", *w, 200_000.0 + 48_000.0 * i as f64);
    }

    let key = |app: &AppData, beat| ClipKey { track_id: TRACK, clip_id: at(app, beat).id };
    let (a, b) = (key(&app, 0.0), key(&app, 2.0));
    app.handle_event(AppEvent::SelectClip { target: a, additive: false });
    app.handle_event(AppEvent::SelectClip { target: b, additive: true });
    app.handle_event(AppEvent::AutoCrossfadeSelectedClips);
    assert!(app.cur.song_doc.song().clip_by_key(b).expect("片").xfade_lead_beats > 0.0, "前提: クロスフェードが掛かる");
    check(&app, "クロスフェード");
    close("クロスフェードの後ろの片", head(&app, &at(&app, 2.0)), want[1]);

    // コピーして、テンポの違う所へ貼る。
    app.handle_event(AppEvent::SelectClip { target: b, additive: false });
    let (json, _) = app.copy_time_selection_clip().expect("コピーできる");
    let env = ClipboardEnvelope::from_json(&json).expect("写し");
    let ClipboardPayload::Clips(clips) = env.payload else { panic!("クリップの写し") };
    let content = PasteContent::Clips {
        clips,
        automation: env.automation,
        source_project_id: env.source_project_id,
        media: env.media,
        dest: ClipPasteDest::Track(TRACK),
        at: 30.0,
    };
    app.handle_event(AppEvent::Clipboard(ClipboardEvent::Paste { content, origin: PasteOrigin::Clipboard }));
    check(&app, "貼り付け");
    close("貼った片", head(&app, &at(&app, 30.0)), want[1]);
}

/// クリップ全体の写し。
fn copied(app: &mut AppData, beat: f64) -> ClipboardEnvelope {
    let key = ClipKey { track_id: TRACK, clip_id: at(app, beat).id };
    app.handle_event(AppEvent::SelectClip { target: key, additive: false });
    let (json, _) = app.copy_time_selection_clip().expect("コピーできる");
    ClipboardEnvelope::from_json(&json).expect("写し")
}

fn paste(app: &mut AppData, env: ClipboardEnvelope, same_song: bool, beat: f64) {
    let source_project_id = if same_song { app.cur.song_doc.song().project_id } else { 0 };
    let content = match env.payload {
        ClipboardPayload::Clips(clips) => PasteContent::Clips {
            clips,
            automation: env.automation,
            source_project_id,
            media: env.media,
            dest: ClipPasteDest::Track(TRACK),
            at: beat,
        },
        ClipboardPayload::Tracks(payload) => PasteContent::Tracks { payload, source_project_id, media: env.media, above: TRACK },
        other => panic!("{other:?}"),
    };
    app.handle_event(AppEvent::Clipboard(ClipboardEvent::Paste { content, origin: PasteOrigin::Clipboard }));
}

/// 写した後に元の中身を編集してから貼ると、共有した今の中身を、今の中身の読み方で鳴らす。
#[test]
fn 写した後に編集した中身を貼っても_写した時の位置を当てはめない() {
    // 貼った頭 (拍 2) で鳴るはずの素材 = 位置 + 貼った所での拍数。
    type Edit = fn(&mut AudioEvent);
    let edits: [(&str, Edit, f64, f64); 4] = [
        ("編集しない", |_| (), 248_000.0, 0.0),
        // 1 拍遅らせた event は、1 拍ぶん手前を鳴らす。
        ("動かす", |e| e.event_start_in_clip_beats = 1.0, 248_000.0, -1.0),
        ("逆再生", |e| e.reversed = true, 1_000_000.0, -2.0),
        ("素材の範囲", |e| (e.event_start_in_clip_beats, e.source_start_frames) = (1.0, 500_000), 500_000.0, 1.0),
    ];
    for (what, edit, from, beats) in edits {
        // クリップは 80 BPM の所へ、トラックは元の 120 BPM の拍に入る。
        for (whole_track, frames_per_beat) in [(false, 36_000.0), (true, 24_000.0)] {
            let mut app = app(StretchMode::Raw);
            app.edit_song(|song| {
                song.trim_clip(CLIP, |c| (c.start_beat, c.length_beats, c.content_offset_beats) = (2.0, 6.0, 2.0));
            });
            let env = if whole_track {
                app.copy_tracks(vec![TRACK]);
                ClipboardEnvelope::from_json(&app.ui_ephemeral.pending_clipboard_write.take().expect("写し")).expect("写し")
            } else {
                copied(&mut app, 2.0)
            };
            app.edit_song(|song| {
                let content_id = song.tracks[0].clips[0].content_id;
                let Some(ClipContent::Audio(a)) = song.clip_contents.get_mut(&content_id) else { panic!("audio") };
                edit(&mut a.events[0]);
            });
            paste(&mut app, env, true, 30.0);
            let song = app.cur.song_doc.song();
            let pasted = if whole_track {
                let track = song.tracks.iter().find(|t| t.id != TRACK && !t.clips.is_empty()).expect("貼ったトラック");
                track.clips[0].clone()
            } else {
                at(&app, 30.0)
            };
            assert_eq!(pasted.content_id, song.track_by_id(TRACK).expect("元").clips[0].content_id, "前提: 中身を共有する");
            close(&format!("{what} トラック {whole_track}"), head(&app, &pasted), from + beats * frames_per_beat);
        }
    }
}

/// 割った片の並ぶトラックを、テンポの違う曲へ貼っても、継ぎ目で素材が飛ばない。
#[test]
fn テンポの違う曲へ貼ったトラックは_継ぎ目で飛ばない() {
    let mut from = app(StretchMode::Raw);
    from.edit_song(|song| {
        song.split_clip(CLIP, &[4.0]);
    });
    from.copy_tracks(vec![TRACK]);
    let env = ClipboardEnvelope::from_json(&from.ui_ephemeral.pending_clipboard_write.take().expect("写し")).expect("写し");
    let mut to = app(StretchMode::Raw);
    to.edit_song(|song| {
        song.tracks[0].clips.clear();
        song.song_lanes.clear();
        song.bpm = 60.0;
    });
    paste(&mut to, env, false, 0.0);
    let song = to.cur.song_doc.song();
    let track = song.tracks.iter().find(|t| t.id != TRACK && t.clips.len() == 2).expect("貼ったトラック");
    let back = track.clips.iter().find(|c| (c.start_beat - 4.0).abs() < 1e-6).expect("後ろの片").clone();
    close("60 BPM の 4 拍後", head(&to, &back), 200_000.0 + 4.0 * 48_000.0);
}

const VIDEO: u32 = 2;

/// [`app`] に、同じ拍の映像のクリップ (素材は 5 秒から) を持つトラックを足す。
fn with_video(mode: StretchMode) -> AppData {
    use common::model::{Track, VideoContent, VideoEvent, VideoSource, VideoSourcePath};
    let mut app = app(mode);
    app.edit_song(|song| {
        song.media.video_sources.insert(
            1,
            VideoSource {
                path: VideoSourcePath::Absolute("/raw-heads/v.mp4".into()),
                width: 320,
                height: 240,
                framerate: 30.0,
                duration_micros: 60_000_000,
                codec: "h264".into(),
                audio_source_id: None,
            },
        );
        let event = VideoEvent { source_id: 1, event_length_beats: 8.0, source_start_micros: 5_000_000, source_end_micros: 60_000_000, ..VideoEvent::default() };
        let content_id = song.alloc_content(ClipContent::Video(VideoContent::of(vec![event])), String::new());
        song.tracks.push(Track {
            id: VIDEO,
            clips: vec![Clip { id: 1, length_beats: 8.0, content_id, ..Clip::default() }],
            next_clip_id: 100,
            ..Track::default()
        });
        song.ids.next_track_id = 10;
        song.scenes = vec![common::model::Scene::new(1)];
        song.ids.next_scene_id = 2;
    });
    app
}

/// 曲の拍 `beat` に映る素材の時刻 (秒)。
fn shown(app: &AppData, beat: f64) -> Option<f64> {
    use daw_gui::{launcher_time::RowTimeline, video_playback::VideoPlaybackEngine};
    let active = VideoPlaybackEngine::active_sources_at(app.cur.song_doc.song(), &RowTimeline::preview(beat));
    active.first().map(|f| f.source_micros as f64 / 1e6)
}

/// 割った映像の片をテンポの違う所へ運んでから結合しても、どの拍のコマも変わらない。動かしていなければ、元の 1 つに戻る。
#[test]
fn 映像を結合しても_映るコマは変わらない() {
    for moved in [false, true] {
        let mut app = with_video(StretchMode::Raw);
        app.edit_song(|song| {
            let back = song.split_clip(ClipKey { track_id: VIDEO, clip_id: 1 }, &[4.0])[1];
            if moved {
                song.clip_by_key_mut(back).expect("片").start_beat = 14.0;
            }
        });
        let beats: Vec<f64> = (0..72).map(|i| f64::from(i) * 0.25 + 0.01).collect();
        let before: Vec<Option<f64>> = beats.iter().map(|&b| shown(&app, b)).collect();
        assert!(before.iter().flatten().count() >= 32, "前提: 映っている");
        app.cur.selection.time = Some(common::model::TimeSelection {
            start_beat: 0.0,
            end_beat: 18.0,
            lanes: vec![common::model::LaneRef::Track(VIDEO)],
        });
        app.handle_event(AppEvent::SplitJoin(SplitJoinEvent::Join { surface: SplitSurface::Clips }));
        let song = app.cur.song_doc.song();
        let [clip] = &song.tracks[1].clips[..] else { panic!("1 つになる: {:?}", song.tracks[1].clips) };
        let events = song.clip_contents[&clip.content_id].video_events().expect("video");
        assert_eq!(events.len(), if moved { 2 } else { 1 });
        for (&beat, was) in beats.iter().zip(before) {
            match (shown(&app, beat), was) {
                (Some(now), Some(was)) => assert!((now - was).abs() < 1e-3, "動かした {moved} 拍 {beat}: {was} → {now}"),
                (now, was) => assert_eq!(now, was, "動かした {moved} 拍 {beat}"),
            }
        }
    }
}

/// テンポの違う所へ運んだ片の一部をセルへ切り出しても、見えていた頭の素材から始まる (移しても写しても、音声も映像も、移調していても)。
#[test]
fn セルへ切り出しても_頭の素材は変わらない() {
    use daw_gui::event_launcher::{ArrangementClipRef, ClipToCellDrop, LauncherDropMode, LauncherEvent, LauncherRow};
    for mode in [LauncherDropMode::Move, LauncherDropMode::CopyLinked, LauncherDropMode::CopyIndependent] {
        for semitones in [0.0_f32, 12.0] {
            let mut app = with_video(StretchMode::Raw);
            app.edit_song(|song| {
                for track_id in [TRACK, VIDEO] {
                    let back = song.split_clip(ClipKey { track_id, clip_id: 1 }, &[4.0])[1];
                    song.clip_by_key_mut(back).expect("片").start_beat = 20.0;
                }
            });
            app.edit_song(|song| {
                let back = song.tracks[0].clips.iter().find(|c| c.start_beat == 20.0).expect("片");
                let key = ClipKey { clip_id: back.id, ..CLIP };
                let shown = common::model::shown_indices(song.clip_contents[&back.content_id].audio_events().expect("audio"), back.content_window());
                song.remap_audio_events(&[(key, shown)], |_| true, |e| e.pitch_semitones = semitones);
            });
            let drops = [(0, TRACK), (1, VIDEO)].map(|(i, track_id)| {
                let back = app.cur.song_doc.song().tracks[i].clips.iter().find(|c| c.start_beat == 20.0).expect("片");
                ClipToCellDrop {
                    from: ArrangementClipRef::Track(ClipKey { track_id, clip_id: back.id }),
                    span: (21.0, 23.0),
                    to_row: LauncherRow::Track(track_id),
                    to_scene_index: 0,
                }
            });
            app.handle_event(AppEvent::Launcher(LauncherEvent::DropClipsToCells { drops: drops.to_vec(), mode }));
            let song = app.cur.song_doc.song();
            let what = format!("{mode:?} {semitones}");
            // 拍 4 まで 120 BPM で 2 秒、拍 20 から 80 BPM で 1 拍 (0.75 秒。移調した音は 2 倍進む)。
            let speed = if semitones == 0.0 { 1.0 } else { 2.0 };
            let audio = song.tracks[0].session_clips[0].clip.clone();
            close(&what, head(&app, &audio), 200_000.0 + 96_000.0 + 36_000.0 * speed);
            let video = &song.tracks[1].session_clips[0].clip;
            let start = video.content_window().0;
            let events = song.clip_contents[&video.content_id].video_events().expect("video");
            let e = events.iter().find(|e| (e.event_start_in_clip_beats..e.event_start_in_clip_beats + e.event_length_beats).contains(&(start + 1e-6)));
            // 頭のコマは錨そのもの (流れた時間は 0)。
            let micros = video.video_micros(e.expect("見えている片"), &|beat| start - beat);
            assert!(micros.abs_diff(7_750_000) < 50, "{what}: {micros}");
        }
    }
}

/// 割った片を写した後に元を移調してから貼っても、写した時に見えていた頭の素材から鳴る (クリップ・トラック・時間)。
#[test]
fn 写した後に移調した片を貼っても_頭の素材は変わらない() {
    for semitones in [-12.0_f32, 7.0, 12.0] {
        for way in ["クリップ", "トラック", "時間"] {
            let mut app = app(StretchMode::Raw);
            app.edit_song(|song| {
                song.split_clip(CLIP, &[4.0]);
            });
            let time = app.cur.song_doc.song().copy_time_range(4.0, 8.0);
            let env = match way {
                "クリップ" => Some(copied(&mut app, 4.0)),
                "トラック" => {
                    app.copy_tracks(vec![TRACK]);
                    Some(ClipboardEnvelope::from_json(&app.ui_ephemeral.pending_clipboard_write.take().expect("写し")).expect("写し"))
                }
                _ => None,
            };
            let back = at(&app, 4.0);
            let shown = common::model::shown_indices(
                app.cur.song_doc.song().clip_contents[&back.content_id].audio_events().expect("audio"),
                back.content_window(),
            );
            app.edit_song(|song| {
                song.remap_audio_events(&[(ClipKey { clip_id: back.id, ..CLIP }, shown)], |_| true, |e| e.pitch_semitones = semitones);
            });
            close("元", head(&app, &at(&app, 4.0)), 296_000.0);
            match env {
                Some(env) => paste(&mut app, env, true, 30.0),
                None => {
                    app.edit_song(|song| {
                        song.paste_time_range(30.0, &time.expect("写し"));
                    });
                }
            }
            let song = app.cur.song_doc.song();
            let pasted = if way == "トラック" {
                let track = song.tracks.iter().find(|t| t.id != TRACK && t.clips.len() == 2).expect("貼ったトラック");
                track.clips.iter().find(|c| (c.start_beat - 4.0).abs() < 1e-6).expect("後ろの片").clone()
            } else {
                at(&app, 30.0)
            };
            close(&format!("{way} {semitones}"), head(&app, &pasted), 296_000.0);
        }
    }
}

/// 割った後ろの片を移調して消し、前のクリップの右端を伸ばして現しても、割り口の素材から移調して鳴る。
#[test]
fn 移調した隣の片を伸ばして現しても_割り口の素材から鳴る() {
    for semitones in [-12.0_f32, 7.0, 12.0] {
        let mut app = app(StretchMode::Raw);
        app.edit_song(|song| {
            song.split_clip(CLIP, &[4.0]);
        });
        let back = at(&app, 4.0);
        app.edit_song(|song| {
            let shown = common::model::shown_indices(song.clip_contents[&back.content_id].audio_events().expect("audio"), back.content_window());
            song.remap_audio_events(&[(ClipKey { clip_id: back.id, ..CLIP }, shown)], |_| true, |e| e.pitch_semitones = semitones);
        });
        app.edit_song(|song| song.tracks[0].clips.retain(|c| c.id != back.id));
        app.edit_song(|song| {
            song.trim_clip(CLIP, |c| c.length_beats = 8.0);
        });
        let song = app.cur.song_doc.song();
        let clip = &song.tracks[0].clips[0];
        let e = song.clip_contents[&clip.content_id].audio_events().expect("audio").iter().find(|e| e.event_start_in_clip_beats == 4.0).expect("現れた片");
        let mut spans = Vec::new();
        event_wave_spans(e, 48_000, &TempoMap::from_song(song), 4.0, clip.raw_anchor(e), &mut spans);
        let speed = 2.0_f64.powf(f64::from(semitones) / 12.0);
        for beat in [0.0, 1.0, 1.9] {
            close(&format!("{semitones} 拍 {beat}"), source_frame_at_beat(&spans, beat).expect("鳴っている"), 296_000.0 + beat * 24_000.0 * speed);
        }
    }
}

/// 別の曲へ貼ると素材の id が替わるが、片の頭の素材は変わらない (クリップ・セル・トラックのどれで貼っても)。
#[test]
fn 素材の_id_が替わる曲へ貼っても_頭の素材は変わらない() {
    use daw_gui::event_launcher::{
        ArrangementClipRef, ClipToCellDrop, LauncherCellKey, LauncherDropMode, LauncherEvent, LauncherPane, LauncherRow,
    };
    use daw_gui::state::LauncherFocus;
    use daw_gui::widgets::select_modifier::SelectModifier;
    let row = LauncherRow::Track(TRACK);
    let mut from = app(StretchMode::Raw);
    from.edit_song(|song| {
        song.split_clip(CLIP, &[4.0]);
        // 前の片が並んでいると、貼った先のテンポでその続きから鳴る。
        song.tracks[0].clips.retain(|c| c.id != CLIP.clip_id);
    });
    let back = ClipKey { track_id: TRACK, clip_id: at(&from, 4.0).id };
    let want = head(&from, &at(&from, 4.0));
    let clips = copied(&mut from, 4.0);
    from.copy_tracks(vec![TRACK]);
    let tracks = ClipboardEnvelope::from_json(&from.ui_ephemeral.pending_clipboard_write.take().expect("写し")).expect("写し");
    let drop = ClipToCellDrop { from: ArrangementClipRef::Track(back), span: (4.0, 8.0), to_row: row, to_scene_index: 0 };
    from.handle_event(AppEvent::Launcher(LauncherEvent::DropClipsToCells { drops: vec![drop], mode: LauncherDropMode::CopyLinked }));
    let clip_id = from.cur.song_doc.song().tracks[0].session_clips[0].clip.id;
    let cell = LauncherCellKey::Track(ClipKey { track_id: TRACK, clip_id });
    let modifier = SelectModifier::Single;
    from.handle_event(AppEvent::Launcher(LauncherEvent::SelectCell { cell, modifier, pane: LauncherPane::Band }));
    let cells = ClipboardEnvelope::from_json(&from.copy_launcher_cells_clip().expect("写せる").0).expect("写し");

    let other = || {
        let mut to = app(StretchMode::Raw);
        to.edit_song(|song| {
            // 同じ id は別の素材。
            song.media.audio_sources.get_mut(&1).expect("素材").path = AudioSourcePath::Absolute("/raw-heads/b.wav".into());
            song.ids.next_audio_source_id = 2;
            song.tracks[0].clips.clear();
            song.song_lanes.clear();
            song.bpm = 90.0;
        });
        to
    };
    let check_head = |app: &AppData, what: &str, clip: &Clip| {
        let song = app.cur.song_doc.song();
        assert_ne!(song.clip_contents[&clip.content_id].audio_events().expect("audio")[0].source_id, 1, "前提: {what} の素材の id が替わる");
        close(what, head(app, clip), want);
    };

    let mut to = other();
    paste(&mut to, clips, false, 30.0);
    check_head(&to, "クリップ", &at(&to, 30.0));

    let mut to = other();
    paste(&mut to, tracks, false, 0.0);
    let song = to.cur.song_doc.song();
    let track = song.tracks.iter().find(|t| t.id != TRACK && !t.clips.is_empty()).expect("貼ったトラック");
    check_head(&to, "トラック", track.clips.iter().find(|c| (c.start_beat - 4.0).abs() < 1e-6).expect("後ろの片"));

    let mut to = other();
    let ClipboardPayload::LauncherCells(payload) = cells.payload else { panic!("セルの写し") };
    to.paste_launcher_cells(payload, 0, LauncherFocus { row, scene_index: 0 }, &cells.media);
    check_head(&to, "セル", &to.cur.song_doc.song().tracks[0].session_clips[0].clip.clone());
}

/// 写してから曲のテンポを変えて貼ると、同じ中身を見せている元のクリップ・セルと同じ窓・同じ頭になる。
#[test]
fn 写した後に_bpm_を変えて貼っても_元と同じ長さと頭になる() {
    use daw_gui::event_launcher::{
        ArrangementClipRef, ClipToCellDrop, LauncherCellKey, LauncherDropMode, LauncherEvent, LauncherPane, LauncherRow,
    };
    use daw_gui::state::LauncherFocus;
    use daw_gui::widgets::select_modifier::SelectModifier;
    let row = LauncherRow::Track(TRACK);
    for bpm in [60.0, 97.0, 240.0] {
        let mut app = app(StretchMode::Raw);
        app.edit_song(|song| {
            song.song_lanes.clear();
            song.split_clip(CLIP, &[4.0]);
        });
        let back = ClipKey { track_id: TRACK, clip_id: at(&app, 4.0).id };
        let clip = copied(&mut app, 4.0);
        app.copy_tracks(vec![TRACK]);
        let track = ClipboardEnvelope::from_json(&app.ui_ephemeral.pending_clipboard_write.take().expect("写し")).expect("写し");
        let time = app.cur.song_doc.song().copy_time_range(0.0, 8.0).expect("写し");
        let drop = ClipToCellDrop { from: ArrangementClipRef::Track(back), span: (4.0, 8.0), to_row: row, to_scene_index: 0 };
        app.handle_event(AppEvent::Launcher(LauncherEvent::DropClipsToCells { drops: vec![drop], mode: LauncherDropMode::CopyLinked }));
        let clip_id = app.cur.song_doc.song().tracks[0].session_clips[0].clip.id;
        let cell = LauncherCellKey::Track(ClipKey { track_id: TRACK, clip_id });
        app.handle_event(AppEvent::Launcher(LauncherEvent::SelectCell { cell, modifier: SelectModifier::Single, pane: LauncherPane::Band }));
        let cells = ClipboardEnvelope::from_json(&app.copy_launcher_cells_clip().expect("写せる").0).expect("写し");

        app.handle_event(AppEvent::SetSongBpmFromScrub(bpm));
        let assert_same = |app: &AppData, what: &str, got: &Clip, want: &Clip| {
            assert_eq!(got.content_id, want.content_id, "前提: {what} は中身を共有する");
            let window = |c: &Clip| (c.length_beats, c.content_offset_beats);
            let ((l, o), (want_l, want_o)) = (window(got), window(want));
            assert!((l - want_l).abs() < 1e-6 && (o - want_o).abs() < 1e-6, "{what} {bpm} BPM: {:?} / {:?}", (l, o), (want_l, want_o));
            close(&format!("{what} {bpm} BPM"), head(app, got), head(app, want));
        };
        let (front, back) = (at(&app, 0.0), at(&app, 4.0));
        close("前提: 元の後ろの片", head(&app, &back), 296_000.0);

        paste(&mut app, clip, true, 40.0);
        assert_same(&app, "クリップ", &at(&app, 40.0), &back);

        app.edit_song(|song| song.paste_time_range(80.0, &time));
        assert_same(&app, "時間の前の片", &at(&app, 80.0), &front);
        // 空けた時間 (写した範囲の長さ) からは、はみ出さない。
        let want = Clip { length_beats: back.length_beats.min(4.0), ..back.clone() };
        assert_same(&app, "時間の後ろの片", &at(&app, 84.0), &want);

        let ClipboardPayload::LauncherCells(payload) = cells.payload else { panic!("セルの写し") };
        let pid = app.cur.song_doc.song().project_id;
        app.paste_launcher_cells(payload, pid, LauncherFocus { row, scene_index: 1 }, &cells.media);
        let of = |i: usize| app.cur.song_doc.song().tracks[0].session_clips[i].clip.clone();
        assert_same(&app, "セル", &of(1), &of(0));

        // 新しいトラックは上に入る。
        paste(&mut app, track, true, 0.0);
        let song = app.cur.song_doc.song();
        let pasted = song.tracks.iter().find(|t| t.id != TRACK && t.clips.len() == 2).expect("貼ったトラック");
        for want in [&front, &back] {
            let got = pasted.clips.iter().find(|c| (c.start_beat - want.start_beat).abs() < 1e-6).expect("片");
            assert_same(&app, "トラック", got, want);
        }
    }
}
