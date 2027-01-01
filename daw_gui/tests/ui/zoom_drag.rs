//! ホイールボタンのドラッグで、囲んだ範囲を画面いっぱいにする (アレンジ / ピアノロール / Audio・Automation Editor)。

use std::sync::Arc;

use common::model::{
    AudioContent, AudioEvent, AutomationClip, AutomationClipKey, AutomationContent, AutomationLane, AutomationLaneKey, AutomationTarget,
    Clip,
    ClipContent, ClipKey, MidiContent, TrackBuiltinParam,
};
use tokio::sync::mpsc;

use daw_gui::app::{AppData, AppEvent, track_with};
use daw_gui::dispatcher::{BackgroundDispatcher, JobDispatcher, NoopJobDispatcher, RecordingDispatcher};
use daw_gui::view::{audio_editor, automation_editor};
use daw_gui::widgets::arrangement::{ArrangementResponse, ArrangementRowKey, arrangement};
use daw_gui::widgets::piano_roll::piano_roll;
use daw_ui_core::{FrameInput, PointerFrame, Ui, UiHost};
use daw_ui_platform::{ElementState, KeyEvent, PhysicalKey, PhysicalSize};
use daw_ui_renderer::{Rect, Scene};

const AREA: Rect = Rect { x: 0.0, y: 0.0, w: 1200.0, h: 700.0 };
/// クリップの窓の左端 (中身の拍)。0 でないので、中身の拍と窓の中の拍を取り違えると当たらない。
const OFFSET: f64 = 8.0;

type Draw<'a> = &'a dyn Fn(&AppData, &mut Ui<'_, AppData>);

/// トラック 3 本。1 本目に MIDI (id 1) とオーディオ (id 2、窓は中身の 8〜24 拍) のクリップと、点の無いレーン 1 本。
fn build() -> AppData {
    let (audio_tx, _a) = mpsc::unbounded_channel();
    let (plugin_tx, _p) = mpsc::unbounded_channel();
    let events: Arc<dyn BackgroundDispatcher> = RecordingDispatcher::new();
    let jobs: Arc<dyn JobDispatcher> = Arc::new(NoopJobDispatcher);
    let mut app = AppData::new(audio_tx, plugin_tx, None, None, events, jobs, None, None, 48_000);
    app.edit_song(|song| {
        for id in [50, 51] {
            song.tracks.push(track_with(|t| t.id = id));
        }
        let midi = song.alloc_content(ClipContent::Midi(MidiContent::default()), "midi".into());
        let event = AudioEvent { event_length_beats: 32.0, ..AudioEvent::default() };
        let audio = ClipContent::Audio(AudioContent { events: vec![event], ..AudioContent::default() });
        let audio = song.alloc_content(audio, "audio".into());
        let auto = song.alloc_content(ClipContent::Automation(AutomationContent::default()), "auto".into());
        let t = &mut song.tracks[0];
        t.clips = vec![
            Clip { id: 1, length_beats: 16.0, content_id: midi, ..Clip::default() },
            Clip { id: 2, start_beat: 16.0, length_beats: 16.0, content_id: audio, content_offset_beats: OFFSET, ..Clip::default() },
        ];
        t.automation_lanes.push(AutomationLane {
            id: 1,
            clips: vec![AutomationClip { id: 1, length_beats: 16.0, content_id: auto, ..AutomationClip::default() }],
            next_clip_id: 2,
            ..AutomationLane::new(AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume), 0.0)
        });
    });
    app
}

struct Rig {
    app: AppData,
    host: UiHost<AppData>,
}

impl Rig {
    fn new(app: AppData) -> Self {
        Self { app, host: UiHost::no_redraw() }
    }

    fn frame(&mut self, draw: Draw<'_>, pointer: PointerFrame, keyboard: Vec<KeyEvent>) -> Scene {
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: AREA.w as u32, height: AREA.h as u32 };
        self.host.frame(&mut self.app, &mut scene, screen, FrameInput { pointer, keyboard, ..FrameInput::default() }, draw);
        scene
    }

    /// ホイールボタンで `from` から `to` へ引いて離す。`esc` なら、離す前に Esc を押す。
    fn drag(&mut self, draw: Draw<'_>, from: (f32, f32), to: (f32, f32), esc: bool) {
        let held = |pos| PointerFrame { pos: Some(pos), middle_pressed: true, ..PointerFrame::default() };
        self.frame(draw, PointerFrame { middle_just_pressed: true, ..held(from) }, Vec::new());
        let key = KeyEvent { state: ElementState::Pressed, text: None, physical_key: PhysicalKey::Escape, repeat: false };
        self.frame(draw, held(to), if esc { vec![key] } else { Vec::new() });
        let up = PointerFrame { pos: Some(to), middle_just_released: true, ..PointerFrame::default() };
        self.frame(draw, up, Vec::new());
        self.frame(draw, PointerFrame::default(), Vec::new());
    }

    fn layout(&mut self) -> ArrangementResponse {
        let out = std::cell::RefCell::new(None);
        for _ in 0..2 {
            self.frame(&|app, ui| *out.borrow_mut() = Some(arrangement(app, ui, AREA)), PointerFrame::default(), Vec::new());
        }
        out.into_inner().unwrap()
    }

    /// アレンジの (横の左端, 横の幅, 縦の上端, 行の高さの合計)。
    fn view(&mut self) -> (f64, f64, f32, f32) {
        let rows = self.layout().rows.iter().map(|r| r.height).sum();
        (self.app.cur.view.look.arrange_scroll_beat, self.app.arrange_visible_beats(), self.app.cur.view.look.arrange_track_top, rows)
    }
}

fn near(a: f64, b: f64) -> bool {
    (a - b).abs() < 0.05
}

#[test]
fn アレンジは囲んだ拍と行が画面いっぱいになり_x_で戻る() {
    let draw: Draw<'_> = &|app, ui| {
        arrangement(app, ui, AREA);
    };
    let mut rig = Rig::new(build());
    let before = rig.view();
    let resp = rig.layout();
    let lanes = resp.lanes_rect;
    let zoom = rig.app.cur.view.look.arrange_zoom_x;
    let row_mid = |i: usize| lanes.y + resp.rows[i].content_top + resp.rows[i].height * 0.5;
    let x = |beat: f32| lanes.x + beat * zoom;

    // 1 行の中を横へ: 横だけ。クリップの上から始めても動かさない。
    rig.drag(draw, (x(4.0), row_mid(1)), (x(8.0), row_mid(1) + 5.0), false);
    let got = rig.view();
    assert!(near(got.0, 4.0) && near(got.1, 4.0), "{got:?}");
    assert_eq!((got.2, got.3), (before.2, before.3), "縦は動かさない");
    assert_eq!(rig.app.cur.song_doc.song().tracks[0].clips[0].start_beat, 0.0);
    rig.app.handle_event(AppEvent::ArrangeZoomBack);
    assert_eq!(rig.view(), before);

    // 斜めに: 囲みが触れた行 (2 本目と 3 本目のトラック) が高さいっぱいに。X の 1 回で両方戻る。
    let last = resp.rows.len() - 1;
    rig.drag(draw, (x(2.0), row_mid(last - 1)), (x(6.0), row_mid(last)), false);
    let now = rig.layout();
    let (a, b) = (now.rows[last - 1], now.rows[last]);
    let top = rig.app.cur.view.look.arrange_track_top;
    assert!((a.content_top - top).abs() < 1.0 && (b.content_top + b.height - top - lanes.h).abs() < 1.0, "{a:?} {b:?} {top}");
    let got = rig.view();
    assert!(near(got.0, 2.0) && near(got.1, 4.0), "{got:?}");
    rig.app.handle_event(AppEvent::ArrangeZoomBack);
    assert_eq!(rig.view(), before);

    // ルーラーからは、下まで引いても横だけ。
    rig.drag(draw, (x(4.0), resp.ruler_rect.y + 4.0), (x(12.0), row_mid(last)), false);
    let got = rig.view();
    assert!(near(got.0, 4.0) && near(got.1, 8.0) && got.3 == before.3, "{got:?}");
    rig.app.handle_event(AppEvent::ArrangeZoomBack);

    // 動かさない / Esc なら何も起きない。
    rig.drag(draw, (x(4.0), row_mid(1)), (x(4.0) + 2.0, row_mid(1)), false);
    rig.drag(draw, (x(4.0), row_mid(1)), (x(8.0), row_mid(last)), true);
    assert_eq!(rig.view(), before);
}

/// 続けて 2 本のレーンを広げても、次の Z で両方とも元の高さへ戻る。引いている間は、再生追従を止める合図が出る。
#[test]
fn 続けて広げたレーンは次の_z_で全部戻る() {
    let draw: Draw<'_> = &|app, ui| {
        arrangement(app, ui, AREA);
    };
    let mut app = build();
    let track = app.cur.song_doc.song().tracks[0].id;
    app.edit_song(|song| {
        let lanes = &mut song.tracks[0].automation_lanes;
        lanes.push(AutomationLane { id: 2, ..lanes[0].clone() });
    });
    app.cur.view.look.expanded_automation_tracks.insert(track);
    let mut rig = Rig::new(app);
    for lane in 1..=2 {
        let resp = rig.layout();
        let key = ArrangementRowKey::Lane(AutomationLaneKey { track, lane });
        let row = *resp.rows.iter().find(|r| r.key == key).unwrap();
        rig.app.cur.view.look.arrange_track_top = row.content_top;
        let (x, y) = (resp.lanes_rect.x + 300.0, resp.lanes_rect.y);
        rig.drag(draw, (x, y + 2.0), (x + 2.0, y + 12.0), false);
    }
    assert_eq!(rig.app.cur.view.look.automation_lane_row_overrides.len(), 2, "2 本とも広がった");
    rig.app.handle_event(AppEvent::SelectClip { target: ClipKey { track_id: track, clip_id: 1 }, additive: false });
    rig.app.handle_event(AppEvent::ZoomArrangeToSelectedClip { automation: false });
    assert!(rig.app.cur.view.look.automation_lane_row_overrides.is_empty());

    let lanes = rig.layout().lanes_rect;
    let paused = std::cell::Cell::new(false);
    let draw: Draw<'_> = &|app, ui| paused.set(arrangement(app, ui, AREA).follow_paused_by_drag);
    let at = Some((lanes.x + 50.0, lanes.y + 5.0));
    rig.frame(draw, PointerFrame { pos: at, middle_just_pressed: true, middle_pressed: true, ..PointerFrame::default() }, Vec::new());
    assert!(paused.get());
    rig.frame(draw, PointerFrame { pos: at, middle_just_released: true, ..PointerFrame::default() }, Vec::new());
    assert!(!paused.get());
}

#[test]
fn ピアノロールは囲んだ拍と鍵盤が画面いっぱいになる() {
    let draw: Draw<'_> = &|app, ui| {
        piano_roll(app, ui, AREA);
    };
    let mut app = build();
    let track_id = app.cur.song_doc.song().tracks[0].id;
    // 曲の拍とクリップの中の拍を取り違えると当たらないように、頭を 0 からずらす。
    app.edit_song(|song| song.tracks[0].clips.iter_mut().for_each(|c| c.start_beat += 16.0));
    app.handle_event(AppEvent::SelectClip { target: ClipKey { track_id, clip_id: 1 }, additive: false });
    let mut rig = Rig::new(app);
    for _ in 0..3 {
        rig.frame(draw, PointerFrame::default(), Vec::new());
    }
    rig.app.handle_event(AppEvent::SetPianoRollZoomX(64.0));
    rig.app.handle_event(AppEvent::SetPianoRollScrollX(0.0));
    rig.app.handle_event(AppEvent::SetPianoRollZoomY(14.0));
    rig.app.handle_event(AppEvent::SetPianoRollTopPitch(84));
    let (w, h) = rig.app.cur.peph.last_pianoroll_grid_size;
    let x0 = AREA.w - w;
    // グリッドの上端は、ポインタの鍵盤行の写しから逆算する。
    let y0 = (0..AREA.h as u32)
        .map(|y| y as f32 + 0.5)
        .find(|&y| {
            rig.frame(draw, PointerFrame { pos: Some((x0 + 300.0, y)), ..PointerFrame::default() }, Vec::new());
            rig.app.cur.peph.pianoroll_hover_pitch.is_some()
        })
        .unwrap()
        - 0.5;
    let at = |beat: f32, pitch: f32| (x0 + beat * 64.0, y0 + (84.0 - pitch + 0.5) * 14.0);

    rig.drag(draw, at(4.0, 80.0), at(8.0, 61.0), false);
    let (zoom_x, scroll) = (rig.app.pianoroll_zoom_x(), rig.app.pianoroll_scroll_beat());
    assert!(near(f64::from(scroll), 4.0) && near(f64::from(w / zoom_x), 4.0), "{scroll} {zoom_x}");
    let (zoom_y, top) = (rig.app.piano_roll_view_state().zoom_y, rig.app.pianoroll_top_pitch());
    assert!((h / zoom_y - 20.0).abs() < 0.1 && top == 80, "61〜80 の 20 行: {} 行 上端 {top}", h / zoom_y);
}

#[test]
fn オーディオとオートメーションの編集画面は囲んだ拍が幅いっぱいになる() {
    let mut app = build();
    let track = app.cur.song_doc.song().tracks[0].id;
    app.handle_event(AppEvent::OpenAudioEditor(ClipKey { track_id: track, clip_id: 2 }));
    let mut rig = Rig::new(app);
    let plot = automation_editor::EditorLayout::new(AREA).plot;
    let x = |beat: f32| plot.x + beat / 16.0 * plot.w;

    // 左右の余白は 2 つの編集面で同じ。窓の 4〜8 拍目 = 中身の 12〜16 拍。
    let draw: Draw<'_> = &|app, ui| audio_editor::draw(app, ui, AREA);
    rig.drag(draw, (x(4.0), 300.0), (x(8.0), 500.0), false);
    let view = rig.app.audio_editor_view_state();
    assert!(near(view.start_beat, OFFSET + 4.0) && near(view.len_beats, 4.0), "{view:?}");

    let key = AutomationClipKey { track, lane: 1, clip: 1 };
    rig.app.open_automation_editor(key);
    let draw: Draw<'_> = &|app, ui| automation_editor::draw(app, ui, AREA);
    rig.drag(draw, (x(4.0), 300.0), (x(8.0), 500.0), false);
    let view = rig.app.cur.view.look.automation_editor_views[&key];
    assert!(near(view.start_beat, 4.0) && near(view.len_beats, 4.0), "{view:?}");
}
