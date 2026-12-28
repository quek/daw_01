//! r.md #64 (MIDI エディタの編集ロック) + r.md #67 (カーソルキーでノート編集) の回帰テスト。
//!
//! どちらも `AppData::handle_event` (= コマンド層) で完結するので widget を回さずに検証する。
//! キー → shortcut → event の配線は `view::shortcuts` の unit test と実機確認が担当。

use std::sync::Arc;

use common::model::{Clip, ClipContent, ClipKey, ContentId, MidiContent, Note};
use common::protocol::{AudioCommand, PluginCommand};
use common::scale::{Scale, ScaleChange};
use tokio::sync::mpsc;

use daw_gui::app::{track_with, AppData, AppEvent, NoteKey, NotePlacement, QuantizePitchTarget};
use daw_gui::dispatcher::{
    BackgroundDispatcher, JobDispatcher, NoopJobDispatcher, RecordingDispatcher,
};
use daw_gui::event::NudgeStep;

fn build_app() -> AppData {
    let (audio_tx, _audio_rx) = mpsc::unbounded_channel::<AudioCommand>();
    let (plugin_tx, _plugin_rx) = mpsc::unbounded_channel::<PluginCommand>();
    let event_dispatcher: Arc<dyn BackgroundDispatcher> = RecordingDispatcher::new();
    let job_dispatcher: Arc<dyn JobDispatcher> = Arc::new(NoopJobDispatcher);
    AppData::new(
        audio_tx,
        plugin_tx,
        None,
        None,
        event_dispatcher,
        job_dispatcher,
        None,
        None,
        48_000,
    )
}

fn mk_note(pitch: u8, start: f64, len: f64) -> Note {
    Note { pitch, start_beat: start, duration_beats: len, velocity: 100, ..Note::default() }
}

/// track/clip を `specs` のぶんだけ作る (1 track = 1 clip、track_id = 1 + i、clip_id = 10 + i)。ノートの id は
/// 各クリップで並び順に 1 から。戻り値は各クリップの `ClipKey` (選択に使う)。
fn setup_tracks(app: &mut AppData, specs: &[Vec<Note>]) -> Vec<ClipKey> {
    let specs = specs.to_vec();
    app.edit_song(|song| {
        song.tracks.clear();
        for (i, notes) in specs.into_iter().enumerate() {
            let cid: ContentId = song.alloc_content_id();
            let mut content = ClipContent::Midi(MidiContent { notes, ..MidiContent::default() });
            content.ensure_element_ids();
            song.clip_contents.insert(cid, content);
            song.tracks.push(track_with(|t| {
                t.id = 1 + i as u32;
                t.name = format!("T{i}");
                t.clips = vec![Clip {
                    id: 10 + i as u32,
                    content_id: cid,
                    start_beat: 0.0,
                    length_beats: 32.0,
                    ..Clip::default()
                }];
            }));
        }
    });
    (0..app.cur.song_doc.song().tracks.len())
        .map(|i| ClipKey { track_id: 1 + i as u32, clip_id: 10 + i as u32 })
        .collect()
}

fn show_clips(app: &mut AppData, keys: &[ClipKey]) {
    app.handle_event(AppEvent::SetClipSelection(keys.to_vec()));
}

fn notes_of(app: &AppData, track: usize) -> Vec<Note> {
    let song = app.cur.song_doc.song();
    let clip = &song.tracks[track].clips[0];
    song.clip_notes(clip).to_vec()
}

/// 既定グリッド (1/16 = 0.25 拍) を使うため snap を明示的に有効化する。
fn enable_grid(app: &mut AppData) {
    app.cur.view.pianoroll_snap_enabled = true;
    app.cur.view.pianoroll_snap_choice = daw_gui::view::snap::CHOICE_PIANOROLL_DEFAULT; // 1/16
}

// ============================================================
// r.md #64 — ロックの効力は「解除 UI が出ている」 ことから導かれる
// ============================================================

/// 詰みの再現と修正: 2 クリップ表示でトラックをロック → そのトラック 1 つだけの表示に絞ると
/// **ロックは効かなくなる** (凡例 = 解除ボタンが出ないため)。
/// 旧実装ではロックが効いたまま解除 UI が消え、開き直す以外に復帰できなかった。
#[test]
fn lock_has_no_effect_while_its_toggle_is_offscreen() {
    let mut app = build_app();
    let keys = setup_tracks(&mut app, &[vec![mk_note(60, 1.0, 1.0)], vec![mk_note(64, 1.0, 1.0)]]);
    show_clips(&mut app, &keys);
    app.handle_event(AppEvent::TogglePianoRollTrackLock(1)); // track 0 (id=1) をロック

    // ロックしたトラックのノートを `pitch` へ動かしてみた後の、そのノートの音程。
    let after_move_to = |app: &mut AppData, pitch: u8| {
        app.handle_event(AppEvent::PlaceNotes(NotePlacement::moving([(NoteKey { clip: keys[0], note: 1 }, 1.0, pitch)])));
        notes_of(app, 0)[0].pitch
    };
    assert_eq!(after_move_to(&mut app, 61), 60, "2 クリップ表示中はロックが効く (凡例が出ている)");

    // そのトラックのクリップ 1 つだけを表示 (= 凡例が消える) に絞る。
    show_clips(&mut app, &keys[..1]);
    assert_eq!(after_move_to(&mut app, 62), 62, "単一表示ではロックの解除 UI が無いので、ロックも効かない (r.md #64)");

    // 複数表示に戻すとロックは元どおり効く (ユーザーの意思は保持されている)。
    show_clips(&mut app, &keys);
    assert_eq!(after_move_to(&mut app, 63), 62, "複数表示に戻すとロックが復活する");
}

/// 実効ロック中は既存ノートを動かせない (従来からの効力が壊れていない)。
#[test]
fn locked_track_notes_are_not_moved() {
    let mut app = build_app();
    let keys = setup_tracks(&mut app, &[vec![mk_note(60, 1.0, 1.0)], vec![mk_note(64, 1.0, 1.0)]]);
    show_clips(&mut app, &keys);
    app.handle_event(AppEvent::TogglePianoRollTrackLock(1));
    app.handle_event(AppEvent::PlaceNotes(NotePlacement::moving([(NoteKey { clip: keys[0], note: 1 }, 9.0, 72)])));
    let n = &notes_of(&app, 0)[0];
    assert!((n.start_beat - 1.0).abs() < 1e-9, "ロック中トラックの note は動かない");
    assert_eq!(n.pitch, 60);

    // Shift+P (ノートを選んでいなければ、選んだクリップの全ノートをスケールへ寄せる) も効かない。D メジャーに C は無い。
    app.edit_song(|song| song.scale_changes.push(ScaleChange { beat: 0.0, root: 2, scale: Scale::Major }));
    let snap_clip = |app: &mut AppData| {
        app.handle_event(AppEvent::QuantizePitchesToScale(QuantizePitchTarget::SelectedClipAllNotes));
        notes_of(app, 0)[0].pitch
    };
    assert_eq!(snap_clip(&mut app), 60, "ロック中は寄らない");
    app.handle_event(AppEvent::TogglePianoRollTrackLock(1));
    assert_ne!(snap_clip(&mut app), 60, "外せば寄る (ロックのせいで寄らなかったことの対)");
}

/// r.md #64 の 2 点目: **新規ノートを生む経路もロックを見る**。
/// 旧実装は「既存ノートは掴めないのに鉛筆では描ける」 という食い違いを起こしていた。
#[test]
fn locked_track_rejects_new_notes_from_every_path() {
    let mut app = build_app();
    let keys = setup_tracks(&mut app, &[vec![], vec![mk_note(64, 1.0, 1.0)]]);
    show_clips(&mut app, &keys);
    app.handle_event(AppEvent::TogglePianoRollTrackLock(1));

    // (a) 鉛筆 / Insert
    app.handle_event(AppEvent::DrawNote { key: keys[0], at: 2.0, len: 1.0, pitch: 60, alt: false });
    assert!(notes_of(&app, 0).is_empty(), "ロック中トラックには新規ノートを描けない");
    assert!(
        app.ui_ephemeral.status_message.contains("ロック"),
        "拒否した理由がステータスバーに出る: {:?}",
        app.ui_ephemeral.status_message
    );

    // (b) 貼り付け (対象 = focus クリップ = ロック中トラック)。
    // 選択 (範囲) は両クリップを覆ったまま、focus だけをロック中クリップへ寄せる —
    // ロックは「複数表示中に他トラックを守る」 機構なので、表示集合は縮めない。
    app.handle_event(AppEvent::SetPianoRollTargetClip(keys[0]));
    assert_eq!(app.paste_notes_at(vec![mk_note(62, 0.0, 1.0)], 4.0), 0, "貼り付けも拒否される");
    assert!(notes_of(&app, 0).is_empty());

    // ロックを外せば通る (= 拒否がロック起因であることの対)。
    app.handle_event(AppEvent::TogglePianoRollTrackLock(1));
    app.handle_event(AppEvent::DrawNote { key: keys[0], at: 2.0, len: 1.0, pitch: 60, alt: false });
    assert_eq!(notes_of(&app, 0).len(), 1, "解除後は描ける");
}

// ============================================================
// r.md #67 — カーソルキーでノートを移動 / 伸縮 / 音程変更
// ============================================================

/// ←/→ はグリッド 1 つ分の **相対** 移動。届いたリピート回数ぶんまとめて適用する。
#[test]
fn arrow_moves_selection_by_one_grid_step() {
    let mut app = build_app();
    let keys = setup_tracks(&mut app, &[vec![mk_note(60, 1.0, 1.0)]]);
    show_clips(&mut app, &keys);
    enable_grid(&mut app);
    app.handle_event(AppEvent::SetNoteSelection(NoteKey::in_clip(keys[0], [1])));

    app.handle_event(AppEvent::NudgeSelectedNoteTime { step: NudgeStep::Grid, steps: 1 });
    assert!((notes_of(&app, 0)[0].start_beat - 1.25).abs() < 1e-9, "1/16 = 0.25 拍 右へ");

    // 1 フレームに 4 回リピートが届いた場合。
    app.handle_event(AppEvent::NudgeSelectedNoteTime { step: NudgeStep::Grid, steps: -4 });
    assert!((notes_of(&app, 0)[0].start_beat - 0.25).abs() < 1e-9, "4 ステップ左 = -1.0 拍");

    // Shift = 1 小節 (4/4 なら 4 拍)。
    app.handle_event(AppEvent::NudgeSelectedNoteTime { step: NudgeStep::Bar, steps: 1 });
    assert!((notes_of(&app, 0)[0].start_beat - 4.25).abs() < 1e-9, "1 小節 = 4 拍 右へ");
}

/// **集合クランプ**: 端に当たった 1 音のために和音が潰れてはいけない。
/// 1 音ずつ 0 で clamp すると団子になり、逆キーを押しても元へ戻らなくなる。
#[test]
fn chord_keeps_its_shape_at_the_left_edge() {
    let mut app = build_app();
    let keys = setup_tracks(
        &mut app,
        &[vec![mk_note(60, 0.0, 1.0), mk_note(64, 0.5, 1.0), mk_note(67, 1.0, 1.0)]],
    );
    show_clips(&mut app, &keys);
    enable_grid(&mut app);
    app.handle_event(AppEvent::SetNoteSelection(NoteKey::in_clip(keys[0], 1..=3)));

    app.handle_event(AppEvent::NudgeSelectedNoteTime { step: NudgeStep::Bar, steps: -1 });
    let starts: Vec<f64> = notes_of(&app, 0).iter().map(|n| n.start_beat).collect();
    assert_eq!(starts, vec![0.0, 0.5, 1.0], "左端で止まり、和音の相対位置は保たれる");

    // 右 → 左と往復して元に戻る (可逆性)。per-note clamp だとここで崩れる。
    app.handle_event(AppEvent::NudgeSelectedNoteTime { step: NudgeStep::Grid, steps: 2 });
    app.handle_event(AppEvent::NudgeSelectedNoteTime { step: NudgeStep::Grid, steps: -2 });
    let starts: Vec<f64> = notes_of(&app, 0).iter().map(|n| n.start_beat).collect();
    for (got, want) in starts.iter().zip([0.0, 0.5, 1.0]) {
        assert!((got - want).abs() < 1e-9, "往復で元の配置へ戻る: got {starts:?}");
    }
}

/// ↑/↓ は半音、Shift+↑/↓ は 1 オクターブ。上端でも集合クランプ。
#[test]
fn arrow_transposes_by_semitone_and_octave() {
    let mut app = build_app();
    let keys = setup_tracks(&mut app, &[vec![mk_note(60, 1.0, 1.0), mk_note(120, 2.0, 1.0)]]);
    show_clips(&mut app, &keys);
    app.handle_event(AppEvent::SetNoteSelection(NoteKey::in_clip(keys[0], [1])));

    app.handle_event(AppEvent::NudgeSelectedNotePitch { octave: false, steps: 1 });
    assert_eq!(notes_of(&app, 0)[0].pitch, 61, "半音上");
    app.handle_event(AppEvent::NudgeSelectedNotePitch { octave: true, steps: -1 });
    assert_eq!(notes_of(&app, 0)[0].pitch, 49, "1 オクターブ下");

    // 2 音選択で上端に当てる: pitch 120 が 127 に当たるので delta 全体が縮む。
    app.handle_event(AppEvent::SetNoteSelection(NoteKey::in_clip(keys[0], [1, 2])));
    app.handle_event(AppEvent::NudgeSelectedNotePitch { octave: true, steps: 1 });
    let pitches: Vec<u8> = notes_of(&app, 0).iter().map(|n| n.pitch).collect();
    assert_eq!(pitches, vec![56, 127], "上端に当たった分だけ delta を縮める (相対 7 半音を維持)");
}

/// スケール (Fold 表示) 中の ↑/↓ は **必ず in-scale**。半音で動かすと画面の 1 行と食い違う。
#[test]
fn arrow_walks_the_scale_when_folded() {
    let mut app = build_app();
    let keys = setup_tracks(&mut app, &[vec![mk_note(60, 1.0, 1.0)]]); // C4
    show_clips(&mut app, &keys);
    app.edit_song(|song| {
        song.scale_changes.push(ScaleChange { beat: 0.0, root: 0, scale: Scale::Major });
    });
    app.cur.view.look.piano_roll_fold = true;
    app.handle_event(AppEvent::SetNoteSelection(NoteKey::in_clip(keys[0], [1])));

    app.handle_event(AppEvent::NudgeSelectedNotePitch { octave: false, steps: 1 });
    assert_eq!(notes_of(&app, 0)[0].pitch, 62, "C → D (C# は飛ばす)");
    app.handle_event(AppEvent::NudgeSelectedNotePitch { octave: false, steps: 2 });
    assert_eq!(notes_of(&app, 0)[0].pitch, 65, "D → E → F");
    // C メジャーは 7 音 = 1 オクターブぶんの degree。
    app.handle_event(AppEvent::NudgeSelectedNotePitch { octave: true, steps: 1 });
    assert_eq!(notes_of(&app, 0)[0].pitch, 77, "F → 1 オクターブ上の F");
}

/// Ctrl+←/→ は長さの伸縮。下限も集合クランプ (相対的な長さの比を保つ)。
#[test]
fn ctrl_arrow_resizes_notes_as_a_set() {
    let mut app = build_app();
    let keys =
        setup_tracks(&mut app, &[vec![mk_note(60, 0.0, 1.0), mk_note(64, 4.0, 0.5)]]);
    show_clips(&mut app, &keys);
    enable_grid(&mut app);
    app.handle_event(AppEvent::SetNoteSelection(NoteKey::in_clip(keys[0], [1, 2])));

    app.handle_event(AppEvent::NudgeSelectedNoteLength { step: NudgeStep::Grid, steps: 1 });
    let lens: Vec<f64> = notes_of(&app, 0).iter().map(|n| n.duration_beats).collect();
    for (got, want) in lens.iter().zip([1.25, 0.75]) {
        assert!((got - want).abs() < 1e-9, "両方 +0.25 拍: got {lens:?}");
    }

    // 短い方 (0.75) が下限 (1/32 拍) に当たるまでしか縮まない。
    app.handle_event(AppEvent::NudgeSelectedNoteLength { step: NudgeStep::Bar, steps: -1 });
    let lens: Vec<f64> = notes_of(&app, 0).iter().map(|n| n.duration_beats).collect();
    for (got, want) in lens.iter().zip([0.53125, 0.03125]) {
        assert!((got - want).abs() < 1e-9, "下限で delta 全体が縮む: got {lens:?}");
    }
}

/// クリップの端から先が空いていれば、クリップが小節単位で伸びて付いてくる。続けて押した分は 1 手で戻る。
#[test]
fn nudge_grows_the_clip_when_notes_leave_its_window() {
    let mut app = build_app();
    let keys = setup_tracks(&mut app, &[vec![mk_note(60, 31.5, 1.0)]]); // clip 長 32 拍の末尾
    show_clips(&mut app, &keys);
    enable_grid(&mut app);
    app.handle_event(AppEvent::SetNoteSelection(NoteKey::in_clip(keys[0], [1])));
    let state = |app: &AppData| (notes_of(app, 0)[0].start_beat, app.cur.song_doc.song().tracks[0].clips[0].length_beats);

    app.handle_event(AppEvent::NudgeSelectedNoteTime { step: NudgeStep::Bar, steps: 1 });
    app.handle_event(AppEvent::NudgeSelectedNoteTime { step: NudgeStep::Bar, steps: 1 });
    assert_eq!(state(&app), (39.5, 44.0));
    app.handle_event(AppEvent::Undo);
    assert_eq!(state(&app), (31.5, 32.0));
}

/// リンクした写しを両方開いて選んだとき、キーは対象のクリップの側の限りだけで止まる (もう片方の右はすぐ隣で塞がっている)。
#[test]
fn nudge_uses_the_target_side_of_linked_clips() {
    let mut app = build_app();
    let first = setup_tracks(&mut app, &[vec![mk_note(60, 3.0, 1.0)]])[0];
    app.edit_song(|song| {
        let clips = &mut song.tracks[0].clips;
        clips[0].length_beats = 4.0;
        clips.push(Clip { id: 11, start_beat: 4.0, ..clips[0].clone() });
    });
    let second = ClipKey { clip_id: 11, ..first };
    show_clips(&mut app, &[first, second]);
    enable_grid(&mut app);
    app.cur.peph.pianoroll_focus_clip = Some(second);
    app.handle_event(AppEvent::SetNoteSelection([first, second].map(|clip| NoteKey { clip, note: 1 }).to_vec()));
    app.handle_event(AppEvent::NudgeSelectedNoteTime { step: NudgeStep::Bar, steps: 1 });
    let lengths: Vec<f64> = app.cur.song_doc.song().tracks[0].clips.iter().map(|c| c.length_beats).collect();
    assert_eq!((notes_of(&app, 0)[0].start_beat, lengths), (7.0, vec![4.0, 8.0]));
    assert_eq!(app.pianoroll_target_clip(), Some(second), "キーで動かしても描く先は替わらない");
}

/// ロック中トラックのノートは delta 決定からも書き込みからも外れる。
/// (delta 決定に含めると、ロック音が端に居るだけで動かせるはずの音まで止まる。)
#[test]
fn locked_notes_do_not_hold_back_the_rest_of_the_selection() {
    let mut app = build_app();
    // track0 = ロック対象 (拍 0 = 左端)、track1 = 動かしたい音 (拍 4)。
    let keys =
        setup_tracks(&mut app, &[vec![mk_note(60, 0.0, 1.0)], vec![mk_note(64, 4.0, 1.0)]]);
    show_clips(&mut app, &keys);
    enable_grid(&mut app);
    app.handle_event(AppEvent::TogglePianoRollTrackLock(1));
    app.handle_event(AppEvent::SetNoteSelection(vec![NoteKey { clip: keys[0], note: 1 }, NoteKey { clip: keys[1], note: 1 }]));

    app.handle_event(AppEvent::NudgeSelectedNoteTime { step: NudgeStep::Bar, steps: -1 });
    assert!(
        (notes_of(&app, 0)[0].start_beat - 0.0).abs() < 1e-9,
        "ロック中の音は動かない"
    );
    assert!(
        (notes_of(&app, 1)[0].start_beat - 0.0).abs() < 1e-9,
        "ロック外の音は 4 拍ぶん動く (ロック音が左端に居ても止まらない)"
    );
}

/// 連続したカーソルキー操作は **1 undo step** に畳まれる
/// (押しっぱなしで 100 step 積まれるのは誤り)。
#[test]
fn consecutive_nudges_collapse_into_one_undo_step() {
    let mut app = build_app();
    let keys = setup_tracks(&mut app, &[vec![mk_note(60, 4.0, 1.0)]]);
    show_clips(&mut app, &keys);
    enable_grid(&mut app);
    app.handle_event(AppEvent::SetNoteSelection(NoteKey::in_clip(keys[0], [1])));

    let before = app.cur.song_doc.history_current();
    for _ in 0..8 {
        app.handle_event(AppEvent::NudgeSelectedNoteTime { step: NudgeStep::Grid, steps: 1 });
    }
    assert!((notes_of(&app, 0)[0].start_beat - 6.0).abs() < 1e-9, "8 回で +2 拍");
    assert_eq!(
        app.cur.song_doc.history_current() - before,
        1,
        "連続 nudge は 1 undo step: labels={:?}",
        app.cur.song_doc.history_labels()
    );
    app.cur.song_doc.undo();
    assert!((notes_of(&app, 0)[0].start_beat - 4.0).abs() < 1e-9, "1 回の undo で元位置へ戻る");
}

/// 端で止まっているときは **編集も undo step も発生させない**
/// (押しっぱなしのまま無限に undo が積まれるのを防ぐ)。
#[test]
fn nudge_at_the_edge_does_not_push_undo_steps() {
    let mut app = build_app();
    let keys = setup_tracks(&mut app, &[vec![mk_note(60, 0.0, 1.0)]]);
    show_clips(&mut app, &keys);
    enable_grid(&mut app);
    app.handle_event(AppEvent::SetNoteSelection(NoteKey::in_clip(keys[0], [1])));

    let before = app.cur.song_doc.history_current();
    for _ in 0..5 {
        app.handle_event(AppEvent::NudgeSelectedNoteTime { step: NudgeStep::Grid, steps: -1 });
    }
    assert_eq!(app.cur.song_doc.history_current(), before, "拍 0 で止まったまま undo は積まれない");
}

/// 選択が空なら何も起きない (ユーザー決定: 再生位置移動やスクロールには割り当てない)。
#[test]
fn nudge_without_selection_is_a_no_op() {
    let mut app = build_app();
    let keys = setup_tracks(&mut app, &[vec![mk_note(60, 4.0, 1.0)]]);
    show_clips(&mut app, &keys);
    let before = app.cur.song_doc.history_current();
    app.handle_event(AppEvent::NudgeSelectedNoteTime { step: NudgeStep::Grid, steps: 1 });
    app.handle_event(AppEvent::NudgeSelectedNotePitch { octave: false, steps: 1 });
    app.handle_event(AppEvent::NudgeSelectedNoteLength { step: NudgeStep::Grid, steps: 1 });
    assert!((notes_of(&app, 0)[0].start_beat - 4.0).abs() < 1e-9);
    assert_eq!(app.cur.song_doc.history_current(), before);
}

/// Alt (Fine) はスナップ無効の微移動。スナップ OFF の無修飾 ←/→ も同じ量になる。
#[test]
fn fine_step_is_one_sixteenth_of_the_grid() {
    let mut app = build_app();
    let keys = setup_tracks(&mut app, &[vec![mk_note(60, 4.0, 1.0)]]);
    show_clips(&mut app, &keys);
    enable_grid(&mut app); // 1/16 = 0.25 拍 → fine = 0.015625 拍
    app.handle_event(AppEvent::SetNoteSelection(NoteKey::in_clip(keys[0], [1])));

    app.handle_event(AppEvent::NudgeSelectedNoteTime { step: NudgeStep::Fine, steps: 1 });
    assert!(
        (notes_of(&app, 0)[0].start_beat - 4.015_625).abs() < 1e-9,
        "grid 1/16 の 1/16 ぶん動く: got {}",
        notes_of(&app, 0)[0].start_beat
    );

    // スナップを切ると無修飾 ←/→ も同じ微移動になる (「グリッド」 が定義できないため)。
    app.cur.view.pianoroll_snap_enabled = false;
    app.handle_event(AppEvent::NudgeSelectedNoteTime { step: NudgeStep::Grid, steps: 1 });
    assert!(
        (notes_of(&app, 0)[0].start_beat - 4.031_25).abs() < 1e-9,
        "スナップ OFF の Grid = Fine: got {}",
        notes_of(&app, 0)[0].start_beat
    );
}
