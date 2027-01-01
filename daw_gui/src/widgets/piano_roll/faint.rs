//! 開いていないクリップの**薄いノート**と、クリップの境目 (`docs/plan_note_ownership.md` §4)。
//!
//! 開いているクリップと同じトラックに居る、まだ開いていないクリップの鳴るノートを輪郭だけで見せる。下の段・歌詞・選択・
//! 右ドラッグの削除が触れないよう、`notes` には混ぜず別の一覧で持つ。押すと、そのクリップが開いて同じ押下のまま掴める。
//! セルは曲の時間軸に居ないので、どちらも出さない。

use super::draw::{clip_to, row_backdrops};
use super::view_build::{SungContents, TrackLook, sung_label, widget_note};
use super::*;
use daw_ui_core::widgets::heavy::HeavyCtx;
use crate::app::AppData;
use crate::note_ops::NoteRef;

/// 破線の 1 区切り (px): 線と間。
const DASH: (f32, f32) = (4.0, 3.0);
/// これより狭い薄いノートは、輪郭にしない (px)。
const NARROW: f32 = 4.0;
/// 境目の線の幅 (px)。
const EDGE_W: f32 = 1.5;

/// `shown` と同じトラックの、開いていないクリップの、画面に掛かるノート。`start_beat` 昇順。
pub(super) fn build(app: &AppData, shown: &[ClipKey], view: PianoRollView, target_track: u32, sung: &mut SungContents) -> Vec<Note> {
    let song = app.cur.song_doc.song();
    let mut out = Vec::new();
    if shown.iter().any(|key| song.is_session_clip(*key)) {
        return out;
    }
    let mut tracks: Vec<u32> = shown.iter().map(|key| key.track_id).collect();
    tracks.sort_unstable();
    tracks.dedup();
    for track in tracks.into_iter().filter_map(|id| song.track_by_id(id)) {
        let look = TrackLook::of(app, shown, track, Some(target_track));
        for clip in &track.clips {
            let key = ClipKey { track_id: track.id, clip_id: clip.id };
            let (start, end) = clip.song_window();
            if start > view.start_beat + view.len_beats || end < view.start_beat || shown.contains(&key) {
                continue;
            }
            let on_screen = |n: &NoteRef<'_>| {
                let start = n.origin + n.note.start_beat;
                start <= view.start_beat + view.len_beats && start + n.note.duration_beats >= view.start_beat
            };
            let notes = NoteRef::in_clip(song, key).filter(|n| on_screen(n) && !n.is_hidden());
            out.extend(notes.map(|n| widget_note(&look, &n, sung_label(sung, song, &look, &n), false, None)));
        }
    }
    out.sort_by(|a, b| a.start_beat.total_cmp(&b.start_beat));
    out
}

/// 薄いノートを破線の輪郭で描く (コード追従の「鳴る音の枠」は実線)。塗りが無いので、色は行の地に対して決める。
pub(super) fn draw<M: ?Sized + 'static>(
    hctx: &mut HeavyCtx<'_, '_, M>,
    notes: &[Note],
    view: PianoRollView,
    grid: Rect,
    style: &PianoRollStyle,
) {
    let p = hctx.palette();
    for note in notes {
        let r = note_geometry_to_rect(note.start_beat, note.main_len(), note.pitch, view, grid);
        let Some(shown) = clip_to(r, grid) else { continue };
        let ink = p.ink_for_all(&row_backdrops(style, view.scale, note.pitch));
        // 輪郭の中が残らない幅では、塗った棒に見えて開いているノートより目立つので、薄く塗る。
        if r.w < NARROW {
            hctx.push_rect(note_rect_command(shown, ink.with_alpha(0.4), 0.0));
            continue;
        }
        dashed_outline(r, grid, |rect| hctx.push_rect(note_rect_command(rect, ink, 0.0)));
    }
}

/// `r` の破線の輪郭 (上下は破線、左右は実線) を、`within` に見えている分だけ `push` へ渡す。
pub(super) fn dashed_outline(r: Rect, within: Rect, mut push: impl FnMut(Rect)) {
    let Some(shown) = clip_to(r, within) else { return };
    let mut line = |rect: Rect| {
        if let Some(rect) = clip_to(rect, within) {
            push(rect);
        }
    };
    for y in [r.y, r.y + r.h - 1.0] {
        // 画面の外の分は作らない。破線の位置は頭から数えるので、スクロールしても流れない。
        let mut x = r.x + ((shown.x - r.x) / (DASH.0 + DASH.1)).floor() * (DASH.0 + DASH.1);
        while x < shown.x + shown.w {
            line(Rect { x, y, w: DASH.0.min(r.x + r.w - x), h: 1.0 });
            x += DASH.0 + DASH.1;
        }
    }
    for x in [r.x, r.x + r.w - 1.0] {
        line(Rect { x, y: r.y, w: 1.0, h: r.h });
    }
}

/// トラック 1 本の、クリップの境目とノートの入らない所 (曲の拍、画面に掛かる分)。
#[derive(Clone, Debug, Default)]
pub(super) struct Edges {
    lines: Vec<f64>,
    closed: Vec<(f64, f64)>,
}

impl Edges {
    /// クリップ `key` のトラックのもの。
    pub(super) fn build(app: &AppData, key: ClipKey, view: PianoRollView) -> Self {
        let song = app.cur.song_doc.song();
        let mut out = Self::default();
        let Some(track) = song.track_by_id(key.track_id).filter(|_| !song.is_session_clip(key)) else { return out };
        let end_of_view = view.start_beat + view.len_beats;
        for clip in &track.clips {
            let (start, end) = clip.song_window();
            if start > end_of_view || end < view.start_beat {
                continue;
            }
            out.lines.extend([start, end]);
            if song.clip_contents.get(&clip.content_id).is_none_or(|c| c.notes().is_none()) {
                out.closed.push((start, end));
            }
        }
        out.lines.sort_by(f64::total_cmp);
        out.lines.dedup_by(|b, a| common::model::same_beat(*a, *b));
        out
    }

    pub(super) fn draw<M: ?Sized + 'static>(
        &self,
        hctx: &mut HeavyCtx<'_, '_, M>,
        view: PianoRollView,
        grid: Rect,
        style: &PianoRollStyle,
    ) {
        let ink = hctx.palette().ink_for(style.bg);
        for &span in &self.closed {
            if let Some(r) = clip_to(span_rect(span, view, grid), grid) {
                daw_ui_core::widgets::push_muted_hatch(hctx, r, r, ink.with_alpha(0.22), 9.0, 1.0);
            }
        }
        for &beat in &self.lines {
            let x = span_rect((beat, beat), view, grid).x - EDGE_W * 0.5;
            if let Some(r) = clip_to(Rect { x, y: grid.y, w: EDGE_W, h: grid.h }, grid) {
                hctx.push_rect(note_rect_command(r, ink.with_alpha(0.55), 0.0));
            }
        }
    }
}

/// 拍の区間の、グリッドの縦いっぱいの矩形 (横はグリッドの外も含む)。
pub(super) fn span_rect((start, end): (f64, f64), view: PianoRollView, grid: Rect) -> Rect {
    let px = f64::from(grid.w) / view.len_beats.max(1e-6);
    #[allow(clippy::cast_possible_truncation)]
    let x = |beat: f64| grid.x + ((beat - view.start_beat) * px) as f32;
    Rect { x: x(start), y: grid.y, w: x(end) - x(start), h: grid.h }
}
