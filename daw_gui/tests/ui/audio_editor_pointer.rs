//! オーディオエディタの波形の面のポインタ操作: 片の上端の帯 = 移動、両端 = 長さ、波形の上 = 範囲 (`docs/plan_range_selection.md` §3.1)。
//! 絵は `target/theme_shots/audio_editor_*.png`。

use std::sync::Arc;

use common::model::{AudioContent, AudioEvent, AudioSource, AudioSourcePath, BeatMarker, Clip, ClipContent, ClipKey, LaunchSettings, SessionClip, StretchMode};
use tokio::sync::mpsc;

use daw_gui::app::{AppData, AppEvent, track_with};
use daw_gui::audio_source_cache::AudioSourceBuffer;
use daw_gui::dispatcher::{BackgroundDispatcher, JobDispatcher, NoopJobDispatcher, RecordingDispatcher};
use daw_gui::event_audio_editor::AudioEditorEvent;
use daw_gui::event_launcher::LauncherCellKey;
use daw_gui::view::{audio_editor, automation_editor};
use daw_ui_core::{FrameInput, Modifiers, PointerFrame, UiHost};
use daw_ui_platform::{ElementState, KeyEvent, PhysicalKey, PhysicalSize};
use daw_ui_renderer::{Rect, Scene};

use crate::gpu;

const AREA: Rect = Rect { x: 0.0, y: 0.0, w: 1000.0, h: 400.0 };
const CLIP: ClipKey = ClipKey { track_id: 50, clip_id: 1 };
const SR: u32 = 48_000;
/// クリップの窓の左端 (中身の拍)。
const OFFSET: f64 = 8.0;
const ALT: Modifiers = Modifiers { alt: true, ctrl: false, shift: false, logo: false };
const CTRL: Modifiers = Modifiers { alt: false, ctrl: true, shift: false, logo: false };
const SHIFT: Modifiers = Modifiers { alt: false, ctrl: false, shift: true, logo: false };
const NONE: Modifiers = Modifiers { alt: false, ctrl: false, shift: false, logo: false };

struct Rig {
    app: AppData,
    host: UiHost<AppData>,
}

/// 窓は中身の 8〜24 拍 (曲の 16 拍から)。片は 8〜12 拍と 14〜20 拍。吸着は 1 拍。
fn rig() -> Rig {
    let (audio_tx, _a) = mpsc::unbounded_channel();
    let (plugin_tx, _p) = mpsc::unbounded_channel();
    let events: Arc<dyn BackgroundDispatcher> = RecordingDispatcher::new();
    let jobs: Arc<dyn JobDispatcher> = Arc::new(NoopJobDispatcher);
    let mut app = AppData::new(audio_tx, plugin_tx, None, None, events, jobs, None, None, SR);
    let frames = u64::from(SR) * 8;
    #[allow(clippy::cast_precision_loss)]
    let wave = (0..frames).map(|i| (i as f32 * 0.05).sin() * (1.0 - (i % 24_000) as f32 / 24_000.0)).collect();
    let lod = daw_ui_core::WaveformLod::default();
    let buffer = AudioSourceBuffer { origin: "x".into(), sample_rate: SR, channels: 1, frames, samples: vec![wave], lod };
    app.cur.media.audio_source_cache.insert(1, Arc::new(buffer));
    app.edit_song(|song| {
        song.bpm = 120.0;
        let path = AudioSourcePath::Absolute("/pointer/a.wav".into());
        song.media.audio_sources.insert(1, AudioSource { path, sample_rate: SR, channels: 1, frames, original_bpm: None, root_key: None });
        song.tracks.push(track_with(|t| t.id = CLIP.track_id));
        let event = |id, start, len| AudioEvent {
            id,
            source_id: 1,
            event_start_in_clip_beats: start,
            event_length_beats: len,
            source_end_frames: frames,
            stretch_mode: StretchMode::Stretch,
            ..AudioEvent::default()
        };
        let content = ClipContent::Audio(AudioContent { events: vec![event(1, 8.0, 4.0), event(2, 14.0, 6.0)], next_event_id: 3 });
        let content_id = song.alloc_content(content, "声".into());
        let clip = Clip { id: 1, start_beat: 16.0, length_beats: 16.0, content_id, content_offset_beats: OFFSET, ..Clip::default() };
        song.tracks.last_mut().unwrap().clips = vec![clip];
    });
    app.handle_event(AppEvent::OpenAudioEditor(CLIP));
    app.cur.view.editor_snap_choice = 1; // 1/4 = 1 拍
    let mut rig = Rig { app, host: UiHost::no_redraw().with_shortcut_map(daw_gui::view::shortcuts::daw_shortcut_map()) };
    rig.frame(PointerFrame::default());
    rig
}

/// ルーラー・帯・波形の y (波形の面は見出し・ruler の下から始まる)。
const RULER_Y: f32 = 34.0;
const STRIP_Y: f32 = 53.0;
const WAVE_Y: f32 = 200.0;

/// 中身の拍の x。
#[allow(clippy::cast_possible_truncation)]
fn x(beat: f64) -> f32 {
    let plot = automation_editor::EditorLayout::new(AREA).plot;
    plot.x + ((beat - OFFSET) / 16.0) as f32 * plot.w
}

impl Rig {
    fn frame(&mut self, pointer: PointerFrame) -> Scene {
        self.frame_with(FrameInput { pointer, ..FrameInput::default() })
    }

    fn frame_with(&mut self, input: FrameInput) -> Scene {
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: AREA.w as u32, height: AREA.h as u32 };
        if self.host.set_palette(self.app.theme.core.clone()) {
            self.host.invalidate_scene_cache();
        }
        self.host.frame(&mut self.app, &mut scene, screen, input, |app, ui| audio_editor::draw(app, ui, AREA));
        scene
    }

    fn press(&mut self, pos: (f32, f32), modifiers: Modifiers) -> Scene {
        self.frame(PointerFrame { pos: Some(pos), primary_just_pressed: true, primary_pressed: true, modifiers, ..PointerFrame::default() })
    }

    fn hold(&mut self, pos: (f32, f32), modifiers: Modifiers) -> Scene {
        self.frame(PointerFrame { pos: Some(pos), primary_pressed: true, modifiers, ..PointerFrame::default() })
    }

    /// 押したまま Esc。
    fn hold_esc(&mut self, pos: (f32, f32)) {
        let pointer = PointerFrame { pos: Some(pos), primary_pressed: true, ..PointerFrame::default() };
        let esc = KeyEvent { physical_key: PhysicalKey::Escape, state: ElementState::Pressed, repeat: false, text: None };
        self.frame_with(FrameInput { pointer, keyboard: vec![esc], ..FrameInput::default() });
    }

    fn up(&mut self, pos: (f32, f32)) {
        self.frame(PointerFrame { pos: Some(pos), primary_just_released: true, ..PointerFrame::default() });
        self.frame(PointerFrame::default());
    }

    /// `pressed` を押して始め、`held` を押したまま離す (離すフレームの修飾は、もう外れている)。
    fn drag(&mut self, from: (f32, f32), to: (f32, f32), pressed: Modifiers, held: Modifiers) {
        self.press(from, pressed);
        self.hold(to, held);
        self.up(to);
    }

    fn click(&mut self, pos: (f32, f32), modifiers: Modifiers) {
        self.drag(pos, pos, modifiers, modifiers);
    }

    fn right_click(&mut self, pos: (f32, f32)) -> Scene {
        self.frame(PointerFrame { pos: Some(pos), secondary_just_pressed: true, secondary_pressed: true, ..PointerFrame::default() });
        self.frame(PointerFrame { pos: Some(pos), secondary_just_released: true, ..PointerFrame::default() });
        self.frame(PointerFrame { pos: Some(pos), ..PointerFrame::default() })
    }

    fn events(&self) -> Vec<AudioEvent> {
        let song = self.app.cur.song_doc.song();
        song.content_by_key(CLIP).and_then(ClipContent::audio_events).unwrap().to_vec()
    }

    /// 片の (頭, 長さ)。
    fn spans(&self) -> Vec<(f64, f64)> {
        self.events().iter().map(|e| (e.event_start_in_clip_beats, e.event_length_beats)).collect()
    }

    fn range(&self) -> Option<(f64, f64)> {
        self.app.audio_range().map(|(_, span)| span)
    }
}

const BEFORE: [(f64, f64); 2] = [(8.0, 4.0), (14.0, 6.0)];

#[test]
fn 帯を引くと動き_波形を引くと範囲になる() {
    let mut rig = rig();
    // 波形の上: 左端は押したマスの左の線、右端は最寄りの線に寄る。クリップの端は越えない。片の隙間からも始められる。
    rig.drag((x(9.1), WAVE_Y), (x(10.9), WAVE_Y), NONE, NONE);
    assert_eq!((rig.range(), rig.spans()), (Some((9.0, 11.0)), BEFORE.to_vec()));
    rig.drag((x(12.9), WAVE_Y), (x(24.0) + 40.0, WAVE_Y), NONE, NONE);
    assert_eq!(rig.range(), Some((12.0, 24.0)));

    // Alt の間は寄らない (離すフレームで先に外れていても)。
    rig.drag((x(9.1), WAVE_Y), (x(10.4), WAVE_Y), NONE, ALT);
    let (a, b) = rig.range().unwrap();
    assert!((a - 9.1).abs() < 0.01 && (b - 10.4).abs() < 0.01, "{a} {b}");

    // 帯: 範囲に掛かっていない片は、その片が動く。
    rig.drag((x(16.0), STRIP_Y), (x(17.1), STRIP_Y), NONE, NONE);
    assert_eq!((rig.spans(), rig.range()), (vec![(8.0, 4.0), (15.0, 6.0)], Some((15.0, 21.0))));
    // 範囲に掛かっていれば、範囲の中だけが動く。
    rig.drag((x(17.0), WAVE_Y), (x(19.0), WAVE_Y), NONE, NONE);
    rig.drag((x(18.0), STRIP_Y), (x(22.0), STRIP_Y), NONE, NONE);
    assert_eq!((rig.spans(), rig.range()), (vec![(8.0, 4.0), (15.0, 2.0), (19.0, 2.0), (21.0, 2.0)], Some((21.0, 23.0))));
}

/// 窓の左端 (中身の 8 拍) が曲の 16 拍。
#[test]
fn ルーラーの_seek_とループ範囲はグリッドに寄り_alt_で切れる() {
    const SHIFT_ALT: Modifiers = Modifiers { alt: true, ..SHIFT };
    let mut rig = rig();
    let playhead = |rig: &Rig| rig.app.cur.transport.playhead_beat.unwrap();

    rig.click((x(10.3), RULER_Y), NONE);
    assert_eq!(playhead(&rig), 18.0);
    rig.drag((x(10.3), RULER_Y), (x(13.6), RULER_Y), NONE, NONE);
    assert_eq!(playhead(&rig), 22.0);
    rig.click((x(10.3), RULER_Y), ALT);
    assert!((playhead(&rig) - 18.3).abs() < 0.01, "{}", playhead(&rig));

    // 押したまま止めている間は、進んだ再生位置を引き戻さない。
    rig.press((x(10.3), RULER_Y), NONE);
    rig.app.cur.transport.playhead_beat = Some(18.5);
    rig.hold((x(10.4), RULER_Y), NONE);
    assert_eq!(playhead(&rig), 18.5);
    rig.up((x(10.4), RULER_Y));

    rig.drag((x(9.2), RULER_Y), (x(12.7), RULER_Y), SHIFT, SHIFT);
    assert_eq!(rig.app.cur.transport.loop_region.range(), Some((17.0, 21.0)));
    rig.drag((x(14.2), RULER_Y), (x(16.7), RULER_Y), SHIFT_ALT, SHIFT_ALT);
    let (start, end) = rig.app.cur.transport.loop_region.range().unwrap();
    assert!((start - 22.2).abs() < 0.01 && (end - 24.7).abs() < 0.01, "{start} {end}");

    // Esc で、押す前の再生位置に戻る。離しても置き直さない。
    rig.app.cur.transport.playhead_beat = Some(20.0);
    rig.press((x(9.0), RULER_Y), NONE);
    rig.hold((x(10.0), RULER_Y), NONE);
    assert_eq!(playhead(&rig), 18.0);
    rig.hold_esc((x(10.0), RULER_Y));
    rig.hold((x(11.0), RULER_Y), NONE);
    rig.up((x(11.0), RULER_Y));
    assert_eq!(playhead(&rig), 20.0);

    // 浮かぶ窓の上では位置が届かない。押した所へは戻さない。
    rig.press((x(9.0), RULER_Y), NONE);
    rig.hold((x(12.0), RULER_Y), NONE);
    rig.frame(PointerFrame { primary_pressed: true, ..PointerFrame::default() });
    assert_eq!(playhead(&rig), 20.0);
    rig.up((x(12.0), RULER_Y));

    // 帯の端を掴めば、その端だけが動く。
    rig.app.handle_event(AppEvent::SetLoopRange { start: 18.0, end: 22.0 });
    rig.drag((x(14.0), RULER_Y), (x(16.2), RULER_Y), SHIFT, SHIFT);
    assert_eq!(rig.app.cur.transport.loop_region.range(), Some((18.0, 24.0)));

    // 押すのと離すのが同じフレームに届く Shift+クリックも、遅いクリックと同じく範囲を消す。
    let pos = Some((x(20.0), RULER_Y));
    rig.frame(PointerFrame { pos, primary_just_pressed: true, primary_just_released: true, modifiers: SHIFT, ..PointerFrame::default() });
    assert_eq!(rig.app.cur.transport.loop_region.range(), None);
}

/// セルのルーラーは、曲の再生位置とループ範囲ではなく、セルのホームを置く。置くのは離したときで、`Esc` なら置かない。
#[test]
fn セルのルーラーはセルのホームを置く() {
    let mut rig = rig();
    rig.app.edit_song(|song| {
        let scene_id = song.ensure_scene_at(0);
        let track = song.tracks.last_mut().unwrap();
        let clip = Clip { start_beat: 0.0, ..track.clips.pop().unwrap() };
        track.session_clips = vec![SessionClip { scene_id, clip, launch: LaunchSettings::default() }];
    });
    rig.frame(PointerFrame::default());
    let home = |rig: &Rig| rig.app.cell_home_phase(LauncherCellKey::Track(CLIP));
    let before = (rig.app.cur.transport.playhead_beat, rig.app.cur.transport.loop_region);

    rig.click((x(10.3), RULER_Y), NONE);
    assert_eq!(home(&rig), Some(2.0));
    rig.press((x(10.3), RULER_Y), NONE);
    rig.hold((x(13.6), RULER_Y), NONE);
    assert_eq!(home(&rig), Some(2.0), "離すまで置かない");
    rig.up((x(13.6), RULER_Y));
    assert_eq!(home(&rig), Some(6.0));
    rig.click((x(10.3), RULER_Y), ALT);
    assert!(home(&rig).is_some_and(|b| (b - 2.3).abs() < 0.02), "{:?}", home(&rig));
    rig.click((x(23.9), RULER_Y), NONE);
    assert_eq!(home(&rig), Some(15.0), "ループの終わりには置かない");
    rig.drag((x(20.0), RULER_Y), (AREA.w + 50.0, RULER_Y), ALT, ALT);
    assert!(home(&rig).is_some_and(|b| b > 15.9), "右の端まで引くと頭へ飛んだ: {:?}", home(&rig));
    rig.click((x(23.0), RULER_Y), NONE);

    rig.press((x(10.3), RULER_Y), NONE);
    rig.hold_esc((x(12.0), RULER_Y));
    rig.up((x(12.0), RULER_Y));
    rig.drag((x(10.3), RULER_Y), (x(13.6), RULER_Y), SHIFT, SHIFT);
    assert_eq!(home(&rig), Some(15.0));
    assert_eq!((rig.app.cur.transport.playhead_beat, rig.app.cur.transport.loop_region), before);
}

#[test]
fn 帯の_ctrl_ドラッグは写しを置き_alt_なら帯からも範囲になる() {
    let mut rig = rig();
    rig.drag((x(9.0), STRIP_Y), (x(21.0), STRIP_Y), CTRL, CTRL);
    assert_eq!(rig.spans(), [(8.0, 4.0), (14.0, 6.0), (20.0, 4.0)]);
    rig.drag((x(9.0), STRIP_Y), (x(11.0), STRIP_Y), ALT, NONE);
    assert_eq!((rig.spans().len(), rig.range()), (3, Some((9.0, 11.0))));
}

#[test]
fn 端を引くと長さが変わり_グリッドに寄る() {
    let mut rig = rig();
    rig.drag((x(12.0) - 2.0, WAVE_Y), (x(10.9), WAVE_Y), NONE, NONE);
    rig.drag((x(14.0) + 2.0, STRIP_Y), (x(15.1), STRIP_Y), NONE, NONE);
    let near = |a: (f64, f64), b: (f64, f64)| (a.0 - b.0).abs() < 1e-3 && (a.1 - b.1).abs() < 1e-3;
    let got = rig.spans();
    assert!(near(got[0], (8.0, 3.0)) && near(got[1], (15.0, 5.0)), "{got:?}");
}

#[test]
fn クリックは片を選び_空いた所で外れる() {
    let mut rig = rig();
    for y in [WAVE_Y, STRIP_Y] {
        rig.click((x(9.0), y), NONE);
        assert_eq!(rig.range(), Some((8.0, 12.0)));
        rig.click((x(16.0), y), CTRL);
        assert_eq!(rig.range(), Some((8.0, 20.0)), "外接まで");
        rig.click((x(16.0), y), NONE);
        assert_eq!(rig.range(), Some((14.0, 20.0)), "範囲の中の片も、クリックならその片だけ");
        rig.click((x(13.0), y), NONE);
        assert_eq!(rig.range(), None);
    }
    // Ctrl は、いまの範囲 (片の途中でも、音の無い所でも) をそのまま広げる。
    for (from, to) in [(9.0, 11.0), (12.0, 14.0)] {
        rig.drag((x(from), WAVE_Y), (x(to), WAVE_Y), NONE, NONE);
        rig.click((x(16.0), WAVE_Y), CTRL);
        assert_eq!(rig.range(), Some((from, 20.0)));
    }
    assert_eq!(rig.spans(), BEFORE);
}

/// warp marker は、Alt+クリックで足し、上の Alt+クリックで消し、引くと動く。Alt を押して引いたら範囲で、marker は触らない。
#[test]
fn alt_クリックの_warp_marker() {
    let mut rig = rig();
    let markers = |rig: &Rig| rig.events()[0].beat_markers.iter().map(|m| m.locked_beat).collect::<Vec<_>>();
    let close = |got: &[f64], want: &[f64]| got.len() == want.len() && got.iter().zip(want).all(|(a, b)| (a - b).abs() < 0.01);
    rig.click((x(9.0), WAVE_Y), ALT);
    assert!(close(&markers(&rig), &[0.0, 1.0, 4.0]), "両端も留める: {:?}", markers(&rig));
    let source = rig.events()[0].beat_markers[1].source_frame;
    assert!(source.abs_diff(u64::from(SR) * 2) < 500, "4 拍で 8 秒の素材の 1 拍目: {source}");
    rig.drag((x(9.0), WAVE_Y), (x(10.5), WAVE_Y), NONE, NONE);
    assert!(close(&markers(&rig), &[0.0, 2.5, 4.0]), "{:?}", markers(&rig));
    assert_eq!(rig.events()[0].beat_markers[1].source_frame, source);
    rig.drag((x(10.5), WAVE_Y), (x(11.5), WAVE_Y), ALT, NONE);
    assert_eq!((markers(&rig).len(), rig.range()), (3, Some((10.0, 12.0))));
    rig.click((x(10.5), WAVE_Y), ALT);
    assert!(close(&markers(&rig), &[0.0, 4.0]));
}

/// 描いた波形の線。
fn wave_shape(scene: &Scene) -> Vec<([f32; 2], [f32; 2])> {
    let shape: Vec<_> = scene.iter_lines().filter(|l| l.segments.len() > 50).flat_map(|l| l.segments.iter().map(|s| (s.a, s.b))).collect();
    assert!(!shape.is_empty(), "前提: 波形が描かれている");
    shape
}

/// ダブルクリックでも足す・消す。Raw の音は Stretch になり、1 つ引くだけで効く。引いている間の絵は、離した後と同じ。
#[test]
fn ダブルクリックの_warp_marker_は_raw_にも効く() {
    let mut rig = rig();
    rig.app.edit_song(|song| {
        let content = song.clip_by_key(CLIP).unwrap().content_id;
        song.clip_contents.get_mut(&content).unwrap().audio_events_mut().unwrap()[0].stretch_mode = StretchMode::Raw;
    });
    let double = |rig: &mut Rig, at: f64| {
        rig.click((x(at), WAVE_Y), NONE);
        rig.click((x(at), WAVE_Y), NONE);
    };
    double(&mut rig, 10.0);
    let placed = rig.events()[0].clone();
    assert_eq!((placed.stretch_mode, placed.beat_markers.len()), (StretchMode::Stretch, 3));
    // Raw の 2 拍目 (120 BPM) = 1 秒。
    assert!(placed.beat_markers[1].source_frame.abs_diff(u64::from(SR)) < 500, "{:?}", placed.beat_markers);
    rig.press((x(10.0), WAVE_Y), NONE);
    let held = wave_shape(&rig.hold((x(11.0), WAVE_Y), NONE));
    rig.up((x(11.0), WAVE_Y));
    assert!((rig.events()[0].beat_markers[1].locked_beat - 3.0).abs() < 0.01);
    assert_eq!(held, wave_shape(&rig.frame(PointerFrame::default())), "予告");
    std::thread::sleep(daw_ui_core::DOUBLE_CLICK_INTERVAL);
    double(&mut rig, 11.0);
    assert_eq!(rig.events()[0].beat_markers.len(), 2);
}

/// `Shift` で端を引くと、反対の端を留めて伸縮する (`Alt` で吸着を外す)。範囲を選んでいれば、範囲の端を引いて中だけを。
#[test]
fn shift_で端を引くと伸縮する() {
    let mut rig = rig();
    let head_and_rate = |e: &AudioEvent| (e.take_head_beats, e.take_length_beats());
    // 右端 / 左端。素材の範囲はそのまま、長さだけが変わる。離す前の修飾が効く。
    rig.drag((x(12.0) - 2.0, WAVE_Y), (x(13.1), WAVE_Y), NONE, SHIFT);
    assert_eq!((rig.spans()[0], rig.range()), ((8.0, 5.0), Some((8.0, 13.0))));
    assert_eq!(head_and_rate(&rig.events()[0]), (0.0, 5.0));
    rig.drag((x(14.0) + 2.0, WAVE_Y), (x(17.1), WAVE_Y), SHIFT, SHIFT);
    assert_eq!((rig.spans()[1], rig.range()), ((17.0, 3.0), Some((17.0, 20.0))));
    let free = Modifiers { alt: true, ..SHIFT };
    rig.drag((x(20.0) - 2.0, WAVE_Y), (x(20.5) - 2.0, WAVE_Y), free, free);
    assert!((rig.spans()[1].1 - 3.5).abs() < 0.01, "{:?}", rig.spans());
    for _ in 0..3 {
        rig.app.handle_event(AppEvent::Undo);
    }
    assert_eq!(rig.spans(), BEFORE);
    // 範囲の端 (片の途中)。続きは上書きする。
    rig.drag((x(15.0), WAVE_Y), (x(17.0), WAVE_Y), NONE, NONE);
    rig.press((x(17.0), WAVE_Y), SHIFT);
    let held = wave_shape(&rig.hold((x(18.0), WAVE_Y), SHIFT));
    rig.up((x(18.0), WAVE_Y));
    assert_eq!(rig.spans()[1..], [(14.0, 1.0), (15.0, 3.0), (18.0, 2.0)]);
    assert_eq!(rig.range(), Some((15.0, 18.0)));
    assert_eq!(held, wave_shape(&rig.frame(PointerFrame::default())), "予告");
    // 引かなければ、クリックのまま。
    rig.click((x(18.0), WAVE_Y), SHIFT);
    assert_eq!(rig.spans()[1..], [(14.0, 1.0), (15.0, 3.0), (18.0, 2.0)]);
}

/// メニューは、範囲の上なら範囲に、外ならその片に効く。項目を押したクリックは、下の波形に届かない。
#[test]
fn 右クリックの逆再生は範囲に効く() {
    let mut rig = rig();
    rig.drag((x(9.0), WAVE_Y), (x(11.0), WAVE_Y), NONE, NONE);
    let pick = |rig: &mut Rig, at: f64, label: &str| {
        let scene = rig.right_click((x(at), WAVE_Y));
        let item = scene.iter_popup_glyphs().find(|g| g.text.as_ref() == label).unwrap_or_else(|| panic!("{label}"));
        let pos = (item.left + 4.0, item.top + 6.0);
        rig.click(pos, NONE);
    };
    let reversed = |rig: &Rig| rig.events().iter().map(|e| (e.event_start_in_clip_beats, e.reversed)).collect::<Vec<_>>();
    pick(&mut rig, 10.0, "逆再生");
    assert_eq!(reversed(&rig), [(8.0, false), (9.0, true), (11.0, false), (14.0, false)]);
    assert_eq!(rig.range(), Some((9.0, 11.0)), "項目のクリックで範囲は変わらない");
    pick(&mut rig, 10.0, "逆再生を戻す");
    assert!(rig.events().iter().all(|e| !e.reversed));
    pick(&mut rig, 16.0, "削除");
    assert_eq!(rig.spans(), [(8.0, 1.0), (9.0, 2.0), (11.0, 1.0)]);
}

/// 分割の片は同じ marker を全部持っている。引くのも消すのも、ポインタの下の片の物。
#[test]
fn 分割した片の_marker_は下の片の物() {
    let mut rig = rig();
    rig.click((x(9.0), WAVE_Y), ALT);
    rig.drag((x(10.0), WAVE_Y), (x(11.0), WAVE_Y), NONE, NONE);
    rig.app.handle_event(AppEvent::SetClipGainDb { target: CLIP, gain_db: -6.0 });
    let markers = |rig: &Rig| rig.events().iter().take(3).map(|e| e.beat_markers.get(1).map(|m| m.locked_beat)).collect::<Vec<_>>();
    assert!(markers(&rig).iter().all(|m| m.is_some_and(|m| (m - 1.0).abs() < 0.01)), "前提");
    rig.drag((x(9.0), WAVE_Y), (x(9.5), WAVE_Y), NONE, NONE);
    let got = markers(&rig);
    assert!((got[0].unwrap() - 1.5).abs() < 0.01 && got[1..] == [Some(1.0); 2], "{got:?}");
}

/// 押すのと離すのが同じフレームに届く速いクリックも効く。
#[test]
fn 速いクリックも効く() {
    let mut rig = rig();
    let tap = |rig: &mut Rig, at: f64, modifiers| {
        let pos = Some((x(at), WAVE_Y));
        rig.frame(PointerFrame { pos, primary_just_pressed: true, primary_just_released: true, modifiers, ..PointerFrame::default() });
        rig.frame(PointerFrame::default());
    };
    tap(&mut rig, 9.0, NONE);
    assert_eq!(rig.range(), Some((8.0, 12.0)));
    tap(&mut rig, 13.0, NONE);
    assert_eq!(rig.range(), None);
    tap(&mut rig, 9.0, ALT);
    assert_eq!(rig.events()[0].beat_markers.len(), 3);
}

/// 引いている途中の Esc で取りやめる。
#[test]
fn esc_で取りやめる() {
    let mut rig = rig();
    for y in [STRIP_Y, WAVE_Y] {
        rig.click((x(9.0), WAVE_Y), NONE);
        rig.press((x(10.0), y), NONE);
        rig.hold((x(15.0), y), NONE);
        rig.hold_esc((x(15.0), y));
        rig.up((x(15.0), y));
        assert_eq!((rig.spans(), rig.range()), (BEFORE.to_vec(), Some((8.0, 12.0))));
    }
}

/// 音の無い範囲の上で D を押しても、アレンジのクリップの複製にはならない。音のある範囲なら、その音の複製。
#[test]
fn 画面全体でも_d_は範囲の音の複製() {
    for (range, spans) in [((12.0, 14.0), BEFORE.to_vec()), ((8.0, 10.0), vec![(8.0, 2.0), (10.0, 2.0), (14.0, 6.0)])] {
        let mut rig = rig();
        rig.app.handle_event(AppEvent::AudioEditor(AudioEditorEvent::SelectRange { start: range.0, end: range.1 }));
        let screen = PhysicalSize { width: 1400, height: 1000 };
        let frame = |rig: &mut Rig, pos: Option<(f32, f32)>, keyboard: Vec<KeyEvent>| {
            let mut scene = Scene::new();
            let input = FrameInput { pointer: PointerFrame { pos, ..PointerFrame::default() }, keyboard, ..FrameInput::default() };
            rig.host.frame(&mut rig.app, &mut scene, screen, input, |app, ui| daw_gui::view::root::build_root(app, ui, screen));
            scene
        };
        frame(&mut rig, None, Vec::new());
        let scene = frame(&mut rig, None, Vec::new());
        let title = scene.iter_glyphs().find(|g| g.text.starts_with("声  (")).expect("エディタの見出し");
        let over = Some((title.left + 60.0, title.top + 100.0));
        frame(&mut rig, over, Vec::new());
        frame(&mut rig, over, Vec::new());
        let key = KeyEvent { physical_key: PhysicalKey::Char('D'), state: ElementState::Pressed, repeat: false, text: None };
        frame(&mut rig, over, vec![key]);
        assert_eq!(rig.spans(), spans);
        let clips = rig.app.cur.song_doc.song().track_by_id(CLIP.track_id).unwrap().clips.len();
        assert_eq!(clips, 1, "クリップは増えない");
    }
}

/// 絵: 帯・範囲・選んだ片・marker・動かしている予告が、明暗どちらのテーマでも見える。
#[test]
fn 帯と範囲は両テーマで見える() {
    let Some(mut renderer) = gpu::open(AREA.w as u32, AREA.h as u32) else { return };
    for theme in ["dark", "light"] {
        let mut rig = rig();
        rig.app.handle_event(AppEvent::SetTheme(theme.to_string()));
        rig.app.edit_song(|song| {
            let content = song.clip_contents.values_mut().find_map(ClipContent::audio_events_mut).unwrap();
            content[1].beat_markers = vec![BeatMarker { source_frame: 96_000, locked_beat: 2.0 }];
        });
        rig.app.handle_event(AppEvent::AudioEditor(AudioEditorEvent::SelectRange { start: 11.0, end: 21.0 }));
        let mut shot = |scene: &Scene, name: &str| {
            let rgba = renderer.render_to_rgba(scene).unwrap();
            let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/theme_shots");
            if std::fs::create_dir_all(&dir).is_ok() {
                let path = dir.join(format!("audio_editor_{name}_{theme}.png"));
                let _ = image::save_buffer(path, &rgba, AREA.w as u32, AREA.h as u32, image::ColorType::Rgba8);
            }
            rgba
        };
        let rgba = shot(&rig.frame(PointerFrame::default()), "range");
        let px = |px: f32, y: f32| {
            let i = ((y as u32 * AREA.w as u32 + px as u32) * 4) as usize;
            [rgba[i], rgba[i + 1], rgba[i + 2]]
        };
        let apart = |a: [u8; 3], b: [u8; 3]| (0..3).map(|i| a[i].abs_diff(b[i])).max().unwrap();
        let (strip, picked, empty) = (px(x(9.3), STRIP_Y), px(x(16.3), STRIP_Y), px(x(22.3), STRIP_Y));
        assert!(apart(strip, empty) > 30 && apart(picked, empty) > 30 && apart(strip, picked) > 30, "{theme}: {strip:?} {picked:?} {empty:?}");
        assert!(apart(px(x(13.3), WAVE_Y), px(x(22.3), WAVE_Y)) > 8, "{theme}: 範囲の帯");

        rig.press((x(16.0), STRIP_Y), NONE);
        rig.hold((x(18.0), STRIP_Y), NONE);
        let scene = rig.hold((x(18.0), STRIP_Y), NONE);
        shot(&scene, "moving");
        rig.up((x(16.0), STRIP_Y));
        rig.press((x(21.0), WAVE_Y), SHIFT);
        let scene = rig.hold((x(23.0), WAVE_Y), SHIFT);
        shot(&scene, "stretching");
    }
}
