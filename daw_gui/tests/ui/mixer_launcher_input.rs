//! Mixer の格子の**押せる場所**を実ポインタで検証する (描画は `mixer_launcher_visual.rs`、帯の側は
//! `launcher_header_click.rs`)。押した座標から、engine へ出た命令と曲・焦点の変化までを通しで見る。

use common::model::RowPlayback;
use common::protocol::AudioCommand;
use tokio::sync::mpsc::UnboundedReceiver;

use daw_gui::app::AppData;
use daw_gui::event_launcher::LauncherRow;
use daw_gui::state::LauncherFocus;
use daw_gui::view::mixer_launcher::{BAND_H, CELL_H, DEFAULT_ROWS};
use daw_ui_core::{FrameInput, PointerFrame, UiHost};
use daw_ui_platform::{Modifiers, PhysicalSize};
use daw_ui_renderer::Scene;

use crate::mixer_launcher_visual::{H, W, build_app_with_audio, strip_tops};

struct Grid {
    app: AppData,
    audio: UnboundedReceiver<AudioCommand>,
    host: UiHost<AppData>,
    /// 1 本目のストリップの左端と、格子の上端。
    origin: (f32, f32),
    /// シーンの列の左端。
    scene_x: f32,
}

impl Grid {
    fn open() -> Self {
        let (mut app, audio) = build_app_with_audio("dark");
        app.cur.view.look.mixer_launcher_open = true;
        let mut g = Self { app, audio, host: UiHost::no_redraw(), origin: (0.0, 0.0), scene_x: 0.0 };
        let scene = g.frame(PointerFrame::default());
        let strips = strip_tops(&scene);
        #[allow(clippy::cast_precision_loss)]
        let grid_h = DEFAULT_ROWS as f32 * CELL_H;
        g.origin = (strips[0].0, strips[0].1 - BAND_H - grid_h);
        g.scene_x = strips.last().expect("シーンの列").0;
        g.sent();
        g
    }

    fn frame(&mut self, pointer: PointerFrame) -> Scene {
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: W, height: H };
        let input = FrameInput { pointer, ..FrameInput::default() };
        self.host.frame(&mut self.app, &mut scene, screen, input, |app, ui| {
            daw_gui::view::root::build_root(app, ui, screen);
        });
        scene
    }

    /// トラック `col` 列 / 上から `row` 行目のセルの、左端から `dx` の点。
    #[allow(clippy::cast_precision_loss)]
    fn at(&self, col: usize, row: usize, dx: f32) -> (f32, f32) {
        (self.origin.0 + col as f32 * 80.0 + dx, self.origin.1 + (row as f32 + 0.5) * CELL_H)
    }

    /// 常設の帯 (格子の下) の高さ。
    fn band_y(&self) -> f32 {
        #[allow(clippy::cast_precision_loss)]
        let grid_h = DEFAULT_ROWS as f32 * CELL_H;
        self.origin.1 + grid_h + BAND_H * 0.5
    }

    fn press(&mut self, pos: (f32, f32), modifiers: Modifiers) {
        self.frame(PointerFrame {
            pos: Some(pos),
            primary_just_pressed: true,
            primary_pressed: true,
            modifiers,
            ..PointerFrame::default()
        });
    }

    fn release(&mut self, pos: (f32, f32)) {
        self.frame(PointerFrame { pos: Some(pos), primary_just_released: true, ..PointerFrame::default() });
    }

    /// 前に見てから engine へ出た「止める」命令: (トラック。全行なら 0, 今すぐか)。
    fn sent(&mut self) -> Vec<(u32, bool)> {
        std::iter::from_fn(|| self.audio.try_recv().ok())
            .filter_map(|c| match c {
                AudioCommand::StopRow { track_id, immediate, .. } => Some((track_id, immediate)),
                AudioCommand::StopAllRows { immediate, .. } => Some((0, immediate)),
                _ => None,
            })
            .collect()
    }

    fn playback(&self, track: usize) -> RowPlayback {
        self.app.cur.song_doc.song().tracks[track].launcher
    }
}

const ALT: Modifiers = Modifiers { alt: true, shift: false, ctrl: false, logo: false };

/// 空セルの記号 (セルの左 20px) は、押した瞬間にその行を止める (Alt = 今すぐ)。焦点は動かさず、続けて 2 度押しても
/// セルを作らない。記号の外は位置を選ぶだけで、ダブルクリックで作る。
#[test]
fn 空セルの記号は行を止め本体は位置を選ぶ() {
    let mut g = Grid::open();
    // 16px だった頃は外れていた幅 (帯の記号の押せる幅は 20px)。
    let glyph = g.at(0, 1, 18.0);
    g.press(glyph, Modifiers::default());
    assert_eq!(g.sent(), [(1, false)], "離す前に止まる");
    assert_eq!(g.playback(0), RowPlayback::LauncherStopped);
    g.release(glyph);
    g.press(glyph, ALT);
    g.release(glyph);
    assert_eq!(g.sent(), [(1, true)], "Alt = 今すぐ");
    assert_eq!(g.app.cur.launcher.focus, None, "記号は焦点を動かさない");
    assert!(g.app.cur.song_doc.song().tracks[0].session_clips.is_empty(), "記号の 2 度押しはセルを作らない");

    let body = g.at(3, 1, 50.0);
    g.press(body, Modifiers::default());
    assert_eq!(g.app.cur.launcher.focus, Some(LauncherFocus { row: LauncherRow::Track(4), scene_index: 1 }));
    g.release(body);
    g.press(body, Modifiers::default());
    g.release(body);
    assert_eq!(g.app.cur.song_doc.song().tracks[3].session_clips.len(), 1, "本体のダブルクリックで作る");
    assert_eq!(g.sent(), [], "本体は止めない");
}

/// 常設の帯の ■ は、アレンジが鳴らしている行にも出て、押した瞬間に止める。全停止も押した瞬間。
#[test]
fn 帯の止めるボタンは押した瞬間に効く() {
    let mut g = Grid::open();
    assert_eq!(g.playback(1), RowPlayback::Arranger);
    let stop = (g.origin.0 + 80.0 + 72.0, g.band_y());
    g.press(stop, Modifiers::default());
    assert_eq!(g.sent(), [(2, false)]);
    g.release(stop);
    assert_eq!(g.sent(), [], "離しても 2 度は送らない");
    let all = (g.scene_x + 40.0, g.band_y());
    g.press(all, ALT);
    assert_eq!(g.sent(), [(0, true)]);
}

/// 格子の上の境目 (高さを変えるつかみ代) の上では、いちばん上の行の空セルを押したことにならない。
#[test]
fn 境目の上では空セルより境目が先() {
    let mut g = Grid::open();
    for dx in [10.0, 50.0] {
        let edge = (g.origin.0 + dx, g.origin.1 + 1.5);
        g.press(edge, Modifiers::default());
        g.release(edge);
    }
    assert_eq!(g.sent(), []);
    assert_eq!(g.app.cur.launcher.focus, None);
}
