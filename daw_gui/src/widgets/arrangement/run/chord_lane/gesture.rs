//! 帯のドラッグの解決。**描画 (ドラッグ中のプレビュー) と release の確定がこの 1 本を通る**ので、
//! 見えていた位置と落ちる位置が食い違わない (`section_preview_start_len` と同じ構造)。
//!
//! 位置の snap は「掴んだ端の絶対位置を grid に乗せ、その差を全員に足す」 (ui/CLAUDE.md の
//! 絶対位置 snap)。Alt は snap を外す (他のドラッグと同じ)。

use crate::widgets::span_stretch::SpanStretch;
use super::{ChordBox, ChordLaneView};
use common::snap::SnapConfig;

/// 箱として残す最小の長さ (拍)。Arranger の帯と同じ下限 (`SECTION_MIN_LEN_BEATS`)。
pub(super) const MIN_LEN: f64 = 1.0 / 16.0;

/// 箱のどこを掴んだか。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Grab {
    Move,
    Left,
    Right,
}

/// 端のドラッグの種類 (press で決まる)。Shift の比例伸縮は別 ([`ChordDrag::is_stretch`])。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum EdgeMode {
    /// 掴んだ箱だけ (かかった隣は上書き規則で削られる)。
    Single,
    /// 境界の下半分: 接している隣の箱 `(id, start, len)` も境界ごと動く (Studio One)。
    Linked((u32, f64, f64)),
}

/// 箱のドラッグ 1 回。
#[derive(Clone, Debug)]
pub(super) struct ChordDrag {
    pub grab: Grab,
    /// 掴んだ箱と press 時の範囲。
    pub id: u32,
    pub anchor: (f64, f64),
    /// 一緒に動く箱 (Move / 比例伸縮) の press 時の範囲 `(id, start, len)`。掴んだ箱を含む。
    pub targets: Vec<(u32, f64, f64)>,
    pub edge: EdgeMode,
    pub anchor_mouse: (f32, f32),
    pub last_mouse: (f32, f32),
    /// release フレームの modifier は ModifiersChanged の先行で落ちうるので、継続フレームの値を持つ。
    pub last_alt: bool,
    pub last_ctrl: bool,
    pub last_shift: bool,
    /// press 時の Shift / Ctrl (短クリックの選択の解決に使う)。
    pub press_shift: bool,
    pub press_ctrl: bool,
}

/// 空きのドラッグ (範囲で箱を選ぶ)。
#[derive(Clone, Copy, Debug)]
pub(super) struct RangeDrag {
    pub anchor_beat: f64,
    pub anchor_mouse: (f32, f32),
    pub last_mouse: (f32, f32),
    pub press_shift: bool,
    pub press_ctrl: bool,
}

/// ドラッグの解決結果。
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Resolved {
    /// 箱をまとめて `delta` 拍ずらす (`duplicate` なら元を残して複製)。
    Move { ids: Vec<u32>, delta: f64, duplicate: bool },
    /// 箱の範囲を変える `(id, start, len)`。
    Spans(Vec<(u32, f64, f64)>),
}

/// snap と尺度 (ドラッグの解決に要るものだけ)。
#[derive(Clone, Copy)]
pub(super) struct Scale<'a> {
    pub beat_per_px: f64,
    pub snap: &'a SnapConfig,
    pub zoom: f32,
}

impl ChordDrag {
    fn raw_delta(&self, s: Scale<'_>) -> f64 {
        f64::from(self.last_mouse.0 - self.anchor_mouse.0) * s.beat_per_px
    }

    /// 掴んだ端の絶対位置を grid に乗せた差分。
    fn snapped_delta(&self, s: Scale<'_>) -> f64 {
        let raw = self.raw_delta(s);
        let pivot = match self.grab {
            Grab::Move | Grab::Left => self.anchor.0,
            Grab::Right => self.anchor.0 + self.anchor.1,
        };
        s.snap.snap_delta_at_pivot(pivot, raw, self.last_alt, s.zoom)
    }

    /// 選択全体の比例伸縮か (Shift + 端のドラッグ。クリップ / ノートと同じ)。Shift は押し直しに追従する。
    fn is_stretch(&self) -> bool {
        self.grab != Grab::Move && self.last_shift && self.targets.len() > 1
    }

    /// 動かしていない (= 短クリック) とみなすか。端は click にしない (ui/CLAUDE.md の閾値の規則)。比例伸縮は除く —
    /// 吸着が無いときの手ぶれも、倍率になると全体が動く。
    pub fn is_click(&self) -> bool {
        let d = (self.last_mouse.0 - self.anchor_mouse.0).abs() + (self.last_mouse.1 - self.anchor_mouse.1).abs();
        (self.grab == Grab::Move || self.is_stretch()) && !self.last_alt && d < common::snap::CLICK_SLOP_PX
    }

    pub fn resolve(&self, s: Scale<'_>) -> Resolved {
        match self.grab {
            Grab::Move => {
                let min_start = self.targets.iter().map(|t| t.1).fold(f64::INFINITY, f64::min);
                // `Song::move_chords` と同じく左端が 0 を割らないよう詰める (複製も同じ位置に見せる)。
                let delta = self.snapped_delta(s).max(-min_start);
                Resolved::Move {
                    ids: self.targets.iter().map(|t| t.0).collect(),
                    delta,
                    duplicate: self.last_ctrl,
                }
            }
            Grab::Left | Grab::Right => Resolved::Spans(self.resolve_edge(s)),
        }
    }

    /// 比例伸縮。右端を掴めば選択の左端が、左端を掴めば選択の右端が動かない軸になり、掴んだ箱の端がポインタに付く。
    fn stretch(&self, s: Scale<'_>) -> Vec<(u32, f64, f64)> {
        let right = self.grab == Grab::Right;
        let edge = if right { self.anchor.0 + self.anchor.1 } else { self.anchor.0 };
        let delta = if self.is_click() { 0.0 } else { self.snapped_delta(s) };
        let spans = self.targets.iter().map(|&(_, start, len)| (start, len, (0.0, f64::INFINITY)));
        let Some(stretch) = SpanStretch::new(spans, right, edge, delta, MIN_LEN) else {
            return self.targets.clone();
        };
        let place = |&(id, start, len): &(u32, f64, f64)| {
            let (start, len) = stretch.apply(start, len);
            (id, start, len)
        };
        self.targets.iter().map(place).collect()
    }

    /// 端の新しい位置。どの箱も「縮めて残す長さ」(`MIN_LEN`、もともとそれより短い箱はその長さ) を割らない —
    /// 境界の可動域を `[lo, hi]` とし、今の位置 `cur` は必ず含める (`MIN_LEN` 未満の箱の端を掴んだだけで箱が
    /// 伸び縮みしない / 連動の隣が長さ 0 以下になって `place_chord` に断られない)。
    fn resolve_edge(&self, s: Scale<'_>) -> Vec<(u32, f64, f64)> {
        if self.is_stretch() {
            return self.stretch(s);
        }
        let (start, len) = self.anchor;
        let end = start + len;
        // 境界 `cur` を `[lo + keep(左の長さ), hi - keep(右の長さ)]` に収める (`cur` は常に可動域の中)。
        let clamp = |b: f64, cur: f64, lo: f64, hi: f64| {
            let (min, max) = ((lo + MIN_LEN.min(cur - lo)).min(cur), (hi - MIN_LEN.min(hi - cur)).max(cur));
            b.clamp(min, max)
        };
        match (self.edge, self.grab) {
            (EdgeMode::Linked((nid, ns, nl)), Grab::Right) => {
                let b = clamp(end + self.snapped_delta(s), end, start, ns + nl);
                vec![(self.id, start, b - start), (nid, b, ns + nl - b)]
            }
            (EdgeMode::Linked((nid, ns, _)), Grab::Left) => {
                let b = clamp(start + self.snapped_delta(s), start, ns, end);
                vec![(nid, ns, b - ns), (self.id, b, end - b)]
            }
            (_, Grab::Left) => {
                let ns = clamp(start + self.snapped_delta(s), start, f64::NEG_INFINITY, end).max(0.0);
                vec![(self.id, ns, end - ns)]
            }
            (_, _) => vec![(self.id, start, (len + self.snapped_delta(s)).max(MIN_LEN.min(len)))],
        }
    }
}

impl RangeDrag {
    /// 範囲 `[a, b)` (拍、snap なし — 箱を選ぶだけなので grid に乗せない)。
    pub fn span(&self, s: Scale<'_>) -> (f64, f64) {
        let cur = self.anchor_beat + f64::from(self.last_mouse.0 - self.anchor_mouse.0) * s.beat_per_px;
        (self.anchor_beat.min(cur), self.anchor_beat.max(cur))
    }

    pub fn is_click(&self) -> bool {
        (self.last_mouse.0 - self.anchor_mouse.0).abs() < 4.0
    }

    /// 範囲にかかる箱。
    pub fn hits(&self, view: &ChordLaneView, s: Scale<'_>) -> Vec<u32> {
        let (a, b) = self.span(s);
        view.boxes.iter().filter(|c| c.start < b && c.start + c.len > a).map(|c| c.id).collect()
    }
}

/// press 時に決める端のドラッグの種類。
pub(super) fn edge_mode(
    view: &ChordLaneView,
    grabbed: &ChordBox,
    grab: Grab,
    lower_half: bool,
) -> EdgeMode {
    if !lower_half {
        return EdgeMode::Single;
    }
    const EPS: f64 = 1e-9;
    let neighbor = match grab {
        Grab::Right => view.boxes.iter().find(|c| (c.start - (grabbed.start + grabbed.len)).abs() < EPS),
        Grab::Left => view.boxes.iter().find(|c| (c.start + c.len - grabbed.start).abs() < EPS),
        Grab::Move => None,
    };
    neighbor.map_or(EdgeMode::Single, |n| EdgeMode::Linked((n.id, n.start, n.len)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edge_drag(grab: Grab, id: u32, anchor: (f64, f64), edge: EdgeMode, dx_px: f32) -> ChordDrag {
        ChordDrag {
            grab,
            id,
            anchor,
            targets: vec![(id, anchor.0, anchor.1)],
            edge,
            anchor_mouse: (100.0, 0.0),
            last_mouse: (100.0 + dx_px, 0.0),
            last_alt: false,
            last_ctrl: false,
            last_shift: false,
            press_shift: false,
            press_ctrl: false,
        }
    }

    fn spans(d: &ChordDrag) -> Vec<(u32, f64, f64)> {
        let s = Scale { beat_per_px: 0.01, snap: &SnapConfig::OFF, zoom: 100.0 };
        match d.resolve(s) {
            Resolved::Spans(v) => v,
            other => panic!("端のドラッグなのに {other:?}"),
        }
    }

    /// 最小の長さより短い箱どうしの境界を連動で動かしても、どちらの箱も長さ 0 以下にならない (`place_chord` に
    /// 断られて箱が消えない)。動かさなければ範囲も変えない。
    #[test]
    fn linked_edges_never_shrink_a_short_box_to_nothing() {
        // [0, 0.02) と [0.02, 0.04) (どちらも MIN_LEN = 1/16 未満)。
        let (a, b) = ((1, 0.0, 0.02), (2, 0.02, 0.02));
        for (grab, grabbed, neighbor) in [(Grab::Right, a, b), (Grab::Left, b, a)] {
            for dx in [-40.0, 0.0, 40.0] {
                let d = edge_drag(grab, grabbed.0, (grabbed.1, grabbed.2), EdgeMode::Linked(neighbor), dx);
                let got = spans(&d);
                assert!(got.iter().all(|s| s.2 > 0.0), "{grab:?} {dx}: {got:?}");
                if dx == 0.0 {
                    let mut got = got;
                    got.sort_by_key(|s| s.0);
                    assert_eq!(got, vec![a, b], "{grab:?}: 動かさなければ変えない");
                }
            }
        }
    }
}
