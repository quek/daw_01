//! ピアノの音の検査。

use common::meter::compute_block_peak as peak;
use common::piano as param;

use super::engine::{POLYPHONY, Synth};
use crate::plugin_instance::{NoteTransition, ParamEventKind, TimedNoteEvent, TimedParamEvent};

const SR: f32 = 48_000.0;

fn on(time: u32, note_id: u32, key: u8, velocity: f64) -> TimedNoteEvent {
    TimedNoteEvent { time, event: NoteTransition::On { note_id, key, velocity } }
}

fn off(time: u32, note_id: u32, key: u8) -> TimedNoteEvent {
    TimedNoteEvent { time, event: NoteTransition::Off { note_id, key } }
}

/// `len` サンプルを `block` ごとに区切って描く (イベントの時刻は通し)。
fn render(s: &mut Synth, len: usize, block: usize, notes: &[TimedNoteEvent], params: &[(u32, f64)]) -> [Vec<f32>; 2] {
    // engine と同じく、値は buffer ごとにその頭で送り直す。
    let params: Vec<_> = params.iter().map(|&(id, v)| TimedParamEvent::global(0, id, v, ParamEventKind::Value)).collect();
    let (mut l, mut r) = (vec![0.0; len], vec![0.0; len]);
    for (i, (l, r)) in l.chunks_mut(block).zip(r.chunks_mut(block)).enumerate() {
        let (from, to) = ((i * block) as u32, (i * block + l.len()) as u32);
        let inside = notes.iter().filter(|e| (from..to).contains(&e.time));
        let n: Vec<_> = inside.map(|e| TimedNoteEvent { time: e.time - from, ..*e }).collect();
        s.process(l, r, &n, &params);
    }
    [l, r]
}

/// 1 音を `secs` 秒鳴らした左右の和。
fn one(sample_rate: f32, key: u8, velocity: f64, secs: f32, params: &[(u32, f64)]) -> Vec<f32> {
    let mut s = Synth::new();
    s.set_sample_rate(sample_rate);
    let [l, r] = render(&mut s, (secs * sample_rate) as usize, 512, &[on(0, 1, key, velocity)], params);
    l.iter().zip(&r).map(|(l, r)| l + r).collect()
}

/// `freq` の成分の振幅 (窓つき)。
fn amplitude(x: &[f32], sample_rate: f32, freq: f64) -> f64 {
    let n = x.len() as f64;
    let (mut re, mut im) = (0.0, 0.0);
    for (i, v) in x.iter().enumerate() {
        let w = 0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / n).cos();
        let (s, c) = (std::f64::consts::TAU * freq * i as f64 / f64::from(sample_rate)).sin_cos();
        (re, im) = (re + w * c * f64::from(*v), im + w * s * f64::from(*v));
    }
    4.0 * re.hypot(im) / n
}

fn rms_db(x: &[f32]) -> f32 {
    10.0 * (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).max(1e-20).log10()
}

#[test]
fn a4_is_440_hz_at_every_sample_rate_and_tune_moves_it() {
    for sr in [44_100.0, 48_000.0, 96_000.0] {
        let loudest = |tune: f64| {
            let x = one(sr, 69, 0.7, 1.0, &[(param::TUNE, tune), (param::UNISON, 0.0)]);
            let by_cents = (-150..=150).step_by(2).map(|c| (c, amplitude(&x, sr, 440.0 * (f64::from(c) / 1200.0).exp2())));
            by_cents.max_by(|a, b| a.1.total_cmp(&b.1)).expect("cents").0
        };
        for tune in [0i32, 100, -50] {
            let found = loudest(f64::from(tune));
            assert!((found - tune).abs() <= 2, "{sr}: Tune {tune} が {found} cent に出た");
        }
    }
}

/// 強く弾くと、大きくなるだけでなく高い倍音の割合が増える (フェルトが縮むほど硬くなる)。`Hardness` も同じ向きに効く。
#[test]
fn a_harder_blow_is_brighter() {
    let brightness = |velocity: f64, hardness: f64| {
        let x = one(SR, 48, velocity, 0.5, &[(param::HARDNESS, hardness)]);
        let treble: Vec<f32> = x.windows(2).map(|w| w[1] - w[0]).collect();
        rms_db(&treble[4_000..]) - rms_db(&x[4_000..])
    };
    let (soft, loud, felt, stone) = (brightness(0.2, 50.0), brightness(1.0, 50.0), brightness(0.75, 10.0), brightness(0.75, 90.0));
    assert!(loud > soft + 3.0, "弱く {soft:.1} dB, 強く {loud:.1} dB");
    assert!(stone > felt + 3.0, "柔らかく {felt:.1} dB, 硬く {stone:.1} dB");
}

/// 揃って動く弦は早く、打ち消し合う動きは長く残る。
#[test]
fn the_sound_dies_fast_at_first_and_slowly_later() {
    let x = one(SR, 69, 0.75, 6.0, &[]);
    let at = |t: f32| rms_db(&x[(t * SR) as usize..((t + 0.4) * SR) as usize]);
    let (early, late) = (at(0.1) - at(1.1), at(4.0) - at(5.0));
    assert!(early > 1.8 * late && late > 0.5, "始め {early:.1} dB/s, 後 {late:.1} dB/s");
}

/// 同じ曲は、buffer をどう切っても同じ音 (live と書き出しが一致する)。
#[test]
fn the_output_does_not_depend_on_the_buffer_size() {
    let notes = [on(0, 1, 40, 0.9), on(777, 2, 64, 0.5), on(5_001, 3, 64, 0.8), off(9_333, 1, 40), on(9_333, 4, 103, 1.0), off(20_011, 3, 64)];
    let draw = |block| render(&mut Synth::new(), 60_000, block, &notes, &[(param::BODY, 70.0)]);
    let whole = draw(60_000);
    for block in [64, 100, 441, 1024] {
        assert!(draw(block) == whole, "{block} frame ごとに切ると音が変わる");
    }
}

/// 離すとダンパーで止まり、終わりを host へ伝え、最後は完全な無音になる。一番上の弦はダンパーが無いので鳴り続ける。
#[test]
fn releasing_a_key_stops_it_except_at_the_very_top() {
    let left_over = |key: u8| {
        let mut s = Synth::new();
        let [l, _] = render(&mut s, 72_000, 512, &[on(0, 1, key, 0.8), off(24_000, 1, key)], &[]);
        rms_db(&l[50_000..60_000]) - rms_db(&l[14_000..24_000])
    };
    assert!(left_over(60) < -40.0, "中央の鍵が残る: {:.1} dB", left_over(60));
    assert!(left_over(93) > -40.0, "ダンパーの無い鍵が止まる: {:.1} dB", left_over(93));

    let mut s = Synth::new();
    let mut ends = 0;
    let (mut l, mut r) = ([0.0; 512], [0.0; 512]);
    for i in 0..1_000 {
        let notes = match i {
            0 => vec![on(0, 7, 60, 0.8)],
            50 => vec![off(3, 7, 60)],
            _ => vec![],
        };
        s.process(&mut l, &mut r, &notes, &[]);
        ends += s.ended().iter().filter(|e| matches!(e.event, NoteTransition::End { note_id: 7, key: 60 })).count();
    }
    assert_eq!((ends, s.sounding()), (1, 0));
    assert!(l.iter().chain(&r).all(|v| *v == 0.0));
}

/// 鳴っている鍵をもう一度打つと、同じ弦が鳴る (前のノートは終わる)。鍵の数の上限を越えたら古いものから消える。
#[test]
fn a_key_has_one_set_of_strings_and_the_oldest_key_gives_way() {
    let mut s = Synth::new();
    render(&mut s, 4_800, 4_800, &[on(0, 1, 60, 0.8), on(2_400, 2, 60, 0.8)], &[]);
    assert_eq!(s.sounding(), 1);
    assert!(matches!(s.ended(), [TimedNoteEvent { time: 2_400, event: NoteTransition::End { note_id: 1, key: 60 } }]));

    let all: Vec<_> = (0..88).map(|i| on(i * 50, i, 21 + i as u8, 0.9)).collect();
    let mut s = Synth::new();
    let [l, r] = render(&mut s, 48_000, 48_000, &all, &[]);
    assert_eq!(s.sounding(), POLYPHONY);
    assert!(l.iter().chain(&r).all(|v| v.is_finite()));
}

/// つまみを端まで回しても、どの鍵も壊れない (発散・無音・極端な音量にならない)。
#[test]
fn every_key_survives_the_ends_of_every_knob() {
    let ends = |i: u32| param::param_table().iter().map(move |p| (p.id, if i >> p.id & 1 == 0 { p.min_value } else { p.max_value }));
    // Volume は最大で固定し、残りを端の組み合わせで。
    for combo in [0b0_0000_0001, 0b1_1111_1111, 0b0_1010_1011, 0b1_0101_0101, 0b0_0000_0011, 0b0_0011_0101] {
        let params: Vec<_> = ends(combo).collect();
        for key in [0, 21, 45, 60, 84, 108, 127] {
            for velocity in [0.01, 1.0] {
                let x = one(SR, key, velocity, 0.5, &params);
                let loudest = peak(&x);
                assert!(loudest.is_finite() && (1e-5..16.0).contains(&loudest), "鍵 {key} 強さ {velocity} {combo:b}: peak {loudest}");
            }
        }
    }
}

/// 最高音は、弦の音 (4 kHz〜) に木を叩く「コッ」という音が付く。録音した実物では、弾いた瞬間の 2.5 kHz より下が全体の
/// -2〜-9 dB ある。無いと、硬さのない笛のような音になる。
#[test]
fn the_top_keys_knock() {
    let attack = &one(SR, 108, 0.6, 0.03, &[])[..];
    let low_pass = common::dsp::Biquad::low_pass(SR, 2_500.0, 0.707);
    let mut state = common::dsp::BiquadState::default();
    let low: Vec<f32> = attack.iter().map(|v| state.process(&low_pass, *v)).collect();
    let share = rms_db(&low) - rms_db(attack);
    assert!((-12.0..-1.0).contains(&share), "打鍵の衝撃の割合 {share:.1} dB");
}

/// 左右は別々の波形になる (録音した実物の左右の相関は -0.9〜0.8 で、多くは 0.5 以下)。`Width` 0 ではモノラル。
#[test]
fn the_two_sides_are_different_waves() {
    let correlation = |key: u8, width: f64| {
        let [l, r] = render(&mut Synth::new(), 24_000, 512, &[on(0, 1, key, 0.6)], &[(param::WIDTH, width)]);
        let dot = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(a, b)| a * b).sum::<f32>();
        dot(&l, &r) / (dot(&l, &l) * dot(&r, &r)).sqrt()
    };
    let mut all: Vec<f32> = (21..=108).step_by(3).map(|key| correlation(key, 50.0)).collect();
    all.sort_by(f32::total_cmp);
    let middle = all[all.len() / 2];
    assert!((-0.2..0.65).contains(&middle), "左右の相関の中央値 {middle:.2}");
    assert!(correlation(60, 0.0) > 0.9999);
}

/// 離すと、ダンパーと鍵が戻る低い音がする (実物の録音では、中くらいの強さの音より 25〜35 dB 小さい)。`Noise` 0 で消える。
#[test]
fn letting_go_of_a_key_makes_a_soft_low_thump() {
    let play = |noise: f64| {
        let notes = [on(0, 1, 60, 0.6), off(48_000, 1, 60)];
        let [l, _] = render(&mut Synth::new(), 72_000, 512, &notes, &[(param::NOISE, noise)]);
        l
    };
    let (with, without) = (play(50.0), play(0.0));
    let thump: Vec<f32> = with[48_000..].iter().zip(&without[48_000..]).map(|(a, b)| a - b).collect();
    let below = 20.0 * (peak(&thump) / peak(&with)).log10();
    assert!((-38.0..-20.0).contains(&below), "離鍵の音 {below:.1} dB");
    let highs: Vec<f32> = thump.windows(2).map(|w| w[1] - w[0]).collect();
    assert!(rms_db(&highs) < rms_db(&thump) - 25.0, "高い成分が多い");
}

/// 押さえている鍵の弦は、ほかの鍵を弾くと共鳴して残る (押さえていなければ、ダンパーがすぐ止める)。
#[test]
fn a_held_key_rings_along_with_the_others() {
    // C4 を短く弾いた音に、共鳴が足したもの。C3 を押さえておくと、2 番目の倍音が C4 と同じ高さなので鳴る。
    let added = |notes: &[TimedNoteEvent]| {
        let play = |resonance: f64| render(&mut Synth::new(), 96_000, 512, notes, &[(param::RESONANCE, resonance)]);
        let ([with, _], [without, _]) = (play(50.0), play(0.0));
        with.iter().zip(&without).map(|(a, b)| a - b).collect::<Vec<f32>>()
    };
    let low = on(0, 1, 48, 0.4);
    let high = [on(14_400, 2, 60, 0.8), off(24_000, 2, 60)];
    let (both, low_only, high_only) = (added(&[low, high[0], high[1]]), added(&[low]), added(&high));
    let from_low: Vec<f32> = both.iter().zip(&low_only).map(|(a, b)| a - b).collect();
    let (held, free) = (rms_db(&from_low[60_000..]), rms_db(&high_only[60_000..]));
    assert!(held > free + 6.0 && held > -80.0, "押さえているとき {held:.1} dB, いないとき {free:.1} dB");
}

/// 鳴っている途中で初期化したら、次の音に何も残らない (弦・雑音・共鳴・響板のどれも)。
#[test]
fn a_reset_leaves_nothing_behind() {
    let phrase = [on(0, 1, 40, 0.9), on(100, 2, 67, 0.7), off(4_000, 1, 40)];
    let clean = render(&mut Synth::new(), 24_000, 512, &phrase, &[]);
    let mut s = Synth::new();
    render(&mut s, 5_000, 512, &[on(0, 8, 90, 1.0), on(0, 9, 45, 1.0), off(4_500, 9, 45), off(4_600, 8, 90)], &[]);
    s.reset();
    assert!(render(&mut s, 24_000, 512, &phrase, &[]) == clean);
}

/// 共鳴は音のまわりに響きを足すもので、基準の量では音の大きさをほぼ変えず、増やしても元の音を打ち消して小さくしない。
#[test]
fn resonance_neither_swallows_nor_swamps_the_note() {
    let chord: Vec<_> = [41, 48, 60, 64, 67, 72, 79].iter().zip(0..).map(|(key, id)| on(id * 3_000, id, *key, 0.7)).collect();
    let loudness = |resonance: f64| {
        let [l, r] = render(&mut Synth::new(), 72_000, 512, &chord, &[(param::RESONANCE, resonance)]);
        (rms_db(&l) + rms_db(&r)) * 0.5
    };
    let dry = loudness(0.0);
    for (resonance, most) in [(50.0, 2.0), (100.0, 5.0)] {
        let change = loudness(resonance) - dry;
        eprintln!("Resonance {resonance}: {change:+.2} dB");
        assert!((-0.3..most).contains(&change), "Resonance {resonance} で {change:+.1} dB 変わる");
    }
}
