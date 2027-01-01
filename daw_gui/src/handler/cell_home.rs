//! handler::cell_home — ランチャーのセルに置いたホーム ([`TransportState::cell_home`]): セルのルーラーで指した、次の Space が
//! そのセルを鳴らし始める拍。
use common::model::{RowPlayback, Song};

use crate::event_launcher::LauncherCellKey;
use crate::handler::transport::PlayOutcome;
use crate::state::*;

/// セルのループの範囲 (中身の拍)。セルが無ければ `None`。
fn cell_window(song: &Song, cell: LauncherCellKey) -> Option<(f64, f64)> {
    match cell {
        LauncherCellKey::Track(k) => {
            Some(song.track_by_id(k.track_id)?.session_clip_by_id(k.clip_id)?.clip.content_window())
        }
        LauncherCellKey::Lane(k) => {
            let lane = song.automation_lane_by_key(k.track, k.lane)?;
            Some(lane.session_clips.iter().find(|c| c.clip.id == k.clip)?.clip.content_window())
        }
    }
}

impl AppData {
    /// Space / 再生ボタン: 曲を曲のホームから始め、セルに置いたホームがあれば、そのセルも一緒にそこから鳴らす。
    pub(crate) fn play_from_marks(&mut self) {
        self.start_from_marks(PlayRequest { cell_home: true, ..PlayRequest::plain(PlayFrom::Home) });
    }

    /// 再生を始める。`request` がセルのホームも鳴らすものなら、`Play` と **同じ buffer で**、その後に撃つ (先に届くと、再生開始の
    /// 撃ち直し (reseed) が位相を捨て、セルは頭から鳴る)。
    pub(super) fn start_from_marks(&mut self, request: PlayRequest) {
        let home = self.cur.transport.cell_home.filter(|_| request.cell_home);
        let mark = home.and_then(|(cell, _)| Some((cell, self.cell_home_phase(cell)?)));
        // 書き出し中などで再生を断られるなら、行の主導権も書かない (断りの文は `start_transport` が出す)。
        let Some((cell, phase)) = mark.filter(|_| self.offline_render_refuses_play().is_none()) else {
            self.start_transport(request);
            return;
        };
        self.set_row_playback(cell.row(), RowPlayback::Launcher { clip_id: cell.clip_id() });
        self.send_atomic(|app| {
            if app.start_transport(request) == PlayOutcome::Started {
                app.send_play_from_cell(cell, phase);
            }
        });
    }

    /// セルのルーラーで指した拍 (ループの頭からの拍) にホームを置く。そのセルが鳴っていれば、すぐそこへ飛ぶ。
    pub fn place_cell_home(&mut self, cell: LauncherCellKey, phase_beats: f64) {
        let sounding = self.running_playback(cell.row()) == RowPlayback::Launcher { clip_id: cell.clip_id() };
        if sounding && self.cur.transport.song_advances() {
            self.play_from_cell_beat(cell, phase_beats);
        } else {
            self.set_cell_home(cell, phase_beats);
        }
    }

    pub(super) fn set_cell_home(&mut self, cell: LauncherCellKey, phase_beats: f64) {
        let window = cell_window(self.cur.song_doc.song(), cell);
        self.cur.transport.cell_home = window.map(|(head, _)| (cell, head + phase_beats));
    }

    /// `cell` に置いたホーム (ループの頭からの拍)。置いた後にループを動かして外へ出ていたら頭。セルがもう無いか、行が無効
    /// なら `None`。
    #[must_use]
    pub fn cell_home_phase(&self, cell: LauncherCellKey) -> Option<f64> {
        let (_, beat) = self.cur.transport.cell_home.filter(|(home, _)| *home == cell)?;
        let (head, end) = cell_window(self.cur.song_doc.song(), cell).filter(|_| self.launcher_row_enabled(cell.row()))?;
        Some(if (head..end).contains(&beat) { beat - head } else { 0.0 })
    }
}
