//! オーディオエディタの範囲の編集は、範囲の端で片を切り、中だけに効く (`docs/plan_range_selection.md` §8.1)。

use common::model::{
    AudioContent, AudioEvent, AudioSource, AudioSourcePath, Clip, ClipContent, ClipKey, LaunchSettings, SessionClip, StretchMode,
};
use daw_gui::app::{AppData, AppEvent};
use daw_gui::clipboard::{ClipboardEnvelope, ClipboardPayload};
use daw_gui::event_audio_editor::AudioEditorEvent;

use super::support::build_app;

const SR: u32 = 48_000;
/// 16 拍 (120 BPM、1 拍 = 24000 frame)。
const FRAMES: u64 = 384_000;
/// 中身の 4〜12 拍を見せるクリップ (曲の 16 拍から)。窓の頭も曲の拍も 0 でないので、取り違えると当たらない。
const CLIP: ClipKey = ClipKey { track_id: 1, clip_id: 1 };
/// 同じ中身を全部見せるクリップ。
const WHOLE: ClipKey = ClipKey { track_id: 1, clip_id: 2 };
const CELL: ClipKey = ClipKey { track_id: 1, clip_id: 3 };

/// 中身は 16 拍の 1 片。`open` をオーディオエディタで開く。
fn app(stretch_mode: StretchMode, open: ClipKey) -> AppData {
    let (mut app, _audio, _plugin, _d) = build_app();
    app.edit_song(|song| {
        song.bpm = 120.0;
        song.scenes = vec![common::model::Scene::new(1)];
        let path = AudioSourcePath::Absolute("/range/a.wav".into());
        let source = AudioSource { path, sample_rate: SR, channels: 1, frames: FRAMES, original_bpm: None, root_key: None };
        song.media.audio_sources.insert(1, source);
        let event = AudioEvent { id: 1, source_id: 1, event_length_beats: 16.0, source_end_frames: FRAMES, stretch_mode, ..AudioEvent::default() };
        let content = ClipContent::Audio(AudioContent { events: vec![event], next_event_id: 2 });
        let cell_content = song.alloc_content(content.clone(), String::new());
        let content_id = song.alloc_content(content, String::new());
        let whole = Clip { id: WHOLE.clip_id, start_beat: 64.0, length_beats: 16.0, content_id, ..Clip::default() };
        let part = Clip { id: CLIP.clip_id, start_beat: 16.0, length_beats: 8.0, content_offset_beats: 4.0, ..whole.clone() };
        let cell = Clip { id: CELL.clip_id, start_beat: 0.0, content_id: cell_content, ..part.clone() };
        let track = &mut song.tracks[0];
        track.clips = vec![part, whole];
        track.session_clips = vec![SessionClip { scene_id: 1, clip: cell, launch: LaunchSettings::default() }];
        track.next_clip_id = 100;
    });
    app.handle_event(AppEvent::OpenAudioEditor(open));
    app
}

/// 見えている音の (頭, 終わり, 読む素材の頭と終わり (拍)、逆再生, gain)。続けて鳴る片はまとめる。
type Heard = (f64, f64, f64, f64, bool, f32);

fn heard(app: &AppData, key: ClipKey) -> Vec<Heard> {
    let song = app.cur.song_doc.song();
    let clip = song.clip_by_key(key).expect("クリップ");
    let (lo, hi) = clip.content_window();
    let mut out: Vec<Heard> = Vec::new();
    let mut events = song.clip_contents[&clip.content_id].audio_events().expect("audio").to_vec();
    events.sort_by(|a, b| a.event_start_in_clip_beats.total_cmp(&b.event_start_in_clip_beats));
    for e in &events {
        let at = e.event_start_in_clip_beats;
        let (a, b) = (at.max(lo), (at + e.event_length_beats).min(hi));
        if b <= a {
            continue;
        }
        let (head, end) = (e.take_head_beats + a - at, e.take_head_beats + b - at);
        #[allow(clippy::cast_precision_loss)]
        let (from, to) = (e.source_start_frames as f64 / 24_000.0, e.source_end_frames as f64 / 24_000.0);
        let (from, to) = if e.reversed { (to - end, to - head) } else { (from + head, from + end) };
        match out.last_mut() {
            Some(l) if l.1 == a && !e.reversed && !l.4 && l.3 == from && l.5 == e.gain_db => (l.1, l.3) = (b, to),
            _ => out.push((a, b, from, to, e.reversed, e.gain_db)),
        }
    }
    out
}

fn plain(a: f64, b: f64, from: f64) -> Heard {
    (a, b, from, from + b - a, false, 0.0)
}

fn select(app: &mut AppData, start: f64, end: f64) {
    app.handle_event(AppEvent::AudioEditor(AudioEditorEvent::SelectRange { start, end }));
}

fn span(app: &AppData) -> Option<(f64, f64)> {
    app.audio_range().map(|(_, span)| span)
}

fn pieces(app: &AppData, key: ClipKey) -> usize {
    let song = app.cur.song_doc.song();
    song.clip_contents[&song.clip_by_key(key).expect("クリップ").content_id].audio_events().expect("audio").len()
}

const MODES: [StretchMode; 3] = [StretchMode::Raw, StretchMode::Stretch, StretchMode::Repitch];

#[test]
fn 逆再生は範囲の中だけを裏返し_もう一度で戻る() {
    for mode in MODES {
        for key in [CLIP, CELL] {
            let mut app = app(mode, key);
            select(&mut app, 6.0, 9.0);
            app.handle_event(AppEvent::AudioEditor(AudioEditorEvent::ToggleReversed));
            let want = [plain(4.0, 6.0, 4.0), (6.0, 9.0, 6.0, 9.0, true, 0.0), plain(9.0, 12.0, 9.0)];
            assert_eq!(heard(&app, key), want, "{mode:?} {key:?}");
            assert_eq!(span(&app), Some((6.0, 9.0)));
            app.handle_event(AppEvent::AudioEditor(AudioEditorEvent::ToggleReversed));
            assert_eq!(heard(&app, key), [plain(4.0, 12.0, 4.0)], "{mode:?} {key:?}: もう一度");
            app.handle_event(AppEvent::Undo);
            app.handle_event(AppEvent::Undo);
            assert_eq!(pieces(&app, key), 1, "切れ目も 1 回の取り消しで戻る");
        }
    }
}

/// 一部だけ逆再生の範囲は、全部を逆再生に揃える。
#[test]
fn 混ざった範囲は全部を逆再生に揃える() {
    let mut app = app(StretchMode::Raw, CLIP);
    select(&mut app, 6.0, 8.0);
    app.handle_event(AppEvent::AudioEditor(AudioEditorEvent::ToggleReversed));
    select(&mut app, 4.0, 12.0);
    app.handle_event(AppEvent::AudioEditor(AudioEditorEvent::ToggleReversed));
    assert!(heard(&app, CLIP).iter().all(|h| h.4), "{:?}", heard(&app, CLIP));
}

#[test]
fn 音量は範囲の中だけが変わり_同じ値なら切らない() {
    let mut app = app(StretchMode::Raw, CLIP);
    select(&mut app, 6.0, 9.0);
    app.handle_event(AppEvent::SetClipGainDb { target: CLIP, gain_db: 0.0 });
    assert_eq!(pieces(&app, CLIP), 1, "変わらない編集では切らない");
    app.handle_event(AppEvent::SetClipGainDb { target: CLIP, gain_db: -6.0 });
    assert_eq!(heard(&app, CLIP), [plain(4.0, 6.0, 4.0), (6.0, 9.0, 6.0, 9.0, false, -6.0), plain(9.0, 12.0, 9.0)]);
    let n = pieces(&app, CLIP);
    app.handle_event(AppEvent::SetClipGainDb { target: CLIP, gain_db: -3.0 });
    assert_eq!(pieces(&app, CLIP), n, "続けて動かしても切り足さない");
}

/// 音の無い所だけを選んだ編集は、ほかの片に及ばない。
#[test]
fn 削除は範囲の中だけを消し_空いた所の編集は何もしない() {
    for mode in MODES {
        let mut app = app(mode, CLIP);
        select(&mut app, 6.0, 9.0);
        app.handle_event(AppEvent::DeleteAudioEditorSelection);
        let left = [plain(4.0, 6.0, 4.0), plain(9.0, 12.0, 9.0)];
        assert_eq!(heard(&app, CLIP), left, "{mode:?}");
        assert_eq!(heard(&app, WHOLE), [plain(0.0, 6.0, 0.0), plain(9.0, 16.0, 9.0)], "{mode:?}: 同じ中身のクリップ");
        select(&mut app, 6.5, 8.0);
        app.handle_event(AppEvent::SetClipGainDb { target: CLIP, gain_db: -6.0 });
        app.handle_event(AppEvent::AudioEditor(AudioEditorEvent::ToggleReversed));
        app.handle_event(AppEvent::DuplicateAudioEditorEvent);
        assert_eq!(heard(&app, CLIP), left, "{mode:?}: 空いた所");
    }
}

#[test]
fn コピーは曲を変えずに範囲の中だけを写し_貼ると下の音を上書きする() {
    for mode in MODES {
        let mut app = app(mode, CLIP);
        select(&mut app, 5.0, 7.0);
        let before = app.cur.song_doc.edit_epoch();
        let (json, count) = app.copy_events_clip().expect("写し");
        assert_eq!((count, app.cur.song_doc.edit_epoch()), (1, before));
        let env = ClipboardEnvelope::from_json(&json).expect("envelope");
        let ClipboardPayload::AudioEvents(copy) = env.payload else { panic!("音の写し") };
        let project = app.cur.song_doc.song().project_id;
        assert_eq!(app.paste_events_at(copy, project, &env.media, 9.0), 1);
        assert_eq!(heard(&app, CLIP), [plain(4.0, 9.0, 4.0), plain(9.0, 11.0, 5.0), plain(11.0, 12.0, 11.0)], "{mode:?}");
        assert_eq!(span(&app), Some((9.0, 11.0)));
    }
}

/// 続けて押すと、その後ろへ並んでいく。
#[test]
fn 複製は範囲の長さだけ後ろへ置き_写しを選ぶ() {
    for mode in MODES {
        let mut app = app(mode, CLIP);
        select(&mut app, 4.0, 6.0);
        app.handle_event(AppEvent::DuplicateAudioEditorEvent);
        assert_eq!(span(&app), Some((6.0, 8.0)));
        app.handle_event(AppEvent::DuplicateAudioEditorEvent);
        let want = [plain(4.0, 6.0, 4.0), plain(6.0, 8.0, 4.0), plain(8.0, 10.0, 4.0), plain(10.0, 12.0, 10.0)];
        assert_eq!(heard(&app, CLIP), want, "{mode:?}");
    }
}

#[test]
fn 動かすと元の所が空き_着いた所を上書きする() {
    for mode in MODES {
        let mut app = app(mode, CLIP);
        select(&mut app, 5.0, 7.0);
        app.handle_event(AppEvent::AudioEditor(AudioEditorEvent::Move { delta_beats: 3.0, copy: false }));
        let want = [plain(4.0, 5.0, 4.0), plain(7.0, 8.0, 7.0), plain(8.0, 10.0, 5.0), plain(10.0, 12.0, 10.0)];
        assert_eq!(heard(&app, CLIP), want, "{mode:?}");
        assert_eq!(span(&app), Some((8.0, 10.0)));
        app.handle_event(AppEvent::Undo);
        assert_eq!(heard(&app, CLIP), [plain(4.0, 12.0, 4.0)], "{mode:?}: 取り消し");

        // 動かない量では、切れ目も入れない。
        select(&mut app, 5.0, 7.0);
        app.handle_event(AppEvent::AudioEditor(AudioEditorEvent::Move { delta_beats: 0.0, copy: false }));
        assert_eq!(pieces(&app, CLIP), 1);
        app.handle_event(AppEvent::AudioEditor(AudioEditorEvent::Move { delta_beats: 3.0, copy: true }));
        assert_eq!(heard(&app, CLIP), [plain(4.0, 8.0, 4.0), plain(8.0, 10.0, 5.0), plain(10.0, 12.0, 10.0)], "{mode:?}: 写し");
    }
}

/// 窓の外 (見えていない音) までは選ばない。
#[test]
fn 範囲は窓の中まで() {
    let mut app = app(StretchMode::Raw, CLIP);
    select(&mut app, 0.0, 30.0);
    assert_eq!(span(&app), Some((4.0, 12.0)));
    select(&mut app, 7.0, 7.0);
    assert_eq!(span(&app), None, "幅の無い範囲は選択を外す");
}

/// 分割した片は同じ中身を見ている。片方のエディタの操作 (複製・右への移動・全選択・削除) で、隣の片の音は変わらない。
#[test]
fn 分割した隣のクリップの音は変わらない() {
    let mut app = app(StretchMode::Raw, CLIP);
    app.edit_song(|song| song.tracks[0].clips.retain(|c| c.id == CLIP.clip_id));
    super::support::split_clip(&mut app, CLIP.clip_id, 20.0);
    let right = app.cur.song_doc.song().tracks[0].clips.iter().find(|c| c.start_beat == 20.0).expect("右").id;
    let right = ClipKey { clip_id: right, ..CLIP };
    let before = heard(&app, right);
    assert_eq!(before, [plain(8.0, 12.0, 8.0)], "前提");
    app.handle_event(AppEvent::OpenAudioEditor(CLIP));

    select(&mut app, 6.0, 8.0);
    app.handle_event(AppEvent::DuplicateAudioEditorEvent);
    assert_eq!((span(&app), heard(&app, right)), (Some((6.0, 8.0)), before.clone()), "置く所が無い");
    select(&mut app, 5.0, 7.0);
    app.handle_event(AppEvent::DuplicateAudioEditorEvent);
    assert_eq!(heard(&app, CLIP), [plain(4.0, 7.0, 4.0), plain(7.0, 8.0, 5.0)], "窓に入る分だけ");
    select(&mut app, 4.0, 5.0);
    app.handle_event(AppEvent::AudioEditor(AudioEditorEvent::Move { delta_beats: 9.0, copy: false }));
    assert_eq!(span(&app), Some((7.0, 8.0)), "隣の頭で止まる");
    assert_eq!(heard(&app, right), before);
    // 全選択は、見えている片だけ。
    let all = app.all_audio_event_indices();
    app.handle_event(AppEvent::SetAudioEditorEventSelection(all));
    assert_eq!(span(&app).expect("範囲").1, 8.0);
    app.handle_event(AppEvent::DeleteAudioEditorSelection);
    assert_eq!((heard(&app, CLIP), heard(&app, right)), (Vec::new(), before));
}

/// 端を縮めたクリップの片を選んで値を変えると、隠れた続きも変わる (伸ばし戻しても、途中から元の値に戻らない)。
#[test]
fn 窓の端まで選んだ片の値は隠れた続きにも及ぶ() {
    let mut app = app(StretchMode::Raw, CLIP);
    app.handle_event(AppEvent::SelectAudioEditorEvent(Some(0)));
    app.handle_event(AppEvent::SetClipGainDb { target: CLIP, gain_db: -6.0 });
    assert_eq!((pieces(&app, CLIP), heard(&app, WHOLE)), (1, vec![(0.0, 16.0, 0.0, 16.0, false, -6.0)]));
}

/// 端を引いた片は、新しい長さで選ばれたまま。
#[test]
fn 長さを変えた片を消すと残りが出ない() {
    let mut app = app(StretchMode::Raw, CLIP);
    select(&mut app, 9.0, 12.0);
    app.handle_event(AppEvent::DeleteAudioEditorSelection);
    app.handle_event(AppEvent::SelectAudioEditorEvent(Some(0)));
    let side = daw_gui::event::AudioEventTrimSide::Right;
    app.handle_event(AppEvent::SetAudioEventTrim { clip: CLIP, event_idx: 0, side, delta_beats: 2.0 });
    assert_eq!(heard(&app, CLIP), [plain(4.0, 11.0, 4.0)], "前提");
    app.handle_event(AppEvent::DeleteAudioEditorSelection);
    assert_eq!(heard(&app, CLIP), []);
}

#[test]
fn 動かない写しは何も書かない() {
    let mut app = app(StretchMode::Raw, CLIP);
    select(&mut app, 4.0, 7.0);
    let before = app.cur.song_doc.edit_epoch();
    for delta_beats in [0.0, -2.0] {
        app.handle_event(AppEvent::AudioEditor(AudioEditorEvent::Move { delta_beats, copy: true }));
    }
    assert_eq!(app.cur.song_doc.edit_epoch(), before);
}

/// フェードの欄は範囲に入った分の値を出し、変わらない値では切らない。
#[test]
fn フェードの欄は範囲の中の値() {
    use common::model::FadeEdge;
    use daw_gui::state::inspector_view::ClipBandKind;
    let mut app = app(StretchMode::Raw, WHOLE);
    app.edit_song(|song| {
        let id = song.clip_by_key(WHOLE).expect("クリップ").content_id;
        song.clip_contents.get_mut(&id).and_then(ClipContent::audio_events_mut).expect("audio")[0].fade_in_beats = 1.0;
    });
    let shown = |app: &AppData| app.audio_first_fade(WHOLE).expect("fade").fade_in_beats;
    assert_eq!(shown(&app), 1.0);
    select(&mut app, 6.0, 9.0);
    assert_eq!(shown(&app), 0.0);
    let set = |beats| AppEvent::SetClipFadeBeats { target: WHOLE, kind: ClipBandKind::Audio, edge: FadeEdge::In, beats };
    app.handle_event(set(0.0));
    assert_eq!(pieces(&app, WHOLE), 1);
    app.handle_event(set(1.0));
    assert_eq!((pieces(&app, WHOLE), shown(&app)), (3, 1.0));
}

/// アレンジで別のクリップも選んだら、範囲の途中からではなく、クリップ全体の編集になる。
#[test]
fn 別のクリップも選ぶとクリップ全体に効く() {
    let mut app = app(StretchMode::Raw, CLIP);
    select(&mut app, 6.0, 9.0);
    app.handle_event(AppEvent::SelectClip { target: WHOLE, additive: true });
    assert_eq!(span(&app), None);
    app.handle_event(AppEvent::SetClipGainDb { target: CLIP, gain_db: -6.0 });
    assert_eq!(heard(&app, CLIP), [(4.0, 12.0, 4.0, 12.0, false, -6.0)]);
}

/// エディタの選択は、中身が窓の外へ続いていても、アレンジで隣のクリップまで選んだことにならない。
#[test]
fn 選択は隣のクリップに及ばない() {
    let mut app = app(StretchMode::Raw, CLIP);
    app.edit_song(|song| song.tracks[0].clips[1].start_beat = 24.0);
    app.handle_event(AppEvent::SelectAudioEditorEvent(Some(0)));
    assert_eq!(app.inspector_target_refs(), [CLIP]);
    select(&mut app, 8.0, 11.0);
    app.handle_event(AppEvent::DuplicateAudioEditorEvent);
    assert_eq!((span(&app), app.inspector_target_refs()), (Some((11.0, 12.0)), vec![CLIP]));
}

/// `Ctrl+]` / `Ctrl+[` は、窓に見えている片だけを回る。
#[test]
fn 次の片へは見えている片だけを回る() {
    let mut app = app(StretchMode::Raw, CLIP);
    app.edit_song(|song| song.cut_clip_contents(&[(CLIP, vec![2.0, 6.0, 9.0, 13.0])]));
    let heads = |app: &mut AppData, delta| {
        let next = app.next_audio_editor_event_idx(delta);
        app.handle_event(AppEvent::SelectAudioEditorEvent(next));
        span(app).expect("選択").0
    };
    assert_eq!([1; 4].map(|d| heads(&mut app, d)), [4.0, 6.0, 9.0, 4.0]);
    assert_eq!([-1; 3].map(|d| heads(&mut app, d)), [9.0, 6.0, 4.0]);
}
