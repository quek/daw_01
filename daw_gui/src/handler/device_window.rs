//! handler::device_window — 本体窓の中に浮かぶ画面 (内蔵シンセ・本体の中に出したプラグインエディタ) の開閉・重なり順と、
//! 内蔵シンセの param の表。Rack の Par の開閉は [`super::rack_view`]。
//!
//! 描くのは `view::device_windows`。値は Song の device が持ち (`PluginInstance::param_values`)、ここにあるのは「見方の都合」だけ (`*` は付かない)。

use common::model::{AutomationTarget, ParamRange};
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
    /// プラグインエディタの絵の倍率 (内蔵シンセは常に 1)。
    pub scale: f32,
}

/// 絵の倍率の範囲。
pub(crate) const SCALE_RANGE: (f32, f32) = (0.25, 4.0);

#[must_use]
pub(crate) fn clamp_scale(scale: f32) -> f32 {
    scale.clamp(SCALE_RANGE.0, SCALE_RANGE.1)
}

/// 既定の位置をずらす段のうち、空いている一番小さいもの。
fn free_cascade(windows: &[DeviceWindow]) -> usize {
    (0..).find(|n| windows.iter().all(|w| w.cascade != *n)).unwrap_or(0)
}

/// 本体の中へ絵を送る口が繋がっているか。
pub(crate) fn editors_reach_main() -> bool {
    crate::editor_link::connected()
}

/// daw_gui 自身が描く、本体窓の中に浮かぶ画面。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnWindow {
    Fm4,
    AutoFilter,
}

impl AppData {
    /// `device_id` が内蔵 FM シンセか。
    #[must_use]
    pub fn is_fm4(&self, device_id: u64) -> bool {
        self.plugin_node(device_id).is_some_and(|(p, _)| p.is_fm4())
    }

    /// `device_id` の画面を daw_gui 自身が描くなら、その種類。`None` の窓はプラグインのエディタ。
    #[must_use]
    pub fn own_window(&self, device_id: u64) -> Option<OwnWindow> {
        let (device, _) = self.par_device_node(device_id)?;
        if device.as_native().is_some_and(|n| n.kind() == common::model::NativeKind::AutoFilter) {
            return Some(OwnWindow::AutoFilter);
        }
        self.is_fm4(device_id).then_some(OwnWindow::Fm4)
    }

    /// `device_id` の param の表。host から届いた表が正で、内蔵シンセは表が静的に決まっているので、読み込み前・無効な
    /// トラックでも引ける。
    #[must_use]
    pub fn plugin_param_infos(&self, device_id: u64) -> &[PluginParamInfo] {
        match self.cur.pipc.plugin_params.get(&device_id) {
            Some(infos) => infos,
            None => self.plugin_node(device_id).and_then(|(p, _)| p.builtin_param_table()).unwrap_or(&[]),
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

    /// `target` の目盛と値域 ([`target_range`](common::automation::target_range) に、プラグインの実 min/max と内蔵シンセの
    /// 段を足したもの)。レーンの点を描く / 動かす / 写す所は、どこもこれで高さと値を行き来する。
    #[must_use]
    pub fn target_scale(&self, target: &AutomationTarget) -> ParamRange {
        match self.plugin_param_range(target) {
            Some((lo, hi)) if self.param_is_whole(target) => ParamRange::Whole { lo, hi },
            range => common::automation::target_range(target, range),
        }
    }

    /// `DeviceEvent::ToggleDeviceWindow`。
    pub(crate) fn toggle_device_window(&mut self, device_id: u64) {
        if self.device_window_open(device_id) {
            self.close_device_window(device_id);
        } else {
            self.open_device_window(device_id);
        }
    }

    /// ✕ / Ctrl+W / Esc。プラグインのエディタは、自分の窓にも出ていれば本体の中の絵だけを消し、出ていなければエディタごと
    /// 閉じる。
    pub(crate) fn close_device_window(&mut self, device_id: u64) {
        if self.cur.pipc.open_plugin_guis.contains_key(&device_id) && self.editor_in_main(device_id) {
            self.send_plugin(common::protocol::PluginCommand::CloseSlotGui { device: self.dev(device_id) });
        } else {
            self.hide_device_window(device_id);
        }
    }

    /// 開いている画面の並びを変える。プラグインのエディタの開閉はプラグインの側からも起きるので、手で画面を変えた
    /// ことにはせず、カメラ OFF で戻る見方にも書く。
    fn edit_device_windows(&mut self, device_id: u64, f: impl Fn(&mut Vec<DeviceWindow>)) {
        if self.own_window(device_id).is_some() {
            f(&mut self.cur.view.look.device_windows);
        } else {
            self.edit_look_everywhere(|look| f(&mut look.device_windows));
        }
    }

    /// 本体の中から消す。
    pub(crate) fn hide_device_window(&mut self, device_id: u64) {
        self.edit_device_windows(device_id, |windows| windows.retain(|w| w.device_id != device_id));
    }

    /// 開いているエディタの帳簿を空にする (host が落ちた / 曲を降ろした。窓はもう無い)。残すと、次の GUI ボタンが
    /// 「閉じる」として扱われる。
    pub(crate) fn forget_open_editors(&mut self) {
        let open = std::mem::take(&mut self.cur.pipc.open_plugin_guis);
        self.cur.camera.editors = Default::default();
        self.edit_look_everywhere(|look| look.device_windows.retain(|w| !open.contains_key(&w.device_id)));
    }

    /// `AppEvent::CloseAllDeviceWindows`: 全部のタブの浮かぶ画面と、自分の窓に出しているエディタを閉じる。
    pub(crate) fn close_all_device_windows(&mut self) {
        // エディタは plugin_host が閉じ、1 枚ごとに `SlotGuiClosed` が返ってくる。帳簿と本体の中の絵はそこで消す
        // (✕ と同じ。先回りして二重に管理しない)。
        self.send_plugin(common::protocol::PluginCommand::CloseAllSlotGuis);
        self.for_each_tab(|app| {
            let cur = &mut app.cur;
            let editors = &cur.pipc.open_plugin_guis;
            // カメラ OFF で戻る見方からも消す (戻ったときに、閉じた画面がまた出る)。`edit_look_everywhere` でないのは、
            // 手で画面を変えたことになるから (カメラは ✕ と同じく外れる)。
            for look in [Some(&mut cur.view.look), cur.view_base.as_mut().map(|b| &mut b.look)].into_iter().flatten() {
                look.device_windows.retain(|w| editors.contains_key(&w.device_id));
            }
        });
    }

    /// 利用者が開いた画面を一番上に出し、focus を渡す (エディタは、絵が出たら)。
    pub(crate) fn open_device_window(&mut self, device_id: u64) {
        self.ui_ephemeral.focus_on_open = Some(self.dev(device_id));
        let window = self.placed_device_window(device_id);
        self.edit_device_windows(device_id, |windows| {
            windows.retain(|w| w.device_id != device_id);
            windows.push(DeviceWindow { cascade: free_cascade(windows), ..window });
        });
    }

    /// 前に置いた所に出す画面。
    fn placed_device_window(&self, device_id: u64) -> DeviceWindow {
        let view = &self.cur.view;
        let place = view.plugin_editor_panels.get(&device_id).copied().unwrap_or_default();
        DeviceWindow {
            device_id,
            cascade: 0,
            beside_w: crate::view::track_inspector::panel_width(self),
            pos: place.pos,
            scale: place.scale.unwrap_or(1.0),
        }
    }

    /// 自分の窓だけに出しているエディタを、本体の中に映すときの画面。
    pub(crate) fn editors_in_own_windows(&self) -> Vec<DeviceWindow> {
        let for_shots = &self.cur.camera.editors.opened;
        let mut out: Vec<_> = self
            .cur
            .pipc
            .open_plugin_guis
            .iter()
            .filter(|(id, open)| !open.in_main && !for_shots.contains(id) && !self.device_window_open(**id))
            .map(|(id, _)| self.placed_device_window(*id))
            .collect();
        out.sort_unstable_by_key(|w| w.device_id);
        let mut shown = self.cur.view.look.device_windows.clone();
        for w in &mut out {
            w.cascade = free_cascade(&shown);
            shown.push(*w);
        }
        out
    }

    /// 自分の窓に出しているエディタがあるか (どのタブのものでも、窓は本体に重なりうる)。
    #[must_use]
    pub(crate) fn has_editor_in_own_window(&self) -> bool {
        let own = |cur: &crate::state::ProjectState| cur.pipc.open_plugin_guis.values().any(|open| !open.in_main);
        own(&self.cur) || self.tabs.parked.iter().any(own)
    }

    /// 開いているエディタを操作する所が本体の中か (開いていなければ、次に開く所)。
    #[must_use]
    pub fn editor_in_main(&self, device_id: u64) -> bool {
        self.cur.pipc.open_plugin_guis.get(&device_id).map_or_else(|| self.editor_opens_in_main(device_id), |e| e.in_main)
    }

    /// 本体の中に絵を出せるか。出せなければ、そう知らせる (別の窓を使う)。
    pub(crate) fn can_show_editors_in_main(&mut self) -> bool {
        let ok = editors_reach_main();
        if !ok {
            self.ui_ephemeral.status_message = "エディタを本体の中に出せないので、別の窓に出します".into();
        }
        ok
    }

    /// 本体の中に出そうとしたエディタの絵を、GPU に取り込めなかった。別の窓へ戻す (カメラのために開いたものは閉じる)。
    pub(crate) fn editor_cannot_show_in_main(&mut self, device: common::protocol::DeviceAddr) {
        self.with_project(device.project, |app| {
            if app.cur.camera.editors.opened.contains(&device.device_id) {
                app.ui_ephemeral.status_message = "この GPU では、エディタをカメラの画面に映せません".into();
                app.close_shot_editor(device.device_id);
                return;
            }
            app.ui_ephemeral.status_message = "この GPU ではエディタを本体の中に出せないので、別の窓に出します".into();
            let Some(open) = app.cur.pipc.open_plugin_guis.get_mut(&device.device_id) else { return };
            open.in_main = false;
            app.hide_device_window(device.device_id);
        });
    }

    /// エディタを次に本体の中で開くか (device ごとの選択、無ければ設定の既定)。
    #[must_use]
    pub fn editor_opens_in_main(&self, device_id: u64) -> bool {
        let chosen = self.cur.view.plugin_editor_panels.get(&device_id).and_then(|p| p.in_main);
        chosen.unwrap_or(self.ui_prefs.editors_in_main)
    }

    /// `DeviceEvent::SetEditorInMain`。窓への指示は、次のフレームの [`Self::sync_plugin_editors`] が送る。
    pub(crate) fn set_editor_in_main(&mut self, device_id: u64, in_main: bool) {
        self.cur.view.plugin_editor_panels.entry(device_id).or_default().in_main = Some(in_main);
        if !self.cur.pipc.open_plugin_guis.contains_key(&device_id) || (in_main && !self.can_show_editors_in_main()) {
            return;
        }
        if let Some(open) = self.cur.pipc.open_plugin_guis.get_mut(&device_id) {
            open.in_main = in_main;
        }
        if in_main {
            self.open_device_window(device_id);
        } else {
            self.hide_device_window(device_id);
        }
    }

    /// 本体の中に出しているエディタの絵 (まだ来ていなければ `None`)。
    #[must_use]
    pub fn editor_panel(&self, device_id: u64) -> Option<&crate::state::editor_panel::EditorPanel> {
        self.ui_ephemeral.editor_panels.get(&self.dev(device_id))
    }

    #[must_use]
    pub fn device_window_open(&self, device_id: u64) -> bool {
        self.cur.view.look.device_windows.iter().any(|w| w.device_id == device_id)
    }

    /// いま描く浮かぶ画面 (下から上)。消えた device・無効なトラックの device は飛ばす (undo で戻れば、また出る)。
    pub fn shown_device_windows(&self) -> impl DoubleEndedIterator<Item = DeviceWindow> + '_ {
        let shown = |w: &DeviceWindow| {
            self.is_live_device(w.device_id) && (self.own_window(w.device_id).is_some() || self.editor_panel(w.device_id).is_some())
        };
        self.cur.view.look.device_windows.iter().copied().filter(shown)
    }

    /// 動かした画面の位置を決める。カメラが画面を持っている間はその場限りで、プロジェクトには残さない。
    pub(crate) fn move_device_window(&mut self, device_id: u64, rect: daw_ui_renderer::Rect) {
        let pos = Some((rect.x.round(), rect.y.round()));
        if let Some(w) = self.cur.view.look.device_windows.iter_mut().find(|w| w.device_id == device_id) {
            w.pos = pos;
        }
        if self.cur.view_base.is_some() {
            return;
        }
        self.cur.view.plugin_editor_panels.entry(device_id).or_default().pos = pos;
    }

    /// 本体の中のエディタの絵の倍率を変える (左上は動かさない)。
    pub(crate) fn scale_device_window(&mut self, device_id: u64, scale: f32) {
        let scale = clamp_scale(scale);
        if let Some(w) = self.cur.view.look.device_windows.iter_mut().find(|w| w.device_id == device_id) {
            w.scale = scale;
        }
        if self.cur.view_base.is_none() {
            self.cur.view.plugin_editor_panels.entry(device_id).or_default().scale = Some(scale);
        }
    }

    /// 本体の中のエディタの大きさ (プラグインの px) を、プラグイン自身に変えさせる。絵の大きさは、プラグインが描き直した
    /// ときに変わる。
    pub(crate) fn resize_plugin_editor(&mut self, device_id: u64, (width, height): (u32, u32)) {
        self.send_plugin(common::protocol::PluginCommand::ResizeSlotGui { device: self.dev(device_id), width, height });
    }

    /// 設定の「エディタを本体の中で開く」。開いているエディタは動かさない。
    pub(crate) fn set_editors_in_main(&mut self, on: bool) {
        self.ui_prefs.editors_in_main = on;
        self.persist_app_config();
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
        for (id, format, has_window) in [
            (common::plugin_db::BUILTIN_ID_FM4, PluginFormat::Builtin, false),
            (common::plugin_db::BUILTIN_ID_PIANO, PluginFormat::Builtin, false),
            ("com.example.synth", PluginFormat::Clap, true),
        ] {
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

    /// 内蔵のピアノの値は、host の返事を待たずに既定値と単位で出る。
    #[test]
    fn the_piano_shows_its_values_with_units() {
        let mut app = crate::test_support::headless_app();
        let track = app.cur.song_doc.song().tracks[0].id;
        let mut device_id = 0;
        app.edit_song(|song| {
            let mut inst = PluginInstance::new(common::plugin_db::BUILTIN_ID_PIANO.into(), PluginFormat::Builtin);
            inst.id = song.alloc_device_id();
            device_id = inst.id;
            song.insert_device(ChainRef::Track(track), 0, Device::Plugin(inst));
        });
        let panel = app.plugin_params_panel(device_id).expect("Par");
        assert_eq!(panel.params.len(), common::piano::PARAMS);
        let shown = |param_id: u32| {
            let target = common::model::AutomationTarget::PluginParam { device_id, param_id, legacy_device_index: None };
            app.value_text(&target, panel.params[param_id as usize].value_real, crate::state::param_texts::TextSite::Base)
        };
        assert_eq!([shown(common::piano::UNISON), shown(common::piano::HARDNESS)], ["0.8 c", "50.0"]);
    }

    /// Ctrl+Shift+W: 内蔵シンセの画面はその場で消え、エディタの絵は host が閉じた後に消える。カメラ OFF で戻る見方にも残らない。
    #[test]
    fn closing_everything_leaves_nothing_in_the_view_behind_the_camera() {
        let mut app = crate::test_support::headless_app();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        app.ipc.plugin_tx = Some(tx);
        let track = app.cur.song_doc.song().tracks[0].id;
        let mut add = |id: &str, format| {
            app.edit_song(|song| {
                let mut inst = PluginInstance::new(id.into(), format);
                inst.id = song.alloc_device_id();
                let device_id = inst.id;
                song.insert_device(ChainRef::Track(track), 0, Device::Plugin(inst));
                device_id
            })
            .unwrap()
        };
        let (own, editor) = (add(common::plugin_db::BUILTIN_ID_FM4, PluginFormat::Builtin), add("com.example.synth", PluginFormat::Clap));
        let open = crate::state::project::OpenEditor { title: "Synth".into(), route: common::protocol::EditorRoute::WINDOW, in_main: true };
        app.cur.pipc.open_plugin_guis.insert(editor, open);
        app.open_device_window(own);
        app.open_device_window(editor);
        app.cur.view_base = Some(crate::state::camera::ScreenState::capture(&app.cur));
        let windows = |app: &crate::app::AppData| {
            let ids = |look: &crate::state::camera::ScreenLook| look.device_windows.iter().map(|w| w.device_id).collect::<Vec<_>>();
            (ids(&app.cur.view.look), ids(&app.cur.view_base.as_ref().expect("カメラが ON").look))
        };
        assert_eq!(windows(&app), (vec![own, editor], vec![own, editor]));
        app.handle_event(crate::app::AppEvent::CloseAllDeviceWindows);
        assert_eq!(windows(&app), (vec![editor], vec![editor]));
        assert!(std::iter::from_fn(|| rx.try_recv().ok()).any(|c| matches!(c, PluginCommand::CloseAllSlotGuis)));
        app.on_gui_closed(editor);
        assert_eq!(windows(&app), (vec![], vec![]));
    }
}
