//! handler::launcher_clipboard — r.md #87 ランチャーのセルの copy / cut / paste。
//!
//! アレンジのクリップと **同じ作法**に揃える (`feedback_selection_action_last_wins`):
//! - copy は選択集合を正規化して OS クリップボードへ JSON で載せる
//! - 位置は **選択群の左上を (0, 0) とした相対 (行, 列)**
//!   (アレンジが「最上段トラック / 最早拍」を 0 にするのと同型)
//! - paste 先は **ポインタが乗っているセル**。乗っていなければ貼らない
//!   (再生ヘッドや先頭列への fallback はしない — アレンジの paste と同じ規約)
//! - 同一プロジェクトなら content を共有 (リンク) / 別プロジェクトなら
//!   inline payload から独立採番。オートメーションのセルは
//!   `paste_automation_clips_at` と同じく **常に独立** (値が target 依存なので)

use common::model::{AutomationClip, Clip, ParamRange};

use crate::clipboard::{
    AutomationClipCopy, ClipCopy, ClipboardPayload, LauncherCellCopy,
    LauncherCellPayload,
};
use common::model::{AutomationClipKey, ClipKey};

use super::automation_clips::LaneScales;
use crate::event_launcher::{LauncherCellKey, LauncherRow};
use crate::state::{AppData, LauncherFocus};
use super::launcher_carry::CarryInto;

impl AppData {
    /// 選択中のセルを clipboard envelope (JSON) にする。
    /// 戻り値 = `(json, 件数)`。セルを 1 つも選んでいなければ `None`。
    #[must_use]
    pub fn copy_launcher_cells_clip(&self) -> Option<(String, usize)> {
        let cells = self.selected_launcher_cells();
        let out = self.launcher_cells_copy(&cells)?;
        let count = out.len();
        let json = self.envelope_with_media(ClipboardPayload::LauncherCells(out)).to_json()?;
        Some((json, count))
    }

    /// セル群を clipboard の写しにする (copy と、§5.6 のタブをまたぐドラッグが共用)。
    /// 相対座標の原点 = 群の左上。空なら `None`。
    pub(crate) fn launcher_cells_copy(&self, cells: &[LauncherCellKey]) -> Option<Vec<LauncherCellCopy>> {
        if cells.is_empty() {
            return None;
        }
        // **行の座標は曲の構造 (`all_launcher_rows`) で数える。** 表示順
        // (`launcher_rows`) は折りたたみで変わるので、コピーと貼り付けで
        // 畳み方が違うと別の行に貼られ、畳まれた行のセルは黙って落ちる。
        let rows = self.all_launcher_rows();
        // 相対座標の原点 = 選択群の左上。
        let mut placed: Vec<(usize, usize, LauncherCellKey)> = Vec::new();
        for cell in cells {
            let Some(row_i) = rows.iter().position(|r| *r == cell.row()) else {
                continue;
            };
            let Some(col) = self
                .scene_of_cell(*cell)
                .and_then(|s| self.cur.song_doc.song().scene_index(s))
            else {
                continue;
            };
            placed.push((row_i, col, *cell));
        }
        let min_row = placed.iter().map(|(r, _, _)| *r).min()?;
        let min_col = placed.iter().map(|(_, c, _)| *c).min()?;

        let mut out: Vec<LauncherCellCopy> = Vec::with_capacity(placed.len());
        for (row_i, col, cell) in placed {
            let Some(payload) = self.cell_clipboard_payload(cell) else {
                continue;
            };
            out.push(LauncherCellCopy {
                row_offset: (row_i - min_row) as i64,
                scene_offset: (col - min_col) as i64,
                cell: payload,
                launch: self.launch_settings_of(cell).unwrap_or_default(),
            });
        }
        if out.is_empty() {
            return None;
        }
        Some(out)
    }

    /// セル 1 つの中身を clipboard 表現にする。
    /// 行の種別ごとの組み立ては自由関数へ出してある (不変条件 9 のインデント 6 段)。
    fn cell_clipboard_payload(&self, cell: LauncherCellKey) -> Option<LauncherCellPayload> {
        let song = self.cur.song_doc.song();
        match cell {
            LauncherCellKey::Track(k) => track_cell_payload(song, k),
            LauncherCellKey::Lane(k) => lane_cell_payload(song, k, self.lane_scale(k.lane_key())?),
        }
    }

    /// clipboard のセル群を `dest` を左上として貼る。戻り値 = 実際に置けた件数。
    ///
    /// 貼り先の行が足りない (下端を越える) セルは黙って落とす。列は
    /// `Song::ensure_scene_at` で必要なだけ実体化する (プレースホルダ列に
    /// 貼れる = ユーザーが列を先に作らなくてよい)。
    pub fn paste_launcher_cells(
        &mut self,
        cells: Vec<LauncherCellCopy>,
        src_pid: u64,
        dest: LauncherFocus,
        media: &common::model::MediaManifest,
    ) -> usize {
        if cells.is_empty() {
            return 0;
        }
        // コピー側と同じ基準 (曲の構造) で数える。
        let rows = self.all_launcher_rows();
        let Some(base_row) = rows.iter().position(|r| *r == dest.row) else {
            return 0;
        };
        let same_project = src_pid == self.cur.song_doc.song().project_id;
        // 取り込みは **貼り先のフォルダ基準** で (`media_for_import` の doc)。
        let imported = self.media_for_import(media);
        let media = &imported;
        let mut made: Vec<LauncherCellKey> = Vec::new();
        let scales = self.lane_scales(rows.iter().copied().filter_map(LauncherRow::lane_key));
        // 置けない分は、シーンを実体化する前に外す (後で外すと、貼れていないのにシーンだけ増え、undo もできない —
        // `edit_song_checked` は snapshot を捨てるだけで巻き戻さない)。
        let placed: Vec<(LauncherRow, &LauncherCellCopy)> = cells
            .iter()
            .filter_map(|cc| Some((*rows.get(base_row + cc.row_offset as usize)?, cc)))
            .filter(|(row, cc)| self.can_put_copy(cc.is_lane(), *row, CarryInto::Cells))
            .filter(|(row, cc)| !self.cell_is_recording(*row, dest.scene_index + cc.scene_offset as usize))
            .collect();
        self.edit_song_checked(|song| {
            // 別プロジェクトからなら媒体を先に取り込む (content の source_id を張り替える)。
            let media_remap = if same_project {
                common::model::MediaRemap::default()
            } else {
                song.import_media(media)
            };
            let mut remap: std::collections::HashMap<
                common::model::ContentId,
                common::model::ContentId,
            > = std::collections::HashMap::new();
            for &(row, cc) in &placed {
                let scene_id = song.ensure_scene_at(dest.scene_index + cc.scene_offset as usize);
                let ctx = PasteCtx {
                    same_project,
                    remap: &mut remap,
                    media_remap: &media_remap,
                    scales: &scales,
                };
                if let Some(key) = paste_one(song, row, scene_id, cc, ctx) {
                    made.push(key);
                }
            }
            !made.is_empty()
        });
        let n = made.len();
        self.set_launcher_cell_selection(&made);
        if n > 0 {
            self.focus_hovered_launcher_pane();
        }
        if !same_project {
            self.decode_imported_media(media);
        }
        n
    }
}

/// [`paste_one`] が貼り付け全体で共有する入力。
struct PasteCtx<'a> {
    same_project: bool,
    remap: &'a mut std::collections::HashMap<common::model::ContentId, common::model::ContentId>,
    media_remap: &'a common::model::MediaRemap,
    scales: &'a LaneScales,
}

/// 貼るセルのローンチ設定。`Jump` の飛び先は、同じ曲に残っているシーンのときだけ引き継ぐ (シーンの id は曲ごとの番号なので、
/// 別の曲では無関係なシーンを指す)。
fn pasted_launch(song: &common::model::Song, launch: &common::model::LaunchSettings, same_project: bool) -> common::model::LaunchSettings {
    use common::model::FollowActionKind;
    let mut launch = launch.clone();
    for kind in [&mut launch.follow.a, &mut launch.follow.b] {
        if let FollowActionKind::Jump { scene_id } = *kind
            && !(same_project && song.scene_index(scene_id).is_some())
        {
            *kind = FollowActionKind::NoAction;
        }
    }
    launch
}

/// セル 1 つを貼る。行の種別と payload の種別が食い違うときは置かない
/// (MIDI セルをオートメーションレーン行へ貼っても意味が無い)。
fn paste_one(
    song: &mut common::model::Song,
    row: LauncherRow,
    scene_id: u32,
    cc: &LauncherCellCopy,
    ctx: PasteCtx<'_>,
) -> Option<LauncherCellKey> {
    let PasteCtx { same_project, remap, media_remap, scales } = ctx;
    match (&cc.cell, row) {
        (LauncherCellPayload::Track(c), LauncherRow::Track(track_id)) => {
            // 同一プロジェクトで content が現存すればリンク共有、それ以外は
            // inline payload から独立採番 (`paste_clips_at` と同じ規則)。
            let content_id = match remap.get(&c.content_id) {
                Some(&id) => id,
                None => {
                    let id = if same_project && song.clip_contents.contains_key(&c.content_id) {
                        c.content_id
                    } else {
                        let name = c.name.clone().unwrap_or_default();
                        song.import_content(&c.content, name, media_remap, |song, id| song.kept_track(same_project, id))
                    };
                    remap.insert(c.content_id, id);
                    id
                }
            };
            let clip = c.to_clip(song, 0.0, content_id, same_project, media_remap);
            let launch = pasted_launch(song, &cc.launch, same_project);
            let track = song.track_by_id_mut(track_id)?;
            let id = track.alloc_clip_id();
            track.put_session_clip(common::model::SessionClip {
                scene_id,
                clip: Clip { id, ..clip },
                launch,
            });
            Some(LauncherCellKey::Track(common::model::ClipKey { track_id, clip_id: id }))
        }
        (LauncherCellPayload::Lane(a), LauncherRow::Lane(lk)) => {
            // 値は対象に依るので **常に独立採番** (`paste_automation_clips_at` と同じ方針)。
            let content_id = a.add_content(song, *scales.get(&lk)?);
            let launch = pasted_launch(song, &cc.launch, same_project);
            let lane = song.automation_lane_by_key_mut(lk.track, lk.lane)?;
            let id = lane.alloc_clip_id();
            lane.put_session_clip(common::model::SessionAutomationClip {
                scene_id,
                clip: AutomationClip { id, ..a.to_clip(0.0, content_id) },
                launch,
            });
            Some(LauncherCellKey::Lane(common::model::AutomationClipKey {
                track: lk.track,
                lane: lk.lane,
                clip: id,
            }))
        }
        _ => None,
    }
}

/// トラック行のセル → clipboard 表現。位置は [`LauncherCellCopy`] 側の (行, 列) が
/// 持つので、クリップ側の座標 (`track_offset` / `start_beat`) は使わない
/// (セルの `start_beat` は常に 0)。
fn track_cell_payload(song: &common::model::Song, k: ClipKey) -> Option<LauncherCellPayload> {
    let c = song.track_by_id(k.track_id)?.session_clip_by_id(k.clip_id)?;
    // 写しから content を作る貼り付けは、audio の take を元の編集から始める (`AudioEvent::take_origins`)。
    let content = song.clip_contents.get(&c.clip.content_id)?.copied_from(song.project_id, c.clip.content_id);
    let name = song.clip_content_names.get(&c.clip.content_id).cloned();
    let mut clip = c.clip.clone();
    song.raw_head_carrier().carry(k, &mut clip);
    Some(LauncherCellPayload::Track(Box::new(ClipCopy::of(&clip, content, name, 0, 0.0))))
}

/// オートメーションレーン行のセル → clipboard 表現 (`copy_automation_clips_clip` と同じ規則)。
fn lane_cell_payload(song: &common::model::Song, k: AutomationClipKey, scale: ParamRange) -> Option<LauncherCellPayload> {
    let lane = song.automation_lane_by_key(k.track, k.lane)?;
    let c = lane.session_clips.iter().find(|c| c.clip.id == k.clip)?;
    Some(LauncherCellPayload::Lane(AutomationClipCopy::of(song, &c.clip, scale, 0.0)))
}
