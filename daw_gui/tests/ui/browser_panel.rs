//! ブラウザ (`view::browser`) を合成ポインタとキーで動かす検査と、目視用の PNG (`target/browser_shots/*.png`)。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::model::{ChainRef, ClipContent, NativeKind};
use common::plugin_db::{BUILTIN_ID_FM4, PluginDatabase, builtin_descriptors};
use common::protocol::{AudioCommand, AudioEvent, PluginCommand};
use tokio::sync::mpsc::{self, UnboundedReceiver};

use daw_gui::app::{AppData, AppEvent};
use daw_gui::dispatcher::{NoopJobDispatcher, RecordingDispatcher};
use daw_gui::event_browser::BrowserEvent as Ev;
use daw_gui::state::browser::{ItemId, Label, PreviewState, RowId};
use daw_gui::widgets::select_modifier::SelectModifier;
use daw_gui::view::{browser, root};
use daw_ui_core::{FrameInput, PointerFrame, UiHost};
use daw_ui_platform::{ElementState, KeyEvent, Modifiers, PhysicalKey, PhysicalSize};
use daw_ui_renderer::{Rect, Scene};

use crate::gpu;

const W: u32 = 1500;
const H: u32 = 900;
const SCREEN: PhysicalSize = PhysicalSize { width: W, height: H };
/// 一覧の行の高さ (`view::browser::list`)。
const ROW_H: f32 = 22.0;
const CTRL: Modifiers = Modifiers { ctrl: true, shift: false, alt: false, logo: false };

struct Harness {
    app: AppData,
    host: UiHost<AppData>,
    sent: Arc<RecordingDispatcher>,
    audio: UnboundedReceiver<AudioCommand>,
    _plugin: UnboundedReceiver<PluginCommand>,
    data: tempfile::TempDir,
}

fn hover(at: (f32, f32)) -> PointerFrame {
    PointerFrame { pos: Some(at), ..PointerFrame::default() }
}

impl Harness {
    /// 素材のフォルダ 1 つを場所に足して、ブラウザを開いてある。
    fn new() -> Self {
        let (audio_tx, audio) = mpsc::unbounded_channel();
        let (plugin_tx, plugin) = mpsc::unbounded_channel();
        let db = Arc::new(PluginDatabase::new(builtin_descriptors(), None, 0));
        let sent = RecordingDispatcher::new();
        let data = tempfile::tempdir().expect("tempdir");
        let dirs = common::app_dirs::AppDirs::under(data.path().join("app"));
        let app = AppData::new(audio_tx, plugin_tx, None, Some(db), sent.clone(), Arc::new(NoopJobDispatcher), None, Some(dirs), 48_000);
        let mut h = Self { app, host: UiHost::no_redraw(), sent, audio, _plugin: plugin, data };
        daw_gui::view::shortcuts::install(&mut h.host);
        h.theme("dark");
        h.write_samples();
        h.ev(Ev::Toggle);
        h.ev(Ev::AddPlaces(vec![h.samples()]));
        h.pump(|h| !h.app.ui_ephemeral.browser.is_scanning() && h.app.ui_ephemeral.browser.places.values().all(|p| p.unheard == 0));
        h.ev(Ev::Show(Label::Place(h.samples())));
        h.settle();
        h
    }

    fn samples(&self) -> PathBuf {
        self.data.path().join("素材")
    }

    fn write_samples(&self) {
        let drums = self.samples().join("Drums");
        std::fs::create_dir_all(&drums).unwrap();
        for (name, hz) in [("Kick 2.wav", 60.0f32), ("Kick 10.wav", 50.0), ("Snare.wav", 220.0)] {
            let spec = hound::WavSpec { channels: 2, sample_rate: 48_000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
            let mut out = hound::WavWriter::create(drums.join(name), spec).unwrap();
            for i in 0..24_000 {
                let t = i as f32 / 48_000.0;
                let v = (t * hz * std::f32::consts::TAU).sin() * (-t * 8.0).exp();
                out.write_sample((v * 30_000.0) as i16).unwrap();
                out.write_sample((v * 20_000.0) as i16).unwrap();
            }
            out.finalize().unwrap();
        }
    }

    fn theme(&mut self, id: &str) {
        self.app.handle_event(AppEvent::SetTheme(id.to_string()));
        if self.host.set_palette(self.app.theme.core.clone()) {
            self.host.invalidate_scene_cache();
        }
    }

    fn ev(&mut self, ev: Ev) {
        self.app.handle_event(AppEvent::Browser(ev));
    }

    /// 別スレッドの答えを渡しながら、`done` になるまで待つ。
    fn pump(&mut self, done: impl Fn(&Self) -> bool) {
        let limit = Instant::now() + Duration::from_secs(10);
        while !done(self) {
            assert!(Instant::now() < limit, "別スレッドの答えが来ない");
            std::thread::sleep(Duration::from_millis(5));
            for ev in self.sent.drain() {
                if matches!(ev, AppEvent::Browser(_)) {
                    self.app.handle_event(ev);
                }
            }
        }
    }

    fn input(&mut self, input: FrameInput) -> Scene {
        let mut scene = Scene::new();
        self.host.frame(&mut self.app, &mut scene, SCREEN, input, |app, ui| root::build_root(app, ui, SCREEN));
        scene
    }

    fn frame(&mut self, pointer: PointerFrame) -> Scene {
        self.input(FrameInput { pointer, ..FrameInput::default() })
    }

    fn settle(&mut self) -> Scene {
        let _ = self.frame(PointerFrame::default());
        self.frame(PointerFrame::default())
    }

    fn press(&mut self, at: (f32, f32)) {
        let _ = self.frame(hover(at));
        let _ = self.frame(PointerFrame { primary_just_pressed: true, primary_pressed: true, ..hover(at) });
    }

    fn release(&mut self, at: (f32, f32), modifiers: Modifiers) {
        let _ = self.frame(PointerFrame { primary_just_released: true, modifiers, ..hover(at) });
        let _ = self.settle();
    }

    fn click(&mut self, at: (f32, f32)) {
        self.press(at);
        self.release(at, Modifiers::default());
    }

    fn drag(&mut self, from: (f32, f32), to: (f32, f32)) {
        self.press(from);
        for k in 1..=4 {
            let t = k as f32 / 4.0;
            let at = (from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t);
            let _ = self.frame(PointerFrame { primary_pressed: true, ..hover(at) });
        }
        self.release(to, Modifiers::default());
    }

    fn key(&mut self, physical_key: PhysicalKey, modifiers: Modifiers, text: Option<&str>) {
        let key = KeyEvent { physical_key, state: ElementState::Pressed, repeat: false, text: text.map(Into::into) };
        let pointer = PointerFrame { modifiers, ..PointerFrame::default() };
        let _ = self.input(FrameInput { pointer, keyboard: vec![key], ..FrameInput::default() });
        let _ = self.settle();
    }

    fn layout(&self) -> browser::Layout {
        let w = browser::panel_width(&self.app);
        let y = root::MENU_H + root::TRANSPORT_H;
        browser::layout(&self.app, Rect { x: 0.0, y, w, h: H as f32 - y - root::STATUS_H })
    }

    /// 名前が `name` の行の中 (一覧は送っていない)。
    fn row(&self, name: &str) -> (f32, f32) {
        let rows = &self.app.ui_ephemeral.browser.rows;
        let i = rows.iter().position(|r| r.name == name).unwrap_or_else(|| panic!("{name} の行が無い: {rows:?}"));
        let list = self.layout().list;
        (list.x + 60.0, list.y + (i as f32 + 0.5) * ROW_H)
    }

    fn select_first_track(&mut self) {
        let id = self.app.cur.song_doc.song().tracks[0].id;
        self.app.apply_select_tracks(id, SelectModifier::Single, &[id]);
    }

    fn selected(&self) -> Vec<&str> {
        let b = &self.app.ui_ephemeral.browser;
        b.rows.iter().filter(|r| b.selected.contains(&r.id)).map(|r| r.name.as_str()).collect()
    }

    /// 全トラックの音声クリップの (トラックの位置, 開始拍)。
    fn audio_clips(&self) -> Vec<(usize, f64)> {
        let song = self.app.cur.song_doc.song();
        let clips = song.tracks.iter().enumerate().flat_map(|(i, t)| t.clips.iter().map(move |c| (i, c)));
        clips.filter(|(_, c)| matches!(song.clip_contents.get(&c.content_id), Some(ClipContent::Audio(_)))).map(|(i, c)| (i, c.start_beat)).collect()
    }

    fn devices(&self, track: usize) -> Vec<String> {
        self.app.cur.song_doc.song().tracks[track].plugins().map(|p| p.plugin_id.clone()).collect()
    }

    /// アレンジの `track` 本目のヘッダ。上からポインタを動かして探す。
    fn header(&mut self, track: usize) -> Rect {
        let id = self.app.cur.song_doc.song().tracks[track].id;
        let x = browser::panel_width(&self.app) + root::INSPECTOR_DEFAULT_W + 4.0;
        let mut hit: Vec<f32> = Vec::new();
        for y in (80..H as i32 - 40).step_by(4).map(|y| y as f32) {
            let _ = self.frame(hover((x, y)));
            if self.app.cur.peph.arrange_hovered_header_track == Some(id) {
                hit.push(y);
            }
        }
        let (top, bottom) = (hit.first().expect("ヘッダが見えない"), hit.last().unwrap());
        Rect { x, y: *top, w: self.app.cur.view.look.arrange_header_w, h: bottom - top }
    }
}

/// アレンジのレーンの x (左はランチャーの帯、右はマスターパネル)。
const LANE_X: f32 = 1_170.0;

#[test]
fn clicking_opens_folders_and_auditions_a_sample() {
    let mut h = Harness::new();
    h.click(h.row("Drums"));
    let names: Vec<_> = h.app.ui_ephemeral.browser.rows.iter().map(|r| r.name.clone()).collect();
    assert_eq!(names, ["Drums", "Kick 2.wav", "Kick 10.wav", "Snare.wav"]);
    while h.audio.try_recv().is_ok() {}
    h.click(h.row("Kick 10.wav"));
    assert_eq!(h.selected(), ["Kick 10.wav"]);
    let mut asked = None;
    while let Ok(cmd) = h.audio.try_recv() {
        if let AudioCommand::FilePreview { request, path, start_secs, .. } = cmd {
            asked = Some((request, path, start_secs));
        }
    }
    let (request, path, from) = asked.expect("試聴を頼んでいない");
    assert_eq!((path, from), (h.samples().join("Drums/Kick 10.wav"), 0.0));
    h.app.handle_event(AppEvent::Audio(AudioEvent::FilePreviewStarted { request, from: 0.0, rate: 1.0, repeat: None }));
    h.pump(|h| h.app.ui_ephemeral.browser.preview.as_ref().is_some_and(|p| p.content.is_some()));
    let preview = |h: &Harness| h.app.ui_ephemeral.browser.preview.clone().unwrap();
    assert!(matches!(preview(&h).state, PreviewState::Playing { .. }));
    // 前の試聴の終わりの知らせは、いまの試聴を止めない。
    h.app.handle_event(AppEvent::Audio(AudioEvent::FilePreviewEnded { request: request + 100 }));
    assert!(preview(&h).is_on());
    h.app.handle_event(AppEvent::Audio(AudioEvent::FilePreviewEnded { request }));
    assert!(!preview(&h).is_on());
}

/// テンポの分かるループは、曲のテンポを添えて試聴を頼み、曲へは聞いたとおりの拍の数で入る。「同期」を切れば元のまま。
#[test]
fn a_loop_follows_the_song_in_the_audition_and_in_the_song() {
    let mut h = Harness::new();
    let path = h.samples().join("Beat Loop 90bpm.wav");
    let spec = hound::WavSpec { channels: 1, sample_rate: 48_000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    let mut out = hound::WavWriter::create(&path, spec).unwrap();
    (0..256_000).for_each(|i| out.write_sample(if i % 32_000 < 400 { 9_000i16 } else { 0 }).unwrap());
    out.finalize().unwrap();
    h.pump(|h| {
        let places = &h.app.ui_ephemeral.browser.places;
        places.values().all(|p| p.index.as_ref().is_some_and(|i| i.find(&path).is_some()) && p.unheard == 0)
    });
    let _ = h.settle();
    h.select_first_track();
    h.click(h.row("Beat Loop 90bpm.wav"));
    for (on, want, beats) in [(true, Some((90.0, 120.0)), 8.0), (false, None, 256_000.0 / 48_000.0 * 2.0)] {
        h.ev(Ev::SetSyncPreview(on));
        while h.audio.try_recv().is_ok() {}
        h.ev(Ev::SeekPreview(0.0));
        let asked: Vec<_> = std::iter::from_fn(|| h.audio.try_recv().ok())
            .filter_map(|cmd| if let AudioCommand::FilePreview { sync, .. } = cmd { Some(sync.map(|s| (s.bpm, s.song_bpm))) } else { None })
            .collect();
        assert_eq!(asked, [want]);
        h.key(PhysicalKey::Enter, Modifiers::default(), None);
        let song = h.app.cur.song_doc.song();
        let last = song.tracks.iter().flat_map(|t| &t.clips).max_by_key(|c| c.content_id).unwrap();
        assert!((last.length_beats - beats).abs() < 1e-6, "{on}: {}", last.length_beats);
    }
}

/// 場所のフォルダに増えたファイルは、読み直しを押さなくても出る。
#[test]
fn a_file_added_to_a_place_shows_up_by_itself() {
    let mut h = Harness::new();
    h.ev(Ev::SetQuery("new".into()));
    let dir = h.samples().join("あとから");
    std::fs::create_dir(&dir).unwrap();
    std::fs::copy(h.samples().join("Drums/Snare.wav"), dir.join("New Snare.wav")).unwrap();
    h.pump(|h| h.app.ui_ephemeral.browser.rows.iter().any(|r| r.name == "New Snare.wav"));
}

#[test]
fn search_then_enter_adds_the_best_hit_in_one_undo_step() {
    let mut h = Harness::new();
    h.select_first_track();
    let before = h.devices(0);
    h.key(PhysicalKey::Char('F'), CTRL, None);
    assert_eq!(h.app.ui_ephemeral.browser.label, Label::All);
    for (key, text) in [(PhysicalKey::Char('F'), "f"), (PhysicalKey::Char('M'), "m")] {
        h.key(key, Modifiers::default(), Some(text));
    }
    assert_eq!(h.app.ui_ephemeral.browser.query, "fm");
    let first = h.app.ui_ephemeral.browser.rows[0].id.clone();
    assert_eq!(first, RowId::Item(ItemId::Device(BUILTIN_ID_FM4.into())), "{:?}", h.app.ui_ephemeral.browser.rows);
    let depth = h.app.cur.song_doc.undo_depth();
    h.key(PhysicalKey::Enter, Modifiers::default(), None);
    assert_eq!(h.devices(0).len(), before.len() + 1);
    assert_eq!(h.app.cur.song_doc.undo_depth(), depth + 1);
    h.app.handle_event(AppEvent::Undo);
    assert_eq!(h.devices(0), before);
}

/// Esc は欄を抜け、もう一度で検索語を消し、もう一度で元の面へ戻る。次の検索に前の文字は残らない。
#[test]
fn escape_steps_out_of_the_search() {
    let mut h = Harness::new();
    let esc = |h: &mut Harness| h.key(PhysicalKey::Escape, Modifiers::default(), None);
    h.key(PhysicalKey::Char('F'), CTRL, None);
    h.key(PhysicalKey::Char('E'), Modifiers::default(), Some("e"));
    let state = |h: &Harness| (h.app.ui_ephemeral.browser.query.clone(), h.app.ui_ephemeral.browser.focused);
    esc(&mut h);
    assert_eq!(state(&h), ("e".into(), true));
    esc(&mut h);
    assert_eq!(state(&h), (String::new(), true));
    esc(&mut h);
    assert_eq!(state(&h), (String::new(), false));
    h.key(PhysicalKey::Char('F'), CTRL, None);
    h.key(PhysicalKey::Char('Q'), Modifiers::default(), Some("q"));
    assert_eq!(h.app.ui_ephemeral.browser.query, "q");
}

/// 検索し直すときは前の文字が選ばれていて、× はそれを消して欄に残る。
#[test]
fn searching_again_replaces_the_last_words() {
    let mut h = Harness::new();
    let query = |h: &Harness| h.app.ui_ephemeral.browser.query.clone();
    let typed = |h: &mut Harness, c: char| h.key(PhysicalKey::Char(c.to_ascii_uppercase()), Modifiers::default(), Some(&c.to_string()));
    let find = |h: &mut Harness| h.key(PhysicalKey::Char('F'), CTRL, None);
    find(&mut h);
    typed(&mut h, 'f');
    typed(&mut h, 'm');
    find(&mut h);
    assert_eq!(query(&h), "fm", "見ただけで消えた");
    typed(&mut h, 'k');
    assert_eq!(query(&h), "k");
    let clear = h.layout().clear;
    h.click((clear.x + clear.w * 0.5, clear.y + clear.h * 0.5));
    assert_eq!(query(&h), "");
    typed(&mut h, 's');
    assert_eq!(query(&h), "s");
    h.key(PhysicalKey::F(4), Modifiers::default(), None);
    assert!(!h.app.ui_prefs.browser.open);
}

/// 動画は選ぶと動き、終わりまで行くと止まる (音の無いもの)。
#[test]
fn a_silent_video_plays_its_pictures() {
    let mut h = Harness::new();
    let film = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/smoke_test.mp4");
    std::fs::copy(film, h.samples().join("film.mp4")).unwrap();
    h.ev(Ev::Rescan);
    h.pump(|h| !h.app.ui_ephemeral.browser.is_scanning());
    let _ = h.settle();
    h.click(h.row("film.mp4"));
    let preview = |h: &Harness| h.app.ui_ephemeral.browser.preview.clone().unwrap();
    h.pump(|h| preview(h).picture.is_some());
    let film = preview(&h).picture.unwrap().film.unwrap();
    assert!(!film.has_audio && film.secs > 0.0, "{film:?}");
    assert!(matches!(preview(&h).state, PreviewState::Playing { .. }));
    assert!(h.app.ui_ephemeral.browser.reel.is_some());
    h.ev(Ev::SeekPreview(film.secs - 0.02));
    std::thread::sleep(Duration::from_millis(60));
    h.app.handle_event(AppEvent::Tick { project: h.app.pk(), samples: 0, beat: 0.0, preroll: 0, playing: false, recording_live: false });
    assert!(!preview(&h).is_on());
    assert!(h.app.ui_ephemeral.browser.reel.is_none());
}

/// 一覧を押した後だけ矢印と数字を一覧が受け取り、外を押すと元の面に戻る。
#[test]
fn keys_go_to_the_list_only_while_it_has_the_focus() {
    let mut h = Harness::new();
    h.click(h.row("Drums"));
    let down = |h: &mut Harness| h.key(PhysicalKey::ArrowDown, Modifiers::default(), None);
    down(&mut h);
    down(&mut h);
    assert_eq!(h.selected(), ["Kick 10.wav"]);
    let snap = |h: &Harness| h.app.cur.view.arrange_snap_choice;
    let grid = snap(&h);
    h.key(PhysicalKey::Digit(1), Modifiers::default(), Some("1"));
    h.key(PhysicalKey::Digit(5), Modifiers::default(), Some("5"));
    let item = ItemId::File(h.samples().join("Drums/Kick 10.wav"));
    assert_eq!(h.app.ui_prefs.browser.tags(&item), 0b10001);
    assert_eq!(snap(&h), grid, "グリッドも変わった");
    h.ev(Ev::Show(Label::Collection(4)));
    assert_eq!(h.app.ui_ephemeral.browser.rows.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["Kick 10.wav"]);
    h.ev(Ev::Go(-1));
    h.key(PhysicalKey::ArrowLeft, Modifiers::default(), None);
    h.click((W as f32 - 300.0, 700.0));
    assert!(!h.app.ui_ephemeral.browser.focused);
    let tags = h.app.ui_prefs.browser.tagged.clone();
    h.key(PhysicalKey::Digit(5), Modifiers::default(), Some("5"));
    assert_eq!(h.app.ui_prefs.browser.tagged, tags);
}

/// 一覧を使っている間の編集キーは、裏で選んだままのクリップに効かない。右クリックでもほかの面へ移る。
#[test]
fn edit_keys_do_not_reach_the_clip_behind_the_list() {
    let mut h = Harness::new();
    h.click(h.row("Drums"));
    let header = h.header(0);
    let lane = (LANE_X, header.y + header.h * 0.5);
    h.drag(h.row("Snare.wav"), lane);
    assert!(!h.app.ui_ephemeral.browser.focused, "落とした先で続けて編集できない");
    let track = &h.app.cur.song_doc.song().tracks[0];
    let target = common::model::ClipKey { track_id: track.id, clip_id: track.clips[0].id };
    h.app.handle_event(AppEvent::SelectClip { target, additive: false });
    assert_eq!(h.app.selected_clips().items.len(), 1);
    h.click(h.row("Kick 2.wav"));
    let keys = [(PhysicalKey::Char('X'), CTRL), (PhysicalKey::Delete, Modifiers::default()), (PhysicalKey::Char('D'), Modifiers::default()), (PhysicalKey::Char('A'), CTRL)];
    for (key, modifiers) in keys {
        h.key(key, modifiers, None);
        assert_eq!((h.audio_clips().len(), h.app.selected_clips().items.len()), (1, 1), "{key:?} がクリップに効いた");
    }
    h.ev(Ev::Focus(false));
    h.key(PhysicalKey::Char('X'), CTRL, None);
    assert_eq!(h.audio_clips().len(), 0, "一覧を離れたら、また効く");
    h.click(h.row("Kick 2.wav"));
    let _ = h.frame(PointerFrame { secondary_just_pressed: true, secondary_pressed: true, ..hover(lane) });
    let _ = h.frame(PointerFrame { secondary_just_released: true, ..hover(lane) });
    assert!(!h.app.ui_ephemeral.browser.focused, "右クリックで離れない");
}

/// 同じものが 2 か所に出ていても (場所の中の場所)、矢印は押した行の次へ進む。
#[test]
fn arrows_walk_through_a_row_listed_twice() {
    let mut h = Harness::new();
    h.ev(Ev::AddPlaces(vec![h.samples().join("Drums")]));
    h.pump(|h| !h.app.ui_ephemeral.browser.is_scanning());
    h.ev(Ev::Show(Label::Samples));
    for row in [h.samples(), h.samples().join("Drums")] {
        h.ev(Ev::Click { row: RowId::Folder(row), at: 0, modifier: SelectModifier::Single });
    }
    let names = |h: &Harness| h.app.ui_ephemeral.browser.rows.iter().map(|r| r.name.clone()).collect::<Vec<_>>();
    let rows = names(&h);
    assert_eq!(rows.iter().filter(|n| *n == "Snare.wav").count(), 2, "{rows:?}");
    let walked: Vec<usize> = (0..rows.len()).map(|_| {
        h.ev(Ev::Move(1));
        h.app.ui_ephemeral.browser.cursor_index().unwrap()
    }).collect();
    assert!(walked.windows(2).all(|w| w[1] == (w[0] + 1).min(rows.len() - 1)), "{walked:?}");
    assert_eq!(walked.last(), Some(&(rows.len() - 1)));
}

/// デバイスは、クリップを置けないマスターの行にも落とせる。入るものはピッカーと同じ。
#[test]
fn the_master_takes_only_what_the_picker_offers_for_it() {
    let mut h = Harness::new();
    let master = ChainRef::Track(common::model::MASTER_TRACK_ID);
    let count = |h: &Harness| h.app.cur.song_doc.song().chain_devices(master).unwrap().len();
    let before = count(&h);
    let drop = |h: &mut Harness, id: &str| {
        let dest = daw_gui::event_browser::BrowserDest::track(common::model::MASTER_TRACK_ID);
        h.ev(Ev::Drop { items: vec![ItemId::Device(id.into())], dest });
    };
    drop(&mut h, BUILTIN_ID_FM4);
    assert_eq!(count(&h), before);
    drop(&mut h, NativeKind::AutoFilter.picker_id());
    assert_eq!(count(&h), before + 1);
}

/// 音源は、グループのようにクリップを置けない行のレーンへも落とせる。
#[test]
fn a_device_drops_on_the_lane_of_a_group() {
    let mut h = Harness::new();
    h.select_first_track();
    let track_ids = vec![h.app.cur.song_doc.song().tracks[0].id];
    h.app.handle_event(AppEvent::GroupSelectedTracks { track_ids });
    h.settle();
    let song = h.app.cur.song_doc.song();
    let group = song.tracks.iter().position(|t| song.tracks.iter().any(|c| c.parent_group_id == Some(t.id))).expect("グループ");
    h.ev(Ev::Show(Label::Devices(daw_gui::app_types::PluginCategory::Instrument)));
    h.settle();
    let name = h.app.ui_ephemeral.browser.rows.iter().find(|r| r.id == RowId::Item(ItemId::Device(BUILTIN_ID_FM4.into()))).unwrap().name.clone();
    let header = h.header(group);
    h.drag(h.row(&name), (LANE_X, header.y + header.h * 0.5));
    assert_eq!(h.devices(group), [BUILTIN_ID_FM4]);
}

#[test]
fn samples_drop_where_they_are_released() {
    let mut h = Harness::new();
    h.click(h.row("Drums"));
    let tracks = h.app.cur.song_doc.song().tracks.len();
    let header = h.header(0);
    let lane = (LANE_X, header.y + header.h * 0.5);
    h.drag(h.row("Snare.wav"), lane);
    let clips = h.audio_clips();
    assert_eq!((clips.len(), clips[0].0), (1, 0), "{clips:?}");
    assert!(clips[0].1 > 0.0, "落とした拍に置かれていない: {clips:?}");
    // 選んである 2 つを、何も無い所へ。1 つずつ新しいトラックになる。
    h.click(h.row("Kick 2.wav"));
    h.press(h.row("Kick 10.wav"));
    h.release(h.row("Kick 10.wav"), CTRL);
    assert_eq!(h.selected(), ["Kick 2.wav", "Kick 10.wav"]);
    let last = h.header(tracks - 1);
    h.drag(h.row("Kick 2.wav"), (lane.0, last.y + last.h + 60.0));
    assert_eq!(h.app.cur.song_doc.song().tracks.len(), tracks + 2);
    assert_eq!(h.audio_clips().len(), 3);
}

#[test]
fn a_device_drops_on_a_track_header_and_double_click_adds_to_the_selected_track() {
    let mut h = Harness::new();
    h.ev(Ev::Show(Label::Devices(daw_gui::app_types::PluginCategory::Instrument)));
    h.settle();
    let name = h.app.ui_ephemeral.browser.rows.iter().find(|r| r.id == RowId::Item(ItemId::Device(BUILTIN_ID_FM4.into()))).unwrap().name.clone();
    let header = h.header(0);
    h.drag(h.row(&name), (header.x + header.w * 0.5, header.y + 6.0));
    assert_eq!(h.devices(0), [BUILTIN_ID_FM4]);
    // 2 度目の離しは、もう 1 度の選択 (試聴) にも追加にもならない。
    let at = h.row(&name);
    h.click(at);
    h.click(at);
    assert_eq!(h.devices(0).len(), 2);
}

/// 音色はトラックの FM シンセへ。無ければ足す。
#[test]
fn an_fm4_sound_reuses_the_synth_on_the_track() {
    let mut h = Harness::new();
    h.select_first_track();
    let sound = |i| ItemId::Fm4(daw_gui::state::fm4_preset::PresetKey::Factory(i));
    let dest = daw_gui::event_browser::BrowserDest::Selected;
    h.ev(Ev::Drop { items: vec![sound(3)], dest });
    let loaded = |h: &Harness| -> Vec<String> {
        let song = h.app.cur.song_doc.song();
        song.tracks[0].plugins().filter_map(|p| p.preset.as_ref().map(|l| l.name.clone())).collect()
    };
    assert_eq!(loaded(&h), [common::fm4_presets::factory()[3].name]);
    h.ev(Ev::Drop { items: vec![sound(5)], dest });
    assert_eq!(loaded(&h), [common::fm4_presets::factory()[5].name]);
    assert_eq!(h.devices(0), [BUILTIN_ID_FM4]);
}

/// チェーンの位置を指して落とすと、そこに並びのとおりに入る。
#[test]
fn devices_dropped_into_a_chain_keep_their_order() {
    let mut h = Harness::new();
    let track = h.app.cur.song_doc.song().tracks[0].id;
    let native = |k: NativeKind| ItemId::Device(k.picker_id().into());
    let items = vec![native(NativeKind::AutoFilter), ItemId::Device(BUILTIN_ID_FM4.into())];
    let chain = ChainRef::Track(track);
    h.ev(Ev::Drop { items, dest: daw_gui::event_browser::BrowserDest::Chain { chain, index: 1 } });
    let song = h.app.cur.song_doc.song();
    let devices = song.chain_devices(chain).unwrap();
    assert!(matches!(&devices[1], common::model::Device::Native(n) if n.kind() == NativeKind::AutoFilter), "{devices:?}");
    assert!(matches!(&devices[2], common::model::Device::Plugin(p) if p.is_fm4()), "{devices:?}");
}

#[test]
fn shots() {
    let Some(mut renderer) = gpu::open(W, H) else { return };
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/browser_shots");
    std::fs::create_dir_all(&dir).unwrap();
    for &(theme, _) in daw_gui::theme::BUILTIN_THEMES {
        let mut h = Harness::new();
        h.theme(theme);
        let shot = |h: &mut Harness, renderer: &mut gpu::Gpu, name: &str| {
            let rgba = renderer.render_to_rgba(&h.settle()).expect("render");
            image::save_buffer(dir.join(format!("{theme}_{name}.png")), &rgba, W, H, image::ColorType::Rgba8).expect("png");
        };
        h.click(h.row("Drums"));
        h.click(h.row("Kick 10.wav"));
        h.pump(|h| h.app.ui_ephemeral.browser.preview.as_ref().is_some_and(|p| p.content.is_some()));
        for n in [0, 3, 5] {
            h.ev(Ev::ToggleTag(n));
        }
        shot(&mut h, &mut renderer, "sample");
        h.key(PhysicalKey::Char('F'), CTRL, None);
        h.key(PhysicalKey::Char('E'), Modifiers::default(), Some("e"));
        shot(&mut h, &mut renderer, "search");
        for _ in 0..2 {
            h.key(PhysicalKey::Escape, Modifiers::default(), None);
        }
        h.ev(Ev::Click { row: RowId::Group(daw_gui::state::browser::Group::Devices(daw_gui::app_types::PluginCategory::Fx)), at: 0, modifier: SelectModifier::Single });
        shot(&mut h, &mut renderer, "all");
        let preset = |name: &str, folder: &[&str]| common::plugin_preset::PluginPreset {
            plugin_id: common::plugin_db::BUILTIN_ID_PIANO.into(),
            name: name.into(),
            folder: folder.iter().map(|f| f.to_string()).collect(),
            creator: String::new(),
            tags: Vec::new(),
            addr: common::plugin_preset::PresetAddr::Lv2 { uri: name.into() },
        };
        let presets = vec![preset("Init", &[]), preset("Deep Sub", &["Factory", "Basses"]), preset("Soft Keys", &["Factory", "Keys"])];
        h.ev(Ev::PluginPresets { presets: Some(daw_gui::plugin_presets::arrange(presets)), done: true });
        h.ev(Ev::Show(Label::Presets));
        for folder in [vec![], vec!["Factory".to_string()], vec!["Factory".to_string(), "Basses".to_string()]] {
            let group = daw_gui::state::browser::Group::PluginPresets { plugin_id: common::plugin_db::BUILTIN_ID_PIANO.into(), folder };
            h.ev(Ev::Click { row: RowId::Group(group), at: 0, modifier: SelectModifier::Single });
        }
        h.click(h.row("Deep Sub"));
        shot(&mut h, &mut renderer, "presets");
        h.ev(Ev::SetQuery("soft".into()));
        shot(&mut h, &mut renderer, "presets_search");
        h.ev(Ev::SetQuery(String::new()));
        h.ev(Ev::Show(Label::Collection(1)));
        shot(&mut h, &mut renderer, "empty_collection");
        h.ev(Ev::Show(Label::Place(h.samples())));
        let _ = h.settle();
        let cover = h.samples().join("cover.png");
        image::RgbImage::from_fn(1_600, 900, |x, y| image::Rgb([(x / 7) as u8, (y / 4) as u8, 160])).save(&cover).unwrap();
        std::fs::copy(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/smoke_test.mp4"), h.samples().join("film.mp4")).unwrap();
        h.ev(Ev::Rescan);
        h.pump(|h| !h.app.ui_ephemeral.browser.is_scanning());
        let _ = h.settle();
        h.click(h.row("cover.png"));
        h.pump(|h| h.app.ui_ephemeral.browser.preview.as_ref().is_some_and(|p| p.picture.is_some()));
        browser::picture::sync_offscreen(&mut h.app, &mut renderer);
        shot(&mut h, &mut renderer, "picture");
        h.click(h.row("film.mp4"));
        h.pump(|h| h.app.ui_ephemeral.browser.reel.is_some());
        std::thread::sleep(Duration::from_millis(300));
        browser::picture::sync_offscreen(&mut h.app, &mut renderer);
        shot(&mut h, &mut renderer, "film");
        h.ev(Ev::SetFilter(daw_gui::state::browser::Filter { shape: Some(daw_gui::sample_facts::Shape::OneShot), ..Default::default() }));
        h.ev(Ev::Shuffle);
        let _ = h.settle();
        h.click(h.row("Kick 2.wav"));
        h.pump(|h| h.app.ui_ephemeral.browser.preview.as_ref().is_some_and(|p| p.content.is_some()));
        shot(&mut h, &mut renderer, "filtered");
        h.ev(Ev::SetFilter(Default::default()));
        h.ev(Ev::SetOrder(daw_gui::sample_facts::Order::Best));
        let _ = h.settle();
        h.press(h.row("Snare.wav"));
        let over = (LANE_X, 300.0);
        let _ = h.frame(PointerFrame { primary_pressed: true, ..hover((700.0, 300.0)) });
        let _ = h.frame(PointerFrame { primary_pressed: true, ..hover(over) });
        let scene = h.frame(PointerFrame { primary_pressed: true, ..hover(over) });
        let rgba = renderer.render_to_rgba(&scene).expect("render");
        image::save_buffer(dir.join(format!("{theme}_drag.png")), &rgba, W, H, image::ColorType::Rgba8).expect("png");
    }
}
