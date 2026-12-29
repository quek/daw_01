//! 右カラムの段 (上から アレンジ / Mixer / エディタ) の開閉。状態は `ProjectView::panels`
//! (`common::model::PanelLayout`)、描き方は `view::right_column`。
//!
//! Mixer とエディタは独立に開閉する (Bitwig / Live と同じく、クリップを開いても Mixer は残る)。どれも見方の
//! 都合なので Undo / dirty 対象外。

use common::model::EditorTab;

use crate::app::AppData;
use crate::event_launcher::LauncherPane;

impl AppData {
    /// エディタの段を開いて `tab` を見せる (閉じていれば開く。Mixer はそのまま)。
    pub(crate) fn show_editor_tab(&mut self, tab: EditorTab) {
        let p = &mut self.cur.view.look.panels;
        p.editor_open = true;
        p.editor_tab = tab;
    }

    /// `B`: Mixer の段を開閉する。
    pub(crate) fn toggle_mixer_panel(&mut self) {
        self.cur.view.look.panels.mixer_open = !self.cur.view.look.panels.mixer_open;
        self.unfold_arrangement_if_alone();
    }

    /// Mixer の格子を開閉する。Mixer の段が閉じていて格子が見えていなければ、段ごと開く (`toggle_editor_tab` と同じ
    /// 「見えていれば閉じる」)。
    pub(crate) fn toggle_mixer_grid(&mut self) {
        let shown = self.launcher_pane_shown(LauncherPane::Mixer);
        self.cur.view.look.mixer_launcher_open = !shown;
        self.cur.view.look.panels.mixer_open = true;
    }

    /// `Alt+B`: エディタの段を開閉する (開くと前に見ていたタブ)。
    pub(crate) fn toggle_editor_panel(&mut self) {
        self.cur.view.look.panels.editor_open = !self.cur.view.look.panels.editor_open;
        self.unfold_arrangement_if_alone();
    }

    /// View メニューの Sampler / MIDI Capture: そのタブを見せていれば閉じ、それ以外 (閉じている / 別のタブ) なら
    /// そのタブで開く (`B` と同じ「見えていれば閉じる」)。
    pub(crate) fn toggle_editor_tab(&mut self, tab: EditorTab) {
        if self.cur.view.look.panels.editor_shows(tab) {
            self.cur.view.look.panels.editor_open = false;
            self.unfold_arrangement_if_alone();
        } else {
            self.show_editor_tab(tab);
        }
    }

    /// 下の段が全部閉じたら「畳む」をやめる (アレンジが右カラムの全高で見えているのに畳む指定だけが残ると、次に
    /// クリップを開いた瞬間にポインタの下からアレンジが消える)。
    fn unfold_arrangement_if_alone(&mut self) {
        let p = &mut self.cur.view.look.panels;
        if !(p.mixer_open || p.editor_open) {
            p.arrangement_collapsed = false;
        }
    }

    /// `Ctrl+Alt+B`: アレンジを畳む / 戻す。下の段が 1 つも開いていなければ畳めない (右カラムが空になる)。アレンジの中を
    /// ドラッグしている間も畳まない (描かなくなった widget はドラッグを続けられない)。
    pub(crate) fn toggle_arrangement_collapsed(&mut self) {
        let dragging = self.cur.peph.arrange_drag_active;
        let p = &mut self.cur.view.look.panels;
        if p.arrangement_hidden() {
            p.arrangement_collapsed = false;
        } else if !(p.mixer_open || p.editor_open) {
            self.ui_ephemeral.status_message = "アレンジを畳むには Mixer かエディタを開いてください".into();
        } else if !dragging {
            p.arrangement_collapsed = true;
        }
    }

    /// アレンジの widget が毎フレーム書き直す「ポインタ直下の状態」と「帯の rect」が、全部空か。
    #[must_use]
    pub(crate) fn arrangement_pointer_state_is_clear(&self) -> bool {
        let peph = &self.cur.peph;
        let empty = |r: daw_ui_renderer::Rect| r.w <= 0.0 || r.h <= 0.0;
        peph.arrangement_hover_beat.is_none()
            && peph.arrangement_hover_beat_raw.is_none()
            && peph.arrangement_hover_clip.is_none()
            && peph.arrange_hovered_track.is_none()
            && peph.arrange_hovered_header_track.is_none()
            && !peph.arrange_drag_active
            && !peph.arrange_xfer_drag_active
            && empty(peph.arrange_arranger_rect)
            && empty(peph.launcher_pane_rect)
            && empty(peph.launcher_grid_rect)
            && empty(peph.chord_band.lane.rect)
            && peph.arrange_hover_content.is_none()
            && peph.arrange_hovered_automation_lane.is_none()
            && self.cur.launcher.pointer_is_clear(LauncherPane::Band)
    }

    /// アレンジを描かない (畳んでいる) 間、アレンジの widget が毎フレーム書き直していた状態を空にする。描かなければ
    /// 古い値が残り、S / Q の宛先、クリップ / セル / コードの貼り付け先、「ポインタがランチャー帯 / Arranger の上か」
    /// (R / X) が、もう見えない場所を指す。コードの帯の位置を空にすると、開いていたコードのポップアップも閉じる
    /// (`view::chord_popup` が帯の無いときに閉じる)。
    pub(crate) fn clear_arrangement_pointer_state(&mut self) {
        let peph = &mut self.cur.peph;
        peph.arrangement_hover_beat = None;
        peph.arrangement_hover_beat_raw = None;
        peph.arrangement_hover_clip = None;
        peph.arrange_hovered_track = None;
        peph.arrange_hovered_header_track = None;
        peph.arrange_drag_active = false;
        peph.arrange_xfer_drag_active = false;
        let none = daw_ui_renderer::Rect { x: 0.0, y: 0.0, w: 0.0, h: 0.0 };
        peph.arrange_arranger_rect = none;
        peph.launcher_pane_rect = none;
        peph.launcher_grid_rect = none;
        peph.chord_band.lane = crate::state::chord_band::ChordLaneGeom::default();
        peph.arrange_hover_content = None;
        peph.arrange_hovered_automation_lane = None;
        self.cur.launcher.clear_pointer(LauncherPane::Band);
    }

    /// Mixer が毎フレーム書き直す「ポインタ直下の状態」が、全部空か。
    #[must_use]
    pub(crate) fn mixer_pointer_state_is_clear(&self) -> bool {
        let peph = &self.cur.peph;
        peph.mixer_hovered_track.is_none()
            && peph.mixer_hovered_column.is_none()
            && peph.mixer_hovered_native.is_none()
            && self.cur.launcher.pointer_is_clear(LauncherPane::Mixer)
    }

    /// Mixer を描かない (閉じている) 間、Mixer のポインタ直下の状態を空にする ([`Self::clear_arrangement_pointer_state`] と
    /// 同じ理由)。
    pub(crate) fn clear_mixer_pointer_state(&mut self) {
        let peph = &mut self.cur.peph;
        peph.mixer_hovered_track = None;
        peph.mixer_hovered_column = None;
        peph.mixer_hovered_native = None;
        self.cur.launcher.clear_pointer(LauncherPane::Mixer);
    }

    /// アレンジにしか出ないもの (範囲 / アレンジのクリップと点 / セクション / コード) が見えているか。
    #[must_use]
    pub(crate) fn arrangement_shown(&self) -> bool {
        !self.cur.view.look.panels.arrangement_hidden()
    }

    /// ランチャーのセル / シーンが見えているか (アレンジのランチャー帯か、Mixer の格子)。
    #[must_use]
    pub(crate) fn launcher_cells_shown(&self) -> bool {
        self.launcher_pane_shown(LauncherPane::Band) || self.launcher_pane_shown(LauncherPane::Mixer)
    }

    /// 面 `pane` にセルが見えているか。帯はアレンジの段が出ていて「アレンジのみ」でないとき (アレンジのみの帯は
    /// つかみ代と返す列だけで、セルの格子を描かない)、Mixer の格子は Mixer の段が出ていて格子を開いているとき。
    #[must_use]
    pub(crate) fn launcher_pane_shown(&self, pane: LauncherPane) -> bool {
        match pane {
            LauncherPane::Band => {
                self.arrangement_shown() && self.cur.view.look.launcher_layout != common::model::LauncherLayout::ArrangerOnly
            }
            LauncherPane::Mixer => self.cur.view.look.panels.mixer_open && self.cur.view.look.mixer_launcher_open,
        }
    }

    /// トラックが見えているか (アレンジのヘッダか、Mixer の strip)。
    #[must_use]
    pub(crate) fn tracks_shown(&self) -> bool {
        self.arrangement_shown() || self.cur.view.look.panels.mixer_open
    }
}
