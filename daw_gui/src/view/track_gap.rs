//! ファイル drop の **行の境目** (Bitwig と同じく、トラックとトラックの間に落とすと
//! そこに新しいトラックを作る)。アレンジのレーン・ランチャー帯・Mixer の格子 (列の境目) が
//! 同じ判定を共有する。

use common::model::{Song, TrackSlot};
use daw_ui_core::Ui;
use daw_ui_renderer::Rect;

use crate::app::AppData;
use crate::view::mixer_columns::{MixerColumn, MixerColumns, STRIP_GAP};
use crate::view::mixer_launcher::GridPlace;
use crate::widgets::arrangement::launcher::build::arrangement_row_key;
use crate::widgets::arrangement::{ArrangementResponse, ArrangementRowKey, ArrangementStyle};

/// 境目とみなす幅 (境目の上下それぞれ)。
const GAP_HIT_PX: f32 = 5.0;

/// 行の並び (表示順) を **トラックの帯** (= トラック行 + その下に展開している
/// オートメーションレーン行) に畳む。レーン行は親トラックの帯へ併合する。
fn fold_lane_rows(rows: impl IntoIterator<Item = (ArrangementRowKey, Rect)>) -> Vec<(u32, Rect)> {
    let mut out: Vec<(u32, Rect)> = Vec::new();
    for (key, r) in rows {
        match key {
            ArrangementRowKey::Track(id) => out.push((id, r)),
            ArrangementRowKey::Lane(_) => {
                if let Some((_, band)) = out.last_mut() {
                    band.h = r.y + r.h - band.y;
                }
            }
        }
    }
    out
}

/// アレンジのレーンのトラックの帯 (表示順、master 行を含む)。
///
/// 1 本の帯 = `ArrangementFrame::tops` の `tops[i]..tops[i+1]` と同じ区切り。
///
/// **`track_header_rects` は使えない** — 高さがトラック本体だけ (レーン行は別の
/// rect 群) で、しかも画面外の行が落ちている (culling)。使うと、レーンを展開した行の
/// 上でゴーストと別の行に着地したり、最下段のレーンの上で「行の無い余白」と誤判定して
/// 勝手にトラックが増えたりする。ここは culling 前の `resp.rows` から組むので、
/// 画面外の行が着地先になったクリップも落ちない。
pub(crate) fn track_bands(app: &AppData, resp: &ArrangementResponse) -> Vec<(u32, Rect)> {
    let origin = resp.lanes_rect.y - app.cur.view.look.arrange_track_top;
    fold_lane_rows(resp.rows.iter().map(|row| {
        let r = Rect {
            x: resp.lanes_rect.x,
            y: origin + row.content_top,
            w: resp.lanes_rect.w,
            h: row.height,
        };
        (row.key, r)
    }))
}

/// `y` が行の境目 (±[`GAP_HIT_PX`]) に乗っていれば、そこに作る新トラックの位置と境目の y。
///
/// 階層は **境目のすぐ下のトラック** と同じ (グループとその最初の子の間ならグループの中、
/// 最後の子と次の最上位トラックの間ならグループの外)。一番下の帯の下端は下にトラックが
/// 無いので、上のトラックと同じ階層。master 行など `song` に居ない行の上端は境目にしない。
///
/// `area` (帯が描かれる面) の上端 / 下端に一致する辺は境目にしない — 帯はスクロールで
/// そこへ切られているだけで、本当の行の境目ではない。
fn gap_at_y(song: &Song, bands: &[(u32, Rect)], area: Rect, y: f32) -> Option<(TrackSlot, f32)> {
    let is_track = |id: u32| song.track_by_id(id).is_some();
    let inside = |edge: f32| edge > area.y + 0.5 && edge < area.y + area.h - 0.5;
    let hit = |edge: f32| inside(edge) && (y - edge).abs() <= GAP_HIT_PX;
    if let Some(&(id, r)) = bands.iter().find(|&&(id, r)| hit(r.y) && is_track(id)) {
        return Some((TrackSlot::Before(id), r.y));
    }
    let &(id, r) = bands.last()?;
    let bottom = r.y + r.h;
    (hit(bottom) && is_track(id)).then_some((TrackSlot::After(id), bottom))
}

/// アレンジのレーン上の境目。
pub(crate) fn arrange_gap_at(app: &AppData, resp: &ArrangementResponse, y: f32) -> Option<(TrackSlot, f32)> {
    gap_at_y(app.cur.song_doc.song(), &track_bands(app, resp), resp.lanes_rect, y)
}

/// ランチャー帯の格子の、トラックの帯。
pub(crate) fn launcher_bands(resp: &ArrangementResponse) -> Vec<(u32, Rect)> {
    fold_lane_rows(resp.launcher.row_bands.iter().copied())
}

/// ランチャー帯の格子上の境目 (帯は格子でクリップ済みの `row_bands`)。
pub(crate) fn launcher_gap_at(app: &AppData, resp: &ArrangementResponse, y: f32) -> Option<(TrackSlot, f32)> {
    gap_at_y(app.cur.song_doc.song(), &launcher_bands(resp), resp.launcher.grid_rect, y)
}

/// Mixer の格子の、トラックの列と列の境目と、その画面 x。列の並びを縦横入れ替えて同じ判定に通す (レーンの列は持ち主の
/// トラックの帯に入る)。1 本目の左は、横スクロールで切れていなければ境目。
pub(crate) fn mixer_gap_at(app: &AppData, columns: &MixerColumns, place: GridPlace, x: f32) -> Option<(TrackSlot, f32)> {
    let band = |c: &MixerColumn| {
        let r = Rect { x: 0.0, y: place.origin_x + c.x - STRIP_GAP * 0.5, w: 1.0, h: c.w + STRIP_GAP };
        (arrangement_row_key(c.row), r)
    };
    let bands = fold_lane_rows(columns.scrolled.iter().map(band));
    let cut = place.origin_x < place.grid.x - 0.5;
    let left = if cut { place.grid.x } else { place.grid.x - GAP_HIT_PX };
    let area = Rect { x: 0.0, y: left, w: 1.0, h: place.grid.x + place.grid.w - left };
    gap_at_y(app.cur.song_doc.song(), &bands, area, x)
}

/// ファイル / サンプラー / MIDI Capture を運んでいる境目に横線を出す (落とすとそこに新しい
/// トラックができる合図)。3 つとも着地は `file_drop_target` で解くので、合図も揃える。
/// ランチャー帯の上なら帯の格子の幅、レーンの上ならレーンの幅で引く。見た目はトラックの
/// 並べ替え / タブ間の持ち込みの挿入線と同じ (`ArrangementStyle::reorder_drop_indicator`)。
pub(crate) fn draw_drop_gap(app: &AppData, ui: &mut Ui<'_, AppData>, resp: &ArrangementResponse) {
    let capture_drag = crate::view::session_drop::is_capture_drag(ui);
    let pos = ui.file_hover_pos().or_else(|| ui.pointer().pos.filter(|_| capture_drag));
    let Some((x, y)) = pos else { return };
    let pane = resp.launcher.pane_rect;
    let (gap, span) = if pane.w > 0.0 && pane.contains(x, y) {
        let grid = resp.launcher.grid_rect;
        (grid.contains(x, y).then(|| launcher_gap_at(app, resp, y)).flatten(), grid)
    } else if resp.lanes_rect.contains(x, y) {
        (arrange_gap_at(app, resp, y), resp.lanes_rect)
    } else {
        return;
    };
    let Some((_, gy)) = gap else { return };
    let style = ArrangementStyle::from_theme(&app.theme);
    let h = style.reorder_drop_indicator_h;
    ui.panel(
        "file_drop_gap_line",
        Rect { x: span.x, y: gy - h * 0.5, w: span.w, h },
        style.reorder_drop_indicator,
        0.0,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::model::Track;

    fn rect(y: f32, h: f32) -> Rect {
        Rect { x: 0.0, y, w: 100.0, h }
    }

    /// master (帯の先頭) / 1 (グループ) / 2 (1 の子、レーン 1 本を展開) / 3 (最上位)。
    /// 帯は 20px ずつ、2 だけレーンぶん 40px。
    fn fixture() -> (Song, Vec<(u32, Rect)>) {
        let song = Song {
            tracks: vec![
                Track { id: 1, ..Track::default() },
                Track { id: 2, parent_group_id: Some(1), ..Track::default() },
                Track { id: 3, ..Track::default() },
            ],
            ..Song::default()
        };
        let bands = fold_lane_rows([
            (ArrangementRowKey::Track(u32::MAX), rect(0.0, 20.0)),
            (ArrangementRowKey::Track(1), rect(20.0, 20.0)),
            (ArrangementRowKey::Track(2), rect(40.0, 20.0)),
            (ArrangementRowKey::Lane(common::model::AutomationLaneKey { track: 2, lane: 1 }), rect(60.0, 20.0)),
            (ArrangementRowKey::Track(3), rect(80.0, 20.0)),
        ]);
        (song, bands)
    }

    #[test]
    fn 境目はすぐ下のトラックの直上_一番下は上のトラックの直下() {
        let (song, bands) = fixture();
        let area = rect(0.0, 200.0);
        let gap = |y| gap_at_y(&song, &bands, area, y);
        assert_eq!(gap(21.0), Some((TrackSlot::Before(1), 20.0)));
        assert_eq!(gap(37.0), Some((TrackSlot::Before(2), 40.0)));
        // レーン行の上端 (トラックとそのレーンの間) は境目ではない。
        assert_eq!(gap(60.0), None);
        assert_eq!(gap(84.0), Some((TrackSlot::Before(3), 80.0)));
        assert_eq!(gap(103.0), Some((TrackSlot::After(3), 100.0)));
        // 行の中ほど / 境目の外。
        assert_eq!(gap(30.0), None);
        assert_eq!(gap(106.0), None);
    }

    /// 面の上端で切られた帯の辺は境目にしない (スクロールで切れているだけ)。
    #[test]
    fn 面の端で切られた辺は境目にしない() {
        let (song, bands) = fixture();
        assert_eq!(gap_at_y(&song, &bands, rect(20.0, 80.0), 21.0), None);
        assert_eq!(gap_at_y(&song, &bands, rect(20.0, 80.0), 99.0), None);
    }
}
