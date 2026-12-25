//! Mixer の列の並び (r.md #164)。
//!
//! 横スクロールに載る列 = トラックのストリップと、その右隣に並ぶオートメーションレーンの列 (アレンジで
//! いま開いているレーンだけ、ランチャー帯の「トラックの下の行」を縦横入れ替えた形)。マスターのレーン
//! (`Song::song_lanes`) の列は横スクロールせず、右端のシーンの列の左隣に並ぶ:
//!
//! ```text
//! | Kick | Vol | Cut | Bass | … ‖ Vol | ▶ シーン |
//!   strip  lane  lane  strip        マスターのレーン (固定)
//! ```
//!
//! 格子 (`view::mixer_launcher`) とストリップ (`view::mixer_strips`) は **この 1 本の並び**で x を決める
//! (片方だけ列を数え違えると、格子のセルとフェーダーの列がずれる)。並びそのものは
//! [`AppData::launcher_rows_in`] の Mixer 順 — Shift+click の範囲選択も同じ並びで解くので、画面で挟んだ列と
//! 選ばれる列が食い違わない。
//!
//! **レーンの列は格子 (マトリクス) を開いている間だけ**。レーンの列はセルを並べるための列なので、格子を畳んでいる
//! 間は出さず (トラックの右隣もマスターのレーンも、常設の帯にも)、ストリップは詰めて並ぶ。格子を畳むと Mixer の
//! 格子は「見えていない面」になり、矢印は帯の向きで動く (`AppData::launcher_key_pane`) ので、列が消えても矢印の
//! 並びとは食い違わない。

use crate::app::AppData;
use crate::event_launcher::{LauncherPane, LauncherRow};

/// ストリップ (トラックの列) の幅と、ストリップ同士の間隔 (px)。
pub(crate) const STRIP_WIDTH: f32 = 80.0;
pub(crate) const STRIP_GAP: f32 = 4.0;
/// レーンの列の幅 (px)。ストリップより細い (フェーダーを持たない)。
const LANE_COL_W: f32 = 48.0;
/// トラックの列とそのレーンの列 / レーンの列同士の間隔 (px)。ストリップ同士 ([`STRIP_GAP`]) より詰めて、
/// どのトラックのレーンかを並びで読めるようにする。
const LANE_GAP: f32 = 2.0;

/// 列 1 本。
#[derive(Clone, Copy, Debug)]
pub struct MixerColumn {
    pub row: LauncherRow,
    /// 左端。横スクロールの列は中身の左端 (1 本目のストリップの左端) から、マスターのレーンの列は
    /// 固定域の中身の左端から。
    pub x: f32,
    pub w: f32,
}

/// 1 フレーム分の列の並び。
pub struct MixerColumns {
    /// 横スクロールに載る列 (左から順)。
    pub scrolled: Vec<MixerColumn>,
    /// 横スクロールの中身の幅 (末尾の間隔込み)。
    pub content_w: f32,
    /// `scrolled` の中のトラックの列の位置 (並べたトラックの順)。
    tracks: Vec<usize>,
    /// マスターのレーンの列 (横スクロールしない)。
    pub master: Vec<MixerColumn>,
    /// マスターのレーンの列が占める幅 (左の間隔込み。列が無ければ 0)。画面に収まらないときは
    /// 固定域の中だけで横スクロールする (`view::mixer_strips`)。
    pub master_w: f32,
}

impl MixerColumns {
    /// トラックの列の並びは `launcher_rows_in` のトラック行 = 畳んだグループの配下を除いた `song.tracks` 順
    /// (ストリップはこのトラックを [`Self::track_ids`] から拾うので 1 対 1)。
    #[must_use]
    pub fn new(app: &AppData) -> Self {
        let mut scrolled = Vec::new();
        let mut tracks = Vec::new();
        let mut master = Vec::new();
        let (mut x, mut master_x) = (0.0, STRIP_GAP);
        let grid_open = app.cur.view.look.mixer_launcher_open;
        let rows = app.launcher_rows_in(LauncherPane::Mixer).into_iter();
        for row in rows.filter(|r| grid_open || matches!(r, LauncherRow::Track(_))) {
            match row {
                LauncherRow::Track(_) => {
                    if !scrolled.is_empty() {
                        x += STRIP_GAP;
                    }
                    tracks.push(scrolled.len());
                    scrolled.push(MixerColumn { row, x, w: STRIP_WIDTH });
                    x += STRIP_WIDTH;
                }
                LauncherRow::Lane(k) if k.track == common::model::MASTER_TRACK_ID => {
                    if !master.is_empty() {
                        master_x += LANE_GAP;
                    }
                    master.push(MixerColumn { row, x: master_x, w: LANE_COL_W });
                    master_x += LANE_COL_W;
                }
                LauncherRow::Lane(_) => {
                    x += LANE_GAP;
                    scrolled.push(MixerColumn { row, x, w: LANE_COL_W });
                    x += LANE_COL_W;
                }
            }
        }
        let content_w = if scrolled.is_empty() { 0.0 } else { x + STRIP_GAP };
        let master_w = if master.is_empty() { 0.0 } else { master_x };
        Self { scrolled, content_w, tracks, master, master_w }
    }

    /// 全部の列の行 (格子のビューを組む対象)。
    pub fn rows(&self) -> impl Iterator<Item = LauncherRow> + '_ {
        self.scrolled.iter().chain(&self.master).map(|c| c.row)
    }

    /// 並べたトラックの数 (Launchpad の列と同じ並び)。
    #[must_use]
    pub fn track_count(&self) -> usize {
        self.tracks.len()
    }

    /// 並べたトラックの id (左から)。ストリップの並びはこれから拾う (`view::mixer_strips`)。
    pub fn track_ids(&self) -> impl Iterator<Item = u32> + '_ {
        self.tracks.iter().map(|&c| self.scrolled[c].row.track_id())
    }

    /// `i` 本目のトラックの列。
    #[must_use]
    pub fn track(&self, i: usize) -> Option<MixerColumn> {
        self.tracks.get(i).map(|&c| self.scrolled[c])
    }

    /// トラック `track_id` の列 (畳んだグループの配下なら `None`)。
    #[must_use]
    pub fn track_column(&self, track_id: u32) -> Option<MixerColumn> {
        self.tracks.iter().map(|&c| self.scrolled[c]).find(|c| c.row == LauncherRow::Track(track_id))
    }

    /// トラック `first..=last` 本目の列が占める中身の x 範囲 (`first` の左端 〜 `last` のストリップの右端。
    /// 間に挟まったレーンの列は含み、`last` の右隣のレーンの列は含まない)。Launchpad の枠が囲む範囲 —
    /// パッドが撃つのはトラックの列だけで、枠の中のレーンの列はトラックの間に並んでいるから入るだけ。
    #[must_use]
    pub fn track_span(&self, first: usize, last: usize) -> Option<(f32, f32)> {
        let (a, b) = (self.track(first)?, self.track(last)?);
        Some((a.x, b.x + b.w))
    }

    /// 横スクロールの中身の `x` にある列 (列の右の間隔はその列に含める)。
    #[must_use]
    pub fn scrolled_at(&self, x: f32) -> Option<MixerColumn> {
        if !(0.0..self.content_w).contains(&x) {
            return None;
        }
        self.scrolled.iter().rev().find(|c| c.x <= x).copied()
    }

    /// 固定域の中身の `x` (固定域の中身の左端から) にあるマスターのレーンの列。
    #[must_use]
    pub fn master_at(&self, x: f32) -> Option<MixerColumn> {
        self.master.iter().find(|c| x >= c.x && x < c.x + c.w + LANE_GAP).copied()
    }

    /// 並べ替えの落とし先 = トラックの間の gap index (`0..=トラック数`)。`x` は中身の座標。
    /// ストリップの中央より左ならそのトラックの前、右 (そのトラックのレーンの列の上も含む) なら後ろ。
    #[must_use]
    pub fn reorder_gap(&self, x: f32) -> usize {
        self.tracks.iter().map(|&c| self.scrolled[c]).filter(|c| c.x + c.w * 0.5 < x).count()
    }

    /// gap `g` ([`Self::reorder_gap`]) の縦線の中心 x (中身の座標)。末尾は最後のトラックのレーンの列の後ろ。
    #[must_use]
    pub fn gap_line_x(&self, g: usize) -> f32 {
        self.track(g).map_or(self.content_w, |c| c.x) - STRIP_GAP * 0.5
    }
}
