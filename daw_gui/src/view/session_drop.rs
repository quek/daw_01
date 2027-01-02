//! 外から持ち込んだもの (ファイル / Sampler・MIDI Capture の範囲 / 別のタブのセル・クリップ・トラック) を、セッションの面
//! (ランチャー帯と Mixer の格子) へ落とす共通の口。面は「点が指す行・シーン・トラックの境目」([`CellPoint`]) と自分の行の
//! 並びだけを渡し、置けるか・どこへ入るか・どう貼るかはここが決める。
//!
//! ファイルと範囲を発行する所 ([`import_files`] / [`drop_capture`]) は、アレンジのレーンも同じものを通る。

use std::path::PathBuf;

use common::model::TrackSlot;
use daw_ui_core::{Edit, Ui};

use crate::app::{AppData, AppEvent};
use crate::app_types::{ImportTrackTarget, ProjectTransferPayload};
use crate::clipboard::{ClipCopy, ClipboardPayload, LauncherCellCopy, cells_from_clips, clips_from_cells, dense_ranks, dense_row_ranks};
use crate::event_browser::BrowserDest;
use crate::event_clipboard::{CellPasteDest, ClipPasteDest, ClipboardEvent, PasteContent, PasteOrigin};
use crate::event_launcher::{LauncherPane, LauncherRow};
use crate::event_sampler::SamplerEvent;
use crate::handler::launcher_carry::{CarriedRow, CarryInto, Grabbed};
use crate::handler::launcher_cells::row_accepts_cells;
use crate::state::LauncherFocus;
use crate::state::browser::BROWSER_DRAG_KIND;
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
    /// `None` = 置けない所 (グループ・マスター・オートメーションレーンの行、録音中のセル)。呼び側は受けて何も置かない (別の面の解決へ
    /// 倒すと、格子に落としたものがアレンジに入る)。
    pub(crate) fn import_target(self, app: &AppData) -> Option<ImportTrackTarget> {
        let scene_index = Some(self.scene_index);
        if let Some(slot) = self.gap {
            return Some(ImportTrackTarget::NewTrack { slot, scene_index });
        }
        match self.row {
            None => Some(ImportTrackTarget::NewTrack { slot: TrackSlot::Bottom, scene_index }),
            Some(row @ LauncherRow::Track(track_id)) => (row_accepts_cells(app.cur.song_doc.song(), row)
                && !app.cell_is_recording(row, self.scene_index as usize))
                .then_some(ImportTrackTarget::LauncherCell { track_id, scene_index: self.scene_index }),
            Some(LauncherRow::Lane(_)) => None,
        }
    }
}

/// 落としたファイルを取り込む。`target_beat` = アレンジの拍 (セル行きでは使われない)。
pub(crate) fn import_files(ui: &mut Ui<'_, AppData>, paths: Vec<PathBuf>, target: ImportTrackTarget, target_beat: Option<f64>) {
    crate::view::push_event(ui, AppEvent::ImportFiles { paths, target, target_beat });
}

/// 着地先をファイルと同じに解くもの (Sampler / MIDI Capture の範囲、ブラウザから運ぶもの) を運んでいるか。
pub(crate) fn is_capture_drag(ui: &Ui<'_, AppData>) -> bool {
    matches!(ui.dragging_kind(), Some(SAMPLER_DRAG_KIND | MIDI_CAPTURE_DRAG_KIND | BROWSER_DRAG_KIND))
}

/// 運んできた範囲 / ブラウザのものを `target` へ置く (離したフレームに呼ぶ)。`None` = 置けない所なので捨てる。
pub(crate) fn drop_capture(ui: &mut Ui<'_, AppData>, target: Option<ImportTrackTarget>, target_beat: Option<f64>) {
    let Some(target) = target else {
        ui.cancel_drag();
        return;
    };
    if ui.dragging_kind() == Some(BROWSER_DRAG_KIND) {
        crate::view::browser::drag::drop_on(ui, BrowserDest::Drop { target, beat: target_beat });
        return;
    }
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

/// 運んできたトラックのもののうち、写しの行差が `offset` のものを、掴んだものの行から見た位置。
fn carried_at(p: &ProjectTransferPayload, offset: i64) -> Option<CarriedRow> {
    let offsets: Vec<i64> = match &p.envelope.payload {
        ClipboardPayload::Clips(clips) => clips.iter().map(|c| c.track_offset).collect(),
        ClipboardPayload::LauncherCells(cells) => cells.iter().map(|c| c.row_offset).collect(),
        _ => return None,
    };
    offsets.iter().zip(&p.carried).find(|(o, at)| **o == offset && !at.is_lane()).map(|(_, at)| *at)
}

/// 運んできたセル群 `cells` ([`transfer_cells`]) それぞれの着地先 `(行, シーン)`: 掴んだものが指した所へ行き、残りは相対の
/// 位置を保つ (`None` = 置けないので落とす)。**指した行が掴んだものを置けない行なら、全体を置かない**。行の無い余白なら、要る
/// 本数の新しいトラックを作る (レーンのセルは置けない)。境目は見ない (境目に新しいトラックを作るのはファイルと範囲だけ)。
/// ゴーストと貼る側 ([`drop_cells`]) が、同じここを通る。
///
/// 最初のシーンより手前へはみ出すときは、全体をまとめて止める。
pub(crate) fn transfer_slots(
    app: &AppData,
    rows: &[LauncherRow],
    at: CellPoint,
    p: &ProjectTransferPayload,
    cells: &[LauncherCellCopy],
) -> Vec<Option<(CellSlot, u32)>> {
    let first_scene = (i64::from(at.scene_index) - p.grab_scene_offset as i64).max(0);
    let scene_of = |c: &LauncherCellCopy| u32::try_from(first_scene + c.scene_offset).ok();
    let Some(pointed) = at.row else {
        let tracks: Vec<i64> = cells.iter().filter(|c| !c.is_lane()).map(|c| c.row_offset).collect();
        let mut ranks = dense_ranks(&tracks).into_iter();
        let mut land = |c| Some((CellSlot::NewTrack(ranks.next()?), scene_of(c)?));
        return cells.iter().map(|c| if c.is_lane() || p.grabbed_lane { None } else { land(c) }).collect();
    };
    let Some(aim) = app.aim_carry(rows.to_vec(), Grabbed::Copy { lane: p.grabbed_lane }, pointed, CarryInto::Cells) else {
        return vec![None; cells.len()];
    };
    let of_cells = matches!(p.envelope.payload, ClipboardPayload::LauncherCells(_));
    let land = |(i, c): (usize, &LauncherCellCopy)| {
        let carried = if of_cells { *p.carried.get(i)? } else { carried_at(p, c.row_offset)? };
        let row = aim.land(carried).filter(|_| carried.is_lane() == c.is_lane())?;
        let scene = scene_of(c)?;
        let open = app.can_put_copy(c.is_lane(), row, CarryInto::Cells) && !app.cell_is_recording(row, scene as usize);
        open.then_some((CellSlot::Row(row), scene))
    };
    cells.iter().enumerate().map(land).collect()
}

/// 運んできたクリップ / セルを、アレンジの行 `pointed` (`None` = 行の無い余白) へ落とすときの行き先と写し。拍は落とした所から
/// 数える。規則は [`transfer_slots`] と同じ (レーンのセルはアレンジへ運べないので、それを掴んだ群は置かない)。ゴーストと貼る側
/// ([`drop_clips`]) が、同じここを通る。
pub(crate) fn transfer_clips(app: &AppData, pointed: Option<LauncherRow>, p: &ProjectTransferPayload) -> Vec<(CellSlot, ClipCopy)> {
    let clips = match &p.envelope.payload {
        _ if p.grabbed_lane => return Vec::new(),
        ClipboardPayload::Clips(clips) => clips.clone(),
        ClipboardPayload::LauncherCells(cells) => clips_from_cells(cells),
        _ => return Vec::new(),
    };
    let Some(pointed) = pointed else {
        return dense_row_ranks(&clips).into_iter().map(CellSlot::NewTrack).zip(clips).collect();
    };
    let rows = app.launcher_rows_in(LauncherPane::Band);
    let Some(aim) = app.aim_carry(rows, Grabbed::Copy { lane: false }, pointed, CarryInto::Arranger) else {
        return Vec::new();
    };
    let land = |c: ClipCopy| {
        let row = aim.land(carried_at(p, c.track_offset)?)?;
        app.can_put_copy(false, row, CarryInto::Arranger).then_some((CellSlot::Row(row), c))
    };
    clips.into_iter().filter_map(land).collect()
}

/// 運んできたクリップ / セルを、アレンジの `at` 拍へ貼る ([`transfer_clips`] の通りに)。
pub(crate) fn drop_clips(app: &AppData, ui: &mut Ui<'_, AppData>, p: &ProjectTransferPayload, pointed: Option<LauncherRow>, at: f64) {
    let song = app.cur.song_doc.song();
    let placed: Vec<(usize, ClipCopy)> = transfer_clips(app, pointed, p)
        .into_iter()
        .filter_map(|(slot, c)| match slot {
            CellSlot::Row(row) => Some((song.track_index_by_id(row.track_id())?, c)),
            CellSlot::NewTrack(n) => Some((n, c)),
        })
        .collect();
    let index = || placed.iter().map(|(i, _)| *i);
    let (Some(first), Some(last)) = (index().min(), index().max()) else { return };
    let (first, dest) = match pointed {
        None => (0, ClipPasteDest::NewTracks(last + 1)),
        Some(_) => (first, ClipPasteDest::Track(song.tracks[first].id)),
    };
    let moved = placed.into_iter().map(|(i, c)| ClipCopy { track_offset: (i - first) as i64, ..c }).collect();
    ui.push_edit(paste_from_tab(PasteContent::Clips {
        clips: crate::clipboard::sanitize_clips(moved),
        automation: None,
        source_project_id: app.paste_source(p.envelope.source()),
        media: p.envelope.media.clone(),
        dest,
        at,
    }));
}

/// 運んできたクリップ / セルを、指した所のセルへ貼る ([`transfer_slots`] の通りに)。
pub(crate) fn drop_cells(app: &AppData, ui: &mut Ui<'_, AppData>, p: &ProjectTransferPayload, rows: &[LauncherRow], at: CellPoint) {
    let Some(cells) = transfer_cells(p) else { return };
    let slots = transfer_slots(app, rows, at, p, &cells);
    // 貼る側は曲の全部の行で数えるので、着地先をその並びの index に直す。
    let all = app.all_launcher_rows();
    let index_of = |slot: CellSlot| match slot {
        CellSlot::Row(row) => all.iter().position(|r| *r == row),
        CellSlot::NewTrack(n) => Some(n),
    };
    // 写しの検査は、行差を曲の全部の行の差に直す前に (直した後の差は、上限を超えて離れうる)。
    let checked = |c| crate::clipboard::sanitize_launcher_cells(vec![c]).pop();
    let place = |(c, slot): (LauncherCellCopy, Option<(CellSlot, u32)>)| {
        let (row, scene) = slot?;
        Some((index_of(row)?, scene, checked(c)?))
    };
    let mut placed: Vec<(usize, u32, LauncherCellCopy)> = cells.into_iter().zip(slots).filter_map(place).collect();
    let row_range = placed.iter().map(|(i, ..)| *i).min().zip(placed.iter().map(|(i, ..)| *i).max());
    let (Some((first, last)), Some(scene)) = (row_range, placed.iter().map(|(_, s, _)| *s).min()) else {
        return;
    };
    for (i, s, c) in &mut placed {
        (c.row_offset, c.scene_offset) = ((*i - first) as i64, i64::from(*s - scene));
    }
    let cells: Vec<_> = placed.into_iter().map(|(.., c)| c).collect();
    let scene_index = scene as usize;
    let dest = match at.row {
        None => CellPasteDest::NewTracks { count: last + 1, scene_index },
        Some(_) => CellPasteDest::Cell(LauncherFocus { row: all[first], scene_index }),
    };
    let source_project_id = app.paste_source(p.envelope.source());
    let media = p.envelope.media.clone();
    ui.push_edit(paste_from_tab(PasteContent::LauncherCells { cells, source_project_id, media, dest }));
}
