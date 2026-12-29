//! Precomputed beat↔seconds map for the `SongTempo` automation curve, so
//! per-frame / RT callers convert between song beats and wall time in O(log n)
//! while honoring tempo automation — instead of an O(n) re-integration every
//! call or a wrong constant-bpm linear estimate (r.md #8 A4 video / A10 live
//! seek+loop-wrap; the offline export A2 integrates directly).
//!
//! Build off the audio thread (on song change) — `from_song` is O(song length).
//! The lookups (`beat_to_seconds` / `seconds_to_beat` and the sample variants)
//! are alloc/lock-free and RT-safe.

use crate::automation::SongTempoCurve;
use crate::model::Song;

/// Integration / table resolution. 1/16 beat keeps a 600-beat song to ~9600
/// breakpoints (~75 KB) while resolving typical tempo ramps smoothly.
const STEP_BEATS: f64 = 1.0 / 16.0;

/// 段差のある刻みを、ここまで細かく割る (120 BPM で約 0.12 ms)。
const MIN_STEP_BEATS: f64 = STEP_BEATS / 256.0;

/// この曲がテンポカーブを持つか (= [`song_beat_to_seconds`] が [`TempoMap`] の
/// 構築に落ちるか)。 呼び出し側が `TempoMap` を世代キャッシュする判断に使う。
#[must_use]
pub fn has_tempo_automation(song: &Song) -> bool {
    crate::automation::has_song_tempo_automation(song)
}

/// テンポ宛の変調があるか。
#[must_use]
pub fn has_tempo_modulation(song: &Song) -> bool {
    song
        .song_mod_routings
        .iter()
        .any(|r| r.enabled && r.target == crate::model::AutomationTarget::SongTempo)
}

/// Song beat → song 秒の便宜関数。 `SongTempo` automation lane があれば
/// [`TempoMap`] を積分して写像し、 無ければ constant-bpm 換算の高速経路
/// (table 構築なし)。 per-frame 呼び出し想定 — automation を持つ曲のみ
/// O(song length) の build が走る (video_playback の per-frame 経路と同じ
/// 受容コスト)。 毎 frame 多数回呼ぶ場合は `TempoMap` を手で持ち回ること。
#[must_use]
pub fn song_beat_to_seconds(song: &Song, beat: f64) -> f64 {
    if has_tempo_automation(song) {
        TempoMap::from_song(song).beat_to_seconds(beat)
    } else {
        beat * 60.0 / f64::from(song.bpm.max(1.0))
    }
}

/// Beat→seconds lookup table for one song's tempo curve.
pub struct TempoMap {
    /// `(拍, 曲頭からの秒数)`。頭は `(0, 0)` で、どちらも増え続ける (bpm is clamped ≥ 1)。刻みは [`STEP_BEATS`] で、テンポが
    /// 段で変わる所だけ細かい。
    marks: Vec<(f64, f64)>,
    /// bpm at/after the table end, used to extrapolate beyond it.
    tail_bpm: f64,
    /// 曲がテンポカーブを持つか ([`Self::is_automated`])。
    automated: bool,
    /// テンポ宛の変調があるか ([`Self::is_modulated`])。
    modulated: bool,
    /// 1 拍の秒数の最大 (= 曲で一番遅いテンポ、[`Self::max_seconds_per_beat`])。
    max_secs_per_beat: f64,
}

/// 表の隣り合う 2 点の間の、1 拍の秒数。
fn secs_per_beat(a: (f64, f64), b: (f64, f64)) -> f64 {
    (b.1 - a.1) / (b.0 - a.0)
}

/// `(拍, bpm)` の `head` から `tail` までを積分して `marks` へ足す。真ん中の bpm が両端の平均から外れる (= 段差がある) なら、
/// 半分ずつにする。
fn integrate(at: &impl Fn(f64) -> f64, head: (f64, f64), tail: (f64, f64), marks: &mut Vec<(f64, f64)>) {
    let beat = (head.0 + tail.0) * 0.5;
    // 中点則 (真ん中の bpm) で積分精度を上げる (左 Riemann は ramp で系統誤差が出る)。 テンポは [1, 1000] clamp 済
    // → 0 除算なし。
    let bpm = at(beat);
    if tail.0 - head.0 > MIN_STEP_BEATS && (bpm - (head.1 + tail.1) * 0.5).abs() > bpm * 0.01 {
        integrate(at, head, (beat, bpm), marks);
        integrate(at, (beat, bpm), tail, marks);
        return;
    }
    let secs = marks.last().map_or(0.0, |m| m.1);
    marks.push((tail.0, secs + (tail.0 - head.0) * 60.0 / bpm));
}

impl TempoMap {
    /// Integrate the song's `SongTempo` curve into a cumulative seconds table.
    /// Constant-bpm songs reduce to a uniform `60/bpm` per beat (= linear).
    #[must_use]
    pub fn from_song(song: &Song) -> Self {
        // 表は曲末とテンポカーブの終端の遠い方まで張る (カーブが曲末より先へ伸びていると、範囲の書き出しや
        // ループがそこを読む)。上限は破損した project で `steps` が溢れて確保が OOM / panic するのを防ぐ (r.md #8 L9)。
        let curve_end = crate::automation::song_tempo_lane(song)
            .into_iter()
            .flat_map(|lane| lane.clips.iter())
            .map(|c| c.start_beat + c.length_beats)
            .filter(|end| end.is_finite())
            .fold(0.0, f64::max);
        let end_beat = crate::timing::song_end_beat(song)
            .max(curve_end)
            .clamp(1.0, crate::timing::MAX_SONG_BEATS);
        let steps = (end_beat / STEP_BEATS).ceil() as usize;
        let mut marks = Vec::with_capacity(steps + 1);
        marks.push((0.0, 0.0));
        // 刻みごとに song_lanes と clip 列を探さない (1 度引いて使い回す)。
        let curve = SongTempoCurve::of(song);
        let at = |beat: f64| f64::from(curve.at(beat));
        let mut head = at(0.0);
        for i in 0..steps {
            let end = (i + 1) as f64 * STEP_BEATS;
            let tail = at(end);
            integrate(&at, (i as f64 * STEP_BEATS, head), (end, tail), &mut marks);
            head = tail;
        }
        let tail_bpm = f64::from(curve.at(end_beat));
        let automated = curve.is_automated();
        let modulated = has_tempo_modulation(song);
        let max_secs_per_beat = marks.windows(2).map(|w| secs_per_beat(w[0], w[1])).fold(60.0 / tail_bpm, f64::max);
        Self { marks, tail_bpm, automated, modulated, max_secs_per_beat }
    }

    /// 1 拍の秒数の最大 (曲で一番遅いテンポでの 1 拍)。
    /// 「1 拍あたり何サンプルまでありうるか」 の上限を出すのに使う (アレンジの拡大上限)。
    #[must_use]
    pub fn max_seconds_per_beat(&self) -> f64 {
        self.max_secs_per_beat
    }

    /// 元の曲がテンポカーブを持つか。RT が `song_lanes` を探さずに判定するための値。
    #[must_use]
    pub fn is_automated(&self) -> bool {
        self.automated
    }

    /// 元の曲のテンポが動くか (テンポカーブかテンポ宛の変調がある)。動く曲では、表の拍と鳴っている拍が
    /// 一致するとは限らない (表は変調を含まない)。
    #[must_use]
    pub fn varies(&self) -> bool {
        self.automated || self.modulated
    }

    /// 元の曲がテンポ宛の変調を持つか。鳴っているテンポは、この表からは分からない。
    #[must_use]
    pub fn is_modulated(&self) -> bool {
        self.modulated
    }

    /// 曲を通してテンポが変わらなければ、その値。
    #[must_use]
    pub fn steady_bpm(&self) -> Option<f64> {
        let steady = |w: &[(f64, f64)]| (secs_per_beat(w[0], w[1]) * self.tail_bpm / 60.0 - 1.0).abs() < 1e-6;
        self.marks.windows(2).all(steady).then_some(self.tail_bpm)
    }

    /// 拍 `from` と `to` の間にある表の点 (拍、昇順)。点と点の間のテンポは一定とみなせる。
    pub fn marks_between(&self, from: f64, to: f64) -> impl Iterator<Item = f64> + '_ {
        let first = self.marks.partition_point(|m| m.0 <= from);
        self.marks[first..].iter().map(|m| m.0).take_while(move |beat| *beat < to)
    }

    /// 先頭の刻みのテンポでの 1 拍の秒数 (曲頭より前へ外挿する)。
    fn head_secs_per_beat(&self) -> f64 {
        self.marks.get(1).map_or(60.0 / self.tail_bpm, |m| m.1 / m.0)
    }

    fn last(&self) -> (f64, f64) {
        self.marks.last().copied().unwrap_or_default()
    }

    /// Song beat → elapsed seconds from beat 0 (tempo-integrated). 曲頭より前の拍 (頭を切って曲頭へ寄せたクリップの、
    /// 見えていない take の頭) は、定 BPM の曲と同じく負の秒になる。
    #[must_use]
    pub fn beat_to_seconds(&self, beat: f64) -> f64 {
        if beat <= 0.0 {
            return beat * self.head_secs_per_beat();
        }
        let i = self.marks.partition_point(|m| m.0 <= beat);
        match (self.marks.get(i.wrapping_sub(1)), self.marks.get(i)) {
            (Some(&a), Some(&b)) => a.1 + (beat - a.0) * secs_per_beat(a, b),
            // 表外: 末尾から tail_bpm で外挿。
            _ => {
                let last = self.last();
                last.1 + (beat - last.0) * 60.0 / self.tail_bpm
            }
        }
    }

    /// 拍 `from` から `to` まで鳴らしたときに流れる秒数。元の速さで鳴る音 (Raw・スライスの中身) が素材をどれだけ進むかは、再生・波形の
    /// 描画・詰め直しのどれも、これで決める。
    #[must_use]
    pub fn seconds_between(&self, from: f64, to: f64) -> f64 {
        self.beat_to_seconds(to) - self.beat_to_seconds(from)
    }

    /// Elapsed seconds → song beat (inverse of [`beat_to_seconds`]).
    #[must_use]
    pub fn seconds_to_beat(&self, seconds: f64) -> f64 {
        if seconds <= 0.0 {
            return seconds / self.head_secs_per_beat();
        }
        // 秒は単調増加。 seconds を含む区間を二分探索。
        let i = self.marks.partition_point(|m| m.1 <= seconds);
        match (self.marks.get(i.wrapping_sub(1)), self.marks.get(i)) {
            (Some(&a), Some(&b)) => a.0 + (seconds - a.1) / secs_per_beat(a, b),
            // 表外: tail_bpm で外挿。
            _ => {
                let last = self.last();
                last.0 + (seconds - last.1) * self.tail_bpm / 60.0
            }
        }
    }

    /// Song beat → output sample index at `sample_rate`.
    #[must_use]
    pub fn beat_to_samples(&self, beat: f64, sample_rate: u32) -> u64 {
        (self.beat_to_seconds(beat) * f64::from(sample_rate)).round().max(0.0) as u64
    }

    /// Output sample index → song beat at `sample_rate`.
    #[must_use]
    pub fn samples_to_beat(&self, samples: u64, sample_rate: u32) -> f64 {
        if sample_rate == 0 {
            return 0.0;
        }
        self.seconds_to_beat(samples as f64 / f64::from(sample_rate))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        AutomationClip, AutomationContent, AutomationCurve, AutomationLane, AutomationPoint,
        AutomationTarget, ClipContent, Song,
    };

    fn const_song(bpm: f32, len: f64) -> Song {
        Song {
            bpm,
            length_beats: len,
            ..Song::default()
        }
    }

    fn ramp_song(start: f32, end: f32, len: f64) -> Song {
        let mut song = const_song(start, len);
        let cid = song.alloc_content_id();
        song.clip_contents.insert(
            cid,
            ClipContent::Automation(AutomationContent {
                next_point_id: 0,
                points: vec![
                    AutomationPoint { id: 0, time_beat: 0.0, value: f64::from(start), curve: AutomationCurve::Linear },
                    AutomationPoint { id: 0, time_beat: len, value: f64::from(end), curve: AutomationCurve::Linear },
                ],
            }),
        );
        song.song_lanes.push(AutomationLane {
            id: 1,
            clips: vec![AutomationClip { id: 1, name: "t".into(), start_beat: 0.0, length_beats: len, content_id: cid, content_offset_beats: 0.0, color: None }],
            ..AutomationLane::new(AutomationTarget::SongTempo, f64::from(start))
        });
        song
    }

    #[test]
    fn constant_bpm_is_linear_and_inverts() {
        let m = TempoMap::from_song(&const_song(120.0, 16.0));
        // 120 bpm → 0.5 s/beat。
        assert!((m.beat_to_seconds(4.0) - 2.0).abs() < 1e-6, "{}", m.beat_to_seconds(4.0));
        assert!((m.beat_to_seconds(8.0) - 4.0).abs() < 1e-6);
        // round trip。
        assert!((m.seconds_to_beat(2.0) - 4.0).abs() < 1e-3);
        // sample 変換 (48k)。
        assert_eq!(m.beat_to_samples(4.0, 48_000), 96_000);
        assert!((m.samples_to_beat(96_000, 48_000) - 4.0).abs() < 1e-3);
        // 表外外挿 (一定なので線形継続)。
        assert!((m.beat_to_seconds(100.0) - 50.0).abs() < 1e-3);
    }

    #[test]
    fn tempo_ramp_integrates_and_round_trips() {
        // 60→180 linear over 4 beats: ∫60/bpm db = 2 ln 3 ≈ 2.1972 s。
        let m = TempoMap::from_song(&ramp_song(60.0, 180.0, 4.0));
        let analytic = 2.0 * 3.0_f64.ln();
        assert!(
            (m.beat_to_seconds(4.0) - analytic).abs() < 0.01,
            "got {} want {analytic}",
            m.beat_to_seconds(4.0)
        );
        // constant-120 推定 (2.0 s) を上回る (平均テンポが時間加重で遅い)。
        assert!(m.beat_to_seconds(4.0) > 2.0);
        // round trip。
        let b = m.seconds_to_beat(analytic);
        assert!((b - 4.0).abs() < 0.05, "round trip beat {b}");
        // 中間 (beat 2) も単調。
        assert!(m.beat_to_seconds(2.0) > 0.0 && m.beat_to_seconds(2.0) < m.beat_to_seconds(4.0));
    }

    /// 表はクリップの終端と、曲末より先へ伸びたテンポカーブの終端まで積分する (音声の書き出しと同じ尺になる)。
    #[test]
    fn table_covers_clips_and_tempo_curve_beyond_length_beats() {
        let mut song = ramp_song(120.0, 60.0, 200.0);
        song.length_beats = 64.0;
        song.tracks.push(crate::model::Track {
            clips: vec![crate::model::Clip { start_beat: 96.0, length_beats: 4.0, ..Default::default() }],
            ..Default::default()
        });
        let map = TempoMap::from_song(&song);
        for beat in [64.0_f64, 100.0, 200.0] {
            // ∫ 60 / (120 - 0.3 b) db。
            let want = 200.0 * (120.0 / (120.0 - 0.3 * beat)).ln();
            assert!((map.beat_to_seconds(beat) - want).abs() < 1e-3, "beat {beat}: {} / {want}", map.beat_to_seconds(beat));
        }
    }

    /// 段差は、拍の格子に無い所でもその拍で変わる。
    #[test]
    fn a_step_off_the_grid_changes_the_tempo_at_its_beat() {
        let mut song = ramp_song(60.0, 120.0, 5.3);
        song.length_beats = 16.0;
        song.song_lanes[0].clips[0].length_beats = 16.0;
        for content in song.clip_contents.values_mut() {
            if let ClipContent::Automation(a) = content {
                a.points[1].curve = AutomationCurve::Hold;
            }
        }
        let m = TempoMap::from_song(&song);
        for (beat, want) in [(5.27, 5.27), (5.3, 5.3), (5.31, 5.305), (9.3, 7.3)] {
            assert!((m.beat_to_seconds(beat) - want).abs() < 2e-4, "{beat}: {}", m.beat_to_seconds(beat));
            assert!((m.seconds_to_beat(want) - beat).abs() < 4e-4, "{beat}: {}", m.seconds_to_beat(want));
        }
    }

    #[test]
    fn huge_beats_saturate_without_panicking() {
        let m = TempoMap::from_song(&const_song(120.0, 4.0));
        assert_eq!(m.beat_to_samples(f64::MAX, 48_000), u64::MAX);
        assert_eq!(m.beat_to_samples(f64::INFINITY, 48_000), u64::MAX);
    }

    #[test]
    fn varies_covers_curve_and_tempo_modulation() {
        assert!(!TempoMap::from_song(&const_song(120.0, 4.0)).varies());
        assert!(TempoMap::from_song(&ramp_song(120.0, 60.0, 4.0)).varies());

        let mut modulated = const_song(120.0, 4.0);
        modulated.song_mod_routings.push(crate::model::ModRouting {
            id: 1,
            target: AutomationTarget::SongTempo,
            source_id: 1,
            depth: 0.2,
            polarity: crate::model::Polarity::Unipolar,
            enabled: true,
        });
        let map = TempoMap::from_song(&modulated);
        assert!(map.varies() && !map.is_automated());
    }

    #[test]
    fn before_the_song_head_extrapolates_at_the_head_tempo() {
        for (song, head_bpm) in [(const_song(120.0, 4.0), 120.0), (ramp_song(60.0, 180.0, 4.0), 60.0)] {
            let m = TempoMap::from_song(&song);
            assert_eq!((m.beat_to_seconds(0.0), m.seconds_to_beat(0.0)), (0.0, 0.0));
            let secs = m.beat_to_seconds(-4.0);
            assert!((secs + 4.0 * 60.0 / head_bpm).abs() < 0.1, "{secs}");
            assert!((m.seconds_to_beat(secs) + 4.0).abs() < 1e-9);
            assert_eq!(m.beat_to_samples(-4.0, 48_000), 0, "出力のサンプル位置は曲頭より前へ行かない");
        }
    }
}
