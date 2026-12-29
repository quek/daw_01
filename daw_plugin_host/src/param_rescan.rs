//! param の値か一覧が変わったと知らされたときの聞き直し。続けて来る知らせは、周回の終わりに 1 回へまとめる。

use common::protocol::{DeviceAddr, PluginEvent};

use crate::PluginHost;
use crate::host_notify::Rescan;

impl PluginHost {
    pub(crate) fn note_rescan(&mut self, device: DeviceAddr, what: Rescan) {
        if let Some(rec) = self.instances.get_mut(&device) {
            rec.rescan = rec.rescan.max(Some(what));
        }
    }

    pub(crate) fn run_due_rescans(&mut self) {
        let rendering = self.rendering;
        let due: Vec<_> = self
            .instances
            .iter_mut()
            .filter(|(_, rec)| rec.rescan.is_some() || (rec.refit_params && !rendering))
            .map(|(&d, rec)| (d, rec.rescan.take()))
            .collect();
        for (device, what) in due {
            if what == Some(Rescan::List) {
                self.emit_param_list(device);
            }
            if !rendering {
                self.refit_params(device);
            }
            self.refresh_param_values(device);
        }
    }

    /// 全 param の今の値を聞き直し、変調の基準値と daw_gui の控えを合わせる (読み込み・初期化し直し・知らせの後)。
    pub(crate) fn refresh_param_values(&self, device: DeviceAddr) {
        let Some(rec) = self.instances.get(&device) else { return };
        let values = rec.plugin.ask_param_values();
        if !values.is_empty() {
            self.emit(PluginEvent::PluginParamValues { device, values });
        }
    }

    fn emit_param_list(&mut self, device: DeviceAddr) {
        let Some(rec) = self.instances.get_mut(&device) else { return };
        let params = rec.plugin.enumerate_params();
        rec.refit_params = !rec.plugin.param_table_fits(&params);
        tracing::info!(?device, count = params.len(), refit = rec.refit_params, "plugin enumerated params");
        self.emit(PluginEvent::PluginParamList { device, params });
    }

    /// 変調を畳む表を、今の一覧に合わせる。その間だけ plugin を worker から外す (描いている間は行わない: その音が抜ける)。
    fn refit_params(&mut self, device: DeviceAddr) {
        let Some(rec) = self.instances.get_mut(&device) else { return };
        if !std::mem::take(&mut rec.refit_params) {
            return;
        }
        let Ok(entry) = self.detach_and_quiesce(device) else { return };
        if let Some(rec) = self.instances.get_mut(&device) {
            let params = rec.plugin.enumerate_params();
            rec.plugin.refit_param_table(&params);
        }
        if let Some(entry) = entry {
            self.republish(device, entry);
        }
    }
}
