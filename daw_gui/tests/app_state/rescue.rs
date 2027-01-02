//! compositor が落ちて event loop が終わったときの控え (`handler::rescue`)。

use std::path::Path;
use std::time::Duration;

use common::protocol::{PluginCommand, PluginEvent, ProjectKey, SlotState};
use daw_gui::app::{AppData, AppEvent};
use daw_gui::event_tabs::TabEvent;
use daw_gui::shutdown::QuitRequest;
use tokio::sync::mpsc::UnboundedReceiver;

use super::support::{build_app, drain, load_instrument};

fn set_volume(app: &mut AppData, amp: f32) {
    let track = app.cur.song_doc.song().tracks[0].id;
    app.handle_event(AppEvent::SetTrackVolume { track, amp });
}

fn volume_in(autosave: &Path) -> f32 {
    common::project::load_project(autosave).expect("autosave").song.tracks[0].volume
}

/// host から何も返らないまま event loop が終わった。
fn rescue(app: &mut AppData) {
    app.rescue_unsaved_docs(|_| None);
}

/// 裏のタブも書く。未保存の変更が無いタブの控えは作らない。
#[test]
fn 未保存の全タブの控えを書き_保存済みのタブには作らない() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, _audio_rx, _plugin_rx, _d) = build_app();
    app.ui_prefs.app_dirs = Some(common::app_dirs::AppDirs::under(dir.path().join("appdata").as_path()));
    let [edited, clean] = ["edited.daw", "clean.daw"].map(|n| dir.path().join(n));
    for path in [&edited, &clean] {
        app.handle_event(AppEvent::Tab(TabEvent::New));
        app.cur.song_doc.file_path = Some(path.clone());
        set_volume(&mut app, 0.25);
        app.handle_event(AppEvent::Save);
        assert!(path.exists() && !app.cur.song_doc.is_dirty(), "{}", app.ui_ephemeral.status_message);
    }
    app.handle_event(AppEvent::Tab(TabEvent::New));
    set_volume(&mut app, 0.75);
    let recovery = app.ui_prefs.app_dirs.as_ref().expect("app dirs").recovery_dir();
    let untitled = common::recovery::recovery_path_for(&recovery, app.cur.song_doc.unsaved.id());
    let edited_tab = app.tabs.order.iter().copied().find(|k| {
        app.tab(*k).is_some_and(|ps| ps.song_doc.file_path.as_ref() == Some(&edited))
    });
    app.with_project(edited_tab.expect("open"), |app| set_volume(app, 0.5));

    rescue(&mut app);

    assert_eq!(volume_in(&common::recovery::sidecar_for(&edited)), 0.5);
    assert_eq!(volume_in(&untitled), 0.75);
    assert!(!common::recovery::sidecar_for(&clean).exists());
    assert_eq!(volume_in(&edited), 0.25, "保存先のファイルには書かない");
}

/// 終了シーケンスに入った後は、捨てると答えたタブの控えを作り直さない。
#[test]
fn 終了シーケンスに入った後は何も書かない() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, _audio_rx, _plugin_rx, _d) = build_app();
    let path = dir.path().join("p.daw");
    app.cur.song_doc.file_path = Some(path.clone());
    set_volume(&mut app, 0.5);
    app.handle_event(AppEvent::Quit(QuitRequest::automated(0)));
    assert!(app.shutdown.is_shutting_down());
    rescue(&mut app);
    assert!(!common::recovery::sidecar_for(&path).exists());
}

/// plugin の state = `[1]` で保存した直後の曲。
fn saved_with_plugin(path: &Path) -> (AppData, UnboundedReceiver<PluginCommand>, u64) {
    let (mut app, _audio_rx, mut plugin_rx, _d) = build_app();
    load_instrument(&mut app);
    let device = app.cur.song_doc.song().tracks[0].plugins().next().expect("synth").id;
    app.cur.song_doc.file_path = Some(path.to_path_buf());
    app.handle_event(AppEvent::Save);
    let request = app.awaited_state_request();
    app.handle_event(states(&app, request, device, 1, 0));
    assert!(!app.cur.song_doc.is_dirty(), "{}", app.ui_ephemeral.status_message);
    drain(&mut plugin_rx);
    (app, plugin_rx, device)
}

fn states(app: &AppData, request: u64, device_id: u64, data: u8, editor_touch: u64) -> AppEvent {
    states_for(app.pk(), request, device_id, data, editor_touch)
}

fn states_for(project: ProjectKey, request: u64, device_id: u64, data: u8, editor_touch: u64) -> AppEvent {
    let entries = vec![SlotState { sound: 0, device_id, data: Some(vec![data]), controller_state: None, param_keys: vec![], ara_archive: None, error: None, unanswered: false, editor_touch, window_edits: Default::default() }];
    AppEvent::Plugin(PluginEvent::AllPluginStates { project, request, entries })
}

/// host が生きていて、`data` を返す。
fn rescue_with_host(app: &mut AppData, plugin_rx: &mut UnboundedReceiver<PluginCommand>, device: u64, data: u8, touch: u64) {
    let reply = states(app, 0, device, data, touch);
    reply_from_host(app, plugin_rx, reply);
}

/// 出ている要求のそれぞれに、`reply` を番号だけ合わせて返す。
fn reply_from_host(app: &mut AppData, plugin_rx: &mut UnboundedReceiver<PluginCommand>, reply: AppEvent) {
    app.rescue_unsaved_docs(|_: Duration| {
        let asked = drain(plugin_rx).into_iter().find_map(|m| match m {
            PluginCommand::RequestAllStates { request, .. } => Some(request),
            _ => None,
        })?;
        let mut reply = reply.clone();
        if let AppEvent::Plugin(PluginEvent::AllPluginStates { request, .. }) = &mut reply {
            *request = asked;
        }
        Some(reply)
    });
}

fn plugin_state_in(autosave: &Path) -> Option<Vec<u8>> {
    let song = common::project::load_project(autosave).expect("autosave").song;
    song.tracks[0].plugins().next().expect("synth").state.as_deref().map(<[u8]>::to_vec)
}

/// 書き出しの間は応答を捨てる gate があるが、ここでは受ける。
#[test]
fn plugin_の_state_を取り直してから書く_書き出しの間も() {
    for exporting in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.daw");
        let (mut app, mut plugin_rx, device) = saved_with_plugin(&path);
        set_volume(&mut app, 0.5);
        if exporting {
            app.cur.transport.export_stage = Some(daw_gui::app_types::ExportStage::VideoRender { done: 0, total: 1 });
        }
        rescue_with_host(&mut app, &mut plugin_rx, device, 7, 1);
        assert_eq!(plugin_state_in(&common::recovery::sidecar_for(&path)), Some(vec![7]), "exporting={exporting}");
    }
}

#[test]
fn plugin_が応答しなければ_最後に取り寄せた_state_で書く() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("p.daw");
    let (mut app, _plugin_rx, _device) = saved_with_plugin(&path);
    set_volume(&mut app, 0.5);
    rescue(&mut app);
    let sidecar = common::recovery::sidecar_for(&path);
    assert_eq!(plugin_state_in(&sidecar), Some(vec![1]));
    assert_eq!(volume_in(&sidecar), 0.5);
}

/// 変更を報告しない plugin は、閉じるときと同じ比較で見つける (窓を触っていて、state が保存のときと違う)。
#[test]
fn 報告の無い_plugin_の変更だけでも書き_同じなら書かない() {
    for (data, touch, written) in [(7, 1, true), (1, 1, false), (7, 0, false)] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.daw");
        let (mut app, mut plugin_rx, device) = saved_with_plugin(&path);
        rescue_with_host(&mut app, &mut plugin_rx, device, data, touch);
        assert_eq!(common::recovery::sidecar_for(&path).exists(), written, "data={data} touch={touch}");
    }
}

/// 終了の確認で「保存しない」と答えた曲は、確認の途中で落ちても控えを作り直さない。
#[test]
fn 保存しないと答えた_plugin_の変更は_確認の途中で落ちても戻さない() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("p.daw");
    let (mut app, mut plugin_rx, device) = saved_with_plugin(&path);
    set_volume(&mut app, 0.5);
    let discarded = app.pk();
    app.handle_event(AppEvent::Tab(TabEvent::New));
    app.cur.song_doc.file_path = Some(dir.path().join("other.daw"));
    set_volume(&mut app, 0.5);
    let other = app.pk();
    app.handle_event(AppEvent::Quit(QuitRequest::USER));
    assert_eq!(app.pk(), discarded, "先に聞かれるタブ");
    app.handle_event(AppEvent::DirtyGuardDiscard);
    assert_eq!(app.pk(), other, "次のタブを聞いている");
    let reply = states_for(discarded, 0, device, 7, 1);
    reply_from_host(&mut app, &mut plugin_rx, reply);
    assert!(!common::recovery::sidecar_for(&path).exists());
    assert!(common::recovery::sidecar_for(&dir.path().join("other.daw")).exists());
}

/// 書き出しの間に出した要求の応答は gate が捨てる。その後ろで待たずに、送り直して取る。
#[test]
fn 書き出しの間に応答を捨てられた要求が残っていても取り直す() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("p.daw");
    let (mut app, mut plugin_rx, device) = saved_with_plugin(&path);
    set_volume(&mut app, 0.5);
    app.handle_event(AppEvent::Save);
    assert_ne!(app.awaited_state_request(), 0);
    drain(&mut plugin_rx);
    rescue_with_host(&mut app, &mut plugin_rx, device, 7, 1);
    assert_eq!(plugin_state_in(&path), Some(vec![7]), "頼まれていた保存も済ませる");
    assert!(!app.cur.song_doc.is_dirty() && !common::recovery::sidecar_for(&path).exists());
}
