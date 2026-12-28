//! `mseg_editor` / `step_grid` のジェスチャを headless で検証する。
//! `UiHost::frame_to_edits` に `PointerFrame` を流し、発行された `Edit` を model に適用して
//! 観測する (automation_point_edit.rs と同 pattern)。

#![allow(clippy::field_reassign_with_default)]

use daw_ui_core::{Edit, FrameInput, MsegAction, MsegEditorStyle, MsegNode, PointerFrame, UiHost};
use daw_ui_platform::{Modifiers, PhysicalSize};
use daw_ui_renderer::{Rect, Scene};

/// 四辺は点が欠けないための余白 (点の半径 5 + 1px)。時間 0..1 が x = 0..200、値 1..0 が y = 0..100 に来る枠。
const RECT: Rect = Rect { x: -6.0, y: -6.0, w: 212.0, h: 112.0 };
const STEP_RECT: Rect = Rect { x: 0.0, y: 0.0, w: 160.0, h: 100.0 };

#[derive(Default)]
struct Obs {
    moves: Vec<(usize, f32, f32)>,
    adds: Vec<(f32, f32)>,
    bends: Vec<(usize, Option<(f32, f32)>)>,
    deletes: Vec<usize>,
    sets: Vec<(usize, f32)>,
}

fn nodes() -> Vec<MsegNode> {
    vec![
        MsegNode { time: 0.0, value: 0.2 },
        MsegNode { time: 0.5, value: 0.8 },
        MsegNode { time: 1.0, value: 0.2 },
    ]
}

fn press(x: f32, y: f32, m: Modifiers) -> PointerFrame {
    PointerFrame { pos: Some((x, y)), primary_just_pressed: true, primary_pressed: true, modifiers: m, ..PointerFrame::default() }
}
fn hold(x: f32, y: f32) -> PointerFrame {
    PointerFrame { pos: Some((x, y)), primary_pressed: true, ..PointerFrame::default() }
}
fn release(x: f32, y: f32) -> PointerFrame {
    PointerFrame { pos: Some((x, y)), primary_just_released: true, ..PointerFrame::default() }
}

fn run_mseg(host: &mut UiHost<Obs>, obs: &mut Obs, p: PointerFrame) {
    run_mseg_with(host, obs, &nodes(), p);
}

/// `nodes` を直線で結んだ線の、時間 `t` での高さ。
fn straight(nodes: &[MsegNode], t: f32) -> f32 {
    let w = nodes.windows(2).find(|w| t <= w[1].time).expect("0..=1");
    w[0].value + (w[1].value - w[0].value) * (t - w[0].time) / (w[1].time - w[0].time)
}

fn run_mseg_with(host: &mut UiHost<Obs>, obs: &mut Obs, nodes: &[MsegNode], p: PointerFrame) {
    run_mseg_input(host, obs, nodes, FrameInput { pointer: p, ..Default::default() });
}

fn run_mseg_input(host: &mut UiHost<Obs>, obs: &mut Obs, nodes: &[MsegNode], input: FrameInput) {
    let mut scene = Scene::new();
    let screen = PhysicalSize { width: 200, height: 100 };
    let edits = host.frame_to_edits(obs, &mut scene, screen, input, |_obs, ui| {
        ui.mseg_editor("t", RECT, nodes, |t| straight(nodes, t), &[], MsegEditorStyle::from_palette(ui.palette()), |act| {
            Edit::mutate(move |o: &mut Obs| match act {
                MsegAction::Move { index, time, value } => o.moves.push((index, time, value)),
                MsegAction::Add { time, value } => o.adds.push((time, value)),
                MsegAction::Bend { segment, through } => o.bends.push((segment, through)),
                MsegAction::Delete { index } => o.deletes.push(index),
            })
        });
    });
    for e in edits {
        e.apply(obs);
    }
}

/// 高さ 0.5 の 8 段 (1 段 20px)。
fn run_steps(host: &mut UiHost<Obs>, obs: &mut Obs, input: FrameInput) {
    let mut scene = Scene::new();
    let screen = PhysicalSize { width: 160, height: 100 };
    let edits = host.frame_to_edits(obs, &mut scene, screen, input, |_o, ui| {
        ui.step_grid("s", STEP_RECT, &[0.5; 8], &[1], MsegEditorStyle::from_palette(ui.palette()), |steps| {
            Edit::mutate(move |o: &mut Obs| o.sets.extend(steps))
        });
    });
    for e in edits {
        e.apply(obs);
    }
}

fn close(got: (f32, f32), want: (f32, f32)) -> bool {
    (got.0 - want.0).abs() < 1e-3 && (got.1 - want.1).abs() < 1e-3
}

/// 点の中心から外れた所を掴んでも、押しただけでは動かず、動かせば掴んだずれを保って付いてくる。
#[test]
fn mseg_node_keeps_the_grab_offset() {
    let mut host: UiHost<Obs> = UiHost::no_redraw();
    let mut obs = Obs::default();
    // node 1 は (0.5, 0.8) → px (100, 20)。右下へ (6, 5) ずれた所を掴む。
    run_mseg(&mut host, &mut obs, press(106.0, 25.0, Modifiers::default()));
    run_mseg(&mut host, &mut obs, hold(107.0, 26.0));
    assert!(obs.moves.is_empty(), "手ぶれでは動かない: {:?}", obs.moves);
    run_mseg(&mut host, &mut obs, hold(126.0, 65.0));
    let (index, time, value) = obs.moves.last().copied().expect("move emitted");
    assert_eq!(index, 1);
    assert!(close((time, value), (0.6, 0.4)), "({time}, {value})");
}

/// 押すと離すが 1 フレームに載る短いクリックの後、ボタンを押さずに動かしても何も付いてこない。
#[test]
fn a_click_within_one_frame_does_not_keep_hold() {
    let click = |x: f32, y: f32| PointerFrame { primary_just_released: true, primary_pressed: false, ..press(x, y, Modifiers::default()) };
    let mut host: UiHost<Obs> = UiHost::no_redraw();
    let mut obs = Obs::default();
    // 点と、曲げの手がかり。
    for (x, y) in [(100.0, 20.0), (50.0, 50.0)] {
        run_mseg(&mut host, &mut obs, click(x, y));
        run_mseg(&mut host, &mut obs, PointerFrame { pos: Some((x + 30.0, y + 30.0)), ..PointerFrame::default() });
    }
    assert!(obs.moves.is_empty() && obs.bends.is_empty(), "{:?} {:?}", obs.moves, obs.bends);
    // ステップは、押した段だけが描かれる。
    let mut steps: UiHost<Obs> = UiHost::no_redraw();
    run_steps(&mut steps, &mut obs, FrameInput { pointer: click(10.0, 20.0), ..Default::default() });
    run_steps(&mut steps, &mut obs, FrameInput { pointer: PointerFrame { pos: Some((90.0, 90.0)), ..PointerFrame::default() }, ..Default::default() });
    assert_eq!(obs.sets, [(0, 0.8)]);
}

/// ドラッグ中の Esc で、押したときの点・手がかり・段へ戻る。
#[test]
fn escape_puts_everything_back() {
    let esc = |x: f32, y: f32| FrameInput {
        pointer: hold(x, y),
        keyboard: vec![daw_ui_platform::KeyEvent {
            state: daw_ui_platform::ElementState::Pressed,
            text: None,
            physical_key: daw_ui_platform::PhysicalKey::Escape,
            repeat: false,
        }],
        ..Default::default()
    };
    let mut host: UiHost<Obs> = UiHost::no_redraw();
    let mut obs = Obs::default();
    for (x, y) in [(100.0, 20.0), (50.0, 50.0)] {
        run_mseg(&mut host, &mut obs, press(x, y, Modifiers::default()));
        run_mseg(&mut host, &mut obs, hold(x + 20.0, y + 30.0));
        run_mseg_input(&mut host, &mut obs, &nodes(), esc(x + 20.0, y + 30.0));
        run_mseg(&mut host, &mut obs, hold(x + 40.0, y + 10.0));
        run_mseg(&mut host, &mut obs, release(x + 40.0, y + 10.0));
    }
    let (index, time, value) = *obs.moves.last().expect("move emitted");
    assert!(index == 1 && obs.moves.len() == 2 && close((time, value), (0.5, 0.8)), "{:?}", obs.moves);
    let (segment, through) = *obs.bends.last().expect("bend emitted");
    assert!(segment == 0 && obs.bends.len() == 2 && close(through.expect("通る点"), (0.25, 0.5)), "{:?}", obs.bends);

    let mut steps: UiHost<Obs> = UiHost::no_redraw();
    for pointer in [press(10.0, 20.0, Modifiers::default()), hold(30.0, 20.0)] {
        run_steps(&mut steps, &mut obs, FrameInput { pointer, ..Default::default() });
    }
    obs.sets.clear();
    run_steps(&mut steps, &mut obs, esc(30.0, 20.0));
    run_steps(&mut steps, &mut obs, FrameInput { pointer: hold(90.0, 90.0), ..Default::default() });
    assert_eq!(obs.sets, (0..8).map(|i| (i, 0.5)).collect::<Vec<_>>());
}

#[test]
fn mseg_double_click_empty_emits_add() {
    let mut host: UiHost<Obs> = UiHost::no_redraw();
    let mut obs = Obs::default();
    // 空白 (40, 40) で 2 連続 release → double-click。
    run_mseg(&mut host, &mut obs, release(40.0, 40.0));
    run_mseg(&mut host, &mut obs, release(40.0, 40.0));
    assert!(close(*obs.adds.last().expect("add emitted on dbl-click"), (0.2, 0.6)), "{:?}", obs.adds);
}

/// 区間の真ん中の手がかりは、上りでも下りでも指に付いてくる (曲げた線が指の高さを通る)。ダブルクリックで直線へ戻る。
#[test]
fn mseg_bend_handle_follows_the_finger() {
    for (segment, x) in [(0, 50.0), (1, 150.0)] {
        for to_y in [30.0, 65.0] {
            let mut host: UiHost<Obs> = UiHost::no_redraw();
            let mut obs = Obs::default();
            // 手がかりは区間の中点 (値 0.5 = y 50)。2px 下を掴んで動かす。
            run_mseg(&mut host, &mut obs, press(x, 52.0, Modifiers::default()));
            run_mseg(&mut host, &mut obs, hold(x + 20.0, to_y + 2.0));
            let (got, through) = obs.bends.last().copied().expect("bend emitted");
            assert_eq!(got, segment);
            assert!(close(through.expect("通る点"), (x / 200.0, 1.0 - to_y / 100.0)), "{through:?}");
        }
        let mut host: UiHost<Obs> = UiHost::no_redraw();
        let mut obs = Obs::default();
        for _ in 0..2 {
            run_mseg(&mut host, &mut obs, press(x, 50.0, Modifiers::default()));
            run_mseg(&mut host, &mut obs, release(x, 50.0));
        }
        assert_eq!(obs.bends, [(segment, None)], "ダブルクリックで直線へ");
        assert!(obs.adds.is_empty(), "点は足さない");
    }
}

#[test]
fn mseg_alt_click_interior_node_emits_delete() {
    let mut host: UiHost<Obs> = UiHost::no_redraw();
    let mut obs = Obs::default();
    let alt = Modifiers { alt: true, ..Modifiers::default() };
    // node 1 (内側) を Alt+click → Delete。
    run_mseg(&mut host, &mut obs, press(100.0, 20.0, alt));
    assert_eq!(obs.deletes, [1], "内側ノードを削除");
    run_mseg(&mut host, &mut obs, hold(140.0, 60.0));
    assert!(obs.moves.is_empty(), "Alt+click は drag を始めない");
    // node 0 (端点) は消えない。
    run_mseg(&mut host, &mut obs, press(0.0, 80.0, alt));
    assert_eq!(obs.deletes, [1], "端点は削除しない");
}

/// 当たり円が重なった隣り合うノードの重なりを押すと、掴むのは **近い方**。
/// node 1 = (0.5, 0.8) → px (100, 20)、node 2 = (0.54, 0.8) → px (108, 20)。間は平らなので曲げる手がかりは無い。
#[test]
fn mseg_press_between_close_nodes_grabs_the_nearer_node() {
    let nodes = [
        MsegNode { time: 0.0, value: 0.2 },
        MsegNode { time: 0.5, value: 0.8 },
        MsegNode { time: 0.54, value: 0.8 },
        MsegNode { time: 1.0, value: 0.2 },
    ];
    for (x, nearest) in [(103.0, 1), (107.0, 2)] {
        let mut host: UiHost<Obs> = UiHost::no_redraw();
        let mut obs = Obs::default();
        run_mseg_with(&mut host, &mut obs, &nodes, press(x, 20.0, Modifiers::default()));
        run_mseg_with(&mut host, &mut obs, &nodes, hold(x, 40.0));
        assert_eq!(obs.moves.last().expect("move emitted").0, nearest);
        assert_eq!(obs.bends.len(), 0);
    }
}

/// ノードの当たり円に食い込んだ曲げの手がかりも、その上を押せば曲げられる (ノードを常に優先しない)。
/// 区間 node 1 (100, 20) → node 2 (112, 30) の手がかりは (106, 25) で、両ノードから 7.8px。
#[test]
fn mseg_press_on_a_bend_handle_inside_a_node_hit_circle_bends_the_segment() {
    let nodes = [
        MsegNode { time: 0.0, value: 0.2 },
        MsegNode { time: 0.5, value: 0.8 },
        MsegNode { time: 0.56, value: 0.7 },
        MsegNode { time: 1.0, value: 0.2 },
    ];
    let mut host: UiHost<Obs> = UiHost::no_redraw();
    let mut obs = Obs::default();
    run_mseg_with(&mut host, &mut obs, &nodes, press(106.0, 25.0, Modifiers::default()));
    run_mseg_with(&mut host, &mut obs, &nodes, hold(106.0, 15.0));
    assert_eq!(obs.bends.last().expect("bend emitted").0, 1);
    assert!(obs.moves.is_empty(), "ノードは動かさない");
}

/// 棒は、1 フレームに何段またいでも途中の段まで描ける (高さは通った線の上)。
#[test]
fn step_grid_paints_every_step_it_crosses() {
    let mut host: UiHost<Obs> = UiHost::no_redraw();
    let mut obs = Obs::default();
    for pointer in [press(10.0, 90.0, Modifiers::default()), hold(150.0, 20.0), hold(70.0, 20.0)] {
        run_steps(&mut host, &mut obs, FrameInput { pointer, ..Default::default() });
    }
    let want: Vec<(usize, f32)> = (0..8)
        .map(|i| (i, 0.1 + 0.1 * i as f32)) // 右上へ 1 段 10% ずつ。
        .chain([(4, 0.8), (5, 0.8), (6, 0.8), (3, 0.8)]) // 左へ戻った所は、今の高さで塗り直す。
        .collect();
    let got = &obs.sets;
    assert_eq!(got.len(), want.len(), "{got:?}");
    for (g, w) in got.iter().zip(&want) {
        assert!(g.0 == w.0 && (g.1 - w.1).abs() < 1e-3, "{got:?}");
    }
}
