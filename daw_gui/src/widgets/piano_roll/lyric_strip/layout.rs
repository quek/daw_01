//! 歌詞の帯の、行の箱と字の位置 (`docs/plan_lyric_strip.md` §3 / §5)。描画も状態も持たない。
//!
//! 拍 ([`rows_of`]、クリップごと) → 画面の x ([`place`]、並んだクリップをまとめて) の 2 段。

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use common::lyric_text::{Alignment, UnitKind};
use common::model::{Clip, MidiContent, Note, same_beat};
use daw_ui_renderer::Rect;

/// 箱の左の余白 (px)。
pub(super) const PAD: f32 = 3.0;
/// ノートに合わせた箱の右の余白 (px)。箱の幅はノートの長さで決まるので、短い行の字を落とさないよう枠の分だけ空ける。
const EDGE: f32 = 1.0;
/// ノートの足りない行どうしの間 (px)。
const GAP: f32 = 8.0;
/// 入らない・隠れている・読みを待っている印。
const MORE: &str = "…";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Look {
    Sung,
    /// 割った前の片から続く漢字と、ミュートして歌わない字。
    Dim,
    /// 歌うノートが足りない / 読みが分からない。
    Missing,
}

/// 字のかたまり。`from` は押したときにカーソルを置く本文の位置、`after` はその後ろの位置。
#[derive(Debug, Clone, PartialEq)]
struct Piece {
    /// 頭を合わせる拍 (中身の拍)。`None` = 前のかたまりに続ける。
    at: Option<f64>,
    text: String,
    from: usize,
    after: usize,
    look: Look,
    /// 選んでいるノートの字か。
    lit: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RowKind {
    Sung,
    /// 歌うノートが足りない。
    Missing,
    /// 読みの分からない漢字から先。
    Waiting,
    /// 字の余っていないノート。
    Extra,
    /// 窓の外に隠れたノートが歌う行。
    Hidden,
}

/// 1 つの行の箱 (拍は中身の拍)。
#[derive(Debug, Clone, PartialEq)]
struct Row {
    kind: RowKind,
    /// 押すと開く行の、本文の範囲。
    line: Range<usize>,
    start: f64,
    end: f64,
    pieces: Vec<Piece>,
}

/// クリップ 1 つの行。
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct ClipRows {
    rows: Vec<Row>,
    /// ノートの上に置けない行。`tail_at` から右へ詰めて並べる。
    tail: Vec<Row>,
    tail_at: f64,
    /// 歌詞の無いクリップなら、窓の頭。押すと書き始められるので、手前の行をここまでで止める。
    empty_from: Option<f64>,
}

/// 同じ中身を出しているクリップと、中身ごとに 1 回だけ作る表 (割った片が多くても、片ごとに作り直さない)。
pub(super) struct Group<'a> {
    clips: Vec<&'a Clip>,
    c: &'a MidiContent,
    notes: HashMap<u32, &'a Note>,
    /// どれかのクリップの窓に出ているノート。
    seen: HashSet<u32>,
    /// 行・かたまりごとの、歌うノート。
    sung: Vec<Vec<Vec<&'a Note>>>,
}

impl<'a> Group<'a> {
    pub(super) fn new(clips: Vec<&'a Clip>, c: &'a MidiContent, al: &Alignment) -> Self {
        let notes: HashMap<u32, &Note> = c.notes.iter().map(|n| (n.id, n)).collect();
        let shown = |n: &&Note| clips.iter().any(|o| o.window_has_onset(n.start_beat));
        let seen = c.notes.iter().filter(shown).map(|n| n.id).collect();
        let mut sung: Vec<Vec<Vec<&Note>>> = al.lines.iter().map(|l| vec![Vec::new(); l.units.len()]).collect();
        for ((line, unit), ids) in al.unit_notes() {
            sung[line][unit] = ids.iter().filter_map(|id| notes.get(id).copied()).collect();
        }
        Self { clips, c, notes, seen, sung }
    }

    /// ノート `n` の歌詞を `clip` が受け持つか。窓に出ているクリップがそれぞれ出す。どこにも出ていなければ、同じ所に並ぶ片のうち、
    /// すぐ手前で終わるものが印を出す。
    fn held(&self, clip: &Clip, n: &Note) -> bool {
        if clip.window_has_onset(n.start_beat) {
            return true;
        }
        if self.seen.contains(&n.id) {
            return false;
        }
        let pieces = || self.clips.iter().filter(|o| same_beat(o.content_origin_beat(), clip.content_origin_beat()));
        let ends_before = |c: &&&Clip| c.content_window().1 <= n.start_beat;
        let by_end = |a: &&&Clip, b: &&&Clip| a.content_window().1.total_cmp(&b.content_window().1);
        let near = pieces().filter(ends_before).max_by(by_end).or_else(|| pieces().min_by(by_end));
        near.is_some_and(|c| c.id == clip.id)
    }
}

/// クリップ `clip` (`group` の 1 つ。対応 `al`) の窓に出す行。`selected` = 選んでいるノート。
pub(super) fn rows_of(clip: &Clip, group: &Group<'_>, al: &Alignment, selected: &HashSet<u32>) -> ClipRows {
    let text = group.c.lyric_text.as_str();
    let (win_start, win_end) = clip.content_window();
    let missing = al.extra_morae.iter().filter_map(|k| al.slots.get(*k));
    // 頭の音のノートはあって、残りの音のノートが無いかたまり。
    let partly = missing.clone().find(|s| s.mora_in_unit > 0).map(|s| (s.line, s.unit));
    let tail_from = missing.clone().find(|s| s.mora_in_unit == 0).map(|s| (s.line, s.unit)).or(al.unresolved);
    let after_unit = |line: usize, unit: usize| al.unit(line, unit + 1).map_or(al.lines[line].range.end, |u| u.base.start);

    let (mut rows, mut before, mut after): (Vec<Row>, Option<Row>, Option<Row>) = (Vec::new(), None, None);
    for (li, line) in al.lines.iter().enumerate() {
        let mut row = Row { kind: RowKind::Sung, line: line.range.clone(), start: f64::INFINITY, end: f64::NEG_INFINITY, pieces: Vec::new() };
        // 前のかたまりが見えているか (記号と空白は、前の字に付いて出る)。
        let mut seen = true;
        for (ui, u) in line.units.iter().enumerate().take_while(|(ui, _)| tail_from.is_none_or(|t| (li, *ui) < t)) {
            let piece = || Piece { at: None, text: text[u.base.clone()].into(), from: u.base.start, after: after_unit(li, ui), look: Look::Sung, lit: false };
            let sung = &group.sung[li][ui];
            let Some(first) = sung.first().copied() else {
                if seen {
                    let look = row.pieces.last().map_or(Look::Sung, |p| p.look);
                    row.pieces.push(Piece { look, ..piece() });
                }
                continue;
            };
            let shown: Vec<(&Note, f64)> = sung.iter().filter_map(|n| Some((*n, clip.windowed_note_len(n)?))).collect();
            seen = !shown.is_empty();
            if !seen {
                if row.start.is_infinite() {
                    row.pieces.clear();
                }
                // 窓より後ろは、最初の 1 つだけ。
                if (after.is_none() || first.start_beat < win_start) && group.held(clip, first) {
                    let hidden = || hidden_row(line.range.clone(), u.base.start, win_start);
                    if first.start_beat < win_start {
                        before = Some(hidden());
                    } else {
                        after = Some(hidden());
                    }
                }
                continue;
            }
            let lit = shown.iter().any(|(n, _)| selected.contains(&n.id));
            let mut piece = Piece { at: Some(shown[0].0.start_beat), lit, ..piece() };
            if partly == Some((li, ui)) {
                piece.look = Look::Missing;
            } else if first.id != shown[0].0.id || clip.muted || shown.iter().all(|(n, _)| n.muted) {
                piece.look = Look::Dim;
            }
            row.start = row.start.min(shown[0].0.start_beat);
            row.end = shown.iter().map(|(n, len)| n.start_beat + len).fold(row.end, f64::max);
            row.pieces.push(piece);
        }
        if row.start.is_finite() {
            rows.push(row);
        }
    }

    let empty_from = al.lines.is_empty().then_some(win_start);
    let mut out = ClipRows { tail_at: win_end, tail: after.into_iter().collect(), empty_from, ..ClipRows::default() };
    if let Some(from) = tail_from {
        if let Some(at) = tail_beat(clip, group, al) {
            out.tail_at = at;
            out.tail.extend(tail_rows(text, al, from));
        }
    } else if !al.lines.is_empty() {
        let extra = || al.extra_notes.iter().filter_map(|id| group.notes.get(id).copied());
        let shown: Vec<(f64, f64)> = extra().filter_map(|n| Some((n.start_beat, n.start_beat + clip.windowed_note_len(n)?))).collect();
        let hidden = extra().filter(|n| !clip.window_has_onset(n.start_beat) && group.held(clip, n)).count();
        let label = match (shown.len(), hidden) {
            (0, 0) => None,
            (n, 0) => Some(format!("余り {n}")),
            (0, n) => Some(format!("余り {n} (隠れ)")),
            (n, m) => Some(format!("余り {} (隠れ {m})", n + m)),
        };
        if let Some(label) = label {
            let end = text.len();
            let line = common::lyric_lines::line_at(text, end);
            let piece = Piece { at: None, text: label, from: end, after: end, look: Look::Missing, lit: false };
            let (start, last) = shown.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(s, e), span| (s.min(span.0), e.max(span.1)));
            let row = Row { kind: RowKind::Extra, line, start, end: last, pieces: vec![piece] };
            if shown.is_empty() { out.tail.push(row) } else { rows.push(row) }
        }
    }
    for i in 1..rows.len() {
        rows[i - 1].end = rows[i - 1].end.min(rows[i].start);
    }
    out.rows = before.into_iter().chain(rows).collect();
    out
}

/// 隠れたノートが歌う行 `line` の印。
fn hidden_row(line: Range<usize>, from: usize, at: f64) -> Row {
    let piece = Piece { at: None, text: MORE.into(), from, after: from, look: Look::Dim, lit: false };
    Row { kind: RowKind::Hidden, line, start: at, end: at, pieces: vec![piece] }
}

/// 歌うノートの無い字を並べ始める拍。最後のノート (読みを待つなら、待っている最初のノート) を受け持つクリップだけに出す。
fn tail_beat(clip: &Clip, group: &Group<'_>, al: &Alignment) -> Option<f64> {
    let notes = &group.notes;
    let (win_start, win_end) = clip.content_window();
    let waiting = al.extra_notes.first().and_then(|id| notes.get(id));
    let Some(anchor) = waiting.or_else(|| notes.get(&al.pairs.last()?.0)) else { return Some(win_start) };
    if !group.held(clip, anchor) {
        return None;
    }
    if !clip.window_has_onset(anchor.start_beat) {
        return Some(if anchor.start_beat < win_start { win_start } else { win_end });
    }
    if waiting.is_some() {
        return Some(anchor.start_beat);
    }
    group.c.notes.iter().filter_map(|n| Some(n.start_beat + clip.windowed_note_len(n)?)).max_by(f64::total_cmp)
}

/// かたまり `from` から本文の終わりまで。
fn tail_rows(text: &str, al: &Alignment, from: (usize, usize)) -> Vec<Row> {
    let kind = if al.unresolved.is_some() { RowKind::Waiting } else { RowKind::Missing };
    let mut rows = Vec::new();
    for (li, line) in al.lines.iter().enumerate().skip(from.0) {
        let first = if li == from.0 { from.1 } else { 0 };
        let mut pieces: Vec<Piece> = Vec::new();
        for (ui, u) in line.units.iter().enumerate().skip(first) {
            if kind == RowKind::Waiting && (li, ui) == from {
                pieces.push(Piece { at: None, text: MORE.into(), from: u.base.start, after: u.base.start, look: Look::Missing, lit: false });
            }
            let after = line.units.get(ui + 1).map_or(line.range.end, |u| u.base.start);
            pieces.push(Piece { at: None, text: text[u.base.clone()].into(), from: u.base.start, after, look: Look::Missing, lit: false });
        }
        if line.units.iter().skip(first).any(|u| u.kind != UnitKind::Skip) {
            rows.push(Row { kind, line: line.range.clone(), start: 0.0, end: 0.0, pieces });
        }
    }
    rows
}

/// 帯の横の軸。
#[derive(Debug, Clone, Copy)]
pub(super) struct Axis {
    pub lane: Rect,
    /// 帯の左端の拍 (ピアノロールの軸)。
    pub start: f64,
    pub px_per_beat: f64,
}

impl Axis {
    #[allow(clippy::cast_possible_truncation)]
    pub(super) fn x(&self, beat: f64) -> f32 {
        self.lane.x + ((beat - self.start) * self.px_per_beat) as f32
    }

    pub(super) fn right(&self) -> f32 {
        self.lane.x + self.lane.w
    }
}

/// 画面の上の字のかたまり。
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Glyphs {
    pub x: f32,
    pub w: f32,
    pub text: String,
    pub from: usize,
    pub after: usize,
    pub look: Look,
    pub lit: bool,
}

/// 画面の上の行の箱。
#[derive(Debug, Clone, PartialEq)]
pub(super) struct LineBox {
    pub kind: RowKind,
    pub line: Range<usize>,
    pub x0: f32,
    pub x1: f32,
    pub glyphs: Vec<Glyphs>,
}

/// 並んだクリップ `clips` (曲の順。`(中身の 0 拍, 行)`) の箱。ノートの上に置けない行は、次のクリップの箱の手前までに並べる。
pub(super) fn place(clips: &[(f64, &ClipRows)], axis: Axis, measure: &mut impl FnMut(&str) -> f32) -> Vec<Vec<LineBox>> {
    let mut last = f32::NEG_INFINITY;
    let mut out: Vec<Vec<LineBox>> = Vec::with_capacity(clips.len());
    for (origin, clip) in clips {
        let mut boxes = Vec::with_capacity(clip.rows.len());
        for row in &clip.rows {
            let x0 = axis.x(origin + row.start).max(last);
            let x1 = if row.end > row.start { axis.x(origin + row.end).max(x0 + 1.0) } else { x0 + least_w(row, measure) };
            last = x1;
            let on_screen = x1 > axis.lane.x && x0 < axis.right();
            let glyphs = if on_screen { fit(row, *origin, (x0, x1), axis, measure) } else { Vec::new() };
            boxes.push(LineBox { kind: row.kind, line: row.line.clone(), x0, x1, glyphs });
        }
        out.push(boxes);
    }
    let mut limit = f32::INFINITY;
    for (i, (origin, clip)) in clips.iter().enumerate().rev() {
        let start = out[i].last().map_or(f32::NEG_INFINITY, |b| b.x1).max(axis.x(origin + clip.tail_at));
        let first = out[i].first().map(|b| b.x0);
        flow(&clip.tail, start, limit, axis, measure, &mut out[i]);
        let empty = || clip.empty_from.map(|at| axis.x(origin + at));
        limit = first.or_else(|| out[i].first().map(|b| b.x0)).or_else(empty).unwrap_or(limit);
    }
    out
}

/// 次の行と同じ拍から始まる行や、隠れた歌詞の印の箱の幅: 最初の字と、続きがあれば「…」が入るだけ。
fn least_w(row: &Row, measure: &mut impl FnMut(&str) -> f32) -> f32 {
    let more = if row.pieces.len() > 1 { measure(MORE) } else { 0.0 };
    PAD + row.pieces.first().map_or(0.0, |p| measure(&p.text)) + more + EDGE
}

/// 行 `row` の字を箱 `(x0, x1)` に置く。頭はノートの頭に。前の字と重なれば右へ、箱からはみ出せば左へずらす。どうしても入らなければ、
/// 見えている左端から詰めて、入る所まで。
fn fit(row: &Row, origin: f64, (x0, x1): (f32, f32), axis: Axis, measure: &mut impl FnMut(&str) -> f32) -> Vec<Glyphs> {
    let (left, right) = (x0 + PAD, x1 - EDGE);
    let mut x = left;
    let mut out: Vec<Glyphs> = Vec::with_capacity(row.pieces.len());
    for p in &row.pieces {
        x = p.at.map_or(x, |at| x.max(axis.x(origin + at) + PAD));
        let g = glyphs(p, x, measure);
        x += g.w;
        out.push(g);
    }
    let mut end = right;
    for g in out.iter_mut().rev() {
        g.x = g.x.min(end - g.w);
        end = g.x;
    }
    // 字の幅から決めた箱 (`least_w`) に、丸めの誤差で入らないことが無いように。
    const SLACK: f32 = 0.01;
    if end < left - SLACK {
        out = pack(&row.pieces, left.max(axis.lane.x + PAD), right + SLACK, measure).0;
    }
    out
}

fn glyphs(p: &Piece, x: f32, measure: &mut impl FnMut(&str) -> f32) -> Glyphs {
    Glyphs { x, w: measure(&p.text), text: p.text.clone(), from: p.from, after: p.after, look: p.look, lit: p.lit }
}

/// `x` から詰めて並べ、`right` に入らない分を「…」にする。返り値の 2 つ目は、入り切ったか。
fn pack(pieces: &[Piece], mut x: f32, right: f32, measure: &mut impl FnMut(&str) -> f32) -> (Vec<Glyphs>, bool) {
    let start = x;
    let mut out: Vec<Glyphs> = Vec::with_capacity(pieces.len());
    for p in pieces {
        let g = glyphs(p, x, measure);
        x += g.w;
        let over = x > right;
        out.push(g);
        if over {
            let more_w = measure(MORE);
            while out.len() > 1 && out[out.len() - 1].x + more_w > right {
                out.pop();
            }
            if let Some(cut) = out.last_mut() {
                (cut.text, cut.w, cut.after) = (MORE.into(), more_w, cut.from);
                if start + more_w > right {
                    out.clear();
                }
            }
            return (out, false);
        }
    }
    (out, true)
}

/// 行 `rows` を `x` から右へ、`limit` まで並べる。場所が無くても「…」だけは出す。
fn flow(rows: &[Row], mut x: f32, limit: f32, axis: Axis, measure: &mut impl FnMut(&str) -> f32, out: &mut Vec<LineBox>) {
    if rows.is_empty() {
        return;
    }
    let least = measure(MORE) + PAD * 2.0;
    for row in rows {
        x = x.min(limit - least);
        // 画面の右の外は、測らない。
        let (glyphs, fits) = if x < axis.right() { pack(&row.pieces, x + PAD, limit - PAD, measure) } else { (Vec::new(), true) };
        let x1 = glyphs.last().map_or(x + least, |g| g.x + g.w + PAD);
        out.push(LineBox { kind: row.kind, line: row.line.clone(), x0: x, x1, glyphs });
        if !fits {
            return;
        }
        x = x1 + GAP;
    }
}

impl LineBox {
    /// `px` を押したときの、本文でのカーソル (押した字の前。最後の字より右なら、その後ろ)。
    pub(super) fn caret(&self, px: f32, measure: &mut impl FnMut(&str) -> f32) -> usize {
        let Some(g) = self.glyphs.iter().rfind(|g| g.x <= px).or(self.glyphs.first()) else { return self.line.start };
        if g.after == g.from || px < g.x {
            return g.from;
        }
        if px >= g.x + g.w {
            return g.after;
        }
        let chars = g.text.char_indices().map(|(i, _)| i);
        let i = chars.take_while(|&i| g.x + measure(&g.text[..i]) <= px).last().unwrap_or(0);
        g.from + i
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LANE: Rect = Rect { x: 0.0, y: 0.0, w: 1000.0, h: 20.0 };
    /// 1 拍 = 40px、1 字 = 10px。
    const AXIS: Axis = Axis { lane: LANE, start: 0.0, px_per_beat: 40.0 };

    #[allow(clippy::cast_precision_loss)]
    fn width(s: &str) -> f32 {
        s.chars().count() as f32 * 10.0
    }

    /// 拍 `starts` に 1 拍ずつのノートと本文 `text`。読みは「雪」だけ知っている。
    fn content(text: &str, starts: &[f64]) -> MidiContent {
        let note = |(i, &start_beat): (usize, &f64)| Note { id: i as u32 + 1, start_beat, duration_beats: 1.0, pitch: 60, ..Note::default() };
        MidiContent {
            notes: starts.iter().enumerate().map(note).collect(),
            lyric_text: text.into(),
            lyric_readings: [("雪".to_string(), "ゆき".to_string())].into(),
            ..MidiContent::default()
        }
    }

    fn clip(id: u32, (from, to): (f64, f64)) -> Clip {
        Clip { id, start_beat: from, content_offset_beats: from, length_beats: to - from, ..Clip::default() }
    }

    /// `窓の並び` で同じ中身を出したときの、クリップごとの箱を `種類の頭 [x0..x1] 字@x …` で。
    fn boxes(c: &MidiContent, windows: &[(f64, f64)]) -> Vec<Vec<String>> {
        boxes_of(c, &windows.iter().zip(1..).map(|(w, id)| clip(id, *w)).collect::<Vec<_>>())
    }

    fn rows(clip: &Clip, all: &[&Clip], c: &MidiContent) -> ClipRows {
        let al = common::lyric_text::align(&c.lyric_text, &c.lyric_readings, &c.notes);
        rows_of(clip, &Group::new(all.to_vec(), c, &al), &al, &HashSet::new())
    }

    fn boxes_of(c: &MidiContent, clips: &[Clip]) -> Vec<Vec<String>> {
        let all: Vec<&Clip> = clips.iter().collect();
        let rows: Vec<(f64, ClipRows)> = clips.iter().map(|clip| (clip.content_origin_beat(), rows(clip, &all, c))).collect();
        let placed = place(&rows.iter().map(|(origin, r)| (*origin, r)).collect::<Vec<_>>(), AXIS, &mut width);
        let glyph = |g: &Glyphs| format!("{}{}@{}", g.text, if g.look == Look::Dim { "?" } else { "" }, g.x);
        let line = |b: &LineBox| {
            let glyphs: Vec<String> = b.glyphs.iter().map(glyph).collect();
            format!("{:?} {}..{} {}", b.kind, b.x0, b.x1, glyphs.join(" "))
        };
        placed.iter().map(|clip| clip.iter().map(line).collect()).collect()
    }

    /// 字はノートの頭に来て、休みの上は空く。行は次の行の頭で切れる。記号は前の字に付く。
    #[test]
    fn 字はノートの真上に来る() {
        let c = content("雪だ、よ\nね(ね)", &[0.0, 1.0, 2.0, 5.0, 5.5]);
        assert_eq!(boxes(&c, &[(0.0, 8.0)]), [["Sung 0..220 雪@3 だ@83 、@93 よ@203", "Sung 220..260 ね@223"]]);
    }

    /// 同じ拍の和音に別の行が掛かっても、どちらの箱も押せる幅で出る。
    #[test]
    fn 同じ拍から始まる行は横へずれる() {
        let mut c = content("あ\nい", &[1.0, 1.0]);
        c.notes[1].pitch = 50;
        assert_eq!(boxes(&c, &[(0.0, 4.0)]), [["Sung 40..54 あ@43", "Sung 54..80 い@57"]]);
        // 本物の字は 10px より広い。
        let rows = rows(&clip(1, (0.0, 4.0)), &[&clip(1, (0.0, 4.0))], &c);
        let placed = place(&[(0.0, &rows)], AXIS, &mut |s| width(s) * 1.273);
        assert_eq!(placed[0][0].glyphs[0].text, "あ");
    }

    /// 割った片は、それぞれの窓の中の字だけを出す。2 片にまたがる漢字は、続きの片では淡い。もう一方の片に出ている字の印は付けない。
    #[test]
    fn 割った片は_それぞれの窓の字だけを出す() {
        let c = content("あ雪う", &[0.0, 1.0, 2.0, 3.0]);
        assert_eq!(boxes(&c, &[(0.0, 2.0), (2.0, 4.0)]), [["Sung 0..80 あ@3 雪@43"], ["Sung 80..160 雪?@83 う@123"]]);
    }

    /// どの片の窓からも外れたノートが歌う字は、窓の端の「…」になる。
    #[test]
    fn 隠れた字は_窓の端に印が出る() {
        let c = content("あ\nい\nう", &[0.0, 1.0, 2.0]);
        assert_eq!(boxes(&c, &[(1.0, 2.0)]), [["Hidden 40..54 …?@43", "Sung 54..80 い@57", "Hidden 80..96 …?@83"]]);
    }

    /// 割った後ろの片を動かしても、字の出ている片があるので、前の片に印や赤い続きは出ない。
    #[test]
    fn 割って動かした片の字は_前の片に出ない() {
        let c = content("あ\nい\nう", &[0.0, 1.0]);
        let moved = Clip { start_beat: 5.0, ..clip(2, (1.0, 2.0)) };
        assert_eq!(boxes_of(&c, &[clip(1, (0.0, 1.0)), moved]), [vec!["Sung 0..40 あ@3"], vec!["Sung 200..240 い@203", "Missing 240..256 う@243"]]);
    }

    /// 足りない分は、最後のノートの右から続く。次のクリップの箱に当たる所で切る。出すのは、最後のノートのある片だけ。
    #[test]
    fn 足りない歌詞は_最後のノートの右に続く() {
        let c = content("あいう\nえお", &[0.0]);
        assert_eq!(boxes(&c, &[(0.0, 4.0)]), [["Sung 0..40 あ@3", "Missing 40..66 い@43 う@53", "Missing 74..100 え@77 お@87"]]);
        assert!(boxes(&c, &[(0.0, 1.0), (1.0, 4.0)])[1].is_empty());

        let next = content("か", &[0.0]);
        let (a, b) = (clip(1, (0.0, 2.0)), clip(2, (0.0, 2.0)));
        let (first, second) = (rows(&a, &[&a], &c), rows(&b, &[&b], &next));
        // 2 つ目のクリップが、足りない歌詞の途中 / すぐ後ろに来る。
        for (at, want) in [(2.0, vec!["いう", "…"]), (1.0, vec!["…"])] {
            let placed = place(&[(0.0, &first), (at, &second)], AXIS, &mut width);
            let texts: Vec<String> = placed[0][1..].iter().map(|b| b.glyphs.iter().map(|g| g.text.as_str()).collect()).collect();
            assert_eq!(texts, want, "次のクリップが {at} 拍");
            assert!(placed[0].last().unwrap().x1 <= placed[1][0].x0, "次のクリップの箱に掛からない");
        }
        // 歌詞の無いクリップは押すと書き始められるので、その上にも掛からない。
        let empty = rows(&b, &[&b], &content("", &[0.0]));
        assert!(place(&[(0.0, &first), (2.0, &empty)], AXIS, &mut width)[0].last().unwrap().x1 <= 80.0);
    }

    /// ノートが 1 つも無ければ頭から。漢字の途中でノートが尽きたら、その漢字も赤い。
    #[test]
    fn 足りない歌詞の始まり() {
        assert_eq!(boxes(&content("あい", &[]), &[(1.0, 4.0)]), [["Missing 40..66 あ@43 い@53"]]);
        let c = content("雪だ", &[0.0]);
        let whole = clip(1, (0.0, 4.0));
        let rows = rows(&whole, &[&whole], &c);
        assert_eq!(rows.rows[0].pieces[0].look, Look::Missing);
        assert_eq!(rows.tail.len(), 1);
    }

    /// 読みの分からない漢字は、次のノートの頭に印を付けて置き、その先を詰める。
    #[test]
    fn 読みを待つ字は_次のノートの頭から() {
        let c = content("あ空い", &[0.0, 2.0, 3.0]);
        assert_eq!(boxes(&c, &[(0.0, 4.0)]), [["Sung 0..40 あ@3", "Waiting 80..116 …@83 空@93 い@103"]]);
    }

    /// 余ったノートには箱が付き、押すと本文の終わりが開く。隠れた余りは数だけ。
    #[test]
    fn 余ったノートの箱() {
        let c = content("あ", &[0.0, 1.0, 2.0]);
        assert_eq!(boxes(&c, &[(0.0, 4.0)])[0][1], "Extra 40..120 余り 2@43");
        assert_eq!(boxes(&c, &[(0.0, 2.0)])[0][1], "Extra 40..80 …@43", "入らなければ縮む");
        assert_eq!(boxes(&c, &[(0.0, 1.0)])[0][1], "Extra 40..136 余り 2 (隠れ)@43");
    }

    /// 箱に入らない字は、見えている左端から詰めて「…」。端の字がはみ出すだけなら、左へ寄せて全部出す。
    #[test]
    fn 入らない字は縮む() {
        let short = |starts: &[f64]| {
            let mut c = content("あいう", starts);
            c.notes.iter_mut().for_each(|n| n.duration_beats = 0.2);
            boxes(&c, &[(0.0, 4.0)])
        };
        assert_eq!(short(&[0.0, 0.25, 1.0]), [["Sung 0..48 あ@3 い@13 う@37"]]);
        assert_eq!(short(&[0.0, 0.25, 0.5]), [["Sung 0..28 あ@3 …@13"]]);
    }

    /// 押した字の前にカーソルが来る。漢字の途中も、ルビの付いた字の後ろも。
    #[test]
    fn 押した字の前にカーソルが来る() {
        let g = |x: f32, text: &str, from, after| Glyphs { x, w: width(text), text: text.into(), from, after, look: Look::Sung, lit: false };
        // 「明日(あした)の」
        let b = LineBox { kind: RowKind::Sung, line: 0..20, x0: 0.0, x1: 100.0, glyphs: vec![g(3.0, "明日", 0, 17), g(40.0, "の", 17, 20)] };
        let at = |px| b.caret(px, &mut width);
        assert_eq!([at(1.0), at(5.0), at(15.0), at(30.0), at(42.0), at(80.0)], [0, 0, 3, 17, 17, 20]);
    }
}
