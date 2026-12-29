//! r.md #87 クリップランチャー — **シーン見出し行の当たり判定**を実ポインタで検証する。
//!
//! `launcher_wiring.rs` が `AppEvent` を直接叩くのに対し、こちらは
//! `arrangement()` widget にポインタのフレーム列を流して **「押した座標」から**
//! 確かめる。当たり判定 (`press::zone_at`) と描画 (`layout::launch_button_rect`) が
//! ずれると「見えている場所と押せる場所が違う」形で出るが、それは event 直叩きの
//! テストを全部通り抜ける。
//!
//! **見るのは widget の出力 ([`LauncherIntent`]) まで。** widget は `Song` も engine も
//! 触らず、`AppEvent` への翻訳は view 層 (`launcher_bridge`) の担当なので、ここで
//! `Song` の変化を期待するのは層をまたいだ誤った assert になる (intent → 挙動は
//! `launcher_wiring.rs` が別に固定している)。
//!
//! 当たり判定で固定する契約は 1 つ:
//!
//! > **押せる場所は列の実体の有無で変わらない。** 実体のある列もプレースホルダ列も
//! > `▶` の上だけが発火ボタンで、本体は発火しない。
//!
//! 以前はプレースホルダ列だけ本体ぜんぶがボタン (= 全行停止) で、しかも
//! `launch_scene` が transport を回すので「空きヘッダを押したら再生が始まる」に
//! なっていた。
//!
//! 見出しのドラッグ (どこで離すと何が起きるか / 修飾キー / 運んでいる間のゴースト) もここで確かめる。落とした曲が
//! どう変わるかは `launcher_scene_drop.rs`。

use std::sync::Arc;

use common::model::{
    AutomationClip, AutomationLane, AutomationTarget, ClipContent, LaunchSettings, LauncherLayout,
    SessionAutomationClip, Track, TrackBuiltinParam,
};
use common::protocol::{AudioCommand, PluginCommand};
use tokio::sync::mpsc::{self, UnboundedReceiver};

use daw_gui::app::{AppData, AppEvent};
use daw_gui::dispatcher::{
    BackgroundDispatcher, JobDispatcher, NoopJobDispatcher, RecordingDispatcher,
};
use daw_gui::event_launcher::{LauncherEvent, LauncherRow};
use daw_gui::widgets::arrangement::{
    arrangement, ArrangementResponse, ArrangementStyle, ClipCopyMode, LauncherIntent,
};
use daw_ui_core::{FrameInput, PointerFrame, UiHost};
use daw_ui_platform::{Modifiers, PhysicalSize};
use daw_ui_renderer::{Color, Rect, RectCommand, Scene};

const WIDGET_RECT: Rect = Rect { x: 0.0, y: 0.0, w: 900.0, h: 600.0 };

fn build_app() -> (AppData, UnboundedReceiver<AudioCommand>, UnboundedReceiver<PluginCommand>) {
    let (audio_tx, audio_rx) = mpsc::unbounded_channel();
    let (plugin_tx, plugin_rx) = mpsc::unbounded_channel();
    let event_dispatcher: Arc<dyn BackgroundDispatcher> = RecordingDispatcher::new();
    let job_dispatcher: Arc<dyn JobDispatcher> = Arc::new(NoopJobDispatcher);
    let mut app = AppData::new(
        audio_tx,
        plugin_tx,
        None,
        None,
        event_dispatcher,
        job_dispatcher,
        None,
        None,
        48_000,
    );
    app.cur.view.look.arrange_header_w = 0.0;
    app.cur.view.look.arrange_track_row_h = 50.0;
    app.cur.view.look.arrange_track_top = 0.0;
    // 帯を出す (このファイルは帯側の当たり判定の回帰網)。
    app.cur.view.look.launcher_layout = LauncherLayout::Both;
    app.cur.view.look.launcher_width = 320.0;
    app.cur.view.look.launcher_scene_col_w = 96.0;
    app.cur.view.look.launcher_scroll_scene = 0.0;
    // 2 トラック / 実シーン 1 本 (右側はプレースホルダ列になる) / セル 1 個。
    app.edit_song(|song| {
        song.tracks.clear();
        song.scenes.clear();
        for i in 0..2 {
            song.tracks.push(Track { id: i + 1, next_clip_id: 1, ..Track::default() });
        }
        song.ids.next_track_id = 3;
        song.push_scene();
        song.push_scene();
    });
    app.handle_event(AppEvent::Launcher(LauncherEvent::CreateCell {
        row: LauncherRow::Track(1),
        scene_index: 0,
    }));
    (app, audio_rx, plugin_rx)
}

/// 1 フレーム走らせて widget の response と描かれた Scene を返す。`window` = 手前に浮かぶ窓の位置。
fn frame(
    host: &mut UiHost<AppData>,
    app: &mut AppData,
    p: PointerFrame,
    window: Option<Rect>,
) -> (ArrangementResponse, Scene) {
    let mut scene = Scene::new();
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let screen = PhysicalSize { width: WIDGET_RECT.w as u32, height: WIDGET_RECT.h as u32 };
    let mut out = None;
    let input = FrameInput { pointer: p, ..FrameInput::default() };
    host.frame(app, &mut scene, screen, input, |app, ui| {
        if let Some(rect) = window {
            ui.reserve_floating_region("window", rect);
        }
        out = Some(arrangement(app, ui, WIDGET_RECT));
    });
    (out.expect("arrangement は必ず response を返す"), scene)
}

/// 1 フレーム走らせて widget の response を返す。
fn drive(host: &mut UiHost<AppData>, app: &mut AppData, p: PointerFrame) -> ArrangementResponse {
    frame(host, app, p, None).0
}

fn press(x: f32, y: f32) -> PointerFrame {
    PointerFrame {
        pos: Some((x, y)),
        primary_just_pressed: true,
        primary_pressed: true,
        ..PointerFrame::default()
    }
}

fn release(x: f32, y: f32) -> PointerFrame {
    PointerFrame { pos: Some((x, y)), primary_just_released: true, ..PointerFrame::default() }
}

/// press → release の 1 クリックを流し、**両フレームで出た intent を全部**返す。
fn click_intents(
    host: &mut UiHost<AppData>,
    app: &mut AppData,
    x: f32,
    y: f32,
) -> Vec<LauncherIntent> {
    let mut out = drive(host, app, press(x, y)).launcher.intents;
    out.extend(drive(host, app, release(x, y)).launcher.intents);
    out
}

fn hold(x: f32, y: f32) -> PointerFrame {
    PointerFrame { pos: Some((x, y)), primary_pressed: true, ..PointerFrame::default() }
}

/// 1 フレーム走らせて **描かれた Scene** を返す (`drive` の描画版)。
fn drive_scene(host: &mut UiHost<AppData>, app: &mut AppData, p: PointerFrame) -> Scene {
    frame(host, app, p, None).1
}

/// `(掴むセルの rect, 運ぶ先の空きスロットの rect)`。どちらも同じ行の隣り合う列。
fn drag_cells(host: &mut UiHost<AppData>, app: &mut AppData) -> (Rect, Rect) {
    let resp = drive(host, app, PointerFrame::default());
    let row = daw_gui::widgets::arrangement::ArrangementRowKey::Track(1);
    let at = |col: u32| {
        resp.launcher
            .cell_rects
            .iter()
            .find(|(k, _)| k.row == row && k.scene_index == col)
            .map(|(_, r)| *r)
    };
    (at(0).expect("列 0 にセルがある"), at(1).expect("列 1 のスロットがある"))
}

/// 見出しの rect を `(実シーンの rect, プレースホルダ列の rect)` で返す。
fn scene_head_rects(host: &mut UiHost<AppData>, app: &mut AppData) -> (Rect, Rect) {
    let resp = drive(host, app, PointerFrame::default());
    let find = |want_real: bool| {
        resp.launcher
            .scene_rects
            .iter()
            .find(|(id, _, _)| (*id != 0) == want_real)
            .map(|(_, _, r)| *r)
    };
    (
        find(true).expect("実シーンの見出しが 1 つある"),
        find(false).expect("実シーンの右にプレースホルダ列が並ぶ"),
    )
}

/// 見出しの ▶ の中心 x。`launch_button_rect` は見出し rect の `x + 4` から 14px。
fn glyph_x(head: Rect) -> f32 {
    head.x + 8.0
}

/// 見出しの本体 (▶ から十分離れた右端寄り) の x。
fn body_x(head: Rect) -> f32 {
    head.x + head.w - 8.0
}

/// **プレースホルダ列の本体を押しても何の意図も出ない。**
///
/// 以前はここが `LaunchScene { scene_id: 0 }` (= 全行停止) で、しかも
/// `launch_scene` が transport を回すので「止めるつもりで再生が始まる」になっていた。
#[test]
fn プレースホルダ列の本体を押しても何も起きない() {
    let (mut app, _a, _p) = build_app();
    let mut host: UiHost<AppData> = UiHost::no_redraw();
    let (_, ph) = scene_head_rects(&mut host, &mut app);

    let intents = click_intents(&mut host, &mut app, body_x(ph), ph.y + ph.h * 0.5);

    assert!(intents.is_empty(), "空きヘッダの本体は無反応: {intents:?}");
}

/// **プレースホルダ列の ▶ は効く** (= 全行停止 = `LaunchScene { scene_id: 0 }`)。
/// 本体を無反応にしたついでにボタンまで死んでいないことを固定する。
#[test]
fn プレースホルダ列の記号は全行停止を出す() {
    let (mut app, _a, _p) = build_app();
    let mut host: UiHost<AppData> = UiHost::no_redraw();
    let (_, ph) = scene_head_rects(&mut host, &mut app);

    let intents = click_intents(&mut host, &mut app, glyph_x(ph), ph.y + ph.h * 0.5);

    assert!(
        intents
            .iter()
            .any(|i| matches!(i, LauncherIntent::LaunchScene { scene_id: 0, .. })),
        "空き列の ▶ は全行停止 (scene_id 0) を出す: {intents:?}"
    );
}

/// 空きの列の ▶ に乗ると、その列の ▶ だけが濃くなる (空きの列はどれも id が 0)。
#[test]
fn 空きの列の記号は乗った列だけ濃くなる() {
    let (mut app, _a, _p) = build_app();
    let mut host: UiHost<AppData> = UiHost::no_redraw();
    let (_, ph) = scene_head_rects(&mut host, &mut app);
    let mut fills = |x: f32| -> Vec<Color> {
        let pointer = PointerFrame { pos: Some((x, ph.y + ph.h * 0.5)), ..PointerFrame::default() };
        let inside = |r: &&RectCommand| r.rect.y >= ph.y && r.rect.y + r.rect.h <= ph.y + ph.h && r.rect.x >= ph.x;
        drive_scene(&mut host, &mut app, pointer).iter_rects().filter(inside).map(|r| r.fill).collect()
    };
    let (away, over) = (fills(body_x(ph)), fills(glyph_x(ph)));
    let changed = away.iter().zip(&over).filter(|(a, b)| a != b).count();
    assert_eq!((away.len(), changed), (over.len(), 1));
}

/// 実体のある列も同じ分割 — 本体は発火せず、**列の選択**になる。
#[test]
fn 実シーンの本体を押すと発火ではなく列の選択になる() {
    let (mut app, _a, _p) = build_app();
    let mut host: UiHost<AppData> = UiHost::no_redraw();
    let (real, _) = scene_head_rects(&mut host, &mut app);
    let scene_id = app.cur.song_doc.song().scenes[0].id;

    let intents = click_intents(&mut host, &mut app, body_x(real), real.y + real.h * 0.5);

    assert!(
        !intents.iter().any(|i| matches!(i, LauncherIntent::LaunchScene { .. })),
        "見出しの本体クリックはシーンを撃たない: {intents:?}"
    );
    assert!(
        intents.iter().any(|i| matches!(i, LauncherIntent::SelectScene { scene_id: s, .. } if *s == scene_id)),
        "その代わり列が選択される (インスペクタが列のフォローアクションを出せる): {intents:?}"
    );
}

/// 実体のある列の ▶ はそのシーンを撃つ。
#[test]
fn 実シーンの記号はそのシーンを撃つ() {
    let (mut app, _a, _p) = build_app();
    let mut host: UiHost<AppData> = UiHost::no_redraw();
    let (real, _) = scene_head_rects(&mut host, &mut app);
    let scene_id = app.cur.song_doc.song().scenes[0].id;

    let intents = click_intents(&mut host, &mut app, glyph_x(real), real.y + real.h * 0.5);

    assert!(
        intents.iter().any(
            |i| matches!(i, LauncherIntent::LaunchScene { scene_id: s, .. } if *s == scene_id)
        ),
        "▶ はそのシーンを撃つ: {intents:?}"
    );
}

// ============================================================
// D&D の着地プレビュー
// ============================================================

/// 帯の中でセルを運ぶあいだ、ゴーストは **落ちるスロットに吸着する**。
///
/// 以前はカーソル中心の矩形が浮くだけで、どのスロットに入るのかが分からなかった。
/// スロットの中心から**ずらした**位置で掴んでいることが要点 — 中心で持つと
/// 「カーソル中心」と「スロット吸着」がたまたま一致して差が出ない。
#[test]
fn 帯の中のドラッグはゴーストがスロットに吸着する() {
    let (mut app, _a, _p) = build_app();
    let mut host: UiHost<AppData> = UiHost::no_redraw();
    let (from, to) = drag_cells(&mut host, &mut app);

    // 掴む → 目標スロットの中心から (20, 8) ずらした位置まで運ぶ。
    let _ = drive(&mut host, &mut app, press(from.x + from.w - 8.0, from.y + from.h * 0.5));
    let scene = drive_scene(
        &mut host,
        &mut app,
        hold(to.x + to.w * 0.5 + 20.0, to.y + to.h * 0.5 + 8.0),
    );

    assert!(
        scene.iter_rects().any(|r| {
            r.border.a > 0.0
                && (r.rect.x - to.x).abs() < 0.5
                && (r.rect.y - to.y).abs() < 0.5
                && (r.rect.w - to.w).abs() < 0.5
        }),
        "ゴーストが目標スロットにぴったり乗る (カーソル追従ではない)"
    );
}

/// **アレンジのクリップを帯へ運ぶあいだも、着地スロットにゴーストが出る。**
///
/// 帯側に描く口が無かったため、ポインタが帯へ入った瞬間にプレビューが消え、
/// どのスロットに落ちるか分からないまま離すことになっていた。
#[test]
fn アレンジから帯へ運ぶとゴーストが着地スロットに出る() {
    let (mut app, _a, _p) = build_app();
    let mut host: UiHost<AppData> = UiHost::no_redraw();
    // トラック 2 のアレンジに掴めるクリップを 1 本置く。
    app.handle_event(AppEvent::CreateClip { track: 1, start_beat: 0.0 });
    let (_, to) = drag_cells(&mut host, &mut app);
    let resp = drive(&mut host, &mut app, PointerFrame::default());
    let lanes = resp.lanes_rect;
    // トラック 2 の行の中心 y は、その行のセル rect から引く (行モデルは共有)。
    let row2 = daw_gui::widgets::arrangement::ArrangementRowKey::Track(2);
    let row2_rect = resp
        .launcher
        .cell_rects
        .iter()
        .find(|(k, _)| k.row == row2)
        .map(|(_, r)| *r)
        .expect("トラック 2 の行が帯に出ている");
    // クリップを掴めるのは **ヘッダ帯 (ラベル帯)** だけ — 本体を掴むと時間範囲になる
    // (`docs/plan_range_selection.md` §3.1)。 行の上端から数 px を狙う。
    let clip_y = row2_rect.y + 2.0;

    // アレンジのクリップを掴む → 帯のスロットへ運ぶ (中心からずらす)。
    let _ = drive(&mut host, &mut app, press(lanes.x + 20.0, clip_y));
    let scene = drive_scene(
        &mut host,
        &mut app,
        hold(to.x + to.w * 0.5 + 20.0, to.y + to.h * 0.5 + 8.0),
    );

    assert!(
        scene.iter_rects().any(|r| {
            r.border.a > 0.0
                && (r.rect.x - to.x).abs() < 0.5
                && (r.rect.y - to.y).abs() < 0.5
                && (r.rect.w - to.w).abs() < 0.5
        }),
        "帯の上に着地スロットのゴーストが出る"
    );
}

// ============================================================
// 見出しのドラッグ (並べ替え / アレンジへ置く)
// ============================================================

/// 列 0 の見出しを掴んで `to` まで運び、`(運んでいる途中の画面, 離したときの intent)` を返す。
fn drag_head(
    host: &mut UiHost<AppData>,
    app: &mut AppData,
    to: (f32, f32),
    modifiers: Modifiers,
) -> (Scene, Vec<LauncherIntent>) {
    let (head, _) = scene_head_rects(host, app);
    drive(host, app, press(body_x(head), head.y + head.h * 0.5));
    let dragging = drive_scene(host, app, PointerFrame { modifiers, ..hold(to.0, to.1) });
    // 修飾キーを先に離しても、離す直前の状態で決まる (release フレームの修飾は読まない)。
    (dragging, drive(host, app, release(to.0, to.1)).launcher.intents)
}

/// アレンジの上で離すと列をアレンジへ置き、帯の中なら並べ替え、アレンジの外 (下のパネル) では何もしない。
#[test]
fn 見出しはアレンジの上で離すとアレンジへ置く() {
    let (mut app, _a, _p) = build_app();
    let mut host: UiHost<AppData> = UiHost::no_redraw();
    let resp = drive(&mut host, &mut app, PointerFrame::default());
    let (lanes, ruler, grid) = (resp.lanes_rect, resp.ruler_rect, resp.launcher.grid_rect);
    let scene_id = app.cur.song_doc.song().scenes[0].id;
    let line = ArrangementStyle::from_theme(&app.theme).reorder_drop_indicator;
    let x = lanes.x + 200.0;
    let mut drop_at = |to| drag_head(&mut host, &mut app, to, Modifiers::default());

    for y in [ruler.y + 2.0, lanes.y + 60.0, lanes.y + lanes.h - 5.0] {
        let (_, intents) = drop_at((x, y));
        assert!(
            matches!(
                intents[..],
                [LauncherIntent::DropSceneToArranger { scene_id: s, mode: ClipCopyMode::Move, .. }] if s == scene_id
            ),
            "見出しと同じ高さのルーラーの上でも、トラックの行の上でも、下の余白でも置く (y = {y}): {intents:?}"
        );
    }
    let (_, intents) = drop_at((grid.x + 110.0, grid.y + 60.0));
    assert_eq!(intents, [], "隣との境目は今の位置のまま");
    let (dragging, intents) = drop_at((grid.x + 96.0 * 1.8, grid.y + 60.0));
    assert_eq!(intents, [LauncherIntent::ReorderScenes { scene_ids: vec![scene_id], gap: 2 }], "帯の中は並べ替え");
    let lines: Vec<Rect> = dragging.iter_rects().filter(|r| r.fill == line).map(|r| r.rect).collect();
    assert!(
        matches!(lines[..], [r] if (r.x + r.w * 0.5 - (grid.x + 96.0 * 2.0)).abs() < 0.5),
        "入る境目に縦線が 1 本出る: {lines:?}"
    );
    assert_eq!(drop_at((x, lanes.y + lanes.h + 40.0)).1, [], "アレンジより下では何もしない");
}

/// 「ランチャーのみ」で右端に残っているレーンは幅を戻すためのつかみ代で、アレンジは見えていない。列を末尾へ動かすつもりで
/// 右端まで引いても、並べ替えのまま (セルもアレンジへは置かない)。
#[test]
fn ランチャーのみの右端ではアレンジへ置かない() {
    let (mut app, _a, _p) = build_app();
    app.cur.view.look.launcher_layout = LauncherLayout::LauncherOnly;
    let mut host: UiHost<AppData> = UiHost::no_redraw();
    let lanes = drive(&mut host, &mut app, PointerFrame::default()).lanes_rect;
    let scene_id = app.cur.song_doc.song().scenes[0].id;
    let edge = (lanes.x + lanes.w * 0.5, lanes.y + 60.0);

    let (_, intents) = drag_head(&mut host, &mut app, edge, Modifiers::default());
    assert_eq!(intents, [LauncherIntent::ReorderScenes { scene_ids: vec![scene_id], gap: 2 }]);

    let (cell, _) = drag_cells(&mut host, &mut app);
    drive(&mut host, &mut app, press(cell.x + cell.w - 8.0, cell.y + cell.h * 0.5));
    drive(&mut host, &mut app, hold(edge.0, edge.1));
    assert_eq!(drive(&mut host, &mut app, release(edge.0, edge.1)).launcher.intents, []);
}

/// 見出しを掴んだまま `Tab` で帯を畳んでも、アレンジの上ならゴーストが出て、離せば置く。畳んだ帯の側では何も起きない。
#[test]
fn 運んでいる途中で帯を畳んでもアレンジへ置ける() {
    let (mut app, _a, _p) = build_app();
    let mut host: UiHost<AppData> = UiHost::no_redraw();
    let fill = ArrangementStyle::from_theme(&app.theme).clip_selected_fill.with_alpha(0.6);
    let (head, _) = scene_head_rects(&mut host, &mut app);
    // 帯の側は 2 列目で試す (1 列目だと、先頭への並べ替えに化けていても動かないので見分けられない)。
    for (column, to, placed) in [(0.0, (500.0, 100.0), 1), (1.0, (4.0, 100.0), 0)] {
        app.cur.view.look.launcher_layout = LauncherLayout::Both;
        drive(&mut host, &mut app, press(body_x(head) + column * 96.0, head.y + head.h * 0.5));
        app.cur.view.look.launcher_layout = LauncherLayout::ArrangerOnly;
        let dragging = drive_scene(&mut host, &mut app, hold(to.0, to.1));
        let intents = drive(&mut host, &mut app, release(to.0, to.1)).launcher.intents;
        assert_eq!(dragging.iter_rects().filter(|r| r.fill == fill).count(), placed, "ゴースト ({to:?})");
        let drops = intents.iter().filter(|i| matches!(i, LauncherIntent::DropSceneToArranger { .. })).count();
        assert_eq!((drops, intents.len()), (placed, placed), "{to:?}: {intents:?}");
    }
}

/// 浮かぶ窓の上で離した見出しは、そこで捨てる。残すと、押していないのに運び続け、次のクリックで落ちる。運んでいる間は
/// 再生追従を止める (止めないと、狙った拍がポインタの下から流れていく)。
#[test]
fn 浮かぶ窓の上で離した見出しは次のクリックで落ちない() {
    let (mut app, _a, _p) = build_app();
    let mut host: UiHost<AppData> = UiHost::no_redraw();
    let lanes = drive(&mut host, &mut app, PointerFrame::default()).lanes_rect;
    let (head, _) = scene_head_rects(&mut host, &mut app);
    let window = Rect { x: lanes.x + 300.0, y: lanes.y + 40.0, w: 100.0, h: 100.0 };
    let (lane, over) = ((lanes.x + 100.0, lanes.y + 60.0), (window.x + 50.0, window.y + 50.0));
    let mut under_window = |p| frame(&mut host, &mut app, p, Some(window)).0;

    under_window(press(body_x(head), head.y + head.h * 0.5));
    assert!(under_window(hold(lane.0, lane.1)).follow_paused_by_drag);
    under_window(hold(over.0, over.1));
    assert!(under_window(hold(lane.0, lane.1)).follow_paused_by_drag, "窓の上を通っただけなら運び続ける");
    under_window(release(over.0, over.1));
    let hover = PointerFrame { pos: Some(lane), ..PointerFrame::default() };
    assert!(!under_window(hover).follow_paused_by_drag, "離したら終わり");
    let mut intents = under_window(press(lane.0, lane.1)).launcher.intents;
    intents.extend(under_window(release(lane.0, lane.1)).launcher.intents);
    assert_eq!(intents, []);
}

/// 動かしながら値を書いているドラッグ (帯の幅など) は、窓の上で離しても、動かした所の値のまま残る (`Esc` なら元へ戻る)。
#[test]
fn 浮かぶ窓の上で離した帯の幅は元へ戻らない() {
    let (mut app, _a, _p) = build_app();
    let mut host: UiHost<AppData> = UiHost::no_redraw();
    let pane = drive(&mut host, &mut app, PointerFrame::default()).launcher.pane_rect;
    let (edge, y) = (pane.x + pane.w - 2.0, pane.y + 60.0);
    let window = Rect { x: edge + 100.0, y, w: 100.0, h: 100.0 };
    let over = (window.x + 50.0, window.y + 50.0);
    let hover = PointerFrame { pos: Some((edge, y)), ..PointerFrame::default() };
    for p in [press(edge, y), hold(edge + 40.0, y), hold(over.0, over.1), release(over.0, over.1), hover] {
        frame(&mut host, &mut app, p, Some(window));
    }
    assert_eq!(app.cur.view.look.launcher_width, pane.w + 40.0);
}

/// 修飾キーはセルのドラッグと同じ: Ctrl = 共有コピー / Ctrl+Shift = 独立コピー / Alt = スナップしない。
#[test]
fn 見出しのドラッグの修飾キーはセルのドラッグと同じ() {
    let (mut app, _a, _p) = build_app();
    let mut host: UiHost<AppData> = UiHost::no_redraw();
    let lanes = drive(&mut host, &mut app, PointerFrame::default()).lanes_rect;
    let mut dropped = |modifiers| {
        let to = (lanes.x + 201.5, lanes.y + 60.0);
        match drag_head(&mut host, &mut app, to, modifiers).1[..] {
            [LauncherIntent::DropSceneToArranger { to_start_beat, mode, .. }] => (to_start_beat, mode),
            ref other => panic!("アレンジへ置く intent が 1 つ出る: {other:?}"),
        }
    };

    let (snapped, mode) = dropped(Modifiers::default());
    assert_eq!(mode, ClipCopyMode::Move);
    assert_eq!(dropped(Modifiers { ctrl: true, ..Modifiers::default() }), (snapped, ClipCopyMode::CloneLinked));
    assert_eq!(
        dropped(Modifiers { ctrl: true, shift: true, ..Modifiers::default() }),
        (snapped, ClipCopyMode::CloneIndependent)
    );
    let (raw, _) = dropped(Modifiers { alt: true, ..Modifiers::default() });
    assert!(raw != snapped && (raw - snapped).abs() < 1.0, "Alt ならポインタの位置そのまま: {raw} / {snapped}");
}

/// 見えない行 (隠したレーン / 畳んだグループの中) に置かれる分は、見えているいちばん近い行に、枠だけのゴースト 1 つで出る。
#[test]
fn 見えない行に置かれる分は近い行に枠だけのゴーストで出る() {
    let (mut app, _a, _p) = build_app();
    let mut host: UiHost<AppData> = UiHost::no_redraw();
    app.handle_event(AppEvent::Launcher(LauncherEvent::CreateCell { row: LauncherRow::Track(2), scene_index: 0 }));
    app.edit_song(|song| {
        song.tracks.insert(0, Track { id: 3, next_clip_id: 1, ..Track::default() });
        song.ids.next_track_id = 4;
        for id in [1, 2] {
            song.track_by_id_mut(id).unwrap().parent_group_id = Some(3);
        }
        song.track_by_id_mut(2).unwrap().session_clips[0].clip.length_beats = 6.0;
        // トラック 1 の、画面に出していない音量のレーン。
        let mut lane = AutomationLane::new(AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume), 1.0);
        let content_id = song.alloc_content(ClipContent::Automation(Default::default()), String::new());
        lane.put_session_clip(SessionAutomationClip {
            scene_id: song.scenes[0].id,
            clip: AutomationClip { id: 1, length_beats: 2.0, content_id, ..AutomationClip::default() },
            launch: LaunchSettings::default(),
        });
        song.push_lane(1, lane);
    });
    let style = ArrangementStyle::from_theme(&app.theme);
    let lanes = drive(&mut host, &mut app, PointerFrame::default()).lanes_rect;
    // `(塗りのゴースト, 枠だけのゴースト)`
    let mut ghosts = |app: &mut AppData| -> (Vec<Rect>, Vec<Rect>) {
        let (scene, _) = drag_head(&mut host, app, (lanes.x + 100.0, lanes.y + 60.0), Modifiers::default());
        let with_fill = |fill: Color| -> Vec<Rect> {
            let ghost = |r: &&RectCommand| r.fill == fill && r.border == style.clip_selected_border && r.rect.x >= lanes.x;
            scene.iter_rects().filter(ghost).map(|r| r.rect).collect()
        };
        (with_fill(style.clip_selected_fill.with_alpha(0.6)), with_fill(Color::TRANSPARENT))
    };
    let (open, lane) = ghosts(&mut app);
    assert_eq!(open.len(), 3, "見えている行には、置かれるとおりに (短い方は繰り返す): {open:?}");
    let end = open.iter().map(|r| r.x + r.w).fold(0.0, f32::max);
    let ends_together = |r: Rect| (r.x + r.w - end).abs() < 0.5;
    assert!(matches!(lane[..], [r] if r.y == open[0].y && ends_together(r)), "隠したレーンの分はトラックの行: {lane:?}");

    // 先に出てくるセルが 1 回だけの短いものでも、まとめた枠は列の終わりまで伸びる。
    app.edit_song(|song| song.track_by_id_mut(1).unwrap().session_clips[0].launch.looping = false);
    app.cur.view.look.collapsed_groups.insert(3);
    let (shown, folded) = ghosts(&mut app);
    assert!(shown.is_empty(), "{shown:?}");
    assert!(matches!(folded[..], [r] if r.y < open[0].y && ends_together(r)), "畳んだら全部まとめて親の行: {folded:?}");
}

/// 着地する列の左端が横スクロールの外にあるとき、縦線は格子の端に出る (はみ出すと、トラックの見出しの上に立つか、消える)。
#[test]
fn 並べ替えの縦線は格子の外へ出ない() {
    let (mut app, _a, _p) = build_app();
    app.cur.view.look.launcher_scroll_scene = 1.4;
    let mut host: UiHost<AppData> = UiHost::no_redraw();
    let grid = drive(&mut host, &mut app, PointerFrame::default()).launcher.grid_rect;
    let line = ArrangementStyle::from_theme(&app.theme).reorder_drop_indicator;

    let (dragging, _) = drag_head(&mut host, &mut app, (grid.x + 1.0, grid.y + 60.0), Modifiers::default());
    let lines: Vec<Rect> = dragging.iter_rects().filter(|r| r.fill == line).map(|r| r.rect).collect();
    assert!(matches!(lines[..], [r] if (r.x + r.w * 0.5 - grid.x).abs() < 0.5), "{lines:?} / {grid:?}");
}

/// 帯の左の外で離すと、隠れている列の先頭ではなく、見えている左の端に入る。
#[test]
fn 帯の左の外で離しても見えている端に入る() {
    let (mut app, _a, _p) = build_app();
    app.edit_song(|song| {
        for _ in 0..8 {
            song.push_scene();
        }
    });
    app.cur.view.look.launcher_scroll_scene = 4.0;
    let mut host: UiHost<AppData> = UiHost::no_redraw();
    let resp = drive(&mut host, &mut app, PointerFrame::default());
    let grid = resp.launcher.grid_rect;
    let ids: Vec<u32> = app.cur.song_doc.song().scenes.iter().map(|s| s.id).collect();
    let head = resp.launcher.scene_rects.iter().find(|(id, ..)| *id == ids[6]).expect("見えている見出し").2;
    drive(&mut host, &mut app, press(body_x(head), head.y + head.h * 0.5));
    let to = (grid.x - 300.0, grid.y + 60.0);
    drive(&mut host, &mut app, hold(to.0, to.1));
    let intents = drive(&mut host, &mut app, release(to.0, to.1)).launcher.intents;
    assert_eq!(intents, [LauncherIntent::ReorderScenes { scene_ids: vec![ids[6]], gap: 4 }]);
}
