//! `docs/plan_range_selection.md` の回帰テスト: **範囲操作**。
//!
//! 範囲操作は「範囲の境界で分割し、範囲部分だけに適用する」 で統一されている。
//! ここで押さえるのは、その規則が **クリップの窓** に正しく落ちること —
//! Delete で両端が残る / `J` の結果が範囲そのものになる / ミュートが範囲部分だけに
//! 効く / 範囲がクリップ選択と往復する。

use common::automation::lane_value_at;
use common::model::{
    AutomationClip, AutomationContent, AutomationCurve, AutomationLane, AutomationLaneKey, AutomationTarget, Clip,
    ClipContent, ClipKey, LaneRef, MidiContent, Note, NoteSource, NoteWant, Track, TrackBuiltinParam,
};

use daw_gui::app::{AppData, AppEvent, NoteKey, NotePlacement, PlaceKind};
use daw_gui::clipboard::{ClipboardEnvelope, ClipboardPayload};
use daw_gui::event_clipboard::{ClipPasteDest, ClipboardEvent, PasteContent, PasteOrigin};
use daw_gui::event_range::RangeEvent;
use daw_gui::event_split::{SplitAt, SplitJoinEvent, SplitSurface};

use super::support;

/// `support::build_app` の既定トラック id。
const TRACK: u32 = 1;

fn key(clip_id: u32) -> ClipKey {
    ClipKey { track_id: TRACK, clip_id }
}

/// アレンジの `J` (範囲を 1 クリップへ焼き込む)。
fn glue() -> AppEvent {
    AppEvent::SplitJoin(SplitJoinEvent::Join { surface: SplitSurface::Clips })
}

/// `(id, start, len)` のクリップを並べたトラックを作る。 中身は 1 拍ごとの
/// C4 ノート (窓を切ったときに「何が残ったか」が数えられる)。
fn app_with_clips(specs: &[(u32, f64, f64)]) -> AppData {
    let (mut app, _a, _p, _d) = support::build_app();
    let specs = specs.to_vec();
    app.edit_song(move |song| {
        song.tracks[0].clips.clear();
        song.tracks[0].next_clip_id = 100;
        for (id, start, len) in specs {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let n = len.ceil().max(1.0) as usize;
            let notes: Vec<Note> = (0..n)
                .map(|i| Note {
                    id: i as u32 + 1,
                    #[allow(clippy::cast_precision_loss)]
                    start_beat: i as f64,
                    duration_beats: 1.0,
                    pitch: 60,
                    velocity: 100,
                    lyric: None,
                    muted: false,
                    probability: 100,
                })
                .collect();
            let cid = song.alloc_content(
                ClipContent::Midi(MidiContent { next_note_id: notes.len() as u32 + 1, notes, ..Default::default() }),
                String::new(),
            );
            song.tracks[0].clips.push(Clip {
                id,
                start_beat: start,
                length_beats: len,
                content_id: cid,
                ..Clip::default()
            });
        }
    });
    app
}

/// `(start, len)` を開始拍順で。
fn spans(app: &AppData) -> Vec<(f64, f64)> {
    let mut v: Vec<(f64, f64)> = app.cur.song_doc.song().tracks[0]
        .clips
        .iter()
        .map(|c| (c.start_beat, c.length_beats))
        .collect();
    v.sort_by(|a, b| a.0.total_cmp(&b.0));
    v
}

fn set_range(app: &mut AppData, start: f64, end: f64) {
    app.handle_event(AppEvent::SetTimeSelection {
        start_beat: start,
        end_beat: end,
        lanes: vec![LaneRef::Track(TRACK)],
    });
}

#[test]
fn 範囲の_delete_は境界で分割して範囲部分だけ消す() {
    // A [0,8) と B [8,16) に 4〜12 の範囲 → 0-4 と 12-16 が残る。
    let mut app = app_with_clips(&[(1, 0.0, 8.0), (2, 8.0, 8.0)]);
    set_range(&mut app, 4.0, 12.0);
    app.delete_current_surface(false);
    assert_eq!(spans(&app), vec![(0.0, 4.0), (12.0, 4.0)]);
}

#[test]
fn 範囲の_delete_はクリップの真ん中を抜いて両端を残す() {
    let mut app = app_with_clips(&[(1, 0.0, 16.0)]);
    set_range(&mut app, 4.0, 12.0);
    app.delete_current_surface(false);
    assert_eq!(spans(&app), vec![(0.0, 4.0), (12.0, 4.0)]);
}

/// 範囲にクリップが 1 つも無ければ、消しても切り取ってもミュートしてもナッジしても曲は変わらない (undo にも積まない)。
#[test]
fn 空の範囲の編集は曲を変更済みにしない() {
    let nudge = AppEvent::Range(RangeEvent::Nudge { delta_beats: 1.0 });
    let cut = AppEvent::Clipboard(ClipboardEvent::CutTimeSelection);
    for event in [AppEvent::DeleteTimeSelection, cut, AppEvent::Range(RangeEvent::Mute), nudge] {
        let mut app = app_with_clips(&[(1, 0.0, 4.0)]);
        set_range(&mut app, 4.0, 8.0);
        let state = app.cur.song_doc.edit_epoch();
        app.handle_event(event.clone());
        assert_eq!(app.cur.song_doc.edit_epoch(), state, "{event:?}");
        app.copy_time_range(4.0, 8.0, 4.0, &[(1, 1)], false);
        assert_eq!(app.cur.song_doc.edit_epoch(), state, "複製");
    }
}

/// 消すのも切り取るのも窓を削るだけで、中身には触らない: 切り口を跨ぐノートを割らない (割ると、残った片が続きを鳴らし直す)。
#[test]
fn 範囲の_delete_と切り取りは中身を割らない() {
    for (start, left) in [(0.0, vec![(4.5, 3.5)]), (2.0, vec![(0.0, 2.0), (4.5, 3.5)])] {
        for event in [AppEvent::DeleteTimeSelection, AppEvent::Clipboard(ClipboardEvent::CutTimeSelection)] {
            let mut app = app_with_clips(&[(1, 0.0, 8.0)]);
            let before = app.cur.song_doc.song().clip_contents.clone();
            set_range(&mut app, start, 4.5);
            app.handle_event(event);
            assert_eq!(spans(&app), left);
            assert_eq!(app.cur.song_doc.song().clip_contents, before);
        }
    }
}

#[test]
fn 範囲の_j_は結果クリップが範囲そのものになる() {
    // 素材は 6〜10 にしか無いが、範囲 4〜12 で結合すると前後に空白が付く。
    let mut app = app_with_clips(&[(1, 6.0, 4.0)]);
    set_range(&mut app, 4.0, 12.0);
    app.handle_event(glue());
    assert_eq!(spans(&app), vec![(4.0, 8.0)], "結果クリップ = 範囲そのもの");
    // 素材は content の 2〜6 拍目 (= song 6〜10) に居る。
    let song = app.cur.song_doc.song();
    let clip = &song.tracks[0].clips[0];
    let notes = song.clip_notes(clip);
    let first = notes.iter().map(|n| n.start_beat).fold(f64::INFINITY, f64::min);
    assert!((first - 2.0).abs() < 1e-9, "先頭に 2 拍の空白が付く: got {first}");
}

#[test]
fn 範囲の_j_ははみ出した部分を分割して残す() {
    // A [0,16) に範囲 4〜12 → 0-4 / 4-12 (結合) / 12-16 の 3 つ。
    let mut app = app_with_clips(&[(1, 0.0, 16.0)]);
    set_range(&mut app, 4.0, 12.0);
    app.handle_event(glue());
    assert_eq!(spans(&app), vec![(0.0, 4.0), (4.0, 8.0), (12.0, 4.0)]);
}

#[test]
fn 範囲のミュートは範囲部分だけを消音する() {
    let mut app = app_with_clips(&[(1, 0.0, 16.0)]);
    set_range(&mut app, 4.0, 12.0);
    app.apply_mute_time_selection();
    let song = app.cur.song_doc.song();
    let mut got: Vec<(f64, bool)> =
        song.tracks[0].clips.iter().map(|c| (c.start_beat, c.muted)).collect();
    got.sort_by(|a, b| a.0.total_cmp(&b.0));
    assert_eq!(got, vec![(0.0, false), (4.0, true), (12.0, false)]);
}

#[test]
fn クリップを選ぶと範囲がその占有区間になる() {
    let mut app = app_with_clips(&[(1, 4.0, 8.0)]);
    app.handle_event(AppEvent::SelectClip { target: key(1), additive: false });
    let sel = app.cur.selection.time.as_ref().expect("範囲が立つ");
    assert_eq!((sel.start_beat, sel.end_beat), (4.0, 12.0));
    assert_eq!(app.selected_clip_refs(), vec![key(1)]);
}

#[test]
fn ctrl_クリックで離れた_2_クリップを拾うと間のクリップも入る() {
    // Live 実機と同じ — 選択は単一の連続区間なので、間のクリップも範囲に入る。
    let mut app = app_with_clips(&[(1, 0.0, 4.0), (2, 4.0, 4.0), (3, 8.0, 4.0)]);
    app.handle_event(AppEvent::SelectClip { target: key(1), additive: false });
    app.handle_event(AppEvent::SelectClip { target: key(3), additive: true });
    let sel = app.cur.selection.time.as_ref().expect("範囲が立つ");
    assert_eq!((sel.start_beat, sel.end_beat), (0.0, 12.0));
    assert_eq!(app.selected_clip_refs(), vec![key(1), key(2), key(3)]);
}

#[test]
fn 範囲の_copy_は前後の空白ごと運ぶ() {
    // 範囲 4〜12 で素材は 6〜10。貼った先でも先頭 2 拍の空白が保たれる。
    let mut app = app_with_clips(&[(1, 6.0, 4.0)]);
    set_range(&mut app, 4.0, 12.0);
    let (json, count) = app.copy_time_selection_clip().expect("コピーできる");
    assert_eq!(count, 1);
    assert!(json.contains("\"start_beat\":2.0"), "範囲の先頭からの相対位置で運ぶ: {json}");
}

#[test]
fn アレンジで引いた範囲がピアノロールの表示クリップになる() {
    let mut app = app_with_clips(&[(1, 0.0, 8.0), (2, 8.0, 8.0)]);
    set_range(&mut app, 4.0, 12.0);
    assert_eq!(
        app.selected_clip_refs(),
        vec![key(1), key(2)],
        "範囲と交差するクリップが選択される"
    );
    assert_eq!(
        app.shown_pianoroll_clips(),
        vec![key(1), key(2)],
        "その MIDI クリップがピアノロールに出る"
    );
    assert_eq!(app.pianoroll_target_clip(), Some(key(1)), "対象は範囲の先頭に近い方");
}

/// 同じトラックの 2 つを開いてノートを選んでも両方出たまま。声などの相手は、尻が隣へかかるノートでもそのノートのクリップだけ。
/// アレンジで選び直せば、選んだものだけになる。
#[test]
fn ノートを選んでも開いているクリップは変わらず_相手はそのノートのクリップだけ() {
    let mut app = app_with_clips(&[(1, 0.0, 8.0), (2, 8.0, 8.0)]);
    app.edit_song(|song| song.notes_in_clip_mut(key(1)).unwrap()[7].duration_beats = 3.0);
    set_range(&mut app, 0.0, 16.0);
    app.handle_event(AppEvent::SelectNote { note: NoteKey { clip: key(1), note: 8 }, additive: false });
    assert_eq!(app.shown_pianoroll_clips(), vec![key(1), key(2)]);
    assert_eq!(app.inspector_target_refs(), vec![key(1)]);
    assert!(AppData::pianoroll_lock_rows_in(&[key(1), key(2)]).is_empty(), "1 トラックだけなら右側の一覧もロックも無い");
    // アレンジの Ctrl+クリックは、いまの相手のクリップに足す。
    app.handle_event(AppEvent::SelectClip { target: key(2), additive: true });
    assert_eq!(app.selected_clip_refs(), vec![key(1), key(2)]);
    app.handle_event(AppEvent::SelectClip { target: key(2), additive: false });
    assert_eq!(app.shown_pianoroll_clips(), vec![key(2)]);
}

/// 選んでいるノートのクリップだけが消えても、残りは開いたまま相手になる (同じトラックの別のクリップが相手にならない)。
#[test]
fn 選んだノートのクリップが消えたら開いている残りが相手になる() {
    let mut app = app_with_clips(&[(1, 0.0, 8.0), (2, 8.0, 8.0)]);
    set_range(&mut app, 0.0, 16.0);
    app.handle_event(AppEvent::SelectNote { note: NoteKey { clip: key(2), note: 1 }, additive: false });
    app.edit_song(|song| {
        let clips = &mut song.tracks[0].clips;
        clips[1].id = 3;
        clips.push(Clip { id: 4, start_beat: 20.0, ..clips[1].clone() });
    });
    app.handle_event(AppEvent::Undo);
    app.handle_event(AppEvent::Redo);
    assert_eq!(app.shown_pianoroll_clips(), vec![key(1)]);
    assert_eq!(app.inspector_target_refs(), vec![key(1)]);
}

/// ノートの範囲を割ってミュートした後、同じキーで戻せる。
#[test]
fn ノートを選んだままのミュートは_2_回で戻る() {
    let mut app = app_with_clips(&[(1, 0.0, 8.0)]);
    app.handle_event(AppEvent::SelectClip { target: key(1), additive: false });
    app.handle_event(AppEvent::SelectNote { note: NoteKey { clip: key(1), note: 3 }, additive: false });
    let muted = |app: &AppData| app.cur.song_doc.song().tracks[0].clips.iter().filter(|c| c.muted).count();
    app.handle_event(AppEvent::Range(RangeEvent::Mute));
    assert_eq!(muted(&app), 1);
    app.handle_event(AppEvent::Range(RangeEvent::Mute));
    assert_eq!(muted(&app), 0);
}

#[test]
fn 矢印キーの範囲ナッジは中身も範囲も一緒に動く() {
    let mut app = app_with_clips(&[(1, 0.0, 16.0)]);
    set_range(&mut app, 4.0, 8.0);
    // 矢印キー (←→) の経路。 素材を動かすのはこの 1 本だけ。
    app.nudge_time_selection(4.0);
    // 4〜8 の中身が 8〜12 へ移り、元の場所は空く。
    assert_eq!(spans(&app), vec![(0.0, 4.0), (8.0, 4.0), (12.0, 4.0)]);
    let sel = app.cur.selection.time.as_ref().expect("範囲は残る");
    assert_eq!((sel.start_beat, sel.end_beat), (8.0, 12.0), "範囲も一緒に動く");
}

#[test]
fn 範囲ナッジは曲頭より前へ行かない() {
    let mut app = app_with_clips(&[(1, 0.0, 8.0)]);
    set_range(&mut app, 0.0, 4.0);
    app.nudge_time_selection(-4.0);
    let sel = app.cur.selection.time.as_ref().expect("範囲は残る");
    assert_eq!((sel.start_beat, sel.end_beat), (0.0, 4.0), "曲頭で止まる");
}

#[test]
fn 選択外のクリップのヘッダを掴んだら_その区間だけが動いて選択になる() {
    // クリップヘッダのドラッグは `move_time_range` 1 本 (矢印キーのナッジと同じ口)。
    // 掴んだクリップに範囲が掛かっていなければ、その占有区間が範囲になる。
    let mut app = app_with_clips(&[(1, 0.0, 4.0), (2, 8.0, 4.0)]);
    set_range(&mut app, 0.0, 4.0);
    app.move_time_range(8.0, 12.0, 4.0, &[(TRACK, TRACK)]);
    assert_eq!(spans(&app), vec![(0.0, 4.0), (12.0, 4.0)]);
    let sel = app.cur.selection.time.as_ref().expect("範囲が立つ");
    assert_eq!((sel.start_beat, sel.end_beat), (12.0, 16.0), "動かした先が新しい選択");
}

#[test]
fn 範囲の複製は元を残して窓を詰めて置く() {
    // Ctrl+ドラッグ。 元クリップは 1 拍も割らず、複製だけが範囲の窓を持つ。
    let mut app = app_with_clips(&[(1, 0.0, 16.0)]);
    set_range(&mut app, 4.0, 8.0);
    app.copy_time_range(4.0, 8.0, 8.0, &[(TRACK, TRACK)], false);
    // 行き先 [12,16) は上書き規則で元クリップから削り取られる。
    assert_eq!(spans(&app), vec![(0.0, 12.0), (12.0, 4.0)]);
    let song = app.cur.song_doc.song();
    let copy = song.tracks[0].clips.iter().find(|c| c.start_beat == 12.0).expect("複製がある");
    assert!(
        (copy.content_offset_beats - 4.0).abs() < 1e-9,
        "範囲の頭 (content の 4 拍目) から見せる: got {}",
        copy.content_offset_beats
    );
}

#[test]
fn ピアノロールの_d_は範囲の長さぶん送る() {
    // 裏拍 1 音だけのパターン。 外接 span (1 拍) ではなく**範囲の長さ** 4 拍ぶん送る
    // — 外接で送るとグリッドから外れて、実機で「複製できない」になる。
    let mut app = app_with_clips(&[(1, 0.0, 16.0)]);
    let clip = key(1);
    app.edit_song(|song| {
        let cid = song.tracks[0].clips[0].content_id;
        if let Some(common::model::ClipContent::Midi(midi)) = song.clip_contents.get_mut(&cid) {
            midi.notes = vec![Note {
                id: 1,
                start_beat: 1.5,
                duration_beats: 0.5,
                pitch: 60,
                velocity: 100,
                lyric: None,
                muted: false,
                probability: 100,
            }];
            midi.next_note_id = 2;
        }
    });
    app.handle_event(AppEvent::SetTimeSelection {
        start_beat: 0.0,
        end_beat: 4.0,
        lanes: vec![LaneRef::KeyTrack { clip, pitch: 60 }],
    });
    app.handle_event(AppEvent::DuplicateSelectedNotes);
    let song = app.cur.song_doc.song();
    let mut starts: Vec<f64> =
        song.clip_notes(&song.tracks[0].clips[0]).iter().map(|n| n.start_beat).collect();
    starts.sort_by(f64::total_cmp);
    assert_eq!(starts, vec![1.5, 5.5], "裏拍の位置が保たれる");
    let sel = app.cur.selection.time.as_ref().expect("範囲は残る");
    assert_eq!((sel.start_beat, sel.end_beat), (4.0, 8.0), "範囲も 1 つ後ろへ送る");
}

#[test]
fn 範囲の複製を連打しても行き先に居たクリップを巻き込まない() {
    // A [0,4) を選び、D 相当を 2 回。 行き先 [4,8) には別クリップ B が居る。
    // 1 回目で B は上書き規則で消え、範囲 [4,8) には複製しか居ない。 2 回目は
    // その 1 本だけを複製する — 旧実装は B ごと選択に巻き込んで雪だるまになった。
    let mut app = app_with_clips(&[(1, 0.0, 4.0), (2, 4.0, 4.0)]);
    app.handle_event(AppEvent::SelectClip { target: key(1), additive: false });
    for _ in 0..2 {
        let sel = app.cur.selection.time.as_ref().expect("範囲が立つ").clone();
        app.copy_time_range(
            sel.start_beat,
            sel.end_beat,
            sel.len_beats(),
            &[(TRACK, TRACK)],
            false,
        );
    }
    assert_eq!(spans(&app), vec![(0.0, 4.0), (4.0, 4.0), (8.0, 4.0)]);
    let sel = app.cur.selection.time.as_ref().expect("範囲が立つ");
    assert_eq!((sel.start_beat, sel.end_beat), (8.0, 12.0));
    assert_eq!(app.selected_clip_refs().len(), 1, "選択は複製 1 本だけ");
}

#[test]
fn ピアノロールの複製は行き先のノートを上書きする() {
    // 範囲 [0,4) に 1.5 拍の音、行き先 [4,8) には 5.0 拍に別の音 (同じ鍵盤行)。
    // 複製後、行き先に残るのは複製した 5.5 拍だけ。
    let mut app = app_with_clips(&[(1, 0.0, 16.0)]);
    let clip = key(1);
    app.edit_song(|song| {
        let cid = song.tracks[0].clips[0].content_id;
        if let Some(common::model::ClipContent::Midi(midi)) = song.clip_contents.get_mut(&cid) {
            midi.notes = vec![
                Note { id: 1, start_beat: 1.5, duration_beats: 0.5, pitch: 60, velocity: 100, lyric: None, muted: false, probability: 100 },
                Note { id: 2, start_beat: 5.0, duration_beats: 0.5, pitch: 60, velocity: 100, lyric: None, muted: false, probability: 100 },
            ];
            midi.next_note_id = 3;
        }
    });
    app.handle_event(AppEvent::SetTimeSelection {
        start_beat: 0.0,
        end_beat: 4.0,
        lanes: vec![LaneRef::KeyTrack { clip, pitch: 60 }],
    });
    app.handle_event(AppEvent::DuplicateSelectedNotes);
    let song = app.cur.song_doc.song();
    let mut starts: Vec<f64> =
        song.clip_notes(&song.tracks[0].clips[0]).iter().map(|n| n.start_beat).collect();
    starts.sort_by(f64::total_cmp);
    assert_eq!(starts, vec![1.5, 5.5], "行き先に元から居た 5.0 は消える");
}

#[test]
fn オートメーションクリップを選ぶと範囲もそこへ移る() {
    // 実機報告: MIDI クリップを選んだあと Z を押すと、選んで見えていない
    // オートメーションクリップへズームした。 原因は「範囲は MIDI クリップのまま /
    // last_edit_select だけ automation」 という食い違い。 選択の SSoT は範囲 1 本
    // なので、automation クリップを選んだら範囲もそこへ張り直す。
    let mut app = app_with_clips(&[(1, 0.0, 8.0)]);
    app.edit_song(|song| {
        let cid = song.alloc_content(
            ClipContent::Automation(AutomationContent::default()),
            String::new(),
        );
        song.tracks[0].automation_lanes = vec![AutomationLane {
            id: 1,
            clips: vec![AutomationClip {
                id: 1,
                name: String::new(),
                start_beat: 12.0,
                length_beats: 4.0,
                content_id: cid,
                content_offset_beats: 0.0,
                color: None,
            }],
            next_clip_id: 2,
            ..AutomationLane::new(
                AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume),
                1.0,
            )
        }];
    });
    app.handle_event(AppEvent::SelectClip { target: key(1), additive: false });
    assert_eq!(app.selected_clip_refs(), vec![key(1)]);
    app.handle_event(AppEvent::SelectAutomationClips(vec![common::model::AutomationClipKey { track: TRACK, lane: 1, clip: 1 }]));
    let sel = app.cur.selection.time.as_ref().expect("範囲が立つ");
    assert_eq!((sel.start_beat, sel.end_beat), (12.0, 16.0), "範囲が automation クリップへ移る");
    assert!(app.selected_clip_refs().is_empty(), "MIDI クリップの選択表示は外れる");
}

/// クリップ `[0, 8)` のトラックに、音量のレーン (id 1) を足す: `[0, 8)` で 0.2 → 1.4 へ曲がりながら上がる。
fn app_with_followed_clip() -> AppData {
    let mut app = app_with_clips(&[(1, 0.0, 8.0)]);
    app.ui_prefs.automation_follows_clips = true;
    app.edit_song(|song| {
        let shape = [(0.0, 0.2, AutomationCurve::Hold), (8.0, 1.4, AutomationCurve::Arc { bend: 2.0 })];
        let content_id =
            song.alloc_content(ClipContent::Automation(AutomationContent::from_points(shape)), "形".into());
        let mut lane =
            AutomationLane { id: 1, ..AutomationLane::new(AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume), 1.0) };
        lane.place_clip(AutomationClip { start_beat: 0.0, length_beats: 8.0, content_id, ..AutomationClip::default() });
        song.tracks[0].automation_lanes = vec![lane];
    });
    app
}

/// トラック 1 の音量のレーンが、曲の拍 `beats` で鳴らす値。
fn followed(app: &AppData, beats: std::ops::Range<u32>) -> Vec<f64> {
    let song = app.cur.song_doc.song();
    let lane = &song.tracks[0].automation_lanes[0];
    beats.map(|b| lane_value_at(lane, &song.clip_contents, f64::from(b) + 0.5)).collect()
}

/// 写しをトラック `track` の `at` 拍へ貼る (`Ctrl+V` と同じ event)。
fn paste_on_track(app: &mut AppData, json: &str, track: u32, at: f64) {
    let env = ClipboardEnvelope::from_json(json).expect("写し");
    let ClipboardPayload::Clips(clips) = env.payload else { panic!("クリップの写し: {:?}", env.payload) };
    let content = PasteContent::Clips {
        clips,
        automation: env.automation,
        source_project_id: env.source_project_id,
        media: env.media,
        dest: ClipPasteDest::Track(track),
        at,
    };
    app.handle_event(AppEvent::Clipboard(ClipboardEvent::Paste { content, origin: PasteOrigin::Clipboard }));
}

#[test]
fn 切り取った範囲を貼り戻すとオートメーションも戻る() {
    let mut app = app_with_followed_clip();
    let before = followed(&app, 0..16);
    set_range(&mut app, 2.0, 6.0);
    let (json, count) = app.copy_time_selection_clip().expect("コピーできる");
    assert_eq!(count, 1);
    app.handle_event(AppEvent::Clipboard(ClipboardEvent::CutTimeSelection));
    assert_eq!(followed(&app, 2..6), [1.0; 4], "切り取った所はレーンの既定値");

    // 元の所へ貼れば元どおり、先へ貼れば同じ動きがそこで鳴る。どちらも 1 手で戻せる。
    paste_on_track(&mut app, &json, TRACK, 2.0);
    assert_eq!(followed(&app, 0..16), before);
    assert_eq!(spans(&app), vec![(0.0, 2.0), (2.0, 4.0), (6.0, 2.0)]);
    paste_on_track(&mut app, &json, TRACK, 10.0);
    assert_eq!(followed(&app, 10..14), before[2..6]);
    app.handle_event(AppEvent::Undo);
    assert_eq!(followed(&app, 0..16), before);
    assert_eq!(spans(&app).len(), 3);
}

#[test]
fn 別のトラックへ貼ると_オートメーションは付いていかない() {
    let mut app = app_with_followed_clip();
    let other = 7;
    app.edit_song(|song| song.tracks.push(daw_gui::app::track_with(|t| t.id = other)));
    set_range(&mut app, 2.0, 6.0);
    let (json, _) = app.copy_time_selection_clip().expect("コピーできる");
    let before = followed(&app, 0..16);
    paste_on_track(&mut app, &json, other, 2.0);
    let song = app.cur.song_doc.song();
    let track = song.track_by_id(other).expect("行き先");
    assert_eq!((track.clips.len(), track.automation_lanes.len()), (1, 0));
    assert_eq!(followed(&app, 0..16), before, "元のトラックのレーンにも触らない");
    assert!(app.ui_ephemeral.status_message.contains("元のトラックにだけ"), "{}", app.ui_ephemeral.status_message);
}

#[test]
fn 追従を切っていれば_オートメーションは切り取りも写しもしない() {
    let mut app = app_with_followed_clip();
    app.ui_prefs.automation_follows_clips = false;
    let before = followed(&app, 0..16);
    set_range(&mut app, 2.0, 6.0);
    let (json, _) = app.copy_time_selection_clip().expect("コピーできる");
    assert!(ClipboardEnvelope::from_json(&json).expect("写し").automation.is_none());
    app.handle_event(AppEvent::Clipboard(ClipboardEvent::CutTimeSelection));
    assert_eq!(followed(&app, 0..16), before);
}

#[test]
fn レーンの行だけの範囲は_オートメーションクリップとして写る() {
    let mut app = app_with_followed_clip();
    let lane = AutomationLaneKey { track: TRACK, lane: 1 };
    let before = followed(&app, 0..16);
    app.handle_event(AppEvent::SetTimeSelection { start_beat: 2.0, end_beat: 6.0, lanes: vec![LaneRef::Automation(lane)] });
    let (json, count) = app.copy_time_selection_clip().expect("コピーできる");
    let ClipboardPayload::AutomationClips(clips) = ClipboardEnvelope::from_json(&json).expect("写し").payload else {
        panic!("オートメーションクリップの写し");
    };
    app.handle_event(AppEvent::Clipboard(ClipboardEvent::CutTimeSelection));
    assert_eq!(spans(&app), vec![(0.0, 8.0)], "トラックの行は範囲に無いので、クリップは切れない");
    let project = app.cur.song_doc.song().project_id;
    assert_eq!((count, app.paste_automation_clips_at(clips, project, lane, 10.0)), (1, 1));
    for (got, want) in followed(&app, 10..14).iter().zip(&before[2..6]) {
        assert!((got - want).abs() < 1e-6, "{got} (元は {want})");
    }
}

#[test]
fn 選んだクリップの端を動かすと_選択もその幅に付いてくる() {
    let mut app = app_with_clips(&[(1, 0.0, 8.0)]);
    app.handle_event(AppEvent::SelectClip { target: key(1), additive: false });
    app.handle_event(AppEvent::ResizeClip { target: key(1), start_beat: 0.0, length: 6.0, stretch: false });
    // 前の幅 (8 拍) のままだと、複製は 2 拍空いた 8 拍目から始まる。
    app.handle_event(AppEvent::Range(daw_gui::event_range::RangeEvent::Duplicate { unique: false }));
    assert_eq!(spans(&app), vec![(0.0, 6.0), (6.0, 6.0)]);
}

/// 1 小節 (4 拍) のセルを作り、頭に 1 音置いて `[start, end)` を選んだ状態。
/// `arranged` = 同じトラックのアレンジに並べておくクリップ。
fn app_with_cell(arranged: &[(u32, f64, f64)], (start_beat, end_beat): (f64, f64)) -> (AppData, ClipKey) {
    let mut app = app_with_clips(arranged);
    app.create_launcher_cell(daw_gui::event_launcher::LauncherRow::Track(TRACK), 0);
    let cell = key(app.cur.song_doc.song().tracks[0].session_clips[0].clip.id);
    app.handle_event(AppEvent::DrawNote { key: cell, at: start_beat, len: 0.5, pitch: 60, alt: false });
    app.handle_event(AppEvent::SetTimeSelection {
        start_beat,
        end_beat,
        lanes: vec![LaneRef::KeyTrack { clip: cell, pitch: 60 }],
    });
    (app, cell)
}

fn cell_len(app: &AppData) -> f64 {
    app.cur.song_doc.song().tracks[0].session_clips[0].clip.length_beats
}

#[test]
fn セルの複製はアレンジのクリップに邪魔されずにループを伸ばす() {
    // セルは自分の時間軸で回るので、アレンジの同じ拍に何が居ても関係ない。
    for arranged in [&[][..], &[(1, 4.0, 4.0)], &[(1, 6.0, 4.0)], &[(1, 0.0, 16.0)]] {
        let (mut app, _) = app_with_cell(arranged, (0.0, 4.0));
        app.handle_event(AppEvent::DuplicateSelectedNotes);
        assert_eq!(cell_len(&app), 8.0, "アレンジ: {arranged:?}");
    }
}

/// セルのループ `(窓の頭, 窓の終わり)` (content-local 拍)。
fn cell_loop(app: &AppData) -> (f64, f64) {
    app.cur.song_doc.song().tracks[0].session_clips[0].clip.content_window()
}

#[test]
fn セルのループはノートを外に置いた分だけ小節単位で伸びる() {
    let add = |app: &mut AppData, key, start_beat, duration| {
        app.handle_event(AppEvent::DrawNote { key, at: start_beat, len: duration, pitch: 64, alt: false });
    };
    // 描く。
    let (mut app, cell) = app_with_cell(&[(1, 4.0, 4.0)], (0.0, 4.0));
    add(&mut app, cell, 3.0, 1.0);
    assert_eq!(cell_len(&app), 4.0, "ちょうど収まるなら伸びない");
    add(&mut app, cell, 9.0, 0.5);
    assert_eq!(cell_len(&app), 12.0);
    // 描いた 1 手で伸びた分も戻る。
    app.handle_event(AppEvent::Undo);
    assert_eq!(cell_len(&app), 4.0, "1 undo step");
    // 半端な範囲の D も小節単位。
    let (mut app, _) = app_with_cell(&[], (3.0, 4.0));
    app.handle_event(AppEvent::DuplicateSelectedNotes);
    assert_eq!(cell_len(&app), 8.0);
    // 動かす / 貼る。
    let (mut app, _) = app_with_cell(&[], (0.0, 4.0));
    let id = app.selected_note_ids()[0];
    app.handle_event(AppEvent::PlaceNotes(NotePlacement::moving([(id, 4.0, 60)])));
    assert_eq!(cell_len(&app), 8.0);
    let note = Note { start_beat: 0.0, duration_beats: 1.0, pitch: 60, ..Note::default() };
    app.paste_notes_at(vec![note], 8.0);
    assert_eq!(cell_len(&app), 12.0);
}

#[test]
fn 縮めたループは無関係な編集で戻らない() {
    let (mut app, cell) = app_with_cell(&[], (0.0, 4.0));
    app.handle_event(AppEvent::DrawNote { key: cell, at: 5.0, len: 0.5, pitch: 60, alt: false });
    assert_eq!(cell_loop(&app), (0.0, 8.0));
    app.set_cell_loop(cell, 0.0, 4.0);
    app.handle_event(AppEvent::DrawNote { key: cell, at: 1.0, len: 0.5, pitch: 62, alt: false });
    assert_eq!(cell_loop(&app), (0.0, 4.0));
}

#[test]
fn ループの頭を動かしても戻しても選択は同じノートを指す() {
    let (mut app, cell) = app_with_cell(&[], (0.0, 4.0));
    app.handle_event(AppEvent::DrawNote { key: cell, at: 5.0, len: 0.5, pitch: 60, alt: false });
    let before = app.selected_note_ids();
    assert_eq!(before.len(), 1);
    app.set_cell_loop(cell, 4.0, 8.0);
    assert_eq!(cell_loop(&app), (4.0, 8.0));
    assert_eq!(app.selected_note_ids(), before);
    app.handle_event(AppEvent::Undo);
    assert_eq!(cell_loop(&app), (0.0, 8.0));
    assert_eq!(app.selected_note_ids(), before);
    app.set_cell_loop(cell, 4.0, 8.0);
    // ループより前へ描くと頭側へ伸びる (置いたノートは必ず鳴る)。
    app.handle_event(AppEvent::DrawNote { key: cell, at: 3.0, len: 0.5, pitch: 70, alt: false });
    assert_eq!(cell_loop(&app), (0.0, 8.0));
    assert_eq!(app.selected_note_ids().len(), 1, "描いたノートが選択");
}

/// アレンジのクリップも、置いた所がどのクリップでもなければ小節単位で伸びる。曲の拍で置いた所に、そのまま入る。
#[test]
fn アレンジのクリップはノートを外に置いた分だけ小節単位で伸びる() {
    let window_of = |app: &AppData| app.cur.song_doc.song().tracks[0].clips[0].song_window();
    // 中身が窓の頭から始まる / 左を詰めた / 左へ伸ばしたクリップ。どれも見えた所に入る。
    for offset in [0.0, 3.0, -2.0] {
        let seed = || {
            let mut app = app_with_clips(&[(1, 8.0, 4.0), (2, 20.0, 4.0)]);
            app.edit_song(|song| {
                song.notes_in_clip_mut(key(1)).expect("notes").clear();
                song.tracks[0].clips[0].content_offset_beats = offset;
            });
            app.handle_event(AppEvent::SelectClip { target: key(1), additive: false });
            app.handle_event(AppEvent::DrawNote { key: key(1), at: 9.0, len: 1.0, pitch: 60, alt: false });
            app
        };
        let starts = |app: &AppData| -> Vec<f64> {
            let song = app.cur.song_doc.song();
            let clip = &song.tracks[0].clips[0];
            let mut starts: Vec<f64> = song.clip_notes(clip).iter().map(|n| clip.content_to_song_beat(n.start_beat)).collect();
            starts.sort_by(f64::total_cmp);
            starts
        };
        let check = |app: &mut AppData, window: (f64, f64), notes: &[f64], what: &str| {
            assert_eq!(window_of(app), window, "{what} (offset {offset})");
            assert_eq!(starts(app), notes, "{what} (offset {offset})");
            app.handle_event(AppEvent::Undo);
            assert_eq!((window_of(app), starts(app)), ((8.0, 12.0), vec![9.0]), "{what} (offset {offset}): 1 手で戻る");
        };
        let mut app = seed();
        let id = app.selected_note_ids()[0];
        // 描く。右も左も。
        app.handle_event(AppEvent::DrawNote { key: key(1), at: 13.0, len: 0.5, pitch: 62, alt: false });
        check(&mut app, (8.0, 16.0), &[9.0, 13.0], "右へ描く");
        app.handle_event(AppEvent::DrawNote { key: key(1), at: 3.0, len: 0.5, pitch: 62, alt: false });
        check(&mut app, (0.0, 12.0), &[3.0, 9.0], "左へ描く");
        // 動かす。
        app.handle_event(AppEvent::PlaceNotes(NotePlacement::moving([(id, 7.0, 60)])));
        check(&mut app, (4.0, 12.0), &[7.0], "左へ動かす");
        // 貼る。
        let note = Note { start_beat: 0.0, duration_beats: 1.0, pitch: 64, ..Note::default() };
        app.paste_notes_at(vec![note.clone()], 14.0);
        check(&mut app, (8.0, 16.0), &[9.0, 14.0], "貼る");
        // 範囲を後ろへ写す。
        app.handle_event(AppEvent::SetTimeSelection {
            start_beat: 8.0,
            end_beat: 12.0,
            lanes: vec![LaneRef::KeyTrack { clip: key(1), pitch: 60 }],
        });
        app.handle_event(AppEvent::DuplicateSelectedNotes);
        check(&mut app, (8.0, 16.0), &[9.0, 13.0], "複製");
        // 長くする。
        let wants = vec![NoteWant { source: NoteSource::Move(id), start: 9.0, len: Some(5.0), pitch: 60 }];
        app.handle_event(AppEvent::PlaceNotes(NotePlacement { kind: PlaceKind::Resize, wants, alt: false }));
        check(&mut app, (8.0, 16.0), &[9.0], "長くする");
        // 隣のクリップの上に貼ると、隣のものになる。
        assert_eq!(app.paste_notes_at(vec![note.clone()], 21.0), 1);
        assert_eq!((window_of(&app), starts(&app)), ((8.0, 12.0), vec![9.0]));
        assert_eq!(app.selected_note_ids().iter().map(|k| k.clip).collect::<Vec<_>>(), [key(2)]);
        assert_eq!(app.shown_pianoroll_clips(), [key(1), key(2)], "隣も一緒に開く");
        app.handle_event(AppEvent::Undo);
        // ノートの入らないクリップの上には置けない。何も変わらず、理由が出る。
        app.edit_song(|song| {
            let id = song.tracks[0].clips[1].content_id;
            song.clip_contents.insert(id, ClipContent::Audio(common::model::AudioContent::default()));
        });
        app.handle_event(AppEvent::SetPianoRollTargetClip(key(1)));
        assert_eq!(app.paste_notes_at(vec![note], 21.0), 0);
        assert_eq!((window_of(&app), starts(&app)), ((8.0, 12.0), vec![9.0]));
        assert!(app.ui_ephemeral.status_message.contains("ノートの入らないクリップ"), "{}", app.ui_ephemeral.status_message);
    }
}

/// 複製の行き先が次のクリップなら、写しはそのクリップのものになり、その範囲の同じ高さのノートと置き換わる。写しが
/// 選ばれているので、続けて押せる。
#[test]
fn 複製が次のクリップに落ちても続けて複製できる() {
    let mut app = app_with_clips(&[(1, 0.0, 4.0), (2, 4.0, 4.0), (3, 8.0, 4.0)]);
    app.edit_song(|song| {
        song.notes_in_clip_mut(key(1)).expect("notes").retain(|n| n.start_beat == 1.0);
        song.notes_in_clip_mut(key(3)).expect("notes").iter_mut().for_each(|n| n.pitch = 72);
    });
    app.handle_event(AppEvent::SelectClip { target: key(1), additive: false });
    app.handle_event(AppEvent::SetTimeSelection {
        start_beat: 0.0,
        end_beat: 4.0,
        lanes: vec![LaneRef::KeyTrack { clip: key(1), pitch: 60 }],
    });
    let notes = |app: &AppData, clip| {
        let song = app.cur.song_doc.song();
        let mut notes: Vec<(f64, u8)> =
            song.clip_notes(song.clip_by_key(key(clip)).expect("clip")).iter().map(|n| (n.start_beat, n.pitch)).collect();
        notes.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        notes
    };
    let before = [1, 2, 3].map(|clip| notes(&app, clip));
    app.handle_event(AppEvent::DuplicateSelectedNotes);
    assert_eq!((notes(&app, 1), notes(&app, 2)), (vec![(1.0, 60)], vec![(1.0, 60)]));
    assert_eq!(app.selected_note_ids().iter().map(|k| k.clip).collect::<Vec<_>>(), [key(2)]);
    app.handle_event(AppEvent::DuplicateSelectedNotes);
    assert_eq!(notes(&app, 3), [(0.0, 72), (1.0, 60), (1.0, 72), (2.0, 72), (3.0, 72)], "別の高さは残る");
    assert_eq!(app.shown_pianoroll_clips(), [key(1), key(2), key(3)]);
    app.handle_event(AppEvent::Undo);
    app.handle_event(AppEvent::Undo);
    assert_eq!([1, 2, 3].map(|clip| notes(&app, clip)), before);
}

/// 1 行に並ぶ 2 つの 1 小節のセルを両方開く。 `linked` なら中身を共有し、窓は [0,4) と [4,8)。
fn app_with_two_cells(linked: bool) -> (AppData, ClipKey, ClipKey) {
    use daw_gui::event_launcher::{LauncherCellKey, LauncherRow};
    let mut app = app_with_clips(&[]);
    app.create_launcher_cell(LauncherRow::Track(TRACK), 0);
    app.create_launcher_cell(LauncherRow::Track(TRACK), 1);
    let ids: Vec<u32> = app.cur.song_doc.song().tracks[0].session_clips.iter().map(|c| c.clip.id).collect();
    let (a, b) = (key(ids[0]), key(ids[1]));
    if linked {
        app.edit_song(|song| {
            let cells = &mut song.tracks[0].session_clips;
            cells[1].clip.content_id = cells[0].clip.content_id;
            cells[1].clip.content_offset_beats = 4.0;
        });
    }
    app.cur.selection.selected_launcher_cells = vec![LauncherCellKey::Track(a), LauncherCellKey::Track(b)];
    assert_eq!(app.shown_pianoroll_clips(), vec![a, b]);
    (app, a, b)
}

fn loops(app: &AppData) -> Vec<(f64, f64)> {
    app.cur.song_doc.song().tracks[0].session_clips.iter().map(|c| c.clip.content_window()).collect()
}

#[test]
fn 同じ中身を別の窓で見るセルは_どちらかで鳴るなら伸びない() {
    let (mut app, a, b) = app_with_two_cells(true);
    app.handle_event(AppEvent::DrawNote { key: a, at: 1.0, len: 0.5, pitch: 60, alt: false });
    app.handle_event(AppEvent::DrawNote { key: b, at: 5.0, len: 0.5, pitch: 60, alt: false });
    assert_eq!(loops(&app), vec![(0.0, 4.0), (4.0, 8.0)]);
    app.handle_event(AppEvent::DrawNote { key: b, at: 9.0, len: 0.5, pitch: 60, alt: false });
    assert_eq!(loops(&app), vec![(0.0, 4.0), (4.0, 12.0)], "描いた側だけ");
}

#[test]
fn 複製したノートの無いセルは伸びない() {
    let (mut app, a, b) = app_with_two_cells(false);
    app.handle_event(AppEvent::DrawNote { key: a, at: 0.0, len: 0.5, pitch: 60, alt: false });
    app.handle_event(AppEvent::SetTimeSelection {
        start_beat: 0.0,
        end_beat: 4.0,
        lanes: [a, b].map(|clip| LaneRef::KeyTrack { clip, pitch: 60 }).to_vec(),
    });
    app.handle_event(AppEvent::DuplicateSelectedNotes);
    assert_eq!(loops(&app), vec![(0.0, 8.0), (0.0, 4.0)]);
}

#[test]
fn 共有セルで動かす_複製すると_元々鳴っていたセルが伸びる() {
    let (mut app, a, b) = app_with_two_cells(true);
    app.handle_event(AppEvent::DrawNote { key: b, at: 5.0, len: 0.5, pitch: 60, alt: false });
    // 両方のセルの行を選ぶ (Ctrl+A と同じ形)。代表は先頭のセルだが、鳴っていたのは b。
    app.cur.peph.pianoroll_focus_clip = Some(a);
    app.handle_event(AppEvent::SetTimeSelection {
        start_beat: 5.0,
        end_beat: 5.5,
        lanes: [a, b].map(|clip| LaneRef::KeyTrack { clip, pitch: 60 }).to_vec(),
    });
    let id = app.selected_note_ids()[0];
    app.handle_event(AppEvent::PlaceNotes(NotePlacement::moving([(id, 9.0, 60)])));
    assert_eq!(loops(&app), vec![(0.0, 4.0), (4.0, 12.0)]);
}

#[test]
fn 複製は範囲より長いノートの尻まで伸びる() {
    let (mut app, a, _) = app_with_two_cells(false);
    app.handle_event(AppEvent::DrawNote { key: a, at: 0.0, len: 4.0, pitch: 60, alt: false });
    app.handle_event(AppEvent::SetTimeSelection {
        start_beat: 0.0,
        end_beat: 2.0,
        lanes: vec![LaneRef::KeyTrack { clip: a, pitch: 60 }],
    });
    app.handle_event(AppEvent::DuplicateSelectedNotes);
    assert_eq!(loops(&app)[0], (0.0, 8.0));
}

#[test]
fn セルのノートを選んだまま時間を削除しても曲は切れない() {
    let mut app = app_with_clips(&[(1, 0.0, 8.0)]);
    app.create_launcher_cell(daw_gui::event_launcher::LauncherRow::Track(TRACK), 0);
    let cell = key(app.cur.song_doc.song().tracks[0].session_clips[0].clip.id);
    app.handle_event(AppEvent::DrawNote { key: cell, at: 1.0, len: 1.0, pitch: 60, alt: false });
    let before = app.cur.song_doc.song().tracks[0].clips.clone();
    app.handle_event(AppEvent::DeleteTime);
    assert_eq!(app.cur.song_doc.song().tracks[0].clips, before);
}

#[test]
fn 時間のコマンドの後の選択は_消したら消え_足したら足した時間になる() {
    let mut app = app_with_clips(&[(1, 0.0, 16.0)]);
    set_range(&mut app, 4.0, 8.0);
    let (_, copy) = app.copy_time_clip().expect("前提: 範囲がある");
    let source_project_id = app.cur.song_doc.song().project_id;
    for (what, event, want) in [
        ("削除", AppEvent::DeleteTime, None),
        ("カット", AppEvent::CutTime, None),
        ("複製", AppEvent::DuplicateTime, Some((8.0, 12.0))),
        ("無音の挿入", AppEvent::InsertSilence, Some((4.0, 8.0))),
        ("貼り付け", AppEvent::PasteTime { copy: Box::new(copy), source_project_id }, Some((4.0, 8.0))),
    ] {
        set_range(&mut app, 4.0, 8.0);
        app.handle_event(event);
        assert_eq!(app.time_selection().map(|t| (t.start_beat, t.end_beat)), want, "{what}");
    }
}

#[test]
fn 時間は写した曲の中にだけ貼れて_貼り先の無い数を知らせる() {
    let mut app = app_with_clips(&[(1, 0.0, 8.0)]);
    app.edit_song(|song| {
        let clips = song.tracks[0].clips.clone();
        song.tracks.push(Track { id: 50, clips, next_clip_id: 100, ..Track::default() });
    });
    set_range(&mut app, 4.0, 8.0);
    let (_, copy) = app.copy_time_clip().expect("前提: 範囲がある");
    let source_project_id = app.cur.song_doc.song().project_id;
    let paste = |source_project_id| AppEvent::PasteTime { copy: Box::new(copy.clone()), source_project_id };

    let (before, depth) = (app.cur.song_doc.song().clone(), app.cur.song_doc.undo_depth());
    app.handle_event(paste(source_project_id.wrapping_add(1)));
    assert_eq!((app.cur.song_doc.song(), app.cur.song_doc.undo_depth()), (&before, depth), "別の曲の写しでは何も変えない");
    assert!(app.ui_ephemeral.status_message.contains("コピーした曲の中にだけ"), "{}", app.ui_ephemeral.status_message);

    app.edit_song(|song| song.tracks.retain(|t| t.id != 50));
    app.handle_event(paste(source_project_id));
    assert_eq!(app.cur.song_doc.song().tracks[0].clips.len(), 3, "残っているトラックには貼る (前の片・貼ったもの・後ろの片)");
    assert!(app.ui_ephemeral.status_message.contains(" 1 個は貼れません"), "{}", app.ui_ephemeral.status_message);
}

/// 2 本のトラックに置いた同じ中身のクリップを、一緒に割る。割った片は全部同じ中身を見たまま。後ろの片は手で作ったものなので、
/// 口パクの自動生成が作り直す対象 (`auto_lipsync`) から外れる。
#[test]
fn 一緒に割った片は同じ中身を見て_口パクの自動生成は先頭の片だけに残る() {
    let split = AppEvent::SplitJoin(SplitJoinEvent::Split { surface: SplitSurface::Clips, at: SplitAt::Cursor { snap: false } });
    for (what, event, pieces) in [("E", split, 2), ("Q", AppEvent::Range(RangeEvent::Mute), 3)] {
        let mut app = app_with_clips(&[(1, 0.0, 8.0)]);
        app.edit_song(|song| {
            song.tracks[0].clips[0].auto_lipsync = true;
            let clips = song.tracks[0].clips.clone();
            song.tracks.push(Track { id: 50, clips, next_clip_id: 100, ..Track::default() });
        });
        let lanes = vec![LaneRef::Track(TRACK), LaneRef::Track(50)];
        app.handle_event(AppEvent::SetTimeSelection { start_beat: 2.5, end_beat: 5.5, lanes });
        app.cur.peph.arrangement_hover_beat = Some(2.5);

        app.handle_event(event);

        let tracks = &app.cur.song_doc.song().tracks;
        let contents: std::collections::BTreeSet<_> = tracks.iter().flat_map(|t| &t.clips).map(|c| c.content_id).collect();
        assert_eq!(tracks.iter().map(|t| t.clips.len()).collect::<Vec<_>>(), [pieces, pieces], "{what}: 片の数");
        assert_eq!(contents.len(), 1, "{what}: 中身が分かれた");
        let auto = |t: &Track| t.clips.iter().filter(|c| c.auto_lipsync).map(|c| c.id).collect::<Vec<_>>();
        assert_eq!(tracks.iter().map(auto).collect::<Vec<_>>(), [[1], [1]], "{what}: 自動生成の対象は先頭の片だけ");
    }
}
