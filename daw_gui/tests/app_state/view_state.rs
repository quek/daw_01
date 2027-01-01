//! ズーム / スクロール位置のプロジェクト保存 — AppData 側の回帰テスト。
//!
//! 検証する挙動:
//! - **per-clip 記憶**: ピアノロールの zoom はクリップごとに独立して覚えられ、別クリップを
//!   開いても混ざらず、再選択で前回値が復元される (Ableton Live / Bitwig 流)。
//! - **snapshot ⇄ restore**: `snapshot_view_state` で取った表示状態が `restore_view_state` で
//!   完全に復元される (= save/load 経路の AppData 側往復)。
//! - **restore(None)**: 旧ファイルは per-clip map をクリアしつつ globals は触らない。

use std::sync::Arc;

use common::model::PianoRollViewState;
use common::protocol::PluginCommand;
use tokio::sync::mpsc::{self, UnboundedReceiver};

use daw_gui::app_types::ResizeClipEntry;
use daw_gui::app::{AppData, AppEvent, ClipKey};
use daw_gui::dispatcher::{
    BackgroundDispatcher, JobDispatcher, NoopJobDispatcher, RecordingDispatcher,
};

const CLIP_A: ClipKey = ClipKey { track_id: 1, clip_id: 1 };
const CLIP_B: ClipKey = ClipKey { track_id: 2, clip_id: 1 };

fn build_app() -> (AppData, UnboundedReceiver<PluginCommand>) {
    let (audio_tx, _audio_rx) = mpsc::unbounded_channel();
    let (plugin_tx, plugin_rx) = mpsc::unbounded_channel();
    let event_dispatcher: Arc<dyn BackgroundDispatcher> = RecordingDispatcher::new();
    let job_dispatcher: Arc<dyn JobDispatcher> = Arc::new(NoopJobDispatcher);
    let app = AppData::new(
        audio_tx,
        plugin_tx,
        None,
        None, // plugin db 不要
        event_dispatcher,
        job_dispatcher,
        None,
        None, // app_dirs None = 永続化なし
        48_000, // (A1 r.md #8) test sample rate
    );
    (app, plugin_rx)
}

/// 2 トラック × 各 1 クリップの app。 `Track` は private field を持ち外部クレートから
/// struct literal を作れないので、 既定 app の 1 本目を clone して 2 本目を用意し、
/// clip は公開 API (`CreateClip` event = `next_clip_id` 採番) で各トラックに 1 つ作る。
fn build_two_clip_app() -> (AppData, UnboundedReceiver<PluginCommand>) {
    let (mut app, rx) = build_app();
    app.edit_song(|song| song.tracks.truncate(1));
    app.edit_song(|song| song.tracks[0].id = 1);
    app.edit_song(|song| song.tracks[0].clips.clear());
    let mut t2 = app.cur.song_doc.song().tracks[0].clone();
    t2.id = 2;
    app.edit_song(|song| song.tracks.push(t2));
    app.handle_event(AppEvent::CreateClip { track: 0, start_beat: 0.0 });
    app.handle_event(AppEvent::CreateClip { track: 1, start_beat: 0.0 });
    (app, rx)
}

/// ピアノロールの zoom はクリップごとに独立して記憶され、別クリップへ漏れず、
/// 再選択で前回値が復元される。
#[test]
fn piano_roll_zoom_is_remembered_per_clip() {
    let (mut app, _rx) = build_two_clip_app();

    // クリップ A を選択し、横ズームを既定 (64) から 120 に変更。
    app.handle_event(AppEvent::SelectClip { target: CLIP_A, additive: false });
    app.handle_event(AppEvent::SetPianoRollZoomX(120.0));
    assert_eq!(app.pianoroll_zoom_x(), 120.0, "A の zoom が 120 になる");

    // クリップ B を開くと A の zoom は引き継がず、B 自身の既定 (64) になる。
    app.handle_event(AppEvent::SelectClip { target: CLIP_B, additive: false });
    assert_eq!(
        app.pianoroll_zoom_x(),
        PianoRollViewState::default().zoom_x,
        "B は A の zoom を引き継がず既定 64"
    );

    // クリップ A を再選択すると 120 が復元される (= 再 fit で飛ばない)。
    app.handle_event(AppEvent::SelectClip { target: CLIP_A, additive: false });
    assert_eq!(app.pianoroll_zoom_x(), 120.0, "A 再選択で zoom 120 が復元される");
}

/// 表示状態 (globals + per-clip view) が snapshot → restore で完全往復する。
#[test]
fn view_state_snapshot_restore_roundtrips() {
    let (mut app, _rx) = build_two_clip_app();
    let key_a = app.live_clip_key(CLIP_A).expect("clip A は解決できる");

    // 代表的な表示状態を仕込む。
    app.cur.view.look.arrange_zoom_x = 50.0;
    app.cur.view.look.arrange_scroll_beat = 7.0;
    let panels = common::model::PanelLayout {
        mixer_open: false,
        editor_open: true,
        editor_tab: common::model::EditorTab::MidiCapture,
        arrangement_collapsed: true,
        mixer_frac: 0.2,
        editor_frac: 0.5,
    };
    app.cur.view.look.panels = panels;
    app.cur.view.look.master_row_automation_expanded = true;
    app.cur.view.look.expanded_automation_tracks.insert(2);
    // 畳んだグループ (消えたトラックの残骸は保存しない)。
    let group = app.cur.song_doc.song().tracks[0].id;
    app.cur.view.look.collapsed_groups.extend([group, 9999]);
    let pv = PianoRollViewState { zoom_x: 111.0, zoom_y: 20.0, top_pitch: 70, scroll_beat: 2.0 };
    app.cur.view.look.piano_roll_views.insert(key_a, pv);
    // ループ (ON/OFF + 範囲) も表示状態と同じ扱いで往復する。
    app.handle_event(AppEvent::SetLoopRange { start: 3.0, end: 11.0 });
    app.handle_event(AppEvent::ToggleLoop);
    // r.md #158: インスペクタの帯 / 詳細の開閉も同じ扱い。
    {
        use daw_gui::event_inspector::InspectorEvent;
        use daw_gui::state::inspector_view::{InspectorBand, InspectorDetail};
        app.handle_event(AppEvent::Inspector(InspectorEvent::ToggleBand(InspectorBand::Modulation)));
        app.handle_event(AppEvent::Inspector(InspectorEvent::ToggleDetail(InspectorDetail::SubtitleStyle)));
    }
    let folds = app.cur.view.look.inspector_folds.clone();

    // 左を詰めたクリップ。横位置は、画面では中身の頭から、ファイルではクリップの頭から数える (前からの形)。
    app.edit_song(|song| song.clip_by_key_mut(key_a).expect("clip").content_offset_beats = 1.5);

    let snap = app.snapshot_view_state();
    assert_eq!(snap.piano_roll_views.iter().find(|(k, _)| *k == key_a).expect("view").1.scroll_beat, 0.5);
    assert_eq!(snap.collapsed_groups, vec![group]);

    // すべて別の値へ壊してから restore。
    app.cur.view.look.collapsed_groups.clear();
    app.cur.view.look.arrange_zoom_x = 999.0;
    app.cur.view.look.arrange_scroll_beat = 0.0;
    app.cur.view.look.panels = common::model::PanelLayout::default();
    app.cur.view.look.master_row_automation_expanded = false;
    app.cur.view.look.expanded_automation_tracks.clear();
    app.cur.view.look.piano_roll_views.clear();
    app.cur.view.look.inspector_folds = daw_gui::state::inspector_view::InspectorFolds::default();
    app.handle_event(AppEvent::SetLoopRange { start: 0.0, end: 0.0 });
    app.handle_event(AppEvent::ToggleLoop);

    let loop_region = snap.loop_region;
    app.restore_view_state(Some(snap), loop_region, Vec::new());
    assert!(app.cur.view.look.collapsed_groups.contains(&group), "畳んだグループが戻る");

    assert_eq!(app.cur.view.look.arrange_zoom_x, 50.0);
    assert_eq!(app.cur.view.look.arrange_scroll_beat, 7.0);
    assert_eq!(app.cur.view.look.panels, panels, "右カラムの段 (開閉 / タブ / 畳み / 高さ) も往復する");
    assert!(app.cur.view.look.master_row_automation_expanded);
    assert!(app.cur.view.look.expanded_automation_tracks.contains(&2));
    assert_eq!(
        app.cur.view.look.piano_roll_views.get(&key_a).copied(),
        Some(pv),
        "per-clip piano roll view が復元される"
    );
    assert_eq!(
        app.cur.transport.loop_region,
        common::model::LoopRegion { enabled: true, start_beat: 3.0, end_beat: 11.0 },
        "ループ (ON/OFF + 範囲) も往復する"
    );
    assert_eq!(app.cur.view.look.inspector_folds, folds, "インスペクタの帯 / 詳細の開閉も往復する");
}

/// r.md #65: プラグインエディタ窓のジオメトリはプロジェクト単位で往復し、
/// **既に存在しない device の entry は保存時に捨てる** (orphan を溜めない)。
/// 開き直しで「窓が前回の場所とサイズで出る」ための経路そのもの。
#[test]
fn plugin_editor_geometry_roundtrips_and_drops_orphans() {
    use common::model::{EditorWindowGeometry, PluginInstance};
    use common::plugin_format::PluginFormat;

    let (mut app, _rx) = build_two_clip_app();
    // track 0 に device を 1 つ載せて id を確定させる (id 採番は edit_song 経由)。
    app.edit_song(|song| {
        let mut dev = PluginInstance::new("test.plugin".into(), PluginFormat::Clap);
        dev.id = 42;
        song.tracks[0].devices.push(dev.into());
    });

    let live = EditorWindowGeometry { x: 300, y: 180, width: 880, height: 162 };
    let orphan = EditorWindowGeometry { x: 0, y: 0, width: 640, height: 480 };
    app.cur.view.plugin_editor_windows.insert(42, live);
    // 削除済み device の残骸 (song に居ない id)。
    app.cur.view.plugin_editor_windows.insert(9999, orphan);

    let snap = app.snapshot_view_state();
    assert_eq!(
        snap.plugin_editor_windows,
        vec![(42, live)],
        "現存 device の分だけが保存され、削除済み device の残骸は捨てられる"
    );

    // 別プロジェクトを開いた想定で壊してから復元。
    app.cur.view.plugin_editor_windows.clear();
    app.cur.view.plugin_editor_windows.insert(7, orphan);
    let loop_region = snap.loop_region;
    app.restore_view_state(Some(snap), loop_region, Vec::new());

    assert_eq!(
        app.cur.view.plugin_editor_windows.get(&42).copied(),
        Some(live),
        "窓の位置とサイズが復元される"
    );
    assert!(
        !app.cur.view.plugin_editor_windows.contains_key(&7),
        "前プロジェクトの窓位置は漏れない"
    );
}

/// `restore_view_state(None)` (= 旧ファイル) は per-clip map をクリアしつつ
/// globals は触らない (= 従来の fit-to-content / 既定値挙動にフォールバック)。
#[test]
fn restore_none_clears_per_clip_but_keeps_globals() {
    let (mut app, _rx) = build_two_clip_app();
    let key_a = app.live_clip_key(CLIP_A).expect("clip A は解決できる");
    app.cur.view.look.arrange_zoom_x = 42.0;
    app.cur.view.look.piano_roll_views.insert(key_a, PianoRollViewState::default());

    app.restore_view_state(None, common::model::LoopRegion::default(), Vec::new());

    assert!(
        app.cur.view.look.piano_roll_views.is_empty(),
        "旧ファイルでも前プロジェクトの per-clip view は漏らさずクリア"
    );
    assert_eq!(app.cur.view.look.arrange_zoom_x, 42.0, "globals は現状維持 (従来挙動)");
}

/// 壊れた段の高さ (NaN / 範囲外) は読み込みで受け付ける範囲へ寄せる (段が消える / 画面を埋めるのを防ぐ)。
/// 旧ファイル (下部パネルがタブだった頃) の移し替えは `common::project` のテストが持つ。
#[test]
fn broken_panel_heights_are_sanitized_on_restore() {
    let (mut app, _rx) = build_app();
    let panels = common::model::PanelLayout { mixer_frac: f32::NAN, editor_frac: 5.0, ..Default::default() };
    let v = common::model::ViewState { panels, ..Default::default() };
    app.restore_view_state(Some(v), common::model::LoopRegion::default(), Vec::new());
    assert_eq!(app.cur.view.look.panels.mixer_frac, common::model::DEFAULT_TIER_FRAC);
    assert_eq!(app.cur.view.look.panels.editor_frac, common::model::TIER_FRAC_RANGE.1);
}

/// カメラのショットを画面に当てている間の保存は、ショットの画面ではなく退避した元の見方を書く。
#[test]
fn snapshot_uses_the_held_view_while_a_shot_is_applied() {
    let (mut app, _rx) = build_two_clip_app();
    app.cur.view.look.piano_roll_views.insert(CLIP_A, common::model::PianoRollViewState::default());
    let before = app.snapshot_view_state();
    app.cur.view_base = Some(daw_gui::state::camera::ScreenState::capture(&app.cur));

    app.cur.view.look.arrange_scroll_beat += 12.0;
    app.cur.view.look.arrange_zoom_x *= 2.0;
    app.cur.view.look.arrange_follow = common::model::FollowMode::Off;
    app.cur.view.look.panels.mixer_open = !app.cur.view.look.panels.mixer_open;
    app.cur.view.look.collapsed_groups.insert(1);
    app.cur.view.look.expanded_automation_tracks.insert(2);
    app.cur.view.look.piano_roll_views.clear();
    assert_eq!(app.snapshot_view_state(), before);

    app.cur.view_base = None;
    assert_ne!(app.snapshot_view_state(), before);
}

/// クリップの側が変わっても、ピアノロールの左端は曲の頭より前へ出ず、伸縮とその取り消しでは頭が画面の同じ所に残る。
#[test]
fn クリップを動かす_伸縮する_とピアノロールの左端が付いてくる() {
    let (mut app, _rx) = build_two_clip_app();
    let head = |app: &AppData| {
        let clip = app.cur.song_doc.song().clip_by_key(CLIP_A).expect("clip");
        clip.start_beat - (app.clip_start_beat_of(CLIP_A) + f64::from(app.pianoroll_scroll_beat()))
    };
    app.edit_song(|song| {
        let clip = song.clip_by_key_mut(CLIP_A).expect("clip");
        (clip.start_beat, clip.content_offset_beats) = (16.0, 4.0);
    });
    app.handle_event(AppEvent::SetClipSelection(vec![CLIP_A]));
    app.cur.view.look.piano_roll_views.insert(CLIP_A, PianoRollViewState { scroll_beat: 2.0, ..Default::default() });
    assert_eq!(head(&app), 2.0);

    app.handle_event(AppEvent::ResizeClips { clips: vec![ResizeClipEntry { key: CLIP_A, start_beat: 16.0, len_beats: 8.0 }], stretch: true });
    assert_eq!(app.cur.song_doc.song().clip_by_key(CLIP_A).expect("clip").content_offset_beats, 8.0, "2 倍に伸びた");
    assert_eq!(head(&app), 2.0);
    app.handle_event(AppEvent::Undo);
    assert_eq!(head(&app), 2.0);

    app.edit_song(|song| song.clip_by_key_mut(CLIP_A).expect("clip").start_beat = 0.0);
    app.handle_event(AppEvent::SetClipSelection(vec![CLIP_A]));
    assert_eq!(head(&app), 0.0, "左端は曲の頭");
}

/// 表示の状態を持たない古い曲を開いても、ステップ入力は切から始まる。
#[test]
fn step_input_starts_off_even_without_a_saved_view() {
    let (mut app, _rx) = build_app();
    app.cur.recording.step_input = true;
    app.restore_view_state(None, common::model::LoopRegion::default(), Vec::new());
    assert!(!app.cur.recording.step_input);
}
