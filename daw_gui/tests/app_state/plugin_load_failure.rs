//! Integration test: plugin_host で `SetSlotPlugin` の load が失敗したとき、
//! daw_gui が `pending_plugin_loads` を解放し、 queue 中の Play を flush
//! する流れを検証する。 failure 通知 (= `SlotPluginLoadFailed`) が来ない
//! と pending stuck で再生不能になる A8 の core 動作。
//!
//! v29: pending は `device_id → 要求 generation` の map。 失敗通知は
//! 最新 generation の echo だけ受理される (stale 応答 guard)。

use common::protocol::{AudioCommand, PluginCommand, PluginEvent};
use tokio::sync::mpsc::UnboundedReceiver;

use daw_gui::app::{device_id_at, AppData, AppEvent};
use daw_gui::event_device::DeviceEvent;

use super::support::{self, drain, select_track_single};

/// 旧独立バイナリ時代のシグネチャを保つ thin adapter (dispatcher はここで drop)。
fn build_app() -> (
    AppData,
    UnboundedReceiver<AudioCommand>,  // audio_rx
    UnboundedReceiver<PluginCommand>, // plugin_rx
) {
    let (app, audio_rx, plugin_rx, _dispatcher) = support::build_app();
    (app, audio_rx, plugin_rx)
}

/// pending に登録された要求 generation を引く (fake failure の echo 用)。
fn pending_generation(app: &AppData, device_id: u64) -> u64 {
    app.cur.pipc.pending_plugin_loads
        .get(&device_id)
        .map(|load| load.generation)
        .expect("device should be pending")
}

/// 単一 pending → 失敗通知 1 回 → pending 解放 + queue Play flush。
#[test]
fn load_failure_releases_single_pending_and_flushes_play() {
    let (mut app, mut audio_rx, mut plugin_rx) = build_app();
    let track_id = app.cur.song_doc.song().tracks[0].id;

    // 1. instrument を picker からロード → SetSlotPlugin 送信、 pending に entry。
    select_track_single(&mut app, 0);
    app.handle_event(AppEvent::OpenPluginPicker { chain: None });
    app.handle_event(AppEvent::SelectPluginFromDb {
        id: "test.synth".into(),
        keep_open: false,
        open_gui: true,
    });

    // 単一デバイスチェーン: picker は末尾 append、 空チェーンなので index 0。
    let synth_dev = device_id_at(app.cur.song_doc.song(), track_id, 0).expect("device id allocated");
    let plugin_msgs = drain(&mut plugin_rx);
    assert!(
        plugin_msgs.iter().any(|m| matches!(
            m,
            PluginCommand::SetSlotPlugin { device: common::protocol::DeviceAddr { device_id, .. }, .. }
            if *device_id == synth_dev
        )),
        "SetSlotPlugin should be sent: {plugin_msgs:?}"
    );
    assert!(
        app.cur.pipc.pending_plugin_loads.contains_key(&synth_dev),
        "pending_plugin_loads should contain the device after track_pending_load"
    );

    // 2. Play を押す → pending があるので queue 化 (pending_play=true,
    //    is_playing は false のまま、 audio に Play は送らない)。
    let _ = drain(&mut audio_rx);
    app.handle_event(AppEvent::Play);
    let audio_msgs_before_failure = drain(&mut audio_rx);
    assert!(
        !audio_msgs_before_failure
            .iter()
            .any(|m| matches!(m, AudioCommand::Play { project: _ })),
        "Play should be queued, not sent yet: {audio_msgs_before_failure:?}"
    );
    assert!(app.cur.transport.pending_play.is_some(), "pending_play should be set while waiting");
    assert!(!app.cur.transport.is_playing, "is_playing should be false while queued");

    // 3. plugin_host から load failure 通知が届いた fake dispatch。
    let generation = pending_generation(&app, synth_dev);
    app.handle_event(AppEvent::Plugin(PluginEvent::SlotPluginLoadFailed {
        device: app.dev(synth_dev),
        plugin_id: "test.synth".into(),
        reason: "fake load failed".into(),
        generation,
    }));

    // 4. pending 解放 + queue Play flush + status_message に失敗内容。
    assert!(
        !app.cur.pipc.pending_plugin_loads.contains_key(&synth_dev),
        "pending_plugin_loads should be cleared after failure"
    );
    assert!(
        app.cur.pipc.pending_plugin_loads.is_empty(),
        "pending should be empty: {:?}",
        app.cur.pipc.pending_plugin_loads
    );
    assert!(app.cur.transport.pending_play.is_none(), "pending_play should be cleared");
    // r.md #51: `is_playing` は engine の観測値なので Play 送信直後には立たない。
    // 「queue した Play が発火したか」は直下の `AudioCommand::Play` で見る。
    let audio_msgs_after_failure = drain(&mut audio_rx);
    assert!(
        audio_msgs_after_failure
            .iter()
            .any(|m| matches!(m, AudioCommand::Play { project: _ })),
        "Play should be flushed to audio: {audio_msgs_after_failure:?}"
    );
    assert!(
        app.ui_ephemeral.status_message.contains("失敗"),
        "status_message should announce failure: {:?}",
        app.ui_ephemeral.status_message
    );
    assert!(
        app.ui_ephemeral.status_message.contains("test.synth"),
        "status_message should include plugin id: {:?}",
        app.ui_ephemeral.status_message
    );
}

/// 2 pending → 1 件失敗 → 残 1 件 pending のまま Play は flush されない。
#[test]
fn load_failure_keeps_other_pending_unaffected() {
    let (mut app, mut audio_rx, mut plugin_rx) = build_app();
    let track_id = app.cur.song_doc.song().tracks[0].id;

    // instrument + Fx の 2 つを順次ロード → pending 2 件。
    select_track_single(&mut app, 0);
    app.handle_event(AppEvent::OpenPluginPicker { chain: None });
    app.handle_event(AppEvent::SelectPluginFromDb {
        id: "test.synth".into(),
        keep_open: false,
        open_gui: true,
    });
    app.handle_event(AppEvent::OpenPluginPicker { chain: None });
    app.handle_event(AppEvent::SelectPluginFromDb {
        id: "test.fx".into(),
        keep_open: false,
        open_gui: true,
    });
    let _ = drain(&mut plugin_rx);
    let synth_dev = device_id_at(app.cur.song_doc.song(), track_id, 0).expect("synth device id");
    let fx_dev = device_id_at(app.cur.song_doc.song(), track_id, 1).expect("fx device id");

    assert_eq!(
        app.cur.pipc.pending_plugin_loads.len(),
        2,
        "expected 2 pending: {:?}",
        app.cur.pipc.pending_plugin_loads
    );

    // Play を queue。
    let _ = drain(&mut audio_rx);
    app.handle_event(AppEvent::Play);
    assert!(app.cur.transport.pending_play.is_some());
    assert!(!app.cur.transport.is_playing);

    // device 0 (test.synth) だけ失敗。 device 1 (test.fx) の pending は残る。
    let generation = pending_generation(&app, synth_dev);
    app.handle_event(AppEvent::Plugin(PluginEvent::SlotPluginLoadFailed {
        device: app.dev(synth_dev),
        plugin_id: "test.synth".into(),
        reason: "fake load failed".into(),
        generation,
    }));

    assert!(
        !app.cur.pipc.pending_plugin_loads.contains_key(&synth_dev),
        "device 0 should be cleared"
    );
    assert!(
        app.cur.pipc.pending_plugin_loads.contains_key(&fx_dev),
        "device 1 (fx) pending should remain"
    );
    assert!(
        app.cur.transport.pending_play.is_some(),
        "pending_play should still be true while Fx is loading"
    );
    assert!(!app.cur.transport.is_playing, "is_playing should still be false");
    let audio_msgs = drain(&mut audio_rx);
    assert!(
        !audio_msgs.iter().any(|m| matches!(m, AudioCommand::Play { project: _ })),
        "Play should NOT yet be flushed: {audio_msgs:?}"
    );
    // status_message は失敗内容 + 残数表示。
    assert!(
        app.ui_ephemeral.status_message.contains("失敗"),
        "status_message should announce failure: {:?}",
        app.ui_ephemeral.status_message
    );
    assert!(
        app.ui_ephemeral.status_message.contains("残 1"),
        "status_message should include remaining count: {:?}",
        app.ui_ephemeral.status_message
    );
}

/// 失敗した device が「未ロード」としてインスペクタに出続け、明示的な再読込
/// (`DeviceEvent::ReloadDevice`) で表示が畳まれて `SetSlotPlugin` が再送されること。
///
/// これが無いと、一度 load に失敗した device はそのセッション中ずっと無音のまま
/// (復旧手段が「project を開き直す」だけ) になる。entry の寿命は
/// insert (失敗) / remove (新しい load 要求 = `track_pending_load`) の 2 点に
/// 依存し、どちらを取り落としても「消えない警告」or「気付けない無音」になるので
/// 往復で固定する。
#[test]
fn failed_load_is_visible_in_chain_and_reload_retries() {
    let (mut app, _audio_rx, mut plugin_rx) = build_app();
    let track_id = app.cur.song_doc.song().tracks[0].id;

    select_track_single(&mut app, 0);
    app.handle_event(AppEvent::OpenPluginPicker { chain: None });
    app.handle_event(AppEvent::SelectPluginFromDb {
        id: "test.synth".into(),
        keep_open: false,
        open_gui: true,
    });
    let _ = drain(&mut plugin_rx);
    let synth_dev = device_id_at(app.cur.song_doc.song(), track_id, 0).expect("device id");

    // 成功前のチェーン行は「未ロード」ではない。
    assert!(
        app.inspector_chain()[0].load_error.is_none(),
        "load 応答前に失敗扱いしてはいけない"
    );

    let generation = pending_generation(&app, synth_dev);
    app.handle_event(AppEvent::Plugin(PluginEvent::SlotPluginLoadFailed {
        device: app.dev(synth_dev),
        plugin_id: "test.synth".into(),
        reason: "shmem create failed".into(),
        generation,
    }));

    let chain = app.inspector_chain();
    assert_eq!(
        chain[0].load_error.as_deref(),
        Some("shmem create failed"),
        "失敗理由がチェーン行に出ること: {chain:?}"
    );

    // 再読込 → SetSlotPlugin が再送され、pending に戻り、「未ロード」表示は畳まれる。
    app.handle_event(AppEvent::Device(DeviceEvent::ReloadDevice {
        device_id: synth_dev,
    }));
    let msgs = drain(&mut plugin_rx);
    assert!(
        msgs.iter().any(|m| matches!(
            m,
            PluginCommand::SetSlotPlugin { device: common::protocol::DeviceAddr { device_id, .. }, .. } if *device_id == synth_dev
        )),
        "ReloadDevice は SetSlotPlugin を再送すること: {msgs:?}"
    );
    assert!(
        app.cur.pipc.pending_plugin_loads.contains_key(&synth_dev),
        "再読込中は pending に戻る"
    );
    assert!(
        app.inspector_chain()[0].load_error.is_none(),
        "再読込を要求した時点で「未ロード」表示は畳まれる"
    );
}

/// v29 世代 guard: 古い generation の失敗応答は無視される (A→B 連続差し替えの
/// stale 応答 race 対策)。
#[test]
fn stale_generation_failure_is_ignored() {
    let (mut app, _audio_rx, mut plugin_rx) = build_app();
    let track_id = app.cur.song_doc.song().tracks[0].id;

    select_track_single(&mut app, 0);
    app.handle_event(AppEvent::OpenPluginPicker { chain: None });
    app.handle_event(AppEvent::SelectPluginFromDb {
        id: "test.synth".into(),
        keep_open: false,
        open_gui: true,
    });
    let _ = drain(&mut plugin_rx);
    let synth_dev = device_id_at(app.cur.song_doc.song(), track_id, 0).expect("device id");
    let generation = pending_generation(&app, synth_dev);

    // 古い世代 (generation - 1 相当 = 別の値) の失敗が遅れて届いた fake。
    app.handle_event(AppEvent::Plugin(PluginEvent::SlotPluginLoadFailed {
        device: app.dev(synth_dev),
        plugin_id: "test.synth".into(),
        reason: "stale failure".into(),
        generation: generation.wrapping_add(1000),
    }));

    // pending は解放されない (最新世代の応答待ちを維持)。
    assert!(
        app.cur.pipc.pending_plugin_loads.contains_key(&synth_dev),
        "stale-generation failure must not clear the pending entry"
    );
}
