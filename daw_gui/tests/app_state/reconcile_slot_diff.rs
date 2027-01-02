//! `compute_slot_reconcile_actions` の device-level diff を unit test で
//! 固定する。
//!
//! r.md #71 (プラグインのコピー / 移動): アドレスは安定 `device_id` 一本
//! (track / chain 内 index は出てこない)。3 ケース (host extra / song extra /
//! plugin_id_str mismatch) + 完全一致 + state 伝搬を pure function 経由で固定する。

use std::collections::HashMap;

use common::model::{PluginInstance, Song};
use common::plugin_format::PluginFormat;

use daw_gui::app::{LoadedDeviceInfo, SlotReconcileAction, compute_slot_reconcile_actions};
use daw_gui::state::PendingLoad;

/// 安定 id を焼き込んだ device を作る (`PluginInstance::new` は id == 0 の
/// 未採番 sentinel を返すので、 テストは明示的に振る)。
fn make_instance(device_id: u64, plugin_id: &str) -> PluginInstance {
    PluginInstance {
        id: device_id,
        ..PluginInstance::new(plugin_id.into(), PluginFormat::Clap)
    }
}

/// 1 track に flat な device 列を載せた Song を作る (役割は位置導出なので保持
/// しない)。
fn make_song_with_one_track(track_id: u32, devices: Vec<PluginInstance>) -> Song {
    let mut song = Song::default();
    song.tracks.push(daw_gui::app::track_with(|t| {
        t.id = track_id;
        t.name = "T".into();
        t.devices = devices.into_iter().map(common::model::Device::Plugin).collect();
    }));
    song
}

fn loaded(plugin_id_str: &str) -> LoadedDeviceInfo {
    LoadedDeviceInfo {
        plugin_id_str: plugin_id_str.into(),
        token: common::protocol::InstanceToken(1), sound: 0,
    }
}

#[test]
fn plugin_id_mismatch_yields_load_action() {
    // host の device 300 = PluginA、 song の同 device = PluginB → Load (= 入れ替え)。
    // plugin_host 側の SetSlotPlugin handler が dedup logic で
    // 「同 device に違う plugin」 を見て unload + load を組み立てる前提。
    let song = make_song_with_one_track(12, vec![make_instance(300, "p.B")]);
    let mut loaded_devices = HashMap::new();
    loaded_devices.insert(300, loaded("p.A"));

    let actions = compute_slot_reconcile_actions(&song, &loaded_devices, &HashMap::new());
    assert_eq!(
        actions,
        vec![SlotReconcileAction::LoadDevice {
            device_id: 300,
            plugin_id_str: "p.B".into(),
            initial_state: None,
            controller_state: None,
            param_keys: vec![],
        }],
        "plugin_id_str mismatch should trigger LoadDevice: {actions:?}"
    );
}

/// r.md #71: **余剰を落としてから load する** 順序は仕様 (現行 Phase B と同じ)。
/// 逆順だと、 同一 shmem 名を再利用する差し替えで新 mapping を開いた直後に
/// 旧 teardown が走りうる。読み込み済みで一致する device (599) には触らない
/// (1 つ変わるたびに全部読み込み直さない)。
#[test]
fn removals_come_before_loads() {
    let song = make_song_with_one_track(15, vec![make_instance(600, "p.new"), make_instance(599, "p.kept")]);
    let mut loaded_devices = HashMap::new();
    loaded_devices.insert(599, loaded("p.kept"));
    loaded_devices.insert(601, loaded("p.stale"));

    let actions = compute_slot_reconcile_actions(&song, &loaded_devices, &HashMap::new());
    assert_eq!(
        actions,
        vec![
            SlotReconcileAction::RemoveDevice { device_id: 601 },
            SlotReconcileAction::LoadDevice {
                device_id: 600,
                plugin_id_str: "p.new".into(),
                initial_state: None,
                controller_state: None,
                param_keys: vec![],
            },
        ],
        "RemoveDevice が LoadDevice より先: {actions:?}"
    );
}

/// r.md #131: 実効的に無効なトラック (自分か祖先 group が無効) の device は host に居るべきでない —
/// 無効化で `RemoveDevice`、有効に戻すと Song の state 付きで `LoadDevice`。
#[test]
fn disabled_track_devices_are_removed_and_reloaded_with_state_when_enabled() {
    let mut synth = make_instance(700, "p.synth");
    synth.state = Some(vec![9, 8, 7].into());
    let mut song = make_song_with_one_track(20, vec![make_instance(701, "p.bus")]);
    song.tracks.push(daw_gui::app::track_with(|t| {
        t.id = 21;
        t.parent_group_id = Some(20);
        t.devices = vec![common::model::Device::Plugin(synth)];
    }));
    let mut loaded_devices = HashMap::new();
    loaded_devices.insert(700, loaded("p.synth"));
    loaded_devices.insert(701, loaded("p.bus"));
    assert!(compute_slot_reconcile_actions(&song, &loaded_devices, &HashMap::new()).is_empty());

    // group 20 を無効 → 子 21 の device も降ろす。
    song.set_tracks_enabled(&[20], false);
    let actions = compute_slot_reconcile_actions(&song, &loaded_devices, &HashMap::new());
    assert_eq!(
        actions,
        vec![SlotReconcileAction::RemoveDevice { device_id: 700 }, SlotReconcileAction::RemoveDevice { device_id: 701 }],
    );

    // 有効に戻す (host は空) → state 付きで載せ直す。
    song.set_tracks_enabled(&[20], true);
    let actions = compute_slot_reconcile_actions(&song, &HashMap::new(), &HashMap::new());
    assert_eq!(
        actions,
        vec![
            SlotReconcileAction::LoadDevice { device_id: 701, plugin_id_str: "p.bus".into(), initial_state: None, controller_state: None, param_keys: vec![] },
            SlotReconcileAction::LoadDevice { device_id: 700, plugin_id_str: "p.synth".into(), initial_state: Some(vec![9, 8, 7]), controller_state: None, param_keys: vec![] },
        ],
    );
}

/// r.md #131: load 応答待ちの device は、居るべきでなくなったら (読み込み中に無効化) 降ろし、居るべきなら
/// 送り直さない (編集の直後に実体化した device を二重に load しない)。
#[test]
fn pending_loads_are_removed_when_not_hosted_and_not_resent_when_hosted() {
    let mut song = make_song_with_one_track(30, vec![make_instance(800, "p.synth")]);
    let pending: HashMap<u64, PendingLoad> = [(800, PendingLoad::undecided(1))].into_iter().collect();
    assert!(compute_slot_reconcile_actions(&song, &HashMap::new(), &pending).is_empty(), "応答待ちは送り直さない");

    song.set_tracks_enabled(&[30], false);
    assert_eq!(
        compute_slot_reconcile_actions(&song, &HashMap::new(), &pending),
        vec![SlotReconcileAction::RemoveDevice { device_id: 800 }],
        "読み込み中に無効化した device は応答後に残らないよう降ろす"
    );
}
