//! 履歴ジャンプ (undo / redo / 履歴リストの行) で plugin を host から降ろすときも、**降ろす前に最新の state を取り寄せる**
//! (`handler::history`)。取り寄せた state は live と履歴の全 Song に書き戻すので、次に同じ device を載せ直すどの経路
//! (redo / undo / 履歴ジャンプ / 再有効化) も回した後の値で載る。降ろす device の無いジャンプは同期のまま。
//!
//! ここが崩れると「有効に戻す → ツマミを回す → Ctrl+Z (無効へ) → 次に有効にすると回す前の音」になる。

use std::time::{Duration, Instant};

use common::protocol::{PluginCommand, PluginEvent, SlotState};

use daw_gui::app::{AppData, AppEvent};
use daw_gui::event_device::DeviceEvent;

use super::support::{answer_plugin_state_baseline, build_app, drain, fake_plugin_loaded, load_instrument};

/// plugin host の `RequestAllStates` 応答を模す (`device_id` の今の state = `data`)。
fn respond(app: &mut AppData, device_id: u64, data: &[u8]) {
    let entries = vec![SlotState { sound: 0, device_id, data: Some(data.to_vec()), controller_state: None, param_keys: vec![], ara_archive: None, error: None, unanswered: false, editor_touch: 0, window_edits: Default::default() }];
    app.handle_event(AppEvent::Plugin(PluginEvent::AllPluginStates { project: app.pk(), request: app.awaited_state_request(), entries }));
}

fn requests(msgs: &[PluginCommand]) -> usize {
    msgs.iter().filter(|m| matches!(m, PluginCommand::RequestAllStates { .. })).count()
}

fn removes(msgs: &[PluginCommand], device_id: u64) -> usize {
    msgs.iter()
        .filter(|m| matches!(m, PluginCommand::RemoveSlotPlugin { device } if device.device_id == device_id))
        .count()
}

fn loaded_states(msgs: &[PluginCommand], device_id: u64) -> Vec<Option<Vec<u8>>> {
    msgs.iter()
        .filter_map(|m| match m {
            PluginCommand::SetSlotPlugin { device, initial_state, .. } if device.device_id == device_id => {
                Some(initial_state.clone())
            }
            _ => None,
        })
        .collect()
}

/// track 0 に楽器を載せて `(track_id, device_id)`。
fn instrument(app: &mut AppData) -> (u32, u64) {
    load_instrument(app);
    let track = &app.cur.song_doc.song().tracks[0];
    (track.id, track.plugins().next().expect("synth").id)
}

fn set_volume(app: &mut AppData, amp: f32) {
    let track = app.cur.song_doc.song().tracks[0].id;
    app.handle_event(AppEvent::SetTrackVolume { track, amp });
}

#[test]
fn 有効に戻して回したツマミは_無効へ戻す_undo_で取り寄せられ_redo_と再有効化で載る() {
    let (mut app, _audio_rx, mut plugin_rx, _d) = build_app();
    let (track_id, device_id) = instrument(&mut app);
    app.handle_event(AppEvent::SetTracksEnabled { track_ids: vec![track_id], enabled: false });
    respond(&mut app, device_id, &[1]);
    app.handle_event(AppEvent::SetTracksEnabled { track_ids: vec![track_id], enabled: true });
    fake_plugin_loaded(&mut app, track_id, 0, "test.synth");
    drain(&mut plugin_rx);

    // ツマミを回した (host の state は [2]) → Ctrl+Z で無効へ戻る: 取り寄せてから降ろす。
    app.handle_event(AppEvent::Undo);
    let msgs = drain(&mut plugin_rx);
    assert_eq!((requests(&msgs), removes(&msgs, device_id)), (1, 0), "取り寄せる前に降ろさない: {msgs:?}");
    assert!(app.cur.song_doc.song().track_effectively_enabled(track_id), "取り寄せの間は反映しない");
    respond(&mut app, device_id, &[2]);
    assert!(!app.cur.song_doc.song().track_effectively_enabled(track_id));
    assert_eq!(removes(&drain(&mut plugin_rx), device_id), 1);

    // redo (有効へ) は降ろさないので即時、回した後の値で載る。
    app.handle_event(AppEvent::Redo);
    assert_eq!(loaded_states(&drain(&mut plugin_rx), device_id), vec![Some(vec![2])]);
    fake_plugin_loaded(&mut app, track_id, 0, "test.synth");

    // もう一度回して ([3]) 無効へ戻し、今度は undo した先で有効にし直す (新しい編集) — これも回した後の値で載る。
    app.handle_event(AppEvent::Undo);
    respond(&mut app, device_id, &[3]);
    drain(&mut plugin_rx);
    app.handle_event(AppEvent::SetTracksEnabled { track_ids: vec![track_id], enabled: true });
    assert_eq!(loaded_states(&drain(&mut plugin_rx), device_id), vec![Some(vec![3])]);
}

/// VST3 の画面側だけの設定も、音の設定と一緒に曲に入り、載せ直すときに戻る。取れなかったときは前の物を残す。
#[test]
fn 画面側の設定も曲に入って載せ直しに付いてくる() {
    let (mut app, _audio_rx, mut plugin_rx, _d) = build_app();
    let (track_id, device_id) = instrument(&mut app);
    for (controller_state, kept) in [(Some(vec![3]), Some(vec![3])), (None, Some(vec![3])), (Some(vec![]), None)] {
        app.handle_event(AppEvent::SetTracksEnabled { track_ids: vec![track_id], enabled: false });
        let entry = SlotState { sound: 0, device_id, data: Some(vec![1]), controller_state, param_keys: vec![], ara_archive: None, error: None, unanswered: false, editor_touch: 0, window_edits: Default::default() };
        let (project, request) = (app.pk(), app.awaited_state_request());
        app.handle_event(AppEvent::Plugin(PluginEvent::AllPluginStates { project, request, entries: vec![entry] }));
        drain(&mut plugin_rx);
        app.handle_event(AppEvent::SetTracksEnabled { track_ids: vec![track_id], enabled: true });
        let sent = drain(&mut plugin_rx);
        let loads: Vec<_> = sent.iter().filter_map(|m| match m {
            PluginCommand::SetSlotPlugin { initial_state, controller_state, .. } => Some((initial_state.clone(), controller_state.clone())),
            _ => None,
        }).collect();
        assert_eq!(loads, [(Some(vec![1]), kept)]);
        fake_plugin_loaded(&mut app, track_id, 0, "test.synth");
    }
}

/// param の番号と名前の対応も曲に入り、ファイルに残り、載せ直すときに host へ戻る。host が何も言わなければ、前の物を残す。
#[test]
fn param_の番号と名前の対応も曲に入って載せ直しに付いてくる() {
    let (mut app, _audio_rx, mut plugin_rx, _d) = build_app();
    let (track_id, device_id) = instrument(&mut app);
    let keys = vec![(4, "alpha".to_string()), (7, "beta".to_string())];
    for param_keys in [keys.clone(), vec![]] {
        app.handle_event(AppEvent::SetTracksEnabled { track_ids: vec![track_id], enabled: false });
        let entry = SlotState { sound: 0, device_id, data: Some(vec![1]), controller_state: None, param_keys, ara_archive: None, error: None, unanswered: false, editor_touch: 0, window_edits: Default::default() };
        let (project, request) = (app.pk(), app.awaited_state_request());
        app.handle_event(AppEvent::Plugin(PluginEvent::AllPluginStates { project, request, entries: vec![entry] }));
        let saved = serde_json::to_string(&app.cur.song_doc.plugin_by_id(device_id).unwrap()).unwrap();
        let reopened: common::model::PluginInstance = serde_json::from_str(&saved).unwrap();
        assert_eq!(*reopened.param_keys, *keys);
        drain(&mut plugin_rx);
        app.handle_event(AppEvent::SetTracksEnabled { track_ids: vec![track_id], enabled: true });
        let sent = drain(&mut plugin_rx);
        let loads: Vec<_> = sent.iter().filter_map(|m| match m {
            PluginCommand::SetSlotPlugin { param_keys, .. } => Some(param_keys.clone()),
            _ => None,
        }).collect();
        assert_eq!(loads, std::slice::from_ref(&keys));
        fake_plugin_loaded(&mut app, track_id, 0, "test.synth");
    }
}

/// 設定を戻せなかった (`SlotPluginLoaded`)。
fn load_without_state(app: &mut AppData, device_id: u64, generation: u64) {
    app.handle_event(AppEvent::Plugin(PluginEvent::SlotPluginLoaded {
        device: app.dev(device_id),
        token: common::protocol::InstanceToken(device_id),
        id: "test.synth".into(),
        name: "test.synth".into(),
        shmem_id: String::new(),
        state_load_error: Some("壊れている".into()),
        aux_output_count: 0,
        aux_input_count: 0,
        ports: None,
        generation,
    }));
}

/// 設定を戻せなかった plugin の保存は、曲の設定を残し、param の番号の対応だけを書く。
#[test]
fn 設定を戻せなかった_plugin_も_番号の対応は書く() {
    let (mut app, _audio_rx, _plugin_rx, _d) = build_app();
    let (track_id, device_id) = instrument(&mut app);
    let answer = |app: &mut AppData, data: u8, param_keys| {
        let entry = SlotState { sound: 0, device_id, data: Some(vec![data]), controller_state: None, param_keys, ara_archive: None, error: None, unanswered: false, editor_touch: 0, window_edits: Default::default() };
        let (project, request) = (app.pk(), app.awaited_state_request());
        app.handle_event(AppEvent::Plugin(PluginEvent::AllPluginStates { project, request, entries: vec![entry] }));
    };
    app.handle_event(AppEvent::SetTracksEnabled { track_ids: vec![track_id], enabled: false });
    answer(&mut app, 1, vec![]);
    app.handle_event(AppEvent::SetTracksEnabled { track_ids: vec![track_id], enabled: true });
    let generation = app.cur.pipc.pending_plugin_loads[&device_id].generation;
    load_without_state(&mut app, device_id, generation);
    let keys = vec![(3, "gain".to_string())];
    answer(&mut app, 9, keys.clone());
    let plugin = app.cur.song_doc.song().plugin_by_id(device_id).unwrap();
    assert_eq!((plugin.state.as_deref(), &*plugin.param_keys), (Some(&[1u8][..]), &*keys));
}

/// engine を起こし直すと、host は載ったままの plugin を読み込んだときの結果のまま言い直す。その後に直した設定は書き戻し、
/// 失敗の表示も出し直さない。
#[test]
fn 言い直しで_直した設定がまた書き戻されなくならない() {
    let (mut app, _audio_rx, mut plugin_rx, _d) = build_app();
    let (track_id, device_id) = instrument(&mut app);
    let respond_touched = |app: &mut AppData, data: u8| {
        let entry = SlotState { sound: 0, device_id, data: Some(vec![data]), controller_state: None, param_keys: vec![], ara_archive: None, error: None, unanswered: false, editor_touch: 7, window_edits: Default::default() };
        let (project, request) = (app.pk(), app.awaited_state_request());
        app.handle_event(AppEvent::Plugin(PluginEvent::AllPluginStates { project, request, entries: vec![entry] }));
    };
    app.handle_event(AppEvent::SetTracksEnabled { track_ids: vec![track_id], enabled: false });
    respond(&mut app, device_id, &[1]);
    app.handle_event(AppEvent::SetTracksEnabled { track_ids: vec![track_id], enabled: true });
    let generation = app.cur.pipc.pending_plugin_loads[&device_id].generation;
    load_without_state(&mut app, device_id, generation);
    // 窓で直した。
    respond_touched(&mut app, 2);
    app.ui_ephemeral.status_message.clear();

    app.restore_tabs_after_respawn(common::protocol::ChildKind::Audio);
    let generation = app.cur.pipc.pending_plugin_loads[&device_id].generation;
    load_without_state(&mut app, device_id, generation);
    assert!(!app.ui_ephemeral.status_message.contains("復元失敗"), "{}", app.ui_ephemeral.status_message);
    respond_touched(&mut app, 3);
    drain(&mut plugin_rx);
    let state = app.cur.song_doc.song().plugin_by_id(device_id).unwrap().state.clone();
    assert_eq!(state.as_deref(), Some(&[3][..]));
}

/// 一部だけ取れた設定 (LV2 のポートの値) は書き戻し、失敗も知らせる。
#[test]
fn 一部だけ取れた設定は書き戻して知らせる() {
    let (mut app, _audio_rx, _plugin_rx, _d) = build_app();
    let (track_id, device_id) = instrument(&mut app);
    for (data, expected) in [(Some(vec![5]), vec![5]), (None, vec![5])] {
        app.handle_event(AppEvent::SetTracksEnabled { track_ids: vec![track_id], enabled: false });
        let error = Some("unsupported".into());
        let entry = SlotState { sound: 0, device_id, data, controller_state: None, param_keys: vec![], ara_archive: None, error, unanswered: false, editor_touch: 0, window_edits: Default::default() };
        let (project, request) = (app.pk(), app.awaited_state_request());
        app.handle_event(AppEvent::Plugin(PluginEvent::AllPluginStates { project, request, entries: vec![entry] }));
        assert!(app.ui_ephemeral.status_message.contains("保存失敗"), "{}", app.ui_ephemeral.status_message);
        assert_eq!(app.cur.song_doc.song().plugin_by_id(device_id).unwrap().state.as_deref(), Some(&expected[..]));
        app.handle_event(AppEvent::SetTracksEnabled { track_ids: vec![track_id], enabled: true });
        fake_plugin_loaded(&mut app, track_id, 0, "test.synth");
    }
}

/// 読み込みで設定を戻せなかった plugin の中身は既定の値。ユーザーが触るまでは、それで曲の設定を上書きしない。
#[test]
fn 戻せなかった設定は_触るまで既定の値で上書きされない() {
    let (mut app, _audio_rx, mut plugin_rx, _d) = build_app();
    let (track_id, device_id) = instrument(&mut app);
    // `data` を持つ plugin を、トラックの無効化で降ろして載せ直す。host に渡した設定を返す。
    let reload = |app: &mut AppData, plugin_rx: &mut _, data: u8, editor_touch: u64| {
        app.handle_event(AppEvent::SetTracksEnabled { track_ids: vec![track_id], enabled: false });
        let entry = SlotState { sound: 0, device_id, data: Some(vec![data]), controller_state: None, param_keys: vec![], ara_archive: None, error: None, unanswered: false, editor_touch, window_edits: Default::default() };
        let (project, request) = (app.pk(), app.awaited_state_request());
        app.handle_event(AppEvent::Plugin(PluginEvent::AllPluginStates { project, request, entries: vec![entry] }));
        drain(plugin_rx);
        app.handle_event(AppEvent::SetTracksEnabled { track_ids: vec![track_id], enabled: true });
        loaded_states(&drain(plugin_rx), device_id)
    };
    let fail_to_restore = |app: &mut AppData| {
        load_without_state(app, device_id, app.cur.pipc.pending_plugin_loads[&device_id].generation);
        answer_plugin_state_baseline(app);
    };
    assert_eq!(reload(&mut app, &mut plugin_rx, 1, 0), [Some(vec![1])]);
    fail_to_restore(&mut app);
    assert_eq!(reload(&mut app, &mut plugin_rx, 0, 0), [Some(vec![1])], "既定の値は書き戻さない");
    fail_to_restore(&mut app);
    assert_eq!(reload(&mut app, &mut plugin_rx, 2, 7), [Some(vec![2])], "窓で触った後は書き戻す");
}

#[test]
fn 削除を戻して回したツマミは_redo_で取り寄せられ_次の_undo_で載る() {
    let (mut app, _audio_rx, mut plugin_rx, _d) = build_app();
    let (track_id, device_id) = instrument(&mut app);
    app.handle_event(AppEvent::Device(DeviceEvent::RemoveDevices { device_ids: vec![device_id] }));
    respond(&mut app, device_id, &[1]);
    drain(&mut plugin_rx);
    app.handle_event(AppEvent::Undo);
    assert_eq!(loaded_states(&drain(&mut plugin_rx), device_id), vec![Some(vec![1])], "載せる undo は即時");
    fake_plugin_loaded(&mut app, track_id, 0, "test.synth");
    drain(&mut plugin_rx);

    // ツマミを回した ([5]) → redo (削除) は取り寄せてから降ろす。
    app.handle_event(AppEvent::Redo);
    let msgs = drain(&mut plugin_rx);
    assert_eq!((requests(&msgs), removes(&msgs, device_id)), (1, 0), "{msgs:?}");
    assert!(app.cur.song_doc.song().plugin_by_id(device_id).is_some(), "取り寄せの間は反映しない");
    respond(&mut app, device_id, &[5]);
    assert!(app.cur.song_doc.song().plugin_by_id(device_id).is_none());
    assert_eq!(removes(&drain(&mut plugin_rx), device_id), 1);

    app.handle_event(AppEvent::Undo);
    assert_eq!(loaded_states(&drain(&mut plugin_rx), device_id), vec![Some(vec![5])]);
}

/// 履歴リストで plugin の無い state まで一気に戻り、途中の state (plugin を足した直後) へ進んでも、回した後の値で載る
/// (取り寄せた state は live だけでなく履歴の全 Song に書き戻す)。
#[test]
fn 履歴を跨いで戻り途中の_state_へ進んでも回した後の値で載る() {
    let (mut app, _audio_rx, mut plugin_rx, _d) = build_app();
    let before_plugin = app.cur.song_doc.history_current();
    let (track_id, device_id) = instrument(&mut app);
    let with_plugin = app.cur.song_doc.history_current();
    set_volume(&mut app, 0.5);
    drain(&mut plugin_rx);

    app.handle_event(AppEvent::JumpHistory(before_plugin));
    assert_eq!(app.cur.song_doc.history_current(), with_plugin + 1, "取り寄せの間は反映しない");
    respond(&mut app, device_id, &[4]);
    assert_eq!(app.cur.song_doc.history_current(), before_plugin);
    assert_eq!(removes(&drain(&mut plugin_rx), device_id), 1);

    app.handle_event(AppEvent::JumpHistory(with_plugin));
    assert_eq!(app.cur.song_doc.history_current(), with_plugin, "載せるジャンプは即時");
    assert_eq!(loaded_states(&drain(&mut plugin_rx), device_id), vec![Some(vec![4])]);
    let _ = track_id;
}

/// 取り寄せ待ちの間に来た undo は順番に処理する (取り寄せ → ジャンプ → 次の取り寄せ → ジャンプ)。
#[test]
fn 取り寄せ待ちの間の_undo_連打は順番に処理する() {
    let (mut app, _audio_rx, mut plugin_rx, _d) = build_app();
    let base_volume = app.cur.song_doc.song().tracks[0].volume;
    set_volume(&mut app, 0.25);
    let volume_step = app.cur.song_doc.history_current();
    let (_track_id, device_id) = instrument(&mut app);
    drain(&mut plugin_rx);

    app.handle_event(AppEvent::Undo);
    app.handle_event(AppEvent::Undo);
    assert_eq!(requests(&drain(&mut plugin_rx)), 1, "取り寄せ中は次を送らない");
    assert_eq!(app.cur.pipc.pending_state_queue.len(), 2);

    respond(&mut app, device_id, &[6]);
    let msgs = drain(&mut plugin_rx);
    assert_eq!(app.cur.song_doc.history_current(), volume_step, "1 回目の undo (plugin を外す) だけ");
    assert_eq!((removes(&msgs, device_id), requests(&msgs)), (1, 1), "2 回目の取り寄せを送る: {msgs:?}");
    assert_eq!(app.cur.song_doc.song().tracks[0].volume, 0.25);

    app.handle_event(AppEvent::Plugin(PluginEvent::AllPluginStates { project: app.pk(), request: app.awaited_state_request(), entries: Vec::new() }));
    assert_eq!(app.cur.song_doc.history_current(), volume_step - 1, "2 回目の undo (音量)");
    assert_eq!(app.cur.song_doc.song().tracks[0].volume, base_volume);
    assert!(app.cur.pipc.pending_state_queue.is_empty());
}

/// 取り寄せ待ちの間に入った編集 (往復を待たない編集はその場で入る) で、待っている undo の行き先はずれない:
/// 押した時点の「1 段前」へ動き、間に入った編集は redo 側に回る。
#[test]
fn 取り寄せ待ちの間に入った編集で_undo_の行き先はずれない() {
    let (mut app, _audio_rx, mut plugin_rx, _d) = build_app();
    let base_volume = app.cur.song_doc.song().tracks[0].volume;
    let before_plugin = app.cur.song_doc.history_current();
    let (_track_id, device_id) = instrument(&mut app);
    drain(&mut plugin_rx);

    app.handle_event(AppEvent::Undo);
    set_volume(&mut app, 0.5);
    assert_eq!(app.cur.song_doc.song().tracks[0].volume, 0.5, "待たない編集はその場で入る");
    respond(&mut app, device_id, &[8]);

    let doc = &app.cur.song_doc;
    assert_eq!(doc.history_current(), before_plugin, "押した時点の 1 段前 (plugin を足す前)");
    assert!(doc.song().plugin_by_id(device_id).is_none());
    assert_eq!(doc.song().tracks[0].volume, base_volume);
    assert_eq!(doc.history_labels().len(), before_plugin + 3, "間に入った編集は redo 側に残る");
}

/// 往復待ちの削除の後に来た undo は、削除が済んでから動く = 削除を戻す (先に動くとその前の操作が戻る)。
#[test]
fn 往復待ちの削除の後に来た_undo_は削除を戻す() {
    let (mut app, _audio_rx, mut plugin_rx, _d) = build_app();
    set_volume(&mut app, 0.25);
    let (_track_id, device_id) = instrument(&mut app);
    drain(&mut plugin_rx);

    app.handle_event(AppEvent::Device(DeviceEvent::RemoveDevices { device_ids: vec![device_id] }));
    app.handle_event(AppEvent::Undo);
    assert_eq!(app.cur.pipc.pending_state_queue.len(), 2, "undo は削除の後ろに並ぶ");
    assert_eq!(app.cur.song_doc.song().tracks[0].volume, 0.25, "並んでいる間は何も戻さない");

    respond(&mut app, device_id, &[7]);
    assert!(app.cur.song_doc.song().plugin_by_id(device_id).is_none(), "削除が先");
    // undo の取り寄せ (降ろした device はもう host に居ないので state は来ない)。
    app.handle_event(AppEvent::Plugin(PluginEvent::AllPluginStates { project: app.pk(), request: app.awaited_state_request(), entries: Vec::new() }));
    let restored = app.cur.song_doc.song().plugin_by_id(device_id).expect("undo で削除が戻る");
    assert_eq!(restored.state.as_deref(), Some(&[7_u8][..]));
    assert_eq!(app.cur.song_doc.song().tracks[0].volume, 0.25, "その前の操作は戻らない");
    assert_eq!(loaded_states(&drain(&mut plugin_rx), device_id), vec![Some(vec![7])]);
}

/// 往復待ちの削除の後ろに並んだ undo も、**自分の取り寄せを始めた時点**で行き先が決まる: その取り寄せを待つ間に入った
/// 編集では「1 段前」がずれず、削除を戻す (ずれると、間に入った編集が戻って削除は戻らない)。
#[test]
fn 並んだ_undo_も自分の取り寄せの間に入った編集で行き先はずれない() {
    let (mut app, _audio_rx, mut plugin_rx, _d) = build_app();
    let base_volume = app.cur.song_doc.song().tracks[0].volume;
    let (_track_id, device_id) = instrument(&mut app);
    drain(&mut plugin_rx);

    app.handle_event(AppEvent::Device(DeviceEvent::RemoveDevices { device_ids: vec![device_id] }));
    app.handle_event(AppEvent::Undo);
    drain(&mut plugin_rx);
    respond(&mut app, device_id, &[7]);
    assert!(app.cur.song_doc.song().plugin_by_id(device_id).is_none(), "削除が先");
    assert_eq!(requests(&drain(&mut plugin_rx)), 1, "undo の取り寄せが始まった");
    set_volume(&mut app, 0.5);
    app.handle_event(AppEvent::Plugin(PluginEvent::AllPluginStates { project: app.pk(), request: app.awaited_state_request(), entries: Vec::new() }));

    let restored = app.cur.song_doc.song().plugin_by_id(device_id).expect("undo は削除を戻す");
    assert_eq!(restored.state.as_deref(), Some(&[7_u8][..]));
    assert_eq!(app.cur.song_doc.song().tracks[0].volume, base_volume, "間に入った編集は redo 側に残る");
    assert!(app.cur.song_doc.can_redo());
}

/// 往復待ちの削除の後ろに並んだ redo は、削除が redo 側を捨てたので行き先が無い: 取り寄せを始めずに待ち行列から外れ、
/// 後の操作を塞がない。
#[test]
fn 並んだ_redo_の行き先が消えたら往復せずに外れる() {
    let (mut app, _audio_rx, mut plugin_rx, _d) = build_app();
    let (_track_id, device_id) = instrument(&mut app);
    set_volume(&mut app, 0.25);
    app.handle_event(AppEvent::Undo);
    assert!(app.cur.song_doc.can_redo());
    drain(&mut plugin_rx);

    app.handle_event(AppEvent::Device(DeviceEvent::RemoveDevices { device_ids: vec![device_id] }));
    app.handle_event(AppEvent::Redo);
    drain(&mut plugin_rx);
    respond(&mut app, device_id, &[3]);
    assert!(app.cur.song_doc.song().plugin_by_id(device_id).is_none());
    assert_eq!(requests(&drain(&mut plugin_rx)), 0, "行き先の無い redo は取り寄せない");
    assert!(app.cur.pipc.pending_state_queue.is_empty());
    assert!(!app.cur.song_doc.can_redo());
}

/// 降ろす device の無い undo は往復を挟まず即時。
#[test]
fn 降ろす_device_の無い_undo_は同期のまま() {
    let (mut app, _audio_rx, mut plugin_rx, _d) = build_app();
    instrument(&mut app);
    let before = app.cur.song_doc.song().tracks[0].volume;
    set_volume(&mut app, 0.25);
    drain(&mut plugin_rx);

    app.handle_event(AppEvent::Undo);
    assert_eq!(app.cur.song_doc.song().tracks[0].volume, before);
    assert_eq!(requests(&drain(&mut plugin_rx)), 0);
    assert!(app.cur.pipc.pending_state_queue.is_empty());
}

/// 取り寄せが終わらない (host の hang) と、往復待ちの編集と同じくジャンプは適用しない (state を取れないまま降ろさない)。
#[test]
fn 取り寄せが終わらなければ_undo_は適用しない() {
    let (mut app, _audio_rx, mut plugin_rx, _d) = build_app();
    let (_track_id, device_id) = instrument(&mut app);
    let current = app.cur.song_doc.history_current();
    drain(&mut plugin_rx);

    app.handle_event(AppEvent::Undo);
    app.poll_state_roundtrip_watchdog(Instant::now() + Duration::from_secs(120));
    assert!(app.cur.pipc.pending_state_queue.is_empty());
    assert_eq!(app.cur.song_doc.history_current(), current, "undo は適用しない");
    assert!(app.cur.song_doc.song().plugin_by_id(device_id).is_some());
    assert_eq!(removes(&drain(&mut plugin_rx), device_id), 0);
}

/// クリップの bounce を 1 本走らせている状態にする (engine の offline render を占有 = Song の凍結中)。
pub fn start_bounce(app: &mut AppData) {
    use common::model::{AudioContent, Clip, ClipContent, ClipKey};
    let track_id = app.cur.song_doc.song().tracks[0].id;
    app.cur.pipc.pending_clip_fx_bounce = Some(daw_gui::handler::bounce_batch::PendingClipFxBounce {
        source: ClipKey { track_id, clip_id: 0 },
        clip: Clip::default(),
        content: ClipContent::Audio(AudioContent::default()),
        clip_name: String::new(),
        out_path: std::path::PathBuf::new(),
        source_path: common::model::AudioSourcePath::Generated { id: 1 },
        after_instrument: false,
    });
}

/// bounce / 焼き込み / 書き出しの間は、編集と同じく履歴ジャンプも Song を動かさない (動かすと frame flush が render 中の
/// song を差し替える)。取り寄せを待っていたジャンプも、待つ間に始まった bounce の最中に届いたら動かさない。
#[test]
fn bounce_の間は_undo_も_song_を動かさない() {
    let (mut app, _audio_rx, mut plugin_rx, _d) = build_app();
    let (_track_id, device_id) = instrument(&mut app);
    set_volume(&mut app, 0.25);
    drain(&mut plugin_rx);
    let current = app.cur.song_doc.history_current();

    start_bounce(&mut app);
    app.handle_event(AppEvent::Undo);
    assert_eq!(app.cur.song_doc.history_current(), current, "bounce の間の undo は拒否");
    assert_eq!(app.cur.song_doc.song().tracks[0].volume, 0.25);
    assert_eq!(app.ui_ephemeral.status_message, "書き出し中は編集できません");
    app.cur.pipc.pending_clip_fx_bounce = None;

    // 音量を戻す undo (即時) の次は plugin を降ろす undo: 取り寄せを待つ間に bounce が始まる。
    app.handle_event(AppEvent::Undo);
    app.handle_event(AppEvent::Undo);
    assert_eq!(requests(&drain(&mut plugin_rx)), 1);
    start_bounce(&mut app);
    respond(&mut app, device_id, &[9]);
    assert_eq!(app.cur.song_doc.history_current(), current - 1, "bounce の最中に届いたジャンプは動かさない");
    assert!(app.cur.song_doc.song().plugin_by_id(device_id).is_some());
    assert_eq!(removes(&drain(&mut plugin_rx), device_id), 0);
}
