//! 走行中セルの再生位置の見せ方 (下端の溝 + 伸びるバー + セルを横切る縦線)。ランチャー帯 (`parts::push_progress`)
//! と Mixer の格子 (`view::mixer_launcher`) が **この 1 本**で形と色を決める (面ごとに書くと、片方だけ見えにくくなる)。

use daw_ui_core::theme::Palette;
use daw_ui_renderer::{Color, Rect};

use super::{PLAYHEAD_W, PROGRESS_BAR_H};

pub(crate) struct ProgressShapes {
    pub groove: Rect,
    pub groove_color: Color,
    pub bar: Rect,
    /// 伸びるバーと縦線の色。
    pub color: Color,
    pub playhead: Rect,
}

/// `cell` = セルの矩形、`fill` = セルの塗り、`t` = 進捗 (0..1)。セルが小さすぎれば `None`。
///
/// 溝はチップ、伸びる側は再生の意味色を **チップから導いた明度**に寄せる (`adapt_on` は色相を保つので緑のまま、
/// コントラストだけが上がる)。**セルを横切る縦線 (プレイヘッド)** は、下端の細いバーだけだと「いまセルのどこを
/// 鳴らしているか」がひと目で分からないため (アレンジのレーンには縦線が出るのに、セルだけ出ないのは非対称)。
/// 色は実塗り色から寄せるので、どの塗りの上でもコントラストが立つ (`feedback_ui_indicator_contrast_on_variable_bg`)。
#[must_use]
pub(crate) fn progress_shapes(p: &Palette, cell: Rect, fill: Color, t: f32) -> Option<ProgressShapes> {
    let ind = super::parts::indicator_on(p, fill);
    let groove = Rect {
        x: cell.x + 1.0,
        y: cell.y + cell.h - PROGRESS_BAR_H - 1.0,
        w: (cell.w - 2.0).max(1.0),
        h: PROGRESS_BAR_H,
    };
    if groove.w <= 1.0 || groove.h <= 0.0 {
        return None;
    }
    let t = t.clamp(0.0, 1.0);
    let x = cell.x + (cell.w * t).clamp(0.0, (cell.w - PLAYHEAD_W).max(0.0));
    Some(ProgressShapes {
        groove,
        groove_color: ind.chip,
        bar: Rect { w: (groove.w * t).max(1.0), ..groove },
        color: p.adapt_on(ind.eff_bg, p.meter_green),
        playhead: Rect { x, y: cell.y + 1.0, w: PLAYHEAD_W, h: (cell.h - 2.0).max(1.0) },
    })
}
