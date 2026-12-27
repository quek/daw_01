//! アルゴリズム (4 つのオペレーターのつなぎ方) の図と、OP の行の左端に引く配線。
//!
//! つなぎ方は `common::fm4::{MODULATORS, CARRIERS}` から描く (音を出す側と同じ表)。

use std::hash::Hash;
use std::sync::Arc;

use common::fm4::{self, ALGORITHMS, CARRIERS, MODULATORS, OPS};
use daw_ui_core::{Edit, Ui, WidgetId};
use daw_ui_renderer::{Color, LineBatch, LineSegment, Rect, RectCommand};

use super::{Panel, env_color};
use super::layout::column;
use crate::app::AppData;
use crate::view::native_device::plugin_param_event;

/// 図の中のオペレーターの位置: (横 0..=1、下からの段)。一番下の段が音に出る。
const PLACES: [[(f32, u8); OPS]; ALGORITHMS] = [
    [(0.5, 0), (0.5, 1), (0.5, 2), (0.5, 3)],
    [(0.5, 0), (0.5, 1), (0.25, 2), (0.75, 2)],
    [(0.5, 0), (0.25, 1), (0.25, 2), (0.75, 1)],
    [(0.5, 0), (0.25, 1), (0.75, 1), (0.75, 2)],
    [(0.25, 0), (0.25, 1), (0.75, 0), (0.75, 1)],
    [(0.17, 0), (0.5, 0), (0.83, 0), (0.5, 1)],
    [(0.17, 0), (0.5, 0), (0.83, 0), (0.83, 1)],
    [(0.125, 0), (0.375, 0), (0.625, 0), (0.875, 0)],
];
/// 図の間。
const CELL_GAP: f32 = 2.0;
/// 番号を書ける節の大きさ (これより小さければ色だけで見分ける)。
const NUMBERED_NODE: f32 = 12.0;

/// 行の左端の OP の丸の半径。
const BADGE_R: f32 = 8.0;
/// 丸の中心と、行を飛び越す配線の、行の左端からの x。
const BADGE_X: f32 = 17.0;
const BUS_X: f32 = 4.0;
/// 行の左端の役割 (「音」「変調」) の x。
const ROLE_X: f32 = 31.0;
const ROLE_FONT: f32 = 10.0;

fn modulates(algorithm: usize, from: usize, to: usize) -> bool {
    MODULATORS[algorithm][to] & (1 << from) != 0
}

fn is_carrier(algorithm: usize, op: usize) -> bool {
    CARRIERS[algorithm] & (1 << op) != 0
}

/// 節: 音に出るなら塗り、変調するだけなら枠。
pub(super) fn node(ui: &mut Ui<'_, AppData>, at: (f32, f32), r: f32, color: Color, filled: bool) {
    disc(ui, at, r, if filled { color } else { Color::TRANSPARENT }, color, 1.5);
}

pub(super) fn disc(ui: &mut Ui<'_, AppData>, (x, y): (f32, f32), r: f32, fill: Color, border: Color, border_width: f32) {
    ui.push_rect(RectCommand {
        rect: Rect { x: x - r, y: y - r, w: r * 2.0, h: r * 2.0 },
        fill,
        border,
        border_width,
        radius: [r; 4],
        clip_rect: None,
    });
}

fn lines(points: &[(f32, f32)], color: Color, out: &mut Vec<LineSegment>) {
    out.extend(points.windows(2).map(|p| LineSegment { a: p[0].into(), b: p[1].into(), color }));
}

/// 8 つの図を横に並べる。クリックで選ぶ。
pub(super) fn draw_picker(app: &AppData, ui: &mut Ui<'_, AppData>, panel: &Panel<'_>, area: Rect) {
    let p = &app.theme.core;
    // ◉ (変調の待受) 中は値を動かさない。
    let locked = ui.has_open_popups() || app.cur.peph.armed_mod_source.is_some();
    let current = panel.algorithm();
    let cells: [Rect; ALGORITHMS] = std::array::from_fn(|i| {
        let col = column(area, i, ALGORITHMS);
        Rect { x: col.x + CELL_GAP * 0.5, w: col.w - CELL_GAP, ..col }
    });
    for (i, cell) in cells.into_iter().enumerate() {
        let selected = i == current;
        let inside = !locked && super::pointer_over(ui, cell);
        ui.push_rect(RectCommand {
            rect: cell,
            fill: if inside && ui.hovers(cell) { p.inset_bg_hover } else { p.inset_bg },
            border: if selected { p.accent_line_on(p.inset_bg) } else { p.border },
            border_width: if selected { 2.0 } else { 1.0 },
            radius: [3.0; 4],
            clip_rect: None,
        });
        if ui.primary_click(WidgetId::ROOT.child(panel.wid("algorithm", i)), inside).clicked && !selected {
            let device_id = panel.device_id;
            ui.push_edit(Edit::mutate(move |app: &mut AppData| {
                app.handle_event(plugin_param_event(device_id, fm4::ALGORITHM, (i + 1) as f32));
            }));
        }
    }
    draw_diagrams(app, ui, panel, &cells);
}

/// 全部の図の中身。描画の束が割れないよう、線 → 節 → 番号の順にまとめて積む。
fn draw_diagrams(app: &AppData, ui: &mut Ui<'_, AppData>, panel: &Panel<'_>, cells: &[Rect; ALGORITHMS]) {
    // 一番高い図 (4 段) が収まる送りに、全部の図を揃える。
    let pitch = (cells[0].h - 4.0) / 4.0;
    let r = (pitch * 0.36).min(cells[0].w * 0.11);
    let at = |algorithm: usize, op: usize| {
        let (cell, (x, level)) = (cells[algorithm], PLACES[algorithm][op]);
        (cell.x + 3.0 + x * (cell.w - 6.0), cell.y + cell.h - 2.0 - (f32::from(level) + 0.5) * pitch)
    };
    let current = panel.algorithm();
    let color = |algorithm: usize, op: usize| env_color(app, op, if algorithm == current { 1.0 } else { 0.6 });
    let mut segments = Vec::with_capacity(ALGORITHMS * OPS);
    for algorithm in 0..ALGORITHMS {
        for to in 0..OPS {
            for from in (0..OPS).filter(|&from| modulates(algorithm, from, to)) {
                let (a, b) = (at(algorithm, from), at(algorithm, to));
                let len = (b.0 - a.0).hypot(b.1 - a.1).max(1.0);
                let step = ((b.0 - a.0) / len * r, (b.1 - a.1) / len * r);
                lines(&[(a.0 + step.0, a.1 + step.1), (b.0 - step.0, b.1 - step.1)], color(algorithm, from), &mut segments);
            }
        }
    }
    ui.push_lines(LineBatch { segments: Arc::from(segments), line_width_px: 1.5, clip_rect: None });
    let nodes = || (0..ALGORITHMS).flat_map(|algorithm| (0..OPS).map(move |op| (algorithm, op)));
    for (algorithm, op) in nodes() {
        node(ui, at(algorithm, op), r, color(algorithm, op), is_carrier(algorithm, op));
    }
    if r * 2.0 >= NUMBERED_NODE {
        for (algorithm, op) in nodes() {
            number(app, ui, panel.wid("node", (algorithm, op)), op, at(algorithm, op), 9.0, is_carrier(algorithm, op));
        }
    }
}

fn number(app: &AppData, ui: &mut Ui<'_, AppData>, id: impl Hash, op: usize, (x, y): (f32, f32), font: f32, filled: bool) {
    let text = ["1", "2", "3", "4"][op];
    let ink = if filled { app.theme.core.ink_for(env_color(app, op, 1.0)) } else { app.theme.core.text };
    let w = ui.measure_text(text, font);
    ui.label_at(id, text, x - w * 0.5, y - font * 0.6, font, ink);
}

/// OP の行の左端 `heads` (添字 = オペレーター、OP4 が一番上) に、番号・役割・配線を描く。変調は必ず上の行から
/// 下の行へ流れる。`hidden_marks` の OP には、画面に出ていない値が動いている印を付ける。
pub(super) fn draw_wiring(app: &AppData, ui: &mut Ui<'_, AppData>, panel: &Panel<'_>, heads: &[Rect; OPS], hidden_marks: [bool; OPS]) {
    let algorithm = panel.algorithm();
    let at = |op: usize| (heads[op].x + BADGE_X, heads[op].y + heads[op].h * 0.5);
    let mut segments = Vec::with_capacity(32);
    for to in 0..OPS {
        for from in (0..OPS).filter(|&from| modulates(algorithm, from, to)) {
            // 鳴っている間は、いま効いている強さで明るくする。
            let color = env_color(app, from, super::sound::strength(panel, from).map_or(1.0, |s| 0.25 + 0.75 * s));
            let ((ax, ay), (bx, by)) = (at(from), at(to));
            if from == to + 1 {
                let tip = by - BADGE_R - 1.0;
                lines(&[(ax, ay + BADGE_R), (bx, tip)], color, &mut segments);
                lines(&[(bx - 3.0, tip - 4.0), (bx, tip), (bx + 3.0, tip - 4.0)], color, &mut segments);
            } else {
                // 間の行を飛び越す配線は左の縁を通す (どのアルゴリズムでも元は 1 つなので重ならない)。
                let bus = bx - BADGE_X + BUS_X;
                let tip = bx - BADGE_R - 1.0;
                lines(&[(ax - BADGE_R, ay), (bus, ay), (bus, by), (tip, by)], color, &mut segments);
                lines(&[(tip - 3.0, by - 3.0), (tip, by), (tip - 3.0, by + 3.0)], color, &mut segments);
            }
        }
    }
    // OP4 が自分を変調する輪。効いていなければ薄く。
    let (x, y) = at(OPS - 1);
    let color = env_color(app, OPS - 1, if panel.value(fm4::FEEDBACK) > 0.0 { 1.0 } else { 0.3 });
    let (side, top) = (x + BADGE_R + 4.0, y - BADGE_R - 5.0);
    lines(&[(x + BADGE_R, y - 1.0), (side, y - 1.0), (side, top), (x, top), (x, y - BADGE_R)], color, &mut segments);
    ui.push_lines(LineBatch { segments: Arc::from(segments), line_width_px: 1.5, clip_rect: None });

    for (op, head) in heads.iter().enumerate() {
        if let Some(s) = super::sound::strength(panel, op).filter(|s| *s > 0.0) {
            node(ui, at(op), BADGE_R + 4.0 * s, env_color(app, op, 0.45 * s), true);
        }
        node(ui, at(op), BADGE_R, env_color(app, op, 1.0), is_carrier(algorithm, op));
        if hidden_marks[op] {
            super::hidden_mark(app, ui, (head.x + ROLE_X + 3.0, at(op).1 + 11.0));
        }
    }
    for (op, head) in heads.iter().enumerate() {
        let filled = is_carrier(algorithm, op);
        number(app, ui, panel.wid("op_number", op), op, at(op), 11.0, filled);
        let role = if filled { "音" } else { "変調" };
        let y = at(op).1;
        ui.label_at(panel.wid("op_role", op), role, head.x + ROLE_X, y - ROLE_FONT * 0.6, ROLE_FONT, app.theme.core.text_dim);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 図の線は必ず上の段から下の段へ向き、音に出る OP は一番下に並ぶ。
    #[test]
    fn diagrams_flow_downwards_and_put_carriers_at_the_bottom() {
        for (algorithm, places) in PLACES.iter().enumerate() {
            for to in 0..OPS {
                assert_eq!(is_carrier(algorithm, to), places[to].1 == 0, "algorithm {} OP{}", algorithm + 1, to + 1);
                for from in (0..OPS).filter(|&from| modulates(algorithm, from, to)) {
                    assert_eq!(places[from].1, places[to].1 + 1, "algorithm {}: OP{} → OP{}", algorithm + 1, from + 1, to + 1);
                }
            }
        }
    }

    /// 行を飛び越す配線の元は 1 つだけ (左の縁の 1 本で足りる)。
    #[test]
    fn at_most_one_operator_skips_over_rows() {
        for algorithm in 0..ALGORITHMS {
            let sources = (0..OPS).filter(|&from| (0..OPS).any(|to| from != to + 1 && modulates(algorithm, from, to))).count();
            assert!(sources <= 1, "algorithm {}", algorithm + 1);
        }
    }
}
