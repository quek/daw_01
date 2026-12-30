//! メトロノーム click の生成 (Phase 7 B3、engine.rs から独立 module 化 —
//! `docs/plan_arch_refactor.md` §5)。monitoring 専用: live 再生と count-in
//! preroll だけが呼び、offline export (`render_master_buffer`) は通さない。

use common::note_value::{NoteKind, NoteValue};

/// メトロノーム click voice (sine + linear envelope decay)。 1 voice mono。
/// beat 境界で trigger され、 `samples_remaining` が 0 になるまで sine を
/// mix。 連続 beat で前 voice が decay 中なら新 voice で overwrite (= 短
/// decay の業界標準 idiom)。
///
/// パラメータ default: decay 40 ms / amplitude peak 0.25 (-12 dB) / freq
/// downbeat 880 Hz 他 440 Hz。 すべて `Metronome::render` で hardcode。
struct ClickVoice {
    /// remaining samples until envelope reaches 0 (= voice expires)
    samples_remaining: u32,
    /// total decay length in samples (envelope = remaining / decay_total)
    decay_samples: u32,
    /// oscillator frequency (Hz)
    freq: f32,
    /// phase accumulator (radians, 0..=TAU)
    phase: f32,
    /// voice を始める (再開する) frame。0 ならブロックの頭から (= 前のブロックから続いている voice)。ブロックの長さ以上なら、
    /// 次のブロックで始まる。
    start_offset: u32,
}

/// click の拍グリッド (= 「拍 ↔ 曲 sample 位置」の写像)。
///
/// r.md #39: 旧実装は常に `beat_index * (sample_rate*60/bpm)` という **絶対 sample 原点の
/// 等間隔グリッド** で拍境界を求めていた。`bpm` はその buffer の瞬間値なので、SongTempo
/// automation がある曲ではテンポ変更以降の click が真の拍とまったく別のグリッドに載る
/// (120→140BPM を 8 小節目に置くと変更直後の click が 143ms 早い)。clip / note の
/// スケジューリングは積分済み `playhead_beats` 基準なので、click だけが別グリッドだった。
pub enum ClickGrid<'a> {
    /// 定テンポ。count-in (preroll) 用 — 曲の tempo map とは独立した lead-in で、
    /// `daw_gui` が拍の整数倍で長さを決めている。
    Fixed { bpm: f32 },
    /// 曲の tempo map (SongTempo automation を積分済み)。テンポ変更後も click が
    /// 真の拍位置に乗る。
    Song(&'a common::tempo_map::TempoMap),
}

impl ClickGrid<'_> {
    /// 曲 sample 位置 → 拍。負の位置 (PDC 補償で曲頭より手前) は 0 に丸める
    /// (拍 0 より前の click は元々鳴らさないため)。
    fn beat_at(&self, sample: f64, sample_rate: u32) -> f64 {
        match self {
            Self::Fixed { bpm } => {
                let spb = f64::from(sample_rate) * 60.0 / f64::from(*bpm);
                if spb > 0.0 { (sample / spb).max(0.0) } else { 0.0 }
            }
            Self::Song(map) => {
                if sample <= 0.0 || sample_rate == 0 {
                    0.0
                } else {
                    map.seconds_to_beat(sample / f64::from(sample_rate))
                }
            }
        }
    }

    /// 拍 → 曲 sample 位置 (`beat_at` の逆写像)。
    fn sample_at(&self, beat: f64, sample_rate: u32) -> f64 {
        match self {
            Self::Fixed { bpm } => {
                beat * f64::from(sample_rate) * 60.0 / f64::from(*bpm)
            }
            Self::Song(map) => map.beat_to_seconds(beat) * f64::from(sample_rate),
        }
    }

    /// グリッドが退化していないか (bpm <= 0 等)。
    fn is_valid(&self, sample_rate: u32) -> bool {
        match self {
            Self::Fixed { bpm } => *bpm > 0.0 && sample_rate > 0,
            Self::Song(_) => sample_rate > 0,
        }
    }
}

/// click を鳴らす窓 = 1 ブロックが占める曲の位置 `[start, end)` [sample]。
///
/// `end` は **次のブロックの `start` と同じ求め方で**渡す: 隣り合う窓が必ずつながるので、拍は抜けも二度鳴りもしない。
/// 「頭 + 実フレーム数」で決めると、テンポ表の換算が実際の進みと違う所 (変調で動くテンポ、刻みの途中の段差) で、窓が
/// 重なったり離れたりする。
///
/// 位置は **符号付き**: r.md #39 で PDC 補償 (= master に届く音の遅延ぶん click も遅らせる) を入れたため、曲頭付近では負の
/// 値を取る。負の間は拍境界を跨がないので click は鳴らず、位置 0 を含む窓で 1 回だけ鳴る。
#[derive(Debug, Clone, Copy)]
pub struct ClickWindow {
    pub start: f64,
    pub end: f64,
    /// この窓の後で位置が跳ぶ (ループの折返し / count-in の終わり)。終わりの拍は跳んだ先の物なので鳴らさない。窓の終わりは
    /// 1 sample 未満だけ切り上がっていることがある。
    pub cut: bool,
}

/// メトロノーム: 鳴っている click と、直前に鳴らした窓の終わり。
#[derive(Default)]
pub struct Metronome {
    voice: Option<ClickVoice>,
    /// 直前の窓の終わり。次の窓がここから続くなら、拍はもう数えてある。
    until: f64,
}

impl Metronome {
    /// 鳴っている click を捨てる。次の窓は、前の続きとみなさない。
    pub fn reset(&mut self) {
        self.voice = None;
        self.until = f64::NEG_INFINITY;
    }

    /// 1 ブロック (`master_l` の長さ) ぶんの click を重ねる。`window` の中の、拍子 `time_sig` の分母の音符ごとに click voice を
    /// trigger し (小節の頭は高い音)、既存 voice が
    /// decay 中なら overwrite する (= 短 decay 1 voice の業界標準 idiom)。
    ///
    /// RT 安全: heap 確保なし、 浮動小数演算・`TempoMap` の表引き・sin() のみ。
    /// sample_rate = 0 / bpm <= 0 で no-op (defensive)。
    ///
    /// 同じブロックに 2 個以上の拍が含まれる場合 (= 高速 tempo / 大 buffer)、後の trigger が voice を overwrite し
    /// 前の voice の残響は失われる。 通常使用範囲 (~600 BPM @ 11.6 ms buffer = 1.16 beat/buffer) では起きない。
    pub fn render(
        &mut self,
        master_l: &mut [f32],
        master_r: &mut [f32],
        window: ClickWindow,
        sample_rate: u32,
        grid: &ClickGrid<'_>,
        time_sig: (u8, u8),
    ) {
        let frames = master_l.len().min(master_r.len());
        if frames == 0 || !grid.is_valid(sample_rate) || window.end <= window.start {
            return;
        }
        // 位置が跳んだ後の頭は、拍を丸めた sample なので、拍の直後 (1 sample 未満) から始まる窓もその拍を鳴らす。続きの窓は、
        // 前の窓が数えた所から。
        let joined = (window.start - self.until).abs() < 1.0;
        let from = if joined { self.until } else { window.start - 1.0 };
        let end = if window.cut { window.end - 1.0 } else { window.end };
        self.until = if window.cut { f64::NEG_INFINITY } else { end };
        let counts = |at: f64| if joined { at >= from } else { at > from };
        let frames_per_sample = frames as f64 / (window.end - window.start);
        // 探索開始は `ceil` ではなく **`floor`**: tempo map の beat↔sample 往復は補間
        // 誤差を持つので、境界ちょうどの buffer で `ceil` を使うと 1 拍まるごと取りこぼす
        // ことがある。1 拍手前から始めて弾けば取りこぼさない (余分な反復は高々 1 回)。
        let unit = NoteValue::new(u32::from(time_sig.1), NoteKind::Straight).beats();
        let per_bar = i64::from(time_sig.0.max(1));
        let mut index = (grid.beat_at(from, sample_rate) / unit).floor().max(0.0) as i64;
        loop {
            let at = grid.sample_at(index as f64 * unit, sample_rate);
            if at >= end {
                break;
            }
            if counts(at) {
                // ノートと音声と同じ丸め (境界以降で最初の frame)。最後の frame を過ぎたら、次のブロックの頭で鳴る。
                let offset = common::timing::boundary_frame(at - window.start, frames_per_sample).max(0.0);
                let decay = (((sample_rate as f32) * 0.04) as u32).max(1);
                self.voice = Some(ClickVoice {
                    samples_remaining: decay,
                    decay_samples: decay,
                    freq: if index % per_bar == 0 { 880.0 } else { 440.0 },
                    phase: 0.0,
                    start_offset: offset as u32,
                });
            }
            index += 1;
        }
        self.mix(master_l, master_r, frames, sample_rate);
    }

    /// 鳴っている voice の sample 生成 + mix (sine + linear envelope decay、stereo は同 sample を L/R に均等 mix)。
    fn mix(&mut self, master_l: &mut [f32], master_r: &mut [f32], frames: usize, sample_rate: u32) {
        let Some(v) = self.voice.as_mut() else { return };
        let mut i = v.start_offset as usize;
        v.start_offset = v.start_offset.saturating_sub(frames as u32);
        let two_pi = std::f32::consts::TAU;
        let amp_peak: f32 = 0.25;
        let freq_per_sr = v.freq / sample_rate as f32;
        while i < frames && v.samples_remaining > 0 {
            let env = v.samples_remaining as f32 / v.decay_samples as f32;
            let s = v.phase.sin() * env * amp_peak;
            master_l[i] += s;
            master_r[i] += s;
            v.phase += two_pi * freq_per_sr;
            if v.phase > two_pi {
                v.phase -= two_pi;
            }
            v.samples_remaining -= 1;
            i += 1;
        }
        if v.samples_remaining == 0 {
            self.voice = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: u32 = 48_000;
    const BPM: f32 = 120.0; // → 1 拍 = 24 000 sample

    /// 1 buffer 描画して L/R を返す (定テンポ grid)。
    fn render_at(
        m: &mut Metronome,
        pos: i64,
        frames: usize,
    ) -> (Vec<f32>, Vec<f32>) {
        render_on(m, pos, frames, &ClickGrid::Fixed { bpm: BPM })
    }

    /// 1 buffer 描画して L/R を返す (grid 指定)。
    fn render_on(
        m: &mut Metronome,
        pos: i64,
        frames: usize,
        grid: &ClickGrid<'_>,
    ) -> (Vec<f32>, Vec<f32>) {
        let mut l = vec![0.0f32; frames];
        let mut r = vec![0.0f32; frames];
        let start = pos as f64;
        m.render(&mut l, &mut r, ClickWindow { start, end: start + frames as f64, cut: false }, SR, grid, (4, 4));
        (l, r)
    }

    /// 区間の絶対値和 (= その範囲に click が乗っているか)。
    fn energy(buf: &[f32], range: std::ops::Range<usize>) -> f32 {
        buf[range].iter().map(|v| v.abs()).sum()
    }

    #[test]
    fn click_starts_exactly_at_the_beat_boundary() {
        let mut v = Metronome::default();
        // 拍 1 の境界 = 24 000 sample → buffer [23 900, 24 412) の offset 100。
        let (l, r) = render_at(&mut v, 23_900, 512);
        assert_eq!(energy(&l, 0..100), 0.0, "境界より前は無音");
        assert!(energy(&l, 100..512) > 0.0, "境界から click が鳴る");
        assert_eq!(l, r, "mono click を L/R 均等に");
    }

    #[test]
    fn negative_position_is_silent_and_beat_zero_fires_once() {
        // r.md #39: PDC 補償で click の参照位置は曲頭付近で負になる。負の間は拍境界を
        // 跨がないので無音、0 を含む buffer で 1 拍目が 1 回だけ鳴る。u64 の 0 クランプ
        // だと負の buffer 全部が「境界 0 を含む」と誤判定して毎 buffer 再 trigger する。
        let mut v = Metronome::default();
        let mut start = -5_120i64;
        while start < 0 {
            let (l, _) = render_at(&mut v, start, 512);
            assert_eq!(energy(&l, 0..512), 0.0, "start={start} は拍境界を跨がない");
            assert!(v.voice.is_none(), "start={start} で voice が立ってはいけない");
            start += 512;
        }
        let (l, _) = render_at(&mut v, 0, 512);
        assert!(energy(&l, 0..512) > 0.0, "曲頭 (位置 0) で 1 拍目が鳴る");
    }

    /// 120BPM で 8 小節 (拍 32) 進んでから 140BPM に変わる曲。
    fn tempo_step_song() -> common::model::Song {
        use common::model::{
            AutomationClip, AutomationContent, AutomationCurve, AutomationLane, AutomationPoint,
            AutomationTarget, ClipContent, Song,
        };
        let mut song = Song {
            bpm: 120.0,
            length_beats: 64.0,
            ..Song::default()
        };
        let cid = song.alloc_content_id();
        song.clip_contents.insert(
            cid,
            ClipContent::Automation(AutomationContent {
                next_point_id: 0,
                // 拍 32 で 120 → 140 の階段 (Hold カーブで手前まで 120 を保つ)。
                points: vec![
                    AutomationPoint { id: 0, time_beat: 0.0, value: 120.0, curve: AutomationCurve::Hold },
                    AutomationPoint { id: 0, time_beat: 32.0, value: 140.0, curve: AutomationCurve::Hold },
                ],
            }),
        );
        song.song_lanes.push(AutomationLane {
            id: 1,
            clips: vec![AutomationClip {
                id: 1,
                name: "tempo".into(),
                start_beat: 0.0,
                length_beats: 64.0,
                content_id: cid,
                content_offset_beats: 0.0,
                color: None,
            }],
            ..AutomationLane::new(AutomationTarget::SongTempo, 120.0)
        });
        song
    }

    #[test]
    fn click_follows_the_tempo_map_after_a_tempo_change() {
        // r.md #39: 拍境界は tempo map から求める。旧実装は「瞬間 bpm × 絶対 sample の
        // 等間隔グリッド」だったので、120→140BPM の変更後は真の拍から 143ms 早く鳴り、
        // 以降もずれ続けていた。
        let map = common::tempo_map::TempoMap::from_song(&tempo_step_song());
        let grid = ClickGrid::Song(&map);
        // 拍 32 (= 120BPM で 768 000 sample) の直後の拍 33 の真の位置。
        let beat33 = map.beat_to_seconds(33.0) * f64::from(SR);
        // 140BPM なので 1 拍 = 20 571.43 sample。旧実装の等間隔グリッドは
        // beat_index=38 → 781 714 sample を叩いていた (真値より 6 857 sample 早い)。
        let naive = 38.0 * (f64::from(SR) * 60.0 / 140.0);
        assert!(
            (beat33 - naive) > 6_000.0,
            "テスト前提: 旧グリッドと真の拍が十分離れている (beat33={beat33}, naive={naive})"
        );

        // 真の拍位置を含む buffer で鳴り、旧グリッド位置の buffer では鳴らない。
        let at = beat33.floor() as i64;
        let mut v = Metronome::default();
        let (l, _) = render_on(&mut v, at - 100, 512, &grid);
        assert_eq!(energy(&l, 0..100), 0.0, "真の拍より前は無音");
        assert!(energy(&l, 100..512) > 0.0, "真の拍で click");

        let mut v2 = Metronome::default();
        let (l2, _) = render_on(&mut v2, naive.floor() as i64, 512, &grid);
        assert_eq!(
            energy(&l2, 0..512),
            0.0,
            "旧実装が叩いていた等間隔グリッド位置では鳴らない"
        );
    }

    #[test]
    fn constant_tempo_song_grid_matches_the_fixed_grid() {
        // tempo automation の無い曲では tempo map grid = 定テンポ grid (退行なし)。
        let song = common::model::Song { bpm: BPM, length_beats: 64.0, ..Default::default() };
        let map = common::tempo_map::TempoMap::from_song(&song);
        for beat in [1i64, 2, 7] {
            let pos = beat * 24_000; // 120BPM @48k
            let mut a = Metronome::default();
            let (la, _) = render_on(&mut a, pos - 50, 512, &ClickGrid::Song(&map));
            let mut b = Metronome::default();
            let (lb, _) = render_at(&mut b, pos - 50, 512);
            assert_eq!(energy(&la, 0..50), 0.0, "beat={beat}");
            assert!(energy(&la, 50..512) > 0.0, "beat={beat}");
            assert_eq!(la, lb, "beat={beat}: tempo map grid と定テンポ grid が一致");
        }
    }

    #[test]
    fn pdc_compensation_shifts_the_click_later_by_the_same_amount() {
        // 参照位置を latency 分だけ手前にする = buffer 内で同じだけ遅れて鳴る
        // (= 遅延プラグインを通った track の音と揃う)。
        let mut plain = Metronome::default();
        let (l0, _) = render_at(&mut plain, 24_000, 512);
        assert!(energy(&l0, 0..512) > 0.0, "補償なしは buffer 先頭で鳴る");

        let mut compensated = Metronome::default();
        let (l1, _) = render_at(&mut compensated, 24_000 - 200, 512);
        assert_eq!(energy(&l1, 0..200), 0.0, "補償量ぶん遅れる");
        assert!(energy(&l1, 200..512) > 0.0);
    }
}
