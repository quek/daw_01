//! Mixer の格子 (`docs/plan_midi_devices_launchpad.md` Q3-Q7) の描画 regression。
//!
//! ルート view を 1 フレーム組み、実描画 (オフスクリーン) で次を固定する。描画結果は
//! `target/theme_shots/mixer_launcher_*.png` に残る (配置を目で見るため)。GPU adapter が無い環境では skip。
//!
//! 1. 格子を開いても **ストリップ (フェーダー) の位置は 1px も動かない** (増えた高さはアレンジ側が受ける、Q4)。
//! 2. 格子のセルが **ストリップと同じ列** に、クリップの色で描かれ、名前がその色に沈まない (dark / light)。
//! 3. Launchpad をつなぐと、受け持ち範囲の **枠** が格子に出る (Q7)。
//! 4. r.md #164: アレンジで開いているオートメーションレーンが、トラックの列の右隣 (マスターのレーンはシーンの列の
//!    左隣) に列として出て、ストリップの並びもその幅だけ空く。レーンを畳むと列は消える。

use std::sync::Arc;

use common::protocol::{AudioCommand, PluginCommand};
use tokio::sync::mpsc::{self, UnboundedReceiver};

use daw_gui::app::{AppData, AppEvent};
use daw_gui::dispatcher::{BackgroundDispatcher, JobDispatcher, NoopJobDispatcher, RecordingDispatcher};
use daw_gui::event_midi::MidiEvent;
use daw_ui_core::{FrameInput, UiHost};
use daw_ui_platform::PhysicalSize;
use daw_ui_renderer::{OffscreenRenderer, Scene};

use crate::gpu;

pub(crate) const W: u32 = 1280;
pub(crate) const H: u32 = 900;
/// 格子とストリップの間 (ボタンの段 + 常設の帯)。
pub(crate) const HEAD_H: f32 = daw_gui::view::mixer_launcher::BUTTON_ROW_H + daw_gui::view::mixer_launcher::BAND_H;
/// `view/mixer_columns.rs` の strip 幅 (`STRIP_WIDTH`、crate の外からは見えない)。
pub(crate) const STRIP_WIDTH: f32 = 80.0;

fn build_app(theme: &str) -> AppData {
    build_app_with_audio(theme).0
}

/// [`build_app`] と、engine へ送った命令の受け口 (`mixer_launcher_input` が見る)。
pub(crate) fn build_app_with_audio(theme: &str) -> (AppData, UnboundedReceiver<AudioCommand>) {
    let (audio_tx, audio_rx) = mpsc::unbounded_channel();
    let (plugin_tx, plugin_rx): (_, UnboundedReceiver<PluginCommand>) = mpsc::unbounded_channel();
    let event_dispatcher: Arc<dyn BackgroundDispatcher> = RecordingDispatcher::new();
    let job_dispatcher: Arc<dyn JobDispatcher> = Arc::new(NoopJobDispatcher);
    let mut app = AppData::new(audio_tx, plugin_tx, None, None, event_dispatcher, job_dispatcher, None, None, 48_000);
    std::mem::forget(plugin_rx);
    app.handle_event(AppEvent::SetTheme(theme.to_string()));
    // 4 トラック × 3 シーン。トラック 2 / シーン 1 に明るい黄色のセル、トラック 3 / シーン 2 に暗い青のセル。
    let song = serde_json::json!({
        "bpm": 120.0, "time_sig": [4, 4], "length_beats": 32.0,
        "tracks": (1..=4).map(|i| {
            let cells = match i {
                2 => serde_json::json!([{ "scene_id": 1, "clip": { "id": 1, "name": "Bright", "start_beat": 0.0, "length_beats": 4.0, "content_id": 1, "color": [1.0, 0.9, 0.2] } }]),
                3 => serde_json::json!([{ "scene_id": 2, "clip": { "id": 2, "name": "Dark", "start_beat": 0.0, "length_beats": 4.0, "content_id": 2, "color": [0.02, 0.03, 0.2] } }]),
                _ => serde_json::json!([]),
            };
            serde_json::json!({ "id": i, "name": format!("T{i}"), "volume": 1.0, "pan": 0.0, "muted": false, "solo": false,
                "clips": [], "session_clips": cells, "next_clip_id": 3 })
        }).collect::<Vec<_>>(),
        "next_track_id": 5,
        "scenes": [{ "id": 1 }, { "id": 2 }, { "id": 3 }], "next_scene_id": 4,
        "clip_contents": { "1": { "type": "Midi", "notes": [] }, "2": { "type": "Midi", "notes": [] } },
        "clip_content_names": { "1": "Bright", "2": "Dark" },
        "next_content_id": 3,
    });
    let mut song: common::model::Song = serde_json::from_value(song).expect("song");
    song.ensure_ids();
    song.ensure_clip_contents();
    song.normalize_session();
    app.cur.song_doc.replace_song(song);
    app.cur.view.look.panels = common::model::PanelLayout { mixer_open: true, editor_open: false, ..Default::default() };
    (app, audio_rx)
}

pub(crate) fn render(renderer: &mut OffscreenRenderer, app: &AppData, name: &str) -> (Scene, Vec<u8>) {
    let mut host: UiHost<AppData> = UiHost::no_redraw();
    if host.set_palette(app.theme.core.clone()) {
        host.invalidate_scene_cache();
    }
    let mut scene = Scene::new();
    let screen = PhysicalSize { width: W, height: H };
    host.frame_to_edits(app, &mut scene, screen, FrameInput::default(), |app, ui| {
        daw_gui::view::root::build_root(app, ui, screen);
    });
    let rgba = renderer.render_to_rgba(&scene).expect("offscreen render");
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/theme_shots");
    if std::fs::create_dir_all(&dir).is_ok() {
        let _ = image::save_buffer(dir.join(format!("mixer_launcher_{name}.png")), &rgba, W, H, image::ColorType::Rgba8);
    }
    (scene, rgba)
}

/// ストリップの背景 (幅 80px、背の高い矩形) の上端。左から順に。
pub(crate) fn strip_tops(scene: &Scene) -> Vec<(f32, f32)> {
    let mut v: Vec<(f32, f32)> = scene
        .iter_rects()
        .filter(|r| (r.rect.w - STRIP_WIDTH).abs() < 0.01 && r.rect.h > 100.0)
        .map(|r| (r.rect.x, r.rect.y))
        .collect();
    v.sort_by(|a, b| a.0.total_cmp(&b.0));
    v.dedup_by(|a, b| (a.0 - b.0).abs() < 0.5);
    v
}

#[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
pub(crate) fn px(rgba: &[u8], x: f32, y: f32) -> [u8; 3] {
    let (xi, yi) = (x.round().max(0.0) as u32, y.round().max(0.0) as u32);
    let i = ((yi.min(H - 1) * W + xi.min(W - 1)) * 4) as usize;
    [rgba[i], rgba[i + 1], rgba[i + 2]]
}

pub(crate) fn luma([r, g, b]: [u8; 3]) -> f32 {
    0.2126 * f32::from(r) + 0.7152 * f32::from(g) + 0.0722 * f32::from(b)
}

#[test]
fn 格子を開いてもストリップは動かず_セルはストリップの列に色と読める名前で出る() {
    let Some(mut renderer) = gpu::open(W, H) else { return };
    for theme in ["dark", "light"] {
        let mut app = build_app(theme);
        let (closed, _) = render(&mut renderer, &app, &format!("{theme}_closed"));
        app.cur.view.look.mixer_launcher_open = true;
        app.handle_event(AppEvent::Midi(MidiEvent::ControllerConnected(Arc::from("virtual"))));
        let (open, rgba) = render(&mut renderer, &app, &format!("{theme}_open"));

        // 右端のシーンの列 (同じ 80px 幅) は格子を開くと背が伸びて拾われるので、トラックのストリップ (4 本) だけ比べる。
        let (before, after) = (strip_tops(&closed), strip_tops(&open));
        assert!(before.len() >= 4, "[{theme}] ストリップが見つからない: {before:?}");
        let (before, after) = (&before[..4], &after[..4]);
        assert_eq!(before, after, "[{theme}] 格子を開いたらストリップが動いた");

        // 格子は帯の上: セル 1 (トラック 2 = 2 本目のストリップ / シーン 1 = 格子の 1 行目)。
        let grid_rows = daw_gui::view::mixer_launcher::DEFAULT_ROWS as f32;
        let row_h = daw_gui::view::mixer_launcher::CELL_H;
        let band_h = HEAD_H;
        let strip_top = after[1].1;
        let grid_top = strip_top - band_h - grid_rows * row_h;
        let bright = px(&rgba, after[1].0 + STRIP_WIDTH * 0.75, grid_top + row_h * 0.5 + 4.0);
        assert!(luma(bright) > 150.0, "[{theme}] 明るいセルが 2 本目のストリップの列の 1 行目に無い: {bright:?}");
        // 名前の文字はセルの色に沈まない: セルの中の文字の部分に、セルの地と大きく違う画素がある。
        let cell_y = grid_top + row_h * 0.5;
        let darkest = (0..40)
            .map(|dx| luma(px(&rgba, after[1].0 + 18.0 + dx as f32, cell_y)))
            .fold(f32::INFINITY, f32::min);
        assert!(luma(bright) - darkest > 80.0, "[{theme}] 明るいセルの名前が読めない (地との差が小さい)");
        let dark = px(&rgba, after[2].0 + STRIP_WIDTH * 0.75, grid_top + row_h * 1.5 + 4.0);
        let brightest = (0..40)
            .map(|dx| luma(px(&rgba, after[2].0 + 18.0 + dx as f32, grid_top + row_h * 1.5)))
            .fold(0.0, f32::max);
        assert!(brightest - luma(dark) > 80.0, "[{theme}] 暗いセルの名前が読めない (地との差が小さい)");

        // 受け持ち範囲の枠 (アクセント色の 2px の線) が格子の左上から出ている。
        let accent = app.theme.core.accent_line_on(app.theme.core.panel).to_srgb8();
        let has_ring = open.iter_rects().any(|r| {
            r.border_width >= 2.0
                && r.fill.a == 0.0
                && r.border.to_srgb8() == accent
                && (r.rect.y - grid_top).abs() < 1.0
                && (r.rect.x - (after[0].0 - 1.0)).abs() < 1.0
        });
        assert!(has_ring, "[{theme}] Launchpad の受け持ち枠が格子に出ていない");

        // 明るいセル (4 拍) を拍 0 から鳴らして拍 1 に居る = 進捗 1/4。セルを横切る縦線 (再生位置) が、
        // セルの左から 1/4 の所に、セルの地と見分けられる色で出る (ランチャー帯と同じ形)。
        app.cur.launcher.running = vec![(
            2u64 << 32,
            common::audio_bridge::LauncherRowSnapshot {
                state: common::audio_bridge::LAUNCHER_STATE_PLAYING,
                playing_clip_id: 1,
                queued_clip_id: 0,
                queued_at_beat: 0.0,
                progress: 0.25,
                launch_beat: 0.0,
            },
        )];
        app.cur.transport.playhead_beat = Some(1.0);
        let (_, playing) = render(&mut renderer, &app, &format!("{theme}_playing"));
        let cell_x = after[1].0 + 1.0;
        let cell_w = STRIP_WIDTH - 2.0;
        let line_x = cell_x + cell_w * 0.25 + 1.0;
        let y = grid_top + row_h * 0.5 + 3.0;
        let (line, ground) = (px(&playing, line_x, y), px(&playing, cell_x + cell_w * 0.6, grid_top + row_h - 6.0));
        let diff = (0..3).map(|i| line[i].abs_diff(ground[i])).max().unwrap_or(0);
        assert!(diff > 60, "[{theme}] 鳴っているセルに再生位置の縦線が無い (線 {line:?} / 地 {ground:?})");
    }
}

/// 焦点と選択は 1 つ: Mixer の格子で空セルを選ぶと、そのセルにランチャー帯のセルと同じ選択の枠 (2 重の線) が出て、
/// 空セルの地と見分けられる (dark / light)。
#[test]
fn 空セルを選ぶと選択と同じ枠が出る() {
    use daw_gui::event_launcher::{LauncherEvent, LauncherPane, LauncherRow};
    let Some(mut renderer) = gpu::open(W, H) else { return };
    let grid_rows = daw_gui::view::mixer_launcher::DEFAULT_ROWS as f32;
    let row_h = daw_gui::view::mixer_launcher::CELL_H;
    let band_h = HEAD_H;
    for theme in ["dark", "light"] {
        let mut app = build_app(theme);
        app.cur.view.look.mixer_launcher_open = true;
        // トラック 1 / シーン 1 (= 1 本目のストリップの列、格子の 1 行目) は空セル。
        let modifier = daw_gui::widgets::select_modifier::SelectModifier::Single;
        let ev = LauncherEvent::SelectSlot { row: LauncherRow::Track(1), scene_index: 0, modifier, pane: LauncherPane::Mixer };
        app.handle_event(AppEvent::Launcher(ev));
        let (scene, rgba) = render(&mut renderer, &app, &format!("{theme}_focus_empty"));
        let strips = strip_tops(&scene);
        let grid_top = strips[0].1 - band_h - grid_rows * row_h;
        let style = daw_gui::widgets::arrangement::ArrangementStyle::from_theme(&app.theme);
        let (cell_x, cell_y) = (strips[0].0 + 1.0, grid_top + 1.0);
        let outer = style.clip_selected_border.to_srgb8();
        let ring = scene.iter_rects().any(|r| {
            r.fill.a == 0.0 && r.border.to_srgb8() == outer && (r.rect.x - cell_x).abs() < 0.5 && (r.rect.y - cell_y).abs() < 0.5
        });
        assert!(ring, "[{theme}] 空セルに選択の枠が無い");
        // 外の線か内の線のどちらかが、空セルの地と見分けられる。
        let y = grid_top + row_h * 0.5;
        let ground = luma(px(&rgba, cell_x + STRIP_WIDTH * 0.5, y));
        let w = style.clip_selected_border_w;
        let contrast = [cell_x + w * 0.5, cell_x + w * 1.5]
            .map(|x| (luma(px(&rgba, x, y)) - ground).abs())
            .into_iter()
            .fold(0.0, f32::max);
        assert!(contrast > 60.0, "[{theme}] 空セルの枠が地に沈む (差 {contrast})");
    }
}

/// 矢印で焦点を見えている範囲の外 (右下の遠いトラック / 下の遠いシーン / マスターのレーンの固定域の右端) へ動かすと、
/// Mixer の格子 (縦の行 + 横のストリップ + マスターのレーンの固定域) も帯 (横のシーン + 縦の行) も、焦点のセルが
/// 見える位置までスクロールする。見えたかは、そのセルに選択と同じ枠が描かれたか (見えていないセルは描かれない) と、
/// その枠が固定域の中 (シーンの列より左) に居るかで測る。
#[test]
fn 矢印で外へ出た焦点を帯と_mixer_の格子が追ってスクロールする() {
    use daw_gui::event_launcher::{LauncherEvent, LauncherPane, LauncherRow};
    const MASTER_LANES: i32 = 12;
    let screen = PhysicalSize { width: W, height: H };
    let mut app = build_app("dark");
    app.edit_song(|song| {
        for id in 5..=20 {
            song.tracks.push(common::model::Track { id, name: format!("T{id}"), next_clip_id: 1, ..Default::default() });
        }
        song.ids.next_track_id = 21;
        for _ in 0..17 {
            song.push_scene();
        }
        let volume = common::model::AutomationTarget::TrackBuiltin(common::model::TrackBuiltinParam::Volume);
        for _ in 0..MASTER_LANES {
            song.push_lane(common::model::MASTER_TRACK_ID, common::model::AutomationLane::new(volume.clone(), 1.0));
        }
    });
    app.cur.view.look.master_row_automation_expanded = true;
    app.cur.view.look.mixer_launcher_open = true;
    let modifier = daw_gui::widgets::select_modifier::SelectModifier::Single;
    let ev = LauncherEvent::SelectSlot { row: LauncherRow::Track(1), scene_index: 0, modifier, pane: LauncherPane::Mixer };
    app.handle_event(AppEvent::Launcher(ev));
    // Mixer の向き: → = 右の列 (トラック)、↓ = 下のシーン。T20 / シーン 16 (空セル) へ。
    app.handle_event(AppEvent::Launcher(LauncherEvent::MoveFocus { dx: 19, dy: 15, extend: false }));
    let mut host: UiHost<AppData> = UiHost::no_redraw();
    let mut frame = |app: &mut AppData| {
        let mut scene = Scene::new();
        let edits = host.frame_to_edits(app, &mut scene, screen, FrameInput::default(), |app, ui| {
            daw_gui::view::root::build_root(app, ui, screen);
        });
        for e in edits {
            e.apply(app);
        }
        scene
    };
    // 1 フレーム目で追い (スクロールの書き換え)、2 フレーム目で追った位置に描く。
    frame(&mut app);
    let scene = frame(&mut app);
    // 焦点はシーンの位置 15 (= 16 番目)。それが最下行に来るまで送る。
    let rows = daw_gui::view::mixer_launcher::DEFAULT_ROWS as usize;
    assert_eq!(app.cur.view.look.mixer_launcher_scroll, 15 + 1 - rows, "格子の行が焦点まで");
    let outer = daw_gui::widgets::arrangement::ArrangementStyle::from_theme(&app.theme).clip_selected_border.to_srgb8();
    let rings: Vec<_> = scene.iter_rects().filter(|r| r.fill.a == 0.0 && r.border.to_srgb8() == outer).map(|r| r.rect).collect();
    let cell_h = daw_gui::view::mixer_launcher::CELL_H - 2.0;
    assert!(rings.iter().any(|r| (r.h - cell_h).abs() < 0.5), "Mixer の格子に焦点の枠が見えない: {rings:?}");
    assert!(rings.iter().any(|r| r.h > cell_h + 4.0), "帯に焦点の枠が見えない: {rings:?}");

    // 追うのは動かした直後だけ: その後に利用者が焦点の外へスクロールしても戻さない。
    app.cur.view.look.mixer_launcher_scroll = 0;
    app.cur.view.look.launcher_scroll_scene = 0.0;
    app.cur.view.look.arrange_track_top = 0.0;
    frame(&mut app);
    frame(&mut app);
    assert_eq!(app.cur.view.look.mixer_launcher_scroll, 0, "格子の行を戻した");
    assert_eq!((app.cur.view.look.launcher_scroll_scene, app.cur.view.look.arrange_track_top), (0.0, 0.0), "帯のスクロールを戻した");

    // T20 の右は、固定域に並ぶマスターのレーンの列。その右端 (最後のレーン) まで → で動かすと、固定域が横に追う。
    app.handle_event(AppEvent::Launcher(LauncherEvent::MoveFocus { dx: MASTER_LANES, dy: 0, extend: false }));
    frame(&mut app);
    let scene = frame(&mut app);
    let scene_col_x = strip_tops(&scene).last().expect("シーンの列").0;
    let lane_cell_w = 48.0 - 2.0;
    let lane_ring = scene
        .iter_rects()
        .find(|r| r.fill.a == 0.0 && r.border.to_srgb8() == outer && (r.rect.w - lane_cell_w).abs() < 0.5 && (r.rect.h - cell_h).abs() < 0.5)
        .map(|r| r.rect);
    assert!(
        lane_ring.is_some_and(|r| r.x + r.w <= scene_col_x + 0.5 && r.x >= scene_col_x - (W as f32) * 0.5),
        "マスターのレーンの最後の列が固定域に見えない: {lane_ring:?} / シーンの列 {scene_col_x}"
    );
}

/// トラックのレーンの色 (マゼンタ) とマスターのレーンの色 (緑)。セルはレーンの色を継ぐ。
const LANE_RGB: [f32; 3] = [1.0, 0.0, 1.0];
const MASTER_LANE_RGB: [f32; 3] = [0.0, 1.0, 0.0];

/// [`build_app`] の曲に、トラック 2 の Volume / Pan レーン (Volume のシーン 1 に上がって下がる曲線のセル) と、
/// マスターの Volume レーン (シーン 2 に同じ曲線を共有するセル) とテンポのレーン (セルを持てない) を足す。
/// レーンは開いた状態。
pub(crate) fn build_app_with_lanes(theme: &str) -> AppData {
    let mut app = build_app(theme);
    let mut song = app.cur.song_doc.song().clone();
    let lane = |id: u32, target: serde_json::Value, color: Option<[f32; 3]>, cells: serde_json::Value| {
        serde_json::from_value::<common::model::AutomationLane>(serde_json::json!({
            "id": id, "target": target, "default_value": 1.0, "color": color, "session_clips": cells, "next_clip_id": 2,
        }))
        .expect("lane")
    };
    let cell = |scene: u32, content: u32| {
        serde_json::json!([{ "scene_id": scene, "clip": { "id": 1, "start_beat": 0.0, "length_beats": 4.0, "content_id": content } }])
    };
    let track = song.tracks.iter_mut().find(|t| t.id == 2).expect("track 2");
    track.automation_lanes.push(lane(1, serde_json::json!({ "TrackBuiltin": "Volume" }), Some(LANE_RGB), cell(1, 3)));
    track.automation_lanes.push(lane(2, serde_json::json!({ "TrackBuiltin": "Pan" }), None, serde_json::json!([])));
    song.song_lanes.push(lane(1, serde_json::json!({ "TrackBuiltin": "Volume" }), Some(MASTER_LANE_RGB), cell(2, 3)));
    song.song_lanes.push(lane(2, serde_json::json!("SongTempo"), None, serde_json::json!([])));
    let points = serde_json::json!({ "type": "Automation", "points": [
        { "time_beat": 0.0, "value": 0.0, "curve": "Linear" },
        { "time_beat": 2.0, "value": 2.0, "curve": "Linear" },
        { "time_beat": 4.0, "value": 0.4, "curve": "Linear" },
    ] });
    song.clip_contents.insert(3, serde_json::from_value(points).expect("content"));
    song.clip_content_names.insert(3, "Ramp".into());
    song.ensure_ids();
    song.ensure_clip_contents();
    app.cur.song_doc.replace_song(song);
    app.cur.view.look.expanded_automation_tracks.insert(2);
    app.cur.view.look.master_row_automation_expanded = true;
    app.cur.view.look.mixer_launcher_open = true;
    app
}

/// `color` に近い画素 (各成分の差が 40 以下) の x 範囲 (`y` の行で、左から)。
fn columns_of_color(rgba: &[u8], y: f32, color: [u8; 3]) -> Vec<(u32, u32)> {
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for x in 0..W {
        #[allow(clippy::cast_precision_loss)]
        let c = px(rgba, x as f32, y);
        if (0..3).all(|i| c[i].abs_diff(color[i]) <= 40) {
            match runs.last_mut() {
                Some(r) if r.1 + 1 == x => r.1 = x,
                _ => runs.push((x, x)),
            }
        }
    }
    runs
}

#[test]
fn 開いているレーンはトラックの右隣とシーンの列の左隣に列として出て_ストリップの並びも空く() {
    let Some(mut renderer) = gpu::open(W, H) else { return };
    let grid_rows = daw_gui::view::mixer_launcher::DEFAULT_ROWS as f32;
    let row_h = daw_gui::view::mixer_launcher::CELL_H;
    let band_h = HEAD_H;
    for theme in ["dark", "light"] {
        let mut app = build_app_with_lanes(theme);
        let (open, rgba) = render(&mut renderer, &app, &format!("{theme}_lanes"));
        // 4 本のストリップ + 右端のシーンの列 (同じ 80px 幅で拾われる)。
        let strips = strip_tops(&open);
        assert!(strips.len() >= 5, "[{theme}] ストリップが見つからない: {strips:?}");
        let scene_col_x = strips[strips.len() - 1].0;
        let grid_top = strips[0].1 - band_h - grid_rows * row_h;
        let lane_row_y = grid_top + row_h * 0.5 + 6.0;
        let master_row_y = grid_top + row_h * 1.5 + 6.0;

        // トラック 2 のレーンのセルは 2 本目と 3 本目のストリップの列の間 (= トラック 2 の右隣)。
        let lane = columns_of_color(&rgba, lane_row_y, [255, 0, 255]);
        let (l0, l1) = (lane.first().map_or(0, |r| r.0) as f32, lane.last().map_or(0, |r| r.1) as f32);
        assert!(
            !lane.is_empty() && l0 > strips[1].0 + STRIP_WIDTH && l1 < strips[2].0,
            "[{theme}] レーンのセルがトラック 2 の右隣に無い: {lane:?} / {strips:?}"
        );
        // マスターのレーンのセルは最後のストリップより右、シーンの列の左。
        let master = columns_of_color(&rgba, master_row_y, [0, 255, 0]);
        let (m0, m1) = (master.first().map_or(0, |r| r.0) as f32, master.last().map_or(0, |r| r.1) as f32);
        assert!(
            !master.is_empty() && m0 > strips[3].0 + STRIP_WIDTH && m1 < scene_col_x,
            "[{theme}] マスターのレーンのセルがシーンの列の左隣に無い: {master:?} / {strips:?}"
        );

        // 格子 (マトリクス) を畳む: レーンを開いたままでも、レーンの列はトラックの右隣にもマスターの位置にも (常設の帯
        // にも) 出ず、ストリップは詰めて並ぶ。開き直すと元の並びに戻る。
        app.cur.view.look.mixer_launcher_open = false;
        let cols = daw_gui::view::mixer_columns::MixerColumns::new(&app);
        assert!(
            cols.master.is_empty() && cols.scrolled.len() == cols.track_count(),
            "[{theme}] 格子を畳んでもレーンの列が残っている"
        );
        let (grid_closed, _) = render(&mut renderer, &app, &format!("{theme}_lanes_grid_closed"));
        let grid_closed = strip_tops(&grid_closed);
        app.cur.view.look.mixer_launcher_open = true;
        assert_eq!(strip_tops(&render(&mut renderer, &app, &format!("{theme}_lanes_reopened")).0), strips, "[{theme}] 開き直すと元の並び");

        // Volume レーンだけ隠す: その列は消え、Pan の列のぶんだけストリップの並びが空いたまま。
        let volume = common::model::AutomationLaneKey { track: 2, lane: 1 };
        app.cur.view.look.hidden_automation_lanes.insert(volume);
        let (hidden, rgba) = render(&mut renderer, &app, &format!("{theme}_lanes_hidden"));
        assert!(columns_of_color(&rgba, lane_row_y, [255, 0, 255]).is_empty(), "[{theme}] 隠したレーンの列が残っている");
        let hidden = strip_tops(&hidden);

        // レーンを畳む: 列は全部消え、ストリップは等間隔に戻る。
        app.cur.view.look.hidden_automation_lanes.clear();
        app.cur.view.look.expanded_automation_tracks.clear();
        app.cur.view.look.master_row_automation_expanded = false;
        let (folded, rgba) = render(&mut renderer, &app, &format!("{theme}_lanes_folded"));
        let folded = strip_tops(&folded);
        assert!(columns_of_color(&rgba, master_row_y, [0, 255, 0]).is_empty(), "[{theme}] 畳んだマスターのレーンの列が残っている");
        let pitch = folded[1].0 - folded[0].0;
        assert!((folded[2].0 - folded[1].0 - pitch).abs() < 0.5, "[{theme}] 畳んでもストリップが空いたまま: {folded:?}");
        assert!(
            folded[2].0 < hidden[2].0 && hidden[2].0 < strips[2].0,
            "[{theme}] ストリップの並びがレーンの列の数だけ空いていない: 畳む {folded:?} / 1 本 {hidden:?} / 2 本 {strips:?}"
        );
        let xs = |v: &[(f32, f32)]| v.iter().take(4).map(|p| p.0).collect::<Vec<_>>();
        assert_eq!(xs(&grid_closed), xs(&folded), "[{theme}] 格子を畳んだらストリップはレーンの無いときと同じく詰める");
    }
}

/// グループの列のまとめセルは、子のセルの色を曲の順に横縞で重ねる (子が 1 つなら 1 色)。
#[test]
fn まとめセルは子の色の縞になる() {
    use daw_gui::view::mixer_launcher::{CELL_H, DEFAULT_ROWS};
    let Some(mut renderer) = gpu::open(W, H) else { return };
    for theme in ["dark", "light"] {
        let mut app = build_app(theme);
        app.cur.view.look.mixer_launcher_open = true;
        app.edit_song(|song| {
            for id in [2, 3] {
                song.track_by_id_mut(id).unwrap().parent_group_id = Some(1);
            }
            // 子 2 (黄) と子 3 (暗い青) を同じシーン 1 に並べ、シーン 3 には子 3 だけ。
            let dark = song.track_by_id(3).unwrap().session_clips[0].clone();
            let cells = &mut song.track_by_id_mut(3).unwrap().session_clips;
            cells[0].scene_id = 1;
            let mut other = dark;
            other.scene_id = 3;
            other.clip.id = 9;
            cells.push(other);
        });
        let (scene, rgba) = render(&mut renderer, &app, &format!("{theme}_group"));
        let (x, top) = strip_tops(&scene)[0];
        #[allow(clippy::cast_precision_loss)]
        let row = |i: u32| top - HEAD_H - (DEFAULT_ROWS - i) as f32 * CELL_H;
        let right = x + STRIP_WIDTH - 6.0;
        let (upper, lower) = (luma(px(&rgba, right, row(0) + 5.0)), luma(px(&rgba, right, row(0) + 15.0)));
        assert!(upper > lower + 60.0, "[{theme}] 上が黄、下が暗い青: {upper} / {lower}");
        let (upper, lower) = (px(&rgba, right, row(2) + 5.0), px(&rgba, right, row(2) + 15.0));
        assert_eq!(upper, lower, "[{theme}] 1 色");
    }
}
