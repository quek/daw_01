//! Global Sampler / MIDI Capture の範囲をアレンジ / ランチャーのセルへ落とす受け口
//! (`docs/plan_global_sampler.md` Q4)。
//!
//! 下部タブが `Ui::begin_drag` で持ち出した payload を、**ファイル drop と同じ着地解決**
//! ([`arrangement_view::file_drop_target`] + 同じ pixel→beat + snap) で受ける。
//! レーン / ランチャー帯の上で離したときだけ消費し、それ以外は host が frame 末に
//! 捨てる (= キャンセル)。`arrangement_view.rs` の外に置くのはファイル budget
//! (不変条件 9) のため。

use daw_ui_core::Ui;
use daw_ui_renderer::Rect;

use crate::app::AppData;
use crate::app_types::{PROJECT_XFER_DRAG_KIND, ProjectTransferPayload};
use crate::clipboard::{ClipboardPayload, clips_from_cells};
use crate::event_clipboard::{ClipPasteDest, PasteContent};
use crate::event_launcher::LauncherRow;
use crate::view::arrangement_view::file_drop_target;
use crate::view::session_drop::{self, paste_from_tab};
use crate::view::track_gap::track_bands;
use crate::widgets::arrangement::ArrangementResponse;

pub(crate) fn take_capture_drops(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    resp: &ArrangementResponse,
    canvas_area: Rect,
    scroll_beat: f64,
    zoom: f32,
    arr_snap: &common::snap::SnapConfig,
) {
    let pointer = ui.pointer();
    if !pointer.primary_just_released {
        return;
    }
    let Some(pos) = pointer.pos else { return };
    let in_launcher = resp.launcher.pane_rect.w > 0.0 && resp.launcher.pane_rect.contains(pos.0, pos.1);
    let kind = ui.dragging_kind();
    if kind == Some(PROJECT_XFER_DRAG_KIND) {
        // §5.6: トラックは **ヘッダ列** に落とすのが自然 (アレンジ内の並べ替えと同じ) なので、
        // レーンだけでなくヘッダ列 (行の無い下の余白も含む) でも受ける。
        let header_col = resp
            .track_header_rects
            .first()
            .map(|(_, r)| Rect { x: r.x, y: canvas_area.y, w: r.w, h: canvas_area.h });
        let in_headers = header_col.is_some_and(|r| r.contains(pos.0, pos.1));
        if !in_launcher && !in_headers && !canvas_area.contains(pos.0, pos.1) {
            tracing::info!(?pos, "project transfer released outside the arrangement; dropped");
            return;
        }
        take_project_transfer_drop(app, ui, resp, canvas_area, scroll_beat, zoom, arr_snap, pos, in_launcher);
        return;
    }
    if !in_launcher && !canvas_area.contains(pos.0, pos.1) {
        return;
    }
    if !session_drop::is_capture_drag(ui) {
        return;
    }
    let Some(target) = file_drop_target(app, resp, pos) else {
        // 帯の停止列 / 見出しなど、置けない場所: 消費して何もしない (ファイルと同じ契約)。
        ui.cancel_drag();
        return;
    };
    let raw = scroll_beat + ((pos.0 - canvas_area.x) as f64 / zoom as f64);
    let target_beat = Some(arr_snap.snap_beat(raw.max(0.0), /* alt: */ false, zoom));
    session_drop::drop_capture(ui, Some(target), target_beat);
}

/// `docs/plan_project_tabs.md` §5.6: 別のタブから運んできたクリップ / トラックを落とす。
/// 着地は **既存の cross-project paste** (`paste_clips_at` / `paste_tracks_at`、
/// `source_project_id` 不一致 → 独立コピー) そのもの。`grab_*_offset` を引いて掴んだ
/// 位置関係を保つ。ランチャー帯の上は受け止めない (キャンセル)。
#[allow(clippy::too_many_arguments)]
fn take_project_transfer_drop(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    resp: &ArrangementResponse,
    canvas_area: Rect,
    scroll_beat: f64,
    zoom: f32,
    arr_snap: &common::snap::SnapConfig,
    pos: (f32, f32),
    in_launcher: bool,
) {
    if in_launcher {
        take_project_transfer_drop_on_launcher(app, ui, resp, pos);
        return;
    }
    let Some(p) = ui.take_drag_payload::<ProjectTransferPayload>(PROJECT_XFER_DRAG_KIND) else {
        return;
    };
    // **行は「見えている行」で解く** (`docs/plan_project_tabs.md` §5.6)。ゴーストも
    // 表示行で描いているので、ここだけ `song.tracks` の index で解くと、折り畳んだ
    // グループ / master 行 / レーン行のぶんだけ「見えている場所」と落ちる場所がずれる。
    let bands = track_bands(app, resp);
    let rows = &bands[..];
    let hovered_row = visible_row_at_y(rows, pos.1);
    // **一番下の行より下の余白**: Ableton Live と同じく、新しいトラックを作って
    // そこへ落とす (一番下のトラックへ寄せない)。ファイル drop の `ImportTrackTarget::NEW_TRACK_BOTTOM` /
    // 帯の新トラックと同じ約束を、タブ間の持ち込みにも通す。
    let below_all_rows = rows.last().is_none_or(|(_, r)| pos.1 >= r.y + r.h);
    tracing::info!(?pos, ?hovered_row, project = app.pk().0, "project transfer dropped");
    let src_pid = app.paste_source(p.envelope.source());
    let media = p.envelope.media.clone();
    match &p.envelope.payload {
        crate::clipboard::ClipboardPayload::Clips(clips) => {
            let raw = scroll_beat + ((pos.0 - canvas_area.x) as f64 / zoom as f64) - p.grab_beat_offset;
            let at = arr_snap.snap_beat(raw.max(0.0), /* alt: */ false, zoom);
            if hovered_row.is_none() && below_all_rows {
                drop_into_new_tracks(ui, clips, src_pid, &media, at);
                return;
            }
            let base = hovered_row
                .unwrap_or(rows.len().saturating_sub(1))
                .saturating_sub(p.grab_track_offset);
            let Some((clips, track_id)) = retarget_clips(app, rows, base, clips) else {
                return;
            };
            let clips = crate::clipboard::sanitize_clips(clips);
            let dest = ClipPasteDest::Track(track_id);
            ui.push_edit(paste_from_tab(PasteContent::Clips { clips, automation: None, source_project_id: src_pid, media, dest, at }));
        }
        // セルをアレンジのレーンへ: 行 = 相対行、拍 = 落とした拍 + 同じ行のセルを長さぶん右へ。
        ClipboardPayload::LauncherCells(cells) => {
            let raw = scroll_beat + ((pos.0 - canvas_area.x) as f64 / zoom as f64);
            let at = arr_snap.snap_beat(raw.max(0.0), /* alt: */ false, zoom);
            let cell_clips = clips_from_cells(cells);
            if hovered_row.is_none() && below_all_rows {
                drop_into_new_tracks(ui, &cell_clips, src_pid, &media, at);
                return;
            }
            let base = hovered_row.unwrap_or(rows.len().saturating_sub(1)).saturating_sub(p.grab_track_offset);
            let Some((clips, track_id)) = retarget_clips(app, rows, base, &cell_clips) else {
                return;
            };
            let clips = crate::clipboard::sanitize_clips(clips);
            let dest = ClipPasteDest::Track(track_id);
            ui.push_edit(paste_from_tab(PasteContent::Clips { clips, automation: None, source_project_id: src_pid, media, dest, at }));
        }
        crate::clipboard::ClipboardPayload::Tracks(_) => {
            // 落とした行の直上へ。余白なら末尾。
            session_drop::drop_tracks(app, ui, &p, hovered_row.and_then(|i| rows.get(i)).map(|(id, _)| *id));
        }
        _ => {}
    }
}

/// y にある **表示行** の index (ゴーストと同じ単位 = [`track_bands`])。
fn visible_row_at_y(rows: &[(u32, Rect)], y: f32) -> Option<usize> {
    rows.iter().position(|(_, r)| y >= r.y && y < r.y + r.h)
}

/// 表示行で解いた着地先を `paste_clips_at` が使う **`song.tracks` の相対 index** へ翻訳する。
///
/// payload の `track_offset` は「元タブの表示行の差」(`widgets::arrangement::xfer`)。
/// `base` (= ポインタの行 − 掴んだ行差) からの表示行で各クリップの着地行を決め、その行の
/// トラック id を `song.tracks` の index に直して、アンカーからの差へ書き換える。
/// クリップを置けない行 (master 行 / レーン行 / 行の外) に当たったクリップは落とす。
/// 戻り値は `(書き換えた写し, アンカーのトラック id)`。置ける行が 1 つも無ければ `None`。
fn retarget_clips(
    app: &AppData,
    rows: &[(u32, Rect)],
    base: usize,
    clips: &[crate::clipboard::ClipCopy],
) -> Option<(Vec<crate::clipboard::ClipCopy>, u32)> {
    let song = app.cur.song_doc.song();
    let song_index_of_row = |row: i64| -> Option<usize> {
        let idx = usize::try_from(row).ok()?;
        let (id, _) = rows.get(idx)?;
        song.track_index_by_id(*id)
    };
    // **base ごと** 下へ寄せる (master 行などクリップを置けない行に当たったとき)。
    // ゴースト `xfer_ghost::draw_clip_ghosts` の `.max(min_row)` と同じ規則 —
    // アンカーだけ寄せて各クリップを素の base で解くと、master 行に当たった 1 個が
    // 黙って消えて残りが 1 行ずれる (単独なら何も貼られない)。
    let base = (base as i64..rows.len() as i64).find(|r| song_index_of_row(*r).is_some())?;
    let anchor_song = song_index_of_row(base)?;
    let anchor_id = song.tracks.get(anchor_song)?.id;
    let mut out = Vec::with_capacity(clips.len());
    for cc in clips {
        let Some(song_idx) = song_index_of_row(base + cc.track_offset) else {
            continue;
        };
        let mut cc = cc.clone();
        cc.track_offset = song_idx as i64 - anchor_song as i64;
        out.push(cc);
    }
    (!out.is_empty()).then_some((out, anchor_id))
}

/// 行の無い余白へ落とした: **新しいトラックを要る本数だけ作って**そこへ置く
/// (`docs/plan_project_tabs.md` §5.6 — Ableton Live と同じ)。行の並びは
/// [`crate::clipboard::dense_row_ranks`] で詰める (ゴーストと同じ数え方)。
fn drop_into_new_tracks(
    ui: &mut Ui<'_, AppData>,
    clips: &[crate::clipboard::ClipCopy],
    src_pid: u64,
    media: &common::model::MediaManifest,
    at: f64,
) {
    let ranks = crate::clipboard::dense_row_ranks(clips);
    let Some(n_tracks) = ranks.iter().max().map(|m| m + 1) else {
        return;
    };
    let clips: Vec<_> = clips
        .iter()
        .zip(&ranks)
        .map(|(c, rank)| {
            let mut c = c.clone();
            c.track_offset = *rank as i64;
            c
        })
        .collect();
    let clips = crate::clipboard::sanitize_clips(clips);
    // トラックを足す編集と貼る編集は 1 event = **1 undo 手** (ユーザーの操作は 1 回の drop)。
    ui.push_edit(paste_from_tab(PasteContent::Clips {
        clips,
        automation: None,
        source_project_id: src_pid,
        media: media.clone(),
        dest: ClipPasteDest::NewTracks(n_tracks),
        at,
    }));
}

/// §5.6: ランチャー帯 (セッション) へ落とす。クリップとセルは指した行 × 列のセルに、トラックはその行の直上に貼る
/// (規則は [`session_drop`])。格子の外 (停止列 / 見出し / つかみ代) はファイル drop と同じく何も置かない。
fn take_project_transfer_drop_on_launcher(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    resp: &ArrangementResponse,
    pos: (f32, f32),
) {
    let Some(at) = crate::view::launcher_bridge::cell_point(app, resp, pos) else {
        tracing::info!(?pos, "project transfer released on the launcher band outside the grid; dropped");
        ui.cancel_drag();
        return;
    };
    let Some(p) = ui.take_drag_payload::<ProjectTransferPayload>(PROJECT_XFER_DRAG_KIND) else {
        return;
    };
    tracing::info!(?pos, ?at, project = app.pk().0, "project transfer dropped on launcher");
    // レーン行はその親トラックの上。
    session_drop::drop_tracks(app, ui, &p, at.row.map(|r| r.track_id()));
    let rows: Vec<LauncherRow> = resp.rows.iter().map(|r| crate::view::launcher_bridge::row_of(r.key)).collect();
    session_drop::drop_cells(app, ui, &p, &rows, at);
}
