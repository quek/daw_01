//! S4c: piano_roll widget を `AppData` 直結・`Edit<AppData>` 直発行に移設した後の
//! interaction 回帰テスト (旧 in-file `TestModel` + `PianoRollEditRequest` 記録方式を置換)。
//!
//! ドライブ手順: `AppData` に Song を組んで対象 MIDI クリップを選択し、`UiHost::<AppData>::frame`
//! で press → (hold) → release / key のフレーム列を `piano_roll(app, ui, rect)` に流す。
//! `UiHost::frame` は widget が発行した `Edit<AppData>` を `app` に自動 apply するので、
//! **適用後の app 状態**を assert する。
//!
//! 幾何 (widget 固定レイアウト、view state はデフォルト zoom_x=64 / zoom_y=14 / top_pitch=84):
//! toolbar=24 / ruler=20 / vel lane=60 / kbd=56。body y=24。grid = {x:56, y:44, w:744, h:496}。
//! 1 拍 = 64px (`x = 56 + beat*64`)、1 semitone = 14px (`y_top = 44 + (84 - pitch)*14`)。snap 無効。

#![allow(clippy::field_reassign_with_default)]

use std::sync::Arc;

use common::model::{Clip, ClipContent, ClipKey, ContentId, MidiContent, Note};
use common::protocol::{AudioCommand, PluginCommand};
use tokio::sync::mpsc::{self, UnboundedReceiver};

use daw_gui::app::{track_with, AppData, AppEvent, NoteKey};
use daw_gui::dispatcher::{
    BackgroundDispatcher, JobDispatcher, NoopJobDispatcher, RecordingDispatcher,
};
use daw_gui::widgets::piano_roll::piano_roll;
use daw_ui_core::{FrameInput, PointerFrame, UiHost};
use daw_ui_platform::{ElementState, KeyEvent, Modifiers, PhysicalKey, PhysicalSize};
use daw_ui_renderer::{Rect, Scene};

const WIDGET_RECT: Rect = Rect { x: 0.0, y: 0.0, w: 800.0, h: 600.0 };
const GRID_X: f32 = 56.0;
const GRID_Y: f32 = 44.0;
/// ruler 帯の縦中央 y。
const RULER_Y: f32 = 34.0;
/// velocity lane 内の y (上寄り = 高 velocity)。
const VEL_Y_HIGH: f32 = 545.0;

fn build_app() -> (AppData, UnboundedReceiver<AudioCommand>, UnboundedReceiver<PluginCommand>) {
    let (audio_tx, audio_rx) = mpsc::unbounded_channel();
    let (plugin_tx, plugin_rx) = mpsc::unbounded_channel();
    let event_dispatcher = RecordingDispatcher::new();
    let job_dispatcher: Arc<dyn JobDispatcher> = Arc::new(NoopJobDispatcher);
    let event_dispatcher_dyn: Arc<dyn BackgroundDispatcher> = event_dispatcher;
    let mut app = AppData::new(
        audio_tx,
        plugin_tx,
        None,
        None,
        event_dispatcher_dyn,
        job_dispatcher,
        None,
        None,
        48_000,
    );
    // 決定的な pixel→beat 変換のため snap を無効化 (zoom 等は per-clip default = 64/14/84/0)。
    app.cur.view.editor_snap_enabled = false;
    (app, audio_rx, plugin_rx)
}

// ---- 座標 helper ----

/// song-absolute 拍 → grid x。
fn beat_x(beat: f64) -> f32 {
    GRID_X + (beat as f32) * 64.0
}
/// pitch → note rect の縦中央 y。row_h=14、pitch 行は `[44+(84-p)*14, +14)`。
fn pitch_y(pitch: u8) -> f32 {
    GRID_Y + (84.0 - f32::from(pitch)) * 14.0 + 7.0
}

// ---- 入力 helper ----

fn modifiers(ctrl: bool, shift: bool, alt: bool) -> Modifiers {
    Modifiers { ctrl, shift, alt, ..Modifiers::empty() }
}
fn no_mods() -> Modifiers {
    modifiers(false, false, false)
}

fn press(x: f32, y: f32, m: Modifiers) -> PointerFrame {
    PointerFrame {
        pos: Some((x, y)),
        primary_just_pressed: true,
        primary_pressed: true,
        modifiers: m,
        ..PointerFrame::default()
    }
}
fn hold(x: f32, y: f32, m: Modifiers) -> PointerFrame {
    PointerFrame { pos: Some((x, y)), primary_pressed: true, modifiers: m, ..PointerFrame::default() }
}
fn release(x: f32, y: f32, m: Modifiers) -> PointerFrame {
    PointerFrame {
        pos: Some((x, y)),
        primary_just_released: true,
        modifiers: m,
        ..PointerFrame::default()
    }
}

/// wheel (scroll) フレーム。`(sx, sy)` = scroll_delta。
fn wheel(x: f32, y: f32, sx: f32, sy: f32, m: Modifiers) -> PointerFrame {
    PointerFrame {
        pos: Some((x, y)),
        scroll_delta: (sx, sy),
        modifiers: m,
        ..PointerFrame::default()
    }
}

fn pointer_input(p: PointerFrame) -> FrameInput {
    let mut input = FrameInput::default();
    input.pointer = p;
    input
}

/// 1 フレーム走らせ、widget が発行した `Edit<AppData>` を `app` に自動 apply する。
/// 描いた scene を返す (描画の検査用)。
fn drive(host: &mut UiHost<AppData>, app: &mut AppData, input: FrameInput) -> Scene {
    drive_in(host, app, input, WIDGET_RECT)
}
fn drive_in(host: &mut UiHost<AppData>, app: &mut AppData, input: FrameInput, rect: Rect) -> Scene {
    let mut scene = Scene::new();
    let screen = PhysicalSize { width: rect.w as u32, height: rect.h as u32 };
    // 本番の runner と同じく、毎フレームのパレットを host に渡す (heavy 内の描画が読む)。
    host.set_palette(app.theme.core.clone());
    host.frame(app, &mut scene, screen, input, |app, ui| {
        let _ = piano_roll(app, ui, rect);
    });
    scene
}
fn drive_pointer(host: &mut UiHost<AppData>, app: &mut AppData, p: PointerFrame) {
    drive(host, app, pointer_input(p));
}

fn key(pk: PhysicalKey) -> KeyEvent {
    KeyEvent { state: ElementState::Pressed, text: None, physical_key: pk , repeat: false}
}

// ---- Song setup ----

/// `notes` の MIDI content。ノートの id は並び順に 1 から。
fn midi_content(notes: Vec<Note>) -> ClipContent {
    let mut content = ClipContent::Midi(MidiContent { notes, ..MidiContent::default() });
    content.ensure_element_ids();
    content
}

/// トラック 1 のクリップ 10 (各テストが [`setup_clip`] で置くもの) のノート。
fn note_key(note: u32) -> NoteKey {
    NoteKey { clip: ClipKey { track_id: 1, clip_id: 10 }, note }
}

/// 既定 track を消し、`track_id` の MIDI track + `clip_id` の clip (start 0, len 16, 与えた notes) を
/// 1 本だけ置いて選択する。clip_start=0 なので widget song-absolute 拍 == model clip-local 拍。
fn setup_clip(app: &mut AppData, track_id: u32, clip_id: u32, notes: Vec<Note>) {
    app.edit_song(|song| {
        song.tracks.clear();
        let cid: ContentId = song.alloc_content_id();
        song.clip_contents.insert(cid, midi_content(notes));
        song.tracks.push(track_with(|t| {
            t.id = track_id;
            t.clips = vec![Clip {
                id: clip_id,
                content_id: cid,
                start_beat: 0.0,
                length_beats: 16.0,
                ..Clip::default()
            }];
        }));
    });
    let key = ClipKey { track_id, clip_id };
    // per-clip view を **先に** 既定値で登録してから選択する。 未登録のクリップを
    // 初めて開くと `set_clip_selection` が auto-fit してズームが変わり、
    // px → 拍の換算が既定 (ZOOM) からずれる。
    app.cur.view.look
        .piano_roll_views
        .insert(key, common::model::PianoRollViewState::default());
    // 選択の SSoT は時間範囲 1 本 — クリップ選択はその特殊形として張り直す。
    app.handle_event(daw_gui::app::AppEvent::SetClipSelection(vec![key]));
}

fn mk_note(pitch: u8, start: f64, len: f64, vel: u8) -> Note {
    Note { pitch, start_beat: start, duration_beats: len, velocity: vel, ..Note::default() }
}

fn clip_notes(app: &AppData, track_id: u32, clip_id: u32) -> Vec<Note> {
    let song = app.cur.song_doc.song();
    let t = song.tracks.iter().find(|t| t.id == track_id).expect("track");
    let c = t.clips.iter().find(|c| c.id == clip_id).expect("clip");
    song.clip_notes(c).to_vec()
}

// ============================================================
// note create (Insert shortcut / 空白ダブルクリック)
// ============================================================

#[test]
fn insert_shortcut_adds_note_at_cursor() {
    let (mut app, _a, _p) = build_app();
    setup_clip(&mut app, 1, 10, vec![]);
    app.cur.view.editor_snap_enabled = true; // 既定の 1/16 (0.25 拍)
    let mut host = UiHost::<AppData>::no_redraw();
    host.shortcut_map_mut().bind("add_note", "Insert");
    let mut input = pointer_input(PointerFrame {
        // マスの右寄り (最寄り丸めなら次の線へ飛ぶ位置) を指しても、そのマスの左の線から始まる。
        pos: Some((beat_x(2.2), pitch_y(60))),
        ..PointerFrame::default()
    });
    input.keyboard = vec![key(PhysicalKey::Insert)];
    drive(&mut host, &mut app, input);
    let notes = clip_notes(&app, 1, 10);
    assert_eq!(notes.len(), 1, "Insert で 1 note 追加: got {}", notes.len());
    assert_eq!(notes[0].pitch, 60, "pitch=60 の行");
    assert!((notes[0].start_beat - 2.0).abs() < 1e-3, "start=2.0: got {}", notes[0].start_beat);
}

#[test]
fn double_click_empty_creates_note() {
    let (mut app, _a, _p) = build_app();
    setup_clip(&mut app, 1, 10, vec![]);
    app.cur.view.editor_snap_enabled = true; // 既定の 1/16 (0.25 拍)
    let mut host = UiHost::<AppData>::no_redraw();
    let x = beat_x(3.2); // マスの右寄り。始まりはそのマスの左の線 (3.0)
    let y = pitch_y(64);
    // Frame1: 1 度目 click (release) → UiHost が last_click 記録。
    drive_pointer(&mut host, &mut app, release(x, y, no_mods()));
    assert_eq!(clip_notes(&app, 1, 10).len(), 0, "1 度目 click では作成しない");
    // Frame2: 2 度目 press (double-click 検出) → 作成 session 開始。
    drive_pointer(&mut host, &mut app, press(x, y, no_mods()));
    // Frame3: 放す (ドラッグ無し) → 既定長で DrawNote。
    drive_pointer(&mut host, &mut app, release(x, y, no_mods()));
    let notes = clip_notes(&app, 1, 10);
    assert_eq!(notes.len(), 1, "ダブルクリックで 1 note 作成: got {}", notes.len());
    assert_eq!(notes[0].pitch, 64, "pitch=64 の行");
    assert!((notes[0].start_beat - 3.0).abs() < 1e-3, "start=3.0: got {}", notes[0].start_beat);
}

// ============================================================
// note move / resize / delete
// ============================================================

/// クリップの頭より左の空きへ動かすと、クリップが小節単位で伸びて、ノートは離した所にそのまま見える (画面は横へ
/// 飛ばない)。ノートの入らないクリップには重ならず、その手前で止まる。
#[test]
fn 頭より左の空きへ動かすとクリップが伸びて画面は動かない() {
    let mut app = app_with_two_clips(Vec::new(), vec![mk_note(60, 1.0, 1.0, 100)], false);
    app.edit_song(|song| {
        let content_id = song.alloc_content(audio_content(), String::new());
        let clips = &mut song.tracks[1].clips;
        clips[0].start_beat = 8.0;
        clips.push(Clip { id: 21, start_beat: 0.0, length_beats: 2.0, content_id, ..Clip::default() });
    });
    let key = ClipKey { track_id: 2, clip_id: 20 };
    app.handle_event(AppEvent::SetClipSelection(vec![key]));
    app.cur.peph.pending_pianoroll_fit = None;
    // 覚えていない表示位置はクリップの頭 (8) から。画面の左端を 1 小節目へ。
    app.handle_event(AppEvent::SetPianoRollScrollX(-8.0));
    let clip = |app: &AppData| app.cur.song_doc.song().clip_by_key(key).expect("clip").clone();
    // 離した後に、同じ画面の拍にノートがあるか (掴み直せるか) も続けてのドラッグで確かめる。
    for (from, to, window, start) in [(9.5, 6.5, (4.0, 20.0), 6.0), (6.5, 1.0, (2.0, 20.0), 2.0)] {
        drag_edge(&mut app, from, to, 60, no_mods());
        let clip = clip(&app);
        assert_eq!(clip.song_window(), window, "{from} → {to}");
        let note = &clip_notes(&app, 2, 20)[0];
        assert!((clip.content_to_song_beat(note.start_beat) - start).abs() < 1e-3, "{from} → {to}: {note:?}");
    }
}

/// 選んでいないノートを隣のクリップの上へ動かすと、そのクリップのものになる。隣も一緒に開き、画面は動かず、続けて動かせる。
/// 掴んだまま元の所へ戻せば、曲も取り消しの段も変わらない。
#[test]
fn 隣のクリップへ動かすとその中へ移って隣も開く() {
    let mut app = app_with_two_clips(Vec::new(), vec![mk_note(60, 0.0, 1.0, 100), mk_note(62, 2.0, 1.0, 100)], false);
    app.edit_song(|song| {
        let content_id = song.alloc_content(midi_content(vec![mk_note(64, 1.0, 1.0, 100)]), String::new());
        song.tracks[1].clips.push(Clip { id: 21, start_beat: 0.0, length_beats: 4.0, content_id, ..Clip::default() });
    });
    let (right, left) = (ClipKey { track_id: 2, clip_id: 20 }, ClipKey { track_id: 2, clip_id: 21 });
    app.handle_event(AppEvent::SetClipSelection(vec![right]));
    app.cur.peph.pending_pianoroll_fit = None;
    app.handle_event(AppEvent::SetPianoRollScrollX(-4.0));
    drag_edge(&mut app, 4.5, 3.5, 60, no_mods());
    assert_spans(&app, 2, 20, &[(2.0, 1.0)]);
    assert_spans(&app, 2, 21, &[(1.0, 1.0), (3.0, 1.0)]);
    assert_eq!(app.shown_pianoroll_clips(), [right, left]);
    assert_eq!(app.pianoroll_target_clip(), Some(left), "描く・貼る先も移った先になる");
    assert_eq!(app.selected_note_ids().iter().map(|k| k.clip).collect::<Vec<_>>(), [left]);
    // 同じ画面の拍にノートがあるので、そのまま掴み直して動かせる。
    drag_edge(&mut app, 3.5, 2.5, 60, no_mods());
    assert_spans(&app, 2, 21, &[(1.0, 1.0), (2.0, 1.0)]);
    // 取り消し 1 回で両方のクリップが戻る。
    app.handle_event(AppEvent::Undo);
    app.handle_event(AppEvent::Undo);
    assert_spans(&app, 2, 20, &[(0.0, 1.0), (2.0, 1.0)]);
    assert_spans(&app, 2, 21, &[(1.0, 1.0)]);

    let before = app.cur.song_doc.song().clone();
    let undos = app.cur.song_doc.undo_depth();
    // 掴んで隣の上を通り、離さずに戻す。
    let mut host = UiHost::<AppData>::no_redraw();
    let y = pitch_y(60);
    drive_pointer(&mut host, &mut app, press(beat_x(4.5), y, no_mods()));
    for beat in [3.5, 1.5, 4.5] {
        drive_pointer(&mut host, &mut app, hold(beat_x(beat), y, no_mods()));
    }
    drive_pointer(&mut host, &mut app, release(beat_x(4.5), y, no_mods()));
    let after = app.cur.song_doc.song();
    assert_eq!((&after.tracks, &after.clip_contents), (&before.tracks, &before.clip_contents));
    assert_eq!(app.cur.song_doc.undo_depth(), undos);
}

/// トラック 2 の、開いているクリップ 20 (曲の 4 拍から 4 拍、`right`) と、その左に接した開いていないクリップ 21 (曲の頭から
/// 4 拍、`left`)。画面の左端は曲の頭。
fn app_with_a_closed_neighbour(left: Vec<Note>, right: Vec<Note>) -> AppData {
    let mut app = app_with_two_clips(Vec::new(), right, false);
    app.edit_song(|song| {
        let content_id = song.alloc_content(midi_content(left), String::new());
        song.tracks[1].clips[0].length_beats = 4.0;
        song.tracks[1].clips.push(Clip { id: 21, start_beat: 0.0, length_beats: 4.0, content_id, ..Clip::default() });
    });
    app.handle_event(AppEvent::SetClipSelection(vec![ClipKey { track_id: 2, clip_id: 20 }]));
    app.cur.peph.pending_pianoroll_fit = None;
    app.handle_event(AppEvent::SetPianoRollScrollX(-4.0));
    app
}

/// 開いていないクリップの薄いノートを押すと、そのクリップが開き、同じ押下のまま動かせる。画面の位置と倍率は動かない。
/// 掴んで戻せば、クリップが開くだけで曲は変わらない。
#[test]
fn 薄いノートを押すと開いて同じ押下のまま動かせる() {
    // 尻が境目 (4 拍) をまたぐ薄いノート。
    let mut app = app_with_a_closed_neighbour(vec![mk_note(64, 3.0, 2.0, 100)], vec![mk_note(60, 1.0, 1.0, 100)]);
    let [right, left] = [20, 21].map(|clip_id| ClipKey { track_id: 2, clip_id });
    let mut host = UiHost::<AppData>::no_redraw();
    // 画面の同じ所の拍と、倍率。
    let place = |host: &mut UiHost<AppData>, app: &mut AppData| {
        drive_pointer(host, app, PointerFrame { pos: Some((beat_x(6.0), pitch_y(70))), ..PointerFrame::default() });
        let view = app.piano_roll_view_state();
        (app.cur.peph.pianoroll_hover_beat_song_raw.map(f64::round), view.zoom_x, view.zoom_y, view.top_pitch)
    };
    let was = place(&mut host, &mut app);
    let (before, undos) = (app.cur.song_doc.song().clone(), app.cur.song_doc.undo_depth());
    let y = pitch_y(64);
    drive_pointer(&mut host, &mut app, press(beat_x(3.5), y, no_mods()));
    assert_eq!(app.shown_pianoroll_clips(), [right, left]);
    assert_eq!(app.pianoroll_target_clip(), Some(right), "描く・貼る先は、離すまで替わらない");
    drive_pointer(&mut host, &mut app, hold(beat_x(2.5), y, no_mods()));
    drive_pointer(&mut host, &mut app, hold(beat_x(3.5), y, no_mods()));
    drive_pointer(&mut host, &mut app, release(beat_x(3.5), y, no_mods()));
    assert_eq!(app.cur.song_doc.song().clip_contents, before.clip_contents);
    assert_eq!((app.cur.song_doc.undo_depth(), place(&mut host, &mut app)), (undos, was));
    assert_eq!(app.pianoroll_target_clip(), Some(left), "掴んで戻しただけでも、離すと対象になる");

    // 押して離すのが 1 フレームに収まっても、押したノートが選ばれる。
    app.handle_event(AppEvent::SetClipSelection(vec![right]));
    app.handle_event(AppEvent::SetPianoRollScrollX(-4.0));
    drive_pointer(&mut host, &mut app, PointerFrame::default());
    let tap = PointerFrame { primary_just_released: true, primary_pressed: false, ..press(beat_x(3.5), y, no_mods()) };
    drive_pointer(&mut host, &mut app, tap);
    assert_eq!(app.selected_note_ids(), [NoteKey { clip: left, note: 1 }]);
    assert_eq!((app.shown_pianoroll_clips(), app.pianoroll_target_clip()), (vec![right, left], Some(left)));

    app.handle_event(AppEvent::SetClipSelection(vec![right]));
    app.handle_event(AppEvent::SetPianoRollScrollX(-4.0));
    drive_pointer(&mut host, &mut app, PointerFrame::default());
    drive_pointer(&mut host, &mut app, press(beat_x(3.5), y, no_mods()));
    drive_pointer(&mut host, &mut app, hold(beat_x(2.5), y, no_mods()));
    drive_pointer(&mut host, &mut app, hold(beat_x(1.5), y, no_mods()));
    drive_pointer(&mut host, &mut app, release(beat_x(1.5), y, no_mods()));
    assert_spans(&app, 2, 21, &[(1.0, 2.0)]);
    assert_eq!((app.shown_pianoroll_clips(), app.cur.song_doc.undo_depth()), (vec![right, left], undos + 1));
    assert_eq!(place(&mut host, &mut app), was);
}

/// 薄いノートの上では、そのノートが掴まれる: 接して終わる開いているノートの外側の端や、下に伸びる隠れたノートに負けない。
#[test]
fn 見えている薄いノートは開いているノートの端に負けない() {
    for (right, at) in [(mk_note(60, 0.0, 4.0, 100), 8.01), (mk_note(60, 4.5, 4.0, 100), 10.5)] {
        let mut app = app_with_a_closed_neighbour(vec![], vec![right]);
        app.edit_song(|song| {
            let content_id = song.alloc_content(midi_content(vec![mk_note(60, 0.0, 1.0, 100), mk_note(60, 2.0, 1.0, 100)]), String::new());
            // 隠れたノートは空き (8.5 拍) に始まり、9 拍からのクリップの下まで伸びる。
            let start_beat = if at < 9.0 { 8.0 } else { 9.0 };
            song.tracks[1].clips.push(Clip { id: 22, start_beat, length_beats: 4.0, content_id, ..Clip::default() });
        });
        let at = if at < 9.0 { at } else { 11.5 };
        let mut host = UiHost::<AppData>::no_redraw();
        drive_pointer(&mut host, &mut app, press(beat_x(at), pitch_y(60), no_mods()));
        drive_pointer(&mut host, &mut app, release(beat_x(at), pitch_y(60), no_mods()));
        assert_eq!(app.shown_pianoroll_clips().last(), Some(&ClipKey { track_id: 2, clip_id: 22 }), "{at}");
    }
}

/// 両方のクリップのノートを選んで動かしても、隣へ移るノートの落ち先と、切れるノートの印が出る。
#[test]
fn 両方を選んで動かしても落ち先と切れる所が出る() {
    let mut app = app_with_a_closed_neighbour(vec![mk_note(60, 3.0, 1.0, 100)], vec![mk_note(60, 0.5, 3.0, 100), mk_note(70, 1.0, 1.0, 100)]);
    let [right, left] = [20, 21].map(|clip_id| ClipKey { track_id: 2, clip_id });
    app.handle_event(AppEvent::SelectNote { note: NoteKey { clip: left, note: 1 }, additive: false });
    app.handle_event(AppEvent::SetNoteSelection(vec![NoteKey { clip: left, note: 1 }, NoteKey { clip: right, note: 2 }]));
    let mut host = UiHost::<AppData>::no_redraw();
    drive_pointer(&mut host, &mut app, press(beat_x(3.5), pitch_y(60), no_mods()));
    let scene = drive(&mut host, &mut app, pointer_input(hold(beat_x(5.5), pitch_y(60), no_mods())));
    let label = scene.primitives.iter().find_map(|p| match p {
        daw_ui_renderer::Primitive::Glyph(g) if g.text.starts_with("→ ") => Some(g.text.to_string()),
        _ => None,
    });
    assert!(label.as_deref().is_some_and(|l| l.ends_with("・切れる / 消えるノート 1")), "{label:?}");
    // 置いた 5 拍から、7.5 拍までが無くなる。
    let bg = daw_gui::widgets::piano_roll::PianoRollStyle::from_theme(&app.theme).bg;
    let cut = app.theme.core.adapt_on(bg, app.theme.core.text_error);
    let marks = rects_at(&scene, beat_x(5.0), pitch_y(60) - 7.0);
    assert!(marks.iter().any(|r| r.border == cut && (r.rect.w - beat_x(2.5) + beat_x(0.0)).abs() < 0.5), "{marks:?}");
}

/// クリップの終わりを越えた薄い尻は、右端だけ掴める。窓の外に隠れたノートは、そこに別のクリップがあれば掴めない。
#[test]
fn 鳴らない所は右端のほか掴めない() {
    let mut app = app_with_a_closed_neighbour(vec![], vec![mk_note(60, -2.0, 1.0, 100), mk_note(62, 3.0, 3.0, 100)]);
    let mut host = UiHost::<AppData>::no_redraw();
    let mut cursor = |app: &mut AppData, beat: f64, pitch| {
        drive_pointer(&mut host, app, PointerFrame { pos: Some((beat_x(beat), pitch_y(pitch))), ..PointerFrame::default() });
        app.cur.peph.pianoroll_hover_note.is_some()
    };
    assert!(cursor(&mut app, 7.5, 62), "鳴る所");
    assert!(!cursor(&mut app, 9.0, 62), "尻の中ほど");
    assert!(cursor(&mut app, 9.98, 62), "尻の右端");
    // 開いていないクリップの薄いノートの尻は、描かないので掴めない。
    let cid = app.cur.song_doc.song().tracks[1].clips[1].content_id;
    app.edit_song(|song| {
        song.clip_contents.insert(cid, midi_content(vec![mk_note(65, 3.0, 3.0, 100)]));
    });
    drive_pointer(&mut host, &mut app, press(beat_x(6.0), pitch_y(65), no_mods()));
    drive_pointer(&mut host, &mut app, release(beat_x(6.0), pitch_y(65), no_mods()));
    assert_eq!(app.shown_pianoroll_clips(), [ClipKey { track_id: 2, clip_id: 20 }]);
    // 隠れたノート (曲の 2 拍) の所には、左のクリップがある。
    let mut host = UiHost::<AppData>::no_redraw();
    let y = pitch_y(60);
    drive_pointer(&mut host, &mut app, press(beat_x(2.5), y, no_mods()));
    drive_pointer(&mut host, &mut app, release(beat_x(2.5), y, no_mods()));
    assert!(app.selected_note_ids().is_empty());
}

/// 転調のある曲の Snap on Draw でも、掴んでいる間の絵・試し鳴らし・確定の高さが同じ。落ち先のクリップの声で鳴る。
#[test]
fn 掴んでいる間の絵と音は離した後と同じ() {
    use common::scale::{Scale, ScaleChange};
    let mut app = app_with_a_closed_neighbour(vec![], vec![mk_note(71, 1.0, 1.0, 100)]);
    app.edit_song(|song| {
        // 前半はヘ長調 (シは無く、ドへ寄る)、後半はハ長調。
        song.scale_changes = vec![
            ScaleChange { beat: 0.0, root: 5, scale: Scale::Major },
            ScaleChange { beat: 4.0, root: 0, scale: Scale::Major },
        ];
        let clips = &mut song.tracks[1].clips;
        (clips[0].speaker_id, clips[1].speaker_id) = (3, 7);
    });
    app.cur.view.snap_on_draw = true;
    let mut host = UiHost::<AppData>::no_redraw();
    let y = pitch_y(71);
    drive_pointer(&mut host, &mut app, press(beat_x(5.5), y, no_mods()));
    let held = |app: &AppData| {
        let held = &app.cur.recording.drag_audition.as_ref().expect("鳴っている").held;
        held.iter().map(|h| (h.pitch, h.singer)).collect::<Vec<_>>()
    };
    assert_eq!(held(&app), [(71, Some(3))]);
    let scene = drive(&mut host, &mut app, pointer_input(hold(beat_x(2.5), y, no_mods())));
    assert_eq!(held(&app), [(72, Some(7))]);
    let fill = daw_gui::widgets::piano_roll::PianoRollStyle::from_theme(&app.theme).note_selected_fill;
    let drawn = |pitch| rects_at(&scene, beat_x(2.0), pitch_y(pitch) - 7.0).iter().any(|r| r.fill == fill);
    assert_eq!((drawn(71), drawn(72)), (false, true));
    assert!(scene.primitives.iter().any(|p| matches!(p, daw_ui_renderer::Primitive::Glyph(g) if g.text.starts_with("→ "))));
    drive_pointer(&mut host, &mut app, release(beat_x(2.5), y, no_mods()));
    let notes = clip_notes(&app, 2, 21);
    assert_eq!(notes.iter().map(|n| (n.start_beat, n.pitch)).collect::<Vec<_>>(), [(2.0, 72)]);
}

/// リンクした 2 つのクリップで同じノートを選んで Ctrl+ドラッグすると、それぞれの隣のクリップに 1 つずつ増える。
#[test]
fn リンクした写しの両方から写すと両方の隣に増える() {
    let mut app = app_with_two_clips(vec![mk_note(60, 1.0, 1.0, 100)], Vec::new(), true);
    app.edit_song(|song| {
        for (track, start) in [(0, 0.0), (1, 4.0)] {
            let content_id = song.alloc_content(midi_content(Vec::new()), String::new());
            let clips = &mut song.tracks[track].clips;
            (clips[0].start_beat, clips[0].length_beats) = (start, 4.0);
            clips.push(Clip { id: 30, start_beat: start + 4.0, length_beats: 4.0, content_id, ..Clip::default() });
        }
    });
    assert_eq!(app.selected_note_ids().len(), 2);
    drag_edge(&mut app, 1.5, 5.5, 60, modifiers(true, false, false));
    assert_spans(&app, 1, 10, &[(1.0, 1.0)]);
    assert_spans(&app, 1, 30, &[(1.0, 1.0)]);
    assert_spans(&app, 2, 30, &[(1.0, 1.0)]);
}

/// 割った 2 片を並べて出すと、同じノートが同じ所に重なる。どちらの片のノートも、鳴っている片のものとして動く。
#[test]
fn 割った片を両方開いていてもノートを動かせる() {
    let split = || {
        let mut app = app_with_two_clips(vec![mk_note(60, 1.0, 1.0, 100), mk_note(60, 5.0, 1.0, 100)], Vec::new(), true);
        app.edit_song(|song| {
            song.tracks.pop();
            let clips = &mut song.tracks[0].clips;
            clips[0].length_beats = 4.0;
            clips.push(Clip { id: 11, start_beat: 4.0, content_offset_beats: 4.0, ..clips[0].clone() });
        });
        let keys = [10, 11].map(|clip_id| ClipKey { track_id: 1, clip_id });
        app.handle_event(AppEvent::SetClipSelection(keys.to_vec()));
        assert_eq!(app.shown_pianoroll_clips(), keys);
        app.cur.peph.pending_pianoroll_fit = None;
        app.cur.view.look.multi_clip_view_key = keys.to_vec();
        app.cur.view.look.multi_clip_view = common::model::PianoRollViewState::default();
        app
    };
    for (from, to, want) in [(1.5, 2.5, [2.0, 5.0]), (5.5, 6.5, [1.0, 6.0])] {
        let mut app = split();
        drag_edge(&mut app, from, to, 60, no_mods());
        assert_spans(&app, 1, 10, &want.map(|start| (start, 1.0)));
    }
    // 左の片の側だけで両方を選んであっても、どちらを掴んでも一緒に動く。
    for (from, to) in [(1.5, 2.5), (5.5, 6.5)] {
        let mut app = split();
        app.handle_event(AppEvent::SetNoteSelection([1, 2].map(note_key).to_vec()));
        drag_edge(&mut app, from, to, 60, no_mods());
        assert_spans(&app, 1, 10, &[(2.0, 1.0), (6.0, 1.0)]);
    }
}

/// クリップの頭が画面の左端にあっても、頭のノートを縦に引くだけでは画面は横へ流れない。左へ引けば流れる。
#[test]
fn 左端のノートを縦に引いても画面は横へ流れない() {
    let mut app = app_with_two_clips(Vec::new(), vec![mk_note(60, 0.0, 1.0, 100)], false);
    app.edit_song(|song| song.tracks[1].clips[0].start_beat = 8.0);
    app.handle_event(AppEvent::SetClipSelection(vec![ClipKey { track_id: 2, clip_id: 20 }]));
    app.cur.peph.pending_pianoroll_fit = None;
    let mut host = UiHost::<AppData>::no_redraw();
    let x = GRID_X + 10.0;
    drive_pointer(&mut host, &mut app, press(x, pitch_y(60), no_mods()));
    linger(&mut host, &mut app, (x, pitch_y(64)), 600);
    assert_eq!(app.pianoroll_scroll_beat(), 0.0);
    linger(&mut host, &mut app, (x - 8.0, pitch_y(64)), 600);
    assert!(app.pianoroll_scroll_beat() < 0.0);
}

/// 空白のクリックはノートの選択だけを外す。クリップは開いたままで、続けて Delete・D を押しても消えも増えもしない。
#[test]
fn 空白をクリックした後の削除と複製はクリップに効かない() {
    use daw_gui::event_range::RangeEvent;
    for select in [true, false] {
        let (mut app, _a, _p) = build_app();
        setup_clip(&mut app, 1, 10, vec![mk_note(60, 2.0, 1.0, 100)]);
        if select {
            app.handle_event(AppEvent::SetNoteSelection(vec![note_key(1)]));
        }
        let depth = app.cur.song_doc.undo_depth();
        let mut host = UiHost::<AppData>::no_redraw();
        click(&mut host, &mut app, beat_x(6.0), pitch_y(70));
        let key = note_key(1).clip;
        assert_eq!(app.shown_pianoroll_clips(), vec![key], "開いたまま");
        assert_eq!((app.selected_note_ids(), app.edit_surface(true)), (vec![], None));
        app.delete_current_surface(true);
        app.handle_event(AppEvent::Range(RangeEvent::Duplicate { unique: false }));
        assert_eq!(app.cur.song_doc.song().tracks[0].clips.len(), 1);
        assert_eq!(clip_notes(&app, 1, 10).len(), 1);
        assert_eq!(app.cur.song_doc.undo_depth(), depth);
        assert_eq!(app.inspector_target_refs(), vec![key], "インスペクタの相手は開いているクリップ");
        // 選択を外した後の Esc は閉じる。
        app.handle_event(AppEvent::ClearSelection);
        assert_eq!(app.shown_pianoroll_clips(), vec![]);
    }
}

/// 2 つ開いてノートを 1 つクリックしても、もう片方は開いたままで、画面の位置も変わらない。描く先はクリックした側になる。
#[test]
fn ノートをクリックしてももう片方のクリップは閉じない() {
    let mut app = app_with_two_clips(vec![mk_note(60, 1.0, 1.0, 100)], vec![mk_note(64, 4.0, 1.0, 100)], false);
    let shown = app.shown_pianoroll_clips();
    let view = app.piano_roll_view_state();
    let mut host = UiHost::<AppData>::no_redraw();
    click(&mut host, &mut app, beat_x(8.5), pitch_y(64));
    drive_pointer(&mut host, &mut app, PointerFrame::default());
    assert_eq!(app.shown_pianoroll_clips(), shown);
    assert_eq!(app.selected_note_ids(), NoteKey::in_clip(shown[1], [1]));
    assert_eq!(app.pianoroll_target_clip(), Some(shown[1]));
    assert_eq!(app.piano_roll_view_state(), view);
}

/// 開いているクリップが消えて減っても、取り消して戻っても、位置と倍率は変わらない (全体表示も起きない)。
#[test]
fn 開いているクリップが減っても戻っても画面は動かない() {
    let mut app = app_with_two_clips(vec![mk_note(60, 1.0, 1.0, 100)], vec![mk_note(64, 4.0, 1.0, 100)], false);
    let keys = app.shown_pianoroll_clips();
    app.edit_song(|song| song.tracks[0].clips[0].start_beat = 2.0);
    let view = common::model::PianoRollViewState { scroll_beat: 3.0, zoom_x: 50.0, zoom_y: 11.0, top_pitch: 80 };
    app.cur.view.look.multi_clip_view = view;
    let mut host = UiHost::<AppData>::no_redraw();
    let mut shown = |app: &mut AppData| {
        drive_pointer(&mut host, app, PointerFrame::default());
        drive_pointer(&mut host, app, PointerFrame::default());
        let clips = app.shown_pianoroll_clips();
        let mut view = app.piano_roll_view_state();
        if let [one] = clips[..] {
            view.scroll_beat += app.cur.song_doc.song().editor_origin_beat(one) as f32;
        }
        (clips, view)
    };
    assert_eq!(shown(&mut app), (keys.clone(), view));
    app.edit_song(|song| song.tracks[1].clips.clear());
    app.handle_event(AppEvent::CloseHelp);
    assert_eq!(shown(&mut app), (vec![keys[0]], view));
    // 複数表示の位置を、ほかのクリップで使った後でも。
    app.cur.view.look.multi_clip_view_key.clear();
    app.handle_event(AppEvent::Undo);
    assert_eq!(shown(&mut app), (keys, view));
}

/// 頭を 2 拍詰めたクリップ (窓は 2..8) を開く。隠れたノート 1 (0..8、高さ 60) と、鳴るノート 2 (5..6、高さ 60)。
/// 中身の 0 拍は曲の 4 拍。
fn app_with_a_hidden_note() -> AppData {
    let (mut app, _a, _p) = build_app();
    setup_clip(&mut app, 1, 10, vec![mk_note(60, 0.0, 8.0, 100), mk_note(60, 5.0, 1.0, 100)]);
    app.edit_song(|song| {
        let clip = &mut song.tracks[0].clips[0];
        (clip.start_beat, clip.length_beats, clip.content_offset_beats) = (6.0, 6.0, 2.0);
    });
    app.handle_event(AppEvent::SelectClip { target: ClipKey { track_id: 1, clip_id: 10 }, additive: false });
    app
}

/// 右ドラッグ・下の段・ポインタの下に効くキーは、隠れたノートに触らない。直接クリックして選んだものには効く。
#[test]
fn 隠れたノートには右ドラッグも下の段も効かない() {
    let mut app = app_with_a_hidden_note();
    let mut host = UiHost::<AppData>::no_redraw();
    drive_pointer(&mut host, &mut app, PointerFrame::default());
    let left = app.cur.song_doc.song().editor_origin_beat(ClipKey { track_id: 1, clip_id: 10 })
        + f64::from(app.piano_roll_view_state().scroll_beat);
    let x = |beat: f64| beat_x(4.0 + beat - left);
    let y = pitch_y(60);

    // 隠れたノートの尻の上に置いても、E・Q の相手にならない。
    drive_pointer(&mut host, &mut app, hold(x(3.0), y, no_mods()));
    drive_pointer(&mut host, &mut app, PointerFrame { pos: Some((x(3.0), y)), ..PointerFrame::default() });
    assert_eq!(app.cur.peph.pianoroll_hover_note, None);

    let sweep = |host: &mut UiHost<AppData>, app: &mut AppData| {
        drive_pointer(host, app, right_press(x(2.5), y));
        drive_pointer(host, app, right_hold(x(7.0), y));
        drive_pointer(host, app, right_release(x(7.0), y));
    };
    sweep(&mut host, &mut app);
    let ids = |app: &AppData| clip_notes(app, 1, 10).iter().map(|n| n.id).collect::<Vec<_>>();
    assert_eq!(ids(&app), vec![1], "通った鳴るノートだけが消える");

    app.handle_event(AppEvent::SelectNote { note: note_key(1), additive: false });
    drive_pointer(&mut host, &mut app, PointerFrame::default());
    sweep(&mut host, &mut app);
    assert!(ids(&app).is_empty(), "選んだ隠れたノートは消せる");
}

/// 送られた試聴の `(on か, track, 鍵盤)`。
fn previews(rx: &mut UnboundedReceiver<AudioCommand>) -> Vec<(bool, u32, u8)> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|c| match c {
            AudioCommand::PreviewNoteOn { track_id, pitch, .. } => Some((true, track_id, pitch)),
            AudioCommand::PreviewNoteOff { track_id, pitch, .. } => Some((false, track_id, pitch)),
            _ => None,
        })
        .collect()
}

/// 選んだノートを掴んでいる間は全部が鳴り、高さが変わったときだけ鳴らし直し、離すと全部止まる。
#[test]
fn 掴んでいるノートがドラッグ中に全部鳴る() {
    let (mut app, mut audio, _p) = build_app();
    setup_clip(&mut app, 1, 10, vec![mk_note(64, 2.0, 1.0, 100), mk_note(60, 2.0, 1.0, 100)]);
    app.handle_event(daw_gui::app::AppEvent::SetNoteSelection([1, 2].map(note_key).to_vec()));
    let mut host = UiHost::<AppData>::no_redraw();
    previews(&mut audio);
    drive_pointer(&mut host, &mut app, press(216.0, pitch_y(60), no_mods()));
    assert_eq!(previews(&mut audio), vec![(true, 1, 64), (true, 1, 60)]);
    drive_pointer(&mut host, &mut app, hold(280.0, pitch_y(60), no_mods()));
    assert_eq!(previews(&mut audio), vec![], "横に動かしただけでは鳴り直さない");
    drive_pointer(&mut host, &mut app, hold(280.0, pitch_y(62), no_mods()));
    let mut got = previews(&mut audio);
    got.sort_unstable();
    assert_eq!(got, vec![(false, 1, 60), (false, 1, 64), (true, 1, 62), (true, 1, 66)]);
    drive_pointer(&mut host, &mut app, release(280.0, pitch_y(62), no_mods()));
    let mut got = previews(&mut audio);
    got.sort_unstable();
    assert_eq!(got, vec![(false, 1, 62), (false, 1, 66)]);
    let mut pitches: Vec<u8> = clip_notes(&app, 1, 10).iter().map(|n| n.pitch).collect();
    pitches.sort_unstable();
    assert_eq!(pitches, vec![62, 66], "鳴った高さで確定する");
}

/// ↑ で動かしたときも選んだノートが全部鳴る。
#[test]
fn カーソルキーで動かしたノートが全部鳴る() {
    let (mut app, mut audio, _p) = build_app();
    setup_clip(&mut app, 1, 10, vec![mk_note(60, 2.0, 1.0, 100), mk_note(64, 2.0, 1.0, 100), mk_note(67, 4.0, 1.0, 100)]);
    app.handle_event(daw_gui::app::AppEvent::SetNoteSelection([1, 2, 3].map(note_key).to_vec()));
    previews(&mut audio);
    let up = || daw_gui::app::AppEvent::NudgeSelectedNotePitch { octave: false, steps: 1 };
    app.handle_event(up());
    let mut got = previews(&mut audio);
    got.sort_unstable();
    assert_eq!(got, vec![(true, 1, 61), (true, 1, 65), (true, 1, 68)]);
    app.handle_event(up());
    let got = previews(&mut audio);
    assert_eq!(got.iter().filter(|p| !p.0).count(), 3, "前の音は全部止める");
    assert_eq!(got.iter().filter(|p| p.0).count(), 3);
}

/// Esc でドラッグをやめたら音も止まり、ボタンを押したままでも鳴り直さない。長さのドラッグは鳴らさない。
#[test]
fn ドラッグの試聴は_esc_で止まり長さの変更では鳴らない() {
    let (mut app, mut audio, _p) = build_app();
    setup_clip(&mut app, 1, 10, vec![mk_note(60, 2.0, 1.0, 100)]);
    let mut host = UiHost::<AppData>::no_redraw();
    let y = pitch_y(60);
    previews(&mut audio);
    drive_pointer(&mut host, &mut app, press(216.0, y, no_mods()));
    let mut esc = pointer_input(hold(216.0, y, no_mods()));
    esc.keyboard = vec![key(PhysicalKey::Escape)];
    drive(&mut host, &mut app, esc);
    drive_pointer(&mut host, &mut app, hold(216.0, y, no_mods()));
    assert_eq!(previews(&mut audio), vec![(true, 1, 60), (false, 1, 60)]);
    drive_pointer(&mut host, &mut app, release(216.0, y, no_mods()));
    drive_pointer(&mut host, &mut app, press(247.0, y, no_mods()));
    drive_pointer(&mut host, &mut app, hold(311.0, y, no_mods()));
    drive_pointer(&mut host, &mut app, release(311.0, y, no_mods()));
    assert_eq!(previews(&mut audio), vec![]);
}

/// `from` 拍の端を `mods` 付きで `to` 拍へドラッグする。
fn drag_edge(app: &mut AppData, from: f64, to: f64, pitch: u8, mods: Modifiers) {
    let mut host = UiHost::<AppData>::no_redraw();
    let y = pitch_y(pitch);
    drive_pointer(&mut host, app, press(beat_x(from), y, mods));
    drive_pointer(&mut host, app, hold(beat_x(to), y, mods));
    drive_pointer(&mut host, app, release(beat_x(to), y, mods));
}

/// 2 音 (`[2,3)` `[4,5)`) を選んだ状態。
fn app_with_two_selected_notes() -> AppData {
    let (mut app, _a, _p) = build_app();
    setup_clip(&mut app, 1, 10, vec![mk_note(60, 2.0, 1.0, 100), mk_note(62, 4.0, 1.0, 100)]);
    app.handle_event(AppEvent::SetNoteSelection([1, 2].map(note_key).to_vec()));
    app
}

/// ノートの入らない中身。
fn audio_content() -> common::model::ClipContent {
    common::model::ClipContent::Audio(common::model::AudioContent::default())
}

/// トラック 1 のクリップ 10 (頭 0) と、トラック 2 のクリップ 20 (頭 4、`linked` なら 10 と同じ content) を
/// 並べて表示し、全ノートを選んだ状態。
fn app_with_two_clips(first: Vec<Note>, second: Vec<Note>, linked: bool) -> AppData {
    let (mut app, _a, _p) = build_app();
    setup_clip(&mut app, 1, 10, first);
    app.edit_song(|song| {
        let content_id = if linked {
            song.tracks[0].clips[0].content_id
        } else {
            let cid = song.alloc_content_id();
            song.clip_contents.insert(cid, midi_content(second));
            cid
        };
        song.tracks.push(track_with(|t| {
            t.id = 2;
            t.clips = vec![Clip { id: 20, content_id, start_beat: 4.0, length_beats: 12.0, ..Clip::default() }];
        }));
    });
    let keys = [(1, 10), (2, 20)].map(|(track_id, clip_id)| ClipKey { track_id, clip_id });
    for key in keys {
        app.cur.view.look.piano_roll_views.insert(key, common::model::PianoRollViewState::default());
    }
    app.handle_event(AppEvent::SetClipSelection(keys.to_vec()));
    assert_eq!(app.shown_pianoroll_clips(), keys, "2 つとも表示する");
    // 複数表示の自動フィットを止め、px → 拍の換算を既定のズームに固定する。
    app.cur.peph.pending_pianoroll_fit = None;
    app.cur.view.look.multi_clip_view_key = keys.to_vec();
    app.cur.view.look.multi_clip_view = common::model::PianoRollViewState::default();
    let all = keys.map(|key| NoteKey::in_clip(key, clip_notes(&app, key.track_id, key.clip_id).iter().map(|n| n.id)));
    let all = all.concat();
    app.handle_event(AppEvent::SetNoteSelection(all.clone()));
    assert_eq!(app.selected_note_ids(), all);
    app
}

fn assert_spans(app: &AppData, track: u32, clip: u32, want: &[(f64, f64)]) {
    let got: Vec<_> = clip_notes(app, track, clip).iter().map(|n| (n.start_beat, n.duration_beats)).collect();
    let close = got.len() == want.len()
        && got.iter().zip(want).all(|(g, w)| (g.0 - w.0).abs() < 1e-3 && (g.1 - w.1).abs() < 1e-3);
    assert!(close, "got {got:?}, want {want:?}");
}

const SHIFT: Modifiers = Modifiers { shift: true, ..Modifiers::empty() };

/// Shift + 端ドラッグは選択全体を伸縮する: 反対側の端は動かず、開始と長さが同じ比率で変わる。
#[test]
fn shift_edge_drag_stretches_the_whole_selection() {
    let after = |from, to, pitch, mods| {
        let mut app = app_with_two_selected_notes();
        drag_edge(&mut app, from, to, pitch, mods);
        app
    };
    // 右端 5 → 8: 先頭 2 を固定して 2 倍。
    let mut app = after(5.0, 8.0, 62, SHIFT);
    assert_spans(&app, 1, 10, &[(2.0, 2.0), (6.0, 2.0)]);
    assert_eq!(app.selected_note_ids(), [1, 2].map(note_key), "選択は残る");
    app.handle_event(AppEvent::Undo);
    assert_spans(&app, 1, 10, &[(2.0, 1.0), (4.0, 1.0)]);
    // 途中のノートの右端 3 → 4 でも、掴んだ端がポインタに付いてくる (2 倍)。
    assert_spans(&after(3.0, 4.0, 60, SHIFT), 1, 10, &[(2.0, 2.0), (6.0, 2.0)]);
    // 左端 2 → 3.5: 末尾 5 を固定して半分。
    assert_spans(&after(2.0, 3.5, 60, SHIFT), 1, 10, &[(3.5, 0.5), (4.5, 0.5)]);
    // 左端をクリップの頭より前へ引いても、頭で止まり比率は保つ (5/3 倍)。
    assert_spans(&after(2.0, -0.5, 60, SHIFT), 1, 10, &[(0.0, 5.0 / 3.0), (10.0 / 3.0, 5.0 / 3.0)]);
    // Shift 無しは従来どおり各ノートの長さだけが同じ量変わる。
    assert_spans(&after(5.0, 6.0, 62, no_mods()), 1, 10, &[(2.0, 2.0), (4.0, 2.0)]);
    // 端の 1px 内側を掴んでも、伸びるのは引いた分だけ (端がポインタへ跳ばない)。
    let px = 1.0 / 64.0;
    assert_spans(&after(5.0 - px, 6.0 - px, 62, no_mods()), 1, 10, &[(2.0, 2.0), (4.0, 2.0)]);
}

/// 縮めて 2 つ目のクリップの前にあるオーディオ (終わり 4) に重なる倍率にはならない (1 音だけ止まって比率が崩れない)。
#[test]
fn stretch_across_clips_stops_at_every_neighbour() {
    let mut app = app_with_two_clips(vec![mk_note(60, 0.0, 1.0, 100)], vec![mk_note(62, 1.0, 1.0, 100)], false);
    app.edit_song(|song| {
        let content_id = song.alloc_content(audio_content(), String::new());
        song.tracks[1].clips.push(Clip { id: 21, start_beat: 0.0, length_beats: 4.0, content_id, ..Clip::default() });
    });
    drag_edge(&mut app, 6.0, 1.0, 62, SHIFT);
    assert_spans(&app, 1, 10, &[(0.0, 0.8)]);
    assert_spans(&app, 2, 20, &[(0.0, 0.8)]);
}

/// 同じ content を 2 つ表示して両方選んでも、掴んだ側の見え方で伸縮する。実体が 1 音なら普通の長さ変更。
#[test]
fn stretch_counts_a_linked_note_once() {
    let mut app = app_with_two_clips(vec![mk_note(60, 0.0, 1.0, 100), mk_note(62, 2.0, 1.0, 100)], Vec::new(), true);
    // クリップ 20 (頭 4) の 2 音目の右端 7 → 5.5 (半分): 軸は同じクリップの 1 音目の頭 (4)。
    drag_edge(&mut app, 7.0, 5.5, 62, SHIFT);
    assert_spans(&app, 2, 20, &[(0.0, 0.5), (1.0, 0.5)]);

    let mut app = app_with_two_clips(vec![mk_note(60, 0.0, 1.0, 100)], Vec::new(), true);
    drag_edge(&mut app, 5.0, 6.0, 60, SHIFT);
    assert_spans(&app, 2, 20, &[(0.0, 2.0)]);
}

/// 左端を外へ伸ばして空けた所に描くと、見えている所にそのまま入る (中身の拍は負)。中身の頭のノートは無傷。
#[test]
fn 左へ伸ばした空きに描くと見えた所に入る() {
    let mut app = app_with_two_clips(vec![mk_note(72, 0.0, 1.0, 100)], vec![mk_note(60, 0.0, 1.0, 100)], false);
    app.edit_song(|song| {
        let clip = &mut song.tracks[1].clips[0];
        (clip.start_beat, clip.length_beats, clip.content_offset_beats) = (2.0, 14.0, -2.0);
    });
    app.handle_event(AppEvent::SetPianoRollTargetClip(ClipKey { track_id: 2, clip_id: 20 }));
    let mut host = UiHost::<AppData>::no_redraw();
    host.shortcut_map_mut().bind("add_note", "Insert");
    let mut input = pointer_input(PointerFrame { pos: Some((beat_x(2.5), pitch_y(60))), ..PointerFrame::default() });
    input.keyboard = vec![key(PhysicalKey::Insert)];
    drive(&mut host, &mut app, input);
    assert_spans(&app, 2, 20, &[(0.0, 1.0), (-1.5, 1.0)]);
}

/// ロック中のトラックのノートは軸にならない。
#[test]
fn stretch_ignores_notes_of_a_locked_track() {
    let second = vec![mk_note(62, 0.0, 1.0, 100), mk_note(64, 2.0, 1.0, 100)];
    let mut app = app_with_two_clips(vec![mk_note(60, 0.0, 1.0, 100)], second, false);
    app.handle_event(AppEvent::TogglePianoRollTrackLock(1));
    drag_edge(&mut app, 7.0, 5.5, 64, SHIFT);
    assert_spans(&app, 1, 10, &[(0.0, 1.0)]);
    assert_spans(&app, 2, 20, &[(0.0, 0.5), (1.0, 0.5)]);
}

/// 格子に乗っていない端を Shift+クリックしただけでは伸縮しない。
#[test]
fn shift_click_on_an_off_grid_edge_does_not_stretch() {
    let (mut app, _a, _p) = build_app();
    app.cur.view.editor_snap_enabled = true;
    let notes = vec![(2.0, 0.6), (4.0, 1.0)];
    setup_clip(&mut app, 1, 10, notes.iter().map(|&(s, l)| mk_note(60, s, l, 100)).collect());
    app.handle_event(AppEvent::SetNoteSelection([1, 2].map(note_key).to_vec()));
    drag_edge(&mut app, 2.6, 2.6, 60, SHIFT);
    assert_spans(&app, 1, 10, &notes);
}

/// クリップの頭にある、格子より短いノートの左端を掴んでも落ちない。
#[test]
fn left_edge_of_a_short_note_at_the_head_can_be_grabbed() {
    let (mut app, _a, _p) = build_app();
    app.cur.view.editor_snap_enabled = true;
    setup_clip(&mut app, 1, 10, vec![mk_note(60, 0.0, 0.2, 100)]);
    drag_edge(&mut app, 0.0, 0.1, 60, no_mods());
    assert_eq!(clip_notes(&app, 1, 10).len(), 1);
}

/// 格子に乗っていない端・格子の 1 マスより短いノートの端は、押して離しただけでは動かない。引けば格子に乗る。
#[test]
fn an_off_grid_note_edge_moves_only_when_dragged() {
    // (引いた先 - 掴んだ端, 離した後の長さ)。ノートは [2.1, 2.2)、格子は 0.25 拍。
    for (edge, dx, want) in [(2.2, 0.0, (2.1, 0.1)), (2.1, 0.0, (2.1, 0.1)), (2.2, 0.25, (2.1, 0.4))] {
        let (mut app, _a, _p) = build_app();
        app.cur.view.editor_snap_enabled = true;
        app.cur.view.editor_snap_choice = 3; // 1/16
        setup_clip(&mut app, 1, 10, vec![mk_note(60, 2.1, 0.1, 100)]);
        drag_edge(&mut app, edge, edge + dx, 60, no_mods());
        assert_spans(&app, 1, 10, &[want]);
    }
}

// ============================================================
// r.md #162: 右ドラッグ削除
// ============================================================

fn right_press(x: f32, y: f32) -> PointerFrame {
    PointerFrame {
        pos: Some((x, y)),
        secondary_just_pressed: true,
        secondary_pressed: true,
        ..PointerFrame::default()
    }
}
fn right_hold(x: f32, y: f32) -> PointerFrame {
    PointerFrame { pos: Some((x, y)), secondary_pressed: true, ..PointerFrame::default() }
}
fn right_release(x: f32, y: f32) -> PointerFrame {
    PointerFrame { pos: Some((x, y)), secondary_just_released: true, ..PointerFrame::default() }
}
/// `pitch` の行の上端 y (= そのノート矩形の top)。
fn row_top(pitch: u8) -> f32 {
    GRID_Y + (84.0 - f32::from(pitch)) * 14.0
}

/// 空白から押して 1 フレームで 3 つのノートを飛び越える速いドラッグでも、通り道 (前フレーム →
/// 今フレームの線分) のノートを全部拾う。 通ったノートはその場で描かれなくなり、 Song は離すまで
/// 触らない。 離すと 1 回で消え、 undo 1 回で全部戻る。 選択に入っていた分は選択から外れる。
#[test]
fn 右ドラッグで通ったノートを離したときにまとめて消す() {
    let (mut app, _a, _p) = build_app();
    // A / B / C は 60 の行 (1, 3, 5 拍)、 D は 64 の行 (通らない)。id は A = 1、B = 2、D = 3、C = 4。
    let notes = vec![
        mk_note(60, 1.0, 1.0, 100),
        mk_note(60, 3.0, 1.0, 100),
        mk_note(64, 3.0, 1.0, 100),
        mk_note(60, 5.0, 1.0, 100),
    ];
    setup_clip(&mut app, 1, 10, notes);
    // A と D を選ぶ (範囲は 1..4 拍 × {60, 64} なので B も入る)。
    app.handle_event(daw_gui::app::AppEvent::SetNoteSelection([1, 3].map(note_key).to_vec()));
    let mut host = UiHost::<AppData>::no_redraw();
    let y = pitch_y(60);

    // 描画の検査は B / C で見る (A の左上は選択範囲の帯の左上と重なる)。
    let scene = drive(&mut host, &mut app, pointer_input(right_press(beat_x(0.5), y)));
    for beat in [3.0, 5.0] {
        assert!(!rects_at(&scene, beat_x(beat), row_top(60)).is_empty(), "押した時点では {beat} 拍のノートが描かれている");
    }
    let scene = drive(&mut host, &mut app, pointer_input(right_hold(beat_x(6.5), y)));
    for beat in [3.0, 5.0] {
        assert!(rects_at(&scene, beat_x(beat), row_top(60)).is_empty(), "通った {beat} 拍のノートは描かれない");
    }
    assert!(!rects_at(&scene, beat_x(3.0), row_top(64)).is_empty(), "通っていない D は描かれる");
    assert_eq!(clip_notes(&app, 1, 10).len(), 4, "離すまで Song は触らない");

    drive_pointer(&mut host, &mut app, right_release(beat_x(6.5), y));
    let left = clip_notes(&app, 1, 10);
    assert_eq!(left.len(), 1, "A / B / C が消える: got {left:?}");
    assert_eq!((left[0].pitch, left[0].start_beat), (64, 3.0), "D は残る");
    assert_eq!(app.selected_note_ids(), vec![note_key(3)], "選択は残った D だけ");

    app.handle_event(daw_gui::app::AppEvent::Undo);
    assert_eq!(clip_notes(&app, 1, 10).len(), 4, "undo 1 回で全部戻る");
}

/// ノートの上で押して (押した位置の 1 つ) 隣へ通しても、 押したまま Esc なら何も消えない。
/// Esc のフレームから隠していたノートが描かれ直し、 その後に離しても消えない。
#[test]
fn 右ドラッグ削除は押したまま_esc_で何も消さない() {
    let (mut app, _a, _p) = build_app();
    setup_clip(&mut app, 1, 10, vec![mk_note(60, 1.0, 1.0, 100), mk_note(60, 3.0, 1.0, 100)]);
    let mut host = UiHost::<AppData>::no_redraw();
    let y = pitch_y(60);
    drive_pointer(&mut host, &mut app, right_press(beat_x(1.5), y));
    let scene = drive(&mut host, &mut app, pointer_input(right_hold(beat_x(3.5), y)));
    assert!(rects_at(&scene, beat_x(1.0), row_top(60)).is_empty(), "押した位置のノートは隠れている");
    let mut esc = pointer_input(right_hold(beat_x(3.5), y));
    esc.keyboard = vec![key(PhysicalKey::Escape)];
    let scene = drive(&mut host, &mut app, esc);
    assert!(!rects_at(&scene, beat_x(1.0), row_top(60)).is_empty(), "Esc のフレームで隠していたノートが戻る");
    drive_pointer(&mut host, &mut app, right_release(beat_x(3.5), y));
    assert_eq!(clip_notes(&app, 1, 10).len(), 2, "何も消えない");
}

/// 右ドラッグ中に左を押したら、右ドラッグ削除は取り消して左に譲る (続けると、左で掴んだノートまで通り道に入って消える)。
#[test]
fn 右ドラッグ削除は左を押したら取り消す() {
    let (mut app, _a, _p) = build_app();
    setup_clip(
        &mut app,
        1,
        10,
        vec![mk_note(60, 1.0, 1.0, 100), mk_note(60, 3.0, 1.0, 100), mk_note(64, 3.0, 1.0, 100)],
    );
    let mut host = UiHost::<AppData>::no_redraw();
    let y = pitch_y(60);
    drive_pointer(&mut host, &mut app, right_press(beat_x(0.5), y));
    let scene = drive(&mut host, &mut app, pointer_input(right_hold(beat_x(3.5), y)));
    assert!(rects_at(&scene, beat_x(3.0), row_top(60)).is_empty(), "通ったノートは隠れている");
    // 右を押したまま、 音高 64 のノートの上で左を押す。
    let both = PointerFrame { primary_just_pressed: true, primary_pressed: true, ..right_hold(beat_x(3.5), pitch_y(64)) };
    let scene = drive(&mut host, &mut app, pointer_input(both));
    assert!(!rects_at(&scene, beat_x(3.0), row_top(60)).is_empty(), "左を押したフレームで隠していたノートが戻る");
    let left_up = PointerFrame { primary_just_released: true, ..right_hold(beat_x(3.5), pitch_y(64)) };
    drive_pointer(&mut host, &mut app, left_up);
    drive_pointer(&mut host, &mut app, right_release(beat_x(3.5), pitch_y(64)));
    assert_eq!(clip_notes(&app, 1, 10).len(), 3, "何も消えない");
}

/// 離したのを受け取れなかったら (浮動窓の上で離した等で、ボタンが上がったフレームしか来ない)
/// session を捨てる。 押していないホバーでノートを消し続けず、 後の右クリックで消えもしない。
#[test]
fn 右ドラッグ削除は離したのを取りこぼしたら捨てる() {
    let (mut app, _a, _p) = build_app();
    setup_clip(&mut app, 1, 10, vec![mk_note(60, 1.0, 1.0, 100), mk_note(60, 3.0, 1.0, 100)]);
    let mut host = UiHost::<AppData>::no_redraw();
    let y = pitch_y(60);
    drive_pointer(&mut host, &mut app, right_press(beat_x(0.5), y));
    // 離した合図が来ないまま、ボタンが上がった状態でノートの上をホバーする。
    let scene = drive(&mut host, &mut app, pointer_input(PointerFrame { pos: Some((beat_x(3.5), y)), ..PointerFrame::default() }));
    assert!(!rects_at(&scene, beat_x(3.0), row_top(60)).is_empty(), "押していないホバーでは隠れない");
    // 後で鍵盤の上を右クリックしても、何も消えない。
    drive_pointer(&mut host, &mut app, right_press(GRID_X - 10.0, y));
    drive_pointer(&mut host, &mut app, right_release(GRID_X - 10.0, y));
    assert_eq!(clip_notes(&app, 1, 10).len(), 2, "何も消えない");
}

/// 動かさない右クリックは、その位置のノートを 1 つだけ消す。 鍵盤の上の右クリックは何もしない。
#[test]
fn 右クリックはその位置のノートを_1_つ消す() {
    let (mut app, _a, _p) = build_app();
    setup_clip(&mut app, 1, 10, vec![mk_note(60, 1.0, 1.0, 100), mk_note(60, 3.0, 1.0, 100)]);
    let mut host = UiHost::<AppData>::no_redraw();
    let y = pitch_y(60);
    drive_pointer(&mut host, &mut app, right_press(GRID_X - 10.0, y));
    drive_pointer(&mut host, &mut app, right_release(GRID_X - 10.0, y));
    assert_eq!(clip_notes(&app, 1, 10).len(), 2, "鍵盤の上では消えない");

    drive_pointer(&mut host, &mut app, right_press(beat_x(3.5), y));
    drive_pointer(&mut host, &mut app, right_release(beat_x(3.5), y));
    let left = clip_notes(&app, 1, 10);
    assert_eq!(left.len(), 1, "押した位置のノートだけ消える: got {left:?}");
    assert_eq!(left[0].start_beat, 1.0);
}

// ============================================================
// selection (click / marquee replace / union / xor)
// ============================================================

#[test]
fn 範囲ドラッグは修飾キーに関係なく引き直す() {
    // 選択の SSoT は範囲 1 本なので、ドラッグは常に「引き直し」。 足すのは
    // Ctrl・Shift+**クリック** (`docs/plan_range_selection.md` §3.1)。
    // アレンジャーの範囲ドラッグと同じ規約 (面で操作感が割れない)。
    let (mut app, _a, _p) = build_app();
    setup_clip(&mut app, 1, 10, vec![mk_note(60, 2.0, 1.0, 100), mk_note(67, 6.0, 1.0, 100)]);
    let mut host = UiHost::<AppData>::no_redraw();
    for m in [no_mods(), modifiers(false, true, false), modifiers(true, false, false)] {
        app.handle_event(daw_gui::app::AppEvent::SetNoteSelection(vec![note_key(2)]));
        // 1 音目 (x[184,248]) だけを囲む (2 音目は x[440,504] で範囲外)。
        drive_pointer(&mut host, &mut app, press(150.0, 100.0, m));
        drive_pointer(&mut host, &mut app, hold(300.0, 400.0, m));
        drive_pointer(&mut host, &mut app, release(300.0, 400.0, m));
        assert_eq!(
            app.selected_note_ids(),
            vec![note_key(1)],
            "囲んだ note だけになる (UNION / XOR はしない)"
        );
    }
}

/// 範囲の左端は、ノートを描くときと同じく、押したマスの左の線。右端は最寄りの線。クリックだけなら選択は立たない。
#[test]
fn 範囲の左端はマスの左の線に寄る() {
    let (mut app, _a, _p) = build_app();
    setup_clip(&mut app, 1, 10, vec![mk_note(60, 2.0, 1.0, 100)]);
    app.cur.view.editor_snap_enabled = true;
    app.cur.view.editor_snap_choice = 3; // 1/16
    let mut host = UiHost::<AppData>::no_redraw();
    for (from, to) in [(1.7, 3.3), (3.3, 1.7)] {
        drive_pointer(&mut host, &mut app, press(beat_x(from), 100.0, no_mods()));
        drive_pointer(&mut host, &mut app, hold(beat_x(to), 400.0, no_mods()));
        drive_pointer(&mut host, &mut app, release(beat_x(to), 400.0, no_mods()));
        let sel = app.cur.selection.time.as_ref().expect("範囲");
        assert_eq!((sel.start_beat, sel.end_beat), (1.5, 3.25), "{from} から {to}");
    }
    drive_pointer(&mut host, &mut app, press(beat_x(1.7), 100.0, no_mods()));
    drive_pointer(&mut host, &mut app, release(beat_x(1.7), 100.0, no_mods()));
    assert!(app.selected_note_ids().is_empty(), "クリックは外す");
}

/// Ctrl はその行だけを足し、Shift は起点からそこまでの長方形にする。どちらかは押した瞬間のキーで決まる (離すときはキーを
/// 先に放していてよい)。
#[test]
fn ノートの_ctrl_クリックは行を足し_shift_クリックは間も選ぶ() {
    // 真ん中の 64 は、広げた後の時間には入るが、クリックしていない行。
    let notes = [(60, 2.0), (64, 4.0), (67, 6.0)];
    let center = |i: usize| (beat_x(notes[i].1 + 0.5), pitch_y(notes[i].0));
    for (held, want) in [(modifiers(true, false, false), vec![1, 3]), (modifiers(false, true, false), vec![1, 2, 3])] {
        let (mut app, _a, _p) = build_app();
        setup_clip(&mut app, 1, 10, notes.map(|(pitch, start)| mk_note(pitch, start, 1.0, 100)).to_vec());
        let mut host = UiHost::<AppData>::no_redraw();
        let mut click_with = |app: &mut AppData, i: usize, m: Modifiers| {
            let (x, y) = center(i);
            drive_pointer(&mut host, app, press(x, y, m));
            drive_pointer(&mut host, app, release(x, y, no_mods()));
        };
        click_with(&mut app, 0, no_mods());
        assert_eq!(app.selected_note_ids(), vec![note_key(1)]);
        click_with(&mut app, 2, held);
        assert_eq!(app.selected_note_ids(), want.into_iter().map(note_key).collect::<Vec<_>>(), "{held:?}");
        click_with(&mut app, 1, no_mods());
        assert_eq!(app.selected_note_ids(), vec![note_key(2)], "キー無しは選び直す");
    }
}

// ============================================================
// velocity lane drag
// ============================================================

/// 表示の先頭のノートの頭は、レーンの左の余白へはみ出して丸ごと見え、はみ出した側も掴める。
#[test]
fn velocity_lane_shows_and_grabs_the_whole_head_of_the_first_note() {
    let (mut app, _a, _p) = build_app();
    setup_clip(&mut app, 1, 10, vec![mk_note(60, 0.0, 1.0, 40)]);
    let mut host = UiHost::<AppData>::no_redraw();
    let scene = drive(&mut host, &mut app, FrameInput::default());
    let head = scene
        .iter_rects()
        .find(|r| r.rect.w == 8.0 && r.rect.h == 8.0 && (r.rect.x + 4.0 - beat_x(0.0)).abs() < 0.01 && r.rect.y > 540.0)
        .expect("先頭のノートの頭");
    let clip = head.clip_rect.expect("レーンに閉じる");
    assert!(clip.x <= head.rect.x, "頭の左半分が切れない: clip={clip:?} head={:?}", head.rect);

    drive_pointer(&mut host, &mut app, press(beat_x(0.0) - 3.0, 590.0, no_mods()));
    drive_pointer(&mut host, &mut app, hold(beat_x(0.0) - 3.0, VEL_Y_HIGH, no_mods()));
    drive_pointer(&mut host, &mut app, release(beat_x(0.0) - 3.0, VEL_Y_HIGH, no_mods()));
    assert!(clip_notes(&app, 1, 10)[0].velocity > 100);
}

/// 掴んでいる間は値が出て (動かすまでは今の値)、離すと消える。
#[test]
fn velocity_lane_drag_shows_the_value() {
    let (mut app, _a, _p) = build_app();
    setup_clip(&mut app, 1, 10, vec![mk_note(60, 2.0, 1.0, 40)]);
    let mut host = UiHost::<AppData>::no_redraw();
    let shows = |scene: &Scene, text: &str| scene.iter_glyphs().any(|t| t.text.as_ref() == text);
    let scene = drive(&mut host, &mut app, FrameInput::default());
    assert!(!shows(&scene, "40") && !shows(&scene, "127"));
    let scene = drive(&mut host, &mut app, pointer_input(press(184.0, 590.0, no_mods())));
    assert!(shows(&scene, "40"), "押しただけなら今の値");
    let scene = drive(&mut host, &mut app, pointer_input(release(184.0, 590.0, no_mods())));
    assert!(!shows(&scene, "40"), "離したフレームで消える (次のフレームが来るとは限らない)");

    drive_pointer(&mut host, &mut app, press(184.0, 580.0, no_mods()));
    let scene = drive(&mut host, &mut app, pointer_input(hold(184.0, 500.0, no_mods())));
    assert!(shows(&scene, "127"), "動かしている値 (上端)");
    let scene = drive(&mut host, &mut app, pointer_input(release(184.0, 500.0, no_mods())));
    assert!(!shows(&scene, "127"), "離したら消える");
    assert_eq!(clip_notes(&app, 1, 10)[0].velocity, 127, "表示した値で確定する");
}

/// ダブルクリックで既定値に戻る (1 Undo step)。
#[test]
fn velocity_lane_double_click_resets_to_default() {
    let (mut app, _a, _p) = build_app();
    setup_clip(&mut app, 1, 10, vec![mk_note(60, 2.0, 1.0, 40)]);
    let mut host = UiHost::<AppData>::no_redraw();
    let undo_before = app.cur.song_doc.undo_depth();
    click(&mut host, &mut app, 184.0, 590.0);
    assert_eq!(clip_notes(&app, 1, 10)[0].velocity, 40, "1 回目では変わらない");
    click(&mut host, &mut app, 184.0, 590.0);
    assert_eq!(clip_notes(&app, 1, 10)[0].velocity, common::model::DEFAULT_NOTE_VELOCITY);
    assert_eq!(app.cur.song_doc.undo_depth(), undo_before + 1);
}

/// 小さいドラッグ (3px 以上 5px 未満) の直後に掴み直しても、ダブルクリックとみなして既定値へ戻さない。
#[test]
fn velocity_lane_regrab_after_a_small_drag_does_not_reset() {
    let (mut app, _a, _p) = build_app();
    setup_clip(&mut app, 1, 10, vec![mk_note(60, 2.0, 1.0, 40)]);
    let mut host = UiHost::<AppData>::no_redraw();
    drive_pointer(&mut host, &mut app, press(184.0, 580.0, no_mods()));
    drive_pointer(&mut host, &mut app, hold(184.0, 576.0, no_mods()));
    drive_pointer(&mut host, &mut app, release(184.0, 576.0, no_mods()));
    let dragged = clip_notes(&app, 1, 10)[0].velocity;
    assert_ne!(dragged, 40, "前提: 4px のドラッグで値が確定する");
    click(&mut host, &mut app, 184.0, 576.0);
    assert_eq!(clip_notes(&app, 1, 10)[0].velocity, dragged);
}

/// ダブルクリックの 2 度目を押したまま grid へ動かして離しても、grid のクリックにならない (選択を変えない)。
#[test]
fn velocity_lane_double_click_released_over_the_grid_keeps_the_selection() {
    let (mut app, _a, _p) = build_app();
    setup_clip(&mut app, 1, 10, vec![mk_note(60, 2.0, 1.0, 40)]);
    let mut host = UiHost::<AppData>::no_redraw();
    click(&mut host, &mut app, 216.0, pitch_y(60));
    let selected = app.selected_note_ids();
    assert_eq!(selected.len(), 1, "前提: ノートを選択した");
    click(&mut host, &mut app, 184.0, 590.0);
    drive_pointer(&mut host, &mut app, press(184.0, 590.0, no_mods()));
    drive_pointer(&mut host, &mut app, hold(500.0, 200.0, no_mods()));
    drive_pointer(&mut host, &mut app, release(500.0, 200.0, no_mods()));
    assert_eq!(app.selected_note_ids(), selected);
    assert_eq!(clip_notes(&app, 1, 10)[0].velocity, common::model::DEFAULT_NOTE_VELOCITY);
}

/// #33 再現: 単一クリップで複数ノートを marquee 選択 → velocity ドラッグ。
/// 選択した全ノートの velocity が変わるべき。「一部しか」再現の観測用。
#[test]
fn repro33_marquee_then_velocity_drag_all_selected() {
    let (mut app, _a, _p) = build_app();
    // pitch 60、beats 2/3/4/5、len 1、初期 vel 40/50/60/70。bar x = 184/248/312/376。
    setup_clip(
        &mut app,
        1,
        10,
        vec![
            mk_note(60, 2.0, 1.0, 40),
            mk_note(60, 3.0, 1.0, 50),
            mk_note(60, 4.0, 1.0, 60),
            mk_note(60, 5.0, 1.0, 70),
        ],
    );
    let mut host = UiHost::<AppData>::no_redraw();
    // marquee: 空白 (100,100) から (460,400) へ。note rect x[184..440] y(pitch60)=[380,394] を全部囲む。
    drive_pointer(&mut host, &mut app, press(100.0, 100.0, no_mods()));
    drive_pointer(&mut host, &mut app, hold(460.0, 400.0, no_mods()));
    drive_pointer(&mut host, &mut app, release(460.0, 400.0, no_mods()));
    eprintln!("selected after marquee = {:?}", app.selected_note_ids());
    // velocity drag: note1 の bar (x=184) を press → 上端付近 (高 vel) へ。
    drive_pointer(&mut host, &mut app, press(184.0, 590.0, no_mods()));
    drive_pointer(&mut host, &mut app, hold(184.0, VEL_Y_HIGH, no_mods()));
    drive_pointer(&mut host, &mut app, release(184.0, VEL_Y_HIGH, no_mods()));
    let vels: Vec<u8> = clip_notes(&app, 1, 10).iter().map(|n| n.velocity).collect();
    eprintln!("velocities after drag = {vels:?}");
    assert!(
        vels.iter().all(|&v| v > 100),
        "選択した全ノートの velocity が上がるべき: got {vels:?}"
    );
}

/// #33 本命再現: velocity lane はノートを start_beat の x に集約する (pitch 無視) ため、
/// 同じ拍に複数ノート (ハーモニー / 密集) があると、選択中ノートの bar を掴んだつもりでも
/// hit-test が「その x の最前面 (visible 順で最後) の1ノート」を返し、それが選択外だと
/// 選択中ノートが編集されない。選択を優先すべき。
#[test]
fn repro33_velocity_same_beat_prefers_selection() {
    let (mut app, _a, _p) = build_app();
    // 同じ beat 2 に pitch 60 (id 1) と pitch 67 (id 2)。bar は両方 x=184 に重なる。
    setup_clip(
        &mut app,
        1,
        10,
        vec![mk_note(60, 2.0, 1.0, 40), mk_note(67, 2.0, 1.0, 40)],
    );
    let mut host = UiHost::<AppData>::no_redraw();
    // marquee で pitch 60 だけ選択 (y 360..400 は pitch60 rect[380,394] を含み pitch67[282,296] を含まない)。
    drive_pointer(&mut host, &mut app, press(150.0, 360.0, no_mods()));
    drive_pointer(&mut host, &mut app, hold(300.0, 400.0, no_mods()));
    drive_pointer(&mut host, &mut app, release(300.0, 400.0, no_mods()));
    assert_eq!(
        app.selected_note_ids(),
        vec![note_key(1)],
        "pitch60 (id 1) だけ選択されるべき: got {:?}",
        app.selected_note_ids()
    );
    // velocity drag: 重なった bar (x=184) を掴んで上げる。選択 (pitch60) が編集されるべき。
    drive_pointer(&mut host, &mut app, press(184.0, 590.0, no_mods()));
    drive_pointer(&mut host, &mut app, hold(184.0, VEL_Y_HIGH, no_mods()));
    drive_pointer(&mut host, &mut app, release(184.0, VEL_Y_HIGH, no_mods()));
    let notes = clip_notes(&app, 1, 10);
    let pitch60 = notes.iter().find(|n| n.pitch == 60).unwrap().velocity;
    let pitch67 = notes.iter().find(|n| n.pitch == 67).unwrap().velocity;
    eprintln!("after drag: pitch60={pitch60} pitch67={pitch67}");
    assert!(pitch60 > 100, "選択中の pitch60 の velocity が上がるべき: got {pitch60}");
    assert_eq!(pitch67, 40, "非選択の pitch67 は変わらないべき: got {pitch67}");
}

// ============================================================
// r.md #163: 下段レーンの「Velocity / 確率」切り替え
// ============================================================

/// 切り替えはレーン左 (鍵盤の真下、x 0..56 × y 540..600) に縦 2 段: 上 = Velocity / 下 = 確率。
const SWITCH_X: f32 = 28.0;
const SWITCH_PROBABILITY_Y: f32 = 578.0;

fn click(host: &mut UiHost<AppData>, app: &mut AppData, x: f32, y: f32) {
    drive_pointer(host, app, press(x, y, no_mods()));
    drive_pointer(host, app, release(x, y, no_mods()));
}

/// 「確率」に切り替えると、同じロリポップの drag が発音確率を書く (ベロシティは触らない)。
/// 切り替えは見方の都合なので dirty を立てず、確率の drag は 1 Undo step。
#[test]
fn lane_switch_to_probability_then_drag_sets_probability() {
    let (mut app, _a, _p) = build_app();
    setup_clip(&mut app, 1, 10, vec![mk_note(60, 2.0, 1.0, 40)]); // bar x = 184
    app.cur.song_doc.mark_saved();
    let mut host = UiHost::<AppData>::no_redraw();
    click(&mut host, &mut app, SWITCH_X, SWITCH_PROBABILITY_Y);
    assert_eq!(app.cur.view.look.piano_roll_lane, common::model::PianoRollLane::Probability);
    assert!(!app.cur.song_doc.is_dirty(), "レーンの切り替えは dirty を立てない");

    let undo_before = app.cur.song_doc.undo_depth();
    drive_pointer(&mut host, &mut app, press(184.0, 590.0, no_mods()));
    drive_pointer(&mut host, &mut app, hold(184.0, 575.0, no_mods()));
    drive_pointer(&mut host, &mut app, release(184.0, 575.0, no_mods()));
    let n = &clip_notes(&app, 1, 10)[0];
    assert!((30..=60).contains(&n.probability), "頭を上端まで行かない高さへ: got {}", n.probability);
    assert_eq!(n.velocity, 40, "確率のレーンではベロシティを触らない");
    assert_eq!(app.cur.song_doc.undo_depth(), undo_before + 1, "1 drag = 1 Undo step");

    // 下端より下まで引くと 0% (鳴らないノート) にできる。
    drive_pointer(&mut host, &mut app, press(184.0, 575.0, no_mods()));
    drive_pointer(&mut host, &mut app, hold(184.0, 650.0, no_mods()));
    drive_pointer(&mut host, &mut app, release(184.0, 650.0, no_mods()));
    assert_eq!(clip_notes(&app, 1, 10)[0].probability, 0);
}

/// ノートの上の発音確率の印 (丸) の左上 (グリッドに入るものだけ、描いた順)。
fn probability_marks(scene: &Scene) -> Vec<(f32, f32)> {
    let is_mark = |r: &&daw_ui_renderer::RectCommand| {
        r.rect.w == r.rect.h && (3.0..=8.0).contains(&r.rect.w) && r.radius == [r.rect.w * 0.5; 4] && r.rect.y < 540.0
    };
    scene.iter_rects().filter(is_mark).map(|r| (r.rect.x, r.rect.y)).collect()
}

/// 掴んだノートの絵 (半透明の塗り) は元のノートの上に重なるので、印もその上に描く。押しただけでも、動かしても、写しても。
#[test]
fn 掴んで動かしているノートにも確率の印が出る() {
    let (mut app, _a, _p) = build_app();
    setup_clip(&mut app, 1, 10, vec![Note { probability: 40, ..mk_note(60, 2.0, 1.0, 100) }]);
    let mut host = UiHost::<AppData>::no_redraw();
    let scene = drive(&mut host, &mut app, FrameInput::default());
    let [at] = probability_marks(&scene)[..] else { panic!("止まっているノートの印は 1 つ") };
    // 塗りより後に描いた印だけが見える。
    let style = daw_gui::widgets::piano_roll::PianoRollStyle::from_theme(&app.theme);
    let on_top = |scene: &Scene, fill| {
        let last = scene.iter_rects().collect::<Vec<_>>().iter().rposition(|r| r.fill == fill && r.rect.y < 540.0).expect("掴んだノートの塗り");
        let mut after = Scene::new();
        after.primitives = scene.iter_rects().skip(last + 1).map(|r| daw_ui_renderer::Primitive::Rect(*r)).collect();
        probability_marks(&after)
    };
    let y = pitch_y(60);
    let scene = drive(&mut host, &mut app, pointer_input(press(beat_x(2.5), y, no_mods())));
    assert_eq!(on_top(&scene, style.note_selected_fill), [at], "押しただけ");
    let moved = [(at.0 + 64.0, at.1 - 28.0)];
    let to = (beat_x(3.5), pitch_y(62));
    let scene = drive(&mut host, &mut app, pointer_input(hold(to.0, to.1, no_mods())));
    assert_eq!(on_top(&scene, style.note_selected_fill), moved, "動かしている先");
    let scene = drive(&mut host, &mut app, pointer_input(hold(to.0, to.1, modifiers(true, false, false))));
    assert_eq!(on_top(&scene, style.note_clone_ghost_fill), moved, "写しの先");
}

/// 下段レーンの `beat` 拍の柱の頭の上端 (描いた順)。
fn lane_heads(scene: &Scene, beat: f64) -> Vec<f32> {
    let here = |r: &&daw_ui_renderer::RectCommand| r.rect.y > 540.0 && r.rect.w == 8.0 && (r.rect.x + 4.0 - beat_x(beat)).abs() < 0.5;
    scene.iter_rects().filter(here).map(|r| r.rect.y).collect()
}

/// 下段レーンの柱も、ノートを動かす先に、置いた後の値で出る。
#[test]
fn 動かしているノートの値が下段レーンの行き先にも出る() {
    use common::model::PianoRollLane;
    let (mut app, _a, _p) = build_app();
    setup_clip(&mut app, 1, 10, vec![Note { probability: 40, ..mk_note(60, 2.0, 1.0, 100) }]);
    for lane in [PianoRollLane::Velocity, PianoRollLane::Probability] {
        app.cur.view.look.piano_roll_lane = lane;
        let mut host = UiHost::<AppData>::no_redraw();
        let at = lane_heads(&drive(&mut host, &mut app, FrameInput::default()), 2.0);
        assert_eq!(at.len(), 1);
        drive_pointer(&mut host, &mut app, press(beat_x(2.5), pitch_y(60), no_mods()));
        let scene = drive(&mut host, &mut app, pointer_input(hold(beat_x(4.5), pitch_y(60), no_mods())));
        assert_eq!(lane_heads(&scene, 4.0), at, "{lane:?}");
        let mut esc = pointer_input(hold(beat_x(4.5), pitch_y(60), no_mods()));
        esc.keyboard = vec![key(PhysicalKey::Escape)];
        assert_eq!(lane_heads(&drive(&mut host, &mut app, esc), 4.0), [0.0; 0], "やめたら消える");
        drive_pointer(&mut host, &mut app, release(beat_x(4.5), pitch_y(60), no_mods()));
    }
}

/// 下段レーンで値を引いている間、レーンの柱だけでなくグリッドのノートも離したときの姿になる (確率の印・強さの濃さ)。
#[test]
fn 下段レーンを引いている間グリッドのノートにも値が出る() {
    let (mut app, _a, _p) = build_app();
    setup_clip(&mut app, 1, 10, vec![mk_note(60, 2.0, 1.0, 40)]);
    let mut host = UiHost::<AppData>::no_redraw();
    let body = |scene: &Scene| {
        let r = scene.iter_rects().find(|r| (r.rect.x - beat_x(2.0)).abs() < 0.5 && (r.rect.w - 64.0).abs() < 1.5 && r.rect.y < 540.0);
        r.expect("ノート").fill
    };
    let before = body(&drive(&mut host, &mut app, FrameInput::default()));
    drive_pointer(&mut host, &mut app, press(184.0, 590.0, no_mods()));
    let held = body(&drive(&mut host, &mut app, pointer_input(hold(184.0, VEL_Y_HIGH, no_mods()))));
    drive_pointer(&mut host, &mut app, release(184.0, VEL_Y_HIGH, no_mods()));
    let after = body(&drive(&mut host, &mut app, FrameInput::default()));
    assert_ne!(before, after, "前提: 強さで濃さが変わる");
    assert_eq!(held, after, "強さ");

    app.cur.view.look.piano_roll_lane = common::model::PianoRollLane::Probability;
    drive_pointer(&mut host, &mut app, press(184.0, 560.0, no_mods()));
    let scene = drive(&mut host, &mut app, pointer_input(hold(184.0, 575.0, no_mods())));
    let held = probability_marks(&scene);
    drive_pointer(&mut host, &mut app, release(184.0, 575.0, no_mods()));
    let after = probability_marks(&drive(&mut host, &mut app, FrameInput::default()));
    assert_eq!(after.len(), 1, "前提: 離すと印が付く");
    assert_eq!(held, after, "確率");
}

/// 下段レーンを引いている間も、値が変わるたびに engine へ届く (再生しながら引くと音に出る)。1 drag = 1 Undo step。
#[test]
fn 下段レーンを引いている間も値が_engine_へ届く() {
    use common::model::PianoRollLane;
    for lane in [PianoRollLane::Velocity, PianoRollLane::Probability] {
        let (mut app, mut audio, _p) = build_app();
        setup_clip(&mut app, 1, 10, vec![mk_note(60, 2.0, 1.0, 100)]);
        app.cur.view.look.piano_roll_lane = lane;
        let value = |n: &Note| if lane == PianoRollLane::Velocity { n.velocity } else { n.probability };
        // フレーム末の同期で engine へ送った値 (送らなければ `None`)。
        let mut sent = |app: &mut AppData| {
            app.flush_all_song_sync();
            let songs = std::iter::from_fn(|| audio.try_recv().ok());
            songs.filter_map(|c| if let AudioCommand::LoadSong { song, .. } = c { Some(song) } else { None }).last().map(|s| {
                let notes = s.clip_contents.values().find_map(|c| c.notes()).expect("ノート");
                value(&notes[0])
            })
        };
        let mut host = UiHost::<AppData>::no_redraw();
        let before = sent(&mut app).expect("前提: 最初に 1 度送る");
        let depth = app.cur.song_doc.undo_depth();
        drive_pointer(&mut host, &mut app, press(184.0, 560.0, no_mods()));
        assert_eq!(sent(&mut app), None, "{lane:?}: 押しただけでは変わらない");
        assert!(!app.cur.song_doc.gesture_active(), "{lane:?}: 同じ押下で確定した入力欄の編集を巻き込まない");
        drive_pointer(&mut host, &mut app, hold(184.0, 620.0, no_mods()));
        assert_eq!(sent(&mut app), Some(0), "{lane:?}: 下端");
        drive_pointer(&mut host, &mut app, hold(184.0, 620.0, no_mods()));
        assert_eq!(sent(&mut app), None, "{lane:?}: 値が同じなら送らない");
        drive_pointer(&mut host, &mut app, hold(184.0, 575.0, no_mods()));
        let dragged = sent(&mut app).expect("動かしたら送る");
        assert!(0 < dragged && dragged < before, "{lane:?}: {dragged}");
        drive_pointer(&mut host, &mut app, release(184.0, 575.0, no_mods()));
        drive_pointer(&mut host, &mut app, PointerFrame::default());
        assert_eq!(value(&clip_notes(&app, 1, 10)[0]), dragged, "{lane:?}: 離したときの値");
        assert_eq!(app.cur.song_doc.undo_depth(), depth + 1, "{lane:?}: 1 drag = 1 Undo step");
        assert!(!app.cur.song_doc.gesture_active(), "{lane:?}: 離したら次の編集は別の step");
        app.cur.song_doc.undo();
        assert_eq!(value(&clip_notes(&app, 1, 10)[0]), before, "{lane:?}: Undo 1 回で押す前へ");
    }
}

/// 下段レーンを引いている途中でやめると、値が違っていた全部のノートが押す前の値へ戻る: 押したまま Esc と、押した所まで
/// 引き戻したとき。途中でピアノロールが消えても、後の編集は同じ Undo step に入らない。
#[test]
fn 下段レーンを引くのをやめると押す前の値へ戻る() {
    let velocities = |app: &AppData| clip_notes(app, 1, 10).iter().map(|n| n.velocity).collect::<Vec<_>>();
    let dragging = || {
        let (mut app, audio, plugin) = build_app();
        setup_clip(&mut app, 1, 10, vec![mk_note(60, 2.0, 1.0, 40), mk_note(64, 4.0, 1.0, 90)]);
        app.handle_event(AppEvent::SetNoteSelection(vec![note_key(1), note_key(2)]));
        let mut host = UiHost::<AppData>::no_redraw();
        drive_pointer(&mut host, &mut app, press(184.0, 580.0, no_mods()));
        drive_pointer(&mut host, &mut app, hold(184.0, 500.0, no_mods()));
        assert_eq!(velocities(&app), [127, 127], "前提: 引いている間に変わる");
        (app, host, audio, plugin)
    };

    let (mut app, mut host, _a, _p) = dragging();
    let esc = FrameInput { keyboard: vec![key(PhysicalKey::Escape)], ..pointer_input(hold(184.0, 500.0, no_mods())) };
    drive(&mut host, &mut app, esc);
    assert_eq!(velocities(&app), [40, 90], "Esc");
    drive_pointer(&mut host, &mut app, hold(184.0, 510.0, no_mods()));
    drive_pointer(&mut host, &mut app, release(184.0, 510.0, no_mods()));
    assert_eq!(velocities(&app), [40, 90], "Esc の後は離しても書かない");
    assert!(!app.cur.song_doc.gesture_active());

    let (mut app, mut host, _a, _p) = dragging();
    drive_pointer(&mut host, &mut app, hold(184.0, 581.0, no_mods()));
    drive_pointer(&mut host, &mut app, release(184.0, 581.0, no_mods()));
    assert_eq!(velocities(&app), [40, 90], "押した所へ引き戻す");

    let (mut app, _host, _a, _p) = dragging();
    daw_gui::view::scrub_gesture::sweep(&mut app);
    daw_gui::view::scrub_gesture::sweep(&mut app);
    assert!(!app.cur.song_doc.gesture_active(), "描かれなくなったら閉じる");
}

/// ノートを動かす間の柱は、同じ中身を見せる開いていないクリップの所には出ない (止まっているときと同じ)。
#[test]
fn 開いていない写しの柱は下段レーンに出ない() {
    let (mut app, _a, _p) = build_app();
    setup_clip(&mut app, 1, 10, vec![mk_note(60, 1.0, 1.0, 40)]);
    app.edit_song(|song| {
        let clips = &mut song.tracks[0].clips;
        clips[0].length_beats = 4.0;
        clips.push(Clip { id: 11, start_beat: 4.0, ..clips[0].clone() });
    });
    app.handle_event(AppEvent::SetClipSelection(vec![ClipKey { track_id: 1, clip_id: 10 }]));
    app.cur.peph.pending_pianoroll_fit = None;
    let mut host = UiHost::<AppData>::no_redraw();
    drive_pointer(&mut host, &mut app, press(beat_x(1.5), pitch_y(60), no_mods()));
    let scene = drive(&mut host, &mut app, pointer_input(hold(beat_x(2.5), pitch_y(60), no_mods())));
    assert_eq!([2.0, 6.0].map(|beat| lane_heads(&scene, beat).len()), [1, 0]);
}

/// レーンを引いている値は、一緒に開いている同じ中身のクリップの同じノートにも出る (確定はどちらも変える)。
#[test]
fn 下段レーンを引いている値は開いている写しにも出る() {
    let mut app = app_with_two_clips(vec![mk_note(60, 1.0, 1.0, 40)], Vec::new(), true);
    app.handle_event(AppEvent::SetNoteSelection(Vec::new()));
    let mut host = UiHost::<AppData>::no_redraw();
    let heads = |scene: &Scene| [1.0, 5.0].map(|beat| lane_heads(scene, beat));
    let before = heads(&drive(&mut host, &mut app, FrameInput::default()));
    drive_pointer(&mut host, &mut app, press(beat_x(1.0), 590.0, no_mods()));
    let held = heads(&drive(&mut host, &mut app, pointer_input(hold(beat_x(1.0), VEL_Y_HIGH, no_mods()))));
    drive_pointer(&mut host, &mut app, release(beat_x(1.0), VEL_Y_HIGH, no_mods()));
    let after = heads(&drive(&mut host, &mut app, FrameInput::default()));
    assert!(after.iter().all(|h| h.len() == 1) && before[1] != after[1], "前提: 離すと写しも変わる");
    assert_eq!(held, after);
}

/// 歌唱トラック (VOICEVOX、事前合成) には発音確率が効かないので、表示中が歌唱クリップだけなら切り替えを出さず
/// (押しても何も起きない)、保存された切り替えが「確率」でもレーンはベロシティを編集する。
#[test]
fn vocal_only_clip_offers_no_probability_lane() {
    use common::model::{Device, PluginInstance};
    let (mut app, _a, _p) = build_app();
    setup_clip(&mut app, 1, 10, vec![mk_note(60, 2.0, 1.0, 40)]);
    app.edit_song(|song| {
        song.tracks[0].devices.push(Device::Plugin(PluginInstance::with_ports(
            common::plugin_db::BUILTIN_ID_VOICEVOX.to_string(),
            common::plugin_format::PluginFormat::Builtin,
            common::port_config::PortConfig { has_note_input: true, has_audio_output: true, ..Default::default() },
        )));
    });
    assert!(app.cur.song_doc.song().tracks[0].is_voicevox_vocal());
    let mut host = UiHost::<AppData>::no_redraw();
    click(&mut host, &mut app, SWITCH_X, SWITCH_PROBABILITY_Y);
    assert_eq!(
        app.cur.view.look.piano_roll_lane,
        common::model::PianoRollLane::Velocity,
        "歌唱クリップだけなら切り替えは出ない"
    );

    app.cur.view.look.piano_roll_lane = common::model::PianoRollLane::Probability;
    drive_pointer(&mut host, &mut app, press(184.0, 590.0, no_mods()));
    drive_pointer(&mut host, &mut app, hold(184.0, VEL_Y_HIGH, no_mods()));
    drive_pointer(&mut host, &mut app, release(184.0, VEL_Y_HIGH, no_mods()));
    let n = &clip_notes(&app, 1, 10)[0];
    assert!(n.velocity > 100, "レーンはベロシティを編集する: got {}", n.velocity);
    assert_eq!(n.probability, 100, "歌唱ノートの確率は触らない");
}

// ============================================================
// ruler: playhead seek / loop range
// ============================================================

#[test]
fn ruler_plain_click_seeks_playhead() {
    let (mut app, _a, _p) = build_app();
    setup_clip(&mut app, 1, 10, vec![]);
    let mut host = UiHost::<AppData>::no_redraw();
    // ruler y=34、beat 2 = x 184。
    drive_pointer(&mut host, &mut app, press(184.0, RULER_Y, no_mods()));
    drive_pointer(&mut host, &mut app, release(184.0, RULER_Y, no_mods()));
    assert!(
        app.cur.transport.playhead_beat.is_some_and(|b| (b - 2.0).abs() < 1e-3),
        "playhead が beat 2.0 へ: got {:?}",
        app.cur.transport.playhead_beat
    );
}

#[test]
fn ruler_shift_drag_sets_loop_range() {
    let (mut app, _a, _p) = build_app();
    setup_clip(&mut app, 1, 10, vec![]);
    let mut host = UiHost::<AppData>::no_redraw();
    let m = modifiers(false, true, false);
    // Shift+ruler drag: beat 1 (x120) → beat 4 (x312)。
    drive_pointer(&mut host, &mut app, press(120.0, RULER_Y, m));
    drive_pointer(&mut host, &mut app, hold(312.0, RULER_Y, m));
    drive_pointer(&mut host, &mut app, release(312.0, RULER_Y, m));
    let region = app.cur.transport.loop_region;
    assert!(
        (region.start_beat - 1.0).abs() < 1e-3 && (region.end_beat - 4.0).abs() < 1e-3,
        "loop 範囲 [1,4]: got [{}, {}]",
        region.start_beat,
        region.end_beat
    );
}

/// トラック 1 に 1 小節のセルを作って開く (view は既定値 = 幾何は module doc どおり)。
fn open_cell(app: &mut AppData, notes: Vec<Note>) -> ClipKey {
    setup_clip(app, 1, 10, vec![]);
    app.create_launcher_cell(daw_gui::event_launcher::LauncherRow::Track(1), 0);
    let clip = app.cur.song_doc.song().tracks[0].session_clips[0].clip.clone();
    app.edit_song(|song| {
        song.clip_contents.insert(clip.content_id, midi_content(notes));
    });
    let key = ClipKey { track_id: 1, clip_id: clip.id };
    app.cur.view.look.piano_roll_views.insert(key, common::model::PianoRollViewState::default());
    // 初めて開いたセルの auto-fit (grid の実寸待ち) を取り消す — px → 拍の換算を既定ズームに固定する。
    app.cur.peph.pending_pianoroll_fit = None;
    key
}

fn drag_ruler(app: &mut AppData, from: f64, to: f64, m: Modifiers) {
    let mut host = UiHost::<AppData>::no_redraw();
    drive_pointer(&mut host, app, press(beat_x(from), RULER_Y, m));
    drive_pointer(&mut host, app, hold(beat_x(to), RULER_Y, m));
    drive_pointer(&mut host, app, release(beat_x(to), RULER_Y, m));
}

#[test]
fn セルのルーラーの帯でループを編集する() {
    let (mut app, _a, _p) = build_app();
    let key = open_cell(&mut app, vec![mk_note(60, 1.0, 1.0, 100)]);
    let song_loop = app.cur.transport.loop_region;
    let window = |app: &AppData| app.cur.song_doc.song().clip_by_key(key).expect("cell").content_window();
    let near = |a: (f64, f64), b: (f64, f64)| {
        assert!((a.0 - b.0).abs() < 1e-3 && (a.1 - b.1).abs() < 1e-3, "got {a:?}, want {b:?}");
    };
    drag_ruler(&mut app, 4.0, 8.0, no_mods());
    near(window(&app), (0.0, 8.0));
    // 頭を動かしても画面のノートは動かないので、以後も content 拍 = 画面の拍。
    drag_ruler(&mut app, 0.0, 2.0, no_mods());
    near(window(&app), (2.0, 8.0));
    drag_ruler(&mut app, 5.0, 6.0, no_mods());
    near(window(&app), (3.0, 9.0));
    // 中身の頭より前へも出せる。
    drag_ruler(&mut app, 5.0, 1.0, no_mods());
    near(window(&app), (-1.0, 5.0));
    drag_ruler(&mut app, 2.0, 3.0, no_mods());
    near(window(&app), (0.0, 6.0));
    // 帯の外の素のドラッグは、ループも曲の再生位置も動かさない。
    let playhead = app.cur.transport.playhead_beat;
    drag_ruler(&mut app, 8.0, 9.0, no_mods());
    near(window(&app), (0.0, 6.0));
    assert_eq!(app.cur.transport.playhead_beat, playhead);
    // Shift+ドラッグは帯の上から始めても範囲の引き直し。
    drag_ruler(&mut app, 2.0, 5.0, modifiers(false, true, false));
    near(window(&app), (2.0, 5.0));
    let after = app.cur.transport.loop_region;
    assert_eq!((after.start_beat, after.end_beat), (song_loop.start_beat, song_loop.end_beat), "曲のループは触らない");
}

/// 帯の上でも外でも、素のクリックはセルのホームを置く。帯の端でも、動かさなければループは変わらない。
#[test]
fn セルのルーラーのクリックでホームを置く() {
    let (mut app, _a, _p) = build_app();
    let key = open_cell(&mut app, vec![mk_note(60, 1.0, 1.0, 100)]);
    drag_ruler(&mut app, 4.0, 8.0, no_mods());
    drag_ruler(&mut app, 0.0, 2.0, no_mods());
    app.cur.view.editor_snap_enabled = true;
    app.cur.view.editor_snap_choice = 1; // 1/4 = 1 拍
    let cell = daw_gui::event_launcher::LauncherCellKey::Track(key);
    let window = app.cur.song_doc.song().clip_by_key(key).expect("cell").content_window();
    let playhead = app.cur.transport.playhead_beat;
    // 窓は 2〜8 拍。(押す拍, ▽ の拍)。終わりより後ろは最後の線、前は頭。
    for (at, home) in [(5.1, 5.0), (2.0, 2.0), (8.0, 7.0), (10.0, 7.0), (1.0, 2.0)] {
        drag_ruler(&mut app, at, at, no_mods());
        assert!(app.editor_home_beat(key).is_some_and(|b| (b - home).abs() < 1e-3), "{at} 拍: {:?}", app.editor_home_beat(key));
        assert_eq!(app.cell_home_phase(cell).map(f64::round), Some(home - 2.0));
    }
    assert_eq!(app.cur.song_doc.song().clip_by_key(key).expect("cell").content_window(), window);
    assert_eq!(app.cur.transport.playhead_beat, playhead, "曲の再生位置を動かした");

    // ループの頭を動かしても、▽ は同じ拍に残る。
    drag_ruler(&mut app, 5.0, 5.0, no_mods());
    drag_ruler(&mut app, 2.0, 3.0, no_mods());
    assert!(app.editor_home_beat(key).is_some_and(|b| (b - 5.0).abs() < 1e-3), "{:?}", app.editor_home_beat(key));
}

// ============================================================
// 離したのを受け取れなかったドラッグ
// ============================================================

/// 掴んだまま描かれなくなった / 浮かぶ窓の上で離したドラッグは捨てる。押していないポインタに付いて動かず、次の
/// クリックで確定もしない。
#[test]
fn 離したのを取りこぼしたドラッグは捨てる() {
    let window = Rect { x: 600.0, y: 300.0, w: 100.0, h: 100.0 };
    let shift = modifiers(false, true, false);
    for (name, (x, y), m) in [
        ("ノート", (beat_x(2.5), pitch_y(60)), no_mods()),
        ("ノートの右端", (beat_x(3.0) - 2.0, pitch_y(60)), no_mods()),
        ("ベロシティ", (beat_x(2.0), VEL_Y_HIGH + 10.0), no_mods()),
        ("再生位置", (beat_x(5.0), RULER_Y), no_mods()),
        ("ループ", (beat_x(5.0), RULER_Y), shift),
    ] {
        for hidden in [true, false] {
            let (mut app, _a, _p) = build_app();
            setup_clip(&mut app, 1, 10, vec![mk_note(60, 2.0, 1.0, 100)]);
            let mut host = UiHost::<AppData>::no_redraw();
            let mut frame = |p: PointerFrame, shown: bool| {
                let screen = PhysicalSize { width: WIDGET_RECT.w as u32, height: WIDGET_RECT.h as u32 };
                host.frame(&mut app, &mut Scene::new(), screen, pointer_input(p), |app, ui| {
                    ui.reserve_floating_region("window", window);
                    if shown {
                        let _ = piano_roll(app, ui, WIDGET_RECT);
                    }
                });
                let notes: Vec<_> =
                    clip_notes(&app, 1, 10).iter().map(|n| (n.pitch, n.start_beat, n.duration_beats, n.velocity)).collect();
                (notes, app.cur.transport.loop_region, app.cur.transport.playhead_beat)
            };
            let hover = |x: f32, y: f32| PointerFrame { pos: Some((x, y)), ..PointerFrame::default() };

            frame(press(x, y, m), true);
            frame(hold(x + 64.0, y, m), true);
            let released = if hidden {
                frame(release(x + 64.0, y, m), false)
            } else {
                frame(hold(650.0, 350.0, m), true);
                frame(release(650.0, 350.0, m), true)
            };
            frame(hover(beat_x(8.0), y), true);
            assert_eq!(frame(hover(beat_x(9.0), y), true), released, "{name} (hidden={hidden}): 付いて動かない");
            frame(press(beat_x(9.0), pitch_y(80), no_mods()), true);
            let clicked = frame(release(beat_x(9.0), pitch_y(80), no_mods()), true);
            assert_eq!(clicked, released, "{name} (hidden={hidden}): 次のクリックで確定しない");
        }
    }
}

/// 押している間に曲の側で起きる編集 (Undo など)。
fn edit_notes_of_clip(app: &mut AppData, edit: impl FnOnce(&mut Vec<Note>)) {
    app.edit_song(|song| edit(song.notes_in_clip_mut(note_key(1).clip).expect("トラック 1 のクリップ 10")));
}

/// 掴んでいる間に曲が変わっても、掴んだノートがそのままならドラッグは続き、離した所で確定する。掴んだノート自身が
/// 変わった / 消えた (Undo など) ら離す (押した時点の値からの差で上書きしない)。
#[test]
fn ドラッグは掴んだノートが曲の側で変わったときだけ離す() {
    type Shape = (u8, f64, u8);
    type Change = fn(&mut Vec<Note>);
    let (grabbed, other) = (mk_note(60, 2.0, 1.0, 40), mk_note(72, 8.0, 1.0, 40));
    let before: Shape = (60, 2.0, 40);
    let handles = [
        ("ノート", (beat_x(2.5), pitch_y(60)), (beat_x(3.5), pitch_y(60)), (60, 3.0, 40)),
        ("ベロシティ", (beat_x(2.0), 580.0), (beat_x(2.0), 500.0), (60, 2.0, 127)),
    ];
    // ノートの移動は離すまで曲を変えず、下段レーンの値は引いている間も曲に入る。
    // (曲の側の編集, 離した後の掴んだノート。引数は、ドラッグしたとおりの姿と、掴んでいる間の曲での姿)。最後の 1 つは
    // 消えた後に Redo などで戻る。
    type End = fn(Shape, Shape) -> Shape;
    let changes: [(&str, &[Change], End); 4] = [
        ("ほかのノートが変わる", &[|n| n[1].pitch = 70], |dragged, _| dragged),
        ("ほかのノートが消える", &[|n| n.truncate(1)], |dragged, _| dragged),
        ("掴んだノートが変わる", &[|n| (n[0].start_beat, n[0].velocity) = (5.0, 90)], |_, _| (60, 5.0, 90)),
        ("掴んだノートが消えて戻る", &[|n| n[0].id += 100, |n| n[0].id -= 100], |_, held| held),
    ];
    for (handle, from, to, dragged) in handles {
        let while_held = if handle == "ベロシティ" { dragged } else { before };
        for (name, edits, end) in changes {
            let (mut app, _a, _p) = build_app();
            setup_clip(&mut app, 1, 10, vec![grabbed.clone(), other.clone()]);
            let first = |app: &AppData| {
                let n = &clip_notes(app, 1, 10)[0];
                (n.pitch, n.start_beat, n.velocity)
            };
            let mut host = UiHost::<AppData>::no_redraw();
            drive_pointer(&mut host, &mut app, press(from.0, from.1, no_mods()));
            drive_pointer(&mut host, &mut app, hold(to.0, to.1, no_mods()));
            assert_eq!(first(&app), while_held, "{handle}: 掴んでいる間");
            for &edit in edits {
                edit_notes_of_clip(&mut app, edit);
                drive_pointer(&mut host, &mut app, hold(to.0, to.1, no_mods()));
            }
            drive_pointer(&mut host, &mut app, release(to.0, to.1, no_mods()));
            assert_eq!(first(&app), end(dragged, while_held), "{handle} / {name}");
        }
    }
}

/// 右ドラッグ削除も同じ: 押している間に曲が変わっても続き、通ったノートのうち曲の側で動いたものだけを残す。
#[test]
fn 右ドラッグ削除は途中で動いたノートを残す() {
    let (mut app, _a, _p) = build_app();
    // 通り道 (60 の行) に 1 拍と 3 拍、通らない 64 の行に 1 つ。
    setup_clip(&mut app, 1, 10, vec![mk_note(60, 1.0, 1.0, 100), mk_note(60, 3.0, 1.0, 100), mk_note(64, 3.0, 1.0, 100)]);
    let mut host = UiHost::<AppData>::no_redraw();
    let y = pitch_y(60);
    drive_pointer(&mut host, &mut app, right_press(beat_x(0.5), y));
    drive_pointer(&mut host, &mut app, right_hold(beat_x(4.5), y));
    edit_notes_of_clip(&mut app, |n| (n[1].pitch, n[2].pitch) = (72, 65));
    drive_pointer(&mut host, &mut app, right_hold(beat_x(4.5), y));
    drive_pointer(&mut host, &mut app, right_release(beat_x(4.5), y));
    let left: Vec<u8> = clip_notes(&app, 1, 10).iter().map(|n| n.pitch).collect();
    assert_eq!(left, [72, 65], "1 拍のノートだけ消える");
}

// ============================================================
// edge auto-scroll
// ============================================================

// ============================================================
// wheel: 鍵盤レーン上の縦スクロール (#34)
// ============================================================

/// #34: 鍵盤レーン (x < 56) の上でも、grid の上と同じ量だけ plain wheel で pitch 縦スクロールする。
#[test]
fn wheel_over_keyboard_scrolls_pitch() {
    for (lane, x) in [("鍵盤", 20.0), ("grid", 200.0)] {
        let (mut app, _a, _p) = build_app();
        setup_clip(&mut app, 1, 10, vec![]);
        let mut host = UiHost::<AppData>::no_redraw();
        let before = app.pianoroll_top_pitch();
        // y=200 は grid / kbd の y 範囲 [44,540] 内。sy=24 → delta = round(24/12) = 2。
        drive_pointer(&mut host, &mut app, wheel(x, 200.0, 0.0, 24.0, no_mods()));
        assert_eq!(app.pianoroll_top_pitch(), before.saturating_add(2).min(127), "{lane}");
    }
}

/// `(x, y)` で押したまま `ms` とどまる (60Hz)。
fn linger(host: &mut UiHost<AppData>, app: &mut AppData, (x, y): (f32, f32), ms: u64) {
    let from = std::time::Instant::now();
    for t in (0..=ms).step_by(16) {
        let now = Some(from + std::time::Duration::from_millis(t));
        drive(host, app, FrameInput { now, ..pointer_input(hold(x, y, no_mods())) });
    }
}

#[test]
fn edge_autoscroll_horizontal_on_note_drag() {
    let (mut app, _a, _p) = build_app();
    setup_clip(&mut app, 1, 10, vec![mk_note(60, 2.0, 1.0, 100)]);
    let mut host = UiHost::<AppData>::no_redraw();
    let y = pitch_y(60);
    // note 中央 press (Move 開始)。
    drive_pointer(&mut host, &mut app, press(216.0, y, no_mods()));
    // 右端へ移動 (press から十分離れて gate 通過) してとどまる → 前方スクロール。
    linger(&mut host, &mut app, (796.0, y), 600);
    assert!(
        app.pianoroll_scroll_beat() > 0.0,
        "右端 drag で前方 (拍増) へスクロール: got {}",
        app.pianoroll_scroll_beat()
    );
    drive_pointer(&mut host, &mut app, release(796.0, y, no_mods()));
}

/// グリッドの外 (上のルーラー / 下のベロシティ / 左の鍵盤 / 右の隣) まで引いたら、待たずに流れ続け、ノートは付いてくる。
#[test]
fn dragging_outside_the_grid_keeps_scrolling() {
    let x = beat_x(4.5);
    for (what, to) in [("下", (x, 570.0)), ("上", (x, 10.0)), ("左", (10.0, pitch_y(70))), ("右", (830.0, pitch_y(70)))] {
        let (mut app, _a, _p) = build_app();
        setup_clip(&mut app, 1, 10, vec![mk_note(70, 4.0, 1.0, 100)]);
        app.edit_song(|song| song.tracks[0].clips[0].start_beat = 8.0);
        let mut host = UiHost::<AppData>::no_redraw();
        drive_pointer(&mut host, &mut app, PointerFrame::default());
        let before = (app.pianoroll_scroll_beat(), app.pianoroll_top_pitch());
        drive_pointer(&mut host, &mut app, press(x, pitch_y(70), no_mods()));
        linger(&mut host, &mut app, to, 200);
        let (beat, top) = (app.pianoroll_scroll_beat(), app.pianoroll_top_pitch());
        let ok = match what {
            "下" => top < before.1,
            "上" => top > before.1,
            "左" => beat < before.0,
            _ => beat > before.0,
        };
        assert!(ok, "{what}: {before:?} → {:?}", (beat, top));
    }
}

/// 時間範囲のドラッグ (空き grid から) も端で自動スクロールし、 範囲は掴んだ拍から
/// スクロール後の拍まで伸びる (旧・矩形選択の state を見ていて、 範囲に置き換えた後は動いていなかった)。
#[test]
fn edge_autoscroll_on_range_drag() {
    let (mut app, _a, _p) = build_app();
    setup_clip(&mut app, 1, 10, vec![]);
    let mut host = UiHost::<AppData>::no_redraw();
    let y = pitch_y(60);
    drive_pointer(&mut host, &mut app, press(beat_x(1.0), y, no_mods()));
    linger(&mut host, &mut app, (796.0, y), 600);
    let scrolled = app.pianoroll_scroll_beat();
    assert!(scrolled > 0.0, "右端の範囲ドラッグで前方へスクロール: got {scrolled}");
    drive_pointer(&mut host, &mut app, release(796.0, y, no_mods()));
    let sel = app.cur.selection.time.clone().expect("範囲が立つ");
    assert!((sel.start_beat - 1.0).abs() < 1e-3, "掴んだ拍のまま: got {}", sel.start_beat);
    // 離した x の拍 = スクロール量 + (796 - grid.x) / 64。 スクロールしなければ 11.5625 止まり。
    let expected = f64::from(scrolled) + f64::from(796.0 - GRID_X) / 64.0;
    assert!((sel.end_beat - expected).abs() < 1e-3, "スクロール後の拍まで伸びる: got {} / want {expected}", sel.end_beat);
}

// ============================================================
// r.md #157: コード帯 (ルーラー直下) / 色分け / 鳴る音の枠
// ============================================================

/// コード帯の高さ (`view_build::CHORD_LANE_H`)。コードがあるとき grid はこの分だけ下がる。
const CHORD_LANE_H: f32 = 18.0;

fn place_chord(app: &mut AppData, start: f64, len: f64, chord: common::model::Chord, color: Option<[f32; 3]>) {
    app.edit_song(|s| {
        s.place_chord(common::model::ChordEvent { color, ..common::model::ChordEvent::new(start, len, chord) });
    });
}

/// scene の中から `text` を描いた glyph と、それより前に描かれた「glyph の位置を含む最後の不透明な塗り」
/// (= 文字の実際の背景) を返す。
fn glyph_and_backdrop(scene: &Scene, text: &str) -> (daw_ui_renderer::GlyphArea, daw_ui_renderer::Color) {
    use daw_ui_renderer::Primitive;
    let at = scene
        .primitives
        .iter()
        .position(|p| matches!(p, Primitive::Glyph(g) if &*g.text == text))
        .unwrap_or_else(|| panic!("glyph {text:?} が描かれていない"));
    let Primitive::Glyph(g) = &scene.primitives[at] else { unreachable!() };
    let fill = scene.primitives[..at]
        .iter()
        .rev()
        .find_map(|p| match p {
            Primitive::Rect(r) if r.fill.a > 0.99 && r.rect.contains(g.left + 1.0, g.top + 4.0) => Some(r.fill),
            _ => None,
        })
        .expect("glyph の下に塗りがある");
    (g.clone(), fill)
}

/// コード帯はルーラーの直下に出て、箱の名前は塗り (既定色 / 明るいユーザー色 / 暗いユーザー色) の上で
/// ダーク・ライトどちらのテーマでも読める。コードが 1 つも無ければ帯は出ない (grid は動かない)。
#[test]
fn chord_lane_shows_readable_chord_names_under_the_ruler() {
    use common::model::{Chord, ChordKind};
    for theme in ["dark", "light"] {
        for color in [None, Some([0.95, 0.92, 0.55]), Some([0.06, 0.06, 0.10])] {
            let (mut app, _a, _p) = build_app();
            app.handle_event(daw_gui::app::AppEvent::SetTheme(theme.to_string()));
            setup_clip(&mut app, 1, 10, vec![mk_note(60, 2.0, 1.0, 100)]);
            place_chord(&mut app, 0.0, 4.0, Chord::new(9, ChordKind::Minor), color);
            let mut host = UiHost::<AppData>::no_redraw();
            let scene = drive(&mut host, &mut app, FrameInput::default());
            let (g, fill) = glyph_and_backdrop(&scene, "Am");
            assert!(
                g.top >= GRID_Y && g.top < GRID_Y + CHORD_LANE_H,
                "{theme}/{color:?}: 名前はルーラー直下の帯に出る: top={}",
                g.top
            );
            // 既定色は本文の 4.5:1、ユーザー色 (中間の明度もありうる) は可変背景の標識の 3:1 (`ink_for`)。
            let need = if color.is_none() { 4.5 } else { 3.0 };
            let ratio = daw_ui_core::theme::contrast_ratio(g.color, fill);
            assert!(ratio >= need, "{theme}/{color:?}: 名前と箱のコントラスト {ratio:.2} >= {need}");
        }
    }

    // コードが無ければ帯は出ず、grid は従来位置 (y = 44) のまま: 既存のノートを掴める。
    let (mut app, _a, _p) = build_app();
    setup_clip(&mut app, 1, 10, vec![mk_note(60, 2.0, 1.0, 100)]);
    let mut host = UiHost::<AppData>::no_redraw();
    drive_pointer(&mut host, &mut app, press(216.0, pitch_y(60), no_mods()));
    drive_pointer(&mut host, &mut app, release(217.0, pitch_y(60), no_mods()));
    assert_eq!(app.selected_note_ids(), vec![note_key(1)]);

    // コードがあれば grid は帯の分だけ下がり、ノートの当たり判定も一緒に下がる。
    let (mut app, _a, _p) = build_app();
    setup_clip(&mut app, 1, 10, vec![mk_note(60, 2.0, 1.0, 100)]);
    place_chord(&mut app, 0.0, 4.0, Chord::new(0, ChordKind::Major), None);
    let mut host = UiHost::<AppData>::no_redraw();
    let y = pitch_y(60) + CHORD_LANE_H;
    drive_pointer(&mut host, &mut app, press(216.0, y, no_mods()));
    drive_pointer(&mut host, &mut app, release(217.0, y, no_mods()));
    assert_eq!(app.selected_note_ids(), vec![note_key(1)]);
}

/// コードがあるときの、`pitch` の行の上端 y (grid は帯の分だけ下がる)。
fn chord_row_top(pitch: u8) -> f32 {
    GRID_Y + CHORD_LANE_H + (84.0 - f32::from(pitch)) * 14.0
}

/// 左上が `(x, y)` (±0.5px) の矩形を描いた順に返す。
fn rects_at(scene: &Scene, x: f32, y: f32) -> Vec<daw_ui_renderer::RectCommand> {
    scene
        .primitives
        .iter()
        .filter_map(|p| match p {
            daw_ui_renderer::Primitive::Rect(r) if (r.rect.x - x).abs() < 0.5 && (r.rect.y - y).abs() < 0.5 => {
                Some(*r)
            }
            _ => None,
        })
        .collect()
}

/// 色分け: Am の箱の上で、構成音 (A) は左端の帯、どちらでもない音 (C#) は輪郭、スケール内 (B) は
/// 何も足さない。標識はノートの塗り (明るいトラック色 / 暗いトラック色) に対して 3:1 以上で読める。
/// ガイドは箱の時間範囲の構成音の行を塗り、grid の地との差が見える。「Chord」を切ると両方消える。
#[test]
fn chord_fit_marks_and_guide_rows_contrast_on_light_and_dark_clips() {
    use common::model::{Chord, ChordKind};
    let (a, b, c_sharp) = (69_u8, 71_u8, 61_u8);
    for theme in ["dark", "light"] {
        for color in [[0.95, 0.90, 0.40], [0.05, 0.05, 0.12]] {
            let (mut app, _a, _p) = build_app();
            app.handle_event(daw_gui::app::AppEvent::SetTheme(theme.to_string()));
            setup_clip(
                &mut app,
                1,
                10,
                vec![mk_note(a, 0.0, 1.0, 127), mk_note(b, 1.0, 1.0, 127), mk_note(c_sharp, 2.0, 1.0, 127)],
            );
            app.edit_song(|s| s.tracks[0].color = Some(color));
            place_chord(&mut app, 0.0, 4.0, Chord::new(9, ChordKind::Minor), None);
            let mut host = UiHost::<AppData>::no_redraw();
            let scene = drive(&mut host, &mut app, FrameInput::default());
            let tag = format!("{theme}/{color:?}");
            let note_fill = |rs: &[daw_ui_renderer::RectCommand]| {
                rs.iter().find(|r| (r.rect.w - 64.0).abs() < 0.5 && r.fill.a > 0.99).expect("ノートの塗り").fill
            };

            let at_a = rects_at(&scene, beat_x(0.0), chord_row_top(a));
            let bar = at_a.iter().find(|r| r.rect.w <= 3.0 && r.fill.a > 0.99).expect("構成音の帯");
            let ratio = daw_ui_core::theme::contrast_ratio(bar.fill, note_fill(&at_a));
            assert!(ratio >= 3.0, "{tag}: 構成音の帯とノートのコントラスト {ratio:.2}");

            let at_b = rects_at(&scene, beat_x(1.0), chord_row_top(b));
            assert!(
                !at_b.iter().any(|r| r.rect.w <= 3.0 || (r.border_width - 1.5).abs() < 0.01),
                "{tag}: スケール内の音には標識を足さない"
            );

            let at_cs = rects_at(&scene, beat_x(2.0), chord_row_top(c_sharp));
            let ring = at_cs.iter().find(|r| (r.border_width - 1.5).abs() < 0.01).expect("外れた音の輪郭");
            let ratio = daw_ui_core::theme::contrast_ratio(ring.border, note_fill(&at_cs));
            assert!(ratio >= 3.0, "{tag}: 外れた音の輪郭とノートのコントラスト {ratio:.2}");

            // ガイド: 箱 (拍 0..4) の E の行 (ノートの無い構成音の行) が塗られ、地との差が見える。
            let bg = daw_gui::widgets::piano_roll::PianoRollStyle::from_theme(&app.theme).bg;
            let guide = rects_at(&scene, GRID_X, chord_row_top(64))
                .into_iter()
                .find(|r| r.fill.a > 0.0 && r.fill.a < 0.5 && (r.rect.w - 4.0 * 64.0).abs() < 0.5)
                .expect("E の行のガイド");
            let shown = daw_ui_core::color::composite_over(guide.fill, bg);
            let ratio = daw_ui_core::theme::contrast_ratio(shown, bg);
            assert!(ratio >= 1.15, "{tag}: ガイドの行と地の差 {ratio:.3}");

            // 「Chord」を切ると標識もガイドも消える。
            app.cur.view.look.piano_roll_chord_guide = false;
            let scene = drive(&mut host, &mut app, FrameInput::default());
            assert!(!rects_at(&scene, beat_x(0.0), chord_row_top(a)).iter().any(|r| r.rect.w <= 3.0));
            assert!(!rects_at(&scene, GRID_X, chord_row_top(64)).iter().any(|r| (r.rect.w - 256.0).abs() < 0.5));
        }
    }
}

/// 鳴る音の薄い枠: 追従するトラック (最寄りのコード音) で C の和音を Am の箱の上に書くと、G が鳴る A の行に枠が出る
/// (書いた G はそのまま。r.md #159: 和音のパートは置いただけでも帯のコードへ合わせる)。枠線は grid の地に対して
/// 3:1 以上。追従しないトラックには出ない。
#[test]
fn following_track_overlays_the_sounding_note_frame() {
    use common::model::{Chord, ChordFollow, ChordKind};
    for theme in ["dark", "light"] {
        for follow in [ChordFollow::Narrow, ChordFollow::Off] {
            let (mut app, _a, _p) = build_app();
            app.handle_event(daw_gui::app::AppEvent::SetTheme(theme.to_string()));
            setup_clip(&mut app, 1, 10, vec![mk_note(67, 0.0, 1.0, 100), mk_note(60, 0.0, 1.0, 100), mk_note(64, 0.0, 1.0, 100)]);
            app.edit_song(|s| s.tracks[0].follow_chords = follow);
            place_chord(&mut app, 0.0, 4.0, Chord::new(9, ChordKind::Minor), None);
            let mut host = UiHost::<AppData>::no_redraw();
            // 「鳴る音で確定」のボタンも出るので、帯が 1 段に収まる幅で見る。
            let scene = drive_in(&mut host, &mut app, FrameInput::default(), Rect { w: 1000.0, ..WIDGET_RECT });
            let frame = rects_at(&scene, beat_x(0.0), chord_row_top(69))
                .into_iter()
                .find(|r| r.fill.a < 0.5 && r.border_width > 0.0);
            if follow.is_off() {
                assert!(frame.is_none(), "{theme}: 追従しないトラックには枠を出さない");
                continue;
            }
            let frame = frame.expect("鳴る A の行に枠");
            let bg = daw_gui::widgets::piano_roll::PianoRollStyle::from_theme(&app.theme).bg;
            let ratio =
                daw_ui_core::theme::contrast_ratio(daw_ui_core::color::composite_over(frame.border, bg), bg);
            assert!(ratio >= 3.0, "{theme}: 枠線と地のコントラスト {ratio:.2}");
            assert_eq!(clip_notes(&app, 1, 10)[0].pitch, 67, "書いた音は変わらない");
        }
    }
}

/// r.md 復旧: ツールバーの「Quantize」ボタンで、選んだノートの始まりがツールバーの分割へ寄る。
#[test]
fn quantize_button_snaps_selected_notes() {
    let (mut app, _a, _p) = build_app();
    setup_clip(&mut app, 1, 1, vec![mk_note(60, 1.3, 1.0, 100)]);
    let mut host = UiHost::no_redraw();
    let (nx, ny) = (beat_x(1.6), pitch_y(60));
    drive_pointer(&mut host, &mut app, press(nx, ny, no_mods()));
    drive_pointer(&mut host, &mut app, release(nx, ny, no_mods()));
    assert_eq!(app.selected_note_ids().len(), 1, "前提: ノートを選んだ");
    // ツールバー: pad 6 + Snap 60 + pad + 分割 90 + pad = x 168 から幅 66。
    let (bx, by) = (200.0, 12.0);
    drive_pointer(&mut host, &mut app, hold(bx, by, no_mods()));
    drive_pointer(&mut host, &mut app, press(bx, by, no_mods()));
    drive_pointer(&mut host, &mut app, release(bx, by, no_mods()));
    drive_pointer(&mut host, &mut app, hold(bx, by, no_mods()));
    let start = clip_notes(&app, 1, 1)[0].start_beat;
    assert!((start - 1.3).abs() > 1e-9, "Quantize で動く (start = {start})");
}

/// グリッドが小さすぎて表示を合わせられない間は、予約を持ったまま待つ (描き続けない)。大きさが戻れば合わせ、開くクリップが
/// 替わっていれば捨てる。
#[test]
fn 小さいグリッドでは_表示合わせを待つ間に描き続けない() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let notes = || vec![mk_note(60, 2.0, 1.0, 100)];
    let small = Rect { h: 60.0, ..WIDGET_RECT };
    let view = |app: &AppData| app.cur.view.look.piano_roll_views[&ClipKey { track_id: 1, clip_id: 10 }];
    let screen = PhysicalSize { width: WIDGET_RECT.w as u32, height: WIDGET_RECT.h as u32 };
    let redraws = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&redraws);
    let mut host = UiHost::<AppData>::new(move || {
        count.fetch_add(1, Ordering::SeqCst);
    });
    let mut frames = |app: &mut AppData, rect: Rect| {
        redraws.store(0, Ordering::SeqCst);
        for _ in 0..5 {
            host.set_palette(app.theme.core.clone());
            host.frame(app, &mut Scene::new(), screen, FrameInput::default(), |app, ui| {
                let _ = piano_roll(app, ui, rect);
            });
        }
        redraws.load(Ordering::SeqCst)
    };

    let (mut fitted, _a, _p) = build_app();
    setup_clip(&mut fitted, 1, 10, notes());
    frames(&mut fitted, WIDGET_RECT);
    let before = view(&fitted);
    fitted.handle_event(AppEvent::FitPianoRollToClip);

    let (mut app, _a, _p) = build_app();
    setup_clip(&mut app, 1, 10, notes());
    frames(&mut app, small);
    assert_eq!(frames(&mut app, small), 0, "前提: 予約が無ければ止まる");
    app.handle_event(AppEvent::FitPianoRollToClip);
    assert_eq!(frames(&mut app, small), 0, "予約を待つ間も止まる");
    assert_eq!(view(&app), before, "待つ間は合わせない");
    frames(&mut app, WIDGET_RECT);
    assert!(view(&app) == view(&fitted) && view(&app) != before, "大きさが戻れば合わせる");

    frames(&mut app, small);
    app.handle_event(AppEvent::FitPianoRollToClip);
    app.cur.peph.pending_pianoroll_fit.as_mut().expect("予約").shown.clear();
    frames(&mut app, small);
    assert!(app.cur.peph.pending_pianoroll_fit.is_none(), "開くクリップが替わったら、小さい間でも捨てる");
}

/// ステップ入力のスイッチを押すと、次に書く所に印が出る。書かない間 (切・再生中) は出ない。
#[test]
fn ステップ入力のスイッチと次に書く所の印() {
    let (mut app, _a, _p) = build_app();
    setup_clip(&mut app, 1, 10, vec![mk_note(60, 2.0, 1.0, 100)]);
    app.handle_event(AppEvent::SetClipSelection(vec![ClipKey { track_id: 1, clip_id: 10 }]));
    app.cur.recording.step_size_beats = 1.0;
    let screen = PhysicalSize { width: WIDGET_RECT.w as u32, height: WIDGET_RECT.h as u32 };
    let mut host = UiHost::<AppData>::no_redraw();
    let mut frame = |app: &mut AppData, pointer: PointerFrame| {
        let mut scene = Scene::new();
        host.set_palette(app.theme.core.clone());
        host.frame(app, &mut scene, screen, FrameInput { pointer, ..FrameInput::default() }, |app, ui| {
            let _ = piano_roll(app, ui, WIDGET_RECT);
        });
        scene
    };
    // 印の線の左端 (幅 2px の、録音の色の縦線)。
    let mark = |app: &AppData, scene: &Scene| {
        let red = app.theme.daw.record;
        scene.primitives.iter().find_map(|p| match p {
            daw_ui_renderer::Primitive::Rect(r) if r.fill == red && r.rect.w == 2.0 => Some(r.rect.x),
            _ => None,
        })
    };
    for _ in 0..3 {
        frame(&mut app, PointerFrame::default());
    }
    let scene = frame(&mut app, PointerFrame::default());
    assert_eq!(mark(&app, &scene), None, "切");
    let at = scene.primitives.iter().find_map(|p| match p {
        daw_ui_renderer::Primitive::Glyph(g) if &*g.text == "Step Input" => Some((g.left + 2.0, g.top + 2.0)),
        _ => None,
    });
    let pointer = PointerFrame { pos: Some(at.expect("スイッチ")), ..PointerFrame::default() };
    frame(&mut app, PointerFrame { primary_just_pressed: true, primary_pressed: true, ..pointer });
    frame(&mut app, PointerFrame { primary_just_released: true, ..pointer });
    assert!(app.cur.recording.step_input);
    let scene = frame(&mut app, PointerFrame::default());
    let first = mark(&app, &scene).expect("次に書く所");
    app.handle_event(AppEvent::MidiNoteOn { at_ns: 0, channel: 0, pitch: 64, velocity: 100 });
    let scene = frame(&mut app, PointerFrame::default());
    let px_per_beat = app.piano_roll_view_state().zoom_x;
    assert!((mark(&app, &scene).expect("進む") - first - px_per_beat).abs() < 0.5);
    app.cur.transport.is_playing = true;
    let scene = frame(&mut app, PointerFrame::default());
    assert_eq!(mark(&app, &scene), None, "再生中");
}

fn click_with(host: &mut UiHost<AppData>, app: &mut AppData, (beat, pitch): (f64, u8), m: Modifiers) {
    drive_pointer(host, app, press(beat_x(beat), pitch_y(pitch), m));
    drive_pointer(host, app, release(beat_x(beat), pitch_y(pitch), m));
}

/// Shift+クリックは、起点のノートと押したノートを対角にした長方形を選ぶ。間の音程のノートも入り、近い方を押すと縮む。
/// Ctrl+クリックは起点も動かす。
#[test]
fn ノートの_shift_クリックは起点からの長方形() {
    let (mut app, _a, _p) = build_app();
    let notes = [(60, 1.0), (62, 2.0), (64, 3.0), (72, 3.0), (67, 6.0)];
    setup_clip(&mut app, 1, 10, notes.map(|(pitch, start)| mk_note(pitch, start, 0.8, 100)).to_vec());
    let mut host = UiHost::<AppData>::no_redraw();
    let shift = modifiers(false, true, false);
    let mut pick = |app: &mut AppData, note: usize, m| {
        let (pitch, start) = notes[note - 1];
        click_with(&mut host, app, (start + 0.4, pitch), m);
        app.selected_note_ids().iter().map(|n| n.note).collect::<Vec<_>>()
    };
    assert_eq!(pick(&mut app, 1, no_mods()), [1]);
    assert_eq!(pick(&mut app, 5, shift), [1, 2, 3, 5], "間の音程は入り、上の 72 は入らない");
    assert_eq!(pick(&mut app, 3, shift), [1, 2, 3], "近い方を押すと縮む");
    assert_eq!(pick(&mut app, 2, shift), [1, 2]);
    assert_eq!(pick(&mut app, 3, no_mods()), [3]);
    assert_eq!(pick(&mut app, 5, modifiers(true, false, false)), [3, 5], "Ctrl は間の音程を入れない");
    assert_eq!(pick(&mut app, 4, shift), [4, 5], "起点は Ctrl で押した物");
    app.handle_event(AppEvent::SetNoteSelection(Vec::new()));
    assert_eq!(pick(&mut app, 1, shift), [1], "選択を外した後は、素のクリックと同じ");
}

/// 開いていないクリップの薄いノートを Shift+クリックしても、起点から選ぶ。
#[test]
fn 薄いノートの_shift_クリックも起点から選ぶ() {
    let left = vec![mk_note(64, 1.0, 1.0, 100), mk_note(62, 2.0, 1.0, 100)];
    let mut app = app_with_a_closed_neighbour(left, vec![mk_note(60, 1.0, 1.0, 100), mk_note(72, 1.0, 1.0, 100)]);
    let mut host = UiHost::<AppData>::no_redraw();
    click_with(&mut host, &mut app, (5.5, 60), no_mods());
    click_with(&mut host, &mut app, (1.5, 64), modifiers(false, true, false));
    let got: std::collections::BTreeSet<_> = app.selected_note_ids().iter().map(|n| (n.clip.clip_id, n.note)).collect();
    assert_eq!(got.into_iter().collect::<Vec<_>>(), [(20, 1), (21, 1), (21, 2)]);
}

// ---- ストラム / ヒューマナイズ ----

use daw_gui::handler::note_shape::NoteShapeEvent;
use daw_gui::note_shape::{NoteShape, NoteShapeKind};

/// 和音 (60 / 64 / 67、2〜3 拍) と、離れた 1 音 (72、6 拍)。全部選んである。
fn chord_app() -> (AppData, UiHost<AppData>) {
    let (mut app, _a, _p) = build_app();
    let notes = vec![mk_note(64, 2.0, 1.0, 100), mk_note(60, 2.0, 1.0, 100), mk_note(67, 2.0, 1.0, 100), mk_note(72, 6.0, 1.0, 100)];
    setup_clip(&mut app, 1, 10, notes);
    app.edit_song(|song| song.bpm = 120.0);
    app.handle_event(AppEvent::SetNoteSelection((1..=4).map(note_key).collect()));
    (app, UiHost::no_redraw())
}

/// 本番と同じく、ピアノロールの上に量を決めるパネルを重ねた 1 フレーム。
fn shape_frame(host: &mut UiHost<AppData>, app: &mut AppData, input: FrameInput) {
    host.set_palette(app.theme.core.clone());
    let screen = PhysicalSize { width: WIDGET_RECT.w as u32, height: WIDGET_RECT.h as u32 };
    host.frame(app, &mut Scene::new(), screen, input, |app, ui| {
        let _ = piano_roll(app, ui, WIDGET_RECT);
        daw_gui::view::note_shape_panel::draw(app, ui);
    });
}

/// `from` を押して `to` で離す (同じ所ならクリック)。
fn shape_drag(host: &mut UiHost<AppData>, app: &mut AppData, from: (f32, f32), to: (f32, f32)) {
    let m = no_mods();
    let mid = ((from.0 + to.0) * 0.5, (from.1 + to.1) * 0.5);
    for p in [hold(from.0, from.1, m), press(from.0, from.1, m), hold(mid.0, mid.1, m), hold(to.0, to.1, m), release(to.0, to.1, m)] {
        shape_frame(host, app, pointer_input(PointerFrame { primary_pressed: p.primary_pressed && p.pos != Some(from) || p.primary_just_pressed, ..p }));
    }
    shape_frame(host, app, pointer_input(PointerFrame { pos: Some(to), ..PointerFrame::default() }));
}

/// 鳴る `(始まり, 終わり, 強さ)` (ノートの id 順)。
fn shapes(app: &AppData) -> Vec<(f64, f64, u8)> {
    let round = |beat: f64| (beat * 1e5).round() / 1e5;
    let notes = clip_notes(app, 1, 10);
    let played = common::model::played_spans(&notes);
    let of = |(i, n): (usize, &common::model::Note)| {
        let (start, end) = played.get(i).copied().unwrap_or((n.start_beat, n.start_beat + n.duration_beats));
        (round(start), round(end), n.played_velocity())
    };
    notes.iter().enumerate().map(of).collect()
}

fn written(app: &AppData) -> Vec<(f64, f64, u8)> {
    clip_notes(app, 1, 10).iter().map(|n| (n.start_beat, n.duration_beats, n.velocity)).collect()
}

fn set_shape(app: &mut AppData, shape: NoteShape) {
    app.handle_event(AppEvent::NoteShape(NoteShapeEvent::Set(shape)));
}

const STRUM: (f32, f32) = (265.0, 12.0);
const HUMANIZE: (f32, f32) = (330.0, 12.0);

/// Strum のパネルで量を引くと、和音の音が下から順に遅れて鳴り、終わりは揃ったまま。書いた位置は動かない。離れた 1 音はそのまま。
/// 大きくずらした後に開き直しても、いまの量と向きから続けられ、0 へ戻せば元の鳴り方。開いている間は Ctrl+Z 1 回で戻る。
#[test]
fn ストラムは何度でも掛け直せる() {
    let (mut app, mut host) = chord_app();
    let (before, wrote) = (shapes(&app), written(&app));
    let depth = app.cur.song_doc.undo_depth();
    shape_drag(&mut host, &mut app, STRUM, STRUM);
    assert!(app.note_shape_panel().is_some(), "{}", app.ui_ephemeral.status_message);
    assert_eq!(app.cur.song_doc.undo_depth(), depth, "開いただけでは何も変えない");

    // 1 行目 = 量のスライダー (ボタンの真下)。右端 = 500 ms。
    let (left, right) = ((328.0, 42.0), (780.0, 42.0));
    shape_drag(&mut host, &mut app, left, right);
    assert_eq!(app.note_shape_panel().unwrap().1, NoteShape::Strum { step_ms: 500, from_top: false });
    set_shape(&mut app, NoteShape::Strum { step_ms: 200, from_top: false });
    // 200 ms = 0.4 拍。
    assert_eq!(shapes(&app), [(2.4, 3.0, 100), (2.0, 3.0, 100), (2.8, 3.0, 100), (6.0, 7.0, 100)]);
    assert_eq!((written(&app), app.selected_note_ids().len()), (wrote.clone(), 4), "書いた位置と選択はそのまま");

    // 外のクリックで閉じ、形は残る。開き直すと、いまの量から。
    shape_drag(&mut host, &mut app, (700.0, 400.0), (700.0, 400.0));
    assert!(app.note_shape_panel().is_none(), "閉じた");
    assert_eq!(app.cur.song_doc.undo_depth(), depth + 1);
    app.handle_event(AppEvent::SetNoteSelection((1..=4).map(note_key).collect()));
    shape_drag(&mut host, &mut app, STRUM, STRUM);
    assert_eq!(app.note_shape_panel().unwrap().1, NoteShape::Strum { step_ms: 200, from_top: false });
    // 2 行目の右 = 上の音から。
    shape_drag(&mut host, &mut app, (480.0, 70.0), (480.0, 70.0));
    assert_eq!(shapes(&app), [(2.4, 3.0, 100), (2.8, 3.0, 100), (2.0, 3.0, 100), (6.0, 7.0, 100)]);
    assert_eq!(app.note_shape_panel().unwrap().1, NoteShape::Strum { step_ms: 200, from_top: true });
    shape_drag(&mut host, &mut app, (460.0, 42.0), (10.0, 42.0));
    assert_eq!(shapes(&app), before, "0 へ戻した");
    app.handle_event(AppEvent::Undo);
    shape_frame(&mut host, &mut app, FrameInput::default());
    assert_eq!(app.note_shape_panel().unwrap().1, NoteShape::Strum { step_ms: 200, from_top: false }, "開いたまま 1 手戻る");
    app.handle_event(AppEvent::Undo);
    assert_eq!((shapes(&app), written(&app)), (before, wrote));
}

/// Humanize は始まりと強さを別々に散らす。いちばん大きくずれる音が決めた量。振り直すと、量はそのままで別の散り方になる。
/// 開き直しても同じ散り方のまま量だけを変えられる。
#[test]
fn ヒューマナイズは始まりと強さを散らす() {
    let (mut app, mut host) = chord_app();
    let wrote = written(&app);
    shape_drag(&mut host, &mut app, HUMANIZE, HUMANIZE);
    // ボタンの左端 296 + 余白 10 + 名前 74 + 溝の余白。1 行目 = タイミング、2 行目 = 強さ。どちらも右端まで。
    shape_drag(&mut host, &mut app, (386.0, 42.0), (790.0, 42.0));
    assert_eq!(app.note_shape_panel().unwrap().1, NoteShape::Humanize { timing_ms: 50, velocity: 0 });
    let timed = shapes(&app);
    shape_drag(&mut host, &mut app, (386.0, 70.0), (790.0, 70.0));
    assert_eq!(app.note_shape_panel().unwrap().1, NoteShape::Humanize { timing_ms: 50, velocity: 40 });
    let hit = shapes(&app);
    // 50 ms = 0.1 拍。
    let largest = |of: &dyn Fn(usize) -> f64| (0..4).map(|i| of(i).abs()).fold(0.0, f64::max);
    assert!((largest(&|i| hit[i].0 - wrote[i].0) - 0.1).abs() < 1e-4, "{hit:?}");
    assert!(hit.iter().zip(&timed).all(|(a, b)| a.0 == b.0), "強さを変えても始まりはそのまま");
    assert!(hit.iter().any(|n| n.2 == 60 || n.2 == 127), "{hit:?}");

    shape_drag(&mut host, &mut app, (700.0, 400.0), (700.0, 400.0));
    app.handle_event(AppEvent::SetNoteSelection((1..=4).map(note_key).collect()));
    shape_drag(&mut host, &mut app, HUMANIZE, HUMANIZE);
    set_shape(&mut app, NoteShape::Humanize { timing_ms: 25, velocity: 40 });
    for (now, (was, w)) in shapes(&app).iter().zip(hit.iter().zip(&wrote)) {
        assert!(((now.0 - w.0) * 2.0 - (was.0 - w.0)).abs() < 1e-4, "散り方はそのままで半分: {now:?} {was:?}");
    }
    // 3 行目 = 振り直す。
    let half = shapes(&app);
    shape_drag(&mut host, &mut app, (400.0, 98.0), (400.0, 98.0));
    assert_ne!(shapes(&app), half);
    assert_eq!(app.note_shape_panel().unwrap().1, NoteShape::Humanize { timing_ms: 25, velocity: 40 });
    set_shape(&mut app, NoteShape::Humanize { timing_ms: 0, velocity: 0 });
    assert!(clip_notes(&app, 1, 10).iter().all(|n| n.feel.is_none()), "0 なら何も残らない");
    assert_eq!(written(&app), wrote);
}

/// 和音から離れた音に残った遅れも、Strum で選べば 0 に戻せる。
#[test]
fn 和音から離れた音の遅れも_strum_で消せる() {
    let (mut app, mut host) = chord_app();
    app.edit_song(|song| {
        let notes = song.clip_contents.values_mut().find_map(|c| c.notes_mut()).unwrap();
        notes.iter_mut().find(|n| n.id == 4).unwrap().feel.strum = 0.4;
    });
    app.handle_event(AppEvent::SetNoteSelection(vec![note_key(4)]));
    shape_drag(&mut host, &mut app, STRUM, STRUM);
    assert_eq!(app.note_shape_panel().unwrap().1, NoteShape::Strum { step_ms: 200, from_top: false });
    set_shape(&mut app, NoteShape::Strum { step_ms: 0, from_top: false });
    assert!(clip_notes(&app, 1, 10).iter().all(|n| n.feel.is_none()));
}

/// 振り直しを取り消してから量を変えると、取り消した散り方ではなく、いま見えている散り方のまま変わる。
#[test]
fn 振り直しを取り消すと前の散り方に戻る() {
    let (mut app, mut host) = chord_app();
    let wrote = written(&app);
    shape_drag(&mut host, &mut app, HUMANIZE, HUMANIZE);
    set_shape(&mut app, NoteShape::Humanize { timing_ms: 20, velocity: 0 });
    app.handle_event(AppEvent::NoteShape(NoteShapeEvent::Close));
    let first = shapes(&app);
    shape_drag(&mut host, &mut app, HUMANIZE, HUMANIZE);
    app.handle_event(AppEvent::NoteShape(NoteShapeEvent::Reroll));
    assert_ne!(shapes(&app), first);
    app.handle_event(AppEvent::Undo);
    assert_eq!(shapes(&app), first);
    set_shape(&mut app, NoteShape::Humanize { timing_ms: 40, velocity: 0 });
    for (now, (was, w)) in shapes(&app).iter().zip(first.iter().zip(&wrote)) {
        assert!(((now.0 - w.0) - (was.0 - w.0) * 2.0).abs() < 1e-4, "{now:?} {was:?}");
    }
}

/// リンクした 2 つのクリップを並べて全部選んでも、ノートは 1 回ずつ数える。
#[test]
fn リンクしたクリップを両方選んでもストラムは_1_回だけ掛かる() {
    let (mut app, _host) = chord_app();
    app.edit_song(|song| {
        let mut twin = song.tracks[0].clips[0].clone();
        twin.id = 11;
        twin.start_beat = twin.length_beats;
        song.tracks[0].clips.push(twin);
    });
    let keys = [10, 11].map(|clip_id| ClipKey { track_id: 1, clip_id });
    app.handle_event(AppEvent::SetClipSelection(keys.to_vec()));
    app.handle_event(AppEvent::SetNoteSelection(keys.iter().flat_map(|&clip| (1..=4).map(move |note| NoteKey { clip, note })).collect()));
    assert_eq!(app.selected_note_ids().len(), 8);
    app.handle_event(AppEvent::NoteShape(NoteShapeEvent::Open { kind: NoteShapeKind::Strum, anchor: WIDGET_RECT }));
    set_shape(&mut app, NoteShape::Strum { step_ms: 200, from_top: false });
    assert_eq!(shapes(&app), [(2.4, 3.0, 100), (2.0, 3.0, 100), (2.8, 3.0, 100), (6.0, 7.0, 100)]);
    assert_eq!(app.note_shape_panel().unwrap().1, NoteShape::Strum { step_ms: 200, from_top: false });
}

/// 選んでいない / 和音が無いときは、開かずに理由を出す。
#[test]
fn 掛けられないときは理由を出す() {
    let (mut app, mut host) = chord_app();
    app.handle_event(AppEvent::SetNoteSelection(vec![note_key(4)]));
    shape_drag(&mut host, &mut app, STRUM, STRUM);
    assert!(app.note_shape_panel().is_none() && app.ui_ephemeral.status_message.contains("同時に始まる音"));
    app.handle_event(AppEvent::SetNoteSelection(Vec::new()));
    shape_drag(&mut host, &mut app, HUMANIZE, HUMANIZE);
    assert!(app.note_shape_panel().is_none() && app.ui_ephemeral.status_message.contains("選んでください"));
}

/// つまみを押したまま止めている間は曲を書き換えない。
#[test]
fn つまみを止めている間は曲を書かない() {
    let (mut app, mut host) = chord_app();
    shape_drag(&mut host, &mut app, HUMANIZE, HUMANIZE);
    let m = no_mods();
    for p in [hold(386.0, 42.0, m), press(386.0, 42.0, m), hold(450.0, 42.0, m), hold(501.3, 42.0, m), hold(501.3, 42.0, m)] {
        shape_frame(&mut host, &mut app, pointer_input(p));
    }
    assert!(clip_notes(&app, 1, 10).iter().any(|n| !n.feel.is_none()));
    let mark = app.cur.song_doc.content_mark().0;
    for _ in 0..3 {
        shape_frame(&mut host, &mut app, pointer_input(hold(501.3, 42.0, m)));
    }
    assert_eq!(app.cur.song_doc.content_mark().0, mark);
}

/// 遅れて鳴るノートは、書いた位置に薄く、鳴る所だけ濃く描く。早く鳴るノートは、書いた始まりの左へ濃い所が出る。
#[test]
fn ずれたノートは書いた位置と鳴る所の両方が見える() {
    let (mut app, mut host) = chord_app();
    app.handle_event(AppEvent::SetNoteSelection(Vec::new()));
    app.edit_song(|song| {
        let notes = song.clip_contents.values_mut().find_map(|c| c.notes_mut()).unwrap();
        notes.iter_mut().find(|n| n.pitch == 64).unwrap().feel.strum = 0.5;
        notes.iter_mut().find(|n| n.pitch == 67).unwrap().feel.timing = -0.25;
    });
    let scene = drive(&mut host, &mut app, FrameInput::default());
    let fills = |beat: f64, pitch: u8| -> Vec<(f32, daw_ui_renderer::Color)> {
        let y = pitch_y(pitch);
        let here = |r: &&daw_ui_renderer::RectCommand| (r.rect.x - beat_x(beat)).abs() < 0.6 && r.rect.y <= y && y < r.rect.y + r.rect.h && r.rect.h < 40.0 && r.rect.w < 200.0;
        scene.iter_rects().filter(here).map(|r| (r.rect.w, r.fill)).collect()
    };
    let beat_w = beat_x(1.0) - beat_x(0.0);
    let plain = fills(2.0, 60).into_iter().find(|f| (f.0 - beat_w).abs() < 1.0).expect("ずれていないノート").1;
    let faint = fills(2.0, 64).into_iter().find(|f| (f.0 - beat_w).abs() < 1.0).expect("書いた位置").1;
    assert_ne!(faint, plain, "鳴り始めるまでは薄い");
    assert!(fills(2.5, 64).iter().any(|f| f.1 == plain && (f.0 - beat_w * 0.5).abs() < 1.0), "鳴る所は濃い");
    assert!(fills(1.75, 67).iter().any(|f| f.1 == plain && (f.0 - beat_w * 1.25).abs() < 1.0), "早い分は左へ出る");
}

/// 空きから左へ、画面の左端の外まで引いても、範囲は曲の頭から。
#[test]
fn 左端の外まで引いた範囲は曲の頭から() {
    let (mut app, _a, _p) = build_app();
    setup_clip(&mut app, 1, 10, vec![mk_note(60, 0.0, 1.0, 100)]);
    app.cur.view.editor_snap_enabled = true;
    let mut host = UiHost::<AppData>::no_redraw();
    let (m, from, to) = (no_mods(), (beat_x(4.0), pitch_y(62)), (GRID_X - 3.0, pitch_y(58)));
    for p in [hold(from.0, from.1, m), press(from.0, from.1, m), hold(beat_x(2.0), to.1, m), hold(to.0, to.1, m), release(to.0, to.1, m)] {
        drive(&mut host, &mut app, pointer_input(p));
    }
    let sel = app.cur.selection.time.as_ref().expect("範囲");
    assert_eq!((sel.start_beat, sel.end_beat), (0.0, 4.0));
}
