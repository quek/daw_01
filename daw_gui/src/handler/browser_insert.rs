//! handler::browser_insert — ブラウザで選んだもの / 運んできたものを曲へ入れる (`docs/plan_browser.md` §4)。入れ方は
//! それぞれの元の口 (ピッカーの追加 / 音色の読み込み / トラックプリセットの追加 / ファイルの取り込み) と同じで、ここは
//! 行き先だけを決める。全部で 1 undo step。

use std::path::PathBuf;

use common::model::{ChainRef, LoadedPreset, MASTER_TRACK_ID, TrackSlot};
use common::plugin_db::BUILTIN_ID_FM4;

use crate::app_types::{ImportTrackTarget, add_track_insert_index};
use crate::browser_index::FileKind;
use crate::device_addr::InsertAt;
use crate::event::AppEvent;
use crate::handler::import_files::ImportPlacement;
use crate::event_browser::BrowserDest;
use crate::event_launcher::LauncherRow;
use crate::state::AppData;
use crate::state::browser::ItemId;
use crate::state::fm4_preset::{PresetKey, entries};

impl AppData {
    pub(crate) fn insert_browser_items(&mut self, items: &[ItemId], dest: BrowserDest) {
        if items.is_empty() {
            return;
        }
        self.stop_browser_preview();
        let files = items.iter().filter_map(|i| i.as_file());
        let (songs, media): (Vec<PathBuf>, Vec<PathBuf>) =
            files.map(PathBuf::from).partition(|p| FileKind::of(p) == Some(FileKind::Project));
        // 足すたびに選択が変わるので、場所は先に 1 度だけ決める。
        let above = self.browser_preset_place(dest);
        self.insert_browser_devices(items, dest);
        for item in items {
            if let ItemId::TrackPreset(id) = item {
                self.insert_track_preset_above(*id, above);
            }
        }
        if !media.is_empty() {
            let (target, beat) = self.browser_file_target(dest);
            let at = self.begin_placement(target, beat);
            self.import_files_at(media, ImportPlacement { from_browser: true, ..at });
        }
        // 曲は 1 つだけ開く (何個も選んでいたら、最初のもの)。
        if let Some(path) = songs.into_iter().next() {
            self.handle_event(AppEvent::OpenRecent(path));
        }
    }

    /// デバイスと FM シンセの音色。何個でも同じチェーンへ、並びのとおりに入れる。
    fn insert_browser_devices(&mut self, items: &[ItemId], dest: BrowserDest) {
        let wanted = |i: &&ItemId| match i {
            ItemId::Device(id) => self.is_addable_device_id(id),
            ItemId::PluginPreset { plugin_id, .. } => self.is_addable_device_id(plugin_id),
            ItemId::Fm4(_) => true,
            _ => false,
        };
        let items: Vec<ItemId> = items.iter().filter(wanted).cloned().collect();
        if items.is_empty() {
            return;
        }
        let Some((chain, mut at)) = self.browser_chain(dest) else {
            self.ui_ephemeral.status_message = "入れるトラックを選んでください".into();
            return;
        };
        let track = self.cur.song_doc.song().chain_owner_track(chain).unwrap_or(MASTER_TRACK_ID);
        let (items, refused): (Vec<ItemId>, Vec<ItemId>) = items.into_iter().partition(|i| self.browser_item_fits(i, track));
        if !refused.is_empty() {
            self.ui_ephemeral.status_message = "マスターに入れられるのは、オーディオ FX と画面にかける映像 FX だけです".into();
        }
        // 窓を開くのは 1 つだけ入れたとき (何枚も重ねて開かない)。
        let open_gui = items.len() == 1;
        for item in &items {
            let added = match item {
                ItemId::Device(id) => self.add_plugin_from_db(id, chain, at, open_gui),
                ItemId::Fm4(key) => self.insert_fm4_preset(*key, chain, at, open_gui),
                ItemId::PluginPreset { plugin_id, addr } => self.insert_plugin_preset(plugin_id, addr, chain, at, open_gui),
                _ => None,
            };
            if let (Some(_), InsertAt::Index(i)) = (added, &mut at) {
                *i += 1;
            }
        }
    }

    /// `track` へ入れられるか。マスターに入るものはピッカーと同じ。
    #[must_use]
    pub(crate) fn browser_item_fits(&self, item: &ItemId, track: u32) -> bool {
        let master = track == MASTER_TRACK_ID;
        match item {
            ItemId::Device(id) | ItemId::PluginPreset { plugin_id: id, .. } if master => self.ui_ephemeral.plugin_picker_entries.iter().any(|e| e.id == *id && super::mixer::fits_master(e)),
            ItemId::Fm4(_) => !master,
            _ => true,
        }
    }

    /// 音色を入れる。トラックへ入れるなら、そこの FM シンセの音色を替える (選んでいる FM シンセがあればそれ)。無ければ / 位置を
    /// 指して落としたなら、FM シンセを足す。足したらその id。
    fn insert_fm4_preset(&mut self, key: PresetKey, chain: ChainRef, at: InsertAt, open_gui: bool) -> Option<u64> {
        let preset: LoadedPreset = entries(&self.ui_prefs.fm4_presets).into_iter().find(|e| e.key == key).map(super::fm4_preset::loaded)?;
        if let Some(device_id) = self.device_to_change(BUILTIN_ID_FM4, chain, at) {
            self.load_fm4_preset(device_id, preset);
            return None;
        }
        let device_id = self.add_plugin_from_db(BUILTIN_ID_FM4, chain, at, open_gui)?;
        self.load_fm4_preset(device_id, preset);
        Some(device_id)
    }

    /// 音色を入れるときに、替える device。トラックへ入れるときだけで、選んでいる `plugin_id`、無ければ最初の物。
    pub(super) fn device_to_change(&self, plugin_id: &str, chain: ChainRef, at: InsertAt) -> Option<u64> {
        let (InsertAt::Default, ChainRef::Track(track)) = (at, chain) else { return None };
        let devices = self.cur.song_doc.song().fx_chain_by_track_id(track)?;
        let here: Vec<u64> = common::model::plugins(devices).filter(|p| p.plugin_id == plugin_id).map(|p| p.id).collect();
        here.iter().find(|id| self.cur.selection.selected_device_ids.contains(id)).or(here.first()).copied()
    }

    /// デバイスの行き先。要ればトラックを足す。
    fn browser_chain(&mut self, dest: BrowserDest) -> Option<(ChainRef, InsertAt)> {
        let (chain, at) = match dest {
            BrowserDest::Chain { chain, index } => (chain, InsertAt::Index(index)),
            BrowserDest::Selected => (self.plugin_insert_chain(None)?, InsertAt::Default),
            BrowserDest::NewTrack => (ChainRef::Track(self.action_add_instrument_track()?), InsertAt::Default),
            BrowserDest::Drop { target: ImportTrackTarget::Track(id) | ImportTrackTarget::LauncherCell { track_id: id, .. }, .. } => {
                (ChainRef::Track(id), InsertAt::Default)
            }
            BrowserDest::Drop { target, .. } => (ChainRef::Track(self.add_instrument_track_at(target.new_track_slot())?), InsertAt::Default),
        };
        self.cur.song_doc.song().chain_devices(chain)?;
        // 入れた先のチェーンを見せる。
        if let Some(track) = self.cur.song_doc.song().chain_owner_track(chain) {
            self.focus_inspector_track(track);
        }
        Some((chain, at))
    }

    /// ファイルの着地先と、アレンジの拍 (`None` = 再生位置)。
    fn browser_file_target(&self, dest: BrowserDest) -> (ImportTrackTarget, Option<f64>) {
        let song = self.cur.song_doc.song();
        let on_track = |id: u32| song.track_by_id(id).map(|t| ImportTrackTarget::Track(t.id));
        let target = match dest {
            // マスターにはクリップを置けない。
            BrowserDest::Drop { target: ImportTrackTarget::Track(id), beat } => return (on_track(id).unwrap_or(ImportTrackTarget::NEW_TRACK_BOTTOM), beat),
            BrowserDest::Drop { target, beat } => return (target, beat),
            BrowserDest::Chain { chain, .. } => song.chain_owner_track(chain).and_then(on_track),
            BrowserDest::NewTrack => {
                let above = song.tracks.get(add_track_insert_index(&song.tracks, &self.cur.selection.selected_track_ids));
                above.map(|t| ImportTrackTarget::NewTrack { slot: TrackSlot::Before(t.id), scene_index: None })
            }
            BrowserDest::Selected => match self.launcher_focus_ring() {
                Some(crate::state::LauncherFocus { row: LauncherRow::Track(track_id), scene_index }) => {
                    u32::try_from(scene_index).ok().map(|scene_index| ImportTrackTarget::LauncherCell { track_id, scene_index })
                }
                _ => self.cursor_track_id().and_then(on_track),
            },
        };
        (target.unwrap_or(ImportTrackTarget::NEW_TRACK_BOTTOM), None)
    }

    /// トラックプリセットを、どのトラックの上に足すか (居ない id = 一番下)。
    fn browser_preset_place(&self, dest: BrowserDest) -> Option<u32> {
        let song = self.cur.song_doc.song();
        Some(match dest {
            BrowserDest::Selected | BrowserDest::NewTrack => return self.cursor_track_id(),
            BrowserDest::Chain { chain, .. } => return song.chain_owner_track(chain),
            BrowserDest::Drop { target: ImportTrackTarget::Track(id) | ImportTrackTarget::LauncherCell { track_id: id, .. }, .. } => id,
            BrowserDest::Drop { target, .. } => match target.new_track_slot() {
                TrackSlot::Before(id) => id,
                TrackSlot::After(id) => song.subtree_end(id).and_then(|i| song.tracks.get(i + 1)).map_or(u32::MAX, |t| t.id),
                TrackSlot::Bottom => u32::MAX,
            },
        })
    }
}
