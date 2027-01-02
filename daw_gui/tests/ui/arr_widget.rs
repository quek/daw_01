//! S4b: arrangement widget を `AppData` 直結・`Edit<AppData>` 直発行に移設した後の
//! interaction 回帰テスト (旧 `arr_*.rs` の mirror + EditRequest 記録方式を置換)。
//!
//! ドライブ手順: `AppData` に Song を組み、`UiHost::<AppData>::frame` で press → (hold) →
//! release のフレーム列を `arrangement(app, ui, rect)` に流す。`UiHost::frame` は widget が
//! 発行した `Edit<AppData>` を `app` に自動 apply するので、**適用後の app 状態**を assert する。
//!
//! 幾何 (widget 固定レイアウト): ruler=20px / arranger 帯=18px (y∈[20,38)) / lanes は y≥38。
//! `arrange_header_w=0` / `arrange_zoom_x=64` (1 拍=64px) / `arrange_scroll_beat=0` / snap 無効で
//! beat→x = beat*64。 master row が lanes 先頭に 1 行入るので track 0 は `38 + row_h` から。
//!
//! r.md #87 (クリップランチャー): 帯はヘッダとレーンの**間**に入る。このファイルは
//! **アレンジ側**の interaction の回帰網なので、fixture は帯を `ArrangerOnly` に畳んで
//! 回す。畳んでも掴み代 ([`LAUNCHER_GRAB_W`]) は必ず残る仕様なので、**widget の原点を
//! その幅ぶん左へ出して `lanes` の左端と幅を従来どおりに保つ** — こうしないと
//! 全テストの x 定数が 6px ずれる。y は帯の影響を受けない。

#![allow(clippy::field_reassign_with_default)]

use std::sync::Arc;

use common::model::{
    AutomationClip, AutomationClipKey, AutomationContent, AutomationCurve, AutomationLane, AutomationPoint,
    AutomationPointKey, AutomationTarget, Clip, ClipContent, ContentId, MidiContent, Note, ParamRange, Section, TrackBuiltinParam,
};
use common::protocol::{AudioCommand, PluginCommand};
use tokio::sync::mpsc::{self, UnboundedReceiver};

use daw_gui::app::{track_with, AppData};
use daw_gui::dispatcher::{
    BackgroundDispatcher, JobDispatcher, NoopJobDispatcher, RecordingDispatcher,
};
use daw_gui::widgets::arrangement::arrangement;
use daw_ui_core::{FrameInput, PointerFrame, UiHost};
use daw_ui_platform::{Modifiers, PhysicalSize};
use daw_ui_renderer::{Color, Primitive, Rect, Scene};

/// r.md #87: ランチャー帯を畳みきっても残る掴み代 (`launcher::GRAB_W`)。
/// これが残るので「一度アレンジのみにしたら帯を戻せない」が起きない。
const LAUNCHER_GRAB_W: f32 = 12.0;
/// widget の矩形。 **原点を掴み代ぶん左へ出す**ので、`lanes` は従来どおり
/// `x = arrange_header_w` から幅 800 - `arrange_header_w` になる。
const WIDGET_RECT: Rect =
    Rect { x: -LAUNCHER_GRAB_W, y: 0.0, w: 800.0 + LAUNCHER_GRAB_W, h: 600.0 };
/// `lanes` の右端 (= 従来の `WIDGET_RECT.w`)。
const LANES_RIGHT: f32 = 800.0;
const ZOOM: f32 = 64.0;
const ROW_H: f32 = 50.0;
/// 帯 (arranger lane) の縦中央 y。
const SEC_Y: f32 = 29.0;

fn build_app() -> (AppData, UnboundedReceiver<AudioCommand>, UnboundedReceiver<PluginCommand>) {
    build_app_with_header(0.0)
}

/// header pane を踏むテスト用の fixture。 `arrange_header_w` 以外は `build_app()` と同一。
///
/// `build_app()` (= `build_app_with_header(0.0)`) では press 側 (`press_header::dispatch` の
/// `f.header_w > 0.0`) と描画側 (`header::draw_rows` の同ゲート) がともに丸ごと skip されるので、
/// header pane を踏むテストは `build_app_with_header(160.0)` (production default、`app.rs`) を使う。
///
/// **既存テストの座標定数 (`ZOOM` / `WIDGET_RECT.w` / `track0_y()` 等) を header 側と共有しないこと。**
/// `lanes.x` が 0 → 160 にずれ、`view.len_beats` も `640/64 = 10.0` に変わる (beat→x は
/// `160.0 + beat * ZOOM`)。`beat_per_px` は `len_beats / lanes.w` なので header_w に依らず `1/64`。
fn build_app_with_header(
    header_w: f32,
) -> (AppData, UnboundedReceiver<AudioCommand>, UnboundedReceiver<PluginCommand>) {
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
    // 決定的な pixel→beat 変換のため view 由来の ui_prefs を固定。
    app.cur.view.look.arrange_header_w = header_w;
    app.cur.view.look.arrange_zoom_x = ZOOM;
    app.cur.view.look.arrange_scroll_beat = 0.0;
    app.cur.view.look.arrange_track_row_h = ROW_H;
    app.cur.view.look.arrange_track_top = 0.0;
    app.cur.view.arrange_snap_enabled = false;
    // r.md #87: 帯は畳んだ状態で回す (このファイルはアレンジ側の回帰網)。
    app.cur.view.look.launcher_layout = common::model::LauncherLayout::ArrangerOnly;
    // r.md #157: コードトラックの帯も隠す (帯の interaction は `chord_band_widget.rs`)。
    // 出したままだと lanes が帯の高さ 20px ぶん下がり、このファイルの y 定数が全部ずれる。
    app.cur.view.look.chord_band.visible = false;
    app.cur.view.look.camera_lane = false;
    (app, audio_rx, plugin_rx)
}

/// header pane の右端 x (= ランチャー帯の左端)。 widget の原点が掴み代ぶん
/// 左へ出ているので、 header 相対の座標は `HEADER_W` ではなくここから測る。
fn header_right(header_w: f32) -> f32 {
    WIDGET_RECT.x + header_w
}

fn modifiers(ctrl: bool, shift: bool, alt: bool) -> Modifiers {
    Modifiers { ctrl, shift, alt, ..Modifiers::empty() }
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

fn frame(p: PointerFrame) -> FrameInput {
    let mut input = FrameInput::default();
    input.pointer = p;
    input
}

/// 1 フレーム走らせ、widget が発行した `Edit<AppData>` を `app` に自動 apply し、
/// **描かれた `Scene` を返す**。`primitives` は call order = z-order で並ぶ
/// (`ui/crates/renderer/src/scene.rs`)、つまり「何がどこに / どの順で描かれたか」を
/// ウィンドウを出さずにそのまま検証できる。
fn drive_scene(host: &mut UiHost<AppData>, app: &mut AppData, p: PointerFrame) -> Scene {
    let mut scene = Scene::new();
    let screen = PhysicalSize { width: WIDGET_RECT.w as u32, height: WIDGET_RECT.h as u32 };
    host.frame(app, &mut scene, screen, frame(p), |app, ui| {
        let _ = arrangement(app, ui, WIDGET_RECT);
    });
    scene
}

/// 1 フレーム走らせ、widget が発行した `Edit<AppData>` を `app` に自動 apply する。
fn drive(host: &mut UiHost<AppData>, app: &mut AppData, p: PointerFrame) {
    let _ = drive_scene(host, app, p);
}

/// `(x, y)` で押したまま `ms` とどまる (60Hz)。
fn linger(host: &mut UiHost<AppData>, app: &mut AppData, (x, y): (f32, f32), ms: u64) {
    let from = std::time::Instant::now();
    let screen = PhysicalSize { width: WIDGET_RECT.w as u32, height: WIDGET_RECT.h as u32 };
    for t in (0..=ms).step_by(16) {
        let input = FrameInput { now: Some(from + std::time::Duration::from_millis(t)), ..frame(hold(x, y, no_mods())) };
        host.frame(app, &mut Scene::new(), screen, input, |app, ui| {
            let _ = arrangement(app, ui, WIDGET_RECT);
        });
    }
}

/// [`drive`] と同じだが、`arrangement()` を呼ぶ **前に** widget 跨ぎの drag を
/// 始める (r.md #71 プラグインのコピー / 移動: インスペクタのチェーンから掴んだ
/// device を運んでいる最中、という状況を作る)。payload は `UiHost` が持つので、
/// 一度始めれば release まで後続フレームでも生きている。
fn drive_dragging(host: &mut UiHost<AppData>, app: &mut AppData, p: PointerFrame) {
    let mut scene = Scene::new();
    let screen = PhysicalSize { width: WIDGET_RECT.w as u32, height: WIDGET_RECT.h as u32 };
    host.frame(app, &mut scene, screen, frame(p), |app, ui| {
        if ui.dragging_kind().is_none() {
            ui.begin_drag(
                daw_gui::app::DEVICE_DRAG_KIND,
                daw_gui::app::DeviceDragPayload { device_ids: vec![1], source_track: 1 },
            );
        }
        let _ = arrangement(app, ui, WIDGET_RECT);
    });
}

fn no_mods() -> Modifiers {
    modifiers(false, false, false)
}

// ============================================================
// section (arranger 帯) drag / click
// ============================================================

fn add_section(app: &mut AppData, id: u32, start: f64, len: f64) {
    app.edit_song(|song| {
        song.sections.push(Section {
            id,
            name: "A".to_string(),
            color: [0.3, 0.4, 0.5],
            start_beat: start,
            len_beats: len,
        });
    });
}

fn section_start(app: &AppData, id: u32) -> Option<f64> {
    app.cur.song_doc.song().sections.iter().find(|s| s.id == id).map(|s| s.start_beat)
}

/// 帯中央 drag → 破壊的 move。
#[test]
fn section_center_drag_moves_section() {
    let (mut app, _a, _p) = build_app();
    add_section(&mut app, 7, 8.0, 2.0); // [8,10): x∈[512,640], center 576 (beat 9)
    let mut host = UiHost::no_redraw();
    drive(&mut host, &mut app, press(576.0, SEC_Y, no_mods()));
    drive(&mut host, &mut app, hold(400.0, SEC_Y, no_mods()));
    drive(&mut host, &mut app, release(192.0, SEC_Y, no_mods())); // beat 3 → delta -6 拍
    // anchor_start 8 + (-6) = 2、dest(2) <= a(8) なので section は 2.0 へ落ちる。
    assert!(
        section_start(&app, 7).is_some_and(|s| (s - 2.0).abs() < 1e-3),
        "section 7 は 8.0 → 2.0 へ移動: got {:?}",
        section_start(&app, 7)
    );
}

/// 帯右端 drag → resize (start 固定・len 変化、`apply_resize_section` は直接 set)。
#[test]
fn section_right_edge_drag_resizes() {
    let (mut app, _a, _p) = build_app();
    add_section(&mut app, 7, 2.0, 2.0); // [2,4): 右端 x=256
    let mut host = UiHost::no_redraw();
    drive(&mut host, &mut app, press(256.0, SEC_Y, no_mods()));
    drive(&mut host, &mut app, hold(288.0, SEC_Y, no_mods()));
    drive(&mut host, &mut app, release(320.0, SEC_Y, no_mods())); // +64px = +1 拍
    let s = app.cur.song_doc.song().sections.iter().find(|s| s.id == 7).cloned();
    assert!(
        s.as_ref().is_some_and(|s| (s.start_beat - 2.0).abs() < 1e-3 && (s.len_beats - 3.0).abs() < 1e-3),
        "start 2.0 固定・len 2.0→3.0: got {s:?}"
    );
}

/// 格子に乗っていない帯の端をクリックしただけでは、帯も undo の履歴も変わらない。
#[test]
fn a_click_on_a_section_edge_leaves_no_undo_step() {
    let (mut app, _a, _p) = build_app();
    add_section(&mut app, 7, 2.1, 1.7);
    app.cur.view.arrange_snap_enabled = true;
    let before = app.cur.song_doc.history_labels().len();
    for edge in [2.1, 3.8_f32] {
        let mut host = UiHost::no_redraw();
        drive(&mut host, &mut app, press(edge * ZOOM, SEC_Y, no_mods()));
        drive(&mut host, &mut app, release(edge * ZOOM, SEC_Y, no_mods()));
    }
    let s = &app.cur.song_doc.song().sections[0];
    assert_eq!((s.start_beat, s.len_beats), (2.1, 1.7));
    assert_eq!(app.cur.song_doc.history_labels().len(), before);
}

/// 空きレーンの範囲 drag → 新規 section 作成。
#[test]
fn section_empty_range_drag_creates_section() {
    let (mut app, _a, _p) = build_app();
    let before = app.cur.song_doc.song().sections.len();
    let mut host = UiHost::no_redraw();
    drive(&mut host, &mut app, press(64.0, SEC_Y, no_mods())); // beat 1.0
    drive(&mut host, &mut app, hold(200.0, SEC_Y, no_mods()));
    drive(&mut host, &mut app, release(320.0, SEC_Y, no_mods())); // beat 5.0 → len 4.0
    let secs = &app.cur.song_doc.song().sections;
    assert_eq!(secs.len(), before + 1, "1 件作成される");
    let s = secs.last().unwrap();
    assert!((s.start_beat - 1.0).abs() < 1e-3, "start 1.0: got {}", s.start_beat);
    assert!((s.len_beats - 4.0).abs() < 1e-3, "len 4.0: got {}", s.len_beats);
}

/// 帯中央の短 click → playhead ジャンプ (section.start) + 選択。
#[test]
fn section_short_click_jumps_and_selects() {
    let (mut app, _a, _p) = build_app();
    add_section(&mut app, 7, 2.0, 4.0);
    let mut host = UiHost::no_redraw();
    drive(&mut host, &mut app, press(256.0, SEC_Y, no_mods()));
    drive(&mut host, &mut app, release(258.0, SEC_Y, no_mods())); // 2px < 4px = click
    assert!(
        app.cur.transport.playhead_beat.is_some_and(|b| (b - 2.0).abs() < 1e-3),
        "playhead が section.start=2.0 へ: got {:?}",
        app.cur.transport.playhead_beat
    );
    assert!(
        app.cur.selection.selected_section_ids.contains(&7),
        "section 7 が選択される: got {:?}",
        app.cur.selection.selected_section_ids
    );
}

// ============================================================
// clip drag / select (track 0 は master row の下 = y∈[38+ROW_H, 38+2*ROW_H))
// ============================================================

/// track 0 上の clip の縦中央 y。master row 1 行 (ROW_H) を挟む。
fn track0_y() -> f32 {
    38.0 + ROW_H + ROW_H * 0.5
}

/// track0 行の**上端**。 クリップのヘッダ帯 (ラベル帯) はここから数 px。
fn track0_y_top() -> f32 {
    38.0 + ROW_H
}

fn add_midi_track_with_clip(app: &mut AppData, track_id: u32, clip_id: u32, start: f64, len: f64) {
    app.edit_song(|song| {
        // AppData::new の既定の 1 本を除去し、追加 track を row 0 (master 直下) に固定する。
        song.tracks.clear();
        let cid: ContentId = song.alloc_content_id();
        song.clip_contents.insert(
            cid,
            ClipContent::Midi(MidiContent {
                notes: vec![Note {
                    pitch: 60,
                    start_beat: 0.0,
                    duration_beats: 1.0,
                    velocity: 100,
                    ..Note::default()
                }],
                ..MidiContent::default()
            }),
        );
        song.tracks.push(track_with(|t| {
            t.id = track_id;
            t.clips = vec![Clip {
                id: clip_id,
                content_id: cid,
                start_beat: start,
                length_beats: len,
                ..Clip::default()
            }];
        }));
    });
}

fn clip_start(app: &AppData, track_id: u32, clip_id: u32) -> Option<f64> {
    app.cur.song_doc
        .song()
        .tracks
        .iter()
        .find(|t| t.id == track_id)
        .and_then(|t| t.clips.iter().find(|c| c.id == clip_id))
        .map(|c| c.start_beat)
}

/// clip の **ヘッダ帯** を drag → 位置移動 (start_beat が移動先へ)。
/// 本体 (ヘッダ以外) の drag は時間範囲になるので、移動はヘッダからだけ
/// (`docs/plan_range_selection.md` §3.1)。
#[test]
fn clip_header_drag_moves_clip() {
    let (mut app, _a, _p) = build_app();
    add_midi_track_with_clip(&mut app, 1, 10, 2.0, 4.0); // x∈[128,384], center 256
    // 行の上端 +2px = ラベル帯 (ヘッダ) の中。
    let y = track0_y_top() + 2.0;
    let mut host = UiHost::no_redraw();
    drive(&mut host, &mut app, press(256.0, y, no_mods()));
    drive(&mut host, &mut app, hold(320.0, y, no_mods()));
    drive(&mut host, &mut app, release(384.0, y, no_mods())); // +128px = +2 拍
    assert!(
        clip_start(&app, 1, 10).is_some_and(|s| (s - 4.0).abs() < 1e-3),
        "clip は 2.0 → 4.0 へ移動: got {:?}",
        clip_start(&app, 1, 10)
    );
}

/// 左端の近くで掴んだクリップを縦に引いても、画面は横へ流れない。左へ引けば流れる。
#[test]
fn clip_drag_scrolls_only_toward_the_edge() {
    let (mut app, _a, _p) = build_app();
    add_midi_track_with_clip(&mut app, 1, 10, 8.0, 4.0);
    app.cur.view.look.arrange_scroll_beat = 8.0;
    let (x, y) = (10.0, track0_y_top() + 2.0);
    let mut host = UiHost::no_redraw();
    drive(&mut host, &mut app, press(x, y, no_mods()));
    linger(&mut host, &mut app, (x, y + 40.0), 600);
    assert_eq!(app.cur.view.look.arrange_scroll_beat, 8.0);
    linger(&mut host, &mut app, (x - 8.0, y + 40.0), 600);
    assert!(app.cur.view.look.arrange_scroll_beat < 8.0);
}

/// 全部の行が見えている曲で下へ引き続けても、行は画面の外へ流れない。
#[test]
fn dragging_below_the_rows_keeps_them_in_view() {
    let (mut app, _a, _p) = build_app();
    add_midi_track_with_clip(&mut app, 1, 10, 2.0, 4.0);
    let mut host = UiHost::no_redraw();
    drive(&mut host, &mut app, press(256.0, track0_y_top() + 2.0, no_mods()));
    linger(&mut host, &mut app, (256.0, 2_000.0), 1_000);
    assert_eq!(app.cur.view.look.arrange_track_top, 0.0);
}

/// 行の無い余白 (最終行より下) へ運んだら、**新しいトラックを作って**そこへ落ちる
/// (Ableton Live と同じ。以前は一番下のトラックへ寄っていた)。
/// どれだけ下まで引いても増えるのは掴んだ行のぶんだけで、undo は 1 手。
#[test]
fn clip_dragged_below_the_last_row_lands_on_a_new_track() {
    let (mut app, _a, _p) = build_app();
    add_midi_track_with_clip(&mut app, 1, 10, 2.0, 4.0);
    let grab_y = track0_y_top() + 2.0;
    // 最終行の下端よりさらに 3 行ぶん下 (= 完全な余白)。
    let below = track0_y_top() + ROW_H * 4.0;
    let mut host = UiHost::no_redraw();
    drive(&mut host, &mut app, press(256.0, grab_y, no_mods()));
    drive(&mut host, &mut app, hold(256.0, below, no_mods()));
    drive(&mut host, &mut app, release(256.0, below, no_mods()));
    {
        let song = app.cur.song_doc.song();
        assert_eq!(song.tracks.len(), 2, "増えるのは 1 本だけ: {:?}", song.tracks.len());
        assert!(song.tracks[0].clips.is_empty(), "元のトラックからは離れる");
        assert_eq!(song.tracks[1].clips.len(), 1, "新しいトラックへ落ちる");
        assert!(
            (song.tracks[1].clips[0].start_beat - 2.0).abs() < 1e-3,
            "拍は動かない: {:?}",
            song.tracks[1].clips[0].start_beat
        );
    }
    let doc = &app.cur.song_doc;
    assert_eq!(doc.history_labels()[doc.history_current()], "クリップ移動", "履歴に操作名が付く");
    // トラックを足した編集と動かした編集で 1 undo 手 (操作は 1 回の drop)。
    app.handle_event(daw_gui::app::AppEvent::Undo);
    let song = app.cur.song_doc.song();
    assert_eq!(song.tracks.len(), 1, "undo 1 回で元通り");
    assert_eq!(song.tracks[0].clips.len(), 1);
}

/// clip の **本体** を drag → 時間範囲になる (クリップは動かない)。
#[test]
fn clip_body_drag_makes_a_time_range() {
    let (mut app, _a, _p) = build_app();
    add_midi_track_with_clip(&mut app, 1, 10, 2.0, 4.0);
    let y = track0_y(); // 行の縦中央 = 本体
    let mut host = UiHost::no_redraw();
    drive(&mut host, &mut app, press(256.0, y, no_mods()));
    drive(&mut host, &mut app, hold(320.0, y, no_mods()));
    drive(&mut host, &mut app, release(384.0, y, no_mods()));
    assert_eq!(clip_start(&app, 1, 10), Some(2.0), "クリップは動かない");
    let sel = app.cur.selection.time.as_ref().expect("時間範囲が立つ");
    assert!(
        (sel.start_beat - 4.0).abs() < 1e-3 && (sel.end_beat - 6.0).abs() < 1e-3,
        "掴んだ拍 4 〜 離した拍 6 が範囲: got {:?}",
        (sel.start_beat, sel.end_beat)
    );
}

/// clip 右端 drag → resize (length が伸びる)。
#[test]
fn clip_right_edge_drag_resizes() {
    let (mut app, _a, _p) = build_app();
    add_midi_track_with_clip(&mut app, 1, 10, 2.0, 4.0); // 右端 x=384
    let y = track0_y();
    let mut host = UiHost::no_redraw();
    drive(&mut host, &mut app, press(384.0, y, no_mods()));
    drive(&mut host, &mut app, hold(416.0, y, no_mods()));
    drive(&mut host, &mut app, release(448.0, y, no_mods())); // +64px = +1 拍
    let len = app
        .cur.song_doc
        .song()
        .tracks
        .iter()
        .find(|t| t.id == 1)
        .and_then(|t| t.clips.iter().find(|c| c.id == 10))
        .map(|c| c.length_beats);
    assert!(len.is_some_and(|l| (l - 5.0).abs() < 1e-3), "len 4.0 → 5.0: got {len:?}");
}

/// 格子に乗っていない端は、押して離しただけでは動かない (動くと、隣のクリップを上書きして消す)。引けば格子に乗り、Alt なら
/// 手ぶれほどの動きもそのまま効く。格子の 1 マスより短いクリップも、縮める向きに引いて伸びることはない。ふつうのクリップも、
/// オートメーションのクリップも同じ。
#[test]
fn an_off_grid_clip_edge_moves_only_when_dragged() {
    const PX: f64 = 1.0 / ZOOM as f64;
    const CLIP: (f64, f64) = (1.1, 3.8);
    const SHORT: (f64, f64) = (1.1, 1.2);
    fn midi((start, end): (f64, f64)) -> AppData {
        let (mut app, _a, _p) = build_app();
        add_midi_track_with_clip(&mut app, 1, 10, start, end - start);
        app
    }
    fn lane((start, end): (f64, f64)) -> AppData {
        let (mut app, _a, _p) = app_with_bend_lane(0.0, (0.2, 1.8), AutomationCurve::Linear);
        app.edit_song(|song| {
            let clip = &mut song.tracks[0].automation_lanes[0].clips[0];
            (clip.start_beat, clip.length_beats) = (start, end - start);
        });
        app
    }
    fn midi_span(app: &AppData) -> (f64, f64) {
        let clip = &app.cur.song_doc.song().tracks[0].clips[0];
        (clip.start_beat, clip.start_beat + clip.length_beats)
    }
    fn lane_span(app: &AppData) -> (f64, f64) {
        let clip = &app.cur.song_doc.song().tracks[0].automation_lanes[0].clips[0];
        (clip.start_beat, clip.start_beat + clip.length_beats)
    }
    type Kind = (&'static str, fn((f64, f64)) -> AppData, fn(&AppData) -> (f64, f64));
    let kinds: [Kind; 2] = [("クリップ", midi, midi_span), ("オートメーション", lane, lane_span)];
    // (クリップの (頭, 終わり), 掴む端, 引く px, Alt, 離した後の (頭, 終わり))。格子は 0.25 拍。
    let cases = [
        (CLIP, CLIP.0, 2.0, false, CLIP),
        (CLIP, CLIP.1, -3.0, false, CLIP),
        (CLIP, CLIP.0, 20.0, false, (1.5, CLIP.1)),
        (CLIP, CLIP.1, 20.0, false, (CLIP.0, 4.0)),
        (CLIP, CLIP.0, 2.0, true, (CLIP.0 + 2.0 * PX, CLIP.1)),
        (CLIP, CLIP.1, -3.0, true, (CLIP.0, CLIP.1 - 3.0 * PX)),
        (SHORT, SHORT.1, -6.0, false, SHORT),
        (SHORT, SHORT.1, 10.0, false, (SHORT.0, 1.25)),
    ];
    for (name, make, span) in kinds {
        for (clip, edge, dx, alt, want) in cases {
            let mut app = make(clip);
            app.cur.view.arrange_snap_enabled = true;
            app.cur.view.arrange_snap_choice = 3; // 1/16
            let y = if name == "クリップ" { track0_y() } else { lane_clip_rect(&mut app).y + 4.0 };
            let x = edge as f32 * ZOOM;
            let m = modifiers(false, false, alt);
            let mut host = UiHost::no_redraw();
            drive(&mut host, &mut app, press(x, y, no_mods()));
            drive(&mut host, &mut app, hold(x + dx, y, m));
            drive(&mut host, &mut app, release(x + dx, y, m));
            let got = span(&app);
            assert!(
                (got.0 - want.0).abs() < 1e-4 && (got.1 - want.1).abs() < 1e-4,
                "{name}: 端 {edge} を {dx} px (Alt {alt}) → {got:?}、期待 {want:?}"
            );
        }
    }
}

/// 格子の 1 マスより短いクリップの端をクリックしても、長さも、すぐ後ろの隣も変わらない。
#[test]
fn a_click_on_a_short_clip_edge_keeps_its_neighbour() {
    let (mut app, _a, _p) = build_app();
    add_midi_track_with_clip(&mut app, 1, 10, 1.125, 0.125);
    app.edit_song(|song| {
        let mut next = song.tracks[0].clips[0].clone();
        (next.id, next.start_beat, next.length_beats) = (11, 1.25, 1.0);
        song.tracks[0].clips.push(next);
    });
    app.cur.view.arrange_snap_enabled = true;
    app.cur.view.arrange_snap_choice = 3; // 1/16
    for edge in [1.125, 1.25 - 1.0 / 64.0_f32] {
        let mut host = UiHost::no_redraw();
        drive(&mut host, &mut app, press(edge * ZOOM, track0_y(), no_mods()));
        drive(&mut host, &mut app, release(edge * ZOOM, track0_y(), no_mods()));
    }
    let clips = &app.cur.song_doc.song().tracks[0].clips;
    let spans: Vec<_> = clips.iter().map(|c| (c.start_beat, c.length_beats)).collect();
    assert_eq!(spans, [(1.125, 0.125), (1.25, 1.0)]);
}

/// clip 短 click → その clip が選択される。
#[test]
fn clip_short_click_selects() {
    let (mut app, _a, _p) = build_app();
    add_midi_track_with_clip(&mut app, 1, 10, 2.0, 4.0);
    let y = track0_y();
    let mut host = UiHost::no_redraw();
    drive(&mut host, &mut app, press(256.0, y, no_mods()));
    drive(&mut host, &mut app, release(258.0, y, no_mods()));
    assert!(
        app.selected_clip_refs().iter().any(|k| k.track_id == 1 && k.clip_id == 10),
        "clip (1,10) が選択される: got {:?}",
        app.selected_clip_refs()
    );
}

/// r.md #14 回帰: context menu (popup) が開いている間の click は、 背景の
/// arrangement に届いても clip 選択をクリアしない。 修正前は「Make Unique」等の
/// menu item click が空きレーン click と誤判定され、 実行前に複数選択が消えていた。
#[test]
fn popup_open_click_does_not_clear_clip_selection() {
    let (mut app, _a, _p) = build_app();
    add_midi_track_with_clip(&mut app, 1, 10, 2.0, 4.0);
    let y = track0_y();
    let mut host = UiHost::no_redraw();
    // まず clip を選択。
    drive(&mut host, &mut app, press(256.0, y, no_mods()));
    drive(&mut host, &mut app, release(258.0, y, no_mods()));
    assert!(!app.selected_clip_refs().is_empty(), "precondition: clip 選択済み");

    // popup を開いた状態で「空きレーン上の click」相当 (clip の無い x) を送る。
    // ガードが効いていれば選択はクリアされない。
    let screen = PhysicalSize { width: WIDGET_RECT.w as u32, height: WIDGET_RECT.h as u32 };
    let empty_x = 700.0; // clip [2,4) (x∈[128,256]) の外
    for p in [press(empty_x, y, no_mods()), release(empty_x, y, no_mods())] {
        let mut scene = Scene::new();
        host.frame(&mut app, &mut scene, screen, frame(p), |app, ui| {
            // context menu が開いている状況を模す (毎フレーム open で open_popups を維持)。
            ui.open_popup("test_ctx_menu", WIDGET_RECT, true);
            let _ = arrangement(app, ui, WIDGET_RECT);
        });
    }
    assert!(
        !app.selected_clip_refs().is_empty(),
        "popup が開いている間の click では clip 選択がクリアされない (r.md #14)"
    );
}


// ============================================================
// r.md #68 / #70: 描画そのものの回帰 (Scene の primitive を直接見る)
//
// `Scene::primitives` は call order = z-order で並ぶので、「中身がどこに描かれたか」
// 「どちらが手前か」 をウィンドウを出さずに検証できる。 どちらの症状も
// build / clippy / 既存 test をすり抜けるクラス (見た目だけが壊れる) なので、
// ここで固定する。
// ============================================================

/// MIDI clip 1 件 + ノート 1 件 (content-local 位置を指定できる版)。
fn add_midi_track_with_note(
    app: &mut AppData,
    track_id: u32,
    clip_id: u32,
    start: f64,
    len: f64,
    note_start: f64,
    note_len: f64,
) {
    app.edit_song(|song| {
        song.tracks.clear();
        let cid: ContentId = song.alloc_content_id();
        song.clip_contents.insert(
            cid,
            ClipContent::Midi(MidiContent {
                notes: vec![Note {
                    pitch: 60,
                    start_beat: note_start,
                    duration_beats: note_len,
                    velocity: 100,
                    ..Note::default()
                }],
                ..MidiContent::default()
            }),
        );
        song.tracks.push(track_with(|t| {
            t.id = track_id;
            t.clips = vec![Clip {
                id: clip_id,
                content_id: cid,
                start_beat: start,
                length_beats: len,
                ..Clip::default()
            }];
        }));
    });
}

/// clip 行に描かれた **MIDI ノートの矩形** を (x, w) で拾う。
///
/// `draw_clip_midi_inner` のノートは「枠なし・角丸なし」 の小さな rect。 同じ行の他の
/// rect とは形で切り分く: 行背景 / lane 区切りは全幅、 clip クローム (元 clip と
/// ゴースト) は行高いっぱい、 選択リングは枠付き。 ノートの高さは pitch レンジから
/// 決まるので行高よりずっと小さい。
fn note_rects(scene: &Scene, row_center_y: f32) -> Vec<(f32, f32)> {
    let band_top = row_center_y - ROW_H * 0.5;
    let band_bottom = row_center_y + ROW_H * 0.5;
    let mut out: Vec<(f32, f32)> = scene
        .primitives
        .iter()
        .filter_map(|p| match p {
            Primitive::Rect(c) => Some(c),
            _ => None,
        })
        .filter(|c| {
            c.border_width == 0.0
                && c.radius == [0.0; 4]
                && c.rect.h < ROW_H * 0.5
                && c.rect.w < WIDGET_RECT.w * 0.5
                && c.rect.y >= band_top
                && c.rect.y + c.rect.h <= band_bottom
        })
        .map(|c| (c.rect.x, c.rect.w))
        .collect();
    out.sort_by(|a, b| a.partial_cmp(b).expect("finite rect"));
    out
}

fn assert_close(got: (f32, f32), want: (f32, f32), what: &str) {
    assert!(
        (got.0 - want.0).abs() < 1.5 && (got.1 - want.1).abs() < 1.5,
        "{what}: got (x={}, w={}), want (x={}, w={})",
        got.0,
        got.1,
        want.0,
        want.1
    );
}

/// r.md #68 本体: **右端を引っ張ってもノートは伸びない**。
///
/// 修正前はドラッグゴーストが「drag 後の矩形 × drag 前のクリップ長」 でノートを描いて
/// いたため、 4 拍 → 8 拍に伸ばすとノート間隔もノート長もちょうど 2 倍になった
/// (= time-stretch と pixel 一致する絵)。
#[test]
fn right_edge_trim_does_not_stretch_midi_notes() {
    let (mut app, _a, _p) = build_app();
    // clip [2,6) = x∈[128,384]、ノートは content 拍 1..2 (= 曲の 3..4 拍 = x∈[192,256])。
    add_midi_track_with_note(&mut app, 1, 10, 2.0, 4.0, 1.0, 1.0);
    let y = track0_y();
    let mut host = UiHost::no_redraw();

    let before = note_rects(&drive_scene(&mut host, &mut app, PointerFrame::default()), y);
    assert_eq!(before.len(), 1, "ドラッグ前はノート 1 本: got {before:?}");
    assert_close(before[0], (192.0, 64.0), "ドラッグ前");

    // 右端 (x=384) を掴んで +4 拍 (256px) 伸ばす → clip [2,10)。
    drive(&mut host, &mut app, press(384.0, y, no_mods()));
    let during = note_rects(&drive_scene(&mut host, &mut app, hold(640.0, y, no_mods())), y);
    assert_eq!(during.len(), 2, "元 clip とゴーストで 2 本: got {during:?}");
    for (i, r) in during.iter().enumerate() {
        assert_close(*r, before[0], &format!("ドラッグ中 {i} 本目 (トリムでは動かない)"));
    }

    drive(&mut host, &mut app, release(640.0, y, no_mods()));
    let after = note_rects(&drive_scene(&mut host, &mut app, PointerFrame::default()), y);
    assert_eq!(after.len(), 1, "確定後はノート 1 本: got {after:?}");
    assert_close(after[0], before[0], "確定後 (プレビューと一致)");
}

/// r.md #68: **Shift + 端ドラッグ (= 本物の time-stretch) では伸びる**。
/// しかもプレビューと確定結果が一致する (修正前は「ゴーストは伸びるが commit は
/// トリム」「オーディオはその逆」 という preview ≠ commit が両方向に起きていた)。
#[test]
fn shift_right_edge_stretch_preview_matches_commit() {
    let (mut app, _a, _p) = build_app();
    add_midi_track_with_note(&mut app, 1, 10, 2.0, 4.0, 1.0, 1.0);
    let y = track0_y();
    let shift = modifiers(false, true, false);
    let mut host = UiHost::no_redraw();

    let before = note_rects(&drive_scene(&mut host, &mut app, PointerFrame::default()), y);
    assert_close(before[0], (192.0, 64.0), "ドラッグ前");

    // Shift + 右端 drag で 4 拍 → 8 拍 (factor 2、pivot = 左端 = 拍 2)。
    // ノート (曲の 3..4 拍) は 4..6 拍へ → x∈[256,384]、幅は 2 倍。
    drive(&mut host, &mut app, press(384.0, y, shift));
    let during = note_rects(&drive_scene(&mut host, &mut app, hold(640.0, y, shift)), y);
    assert_eq!(during.len(), 2, "元 clip とゴーストで 2 本: got {during:?}");

    drive(&mut host, &mut app, release(640.0, y, shift));
    let after = note_rects(&drive_scene(&mut host, &mut app, PointerFrame::default()), y);
    assert_eq!(after.len(), 1, "確定後はノート 1 本: got {after:?}");
    assert_close(after[0], (256.0, 128.0), "確定後 (伸縮している)");
    // ゴーストのどちらか一方が確定結果と一致する (= 見えていたとおりに確定した)。
    assert!(
        during.iter().any(|r| (r.0 - after[0].0).abs() < 1.5 && (r.1 - after[0].1).abs() < 1.5),
        "ゴーストに確定結果と同じ絵が含まれる: during={during:?} after={after:?}"
    );
}

/// r.md #68: 左端ドラッグでは **中身が絶対時間に留まり、掴んだ端が中身の上を滑る**。
/// 修正前はゴーストの原点が「窓の左端」 だったので波形 / ノートが掴んだ端に付いてきて
/// いた (確定時は `content_offset_beats += δ` で留まるので preview ≠ commit)。
#[test]
fn left_edge_trim_keeps_content_in_place() {
    let (mut app, _a, _p) = build_app();
    // clip [2,6)、ノートは content 拍 2..3 (= 曲の 4..5 拍 = x∈[256,320])。
    add_midi_track_with_note(&mut app, 1, 10, 2.0, 4.0, 2.0, 1.0);
    let y = track0_y();
    let mut host = UiHost::no_redraw();

    let before = note_rects(&drive_scene(&mut host, &mut app, PointerFrame::default()), y);
    assert_close(before[0], (256.0, 64.0), "ドラッグ前");

    // 左端 (x=128) を掴んで +1 拍 (64px) 右へ → clip [3,6) / content_offset 1。
    drive(&mut host, &mut app, press(128.0, y, no_mods()));
    let during = note_rects(&drive_scene(&mut host, &mut app, hold(192.0, y, no_mods())), y);
    assert_eq!(during.len(), 2, "元 clip とゴーストで 2 本: got {during:?}");
    for (i, r) in during.iter().enumerate() {
        assert_close(*r, before[0], &format!("ドラッグ中 {i} 本目 (端に付いてこない)"));
    }

    drive(&mut host, &mut app, release(192.0, y, no_mods()));
    let after = note_rects(&drive_scene(&mut host, &mut app, PointerFrame::default()), y);
    assert_close(after[0], before[0], "確定後 (プレビューと一致)");
}

/// r.md #70: **ドラッグ中の Arranger 帯は最前面**。
///
/// 帯は不透明 fill で、`sections` は `start_beat` 昇順。 修正前は drag 対象を base
/// ループの中で並び順のまま描いていたので、 右へ動かすと後から描かれる隣の帯に
/// 塗り + 帯名ごと食われていた。
#[test]
fn dragged_section_band_is_drawn_in_front() {
    let (mut app, _a, _p) = build_app();
    let red = [1.0, 0.0, 0.0];
    let green = [0.0, 1.0, 0.0];
    app.edit_song(|song| {
        song.sections.clear();
        for (id, start, color) in [(1_u32, 0.0_f64, red), (2, 4.0, green)] {
            song.sections.push(Section {
                id,
                name: "S".to_string(),
                color,
                start_beat: start,
                len_beats: 4.0,
            });
        }
    });
    let fill_index = |scene: &Scene, rgb: [f32; 3]| -> Option<usize> {
        let want = Color::rgb(rgb[0], rgb[1], rgb[2]);
        scene.primitives.iter().position(|p| match p {
            Primitive::Rect(c) => {
                c.fill.r == want.r && c.fill.g == want.g && c.fill.b == want.b && c.fill.a == want.a
            }
            _ => false,
        })
    };
    let mut host = UiHost::no_redraw();
    // 帯 1 = [0,4) (x∈[0,256]) の中央を掴んで +3 拍 (192px) 右へ → [3,7) で帯 2 に重なる。
    drive(&mut host, &mut app, press(128.0, SEC_Y, no_mods()));
    let scene = drive_scene(&mut host, &mut app, hold(320.0, SEC_Y, no_mods()));
    let dragged = fill_index(&scene, red).expect("掴んでいる帯 (赤) が描かれている");
    let other = fill_index(&scene, green).expect("動かしていない帯 (緑) が描かれている");
    assert!(
        dragged > other,
        "掴んでいる帯が後に (= 手前に) 描かれる: dragged={dragged} other={other}"
    );
}

/// r.md #68: **長い動画クリップを横スクロールして先頭が画面外に出ても、
/// サムネイルは見え続ける** (= ユーザー報告そのもの)。
///
/// 旧実装は 1 枚を clip 矩形に aspect-fit していたので、クリップの中央が
/// 画面外にあると 1 枚も見えなかった。 REAPER の "Center/tile image" と同じく
/// content 原点を位相に敷き詰めるので、可視域は常にタイルで埋まる。
#[test]
fn video_clip_thumbnails_tile_across_the_visible_range() {
    use std::num::NonZeroU32;
    use std::path::PathBuf;

    use common::model::{VideoContent, VideoEvent, VideoSource, VideoSourcePath};
    use daw_ui_renderer::TextureHandle;

    let (mut app, _a, _p) = build_app();
    app.edit_song(|song| {
        song.tracks.clear();
        song.media.video_sources.insert(
            1,
            VideoSource {
                path: VideoSourcePath::Absolute(PathBuf::from("dummy.mp4")),
                width: 1920,
                height: 1080,
                framerate: 30.0,
                duration_micros: 60_000_000,
                codec: "h264".to_string(),
                audio_source_id: None,
            },
        );
        let cid: ContentId = song.alloc_content_id();
        song.clip_contents.insert(
            cid,
            ClipContent::Video(VideoContent::of(vec![VideoEvent {
                    source_id: 1,
                    event_start_in_clip_beats: 0.0,
                    event_length_beats: 64.0,
                    ..VideoEvent::default()
                }])),
        );
        song.tracks.push(track_with(|t| {
            t.id = 1;
            t.clips = vec![Clip {
                id: 10,
                content_id: cid,
                start_beat: 0.0,
                length_beats: 64.0,
                ..Clip::default()
            }];
        }));
    });
    app.cur.peph
        .video_texture_cache
        .insert(1, TextureHandle::from_raw(NonZeroU32::new(9).unwrap()));

    let mut host = UiHost::no_redraw();
    let tiles_now = |host: &mut UiHost<AppData>, app: &mut AppData| -> Vec<Rect> {
        drive_scene(host, app, PointerFrame::default())
            .primitives
            .iter()
            .filter_map(|p| match p {
                Primitive::Texture(q) => Some(q.rect),
                _ => None,
            })
            .collect()
    };
    // クリップ先頭が画面内 → 途中まで横スクロール、の 2 状態で確認する。
    // 2 回目はカリング範囲が変わるので、cached 層が scroll で再構築されないと
    // タイルが古い可視域のまま残る (= viewport_key に start_beat が入っている前提の回帰)。
    for (scroll, what) in [(0.0_f64, "先頭が画面内"), (20.0, "先頭が画面外")] {
        app.cur.view.look.arrange_scroll_beat = scroll;
        let tiles = tiles_now(&mut host, &mut app);
        assert!(tiles.len() >= 2, "{what}: 可視域がタイルで埋まる: got {} 枚", tiles.len());
        // 全タイル同寸 (= クリップ長でも位置でも大きさが変わらない)。
        let w0 = tiles[0].w;
        for t in &tiles {
            assert!((t.w - w0).abs() < 1e-3, "{what}: タイルは全部同寸: {t:?} vs w={w0}");
        }
        // 可視域 (lanes 全幅) を覆う。
        let left = tiles.iter().fold(f32::MAX, |m, t| m.min(t.x));
        let right = tiles.iter().fold(f32::MIN, |m, t| m.max(t.x + t.w));
        assert!(left <= 0.0, "{what}: 左端まで届く: got {left}");
        assert!(right >= LANES_RIGHT, "{what}: 右端まで届く: got {right}");
    }
}

/// 左端を trim したクリップ (窓が content の途中から始まる) の Shift + 右端ドラッグでも、
/// ゴーストと確定結果が一致する。 伸縮は content の拍の軸と窓の起点を同じ倍率にするので、
/// ゴーストの窓の起点も倍率ぶん動く (トリムの「起点は Δstart だけ進む」とは別の規則)。
#[test]
fn shift_stretch_of_a_left_trimmed_clip_previews_the_commit() {
    let (mut app, _a, _p) = build_app();
    // clip [2,6) の窓は content 1 拍目から。 ノートは content 拍 2..3 (= 曲の 3..4 拍)。
    add_midi_track_with_note(&mut app, 1, 10, 2.0, 4.0, 2.0, 1.0);
    app.edit_song(|song| song.tracks[0].clips[0].content_offset_beats = 1.0);
    let y = track0_y();
    let shift = modifiers(false, true, false);
    let mut host = UiHost::no_redraw();

    let before = note_rects(&drive_scene(&mut host, &mut app, PointerFrame::default()), y);
    assert_close(before[0], (192.0, 64.0), "ドラッグ前");

    // 4 拍 → 8 拍 (factor 2、pivot = 左端 = 拍 2)。 ノート (曲の 3..4 拍) は 4..6 拍へ。
    drive(&mut host, &mut app, press(384.0, y, shift));
    let during = note_rects(&drive_scene(&mut host, &mut app, hold(640.0, y, shift)), y);
    drive(&mut host, &mut app, release(640.0, y, shift));
    let after = note_rects(&drive_scene(&mut host, &mut app, PointerFrame::default()), y);
    assert_eq!(after.len(), 1, "確定後はノート 1 本: got {after:?}");
    assert_close(after[0], (256.0, 128.0), "確定後 (左端から 2 倍の距離)");
    assert!(
        during.iter().any(|r| (r.0 - after[0].0).abs() < 1.5 && (r.1 - after[0].1).abs() < 1.5),
        "ゴーストに確定結果と同じ絵が含まれる: during={during:?} after={after:?}"
    );
}

/// r.md #152: 動画クリップの Shift + 左端ドラッグ (time-stretch) では、ゴーストのサムネイルが
/// 確定後と同じ位相で並ぶ。 伸縮は event を新しい左端へ写すので、タイルの並びは掴んだ端に
/// 付いてくる (トリムなら中身は動かず、タイルは元の位相のまま)。
#[test]
fn shift_left_edge_stretch_of_a_video_clip_previews_the_committed_thumbnails() {
    use std::num::NonZeroU32;
    use std::path::PathBuf;

    use common::model::{VideoContent, VideoEvent, VideoSource, VideoSourcePath};
    use daw_ui_renderer::TextureHandle;

    let (mut app, _a, _p) = build_app();
    app.edit_song(|song| {
        song.tracks.clear();
        song.media.video_sources.insert(
            1,
            VideoSource {
                path: VideoSourcePath::Absolute(PathBuf::from("dummy.mp4")),
                width: 1920,
                height: 1080,
                framerate: 30.0,
                duration_micros: 2_000_000,
                codec: "h264".to_string(),
                audio_source_id: None,
            },
        );
        let cid: ContentId = song.alloc_content_id();
        song.clip_contents.insert(
            cid,
            ClipContent::Video(VideoContent::of(vec![VideoEvent {
                    source_id: 1,
                    event_length_beats: 4.0,
                    source_end_micros: 2_000_000,
                    ..VideoEvent::default()
                }])),
        );
        song.tracks.push(track_with(|t| {
            t.id = 1;
            t.clips = vec![Clip { id: 10, content_id: cid, start_beat: 2.0, length_beats: 4.0, ..Clip::default() }];
        }));
    });
    app.cur.peph
        .video_texture_cache
        .insert(1, TextureHandle::from_raw(NonZeroU32::new(9).unwrap()));

    let tile_xs = |scene: &Scene| -> Vec<f32> {
        scene
            .primitives
            .iter()
            .filter_map(|p| match p {
                Primitive::Texture(q) => Some(q.rect.x),
                _ => None,
            })
            .collect()
    };
    let y = track0_y();
    let shift = modifiers(false, true, false);
    let mut host = UiHost::no_redraw();
    let before = tile_xs(&drive_scene(&mut host, &mut app, PointerFrame::default()));
    assert!(before.iter().any(|x| (x - 128.0).abs() < 0.5), "ドラッグ前は clip の左端 (拍 2) が位相: {before:?}");

    // 左端 (x=128) を +2 拍 (128px) 右へ → clip [4,6) (右端固定、長さ半分 = 2 倍速)。
    drive(&mut host, &mut app, press(128.0, y, shift));
    let during = tile_xs(&drive_scene(&mut host, &mut app, hold(256.0, y, shift)));
    drive(&mut host, &mut app, release(256.0, y, shift));
    let after = tile_xs(&drive_scene(&mut host, &mut app, PointerFrame::default()));

    assert!(after.iter().any(|x| (x - 256.0).abs() < 0.5), "確定後は新しい左端 (拍 4) が位相: {after:?}");
    for x in &after {
        assert!(
            during.iter().any(|d| (d - x).abs() < 0.5),
            "確定後のタイル x={x} がゴーストにも在る: during={during:?}"
        );
    }
    let song = app.cur.song_doc.song();
    let events = song.clip_contents[&song.tracks[0].clips[0].content_id].video_events().expect("video");
    assert!((events[0].speed - 2.0).abs() < 1e-9, "長さ半分 = 2 倍速 (got {})", events[0].speed);
}

/// r.md #71 (ユーザー報告そのもの): 「Break を 2 まで D&D しても元に戻ってしまいます。
/// その先の C まで D&D すると Break と 2 が入れかわります。」
///
/// 帯を **右隣の帯の位置** まで引っ張ったら、その場で入れかわること (1 つ先まで
/// 引っ張らないと届かない = 1 セクションぶんのズレが無いこと)。 併せて
/// **ドラッグ中に見えていた位置と確定後の位置が一致する** (overlay == commit) ことも見る。
#[test]
fn section_drag_onto_next_band_swaps_and_lands_where_previewed() {
    let (mut app, _a, _p) = build_app();
    let colors = [[1.0_f32, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    app.edit_song(|song| {
        song.sections.clear();
        // Break[0,4) = 赤 / 2[4,8) = 緑 / C[8,12) = 青。1 拍 = 64px。
        for (i, (id, start)) in [(1_u32, 0.0_f64), (2, 4.0), (3, 8.0)].into_iter().enumerate() {
            song.sections.push(Section {
                id,
                name: format!("S{id}"),
                color: colors[i],
                start_beat: start,
                len_beats: 4.0,
            });
        }
    });
    let band_rect = |scene: &Scene, rgb: [f32; 3]| -> Option<Rect> {
        let want = Color::rgb(rgb[0], rgb[1], rgb[2]);
        scene.primitives.iter().find_map(|p| match p {
            Primitive::Rect(c)
                if c.fill.r == want.r
                    && c.fill.g == want.g
                    && c.fill.b == want.b
                    && c.fill.a == want.a =>
            {
                Some(c.rect)
            }
            _ => None,
        })
    };
    let starts = |app: &AppData| -> Vec<(u32, f64)> {
        app.cur.song_doc.song().sections.iter().map(|s| (s.id, s.start_beat)).collect()
    };

    let mut host = UiHost::no_redraw();
    // Break の中央 (x=128) を掴んで、2 の中央 (x=384) まで運ぶ = +4 拍。
    drive(&mut host, &mut app, press(128.0, SEC_Y, no_mods()));
    let scene = drive_scene(&mut host, &mut app, hold(384.0, SEC_Y, no_mods()));
    let previewed = band_rect(&scene, colors[0]).expect("ドラッグ中の帯 (赤) が描かれている");
    assert!(
        (previewed.x - 256.0).abs() < 1.0,
        "ゴーストは 2 の位置 (拍 4 = x256) に見えている: got {}",
        previewed.x
    );

    drive(&mut host, &mut app, release(384.0, SEC_Y, no_mods()));
    assert_eq!(
        starts(&app),
        vec![(2, 0.0), (1, 4.0), (3, 8.0)],
        "Break と 2 が入れかわる (元に戻らない / 1 つ先へ飛ばない)"
    );

    // overlay == commit: 確定後に描かれる赤帯が、ドラッグ中に見えていた位置と同じ。
    let scene = drive_scene(&mut host, &mut app, PointerFrame::default());
    let committed = band_rect(&scene, colors[0]).expect("確定後の帯 (赤)");
    assert!(
        (committed.x - previewed.x).abs() < 1.0 && (committed.w - previewed.w).abs() < 1.0,
        "見えていた位置に落ちる: preview={previewed:?} committed={committed:?}"
    );
}

/// r.md #71: 帯に **食い込む** 位置まで引っ張ったときも、ゴーストは「実際に着地する位置」 を
/// 見せる (= overlay == commit)。 解決を commit 側だけに入れると、見えていた位置と違う所に
/// 落ちるという別のバグになる。
#[test]
fn section_drag_preview_shows_the_resolved_landing_position() {
    let (mut app, _a, _p) = build_app();
    let red = [1.0_f32, 0.0, 0.0];
    app.edit_song(|song| {
        song.sections.clear();
        for (id, start, color) in [
            (1_u32, 0.0_f64, red),
            (2, 4.0, [0.0, 1.0, 0.0]),
            (3, 8.0, [0.0, 0.0, 1.0]),
        ] {
            song.sections.push(Section {
                id,
                name: format!("S{id}"),
                color,
                start_beat: start,
                len_beats: 4.0,
            });
        }
    });
    let red_x = |scene: &Scene| -> Option<f32> {
        let want = Color::rgb(red[0], red[1], red[2]);
        scene.primitives.iter().find_map(|p| match p {
            Primitive::Rect(c)
                if c.fill.r == want.r && c.fill.g == want.g && c.fill.b == want.b =>
            {
                Some(c.rect.x)
            }
            _ => None,
        })
    };

    let mut host = UiHost::no_redraw();
    // Break の中央を +5 拍 (320px) 引っ張る。素の落とし先 (拍 5) は C の位置に食い込むので、
    // 近い方の境界 (拍 4) へ解決される。
    drive(&mut host, &mut app, press(128.0, SEC_Y, no_mods()));
    let scene = drive_scene(&mut host, &mut app, hold(448.0, SEC_Y, no_mods()));
    let previewed = red_x(&scene).expect("ドラッグ中の帯 (赤)");
    assert!(
        (previewed - 256.0).abs() < 1.0,
        "ゴーストは解決後の位置 (拍 4 = x256) に出る (拍 5 = x320 ではない): got {previewed}"
    );

    drive(&mut host, &mut app, release(448.0, SEC_Y, no_mods()));
    let landed = app.cur.song_doc.song().sections.iter().find(|s| s.id == 1).map(|s| s.start_beat);
    assert_eq!(landed, Some(4.0), "見えていた拍 4 に落ちる");
    let scene = drive_scene(&mut host, &mut app, PointerFrame::default());
    let committed = red_x(&scene).expect("確定後の帯 (赤)");
    assert!(
        (committed - previewed).abs() < 1.0,
        "overlay == commit: preview={previewed} committed={committed}"
    );
}

// ============================================================
// r.md #77 §9-B: 分割で崩れうる 3 種を機械で止める
//
// 1. 押した場所ごとに何が起きるか (header pane 系は `build_app_with_header(160.0)`)
// 2. 優先順位の排他 (`!splitter` の 9 ゲート + point / curve_handle / session の各読み点)
// 3. 描画順 (heavy → header の z 順)
//
// **自明な算術を写経するテストは書かない。** 下の 3 種はいずれも「押した場所 → 起きること」
// 「積まれた順序」 という観測可能な振る舞いを assert していて、本番の式を写していない。
// ============================================================

/// production default の header 幅。`build_app_with_header(HEADER_W)` と対で使う。
const HEADER_W: f32 = 160.0;

/// `add_expanded_automation_lane` が足す lane の高さ (px)。
const LANE_H: u16 = 60;

/// master row (visible index 0) の縦中央 y。
fn master_row_y() -> f32 {
    38.0 + ROW_H * 0.5
}

/// track 0 行の下端 (= lane がある場合は lane の上端)。`track0_y()` の行の底。
fn track0_bottom() -> f32 {
    38.0 + ROW_H * 2.0
}

/// automation lane body の下端 (= lane 下端 splitter の位置)。
fn lane_bottom() -> f32 {
    track0_bottom() + f32::from(LANE_H)
}

/// track 0 に automation lane (`lane_id`、高さ `LANE_H`) を 1 本足して展開する。
/// clip `[0, 8)` に point 3 つ (2 つ目は Bezier = curve handle の対象)。
fn add_expanded_automation_lane(app: &mut AppData, track_id: u32, lane_id: u32) {
    app.edit_song(|song| {
        song.clip_contents.insert(
            AUTOMATION_CONTENT_ID,
            ClipContent::Automation(AutomationContent {
                points: vec![
                    AutomationPoint {
                        id: 1,
                        time_beat: 0.0,
                        value: 0.2,
                        curve: AutomationCurve::Linear,
                    },
                    AutomationPoint {
                        id: 2,
                        time_beat: 2.0,
                        value: 0.8,
                        curve: AutomationCurve::SCurve { bend: 3.0 },
                    },
                    AutomationPoint {
                        id: 3,
                        time_beat: 6.0,
                        value: 0.4,
                        curve: AutomationCurve::Linear,
                    },
                ],
                next_point_id: 4,
            }),
        );
        if let Some(t) = song.tracks.iter_mut().find(|t| t.id == track_id) {
            t.automation_lanes.push(AutomationLane {
                id: lane_id,
                height_px: LANE_H,
                clips: vec![AutomationClip {
                    id: 1,
                    name: String::new(),
                    start_beat: 0.0,
                    length_beats: 8.0,
                    content_id: AUTOMATION_CONTENT_ID,
                    content_offset_beats: 0.0,
                    color: None,
                }],
                next_clip_id: 2,
                ..AutomationLane::new(
                    AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume),
                    0.5,
                )
            });
        }
    });
    app.cur.view.look.expanded_automation_tracks.insert(track_id);
}

const AUTOMATION_CONTENT_ID: ContentId = 901;

/// track 0 の automation lane を 1 本持つ状態の `app`。
fn app_with_lane(
    header_w: f32,
) -> (AppData, UnboundedReceiver<AudioCommand>, UnboundedReceiver<PluginCommand>) {
    let (mut app, a, p) = build_app_with_header(header_w);
    add_midi_track_with_clip(&mut app, 1, 1, 0.0, 4.0);
    add_expanded_automation_lane(&mut app, 1, 1);
    (app, a, p)
}

/// 1 フレーム走らせて `ArrangementResponse` を返す (`arrange_fit_layout.rs` と同じ捕捉手口)。
fn drive_response(
    host: &mut UiHost<AppData>,
    app: &mut AppData,
    p: PointerFrame,
) -> daw_gui::widgets::arrangement::ArrangementResponse {
    let mut scene = Scene::new();
    let screen = PhysicalSize { width: WIDGET_RECT.w as u32, height: WIDGET_RECT.h as u32 };
    let mut captured = None;
    host.frame(app, &mut scene, screen, frame(p), |app, ui| {
        captured = Some(arrangement(app, ui, WIDGET_RECT));
    });
    captured.expect("arrangement() は毎フレーム response を返す")
}

/// track 1 / lane 1 / clip 1 の、id `point` の点。
fn point_key(point: u32) -> AutomationPointKey {
    AutomationPointKey { clip: AutomationClipKey { track: 1, lane: 1, clip: 1 }, point }
}

/// id `point` の点の中心 (screen 座標)。**レイアウト式をテスト側で複製しない**ため、widget が数値入力欄の置き場所として
/// 返す矩形を使う。
fn point_center(app: &mut AppData, point: u32) -> (f32, f32) {
    let editing = app.cur.peph.editing_automation_point.replace(point_key(point));
    let r = drive_response(&mut UiHost::no_redraw(), app, PointerFrame::default());
    app.cur.peph.editing_automation_point = editing;
    let rect = r.editing_point_rect.expect("点が描かれている");
    (rect.x + rect.w * 0.5, rect.y + rect.h * 0.5)
}

/// 描かれた glyph を **文字で** 引いてその中心を返す。
/// lane header の ✕ は右寄せ配置で、座標を当て推量で書くと分岐に届かない
/// (実際 1 度外した)。 production が実際に置いた位置を読む。
fn glyph_center(scene: &Scene, text: &str) -> Option<(f32, f32)> {
    scene.primitives.iter().find_map(|p| match p {
        Primitive::Glyph(g) if &*g.text == text => {
            Some((g.left + g.font_size * 0.5, g.top + g.font_size * 0.5))
        }
        _ => None,
    })
}

/// header pane 内に描かれた volume band (`arr_tvol_track` の帯) の中心。
/// 行内の他の rect とは **高さ** で切り分ける (帯は 6px、行背景 / ボタンは 20px 以上)。
/// 同じく薄い rect にヘッダメーターの 0dB 目印 (1px × メーター幅) があるので、
/// 薄い rect のうち **最も幅の広いもの** を帯とみなす。
fn volume_band_center(scene: &Scene, row_top: f32) -> Option<(f32, f32)> {
    scene
        .primitives
        .iter()
        .filter_map(|p| match p {
            Primitive::Rect(c)
                if c.rect.h < 12.0
                    && c.rect.x + c.rect.w <= HEADER_W + 0.5
                    && c.rect.y > row_top
                    && c.rect.y < row_top + ROW_H =>
            {
                Some(c.rect)
            }
            _ => None,
        })
        .max_by(|a, b| a.w.total_cmp(&b.w))
        .map(|r| (r.x + r.w * 0.5, r.y + r.h * 0.5))
}

fn track_volume_of(app: &AppData, id: u32) -> f32 {
    app.cur.song_doc.song().tracks.iter().find(|t| t.id == id).expect("track が居る").volume
}

fn lane_height(app: &AppData, track_id: u32, lane_id: u32) -> Option<u16> {
    lane_field(app, track_id, lane_id, |l| l.height_px)
}

fn lane_clip_start(app: &AppData, track_id: u32, lane_id: u32) -> Option<f64> {
    lane_field(app, track_id, lane_id, |l| l.clips.first().map(|c| c.start_beat)).flatten()
}

fn lane_exists(app: &AppData, track_id: u32, lane_id: u32) -> bool {
    lane_field(app, track_id, lane_id, |_| ()).is_some()
}

fn lane_field<T>(
    app: &AppData,
    track_id: u32,
    lane_id: u32,
    f: impl Fn(&AutomationLane) -> T,
) -> Option<T> {
    app.cur.song_doc
        .song()
        .tracks
        .iter()
        .find(|t| t.id == track_id)
        .and_then(|t| t.automation_lanes.iter().find(|l| l.id == lane_id))
        .map(f)
}

/// automation curve に残っている point の id 列。
fn point_ids(app: &AppData) -> Vec<u32> {
    app.cur.song_doc
        .song()
        .clip_contents
        .get(&AUTOMATION_CONTENT_ID)
        .and_then(common::model::ClipContent::automation_points)
        .map(|pts| pts.iter().map(|p| p.id).collect())
        .unwrap_or_default()
}

/// `id` の point の clip-local 拍。
fn point_time(app: &AppData, id: u32) -> Option<f64> {
    app.cur.song_doc
        .song()
        .clip_contents
        .get(&AUTOMATION_CONTENT_ID)
        .and_then(common::model::ClipContent::automation_points)
        .and_then(|pts| pts.iter().find(|p| p.id == id))
        .map(|p| p.time_beat)
}

// ------------------------------------------------------------
// 1. 押した場所ごとに何が起きるか (header pane 系 = header_w 160 側)
// ------------------------------------------------------------

/// header の volume band を掴んで右へ引く → その track の音量が上がる。
/// `header_w = 0` の既存 fixture では press 側のゲートで丸ごと skip される領域。
#[test]
fn header_volume_band_drag_changes_track_volume() {
    let (mut app, _a, _p) = build_app_with_header(HEADER_W);
    add_midi_track_with_clip(&mut app, 1, 1, 0.0, 4.0);
    let before = track_volume_of(&app, 1);
    let mut host = UiHost::no_redraw();
    // band の実位置は production が描いた帯から引く (行内のボタンより低い rect)。
    let scene = drive_scene(&mut host, &mut app, PointerFrame::default());
    let (bx, by) = volume_band_center(&scene, track0_y() - ROW_H * 0.5)
        .expect("track 0 の volume band が描かれている");
    drive(&mut host, &mut app, press(bx, by, no_mods()));
    drive(&mut host, &mut app, hold(header_right(HEADER_W) - 10.0, by, no_mods()));
    drive(&mut host, &mut app, release(header_right(HEADER_W) - 10.0, by, no_mods()));
    let after = track_volume_of(&app, 1);
    assert!(after > before, "右へ引いたら音量が上がる: before={before} after={after}");
}

/// フェーダーのダブルクリックは 0dB。1 打目が 1px ぶれても効き、大きく引いた直後のつかみ直しでは効かない。
#[test]
fn header_fader_double_click_resets_to_unity() {
    let (mut app, _a, _p) = build_app_with_header(HEADER_W);
    add_midi_track_with_clip(&mut app, 1, 1, 0.0, 4.0);
    app.handle_event(daw_gui::app::AppEvent::SetTrackVolume { track: 1, amp: 0.25 });
    let mut host = UiHost::no_redraw();
    let scene = drive_scene(&mut host, &mut app, PointerFrame::default());
    let (bx, by) = volume_band_center(&scene, track0_y() - ROW_H * 0.5).expect("フェーダーが描かれている");
    let mut click = |app: &mut AppData, from: f32, to: f32| {
        drive(&mut host, app, press(from, by, no_mods()));
        drive(&mut host, app, hold(to, by, no_mods()));
        drive(&mut host, app, release(to, by, no_mods()));
    };
    click(&mut app, bx, bx - 20.0);
    let dragged = track_volume_of(&app, 1);
    assert!(dragged < 0.25);
    click(&mut app, bx - 20.0, bx - 20.0);
    assert_eq!(track_volume_of(&app, 1), dragged, "ドラッグ直後のつかみ直しはダブルクリックではない");
    // 上の click が 1 打目になるので、次の press がダブルクリック。
    click(&mut app, bx - 19.0, bx - 19.0);
    assert_eq!(track_volume_of(&app, 1), 1.0, "1px ずれても 0dB に戻る");
}

/// 再生中に音量レーンが効いているトラックは、聴こえている音量からドラッグが始まる (静的な値へ飛ばない)。
#[test]
fn header_fader_drag_starts_from_the_automated_volume() {
    let (mut app, _a, _p) = build_app_with_header(HEADER_W);
    add_midi_track_with_clip(&mut app, 1, 1, 0.0, 4.0);
    add_bend_lane(&mut app, (0.1, 0.1), AutomationCurve::Linear);
    app.cur.transport.is_playing = true;
    app.cur.transport.playhead_beat = Some(1.0);
    let mut host = UiHost::no_redraw();
    let scene = drive_scene(&mut host, &mut app, PointerFrame::default());
    let (bx, by) = volume_band_center(&scene, track0_y() - ROW_H * 0.5).expect("フェーダーが描かれている");
    drive(&mut host, &mut app, press(bx, by, no_mods()));
    drive(&mut host, &mut app, hold(bx + 1.0, by, no_mods()));
    let volume = track_volume_of(&app, 1);
    assert!(volume < 0.4, "静的な 1.0 ではなくレーンの値の近くから動く: {volume}");
}

/// r.md #71 (プラグインのコピー / 移動): **外部 drag を落とした frame の release は
/// 「ヘッダの click」 として扱わない**。
///
/// 扱うと Ctrl+drop が `SelectModifier::Toggle` として解決され、 落とし先トラックの
/// 選択が勝手に反転する / last-wins タグが `Tracks` に倒れて次の Delete がトラックを
/// 消しに行く (= 「落とし先を表示し続ける」 という要件と真っ向から衝突する)。
///
/// このガードは元 `run.rs` にあり、 r.md #77 の 9 ファイル分割で
/// `header::commit_clicks` へ移設された。 **移設で落ちても build / clippy は通る**
/// 種類の壊れ方なので、 ここで機械的に止める。
#[test]
fn header_release_during_external_drag_does_not_select_track() {
    let (mut app, _a, _p) = build_app_with_header(HEADER_W);
    add_midi_track_with_clip(&mut app, 1, 1, 0.0, 4.0);
    app.cur.selection.selected_track_ids.clear();
    app.cur.selection.last_edit_select = None;
    let mut host = UiHost::no_redraw();
    // 押した場所はインスペクタ側 (= この widget の外) なので press は起こさない。
    // 掴んだままヘッダの上へ来て、そこで離す。
    let y = track0_y() - ROW_H * 0.4;
    let x = header_right(HEADER_W) - 8.0;
    drive_dragging(&mut host, &mut app, hold(x, y, no_mods()));
    drive_dragging(&mut host, &mut app, release(x, y, no_mods()));
    assert!(
        app.cur.selection.selected_track_ids.is_empty(),
        "運搬の drop frame ではトラック選択を走らせない: {:?}",
        app.cur.selection.selected_track_ids
    );
    assert_eq!(
        app.cur.selection.last_edit_select, None,
        "last-wins タグも Tracks に倒さない (次の Delete がトラックを消さない)"
    );

    // 対照: drag していなければ同じ場所の press + release で普通に選択される (ガードが
    // 「常に選択を殺す」 方向へ壊れていないこと)。 r.md #122: click は press も同じ行で
    // 始まっていることが条件なので、 release だけの frame では選択されない。
    drive(&mut host, &mut app, press(x, y, no_mods()));
    drive(&mut host, &mut app, release(x, y, no_mods()));
    assert_eq!(
        app.cur.selection.selected_track_ids,
        vec![1],
        "drag していない press + release は従来どおりトラックを選択する"
    );
}

/// master 行の header click も同じ経路でトラック選択に乗る。
#[test]
fn header_master_row_click_selects_master() {
    let (mut app, _a, _p) = build_app_with_header(HEADER_W);
    add_midi_track_with_clip(&mut app, 1, 1, 0.0, 4.0);
    app.cur.selection.selected_track_ids.clear();
    let mut host = UiHost::no_redraw();
    let y = master_row_y();
    let x = header_right(HEADER_W) - 8.0;
    drive(&mut host, &mut app, press(x, y, no_mods()));
    drive(&mut host, &mut app, release(x, y, no_mods()));
    assert_eq!(
        app.cur.selection.selected_track_ids,
        vec![common::model::MASTER_TRACK_ID],
        "master 行も選択対象"
    );
}

/// track 行右端の lane disclosure (`+`/`-`) click → automation lane の展開が畳まれる。
#[test]
fn header_lane_disclosure_click_collapses_lanes() {
    let (mut app, _a, _p) = app_with_lane(HEADER_W);
    assert!(app.cur.view.look.expanded_automation_tracks.contains(&1), "前提: 展開されている");
    let mut host = UiHost::no_redraw();
    // `layout.lane_disc_rect` の位置は production が描いた `-` (展開中の disclosure) から引く
    // (右端は今はレベルメーターが占めるので座標の当て推量では届かない)。
    let scene = drive_scene(&mut host, &mut app, PointerFrame::default());
    let (x, y) = glyph_center(&scene, "-").expect("track 行に lane disclosure `-` が描かれている");
    drive(&mut host, &mut app, press(x, y, no_mods()));
    drive(&mut host, &mut app, release(x, y, no_mods()));
    assert!(
        !app.cur.view.look.expanded_automation_tracks.contains(&1),
        "lane disclosure の click で畳まれる"
    );
}

/// lane header の唯一のボタン ✕ (delete) が効く。有効 / 非表示のボタンは無い
/// (バイパスは Q キー、非表示は param touch の自動生成だけ)。
#[test]
fn lane_header_delete_icon_removes_the_lane() {
    let (mut app, _a, _p) = app_with_lane(HEADER_W);
    let mut host = UiHost::no_redraw();
    let scene = drive_scene(&mut host, &mut app, PointerFrame::default());
    for glyph in ["★", "☆", "👁", "▣"] {
        assert!(glyph_center(&scene, glyph).is_none(), "lane header に {glyph} は描かれない");
    }
    let (x, y) = glyph_center(&scene, "✕").expect("lane header に ✕ が描かれている");
    drive(&mut host, &mut app, press(x, y, no_mods()));
    drive(&mut host, &mut app, release(x, y, no_mods()));
    assert!(!lane_exists(&app, 1, 1), "✕ click で lane が消える");
}

/// popup (右クリックメニュー) が開いているフレームの header press は、
/// 同じ座標で普段起きること (トラック選択) を **起こさない**。
///
/// context menu は `capture_input == false` で背景 pointer を mask しないので、
/// menu item の click が背後の行に届いてしまう (r.md #43 の同件)。
#[test]
fn popup_open_header_press_does_not_select_track() {
    let (mut app, _a, _p) = build_app_with_header(HEADER_W);
    add_midi_track_with_clip(&mut app, 1, 1, 0.0, 4.0);
    app.cur.selection.selected_track_ids.clear();
    let mut host = UiHost::no_redraw();
    let y = track0_y() - ROW_H * 0.4;
    let x = header_right(HEADER_W) - 8.0;
    for p in [press(x, y, no_mods()), release(x, y, no_mods())] {
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: WIDGET_RECT.w as u32, height: WIDGET_RECT.h as u32 };
        host.frame(&mut app, &mut scene, screen, frame(p), |app, ui| {
            ui.open_popup(
                ("arr_test_popup", 0_u32),
                Rect { x: 400.0, y: 300.0, w: 10.0, h: 10.0 },
                false,
            );
            let _ = arrangement(app, ui, WIDGET_RECT);
        });
    }
    assert!(
        app.cur.selection.selected_track_ids.is_empty(),
        "popup が開いているフレームの header press は選択を動かさない: {:?}",
        app.cur.selection.selected_track_ids
    );
}

// ------------------------------------------------------------
// 2. 優先順位の排他 (`!splitter` の 9 ゲート + claim の各読み点)
// ------------------------------------------------------------

/// **clip の内側にある lane 下端 splitter** を押す → lane resize だけが起き、clip は動かない。
/// (`press_lanes::clip_zone` の `!claim.splitter` ゲート)
#[test]
fn lane_splitter_inside_clip_does_not_start_clip_drag() {
    let (mut app, _a, _p) = app_with_lane(0.0);
    let start_before = clip_start(&app, 1, 1);
    let h_before = lane_height(&app, 1, 1);
    let mut host = UiHost::no_redraw();
    // lane 下端 splitter は body の x 範囲 × `[bottom - handle, bottom)`。x は clip [0,4) の内側。
    let x = 2.0 * ZOOM;
    let y = lane_bottom() - 2.0;
    drive(&mut host, &mut app, press(x, y, no_mods()));
    drive(&mut host, &mut app, hold(x + 3.0 * ZOOM, y + 20.0, no_mods()));
    drive(&mut host, &mut app, release(x + 3.0 * ZOOM, y + 20.0, no_mods()));
    assert_eq!(clip_start(&app, 1, 1), start_before, "clip は動かない");
    let h_after = lane_height(&app, 1, 1);
    assert!(h_after > h_before, "lane だけが伸びる: before={h_before:?} after={h_after:?}");
}

/// **track 行下端の splitter** を押す → その行の高さだけが変わり、clip は動かない。
#[test]
fn row_splitter_inside_clip_does_not_start_clip_drag() {
    let (mut app, _a, _p) = build_app();
    add_midi_track_with_clip(&mut app, 1, 1, 0.0, 4.0);
    let start_before = clip_start(&app, 1, 1);
    let mut host = UiHost::no_redraw();
    let x = 2.0 * ZOOM;
    let y = track0_bottom() - 2.0;
    drive(&mut host, &mut app, press(x, y, no_mods()));
    drive(&mut host, &mut app, hold(x + 3.0 * ZOOM, y + 25.0, no_mods()));
    drive(&mut host, &mut app, release(x + 3.0 * ZOOM, y + 25.0, no_mods()));
    assert_eq!(clip_start(&app, 1, 1), start_before, "clip は動かない");
    let row_h = app.cur.view.look.track_row_overrides.get(&1).copied().unwrap_or(0);
    assert!(
        f32::from(row_h) > ROW_H,
        "行の高さだけが伸びる: {:?}",
        app.cur.view.look.track_row_overrides
    );
}

/// **arranger 帯と header 境界が重なる x** を押す → header 幅 resize が起き、section drag は起きない。
/// (`press::arranger` の `!claim.splitter` ゲート)
#[test]
fn header_splitter_in_arranger_band_does_not_start_section_drag() {
    let (mut app, _a, _p) = build_app_with_header(HEADER_W);
    add_section(&mut app, 1, 0.0, 4.0);
    let start_before = section_start(&app, 1);
    let mut host = UiHost::no_redraw();
    // r.md #87: header splitter の hot zone は **境界の左** `header_resize_handle_px`
    // (右はランチャーの停止列なので食わない)。
    let bx = header_right(HEADER_W) - 1.0;
    drive(&mut host, &mut app, press(bx, SEC_Y, no_mods()));
    drive(&mut host, &mut app, hold(bx + 59.0, SEC_Y, no_mods()));
    drive(&mut host, &mut app, release(bx + 59.0, SEC_Y, no_mods()));
    assert_eq!(section_start(&app, 1), start_before, "section は動かない");
    assert!(
        app.cur.view.look.arrange_header_w > HEADER_W + 1.0,
        "header 幅だけが広がる: {}",
        app.cur.view.look.arrange_header_w
    );
}

/// **header 境界と ruler が交差する角** を押す → header 幅 resize が起き、playhead は動かない。
/// (`press::ruler` の `!claim.splitter` ゲート)
#[test]
fn header_splitter_in_ruler_does_not_seek_playhead() {
    let (mut app, _a, _p) = build_app_with_header(HEADER_W);
    add_midi_track_with_clip(&mut app, 1, 1, 0.0, 4.0);
    let before = app.cur.transport.playhead_beat;
    let mut host = UiHost::no_redraw();
    let ruler_y = 10.0;
    // hot zone は境界の左 (r.md #87)。
    let bx = header_right(HEADER_W) - 1.0;
    drive(&mut host, &mut app, press(bx, ruler_y, no_mods()));
    drive(&mut host, &mut app, hold(bx + 59.0, ruler_y, no_mods()));
    drive(&mut host, &mut app, release(bx + 59.0, ruler_y, no_mods()));
    assert_eq!(app.cur.transport.playhead_beat, before, "playhead は動かない");
    assert!(
        app.cur.view.look.arrange_header_w > HEADER_W + 1.0,
        "header 幅だけが広がる: {}",
        app.cur.view.look.arrange_header_w
    );
}

/// **automation point の上** を押す → point が動き、automation clip drag は起動しない。
/// (`press_lanes::automation_clip` の `!claim.point` ゲート)
#[test]
fn point_press_does_not_start_automation_clip_drag() {
    let (mut app, _a, _p) = app_with_lane(0.0);
    let clip_before = lane_clip_start(&app, 1, 1);
    let (px, py) = point_center(&mut app, 1);
    let mut host = UiHost::no_redraw();
    drive(&mut host, &mut app, press(px, py, no_mods()));
    drive(&mut host, &mut app, hold(px + ZOOM, py, no_mods()));
    drive(&mut host, &mut app, release(px + ZOOM, py, no_mods()));
    assert_eq!(
        lane_clip_start(&app, 1, 1),
        clip_before,
        "automation clip は動かない (point drag が先勝)"
    );
    assert_eq!(point_time(&app, 1), Some(1.0), "掴んだ point だけが 1 拍ぶん動く");
}

/// point を Alt+click すると即時削除が走り、同じ drag で lane resize は起きない。
///
/// r.md #73 で Alt+drag = lane resize の経路そのものを撤去したので、
/// 「resize が起きない」根拠は `actions.any()` ゲートから **機能の不在**へ変わった。
/// 観測する挙動は同じなのでテストはそのまま残す (`alt_drag_in_a_lane_no_longer_resizes_it`
/// が撤去そのものを、こちらが「削除と同フレームでも巻き添えが無い」ことを見る)。
#[test]
fn alt_click_on_point_deletes_without_resizing_the_lane() {
    let (mut app, _a, _p) = app_with_lane(0.0);
    let h_before = lane_height(&app, 1, 1);
    let (px, py) = point_center(&mut app, 2);
    let alt = modifiers(false, false, true);
    let mut host = UiHost::no_redraw();
    drive(&mut host, &mut app, press(px, py, alt));
    drive(&mut host, &mut app, hold(px, py + 30.0, alt));
    drive(&mut host, &mut app, release(px, py + 30.0, alt));
    assert_eq!(point_ids(&app), vec![1, 3], "Alt+click した point (id=2) だけが消える");
    assert_eq!(lane_height(&app, 1, 1), h_before, "lane の高さは変わらない");
}

/// r.md #109: オートメーションクリップの掴み方はトラック行のクリップと同じで、**名前帯 = 移動、本体 = 時間範囲**
/// (本体は下の `drag_on_automation_clip_body_makes_a_range`)。名前帯を引いても点は選ばれない (旧 lasso)。
/// 置いたばかりのクリップは、選び直さなくても続けて運べる。
#[test]
fn a_dropped_automation_clip_can_be_dragged_again() {
    let (mut app, _a, _p) = app_with_lane(0.0);
    let y = lane_clip_rect(&mut app).y + 4.0;
    let mut host = UiHost::no_redraw();
    for (from, to) in [(4.0, 5.0), (5.0, 7.0), (7.0, 6.0)] {
        drive(&mut host, &mut app, press(from * ZOOM, y, no_mods()));
        drive(&mut host, &mut app, hold(to * ZOOM, y, no_mods()));
        drive(&mut host, &mut app, release(to * ZOOM, y, no_mods()));
        assert_eq!(lane_clip_start(&app, 1, 1), Some(f64::from(to - 4.0)));
        let points = &app.cur.selection.selected_automation_points;
        assert!(points.is_empty(), "lasso は起動しない: {points:?}");
        assert_eq!(lane_field(&app, 1, 1, |l| l.clips.len()), Some(1));
    }
}

/// r.md #109: automation clip の **本体** (名前帯より下、線からも点からも離れた場所) の
/// drag は移動ではなく時間範囲 (トラック行のクリップ本体と同じ)。
#[test]
fn drag_on_automation_clip_body_makes_a_range() {
    let (mut app, _a, _p) = app_with_lane(0.0);
    let clip_before = lane_clip_start(&app, 1, 1);
    let mut host = UiHost::no_redraw();
    let x = 4.0 * ZOOM;
    let y = track0_bottom() + f32::from(LANE_H) * 0.8;
    drive(&mut host, &mut app, press(x, y, no_mods()));
    drive(&mut host, &mut app, hold(x + ZOOM, y, no_mods()));
    drive(&mut host, &mut app, release(x + ZOOM, y, no_mods()));
    assert_eq!(lane_clip_start(&app, 1, 1), clip_before, "本体の drag では clip は動かない");
    let sel = app.cur.selection.time.as_ref().expect("時間範囲が立つ");
    assert!(sel.end_beat > sel.start_beat, "幅のある範囲になる");
    assert!(
        sel.lanes.iter().any(|l| matches!(l, common::model::LaneRef::Automation(_))),
        "オートメーションレーン行が範囲に入る: {:?}",
        sel.lanes
    );
}

/// **空き lane zone の drag は時間範囲**。投げ縄 (lasso) は撤去され、
/// オートメーションレーンも同じ範囲選択になった
/// (`docs/plan_range_selection.md` §3.3)。
#[test]
fn drag_on_empty_lane_zone_makes_a_time_range() {
    let (mut app, _a, _p) = app_with_lane(0.0);
    let mut host = UiHost::no_redraw();
    let y_top = track0_bottom() + 4.0;
    let y_bottom = lane_bottom() - 6.0;
    drive(&mut host, &mut app, press(9.0 * ZOOM, y_top, no_mods()));
    drive(&mut host, &mut app, hold(0.5 * ZOOM, y_bottom, no_mods()));
    drive(&mut host, &mut app, release(0.5 * ZOOM, y_bottom, no_mods()));
    let sel = app.cur.selection.time.as_ref().expect("時間範囲が立つ");
    assert!(sel.end_beat > sel.start_beat, "幅のある範囲になる");
    assert!(
        sel.lanes
            .iter()
            .any(|l| matches!(l, common::model::LaneRef::Automation(_))),
        "横切ったオートメーションレーン行が範囲に入る: {:?}",
        sel.lanes
    );
}

/// 空きのダブルクリックで作るクリップは、押した所を含んで空きに収まり、隣のクリップを削らない。
#[test]
fn double_click_in_a_gap_makes_a_clip_that_fits_the_gap() {
    // 拍 0..2 と 5..8 にクリップ。スナップなし / 1 拍 / 1 小節 (マスの頭が手前のクリップの中) / 後ろに何も無い所。
    let cases = [
        (None, 3.25, (3.25, 1.75)),
        (Some(1), 3.75, (3.0, 2.0)),
        (Some(17), 4.5, (4.0, 1.0)),
        (Some(17), 2.5, (2.0, 3.0)),
        (Some(17), 9.5, (8.0, 4.0)),
    ];
    for (snap, at, want) in cases {
        let (mut app, _a, _p) = app_with_lane(0.0);
        app.edit_song(|song| {
            let clips = &mut song.tracks[0].automation_lanes[0].clips;
            clips[0].length_beats = 2.0;
            clips.push(AutomationClip { id: 7, start_beat: 5.0, length_beats: 3.0, ..clips[0].clone() });
        });
        app.cur.view.arrange_snap_enabled = snap.is_some();
        app.cur.view.arrange_snap_choice = snap.unwrap_or_default();
        let mut host = UiHost::no_redraw();
        let (x, y) = (at * ZOOM, (track0_bottom() + lane_bottom()) * 0.5);
        for _ in 0..2 {
            drive(&mut host, &mut app, press(x, y, no_mods()));
            drive(&mut host, &mut app, release(x, y, no_mods()));
        }
        let clips = &app.cur.song_doc.song().tracks[0].automation_lanes[0].clips;
        let mut windows: Vec<(f64, f64)> = clips.iter().map(|c| (c.start_beat, c.length_beats)).collect();
        windows.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut expected: Vec<(f64, f64)> = vec![(0.0, 2.0), (5.0, 3.0), want];
        expected.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (got, want) in windows.iter().zip(&expected) {
            assert!((got.0 - want.0).abs() < 0.02 && (got.1 - want.1).abs() < 0.02, "{at}: {windows:?}");
        }
        assert_eq!(windows.len(), 3);
    }
}

/// 点の右クリックは、当たり判定が左クリックと同じ一番近い点で返る。点から離れた所では返らない。
#[test]
fn right_click_reports_the_nearest_point() {
    let (mut app, _a, _p) = app_with_lane(0.0);
    let (x, y) = point_center(&mut app, 2);
    let mut host = UiHost::no_redraw();
    for (dx, want) in [(0.0, Some(point_key(2))), (5.0, Some(point_key(2))), (40.0, None)] {
        let at = PointerFrame { pos: Some((x + dx, y)), ..PointerFrame::default() };
        drive_response(&mut host, &mut app, PointerFrame { secondary_just_pressed: true, ..at });
        let r = drive_response(&mut host, &mut app, PointerFrame { secondary_just_released: true, ..at });
        assert_eq!(r.automation_point_menu.map(|(_, k)| k), want, "{dx} px ずれた所");
    }
}

// ------------------------------------------------------------
// 3. 描画順 (heavy → header の z 順)
// ------------------------------------------------------------

/// **フェーズ順の入れ替えを機械で止める唯一の手段。**
///
/// `Scene.primitives` は call order = z-order なので、`render::dispatch` →
/// `release::commit_releases` → `header::draw_rows` の順を入れ替えると
/// track header 行が heavy の背景に埋もれる (build / test / clippy をすり抜ける壊れ方)。
///
/// 色パレットに依存しないよう **幾何** で 2 つの marker を引く:
/// - A = heavy が最初に置く lanes 全面の背景 (`draw_lanes_bg` の `push_filled_rect(lanes, bg)`)
/// - B = master 行 header の panel (`header::draw_rows` の `ui.panel(("arr_master_thbg", 0), ..)`)
///
/// heavy が置く header pane 背景は `h = lanes.h` なので、B とは `h` で区別できる
/// (**`h` が同じ rect を marker にしないこと**)。
#[test]
fn heavy_lanes_bg_is_drawn_before_header_rows() {
    let (mut app, _a, _p) = build_app_with_header(HEADER_W);
    add_midi_track_with_clip(&mut app, 1, 1, 0.0, 4.0);
    let mut host = UiHost::no_redraw();
    let scene = drive_scene(&mut host, &mut app, PointerFrame::default());

    let lanes_h = WIDGET_RECT.h - 20.0 - 18.0; // ruler 20 + arranger 帯 18
    let index_of = |want: Rect| -> Option<usize> {
        scene.primitives.iter().position(|p| match p {
            Primitive::Rect(c) => {
                (c.rect.x - want.x).abs() < 0.5
                    && (c.rect.y - want.y).abs() < 0.5
                    && (c.rect.w - want.w).abs() < 0.5
                    && (c.rect.h - want.h).abs() < 0.5
            }
            _ => false,
        })
    };
    let a = index_of(Rect { x: HEADER_W, y: 38.0, w: LANES_RIGHT - HEADER_W, h: lanes_h })
        .expect("heavy が置く lanes 全面の背景");
    let b = index_of(Rect { x: WIDGET_RECT.x, y: 38.0, w: HEADER_W, h: ROW_H })
        .expect("master 行 header の panel");
    assert!(
        b > a,
        "header 行は heavy の背景より後 (= 手前) に積まれる: lanes_bg={a} master_header={b}"
    );
}

// ============================================================
// r.md #73: オートメーションカーブの操作系
//
// 「線を直接 Alt+ドラッグして曲げる」「Alt+ダブルクリックで直線に戻す」「選択の共存」
// 「Alt+drag resize 撤去後に死角が無いこと」を widget を実際に駆動して確かめる。
// ============================================================

/// r.md #73: 区間 1 本だけの automation lane (track 1 / lane 1 / clip 1、clip は `[0, 8)`)。
/// `values` は **plain** (Volume は `0.0..=2.0`。高さはフェーダーの目盛)。
/// 曲線編集は「区間の向き」で保存値の符号が変わるので、上り / 下りを引数で作り分ける。
/// `curve` は **入射側** (= 後ろの点、id = 2) に付く。
fn add_bend_lane(app: &mut AppData, values: (f64, f64), curve: AutomationCurve) {
    app.edit_song(|song| {
        song.clip_contents.insert(
            AUTOMATION_CONTENT_ID,
            ClipContent::Automation(AutomationContent {
                points: vec![
                    AutomationPoint {
                        id: 1,
                        time_beat: 0.0,
                        value: values.0,
                        curve: AutomationCurve::Linear,
                    },
                    AutomationPoint { id: 2, time_beat: 8.0, value: values.1, curve },
                ],
                next_point_id: 3,
            }),
        );
        if let Some(t) = song.tracks.iter_mut().find(|t| t.id == 1) {
            t.automation_lanes = vec![AutomationLane {
                id: 1,
                height_px: LANE_H,
                clips: vec![AutomationClip {
                    id: 1,
                    name: String::new(),
                    start_beat: 0.0,
                    length_beats: 8.0,
                    content_id: AUTOMATION_CONTENT_ID,
                    content_offset_beats: 0.0,
                    color: None,
                }],
                next_clip_id: 2,
                ..AutomationLane::new(
                    AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume),
                    1.0,
                )
            }];
        }
    });
    app.cur.view.look.expanded_automation_tracks.insert(1);
}

fn app_with_bend_lane(
    header_w: f32,
    values: (f64, f64),
    curve: AutomationCurve,
) -> (AppData, UnboundedReceiver<AudioCommand>, UnboundedReceiver<PluginCommand>) {
    let (mut app, a, p) = build_app_with_header(header_w);
    add_midi_track_with_clip(&mut app, 1, 1, 0.0, 4.0);
    add_bend_lane(&mut app, values, curve);
    (app, a, p)
}

/// automation clip の描画域 (縦 padding 適用済)。 これも widget の実 rect を使う。
fn lane_clip_rect(app: &mut AppData) -> Rect {
    let mut host = UiHost::no_redraw();
    let r = drive_response(&mut host, app, PointerFrame::default());
    r.automation_clip_rects.first().expect("automation clip が 1 本描かれている").1
}

/// `Linear` 区間の進捗 `u` にあたる screen 座標 (= 2 dot を結ぶ直線上)。
fn linear_segment_point(app: &mut AppData, u: f32) -> (f32, f32) {
    let (p0, p1) = (point_center(app, 1), point_center(app, 2));
    (p0.0 + (p1.0 - p0.0) * u, p0.1 + (p1.1 - p0.1) * u)
}

fn point_curve(app: &AppData, id: u32) -> Option<AutomationCurve> {
    app.cur.song_doc
        .song()
        .clip_contents
        .get(&AUTOMATION_CONTENT_ID)
        .and_then(common::model::ClipContent::automation_points)
        .and_then(|pts| pts.iter().find(|p| p.id == id))
        .map(|p| p.curve)
}

/// 区間の進捗 `u` における **plain 値** (= 実際に鳴る値)。
/// 式は再生と同じものをそのまま呼ぶ (テストに式を写さない)。
fn curve_value_at(app: &AppData, u: f64) -> f64 {
    let pts = app
        .cur.song_doc
        .song()
        .clip_contents
        .get(&AUTOMATION_CONTENT_ID)
        .and_then(common::model::ClipContent::automation_points)
        .expect("automation content が居る");
    assert!(pts.len() >= 2, "区間が 1 本以上ある: {pts:?}");
    common::automation::evaluate_clip(
        &AutomationContent { points: pts.to_vec(), next_point_id: 0 },
        ParamRange::Linear { lo: 0.0, hi: 2.0 },
        pts[1].time_beat * u,
    )
}

/// Alt+ドラッグで線を **画面上へ**曲げ、鳴る値が直線より上へ動いたことを確かめる。
///
/// **保存される `bend` の符号は assert しない** — 前の点から進んだ割合なので上り区間と
/// 下り区間で逆符号になる (それが #73 の核心)。見えるもの (= 値の上下) だけを見る。
fn assert_alt_drag_bends_upward(values: (f64, f64)) {
    let (mut app, _a, _p) = app_with_bend_lane(0.0, values, AutomationCurve::Linear);
    const U: f64 = 0.25;
    let straight = curve_value_at(&app, U);
    let (gx, gy) = linear_segment_point(&mut app, 0.25);
    let alt = modifiers(false, false, true);
    let mut host = UiHost::no_redraw();
    drive(&mut host, &mut app, press(gx, gy, alt));
    drive(&mut host, &mut app, hold(gx, gy - 12.0, alt));
    drive(&mut host, &mut app, release(gx, gy - 12.0, alt));
    assert!(
        matches!(point_curve(&app, 2), Some(AutomationCurve::Arc { .. })),
        "直線の区間は弧になる: got {:?}",
        point_curve(&app, 2)
    );
    let bent = curve_value_at(&app, U);
    assert!(
        bent > straight + 1e-3,
        "{values:?}: カーソルを上げたので鳴る値も直線 {straight} より上のはず (got {bent})"
    );
}

/// Alt+ドラッグで上り区間を曲げると、鳴る値が直線より上になる。
#[test]
fn alt_drag_bends_a_rising_segment_upward() {
    assert_alt_drag_bends_upward((0.2, 1.8));
}

/// 同じジェスチャを下り区間でやっても、鳴る値は直線より上になる (= 画面上で上がる)。
/// 保存される `bend` の符号は上り区間と逆になるが、見える挙動は同じ。
/// **旧実装はここが逆で、上り区間で線が下へ沈んでいた。**
#[test]
fn alt_drag_bends_a_falling_segment_upward_too() {
    assert_alt_drag_bends_upward((1.8, 0.2));
}

/// Hold 区間を Alt+ドラッグすると「曲線」に自動変換されてから量が付く。
/// Hold の描画は水平線なので、掴む座標は前の点の y を使う。
#[test]
fn alt_drag_converts_hold_segment_to_a_curve() {
    let (mut app, _a, _p) = app_with_bend_lane(0.0, (0.2, 1.8), AutomationCurve::Hold);
    let (p0, p1) = (point_center(&mut app, 1), point_center(&mut app, 2));
    let gx = p0.0 + (p1.0 - p0.0) * 0.25;
    let gy = p0.1; // Hold は前値で水平
    let alt = modifiers(false, false, true);
    let mut host = UiHost::no_redraw();
    drive(&mut host, &mut app, press(gx, gy, alt));
    drive(&mut host, &mut app, hold(gx, gy - 12.0, alt));
    drive(&mut host, &mut app, release(gx, gy - 12.0, alt));
    assert!(
        matches!(point_curve(&app, 2), Some(AutomationCurve::Arc { .. })),
        "階段の区間も弧になる: got {:?}",
        point_curve(&app, 2)
    );
}

/// Alt+ドラッグは release で 1 件だけ Edit を出す (= undo 1 段)。
#[test]
fn alt_drag_commits_once_on_release() {
    let (mut app, _a, _p) = app_with_bend_lane(0.0, (0.2, 1.8), AutomationCurve::Linear);
    let (gx, gy) = linear_segment_point(&mut app, 0.25);
    let before = app.cur.song_doc.undo_depth();
    let alt = modifiers(false, false, true);
    let mut host = UiHost::no_redraw();
    drive(&mut host, &mut app, press(gx, gy, alt));
    drive(&mut host, &mut app, hold(gx, gy - 8.0, alt));
    drive(&mut host, &mut app, hold(gx, gy - 12.0, alt));
    drive(&mut host, &mut app, release(gx, gy - 12.0, alt));
    assert_eq!(
        app.cur.song_doc.undo_depth(),
        before + 1,
        "drag 中は commit せず、release で 1 段だけ積む"
    );
}

/// **動かさない Alt+クリック (線の上) は何も変えない。**
///
/// 直線や階段を弧に読み替えたまま確定すると、クリックしただけで dirty + undo 1 段になる。
#[test]
fn alt_click_on_the_line_without_moving_changes_nothing() {
    for curve in [
        AutomationCurve::Linear,
        AutomationCurve::Hold,
        AutomationCurve::Arc { bend: 1.0 },
    ] {
        let (mut app, _a, _p) = app_with_bend_lane(0.0, (0.2, 1.8), curve);
        let (p0, p1) = (point_center(&mut app, 1), point_center(&mut app, 2));
        // Hold は水平なので前の点の y、それ以外は直線 (弧は掴めなくてもよい —
        // session が起動しなければそもそも何も起きないので、どちらでも assert は成立する)。
        let gx = p0.0 + (p1.0 - p0.0) * 0.25;
        let gy = if matches!(curve, AutomationCurve::Hold) {
            p0.1
        } else {
            p0.1 + (p1.1 - p0.1) * 0.25
        };
        let before = app.cur.song_doc.undo_depth();
        let alt = modifiers(false, false, true);
        let mut host = UiHost::no_redraw();
        drive(&mut host, &mut app, press(gx, gy, alt));
        drive(&mut host, &mut app, release(gx, gy, alt));
        assert_eq!(point_curve(&app, 2), Some(curve), "{curve:?}: curve は変わらない");
        assert_eq!(app.cur.song_doc.undo_depth(), before, "{curve:?}: undo も積まれない");
    }
}

/// Alt+ダブルクリック (線の上) で直線に戻る。
/// S 字は u=0.5 を必ず通るので、
/// 2 dot の中点がそのまま曲線の上になる。
#[test]
fn alt_double_click_on_the_line_resets_to_linear() {
    let (mut app, _a, _p) =
        app_with_bend_lane(0.0, (0.2, 1.8), AutomationCurve::SCurve { bend: 3.0 });
    let (mx, my) = linear_segment_point(&mut app, 0.5);
    let alt = modifiers(false, false, true);
    let mut host = UiHost::no_redraw();
    for p in [press(mx, my, alt), release(mx, my, alt), press(mx, my, alt), release(mx, my, alt)] {
        drive(&mut host, &mut app, p);
    }
    assert_eq!(
        point_curve(&app, 2),
        Some(AutomationCurve::Linear),
        "線の上の Alt+ダブルクリックで直線に戻る"
    );
}

/// Alt+ダブルクリック (線から離れた場所) は従来どおりスナップ無しで点を足す。
/// **ハーネスの `build_app` は `arrange_snap_enabled = false` なので、
/// このテストは冒頭で `true` に戻す** — 戻さないと「Alt 無しでもスナップしない」ので
/// 「Alt でスナップが切れた」が空振りする。
#[test]
fn alt_double_click_off_the_line_still_adds_an_unsnapped_point() {
    let (mut app, _a, _p) = app_with_bend_lane(0.0, (0.2, 1.8), AutomationCurve::Linear);
    app.cur.view.arrange_snap_enabled = true;
    let clip_rect = lane_clip_rect(&mut app);
    // 線は norm 0.1 → 0.9 の直線。 clip 上端近く (norm 0.9 付近) は前半では線から遠い。
    // x はグリッドに乗らない拍を選ぶ。
    let x = 1.3_f32 * ZOOM;
    let y = clip_rect.y + clip_rect.h * 0.1;
    let alt = modifiers(false, false, true);
    let mut host = UiHost::no_redraw();
    for p in [press(x, y, alt), release(x, y, alt), press(x, y, alt), release(x, y, alt)] {
        drive(&mut host, &mut app, p);
    }
    let times: Vec<f64> = app
        .cur.song_doc
        .song()
        .clip_contents
        .get(&AUTOMATION_CONTENT_ID)
        .and_then(common::model::ClipContent::automation_points)
        .map(|pts| pts.iter().map(|p| p.time_beat).collect())
        .unwrap_or_default();
    assert_eq!(times.len(), 3, "点が 1 つ増える: {times:?}");
    let added = times.iter().copied().find(|t| *t > 0.0 && *t < 8.0).expect("中間に足された点");
    assert!(
        (added - 1.3).abs() < 1e-4,
        "Alt でスナップが切れて raw 拍 1.3 に着地する: got {added}"
    );
}

/// オートメーションクリップの **名前帯** のダブルクリックで Automation Editor が開く。
/// 本体のダブルクリックは今までどおり点の追加で、エディタは開かない。
#[test]
fn 名前帯のダブルクリックで_automation_editor_が開き本体では点を足す() {
    let (mut app, _a, _p) = app_with_lane(HEADER_W);
    let key = common::model::AutomationClipKey { track: 1, lane: 1, clip: 1 };
    let clip_rect = lane_clip_rect(&mut app);
    let dots = |app: &AppData| {
        app.cur.song_doc
            .song()
            .clip_contents
            .get(&AUTOMATION_CONTENT_ID)
            .and_then(ClipContent::automation_points)
            .map_or(0, <[_]>::len)
    };
    let double = |app: &mut AppData, x: f32, y: f32| {
        let mut host = UiHost::no_redraw();
        for p in [press(x, y, no_mods()), release(x, y, no_mods()), press(x, y, no_mods()), release(x, y, no_mods())] {
            drive(&mut host, app, p);
        }
    };
    let x = clip_rect.x + clip_rect.w * 0.9;
    let before = dots(&app);

    double(&mut app, x, clip_rect.y + clip_rect.h - 3.0);
    assert_eq!(dots(&app), before + 1, "本体は点の追加");
    assert_eq!(app.automation_editor_target(), None, "本体では開かない");

    double(&mut app, x, clip_rect.y + 3.0);
    assert_eq!(app.automation_editor_target(), Some(key), "名前帯で開く");
    assert!(app.cur.view.look.panels.clip_editor_shown());
    assert_eq!(dots(&app), before + 1, "名前帯では点を足さない");
}

/// r.md #73 (E): 点の無修飾クリックでクリップ選択が消えない。
/// 選択集合は面を跨いで共存でき、Delete / Copy / Cut の宛先は last-wins が解決する。
#[test]
fn clicking_a_point_keeps_the_automation_clip_selection() {
    let (mut app, _a, _p) = app_with_bend_lane(0.0, (0.2, 1.8), AutomationCurve::Linear);
    app.cur.selection.selected_automation_clips =
        vec![common::model::AutomationClipKey { track: 1, lane: 1, clip: 1 }];
    let p0 = point_center(&mut app, 1);
    let mut host = UiHost::no_redraw();
    drive(&mut host, &mut app, press(p0.0, p0.1, no_mods()));
    drive(&mut host, &mut app, release(p0.0, p0.1, no_mods()));
    assert!(
        !app.cur.selection.selected_automation_clips.is_empty(),
        "点の click でクリップ選択は消えない: {:?}",
        app.cur.selection.selected_automation_clips
    );
    assert!(
        !app.cur.selection.selected_automation_points.is_empty(),
        "点は選択される: {:?}",
        app.cur.selection.selected_automation_points
    );
}

/// 逆方向も同じ — クリップの無修飾クリックで点選択が消えない。
#[test]
fn clicking_an_automation_clip_keeps_the_point_selection() {
    let (mut app, _a, _p) = app_with_bend_lane(0.0, (0.2, 1.8), AutomationCurve::Linear);
    app.cur.selection.selected_automation_points = vec![point_key(1)];
    let clip_rect = lane_clip_rect(&mut app);
    // 線からも点からも離れた clip 内 (上端寄り、 拍 2 付近 = 線はまだ下にいる)。
    let x = 2.0_f32 * ZOOM;
    let y = clip_rect.y + clip_rect.h * 0.05;
    let mut host = UiHost::no_redraw();
    drive(&mut host, &mut app, press(x, y, no_mods()));
    drive(&mut host, &mut app, release(x + 1.0, y, no_mods()));
    assert!(
        !app.cur.selection.selected_automation_clips.is_empty(),
        "クリップが選択される: {:?}",
        app.cur.selection.selected_automation_clips
    );
    assert!(
        !app.cur.selection.selected_automation_points.is_empty(),
        "クリップの click で点選択は消えない: {:?}",
        app.cur.selection.selected_automation_points
    );
}

/// r.md #73: レーン本体の Alt+ドラッグはもうレーン高さを変えない
/// (高さは Alt+ホイールと下端スプリッタが担う)。
#[test]
fn alt_drag_in_a_lane_no_longer_resizes_it() {
    let (mut app, _a, _p) = app_with_bend_lane(0.0, (0.2, 1.8), AutomationCurve::Linear);
    let before = lane_height(&app, 1, 1);
    let (gx, gy) = linear_segment_point(&mut app, 0.25);
    let alt = modifiers(false, false, true);
    let mut host = UiHost::no_redraw();
    drive(&mut host, &mut app, press(gx, gy, alt));
    drive(&mut host, &mut app, hold(gx, gy + 30.0, alt));
    drive(&mut host, &mut app, release(gx, gy + 30.0, alt));
    assert_eq!(lane_height(&app, 1, 1), before, "レーン本体の Alt+drag で高さは変わらない");
}

/// r.md #73 (§3.6) / #109: 名前帯を掴んだ移動中に Alt を押すとスナップが切れる
/// (= MIDI / audio clip と対称)。**押した瞬間の Alt は範囲選択** (#109) なので、
/// Alt は press の後 (continuation) で入れる (`drag.rs` の `last_alt` 更新)。
///
/// **ハーネスの `build_app` は `arrange_snap_enabled = false` なので、
/// このテストは冒頭で `true` に戻す。** 戻さないと「Alt 無しでもスナップしない」ので
/// 比較が成立しない (空振りする)。
#[test]
fn alt_drag_off_the_line_moves_the_clip_without_snapping() {
    /// 名前帯を 0.3 拍ぶん引いて、着地した clip start を返す。
    fn drag_clip(alt_on: bool) -> f64 {
        let (mut app, _a, _p) = app_with_bend_lane(0.0, (0.2, 1.8), AutomationCurve::Linear);
        app.cur.view.arrange_snap_enabled = true;
        let clip_rect = lane_clip_rect(&mut app);
        // 名前帯 (上端から数 px)。線は左下から右上へ上がるので左半分は線から遠い。
        let x = 2.0_f32 * ZOOM;
        let y = clip_rect.y + 4.0;
        let m = modifiers(false, false, alt_on);
        let dx = ZOOM * 0.3; // グリッドに乗らない移動量
        let mut host = UiHost::no_redraw();
        drive(&mut host, &mut app, press(x, y, no_mods()));
        drive(&mut host, &mut app, hold(x + dx * 0.5, y, m));
        drive(&mut host, &mut app, release(x + dx, y, m));
        lane_clip_start(&app, 1, 1).expect("automation clip が居る")
    }
    let snapped = drag_clip(false);
    let raw = drag_clip(true);
    assert!(
        (raw - 0.3).abs() < 1e-4,
        "Alt でスナップが切れて 0.3 拍ぶんそのまま動く: got {raw}"
    );
    assert!(
        (snapped - raw).abs() > 1e-3,
        "Alt 無しはグリッドに吸着して別の位置になる: snapped={snapped} raw={raw}"
    );
}

/// r.md #73 (§3.6): lane header 列の Alt+ドラッグはレーン高さを変えない
/// (撤去後は無反応。高さは Alt+ホイールとスプリッタが担う)。
/// 既定ハーネスは `arrange_header_w = 0.0` なので header 付き fixture で回す。
#[test]
fn alt_drag_in_the_lane_header_column_no_longer_resizes() {
    let (mut app, _a, _p) = app_with_bend_lane(HEADER_W, (0.2, 1.8), AutomationCurve::Linear);
    let before = lane_height(&app, 1, 1);
    // lane header 列 = x < HEADER_W、 y は lane body の中ほど (下端 splitter を避ける)。
    let x = HEADER_W * 0.5;
    let y = track0_bottom() + f32::from(LANE_H) * 0.5;
    let alt = modifiers(false, false, true);
    let mut host = UiHost::no_redraw();
    drive(&mut host, &mut app, press(x, y, alt));
    drive(&mut host, &mut app, hold(x, y + 30.0, alt));
    drive(&mut host, &mut app, release(x, y + 30.0, alt));
    assert_eq!(
        lane_height(&app, 1, 1),
        before,
        "レーンヘッダ列の Alt+drag でも高さは変わらない"
    );
}

/// r.md #73 (§3.5): Alt+クリック (点) は点を消すだけで、
/// 同フレームに区間 bend も clip drag も起動しない。
/// 旧実装は「point drag session が立ったか」でしか消費を判定しておらず、
/// Alt+クリックでは session が立たないので後続の press が二重に走っていた。
#[test]
fn alt_click_on_a_point_only_deletes_it() {
    let (mut app, _a, _p) = app_with_bend_lane(0.0, (0.2, 1.8), AutomationCurve::Linear);
    let clip_before = lane_clip_start(&app, 1, 1);
    let curve_before = point_curve(&app, 2);
    let p0 = point_center(&mut app, 1);
    let alt = modifiers(false, false, true);
    let mut host = UiHost::no_redraw();
    drive(&mut host, &mut app, press(p0.0, p0.1, alt));
    drive(&mut host, &mut app, hold(p0.0, p0.1 - 20.0, alt));
    drive(&mut host, &mut app, release(p0.0, p0.1 - 20.0, alt));
    assert_eq!(point_ids(&app), vec![2], "Alt+click した点 (id=1) だけが消える");
    assert_eq!(lane_clip_start(&app, 1, 1), clip_before, "automation clip は動かない");
    assert_eq!(point_curve(&app, 2), curve_before, "区間 bend も起動しない");
}

// r.md #73: 実機と同じ経路 (`view::root::build_root`) と **実ピクセル** での
// 「Alt hover で曲線が消えない」検証は `daw_gui/tests/ui/automation_hover_visual.rs`。
// widget を直接呼ぶこのファイルでは、widget の外で起きる上書きが見えないため。

/// `x_at` を跨ぐ線分の y を集め、近いもの (±1.5px) を 1 つにまとめた「その x に何本の
/// 線が見えるか」。
///
/// **重ね塗り (太い線で覆う) は本数を増やさない** — 縁取りと本体は同じ y に乗るので
/// 1 つのクラスタに畳まれる。形が食い違ったときだけクラスタが増える = 2 重線。
///
/// 薄い線 (alpha < 0.5) は数えない。 lane には `default_value` の水平ガイド
/// (`automation_default_line_color` = `grid_line` の alpha 0.18) が **全 x に** 引かれて
/// いるので、 除かないと常に 1 本増えて「曲線が何本見えるか」 を測れない。
fn line_positions_at(scene: &Scene, band: Rect, x_at: f32) -> Vec<f32> {
    let mut ys: Vec<f32> = scene
        .primitives
        .iter()
        .filter_map(|p| match p {
            Primitive::Line(b) => Some(b),
            _ => None,
        })
        .flat_map(|b| b.segments.iter())
        .filter_map(|s| {
            if s.color.a < 0.5 {
                return None;
            }
            let (x0, x1) = (s.a[0].min(s.b[0]), s.a[0].max(s.b[0]));
            if x_at < x0 || x_at > x1 {
                return None;
            }
            // 線分上の y を線形補間 (垂直線は始点 y)。
            let y = if (s.b[0] - s.a[0]).abs() < 1e-6 {
                s.a[1]
            } else {
                let t = (x_at - s.a[0]) / (s.b[0] - s.a[0]);
                s.a[1] + (s.b[1] - s.a[1]) * t
            };
            // lane の帯に入っているものだけ (グリッド線 / playhead を除く)。
            (y >= band.y && y <= band.y + band.h).then_some(y)
        })
        .collect();
    ys.sort_by(f32::total_cmp);
    let mut clusters: Vec<f32> = Vec::new();
    for y in ys {
        if clusters.last().is_none_or(|last| (y - last).abs() > 1.5) {
            clusters.push(y);
        }
    }
    clusters
}

/// **r.md #73 の回帰**: 曲げている最中に線が 2 重に見えない。
///
/// ドラッグ中はまだモデルを書き換えないので、cached レイヤは **元の曲線**を描き続ける。
/// その上に preview を重ねる作りだが、曲げた瞬間に 2 本の形が食い違うので下の元の線が
/// 見える。「線幅 1.5 倍で覆う」設計は**形が一致しているときしか成立していなかった**。
#[test]
fn bend_drag_does_not_leave_the_original_curve_showing() {
    let (mut app, _a, _p) = app_with_bend_lane(0.0, (0.2, 1.8), AutomationCurve::Linear);
    let band = lane_clip_rect(&mut app);
    // 区間の中点を掴む。preview は必ず指の位置を通るので、上へ引いた分だけ
    // 元の線と形が食い違う = 2 重線が最大になる場所。
    let (gx, gy) = linear_segment_point(&mut app, 0.5);
    let alt = modifiers(false, false, true);
    let mut host = UiHost::no_redraw();

    // 前提: 掴む前は 1 本。
    let before = drive_scene(&mut host, &mut app, hold(gx, gy, alt));
    assert_eq!(
        line_positions_at(&before, band, gx).len(),
        1,
        "前提: 掴む前は曲線が 1 本 (got {:?})",
        line_positions_at(&before, band, gx)
    );

    drive(&mut host, &mut app, press(gx, gy, alt));
    // 15px 上へ = 元の線と preview が 15px 離れる。
    let dragging = drive_scene(&mut host, &mut app, hold(gx, gy - 15.0, alt));
    let positions = line_positions_at(&dragging, band, gx);
    assert_eq!(
        positions.len(),
        1,
        "曲げている最中に線が 2 重に見えている (掴んだ x で {} 本): {positions:?}",
        positions.len()
    );

    // release 後はモデルが更新され、また 1 本に戻る。
    drive(&mut host, &mut app, release(gx, gy - 15.0, alt));
    let after = drive_scene(&mut host, &mut app, hold(gx, gy - 15.0, no_mods()));
    assert_eq!(
        line_positions_at(&after, band, gx).len(),
        1,
        "release 後も 1 本 (got {:?})",
        line_positions_at(&after, band, gx)
    );
}

// ============================================================
// r.md #87: クリップランチャー帯
// ============================================================

/// 帯を出した状態の fixture (既定の `build_app_with_header` は畳んで回す)。
fn app_with_launcher(
    header_w: f32,
    pane_w: f32,
) -> (AppData, UnboundedReceiver<AudioCommand>, UnboundedReceiver<PluginCommand>) {
    let (mut app, a, p) = build_app_with_header(header_w);
    app.cur.view.look.launcher_layout = common::model::LauncherLayout::Both;
    app.cur.view.look.launcher_width = pane_w;
    (app, a, p)
}

/// トラック行に列 1 つとセル 1 つを足す。
fn add_session_cell(app: &mut AppData, track_id: u32, clip_id: u32, len: f64) {
    app.edit_song(|song| {
        let scene_id = song.push_scene();
        let cid: ContentId = song.alloc_content_id();
        song.clip_contents.insert(cid, ClipContent::Midi(MidiContent::default()));
        if let Some(t) = song.tracks.iter_mut().find(|t| t.id == track_id) {
            t.session_clips.push(common::model::SessionClip {
                scene_id,
                clip: Clip {
                    id: clip_id,
                    content_id: cid,
                    start_beat: 0.0,
                    length_beats: len,
                    ..Clip::default()
                },
                launch: common::model::LaunchSettings::default(),
            });
        }
    });
}

/// 帯はヘッダとアレンジのレーンの **間** に入り、その幅ぶんレーンが右へ寄る。
#[test]
fn launcher_pane_sits_between_header_and_lanes() {
    let (mut app, _a, _p) = app_with_launcher(HEADER_W, 200.0);
    add_midi_track_with_clip(&mut app, 1, 1, 0.0, 4.0);
    let mut host = UiHost::no_redraw();
    let r = drive_response(&mut host, &mut app, PointerFrame::default());
    assert!(
        (r.launcher.pane_rect.x - header_right(HEADER_W)).abs() < 0.5,
        "帯の左端 = ヘッダの右端: got {}",
        r.launcher.pane_rect.x
    );
    assert!(
        (r.launcher.pane_rect.w - 200.0).abs() < 0.5,
        "帯幅は ui_prefs の値: got {}",
        r.launcher.pane_rect.w
    );
    assert!(
        (r.lanes_rect.x - (r.launcher.pane_rect.x + r.launcher.pane_rect.w)).abs() < 0.5,
        "アレンジのレーンは帯の右端から始まる: lanes.x={} pane 右端={}",
        r.lanes_rect.x,
        r.launcher.pane_rect.x + r.launcher.pane_rect.w
    );
    assert!(!r.launcher.cell_rects.is_empty(), "格子のセルが caller に返る");
}

/// 帯の Shift+ホイールで、実シーンの先の空き列 (プレースホルダ) まで到達できる。旧実装は
/// 実シーン数で止めていたので、実シーン 4 本の曲では Scene 5 が左端に来た所で止まり、
/// 帯が狭いと Scene 21 などへ一切届かなかった。向きはアレンジと同じ (ホイール下 = 右へ)。
#[test]
fn launcher_shift_wheel_reaches_placeholder_scenes_beyond_the_real_ones() {
    let (mut app, _a, _p) = app_with_launcher(HEADER_W, 300.0);
    add_midi_track_with_clip(&mut app, 1, 1, 0.0, 4.0);
    app.edit_song(|song| {
        for _ in 0..4 {
            song.push_scene();
        }
    });
    let mut host = UiHost::no_redraw();
    let r = drive_response(&mut host, &mut app, PointerFrame::default());
    let pane = r.launcher.pane_rect;
    let (px, py) = (pane.x + pane.w * 0.5, pane.y + 10.0);
    let max_index = |r: &daw_gui::widgets::arrangement::ArrangementResponse| {
        r.launcher.scene_rects.iter().map(|(_, i, _)| *i).max().unwrap_or(0)
    };
    assert!(max_index(&r) < 24, "前提: 最初は 25 列目は見えていない ({})", max_index(&r));
    let wheel = |dy: f32| PointerFrame {
        pos: Some((px, py)),
        scroll_delta: (0.0, dy),
        modifiers: modifiers(false, true, false),
        ..PointerFrame::default()
    };
    let mut last = r;
    for _ in 0..60 {
        last = drive_response(&mut host, &mut app, wheel(-40.0));
    }
    assert!(
        max_index(&last) >= 24,
        "ホイール下で末尾の列 (index 24) まで届かない: 最大 index {}",
        max_index(&last)
    );
    // 逆向きで先頭へ戻る。
    for _ in 0..60 {
        last = drive_response(&mut host, &mut app, wheel(40.0));
    }
    assert!(
        last.launcher.scene_rects.iter().any(|(_, i, _)| *i == 0),
        "ホイール上で先頭の列へ戻らない"
    );
}

/// クリップをレーンから帯 (ランチャー) へ持ち出しても、アレンジは横スクロールしない。
/// 端スクロールは lanes の外でも流れるが、落とし先の上では止める — 止めないと、帯の上で静止していても
/// 拍 0 まで巻き戻り続ける。時間範囲のドラッグは帯へ落とせないので、帯の上でも流れる。
#[test]
fn dragging_a_clip_into_the_launcher_pane_does_not_autoscroll_the_lanes() {
    let (mut app, _a, _p) = app_with_launcher(HEADER_W, 200.0);
    // scroll_beat > 0 で始める: 0 だと下限クランプが症状を隠す。
    app.cur.view.look.arrange_scroll_beat = 8.0;
    add_midi_track_with_clip(&mut app, 1, 1, 8.0, 4.0);
    let mut host = UiHost::no_redraw();
    let r = drive_response(&mut host, &mut app, PointerFrame::default());
    let pane = r.launcher.pane_rect;
    let lanes = r.lanes_rect;
    // クリップの実 rect から掴む点を取る (帯を出すと行の y が既定 fixture と違う)。
    // 移動はヘッダ帯 (上端 +2px) から (本体は時間範囲になる)。
    let (_, clip) = r.clip_rects.first().copied().expect("クリップが描かれている");
    let grab_x = clip.x + 52.0;
    let y = clip.y + 2.0;
    drive(&mut host, &mut app, press(grab_x, y, no_mods()));
    // lanes の中で 20px 動かして drag を成立させる (端 zone には入らない)。
    let r = drive_response(&mut host, &mut app, hold(grab_x - 20.0, y, no_mods()));
    assert!(r.dragging.is_some(), "クリップの drag が始まっていない");
    assert!((app.cur.view.look.arrange_scroll_beat - 8.0).abs() < 1e-9, "中央では動かない");
    // 端に着いてすぐなら、まだ動かない (端ぎりぎりに置ける)。
    linger(&mut host, &mut app, (lanes.x + 2.0, y), 200);
    assert!((app.cur.view.look.arrange_scroll_beat - 8.0).abs() < 1e-9, "端に着いてすぐ流れた");
    drive(&mut host, &mut app, hold(grab_x - 20.0, y, no_mods()));
    // 正の対照: lanes の**内側**の左端にとどまれば動く (= drag が生きていて端スクロールが効く)。
    linger(&mut host, &mut app, (lanes.x + 2.0, y), 600);
    let after_inside = app.cur.view.look.arrange_scroll_beat;
    assert!(after_inside < 8.0, "レーン内側の端で端スクロールしていない: {after_inside}");
    // 帯の上で静止 (数フレーム) → もう動かない。
    let px = pane.x + pane.w * 0.5;
    linger(&mut host, &mut app, (px, y), 600);
    assert!(
        (app.cur.view.look.arrange_scroll_beat - after_inside).abs() < 1e-9,
        "帯の上で横スクロールし続けた: {} → {}",
        after_inside,
        app.cur.view.look.arrange_scroll_beat
    );
    drive(&mut host, &mut app, release(px, y, no_mods()));

    app.cur.view.look.arrange_scroll_beat = 8.0;
    let body_y = lanes.y + lanes.h - 20.0;
    drive(&mut host, &mut app, press(lanes.x + 60.0, body_y, no_mods()));
    linger(&mut host, &mut app, (px, body_y), 200);
    assert!(app.cur.view.look.arrange_scroll_beat < 8.0, "時間範囲は帯の上でも流れる");
    drive(&mut host, &mut app, release(px, body_y, no_mods()));
}

/// セルの ▶ を押す → `Launch` の意図が返る。**widget は `Song` を書かない**
/// (主導権の書き換えと発火は束 D / 束 B の担当)。
#[test]
fn launcher_cell_play_button_reports_a_launch_intent() {
    use daw_gui::widgets::arrangement::LauncherIntent;
    let (mut app, _a, _p) = app_with_launcher(HEADER_W, 240.0);
    add_midi_track_with_clip(&mut app, 1, 1, 0.0, 4.0);
    add_session_cell(&mut app, 1, 9, 4.0);
    let mut host = UiHost::no_redraw();
    let r0 = drive_response(&mut host, &mut app, PointerFrame::default());
    let (_, rect) = r0
        .launcher
        .cell_rects
        .iter()
        .copied()
        .find(|(k, _)| k.clip_id == 9)
        .expect("置いたセルの rect が返る");
    // ▶ はセルの左端・名前帯 (`launch_button_rect`、 r.md #125 で上下中央 → 上段)。
    let (x, y) = (rect.x + 4.0, rect.y + 6.0);
    let r1 = drive_response(&mut host, &mut app, press(x, y, no_mods()));
    assert!(
        r1.launcher.intents.iter().any(|i| matches!(
            i,
            LauncherIntent::Launch { cell, .. } if cell.clip_id == 9
        )),
        "▶ の押下で Launch: {:?}",
        r1.launcher.intents
    );
    assert_eq!(
        app.cur.song_doc.song().tracks[0].launcher,
        common::model::RowPlayback::Arranger,
        "widget は主導権を書き換えない"
    );
}

/// 1 行の 2 つのセルをまとめてアレンジへ運ぶと、列の順に続けて並ぶ (同じ拍に重ねると、先のものが上書きで消える)。
#[test]
fn cells_of_one_row_dropped_on_the_arranger_line_up() {
    use daw_gui::app::AppEvent;
    use daw_gui::event_launcher::{LauncherEvent, LauncherPane, LauncherRow};
    use daw_gui::widgets::arrangement::LauncherIntent;
    use daw_gui::widgets::select_modifier::SelectModifier;
    let (mut app, _a, _p) = app_with_launcher(0.0, 240.0);
    add_midi_track_with_clip(&mut app, 1, 1, 0.0, 1.0);
    add_session_cell(&mut app, 1, 9, 3.0);
    add_session_cell(&mut app, 1, 10, 2.0);
    for (scene_index, modifier) in [(1, SelectModifier::Single), (0, SelectModifier::Toggle)] {
        let (row, pane) = (LauncherRow::Track(1), LauncherPane::Band);
        app.handle_event(AppEvent::Launcher(LauncherEvent::SelectSlot { row, scene_index, modifier, pane }));
    }
    let mut host = UiHost::no_redraw();
    let shown = drive_response(&mut host, &mut app, PointerFrame::default());
    let (_, grabbed) = shown.launcher.cell_rects.iter().copied().find(|(k, _)| k.clip_id == 10).expect("セル");
    // ▶ を避けて、セルの右寄りの名前の帯を掴む。
    let (x, y) = (grabbed.x + grabbed.w * 0.7, grabbed.y + 6.0);
    let (to_x, to_y) = (shown.lanes_rect.x + 2.0 * ZOOM, track0_y());
    drive_response(&mut host, &mut app, press(x, y, no_mods()));
    drive_response(&mut host, &mut app, hold(to_x, to_y, no_mods()));
    let dropped = drive_response(&mut host, &mut app, release(to_x, to_y, no_mods()));
    let starts = dropped.launcher.intents.iter().find_map(|i| match i {
        LauncherIntent::DropCellsToArranger { drops, .. } => {
            Some(drops.iter().map(|d| (d.from.clip_id, d.to_start_beat)).collect::<Vec<_>>())
        }
        _ => None,
    });
    assert_eq!(starts.expect("アレンジへ置く"), [(9, 2.0), (10, 5.0)]);
}

/// 空セルのダブルクリック → `CreateCell` の意図。**列はまだ実体化しない**
/// (実体化は handler 側。ここで `Song.scenes` を触ると「開いただけで `*`」になる)。
#[test]
fn launcher_empty_cell_double_click_reports_create_cell() {
    use daw_gui::widgets::arrangement::{ArrangementRowKey, LauncherIntent};
    let (mut app, _a, _p) = app_with_launcher(HEADER_W, 240.0);
    add_midi_track_with_clip(&mut app, 1, 1, 0.0, 4.0);
    let mut host = UiHost::no_redraw();
    let r0 = drive_response(&mut host, &mut app, PointerFrame::default());
    let (key, rect) = r0
        .launcher
        .cell_rects
        .iter()
        .copied()
        .find(|(k, _)| k.row == ArrangementRowKey::Track(1) && k.scene_index == 0)
        .expect("トラック 1 行の 0 列目");
    assert!(key.is_empty(), "列が無いのでプレースホルダの空セル");
    let (x, y) = (rect.x + rect.w * 0.5, rect.y + rect.h * 0.5);
    let mut last = None;
    for p in [
        press(x, y, no_mods()),
        release(x, y, no_mods()),
        press(x, y, no_mods()),
        release(x, y, no_mods()),
    ] {
        last = Some(drive_response(&mut host, &mut app, p));
    }
    let r = last.expect("4 フレーム走らせた");
    assert!(
        r.launcher.intents.iter().any(|i| matches!(
            i,
            LauncherIntent::CreateCell { row: ArrangementRowKey::Track(1), scene_index: 0 }
        )),
        "空セルのダブルクリックで CreateCell: {:?}",
        r.launcher.intents
    );
    assert!(
        app.cur.song_doc.song().scenes.is_empty(),
        "widget は列を実体化しない (開いただけで `*` が立たない)"
    );
}

/// ランチャー帯を出していても、**アレンジのクリップ**のダブルクリックはピアノロールを開く
/// (帯の挿入で `lanes` の原点が右へずれるので、当たり判定がずれていないかの回帰)。
#[test]
fn アレンジのクリップのダブルクリックは帯を出していてもピアノロールを開く() {
    let (mut app, _a, _p) = app_with_launcher(HEADER_W, 240.0);
    add_midi_track_with_clip(&mut app, 1, 1, 0.0, 4.0);
    app.cur.view.look.panels = common::model::PanelLayout { mixer_open: true, editor_open: false, ..Default::default() };
    let mut host = UiHost::no_redraw();
    let r0 = drive_response(&mut host, &mut app, PointerFrame::default());
    let (_, rect) = r0.clip_rects.first().copied().expect("アレンジのクリップ rect が返る");
    let (x, y) = (rect.x + rect.w * 0.5, rect.y + rect.h * 0.5);
    for p in [
        press(x, y, no_mods()),
        release(x, y, no_mods()),
        press(x, y, no_mods()),
        release(x, y, no_mods()),
    ] {
        drive_response(&mut host, &mut app, p);
    }
    assert!(app.cur.view.look.panels.clip_editor_shown(), "エディタの段がクリップのタブで開く");
    assert!(app.cur.view.look.panels.mixer_open, "Mixer は閉じない");
}

/// セル (クリップ有り) のダブルクリック → `OpenCellEditor` の意図。
/// 実際に編集面が開くところは `launcher_wiring.rs` (handler 側) が見る。
#[test]
fn セルのダブルクリックは編集面を開く意図を出す() {
    use daw_gui::widgets::arrangement::LauncherIntent;
    let (mut app, _a, _p) = app_with_launcher(HEADER_W, 240.0);
    add_midi_track_with_clip(&mut app, 1, 1, 0.0, 4.0);
    add_session_cell(&mut app, 1, 9, 4.0);
    app.cur.view.look.panels = common::model::PanelLayout { mixer_open: true, editor_open: false, ..Default::default() };
    let mut host = UiHost::no_redraw();
    let r0 = drive_response(&mut host, &mut app, PointerFrame::default());
    let (_, rect) = r0
        .launcher
        .cell_rects
        .iter()
        .copied()
        .find(|(k, _)| k.clip_id == 9)
        .expect("置いたセルの rect が返る");
    // ▶ を外した本体中央。
    let (x, y) = (rect.x + rect.w * 0.7, rect.y + rect.h * 0.5);
    let mut last = None;
    for p in [
        press(x, y, no_mods()),
        release(x, y, no_mods()),
        press(x, y, no_mods()),
        release(x, y, no_mods()),
    ] {
        last = Some(drive_response(&mut host, &mut app, p));
    }
    let r = last.expect("4 フレーム走らせた");
    assert!(
        r.launcher
            .intents
            .iter()
            .any(|i| matches!(i, LauncherIntent::OpenCellEditor(c) if c.clip_id == 9)),
        "セルのダブルクリックで OpenCellEditor: {:?}",
        r.launcher.intents
    );
}

/// レーン行のセルのダブルクリックも同じ `OpenCellEditor` の意図を出す
/// (handler が Automation Editor を開くところは `automation_editor.rs` が見る)。
#[test]
fn レーン行のセルのダブルクリックは編集面を開く意図を出す() {
    use daw_gui::widgets::arrangement::LauncherIntent;
    let (mut app, _a, _p) = app_with_launcher(HEADER_W, 240.0);
    add_midi_track_with_clip(&mut app, 1, 1, 0.0, 4.0);
    add_expanded_automation_lane(&mut app, 1, 1);
    app.edit_song(|song| {
        let scene_id = song.ensure_scene_at(0);
        let lane = song.automation_lane_by_key_mut(1, 1).expect("lane");
        lane.session_clips.push(common::model::SessionAutomationClip {
            scene_id,
            clip: AutomationClip {
                id: 9,
                start_beat: 0.0,
                length_beats: 4.0,
                content_id: AUTOMATION_CONTENT_ID,
                ..AutomationClip::default()
            },
            launch: common::model::LaunchSettings::default(),
        });
    });
    let mut host = UiHost::no_redraw();
    let r0 = drive_response(&mut host, &mut app, PointerFrame::default());
    let (_, rect) = r0
        .launcher
        .cell_rects
        .iter()
        .copied()
        .find(|(k, _)| k.automation_clip_key().is_some_and(|c| c.clip == 9))
        .expect("レーン行のセルの rect が返る");
    let (x, y) = (rect.x + rect.w * 0.7, rect.y + rect.h * 0.5);
    let mut last = None;
    for p in [press(x, y, no_mods()), release(x, y, no_mods()), press(x, y, no_mods()), release(x, y, no_mods())] {
        last = Some(drive_response(&mut host, &mut app, p));
    }
    let r = last.expect("4 フレーム走らせた");
    assert!(
        r.launcher.intents.iter().any(|i| matches!(i, LauncherIntent::OpenCellEditor(c) if c.clip_id == 9)),
        "レーン行のセルでも OpenCellEditor: {:?}",
        r.launcher.intents
    );
}

// ============================================================
// r.md #129: ヘッダ drop の深さは依存 (親子 / サイドチェイン / send) が循環しない深さだけ
// ============================================================

/// `[C, G, D(G の子)]` で、C の組み込み Comp が G をサイドチェインに読んでいる曲 (C を G に入れると循環)。
fn app_with_sidechained_outsider() -> AppData {
    let (mut app, _a, _p) = build_app_with_header(HEADER_W);
    app.edit_song(|song| {
        song.tracks.clear();
        song.tracks.push(track_with(|t| t.id = 3));
        song.tracks.push(track_with(|t| t.id = 1));
        song.tracks.push(track_with(|t| {
            t.id = 2;
            t.parent_group_id = Some(1);
        }));
    });
    let comp = app.cur.song_doc.song().builtin_native(3, common::model::NativeKind::Comp).expect("C の Comp").id;
    assert!(app.edit_song_checked(|song| song.set_aux_input(comp, 0, Some(common::model::TapSource::Track(1)))));
    app
}

fn track_order(app: &AppData) -> Vec<(u32, Option<u32>)> {
    app.cur.song_doc.song().tracks.iter().map(|t| (t.id, t.parent_group_id)).collect()
}

/// reorder の指標線 (`reorder_drop_indicator` 色の横線) の左端 x と、group 行の強調の有無。
fn reorder_marks(app: &AppData, scene: &Scene) -> (Option<f32>, bool) {
    let style = daw_gui::widgets::arrangement::ArrangementStyle::from_theme(&app.theme);
    let same = |a: Color, b: Color| a.r == b.r && a.g == b.g && a.b == b.b && a.a == b.a;
    let mut line = None;
    let mut highlight = false;
    for p in &scene.primitives {
        if let Primitive::Rect(c) = p {
            if same(c.fill, style.reorder_drop_indicator) && (c.rect.h - style.reorder_drop_indicator_h).abs() < 0.01 {
                line = Some(c.rect.x);
            }
            highlight |= same(c.fill, style.reorder_group_highlight);
        }
    }
    (line, highlight)
}

/// C のヘッダを掴む (C 行の上部、名前帯 / ボタンを避けた位置)。
const DRAG_X: f32 = -12.0 + HEADER_W - 8.0;

/// 右へ動かして G の中へ入れようとしても、指標は循環しない一番深い位置 (top-level = 左端) に出て、離すとそこに
/// 落ちる (プレビュー = 確定、拒否は起きない)。
#[test]
fn reorder_drop_narrows_nesting_to_depths_without_dependency_cycles() {
    let mut app = app_with_sidechained_outsider();
    let mut host = UiHost::no_redraw();
    // 行: master [38,88) / C [88,138) / G [138,188) / D [188,238)。末尾の gap (D の下) は深さ 0..=1。
    let (x, y) = (DRAG_X, 98.0);
    let (to_x, to_y) = (x + 48.0, 250.0);
    drive(&mut host, &mut app, press(x, y, no_mods()));
    drive(&mut host, &mut app, hold(to_x, to_y, no_mods()));
    let scene = drive_scene(&mut host, &mut app, hold(to_x, to_y, no_mods()));
    let (line, highlight) = reorder_marks(&app, &scene);
    let line = line.expect("落とせる深さがあるので指標線が出る");
    assert!((line - WIDGET_RECT.x).abs() < 0.5, "G の子 (1 段右) ではなく top-level (左端) に出る: {line}");
    assert!(!highlight, "G の行は強調しない");

    drive(&mut host, &mut app, release(to_x, to_y, no_mods()));
    assert_eq!(track_order(&app), [(1, None), (2, Some(1)), (3, None)], "見えていた位置 (末尾の top-level) に落ちる");
}

/// 落とせる深さが 1 つも無い gap (G の先頭の子の直前 = G の子にしかなれない) では、指標線も G 行の強調も出さず
/// (半透明の行は出す)、離しても曲は変わらず status に理由が出る。
#[test]
fn reorder_drop_without_any_droppable_depth_shows_no_indicator_and_changes_nothing() {
    let mut app = app_with_sidechained_outsider();
    let before = track_order(&app);
    let depth = app.cur.song_doc.undo_depth();
    let mut host = UiHost::no_redraw();
    let (x, y) = (DRAG_X, 98.0);
    let to_y = 170.0; // G 行の下半分 = G と D の間の gap。
    drive(&mut host, &mut app, press(x, y, no_mods()));
    drive(&mut host, &mut app, hold(x, to_y, no_mods()));
    let scene = drive_scene(&mut host, &mut app, hold(x, to_y, no_mods()));
    let style = daw_gui::widgets::arrangement::ArrangementStyle::from_theme(&app.theme);
    assert_eq!(reorder_marks(&app, &scene), (None, false), "指標線も G 行の強調も出さない");
    let ghost = scene.primitives.iter().any(|p| {
        matches!(p, Primitive::Rect(c) if (c.fill.a - style.reorder_drag_alpha).abs() < 0.01 && (c.rect.h - ROW_H).abs() < 0.5)
    });
    assert!(ghost, "ドラッグ中の半透明の行は出す");

    drive(&mut host, &mut app, release(x, to_y, no_mods()));
    assert_eq!(track_order(&app), before, "曲は変わらない");
    assert_eq!(app.cur.song_doc.undo_depth(), depth);
    assert!(app.ui_ephemeral.status_message.contains("循環"), "{}", app.ui_ephemeral.status_message);
}

/// クリップの Shift+クリックは、起点のクリップと押したクリップを対角にした長方形を選ぶ。間のトラックと、開いているレーンも
/// 入り、近い方を押すと縮む。
#[test]
fn クリップの_shift_クリックは起点からの長方形() {
    let (mut app, _a, _p) = build_app();
    add_midi_track_with_clip(&mut app, 1, 1, 1.0, 1.0);
    let lane = serde_json::json!({ "id": 7, "target": { "TrackBuiltin": "Volume" }, "default_value": 1.0, "height_px": 50 });
    app.edit_song(|song| {
        let content_id = song.tracks[0].clips[0].content_id;
        let clip = |id, start_beat| Clip { id, content_id, start_beat, length_beats: 1.0, ..Clip::default() };
        for (id, clips) in [(2, vec![clip(1, 2.0), clip(2, 9.0)]), (3, vec![clip(1, 5.0)]), (4, vec![clip(1, 5.0)])] {
            song.tracks.push(track_with(|t| (t.id, t.clips) = (id, clips)));
        }
        song.tracks[1].automation_lanes.push(serde_json::from_value(lane).unwrap());
    });
    app.cur.view.look.expanded_automation_tracks.insert(2);
    let mut host = UiHost::no_redraw();
    drive(&mut host, &mut app, PointerFrame::default());
    let rows = app.cur.peph.last_arrange_rows.clone();
    let mut pick = |app: &mut AppData, (track, beat): (u32, f32), m| {
        let key = daw_gui::widgets::arrangement::ArrangementRowKey::Track(track);
        let y = 38.0 + rows.iter().find(|r| r.key == key).unwrap().content_top + 5.0;
        drive(&mut host, app, press((beat + 0.5) * ZOOM, y, m));
        drive(&mut host, app, release((beat + 0.5) * ZOOM, y, m));
        app.selected_clip_refs().iter().map(|k| (k.track_id, k.clip_id)).collect::<Vec<_>>()
    };
    let (shift, ctrl) = (modifiers(false, true, false), modifiers(true, false, false));
    assert_eq!(pick(&mut app, (1, 1.0), no_mods()), [(1, 1)]);
    assert_eq!(pick(&mut app, (3, 5.0), shift), [(1, 1), (2, 1), (3, 1)], "間のトラックも入り、時間の外は入らない");
    let lanes = &app.cur.selection.time.as_ref().unwrap().lanes;
    assert!(lanes.iter().any(|l| matches!(l, common::model::LaneRef::Automation(k) if k.lane == 7)), "{lanes:?}");
    assert_eq!(pick(&mut app, (2, 2.0), shift), [(1, 1), (2, 1)], "近い方を押すと縮む");
    assert_eq!(pick(&mut app, (4, 5.0), ctrl), [(1, 1), (2, 1), (4, 1)], "Ctrl は間のトラックを入れない");
    assert_eq!(pick(&mut app, (3, 5.0), shift), [(3, 1), (4, 1)], "起点は Ctrl で押した物");
}
