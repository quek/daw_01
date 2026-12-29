//! クリップの右クリックメニュー (アレンジのクリップとランチャーのセルで共通) を、ルート view を毎フレーム組んで押す。

use std::sync::Arc;

use common::model::{AudioContent, AudioEvent, Clip, ClipContent, ClipKey, LauncherLayout};
use tokio::sync::mpsc;

use daw_gui::app::{AppData, AppEvent};
use daw_gui::dispatcher::{BackgroundDispatcher, JobDispatcher, NoopJobDispatcher, RecordingDispatcher};
use daw_gui::event_launcher::{LauncherCellKey, LauncherEvent, LauncherPane, LauncherRow};
use daw_gui::state::{RenameSurface, RenameTarget};
use daw_ui_core::{FrameInput, PointerFrame, UiHost};
use daw_ui_platform::{ElementState, KeyEvent, PhysicalKey, PhysicalSize};
use daw_ui_renderer::Scene;

const SCREEN: PhysicalSize = PhysicalSize { width: 1600, height: 1000 };
const ARRANGED: [&str; 12] = [
    "エディタで開く", "名前を変更", "色...", "独立化", "Reverse", "Auto-Fade", "Auto-Crossfade", "Bounce In Place",
    "Bounce (with FX)", "コードを抽出…", "鳴る音で確定", "削除",
];
const CELL: [&str; 9] = [
    "エディタで開く", "名前を変更", "色...", "独立化", "Reverse", "Auto-Fade", "Bounce In Place", "Bounce (with FX)", "削除",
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

    rig.choose("cell-b", "Reverse");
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
        let f2 = KeyEvent { state: ElementState::Pressed, text: None, physical_key: PhysicalKey::F(2), repeat: false };
        let mut scene = Scene::new();
        let input = FrameInput { keyboard: vec![f2], ..FrameInput::default() };
        rig.host.frame(&mut rig.app, &mut scene, SCREEN, input, |app, ui| {
            daw_gui::view::root::build_root(app, ui, SCREEN);
        });
        rig.idle();
        let renaming = rig.app.cur.peph.renaming(RenameTarget::Clip(key), RenameSurface::Header).is_some();
        assert_eq!(renaming, expected, "{layout:?}");
    }
}
