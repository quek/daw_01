//! r.md #160: plugin の中だけが変わったプロジェクトを「未保存」として扱う (`handler::plugin_dirty`)。
//!
//! plugin の state は Song の外にあるので、plugin の窓だけを触った変更は Song の dirty に現れず、閉じても
//! 保存確認が出ずに失われていた。ここは 2 段を見る: host が報告した変更で `*` が立つこと (保存の往復の間に
//! 来た報告を降ろさないこと)、報告の無い変更を閉じる前の state の比較で拾うこと。

use std::path::Path;
use std::time::{Duration, Instant};

use common::protocol::{DeviceAddr, PluginCommand, PluginEvent, ProjectKey, SlotState, WindowEdits};

use daw_gui::app::{AppData, AppEvent, DirtyGuardAction};
use daw_gui::event_tabs::TabEvent;
use daw_gui::shutdown::QuitRequest;

use super::support::{build_app, drain, load_instrument, select_track_single, send_plugin_loaded};

/// plugin host の `RequestAllStates` 応答を模す (アクティブなタブの `device_id` の今の state = `data`)。
/// エディタ窓は触られていない。
fn respond(app: &mut AppData, device_id: u64, data: &[u8]) {
    respond_to(app, app.pk(), device_id, data, UNTOUCHED);
}

/// [`respond`] の、基準を取った後でユーザーがエディタ窓を触っていた版。
fn respond_touched(app: &mut AppData, device_id: u64, data: &[u8]) {
    respond_to(app, app.pk(), device_id, data, TOUCHED);
}

/// `SlotState::editor_touch`: エディタ窓へ入力が届いていない / 届いた。
const UNTOUCHED: u64 = 0;
const TOUCHED: u64 = 1;

/// [`respond`] の、宛先のタブを指定する版 (背景タブ宛の応答)。そのタブがいま待っている要求への応答。
fn respond_to(app: &mut AppData, project: ProjectKey, device_id: u64, data: &[u8], editor_touch: u64) {
    let request = app.with_project(project, |app| app.awaited_state_request()).expect("tab is open");
    respond_as(app, project, request, device_id, data, editor_touch);
}

/// 要求の番号を指定して応答する (待っていない番号 = 破棄した要求の遅れた応答)。
fn respond_as(app: &mut AppData, project: ProjectKey, request: u64, device_id: u64, data: &[u8], editor_touch: u64) {
    let entries = vec![SlotState { sound: 0, device_id, data: Some(data.to_vec()), controller_state: None, param_keys: vec![], ara_archive: None, error: None, unanswered: false, editor_touch, window_edits: Default::default() }];
    app.handle_event(AppEvent::Plugin(PluginEvent::AllPluginStates { project, request, entries }));
}

/// いま host へ出ている `RequestAllStates` の番号 (`msgs` の最後の要求)。
fn last_request(msgs: &[PluginCommand]) -> u64 {
    msgs.iter()
        .rev()
        .find_map(|m| match m {
            PluginCommand::RequestAllStates { request, .. } => Some(*request),
            _ => None,
        })
        .expect("a RequestAllStates was sent")
}

/// 楽器を 1 つ載せ、読み込みが確定した直後 (基準の state の要求が host へ出たところ) の app と device id。
fn plugin_just_loaded() -> (AppData, tokio::sync::mpsc::UnboundedReceiver<PluginCommand>, u64) {
    let (mut app, _audio_rx, mut plugin_rx, _d) = build_app();
    let track_id = app.cur.song_doc.song().tracks[0].id;
    select_track_single(&mut app, 0);
    app.handle_event(AppEvent::OpenPluginPicker { chain: None });
    app.handle_event(AppEvent::SelectPluginFromDb { id: "test.synth".into(), keep_open: false, open_gui: true });
    drain(&mut plugin_rx);
    let device_id = send_plugin_loaded(&mut app, track_id, 0, "test.synth", None);
    assert_eq!(requests(&drain(&mut plugin_rx)), 1, "読み込みが確定したら基準の state を取りに行く");
    (app, plugin_rx, device_id)
}

/// 保存してあったプロジェクトを開いた直後: 読み込みの後で host が返した state = `state`、未保存の印なし。
fn opened_project_with_plugin(
    state: &[u8],
) -> (AppData, tokio::sync::mpsc::UnboundedReceiver<PluginCommand>, u64) {
    let (mut app, plugin_rx, device_id) = plugin_just_loaded();
    respond(&mut app, device_id, state);
    app.cur.song_doc.mark_saved();
    (app, plugin_rx, device_id)
}

fn requests(msgs: &[PluginCommand]) -> usize {
    msgs.iter().filter(|m| matches!(m, PluginCommand::RequestAllStates { .. })).count()
}

/// host の報告: ユーザーが plugin の窓の中で中身を変えた。
fn plugin_edited(app: &mut AppData, device_id: u64) {
    app.handle_event(AppEvent::Plugin(PluginEvent::PluginStateChanged { device: app.dev(device_id) }));
}

/// 楽器を 1 つ載せ、`path` へ保存した直後 (未保存の印なし、plugin の state = `state`) の app と device id。
/// 保存が plugin から取った state が、閉じるときに比べる基準になる。
fn saved_project_with_plugin(
    path: &Path,
    state: &[u8],
) -> (AppData, tokio::sync::mpsc::UnboundedReceiver<PluginCommand>, u64) {
    let (mut app, _audio_rx, mut plugin_rx, _d) = build_app();
    load_instrument(&mut app);
    let device_id = app.cur.song_doc.song().tracks[0].plugins().next().expect("synth").id;
    app.cur.song_doc.file_path = Some(path.to_path_buf());
    app.handle_event(AppEvent::Save);
    respond(&mut app, device_id, state);
    assert!(path.exists() && !app.cur.song_doc.is_dirty(), "saved: {}", app.ui_ephemeral.status_message);
    drain(&mut plugin_rx);
    (app, plugin_rx, device_id)
}

#[test]
fn plugin_の窓での変更は未保存になり_保存の往復の間に来た報告は降ろさない() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, _plugin_rx, device_id) = saved_project_with_plugin(&dir.path().join("proj.daw"), &[1]);

    plugin_edited(&mut app, device_id);
    assert!(app.cur.song_doc.is_dirty());
    assert!(app.window_title().starts_with('*'), "{}", app.window_title());

    // 保存の state を取りに行っている間に、もう一度触った。応答の state にそれが入っている保証は無い。
    app.handle_event(AppEvent::Save);
    plugin_edited(&mut app, device_id);
    respond(&mut app, device_id, &[2]);
    assert!(app.cur.song_doc.is_dirty(), "要求を送った後の変更は、この保存では降ろさない");

    app.handle_event(AppEvent::Save);
    respond(&mut app, device_id, &[3]);
    assert!(!app.cur.song_doc.is_dirty(), "変更の後に取り直した保存で降りる");

    // plugin のツマミは undo で戻らないので、Song を保存時点へ戻しても未保存のまま。
    plugin_edited(&mut app, device_id);
    let track = app.cur.song_doc.song().tracks[0].id;
    app.handle_event(AppEvent::SetTrackVolume { track, amp: 0.5 });
    app.handle_event(AppEvent::Undo);
    assert!(app.cur.song_doc.is_dirty());
}

/// host が応答の直前に受け取らせた編集は、その保存に入る。受け取らせられなかった編集が残っていれば、保存しても未保存のまま。
#[test]
fn 保存の直前に受け取らせた編集は保存で降り_残った編集は降りない() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, _plugin_rx, device_id) = saved_project_with_plugin(&dir.path().join("proj.daw"), &[1]);
    for (window_edits, dirty) in [(WindowEdits::Taken, false), (WindowEdits::Left, true), (WindowEdits::Reported, false)] {
        app.handle_event(AppEvent::Save);
        let entry = SlotState { sound: 0, device_id, data: Some(vec![2]), controller_state: None, param_keys: vec![], ara_archive: None, error: None, unanswered: false, editor_touch: 0, window_edits };
        let (project, request) = (app.pk(), app.awaited_state_request());
        app.handle_event(AppEvent::Plugin(PluginEvent::AllPluginStates { project, request, entries: vec![entry] }));
        assert_eq!(app.cur.song_doc.is_dirty(), dirty, "{window_edits:?}");
    }
}

/// 「保存して閉じる」で設定を取れなければ、閉じずにやめる (同じ失敗を繰り返して保存し続けない)。
#[test]
fn 保存して閉じるは_設定を取れなければやめる() {
    let dir = tempfile::tempdir().unwrap();
    for (error, window_edits) in [(Some("失敗"), WindowEdits::Reported), (None, WindowEdits::Left)] {
        let (mut app, mut plugin_rx, device_id) = saved_project_with_plugin(&dir.path().join("proj.daw"), &[1]);
        plugin_edited(&mut app, device_id);
        app.handle_event(AppEvent::Quit(QuitRequest::USER));
        app.handle_event(AppEvent::DirtyGuardSave);
        assert_eq!(requests(&drain(&mut plugin_rx)), 1);
        let entry = SlotState { sound: 0, device_id, data: Some(vec![2]), controller_state: None, param_keys: vec![], ara_archive: None, error: error.map(Into::into), unanswered: false, editor_touch: 0, window_edits };
        let (project, request) = (app.pk(), app.awaited_state_request());
        app.handle_event(AppEvent::Plugin(PluginEvent::AllPluginStates { project, request, entries: vec![entry] }));
        assert_eq!(requests(&drain(&mut plugin_rx)), 0, "保存し直さない");
        assert!(app.cur.song_doc.is_dirty() && app.ui_ephemeral.guard_after_save.is_none());
        assert!(!app.shutdown.is_shutting_down());
        assert!(!app.ui_ephemeral.status_message.is_empty(), "閉じなかった理由を出す");
    }
}

/// 設定を取れなかった保存では、窓での変更が入ったとは言えない。触っていなければ、失敗しても未保存にしない。
#[test]
fn 設定を取れなかった保存は_窓での変更の印を降ろさない() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, _plugin_rx, device_id) = saved_project_with_plugin(&dir.path().join("proj.daw"), &[1]);
    for (edited, data) in [(false, None), (true, None), (true, Some(vec![2]))] {
        if edited {
            plugin_edited(&mut app, device_id);
        }
        app.handle_event(AppEvent::Save);
        let error = Some("失敗".into());
        let entry = SlotState { sound: 0, device_id, data, controller_state: None, param_keys: vec![], ara_archive: None, error, unanswered: false, editor_touch: 0, window_edits: Default::default() };
        let (project, request) = (app.pk(), app.awaited_state_request());
        app.handle_event(AppEvent::Plugin(PluginEvent::AllPluginStates { project, request, entries: vec![entry] }));
        assert_eq!(app.cur.song_doc.is_dirty(), edited);
    }
    app.handle_event(AppEvent::Save);
    respond(&mut app, device_id, &[3]);
    assert!(!app.cur.song_doc.is_dirty(), "取れたら降りる");
}

/// 応答を `(device, 失敗か, editor_touch)` で返す。
fn respond_with(app: &mut AppData, states: &[(u64, bool, u64)]) {
    let entries = states.iter().map(|&(device_id, failed, editor_touch)| SlotState {
        sound: 0,
        device_id,
        data: (!failed).then(|| vec![9]),
        controller_state: None,
        param_keys: vec![],
        ara_archive: None,
        error: failed.then(|| "失敗".into()),
        unanswered: false, editor_touch,
        window_edits: Default::default(),
    });
    let (project, request, entries) = (app.pk(), app.awaited_state_request(), entries.collect());
    app.handle_event(AppEvent::Plugin(PluginEvent::AllPluginStates { project, request, entries }));
}

/// `left` は窓での編集を受け取らせられず、`broken` は設定を返せなかった応答。
fn respond_left(app: &mut AppData, left: u64, broken: u64) {
    let state = |device_id, window_edits, error: Option<&str>| SlotState {
        sound: 0,
        device_id,
        data: error.is_none().then(|| vec![9]),
        controller_state: None,
        param_keys: vec![],
        ara_archive: None,
        error: error.map(Into::into),
        unanswered: false, editor_touch: 0,
        window_edits,
    };
    let entries = vec![state(left, WindowEdits::Left, None), state(broken, WindowEdits::Reported, Some("失敗"))];
    let (project, request) = (app.pk(), app.awaited_state_request());
    app.handle_event(AppEvent::Plugin(PluginEvent::AllPluginStates { project, request, entries }));
}

/// 設定を返せないプラグインが 1 つあっても、取れたプラグインの変更は保存で済む。止めるのは、変えたのに取れなかったときだけ。
#[test]
fn 設定を返せないプラグインがあっても_ほかのプラグインの変更は保存で済む() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, mut plugin_rx, good) = saved_project_with_plugin(&dir.path().join("proj.daw"), &[1]);
    let track_id = app.cur.song_doc.song().tracks[0].id;
    app.handle_event(AppEvent::OpenPluginPicker { chain: None });
    app.handle_event(AppEvent::SelectPluginFromDb { id: "test.synth".into(), keep_open: false, open_gui: true });
    let index = app.cur.song_doc.song().tracks[0].plugins().count() as u32 - 1;
    let broken = send_plugin_loaded(&mut app, track_id, index, "test.synth", None);
    assert_ne!(good, broken);
    respond_with(&mut app, &[(good, false, 0), (broken, true, 0)]);
    drain(&mut plugin_rx);

    plugin_edited(&mut app, good);
    app.handle_event(AppEvent::Save);
    respond_with(&mut app, &[(good, false, 0), (broken, true, 0)]);
    assert!(!app.cur.song_doc.is_dirty());

    plugin_edited(&mut app, good);
    plugin_edited(&mut app, broken);
    app.handle_event(AppEvent::Save);
    respond_with(&mut app, &[(good, false, 0), (broken, true, 0)]);
    assert!(app.cur.song_doc.plugin_edits.is_unsaved(broken) && !app.cur.song_doc.plugin_edits.is_unsaved(good));
    let status = &app.ui_ephemeral.status_message;
    assert!(status.contains("保存失敗 (1 件)") && !status.contains("もう一度"), "何度保存しても同じ: {status}");

    // 返せない物と、まだ受け取っていない物は、別の知らせで両方出す。
    plugin_edited(&mut app, good);
    app.handle_event(AppEvent::Save);
    respond_left(&mut app, good, broken);
    let status = &app.ui_ephemeral.status_message;
    assert!(status.contains("保存失敗 (1 件)") && status.contains("もう一度保存してください"), "{status}");
}

/// 変更を報告しないプラグインでも、触った後の設定を取れなければ、「保存して終了」で閉じずに残す。
#[test]
fn 保存して終了は_触った後の設定を取れなければ_報告が無くてもやめる() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, _plugin_rx, device_id) = saved_project_with_plugin(&dir.path().join("proj.daw"), &[1]);
    let track = app.cur.song_doc.song().tracks[0].id;
    app.handle_event(AppEvent::SetTrackVolume { track, amp: 0.5 });
    app.handle_event(AppEvent::Quit(QuitRequest::USER));
    app.handle_event(AppEvent::DirtyGuardSave);
    respond_with(&mut app, &[(device_id, true, TOUCHED)]);
    assert!(app.cur.song_doc.is_dirty() && !app.shutdown.is_shutting_down());
    assert!(app.ui_ephemeral.status_message.contains("保存失敗"), "{}", app.ui_ephemeral.status_message);
}

/// 自動保存で設定を取れなくても、同じ変更のためには取り直さず、知らせも 1 回。また触ったら、もう一度。
#[test]
fn autosave_が設定を取り直すのは_変更ごとに_1_回() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, mut plugin_rx, device_id) = saved_project_with_plugin(&dir.path().join("proj.daw"), &[1]);
    let mut autosave = |app: &mut AppData, answer: Option<bool>| {
        app.ui_ephemeral.status_message.clear();
        app.cur.song_doc.last_autosave = Instant::now().checked_sub(Duration::from_secs(61)).expect("uptime > 61s");
        app.maybe_autosave();
        assert_eq!(requests(&drain(&mut plugin_rx)), usize::from(answer.is_some()));
        if let Some(failed) = answer {
            respond_with(app, &[(device_id, failed, 0)]);
            assert_eq!(app.ui_ephemeral.status_message.contains("保存失敗"), failed);
        }
    };
    plugin_edited(&mut app, device_id);
    autosave(&mut app, Some(true));
    autosave(&mut app, None);
    assert!(app.cur.song_doc.is_dirty(), "未保存のまま");
    plugin_edited(&mut app, device_id);
    autosave(&mut app, Some(false));
    autosave(&mut app, None);
    daw_gui::autosave_writer::writer().wait_idle();
}

/// 一度も保存していない曲は、聞かずに持ち越して終わる。窓で変えた設定を取れなければ (host が答えないときも)、
/// 保存済みの曲と同じく聞く。
#[test]
fn 持ち越して終わるのは_窓で変えた設定を取れたときだけ() {
    // (窓での変更の報告, 応答。`None` = 答えない), 聞くか
    let cases = [
        ((true, Some((false, 0))), false),
        ((false, Some((true, 0))), false),
        ((true, Some((true, 0))), true),
        ((false, Some((true, TOUCHED))), true),
        ((true, None), true),
        ((false, None), true),
    ];
    for ((edited, answer), asks) in cases {
        let data = tempfile::tempdir().unwrap();
        let (mut app, _plugin_rx, device_id) = plugin_just_loaded();
        app.ui_prefs.app_dirs = Some(common::app_dirs::AppDirs::under(data.path().to_path_buf()));
        respond(&mut app, device_id, &[1]);
        if edited {
            plugin_edited(&mut app, device_id);
        }
        app.handle_event(AppEvent::Quit(QuitRequest::USER));
        match answer {
            Some((failed, touch)) => respond_with(&mut app, &[(device_id, failed, touch)]),
            None => app.poll_state_roundtrip_watchdog(Instant::now() + Duration::from_secs(120)),
        }
        let case = format!("{edited} {answer:?}: {}", app.ui_ephemeral.status_message);
        assert_eq!(app.shutdown.is_shutting_down(), !asks, "{case}");
        assert_eq!(app.ui_ephemeral.dirty_guard.is_some(), asks, "{case}");
        assert_eq!(app.ui_ephemeral.status_message.contains("持ち越せません"), asks, "{case}");
    }
    daw_gui::autosave_writer::writer().wait_idle();
}

/// 1 つ目のタブが未保存の Untitled (plugin 入り)、2 つ目が保存済みで変更のある曲。終了すると、1 つ目は持ち越すと決まり、
/// 2 つ目で聞かれている。
fn held_over_beside_an_asking_tab(data: &Path) -> (AppData, tokio::sync::mpsc::UnboundedReceiver<PluginCommand>, ProjectKey, u64) {
    let (mut app, plugin_rx, device_id) = plugin_just_loaded();
    app.ui_prefs.app_dirs = Some(common::app_dirs::AppDirs::under(data.to_path_buf()));
    respond(&mut app, device_id, &[1]);
    let first = app.pk();
    app.handle_event(AppEvent::Tab(TabEvent::New));
    app.cur.song_doc.file_path = Some(data.join("saved.daw"));
    app.edit_song(|song| song.bpm = 99.0);
    app.handle_event(AppEvent::Quit(QuitRequest::USER));
    respond_to(&mut app, first, device_id, &[2], UNTOUCHED);
    assert!(matches!(app.ui_ephemeral.dirty_guard, Some(DirtyGuardAction::Quit(_))) && app.pk() != first, "2 つ目で聞く");
    (app, plugin_rx, first, device_id)
}

/// 持ち越すと決めた後、ほかのタブの確認が出ている間に窓で変えた設定も、取り直してから終わる。
#[test]
fn 持ち越すと決めた後の窓での変更も_取り直してから終わる() {
    let data = tempfile::tempdir().unwrap();
    let (mut app, mut plugin_rx, first, device_id) = held_over_beside_an_asking_tab(data.path());
    drain(&mut plugin_rx);
    app.handle_event(AppEvent::Plugin(PluginEvent::PluginStateChanged { device: DeviceAddr::new(first, device_id) }));
    app.handle_event(AppEvent::DirtyGuardDiscard);
    assert!(!app.shutdown.is_shutting_down());
    assert_eq!(requests(&drain(&mut plugin_rx)), 1);
    respond_to(&mut app, first, device_id, &[3], UNTOUCHED);
    assert!(app.shutdown.is_shutting_down());
    let state = app.tab(first).unwrap().song_doc.song().tracks[0].plugins().next().unwrap().state.clone();
    assert_eq!(state.as_deref(), Some(&[3u8][..]));
}

/// 終了をやめたら、その後の自動保存の時間切れは、終了とは関係ない。
#[test]
fn 終了をやめた後の自動保存は_持ち越しの話をしない() {
    let data = tempfile::tempdir().unwrap();
    let (mut app, _plugin_rx, first, device_id) = held_over_beside_an_asking_tab(data.path());
    app.handle_event(AppEvent::DirtyGuardCancel);
    app.handle_event(AppEvent::Tab(TabEvent::Switch(first)));
    plugin_edited(&mut app, device_id);
    app.cur.song_doc.last_autosave = Instant::now().checked_sub(Duration::from_secs(61)).expect("uptime > 61s");
    app.maybe_autosave();
    app.poll_state_roundtrip_watchdog(Instant::now() + Duration::from_secs(120));
    assert!(!app.ui_ephemeral.status_message.contains("持ち越せません"), "{}", app.ui_ephemeral.status_message);
    daw_gui::autosave_writer::writer().wait_idle();
}

/// 設定を集めている間にまた変わったら、取れなかったとはみなさず、取り直す。変わり続けるなら、聞く。
#[test]
fn 終了の途中に変わった設定は取り直す() {
    for (changes, asks) in [(1, false), (10, true)] {
        let data = tempfile::tempdir().unwrap();
        let (mut app, _plugin_rx, device_id) = plugin_just_loaded();
        app.ui_prefs.app_dirs = Some(common::app_dirs::AppDirs::under(data.path().to_path_buf()));
        respond(&mut app, device_id, &[1]);
        app.handle_event(AppEvent::Quit(QuitRequest::USER));
        for _ in 0..changes {
            if app.awaited_state_request() == 0 {
                break;
            }
            plugin_edited(&mut app, device_id);
            respond(&mut app, device_id, &[2]);
        }
        if !asks {
            respond(&mut app, device_id, &[3]);
        }
        assert_eq!((app.shutdown.is_shutting_down(), app.ui_ephemeral.dirty_guard.is_some()), (!asks, asks), "{changes}");
    }
}

/// 自動保存のときにまだ受け取れていない編集は、次の回に取り直す (諦めるのは、返せないと答えた物だけ)。
#[test]
fn autosave_は受け取りの途中の編集を次の回に取り直す() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, mut plugin_rx, device_id) = saved_project_with_plugin(&dir.path().join("proj.daw"), &[1]);
    plugin_edited(&mut app, device_id);
    for _ in 0..2 {
        app.cur.song_doc.last_autosave = Instant::now().checked_sub(Duration::from_secs(61)).expect("uptime > 61s");
        app.maybe_autosave();
        assert_eq!(requests(&drain(&mut plugin_rx)), 1);
        respond_left(&mut app, device_id, 0);
    }
    daw_gui::autosave_writer::writer().wait_idle();
}

/// 作り直しで引き継げなかった設定は、プラグインの名前を出して知らせる。続けて起きたら並べる。
#[test]
fn 作り直しで設定を引き継げなければ知らせる() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, _plugin_rx, device_id) = saved_project_with_plugin(&dir.path().join("proj.daw"), &[1]);
    app.ui_ephemeral.status_message = "前の知らせ".into();
    for reason in ["理由 1", "理由 2"] {
        let device = app.dev(device_id);
        app.handle_event(AppEvent::Plugin(PluginEvent::PluginStateNotCarried { device, reason: reason.into() }));
    }
    let status = &app.ui_ephemeral.status_message;
    assert!(status.contains("理由 1") && status.contains("理由 2") && !status.contains("前の知らせ"), "{status}");
}

#[test]
fn 消した_device_宛ての遅れた報告は未保存にしない() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, _plugin_rx, device_id) = saved_project_with_plugin(&dir.path().join("proj.daw"), &[1]);
    plugin_edited(&mut app, device_id + 1000);
    assert!(!app.cur.song_doc.is_dirty());
}

#[test]
fn 触っていなければ_state_を取り直して黙って終了する() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, mut plugin_rx, device_id) = saved_project_with_plugin(&dir.path().join("proj.daw"), &[1]);

    app.handle_event(AppEvent::Quit(QuitRequest::USER));
    assert_eq!(requests(&drain(&mut plugin_rx)), 1, "閉じる前に state を取り直す");
    assert!(!app.shutdown.is_shutting_down() && app.ui_ephemeral.dirty_guard.is_none(), "応答までは何も決めない");

    respond(&mut app, device_id, &[1]);
    assert!(app.shutdown.is_shutting_down(), "基準と同じ → 確認なしで終了");
    assert!(app.ui_ephemeral.dirty_guard.is_none());
    assert_eq!(requests(&drain(&mut plugin_rx)), 0, "同じ終了の中で 2 度は比べない");
}

/// 触っていなくても取るたびに bytes が変わる plugin (末尾に未初期化の領域を書く / zip の時刻を含める):
/// エディタ窓へ入力が届いていなければ、bytes が違っても聞かない。
#[test]
fn 窓を触っていなければ_state_の_bytes_が違っても聞かない() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, _plugin_rx, device_id) = saved_project_with_plugin(&dir.path().join("proj.daw"), &[1]);

    app.handle_event(AppEvent::Quit(QuitRequest::USER));
    respond(&mut app, device_id, &[2]);
    assert!(app.shutdown.is_shutting_down(), "確認なしで終了");
    assert!(app.ui_ephemeral.dirty_guard.is_none());
}

/// 窓を触って保存した後は、その入力は保存した state に入っている。もう一度触るまで聞かない。
#[test]
fn 保存の前に窓を触っていても_保存の後で触っていなければ聞かない() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, _plugin_rx, device_id) = saved_project_with_plugin(&dir.path().join("proj.daw"), &[1]);
    let track = app.cur.song_doc.song().tracks[0].id;
    app.handle_event(AppEvent::SetTrackVolume { track, amp: 0.5 });
    app.handle_event(AppEvent::Save);
    respond_touched(&mut app, device_id, &[2]);
    assert!(!app.cur.song_doc.is_dirty(), "{}", app.ui_ephemeral.status_message);

    app.handle_event(AppEvent::Quit(QuitRequest::USER));
    respond_touched(&mut app, device_id, &[3]);
    assert!(app.shutdown.is_shutting_down(), "入力の印が保存のときと同じ → 聞かない");
}

#[test]
fn 報告の無い変更は閉じる前の比較で見つけて保存を聞く() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, mut plugin_rx, device_id) = saved_project_with_plugin(&dir.path().join("proj.daw"), &[1]);

    app.handle_event(AppEvent::Quit(QuitRequest::USER));
    respond_touched(&mut app, device_id, &[2]);
    assert!(app.cur.song_doc.is_dirty(), "基準と違う → 未保存");
    assert_eq!(app.ui_ephemeral.dirty_guard, Some(DirtyGuardAction::Quit(QuitRequest::USER)));
    assert!(!app.shutdown.is_shutting_down());

    // キャンセルして、もう一度閉じようとしたら (もう未保存なので) 比べずに聞く。
    app.handle_event(AppEvent::DirtyGuardCancel);
    drain(&mut plugin_rx);
    app.handle_event(AppEvent::Quit(QuitRequest::USER));
    assert_eq!(requests(&drain(&mut plugin_rx)), 0);
    assert_eq!(app.ui_ephemeral.dirty_guard, Some(DirtyGuardAction::Quit(QuitRequest::USER)));

    // 「保存せず終了」は聞き直さずに終わる (捨てた後でもう一度比べると、同じ差でまた聞くことになる)。
    app.handle_event(AppEvent::DirtyGuardDiscard);
    assert!(app.shutdown.is_shutting_down());
    assert_eq!(requests(&drain(&mut plugin_rx)), 0);
}

#[test]
fn 保存して終了は_取り直した_state_を書いて終わる() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("proj.daw");
    let (mut app, mut plugin_rx, device_id) = saved_project_with_plugin(&path, &[1]);

    app.handle_event(AppEvent::Quit(QuitRequest::USER));
    respond_touched(&mut app, device_id, &[2]);
    drain(&mut plugin_rx);
    app.handle_event(AppEvent::DirtyGuardSave);
    assert_eq!(requests(&drain(&mut plugin_rx)), 1, "保存の state の取り直し");
    respond_touched(&mut app, device_id, &[2]);
    assert!(app.shutdown.is_shutting_down(), "{}", app.ui_ephemeral.status_message);
    assert_eq!(requests(&drain(&mut plugin_rx)), 0, "保存した state をもう一度比べない");

    let saved = common::project::load_project(&path).expect("reload");
    let state = saved.song.tracks[0].plugins().next().expect("synth").state.clone();
    assert_eq!(state.as_deref(), Some(&[2u8][..]), "保存したファイルに変更後の state が入っている");
}

/// 保存していなくても比べられる: 基準は、読み込みが確定した直後に plugin から取った state。
#[test]
fn 開いた直後に取った_state_を基準に比べる() {
    let (mut app, mut plugin_rx, device_id) = opened_project_with_plugin(&[1]);
    app.handle_event(AppEvent::Quit(QuitRequest::USER));
    assert_eq!(requests(&drain(&mut plugin_rx)), 1);
    respond(&mut app, device_id, &[1]);
    assert!(app.shutdown.is_shutting_down(), "開いて、触らずに閉じる → 聞かない");

    let (mut app, _plugin_rx, device_id) = opened_project_with_plugin(&[1]);
    app.handle_event(AppEvent::Quit(QuitRequest::USER));
    respond_touched(&mut app, device_id, &[2]);
    assert_eq!(app.ui_ephemeral.dirty_guard, Some(DirtyGuardAction::Quit(QuitRequest::USER)));
}

/// 基準の応答が来ないまま往復を破棄したら、取り直す (取り直さないと、その plugin は次の保存まで比べられない)。
/// ユーザーが頼んだ操作ではないので「中止しました」とは出さない。
#[test]
fn 基準の応答が来なければ取り直す() {
    let (mut app, mut plugin_rx, device_id) = plugin_just_loaded();
    app.poll_state_roundtrip_watchdog(Instant::now() + Duration::from_secs(120));
    assert!(app.cur.pipc.pending_state_queue.is_empty());
    assert!(app.ui_ephemeral.status_message.is_empty(), "{}", app.ui_ephemeral.status_message);

    // 次の event の終わりで積み直す (何もしない event でよい)。
    app.handle_event(AppEvent::DirtyGuardCancel);
    assert_eq!(requests(&drain(&mut plugin_rx)), 1);
    respond(&mut app, device_id, &[1]);
    app.cur.song_doc.mark_saved();
    app.handle_event(AppEvent::Quit(QuitRequest::USER));
    assert_eq!(requests(&drain(&mut plugin_rx)), 1, "基準があるので、閉じる前に比べる");
}

#[test]
fn タブを閉じるときも比べ_違えばそのタブで聞く() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, _plugin_rx, device_id) = saved_project_with_plugin(&dir.path().join("proj.daw"), &[1]);
    let key = app.cur.key;

    app.handle_event(AppEvent::Tab(TabEvent::Close(key)));
    assert!(app.tab(key).is_some(), "応答までは閉じない");
    respond_touched(&mut app, device_id, &[2]);
    assert_eq!(app.ui_ephemeral.dirty_guard, Some(DirtyGuardAction::CloseTabs(vec![key])));
    assert!(app.tab(key).is_some());
}

/// 確認モーダルの「保存」「保存しない」はアクティブなタブに効く。比較を待つ間に別のタブへ移っていたら、
/// 閉じようとしたタブへ戻してから聞く (移った先のタブを保存 / 破棄して、元のタブを黙って閉じない)。
#[test]
fn 比較を待つ間に別のタブへ移っても_閉じようとしたタブについて聞く() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, _plugin_rx, device_id) = saved_project_with_plugin(&dir.path().join("proj.daw"), &[1]);
    let closing = app.cur.key;
    app.handle_event(AppEvent::Tab(TabEvent::New));
    let other = app.cur.key;
    assert_ne!(closing, other);

    app.handle_event(AppEvent::Tab(TabEvent::Close(closing)));
    app.handle_event(AppEvent::Tab(TabEvent::Switch(other)));
    assert_eq!(app.cur.key, other);
    respond_to(&mut app, closing, device_id, &[2], TOUCHED);
    assert_eq!(app.cur.key, closing, "閉じようとしたタブがアクティブ");
    assert_eq!(app.ui_ephemeral.dirty_guard, Some(DirtyGuardAction::CloseTabs(vec![closing])));

    app.handle_event(AppEvent::DirtyGuardDiscard);
    assert!(app.tab(closing).is_none() && app.tab(other).is_some());
}

/// host が応答しない: 確かめられなかったので未保存に倒して聞く。「保存せず終了」で必ず抜けられる。
#[test]
fn 比較の応答が来なければ未保存に倒して聞き_保存せず終了で抜けられる() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, _plugin_rx, _device_id) = saved_project_with_plugin(&dir.path().join("proj.daw"), &[1]);

    app.handle_event(AppEvent::Quit(QuitRequest::USER));
    app.poll_state_roundtrip_watchdog(Instant::now() + Duration::from_secs(120));
    assert!(app.cur.pipc.pending_state_queue.is_empty());
    assert!(!app.shutdown.is_shutting_down(), "黙って終了しない");
    assert_eq!(app.ui_ephemeral.dirty_guard, Some(DirtyGuardAction::Quit(QuitRequest::USER)));

    app.handle_event(AppEvent::DirtyGuardDiscard);
    assert!(app.shutdown.is_shutting_down());
}

/// 待ちきれずに破棄した要求の応答が後から届いても、次の要求 (ここでは「保存して終了」の保存) の応答として
/// 受けない。受けると、破棄から保存までの間に変わった中身 (device の増減も) が入っていない古い時点の state を
/// 保存して終了してしまう。
#[test]
fn 破棄した要求の遅れた応答を_次の保存の応答として受けない() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("proj.daw");
    let (mut app, mut plugin_rx, device_id) = saved_project_with_plugin(&path, &[1]);
    let project = app.pk();

    app.handle_event(AppEvent::Quit(QuitRequest::USER));
    let stale = last_request(&drain(&mut plugin_rx));
    app.poll_state_roundtrip_watchdog(Instant::now() + Duration::from_secs(120));
    app.handle_event(AppEvent::DirtyGuardSave);
    let current = last_request(&drain(&mut plugin_rx));
    assert_ne!(stale, current, "要求ごとに別の番号");

    respond_as(&mut app, project, stale, device_id, &[9], UNTOUCHED);
    assert!(!app.shutdown.is_shutting_down() && app.cur.song_doc.is_dirty(), "古い応答では保存しない");
    assert_eq!(app.cur.pipc.pending_state_queue.len(), 1, "保存はまだ応答を待っている");

    respond_as(&mut app, project, current, device_id, &[2], UNTOUCHED);
    assert!(app.shutdown.is_shutting_down(), "{}", app.ui_ephemeral.status_message);
    let saved = common::project::load_project(&path).expect("reload");
    let state = saved.song.tracks[0].plugins().next().expect("synth").state.clone();
    assert_eq!(state.as_deref(), Some(&[2u8][..]), "保存の要求に対する応答の state が入っている");
}

/// host が居ない (crash 後に respawn を断念): 取り直せないので比べずに終了する (保存もできない状態)。
#[test]
fn host_が居なければ比べずに終了する() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, _plugin_rx, _device_id) = saved_project_with_plugin(&dir.path().join("proj.daw"), &[1]);
    app.ipc.plugin_tx = None;
    app.handle_event(AppEvent::Quit(QuitRequest::USER));
    assert!(app.shutdown.is_shutting_down());
}

/// autosave は live の Song を書く。plugin の窓の中の変更は Song の blob にまだ無いので、先に取り直す。
#[test]
fn autosave_は報告された変更の_state_を取り直してから書く() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("proj.daw");
    let (mut app, mut plugin_rx, device_id) = saved_project_with_plugin(&path, &[1]);
    let sidecar = common::recovery::sidecar_for(&path);

    plugin_edited(&mut app, device_id);
    app.cur.song_doc.last_autosave = Instant::now().checked_sub(Duration::from_secs(61)).expect("uptime > 61s");
    app.maybe_autosave();
    app.maybe_autosave();
    assert_eq!(requests(&drain(&mut plugin_rx)), 1, "取り直しは 1 回だけ積む");
    // 書き出しは UI スレッドの外なので、書いていないことも書き終わりを待ってから確かめる。
    daw_gui::autosave_writer::writer().wait_idle();
    assert!(!sidecar.exists(), "取り直す前の state では書かない");

    respond(&mut app, device_id, &[7]);
    // 書き出しは UI スレッドの外 (`autosave_writer`)。書き終わるのを待ってから読む。
    daw_gui::autosave_writer::writer().wait_idle();
    let autosaved = common::project::load_project(&sidecar).expect("autosave written");
    let state = autosaved.song.tracks[0].plugins().next().expect("synth").state.clone();
    assert_eq!(state.as_deref(), Some(&[7u8][..]));
    assert!(app.cur.song_doc.is_dirty(), "autosave は未保存の印を降ろさない");
}

/// 開いているタブへ控えを復元すると、そのタブの plugin は降ろされる。窓の中の変更も、取り直してから控えに残す。
#[test]
fn 復元で置き換わる作業は_plugin_の_state_を取り直してから控えに残す() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("proj.daw");
    let (mut app, mut plugin_rx, device_id) = saved_project_with_plugin(&path, &[1]);
    let crashed = common::recovery::kept_sidecar_for(&path);
    let song = common::model::Song { bpm: 133.0, ..Default::default() };
    common::project::save(&crashed, &song).unwrap();
    app.ui_ephemeral.recovery_candidates = vec![crashed.clone()];
    plugin_edited(&mut app, device_id);

    app.handle_event(AppEvent::RecoveryRestore(crashed.clone()));
    app.handle_event(AppEvent::RecoveryRestore(crashed.clone()));
    assert_eq!(requests(&drain(&mut plugin_rx)), 1, "取り直しは 1 回だけ積む");
    assert!(app.cur.song_doc.song().bpm != 133.0 && app.ui_ephemeral.show_recovery_modal, "応答まで置き換えない");

    respond(&mut app, device_id, &[7]);
    assert_eq!(app.cur.song_doc.song().bpm, 133.0);
    let kept = app.ui_ephemeral.recovery_candidates.clone();
    assert_eq!(kept.len(), 1);
    let song = common::project::load_project(&kept[0]).expect("今の作業を残した").song;
    let state = song.tracks[0].plugins().next().expect("synth").state.clone();
    assert_eq!(state.as_deref(), Some(&[7u8][..]));
}

/// autosave の取り直しを待つ間に保存が済んだら、書かない (保存済みの文書に、ファイルより新しい autosave を
/// 残すと、次の起動で復元を聞かれる)。
#[test]
fn autosave_の取り直しの前に保存が済んだら書かない() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("proj.daw");
    let (mut app, _plugin_rx, device_id) = saved_project_with_plugin(&path, &[1]);
    let sidecar = common::recovery::sidecar_for(&path);

    plugin_edited(&mut app, device_id);
    app.handle_event(AppEvent::Save);
    app.cur.song_doc.last_autosave = Instant::now().checked_sub(Duration::from_secs(61)).expect("uptime > 61s");
    app.maybe_autosave();
    respond(&mut app, device_id, &[2]);
    assert!(!app.cur.song_doc.is_dirty(), "{}", app.ui_ephemeral.status_message);
    respond(&mut app, device_id, &[2]);
    assert!(app.cur.pipc.pending_state_queue.is_empty());
    daw_gui::autosave_writer::writer().wait_idle();
    assert!(!sidecar.exists());
}

/// 一度も保存していないプロジェクトは、終了のときに聞かずに次の起動へ持ち越す。plugin の窓の中の変更は
/// Song の blob にまだ無いので、持ち越しを書く前に取り直す。
#[test]
fn 未保存の_untitled_の終了は_plugin_の_state_を取り直してから持ち越す() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, mut plugin_rx, device_id) = plugin_just_loaded();
    respond(&mut app, device_id, &[1]);
    let dirs = common::app_dirs::AppDirs::under(dir.path());
    app.ui_prefs.app_dirs = Some(dirs.clone());
    plugin_edited(&mut app, device_id);
    drain(&mut plugin_rx);

    app.handle_event(AppEvent::Quit(QuitRequest::USER));
    assert_eq!(app.ui_ephemeral.dirty_guard, None, "保存するかは聞かない");
    assert!(!app.shutdown.is_shutting_down(), "state の応答を待つ");
    assert_eq!(requests(&drain(&mut plugin_rx)), 1);

    respond(&mut app, device_id, &[9]);
    assert!(app.shutdown.is_shutting_down());
    app.poll_shutdown();
    let held = common::recovery::recovery_path_for(&dirs.recovery_dir(), app.cur.song_doc.unsaved.id());
    let song = common::project::load_project(&held).expect("held over").song;
    assert_eq!(song.tracks[0].plugins().next().expect("synth").state.as_deref(), Some(&[9u8][..]));
    assert_eq!(common::recovery::take_held_over(&dirs.recovery_dir()), [app.cur.song_doc.unsaved.id()]);
}
