//! handler::device_window — 本体窓の中に浮かぶ内蔵シンセの画面の開閉・重なり順と、内蔵シンセの param の表。
//! Rack の Par の開閉は [`super::rack_view`]。
//!
//! 描くのは `view::fm4`。値は Song のレーンが持ち、ここにあるのは「見方の都合」だけ (`*` は付かない)。

use common::model::AutomationTarget;
use common::protocol::{PluginParamInfo, plugin_param_flags};

use crate::state::AppData;

/// 開いている浮かぶ画面 1 枚。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DeviceWindow {
    pub device_id: u64,
    /// 他の画面に重ならないようにずらす段数 (開いたときに空いていた一番小さい段)。
    pub cascade: usize,
    /// 開いたときのインスペクタの幅。まだ動かしていない画面はこの右隣に出す (後でインスペクタの幅を変えても動かない)。
    pub beside_w: f32,
    /// 左上の位置 (px)。まだ動かしていなければ `None`。
    pub pos: Option<(f32, f32)>,
}

impl AppData {
    /// `device_id` が内蔵 FM シンセか。
    #[must_use]
    pub fn is_fm4(&self, device_id: u64) -> bool {
        self.plugin_node(device_id).is_some_and(|(p, _)| p.plugin_id == common::plugin_db::BUILTIN_ID_FM4)
    }

    /// `device_id` の param の表。host から届いた表が正で、内蔵シンセは表が静的に決まっているので、読み込み前・無効な
    /// トラックでも引ける。
    #[must_use]
    pub fn plugin_param_infos(&self, device_id: u64) -> &[PluginParamInfo] {
        match self.cur.pipc.plugin_params.get(&device_id) {
            Some(infos) => infos,
            None if self.is_fm4(device_id) => common::fm4::param_table(),
            None => &[],
        }
    }

    /// `device_id` の `param_id` の情報 ([`Self::plugin_param_infos`] と同じ出所)。
    #[must_use]
    pub fn plugin_param_info(&self, device_id: u64, param_id: u32) -> Option<&PluginParamInfo> {
        let from_host = self.cur.pipc.plugin_params.info(device_id, param_id);
        from_host.or_else(|| self.plugin_param_infos(device_id).iter().find(|i| i.id == param_id))
    }

    /// 整数だけを取る値か (書く側も見せる側も四捨五入する)。内蔵シンセの段階式だけ — 他の plugin の段階式は、段が
    /// 整数とは限らない (VST3 は 0..=1)。
    #[must_use]
    pub fn param_is_whole(&self, target: &AutomationTarget) -> bool {
        let AutomationTarget::PluginParam { device_id, param_id, .. } = target else { return false };
        self.plugin_param_info(*device_id, *param_id).is_some_and(|i| i.flags & plugin_param_flags::STEPPED != 0)
            && self.plugin_node(*device_id).is_some_and(|(p, _)| p.song_owns_param_values())
    }

    /// `DeviceEvent::ToggleDeviceWindow`。開いたら一番上に出す。
    pub(crate) fn toggle_device_window(&mut self, device_id: u64) {
        let open = self.device_window_open(device_id);
        let beside_w = crate::view::track_inspector::panel_width(self);
        // 位置は外部プラグインの窓と同じ置き場でプロジェクトに残る。
        let pos = self.cur.view.plugin_editor_windows.get(&device_id).map(|g| (g.x as f32, g.y as f32));
        let windows = &mut self.cur.view.look.device_windows;
        windows.retain(|w| w.device_id != device_id);
        if !open {
            let cascade = (0..).find(|n| windows.iter().all(|w| w.cascade != *n)).unwrap_or(0);
            windows.push(DeviceWindow { device_id, cascade, beside_w, pos });
        }
    }

    #[must_use]
    pub fn device_window_open(&self, device_id: u64) -> bool {
        self.cur.view.look.device_windows.iter().any(|w| w.device_id == device_id)
    }

    /// いま描く浮かぶ画面 (下から上)。消えた device・無効なトラックの device は飛ばす (undo で戻れば、また出る)。
    pub fn shown_device_windows(&self) -> impl DoubleEndedIterator<Item = DeviceWindow> + '_ {
        let shown = |w: &DeviceWindow| self.is_fm4(w.device_id) && self.is_live_device(w.device_id);
        self.cur.view.look.device_windows.iter().copied().filter(shown)
    }

    /// 動かした画面の位置を決める。カメラが画面を持っている間はその場限りで、プロジェクトには残さない。
    pub(crate) fn move_device_window(&mut self, device_id: u64, geometry: common::model::EditorWindowGeometry) {
        if let Some(w) = self.cur.view.look.device_windows.iter_mut().find(|w| w.device_id == device_id) {
            w.pos = Some((geometry.x as f32, geometry.y as f32));
        }
        if self.cur.view_base.is_none() {
            self.cur.view.plugin_editor_windows.insert(device_id, geometry);
        }
    }

    /// 押した画面を一番上へ。
    pub(crate) fn raise_device_window(&mut self, device_id: u64) {
        let windows = &mut self.cur.view.look.device_windows;
        if let Some(i) = windows.iter().position(|w| w.device_id == device_id) {
            windows[i..].rotate_left(1);
        }
    }

    /// FM シンセの Par でエンベロープを見ている行 (`common::fm4::env_param` の添字)。
    #[must_use]
    pub fn fm4_selected_env(&self, device_id: u64) -> usize {
        self.cur.view.look.fm4_selected_env.get(&device_id).map_or(0, |i| (*i).min(common::fm4::ENVS - 1))
    }
}

#[cfg(test)]
mod tests {
    use common::model::{ChainRef, Device, PluginInstance, RackPanelKey};
    use common::plugin_format::PluginFormat;
    use common::protocol::PluginCommand;

    /// 挿した直後の自動オープン: 窓の無い内蔵シンセは host へ窓を頼まず Par を開く。窓のある plugin は今までどおり。
    #[test]
    fn auto_open_shows_the_panel_only_for_plugins_without_a_window() {
        for (id, format, has_window) in
            [(common::plugin_db::BUILTIN_ID_FM4, PluginFormat::Builtin, false), ("com.example.synth", PluginFormat::Clap, true)]
        {
            let mut app = crate::test_support::headless_app();
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            app.ipc.plugin_tx = Some(tx);
            let track = app.cur.song_doc.song().tracks[0].id;
            let mut device_id = 0;
            app.edit_song(|song| {
                let mut inst = PluginInstance::new(id.into(), format);
                inst.id = song.alloc_device_id();
                device_id = inst.id;
                song.insert_device(ChainRef::Track(track), 0, Device::Plugin(inst));
            });
            app.cur.pipc.gui_open_requests.push(device_id);
            app.drain_pending_gui_opens();
            let asked = std::iter::from_fn(|| rx.try_recv().ok()).any(|c| matches!(c, PluginCommand::OpenSlotGuiEmbedded { .. }));
            assert_eq!(asked, has_window, "{id}");
            assert_eq!(app.cur.view.look.open_rack_panels.contains(&RackPanelKey::Device(device_id)), !has_window, "{id}");
        }
    }
}
