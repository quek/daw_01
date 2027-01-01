//! handler::launcher_scene_drop — 列 (シーン) を丸ごとアレンジへ置く (見出しのドラッグ)。グループのまとめセルなら、その列の
//! 受け持つセルだけを同じ並べ方で置く。
//!
//! アレンジのクリップはループしないので、短いループのセルは **中身を共有したクリップを繰り返して** 列の長さまで置く。
//! 音声・ノート・オートメーションは、その列を撃ったときと同じに鳴る (`tests/launch/launcher_scene_drop_smoke.rs`)。違って
//! 聞こえるものは `docs/plan_rmd_87_clip_launcher.md` §3.3-b。

use common::model::{AutomationLaneKey, ClipKey, ClipWindow, MIN_CLIP_LEN_BEATS, Song};

use super::launcher::{cell_loop_of, cells_in_scene, cells_of_group};
use super::launcher_cells::row_accepts_cells;
use crate::event_launcher::{CellToArrangerDrop, LauncherCellKey, LauncherDropMode, LauncherRow};
use crate::state::AppData;

/// 列のセル 1 つの、アレンジでの並べ方 (置く行はセルの行)。
#[derive(Debug)]
pub(crate) struct SceneCellRun {
    pub cell: LauncherCellKey,
    /// 続けて並べるクリップの `(開始, 長さ)` (拍)。1 つ目はセルそのもの。
    pub spans: Vec<(f64, f64)>,
}

/// 列 `scene_id` (`group` があれば、そのグループのまとめセル) を `start` 拍へ置くときの、セルの並べ方。ドラッグ中の見た目と確定
/// ([`AppData::drop_scene_to_arranger`]) が同じこの 1 本を通る。
pub(crate) fn scene_runs(song: &Song, scene_id: u32, group: Option<u32>, start: f64) -> Vec<SceneCellRun> {
    let cells: Vec<(LauncherCellKey, f64, bool)> = group
        .map_or_else(|| cells_in_scene(song, scene_id), |group| cells_of_group(song, group, scene_id))
        .into_iter()
        .filter(|cell| row_accepts_cells(song, cell.row()))
        .filter_map(|cell| cell_loop_of(song, cell).map(|(len, looping)| (cell, len, looping)))
        .collect();
    // 列の長さ = いちばん長いセル。無効なトラックは撃っても鳴らないので数えない (engine の `SongIndex::scene_longest`)。
    let longest = cells
        .iter()
        .filter(|(cell, ..)| song.track_effectively_enabled(cell.row().track_id()))
        .fold(0.0_f64, |longest, (_, len, _)| longest.max(*len));
    cells
        .into_iter()
        .map(|(cell, len, looping)| SceneCellRun { cell, spans: run_spans(start, len, looping, longest) })
        .collect()
}

/// 長さ `len` のセルを `start` 拍から、列の長さ `longest` ぶん並べる。ループしないセルは 1 回だけ。最後の 1 つは列の
/// 終わりで切り、クリップの下限 ([`MIN_CLIP_LEN_BEATS`]) より短くなるなら置かない。
///
/// 次の開始は **前の開始 + 前の長さ** で出す (読む側がクリップの終わりを出すのと同じ式)。`長さ × 回数` で出すと、割り切れない
/// 長さで 1 ulp の隙間ができ、その瞬間だけ絵が消え、レーンは既定値に落ちる。
fn run_spans(start: f64, len: f64, looping: bool, longest: f64) -> Vec<(f64, f64)> {
    let mut spans = vec![(start, len)];
    if looping && len >= MIN_CLIP_LEN_BEATS {
        let (mut at, mut rest) = (start + len, longest - len);
        while rest >= MIN_CLIP_LEN_BEATS {
            spans.push((at, len.min(rest)));
            at += len;
            rest -= len;
        }
    }
    spans
}

impl AppData {
    /// 列 `scene_id` のセルを全部 (`group` があれば、そのまとめセルが受け持つ分だけ)、それぞれの行のアレンジへ `to_start_beat` から置く。
    ///
    /// `Move` で空になった列も消さない (名前 / 色 / フォローアクション / MIDI の割り当てを持っている)。
    pub fn drop_scene_to_arranger(&mut self, scene_id: u32, group: Option<u32>, to_start_beat: f64, mode: LauncherDropMode) {
        let start = to_start_beat.max(0.0);
        let runs = scene_runs(self.cur.song_doc.song(), scene_id, group, start);
        if runs.is_empty() {
            self.ui_ephemeral.status_message = "シーンが空なので、アレンジに置くものがありません".into();
            return;
        }
        let firsts: Vec<CellToArrangerDrop> = runs
            .iter()
            .map(|run| CellToArrangerDrop { from: run.cell, to_row: run.cell.row(), to_start_beat: start })
            .collect();
        self.drop_cells_to_arranger(&firsts, mode);
        let mut placed: Vec<ClipKey> = Vec::new();
        self.edit_song(|song| {
            for run in &runs {
                match run.cell.row() {
                    LauncherRow::Track(track_id) => placed.extend(repeat_clip(song, track_id, start, &run.spans)),
                    LauncherRow::Lane(key) => repeat_automation_clip(song, key, start, &run.spans),
                }
            }
        });
        // 自動の口パクは歌と立ち絵から作り直させる。列の写しのままだと、先にあった歌の口が閉じ口で上書きされて残る。
        let song = self.cur.song_doc.song();
        for key in placed.iter().filter(|key| song.clip_by_key(**key).is_some_and(|clip| clip.auto_lipsync)) {
            self.cur.pvv.lipsync_fingerprints.remove(&key.track_id);
        }
        if !placed.is_empty() {
            self.set_clip_selection(placed);
        }
    }
}

/// トラック行の `start` に置いたばかりのクリップを `spans` のとおりに並べ、置いたクリップを返す (中身は共有)。
fn repeat_clip(song: &mut Song, track_id: u32, start: f64, spans: &[(f64, f64)]) -> Vec<ClipKey> {
    // クリップは重ならないので、`start` から始まるのは置いたばかりの 1 つだけ。
    let placed = song.track_by_id(track_id).and_then(|t| t.clips.iter().find(|c| c.start_beat == start));
    let Some(mut clip) = placed.cloned() else {
        return Vec::new();
    };
    // セルは隣とのクロスフェードを鳴らさない。アレンジから来たセルに残っている分を、継ぎ目で鳴らさない。
    (clip.xfade_lead_beats, clip.xfade_tail_beats) = (0.0, 0.0);
    let mut keys = Vec::with_capacity(spans.len());
    for &(at, len) in spans {
        clip.start_beat = at;
        let mut one = clip.clone();
        one.trim_to(at, at + len); // 短く切る最後の 1 つには、字幕の末尾の fade を付けない
        keys.extend(song.place_clip(track_id, one).map(|clip_id| ClipKey { track_id, clip_id }));
        clip.id = 0; // 2 つ目からは新しいクリップ
    }
    keys
}

/// [`repeat_clip`] のレーン行版。
fn repeat_automation_clip(song: &mut Song, key: AutomationLaneKey, start: f64, spans: &[(f64, f64)]) {
    let Some(lane) = song.automation_lane_by_key_mut(key.track, key.lane) else {
        return;
    };
    let Some(mut clip) = lane.clips.iter().find(|c| c.start_beat == start).cloned() else {
        return;
    };
    for &(at, len) in spans {
        (clip.start_beat, clip.length_beats) = (at, len);
        lane.place_clip(clip.clone());
        clip.id = 0; // 2 つ目からは新しいクリップ
    }
}
