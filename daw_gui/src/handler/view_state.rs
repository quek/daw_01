//! handler::view_state — `ViewState` (保存される「見方の都合」) の snapshot / restore。
//!
//! r.md #87 でランチャー帯の 4 値が加わり `selection_view.rs` が実コード 1,000 行 budget
//! (不変条件 9) の天井を越えたので、**足す前に**この 1 対を切り出した。
//! ここが「保存する表示状態」の唯一の口で、書く側 (`snapshot_view_state`) と読む側
//! (`restore_view_state`) が必ず隣り合う — 片方に足してもう片方を忘れる事故を防ぐ。
//!
//! **`Song` (曲の中身) はここを通らない。** ここに置くのは「変えても `*` が立たない」
//! ものだけ (memory `project_dirty_flag_rule`)。

use crate::app_types::*;
use crate::state::camera::ScreenLook;
use crate::state::*;

impl AppData {
    /// r.md #110: 保存する折り畳み Parallel / chain — 現存するものだけ、id 順。
    fn persisted_collapsed_parallel_nodes(&self, base: &ScreenLook) -> Vec<u64> {
        let song = self.cur.song_doc.song();
        let mut v: Vec<u64> = base
            .collapsed_parallel_nodes
            .iter()
            .copied()
            .filter(|id| song.parallel_by_id(*id).is_some() || song.chain_by_id(*id).is_some())
            .collect();
        v.sort_unstable();
        v
    }

    /// device ごとの値のうち、現存する device の分だけ (削除済みの orphan を溜めない)。device_id 昇順 (save の差分を
    /// 安定させる)。
    fn of_live_devices<T: Copy>(&self, all: &std::collections::HashMap<u64, T>) -> Vec<(u64, T)> {
        let song = self.cur.song_doc.song();
        let mut live: Vec<_> =
            all.iter().filter(|(id, _)| find_device_by_id(song, **id).is_some()).map(|(id, v)| (*id, *v)).collect();
        live.sort_unstable_by_key(|(id, _)| *id);
        live
    }

    /// 保存する畳んだグループ — 現存するものだけ、id 順。
    fn persisted_collapsed_groups(&self, base: &ScreenLook) -> Vec<u32> {
        let song = self.cur.song_doc.song();
        let mut v: Vec<u32> =
            base.collapsed_groups.iter().copied().filter(|id| song.track_by_id(*id).is_some()).collect();
        v.sort_unstable();
        v
    }

    /// ファイルに書くピアノロールの横位置の 0 (画面の持ち方 = 中身の 0 拍から数えた拍)。アレンジはクリップの頭、セルは
    /// 中身の 0 拍。クリップが無ければ `None`。
    #[allow(clippy::cast_possible_truncation)]
    pub(crate) fn piano_roll_view_head(&self, key: common::model::ClipKey) -> Option<f32> {
        let song = self.cur.song_doc.song();
        let clip = song.clip_by_key(key)?;
        Some(if song.is_session_clip(key) { 0.0 } else { clip.content_offset_beats as f32 })
    }

    /// `change` で中身の拍の軸が伸び縮みしたクリップ (Shift + 端の伸縮と、その取り消し) の、ピアノロールの横位置を頭からの
    /// 距離で保つ。横位置は中身の 0 拍から数えるので、軸の倍率が変わると頭がずれる。伸縮は、頭の拍と長さが同じ倍率で
    /// 変わり、中身の 0 拍の所が動いたことで見分ける (動かしただけ・端を引いただけでは、どれかが変わらない)。
    pub(crate) fn keep_piano_roll_heads<R>(&mut self, change: impl FnOnce(&mut Self) -> R) -> R {
        let read = |app: &Self, key| {
            let (song, head) = (app.cur.song_doc.song(), app.piano_roll_view_head(key)?);
            Some((head, song.clip_by_key(key)?.length_beats, song.editor_origin_beat(key)))
        };
        let looks = std::iter::once(&self.cur.view.look).chain(self.cur.view_base.as_ref().map(|base| &base.look));
        let keys: std::collections::HashSet<_> = looks.flat_map(|look| look.piano_roll_views.keys().copied()).collect();
        let before: Vec<_> = keys.into_iter().filter_map(|key| Some((key, read(self, key)?))).collect();
        let out = change(self);
        for (key, (old_head, old_len, old_origin)) in before {
            let Some((head, len, origin)) = read(self, key) else { continue };
            let same_ratio = (f64::from(head) * old_len - f64::from(old_head) * len).abs() <= 1e-3 * old_len.max(len);
            if same_ratio && head != old_head && !common::model::same_beat(origin, old_origin) {
                self.edit_look_everywhere(|look| {
                    if let Some(view) = look.piano_roll_views.get_mut(&key) {
                        view.scroll_beat += head - old_head;
                    }
                });
            }
        }
        out
    }

    /// 現在の表示状態 (ズーム / スクロール / 行高 / スナップ等 + per-clip view) を
    /// `ViewState` にスナップショットする。 save / autosave 時に呼ぶ。 per-clip map は
    /// 現存しないクリップの orphan entry を GC して書き出す。
    ///
    /// カメラのショットを画面に当てている間は、ショットが書き換える項目を退避した元の値から採る。
    pub fn snapshot_view_state(&self) -> common::model::ViewState {
        let base = self.cur.view_base.as_ref().map_or(&self.cur.view.look, |b| &b.look);
        let mut expanded: Vec<u32> = base.expanded_automation_tracks.iter().copied().collect();
        expanded.sort_unstable();
        let mut piano_roll_views: Vec<(common::model::ClipKey, common::model::PianoRollViewState)> =
            base.piano_roll_views
                .iter()
                .filter_map(|(k, v)| {
                    let head = self.piano_roll_view_head(*k)?;
                    Some((*k, common::model::PianoRollViewState { scroll_beat: v.scroll_beat - head, ..*v }))
                })
                .collect();
        piano_roll_views.sort_by_key(|(k, _)| (k.track_id, k.clip_id));
        let mut audio_editor_views: Vec<(
            common::model::ClipKey,
            common::model::AudioEditorViewState,
        )> = base
            .audio_editor_views
            .iter()
            .filter(|(k, _)| self.live_clip_key(**k).is_some())
            .map(|(k, v)| (*k, *v))
            .collect();
        audio_editor_views.sort_by_key(|(k, _)| (k.track_id, k.clip_id));
        let mut automation_editor_views: Vec<(
            common::model::AutomationClipKey,
            common::model::AudioEditorViewState,
        )> = base
            .automation_editor_views
            .iter()
            .filter(|(k, _)| {
                self.cur.song_doc.song()
                    .automation_lane_by_key(k.track, k.lane)
                    .is_some_and(|l| l.clip_by_id(k.clip).is_some())
            })
            .map(|(k, v)| (*k, *v))
            .collect();
        automation_editor_views.sort_by_key(|(k, _)| (k.track, k.lane, k.clip));
        // Fit / `Z` 縦ズームが張った lane 行高。**現存するレーンの分だけ**書き出し
        // (消えたレーンの orphan を溜めない)、キー順で並べて save 差分を安定させる。
        let mut lane_row_overrides: Vec<(common::model::AutomationLaneKey, u16)> = base
            .automation_lane_row_overrides
            .iter()
            .filter(|(k, _)| {
                self.cur.song_doc.song().automation_lane_by_key(k.track, k.lane).is_some()
            })
            .map(|(k, v)| (*k, *v))
            .collect();
        lane_row_overrides.sort_unstable_by_key(|(k, _)| *k);
        // 隠しレーンも同じ規則 (現存するレーンだけ、キー順)。
        let mut hidden_automation_lanes: Vec<common::model::AutomationLaneKey> = base
            .hidden_automation_lanes
            .iter()
            .filter(|k| self.cur.song_doc.song().automation_lane_by_key(k.track, k.lane).is_some())
            .copied()
            .collect();
        hidden_automation_lanes.sort_unstable();
        let plugin_editor_windows = self.of_live_devices(&self.cur.view.plugin_editor_windows);
        let plugin_editor_panels = self.of_live_devices(&self.cur.view.plugin_editor_panels);
        // r.md #129 (Q18): 開いている Par。現存して Par を持つ device の分だけ (`rack_panel_key_valid`)、キー順
        // (`BTreeSet` の順) で save 差分を安定させる。
        let open_rack_panels: Vec<common::model::RackPanelKey> =
            base.open_rack_panels.iter().copied().filter(|k| self.rack_panel_key_valid(*k)).collect();
        common::model::ViewState {
            arrange_zoom_x: base.arrange_zoom_x,
            panels: base.panels,
            arrange_scroll_beat: base.arrange_scroll_beat,
            arrange_follow: base.arrange_follow,
            // 再生ループ (ON/OFF + 範囲) は transport が live SSoT。 ここへ書くことで
            // 「dirty は立てないが保存される」 (= ズーム / スクロールと同じ扱い)。
            loop_region: self.cur.transport.loop_region,
            arrange_track_top: base.arrange_track_top,
            arrange_track_row_h: base.arrange_track_row_h,
            arrange_header_w: base.arrange_header_w,
            track_row_overrides: base.track_row_overrides.clone(),
            expanded_automation_tracks: expanded,
            automation_lane_row_overrides: lane_row_overrides,
            master_row_automation_expanded: base.master_row_automation_expanded,
            hidden_automation_lanes,
            collapsed_parallel_nodes: self.persisted_collapsed_parallel_nodes(base),
            collapsed_groups: self.persisted_collapsed_groups(base),
            arrange_snap_enabled: self.cur.view.arrange_snap_enabled,
            arrange_snap_choice: self.cur.view.arrange_snap_choice,
            pianoroll_snap_enabled: self.cur.view.pianoroll_snap_enabled,
            pianoroll_snap_choice: self.cur.view.pianoroll_snap_choice,
            piano_roll_fold: base.piano_roll_fold,
            snap_on_draw: self.cur.view.snap_on_draw,
            piano_roll_chord_guide: base.piano_roll_chord_guide,
            piano_roll_lane: base.piano_roll_lane,
            snap_live_input: self.cur.recording.snap_live_input,
            piano_roll_views,
            audio_editor_views,
            automation_editor_views,
            plugin_editor_windows,
            plugin_editor_panels,
            // r.md #87: ランチャー帯の見せ方 / 幅 / 列幅 / 横スクロール。
            // 「見方の都合」なので保存はするが dirty は立てない。
            launcher_layout: base.launcher_layout,
            launcher_width: base.launcher_width,
            launcher_scene_col_w: base.launcher_scene_col_w,
            launcher_scroll_scene: base.launcher_scroll_scene,
            open_rack_panels,
            // r.md #158: インスペクタの帯 / 詳細の開閉 (id の文字列、`BTreeSet` の順で差分を安定させる)。
            inspector_collapsed: base.inspector_folds.collapsed_ids(),
            inspector_open_details: base.inspector_folds.open_detail_ids(),
            chord_lane_hidden: !base.chord_band.visible,
            camera_lane_hidden: !base.camera_lane,
            chord_notation: base.chord_band.notation,
            chord_tools: self.cur.chord_tools.view,
        }
    }

    /// load 時に `ViewState` を AppData へ流し込む。 別プロジェクトの per-clip
    /// view が漏れないよう **必ず先に map をクリア**。 `view = None` (旧ファイル /
    /// view 未保存) なら globals は現状維持 (= 従来の fit-to-content / 既定値挙動)。
    /// 全値を有効域へ clamp して壊れた / 古い保存値を吸収する。
    ///
    /// `loop_region` は `view` と**別引数**で受ける: v28 以前の `.daw` は `ViewState`
    /// を持たないのにループ範囲は持つので、 loader
    /// ([`common::project::LoadedProject::loop_region`]) が両方を解決した値を渡す。
    /// ここで `view` から取ると、 旧ファイル用に `ViewState::default()` を合成する
    /// 羽目になり globals が既定値へ潰れる。 engine への `SetLoop` 送出も込みで
    /// [`AppData::set_loop_region`] を通す (= 復元忘れの故障モードを作らない)。
    ///
    /// `hidden_automation_lanes` も `loop_region` と同じく `view` と別引数
    /// ([`common::project::LoadedProject::hidden_automation_lanes`]): v36 以前は
    /// `AutomationLane.visible` (Song 側) から移行した値なので、`view = None` でも入る。
    pub fn restore_view_state(
        &mut self,
        view: Option<common::model::ViewState>,
        loop_region: common::model::LoopRegion,
        hidden_automation_lanes: Vec<common::model::AutomationLaneKey>,
    ) {
        self.cur.view.look.piano_roll_views.clear();
        self.cur.view.look.audio_editor_views.clear();
        self.cur.view.look.automation_editor_views.clear();
        // r.md #65: 別プロジェクトの窓位置が漏れないよう per-clip view と同様に先にクリア。
        self.cur.view.plugin_editor_windows.clear();
        self.cur.view.plugin_editor_panels.clear();
        // r.md #129 (Q18): 開いている Par も同じ (`view = None` の旧ファイルでも前プロジェクトを持ち越さない)。
        self.cur.view.look.open_rack_panels.clear();
        // r.md #158: インスペクタの帯の開閉も同じ (旧ファイルは「帯は全部開・詳細は閉」で開く)。
        self.cur.view.look.inspector_folds = crate::state::inspector_view::InspectorFolds::default();
        // ステップ入力は、いつも切から始める。
        self.cur.recording.step_input = false;
        self.set_loop_region(loop_region);
        // 消えたレーンのキーは捨てる (`automation_lane_row_overrides` と同じ)。
        self.cur.view.look.hidden_automation_lanes = hidden_automation_lanes
            .into_iter()
            .filter(|k| self.cur.song_doc.song().automation_lane_by_key(k.track, k.lane).is_some())
            .collect();
        let Some(v) = view else {
            // r.md #157: ViewState を持たない旧ファイル。コードの道具の設定 (試聴トラックは track id) と帯の表示は
            // 前のプロジェクトのものを持ち越さず既定に戻す (`Some` の経路は下で保存値を入れる)。
            self.restore_chord_tools_view(common::model::ChordToolsView::default());
            self.cur.view.look.chord_band = crate::state::chord_band::ChordBandView::default();
            self.cur.view.look.camera_lane = true;
            return;
        };
        let max_choice = (crate::view::snap::SNAP_LABELS.len() as u8).saturating_sub(1);
        self.cur.view.look.arrange_zoom_x = self.clamp_arrange_zoom(v.arrange_zoom_x);
        // 右カラムの段。壊れた高さ (NaN / 範囲外) は既定値へ寄せる (段が消える / 画面を埋めるのを防ぐ)。
        self.cur.view.look.panels = v.panels.sanitized();
        self.cur.view.look.arrange_scroll_beat = v.arrange_scroll_beat.max(0.0);
        self.cur.view.look.arrange_follow = v.arrange_follow;
        self.cur.view.look.arrange_track_top = v.arrange_track_top.max(0.0);
        self.cur.view.look.arrange_track_row_h = clamp_arrange_row_h(v.arrange_track_row_h);
        self.cur.view.look.arrange_header_w = clamp_arrange_header_w(v.arrange_header_w);
        self.cur.view.look.track_row_overrides = v
            .track_row_overrides
            .into_iter()
            .map(|(k, h)| (k, h.max(16)))
            .collect();
        self.cur.view.look.expanded_automation_tracks = v.expanded_automation_tracks.into_iter().collect();
        self.cur.view.look.collapsed_parallel_nodes = v.collapsed_parallel_nodes.into_iter().collect();
        self.cur.view.look.collapsed_groups =
            v.collapsed_groups.into_iter().filter(|id| self.cur.song_doc.song().track_by_id(*id).is_some()).collect();
        // r.md #129 (Q18): 開いている Par。現存して Par を持つ device の分だけ入れる (保存と同じ
        // `rack_panel_key_valid`。r.md #158 より前のファイルの字幕デバイスの鍵はここで落ちる)。
        let open_rack_panels: Vec<common::model::RackPanelKey> =
            v.open_rack_panels.into_iter().filter(|k| self.rack_panel_key_valid(*k)).collect();
        self.cur.view.look.open_rack_panels = open_rack_panels.into_iter().collect();
        // r.md #158: 知らない id (新しい版が足した帯) は捨てる。
        self.cur.view.look.inspector_folds =
            crate::state::inspector_view::InspectorFolds::from_ids(&v.inspector_collapsed, &v.inspector_open_details);
        // レーン行高は `after_song_replaced` が前 project ぶんを消した後にここで入れ直す
        // (消えたレーンのキーは捨てる)。下限だけ効かせるのは `track_row_overrides` と同じ。
        self.cur.view.look.automation_lane_row_overrides = v
            .automation_lane_row_overrides
            .into_iter()
            .filter(|(k, _)| {
                self.cur.song_doc.song().automation_lane_by_key(k.track, k.lane).is_some()
            })
            .map(|(k, h)| (k, h.max(16)))
            .collect();
        self.cur.view.look.master_row_automation_expanded = v.master_row_automation_expanded;
        self.cur.view.arrange_snap_enabled = v.arrange_snap_enabled;
        self.cur.view.arrange_snap_choice = v.arrange_snap_choice.min(max_choice);
        self.cur.view.pianoroll_snap_enabled = v.pianoroll_snap_enabled;
        self.cur.view.pianoroll_snap_choice = v.pianoroll_snap_choice.min(max_choice);
        self.cur.view.look.piano_roll_fold = v.piano_roll_fold;
        self.cur.view.snap_on_draw = v.snap_on_draw;
        self.cur.view.look.piano_roll_chord_guide = v.piano_roll_chord_guide;
        self.cur.view.look.piano_roll_lane = v.piano_roll_lane;
        self.cur.recording.snap_live_input = v.snap_live_input;
        self.restore_chord_tools_view(v.chord_tools);
        // r.md #87: ランチャー帯。負の値 / NaN は「未設定」へ潰し、widget の既定幅に任せる
        // (壊れた保存値で帯が消える / 画面外へ飛ぶのを防ぐ)。
        self.cur.view.look.launcher_layout = v.launcher_layout;
        self.cur.view.look.chord_band.visible = !v.chord_lane_hidden;
        self.cur.view.look.camera_lane = !v.camera_lane_hidden;
        self.cur.view.look.chord_band.notation = v.chord_notation;
        self.cur.view.look.launcher_width = sanitize_launcher_px(v.launcher_width);
        self.cur.view.look.launcher_scene_col_w = sanitize_launcher_px(v.launcher_scene_col_w);
        self.cur.view.look.launcher_scroll_scene =
            if v.launcher_scroll_scene.is_finite() { v.launcher_scroll_scene.max(0.0) } else { 0.0 };
        // 選択 (時間範囲) は session-only なので復元しない
        // (`docs/plan_range_selection.md` §2.3)。
        for (k, mut pv) in v.piano_roll_views {
            pv.zoom_x = crate::app_types::clamp_piano_roll_zoom_x(pv.zoom_x);
            pv.zoom_y = crate::app_types::clamp_piano_roll_zoom_y(pv.zoom_y);
            pv.top_pitch = pv.top_pitch.clamp(11, 127);
            let Some(head) = self.piano_roll_view_head(k) else { continue };
            // 左の限りは、読むとき・動かすときに掛ける (`AppData::piano_roll_view_state`)。
            pv.scroll_beat = if pv.scroll_beat.is_finite() { head + pv.scroll_beat } else { head };
            self.cur.view.look.piano_roll_views.insert(k, pv);
        }
        for (k, mut av) in v.audio_editor_views {
            // r.md #44: start_beat は content-local 軸で、左端を外へ伸ばした clip では
            // 負にもなる (= 0 で clamp しない)。描画側が窓で clamp し直す。
            if !av.start_beat.is_finite() {
                av.start_beat = 0.0;
            }
            av.len_beats = av.len_beats.max(0.0);
            self.cur.view.look.audio_editor_views.insert(k, av);
        }
        // 値域は描画側がクリップ長で clamp する。ここは壊れた値だけ落とす。
        for (k, v) in v.automation_editor_views {
            if v.start_beat.is_finite() && v.len_beats.is_finite() && v.len_beats > 0.0 {
                self.cur.view.look.automation_editor_views.insert(k, v);
            }
        }
        // r.md #65: エディタ窓のジオメトリ。現存しない device の stale entry は捨てる。
        // 位置 (`x`/`y`) は **clamp しない** — マルチモニタでは負値が正当で、
        // 画面外かどうかの判定はモニタ構成を知る plugin-host 側が open 時に行う。
        // サイズ 0 の entry は **1 へ clamp せず捨てる**: 0 は「最小化中に採られた
        // 縮退値」を意味し、1 に昇格させると「有効な 1×1 の窓サイズ」に化けて
        // 次回 open で 1×1 のエディタが出る。上限だけ健全域へ丸める。
        for (device_id, mut g) in v.plugin_editor_windows {
            if g.width == 0
                || g.height == 0
                || find_device_by_id(self.cur.song_doc.song(), device_id).is_none()
            {
                continue;
            }
            g.width = g.width.min(16_384);
            g.height = g.height.min(16_384);
            // 前の版は、内蔵シンセの画面の位置もここに残していた。
            if self.is_fm4(device_id) {
                let pos = Some((g.x as f32, g.y as f32));
                self.cur.view.plugin_editor_panels.entry(device_id).or_default().pos = pos;
                continue;
            }
            self.cur.view.plugin_editor_windows.insert(device_id, g);
        }
        for (device_id, mut p) in v.plugin_editor_panels {
            if find_device_by_id(self.cur.song_doc.song(), device_id).is_none() {
                continue;
            }
            p.pos = p.pos.filter(|(x, y)| x.is_finite() && y.is_finite());
            p.scale = p.scale.filter(|s| s.is_finite()).map(crate::handler::device_window::clamp_scale);
            self.cur.view.plugin_editor_panels.insert(device_id, p);
        }
    }
}


/// r.md #87: 保存された px 値を「未設定 (`0.0`)」か「正の px」に正す。
/// NaN / 負値が入ると帯が消えたり `Rect` が破綻するので、load の 1 か所で潰す。
fn sanitize_launcher_px(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 { v } else { 0.0 }
}
