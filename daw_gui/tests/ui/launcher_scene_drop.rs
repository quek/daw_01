//! シーンの見出しをアレンジへ落としたとき (`LauncherEvent::DropSceneToArranger`) に、曲がどう変わるか。
//!
//! 「どこで離すと何が起きるか」(ポインタ → intent) は `launcher_header_click.rs`、
//! 「シーンを鳴らしたときと同じに聞こえる」は `launcher_scene_drop_smoke.rs`。

use std::sync::Arc;

use common::model::{
    AutomationClip, AutomationLane, AutomationTarget, Clip, ClipContent, ImageContent, LaneRef,
    LaunchSettings, LauncherLayout, MASTER_TRACK_ID, MouthMap, SessionAutomationClip, SessionClip, Song, Track,
    TrackBuiltinParam,
};
use tokio::sync::mpsc;

use daw_gui::app::{AppData, AppEvent};
use daw_gui::dispatcher::{NoopJobDispatcher, RecordingDispatcher};
use daw_gui::event_launcher::{LauncherDropMode, LauncherEvent};
use daw_gui::widgets::arrangement::ArrangementStyle;
use daw_ui_core::{FrameInput, PointerFrame, UiHost};
use daw_ui_platform::PhysicalSize;
use daw_ui_renderer::{Rect, Scene};

/// セル 1 つ: `(長さ (拍), ループするか)`。
type Cell = (f64, bool);

fn launch(looping: bool) -> LaunchSettings {
    LaunchSettings { looping, ..LaunchSettings::default() }
}

/// トラック `cells.len()` 本 (id は 1 から) と名前つきの列 1 本の曲。`cells[i]` はトラック `i + 1` のセル。
fn app_with_scene(cells: &[Cell]) -> AppData {
    let (audio_tx, _) = mpsc::unbounded_channel();
    let (plugin_tx, _) = mpsc::unbounded_channel();
    let mut app = AppData::new(
        audio_tx,
        plugin_tx,
        None,
        None,
        RecordingDispatcher::new(),
        Arc::new(NoopJobDispatcher),
        None,
        None,
        48_000,
    );
    app.edit_song(|song| {
        song.tracks.clear();
        song.scenes.clear();
        song.push_scene();
        song.scenes[0].name = "サビ".into();
        for (i, &(length_beats, looping)) in cells.iter().enumerate() {
            let id = u32::try_from(i).unwrap() + 1;
            song.tracks.push(Track { id, next_clip_id: 1, ..Track::default() });
            song.ids.next_track_id = id + 1;
            let content_id = song.alloc_content(ClipContent::default(), String::new());
            put_cell(song, id, Clip { length_beats, content_id, ..Clip::default() }, looping);
        }
    });
    app
}

fn put_cell(song: &mut Song, track_id: u32, clip: Clip, looping: bool) {
    let scene_id = song.scenes[0].id;
    let track = song.track_by_id_mut(track_id).unwrap();
    let id = track.alloc_clip_id();
    track.put_session_clip(SessionClip { scene_id, clip: Clip { id, ..clip }, launch: launch(looping) });
}

/// トラックに音量のレーン (画面では開いていない) を足す。長さ `length_beats` のループのセルと、アレンジに先に
/// 置いてあったクリップ `before` を持つ。
fn push_lane(song: &mut Song, track_id: u32, length_beats: f64, before: &[(f64, f64)]) {
    let scene_id = song.scenes[0].id;
    let content_id = song.alloc_content(ClipContent::Automation(Default::default()), String::new());
    let clip = AutomationClip { length_beats, content_id, ..AutomationClip::default() };
    let mut lane = AutomationLane::new(AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume), 1.0);
    for &(start_beat, length_beats) in before {
        let id = lane.alloc_clip_id();
        lane.clips.push(AutomationClip { id, start_beat, length_beats, ..clip.clone() });
    }
    let id = lane.alloc_clip_id();
    lane.put_session_clip(SessionAutomationClip {
        scene_id,
        clip: AutomationClip { id, ..clip },
        launch: launch(true),
    });
    song.push_lane(track_id, lane);
}

/// 列 0 を `start` 拍へ落とす。
fn drop_scene(app: &mut AppData, start: f64, mode: LauncherDropMode) {
    let scene_id = song(app).scenes[0].id;
    app.handle_event(AppEvent::Launcher(LauncherEvent::DropSceneToArranger {
        scene_id,
        group: None,
        to_start_beat: start,
        mode,
    }));
}

fn song(app: &AppData) -> &Song {
    app.cur.song_doc.song()
}

fn track(app: &AppData, id: u32) -> &Track {
    song(app).track_by_id(id).unwrap()
}

/// トラックのアレンジのクリップの `(開始, 長さ)` を時間順に。
fn placed(app: &AppData, track_id: u32) -> Vec<(f64, f64)> {
    in_order(track(app, track_id).clips.iter().map(|c| (c.start_beat, c.length_beats)))
}

/// [`placed`] のレーン版。
fn placed_on(lane: &AutomationLane) -> Vec<(f64, f64)> {
    in_order(lane.clips.iter().map(|c| (c.start_beat, c.length_beats)))
}

fn in_order(spans: impl Iterator<Item = (f64, f64)>) -> Vec<(f64, f64)> {
    let mut spans: Vec<_> = spans.collect();
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    spans
}

/// 短いループは、いちばん長いセルの終わりまで繰り返して並ぶ (割り切れなければ最後は短く切る)。ループを切った
/// セルは 1 回だけ。列は名前ごと残り、置いた範囲が選ばれ、1 回の undo で全部戻る。
#[test]
fn 短いループはいちばん長いセルの終わりまで繰り返して並ぶ() {
    let mut app = app_with_scene(&[(16.0, true), (4.0, true), (6.0, true), (2.0, false)]);
    let before = song(&app).clone();
    let drums = track(&app, 2).session_clips[0].clip.content_id;

    drop_scene(&mut app, 8.0, LauncherDropMode::Move);

    assert_eq!(placed(&app, 1), [(8.0, 16.0)]);
    assert_eq!(placed(&app, 2), [(8.0, 4.0), (12.0, 4.0), (16.0, 4.0), (20.0, 4.0)]);
    assert_eq!(placed(&app, 3), [(8.0, 6.0), (14.0, 6.0), (20.0, 4.0)]);
    assert_eq!(placed(&app, 4), [(8.0, 2.0)]);
    assert!(track(&app, 2).clips.iter().all(|c| c.content_id == drums), "4 つは中身を共有する");
    assert!(song(&app).tracks.iter().all(|t| t.session_clips.is_empty()), "移動なのでセルは無くなる");
    assert_eq!(song(&app).scenes, before.scenes, "空になった列は名前ごと残る");
    let selected = app.cur.selection.time.clone().expect("置いたクリップが選ばれる");
    assert_eq!((selected.start_beat, selected.end_beat), (8.0, 24.0));
    assert_eq!(selected.lanes, (1..=4).map(LaneRef::Track).collect::<Vec<_>>());

    app.handle_event(AppEvent::Undo);
    let clips = |song: &Song| -> Vec<_> {
        song.tracks.iter().map(|t| (t.clips.clone(), t.session_clips.clone())).collect()
    };
    assert_eq!(clips(song(&app)), clips(&before), "1 回の undo で全部戻る");
}

/// Ctrl はセルを残して中身を共有、Ctrl+Shift はセルを残して中身を分ける (繰り返しの分どうしは共有)。
#[test]
fn コピーならセルが残り独立コピーは中身を分ける() {
    for (mode, linked) in [(LauncherDropMode::CopyLinked, true), (LauncherDropMode::CopyIndependent, false)] {
        let mut app = app_with_scene(&[(8.0, true), (4.0, true)]);
        drop_scene(&mut app, 0.0, mode);

        let t = track(&app, 2);
        let cell = &t.session_clips.first().expect("コピーなのでセルは残る").clip;
        assert_eq!(placed(&app, 2), [(0.0, 4.0), (4.0, 4.0)], "{mode:?}");
        assert_eq!(t.clips[0].content_id, t.clips[1].content_id, "{mode:?}: 繰り返しの分は中身を共有する");
        assert_eq!(t.clips[0].content_id == cell.content_id, linked, "{mode:?}");
    }
}

/// 画面に出ていない行 (畳んだグループの中 / 開いていないオートメーションレーン / マスターのレーン) のセルも置く。
/// セルを置いた後でグループになったトラックのセルは、撃っても鳴らないので、置かず、列の長さにも数えない。
#[test]
fn 見えていない行のセルも置く() {
    let mut app = app_with_scene(&[(8.0, true), (4.0, true), (32.0, true)]);
    app.edit_song(|song| {
        song.track_by_id_mut(2).unwrap().parent_group_id = Some(3);
        for track_id in [1, MASTER_TRACK_ID] {
            push_lane(song, track_id, 2.0, &[(0.0, 12.0)]);
        }
    });
    app.cur.view.look.collapsed_groups.insert(3);

    drop_scene(&mut app, 0.0, LauncherDropMode::Move);

    assert!(placed(&app, 3).is_empty(), "グループのトラックには置かない");
    assert_eq!(placed(&app, 2), [(0.0, 4.0), (4.0, 4.0)], "畳んだグループの中");
    for lane in [&track(&app, 1).automation_lanes[0], &song(&app).song_lanes[0]] {
        assert_eq!(
            placed_on(lane),
            [(0.0, 2.0), (2.0, 2.0), (4.0, 2.0), (6.0, 2.0), (8.0, 4.0)],
            "レーンでも繰り返し、先にあったクリップは重なる分だけ削られる"
        );
        assert!(lane.session_clips.is_empty());
    }
}

/// いちばん長いセルがレーンにあっても、短いループはその終わりまで並び、繰り返した分まで選ばれる。
#[test]
fn いちばん長いのがレーンのセルでも繰り返した分まで選ばれる() {
    let mut app = app_with_scene(&[(4.0, true)]);
    app.edit_song(|song| push_lane(song, 1, 16.0, &[]));

    drop_scene(&mut app, 8.0, LauncherDropMode::Move);

    assert_eq!(placed(&app, 1), [(8.0, 4.0), (12.0, 4.0), (16.0, 4.0), (20.0, 4.0)]);
    let selected = app.cur.selection.time.clone().expect("置いたクリップが選ばれる");
    assert_eq!((selected.start_beat, selected.end_beat), (8.0, 24.0));
}

/// 2 進で割り切れない長さでも、前の終わりと次の頭は同じ値になる。1 ulp でも空くと、その瞬間だけ絵が消え、レーンは
/// 既定値に落ちる。
#[test]
fn 割り切れない長さでも継ぎ目に隙間ができない() {
    let third = 1.0 / 3.0;
    let mut app = app_with_scene(&[(8.0, true), (third, true)]);
    app.edit_song(|song| push_lane(song, 1, third, &[]));

    drop_scene(&mut app, 12.0, LauncherDropMode::Move);

    for spans in [placed(&app, 2), placed_on(&track(&app, 1).automation_lanes[0])] {
        assert_eq!(spans.len(), 24);
        for pair in spans.windows(2) {
            assert_eq!(pair[0].0 + pair[0].1, pair[1].0, "{pair:?}");
        }
    }
}

/// 自動で作られた口パクのセルも列の 1 つとして置かれ、先にあった口をその分だけ上書きする。置いた後に、歌と立ち絵から
/// 作り直す (この曲は歌のノートが無いので、立ち絵の出ている間ずっと閉じ口の 1 本)。
#[test]
fn 口パクは置いた後に作り直される() {
    let mut app = app_with_scene(&[]);
    app.edit_song(|song| {
        let content_id = song.alloc_content(ClipContent::Image(ImageContent { events: Vec::new() }), String::new());
        let body = Clip { id: 1, length_beats: 64.0, content_id, ..Clip::default() };
        song.tracks = vec![
            Track { id: 1, ..Track::default() },
            Track { id: 2, parent_group_id: Some(1), clips: vec![body.clone()], next_clip_id: 2, ..Track::default() },
            Track {
                id: 3,
                parent_group_id: Some(1),
                mouth_map: Some(MouthMap { closed: 99, ..MouthMap::default() }),
                ..Track::default()
            },
            Track { id: 4, lipsync_target_track: Some(3), ..Track::default() },
        ];
        put_cell(song, 2, Clip { length_beats: 4.0, ..body }, true);
    });
    // 編集のたびに、少し待ってから届くイベント。
    let settle = |app: &mut AppData| {
        let (project, generation) = (app.pk(), app.cur.pvv.lipsync_gen);
        app.handle_event(AppEvent::LipsyncDebounceFired { project, generation });
    };
    settle(&mut app);
    assert_eq!(placed(&app, 3), [(0.0, 64.0)]);
    assert_eq!(track(&app, 3).session_clips.len(), 1, "立ち絵のセルに合わせた口のセルができる");

    drop_scene(&mut app, 16.0, LauncherDropMode::CopyLinked);
    assert_eq!(placed(&app, 3), [(0.0, 16.0), (16.0, 4.0), (20.0, 44.0)]);
    settle(&mut app);
    assert_eq!(placed(&app, 3), [(0.0, 64.0)], "作り直して 1 本に戻る");
}

/// 無効なトラックはシーンを撃っても鳴らないので、列の長さには数えない (セルは置く)。
#[test]
fn 無効なトラックのセルは列の長さに数えない() {
    let mut app = app_with_scene(&[(4.0, true), (8.0, true), (32.0, true)]);
    app.edit_song(|song| song.track_by_id_mut(3).unwrap().enabled = false);

    drop_scene(&mut app, 0.0, LauncherDropMode::Move);

    assert_eq!(placed(&app, 1), [(0.0, 4.0), (4.0, 4.0)]);
    assert_eq!(placed(&app, 3), [(0.0, 32.0)]);
}

/// 先にアレンジにあったクリップは、置いた範囲に重なる分だけ削られる。
#[test]
fn 先にあったクリップは重なる分だけ削られる() {
    let mut app = app_with_scene(&[(8.0, true), (4.0, true)]);
    app.edit_song(|song| {
        let content_id = song.alloc_content(ClipContent::default(), String::new());
        let clip = Clip { start_beat: 2.0, length_beats: 18.0, content_id, ..Clip::default() };
        song.place_clip(2, clip);
    });

    drop_scene(&mut app, 4.0, LauncherDropMode::Move);

    assert_eq!(placed(&app, 2), [(2.0, 2.0), (4.0, 4.0), (8.0, 4.0), (12.0, 8.0)]);
}

/// クロスフェードを組んだクリップから作ったセルは、その張り出しを値として持ち続ける (セルとしては鳴らさない)。
/// 繰り返して並べると隣ができるので、残っていると継ぎ目で前後の音が重なって鳴る。
#[test]
fn 並べた継ぎ目でクロスフェードを鳴らさない() {
    let mut app = app_with_scene(&[(8.0, true), (4.0, true)]);
    app.edit_song(|song| {
        let cell = &mut song.track_by_id_mut(2).unwrap().session_clips[0].clip;
        (cell.xfade_lead_beats, cell.xfade_tail_beats) = (0.5, 0.5);
    });

    drop_scene(&mut app, 0.0, LauncherDropMode::Move);

    let clips = &track(&app, 2).clips;
    assert_eq!(clips.len(), 2);
    assert!(clips.iter().all(|c| c.xfade_lead_beats == 0.0 && c.xfade_tail_beats == 0.0));
}

/// 字幕の fade はクリップの端に付く。列の終わりで短く切った 1 つは、まだ末尾に来ていないので、そこで消えていかない。
#[test]
fn 短く切った字幕は途中で消えていかない() {
    let mut app = app_with_scene(&[(16.0, true), (6.0, true)]);
    app.edit_song(|song| {
        song.track_by_id_mut(2).unwrap().session_clips[0].clip.fade.out_beats = 1.0;
    });

    drop_scene(&mut app, 0.0, LauncherDropMode::Move);

    let fades = in_order(track(&app, 2).clips.iter().map(|c| (c.start_beat, c.fade.out_beats)));
    assert_eq!(fades, [(0.0, 1.0), (6.0, 1.0), (12.0, 0.0)]);
}

/// セルの無い列を落としても曲は変わらず (undo にも積まない)、理由をステータスに出す。
#[test]
fn 空の列を落としても曲は変わらない() {
    let mut app = app_with_scene(&[]);
    let depth = app.cur.song_doc.undo_depth();

    drop_scene(&mut app, 0.0, LauncherDropMode::Move);

    assert_eq!(app.cur.song_doc.undo_depth(), depth);
    assert!(app.ui_ephemeral.status_message.contains("空"), "{}", app.ui_ephemeral.status_message);
}

/// 画面を実際に組んで見出しを掴み、アレンジへ運ぶ: 置かれるクリップの形がそのまま途中に見えていて、離すとそこに落ちる。
#[test]
fn 見出しを掴んで運ぶと見えているとおりに置かれる() {
    const SCREEN: PhysicalSize = PhysicalSize { width: 1600, height: 1000 };
    fn frame(host: &mut UiHost<AppData>, app: &mut AppData, pointer: PointerFrame) -> Scene {
        let mut scene = Scene::new();
        host.frame(app, &mut scene, SCREEN, FrameInput { pointer, ..FrameInput::default() }, |app, ui| {
            daw_gui::view::root::build_root(app, ui, SCREEN);
        });
        scene
    }
    let mut app = app_with_scene(&[(16.0, true), (4.0, true)]);
    app.cur.view.look.launcher_layout = LauncherLayout::Both;
    let mut host: UiHost<AppData> = UiHost::no_redraw();
    let idle = frame(&mut host, &mut app, PointerFrame::default());
    let name = idle.iter_glyphs().find(|g| g.text.contains("サビ")).expect("列の名前が見出しに出ている");
    let head = Some((name.left + 4.0, name.top + 4.0));

    let press = PointerFrame { pos: head, primary_just_pressed: true, primary_pressed: true, ..Default::default() };
    frame(&mut host, &mut app, press);
    let to = Some((900.0, 300.0));
    let dragging = frame(&mut host, &mut app, PointerFrame { pos: to, primary_pressed: true, ..Default::default() });
    let fill = ArrangementStyle::from_theme(&app.theme).clip_selected_fill.with_alpha(0.6);
    let ghosts: Vec<Rect> = dragging.iter_rects().filter(|r| r.fill == fill).map(|r| r.rect).collect();
    frame(&mut host, &mut app, PointerFrame { pos: to, primary_just_released: true, ..Default::default() });
    let after = frame(&mut host, &mut app, PointerFrame::default());

    assert_eq!(ghosts.len(), 5, "16 拍が 1 つと、4 拍が 4 つ");
    for g in ghosts {
        let same = |r: Rect| [r.x - g.x, r.y - g.y, r.w - g.w, r.h - g.h].iter().all(|d| d.abs() < 0.5);
        assert!(after.iter_rects().any(|r| same(r.rect)), "ゴースト {g:?} の所にクリップがある");
    }
}

/// まとめセルを落とすと、受け持つ子のセルだけを置く。長さも、グループの外のセルには合わせない。子のレーンのセルは、撃つときと
/// 同じく含めない。取り消しは 1 回。
#[test]
fn まとめセルは受け持つセルだけを置く() {
    let mut app = app_with_scene(&[(4.0, true), (2.0, true), (4.0, true), (16.0, true)]);
    app.edit_song(|song| {
        for id in [2, 3] {
            song.track_by_id_mut(id).unwrap().parent_group_id = Some(1);
        }
        push_lane(song, 2, 1.0, &[]);
    });
    let (scene_id, before) = (song(&app).scenes[0].id, app.cur.song_doc.history_current());
    let drop = LauncherEvent::DropSceneToArranger { scene_id, group: Some(1), to_start_beat: 8.0, mode: LauncherDropMode::Move };
    app.handle_event(AppEvent::Launcher(drop));
    assert_eq!([1, 2, 3, 4].map(|id| placed(&app, id)), [vec![], vec![(8.0, 2.0), (10.0, 2.0)], vec![(8.0, 4.0)], vec![]]);
    assert!(track(&app, 2).automation_lanes[0].clips.is_empty());
    let left: Vec<u32> = song(&app).tracks.iter().filter(|t| !t.session_clips.is_empty()).map(|t| t.id).collect();
    assert_eq!(left, [1, 4], "グループに残った自分のセルと、外のセルは動かない");
    app.handle_event(AppEvent::Undo);
    assert_eq!(app.cur.song_doc.history_current(), before);
}
