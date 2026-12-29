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
use crate::clipboard::{ClipboardPayload, LauncherCellCopy, cells_from_clips};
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

/// 落としたファイルを種類ごとの取り込みへ分ける (MIDI → 映像 → 画像 → 残りは音声。音声は中身で見分けるので、
/// 拡張子で分かるものを先に抜く)。`target_beat` = アレンジの拍 (セル行きでは使われない)。
pub(crate) fn import_files(ui: &mut Ui<'_, AppData>, paths: Vec<PathBuf>, target: ImportTrackTarget, target_beat: Option<f64>) {
    let (midi, rest): (Vec<_>, Vec<_>) = paths.into_iter().partition(|p| crate::midi_import::looks_like_midi(p));
    let (video, rest): (Vec<_>, Vec<_>) = rest.into_iter().partition(|p| crate::import_video::looks_like_video(p));
    let (image, audio): (Vec<_>, Vec<_>) = rest.into_iter().partition(|p| crate::import_image::is_supported_extension(p));
    let events = [
        (!audio.is_empty()).then(|| AppEvent::ImportAudio { paths: audio, target, target_beat }),
        (!video.is_empty()).then(|| AppEvent::ImportVideo { paths: video, target, target_beat }),
        (!image.is_empty()).then(|| AppEvent::ImportImage { paths: image, target, target_beat }),
        (!midi.is_empty()).then(|| AppEvent::ImportMidi { paths: midi, target, target_beat }),
    ];
    for event in events.into_iter().flatten() {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| app.handle_event(event)));
    }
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

/// 運んできたセル群の着地先 `(行, シーン)`: 指した所を原点に、面の行の並び `rows` で相対位置を足す。セルを持てない行に
/// 当たる分は落とさない。ゴーストの分 ([`drop_cells`] と同じ規則)。
pub(crate) fn transfer_slots(
    song: &Song,
    rows: &[LauncherRow],
    (row, scene_index): (LauncherRow, u32),
    cells: &[LauncherCellCopy],
) -> Vec<(LauncherRow, u32)> {
    let Some(base) = rows.iter().position(|r| *r == row) else {
        return Vec::new();
    };
    let land = |c: &LauncherCellCopy| {
        let row = *rows.get(usize::try_from(base as i64 + c.row_offset).ok()?)?;
        let scene = u32::try_from(i64::from(scene_index) + c.scene_offset).ok()?;
        row_accepts_cells(song, row).then_some((row, scene))
    };
    cells.iter().filter_map(land).collect()
}

/// 運んできたクリップ / セルを、指した所のセルへ貼る。行の無い余白なら一番後ろに新しいトラックを作り、その行に載る分だけ
/// 置く。境目は見ない (新しいトラックになるのはファイルと範囲だけ)。
///
/// 指した行がセルを持てなくても、ほかの行に載る分は置く — ゴーストもその行にだけ出ている。
pub(crate) fn drop_cells(app: &AppData, ui: &mut Ui<'_, AppData>, p: &ProjectTransferPayload, rows: &[LauncherRow], at: CellPoint) {
    let Some(cells) = transfer_cells(p) else { return };
    let cells = crate::clipboard::sanitize_launcher_cells(cells);
    let source_project_id = app.paste_source(p.envelope.source());
    let media = p.envelope.media.clone();
    let scene_index = at.scene_index as usize;
    let (cells, dest) = match at.row {
        None => {
            let cells: Vec<_> = cells.into_iter().filter(|c| c.row_offset == 0).collect();
            (cells, CellPasteDest::NewTrack { scene_index })
        }
        Some(row) => {
            let Some((cells, row)) = retarget_cells(app, rows, row, cells) else { return };
            (cells, CellPasteDest::Cell(LauncherFocus { row, scene_index }))
        }
    };
    if !cells.is_empty() {
        ui.push_edit(paste_from_tab(PasteContent::LauncherCells { cells, source_project_id, media, dest }));
    }
}

/// 面の**表示行**で解いた着地先を、`paste_launcher_cells` が使う **曲の全行 (`all_launcher_rows`) の相対 index** へ翻訳
/// する。
///
/// payload の `row_offset` は「元タブの表示行の差」(`widgets::arrangement::xfer`)。指した行から表示行で各セルの着地行を
/// 決め ([`transfer_slots`] と同じ規則)、その行を全行の並びで数え直す。行き先の行が画面に無い / セルを置けないセルは
/// 落とす。戻り値は `(書き換えた写し, 貼り付けの基準行)`。
fn retarget_cells(
    app: &AppData,
    rows: &[LauncherRow],
    pointed: LauncherRow,
    cells: Vec<LauncherCellCopy>,
) -> Option<(Vec<LauncherCellCopy>, LauncherRow)> {
    let base = rows.iter().position(|r| *r == pointed)?;
    let song = app.cur.song_doc.song();
    let all = app.all_launcher_rows();
    // 表示行 → 全行の index (セルを置けない行は `None`)。
    let all_index_of = |visible: i64| -> Option<usize> {
        let row = *rows.get(usize::try_from(visible).ok()?)?;
        row_accepts_cells(song, row).then(|| all.iter().position(|r| *r == row)).flatten()
    };
    // 基準行 = 一番上の着地行 (指した行がセルを置けないこともあるので、置ける行の中から採る)。
    let placed: Vec<(usize, LauncherCellCopy)> =
        cells.into_iter().filter_map(|c| all_index_of(base as i64 + c.row_offset).map(|i| (i, c))).collect();
    let anchor = placed.iter().map(|(i, _)| *i).min()?;
    let out = placed
        .into_iter()
        .map(|(i, mut c)| {
            c.row_offset = i as i64 - anchor as i64;
            c
        })
        .collect();
    Some((out, *all.get(anchor)?))
}
