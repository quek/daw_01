//! handler::camera_look — 画面の状態とショット ([`ShotLook`]) の変換 (`docs/plan_daw_screen_mv.md` §5.2 / §5.3)。
//!
//! 採るのは [`AppData::capture_shot_look`]、当てるのは [`AppData::apply_shot_look`] と [`AppData::place_shot`] だけ。
//! 横と縦の寸法はレーン領域の実寸 (`last_arrange_lanes_size`) と、widget が積んだ行 (`last_arrange_rows`) に対する割合で
//! 持つので、当てる側は 1 フレーム描いて [`LayoutProbe`] が落ち着くまで繰り返す。

use common::model::{
    LaneRef, MASTER_TRACK_ID, PianoRollViewState, Shot, ShotAutomationClip, ShotCell, ShotClip, ShotClipEditor,
    ShotDeviceWindow, ShotLauncher, ShotLook, ShotMixer, ShotRow, ShotSelection, ShotSpan, TimeSelection, editor_left,
};

use crate::app_types::{clamp_arrange_header_w, clamp_arrange_row_h, clamp_piano_roll_zoom_x, clamp_piano_roll_zoom_y};
use crate::event_launcher::{LauncherCellKey, LauncherRow};
use crate::handler::device_window::{DeviceWindow, clamp_scale};
use crate::handler::launcher_cells::cell_exists;
use crate::handler::pianoroll_open::clip_range;
use crate::state::camera::{ScreenLook, ScreenState, SidePanels};
use crate::state::chord_band::ChordBandView;
use crate::state::inspector_view::InspectorFolds;
use crate::state::{AppData, SelectionState};
use crate::view::device_windows;
use crate::view::mixer_columns::MixerColumns;
use crate::widgets::arrangement::{ArrangementRow, ArrangementRowKey};

/// ショットを当てた後の 1 フレームで動きうる寸法。2 回続けて同じなら画面は落ち着いている。
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutProbe {
    lanes: (f32, f32),
    rows: Vec<ArrangementRow>,
    track_top: f32,
    inspector: (f32, f32),
    mixer_scroll_x: f32,
    piano_roll_grid: (f32, f32),
}

impl AppData {
    /// 今の画面を、頭が `head` 拍のショットの形にする。アレンジのレーンがまだ描かれていなければ `None` (割合にできない)。
    pub(crate) fn capture_shot_look(&self, head: f64) -> Option<ShotLook> {
        let (lanes_w, lanes_h) = self.cur.peph.last_arrange_lanes_size;
        if lanes_w < 1.0 || lanes_h < 1.0 {
            return None;
        }
        let (now, side) = (&self.cur.view.look, self.ui_prefs.side);
        let song = self.cur.song_doc.song();
        let rows = &self.cur.peph.last_arrange_rows;
        let top = now.arrange_track_top;
        let top_row = rows
            .iter()
            .find(|r| top < r.content_top + r.height)
            .map(|r| (shot_row(r.key), ((top - r.content_top) / r.height.max(1.0)).max(0.0)));
        let mut track_row_h: Vec<(u32, f32)> =
            now.track_row_overrides.iter().map(|(id, h)| (*id, f32::from(*h) / lanes_h)).collect();
        track_row_h.sort_unstable_by_key(|(id, _)| *id);
        // レーンの高さは曲の中身 (`AutomationLane.height_px`) にも居るので、上書きではなく積まれた行から採る。
        let lane_row_h = rows
            .iter()
            .filter_map(|r| match r.key {
                ArrangementRowKey::Lane(k) => Some((k, r.height / lanes_h)),
                ArrangementRowKey::Track(_) => None,
            })
            .collect();
        let mut selected_envelopes: Vec<(u64, usize)> = now.fm4_selected_env.iter().map(|(k, v)| (*k, *v)).collect();
        selected_envelopes.sort_unstable();
        let (selection, selected_cells) = self.capture_selection(head);
        Some(ShotLook {
            left_beats: now.arrange_scroll_beat - head,
            visible_beats: self.arrange_visible_beats(),
            // 追従方式は手のスクロールで Off に落ちる `arrange_follow` からは採らず、直前のショットから継ぐ。
            follow: song.camera.shot_at(head).map(|s| s.look.follow).unwrap_or_default(),
            top_row,
            row_h: now.arrange_track_row_h / lanes_h,
            track_row_h,
            lane_row_h,
            header_w: now.arrange_header_w,
            expanded_automation_tracks: sorted(&now.expanded_automation_tracks),
            master_automation_expanded: now.master_row_automation_expanded,
            hidden_automation_lanes: sorted(&now.hidden_automation_lanes),
            collapsed_groups: sorted(&now.collapsed_groups),
            panels: now.panels,
            inspector_open: side.inspector_open,
            inspector_w: side.inspector_w,
            selected_tracks: self.cur.selection.selected_track_ids.clone(),
            track_pressed: self.cur.selection.track_pressed,
            inspector_collapsed: now.inspector_folds.collapsed_ids(),
            inspector_open_details: now.inspector_folds.open_detail_ids(),
            open_rack_panels: now.open_rack_panels.iter().copied().collect(),
            collapsed_parallel_nodes: sorted(&now.collapsed_parallel_nodes),
            master_panel_open: side.master_panel_open,
            master_panel_w: side.master_panel_w,
            master_panel_sections: side.master_panel_sections,
            inspector_scroll: now.inspector_scroll,
            chord_lane: now.chord_band.visible,
            chord_notation: now.chord_band.notation,
            camera_lane: now.camera_lane,
            launcher: ShotLauncher {
                layout: now.launcher_layout,
                width: now.launcher_width,
                scene_col_w: now.launcher_scene_col_w,
                scroll_scene: now.launcher_scroll_scene,
            },
            mixer: ShotMixer {
                comp_open: now.strip_comp_open,
                eq_open: now.strip_eq_open,
                sends_open: now.sends_band_open,
                launcher_open: now.mixer_launcher_open,
                launcher_row: now.mixer_launcher_scroll,
                left_column: MixerColumns::new(self)
                    .scrolled_at(now.mixer_scroll_x)
                    .map(|c| (column_row(c.row), (now.mixer_scroll_x - c.x) / c.w)),
            },
            selection,
            selected_cells,
            clip_editor: self.capture_clip_editor(head),
            piano_roll_fold: now.piano_roll_fold,
            piano_roll_chord_guide: now.piano_roll_chord_guide,
            piano_roll_lane: now.piano_roll_lane,
            audio_editor_gain: now.audio_editor_vertical_gain,
            device_windows: self.capture_device_windows(),
            selected_envelopes,
            auto_filter_envelope: now.auto_filter_envelope.iter().copied().collect(),
            auto_filter_sidechain: now.auto_filter_sidechain.iter().copied().collect(),
        })
    }

    fn capture_selection(&self, head: f64) -> (Option<ShotSelection>, Vec<ShotCell>) {
        let song = self.cur.song_doc.song();
        let cells = self
            .cur
            .selection
            .selected_launcher_cells
            .iter()
            .map(|c| match *c {
                LauncherCellKey::Track(k) => ShotCell::Track(k),
                LauncherCellKey::Lane(k) => ShotCell::Lane(k),
            })
            .collect();
        // ショットは選択からクリップを開くので、ノートの面で開いたままのクリップは、それを選ぶ範囲にして覚える。
        // 窓がどれも重なる所があればそこだけにする (外側まで取ると、同じトラックのほかのクリップまで開く)。
        let range = if self.cur.selection.opened.clips.is_empty() {
            self.cur.selection.time.clone()
        } else {
            let shown = self.shown_pianoroll_clips();
            let windows = shown.iter().filter_map(|k| song.clip_by_key(*k)).map(common::model::Clip::song_window);
            let common = windows.reduce(|a, b| (a.0.max(b.0), a.1.min(b.1))).filter(|(a, b)| a < b);
            clip_range(song, &shown).map(|mut range| {
                (range.start_beat, range.end_beat) = common.unwrap_or((range.start_beat, range.end_beat));
                range
            })
        };
        let selection = range.and_then(|t| {
            let (mut start, mut end) = (t.start_beat, t.end_beat);
            let mut lanes: Vec<LaneRef> = Vec::new();
            for lane in &t.lanes {
                let row = match *lane {
                    LaneRef::Track(_) | LaneRef::Automation(_) => *lane,
                    // エディタの中の行は、そのクリップを開いていたことだけを覚える。セルの中なら `cells` が持つ。
                    LaneRef::KeyTrack { clip, .. } | LaneRef::AudioLane(clip) => {
                        let track = song.track_by_id(clip.track_id)?;
                        let Some(c) = track.clips.iter().find(|c| c.id == clip.clip_id) else { continue };
                        let (a, b) = c.song_window();
                        (start, end) = (start.min(a), end.max(b));
                        LaneRef::Track(clip.track_id)
                    }
                };
                if !lanes.contains(&row) {
                    lanes.push(row);
                }
            }
            (!lanes.is_empty()).then_some(ShotSelection { start_beats: start - head, end_beats: end - head, lanes })
        });
        (selection, cells)
    }

    fn capture_clip_editor(&self, head: f64) -> Option<ShotClipEditor> {
        let song = self.cur.song_doc.song();
        // 左端 (クリップの窓の頭からの拍) → ショットが持つ形。
        let left = |cell: bool, clip_start: f64, start: f64| if cell { start } else { clip_start + start - head };
        if let Some(key) = self.automation_editor_target() {
            let (start, visible_beats, _) = self.automation_editor_view(key)?;
            let clip_start = song.automation_lane_by_key(key.track, key.lane)?.clip_by_id(key.clip)?.start_beat;
            let clip = ShotAutomationClip::new(song, key, head);
            let span = ShotSpan { left_beats: left(clip.is_cell(), clip_start, start), visible_beats };
            return Some(ShotClipEditor::Automation { clip, span });
        }
        if let Some((key, c)) = self.cur.peph.audio_editor_clip.and_then(|k| Some((k, self.clip_at(k)?))) {
            let (start, visible_beats) = self.audio_editor_view(c);
            let clip = ShotClip::new(song, key, head);
            let left_beats = left(clip.is_cell(), c.start_beat, start - c.content_offset_beats);
            return Some(ShotClipEditor::Audio { clip, span: ShotSpan { left_beats, visible_beats } });
        }
        let shown = self.shown_pianoroll_clips();
        let key = self.pianoroll_target_in(&shown)?;
        let (grid_w, grid_h) = self.cur.peph.last_pianoroll_grid_size;
        if grid_w < 1.0 || grid_h < 1.0 {
            return None;
        }
        let v = self.piano_roll_view_state();
        let clip = ShotClip::new(song, key, head);
        let origin = self.pianoroll_origin_in(&shown);
        // セルはループの頭からの拍 (曲の頭を持たない)。
        let zero = if clip.is_cell() { self.pianoroll_window_in(&shown).0 } else { head };
        let left_beats = origin + f64::from(v.scroll_beat) - zero;
        Some(ShotClipEditor::PianoRoll {
            clip,
            span: ShotSpan { left_beats, visible_beats: f64::from(grid_w / v.zoom_x.max(1.0)) },
            top_pitch: v.top_pitch,
            visible_pitches: grid_h / v.zoom_y.max(1.0),
        })
    }

    /// 浮かぶ画面が動ける範囲 (本体の画面から自分の大きさを引いた分、px)。
    fn device_window_room(&self, window: DeviceWindow) -> (f32, f32) {
        let (w, h) = self.ui_ephemeral.screen_size;
        let (own_w, own_h) = device_windows::window_size(self, window);
        ((w - own_w).max(0.0), (h - own_h).max(0.0))
    }

    fn capture_device_windows(&self) -> Vec<ShotDeviceWindow> {
        let (w, h) = self.ui_ephemeral.screen_size;
        let screen = daw_ui_renderer::Rect { x: 0.0, y: 0.0, w, h };
        let frac = |v: f32, room: f32| if room > 0.0 { v / room } else { 0.0 };
        // 自分の窓に出しているエディタも、ショットでは本体の中に映す (カメラが画面を持っている間は、映っているものだけ)。
        let apart = (!self.camera_drives_screen()).then(|| self.editors_in_own_windows()).into_iter().flatten();
        // 開いたばかりで絵がまだ来ていないものも入れる。
        let inside = self.cur.view.look.device_windows.iter().copied().filter(|w| self.is_live_device(w.device_id));
        inside
            .chain(apart)
            .map(|win| {
                let r = device_windows::window_rect(self, win, screen);
                let room = self.device_window_room(win);
                ShotDeviceWindow { device_id: win.device_id, x: frac(r.x, room.0), y: frac(r.y, room.1), scale: win.scale }
            })
            .collect()
    }

    /// ショットの見た目を画面に当てる。消えたトラック / クリップ / device は飛ばす。横の位置は [`Self::place_shot`]。
    pub(crate) fn apply_shot_look(&mut self, shot: &Shot) {
        let look = &shot.look;
        let (lanes_w, lanes_h) = self.cur.peph.last_arrange_lanes_size;
        // 行の高さは整数 px でしか持てない (`track_row_overrides`)。
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let row_px = |frac: f32| clamp_arrange_row_h(frac * lanes_h).round() as u16;
        let top = look
            .top_row
            .and_then(|(key, frac)| {
                let r = self.cur.peph.last_arrange_rows.iter().find(|r| shot_row(r.key) == key)?;
                Some((r.content_top + r.height * frac).max(0.0))
            })
            .unwrap_or(0.0);
        #[allow(clippy::cast_possible_truncation)]
        let zoom = self.clamp_arrange_zoom((f64::from(lanes_w) / look.visible_beats) as f32);
        let beside_w = look.inspector_w;
        let window = |(cascade, w): (usize, &ShotDeviceWindow)| {
            let scale = clamp_scale(w.scale);
            let mut window = DeviceWindow { device_id: w.device_id, cascade, beside_w, pos: None, scale };
            let room = self.device_window_room(window);
            window.pos = Some((w.x * room.0, w.y * room.1));
            window
        };
        let now = &self.cur.view.look;
        let next = ScreenLook {
            collapsed_groups: look.collapsed_groups.iter().copied().collect(),
            strip_comp_open: look.mixer.comp_open,
            strip_eq_open: look.mixer.eq_open,
            sends_band_open: look.mixer.sends_open,
            mixer_launcher_open: look.mixer.launcher_open,
            mixer_launcher_scroll: look.mixer.launcher_row,
            open_rack_panels: look.open_rack_panels.iter().copied().filter(|k| self.rack_panel_key_valid(*k)).collect(),
            device_windows: look.device_windows.iter().enumerate().map(window).collect(),
            fm4_selected_env: look.selected_envelopes.iter().copied().collect(),
            auto_filter_envelope: look.auto_filter_envelope.iter().copied().collect(),
            auto_filter_sidechain: look.auto_filter_sidechain.iter().copied().collect(),
            inspector_folds: InspectorFolds::from_ids(&look.inspector_collapsed, &look.inspector_open_details),
            expanded_automation_tracks: look.expanded_automation_tracks.iter().copied().collect(),
            collapsed_parallel_nodes: look.collapsed_parallel_nodes.iter().copied().collect(),
            master_row_automation_expanded: look.master_automation_expanded,
            hidden_automation_lanes: look.hidden_automation_lanes.iter().copied().collect(),
            track_row_overrides: look.track_row_h.iter().map(|(id, h)| (*id, row_px(*h))).collect(),
            panels: look.panels,
            audio_editor_vertical_gain: look.audio_editor_gain.clamp(0.25, 16.0),
            // クリップごとの見方は `place_shot` が書く。
            audio_editor_views: now.audio_editor_views.clone(),
            automation_editor_views: now.automation_editor_views.clone(),
            piano_roll_views: now.piano_roll_views.clone(),
            multi_clip_view: now.multi_clip_view,
            multi_clip_view_key: Vec::new(),
            arrange_zoom_x: zoom,
            arrange_scroll_beat: now.arrange_scroll_beat,
            arrange_follow: look.follow,
            arrange_track_top: top,
            arrange_track_row_h: clamp_arrange_row_h(look.row_h * lanes_h),
            automation_lane_row_overrides: look.lane_row_h.iter().map(|(k, h)| (*k, row_px(*h))).collect(),
            arrange_header_w: clamp_arrange_header_w(look.header_w),
            piano_roll_fold: look.piano_roll_fold,
            piano_roll_chord_guide: look.piano_roll_chord_guide,
            piano_roll_lane: look.piano_roll_lane,
            launcher_layout: look.launcher.layout,
            launcher_width: look.launcher.width,
            launcher_scene_col_w: look.launcher.scene_col_w,
            launcher_scroll_scene: look.launcher.scroll_scene,
            chord_band: ChordBandView { visible: look.chord_lane, notation: look.chord_notation },
            camera_lane: look.camera_lane,
            mixer_scroll_x: 0.0,
            inspector_scroll: look.inspector_scroll,
        };
        let song = self.cur.song_doc.song();
        let (mut audio, mut automation, mut piano_roll) = (None, None, None);
        match &look.clip_editor {
            Some(ShotClipEditor::Audio { clip, .. }) => audio = clip.resolve(song, shot.start_beat),
            Some(ShotClipEditor::Automation { clip, .. }) => automation = clip.resolve(song, shot.start_beat),
            Some(ShotClipEditor::PianoRoll { clip, .. }) => piano_roll = clip.resolve(song, shot.start_beat),
            None => {}
        }
        let screen = ScreenState {
            look: next,
            selection: self.shot_selection(shot),
            audio_editor_clip: audio,
            automation_editor_clip: automation,
            pianoroll_focus_clip: piano_roll,
        };
        screen.restore(&mut self.cur);
        self.ui_prefs.side = SidePanels {
            inspector_open: look.inspector_open,
            inspector_w: look.inspector_w,
            master_panel_open: look.master_panel_open,
            master_panel_w: look.master_panel_w,
            master_panel_sections: look.master_panel_sections,
        };
        // ここから先は、当てた後の画面から決まるもの。
        let scroll = look.mixer.left_column.and_then(|(row, frac)| {
            MixerColumns::new(self).scrolled.iter().find(|c| column_row(c.row) == row).map(|c| c.x + c.w * frac)
        });
        self.cur.view.look.mixer_scroll_x = scroll.unwrap_or(0.0);
        // 複数クリップの見方は `place_shot` が書くので、widget に合わせ直させない。
        let shown = self.shown_pianoroll_clips();
        if shown.len() >= 2 {
            self.cur.view.look.multi_clip_view_key = shown;
        }
        self.sync_meter_control();
    }

    /// ショットの選択。他の面の選択と基点は持たない。
    pub(crate) fn shot_selection(&self, shot: &Shot) -> SelectionState {
        let look = &shot.look;
        let song = self.cur.song_doc.song();
        let track_alive = |id: u32| id == MASTER_TRACK_ID || song.track_by_id(id).is_some();
        let time = look.time_selection(shot.start_beat).and_then(|mut t| {
            t.lanes.retain(|l| match *l {
                LaneRef::Automation(k) => song.automation_lane_by_key(k.track, k.lane).is_some(),
                l => track_alive(l.track_id()),
            });
            TimeSelection::new(t.start_beat, t.end_beat, t.lanes)
        });
        let cell = |c: &ShotCell| match *c {
            ShotCell::Track(k) => LauncherCellKey::Track(k),
            ShotCell::Lane(k) => LauncherCellKey::Lane(k),
        };
        SelectionState {
            track_pressed: look.track_pressed,
            time,
            selected_launcher_cells: look.selected_cells.iter().map(cell).filter(|c| cell_exists(song, *c)).collect(),
            selected_track_ids: look.selected_tracks.iter().copied().filter(|id| track_alive(*id)).collect(),
            ..SelectionState::default()
        }
    }

    /// 時刻 `beat` の横の位置を置く (アレンジとクリップのエディタ)。時刻だけで決まるので、どこから始めても同じ絵になる
    /// ([`Shot::left_at`] / [`editor_left`])。
    pub(crate) fn place_shot(&mut self, shot: &Shot, beat: f64) {
        self.cur.view.look.arrange_scroll_beat = shot.left_at(beat, self.arrange_visible_beats()).max(0.0);
        if let Some(editor) = &shot.look.clip_editor {
            self.place_clip_editor(shot, editor, beat);
        }
    }

    fn place_clip_editor(&mut self, shot: &Shot, editor: &ShotClipEditor, beat: f64) {
        let song = self.cur.song_doc.song();
        let span = editor.span();
        // `window` = 出しているクリップの範囲。アレンジのクリップは曲の時間、セルは頭が 0 の自分の軸 (`start_beat` は常に 0)。
        let left = |cell: bool, pos: Option<f64>, visible: f64, window: (f64, f64)| {
            let (pos, stored) =
                if cell { (pos, span.left_beats) } else { (Some(beat), shot.start_beat + span.left_beats) };
            editor_left(shot.look.follow, pos, stored, visible, window) - window.0
        };
        match editor {
            ShotClipEditor::Automation { clip, .. } => {
                let Some(key) = self.automation_editor_target() else { return };
                let Some(c) = song.automation_lane_by_key(key.track, key.lane).and_then(|l| l.clip_by_id(key.clip))
                else {
                    return;
                };
                let pos = self.automation_editor_playhead_beat(key).map(|b| b - c.start_beat);
                let window = (c.start_beat, c.start_beat + c.length_beats);
                let start = left(clip.is_cell(), pos, span.visible_beats, window);
                self.set_automation_editor_view(key, start, span.visible_beats);
            }
            ShotClipEditor::Audio { clip, .. } => {
                let Some(key) = self.cur.peph.audio_editor_clip else { return };
                let Some(c) = self.clip_at(key) else { return };
                let pos = self.editor_playhead_beat(key).map(|b| b - c.start_beat);
                let start = left(clip.is_cell(), pos, span.visible_beats, c.song_window());
                self.set_audio_editor_zoom(c.content_offset_beats + start, span.visible_beats);
            }
            ShotClipEditor::PianoRoll { clip, top_pitch, visible_pitches, .. } => {
                let (grid_w, grid_h) = self.cur.peph.last_pianoroll_grid_size;
                let shown = self.shown_pianoroll_clips();
                let Some(key) = self.pianoroll_target_in(&shown) else { return };
                if grid_w < 1.0 || grid_h < 1.0 {
                    return;
                }
                #[allow(clippy::cast_possible_truncation)]
                let zoom_x = clamp_piano_roll_zoom_x((f64::from(grid_w) / span.visible_beats) as f32);
                let window = self.pianoroll_window_in(&shown);
                // セルのショットはループの頭を 0 とする軸で持つ。
                let zero = if clip.is_cell() { window.0 } else { 0.0 };
                let pos = self.pianoroll_playhead_beat(key).map(|b| b - zero);
                let start = left(clip.is_cell(), pos, f64::from(grid_w / zoom_x), (window.0 - zero, window.1 - zero));
                let origin = self.pianoroll_origin_in(&shown);
                #[allow(clippy::cast_possible_truncation)]
                let view = PianoRollViewState {
                    zoom_x,
                    zoom_y: clamp_piano_roll_zoom_y(grid_h / visible_pitches),
                    top_pitch: (*top_pitch).clamp(11, 127),
                    scroll_beat: ((window.0 + start).max(self.pianoroll_scroll_floor_in(&shown)) - origin) as f32,
                };
                if let Some(v) = self.piano_roll_view_entry_in(&shown) {
                    *v = view;
                }
            }
        }
    }

    pub(crate) fn layout_probe(&self) -> LayoutProbe {
        let (look, peph) = (&self.cur.view.look, &self.cur.peph);
        LayoutProbe {
            lanes: peph.last_arrange_lanes_size,
            rows: peph.last_arrange_rows.clone(),
            track_top: look.arrange_track_top,
            inspector: (peph.inspector_body_h, look.inspector_scroll),
            mixer_scroll_x: look.mixer_scroll_x,
            piano_roll_grid: peph.last_pianoroll_grid_size,
        }
    }
}

fn shot_row(key: ArrangementRowKey) -> ShotRow {
    match key {
        ArrangementRowKey::Track(id) => ShotRow::Track(id),
        ArrangementRowKey::Lane(k) => ShotRow::Lane(k),
    }
}

fn column_row(row: LauncherRow) -> ShotRow {
    match row {
        LauncherRow::Track(id) => ShotRow::Track(id),
        LauncherRow::Lane(k) => ShotRow::Lane(k),
    }
}

fn sorted<T: Ord + Copy>(items: &std::collections::HashSet<T>) -> Vec<T> {
    let mut v: Vec<T> = items.iter().copied().collect();
    v.sort_unstable();
    v
}
