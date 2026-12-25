//! handler::fm4_preset — 内蔵 FM シンセの音色の読み込み / 保存 / 改名 / 削除。
//!
//! 読み込みは 40 個の値をレーンの `default_value` へまとめて書く (オートメーションのカーブと変調の割り当てには
//! 触らない)。一覧で続けて試した分は 1 つの undo step (間に別の編集が挟まれば分かれる)。

use std::path::{Path, PathBuf};

use common::fm4_presets::{Category, factory};
use common::model::{AutomationTarget, LoadedPreset};
use common::recovery::DocId;

use crate::app::DeviceParamKey;
use crate::event_fm4_preset::Fm4PresetEvent as Ev;
use crate::fm4_preset_store::{self as store, UserPreset};
use crate::state::AppData;
use crate::state::fm4_preset::{Browser, Entry, PresetKey, SaveDialog, Tab, entries};
use crate::state::track_preset::RowAction;

impl AppData {
    pub(crate) fn handle_fm4_preset_event(&mut self, ev: Ev) {
        match ev {
            Ev::Open { device_id, anchor } => {
                self.reload_fm4_presets();
                self.cur.peph.fm4_preset.browser = Some(Browser {
                    device_id,
                    anchor,
                    tab: Tab::default(),
                    query: String::new(),
                    row_action: None,
                    reveal: true,
                    step: None,
                });
            }
            Ev::Close => self.cur.peph.fm4_preset.browser = None,
            Ev::SetTab(tab) => self.browse_fm4(|b| {
                b.tab = tab;
                b.row_action = None;
                b.reveal = true;
            }),
            Ev::SetQuery(query) => self.browse_fm4(|b| {
                b.query = query;
                b.row_action = None;
            }),
            Ev::Load(key) => self.load_from_browser(|visible, _| visible.iter().position(|e| e.key == key)),
            Ev::Move(by) => {
                self.load_from_browser(|visible, now| {
                    let last = visible.len().checked_sub(1)?;
                    Some(now.map_or(0, |i| i.saturating_add_signed(by as isize).min(last)))
                });
                self.browse_fm4(|b| b.reveal = true);
            }
            Ev::Step { device_id, by } => {
                self.reload_fm4_presets();
                let all = entries(&self.ui_prefs.fm4_presets);
                let last = all.len() - 1;
                let next = match self.current_fm4_preset(device_id, &all) {
                    Some(now) => (now as i32 + by).rem_euclid(all.len() as i32) as usize,
                    None if by < 0 => last,
                    None => 0,
                };
                let preset = loaded(all[next]);
                self.load_fm4_preset(device_id, preset);
            }
            Ev::BeginRename(id) => {
                let name = self.ui_prefs.fm4_presets.iter().find(|p| p.id == id).map(|p| p.name.clone());
                self.browse_fm4(|b| b.row_action = name.map(|name| RowAction::Rename { id, name }));
            }
            Ev::SetRename(new) => self.browse_fm4(|b| {
                if let Some(RowAction::Rename { name, .. }) = &mut b.row_action {
                    *name = new;
                }
            }),
            Ev::CommitRename => self.commit_fm4_rename(),
            Ev::AskDelete(id) => self.browse_fm4(|b| b.row_action = Some(RowAction::ConfirmDelete(id))),
            Ev::Delete(id) => self.change_fm4_files(|root| store::delete(root, id)),
            Ev::CancelRowAction => self.browse_fm4(|b| b.row_action = None),
            Ev::Save { device_id } => self.open_fm4_save(device_id),
            Ev::SetName(name) => self.edit_fm4_save(|d| {
                d.name = name;
                d.confirm_overwrite = false;
            }),
            Ev::SetCategory(category) => self.edit_fm4_save(|d| d.category = category),
            Ev::ConfirmSave => self.confirm_fm4_save(),
            Ev::CloseSave => self.cur.peph.fm4_preset.save = None,
        }
    }

    fn browse_fm4(&mut self, f: impl FnOnce(&mut Browser)) {
        if let Some(b) = &mut self.cur.peph.fm4_preset.browser {
            f(b);
        }
    }

    fn edit_fm4_save(&mut self, f: impl FnOnce(&mut SaveDialog)) {
        if let Some(d) = &mut self.cur.peph.fm4_preset.save {
            f(d);
        }
    }

    fn fm4_presets_root(&self) -> Option<PathBuf> {
        self.ui_prefs.app_dirs.as_ref().map(common::app_dirs::AppDirs::fm4_presets_dir)
    }

    fn reload_fm4_presets(&mut self) {
        self.ui_prefs.fm4_presets = store::load(self.ui_prefs.app_dirs.as_ref());
    }

    /// 最後に読み込んだ音色の名前と値。まだ読み込んでいなければ既定の音色 (付属の先頭と同じ値)。
    #[must_use]
    pub fn loaded_fm4_preset(&self, device_id: u64) -> (&str, &[f32]) {
        let Some(p) = self.plugin_node(device_id).and_then(|(p, _)| p.preset.as_deref()) else {
            return (factory()[0].name, &factory()[0].values);
        };
        let mine = self.ui_prefs.fm4_presets.iter().find(|u| Some(u.id) == p.id);
        (mine.map_or(&p.name, |u| &u.name), &p.values)
    }

    /// `list` の中で、最後に読み込んだ音色の位置。
    #[must_use]
    pub fn current_fm4_preset(&self, device_id: u64, list: &[Entry<'_>]) -> Option<usize> {
        let loaded = self.plugin_node(device_id).and_then(|(p, _)| p.preset.as_deref());
        let key = match loaded {
            None => PresetKey::Factory(0),
            Some(LoadedPreset { id: Some(id), .. }) => PresetKey::User(*id),
            Some(p) => PresetKey::Factory(factory().iter().position(|f| f.name == p.name)?),
        };
        list.iter().position(|e| e.key == key)
    }

    /// いまの値 (添字 = param id)。
    fn fm4_values(&self, device_id: u64) -> Option<Vec<f32>> {
        Some(self.plugin_params_panel(device_id)?.params.iter().map(|p| p.value_real as f32).collect())
    }

    /// 一覧で見えている音色から `pick` (今の位置を渡す) が選んだものを読み込む。
    fn load_from_browser(&mut self, pick: impl FnOnce(&[Entry<'_>], Option<usize>) -> Option<usize>) {
        let Some(b) = &self.cur.peph.fm4_preset.browser else { return };
        let (device_id, step) = (b.device_id, b.step);
        let visible = b.visible(&self.ui_prefs.fm4_presets);
        let Some(i) = pick(&visible, self.current_fm4_preset(device_id, &visible)) else { return };
        let preset = loaded(visible[i]);
        if let Some(step) = step {
            self.cur.song_doc.rejoin_step(step);
        }
        if self.load_fm4_preset(device_id, preset) {
            let step = self.cur.song_doc.event_scope();
            self.browse_fm4(|b| b.step = Some(step));
        }
    }

    /// 音色を読み込む。同じ音色をもう一度読み込むと、動かした値が元に戻る。何か変えたら `true`。
    fn load_fm4_preset(&mut self, device_id: u64, preset: LoadedPreset) -> bool {
        if !self.is_fm4(device_id) {
            return false;
        }
        let Some(owner) = self.plugin_node(device_id).map(|(_, owner)| owner) else { return false };
        let values = preset.values.clone();
        let target = |param_id| AutomationTarget::PluginParam { device_id, param_id, legacy_device_index: None };
        let writes = (0u32..).zip(&values).map(|(id, &v)| (target(id), f64::from(v))).collect();
        let written = self.write_param_lane_defaults(owner, writes);
        let named = self.edit_song_checked(|song| {
            let Some(inst) = song.plugin_by_id_mut(device_id) else { return false };
            let changed = inst.preset.as_deref() != Some(&preset);
            inst.preset = Some(Box::new(preset));
            changed
        });
        if written {
            // GUI の無い plugin は自分から値を報告しない (`set_plugin_param` と同じ)。
            for (param_id, value) in (0u32..).zip(values) {
                self.cur.pipc.plugin_param_values.insert(DeviceParamKey { device_id, param_id }, f64::from(value));
            }
            self.note_plugin_value_written(device_id);
        }
        written || named
    }

    fn commit_fm4_rename(&mut self) {
        let Some(b) = &self.cur.peph.fm4_preset.browser else { return };
        let Some(RowAction::Rename { id, name }) = &b.row_action else { return };
        let (id, name) = (*id, name.trim().to_string());
        let presets = &self.ui_prefs.fm4_presets;
        if presets.iter().any(|p| p.id != id && p.name == name) {
            self.ui_ephemeral.status_message = format!("「{name}」という名前の音色は既にあります");
            return;
        }
        match presets.iter().find(|p| p.id == id).filter(|p| !name.is_empty() && p.name != name) {
            Some(old) => {
                let renamed = UserPreset { name, ..old.clone() };
                self.change_fm4_files(|root| store::write(root, &renamed));
            }
            None => self.browse_fm4(|b| b.row_action = None),
        }
    }

    /// 置き場のファイルを変えて読み直す。できなければ理由を status に出す。
    fn change_fm4_files(&mut self, f: impl FnOnce(&Path) -> anyhow::Result<()>) {
        let Some(root) = self.fm4_presets_root() else { return };
        if let Err(e) = f(&root) {
            tracing::error!(error = %format!("{e:#}"), "failed to change fm4 presets");
            self.ui_ephemeral.status_message = format!("音色を変更できません: {e:#}");
        }
        self.reload_fm4_presets();
        self.browse_fm4(|b| b.row_action = None);
    }

    fn open_fm4_save(&mut self, device_id: u64) {
        self.cur.peph.fm4_preset.browser = None;
        if self.fm4_presets_root().is_none() {
            self.ui_ephemeral.status_message = "音色の置き場 (per-user データフォルダ) がありません".into();
            return;
        }
        self.reload_fm4_presets();
        let all = entries(&self.ui_prefs.fm4_presets);
        let current = self.current_fm4_preset(device_id, &all).map(|i| all[i]);
        // 自分の音色を直しているなら上書きしやすいように同じ名前、付属の音色からなら空。
        let name = current.filter(|e| matches!(e.key, PresetKey::User(_))).map_or_else(String::new, |e| e.name.to_string());
        let category = current.map_or(Category::EPiano, |e| e.category);
        self.cur.peph.fm4_preset.save = Some(SaveDialog { device_id, name, category, confirm_overwrite: false });
    }

    fn confirm_fm4_save(&mut self) {
        let Some(d) = &mut self.cur.peph.fm4_preset.save else { return };
        let name = d.name.trim().to_string();
        if name.is_empty() {
            return;
        }
        let same = self.ui_prefs.fm4_presets.iter().find(|p| p.name == name).map(|p| p.id);
        if same.is_some() && !d.confirm_overwrite {
            d.confirm_overwrite = true;
            return;
        }
        let (device_id, category) = (d.device_id, d.category);
        self.cur.peph.fm4_preset.save = None;
        let (Some(root), Some(values)) = (self.fm4_presets_root(), self.fm4_values(device_id)) else { return };
        let preset = UserPreset { id: same.unwrap_or_else(DocId::new), name, category, values };
        if let Err(e) = store::write(&root, &preset) {
            tracing::error!(error = %format!("{e:#}"), "failed to save fm4 preset");
            self.ui_ephemeral.status_message = format!("音色を保存できません: {e:#}");
            return;
        }
        self.reload_fm4_presets();
        self.ui_ephemeral.status_message = format!("音色「{}」を保存しました", preset.name);
        self.load_fm4_preset(device_id, LoadedPreset { id: Some(preset.id), name: preset.name, values: preset.values });
    }
}

fn loaded(e: Entry<'_>) -> LoadedPreset {
    let id = match e.key {
        PresetKey::User(id) => Some(id),
        PresetKey::Factory(_) => None,
    };
    LoadedPreset { id, name: e.name.to_string(), values: e.values.to_vec() }
}
