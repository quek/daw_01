//! 内蔵 FM シンセの画面 (`view::fm4`) を合成ポインタで動かす検査と、目視用の PNG。
//!
//! - Rack の Par と浮かぶ画面の両方で、全部の値がつまみ (フィルターの種類と傾きは欄) で動く (実値・録音の対象・undo 1 回)
//! - アルゴリズムの図・エンベロープの点・OP の選択・画面の開閉と重なりの順
//! - 浮かぶ画面の focus: タイトルバーの色と、Ctrl+W / Esc が閉じる画面 (Auto Filter・プラグインのエディタと並べて)
//! - 狭い幅でも欄が重ならない
//!
//! GPU があれば `target/fm4_shots/*.png` も書く。daw_gui 本体は起動しない。

use std::sync::Arc;

use common::fm4::{self, ENVS, FILTER_ENV, OpParam};
use common::fm4_view::{Fm4View, Sound, VoiceView};
use common::model::{
    AutomationTarget, ChainRef, Device, ModSource, ModSourceKind, NativeKind, PluginInstance, RackPanelKey,
};
use common::plugin_db::{BUILTIN_ID_FM4, PluginDatabase, builtin_descriptors};
use common::plugin_format::PluginFormat;
use common::protocol::{AudioCommand, EditorRoute, PluginCommand};
use tokio::sync::mpsc::{self, UnboundedReceiver};

use daw_gui::app::{AppData, AppEvent};
use daw_gui::dispatcher::{BackgroundDispatcher, JobDispatcher, NoopJobDispatcher, RecordingDispatcher};
use daw_gui::event_device::DeviceEvent;
use daw_gui::event_tabs::TabEvent;
use daw_gui::view::fm4::envelope::{EnvAxes, STAGES};
use daw_gui::event_fm4_preset::Fm4PresetEvent;
use daw_gui::fm4_preset_store::UserPreset;
use daw_gui::state::editor_panel::{EditorPanel, EditorPicture, EditorPopup};
use daw_gui::state::fm4_preset::{PresetKey, Tab};
use daw_gui::state::project::OpenEditor;
use daw_gui::state::{RenameSurface, RenameTarget};
use daw_gui::view::device_windows as window;
use daw_gui::view::fm4::{FILTER, TONE, layout, preset};
use daw_gui::view::{root, tab_strip};
use common::fm4_presets::{Category, factory};
use daw_gui::view::track_inspector::{layout as inspector_layout, native_panel};
use daw_gui::widgets::select_modifier::SelectModifier;
use daw_ui_core::{DroppedFiles, FrameInput, PointerFrame, UiHost};
use daw_ui_platform::{ElementState, KeyEvent, Modifiers, PhysicalKey, PhysicalSize};
use daw_ui_renderer::{Rect, Scene, TextureHandle};

use crate::gpu;

const W: u32 = 1400;
const H: u32 = 900;
const SCREEN: PhysicalSize = PhysicalSize { width: W, height: H };
const SCREEN_RECT: Rect = Rect { x: 0.0, y: 0.0, w: W as f32, h: H as f32 };
/// どの浮かぶ画面にも隠れない、背景の 1 点。
const BACKGROUND: (f32, f32) = (W as f32 - 20.0, 500.0);
const CTRL: Modifiers = Modifiers { ctrl: true, shift: false, alt: false, logo: false };
const CTRL_SHIFT: Modifiers = Modifiers { shift: true, ..CTRL };
struct Harness {
    app: AppData,
    host: UiHost<AppData>,
    track: u32,
    _audio: UnboundedReceiver<AudioCommand>,
    _plugin: UnboundedReceiver<PluginCommand>,
    /// 自分の音色の置き場。
    _data: tempfile::TempDir,
}

impl Harness {
    fn new() -> Self {
        let (audio_tx, audio_rx) = mpsc::unbounded_channel();
        let (plugin_tx, plugin_rx) = mpsc::unbounded_channel();
        let db = Arc::new(PluginDatabase::new(builtin_descriptors(), None, 0));
        let event_dispatcher: Arc<dyn BackgroundDispatcher> = RecordingDispatcher::new();
        let job_dispatcher: Arc<dyn JobDispatcher> = Arc::new(NoopJobDispatcher);
        let data = tempfile::tempdir().expect("tempdir");
        let dirs = common::app_dirs::AppDirs::under(data.path());
        let app = AppData::new(audio_tx, plugin_tx, None, Some(db), event_dispatcher, job_dispatcher, None, Some(dirs), 48_000);
        let mut h = Self { app, host: UiHost::no_redraw(), track: 0, _audio: audio_rx, _plugin: plugin_rx, _data: data };
        *h.host.shortcut_map_mut() = daw_gui::view::shortcuts::daw_shortcut_map();
        h.theme("dark");
        h.show_rack();
        h
    }

    /// 開いたばかりのタブの、最初のトラックを選ぶ。
    fn show_rack(&mut self) {
        self.track = self.app.cur.song_doc.song().tracks[0].id;
        self.app.apply_select_tracks(self.track, SelectModifier::Single, &[self.track]);
        // Rack の Par が画面に収まるように、上のミキサーの帯を畳む。
        self.app.handle_event(AppEvent::Inspector(daw_gui::event_inspector::InspectorEvent::ToggleBand(
            daw_gui::state::inspector_view::InspectorBand::Mixer,
        )));
    }

    fn new_tab(&mut self) {
        self.app.handle_event(AppEvent::Tab(TabEvent::New));
        self.show_rack();
    }

    fn theme(&mut self, id: &str) {
        self.app.handle_event(AppEvent::SetTheme(id.to_string()));
        if self.host.set_palette(self.app.theme.core.clone()) {
            self.host.invalidate_scene_cache();
        }
    }

    /// トラックの先頭に FM4 を挿す (host はいない = 読み込み前や無効なトラックと同じく、param 表は届かない)。
    fn add_fm4(&mut self) -> u64 {
        self.add_plugin(BUILTIN_ID_FM4, PluginFormat::Builtin)
    }

    fn add_plugin(&mut self, id: &str, format: PluginFormat) -> u64 {
        let mut device_id = 0;
        let track = self.track;
        self.app.edit_song(|song| {
            let mut inst = PluginInstance::new(id.into(), format);
            inst.id = song.alloc_device_id();
            device_id = inst.id;
            song.insert_device(ChainRef::Track(track), 0, Device::Plugin(inst));
        });
        device_id
    }

    fn add_auto_filter(&mut self) -> u64 {
        self.dev(DeviceEvent::AddNative { chain: ChainRef::Track(self.track), kind: NativeKind::AutoFilter, open_panel: false });
        self.app.cur.selection.selected_device_ids[0]
    }

    /// エディタを本体の中に出せるプラグイン (絵は偽物)。画面の右の外に、メニューを 1 つ開いている。
    fn add_plugin_with_editor(&mut self) -> u64 {
        let device_id = self.add_plugin("com.example.synth", PluginFormat::Clap);
        let editor = OpenEditor { title: "Synth".into(), route: EditorRoute::WINDOW, in_main: true };
        self.app.cur.pipc.open_plugin_guis.insert(device_id, editor);
        let texture = TextureHandle::from_raw(std::num::NonZeroU32::new(7).unwrap());
        let picture = |w, h| EditorPicture { texture, size: (w, h) };
        let xid = 10 * device_id as u32;
        let menu = EditorPopup { xid: xid + 1, parent: xid, at: (400, 0), picture: picture(80, 120) };
        let panel = EditorPanel { xid, picture: picture(400, 300), popups: vec![menu] };
        self.app.ui_ephemeral.editor_panels.insert(self.app.dev(device_id), panel);
        device_id
    }

    /// `id` に、出力 1.0 で止まっている変調を `depth` で掛ける。
    fn modulate(&mut self, device_id: u64, id: u32, depth: f32) {
        let track_id = self.track;
        let source_id = self
            .app
            .edit_song(|song| {
                let id = song.alloc_mod_source_id();
                song.mod_sources.push(ModSource {
                    id,
                    owner_track_id: track_id,
                    color: [0.3, 0.7, 1.0],
                    kind: ModSourceKind::default(),
                    enabled: true,
                });
                id
            })
            .expect("edit_song");
        let target = AutomationTarget::PluginParam { device_id, param_id: id, legacy_device_index: None };
        self.app.handle_event(AppEvent::AddModRouting { track_id, target: target.clone(), source_id });
        self.app.handle_event(AppEvent::SetModRoutingDepth { track_id, target, source_id, depth });
        self.app.cur.transport.live.mod_plane.push(source_id, 1.0);
    }

    fn dev(&mut self, ev: DeviceEvent) {
        self.app.handle_event(AppEvent::Device(ev));
    }

    fn frame(&mut self, pointer: PointerFrame) -> Scene {
        self.input(FrameInput { pointer, ..FrameInput::default() })
    }

    fn input(&mut self, input: FrameInput) -> Scene {
        let mut scene = Scene::new();
        self.host.frame(&mut self.app, &mut scene, SCREEN, input, |app, ui| {
            daw_gui::view::root::build_root(app, ui, SCREEN);
        });
        daw_gui::view::scrub_gesture::sweep(&mut self.app);
        scene
    }

    fn escape(&mut self) {
        self.key(PhysicalKey::Escape);
    }

    fn key(&mut self, key: PhysicalKey) {
        self.key_with(PointerFrame::default(), key);
        let _ = self.settle();
    }

    /// `pointer` (修飾キーもここ) のフレームに `physical_key` を 1 回押す。
    fn key_with(&mut self, pointer: PointerFrame, physical_key: PhysicalKey) {
        let key = KeyEvent { physical_key, state: ElementState::Pressed, repeat: false, text: None };
        let _ = self.input(FrameInput { pointer, keyboard: vec![key], ..FrameInput::default() });
    }

    /// focus のある欄に「5」と打つ。
    fn type_five(&mut self) {
        let five = KeyEvent { physical_key: PhysicalKey::Digit(5), state: ElementState::Pressed, repeat: false, text: Some("5".into()) };
        let _ = self.input(FrameInput { keyboard: vec![five], ..FrameInput::default() });
    }

    fn ctrl_w(&mut self) {
        self.close_key(CTRL);
    }

    /// 修飾キーを押したまま W。
    fn close_key(&mut self, modifiers: Modifiers) {
        self.key_with(PointerFrame { modifiers, ..PointerFrame::default() }, PhysicalKey::Char('W'));
        let _ = self.settle();
    }

    /// Rack の行の [GUI]。
    fn toggle_window(&mut self, device_id: u64) {
        self.dev(DeviceEvent::ToggleDeviceWindow { device_id });
        let _ = self.settle();
    }

    /// タイトルバーに色の付いた画面。
    fn colored(&mut self) -> Vec<u64> {
        let scene = self.settle();
        let accent = self.app.theme.core.accent;
        let bar = |id: u64| {
            let r = self.window_rect(id);
            Rect { h: window::body_rect(r).y - r.y, ..r }
        };
        self.windows().into_iter().filter(|id| scene.iter_rects().any(|r| r.rect == bar(*id) && r.fill == accent)).collect()
    }

    fn settle(&mut self) -> Scene {
        let _ = self.frame(PointerFrame::default());
        self.frame(PointerFrame::default())
    }

    fn press(&mut self, (x, y): (f32, f32)) {
        let _ = self.frame(hover(x, y));
        let _ = self.frame(PointerFrame { primary_just_pressed: true, primary_pressed: true, ..hover(x, y) });
    }

    fn hold(&mut self, (x, y): (f32, f32)) {
        let _ = self.frame(PointerFrame { primary_pressed: true, ..hover(x, y) });
    }

    fn release(&mut self, (x, y): (f32, f32)) {
        let _ = self.frame(PointerFrame { primary_just_released: true, ..hover(x, y) });
        let _ = self.settle();
    }

    fn click(&mut self, at: (f32, f32)) {
        self.press(at);
        self.release(at);
    }

    fn drag(&mut self, from: (f32, f32), (dx, dy): (f32, f32)) {
        self.press(from);
        for k in 1..=4 {
            let t = k as f32 / 4.0;
            self.hold((from.0 + dx * t, from.1 + dy * t));
        }
        self.release((from.0 + dx, from.1 + dy));
    }

    fn preset(&mut self, ev: Fm4PresetEvent) {
        self.dev(DeviceEvent::Fm4Preset(ev));
    }

    /// 開いている音色の一覧。
    fn browser(&self) -> preset::BrowserLayout {
        let b = self.app.cur.peph.fm4_preset.browser.as_ref().expect("一覧が開いている");
        preset::browser_layout(preset::browser_rect(b.anchor, (W as f32, H as f32)))
    }

    /// 一覧の `i` 行目の中央 (送っていないとき)。
    fn preset_row(&self, i: usize) -> (f32, f32) {
        let list = self.browser().list;
        (list.x + 40.0, list.y + i as f32 * preset::LIST_PITCH + 12.0)
    }

    fn values(&self, device_id: u64) -> Vec<f32> {
        (0..fm4::PARAMS as u32).map(|id| self.value(device_id, id) as f32).collect()
    }

    fn preset_name(&self, device_id: u64) -> String {
        self.app.loaded_fm4_preset(device_id).0.to_string()
    }

    fn saved(&self) -> Vec<UserPreset> {
        daw_gui::fm4_preset_store::list(&self._data.path().join("fm4_presets"))
    }

    fn value(&self, device_id: u64, id: u32) -> f64 {
        self.app.cur.song_doc.song().plugin_by_id(device_id).expect("FM4").param_values[&id]
    }

    /// Rack の一番上の行 (FM4) の Par の矩形。行の名前の位置から求める。
    fn par(&mut self) -> Rect {
        let scene = self.settle();
        let name = scene.iter_glyphs().find(|g| &*g.text == "FM4 (builtin)").expect("FM4 の行");
        let w = daw_gui::view::track_inspector::panel_width(&self.app)
            - inspector_layout::RESIZE_HANDLE_W
            - 2.0 * inspector_layout::PAD;
        let row = Rect {
            x: inspector_layout::PAD,
            y: name.top - inspector_layout::ROW_NAME_TOP,
            w,
            h: inspector_layout::RACK_ROW_H,
        };
        inspector_layout::par_rect(row, layout::COMPACT_H)
    }

    fn window(&self, device_id: u64) -> Rect {
        window::body_rect(self.window_rect(device_id))
    }

    fn window_rect(&self, device_id: u64) -> Rect {
        let window = self.app.shown_device_windows().find(|w| w.device_id == device_id).expect("開いている画面");
        window::window_rect(&self.app, window, SCREEN_RECT)
    }

    /// 開いている画面 (下から上)。
    fn windows(&self) -> Vec<u64> {
        self.app.shown_device_windows().map(|w| w.device_id).collect()
    }

    /// つまみを上下へ動かすと値が変わり、掴んでいる間だけ録音の対象で、undo 1 回で戻る。
    fn check_knob(&mut self, device_id: u64, id: u32, knob: Rect) {
        let name = &fm4::params()[id as usize].name;
        let before = self.value(device_id, id);
        let info = &fm4::param_infos()[id as usize];
        let up = before < (info.min_value + info.max_value) * 0.5;
        let depth = self.app.cur.song_doc.undo_depth();
        let from = center(knob);
        let dy = if up { -60.0 } else { 60.0 };
        self.press(from);
        self.hold((from.0, from.1 + dy * 0.5));
        self.hold((from.0, from.1 + dy));
        assert_eq!(self.app.cur.recording.active_param_gestures.len(), 1, "{name}: 掴んでいる間は録音の対象");
        self.release((from.0, from.1 + dy));
        assert!(self.app.cur.recording.active_param_gestures.is_empty(), "{name}");
        let after = self.value(device_id, id);
        assert!(if up { after > before } else { after < before }, "{name}: {before} -> {after}");
        assert_eq!(self.app.cur.song_doc.undo_depth(), depth + 1, "{name}: undo 1 回");
        self.app.handle_event(AppEvent::Undo);
        assert_eq!(self.value(device_id, id), before, "{name}");
    }
}

fn hover(x: f32, y: f32) -> PointerFrame {
    PointerFrame { pos: Some((x, y)), ..PointerFrame::default() }
}

fn center(r: Rect) -> (f32, f32) {
    (r.x + r.w * 0.5, r.y + r.h * 0.5)
}

fn overlaps(a: Rect, b: Rect) -> bool {
    a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
}

/// Par の (id, つまみ, 数値欄)。`env` = 選んでいる行。
fn compact_cells(panel: Rect, env: usize) -> Vec<(u32, Rect, Rect)> {
    let l = layout::compact(panel);
    let side = |id, col| {
        let (knob, _, value) = layout::side_cell(col);
        (id, knob, value)
    };
    let mut out: Vec<_> = (0..4).map(|i| side(i as u32, layout::column(l.globals, i, 4))).collect();
    for (o, row) in l.cells.into_iter().enumerate() {
        for (i, (p, _)) in TONE.into_iter().enumerate() {
            let (knob, value) = layout::stacked_cell(layout::column(row, i + 1, layout::OP_COLUMNS));
            out.push((fm4::op_param(o, p), knob, value));
        }
    }
    for (i, (id, _)) in FILTER.into_iter().enumerate() {
        let (knob, value) = layout::stacked_cell(layout::column(l.filter_cells, i + 1, layout::OP_COLUMNS));
        out.push((id, knob, value));
    }
    out.extend(STAGES.into_iter().enumerate().map(|(i, (p, _))| side(fm4::env_param(env, p), layout::column(l.adsr, i, 4))));
    out
}

fn large_cells(panel: Rect) -> Vec<(u32, Rect, Rect)> {
    let l = layout::large(panel);
    let cell = |id, col| {
        let (knob, value) = layout::stacked_cell(col);
        (id, knob, value)
    };
    let mut out: Vec<_> = (0..4)
        .map(|i| cell(i as u32, layout::column(l.globals, i, 4)))
        .collect();
    for (env, r) in l.ops.iter().chain([&l.filter]).enumerate() {
        for i in 0..TONE.len() {
            let id = if env == FILTER_ENV { FILTER[i].0 } else { fm4::op_param(env, TONE[i].0) };
            out.push(cell(id, layout::column(r.tone, i, TONE.len())));
        }
        out.extend(STAGES.into_iter().enumerate().map(|(i, (p, _))| cell(fm4::env_param(env, p), layout::column(r.adsr, i, 4))));
    }
    out
}

#[test]
fn every_parameter_has_a_working_knob_in_the_rack() {
    let mut h = Harness::new();
    let id = h.add_fm4();
    h.dev(DeviceEvent::ToggleRackPanel(RackPanelKey::Device(id)));
    let panel = h.par();
    let mut seen = std::collections::BTreeSet::new();
    for env in 0..ENVS {
        // 行の左端を押すと、その行のエンベロープが下に出る。
        let l = layout::compact(panel);
        let row = if env == FILTER_ENV { l.filter } else { l.ops[env] };
        h.click((row.x + 6.0, row.y + 4.0));
        assert_eq!(h.app.fm4_selected_env(id), env);
        for (param, knob, _) in compact_cells(panel, env) {
            if seen.insert(param) {
                h.check_knob(id, param, knob);
                // つまみを触った行が選ばれるので、下のエンベロープを見ている行へ戻す。
                h.click((row.x + 6.0, row.y + 4.0));
            }
        }
    }
    assert_eq!(seen.len() + FILTER_MODE, fm4::PARAMS);
}

#[test]
fn every_parameter_has_a_working_knob_in_the_floating_window() {
    let mut h = Harness::new();
    let id = h.add_fm4();
    h.toggle_window(id);
    let cells = large_cells(h.window(id));
    assert_eq!(cells.len() + FILTER_MODE, fm4::PARAMS);
    for (param, knob, _) in cells {
        h.check_knob(id, param, knob);
    }
}

/// つまみでなく欄で選ぶ値 (フィルターの種類と傾き) の数。
const FILTER_MODE: usize = 2;

/// 種類は一覧から (浮かぶ画面では画面の外へはみ出した項目も押せて、背後には届かない)、傾きは押すたびに切り替わる。
#[test]
fn the_filter_type_and_slope_are_picked_in_one_undo_step_each() {
    for floating in [false, true] {
        let mut h = Harness::new();
        let id = h.add_fm4();
        let mode = if floating {
            h.toggle_window(id);
            layout::large(h.window(id)).filter.mode
        } else {
            h.dev(DeviceEvent::ToggleRackPanel(RackPanelKey::Device(id)));
            layout::column(layout::compact(h.par()).filter_cells, 0, layout::OP_COLUMNS)
        };
        let (kind, slope) = layout::filter_mode(mode);
        let depth = h.app.cur.song_doc.undo_depth();
        for (i, name) in fm4::FILTER_TYPES.iter().enumerate().rev() {
            h.click(center(kind));
            let scene = h.settle();
            let item = scene.iter_popup_glyphs().find(|g| &*g.text == *name).expect("一覧の項目");
            let at = (item.left + 4.0, item.top + 6.0);
            h.click(at);
            assert_eq!(h.value(id, fm4::FILTER_TYPE), i as f64, "floating={floating} {name}");
        }
        assert_eq!(h.app.cur.song_doc.undo_depth(), depth + fm4::FILTER_TYPES.len());
        for want in [0.0, 1.0] {
            h.click(center(slope));
            assert_eq!(h.value(id, fm4::FILTER_SLOPE), want);
        }
    }
}

/// 動かしたつまみをダブルクリックで既定値へ戻すと、音色を動かした印も消える (60 は 0..=1 の f32 を通すとずれる)。
#[test]
fn resetting_a_knob_clears_the_edited_mark() {
    let mut h = Harness::new();
    let id = h.add_fm4();
    h.dev(DeviceEvent::ToggleRackPanel(RackPanelKey::Device(id)));
    let release = fm4::op_param(0, OpParam::Release);
    let (_, knob, _) = *compact_cells(h.par(), 0).iter().find(|c| c.0 == release).unwrap();
    let edited = |h: &mut Harness| h.settle().iter_glyphs().any(|g| &*g.text == "E.Piano *");
    h.drag(center(knob), (0.0, 30.0));
    assert!(edited(&mut h));
    for _ in 0..2 {
        let _ = h.frame(PointerFrame { primary_just_pressed: true, primary_pressed: true, ..hover(center(knob).0, center(knob).1) });
        let _ = h.frame(PointerFrame { primary_just_released: true, ..hover(center(knob).0, center(knob).1) });
    }
    assert!((h.value(id, release) - 60.0).abs() < 1e-3);
    assert!(!edited(&mut h));
}

#[test]
fn touching_a_knob_selects_its_operator() {
    let mut h = Harness::new();
    let id = h.add_fm4();
    h.dev(DeviceEvent::ToggleRackPanel(RackPanelKey::Device(id)));
    let panel = h.par();
    let level = fm4::op_param(2, OpParam::Level);
    let (_, knob, _) = *compact_cells(panel, 0).iter().find(|c| c.0 == level).unwrap();
    h.drag(center(knob), (0.0, 30.0));
    assert_eq!(h.app.fm4_selected_env(id), 2);
}

#[test]
fn algorithm_diagrams_pick_the_algorithm_in_one_undo_step() {
    let mut h = Harness::new();
    let id = h.add_fm4();
    h.dev(DeviceEvent::ToggleRackPanel(RackPanelKey::Device(id)));
    let area = layout::compact(h.par()).algorithms;
    let depth = h.app.cur.song_doc.undo_depth();
    h.click(center(layout::column(area, 7, fm4::ALGORITHMS)));
    assert_eq!(h.value(id, fm4::ALGORITHM), 8.0);
    assert_eq!(h.app.cur.song_doc.undo_depth(), depth + 1);
    // つまみで動かしても整数だけを取る。
    let (_, knob, _) = compact_cells(h.par(), 0)[0];
    h.drag(center(knob), (0.0, 77.0));
    let v = h.value(id, fm4::ALGORITHM);
    assert!(v < 8.0 && v.fract() == 0.0, "{v}");
}

/// 保持の始まりの点は Decay と Sustain を同時に動かし、undo 1 回で両方戻る。
#[test]
fn dragging_the_envelope_point_moves_decay_and_sustain_together() {
    let mut h = Harness::new();
    let id = h.add_fm4();
    h.dev(DeviceEvent::ToggleRackPanel(RackPanelKey::Device(id)));
    let panel = h.par();
    let l = layout::compact(panel);
    h.click((l.ops[1].x + 6.0, l.ops[1].y + 6.0));
    let (decay, sustain) = (fm4::op_param(1, OpParam::Decay), fm4::op_param(1, OpParam::Sustain));
    let before = (h.value(id, decay), h.value(id, sustain));
    let values = STAGES.map(|(p, _)| h.value(id, fm4::op_param(1, p)) as f32);
    let point = EnvAxes::new(l.envelope).points(values)[1];
    let depth = h.app.cur.song_doc.undo_depth();
    h.drag(point, (-30.0, -20.0));
    let after = (h.value(id, decay), h.value(id, sustain));
    assert!(after.0 < before.0 - 10.0 && after.1 > before.1 + 10.0, "{before:?} -> {after:?}");
    assert_eq!(h.app.cur.song_doc.undo_depth(), depth + 1);
    h.app.handle_event(AppEvent::Undo);
    assert_eq!((h.value(id, decay), h.value(id, sustain)), before);
}

/// 2 枚開くと後から開いた方が上。下の画面の見えている所を押すと上に来て、Esc は上から 1 枚ずつ閉じる。
#[test]
fn floating_windows_stack_raise_and_close_from_the_top() {
    let mut h = Harness::new();
    let (a, b) = (h.add_fm4(), h.add_fm4());
    h.toggle_window(a);
    h.toggle_window(b);
    let first = h.window_rect(a);
    h.click((first.x + 6.0, first.y + 60.0));
    assert_eq!(h.windows(), [b, a]);
    let raised = h.window_rect(a);
    assert_eq!((raised.x, raised.y), (first.x, first.y), "前に出しても位置は動かない");

    // タイトルを掴んで動かした位置に残る。
    let first = h.window_rect(a);
    h.drag((first.x + 200.0, first.y + 10.0), (40.0, 30.0));
    let moved = h.window_rect(a);
    assert_eq!((moved.x, moved.y), (first.x + 40.0, first.y + 30.0));

    // 消えた device の画面は出ず、undo で戻る。
    h.app.edit_song(|song| {
        song.remove_device(a);
    });
    let _ = h.settle();
    assert_eq!(h.windows(), [b]);
    h.app.handle_event(AppEvent::Undo);
    assert_eq!(h.windows(), [b, a]);

    // Esc は上から 1 枚ずつ。
    for left in [vec![b], vec![]] {
        h.escape();
        assert_eq!(h.windows(), left);
    }
}

/// 色が付くのは、開いたばかりか最後に押した 1 枚だけ。Ctrl+W と Esc はその画面を閉じ、Ctrl+W は無ければタブを閉じる。
#[test]
fn the_colored_window_is_the_one_the_keys_close() {
    let mut h = Harness::new();
    let (fm4, filter, editor) = (h.add_fm4(), h.add_auto_filter(), h.add_plugin_with_editor());
    // どの順に重なっても、左上の辺りが隠れない所に並べる。
    for (id, pos) in [(fm4, (400.0, 700.0)), (filter, (600.0, 440.0)), (editor, (860.0, 80.0))] {
        h.toggle_window(id);
        h.app.cur.view.look.device_windows.last_mut().unwrap().pos = Some(pos);
        assert_eq!(h.colored(), [id], "開いたばかりの画面");
    }
    let inside = |h: &Harness, id| {
        let r = h.window_rect(id);
        (r.x + 6.0, r.y + 60.0)
    };
    let title = |h: &Harness, id| {
        let r = h.window_rect(id);
        (r.x + 100.0, r.y + 10.0)
    };
    for id in [fm4, filter, editor, fm4] {
        let at = inside(&h, id);
        h.click(at);
        assert_eq!(h.colored(), [id], "中を押した画面");
        h.click(BACKGROUND);
        assert_eq!(h.colored(), [0; 0], "背景を押した");
        let at = title(&h, id);
        h.drag(at, (8.0, 0.0));
        assert_eq!(h.colored(), [id], "タイトルバーを掴んだ画面");
    }
    // 画面の外へはみ出した所も、その画面の一部。
    let r = h.window_rect(editor);
    for at in [(r.x + r.w + 40.0, r.y + 80.0), (r.x + r.w + 6.0, r.y + r.h + 6.0)] {
        let other = title(&h, fm4);
        h.click(other);
        h.click(at);
        assert_eq!(h.colored(), [editor], "{at:?}: エディタのメニューと、大きさを変える角");
    }

    let at = title(&h, filter);
    h.click(at);
    for (name, close) in [("Ctrl+W", Harness::ctrl_w as fn(&mut Harness)), ("Esc", Harness::escape)] {
        if !h.windows().contains(&filter) {
            h.toggle_window(filter);
        }
        h.app.cur.view.look.device_windows.rotate_right(1);
        assert_eq!((h.windows(), h.colored()), (vec![filter, fm4, editor], vec![filter]), "{name}: 一番下でも色は動かない");
        close(&mut h);
        assert_eq!(h.windows(), [fm4, editor], "{name}: 色の付いた画面だけが閉じる");
        assert_eq!(h.colored(), [0; 0], "{name}: 残りの画面へは移らない");
    }
    assert!(h.app.ui_ephemeral.dirty_guard.is_none());
    h.ctrl_w();
    assert_eq!(h.windows(), [fm4, editor]);
    assert!(h.app.ui_ephemeral.dirty_guard.is_some(), "focus のある画面が無ければ、タブを閉じる");
}

/// 中のつまみ・選択肢の一覧・音色の一覧を使っている間も、色は消えない。音色の一覧は、開いた画面と一緒に閉じる。
#[test]
fn the_window_keeps_its_color_while_its_parts_are_used() {
    let mut h = Harness::new();
    let id = h.add_fm4();
    h.toggle_window(id);
    let l = layout::large(h.window(id));
    h.drag(center(large_cells(h.window(id))[0].1), (0.0, -30.0));
    assert_eq!(h.colored(), [id], "つまみ");

    h.click(center(layout::filter_mode(l.filter.mode).0));
    assert_eq!(h.colored(), [id], "開いた選択肢の一覧");
    let scene = h.settle();
    let bottom = scene.iter_popup_glyphs().max_by(|a, b| a.top.total_cmp(&b.top)).expect("一覧の項目");
    let at = (bottom.left + 4.0, bottom.top + 6.0);
    h.click(at);
    assert_eq!(h.colored(), [id], "選んだ後");

    h.click(center(layout::preset_cells(l.preset).name));
    h.click(center(h.browser().search));
    assert!(h.host.focused_widget().is_some(), "検索欄");
    assert_eq!(h.colored(), [id], "検索欄に入力している間");
    h.ctrl_w();
    assert_eq!(h.windows(), [0; 0]);
    assert!(!h.app.cur.peph.fm4_preset.is_open());
    assert!(h.app.ui_ephemeral.dirty_guard.is_none());

    // Rack から開いた一覧は、同じ device の画面を閉じても残る。
    h.toggle_window(id);
    h.dev(DeviceEvent::ToggleRackPanel(RackPanelKey::Device(id)));
    let bar = layout::compact(h.par()).preset;
    h.click(center(layout::preset_cells(bar).name));
    h.close_key(CTRL_SHIFT);
    assert_eq!(h.windows(), [0; 0]);
    assert!(h.app.cur.peph.fm4_preset.is_open());
}

/// キーが画面へ届かない間は、色も付かない: 本体の窓が前面に無い・確認の画面が開いている (どちらも、戻ればまた付く)・
/// 画面の外の欄に入力している。
#[test]
fn the_color_is_off_while_keys_go_elsewhere() {
    let mut h = Harness::new();
    let id = h.add_fm4();
    h.toggle_window(id);
    h.app.activity.main_focused = false;
    assert_eq!(h.colored(), [0; 0]);
    h.app.activity.main_focused = true;
    assert_eq!(h.colored(), [id]);

    h.click(center(layout::preset_cells(layout::large(h.window(id)).preset).save));
    assert_eq!(h.colored(), [0; 0]);
    h.ctrl_w();
    assert!(h.windows() == [id] && h.app.cur.peph.fm4_preset.save.is_some());
    h.escape();
    assert!(h.colored() == [id] && h.app.cur.peph.fm4_preset.save.is_none());

    let target = RenameTarget::Track(h.track);
    h.app.handle_event(AppEvent::BeginRename { target, surface: RenameSurface::Header });
    assert_eq!(h.colored(), [0; 0]);
}

/// つまみやエンベロープの点を掴んだまま Ctrl+W で閉じても、undo は 1 回。離してから開き直した画面は、マウスに付いて
/// 動かない。
#[test]
fn closing_by_key_ends_what_is_held() {
    for point in [false, true] {
        let mut h = Harness::new();
        let id = h.add_fm4();
        h.toggle_window(id);
        let (x, y) = if point {
            let values = STAGES.map(|(p, _)| h.value(id, fm4::op_param(0, p)) as f32);
            EnvAxes::new(layout::large(h.window(id)).ops[0].envelope).points(values)[1]
        } else {
            center(large_cells(h.window(id))[3].1)
        };
        let (before, depth) = (h.values(id), h.app.cur.song_doc.undo_depth());
        h.press((x, y));
        h.hold((x - 10.0, y - 10.0));
        h.hold((x - 20.0, y - 15.0));
        assert!(!h.app.cur.recording.active_param_gestures.is_empty(), "point={point}");
        let held = PointerFrame { primary_pressed: true, ..hover(x - 20.0, y - 15.0) };
        h.key_with(PointerFrame { modifiers: CTRL, ..held }, PhysicalKey::Char('W'));
        h.hold((x - 25.0, y - 20.0));
        assert_eq!(h.windows(), [0; 0], "point={point}");
        assert!(h.app.cur.recording.active_param_gestures.is_empty(), "point={point}");
        h.release((x - 25.0, y - 20.0));
        let after = h.values(id);
        assert_ne!(after, before, "point={point}");
        assert_eq!(h.app.cur.song_doc.undo_depth(), depth + 1, "point={point}");

        h.toggle_window(id);
        for d in [0.0, 20.0, 40.0] {
            let _ = h.frame(hover(x - d, y - d));
        }
        assert_eq!(h.values(id), after, "point={point}: 掴んでいないのに動いた");
    }
}

/// 数値の欄に打ちかけた値は、キーで閉じても ✕ を押したときと同じく確定し、開き直した画面は入力中に戻らない。
#[test]
fn closing_by_key_commits_the_number_being_typed() {
    // 自分の窓に出しているエディタの中で押したキー (本体の窓は前面に無い)。
    let forwarded = |h: &mut Harness| {
        h.app.activity.main_focused = false;
        h.host.inject_shortcut("daw.close_all_device_windows");
        let _ = h.settle();
    };
    for (name, close) in [
        ("Ctrl+W", Harness::ctrl_w as fn(&mut Harness)),
        ("Ctrl+Shift+W", |h| h.close_key(CTRL_SHIFT)),
        ("転送された Ctrl+Shift+W", forwarded),
    ] {
        let mut h = Harness::new();
        let id = h.add_fm4();
        h.toggle_window(id);
        let (param, _, number) = large_cells(h.window(id))[3];
        h.click(center(number));
        h.type_five();
        assert_ne!(h.value(id, param), 5.0, "{name}: まだ確定していない");
        assert_eq!(h.colored(), [id], "{name}: 入力している間も色は付いたまま");
        close(&mut h);
        assert_eq!((h.windows(), h.value(id, param)), (vec![], 5.0), "{name}");
        h.toggle_window(id);
        assert!(h.host.focused_widget().is_none(), "{name}");
    }
}

/// エディタは、絵が届いてから focus を取る。待っている間に使い始めたエディタからは奪わない。
#[test]
fn an_editor_takes_the_focus_when_its_picture_arrives() {
    for busy in [false, true] {
        let mut h = Harness::new();
        let (other, late) = (h.add_plugin_with_editor(), h.add_plugin_with_editor());
        let device = h.app.dev(late);
        let picture = h.app.ui_ephemeral.editor_panels.remove(&device).unwrap();
        h.toggle_window(other);
        h.click(BACKGROUND);
        h.toggle_window(late);
        assert_eq!(h.colored(), [0; 0], "絵がまだ無い");
        if busy {
            let r = h.window_rect(other);
            h.click((r.x + 100.0, r.y + 10.0));
        }
        h.app.ui_ephemeral.editor_panels.insert(device, picture);
        let _ = h.settle();
        assert_eq!(h.colored(), [if busy { other } else { late }], "busy={busy}");
    }
}

/// 運んでいるファイルは、pointer の下の一番上のエディタ (開いているメニューも) に届く。ファイルを運んでいない、ただ押した
/// ままの動きは届かない。他のアプリから落とされたファイルは、エディタへ渡り、裏のアレンジには入らない。
#[test]
fn carried_files_go_to_the_editor_under_the_pointer() {
    use editor_wire::ToShell;
    let mut h = Harness::new();
    let id = h.add_plugin_with_editor();
    h.toggle_window(id);
    let (body, xid) = (h.window(id), 10 * id as u32);
    let (x, y) = (body.x + 50.0, body.y + 60.0);
    let _ = h.settle();
    let sent = |h: &mut Harness| -> Vec<ToShell> {
        let out = std::mem::take(&mut h.app.ui_ephemeral.editor_input.outbox);
        out.into_iter().filter(|m| format!("{m:?}").starts_with("Files")).collect()
    };
    let uris = vec!["file:///s/a%20b.wav".to_string()];
    h.press(BACKGROUND);
    h.hold((x, y));
    assert_eq!(sent(&mut h), [], "ファイルを運んでいない");
    h.app.ui_ephemeral.own_file_drag = vec!["/s/a b.wav".into()];
    h.hold((x, y));
    assert_eq!(sent(&mut h), [ToShell::FilesEntered { xid, at: (50.0, 60.0), uris: uris.clone() }]);
    h.hold((x, y));
    assert_eq!(sent(&mut h), [], "動いていない");
    h.hold((x + 10.0, y));
    assert_eq!(sent(&mut h), [ToShell::FilesMoved { at: (60.0, 60.0) }]);
    h.hold((body.x + 410.0, body.y + 10.0));
    assert!(matches!(sent(&mut h)[..], [ToShell::FilesEntered { xid: menu, .. }] if menu == xid + 1), "メニュー");
    h.hold(BACKGROUND);
    assert_eq!(sent(&mut h), [ToShell::FilesLeft]);
    h.app.ui_ephemeral.own_file_drag.clear();
    h.release(BACKGROUND);
    assert_eq!(sent(&mut h), []);

    let depth = h.app.cur.song_doc.undo_depth();
    let file_drop = Some(DroppedFiles { paths: vec!["/s/a b.wav".into()], position: (x, y) });
    let _ = h.input(FrameInput { file_drop, ..FrameInput::default() });
    assert_eq!(sent(&mut h), [ToShell::FilesEntered { xid, at: (50.0, 60.0), uris }, ToShell::FilesDropped]);
    assert_eq!(h.app.cur.song_doc.undo_depth(), depth);
}

/// 画面に focus があっても、閉じるキー以外は本体のもの (Space = 再生)。
#[test]
fn other_keys_still_go_to_the_main_window() {
    let mut h = Harness::new();
    let id = h.add_fm4();
    h.toggle_window(id);
    h.key(PhysicalKey::Space);
    assert!(std::iter::from_fn(|| h._audio.try_recv().ok()).any(|c| matches!(c, AudioCommand::Play { .. })));
    assert_eq!(h.colored(), [id]);
}

/// タブを替えると、打ちかけの数字と掴んでいるつまみは捨てる。替わった先のタブにある、同じ id の部品には書き込まない。
#[test]
fn input_does_not_go_on_in_another_tab() {
    type Start = fn(&mut Harness, u64) -> PointerFrame;
    let hold_a_rack_knob: Start = |h, _| {
        let (x, y) = center(compact_cells(h.par(), 0)[3].1);
        h.press((x, y));
        h.hold((x, y + 30.0));
        PointerFrame { primary_pressed: true, ..hover(x, y + 30.0) }
    };
    let type_in_the_window: Start = |h, id| {
        h.click(center(large_cells(h.window(id))[3].2));
        h.type_five();
        PointerFrame::default()
    };
    let type_the_tempo: Start = |h, _| {
        let scene = h.settle();
        let label = scene.iter_glyphs().find(|g| &*g.text == "BPM").expect("テンポの欄の見出し");
        h.click((label.left + 50.0, label.top + 6.0));
        h.type_five();
        PointerFrame::default()
    };
    for (name, start, by_mouse) in [
        ("Rack の掴んだつまみ", hold_a_rack_knob, false),
        ("画面の数値", type_in_the_window, false),
        ("画面の数値", type_in_the_window, true),
        ("テンポ", type_the_tempo, false),
        ("テンポ", type_the_tempo, true),
    ] {
        let mut h = Harness::new();
        let other = h.app.pk();
        let id = h.add_fm4();
        h.dev(DeviceEvent::ToggleRackPanel(RackPanelKey::Device(id)));
        h.toggle_window(id);
        let song = |h: &Harness| (h.values(id), h.app.cur.song_doc.song().bpm, h.app.cur.song_doc.undo_depth());
        let before = song(&h);
        h.new_tab();
        assert_eq!(h.add_fm4(), id, "どちらのタブの FM4 も同じ id");
        h.dev(DeviceEvent::ToggleRackPanel(RackPanelKey::Device(id)));
        h.toggle_window(id);

        let held = start(&mut h, id);
        if by_mouse {
            let strip = Rect { h: tab_strip::TAB_H, y: root::MENU_H, ..SCREEN_RECT };
            h.click(center(tab_strip::layout(&h.app, strip)[0].1));
        } else {
            h.key_with(PointerFrame { modifiers: CTRL, ..held }, PhysicalKey::Tab);
        }
        assert_eq!(h.app.pk(), other, "{name}");
        if let Some((x, y)) = held.pos {
            h.hold((x, y + 20.0));
            h.hold((x, y + 40.0));
            h.release((x, y + 40.0));
        }
        h.key(PhysicalKey::Enter);
        h.click(BACKGROUND);
        assert_eq!(song(&h), before, "{name} (by_mouse={by_mouse})");
    }
}

/// 別のタブへ行って戻った画面は、押すまで色が付かない。Ctrl+Shift+W は、色が無くても、全部のタブの画面を閉じる。
#[test]
fn closing_all_windows_reaches_every_tab() {
    let mut h = Harness::new();
    let first = h.app.pk();
    let (a, b) = (h.add_fm4(), h.add_auto_filter());
    h.toggle_window(a);
    h.toggle_window(b);
    h.new_tab();
    let second = h.app.pk();
    let c = h.add_fm4();
    h.toggle_window(c);
    assert_eq!(h.colored(), [c]);
    h.app.handle_event(AppEvent::Tab(TabEvent::Switch(first)));
    assert_eq!((h.windows(), h.colored()), (vec![a, b], vec![]));
    h.close_key(CTRL_SHIFT);
    assert_eq!(h.windows(), [0; 0]);
    h.app.handle_event(AppEvent::Tab(TabEvent::Switch(second)));
    assert_eq!(h.windows(), [0; 0]);
}

/// Parallel の奥 (幅が 4px ずつ狭くなる) でも、欄とつまみは互いに重ならず、パネルからはみ出さない。
#[test]
fn cells_do_not_overlap_down_to_a_narrow_rack() {
    let full = daw_gui::handler::inspector_view::INSPECTOR_DEFAULT_W
        - inspector_layout::RESIZE_HANDLE_W
        - 2.0 * inspector_layout::PAD
        - inspector_layout::ROW_NAME_X;
    for depth in 0..4 {
        let w = full - depth as f32 * inspector_layout::RACK_INDENT;
        let panel = Rect { x: 0.0, y: 0.0, w, h: layout::COMPACT_H };
        check_no_overlap(panel, &compact_cells(panel, 0));
        let l = layout::compact(panel);
        assert!((l.adsr.y + l.adsr.h + native_panel::layout::PAD - layout::COMPACT_H).abs() < 0.01, "高さの式と配置が同じ");
    }
    let panel = Rect { x: 0.0, y: 0.0, w: layout::LARGE_W, h: layout::LARGE_H };
    check_no_overlap(panel, &large_cells(panel));
}

fn check_no_overlap(panel: Rect, cells: &[(u32, Rect, Rect)]) {
    let rects: Vec<Rect> = cells.iter().flat_map(|c| [c.1, c.2]).collect();
    for (i, a) in rects.iter().enumerate() {
        assert!(a.x >= panel.x && a.x + a.w <= panel.x + panel.w && a.y + a.h <= panel.y + panel.h, "{a:?} が外 {panel:?}");
        for b in &rects[i + 1..] {
            assert!(!overlaps(*a, *b), "w={}: {a:?} と {b:?}", panel.w);
        }
    }
}

/// 一覧は音色を押しても開いたままで、↑↓ でも送れる。続けて試した分は undo 1 回で開く前へ戻る。Rack と浮かぶ画面の
/// どちらからでも同じ。
#[test]
fn auditioning_presets_keeps_the_list_open_and_is_one_undo_step() {
    for floating in [false, true] {
        let mut h = Harness::new();
        let id = h.add_fm4();
        let bar = if floating {
            h.toggle_window(id);
            layout::large(h.window(id)).preset
        } else {
            h.dev(DeviceEvent::ToggleRackPanel(RackPanelKey::Device(id)));
            layout::compact(h.par()).preset
        };
        let before = h.values(id);
        assert_eq!(before, factory()[0].values);
        let depth = h.app.cur.song_doc.undo_depth();
        h.click(center(layout::preset_cells(bar).name));
        for i in [3, 1] {
            let at = h.preset_row(i);
            h.click(at);
            assert_eq!(h.values(id), factory()[i].values, "floating={floating}");
            assert_eq!(h.preset_name(id), factory()[i].name);
        }
        h.key(PhysicalKey::ArrowDown);
        assert_eq!(h.preset_name(id), factory()[2].name);
        h.key(PhysicalKey::ArrowUp);
        h.key(PhysicalKey::ArrowUp);
        h.key(PhysicalKey::ArrowUp);
        assert_eq!(h.preset_name(id), factory()[0].name, "端で止まる");
        h.key(PhysicalKey::ArrowDown);
        assert!(h.app.cur.peph.fm4_preset.is_open());
        if floating {
            h.escape();
            assert_eq!(h.windows(), [id], "Esc は一覧だけを閉じる");
        } else {
            h.click(BACKGROUND);
        }
        assert!(!h.app.cur.peph.fm4_preset.is_open());
        assert_eq!(h.app.cur.song_doc.undo_depth(), depth + 1);
        h.app.handle_event(AppEvent::Undo);
        assert_eq!((h.values(id), h.preset_name(id)), (before, factory()[0].name.to_string()));
    }
}

/// 一覧を開いたまま別の編集をしたら、音色の試聴とは別の undo になる。
#[test]
fn other_edits_while_the_list_is_open_are_separate_undo_steps() {
    let mut h = Harness::new();
    let id = h.add_fm4();
    h.dev(DeviceEvent::ToggleRackPanel(RackPanelKey::Device(id)));
    let cells = layout::preset_cells(layout::compact(h.par()).preset);
    h.click(center(cells.name));
    h.preset(Fm4PresetEvent::Move(1));
    h.preset(Fm4PresetEvent::Move(1));
    h.app.handle_event(AppEvent::AddInstrumentTrack);
    h.preset(Fm4PresetEvent::Move(1));
    let tracks = h.app.cur.song_doc.song().tracks.len();
    h.app.handle_event(AppEvent::Undo);
    assert_eq!((h.preset_name(id), h.app.cur.song_doc.song().tracks.len()), (factory()[2].name.into(), tracks));
    h.app.handle_event(AppEvent::Undo);
    assert_eq!((h.preset_name(id), h.app.cur.song_doc.song().tracks.len()), (factory()[2].name.into(), tracks - 1));
    h.app.handle_event(AppEvent::Undo);
    assert_eq!(h.preset_name(id), factory()[0].name);
}

/// ◀ ▶ は 1 回ずつ undo でき、端で反対側へ回る。オートメーションのカーブと変調の割り当ては変えない。
#[test]
fn stepping_presets_leaves_automation_and_modulation_alone() {
    let mut h = Harness::new();
    let id = h.add_fm4();
    h.modulate(id, fm4::op_param(1, OpParam::Level), 0.4);
    h.dev(DeviceEvent::ToggleRackPanel(RackPanelKey::Device(id)));
    let cells = layout::preset_cells(layout::compact(h.par()).preset);
    let routings = h.app.cur.song_doc.song().tracks[0].mod_routings.clone();
    assert!(!routings.is_empty());
    let depth = h.app.cur.song_doc.undo_depth();
    h.click(center(cells.prev));
    assert_eq!(h.preset_name(id), factory().last().unwrap().name);
    h.click(center(cells.next));
    h.click(center(cells.next));
    assert_eq!(h.values(id), factory()[1].values);
    assert_eq!(h.app.cur.song_doc.undo_depth(), depth + 3);
    let track = &h.app.cur.song_doc.song().tracks[0];
    assert_eq!(track.mod_routings, routings);
    assert!(track.automation_lanes.is_empty(), "値のためのレーンは作らない");
    // 曲と一緒に保存され、開き直しても名前が残る。
    let json = serde_json::to_string(h.app.cur.song_doc.song()).unwrap();
    let back: common::model::Song = serde_json::from_str(&json).unwrap();
    assert_eq!(back.plugin_by_id(id).unwrap().preset, h.app.cur.song_doc.song().plugin_by_id(id).unwrap().preset);
}

/// 保存 → 一覧に出る → 上書きは確認してから → 改名 → 削除。
#[test]
fn saving_renaming_and_deleting_my_presets() {
    let mut h = Harness::new();
    let id = h.add_fm4();
    h.dev(DeviceEvent::ToggleRackPanel(RackPanelKey::Device(id)));
    let cells = layout::preset_cells(layout::compact(h.par()).preset);
    let shows = |h: &mut Harness, text: &str| h.settle().iter_glyphs().any(|g| &*g.text == text);
    h.dev(DeviceEvent::SetPluginParam { device_id: id, param_id: fm4::FEEDBACK, value_real: 33.3 });
    assert!(shows(&mut h, "E.Piano *"), "動かした印");

    let save = |h: &mut Harness, name: &str| {
        h.click(center(cells.save));
        h.preset(Fm4PresetEvent::SetName(name.into()));
        h.preset(Fm4PresetEvent::SetCategory(Category::Lead));
        h.preset(Fm4PresetEvent::ConfirmSave);
    };
    save(&mut h, " 私の音 ");
    let mine = h.saved();
    assert_eq!((mine.len(), &*mine[0].name, mine[0].category), (1, "私の音", Category::Lead));
    assert_eq!(mine[0].values, h.values(id));
    assert!(shows(&mut h, "私の音"), "印は消える");

    // 同じ名前は 1 度確かめてから、同じ 1 件を置き換える。
    h.dev(DeviceEvent::SetPluginParam { device_id: id, param_id: fm4::FEEDBACK, value_real: 50.0 });
    save(&mut h, "私の音");
    assert_eq!(h.saved()[0].values[fm4::FEEDBACK as usize], 33.3, "まだ書いていない");
    h.preset(Fm4PresetEvent::ConfirmSave);
    assert_eq!((h.saved().len(), h.saved()[0].values[fm4::FEEDBACK as usize]), (1, 50.0));

    // 別のシンセでも使える。
    let user = h.saved()[0].id;
    h.click(center(cells.next));
    h.click(center(cells.name));
    h.preset(Fm4PresetEvent::SetTab(Tab::Mine));
    let _ = h.settle();
    let at = h.preset_row(0);
    h.click(at);
    assert_eq!(h.app.cur.peph.fm4_preset.browser.as_ref().unwrap().visible(&h.app.ui_prefs.fm4_presets)[0].key, PresetKey::User(user));
    assert_eq!((h.preset_name(id), h.value(id, fm4::FEEDBACK)), ("私の音".to_string(), 50.0));

    // 右クリックのメニューから改名。
    let _ = h.frame(PointerFrame { secondary_just_pressed: true, ..hover(at.0, at.1) });
    let _ = h.frame(PointerFrame { secondary_just_released: true, ..hover(at.0, at.1) });
    let scene = h.settle();
    let item = scene.iter_popup_glyphs().find(|g| &*g.text == "名前を変更").expect("メニュー");
    let item = (item.left + 10.0, item.top + 6.0);
    h.click(item);
    assert!(h.app.cur.peph.fm4_preset.browser.as_ref().unwrap().row_action.is_some());
    h.preset(Fm4PresetEvent::SetRename("別の名前".into()));
    h.preset(Fm4PresetEvent::CommitRename);
    assert_eq!((&*h.saved()[0].name, &*h.preset_name(id)), ("別の名前", "別の名前"));

    // 名前は音色の側が持つ: 改名は曲の編集にならず、undo しても古い名前に戻らない。
    h.app.handle_event(AppEvent::Undo);
    h.app.handle_event(AppEvent::Redo);
    assert_eq!(h.preset_name(id), "別の名前");

    // 確認の途中のキーは曲の編集へ落ちず、Enter は確認に答える。ほかを押すか検索すると確認をやめる。
    let acting = |h: &Harness| h.app.cur.peph.fm4_preset.browser.as_ref().is_some_and(|b| b.row_action.is_some());
    let depth = h.app.cur.song_doc.undo_depth();
    for stop in 0..2 {
        h.preset(Fm4PresetEvent::AskDelete(user));
        let _ = h.settle();
        h.key(PhysicalKey::Delete);
        h.key(PhysicalKey::ArrowUp);
        assert!(acting(&h) && h.app.cur.song_doc.undo_depth() == depth);
        if stop == 0 {
            h.preset(Fm4PresetEvent::SetQuery("無い".into()));
            h.preset(Fm4PresetEvent::SetQuery(String::new()));
        } else {
            let at = h.preset_row(5);
            h.click(at);
        }
        assert!(!acting(&h));
    }

    // 確認中の Esc は確認だけをやめる。
    h.preset(Fm4PresetEvent::AskDelete(user));
    h.escape();
    assert!(h.app.cur.peph.fm4_preset.browser.as_ref().is_some_and(|b| b.row_action.is_none()));
    h.preset(Fm4PresetEvent::AskDelete(user));
    let _ = h.settle();
    h.key(PhysicalKey::Enter);
    assert!(h.saved().is_empty());
    assert_eq!(h.value(id, fm4::FEEDBACK), 50.0, "ファイルを消しても音は変わらない");
}

/// 押している 2 音 (減衰の途中と立ち上がり) と、離した 1 音。
fn sounding() -> Fm4View {
    let mut view = Fm4View { n_voices: 3, ..Fm4View::default() };
    view.sound = Sound {
        algorithm: 4,
        ratio: [1.0, 1.0, 1.0, 14.0],
        amp: [0.8, 0.25, 0.5, 0.04],
        filter: 1,
        steep: true,
        cutoff: 62.0,
        damping: 0.3,
        ..Sound::default()
    };
    view.voices[0] = VoiceView { env: [0.7, 0.5, 0.6, 0.2, 0.4], decayed: [0.3; ENVS], ..VoiceView::default() };
    view.voices[1] = VoiceView { env: [0.6; ENVS], attacking: 0b11111, ..VoiceView::default() };
    view.voices[2] =
        VoiceView { env: [0.2, 0.1, 0.2, 0.05, 0.1], released_from: [0.5; ENVS], released: true, ..VoiceView::default() };
    view
}

/// 目視用の PNG (GPU が無ければ書かない)。
#[test]
fn shots() {
    let Some(mut renderer) = gpu::open(W, H) else { return };
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/fm4_shots");
    std::fs::create_dir_all(&dir).unwrap();
    for &(theme, _) in daw_gui::theme::BUILTIN_THEMES {
        let mut h = Harness::new();
        h.theme(theme);
        let id = h.add_fm4();
        h.dev(DeviceEvent::ToggleRackPanel(RackPanelKey::Device(id)));
        h.dev(DeviceEvent::SetPluginParam { device_id: id, param_id: fm4::op_param(0, OpParam::Release), value_real: 100.0 });
        h.dev(DeviceEvent::SetPluginParam { device_id: id, param_id: fm4::PITCH, value_real: -24.0 });
        h.app.cur.view.look.fm4_selected_env.insert(id, 1);
        h.dev(DeviceEvent::SetPluginParam { device_id: id, param_id: fm4::FILTER_TYPE, value_real: 4.0 });
        h.modulate(id, fm4::env_param(FILTER_ENV, OpParam::Decay), 0.2);
        h.modulate(id, fm4::op_param(1, OpParam::Sustain), 0.4);
        h.modulate(id, fm4::op_param(2, OpParam::Decay), -0.2);
        let mut shot = |h: &mut Harness, name: &str| {
            let rgba = renderer.render_to_rgba(&h.settle()).expect("render");
            image::save_buffer(dir.join(format!("{theme}_{name}.png")), &rgba, W, H, image::ColorType::Rgba8).expect("png");
        };
        let show_window = |h: &mut Harness, open: bool| {
            if h.app.device_window_open(id) != open {
                h.dev(DeviceEvent::ToggleDeviceWindow { device_id: id });
            }
        };
        for (name, window, width) in [("rack", false, 360.0), ("window", true, 360.0), ("rack_wide", false, 640.0)] {
            show_window(&mut h, window);
            h.app.ui_prefs.side.inspector_w = width;
            shot(&mut h, name);
        }
        h.app.ui_prefs.side.inspector_w = 360.0;
        h.dev(DeviceEvent::SetPluginParam { device_id: id, param_id: fm4::FILTER_TYPE, value_real: 1.0 });
        h.app.handle_event(AppEvent::Fm4ViewTick { project: h.app.cur.key, views: vec![(id, sounding())] });
        for (name, window) in [("rack_live", false), ("window_live", true)] {
            show_window(&mut h, window);
            shot(&mut h, name);
        }
        h.dev(DeviceEvent::ToggleDeviceWindow { device_id: id });
        h.app.handle_event(AppEvent::Fm4ViewTick { project: h.app.cur.key, views: Vec::new() });
        h.app.cur.view.look.fm4_selected_env.insert(id, FILTER_ENV);
        h.dev(DeviceEvent::SetPluginParam { device_id: id, param_id: fm4::FILTER_TYPE, value_real: 0.0 });
        shot(&mut h, "filter_off");
        for name in ["presets", "preset_save"] {
            if name == "presets" {
                let bar = layout::compact(h.par()).preset;
                h.click(center(layout::preset_cells(bar).name));
                let at = h.preset_row(6);
                h.click(at);
            } else {
                h.preset(Fm4PresetEvent::Save { device_id: id });
            }
            shot(&mut h, name);
        }
    }
}

/// 整数だけを取る値は、欄のドラッグ中も、オートメーションのレーン見出しから書いても整数のまま。
/// 押しただけでは録音も undo もしない。横にだけ動かしたら Sustain は録音しない。
#[test]
fn whole_numbers_stay_whole_and_only_moved_axes_are_recorded() {
    let mut h = Harness::new();
    let id = h.add_fm4();
    h.dev(DeviceEvent::ToggleRackPanel(RackPanelKey::Device(id)));
    let panel = h.par();
    let ratio = fm4::op_param(0, OpParam::Ratio);
    let (_, _, field) = *compact_cells(panel, 0).iter().find(|c| c.0 == ratio).unwrap();
    let at = center(field);
    h.press(at);
    for dx in 1..=30 {
        h.hold((at.0 + dx as f32, at.1));
        assert_eq!(h.value(id, ratio).fract(), 0.0);
    }
    h.release((at.0 + 30.0, at.1));
    assert!(h.value(id, ratio) > 1.0);

    let track_id = h.track;
    let target = AutomationTarget::PluginParam { device_id: id, param_id: ratio, legacy_device_index: None };
    let lane = common::model::AutomationLane::new(target, h.value(id, ratio));
    let lane_id = h.app.edit_song(|song| song.push_lane(track_id, lane)).flatten().expect("lane");
    h.app.handle_event(AppEvent::SetLaneDefault { track_id, lane_id, prev_norm: 0.0, next_norm: 0.23 });
    assert_eq!(h.value(id, ratio).fract(), 0.0, "レーン見出しから書いても整数");

    let envelope = layout::compact(panel).envelope;
    let values = STAGES.map(|(p, _)| h.value(id, fm4::op_param(0, p)) as f32);
    let point = EnvAxes::new(envelope).points(values)[1];
    let depth = h.app.cur.song_doc.undo_depth();
    h.press(point);
    h.hold(point);
    assert!(h.app.cur.recording.active_param_gestures.is_empty(), "押しただけ");
    h.hold((point.0 - 20.0, point.1));
    h.hold((point.0 - 30.0, point.1));
    assert_eq!(h.app.cur.recording.active_param_gestures.len(), 1, "動いた Decay だけ");
    h.release((point.0 - 30.0, point.1));
    assert_eq!(h.app.cur.song_doc.undo_depth(), depth + 1);
}
