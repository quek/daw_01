//! FM シンセの画面の寸法。描画と Rack の行高 ([`COMPACT_H`]) が同じ定数を読む。

use daw_ui_renderer::Rect;

use crate::view::track_inspector::native_panel::layout::{CELL, HEAD, KNOB, KNOB_GAP, NUM_H, NUM_W, PAD, ROW_GAP as GAP, SECTION_H};

/// 横に並べたセル (左につまみ、右に見出しと数値欄)。
pub const SIDE_CELL_H: f32 = HEAD - 2.0 + NUM_H;
/// 見出しの高さ。
pub const HEADING: f32 = HEAD;
/// Rack の Par: アルゴリズムの図の高さ、OP 1 行の送り、エンベロープの高さ。
const COMPACT_ALG_H: f32 = 44.0;
const COMPACT_ROW: f32 = CELL + 2.0;
const COMPACT_ENV_H: f32 = 88.0;
/// フィルターの行 (見出しが OP の行と違うので、行の中に持つ)。
const COMPACT_FILTER_H: f32 = HEAD + CELL + 4.0;
/// 音色の帯の高さ。
const PRESET_H: f32 = 24.0;
/// OP の行の列数 (OP / Ratio / Fine / Detune / Level / Vel)。
pub const OP_COLUMNS: usize = 6;

/// Rack の Par の配置。
pub struct Compact {
    pub preset: Rect,
    pub algorithms: Rect,
    pub globals: Rect,
    pub heads: Rect,
    /// OP の行の背景 (添字 = オペレーター。画面では OP4 が一番上 = 変調が上から下へ流れる)。
    pub ops: [Rect; 4],
    /// OP の行のセルを並べる帯。
    pub cells: [Rect; 4],
    /// フィルターの行の背景と、そのセルを並べる帯。
    pub filter: Rect,
    pub filter_cells: Rect,
    pub env_head: Rect,
    pub envelope: Rect,
    pub adsr: Rect,
}

/// Rack の Par の高さ (幅に依らない)。
pub const COMPACT_H: f32 = PAD
    + PRESET_H
    + GAP
    + COMPACT_ALG_H
    + GAP
    + SIDE_CELL_H
    + PAD
    + HEAD
    + 4.0 * COMPACT_ROW
    + GAP
    + COMPACT_FILTER_H
    + GAP
    + SECTION_H
    + COMPACT_ENV_H
    + GAP
    + SIDE_CELL_H
    + PAD;

/// 上から順に矩形を切り出す。
pub(crate) struct Stack {
    pub x: f32,
    pub y: f32,
    pub w: f32,
}

impl Stack {
    pub fn take(&mut self, h: f32, gap: f32) -> Rect {
        let r = Rect { x: self.x, y: self.y, w: self.w, h };
        self.y += h + gap;
        r
    }
}

/// OP4 を一番上にした 4 行 (添字 = オペレーター)。
fn op_rows(s: &mut Stack, h: f32) -> [Rect; 4] {
    let mut rows = [s.take(h, 0.0), s.take(h, 0.0), s.take(h, 0.0), s.take(h, 0.0)];
    rows.reverse();
    rows
}

#[must_use]
pub fn compact(panel: Rect) -> Compact {
    let mut s = Stack { x: panel.x, y: panel.y + PAD, w: panel.w };
    let preset = s.take(PRESET_H, GAP);
    let algorithms = s.take(COMPACT_ALG_H, GAP);
    let globals = s.take(SIDE_CELL_H, PAD);
    let heads = s.take(HEAD, 0.0);
    let ops = op_rows(&mut s, COMPACT_ROW);
    s.y += GAP;
    let filter = s.take(COMPACT_FILTER_H, GAP);
    Compact {
        preset,
        algorithms,
        globals,
        heads,
        ops,
        cells: ops.map(|r| Rect { y: r.y + (COMPACT_ROW - CELL) * 0.5, h: CELL, ..r }),
        filter,
        filter_cells: Rect { y: filter.y + HEAD + 2.0, h: CELL, ..filter },
        env_head: s.take(SECTION_H, 0.0),
        envelope: s.take(COMPACT_ENV_H, GAP),
        adsr: s.take(SIDE_CELL_H, 0.0),
    }
}

/// フィルターの行の左端の列 `col` (つまみのセルと同じ高さ) に縦に並べる、種類と傾きの欄。
#[must_use]
pub fn filter_mode(col: Rect) -> (Rect, Rect) {
    const H: f32 = 18.0;
    let kind = Rect { x: col.x + 1.0, w: col.w - 3.0, h: H, ..col };
    (kind, Rect { y: col.y + col.h - H, ..kind })
}

// ---- 浮かぶ画面: OP とフィルターで 1 段ずつ、つまみ・エンベロープ・ADSR を横に並べて全部見せる ----

const LARGE_ALG_H: f32 = 72.0;
const LARGE_ALG_W: f32 = 500.0;
const LARGE_ROW: f32 = 88.0;
const LARGE_COL: f32 = 57.0;
const LARGE_HEAD_W: f32 = 58.0;
const LARGE_ENV_W: f32 = 270.0;
const LARGE_PAD: f32 = 12.0;

/// 浮かぶ画面の中身 (タイトルバーの下) の大きさ。
pub const LARGE_W: f32 = 2.0 * LARGE_PAD + LARGE_HEAD_W + 9.0 * LARGE_COL + 2.0 * LARGE_PAD + LARGE_ENV_W;
pub const LARGE_H: f32 = LARGE_PAD + PRESET_H + LARGE_PAD + LARGE_ALG_H + LARGE_PAD + HEAD + 5.0 * LARGE_ROW + PAD;

/// 浮かぶ画面の 1 段 (OP かフィルター)。
pub struct LargeRow {
    pub row: Rect,
    pub head: Rect,
    /// フィルターの種類と傾きの列 ([`filter_mode`])。
    pub mode: Rect,
    /// OP は Ratio / Fine / Detune / Level / Vel、フィルターは Cutoff / Reso / Env / Key / Vel。
    pub tone: Rect,
    pub envelope: Rect,
    /// Attack / Decay / Sustain / Release。
    pub adsr: Rect,
}

pub struct Large {
    pub preset: Rect,
    pub algorithms: Rect,
    /// 全体のつまみのセルを並べる帯と、その見出しの上端。
    pub globals: Rect,
    pub globals_head_y: f32,
    pub heads_y: f32,
    pub ops: [LargeRow; 4],
    pub filter: LargeRow,
}

#[must_use]
pub fn large(panel: Rect) -> Large {
    let mut s = Stack { x: panel.x + LARGE_PAD, y: panel.y + LARGE_PAD, w: panel.w - 2.0 * LARGE_PAD };
    let preset = Rect { w: LARGE_ALG_W, ..s.take(PRESET_H, LARGE_PAD) };
    let top = s.take(LARGE_ALG_H, LARGE_PAD);
    let heads_y = s.take(HEAD, 0.0).y;
    let rows = |row: Rect| {
        let cells_y = row.y + (row.h - CELL) * 0.5;
        let tone = Rect { x: row.x + LARGE_HEAD_W, y: cells_y, w: 5.0 * LARGE_COL, h: CELL };
        let envelope = Rect { x: tone.x + tone.w + LARGE_PAD, y: row.y + 4.0, w: LARGE_ENV_W, h: row.h - 8.0 };
        let adsr = Rect { x: envelope.x + envelope.w + LARGE_PAD, y: cells_y, w: 4.0 * LARGE_COL, h: CELL };
        LargeRow { head: Rect { w: LARGE_HEAD_W, ..row }, mode: Rect { x: row.x, w: LARGE_HEAD_W, ..tone }, row, tone, envelope, adsr }
    };
    let ops = op_rows(&mut s, LARGE_ROW).map(rows);
    let filter = rows(s.take(LARGE_ROW, 0.0));
    let globals_x = top.x + LARGE_ALG_W + LARGE_PAD;
    Large {
        preset,
        algorithms: Rect { w: LARGE_ALG_W, ..top },
        globals: Rect { x: globals_x, y: top.y + 22.0, w: top.x + top.w - globals_x, h: CELL },
        globals_head_y: top.y + 6.0,
        heads_y,
        ops,
        filter,
    }
}

/// 音色の帯: 名前 (押すと一覧)、前 / 次、保存。
pub struct PresetCells {
    pub name: Rect,
    pub prev: Rect,
    pub next: Rect,
    pub save: Rect,
}

#[must_use]
pub fn preset_cells(bar: Rect) -> PresetCells {
    let save = Rect { x: bar.x + bar.w - 44.0, w: 44.0, ..bar };
    let next = Rect { x: save.x - GAP - 26.0, w: 26.0, ..bar };
    let prev = Rect { x: next.x - 2.0 - 26.0, w: 26.0, ..bar };
    PresetCells { name: Rect { w: prev.x - GAP - bar.x, ..bar }, prev, next, save }
}

/// `area` を `n` 等分した `i` 番目。
#[must_use]
pub fn column(area: Rect, i: usize, n: usize) -> Rect {
    let w = area.w / n as f32;
    Rect { x: area.x + i as f32 * w, w, ..area }
}

/// 縦のセル (つまみの下に数値欄、列の中央) の (つまみ, 数値欄)。
#[must_use]
pub fn stacked_cell(col: Rect) -> (Rect, Rect) {
    let centered = |w: f32, y: f32, h: f32| Rect { x: col.x + (col.w - w) * 0.5, y, w, h };
    // 隣の欄と必ず 1px 空ける (Parallel の奥では列が既定の欄幅より狭い)。
    (centered(KNOB, col.y, KNOB), centered(NUM_W.min(col.w - 1.0), col.y + KNOB + KNOB_GAP, NUM_H))
}

/// 横のセル (左につまみ、右に見出しと数値欄) の (つまみ, 見出し, 数値欄)。
#[must_use]
pub fn side_cell(col: Rect) -> (Rect, Rect, Rect) {
    let x = col.x + KNOB + GAP;
    let w = NUM_W.min(col.w - KNOB - GAP - 1.0);
    let label_h = SIDE_CELL_H - NUM_H;
    (
        Rect { x: col.x, y: col.y + (SIDE_CELL_H - KNOB) * 0.5, w: KNOB, h: KNOB },
        Rect { x, y: col.y, w, h: label_h },
        Rect { x, y: col.y + label_h, w, h: NUM_H },
    )
}
