//! param の値か一覧が変わったと知らされたときの聞き直し。続けて来る知らせは、周回の終わりに 1 回へまとめる。

use std::time::{Duration, Instant};

use common::protocol::{DeviceAddr, PluginEvent};

use crate::PluginHost;
use crate::host_notify::Rescan;

/// 送り切れなかった値の聞き直しの間隔。毎 block あふれるプラグインで、聞き直し続けない。
const LOST_INTERVAL: Duration = Duration::from_millis(100);

/// 送り切れなかった値の聞き直し。
#[derive(Default)]
pub(crate) struct LostValues {
    due: Option<Instant>,
    last: Option<Instant>,
}

impl PluginHost {
    pub(crate) fn note_values_lost(&mut self, device: DeviceAddr, now: Instant) {
        if let Some(LostValues { due, last }) = self.instances.get_mut(&device).map(|rec| &mut rec.lost_values) {
            due.get_or_insert(last.map_or(now, |last| now.max(last + LOST_INTERVAL)));
        }
    }

    /// 送り切れなかった値を、次に聞き直す時刻。
    pub(crate) fn next_rescan(&self) -> Option<Instant> {
        self.instances.values().filter_map(|rec| rec.lost_values.due).min()
    }

    fn take_lost_values(&mut self, now: Instant) {
        for (device, rec) in &mut self.instances {
            if rec.lost_values.due.take_if(|due| *due <= now).is_some() {
                tracing::debug!(?device, "param の値を送り切れなかったので、聞き直す");
                rec.lost_values.last = Some(now);
                rec.plugin.audio_half().forget_lost_values();
                rec.rescan = rec.rescan.max(Some(Rescan::Values));
            }
        }
    }

    pub(crate) fn note_rescan(&mut self, device: DeviceAddr, what: Rescan) {
        if let Some(rec) = self.instances.get_mut(&device) {
            rec.rescan = rec.rescan.max(Some(what));
        }
    }

    pub(crate) fn run_due_rescans(&mut self, now: Instant) {
        self.take_lost_values(now);
        let rendering = self.rendering;
        for device in self.instances.keys().copied().collect::<Vec<_>>() {
            // 前の 1 つに聞いている間に次の block へ入りうるので、聞く直前に見る。
            let Some(rec) = self.instances.get_mut(&device) else { continue };
            let is_due = rec.rescan.is_some() || (rec.refit_params && !rendering);
            if !is_due || !rec.is_reachable() {
                continue;
            }
            let _call = crate::main_watch::calling(Some(device));
            let what = rec.rescan.take();
            if what == Some(Rescan::List) {
                self.emit_param_list(device);
            }
            if !rendering && self.refit_params(device).is_err() {
                // 固まった。値も、出てきてから聞く。
                self.note_rescan(device, Rescan::Values);
                continue;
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
    /// `Err` = `process()` から抜けないので、まだ合わせていない (`refit_params` は立ったまま)。
    fn refit_params(&mut self, device: DeviceAddr) -> Result<(), ()> {
        if !self.instances.get(&device).is_some_and(|rec| rec.refit_params) {
            return Ok(());
        }
        let entry = self.detach_and_quiesce(device)?;
        if let Some(rec) = self.instances.get_mut(&device) {
            let params = rec.plugin.enumerate_params();
            rec.plugin.refit_param_table(&params);
            rec.refit_params = false;
        }
        if let Some(entry) = entry {
            self.republish(device, entry);
        }
        Ok(())
    }
}
