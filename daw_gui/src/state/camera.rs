//! ショットを当てている間に退避しておく元の見方 (`docs/plan_daw_screen_mv.md` §5.3)。

use std::collections::{HashMap, HashSet};

use common::model::{AutomationLaneKey, FollowMode, PanelLayout, RackPanelKey};

use super::AppData;
use super::inspector_view::InspectorFolds;

/// ショット ([`common::model::ShotLook`]) が書き換える項目の、手元の画面での値そのもの (px)。
///
/// `ProjectState::view_base` に居る間は、保存 (`snapshot_view_state` / `persist_app_config`) が画面の値ではなくこちらを
/// 書く — ショットの画面を「閉じたときの見た目」として保存しないため。
#[derive(Debug, Clone, PartialEq)]
pub struct ViewBase {
    pub arrange_zoom_x: f32,
    pub arrange_scroll_beat: f64,
    pub arrange_follow: FollowMode,
    pub arrange_track_top: f32,
    pub arrange_track_row_h: f32,
    pub arrange_header_w: f32,
    pub track_row_overrides: HashMap<u32, u16>,
    pub automation_lane_row_overrides: HashMap<AutomationLaneKey, u16>,
    pub expanded_automation_tracks: HashSet<u32>,
    pub master_row_automation_expanded: bool,
    pub hidden_automation_lanes: HashSet<AutomationLaneKey>,
    pub collapsed_groups: HashSet<u32>,
    pub collapsed_parallel_nodes: HashSet<u64>,
    pub open_rack_panels: std::collections::BTreeSet<RackPanelKey>,
    pub inspector_folds: InspectorFolds,
    pub panels: PanelLayout,
    // クリップのエディタの位置 (書き出し中の追従が動かす)。
    pub piano_roll_views: std::collections::HashMap<common::model::ClipKey, common::model::PianoRollViewState>,
    pub multi_clip_view: common::model::PianoRollViewState,
    pub audio_editor_views: std::collections::HashMap<common::model::ClipKey, common::model::AudioEditorViewState>,
    pub automation_editor_views: std::collections::HashMap<common::model::AutomationClipKey, common::model::AudioEditorViewState>,
    pub selected_track_ids: Vec<u32>,
    pub inspector_open: bool,
    pub inspector_w: f32,
    pub master_panel_open: bool,
    pub master_panel_w: f32,
    pub master_panel_sections: [f32; 4],
}

impl ViewBase {
    #[must_use]
    pub fn capture(app: &AppData) -> Self {
        let (v, p) = (&app.cur.view, &app.ui_prefs);
        Self {
            arrange_zoom_x: v.arrange_zoom_x,
            arrange_scroll_beat: v.arrange_scroll_beat,
            arrange_follow: v.arrange_follow,
            arrange_track_top: v.arrange_track_top,
            arrange_track_row_h: v.arrange_track_row_h,
            arrange_header_w: v.arrange_header_w,
            track_row_overrides: v.track_row_overrides.clone(),
            automation_lane_row_overrides: v.automation_lane_row_overrides.clone(),
            expanded_automation_tracks: v.expanded_automation_tracks.clone(),
            master_row_automation_expanded: v.master_row_automation_expanded,
            hidden_automation_lanes: v.hidden_automation_lanes.clone(),
            collapsed_groups: v.collapsed_groups.clone(),
            collapsed_parallel_nodes: v.collapsed_parallel_nodes.clone(),
            open_rack_panels: v.open_rack_panels.clone(),
            inspector_folds: v.inspector_folds.clone(),
            panels: v.panels,
            piano_roll_views: v.piano_roll_views.clone(),
            multi_clip_view: v.multi_clip_view,
            audio_editor_views: v.audio_editor_views.clone(),
            automation_editor_views: v.automation_editor_views.clone(),
            selected_track_ids: app.cur.selection.selected_track_ids.clone(),
            inspector_open: p.inspector_open,
            inspector_w: p.inspector_w,
            master_panel_open: p.master_panel_open,
            master_panel_w: p.master_panel_w,
            master_panel_sections: p.master_panel_sections,
        }
    }

    /// 設定ファイルに書くパネルの見え方 (`UiPrefs` 由来の項目) を、退避した値にする。
    pub fn write_panels(&self, cfg: &mut crate::app_config::AppConfig) {
        cfg.inspector_open = self.inspector_open;
        cfg.inspector_w = self.inspector_w;
        cfg.master_panel_open = self.master_panel_open;
        cfg.master_panel_w = self.master_panel_w;
        cfg.master_panel_sections = self.master_panel_sections;
    }

    /// 画面へ書き戻す。[`Self::capture`] と対 (分解しているので、片方に足し忘れるとコンパイルで分かる)。
    pub fn restore(self, app: &mut AppData) {
        let Self {
            arrange_zoom_x,
            arrange_scroll_beat,
            arrange_follow,
            arrange_track_top,
            arrange_track_row_h,
            arrange_header_w,
            track_row_overrides,
            automation_lane_row_overrides,
            expanded_automation_tracks,
            master_row_automation_expanded,
            hidden_automation_lanes,
            collapsed_groups,
            collapsed_parallel_nodes,
            open_rack_panels,
            inspector_folds,
            panels,
            piano_roll_views,
            multi_clip_view,
            audio_editor_views,
            automation_editor_views,
            selected_track_ids,
            inspector_open,
            inspector_w,
            master_panel_open,
            master_panel_w,
            master_panel_sections,
        } = self;
        let v = &mut app.cur.view;
        v.arrange_zoom_x = arrange_zoom_x;
        v.arrange_scroll_beat = arrange_scroll_beat;
        v.arrange_follow = arrange_follow;
        v.arrange_track_top = arrange_track_top;
        v.arrange_track_row_h = arrange_track_row_h;
        v.arrange_header_w = arrange_header_w;
        v.track_row_overrides = track_row_overrides;
        v.automation_lane_row_overrides = automation_lane_row_overrides;
        v.expanded_automation_tracks = expanded_automation_tracks;
        v.master_row_automation_expanded = master_row_automation_expanded;
        v.hidden_automation_lanes = hidden_automation_lanes;
        v.collapsed_groups = collapsed_groups;
        v.collapsed_parallel_nodes = collapsed_parallel_nodes;
        v.open_rack_panels = open_rack_panels;
        v.inspector_folds = inspector_folds;
        v.panels = panels;
        v.piano_roll_views = piano_roll_views;
        v.multi_clip_view = multi_clip_view;
        v.audio_editor_views = audio_editor_views;
        v.automation_editor_views = automation_editor_views;
        app.cur.selection.selected_track_ids = selected_track_ids;
        let p = &mut app.ui_prefs;
        p.inspector_open = inspector_open;
        p.inspector_w = inspector_w;
        p.master_panel_open = master_panel_open;
        p.master_panel_w = master_panel_w;
        p.master_panel_sections = master_panel_sections;
    }
}
