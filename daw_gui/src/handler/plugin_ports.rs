//! 載っている plugin の口: plugin が音・ノートの口を増減したとき (`PluginEvent::PluginPortsChanged`) と、サイドチェインの
//! 配線を host へ伝える所。
//!
//! 口の数は instance が決める値なので、`*` も undo step も作らず、undo で古い数に戻らないよう履歴の曲も直す。配線は
//! ユーザーの物なので触らない: 口が消えても曲に残り、戻ればまた鳴る (無い口からは何も来ない)。

use common::model::PluginInstance;
use common::plugin_db::PluginEntry;
use common::port_config::{PluginPorts, PortConfig};
use common::protocol::PluginCommand;

use crate::app_types::port_config_of;
use crate::state::AppData;
use crate::handler::devices::is_hybrid_instrument;

/// instance が報告した口を `p` に写す。
fn write_ports(p: &mut PluginInstance, ports: PluginPorts, db_entry: Option<&PluginEntry>) {
    p.aux_output_count = ports.aux_output_count;
    p.aux_input_count = ports.aux_input_count;
    write_port_config(p, ports.config, db_entry);
}

/// 読み込んだ instance の port 構成 `config` を `p` に写す。保存された写しは port の調べが失敗していた頃の値で固まることが
/// あり、そのままだと note が届かない楽器になる (Renoise Redux) ので、instance から分からないときだけ、写しと DB から決める
/// ([`PortConfig::resolve`])。
pub(crate) fn write_port_config(p: &mut PluginInstance, config: Option<PortConfig>, db_entry: Option<&PluginEntry>) {
    p.ports = config.unwrap_or_else(|| PortConfig::resolve(p.ports, db_entry.map(port_config_of)));
    if let Some(e) = db_entry {
        p.hybrid_instrument = is_hybrid_instrument(e, p.ports);
    }
}

impl AppData {
    /// 読み込みを頼んだ plugin のうち、サイドチェインの配線が、頼んだときから変わった物を host へ伝える。
    pub(crate) fn sync_wired_inputs(&mut self) {
        let sent = &mut self.cur.pipc.sent_wired_inputs;
        if sent.is_empty() {
            return;
        }
        let song = self.cur.song_doc.song();
        let mut changed = Vec::new();
        sent.retain(|&id, sent| {
            let Some(p) = song.plugin_by_id(id) else { return false };
            let wired = p.wired_aux_inputs();
            if std::mem::replace(sent, wired) != wired {
                changed.push((id, wired));
            }
            true
        });
        for (id, wired) in changed {
            self.send_plugin(PluginCommand::SetWiredInputs { device: self.dev(id), wired });
        }
    }

    /// 届いた口を曲へ写す。オフライン描画の間は曲を変えられないので、終わった後にする (`handle_event` の一番外側の終わりで
    /// 呼ぶ)。
    pub(crate) fn resume_plugin_ports(&mut self) {
        if self.cur.pipc.ports_due.is_empty() || self.offline_render_busy() {
            return;
        }
        let due = std::mem::take(&mut self.cur.pipc.ports_due);
        let loaded = &self.cur.pipc.loaded_devices;
        // 待つ間に降りた・別の plugin に替わった device の分は、読み込みの確定が書く。
        let due: Vec<(u64, String, PluginPorts)> =
            due.into_iter().filter_map(|(id, ports)| Some((id, loaded.get(&id)?.plugin_id_str.clone(), ports))).collect();
        self.write_ports_of(&due);
    }

    /// host の報告した口 (device id、plugin の id、口) を曲へ写す。`None` = 曲を書き換えられない (書き出し中)。
    pub(crate) fn write_ports_of(&mut self, told: &[(u64, String, PluginPorts)]) -> Option<bool> {
        let db = self.ipc.plugin_db.clone();
        let changed = self.write_derived_song(|song| {
            let mut changed = false;
            for (device_id, plugin_id, ports) in told {
                let Some(p) = song.plugin_by_id_mut(*device_id).filter(|p| p.plugin_id == *plugin_id) else { continue };
                let before = (p.aux_output_count, p.aux_input_count, p.ports, p.hybrid_instrument);
                write_ports(p, *ports, db.as_ref().and_then(|db| db.find_by_id(plugin_id)));
                changed |= before != (p.aux_output_count, p.aux_input_count, p.ports, p.hybrid_instrument);
            }
            changed
        });
        if changed == Some(true) {
            self.cur.song_doc.derived_content_changed();
        }
        changed
    }
}
