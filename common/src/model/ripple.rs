//! 時間の動かし方 ([`Ripple`]) と、曲をそのとおりに動かす唯一の口 ([`Song::ripple`])。セクションの操作 (`section_ops.rs`)
//! も時間範囲の操作 (`time_ops.rs`) もここを通る。
//!
//! wire に載らないので `common/build.rs` の `WIRE_SOURCES` 対象外。

use super::*;

/// 時間を動かす編集 1 回分: 曲のどの時間がどこへ行くか。
///
/// 曲に置いたもの全部 ([`Song::ripple`]) も、`Song` の外に住むループ範囲 ([`LoopRegion::apply_ripple`]) と範囲選択も、これ
/// 1 つで動く。時間を動かす `Song` のメソッドはこれを返すので、呼び出し側は幾何を計算し直さない。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Ripple {
    /// `at` に `len` 拍を差し込む。
    Insert { at: f64, len: f64 },
    /// `[a, b)` を取り除いて詰める。
    Delete { a: f64, b: f64 },
    /// 隣り合う `[a, m)` と `[m, b)` を入れ替える (セクションの移動)。
    Swap { a: f64, m: f64, b: f64 },
}

impl Ripple {
    /// 行き先の変わる境目 (動かす前の拍)。ここをまたぐものは、動かす前に割る。
    fn cuts(self) -> Vec<f64> {
        match self {
            Self::Insert { at, .. } => vec![at],
            Self::Delete { a, b } => vec![a, b],
            Self::Swap { a, m, b } => vec![a, m, b],
        }
    }

    /// 拍 `beat` の行き先。消える時間の中なら、詰めた継ぎ目。
    pub(super) fn position(self, beat: f64) -> f64 {
        match self {
            Self::Insert { at, len } if at_or_after(beat, at) => beat + len,
            Self::Delete { a, b } if at_or_after(beat, a) => a + (beat - b).max(0.0),
            Self::Swap { a, m, b } if beat_in_span(beat, a, m) => beat + (b - m),
            // 境目に居るものが、丸めで `a` より手前 (曲の頭なら負) へ出ないように。
            Self::Swap { a, m, b } if beat_in_span(beat, m, b) => a + (beat - m).max(0.0),
            _ => beat,
        }
    }

    /// `beat` から始まるものが消えるか。
    fn removes(self, beat: f64) -> bool {
        matches!(self, Self::Delete { a, b } if beat_in_span(beat, a, b))
    }

    /// 時間の範囲 `[start, end)` (セクション帯・ループ・範囲選択) の行き先。`None` = 丸ごと消える。
    ///
    /// 中に差し込めば伸び、一部を消せば縮む。入れ替える境目が中にある範囲は、その場に残る。
    #[must_use]
    pub fn span(self, start: f64, end: f64) -> Option<(f64, f64)> {
        let (to, to_end) = match self {
            Self::Insert { at, len } if cuts_span(at, start, end) => (start, end + len),
            Self::Delete { .. } => (self.position(start), self.position(end)),
            Self::Swap { a, m, b } if [a, m, b].iter().any(|&cut| cuts_span(cut, start, end)) => (start, end),
            Self::Insert { .. } | Self::Swap { .. } => {
                let to = self.position(start);
                (to, to + (end - start))
            }
        };
        (to_end - to > BEAT_EPS).then_some((to, to_end))
    }

    /// 長さ `len` の曲の、動かした後の長さ。曲の中にあった時間は、並べ替えても全部曲の中に残る。
    fn song_len(self, len: f64) -> f64 {
        match self {
            Self::Swap { a, m, b } if cuts_span(len, a, b) => len.min(m) + (b - m),
            Self::Swap { .. } => len,
            Self::Insert { .. } | Self::Delete { .. } => self.position(len),
        }
    }
}

impl Song {
    /// 時間を `r` のとおりに動かす唯一の口: 境目をまたぐものを割り、時間に置いたもの全部を動かし、`fill` で空いた所へ
    /// 中身を置いてから、要らなかった切り口を片付ける。
    pub(super) fn ripple(&mut self, r: Ripple, fill: impl FnOnce(&mut Self)) -> Ripple {
        let cuts = r.cuts();
        match r {
            Ripple::Delete { a, b } => {
                self.split_shots_at(&cuts);
                self.carve_time(a, b);
                self.split_chords_at(&cuts);
            }
            Ripple::Insert { .. } | Ripple::Swap { .. } => self.split_time_at(&cuts),
        }
        // 調は次の変化点まで続くので割らない。代わりに、境目から先で効いていた調を、動いた先へ置き直す。
        let mut keys: Vec<ScaleChange> = cuts
            .iter()
            .filter(|&&cut| !r.removes(cut))
            .filter_map(|&cut| Some(ScaleChange { beat: r.position(cut), ..*self.scale_at(cut)? }))
            .collect();
        sort_scale_changes(&mut keys);

        self.shift_starts(r);
        fill(self);

        for key in keys {
            self.set_scale_from(key);
        }
        self.camera.sort();
        self.drop_redundant_shots();
        self.normalize_sections();
        self.normalize_chords();
        r
    }

    /// 拍 `change.beat` から先の調を `change` にする (次の変化点まで)。もうその調なら何も置かず、同じ拍に変化点があれば
    /// 差し替える。
    pub(super) fn set_scale_from(&mut self, change: ScaleChange) {
        let i = self.scale_index_at(change.beat);
        match i.map(|i| &mut self.scale_changes[i]) {
            Some(now) if (now.root, now.scale) == (change.root, change.scale) => {}
            Some(now) if same_beat(now.beat, change.beat) => *now = change,
            _ => self.scale_changes.insert(i.map_or(0, |i| i + 1), change),
        }
    }

    /// 時間に置いたもの全部の始点を `r` のとおりに動かし、消える時間に居るものを消す。
    fn shift_starts(&mut self, r: Ripple) {
        fn shift<T>(items: &mut Vec<T>, r: Ripple, start: impl Fn(&mut T) -> &mut f64) {
            items.retain_mut(|item| {
                let beat = start(item);
                let removed = r.removes(*beat);
                *beat = r.position(*beat);
                !removed
            });
        }
        // ショットは、動かす前のクリップを見て動かす。
        let mut camera = std::mem::take(&mut self.camera);
        camera.shots.retain(|s| !r.removes(s.start_beat));
        camera.shots.iter_mut().for_each(|s| s.ripple(self, r));
        self.camera = camera;
        for t in &mut self.tracks {
            shift(&mut t.clips, r, |c| &mut c.start_beat);
        }
        for lane in self.all_automation_lanes_mut() {
            shift(&mut lane.clips, r, |c| &mut c.start_beat);
        }
        shift(&mut self.chords, r, |c| &mut c.start_beat);
        let head_scale = self.scale_index_at(0.0);
        shift(&mut self.scale_changes, r, |c| &mut c.beat);
        // 曲の頭に時間を差し込んでも、曲の調は頭から効く。
        if let (Ripple::Insert { .. }, Some(i)) = (r, head_scale) {
            self.scale_changes[i].beat = 0.0;
        }
        self.ensure_scale_changes_sorted();
        self.sections.retain_mut(|s| {
            let Some((start, end)) = r.span(s.start_beat, s.end_beat()) else { return false };
            (s.start_beat, s.len_beats) = (start, end - start);
            true
        });
        // 曲の拍を起点にするモジュレーターも、起点に居た中身と一緒に動く。
        for source in &mut self.mod_sources {
            if let Some(RetriggerMode::FromBeat { anchor_beat }) = source.kind.retrigger_mut() {
                *anchor_beat = r.position(*anchor_beat);
            }
        }
        self.length_beats = r.song_len(self.length_beats);
    }

    /// 時間に置いたもののうち、`beats` をまたぐものを全部割る。
    pub(super) fn split_time_at(&mut self, beats: &[f64]) {
        self.split_shots_at(beats);
        self.split_clips_at(beats);
        self.split_chords_at(beats);
    }

    /// 全トラックのクリップと、全オートメーションレーンのクリップのうち、`beats` のどれかが窓を割るものを割る
    /// ([`Self::split_clips`] / [`AutomationLane::split_at`])。
    pub(super) fn split_clips_at(&mut self, beats: &[f64]) {
        self.split_clips(&self.cuts_at(beats, |_| true));
        for lane in self.all_automation_lanes_mut() {
            for &beat in beats {
                lane.split_at(beat);
            }
        }
    }

    /// `beats` のどれかが窓を割るクリップの中身を、そこで切る (窓は割らない。[`Self::cut_clip_contents`])。
    pub(super) fn cut_contents_at(&mut self, beats: &[f64]) {
        let cuts: Vec<(ClipKey, Vec<f64>)> = self
            .clips_crossing(beats)
            .map(|(key, c)| {
                let (start, end) = c.song_window();
                let inside = beats.iter().filter(|&&beat| cuts_span(beat, start, end));
                (key, inside.map(|&beat| c.song_to_content_beat(beat)).collect())
            })
            .collect();
        self.cut_clip_contents(&cuts);
    }

    /// 全トラックと全オートメーションレーンのクリップを、消える時間 `[a, b)` のぶんだけ削る (範囲の Delete と同じ
    /// [`carve_range`])。`b` をまたいで後ろに残る片がノートの続きを鳴らせるように、中身は先に `b` で切っておく。
    fn carve_time(&mut self, a: f64, b: f64) {
        self.cut_contents_at(&[b]);
        let tracks: Vec<u32> = self.tracks.iter().map(|t| t.id).collect();
        for track_id in tracks {
            self.carve_clip_range(track_id, a, b, None);
        }
        for lane in self.all_automation_lanes_mut() {
            lane.carve_clip_range(a, b, None);
        }
    }
}
