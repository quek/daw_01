use common::model::{FilterCircuit, FilterKind, FilterSlope, LfoDiv, LfoTimeMode, LfoWave};

use super::*;
use crate::native_dsp::BlockAt;

const SR: f32 = 48_000.0;

fn settings(kind: FilterKind) -> AutoFilterSettings {
    AutoFilterSettings { kind, freq_hz: 1_000.0, ..AutoFilterSettings::default() }
}

struct Run<'a> {
    s: &'a AutoFilterSettings,
    block: usize,
    /// 再生開始の位置 (`None` = 停止中)。
    from: Option<u64>,
    sidechain: Option<&'a [f32]>,
}

impl<'a> Run<'a> {
    fn new(s: &'a AutoFilterSettings) -> Self {
        Self { s, block: 512, from: None, sidechain: None }
    }

    /// 120 BPM で `x` を流す (左右同じ音)。
    fn feed(&self, st: &mut AutoFilterState, x: &[f32]) -> (Vec<f32>, Vec<f32>) {
        let (mut l, mut r) = (x.to_vec(), x.to_vec());
        let mut at = 0;
        while at < x.len() {
            let n = self.block.min(x.len() - at);
            let first_sample = self.from.unwrap_or(0) + if self.from.is_some() { at as u64 } else { 0 };
            let secs = first_sample as f64 / f64::from(SR);
            let sc = self.sidechain.map(|sc| (&sc[at..at + n], &sc[at..at + n]));
            st.process(
                self.s,
                NativeBlock {
                    l: &mut l[at..at + n],
                    r: &mut r[at..at + n],
                    n,
                    sample_rate: SR,
                    bpm: 120.0,
                    sidechain: sc,
                    listen_out: None,
                    at: BlockAt { playing: self.from.is_some(), beat: secs * 2.0, secs, first_sample, seed: 5, main: None },
                },
            );
            at += n;
        }
        (l, r)
    }

    fn fresh(&self, x: &[f32]) -> (Vec<f32>, Vec<f32>) {
        self.feed(&mut AutoFilterState::new(SR, self.s.hi_quality), x)
    }
}

fn noise(n: usize) -> Vec<f32> {
    let mut seed = 1_u32;
    (0..n)
        .map(|_| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / 8_388_608.0 - 1.0
        })
        .collect()
}

fn sine(hz: f32, n: usize) -> Vec<f32> {
    (0..n).map(|i| (std::f32::consts::TAU * hz * i as f32 / SR).sin()).collect()
}

fn peak(x: &[f32]) -> f32 {
    x.iter().fold(0.0, |p, v| p.max(v.abs()))
}

/// `hz` の成分の大きさ。
fn bin(x: &[f32], hz: f64) -> f64 {
    let w = std::f64::consts::TAU * hz / f64::from(SR);
    let (re, im) = x.iter().enumerate().fold((0.0, 0.0), |(re, im), (i, v)| {
        let (s, c) = (w * i as f64).sin_cos();
        (re + f64::from(*v) * c, im - f64::from(*v) * s)
    });
    re.hypot(im)
}

/// 鳴る音の特性 (小さいインパルスの応答) が、画面に描く曲線と一致する。
#[test]
fn the_sound_matches_the_drawn_curve() {
    let mut impulse = vec![0.0; 48_000];
    impulse[0] = 1e-3;
    let mut cases = Vec::new();
    for &kind in FilterKind::ALL.iter().filter(|k| **k != FilterKind::Resampling) {
        let circuits = if kind.uses_circuit() { FilterCircuit::ALL } else { &FilterCircuit::ALL[..1] };
        for &circuit in circuits {
            for slope in if kind.slopes().is_empty() { &[FilterSlope::Db24][..] } else { kind.slopes() } {
                cases.push(AutoFilterSettings {
                    circuit,
                    slope: *slope,
                    res_pct: 50.0,
                    morph_pct: 30.0,
                    dj_pct: -50.0,
                    formant_pct: 30.0,
                    ..settings(kind)
                });
            }
        }
    }
    for s in &cases {
        let (out, _) = Run::new(s).fresh(&impulse);
        let design = Design::new(s, 0.0, SR);
        for hz in [60.0, 400.0, 990.0, 3_000.0, 9_000.0] {
            let want = f64::from(design.magnitude(hz, SR));
            let got = bin(&out, f64::from(hz)) / 1e-3;
            // Comb の補間は高域を少し落とす。-60 dB より下は誤差が見えない。
            let tolerance = if s.kind == FilterKind::Comb { 0.25 } else { 0.02 };
            assert!((got - want).abs() <= want * tolerance + 1e-3, "{:?} {:?} {:?} {hz} Hz: {got} / {want}", s.kind, s.circuit, s.slope);
        }
    }
}

/// buffer の大きさで音が変わらない (LFO・エンベロープ・S&H・再生位置の全部を動かして)。
#[test]
fn buffer_size_does_not_change_the_sound() {
    let x = noise(6_000);
    for lfo_mode in [LfoTimeMode::Rate, LfoTimeMode::Synced] {
        let s = AutoFilterSettings {
            lfo_mode,
            lfo_hz: 9.0,
            lfo_div: LfoDiv::D16,
            lfo_amt_pct: 40.0,
            env_amt_pct: 30.0,
            env_sh: true,
            drive_pct: 40.0,
            ..settings(FilterKind::LowPass)
        };
        let whole = Run { block: 512, from: Some(1_000), ..Run::new(&s) }.fresh(&x);
        for block in [64, 97] {
            let split = Run { block, from: Some(1_000), ..Run::new(&s) }.fresh(&x);
            let worst = whole.0.iter().zip(&split.0).chain(whole.1.iter().zip(&split.1)).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
            assert!(worst < 1e-3, "{lfo_mode:?} {block}: {worst}");
        }
    }
}

/// 全部を最大にしてカットオフを端から端へ振っても、音は有限に収まり、入力が止まれば無音に戻る。
#[test]
fn extreme_settings_stay_bounded_and_die_out() {
    let mut x = noise(24_000);
    x.resize(72_000, 0.0);
    for &kind in FilterKind::ALL {
        for &circuit in if kind.uses_circuit() { FilterCircuit::ALL } else { &FilterCircuit::ALL[..1] } {
            for hi_quality in [false, true] {
                let s = AutoFilterSettings {
                    circuit,
                    hi_quality,
                    res_pct: 100.0,
                    drive_pct: 100.0,
                    morph_pct: 50.0,
                    lfo_amt_pct: 100.0,
                    lfo_hz: 40.0,
                    lfo_wave: LfoWave::Square,
                    ..settings(kind)
                };
                let (l, r) = Run::new(&s).fresh(&x);
                assert!(l.iter().chain(&r).all(|v| v.is_finite()), "{kind:?} {circuit:?}");
                assert!(peak(&l) < 40.0, "{kind:?} {circuit:?} HQ {hi_quality}: {}", peak(&l));
                assert!(peak(&l[70_000..]) < 1e-3, "{kind:?} {circuit:?} HQ {hi_quality}: {}", peak(&l[70_000..]));
            }
        }
    }
}

/// 壊れた入力が 1 サンプル来ても、その後の音は戻る。
#[test]
fn a_broken_sample_does_not_stick() {
    let mut x = noise(4_000);
    x[100] = f32::NAN;
    x[200] = f32::INFINITY;
    let s = AutoFilterSettings { env_amt_pct: 50.0, ..settings(FilterKind::LowPass) };
    let (l, _) = Run { sidechain: Some(&x), ..Run::new(&s) }.fresh(&x);
    assert!(l.iter().all(|v| v.is_finite()) && peak(&l[3_000..]) > 0.01);
}

/// Dry/Wet 0% は原音そのもの。HQ は、申告した遅れのぶん後ろへずれるだけ (原音と混ぜても打ち消し合わない)。
#[test]
fn dry_signal_passes_unchanged() {
    let x = sine(3_000.0, 9_600);
    let dry = AutoFilterSettings { mix_pct: 0.0, ..settings(FilterKind::LowPass) };
    assert_eq!(Run::new(&dry).fresh(&x).0, x);
    let doubled = AutoFilterSettings { hi_quality: true, ..dry };
    for hz in [100.0, 3_000.0, 7_500.0, 15_000.0, 19_000.0] {
        let x = sine(hz, 9_600);
        let (l, _) = Run::new(&doubled).fresh(&x);
        let worst = l[HQ_LATENCY + 1_000..].iter().zip(&x[1_000..]).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        assert!(worst < 2e-3, "{hz}: {worst}");
    }
}

/// 有限でも巨大な入力で中が壊れても、HQ の往復に NaN が残らない。
#[test]
fn huge_samples_do_not_stick_in_the_oversampler() {
    let mut x = noise(4_000);
    x[100..110].fill(3e38);
    let s = AutoFilterSettings { hi_quality: true, drive_pct: 100.0, ..settings(FilterKind::LowPass) };
    let (l, _) = Run::new(&s).fresh(&x);
    assert!(l[2_000..].iter().all(|v| v.is_finite()) && peak(&l[3_000..]) > 0.01);
}

/// 種類や回路や Clip を替えた瞬間に、元の波より大きい段差が出ない。
#[test]
fn switching_does_not_click() {
    // 切り替えは波の山で (0 を通る所だと、段差が見えない)。
    let x: Vec<f32> = sine(100.0, 9_720)[120..].to_vec();
    let base = AutoFilterSettings { freq_hz: 5_000.0, ..settings(FilterKind::LowPass) };
    let slope = |x: &[f32]| x.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max);
    for to in [
        AutoFilterSettings { circuit: FilterCircuit::Prd, ..base },
        AutoFilterSettings { slope: FilterSlope::Db12, ..base },
        AutoFilterSettings { kind: FilterKind::Comb, ..base },
        AutoFilterSettings { kind: FilterKind::HighPass, ..base },
        AutoFilterSettings { clip: true, ..base },
    ] {
        let mut st = AutoFilterState::new(SR, false);
        let mut out = Run::new(&base).feed(&mut st, &x).0;
        out.extend(Run::new(&to).feed(&mut st, &x).0);
        // 3 ms で絞る傾きのぶんは許す。
        assert!(slope(&out[9_000..14_000]) < 0.04, "{:?} {:?}: {}", to.kind, to.circuit, slope(&out[9_000..14_000]));
    }
}

/// 曲の途中から再生しても、頭から再生したときと同じ LFO になる (書き出しと再生で動きが揃う)。
#[test]
fn the_lfo_follows_the_song_position() {
    let x = sine(500.0, 48_000);
    for (lfo_mode, lfo_wave) in [(LfoTimeMode::Rate, LfoWave::Sine), (LfoTimeMode::Synced, LfoWave::Triangle), (LfoTimeMode::Sixteenth, LfoWave::Wander)] {
        let s = AutoFilterSettings { lfo_mode, lfo_wave, lfo_hz: 1.7, lfo_amt_pct: 25.0, lfo_sixteenths: 3.0, ..settings(FilterKind::LowPass) };
        let whole = Run { from: Some(0), ..Run::new(&s) }.fresh(&x).0;
        let late = Run { from: Some(24_000), ..Run::new(&s) }.fresh(&x[24_000..]).0;
        let worst = whole[26_000..].iter().zip(&late[2_000..]).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        assert!(worst < 0.01, "{lfo_mode:?} {lfo_wave:?}: {worst}");
    }
    // 位相差 0° は左右同じ、180° は違う。
    let spread = |lfo_phase_deg| {
        let s = AutoFilterSettings { lfo_amt_pct: 25.0, lfo_hz: 3.0, lfo_phase_deg, ..settings(FilterKind::LowPass) };
        let (l, r) = Run::new(&s).fresh(&x);
        l.iter().zip(&r).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max)
    };
    assert_eq!(spread(0.0), 0.0);
    assert!(spread(180.0) > 0.1);
}

/// 停止中も LFO は動き続ける。
#[test]
fn the_lfo_keeps_moving_while_stopped() {
    for lfo_mode in [LfoTimeMode::Rate, LfoTimeMode::Synced] {
        let s = AutoFilterSettings { lfo_mode, lfo_hz: 2.0, lfo_div: LfoDiv::D4, lfo_amt_pct: 100.0, lfo_wave: LfoWave::RampUp, ..settings(FilterKind::LowPass) };
        let mut st = AutoFilterState::new(SR, false);
        let early = { Run::new(&s).feed(&mut st, &[0.0; 1_000]); st.motion[0] };
        Run::new(&s).feed(&mut st, &[0.0; 10_000]);
        assert!(st.motion[0] > early + 0.3, "{lfo_mode:?}");
    }
}

/// 外部サイドチェインの大きさでフィルタが開き、自分の音の大きさでは開かない (Mix 0% では逆)。
#[test]
fn the_sidechain_opens_the_filter() {
    let quiet: Vec<f32> = sine(4_000.0, 24_000).iter().map(|v| v * 0.01).collect();
    let loud = vec![0.9; 24_000];
    let level = |s: &AutoFilterSettings, sidechain| peak(&Run { sidechain, ..Run::new(s) }.fresh(&quiet).0[20_000..]);
    let s = AutoFilterSettings { freq_hz: 200.0, env_amt_pct: 100.0, ..settings(FilterKind::LowPass) };
    let silent = vec![0.0; 24_000];
    assert!(level(&s, Some(&loud)) > 0.009);
    assert!(level(&s, Some(&silent)) < 0.001);
    assert!(level(&AutoFilterSettings { sc_mix_pct: 0.0, ..s }, Some(&loud)) < 0.001);
    // 直流は検出の HP で消える。
    assert!(level(&AutoFilterSettings { sc_filter: true, ..s }, Some(&loud)) < 0.001);
}

/// Hold は、短い音でもアタックを頂点まで上げきる。
#[test]
fn hold_completes_the_attack() {
    let mut x = vec![0.0; 12_000];
    x[..240].fill(1.0);
    let top = |env_hold| {
        let s = AutoFilterSettings { env_hold, env_amt_pct: 100.0, env_attack_ms: 30.0, ..settings(FilterKind::LowPass) };
        let mut st = AutoFilterState::new(SR, false);
        let mut top = 0.0_f32;
        for x in x.chunks(48) {
            Run::new(&s).feed(&mut st, x);
            top = top.max(st.motion[0]);
        }
        top
    };
    assert!(top(true) > 0.9 && top(false) < 0.3, "{} / {}", top(true), top(false));
}

/// サンプルごとのオートメーションは、大きな buffer の中でもカットオフを動かす。
#[test]
fn per_sample_automation_moves_inside_one_buffer() {
    let s = AutoFilterSettings { freq_hz: 100.0, ..settings(FilterKind::LowPass) };
    let mut l = sine(4_000.0, 4_800);
    let mut r = l.clone();
    let ramp: Vec<f32> = (0..4_800).map(|i| if i < 2_400 { 100.0 } else { 18_000.0 }).collect();
    let at = BlockAt { main: Some(&ramp), ..BlockAt::default() };
    let block = NativeBlock { l: &mut l, r: &mut r, n: 4_800, sample_rate: SR, bpm: 120.0, sidechain: None, listen_out: None, at };
    AutoFilterState::new(SR, false).process(&s, block);
    assert!(peak(&l[1_500..2_300]) < 0.01 && peak(&l[4_000..]) > 0.9);
}

/// 全種類・全回路の処理と、種類の切り替えが確保しない。
#[cfg(feature = "rt-assert")]
#[test]
fn processing_does_not_allocate() {
    let (mut l, mut r) = (noise(512), noise(512));
    let mut states = [false, true].map(|hq| AutoFilterState::new(SR, hq));
    for &kind in FilterKind::ALL {
        for &circuit in FilterCircuit::ALL {
            for st in &mut states {
                let s = AutoFilterSettings { circuit, lfo_amt_pct: 30.0, env_amt_pct: 30.0, drive_pct: 50.0, ..settings(kind) };
                assert_no_alloc::assert_no_alloc(|| {
                    st.process(
                        &s,
                        NativeBlock {
                            l: &mut l,
                            r: &mut r,
                            n: 512,
                            sample_rate: SR,
                            bpm: 120.0,
                            sidechain: None,
                            listen_out: None,
                            at: BlockAt { playing: true, beat: 0.0, secs: 0.0, first_sample: 0, seed: 5, main: None },
                        },
                    );
                });
            }
        }
    }
}
