//! handler::automation — instrument track 追加 + automation lane/point の中核操作 (レーンのクリップは
//! `handler::automation_clips`)
//!
//! app.rs から機械分割した `impl AppData` メソッド群 (挙動は元と同一)。
use crate::state::*;
use crate::app_types::*;
use crate::event::*;
use common::model::{
    AudioEvent, AutomationClipKey, AutomationCurve, AutomationLaneKey, AutomationPointKey, InstrumentSource, TrackSlot,
    sort_automation_points,
};

impl AppData {
    /// 足したトラックの id を返す (Song を編集できなければ `None`)。
    pub(crate) fn action_add_instrument_track(&mut self) -> Option<u32> {
        // 名前は付けない (空 = 未命名、表示は並び順の番号。r.md #133)。
        // 挿入位置は「選択中で最上段の track の直上」 (純ロジックは
        // add_track_insert_index)。 選択が無いときだけ従来どおり末尾。
        let insert_at = add_track_insert_index(&self.cur.song_doc.song().tracks, &self.cur.selection.selected_track_ids);
        // 新 track は挿入位置の基準 track (= 最上段の選択) の直上、同じグループ階層
        // (`TrackSlot::Before`)。基準が無い (= 選択無しで末尾挿入) ときだけ一番下の
        // 最上位。基準がグループ (子持ち) でも「同じ階層 = 兄弟」になる。
        let slot = self.cur.song_doc.song().tracks.get(insert_at).map_or(TrackSlot::Bottom, |t| TrackSlot::Before(t.id));
        let id = self.edit_song(|song| {
            let id = song.alloc_track_id();
            let track = track_with(|t| {
                t.id = id;
                t.source = InstrumentSource::None;
                t.clips = Vec::new();
            });
            song.insert_track(slot, track);
            id
        })?;
        // 追加直後はこの新 track を唯一の選択 + カーソルにする (次の操作の対象)。
        // 明示的なトラック面操作なので last-wins タグも Tracks に倒す (= 直後の
        // Delete は「今足したトラック」 を消す。 Ableton と同じ)。
        self.set_track_selection(vec![id]);
        self.resize_track_peak_display();
        tracing::info!(insert_at, ?slot, "added instrument track");
        Some(id)
    }

    // ----------------------------------------------------------------
    // Arranger セクション (曲のパート) の編集ハンドラ。中身ごと動かす規則は `Song` 側
    // (`common/src/model/section_ops.rs`)。
    // ----------------------------------------------------------------

    /// 新規セクションを作る。`start` / `len` は widget で snap 済。名前は Intro/Aメロ/サビ…
    /// を巡回、色はパレットから採番。`normalize_sections` で昇順・非重複を保つ。
    pub(crate) fn apply_create_section(&mut self, start: f64, len: f64) {
        // len が正のときだけ作成 (NaN / 非正は無視)。
        if len > 0.0 {
            self.edit_song(|song| {
                let id = song.alloc_section_id();
                let n = song.sections.len();
                song.sections.push(common::model::Section {
                    id,
                    name: section_default_name(n),
                    color: section_default_color(n),
                    start_beat: start.max(0.0),
                    len_beats: len,
                });
                song.normalize_sections();
                tracing::info!(id, start, len, "created arranger section");
            });
        }
    }

    /// セクション帯を、中身ごと `next_start` へ動かす ([`common::model::Song::move_section`])。
    pub(crate) fn apply_move_section(&mut self, id: u32, next_start: f64) {
        self.edit_song_rippling(|song| song.move_section(id, next_start));
    }

    /// セクション帯をリサイズする (被覆範囲の再定義、内容は動かさない)。変わらなければ undo に積まない。
    pub(crate) fn apply_resize_section(&mut self, id: u32, next_start: f64, next_len: f64) {
        if next_len <= 0.0 {
            return;
        }
        let next = (next_start.max(0.0), next_len);
        self.edit_song_checked(|song| {
            let Some(s) = song.sections.iter_mut().find(|s| s.id == id) else {
                return false;
            };
            if (s.start_beat, s.len_beats) == next {
                return false;
            }
            (s.start_beat, s.len_beats) = next;
            song.normalize_sections();
            true
        });
    }

    /// セクション帯を、中身ごと `dest_start` へ複製する ([`common::model::Song::duplicate_section`])。
    pub(crate) fn apply_duplicate_section(&mut self, id: u32, dest_start: f64) {
        self.edit_song_rippling(|song| song.duplicate_section(id, dest_start));
    }

    /// 「このセクションをループ」: 帯の範囲を既存ループ領域に設定する (ループの SSoT を駆動、
    /// 二重化しない)。
    pub(crate) fn apply_loop_section(&mut self, id: u32) {
        if let Some((start, end)) = self.cur.song_doc.song().section_span(id) {
            self.handle_event(AppEvent::SetLoopRange { start, end });
        }
    }

    /// 「帯のみ削除」: セクション帯だけ消し、 内容は温存する (Studio One Backspace 相当)。
    pub(crate) fn apply_delete_section_band(&mut self, id: u32) {
        self.edit_song_checked(|song| song.delete_section(id));
    }

    /// 「範囲ごと削除」: セクションの時間範囲と内容を消して詰める (破壊的、 Delete Range 相当)。
    pub(crate) fn apply_delete_section_range(&mut self, id: u32) {
        self.edit_song_rippling(|song| song.delete_section_range(id));
    }

    /// gui_01 の `SelectSection { id, modifier }` を解決してセクション選択集合を
    /// 更新する (`SelectModifier` は track header click と同 idiom、 末尾 = anchor)。
    ///
    /// r.md #43: 旧実装は「section を選んだら clip / note / automation / track の
    /// 全選択を強制クリアする」 ことで Delete の曖昧さを避けていたが、 それは
    /// last-wins タグ方式との **二重規格** だった (他面はタグ、 section だけ破壊的クリア)。
    /// 全 7 面を同じ規則に揃え、 ここでは [`EditSurface::Sections`] タグを立てるだけにする
    /// (= セクションを選んでもクリップ選択が消えない)。
    pub fn apply_select_section(
        &mut self,
        id: u32,
        modifier: crate::widgets::arrangement::SelectModifier,
    ) {
        // r.md #35: 選択遷移は全選択面共通の `SelectModifier::resolve` に統一
        // (`docs/plan_selection_modifiers.md` §4.2)。 アンカーは
        // `SelectionState.section_anchor` が所有する — 旧実装は「選択集合の末尾」 を
        // 基点にしていたが、 RangeFromAnchor が集合ごと書き換えるので Shift+click を
        // 繰り返すと基点が歩いて範囲を伸縮できなかった。
        let prev = self.cur.selection.selected_section_ids.clone();
        let anchor = self.cur.selection.section_anchor;
        // 帯は開始拍順に並べて 1 次元の範囲を取る。
        let ordered: Vec<u32> = {
            let mut v: Vec<&common::model::Section> = self.cur.song_doc.song().sections.iter().collect();
            v.sort_by(|a, b| {
                a.start_beat
                    .partial_cmp(&b.start_beat)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            v.into_iter().map(|s| s.id).collect()
        };
        self.cur.selection.selected_section_ids = modifier.resolve(&prev, id, || {
            crate::widgets::select_modifier::range_ordered(&ordered, anchor?, id)
        });
        if modifier.updates_anchor() {
            self.cur.selection.section_anchor = Some(id);
        }
        // 「最後に選んだ面」 = セクション。 空になった (Ctrl+click で最後の 1 本を外した)
        // ときはタグを降ろす (トラック面の `set_track_selection` と同じ規則)。
        if self.cur.selection.selected_section_ids.is_empty() {
            if self.cur.selection.last_edit_select == Some(EditSurface::Sections) {
                self.cur.selection.last_edit_select = None;
            }
        } else {
            self.cur.selection.last_edit_select = Some(EditSurface::Sections);
        }
    }

    /// 選択中のセクション帯を削除する (帯のみ・内容温存、 キーボード Delete から)。
    pub(crate) fn apply_delete_selected_sections(&mut self) {
        if self.cur.selection.selected_section_ids.is_empty() {
            return;
        }
        let ids = std::mem::take(&mut self.cur.selection.selected_section_ids);
        self.edit_song_checked(move |song| {
            let mut removed = false;
            for id in ids {
                removed |= song.delete_section(id);
            }
            removed
        });
    }

    // ----------------------------------------------------------------
    // gui_01 #028 (M14 Phase 63n-2) — automation lane / point handlers
    // ----------------------------------------------------------------

    pub(crate) fn set_lane_enabled(&mut self, track_id: u32, lane_id: u32, enabled: bool) {
        self.edit_song_checked(|song| {
            if let Some(lane) = song.automation_lane_by_key_mut(track_id, lane_id) {
                lane.enabled = enabled;
                true
            } else {
                false
            }
        });
    }

    /// 全オートメーションレーンが「見えている」か = 全レーンの `visible` が立っていて、
    /// レーンを持つ行 (トラック / master) がどれも畳まれていない。 レーンが 1 本も無ければ
    /// `None` (トランスポートの `A` ボタンは消灯、押しても何も起きない)。
    #[must_use]
    pub(crate) fn all_automation_lanes_visible(&self) -> Option<bool> {
        let song = self.cur.song_doc.song();
        song.all_automation_lanes().next()?;
        let all_visible = self.cur.view.look.hidden_automation_lanes.is_empty();
        let all_expanded = song
            .tracks
            .iter()
            .filter(|t| !t.automation_lanes.is_empty())
            .all(|t| self.cur.view.look.expanded_automation_tracks.contains(&t.id))
            && (song.song_lanes.is_empty() || self.cur.view.look.master_row_automation_expanded);
        Some(all_visible && all_expanded)
    }

    /// Live の automation toggle (`A` ボタン / `Alt+A`): 1 本でも隠れていれば **全部出す**
    /// (`visible` を立て、畳まれた行を展開)、 全部出ていれば **全部隠す**
    /// (`visible` を落とす。 行の展開状態はそのまま = 次に出すときの手間を増やさない)。
    ///
    /// 表示 / 非表示も展開状態も「見方の都合」 なので `ui_prefs` (dirty を立てない、
    /// `ViewState` で保存)。 Song は触らない。
    pub(crate) fn toggle_all_automation_lanes_visible(&mut self) {
        let Some(all_visible) = self.all_automation_lanes_visible() else {
            return;
        };
        let show = !all_visible;
        if show {
            self.cur.view.look.hidden_automation_lanes.clear();
        } else {
            let keys: Vec<common::model::AutomationLaneKey> =
                self.cur.song_doc.song().all_automation_lane_keys().collect();
            self.cur.view.look.hidden_automation_lanes.extend(keys);
        }
        if show {
            let song = self.cur.song_doc.song();
            let with_lanes: Vec<u32> = song
                .tracks
                .iter()
                .filter(|t| !t.automation_lanes.is_empty())
                .map(|t| t.id)
                .collect();
            let has_song_lanes = !song.song_lanes.is_empty();
            self.cur.view.look.expanded_automation_tracks.extend(with_lanes);
            if has_song_lanes {
                self.cur.view.look.master_row_automation_expanded = true;
            }
        }
    }

    /// Lane header default slider drag (release / live preview)。
    /// `next_norm` は normalized 0..=1、target に応じて plain 単位に
    /// 逆変換してから格納する。同時に last-touched param も更新する
    /// (lane default knob を回した後 `A` を押すと同 lane が visible
    /// 復活する閉ループ)。
    pub(crate) fn set_lane_default(&mut self, track_id: u32, lane_id: u32, next_norm: f32) {
        let Some(scale) = self.lane_scale(AutomationLaneKey { track: track_id, lane: lane_id }) else {
            return;
        };
        let Some(Some(target)) = self.edit_song(|song| {
            let lane = song.automation_lane_by_key_mut(track_id, lane_id)?;
            let target = lane.target.clone();
            let value = scale.value_at_height(f64::from(next_norm));
            lane.default_value = value;
            if let common::model::AutomationTarget::PluginParam { device_id, param_id, .. } = target {
                song.set_own_param(track_id, device_id, param_id, value);
            }
            Some(target)
        }) else {
            return;
        };
        // r.md #160: plugin の値を書いた (`set_plugin_param` と同じ値の置き場)。
        if let common::model::AutomationTarget::PluginParam { device_id, .. } = target {
            self.note_plugin_value_written(device_id);
        }
        let display_name = self.automation_target_label(&target);
        self.cur.peph.last_touched_param = Some(TouchedParam {
            track_id,
            target,
            display_name,
            touched_at: std::time::Instant::now(),
        });
    }

    /// gui_01 #030 (M14 Phase 63n-5): lane 高さ drag。`next_px` は
    /// widget 側で min/max に clamp 済なのでそのまま反映。
    pub(crate) fn set_lane_height(&mut self, track_id: u32, lane_id: u32, next_px: u16) {
        // ユーザーが明示的に lane を resize した = `Z` 縦ズームの一時拡大 (session
        // override) を破棄して model 高さに制御を戻す。
        self.cur.view.look.automation_lane_row_overrides
            .remove(&common::model::AutomationLaneKey { track: track_id, lane: lane_id });
        self.edit_song_checked(|song| {
            if let Some(lane) = song.automation_lane_by_key_mut(track_id, lane_id) {
                lane.height_px = next_px;
                true
            } else {
                false
            }
        });
    }

    pub(crate) fn delete_lane(&mut self, track_id: u32, lane_id: u32) {
        // gui_01 #034 (Phase 63n-10): master row sentinel (`MASTER_TRACK_ID` → song_lanes) も
        // 置き場の分岐は `param_stores_mut` 1 か所 (r.md #129)。共有先のなくなった clip_contents は
        // 次の save / GC で自動回収。
        self.edit_song_checked(|song| {
            let Some((lanes, _)) = song.param_stores_mut(track_id) else {
                return false;
            };
            let Some(idx) = lanes.iter().position(|l| l.id == lane_id) else {
                return false;
            };
            lanes.remove(idx);
            true
        });
    }

    /// クリップの線に点を足し、値を `value` にする。`time_beat` はクリップの左端からの拍。
    pub(crate) fn add_automation_point(&mut self, key: AutomationClipKey, time_beat: f64, value: f64) {
        let Some(scale) = self.lane_scale_or_say(key.lane_key()) else { return };
        let lane = self.cur.song_doc.song().automation_lane_by_key(key.track, key.lane);
        let in_steps = lane.is_some_and(|lane| self.moves_in_steps(&lane.target));
        self.edit_song_checked(|song| {
            let Some(offset) = song.automation_clip(key).map(|(clip, _)| clip.content_offset_beats) else {
                return false;
            };
            let Some(content) = song.automation_content_mut(key) else { return false };
            let at = common::automation::add_point_on_line(content, scale, time_beat + offset);
            let point = &mut content.points[at];
            point.value = scale.settled(value);
            if in_steps {
                // 値が切り替わるのは、前の点との真ん中ではなく置いた所。
                point.curve = AutomationCurve::Hold;
            }
            true
        });
    }

    /// 点を動かす (1 回 = 1 undo step)。同じ所へ戻す行き先は、変更として数えない。戻り値は、どれかが動いたか。
    ///
    /// 目盛の分からないレーンでは、時間だけを動かす (画面の高さから戻した値は、その対象の値ではない)。
    pub(crate) fn move_automation_points(&mut self, moves: &[MoveAutomationPointEntry]) -> bool {
        /// これより近い高さは同じ所。目盛との往復の丸めは、これよりずっと小さい。
        const SAME_HEIGHT: f64 = 1e-6;
        let scales = self.lane_scales(moves.iter().map(|m| m.key.clip.lane_key()));
        let mut kept_value = false;
        let changed = self.edit_song_checked(|song| {
            let mut moved: Vec<AutomationClipKey> = Vec::new();
            for m in moves {
                let Some(offset) = song.automation_clip(m.key.clip).map(|(clip, _)| clip.content_offset_beats) else {
                    continue;
                };
                let Some(content) = song.automation_content_mut(m.key.clip) else { continue };
                let Some(at) = content.index_of(m.key.point) else { continue };
                let point = &mut content.points[at];
                let time_beat = m.time_beat + offset;
                let same_beat = common::model::same_beat(time_beat, point.time_beat);
                let same_value = match scales.get(&m.key.clip.lane_key()) {
                    Some(scale) => (scale.height(m.value) - scale.height(point.value)).abs() < SAME_HEIGHT,
                    None => {
                        kept_value |= m.value != point.value;
                        true
                    }
                };
                if same_beat && same_value {
                    continue;
                }
                point.time_beat = time_beat;
                if !same_value {
                    point.value = m.value;
                }
                if !moved.contains(&m.key.clip) {
                    moved.push(m.key.clip);
                }
            }
            // 全部動かしてから並べる (1 つずつ並べると、同じ拍の点の順が入れ替わる)。
            for clip in &moved {
                if let Some(content) = song.automation_content_mut(*clip) {
                    sort_automation_points(&mut content.points);
                }
            }
            !moved.is_empty()
        });
        if kept_value {
            self.say_unknown_scale();
        }
        changed
    }

    /// 点の値を `value` (対象の単位) にする (数値入力の確定)。時刻は変えない。
    pub(crate) fn set_automation_point_value(&mut self, key: AutomationPointKey, value: f64) {
        let Some(scale) = self.lane_scale_or_say(key.clip.lane_key()) else {
            return;
        };
        let value = scale.settled(value);
        self.edit_song_checked(|song| {
            let Some(content) = song.automation_content_mut(key.clip) else { return false };
            let Some(at) = content.index_of(key.point) else { return false };
            std::mem::replace(&mut content.points[at].value, value) != value
        });
    }

    /// 点を消し、前後の区間を 1 本につなぐ。
    pub(crate) fn delete_automation_points(&mut self, points: &[AutomationPointKey]) {
        self.edit_song_checked(|song| {
            let mut changed = false;
            for k in points {
                let Some(content) = song.automation_content_mut(k.clip) else { continue };
                let Some(at) = content.index_of(k.point) else { continue };
                content.remove_point(at);
                changed = true;
            }
            changed
        });
        self.drop_undisplayed_automation_points();
    }

    /// 区間の形を変える (1 回 = 1 undo step)。ドラッグ中に消えた点は飛ばす。
    pub(crate) fn set_automation_curves(&mut self, edits: &[AutomationCurveEdit]) {
        self.edit_song_checked(|song| {
            let mut changed = false;
            for e in edits {
                let Some(content) = song.automation_content_mut(e.point.clip) else { continue };
                let Some(at) = content.index_of(e.point.point) else { continue };
                changed |= std::mem::replace(&mut content.points[at].curve, e.next) != e.next;
            }
            changed
        });
    }

    // 点の copy / paste は `handler::automation_points_clipboard`。

    // -------- audio event clipboard --------

    /// オーディオエディタで選択中のイベントを clipboard envelope
    /// (`ClipboardPayload::AudioEvents`) JSON に。最早 start を 0 とした相対に正規化。
    pub fn copy_events_clip(&self) -> Option<(String, usize)> {
        let r = self.cur.peph.audio_editor_clip?;
        if self.selected_audio_event_indices().is_empty() {
            return None;
        }
        let track = self.cur.song_doc.song().track_by_id(r.track_id)?;
        let clip = track.clip_by_id(r.clip_id)?;
        let content = self.cur.song_doc.song().clip_contents.get(&clip.content_id)?;
        let events = content.audio_events()?;
        // 貼った take は元の take の編集から始める (`AudioEvent::take_origins`)。
        let project_id = self.cur.song_doc.song().project_id;
        let indices = self.selected_audio_event_indices();
        let mut raw_heads = self.cur.song_doc.song().carried_event_heads(r, &indices);
        let mut copied: Vec<AudioEvent> = indices
            .iter()
            .filter_map(|i| events.get(*i).cloned())
            .map(|mut e| {
                e.record_copied_from(project_id, clip.content_id);
                e
            })
            .collect();
        if copied.is_empty() {
            return None;
        }
        let earliest = copied
            .iter()
            .map(|e| e.event_start_in_clip_beats)
            .fold(f64::INFINITY, f64::min);
        if earliest.is_finite() {
            for e in &mut copied {
                e.event_start_in_clip_beats -= earliest;
            }
            for h in &mut raw_heads {
                h.beat -= earliest;
            }
        }
        let count = copied.len();
        let copy = crate::clipboard::AudioEventsCopy { events: copied, raw_heads };
        let json = self.envelope_with_media(crate::clipboard::ClipboardPayload::AudioEvents(copy)).to_json()?;
        Some((json, count))
    }

    /// イベント群を「編集中オーディオクリップ (`audio_editor_clip`)」の `at_beat`
    /// (clip-local 拍) に貼る。`events` は最早=0 正規化済み相対。値域は呼び出し側で
    /// sanitize 済み。clip 長を必要なら拡張し、貼ったイベント群を新選択にする。戻り値は挿入数。
    ///
    /// 別の曲 (`source_project_id`、`AppData::paste_source`) からなら、音源を写し `media` から取り込んで指し直す。
    /// 写しに音源の無いイベントは貼らない (元の番号のままだと、たまたま同じ番号の無関係な音源が鳴る)。
    pub fn paste_events_at(
        &mut self,
        copy: crate::clipboard::AudioEventsCopy,
        source_project_id: u64,
        media: &common::model::MediaManifest,
        at_beat: f64,
    ) -> usize {
        let crate::clipboard::AudioEventsCopy { mut events, raw_heads } = copy;
        if events.is_empty() {
            return 0;
        }
        let Some(target) = self.cur.peph.audio_editor_clip else {
            self.ui_ephemeral.status_message = "貼り付け先のオーディオクリップがありません".to_string();
            return 0;
        };
        let Some((content_id, leftmost)) = self
            .cur.song_doc.song()
            .track_by_id(target.track_id)
            .and_then(|t| t.clip_by_id(target.clip_id))
            .map(|c| (c.content_id, c.leftmost_beat()))
        else {
            return 0;
        };
        if !matches!(
            self.cur.song_doc.song().clip_contents.get(&content_id),
            Some(common::model::ClipContent::Audio(_))
        ) {
            self.ui_ephemeral.status_message = "貼り付け先 clip が audio でない".to_string();
            return 0;
        }
        let same_project = source_project_id == self.cur.song_doc.song().project_id;
        if !same_project {
            events.retain(|e| media.audio.iter().any(|(id, _)| *id == e.source_id));
            if events.is_empty() {
                self.ui_ephemeral.status_message = "コピーに音源が入っていないため、貼り付けられません".to_string();
                return 0;
            }
        }
        // 取り込みは **貼り先のフォルダ基準** で (`media_for_import` の doc)。
        let imported = if same_project { common::model::MediaManifest::default() } else { self.media_for_import(media) };
        let media = &imported;
        let anchor = at_beat.max(leftmost);
        let count = events.len();
        let Some(Some(new_indices)) = self.edit_song(move |song| {
            let remap = song.import_media(media);
            let Some(common::model::ClipContent::Audio(audio)) =
                song.clip_contents.get_mut(&content_id)
            else {
                return None;
            };
            let mut max_end = 0.0f64;
            let copied: Vec<(u32, f64)> = events.iter().map(|e| (e.id, e.event_start_in_clip_beats)).collect();
            for e in &mut events {
                if let Some(&id) = remap.audio.get(&e.source_id) {
                    e.source_id = id;
                }
                e.event_start_in_clip_beats += anchor;
                max_end = max_end.max(e.event_start_in_clip_beats + e.event_length_beats);
            }
            // clipboard の AudioEvent は元 content の id / take を持つ。 貼り付け先 content で
            // per-content 一意 id 不変条件 (invariant #1) を守るため新しい id と take で足す
            // (一緒に貼った同じ take の片は同じ take のまま、paste_points_at と同 idiom、 M4 sibling)。
            let new_indices = audio.adopt_events(events);
            let placed: Vec<_> = copied.into_iter().zip(new_indices.iter().copied()).collect();
            song.place_event_heads(content_id, &raw_heads, &placed);
            // 貼った音まで見えるように窓を伸ばす (`max_end` は content-local、r.md #44)。
            song.extend_clip_to(target, max_end);
            Some(new_indices)
        }) else {
            return 0;
        };
        self.decode_imported_media(media);
        self.set_audio_event_selection(&(new_indices));
        count
    }

    // -------- clip clipboard --------

    /// `refs` のクリップを clipboard の `Clips` envelope に写す。最上段トラックを `track_offset` 0、
    /// 最早 start を `start_beat` 0 とした相対で正規化し、content payload と name を inline 同梱
    /// (別プロジェクト独立復元用)、`content_id` も保持する (同一プロジェクトのリンク共有用)。copy と、§5.6 のタブを
    /// またぐドラッグが共用)。戻りは `(envelope, 先頭クリップの拍, 最上段の track index)`
    /// (= envelope 内の相対座標の原点。ドラッグ側が掴んだ位置関係を保つのに使う)。
    pub fn clips_copy_envelope(
        &self,
        refs: &[ClipKey],
    ) -> Option<(crate::clipboard::ClipboardEnvelope, f64, usize)> {
        if refs.is_empty() {
            return None;
        }
        let mut resolved: Vec<(usize, common::model::Clip)> = Vec::new();
        let mut carrier = self.cur.song_doc.song().raw_head_carrier();
        for r in refs {
            // クリップボードは「最上段トラックからの相対」で正規化するので、
            // ここだけは **表示 index** が要る (住所は id、並びは index)。
            if let Some(t_idx) = self.cur.song_doc.song().track_index_by_id(r.track_id)
                && let Some(c) = self.cur.song_doc.song().clip_by_key(*r)
            {
                let mut copy = c.clone();
                carrier.carry(*r, &mut copy);
                resolved.push((t_idx, copy));
            }
        }
        if resolved.is_empty() {
            return None;
        }
        let min_track = resolved.iter().map(|(ti, _)| *ti).min().unwrap_or(0);
        let earliest = resolved
            .iter()
            .map(|(_, c)| c.start_beat)
            .fold(f64::INFINITY, f64::min);
        let base = if earliest.is_finite() { earliest } else { 0.0 };
        let mut clips = Vec::with_capacity(resolved.len());
        for (ti, c) in &resolved {
            // 写しから content を作る貼り付けは、audio の take を元の編集から始める (`AudioEvent::take_origins`)。
            let song = self.cur.song_doc.song();
            let content =
                song.clip_contents.get(&c.content_id).map(|x| x.copied_from(song.project_id, c.content_id)).unwrap_or_default();
            let name = self.cur.song_doc.song().clip_content_names.get(&c.content_id).cloned();
            let track_offset = (*ti as i64) - (min_track as i64);
            clips.push(crate::clipboard::ClipCopy::of(c, content, name, track_offset, c.start_beat - base));
        }
        let envelope = self.envelope_with_media(crate::clipboard::ClipboardPayload::Clips(clips));
        Some((envelope, base, min_track))
    }

    /// クリップ群を「マウス下トラック (`anchor_track`)」を基準に `at_beat` (song-absolute,
    /// snap 済) へ貼る。`track_offset` で相対トラック、`start_beat` で相対拍を復元。
    /// content は同一プロジェクト (`src_pid == project_id`) かつ content が現存すれば流用
    /// (リンク共有)、そうでなければ inline payload から新 content_id 採番 (独立)。
    /// 貼ったクリップ群を新選択にする。戻り値は挿入数。
    pub fn paste_clips_at(
        &mut self,
        clips: Vec<crate::clipboard::ClipCopy>,
        src_pid: u64,
        anchor_track: u32,
        at_beat: f64,
        media: &common::model::MediaManifest,
    ) -> usize {
        if clips.is_empty() {
            return 0;
        }
        let Some(anchor_idx) = self.cur.song_doc.song().track_index_by_id(anchor_track) else {
            self.ui_ephemeral.status_message = "貼り付け先のトラックがありません".to_string();
            return 0;
        };
        let same_project = src_pid == self.cur.song_doc.song().project_id;
        // 取り込みは **貼り先のフォルダ基準** で (`media_for_import` の doc)。
        let imported = self.media_for_import(media);
        let media = &imported;
        // 貼り付け対象 (target_idx が範囲内) が 1 件も無ければ undo を積まず return
        // (= spurious な no-op undo step を作らない、paste_notes_at と同方針)。
        let any_valid = clips.iter().any(|cc| {
            let ti = anchor_idx as i64 + cc.track_offset;
            ti >= 0 && (ti as usize) < self.cur.song_doc.song().tracks.len()
        });
        if !any_valid {
            self.ui_ephemeral.status_message = "貼り付け先のトラックがありません".to_string();
            return 0;
        }
        // content remap: 同一 source content_id は 1 度だけ採番して dedup する
        // (linked クリップ群を複数貼っても貼り付け後もリンクを保つ)。同一プロジェクト
        // かつ content 現存なら流用 (リンク共有)、それ以外は inline payload から独立採番。
        let Some(new_refs) = self.edit_song(move |song| {
            // 別プロジェクトからなら媒体を先に取り込む (content の source_id を張り替える)。
            let media_remap = if same_project {
                common::model::MediaRemap::default()
            } else {
                song.import_media(media)
            };
            let mut content_remap: std::collections::HashMap<
                common::model::ContentId,
                common::model::ContentId,
            > = std::collections::HashMap::new();
            let mut new_refs: Vec<ClipKey> = Vec::new();
            for cc in &clips {
                let target_idx = anchor_idx as i64 + cc.track_offset;
                if target_idx < 0 || target_idx as usize >= song.tracks.len() {
                    continue;
                }
                let target_idx = target_idx as usize;
                let content_id = if let Some(&new) = content_remap.get(&cc.content_id) {
                    new
                } else {
                    let resolved =
                        if same_project && song.clip_contents.contains_key(&cc.content_id) {
                            cc.content_id
                        } else {
                            let name = cc.name.clone().unwrap_or_default();
                            song.import_content(&cc.content, name, &media_remap, |song, id| song.kept_track(same_project, id))
                        };
                    content_remap.insert(cc.content_id, resolved);
                    resolved
                };
                let track_id = song.tracks[target_idx].id;
                // clipboard が運んできた窓・声・mute・コードの記録 (同じプロジェクトだけ) を復元する (`ClipCopy::to_clip`)。
                let start = (at_beat + cc.start_beat).max(0.0);
                let after = clips.iter().filter(|o| o.track_offset == cc.track_offset && o.start_beat > cc.start_beat);
                let room = after.map(|o| o.start_beat - cc.start_beat).fold(f64::INFINITY, f64::min);
                let clip = cc.to_clip(song, start, content_id, same_project, &media_remap, Some(room));
                let Some(clip_id) = song.place_clip(track_id, clip) else {
                    continue;
                };
                // 住所は **安定 id**。 index (`target_idx` / `clips.len()`) で組むと
                // paste 直後の選択が別のクリップを指す (= 貼った先ではないものが
                // 選択され、 続く操作がそちらに当たる)。
                new_refs.push(ClipKey { track_id, clip_id });
            }
            new_refs
        }) else {
            return 0;
        };
        if !same_project {
            self.decode_imported_media(media);
        }
        let pasted = new_refs.len();
        if !new_refs.is_empty() {
            self.select_new_clips(&new_refs);
        }
        pasted
    }
}
