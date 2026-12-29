//! handler::stuck_plugin — plugin host の main thread が、プラグインの呼び出しから戻らないとき。
//!
//! 全プラグインが 1 つの host の 1 本の main thread で動くので、1 つが戻らないと、どのプラグインも命令に答えない。知らせて、行に
//! 「再読込」を出すだけで、勝手には起こし直さない (戻ってくることがある)。「再読込」は host ごと起こし直し、固まった物は読まずに残す
//! ([`PluginProblem::Stuck`])。もう一度「再読込」を押せば、その 1 つだけを読む。
//!
//! 固まっている間の保存と終了は `handler::last_settings`。`process()` から戻らない物は別 (`AudioEvent::PluginUnresponsive`)。

use std::time::Instant;

use common::model::PluginInstance;
use common::protocol::{ChildKind, DeviceAddr, PLUGIN_STUCK_AFTER};

use crate::state::{AppData, PluginProblem};

/// 戻ってこない呼び出し。
#[derive(Debug, Clone)]
pub struct StuckPlugin {
    /// `None` = どのプラグインか分からない。
    device: Option<DeviceAddr>,
    /// 呼び出しの始まり。
    pub(crate) since: Instant,
    /// 画面下に出した知らせ。
    note: String,
}

impl AppData {
    /// `PluginEvent::PluginHostStuck`。
    pub(crate) fn on_plugin_host_stuck(&mut self, device: Option<DeviceAddr>) {
        self.withdraw_stuck_note();
        let name = device.and_then(|d| self.plugin_name_at(d)).unwrap_or_else(|| "プラグイン".into());
        let note = format!("{name} が応答していません (インスペクタの「再読込」で、全部のプラグインを読み直します)");
        tracing::error!(?device, %name, "a plugin call does not return; the plugin host answers nothing");
        self.ui_ephemeral.status_message.clone_from(&note);
        let now = Instant::now();
        self.ipc.stuck_plugin = Some(StuckPlugin { device, since: now.checked_sub(PLUGIN_STUCK_AFTER).unwrap_or(now), note });
    }

    /// `PluginEvent::PluginHostBack`。
    pub(crate) fn on_plugin_host_back(&mut self) {
        self.withdraw_stuck_note();
        self.ipc.stuck_plugin = None;
    }

    fn withdraw_stuck_note(&mut self) {
        if let Some(stuck) = &self.ipc.stuck_plugin {
            let note = stuck.note.clone();
            self.withdraw_status(&note);
        }
    }

    fn plugin_name_at(&mut self, device: DeviceAddr) -> Option<String> {
        let shown = self.pk();
        self.with_project(device.project, |app| {
            let name = app.resolve_name(app.cur.song_doc.plugin_by_id(device.device_id)?);
            // 行は、そのタブにある。
            Some(if device.project == shown { name } else { format!("{name} (「{}」)", Self::tab_label(&app.cur)) })
        })
        .flatten()
    }

    /// 読み込みを待っている間の知らせ。
    pub(crate) fn loading_note(&self) -> String {
        let loading = format!("プラグイン読み込み中... (残 {})", self.cur.pipc.pending_plugin_loads.len());
        match &self.ipc.stuck_plugin {
            Some(stuck) => format!("{} — {loading}", stuck.note),
            None => loading,
        }
    }

    /// どれかのタブに、押せる「再読込」([`Self::reload_device`]) の行があるか。
    fn has_reload_button(&self, device: DeviceAddr) -> bool {
        self.tab(device.project).is_some_and(|tab| tab.song_doc.song().live_plugins().any(|p| p.id == device.device_id))
    }

    /// 行に「未ロード」として出す理由 (`None` = 普通に動いている)。
    pub fn plugin_trouble(&self, plugin: &PluginInstance) -> Option<String> {
        let stuck = self.ipc.stuck_plugin.as_ref().is_some_and(|stuck| match stuck.device.filter(|&d| self.has_reload_button(d)) {
            Some(device) => device == self.dev(plugin.id),
            // どれか分からないか、消した・無効にした物: どの行からでも起こし直せるようにする。
            None => !plugin.ports.is_video() && self.is_live_device(plugin.id),
        });
        if stuck {
            return Some("応答していません (「再読込」で、全部のプラグインを読み直します)".into());
        }
        self.cur.pipc.failed_plugin_loads.get(&plugin.id).map(PluginProblem::inspector_text)
    }

    /// host が居なくなった (落ちた / こちらが起こし直す): 固まっていた物を、自動では読み込まない物として控える。
    /// `loaded_devices` を捨てる前に呼ぶ。
    pub(crate) fn set_stuck_plugin_aside(&mut self) {
        let Some(device) = self.ipc.stuck_plugin.take().and_then(|stuck| stuck.device) else { return };
        self.with_project(device.project, |app| {
            let id = device.device_id;
            let pipc = &mut app.cur.pipc;
            let was_loaded = pipc.loaded_devices.contains_key(&id) || pipc.pending_plugin_loads.get(&id).is_some_and(|load| load.lost);
            pipc.failed_plugin_loads.insert(id, PluginProblem::Stuck { was_loaded });
        });
    }

    /// 固まったので、ユーザーが頼むまで読み込まない物か。
    pub(crate) fn is_set_aside(&self, device_id: u64) -> bool {
        matches!(self.cur.pipc.failed_plugin_loads.get(&device_id), Some(PluginProblem::Stuck { .. }))
    }

    /// 固まっている host を起こし直し、固まった物のほかを読み直す。
    pub(crate) fn restart_stuck_plugin_host(&mut self) {
        let device = self.ipc.stuck_plugin.as_ref().and_then(|stuck| stuck.device).filter(|&d| self.has_reload_button(d));
        let name = device.and_then(|d| self.plugin_name_at(d));
        self.withdraw_stuck_note();
        self.recover_child(ChildKind::PluginHost, true);
        if let Some(name) = name {
            self.append_status(&format!("{name} は読み込んでいません (もう一度「再読込」で読み込みます)"));
        }
    }
}
