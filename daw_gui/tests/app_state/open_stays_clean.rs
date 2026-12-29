//! r.md #9 の contract: **保存済みプロジェクトを開いただけでは `*` (未保存マーク) が
//! 付かない**。
//!
//! ここで守るのは「開いた後に非同期で届く子プロセスからの報告」が Song を汚さない
//! こと。plugin host は plugin を load するたびに `SlotPluginLoaded` →
//! `PluginLatencyChanged` を必ず送ってくる (`daw_plugin_host/src/main.rs`)。
//! この報告が Song の編集として扱われると、開いた直後に epoch が進み `*` が付く。

use common::model::{MASTER_TRACK_ID, PluginInstance, Track};
use common::model::Device;
use common::plugin_format::PluginFormat;
use common::port_config::PortConfig;
use common::protocol::PluginEvent;

use daw_gui::app::{AppData, AppEvent};

use super::support::{self, add_track_with_plugin, fake_plugin_loaded};

/// plugin host が load 直後に必ず送る latency 報告。
fn report_latency(app: &mut AppData, device_id: u64, samples: u32) {
    app.handle_event(AppEvent::Plugin(PluginEvent::PluginLatencyChanged {
        device: app.dev(device_id),
        samples,
        from_song: false,
    }));
}

/// 2 本のトラックに latency を報告する plugin を載せたプロジェクトを保存し、
/// 開き直す。plugin の load 応答は 1 台ずつ順に届くので、その途中経過で
/// Song が書き換わってはいけない。
#[test]
fn reopening_project_with_plugin_latency_stays_clean() {
    let dir = tempfile::tempdir().unwrap();
    let proj = dir.path().join("proj.daw");

    let (mut app, mut audio_rx, _plugin_rx, _dispatcher) = support::build_app();
    let (_t1, d1) = add_track_with_plugin(&mut app, "Synth", "test.synth");
    let (_t2, d2) = add_track_with_plugin(&mut app, "FX", "test.fx");
    report_latency(&mut app, d1, 512);
    report_latency(&mut app, d2, 256);

    common::project::save(&proj, app.cur.song_doc.song()).expect("write project file");
    app.cur.song_doc.mark_saved();
    assert!(!app.cur.song_doc.is_dirty(), "保存直後は clean");

    // ---- 開き直す ----------------------------------------------------------
    app.handle_event(AppEvent::OpenRecent(proj.clone()));
    assert_eq!(
        app.cur.song_doc.file_path.as_ref(),
        Some(&proj),
        "clean なので確認モーダル無しで開く"
    );
    assert!(!app.cur.song_doc.is_dirty(), "開いた直後は clean");

    // ---- plugin host からの応答が 1 台ずつ届く ------------------------------
    // device 1 だけが load 完了 + latency 報告した時点。device 2 はまだ応答が
    // 無いが、それは「device 2 の latency が 0 になった」という意味ではない。
    let t1_id = app.cur.song_doc.song().tracks[1].id;
    let t2_id = app.cur.song_doc.song().tracks[2].id;
    let d1 = fake_plugin_loaded(&mut app, t1_id, 0, "test.synth");
    report_latency(&mut app, d1, 512);
    assert!(
        !app.cur.song_doc.is_dirty(),
        "1 台目の latency 報告で '*' が付いてはいけない"
    );

    let d2 = fake_plugin_loaded(&mut app, t2_id, 0, "test.fx");
    report_latency(&mut app, d2, 256);
    assert!(
        !app.cur.song_doc.is_dirty(),
        "全 device の応答が揃っても '*' が付いてはいけない"
    );
    assert!(
        !app.cur.song_doc.can_undo(),
        "子プロセスの報告は undo 履歴を作らない"
    );

    // dirty にしないだけでなく、PDC の入力としては engine へ届いていること
    // (= 「Song に書かない」 が「どこにも伝わらない」 になっていない)。
    let reported: Vec<(u64, u32)> = support::drain(&mut audio_rx)
        .into_iter()
        .filter_map(|cmd| match cmd {
            common::protocol::AudioCommand::SetDeviceLatency { device_id, samples, .. } => {
                Some((device_id, samples))
            }
            _ => None,
        })
        .collect();
    assert!(
        reported.contains(&(d1, 512)) && reported.contains(&(d2, 256)),
        "報告された latency は device 単位で engine へ中継される (got {reported:?})"
    );
}

/// トラックを 1 本も持たず master fx だけを持つプロジェクト。plugin host からの
/// load 応答が Song の構造 (= 幽霊トラック) を作ってはいけない。
#[test]
fn reopening_master_only_project_does_not_grow_a_ghost_track() {
    let dir = tempfile::tempdir().unwrap();
    let proj = dir.path().join("master_only.daw");

    let (mut app, _audio_rx, _plugin_rx, _dispatcher) = support::build_app();
    app.edit_song(|song| {
        song.tracks.clear();
        song.master_fx_chain.push(Device::Plugin(PluginInstance {
            id: 4001,
            ..PluginInstance::with_ports(
                "test.fx".into(),
                PluginFormat::Clap,
                PortConfig {
                    has_audio_input: true,
                    has_audio_output: true,
                    ..PortConfig::default()
                },
            )
        }));
    })
    .expect("edit_song");
    common::project::save(&proj, app.cur.song_doc.song()).expect("write project file");
    app.cur.song_doc.mark_saved();

    app.handle_event(AppEvent::OpenRecent(proj.clone()));
    assert!(app.cur.song_doc.song().tracks.is_empty(), "トラック 0 本のまま開く");
    assert!(!app.cur.song_doc.is_dirty(), "開いた直後は clean");

    fake_plugin_loaded(&mut app, MASTER_TRACK_ID, 0, "test.fx");
    assert!(
        app.cur.song_doc.song().tracks.is_empty(),
        "子プロセスの load 応答がトラックを生やしてはいけない"
    );
    assert!(!app.cur.song_doc.is_dirty(), "load 応答で '*' が付いてはいけない");
}

/// 保存済み device の `ports` が plugin DB の probe 結果と食い違っていても、
/// load 応答が保存値を上書きしてはいけない (port 解決の規則は
/// `PortConfig::resolve` が SSoT で「解決済みなら保つ」)。
#[test]
fn reopening_project_whose_saved_ports_differ_from_the_db_stays_clean() {
    let dir = tempfile::tempdir().unwrap();
    let proj = dir.path().join("ports.daw");

    let (mut app, _audio_rx, _plugin_rx, _dispatcher) = support::build_app();
    // DB 上の "test.fx" は audio-in/out だが、保存済みの device は note 入力付き
    // (= probe 世代違い / 未 probe の環境で保存された project を模す)。
    let saved_ports = PortConfig {
        has_note_input: true,
        has_audio_output: true,
        ..PortConfig::default()
    };
    // `flat_index` はチェーン上の位置 (組み込み native の後ろ)、`plugin_index` は
    // `fake_plugin_loaded` が使う `plugins()` 基準の位置。
    let (flat_index, plugin_index) = app
        .edit_song(|song| {
            let devices = &mut song.tracks[0].devices;
            devices.push(Device::Plugin(PluginInstance {
                id: 5001,
                ..PluginInstance::with_ports("test.fx".into(), PluginFormat::Clap, saved_ports)
            }));
            let plugins = common::model::plugins(devices).count();
            (devices.len() - 1, (plugins - 1) as u32)
        })
        .expect("edit_song");
    common::project::save(&proj, app.cur.song_doc.song()).expect("write project file");
    app.cur.song_doc.mark_saved();

    app.handle_event(AppEvent::OpenRecent(proj.clone()));
    assert!(!app.cur.song_doc.is_dirty(), "開いた直後は clean");

    // track id は load の `ensure_ids()` で採番されるので、開いた後に読む。
    let track_id = app.cur.song_doc.song().tracks[0].id;
    fake_plugin_loaded(&mut app, track_id, plugin_index, "test.fx");
    assert_eq!(
        app.cur.song_doc.song().tracks[0].devices[flat_index].as_plugin().unwrap().ports, saved_ports,
        "保存済みの port 構成は DB に上書きされない"
    );
    assert!(!app.cur.song_doc.is_dirty(), "load 応答で '*' が付いてはいけない");
}

/// 保存済み device の `ports` が、port の調べが失敗していた頃の値で固まっていても (Renoise Redux:
/// note 入力が無いことになっていて、シーンの音符が届かなかった)、読み込んだ instance が報告した
/// port 構成で正される。正すのは曲の中身 (音の届き方) が変わる直しなので `*` が付く。
#[test]
fn load_response_ports_correct_a_stale_saved_copy() {
    let dir = tempfile::tempdir().unwrap();
    let proj = dir.path().join("stale_ports.daw");

    let (mut app, _audio_rx, _plugin_rx, _dispatcher) = support::build_app();
    let stale = PortConfig { has_audio_output: true, ..PortConfig::default() };
    let actual = PortConfig { has_note_input: true, has_audio_output: true, ..PortConfig::default() };
    let (flat_index, plugin_index) = app
        .edit_song(|song| {
            let devices = &mut song.tracks[0].devices;
            devices.push(Device::Plugin(PluginInstance {
                id: 5002,
                ..PluginInstance::with_ports("test.fx".into(), PluginFormat::Clap, stale)
            }));
            let plugins = common::model::plugins(devices).count();
            (devices.len() - 1, (plugins - 1) as u32)
        })
        .expect("edit_song");
    common::project::save(&proj, app.cur.song_doc.song()).expect("write project file");
    app.cur.song_doc.mark_saved();

    app.handle_event(AppEvent::OpenRecent(proj.clone()));
    let track_id = app.cur.song_doc.song().tracks[0].id;
    support::fake_plugin_loaded_with_ports(&mut app, track_id, plugin_index, "test.fx", Some(actual));
    assert_eq!(
        app.cur.song_doc.song().tracks[0].devices[flat_index].as_plugin().unwrap().ports, actual,
        "instance が報告した port 構成が、保存された古い写しより優先される"
    );
    assert!(app.cur.song_doc.is_dirty(), "音の届き方が変わる直しなので '*' が付く");
}

/// 音声入力も持つ楽器 (VCV Rack 2 等) は、読み込みの確定時に DB の名乗りから印が付く (焼き込みの境界が引く)。
/// 印は曲に保存され、付いた後の曲は開いただけで `*` にならない。音声入力の無い楽器には付かない。
#[test]
fn a_hybrid_instrument_is_marked_on_load_and_then_stays_clean() {
    let dir = tempfile::tempdir().unwrap();
    let mut round = 0;
    let (mut app, _audio_rx, _plugin_rx, _dispatcher) = support::build_app();
    let mut db = (**app.ipc.plugin_db.as_ref().unwrap()).clone();
    let index = db.entries().iter().position(|e| e.id == "test.fx").unwrap();
    db.update_entry(index, |e| e.features = vec!["instrument".into(), "audio-effect".into()]);
    app.ipc.plugin_db = Some(std::sync::Arc::new(db));
    let ports =
        PortConfig { has_note_input: true, has_audio_input: true, has_audio_output: true, ..PortConfig::default() };
    let plugin_index = app
        .edit_song(|song| {
            let devices = &mut song.tracks[0].devices;
            devices.push(Device::Plugin(PluginInstance {
                id: 5004,
                ..PluginInstance::with_ports("test.fx".into(), PluginFormat::Clap, ports)
            }));
            (common::model::plugins(devices).count() - 1) as u32
        })
        .expect("edit_song");
    // 保存して開き直し、`ports` を報告する読み込みの応答を届ける。戻り値 = (印, dirty)。
    // 開いているファイルを開き直すとそのタブへ移るだけなので、毎回別の名前にする。
    let mut reopen = |ports: PortConfig| {
        round += 1;
        let proj = dir.path().join(format!("hybrid{round}.daw"));
        common::project::save(&proj, app.cur.song_doc.song()).expect("write project file");
        app.cur.song_doc.mark_saved();
        app.handle_event(AppEvent::OpenRecent(proj));
        let track_id = app.cur.song_doc.song().tracks[0].id;
        support::fake_plugin_loaded_with_ports(&mut app, track_id, plugin_index, "test.fx", Some(ports));
        let marked = app.cur.song_doc.song().plugin_by_id(5004).unwrap().hybrid_instrument;
        (marked, app.cur.song_doc.is_dirty())
    };
    assert_eq!(reopen(ports), (true, true), "印の無い曲には読み込みの確定で付く");
    assert_eq!(reopen(ports), (true, false), "印は保存され、次からは clean");
    let no_input = PortConfig { has_audio_input: false, ..ports };
    assert!(!reopen(no_input).0, "音声入力の無い楽器は port で分かる");
}

/// 走査し直した DB は、読み込み済みの plugin にも効く (背景のタブも): 楽器と分かれば焼き込みの印が付き、エディタがあると
/// 分かれば、行のボタンが [GUI] に変わって閉じられなくなる Par は閉じる。
#[test]
fn a_rescan_applies_to_the_loaded_plugins() {
    let (mut app, _audio_rx, _plugin_rx, _dispatcher) = support::build_app();
    let mut found = (**app.ipc.plugin_db.as_ref().unwrap()).clone();
    let index = found.entries().iter().position(|e| e.id == "test.fx").unwrap();
    let mut before = found.clone();
    before.update_entry(index, |e| e.has_embedded_gui = false);
    app.ipc.plugin_db = Some(std::sync::Arc::new(before));
    found.update_entry(index, |e| e.features = vec!["instrument".into(), "audio-effect".into()]);
    let ports = PortConfig { has_note_input: true, has_audio_input: true, has_audio_output: true, ..PortConfig::default() };
    let par = common::model::RackPanelKey::Device(5004);
    let first = app.cur.key;
    for _ in 0..2 {
        app.edit_song(|song| {
            let plugin = PluginInstance { id: 5004, ..PluginInstance::with_ports("test.fx".into(), PluginFormat::Clap, ports) };
            song.tracks[0].devices.push(Device::Plugin(plugin));
        });
        app.handle_event(AppEvent::Device(daw_gui::event_device::DeviceEvent::ToggleRackPanel(par)));
        assert!(app.rack_panel_open(par));
        if app.cur.key == first {
            app.handle_event(AppEvent::New);
        }
    }
    assert_ne!(app.cur.key, first);
    *app.ipc.rescan_result.lock().unwrap() = Some(found);
    app.handle_event(AppEvent::PluginDbRescanCompleted);
    for key in [first, app.cur.key] {
        app.with_project(key, |app| {
            assert!(app.cur.song_doc.song().plugin_by_id(5004).unwrap().hybrid_instrument);
            assert!(!app.rack_panel_open(par));
        })
        .unwrap();
    }
}

/// オフライン描画の間に走査が終わったら、終わってから焼き込みの印を決め直す。編集ではないので `*` は付かず、undo でも戻らない。
#[test]
fn a_rescan_during_a_render_applies_after_it() {
    let (mut app, _audio_rx, _plugin_rx, _dispatcher) = support::build_app();
    let mut found = (**app.ipc.plugin_db.as_ref().unwrap()).clone();
    let index = found.entries().iter().position(|e| e.id == "test.fx").unwrap();
    found.update_entry(index, |e| e.features = vec!["instrument".into(), "audio-effect".into()]);
    let ports = PortConfig { has_note_input: true, has_audio_input: true, has_audio_output: true, ..PortConfig::default() };
    let plugin = PluginInstance { id: 5004, ..PluginInstance::with_ports("test.fx".into(), PluginFormat::Clap, ports) };
    app.edit_song(|song| song.tracks[0].devices.push(Device::Plugin(plugin)));
    let track = app.cur.song_doc.song().tracks[0].id;
    app.handle_event(AppEvent::SetTrackVolume { track, amp: 0.25 });
    app.cur.song_doc.mark_song_saved();
    let hybrid = |app: &daw_gui::app::AppData| app.cur.song_doc.song().plugin_by_id(5004).unwrap().hybrid_instrument;

    super::history_plugin_state::start_bounce(&mut app);
    *app.ipc.rescan_result.lock().unwrap() = Some(found);
    app.handle_event(AppEvent::PluginDbRescanCompleted);
    assert!(!hybrid(&app), "描画の間は曲を変えない");
    app.cur.pipc.pending_clip_fx_bounce = None;
    app.handle_event(AppEvent::ToggleSettings);
    assert!(hybrid(&app));
    assert!(!app.cur.song_doc.is_dirty());
    app.handle_event(AppEvent::Undo);
    assert!(hybrid(&app));
}

/// r.md #129 F-G3: v38 (内蔵ストリップ時代) の曲を開いた直後も clean。migration が組み込み native を
/// 補い、レーンの住所を実 id に書き換えるのは **読み込みの一部** で、編集ではない。新規タブも同じ。
#[test]
fn opening_a_v38_strip_project_stays_clean() {
    let dir = tempfile::tempdir().unwrap();
    let proj = dir.path().join("v38_strips.daw");
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../common/tests/fixtures/v38_strips.daw");
    std::fs::copy(&fixture, &proj).expect("copy v38 fixture");

    let (mut app, _audio_rx, _plugin_rx, _dispatcher) = support::build_app();
    app.handle_event(AppEvent::OpenRecent(proj.clone()));
    assert_eq!(app.cur.song_doc.file_path.as_ref(), Some(&proj), "開けている");
    let song = app.cur.song_doc.song();
    assert!(
        song.tracks.iter().all(|t| t.devices.iter().filter_map(|d| d.as_native()).filter(|n| n.builtin).count() == 2),
        "全トラックに組み込み Comp / EQ"
    );
    assert!(!app.cur.song_doc.is_dirty(), "v38 を開いた直後に '*' が付いてはいけない");
    assert!(!app.cur.song_doc.can_undo(), "読み込みの migration は undo 履歴を作らない");

    app.handle_event(AppEvent::Tab(daw_gui::event_tabs::TabEvent::New));
    assert!(!app.cur.song_doc.is_dirty(), "新規タブも clean");
}

/// 居ないトラックを親に指すトラックは、開くときに master 直下へ出し、知らせて `*` を付ける。ファイルには書かない。
#[test]
fn opening_a_track_whose_group_is_missing_moves_it_out_and_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let proj = dir.path().join("proj.daw");
    let (mut app, _audio_rx, _plugin_rx, _dispatcher) = support::build_app();
    let mut song = app.cur.song_doc.song().clone();
    let track = |id: u32, name: &str, parent| Track { id, name: name.into(), parent_group_id: parent, ..Track::default() };
    song.tracks = vec![track(1, "Drums", None), track(2, "Kick", Some(1)), track(3, "Vox", Some(99))];
    common::project::save(&proj, &song).expect("write project file");
    let saved = std::fs::read(&proj).unwrap();

    app.handle_event(AppEvent::OpenRecent(proj.clone()));
    let parents: Vec<_> = app.cur.song_doc.song().tracks.iter().map(|t| t.parent_group_id).collect();
    assert_eq!(parents, [None, Some(1), None]);
    let status = &app.ui_ephemeral.status_message;
    assert!(status.contains("(Vox)"), "{status}");
    assert!(app.cur.song_doc.is_dirty());
    assert_eq!(std::fs::read(&proj).unwrap(), saved);
}
