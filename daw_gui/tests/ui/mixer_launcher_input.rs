//! Mixer の格子の**押せる場所**を実ポインタで検証する (描画は `mixer_launcher_visual.rs`、帯の側は
//! `launcher_header_click.rs`)。押した座標から、engine へ出た命令と曲・焦点の変化までを通しで見る。

use common::model::RowPlayback;
use common::protocol::AudioCommand;
use tokio::sync::mpsc::UnboundedReceiver;

use daw_gui::app::{AppData, AppEvent};
use daw_gui::event_launcher::{LauncherEvent, LauncherPane, LauncherRow};
use daw_gui::state::{LauncherFocus, RenameSurface, RenameTarget};
use daw_gui::view::mixer_launcher::{self, BAND_H, BUTTON_ROW_H, CELL_H, DEFAULT_ROWS};
use daw_gui::widgets::select_modifier::SelectModifier;
use daw_ui_core::{ClipboardProvider, FrameInput, PointerFrame, UiHost};
use daw_ui_platform::{ElementState, KeyEvent, Modifiers, PhysicalKey, PhysicalSize};
use daw_ui_renderer::Scene;

use crate::mixer_launcher_visual::{H, HEAD_H, W, build_app_with_audio, build_app_with_lanes, strip_tops};

pub(crate) struct Grid {
    pub(crate) app: AppData,
    audio: UnboundedReceiver<AudioCommand>,
    host: UiHost<AppData>,
    /// 1 本目のストリップの左端と、格子の上端。
    pub(crate) origin: (f32, f32),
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
    pub(crate) fn open() -> Self {
        let (mut app, audio) = build_app_with_audio("dark");
        app.cur.view.look.mixer_launcher_open = true;
        let mut g = Self { app, audio, host: host(), origin: (0.0, 0.0), scene_x: 0.0 };
        let scene = g.frame(PointerFrame::default());
        let strips = strip_tops(&scene);
        #[allow(clippy::cast_precision_loss)]
        let grid_h = DEFAULT_ROWS as f32 * CELL_H;
        g.origin = (strips[0].0, strips[0].1 - HEAD_H - grid_h);
        g.scene_x = strips.last().expect("シーンの列").0;
        g.sent();
        g
    }

    pub(crate) fn frame(&mut self, pointer: PointerFrame) -> Scene {
        self.input(FrameInput { pointer, ..FrameInput::default() })
    }

    /// ポインタを `pos` に置いてから (前のフレームの位置がキーの宛先になる)、そこでキーを押す。
    pub(crate) fn key_at(&mut self, pos: (f32, f32), physical_key: PhysicalKey, modifiers: Modifiers) {
        let pointer = PointerFrame { pos: Some(pos), modifiers, ..PointerFrame::default() };
        self.frame(pointer);
        let key = KeyEvent { physical_key, state: ElementState::Pressed, repeat: false, text: None };
        self.input(FrameInput { pointer, keyboard: vec![key], ..FrameInput::default() });
    }

    pub(crate) fn input(&mut self, input: FrameInput) -> Scene {
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: W, height: H };
        self.host.frame(&mut self.app, &mut scene, screen, input, |app, ui| {
            daw_gui::view::root::build_root(app, ui, screen);
        });
        scene
    }

    /// トラック `col` 列 / 上から `row` 行目のセルの、左端から `dx` の点。
    #[allow(clippy::cast_precision_loss)]
    pub(crate) fn at(&self, col: usize, row: usize, dx: f32) -> (f32, f32) {
        (self.origin.0 + col as f32 * 80.0 + dx, self.origin.1 + (row as f32 + 0.5) * CELL_H)
    }

    /// ボタンの段 (格子のすぐ下) の y。
    fn buttons_y(&self) -> f32 {
        #[allow(clippy::cast_precision_loss)]
        let grid_h = DEFAULT_ROWS as f32 * CELL_H;
        self.origin.1 + grid_h + BUTTON_ROW_H * 0.5
    }

    pub(crate) fn press(&mut self, pos: (f32, f32), modifiers: Modifiers) {
        self.frame(PointerFrame {
            pos: Some(pos),
            primary_just_pressed: true,
            primary_pressed: true,
            modifiers,
            ..PointerFrame::default()
        });
    }

    pub(crate) fn release(&mut self, pos: (f32, f32)) {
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

/// 格子の下の段の ■ は、アレンジが鳴らしている行にも出て、押した瞬間に止める。その右の ▶| はアレンジへ返す。右端は全部。
/// 格子を閉じると段ごと無くなり、同じ所を押しても止まらない。
#[test]
fn 格子の下の段で止めて返せる() {
    let mut g = Grid::open();
    assert_eq!(g.playback(1), RowPlayback::Arranger);
    let (x, y) = (g.origin.0 + 80.0 + 4.0, g.buttons_y());
    g.press((x + 20.0, y), Modifiers::default());
    assert_eq!(g.playback(1), RowPlayback::LauncherStopped);
    g.release((x + 20.0, y));
    assert_eq!(g.sent(), [(2, false)], "1 回の押しで 1 度だけ");
    g.press((x + 60.0, y), Modifiers::default());
    assert_eq!(g.playback(1), RowPlayback::Arranger, "返す");
    g.release((x + 60.0, y));

    g.press((g.scene_x + 20.0, y), ALT);
    assert_eq!(g.sent(), [(0, true)]);
    g.release((g.scene_x + 20.0, y));
    assert!((0..4).all(|t| g.playback(t) == RowPlayback::LauncherStopped));
    g.press((g.scene_x + 60.0, y), Modifiers::default());
    g.release((g.scene_x + 60.0, y));
    assert!((0..4).all(|t| g.playback(t) == RowPlayback::Arranger), "全部を返す");

    // 閉じる。ストリップは動かず、その上には開閉の帯だけが残る。段の高さのどこを押しても止まらない。
    let strips = strip_tops(&g.frame(PointerFrame::default()));
    g.app.cur.view.look.mixer_launcher_open = false;
    let closed = strip_tops(&g.frame(PointerFrame::default()));
    assert_eq!(closed[..4], strips[..4], "ストリップの位置");
    assert_eq!(mixer_launcher::head_height(&g.app), BAND_H);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    for y in (0..(strips[0].1 as u32)).step_by(4) {
        for x in [x + 20.0, g.scene_x + 20.0] {
            #[allow(clippy::cast_precision_loss)]
            let pos = (x, y as f32);
            g.press(pos, Modifiers::default());
            g.release(pos);
            if g.app.cur.view.look.mixer_launcher_open {
                assert!(pos.1 > strips[0].1 - BAND_H, "開くのは帯だけ: {pos:?}");
                g.app.cur.view.look.mixer_launcher_open = false;
            }
        }
    }
    assert_eq!(g.sent(), []);
}

/// グループの列はまとめセル: ▶ は子を一斉に撃ち (押している間は握る)、空の列なら子を止める。グループに残っている自分の
/// セルは出さず、本体は位置を選ぶだけ。
#[test]
fn グループの列はまとめセルで子を撃つ() {
    let mut g = Grid::open();
    g.app.edit_song(|song| {
        song.track_by_id_mut(3).unwrap().parent_group_id = Some(2);
        song.track_by_id_mut(4).unwrap().parent_group_id = Some(2);
    });
    // 行 1 (シーン 2) は子 3 のセルがあり、行 0 はグループ自身に残ったセルしか無い。
    let symbol = g.at(1, 1, 6.0);
    g.press(symbol, Modifiers::default());
    assert_eq!(g.playback(2), RowPlayback::Launcher { clip_id: 2 });
    assert_eq!(g.playback(3), RowPlayback::LauncherStopped, "その列が空の子は止まる");
    assert_eq!(g.playback(1), RowPlayback::Arranger, "グループ自身は触らない");
    g.release(symbol);
    let symbol = g.at(1, 0, 6.0);
    g.press(symbol, Modifiers::default());
    g.release(symbol);
    assert_eq!(g.playback(2), RowPlayback::LauncherStopped);
    assert_eq!(g.playback(1), RowPlayback::LauncherStopped, "残ったセルを撃たず、グループ自身の行も止める");

    // 下の段の返すボタンと ■ も、子とグループ自身に効く。1 本目の右の列 (グループ) のボタン。
    let (x, y) = (g.origin.0 + 80.0 + 4.0, g.buttons_y());
    for (dx, want) in [(60.0, RowPlayback::Arranger), (20.0, RowPlayback::LauncherStopped)] {
        g.press((x + dx, y), Modifiers::default());
        g.release((x + dx, y));
        assert_eq!([g.playback(1), g.playback(2), g.playback(3)], [want; 3]);
        assert_eq!(g.playback(0), RowPlayback::Arranger, "ほかの行は触らない");
    }

    let body = g.at(1, 0, 50.0);
    g.press(body, Modifiers::default());
    g.release(body);
    assert_eq!(g.app.launcher_focus(), Some(LauncherFocus { row: LauncherRow::Track(2), scene_index: 0 }));
    assert!(g.app.cur.selection.selected_launcher_cells.is_empty());
}

/// 格子の上の X は何もしない (見ていないアレンジのズームを動かさない)。格子を出たら今までどおり効く。
#[test]
fn 格子の上の_x_は何もしない() {
    let mut g = Grid::open();
    g.app.cur.view.look.arrange_zoom_x *= 3.0;
    let zoomed = g.app.cur.view.look.arrange_zoom_x;
    let on_grid = g.at(1, 1, 50.0);
    g.key_at(on_grid, PhysicalKey::Char('X'), Modifiers::default());
    assert_eq!(g.app.cur.view.look.arrange_zoom_x, zoomed);
    g.key_at((on_grid.0, g.origin.1 - 60.0), PhysicalKey::Char('X'), Modifiers::default());
    assert_ne!(g.app.cur.view.look.arrange_zoom_x, zoomed, "アレンジの上では効く");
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
    // 続けて 2 度押しても、最後の行のセルは作られない (セルの真ん中なら作られる)。
    let cells = |g: &Grid| g.app.cur.song_doc.song().tracks[0].session_clips.len();
    let (x, middle) = g.at(0, last, 50.0);
    for (y, made) in [(middle + CELL_H * 0.5 - 1.5, 0), (middle - 3.0, 1)] {
        for _ in 0..2 {
            g.press((x, y), Modifiers::default());
            g.release((x, y));
        }
        assert_eq!(cells(&g), made);
    }
}

/// Mixer の段が格子より低いとき、段からはみ出した見えないボタンとセルは、下のエディタの上で効かない。
#[test]
fn 段からはみ出した格子は押せない() {
    // シーンの列を上から下まで押して送られた命令と、T1 の列で乗れたセルの一番下のシーン。
    let sweep = |editor: bool| {
        let mut g = Grid::open();
        let panels = &mut g.app.cur.view.look.panels;
        (panels.editor_open, panels.editor_frac) = (editor, 0.95);
        g.frame(PointerFrame::default());
        let mut deepest = None;
        #[allow(clippy::cast_precision_loss)]
        for y in (120..H - 20).step_by(6).map(|y| y as f32) {
            g.press((g.scene_x + 20.0, y), Modifiers::default());
            g.release((g.scene_x + 20.0, y));
            g.frame(PointerFrame { pos: Some((g.origin.0 + 50.0, y)), ..PointerFrame::default() });
            deepest = deepest.max(g.app.cur.launcher.hover[LauncherPane::Mixer as usize].map(|f| f.scene_index));
        }
        (g.sent().iter().filter(|(track, _)| *track == 0).count(), deepest)
    };
    let (stops, deepest) = sweep(false);
    assert!(stops > 0 && deepest == Some(DEFAULT_ROWS as usize - 1), "段が高ければ全部に届く: {stops} / {deepest:?}");
    let (stops, deepest) = sweep(true);
    assert_eq!(stops, 0, "見えない「全部止める」が効いた");
    assert!(deepest.is_some_and(|d| d < 4), "見えないセルに乗った: {deepest:?}");
}

/// Ctrl+クリックは、Ctrl をボタンと同時に離しても選択に足す。
#[test]
fn ctrl_をボタンと同時に離しても選択に足す() {
    let mut g = Grid::open();
    let (a, b) = (g.at(1, 0, 50.0), g.at(2, 1, 50.0));
    g.press(a, Modifiers::default());
    g.release(a);
    g.press(b, CTRL);
    g.release(b);
    assert_eq!(g.app.cur.selection.selected_launcher_cells.len(), 2);
}

/// ほかの面を選んで枠が消えた後の古い焦点を、格子の上の Enter は使わない。
#[test]
fn 枠の消えた焦点を_enter_は使わない() {
    let mut g = Grid::open();
    let empty = g.at(0, 4, 50.0);
    g.press(empty, Modifiers::default());
    g.release(empty);
    g.key_at(g.at(2, 5, 50.0), PhysicalKey::Enter, Modifiers::default());
    assert_eq!(g.sent(), [(1, false)], "枠があるうちは効く");
    g.app.cur.selection.last_edit_select = Some(daw_gui::app::EditSurface::AutomationPoints);
    g.key_at(g.at(2, 5, 50.0), PhysicalKey::Enter, Modifiers::default());
    assert_eq!(g.sent(), []);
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
    // 直前に触った面が帯でも、貼った後の矢印と F2 は貼った面 (Mixer) に合わせる。
    g.app.cur.launcher.focus_pane = LauncherPane::Band;
    g.key_at(g.at(3, 2, 50.0), PhysicalKey::Char('V'), CTRL);
    assert_eq!(g.app.cur.launcher.focus_pane, LauncherPane::Mixer);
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
    let strip = (g.origin.0 + 80.0 + 40.0, g.buttons_y() + 80.0);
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

/// Mixer の段が低くて格子が 8 行見えなくても、境目を押しただけでは行数は減らず、ホイールで最後のシーンまで届く。段の上の
/// 境目のダブルクリックは、その下のセルに届かない。
#[test]
fn 段が低くても行数は減らず最後のシーンまで届く() {
    let mut g = Grid::open();
    // 段の高さを、格子の 8 行より少し低くする。
    let panels = &mut g.app.cur.view.look.panels;
    (panels.editor_open, panels.editor_frac, panels.mixer_frac) = (true, 0.6, 0.05);
    g.frame(PointerFrame::default());
    let rows = g.app.ui_prefs.mixer_launcher_rows;
    // 段の上端は、セルに乗れる一番上。
    let x = g.origin.0 + 50.0;
    let hover = |g: &mut Grid, y: f32| {
        g.frame(PointerFrame { pos: Some((x, y)), ..PointerFrame::default() });
        g.frame(PointerFrame { pos: Some((x, y)), ..PointerFrame::default() });
        g.app.cur.launcher.hover[LauncherPane::Mixer as usize].map(|f| f.scene_index)
    };
    #[allow(clippy::cast_precision_loss)]
    let ys: Vec<f32> = (0..H).map(|y| y as f32).filter(|y| hover(&mut g, *y).is_some()).collect();
    let (top, bottom) = (ys[0], ys[ys.len() - 1]);
    assert!(bottom - top < f32::from(DEFAULT_ROWS as u8) * CELL_H, "前提: 格子が段からはみ出している");
    let made = |g: &Grid| g.app.cur.song_doc.song().tracks[0].session_clips.len();
    for _ in 0..2 {
        g.press((x, top + 1.0), Modifiers::default());
        g.release((x, top + 1.0));
    }
    assert_eq!(made(&g), 0, "段の境目のダブルクリックでセルができた");

    let mid = (top + bottom) * 0.5;
    for _ in 0..30 {
        g.frame(PointerFrame { pos: Some((x, mid)), scroll_delta: (0.0, -CELL_H), ..PointerFrame::default() });
    }
    let last = hover(&mut g, bottom - CELL_H).expect("セルの上");
    let scenes = g.app.cur.song_doc.song().scenes.len();
    assert!(last + 1 >= scenes, "{last} 行目まで ({scenes} シーン)");
    assert_eq!(g.app.ui_prefs.mixer_launcher_rows, rows);
}

/// 段が狭くてフェーダーの場所が足りなくなっていても、格子の下の境目を押しただけなら行数は変わらない。
#[test]
fn 境目を押しただけでは行数は変わらない() {
    let mut g = Grid::open();
    let panels = &mut g.app.cur.view.look.panels;
    (panels.editor_open, panels.editor_frac, panels.mixer_frac) = (true, 0.4, 0.2);
    g.frame(PointerFrame::default());
    let rows = g.app.ui_prefs.mixer_launcher_rows;
    let x = g.origin.0 + 50.0;
    let mut pressed = 0;
    #[allow(clippy::cast_precision_loss)]
    for y in (100..H - 10).step_by(2).map(|y| y as f32) {
        // つかみ代の上かどうかは、カーソルの形でなく「押しても何も変わらない」ことを全部の高さで見る。
        g.press((x, y), Modifiers::default());
        g.release((x, y));
        pressed += 1;
        assert_eq!(g.app.ui_prefs.mixer_launcher_rows, rows, "y = {y}");
    }
    assert!(pressed > 100);
}

/// 境目を掴んだまま上げて、同じドラッグの中で元の所まで戻せば、段が狭くても元の行数に戻る。
#[test]
fn 境目を同じドラッグの中で戻せば行数も戻る() {
    let mut g = Grid::open();
    let panels = &mut g.app.cur.view.look.panels;
    (panels.editor_open, panels.editor_frac, panels.mixer_frac) = (true, 0.4, 0.25);
    g.frame(PointerFrame::default());
    let rows = g.app.ui_prefs.mixer_launcher_rows;
    let x = g.origin.0 + 50.0;
    let held = |y: f32| PointerFrame { pos: Some((x, y)), primary_pressed: true, ..PointerFrame::default() };
    let mut moved = 0;
    #[allow(clippy::cast_precision_loss)]
    for y in (100..H - 10).step_by(2).map(|y| y as f32) {
        g.press((x, y), Modifiers::default());
        g.frame(held(y - 4.0 * CELL_H));
        g.frame(held(y - 4.0 * CELL_H));
        moved += usize::from(g.app.ui_prefs.mixer_launcher_rows < rows);
        g.frame(held(y));
        g.frame(held(y));
        g.release((x, y));
        assert_eq!(g.app.ui_prefs.mixer_launcher_rows, rows, "y = {y}");
    }
    assert!(moved > 0, "前提: 境目を掴んで行数を減らした");
}

/// 無効な子のセルしか無い列のまとめセルは ■ (灰色の縞は残る)。有効な子のセルがあれば ▶。
#[test]
fn 無効な子のセルしか無い列のまとめセルは止める記号() {
    let mut g = Grid::open();
    g.app.edit_song(|song| {
        song.track_by_id_mut(3).unwrap().parent_group_id = Some(2);
        song.track_by_id_mut(4).unwrap().parent_group_id = Some(2);
    });
    // 行 1 のセルは子 3 だけが持つ。■ は塗った四角、▶ は線なので、記号の所の四角の数で見分ける。
    let (x, y) = g.at(1, 1, 6.0);
    let squares = |g: &mut Grid| {
        let scene = g.frame(PointerFrame::default());
        let small = scene.iter_rects().filter(|r| r.rect.w < 10.0 && r.rect.h < 10.0 && (r.rect.x - x).abs() < 12.0 && (r.rect.y - y).abs() < 10.0);
        small.count()
    };
    let play = squares(&mut g);
    g.app.edit_song(|song| song.track_by_id_mut(3).unwrap().enabled = false);
    assert_eq!(squares(&mut g), play + 1, "■ が出る");
    g.press((x, y), Modifiers::default());
    g.release((x, y));
    assert_eq!(g.playback(1), RowPlayback::LauncherStopped, "■ なので、グループ自身の行も止める");
}

impl Grid {
    /// 上から `row` 行目のシーンの見出しの、名前の上の点。
    fn head(&self, row: usize) -> (f32, f32) {
        (self.scene_x + 50.0, self.at(0, row, 0.0).1)
    }

    fn scene_ids(&self) -> Vec<u32> {
        self.app.cur.song_doc.song().scenes.iter().map(|s| s.id).collect()
    }

    fn drag_to(&mut self, pos: (f32, f32)) -> Scene {
        self.frame(PointerFrame { pos: Some(pos), primary_pressed: true, ..PointerFrame::default() })
    }
}

/// シーンの見出しは、クリックで選ぶ (Ctrl で足す)。選んだシーンは `Delete` で消える。
#[test]
fn シーンの見出しで選んで消せる() {
    let mut g = Grid::open();
    for (row, modifiers) in [(0, Modifiers::default()), (1, CTRL)] {
        let pos = g.head(row);
        g.press(pos, modifiers);
        g.release(pos);
    }
    assert_eq!(g.app.cur.selection.selected_scene_ids, [1, 2]);
    // ▶ は撃つだけで、選択は動かさない。
    let play = (g.scene_x + 12.0, g.head(2).1);
    g.press(play, Modifiers::default());
    g.release(play);
    assert_eq!(g.app.cur.selection.selected_scene_ids, [1, 2]);
    let pos = g.head(1);
    g.key_at(pos, PhysicalKey::Delete, Modifiers::default());
    assert_eq!(g.scene_ids(), [3]);
}

/// 見出しは縦に引いて並べ替える。`Esc` で取り消し、Mixer の外で離しても何も起きない。
#[test]
fn シーンの見出しを引いて並べ替える() {
    let mut g = Grid::open();
    // 2 番目の見出しの、下の境目寄り。
    let (from, to) = (g.head(0), (g.head(1).0, g.head(1).1 + CELL_H * 0.3));
    let esc = KeyEvent { physical_key: PhysicalKey::Escape, state: ElementState::Pressed, repeat: false, text: None };
    let held = PointerFrame { pos: Some(to), primary_pressed: true, ..PointerFrame::default() };

    g.press(from, Modifiers::default());
    g.drag_to(to);
    g.input(FrameInput { pointer: held, keyboard: vec![esc], ..FrameInput::default() });
    g.release(to);
    assert_eq!(g.scene_ids(), [1, 2, 3], "Esc");

    g.press(from, Modifiers::default());
    let outside = (to.0, g.origin.1 - 60.0);
    g.drag_to(outside);
    g.release(outside);
    assert_eq!(g.scene_ids(), [1, 2, 3], "Mixer の外");
    assert!(g.app.cur.selection.selected_scene_ids.is_empty(), "運んだものは選ばない");

    g.press(from, Modifiers::default());
    let line_color = daw_gui::widgets::arrangement::ArrangementStyle::from_theme(&g.app.theme).reorder_drop_indicator;
    let scene = g.drag_to(to);
    let line = scene.iter_rects().find(|r| r.fill == line_color && r.rect.h == 2.0 && r.rect.w > 300.0).expect("着地の線");
    assert!((line.rect.y + 1.0 - (g.origin.1 + 2.0 * CELL_H)).abs() < 1.0, "{:?}", line.rect);
    g.release(to);
    assert_eq!(g.scene_ids(), [2, 1, 3], "線の出た所 (2 と 3 の間) に入る");
}

/// 境目を掴んで格子の高さを変えている途中の Esc で、行数も段の高さも掴む前に戻る。押したまま動かしても、離しても変わらない。
#[test]
fn 境目のドラッグは_esc_で元に戻る() {
    let mut g = Grid::open();
    let size = |g: &Grid| (g.app.ui_prefs.mixer_launcher_rows, g.app.cur.view.look.panels.mixer_frac);
    let before = size(&g);
    let x = g.origin.0 + 50.0;
    let y = g.origin.1 + f32::from(DEFAULT_ROWS as u8) * CELL_H;
    let (up, down) = ((x, y - 3.0 * CELL_H), (x, y - CELL_H));
    g.press((x, y), Modifiers::default());
    g.hold(up, Modifiers::default());
    g.hold(up, Modifiers::default());
    assert_ne!(size(&g), before, "前提: 境目を掴んで行数を減らした");
    let key = KeyEvent { physical_key: PhysicalKey::Escape, state: ElementState::Pressed, repeat: false, text: None };
    let pointer = PointerFrame { pos: Some(up), primary_pressed: true, ..PointerFrame::default() };
    g.input(FrameInput { pointer, keyboard: vec![key], ..FrameInput::default() });
    assert_eq!(size(&g), before, "Esc で戻る");
    g.hold(down, Modifiers::default());
    g.hold(down, Modifiers::default());
    g.release(down);
    assert_eq!(size(&g), before, "取り消した後は、離すまで動かない");
    // 次のドラッグは普通に効く。
    g.press((x, y), Modifiers::default());
    g.hold(up, Modifiers::default());
    g.release(up);
    assert_ne!(size(&g), before);
}

/// アレンジを畳んでいる間に格子を広げても、覚えている Mixer の高さは変わらない (変えると、アレンジを戻したときに縮んでいる)。
#[test]
fn アレンジを畳んで格子を広げても_mixer_の高さの記憶は変わらない() {
    let mut g = Grid::open();
    g.app.cur.view.look.panels.arrangement_collapsed = true;
    let before = (g.app.ui_prefs.mixer_launcher_rows, g.app.cur.view.look.panels.mixer_frac);
    // 畳むと Mixer が上へ伸びて、格子の位置が変わる。
    let top = strip_tops(&g.frame(PointerFrame::default()))[0];
    let (x, y) = (top.0 + 50.0, top.1 - HEAD_H);
    let to = (x, y + 4.0 * CELL_H);
    g.press((x, y), Modifiers::default());
    g.hold(to, Modifiers::default());
    g.hold(to, Modifiers::default());
    g.release(to);
    assert_eq!(g.app.ui_prefs.mixer_launcher_rows, before.0 + 4, "前提: 境目を掴んで行数を増やした");
    assert!((g.app.cur.view.look.panels.mixer_frac - before.1).abs() < 1e-6, "{} → {}", before.1, g.app.cur.view.look.panels.mixer_frac);
}

/// Tab は、ポインタが Mixer の上なら格子を開閉し、アレンジの上なら帯の表示を替える。
#[test]
fn mixer_の上の_tab_は格子を開閉する() {
    let mut g = Grid::open();
    let shown = |g: &Grid| (g.app.cur.view.look.mixer_launcher_open, g.app.cur.view.look.launcher_layout);
    let (open, layout) = shown(&g);
    let on_mixer = g.at(1, 1, 40.0);
    g.key_at(on_mixer, PhysicalKey::Tab, Modifiers::default());
    assert_eq!(shown(&g), (!open, layout));
    g.key_at((on_mixer.0, H as f32 - 60.0), PhysicalKey::Tab, Modifiers::default());
    assert_eq!(shown(&g), (open, layout), "閉じた後も、Mixer のどこの上でも開く");
    g.key_at((on_mixer.0, 200.0), PhysicalKey::Tab, Modifiers::default());
    assert_eq!(shown(&g), (open, layout.cycle()), "アレンジの上");
}

/// 表示メニューの項目は、Mixer の段が閉じていれば段ごと開いて格子を見せ、見えていれば格子だけを閉じる。
#[test]
fn メニューからの開閉は見えていなければ段ごと開く() {
    let mut g = Grid::open();
    let mut toggle = |mixer: bool, grid: bool| {
        g.app.cur.view.look.panels.mixer_open = mixer;
        g.app.cur.view.look.mixer_launcher_open = grid;
        g.app.handle_event(AppEvent::Launcher(LauncherEvent::ToggleMixerGrid));
        (g.app.cur.view.look.panels.mixer_open, g.app.cur.view.look.mixer_launcher_open)
    };
    assert_eq!(toggle(true, true), (true, false));
    assert_eq!(toggle(true, false), (true, true));
    assert_eq!(toggle(false, true), (true, true));
    assert_eq!(toggle(false, false), (true, true));
}

/// Mixer のレーンの列の名前の右クリックで、アレンジのレーンの見出しと同じメニューが出て、そのレーンに効く。
#[test]
fn レーンの名前の右クリックで色を揃えられる() {
    let mut g = Grid::open();
    g.app = build_app_with_lanes("dark");
    g.app.edit_song(|song| {
        let lanes = song.tracks.iter_mut().flat_map(|t| &mut t.automation_lanes).chain(&mut song.song_lanes);
        lanes.flat_map(|l| l.all_clips_mut()).for_each(|c| c.color = Some([1.0, 0.0, 0.0]));
    });
    let colored = |app: &AppData| {
        let song = app.cur.song_doc.song();
        [&song.tracks[1].automation_lanes[0], &song.song_lanes[0]].map(|l| l.session_clips[0].clip.color.is_some())
    };
    assert_eq!(colored(&g.app), [true, true], "前提");
    let scene = g.frame(PointerFrame::default());
    // 名前はアレンジの見出しにも出るので、格子より下のもの。一番左がトラックのレーン。
    let bottom = g.buttons_y();
    let names = scene.iter_glyphs().filter(|t| &*t.text == "Volume" && t.top > bottom).map(|t| (t.left + 4.0, t.top + 4.0));
    let name = names.min_by(|a, b| a.0.total_cmp(&b.0)).expect("レーンの名前");
    g.right_click(name);
    let item = g.menu_item("クリップ色をレーンに揃える").expect("メニュー");
    g.click(item, Modifiers::default());
    assert_eq!(colored(&g.app), [false, true], "右クリックしたレーンだけ");
}

/// まだ無いシーンの行にも見出しが出て、右クリックでその行までシーンが生える。クリックしても選べない。
#[test]
fn 空きの行の見出しからシーンを足せる() {
    let mut g = Grid::open();
    let pos = g.head(5);
    g.press(pos, Modifiers::default());
    g.release(pos);
    assert!(g.app.cur.selection.selected_scene_ids.is_empty());
    g.frame(PointerFrame { pos: Some(pos), secondary_just_pressed: true, secondary_pressed: true, ..PointerFrame::default() });
    g.frame(PointerFrame { pos: Some(pos), secondary_just_released: true, ..PointerFrame::default() });
    let scene = g.frame(PointerFrame { pos: Some(pos), ..PointerFrame::default() });
    let item = scene.iter_popup_glyphs().find(|t| &*t.text == "シーンを追加").map(|t| (t.left + 4.0, t.top + 4.0)).expect("メニュー");
    g.press(item, Modifiers::default());
    g.release(item);
    assert_eq!(g.scene_ids().len(), 6);
}

/// 格子の上では、縦のホイールは最後のシーンの先まで行を送り、横のホイールと Shift+ホイールは列を送る。
#[test]
fn 格子の上のホイールは縦にも横にも効く() {
    let mut g = Grid::open();
    g.app.edit_song(|song| {
        for id in 10..40 {
            song.tracks.push(common::model::Track { id, name: format!("T{id}"), ..common::model::Track::default() });
        }
        song.ids.next_track_id = 40;
    });
    let pos = g.at(1, 2, 40.0);
    let mut wheel = |scroll_delta: (f32, f32), shift: bool| {
        let modifiers = Modifiers { shift, ..Modifiers::default() };
        g.frame(PointerFrame { pos: Some(pos), scroll_delta, modifiers, ..PointerFrame::default() });
        let look = &g.app.cur.view.look;
        (look.mixer_launcher_scroll, look.mixer_scroll_x)
    };
    assert_eq!(wheel((0.0, -5.0 * CELL_H), false), (5, 0.0));
    assert_eq!(wheel((-30.0, 0.0), false), (5, 30.0));
    assert_eq!(wheel((0.5, -40.0), true), (5, 70.0), "Shift のときも大きい方の軸");
    // タッチパッドで横に送る間の縦のぶれは行を送らず、縦に送る間の横のぶれは列を送らない。
    for _ in 0..20 {
        wheel((-3.0, -2.0), false);
    }
    assert_eq!(wheel((0.0, 0.0), false), (5, 130.0));
    // 1 行に満たない縦の動きは溜まって 1 行になる。
    let slow: Vec<usize> = (0..4).map(|_| wheel((1.0, -CELL_H * 0.25), false).0).collect();
    assert_eq!(slow, [5, 5, 5, 6]);
    assert_eq!(wheel((0.0, 0.0), false).1, 130.0);
    assert_eq!(wheel((0.0, -100_000.0), false), (512 - DEFAULT_ROWS as usize, 130.0));
}

impl Grid {
    fn right_click(&mut self, pos: (f32, f32)) {
        self.frame(PointerFrame { pos: Some(pos), secondary_just_pressed: true, secondary_pressed: true, ..PointerFrame::default() });
        self.frame(PointerFrame { pos: Some(pos), secondary_just_released: true, ..PointerFrame::default() });
    }

    /// 開いているメニューの項目 `label` の点。
    fn menu_item(&mut self, label: &str) -> Option<(f32, f32)> {
        let scene = self.frame(PointerFrame::default());
        scene.iter_popup_glyphs().find(|t| &*t.text == label).map(|t| (t.left + 4.0, t.top + 4.0))
    }

    pub(crate) fn click(&mut self, pos: (f32, f32), modifiers: Modifiers) {
        self.press(pos, modifiers);
        self.release(pos);
    }

    /// `pos` を掴んで `to` まで運んで離す。
    fn carry(&mut self, pos: (f32, f32), to: (f32, f32)) {
        self.press(pos, Modifiers::default());
        self.drag_to(to);
        self.release(to);
    }

    /// 4 番以降のシーンを `last` 番まで足す。
    fn add_scenes(&mut self, last: u32) {
        self.app.edit_song(|song| {
            while song.scenes.len() < last as usize {
                song.push_scene();
            }
        });
    }
}

/// 見出しのメニューを開いている間に行がずれても、同じ場所へ来た別のシーンには効かない。
#[test]
fn 見出しのメニューは開いたシーンにだけ効く() {
    let mut g = Grid::open();
    g.add_scenes(12);
    let pos = g.head(1);
    g.right_click(pos);
    assert!(g.menu_item("削除").is_some(), "前提: メニューが開く");
    g.app.cur.view.look.mixer_launcher_scroll = 3;
    g.frame(PointerFrame::default());
    if let Some(item) = g.menu_item("削除") {
        g.click(item, Modifiers::default());
    }
    assert!((3..=12).all(|id| g.scene_ids().contains(&id)), "別のシーンが消えた: {:?}", g.scene_ids());
}

/// シーンを選んでいれば Ctrl+A は全部のシーンを選び (ポインタがアレンジの上でも)、Esc は選択を外し、F2 はそのシーンの
/// 改名になる。
#[test]
fn 選んだシーンに全選択と取り消しと改名が効く() {
    let mut g = Grid::open();
    let head = g.head(1);
    for over in [head, (head.0, g.origin.1 - 60.0)] {
        g.click(head, Modifiers::default());
        g.key_at(over, PhysicalKey::Char('A'), CTRL);
        assert_eq!(g.app.cur.selection.selected_scene_ids, [1, 2, 3]);
        assert!(g.app.cur.selection.time.is_none(), "アレンジの範囲は張らない");
        g.key_at(over, PhysicalKey::Escape, Modifiers::default());
        assert!(g.app.cur.selection.selected_scene_ids.is_empty());
        g.key_at(over, PhysicalKey::Delete, Modifiers::default());
        assert_eq!(g.scene_ids(), [1, 2, 3], "外した後の Delete は消さない");
    }
    // 見出しがスクロールで隠れていても、見える所まで送って入力欄を出す。
    g.add_scenes(20);
    g.click(head, Modifiers::default());
    g.app.cur.view.look.mixer_launcher_scroll = 10;
    g.key_at(head, PhysicalKey::F(2), Modifiers::default());
    let renaming = g.app.cur.peph.inline_rename.as_ref().map(|r| (r.target, r.surface));
    assert_eq!(renaming, Some((RenameTarget::Scene(2), RenameSurface::Mixer)));
    g.frame(PointerFrame::default());
    assert!(g.app.cur.view.look.mixer_launcher_scroll <= 1);
}

/// 格子の下で離すと、見えている下の端に入る (画面の外の行へは入らない)。選んだものの 1 つを掴めば、選んだ全部を並び順の
/// まま運ぶ。選んでいないものを掴めばそれだけ。
#[test]
fn 見出しは選んだ全部を見えている端まで運ぶ() {
    let mut g = Grid::open();
    g.add_scenes(12);
    let below = (g.scene_x + 50.0, g.buttons_y() + 100.0);
    g.carry(g.head(0), below);
    assert_eq!(g.scene_ids(), [2, 3, 4, 5, 6, 7, 8, 1, 9, 10, 11, 12], "見えている 8 行の下の端");

    let (third, fifth) = (g.head(2), g.head(4));
    g.click(fifth, Modifiers::default());
    g.click(third, CTRL);
    g.carry(fifth, (third.0, g.head(0).1 - CELL_H * 0.4));
    assert_eq!(g.scene_ids(), [4, 6, 2, 3, 5, 7, 8, 1, 9, 10, 11, 12], "選んだ順でなく並びの順");
    g.app.handle_event(daw_gui::app::AppEvent::Undo);
    assert_eq!(g.scene_ids()[..3], [2, 3, 4], "1 回で戻る");

    g.carry(g.head(0), (third.0, g.head(1).1 + CELL_H * 0.4));
    assert_eq!(g.scene_ids()[..3], [3, 2, 4], "選んでいないものはそれだけ");
}

impl Grid {
    /// 鳴らせるセルの `(トラック, シーン, 名前)` (トラックの順、シーンの順)。
    pub(crate) fn cells(&self) -> Vec<(u32, u32, String)> {
        let song = self.app.cur.song_doc.song();
        let scenes = &song.scenes;
        let of_track = |t: &common::model::Track| {
            let at = |scene_id| scenes.iter().position(|s| s.id == scene_id).expect("scene") as u32;
            let mut cells: Vec<_> = t.session_clips.iter().map(|c| (t.id, at(c.scene_id), song.clip_content_names[&c.clip.content_id].clone())).collect();
            cells.sort();
            cells
        };
        song.tracks.iter().flat_map(of_track).collect()
    }

    /// 格子の 2 つのセル (トラック 2 の 1 行目と、トラック 3 の 2 行目) を選ぶ。
    fn select_both(&mut self) {
        for (pos, modifiers) in [(self.at(1, 0, 40.0), Modifiers::default()), (self.at(2, 1, 40.0), CTRL)] {
            self.press(pos, modifiers);
            self.release(pos);
        }
        assert_eq!(self.app.cur.selection.selected_launcher_cells.len(), 2);
    }

    pub(crate) fn hold(&mut self, pos: (f32, f32), modifiers: Modifiers) -> Scene {
        self.frame(PointerFrame { pos: Some(pos), primary_pressed: true, modifiers, ..PointerFrame::default() })
    }

    /// `mode` のゴーストの塗りの矩形。
    pub(crate) fn ghosts(&self, scene: &Scene, linked: bool) -> Vec<daw_ui_renderer::Rect> {
        let s = daw_gui::widgets::arrangement::ArrangementStyle::from_theme(&self.app.theme);
        let border = if linked { s.clip_clone_linked_border } else { s.clip_selected_border };
        scene.iter_rects().filter(|r| r.border == border && r.fill.a > 0.0 && r.fill.a < 1.0).map(|r| r.rect).collect()
    }

    /// アレンジの、トラック `name` の行の縦の中央。
    fn arranger_y(&mut self, name: &str) -> f32 {
        let scene = self.frame(PointerFrame::default());
        scene.iter_glyphs().filter(|g| &*g.text == name).map(|g| g.top + 6.0).min_by(f32::total_cmp).expect("アレンジの見出し")
    }
}

fn cells(want: &[(u32, u32, &str)]) -> Vec<(u32, u32, String)> {
    want.iter().map(|(t, s, n)| (*t, *s, (*n).to_string())).collect()
}

/// 選んだセルをまとめて運ぶ (相対の位置を保つ)。運んでいる間は落ちるセル全部にゴーストが出る。
#[test]
fn 選んだセルをまとめて運ぶ() {
    let mut g = Grid::open();
    g.select_both();
    g.press(g.at(1, 0, 40.0), Modifiers::default());
    let to = g.at(2, 1, 60.0);
    let scene = g.hold(to, Modifiers::default());
    let ghosts = g.ghosts(&scene, false);
    // 列の間隔はストリップ 80px + すき間 4px。
    let want = [(2.0, 1.0), (3.0, 2.0)].map(|(col, row)| (g.origin.0 + col * 84.0 + 1.0, g.origin.1 + row * CELL_H + 1.0));
    assert_eq!(ghosts.iter().map(|r| (r.x, r.y)).collect::<Vec<_>>(), want, "ゴースト");
    g.release(to);
    assert_eq!(g.cells(), cells(&[(3, 1, "Bright"), (4, 2, "Dark")]));

    // 端からはみ出す分は落とさずに残す (右隣のトラックが無い)。上端では、全体をまとめて止める。
    let to = g.at(3, 0, 60.0);
    g.press(g.at(2, 1, 40.0), Modifiers::default());
    g.hold(to, Modifiers::default());
    g.release(to);
    assert_eq!(g.cells(), cells(&[(4, 0, "Bright"), (4, 2, "Dark")]));
}

/// 上のシーンへはみ出すとき、1 件ずつ詰めると別々のセルが重なって消える。
#[test]
fn 最初のシーンより上へは全体をまとめて止める() {
    let mut g = Grid::open();
    g.app.edit_song(|song| {
        let clip = common::model::Clip { id: 9, content_id: 2, length_beats: 4.0, ..common::model::Clip::default() };
        song.track_by_id_mut(2).unwrap().put_session_clip(common::model::SessionClip {
            scene_id: 2,
            clip,
            launch: common::model::LaunchSettings::default(),
        });
    });
    for (row, modifiers) in [(0, Modifiers::default()), (1, CTRL)] {
        let pos = g.at(1, row, 40.0);
        g.press(pos, modifiers);
        g.release(pos);
    }
    let to = g.at(1, 0, 60.0);
    g.press(g.at(1, 1, 40.0), Modifiers::default());
    g.hold(to, Modifiers::default());
    g.release(to);
    assert_eq!(g.cells(), cells(&[(2, 0, "Bright"), (2, 1, "Dark"), (3, 1, "Dark")]));
}

/// 運び方は、離す直前まで押していた修飾キーで決まる。`Esc` で取り消す。元のセルがスクロールで隠れても運び続ける。
#[test]
fn 運ぶ途中の修飾と取り消しとスクロール() {
    let mut g = Grid::open();
    let before = g.cells();
    let (from, to) = (g.at(1, 0, 40.0), g.at(3, 2, 40.0));

    g.press(from, Modifiers::default());
    g.hold(to, Modifiers::default());
    let esc = KeyEvent { physical_key: PhysicalKey::Escape, state: ElementState::Pressed, repeat: false, text: None };
    let held = PointerFrame { pos: Some(to), primary_pressed: true, ..PointerFrame::default() };
    let scene = g.input(FrameInput { pointer: held, keyboard: vec![esc], ..FrameInput::default() });
    assert!(g.ghosts(&scene, false).is_empty());
    g.release(to);
    assert_eq!(g.cells(), before, "Esc");

    g.press(from, Modifiers::default());
    let scene = g.hold(to, CTRL);
    assert_eq!((g.ghosts(&scene, false).len(), g.ghosts(&scene, true).len()), (0, 1), "色でリンク複製と分かる");
    g.release(to);
    assert_eq!(g.cells(), cells(&[(2, 0, "Bright"), (3, 1, "Dark"), (4, 2, "Bright")]), "途中から Ctrl = リンク複製");

    g.press(from, Modifiers::default());
    g.app.cur.view.look.mixer_launcher_scroll = 3;
    g.hold(to, Modifiers::default());
    g.release(to);
    assert_eq!(g.cells(), cells(&[(3, 1, "Dark"), (4, 2, "Bright"), (4, 5, "Bright")]), "元のセルは隠れている");
}

/// 格子の外 (ストリップの上) では、カーソルに付くゴーストだけが出て、離しても何も起きない。
#[test]
fn 置けない所ではゴーストがカーソルに付くだけ() {
    let mut g = Grid::open();
    let before = g.cells();
    let to = (g.origin.0 + 200.0, g.buttons_y() + 120.0);
    g.press(g.at(1, 0, 40.0), Modifiers::default());
    let scene = g.hold(to, Modifiers::default());
    let ghosts = g.ghosts(&scene, false);
    assert!(matches!(ghosts[..], [r] if r.contains(to.0, to.1)), "{ghosts:?}");
    g.release(to);
    assert_eq!(g.cells(), before);
    assert!(g.app.cur.selection.selected_launcher_cells.is_empty(), "運んだものは選ばない");
}

/// Mixer のセルは、アレンジのレーンと、ランチャー帯のセルへも運べる (掴みは面をまたいで 1 つ)。
#[test]
fn 格子のセルをアレンジと帯へ運ぶ() {
    let mut g = Grid::open();
    g.app.cur.view.look.launcher_layout = common::model::LauncherLayout::Both;
    let y = g.arranger_y("T1");
    let pane = g.app.cur.peph.launcher_pane_rect;
    let to = (pane.x + pane.w + 40.0, y);
    g.press(g.at(1, 0, 40.0), Modifiers::default());
    let scene = g.hold(to, Modifiers::default());
    assert_eq!(g.ghosts(&scene, false).len(), 1);
    g.release(to);
    let song = g.app.cur.song_doc.song();
    assert_eq!((song.tracks[0].clips.len(), g.cells()), (1, cells(&[(3, 1, "Dark")])));

    // 帯の 1 列目 (停止列の右)。
    let to = (pane.x + 60.0, y);
    g.press(g.at(2, 1, 40.0), Modifiers::default());
    g.hold(to, Modifiers::default());
    g.release(to);
    assert_eq!(g.cells(), cells(&[(1, 0, "Dark")]));

    // 帯から格子へ。
    g.press(to, Modifiers::default());
    let to = g.at(3, 2, 40.0);
    g.hold(to, Modifiers::default());
    g.release(to);
    assert_eq!(g.cells(), cells(&[(4, 2, "Dark")]));
}

/// アレンジの空きをクリックすると、ランチャーの選択 (シーンもセルも) は外れ、続く Ctrl+A はアレンジの全選択になる。
#[test]
fn アレンジの空きのクリックでランチャーの選択は外れる() {
    for scenes in [true, false] {
        let mut g = Grid::open();
        if scenes {
            g.click(g.head(1), Modifiers::default());
        } else {
            g.select_both();
        }
        g.app.cur.view.look.launcher_layout = common::model::LauncherLayout::Both;
        // 全選択の相手になるアレンジのクリップ (T2 に 1 つ)。
        g.app.edit_song(|song| {
            let clip = song.tracks[1].session_clips.first().or(song.tracks[2].session_clips.first()).expect("セル").clip.clone();
            song.place_clip(2, common::model::Clip { id: 0, start_beat: 0.0, ..clip });
        });
        let y = g.arranger_y("T1");
        let pane = g.app.cur.peph.launcher_pane_rect;
        let empty = (pane.x + pane.w + 40.0, y);
        g.click(empty, Modifiers::default());
        let selection = &g.app.cur.selection;
        assert!(selection.selected_scene_ids.is_empty() && selection.selected_launcher_cells.is_empty());
        g.key_at(empty, PhysicalKey::Delete, Modifiers::default());
        g.key_at(empty, PhysicalKey::Char('A'), CTRL);
        assert!(g.app.cur.selection.selected_scene_ids.is_empty() && g.app.cur.selection.time.is_some(), "アレンジの全選択");
        g.key_at(empty, PhysicalKey::Delete, Modifiers::default());
        assert_eq!(g.scene_ids(), [1, 2, 3]);
        assert!(!g.cells().is_empty(), "セルは残る");
        assert!(g.app.cur.song_doc.song().tracks[1].clips.is_empty(), "消えるのはアレンジのクリップ");
    }
}

/// 選択が空でも、ポインタが見出しの上なら Ctrl+A は全部のシーン。複製を取り消したら、消えたシーンは選択に残らない。
#[test]
fn 見出しの上の全選択と複製の取り消し() {
    let mut g = Grid::open();
    let head = g.head(1);
    g.click(head, Modifiers::default());
    g.key_at(head, PhysicalKey::Delete, Modifiers::default());
    assert_eq!(g.scene_ids(), [1, 3]);
    g.key_at(head, PhysicalKey::Char('A'), CTRL);
    assert_eq!(g.app.cur.selection.selected_scene_ids, [1, 3], "消した直後");
    g.key_at(head, PhysicalKey::Escape, Modifiers::default());
    g.key_at(head, PhysicalKey::Char('A'), CTRL);
    assert_eq!(g.app.cur.selection.selected_scene_ids, [1, 3], "Esc の後");

    let duplicate = LauncherEvent::DuplicateScenes { scene_ids: vec![1], unique: false };
    g.app.handle_event(daw_gui::app::AppEvent::Launcher(duplicate));
    assert_eq!(g.app.cur.selection.selected_scene_ids.len(), 1);
    g.app.handle_event(daw_gui::app::AppEvent::Undo);
    assert_eq!(g.app.cur.selection.selected_scene_ids, [0_u32; 0]);
}

/// セルを選んだままそのシーンの見出しを動かすと、焦点もセルに付いて行く (Enter は空きになった元の位置の行を止めない)。
#[test]
fn 見出しを動かすと焦点も付いて行く() {
    let mut g = Grid::open();
    g.click(g.at(1, 0, 40.0), Modifiers::default());
    let cell = g.app.cur.selection.selected_launcher_cells.clone();
    assert_eq!(cell.len(), 1);
    let below = g.head(2);
    g.carry(g.head(0), (below.0, below.1 + CELL_H * 0.4));
    assert_eq!(g.scene_ids(), [2, 3, 1]);
    assert_eq!(g.app.cur.launcher.focus.map(|f| f.scene_index), Some(2));
    g.key_at((1.0, 1.0), PhysicalKey::Enter, Modifiers::default());
    assert_eq!(g.sent(), [], "行を止めない");
    assert!(matches!(g.playback(1), RowPlayback::Launcher { .. }), "{:?}", g.playback(1));
}

/// 段が上へ伸びられないときの帯のダブルクリックは、開いた格子のセルに当たらない。その後のクリックは普通に効く。
#[test]
fn 帯のダブルクリックは格子に当たらない() {
    let mut g = Grid::open();
    g.app.cur.view.look.panels.arrangement_collapsed = true;
    let strip = strip_tops(&g.frame(PointerFrame::default()))[0];
    let top = strip.1 - mixer_launcher::head_height(&g.app);
    for dx in [10.0, 50.0] {
        g.app.cur.view.look.mixer_launcher_open = false;
        g.frame(PointerFrame::default());
        let pos = (strip.0 + dx, top + BAND_H * 0.5);
        g.click(pos, Modifiers::default());
        assert!(g.app.cur.view.look.mixer_launcher_open, "前提: 帯で開く");
        g.click(pos, Modifiers::default());
        assert_eq!((g.sent(), g.app.cur.launcher.focus), (vec![], None), "2 回目");
        assert!(g.app.cur.song_doc.song().tracks[0].session_clips.is_empty());
    }
    g.click((strip.0 + 10.0, top + CELL_H * 1.5), Modifiers::default());
    assert_eq!(g.sent(), [(1, false)], "その後は止まる");

    // 閉じる向き: 2 回目は、上がってきたストリップのどこにも当たらない。
    #[allow(clippy::cast_precision_loss)]
    for rows in 1..=8 {
        for dx in [10.0, 30.0, 60.0] {
            g.app.cur.view.look.mixer_launcher_open = true;
            g.app.ui_prefs.mixer_launcher_rows = rows;
            let strip = strip_tops(&g.frame(PointerFrame::default()))[0];
            let pos = (strip.0 + dx, strip.1 - BAND_H * 0.5);
            let before = (g.app.cur.song_doc.song().clone(), g.app.cur.selection.clone());
            g.click(pos, Modifiers::default());
            assert!(!g.app.cur.view.look.mixer_launcher_open, "前提: 帯で閉じる");
            g.click(pos, Modifiers::default());
            assert_eq!((g.app.cur.song_doc.song(), &g.app.cur.selection), (&before.0, &before.1), "{rows} 行 {dx}");
            assert!(g.app.cur.peph.inline_rename.is_none(), "{rows} 行 {dx}");
            // その後のクリックは普通に効く (名前 = 選択)。
            g.frame(PointerFrame { pos: Some((1.0, 1.0)), ..PointerFrame::default() });
        }
    }
}

/// シーンを消して取り消すと、焦点は元のセルに戻る (Enter が隣の空セルの行を止めない)。
#[test]
fn シーンの削除の取り消しで焦点も戻る() {
    let mut g = Grid::open();
    g.click(g.at(2, 1, 40.0), Modifiers::default());
    let delete = LauncherEvent::DeleteScenes(vec![1]);
    g.app.handle_event(daw_gui::app::AppEvent::Launcher(delete));
    assert_eq!(g.app.cur.launcher.focus.map(|f| f.scene_index), Some(0));
    g.app.handle_event(daw_gui::app::AppEvent::Undo);
    assert_eq!(g.app.launcher_focus().map(|f| f.scene_index), Some(1));
    g.key_at((1.0, 1.0), PhysicalKey::Enter, Modifiers::default());
    assert!(matches!(g.playback(2), RowPlayback::Launcher { .. }), "{:?}", g.playback(2));
}

/// アレンジのクリップを選ぶか範囲を引くと、シーンの選択は外れる。
#[test]
fn アレンジを選ぶとシーンの選択は外れる() {
    for drag in [false, true] {
        let mut g = Grid::open();
        let (x, y) = with_arranger_clips(&mut g);
        g.click(g.head(1), Modifiers::default());
        assert_eq!(g.app.cur.selection.selected_scene_ids.len(), 1);
        if drag {
            // クリップの頭を避けて、下の方を引く。
            g.carry((x + 20.0, y + 12.0), (x + 420.0, y + 12.0));
        } else {
            g.click((x + 20.0, y), Modifiers::default());
        }
        assert!(g.app.cur.selection.time.is_some(), "前提: アレンジを選んだ (範囲を引く: {drag})");
        assert_eq!(g.app.cur.selection.selected_scene_ids, [0_u32; 0], "範囲を引く: {drag}");
    }
}

/// まとめて運ぶとき、行き先が無くて残るセルの場所には、一緒に運んだ別のセルを置かない (置くと残ったセルが消える)。
/// 運べる分だけが動き、ゴーストもその分だけ出る。
#[test]
fn 残るセルの場所には置かない() {
    for (modifiers, moved) in [(Modifiers::default(), true), (CTRL, false)] {
        let mut g = Grid::open();
        g.app.edit_song(|song| {
            let bright = song.tracks[1].session_clips[0].clone();
            song.tracks[3].put_session_clip(common::model::SessionClip { scene_id: 2, ..bright });
        });
        let before = cells(&[(2, 0, "Bright"), (3, 1, "Dark"), (4, 1, "Bright")]);
        assert_eq!(g.cells(), before);
        g.select_both();
        g.click(g.at(3, 1, 40.0), CTRL);
        // 1 列右へ: 右端 (T4) は行き先が無く、T3 はその場所に当たる。動けるのは T2 だけ。
        g.press(g.at(2, 1, 40.0), Modifiers::default());
        let to = g.at(3, 1, 40.0);
        let scene = g.hold(to, modifiers);
        assert_eq!(g.ghosts(&scene, !moved).len(), 1);
        g.release(to);
        let mut want = before;
        want[0] = (3, 0, "Bright".into());
        if !moved {
            want.insert(0, (2, 0, "Bright".into()));
        }
        assert_eq!(g.cells(), want);
    }
}

/// アレンジのグループの行には置けない (鳴らないクリップになる)。セルは元の所に残る。
#[test]
fn グループの行へは運べない() {
    let mut g = Grid::open();
    g.app.edit_song(|song| song.track_by_id_mut(2).unwrap().parent_group_id = Some(1));
    let before = g.cells();
    g.app.cur.view.look.launcher_layout = common::model::LauncherLayout::Both;
    let y = g.arranger_y("T1");
    let pane = g.app.cur.peph.launcher_pane_rect;
    let to = (pane.x + pane.w + 40.0, y);
    g.press(g.at(2, 1, 40.0), Modifiers::default());
    let scene = g.hold(to, Modifiers::default());
    assert!(matches!(g.ghosts(&scene, false)[..], [r] if r.w < 80.0), "カーソルに付くだけ");
    g.release(to);
    assert_eq!(g.cells(), before);
    assert!(g.app.cur.song_doc.song().tracks.iter().all(|t| t.clips.is_empty()));
}

/// 運んでいる間にアレンジも Mixer も画面から消えても、離せば (Esc でも) 掴みは終わる。
#[test]
fn 面が消えても掴みは終わる() {
    for esc in [false, true] {
        let mut g = Grid::open();
        let panels = &mut g.app.cur.view.look.panels;
        (panels.arrangement_collapsed, panels.editor_open) = (true, true);
        g.frame(PointerFrame::default());
        let strip = strip_tops(&g.frame(PointerFrame::default()))[0];
        let from = (strip.0 + 80.0 + 40.0, strip.1 - mixer_launcher::head_height(&g.app) + CELL_H * 0.5);
        g.press(from, Modifiers::default());
        let to = (from.0 + 30.0, from.1 + 30.0);
        g.hold(to, Modifiers::default());
        g.app.cur.view.look.panels.mixer_open = false;
        let scene = g.hold(to, Modifiers::default());
        assert_eq!(g.ghosts(&scene, false).len(), 1, "前提: 運んでいる");
        let scene = if esc {
            let key = KeyEvent { physical_key: PhysicalKey::Escape, state: ElementState::Pressed, repeat: false, text: None };
            let pointer = PointerFrame { pos: Some(to), primary_pressed: true, ..PointerFrame::default() };
            g.input(FrameInput { pointer, keyboard: vec![key], ..FrameInput::default() })
        } else {
            g.release(to);
            g.frame(PointerFrame { pos: Some(to), ..PointerFrame::default() })
        };
        assert!(g.ghosts(&scene, false).is_empty(), "Esc: {esc}");
    }
}

impl Grid {
    /// 長さ 1 秒の WAV を `pos` に落とす。
    fn drop_wav(&mut self, dir: &std::path::Path, pos: (f32, f32)) {
        let path = dir.join("loop.wav");
        let spec = hound::WavSpec { channels: 1, sample_rate: 48_000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
        let mut wav = hound::WavWriter::create(&path, spec).unwrap();
        (0..48_000).for_each(|i| wav.write_sample((i % 100) as i16).unwrap());
        wav.finalize().unwrap();
        self.app.cur.song_doc.file_path = Some(dir.join("proj.daw"));
        self.input(FrameInput {
            file_drop: Some(daw_ui_core::DroppedFiles { paths: vec![path], position: pos }),
            ..FrameInput::default()
        });
    }

    /// 札 `kind` の `payload` を運んでいる 1 フレーム。
    fn hold_payload<T: std::any::Any + Send + Sync>(&mut self, kind: &'static str, payload: T, pos: (f32, f32)) -> Scene {
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: W, height: H };
        let pointer = PointerFrame { pos: Some(pos), primary_pressed: true, ..PointerFrame::default() };
        self.host.frame(&mut self.app, &mut scene, screen, FrameInput { pointer, ..FrameInput::default() }, |app, ui| {
            ui.begin_drag(kind, payload);
            daw_gui::view::root::build_root(app, ui, screen);
        });
        scene
    }

    fn track_names(&self) -> Vec<String> {
        self.app.cur.song_doc.song().tracks.iter().map(|t| t.name.clone()).collect()
    }

    /// 入る境目の縦線の中心 x。
    fn insert_lines(&self, scene: &Scene) -> Vec<f32> {
        let fill = self.app.theme.core.accent_line_on(self.app.theme.core.panel);
        scene.iter_rects().filter(|r| r.fill == fill && r.rect.w == 3.0 && r.rect.h > 100.0).map(|r| r.rect.x + 1.5).collect()
    }
}

/// ファイルは、格子のセルならその行のセルに、列と列の間・最後の列の右なら新しいトラックのセルになる。フェーダーの上・
/// グループの列・ボタンの段では何も起きない。曲の長さは伸びない。
#[test]
fn ファイルを格子に落とす() {
    // (落とす点, 入るトラックの位置, 新しいトラックか, シーン)。
    type Case = (fn(&Grid) -> (f32, f32), Option<(usize, bool, usize)>);
    let cases: [Case; 7] = [
        (|g| g.at(3, 2, 40.0), Some((3, false, 2))),
        (|g| g.at(3, 5, 40.0), Some((3, false, 5))),
        (|g| (g.at(1, 0, 0.0).0 + 84.0 - 80.0 - 2.0, g.at(1, 1, 0.0).1), Some((1, true, 1))),
        (|g| (g.scene_x - 30.0, g.at(0, 1, 0.0).1), Some((4, true, 1))),
        (|g| (g.at(3, 0, 40.0).0, g.buttons_y()), None),
        (|g| (g.at(3, 0, 40.0).0, g.buttons_y() + 200.0), None),
        (|g| g.head(1), None),
    ];
    for (i, (pos, want)) in cases.into_iter().enumerate() {
        let dir = tempfile::tempdir().unwrap();
        let mut g = Grid::open();
        let pos = pos(&g);
        g.drop_wav(dir.path(), pos);
        let song = g.app.cur.song_doc.song();
        let audio = |c: &common::model::SessionClip| matches!(song.clip_contents[&c.clip.content_id], common::model::ClipContent::Audio(_));
        let landed = song.tracks.iter().enumerate().find_map(|(t, track)| {
            let cell = track.session_clips.iter().find(|c| audio(c))?;
            Some((t, song.tracks.len() == 5, song.scene_index(cell.scene_id).unwrap()))
        });
        assert_eq!(landed, want, "{i}: {pos:?} {}", g.app.ui_ephemeral.status_message);
        assert_eq!(song.length_beats, 32.0);
        assert!(song.tracks.iter().all(|t| t.clips.is_empty()), "アレンジには置かない");
        assert!(want.is_some() || song.tracks.len() == 4);
    }
    let dir = tempfile::tempdir().unwrap();
    let mut g = Grid::open();
    g.app.edit_song(|song| song.track_by_id_mut(2).unwrap().parent_group_id = Some(1));
    let before = g.app.cur.song_doc.song().clone();
    g.drop_wav(dir.path(), g.at(0, 0, 40.0));
    assert_eq!(*g.app.cur.song_doc.song(), before, "グループの列");
}

/// MIDI Capture の範囲も同じ所へ落ちる。列の間へ運んでいる間は、並べ替えと同じ縦線が出る。
#[test]
fn 弾いた音の範囲を格子に落とす() {
    use daw_gui::state::midi_capture::{MIDI_CAPTURE_DRAG_KIND, MidiCaptureDragPayload};
    for between in [false, true] {
        let mut g = Grid::open();
        let now = g.app.midi_capture.now_ns();
        g.app.midi_capture.note_on(now - 2_000_000_000, 0, 60, 100, None);
        g.app.midi_capture.note_off(now - 1_500_000_000, 0, 60, None);
        let payload = MidiCaptureDragPayload { start_ns: now - 2_000_000_000, end_ns: now };
        let (x, y) = g.at(1, 2, 0.0);
        let to = if between { (x + 2.0, y) } else { (x + 40.0, y) };
        let scene = g.hold_payload(MIDI_CAPTURE_DRAG_KIND, payload, to);
        assert_eq!(g.insert_lines(&scene).len(), usize::from(between));
        g.release(to);
        let song = g.app.cur.song_doc.song();
        assert_eq!(song.tracks.len(), if between { 5 } else { 4 }, "{}", g.app.ui_ephemeral.status_message);
        let cell = song.tracks[1].session_clip(3).expect("3 行目のセル");
        assert!(cell.clip.length_beats > 0.0 && song.length_beats == 32.0);
    }
}

/// 別のタブから運んだセルは、ゴーストの出たセルに独立した写しで入る。トラックは指した列の左 (フェーダーの上でも)、
/// 最後の列の右なら末尾に入る。
#[test]
fn 別のタブから運んで格子に落とす() {
    use daw_gui::app_types::{PROJECT_XFER_DRAG_KIND, ProjectTransferPayload};
    let payload = |json: &str| {
        let mut envelope = daw_gui::clipboard::ClipboardEnvelope::from_json(json).expect("写し");
        envelope.source_project_id = u64::MAX;
        ProjectTransferPayload::new(envelope)
    };
    let mut g = Grid::open();
    g.select_both();
    let (json, _) = g.app.copy_launcher_cells_clip().expect("コピーできる");
    let to = g.at(2, 2, 40.0);
    let scene = g.hold_payload(PROJECT_XFER_DRAG_KIND, payload(&json), to);
    assert_eq!(independent_ghosts(&g, &scene), 2);
    g.release(to);
    assert_eq!(g.cells(), cells(&[(2, 0, "Bright"), (3, 1, "Dark"), (3, 2, "Bright"), (4, 3, "Dark")]));
    let song = g.app.cur.song_doc.song();
    let bright: Vec<u32> = song.tracks[1..3].iter().filter_map(|t| t.session_clips.iter().find(|c| song.clip_content_names[&c.clip.content_id] == "Bright")).map(|c| c.clip.content_id).collect();
    assert_ne!(bright[0], bright[1], "独立した写し");

    // フェーダーの上では、セルは何も起きない。
    let before = g.cells();
    let fader = (to.0, g.buttons_y() + 200.0);
    g.hold_payload(PROJECT_XFER_DRAG_KIND, payload(&json), fader);
    g.release(fader);
    assert_eq!(g.cells(), before);

    for (pos, at) in [(fader, 2), ((g.at(1, 0, 40.0).0, g.at(1, 0, 40.0).1), 1), ((g.scene_x - 30.0, fader.1), 4)] {
        let mut g = Grid::open();
        g.app.copy_tracks(vec![3]);
        let json = g.app.ui_ephemeral.pending_clipboard_write.take().expect("写し");
        let scene = g.hold_payload(PROJECT_XFER_DRAG_KIND, payload(&json), pos);
        assert_eq!(g.insert_lines(&scene).len(), 1);
        g.release(pos);
        let names = g.track_names();
        assert_eq!(names.len(), 5);
        let mut rest = names.clone();
        rest.remove(at);
        assert_eq!(rest, ["T1", "T2", "T3", "T4"], "{at} の位置に入る: {names:?}");
    }
}

/// 別のタブから運ぶ 2 トラック分のセルは、相手がオートメーションのレーンを開いていても、隣のトラックに入る (レーンを行に
/// 数えない)。最後の列の右では、要る本数の新しいトラックになる。どちらもゴーストの出た通りに落ち、取り消しは 1 回。
#[test]
fn 別のタブの複数トラックのセルを落とす() {
    use daw_gui::app_types::{PROJECT_XFER_DRAG_KIND, ProjectTransferPayload};
    enum To {
        Mixer,
        Band,
        PastLast,
    }
    for to in [To::Mixer, To::Band, To::PastLast] {
        let mut g = Grid::open();
        g.select_both();
        let (json, _) = g.app.copy_launcher_cells_clip().expect("コピーできる");
        let mut envelope = daw_gui::clipboard::ClipboardEnvelope::from_json(&json).expect("写し");
        envelope.source_project_id = u64::MAX;
        let lane = serde_json::json!({ "id": 1, "target": { "TrackBuiltin": "Volume" }, "default_value": 1.0 });
        g.app.edit_song(|song| song.track_by_id_mut(1).unwrap().automation_lanes.push(serde_json::from_value(lane).unwrap()));
        g.app.cur.view.look.expanded_automation_tracks.insert(1);
        g.app.cur.view.look.launcher_layout = common::model::LauncherLayout::Both;
        let y = g.arranger_y("T1");
        let grid = g.app.cur.peph.launcher_pane_rect;
        let original = cells(&[(2, 0, "Bright"), (3, 1, "Dark")]);
        let (pos, added) = match to {
            To::Mixer => (g.at(0, 2, 40.0), [(1, 2, "Bright"), (2, 3, "Dark")]),
            To::Band => ((grid.x + 40.0, y), [(1, 0, "Bright"), (2, 1, "Dark")]),
            To::PastLast => ((g.scene_x - 100.0, g.at(0, 2, 0.0).1), [(5, 2, "Bright"), (6, 3, "Dark")]),
        };
        let payload = ProjectTransferPayload::new(envelope);
        let scene = g.hold_payload(PROJECT_XFER_DRAG_KIND, payload, pos);
        assert_eq!(independent_ghosts(&g, &scene), 2);
        g.release(pos);
        let mut want = [original.clone(), cells(&added)].concat();
        want.sort();
        assert_eq!(g.cells(), want);
        g.app.handle_event(daw_gui::app::AppEvent::Undo);
        assert_eq!((g.cells(), g.track_names().len()), (original, 4));
    }
}

/// 独立した写しのゴーストの数。
fn independent_ghosts(g: &Grid, scene: &Scene) -> usize {
    let s = daw_gui::widgets::arrangement::ArrangementStyle::from_theme(&g.app.theme);
    scene.iter_rects().filter(|r| r.border == s.clip_clone_indep_border && r.fill.a > 0.0 && r.fill.a < 1.0).count()
}

/// アレンジのクリップを T1 の拍 0 / 4 と T2 の拍 0 に置き、T1 の Volume レーンにもクリップを 1 つ置いて、全部を見せる。
/// 戻り値 = アレンジの拍 0 の x と、T1 の行の y。
fn with_arranger_clips(g: &mut Grid) -> (f32, f32) {
    g.app.edit_song(|song| {
        for (track, start_beat, content_id) in [(1, 0.0, 1), (1, 4.0, 2), (2, 0.0, 1)] {
            song.place_clip(track, common::model::Clip { id: 0, start_beat, length_beats: 4.0, content_id, ..Default::default() });
        }
    });
    g.app.cur.view.look.launcher_layout = common::model::LauncherLayout::Both;
    let y = g.arranger_y("T1");
    let pane = g.app.cur.peph.launcher_pane_rect;
    (pane.x + pane.w, y)
}

/// アレンジのクリップは Mixer の格子へ運べる。同じトラックの分は次のシーンへ並び、隣のトラックの分は、レーンが開いていても
/// 隣の列へ入る。運ぶ間はゴーストが出て、アレンジの側には出ない。
#[test]
fn アレンジのクリップを格子へ運ぶ() {
    for (modifiers, left) in [(Modifiers::default(), 0), (CTRL, 3)] {
        let mut g = Grid::open();
        let (x, y) = with_arranger_clips(&mut g);
        let lane = serde_json::json!({ "id": 1, "target": { "TrackBuiltin": "Volume" }, "default_value": 1.0 });
        g.app.edit_song(|song| song.track_by_id_mut(1).unwrap().automation_lanes.push(serde_json::from_value(lane).unwrap()));
        g.app.cur.view.look.expanded_automation_tracks.insert(1);
        g.key_at((x + 200.0, y), PhysicalKey::Char('A'), CTRL);
        assert!(g.app.cur.selection.time.is_some(), "前提: 全部選んだ");
        let before = g.app.cur.song_doc.song().clone();
        g.press((x + 20.0, y), Modifiers::default());
        // T1 のレーンの列の分 (50px) だけ右の T3。
        let to = (g.at(2, 2, 60.0).0 + 50.0, g.at(2, 2, 60.0).1);
        let scene = g.hold(to, modifiers);
        assert_eq!(g.ghosts(&scene, modifiers.ctrl).len(), 3);
        g.release(to);
        let mut want = cells(&[(2, 0, "Bright"), (3, 1, "Dark"), (3, 2, "Bright"), (3, 3, "Dark"), (4, 2, "Bright")]);
        want.sort();
        assert_eq!(g.cells(), want);
        let clips = |song: &common::model::Song| song.tracks.iter().map(|t| t.clips.len()).sum::<usize>();
        assert_eq!(clips(g.app.cur.song_doc.song()), left);
        g.app.handle_event(daw_gui::app::AppEvent::Undo);
        assert_eq!((g.cells().len(), clips(g.app.cur.song_doc.song())), (2, clips(&before)));
    }
}

/// クリップをフェーダーやボタンの段で離しても、何も起きない (§8 の 6)。運ぶ間の印も出さず、取り消しにも残らない。
#[test]
fn アレンジのクリップを格子の外で離しても何も起きない() {
    for modifiers in [Modifiers::default(), CTRL] {
        for dy in [0.0, 200.0] {
            let mut g = Grid::open();
            let (x, y) = with_arranger_clips(&mut g);
            let before = g.app.cur.song_doc.song().clone();
            let undo = g.app.cur.song_doc.can_undo();
            let to = (g.at(2, 0, 40.0).0, g.buttons_y() + dy);
            g.press((x + 20.0, y), Modifiers::default());
            let scene = g.hold(to, modifiers);
            assert!(g.ghosts(&scene, modifiers.ctrl).is_empty());
            g.release(to);
            assert_eq!(*g.app.cur.song_doc.song(), before, "{modifiers:?} {dy}");
            assert_eq!(g.app.cur.song_doc.can_undo(), undo);
        }
    }
}

/// シーンの見出しは、帯で掴んで Mixer で並べ替えても、その逆でもよい。
#[test]
fn 見出しは面をまたいで並べ替える() {
    for from_band in [true, false] {
        let mut g = Grid::open();
        let look = &mut g.app.cur.view.look;
        (look.launcher_layout, look.launcher_width, look.launcher_scene_col_w) = (common::model::LauncherLayout::Both, 400.0, 80.0);
        g.frame(PointerFrame::default());
        let pane = g.app.cur.peph.launcher_pane_rect;
        // 帯の 1 番目と、3 番目の右の端の見出し (停止列の右から)。
        let band = |col: f32| (pane.x + 40.0 + 80.0 * col, pane.y + 8.0);
        let below = g.head(2);
        let (from, to) = if from_band { (band(0.5), (below.0, below.1 + CELL_H * 0.4)) } else { (g.head(0), band(2.9)) };
        g.carry(from, to);
        assert_eq!(g.scene_ids(), [2, 3, 1], "帯から: {from_band}");
    }
}

/// レーンを開いたトラックと隣のトラックのセルを一緒に運んでも、隣どうしのまま動く。
#[test]
fn レーンを開いていても隣のトラックへ運ぶ() {
    let mut g = Grid::open();
    g.select_both();
    let lane = serde_json::json!({ "id": 1, "target": { "TrackBuiltin": "Volume" }, "default_value": 1.0 });
    g.app.edit_song(|song| song.track_by_id_mut(2).unwrap().automation_lanes.push(serde_json::from_value(lane).unwrap()));
    g.app.cur.view.look.expanded_automation_tracks.insert(2);
    g.frame(PointerFrame::default());
    let to = g.at(0, 0, 40.0);
    g.press(g.at(1, 0, 40.0), Modifiers::default());
    g.hold(to, Modifiers::default());
    g.release(to);
    assert_eq!(g.cells(), cells(&[(1, 0, "Bright"), (2, 1, "Dark")]));
}

/// Mixer のセルを、タブの上に留まるか Ctrl+Tab で別のタブへ運ぶ。アレンジを畳んでいても効き、掴んだセルがポインタの所へ
/// 入る。レーンを開いていても、隣のトラックのセルは隣へ入る。元のタブは変わらない。
#[test]
fn 格子のセルを別のタブへ運ぶ() {
    use daw_gui::event_tabs::TabEvent;
    for (collapsed, by_key) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut g = Grid::open();
        let source = g.app.pk();
        let look = g.app.cur.view.look.clone();
        g.app.handle_event(AppEvent::Tab(TabEvent::New));
        let target = g.app.pk();
        assert_ne!(source, target, "前提: 新しいタブ");
        g.app.cur.view.look = look;
        g.app.edit_song(|song| {
            let track = song.tracks[0].clone();
            song.tracks = (1..=4).map(|id| common::model::Track { id, name: format!("N{id}"), ..track.clone() }).collect();
            song.ids.next_track_id = 5;
        });
        g.app.handle_event(AppEvent::Tab(TabEvent::Switch(source)));
        g.app.cur.view.look.panels.arrangement_collapsed = collapsed;
        // タブの帯が出て、段の位置が変わっている。
        let relocate = |g: &mut Grid| {
            let strips = strip_tops(&g.frame(PointerFrame::default()));
            #[allow(clippy::cast_precision_loss)]
            let grid_h = DEFAULT_ROWS as f32 * CELL_H;
            g.origin = (strips[0].0, strips[0].1 - HEAD_H - grid_h);
        };
        relocate(&mut g);
        g.select_both();
        let lane = serde_json::json!({ "id": 1, "target": { "TrackBuiltin": "Volume" }, "default_value": 1.0 });
        g.app.edit_song(|song| song.track_by_id_mut(2).unwrap().automation_lanes.push(serde_json::from_value(lane).unwrap()));
        g.app.cur.view.look.expanded_automation_tracks.insert(2);
        g.frame(PointerFrame::default());
        let before = g.cells();
        // T3 のセル "Dark" (2 つ目) を掴む。T2 のレーンの列の分だけ右。
        let from = (g.at(2, 1, 40.0).0 + 50.0, g.at(2, 1, 40.0).1);
        g.press(from, Modifiers::default());
        g.hold((from.0 + 20.0, from.1), Modifiers::default());
        let screen = daw_ui_renderer::Rect { x: 0.0, y: daw_gui::view::root::MENU_H, w: W as f32, h: daw_gui::view::tab_strip::TAB_H };
        let tab = daw_gui::view::tab_strip::layout(&g.app, screen).into_iter().find(|(k, _)| *k == target).unwrap().1;
        let over_tab = (tab.x + 30.0, tab.y + 10.0);
        let mut hover = from;
        if by_key {
            let pointer = PointerFrame { pos: Some(from), primary_pressed: true, modifiers: CTRL, ..PointerFrame::default() };
            let key = KeyEvent { physical_key: PhysicalKey::Tab, state: ElementState::Pressed, repeat: false, text: None };
            g.input(FrameInput { pointer, keyboard: vec![key], ..FrameInput::default() });
        } else {
            hover = over_tab;
            g.hold(over_tab, Modifiers::default());
            assert_eq!(g.app.pk(), source, "乗っただけでは切り替わらない");
            g.app.ui_ephemeral.frame_now += std::time::Duration::from_millis(600);
        }
        g.hold(hover, Modifiers::default());
        g.hold(hover, Modifiers::default());
        assert_eq!(g.app.pk(), target, "畳む {collapsed} / キー {by_key}");
        // 切り替えた先の格子。掴んだ "Dark" を N3 のシーン 3 へ。
        let strips = strip_tops(&g.hold(hover, Modifiers::default()));
        g.origin.1 = strips[0].1 - HEAD_H - DEFAULT_ROWS as f32 * CELL_H;
        let to = g.at(2, 2, 40.0);
        let scene = g.hold(to, Modifiers::default());
        assert_eq!(independent_ghosts(&g, &scene), 2);
        g.release(to);
        assert_eq!(g.cells(), cells(&[(2, 1, "Bright"), (3, 2, "Dark")]), "畳む {collapsed} / キー {by_key}");
        g.app.handle_event(AppEvent::Tab(TabEvent::Switch(source)));
        assert_eq!(g.cells(), before, "元のタブはそのまま");
    }
}

/// 浮かぶ窓の上では、裏の格子にゴーストを出さず、離しても落ちない。
#[test]
fn 浮かぶ窓の上では裏の格子に落ちない() {
    let mut g = Grid::open();
    let before = g.cells();
    let to = g.at(3, 2, 40.0);
    g.press(g.at(1, 0, 40.0), Modifiers::default());
    let scene = g.hold(to, Modifiers::default());
    assert_eq!(g.ghosts(&scene, false).len(), 1, "前提: 窓が無ければ出る");
    g.app.ui_prefs.settings_open = true;
    // 設定の窓は画面の中央。格子のうち窓に隠れる所を探す。
    let hidden = (0..4).flat_map(|c| (0..DEFAULT_ROWS as usize).map(move |r| (c, r))).find_map(|(c, r)| {
        let pos = g.at(c, r, 40.0);
        let scene = g.hold(pos, Modifiers::default());
        g.ghosts(&scene, false).is_empty().then_some(pos)
    });
    let hidden = hidden.expect("窓に隠れる所");
    g.release(hidden);
    assert_eq!(g.cells(), before);
}

/// まとめセルを掴むと、受け持つ子のセルを全部、それぞれの行のまま運ぶ (畳んで見えない子の分も)。格子の中なら別のシーンへ、
/// アレンジなら、グループの行の上で離しても子の行へ置く。帯と Mixer で同じ。動かさなければ位置を選ぶだけ。
#[test]
fn まとめセルで子のセルをまとめて運ぶ() {
    for (collapsed, band) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut g = Grid::open();
        g.app.edit_song(|song| {
            for id in [2, 3] {
                song.track_by_id_mut(id).unwrap().parent_group_id = Some(1);
            }
            // 子のセルと、グループになる前から同じ列に残っている (見えず、鳴らない) グループ自身のセル。
            for id in [2, 1] {
                let clip = common::model::Clip { id: 9, content_id: 2, length_beats: 4.0, ..common::model::Clip::default() };
                let launch = common::model::LaunchSettings::default();
                song.track_by_id_mut(id).unwrap().put_session_clip(common::model::SessionClip { scene_id: 2, clip, launch });
            }
        });
        if collapsed {
            g.app.cur.view.look.collapsed_groups.insert(1);
        }
        g.app.cur.view.look.launcher_layout = common::model::LauncherLayout::Both;
        g.app.cur.view.look.arrange_track_row_h = 24.0; // 子の行まで見えるように
        let y = g.arranger_y("T1");
        let pane = g.app.cur.peph.launcher_pane_rect;
        let band_x = pane.x + 60.0;
        let col_w = 96.0; // 既定の列幅
        let group_at = |g: &Grid, scene: usize| if band { (band_x + scene as f32 * col_w, y) } else { g.at(0, scene, 40.0) };
        let case = format!("畳む = {collapsed}, 帯 = {band}");

        let from = group_at(&g, 1);
        g.press(from, Modifiers::default());
        g.release(from);
        assert_eq!(g.app.launcher_focus(), Some(LauncherFocus { row: LauncherRow::Track(1), scene_index: 1 }), "{case}");
        assert!(g.app.cur.selection.selected_launcher_cells.is_empty(), "{case}");

        let to = group_at(&g, 2);
        g.press(from, Modifiers::default());
        let scene = g.hold(to, Modifiers::default());
        assert_eq!(g.ghosts(&scene, false).len(), if collapsed { 1 } else { 3 }, "{case}: グループの行と、見えている子の行");
        g.release(to);
        assert_eq!(g.cells(), cells(&[(1, 1, "Dark"), (2, 0, "Bright"), (2, 2, "Dark"), (3, 2, "Dark")]), "{case}");
        assert_eq!(g.app.launcher_focus(), Some(LauncherFocus { row: LauncherRow::Track(1), scene_index: 2 }), "{case}");
        assert!(g.app.cur.selection.selected_launcher_cells.is_empty(), "{case}: 見えない子のセルは選ばない");

        let lane = (pane.x + pane.w + 40.0, y);
        g.press(to, Modifiers::default());
        g.hold(lane, CTRL);
        g.release(lane);
        assert_eq!(g.cells().len(), 4, "{case}: Ctrl なら元のセルは残る");
        let song = g.app.cur.song_doc.song();
        let clips: Vec<(u32, usize)> = song.tracks.iter().map(|t| (t.id, t.clips.len())).collect();
        assert!(matches!(clips[..], [(1, 0), (2, 1..), (3, 1..), (4, 0)]), "{case}: {clips:?}");
        let ends = |id| song.track_by_id(id).unwrap().clips.iter().map(|c| c.start_beat + c.length_beats).fold(0.0, f64::max);
        assert!((ends(2) - ends(3)).abs() < 1e-6, "{case}: 短いループも、いちばん長いセルまで");

        g.press(to, Modifiers::default());
        g.hold(lane, Modifiers::default());
        g.release(lane);
        assert_eq!(g.cells(), cells(&[(1, 1, "Dark"), (2, 0, "Bright")]), "{case}: 運んだセルはアレンジへ移る");
    }
}

/// まとめセルを Ctrl+Tab で別のタブへ運ぶと、畳んで見えない子のセルも、一番上の子を掴んだのと同じに並んで入る。
#[test]
fn まとめセルを別のタブへ運ぶ() {
    use daw_gui::event_tabs::TabEvent;
    let mut g = Grid::open();
    let source = g.app.pk();
    let look = g.app.cur.view.look.clone();
    g.app.handle_event(AppEvent::Tab(TabEvent::New));
    let target = g.app.pk();
    g.app.cur.view.look = look;
    g.app.edit_song(|song| {
        let track = song.tracks[0].clone();
        song.tracks = (1..=4).map(|id| common::model::Track { id, name: format!("N{id}"), ..track.clone() }).collect();
        song.ids.next_track_id = 5;
    });
    g.app.handle_event(AppEvent::Tab(TabEvent::Switch(source)));
    g.app.edit_song(|song| {
        for id in [2, 3] {
            song.track_by_id_mut(id).unwrap().parent_group_id = Some(1);
        }
        let clip = common::model::Clip { id: 9, content_id: 1, length_beats: 4.0, ..common::model::Clip::default() };
        let launch = common::model::LaunchSettings::default();
        song.track_by_id_mut(2).unwrap().put_session_clip(common::model::SessionClip { scene_id: 2, clip, launch });
    });
    g.app.cur.view.look.collapsed_groups.insert(1);
    let strips = strip_tops(&g.frame(PointerFrame::default()));
    let grid_y = |top: f32| top - HEAD_H - DEFAULT_ROWS as f32 * CELL_H;
    g.origin = (strips[0].0, grid_y(strips[0].1));
    let before = g.cells();

    let from = g.at(0, 1, 40.0);
    g.press(from, Modifiers::default());
    g.hold((from.0 + 20.0, from.1), Modifiers::default());
    let pointer = PointerFrame { pos: Some(from), primary_pressed: true, modifiers: CTRL, ..PointerFrame::default() };
    let key = KeyEvent { physical_key: PhysicalKey::Tab, state: ElementState::Pressed, repeat: false, text: None };
    g.input(FrameInput { pointer, keyboard: vec![key], ..FrameInput::default() });
    g.hold(from, Modifiers::default());
    assert_eq!(g.app.pk(), target);
    let strips = strip_tops(&g.hold(from, Modifiers::default()));
    g.origin.1 = grid_y(strips[0].1);
    let to = g.at(1, 2, 40.0);
    let scene = g.hold(to, Modifiers::default());
    assert_eq!(independent_ghosts(&g, &scene), 2);
    g.release(to);
    let slots: Vec<(u32, u32)> = g.cells().into_iter().map(|(track, scene, _)| (track, scene)).collect();
    assert_eq!(slots, [(2, 2), (3, 2)]);
    g.app.handle_event(AppEvent::Tab(TabEvent::Switch(source)));
    assert_eq!(g.cells(), before, "元のタブはそのまま");
}
