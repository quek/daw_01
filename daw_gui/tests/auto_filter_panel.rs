//! 内蔵 Auto Filter の画面 (`view::auto_filter`) を合成ポインタで動かす検査と、目視用の PNG。
//!
//! - 浮かぶ画面の全部のつまみが動く (undo 1 回・録音の対象)、LFO とエンベロープが同時に見える
//! - 図の点・種類の欄・Rack の Par のタブと折りたたみ・Listen
//!
//! GPU があれば `target/auto_filter_shots/*.png` も書く。daw_gui 本体は起動しない。

use common::audio_bridge::NativeReadout;
use common::model::{
    AutoFilterParam as P, AutoFilterSettings, ChainRef, Device, FilterCircuit, FilterKind, FilterSlope, LfoTimeMode, NativeDevice,
    NativeKind, NativeParamId, NativeParams, RackPanelKey,
};
use common::protocol::{AudioCommand, PluginCommand};
use tokio::sync::mpsc::{self, UnboundedReceiver};

use daw_gui::app::{AppData, AppEvent};
use daw_gui::dispatcher::{NoopJobDispatcher, RecordingDispatcher};
use daw_gui::event_device::DeviceEvent;
use daw_gui::view::auto_filter::{graph::PointAxes, layout};
use daw_gui::view::device_windows as window;
use daw_gui::view::fm4::layout::{column, stacked_cell};
use daw_gui::view::track_inspector::layout as inspector_layout;
use daw_gui::view::track_inspector::native_panel::layout::HEAD;
use daw_gui::widgets::select_modifier::SelectModifier;
use daw_ui_core::{FrameInput, PointerFrame, UiHost};
use daw_ui_platform::PhysicalSize;
use daw_ui_renderer::{OffscreenRenderer, Rect, Scene};

const W: u32 = 1400;
const H: u32 = 1000;
const SCREEN: PhysicalSize = PhysicalSize { width: W, height: H };

struct Harness {
    app: AppData,
    host: UiHost<AppData>,
    id: u64,
    audio: UnboundedReceiver<AudioCommand>,
    _plugin: UnboundedReceiver<PluginCommand>,
}

impl Harness {
    /// トラックの先頭に Auto Filter を 1 台挿す。
    fn new(settings: AutoFilterSettings) -> Self {
        let (audio_tx, audio) = mpsc::unbounded_channel();
        let (plugin_tx, plugin) = mpsc::unbounded_channel();
        let jobs = std::sync::Arc::new(NoopJobDispatcher);
        let app = AppData::new(audio_tx, plugin_tx, None, None, RecordingDispatcher::new(), jobs, None, None, 48_000);
        let track = app.cur.song_doc.song().tracks[0].id;
        let mut h = Self { app, host: UiHost::no_redraw(), id: 0, audio, _plugin: plugin };
        *h.host.shortcut_map_mut() = daw_gui::view::shortcuts::daw_shortcut_map();
        h.theme("dark");
        h.app.apply_select_tracks(track, SelectModifier::Single, &[track]);
        h.app.handle_event(AppEvent::Inspector(daw_gui::event_inspector::InspectorEvent::ToggleBand(
            daw_gui::state::inspector_view::InspectorBand::Mixer,
        )));
        let id = h.app.edit_song(|song| {
            let id = song.alloc_device_id();
            let mut dev = NativeDevice::new_added(NativeKind::AutoFilter, id, 1);
            dev.params = NativeParams::AutoFilter(settings);
            song.insert_device(ChainRef::Track(track), 0, Device::Native(dev));
            id
        });
        h.id = id.expect("edit_song");
        h
    }

    fn theme(&mut self, id: &str) {
        self.app.handle_event(AppEvent::SetTheme(id.to_string()));
        if self.host.set_palette(self.app.theme.core.clone()) {
            self.host.invalidate_scene_cache();
        }
    }

    fn dev(&mut self, ev: DeviceEvent) {
        self.app.handle_event(AppEvent::Device(ev));
    }

    fn settings(&self) -> AutoFilterSettings {
        match self.app.cur.song_doc.song().native_by_id(self.id).expect("device").params {
            NativeParams::AutoFilter(s) => s,
            _ => unreachable!(),
        }
    }

    fn frame(&mut self, pointer: PointerFrame) -> Scene {
        let mut scene = Scene::new();
        self.host.frame(&mut self.app, &mut scene, SCREEN, FrameInput { pointer, ..FrameInput::default() }, |app, ui| {
            daw_gui::view::root::build_root(app, ui, SCREEN);
        });
        daw_gui::view::scrub_gesture::sweep(&mut self.app);
        scene
    }

    fn settle(&mut self) -> Scene {
        let _ = self.frame(PointerFrame::default());
        self.frame(PointerFrame::default())
    }

    fn drag(&mut self, from: (f32, f32), (dx, dy): (f32, f32)) {
        let at = |t: f32| PointerFrame { pos: Some((from.0 + dx * t, from.1 + dy * t)), ..PointerFrame::default() };
        let _ = self.frame(at(0.0));
        let _ = self.frame(PointerFrame { primary_just_pressed: true, primary_pressed: true, ..at(0.0) });
        for k in 1..=4 {
            let _ = self.frame(PointerFrame { primary_pressed: true, ..at(k as f32 / 4.0) });
        }
        let _ = self.frame(PointerFrame { primary_just_released: true, ..at(1.0) });
        let _ = self.settle();
    }

    fn click(&mut self, at: (f32, f32)) {
        self.drag(at, (0.0, 0.0));
    }

    fn open_window(&mut self) -> layout::Large {
        self.dev(DeviceEvent::ToggleDeviceWindow { device_id: self.id });
        let _ = self.settle();
        let w = self.app.shown_device_windows().next().expect("開いている画面");
        let screen = Rect { x: 0.0, y: 0.0, w: W as f32, h: H as f32 };
        layout::large(window::body_rect(window::window_rect(&self.app, w, screen)))
    }

    /// Rack の Par。
    fn par(&mut self) -> layout::Compact {
        let scene = self.settle();
        let name = scene.iter_glyphs().find(|g| &*g.text == "Auto Filter").expect("行の名前が省略されずに出る");
        let w = daw_gui::view::track_inspector::panel_width(&self.app)
            - inspector_layout::RESIZE_HANDLE_W
            - 2.0 * inspector_layout::PAD;
        let row = Rect { x: inspector_layout::PAD, y: name.top - inspector_layout::ROW_NAME_TOP, w, h: inspector_layout::RACK_ROW_H };
        layout::compact(inspector_layout::par_rect(row, layout::compact_height(true)))
    }

    /// 帯の `col` 列目のつまみを動かすと `param` だけが変わり、undo 1 回で戻る。
    fn check_knob(&mut self, band: Rect, col: usize, param: P) {
        let cell = column(band, col, layout::COLUMNS);
        let (knob, _) = stacked_cell(Rect { y: cell.y + HEAD, ..cell });
        let before = self.settings();
        let depth = self.app.cur.song_doc.undo_depth();
        let (lo, hi) = param.range().display_range();
        let up = f64::from(before.param(param)) < (lo + hi) * 0.5;
        self.drag(center(knob), (0.0, if up { -60.0 } else { 60.0 }));
        let after = self.settings();
        for p in NativeParamId::all_of(NativeKind::AutoFilter) {
            if let NativeParamId::AutoFilter(p) = *p {
                assert_eq!(after.param(p) != before.param(p), p == param, "{param:?} を動かした: {p:?}");
            }
        }
        assert_eq!(self.app.cur.song_doc.undo_depth(), depth + 1, "{param:?}: undo 1 回");
        self.app.handle_event(AppEvent::Undo);
        assert_eq!(self.settings(), before, "{param:?}");
    }
}

fn center(r: Rect) -> (f32, f32) {
    (r.x + r.w * 0.5, r.y + r.h * 0.5)
}

fn busy() -> AutoFilterSettings {
    AutoFilterSettings { freq_hz: 800.0, res_pct: 60.0, lfo_amt_pct: 25.0, env_amt_pct: 40.0, ..AutoFilterSettings::default() }
}

/// 浮かぶ画面では、LFO・エンベロープ・サイドチェインのつまみが同時に見えて全部動く。
#[test]
fn every_knob_works_in_the_floating_window() {
    let mut h = Harness::new(busy());
    let l = h.open_window();
    for (band, params) in [
        (l.filter, &[P::Freq, P::Res, P::Morph, P::Drive][..]),
        (l.lfo.knobs, &[P::LfoAmt, P::LfoHz, P::LfoMorph, P::LfoPhase, P::LfoOffset, P::LfoSteps]),
        (l.envelope.knobs, &[P::EnvAmt, P::EnvAttack, P::EnvRelease, P::EnvShRate]),
        (l.sidechain.knobs, &[P::ScGain, P::ScMix, P::ScFreq, P::ScQ, P::ScFilterGain]),
    ] {
        for (col, param) in params.iter().enumerate() {
            h.check_knob(band, col, *param);
        }
    }
    h.check_knob(l.out, 1, P::Output);
    h.check_knob(l.out, 2, P::Mix);
}

/// 種類や速さの決め方を替えると、つまみが今効く値に入れ替わる。
#[test]
fn knobs_follow_the_selected_modes() {
    let s = AutoFilterSettings { kind: FilterKind::Vowel, lfo_mode: LfoTimeMode::Synced, ..busy() };
    let mut h = Harness::new(s);
    let l = h.open_window();
    h.check_knob(l.filter, 0, P::Pitch);
    h.check_knob(l.filter, 1, P::Formant);
    h.check_knob(l.lfo.knobs, 1, P::LfoDiv);
}

/// 図の点: 横でカットオフ、縦でレゾナンスが動き、undo 1 回で戻る。
#[test]
fn the_graph_point_moves_cutoff_and_resonance() {
    let mut h = Harness::new(busy());
    let l = h.open_window();
    let before = h.settings();
    let depth = h.app.cur.song_doc.undo_depth();
    let at = PointAxes::new(l.graph, FilterKind::LowPass).point(&before);
    h.drag(at, (80.0, 30.0));
    let after = h.settings();
    assert!(after.freq_hz > before.freq_hz * 1.5 && after.res_pct < before.res_pct - 5.0, "{after:?}");
    assert_eq!(h.app.cur.song_doc.undo_depth(), depth + 1);
}

/// 種類の一覧は画面の外へはみ出しても選べ、傾きは種類が選べるものだけが並ぶ。
#[test]
fn the_type_list_and_slopes_pick_values() {
    let mut h = Harness::new(AutoFilterSettings { kind: FilterKind::HighPass, ..busy() });
    let l = h.open_window();
    let mode = layout::mode(l.mode);
    h.click(center(mode.kind));
    let scene = h.settle();
    let item = scene.iter_popup_glyphs().find(|g| &*g.text == "Morph").expect("一覧");
    let at = (item.left + 4.0, item.top + 5.0);
    h.click(at);
    assert_eq!(h.settings().kind, FilterKind::Morph);
    h.click(center(column(mode.slopes, 3, 4)));
    assert_eq!(h.settings().slope, FilterSlope::Db48);
}

/// Rack の Par: タブを替えてもサイドチェインの見出しは動かず、折りたたみを開くとその分だけ下が伸びる。
#[test]
fn the_rack_panel_switches_tabs_and_unfolds_the_sidechain() {
    let mut h = Harness::new(busy());
    h.dev(DeviceEvent::ToggleRackPanel(RackPanelKey::Device(h.id)));
    let l = h.par();
    h.check_knob(l.block.knobs, 0, P::LfoAmt);
    h.click(center(column(l.tabs, 1, 2)));
    h.check_knob(l.block.knobs, 0, P::EnvAmt);
    let heading = |scene: &Scene| scene.iter_glyphs().find(|g| &*g.text == "サイドチェイン").expect("見出し").top;
    assert!((heading(&h.settle()) - l.sidechain_heading.y - 3.0).abs() < 1.0);
    h.click(center(l.sidechain_heading));
    h.check_knob(l.sidechain.knobs, 0, P::ScGain);
    // Listen。
    h.click(center(column(l.sidechain.fields, 4, layout::COLUMNS)));
    assert_eq!(h.app.cur.peph.sc_listen_device, Some(h.id));
    let sent = std::iter::from_fn(|| h.audio.try_recv().ok()).any(|c| matches!(c, AudioCommand::SetScListen { device_id: Some(_), .. }));
    assert!(sent);
}

/// 画面を開いている間だけスペクトラムを要求し、device が消えれば画面も消える (undo で戻る)。
#[test]
fn the_window_follows_the_device() {
    let mut h = Harness::new(busy());
    let _ = h.open_window();
    assert_eq!(h.app.wanted_device_scopes(), [h.id]);
    let id = h.id;
    h.dev(DeviceEvent::RemoveDevices { device_ids: vec![id] });
    assert_eq!(h.app.shown_device_windows().count(), 0);
    let _ = h.settle();
    h.app.handle_event(AppEvent::Undo);
    assert_eq!(h.app.shown_device_windows().count(), 1);
    h.dev(DeviceEvent::ToggleDeviceWindow { device_id: id });
    assert!(h.app.wanted_device_scopes().is_empty());
}

#[test]
fn shots() {
    let mut renderer = match OffscreenRenderer::new(W, H) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("GPU が無いので PNG は書かない: {e:?}");
            return;
        }
    };
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/auto_filter_shots");
    std::fs::create_dir_all(&dir).expect("dir");
    let base = busy();
    for (name, theme, s, envelope) in [
        ("low_pass", "dark", base, false),
        ("vowel_envelope", "dark", AutoFilterSettings { kind: FilterKind::Vowel, sc_filter: true, ..base }, true),
        ("comb_light", "light", AutoFilterSettings { kind: FilterKind::Comb, lfo_mode: LfoTimeMode::Synced, ..base }, false),
        ("morph", "dark", AutoFilterSettings { kind: FilterKind::Morph, circuit: FilterCircuit::Prd, morph_pct: 40.0, clip: true, ..base }, false),
    ] {
        let mut h = Harness::new(s);
        h.theme(theme);
        h.dev(DeviceEvent::ToggleRackPanel(RackPanelKey::Device(h.id)));
        let _ = h.open_window();
        if envelope {
            h.app.cur.view.look.auto_filter_envelope.insert(h.id);
            h.app.cur.view.look.auto_filter_sidechain.insert(h.id);
        }
        let (project, id) = (h.app.pk(), h.id);
        h.app.handle_event(AppEvent::TrackPeaksTick {
            project,
            tracks: None,
            native: Some(vec![(id, NativeReadout::Motion([0.12, -0.1]))]),
            master_limiter_gr_db: 0.0,
            elapsed: 0.03,
        });
        let scene = h.settle();
        let rgba = renderer.render_to_rgba(&scene).expect("render");
        image::save_buffer(dir.join(format!("{name}.png")), &rgba, W, H, image::ColorType::Rgba8).expect("png");
    }
}
