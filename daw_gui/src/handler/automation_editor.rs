//! handler::automation_editor — Automation Editor (エディタの段のクリップのタブで Piano Roll を置き換える
//! オートメーションクリップの編集面) の開閉と表示状態。
//!
//! 点の編集そのものはレーンと同じ AppEvent (`AddAutomationPoint` 等) を通る。ハンドラは
//! `AutomationLane::clip_by_id` でアレンジのクリップとセルの両方を引くので、ここには無い。
//!
//! 対象は安定 id (`AutomationClipKey`) で持ち、クリップが消えたときの貼り替えはしない。
//! 読む側が [`AppData::automation_editor_target`] で実在を確かめる。

use common::model::{AudioEditorViewState, AutomationClipKey, AutomationLaneKey, AutomationPointKey, window_shows};

use crate::app_types::{EditSurface, MIN_AUDIO_EDITOR_VIEW_LEN_BEATS};
use crate::state::AppData;

/// 保存された表示状態をクリップの長さに収めた `(開始拍, 長さ)`。どちらも窓ローカル拍。
/// 表示状態が無ければ全体表示。
#[must_use]
pub fn clamp_view(view: Option<AudioEditorViewState>, clip_len: f64) -> (f64, f64) {
    let total = clip_len.max(MIN_AUDIO_EDITOR_VIEW_LEN_BEATS);
    let Some(v) = view else {
        return (0.0, total);
    };
    let len = v.len_beats.clamp(MIN_AUDIO_EDITOR_VIEW_LEN_BEATS, total);
    (v.start_beat.clamp(0.0, total - len), len)
}

impl AppData {
    /// いま開いている Automation Editor の対象。クリップが消えていれば `None`
    /// (トラック削除 / undo / セル削除のどの経路でも、読む側で閉じたことになる)。
    #[must_use]
    pub fn automation_editor_target(&self) -> Option<AutomationClipKey> {
        let key = self.cur.peph.automation_editor_clip?;
        self.cur.song_doc.song().automation_lane_by_key(key.track, key.lane)?.clip_by_id(key.clip)?;
        Some(key)
    }

    /// Automation Editor を開く。Audio Editor は閉じる (同じタブを取り合うので排他)。
    pub fn open_automation_editor(&mut self, key: AutomationClipKey) {
        let exists = self
            .cur.song_doc.song()
            .automation_lane_by_key(key.track, key.lane)
            .is_some_and(|l| l.clip_by_id(key.clip).is_some());
        if !exists {
            return;
        }
        if self.cur.peph.audio_editor_clip.is_some() {
            self.close_audio_editor();
        }
        self.show_editor_tab(common::model::EditorTab::Clip);
        if self.cur.peph.automation_editor_clip != Some(key) {
            self.cur.peph.automation_editor_clip = Some(key);
            self.drop_undisplayed_automation_points();
        }
    }

    /// Automation Editor を閉じる。表示状態は `automation_editor_views` に残す。
    pub fn close_automation_editor(&mut self) {
        if self.cur.peph.automation_editor_clip.take().is_none() {
            return;
        }
        self.cur.peph.automation_editor_hover_beat = None;
        self.cur.peph.automation_editor_px_per_beat = None;
        self.drop_undisplayed_automation_points();
    }

    /// レーンの行が開いているか (トラックがレーンを畳んでいる / 畳んだグループの中 / 隠したレーンなら `false`)。
    #[must_use]
    pub(crate) fn automation_lane_is_open(&self, lane: AutomationLaneKey) -> bool {
        self.automation_lanes_expanded(lane.track)
            && !self.is_hidden_under_collapsed_group(lane.track)
            && !self.cur.view.look.hidden_automation_lanes.contains(&lane)
    }

    /// この点はいまどこかに描かれているか: クリップの窓の中にあって、アレンジのクリップなら開いているレーンに、セルなら
    /// Automation Editor がタブに見えているとき。実在しない点は `false`。
    #[must_use]
    pub fn automation_point_is_displayed(&self, k: AutomationPointKey) -> bool {
        let song = self.cur.song_doc.song();
        let Some((clip, point)) = song.automation_point(k) else { return false };
        let lane = k.clip.lane_key();
        let in_arrangement = || {
            self.arrangement_shown()
                && self.automation_lane_is_open(lane)
                && !song.is_session_automation_clip(k.clip)
        };
        window_shows(point.time_beat - clip.content_offset_beats, clip.length_beats)
            && (in_arrangement() || self.automation_editor_owns_point(k))
    }

    /// 選択中の点のうち、いま見えているもの。Delete / コピー / 格子に揃える は必ずここから読む — 見えない点 (窓の外 /
    /// タブを隠したセル / 閉じたレーン / 消えたクリップ) を黙って消さないように。
    #[must_use]
    pub fn live_automation_points(&self) -> Vec<AutomationPointKey> {
        let selected = self.cur.selection.selected_automation_points.iter().copied();
        selected.filter(|k| self.automation_point_is_displayed(*k)).collect()
    }

    /// 点を選ぶ (いまの選択を置き換える)。
    pub(crate) fn select_automation_points(&mut self, next: Vec<AutomationPointKey>) {
        if !next.is_empty() {
            self.cur.selection.last_edit_select = Some(EditSurface::AutomationPoints);
        }
        self.cur.selection.selected_automation_points = next;
    }

    /// どこにも描かれなくなった点を、選択と数値入力の対象から外す。
    pub(crate) fn drop_undisplayed_automation_points(&mut self) {
        self.cur.selection.selected_automation_points = self.live_automation_points();
        if self.cur.selection.selected_automation_points.is_empty()
            && self.cur.selection.last_edit_select == Some(EditSurface::AutomationPoints)
        {
            self.cur.selection.last_edit_select = None;
        }
        let editing = self.cur.peph.editing_automation_point;
        self.cur.peph.editing_automation_point = editing.filter(|k| self.automation_point_is_displayed(*k));
    }

    /// エディタの段のクリップのタブを素のピアノロールにする (編集面を閉じてタブを選ぶ)。
    pub fn show_piano_roll(&mut self) {
        if self.cur.peph.audio_editor_clip.is_some() {
            self.close_audio_editor();
        }
        self.close_automation_editor();
        self.show_editor_tab(common::model::EditorTab::Clip);
    }

    /// 開いているクリップの `(開始拍, 長さ, クリップ長)`。
    #[must_use]
    pub fn automation_editor_view(&self, key: AutomationClipKey) -> Option<(f64, f64, f64)> {
        let clip_len = self
            .cur.song_doc.song()
            .automation_lane_by_key(key.track, key.lane)?
            .clip_by_id(key.clip)?
            .length_beats;
        let (start, len) = clamp_view(self.cur.view.look.automation_editor_views.get(&key).copied(), clip_len);
        Some((start, len, clip_len))
    }

    pub fn set_automation_editor_view(&mut self, key: AutomationClipKey, start_beat: f64, len_beats: f64) {
        self.cur.view.look.automation_editor_views.insert(key, AudioEditorViewState { start_beat, len_beats });
    }

    /// 全体表示へ戻す (`daw.fit_view`)。
    pub fn fit_automation_editor(&mut self) {
        if let Some(key) = self.automation_editor_target() {
            self.cur.view.look.automation_editor_views.remove(&key);
        }
    }

    /// 開いているクリップの点を全部選ぶ (`Ctrl+A`)。窓の外の点は見えないので選ばない
    /// (選ぶと、ドラッグで窓の端へ潰れ、Delete で黙って消える)。
    pub fn select_all_automation_editor_points(&mut self) {
        let Some(key) = self.automation_editor_target() else {
            return;
        };
        self.select_automation_points(self.visible_automation_points(key));
    }

    /// 開いているクリップの再生位置 (窓ローカル拍にする前の、クリップの座標系の拍)。
    /// アレンジのクリップは song の拍。セルはセル内の位相で、鳴っていなければ `None`
    /// ([`Self::editor_playhead_beat`] のレーン行版)。
    #[must_use]
    pub fn automation_editor_playhead_beat(&self, key: AutomationClipKey) -> Option<f64> {
        let lane = self.cur.song_doc.song().automation_lane_by_key(key.track, key.lane)?;
        let Some(cell) = lane.session_clips.iter().find(|c| c.clip.id == key.clip) else {
            return self.cur.transport.playhead_beat;
        };
        let snap = self.launcher_running_row(key.track, key.lane)?;
        if snap.state != common::audio_bridge::LAUNCHER_STATE_PLAYING || snap.playing_clip_id != key.clip {
            return None;
        }
        let playhead = self.cur.transport.playhead_beat?;
        let phase = crate::launcher_time::cell_phase(
            snap.launch_beat,
            playhead,
            cell.clip.length_beats,
            cell.launch.looping,
        )?;
        Some(cell.clip.start_beat + phase)
    }

    /// 開いているクリップがセルか (ruler の seek / `f` の振り分けに使う)。
    #[must_use]
    pub fn automation_editor_is_cell(&self, key: AutomationClipKey) -> bool {
        self.cur
            .song_doc
            .song()
            .is_session_automation_clip(key)
    }

    /// この点の数値入力欄を Automation Editor が出すか (エディタの段に見えているときだけ)。
    /// そうでなければレーン側 (`arrangement_view`) が出す。
    #[must_use]
    pub fn automation_editor_owns_point(&self, k: AutomationPointKey) -> bool {
        self.cur.view.look.panels.clip_editor_shown() && self.automation_editor_target() == Some(k.clip)
    }

    /// ポインタ下のクリップと拍 (窓ローカル)。Automation Editor の本体の上にいるときだけ `Some`。
    #[must_use]
    pub fn automation_editor_hover(&self) -> Option<(AutomationClipKey, f64)> {
        if !self.cur.view.look.panels.clip_editor_shown() {
            return None;
        }
        Some((self.automation_editor_target()?, self.cur.peph.automation_editor_hover_beat?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 表示状態が無ければ全体表示() {
        assert_eq!(clamp_view(None, 8.0), (0.0, 8.0));
    }

    /// クリップが縮んでも、表示がクリップの外へ飛び出さない。
    #[test]
    fn 表示はクリップの長さに収まる() {
        let v = |start_beat, len_beats| Some(AudioEditorViewState { start_beat, len_beats });
        assert_eq!(clamp_view(v(2.0, 4.0), 8.0), (2.0, 4.0));
        assert_eq!(clamp_view(v(6.0, 4.0), 8.0), (4.0, 4.0), "右端で止まる");
        assert_eq!(clamp_view(v(-3.0, 4.0), 8.0), (0.0, 4.0), "左端で止まる");
        assert_eq!(clamp_view(v(1.0, 32.0), 8.0), (0.0, 8.0), "クリップより長くは見せない");
    }
}
