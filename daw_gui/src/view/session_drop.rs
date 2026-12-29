//! 外から持ち込んだもの (ファイル / Sampler・MIDI Capture の範囲 / 別のタブのセル・クリップ・トラック) を、セッションの面
//! (ランチャー帯と Mixer の格子) へ落とす共通の口。面は「点が指す行・シーン・トラックの境目」([`CellPoint`]) と自分の行の
//! 並びだけを渡し、置けるか・どこへ入るか・どう貼るかはここが決める。
//!
//! ファイルと範囲を発行する所 ([`import_files`] / [`drop_capture`]) は、アレンジのレーンも同じものを通る。

use std::path::PathBuf;

use common::model::{Song, TrackSlot};
use daw_ui_core::{Edit, Ui};

use crate::app::{AppData, AppEvent};
use crate::app_types::{ImportTrackTarget, ProjectTransferPayload};
use crate::clipboard::{ClipboardPayload, LauncherCellCopy, LauncherCellPayload, cells_from_clips, dense_ranks};
use crate::event_clipboard::{CellPasteDest, ClipboardEvent, PasteContent, PasteOrigin};
use crate::event_launcher::LauncherRow;
use crate::event_sampler::SamplerEvent;
use crate::handler::launcher_cells::row_accepts_cells;
use crate::state::LauncherFocus;
use crate::state::midi_capture::{MIDI_CAPTURE_DRAG_KIND, MidiCaptureDragPayload};
use crate::state::sampler::{SAMPLER_DRAG_KIND, SamplerDragPayload};

/// 格子の上の点が指す所。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CellPoint {
    /// 行。`None` = 行が 1 つも無い余白 (最後のトラックの先)。
    pub row: Option<LauncherRow>,
    /// 表示順のシーン (まだ無いシーンも含む)。
    pub scene_index: u32,
    /// トラックとトラックの境目に乗っていれば、そこに作る新しいトラックの位置。
    pub gap: Option<TrackSlot>,
}

impl CellPoint {
    /// ファイルや範囲の行き先: 境目はそこに新しいトラック、行の無い余白は一番後ろに新しいトラック、ほかはその行のセル。
    ///
    /// `None` = 置けない所 (グループ・マスター・オートメーションレーンの行)。呼び側は受けて何も置かない (別の面の解決へ
    /// 倒すと、格子に落としたものがアレンジに入る)。
    pub(crate) fn import_target(self, song: &Song) -> Option<ImportTrackTarget> {
        let scene_index = Some(self.scene_index);
        if let Some(slot) = self.gap {
            return Some(ImportTrackTarget::NewTrack { slot, scene_index });
        }
        match self.row {
            None => Some(ImportTrackTarget::NewTrack { slot: TrackSlot::Bottom, scene_index }),
            Some(row @ LauncherRow::Track(track_id)) => row_accepts_cells(song, row)
                .then_some(ImportTrackTarget::LauncherCell { track_id, scene_index: self.scene_index }),
            Some(LauncherRow::Lane(_)) => None,
        }
    }
}

/// 落としたファイルを取り込む。`target_beat` = アレンジの拍 (セル行きでは使われない)。
pub(crate) fn import_files(ui: &mut Ui<'_, AppData>, paths: Vec<PathBuf>, target: ImportTrackTarget, target_beat: Option<f64>) {
    crate::view::push_event(ui, AppEvent::ImportFiles { paths, target, target_beat });
}

/// Sampler / MIDI Capture の範囲を運んでいるか。
pub(crate) fn is_capture_drag(ui: &Ui<'_, AppData>) -> bool {
    matches!(ui.dragging_kind(), Some(SAMPLER_DRAG_KIND | MIDI_CAPTURE_DRAG_KIND))
}

/// 運んできた Sampler / MIDI Capture の範囲を `target` へ置く (離したフレームに呼ぶ)。`None` = 置けない所なので捨てる。
pub(crate) fn drop_capture(ui: &mut Ui<'_, AppData>, target: Option<ImportTrackTarget>, target_beat: Option<f64>) {
    let Some(target) = target else {
        ui.cancel_drag();
        return;
    };
    let event = if let Some(p) = ui.take_drag_payload::<SamplerDragPayload>(SAMPLER_DRAG_KIND) {
        SamplerEvent::Drop { start_frame: p.start_frame, end_frame: p.end_frame, target, target_beat }
    } else if let Some(p) = ui.take_drag_payload::<MidiCaptureDragPayload>(MIDI_CAPTURE_DRAG_KIND) {
        SamplerEvent::MidiDrop { start_ns: p.start_ns, end_ns: p.end_ns, target, target_beat }
    } else {
        return;
    };
    ui.push_edit(Edit::mutate(move |app: &mut AppData| app.handle_event(AppEvent::Sampler(event))));
}

/// 別のタブから運んだものを貼る `Edit` (`handle_event` を通す = 1 undo step + 操作名)。
pub(crate) fn paste_from_tab(content: PasteContent) -> Edit<AppData> {
    Edit::mutate(move |app: &mut AppData| {
        app.handle_event(AppEvent::Clipboard(ClipboardEvent::Paste { content, origin: PasteOrigin::OtherTab }));
    })
}

/// 運んできたトラックを `above` の手前に貼る (`None` = 末尾)。
pub(crate) fn drop_tracks(app: &AppData, ui: &mut Ui<'_, AppData>, p: &ProjectTransferPayload, above: Option<u32>) {
    let ClipboardPayload::Tracks(payload) = &p.envelope.payload else { return };
    ui.push_edit(paste_from_tab(PasteContent::Tracks {
        payload: crate::clipboard::sanitize_tracks(payload.clone()),
        source_project_id: app.paste_source(p.envelope.source()),
        media: p.envelope.media.clone(),
        // `paste_tracks_at` は未知の id を末尾扱いする。
        above: above.unwrap_or(u32::MAX),
    }));
}

/// 運んできたクリップ / セルを、セルの並びとして見たもの (クリップは同じ行なら開始拍の順に次のシーンへ)。トラックなどは
/// `None`。
pub(crate) fn transfer_cells(p: &ProjectTransferPayload) -> Option<Vec<LauncherCellCopy>> {
    match &p.envelope.payload {
        ClipboardPayload::Clips(clips) => Some(cells_from_clips(clips)),
        ClipboardPayload::LauncherCells(cells) => Some(cells.clone()),
        _ => None,
    }
}

/// 運んできたセル 1 つの行き先の行。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum CellSlot {
    Row(LauncherRow),
    /// 最後のトラックの先に作る、何本目かの新しいトラック。
    NewTrack(usize),
}

/// `rows` のうち、トラックの行だけ (`track`) かレーンの行だけの並びと、その中での `at` の位置。レーンの上のトラックは
/// その持ち主、トラックの上のレーンは次に並ぶレーン。
///
/// 運ぶセルの行差は、この並びで数える — 全部の行で数えると、レーンを開いているかどうかで相手の行がずれる。
fn same_kind(rows: &[LauncherRow], track: bool, at: LauncherRow) -> Option<(Vec<LauncherRow>, usize)> {
    let at_row = rows.iter().position(|r| *r == at)?;
    let (index, kind): (Vec<usize>, Vec<LauncherRow>) =
        rows.iter().copied().enumerate().filter(|(_, r)| r.lane_key().is_none() == track).unzip();
    let base = if track {
        kind.iter().position(|r| r.track_id() == at.track_id())?
    } else {
        index.iter().position(|i| *i >= at_row)?
    };
    Some((kind, base))
}

/// 運び始める面の行の並び `rows` で、`base` の行から見た `row` の行差 ([`same_kind`])。
pub(crate) fn carried_row_offset(rows: &[LauncherRow], base: LauncherRow, row: LauncherRow) -> Option<i64> {
    let (kind, from) = same_kind(rows, row.lane_key().is_none(), base)?;
    Some(kind.iter().position(|r| *r == row)? as i64 - from as i64)
}

/// 運んできたセル群 `cells` それぞれの着地先 `(行, シーン)`: 指した所を原点に、面の行の並び `rows` で相対位置を足す
/// (`None` = 置けないので落とす)。行の無い余白なら、要る本数の新しいトラックを作る (レーンのセルは置けない)。境目は見ない
/// (境目に新しいトラックを作るのはファイルと範囲だけ)。ゴーストと貼る側 ([`drop_cells`]) が、同じここを通る。
///
/// 指した行がセルを持てなくても、ほかの行に載る分は置く。
pub(crate) fn transfer_slots(
    app: &AppData,
    rows: &[LauncherRow],
    at: CellPoint,
    cells: &[LauncherCellCopy],
) -> Vec<Option<(CellSlot, u32)>> {
    let is_track = |c: &LauncherCellCopy| matches!(c.cell, LauncherCellPayload::Track(_));
    let scene_of = |c: &LauncherCellCopy| u32::try_from(i64::from(at.scene_index) + c.scene_offset).ok();
    let Some(pointed) = at.row else {
        let tracks: Vec<i64> = cells.iter().filter(|c| is_track(c)).map(|c| c.row_offset).collect();
        let mut ranks = dense_ranks(&tracks).into_iter();
        let mut land = |c| Some((CellSlot::NewTrack(ranks.next()?), scene_of(c)?));
        return cells.iter().map(|c| if is_track(c) { land(c) } else { None }).collect();
    };
    let tracks = same_kind(rows, true, pointed);
    // 指した列のトラックがレーンを開いていなければ、別のトラックのレーンへは入れない。
    let lanes = same_kind(rows, false, pointed).filter(|(lanes, base)| lanes[*base].track_id() == pointed.track_id());
    let land = |c: &LauncherCellCopy| {
        let (kind, base) = if is_track(c) { &tracks } else { &lanes }.as_ref()?;
        let row = *kind.get(usize::try_from(*base as i64 + c.row_offset).ok()?)?;
        app.can_put_cell(is_track(c), row).then_some((CellSlot::Row(row), scene_of(c)?))
    };
    cells.iter().map(land).collect()
}

/// 運んできたクリップ / セルを、指した所のセルへ貼る ([`transfer_slots`] の通りに)。
pub(crate) fn drop_cells(app: &AppData, ui: &mut Ui<'_, AppData>, p: &ProjectTransferPayload, rows: &[LauncherRow], at: CellPoint) {
    let Some(cells) = transfer_cells(p) else { return };
    let slots = transfer_slots(app, rows, at, &cells);
    // 貼る側は曲の全部の行で数えるので、着地先をその並びの index に直す。
    let all = app.all_launcher_rows();
    let index_of = |slot: CellSlot| match slot {
        CellSlot::Row(row) => all.iter().position(|r| *r == row),
        CellSlot::NewTrack(n) => Some(n),
    };
    let mut placed: Vec<(usize, LauncherCellCopy)> =
        cells.into_iter().zip(slots).filter_map(|(c, slot)| Some((index_of(slot?.0)?, c))).collect();
    let (Some(first), Some(last)) = (placed.iter().map(|(i, _)| *i).min(), placed.iter().map(|(i, _)| *i).max()) else {
        return;
    };
    placed.iter_mut().for_each(|(i, c)| c.row_offset = (*i - first) as i64);
    let cells = crate::clipboard::sanitize_launcher_cells(placed.into_iter().map(|(_, c)| c).collect());
    let scene_index = at.scene_index as usize;
    let dest = match at.row {
        None => CellPasteDest::NewTracks { count: last + 1, scene_index },
        Some(_) => CellPasteDest::Cell(LauncherFocus { row: all[first], scene_index }),
    };
    if !cells.is_empty() {
        let source_project_id = app.paste_source(p.envelope.source());
        let media = p.envelope.media.clone();
        ui.push_edit(paste_from_tab(PasteContent::LauncherCells { cells, source_project_id, media, dest }));
    }
}
