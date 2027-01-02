//! クリップの右クリックメニュー (アレンジのクリップとランチャーのセルで共通) を、ルート view を毎フレーム組んで押す。

use std::sync::Arc;

use common::model::{
    AudioContent, AudioEvent, AutomationClip, AutomationClipKey, AutomationContent, AutomationLane, AutomationTarget, Clip,
    ClipContent, ClipKey, FollowMode, LaneRef, LaunchSettings, LauncherLayout, MASTER_TRACK_ID, SessionAutomationClip, TrackBuiltinParam,
};
use tokio::sync::mpsc;

use daw_gui::app::{AppData, AppEvent, EditSurface};
use daw_gui::dispatcher::{BackgroundDispatcher, JobDispatcher, NoopJobDispatcher, RecordingDispatcher};
use daw_gui::event_launcher::{LauncherCellKey, LauncherEvent, LauncherPane, LauncherRow};
use daw_gui::event_video_view::VideoViewEvent;
use daw_gui::state::{RenameSurface, RenameTarget};
use daw_gui::widgets::arrangement::ArrangementRowKey;
use daw_gui::widgets::select_modifier::SelectModifier;
use daw_ui_core::{FrameInput, PointerFrame, UiHost};
use daw_ui_platform::{ElementState, KeyEvent, PhysicalKey, PhysicalSize};
use daw_ui_renderer::Scene;

const SCREEN: PhysicalSize = PhysicalSize { width: 1600, height: 1000 };
const ARRANGED: [&str; 12] = [
    "エディタで開く", "名前を変更", "色...", "独立化", "逆再生", "Auto-Fade", "Auto-Crossfade", "Bounce In Place",
    "Bounce (with FX)", "コードを抽出…", "鳴る音で確定", "削除",
];
const LANE: [&str; 6] = ["エディタで開く", "名前を変更", "色...", "レーン色に戻す", "独立化", "削除"];
const CELL: [&str; 9] = [
    "エディタで開く", "名前を変更", "色...", "独立化", "逆再生", "Auto-Fade", "Bounce In Place", "Bounce (with FX)", "削除",
];

struct Rig {
    app: AppData,
    host: UiHost<AppData>,
    track: u32,
}

impl Rig {
    /// アレンジに "arr-a" / "arr-b"、列 0 / 1 に "cell-a" / "cell-b" (どれもオーディオ)。
    fn new() -> Self {
        let (audio_tx, _a) = mpsc::unbounded_channel();
        let (plugin_tx, _p) = mpsc::unbounded_channel();
        let events: Arc<dyn BackgroundDispatcher> = RecordingDispatcher::new();
        let jobs: Arc<dyn JobDispatcher> = Arc::new(NoopJobDispatcher);
        let mut app = AppData::new(audio_tx, plugin_tx, None, None, events, jobs, None, None, 48_000);
        app.cur.view.look.launcher_layout = LauncherLayout::Both;
        let track = app.cur.song_doc.song().tracks[0].id;
        for scene_index in 0..2 {
            app.handle_event(AppEvent::Launcher(LauncherEvent::CreateCell { row: LauncherRow::Track(track), scene_index }));
        }
        app.edit_song(|song| {
            let mut ids = Vec::new();
            for name in ["arr-a", "arr-b", "cell-a", "cell-b"] {
                let event = AudioEvent { event_length_beats: 8.0, ..AudioEvent::default() };
                let content = ClipContent::Audio(AudioContent { events: vec![event], ..AudioContent::default() });
                ids.push(song.alloc_content(content, name.to_string()));
            }
            let t = &mut song.tracks[0];
            t.clips = (0..2)
                .map(|i| Clip {
                    id: 100 + i,
                    start_beat: f64::from(i) * 8.0,
                    length_beats: 8.0,
                    content_id: ids[i as usize],
                    ..Clip::default()
                })
                .collect();
            for (cell, id) in t.session_clips.iter_mut().zip(&ids[2..]) {
                cell.clip.content_id = *id;
                cell.clip.length_beats = 8.0;
            }
        });
        let mut rig = Self { app, host: UiHost::no_redraw(), track };
        *rig.host.shortcut_map_mut() = daw_gui::view::shortcuts::daw_shortcut_map();
        rig.idle();
        rig
    }

    /// 音量のレーンを開き、アレンジに "auto-arr"、列 0 に "auto-cell" を置く。戻り値はその住所。
    fn add_lane(&mut self) -> [AutomationClipKey; 2] {
        let track = self.track;
        self.app.edit_song(|song| {
            let scene_id = song.scenes[0].id;
            let clips = [(1, "auto-arr"), (2, "auto-cell")].map(|(id, name)| {
                let content = ClipContent::Automation(AutomationContent::default());
                let content_id = song.alloc_content(content, name.to_string());
                AutomationClip { id, length_beats: 8.0, content_id, ..AutomationClip::default() }
            });
            let [arranged, clip] = clips;
            song.tracks[0].automation_lanes = vec![AutomationLane {
                id: 1,
                height_px: 80,
                clips: vec![arranged],
                session_clips: vec![SessionAutomationClip { scene_id, clip, launch: LaunchSettings::default() }],
                next_clip_id: 3,
                ..AutomationLane::new(AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume), 1.0)
            }];
        });
        self.app.cur.view.look.expanded_automation_tracks.insert(track);
        // Mixer が開いているとレーンの行が隠れる。
        self.app.cur.view.look.panels.mixer_open = false;
        self.idle();
        [1, 2].map(|clip| AutomationClipKey { track, lane: 1, clip })
    }

    fn keys(&mut self, keyboard: Vec<KeyEvent>) -> Scene {
        let mut scene = Scene::new();
        let input = FrameInput { keyboard, ..FrameInput::default() };
        self.host.frame(&mut self.app, &mut scene, SCREEN, input, |app, ui| {
            daw_gui::view::root::build_root(app, ui, SCREEN);
        });
        scene
    }

    fn press_key(&mut self, physical_key: PhysicalKey) {
        self.keys(vec![KeyEvent { state: ElementState::Pressed, text: None, physical_key, repeat: false }]);
        self.idle();
    }

    /// 出ている入力欄に `text` を打って Enter で確定する。
    fn type_name(&mut self, text: &str) {
        let key = |c: char| KeyEvent {
            state: ElementState::Pressed,
            text: Some(c.to_string()),
            physical_key: PhysicalKey::Other(0),
            repeat: false,
        };
        self.keys(text.chars().map(key).collect());
        self.press_key(PhysicalKey::Enter);
    }

    fn frame(&mut self, pointer: PointerFrame) -> Scene {
        let mut scene = Scene::new();
        self.host.frame(&mut self.app, &mut scene, SCREEN, FrameInput { pointer, ..FrameInput::default() }, |app, ui| {
            daw_gui::view::root::build_root(app, ui, SCREEN);
        });
        scene
    }

    fn idle(&mut self) -> Scene {
        self.frame(PointerFrame { pos: Some((2.0, 2.0)), ..PointerFrame::default() });
        self.frame(PointerFrame { pos: Some((2.0, 2.0)), ..PointerFrame::default() })
    }

    /// 名前 `name` の描かれている所を右クリックし、出たメニューの項目を上から返す。
    fn open(&mut self, name: &str) -> Vec<(String, (f32, f32))> {
        let scene = self.idle();
        // 左のインスペクタにも同じ名前が出るので、一番右のもの。
        let named = scene.iter_glyphs().filter(|g| g.text.contains(name));
        let g = named.max_by(|a, b| a.left.total_cmp(&b.left)).unwrap_or_else(|| panic!("{name} が見えない"));
        self.open_at((g.left + 4.0, g.top + 4.0))
    }

    /// `at` を右クリックし、出たメニューの項目を上から返す。
    fn open_at(&mut self, at: (f32, f32)) -> Vec<(String, (f32, f32))> {
        let pos = Some(at);
        self.frame(PointerFrame { pos, secondary_just_pressed: true, secondary_pressed: true, ..PointerFrame::default() });
        self.frame(PointerFrame { pos, secondary_just_released: true, ..PointerFrame::default() });
        let scene = self.idle();
        scene.iter_popup_glyphs().map(|g| (g.text.to_string(), (g.left + 4.0, g.top + 4.0))).collect()
    }

    fn choose(&mut self, name: &str, item: &str) {
        let items = self.open(name);
        self.choose_from(&items, item);
    }

    fn choose_from(&mut self, items: &[(String, (f32, f32))], item: &str) {
        let pos = Some(items.iter().find(|i| i.0 == item).unwrap_or_else(|| panic!("{item} が無い: {items:?}")).1);
        self.frame(PointerFrame { pos, ..PointerFrame::default() });
        self.frame(PointerFrame { pos, primary_just_pressed: true, primary_pressed: true, ..PointerFrame::default() });
        self.frame(PointerFrame { pos, primary_just_released: true, ..PointerFrame::default() });
        self.idle();
    }

    fn arranged(&self) -> Vec<u32> {
        self.app.cur.song_doc.song().tracks[0].clips.iter().map(|c| c.id).collect()
    }

    fn cells(&self) -> Vec<u32> {
        self.app.cur.song_doc.song().tracks[0].session_clips.iter().map(|c| c.clip.id).collect()
    }

    fn event_of(&self, clip_id: u32) -> AudioEvent {
        let key = ClipKey { track_id: self.track, clip_id };
        match self.app.cur.song_doc.song().content_by_key(key) {
            Some(ClipContent::Audio(a)) => a.events[0].clone(),
            other => panic!("audio ではない: {other:?}"),
        }
    }
}

#[test]
fn 共通の項目は両方に出てアレンジ専用の項目はセルに出ない() {
    let mut rig = Rig::new();
    let names = |v: Vec<(String, (f32, f32))>| v.into_iter().map(|i| i.0).collect::<Vec<_>>();
    assert_eq!(names(rig.open("cell-a")), CELL);
    let mut rig = Rig::new();
    assert_eq!(names(rig.open("arr-a")), ARRANGED);
    for clip in ["auto-arr", "auto-cell"] {
        let mut rig = Rig::new();
        rig.add_lane();
        assert_eq!(names(rig.open(clip)), LANE, "オートメーションはどちらの面でも同じ");
    }
}

/// アレンジのオートメーションクリップの項目が効く。削除は、選択に入っていれば選択全部、外ならそれだけ。
#[test]
fn アレンジのオートメーションクリップのメニューが効く() {
    let mut rig = Rig::new();
    let [first, _] = rig.add_lane();
    let second = AutomationClipKey { clip: 3, ..first };
    rig.app.edit_song(|song| {
        let content_id = song.alloc_content(ClipContent::Automation(AutomationContent::default()), "auto-two".into());
        let lane = &mut song.tracks[0].automation_lanes[0];
        lane.clips[0].color = Some([1.0, 0.0, 0.0]);
        lane.clips.push(AutomationClip { id: 3, start_beat: 8.0, length_beats: 4.0, content_id, ..AutomationClip::default() });
        lane.next_clip_id = 4;
    });
    let lane_clips = |rig: &Rig| rig.app.cur.song_doc.song().tracks[0].automation_lanes[0].clips.clone();

    rig.choose("auto-arr", "レーン色に戻す");
    assert_eq!(lane_clips(&rig)[0].color, None);
    rig.choose("auto-two", "エディタで開く");
    assert_eq!(rig.app.automation_editor_target(), Some(second));
    assert_eq!(rig.app.cur.selection.selected_automation_clips, [second], "開いたクリップを選ぶ");

    rig.choose("auto-arr", "削除");
    assert_eq!(lane_clips(&rig).iter().map(|c| c.id).collect::<Vec<_>>(), [3], "選択の外ならそれだけ");
    rig.app.handle_event(AppEvent::Undo);
    assert_eq!(lane_clips(&rig).len(), 2);
    rig.app.handle_event(AppEvent::SelectAutomationClips(vec![first, second]));
    rig.choose("auto-arr", "削除");
    assert!(lane_clips(&rig).is_empty(), "選択に入っていれば全部");
    rig.app.handle_event(AppEvent::Undo);
    let lanes = vec![LaneRef::Automation(first.lane_key())];
    rig.app.handle_event(AppEvent::SetTimeSelection { start_beat: 0.0, end_beat: 12.0, lanes });
    rig.choose("auto-arr", "削除");
    assert!(lane_clips(&rig).is_empty(), "範囲を引いて選んだものも全部");
}

/// 空セルの「Text クリップ」は、帯でも Mixer の格子でも押した位置にセルを作り、選んで、押した面を焦点の面にする。
#[test]
fn 空セルのメニューからテキストのセルを作る() {
    for pane in [LauncherPane::Band, LauncherPane::Mixer] {
        let mut rig = Rig::new();
        // Mixer を開くとアレンジの行が隠れるので、見る面だけ出す。
        rig.app.cur.view.look.panels.mixer_open = pane == LauncherPane::Mixer;
        rig.app.cur.view.look.mixer_launcher_open = pane == LauncherPane::Mixer;
        rig.app.cur.launcher.focus_pane = pane.other();
        // 2 つのセルの名前の並び (帯は横、格子は縦) を延ばした先が、3 列目の空セル。
        let scene = rig.idle();
        let at = |name| scene.iter_glyphs().filter(move |g| g.text.contains(name)).map(|g| (g.left, g.top)).collect::<Vec<_>>();
        let mut pairs = at("cell-a").into_iter().flat_map(|a| at("cell-b").into_iter().map(move |b| (a, b)));
        let (a, b) = pairs
            .find(|(a, b)| if pane == LauncherPane::Band { a.1 == b.1 } else { a.0 == b.0 })
            .unwrap_or_else(|| panic!("{pane:?} にセルが見えない"));
        let items = rig.open_at((2.0 * b.0 - a.0 + 4.0, 2.0 * b.1 - a.1 + 4.0));
        rig.choose_from(&items, "Text クリップ");

        let song = rig.app.cur.song_doc.song();
        let cell = song.tracks[0].session_clip(song.scenes[2].id).expect("3 列目にできる");
        assert_eq!(song.clip_contents[&cell.clip.content_id].text().map(|t| t.text.as_str()), Some("Title"));
        let key = LauncherCellKey::Track(ClipKey { track_id: rig.track, clip_id: cell.clip.id });
        assert_eq!(rig.app.cur.selection.selected_launcher_cells, vec![key]);
        assert_eq!(rig.app.cur.launcher.focus_pane, pane);
    }
}

/// 別のクリップを選んでいても、選択の外を右クリックしたらそのクリップにだけ効く。
#[test]
fn 選択の外のクリップにはそれだけに効く() {
    let mut rig = Rig::new();
    rig.app.handle_event(AppEvent::SelectClip { target: ClipKey { track_id: rig.track, clip_id: 101 }, additive: false });
    let cells = rig.cells();
    rig.choose("cell-a", "Auto-Fade");
    assert!(rig.event_of(cells[0]).fade_in_beats > 0.0, "右クリックしたセルに掛かる");
    assert_eq!(rig.event_of(cells[1]).fade_in_beats, 0.0);
    assert_eq!(rig.event_of(101).fade_in_beats, 0.0, "前に選んでいたアレンジのクリップには掛からない");

    rig.choose("cell-b", "逆再生");
    assert!(rig.event_of(cells[1]).reversed && !rig.event_of(cells[0]).reversed);

    rig.choose("cell-b", "削除");
    assert_eq!(rig.cells(), vec![cells[0]]);
    rig.choose("arr-a", "削除");
    assert_eq!((rig.arranged(), rig.cells()), (vec![101], vec![cells[0]]), "アレンジの削除はセルに触らない");
}

/// ピアノロールの空白をクリックしてクリップの範囲が無くても、右クリックしたクリップは消える。
#[test]
fn ノートの選択を外した後もクリップの削除は効く() {
    let mut rig = Rig::new();
    let key = ClipKey { track_id: rig.track, clip_id: 100 };
    rig.app.edit_song(|song| {
        let content_id = song.tracks[0].clips[0].content_id;
        song.clip_contents.insert(content_id, ClipContent::default());
    });
    rig.app.handle_event(AppEvent::SelectClip { target: key, additive: false });
    rig.app.handle_event(AppEvent::SetNoteSelection(Vec::new()));
    assert_eq!(rig.app.shown_pianoroll_clips(), vec![key]);
    rig.choose("arr-a", "削除");
    assert_eq!(rig.arranged(), vec![101]);
}

#[test]
fn 選択に入っているセルの削除は選択全部を消す() {
    let mut rig = Rig::new();
    let cells: Vec<_> =
        rig.cells().into_iter().map(|clip_id| LauncherCellKey::Track(ClipKey { track_id: rig.track, clip_id })).collect();
    rig.app.cur.selection.selected_launcher_cells = cells;
    rig.choose("cell-a", "削除");
    assert_eq!((rig.cells(), rig.arranged()), (vec![], vec![100, 101]));
}

/// 入力欄が実際に描かれ、打つ前に勝手に確定しない。
#[test]
fn セルの名前を変更すると帯に入力欄が出る() {
    let mut rig = Rig::new();
    let target = RenameTarget::Clip(ClipKey { track_id: rig.track, clip_id: rig.cells()[0] });
    rig.choose("cell-a", "名前を変更");
    assert_eq!(rig.app.cur.peph.renaming(target, RenameSurface::Header), Some("cell-a"));
    rig.app.handle_event(AppEvent::RenameTextChanged { target, text: "typed".into() });
    rig.app.handle_event(AppEvent::CommitRename(target));
    let scene = rig.idle();
    assert!(scene.iter_glyphs().any(|g| g.text.contains("typed")), "確定した名前がセルに出る");
}

/// F2 の改名は、セルが見えている面にだけ始まる (見えない入力欄は Delete / コピーを止める)。
#[test]
fn f2_はセルが見えているときだけセルの改名を始める() {
    for (layout, expected) in [(LauncherLayout::Both, true), (LauncherLayout::ArrangerOnly, false)] {
        let mut rig = Rig::new();
        let key = ClipKey { track_id: rig.track, clip_id: rig.cells()[0] };
        rig.app.cur.selection.selected_launcher_cells = vec![LauncherCellKey::Track(key)];
        rig.app.cur.view.look.mixer_launcher_open = false;
        rig.app.cur.view.look.launcher_layout = layout;
        rig.press_key(PhysicalKey::F(2));
        let renaming = rig.app.cur.peph.renaming(RenameTarget::Clip(key), RenameSurface::Header).is_some();
        assert_eq!(renaming, expected, "{layout:?}");
    }
}

/// オートメーションクリップも、アレンジのレーンと帯のセルの両方で、右クリックと F2 から改名できる。
#[test]
fn オートメーションクリップの名前を変更できる() {
    for (at, old) in ["auto-arr", "auto-cell"].into_iter().enumerate() {
        let mut rig = Rig::new();
        let key = rig.add_lane()[at];
        let target = RenameTarget::AutomationClip(key);
        let editing = |rig: &Rig| rig.app.cur.peph.renaming(target, RenameSurface::Header).map(str::to_string);
        let shown = |rig: &mut Rig, name: &str| rig.idle().iter_glyphs().any(|g| g.text.contains(name));

        rig.choose(old, "名前を変更");
        assert_eq!(editing(&rig).as_deref(), Some(old), "いまの名前から打ち始める");
        rig.type_name("Swell");
        assert_eq!(editing(&rig), None, "Enter で閉じる");
        assert!(shown(&mut rig, "Swell") && !shown(&mut rig, old), "{old} の名前が変わって見える");

        if at == 0 {
            rig.app.handle_event(AppEvent::SelectAutomationClips(vec![key]));
        } else {
            rig.app.cur.selection.selected_launcher_cells = vec![LauncherCellKey::Lane(key)];
        }
        rig.press_key(PhysicalKey::F(2));
        assert_eq!(editing(&rig).as_deref(), Some("Swell"), "F2 で始まる");
        rig.type_name("Dip");
        assert!(shown(&mut rig, "Dip"));

        // レーンを畳むと入力欄を出す場所が無いので、F2 はクリップの改名を始めない (見えない改名は Delete を止める)。
        rig.app.cur.view.look.expanded_automation_tracks.clear();
        rig.press_key(PhysicalKey::F(2));
        assert_eq!(editing(&rig), None, "{old}");
    }
}

/// Mixer の格子のレーンの細い列でも、押した面に入力欄が出て、打った名前が見える。
#[test]
fn mixer_の格子のオートメーションのセルを改名できる() {
    let mut rig = Rig::new();
    let [_, key] = rig.add_lane();
    rig.app.cur.view.look.panels.mixer_open = true;
    rig.app.cur.view.look.mixer_launcher_open = true;
    rig.app.cur.view.look.launcher_layout = LauncherLayout::ArrangerOnly;
    rig.app.cur.launcher.focus_pane = LauncherPane::Mixer;
    rig.app.cur.selection.selected_launcher_cells = vec![LauncherCellKey::Lane(key)];
    rig.press_key(PhysicalKey::F(2));
    let target = RenameTarget::AutomationClip(key);
    assert_eq!(rig.app.cur.peph.renaming(target, RenameSurface::Mixer), Some("auto-cell"));
    rig.type_name("Up");
    assert!(rig.idle().iter_glyphs().any(|g| g.text.contains("Up")));
}

/// マスター行のレーンのクリップも、確定した名前がすぐ描かれる (描画のキャッシュに古い名前が残らない)。
#[test]
fn マスター行のオートメーションクリップの新しい名前が描かれる() {
    let mut rig = Rig::new();
    rig.app.edit_song(|song| {
        let content_id = song.alloc_content(ClipContent::Automation(AutomationContent::default()), "tempo-old".into());
        song.song_lanes = vec![AutomationLane {
            id: 1,
            height_px: 80,
            clips: vec![AutomationClip { id: 1, length_beats: 8.0, content_id, ..AutomationClip::default() }],
            next_clip_id: 2,
            ..AutomationLane::new(AutomationTarget::SongTempo, 120.0)
        }];
    });
    rig.app.cur.view.look.master_row_automation_expanded = true;
    rig.app.cur.view.look.panels.mixer_open = false;
    rig.choose("tempo-old", "名前を変更");
    let target = RenameTarget::AutomationClip(AutomationClipKey { track: MASTER_TRACK_ID, lane: 1, clip: 1 });
    assert!(rig.app.cur.peph.renaming(target, RenameSurface::Header).is_some());
    rig.type_name("tempo-new");
    let scene = rig.idle();
    let shown = |name: &str| scene.iter_glyphs().any(|g| g.text.contains(name));
    assert!(shown("tempo-new") && !shown("tempo-old"));
}

/// F2 は最後に選んだものを改名する。クリップを選んだ後で別のトラックを押したなら、そのトラック。
#[test]
fn f2_は最後に選んだものを改名する() {
    let mut rig = Rig::new();
    let [auto, _] = rig.add_lane();
    rig.app.handle_event(AppEvent::AddInstrumentTrack);
    let other = rig.app.cur.song_doc.song().tracks.iter().map(|t| t.id).find(|id| *id != rig.track).unwrap();
    let clip = ClipKey { track_id: rig.track, clip_id: 100 };
    let rig_cell = rig.app.cur.song_doc.song().track_by_id(rig.track).unwrap().session_clips[0].clip.id;
    let scene = rig.app.cur.song_doc.song().scenes[0].id;
    let mut f2 = |select: &dyn Fn(&mut AppData)| {
        select(&mut rig.app);
        rig.press_key(PhysicalKey::F(2));
        let target = rig.app.cur.peph.inline_rename.as_ref().map(|r| r.target);
        rig.app.cur.cancel_inline_renames();
        rig.idle();
        target
    };
    let pick_auto = |app: &mut AppData| app.handle_event(AppEvent::SelectAutomationClips(vec![auto]));
    let pick_clip = |app: &mut AppData| app.handle_event(AppEvent::SelectClip { target: clip, additive: false });
    assert_eq!(f2(&pick_clip), Some(RenameTarget::Clip(clip)));
    assert_eq!(f2(&pick_auto), Some(RenameTarget::AutomationClip(auto)));
    let pick_track = |app: &mut AppData| {
        pick_auto(app);
        app.apply_select_tracks(other, SelectModifier::Single, &[other]);
        // 続けてそのトラックのインスペクタを触っても変わらない。
        app.cur.selection.last_edit_select = Some(EditSurface::Devices);
    };
    assert_eq!(f2(&pick_track), Some(RenameTarget::Track(other)));
    // ふつうのクリップとセルも同じ。そのクリップの居るトラックを押したときも、トラック。
    let track = clip.track_id;
    let cell = LauncherCellKey::Track(ClipKey { track_id: track, clip_id: rig_cell });
    let pick_cell = |app: &mut AppData| app.select_launcher_cell(cell, SelectModifier::Single, LauncherPane::Band);
    for pick in [&pick_clip as &dyn Fn(&mut AppData), &pick_cell] {
        for pressed in [track, other] {
            let then_track = |app: &mut AppData| {
                pick(app);
                app.apply_select_tracks(pressed, SelectModifier::Single, &[track, other]);
            };
            assert_eq!(f2(&then_track), Some(RenameTarget::Track(pressed)));
        }
        assert!(matches!(f2(pick), Some(RenameTarget::Clip(_))), "選び直せばクリップ");
    }
    // シーンを選べばシーン、その後でヘッダ以外の場所 (歌詞シートなど) のトラックを押せばトラック。
    let pick_scene = |app: &mut AppData| app.select_scene(scene, SelectModifier::Single);
    let press_track = |app: &mut AppData| {
        pick_scene(app);
        app.handle_event(AppEvent::VideoView(VideoViewEvent::SelectTrack(other)));
    };
    assert_eq!(f2(&press_track), Some(RenameTarget::Track(other)));
    assert_eq!(f2(&pick_scene), Some(RenameTarget::Scene(scene)), "選び直せばシーン");
    // 「ランチャーのみ」ではクリップの場所が無いので、見えない改名を始めない。
    let launcher_only = |app: &mut AppData| {
        pick_auto(app);
        app.cur.view.look.launcher_layout = LauncherLayout::LauncherOnly;
    };
    assert_eq!(f2(&launcher_only), Some(RenameTarget::Track(auto.track)));
}

/// 改名中のオートメーションクリップを消すと、改名も終わる。
#[test]
fn 改名中のオートメーションクリップを消すと改名も終わる() {
    let mut rig = Rig::new();
    let [key, _] = rig.add_lane();
    let target = RenameTarget::AutomationClip(key);
    rig.app.handle_event(AppEvent::BeginRename { target, surface: RenameSurface::Header });
    assert!(rig.app.cur.inline_rename_active());
    rig.app.handle_event(AppEvent::DeleteAutomationClips { keys: vec![key] });
    assert!(!rig.app.cur.inline_rename_active());
}

/// 画面の外のものに F2 を押すと、見える所まで動いて入力欄が出る。見えていれば画面は動かない。
#[test]
fn 画面の外のものを改名すると見える所まで動く() {
    let setup = || {
        let mut rig = Rig::new();
        let [arranged, cell] = rig.add_lane();
        (rig, arranged, cell)
    };
    let typed = |rig: &mut Rig, name: &str| {
        rig.press_key(PhysicalKey::F(2));
        rig.idle();
        assert!(rig.app.cur.peph.inline_rename.is_some(), "{name}: 改名が始まる");
        rig.type_name(name);
        assert!(rig.idle().iter_glyphs().any(|g| g.text.contains(name)), "{name} が打てて、見えている");
    };

    // 横: アレンジのクリップを左の外へ。再生中でも、追従に戻されない。
    for lane in [false, true] {
        let (mut rig, arranged, _) = setup();
        if lane {
            rig.app.handle_event(AppEvent::SelectAutomationClips(vec![arranged]));
        } else {
            let target = ClipKey { track_id: rig.track, clip_id: 100 };
            rig.app.handle_event(AppEvent::SelectClip { target, additive: false });
        }
        rig.app.cur.view.look.arrange_scroll_beat = 200.0;
        rig.app.cur.transport.is_playing = true;
        rig.app.cur.view.look.arrange_follow = FollowMode::Scroll;
        typed(&mut rig, "Side");
        assert_eq!(rig.app.cur.view.look.arrange_follow, FollowMode::Off);
    }
    // 縦: レーンの行を上の外へ。
    let (mut rig, arranged, _) = setup();
    rig.app.handle_event(AppEvent::SelectAutomationClips(vec![arranged]));
    rig.app.cur.view.look.arrange_track_top = 2000.0;
    typed(&mut rig, "Down");
    // 帯のセルを横と縦の外へ。
    let (mut rig, _, cell) = setup();
    rig.app.cur.selection.selected_launcher_cells = vec![LauncherCellKey::Lane(cell)];
    rig.app.cur.view.look.launcher_scroll_scene = 20.0;
    rig.app.cur.view.look.arrange_track_top = 2000.0;
    typed(&mut rig, "Cell");
    // 格子のセルを縦の外へ。
    let (mut rig, _, cell) = setup();
    rig.app.edit_song(|song| {
        song.ensure_scene_at(30);
    });
    rig.app.cur.view.look.panels.mixer_open = true;
    rig.app.cur.view.look.mixer_launcher_open = true;
    rig.app.cur.launcher.focus_pane = LauncherPane::Mixer;
    rig.app.cur.selection.selected_launcher_cells = vec![LauncherCellKey::Lane(cell)];
    rig.app.cur.view.look.mixer_launcher_scroll = 20;
    typed(&mut rig, "Grid");

    // トラックの名前は行の上端に出るので、高い行の下側だけが見えていても送る。
    let (mut rig, ..) = setup();
    rig.app.cur.view.look.track_row_overrides.insert(rig.track, 300);
    rig.idle();
    let row = ArrangementRowKey::Track(rig.track);
    let top = rig.app.cur.peph.last_arrange_rows.iter().find(|r| r.key == row).unwrap().content_top;
    rig.app.cur.view.look.arrange_track_top = top + 200.0;
    rig.app.handle_event(AppEvent::BeginRename { target: RenameTarget::Track(rig.track), surface: RenameSurface::Header });
    rig.idle();
    rig.idle();
    assert_eq!(rig.app.cur.view.look.arrange_track_top, top);

    // 頭だけ外に出た長いクリップは、見えている所に入力欄が出るので動かさない。
    let (mut rig, arranged, _) = setup();
    rig.app.handle_event(AppEvent::SelectAutomationClips(vec![arranged]));
    rig.app.cur.view.look.arrange_scroll_beat = 2.0;
    typed(&mut rig, "Stay");
    assert_eq!(rig.app.cur.view.look.arrange_scroll_beat, 2.0);
}
