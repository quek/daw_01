//! Auto Filter の画面の寸法。描画と Rack の行高 ([`compact_height`]) が同じ定数を読む。
//!
//! LFO / エンベロープ / サイドチェインの組は、Rack の Par と浮かぶ画面で同じ描き方をする ([`Block`])。違うのは置く所だけ。

use daw_ui_renderer::Rect;

use crate::view::fm4::layout::Stack;
use crate::view::track_inspector::native_panel::layout::{BAR_H, CELL, HEAD, PAD, ROW_GAP as GAP, SECTION_H};

/// つまみの列数 (LFO は 6 列全部を使う)。
pub const COLUMNS: usize = 6;
/// 見出しつきのつまみ 1 段。
const KNOBS: f32 = HEAD + CELL;
/// LFO / エンベロープの組: 欄 (見出しつき) とつまみの 2 段。
const BLOCK_H: f32 = HEAD + BAR_H + GAP + KNOBS;

const COMPACT_GRAPH_H: f32 = 96.0;
const LARGE_GRAPH_H: f32 = 190.0;
const LARGE_PAD: f32 = 12.0;
const LARGE_GAP: f32 = 20.0;
/// 浮かぶ画面の左右の組の幅。
const LARGE_SIDE: f32 = 57.0 * COLUMNS as f32;

/// 2 段の組: 上に欄、下につまみ。
#[derive(Clone, Copy)]
pub struct Block {
    /// 欄の見出しの上端。
    pub heads_y: f32,
    /// 欄を並べる帯。
    pub fields: Rect,
    /// つまみ (見出しつき) を並べる帯。
    pub knobs: Rect,
}

impl Block {
    fn new(area: Rect) -> Self {
        let fields = Rect { y: area.y + HEAD, h: BAR_H, ..area };
        Self { heads_y: area.y, fields, knobs: Rect { y: fields.y + BAR_H + GAP, h: KNOBS, ..area } }
    }
}

/// サイドチェインの組。
#[derive(Clone, Copy)]
pub struct Sidechain {
    pub fields: Rect,
    pub knobs: Rect,
}

/// 種類の行の欄。
pub struct Mode {
    pub kind: Rect,
    pub slopes: Rect,
    pub circuit: Rect,
    pub quality: Rect,
}

#[must_use]
pub fn mode(row: Rect) -> Mode {
    const SPACE: f32 = 6.0;
    let quality = Rect { x: row.x + row.w - 32.0, w: 32.0, ..row };
    let circuit = Rect { x: quality.x - SPACE - 56.0, w: 56.0, ..row };
    let kind = Rect { w: ((circuit.x - row.x) * 0.45).min(130.0), ..row };
    let slopes = Rect { x: kind.x + kind.w + SPACE, w: (circuit.x - SPACE - kind.x - kind.w - SPACE).min(128.0), ..row };
    Mode { kind, slopes, circuit, quality }
}

/// Rack の Par。
pub struct Compact {
    pub graph: Rect,
    pub mode: Rect,
    pub filter: Rect,
    pub tabs: Rect,
    /// 選んだほうの組 (LFO / エンベロープ)。
    pub block: Block,
    pub out_heading: Rect,
    pub out: Rect,
    pub sidechain_heading: Rect,
    pub sidechain: Sidechain,
}

/// Rack の Par の高さ。`sidechain` = サイドチェインを開いているか。
#[must_use]
pub fn compact_height(sidechain: bool) -> f32 {
    let l = compact(Rect { x: 0.0, y: 0.0, w: 0.0, h: 0.0 });
    let last = if sidechain { l.sidechain.knobs } else { l.sidechain_heading };
    last.y + last.h + PAD
}

#[must_use]
pub fn compact(panel: Rect) -> Compact {
    let mut s = Stack { x: panel.x, y: panel.y + PAD, w: panel.w };
    Compact {
        graph: s.take(COMPACT_GRAPH_H, GAP),
        mode: s.take(BAR_H, GAP),
        filter: s.take(KNOBS, GAP),
        tabs: s.take(BAR_H, GAP),
        block: Block::new(s.take(BLOCK_H, GAP)),
        out_heading: s.take(SECTION_H, 0.0),
        out: s.take(KNOBS, GAP),
        sidechain_heading: s.take(BAR_H, GAP),
        sidechain: Sidechain { fields: s.take(BAR_H, GAP), knobs: s.take(KNOBS, 0.0) },
    }
}

/// 浮かぶ画面: LFO とエンベロープを左右に並べ、サイドチェインまで一度に見せる。
pub struct Large {
    pub graph: Rect,
    pub mode: Rect,
    pub filter: Rect,
    pub out: Rect,
    pub lfo_heading: Rect,
    pub lfo: Block,
    pub envelope_heading: Rect,
    pub envelope: Block,
    pub sidechain_heading: Rect,
    pub sidechain: Sidechain,
}

/// 浮かぶ画面の中身 (タイトルバーの下) の大きさ。
#[must_use]
pub fn large_size() -> (f32, f32) {
    let w = 2.0 * LARGE_PAD + 2.0 * LARGE_SIDE + LARGE_GAP;
    let last = large(Rect { x: 0.0, y: 0.0, w, h: 0.0 }).sidechain.knobs;
    (w, last.y + last.h + LARGE_PAD)
}

#[must_use]
pub fn large(panel: Rect) -> Large {
    let mut s = Stack { x: panel.x + LARGE_PAD, y: panel.y + LARGE_PAD, w: panel.w - 2.0 * LARGE_PAD };
    let left = |r: Rect| Rect { w: LARGE_SIDE, ..r };
    let right = |r: Rect| Rect { x: r.x + LARGE_SIDE + LARGE_GAP, w: LARGE_SIDE, ..r };
    let mode = left(s.take(BAR_H, LARGE_PAD));
    let graph = s.take(LARGE_GRAPH_H, LARGE_PAD);
    let main = s.take(KNOBS, LARGE_PAD);
    let headings = s.take(SECTION_H, 0.0);
    let blocks = s.take(BLOCK_H, LARGE_PAD);
    let sidechain_heading = s.take(SECTION_H, 0.0);
    let sidechain = s.take(KNOBS, 0.0);
    Large {
        graph,
        mode,
        filter: left(main),
        out: right(main),
        lfo_heading: left(headings),
        lfo: Block::new(left(blocks)),
        envelope_heading: right(headings),
        envelope: Block::new(right(blocks)),
        sidechain_heading,
        sidechain: Sidechain {
            // つまみの並びに揃える。
            fields: Rect { y: sidechain.y + HEAD + 3.0, h: BAR_H, ..left(sidechain) },
            knobs: right(sidechain),
        },
    }
}
