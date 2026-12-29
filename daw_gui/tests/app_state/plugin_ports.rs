//! 載っている plugin が音の口を増減したとき (`PluginPortsChanged`)、曲の写しが付いていき、配線は残る。サイドチェインの
//! 配線は host へ伝わる。

use common::model::TapSource;
use common::port_config::PluginPorts;
use common::protocol::{AudioCommand, InstanceToken, PluginCommand, PluginEvent};

use daw_gui::app::{AppData, AppEvent};
use daw_gui::event_device::DeviceEvent;

use super::history_plugin_state::start_bounce;
use super::support::{add_track_with_plugin, build_app, drain, load_instrument, select_track_single};

/// 口の数は `outputs` (パラアウトの数)。
fn say(app: &mut AppData, device_id: u64, outputs: u8) {
    let ports = PluginPorts { aux_output_count: outputs, aux_input_count: 0, config: None };
    app.handle_event(AppEvent::Plugin(PluginEvent::PluginPortsChanged { device: app.dev(device_id), ports }));
}

fn outputs(app: &AppData, device_id: u64) -> u8 {
    app.cur.song_doc.song().plugin_by_id(device_id).unwrap().aux_output_count
}

/// 開いた出力のパネルの、口ごとの宛先。
fn routes(app: &AppData, device_id: u64) -> Option<Vec<Option<u32>>> {
    app.aux_out_entry(device_id).map(|e| e.routes)
}

#[test]
fn 減った口の配線は残り_口が戻ればまた繋がる() {
    let (mut app, mut audio_rx, _plugin_rx, _d) = build_app();
    load_instrument(&mut app);
    let device_id = app.cur.song_doc.song().tracks[0].plugins().next().unwrap().id;
    app.cur.song_doc.mark_saved();
    app.flush_song_sync();
    drain(&mut audio_rx);

    say(&mut app, device_id, 3);
    assert_eq!(outputs(&app, device_id), 3);
    assert!(!app.cur.song_doc.is_dirty(), "plugin が決める値なので、ユーザーの変更ではない");
    app.flush_song_sync();
    let sent = drain(&mut audio_rx).into_iter().find_map(|c| if let AudioCommand::LoadSong { song, .. } = c { Some(song) } else { None });
    assert_eq!(sent.expect("engine へ送り直す").plugin_by_id(device_id).unwrap().aux_output_count, 3);

    app.handle_event(AppEvent::Device(DeviceEvent::ExplodeParallelOut { device_id }));
    let wired = routes(&app, device_id).unwrap();
    assert_eq!(wired.iter().flatten().count(), 3);

    say(&mut app, device_id, 2);
    assert_eq!(routes(&app, device_id).unwrap(), wired[..2]);
    // 無い口の配線は、[展開] をもう一度押しても消えない。
    app.handle_event(AppEvent::Device(DeviceEvent::ExplodeParallelOut { device_id }));
    say(&mut app, device_id, 3);
    assert_eq!(routes(&app, device_id).unwrap(), wired);

    // 数が変わる前へ戻しても、いまの plugin の口のまま。
    say(&mut app, device_id, 2);
    app.handle_event(AppEvent::Undo);
    assert_eq!(routes(&app, device_id).unwrap(), [None, None]);
}

#[test]
fn 描いている間に届いた口の変化は_描き終えてから写す() {
    let (mut app, _audio_rx, _plugin_rx, _d) = build_app();
    load_instrument(&mut app);
    let device_id = app.cur.song_doc.song().tracks[0].plugins().next().unwrap().id;
    start_bounce(&mut app);
    say(&mut app, device_id, 3);
    assert_eq!(outputs(&app, device_id), 0);
    app.cur.pipc.pending_clip_fx_bounce = None;
    app.handle_event(AppEvent::Plugin(PluginEvent::HostWindowsActive(false)));
    assert_eq!(outputs(&app, device_id), 3);
}

/// サイドチェインの配線は、変わったときと、載せ直すときに host へ伝わる。
#[test]
fn サイドチェインの配線を_host_へ伝える() {
    let (mut app, _audio_rx, mut plugin_rx, _d) = build_app();
    let (source, _) = add_track_with_plugin(&mut app, "Kick", "test.synth");
    let (track_id, device_id) = add_track_with_plugin(&mut app, "Bass", "test.synth");
    app.flush_song_sync();
    drain(&mut plugin_rx);
    let mut told = |app: &mut AppData| {
        app.flush_song_sync();
        let sent = drain(&mut plugin_rx).into_iter().filter_map(|c| match c {
            PluginCommand::SetWiredInputs { device, wired } => Some((device.device_id, wired, "変わった")),
            PluginCommand::SetSlotPlugin { device, wired_inputs, .. } => Some((device.device_id, wired_inputs, "載せる")),
            _ => None,
        });
        sent.collect::<Vec<_>>()
    };
    let wire = |app: &mut AppData, source| app.handle_event(AppEvent::Device(DeviceEvent::SetSidechainSource { device_id, port: 1, source }));

    wire(&mut app, Some(TapSource::Track(source)));
    assert_eq!(told(&mut app), [(device_id, 2, "変わった")]);
    app.handle_event(AppEvent::SetTrackVolume { track: track_id, amp: 0.5 });
    assert_eq!(told(&mut app), []);
    app.handle_event(AppEvent::Undo);
    app.handle_event(AppEvent::Undo);
    assert_eq!(told(&mut app), [(device_id, 0, "変わった")]);
    app.handle_event(AppEvent::Redo);
    assert_eq!(told(&mut app), [(device_id, 2, "変わった")]);

    app.handle_event(AppEvent::SetTracksEnabled { track_ids: vec![track_id], enabled: false });
    answer_states(&mut app);
    told(&mut app);
    app.handle_event(AppEvent::SetTracksEnabled { track_ids: vec![track_id], enabled: true });
    assert_eq!(told(&mut app), [(device_id, 2, "載せる")]);
}

fn answer_states(app: &mut AppData) {
    let (project, request) = (app.pk(), app.awaited_state_request());
    app.handle_event(AppEvent::Plugin(PluginEvent::AllPluginStates { project, request, entries: Vec::new() }));
}

/// 頼んでいる読み込みに、口の数を付けて答える。
fn load_with_ports(app: &mut AppData, device_id: u64, ports: PluginPorts) {
    let generation = app.cur.pipc.pending_plugin_loads[&device_id].generation;
    app.handle_event(AppEvent::Plugin(PluginEvent::SlotPluginLoaded {
        device: app.dev(device_id),
        token: InstanceToken(device_id),
        id: "test.synth".into(),
        name: "test.synth".into(),
        shmem_id: String::new(),
        state_load_error: None,
        aux_output_count: ports.aux_output_count,
        aux_input_count: ports.aux_input_count,
        ports: ports.config,
        generation,
    }));
}

/// 前の版は口を違う数で書いていた。開いただけでは `*` を付けず、読み込みに載せる配線は、開いた曲の物。
#[test]
fn 開いた曲の口は_未保存にせずに数え直し_配線は初めから載せる() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("song.daw");
    let (mut app, _audio_rx, _plugin_rx, _d) = build_app();
    let (source, _) = add_track_with_plugin(&mut app, "Kick", "test.synth");
    let (_, device_id) = add_track_with_plugin(&mut app, "Bass", "test.synth");
    app.handle_event(AppEvent::Device(DeviceEvent::SetSidechainSource { device_id, port: 0, source: Some(TapSource::Track(source)) }));
    common::project::save(&path, app.cur.song_doc.song()).unwrap();

    let (mut app, _audio_rx, mut plugin_rx, _d) = build_app();
    app.handle_event(AppEvent::OpenRecent(path));
    app.flush_song_sync();
    let sent = drain(&mut plugin_rx);
    let wired = sent.iter().filter_map(|c| match c {
        PluginCommand::SetSlotPlugin { device, wired_inputs, .. } if device.device_id == device_id => Some(*wired_inputs),
        PluginCommand::SetWiredInputs { .. } => panic!("読み込みの後で言い直した"),
        _ => None,
    });
    assert_eq!(wired.collect::<Vec<_>>(), [1]);

    let before = app.cur.song_doc.is_dirty();
    load_with_ports(&mut app, device_id, PluginPorts { aux_output_count: 0, aux_input_count: 1, config: None });
    assert_eq!(app.cur.song_doc.song().plugin_by_id(device_id).unwrap().aux_input_count, 1);
    assert_eq!((before, app.cur.song_doc.is_dirty()), (false, false));
}

#[test]
fn 読み込み中の編集を取り消しても_口は消えない() {
    let (mut app, _audio_rx, _plugin_rx, _d) = build_app();
    select_track_single(&mut app, 0);
    app.handle_event(AppEvent::OpenPluginPicker { chain: None });
    app.handle_event(AppEvent::SelectPluginFromDb { id: "test.synth".into(), keep_open: false, open_gui: false });
    let track = &app.cur.song_doc.song().tracks[0];
    let (track, device_id) = (track.id, track.plugins().next().unwrap().id);
    app.handle_event(AppEvent::SetTrackVolume { track, amp: 0.5 });
    load_with_ports(&mut app, device_id, PluginPorts { aux_output_count: 3, aux_input_count: 0, config: None });
    app.handle_event(AppEvent::Undo);
    assert_eq!(outputs(&app, device_id), 3);
}
