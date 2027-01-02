//! handler::plugin_sound — 外部プラグインが自分で持つプリセット: 一覧を集めるのと、曲の plugin へ読み込むの
//! (`docs/plan_browser.md` §4)。

use std::path::PathBuf;
use std::sync::Arc;

use common::model::ChainRef;
use common::plugin_preset::PresetAddr;

use crate::app_types::DeferredEdit;
use crate::device_addr::InsertAt;
use crate::event::AppEvent;
use crate::event_browser::BrowserEvent as Ev;
use crate::plugin_presets::{self, Listed};
use crate::state::AppData;

impl AppData {
    /// 集め始める (もう集めているなら、終わってからもう 1 度)。まだ何も出していなければ、先に前の控えを出す。ブラウザを開くまでは集めない。
    pub(crate) fn scan_plugin_presets(&mut self) {
        let b = &mut self.ui_ephemeral.browser;
        if !b.loaded {
            return;
        }
        if std::mem::replace(&mut b.collecting_presets, true) {
            b.collect_again = true;
            return;
        }
        let first = b.plugin_presets.is_empty();
        let cache = self.ui_prefs.app_dirs.as_ref().map(|d| d.plugin_presets());
        let skip: Vec<PathBuf> = self.ipc.plugin_db.iter().flat_map(|db| db.unreadable()).map(|u| u.path.clone()).collect();
        let (proxy, job) = (self.ipc.event_proxy.clone(), Arc::clone(&self.ipc.child_job));
        std::thread::spawn(move || {
            let send = |presets, done| proxy.send(AppEvent::Browser(Ev::PluginPresets { presets, done }));
            let old = cache.as_deref().and_then(plugin_presets::load);
            if let Some(old) = old.clone().filter(|_| first) {
                send(Some(plugin_presets::arrange(old)), false);
            }
            let Some(new) = crate::subprocess::scan_plugin_presets(&*job, &skip) else {
                tracing::warn!("plugin presets could not be collected; keeping the current list");
                return send(None, true);
            };
            // 検証用の起動は一部の場所しか見ないので、控えに書かない。
            if let Some(cache) = cache.filter(|_| !crate::background_run::is_verification() && old.as_ref() != Some(&new))
                && let Err(e) = plugin_presets::save(&cache, &new)
            {
                tracing::warn!(error = ?e, path = %cache.display(), "failed to save the plugin preset list");
            }
            send(Some(plugin_presets::arrange(new)), true);
        });
    }

    pub(crate) fn on_plugin_presets(&mut self, presets: Option<Vec<Listed>>, done: bool) {
        let b = &mut self.ui_ephemeral.browser;
        b.collecting_presets &= !done;
        if let Some(presets) = presets.filter(|new| *new != b.plugin_presets) {
            b.plugin_presets = presets;
            self.rebuild_browser_rows();
        }
        if done && std::mem::take(&mut self.ui_ephemeral.browser.collect_again) {
            self.scan_plugin_presets();
        }
    }

    /// プリセットを入れる。替える物があれば ([`Self::device_to_change`]) 替え、無ければプラグインを足す。足したらその id。
    pub(crate) fn insert_plugin_preset(&mut self, plugin_id: &str, addr: &PresetAddr, chain: ChainRef, at: InsertAt, open_gui: bool) -> Option<u64> {
        if let Some(device_id) = self.device_to_change(plugin_id, chain, at) {
            self.enqueue_deferred_edit(DeferredEdit::LoadPluginPreset { device_id, addr: addr.clone() });
            return None;
        }
        self.add_plugin_with_preset(plugin_id, chain, at, open_gui, Some(addr.clone()))
    }

    /// いまの設定を書き戻した後に: 音を替えて、載せ直す。
    pub(crate) fn load_plugin_preset_inner(&mut self, device_id: u64, addr: PresetAddr) {
        let changed = self.edit_song_checked(|song| song.plugin_by_id_mut(device_id).map(|p| p.take_sound(addr)).is_some());
        if changed {
            self.reconcile_plugins_with_song();
        }
    }
}
