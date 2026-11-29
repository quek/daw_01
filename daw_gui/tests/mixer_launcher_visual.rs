//! Mixer の格子 (`docs/plan_midi_devices_launchpad.md` Q3-Q7) の描画 regression。
//!
//! ルート view を 1 フレーム組み、実描画 (オフスクリーン) で次を固定する。描画結果は
//! `target/theme_shots/mixer_launcher_*.png` に残る (配置を目で見るため)。GPU adapter が無い環境では skip。
//!
//! 1. 格子を開いても **ストリップ (フェーダー) の位置は 1px も動かない** (増えた高さはアレンジ側が受ける、Q4)。
//! 2. 格子のセルが **ストリップと同じ列** に、クリップの色で描かれ、名前がその色に沈まない (dark / light)。
//! 3. Launchpad をつなぐと、受け持ち範囲の **枠** が格子に出る (Q7)。

use std::sync::Arc;

use common::protocol::PluginCommand;
use tokio::sync::mpsc::{self, UnboundedReceiver};

use daw_gui::app::{AppData, AppEvent};
use daw_gui::dispatcher::{BackgroundDispatcher, JobDispatcher, NoopJobDispatcher, RecordingDispatcher};
use daw_gui::event_midi::MidiEvent;
use daw_ui_core::{FrameInput, UiHost};
use daw_ui_platform::PhysicalSize;
use daw_ui_renderer::{OffscreenRenderer, Scene};

const W: u32 = 1280;
const H: u32 = 900;
/// `mixer_strips.rs` の strip 幅。
const STRIP_WIDTH: f32 = 80.0;

fn build_app(theme: &str) -> AppData {
    let (audio_tx, _audio_rx) = mpsc::unbounded_channel();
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
    app.cur.song_doc.replace_song(song);
    app.cur.view.panels = common::model::PanelLayout { mixer_open: true, editor_open: false, ..Default::default() };
    app
}

fn render(renderer: &mut OffscreenRenderer, app: &AppData, name: &str) -> (Scene, Vec<u8>) {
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
fn strip_tops(scene: &Scene) -> Vec<(f32, f32)> {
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
fn px(rgba: &[u8], x: f32, y: f32) -> [u8; 3] {
    let (xi, yi) = (x.round().max(0.0) as u32, y.round().max(0.0) as u32);
    let i = ((yi.min(H - 1) * W + xi.min(W - 1)) * 4) as usize;
    [rgba[i], rgba[i + 1], rgba[i + 2]]
}

fn luma([r, g, b]: [u8; 3]) -> f32 {
    0.2126 * f32::from(r) + 0.7152 * f32::from(g) + 0.0722 * f32::from(b)
}

#[test]
fn 格子を開いてもストリップは動かず_セルはストリップの列に色と読める名前で出る() {
    let Ok(mut renderer) = OffscreenRenderer::new(W, H) else {
        eprintln!("skip mixer launcher visual test: no GPU adapter/device");
        return;
    };
    for theme in ["dark", "light"] {
        let mut app = build_app(theme);
        let (closed, _) = render(&mut renderer, &app, &format!("{theme}_closed"));
        app.cur.view.mixer_launcher_open = true;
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
        let band_h = daw_gui::view::mixer_launcher::BAND_H;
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
        let accent = app.theme.core.accent.to_srgb8();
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
