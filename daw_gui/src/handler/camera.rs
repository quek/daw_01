//! handler::camera — ショットを置く / 画面に当てる / 元の見方へ戻す (`docs/plan_daw_screen_mv.md` §5.3)。
//!
//! 画面の状態とショット ([`ShotLook`]) の変換はここだけが持つ ([`AppData::capture_shot_look`] と
//! [`AppData::apply_shot_look`])。横と縦の寸法はレーン領域の実寸 (`last_arrange_lanes_size`) と、widget が積んだ行
//! (`last_arrange_rows`) に対する割合で持つので、当てる側は 1 フレーム描いて実寸が落ち着くまで繰り返す
//! (`view::runner::screen_export`)。

use common::model::{MASTER_TRACK_ID, Shot, ShotLook, ShotRow};

use crate::app_types::{clamp_arrange_header_w, clamp_arrange_row_h};
use crate::event_camera::CameraEvent;
use crate::state::AppData;
use crate::state::camera::ViewBase;
use crate::state::inspector_view::InspectorFolds;
use crate::widgets::arrangement::{ArrangementRow, ArrangementRowKey};

/// ショットを当てた後の 1 フレームで動きうる寸法。2 回続けて同じなら画面は落ち着いている。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LayoutProbe {
    lanes: (f32, f32),
    rows: Vec<ArrangementRow>,
    zoom_x: f32,
    scroll_beat: f64,
    track_top: f32,
    inspector_body_h: f32,
}

impl AppData {
    pub(crate) fn handle_camera_event(&mut self, ev: CameraEvent) {
        match ev {
            CameraEvent::PutShot { beat } => self.put_shot(beat),
            CameraEvent::SetShotFollow { id, follow } => {
                self.edit_song_checked(|song| match song.camera.shots.iter_mut().find(|s| s.id == id) {
                    Some(s) if s.look.follow != follow => {
                        s.look.follow = follow;
                        true
                    }
                    _ => false,
                });
            }
        }
    }

    fn put_shot(&mut self, beat: Option<f64>) {
        let beat = beat.or(self.cur.transport.playhead_beat).unwrap_or(0.0);
        if !beat.is_finite() || beat < 0.0 {
            return;
        }
        let Some(look) = self.capture_shot_look(beat) else {
            self.ui_ephemeral.status_message = "アレンジが見えていないので、ショットを置けません".into();
            return;
        };
        let placed = self.edit_song_checked(|song| {
            let id = match song.camera.shot_starting_at(beat) {
                Some(s) if s.look == look => return false,
                Some(s) => s.id,
                None => song.alloc_shot_id(),
            };
            song.camera.put(Shot { id, start_beat: beat, name: String::new(), look });
            true
        });
        if placed {
            self.ui_ephemeral.status_message = format!("ショットを置きました ({beat:.2} 拍)");
        }
    }

    /// 今の画面をショットの形にする。アレンジのレーンがまだ描かれていなければ `None` (割合にできない)。
    fn capture_shot_look(&self, beat: f64) -> Option<ShotLook> {
        let (lanes_w, lanes_h) = self.cur.peph.last_arrange_lanes_size;
        if lanes_w < 1.0 || lanes_h < 1.0 {
            return None;
        }
        let now = ViewBase::capture(self);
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
        // 追従方式は手のスクロールで Off に落ちる `arrange_follow` からは採らず、直前のショットから継ぐ。
        let follow = self
            .cur
            .song_doc
            .song()
            .camera
            .shot_at(beat)
            .map(|s| s.look.follow)
            .unwrap_or_default();
        Some(ShotLook {
            left_beats: now.arrange_scroll_beat - beat,
            visible_beats: self.arrange_visible_beats(),
            follow,
            top_row,
            row_h: now.arrange_track_row_h / lanes_h,
            track_row_h,
            lane_row_h,
            header_w: now.arrange_header_w,
            expanded_automation_tracks: sorted(now.expanded_automation_tracks),
            master_automation_expanded: now.master_row_automation_expanded,
            hidden_automation_lanes: sorted(now.hidden_automation_lanes),
            collapsed_groups: sorted(now.collapsed_groups),
            panels: now.panels,
            inspector_open: now.inspector_open,
            inspector_w: now.inspector_w,
            selected_tracks: now.selected_track_ids,
            inspector_collapsed: now.inspector_folds.collapsed_ids(),
            inspector_open_details: now.inspector_folds.open_detail_ids(),
            open_rack_panels: now.open_rack_panels.into_iter().collect(),
            collapsed_parallel_nodes: sorted(now.collapsed_parallel_nodes),
            master_panel_open: now.master_panel_open,
            master_panel_w: now.master_panel_w,
            master_panel_sections: now.master_panel_sections,
        })
    }

    /// ショットの見た目を画面に当てる。消えたトラック / device は飛ばす。横の左端は [`Self::place_shot`]。
    pub(crate) fn apply_shot_look(&mut self, look: &ShotLook) {
        let (lanes_w, lanes_h) = self.cur.peph.last_arrange_lanes_size;
        let song = self.cur.song_doc.song();
        let selected: Vec<u32> = look
            .selected_tracks
            .iter()
            .copied()
            .filter(|id| *id == MASTER_TRACK_ID || song.track_by_id(*id).is_some())
            .collect();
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
        ViewBase {
            arrange_zoom_x: zoom,
            arrange_scroll_beat: self.cur.view.arrange_scroll_beat,
            arrange_follow: look.follow,
            arrange_track_top: top,
            arrange_track_row_h: clamp_arrange_row_h(look.row_h * lanes_h),
            arrange_header_w: clamp_arrange_header_w(look.header_w),
            track_row_overrides: look.track_row_h.iter().map(|(id, h)| (*id, row_px(*h))).collect(),
            automation_lane_row_overrides: look.lane_row_h.iter().map(|(k, h)| (*k, row_px(*h))).collect(),
            expanded_automation_tracks: look.expanded_automation_tracks.iter().copied().collect(),
            master_row_automation_expanded: look.master_automation_expanded,
            hidden_automation_lanes: look.hidden_automation_lanes.iter().copied().collect(),
            collapsed_groups: look.collapsed_groups.iter().copied().collect(),
            collapsed_parallel_nodes: look.collapsed_parallel_nodes.iter().copied().collect(),
            open_rack_panels: look.open_rack_panels.iter().copied().filter(|k| self.rack_panel_key_valid(*k)).collect(),
            inspector_folds: InspectorFolds::from_ids(&look.inspector_collapsed, &look.inspector_open_details),
            panels: look.panels,
            // クリップのエディタの見方はまだショットに入らない (P10)。
            piano_roll_views: self.cur.view.piano_roll_views.clone(),
            multi_clip_view: self.cur.view.multi_clip_view,
            audio_editor_views: self.cur.view.audio_editor_views.clone(),
            automation_editor_views: self.cur.view.automation_editor_views.clone(),
            selected_track_ids: selected,
            inspector_open: look.inspector_open,
            inspector_w: look.inspector_w,
            master_panel_open: look.master_panel_open,
            master_panel_w: look.master_panel_w,
            master_panel_sections: look.master_panel_sections,
        }
        .restore(self);
        self.sync_meter_control();
    }

    /// 時刻 `beat` のアレンジの左端を置く。時刻だけで決まるので、どこから始めても同じ絵になる ([`Shot::left_at`])。
    pub(crate) fn place_shot(&mut self, shot: &Shot, beat: f64) {
        self.cur.view.arrange_scroll_beat = shot.left_at(beat, self.arrange_visible_beats()).max(0.0);
        // クリップのエディタの対象と見方はまだショットに入らない (P10)。それまでは今の追従 (直前の左端に依る) をショットの
        // 方式で動かす。
        self.follow_clip_editor_if_shown(shot.look.follow);
    }

    pub(crate) fn layout_probe(&self) -> LayoutProbe {
        LayoutProbe {
            lanes: self.cur.peph.last_arrange_lanes_size,
            rows: self.cur.peph.last_arrange_rows.clone(),
            zoom_x: self.cur.view.arrange_zoom_x,
            scroll_beat: self.cur.view.arrange_scroll_beat,
            track_top: self.cur.view.arrange_track_top,
            inspector_body_h: self.cur.peph.inspector_body_h,
        }
    }

    /// ショットを当てる前に、元の見方を退避する (既にあれば採り直さない)。
    pub(crate) fn hold_view_base(&mut self) {
        if self.cur.view_base.is_none() {
            self.cur.view_base = Some(ViewBase::capture(self));
        }
    }

    /// 退避した見方へ戻す (無ければ何もしない)。
    pub(crate) fn release_view_base(&mut self) {
        if let Some(base) = self.cur.view_base.take() {
            base.restore(self);
            self.sync_meter_control();
        }
    }

    /// 保存に使う見方: ショットを当てている間は退避した元の値、そうでなければ画面の値。
    #[must_use]
    pub(crate) fn persistent_view(&self) -> ViewBase {
        self.cur.view_base.clone().unwrap_or_else(|| ViewBase::capture(self))
    }
}

fn shot_row(key: ArrangementRowKey) -> ShotRow {
    match key {
        ArrangementRowKey::Track(id) => ShotRow::Track(id),
        ArrangementRowKey::Lane(k) => ShotRow::Lane(k),
    }
}

fn sorted<T: Ord>(items: std::collections::HashSet<T>) -> Vec<T> {
    let mut v: Vec<T> = items.into_iter().collect();
    v.sort_unstable();
    v
}
