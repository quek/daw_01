//! plugin host がプラグインの呼び出しから戻らないとき (`handler::stuck_plugin`)。保存と終了は `last_settings`、本物の host では
//! `tests/launch/odd_plugins.rs`。

use common::model::PluginInstance;
use common::protocol::{AudioEvent, ChildKind, InstanceToken, PluginCommand, PluginEvent};
use daw_gui::app::{AppData, AppEvent};
use daw_gui::event_device::DeviceEvent;
use daw_gui::event_tabs::TabEvent;
use tokio::sync::mpsc::UnboundedReceiver;

use super::support::{build_app, drain, select_track_single, send_plugin_loaded};

/// 同じトラックに 2 つ載せて、読み終える。
fn two_plugins() -> (AppData, UnboundedReceiver<PluginCommand>, [PluginInstance; 2]) {
    let (mut app, _audio, mut rx, _d) = build_app();
    let track = app.cur.song_doc.song().tracks[0].id;
    select_track_single(&mut app, 0);
    for id in ["test.synth", "test.fx"] {
        app.handle_event(AppEvent::OpenPluginPicker { chain: None });
        app.handle_event(AppEvent::SelectPluginFromDb { id: id.into(), keep_open: false, open_gui: false });
    }
    let plugins: Vec<PluginInstance> = app.cur.song_doc.song().all_plugins().cloned().collect();
    for (index, p) in plugins.iter().enumerate() {
        send_plugin_loaded(&mut app, track, index as u32, &p.plugin_id, None);
    }
    drain(&mut rx);
    (app, rx, plugins.try_into().expect("2 つ"))
}

fn loads(rx: &mut UnboundedReceiver<PluginCommand>) -> Vec<u64> {
    drain(rx).into_iter().filter_map(|m| if let PluginCommand::SetSlotPlugin { device, .. } = m { Some(device.device_id) } else { None }).collect()
}

fn stuck(app: &mut AppData, device_id: Option<u64>) {
    let device = device_id.map(|id| app.dev(id));
    app.handle_event(AppEvent::Plugin(PluginEvent::PluginHostStuck { device }));
}

#[test]
fn 固まった物だけを知らせ_戻れば消える() {
    let (mut app, mut rx, [a, b]) = two_plugins();
    app.ui_ephemeral.status_message = "前からの知らせ".into();
    stuck(&mut app, Some(a.id));
    let name = "Test Synth";
    assert!(app.ui_ephemeral.status_message.starts_with(&format!("{name} が応答していません")), "{}", app.ui_ephemeral.status_message);
    assert!(app.plugin_trouble(&a).is_some() && app.plugin_trouble(&b).is_none());
    assert!(app.ipc.plugin_tx.is_some() && loads(&mut rx).is_empty(), "勝手に起こし直さない");
    app.handle_event(AppEvent::Plugin(PluginEvent::PluginHostBack));
    assert_eq!(app.ui_ephemeral.status_message, "");
    assert!(app.plugin_trouble(&a).is_none());

    // どれか分からなければ、どの行からでも起こし直せる。
    stuck(&mut app, None);
    assert!(app.ui_ephemeral.status_message.starts_with("プラグイン が応答していません"));
    assert!(app.plugin_trouble(&a).is_some() && app.plugin_trouble(&b).is_some());
}

/// 固まったのが別のタブの物でも、名前を出し、そのタブの行だけに出す。
#[test]
fn 別のタブのプラグインが固まる() {
    let (mut app, _rx, [a, _]) = two_plugins();
    let device = app.dev(a.id);
    app.handle_event(AppEvent::Tab(TabEvent::New));
    app.handle_event(AppEvent::Plugin(PluginEvent::PluginHostStuck { device: Some(device) }));
    assert!(app.ui_ephemeral.status_message.starts_with("Test Synth (「Untitled」) が応答していません"), "{}", app.ui_ephemeral.status_message);
    assert!(app.plugin_trouble(&a).is_none(), "同じ番号でも、このタブの物ではない");
    app.handle_event(AppEvent::Tab(TabEvent::Switch(device.project)));
    assert!(app.plugin_trouble(&a).is_some());
}

/// 固まった物の行が無くなるか押せなくなったら、残りの行から起こし直せる。
#[test]
fn 消したか無効にした物が固まっても_ほかの行から起こし直せる() {
    for remove in [true, false] {
        let (mut app, _rx, [a, b]) = two_plugins();
        app.edit_song(|song| {
            let mut track = song.tracks[0].clone();
            track.id = song.ids.next_track_id;
            song.ids.next_track_id += 1;
            track.devices = song.tracks[0].devices.extract_if(.., |d| d.id() == a.id).collect();
            track.enabled = false;
            if !remove {
                song.tracks.push(track);
            }
        });
        stuck(&mut app, Some(a.id));
        assert!(app.plugin_trouble(&a).is_none() && app.plugin_trouble(&b).is_some(), "remove: {remove}");
        app.activity.plugin_host_active = true;
        app.handle_event(AppEvent::Device(DeviceEvent::ReloadDevice { device_id: b.id }));
        assert!(app.ipc.plugin_tx.is_none() && !app.activity.plugin_host_active);
        assert!(!app.ui_ephemeral.status_message.contains("読み込んでいません"), "{}", app.ui_ephemeral.status_message);
    }
}

/// 「再読込」は host ごと起こし直し、固まった物は、もう一度押すまで読まない。
#[test]
fn 再読込は固まった物のほかを戻す() {
    let (mut app, _rx, [a, b]) = two_plugins();
    stuck(&mut app, Some(a.id));
    app.handle_event(AppEvent::Device(DeviceEvent::ReloadDevice { device_id: a.id }));
    assert!(app.ipc.plugin_tx.is_none());
    let name = "Test Synth";
    assert!(app.ui_ephemeral.status_message.contains(&format!("{name} は読み込んでいません")), "{}", app.ui_ephemeral.status_message);

    // テストには起こし直す相手が居ないので、起きた後の形だけを作る。
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    app.ipc.plugin_tx = Some(tx);
    app.restore_tabs_after_respawn(ChildKind::PluginHost);
    assert_eq!(loads(&mut rx), [b.id]);
    assert!(app.plugin_trouble(&a).is_some() && app.plugin_trouble(&b).is_none());

    // 起こし直す前の host についての知らせが後から届いても、起こし直した host が落ちても、まだ読まない。
    let late = |app: &mut AppData, id| {
        let (device, token) = (app.dev(id), InstanceToken(id));
        app.handle_event(AppEvent::Audio(AudioEvent::PluginUnresponsive { device, token }));
    };
    late(&mut app, a.id);
    late(&mut app, b.id);
    assert!(app.plugin_trouble(&b).is_none(), "読み直している物を、前の host の知らせで止まったことにしない");
    assert!(app.ui_ephemeral.status_message.contains("読み込んでいません"), "{}", app.ui_ephemeral.status_message);
    app.handle_event(AppEvent::Plugin(PluginEvent::ChildDisconnected));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    app.ipc.plugin_tx = Some(tx);
    app.restore_tabs_after_respawn(ChildKind::PluginHost);
    assert_eq!(loads(&mut rx), [b.id]);

    app.handle_event(AppEvent::Device(DeviceEvent::ReloadDevice { device_id: a.id }));
    assert_eq!(loads(&mut rx), [a.id]);
    assert!(app.ipc.plugin_tx.is_some() && app.plugin_trouble(&a).is_none());
}
