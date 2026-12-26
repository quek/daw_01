//! Mixer の strip でトラック名を改名する流れ (窓を出さない)。ルート view を毎フレーム組む。
//!
//! - 入口: 名前のダブルクリック / 名前の右クリックメニューの Rename / カーソルが Mixer の上の F2。
//! - 確定: Enter と、入力欄の外を押したとき (先に描いた部品が press を取っても、横スクロールの外を押しても)。
//! - アレンジのヘッダと Mixer の strip は同じトラックを同時に表示するので、入力欄は始めた面にだけ出る。

use std::sync::Arc;

use tokio::sync::mpsc;

use daw_gui::app::{AppData, AppEvent};
use daw_gui::dispatcher::{BackgroundDispatcher, JobDispatcher, NoopJobDispatcher, RecordingDispatcher};
use daw_gui::state::{RenameSurface, RenameTarget};
use daw_gui::widgets::select_modifier::SelectModifier;
use daw_ui_core::{FrameInput, ImeEvent, PointerFrame, UiHost};
use daw_ui_platform::{ElementState, KeyEvent, PhysicalKey, PhysicalSize};
use daw_ui_renderer::{Rect, Scene};

const W: u32 = 680 + daw_gui::view::root::INSPECTOR_DEFAULT_W as u32;
const H: u32 = 900;
const STRIP_WIDTH: f32 = 80.0;
/// strip 上端から名前バンドの上端まで (常設サムネイル帯 + Sends 帯の固定の頭)。
const STRIP_HEAD_H: f32 = daw_gui::view::strip_sections::THUMB_H + daw_gui::view::mixer_strips::SENDS_BAND_COLLAPSED_H;

/// `n` トラックの app (Mixer の段は既定で開いている)。
fn build_app_with(n: usize) -> AppData {
    let (audio_tx, _audio_rx) = mpsc::unbounded_channel();
    let (plugin_tx, _plugin_rx) = mpsc::unbounded_channel();
    let event_dispatcher: Arc<dyn BackgroundDispatcher> = RecordingDispatcher::new();
    let job_dispatcher: Arc<dyn JobDispatcher> = Arc::new(NoopJobDispatcher);
    let mut app =
        AppData::new(audio_tx, plugin_tx, None, None, event_dispatcher, job_dispatcher, None, None, 48_000);
    while app.track_mix().len() < n {
        app.handle_event(AppEvent::AddInstrumentTrack);
    }
    app
}

fn build_app() -> AppData {
    build_app_with(3)
}

fn host() -> UiHost<AppData> {
    let mut host = UiHost::no_redraw();
    *host.shortcut_map_mut() = daw_gui::view::shortcuts::daw_shortcut_map();
    host
}

fn run_input(host: &mut UiHost<AppData>, app: &mut AppData, input: FrameInput) -> Scene {
    let mut scene = Scene::new();
    let screen = PhysicalSize { width: W, height: H };
    host.frame(app, &mut scene, screen, input, |app, ui| {
        daw_gui::view::root::build_root(app, ui, screen);
    });
    scene
}

fn run(host: &mut UiHost<AppData>, app: &mut AppData, pointer: PointerFrame, keyboard: Vec<KeyEvent>) -> Scene {
    run_input(host, app, FrameInput { pointer, keyboard, ..FrameInput::default() })
}

fn idle(host: &mut UiHost<AppData>, app: &mut AppData) -> Scene {
    run(host, app, PointerFrame { pos: Some((2.0, 2.0)), ..PointerFrame::default() }, Vec::new())
}

fn press(host: &mut UiHost<AppData>, app: &mut AppData, (x, y): (f32, f32)) {
    let p = PointerFrame { pos: Some((x, y)), primary_just_pressed: true, primary_pressed: true, ..PointerFrame::default() };
    run(host, app, p, Vec::new());
}

fn release(host: &mut UiHost<AppData>, app: &mut AppData, pos: (f32, f32)) {
    let r = PointerFrame { pos: Some(pos), primary_just_released: true, ..PointerFrame::default() };
    run(host, app, r, Vec::new());
}

fn click(host: &mut UiHost<AppData>, app: &mut AppData, pos: (f32, f32)) {
    press(host, app, pos);
    release(host, app, pos);
}

fn key(k: PhysicalKey) -> Vec<KeyEvent> {
    vec![KeyEvent { state: ElementState::Pressed, text: None, physical_key: k, repeat: false }]
}

fn typed(text: &str) -> Vec<KeyEvent> {
    text.chars()
        .map(|c| KeyEvent { state: ElementState::Pressed, text: Some(c.to_string()), physical_key: PhysicalKey::Other(0), repeat: false })
        .collect()
}

/// strip 背景の rect を左から順に (幅 = `STRIP_WIDTH` の縦長 rect)。
fn strips(scene: &Scene) -> Vec<Rect> {
    let mut v: Vec<Rect> = scene
        .iter_rects()
        .filter(|r| (r.rect.w - STRIP_WIDTH).abs() < 0.01 && r.rect.h > 100.0)
        .map(|r| r.rect)
        .collect();
    // 同じ幅の rect は画面右のマスターパネルにもある。Mixer の strip はマスターより下に並ぶので、一番下の段だけ残す。
    let bottom = v.iter().map(|r| r.y).fold(f32::MIN, f32::max);
    v.retain(|r| (r.y - bottom).abs() < 0.01);
    v.sort_by(|a, b| a.x.partial_cmp(&b.x).unwrap());
    v.dedup_by(|a, b| (a.x - b.x).abs() < 0.01);
    v
}

/// strip の名前バンドの中央。
fn name_of(strip: Rect) -> (f32, f32) {
    (strip.x + STRIP_WIDTH * 0.5, strip.y + STRIP_HEAD_H + 12.0)
}

/// strip のフェーダー列の下寄り (press を消費する部品)。
fn fader_of(strip: Rect) -> (f32, f32) {
    (strip.x + 20.0, strip.y + strip.h - 60.0)
}

/// 2 本目の strip の名前をダブルクリックして改名を始める。戻り値は (strip の rect, 2 本目の track id)。
fn begin_on_second(host: &mut UiHost<AppData>, app: &mut AppData) -> (Vec<Rect>, u32) {
    let scene = idle(host, app);
    let rects = strips(&scene);
    assert_eq!(rects.len(), 3, "strip が 3 本: {rects:?}");
    let id = app.track_mix()[1].track_id;
    click(host, app, name_of(rects[1]));
    click(host, app, name_of(rects[1]));
    assert_eq!(renaming(app), Some((id, RenameSurface::Mixer)), "名前のダブルクリックで改名が始まる");
    (rects, id)
}

/// 改名中のトラックと、入力欄を出す面 (トラック以外の改名は無い)。
fn renaming(app: &AppData) -> Option<(u32, RenameSurface)> {
    app.cur.peph.inline_rename.as_ref().map(|r| match r.target {
        RenameTarget::Track(id) => (id, r.surface),
        other => panic!("トラック以外の改名: {other:?}"),
    })
}

/// 打った文字 (入力欄の中身) を描いている glyph の top を全部。入力欄が 2 つあれば 2 つ出る
/// (focus の無い方も、打つたびに更新される `InlineRename::text` を表示する)。
fn input_tops(scene: &Scene, text: &str) -> Vec<f32> {
    scene.iter_glyphs().filter(|g| g.text.as_ref() == text).map(|g| g.top).collect()
}

#[test]
fn 名前のダブルクリックで改名して_enter_で確定する() {
    let mut app = build_app();
    let mut host = host();
    let (rects, id) = begin_on_second(&mut host, &mut app);
    for _ in 0..3 {
        idle(&mut host, &mut app);
    }
    assert_eq!(renaming(&app).map(|r| r.0), Some(id), "開いた直後に勝手に確定しない");
    // 開いた時点で全選択なので、打った文字で置き換わる。入力欄は Mixer にだけ出る。
    let scene = run(&mut host, &mut app, PointerFrame::default(), typed("Zq"));
    let tops = input_tops(&scene, "Zq");
    assert_eq!(tops.len(), 1, "入力欄は 1 つだけ: {tops:?}");
    assert!(tops[0] >= rects[1].y, "入力欄は Mixer の strip の上 (top {}、strip の上端 {})", tops[0], rects[1].y);
    run(&mut host, &mut app, PointerFrame::default(), key(PhysicalKey::Enter));
    idle(&mut host, &mut app);
    assert_eq!(renaming(&app), None, "Enter で確定する");
    assert_eq!(app.track_mix()[1].name, "Zq");
}

/// 入力欄の外を押すと確定する。入力欄より先に描く左の strip の名前バンド / フェーダーは press を取るので入力欄は
/// その press を見られず、Mixer の横スクロールの外 (アレンジ) の press は hit clip で届かない。どれでも確定する。
#[test]
fn 入力欄の外を押すと確定する() {
    let rects = strips(&idle(&mut host(), &mut build_app()));
    let arrangement = (rects[1].x + 40.0, rects[1].y - 200.0);
    let targets = [fader_of(rects[0]), name_of(rects[0]), fader_of(rects[2]), name_of(rects[2]), arrangement];
    for target in targets {
        let mut app = build_app();
        let mut host = host();
        begin_on_second(&mut host, &mut app);
        idle(&mut host, &mut app);
        run(&mut host, &mut app, PointerFrame::default(), typed("Lead"));
        click(&mut host, &mut app, target);
        idle(&mut host, &mut app);
        assert_eq!(renaming(&app), None, "{target:?} を押すと確定する");
        assert_eq!(app.track_mix()[1].name, "Lead", "{target:?}");
    }
}

/// 外を押したフレームに IME の確定が来ても (Windows は変換中の外 click で確定を press と同じフレームに送る)、
/// 確定した文字が名前に入る。
#[test]
fn 外の_press_と同じフレームの_ime_確定が名前に入る() {
    let mut app = build_app();
    let mut host = host();
    let (rects, _) = begin_on_second(&mut host, &mut app);
    idle(&mut host, &mut app);
    let pointer = PointerFrame {
        pos: Some(name_of(rects[0])),
        primary_just_pressed: true,
        primary_pressed: true,
        ..PointerFrame::default()
    };
    run_input(&mut host, &mut app, FrameInput { pointer, ime: vec![ImeEvent::Commit("ベース".into())], ..FrameInput::default() });
    release(&mut host, &mut app, name_of(rects[0]));
    idle(&mut host, &mut app);
    assert_eq!(renaming(&app), None);
    assert_eq!(app.track_mix()[1].name, "ベース");
}

/// 改名中の strip では名前バンドの並べ替えを止める (入力欄の中から押して隣の strip の右半分まで動かしても並びは
/// 変わらない)。
#[test]
fn 入力欄の中から押したドラッグは並べ替えにならない() {
    let mut app = build_app();
    let mut host = host();
    let (rects, _) = begin_on_second(&mut host, &mut app);
    idle(&mut host, &mut app);
    let order: Vec<u32> = app.track_mix().iter().map(|e| e.track_id).collect();
    let (x, y) = name_of(rects[1]);
    let to = (rects[2].x + STRIP_WIDTH - 10.0, y);
    press(&mut host, &mut app, (x - 20.0, y));
    run(&mut host, &mut app, PointerFrame { pos: Some(to), primary_pressed: true, ..PointerFrame::default() }, Vec::new());
    release(&mut host, &mut app, to);
    idle(&mut host, &mut app);
    assert_eq!(app.track_mix().iter().map(|e| e.track_id).collect::<Vec<_>>(), order, "並びは変わらない");
}

/// F2 は、カーソルが Mixer の上なら strip に、そうでなければアレンジのヘッダに入力欄を出す。
#[test]
fn f2_はカーソルのある面で改名を始める() {
    let mut app = build_app();
    let mut host = host();
    let rects = strips(&idle(&mut host, &mut app));
    let id = app.track_mix()[1].track_id;
    let name = name_of(rects[1]);
    click(&mut host, &mut app, name);
    assert_eq!(app.cursor_track_id(), Some(id), "名前のクリックで選ばれる");

    let over_mixer = PointerFrame { pos: Some(name), ..PointerFrame::default() };
    run(&mut host, &mut app, over_mixer, key(PhysicalKey::F(2)));
    assert_eq!(renaming(&app), Some((id, RenameSurface::Mixer)), "Mixer の上の F2");
    app.handle_event(AppEvent::CancelRename(RenameTarget::Track(id)));
    idle(&mut host, &mut app);

    let over_arrangement = PointerFrame { pos: Some((2.0, 2.0)), ..PointerFrame::default() };
    run(&mut host, &mut app, over_arrangement, key(PhysicalKey::F(2)));
    assert_eq!(renaming(&app), Some((id, RenameSurface::Header)), "Mixer の外の F2");
}

/// Mixer の上の F2 で、カーソルのトラックの strip が横スクロールの外なら、見える位置へ送ってから入力欄を出す。
#[test]
fn f2_は横スクロールの外の_strip_を見せて改名する() {
    let mut app = build_app_with(16);
    let mut host = host();
    let rects = strips(&idle(&mut host, &mut app));
    let order: Vec<u32> = app.track_mix().iter().map(|e| e.track_id).collect();
    let last = *order.last().unwrap();
    assert!(rects.len() < order.len(), "最後の strip は横スクロールの外: 見えている {} 本 / {} 本", rects.len(), order.len());
    app.apply_select_tracks(last, SelectModifier::Single, &order);
    let over_mixer = PointerFrame { pos: Some(name_of(rects[0])), ..PointerFrame::default() };
    run(&mut host, &mut app, over_mixer, key(PhysicalKey::F(2)));
    assert_eq!(renaming(&app).map(|r| r.0), Some(last));
    idle(&mut host, &mut app);
    run(&mut host, &mut app, PointerFrame::default(), typed("Far"));
    run(&mut host, &mut app, PointerFrame::default(), key(PhysicalKey::Enter));
    idle(&mut host, &mut app);
    assert_eq!(app.track_mix().last().unwrap().name, "Far", "入力欄が出て、打った名前で確定する");
}

/// 名前の右クリックでアレンジのヘッダと同じメニューが出て、「Rename」は strip に入力欄を出す。メニュー項目の click は
/// 下の strip に漏れない (漏れると、項目の下にある名前バンドがそのトラックを選ぶ)。
#[test]
fn 名前の右クリックでメニューが出る() {
    let mut app = build_app();
    let mut host = host();
    let rects = strips(&idle(&mut host, &mut app));
    let first = app.track_mix()[0].track_id;
    let id = app.track_mix()[1].track_id;
    click(&mut host, &mut app, name_of(rects[0]));
    assert_eq!(app.cur.selection.selected_track_ids, vec![first]);
    let name = name_of(rects[1]);
    run(&mut host, &mut app, PointerFrame { pos: Some(name), secondary_just_pressed: true, ..PointerFrame::default() }, Vec::new());
    run(&mut host, &mut app, PointerFrame { pos: Some(name), secondary_just_released: true, ..PointerFrame::default() }, Vec::new());
    let scene = idle(&mut host, &mut app);
    let item = scene.iter_popup_glyphs().find(|g| g.text.as_ref() == "Rename").expect("メニューに Rename が出る");
    let pos = (item.left + 4.0, item.top + 4.0);
    run(&mut host, &mut app, PointerFrame { pos: Some(pos), ..PointerFrame::default() }, Vec::new());
    click(&mut host, &mut app, pos);
    idle(&mut host, &mut app);
    assert_eq!(renaming(&app), Some((id, RenameSurface::Mixer)), "Rename で改名が始まる");
    assert_eq!(app.cur.selection.selected_track_ids, vec![first], "項目の click で下の strip が選ばれない");
}

/// アレンジのヘッダで始めた改名は、Mixer が同じトラックを表示していても入力欄をヘッダにだけ出す。
#[test]
fn ヘッダで始めた改名は_mixer_に入力欄を出さない() {
    let mut app = build_app();
    let mut host = host();
    let rects = strips(&idle(&mut host, &mut app));
    let track_id = app.track_mix()[1].track_id;
    app.handle_event(AppEvent::BeginRename { target: RenameTarget::Track(track_id), surface: RenameSurface::Header });
    for _ in 0..3 {
        idle(&mut host, &mut app);
    }
    assert_eq!(renaming(&app).map(|r| r.0), Some(track_id));
    let scene = run(&mut host, &mut app, PointerFrame::default(), typed("Kq"));
    let tops = input_tops(&scene, "Kq");
    assert_eq!(tops.len(), 1, "入力欄は 1 つだけ: {tops:?}");
    assert!(tops[0] < rects[1].y, "入力欄はアレンジのヘッダ (top {}、Mixer の上端 {})", tops[0], rects[1].y);
    run(&mut host, &mut app, PointerFrame::default(), key(PhysicalKey::Enter));
    idle(&mut host, &mut app);
    assert_eq!(app.track_mix()[1].name, "Kq");
}

/// 改名中のトラックをメニューの Delete で消すと、改名状態も消える (残ると Delete / Cut / Copy がどの面にも効かない)。
#[test]
fn 改名中のトラックを消すと改名も終わる() {
    let mut app = build_app();
    let mut host = host();
    let (_, id) = begin_on_second(&mut host, &mut app);
    app.handle_event(AppEvent::DeleteTracks(vec![id]));
    assert_eq!(renaming(&app), None);
}

/// クリップの上に重ねた改名の入力欄を押して引いても、下のクリップは動かない (欄の中の文字を選ぶ操作)。
/// ダブルクリックも単語を選ぶだけで、クリップのエディタは開かない。
#[test]
fn クリップの入力欄の中のマウス操作は下のクリップに届かない() {
    let mut app = build_app();
    let mut host = host();
    app.handle_event(AppEvent::CreateClip { track: 0, start_beat: 0.0 });
    let track = &app.cur.song_doc.song().tracks[0];
    let clip = daw_gui::app::ClipKey { track_id: track.id, clip_id: track.clips[0].id };
    let start = |app: &AppData| app.cur.song_doc.song().tracks[0].clips[0].start_beat;
    app.handle_event(AppEvent::BeginRename { target: RenameTarget::Clip(clip), surface: RenameSurface::Header });
    idle(&mut host, &mut app);
    let scene = run(&mut host, &mut app, PointerFrame::default(), typed("Wq"));
    let field = scene.iter_glyphs().find(|g| g.text.as_ref() == "Wq").expect("入力欄が出る");
    let from = (field.left + 4.0, field.top + 6.0);
    let to = (from.0 + 200.0, from.1);
    let panels = app.cur.view.look.panels;

    press(&mut host, &mut app, from);
    run(&mut host, &mut app, PointerFrame { pos: Some(to), primary_pressed: true, ..PointerFrame::default() }, Vec::new());
    release(&mut host, &mut app, to);
    click(&mut host, &mut app, from);
    click(&mut host, &mut app, from);
    idle(&mut host, &mut app);
    assert!(app.cur.peph.inline_rename.is_some(), "改名は続いている");
    assert_eq!(start(&app), 0.0, "クリップは動かない");
    assert_eq!(app.cur.view.look.panels, panels, "エディタは開かない");
    // 単語が選ばれているので、打つと置き換わる。
    run(&mut host, &mut app, PointerFrame::default(), typed("New"));
    run(&mut host, &mut app, PointerFrame::default(), key(PhysicalKey::Enter));
    idle(&mut host, &mut app);
    app.handle_event(AppEvent::BeginRename { target: RenameTarget::Clip(clip), surface: RenameSurface::Header });
    assert_eq!(app.cur.peph.inline_rename.as_ref().map(|r| r.text.as_str()), Some("New"));
}

/// 改名の入力欄の上に重なったメニューの項目も押せる (欄が項目の pointer を奪わない)。
#[test]
fn 入力欄に重なったメニューの項目が押せる() {
    let mut app = build_app();
    let mut host = host();
    let (rects, _) = begin_on_second(&mut host, &mut app);
    idle(&mut host, &mut app);
    // 左の strip の名前の右端で開くと、メニューは 2 本目の入力欄の上に掛かる。
    let (x, y) = name_of(rects[0]);
    let at = (x + STRIP_WIDTH * 0.5 - 6.0, y - 8.0);
    run(&mut host, &mut app, PointerFrame { pos: Some(at), secondary_just_pressed: true, ..PointerFrame::default() }, Vec::new());
    run(&mut host, &mut app, PointerFrame { pos: Some(at), secondary_just_released: true, ..PointerFrame::default() }, Vec::new());
    let scene = idle(&mut host, &mut app);
    let field = Rect { x: rects[1].x, y: y - 12.0, w: STRIP_WIDTH, h: 24.0 };
    let covers = |g: &&daw_ui_renderer::GlyphArea| field.contains(field.x + 20.0, g.top + 4.0);
    let top = scene.iter_popup_glyphs().find(covers).expect("メニューの項目が入力欄の上に掛かる").top;
    let pos = (field.x + 20.0, top + 4.0);
    run(&mut host, &mut app, PointerFrame { pos: Some(pos), ..PointerFrame::default() }, Vec::new());
    click(&mut host, &mut app, pos);
    assert_eq!(idle(&mut host, &mut app).iter_popup_glyphs().count(), 0, "項目が click を受けてメニューが閉じる");
}
