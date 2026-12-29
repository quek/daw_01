//! Mixer の格子の**押せる場所**を実ポインタで検証する (描画は `mixer_launcher_visual.rs`、帯の側は
//! `launcher_header_click.rs`)。押した座標から、engine へ出た命令と曲・焦点の変化までを通しで見る。

use common::model::RowPlayback;
use common::protocol::AudioCommand;
use tokio::sync::mpsc::UnboundedReceiver;

use daw_gui::app::AppData;
use daw_gui::event_launcher::LauncherRow;
use daw_gui::state::LauncherFocus;
use daw_gui::view::mixer_launcher::{BAND_H, CELL_H, DEFAULT_ROWS};
use daw_gui::widgets::select_modifier::SelectModifier;
use daw_ui_core::{ClipboardProvider, FrameInput, PointerFrame, UiHost};
use daw_ui_platform::{ElementState, KeyEvent, Modifiers, PhysicalKey, PhysicalSize};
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

/// メモリの中だけの clipboard (ユーザーの clipboard に触らない)。
#[derive(Default)]
struct FakeClipboard(Option<String>);

impl ClipboardProvider for FakeClipboard {
    fn get_text(&mut self) -> Option<String> {
        self.0.clone()
    }
    fn set_text(&mut self, text: String) {
        self.0 = Some(text);
    }
}

fn host() -> UiHost<AppData> {
    let mut host = UiHost::no_redraw().with_clipboard(FakeClipboard::default());
    *host.shortcut_map_mut() = daw_gui::view::shortcuts::daw_shortcut_map();
    host
}

impl Grid {
    fn open() -> Self {
        let (mut app, audio) = build_app_with_audio("dark");
        app.cur.view.look.mixer_launcher_open = true;
        let mut g = Self { app, audio, host: host(), origin: (0.0, 0.0), scene_x: 0.0 };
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
        self.input(FrameInput { pointer, ..FrameInput::default() })
    }

    /// ポインタを `pos` に置いてから (前のフレームの位置がキーの宛先になる)、そこでキーを押す。
    fn key_at(&mut self, pos: (f32, f32), physical_key: PhysicalKey, modifiers: Modifiers) {
        let pointer = PointerFrame { pos: Some(pos), modifiers, ..PointerFrame::default() };
        self.frame(pointer);
        let key = KeyEvent { physical_key, state: ElementState::Pressed, repeat: false, text: None };
        self.input(FrameInput { pointer, keyboard: vec![key], ..FrameInput::default() });
    }

    fn input(&mut self, input: FrameInput) -> Scene {
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: W, height: H };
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

const CTRL: Modifiers = Modifiers { alt: false, shift: false, ctrl: true, logo: false };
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

/// 格子の下の境目 (高さを変えるつかみ代) の上では、いちばん下の行の空セルを押したことにならない。
#[test]
fn 境目の上では空セルより境目が先() {
    let mut g = Grid::open();
    let last = DEFAULT_ROWS as usize - 1;
    for dx in [10.0, 50.0] {
        let (x, middle) = g.at(0, last, dx);
        let edge = (x, middle + CELL_H * 0.5 - 1.5);
        g.press(edge, Modifiers::default());
        g.release(edge);
    }
    assert_eq!(g.sent(), []);
    assert_eq!(g.app.cur.launcher.focus, None);
}

/// ポインタの下のセルは Mixer の格子でも `Ctrl+V` の貼り先になり、`Ctrl+A` はセルを全部選ぶ (アレンジの範囲を張ると、
/// 続く Delete が見ていないクリップを消す)。
#[test]
fn 格子の上の貼り付けと全選択はセルに効く() {
    let mut g = Grid::open();
    let yellow = g.at(1, 0, 50.0);
    g.press(yellow, Modifiers::default());
    g.release(yellow);
    g.key_at(yellow, PhysicalKey::Char('C'), CTRL);
    g.key_at(g.at(3, 2, 50.0), PhysicalKey::Char('V'), CTRL);
    assert!(g.app.cell_in_row_at_scene(LauncherRow::Track(4), 3).is_some(), "ポインタの下 (T4 / シーン 3) に入る");

    // 空セルを選ぶと、選んだセルは無くなる。
    let empty = g.at(0, 5, 50.0);
    g.press(empty, Modifiers::default());
    g.release(empty);
    assert!(g.app.cur.selection.selected_launcher_cells.is_empty());
    g.key_at(g.at(0, 5, 50.0), PhysicalKey::Char('A'), CTRL);
    assert_eq!(g.app.cur.selection.selected_launcher_cells.len(), 3, "全部のセル");
    assert!(g.app.cur.selection.time.is_none(), "アレンジの範囲は張らない");
}

/// 何も選んでいなくても、ポインタを格子に置けば矢印が効き、向きは Mixer のもの (→ = 右のトラック)。
#[test]
fn 何も選ばずに矢印を押すと_mixer_の向きで動く() {
    let mut g = Grid::open();
    let over = g.at(0, 5, 50.0);
    g.key_at(over, PhysicalKey::ArrowRight, Modifiers::default());
    assert_eq!(g.app.cur.launcher.focus, Some(LauncherFocus { row: LauncherRow::Track(1), scene_index: 0 }), "先頭から");
    g.key_at(over, PhysicalKey::ArrowRight, Modifiers::default());
    assert_eq!(g.app.cur.launcher.focus, Some(LauncherFocus { row: LauncherRow::Track(2), scene_index: 0 }));
}

/// `S` とトラックの貼り付けは、格子でもストリップでもポインタの下の列に効く。`Q` は格子の上でトラックを無効にしない。
#[test]
fn 列へのキーは格子の上でも効く() {
    let mut g = Grid::open();
    let solo = |g: &Grid, i: usize| g.app.cur.song_doc.song().tracks[i].solo;
    g.key_at(g.at(2, 4, 50.0), PhysicalKey::Char('S'), Modifiers::default());
    assert!(solo(&g, 2), "格子の上");
    let strip = (g.origin.0 + 80.0 + 40.0, g.band_y() + 60.0);
    g.key_at(strip, PhysicalKey::Char('S'), Modifiers::default());
    assert!(solo(&g, 1), "ストリップの上");
    g.app.apply_select_tracks(1, SelectModifier::Single, &[1, 2, 3, 4]);
    g.key_at(strip, PhysicalKey::Char('C'), CTRL);
    g.key_at(g.at(2, 4, 50.0), PhysicalKey::Char('V'), CTRL);
    let names: Vec<&str> = g.app.cur.song_doc.song().tracks.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["T1", "T2", "T1", "T3", "T4"], "ポインタの下の列の左に入る");
    g.key_at(g.at(0, 4, 50.0), PhysicalKey::Char('Q'), Modifiers::default());
    assert!(g.app.cur.song_doc.song().tracks.iter().all(|t| t.enabled));
}

/// Mixer を閉じたら、もう見えない列とセルをキーの宛先にしない。
#[test]
fn 閉じた_mixer_の列は宛先に残らない() {
    let mut g = Grid::open();
    let over = g.at(0, 4, 50.0);
    g.frame(PointerFrame { pos: Some(over), ..PointerFrame::default() });
    assert!(g.app.cur.launcher.hovered().is_some() && g.app.cur.peph.mixer_hovered_column == Some(1));
    g.app.cur.view.look.panels.mixer_open = false;
    g.frame(PointerFrame { pos: Some((2.0, 2.0)), ..PointerFrame::default() });
    assert!(g.app.cur.launcher.hovered().is_none() && g.app.cur.peph.mixer_hovered_column.is_none());
}
