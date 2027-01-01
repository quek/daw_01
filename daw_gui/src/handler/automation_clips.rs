//! handler::automation_clips — レーンのクリップの操作 (コピー / 貼り付け / ドラッグ / 端 / 独立化 / 新規)。
//!
//! クリップは中身への窓で、窓の操作は中身に触らない。レーンへ置く口は [`AutomationLane::place_clip`] だけで、そこに
//! 居たクリップは上書きされる (どちらもアレンジのクリップと同じ)。目盛の違うレーンへ運ぶときは、画面で同じ形に見える
//! 値へ写した新しい中身にする ([`LaneCarrier`])。

use std::collections::HashMap;

use common::model::{
    AutomationClip, AutomationClipKey, AutomationContent, AutomationLaneKey, AutomationTarget, ClipContent, ContentId,
    MASTER_TRACK_ID, MIN_CLIP_LEN_BEATS, ParamRange, Song,
};

use crate::app_types::{AutomationClipDrop, DEFAULT_CLIP_LENGTH, EditSurface, ResizeAutomationClipEntry};
use crate::clipboard::{AutomationClipCopy, ClipboardEnvelope, ClipboardPayload, FollowingAutomation};
use crate::event_launcher::LauncherCellKey;
use crate::event_range::RangeMoveMode;
use crate::state::AppData;
use crate::widgets::arrangement::ArrangementRowKey;

/// レーンの目盛の表 ([`AppData::lane_scales`])。
pub(crate) type LaneScales = HashMap<AutomationLaneKey, ParamRange>;

/// クリップをレーンからレーンへ運ぶ 1 回の操作。目盛の違うレーンへは、画面で同じ形に見える値へ写した中身を持たせる。
/// 同じ中身のクリップをまとめて運ぶと、写しも 1 つを共有する。
pub(crate) struct LaneCarrier {
    scales: LaneScales,
    /// (元の中身, 元の目盛, 行き先の目盛) と、その写し。
    copies: Vec<((ContentId, ParamRange, ParamRange), ContentId)>,
    /// 目盛が分からず、運ばなかったクリップがある。
    refused: bool,
}

impl LaneCarrier {
    /// `from` のレーンに居た `clip` を `to` のレーンで使えるようにする。目盛の分からないレーンとの間では運べず `false`
    /// (0〜1 とみなして写すと、値が端に潰れる)。
    pub(crate) fn carry(
        &mut self,
        song: &mut Song,
        clip: &mut AutomationClip,
        from: AutomationLaneKey,
        to: AutomationLaneKey,
    ) -> bool {
        if from == to {
            return true;
        }
        let (Some(&from), Some(&to)) = (self.scales.get(&from), self.scales.get(&to)) else {
            self.refused = true;
            return false;
        };
        if from == to {
            return true;
        }
        let key = (clip.content_id, from, to);
        clip.content_id = if let Some((_, copy)) = self.copies.iter().find(|(k, _)| *k == key) {
            *copy
        } else {
            let copy = song.fork_content(clip.content_id);
            song.rescale_content(copy, from, to);
            self.copies.push((key, copy));
            copy
        };
        true
    }
}

/// クリップ群をそれぞれのレーンに置く。戻り値は置き終わった後に居るもの (後から置いたものに覆われれば居ない)。
fn place_all(song: &mut Song, clips: Vec<(AutomationLaneKey, AutomationClip)>) -> Vec<AutomationClipKey> {
    let mut keys = Vec::with_capacity(clips.len());
    for (k, clip) in clips {
        if let Some(lane) = song.automation_lane_by_key_mut(k.track, k.lane) {
            keys.push(AutomationClipKey { track: k.track, lane: k.lane, clip: lane.place_clip(clip) });
        }
    }
    keys.retain(|k| {
        song.automation_lane_by_key(k.track, k.lane).is_some_and(|lane| lane.clip_index_by_id(k.clip).is_some())
    });
    keys
}

/// アレンジのクリップを抜き取る。
fn take_clip(song: &mut Song, key: AutomationClipKey) -> Option<AutomationClip> {
    let lane = song.automation_lane_by_key_mut(key.track, key.lane)?;
    let at = lane.clip_index_by_id(key.clip)?;
    Some(lane.clips.remove(at))
}

impl AppData {
    /// レーンの縦の目盛。読み込めていないプラグインのレーンは、値の範囲が分からないので `None`。
    pub(crate) fn lane_scale(&self, key: AutomationLaneKey) -> Option<ParamRange> {
        let lane = self.cur.song_doc.song().automation_lane_by_key(key.track, key.lane)?;
        let known = match lane.target {
            AutomationTarget::PluginParam { .. } => self.plugin_param_range(&lane.target).is_some(),
            _ => true,
        };
        known.then(|| self.target_scale(&lane.target))
    }

    /// [`Self::lane_scale`]。分からなければ理由を知らせる。
    pub(crate) fn lane_scale_or_say(&mut self, key: AutomationLaneKey) -> Option<ParamRange> {
        let scale = self.lane_scale(key);
        if scale.is_none() {
            self.say_unknown_scale();
        }
        scale
    }

    pub(crate) fn say_unknown_scale(&mut self) {
        self.ui_ephemeral.status_message = "プラグインを読み込めていないので、値の範囲が分からず編集できません".into();
    }

    /// 目盛の分かるレーンの表 (プラグインの値域は Song に無いので、編集を始める前に引いておく)。
    pub(crate) fn lane_scales(&self, keys: impl IntoIterator<Item = AutomationLaneKey>) -> LaneScales {
        keys.into_iter().filter_map(|key| Some((key, self.lane_scale(key)?))).collect()
    }

    /// 編集面 `surface` で選んでいるオートメーションに、目盛の分からないレーンのものがあるか。写しは画面での高さで運ぶので
    /// 作れない。
    pub(crate) fn selection_lacks_scale(&self, surface: EditSurface) -> bool {
        let sel = &self.cur.selection;
        let lanes: Vec<AutomationLaneKey> = match surface {
            EditSurface::AutomationPoints => {
                self.live_automation_points().iter().map(|k| k.clip.lane_key()).collect()
            }
            EditSurface::AutomationClips => {
                let song = self.cur.song_doc.song();
                let left = sel.selected_automation_clips.iter().filter(|k| song.automation_clip(**k).is_some());
                left.map(|k| k.lane_key()).collect()
            }
            EditSurface::LauncherCells => {
                self.selected_launcher_cells().iter().filter_map(|cell| cell.row().lane_key()).collect()
            }
            // トラックの行が入っていれば、オートメーションは値のまま運ぶ ([`FollowingAutomation`])。
            EditSurface::TimeRange if sel.time.as_ref().is_some_and(|t| t.track_row_ids().next().is_none()) => {
                self.arrangement_selected_automation_clip_refs().iter().map(|k| k.lane_key()).collect()
            }
            _ => Vec::new(),
        };
        lanes.into_iter().any(|key| self.lane_scale(key).is_none())
    }

    /// `keys` のレーンの間でクリップを運ぶ操作を始める。
    pub(crate) fn lane_carrier(&self, keys: impl IntoIterator<Item = AutomationLaneKey>) -> LaneCarrier {
        LaneCarrier { scales: self.lane_scales(keys), copies: Vec::new(), refused: false }
    }

    /// 運び終えた。目盛が分からず残したクリップがあれば、理由を知らせる。
    pub(crate) fn finish_carrying(&mut self, carrier: &LaneCarrier) {
        if carrier.refused {
            self.say_unknown_scale();
        }
    }

    /// クリップを選ぶ。選択の SSoT は範囲 1 本なので、**範囲もそのクリップ群へ張り直す** (飛ばすと、前に選んでいた
    /// MIDI クリップが選択表示のまま残り、`Z` や `D` がそちらに効く)。
    pub(crate) fn select_automation_clips(&mut self, keys: Vec<AutomationClipKey>) {
        self.select_automation_clip_range(&keys);
        if !keys.is_empty() {
            self.cur.selection.last_edit_select = Some(EditSurface::AutomationClips);
        }
        self.cur.selection.selected_automation_clips = keys;
    }

    /// 選んでいるオートメーションクリップの代表 ([`Self::selected_clip_ref`] のレーン版。レーンの行が開いているものだけ)。
    /// ランチャーのセルを選んでいればその最初、でなければ選んだクリップ (範囲だけ張ったときは、範囲に掛かるもの) の
    /// 一番早いもの。
    #[must_use]
    pub(crate) fn selected_automation_clip_ref(&self) -> Option<AutomationClipKey> {
        let open = |k: &AutomationClipKey| self.automation_lane_is_open(k.lane_key());
        if self.has_live_launcher_cells() {
            let lane_cell = |cell| match cell {
                LauncherCellKey::Lane(k) => Some(k),
                LauncherCellKey::Track(_) => None,
            };
            return self.live_launcher_cells().into_iter().filter_map(lane_cell).find(open);
        }
        // 範囲は選んだクリップ群の外接区間なので、間に居る選んでいないクリップにも掛かる。
        let picked = &self.cur.selection.selected_automation_clips;
        self.arrangement_selected_automation_clip_refs()
            .into_iter()
            .filter(|k| picked.is_empty() || picked.contains(k))
            .find(open)
    }

    /// 選択中のクリップ群を clipboard の JSON に (拍は最も早いクリップの頭から数える)。戻り値は `(json, 個数)`。
    pub fn copy_automation_clips_clip(&self) -> Option<(String, usize)> {
        let song = self.cur.song_doc.song();
        let resolve = |k: &AutomationClipKey| {
            Some((k.lane_key(), song.automation_lane_by_key(k.track, k.lane)?.clip_by_id(k.clip)?.clone()))
        };
        let clips: Vec<_> = self.cur.selection.selected_automation_clips.iter().filter_map(resolve).collect();
        let first = clips.iter().map(|(_, c)| c.start_beat).reduce(f64::min)?;
        self.automation_clips_json(&clips, first)
    }

    /// クリップ群を clipboard の JSON に (拍は `origin` から数える)。レーンの並びは、行の隔たり ([`Self::rows_with`]) で
    /// 運ぶ。目盛の分からないレーンのものが混じれば `None` (高さを写せない)。
    pub(crate) fn automation_clips_json(
        &self,
        clips: &[(AutomationLaneKey, AutomationClip)],
        origin: f64,
    ) -> Option<(String, usize)> {
        let song = self.cur.song_doc.song();
        let rows = self.rows_with(clips.iter().map(|(key, _)| *key));
        let row = |key: &AutomationLaneKey| rows.iter().position(|k| k == key);
        let top = clips.iter().filter_map(|(key, _)| row(key)).min()?;
        let copy = |(key, clip): &(AutomationLaneKey, AutomationClip)| {
            let copy = AutomationClipCopy::of(song, clip, self.lane_scale(*key)?, clip.start_beat - origin);
            Some(AutomationClipCopy { lane_offset: row(key)? - top, source_lane: Some(*key), ..copy })
        };
        let copies: Vec<AutomationClipCopy> = clips.iter().map(copy).collect::<Option<_>>()?;
        let count = copies.len();
        let payload = ClipboardPayload::AutomationClips(copies);
        Some((ClipboardEnvelope::new(self.clipboard_source(), payload).to_json()?, count))
    }

    /// アレンジに行が出ているレーン (上から)。
    fn shown_lanes(&self) -> Vec<AutomationLaneKey> {
        let lane = |row: &crate::widgets::arrangement::ArrangementRow| match row.key {
            ArrangementRowKey::Lane(key) => Some(key),
            ArrangementRowKey::Track(_) => None,
        };
        self.cur.peph.last_arrange_rows.iter().filter_map(lane).collect()
    }

    /// 行が出ているレーンに `keys` のレーンも並べたもの (上から)。閉じたトラックのレーンは開いたときに居る所、隠した
    /// レーンは最後に置く。
    fn rows_with(&self, keys: impl Iterator<Item = AutomationLaneKey>) -> Vec<AutomationLaneKey> {
        let song = self.cur.song_doc.song();
        let hidden = &self.cur.view.look.hidden_automation_lanes;
        let shown = self.shown_lanes();
        let keys: Vec<AutomationLaneKey> = keys.collect();
        let mut rows = Vec::new();
        for track in std::iter::once(MASTER_TRACK_ID).chain(song.tracks.iter().map(|t| t.id)) {
            let opened = keys.iter().any(|k| k.track == track);
            for lane in song.param_stores(track).map_or(&[][..], |(lanes, _)| lanes) {
                let key = AutomationLaneKey { track, lane: lane.id };
                if shown.contains(&key) || (opened && !hidden.contains(&key)) {
                    rows.push(key);
                }
            }
        }
        for key in keys {
            if !rows.contains(&key) {
                rows.push(key);
            }
        }
        rows
    }

    /// 写しをマウスの下のレーン `lane_key` の `at_beat` (曲の拍、snap 済み) から貼り、貼ったクリップ群を選択にする。
    /// 何本かのレーンから写したものは、貼り先から下のレーンへ順に入る。写した一番上のレーンに貼れば、どれも元のレーンへ
    /// 戻る (閉じているレーンのものも)。中身は元と共有しない (値は対象に依るので)。戻り値は貼った個数 (レーンが
    /// 足りなければ、写しの個数より少ない)。
    pub fn paste_automation_clips_at(
        &mut self,
        clips: Vec<AutomationClipCopy>,
        source_project_id: u64,
        lane_key: AutomationLaneKey,
        at_beat: f64,
    ) -> usize {
        let shown = self.shown_lanes();
        let below = shown.iter().skip_while(|k| **k != lane_key).skip(1);
        let below: Vec<AutomationLaneKey> = std::iter::once(&lane_key).chain(below).copied().collect();
        let back = source_project_id == self.cur.song_doc.song().project_id
            && clips.iter().any(|c| c.lane_offset == 0 && c.source_lane == Some(lane_key));
        let dest = |copy: &AutomationClipCopy| if back { copy.source_lane } else { below.get(copy.lane_offset).copied() };
        let scales = self.lane_scales(clips.iter().filter_map(dest));
        let mut keys = Vec::new();
        self.edit_song_checked(|song| {
            // 元で中身を共有していたクリップどうしは、同じ目盛のレーンへ貼った先でも共有する。
            let mut contents: Vec<((ContentId, ParamRange), ContentId)> = Vec::new();
            let mut placed = Vec::new();
            for copy in &clips {
                let Some((dest, scale)) = dest(copy).and_then(|k| Some((k, *scales.get(&k)?))) else {
                    continue;
                };
                let key = (copy.source_content_id, scale);
                let shared = contents.iter().find(|(k, _)| *k == key).map(|(_, id)| *id);
                let content_id = shared.unwrap_or_else(|| copy.add_content(song, scale));
                if shared.is_none() {
                    contents.push((key, content_id));
                }
                placed.push((dest, copy.to_clip((at_beat + copy.start_beat).max(0.0), content_id)));
            }
            keys = place_all(song, placed);
            !keys.is_empty()
        });
        let pasted = keys.len();
        if pasted > 0 {
            self.cur.selection.selected_automation_points.clear();
            self.select_automation_clips(keys);
        }
        pasted
    }

    /// クリップと一緒に写したオートメーションを、元のレーンの `at_beat` から置く (範囲の複製と同じ置き方)。`anchor` は
    /// 写しの一番上の行を貼ったトラック。戻り値は置いた数 (元のトラックでなければ 0)。
    pub(crate) fn paste_following_automation(&mut self, following: &FollowingAutomation, anchor: u32, at_beat: f64) -> usize {
        if anchor != following.top_track {
            return 0;
        }
        let mut placed = 0;
        self.edit_song_checked(|song| {
            let mut remade: HashMap<ContentId, ContentId> = HashMap::new();
            for (key, clips) in &following.lanes {
                if song.automation_lane_by_key(key.track, key.lane).is_none() {
                    continue; // 写した後にレーンが消えた。
                }
                let mut pieces = Vec::with_capacity(clips.len());
                for clip in clips {
                    // 元の中身が残っていれば共有する (一緒に貼ったクリップと同じ)。
                    let content_id = if song.clip_contents.contains_key(&clip.content_id) {
                        clip.content_id
                    } else if let Some(made) = remade.get(&clip.content_id) {
                        *made
                    } else if let Some((content, name)) = following.contents.get(&clip.content_id) {
                        let made = song.alloc_content(content.clone(), name.clone());
                        remade.insert(clip.content_id, made);
                        made
                    } else {
                        continue;
                    };
                    pieces.push(AutomationClip { id: 0, start_beat: at_beat + clip.start_beat, content_id, ..clip.clone() });
                }
                placed += pieces.len();
                if let Some(lane) = song.automation_lane_by_key_mut(key.track, key.lane) {
                    lane.fill_range(at_beat, at_beat + following.span_beats, pieces);
                }
            }
            placed > 0
        });
        placed
    }

    /// クリップのドラッグを離した: それぞれを `to_lane` の `start_beat` へ移す / 複製し、置いた先を選択にする。
    pub(crate) fn drop_automation_clips(&mut self, drops: &[AutomationClipDrop], mode: RangeMoveMode) {
        let mut carrier = self.lane_carrier(drops.iter().flat_map(|d| [d.from.lane_key(), d.to_lane]));
        let mut keys = Vec::new();
        self.edit_song_checked(|song| {
            // 先に全部を取り出す。置きながら取ると、まだ動かしていない仲間を上書きで削ってしまう。
            let mut taken = Vec::new();
            for d in drops {
                let from = d.from.lane_key();
                let Some(lane) = song.automation_lane_by_key(from.track, from.lane) else { continue };
                let Some(mut clip) = lane.clip_index_by_id(d.from.clip).map(|at| lane.clips[at].clone()) else { continue };
                if !carrier.carry(song, &mut clip, from, d.to_lane) {
                    continue;
                }
                if mode == RangeMoveMode::Move {
                    take_clip(song, d.from);
                }
                if mode != RangeMoveMode::Move || d.to_lane != from {
                    clip.id = 0; // id はレーンごと。置く側が採番する。
                }
                clip.start_beat = d.start_beat;
                taken.push((d.to_lane, clip));
            }
            let changed = !taken.is_empty();
            keys = place_all(song, taken);
            if mode == RangeMoveMode::CopyUnique {
                for key in &keys {
                    song.unshare_automation_clip(*key);
                }
            }
            changed
        });
        self.finish_carrying(&carrier);
        if !keys.is_empty() {
            self.select_automation_clips(keys);
        }
    }

    /// クリップの端のドラッグを離した。中身は曲の同じ拍に留まり (左端を動かしたぶん窓を進める)、伸ばした先に居た
    /// クリップは上書きする ([`Self::resize_clips`] と同じ)。一緒に引いた仲間どうしは削り合わない。
    pub(crate) fn resize_automation_clips(&mut self, deltas: &[ResizeAutomationClipEntry]) {
        self.keeping_range_on_clips(|app| {
            app.edit_song_checked(|song| {
                let mut taken = Vec::new();
                for d in deltas {
                    let Some(mut clip) = take_clip(song, d.key) else { continue };
                    clip.content_offset_beats += d.start_beat - clip.start_beat;
                    (clip.start_beat, clip.length_beats) = (d.start_beat, d.len_beats);
                    taken.push((d.key.lane_key(), clip));
                }
                !place_all(song, taken).is_empty()
            });
        });
    }

    /// 中身を共有しているクリップを独立させる (中身と共有名を複製し、そのクリップだけ新しい中身を指す)。
    ///
    /// r.md #14: 右クリックしたクリップが選択に入っていれば、**選んでいるクリップ全部**を対象にする。クリップごとに
    /// 複製するので、選択の中で共有していたものどうしも独立する。
    pub(crate) fn make_automation_clip_unique(&mut self, key: AutomationClipKey) {
        let selected = self.cur.selection.selected_automation_clips.clone();
        let targets = if selected.contains(&key) { selected } else { vec![key] };
        // 知らせる個数は編集の前に数える (1 つずつ複製した回数では、共有していた群の最後の 1 つを取りこぼす)。
        let song = self.cur.song_doc.song();
        let shared = |k: &&AutomationClipKey| {
            song.automation_clip(**k).is_some_and(|(clip, _)| song.clip_content_refcount(clip.content_id) >= 2)
        };
        let made_unique = targets.iter().filter(shared).count();
        self.edit_song_checked(|song| targets.iter().fold(false, |changed, k| song.unshare_automation_clip(*k) | changed));
        self.ui_ephemeral.status_message = match made_unique {
            0 => "すでに独立 clip です".into(),
            1 => "Clip を独立化しました".into(),
            n => format!("{n} 個のクリップを独立化しました"),
        };
    }

    /// レーンの空きをダブルクリックした: 点の無いクリップを置く (点を打つまではレーンの既定値のまま鳴る)。
    ///
    /// `at_beat` は押した拍、`start_beat` はそれを格子に合わせた頭。前後のクリップを上書きしないように空きに収め、押した
    /// 所にクリップがあれば何もしない。
    pub(crate) fn create_automation_clip(&mut self, lane_key: AutomationLaneKey, at_beat: f64, start_beat: f64) {
        let Some(lane) = self.cur.song_doc.song().automation_lane_by_key(lane_key.track, lane_key.lane) else {
            return;
        };
        if lane.clip_at(at_beat).is_some() {
            return;
        }
        let (from, to) = lane.gap_at(at_beat);
        // 格子がクリップの長さより粗いときも、押した所がクリップに入るように。
        let skipped = ((at_beat - start_beat) / DEFAULT_CLIP_LENGTH).floor().max(0.0);
        let start_beat = start_beat + skipped * DEFAULT_CLIP_LENGTH;
        let start_beat = if (from..to).contains(&start_beat) { start_beat } else { from };
        let length_beats = DEFAULT_CLIP_LENGTH.min(to - start_beat);
        if length_beats < MIN_CLIP_LEN_BEATS {
            return;
        }
        let name = format!("{} curve", self.automation_target_label(lane_key.track, &lane.target));
        self.edit_song(|song| {
            let content_id = song.alloc_content(ClipContent::Automation(AutomationContent::default()), name);
            if let Some(lane) = song.automation_lane_by_key_mut(lane_key.track, lane_key.lane) {
                lane.place_clip(AutomationClip { start_beat, length_beats, content_id, ..AutomationClip::default() });
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use common::automation::{lane_value_at, target_range};
    use common::model::{
        AutomationCurve, AutomationLane, Device, GroupTransformParam, LaunchSettings, PluginInstance,
        SessionAutomationClip, TrackBuiltinParam,
    };
    use common::plugin_format::PluginFormat;

    use super::*;
    use crate::app::AppEvent;
    use crate::event_launcher::{LauncherCellKey, LauncherCellMove, LauncherDropMode, LauncherEvent, LauncherRow};
    use crate::event_range::RangeEvent;
    use crate::widgets::arrangement::ArrangementRow;

    const VOLUME: AutomationTarget = AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume);
    const PAN: AutomationTarget = AutomationTarget::TrackBuiltin(TrackBuiltinParam::Pan);
    const SCALE: AutomationTarget = AutomationTarget::GroupTransform(GroupTransformParam::ScaleX);
    const LANES: [AutomationTarget; 3] = [VOLUME, PAN, SCALE];
    const COLOR: [f32; 3] = [0.1, 0.5, 0.9];

    fn key(app: &AppData, target: &AutomationTarget) -> AutomationLaneKey {
        let track = &app.cur.song_doc.song().tracks[0];
        let lane = track.automation_lanes.iter().find(|l| l.target == *target).expect("レーン");
        AutomationLaneKey { track: track.id, lane: lane.id }
    }

    fn lane<'a>(app: &'a AppData, target: &AutomationTarget) -> &'a AutomationLane {
        let k = key(app, target);
        app.cur.song_doc.song().automation_lane_by_key(k.track, k.lane).expect("レーン")
    }

    fn project(app: &AppData) -> u64 {
        app.cur.song_doc.song().project_id
    }

    /// 音量のレーンの拍 4..12 に、0 拍 → 8 拍で 0.4 → 1.6 へ曲がりながら上がるクリップが 1 つ。パンと拡大のレーンは空。
    fn app_with_a_curve() -> (AppData, AutomationClipKey) {
        let mut app = crate::test_support::headless_app();
        app.edit_song(|song| {
            let shape = [(0.0, 0.4, AutomationCurve::Hold), (8.0, 1.6, AutomationCurve::Arc { bend: 3.0 })];
            let content = ClipContent::Automation(AutomationContent::from_points(shape));
            let content_id = song.alloc_content(content, "形".into());
            let mut lanes: Vec<AutomationLane> = Vec::new();
            for (id, target) in (1..).zip(LANES) {
                lanes.push(AutomationLane { id, ..AutomationLane::new(target, 1.0) });
            }
            let clip = AutomationClip {
                start_beat: 4.0,
                length_beats: 8.0,
                content_id,
                color: Some(COLOR),
                ..AutomationClip::default()
            };
            lanes[0].place_clip(clip);
            song.tracks[0].automation_lanes = lanes;
        });
        let k = key(&app, &VOLUME);
        let clip = lane(&app, &VOLUME).clips[0].id;
        (app, AutomationClipKey { track: k.track, lane: k.lane, clip })
    }

    /// 値の範囲の分からないレーン: トラックに居るが、読み込めていないプラグインのパラメーター。
    fn add_unknown_lane(app: &mut AppData) -> AutomationTarget {
        let target = AutomationTarget::PluginParam { device_id: 999, param_id: 1, legacy_device_index: None };
        app.edit_song(|song| {
            let mut plugin = PluginInstance::new("com.example.synth".into(), PluginFormat::Clap);
            plugin.id = 999;
            song.tracks[0].devices.push(Device::Plugin(plugin));
            song.tracks[0].automation_lanes.push(AutomationLane { id: 9, ..AutomationLane::new(target.clone(), 0.5) });
        });
        target
    }

    fn plays(app: &AppData, target: &AutomationTarget, beat: f64) -> f64 {
        lane_value_at(lane(app, target), &app.cur.song_doc.song().clip_contents, beat)
    }

    /// クリップの (頭, 長さ, 窓のずれ)、曲の順。
    fn windows(app: &AppData, target: &AutomationTarget) -> Vec<(f64, f64, f64)> {
        let mut w: Vec<_> =
            lane(app, target).clips.iter().map(|c| (c.start_beat, c.length_beats, c.content_offset_beats)).collect();
        w.sort_by(|a, b| a.0.total_cmp(&b.0));
        w
    }

    fn drop_on(app: &mut AppData, from: AutomationClipKey, to_lane: AutomationLaneKey, start_beat: f64, mode: RangeMoveMode) {
        let drops = vec![AutomationClipDrop { from, to_lane, start_beat }];
        app.handle_event(AppEvent::DropAutomationClips { drops, mode });
    }

    fn resize(app: &mut AppData, key: AutomationClipKey, (start_beat, len_beats): (f64, f64)) {
        let deltas = vec![ResizeAutomationClipEntry { key, start_beat, len_beats }];
        app.handle_event(AppEvent::ResizeAutomationClips { deltas });
    }

    /// 左右どちらの端を動かしても、残った範囲の線は曲の同じ拍で同じ値。縮めて戻せば元どおり。
    #[test]
    fn moving_an_edge_keeps_the_line_in_place() {
        let (mut app, clip) = app_with_a_curve();
        let before: Vec<f64> = (0..80).map(|i| plays(&app, &VOLUME, 4.0 + f64::from(i) * 0.1)).collect();
        let same = |app: &AppData, from: f64, to: f64| {
            for (i, want) in before.iter().enumerate() {
                let beat = 4.0 + i as f64 * 0.1;
                if (from..to).contains(&beat) {
                    let got = plays(app, &VOLUME, beat);
                    assert!((got - want).abs() < 1e-9, "拍 {beat}: {got} (元は {want})");
                }
            }
        };
        resize(&mut app, clip, (6.5, 5.5));
        assert_eq!(windows(&app, &VOLUME), [(6.5, 5.5, 2.5)]);
        same(&app, 6.5, 12.0);
        resize(&mut app, clip, (6.5, 2.0));
        same(&app, 6.5, 8.5);
        resize(&mut app, clip, (4.0, 8.0));
        same(&app, 4.0, 12.0);
    }

    /// 端を伸ばした先のクリップは、重なった分だけ削れる。削れた側の線は動かない。
    #[test]
    fn stretching_an_edge_overwrites_the_neighbour() {
        let (mut app, clip) = app_with_a_curve();
        let lane_key = key(&app, &VOLUME);
        drop_on(&mut app, clip, lane_key, 12.0, RangeMoveMode::CopyLinked);
        let kept = plays(&app, &VOLUME, 17.0);
        resize(&mut app, clip, (4.0, 11.0));
        assert_eq!(windows(&app, &VOLUME), [(4.0, 11.0, 0.0), (15.0, 5.0, 3.0)]);
        assert!((plays(&app, &VOLUME, 17.0) - kept).abs() < 1e-9);
    }

    /// 隣り合うクリップの端をまとめて動かしても、どちらも残る (仲間どうしは削り合わない)。
    #[test]
    fn edges_dragged_together_keep_every_clip() {
        for (left, right) in [(0.0, 3.0), (0.0, -3.0), (3.0, 0.0), (-3.0, 0.0)] {
            let (mut app, clip) = app_with_a_curve();
            let lane_key = key(&app, &VOLUME);
            drop_on(&mut app, clip, lane_key, 12.0, RangeMoveMode::CopyLinked);
            let clips: Vec<_> = app.all_automation_clips_in_lane(lane_key);
            let edges = |k: &AutomationClipKey| {
                let c = lane(&app, &VOLUME).clip_by_id(k.clip).expect("クリップ");
                ResizeAutomationClipEntry { key: *k, start_beat: c.start_beat + left, len_beats: c.length_beats - left + right }
            };
            let deltas: Vec<_> = clips.iter().map(edges).collect();
            app.handle_event(AppEvent::ResizeAutomationClips { deltas });
            let mut kept = app.all_automation_clips_in_lane(lane_key);
            kept.sort_by_key(|k| k.clip);
            assert_eq!(kept, clips, "左 {left} / 右 {right}");
        }
    }

    /// 選んだクリップの端を動かすと、選択もその幅に付いてくる (前の幅のままだと、次の `D` がクリップをそこで割る)。
    #[test]
    fn the_selection_follows_a_dragged_edge() {
        let (mut app, clip) = app_with_a_curve();
        app.select_automation_clips(vec![clip]);
        resize(&mut app, clip, (4.0, 10.0));
        app.handle_event(AppEvent::Range(RangeEvent::Duplicate { unique: false }));
        assert_eq!(windows(&app, &VOLUME), [(4.0, 10.0, 0.0), (14.0, 10.0, 0.0)]);
    }

    /// 複製は 1 つだけ増え、元のクリップはそのまま。リンクは中身を共有し、独立は写しを持つ。窓と色も運ぶ。
    #[test]
    fn copies_carry_the_window_and_the_color() {
        for mode in [RangeMoveMode::CopyLinked, RangeMoveMode::CopyUnique] {
            let (mut app, clip) = app_with_a_curve();
            resize(&mut app, clip, (6.0, 4.0));
            let lane_key = key(&app, &VOLUME);
            drop_on(&mut app, clip, lane_key, 20.0, mode);
            assert_eq!(windows(&app, &VOLUME), [(6.0, 4.0, 2.0), (20.0, 4.0, 2.0)]);
            let clips = &lane(&app, &VOLUME).clips;
            assert_eq!(clips[0].content_id == clips[1].content_id, mode == RangeMoveMode::CopyLinked);
            assert!(clips.iter().all(|c| c.color == Some(COLOR)), "{clips:?}");
            for d in [0.1, 1.7, 3.9] {
                assert!((plays(&app, &VOLUME, 20.0 + d) - plays(&app, &VOLUME, 6.0 + d)).abs() < 1e-9);
            }
        }
    }

    /// 目盛の違うレーンへ移すと、画面での形 (高さ) がそのまま、行き先の値になる。id は行き先のレーンのもの。
    #[test]
    fn another_lane_keeps_the_picture() {
        let heights = |app: &AppData, target: &AutomationTarget, start: f64| -> Vec<f64> {
            let scale = target_range(target, None);
            (1..16).map(|i| scale.to_norm(plays(app, target, start + f64::from(i) * 0.5))).collect()
        };
        for target in [PAN, SCALE] {
            let (mut app, clip) = app_with_a_curve();
            let before = heights(&app, &VOLUME, 4.0);
            // 行き先のレーンには、同じ id のクリップが既に居る。
            let to = key(&app, &target);
            app.handle_event(AppEvent::CreateAutomationClip { lane: to, at_beat: 1.0, start_beat: 0.0 });
            assert_eq!(lane(&app, &target).clips[0].id, clip.clip);
            drop_on(&mut app, clip, to, 4.0, RangeMoveMode::Move);
            assert!(lane(&app, &VOLUME).clips.is_empty());
            assert_eq!(windows(&app, &target), [(0.0, 4.0, 0.0), (4.0, 8.0, 0.0)]);
            for (got, want) in heights(&app, &target, 4.0).iter().zip(&before) {
                assert!((got - want).abs() < 1e-9, "{target:?}: {got} (元は {want})");
            }
        }
    }

    /// コピーと貼り付けも、窓・色・名前・リンクを運ぶ。中身は元と共有しない。
    #[test]
    fn pasted_clips_are_like_the_copied_ones() {
        let (mut app, clip) = app_with_a_curve();
        resize(&mut app, clip, (6.0, 4.0));
        let lane_key = key(&app, &VOLUME);
        drop_on(&mut app, clip, lane_key, 10.0, RangeMoveMode::CopyLinked);
        app.select_automation_clips(app.all_automation_clips_in_lane(lane_key));
        let (json, count) = app.copy_automation_clips_clip().expect("コピーできる");
        let ClipboardPayload::AutomationClips(copies) = ClipboardEnvelope::from_json(&json).expect("json").payload else {
            panic!("クリップの payload");
        };
        assert_eq!(count, 2);
        let source = lane(&app, &VOLUME).clips[0].content_id;
        assert!(copies.iter().all(|c| c.source_content_id == source), "共有を見分ける id が JSON を通っても残る");

        for target in [VOLUME, PAN] {
            let to = key(&app, &target);
            assert_eq!(app.paste_automation_clips_at(copies.clone(), project(&app), to, 30.0), 2);
            let pasted: Vec<_> = lane(&app, &target).clips.iter().filter(|c| c.start_beat >= 30.0).cloned().collect();
            assert_eq!(pasted.iter().map(|c| (c.start_beat, c.length_beats, c.content_offset_beats)).collect::<Vec<_>>(), [(30.0, 4.0, 2.0), (34.0, 4.0, 2.0)]);
            assert_eq!(pasted[0].content_id, pasted[1].content_id, "コピー元で共有していたものは貼った先でも共有");
            assert_ne!(pasted[0].content_id, source);
            assert_eq!(app.cur.song_doc.song().content_name(pasted[0].content_id), "形", "名前も運ぶ");
            assert!(pasted.iter().all(|c| c.color == Some(COLOR)));
            let height = |t: &AutomationTarget, beat: f64| target_range(t, None).to_norm(plays(&app, t, beat));
            for d in [0.1, 1.7, 3.9] {
                assert!((height(&target, 30.0 + d) - height(&VOLUME, 6.0 + d)).abs() < 1e-6);
            }
        }
    }

    /// 何本かのレーンから写したクリップは、貼り先から下のレーンへ順に入る。レーンが足りない分は貼らない。
    #[test]
    fn clips_from_several_lanes_land_on_the_lanes_below() {
        let (mut app, clip) = app_with_a_curve();
        let lanes = LANES.map(|target| key(&app, &target));
        let row = |lane| ArrangementRow { key: ArrangementRowKey::Lane(lane), content_top: 0.0, height: 40.0 };
        app.cur.peph.last_arrange_rows = lanes.map(row).to_vec();
        drop_on(&mut app, clip, lanes[1], 6.0, RangeMoveMode::CopyLinked);
        app.select_automation_clips([lanes[0], lanes[1]].into_iter().flat_map(|k| app.all_automation_clips_in_lane(k)).collect());
        let (json, count) = app.copy_automation_clips_clip().expect("コピーできる");
        let ClipboardPayload::AutomationClips(copies) = ClipboardEnvelope::from_json(&json).expect("json").payload else {
            panic!("クリップの payload");
        };
        assert_eq!(count, 2);

        assert_eq!(app.paste_automation_clips_at(copies.clone(), project(&app), lanes[1], 30.0), 2);
        assert_eq!(windows(&app, &PAN), [(6.0, 8.0, 0.0), (30.0, 8.0, 0.0)]);
        assert_eq!(windows(&app, &SCALE), [(32.0, 8.0, 0.0)]);
        // 一番下のレーンへ貼ると、2 本目の行き先が無い。
        assert_eq!(app.paste_automation_clips_at(copies, project(&app), lanes[2], 50.0), 1);
        assert_eq!(windows(&app, &SCALE), [(32.0, 8.0, 0.0), (50.0, 8.0, 0.0)]);
    }

    /// 行の出ていないレーンのクリップも、どのレーンのものかを失わない。写した一番上のレーンに貼れば元のレーンへ戻り、
    /// 別のレーンに貼れば、閉じたトラックを開いたときの並びのまま下へ入る。隠したレーンは行を取らない。
    #[test]
    fn clips_of_closed_lanes_go_back_to_their_own_lanes() {
        for hidden in [None, Some(&PAN)] {
            let (mut app, clip) = app_with_a_curve();
            let lanes = LANES.map(|target| key(&app, &target));
            for lane in &lanes[1..] {
                drop_on(&mut app, clip, *lane, 4.0, RangeMoveMode::CopyLinked);
            }
            if let Some(target) = hidden {
                let lane = key(&app, target);
                app.cur.view.look.hidden_automation_lanes.insert(lane);
            }
            let before = LANES.map(|target| plays(&app, &target, 9.0));
            app.select_automation_clips(lanes.iter().flat_map(|k| app.all_automation_clips_in_lane(*k)).collect());
            let (json, _) = app.copy_automation_clips_clip().expect("コピーできる");
            app.handle_event(AppEvent::DeleteAutomationClips { keys: app.cur.selection.selected_automation_clips.clone() });
            let ClipboardPayload::AutomationClips(copies) = ClipboardEnvelope::from_json(&json).expect("json").payload else {
                panic!("クリップの payload");
            };

            // トラックを開く (隠したレーンの行は出ない)。
            let row = |lane| ArrangementRow { key: ArrangementRowKey::Lane(lane), content_top: 0.0, height: 40.0 };
            let shown = LANES.iter().filter(|t| Some(*t) != hidden).map(|t| row(key(&app, t)));
            app.cur.peph.last_arrange_rows = shown.collect();
            assert_eq!(app.paste_automation_clips_at(copies.clone(), project(&app), lanes[0], 4.0), 3);
            for (target, want) in LANES.iter().zip(before) {
                assert_eq!(windows(&app, target), [(4.0, 8.0, 0.0)], "{target:?} (隠したレーン: {hidden:?})");
                assert!((plays(&app, target, 9.0) - want).abs() < 1e-6, "{target:?}");
            }

            // 別のプロジェクトの写しなら、id が同じでも並びで置く。
            let landed = app.paste_automation_clips_at(copies, project(&app) + 1, lanes[0], 20.0);
            assert_eq!(landed, if hidden.is_some() { 2 } else { 3 });
            assert_eq!(windows(&app, &PAN).len(), if hidden.is_some() { 1 } else { 2 });
        }
    }

    /// 選んだクリップの一方がレーンごと消えても、残った方は写せる。
    #[test]
    fn a_deleted_lane_does_not_block_the_other_clips() {
        let (mut app, clip) = app_with_a_curve();
        let pan = key(&app, &PAN);
        drop_on(&mut app, clip, pan, 4.0, RangeMoveMode::CopyLinked);
        let both = [clip.lane_key(), pan].into_iter().flat_map(|k| app.all_automation_clips_in_lane(k)).collect();
        app.select_automation_clips(both);
        app.edit_song(|song| song.tracks[0].automation_lanes.retain(|l| l.id != pan.lane));
        assert!(!app.selection_lacks_scale(EditSurface::AutomationClips));
        assert_eq!(app.copy_automation_clips_clip().expect("コピーできる").1, 1);
    }

    /// 読み込めていないプラグインのレーンは値の範囲が分からない。移す・貼る・点を足すのは断り、元のクリップは失わない。
    #[test]
    fn a_lane_without_a_known_range_loses_nothing() {
        let (mut app, clip) = app_with_a_curve();
        let unknown = add_unknown_lane(&mut app);
        app.edit_song(|song| {
            let copy = song.tracks[0].automation_lanes[0].clips[0].clone();
            song.tracks[0].automation_lanes[3].place_clip(AutomationClip { id: 0, start_beat: 20.0, ..copy });
        });
        let (volume, there) = (key(&app, &VOLUME), key(&app, &unknown));
        let on_unknown = app.all_automation_clips_in_lane(there)[0];
        let song = app.cur.song_doc.song().clone();
        let mut refuses = |what: &str, act: &mut dyn FnMut(&mut AppData)| {
            app.ui_ephemeral.status_message.clear();
            act(&mut app);
            assert_eq!(*app.cur.song_doc.song(), song, "{what}");
            assert!(app.ui_ephemeral.status_message.contains("値の範囲が分からず"), "{what}: 理由を知らせる");
        };
        refuses("外から移す", &mut |app| drop_on(app, clip, there, 0.0, RangeMoveMode::Move));
        refuses("外へ移す", &mut |app| drop_on(app, on_unknown, volume, 0.0, RangeMoveMode::Move));
        refuses("点を足す", &mut |app| {
            app.handle_event(AppEvent::AddAutomationPoint { clip: on_unknown, time_beat: 1.0, value: 0.5 });
        });
        // 同じレーンの中なら、値はそのまま。
        drop_on(&mut app, on_unknown, there, 30.0, RangeMoveMode::Move);
        assert_eq!(windows(&app, &unknown), [(30.0, 8.0, 0.0)]);
        app.select_automation_clips(vec![on_unknown]);
        assert!(app.selection_lacks_scale(EditSurface::AutomationClips), "写しは作らない = カットで消えない");
    }

    /// セルを値の範囲の分からないレーンへ運んでも、セルは元の所に残る。
    #[test]
    fn a_cell_stays_when_the_other_lane_has_no_known_range() {
        let (mut app, clip) = app_with_a_curve();
        let unknown = add_unknown_lane(&mut app);
        app.edit_song(|song| {
            let scene_id = song.ensure_scene_at(0);
            let mut cell = song.tracks[0].automation_lanes[0].clips[0].clone();
            cell.id = 50;
            song.tracks[0].automation_lanes[0].put_session_clip(SessionAutomationClip {
                scene_id,
                clip: cell,
                launch: LaunchSettings::default(),
            });
        });
        let there = key(&app, &unknown);
        let from = LauncherCellKey::Lane(AutomationClipKey { clip: 50, ..clip });
        let moves = vec![LauncherCellMove { from, to_row: LauncherRow::Lane(there), to_scene_index: 0 }];
        app.handle_event(AppEvent::Launcher(LauncherEvent::MoveCells { moves, mode: LauncherDropMode::Move }));
        assert_eq!(lane(&app, &VOLUME).session_clips.len(), 1);
        assert!(lane(&app, &unknown).session_clips.is_empty());
    }

    /// まとめて運ぶうちの 1 つが、値の範囲の分からないレーンへ行けずに残るとき、その場所に別のセルを置かない。
    #[test]
    fn a_cell_left_behind_is_not_overwritten() {
        let (mut app, _) = app_with_a_curve();
        let unknown = add_unknown_lane(&mut app);
        let (volume, pan, there) = (key(&app, &VOLUME), key(&app, &PAN), key(&app, &unknown));
        app.edit_song(|song| {
            let scene_id = song.ensure_scene_at(0);
            let cell = song.tracks[0].automation_lanes[0].clips[0].clone();
            for (lane, id) in [(volume, 50), (pan, 51)] {
                song.automation_lane_by_key_mut(lane.track, lane.lane).unwrap().put_session_clip(SessionAutomationClip {
                    scene_id,
                    clip: AutomationClip { id, ..cell.clone() },
                    launch: LaunchSettings::default(),
                });
            }
        });
        let before = app.cur.song_doc.song().clone();
        let step = |lane: AutomationLaneKey, clip_id, to| LauncherCellMove {
            from: LauncherCellKey::Lane(AutomationClipKey { track: lane.track, lane: lane.lane, clip: clip_id }),
            to_row: LauncherRow::Lane(to),
            to_scene_index: 0,
        };
        let moves = vec![step(volume, 50, pan), step(pan, 51, there)];
        app.handle_event(AppEvent::Launcher(LauncherEvent::MoveCells { moves, mode: LauncherDropMode::Move }));
        assert_eq!(*app.cur.song_doc.song(), before);
        assert!(app.ui_ephemeral.status_message.contains("値の範囲が分からず"), "理由を知らせる");
    }

    /// 新しいクリップは押した所を含む格子のマスから始まり、前後のクリップを避ける。押した所が埋まっていれば何もしない。
    #[test]
    fn a_new_clip_fits_the_gap() {
        // 拍 4..12 にクリップが居る。(押した拍, 格子に合わせた頭) → 増えるクリップの (頭, 長さ)
        for (at_beat, start_beat, want) in [
            (1.3, 1.0, Some((1.0, 3.0))),
            (3.99, 3.5, Some((3.5, 0.5))),
            (12.3, 12.0, Some((12.0, 4.0))),
            // 格子の頭が隣のクリップの中なら、空きの頭から。
            (13.0, 8.0, Some((12.0, 4.0))),
            // 格子がクリップの長さより粗くても、押した所を含む。
            (45.0, 32.0, Some((44.0, 4.0))),
            (6.0, 6.0, None),
        ] {
            let (mut app, _) = app_with_a_curve();
            let lane = key(&app, &VOLUME);
            app.handle_event(AppEvent::CreateAutomationClip { lane, at_beat, start_beat });
            let mut windows: Vec<_> = windows(&app, &VOLUME).iter().map(|w| (w.0, w.1)).collect();
            windows.retain(|w| *w != (4.0, 8.0));
            assert_eq!(windows, Vec::from_iter(want), "拍 {at_beat} を押した");
        }
    }

    /// D は、選んだクリップの直後に 1 つだけ増やす。元のクリップは割れない。
    #[test]
    fn duplicating_makes_one_copy_right_after() {
        for unique in [false, true] {
            let (mut app, clip) = app_with_a_curve();
            app.select_automation_clips(vec![clip]);
            app.handle_event(AppEvent::Range(RangeEvent::Duplicate { unique }));
            assert_eq!(windows(&app, &VOLUME), [(4.0, 8.0, 0.0), (12.0, 8.0, 0.0)]);
            let clips = &lane(&app, &VOLUME).clips;
            assert_eq!(clips[0].content_id != clips[1].content_id, unique);
        }
    }
}
