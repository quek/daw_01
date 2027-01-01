//! 画像 / 映像クリップの端を外へ伸ばすと、伸ばした分にも絵が映る。もともと空いていた所は空いたままで、アニメーション画像は
//! どの編集をしても、もともと映っていた拍に同じコマが映る。
//!
//! 端の fade は、絵も音も見えている端に付く。

use common::model::{
    AudioContent, AudioEvent, AudioSource, AudioSourcePath, AutomationTarget, ClipContent, FadeEdge, ImageBuiltinParam, ImageContent, ImageEvent, LaneRef, TextContent, VideoContent, VideoEvent,
    sanitize_audio_events,
};
use daw_gui::app_types::ResizeClipEntry;
use daw_gui::app::{AppData, AppEvent, ClipEventRef};
use daw_gui::event_audio_editor::AudioEditorEvent;
use daw_gui::event::AudioEventTrimSide;
use daw_gui::event_launcher::{LauncherCellKey, LauncherEvent, LauncherRow};
use daw_gui::image_compose::active_image_sources_at;
use daw_gui::launcher_time::RowTimeline;
use daw_gui::state::inspector_view::ClipBandKind;
use daw_gui::video_playback::VideoPlaybackEngine;

use super::support::{app_with_clips, clip_key as key, join_range, select_range, split_clip};

fn image(len: f64) -> ClipContent {
    faded_image(len, 0.0)
}

/// 頭と尻に `fade` 拍の fade が付いた画像。
fn faded_image(len: f64, fade: f64) -> ClipContent {
    ClipContent::Image(ImageContent {
        events: vec![ImageEvent {
            source_id: 1,
            event_length_beats: len,
            fade_in_beats: fade,
            fade_out_beats: fade,
            ..ImageEvent::default()
        }],
    })
}

fn resize(app: &mut AppData, clip_id: u32, start_beat: f64, end_beat: f64) {
    app.handle_event(AppEvent::ResizeClips { clips: vec![ResizeClipEntry { key: key(clip_id), start_beat, len_beats: end_beat - start_beat }], stretch: false });
}

/// 拍 `beat` に映っている画像の、アニメーションの経過秒 (映っていなければ空)。
fn anim_secs(app: &AppData, beat: f64) -> Vec<f64> {
    let song = app.cur.song_doc.song();
    let frames = active_image_sources_at(song, &RowTimeline::preview(beat), Default::default(), None);
    frames.iter().map(|f| f.anim_secs).collect()
}

/// 拍 `beat` に映っている画像の濃さ (映っていなければ 0)。
fn alpha(app: &AppData, beat: f64) -> f32 {
    let song = app.cur.song_doc.song();
    let frames = active_image_sources_at(song, &RowTimeline::preview(beat), Default::default(), None);
    frames.first().map_or(0.0, |f| f.alpha)
}

/// 1 本目のクリップの中身を 2 本目にも見せる (リンク)。
fn link(app: &mut AppData) {
    app.edit_song(|song| {
        let clips = &mut song.tracks[0].clips;
        clips[1].content_id = clips[0].content_id;
    });
}

fn linked(app: &AppData) -> bool {
    let clips = &app.cur.song_doc.song().tracks[0].clips;
    clips[0].content_id == clips[1].content_id
}

#[test]
fn 画像の端を外へ伸ばすと伸ばした分にも映り_コマの位置は動かない() {
    let mut app = app_with_clips(vec![(8.0, 4.0, image(4.0))]);
    assert_eq!(anim_secs(&app, 10.0), [1.0]);

    resize(&mut app, 1, 6.0, 12.0);
    assert_eq!(anim_secs(&app, 6.0), [-1.0], "伸ばした分は、頭から逆にたどった続き");
    assert_eq!(anim_secs(&app, 10.0), [1.0], "もともと映っていた所のコマは同じ");
    resize(&mut app, 1, 6.0, 14.0);
    assert_eq!(anim_secs(&app, 13.5), [2.75]);

    // 縮めて戻しても、伸ばす前と同じ。
    resize(&mut app, 1, 8.0, 12.0);
    assert_eq!([anim_secs(&app, 7.0), anim_secs(&app, 8.0), anim_secs(&app, 12.0)], [vec![], vec![0.0], vec![]]);
}

#[test]
fn 映像の頭より前へ伸ばした分は最初のコマで止まる() {
    let event = VideoEvent { source_id: 1, event_length_beats: 4.0, source_end_micros: 2_000_000, ..VideoEvent::default() };
    let mut app = app_with_clips(vec![(8.0, 4.0, ClipContent::Video(VideoContent::of(vec![event])))]);
    resize(&mut app, 1, 4.0, 16.0);
    let micros = |beat: f64| -> Vec<u64> {
        let frames = VideoPlaybackEngine::active_sources_at(app.cur.song_doc.song(), &RowTimeline::preview(beat));
        frames.iter().map(|f| f.source_micros).collect()
    };
    assert_eq!([micros(4.0), micros(8.0), micros(10.0)], [[0], [0], [1_000_000]]);
    assert_eq!(micros(15.0), [2_000_000], "尻より後ろは最後のコマ");
}

#[test]
fn 分割したアニメーション画像は続きのコマから映る() {
    let mut app = app_with_clips(vec![(0.0, 8.0, image(8.0))]);
    split_clip(&mut app, 1, 3.0);
    assert_eq!(app.cur.song_doc.song().tracks[0].clips.len(), 2);
    for (beat, secs) in [(1.0, 0.5), (3.0, 1.5), (4.5, 2.25), (7.0, 3.5)] {
        assert_eq!(anim_secs(&app, beat), [secs], "拍 {beat}");
    }
}

#[test]
fn 空いていた所は_つないで端を動かしても空いたまま() {
    let mut app = app_with_clips(vec![(2.0, 2.0, image(2.0)), (6.0, 2.0, image(2.0))]);
    select_range(&mut app, 0.0, 10.0);
    join_range(&mut app);
    let clips = &app.cur.song_doc.song().tracks[0].clips;
    assert_eq!(clips.iter().map(|c| (c.start_beat, c.length_beats)).collect::<Vec<_>>(), [(0.0, 10.0)]);
    let id = clips[0].id;
    let shown = |app: &AppData| [1.0, 3.0, 5.0, 7.0, 9.0].map(|beat| anim_secs(app, beat).len());
    assert_eq!(shown(&app), [0, 1, 0, 1, 0]);

    resize(&mut app, id, 0.0, 12.0);
    assert_eq!(shown(&app), [0, 1, 0, 1, 0]);
    assert!(anim_secs(&app, 11.0).is_empty(), "空いていた端の先も空いたまま");
}

/// 端に付いた fade は、伸ばしても縮めても長さを保って端と一緒に動く。
#[test]
fn 端の_fade_は端と一緒に動く() {
    let mut app = app_with_clips(vec![(8.0, 4.0, faded_image(4.0, 1.0))]);
    let half = alpha(&app, 8.5);
    assert!(half > 0.0 && half < 1.0, "{half}");
    for (start, end) in [(6.0, 14.0), (8.0, 12.0), (9.0, 11.0), (7.0, 15.0)] {
        resize(&mut app, 1, start, end);
        let at = [start + 0.5, start + 1.0, end - 1.0, end - 0.5].map(|beat| alpha(&app, beat));
        assert_eq!(at, [half, 1.0, 1.0, half], "{start}..{end}");
        assert_eq!([alpha(&app, start - 0.01), alpha(&app, end)], [0.0, 0.0], "{start}..{end}");
    }
}

/// 音声クリップの端を縮めると、自分だけの中身なら fade が付いてくる。リンクしていれば隠れるだけで、付け直すとどの口からでも
/// 見えている端に付く。隠れた端が見えているリンク先は変わらない。
#[test]
fn 縮めた音声クリップの_fade_は見えている端に付く() {
    let by_square = |app: &mut AppData| {
        let target = ClipEventRef { clip: key(1), event: 0 };
        app.handle_event(AppEvent::SetRunFadeBeats { target, edge: FadeEdge::Out, beats: 1.0 });
    };
    let by_field = |app: &mut AppData| {
        app.handle_event(AppEvent::SetClipFadeBeats {
            target: key(1),
            kind: ClipBandKind::Audio,
            edge: FadeEdge::Out,
            beats: 1.0,
        });
    };
    let by_auto_fade = |app: &mut AppData| {
        app.handle_event(AppEvent::SelectClip { target: key(1), additive: false });
        app.handle_event(AppEvent::AutoFadeSelectedClips);
    };
    // 4 ms (120 BPM)。
    let auto = 0.008;
    type Way<'a> = (&'a str, &'a dyn Fn(&mut AppData), f64);
    let ways: [Way<'_>; 3] =
        [("正方形", &by_square, 1.0), ("インスペクタの欄", &by_field, 1.0), ("Auto-Fade", &by_auto_fade, auto)];
    let drawn = |app: &AppData, i: usize| {
        let song = app.cur.song_doc.song();
        let clip = &song.tracks[0].clips[i];
        let fades = clip.fades(&song.clip_contents[&clip.content_id]);
        fades.iter().map(|(_, f)| (f.span(), f.visible_beats(FadeEdge::Out))).collect::<Vec<_>>()
    };
    let event = AudioEvent { id: 1, event_length_beats: 4.0, fade_out_beats: 0.5, ..AudioEvent::default() };
    let audio = ClipContent::Audio(AudioContent { events: vec![event], next_event_id: 2 });
    let mut own = app_with_clips(vec![(0.0, 4.0, audio.clone())]);
    for end in [3.0, 1.5, 4.0] {
        resize(&mut own, 1, 0.0, end);
        assert_eq!(drawn(&own, 0), [((0.0, end), 0.5)]);
    }

    for (way, edit, beats) in ways {
        let mut app = app_with_clips(vec![(0.0, 4.0, audio.clone()), (8.0, 4.0, image(1.0))]);
        link(&mut app);
        resize(&mut app, 1, 0.0, 3.0);
        assert_eq!(drawn(&app, 0), [((0.0, 3.0), 0.0)], "{way}: 前提: 端は隠れている");
        edit(&mut app);
        assert_eq!(drawn(&app, 0), [((0.0, 3.0), beats)], "{way}");
        assert_eq!(drawn(&app, 1), [((0.0, 4.0), 0.5)], "{way}: リンク先");
        // 端を伸ばし直すと、隠れていた続きが出て、fade は端に付いてくる。
        resize(&mut app, 1, 0.0, 4.0);
        assert_eq!(drawn(&app, 0), [((0.0, 4.0), beats)], "{way}: 伸ばし直す");
    }
}

/// 音声の端を何度に分けて動かしても、音と fade は最後の端の位置だけで決まる (片を丸ごと通り過ぎてから戻しても)。
#[test]
fn 音声の端は_どう動かしても最後の位置だけで決まる() {
    let piece = |i: u32| AudioEvent {
        id: i + 1,
        event_start_in_clip_beats: f64::from(i),
        event_length_beats: 1.0,
        fade_in_beats: if i == 0 { 0.25 } else { 0.0 },
        fade_out_beats: if i == 3 { 0.25 } else { 0.0 },
        ..AudioEvent::default()
    };
    let content = ClipContent::Audio(AudioContent { events: (0..4).map(piece).collect(), next_event_id: 5 });
    let after = |steps: &[(f64, f64)]| {
        let mut app = app_with_clips(vec![(0.0, 4.0, content.clone())]);
        for &(start, end) in steps {
            resize(&mut app, 1, start, end);
        }
        let song = app.cur.song_doc.song();
        song.clip_contents[&song.tracks[0].clips[0].content_id].clone()
    };
    assert_eq!([after(&[(1.5, 4.0), (0.0, 4.0)]), after(&[(0.0, 2.5), (0.0, 4.0)])], [content.clone(), content.clone()]);
    for (near, far) in [((0.5, 4.0), (1.5, 4.0)), ((0.0, 3.5), (0.0, 2.5))] {
        assert_eq!(after(&[near, far, (0.0, 4.0)]), content, "{near:?} {far:?}");
        assert_ne!(after(&[near]), content, "前提: fade は端に付いて動く");
        assert_eq!(after(&[near, far, near]), after(&[near]), "{near:?} {far:?}");
        assert_eq!(after(&[far, near]), after(&[near]), "{near:?} {far:?}");
    }
}

/// 左端を外へ伸ばして負の拍から始まるようになった音も、コピーで消えず、オーディオエディタの編集で飛ばない。
#[test]
fn 負の拍から始まる音も_コピーと編集で動かない() {
    let event = AudioEvent { id: 1, source_id: 1, event_length_beats: 3.0, take_head_beats: 1.0, ..AudioEvent::default() };
    let events = |app: &AppData| {
        let song = app.cur.song_doc.song();
        song.clip_contents[&song.tracks[0].clips[0].content_id].audio_events().expect("audio").to_vec()
    };
    let content = ClipContent::Audio(AudioContent { events: vec![event], next_event_id: 2 });
    let mut app = app_with_clips(vec![(4.0, 4.0, content)]);
    app.edit_song(|song| {
        let path = AudioSourcePath::Absolute("take.wav".into());
        let source = AudioSource { path, sample_rate: 48_000, channels: 1, frames: 480_000, original_bpm: None, root_key: None };
        song.media.audio_sources.insert(1, source);
    });
    resize(&mut app, 1, 3.0, 8.0);
    assert_eq!(events(&app)[0].event_start_in_clip_beats, -1.0, "前提");
    let mut checked = events(&app);
    sanitize_audio_events(&mut checked);
    assert_eq!(checked, events(&app));

    let start_after = |app: &mut AppData, event: AppEvent| {
        app.handle_event(event);
        events(app)[0].event_start_in_clip_beats
    };
    let trim = |delta_beats| AppEvent::SetAudioEventTrim { clip: key(1), event_idx: 0, side: AudioEventTrimSide::Left, delta_beats };
    let shift = |delta_beats| AppEvent::AudioEditor(AudioEditorEvent::Move { delta_beats, copy: false });
    assert_eq!(start_after(&mut app, trim(0.25)), -0.75);
    assert_eq!(start_after(&mut app, trim(-0.25)), -1.0);
    app.cur.peph.audio_editor_clip = Some(key(1));
    app.handle_event(AppEvent::SelectAudioEditorEvent(Some(0)));
    assert_eq!(start_after(&mut app, shift(0.25)), -0.75);
    assert_eq!(start_after(&mut app, shift(-3.0)), -1.0, "クリップの左端で止まる");
}

/// 分割した片方を Audio Editor で開いて中身の全部に掛かる範囲を選んでも、選ばれるのは見えている片だけ。欄に入れた fade は
/// 見えている端に付き、欄はその値を示す。
#[test]
fn 隠れた片に掛かる範囲で入れた_fade_は欄に出る() {
    let event = AudioEvent { id: 1, event_length_beats: 4.0, ..AudioEvent::default() };
    let audio = ClipContent::Audio(AudioContent { events: vec![event], next_event_id: 2 });
    for (start, edge) in [(0.0, FadeEdge::Out), (2.0, FadeEdge::In)] {
        let mut app = app_with_clips(vec![(0.0, 4.0, audio.clone())]);
        split_clip(&mut app, 1, 2.0);
        let half = app.cur.song_doc.song().tracks[0].clips.iter().find(|c| c.start_beat == start).expect("片方").id;
        app.cur.peph.audio_editor_clip = Some(key(half));
        app.handle_event(AppEvent::SetTimeSelection { start_beat: 0.0, end_beat: 4.0, lanes: vec![LaneRef::AudioLane(key(half))] });
        assert_eq!(app.selected_audio_event_indices(), [usize::from(edge == FadeEdge::In)], "見えている片だけ");
        app.handle_event(AppEvent::SetClipFadeBeats { target: key(half), kind: ClipBandKind::Audio, edge, beats: 0.5 });
        let fade = app.audio_first_fade(key(half)).expect("fade");
        assert_eq!((fade.span(), fade.visible_beats(edge)), ((start, start + 2.0), 0.5), "{edge:?}");
    }
}

/// 同じ中身を見ているほかのクリップの見え方は、端を動かしても変わらない。変わってしまうときだけ、動かしたクリップが
/// 自分の中身を持つ。
#[test]
fn リンクした画像の端を動かしてもほかのクリップは変わらない() {
    let shown = |app: &AppData| [8.5, 11.5, 12.5, 15.5].map(|beat| alpha(app, beat));

    // 2 本目は、中身が終わった後の空いた所まで見ている。
    let mut app = app_with_clips(vec![(0.0, 4.0, faded_image(4.0, 1.0)), (8.0, 8.0, image(1.0))]);
    link(&mut app);
    let before = shown(&app);
    assert_eq!(before[2..], [0.0, 0.0]);
    resize(&mut app, 1, 0.0, 3.0);
    assert!(linked(&app), "縮めるのは窓だけ");
    assert_eq!(shown(&app), before);
    resize(&mut app, 1, 0.0, 6.0);
    assert!(alpha(&app, 4.5) > 0.0, "伸ばした所にも映る");
    assert_eq!(shown(&app), before, "隣の空いた所は空いたまま");

    // 2 本目は fade の所だけを見ている (1 本目の端を外へ伸ばすと、fade は新しい端へ動く)。
    for (offset, (start, end), old, new) in [(0.0, (2.0, 8.0), 4.5, 2.5), (3.0, (4.0, 10.0), 7.5, 9.5)] {
        let mut app = app_with_clips(vec![(4.0, 4.0, faded_image(4.0, 1.0)), (12.0, 1.0, image(1.0))]);
        link(&mut app);
        app.edit_song(|song| song.tracks[0].clips[1].content_offset_beats = offset);
        assert_eq!([alpha(&app, old), alpha(&app, 12.5)], [0.5; 2]);
        resize(&mut app, 1, start, end);
        assert_eq!([alpha(&app, old), alpha(&app, new), alpha(&app, 12.5)], [1.0, 0.5, 0.5]);
    }

    // 見えている所が変わらない伸ばし方ではリンクを保つ。
    let mut app = app_with_clips(vec![(4.0, 4.0, image(4.0)), (8.0, 4.0, image(1.0))]);
    link(&mut app);
    resize(&mut app, 1, 2.0, 8.0);
    assert_eq!([linked(&app), alpha(&app, 3.0) == 1.0, alpha(&app, 8.5) == 1.0], [true; 3]);
}

/// 一緒に長さを変えるセルどうしは、変えた後も同じに見えるので、リンクしたまま絵と fade が付いてくる。
#[test]
fn リンクしたセルを一緒に伸ばしてもリンクは切れない() {
    let mut app = app_with_clips(vec![]);
    for column in [0, 1] {
        app.create_launcher_cell(LauncherRow::Track(key(0).track_id), column);
    }
    app.edit_song(|song| {
        let content_id = song.alloc_content(faded_image(4.0, 1.0), String::new());
        for cell in &mut song.tracks[0].session_clips {
            (cell.clip.content_id, cell.clip.length_beats) = (content_id, 4.0);
        }
    });
    let cells: Vec<u32> = app.cur.song_doc.song().tracks[0].session_clips.iter().map(|c| c.clip.id).collect();
    let mut resize = |cells: &[u32], beats: f64| {
        let cells = cells.iter().map(|&id| LauncherCellKey::Track(key(id))).collect();
        app.handle_event(AppEvent::Launcher(LauncherEvent::SetCellLength { cells, beats }));
        let song = app.cur.song_doc.song();
        let shown = song.tracks[0].session_clips.iter().map(|c| {
            let image = &song.clip_contents[&c.clip.content_id].image_events().expect("画像")[0];
            (c.clip.length_beats, image.event_length_beats, image.fade_out_beats)
        });
        (shown.collect::<Vec<_>>(), song.tracks[0].session_clips[0].clip.content_id == song.tracks[0].session_clips[1].clip.content_id)
    };
    assert_eq!(resize(&cells, 8.0), (vec![(8.0, 8.0, 1.0); 2], true));
    assert_eq!(resize(&cells[..1], 12.0), (vec![(12.0, 12.0, 1.0), (8.0, 8.0, 1.0)], false), "片方だけなら切り離す");
}

/// 種類の混ざった選択では宛先に選んでいるクリップが全部来るが、帯のフェードはその帯の種類のクリップにだけ効く。
#[test]
fn 帯のフェードはその種類のクリップだけに効く() {
    let mut app = app_with_clips(vec![(0.0, 4.0, image(4.0)), (4.0, 4.0, ClipContent::Text(TextContent::default()))]);
    for clip_id in [1, 2] {
        app.handle_event(AppEvent::SetClipFadeBeats {
            target: key(clip_id),
            kind: ClipBandKind::Text,
            edge: FadeEdge::In,
            beats: 2.0,
        });
    }
    let clips = &app.cur.song_doc.song().tracks[0].clips;
    assert_eq!((alpha(&app, 1.0), clips[1].fade.in_beats), (1.0, 2.0));
}

/// 「A」で足したレーンは、**選んでいる画像の値**から始まる (トラックの最初の画像の値だと、押した途端に絵が跳ぶ)。
#[test]
fn 画像の欄のレーンは選んだ画像の値で始まる() {
    let mut app = app_with_clips(vec![(0.0, 4.0, image(4.0)), (4.0, 4.0, image(4.0))]);
    let second = key(2);
    select_range(&mut app, 4.0, 8.0);
    app.handle_event(AppEvent::SetClipImageParam { target: second, param: ImageBuiltinParam::X, value: 0.25 });
    app.handle_event(AppEvent::AddAutomationLane { track_id: second.track_id, target: AutomationTarget::ImageBuiltin(ImageBuiltinParam::X) });
    let lanes = &app.cur.song_doc.song().track_by_id(second.track_id).expect("トラック").automation_lanes;
    assert_eq!(lanes.iter().map(|l| l.default_value).collect::<Vec<_>>(), [0.25]);
}
