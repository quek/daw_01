//! FM4 の音の検査 (値は実値、変調は値域の幅に対する割合 = engine が実際に送る形)。

use common::fm4::{self, OpParam};

use common::meter::compute_block_peak as peak;

use super::engine::{POLYPHONY, Synth};
use crate::plugin_instance::{NoteTransition, ParamEventKind, TimedNoteEvent, TimedParamEvent};

const SR: f32 = 48_000.0;

fn on(time: u32, note_id: u32, key: u8) -> TimedNoteEvent {
    TimedNoteEvent { time, event: NoteTransition::On { note_id, key, velocity: 1.0 } }
}

fn off(time: u32, note_id: u32, key: u8) -> TimedNoteEvent {
    TimedNoteEvent { time, event: NoteTransition::Off { note_id, key } }
}

fn set(id: u32, real: f32) -> TimedParamEvent {
    set_at(0, id, real)
}

fn set_at(time: u32, id: u32, real: f32) -> TimedParamEvent {
    TimedParamEvent::global(time, id, f64::from(real), ParamEventKind::Value)
}

fn per_note(time: u32, id: u32, note_id: i32, offset: f64) -> TimedParamEvent {
    TimedParamEvent { time, param_id: id, value: offset, kind: ParamEventKind::Mod, note_id }
}

/// OP1 だけが鳴る、立ち上がりが即・減衰しない音 (= 正弦波 1 本)。フィルターの Env などは切っておく。
fn pure_sine() -> Vec<TimedParamEvent> {
    let mut p = vec![set(fm4::ALGORITHM, 8.0), set(fm4::VOLUME, 100.0), set(fm4::FILTER_TYPE, 0.0)];
    p.push(set(fm4::FILTER_ENV_AMOUNT, 0.0));
    p.push(set(fm4::FILTER_KEY, 0.0));
    p.push(set(fm4::FILTER_VELOCITY, 0.0));
    p.push(set(fm4::FILTER_RESO, 0.0));
    p.push(set(fm4::FILTER_SLOPE, 1.0));
    for (stage, v) in [(OpParam::Attack, 0.0), (OpParam::Decay, 65.0), (OpParam::Sustain, 0.0), (OpParam::Release, 60.0)] {
        p.push(set(fm4::env_param(fm4::FILTER_ENV, stage), v));
    }
    for op in 0..fm4::OPS {
        p.push(set(fm4::op_param(op, OpParam::Level), if op == 0 { 100.0 } else { 0.0 }));
        p.push(set(fm4::op_param(op, OpParam::Sustain), 100.0));
        p.push(set(fm4::op_param(op, OpParam::Ratio), 1.0));
        p.push(set(fm4::op_param(op, OpParam::Release), 25.0)); // 10 ms
    }
    p
}

fn synth(sample_rate: f32) -> Synth {
    let mut s = Synth::new();
    s.set_sample_rate(sample_rate);
    s
}

/// `len` サンプルを `block` ごとに区切って描く (イベントの時刻は通し)。engine と同じく、送った値は buffer ごとに
/// その頭で送り直す (`daw_audio` の `fill_pd_param_events`)。
fn render(s: &mut Synth, len: usize, block: usize, notes: &[TimedNoteEvent], params: &[TimedParamEvent]) -> Vec<f32> {
    let mut out = vec![0.0; len];
    let mut held = std::collections::BTreeMap::new();
    for (i, chunk) in out.chunks_mut(block).enumerate() {
        let (from, to) = ((i * block) as u32, (i * block + chunk.len()) as u32);
        let inside = |t: u32| (from..to).contains(&t);
        let n: Vec<_> =
            notes.iter().filter(|e| inside(e.time)).map(|e| TimedNoteEvent { time: e.time - from, ..*e }).collect();
        let mut p: Vec<_> = held.values().copied().collect();
        for e in params.iter().filter(|e| inside(e.time)) {
            p.push(TimedParamEvent { time: e.time - from, ..*e });
            held.insert((e.param_id, e.kind == ParamEventKind::Mod, e.note_id), TimedParamEvent { time: 0, ..*e });
        }
        s.process(chunk, &n, &p);
    }
    out
}

/// `freq` の成分の振幅 (窓つき)。
fn amplitude(x: &[f32], sample_rate: f32, freq: f64) -> f64 {
    let n = x.len() as f64;
    let (mut re, mut im, mut norm) = (0.0, 0.0, 0.0);
    for (i, v) in x.iter().enumerate() {
        let t = i as f64;
        let w = 0.5 - 0.5 * (std::f64::consts::TAU * t / n).cos();
        let (s, c) = (std::f64::consts::TAU * freq * t / f64::from(sample_rate)).sin_cos();
        (re, im, norm) = (re + w * c * f64::from(*v), im + w * s * f64::from(*v), norm + w);
    }
    2.0 * re.hypot(im) / norm
}

/// 隣り合うサンプルの差の最大 (段差 = クリックがあれば大きくなる)。
fn steepest(x: &[f32]) -> f32 {
    x.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max)
}

#[test]
fn a_lone_carrier_is_a_clean_sine_at_the_note_pitch() {
    // 44.1 / 48 kHz は 2 倍で描いて落とす、96 kHz はそのまま。
    for sr in [44_100.0, 48_000.0, 96_000.0] {
        let out = render(&mut synth(sr), 24_000, 512, &[on(0, 1, 69)], &pure_sine());
        let x = &out[4_000..];
        // 4 本の搬送なので 1 本は 1/√4。
        let a = amplitude(x, sr, 440.0);
        assert!((a - 0.5).abs() < 1e-3, "{sr}: 440 Hz の振幅 {a}");
        for f in [220.0, 880.0, 1320.0, 5_000.0] {
            let h = amplitude(x, sr, f);
            assert!(h < 1e-5, "{sr}: {f} Hz に余分な成分 {h}");
        }
    }
}

#[test]
fn modulation_adds_the_sidebands_fm_theory_predicts() {
    // 搬送 1320 Hz (key 69 の 3 倍)、変調 440 Hz。側帯の比はベッセル関数 J1(β)/J0(β)。
    let mut p = pure_sine();
    p.push(set(fm4::ALGORITHM, 1.0));
    p.push(set(fm4::op_param(0, OpParam::Ratio), 3.0));
    p.push(set(fm4::op_param(1, OpParam::Level), 76.0));
    let out = render(&mut synth(SR), 24_000, 512, &[on(0, 1, 69)], &p);
    let x = &out[4_000..];
    let beta = std::f64::consts::TAU * 2.0 * 10f64.powf(-0.75 * 24.0 / 20.0);
    let bessel = |n: i32| {
        let steps = 4_000;
        (0..steps)
            .map(|i| {
                let t = std::f64::consts::PI * (f64::from(i) + 0.5) / f64::from(steps);
                (f64::from(n) * t - beta * t.sin()).cos()
            })
            .sum::<f64>()
            / f64::from(steps)
    };
    for (freq, n) in [(1320.0, 0), (1760.0, 1), (880.0, 1), (2200.0, 2)] {
        let (got, want) = (amplitude(x, SR, freq), bessel(n).abs());
        assert!((got - want).abs() < 3e-3, "{freq} Hz: {got} (理論 {want})");
    }
}

#[test]
fn high_notes_do_not_fold_back_into_the_audible_band() {
    // 7 オクターブ目 (3520 Hz) を比 7 で変調: 側帯は 28 / 52 kHz … に出る。2 倍で描かなければ 48 kHz で折り返す。
    let mut p = pure_sine();
    p.push(set(fm4::ALGORITHM, 1.0));
    p.push(set(fm4::op_param(1, OpParam::Ratio), 7.0));
    p.push(set(fm4::op_param(1, OpParam::Level), 60.0));
    let out = render(&mut synth(SR), 24_000, 512, &[on(0, 1, 105)], &p);
    let x = &out[4_000..];
    let folded = amplitude(x, SR, 48_000.0 - 3520.0 * 8.0);
    assert!(folded < 1e-4, "28 kHz の側帯が {folded} で折り返している");
}

/// 高い鍵の深い変調: 倍音の位置に無い成分 (折り返し) が聞こえる大きさにならない。
#[test]
fn deep_modulation_on_high_notes_stays_harmonic() {
    // 1 周期が 4801 サンプルにちょうど 421 回入る高さ (約 4.2 kHz)。4801 は素数なので、折り返した成分は倍音に重ならない。
    let (n, turns) = (4_801usize, 421usize);
    let hz = f64::from(SR) * turns as f64 / n as f64;
    let pitch = 12.0 * (hz / 440.0).log2() + 69.0 - 108.0;
    for (algorithm, feedback, level, ratio) in
        [(1.0, 0.0, [100.0, 85.0, 60.0, 60.0], [1.0, 1.0, 3.0, 1.0]), (8.0, 100.0, [0.0, 0.0, 0.0, 100.0], [1.0; 4]), (5.0, 0.0, [100.0, 66.0, 86.0, 68.0], [2.0, 11.0, 4.0, 5.0])]
    {
        let mut p = pure_sine();
        p.extend([set(fm4::ALGORITHM, algorithm), set(fm4::FEEDBACK, feedback), set(fm4::PITCH, pitch as f32)]);
        for op in 0..fm4::OPS {
            p.push(set(fm4::op_param(op, OpParam::Ratio), ratio[op]));
            p.push(set(fm4::op_param(op, OpParam::Level), level[op]));
        }
        let out = render(&mut synth(SR), 24_000 + n, 256, &[on(0, 1, 108)], &p);
        // 高さは f32 の丸めぶんずれるので、窓を掛けて倍音の周り ±4 bin を倍音とみなす。
        let hann2 = |i: usize| (std::f64::consts::PI * i as f64 / n as f64).sin().powi(4);
        let x: Vec<f64> = out[24_000..].iter().enumerate().map(|(i, v)| f64::from(*v) * hann2(i)).collect();
        let power = |bin: usize| {
            let w = std::f64::consts::TAU * bin as f64 / n as f64;
            let (re, im) = x.iter().enumerate().fold((0.0, 0.0), |(re, im), (i, v)| {
                let (sin, cos) = (w * i as f64).sin_cos();
                (re + v * cos, im + v * sin)
            });
            re * re + im * im
        };
        let (mut harmonic, mut folded) = (0.0, 0.0);
        for bin in 5..n * 20_000 / 48_000 {
            let near_harmonic = (bin + 4) % turns <= 8;
            *if near_harmonic { &mut harmonic } else { &mut folded } += power(bin);
        }
        let folded = 10.0 * (folded / harmonic).log10();
        println!("アルゴリズム {algorithm}: 折り返し {folded:.0} dB");
        assert!(folded < -60.0, "アルゴリズム {algorithm}: 折り返しが {folded:.0} dB");
    }
}

/// 音を 1 本の正弦波にして、フィルターの利得 [dB] を測る。
fn filter_gain(kind: usize, slope: f32, reso: f32, cutoff_hz: f64, key: u8) -> f64 {
    let level = |kind: usize| {
        let mut p = pure_sine();
        p.extend([
            set(fm4::FILTER_TYPE, kind as f32),
            set(fm4::FILTER_SLOPE, slope),
            set(fm4::FILTER_RESO, reso),
            set(fm4::FILTER_CUTOFF, fm4::cutoff_hz_to_value(cutoff_hz) as f32),
        ]);
        let out = render(&mut synth(SR), 28_000, 256, &[on(0, 1, key)], &p);
        amplitude(&out[4_000..], SR, 440.0 * 2f64.powf((f64::from(key) - 69.0) / 12.0))
    };
    20.0 * (level(kind) / level(0)).log10()
}

/// 利得が理論 (Butterworth。12 dB = 2 次、24 dB = 4 次) と合う。
#[test]
fn the_filter_has_the_textbook_response() {
    let [lowpass, highpass, bandpass, notch] = [1, 2, 3, 4];
    let butterworth = |ratio: f64, order: i32| -10.0 * (1.0 + ratio.powi(2 * order)).log10();
    for (slope, order) in [(0.0, 2), (1.0, 4)] {
        for (key, ratio) in [(69u8, 1.0), (81, 2.0), (57, 0.5)] {
            let (lp, hp) = (filter_gain(lowpass, slope, 0.0, 440.0, key), filter_gain(highpass, slope, 0.0, 440.0, key));
            assert!((lp - butterworth(ratio, order)).abs() < 0.1, "LP {order} 次 {ratio}: {lp}");
            assert!((hp - butterworth(1.0 / ratio, order)).abs() < 0.1, "HP {order} 次 {ratio}: {hp}");
        }
        assert!(filter_gain(bandpass, slope, 50.0, 440.0, 69).abs() < 0.1);
        assert!(filter_gain(bandpass, slope, 50.0, 440.0, 81) < -8.0);
        assert!(filter_gain(notch, slope, 0.0, 440.0, 69) < -40.0);
        let peak = filter_gain(lowpass, slope, 100.0, 440.0, 69);
        assert!((14.0..23.0).contains(&peak), "Resonance 100 の山 {peak}");
    }
}

/// エンベロープ・鍵盤への追従・ベロシティ・ノートごとの変調が、そのノートの Cutoff だけを動かす。
#[test]
fn each_note_moves_its_own_cutoff() {
    let base = |amount: f32| {
        let mut p = pure_sine();
        p.extend([
            set(fm4::FILTER_TYPE, 1.0),
            set(fm4::FILTER_CUTOFF, fm4::cutoff_hz_to_value(110.0) as f32),
            set(fm4::FILTER_ENV_AMOUNT, amount),
            set(fm4::env_param(fm4::FILTER_ENV, OpParam::Decay), 50.0), // 100 ms
        ]);
        p
    };
    let level = |x: &[f32], key: u8| amplitude(x, SR, 440.0 * 2f64.powf((f64::from(key) - 69.0) / 12.0));
    // 弾いた瞬間だけ開く。
    let out = render(&mut synth(SR), 48_000, 256, &[on(0, 1, 69)], &base(60.0));
    let (attack, later) = (level(&out[200..1_400], 69), level(&out[30_000..], 69));
    assert!(attack > 0.15 && later < 0.005, "{attack} {later}");
    // 弱く弾くと開かない。
    let mut soft = base(60.0);
    soft.push(set(fm4::FILTER_VELOCITY, 100.0));
    let quiet = TimedNoteEvent { time: 0, event: NoteTransition::On { note_id: 1, key: 69, velocity: 0.0 } };
    let out = render(&mut synth(SR), 4_000, 256, &[quiet], &soft);
    assert!(peak(&out[200..]) < 0.02);
    // 追従 100% なら、どの鍵でも Cutoff との高さの比が同じ = 同じ大きさ。
    let mut follow = base(0.0);
    follow.push(set(fm4::FILTER_KEY, 100.0));
    let at = |key| level(&render(&mut synth(SR), 28_000, 256, &[on(0, 1, key)], &follow)[4_000..], key);
    assert!((at(48) / at(72) - 1.0).abs() < 0.01, "{} {}", at(48), at(72));
    // ノート 2 だけを変調で開く。
    let mut own = base(0.0);
    own.push(per_note(0, fm4::FILTER_CUTOFF, 2, 0.75));
    let out = render(&mut synth(SR), 28_000, 256, &[on(0, 1, 69), on(0, 2, 81)], &own);
    let (closed, open) = (level(&out[4_000..], 69), level(&out[4_000..], 81));
    assert!(closed < 0.005 && open > 0.45, "{closed} {open}");
}

/// 鋭い山の響きが残っていても、途切れず静かに消え、ノートの終わりを返す。種類を替えても段差が出ない。
#[test]
fn the_filter_ends_quietly_and_switches_without_a_click() {
    let mut p = pure_sine();
    p.extend([
        set(fm4::FILTER_TYPE, 1.0),
        set(fm4::FILTER_CUTOFF, fm4::cutoff_hz_to_value(110.0) as f32),
        set(fm4::FILTER_RESO, 100.0),
        set(fm4::op_param(0, OpParam::Release), 0.0),
    ]);
    let mut s = synth(SR);
    let out = render(&mut s, 48_000, 256, &[on(0, 1, 45), off(9_600, 1, 45)], &p);
    assert_eq!(s.sounding(), 0);
    let last = out.iter().rposition(|v| v.abs() > 1e-3).unwrap();
    assert!((10_000..24_000).contains(&last), "響きが残る: {last}");
    assert!(steepest(&out[9_600..]) <= steepest(&out[4_800..9_600]) * 1.2);

    for (id, to) in [(fm4::FILTER_TYPE, 2.0), (fm4::FILTER_TYPE, 0.0), (fm4::FILTER_SLOPE, 0.0)] {
        let mut p = pure_sine();
        p.extend([set(fm4::FILTER_TYPE, 1.0), set(fm4::FILTER_CUTOFF, 60.0), set_at(9_600, id, to)]);
        let out = render(&mut synth(SR), 19_200, 256, &[on(0, 1, 45)], &p);
        let limit = steepest(&out[2_400..9_000]).max(steepest(&out[12_000..]));
        // 音を絞る 1.3 ms の傾き (振幅 0.5 / 64 frame) まで。
        assert!(steepest(&out[2_400..]) < limit + 0.012, "param {id}: {}", steepest(&out[2_400..]));
    }
}

/// 高い和音も、変調で後から深くなる音も、1 音ずつ鳴らしたときと同じく折り返さない (= 細かく描かれる)。
#[test]
fn chords_and_later_modulation_are_drawn_finely_too() {
    let mut p = pure_sine();
    p.extend([set(fm4::ALGORITHM, 5.0), set(fm4::op_param(1, OpParam::Ratio), 11.0), set(fm4::op_param(1, OpParam::Level), 70.0)]);
    // 低い音 12 個の余韻が残っている所へ、高い音 12 個。
    let keys = 97..109u8;
    let low = |t: u32| (0..12u32).map(move |i| if t == 0 { on(0, i, 40 + i as u8) } else { off(t, i, 40 + i as u8) });
    let high: Vec<_> = keys.clone().map(|k| on(1_600, u32::from(k), k)).collect();
    let mut s = synth(SR);
    render(&mut s, 1_616, 1_616, &low(0).chain(low(1_600)).chain(high).collect::<Vec<_>>(), &p);
    assert_eq!(s.drawn_finely(), 12, "和音の全音");

    let level = fm4::op_param(1, OpParam::Level);
    p.push(set(level, 0.0));
    let mut s = synth(SR);
    render(&mut s, 256, 256, &[on(0, 1, 108)], &p);
    assert_eq!(s.drawn_finely(), 0, "変調なしの正弦波");
    p.push(per_note(0, level, 1, 0.0));
    let mut s = synth(SR);
    render(&mut s, 256, 256, &[on(0, 1, 108)], &p);
    assert_eq!(s.drawn_finely(), 1, "これから変調で深くなる");
}

/// 細かく描く音と普通に描く音は、同じ組に混ざらず、混ざって鳴っても互いを変えない。
#[test]
fn notes_drawn_at_different_rates_do_not_disturb_each_other() {
    let mut p = pure_sine();
    p.extend([set(fm4::ALGORITHM, 5.0), set(fm4::op_param(1, OpParam::Ratio), 11.0), set(fm4::op_param(1, OpParam::Level), 70.0)]);
    let play = |notes: &[TimedNoteEvent]| render(&mut synth(SR), 24_000, 256, notes, &p);
    // 時刻は制御の刻み (16 frame) に揃える (刻みは最初のノートから数えるので、ずれるとエンベロープの刻みが変わる)。
    let (low, high) = ([on(0, 1, 48), off(9_008, 1, 48)], [on(3_008, 2, 108), off(12_000, 2, 108)]);
    let mut both = [low, high].concat();
    both.sort_by_key(|e| e.time);
    let (low, high, both) = (play(&low), play(&high), play(&both));
    let worst = both.iter().zip(low.iter().zip(&high)).map(|(b, (l, h))| (b - l - h).abs()).fold(0.0, f32::max);
    assert!(peak(&high) > 0.05 && worst < 1e-4, "差 {worst}");
}

#[test]
fn output_does_not_depend_on_how_the_audio_is_cut_into_buffers() {
    let notes = [on(0, 1, 60), on(333, 2, 64), off(5_001, 1, 60), on(5_001, 3, 67), off(9_000, 2, 64)];
    let mut params = vec![];
    for t in (0..12_000).step_by(64) {
        let v = (t as f32 / 900.0).sin();
        params.push(set_at(t, fm4::ALGORITHM, if (3_000..8_000).contains(&t) { 3.0 } else { 5.0 }));
        params.push(set_at(t, fm4::FEEDBACK, 50.0 + 40.0 * v));
        params.push(set_at(t, fm4::VOLUME, 80.0 - 20.0 * v));
        params.push(set_at(t, fm4::FILTER_TYPE, if (2_000..10_000).contains(&t) { 1.0 } else { 0.0 }));
        params.push(set_at(t, fm4::FILTER_CUTOFF, 60.0 + 30.0 * v));
        params.push(set_at(t, fm4::FILTER_ENV_AMOUNT, 40.0));
        params.push(set_at(t, fm4::op_param(1, OpParam::Level), 50.0 + 40.0 * v));
    }
    let whole = render(&mut synth(SR), 12_000, 1024, &notes, &params);
    assert!(peak(&whole) > 0.05);
    for block in [64, 100, 441, 1023] {
        let cut = render(&mut synth(SR), 12_000, block, &notes, &params);
        assert!(whole == cut, "block {block} で音が変わった");
    }
}

#[test]
fn a_released_note_ends_and_reports_it_once() {
    let mut s = synth(SR);
    render(&mut s, 4_800, 480, &[on(0, 7, 60)], &pure_sine());
    assert_eq!(s.sounding(), 1, "押している間は鳴り続ける");
    let mut out = [0.0; 480];
    s.process(&mut out, &[off(0, 7, 60)], &pure_sine());
    let mut ends = s.ended().as_slice().to_vec();
    for _ in 0..20 {
        s.process(&mut out, &[], &pure_sine());
        ends.extend_from_slice(s.ended().as_slice());
    }
    assert!(matches!(ends[..], [TimedNoteEvent { event: NoteTransition::End { note_id: 7, key: 60 }, .. }]));
    assert_eq!(s.sounding(), 0);
    assert!(out.iter().all(|v| *v == 0.0), "鳴り終わったら完全な無音");
}

#[test]
fn starting_and_stealing_voices_does_not_click() {
    // 正弦波だけなので、隣り合うサンプルの差は「和音の全員が最大の傾き」を超えない。段差があれば超える。
    let mut notes: Vec<_> = (0..40u32).map(|i| on(i * 500, i, 48)).collect();
    notes.push(on(20_100, 99, 48));
    let mut s = synth(SR);
    let out = render(&mut s, 24_000, 256, &notes, &pure_sine());
    assert!(s.sounding() <= POLYPHONY);
    let slope = std::f32::consts::TAU * 130.8 / SR * 0.5 * (POLYPHONY + 2) as f32;
    assert!(steepest(&out) < slope * 1.5, "隣のサンプルとの差 {} (連続なら {slope} 以下)", steepest(&out));

    // 16 音を押したまま、別の 16 音を同時に鳴らす (全員が一度に奪われる)。
    let chord = |time, first: u32| (0..16).map(move |i| on(time, first + i, 48));
    let notes: Vec<_> = chord(0, 0).chain(chord(8_000, 100)).collect();
    let out = render(&mut synth(SR), 16_000, 256, &notes, &pure_sine());
    let (before, after) = (steepest(&out[1_000..7_000]), steepest(&out[7_900..]));
    // 同相の 16 本 (振幅の和 8) が 4 ms で -60 dB へ減る傾きは約 0.29。途中で切れば段差は振幅そのもの (数) になる。
    assert!(after < before + 0.3, "奪った瞬間の差 {after} (押している間 {before})");
}

#[test]
fn moving_a_global_setting_while_notes_ring_does_not_click() {
    let start = |id, real| {
        let mut p = pure_sine();
        p.extend((0..fm4::OPS).map(|op| set(fm4::op_param(op, OpParam::Level), 100.0)));
        p.push(set(id, real));
        p
    };
    // 変調役 → 搬送役 (倍率が 4 倍違う)。段差は、切り替える前後の鳴っている音より急にならない。
    let mut p = start(fm4::ALGORITHM, 1.0);
    p.push(set_at(8_000, fm4::ALGORITHM, 8.0));
    let out = render(&mut synth(SR), 16_000, 256, &[on(0, 1, 36)], &p);
    let steady = steepest(&out[2_000..7_000]).max(steepest(&out[9_000..]));
    let switching = steepest(&out[7_900..8_600]);
    assert!(switching <= steady * 1.05, "アルゴリズム: {switching} (前後 {steady})");
    // 波形の途中から鳴り出すので、直流を除く高域通過 (5 Hz) が 65 Hz の音を 5 / 65 まで膨らませる。
    let limit = 2.0 * (1.0 + 5.0 / 65.0);
    assert!(peak(&out[7_900..8_600]) <= limit, "4 本の搬送の和を超えない: {}", peak(&out[7_900..8_600]));

    // 音量 0 → 100: 最大の傾きの正弦波に、数 ms かけて立ち上がる分だけ。
    let mut p = start(fm4::VOLUME, 0.0);
    p.push(set(fm4::ALGORITHM, 8.0));
    p.push(set_at(8_000, fm4::VOLUME, 100.0));
    let out = render(&mut synth(SR), 16_000, 256, &[on(0, 1, 36)], &p);
    let (rising, steady) = (steepest(&out[7_900..8_600]), steepest(&out[9_000..]));
    assert!(rising < steady + 2.0 * 0.5 / 16.0, "音量: {rising} (鳴っている間 {steady})");
}

#[test]
fn a_note_starts_with_the_modulation_in_effect_at_its_onset() {
    // 別の音が鳴っている間に始まるノート。発音前の最後の値 (+12 半音) で鳴り、buffer の頭の値 (0) は使わない。
    let mods = [pure_sine(), vec![per_note(0, fm4::PITCH, 2, 0.0), per_note(192, fm4::PITCH, 2, 0.25)]].concat();
    let mut s = synth(SR);
    let mut out = vec![0.0; 24_000];
    s.process(&mut out, &[on(0, 1, 40), on(500, 2, 69)], &mods);
    assert!(amplitude(&out[4_000..], SR, 880.0) > 0.49 && amplitude(&out[4_000..], SR, 440.0) < 1e-2);
}

#[test]
fn the_first_note_after_silence_does_not_depend_on_the_last_volume() {
    // 音量 0 で止まったあとの 1 音目が、新しい Synth の 1 音目と同じ。
    let mut s = synth(SR);
    let mut out = vec![0.0; 1024];
    s.process(&mut out, &[], &[set(fm4::VOLUME, 0.0), set(fm4::ALGORITHM, 1.0)]);
    s.set_sample_rate(SR);
    s.process(&mut out, &[on(0, 1, 60)], &pure_sine());
    let mut fresh = vec![0.0; 1024];
    synth(SR).process(&mut fresh, &[on(0, 1, 60)], &pure_sine());
    assert!(out == fresh);
}

#[test]
fn per_note_modulation_moves_only_its_own_note_and_clears_when_it_stops() {
    let pitch = |t, id, semis: f64| per_note(t, fm4::PITCH, id, semis / 48.0);
    let mut s = synth(SR);
    let mut first = pure_sine();
    first.push(pitch(0, 2, 12.0));
    let mut out = vec![0.0; 1024];
    s.process(&mut out, &[on(0, 1, 69), on(0, 2, 64)], &first);
    let mut run = |s: &mut Synth, mods: &[TimedParamEvent]| {
        let mods = [pure_sine(), mods.to_vec()].concat();
        let mut all = Vec::new();
        for _ in 0..20 {
            s.process(&mut out, &[], &mods);
            all.extend_from_slice(&out);
        }
        (amplitude(&all, SR, 440.0), amplitude(&all, SR, 659.255), amplitude(&all, SR, 329.628))
    };
    let (n1, n2_up, n2) = run(&mut s, &[pitch(0, 2, 12.0)]);
    assert!((n1 - 0.5).abs() < 1e-2 && (n2_up - 0.5).abs() < 1e-2 && n2 < 1e-2, "{n1} {n2_up} {n2}");
    // 変調が外れたら (event が来なくなったら) 元の高さへ戻る。
    let (n1, n2_up, n2) = run(&mut s, &[]);
    assert!((n1 - 0.5).abs() < 1e-2 && n2_up < 1e-2 && (n2 - 0.5).abs() < 1e-2, "{n1} {n2_up} {n2}");
}

#[test]
fn every_setting_stays_finite_and_bounded() {
    // 全パラメーターを端から端まで振る (アルゴリズム 8 種 × フィードバック最大を含む)。
    let table = fm4::params();
    let mut x = 12_345u32;
    for round in 0..200u32 {
        let params: Vec<_> = (0u32..)
            .zip(&table)
            .map(|(id, p)| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let v = [0.0, 1.0, (x >> 16) as f32 / 65_535.0][(x >> 8) as usize % 3];
                set(id, p.min + v * (p.max - p.min))
            })
            .collect();
        let notes: Vec<_> = (0..8).map(|i| on(i * 37, i, (x >> i) as u8 & 127)).collect();
        let out = render(&mut synth(SR), 4_096, 256, &notes, &params);
        let p = peak(&out);
        assert!(out.iter().all(|v| v.is_finite()) && p < 17.0, "round {round}: peak {p}");
    }
}

/// 負荷の実測 (`cargo test [--release] -p daw_plugin_host fm4::tests::load -- --ignored --nocapture`)。
/// 時間はマシンに依るので合否は付けず、1 buffer の予算に対する割合を出す。
#[test]
#[ignore = "計測 (合否なし)"]
fn load() {
    const FRAMES: usize = 256;
    let budget_us = FRAMES as f64 / f64::from(SR) * 1e6;
    let bridge = common::fm4_view::Fm4ViewBridge::create(&format!("daw_01_fm4_load_{}", std::process::id())).unwrap();
    let project = common::protocol::ProjectKey(1);
    // 画面の枠が全部埋まっている (見出しを端まで見る)。
    (1..=common::fm4_view::SCREEN_SLOTS as u64).for_each(|id| bridge.request(project, id));
    for (name, voices, algorithm, feedback, modulated) in [
        ("無音", 0, 5.0, 0.0, 0),
        ("1 音", 1, 5.0, 0.0, 0),
        ("8 音", 8, 5.0, 0.0, 0),
        ("16 音", 16, 5.0, 0.0, 0),
        ("16 音 + feedback", 16, 1.0, 50.0, 0),
        ("16 音 (細かく描く高い鍵)", 16, 1.0, 50.0, 0),
        ("16 音 + フィルター 24 dB", 16, 5.0, 0.0, 0),
        ("16 音 + feedback + ノートごとの変調 8 本", 16, 1.0, 50.0, 8),
    ] {
        let mut s = synth(SR);
        let mut setup = pure_sine();
        setup.extend([set(fm4::ALGORITHM, algorithm), set(fm4::FEEDBACK, feedback)]);
        setup.extend((0..fm4::OPS).map(|op| set(fm4::op_param(op, OpParam::Level), 80.0)));
        if name.contains("フィルター") {
            setup.extend([set(fm4::FILTER_TYPE, 1.0), set(fm4::FILTER_ENV_AMOUNT, 30.0)]);
        }
        let notes: Vec<_> = (0..voices).map(|i| on(0, i, if name.contains("高い鍵") { 108 + i as u8 } else { 40 + i as u8 * 3 })).collect();
        let mut out = [0.0; FRAMES];
        s.process(&mut out, &notes, &setup);
        let targets: Vec<u32> = (0..fm4::OPS)
            .flat_map(|op| [fm4::op_param(op, OpParam::Level), fm4::op_param(op, OpParam::Fine)])
            .take(modulated)
            .collect();
        let (mut us, mut shown, mut hidden) = (Vec::new(), 0.0, 0.0);
        for i in 0..4_000u32 {
            let mut mods = setup.clone();
            for t in (0..FRAMES as u32).step_by(64) {
                for v in 0..voices as i32 {
                    let depth = 0.1 * (f64::from(i * 4 + t / 64) * 0.05).sin();
                    mods.extend(targets.iter().map(|&p| per_note(t, p, v, depth)));
                }
            }
            let start = std::time::Instant::now();
            s.process(&mut out, &[], &mods);
            us.push(start.elapsed().as_nanos() as f64 / 1e3);
            std::hint::black_box(&out);
            let start = std::time::Instant::now();
            bridge.publish(project, common::fm4_view::SCREEN_SLOTS as u64, || s.view());
            shown += start.elapsed().as_nanos() as f64 / 4e6;
            let start = std::time::Instant::now();
            bridge.publish(project, 99, || s.view());
            hidden += start.elapsed().as_nanos() as f64 / 4e6;
        }
        us.sort_by(f64::total_cmp);
        let (mid, p99) = (us[us.len() / 2], us[us.len() * 99 / 100]);
        println!(
            "{name}: 中央 {mid:.2} us ({:.2}% of budget) / p99 {p99:.2} us / 画面へ返す 平均 {shown:.3} us (出ていなければ {hidden:.3} us)",
            100.0 * mid / budget_us
        );
    }
}

/// 倍精度・1 サンプルずつの素朴な参照実装 (配線は表を使わず式で書く)。立ち上がり 1 ms の後は減衰しない音、
/// 音量 0 dB。
/// 本番と同じ 2 倍 (`fine` = 4 倍で描いて 1 段余分に落とす) の速さで描き、半帯域フィルタは全域通過 1 段ずつの差分方程式で掛け、最後に 5 Hz の高域通過で直流を除く。
fn reference(algorithm: u32, inc: [f64; 4], level: [f64; 4], feedback: f64, n: usize, fine: bool) -> Vec<f64> {
    use std::f64::consts::TAU;
    let mut phase = [0.0f64; 4];
    let step = if fine { 2 } else { 1 };
    // OP4 の過去の出力 (後ろほど新しい) と、自己変調に使う (遅れ、重み)。
    let mut o4s: Vec<f64> = vec![0.0; 5];
    let taps: &[(usize, f64)] =
        if fine { &[(1, 0.125), (2, 0.25), (3, 0.25), (4, 0.25), (5, 0.125)] } else { &[(1, 0.5), (2, 0.5)] };
    let osc = |phase: f64, turns: f64| (TAU * (phase + turns)).sin();
    // 変調元の出力 1.0 は相手を 2 周期動かす。
    let m = |x: f64| 2.0 * x;
    let mut x2 = Vec::with_capacity(n * 2 * step);
    for i in 0..n * 2 * step {
        let env = ((i + 1) as f64 / (96 * step) as f64).min(1.0);
        let [p1, p2, p3, p4] = phase;
        let [l1, l2, l3, l4] = level.map(|l| l * env);
        let o4 = l4 * osc(p4, 0.5 * feedback * taps.iter().map(|(d, w)| w * o4s[o4s.len() - d]).sum::<f64>());
        o4s.push(o4);
        let o3 = |t| l3 * osc(p3, t);
        let o2 = |t| l2 * osc(p2, t);
        let o1 = |t| l1 * osc(p1, t);
        x2.push(match algorithm {
            1 => o1(m(o2(m(o3(m(o4)))))),
            2 => o1(m(o2(m(o3(0.0)) + m(o4)))),
            3 => o1(m(o2(m(o3(0.0)))) + m(o4)),
            4 => o1(m(o2(0.0)) + m(o3(m(o4)))),
            5 => (o1(m(o2(0.0))) + o3(m(o4))) / 2f64.sqrt(),
            6 => (o1(m(o4)) + o2(m(o4)) + o3(m(o4))) / 3f64.sqrt(),
            7 => (o1(0.0) + o2(0.0) + o3(m(o4))) / 3f64.sqrt(),
            _ => (o1(0.0) + o2(0.0) + o3(0.0) + o4) / 2.0,
        });
        for (p, i) in phase.iter_mut().zip(inc) {
            *p = (*p + i / step as f64).fract();
        }
    }
    let allpass = |x: Vec<f64>, c: f64| {
        let (mut px, mut py) = (0.0, 0.0);
        x.into_iter()
            .map(|x| {
                let y = c * x + px - c * py;
                (px, py) = (x, y);
                y
            })
            .collect::<Vec<f64>>()
    };
    let odd = [0.040_633_46, 0.300_757_06, 0.609_524_3, 0.849_223_8];
    let even = [0.150_505_13, 0.460_774_5, 0.738_503_8, 0.949_742_8];
    let halve = |x: Vec<f64>| -> Vec<f64> {
        let a = odd.into_iter().fold(x.iter().skip(1).step_by(2).copied().collect(), allpass);
        let b = even.into_iter().fold(x.iter().step_by(2).copied().collect(), allpass);
        a.iter().zip(&b).map(|(a, b)| 0.5 * (a + b)).collect()
    };
    let x = halve(if fine { halve(x2) } else { x2 });
    let (mut dc, k) = (0.0, 1.0 - (-TAU * 5.0 / 48_000.0).exp());
    x.into_iter()
        .map(|x| {
            dc += k * (x - dc);
            x - dc
        })
        .collect()
}

#[test]
fn every_algorithm_matches_a_plain_double_precision_model() {
    let mut drawn_fine = false;
    let n = 2_400;
    for algorithm in 1..=8u32 {
        for feedback in [0.0f32, 20.0, 50.0] {
            let (ratio, fine, detune) = ([1.0f32, 2.0, 3.0, 1.0], [0.0f32, 0.0, 0.25, 0.0], [0.0f32, 7.0, 0.0, -5.0]);
            let level = [100.0f32, 78.0, 74.0, 80.0];
            let mut p = pure_sine();
            p.extend([set(fm4::ALGORITHM, algorithm as f32), set(fm4::FEEDBACK, feedback)]);
            for op in 0..fm4::OPS {
                p.push(set(fm4::op_param(op, OpParam::Ratio), ratio[op]));
                p.push(set(fm4::op_param(op, OpParam::Fine), fine[op]));
                p.push(set(fm4::op_param(op, OpParam::Detune), detune[op]));
                p.push(set(fm4::op_param(op, OpParam::Level), level[op]));
                p.push(set(fm4::op_param(op, OpParam::Attack), 0.0));
            }
            let amp = |l: f32| 10f64.powf(-0.75 * (100.0 - f64::from(l)) / 20.0);
            // 低い鍵は普通の細かさ、高い鍵は (折り返しうる音なら) 細かく描かれる。
            for key in [57u8, 93] {
                let got = render(&mut synth(SR), n, 256, &[on(0, 1, key)], &p);
                let hz: [f64; 4] = std::array::from_fn(|i| {
                    let base = 440.0 * 2f64.powf((f64::from(key) - 69.0) / 12.0);
                    base * f64::from(ratio[i] + fine[i]) * 2f64.powf(f64::from(detune[i]) / 1200.0)
                });
                let err = |fine| {
                    let want =
                        reference(algorithm, hz.map(|h| h / 96_000.0), level.map(amp), f64::from(feedback) * 0.01, n, fine);
                    got.iter().zip(&want).map(|(g, w)| (f64::from(*g) - w).abs()).fold(0.0, f64::max)
                };
                let (normal, fine) = (err(false), err(true));
                println!("アルゴリズム {algorithm} フィードバック {feedback} 鍵 {key}: 差 {normal:.1e} / {fine:.1e}");
                assert!(normal.min(fine) < 4e-4, "アルゴリズム {algorithm} フィードバック {feedback} 鍵 {key}: {normal} / {fine}");
                assert!(key != 57 || normal < 2e-4, "低い鍵は普通の細かさで描く");
                drawn_fine |= fine < normal;
            }
        }
    }
    assert!(drawn_fine, "細かく描く側も比べている");
}

#[test]
fn feedback_on_a_carrier_leaves_no_offset() {
    // フィードバックの掛かった OP4 を直接鳴らす。波形の中心は 0 で、鳴り終わりは無音まで段差なく続く。
    let mut p = pure_sine();
    p.extend((0..3).map(|op| set(fm4::op_param(op, OpParam::Level), 0.0)));
    p.extend([set(fm4::op_param(3, OpParam::Level), 100.0), set(fm4::FEEDBACK, 100.0)]);
    let out = render(&mut synth(SR), 72_000, 256, &[on(0, 1, 57), off(48_000, 1, 57)], &p);
    let held = &out[24_000..48_000];
    let mean = held.iter().map(|v| f64::from(*v)).sum::<f64>() / held.len() as f64;
    assert!(peak(held) > 0.4 && mean.abs() < 2e-3, "直流 {mean}");
    // 音が消えたあとに残るのは、引いていた直流が戻る緩い動きだけ。
    assert!(steepest(&out[50_000..]) < 1e-3, "{}", steepest(&out[50_000..]));
    assert!(out[71_000..].iter().all(|v| *v == 0.0));
}

/// Decay は、つまみの時間で -60 dB まで、dB でまっすぐに落ちる (エンベロープの図は、同じ指数を振幅の目盛りで描く)。
#[test]
fn decay_falls_straight_in_decibels_over_its_time() {
    for ms in [100.0f64, 1_000.0] {
        let mut p = pure_sine();
        p.extend([
            set(fm4::op_param(0, OpParam::Attack), 0.0),
            set(fm4::op_param(0, OpParam::Decay), (ms.log10() / 0.04) as f32),
            set(fm4::op_param(0, OpParam::Sustain), 0.0),
        ]);
        let len = (f64::from(SR) * ms * 1.2e-3) as usize;
        let out = render(&mut synth(SR), len, 256, &[on(0, 1, 93)], &p);
        // 1760 Hz の 1 周期 (約 27 サンプル) より長い窓の RMS。
        let win = 96;
        let rms = |c: &[f32]| (c.iter().map(|v| f64::from(*v).powi(2)).sum::<f64>() / c.len() as f64).sqrt();
        let level: Vec<f64> = out.chunks(win).map(rms).collect();
        let top = level.iter().copied().fold(0.0, f64::max);
        for part in [1.0, 2.0] {
            let db = -20.0 * part;
            let i = level.iter().rposition(|l| 20.0 * (l / top).log10() > db).unwrap();
            let at = (i * win) as f64 / f64::from(SR) * 1e3;
            assert!((at / ms - part / 3.0).abs() < 0.03, "Decay {ms} ms: {db} dB に {at:.0} ms");
        }
    }
}

/// 休ませたら (バイパスを、鳴り止む前に解いたとき) 離したノートの余韻を残さない。
#[test]
fn resting_drops_the_release_tail() {
    use crate::plugin_instance::LoadedPlugin;
    let mut fm4 = super::new(None);
    fm4.activate(f64::from(SR), 1, 512).unwrap();
    let half = fm4.audio_half();
    // SAFETY: このスレッドだけが触る。
    let half = unsafe { half.get() };
    let mut p = pure_sine();
    p.push(set(fm4::op_param(0, OpParam::Release), 100.0));
    let heard = |half: &mut dyn crate::plugin_instance::AudioProcessorHalf, notes: &[TimedNoteEvent], p: &[TimedParamEvent]| {
        half.process(512, notes, p, &[], &[], &crate::vst3_plugin_tests::stopped()).unwrap();
        half.output_buffer(0).unwrap().iter().fold(0.0f32, |m, v| m.max(v.abs()))
    };
    heard(half, &[on(0, 1, 69), off(400, 1, 69)], &p);
    assert!(heard(half, &[], &[]) > 0.1, "前提: 余韻がある");
    half.rest();
    assert_eq!(heard(half, &[], &[]), 0.0);
}

/// 画面へ送る Decay の時間は、音量がもう動かない Sustain の手前でも一定の速さで進み、鳴らしながら Decay を変えても
/// 戻ったり跳んだりしない。
#[test]
fn the_shown_decay_time_advances_evenly() {
    let (sr, buffer) = (48_000.0, 480);
    let mut s = synth(sr);
    let decay = |v| set(fm4::op_param(0, OpParam::Decay), v);
    let mut params = pure_sine();
    params.extend([set(fm4::op_param(0, OpParam::Attack), 0.0), set(fm4::op_param(0, OpParam::Sustain), 60.0), decay(75.0)]);
    render(&mut s, buffer, buffer, &[on(0, 1, 69)], &params);
    let mut last = s.view().voices[0].decayed[0];
    for (value, buffers) in [(75.0, 150), (50.0, 5)] {
        let step = buffer as f32 / sr / fm4::env_seconds(value);
        for i in 0..buffers {
            render(&mut s, buffer, buffer, &[], &[decay(value)]);
            let now = s.view().voices[0].decayed[0];
            assert!((now - last - step).abs() < step * 0.05, "Decay {value} の {i}: {last} → {now} (1 回で {step})");
            last = now;
        }
    }
}
