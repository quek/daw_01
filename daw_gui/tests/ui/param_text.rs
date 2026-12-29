//! 外部 plugin の param の値を、plugin の返す文字で出し、打った文字も plugin に読んでもらう
//! (`daw_gui/src/handler/param_text.rs`)。`build_root` と合成の入力で、host の答えは手で返す。

use std::sync::Arc;

use common::model::{
    AutomationClip, AutomationClipKey, AutomationContent, AutomationCurve, AutomationLane, AutomationPoint,
    AutomationPointKey, AutomationTarget, ClipContent, Device, PluginInstance, RackPanelKey, Track,
};
use common::plugin_db::{PluginDatabase, PluginEntry};
use common::plugin_format::PluginFormat;
use common::protocol::{AudioCommand, DeviceAddr, PluginCommand, PluginEvent, PluginParamInfo};
use tokio::sync::mpsc::{self, UnboundedReceiver};

use daw_gui::app::{AppData, AppEvent};
use daw_gui::dispatcher::{BackgroundDispatcher, JobDispatcher, NoopJobDispatcher, RecordingDispatcher};
use daw_gui::event_device::DeviceEvent;
use daw_gui::widgets::select_modifier::SelectModifier;
use daw_ui_core::{FrameInput, PointerFrame, UiHost};
use daw_ui_platform::{ElementState, KeyEvent, PhysicalKey, PhysicalSize};
use daw_ui_renderer::Scene;

const PARAM: u32 = 7;
const POINT: AutomationPointKey = AutomationPointKey { clip: AutomationClipKey { track: 1, lane: 1, clip: 1 }, point: 1 };

struct Harness {
    app: AppData,
    host: UiHost<AppData>,
    _audio: UnboundedReceiver<AudioCommand>,
    plugin: UnboundedReceiver<PluginCommand>,
    device: DeviceAddr,
}

impl Harness {
    /// Cutoff (0..=1、いまの値 0.5) だけを持つ、窓の無い plugin。Par を開いてある。
    fn new() -> Self {
        let (audio_tx, audio) = mpsc::unbounded_channel();
        let (plugin_tx, plugin) = mpsc::unbounded_channel();
        let events: Arc<dyn BackgroundDispatcher> = RecordingDispatcher::new();
        let jobs: Arc<dyn JobDispatcher> = Arc::new(NoopJobDispatcher);
        let mut app = AppData::new(audio_tx, plugin_tx, None, None, events, jobs, None, None, 48_000);
        let entry = PluginEntry {
            id: "com.example.fx".into(),
            format: PluginFormat::Clap,
            name: "Fx".into(),
            vendor: String::new(),
            version: String::new(),
            features: Vec::new(),
            path: "/fake/fx.clap".into(),
            descriptor_index: 0,
            has_note_input: false,
            has_note_output: false,
            has_audio_output: true,
            has_audio_input: true,
            has_video_input: false,
            has_video_output: false,
            has_embedded_gui: false,
        };
        app.ipc.plugin_db = Some(Arc::new(PluginDatabase::new(vec![entry], None, 0)));
        let device_id = 42;
        app.edit_song(|song| {
            let mut inst = PluginInstance::new("com.example.fx".into(), PluginFormat::Clap);
            inst.id = device_id;
            let target = AutomationTarget::PluginParam { device_id, param_id: PARAM, legacy_device_index: None };
            let points = vec![AutomationPoint { id: 1, time_beat: 1.0, value: 0.25, curve: AutomationCurve::Linear }];
            song.clip_contents.insert(501, ClipContent::Automation(AutomationContent { points, next_point_id: 2 }));
            let clip = AutomationClip { id: 1, length_beats: 8.0, content_id: 501, ..AutomationClip::default() };
            let lane = AutomationLane { id: 1, height_px: 80, clips: vec![clip], next_clip_id: 2, ..AutomationLane::new(target, 0.5) };
            song.tracks = vec![Track { id: 1, devices: vec![Device::Plugin(inst)], automation_lanes: vec![lane], ..Track::default() }];
        });
        app.cur.view.look.expanded_automation_tracks.insert(1);
        app.apply_select_tracks(1, SelectModifier::Single, &[1]);
        let device = DeviceAddr { project: app.cur.key, device_id };
        let mut h = Self { app, host: UiHost::no_redraw(), _audio: audio, plugin, device };
        let info = PluginParamInfo {
            id: PARAM,
            name: "Cutoff".into(),
            module: String::new(),
            min_value: 0.0,
            max_value: 1.0,
            default_value: 0.5,
            flags: 0,
        };
        h.tell(PluginEvent::PluginParamList { device, params: vec![info] });
        h.app.handle_event(AppEvent::Device(DeviceEvent::ToggleRackPanel(RackPanelKey::Device(device_id))));
        h
    }

    fn tell(&mut self, event: PluginEvent) {
        self.app.handle_event(AppEvent::Plugin(event));
    }

    fn frame(&mut self, input: FrameInput) -> Scene {
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: 1400, height: 900 };
        self.host.frame(&mut self.app, &mut scene, screen, input, |app, ui| {
            daw_gui::view::root::build_root(app, ui, screen);
        });
        self.app.flush_all_song_sync();
        scene
    }

    /// 聞かれた値に `say` で答えながら、落ち着くまで描く。戻り値 = (最後の画面の文字, 聞かれた回数)。
    fn settle(&mut self, say: impl Fn(f64) -> Option<String>) -> (Vec<String>, usize) {
        let mut asked = 0;
        let mut scene = Scene::new();
        for _ in 0..6 {
            scene = self.frame(FrameInput::default());
            while let Ok(cmd) = self.plugin.try_recv() {
                if let PluginCommand::AskParamTexts { device, values } = cmd {
                    asked += 1;
                    let texts = values.into_iter().map(|(id, v)| (id, v, say(v))).collect();
                    self.tell(PluginEvent::PluginParamTexts { device, texts });
                }
            }
        }
        (scene.iter_glyphs().map(|g| g.text.to_string()).collect(), asked)
    }

    fn click(&mut self, text: &str) {
        let scene = self.frame(FrameInput::default());
        let g = scene.iter_glyphs().find(|g| &*g.text == text).unwrap_or_else(|| panic!("`{text}` が画面にない"));
        let pos = Some((g.left + 6.0, g.top + 6.0));
        let hover = PointerFrame { pos, ..PointerFrame::default() };
        let press = PointerFrame { primary_just_pressed: true, primary_pressed: true, ..hover };
        let release = PointerFrame { primary_just_released: true, ..hover };
        for pointer in [hover, press, release, PointerFrame::default()] {
            self.frame(FrameInput { pointer, ..FrameInput::default() });
        }
    }

    /// 開いている欄に打って Enter。plugin に読んでもらう要求の番号を返す。
    fn type_text(&mut self, typed: &str) -> u64 {
        let key = |physical_key, text: Option<&str>| {
            let key = KeyEvent { state: ElementState::Pressed, text: text.map(Into::into), physical_key, repeat: false };
            FrameInput { keyboard: vec![key], ..FrameInput::default() }
        };
        self.frame(key(PhysicalKey::Char('X'), Some(typed)));
        self.frame(key(PhysicalKey::Enter, None));
        self.frame(FrameInput::default());
        let mut requests = Vec::new();
        while let Ok(cmd) = self.plugin.try_recv() {
            if let PluginCommand::ReadParamText { request, param_id, text, .. } = cmd {
                assert_eq!((param_id, text.as_str()), (PARAM, typed));
                requests.push(request);
            }
        }
        assert_eq!(requests.len(), 1);
        requests[0]
    }

    fn base(&self) -> f64 {
        self.app.cur.song_doc.song().tracks[0].automation_lanes[0].default_value
    }

    fn point(&self) -> f64 {
        self.app.cur.song_doc.song().automation_point(POINT).unwrap().1.value
    }
}

fn hz(value: f64) -> Option<String> {
    Some(format!("{} Hz", value * 1000.0))
}

#[test]
fn par_の値は_plugin_の文字で出し_打った文字は_plugin_が読む() {
    let mut h = Harness::new();
    let (texts, asked) = h.settle(hz);
    assert!(texts.iter().any(|t| t == "500 Hz"), "{texts:?}");
    assert!(!texts.iter().any(|t| t == "0.500"));
    assert_eq!(asked, 1, "Par とレーンに出ていても、同じ値は 1 度しか聞かない");
    assert_eq!(texts.iter().filter(|t| *t == "500 Hz").count(), 2, "Par とレーンの既定値");

    h.click("500 Hz");
    let request = h.type_text("2k");
    assert_eq!(h.base(), 0.5, "答えが来るまで書かない");
    h.tell(PluginEvent::PluginParamTextRead { device: h.device, request, value: Some(0.75) });
    assert_eq!(h.base(), 0.75);
    assert!(h.settle(hz).0.iter().any(|t| t == "750 Hz"));
    h.app.handle_event(AppEvent::Undo);
    assert_eq!(h.base(), 0.5, "1 回で戻る");

    // 続けて押すとダブルクリックになるので、別の画面で。
    let mut h = Harness::new();
    h.settle(hz);
    h.click("500 Hz");
    let request = h.type_text("???");
    h.tell(PluginEvent::PluginParamTextRead { device: h.device, request, value: None });
    assert_eq!(h.base(), 0.5, "読めない文字では変えない");
    assert!(h.settle(hz).0.iter().any(|t| t == "500 Hz"));
}

#[test]
fn 文字を返さない_plugin_の値は_数値のまま打てる() {
    let mut h = Harness::new();
    let (texts, _) = h.settle(|_| None);
    assert!(texts.iter().any(|t| t == "0.500"), "{texts:?}");
    h.click("0.500");
    for (key, text) in [(PhysicalKey::Char('X'), Some("0.25")), (PhysicalKey::Enter, None)] {
        let key = KeyEvent { state: ElementState::Pressed, text: text.map(Into::into), physical_key: key, repeat: false };
        h.frame(FrameInput { keyboard: vec![key], ..FrameInput::default() });
    }
    assert_eq!(h.base(), 0.25);
}

#[test]
fn 点の入力欄も_plugin_の文字で開き_plugin_が読む() {
    let mut h = Harness::new();
    h.settle(hz);
    h.app.handle_event(AppEvent::BeginEditAutomationPointValue { key: POINT });
    let (texts, _) = h.settle(hz);
    assert!(texts.iter().any(|t| t == "250 Hz"), "{texts:?}");
    let request = h.type_text("1k");
    assert_eq!(h.app.cur.peph.editing_automation_point, None);
    h.tell(PluginEvent::PluginParamTextRead { device: h.device, request, value: Some(5.0) });
    assert_eq!(h.point(), 1.0, "値域に収める");
}
